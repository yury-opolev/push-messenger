{{/*
Checks gateway.limits: the ranges that the gateway accepts at its start
(crates/push-gateway/src/limits_config.rs).
*/}}
{{- define "push.checkGatewayLimits" -}}
{{- $limits := .Values.gateway.limits -}}
{{- range $limit := list (list "readsPerMinute" 60 100000) (list "changesPerMinute" 10 10000) (list "unidentifiedConnections" 10 100000) (list "unidentifiedConnectionsPerAddress" 1 99999) -}}
{{- $name := index $limit 0 -}}
{{- include "push.checkInteger" (dict "name" (printf "gateway.limits.%s" $name) "value" (index $limits $name) "min" (index $limit 1) "max" (index $limit 2)) -}}
{{- end -}}
{{- if ge (int64 $limits.unidentifiedConnectionsPerAddress) (int64 $limits.unidentifiedConnections) -}}
{{- fail "gateway.limits.unidentifiedConnectionsPerAddress must be below gateway.limits.unidentifiedConnections" -}}
{{- end -}}
{{- end -}}

{{/* The gateway's variables for its limits, as env list entries. */}}
{{- define "push.gatewayLimitsEnv" -}}
{{- with .Values.gateway.limits -}}
- name: PUSH_LIMIT_READS_PER_MINUTE
  value: {{ int64 .readsPerMinute | quote }}
- name: PUSH_LIMIT_CHANGES_PER_MINUTE
  value: {{ int64 .changesPerMinute | quote }}
- name: PUSH_LIMIT_UNIDENTIFIED
  value: {{ int64 .unidentifiedConnections | quote }}
- name: PUSH_LIMIT_UNIDENTIFIED_PER_ADDRESS
  value: {{ int64 .unidentifiedConnectionsPerAddress | quote }}
{{- end -}}
{{- end -}}
