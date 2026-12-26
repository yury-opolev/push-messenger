{{/*
Web push (webPush, docs/web-push.md): message-svc reaches devices whose app is closed. Off
renders nothing at all.
*/}}
{{- define "push.webPushEnabled" -}}
{{- if eq (toString .Values.webPush.enabled) "true" -}}true{{- end -}}
{{- end -}}

{{/*
message-svc's variables, as env list entries. Kubernetes expands $(NAME) and $$ in a value,
so each $ of the contact is written as $$.
*/}}
{{- define "push.webPushEnv" -}}
{{- if include "push.webPushEnabled" . -}}
# Web push (docs/web-push.md). Only message-svc has the key that signs the pushes.
- name: PUSH_WEB_PUSH_ENABLED
  value: "true"
- name: PUSH_WEB_PUSH_SUBJECT
  value: {{ .Values.webPush.subject | replace "$" "$$" | quote }}
- name: PUSH_WEB_PUSH_SERVICES
  value: {{ join "," .Values.webPush.services | quote }}
{{- with (.Values.webPush.proxy | default dict).url }}
- name: PUSH_WEB_PUSH_PROXY
  value: {{ . | quote }}
{{- end }}
{{- include "push.applicationEnv" (dict "root" . "name" "PUSH_WEB_PUSH_PRIVATE_KEY" "key" "web-push-private-key") }}
{{- end -}}
{{- end -}}

{{/*
Where message-svc alone may go for web push, as a JSON list of egress peers: the proxy on its
port, or without a proxy the ranges of the push services on 443.
*/}}
{{- define "push.webPushEgress" -}}
{{- $peers := list -}}
{{- $proxy := .Values.webPush.proxy | default dict -}}
{{- if and (include "push.webPushEnabled" .) $proxy.url -}}
{{- $peers = list (dict "pods" $proxy.peer "port" (regexFind "[0-9]+$" $proxy.url | int)) -}}
{{- else if include "push.webPushEnabled" . -}}
{{- range .Values.networkPolicy.egress.webPushCidrs -}}
{{- $peers = append $peers (dict "cidr" . "port" 443) -}}
{{- end -}}
{{- end -}}
{{- toJson $peers -}}
{{- end -}}

{{/* Refuses at render time what message-svc would refuse at start-up, or could not do. */}}
{{- define "push.checkWebPush" -}}
{{- $webPush := .Values.webPush -}}
{{- range keys $webPush | sortAlpha -}}
{{- if not (has . (list "enabled" "subject" "services" "proxy")) -}}
{{- fail (printf "webPush: unknown field %q" .) -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "bool" $webPush.enabled) -}}
{{- fail "webPush.enabled must be true or false" -}}
{{- end -}}
{{- if $webPush.enabled -}}
{{- if ne (toString .Values.calls.enabled) "true" -}}
{{- fail "webPush.enabled needs calls.enabled" -}}
{{- end -}}
{{- include "push.checkWebPushSubject" $webPush.subject -}}
{{- include "push.checkWebPushServices" $webPush.services -}}
{{- if not (or .Values.secrets.existingSecret .Values.secrets.volume) -}}
{{- include "push.checkWebPushKey" . -}}
{{- end -}}
{{- include "push.checkWebPushProxy" . -}}
{{- include "push.checkWebPushEgress" . -}}
{{- end -}}
{{- end -}}

{{/*
The proxy takes the place of webPushCidrs. A proxy that is set only in part would let pushes go
another way than the operator thinks, or no way at all. No message repeats the URL, which could
hold a password.
*/}}
{{- define "push.checkWebPushProxy" -}}
{{- $proxy := .Values.webPush.proxy | default dict -}}
{{- if not (kindIs "map" $proxy) -}}
{{- fail "webPush.proxy must be a map with url and peer" -}}
{{- end -}}
{{- range keys $proxy | sortAlpha -}}
{{- if not (has . (list "url" "peer")) -}}
{{- fail (printf "webPush.proxy: unknown field %q" .) -}}
{{- end -}}
{{- end -}}
{{- $peer := $proxy.peer | default dict -}}
{{- if $proxy.url -}}
{{- include "push.checkWebPushProxyUrl" $proxy.url -}}
{{- if .Values.networkPolicy.egress.webPushCidrs -}}
{{- fail "webPush.proxy.url and networkPolicy.egress.webPushCidrs exclude each other: with a proxy message-svc needs no way to the push services. Empty one of the two" -}}
{{- end -}}
{{- if or $peer .Values.networkPolicy.egress.enabled -}}
{{- include "push.checkWebPushProxyPeer" $peer -}}
{{- end -}}
{{- else if $peer -}}
{{- fail "webPush.proxy.peer needs webPush.proxy.url: without it no push goes through the proxy" -}}
{{- end -}}
{{- end -}}

{{- define "push.checkWebPushProxyUrl" -}}
{{- $url := toString . -}}
{{- $port := regexFind ":[1-9][0-9]{0,4}$" $url -}}
{{- $host := trimPrefix "http://" $url | trimSuffix $port -}}
{{- $isHost := "" -}}
{{- if regexMatch `^\[.*\]$` $host -}}
{{- $isHost = include "push.ipv6Groups" ($host | trimPrefix "[" | trimSuffix "]") -}}
{{- else if regexMatch `(^|\.)([0-9]+|0[xX][0-9A-Fa-f]*)\.?$` $host -}}
{{- /* A last part like this makes it an IPv4 address, which has one spelling here. */ -}}
{{- $isHost = eq (include "push.ipFamily" $host) "4" -}}
{{- else -}}
{{- $isHost = include "push.isDnsName" (trimSuffix "." $host) -}}
{{- end -}}
{{- if not (and (hasPrefix "http://" $url) $port (le (trimPrefix ":" $port | int) 65535) $isHost) -}}
{{- fail "webPush.proxy.url must be http://, a host and a port, such as http://web-push-proxy.egress.svc.cluster.local:4750, without a path, a query, a user name or a password" -}}
{{- end -}}
{{- end -}}

{{- define "push.checkWebPushProxyPeer" -}}
{{- $error := "webPush.proxy.peer needs namespaceSelector and podSelector, both as non-empty label maps: they name the pods of the proxy for the egress rule of message-svc" -}}
{{- if not (kindIs "map" .) -}}
{{- fail $error -}}
{{- end -}}
{{- if or (not (kindIs "map" .namespaceSelector)) (not .namespaceSelector) (not (kindIs "map" .podSelector)) (not .podSelector) (ne (len .) 2) -}}
{{- fail $error -}}
{{- end -}}
{{- end -}}

{{/*
The key in the chart's own Secret, where the operator adds it by hand. It is only looked for.
The chart never renders it, so no release of Helm holds it: an upgrade leaves it alone, and a
rollback neither removes it nor brings an old one back. Without a cluster to ask, nothing is
checked here, and the pod of message-svc does not start without the key. Every namespace has
the account "default", which tells a cluster without the Secret from no cluster.
*/}}
{{- define "push.checkWebPushKey" -}}
{{- $namespace := .Release.Namespace -}}
{{- $secret := lookup "v1" "Secret" $namespace (include "push.secretName" .) -}}
{{- if not (get ($secret.data | default dict) "web-push-private-key") -}}
{{- if or $secret (lookup "v1" "ServiceAccount" $namespace "default") -}}
{{- fail (printf "webPush.enabled: the Secret %s has no web-push-private-key. Install with webPush.enabled false first if the Secret does not exist yet. Then make a key with: openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out web-push-private-key, add it to the Secret (docs/web-push.md) and turn web push on" (include "push.secretName" .)) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "push.checkWebPushSubject" -}}
{{- if not . -}}
{{- fail "webPush.enabled needs webPush.subject: an https: or a mailto: address at which a push service can reach you. The push services see it" -}}
{{- end -}}
{{- if not (and (kindIs "string" .) (regexMatch `^(https://|mailto:)[!-~]+$` .) (le (len .) 256)) -}}
{{- fail "webPush.subject must be an https: or a mailto: address without spaces, of at most 256 characters" -}}
{{- end -}}
{{- end -}}

{{- define "push.checkWebPushServices" -}}
{{- $error := "webPush.services must be a list of google, apple, microsoft or mozilla, each at most once" -}}
{{- if not (and (kindIs "slice" .) .) -}}
{{- fail $error -}}
{{- end -}}
{{- range . -}}
{{- if not (has . (list "google" "apple" "microsoft" "mozilla")) -}}
{{- fail $error -}}
{{- end -}}
{{- end -}}
{{- if ne (len (uniq .)) (len .) -}}
{{- fail $error -}}
{{- end -}}
{{- end -}}

{{/*
A user chooses the address of a subscription. message-svc takes only known names and public
addresses; this rule is the second lock, so no range of it may reach a private address. A proxy
is a way out too.
*/}}
{{- define "push.checkWebPushEgress" -}}
{{- $egress := .Values.networkPolicy.egress -}}
{{- if $egress.enabled -}}
{{- $cidrs := $egress.webPushCidrs | default list -}}
{{- if not (kindIs "slice" $cidrs) -}}
{{- fail "networkPolicy.egress.webPushCidrs must be a list of CIDRs" -}}
{{- end -}}
{{- $private := list -}}
{{- range splitList "\n" (.Files.Get "files/coturn/denied-peers.txt") -}}
{{- $line := trim . -}}
{{- if and $line (not (hasPrefix "#" $line)) -}}
{{- $private = append $private (dict "range" $line "bits" (include "push.cidrBits" $line)) -}}
{{- end -}}
{{- end -}}
{{- range $cidr := $cidrs -}}
{{- if not (include "push.cidrRange" $cidr) -}}
{{- fail (printf "networkPolicy.egress.webPushCidrs must hold CIDRs such as 17.0.0.0/8, not %v" $cidr) -}}
{{- end -}}
{{- $bits := include "push.cidrBits" $cidr -}}
{{- range $private -}}
{{- if or (hasPrefix $bits .bits) (hasPrefix .bits $bits) -}}
{{- fail (printf "networkPolicy.egress.webPushCidrs must hold public ranges only: %s and %s overlap" $cidr .range) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- if not (or $cidrs $egress.httpsCidrs $egress.extra (.Values.webPush.proxy | default dict).url) -}}
{{- fail "webPush.enabled with networkPolicy.egress.enabled: message-svc must reach the push services. Set webPush.proxy, networkPolicy.egress.webPushCidrs (their network ranges), httpsCidrs or extra rules" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
The fixed bits of a valid CIDR as text, after its family. Two ranges overlap exactly when
one of these texts starts with the other.
*/}}
{{- define "push.cidrBits" -}}
{{- $parts := splitList "/" . -}}
{{- $address := index $parts 0 -}}
{{- $family := include "push.ipFamily" $address -}}
{{- $bits := "" -}}
{{- if eq $family "4" -}}
{{- range splitList "." $address -}}{{- $bits = printf "%s%08b" $bits (int64 .) -}}{{- end -}}
{{- else -}}
{{- range splitList "," (include "push.ipv6Groups" $address) -}}{{- $bits = printf "%s%016b" $bits (int64 .) -}}{{- end -}}
{{- end -}}
{{- $family }}:{{ trunc (int (index $parts 1)) $bits -}}
{{- end -}}
