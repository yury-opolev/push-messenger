# Building, packaging and verifying push-messenger

Commands for consumers who include push-messenger (for example as a Git submodule) and
run it with their own infrastructure. Nothing here needs GitHub Actions, GHCR, a
particular cloud or a maintainer service: run the commands in your own automation and
publish to your own registry. Chart configuration is in
[deployment-configuration.md](deployment-configuration.md).

## Build

From source (Rust 1.91.1 or later; the tests also need Docker):

```text
cargo build --release --locked -p push-auth -p push-message-svc -p push-gateway -p push-worker -p push-load
cargo test --workspace --locked
```

Images, one target per binary, from the repository root (BuildKit):

| Target | Purpose |
|---|---|
| `auth`, `message-svc`, `gateway`, `worker` | The services the chart deploys |
| `load` | `push-load`, the explicitly targeted harness below |
| `smoke` | End-to-end smoke test: operator Entra accounts, or DEV ONLY local mode with signing key and dev mailbox |

```text
docker build -f deploy/docker/Dockerfile --target gateway -t <your-registry>/push-messenger/gateway:<your-version> .
```

Tag and push with your own registry and versioning; record the pushed digest of
**each** image (for example from `docker buildx imagetools inspect <ref>` or your
registry) and pin it with `images.<name>.digest`. Build all service images from one
source revision and deploy them together with the chart from that revision.

## Package and render the chart

```text
helm lint deploy/helm/push-messenger --strict -f <your-values.yaml>
helm template <release> deploy/helm/push-messenger --namespace <ns> -f <your-values.yaml> > /dev/null
helm package deploy/helm/push-messenger --version <your-chart-version> --app-version <your-version>
```

With `secrets.existingSecret` the render needs no cluster and emits no Secret; a
chart-managed render contains credentials and must not reach shared logs.

## Verification tools

| Tool | Where | What it proves | Safe on production? |
|---|---|---|---|
| `pwsh deploy/helm/test-chart.ps1` | contributor machine | chart structure and guards | n/a (no cluster) |
| `deploy/minikube/test-network-policy.ps1 -Context <ctx> [-Egress]` | existing cluster with an enforcing CNI | internal API isolation, by live allowed/denied connections; with `-Egress` also the egress rules (`networkPolicy.egress.enabled`) | deploys short-lived probe pods; run deliberately |
| `push-smoke` (operator Entra mode, also available through `helm test`) | authorized deployment | two preexisting identities register/connect, become contacts, message and re-sign-in on the same device | yes, with dedicated test identities; creates devices, contacts and messages |
| `push-smoke` (DEV mode) | local cluster only | the whole flow with the DEV ONLY mailbox and signing key, or the DEV Entra issuer | **no** |
| `push-load` | any target you own or are authorized to test | connections, heartbeats, message/receipt latency, reconnects; voice call setup latency and concurrent calls | yes, with dedicated test accounts and the limits below |

## push-load

`push-load` uses only the public API. It has no default target, discovers nothing,
creates no accounts and never needs the signing key, a mailbox or disabled rate limits.
It never prints tokens, passwords or email addresses.

### Prerequisites

- Written authorization to test the target, and a maintenance or test window agreed
  with its operators.
- **Dedicated test accounts** created through your normal sign-up and email
  verification or preexisting Entra identities, at least `connections / devices-per-account` of them (each account has
  at most 10 active devices). Never use real users' accounts.
- A private directory outside every Git working tree for the accounts file, state file
  and reports (encrypted where available). The state holds refresh tokens.
- For large runs, a generator host sized for the connections: raise the open-file limit
  (`ulimit -n` at least twice the connections) and keep the generator's scheduling lag
  under the reported limit. Split very large tests across several generator hosts, each
  with its own accounts subset and state file; their reports are separate.

The accounts file is JSON Lines, with exactly one credential source per line:

```json
{"email":"load-test@example.com","password":"<password>"}
{"entra_token":"<Entra-access-token>"}
{"entra_token_file":"tokens/operator.jwt"}
```

The examples show alternative entries, not three entries for the same account.
Password accounts keep their existing behavior. Entra entries use `/v1/auth/entra`
and must name **preexisting** identities with handles, enrolled through your normal
application flow. Obtain access tokens for the audience configured in
`auth.signIn.entra.audience`, not Microsoft Graph tokens; see [Entra sign-in](entra-sign-in.md).
Do not supply `email`/`password` together with an Entra source. Empty strings, unknown
fields, ambiguous sources and repeated identities are refused without echoing their
contents.

Token file paths are relative to the **accounts file**, not the process directory.
Files contain only the token (surrounding whitespace/newlines are trimmed). They are
reread whenever sign-in or reauthentication is needed: replace an expired token with
a fresh token for the **same** identity, then rerun `prepare` with the same state file.
The unverified JWT `tid`/`oid` UUID claims supply a stable state key and detect
duplicate identities or identity-changing file replacements; the server alone validates
the token, issuer, audience and permission. Operator Entra tokens never enter state
or reports. State continues to hold device refresh tokens; normal `run` uses those,
not the operator tokens. Keep all input files and state private.

### Prepare (once per campaign; resumable)

```text
push-load prepare --target https://api.example.com --authorized-target api.example.com \
  --accounts /private/accounts.jsonl --state /private/state.json \
  --devices-per-account 10 --sample-pairs 20
```

It signs each account in once (auth-svc allows 60 logins per IP per 15 minutes, so
1,000 accounts take about 4 hours from one IP; the harness waits out every
`Retry-After`), registers its devices and makes the sample pairs contacts with a direct
conversation (at most 2,000 pairs, two accounts each). Invite redeems are limited to 60
per IP and 20 per user an hour, so a preparation of many pairs stops with
`RATE_LIMITED` after about 60 new pairs: rerun it after the stated retry time. Interrupt and
rerun it at any time; it continues where it stopped, and it signs devices in again when
a run found their tokens refused. Exit 0 means complete; failures name the accounts
file entry and reason (`invalid_credentials`, `email_not_verified`, `too_many_devices`).

### Run

```text
push-load run --target https://api.example.com --authorized-target api.example.com \
  --state /private/state.json --connections 10000 --ramp-per-second 100 \
  --duration-seconds 1200 --target-build "gateway@sha256:..., chart 1.2.3" \
  --report /private/report-1.json
```

It refreshes every selected device's token once, opens one connection per device at the
ramp rate, keeps each alive with application Pings at the announced heartbeat, and sends
a sample message every `--message-interval-seconds` (default 10) on each prepared pair
whose two devices are both selected, at most 50 pairs (more pairs serve `calls`, not a
larger message load). Ramp plus duration is limited to 25 minutes (tokens last 30
minutes; the harness does not re-authenticate). At the end, or on Ctrl-C (or SIGTERM on
Unix), it closes every socket and writes the report. An interruption during the token
refresh lets the refreshes in
flight finish, saves every rotated token and connects nothing. A device whose refresh
failed without an answer is marked for the next `prepare` to sign in again, because
auth-svc may have rotated its token; each refresh is retried only within 25 s, inside
auth-svc's 30 s grace for a repeated token. Killing the process outright can still lose
rotated tokens; the next run then reports those devices and `prepare` repairs them.
Exit 0 only when the run `passed`; 1 `failed`; 130 `interrupted`; 2 a usage or
precondition error. A run that did not pass is never a capacity result.

`--connect-to <ip>` dials another address (for example one load-balancer node) while
keeping the target's host for `Host`, TLS SNI and certificate checks.

### Reconnects during a gateway rollout

To measure reconnect behaviour, start a run with a duration that covers the rollout and,
once the ramp has finished, roll the gateway with your normal process (for example
`kubectl rollout restart deployment/<release>-gateway`). Connections closed with 4005
(shutting down) or dropped reconnect with backoff and jitter; the report counts
disconnects and reconnects and gives reconnect latency. Messages stored during the
rollout must still be delivered: `lost` must stay 0.

All connections of the harness come from one address. So only
`gateway.limits.unidentifiedConnectionsPerAddress` of them sign in at once, and the others try again. Raise that
value on the load deployment when you measure the latency of a large run.

### Reading the report

- `status` and `failures`: `passed` requires every connection to have reached Ready and
  all to have been open at once, no connect/reconnect failure, no authentication
  failure, no takeover (4007), no rate limiting, no other Error frame (a refused Send
  or request), every Ping answered within 10 s, no unexpected close code, sample
  messages stored (`SendAck`) and none lost, and an unsaturated generator.
- `latency`: `connect`, `ping_rtt`, `delivery`, `receipt` and `reconnect` as count, p50,
  p90, p99 and max in milliseconds; `percentiles` states the nearest-rank definition.
- `generator.scheduling_lag`: if `saturated`, the generator limited the run and the
  results do not describe the target.
- `workload`, `target`, `target_build`, `started_unix_s` and `elapsed_s` identify what
  was measured. Keep reports with the deployment's own monitoring for the same window.

The harness proves what one run measured. Capacity claims need the consumer's real
deployment, its load balancer and monitoring, repeated runs and their own acceptance
criteria. When the campaign ends, revoke the test devices through your normal account
processes and delete the state file.

### Voice calls

`push-load calls` checks [voice call](calls.md) signalling under load. It places
concurrent 1:1 calls between the prepared sample pairs and measures **call setup
latency**: from sending `CallInvite` to the caller's `CallAccepted`. The callee answers
at once, so a person's response time is not included. The targets are a setup p95 under
300 ms within a region, and 1,000 concurrent ringing or active calls per gateway replica
without errors. No media flows: the SDP is synthetic and audio-only, and the one
candidate each side trickles names a documentation address (192.0.2.1).

```text
push-load calls --target https://api.example.com --authorized-target api.example.com \
  --state /private/state.json --calls 1000 --ramp-per-second 100 \
  --duration-seconds 1200 --hold-seconds 60 \
  --target-build "gateway@sha256:..., chart 1.2.3" --report /private/calls-1.json \
  [--attempts-per-hour 30] [--setup-p95-ms 300] [--redis-url-file /private/redis-url]
```

- **Sizing.** Each concurrent call needs one sample pair: two accounts that are
  contacts (a user has at most one call). For 1,000 calls, prepare 2,000 accounts with
  `--devices-per-account 1 --sample-pairs 1000`. A run with fewer ready pairs than
  `--calls` is refused.
- **Calls enabled.** The target needs `calls.enabled: true`. When `Ready` does not list
  `CAPABILITY_CALLS`, the run stops at once and fails with "calls are not enabled on the
  target".
- **What it does.** It refreshes the pairs' tokens as `run` does and connects both
  devices of each pair, advertising `CAPABILITY_CALLS`, at the ramp rate (two
  connections per call). It pings at the heartbeat. Each pair then places one call after
  another: invite, accept, one candidate each way, hold for `--hold-seconds`, the caller
  hangs up, both parties await `CallEnded`. The next invite comes at least 1 s after the
  end. No call is placed in the last hold plus 10 s; at the end, live calls are hung up.
  `--hold-seconds` must be longer than the ramp (`2 x --calls / --ramp-per-second`
  seconds), so every pair's first call is still active when the last pair's starts.
  Connections are not reconnected: a dropped one fails the run.
- **Attempts budget.** The gateway allows `calls.attemptsPerHour` invites per user an
  hour (default 30), refused or not. push-load computes the most invites one pair can
  send in the run (at most one per hold plus 1 s) and refuses a run above
  `--attempts-per-hour` (default 30) before any request. The example above sends at most
  19 per pair. For shorter holds, raise `calls.attemptsPerHour` on the load deployment
  (at most 1000) and pass the same value. The budget covers one run: before running
  again on the same pairs, wait an hour or keep the limit raised.
- **Per replica.** To check the per-replica figure, run 1,000 calls with the gateway
  scaled to one replica, or divide by the replicas that served the run.
- **The server side.** During the run, watch message-svc's `/metrics` (health port
  8081): `push_call_signal_seconds` (time to handle each call frame),
  `push_call_setup_seconds`, `push_calls_live` (it should follow the run's ringing and
  active calls) and `push_call_frames_refused_total`. Watch Redis memory and latency
  with the deployment's Redis metrics or `INFO` (`instantaneous_ops_per_sec`,
  `used_memory`).
- **Redis commands.** With `--redis-url-file <file>`, push-load reads the target Redis's
  `INFO commandstats` before the first connection and after the last one closes, and
  reports what the run cost it command by command. The file holds only a `redis://` or
  `rediss://` URL (with its credential); push-load never prints it, and its errors name
  only the kind of failure. Give it a user that may run `INFO` alone, for example
  `ACL SETUSER push-load-stats on >... +info` (password Redis, not Entra ID tokens). A
  Redis that cannot be read stops the run before any token refresh. The statistics
  cover every client of that Redis: use a deployment no one else uses during the run.

The report has the run's `connections`, `close_codes`, `generator` and `workload`
(with `hold_s`, `attempts_per_hour` and `attempts_per_pair_max`), and:

- `calls`: `placed`, `accepted`, `completed`, `unanswered` (not accepted within 10 s),
  `endings_missing` (a party heard no `CallEnded` within 10 s of the hangup, or by the end
  of the run), `ended` and `callee_ended` (the `CallEnded` reasons callers and callees
  heard), `errors` (`CallError` by code), `unexpected_frames`, `ice_sent`,
  `ice_received`, `call_syncs`, `stale_calls` (calls left from an earlier run, hung up
  first: by the caller when both devices of the pair hold it, else by the device that
  holds it), `peak_active` and `peak_ringing_or_active`.
- `latency.setup`: count, p50, p95, p99 and max in milliseconds; also `connect` and
  `ping_rtt`.
- `redis` (with `--redis-url-file` only): `commands`, each command called during the
  run (`evalsha`, `zscore`, `script|load`, ...) with its `calls`, `usec`,
  `usec_per_call`, `rejected_calls` and `failed_calls` deltas; `total_calls`,
  `total_usec`; `calls_per_call_placed` (every command of the run, including connects,
  presence and Pings, per call placed); `reset` (the statistics were reset during the
  run, so the deltas cover part of it); and `error` (the statistics after the run could
  not be read). The call engine's scripts show as `evalsha`.

`passed` requires every connection to have reached Ready, all open at once, each with
its `CallSync`; no connection dropped, failed or rate limited; calls placed and no
`CallError` (a refused hangup of a leftover call is not one); every call accepted within
10 s and ended `COMPLETED` for both parties (no other reason in `ended` or
`callee_ended`); every pair in a call at once (`peak_active` equal to `--calls`); no
unexpected call frame; a setup p95 at most `--setup-p95-ms` (default 300); with
`--redis-url-file`, Redis statistics read after the run; and an unsaturated generator. Exit codes are those of `run`. Each call leaves a call history
row per participant, kept for `calls.historyDays`.

### Local functional check

On a local minikube installation (`deploy/minikube/up.ps1`), DEV ONLY accounts come
from `push-dev-accounts` in the `push-smoke` crate, which reads the worker's DEV ONLY
mailbox:

```text
cargo run -p push-smoke --bin push-dev-accounts -- --auth http://127.0.0.1:18080 \
  --host push.local --mailbox http://127.0.0.1:18081 --count 6 --out /private/accounts.jsonl
```

(with `kubectl port-forward` of the ingress controller to 18080 and of the worker to
18081). Then prepare and run against `http://push.local:18080` with
`--connect-to 127.0.0.1`.

## DEV smoke test: images and files

The DEV password smoke test ends with an images scenario: two push-sdk apps opted in to
attachments exchange a generated 640×480 PNG with a caption, check its metadata and
thumbnail, download it (SHA-256 as announced), and fetch it through its signed link
(200, `image/png`, `nosniff`; 403 once the signature is tampered with). It expects the
deployment to serve attachments ([docs/attachments.md](attachments.md) §8) and fails,
saying so, when it does not.

A files scenario follows. Two more apps opted in to files exchange a generated 20 MB PDF in
resumable chunks. The receiver checks its name, type, size and SHA-256, downloads it, and
fetches it through its signed link (200, `application/pdf`, `nosniff`; 403 once the signature
is tampered with). A 30 MB file is refused. The scenario skips itself, with a note, when the
largest file is under 20 MB or the file policy refuses PDFs. It also skips the 30 MB check when
the largest file is 30 MB or more. It needs room for the files: the chart gives the smoke pod
384 Mi of memory and 128 Mi of scratch space.

| Setting | Values | Default |
|---|---|---|
| `--attachments` / `PUSH_SMOKE_ATTACHMENTS` | `true`: run the images scenario; `false`: skip it (a deployment without attachments) | `true` |
| `--files` / `PUSH_SMOKE_FILES` | `true`: run the files scenario; `false`: skip it (a deployment without files) | `true` |

The chart's smoke hook sets both from `attachments.enabled` and `attachments.files.enabled`.
The operator Entra smoke test runs neither scenario.

## Operator Entra smoke test

Use an accounts JSONL file in the format above containing **exactly two distinct,
preexisting Entra identities** (inline or token files, no passwords). It signs in
through `/v1/auth/entra`, registers and connects two SDK clients, establishes a contact
by invite, sends a message, and signs in again on the first client's existing device.
It neither creates identities nor calls the DEV issuer or password endpoints, and
needs no service signing key or mailbox:

```text
push-smoke --auth https://api.example.com --socket wss://api.example.com/v1/socket --data-dir C:\private\smoke --entra-accounts C:\private\smoke-accounts.jsonl
```

Create the private data directory first. `PUSH_SMOKE_ENTRA_ACCOUNTS` is the equivalent
environment setting. `--entra-token-url` / `PUSH_SMOKE_ENTRA_TOKEN_URL` remains
**DEV ONLY** and is mutually exclusive with operator accounts, including environment
settings. Operator failures suppress HTTP diagnostic bodies to avoid credential echoes.
Each run creates devices and persists encrypted SDK databases; revoke the test devices
and delete that directory after the campaign (accounts have at most ten active devices).

For a consumer `helm test`, provide an existing Secret in the release namespace:
`smoke.entraAccountsSecret: operator-smoke-accounts`. Its `accounts.jsonl` key
(`smoke.entraAccountsKey` overrides the filename) holds the two entries; relative
`entra_token_file` paths refer to other keys in that same Secret. The chart mounts the
whole Secret read-only and passes only the accounts filename, never token values,
to the Pod. Provision/update it through your normal secret-management process; do
not commit tokens in values or put them on command lines. Set `smoke.authUrl` and
`smoke.socketUrl` for your ingress/controller, pin `images.smoke`, and run
`helm test <release> --namespace <namespace> --timeout 6m`. Allow the Pod's ingress
and DNS traffic in any consumer namespace-wide policies. This opt-in works without
dev mode and does not expose the service signing key or worker mailbox.

## Local functional evidence (2026-10-17)

A small real deployment, not a capacity result: branch `feature/plan-11c-verification-load`
at `3dbbbf8`, a fresh minikube profile (Kubernetes v1.31.0, Calico, the local
ingress-nginx compatibility path) installed with `deploy/minikube/up.ps1`, reached
through `kubectl port-forward` of the ingress controller.

1. `push-dev-accounts --count 6` created six DEV ONLY verified accounts through the
   public API and the worker's dev mailbox.
2. `push-load prepare --devices-per-account 2 --sample-pairs 2` prepared 12 of 12
   devices and 2 of 2 pairs (exit 0).
3. `push-load run --connections 12 --ramp-per-second 4 --duration-seconds 180
   --message-interval-seconds 5`, with `kubectl rollout restart deployment/push-gateway`
   60 s into the run, ended `passed` (exit 0):

| Measurement | Result |
|---|---|
| Connections | 12/12 ready, peak 12 open; 12 disconnects (close code 4005 from the rolled gateway), 12 reconnects, 0 failures; fewest open during the rollout: 5 |
| Heartbeats | 60 Pings, 60 Pongs at the 30 s heartbeat; RTT p50 3 ms, p99 85 ms |
| Connect latency | p50 14 ms, p99 60 ms |
| Reconnect latency (losing a connection to Ready again) | p50 564 ms, p90 725 ms, p99 754 ms |
| Sample messages | 68 sent, 68 stored, 68 delivered, 68 receipted, 0 lost |
| Delivery / receipt latency | delivery p50 17 ms, p99 65 ms; receipt p50 115 ms, p99 935 ms |
| Generator | scheduling lag p99 15 ms (limit 250 ms), not saturated |

The report held no token, password or email address. The local port-forward collapses
client addresses and the run is tiny: it proves the harness and the reconnect path,
not production capacity.
