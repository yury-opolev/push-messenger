# Consumer deployment configuration

push-messenger is a reusable core: consumers include it (for example as a Git
submodule) and build their own scaffolding around it. This guide is the contract of the
Helm chart `deploy/helm/push-messenger` for such consumers.

Source builds require **Rust 1.91.1 or newer** (the workspace MSRV); the optional
`calls-media`/`voice` features additionally require CMake.
Use matching service images built from the same source revision. Merely deploying
prebuilt images with Helm does not require a Rust toolchain.

## Deleted-agent upgrades

For deleted-agent upgrades, use matching service images, run the usual migration jobs,
and follow the [backfill and worker-role guide](deleted-accounts.md#repair-and-backfill)
before rolling out the chart.

## Migrations and long transactions

**Do not migrate while a backup (`pg_dump`) or another long transaction runs on the database.** A migration that changes a table waits
until every open transaction on that table ends. Every query that comes later waits behind it. For a table of
auth-svc that means that nobody can sign in.

New migrations wait at most five seconds for a lock. Then they fail and change nothing, and you run them again.
The auth migrations of 0.1.10 and 0.1.11 have no such limit.

## Ownership

The chart deploys the four services, bundled PostgreSQL 17 and Redis, and their
release-scoped NetworkPolicies into one namespace. Consumers own:

- Infrastructure, clusters, cluster metadata and NetworkPolicy enforcement (CNI).
- Ingress/Gateway controllers, domains, DNS and TLS certificates.
- Secret delivery (for example Azure Key Vault with its own sync/CSI tooling).
- Images: building (`deploy/docker/Dockerfile`), registries, publication and digests.
- CI/CD, version selection, deployment, backups and capacity acceptance.

The chart installs no controller, CRD, Gateway API resource, certificate issuer,
ExternalSecret/CSI object, registry or pipeline, and nothing cluster-scoped. Managed
databases, multi-node HA and automatic secret rotation are out of scope; rotation in
stages is opt-in, see [Two-slot secret rotation](#two-slot-secret-rotation-secretsoverlap),
as is reloading keys without restarts ([`secrets.reload`](#secret-rotation-without-restarts-secretsreload))
(the chart can use managed PostgreSQL and Redis the consumer provisions, see
[Managed datastores with Microsoft Entra ID](#managed-datastores-with-microsoft-entra-id)).
Using the chart requires no GitHub Actions, GHCR or particular cloud.

Every container runs with `RuntimeDefault` seccomp, no privilege escalation and a
read-only root filesystem. The services and Redis run as non-root with no capabilities.
The bundled PostgreSQL's image entrypoint starts as root only to hand PGDATA and its
socket directory to the `postgres` user, so it keeps just `CHOWN`, `DAC_OVERRIDE`,
`FOWNER`, `SETGID` and `SETUID`; the server itself runs as `postgres` with none.

## Credentials

### Chart-managed (default, local development)

With `secrets.existingSecret: ""` and `secrets.volume: {}` the chart generates every credential on install,
stores them in `<release>-secrets` (`helm.sh/resource-policy: keep`) and reads them back
with `lookup` on upgrades. A render therefore **contains credentials** and needs cluster
access to reuse them: never send its output to shared logs or artifacts.
`auth.signingKey` / `auth.linkKey`, when set by hand, are validated at render time.

### Consumer-managed Secret

```yaml
secrets:
  existingSecret: consumer-credentials
```

The chart references that Secret in the release namespace and does **not** create,
adopt, read, update or delete it. It never generates fallback credentials and renders
offline (no `lookup`). Inline credentials conflict and are refused by name:
`postgres.password`, `postgres.messagingPassword`, `postgres.authPassword`,
`postgres.workerPassword`, `redis.password`, `auth.signingKey`, `auth.linkKey`,
`worker.email.resendApiKey` and `worker.email.webhookSecret`.

Each workload receives only the keys it uses, as individual `secretKeyRef`s (never
`envFrom`, never `optional`). Key names are fixed:

| Key | Required by / condition | Decoded value contract |
|---|---|---|
| `postgres-password` | bundled Postgres | bootstrap administrator `push` password |
| `messaging-db-password` | Postgres empty-volume initialization | `push_messaging` role password |
| `database-url` | message-svc | `postgres://push_messaging:<password>@<release>-postgres:5432/push_messaging` |
| `auth-db-password` | Postgres empty-volume initialization | `push_auth` role password |
| `auth-database-url` | auth-svc | `postgres://push_auth:<password>@<release>-postgres:5432/push_auth` |
| `worker-db-password` | Postgres empty-volume initialization | `push_worker` role password |
| `worker-database-url` | worker | `postgres://push_worker:<password>@<release>-postgres:5432/push_worker` |
| `worker-auth-database-url` | worker | `postgres://push_worker:<same-password>@<release>-postgres:5432/push_auth` |
| `redis-password` | Redis | Redis AUTH password |
| `redis-url` | message-svc, auth-svc, gateway | `redis://:<same-password>@<release>-redis:6379` |
| `auth-signing-key` | auth-svc; DEV ONLY smoke test | standard base64 of exactly 32 bytes (Ed25519 seed) |
| `auth-link-key` | auth-svc | standard base64 of at least 32 bytes |
| `accounts-token` | worker, message-svc | 32-256 visible ASCII characters |
| `directory-token` | auth-svc, message-svc | 32-256 visible ASCII characters, distinct from both other API tokens |
| `messaging-token` | gateway, message-svc | 32-256 visible ASCII characters, distinct from both other API tokens |
| `resend-api-key` | worker when `worker.email.sender: resend` | Resend API key |
| `resend-webhook-secret` | worker when `worker.email.webhook.enabled: true` | Svix signing secret `whsec_...` |
| `auth-admin-token` | auth-svc when `auth.admin.enabled: true` | the admin API's bearer token, 32 to 256 visible ASCII characters |
| `turn-shared-secret` | auth-svc and coturn when `calls.enabled` with `calls.turn.mode` `internal`; auth-svc with `external` `generic` | the TURN REST shared secret, at least 16 visible ASCII characters (letters and digits recommended); generated (48 characters) for a chart-managed Secret in `internal` mode |
| `turn-cloudflare-token` | auth-svc with `external` `cloudflare` | the Cloudflare TURN key's API token |
| `turn-twilio-token` | auth-svc with `external` `twilio` | the Twilio account's auth token |
| `attachment-link-key` | message-svc only, when `attachments.enabled` (the default) | the HMAC key of attachment download links: standard base64 of at least 32 bytes, e.g. `openssl rand -base64 32`; generated (32 random bytes) for a chart-managed Secret |
| `web-push-private-key` | message-svc only, when `webPush.enabled` | the key that signs web pushes: a P-256 private key in PKCS#8 as PEM, as `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` writes it. Never generated by the chart: add it by hand, also to a chart-managed Secret, where upgrades and rollbacks leave it alone ([web-push.md](web-push.md#2-set-up)). Not part of the two-slot rotation: message-svc reads it at start only |
| `audit-database-url` | push-audit, when `auditService.enabled` with `postgres.external.auth: password` or the bundled PostgreSQL | message-svc's database as push-audit's drain role (docs/audit-trail.md) |
| `audit-hot-database-url`, `audit-hot-owner-url` | push-audit, when `auditService.enabled` with a password login and `audit.hot.backend` `postgres` | the hot database as the service's login, and as its owner for `push-audit migrate` (docs/audit-trail.md) |
| `audit-db-password`, `audit-owner-db-password` | Postgres empty-volume initialization, bundled PostgreSQL | the `push_audit` login password and the `push_audit_owner` password. Neither role is a superuser. The chart keeps them even while audit is off. Set your own with `postgres.auditPassword` and `postgres.auditOwnerPassword`. |
| the key named by `audit.sink.export[].secretKey` | push-audit, for a forwarding sink | the webhook signing secret, or the OTLP bearer token (docs/audit-trail.md, "Forwarding sinks"). The pod gets it as `PUSH_AUDIT_FORWARD_SECRET_<i>`. `auditService.forward.caConfigMap` and `.egress` set the extra authorities and the egress to the sinks. |

The three `turn-*` keys may be named otherwise in a consumer-managed Secret:
`calls.turn.external.sharedSecret`, `.cloudflare.apiTokenSecret` and
`.twilio.authTokenSecret` name the key (never hold the value). `external` modes need a
consumer-managed Secret or `secrets.volume`: the chart never stores a provider's secret.

Kubernetes `data` values carry an outer base64 encoding; the decoded auth keys are
themselves standard base64. Do not double-encode values given as `stringData`.

The bundled database bootstrap requires **ASCII letters and digits only** for the
database and Redis passwords; each password must agree with the URL embedding it.
URL hosts depend on the actual release name (and namespace, if you qualify them).
The role passwords are applied only when PostgreSQL initialises an empty volume:
changing them later requires coordinated role changes (see
[the upgrade runbook](deployment-upgrade.md)). The chart cannot validate credentials
against the backing services; external datastores are configured separately (below).
An external Redis must be version 6 or later: the services' command connections speak
RESP3 (`HELLO 3`).

Materialize the Secret before the workloads start. Helm cannot inspect it offline:
a missing required key stops that workload with a Kubernetes
`CreateContainerConfigError`, and invalid formats or credentials fail application
start-up or readiness. Neither falls back to generated credentials. Changing the
Secret's content does not roll workloads or rotate database roles; coordinate
backing-service changes and rollouts yourself.

### Consumer-mounted application keys (CSI, without Secret sync)

Attachment encryption KEKs and static object-store credentials use the separate
message-svc-only `attachments.storageSecrets.volume`, not this application-key source.
In particular, global CSI/projected sources with reload enabled expose their whole
directory to all services: never include attachment storage credentials there. Use a
dedicated Secret/SecretProviderClass; see [attachment storage isolation](attachments.md#local-files-and-development-helm-rehearsal).

Set `secrets.volume` to a consumer-supplied Kubernetes **VolumeSource**, without a
`name`. The chart supplies its name, `application-keys`, and read-only **individual
file** mounts using `subPath` on auth, message-svc, gateway and worker. Each container
can read only the application-key files it consumes, not the volume root or other
workloads' keys (with
[`secrets.reload`](#secret-rotation-without-restarts-secretsreload), which mounts the key
directory whole, this holds for a `secret` source without `items` only).
It neither creates a CSI driver nor creates a `SecretProviderClass`.
Example values:

```yaml
secrets:
  existingSecret: ""
  volume:
    csi:
      driver: secrets-store.csi.k8s.io
      readOnly: true
      volumeAttributes:
        secretProviderClass: push-application-keys
  mountPath: /etc/push/application-keys
  files:
    auth-signing-key: auth-signing-key
    auth-link-key: auth-link-key
    accounts-token: accounts-token
    directory-token: directory-token
    messaging-token: messaging-token
    auth-admin-token: auth-admin-token
    resend-api-key: resend-api-key
    resend-webhook-secret: resend-webhook-secret
    turn-shared-secret: turn-shared-secret
    turn-cloudflare-token: turn-cloudflare-token
    turn-twilio-token: turn-twilio-token
    attachment-link-key: attachment-link-key
```

`mountPath` defaults as shown and must be an absolute, non-root path with no traversal
or trailing slash. `files` defaults to the existing Secret key names. Override a value
to change its filename; filenames cannot contain directory separators, be `.`, or
start with `..` (reserved Kubernetes projection directories, including `..data`).
Nonempty filenames must be distinct across all keys, including disabled optional
keys, so aliases cannot expose another workload's key or duplicate a mount path.
File mount paths must not overlap chart-reserved volume trees: `/etc/push/entra-ca`,
`/etc/push/authority-ca`, `/etc/push/postgres-ca`, `/etc/push/redis-ca`,
`/var/run/secrets`, `/data` and `/operator-accounts`.
Required files cannot have empty filenames. Admin and email filenames are
required only when those features are enabled; absent admin configuration remains
disabled and the chart neither references nor mounts its file; the same holds for
`attachment-link-key` with `attachments.enabled: false`. Inline application
key values and `secrets.existingSecret` conflict with mounted mode and are refused.

| Existing key / default filename | File environment variable | Consumers |
|---|---|---|
| `auth-signing-key` | `PUSH_AUTH_SIGNING_KEY_FILE` | auth |
| `auth-link-key` | `PUSH_AUTH_LINK_KEY_FILE` | auth |
| `accounts-token` | `PUSH_ACCOUNTS_TOKEN_FILE` | worker, message-svc |
| `directory-token` | `PUSH_DIRECTORY_TOKEN_FILE` | auth, message-svc |
| `messaging-token` | `PUSH_MESSAGING_TOKEN_FILE` | gateway, message-svc |
| `auth-admin-token` | `PUSH_AUTH_ADMIN_TOKEN_FILE` | auth, when admin enabled |
| `resend-api-key` | `PUSH_RESEND_API_KEY_FILE` | worker, when Resend selected |
| `resend-webhook-secret` | `PUSH_RESEND_WEBHOOK_SECRET_FILE` | worker, when webhook enabled |
| `turn-shared-secret` | `PUSH_TURN_SHARED_SECRET_FILE` | auth and coturn (its init container, or with `secretSource: database` its seed and sync containers), when calls use `internal` or `external` `generic` TURN |
| `turn-cloudflare-token` | `PUSH_TURN_CLOUDFLARE_TOKEN_FILE` | auth, with `external` `cloudflare` |
| `turn-twilio-token` | `PUSH_TURN_TWILIO_TOKEN_FILE` | auth, with `external` `twilio` |
| `attachment-link-key` | `PUSH_ATTACHMENT_LINK_KEY_FILE` | message-svc, when attachments enabled |

The DEV password smoke hook also uses `auth-signing-key`, via
`PUSH_SMOKE_SIGNING_KEY_FILE`. Operator Entra smoke receives **no application keys**.
The migration Job and its init containers receive neither the volume nor key
variables; its distinct `-migrate-egress` hook policy is unchanged.

Contents are the **decoded values** in the earlier table: notably, signing and link
key files contain standard base64 text, not decoded binary seeds and not an extra
Kubernetes `data` encoding. The shared `push-credentials` reader reads files **once at
startup** (with [`secrets.reload`](#secret-rotation-without-restarts-secretsreload) the
reloadable ones also while running), removes terminal CR/LF characters only, and otherwise preserves contents
(including spaces and embedded newlines, which the existing format validators may
reject). Direct environment values are not trimmed and continue working outside the
chart. Setting both a direct variable and its `_FILE` alternative, even to empty
strings, fails startup. Missing, unreadable, empty and non-UTF-8 files fail startup;
there is no fallback, secret content or path in configuration errors.

Only the files in the consumer table are bound into each workload (with `secrets.reload`
the key directory is mounted whole instead, see below), at
`<mountPath>/<filename>` matching its `_FILE` variables; the signing seed and link key
are not mounted into gateway, message-svc or worker. The DEV password smoke hook
mounts only the signing key. The consumer still owns the source volume's contents,
provider aliases and access policy; configure regular key files, not directory
aliases, and do not point different filenames at the same backing credential or
include unrelated credentials. Ensure the CSI driver makes its files readable by
the non-root service user. With bundled datastores their existing
chart-managed Secret still holds **datastore keys only**. With external Entra datastores
no credential Secret is rendered at all. Datastore password URLs, CA bundles and Azure
identity token files are separate mechanisms, not covered by this setting.
External password-mode datastores still require `secrets.existingSecret`; this
mutually exclusive mounted mode supports bundled datastores or external Entra
datastores, not a hybrid external password Secret plus mounted application keys.

For example, the consumer may create this Azure provider resource in the release
namespace (placeholders are consumer-owned; **no `secretObjects` Secret sync**):

```yaml
apiVersion: secrets-store.csi.x-k8s.io/v1
kind: SecretProviderClass
metadata:
  name: push-application-keys
spec:
  provider: azure
  parameters:
    usePodIdentity: "false"
    clientID: "<key-vault-workload-identity-client-id>"
    tenantId: "<tenant-id>"
    keyvaultName: "<vault-name>"
    objects: |
      array:
        - |
          objectName: auth-signing-key
          objectType: secret
          objectAlias: auth-signing-key
        - |
          objectName: auth-link-key
          objectType: secret
          objectAlias: auth-link-key
        - |
          objectName: accounts-token
          objectType: secret
          objectAlias: accounts-token
        - |
          objectName: directory-token
          objectType: secret
          objectAlias: directory-token
        - |
          objectName: messaging-token
          objectType: secret
          objectAlias: messaging-token
        - |
          objectName: attachment-link-key
          objectType: secret
          objectAlias: attachment-link-key
```

Add objects for admin and Resend only when needed, matching the filenames above.
The consumer installs/configures Secrets Store CSI and its Azure provider, grants
vault access, and configures workload identity federation/token projection for each
ServiceAccount mounting this class (including a DEV smoke hook if used). This is
independent of the datastores' identities. The chart creates no dummy workload to
trigger synchronization and requires no Kubernetes Secret for application keys.

For rotation, update the provider's backing values and coordinate a rollout of the
affected Deployments, verifying that replacement pods mount the new values.
**CSI driver rotation updates are not propagated to `subPath` binds in existing
containers**; checking an existing container's bound file does not verify delivery
of the rotated value. Running processes also read files only at startup, not on
changes. A coordinated rollout is required even when CSI auto-rotation is enabled,
unless [`secrets.reload`](#secret-rotation-without-restarts-secretsreload) mounts the
volume whole and the services read the files again.
Without `secrets.overlap` every credential has one value: coordinate internal-token
readers and callers, because mixed generations can reject calls, and signing/link key
replacement invalidates existing tokens or links.

#### Two-slot secret rotation (`secrets.overlap`)

`secrets.overlap: true` is an explicit opt-in, off by default, and needs
`secrets.existingSecret` or `secrets.volume`: the chart never generates a standby, and an
inline or generated Secret cannot enable it. With it, the components that verify a
credential read a second value beside the first, held under the same name with a
`-secondary` suffix (also a file name under `secrets.files`):

| Component | Keys read in addition to the primary ones |
|---|---|
| auth-svc | `auth-signing-key-secondary`, `auth-link-key-secondary`, and `auth-admin-token-secondary` when `auth.admin.enabled` |
| message-svc | `accounts-token-secondary`, `directory-token-secondary`, `messaging-token-secondary`, and `attachment-link-key-secondary` when `attachments.enabled` |
| coturn (internal TURN only) | `turn-shared-secret-secondary` |

The runtime keeps one primary and one secondary per credential:

- auth-svc issues access tokens, links and TURN credentials with the primary only. It
  verifies access tokens by `kid` against both keys and publishes both public keys in its
  JWKS; tokens without a `kid` are verified against the primary. Links and the admin token
  are accepted when they match either value.
- message-svc accepts either value of each of the Accounts, Directory and Messaging tokens
  from its callers. Callers present their primary only. All six values must differ. It
  signs attachment download links with the primary link key and accepts links signed
  with either.
- coturn gets both TURN secrets (two `static-auth-secret` entries), so credentials minted
  with either authenticate. auth-svc has no secondary TURN value: the issuer is the
  consumer's rollout to coordinate.
- A missing or empty secondary, one equal to its primary, or a secondary set without the
  opt-in stops the container at start. Error messages name the setting, never a value or
  path. Existing single-primary deployments render and behave as before.

Without [`secrets.reload`](#secret-rotation-without-restarts-secretsreload) every
container reads its keys at start-up only: restart the workloads after a Secret
changes (`subPath` binds and environment variables do not update in place, and the chart's
pod checksum does not cover application Secrets). A rotation runs in stages, each a
rollout, so that no verifier is ever behind its issuer: first give every verifier the
incoming value as its secondary; then, once every verifier has restarted and any remaining
issuer-side cache has aged out, make it the primary on the issuers and verifiers; finally
drop the old value after the longest credential issued with it has expired. The gateway
and worker, which only present or verify through auth-svc's JWKS, hold primaries only.
Credential lifetimes are not shortened by rotation, and a vault's expiry date is metadata,
not a cutoff the services enforce. Rotation gives no continuity guarantee to active calls;
see [calls.md](calls.md#138-troubleshooting-turn).

`test-chart.ps1` checks the rendering; `test-chart-cluster.ps1` makes allocations against
coturn with credentials from both secrets and from a third, unrelated one, in CI on kind.

#### Secret rotation without restarts (`secrets.reload`)

`secrets.reload: true` is an explicit opt-in, off by default: auth-svc, message-svc, the
gateway and the worker then read their key files again while they run, so a rotation only
changes the files and nothing restarts. `secrets.reloadIntervalSeconds` (default `30`, 1 to
3600) sets how often; it also paces coturn's secret sync with
`calls.turn.internal.secretSource: database` ([calls.md](calls.md#134-coturn-in-the-chart)).
The chart sets `PUSH_SECRET_RELOAD=true` and `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` on those
four services; when running them yourself, the interval without `PUSH_SECRET_RELOAD=true`
is refused. Requirements:

- `secrets.volume`. Reload is refused with `secrets.existingSecret` (whose keys reach the
  services as environment variables) and with chart-managed inline keys: environment
  variables cannot change in a running process.
- The key directory is mounted whole, read-only, at `secrets.mountPath` in every
  container that reads application keys, instead of the per-file `subPath` binds above: a
  `subPath` bind never sees an update. coturn's TURN secret sync
  (`calls.turn.internal.secretSource: database`) mounts it whole too, also without reload.
  What such a container sees depends on the source:
  - A `secret` source without `items` (the recommended one): each pod gets a volume of its
    own, `application-keys-<component>` (`auth`, `message-svc`, `gateway`, `worker`,
    `smoke`, `coturn`), with your `secret` settings (`secretName`, `defaultMode`,
    `optional`) plus `items` listing exactly the files that component reads, each with
    `key` and `path` equal to its `secrets.files` filename (the Secret's keys are the
    filenames, as with the `subPath` binds). The gateway sees only the Messaging token
    (`attachment-link-key` is message-svc's alone),
    auth-svc only its keys (with their secondaries, the admin token when enabled, the TURN
    secret with calls), coturn only `turn-shared-secret` (and its secondary).
  - Any other source (`csi`, `projected`, `configMap`, ...) or a `secret` source with its
    own `items`: the one shared `application-keys` volume is mounted whole, so every such
    container sees every file of the volume, not only the keys it consumes. Let the
    volume hold the application keys only, and narrow it where the source allows.

  `secrets.mountPath` must also stay clear of coturn's
  `/etc/coturn`, `/run/coturn`, `/var/tmp`, `/var/lib/coturn` and `/opt/coturn`.
- Every reloadable variable a service reads comes from its `_FILE` (as the chart renders
  it); a direct value is refused at start-up, since it could never change.

```yaml
secrets:
  volume:
    secret:
      secretName: push-application-keys
  overlap: true
  reload: true
  reloadIntervalSeconds: 30
```

| Service | Reloaded from their files |
|---|---|
| auth-svc | `PUSH_AUTH_SIGNING_KEY`, `PUSH_AUTH_LINK_KEY`, `PUSH_AUTH_ADMIN_TOKEN` and their `_SECONDARY`; `PUSH_DIRECTORY_TOKEN`; `PUSH_TURN_SHARED_SECRET` (`internal` and `generic` TURN) |
| message-svc | `PUSH_ACCOUNTS_TOKEN`, `PUSH_DIRECTORY_TOKEN`, `PUSH_MESSAGING_TOKEN` and their `_SECONDARY` (an API without a token at start-up stays off); `PUSH_ATTACHMENT_LINK_KEY` and its `_SECONDARY` (attachments) |
| gateway | `PUSH_MESSAGING_TOKEN` |
| worker | `PUSH_ACCOUNTS_TOKEN` |

Other secrets (the Resend keys, Cloudflare and Twilio tokens, datastore credentials, the
Entra validator secret) are still read at start-up only: rotating them needs a restart.

How a reload behaves:

- Each service polls its files every interval (polling follows the kubelet's atomic
  `..data` swap of a mounted Secret). A primary and its secondary are reloaded together
  when either file changes.
- The new pair is checked with the start-up rules: well-formed signing and link keys,
  token lengths, a secondary that differs from its primary. An unreadable or invalid file
  keeps the previous value, logs a warning naming the variable, counts `invalid` and is
  retried on the next poll. message-svc also refuses a reloaded token that another of its
  three APIs currently accepts (its primary or secondary), as at start-up.
- Issuers use the current primary at the moment of use (access tokens, links, TURN
  credentials, outbound bearer tokens); validators accept the current primary and
  secondary. auth-svc's JWKS serves the current primary and secondary public keys, and
  the gateway fetches the set again when a token carries an unknown `kid`.

A change reaches the services after the kubelet's Secret volume update delay (typically up
to about a minute; it depends on the kubelet's sync period and cache) plus up to one
reload interval: the **propagation time**. With `secrets.overlap`, a rotation controller
updates the Secret in this order:

1. Write the new value into the secondary slot (`<key>-secondary`). Validators accept it
   within the propagation time.
2. Wait at least the propagation time.
3. Flip primary and secondary in **one** Secret update: the new value as primary, the old
   one as secondary. Issuers switch while validators still accept the old value.
4. Wait for what was issued with the old value to expire: access tokens (30 minutes),
   links (their expiry), attachment download links (`attachments.linkTtlSeconds`), TURN
   credentials (`calls.turn.ttlSeconds`).
5. Replace the secondary with a fresh standby (or the next value).

The chart's coturn with `calls.turn.internal.secretSource: config` (the default) reads
its TURN secrets only at start, and the chart never restarts it on a Secret change, while
auth-svc issues TURN credentials from the new primary right after the flip: restart coturn
(`kubectl rollout restart deploy/<release>-coturn`, which drops relayed calls) after
step 1 has propagated and before the flip in step 3, or allocations fail with 401 until
it restarts (the install notes warn about this combination). With `secretSource:
database` nothing restarts: its sidecar follows the Secret like the services.

`secrets.reload` without `secrets.overlap` is not seamless: each secret has one value, and
issuers and validators pick up a change independently, each within its own propagation
time, so requests signed with the new value can meet a validator that still holds the old
one (and the reverse); a signing-key change also invalidates every access token and link
issued with the old key, which signs users out. Use `secrets.overlap` for rotations.

Never set both slots to the same value, not even for a moment: the files of one Secret
update land together atomically, but separate updates can be seen a poll apart, and an
equal pair is refused (the previous pair is kept until a valid one arrives).

Observability: each service's health listener `/metrics` serves
`push_secret_reload_total{secret,result="changed|unchanged|invalid"}` and
`push_secret_last_change_timestamp_seconds{secret}` (the start-up load until the first
change), labelled with the variable name. auth-svc and message-svc append them to their
existing metrics; the gateway and worker serve `/metrics` on their health port only with
reload on. A reload logs "secret reloaded from its file" with the variable's name. Nothing
logs or exposes a value or a hash of one.

A deployment that enables reload and still restarts its pods after a change keeps working:
start-up reads and validates the files as before. Unit and service tests cover the reload;
`test-chart.ps1` checks the rendering and refusals, and `test-chart-cluster.ps1` submits
reload with a mounted Secret volume to a real API server (server-side dry run) on kind.

### Managed datastores with Microsoft Entra ID

With `postgres.enabled: false` / `redis.enabled: false` and `auth: azure-entra` the
services reach external Azure Database for PostgreSQL and Azure Managed Redis with
Microsoft Entra ID tokens from workload identity, one ServiceAccount per workload, an
optional migration Job and opt-in egress NetworkPolicies: see
[deployment-azure-entra.md](deployment-azure-entra.md). The Secret's database and Redis
keys (`postgres-password`, `*-db-password`, `*database-url`, `redis-password`,
`redis-url`) are then unused and not rendered; application keys use the selected
Secret or mounted-volume mode above.

### Microsoft Entra ID sign-in

`auth.signIn` turns on Entra ID sign-in beside or instead of email and password
([guide](entra-sign-in.md#with-the-helm-chart)). Entra-only (`providers: entra`) needs no
`resend-api-key` or `resend-webhook-secret` in a consumer-managed Secret and no email
provider at all (the worker runs with `PUSH_EMAIL_SENDER=none` and no link-page Ingress is
rendered); every other key is unchanged. With egress policies auth-svc then needs HTTPS to
`login.microsoftonline.com`: `networkPolicy.egress.entraSignInCidrs` (auth-svc only) or a
proxy (`auth.signIn.entra.httpsProxy`).

`auth.joinPolicy` renders `PUSH_AUTH_JOIN_POLICY`: `open` (default) or `invite`, which asks a
new person for an invitation and is refused with the password provider
([guide](invitations-and-admins.md#the-join-policy)).

`auth.browserSessions` lets a web app keep its refresh token in a cookie that scripts cannot read
([guide](browser-sessions.md)). It is off by default. `idleHours` (720) and `longestHours` (8760)
say how long such a session lasts, and they replace the `maxSessionHours` of the provider. So an
account that is closed at the provider is noticed only at the next real sign-in, after
`longestHours` at the latest. `test-chart-join.ps1` checks the rendering and refusals.

`auth.computers` lets a person connect a computer once, by signing in in the browser
([guide](computers.md)). It is off by default. `webUrl` names the web app that has the page `/connect`.
`test-chart-computers.ps1` checks the rendering and refusals.

`auth.admin.enabled` serves auth-svc's admin API on port 8082 (sign a user out of every
device; [guide](entra-sign-in.md#admin-api)). It is never routed by the chart's Ingresses;
`networkPolicy.adminPeers` lists who may reach it (none by default: use
`kubectl port-forward`).

### OpenID sign-in providers

`auth.signIn.oidc.providers` names at most five further providers whose ID tokens auth-svc
accepts ([guide](openid-sign-in.md)). Each has `id`, `issuer`, `jwksUrl`, `clientIds` and
`maxSessionHours`. They render `PUSH_OIDC_PROVIDERS`. An empty list renders nothing.

With egress policies auth-svc needs HTTPS to each `jwksUrl`:
`networkPolicy.egress.oidcCidrs` (auth-svc only), `httpsCidrs` or `extra` rules. Set
`auth.joinPolicy: invite`, or anybody with an account at a provider can join.
`test-chart-oidc.ps1` checks the rendering and refusals.

### Agent key sign-in

`auth.signIn.providers` may include `agent-key`: owned agents sign in with a key pair of
their own ([guide](agent-key-sign-in.md#enable-it)). `auth.signIn.agentKey.audience`
renders `PUSH_AUTH_AGENT_KEY_AUDIENCE` when set (default: auth-svc's public URL without a
trailing `/`), and `auth.signIn.agentKey.maxSessionHours` (1 to 720, default 24) renders
`PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS`. It needs no Secret key, no Entra settings and no
egress. Like `entra`, a `providers` list without `password` writes no email.

## Email and the Resend webhook

`worker.email.sender` is `log` (default), `resend`, or `none` (no email at all; only for
installations without `password` sign-in, which render it anyway).

`worker.email.webhook.enabled` (default `false`) is an explicit decision, never
inferred from a Secret. When `true` the worker references `resend-webhook-secret`,
serves `/v1/webhooks/resend`, the chart Ingress routes that single Exact path, and the
worker's NetworkPolicy admits the configured controller peers (also when you supply
your own routes). `/dev/mailbox` is never routed and is DEV ONLY.

## Public routing

```yaml
ingress:
  enabled: true
  className: ""               # empty omits ingressClassName (the default class)
  host: messenger.example.com # public identity: email links and token audience
  scheme: https
  tls:
    secretName: messenger-tls # existing kubernetes.io/tls Secret; required for https
  annotations: {}             # on every public Ingress
  gatewayAnnotations: {}      # /v1/socket
  authAnnotations: {}         # /v1/auth, /v1/devices, /v1/users, /v1/agents, /v1/templates, /v1/calls, /v1/admin/invitations, /v1/admin/agents
  authLinkAnnotations: {}     # /v1/auth/verify, /v1/auth/password/reset (token-bearing)
  webhookAnnotations: {}      # /v1/webhooks/resend
  attachmentAnnotations: {}   # /v1/attachments (Prefix), with attachments.enabled
```

All annotation values are strings. A route-specific key overrides the common key;
link annotations never leak onto the ordinary auth routes. With `https` every rendered
public Ingress carries the TLS Secret; the chart never creates a certificate.
Arbitrary controller snippets are not required.

`ingress.enabled: false` removes all chart Ingress resources while `host`/`scheme` keep
naming email links and the token audience, so consumers can supply their own routes,
including Gateway API routes, for the same `/v1/...` paths. Maintenance gates for such
routes are the consumer's: disabling chart Ingress is not a global traffic gate.

The retired ingress-nginx remains only as the local minikube compatibility path
(`values-minikube.yaml`); it is not a production recommendation. A maintained
controller (Traefik) is verified in
[deployment-ingress-verification.md](deployment-ingress-verification.md).

Consumer prerequisites the chart cannot provide: controller access/error/trace logs
that never record the link routes' `?token=` query; WebSocket upgrade with idle
timeouts above 75 s (clients ping every 30 s, the gateway closes after 2.5
heartbeats); and proxy trust that sanitizes client-supplied forwarding headers.

### Client IPs for rate limits

`auth.clientIpHeader` and `gateway.clientIpHeader` (default empty) name the header
the trusted controller writes; the services use its last line, then last
comma-separated entry. Empty uses the peer address, which avoids trusting client
headers but counts the proxy's address for every client behind a controller, so it is
not a production per-client setup. Only select a header after configuring the
controller's trusted hops so it overwrites or appends to it, and with direct backend
access blocked (the chart's NetworkPolicies admit only the configured controller
peers). For example `x-forwarded-for` with Traefik and no trusted upstream IPs. The
external load balancer's source-IP preservation is a deployment-specific acceptance
check.

### Limits of the gateway

A person or an agent has each of these limits over all their connections and devices. A bridge with many agents has
the limits once for each agent. Out-of-range values fail the render and stop the gateway at its start.

| Value | Default | Refused with | Renders |
|---|---|---|---|
| `gateway.limits.readsPerMinute` | `3000` | "gateway.limits.readsPerMinute must be an integer from 60 to 100000" | gateway `PUSH_LIMIT_READS_PER_MINUTE` |
| `gateway.limits.changesPerMinute` | `300` | "gateway.limits.changesPerMinute must be an integer from 10 to 10000" | gateway `PUSH_LIMIT_CHANGES_PER_MINUTE` |
| `gateway.limits.unidentifiedConnections` | `1000` | "gateway.limits.unidentifiedConnections must be an integer from 10 to 100000" | gateway `PUSH_LIMIT_UNIDENTIFIED` (per replica) |
| `gateway.limits.unidentifiedConnectionsPerAddress` | `200` | "gateway.limits.unidentifiedConnectionsPerAddress must be an integer from 1 to 99999"; "…must be below gateway.limits.unidentifiedConnections" | gateway `PUSH_LIMIT_UNIDENTIFIED_PER_ADDRESS` (per replica) |

**Reads** are the lists of chats and contacts, pages of history, links to attachments, an agent's own settings and
actions, and the question how far an upload is. An app reads two lists when it connects, and a page for each chat that
it shows. Ten apps with 200 chats each that connect in the same minute read about 2000 times.

**Changes** are blocks, accepted or declined requests, hidden chats, opened chats, groups, revoked invites and the
settings for presence and audit. Completed and deleted upload sessions count too. Messages, reactions, presence reads,
invites and new contact requests keep their own limits.

Over a limit the answer is `RATE_LIMITED` with `retry_after_s`. It is retryable, and the connection stays open. The
SDK asks for its own lists again after that time.

**Connections that have not signed in** have a place until their sign-in is decided: through the wait for `Identify`,
five seconds at most, and through the checks after it. That takes less than a second as a rule. So 200 places let
hundreds of people behind one address sign in each second.

When the places of an address are full, its new connection takes the place of its oldest one that has not sent
`Identify`. When those of the gateway are full, it takes the place of the oldest one that has been silent for over
2 seconds, whatever its address. If there is none, the address that holds the most gives one. The older connection is
closed, and its client tries again by itself. Only when every connection is signing in does the new one get `429` or
`503`, with `Retry-After: 1`.

The address is the one of [Client IPs for rate limits](#client-ips-for-rate-limits), and an IPv6 /56 counts as one.
Without `gateway.clientIpHeader` the gateway does not know the clients apart. Then an address has no limit of its own,
and only `unidentifiedConnections` counts.

**Without Redis** reads and changes go on, as messages do, and only the limit of frames per connection holds. After a
failure a gateway does not ask Redis about them for five seconds, so a Redis that hangs does not hold up an app. The
limits on connections are counted in the memory of each gateway, so they hold without Redis. The limits on uploads
are in PostgreSQL and in the memory of message-svc.

### Connection limits of the ingress

The gateway sees a connection only after the controller took it. So give the controller a limit for each client
address too. Choose it above what one office opens: each app holds one connection for as long as it runs. A start is
2000 connections for one address, and 50 new ones in a second. For ingress-nginx:

```yaml
ingress:
  gatewayAnnotations:
    nginx.ingress.kubernetes.io/limit-connections: "2000"
    nginx.ingress.kubernetes.io/limit-rps: "50"
```

With Traefik use the middlewares `inFlightReq` and `rateLimit`. The controller must know the address of the client,
so configure its trusted hops first. Let it also end a request whose headers do not arrive within some seconds.

An upload on a slow connection may take up to 55 minutes. Allow that on the route `/v1/attachments`: a limit on the
whole request ends it sooner, such as `respondingTimeouts.readTimeout` of Traefik. A limit on the pause between two
reads, as in nginx, does not.

### Presence grace

`gateway.presenceGraceMs` (default `10000`) renders the gateway's `PUSH_PRESENCE_GRACE_MS`:
how long a closed connection still counts as online, so a reconnect within it (a network
blip, a gateway rollout) is never shown offline; 0 to 120000 milliseconds, anything else
stops the gateway at start-up. Presence state lives in the Redis the gateways and
message-svc already share; see [activity-presence.md](activity-presence.md).

### Voice calls

1:1 audio call signalling ([calls.md](calls.md)) is off by default. Enable it only once
every gateway and message-svc replica runs a version with calls; the one switch sets both
services. Out-of-range values fail the render with the message shown and stop the service
at start-up.

| Value | Default | Validation | Renders |
|---|---|---|---|
| `calls.enabled` | `false` | "calls.enabled must be true or false" | `PUSH_CALLS_ENABLED` (`1`/`0`) on the gateway and message-svc |
| `calls.ringSeconds` | `45` | "calls.ringSeconds must be an integer from 10 to 120" | message-svc `PUSH_CALLS_RING_SECONDS` |
| `calls.disconnectGraceSeconds` | `30` | "calls.disconnectGraceSeconds must be an integer from 5 to 120" | message-svc `PUSH_CALLS_DISCONNECT_GRACE_SECONDS` |
| `calls.attemptsPerHour` | `30` | "calls.attemptsPerHour must be an integer from 1 to 1000" | gateway `PUSH_CALLS_ATTEMPTS_PER_HOUR` |
| `calls.historyDays` | `90` | "calls.historyDays must be an integer from 1 to 3650" | message-svc `PUSH_CALLS_HISTORY_DAYS`: call history retention, applied hourly whether calls are enabled or not |

Contact requests ([guide](contact-requests.md)): a person or an agent whose requests are refused or
declined too often can send no new one for a while.

| Value | Default | Validation | Renders |
|---|---|---|---|
| `contacts.refusedMax` | `5` | "contacts.refusedMax must be an integer from 0 to 1000"; `0` switches the pause off | message-svc `PUSH_CONTACT_REFUSED_MAX` |
| `contacts.refusedPeriodHours` | `24` | "contacts.refusedPeriodHours must be an integer from 1 to 720" | message-svc `PUSH_CONTACT_REFUSED_PERIOD_HOURS` |
| `contacts.pauseHours` | `48` | "contacts.pauseHours must be an integer from 1 to 8760" | message-svc `PUSH_CONTACT_PAUSE_HOURS` |
| `agents.chatMessagesPer5Minutes` | `30` | "agents.chatMessagesPer5Minutes must be an integer from 0 to 1000" | message-svc `PUSH_AGENT_CHAT_MESSAGES_PER_5_MIN` |
| `agents.chatMessagesPerHour` | `120` | "agents.chatMessagesPerHour must be an integer from 0 to 1000" | message-svc `PUSH_AGENT_CHAT_MESSAGES_PER_HOUR` |
| `agents.sessionChatMessagesPer5Minutes` | `150` | "agents.sessionChatMessagesPer5Minutes must be an integer from 0 to 1000" | message-svc `PUSH_SESSION_CHAT_MESSAGES_PER_5_MIN` |
| `agents.sessionChatMessagesPerHour` | `1000` | "agents.sessionChatMessagesPerHour must be an integer from 0 to 1000" | message-svc `PUSH_SESSION_CHAT_MESSAGES_PER_HOUR` |

The last four limit the messages in one chat between agents
([what counts](agent-bridge.md#231-the-servers-limit-between-agents)). `0` switches that limit off. Those with
`session` in the name are for a chat whose members are all [sessions](computers.md#limits) of one owner.
A chat with a person has no limit. message-svc counts the stored messages in PostgreSQL, so the
limit holds over all replicas and after a restart. During an upgrade, old replicas do not refuse
messages yet.

Changes of reactions have the same two limits, with a count of their own (docs/reactions.md).

Each refused message or reaction adds one to the counter `push_agent_chat_limited_total` on
message-svc's `/metrics`. It also writes one log line with `event=agent.chat.limited`, the
conversation id and the seconds to wait. The line never holds the message or the emoji.

Call state lives in the Redis the gateways and message-svc already share. message-svc
serves the call metrics in the Prometheus text format at `GET /metrics` on its health port
(8081, the `health` container port; only the call history families while calls are disabled); the chart adds no
scrape configuration or annotations, so point the consumer's own scraper at it. The
chart's NetworkPolicies admit no scraper to that port; NetworkPolicies are additive, so
add one of your own that admits it on 8081. Metric names: [calls.md](calls.md#11-metrics).

With calls enabled, `calls.turn` decides what `GET /v1/calls/ice-servers` hands out:
`internal` (the default) deploys coturn and needs at least `calls.turn.internal.publicHost`,
a public IP (`externalIp`, `service.loadBalancerIP` or an IP `publicHost`) and
`calls.turn.internal.deniedPeerCidrs` (the cluster's pod and service CIDRs); `external`
uses a provider; `stun-only` needs `calls.turn.stunUrls`. Every value, its validation
message and the AKS notes: [calls.md, TURN](calls.md#13-turn). auth-svc serves its TURN
credential counters at `GET /metrics` on its health port (8081) too.

### Web push

A call can ring, and a new message can show, in a browser whose web app is closed
([web-push.md](web-push.md)). It is off by default and renders nothing then. It needs calls and a key
that you add to the Secret first.

| Value | Default | Refused with | Renders |
|---|---|---|---|
| `webPush.enabled` | `false` | "webPush.enabled must be true or false"; "webPush.enabled needs calls.enabled…"; "webPush.enabled: the Secret … has no web-push-private-key…" (the chart's own Secret, looked up in the cluster) | message-svc `PUSH_WEB_PUSH_ENABLED`, `PUSH_WEB_PUSH_PRIVATE_KEY` or `PUSH_WEB_PUSH_PRIVATE_KEY_FILE` |
| `webPush.subject` | none | "webPush.enabled needs webPush.subject…"; "webPush.subject must be an https: or a mailto: address…" | message-svc `PUSH_WEB_PUSH_SUBJECT` |
| `webPush.services` | `[google, apple, microsoft]` | "webPush.services must be a list of google, apple, microsoft or mozilla, each at most once" | message-svc `PUSH_WEB_PUSH_SERVICES` |
| `webPush.proxy.url` | none | "webPush.proxy.url must be http://, a host and a port…"; "webPush.proxy.url and networkPolicy.egress.webPushCidrs exclude each other…" | message-svc `PUSH_WEB_PUSH_PROXY` ([web-push.md](web-push.md#through-a-proxy)) |
| `webPush.proxy.peer` | none | "webPush.proxy.peer needs namespaceSelector and podSelector…", also when it is missing with `networkPolicy.egress.enabled`; "webPush.proxy.peer needs webPush.proxy.url…" | the egress rule of message-svc to these pods, on the port of the URL |
| `networkPolicy.egress.webPushCidrs` | `[]` | "networkPolicy.egress.webPushCidrs must hold CIDRs…"; "…must hold public ranges only…"; none, and no `webPush.proxy`, `httpsCidrs` or `extra` rules: "webPush.enabled with networkPolicy.egress.enabled…" | port 443 to these ranges, for message-svc only |

The push services see `webPush.subject`. Use the `https:` address of your site.

### Image attachments

Image attachments ([attachments.md](attachments.md)) are **on by default**. Clients
upload images to the gateway's `POST /v1/attachments`, and message-svc checks and stores them.
Recipients download them from `GET /v1/attachments/{id}`, with their access token or through a
short-lived signed link.
Out-of-range values fail the render with the message shown (they are checked also with
attachments off) and stop the service at start-up.

| Value | Default | Validation | Renders |
|---|---|---|---|
| `attachments.enabled` | `true` | "attachments.enabled must be true or false" | `PUSH_ATTACHMENTS_ENABLED` (`true`/`false`) on message-svc and the gateway; with `true` also the variables below, `attachment-link-key`, the `/v1/attachments` Ingress and the smoke test's images scenario (`PUSH_SMOKE_ATTACHMENTS`) |
| `attachments.maxBytes` | `10485760` (10 MiB) | "attachments.maxBytes must be an integer from 1 to 104857600" | `PUSH_ATTACHMENT_MAX_BYTES` on message-svc and the gateway (one value, so both enforce the same limit) |
| `attachments.maxPixels` | `40000000` | "attachments.maxPixels must be an integer from 1 to 1000000000" | message-svc `PUSH_ATTACHMENT_MAX_PIXELS` |
| `attachments.uploadsPerHour` | `60` | "attachments.uploadsPerHour must be an integer from 1 to 4294967295" | message-svc `PUSH_ATTACHMENT_UPLOADS_PER_HOUR` (per user, rolling hour; refused uploads and opened upload sessions count) |
| `attachments.bytesPerDay` | `209715200` (200 MiB) | "attachments.bytesPerDay must be an integer from 1 to 1099511627776" | message-svc `PUSH_ATTACHMENT_BYTES_PER_DAY` (image bytes per user, rolling 24 hours; refused uploads count) |
| `attachments.linkTtlSeconds` | `300` | "attachments.linkTtlSeconds must be an integer from 30 to 3600" | message-svc `PUSH_ATTACHMENT_LINK_TTL_S` |
| `attachments.download.methods` | `[token, header, query]` | "attachments.download.methods must list one or more of token, header and query" | `PUSH_ATTACHMENT_DOWNLOAD_METHODS` on message-svc and the gateway: the forms of download that are taken ([attachments.md](attachments.md#32-get-v1attachmentsid)). Leave out `query` when something in front of the gateway logs whole URLs |
| `attachments.maxConcurrentDecodes` | `1` | "attachments.maxConcurrentDecodes must be an integer from 1 to 64" | message-svc `PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES` (per replica) |
| `attachments.maxConcurrentUploads` | `8` | "attachments.maxConcurrentUploads must be an integer from 2 to 256" | message-svc `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS` (per replica) |
| `attachments.uploadsPerUser` | `2` | "attachments.uploadsPerUser must be an integer from 1 to 16"; "…must be below attachments.maxConcurrentUploads and attachments.files.maxConcurrentUploads" | message-svc `PUSH_ATTACHMENT_UPLOADS_PER_USER` (at once, per replica) |
| `attachments.uploadStallSeconds` | `30` | "attachments.uploadStallSeconds must be an integer from 5 to 120" | message-svc `PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS` |
| `attachments.uploadMinBytesPerSecond` | `8192` | "attachments.uploadMinBytesPerSecond must be an integer from 1024 to 1048576" | `PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND` on message-svc and the gateway |
| `attachments.files.maxConcurrentUploads` | `8` | "attachments.files.maxConcurrentUploads must be an integer from 2 to 64" | message-svc `PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS` (per replica) |
| `attachments.files.uploadSessions.chunkRetries` | `4` | "attachments.files.uploadSessions.chunkRetries must be an integer from 1 to 20" | message-svc `PUSH_ATTACHMENT_UPLOAD_CHUNK_RETRIES` |
| `attachments.maxConcurrentRequests` | `64` | "attachments.maxConcurrentRequests must be an integer from 1 to 4096" | gateway `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` (per replica) |

**The link key.** message-svc signs download links with `attachment-link-key` and checks
them on download; only message-svc gets it (the gateway passes links on and never sees
the key). A chart-managed Secret gets one generated (32 random bytes) and keeps it on
upgrades; an installation from before attachments gets one on its next upgrade. With
`secrets.existingSecret` or `secrets.volume` the consumer must provide it (standard base64
of at least 32 random bytes, e.g. `openssl rand -base64 32`): the chart never reads a
consumer-managed Secret, so a missing key shows only as message-svc's
`CreateContainerConfigError` (Secret) or as its start-up error naming
`PUSH_ATTACHMENT_LINK_KEY_FILE` (volume). With `secrets.overlap` add
`attachment-link-key-secondary`; with `secrets.reload` both are read again while running.
Changing the key without overlap only breaks the links issued within the last
`linkTtlSeconds`: clients then ask for new ones.

**Who may upload how slowly.** One user has fewer uploads at once than there are places, for images and for files. A
person and all their agents together have at most half of the places of each kind, and at least `uploadsPerUser`. So
others always find one. A body must bring 240 KiB in every 30 seconds with the defaults, about 65 kbit/s. Else it ends
with `408` and its place is free. The first byte must come within a third of that time, and it always has at least 5
seconds. A slow phone so sends the largest default file, 25 MiB, in less than an hour. Only the time that message-svc
waits for the sender counts.

**Memory.** Decoding and re-orienting an image holds up to 12 bytes per allowed pixel
(480 MB at the default 40 MP), once per concurrent decode, and each upload being received
holds up to `maxBytes`. message-svc's memory is therefore about
`maxConcurrentDecodes × 12 × maxPixels + maxConcurrentUploads × maxBytes` plus about
100 MiB, and with files `files.maxConcurrentUploads` times the smaller of `files.maxBytes` and 100 MiB.
With the defaults that is 1 × 480 MB + 8 × 10 MiB + 8 × 25 MiB + 100 MiB, about 880 MB. With files of 100 MiB or
more it is about 1510 MB. The chart's default limit of `1536Mi` holds both. A file whose length is declared streams
through small buffers, so the real use is lower. Keep `messageSvc.resources.limits.memory` above that sum when
changing these values (two concurrent decodes at the defaults need about 1.2 GB). The
default memory request is `256Mi`, above message-svc's idle footprint, so the scheduler
does not pack it onto a node that cannot spare memory for an upload.

**Request bodies at the ingress.** Controllers often limit request bodies (ingress-nginx
to 1m by default), which refuses larger uploads with `413` before they reach the gateway.
The chart renders `/v1/attachments` as an Ingress of its own, `<release>-attachments`, so
`ingress.attachmentAnnotations` can raise the limit for that route alone. Set it to the larger
of `maxBytes` and `files.maxBytes` plus headroom for headers (27m for the default 25 MiB files).
A resumable upload sends one chunk per request, so its limit is `files.uploadSessions.chunkBytes`
plus headroom. Turn request buffering off too, so the controller streams a file to the gateway
and does not spool it to disk first. For ingress-nginx (as `values-minikube.yaml` does):

```yaml
ingress:
  attachmentAnnotations:
    nginx.ingress.kubernetes.io/proxy-body-size: "27m"
    nginx.ingress.kubernetes.io/proxy-request-buffering: "off"
```

Consumer-supplied routes (`ingress.enabled: false`) need the same path, Prefix
`/v1/attachments` to the gateway Service's `http` port, with the same allowance. The
gateway itself refuses bodies over the largest size with `413`.

**Files.** `attachments.files.enabled` is on by default. The chart refuses a memory limit below
the sum above plus `files.maxConcurrentUploads` times the smaller of `files.maxBytes` and
100 MiB. It refuses `files.maxBytes` over 25 MiB with PostgreSQL storage, and `scan.mode: hook`
without a hook URL. See [attachments.md §8.3](attachments.md#83-file-settings-message-svc-only).

With `ingress.enabled: false`, route the prefixes `/v1/admin/invitations` and
`/v1/admin/agents` to the auth service, never `/v1/admin`. The operator paths under it
must stay unrouted ([guide](invitations-and-admins.md#ingress-paths)).

**Database growth (default storage).** Images live in PostgreSQL, in the `push_messaging` database:
`messaging.attachment_data` holds the stored bytes (`bytea`, one row per image),
`messaging.attachments` the metadata and thumbnails (at most 8 KiB each),
`messaging.attachment_uploads` the quota log. Growth is bounded by `maxBytes` per image,
the per-user quotas (`uploadsPerHour`, `bytesPerDay`) and garbage collection: uploads
never sent are deleted after 24 hours, and images go with their message or their sender's
account. Sent images otherwise stay as long as their messages, so the database grows
with use: size the volume and the backups for it, and watch it:

```sql
-- in push_messaging
SELECT pg_size_pretty(pg_total_relation_size('messaging.attachment_data')) AS image_bytes,
       pg_size_pretty(pg_total_relation_size('messaging.attachments')) AS metadata_and_thumbnails,
       (SELECT count(*) FROM messaging.attachments) AS attachments;
```

With the bundled PostgreSQL:
`kubectl exec <release>-postgres-0 -- psql -U push -d push_messaging -c "<query>"`.
Deleted rows free space for reuse; the files shrink only after `VACUUM FULL` (which locks
the table). Opt-in `attachments.store` and `attachments.encryption` settings now support
private Azure Blob, S3/S3-compatible, GCS or local byte storage and envelope encryption,
without changing default manifests. Metadata/thumbnails remain in PostgreSQL.
See [storage configuration](attachments.md#81-byte-storage-and-key-providers-message-svc-only)
for file-secret/identity/egress hooks and
[migration and rotation](attachments.md#10-migration-rotation-and-recovery) before
switching an existing deployment. Streaming storage does not remove bounded image input,
decode and processed-output memory; allow active streams' segment/provider buffers too.

**Upgrade order.** message-svc must serve attachments before any gateway offers them: the
gateway offers attachments only when message-svc lists them, and refuses a `Send` with
attachments on any connection that is not attachments-active. Enabling both in the same
`helm upgrade` is therefore safe, with one narrow window while message-svc rolls with
several replicas: a `Send` reaching an old replica keeps its text but loses its images.
To avoid it, upgrade with `attachments.enabled: false` first, then enable it
([deployment-upgrade.md](deployment-upgrade.md#image-attachments)).

### Audit trail

The audit trail is a preview and is off by default. [Audit trail](audit-trail.md) explains it. This section lists what the chart takes.

The `audit.*` values hold the settings that the services read. They are the same tree as the settings table in that document.

| Value | Meaning |
|---|---|
| `audit.enabled`, `audit.scope`, `audit.content`, `audit.include`, `audit.attachments` | What is recorded. |
| `audit.retention`, `audit.erasure`, `audit.optOut` | How long it is kept, and what a delete does. |
| `audit.sink.primary`, `audit.sink.export` | The archive and the forwarding sinks. |
| `audit.hot`, `audit.quota`, `audit.tiering`, `audit.exports`, `audit.buffer`, `audit.onSinkFailure`, `audit.backfill` | The hot store, the size limit, the tiers, the export targets, the outbox bound and the one-time backfill. |

The `auditService.*` values deploy push-audit.

| Value | Meaning |
|---|---|
| `auditService.enabled`, `auditService.preview` | Both must be `true`. The chart refuses it otherwise. |
| `auditService.archiveUrl`, `auditService.stagingUrl` | The two stores. They must differ. |
| `auditService.unlockedArchive`, `auditService.volume` | A folder archive for development. |
| `auditService.key.*` | The trail key: a local Secret or a cloud key. |
| `auditService.hotTables.endpoint` | The table service endpoint, for sovereign clouds. |
| `auditService.admin.*`, `auditService.metrics.*` | The admin and metrics listeners. |
| `auditService.attachments.drainLeftoverCopies` | Drains queued attachment copies after a switch back to `hash`. |
| `auditService.exports.volume` | The folder of local export packages. |
| `auditService.forward.caConfigMap` | A ConfigMap whose key `ca.crt` holds extra authorities for forwarding sinks. |
| `auditService.forward.egress` | The ranges and ports that sinks may reach, as `[{ cidr, port }]`. |

The forwarding sinks use these variables. The chart sets them. Set them yourself only outside the chart.

| Variable | Meaning |
|---|---|
| `PUSH_AUDIT_FORWARD_SECRET_<i>` | The secret of sink *i*, from the key `secretKey` of the consumer Secret. |
| `PUSH_AUDIT_FORWARD_CA_FILE` | A PEM bundle of extra authorities. |

With the bundled PostgreSQL the chart makes push-audit's roles on a new volume, and an init container of message-svc grants the drain role. An existing volume needs a one-time SQL step, in a set order: see [Bundled PostgreSQL](audit-trail.md#bundled-postgresql). Set `audit.hot.postgres.database` to `push_audit` there. The Secret keys are in the table above.

## In-cluster transport

Public traffic is TLS at the controller. Traffic between the services inside the
cluster is not encrypted by the chart: gRPC to message-svc, HTTP from the gateway to
auth-svc's key set, PostgreSQL and Redis. The internal tokens and the NetworkPolicies
decide who may call what, but someone who can read pod traffic on the node network
could read messages and credentials. Production deployments should encrypt it with a
service mesh that adds mutual TLS (Istio, Linkerd) or a CNI that encrypts pod traffic
(Cilium or Calico with WireGuard). That choice belongs to the consumer.

When a mesh or a TLS-terminating Service fronts auth-svc, set `gateway.authUrl` to its
`https://` URL; the gateway trusts the image's system roots, or the PEM bundle that
`SSL_CERT_FILE` names (mount a private CA there). The URL must still reach this
release's auth-svc: its key set decides which access tokens the gateway accepts.

## Images

```yaml
images:
  gateway:
    repository: registry.example.com/messenger/gateway
    tag: consumer-release   # used when digest is empty
    digest: ""              # sha256:<64 lowercase hex>; takes precedence over tag
```

Each of `auth`, `messageSvc`, `gateway`, `worker`, `smoke` and `audit` accepts a digest,
rendered as `repository@digest`. Use the digest your own publication returned for
**each** image; they differ. For example (synthetic, non-deployable):
`digest: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa`.
`postgres.image` and `redis.image` are complete references and accept
`repository@sha256:...` directly, as does `calls.turn.internal.image` (coturn; its
default, this repository's build `ghcr.io/yury-opolev/push-coturn`, is for quick starts:
in production build `deploy/docker/coturn.Dockerfile` into your registry like the other
images, set its digest and `calls.turn.internal.copyBinary: false`; see
[calls.md](calls.md#137-building-and-upgrading-coturn)); by default they are `postgres:17-alpine` and
`redis:7-alpine` pinned to the digest of their multi-arch index, as are the
Dockerfile's base images. CI fails on a fixable HIGH or CRITICAL vulnerability in any of
them and rescans them weekly ([calls.md §13.4](calls.md#134-coturn-in-the-chart),
"Security updates of the chart's images"); mirror each by the same digest. Upgrading from a chart that named them by tag alone restarts
the bundled PostgreSQL and Redis once (their pod spec changes). Valid syntax does not prove a digest exists or is
signed; registry authorization is supplied through your own workload mechanisms.
Build images with `docker build -f deploy/docker/Dockerfile --target <name> .` for
`auth`, `message-svc`, `gateway`, `worker` and `smoke`.
Build coturn with `docker build -f deploy/docker/coturn.Dockerfile -t <registry>/push-coturn:<tag> deploy/docker`
(or `az acr build --registry <acr> --image push-coturn:<tag> --file deploy/docker/coturn.Dockerfile deploy/docker`).

### Published server images

This repository publishes the five server images to GitHub Container Registry
(`.github/workflows/server-images.yml`):

- `ghcr.io/yury-opolev/push-auth`
- `ghcr.io/yury-opolev/push-message-svc`
- `ghcr.io/yury-opolev/push-gateway`
- `ghcr.io/yury-opolev/push-worker`
- `ghcr.io/yury-opolev/push-audit`, the audit sink writer, a preview

They are for `linux/amd64` only. Each image has a tag with the full 40-character
id of the commit of the run. A `v<version>` git tag adds the tag `<version>`. Each image carries
provenance, an SBOM and the labels `org.opencontainers.image.source` and
`org.opencontainers.image.revision`. The build first pushes each image under the tag
`candidate-<commit id>` only. Trivy scans that exact digest. A fixable HIGH or CRITICAL
finding fails the run, and the image gets no release tag. Findings accepted in
`deploy/helm/trivyignore/cc-debian13.yaml` do not block. Then the scanned manifest gets
the release tags, without a rebuild, and the run checks that each tag names that digest. Only `main` and `v*` tags publish. Pin the digest, not the tag, in
`images.<name>.digest`. For a production registry or another platform, build the
images yourself as described above.

## A complete consumer values example

References only; no credentials:

```yaml
secrets:
  existingSecret: consumer-credentials
ingress:
  enabled: true
  className: traefik
  host: messenger.example.com
  scheme: https
  tls:
    secretName: messenger-tls
  annotations:
    traefik.ingress.kubernetes.io/router.entrypoints: websecure
auth:
  clientIpHeader: x-forwarded-for
gateway:
  clientIpHeader: x-forwarded-for
worker:
  email:
    sender: resend
    from: "Messenger <no-reply@example.com>"
    webhook:
      enabled: true
networkPolicy:
  ingressControllerPeers:
    - namespaceSelector:
        kubernetes.io/metadata.name: edge
      podSelector:
        app.kubernetes.io/name: traefik
images:
  auth:
    repository: registry.example.com/messenger/auth
    tag: consumer-release
  messageSvc:
    repository: registry.example.com/messenger/message-svc
    tag: consumer-release
  gateway:
    repository: registry.example.com/messenger/gateway
    tag: consumer-release
  worker:
    repository: registry.example.com/messenger/worker
    tag: consumer-release
```

Check the controller's actual namespace and pod labels before using these
selectors; an empty `ingressControllerPeers` denies all public traffic.

## Offline rendering

With references only, lint and render without cluster access and without
credentials on the command line:

```powershell
$ConsumerValues = Read-Host 'Absolute consumer values file (references only, no inline credentials)'
if (-not [IO.Path]::IsPathFullyQualified($ConsumerValues) -or
    -not (Test-Path $ConsumerValues -PathType Leaf)) {
    throw 'Supply an existing absolute consumer values file'
}
helm lint .\deploy\helm\push-messenger --strict -f $ConsumerValues
if ($LASTEXITCODE -ne 0) { throw 'Consumer chart lint failed' }
helm template messenger .\deploy\helm\push-messenger --namespace messenger -f $ConsumerValues |
    Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Consumer offline render failed' }
```

This external mode emits no Secret. Package with `helm package` in your own automation.

## Moving an existing installation to a consumer-managed Secret

This is an ordered operator procedure, not a provisioning tool:

1. If the installation predates the dedicated messaging role, complete and rehearse
   the [data-preserving upgrade](deployment-upgrade.md) first. Record the current
   chart, images, values and credential source privately, with a verified backup.
2. Under consumer maintenance, securely copy the **unchanged** required values from
   the chart-managed `<release>-secrets` into a distinctly named consumer-owned Secret
   in the same namespace, and verify password/URL agreement privately. Do not generate
   new passwords or keys as a side effect. Never use `--set`, print values or log
   `helm get all`.
3. Set `secrets.existingSecret`, remove all nine inline credential settings, set
   `worker.email.webhook.enabled` explicitly (**an installation that served webhooks
   must set `true`: a retained key no longer implies the route**), choose the
   controller/TLS settings, and deploy the coordinated chart and images. The old kept
   chart Secret is retained, neither adopted by the new configuration nor deleted.
4. Verify readiness, existing data and normal application traffic before ending
   maintenance.
5. To roll back with unchanged credentials, restore the previous chart, values and
   images under maintenance; the retained chart-managed Secret still matches. If
   backing credentials changed, coordinate their restoration too: Helm rollback alone
   is insufficient. Keep both sources until rollback is explicitly retired.

Never change the external Secret's Helm labels or annotations, delete it on uninstall,
or commit a Secret manifest or credential fixture to a repository.
