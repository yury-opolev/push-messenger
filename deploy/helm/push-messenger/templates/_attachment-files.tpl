{{/*
Files besides images (attachments.files, attachments.quota, attachments.hashBlocklist;
docs/attachments.md): validation and message-svc's variables. The limits are the ones
message-svc enforces at start (crates/push-message-svc/src/files_config.rs): a value the
chart accepts, the service accepts too. crates/push-message-svc/tests/fixtures/file-configs.json
holds the cases both sides read.
*/}}

{{/* The groups a file policy accepts, as push_media::files::group_names lists them. */}}
{{- define "push.fileGroups" -}}
{{- join " " (list "7z" "archive" "audio" "csv" "executables" "gzip" "html" "image" "installers" "json" "log" "markdown" "office" "opendocument" "pdf" "scripts" "svg" "tar" "text" "video" "xml" "zip") -}}
{{- end -}}

{{/* A Kubernetes memory quantity (Ki, Mi, Gi, Ti, K, M, G, T or none) in bytes. */}}
{{- define "push.quantityBytes" -}}
{{- $text := ternary (printf "%d" (int64 .)) (toString .) (or (kindIs "float64" .) (kindIs "int64" .)) -}}
{{- $unit := regexReplaceAll `^[0-9.]+` $text "" -}}
{{- $scale := get (dict "" 1 "k" 1000 "K" 1000 "M" 1000000 "G" 1000000000 "T" 1000000000000 "Ki" 1024 "Mi" 1048576 "Gi" 1073741824 "Ti" 1099511627776) $unit -}}
{{- if or (eq (toString $scale) "") (not (regexMatch `^[0-9]+(\.[0-9]+)?[A-Za-z]*$` $text)) -}}
{{- fail (printf "messageSvc.resources.limits.memory %q is not a memory quantity" $text) -}}
{{- end -}}
{{- printf "%.0f" (mulf (float64 (regexFind `^[0-9]+(\.[0-9]+)?` $text)) (float64 $scale)) -}}
{{- end -}}

{{/* A list of file groups or exact media types. Arguments: name, value. */}}
{{- define "push.checkFileTypes" -}}
{{- if not (kindIs "slice" .value) -}}
{{- fail (printf "attachments.files.%s must be a list" .name) -}}
{{- end -}}
{{- $groups := splitList " " (include "push.fileGroups" .root) -}}
{{- range .value -}}
{{- $entry := lower (toString (trim (toString .))) -}}
{{- if not (or (has $entry $groups) (and (le (len $entry) 127) (regexMatch `^[a-z0-9!#$&^_.+-]+/[a-z0-9!#$&^_.+-]+$` $entry))) -}}
{{- fail (printf "attachments.files.%s: %q is neither a file group nor a media type" $.name $entry) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* Checks the file settings, also with files off. */}}
{{- define "push.checkAttachmentFiles" -}}
{{- $a := .Values.attachments -}}
{{- $files := $a.files -}}
{{- range $name, $value := dict "files.enabled" $files.enabled "files.overrideAlwaysDeny" $files.overrideAlwaysDeny "files.requireUploadDigest" $files.requireUploadDigest -}}
{{- if not (kindIs "bool" $value) -}}{{- fail (printf "attachments.%s must be true or false" $name) -}}{{- end -}}
{{- end -}}
{{- if not (has $files.policy (list "allowlist" "denylist" "any")) -}}
{{- fail "attachments.files.policy must be allowlist, denylist or any" -}}
{{- end -}}
{{- range $name := list "allow" "deny" "alwaysDeny" -}}
{{- include "push.checkFileTypes" (dict "root" $ "name" $name "value" (index $files $name)) -}}
{{- end -}}
{{- $postgres := eq $a.store.type "postgres" -}}
{{- $maxBytes := ternary 26214400 262144000 $postgres -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.maxBytes" "value" $files.maxBytes "min" 1 "max" $maxBytes) -}}
{{- include "push.checkInteger" (dict "name" "attachments.quota.perUserBytes" "value" $a.quota.perUserBytes "min" 0 "max" 1125899906842624) -}}
{{- if ne (int64 $files.bytesPerDay) 0 -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.bytesPerDay" "value" $files.bytesPerDay "min" $files.maxBytes "max" 1125899906842624) -}}
{{- end -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.maxConcurrentUploads" "value" $files.maxConcurrentUploads "min" 2 "max" 64) -}}
{{- if ge (int64 $a.uploadsPerUser) (min (int64 $a.maxConcurrentUploads) (int64 $files.maxConcurrentUploads)) -}}
{{- fail "attachments.uploadsPerUser must be below attachments.maxConcurrentUploads and attachments.files.maxConcurrentUploads" -}}
{{- end -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.maxPerMessage" "value" $files.maxPerMessage "min" 1 "max" 20) -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.uploadSessions.chunkBytes" "value" $files.uploadSessions.chunkBytes "min" 1048576 "max" 67108864) -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.uploadSessions.maxOpen" "value" $files.uploadSessions.maxOpen "min" 1 "max" 32) -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.uploadSessions.chunkRetries" "value" $files.uploadSessions.chunkRetries "min" 1 "max" 20) -}}
{{- include "push.checkInteger" (dict "name" "attachments.files.uploadSessions.ttlSeconds" "value" $files.uploadSessions.ttlSeconds "min" 60 "max" 604800) -}}
{{- include "push.checkAttachmentScan" . -}}
{{- include "push.checkAttachmentBlocklist" . -}}
{{- include "push.checkFileMemory" . -}}
{{- end -}}

{{/* Checks the content scan settings, also with scanning off. */}}
{{- define "push.checkAttachmentScan" -}}
{{- $scan := .Values.attachments.scan -}}
{{- if not (has $scan.mode (list "none" "hook")) -}}
{{- fail "attachments.scan.mode must be none or hook" -}}
{{- end -}}
{{- range $name, $value := dict "scan.images" $scan.images "scan.hook.allowHttp" $scan.hook.allowHttp -}}
{{- if not (kindIs "bool" $value) -}}{{- fail (printf "attachments.%s must be true or false" $name) -}}{{- end -}}
{{- end -}}
{{- include "push.checkInteger" (dict "name" "attachments.scan.concurrency" "value" $scan.concurrency "min" 1 "max" 32) -}}
{{- include "push.checkInteger" (dict "name" "attachments.scan.quarantineRetentionDays" "value" $scan.quarantineRetentionDays "min" 0 "max" 365) -}}
{{- include "push.checkInteger" (dict "name" "attachments.scan.hook.timeoutSeconds" "value" $scan.hook.timeoutSeconds "min" 1 "max" 3600) -}}
{{- include "push.checkInteger" (dict "name" "attachments.scan.hook.retries" "value" $scan.hook.retries "min" 0 "max" 10) -}}
{{- $secret := $scan.hook.tokenSecret -}}
{{- if ne (empty $secret.name) (empty $secret.key) -}}
{{- fail "attachments.scan.hook.tokenSecret needs both name and key, or neither" -}}
{{- end -}}
{{- if eq $scan.mode "hook" -}}
{{- $url := toString $scan.hook.url -}}
{{- if not $url -}}
{{- fail "attachments.scan.hook.url is required with attachments.scan.mode hook" -}}
{{- end -}}
{{- if not (or (regexMatch `^https://[^/[:space:]]+` $url) (and $scan.hook.allowHttp (regexMatch `^http://[^/[:space:]]+` $url))) -}}
{{- fail "attachments.scan.hook.url must be an https URL (http only with attachments.scan.hook.allowHttp)" -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- define "push.checkAttachmentBlocklist" -}}
{{- $list := .Values.attachments.hashBlocklist -}}
{{- include "push.checkInteger" (dict "name" "attachments.hashBlocklist.reloadSeconds" "value" $list.reloadSeconds "min" 1 "max" 3600) -}}
{{- if not (kindIs "slice" $list.digests) -}}{{- fail "attachments.hashBlocklist.digests must be a list" -}}{{- end -}}
{{- range $list.digests -}}
{{- if not (and (kindIs "string" .) (regexMatch `^[0-9A-Fa-f]{64}$` .)) -}}
{{- fail "attachments.hashBlocklist.digests must hold SHA-256 digests of 64 hex characters" -}}
{{- end -}}
{{- end -}}
{{- if and $list.digests $list.existingConfigMap -}}
{{- fail "attachments.hashBlocklist.digests and existingConfigMap are mutually exclusive" -}}
{{- end -}}
{{- if and $list.existingConfigMap (not (and (kindIs "string" $list.existingConfigMap) (regexMatch `^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$` $list.existingConfigMap))) -}}
{{- fail "attachments.hashBlocklist.existingConfigMap must be a ConfigMap name" -}}
{{- end -}}
{{- end -}}

{{/*
With files on, message-svc's memory limit must hold the image budget and the files in
flight: decodes x 12 x maxPixels + uploads x maxBytes + file uploads x min(files.maxBytes,
100 MiB) + 100 MiB. A file of declared length streams through bounded buffers; one without is
buffered up to 100 MiB. No limit set: nothing to check.
*/}}
{{- define "push.checkFileMemory" -}}
{{- $a := .Values.attachments -}}
{{- $limit := .Values.messageSvc.resources.limits.memory -}}
{{- if and $a.enabled $a.files.enabled $limit -}}
{{- $needed := add (mul (int64 $a.maxConcurrentDecodes) 12 (int64 $a.maxPixels)) (mul (int64 $a.maxConcurrentUploads) (int64 $a.maxBytes)) (mul (int64 $a.files.maxConcurrentUploads) (min (int64 $a.files.maxBytes) 104857600)) 104857600 -}}
{{- if lt (int64 (include "push.quantityBytes" $limit)) $needed -}}
{{- fail (printf "messageSvc.resources.limits.memory is below %d bytes: maxConcurrentDecodes x 12 x maxPixels + maxConcurrentUploads x maxBytes + files.maxConcurrentUploads x min(files.maxBytes, 100 MiB) + 100 MiB" $needed) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* The ConfigMap with the blocklist: the one named, or the one the chart renders. */}}
{{- define "push.blocklistConfigMap" -}}
{{- $list := .Values.attachments.hashBlocklist -}}
{{- if $list.existingConfigMap -}}
{{- $list.existingConfigMap -}}
{{- else if $list.digests -}}
{{- include "push.name" (dict "root" . "component" "attachment-blocklist") -}}
{{- end -}}
{{- end -}}

{{/* message-svc's variables for files, quota and the blocklist. */}}
{{- define "push.attachmentFilesEnv" -}}
{{- $a := .Values.attachments -}}
{{- $files := $a.files }}
- name: PUSH_ATTACHMENT_FILES_ENABLED
  value: {{ $files.enabled | quote }}
- name: PUSH_ATTACHMENT_FILES_POLICY
  value: {{ $files.policy | quote }}
- name: PUSH_ATTACHMENT_FILES_ALLOW
  value: {{ join "," $files.allow | quote }}
- name: PUSH_ATTACHMENT_FILES_DENY
  value: {{ join "," $files.deny | quote }}
- name: PUSH_ATTACHMENT_FILES_ALWAYS_DENY
  value: {{ join "," $files.alwaysDeny | quote }}
- name: PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY
  value: {{ $files.overrideAlwaysDeny | quote }}
- name: PUSH_ATTACHMENT_MAX_FILE_BYTES
  value: {{ int64 $files.maxBytes | quote }}
- name: PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES
  value: {{ int64 $a.quota.perUserBytes | quote }}
{{- if ne (int64 $files.bytesPerDay) 0 }}
- name: PUSH_ATTACHMENT_FILE_BYTES_PER_DAY
  value: {{ int64 $files.bytesPerDay | quote }}
{{- end }}
- name: PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE
  value: {{ int64 $files.maxPerMessage | quote }}
- name: PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST
  value: {{ $files.requireUploadDigest | quote }}
- name: PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS
  value: {{ int64 $files.maxConcurrentUploads | quote }}
- name: PUSH_ATTACHMENT_UPLOADS_PER_USER
  value: {{ int64 $a.uploadsPerUser | quote }}
- name: PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS
  value: {{ int64 $a.uploadStallSeconds | quote }}
- name: PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND
  value: {{ int64 $a.uploadMinBytesPerSecond | quote }}
- name: PUSH_ATTACHMENT_UPLOAD_CHUNK_BYTES
  value: {{ int64 $files.uploadSessions.chunkBytes | quote }}
- name: PUSH_ATTACHMENT_UPLOAD_MAX_OPEN_SESSIONS
  value: {{ int64 $files.uploadSessions.maxOpen | quote }}
- name: PUSH_ATTACHMENT_UPLOAD_CHUNK_RETRIES
  value: {{ int64 $files.uploadSessions.chunkRetries | quote }}
- name: PUSH_ATTACHMENT_UPLOAD_SESSION_TTL_SECONDS
  value: {{ int64 $files.uploadSessions.ttlSeconds | quote }}
{{- $scan := $a.scan }}
- name: PUSH_ATTACHMENT_SCAN_MODE
  value: {{ $scan.mode | quote }}
- name: PUSH_ATTACHMENT_SCAN_IMAGES
  value: {{ $scan.images | quote }}
- name: PUSH_ATTACHMENT_SCAN_CONCURRENCY
  value: {{ int64 $scan.concurrency | quote }}
- name: PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS
  value: {{ int64 $scan.quarantineRetentionDays | quote }}
- name: PUSH_ATTACHMENT_SCAN_ALLOW_HTTP
  value: {{ $scan.hook.allowHttp | quote }}
- name: PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS
  value: {{ int64 $scan.hook.timeoutSeconds | quote }}
- name: PUSH_ATTACHMENT_SCAN_RETRIES
  value: {{ int64 $scan.hook.retries | quote }}
{{- if eq $scan.mode "hook" }}
- name: PUSH_ATTACHMENT_SCAN_URL
  value: {{ $scan.hook.url | quote }}
{{- with $scan.hook.tokenSecret }}
{{- if .name }}
- name: PUSH_ATTACHMENT_SCAN_TOKEN
  valueFrom:
    secretKeyRef:
      name: {{ .name | quote }}
      key: {{ .key | quote }}
{{- end }}
{{- end }}
{{- end }}{{- if include "push.blocklistConfigMap" . }}
- name: PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE
  value: /etc/push/attachment-blocklist/sha256.txt
- name: PUSH_ATTACHMENT_HASH_BLOCKLIST_RELOAD_SECONDS
  value: {{ int64 $a.hashBlocklist.reloadSeconds | quote }}
{{- end }}
{{- end -}}

{{- define "push.attachmentBlocklistMounts" -}}
{{- if and .Values.attachments.enabled (include "push.blocklistConfigMap" .) }}
- name: attachment-blocklist
  mountPath: /etc/push/attachment-blocklist
  readOnly: true
{{- end }}
{{- end -}}

{{- define "push.attachmentBlocklistVolumes" -}}
{{- if and .Values.attachments.enabled (include "push.blocklistConfigMap" .) }}
- name: attachment-blocklist
  configMap:
    name: {{ include "push.blocklistConfigMap" . }}
{{- end }}
{{- end -}}
