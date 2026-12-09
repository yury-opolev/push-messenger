# Seamless secret rotation: reload without restarts, coturn without dropped calls

Status: accepted (2026-12-09). Builds on the opt-in overlap support (`secrets.overlap`,
PR #101). Both parts are opt-in; with them off, rendered manifests and behavior are
unchanged.

## Part 1: application secrets reloaded from files

### Settings

| Variable | Meaning | Default |
|---|---|---|
| `PUSH_SECRET_RELOAD` | `true` or `false`: reread the reloadable secrets' `_FILE`s while running | `false` |
| `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` | poll interval, 1 to 3600; refused without reload | `30` |

With reload on, every reloadable secret a service reads must come from `NAME_FILE`
(and `NAME_SECONDARY_FILE` with overlap); a direct environment value is refused at start-up,
since it can never change.

### `push_credentials::reload`

- `SecretReloader`: one per process. `SecretReloader::from_lookup(lookup)` parses the two
  settings (`None` interval when off). `watch(lookup, primary, secondary, build)` returns a
  `ReloadableSecret<T>`: when reload is off it reads the variables once exactly like
  `application_secret` and returns a fixed handle; when on it requires the `_FILE`s and
  registers the pair for polling. `poll()` runs one pass over every registered pair (tests
  call it directly); `spawn(shutdown)` polls every interval until `shutdown`.
  `render_metrics()` renders the Prometheus text below (empty when nothing is registered,
  so `/metrics` output with reload off is unchanged).
- `ReloadableSecret<T>`: a cheap clone of `Arc<RwLock<Arc<T>>>`; `current() -> Arc<T>`.
  `ReloadableSecret::fixed(value)` for tests and non-file values. `Debug` never shows `T`.
- `build: Fn(&str, Option<&str>) -> Result<T, Rejected>` turns the raw primary and optional
  secondary into the value the service uses (an `AccessTokens`, a `LinkSigner`, a bearer
  metadata value, an accepted-token pair) with the same rules as start-up, including
  "secondary differs from primary". `Rejected::Primary` / `Rejected::Secondary` names the
  offending variable (no reason text, so nothing derived from the value is logged).
- Pair semantics: each poll reads both files whole (the `application_secret` rules: UTF-8,
  nonempty after removing terminal CR/LF) and compares the raw text with what is in memory.
  If neither changed: `unchanged` for both. If either changed: build both together; on
  success swap the new `T` in atomically, count `changed` for each variable whose text
  changed (`unchanged` for the other), set its last-change time and log
  `info!(secret = NAME, "secret reloaded")`. If a file is unreadable/invalid or `build`
  rejects: keep the previous value, `warn!(secret = NAME, "...keeping the previous value")`
  naming the offending variable only, count `invalid` for it (`unchanged` for the other),
  retry on the next poll. Polling (not inotify) follows Kubernetes' atomic `..data` symlink
  swap.
- Metrics (Prometheus text, on each service's health listener `GET /metrics`):
  `push_secret_reload_total{secret="NAME",result="changed|unchanged|invalid"}` and the gauge
  `push_secret_last_change_timestamp_seconds{secret="NAME"}` (start-up load time until the
  first change). auth-svc and message-svc append them to their existing `/metrics`; the
  gateway and worker serve `/metrics` on their health listener only with reload on.
- Nothing logs or exposes a value or a hash; tests capture `tracing` output and `/metrics`
  and assert the secret text never appears.

### Wiring

| Service | Reloadable pair(s) | Used as |
|---|---|---|
| auth-svc | `PUSH_AUTH_SIGNING_KEY`(+`_SECONDARY`) | `ReloadableSecret<AccessTokens>`: issue with current primary; verify and JWKS with current primary+secondary |
| auth-svc | `PUSH_AUTH_LINK_KEY`(+`_SECONDARY`) | `ReloadableSecret<LinkSigner>` |
| auth-svc | `PUSH_AUTH_ADMIN_TOKEN`(+`_SECONDARY`) | admin bearer check reads current pair |
| auth-svc | `PUSH_TURN_SHARED_SECRET` (internal/generic) | TURN REST credential minted with current value |
| auth-svc | `PUSH_DIRECTORY_TOKEN` | outbound bearer interceptor reads current value |
| message-svc | `PUSH_ACCOUNTS_TOKEN`, `PUSH_DIRECTORY_TOKEN`, `PUSH_MESSAGING_TOKEN` (+`_SECONDARY`) | `InternalToken` accepts current pair |
| gateway | `PUSH_MESSAGING_TOKEN` | outbound bearer interceptor |
| worker | `PUSH_ACCOUNTS_TOKEN` | outbound bearer interceptor |

`Config` keeps reading and validating values at start-up exactly as today (so a bad file
still stops start-up) and gains `reload: Option<Duration>`; the servers build the
`ReloadableSecret`s. Cross-secret rules (message-svc's three tokens distinct) stay start-up
checks; reload validates each pair. Other secrets (Resend keys, Cloudflare/Twilio tokens,
datastore credentials) are not reloaded.

### Chart

`secrets.reload: false` (default) and `secrets.reloadIntervalSeconds: 30`. With
`reload: true`: requires `secrets.volume` (refused with `existingSecret`, inline keys or no
volume); the `application-keys` volume is mounted whole at `secrets.mountPath` (read-only,
no `subPath`) in every container that reads application keys, so the kubelet's atomic
updates reach the files; auth-svc, message-svc, gateway and worker get
`PUSH_SECRET_RELOAD=true` and `PUSH_SECRET_RELOAD_INTERVAL_SECONDS`. No pod-template
annotation depends on secret contents (already true: only coturn's ConfigMap checksum).
Trade-off, documented: a whole-volume mount exposes every file of the volume to each
consumer, so the volume should hold only the application keys.

## Part 2: coturn with secrets in its database

`calls.turn.internal.secretSource: config` (default, today's `static-auth-secret` lines)
or `database`. Refused unless `calls.turn.mode` is `internal` with `internal.enabled: true`
(e.g. with an external provider).

Verified against the pinned image (coturn 4.18.0, `ghcr.io/yury-opolev/push-coturn:4.18.0-alpine-r2`):

- `turnadmin -s <secret> -r <realm> -b <db>` adds a realm secret (idempotent; creates the
  SQLite schema in a new file);
- `turnadmin -S -r <realm> -b <db>` lists them on stdout as `<secret>[<realm>]` lines;
- `turnadmin -X <secret> -r <realm> -b <db>` deletes one;
- `turnserver` with `use-auth-secret`, `realm` and `userdb=<db>` consults the table per
  authentication: secrets added or removed while it runs take effect at once; an
  allocation made with a removed secret keeps refreshing (coturn keeps the session key),
  new allocations with it fail.

Rendering with `database`:

- `turnserver.conf` gains `userdb=/var/lib/coturn/turndb` (the existing `var-lib`
  emptyDir); the `config` init container copies the configuration without appending any
  `static-auth-secret`.
- The ConfigMap also holds `turn-secret-sync.sh` (from `files/coturn/turn-secret-sync.sh`),
  part of the `checksum/config` annotation.
- Init container `turn-secrets-seed` runs the script once (`--once`): fails the pod if the
  files are invalid, so coturn never starts with an empty secret set.
- Sidecar container `turn-secrets-sync` (same image, same hardened security context) runs it
  in a loop every `secrets.reloadIntervalSeconds`: reads the primary (and with overlap the
  secondary) file, requires nonempty and distinct values, lists the realm's secrets, adds
  missing desired ones, then deletes the others (add before remove). turnadmin output is
  discarded; logs carry counts and exit codes only. On any error it keeps the database and
  retries. After its first successful pass it creates `/var/tmp/turn-secrets-synced`; its
  readiness probe tests that file, so the pod is Ready only after the sidecar synced once.
- Secret files are mounted as whole directories (the chart Secret volume at
  `/etc/coturn/secret`, or the `application-keys` volume at `secrets.mountPath`), never via
  `subPath`, so updates arrive without a restart.
- Strategy stays `Recreate` with one replica.

## Testing

- `push-credentials` unit tests: change detection, unchanged content, invalid content keeps
  the old value, unreadable file, `..data`-style directory swap, primary/secondary flip
  distinctness, metrics, no value in logs/metrics/Debug, settings parsing.
- Service tests: auth signs with the new key after a file change, JWKS lists both, verifies
  the previous key while secondary; message-svc accepts a rotated token; gateway and worker
  outbound calls send the new primary after a flip.
- Chart (`deploy/helm/test-chart.ps1`): reload env, whole-directory mounts, refusals;
  `database` renders `userdb`, no `static-auth-secret`, seed + sidecar; `config` unchanged;
  invalid combinations refused.
- Real cluster (`deploy/helm/test-chart-cluster.ps1`): an S1 allocation held over TCP
  (port-forward, `deploy/helm/turn-tcp.ps1`), Secret → {S2, S1}: S2 allocates, S1 refreshes;
  Secret → {S2, S3}: new S1 allocations fail, S2 works; coturn pod UID and restart count
  unchanged.
