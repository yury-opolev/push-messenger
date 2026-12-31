{{/*
Fails unless auth.computers keeps its limits: auth-svc would not start. The numbers are whole.
*/}}
{{- define "push.checkComputers" -}}
{{- $computers := .Values.auth.computers -}}
{{- if not (kindIs "bool" $computers.enabled) -}}
{{- fail "auth.computers.enabled must be a boolean" -}}
{{- end -}}
{{- $least := dict "perPerson" 1 "unusedDays" 1 "ownerSignInDays" 0 "openSessions" 1 "newSessionsPerHour" 1 "sessionArchiveDays" 1 -}}
{{- $most := dict "perPerson" 100 "unusedDays" 3650 "ownerSignInDays" 3650 "openSessions" 1000 "newSessionsPerHour" 1000 "sessionArchiveDays" 3650 -}}
{{- range $name := list "perPerson" "unusedDays" "ownerSignInDays" "openSessions" "newSessionsPerHour" "sessionArchiveDays" -}}
{{- $number := index $computers $name -}}
{{- if not (and (has (kindOf $number) (list "float64" "int64" "int")) (eq (float64 $number) (float64 (int64 $number)))) -}}
{{- fail (printf "auth.computers.%s must be a whole number" $name) -}}
{{- end -}}
{{- if or (lt (int $number) (int (index $least $name))) (gt (int $number) (int (index $most $name))) -}}
{{- fail (printf "auth.computers.%s must be from %d to %d" $name (int (index $least $name)) (int (index $most $name))) -}}
{{- end -}}
{{- end -}}
{{- $url := toString $computers.webUrl -}}
{{- if and $url (not (regexMatch "^https://[!-~]+$" $url)) -}}
{{- fail "auth.computers.webUrl must be empty or an https:// address without a query or a fragment" -}}
{{- end -}}
{{- if not (kindIs "bool" $computers.typedCodes) -}}
{{- fail "auth.computers.typedCodes must be a boolean" -}}
{{- end -}}
{{- if and (not $computers.typedCodes) (not $url) -}}
{{- fail "auth.computers.typedCodes=false needs auth.computers.webUrl: no way to connect a computer would be left" -}}
{{- end -}}
{{- if regexMatch "[?#]" $url -}}
{{- fail "auth.computers.webUrl must be empty or an https:// address without a query or a fragment" -}}
{{- end -}}
{{- end -}}

{{/* auth-svc's variables for computers, as env list entries; nothing unless they are on. */}}
{{- define "push.computersEnv" -}}
{{- with .Values.auth.computers }}
{{- if .enabled }}
- name: PUSH_COMPUTERS
  value: "1"
- name: PUSH_COMPUTERS_PER_USER
  value: {{ int .perPerson | quote }}
- name: PUSH_COMPUTER_UNUSED_DAYS
  value: {{ int .unusedDays | quote }}
- name: PUSH_COMPUTER_OWNER_SIGN_IN_DAYS
  value: {{ int .ownerSignInDays | quote }}
- name: PUSH_COMPUTER_OPEN_SESSIONS
  value: {{ int .openSessions | quote }}
- name: PUSH_COMPUTER_NEW_SESSIONS_PER_HOUR
  value: {{ int .newSessionsPerHour | quote }}
- name: PUSH_COMPUTER_SESSION_ARCHIVE_DAYS
  value: {{ int .sessionArchiveDays | quote }}
- name: PUSH_COMPUTER_TYPED_CODES
  value: {{ ternary "1" "0" .typedCodes | quote }}
{{- with .webUrl }}
- name: PUSH_COMPUTER_WEB_URL
  value: {{ . | quote }}
{{- end }}
{{- end }}
{{- end }}
{{- end -}}
