{{/*
The audit sink writer push-audit (auditService, docs/audit-trail.md "The chart"). Nothing
here renders unless auditService.enabled is true.
*/}}

{{/* "true" when the chart deploys push-audit. */}}
{{- define "push.auditServiceEnabled" -}}
{{- if eq (toString .Values.auditService.enabled) "true" -}}true{{- end -}}
{{- end -}}

{{/*
Fails unless a store URL is set and is a cloud store without credentials or query, or a
folder of auditService.volume. Arguments: name, value, root.
*/}}
{{- define "push.checkAuditStore" -}}
{{- if not (and (kindIs "string" .value) .value) -}}{{- fail (printf "%s is required with auditService.enabled" .name) -}}{{- end -}}
{{- if hasPrefix "file://" .value -}}
{{- if not (regexMatch "^file:///var/lib/push-audit/[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*/?$" .value) -}}
{{- fail (printf "%s must be a folder under file:///var/lib/push-audit/, where auditService.volume is mounted" .name) -}}
{{- end -}}
{{- if not .root.Values.auditService.volume -}}
{{- fail (printf "%s names local files: set auditService.volume" .name) -}}
{{- end -}}
{{- else if not (regexMatch "^(s3|gs|https)://[^/@?#]+(/[^?#]*)?$" .value) -}}
{{- fail (printf "%s must be an s3://, gs:// or https:// store URL without credentials, query or fragment, or a file:/// folder" .name) -}}
{{- end -}}
{{- end -}}

{{/*
Fails for an archive whose lock push-audit cannot verify: GCS, and https:// URLs that are no
Azure container. push-audit verifies an S3 or Azure archive at start. A store of local files
cannot be locked, so it needs the development override.
*/}}
{{- define "push.checkAuditArchive" -}}
{{- $url := toString .Values.auditService.archiveUrl -}}
{{- if hasPrefix "gs://" $url -}}
{{- fail "auditService.archiveUrl: GCS sink not implemented yet; push-audit refuses a GCS archive" -}}
{{- end -}}
{{- if and (hasPrefix "https://" $url) (not (regexMatch "^https://[a-z0-9]+\\.blob\\.core\\.windows\\.net/[a-z0-9-]+(/.*)?$" $url)) -}}
{{- fail "auditService.archiveUrl: an https:// archive must be an Azure container, https://<account>.blob.core.windows.net/<container>/<prefix>" -}}
{{- end -}}
{{- include "push.checkAuditStore" (dict "name" "auditService.archiveUrl" "value" .Values.auditService.archiveUrl "root" .) -}}
{{- if and (hasPrefix "file://" $url) (not .Values.auditService.unlockedArchive) -}}
{{- fail "auditService.archiveUrl: a store of local files cannot be locked; set auditService.unlockedArchive true, for development only" -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditService" -}}
{{- $service := .Values.auditService -}}
{{- range $name, $value := dict "auditService.enabled" $service.enabled "auditService.preview" $service.preview "auditService.unlockedArchive" $service.unlockedArchive "auditService.key.secondary" $service.key.secondary -}}
{{- if not (kindIs "bool" $value) -}}{{- fail (printf "%s must be a boolean" $name) -}}{{- end -}}
{{- end -}}
{{- if include "push.auditServiceEnabled" . -}}
{{- if not (or .Values.audit.enabled (include "push.auditHasPrimary" .)) -}}
{{- fail "auditService.enabled needs audit.enabled or audit.sink.primary: push-audit has nothing to do otherwise" -}}
{{- end -}}
{{- if not $service.preview -}}
{{- fail "audit is a preview: set auditService.preview true to deploy push-audit, in staging only" -}}
{{- end -}}
{{- if and .Values.audit.enabled (eq .Values.audit.attachments "bytes") (has "attachments" .Values.audit.include) (not (include "push.auditCopiesAttachments" .)) -}}
{{- fail "audit.attachments bytes needs attachments.enabled with attachments.store.type objectStore in a cloud store, not a volume, where push-audit can copy the bytes; set audit.attachments to hash or metadata" -}}
{{- end -}}
{{- if and $service.attachments.drainLeftoverCopies (not (include "push.auditAttachmentsCloud" .)) -}}
{{- fail "auditService.attachments.drainLeftoverCopies needs attachments.enabled with attachments.store.type objectStore in a cloud store" -}}
{{- end -}}
{{- if not (kindIs "map" $service.volume) -}}{{- fail "auditService.volume must be a Kubernetes VolumeSource object" -}}{{- end -}}
{{- include "push.checkAuditArchive" . -}}
{{- if and .Values.audit.retention.legalHold (not (regexMatch "^https://[^/]+\\.blob\\.core\\.windows\\.net/" (toString $service.archiveUrl))) -}}
{{- fail "audit.retention.legalHold needs an Azure archive; other stores have no legal hold" -}}
{{- end -}}
{{- include "push.checkAuditStore" (dict "name" "auditService.stagingUrl" "value" $service.stagingUrl "root" .) -}}
{{- if eq (trimSuffix "/" $service.archiveUrl) (trimSuffix "/" $service.stagingUrl) -}}
{{- fail "auditService.stagingUrl must differ from auditService.archiveUrl: staging is deleted, the archive is locked" -}}
{{- end -}}
{{- include "push.checkAuditKey" . -}}
{{- include "push.checkAuditHot" . -}}
{{- include "push.checkAuditAdmin" . -}}
{{- include "push.checkAuditMetrics" . -}}
{{- include "push.checkAuditForward" . -}}
{{- if include "push.entraPostgres" . -}}
{{- if not .Values.migrations.job.enabled -}}
{{- fail "auditService.enabled with azure-entra needs migrations.job.enabled, which grants the drain role" -}}
{{- end -}}
{{- include "push.checkAuditIdentity" . -}}
{{- end -}}
{{- $_ := include "push.image" .Values.images.audit -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditKey" -}}
{{- $key := .Values.auditService.key -}}
{{- if not (has $key.provider (list "local" "azure-key-vault" "aws-kms" "gcp-kms")) -}}
{{- fail "auditService.key.provider must be local, azure-key-vault, aws-kms or gcp-kms" -}}
{{- end -}}
{{- if eq $key.provider "local" -}}
{{- if not (and (kindIs "string" $key.secretName) (regexMatch "^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$" $key.secretName)) -}}
{{- fail "auditService.key.secretName must name the Secret that holds audit-trail-key" -}}
{{- end -}}
{{- else if not $key.id -}}
{{- fail "auditService.key.id is required with a cloud key provider" -}}
{{- end -}}
{{- end -}}

{{/* The audit settings file and the preview, for push-audit and message-svc. */}}
{{- define "push.auditSettingsEnv" -}}
- name: PUSH_AUDIT_CONFIG_FILE
  value: /etc/push/audit/audit.json
- name: PUSH_AUDIT_PREVIEW
  value: "1"
{{- end -}}

{{- define "push.auditSettingsMount" -}}
- name: audit-settings
  mountPath: /etc/push/audit
  readOnly: true
{{- end -}}

{{- define "push.auditSettingsVolume" -}}
- name: audit-settings
  configMap:
    name: {{ include "push.name" (dict "root" . "component" "audit") }}
{{- end -}}

{{/* push-audit's database: message-svc's, as the drain role. */}}
{{- define "push.auditDatabaseEnv" -}}
{{- $pg := .Values.postgres.external -}}
{{- if include "push.entraPostgres" . }}
- name: PUSH_POSTGRES_AUTH
  value: azure-entra
- name: PUSH_MESSAGING_DATABASE_HOST
  value: {{ $pg.host | quote }}
- name: PUSH_MESSAGING_DATABASE_PORT
  value: {{ $pg.port | quote }}
- name: PUSH_MESSAGING_DATABASE_NAME
  value: {{ $pg.databases.messaging | quote }}
- name: PUSH_MESSAGING_DATABASE_USER
  value: {{ $pg.users.audit | quote }}
{{- if $pg.caConfigMap }}
- name: PUSH_MESSAGING_DATABASE_CA_FILE
  value: /etc/push/postgres-ca/ca.crt
{{- end }}
{{- else }}
- name: PUSH_MESSAGING_DATABASE_URL
  valueFrom:
    secretKeyRef:
      name: {{ include "push.secretName" . }}
      key: audit-database-url
{{- end }}
{{- end -}}

{{/*
"true" when push-audit runs against the bundled PostgreSQL. Its roles come from the init script
(postgres-init.yaml), which runs on an empty volume only, and the Secret holds their passwords.
*/}}
{{- define "push.auditBundled" -}}
{{- if and (include "push.auditServiceEnabled" .) .Values.postgres.enabled -}}true{{- end -}}
{{- end -}}

{{/*
With the bundled PostgreSQL message-svc owns push_messaging, so an init container of its pod
grants push-audit's login the drain role there. push-audit never owns or alters anything.
*/}}
{{- define "push.auditDrainGrantInit" -}}
{{- if include "push.auditBundled" . -}}
- name: grant-audit-drain
  image: {{ include "push.image" .Values.images.messageSvc }}
  imagePullPolicy: {{ .Values.images.pullPolicy }}
  args: ["migrate"]
  {{- include "push.containerSecurity" . | nindent 2 }}
  env:
    - name: PUSH_DATABASE_URL
      valueFrom:
        secretKeyRef:
          name: {{ include "push.secretName" . }}
          key: database-url
    - name: PUSH_AUDIT_DRAIN_ROLE
      value: push_audit
    - name: PUSH_AUDIT_DRAIN_ROLE_OPTIONAL
      value: "1"
  resources:
    requests:
      cpu: 50m
      memory: 64Mi
    limits:
      cpu: 500m
      memory: 256Mi
{{- end -}}
{{- end -}}

{{/* "true" when push-audit keeps a hot store in PostgreSQL. */}}
{{- define "push.auditHotEnabled" -}}
{{- if and (include "push.auditServiceEnabled" .) (eq .Values.audit.hot.backend "postgres") -}}true{{- end -}}
{{- end -}}

{{/* push-audit's hot database: its own database, as the same login. */}}
{{- define "push.auditHotDatabaseEnv" -}}
{{- $pg := .Values.postgres.external -}}
{{- if include "push.entraPostgres" . }}
- name: PUSH_AUDIT_HOT_DATABASE_HOST
  value: {{ $pg.host | quote }}
- name: PUSH_AUDIT_HOT_DATABASE_PORT
  value: {{ $pg.port | quote }}
- name: PUSH_AUDIT_HOT_DATABASE_NAME
  value: {{ .Values.audit.hot.postgres.database | quote }}
- name: PUSH_AUDIT_HOT_DATABASE_USER
  value: {{ $pg.users.audit | quote }}
{{- if $pg.caConfigMap }}
- name: PUSH_AUDIT_HOT_DATABASE_CA_FILE
  value: /etc/push/postgres-ca/ca.crt
{{- end }}
{{- else }}
- name: PUSH_AUDIT_HOT_DATABASE_URL
  valueFrom:
    secretKeyRef:
      name: {{ include "push.secretName" . }}
      key: audit-hot-database-url
{{- end }}
{{- end -}}

{{/*
With a password and no migration Job, push-audit migrates the hot database before it starts,
as the database's owner (secret key audit-hot-owner-url).
*/}}
{{- define "push.auditHotMigrateInit" -}}
{{- if and (include "push.auditHotEnabled" .) (not (include "push.entraPostgres" .)) -}}
- name: hot-migrate
  image: {{ include "push.image" .Values.images.audit }}
  imagePullPolicy: {{ .Values.images.pullPolicy }}
  args: ["migrate"]
  {{- include "push.containerSecurity" . | nindent 2 }}
  env:
    - name: PUSH_DATABASE_URL
      valueFrom:
        secretKeyRef:
          name: {{ include "push.secretName" . }}
          key: audit-hot-owner-url
  resources:
    requests:
      cpu: 50m
      memory: 64Mi
    limits:
      cpu: 500m
      memory: 256Mi
{{- end -}}
{{- end -}}

{{/* "true" when push-audit keeps its hot store in Azure Table Storage. */}}
{{- define "push.auditTablesEnabled" -}}
{{- if and (include "push.auditServiceEnabled" .) (eq .Values.audit.hot.backend "tables") -}}true{{- end -}}
{{- end -}}

{{/* "true" when push-audit signs in to the table service with its workload identity. */}}
{{- define "push.auditTablesIdentity" -}}
{{- if and (include "push.auditTablesEnabled" .) (eq .Values.audit.hot.tables.auth "workloadIdentity") -}}true{{- end -}}
{{- end -}}

{{/* "true" when push-audit signs in to the table service with the account key. */}}
{{- define "push.auditTablesKey" -}}
{{- if and (include "push.auditTablesEnabled" .) (eq .Values.audit.hot.tables.auth "key") -}}true{{- end -}}
{{- end -}}

{{/*
The table service: the endpoint when it is set (sovereign clouds), and the account key as a
file, never as a variable. With workload identity push.identityEnv gives the token settings.
*/}}
{{- define "push.auditTablesEnv" -}}
{{- with .Values.auditService.hotTables.endpoint }}
- name: PUSH_AUDIT_HOT_TABLES_ENDPOINT
  value: {{ . | quote }}
{{- end }}
{{- if include "push.auditTablesKey" . }}
- name: PUSH_AUDIT_HOT_TABLES_KEY_FILE
  value: /etc/push/audit-hot-tables/audit-hot-tables-key
{{- end }}
{{- end -}}

{{- define "push.auditTablesMount" -}}
{{- if include "push.auditTablesKey" . }}
- name: audit-hot-tables-key
  mountPath: /etc/push/audit-hot-tables
  readOnly: true
{{- end }}
{{- end -}}

{{- define "push.auditTablesVolume" -}}
{{- if include "push.auditTablesKey" . }}
- name: audit-hot-tables-key
  secret:
    secretName: {{ include "push.secretName" . }}
    defaultMode: 0440
    items:
      - key: audit-hot-tables-key
        path: audit-hot-tables-key
{{- end }}
{{- end -}}

{{/* Fails for a hot store the chart cannot run. */}}
{{- define "push.checkAuditHot" -}}
{{- $hot := .Values.audit.hot -}}
{{- if eq $hot.backend "tables" -}}
{{- if not (regexMatch "^[a-z0-9]{3,24}$" (toString $hot.tables.account)) -}}
{{- fail "audit.hot.tables.account must be a storage account name: 3 to 24 lowercase letters and digits" -}}
{{- end -}}
{{- $endpoint := .Values.auditService.hotTables.endpoint -}}
{{- if and $endpoint (not (and (kindIs "string" $endpoint) (regexMatch "^https://[^/@?#[:space:]]+(/[^?#[:space:]]*)?$" $endpoint))) -}}
{{- fail "auditService.hotTables.endpoint must be an https:// URL without credentials, query or fragment" -}}
{{- end -}}
{{- if and (eq $hot.tables.auth "key") (not .Values.secrets.existingSecret) -}}
{{- fail "audit.hot.tables.auth key needs secrets.existingSecret holding audit-hot-tables-key" -}}
{{- end -}}
{{- if include "push.auditTablesIdentity" . -}}
{{- include "push.checkAuditClientId" . -}}
{{- end -}}
{{- end -}}
{{- if eq $hot.backend "postgres" -}}
{{- if $hot.postgres.host -}}
{{- fail "audit.hot.postgres.host is not supported by the chart yet: leave it unset to use postgres.external.host" -}}
{{- end -}}
{{- if eq $hot.postgres.database .Values.postgres.external.databases.messaging -}}
{{- fail "audit.hot.postgres.database must differ from postgres.external.databases.messaging: each database has its own migrations" -}}
{{- end -}}
{{- if and .Values.postgres.enabled (ne $hot.postgres.database "push_audit") -}}
{{- fail "audit.hot.postgres.database must be push_audit with the bundled PostgreSQL: its init script creates only that database" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
Fails for admin settings push-audit would refuse, or that leave nobody able to sign in. Only
checked with auditService.admin.enabled; the exports volume is always checked.
*/}}
{{- define "push.checkAuditAdmin" -}}
{{- $exports := .Values.auditService.exports -}}
{{- if not (kindIs "map" $exports.volume) -}}{{- fail "auditService.exports.volume must be a Kubernetes VolumeSource object" -}}{{- end -}}
{{- $admin := .Values.auditService.admin -}}
{{- range $name, $value := dict "auditService.admin.enabled" $admin.enabled "auditService.admin.requireEntra" $admin.requireEntra -}}
{{- if not (kindIs "bool" $value) -}}{{- fail (printf "%s must be a boolean" $name) -}}{{- end -}}
{{- end -}}
{{- if $admin.enabled -}}
{{- $port := int $admin.port -}}
{{- if or (lt $port 1024) (gt $port 65535) (eq $port 8081) -}}
{{- fail "auditService.admin.port must be a port from 1024 to 65535 other than 8081" -}}
{{- end -}}
{{- $entra := $admin.entra -}}
{{- if ne (not (not $entra.clientId)) (not (not $entra.tenants)) -}}
{{- fail "auditService.admin.entra needs both clientId and tenants" -}}
{{- end -}}
{{- if not (and (kindIs "string" $entra.requiredRole) (regexMatch "^[A-Za-z0-9._-]{1,128}$" $entra.requiredRole)) -}}
{{- fail "auditService.admin.entra.requiredRole must name an app role, not be empty" -}}
{{- end -}}
{{- if $admin.tokenSecretKey -}}
{{- if not (regexMatch "^[A-Za-z0-9._-]+$" (toString $admin.tokenSecretKey)) -}}
{{- fail "auditService.admin.tokenSecretKey must be a Secret key name" -}}
{{- end -}}
{{- end -}}
{{- if and $admin.requireEntra (not $entra.clientId) -}}
{{- fail "auditService.admin.requireEntra needs auditService.admin.entra.clientId and tenants: Entra ID is then the only way in" -}}
{{- end -}}
{{- if not (or $admin.tokenSecretKey $entra.clientId) -}}
{{- fail "auditService.admin.enabled needs auditService.admin.tokenSecretKey or auditService.admin.entra" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
"true" when push-audit may copy attachment bytes: message-svc stores them encrypted in a cloud
object store, and audit keeps the bytes (`audit.attachments: bytes` with the `attachments`
family) or `auditService.attachments.drainLeftoverCopies` is set, to make copies that were queued
before a switch to `hash`. push-audit then reads that store and unwraps with the attachment key.
It never mounts the volume of a filesystem store: a volume of one pod cannot be shared.
*/}}
{{- define "push.auditAttachmentsCloud" -}}
{{- $a := .Values.attachments -}}
{{- if and (include "push.auditServiceEnabled" .) $a.enabled (eq $a.store.type "objectStore") (not $a.store.objectStore.volume) -}}true{{- end -}}
{{- end -}}

{{- define "push.auditCopiesAttachments" -}}
{{- $bytes := and .Values.audit.enabled (eq .Values.audit.attachments "bytes") (has "attachments" .Values.audit.include) -}}
{{- if and (include "push.auditAttachmentsCloud" .) (or $bytes .Values.auditService.attachments.drainLeftoverCopies) -}}true{{- end -}}
{{- end -}}

{{/* The mount of the attachment key files: push-audit needs the key and nothing else of the store. */}}
{{- define "push.auditAttachmentKeysMount" -}}
{{- if include "push.attachmentStorageKeys" . }}
- name: attachment-storage-keys
  mountPath: {{ .Values.attachments.storageSecrets.mountPath | quote }}
  readOnly: true
{{- end }}
{{- end -}}

{{- define "push.auditAttachmentKeysVolume" -}}
{{- if include "push.attachmentStorageKeys" . }}
- name: attachment-storage-keys
  {{- toYaml .Values.attachments.storageSecrets.volume | nindent 2 }}
{{- end }}
{{- end -}}

{{/*
Fails for metrics settings push-audit would refuse. Called with the admin checks.
*/}}
{{- define "push.checkAuditMetrics" -}}
{{- $metrics := .Values.auditService.metrics -}}
{{- if not (kindIs "bool" $metrics.enabled) -}}{{- fail "auditService.metrics.enabled must be a boolean" -}}{{- end -}}
{{- if $metrics.enabled -}}
{{- $port := int $metrics.port -}}
{{- if or (lt $port 1024) (gt $port 65535) (eq $port 8081) (eq $port (int .Values.auditService.admin.port)) -}}
{{- fail "auditService.metrics.port must be a port from 1024 to 65535, other than 8081 and the admin port" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* "true" when push-audit serves its metrics listener. */}}
{{- define "push.auditMetricsEnabled" -}}
{{- if and (include "push.auditServiceEnabled" .) .Values.auditService.metrics.enabled -}}true{{- end -}}
{{- end -}}

{{/* "true" when push-audit serves its admin listener. */}}
{{- define "push.auditAdminEnabled" -}}
{{- if and (include "push.auditServiceEnabled" .) .Values.auditService.admin.enabled -}}true{{- end -}}
{{- end -}}

{{/* push-audit's admin listener: its address, operator token and Entra ID sign-in. */}}
{{- define "push.auditAdminEnv" -}}
{{- $admin := .Values.auditService.admin -}}
- name: PUSH_AUDIT_ADMIN_ADDR
  value: {{ printf "0.0.0.0:%d" (int $admin.port) | quote }}
{{- with $admin.tokenSecretKey }}
- name: PUSH_AUDIT_ADMIN_TOKEN
  valueFrom:
    secretKeyRef:
      name: {{ include "push.secretName" $ }}
      key: {{ . | quote }}
{{- end }}
{{- if $admin.entra.clientId }}
- name: PUSH_AUDIT_ADMIN_ENTRA_CLIENT_ID
  value: {{ $admin.entra.clientId | quote }}
- name: PUSH_AUDIT_ADMIN_ENTRA_ALLOWED_TENANTS
  value: {{ $admin.entra.tenants | quote }}
- name: PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE
  value: {{ $admin.entra.requiredRole | quote }}
{{- end }}
{{- if $admin.requireEntra }}
- name: PUSH_AUDIT_ADMIN_TOKEN_DISABLED
  value: "true"
{{- end }}
{{- end -}}

{{/* The folder of local export packages, /var/push-audit-exports. */}}
{{- define "push.auditExportsMount" -}}
- name: audit-exports
  mountPath: /var/push-audit-exports
{{- end -}}

{{- define "push.auditExportsVolume" -}}
- name: audit-exports
  {{- if .Values.auditService.exports.volume }}
  {{- toYaml .Values.auditService.exports.volume | nindent 2 }}
  {{- else }}
  emptyDir: {}
  {{- end }}
{{- end -}}

{{/* The trail key: files from its own Secret, or a cloud key. */}}
{{- define "push.auditKeyEnv" -}}
{{- $key := .Values.auditService.key -}}
- name: PUSH_AUDIT_KEY_PROVIDER
  value: {{ $key.provider | quote }}
{{- if eq $key.provider "local" }}
- name: PUSH_AUDIT_KEY_FILE
  value: /etc/push/audit-key/audit-trail-key
{{- if $key.secondary }}
- name: PUSH_AUDIT_KEY_FILE_SECONDARY
  value: /etc/push/audit-key/audit-trail-key-secondary
{{- end }}
{{- else }}
- name: PUSH_AUDIT_KEY_ID
  value: {{ $key.id | quote }}
{{- with $key.unwrapIds }}
- name: PUSH_AUDIT_KEY_UNWRAP_IDS
  value: {{ . | quote }}
{{- end }}
{{- end }}
{{- end -}}

{{- define "push.auditKeyMount" -}}
{{- if eq .Values.auditService.key.provider "local" }}
- name: audit-trail-key
  mountPath: /etc/push/audit-key
  readOnly: true
{{- end }}
{{- end -}}

{{- define "push.auditKeyVolume" -}}
{{- $key := .Values.auditService.key -}}
{{- if eq $key.provider "local" }}
- name: audit-trail-key
  secret:
    secretName: {{ $key.secretName }}
    defaultMode: 0440
    items:
      - key: audit-trail-key
        path: audit-trail-key
      {{- if $key.secondary }}
      - key: audit-trail-key-secondary
        path: audit-trail-key-secondary
      {{- end }}
{{- end }}
{{- end -}}

{{/* message-svc's mount and volume of the audit settings, with auditService.enabled. */}}
{{- define "push.auditMessageSvcMounts" -}}
{{- if include "push.auditServiceEnabled" . }}
{{ include "push.auditSettingsMount" . }}
{{- end }}
{{- end -}}

{{- define "push.auditMessageSvcVolumes" -}}
{{- if include "push.auditServiceEnabled" . }}
{{ include "push.auditSettingsVolume" . }}
{{- end }}
{{- end -}}

{{/* push-audit's folder of local stores (auditService.volume). */}}
{{- define "push.auditDataMount" -}}
{{- if .Values.auditService.volume }}
- name: audit-data
  mountPath: /var/lib/push-audit
{{- end }}
{{- end -}}

{{- define "push.auditDataVolume" -}}
{{- with .Values.auditService.volume }}
- name: audit-data
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end -}}

{{/*
push-audit's database principal and workload identity are its own: the drain role must not
be a role or identity that another workload or the migration Job uses.
*/}}
{{- define "push.checkAuditIdentity" -}}
{{- $users := .Values.postgres.external.users -}}
{{- include "push.checkPrincipal" (dict "name" "postgres.external.users.audit" "value" $users.audit) -}}
{{- range $key := list "messageSvc" "auth" "worker" "migrate" -}}
{{- if eq $users.audit (index $users $key) -}}
{{- fail (printf "postgres.external.users.audit must be its own role, not postgres.external.users.%s" $key) -}}
{{- end -}}
{{- end -}}
{{- include "push.checkAuditClientId" . -}}
{{- end -}}

{{/* push-audit's workload identity is its own: no other workload uses its client id. */}}
{{- define "push.checkAuditClientId" -}}
{{- $ids := .Values.azure.workloadIdentity.clientIds -}}
{{- if not $ids.audit -}}
{{- fail "auditService.enabled needs azure.workloadIdentity.clientIds.audit with azure-entra or audit.hot.tables.auth workloadIdentity" -}}
{{- end -}}
{{- range $key := list "auth" "messageSvc" "gateway" "worker" "migrate" -}}
{{- if eq (toString $ids.audit) (toString (index $ids $key)) -}}
{{- fail (printf "azure.workloadIdentity.clientIds.audit must be its own identity, not azure.workloadIdentity.clientIds.%s" $key) -}}
{{- end -}}
{{- end -}}
{{- end -}}
