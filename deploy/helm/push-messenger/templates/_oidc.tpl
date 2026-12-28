{{/*
Further OpenID sign-in providers (auth.signIn.oidc.providers, docs/openid-sign-in.md).
An empty list renders nothing at all.
*/}}
{{- define "push.oidcEnabled" -}}
{{- with .Values.auth.signIn.oidc -}}
{{- if .providers -}}true{{- end -}}
{{- end -}}
{{- end -}}

{{/*
PUSH_OIDC_PROVIDERS, under the names auth-svc reads; as env list entries. Kubernetes
expands $(NAME) and $$ in a value, so each $ is written as $$.
*/}}
{{- define "push.oidcEnv" -}}
{{- if include "push.oidcEnabled" . -}}
{{- $providers := list -}}
{{- range .Values.auth.signIn.oidc.providers -}}
{{- $providers = append $providers (dict "id" .id "issuer" .issuer "jwks_url" .jwksUrl "client_ids" .clientIds "max_session_hours" (int64 .maxSessionHours)) -}}
{{- end -}}
- name: PUSH_OIDC_PROVIDERS
  value: {{ toJson $providers | replace "$" "$$" | quote }}
{{- end -}}
{{- end -}}

{{/* Refuses at render time what auth-svc would refuse at start-up, or could not do. */}}
{{- define "push.checkOidc" -}}
{{- $oidc := .Values.auth.signIn.oidc -}}
{{- if not (kindIs "invalid" $oidc) -}}
{{- if not (kindIs "map" $oidc) -}}
{{- fail "auth.signIn.oidc must be a map" -}}
{{- end -}}
{{- range keys $oidc | sortAlpha -}}
{{- if ne . "providers" -}}
{{- fail (printf "auth.signIn.oidc: unknown field %q" .) -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "invalid" $oidc.providers) -}}
{{- if not (kindIs "slice" $oidc.providers) -}}
{{- fail "auth.signIn.oidc.providers must be a list" -}}
{{- end -}}
{{- if gt (len $oidc.providers) 5 -}}
{{- fail "auth.signIn.oidc.providers must hold at most 5 providers" -}}
{{- end -}}
{{- $seen := dict -}}
{{- range $index, $provider := $oidc.providers -}}
{{- include "push.checkOidcProvider" (dict "at" (printf "auth.signIn.oidc.providers: provider %d" (add1 $index)) "provider" $provider "seen" $seen) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- if include "push.oidcEnabled" . -}}
{{- include "push.checkOidcJoin" . -}}
{{- include "push.checkOidcEgress" . -}}
{{- end -}}
{{- end -}}

{{/*
One provider, by the rules of auth-svc. Errors name the field, never the value.
Arguments: at (the place in the list), provider, seen (the ids before this one).
*/}}
{{- define "push.checkOidcProvider" -}}
{{- $at := .at -}}
{{- $provider := .provider -}}
{{- if not (kindIs "map" $provider) -}}
{{- fail (printf "%s must be a map" $at) -}}
{{- end -}}
{{- $fields := list "id" "issuer" "jwksUrl" "clientIds" "maxSessionHours" -}}
{{- range keys $provider | sortAlpha -}}
{{- if not (has . $fields) -}}
{{- fail (printf "%s: unknown field %q" $at .) -}}
{{- end -}}
{{- end -}}
{{- range $fields -}}
{{- if not (hasKey $provider .) -}}
{{- fail (printf "%s: %s is missing" $at .) -}}
{{- end -}}
{{- end -}}
{{- $id := $provider.id -}}
{{- if not (and (kindIs "string" $id) (regexMatch `^[a-z][a-z0-9-]{0,31}$` $id)) -}}
{{- fail (printf "%s: id must be 1 to 32 lower-case letters, digits or -, and start with a letter" $at) -}}
{{- end -}}
{{- /* The built-in providers and the routes of auth-svc under /v1/auth/. */ -}}
{{- if has $id (list "entra" "entra-app" "agent-key" "signup" "verify" "login" "password" "refresh" "session" "jwks") -}}
{{- fail (printf "%s: id is taken by a part of this service: choose another" $at) -}}
{{- end -}}
{{- if hasKey .seen $id -}}
{{- fail (printf "%s: id is used twice" $at) -}}
{{- end -}}
{{- $_ := set .seen $id true -}}
{{- /* https://, a host without a user, no spaces, control characters or fragment; the issuer no query. */ -}}
{{- if not (and (kindIs "string" $provider.issuer) (regexMatch `^https://[^/\\?#@\pZ\x00-\x1f\x7f-\x9f]+([/\\][^?#\pZ\x00-\x1f\x7f-\x9f]*)?$` $provider.issuer) (regexMatch `^.{1,256}$` $provider.issuer)) -}}
{{- fail (printf "%s: issuer must be an https address of at most 256 characters, without a user, a query or a fragment" $at) -}}
{{- end -}}
{{- if not (and (kindIs "string" $provider.jwksUrl) (regexMatch `^https://[^/\\?#@\pZ\x00-\x1f\x7f-\x9f]+([/\\?][^#\pZ\x00-\x1f\x7f-\x9f]*)?$` $provider.jwksUrl)) -}}
{{- fail (printf "%s: jwksUrl must be an https address without a user or a fragment" $at) -}}
{{- end -}}
{{- $clientError := printf "%s: clientIds must be a list of at least one client id, each a text without spaces" $at -}}
{{- if not (and (kindIs "slice" $provider.clientIds) $provider.clientIds) -}}
{{- fail $clientError -}}
{{- end -}}
{{- range $provider.clientIds -}}
{{- if not (and (kindIs "string" .) (regexMatch `^[^\pZ\x00-\x1f\x7f-\x9f]+$` .)) -}}
{{- fail $clientError -}}
{{- end -}}
{{- end -}}
{{- $hours := $provider.maxSessionHours -}}
{{- if not (and (has (kindOf $hours) (list "float64" "int64" "int")) (eq (float64 $hours) (float64 (int64 $hours))) (ge (int64 $hours) 1) (le (int64 $hours) 720)) -}}
{{- fail (printf "%s: maxSessionHours must be a whole number from 1 to 720" $at) -}}
{{- end -}}
{{- end -}}

{{/* auth-svc does not start with invite and password, which is the default. */}}
{{- define "push.checkOidcJoin" -}}
{{- $signIn := splitList "," (nospace (toString .Values.auth.signIn.providers)) -}}
{{- if and (eq (toString .Values.auth.joinPolicy) "invite") (has "password" $signIn) -}}
{{- fail "auth.signIn.oidc.providers with auth.joinPolicy invite: auth-svc refuses invite with the password provider. Set auth.signIn.providers to a list without password, such as agent-key or entra" -}}
{{- end -}}
{{- end -}}

{{/* The keys of each provider are fetched over HTTPS by auth-svc. */}}
{{- define "push.checkOidcEgress" -}}
{{- $egress := .Values.networkPolicy.egress -}}
{{- if $egress.enabled -}}
{{- $cidrs := $egress.oidcCidrs | default list -}}
{{- if not (kindIs "slice" $cidrs) -}}
{{- fail "networkPolicy.egress.oidcCidrs must be a list of CIDRs" -}}
{{- end -}}
{{- range $cidrs -}}
{{- if not (and (kindIs "string" .) (regexMatch `^[0-9a-fA-F:.]+/[0-9]{1,3}$` .)) -}}
{{- fail (printf "networkPolicy.egress.oidcCidrs must hold CIDRs such as 192.0.2.0/24, not %v" .) -}}
{{- end -}}
{{- end -}}
{{- if not (or $cidrs $egress.httpsCidrs $egress.extra) -}}
{{- fail "auth.signIn.oidc.providers with networkPolicy.egress.enabled: auth-svc must reach the jwksUrl of each provider. Set networkPolicy.egress.oidcCidrs (their network ranges), httpsCidrs or extra rules" -}}
{{- end -}}
{{- end -}}
{{- end -}}
