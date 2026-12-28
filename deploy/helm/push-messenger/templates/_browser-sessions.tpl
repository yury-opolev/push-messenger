{{/*
Fails unless auth.browserSessions keeps its limits: auth-svc would not start. The hours are
whole numbers, idleHours from 1 to 2160 and longestHours from idleHours to 8760.
*/}}
{{- define "push.checkBrowserSessions" -}}
{{- $sessions := .Values.auth.browserSessions -}}
{{- if not (kindIs "bool" $sessions.enabled) -}}
{{- fail "auth.browserSessions.enabled must be a boolean" -}}
{{- end -}}
{{- range $name := list "idleHours" "longestHours" -}}
{{- $hours := index $sessions $name -}}
{{- if not (and (has (kindOf $hours) (list "float64" "int64" "int")) (eq (float64 $hours) (float64 (int64 $hours)))) -}}
{{- fail (printf "auth.browserSessions.%s must be a whole number of hours" $name) -}}
{{- end -}}
{{- end -}}
{{- $idle := int64 $sessions.idleHours -}}
{{- $longest := int64 $sessions.longestHours -}}
{{- if or (lt $idle 1) (gt $idle 2160) -}}
{{- fail "auth.browserSessions.idleHours must be from 1 to 2160" -}}
{{- end -}}
{{- if or (lt $longest $idle) (gt $longest 8760) -}}
{{- fail "auth.browserSessions.longestHours must be from idleHours to 8760" -}}
{{- end -}}
{{- end -}}
