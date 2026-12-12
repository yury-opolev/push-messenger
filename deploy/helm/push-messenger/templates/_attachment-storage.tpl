{{- define "push.attachmentAzureIdentity" -}}
{{- $a := .Values.attachments -}}
{{- if and $a.enabled .Values.azure.workloadIdentity.clientIds.messageSvc (or (eq $a.encryption.keyProvider "azure-key-vault") (and (eq $a.store.type "objectStore") (regexMatch "^(az|azure)://" $a.store.objectStore.url))) -}}true{{- end -}}
{{- end -}}

{{- define "push.attachmentStorageKeys" -}}
{{- $a := .Values.attachments -}}
{{- $keys := list -}}
{{- if $a.enabled -}}
{{- if eq $a.encryption.keyProvider "local" -}}
{{- $keys = append $keys "attachment-kek" -}}
{{- if $a.encryption.localSecondary -}}{{- $keys = append $keys "attachment-kek-secondary" -}}{{- end -}}
{{- end -}}
{{- if $a.store.objectStore.s3.staticCredentials -}}{{- $keys = concat $keys (list "attachment-s3-access-key" "attachment-s3-secret-key") -}}{{- end -}}
{{- end -}}
{{- join "\n" $keys -}}
{{- end -}}

{{- define "push.checkAttachmentStorage" -}}
{{- $a := .Values.attachments -}}
{{- if not (has $a.store.type (list "postgres" "objectStore")) -}}{{- fail "attachments.store.type must be postgres or objectStore" -}}{{- end -}}
{{- if not (has $a.encryption.keyProvider (list "" "local" "azure-key-vault" "aws-kms" "gcp-kms")) -}}{{- fail "attachments.encryption.keyProvider is unsupported" -}}{{- end -}}
{{- if and (has $a.encryption.keyProvider (list "azure-key-vault" "aws-kms" "gcp-kms")) (empty $a.encryption.keyId) -}}{{- fail "attachments.encryption.keyId is required" -}}{{- end -}}
{{- range $name, $value := dict "store.postgresFallback" $a.store.postgresFallback "store.objectStore.allowHttp" $a.store.objectStore.allowHttp "store.objectStore.s3.pathStyle" $a.store.objectStore.s3.pathStyle "store.objectStore.s3.staticCredentials" $a.store.objectStore.s3.staticCredentials "encryption.legacyPlaintext" $a.encryption.legacyPlaintext "encryption.allowUnencrypted" $a.encryption.allowUnencrypted "encryption.localSecondary" $a.encryption.localSecondary -}}
{{- if not (kindIs "bool" $value) -}}{{- fail (printf "attachments.%s must be a boolean" $name) -}}{{- end -}}
{{- end -}}
{{- range $limit := list (list "segmentBytes" $a.encryption.segmentBytes 1 16777216) (list "minRsaBits" $a.encryption.minRsaBits 4096 16384) (list "dekCache.size" $a.encryption.dekCache.size 0 0) (list "dekCache.ttlSeconds" $a.encryption.dekCache.ttlSeconds 1 300) -}}
{{- include "push.checkInteger" (dict "name" (printf "attachments.encryption.%s" (index $limit 0)) "value" (index $limit 1) "min" (index $limit 2) "max" (index $limit 3)) -}}
{{- end -}}
{{- if not (kindIs "slice" $a.encryption.unwrapKeyIds) -}}{{- fail "attachments.encryption.unwrapKeyIds must be a list" -}}{{- end -}}
{{- range $a.encryption.unwrapKeyIds -}}
{{- if not (and (kindIs "string" .) .) -}}{{- fail "attachments.encryption.unwrapKeyIds must contain nonempty key identifiers" -}}{{- end -}}
{{- end -}}
{{- if not (kindIs "map" .Values.serviceAccounts.messageSvcAnnotations) -}}{{- fail "serviceAccounts.messageSvcAnnotations must be an annotation map" -}}{{- end -}}
{{- if and (eq $a.store.type "objectStore") (empty $a.store.objectStore.url) -}}{{- fail "attachments.store.objectStore.url is required" -}}{{- end -}}
{{- if and (eq $a.store.type "objectStore") (empty $a.encryption.keyProvider) (not $a.encryption.allowUnencrypted) -}}{{- fail "objectStore requires encryption.keyProvider or explicit development allowUnencrypted" -}}{{- end -}}
{{- $keys := include "push.attachmentStorageKeys" . -}}
{{- $secrets := $a.storageSecrets -}}
{{- if not (kindIs "map" $secrets.volume) -}}{{- fail "attachments.storageSecrets.volume must be a VolumeSource map" -}}{{- end -}}
{{- if and $keys (not $secrets.volume) -}}{{- fail "local KEK/static S3 files require a dedicated attachments.storageSecrets.volume" -}}{{- end -}}
{{- if $keys -}}
{{- if or (ne (len $secrets.volume) 1) (not (or (hasKey $secrets.volume "secret") (hasKey $secrets.volume "csi") (hasKey $secrets.volume "projected"))) -}}{{- fail "attachments.storageSecrets.volume must contain one Secret, CSI or projected VolumeSource without name" -}}{{- end -}}
{{- $path := $secrets.mountPath -}}
{{- if not (and (kindIs "string" $path) (regexMatch "^/([A-Za-z0-9_-][A-Za-z0-9._-]*)(/[A-Za-z0-9_-][A-Za-z0-9._-]*)*$" $path)) -}}{{- fail "attachments.storageSecrets.mountPath must be an absolute non-root path without traversal" -}}{{- end -}}
{{- range list .Values.secrets.mountPath "/etc/push" "/var/run/secrets" "/data" "/operator-accounts" $a.store.objectStore.mountPath -}}
{{- if or (eq $path .) (hasPrefix (printf "%s/" .) $path) (hasPrefix (printf "%s/" $path) .) -}}{{- fail "attachments.storageSecrets.mountPath must not overlap application keys or reserved mounts" -}}{{- end -}}
{{- end -}}
{{- range splitList "\n" $keys -}}
{{- $filename := index $.Values.secrets.files . -}}
{{- if not (and (kindIs "string" $filename) (regexMatch "^[A-Za-z0-9._-]+$" $filename) (ne $filename ".") (not (hasPrefix ".." $filename))) -}}{{- fail (printf "secrets.files.%s needs a filename without traversal" .) -}}{{- end -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "map" $a.store.objectStore.volume) -}}{{- fail "attachments.store.objectStore.volume must be a VolumeSource map" -}}{{- end -}}
{{- if $a.store.objectStore.volume -}}
{{- $path := $a.store.objectStore.mountPath -}}
{{- if not (and (kindIs "string" $path) (regexMatch "^/([A-Za-z0-9_-][A-Za-z0-9._-]*)(/[A-Za-z0-9_-][A-Za-z0-9._-]*)*$" $path)) -}}{{- fail "attachments.store.objectStore.mountPath must be an absolute non-root path without traversal" -}}{{- end -}}
{{- if or (hasKey $a.store.objectStore.volume "name") (ne (len $a.store.objectStore.volume) 1) -}}{{- fail "attachments.store.objectStore.volume must contain one VolumeSource without name" -}}{{- end -}}
{{- range list .Values.secrets.mountPath $secrets.mountPath "/etc/push" "/var/run/secrets" "/data" "/operator-accounts" -}}
{{- if or (eq $path .) (hasPrefix (printf "%s/" .) $path) (hasPrefix (printf "%s/" $path) .) -}}{{- fail "attachments.store.objectStore.mountPath must not overlap application keys or reserved mounts" -}}{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "push.attachmentStorageEnv" -}}
{{- $a := .Values.attachments -}}
{{- if or (ne $a.store.type "postgres") $a.encryption.keyProvider $a.encryption.legacyPlaintext $a.store.postgresFallback }}
- name: PUSH_ATTACHMENT_STORE
  value: {{ ternary "object-store" "postgres" (eq $a.store.type "objectStore") | quote }}
{{- range $name, $value := dict
  "PUSH_ATTACHMENT_STORE_URL" $a.store.objectStore.url
  "PUSH_ATTACHMENT_STORE_PREFIX" $a.store.objectStore.prefix
  "PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT" $a.store.objectStore.azure.accountName
  "PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT" $a.store.objectStore.azure.endpoint
  "PUSH_ATTACHMENT_STORE_S3_REGION" $a.store.objectStore.s3.region
  "PUSH_ATTACHMENT_STORE_S3_ENDPOINT" $a.store.objectStore.s3.endpoint
  "PUSH_ATTACHMENT_KEY_PROVIDER" $a.encryption.keyProvider
  "PUSH_ATTACHMENT_KEY_ID" $a.encryption.keyId }}
{{- if $value }}
- name: {{ $name }}
  value: {{ $value | quote }}
{{- end }}
{{- end }}
{{- range $name, $value := dict
  "PUSH_ATTACHMENT_STORE_S3_PATH_STYLE" $a.store.objectStore.s3.pathStyle
  "PUSH_ATTACHMENT_STORE_ALLOW_HTTP" $a.store.objectStore.allowHttp
  "PUSH_ATTACHMENT_ALLOW_UNENCRYPTED" $a.encryption.allowUnencrypted
  "PUSH_ATTACHMENT_LEGACY_PLAINTEXT" $a.encryption.legacyPlaintext
  "PUSH_ATTACHMENT_POSTGRES_FALLBACK" $a.store.postgresFallback }}
- name: {{ $name }}
  value: {{ $value | quote }}
{{- end }}
{{- range $setting := list
  (list "PUSH_ATTACHMENT_SEGMENT_BYTES" "segmentBytes" $a.encryption.segmentBytes)
  (list "PUSH_ATTACHMENT_KEK_MIN_RSA_BITS" "minRsaBits" $a.encryption.minRsaBits)
  (list "PUSH_ATTACHMENT_DEK_CACHE" "dekCache.size" $a.encryption.dekCache.size)
  (list "PUSH_ATTACHMENT_DEK_CACHE_TTL_S" "dekCache.ttlSeconds" $a.encryption.dekCache.ttlSeconds) }}
- name: {{ index $setting 0 }}
  value: {{ include "push.intEnv" (dict "name" (printf "attachments.encryption.%s" (index $setting 1)) "value" (index $setting 2)) }}
{{- end }}
{{- with $a.encryption.unwrapKeyIds }}
- name: PUSH_ATTACHMENT_KEY_UNWRAP_IDS
  value: {{ join "," . | quote }}
{{- end }}
{{- if eq $a.encryption.keyProvider "local" }}
- name: PUSH_ATTACHMENT_KEY_FILE
  value: {{ printf "%s/%s" $a.storageSecrets.mountPath (index .Values.secrets.files "attachment-kek") | quote }}
{{- if $a.encryption.localSecondary }}
- name: PUSH_ATTACHMENT_KEY_FILE_SECONDARY
  value: {{ printf "%s/%s" $a.storageSecrets.mountPath (index .Values.secrets.files "attachment-kek-secondary") | quote }}
{{- end }}
{{- end }}
{{- if $a.store.objectStore.s3.staticCredentials }}
- name: PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE
  value: {{ printf "%s/%s" $a.storageSecrets.mountPath (index .Values.secrets.files "attachment-s3-access-key") | quote }}
- name: PUSH_ATTACHMENT_STORE_S3_SECRET_KEY_FILE
  value: {{ printf "%s/%s" $a.storageSecrets.mountPath (index .Values.secrets.files "attachment-s3-secret-key") | quote }}
{{- end }}
{{- end }}
{{- end -}}

{{- define "push.attachmentStorageMounts" -}}
{{- if include "push.attachmentStorageKeys" . }}
- name: attachment-storage-keys
  mountPath: {{ .Values.attachments.storageSecrets.mountPath | quote }}
  readOnly: true
{{- end }}
{{- if and .Values.attachments.enabled (eq .Values.attachments.store.type "objectStore") .Values.attachments.store.objectStore.volume }}
- name: attachment-bytes
  mountPath: {{ .Values.attachments.store.objectStore.mountPath | quote }}
{{- end }}
{{- end -}}

{{- define "push.attachmentStorageVolumes" -}}
{{- if include "push.attachmentStorageKeys" . }}
- name: attachment-storage-keys
  {{- toYaml .Values.attachments.storageSecrets.volume | nindent 2 }}
{{- end }}
{{- if and .Values.attachments.enabled (eq .Values.attachments.store.type "objectStore") }}
{{- with .Values.attachments.store.objectStore.volume }}
- name: attachment-bytes
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end -}}
{{- end -}}
