# Audit trail

The audit trail keeps an append-only record of conversations and agent actions. It is for deployments that must investigate what AI agents did. It is off by default. Then nothing is recorded, and a delete still erases.

This feature is being built in stages. This stage adds the settings and their checks. No service reads the settings yet, so turning audit on records nothing so far.

## Configuration

The settings live under `audit:` in the chart values. They change only through a reviewed deploy. The services read the same tree as a JSON file named by `PUSH_AUDIT_CONFIG_FILE`. Without that variable, audit is off.

The chart writes that file as `audit.json` in the ConfigMap `<release>-audit`. It does so when audit is on or a primary sink is set. Otherwise the chart renders exactly what it rendered before audit existed. No service mounts the ConfigMap yet.

| Setting | Default | Values |
|---|---|---|
| `enabled` | `false` | `true` records from that moment on. |
| `scope` | `all` | `all`, or `agents` for conversations with at least one agent member. |
| `content` | `full` | `full`, or `metadata` for no bodies and no argument values. |
| `include` | every family | `messages`, `edits`, `deletes`, `system`, `attachments`, `calls`, `agentActions` |
| `attachments` | `bytes` | `bytes`, `hash` or `metadata` |
| `optOut.people`, `optOut.agents` | `disallowed` | `disallowed` or `allowed` |
| `retention.days`, `retention.deletedAccountDays` | none | Positive days. Required when audit is on. |
| `retention.legalHold` | `false` | `true` suspends expiry. |
| `erasure` | `none` | `none` or `cryptoShred` |
| `sink.primary` | none | `{ type: immutableBlob, provider, container, keyRef }`. Required when audit is on. |
| `sink.format` | `jsonl` | `jsonl`, compressed with zstd. `parquet` is planned. |
| `sink.export` | `[]` | `{ type: otlp, syslog or webhook, endpoint }` |
| `hot.backend` | `postgres` | `postgres`, `tables` or `none` |
| `hot.postgres` | database `push_audit`, auth `password` | `host`, `database`, `auth` (`password` or `entra`) |
| `hot.tables` | provider `azure`, auth `workloadIdentity` | `provider`, `account`, `auth` (`workloadIdentity` or `key`) |
| `hot.days`, `hot.maxGb` | `90`, `20` | The hot window and its size cap. `null` removes the cap. |
| `hot.rehydrateMaxGb`, `hot.rehydrateTtlDays` | `20`, `14` | Limits of a temporary load from the archive. |
| `quota.maxGb` | `500` | The archive size limit. |
| `tiering` | `30`, `180`, none | `coolAfterDays`, `coldAfterDays`, `archiveAfterDays`. `null` skips a tier. |
| `onSinkFailure` | `buffer` | `buffer` or `failClosed` |
| `buffer.maxRecords` | `1000000` | The outbox bound while the sink is down. |
| `exports` | `[/var/push-audit-exports]`, `30`, `Confidential` | `allowedTargets`, `expiryDays`, `label` |
| `backfill` | `false` | `true` records the current chat state once. |

The archive format is `jsonl` for now. Parquet needs a large new dependency, so it comes in a later stage.

In `buffer` mode, records wait in an outbox while the sink is down. Over `buffer.maxRecords`, new records are counted and refused, and messages still flow.

A primary sink that stays after audit is turned off keeps its retention. The trail can then still be exported.

### Refused settings

The chart and the services refuse these settings with the same words:

- `enabled` without `sink.primary`.
- `enabled` or a primary sink without `retention.days` and `retention.deletedAccountDays`.
- A number of days, gigabytes or records that is not a positive whole number.
- A number of days or gigabytes over 1,000,000, or `buffer.maxRecords` over 1,000,000,000. The chart holds numbers as floats, and these bounds keep them exact.
- `content: metadata` together with `attachments: bytes`.
- `hot.days` over `retention.days`.
- Tier ages that do not increase.
- An unknown value, such as an unknown event family or backend, and an unknown key.
- A value of the wrong type, such as `enabled: "false"` or a number as an export target.
- `null` for a setting without a `null` value, such as `enabled` or `retention.legalHold`. Helm drops such a key, so the chart refuses it rather than take a default.
- `enabled` with an empty `include`.
- A primary sink without `provider`, `container` or `keyRef`.
- `sink.format: parquet`, until it ships.
- `hot.backend: tables` without `hot.tables.account`.
- An export sink without an endpoint, or with a query string, fragment or user name in it.
- A `hot.postgres.host` that is not a bare host name with an optional port, such as a connection URL.
- An empty export target.
- An export target URL with a user name, query string or fragment.
- `onSinkFailure: failClosed` without `sink.primary`.

### Retention of deleted accounts

The storage lock covers a whole container. It therefore keeps every record for the longer of the two retention periods. A shorter `deletedAccountDays` applies only to exports and the hot store. Only `erasure: cryptoShred` makes it real, because it destroys the keys. The services warn at start when the periods differ and `erasure` is `none`.

A locked period can only be extended, never shortened. Choose it with care.

### Configuration version

The version is the SHA-256 of the effective settings as JSON. That JSON has sorted keys, no spaces and every default. The same settings always give the same version. Each record will refer to it.

At start, a service logs the effective settings and the version on one line. The line hides `keyRef` and keeps only the scheme, host and port of each export endpoint. It hides an endpoint whose host it cannot verify. Export target URLs lose their user name, query and fragment. A PostgreSQL host that is not a bare host name is hidden. Debug output hides the same details.

### Examples

```yaml
# Strict AI-interaction audit: every conversation, no opt-outs, two years, fail closed.
audit:
  enabled: true
  retention: { days: 730, deletedAccountDays: 730 }
  sink:
    primary: { type: immutableBlob, provider: azure, container: audit-trail, keyRef: audit-trail-key }
  hot: { backend: tables, days: 90, tables: { account: auditaccount } }
  onSinkFailure: failClosed

# Agents only, metadata, people may opt out, one year.
audit:
  enabled: true
  scope: agents
  content: metadata
  attachments: hash
  optOut: { people: allowed, agents: disallowed }
  retention: { days: 365, deletedAccountDays: 365 }
  sink:
    primary: { type: immutableBlob, provider: s3, container: audit-trail, keyRef: audit-trail-key }
  hot: { backend: postgres, days: 30 }
  erasure: cryptoShred

# Privacy first: no trail, deletes erase.
audit:
  enabled: false
```

The checks share one list of cases, `crates/push-audit/tests/fixtures/configs.json`. Run them with `cargo test -p push-audit` and `python deploy/helm/test-audit.py`.
