{{/*
Forwarding sinks of push-audit (audit.sink.export, docs/audit-trail.md "Forwarding sinks"):
the credentials from keys of the consumer Secret, the extra authorities and the egress.
Nothing renders unless auditService.enabled is true and a sink names a key or a bundle.
*/}}

{{/* Fails for forward settings push-audit would not use safely. */}}
{{- define "push.checkAuditForward" -}}
{{- $forward := .Values.auditService.forward -}}
{{- if not (kindIs "map" $forward) -}}{{- fail "auditService.forward must be a map" -}}{{- end -}}
{{- include "push.auditKeys" (dict "map" $forward "path" "auditService.forward" "keys" (list "caConfigMap" "egress")) -}}
{{- if not (kindIs "string" $forward.caConfigMap) -}}{{- fail "auditService.forward.caConfigMap must be a ConfigMap name" -}}{{- end -}}
{{- if and $forward.caConfigMap (not (regexMatch "^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$" $forward.caConfigMap)) -}}
{{- fail "auditService.forward.caConfigMap must be a ConfigMap name" -}}
{{- end -}}
{{- if not (kindIs "slice" $forward.egress) -}}{{- fail "auditService.forward.egress must be a list" -}}{{- end -}}
{{- range $forward.egress -}}
{{- if not (kindIs "map" .) -}}{{- fail "auditService.forward.egress entries must be maps with a cidr and a port" -}}{{- end -}}
{{- include "push.auditKeys" (dict "map" . "path" "auditService.forward.egress" "keys" (list "cidr" "port")) -}}
{{- $port := ternary (float64 .port) 0.0 (or (kindIs "float64" .port) (kindIs "int64" .port) (kindIs "int" .port)) -}}
{{- if or (not (kindIs "string" .cidr)) (empty .cidr) (lt $port 1.0) (gt $port 65535.0) (ne $port (floor $port)) -}}
{{- fail "auditService.forward.egress entries need a cidr and a port from 1 to 65535" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* The credential of each sink that names a key, and the extra authorities. */}}
{{- define "push.auditForwardEnv" -}}
{{- range $index, $sink := .Values.audit.sink.export }}
{{- with $sink.secretKey }}
- name: {{ printf "PUSH_AUDIT_FORWARD_SECRET_%d" $index }}
  valueFrom:
    secretKeyRef:
      name: {{ include "push.secretName" $ }}
      key: {{ . | quote }}
{{- end }}
{{- end }}
{{- if .Values.auditService.forward.caConfigMap }}
- name: PUSH_AUDIT_FORWARD_CA_FILE
  value: /etc/push/audit-forward-ca/ca.crt
{{- end }}
{{- end -}}

{{- define "push.auditForwardMount" -}}
{{- if .Values.auditService.forward.caConfigMap }}
- name: audit-forward-ca
  mountPath: /etc/push/audit-forward-ca
  readOnly: true
{{- end }}
{{- end -}}

{{- define "push.auditForwardVolume" -}}
{{- with .Values.auditService.forward.caConfigMap }}
- name: audit-forward-ca
  configMap:
    name: {{ . | quote }}
    items:
      - key: ca.crt
        path: ca.crt
{{- end }}
{{- end -}}

{{/* Egress rules of the sinks: the addresses and ports that auditService.forward.egress lists. */}}
{{- define "push.auditForwardEgress" -}}
{{- $rules := list -}}
{{- range .Values.auditService.forward.egress -}}
{{- $rules = append $rules (dict "cidr" .cidr "port" (int .port)) -}}
{{- end -}}
{{- toJson $rules -}}
{{- end -}}
