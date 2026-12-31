# Microsoft Entra ID sign-in

push-messenger can let users sign in with Microsoft Entra ID instead of (or beside) an
email address and password. The app signs the user in with MSAL (authorization code with
PKCE), gets an access token for push-messenger's API and gives it to auth-svc, which
answers with the same registration token as an email/password sign-in. Devices, access and
refresh tokens and the gateway work as before. Design: [spec 2026-10-19](superpowers/specs/2026-10-19-entra-sign-in-design.md).

auth-svc never sees a password or a client secret and never redeems a code: it only checks
access tokens. The tenant, app registrations, user assignment and Conditional Access are
yours.

## Modes

| `PUSH_AUTH_PROVIDERS` | What users can do |
|---|---|
| `password` (default) | Today's email and password sign-up and sign-in, with email confirmation and password reset by email (an email provider is needed) |
| `entra` | Entra ID only: no email confirmation, no passwords, no email provider. The signup, verification, login and password-reset routes answer 404; no email is ever written, so the worker runs with `PUSH_EMAIL_SENDER=none` |
| `password,entra` | Both; the two kinds of accounts are never linked, even with the same address |
| `entra-app`, alone or with the others | Opt-in app-only authentication at `POST /v1/auth/entra-app`; a human must first reserve and consent to a separate owned agent account. No automatic account creation by sign-in |
| `agent-key`, alone or with the others | Opt-in key-pair sign-in for owned agents at `POST /v1/auth/agent-key`, enrolled the same way; no Entra registration or secret ([guide](agent-key-sign-in.md)) |
| `external`, alone or with the others | The sign-in of a push-auth of your own: its authenticator at `/v1/auth/{its provider id}` ([Your own wrapper](#your-own-wrapper)) |

**Switching an existing installation to `entra` is destructive for password sessions.**
When auth-svc starts without `password`, it signs every device of every email/password
account out before it reports ready: refresh fails, open connections close within seconds,
and their access tokens stop working. While `password` is off it checks again every minute,
so devices that replicas of the previous version sign in during a rolling update are
signed out too. The [computers](computers.md#sign-out-everywhere) of these accounts end as well, and their
sessions are refused at once. Those accounts cannot sign in any more. Entra ID
sign-in does not link to them: the same people get **new, empty accounts** (new user ids,
no contacts or history). Switching `password` back on later revives none of the signed-out
devices; those users sign in again with their password as new devices.

## 1. Register the API

In the Microsoft Entra admin center, **App registrations → New registration**:

1. Name: `push-messenger API`; supported account types: **Accounts in this organizational
   directory only** (single tenant). No redirect URI.
2. **Expose an API**: set the Application ID URI (`api://<application-id>` is fine) and add
   a scope `access_as_user` ("Access push-messenger as the signed-in user"), who can
   consent: admins only or admins and users, as your policy says.
3. **Manifest**: set `"requestedAccessTokenVersion": 2` (in the new manifest editor:
   `api.requestedAccessTokenVersion`). Without it Entra ID issues v1.0 tokens (issuer
   `https://sts.windows.net/{tid}/`), which auth-svc refuses.
4. Optional: **App roles** (for example `Messenger.User`, allowed member types Users/Groups)
   and in **Enterprise applications → push-messenger API → Properties**, *Assignment
   required* = Yes, then assign the users or groups who may use the messenger. Set
   `PUSH_ENTRA_REQUIRED_ROLE` to the role's value to enforce it in auth-svc too.
5. Do not configure custom signing keys or claims mapping on this registration (auth-svc
   reads the tenant's standard key set).
6. Note the **Application (client) ID** and the **Directory (tenant) ID**.

### Owned agents and app-only authentication (opt-in)

An agent without an Entra app credential (a workstation or a Cloud PC without a managed
identity, or a tenant that forbids secrets) can use a key pair instead:
[agent-key sign-in](agent-key-sign-in.md). Reservations, ownership, listing and deletion
below apply to both.

`entra` continues to accept delegated-user tokens only. Enable `entra-app` separately to
verify v2 access tokens obtained with client credentials for the **same API audience**.
Both providers share the authority, audience, explicit tenant allowlist, RS256 signature,
issuer, lifetime checks and signing-key cache. App tokens require valid non-nil GUID
`tid`, service-principal `oid`, and client application `azp`. Nonempty `scp` is refused,
including contradictory `idtyp: app` plus a delegated scope; an explicit `idtyp` other
than `app` is refused. Missing `idtyp` is accepted without a nonempty scope.
The verified `azp` remains available in `Principal.claims` for admission/auditing/display;
neither tokens nor service-principal object ids are logged.

App identities use `(entra-app, tid, oid)`, never the delegated `(entra, tid, oid)` key.
An unlinked app without an enrollment code answers **403 `sign_in_not_permitted`**, with no account, identity or
outbox insertion. An enrolled app uses the existing registration/device-session flow
(`{token}` or `{token, device_id}`), but its independent policy:

| Variable | Default |
|---|---|
| `PUSH_ENTRA_APP_REQUIRED_ROLE` | unset: no required application role |
| `PUSH_ENTRA_APP_ALLOWED_CLIENT_APPS` | unset: any valid `azp`; otherwise comma-separated application GUIDs |
| `PUSH_ENTRA_APP_MAX_SESSION_HOURS` | `24`; whole hours, 1–720 |
| `PUSH_AGENTS_PER_USER` | `2`; 0–100, with 0 disabling reservation and redemption (existing agents still sign in) |

The delegated scope, role, client filter and session duration do **not** constrain apps.
Self-service API registration needs no additional delegated Entra permission: the owner's
normal messenger device access token is sufficient. Optionally define an **Agent** app
role (`allowedMemberTypes: ["Application"]`, for example value `Messenger.Agent`) and
require it with `PUSH_ENTRA_APP_REQUIRED_ROLE`. Assigning that application permission to a
service principal requires administrator approval/consent. This deployment policy is
separate from the owner's enrollment consent.
No client secret is stored by auth-svc.

Helm uses `auth.signIn.providers: entra,entra-app` (or `entra-app` alone),
the existing `auth.signIn.entra` authority/audience/tenant fields, and separate
`auth.signIn.entraApp.{requiredRole,allowedClientApps,maxSessionHours}` fields.
`auth.agentsPerUser` maps to `PUSH_AGENTS_PER_USER`. Without `password`, email-off and
password-session revocation rules still apply; app-only deployments need the same authority
egress/proxy/CA configuration. Existing operator smoke inputs are delegated identities and
still require the `entra` provider.

**App mode rejects `common`, `organizations` and `consumers`** at startup/chart validation:
use explicit tenant GUIDs. Entra owners must have the exact same delegated identity tenant
as the app. Password/custom-provider human owners may enroll only when the deployment
allows exactly one explicit tenant; that tenant is recorded at reservation time. Otherwise
the API returns `enrollment_not_permitted` rather than guessing, unless `agent-key` is also
enabled: the reservation then has no tenant, and only a key can redeem it. Agents cannot
own agents.
Older manually linked app accounts cannot act as human owners either.

### Enroll and operate an agent

1. Enable `entra-app` alongside your human sign-in provider (for example
   `password,entra,entra-app`). Set the explicit tenant list, API audience, app role/client
   policy if needed, `PUSH_ENTRA_APP_MAX_SESSION_HOURS` and `PUSH_AGENTS_PER_USER`.
2. As a signed-in human, call `POST /v1/agents` with your **device access token** and
   `{"handle":"build_agent","display_name":"Build agent"}`. HTTP 201 returns
   `{user_id, enrollment_code, expires_at, expires_in_s:600}`. The random single-use code
   is returned only once, stored only as a SHA-256 hash, and never listed or logged.
   Treat it as a secret. The pending reservation immediately counts against the cap and
   holds its handle for exactly ten minutes. Expired reservations are cleaned up when
   management or handle allocation runs; they no longer consume a slot or handle.
3. Obtain an app-only v2 access token for this API. Client credentials, a **managed
   identity**, or **workload identity federation** must request
   **`api://<API application client ID>/.default`**, not Graph or `access_as_user`.
   Keep secrets/certificates/federated assertions in your workload's credential store.
4. Call `POST /v1/auth/entra-app` with
   `{"token":"<app access token>","enrollment_code":"<one-use code>"}`. This proves both app
   control and owner consent. It returns `{user_id, registration_token, expires_in_s}`.
   The agent has a different user id, its own normal quota/rate limits and ten-device
   limit; messages are authored by that id, never by the owner.
5. Use the registration token at the normal `POST /v1/devices`; use its access/refresh
   tokens and `/v1/socket` normally. Owner and agent become reciprocal **accepted**
   contacts through the durable outbox/worker/Accounts relay, without invites. Until the
   relay arrives (usually about a second, longer during outages), contact/profile visibility
   or device readiness may lag; retry retryable `device_not_ready` (socket close 4006).
6. Later call `POST /v1/auth/entra-app {"token":"..."}` without a code, or include
   `device_id` to reauthenticate the same active device. Reauthentication invalidates its
   old refresh tokens and renews its app session. Refresh past the maximum session age
   returns `session_expired`. A second enrollment of an `(entra-app,tid,oid)` that is bound
   to a live agent returns **409 `identity_in_use`**, without consuming an unrelated
   reservation; once that agent is deleted, the app may enroll again.

### Agent management API contract

All these routes require a human owner's normal device bearer access token; another
owner's agent and human user ids return 404 `agent_not_found` for modifications.
Management is rate limited per IP (300/15 minutes) and user (120/15 minutes), fail-closed.

| Method/path | Body | Response |
|---|---|---|
| `POST /v1/agents` | `{handle,display_name}` | 201 reservation above; 409 `too_many_agents` / `handle_taken` |
| `GET /v1/agents` | none | `{limit,agents:[{user_id,handle,display_name,kind:"agent",owner_user_id,state:"pending"\|"active",expires_at,client_app_id,credential,key_thumbprint,devices:[{device_id,name,platform,created_at,last_seen_at}]}]}`; `limit` is the owner's effective allowance; expiry null for active agents, client app id null until enrollment and for key agents; `credential` is `"entra-app"`, `"agent-key"` or null while pending; `key_thumbprint` is the [key's thumbprint](agent-key-sign-in.md#the-assertion) for `agent-key`, otherwise null; no secrets or hashes |
| `PATCH /v1/agents/{user_id}` | `{handle?,display_name?}`, at least one | 204; same profile validation/handle uniqueness as human profiles |
| `DELETE /v1/agents/{user_id}` | none | 204; removes a pending reservation, or permanently disables the active agent and releases its identity (app or key) |

Bad/expired/spent codes, codes of a disabled owner, codes from before a password reset, and codes whose device was removed return 400 `enrollment_invalid`; ambiguous/cross-tenant enrollment
or agent ownership returns 403 `enrollment_not_permitted`. Deleted agents stay disabled
forever: nothing revives the account, and old registration, access and refresh tokens are
refused. Deletion atomically revokes every device and refresh token and frees the owner's
slot. In the same transaction it **releases** the agent's identity, of either agent
provider (a released key gets 401 `token_invalid`; see
[agent-key sign-in](agent-key-sign-in.md#enroll-and-operate-an-agent)). For an app, the
`(entra-app,tid,oid)` row moves to the audit table `auth.released_identity` (with
`released_at`; tenant and `client_app_id` stay on `auth.agent_enrollment`), and a
`security` log line `auth.agent.identity_released` names the agent, owner, tenant, subject
and client app. The released app is then unenrolled: without a code it gets 403
`sign_in_not_permitted`; with a fresh code (of any owner) it enrolls a new agent. Only
deletion disables an agent account, and only the owner, an admin or the operator can delete
([who may](invitations-and-admins.md#deleting-an-agent)); admin revoke-sessions is a
sign-out and keeps the identity. Live sockets close **4003** after the durable revocation relay; no messages or
account history are deleted. The disabled handle remains reserved, but disabled/pending
accounts are absent from public lookups. In batch profiles (`GET /v1/users?ids=…`) a
deleted agent that the caller may see (a shared conversation, contact or waiting request) is a
**tombstone**: `{user_id, kind: "agent", display_name: "Deleted agent", handle: "",
owner_user_id: null, deleted: true, state: "deleted"}`; to anyone else it stays absent. The
deletion is relayed to message-svc (`user.deleted`), which marks the agent's direct
conversations `peer_deleted` for their peers.
Profile edits serialize with deletion: a `PATCH /v1/users/me` that loses to deletion
returns 401 without changing the deleted agent's display name or reserved handle.

The first `agent.enrolled` projection accepts the owner/agent contact pair only if neither
side has already blocked the other, including when device registration was projected first.
Its durable receipt is recorded even across an existing block, so neither delayed initial
delivery nor replay can accept or unblock the pair.

Own, public, batch and handle-lookup profiles add `kind:"user"|"agent"` and nullable
`owner_user_id` (null for humans). Rust SDK profiles expose those fields; Node/C/FFI JSON
uses `kind` and `ownerUserId`. No agent-management SDK surface or consumer UI is supplied.

Custom `external` authenticators remain supported, but may not claim the reserved built-in
`entra-app` and `agent-key` ids. Admissions apply to every built-in provider. App token
refusals use `token_invalid` / `identity_unavailable` and `auth.external.*` events, while
`entra` keeps its existing error codes and events. Admin revocation uses the existing generic selector:
`{"external":{"provider":"entra-app","issuer":"<tid>","subject":"<oid>"}}`.

## 2. Register the client apps

For a browser app: **New registration** `push-messenger web`, single tenant, platform
**Single-page application** with your redirect URIs (for example
`https://chat.example.com/auth/callback`). No client secret, no certificate. **API
permissions → Add → My APIs → push-messenger API → Delegated → access_as_user**, then
**Grant admin consent** if users may not consent themselves.

For desktop and mobile apps: the same, with platform **Mobile and desktop applications**
and the redirect URI MSAL for that platform documents (for example
`msal<client-id>://auth`, or `http://localhost` for desktop). Public client, no secret.

Optional: list the client apps' ids in `PUSH_ENTRA_ALLOWED_CLIENT_APPS` so only they can use
the tokens (`azp`).

Conditional Access policies that target the client apps or the API apply to these sign-ins
as to any other: MFA, compliant devices, named locations.

## 3. Configure auth-svc

| Variable | Value |
|---|---|
| `PUSH_AUTH_PROVIDERS` | `entra` (or `password,entra`) |
| `PUSH_ENTRA_CLIENT_ID` | the API's application id; optionally also its `api://…` URI, comma-separated |
| `PUSH_ENTRA_ALLOWED_TENANTS` | your tenant id, or several, comma-separated; or exactly one of `common`, `organizations`, `consumers` (see below). Never a mixture |
| `PUSH_ENTRA_AUTHORITY_HOST` | `https://login.microsoftonline.com/` (default) or your sovereign cloud's host |
| `PUSH_ENTRA_REQUIRED_SCOPE` | `access_as_user` (default) |
| `PUSH_ENTRA_REQUIRED_ROLE` | optional app role value |
| `PUSH_ENTRA_ALLOWED_CLIENT_APPS` | optional client app ids |
| `PUSH_ENTRA_MAX_SESSION_HOURS` | `24` (default), 1 to 720 |
| `PUSH_ENTRA_VALIDATOR_URL` | optional: delegate signature checks to your own validator ([External token validator](#external-token-validator)) |

And for the worker in Entra-only mode: `PUSH_EMAIL_SENDER=none`.

### Which tenants

`PUSH_ENTRA_ALLOWED_TENANTS` is exactly one of these; anything else (a mixture such as
`common,<id>`, a duplicate, an empty entry) stops auth-svc at start-up:

| Value | Who can sign in |
|---|---|
| `<tenant id>[,<tenant id>…]` | users of exactly these tenants (recommended) |
| `organizations` | users of **any** Microsoft Entra tenant (work or school accounts) |
| `consumers` | **any** personal Microsoft account |
| `common` | **any** work, school or personal Microsoft account |

**With `organizations`, `consumers` or `common`, anyone who has such an account and can get
a token for your API creates an account here at their first sign-in.** The API registration
must then be multi-tenant (or allow personal accounts), and the only gates are its user
assignment, consent and Conditional Access, and `PUSH_ENTRA_REQUIRED_ROLE` /
`PUSH_ENTRA_ALLOWED_CLIENT_APPS`. Use a keyword only when that is what you want. Each token's
issuer is still checked against the tenant in the token, and auth-svc fetches the keyword's
one shared key set, never one per tenant.

### With the Helm chart

```yaml
auth:
  signIn:
    providers: entra            # or "password,entra"
    entra:
      clientIds:
        - 11111111-0000-4000-8000-000000000001   # the API's application id
        # - api://push-api                       # optionally its URI: one per entry, no commas
      tenants:
        - 33333333-0000-4000-8000-000000000003   # your tenant id(s); or exactly one of
                                                 # common, organizations, consumers
      maxSessionHours: 24
      # requiredRole: Messenger.User
      # allowedClientApps: [22222222-0000-4000-8000-000000000002]
      # httpsProxy: http://proxy.corp.example:3128
      # caConfigMap: corp-ca      # ca.crt: every root auth-svc must trust
  admin:
    enabled: true               # the admin API on port 8082 (Secret key auth-admin-token)
networkPolicy:
  adminPeers:                   # who may reach port 8082; empty: port-forward only
    - namespaceSelector: {kubernetes.io/metadata.name: ops}
      podSelector: {app: admin-shell}
  egress:
    enabled: true               # opt-in egress policies (deployment-azure-entra.md)
    entraSignInCidrs: []        # AzureActiveDirectory service tag ranges, or use a proxy
```

The chart checks these values before it installs anything, as auth-svc does at start-up:
the tenant forms above (a mixture, a duplicate or anything else is refused), the
application id among `clientIds`, an `https://` authority host, 1 to 720 session hours.

With `providers: entra` the chart renders `PUSH_EMAIL_SENDER=none` for the worker, no link
page Ingress, and references no Resend key: a consumer-managed Secret needs no email keys.
`worker.email.sender: resend` and `worker.email.webhook.enabled: true` are refused then, and
`worker.email.sender: none` is refused while `password` is on (its verification and reset
emails would never arrive). The `/v1/auth` Ingress route already carries `/v1/auth/entra`.
Changing `providers` from `password` or `password,entra` to `entra` signs every password
device out when the new auth-svc pods start (see [Modes](#modes)).

`httpsProxy` applies to auth-svc's requests to Entra ID only (`NO_PROXY` keeps in-cluster
names direct). `caConfigMap` replaces the system roots for **every** TLS connection auth-svc
makes, so its `ca.crt` must hold every root auth-svc needs (a TLS-inspecting proxy's root
plus the public roots); with the datastore mode's
`azure.workloadIdentity.authorityCaConfigMap` it must name the same ConfigMap.

With `admin.enabled`, reach the admin port with `kubectl port-forward deploy/push-auth
8082:8082` or from the peers in `networkPolicy.adminPeers`; it is never routed by the
chart's Ingresses. The token is the `auth-admin-token` key of the release's Secret
(generated and kept for the chart-managed Secret; yours with `secrets.existingSecret`).

## Handles

A new Entra ID account gets the handle the app asked for at its first sign-in, or a random
one such as `u7k2m9q4x1z`. Every user, Entra ID or password, changes it with
`PATCH /v1/users/me {"handle": "erin"}` (SDK: `update_profile`) with their access token: no
password or new Entra sign-in is needed, since a handle is a public name and contacts and
conversations follow the user id, not the handle. The old handle is free at once; a taken
one answers 409 `handle_taken`; 5 changes a day per account.

## Admin API

To sign a user out of every device at once (a lost laptop, a compromised account, someone
leaving), set `PUSH_AUTH_ADMIN_TOKEN` (32 to 256 visible characters, from your Secret store).
auth-svc then serves, on `PUSH_AUTH_ADMIN_ADDR` (`:8082`) only:

```powershell
kubectl port-forward -n push deploy/push-auth 8082:8082
$headers = @{ Authorization = "Bearer $env:PUSH_AUTH_ADMIN_TOKEN" }
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8082/v1/admin/users/revoke-sessions `
  -Headers $headers -ContentType application/json `
  -Body '{"entra": {"tenant_id": "<tid>", "object_id": "<oid>"}}'
# or {"handle": "erin"} or {"user_id": "<uuid>"}
# or {"external": {"provider": "<id>", "issuer": "<issuer>", "subject": "<subject>"}}
```

The answer is `{"user_id", "devices_revoked"}`. Every device is revoked, refresh fails, and
open connections close within seconds. The person's connected
[computers](computers.md#sign-out-everywhere) end too, and their sessions are signed out.
Unused enrollment codes for agents stop working.

After `revoke-sessions`, only a new sign-in counts:

- A registration token from before it is refused with 401 `unauthorized`. That holds for the sessions of the person's
  computers too, also when the computer is connected again. A password reset has the same effect.
- A token of Entra ID or of an OpenID provider must have an `iat` later than the call. Else the answer is 401
  `entra_token_invalid` or `token_invalid`. The app then gets a new token, not one from its cache.
- `iat` has whole seconds and comes from the clock of the provider. Some providers write a time a few minutes
  back. Then the person can sign in again only after these minutes. Keep the clock of the server right.
- The security log has the reason `before_sign_out`, or `no_issue_time` for a token without `iat`.
- The tokens of agents are not checked this way. They sign in again as before.

The same holds for a person who was [disabled](invitations-and-admins.md#disabling-a-person) and enabled again.

`devices_revoked` counts only the devices of the account itself. Agents that the person
enrolled with a key or an app of their own stay signed in. Delete those that should stop
([who may](invitations-and-admins.md#deleting-an-agent)). The account stays: the person can sign in again
unless you also block them where they sign in (disable or unassign them in Entra ID; for a
password account, reset the password). There is deliberately no way to remove the Entra ID
link: object ids are never reused, so removing it would only orphan the account and make
the next sign-in create a duplicate person. Calls with the token are limited to 60 per 15 minutes per IP; failed attempts have a
separate limit (20 per 15 minutes per IP), so they never lock the token's holder out.
Never expose the admin port through an Ingress;
the chart allows it only from the peers you list (`networkPolicy.adminPeers`).

### Per-user owned-agent limits

The global `PUSH_AGENTS_PER_USER` (chart `auth.agentsPerUser`, default 2, range 0–100)
remains the default. Operators can replace it for one human account with a nullable
`auth.user_account.agent_limit` (0–100); null inherits the global value. A global value
of **0 always disables reservation and redemption deployment-wide**, even with an
override. An override of 0 blocks only new reservations for that owner.

These routes use the same admin listener, bearer token, shared rate limits and `no-store`
responses as revoke-sessions; they are not exposed through the public listener:

| Method/path | Body | Response |
|---|---|---|
| `POST /v1/admin/users/agent-limit` | Exactly one revoke-sessions selector (`user_id`, `handle`, `entra`, or `external`), plus required `agent_limit`: integer 0–100 or null to clear | `{user_id,agent_limit,effective_limit,agents}` |
| `GET /v1/admin/users/agent-limit?user_id=<uuid>` or `?handle=erin` | none; exactly one query selector | the same object |

Unknown users return 404 `user_not_found`; agent accounts (including legacy app-only
accounts), missing values, non-integers and values outside the range return 400 `invalid`.
Changes write `auth.admin.agent_limit_changed` security events with actor `admin_token`,
user id, selector kind, IP, and explicit old/new values (`"null"` means inherited).
Reads write `auth.admin.agent_limit_read`. Tokens are never logged.

```powershell
# Keep this running in another terminal:
kubectl port-forward -n push deploy/push-auth 8082:8082
$headers = @{ Authorization = "Bearer $env:PUSH_AUTH_ADMIN_TOKEN" }
$uri = 'http://127.0.0.1:8082/v1/admin/users/agent-limit'
Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType application/json `
  -Body '{"handle":"erin","agent_limit":10}'
Invoke-RestMethod -Method Get -Uri "$uri`?handle=erin" -Headers $headers
Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType application/json `
  -Body '{"handle":"erin","agent_limit":null}'
```

The transactional count includes active, non-disabled agents and unexpired pending
reservations. Expired reservations do not consume slots. Lowering below the current
count never disables or deletes agents, and already granted reservations can still
be redeemed (unless the global switch is 0); only new reservations are refused until
the count falls below the limit. A refusal is 409
`{"error":{"code":"too_many_agents","message":"the owner has 10 agents; the limit is 10","retryable":false,"limit":10,"count":10}}`.
Neither the message nor the owner list discloses whether the limit is an override.
`GET /v1/agents` returns `limit` so owners can show “n of N”, including pending slots.
See [SDK bindings](sdk-bindings.md#owned-agents) for typed list methods.

### People, admins and invitations

The same listener serves the routes that set the admin flag, disable and enable a person,
delete an agent, and make an invitation that no person made. The
[full guide](invitations-and-admins.md) has the answers and examples.

| Method/path | Body | Response |
|---|---|---|
| `POST /v1/admin/users/admin` | a selector and `is_admin` | `{user_id,handle,is_admin}` |
| `GET /v1/admin/users/admin?user_id=<uuid>` or `?handle=erin` | none | the same object |
| `POST /v1/admin/users/disable` | a selector | `{user_id,handle,disabled_at,devices_revoked}` |
| `POST /v1/admin/users/enable` | a selector | `{user_id,handle,disabled_at:null}` |
| `POST /v1/admin/users/delete-agent` | a selector | `{user_id,owner_user_id}` |
| `POST /v1/admin/users/end-contact-pause` | a selector | `{user_id,paused_until}` ([contact requests](contact-requests.md#ending-a-pause-early)) |
| `POST /v1/admin/operator-invitations` | `{note?,lifetime_hours?}` | 201 `{invitation_id,code,expires_at}` |

### Joining with an invitation

`POST /v1/auth/entra` and the other external sign-in routes take an optional
`invitation_code` beside `handle` and `device_id`. With `PUSH_AUTH_JOIN_POLICY=invite`, a
new person needs a waiting code. An existing account ignores it. Two errors, both 403 and
not retryable, follow: `invitation_required` (no code) and `invitation_invalid` (the code
is unknown, used, expired, revoked or too long). `invitation_code` with `enrollment_code`
is 400 `invalid`. See [invitations and admins](invitations-and-admins.md).

### Template routes

auth-svc fronts message-svc's template registry (rich message templates; see the full
guide in [`docs/rich-messages.md`](rich-messages.md)). Both need `PUSH_MESSAGE_SVC_URL` and
`PUSH_DIRECTORY_TOKEN`; without them they answer 503 `unavailable`.

| Method/path | Auth | Body | Response |
|---|---|---|---|
| `POST /v1/templates` | access token | a tpl/1 definition, `application/json`, at most 16 KiB, forwarded byte for byte | 201 `{template,status:"pending",title,submitted_at}`; 400 `invalid` (the rule that failed), 409 `conflict` (exists, publisher of another account, too many pending); 10 per hour per user, 60 per IP |
| `GET /v1/templates?since=N` | access token | none | `{seq,more,templates:[{template,status:"approved"\|"revoked",seq,definition?}]}`, `ETag: "tpl-<since>-<seq>"`, `Cache-Control: private, no-cache`; `If-None-Match` with that tag (or `*`) answers 304; 120 per minute per user, 600 per IP |
| `GET /v1/admin/templates?status=pending\|approved\|rejected\|revoked` | admin token | none | `{templates:[{template,status,title,submitted_by,submitted_at,reviewed_at,seq}]}` |
| `GET /v1/admin/templates/{ref}` | admin token | none | the summary's fields plus `definition`, `outline` and `events:[{action,actor,reviewer,note,at}]`; 404 `not_found` |
| `POST /v1/admin/templates/{ref}/approve\|reject\|revoke` | admin token | `{reviewer,note?}` | the summary; 409 `conflict` when the status does not allow it; logged as `auth.admin.template_reviewed` |

## 4. Sign in from a browser (MSAL.js)

```js
import { PublicClientApplication } from '@azure/msal-browser';

const msal = new PublicClientApplication({
  auth: {
    clientId: '<web-client-id>',
    authority: 'https://login.microsoftonline.com/<tenant-id>',
    redirectUri: 'https://chat.example.com/auth/callback',
  },
  cache: { cacheLocation: 'sessionStorage' },
});
await msal.initialize();
const scopes = ['api://<api-client-id>/access_as_user'];

async function entraToken() {
  const result = await msal.handleRedirectPromise();
  const account = result?.account ?? msal.getAllAccounts()[0];
  if (!account) {
    await msal.loginRedirect({ scopes }); // authorization code + PKCE
    return null;
  }
  try {
    return (await msal.acquireTokenSilent({ scopes, account })).accessToken;
  } catch {
    await msal.acquireTokenRedirect({ scopes, account });
    return null;
  }
}

// First sign-in on this browser: a registration token, then a device.
const token = await entraToken();
const signedIn = await fetch('/v1/auth/entra', {
  method: 'POST',
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify({ token, handle: 'erin' }),
}).then((answer) => answer.json());
// POST /v1/devices with Authorization: Bearer <signedIn.registration_token>, as after
// POST /v1/auth/login. Later sign-ins of this device send {token, device_id}.
```

The access token goes to auth-svc only; do not store it beyond MSAL's own cache.

## 5. Sign in from the SDK

```rust
// `token` comes from MSAL for the platform (scope api://<api-client-id>/access_as_user).
let account = client
    .sign_in_with_entra(&token, Some("erin"), "Erin's laptop", Platform::Desktop)
    .await?;
client.connect()?;
```

Node: `await client.signInWithEntra(token, 'erin', 'Erin laptop', 'desktop')`. C:
`push_client_sign_in_with_entra(client, token, "erin", "Erin laptop", "desktop", &account,
&error)`. The device is kept like an email/password sign-in: the same device signs in
again, a new one is registered only when needed.

## 6. Sessions and offboarding

An Entra-backed device stays signed in for `PUSH_ENTRA_MAX_SESSION_HOURS` from its last
Entra ID sign-in. After that, refresh answers 401 `session_expired`, the SDK reports
`SignedOut`, and the app gets a new token from MSAL and signs in again (same device, same
data). A user disabled or deleted in Entra ID cannot get a new token, so their access ends
at most `PUSH_ENTRA_MAX_SESSION_HOURS` plus 30 minutes (the last access token's lifetime)
after their last sign-in. To end it at once, use the [admin API](#admin-api) with their
tenant and object id (or a user revokes a device with `DELETE /v1/devices/{id}`).

[Browser sessions](browser-sessions.md) are an exception once you turn them on. Such a browser
can stay signed in up to `longestHours` after its last Entra ID sign-in, 365 days by default.

Users are identified by tenant and object id, never by name or address: a renamed user, a
new UPN or a changed address is the same account; someone else with the same address is
another account.

## 7. Network

auth-svc fetches, per listed tenant (or once for a keyword, with `common`, `organizations` or `consumers` in place of `<tid>`), `https://login.microsoftonline.com/<tid>/v2.0/.well-known/openid-configuration`
and the key set it names (`https://login.microsoftonline.com/<tid>/discovery/v2.0/keys`), at
start-up, about daily and when Microsoft rotates keys. Allow HTTPS (443) from auth-svc to
`login.microsoftonline.com` (FQDN rules in your firewall, or Microsoft's
`AzureActiveDirectory` service tag ranges), or set `HTTPS_PROXY` (and `NO_PROXY` for
in-cluster names) on auth-svc. With the chart's opt-in egress policies,
`networkPolicy.egress.entraSignInCidrs` opens 443 to those ranges for auth-svc alone.
Nothing else calls Entra ID. When Entra ID cannot be reached
and no keys are cached, Entra sign-ins answer 503 `entra_unavailable`; refresh, devices and
messaging keep working.

## 8. Troubleshooting

auth-svc logs every refused token as `auth.entra.rejected` with a reason (never the token):

| Reason | Usual cause |
|---|---|
| `issuer` | v1.0 tokens: set `requestedAccessTokenVersion` to 2 on the API registration |
| `audience` | the token is for another API (Graph), or an ID token was sent; request `api://<api-client-id>/access_as_user` |
| `tenant` | the user's tenant is not admitted by `PUSH_ENTRA_ALLOWED_TENANTS` (for example a personal account with `organizations`) |
| `scope` | the token lacks `PUSH_ENTRA_REQUIRED_SCOPE` |
| `app_only` | a client-credentials (application) token: user sign-in is required |
| `role` / `client_app` | the user lacks the app role / the client app is not allowed |
| `expired`, `not_yet_valid` | clock skew over 60 s, or a stale token: get a new one |
| `signature` | a key auth-svc cannot find, or custom signing keys on the API registration |
| `validator` | the [external token validator](#external-token-validator) refused the token: with `json` a 401 without a known reason, with `headers` a 401 or 403 |
| `malformed` (validator) | the validator's claims break the schema or differ from the token's `tid`/`oid`/`sub`; with `headers`, often a validator that returns no claim headers (see [Header protocol](#header-protocol)) |

With an external token validator, refusals also carry `validator: true` and the attempt's
`request_id`, the value sent to the validator in its correlation header; so do the
warnings "the token validator is unavailable". Without a validator no request id is made.

## 9. Acceptance on your tenant

1. With `PUSH_AUTH_PROVIDERS=entra`: `POST /v1/auth/login` answers 404.
2. A user signs in from the browser app and the SDK, registers, chats with another user.
3. A Graph token, an ID token and a token from another tenant are refused (`entra_token_invalid`).
4. The same user from a second browser gets the same account; after a UPN change too.
5. With `PUSH_ENTRA_MAX_SESSION_HOURS=1`: after an hour without signing in, the app reports
   `SignedOut`; a new sign-in restores the same device.
6. Disable a test user in Entra ID: within the maximum session age plus 30 minutes their
   apps are signed out and cannot sign in again.
7. auth-svc's logs contain no access token, UPN or address.
8. A user changes their handle in the app; others find them by the new one only.
9. The admin API signs a test user out: their apps report `DeviceRemoved` within seconds.
10. Switching a test installation from `password,entra` to `entra`: every password device is
    signed out at start-up (`auth.password_sessions.revoked` in the log); Entra users are not.

## External token validator

Some organizations require every service that accepts their Entra ID tokens to validate
them with an organization-mandated library or sidecar (central key discovery, token
revocation, protocol hardening, compliance telemetry), usually not available for Rust.
Instead of writing [your own wrapper](#your-own-wrapper), set `PUSH_ENTRA_VALIDATOR_URL`:
auth-svc then sends each `entra` and `entra-app` token to that validator over HTTP for the
signature and protocol checks, and keeps everything else. It is opt-in: with the variable
unset nothing changes (no request, no log line, no chart output). `password`,
`agent-key` and `external` are not affected. Design:
[spec 2026-11-27](superpowers/specs/2026-11-27-entra-external-validator-design.md)
(decisions V1–V13 and the addendum H1–H11).

auth-svc speaks one of two wire protocols, chosen with `PUSH_ENTRA_VALIDATOR_PROTOCOL`:

- **`json`** (default): a `POST` with `{"provider": …}`, answered by `{"claims": {…}}`
  ([JSON protocol](#json-protocol)), for a validator or adapter written for auth-svc;
- **`headers`**: the forward-auth shape of nginx `auth_request` and Envoy `ext_authz`
  integrations: an empty `POST`, answered by a status code with the claims in response
  headers ([Header protocol](#header-protocol)), so an off-the-shelf forward-auth
  validator runs next to auth-svc with configuration only.

**What moves and what stays.** The validator replaces only the key lookup and the
signature check: auth-svc fetches no OpenID metadata or keys at all (nothing at start-up,
no key cache), the validator owns key discovery. auth-svc keeps:

- its local **pre-checks**, before the validator is asked: at most 8 KiB, three segments,
  a header with `alg` `RS256` and a `kid` (1 to 128 characters), an unverified `tid`
  admitted by `PUSH_ENTRA_ALLOWED_TENANTS`, an unverified `iss` equal to that tenant's
  v2.0 issuer, and a non-empty base64url signature segment (only such a token can travel
  in an `Authorization` header). A token that fails them never reaches the validator;
- the **defensive re-checks** of the claims the validator returns
  ([below](#re-checks-of-the-returned-claims));
- the whole **policy** (`version`, `app_only`, `scope`, `role`, `client_app`, `subject`),
  account mapping, admissions, sessions, rate limits and the security log, exactly as with
  built-in validation.

In both protocols:

- **Fail closed.** With a validator configured, auth-svc never falls back to built-in
  validation, whatever the validator answers: a validator that cannot be used makes
  sign-in answer 503.
- **No caching.** auth-svc caches neither results nor failures; the validator may cache
  keys and metadata itself.
- **One call per sign-in attempt**: no retries, no redirects followed.

### Configuration

Read only when `PUSH_AUTH_PROVIDERS` names `entra` or `entra-app`; otherwise ignored. An
invalid value stops auth-svc at start-up with a message naming the variable (never the
secret, a static header's value, nor a URL with user info). Any of the other seven
variables set (non-empty) without a URL is refused too ("set only with
PUSH_ENTRA_VALIDATOR_URL"), rather than silently ignored.

| Variable | Meaning | Default |
|---|---|---|
| `PUSH_ENTRA_VALIDATOR_URL` | The validator endpoint: `https://` anywhere, or `http://` only to a loopback host (`127.0.0.1`, `[::1]`, `localhost`), i.e. a sidecar in the same pod. A path and query are allowed; user info and a fragment are refused. A refused URL with user info or a query is not shown in the error. Unset or empty: built-in validation | unset |
| `PUSH_ENTRA_VALIDATOR_PROTOCOL` | `json` or `headers` (case-insensitive) | `json` |
| `PUSH_ENTRA_VALIDATOR_TIMEOUT_MS` | Time limit of the whole request, connecting and reading the answer included: a whole number from 100 to 10000 | `2000` |
| `PUSH_ENTRA_VALIDATOR_SECRET_FILE` | Path of a file whose trimmed content is sent as `X-Push-Validator-Secret`; read once at start-up; must hold 1 to 1024 visible ASCII characters (no spaces). Unset: no secret header | unset |
| `PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS` | Static headers sent with every validator request, in both protocols: `Name: value` entries separated by newlines or `;`, or a JSON object of strings (`{"Name": "value"}`). At most 32; names are RFC 9110 tokens, unique case-insensitively, and not [reserved](#request-headers-both-protocols); values are trimmed, 1 to 1024 characters of visible ASCII with inner spaces or tabs. In the `Name: value` form `;` separates entries, so a value containing `;` needs the JSON form (the chart always renders JSON). Values are never logged | none |
| `PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER` | The header carrying each sign-in attempt's request id, in both protocols: an RFC 9110 token, not a reserved name. Set but empty: no request id is sent | `X-Request-Id` |
| `PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX` | `headers` protocol: the name prefix (an RFC 9110 token, case-insensitive) of response headers carrying one claim as text | `Subject-Token-Claim-` |
| `PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX` | `headers` protocol: the name prefix of response headers carrying one claim as base64 of UTF-8 text; it must not be the beginning of the plain prefix, defaults included (a plain prefix such as `Subject-Token-Encoded-Claim-X-` with this variable unset is refused, naming `PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX`; with both set, this variable is named). Set but empty: no encoded claims are read | `Subject-Token-Encoded-Claim-` |

The two prefixes are read and checked with either protocol but used only by `headers`.

### Request headers (both protocols)

Every validator request is a `POST` to `PUSH_ENTRA_VALIDATOR_URL` with:

| Header | Value |
|---|---|
| `Authorization` | `Bearer <the presented access token, unchanged>`. The token is only here: never in a body, the URL or `Original-Uri` |
| `X-Push-Validator-Secret` | the secret, only with `PUSH_ENTRA_VALIDATOR_SECRET_FILE` |
| the correlation header (`X-Request-Id`) | a fresh UUID v7 for each sign-in attempt, also logged as `request_id` when auth-svc refuses the token ([Logs](#logs)). Not sent when `PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER` is empty |
| `Original-Uri` | `PUSH_AUTH_PUBLIC_URL` without its trailing `/`, plus the sign-in request's path, e.g. `https://api.example.com/v1/auth/entra`; the query is always dropped |
| `Original-Method` | the sign-in request's method, `POST` |
| `X-Forwarded-For` | one address: the client IP auth-svc already uses for its rate limits (the last entry of `PUSH_AUTH_CLIENT_IP_HEADER`, else the peer address), never the incoming header chain. Omitted when unknown |
| the static headers | `PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS`, after auth-svc's own |

The correlation header, `Original-Uri`, `Original-Method` and `X-Forwarded-For` are built
from parsed values and omitted when their value is not 1 or more visible ASCII characters,
so nothing from the request can inject a header. They come from the identity middleware
that serves `/v1/auth/entra` and `/v1/auth/entra-app`; a [wrapper](#your-own-wrapper) that
calls `EntraSignIn::verify` or `Authenticator::authenticate` directly passes no request
metadata, and these four headers are then not sent.

**Reserved names.** A static header (or the correlation header) may not be one auth-svc
sets itself, case-insensitively: `Authorization`, `Original-Uri`, `Original-Method`,
`X-Forwarded-For`, `Host`, `Content-Length`, `Content-Type`, `Accept`,
`Transfer-Encoding`, `Connection`, `X-Push-Validator-Secret`, `TE`, `Upgrade`, `Expect`,
`Keep-Alive`, `Proxy-Authorization`, `Proxy-Connection`, `Trailer`, nor (for a static
header) the correlation header.

A loopback URL bypasses `HTTPS_PROXY` (a pod's proxy must not catch the sidecar); an
`https://` validator elsewhere is reached like Entra ID, through the proxy variables
(`NO_PROXY` applies) and with auth-svc's CA roots.

### JSON protocol

`PUSH_ENTRA_VALIDATOR_PROTOCOL=json` (the default). Besides the
[common headers](#request-headers-both-protocols), the request carries a JSON body:

```http
POST <PUSH_ENTRA_VALIDATOR_URL>
Authorization: Bearer <the presented access token, unchanged>
Content-Type: application/json
Accept: application/json
X-Request-Id: <request id>
Original-Uri: https://api.example.com/v1/auth/entra
Original-Method: POST
X-Forwarded-For: 198.51.100.7
X-Push-Validator-Secret: <secret>          (only with PUSH_ENTRA_VALIDATOR_SECRET_FILE)

{"provider": "entra"}                       (or "entra-app")
```

`provider` lets the validator apply its own token-type rules (delegated or app-only);
auth-svc enforces its own anyway.

**200 OK**: the token is valid. The body (its `Content-Type` is not checked) carries the
validated token's payload as it is; the validator copies the claims, it does not invent or
rename them:

```json
{
  "claims": {
    "ver": "2.0",
    "iss": "https://login.microsoftonline.com/<tid>/v2.0",
    "aud": "<one of PUSH_ENTRA_CLIENT_ID>",
    "tid": "<guid>",
    "oid": "<guid>",
    "sub": "<string>",
    "azp": "<guid>",
    "appid": "<guid>",
    "scp": "access_as_user",
    "roles": ["..."],
    "idtyp": "user | app",
    "exp": 1767225600,
    "nbf": 1767222000,
    "iat": 1767222000,
    "name": "...",
    "preferred_username": "...",
    "email": "..."
  }
}
```

Its JSON schema (draft 2020-12); other claims are allowed and kept:

```json
{
  "type": "object",
  "required": ["claims"],
  "properties": {
    "claims": {
      "type": "object",
      "required": ["ver", "iss", "aud", "tid", "oid", "exp"],
      "properties": {
        "ver": {"type": "string"},
        "iss": {"type": "string"},
        "aud": {"oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
        "tid": {"type": "string"},
        "oid": {"type": "string"},
        "sub": {"type": "string"},
        "azp": {"type": "string"},
        "appid": {"type": "string"},
        "scp": {"type": "string"},
        "roles": {"type": "array", "items": {"type": "string"}},
        "idtyp": {"type": "string"},
        "exp": {"type": "integer"},
        "nbf": {"type": "integer"},
        "iat": {"type": "integer"},
        "name": {"type": "string"},
        "preferred_username": {"type": "string"},
        "email": {"type": "string"}
      },
      "additionalProperties": true
    }
  }
}
```

A 200 whose JSON does not follow it (no `claims` object, a required claim missing, a claim
of the wrong JSON type; `null` is no string) is refused as `malformed`.

**401 Unauthorized**: the token is rejected. An optional body
`{"error": "invalid_token", "reason": "<reason>"}` names one of auth-svc's reasons:
`malformed`, `algorithm`, `tenant`, `issuer`, `signature`, `audience`, `expired`,
`not_yet_valid`, `version`, `app_only`, `scope`, `role`, `client_app`, `subject`. No body,
another body or an unknown reason gives the reason `validator`. The client hears the usual
refusal: 401 `entra_token_invalid` for `entra`, 401 `token_invalid` for `entra-app`.

**Anything else** is "unavailable": every other status (other 2xx, 3xx, 400, 403 such as a
wrong shared secret, 404, 429, 5xx), a timeout, a connection error, a body (of a 200 or a
401) over 16 KiB, or a 200 whose body is not JSON. Sign-in answers 503:
`entra_unavailable` for `entra`, `identity_unavailable` for `entra-app`, as when Entra ID's
keys cannot be fetched.

### Header protocol

`PUSH_ENTRA_VALIDATOR_PROTOCOL=headers`. The request has no body:

```http
POST <PUSH_ENTRA_VALIDATOR_URL>
Authorization: Bearer <the presented access token, unchanged>
X-Request-Id: <request id>
Original-Uri: https://api.example.com/v1/auth/entra
Original-Method: POST
X-Forwarded-For: 198.51.100.7
X-Push-Validator-Secret: <secret>          (only with PUSH_ENTRA_VALIDATOR_SECRET_FILE)
Return-All-Subject-Token-Claims: 1          (a static header, PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS)
Content-Length: 0
```

There is no `provider`: the validator learns the route from `Original-Uri`, and auth-svc
applies the provider's policy itself.

| Answer | Result |
|---|---|
| 2xx | the token is valid; the claims are read from the response headers (below) |
| 401, 403 | the token is rejected with the reason `validator`: 401 `entra_token_invalid` for `entra`, 401 `token_invalid` for `entra-app`. 403 is a rejection because forward-auth services use it for "authenticated but not allowed" |
| anything else (3xx, 400, 404, 429, 5xx), a timeout, a connection error, claim headers over a limit | unavailable: 503 `entra_unavailable` / `identity_unavailable` |

Nothing of the answer reaches the client: neither `WWW-Authenticate` nor any other header
or body. auth-svc logs the `error` parameter of `WWW-Authenticate` (for example
`invalid_token`), when it is visible ASCII, cut to 64 characters; never its description.
The body is ignored: at most 4 KiB of it is read (drained) and the rest dropped.

**You must configure the validator to return claims.** Many forward-auth validators answer
a bare status unless a request header asks for the claims, for example
`Return-All-Subject-Token-Claims: 1`: set it with `PUSH_ENTRA_VALIDATOR_REQUEST_HEADERS`
(chart: `requestHeaders`). auth-svc logs a warning at start-up when the protocol is
`headers` and no static request header is configured. A 2xx without claims is refused as
`malformed` for every token.

#### Claims from response headers

- **Plain claims**: every response header whose name starts, case-insensitively, with
  `PUSH_ENTRA_VALIDATOR_CLAIM_HEADER_PREFIX` (`Subject-Token-Claim-`) carries one claim as
  text. The claim's name is the rest of the header name in lower case
  (`Subject-Token-Claim-TID` is `tid`); an empty rest is `malformed`. The value is trimmed
  and must be visible ASCII, spaces or tabs.
- **Encoded claims**: headers starting with
  `PUSH_ENTRA_VALIDATOR_ENCODED_CLAIM_HEADER_PREFIX` (`Subject-Token-Encoded-Claim-`)
  carry the claim as base64 (standard or URL-safe alphabet, padding optional) of UTF-8
  text, for non-ASCII values such as display names. Invalid base64 or UTF-8 is
  `malformed`.
- **Encoded wins.** When a claim has an encoded header, its plain headers are ignored.
- **Typing**:

  | Claim | Becomes |
  |---|---|
  | `exp`, `nbf`, `iat` | exactly one header with an (optionally signed) decimal integer, a JSON number; anything else, or a repeated header, is `malformed` |
  | `roles`, `aud` | multi-valued: each header value is a JSON array of strings (when it begins with `[`; one that is not is `malformed`) or a list split on commas and white space; repeated headers add up; empty items are dropped. `roles` is always an array of strings; `aud` is a string when it has exactly one item, else an array |
  | `scp` | the same items joined by single spaces, as in the token (`access_as_user Other.Read`), whether returned as one header, a JSON array, a comma list or repeated headers; a value beginning with `[` that is not a JSON array of strings is read as a list |
  | `iss`, `tid`, `oid`, `sub`, `azp`, `appid`, `idtyp`, `name`, `preferred_username`, `email`, `ver` | the trimmed text of exactly one header, a string, even when it begins with `[` (a display name such as `[EXT] Jane Doe`); a repeated header is `malformed` |
  | any other claim | exactly one header (a repeated header is `malformed`): an array of strings when its value is a JSON array of strings, else its trimmed text, a string (`[not json` stays text) |

  Unknown claims are kept, under their lower-case name, in the principal's claims.
- **Limits**, checked before anything is decoded: at most 64 claim headers (plain and
  encoded together), 8 KiB per value, 32 KiB of claim header names and values in all.
  Exceeding one is "unavailable" (503) with a warning naming the limit: it means a
  misconfigured validator, not a bad token. Other response headers do not count.
- **Required claims**: `iss`, `aud`, `tid`, `oid`, `exp`, of the types of the
  [JSON schema](#json-protocol) (a missing one is `malformed`), and every claim the policy
  needs (`scp` for `entra`, `roles` for `entra-app`, and so on). `ver` is optional here:
  when the answer has none, the presented token's own `ver` (a string) is taken, since the
  validator has verified the token. The policy accepts only `2.0`: a returned `ver` other
  than `2.0`, or no `ver` in the answer nor in the token, is refused as `version`. When the
  answer has no `iat`, the token's own `iat` is taken in the same way.

A 2xx answer for a delegated token, then, looks like:

```http
HTTP/1.1 200 OK
Subject-Token-Claim-ver: 2.0
Subject-Token-Claim-iss: https://login.microsoftonline.com/<tid>/v2.0
Subject-Token-Claim-aud: <one of PUSH_ENTRA_CLIENT_ID>
Subject-Token-Claim-tid: <guid>
Subject-Token-Claim-oid: <guid>
Subject-Token-Claim-sub: <string>
Subject-Token-Claim-azp: <guid>
Subject-Token-Claim-scp: access_as_user
Subject-Token-Claim-exp: 1767225600
Subject-Token-Claim-nbf: 1767222000
Subject-Token-Encoded-Claim-name: Wm/DqyBBbmRlcnNzb24=
Content-Length: 0
```

### Re-checks of the returned claims

A validator can only narrow who signs in. After an accepting answer, in both protocols,
auth-svc checks, in this order:

| Check | Reason when it fails |
|---|---|
| the claims follow the schema: required claims present (`ver` too with `json`), every listed claim of its JSON type | `malformed` |
| `tid` and `oid` equal the presented token's own (unverified) `tid` and `oid`, which must be present; `sub`, when the validator returns it, equals the token's `sub` | `malformed` |
| `tid` is the token's tenant and admitted by `PUSH_ENTRA_ALLOWED_TENANTS` | `tenant` |
| `iss` equals that tenant's v2.0 issuer | `issuer` |
| `aud` (a string or an array) contains a value of `PUSH_ENTRA_CLIENT_ID` | `audience` |
| `exp` is not more than 60 s in the past | `expired` |
| `nbf`, when present (it is optional), is not more than 60 s in the future | `not_yet_valid` |

Then the claims go through exactly the same deserialization (a claim of the wrong type is
`malformed`) and the same policy as built-in validation (`version`, `app_only`, `scope`,
`role`, `client_app`, `subject`), and the returned claims become the principal's verified
claims.

### Logs

- **Refusals** keep their events and reasons and add `validator: true` and `request_id`
  (the attempt's id, the value sent in the correlation header): `auth.entra.rejected` for
  `entra`, `auth.external.rejected` (provider `entra-app`) for `entra-app`. Without a
  validator neither field is present, so built-in log lines are unchanged. Use
  `request_id` to find the validator's own log line for a refused sign-in.
- **Validator refusals** with the header protocol are also logged at info level as "the
  token validator refused a token", with the status and the `WWW-Authenticate` `error`.
- **Unavailability** is logged as "the token validator is unavailable" with the HTTP
  status or the error kind only: timed out, could not be reached, request failed, larger
  than 16 KiB or not JSON (`json`), claim headers over a limit (`headers`).
- The token, the secret, static header values, the returned claims and the validator's
  bodies are never logged.

### Security considerations

- Plain `http://` only on loopback, i.e. inside the pod; anything off the pod must use
  `https://`. The shared secret (from a file, such as a mounted Secret) is defense in
  depth: the validator must compare it in constant time. With `json`, answer 403 to a
  wrong secret (unavailable to auth-svc); with `headers`, 401 and 403 are rejections, so
  a wrong secret refuses every token as `validator`.
- The token is never logged and never placed in a URL, a body or `Original-Uri`.
  Configured header names and values are checked at start-up; headers derived from the
  request are built from parsed values and omitted unless they are visible ASCII, so they
  cannot inject headers.
- Every answer is size-limited before it is parsed: 16 KiB of body (`json`); 64 claim
  headers, 8 KiB each, 32 KiB in all (`headers`), base64 decoded only after that check.
- No validator content (`WWW-Authenticate`, bodies, other headers) reaches a client.
- The validator is trusted for the signature: it is part of auth-svc's trusted computing
  base. Run it in the same pod, from a pinned image, with as few privileges as auth-svc.
- Because tenant, issuer, audience, lifetime and the full policy are applied again, a
  misconfigured validator cannot widen who may sign in beyond what `PUSH_ENTRA_*` allows;
  it can only narrow it (or make sign-in unavailable).

### With the Helm chart

`auth.signIn.entra.validator` sets the variables, only with an Entra provider and a
non-empty `url`: `url`, `protocol` (`json`), `timeoutMs` (2000) and `correlationHeader`
(`X-Request-Id`; empty sends none) always, `secretFile` and `requestHeaders` when set, and
`claimHeaderPrefix` / `encodedClaimHeaderPrefix` (empty reads no encoded claims) only with
`protocol: headers`. `requestHeaders` is a map of name to string value (quote numbers:
`"1"`), rendered as a JSON object with sorted keys, so a value may contain `;`.
`auth.extraContainers`, `auth.extraVolumes` and `auth.extraVolumeMounts` are rendered
verbatim into the auth Deployment (after the auth container, into the pod's volumes and
into the auth container's mounts).

Whether or not Entra sign-in is on, the chart refuses: an `http://` URL to a non-loopback
host, user info or a fragment; a `timeoutMs` outside 100 to 10000; a relative
`secretFile`; a `protocol` other than `json` or `headers`; more than 32 request headers, a
name that is no RFC 9110 token, is reserved or is given twice, a value that is not a
string or not 1 to 1024 visible ASCII characters (failures name the header, never its
value); a correlation header that is no token or is reserved; an empty or non-token
`claimHeaderPrefix`, a non-token `encodedClaimHeaderPrefix` or one that begins
`claimHeaderPrefix` (equal to it or a prefix of it, case-insensitively); and extras that are not lists. It does not harden extra containers: set their `securityContext` and
`resources` yourself.

**JSON protocol**, with a validator written for auth-svc:

```yaml
auth:
  signIn:
    providers: entra,entra-app
    entra:
      clientIds: [11111111-0000-4000-8000-000000000001]
      tenants: [33333333-0000-4000-8000-000000000003]
      validator:
        url: http://127.0.0.1:8099/validate
        timeoutMs: 2000
        secretFile: /etc/push/validator/secret
  extraVolumes:
    - name: validator-secret
      secret:
        secretName: push-token-validator     # yours; key "secret"
        defaultMode: 0444                    # auth-svc runs as 65532, without fsGroup
  extraVolumeMounts:                         # into the auth container
    - name: validator-secret
      mountPath: /etc/push/validator
      readOnly: true
  extraContainers:
    - name: token-validator
      image: registry.example.com/org/token-validator:1.2.3@sha256:<digest>  # pinned
      args: [--listen=127.0.0.1:8099, --secret-file=/etc/validator/secret]
      volumeMounts:
        - name: validator-secret
          mountPath: /etc/validator
          readOnly: true
      securityContext:
        runAsNonRoot: true
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: {drop: [ALL]}
        seccompProfile: {type: RuntimeDefault}
      resources:
        requests: {cpu: 50m, memory: 64Mi}
        limits: {cpu: 500m, memory: 256Mi}
```

**Header protocol**, with an off-the-shelf forward-auth validator as a sidecar:

```yaml
auth:
  signIn:
    providers: entra,entra-app
    entra:
      clientIds: [11111111-0000-4000-8000-000000000001]
      tenants: [33333333-0000-4000-8000-000000000003]
      validator:
        url: http://127.0.0.1:8099/auth
        protocol: headers
        timeoutMs: 2000
        secretFile: /etc/push/validator/secret
        correlationHeader: X-Request-Id
        requestHeaders:
          Return-All-Subject-Token-Claims: "1"   # ask the validator for the claims
        claimHeaderPrefix: Subject-Token-Claim-
        encodedClaimHeaderPrefix: Subject-Token-Encoded-Claim-
  extraVolumes:
    - name: validator-secret
      secret:
        secretName: push-token-validator     # yours; key "secret"
        defaultMode: 0444                    # auth-svc runs as 65532, without fsGroup
  extraVolumeMounts:                         # into the auth container
    - name: validator-secret
      mountPath: /etc/push/validator
      readOnly: true
  extraContainers:
    - name: forward-auth
      image: registry.example.com/org/forward-auth-validator:2.4.0@sha256:<digest>  # pinned
      args: [--listen=127.0.0.1:8099, --shared-secret-file=/etc/validator/secret]
      volumeMounts:
        - name: validator-secret
          mountPath: /etc/validator
          readOnly: true
      securityContext:
        runAsNonRoot: true
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: {drop: [ALL]}
        seccompProfile: {type: RuntimeDefault}
      resources:
        requests: {cpu: 50m, memory: 64Mi}
        limits: {cpu: 500m, memory: 256Mi}
```

The sidecars' flags are your validator's own; it should listen on loopback only, so no
Service or ingress rule reaches it. Both containers read the same mounted Secret. Your
validator's own settings (the tenant, the accepted audiences, which claims it returns and
under which prefix) must match auth-svc's.

**Network policy.** Unchanged: the sidecar shares the pod's network and so its egress
rules. It needs the same Entra ID egress that built-in validation needs
([Network](#7-network): `networkPolicy.egress.entraSignInCidrs`, a proxy, or your own
rules), plus whatever else your validator calls.

### Backward compatibility

Purely additive. With `PUSH_ENTRA_VALIDATOR_URL` unset no code path, request, log line or
chart output changes. `json` stays the default, so a validator written for the first
contract keeps working; it now also receives `Original-Uri`, `Original-Method`,
`X-Forwarded-For` and `X-Request-Id`, which it may ignore (an empty
`PUSH_ENTRA_VALIDATOR_CORRELATION_HEADER` drops the request id). The `Authenticator` trait
gains `authenticate_with(token, &RequestMeta)`, which defaults to `authenticate`: external
authenticators need no change. A wrapper that builds these types in code may need a
one-line change, see [Your own wrapper](#your-own-wrapper).

## Your own wrapper

auth-svc is two crates ([spec](superpowers/specs/2026-10-19-pluggable-identity-design.md)):
`crates/push-auth-core`, the library (accounts, devices, tokens, the API, the admin API, the
Entra ID check, the migrations), and `crates/push-auth`, a thin binary that reads the
configuration and calls `push_auth_core::serve`. The image, the chart and this guide use
the binary. To change who may sign in, or how tokens are checked, write your own binary
of ~40 lines that calls `serve_with` with:

- an **`Authenticator`** (`provider()`, `max_session()`, `authenticate(token)` giving a
  `Principal { provider, issuer, subject, name, email, claims }`): served at
  `/v1/auth/{provider}` when `PUSH_AUTH_PROVIDERS` names `external`. Accounts are found by
  `(provider, issuer, subject)`, never by the address;
- an **`Admission`** (`admit(principal)` giving `Admit`, `Refuse` or `Unavailable`): asked
  after the token is accepted and before any account is found or created, for every
  sign-in by token, Entra ID's included.

`crates/push-auth/examples/custom_identity.rs` is a tested starting point: it wraps the
built-in Entra ID check (keeping the provider id `entra`, so `/v1/auth/entra` and the SDK's
`sign_in_with_entra` keep working), refuses guest accounts, and admits only the members of
the group `EXAMPLE_REQUIRED_GROUP` (the API registration must emit the `groups` claim). It
runs with `PUSH_AUTH_PROVIDERS=external` (plus `password` if wanted) and the usual
`PUSH_ENTRA_*` variables, which the wrapper reads itself (`EntraSettings::from_env`).

**Public API additions of the external token validator** (`push-auth-core`, additive):

- `EntraSettings` gains `pub validator: Option<ValidatorSettings>`: a wrapper that builds
  `EntraSettings` with a struct literal adds `validator: None` (or uses
  `EntraSettings::from_env`, which reads `PUSH_ENTRA_VALIDATOR_*`). `EntraSignIn::new`
  refuses `ValidatorSettings` built in code that the variables would refuse.
- `entra::Reason` gains `Reason::Validator`: an exhaustive `match` on it needs an arm.
- `identity::RequestMeta` (`original_uri`, `method`, `client_ip`, `request_id`; build it
  with `RequestMeta::default()`, it is `#[non_exhaustive]`) and the `Authenticator` method
  `authenticate_with(token, &RequestMeta)`, which defaults to `authenticate`: an
  authenticator may override it to see the sign-in request; `request_id` is set only for a
  route checked by an external token validator.

Rules the service enforces at start-up: `external` needs an authenticator and an
authenticator needs `external`; its id is 1 to 32 lower-case letters, digits or `-`, not a
route of auth-svc (`signup`, `verify`, `login`, `password`, `refresh`, `jwks`), not the
built-in `entra-app` or `agent-key`, and not `entra` beside `PUSH_AUTH_PROVIDERS=entra`;
its maximum session is 1 s to 720 h. An admission needs a sign-in by token (`entra`,
`entra-app`, `agent-key`, `external` or an
[OpenID provider](openid-sign-in.md)). Anything else stops start-up with a message that
says what to change.

**Building an image.** Copy the example into a binary crate of your own that depends on
`push-auth-core` (by path, with this repository as a submodule), build it in the builder
stage of `deploy/docker/Dockerfile`, and put the binary at `/usr/local/bin/push-auth` in
the `auth` target, for example:

```dockerfile
RUN cargo build --release --locked -p my-push-auth \
    && cp target/release/my-push-auth /out/push-auth
```

Do not ship the example itself: Cargo builds examples with the package's
dev-dependencies, which enable `push-auth-core`'s `testing` feature (the stub issuer's
public test keys). For the same reason, never build your crate together with
`push-smoke`. Then set `images.auth` in the chart to your
image and `auth.signIn.providers` (`PUSH_AUTH_PROVIDERS`) to include `external`; nothing
else in the chart changes.

**Duties of a custom authenticator.** It is the only check between a token and an
account. It must verify the signature with the issuer's published keys and pin the
algorithm (never `none` or a symmetric one with a public key); check the issuer, the
audience (your API, not Graph or an ID token), `exp` and `nbf`; accept only delegated user
tokens (no client-credentials tokens); give a `subject` that is stable and immutable at
that `issuer` (Entra ID: `oid`, never the UPN or the address), at most 128 characters,
and an issuer of at most 256; and never log the token or its claims (an `Unavailable` text
must not hold them either). A principal that breaks these limits, or names another
provider, is refused as a rejected token. Put the token's `iat` into the claims: after
[`revoke-sessions`](#admin-api), a person's token without it is refused.

**Answers and events.** The token comes from `Authorization: Bearer` or the JSON body's
`token` (both present and different: 400 `invalid`); the per-IP rate limit runs before the
authenticator. For provider `entra` the answers and events are those above. For another
provider: a rejected token is 401 `token_invalid` and `auth.external.rejected` (provider,
reason); an unavailable provider 503 `identity_unavailable`; sign-ins
`auth.external.success`/`auth.external.failure` and `auth.external.provisioned`. For every
provider, an admission's `Refuse` is 403 `sign_in_not_permitted` with
`auth.external.not_permitted` (provider, issuer) and creates no account, also on a device
renewal; its `Unavailable` is 503 `identity_unavailable`.
