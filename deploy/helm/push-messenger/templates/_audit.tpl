{{/*
Audit trail settings (docs/audit-trail.md). The checks and their words match push-audit
(crates/push-audit/src/validate.rs); deploy/helm/test-audit.py runs the shared cases.
*/}}

{{/* Fails on a key that push-audit does not know. */}}
{{- define "push.auditKeys" -}}
{{- $path := .path -}}
{{- $known := .keys -}}
{{- if not (kindIs "map" .map) -}}{{- fail (printf "%s must be a map" $path) -}}{{- end -}}
{{- range $key, $_ := .map -}}
{{- if not (has $key $known) -}}{{- fail (printf "%s: unknown field `%s`" $path $key) -}}{{- end -}}
{{- end -}}
{{- end -}}

{{/* Fails unless the value is one of the words. */}}
{{- define "push.auditChoice" -}}
{{- include "push.auditType" (dict "path" .path "value" .value "kind" "string") -}}
{{- if not (has .value .words) -}}{{- fail (printf "%s: unknown value %q" .path (toString .value)) -}}{{- end -}}
{{- end -}}

{{/*
Fails unless the value is null or a positive whole number up to .max. Helm holds numbers as
floats; the bounds of push-audit (MAX_DAYS_OR_GB, MAX_RECORDS) keep them exact.
*/}}
{{- define "push.auditPositive" -}}
{{- $value := .value -}}
{{- if not (kindIs "invalid" $value) -}}
{{- $valid := or (kindIs "float64" $value) (kindIs "int64" $value) (kindIs "int" $value) -}}
{{- if $valid -}}{{- $valid = and (le (float64 $value) (float64 .max)) (eq (float64 $value) (float64 (int64 $value))) (gt (int64 $value) 0) -}}{{- end -}}
{{- if not $valid -}}{{- fail (printf "%s must be a positive whole number up to %d" .path .max) -}}{{- end -}}
{{- end -}}
{{- end -}}

{{/* Fails unless the value is null or of the kind, bool or string, that push-audit reads. */}}
{{- define "push.auditType" -}}
{{- if not (or (kindIs "invalid" .value) (kindIs .kind .value)) -}}
{{- fail (printf "%s: invalid type %s, expected a %s" .path (kindOf .value) (ternary "boolean" "string" (eq .kind "bool"))) -}}
{{- end -}}
{{- end -}}

{{/* Whether a primary sink is set. An empty map counts: push-audit then asks for its fields. */}}
{{- define "push.auditHasPrimary" -}}
{{- if not (kindIs "invalid" .Values.audit.sink.primary) -}}true{{- end -}}
{{- end -}}

{{/* Fails when the value is null or empty. */}}
{{- define "push.auditRequired" -}}
{{- if empty .value -}}{{- fail (printf "%s is required" .path) -}}{{- end -}}
{{- end -}}

{{- define "push.checkAuditKeys" -}}
{{- $a := .Values.audit -}}
{{- include "push.auditKeys" (dict "map" $a "path" "audit" "keys" (list "enabled" "scope" "content" "include" "attachments" "optOut" "retention" "erasure" "sink" "hot" "quota" "tiering" "onSinkFailure" "buffer" "exports" "backfill")) -}}
{{- include "push.auditKeys" (dict "map" $a.optOut "path" "audit.optOut" "keys" (list "people" "agents")) -}}
{{- include "push.auditKeys" (dict "map" $a.retention "path" "audit.retention" "keys" (list "days" "deletedAccountDays" "legalHold")) -}}
{{- include "push.auditKeys" (dict "map" $a.sink "path" "audit.sink" "keys" (list "primary" "format" "export")) -}}
{{- if include "push.auditHasPrimary" . -}}
{{- include "push.auditKeys" (dict "map" $a.sink.primary "path" "audit.sink.primary" "keys" (list "type" "provider" "container" "keyRef")) -}}
{{- end -}}
{{- if not (kindIs "slice" $a.sink.export) -}}{{- fail "audit.sink.export must be a list" -}}{{- end -}}
{{- range $a.sink.export -}}
{{- include "push.auditKeys" (dict "map" . "path" "audit.sink.export" "keys" (list "type" "endpoint" "secretKey")) -}}
{{- end -}}
{{- include "push.auditKeys" (dict "map" $a.hot "path" "audit.hot" "keys" (list "backend" "postgres" "tables" "days" "maxGb" "rehydrateMaxGb" "rehydrateTtlDays")) -}}
{{- include "push.auditKeys" (dict "map" $a.hot.postgres "path" "audit.hot.postgres" "keys" (list "host" "database" "auth")) -}}
{{- include "push.auditKeys" (dict "map" $a.hot.tables "path" "audit.hot.tables" "keys" (list "provider" "account" "auth")) -}}
{{- include "push.auditKeys" (dict "map" $a.quota "path" "audit.quota" "keys" (list "maxGb")) -}}
{{- include "push.auditKeys" (dict "map" $a.tiering "path" "audit.tiering" "keys" (list "coolAfterDays" "coldAfterDays" "archiveAfterDays")) -}}
{{- include "push.auditKeys" (dict "map" $a.buffer "path" "audit.buffer" "keys" (list "maxRecords")) -}}
{{- include "push.auditKeys" (dict "map" $a.exports "path" "audit.exports" "keys" (list "allowedTargets" "expiryDays" "label")) -}}
{{- end -}}

{{/*
Helm drops a key set to null, and push-audit would then take its default. Settings without a
null value must therefore stay present; the chart defaults supply them.
*/}}
{{- define "push.checkAuditPresent" -}}
{{- $a := .Values.audit -}}
{{- range $field := list
  (list "audit.enabled" $a "enabled" "boolean")
  (list "audit.scope" $a "scope" "string")
  (list "audit.content" $a "content" "string")
  (list "audit.include" $a "include" "sequence")
  (list "audit.attachments" $a "attachments" "string")
  (list "audit.optOut.people" $a.optOut "people" "string")
  (list "audit.optOut.agents" $a.optOut "agents" "string")
  (list "audit.retention.legalHold" $a.retention "legalHold" "boolean")
  (list "audit.erasure" $a "erasure" "string")
  (list "audit.sink.format" $a.sink "format" "string")
  (list "audit.sink.export" $a.sink "export" "sequence")
  (list "audit.hot.backend" $a.hot "backend" "string")
  (list "audit.hot.postgres.database" $a.hot.postgres "database" "string")
  (list "audit.hot.postgres.auth" $a.hot.postgres "auth" "string")
  (list "audit.hot.tables.provider" $a.hot.tables "provider" "string")
  (list "audit.hot.tables.auth" $a.hot.tables "auth" "string")
  (list "audit.onSinkFailure" $a "onSinkFailure" "string")
  (list "audit.exports.allowedTargets" $a.exports "allowedTargets" "sequence")
  (list "audit.exports.label" $a.exports "label" "string")
  (list "audit.backfill" $a "backfill" "boolean") -}}
{{- if kindIs "invalid" (index (index $field 1) (index $field 2)) -}}
{{- fail (printf "%s: invalid type: null, expected a %s" (index $field 0) (index $field 3)) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditTypes" -}}
{{- $a := .Values.audit -}}
{{- $types := list
  (list "audit.enabled" $a.enabled "bool")
  (list "audit.retention.legalHold" $a.retention.legalHold "bool")
  (list "audit.backfill" $a.backfill "bool")
  (list "audit.hot.postgres.host" $a.hot.postgres.host "string")
  (list "audit.hot.postgres.database" $a.hot.postgres.database "string")
  (list "audit.hot.tables.account" $a.hot.tables.account "string")
  (list "audit.exports.label" $a.exports.label "string") -}}
{{- if include "push.auditHasPrimary" . -}}
{{- $types = append $types (list "audit.sink.primary.container" $a.sink.primary.container "string") -}}
{{- $types = append $types (list "audit.sink.primary.keyRef" $a.sink.primary.keyRef "string") -}}
{{- end -}}
{{- range $a.sink.export -}}
{{- $types = append $types (list "audit.sink.export.endpoint" .endpoint "string") -}}
{{- $types = append $types (list "audit.sink.export.secretKey" .secretKey "string") -}}
{{- end -}}
{{- if not (kindIs "slice" $a.exports.allowedTargets) -}}{{- fail "audit.exports.allowedTargets must be a list" -}}{{- end -}}
{{- range $a.exports.allowedTargets -}}
{{- $types = append $types (list "audit.exports.allowedTargets" . "string") -}}
{{- end -}}
{{- range $types -}}
{{- include "push.auditType" (dict "path" (index . 0) "value" (index . 1) "kind" (index . 2)) -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditChoices" -}}
{{- $a := .Values.audit -}}
{{- $choices := list
  (list "audit.scope" $a.scope (list "all" "agents"))
  (list "audit.content" $a.content (list "full" "metadata"))
  (list "audit.attachments" $a.attachments (list "bytes" "hash" "metadata"))
  (list "audit.optOut" $a.optOut.people (list "disallowed" "allowed"))
  (list "audit.optOut" $a.optOut.agents (list "disallowed" "allowed"))
  (list "audit.erasure" $a.erasure (list "none" "cryptoShred"))
  (list "audit.sink.format" $a.sink.format (list "jsonl" "parquet"))
  (list "audit.hot.backend" $a.hot.backend (list "postgres" "tables" "none"))
  (list "audit.hot.postgres.auth" $a.hot.postgres.auth (list "password" "entra"))
  (list "audit.hot.tables.provider" $a.hot.tables.provider (list "azure"))
  (list "audit.hot.tables.auth" $a.hot.tables.auth (list "workloadIdentity" "key"))
  (list "audit.onSinkFailure" $a.onSinkFailure (list "buffer" "failClosed")) -}}
{{- if not (kindIs "slice" $a.include) -}}{{- fail "audit.include must be a list" -}}{{- end -}}
{{- range $a.include -}}
{{- $choices = append $choices (list "audit.include" . (list "messages" "edits" "deletes" "system" "attachments" "calls" "agentActions")) -}}
{{- end -}}
{{- if include "push.auditHasPrimary" . -}}
{{- with $a.sink.primary -}}
{{- $choices = append $choices (list "audit.sink.primary.type" (ternary .type "immutableBlob" (hasKey . "type")) (list "immutableBlob")) -}}
{{- if not (kindIs "invalid" .provider) -}}
{{- $choices = append $choices (list "audit.sink.primary.provider" .provider (list "azure" "s3" "gcs")) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- range $a.sink.export -}}
{{- $choices = append $choices (list "audit.sink.export.type" .type (list "otlp" "syslog" "webhook")) -}}
{{- end -}}
{{- range $choices -}}
{{- include "push.auditChoice" (dict "path" (index . 0) "value" (index . 1) "words" (index . 2)) -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditNumbers" -}}
{{- $a := .Values.audit -}}
{{- range $number := list
  (list "audit.retention.days" $a.retention.days false)
  (list "audit.retention.deletedAccountDays" $a.retention.deletedAccountDays false)
  (list "audit.hot.days" $a.hot.days true)
  (list "audit.hot.maxGb" $a.hot.maxGb false)
  (list "audit.hot.rehydrateMaxGb" $a.hot.rehydrateMaxGb true)
  (list "audit.hot.rehydrateTtlDays" $a.hot.rehydrateTtlDays true)
  (list "audit.quota.maxGb" $a.quota.maxGb true)
  (list "audit.tiering.coolAfterDays" $a.tiering.coolAfterDays false)
  (list "audit.tiering.coldAfterDays" $a.tiering.coldAfterDays false)
  (list "audit.tiering.archiveAfterDays" $a.tiering.archiveAfterDays false)
  (list "audit.buffer.maxRecords" $a.buffer.maxRecords true)
  (list "audit.exports.expiryDays" $a.exports.expiryDays true) -}}
{{- if and (index $number 2) (kindIs "invalid" (index $number 1)) -}}{{- fail (printf "%s is required" (index $number 0)) -}}{{- end -}}
{{- include "push.auditPositive" (dict "path" (index $number 0) "value" (index $number 1) "max" (ternary 1000000000 1000000 (eq (index $number 0) "audit.buffer.maxRecords"))) -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditRules" -}}
{{- $a := .Values.audit -}}
{{- $primary := include "push.auditHasPrimary" . -}}
{{- if and $a.enabled (not $primary) -}}{{- fail "audit.enabled requires audit.sink.primary" -}}{{- end -}}
{{- if or $a.enabled $primary -}}
{{- include "push.auditRequired" (dict "path" "audit.retention.days" "value" $a.retention.days) -}}
{{- include "push.auditRequired" (dict "path" "audit.retention.deletedAccountDays" "value" $a.retention.deletedAccountDays) -}}
{{- end -}}
{{- if and $a.enabled (empty $a.include) -}}{{- fail "audit.include must name at least one event family" -}}{{- end -}}
{{- if and (eq $a.content "metadata") (eq $a.attachments "bytes") -}}
{{- fail "audit.content metadata cannot keep attachment bytes; set audit.attachments to hash or metadata" -}}
{{- end -}}
{{- if and (not (kindIs "invalid" $a.retention.days)) (gt (float64 $a.hot.days) (float64 $a.retention.days)) -}}
{{- fail "audit.hot.days must not exceed audit.retention.days" -}}
{{- end -}}
{{- if and (eq $a.erasure "none") (ne $a.hot.backend "none") (not (kindIs "invalid" $a.retention.deletedAccountDays)) (gt (float64 $a.hot.days) (float64 $a.retention.deletedAccountDays)) -}}
{{- fail "audit.hot.days must not exceed audit.retention.deletedAccountDays unless audit.erasure is cryptoShred" -}}
{{- end -}}
{{- $previous := 0.0 -}}
{{- range $age := list $a.tiering.coolAfterDays $a.tiering.coldAfterDays $a.tiering.archiveAfterDays -}}
{{- if not (kindIs "invalid" $age) -}}
{{- if le (float64 $age) $previous -}}{{- fail "audit.tiering ages must increase: coolAfterDays, coldAfterDays, then archiveAfterDays" -}}{{- end -}}
{{- $previous = float64 $age -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* A forwarding sink: TLS only, and a credential named by key, never given. */}}
{{- define "push.checkAuditExport" -}}
{{- include "push.auditRequired" (dict "path" "audit.sink.export.endpoint" "value" .endpoint) -}}
{{- if or (contains "?" .endpoint) (contains "#" .endpoint) (regexMatch "^([^/]*://)?[^/]*@" .endpoint) -}}
{{- fail "audit.sink.export.endpoint must not carry a query string, fragment or credentials" -}}
{{- end -}}
{{- if eq .type "syslog" -}}
{{- if not (regexMatch "^tls://([A-Za-z0-9.-]+|\\[[0-9A-Fa-f:.]+\\]):[0-9]+$" .endpoint) -}}
{{- fail "audit.sink.export.endpoint for syslog must be tls://host:port" -}}
{{- end -}}
{{- if hasKey . "secretKey" -}}{{- fail "audit.sink.export.secretKey is not allowed for syslog" -}}{{- end -}}
{{- else -}}
{{- if not (regexMatch "^https://[^/:]" .endpoint) -}}
{{- fail "audit.sink.export.endpoint for webhook and otlp must start with https://" -}}
{{- end -}}
{{- if and (eq .type "webhook") (not (hasKey . "secretKey")) -}}
{{- fail "audit.sink.export.secretKey is required for webhook" -}}
{{- end -}}
{{- end -}}
{{- if hasKey . "secretKey" -}}
{{- if not (regexMatch "^[a-z0-9-]{1,63}$" (toString .secretKey)) -}}
{{- fail "audit.sink.export.secretKey must be a key name of lowercase letters, digits and dashes, up to 63 characters" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAuditSinks" -}}
{{- $a := .Values.audit -}}
{{- if include "push.auditHasPrimary" . -}}
{{- $p := $a.sink.primary -}}
{{- include "push.auditRequired" (dict "path" "audit.sink.primary.provider" "value" $p.provider) -}}
{{- include "push.auditRequired" (dict "path" "audit.sink.primary.container" "value" $p.container) -}}
{{- include "push.auditRequired" (dict "path" "audit.sink.primary.keyRef" "value" $p.keyRef) -}}
{{- else if eq $a.onSinkFailure "failClosed" -}}
{{- fail "audit.onSinkFailure failClosed requires audit.sink.primary" -}}
{{- end -}}
{{- if eq $a.sink.format "parquet" -}}{{- fail "audit.sink.format parquet is not supported yet; use jsonl" -}}{{- end -}}
{{- range $a.sink.export -}}
{{- include "push.checkAuditExport" . -}}
{{- end -}}
{{- $host := $a.hot.postgres.host -}}
{{- if not (kindIs "invalid" $host) -}}
{{- if not (regexMatch "^([A-Za-z0-9.-]+|\\[[0-9A-Fa-f:.]+\\])(:[0-9]+)?$" $host) -}}
{{- fail "audit.hot.postgres.host must be a host name with an optional port" -}}
{{- end -}}
{{- end -}}
{{- if and (eq $a.erasure "cryptoShred") (ne $a.hot.backend "postgres") -}}
{{- fail "audit.erasure cryptoShred requires audit.hot.backend postgres, which keeps the data keys" -}}
{{- end -}}
{{- if and (eq $a.hot.backend "tables") (empty $a.hot.tables.account) -}}
{{- fail "audit.hot.tables.account is required when audit.hot.backend is tables" -}}
{{- end -}}
{{- range $a.exports.allowedTargets -}}
{{- if empty . -}}{{- fail "audit.exports.allowedTargets must contain nonempty targets" -}}{{- end -}}
{{- if and (contains "://" .) (or (contains "?" .) (contains "#" .) (regexMatch "^[^/]*://[^/?#]*@" .)) -}}
{{- fail "audit.exports.allowedTargets must not carry a query string, fragment or credentials" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "push.checkAudit" -}}
{{- include "push.checkAuditKeys" . -}}
{{- include "push.checkAuditPresent" . -}}
{{- include "push.checkAuditTypes" . -}}
{{- include "push.checkAuditChoices" . -}}
{{- include "push.checkAuditNumbers" . -}}
{{- include "push.checkAuditRules" . -}}
{{- include "push.checkAuditSinks" . -}}
{{- end -}}

{{/*
The audit.json payload. A null the user sets removes the key from the values, so the
settings whose push-audit default is not null are written out as null again.
*/}}
{{- define "push.auditPayload" -}}
{{- $a := deepCopy .Values.audit -}}
{{- range $pair := list (list $a.hot "maxGb") (list $a.tiering "coolAfterDays") (list $a.tiering "coldAfterDays") -}}
{{- if not (hasKey (index $pair 0) (index $pair 1)) -}}{{- $_ := set (index $pair 0) (index $pair 1) nil -}}{{- end -}}
{{- end -}}
{{- toJson $a -}}
{{- end -}}
