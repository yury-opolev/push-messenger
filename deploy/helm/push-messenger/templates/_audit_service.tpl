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
{{- if .Values.postgres.enabled -}}
{{- fail "auditService.enabled needs an external PostgreSQL: the bundled one has no drain role" -}}
{{- end -}}
{{- if and (eq .Values.audit.attachments "bytes") (has "attachments" .Values.audit.include) -}}
{{- fail "auditService.enabled: message-svc cannot keep attachment bytes yet; set audit.attachments to hash or metadata" -}}
{{- end -}}
{{- if not (kindIs "map" $service.volume) -}}{{- fail "auditService.volume must be a Kubernetes VolumeSource object" -}}{{- end -}}
{{- include "push.checkAuditArchive" . -}}
{{- include "push.checkAuditStore" (dict "name" "auditService.stagingUrl" "value" $service.stagingUrl "root" .) -}}
{{- if eq (trimSuffix "/" $service.archiveUrl) (trimSuffix "/" $service.stagingUrl) -}}
{{- fail "auditService.stagingUrl must differ from auditService.archiveUrl: staging is deleted, the archive is locked" -}}
{{- end -}}
{{- include "push.checkAuditKey" . -}}
{{- include "push.checkAuditHot" . -}}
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

{{/* Fails for a hot store the chart cannot run yet. */}}
{{- define "push.checkAuditHot" -}}
{{- $hot := .Values.audit.hot -}}
{{- if eq $hot.backend "tables" -}}
{{- fail "audit.hot.backend tables is not implemented yet: use postgres or none" -}}
{{- end -}}
{{- if eq $hot.backend "postgres" -}}
{{- if $hot.postgres.host -}}
{{- fail "audit.hot.postgres.host is not supported by the chart yet: leave it unset to use postgres.external.host" -}}
{{- end -}}
{{- if eq $hot.postgres.database .Values.postgres.external.databases.messaging -}}
{{- fail "audit.hot.postgres.database must differ from postgres.external.databases.messaging: each database has its own migrations" -}}
{{- end -}}
{{- end -}}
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
{{- $ids := .Values.azure.workloadIdentity.clientIds -}}
{{- if not $ids.audit -}}
{{- fail "auditService.enabled with azure-entra needs azure.workloadIdentity.clientIds.audit" -}}
{{- end -}}
{{- range $key := list "auth" "messageSvc" "gateway" "worker" "migrate" -}}
{{- if eq (toString $ids.audit) (toString (index $ids $key)) -}}
{{- fail (printf "azure.workloadIdentity.clientIds.audit must be its own identity, not azure.workloadIdentity.clientIds.%s" $key) -}}
{{- end -}}
{{- end -}}
{{- end -}}
