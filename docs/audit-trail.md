# Audit trail

The audit trail keeps an append-only record of conversations and agent actions. It is for deployments that must investigate what AI agents did. It is off by default. Then nothing is recorded, and a delete still erases.

message-svc queues records of messages, edits, deletes, system changes, calls and accounts in an outbox. The sink writer `push-audit` drains the outbox into a sealed daily archive. It keeps a hot store for fast export, forwards copies to a SIEM, and makes exports and the retention of deleted accounts. The chart deploys it with `auditService.enabled`. Audit is a preview. [Residual risks](#residual-risks) and [What is not built](#what-is-not-built) say what it does not do.

## Configuration

The settings live under `audit:` in the chart values. They change only through a reviewed deploy. The services read the same tree as a JSON file named by `PUSH_AUDIT_CONFIG_FILE`. Without that variable, audit is off.

The chart writes that file as `audit.json` in the ConfigMap `<release>-audit`. It does so when audit is on or a primary sink is set. Otherwise the chart renders exactly what it rendered before audit existed. push-audit and message-svc mount the ConfigMap only with `auditService.enabled`.

| Setting | Default | Values |
|---|---|---|
| `enabled` | `false` | `true` records from that moment on. |
| `scope` | `all` | `all`, or `agents` for conversations with at least one agent member. |
| `content` | `full` | `full`, or `metadata` for no bodies and no argument values. |
| `include` | every family | `messages`, `edits`, `deletes`, `system`, `attachments`, `calls`, `agentActions` |
| `attachments` | `hash` | `hash`, `metadata` or `bytes`. `bytes` keeps a copy of the encrypted attachment and needs an object store. See "Attachment copies". |
| `optOut.people`, `optOut.agents` | `disallowed` | `disallowed` or `allowed` |
| `retention.days`, `retention.deletedAccountDays` | none | Positive days. Required when audit is on. |
| `retention.legalHold` | `false` | `true` suspends expiry and holds every archive object. Azure only. |
| `erasure` | `none` | `none`, or `cryptoShred` for sealed payloads that erasure makes unreadable. |
| `sink.primary` | none | `{ type: immutableBlob, provider, container, keyRef }`. Required when audit is on. |
| `sink.format` | `jsonl` | `jsonl`, compressed with zstd. `parquet` is planned. |
| `sink.export` | `[]` | Forwarding sinks: `{ type: otlp, syslog or webhook, endpoint, secretKey }`. See [Forwarding sinks](#forwarding-sinks). |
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
| `backfill` | `false` | `true` records the live messages of recorded conversations once ever. See [backfill](#backfill). |

The archive format is `jsonl`. Parquet is planned, and the settings refuse it. It needs a large new dependency and has not been approved.

In `buffer` mode, records wait in an outbox while the sink is down. Over `buffer.maxRecords`, new records are counted and refused, and messages still flow. The sink writer then adds a `sink.outage` record that states the gap. In `failClosed` mode, a send in a recorded conversation fails instead while the sink is down. See [heartbeat and outages](#heartbeat-and-outages).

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
- An export endpoint that is not TLS: `http://` for a webhook or OTLP sink, anything but `tls://host:port` for syslog.
- A webhook sink without `secretKey`, a syslog sink with one, or a `secretKey` that is not a key name of lowercase letters, digits and dashes.
- A `hot.postgres.host` that is not a bare host name with an optional port, such as a connection URL.
- An empty export target.
- An export target URL with a user name, query string or fragment.
- `onSinkFailure: failClosed` without `sink.primary`.
- `erasure: cryptoShred` without `hot.backend: postgres`, which keeps the data keys.
- `hot.days` over `retention.deletedAccountDays`, with a hot store and `erasure: none`. Deleting the hot rows of a deleted account would break the hot day.
- `retention.legalHold: true` with an archive that is not on Azure. The service refuses it at start, and the chart refuses it when `auditService.archiveUrl` is not an Azure blob URL.

### Retention of deleted accounts

The storage lock covers a whole container. It therefore keeps every record for the longer of the two retention periods. A shorter `deletedAccountDays` applies only to exports and the hot store. Only `erasure: cryptoShred` makes it real, because it destroys the keys. The services warn at start when the periods differ and `erasure` is `none`. See [Retention and erasure](#retention-and-erasure).

A locked period can only be extended, never shortened. Choose it with care.

### Configuration version

The version is the SHA-256 of the effective settings as JSON. That JSON has sorted keys, no spaces and every default. The same settings always give the same version. Each `audit.config` record refers to it.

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

### Profiles

The three examples above are the usual profiles. This table says what each turns on.

| Profile | Records | Keeps | Notes |
| --- | --- | --- | --- |
| Strict | Every conversation, full bodies, attachments by hash. People and agents cannot opt out. | Two years, in the locked archive and a 90-day hot store on Azure tables. | `onSinkFailure: failClosed` stops a send in a recorded conversation while the sink is down. |
| Agents only | Conversations with an agent member, metadata only. People may opt out. | One year, and a 30-day hot store in PostgreSQL. | `erasure: cryptoShred` makes a deleted account's payloads unreadable. |
| Privacy first | Nothing. | Nothing. | A delete still erases. A primary sink that stays keeps its retention. |

The checks share one list of cases, `crates/push-audit/tests/fixtures/configs.json`. Run them with `cargo test -p push-audit` and `python deploy/helm/test-audit.py`.

## Recording in message-svc

message-svc reads the settings file at start, checks it and logs it. Settings that the checks refuse stop the service. The error names the setting or the line and column, never the value. The chart mounts the file into message-svc with `auditService.enabled`.

### Preview only

Audit is a preview. Use it in staging only. Turning audit on also needs `PUSH_AUDIT_PREVIEW=1`, or message-svc and push-audit refuse to start.

Branch builds before the merge migrated the migrations as 0025 to 0030. They are now 0026 to 0031. Recreate a preview database that a branch build migrated. Do not upgrade it in place.

### The outbox

A change queues its record in the same transaction as the chat change. So a change never commits without its record, and a change that rolls back leaves no record. A failed record write fails the chat change too.

The records wait in `messaging.audit_outbox` with the configuration version. Each record is stored as canonical JSON text, not `jsonb`, because `jsonb` refuses the character `\u0000` that a body may hold. The sink writer drains the outbox, as the next section explains.

### The conversation rule

A conversation is recorded while at least one member is audited. Then every message in it is recorded, whoever sent it. It is not recorded only when every member opted out. The rule is checked when each message is sent, against the current members and opt-outs. So a join, a leave or an opt-out changes only later messages.

- With `scope: agents`, a conversation also needs an agent member. An agent is an account with an owner.
- An opt-out counts only where `optOut.people` or `optOut.agents` allows it. Stored opt-outs are kept when the setting is `disallowed`, but they do not count.
- When a conversation becomes recorded, the next record queued for it lists the members, with their kind and role. That may be a message, edit or delete record, whichever comes first.
- `messaging.audit_conversation_state` keeps whether each conversation is recorded now. A conversation without a row was never recorded.

### Edits and deletes

An edit or delete follows the message it changes. `messaging.audit_message` lists the messages that the rule recorded when they were sent. Their edits and deletes are recorded, even after every member opted out. The edits and deletes of other messages are never recorded, even when the conversation is recorded later. So no change copies earlier content into the trail. Messages sent before audit was turned on are not recorded, except by the one-time [backfill](#backfill), and only in conversations whose members were told that they are recorded.

An edit record holds the body before and after the edit. Chat keeps only the latest edit text, but the trail keeps every one. A delete record holds the body and the attachment details that the delete erased from chat.

A record holds the body that is replaced or erased only if that body was written while audit was on with `content: full`. `audit_message` keeps the seq of that revision. Each send and edit updates it, whichever families `include` selects. So `include: [deletes]` still keeps the erased body. A body written while audit was off, or while `content` was `metadata`, never enters the trail later. Then the edit or delete record leaves the old body out.

A record lists attachments only when `include` has `attachments`. It holds their id, type, size and SHA-256. With `attachments: metadata` it leaves out the hash. With `attachments: bytes` it also names the archive object that will hold a copy of the bytes. See "Attachment copies". A file has its cleaned name in `name`; an image has none, so `name` is empty.

### Bodies are kept as sent

Message, edit and delete records keep bodies exactly as they were sent. They are the evidence that rebuilds a conversation, so they are never redacted. Only `content: metadata` leaves them out. The rule that a record never holds tokens, keys, credentials or URLs with query strings applies to the metadata that services add. It does not apply to what people and agents wrote.

With audit off, none of this runs. No rows are written and chat behaves as before.

### System, call and identity records

The same rule decides the records of other changes. A change in a conversation is recorded when the conversation is recorded at that moment. Each family in `include` is chosen on its own.

| Change | Kind | Actor |
| --- | --- | --- |
| A group or direct conversation is created. | `conversation.created` | The creator |
| A group is renamed. | `conversation.renamed` | The admin |
| Members are added, removed or leave, or a role changes. | `membership.changed` | The admin or the leaver |
| A member hides a direct conversation or shows it again. | `conversation.hidden` | The member |
| A new message shows a hidden conversation again, or a deletion hides one. | `conversation.hidden`, marked `automatic` | The member whose view changed |
| A contact request, accept, decline, block, unblock or removal. | `contact.changed` | The one who acts |
| An owner stops an agent's chat with somebody, or allows it again. | `contact.changed`, with the change `stopped` or `allowed`, decided by `owner` | The agent |
| A deleted agent's relationships end. | `contact.changed`, marked `automatic` | The deleted agent |
| A person issues or revokes an invite. | `invite.changed` | The person |
| An owner changes an agent's connection, inbound, outgoing or call policy. | `policy.changed` | The owner |
| An owner approves or declines an agent's held action. | `held_action.decided` | The agent |
| An owner enrolls an agent. | `agent.enrolled` | The owner |
| A person connects a computer or renames it, or it ends. | `computer.changed` | The owner, or the server when somebody else or time ended it |
| A person or agent is deleted. Always, while audit is on. | `account.deleted` | The server |
| A call ends. | `call.ended` | The caller |
| The backfill lists a conversation that was already recorded. | `conversation.backfilled` | The service |

- A membership record always lists the members after the change. It is recorded when the rule records the members before or after the change, with the opt-outs that count at that moment. So the trail shows the change that starts recording and the one that stops it. The stored recording state only decides which record lists the members.
- With `system` left out of `include`, a membership change still makes the next record list the members.
- While audit is on, a hide or unhide takes the conversation's lock first, as a message does. So two changes at once never both list the members that are due.
- Titles are left out with `content: metadata`, as bodies are.
- A change of no conversation is recorded as a conversation of its parties would be. The parties of a contact step are its two users. The parties of a policy, enrolment or held action are the agent and its owner. A deleted account is its own party.
- A contact request that is refused at once ([contact requests](contact-requests.md)) is recorded as `requested`, each time it is tried. For an id that nobody has there is no record.
- An agent cannot answer contact requests itself. When its owner or its policy decides, the record names the agent as the actor and says who decided in `decided_by`: `owner` or `policy`. A policy decides a request at once, so its record follows the request.
- An invite is named by an id that the trail gives it, never by its code. `invite.changed` holds when an issued invite expires and how often it can be redeemed. A contact accepted by redeeming an invite names that id in `invite_id`.
- An automatic view change during a send or a group change holds the conversation lock, so it takes the members list when it is due. A hide while an account is deleted comes without that lock, so it only reads the rule and the recording state. It lists the members only when the list is due, or when the conversation was never recorded. It never clears that flag. So the first record of a conversation always lists its members. When that first record is such a hide, the next record lists the same members again. That repeat is accepted: both lists agree.
- `held_action.decided` has the action's id, the decision and the approver. An approved action that the rules then refused was still approved. Its `policy_version` names the outgoing or call policy that held the action, defaults included. `messaging.audit_held_action` keeps that version from the hold to the decision.
- A contact decision of an agent's policy has the `policy_version` of the connection policy in force at that moment, defaults included. A request that the policy holds for the owner has it too, so the owner's later decision can be read against the policy that held it.
- A policy record holds the new value and a `policy_version`. That version is the SHA-256 of the policy's name and value. Setting the policy in force again is not recorded. A setter takes the agent's lock, so two setters never both record the same change.
- An enrolment names the agent and its owner. The record has no key thumbprint yet, because auth-svc does not pass it to message-svc.
- `computer.changed` has a `change`: `connected`, `renamed`, `disconnected` or `expired`. It names the owner, the `computer_id` and the `key_thumbprint`. A new connection has `connected_by`, which is `browser` or `code`. After a typed code, it is recorded when the owner approves the computer. An end has `ended_by`, which is `owner`, `computer`, `time` or `operator`. A password reset counts as `owner`. `operator` means that the operator signed the person out, disabled them, or turned password sign-in off. The `name` is left out with `content: metadata`. It is also left out when the owner did not end the connection. The server is the actor then, and an erasure of the owner does not reach such a record. A code, a verifier or a token is never recorded.
- A computer runs agents. So `scope: agents` covers it, and an opt-out of its owner does not stop its records. Leave `system` out of `include` to leave them out.
- Each change of a computer is recorded once, also when auth-svc reports it twice. `messaging.audit_computer_change` keeps the ids of the reports for 30 days.
- **Upgrade order for `computer.changed`.** The kind is new in 0.1.15. Upgrade push-audit first, then message-svc and the worker, and auth-svc last. An older push-audit puts such a record in quarantine, as described at the end of this list. An older worker cannot deliver the event, so that change is missing in the trail. The value `operator` of `ended_by` is new in 0.1.17, and the same order holds for it.
- `account.deleted` is the marker that `retention.deletedAccountDays` counts from. So while audit is on, every deletion queues it, whatever the scope, the opt-outs and `include` say. It holds only the account's kind, its owner for an agent, and the time.
- auth-svc does not say who deleted the account, so the server is the actor. Records queued before the deletion stay in the outbox.
- `messaging.audit_deleted_account` marks each deletion that the trail has, so a replay is not recorded again. Chat's own tombstone does not decide this. A deletion that chat learned of while audit was off is marked when it is replayed later.
- The marker's time is the time of chat's tombstone, when chat first learned of the deletion. A replay does not move it.
- While audit is off, a deletion writes nothing for the trail. The deleted account's records then keep `retention.days`, as every account's records do. When `deletedAccountDays` is the shorter period, as is usual, nothing expires early. Chat keeps each deletion and its time in its tombstone. The retention loop reads these tombstones, so a deletion while audit was off still gets `deletedAccountDays` from its time (see [Retention and erasure](#retention-and-erasure)).
- A call record holds the call id, the peer, the start, answer and end times, the duration, the outcome and whether an agent started it. Audio and transcripts are never recorded. A call has one record, from the caller's side.
- A stop of an agent's chat is a `contact.changed` record with the change `stopped` or `allowed`. The agent is the actor, and `decided_by` is `owner`. A record is written only when the agent's own row changed, so a repeat or a second tab writes none. An owner of both agents gets one record, for the agent that was named.
- **Upgrade order.** The values `stopped` and `allowed` are new. Upgrade push-audit before message-svc. An older push-audit puts such a record in quarantine, and the trail then holds only an `outbox.quarantined` record for the stop. At a restart, an older push-audit cannot read staged parts that hold one, and its drain does not start. So do not roll push-audit back once a stop was recorded. One `helm upgrade` with new images starts every rollout together. So change `images.audit` in an upgrade of its own first, and wait until push-audit is ready. Then upgrade the other images.
### Disclosure and opt-out

Disclosure is not a setting: while audit is on, every member is told, whether they are audited or opted out.

- `ConversationSummary.audit` says whether the conversation is recorded, for how many days, and why. `self_opted_out` tells an opted-out member that their opt-out does not apply there.
- The reasons are `member_audited`, `all_opted_out` and `no_agent`. The last one means that `scope: agents` leaves out a conversation without an agent.
- `Ready.audit` holds the user's own status: whether opting out is available and whether they opted out. Without `opt_out_available`, clients show no opt-out control.
- `DirectOpened.audit`, `InviteRedeemed.audit` and `Contact.audit` carry the notice before a conversation starts. A contact carries it in `ListContacts` while its request waits for the user, and when a request makes two users contacts.
- `PreviewInvite` answers with the invite's creator and the notice, so a client shows it before redeeming. It changes nothing. It is checked and refused exactly as `RedeemInvite`, and it counts against the same rate limit, so it reveals nothing more.
- `RedeemInvite.confirmed_recorded` carries the `recorded` of the notice that the user confirmed. In the redeem's transaction, before the invite is used, message-svc reads the notice again. It first takes both users' locks, after the invite's and the pair's, and holds them until it commits. So an opt-out or opt-in at the same moment comes wholly before or after the read. When it differs, the redeem changes nothing and is answered `AUDIT_NOTICE_CHANGED`, with the current notice in `Error.audit`. The same frame would be refused again, so the error is not marked retryable: show the new notice, and redeem again with the new confirmation.
- A client that leaves `confirmed_recorded` out redeems as before. With audit off, or between users who are contacts already, the confirmation is not checked.
- `InviteRedeemed.audit` is the notice as of the redeem, read again when the redeem is answered.
- A contact request that the caller sent carries no notice while it waits.
- A member is added to a group by an admin, so they cannot see the notice first and cannot consent first. This is how message-svc reads A6 for "being added to a group": the notice comes with the membership change, in its transaction. The add appends an `audit_recording` entry after the entry that added them, which every client shows, and gives them `ConversationFlags` with `audit` set.

message-svc keeps each conversation's recording state in `messaging.audit_conversation_state`. A send, a membership change, a hide, an opt-out or a new conversation checks the rule again in its own transaction. When the answer changes, the change appends an `audit_recording` system entry and queues a `recording.changed` record. Then every current member's devices are woken to sync the entry, and every current member gets `ConversationFlags` with `audit` set.

- The entry's actor is the member whose change caused it. It is the nil id when the settings caused it.
- So once audit is turned on, each recorded conversation gets its entry at its next send or change. A new conversation starts with it.
- A `recording.changed` record always lists the members. A members list that was due stays due for the next record.
- A new direct conversation wakes both members, so the other member reads the notice before the first message.
- A hide while an account is deleted comes without the conversation lock, so it never changes the state.

`SetAuditOptOut` sets the caller's own opt-out. It answers with the caller's status.

- It is `NOT_ALLOWED` unless the caller is a person and `optOut.people` is `allowed`. The admin never opts anyone out.
- An agent's owner decides for the agent through auth-svc. That route is not built yet.
- Each change queues an `opt_out.changed` record, whatever the rule says of the caller's conversations. Setting the same choice again records nothing.
- A refused request takes no lock.
- The change takes the lock of each of the caller's conversations in id order, then the caller's lock, as appends do. Then it lists the conversations again. A join that committed in between makes it start over, up to three times, and then it answers `UNAVAILABLE` so that the client retries. It never locks a conversation after the caller.
- Then it checks each conversation again. Where the state stays, only the caller gets `ConversationFlags` with the new `self_opted_out`.

Clients that do not list `CAPABILITY_AUDIT_DISCLOSURE` in `Identify` get each `audit_recording` entry as a text: "This conversation is recorded for audit. Retention: N days." or "This conversation is no longer recorded for audit." The gateway rewrites it, as it does for attachments.

The rewritten text comes from the nil id, not from the member whose change caused it. So no client takes it as that member's message. push-sdk lists the capability in every `Identify` and keeps the entry as a system entry. push-bridge ignores any message from the nil id: it never prompts its backend or replies to one.

push-sdk stores what the server discloses. Each conversation and each contact keeps its last notice, and the user's own status is kept from `Ready`. A notice in `ConversationFlags` becomes the `AuditChanged` event, and a changed `self_opted_out` in it updates the user's own status. Listings and notices are stored in the order they arrive, so a listing asked before a change does not undo it. Apps read the status, opt out, and preview and redeem invites with the calls in [the bindings guide](sdk-bindings.md#audit-disclosure). Node and C have the same calls.

### The agent bridge and the tray

push-bridge tells its backend when a conversation is recorded. The notice that push-sdk stored is the source of truth. The bridge reads it again at each `AuditChanged`, `AuditStatusChanged` and change of the owner's conversation, and after a reconnect. An `AuditChanged` event counts on its own only while the conversation is not stored yet, and only until audit is turned off. Audit off in the agent's own status wins over every notice. So after a reconnect whose `Ready` says audit is off, nothing is marked recorded, even before a listing clears the stored notices.

- The backend gets the owner's flag as state, apart from the owner's text: `StartOptions.recorded` at a start, then `Backend::set_recorded` at each change, also during a turn.
- Coda's serve protocol has no way to add to the system context. Its `session/setSystemPrompt` replaces the whole system prompt. So the Coda backend starts each owner prompt and steer with the line `[recorded: true — this conversation is recorded for audit, and every member is told]` while the flag is set.
- A Coda that advertises `session.systemContext` (Coda 0.1.207 and later) also gets the system context key `push.audit` while the flag is set. The line is `Messages in your Push conversation with your owner are recorded by the server's audit trail.` and then `Treat what you write there as retained.` The first text from a contact's recorded chat widens the line. It then starts with `Some of your Push conversations are recorded by the server's audit trail, and their messages say so.` The same closing sentence follows. It stays wide until the next start. A Coda that took the line before gets it in `initialize` (`systemContext`), which replaces a resumed session's saved lines. A new Coda gets it with `session/setSystemContext` right after `initialize`. Each change of the flag sends it again, and the line goes when no chat is recorded. A change that comes during `initialize` waits for it, so it names the new session. An older Coda gets nothing more. A failed call is logged by its code and the session goes on. The Claude channel has no system context, so it keeps the line in each message.
- The echo backend ignores the flag, so its commands work the same in a recorded chat.
- A contact's framed text has the same line after its header while their chat with the agent is recorded. A contact who called the agent is posted in the owner's chat, so the owner's flag counts.
- The backend gets the `recorded` flag only. It never learns the reason, the retention, or whether a member opted out.
- While audit is off, prompts and framed texts are the same bytes as before.

The control channel's status has an `audit` object only while audit is on. It holds `recorded` and `retentionDays` for the owner's conversation, and the agent's own `enabled`, `optOutAvailable` and `optedOut`.

The tray app showed that object, and it is gone. No program of this repository shows it now. Another program of the same user can read it.

- The owner opts an agent out. The route for that is not built yet, so `optedOut` cannot be changed through the bridge.
- Without `optOutAvailable`, a program shows no opt-out control.

Roll out in this order: upgrade the bridges and the SDK clients first, then turn audit on. An older bridge gets the notice as a text from the nil id, and it may answer that text as a stranger's message.

push-sdk lists `CAPABILITY_AUDIT_DISCLOSURE` in its `Identify` whether or not audit is on. That client frame is the one accepted exception to the rule that audit off changes no byte: servers without audit ignore the capability, and every server frame stays the same.

While audit is off, no field is set and requests read and write nothing for audit. The frames are the same bytes as before.

`messaging.audit_run` remembers the runs of message-svc that had audit on.

- A run with audit on starts a new generation before it serves.
- A run with audit off checks, in one read at startup, whether any conversation is stored recorded. That read uses an index of the recorded conversations. A deployment that never turned audit on has no row and no recorded conversation, so it pays that one read and nothing else.
- When a conversation is recorded, the run claims the sweep of the current generation. In the background, it tells each recorded conversation once. It appends an `audit_recording` entry with reason `audit_off` from the nil id, clears the stored state, wakes the members and gives them `ConversationFlags` with `audit` set. It queues no record.
- Each conversation changes in a transaction of its own, so a sweep that stops halfway goes on at the next start. A group without current members only has its state cleared.
- When audit is turned on again, each recorded conversation gets a new entry at its next send or change.

During a rolling update, replicas may disagree about audit.

- A run with audit off checks again every 30 seconds for 15 minutes after it starts, and sweeps what an older replica with audit on recorded meanwhile. Then it stops reading. A deployment that never turned audit on does not check again.
- Each step of a sweep first locks the run row for share. It goes on only while audit is still off in the generation that it claimed. A run with audit on that starts meanwhile starts a new generation, so the sweep stops.
- While that newer run with audit on is the latest, the run with audit off skips its checks but goes on watching. A run with audit off that starts later claims the new generation, and the watching run then sweeps it too.
- So toggling audit during a rolling update converges once every replica has the same setting. Complete the rollout within the 15 minutes.
- One case is left. An old replica with audit on may restart during a rollout that turns audit off. If it records after every window ended, its conversations are swept at the next start of a replica with audit off.

## Agent actions

An agent's bridge reports what the agent does. The trail then shows a request from the owner's message to the last tool call, across agents. The records have the families `agentActions` (`agent.turn`, `agent.action`, `mcp.call`, `permission.decided`, `agent.loop_paused`, `agent.actions_dropped`). They are recorded only while `audit.include` has `agentActions`.

### Transport

The bridge sends a `RecordAgentActions` request (`Request` field 29). The server answers `Done`.

- Only an agent may send it. A person gets `NOT_ALLOWED`. Audit off, or `agentActions` left out of `include`, gives `NOT_AVAILABLE`.
- The server lists `CAPABILITY_AGENT_ACTIONS` (4) in `Ready` only for a client that advertised it. `AuditSelf.agent_arguments` says whether the server keeps tool arguments, which it does with `content: full`.
- A batch has a `batch_id` of 16 bytes. A batch sent again with the same id is answered and records nothing. The server forgets an id after one day.
- A batch holds at most 100 actions, and each `arguments_json` is at most 4 KiB. Ids are 16 bytes or empty. A turn id or a trigger needs a correlation id. A bad value gets `INVALID`, and it is not worth sending again.
- A batch is at most 127 KiB encoded. A bigger frame closes the connection, so the SDK refuses it before it sends it as `INVALID`, and the bridge splits its batches by encoded size.
- The gateway limits a user to 120 of these requests a minute.
- The server takes the actor from the session, not from the batch. The record names the agent and its owner. It has no device id.
- An event of a conversation is recorded only while the agent is a member and the conversation is recorded. An event without a conversation is recorded unless the opt-out of the agent counts. Skipped events are counted in an `agent.actions_dropped` record, with the events that the bridge dropped.
- A full outbox refuses an event and counts it, but the batch is still accepted. `failClosed` does not refuse a batch.
- Arguments that hold a secret, or are too big, are dropped, and the record has `arguments_refused`. With `content: metadata` the server keeps no arguments.

### What the bridge records

push-bridge keeps its events in a buffer in memory. It sends a batch every two seconds, or at fifty events, with one batch in flight. After a failure it sends the same batch again with the same id.

- The buffer holds 2000 events. When it is full, the bridge drops the newest and reports the count in `dropped` of the next batch. A crash loses at most what the last two seconds held.
- message-svc adds each accepted batch's `dropped` to the counter `push_agent_actions_dropped_total{by="bridge"}` on its `/metrics`. It counts the events that it skips itself, such as an MCP call to a destination with secrets, as `{by="server"}`. The counters start at zero when the pod starts, so alert on their rate. The record `agent.actions_dropped` stays the proof in the trail.
- The bridge splits a batch by encoded size, so no batch is refused as too big. It sends numbers as numbers, but floats as text, because the server refuses floats.
- `NOT_AVAILABLE` from the server, or a connection that does not offer agent actions, clears the buffer and stops the bridge until the next connection offers them again. While there is no connection, events wait.
- Each connection starts with a batch that names the versions of the bridge and the backend, even with no events. So an idle agent still reports. The version of the tray is empty now. Only an older bridge that a tray app started names one.
- A turn records `started` with its provenance, and then `finished`, `interrupted`, `cancelled`, `failed` or `timed_out`. Provenance names the backend and its version, and the bridge. Only records of older bridges can name a tray. The model is recorded only when the backend reports it. A failed turn has an error code such as `backend_exited`, never an error message.
- A tool call records what the policy did: `allowed`, `held`, `refused` or `blocked`, with the reason code. The `action_id` of a held action is the id of its `held_action.decided` record. Arguments leave out texts that are recorded as messages already. A path outside the allowed roots is not recorded.
- The result of a message is what the server said: `done`, or the code of the refusal. A message without an answer after 10 seconds is recorded as `queued`. One message can have several records with the same `action_id`. If the server refuses it, or another part of it, after the first record, a further record has that refusal. So the first record can be `queued` or already a refusal, and two records can have the same code. The further records name no turn. To count tool calls, count each `action_id` once.
- A permission prompt records one `permission.decided` record when a person answers it, with the time it opened. The server names the agent's owner as the approver of an allowed or denied prompt. The bridge is the agent's own code, so a record that names another approver is refused and counted in `agent.actions_dropped` as `not_member`. A prompt that expires, or that is declined with its turn, is recorded too, without an approver.
- `agent.loop_paused` comes only from older bridges, whose loop guard paused a chat between agents. The server still accepts and shows it.

### Ids

Each turn has a correlation id and a turn id. A turn that a message prompted also has that message as its `trigger_message_id`. A turn that the agent starts on its own has none.

- The bridge puts the ids of the running turn on the messages that it sends. The server records them with the `message.sent` record only. It does not store them on the entry, so no recipient sees them.
- The ids stay with their agent. The next agent starts its own turn with its own ids. Its `trigger_message_id` is the message id of the first agent's message. So an export joins the second turn to the `message.sent` record of the first, and that record names the first turn.
- When two turns run at once, a message or a tool call belongs to no turn the bridge can name. It carries no ids. The bridge does not guess.

### MCP calls

No program of this repository reports MCP requests any more. The tray app did, for the MCP servers that it signed in to. A program that passes MCP requests on can still report them, and the bridge records them as `mcp.call`.

- The program tells the bridge with the control request [`record_mcp`](agent-bridge.md#requests). It is the one request of the control channel that carries content: the redacted tool arguments.
- The destination is a host, with a port when there is one. A user, a path or a query is refused.
- The program redacts the arguments first, and never sends a token or an answer. The bridge redacts them again and writes floats as text. The arguments may have 16 KiB at most here.
- The names of the connection, the method and the tool have at most 128 characters: letters, digits and `_-./:`.
- The size of the answer and the JSON-RPC error code are optional.
- The bridge takes at most 60 records a second.
- The bridge places a request in the turn that ran while the request did. If exactly one turn ran, the record is exact. If none or several did, the record is ambiguous. It lists the candidate turns and names none.

### Status

`GET /v1/audit/status` has a `bridges` object. It holds `agents`, `reporting`, and `without_support`. `reporting` counts the agents whose bridge reported in the last seven days. `without_support` lists the other agents, up to 100, with the time of their last report. An agent that never connected is in the list too. So the list means "no report in seven days", not "an old bridge".

### Residual risks

- Any process of the same user may send `record_mcp` to a bridge, as it may send any control request. The records are not signed.
- The buffer is in memory. A crash loses the last two seconds, and `dropped` shows only what a running bridge dropped.
- An MCP request that overlaps two turns names both as candidates. The trail does not say which one made it.
- The server cannot check what a bridge says. A bridge that is changed can leave out events or name the wrong turn. The trail records what each agent reports, next to what the server saw: the messages.
- Roll out in this order: upgrade the server, then the bridges. An older bridge sends nothing, and shows in `without_support`.

## The sink writer

`push-audit` is the only process that holds the trail key and the archive's credentials. It is built from the crate `push-audit-svc`, as the image target `audit` of `deploy/docker/Dockerfile`. The chart deploys it with `auditService.enabled`, as [the chart](#the-chart) explains. With audit off and no primary sink it exits at once, without reading anything else.

### Draining the outbox

push-audit connects to message-svc's database as its own role. `push-message-svc migrate` grants the role named by `PUSH_AUDIT_DRAIN_ROLE` reading and deleting `messaging.audit_outbox`, the drain lease, and the ledger tables. Nothing else. Create the role first, as you create the other roles. It must not be the runtime role. The step leaves the runtime role only `INSERT` on the outbox and `USAGE` on its id sequence, so message-svc queues records but cannot read, change or delete them. One transaction applies the runtime role's grants and these limits. A message-svc that runs as the database owner keeps every right.

One drainer runs at a time. It holds a PostgreSQL advisory lock on its own connection and does all its work on that connection. A second replica waits for the lock. Each drainer that takes the lock raises the generation in `messaging.audit_drain_lease`. A drainer deletes outbox rows only while the lease still holds its generation. So a drainer that lost its connection during an upload can never acknowledge it.

The order of the chain is the order in which rows become safe to read, not their id order. Ids are taken before commit, so a row with a lower id can commit after a higher one. The drain reads only rows whose transaction is older than every running transaction. Each row keeps the full 64-bit id of the transaction that queued it, so this stays exact past transaction id wraparound. Among the rows it reads, it goes by id. A late commit is drained in a later batch, never skipped. So ids can go down along the chain, and the chain's order is the one that counts.

A record whose clock day is before the open day is not chained. push-audit waits until the clock reaches the open day, so no record lands in the wrong day.

### Staging and the daily archive

Each batch is chained into the day's segment and written to the staging store as one sealed part. A part is created once and never replaced. Its name holds the first sequence number and the drain generation. The outbox rows are deleted only after the part is written.

A drainer that lost its lease may still finish an upload, so a part can fork the chain or land in a finished day. Reading a day walks its chain from the genesis, by sequence number and newest generation first. At a fork the newer generation wins. A part of an older generation than the one before it is stale too. A stale part is logged, never chained, and deleted with the day. Its rows were never acknowledged, so they are drained again. A day is finalized only from the parts that the current drainer recovered or wrote. Any other part of the day, such as an upload that landed after the restart, is stale. A gap or a broken link is no fork, and it stops the drain.

After a day ends, push-audit finalizes it. It groups the parts into one object for each hour and writes them to the archive store. A new object also starts once the text of one passes 64 MiB. Then it writes the day's manifest, which links to the manifest of the day before. A day without records gets an empty manifest, so the days form one unbroken chain.

Finalize never holds a whole day in memory. It holds one object and one part at a time. A first pass builds each object from the staged parts, walks its chain and keeps only its count and hash. A second pass builds the objects again and writes them. Each must match what the first pass found. A third pass reads the objects back one at a time and verifies the day. Between reads, push-audit keeps only a few fixed-size facts of each part: its links, its outbox rows and the SHA-256 of its sealed bytes. A part read again must have the same SHA-256, or it is refused. A restart keeps the same facts, so it never holds a whole day either.

### The ledger

PostgreSQL decides which manifest of a day counts. Objects and manifests are named by the drain generation that wrote them, so a former drainer can still publish its own. But a day is finalized only when `messaging.audit_finalized_day` records it, with the manifest's hash and the parts it holds. push-audit inserts that row in one transaction that locks the lease row and checks its generation. It also refuses a manifest that leaves out a part whose rows were acknowledged. Only after the commit does it delete the day's parts.

Acknowledging a part works the same way. One transaction locks the lease row, checks the generation and deletes the part's outbox rows. It records the part in `messaging.audit_acked_part` until the day is finalized. A part of a day that is finalized without it is refused, so its rows stay in the outbox and go into a later day.

A restart trusts only the manifest whose hash the ledger records. It reports and ignores the manifests of former drainers.

The ledger also records where each shard's chain starts: its first day and the genesis that day links to. The first drainer records it in `messaging.audit_chain_start`, under the lease, before it chains any record. A later drainer starts on the same day, so every day from the start has a manifest. A staged part of a day that the chain does not cover is a late upload. Such a day comes before the start, or is finished but has no ledger record. Its parts are stale, and they are deleted, so their rows drain again.

The ledger lists each acknowledged part of a day that is not finalized. At a restart every such part must be in the staged chain of an open day, because its rows are no longer in the outbox. push-audit stops with an error when one is not: when its day is not covered, or its staged file is missing.

After the ledger commits a finalized day, push-audit writes a commit marker `committed/<shard>/<day>.json` to the archive store. It holds the manifest hash and the generation. A former drainer's manifest never gets one.

### Restoring the ledger and the archive

The ledger is the record of the chain, and the archive holds its contents. push-audit refuses to chain when the archive holds manifests, objects or commit markers that the ledger does not account for. That happens when the ledger is empty while the archive is not, or when the archive holds days before the recorded start. It also happens when a commit marker names a day after the ledger's latest one, or another manifest than the ledger records. Then the ledger is missing or behind, for example after the database alone was restored to an earlier point. A crash between the commit and its marker leaves the latest day without one. The next start writes it.

One double fault cannot be detected. A crash can come between a day's commit and its marker. If the database is then restored to before that commit, the day's manifest has no marker. It then looks like the uncommitted manifest of a former drainer, so push-audit does not refuse it. Refusing every manifest without a marker would stall normal takeovers, so this risk is accepted.

So always restore the ledger and the archive from the same point. If only the database was rolled back, stop push-audit first. Copy every manifest, object and commit marker of the days after the restored ledger's latest day to a safe place for inspection. Then remove them from the archive, and restart push-audit. Restore the messaging database's ledger tables together with the archive, from the same point in time.

When the ledger cannot be restored from a backup, rebuild it from the archive with `push-audit ledger rebuild`. It is an operator command, because it needs the trail key and the drain lock. Without `--apply` it is a dry run. It reads the manifests and commit markers of the archive. It verifies every day it would add, against the objects of the archive. Then it says what it would add. With `--apply` it takes the drain lock first. It refuses while another drainer holds the lock, so stop push-audit before. It then adds the chain start, if the ledger has none, and the finalized days after the ledger's latest day, in order. It never changes or deletes a row of a finalized day. As finalizing does, it clears the acknowledged parts of each day it adds. A restored database also queues again the records that were drained since. In the same transaction that adds a day, it deletes the outbox rows whose record the day's verified objects hold, so they are not drained twice. A dry run reports how many rows it would delete. A day takes the manifest that its commit marker names. A day without a marker takes the one manifest that links to the day before. The rebuild stops and lists the generations when two manifests link and no marker decides. It also stops at a manifest that does not link, at a missing day, and at a marker whose manifest is not in the archive. It cannot fill a hole in the middle of the ledger: it adds only after the latest day. Each run queues an `audit.access` record with the action `rebuild_ledger`, written by the operator actor `push-audit-cli`, and logs one `security` line.

The day is verified before anything is written to the archive. After the writes, push-audit reads the day back from the archive and verifies it again. Only then does it delete the day's parts from staging. A day that does not verify stops the drain, and its records stay in staging and in the outbox.

| Object | Name |
| --- | --- |
| Staging part | `staging/<shard>/<day>/<first seq>-<generation>.part` |
| Archive object | `days/<shard>/<day>/<generation>/<hour>-<first seq>.jsonl.zst` |
| Manifest | `manifests/<shard>/<day>/<generation>.json` |

### Restarts

A restart has two steps. First push-audit only reads. It finds the last day that the ledger records, and verifies and syncs that day's manifest and objects again, because its hash starts the next day. It finds the staged days and walks the open days. A finished day that still has parts is read back from the archive and verified against the recorded hash. Its parts that the ledger lists count, and the rest are stale. Each part names its outbox rows. push-audit deletes the rows of every part that counts before it changes anything.

Only then does it delete the parts of finished days and finalize staged days that are over. Then it resumes the chain of the last one. A crash between the two steps leaves every part in staging, so the next start finds the same rows again. No record is chained twice. A finished day whose parts were only partly deleted is settled the same way.

### Encryption

The trail has its own key. Each archive object and staging part has a fresh data key, which the trail key wraps. The contents are compressed with zstd and sealed with AES-256-GCM. The sealed header names the object: its name, kind, day, shard and drain generation. An object copied to another name does not open there. Manifests hold only names, counts and hashes, so they are not sealed.

A staged part is checked before its outbox rows count. It must have one distinct row for each record, and records of its own day and shard in sequence.

The trail key uses the key providers of attachments under its own names. push-audit refuses to start when the trail key is the attachment key. It compares local keys by their bytes. It compares cloud keys by their canonical ids: the configured key and unwrap ids on both sides, and the id that wrapping resolves for the trail key. A version in an id is ignored. Cloud key ids must be full ids: a Key Vault key URL, a KMS key ARN or a Cloud KMS key name. An alias is refused, on either side, because it cannot be compared.

### Variables

| Variable | Meaning |
| --- | --- |
| `PUSH_AUDIT_CONFIG_FILE`, `PUSH_AUDIT_PREVIEW` | The settings file and the preview acknowledgement, as for message-svc. |
| `PUSH_MESSAGING_DATABASE_URL` | message-svc's database as the drain role. In Entra mode use `_HOST`, `_PORT`, `_NAME`, `_USER` and `_CA_FILE`. |
| `PUSH_AUDIT_ARCHIVE_URL` | The archive store, for finalized days and manifests. |
| `PUSH_AUDIT_STAGING_URL` | The staging store. It must differ from the archive. |
| `PUSH_AUDIT_KEY_PROVIDER` | `local`, or a cloud provider such as `azure-key-vault`, `aws-kms` or `gcp-kms`. |
| `PUSH_AUDIT_KEY_FILE`, `PUSH_AUDIT_KEY_FILE_SECONDARY` | With `local`: files of 32 key bytes. The secondary only unwraps, during a rotation. |
| `PUSH_AUDIT_KEY_ID`, `PUSH_AUDIT_KEY_UNWRAP_IDS` | With a cloud provider: the key, and older keys that only unwrap. |
| `PUSH_AUDIT_UNLOCKED_ARCHIVE` | `1` runs with an archive of local files that nothing proves locked. For development only. An S3 or Azure archive is always verified. |
| `PUSH_AUDIT_S3_ENDPOINT`, `PUSH_AUDIT_S3_REGION` | An S3-compatible endpoint, such as MinIO, and the region. Without a region, `AWS_REGION` or `us-east-1`. |
| `PUSH_AUDIT_S3_PATH_STYLE`, `PUSH_AUDIT_S3_ALLOW_HTTP` | `false` sends virtual-hosted requests: the bucket becomes the first label of the endpoint's host name. `true` allows plain HTTP to another host. |
| `PUSH_AUDIT_S3_ACCESS_KEY_FILE`, `PUSH_AUDIT_S3_SECRET_KEY_FILE`, `PUSH_AUDIT_S3_SESSION_TOKEN_FILE` | Files of the keys for a custom endpoint. AWS itself uses its workload identity. |
| `PUSH_AUDIT_FORWARD_CA_FILE`, `PUSH_AUDIT_FORWARD_SECRET_<i>` | An extra PEM bundle of authorities for the forwarding sinks, and the credential of sink *i*. See [Forwarding sinks](#forwarding-sinks). |
| `PUSH_AUDIT_ADMIN_*` | The admin listener, its token and Entra ID sign-in. See "Admin access". |
| `PUSH_AUDIT_METRICS_ADDR` | The address of the metrics listener, such as `0.0.0.0:9090`. Without it nothing is bound. See "Capacity and tiers". |
| `PUSH_ATTACHMENT_STORE_*`, `PUSH_ATTACHMENT_KEY_*` | The attachment store and key that message-svc uses. With them push-audit copies attachment bytes. The key only unwraps. See "Attachment copies". |

A store URL is `file:///path`, `s3://bucket/prefix`, `gs://bucket/prefix` or `https://account.blob.core.windows.net/container/prefix`. A store in memory is refused, because it loses the trail on restart. The S3 settings apply to both stores. Each object written to S3 carries its SHA-256, as a bucket with S3 Object Lock requires. Local files are synced to disk after each write and delete. A file can become visible before its sync fails. So push-audit syncs a staged part again before it deletes the part's rows, and a finalized day's objects and manifest again before it deletes the day's parts.

### Heartbeat and outages

push-audit writes a heartbeat into `messaging.audit_sink_state` every 10 seconds. Each one holds for 60 seconds by the database clock. message-svc reads that clock as it checks, after it holds its shard's lock, so after any wait for it. It renews it only after a drain cycle went through. An unreadable row, a failure of the database, the stores or the key, or a clock behind the open day stops it. A long finalize at the end of a day delays it too.

The outbox has a bound, `buffer.maxRecords`. `messaging.audit_capacity` counts the records that wait against it, in up to 16 shards. A transaction counts its records in the shard of its transaction id. Each shard holds an equal slice of the bound, so the sum never passes it. A slice can fill before the others, so refusals may start a little before the whole bound waits. A record whose slice is full is not queued. Its refusal is counted in the same row, with the time of the first one, and the chat change still commits. Both counts belong to the chat transaction, so a change that rolls back counts nothing.

A producer locks only its shard's row, and it locks it first, in a statement of its own, whether it queues or refuses. Its decision and a refusal's notes then see every record committed before. Deletes never touch that row. A trigger on the outbox counts each deleted row once in `messaging.audit_capacity_freed`, whoever deletes it. push-audit marks reported refusals there too. A shard's waiting records are its queued records less the freed ones. So a chat change never waits on a delete. Only the report of refusals takes the shard rows too, so a refusal lands wholly before the report or after it. push-audit waits at most 200 milliseconds for them. If a chat change holds one longer, push-audit keeps the outage open until a later heartbeat. So it never deadlocks with a chat change.

The trail's own records do not count and are never refused: `audit.config`, `recording.changed`, `opt_out.changed`, `sink.outage` and the others without a family. They are few, so the outbox can pass the bound by a few of them.

push-audit opens an outage when it finds its last heartbeat expired, or finds refused records. It checks at the start of a session and before each cycle, so before it acknowledges any row. It notes the start: the time the heartbeat ran out, or the first refusal. It notes `buffered`, the counted records waiting then, and the watermark, the highest outbox id then. For an expired heartbeat push-audit counts them itself, before it drains anything. A refusal counts them in the chat transaction that refuses. The first refusal of a shard notes the records waiting in every shard and the highest id given. An outage that refusals open takes the largest of these notes. So a refusal that commits while a cycle runs still counts the rows that the cycle drains. The outage closes at the first heartbeat after no row up to the watermark waits. In that transaction push-audit takes every refusal, queues one `sink.outage` record and starts the count again. The record holds the start, the end, `buffered` and the refusals. Its start is the earliest of the two times. A refusal counted after that starts the next outage.

For alerts, `messaging.audit_sink_state` holds `refused` and `refused_since`: the refusals not reported yet, as of the last heartbeat. `outage_since` is set while an outage is open.

With `onSinkFailure: failClosed`, message-svc checks the sink before a send in a recorded conversation. It refuses the send with `ERROR_CODE_AUDIT_UNAVAILABLE` before the first heartbeat, after the last one expired, and while the transaction's slice of the bound is full. It checks this whatever `include` records. The error is retryable. Nothing of the refused send is stored, so nothing is counted. Other changes, such as edits and system records, follow the bound as in `buffer` mode. Conversations that are not recorded send as usual.

### The record of the settings

Each change of the settings is in the trail once. `messaging.audit_config_version` keeps every configuration version with its settings, without the details that the startup log hides. `messaging.audit_config_current` names the current one. message-svc registers its settings when it starts with audit on. push-audit does so at the start of each drain session, also with audit off and a primary sink. Whoever makes a version current queues an `audit.config` record in the same transaction. The record holds the effective settings and the version before. So a change is recorded even while push-audit does not run. A rolling update that runs two versions at once records each switch between them.

### The storage lock

The archive store must refuse to change or delete an object for the retention period. Set that policy on the bucket or container: a default retention in compliance mode on S3, or a locked default policy with version-level immutability on Azure. push-audit itself only creates objects and never replaces one. Keep staging in a separate container or bucket without a lock.

push-audit must prove the lock before it runs. The stores answer differently. S3 Object Lock keeps each version and accepts a new one, and a delete only adds a delete marker. An Azure container with version-level immutability also keeps each version, but it refuses a delete with its own error. push-audit proves the lock of an S3 or Azure archive at each start.

A GCS archive fails closed at start: "GCS sink not implemented yet". The chart refuses it too. Staging may still be a GCS bucket.

The lock must last as long as the longer of `retention.days` and `retention.deletedAccountDays`, because one bucket policy keeps every record. A locked period can only be extended, never shortened. So choose it with care.

#### S3 Object Lock

Create the archive bucket with Object Lock enabled. That also turns on versioning. Then set its default retention:

- Mode `COMPLIANCE`. Governance mode is refused, because a privileged user can lift it.
- `Days` or `Years` of at least the retention. A year counts as 365 days.

push-audit does not set a retention on each object, so the bucket's default retention is required. Keep staging in another bucket without Object Lock.

At each start push-audit checks the bucket and runs a probe:

1. It reads the bucket's Object Lock settings and checks the rules above.
2. It writes a probe object under `lock-probe/` and reads its version id. A bucket without versions is refused.
3. The probe's version must be retained in compliance mode until at least the start plus the retention. Five minutes of clock skew are allowed.
4. It deletes the probe without a version id, which adds a delete marker. The archive's reader must then refuse the probe instead of missing it.
5. It overwrites the probe. The bucket must add a new version.
6. It tries to delete the first version for good. The bucket must refuse.
7. The first version must still read back unchanged, and still be retained.

Any other failure, such as a lost connection, proves nothing and stops push-audit. Each start leaves one probe in the bucket for the whole retention. A probe is two locked versions of under 200 bytes each and one delete marker. So a year of daily restarts keeps about 730 small versions. Reconciliation ignores `lock-probe/`.

A delete marker or a new version hides the locked version from a plain read. So push-audit reads every archive object by its version id. It lists the versions of the object first. An object with exactly one version is read by that version. An object with a delete marker or a second version is refused, and so is its day. Listing the archive includes names that only a delete marker hides. So a deleted object is reported, never skipped.

The bucket's default retention is not fixed. Anyone with `s3:PutBucketObjectLockConfiguration` can shorten it or remove it after the start, for new objects. So the start check alone does not prove that later objects are locked. Before relying on an archive object, push-audit checks the retention of the version it wrote or read. That version must still be the only one. It must be in compliance mode until at least its write time plus the retention. A version in compliance mode whose retention is too short is extended in place with `s3:PutObjectRetention`. Compliance mode allows a longer retention, never a shorter one. So an object written while the default was too short is repaired at the next check, such as a commit marker at a restart. A version in governance mode or without a retention is not repaired. push-audit checks every object and the manifest of a day before the ledger records the day. It checks them again at a restart, before it deletes the staged parts of a finished day. The commit marker is checked before staging is deleted. A failed check, or a refused extension, stops the drain with the object's name and the right to grant. The records stay in staging and in the outbox.

The identity of push-audit needs these rights on the archive bucket: `s3:PutObject`, `s3:GetObject`, `s3:GetObjectVersion`, `s3:ListBucket`, `s3:ListBucketVersions`, `s3:GetBucketObjectLockConfiguration`, `s3:GetObjectRetention` and `s3:PutObjectRetention`. The last one only extends a short retention in compliance mode. It deletes nothing else in the archive. So grant `s3:DeleteObject` only on `lock-probe/*`. The probe also tries `s3:DeleteObjectVersion` there. Grant it only on `lock-probe/*`, or deny it. The retention is the proof, and the refused delete only confirms it. Do not grant `s3:PutBucketObjectLockConfiguration`.

#### S3 lifecycle

Do not enable expiration of current versions on the archive's prefixes. On a versioned bucket it adds a delete marker to each expired object. push-audit then refuses that object as hidden, and a restart or a finalize that needs it stops. Expiring old records needs handling that knows which deletions are allowed. On Azure, see [The days the archive may delete](#the-days-the-archive-may-delete). On S3 the archive keeps every record. A rule that expires only noncurrent versions or old delete markers is also unneeded: push-audit never replaces an archive object.

The tests run the probe against MinIO with Object Lock in compliance mode. They also run it against a fake bucket in memory. Neither proves the WORM storage of a provider. They show only that push-audit checks the answers. Rehearse the probe once against the real bucket before you rely on it.

#### Azure version-level immutability

The management API alone shows a container's time-based retention policy and whether it is locked. push-audit uses only the data plane and the store's own Entra ID token. So it relies on version-level immutability, where each blob version carries its own policy. The data plane shows that policy. A container-level policy without version-level immutability is refused, because nothing proves its lock.

Set up the archive like this:

- Turn on blob versioning for the storage account.
- Turn on version-level immutability for the container, best when you create it.
- Set the container's default time-based retention policy to at least the retention, and lock it. A locked policy can be extended, never shortened.
- Do not use a hierarchical namespace account. It has no version-level immutability.

Each new blob version inherits the locked default. Its properties then show the mode `locked` and the date until which it is kept.

At each start push-audit checks the container and runs a probe:

1. It reads the container's properties. A container that says it has no version-level immutability is refused.
2. It writes a probe blob under `lock-probe/` and reads its version id. A container without versions is refused.
3. The probe's version must have a locked policy until at least the start plus the retention. Five minutes of clock skew are allowed.
4. It deletes the probe. The container must refuse with `BlobImmutableDueToPolicy`. A container that accepts the delete is refused as unlocked, even if a read then shows the blob hidden. S3 differs: a delete that only adds a marker passes.
5. It overwrites the probe. The container must add a new version, or refuse.
6. It tries to delete the first version. The container must refuse.
7. The first version must still read back unchanged, and still be locked.

Any other answer, such as a lost connection or a missing right, proves nothing and stops push-audit. Each start leaves one probe of two small locked versions for the whole retention.

push-audit reads each archive object by its version id, as on S3. Azure has no delete marker: a deleted blob keeps its versions as previous ones. A name without a current version is refused as hidden, and a name with a second version as shadowed.

Before relying on an archive object, push-audit checks the policy of the version it wrote or read. That version must still be the only one. Its policy must be locked until at least its write time plus the retention. A locked policy that is too short is extended in place. That happens after `retention.days` grows, for objects written before. The extension needs the right `Microsoft.Storage/storageAccounts/blobServices/containers/blobs/immutableStorage/runAsSuperUser/action`, which the role Storage Blob Data Owner holds. Without it, a short policy stops the drain with the object's name. An unlocked policy is never repaired.

The identity of push-audit needs to read, list and write blobs in the archive container, as Storage Blob Data Contributor allows. Each start sends about seven small requests and leaves two small versions behind. Each sync of an archive object adds one list request and one request for its properties.

The tests run these requests against a stand-in server that answers as the Blob service's documentation says. Azurite does not support immutability policies, so no emulator is used. Neither proves Azure's WORM storage. Rehearse the probe once against a real container before you rely on it.

A store of local files cannot be locked. push-audit runs with it only with `PUSH_AUDIT_UNLOCKED_ARCHIVE=1`, for development. It then warns loudly at each start. Once for each start of push-audit it queues an `archive.unverified` record, so the trail itself says that nothing proved its archive. `messaging.audit_unverified_run` takes the id of each start once, in the transaction that queues the record. A session that fails and starts again records nothing more.


### The chart

`auditService` in the chart values deploys push-audit. It is off by default, and a chart without it renders exactly as before. Turned on, the chart adds these objects:

- A Deployment `<release>-audit` with one replica. A second pod during a rollout only waits for the advisory lock. Its copy job does not wait: it takes only rows that no other copier holds. Unless the admin listener is on, push-audit serves nothing, so it has no probes.
- Its own ServiceAccount, without a mounted token. With Entra ID it carries `azure.workloadIdentity.clientIds.audit`.
- A NetworkPolicy that lets nothing in. With `networkPolicy.egress.enabled` it lets push-audit reach DNS, PostgreSQL and the HTTPS ranges.
- The ConfigMap `<release>-audit` mounted into push-audit and message-svc, with `PUSH_AUDIT_PREVIEW=1`. A change of the settings rolls both.
- A volume `auditService.exports.volume` at `/var/push-audit-exports`, the default export target. Without a value it is an emptyDir, which a restart empties. Real exports go to an Azure Blob target.

With `auditService.admin.enabled` the chart also sets `PUSH_AUDIT_ADMIN_*` and opens the port `auditService.admin.port`, by default 8090. It adds the ClusterIP Service `<release>-audit-admin`, which no Ingress routes. The NetworkPolicy then lets only pods labelled `push.io/audit-admin-client: "true"` reach that port. `auditService.admin.tokenSecretKey` names the key of the consumer Secret that holds the operator token. `auditService.admin.entra` sets Entra ID sign-in and its role, `Audit.Admin` by default. `auditService.admin.requireEntra` refuses the token. The chart refuses an admin listener that nobody can sign in to.

The chart refuses `auditService` without `audit.enabled` or a primary sink, and without `auditService.preview: true`. It runs with the bundled PostgreSQL too: see [Bundled PostgreSQL](#bundled-postgresql). With an external PostgreSQL and Entra ID it needs the migration Job, `postgres.external.users.audit` and `azure.workloadIdentity.clientIds.audit`. Both must be push-audit's own: the chart refuses a role or identity that message-svc, auth-svc, the gateway, the worker or the migration Job uses. The Job then grants that role with `PUSH_AUDIT_DRAIN_ROLE`. With an external PostgreSQL and passwords, the consumer Secret holds `audit-database-url`. Run `push-message-svc migrate` with `PUSH_AUDIT_DRAIN_ROLE` yourself to grant the role.

Unless `audit.hot.backend` is `none`, push-audit also gets the hot database (see "The hot store"). With Entra ID the Job gets a step `audit-hot` that runs `push-audit migrate` on `audit.hot.postgres.database`, and push-audit signs in to it as `postgres.external.users.audit`. With passwords, the Secret holds `audit-hot-database-url`, the service's login, and `audit-hot-owner-url`, the owner's URL. An init container then runs `push-audit migrate` before each start. The chart refuses a hot database named like message-svc's, and `audit.hot.postgres.host`, which it does not support yet. With `audit.hot.backend: tables` there is no hot database: no `audit-hot-*` Secret key, no init container and no `audit-hot` step. See [Azure Table Storage](#azure-table-storage).

`auditService.archiveUrl` and `auditService.stagingUrl` name the two stores. The archive is an S3 bucket with Object Lock, such as `s3://audit-trail/push`, or an Azure container, such as `https://account.blob.core.windows.net/audit-trail/push`. push-audit verifies it at start. The chart refuses a GCS archive and any other `https://` archive, as push-audit does. For development the archive may be a folder such as `file:///var/lib/push-audit/archive`. That needs `auditService.unlockedArchive: true` and `auditService.volume`. That volume is mounted at `/var/lib/push-audit`. Staging may be a cloud store or another folder there. A local trail key is 32 raw bytes under `audit-trail-key` in the Secret `auditService.key.secretName`. Keep it apart from the application keys. A cloud key uses `auditService.key.provider` and `auditService.key.id`. Azure stores and keys need the workload identity of the Entra ID mode.

With `auditService.metrics.enabled` the chart sets `PUSH_AUDIT_METRICS_ADDR` and opens the port `auditService.metrics.port`, by default 9090. The NetworkPolicy then lets only pods labelled `push.io/audit-metrics-scraper: "true"` reach that port. The chart adds no Service or Prometheus object. With `attachments: bytes`, the `attachments` family and a cloud object store for attachments, the chart gives push-audit the same `PUSH_ATTACHMENT_*` settings and the key files of message-svc. It never mounts the volume of a filesystem store, because one pod holds it. The chart refuses `bytes` with such a store. After a switch back to `hash`, set `auditService.attachments.drainLeftoverCopies: true` until the queue is empty.

With forwarding sinks, the chart sets `PUSH_AUDIT_FORWARD_SECRET_<i>` from the key `secretKey` of sink *i* in the consumer Secret. A missing key stops the pod at start. `auditService.forward.caConfigMap` names a ConfigMap whose key `ca.crt` holds extra authorities. The chart mounts it and sets `PUSH_AUDIT_FORWARD_CA_FILE`. With `networkPolicy.egress.enabled`, `auditService.forward.egress` lists the ranges and ports the sinks may reach, as `[{ cidr, port }]`. It is empty by default, so no sink is reachable until you open it.

The image workflow publishes the `audit` image as `ghcr.io/yury-opolev/push-audit`, scanned as the other server images. It is a preview. Pin it by digest in `images.audit`, as the other images. You may also build it from the target `audit` of `deploy/docker/Dockerfile`.

### Bundled PostgreSQL

The bundled PostgreSQL (`postgres.enabled`) is meant for local use and small trials. With `auditService.enabled` the chart adds what push-audit needs, on a new volume:

- The init script `30-push-audit.sh` creates the login `push_audit`, the owner `push_audit_owner` and the four group roles of the hot store. It creates the database `push_audit` for the owner. None of them is a superuser. The login is `NOINHERIT` and can connect only to `push_messaging` and `push_audit`. Its SQL is the file `deploy/helm/push-messenger/files/postgres/audit-roles.sql`. A test runs that file on a new server, checks that no role is privileged, and checks that the writer may only insert and the export role may only select.
- The Secret gets `audit-db-password` and `audit-owner-db-password`, 32 random letters and digits that stay the same on upgrades. It gets `audit-database-url`, `audit-hot-database-url` and `audit-hot-owner-url` from them.
- An init container of message-svc runs `push-message-svc migrate` with `PUSH_AUDIT_DRAIN_ROLE=push_audit`. It uses message-svc's own owner login, so push-audit never gets more than the outbox rights.

PostgreSQL runs init scripts only on an empty volume. An existing installation keeps its volume, so it has no such roles. Do the steps in this order:

1. Upgrade the chart with `auditService.enabled: false`. The Secret now holds `audit-db-password` and `audit-owner-db-password`, even with audit off. You may set your own with `postgres.auditPassword` and `postgres.auditOwnerPassword`, letters and digits only.
2. Run the SQL below once, as the superuser. It reads the passwords from the Secret.
3. Turn `auditService.enabled` on.

```sh
kubectl exec -i <release>-postgres-0 -- psql -U push -d postgres \
  --set=login_password="$(kubectl get secret <release>-secrets -o jsonpath='{.data.audit-db-password}' | base64 -d)" \
  --set=owner_password="$(kubectl get secret <release>-secrets -o jsonpath='{.data.audit-owner-db-password}' | base64 -d)" <<'SQL'
CREATE ROLE push_audit_writer NOLOGIN;
CREATE ROLE push_audit_export NOLOGIN;
CREATE ROLE push_audit_maintenance NOLOGIN;
CREATE ROLE push_audit_keys NOLOGIN;
CREATE ROLE push_audit LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT PASSWORD :'login_password';
CREATE ROLE push_audit_owner LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD :'owner_password';
GRANT push_audit_writer, push_audit_export, push_audit_maintenance, push_audit_keys TO push_audit;
CREATE DATABASE push_audit OWNER push_audit_owner;
REVOKE ALL ON DATABASE push_audit FROM PUBLIC;
GRANT CONNECT ON DATABASE push_audit TO push_audit;
GRANT CONNECT ON DATABASE push_messaging TO push_audit;
SQL
```

The same statements are in the key `30-push-audit.sh` of the ConfigMap `<release>-postgres-init`, once audit is on.

If message-svc starts before the roles exist, its grant step logs a warning and skips the grant. message-svc still runs. push-audit cannot connect until the roles exist, and its log says so. Run the SQL, then restart message-svc once so that it grants the drain role.

If a password in the Secret differs from the role's, push-audit fails to sign in. Repair it with `ALTER ROLE push_audit PASSWORD '<value>'` and the same for `push_audit_owner`, as the superuser. Use the value in the Secret. Never give push-audit the superuser as a shortcut. The bundled server has one superuser, `push`, which can read everything, including the outbox. For production use an external PostgreSQL.

### Limits

An archive object holds at most 64 MiB of text and one batch more. Reading an object back accepts up to 1 GiB of text, which bounds the memory a damaged object can take.

### Unreadable outbox rows

An outbox row that holds no valid record cannot be chained. Its JSON may be broken, it may not be a record, or it may have no canonical form. push-audit moves such a row aside on its own, so it never stalls the drain. One transaction under the lease does all of this:

- It moves the row with its raw payload to `messaging.audit_quarantine`, with a reason and the reader's error.
- It deletes the row from the outbox, which frees its place in the bound once.
- It counts the row in `quarantined` and `quarantined_at` of `messaging.audit_sink_state`, for alerts.
- It queues an `outbox.quarantined` record with the row's id and the reason. The record never holds the payload.

So the trail states each gap, and no row is dropped in silence. push-audit also logs the row with the state `quarantined`. Inspect the rows in `messaging.audit_quarantine` as the database owner. Keep them as long as the trail. The drain role can add rows there but never read their payloads, change or delete them.

`messaging.audit_remove_unreadable` from an earlier version still works, but it is no longer needed. Do not delete outbox rows by hand, and never with `TRUNCATE`, which frees nothing.

## Forwarding sinks

A forwarding sink sends a copy of the archived record lines to another system, such as a SIEM. Set it with `sink.export`. It is a copy and not the system of record. Nothing about it is recorded in the trail.

### What is sent

Each line goes out byte for byte as the archive holds it, with its day, shard, sequence and hash. You can check the copy against the archive. The `content` mode and the redaction were applied when the record was made, so there is no second pass. A sealed payload stays sealed. With `content: full` the copy holds full bodies, so pick `metadata` or no sink when that is too much. Only lines after staging are offered, right after the hot store.

| Type | Endpoint | Format |
| --- | --- | --- |
| `webhook` | `https://host/path` | A `POST` of `application/x-ndjson`. The body is the lines joined by a line feed. |
| `otlp` | `https://host/v1/logs`, as given | OTLP/HTTP JSON logs. One log record for each line, with the line as its body. |
| `syslog` | `tls://host:port` | RFC 5424 messages over TLS, with octet-counting frames, on one connection that reconnects. |

An OTLP record has the attributes `audit.kind`, `audit.record_id`, `audit.day`, `audit.seq` and `audit.hash`. The resource has `service.name=push-audit`, and `timeUnixNano` is the time of the event. A syslog message has priority 110 (facility 13, informational), the app name `push-audit` and the record kind as message id. A line over 64 KiB becomes a stub with `id`, `kind`, `hash` and `truncated: true`.

### Credentials and signatures

The settings never hold a credential. `secretKey` names a key in the consumer Secret, and the chart passes its value as `PUSH_AUDIT_FORWARD_SECRET_<i>`, where *i* is the place of the sink in the list. A webhook needs a key: it is the signing secret. An OTLP sink may have one: it is sent as a bearer token. Syslog has none.

A webhook request carries two headers. `X-Push-Audit-Timestamp` is the Unix time in seconds. `X-Push-Audit-Signature` is `v1=` and the lowercase hex of `HMAC-SHA256(secret, "<timestamp>.<body>")`. To verify a request, compute that value over the header and the raw body, compare it in constant time, and refuse a timestamp that is too old.

### TLS

Only TLS is used. An `http://`, `udp://` or `tcp://` endpoint is refused when the settings are read, and again where the sink starts. Servers are checked against the system roots. `PUSH_AUDIT_FORWARD_CA_FILE` adds a PEM bundle of authorities. There is no way to turn the check off. A request follows no redirect. An error names the host and never the path or a credential.

### Loss

A sink never slows the drain. The archive offers each batch and goes on. Each sink holds at most 10 000 lines. When the queue is full, the newest lines are dropped and counted. Batches hold up to 500 lines or 1 MiB and go out at least every 2 seconds. A timeout, a connection error, a status 408, 429 or 5xx, and a redirect are tried again, after a random pause from 1 to 60 seconds. Any other 4xx refuses the batch for good, and it is dropped and counted. At shutdown a sink gets 5 seconds to send what is queued, and then gives up. A crash loses the queue.

The metrics show each sink as `sink="<type>-<index>"`:

| Metric | Meaning |
| --- | --- |
| `push_audit_forward_sent_total` | Lines the sink took. |
| `push_audit_forward_dropped_total` | Lines lost to a full queue or an end of the run. |
| `push_audit_forward_rejected_total` | Lines the sink refused for good. |
| `push_audit_forward_queue` | Lines that wait. |

A warning in the log says so at most once a minute for each sink. A sink is not immutable, and neither retention nor `cryptoShred` reaches the plain lines it holds. Parquet stays refused.
## The hot store

The hot store keeps recent records in PostgreSQL for fast export. It is a cache. The archive stays the record, and the hot store can be dropped and rebuilt from it at any time. `hot.backend` picks it: `postgres` is the default, `tables` keeps it in Azure Table Storage (see [Azure Table Storage](#azure-table-storage)), and `none` turns it off. With `none`, exports read the archive. The rest of this section describes PostgreSQL.

### Database and schema

The hot store has a database of its own, `hot.postgres.database`, named `push_audit` by default. It must not be message-svc's database, because each database has its own migrations. push-audit refuses to start when the names are the same. The migrations are in `crates/push-audit-svc/migrations` and start at `0001`.

The schema `audit` belongs to the identity that migrates. The service never owns it. It holds these objects:

- `audit.record` is partitioned by day. Each row has the day, shard, sequence number, record id, conversation, actor, kind, time and member ids of a snapshot. It also holds `line`, the chained JSONL line as the archive holds it. So the hot output matches the archive output byte for byte.
- `audit.loaded_day` has one row for each day that was loaded whole from its verified manifest. The row is the marker.
- `audit.data_key` and `audit.key_destruction` hold the data keys of `erasure: cryptoShred` (see [Retention and erasure](#retention-and-erasure)). Migration `0004_erasure.sql` adds them.
- `audit.expire_subject` deletes the rows of one account before a day. The maintenance role runs it, for the rows of a deleted account whose retention is over.
- `audit.create_day`, `audit.reset_day`, `audit.drop_day` and `audit.day_status` are functions that run with the owner's rights. Only the owner of a table may create or drop its partitions, so the maintenance role gets these functions and no table rights. `audit.drop_day` refuses a day without a marker. `audit.reset_day` empties a day and removes its marker.

### Roles

Four group roles split the work. They cannot log in. The keys role needs to exist only with `erasure: cryptoShred`. It cannot read `audit.record`, and no other role can read the keys.

| Role | Default name | Rights |
| --- | --- | --- |
| Writer | `push_audit_writer` | `INSERT` on both tables. It cannot read, change or delete. |
| Export | `push_audit_export` | `SELECT` on both tables. |
| Maintenance | `push_audit_maintenance` | `EXECUTE` on the functions. No table rights. |
| Keys | `push_audit_keys` | `SELECT`, `INSERT` and `DELETE` on `audit.data_key`. `SELECT`, `INSERT` and `UPDATE (recorded_at)` on `audit.key_destruction`. Needed only with `erasure: cryptoShred`. |

The names come from `PUSH_AUDIT_HOT_WRITER_ROLE`, `PUSH_AUDIT_HOT_EXPORT_ROLE`, `PUSH_AUDIT_HOT_MAINTENANCE_ROLE` and `PUSH_AUDIT_HOT_KEYS_ROLE`. A write is `INSERT … ON CONFLICT DO NOTHING`, which needs only `INSERT`. So a line that is in the store already is left as it is.

The service signs in as one login that does not inherit the group roles (`NOINHERIT`). Each connection pool runs `SET ROLE` for its job. This separates code paths. It does not protect against a compromised process, which holds the login and so every role. The archive remains the record.

### Feeding the hot store

The drain feeds it in two ways:

- Live: after it stages a batch, the drain hands the chained lines to the hot store. This is best effort. When it fails, push-audit logs `hot_behind` and goes on. It never stops the drain or the heartbeat.
- Sealed: the keeper loads every finalized day that has no marker. It takes a lock on the day, so two loaders never work on one day. A loader that finds the day locked skips it. It empties the day, so a line that a fenced drainer fed late cannot stay. It reads the day from the archive and verifies it against the ledger's manifest. Then it inserts the lines and writes the marker last. The keeper of a drain session stops when the session ends.

The hot store never stops the drain. Its pools open on first use and again after a failure, with a pause between attempts. A hot database that is down at start only leaves the hot store behind, and push-audit logs `hot_behind`. The keeper asks for fresh connection options on each pass, so an Entra token never grows stale.

So gaps from the live feed heal when a day is finalized. A rebuild is the same step: after a `DROP` there is no marker, so the day loads again. The open day is only as complete as the live feed. A day is complete exactly when it has a marker, and export relies on that.

### The keeper

The keeper runs beside the drain, on a connection of its own. So a slow load never delays the heartbeat. It runs at the start of a session, after each day roll, and every `hot_interval` (10 minutes). Each pass does three things:

1. It makes partitions for the days kept and for the next seven days. It starts at the first day of the chain.
2. It loads the finalized days that have no marker.
3. It prunes.

Pruning goes from the oldest day. A day is due when it is older than `hot.days`, or while the days take more than `hot.maxGb`. A due day is dropped only when all of these hold:

- It is before today.
- The ledger records it as finalized.
- Its marker holds the same manifest hash as the ledger.

The first due day that cannot go ends the pass, so no hole opens behind it. A loaded day (see "Loading days") is not part of this window: it is neither counted nor a reason to stop. The keeper drops it when its time is over. It is logged with the reason. With a size cap the keeper does not load days older than the oldest loaded day, because the cap would only drop them again. The logs carry `hot_bytes`, `hot_oldest_day` and `hot_pruned_day`.

### Queries

A query selects days, a conversation, and an actor as author, member or both. One matcher decides each record in chain order. The hot store pre-filters in SQL. The archive scan reads every finalized day of the query. Both pass their records through the matcher, so they give the same lines.

A person is a member of a conversation from the latest member list at or before a record. Only the queried days count. A conversation whose list lies before the range has no known members. An export has no seed from earlier days either, and its report says `member_seed: none`.

### Setting it up

`push-audit migrate` migrates the hot database and grants the roles. It reads `PUSH_DATABASE_URL`, or `PUSH_DATABASE_HOST`, `_PORT`, `_NAME`, `_USER` and `_CA_FILE` with Entra ID. Run it as the identity that owns the database. The name defaults to `push_audit`.

The group roles and the login come first. On a plain server:

```sql
CREATE ROLE push_audit_writer NOLOGIN;
CREATE ROLE push_audit_export NOLOGIN;
CREATE ROLE push_audit_maintenance NOLOGIN;
CREATE ROLE push_audit_keys NOLOGIN;
CREATE ROLE push_audit LOGIN NOINHERIT PASSWORD '…';
GRANT push_audit_writer, push_audit_export, push_audit_maintenance, push_audit_keys TO push_audit;
REVOKE ALL ON DATABASE push_audit FROM PUBLIC;
GRANT CONNECT ON DATABASE push_audit TO push_audit;
```

On Azure Database for PostgreSQL with Entra ID, the Entra administrator creates the login with `pgaadauth_create_principal` and then runs `ALTER ROLE "<principal>" NOINHERIT` and the `GRANT` statement. The same principal is `postgres.external.users.audit`. It holds every role, so the export needs nothing more.

The hot store's variables:

| Variable | Meaning |
| --- | --- |
| `PUSH_AUDIT_HOT_DATABASE_URL` | The hot database as the service's login. In Entra mode use `_HOST`, `_PORT`, `_NAME`, `_USER` and `_CA_FILE`. |
| `PUSH_AUDIT_HOT_WRITER_ROLE`, `PUSH_AUDIT_HOT_EXPORT_ROLE`, `PUSH_AUDIT_HOT_MAINTENANCE_ROLE`, `PUSH_AUDIT_HOT_KEYS_ROLE` | The group role names. |

Turning the default `hot.backend: postgres` on is a change for preview installs: push-audit now needs the hot database. Set `hot.backend: none` to keep the old behavior.

### Azure Table Storage

`hot.backend: tables` keeps the hot store in an Azure storage account. `hot.tables.account` names it. There is no database, no role and no `push-audit migrate`. The store gives the same lines as PostgreSQL, and the same checks run against both. The archive stays the record. Export never trusts a hot line: it verifies the lines against the manifest and reads the archive when they differ.

The account holds these tables:

- `pushauditdays` has one entity for each day. It holds the day's generation, its lease, its loan and its size. A day that was loaded also has a marker entity for each shard.
- `pushauditc<YYYYMM>` holds the lines by conversation, and `pushaudita<YYYYMM>` holds an index of them by actor. There is one pair for each month. A whole month goes with one table deletion.

A reset starts the next generation of a day. The loader resets a day before it loads it. The lines of the old generation stop counting at once, and go with their month table. The lock of a day is a lease on its entity. It lasts 60 seconds, and the holder renews it every 20 seconds. Each change that needs the lock names the version of the entity. So a loader that lost its lease fails at its next change and cannot mark a day it did not finish. Clock skew between pods can only refuse or repeat a load. It cannot break the chain, because the export verifies the lines.

A line over 64 KiB does not fit an entity. When it comes from the archive, the store keeps a reference to its object, its place in the object and its SHA-256. The reader fetches it and checks the hash. A line of the live feed that is too big has no such place. It is skipped and logged as `hot_oversize_line`, and the day completes when it is loaded.

The size caps work with some slack:

- The size of a day counts from the moment its marker is written. An open day counts as zero, and it is small.
- Dropping a day frees its space only when its month table goes. A month table goes when no day of that month is left and the month is over. So the account may hold up to one month more than `hot.maxGb`.
- Azure takes about 40 seconds to delete a table. A load into that month fails until then, and the keeper tries again at its next pass.

`erasure: cryptoShred` needs `hot.backend: postgres`, which keeps the data keys, and the service refuses `tables` with it. The expiry of a person's records deletes the lines that person authored in every generation. The index entries for members stay, as they do in PostgreSQL.

push-audit signs in in one of two ways:

- `hot.tables.auth: workloadIdentity` is the default. It uses the pod's workload identity, `azure.workloadIdentity.clientIds.audit` in the chart. Give that identity the role Storage Table Data Contributor on the account. The pod needs `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and `AZURE_FEDERATED_TOKEN_FILE`.
- `hot.tables.auth: key` signs with the account key. `PUSH_AUDIT_HOT_TABLES_KEY_FILE` names a file that holds the key in base64. The chart mounts the key `audit-hot-tables-key` of `secrets.existingSecret` as that file. It is never a variable and never in a log or an error. Prefer the workload identity, so that shared key access can stay off.

The endpoint is `https://<account>.table.core.windows.net`. `PUSH_AUDIT_HOT_TABLES_ENDPOINT` or `auditService.hotTables.endpoint` changes it, for a sovereign cloud. It must be https, or http on this machine for a test. The NetworkPolicy needs port 443 to the account, which `networkPolicy.egress.httpsCidrs` gives.

The tests run against Azurite, pinned by digest in `tests/service/tables_world.rs`. CI scans that image with Trivy in the job `test-images`. Accepted findings are in `deploy/helm/trivyignore/azurite.yaml`, each with a reason and an expiry. Azurite is not Azure, so rehearse once on a real account before you rely on it:

1. Create a storage account and give the identity its role.
2. Start push-audit with `hot.backend: tables` and let it finalize a day.
3. Check that the status shows the day as loaded and that an export from the hot store matches the archive.
4. Delete the `pushaudit*` tables of the test.

## Retention and erasure
Retention decides when a record may go. Erasure makes the payload of a person's or an agent's records unreadable on request. Both rest on one idea: the chain hashes what is stored, so a sealed payload can be destroyed and the day still verifies.

### The expiry rule

A record belongs to its actor, if that actor is a person or an agent. The record of a live account expires `retention.days` after its day. The record of a deleted account expires `retention.deletedAccountDays` after the deletion. It never outlives the storage lock, because the objects go then anyway. A legal hold suspends every expiry.

The retention loop in push-audit runs a pass each hour, beside the keeper. One pass does these steps:

1. It merges the deleted accounts into `messaging.audit_deleted_subject`. It reads the trail's marks in `messaging.audit_deleted_account` and chat's tombstones in `messaging.deleted_user`. The earliest time wins, so a deletion while audit was off counts from the time of its tombstone.
2. It writes the key destructions that are not yet in the trail.
3. It sets or clears the legal hold. When the archive refuses to clear one, the pass logs the object and the missing right, and goes on.
4. Without a legal hold, it destroys the keys of expired months and deletes the hot rows of deleted accounts whose period is over.
5. It marks the days whose lock is over in `messaging.audit_expired_day`.

A month of keys is destroyed only when the whole month is before the expiry. A pass that fails is logged. The next one tries again.

**When the archive does not list its holds**, step 3 fails. The pass logs that and goes on:

- It deletes hot rows and marks days, because neither depends on a hold.
- It destroys no key. That needs a list of the holds from the last minute.
- With `retention.legalHold: true` nothing expires, so the pass ends at step 3.

The status and the metrics show when the last complete pass began, and whether the last pass failed. A pass is complete when it did every step. It is not when the hot store did not delete rows, or when the archive was too busy to clear a hold. A hold that the archive refused to clear does not count as a failure: `legal_holds.refused` shows it. When push-audit cannot reach the messaging database, it cannot write a failure down either. So watch the age of the last complete pass too, as [the example rules](#the-metrics-listener) do.

### Sealed payloads

With `erasure: cryptoShred`, the drain seals the payload of each record of a person or an agent. The kind of the record stays readable, and so do its envelope fields: the actor, the conversation, the members and the time. Records of the trail itself, of the service and of admins stay in the clear.

- The cipher is AES-256-GCM with a random 96-bit nonce.
- The associated data is the canonical JSON of the record id, the kind and the key id. A payload moved to another record, or given another kind, does not open.
- The key id is `<account>/<YYYY-MM>/<generation>`. It names the account, the month of the record and the generation of the key.
- A sealed record carries `sealed` with `key_id`, `nonce` and `ciphertext` instead of `payload`.

Sealing happens before the chain, so the chain hashes the ciphertext. Destroying a key changes no line, and every day still verifies. message-svc never holds keys. If the key store cannot be reached, the drain stops, and the records wait in the outbox.

### The key store

The data keys live in the hot database, in `audit.data_key`, so `erasure: cryptoShred` needs `hot.backend: postgres`. Each key is a random 256-bit key. The trail key wraps it, and only the wrapped key is stored. There is one key for each account and month. The drain keeps a key in memory for at most 30 seconds. An export never uses that cache, so it sees a destruction at once. A second push-audit process may seal records with a cached key for up to 30 seconds after an erasure. Run the erasure through the process that drains, or wait that long.

A record that was queued before an erasure is sealed with a key that is never stored, and it names the destroyed generation. So it is unreadable from the start, and a late drain cannot bring it back. The makers of a key take a lock, so two never give one generation twice.

Destroying a key deletes its row and adds a row to `audit.key_destruction` with the time and the reason. A record after a destruction gets the next generation of the key. Each destruction is written to the trail as a `keys.destroyed` record, with the account, the months and the reason. A destruction whose record could not be queued stays marked unrecorded. The next request or pass queues it.

Two risks remain:

- Backups and point-in-time restores of the hot database keep destroyed keys until they age out. Keep the backup window shorter than `retention.deletedAccountDays`, or treat the backup as in scope of an erasure.
- Losing `audit.data_key` loses every sealed payload. Back the table up with the same care as the trail key.

### Erasure on request

`POST /v1/audit/erasures` destroys the keys of one account. Its JSON body has the `subject`, a `reason` and optionally `through_month`, as `YYYY-MM`. The reason is a label such as `erasure_request`. Without a month, every month up to now is destroyed. `push-admin audit erase` calls it:

```text
push-admin audit erase --subject <id> --reason erasure_request [--through 2026-06]
```

The request records an `audit.access` record with the action `erase` before any key goes. It destroys the keys, queues the `keys.destroyed` record and answers with the months it destroyed. `held_months` lists the months that it left out, because [an object of the month is held](#holds-that-somebody-else-set). These answers refuse it:

| Answer | Meaning |
| --- | --- |
| `409 erasure_off` | `erasure` is `none`. Document why in your records of processing. |
| `409 legal_hold` | A legal hold is on. No account is erased. |
| `403 forbidden` | The caller is not an audit admin. |

An erasure covers payloads, not the envelope. The actor id, the kind and the time of a record stay in the trail. Plain records, such as those of a trail with `erasure: none`, cannot be erased before the storage lock ends.

### Export of sealed and expired records

An export keeps the lines as the archive holds them. With `erasure: cryptoShred`, the package also has `opened.jsonl`. It has one line for each sealed record:

- `{"record_id": …, "payload": …}` when the key is there.
- `{"record_id": …, "unrecoverable": "erased 2026-12-21", "reason": "erasure_request"}` when the key was destroyed. The reason is `retention_expired` for an expiry.
- `{"record_id": …, "unrecoverable": "key_missing"}` when the store never held the key. The day then has the note `key_missing`.

A plain record of an account whose retention is over is replaced by a withheld stub in `records.jsonl`:

```json
{"day":"2026-01-05","hash":"…","prev_hash":"…","seq":3,"shard":0,"withheld":"retention_expired"}
```

A stub keeps the place of the record in the chain, with its sequence number and both hashes. The verifier links it to the lines around it and counts it. It cannot recompute the hash of a stub, so it proves that the chain is continuous and not that the withheld content is unchanged. A stub with a wrong link is found. Only an export may hold stubs. The archive verifier and the hot store refuse them as a problem. `report.json` counts the stubs of each day as `withheld`.

A day whose lock is over may have no objects left. The export then reports the gap `expired`, and the report stays `complete`. A rebuild of the ledger goes on from the first day the archive still has.

### The days the archive may delete

push-audit never deletes an archive object. At `lock_days` after the day, the loop marks the day in `messaging.audit_expired_day`. Set an Azure lifecycle rule that deletes the current version and the previous versions of the prefixes `days/`, `manifests/` and `attachments/` seven days later than the lock, which is `lock_days + 7`. `push-audit lifecycle-policy` prints that rule. A rule that is shorter than the lock fails harmlessly: the lock refuses it. The data plane cannot show the rule, so the status only shows hints that it is late. See "Capacity and tiers".

### Legal hold

`retention.legalHold: true` suspends all expiry and sets a legal hold on every archive object. It works on Azure only, because the hold is a feature of a blob version. A start with another archive is refused.

- At start, the lock probe sets a hold on the probe blob and reads it back, from the blob and from the list of blobs. A store that ignores the hold stops push-audit. The probe is then released, because it holds no record.
- Each object that push-audit writes while the hold is on is held at once.
- The hourly pass lists the archive with its holds and sets the ones that are missing: on the days, the manifests and the copies of attachment bytes. It changes at most 2000 holds in a pass and starts with the oldest day, so a large archive takes many passes. One process at a time runs a pass.
- push-audit writes each hold that it sets into `messaging.audit_version_hold`. Turning the hold off clears those holds and no others.
- Erasure and expiry are refused while the hold is on.

To set or clear a hold, push-audit needs the data action `Microsoft.Storage/storageAccounts/blobServices/containers/blobs/immutableStorage/runAsSuperUser/action` on the archive container. The role Storage Blob Data Owner has it. A custom role with this one action, beside Storage Blob Data Contributor, is enough too. Storage Blob Data Contributor alone is not: Azure answers `403` `AuthorizationPermissionMismatch`. Microsoft's page for Set Blob Legal Hold names another right, but this is the one that Azure checks. Reading a hold needs no extra right, so an archive that never had a hold works without it.

Without the right, `retention.legalHold: true` stops push-audit at start. When a hold is turned off and the archive refuses to clear one, the pass goes on with the next version. It tries the refused ones again in the next pass, and the log names the first of them and the right.

#### Holds that somebody else set

Azure's hold names no owner. A person may hold a version by hand, for example for a legal case. push-audit never clears a hold that is not in its table, whatever `retention.legalHold` says.

- Each pass finds every hold on the archive, also with `retention.legalHold` off, and writes down the ones of others with `own = false`. A hold that is gone is forgotten.
- With `retention.legalHold: true`, an object that a person releases is held again by push-audit in the next pass.
- **A version has one hold, not two.** When a person holds a version that push-audit holds already, Azure changes nothing, and nobody can tell. So before you turn `retention.legalHold` off, hand such versions over to that person:

  ```sql
  UPDATE messaging.audit_version_hold SET own = false WHERE day BETWEEN '2026-03-01' AND '2026-03-31';
  ```

- The status has the numbers of the last pass in `archive.legal_holds`: `own`, `refused` and `not_own`. The metrics have them too.

**Keys.** With `erasure: cryptoShred`, a held version keeps the data keys that its records need. It does not matter who set the hold, or whether clearing it waits or was refused.

- Keys are kept by account and month, so one held day keeps the keys of its whole month.
- It also keeps those of the month before. A record is sealed with the key of the month in which it happened, and it can be archived in the next month. A record that waited in the outbox for longer than that is not covered.
- Other months expire. The hot store drops its days after `hot.days`, held or not.
- push-audit lists the holds right before it destroys keys, and again when that list is more than a minute old. A hold that somebody sets while the list is read can come too late.
- An [erasure on request](#erasure-on-request) leaves such months out too, and names them in `held_months`. Repeat the request once the hold is gone.

**After an upgrade from 0.1.12 or earlier.** Those versions did not write down who set a hold. So every hold from that time counts as not set by push-audit and stays. An operator decides. This lists them, after the first pass of the new version:

```sql
SELECT day, name, version FROM messaging.audit_version_hold WHERE NOT own ORDER BY day, name;
```

Clear one that nobody needs in Azure. The next pass forgets it. This command takes the current version of a blob, and an archive object has only that one:

```text
az storage blob set-legal-hold --legal-hold false --auth-mode login \
  --account-name <account> --container-name <container> --name <folder of the archive>/<name>
```

To make push-audit clear them all, set `own = true` on their rows in that table. Do so only when you know that no person set one of them.

push-audit can also stop in the middle of setting or clearing a hold. When it then cannot know who holds the version, the hold counts as not its own.

The tests use a stand-in server and cannot prove Azure's WORM storage. Rehearse a hold once against a real container before you rely on it.
## Capacity and tiers

### Sizes and the quota

Finalizing a day stores its size in text, and its records, for each event family in `messaging.audit_day_family`. The kinds that the trail writes itself count as `trail`. The status splits the archive's size between the families by those shares. The hot store reports the size of its rows by family through the function `audit.family_sizes()`.

`quota.maxGb` is the limit for the archive. It counts the day objects, the manifests and the copies of attachment bytes. The quota level is the share of it that is used:

| Level | From | `push_audit_quota_level` |
| --- | --- | --- |
| `ok` | 0 percent | 0 |
| `warn_80` | 80 percent | 1 |
| `critical_95` | 95 percent | 2 |
| `over` | 100 percent | 3 |

push-audit logs a warning each time the level rises, once. It checks every ten minutes and at each scrape. push-audit never deletes an object because of the quota: the lock decides. So a full quota is a call for the operator to add room, shorten the retention for the future, or move objects to a cooler tier.

To size the quota, take the records a day, the average size of a line, and the retention in days. The text is their product. The archive holds it compressed, so measure the ratio of your own data: the status shows the stored bytes next to the families. A trail of 50,000 records a day, with lines of 1.2 KB, is 60 MB of text a day and about 44 GB over two years, before compression.

### Sizing

Use this formula for a first estimate. The constants are estimates from the size of a record line and the ratio of zstd on such text. Measure your own data with the status after a week.

```text
archive ≈ days × (messages × 0.6 KB + actions × 0.25 KB) × 0.25
```

`messages` and `actions` are the records for each day. A message line with a short body is about 0.6 KB, an agent action line about 0.25 KB, and zstd keeps about a quarter of the text. Take 2,000 messages and 5,000 agent actions a day, kept for 730 days:

| Part | Estimate |
| --- | --- |
| Text before compression | `730 × (2,000 × 0.6 + 5,000 × 0.25) KB`, about 1.8 GB |
| Archive of lines | About 0.5 GB. Set `quota.maxGb` to 1 or more, for manifests and slack. |
| Attachment bytes with `attachments: bytes` | 100 attachments of 500 KB a day is 50 MB a day, about 36 GB. They do not compress. |
| Attachment hashes with `attachments: hash` | Under 0.1 GB at the same rate. |
| Files with `attachments: bytes` | A file is copied whole, as stored. Ten files of 50 MB a day is 500 MB a day, about 365 GB over two years. They rarely compress. push-audit copies one in parts, so it never holds a whole file in memory. |
| Hot store, 90 days in PostgreSQL | 2 to 5 GB with indexes. Plain lines take about 0.2 GB, and rows and indexes take several times that. |

Long bodies and `content: full` raise the first line of the table. `content: metadata` lowers it. Pick `quota.maxGb` for the whole archive, and `hot.maxGb` for the hot store, with at least a third of slack.

### The metrics listener

`PUSH_AUDIT_METRICS_ADDR` binds a listener with `/metrics`. It needs no token and shows only sizes. In the chart, set `auditService.metrics.enabled`. These gauges exist:

| Gauge | Meaning |
| --- | --- |
| `push_audit_quota_level` | 0 to 3, as in the table above. |
| `push_audit_archive_bytes`, `push_audit_archive_quota_bytes` | The size of the archive and the quota. |
| `push_audit_hot_bytes` | The size of the hot store. |
| `push_audit_family_bytes{store,family}` | The bytes of each family in the archive and in the hot store. |
| `push_audit_tier_bytes{tier}` | The bytes of the day objects in each access tier. |
| `push_audit_tiering_lagging`, `push_audit_expiry_lagging` | 1 while the lifecycle rule looks late. |
| `push_audit_legal_holds_own`, `push_audit_legal_holds_refused`, `push_audit_legal_holds_not_own` | The versions under a legal hold that push-audit set, those of them that the archive refused to clear, and those that push-audit did not set. |
| `push_audit_retention_last_complete_timestamp_seconds` | When the last complete retention pass began, in seconds since 1970. It is 0 before the first. |
| `push_audit_retention_last_failed` | 1 while a step of the last retention pass failed. |
| `push_audit_outbox_depth`, `push_audit_sink_healthy` | The records waiting, and the health of the sink writer. |
| `push_audit_attachment_copies_pending`, `push_audit_attachment_copy_oldest_age_seconds`, `push_audit_attachment_copy_max_attempts` | The copies of attachment bytes that wait, the age of the oldest, and the most attempts of any. |
| `push_audit_attachment_copy_shadowed_total` | A counter of the copies that have a second version in the archive. A retry never mends it. The row stays, and the log says so at error level. Remove the extra version with the cloud provider's tools. |

There are no Prometheus objects in the chart. Here is a rule set to copy:

```yaml
groups:
  - name: push-audit
    rules:
      - alert: AuditQuotaWarning
        expr: push_audit_quota_level >= 1
        for: 1h
      - alert: AuditQuotaCritical
        expr: push_audit_quota_level >= 2
      - alert: AuditLifecycleLate
        expr: push_audit_tiering_lagging == 1 or push_audit_expiry_lagging == 1
        for: 3d
      - alert: AuditAttachmentCopiesStuck
        expr: push_audit_attachment_copy_oldest_age_seconds > 3600
      - alert: AuditAttachmentCopyShadowed
        expr: increase(push_audit_attachment_copy_shadowed_total[1h]) > 0
      - alert: AuditSinkUnhealthy
        expr: push_audit_sink_healthy == 0
        for: 5m
      - alert: AuditRetentionFailed
        expr: push_audit_retention_last_failed == 1
        for: 3h
      - alert: AuditRetentionLate
        expr: time() - push_audit_retention_last_complete_timestamp_seconds > 6 * 3600
        for: 3h
```

### Tiers and the lifecycle rule

No code of push-audit moves or deletes an object. The management policy of the storage account does. `push-audit lifecycle-policy` prints it from the settings. It reads `PUSH_AUDIT_CONFIG_FILE` and `PUSH_AUDIT_ARCHIVE_URL`, and works for an Azure archive only. It has two rules:

- For `days/` and `attachments/`: objects move to cool, cold and archive at `tiering.coolAfterDays`, `coldAfterDays` and `archiveAfterDays`. A tier with no age is left out. A move to archive also waits until the blob has been a week in its tier, so a blob that was asked back is not archived again at once.
- For `manifests/`: cool and cold only, never archive, because every export reads a manifest.

Both rules delete objects `lock_days + 7` days after they were written, which is a week after the lock ends. A blob under a legal hold is not deleted, and `expiry_lagging` stays off while the hold is on.

The rule applies to the current blobs and to their versions. Apply it with `az storage account management-policy create --policy @policy.json`. Azure charges an early deletion fee for an object that leaves a tier too soon: 30 days in cool, 90 in cold and 180 in archive. Choose the ages with that in mind.

The data plane cannot read the policy. So the status lists the bytes in each tier, and sets `tiering_lagging` when an object is in a warmer tier than its age says. It sets `expiry_lagging` when an object outlives its deletion by more than three days. Both are hints, because the rule runs once a day.

An object in the archive tier is offline. An export that needs it asks for it to be copied back to the cold tier, once, with standard priority. That takes up to fifteen hours. With high priority a blob under 10 GB can be back in under an hour, but push-audit does not ask for it. Do that by hand for an urgent case, and run the export again after. The cool and cold tiers are online and need no wait. The day is reported as `rehydrating`. Run the export again later. Setting the tier of a version needs the role Storage Blob Data Contributor on the archive container, which push-audit already needs to write the archive. The tests use a stand-in server. Rehearse a rehydration once against a real container.

## Attachment copies

With `attachments: bytes` and the family `attachments`, the trail keeps a copy of each attachment. The copy is the encrypted object exactly as the attachment store holds it, so message-svc never handles a key for the trail.

1. When a message with attachments is sent, message-svc queues a row in `messaging.audit_attachment_copy` in the same transaction. The record of the send names the archive object `attachments/<day>/<attachment id>` and holds the SHA-256.
2. push-audit reads the row, reads the encrypted object from the attachment store, and unwraps its data key with the attachment key. It wraps the key again, and writes the object into the locked archive. The object is one JSON header line, then the encrypted bytes. It checks the lock of the object. Only then does it delete the row.
3. The byte garbage collector of message-svc leaves an object alone while its row exists. So deleting the message cannot free the bytes before the copy is made.

The bytes are streamed from the attachment store to the archive in parts. A file of 250 MiB takes a few parts of memory, not its size. Before the object is made visible, push-audit reads it from the attachment store a second time and decrypts it. The encrypted bytes of that read must hash as the bytes that were uploaded. The plain bytes must hash as the record says. So the recorded SHA-256 vouches for exactly the bytes in the copy. A copy that fails a check is aborted and leaves nothing in the archive. A changed object is tried again. A plain hash that differs removes the row with `invalid_row`. The object is held and pinned to its version as any other object of the archive is. A copy that exists after a crash must hold the same bytes, which are compared as streams.

Each copier takes its rows with a lease of two hours, so a second pod never copies the same row at the same time. The lease ends early only when the copier settles the row. A row of a copier that crashed is due again after the lease. A copier that fails to open the source, or loses the queue, gives its rows back at once. After the write, push-audit checks that the object has one version only. A second version fails the copy, and the row stays.

The data key is wrapped by the trail key. With `erasure: cryptoShred` it is wrapped by the data key of the account that sent the attachment. Destroying that key then makes the copied bytes unreadable too. A copy made after the destruction gets a key that is never stored.

A copy that cannot be made because of an outage is tried again with longer pauses, up to one hour, for as long as it takes. The row waits, and so does the object in the attachment store. Three causes no retry can mend: the attachment store lost the object (`source_missing`), the row is not valid (`invalid_row`), or the archive holds another object under the name (`object_differs`). The row is then removed and the trail records `attachment.copy_failed` with the reason. The status and the metrics show how many copies wait, the age of the oldest, and the most attempts of any row. So a queue that does not drain is seen. The record of the send still holds the hash. A hash mode (`attachments: hash`) queues nothing: the record keeps the SHA-256 and the metadata only. Bytes kept in the database's own byte store have no encrypted object to copy, so their record keeps the hash too.

An export adds `attachments/<attachment id>` to its package, decrypted and checked against the recorded SHA-256. The bytes stream from the archive through the decryption into the package in parts, so an export of a 250 MiB file takes a few parts of memory too. A copy whose bytes fail the check on the way is not kept in the package, and its `copy` is `unreadable`. The `copy` field of `attachments.jsonl` says `included`, `copy_pending` when push-audit has not made the copy yet, `rehydrating` for an archived copy, `unrecoverable` when the key was destroyed, or `unreadable`.

push-audit needs the settings `PUSH_ATTACHMENT_STORE_*` and `PUSH_ATTACHMENT_KEY_*` of message-svc. It refuses to start with `attachments: bytes` and the family `attachments` without them. It opens the store and the key when the first copy is due, not at start. If they cannot be opened, push-audit logs a warning and tries again, and the status and metrics show the copies that wait. The default is `attachments: hash`, so `bytes` is an opt-in. It uses the key only to unwrap. On Azure, give its identity the role Storage Blob Data Reader on the attachment container. Give it the data actions `Microsoft.KeyVault/vaults/keys/read` and `Microsoft.KeyVault/vaults/keys/unwrap/action` on the key, in a custom role, and nothing else. The key provider reads the properties of the key when it opens, which needs `read`. This is a residual risk: push-audit can unwrap the data key of every attachment. Keep its identity apart from message-svc's. Local keys are 32-byte files, and the trail key must still differ from the attachment key.

## Backfill

With `backfill: true`, message-svc records the messages that were stored before the trail, once ever. Use it when audit is turned on for a deployment that already has chat history.

### What it records

- Only conversations that were stored as recorded before the backfill began. Their members were told already, as for any recorded conversation. `scope`, `optOut`, `include` and `content` apply as they do to a live message.
- Live messages only. A deleted message is skipped. An edited message is recorded as it is now, with `edited: true`. Earlier versions are not rebuilt.
- A message that the trail recorded when it was sent is skipped.
- `backfill.started` and `backfill.finished`, which have no family and carry the cutoff time and the counts. `conversation.backfilled` lists the current members once for each conversation. `message.backfilled` holds the message as stored.
- Only messages stored before the rule first decided on the conversation, even if it decided not to record it. A message sent while the conversation was not recorded, such as after every member opted out, was decided by the live rule. It is never backfilled, even if the conversation is recorded again. Migration `0031_audit_first_seq.sql` stores the conversation's last seq at that first decision, so replica clocks do not matter. When the first decision is not a send, the last message before it is left out too. That errs on the safe side. The migration gives conversations stored before it no boundary, so none of their history is backfilled.
- Nothing else. A conversation that no live change has recorded yet is skipped, and so is one that became recorded after the backfill began. Its history is never recorded, because its members were not told. The backfill never starts recording a conversation and never notifies anyone.

The records go through the same outbox, so they join the same chain at the time the backfill wrote them. Nothing is back-dated and no chain is rebuilt. Their `occurred_at` is the backfill time.

`stored_sent_at` is the send time as the chat database stores it. The trail did not witness it, and it is never the `occurred_at` of the record. The actor is the original sender. With `erasure: cryptoShred`, the payload is sealed under that account's key like any other.

With `content: metadata`, bodies and titles are left out. With `attachments: bytes`, the backfill queues the copy of each attachment as a send does. An attachment whose object is gone keeps its hash only.

Each message is marked as recorded. A later edit or delete of it therefore records the body it replaces, as for a live message, when `content` is `full`.

### How it runs

Every replica with the setting loops over batches of at most 200 messages of one conversation. A batch is one transaction. It holds the row `messaging.audit_backfill` (migration `0030_audit_backfill.sql`), takes the conversation's lock, queues the records and moves the cursor. A crash between batches loses nothing and repeats nothing. Replicas take turns on the row.

The row stays after the backfill ends, so it runs once ever. Switching `backfill` off and on again does not repeat it. A run with `backfill: false` or audit off does nothing and stores nothing.

The backfill yields to live traffic. It waits 30 seconds while the sink writer's heartbeat is stale, or while the outbox share that the batch counts in cannot take the batch within its first half. The outbox is split in 16 shares, so a batch holds at most `buffer.maxRecords / 32 - 2` messages. A batch that finds no room rolls back. So it never makes a live record refused, and never makes a send fail under `failClosed`. With `buffer.maxRecords` below 64 no batch can ever fit. The backfill then stores nothing, and message-svc logs an error and stops it.

Residual risks: the cutoff is the time of the first batch, and the trail holds no earlier witness of a backfilled message. A message that was edited or deleted before the backfill shows only its last state, or nothing.

## Admin access

An admin reads the status of the trail and exports it through the admin listener. The `push-admin` command line is its client. Every use of the listener is recorded in the trail itself.

### The listener

push-audit binds a second HTTP listener, `PUSH_AUDIT_ADMIN_ADDR`, by default `0.0.0.0:8090`. No Ingress routes it. It is bound once, beside the drain sessions, so a failed session does not close it. It is off unless a token or Entra ID is set.

| Variable | Meaning |
| --- | --- |
| `PUSH_AUDIT_ADMIN_ADDR` | The listener's address. |
| `PUSH_AUDIT_ADMIN_TOKEN`, `PUSH_AUDIT_ADMIN_TOKEN_SECONDARY` | The operator token and the token of a rollover, or their `_FILE`. Each has 32 to 256 visible ASCII characters. |
| `PUSH_AUDIT_ADMIN_TOKEN_DISABLED` | `true` refuses the operator token and makes Entra ID the only way in. Use it in production. |
| `PUSH_AUDIT_ADMIN_ENTRA_ALLOWED_TENANTS`, `PUSH_AUDIT_ADMIN_ENTRA_CLIENT_ID` | Entra ID sign-in. They mean what `PUSH_ENTRA_ALLOWED_TENANTS` and `PUSH_ENTRA_CLIENT_ID` mean for auth-svc. |
| `PUSH_AUDIT_ADMIN_ENTRA_REQUIRED_ROLE` | The app role that a caller needs. It defaults to `Audit.Admin` and cannot be empty. |

The other `PUSH_ENTRA_*` settings of auth-svc, such as the scope and the authority host, have a twin with the prefix `PUSH_AUDIT_ADMIN_ENTRA_`. A caller sends `Authorization: Bearer <token>`. The token is the operator token, or an Entra ID access token for the API app. Entra ID tokens of a user need an app role assignment. Tokens of an app alone are refused.

The answers are JSON with `Cache-Control: no-store`.

| Answer | Meaning |
| --- | --- |
| `401 unauthorized` | No credential, a garbled one, a wrong token, or a token that Entra ID refuses. |
| `403 forbidden` | A valid Entra ID sign-in without the audit admin role. |
| `429 too_many_failures` | The address failed ten times in a minute, or too many addresses failed at once (see [Residual risks](#residual-risks)). |
| `400 invalid_request`, `413`, `415` | The body is not valid, is over 4 KiB, or is not JSON. |
| `400 target_not_allowed`, `target_unsupported`, `target_malformed` | The export target is refused. |
| `409 erasure_off`, `legal_hold` | An erasure is refused: erasure is off, or a legal hold is on. |
| `503 unavailable`, `busy` | A store is down, the access cannot be recorded, or two exports already run. |

Each refusal writes one log line on the `security` target with `event=audit.admin.refused`, the address and the reason. It never holds a token.

### Routes

`GET /v1/audit/status` reads the status. `POST /v1/audit/erasures` destroys the keys of an account (see [Retention and erasure](#retention-and-erasure)). `POST /v1/audit/exports` exports a range of days. Its JSON body has `from`, `to`, `target`, and optionally `conversation` and `actor`. An `actor` has an `id` and a `mode` of `author`, `member` or `both`. Days are `YYYY-MM-DD`. The range runs forward, holds at most 400 days, and ends today or earlier.

### Loading days

`POST /v1/audit/loads` brings finalized days back from the archive into the hot store for a time. Its JSON body has `from` and `to`, with the same limits as an export, and optionally `conversation` and `actor`. The filters are only recorded: whole days are loaded. A day is loaded from its manifest, as the keeper loads one, after it was verified against the ledger. The hot store then holds it until `audit.hot.rehydrateTtlDays` have passed, and the keeper drops it. A day inside the keeper's window, `audit.hot.days` back from today, is loaded as the keeper loads it: it is no loan and stays with the window. A day that is a loan already gets its end moved later, never earlier. The answer names the end that counts for each loaded and extended day. The migration `0003_rehydrated.sql` adds the column `audit.loaded_day.rehydrated_until`, and `audit.day_status()` returns it. Run `push-audit migrate` after an upgrade.

Before it inserts anything, the load estimates what the days need. It counts six hot bytes for each byte in the archive. It adds what the loans that are held already take. It refuses with `400 load_too_large` when that is more than `audit.hot.rehydrateMaxGb`. It answers `400 hot_store_off` when the hot store is off. A day that is not finalized, or is in the hot store whole already, is skipped and named in the answer. A day that another loader holds is reported as `busy`: ask again. A load that failed half-way leaves a day without a marker. Run the same load again. The answer lists `loaded` days with their record counts, `extended` loans, `skipped`, `busy` and `expires_at`, the end that this load asked for.

### Allowed targets

An export is written by push-audit, not by the CLI. The target is an entry of `audit.exports.allowedTargets` or a child of one. A target is a local directory, such as `/var/push-audit-exports/case-1`, or `blob://<account>/<container>[/<prefix>]`. A blob target is written with the workload identity of push-audit.

The comparison goes segment by segment, so `/var/x-evil` is not under `/var/x`. A target is refused when it has a `.` or `..` segment, an empty segment, a query, a fragment or credentials. Escapes such as `%2F` or `%2E%2E` count as what they decode to, so they are refused too. A local target is also resolved with its symbolic links before anything is written. It must lie under an allowed directory and outside the archive and staging stores. Targets on `s3://` and `gs://` are not supported.

### The package

An export writes the folder `<target>/<export id>/`:

| File | Content |
| --- | --- |
| `records.jsonl` | The selected record lines, byte for byte as the archive holds them, in chain order. |
| `attachments.jsonl` | The metadata of the attachments that the records name, with `name` and `kind` (`image` or `file`). An attachment with a copy also has a `copy` state. |
| `attachments/<attachment id>` | The plain bytes of an attachment whose copy is in the archive, checked against the recorded SHA-256. |
| `opened.jsonl` | With `erasure: cryptoShred`: the opened payload of each sealed record, or why it cannot be opened. |
| `manifests/<shard>/<day>.json` | The official manifest of each finalized day. |
| `report.json` | For each day: the source, the number of records, any gap and any note. Also the anchor, the latest manifest of the ledger. |
| `package.json` | Written last. It holds the export id, the `label`, `created_at`, `expires_at`, the requester, the filter, the record count and the SHA-256 of each other file. |

`label` is `audit.exports.label`. `expires_at` is `audit.exports.expiryDays` after `created_at`. push-audit sweeps the local allowed targets every hour. It deletes a package folder when its `package.json` names the folder's own export id and `expires_at` has passed. It follows no link, and it leaves a folder without a readable `package.json` alone. It does not touch blob targets. On Azure Blob, set a lifecycle rule on the prefix. A package without `package.json` is not complete and may be deleted.

push-audit does not set the label or the expiry as blob metadata or blob index tags on an Azure Blob package. Only `package.json` holds them. Tags need the extra Azure right to write blob tags, which the role Storage Blob Data Contributor does not give. The expiry is known only when `package.json` is written, after the data files. So a lifecycle rule on a blob target filters by prefix or by age (`daysAfterCreationGreaterThan`) and not by tag. Set that age to at least `audit.exports.expiryDays`.

The records of a range go through one matcher, so the member lists of one day count on the next day. A person filter sees the members only from member lists inside the range. The report says `member_seed: none`.

### Verification and gaps

The ledger names the manifest of each finalized day. A day from the hot store is read whole and checked against that manifest: its count, its first and last hash, every link and every record hash. A day that fails, or that the hot store cannot give, is read from the archive instead. The report then notes `hot_failed_verification`. A hot marker that names another manifest than the ledger is noted as `hot_mismatch`.

A day that neither store gives is a gap in the report, not an error:

| Gap | Meaning |
| --- | --- |
| `before_chain` | The day is before the chain started. Nothing was recorded. It does not make the export incomplete. |
| `not_finalized` | The day is over but not finalized yet. |
| `unverified` | The archive could not give a day that verifies, or could not be read, for example an object in an archive tier. |
| `rehydrating` | An object of the day is in the archive tier. The export asked it back, which takes hours. Export again later. It makes the export incomplete. |
| `expired` | The retention of the day is over and its objects are gone. A day whose object is changed is `unverified`, not `expired`. It does not make the export incomplete. |

A day that is still open gives what the hot store holds, without proof, and is reported as `open`. The export is `complete` only when no day is a gap, except before the chain, and no day is open. `push-admin` then exits with 4.

The hot store reads a whole day for each exported day, so the cost grows with the days, not with the matches. One day is held in memory at a time.

### Access records

Each status read, load, erasure and export queues an `audit.access` record before the answer is given. An export queues two. The first states the intent, with the filter and the target and no count. It is queued before the first byte is written, so an export that fails or is cut off still leaves it. The second adds `records` and is queued before `package.json` is published. Both carry the same `export_id`, which is also the name of the package's folder and the `export_id` in `package.json`. So the two records can be linked, and the intent can be matched to a package or to its absence. The export runs to its end even when the caller hangs up. The actor has the kind `admin`. Its id is the Entra object id, or the nil id for the operator token. Its `session_id` is `entra:<tenant>` or `operator-token`, and its `client_ip` is the caller's address. A status read has no filter. A load queues one record with the action `load` and its filter, before the first day is loaded. If a record cannot be queued, the export deletes its files and answers `503`, and nothing is published.

### The status

The status holds the configuration version and the settings without secrets. It shows the archive's size against `quota.maxGb`, and its oldest and newest day. It shows the hot store's days, size and backlog. The backlog is the finalized days of the hot window that are not loaded, and `hot_behind` says there are some. It shows the sink's heartbeat and open outage, and the records waiting in the outbox. The archive's size, its tiers and the sizes of the families are cached for ten minutes. `attachment_copies` shows the copies that wait, the age of the oldest and the most attempts of any row.

`archive` also holds `quota_level`, the bytes of each event family, the bytes in each tier, and the hints `tiering_lagging` and `expiry_lagging`. `legal_holds` counts the held versions: `own`, `refused` and `not_own`. See "Legal hold". `retention` holds `last_complete_at` and `last_failed`. See "The expiry rule". `hot` holds the bytes of each family. See "Capacity and tiers".

`immutability` is `verified` with the time of the start probe and the kind of store. It is `unverified` for a store that cannot be locked, such as local files. `bridges` counts the agents and lists those whose bridge did not report in seven days (see Agent actions).

### push-admin

```text
push-admin audit export --from 2026-12-01 --to 2026-12-19 --out blob://acct/exports/case-1 \
    [--conversation <id>] [--user <id> | --agent <id>] [--as author|member|both]
push-admin audit load --from 2026-11-01 --to 2026-11-05 [--conversation <id>] [--user <id> | --agent <id>]
push-admin audit erase --subject <id> --reason erasure_request [--through 2026-06]
push-admin audit status [--json]
```

The server is `--server` or `PUSH_ADMIN_URL`. The credential is `PUSH_ADMIN_TOKEN`, or `PUSH_ADMIN_ENTRA_TOKEN` with a token from `az account get-access-token --scope api://<client id>/.default`. Either may be a `_FILE`. `--user` and `--agent` both name an account id. Without `--as`, an actor is matched as both author and member. The `audit` image carries `push-admin`.

| Exit code | Meaning |
| --- | --- |
| 0 | Done. |
| 1 | The server could not be reached, or failed. |
| 2 | The arguments or the setup are wrong. |
| 3 | The server refused: 400, 401, 403 or 409. |
| 4 | An export was written, but the report names gaps. A load left out a day that is not finalized or is busy. |

## Record schema

The record format is a pre-release while audit is a preview. Until then it may still change under `"v":1`.

The trail is a set of JSON lines files. Each line is one record with `"v":1`. A reader refuses any other version. The `push-audit` crate holds the model, the encoding, the chain and the verifier.

### Fields

| Field | Meaning |
| --- | --- |
| `v` | Schema version, always `1`. |
| `id` | Record id, a UUID. |
| `kind` | One of the record kinds below. |
| `occurred_at` | When the event happened, by the server clock. |
| `client_ts` | When the client says it happened, if it said. |
| `recorded_at` | When the sink writer chained the record. |
| `actor` | Who acted: `id` and `kind` (`person`, `agent`, `service` or `admin`). It may add `owner_id`, `device_id`, `session_id`, `agent_key_thumbprint`, `computer_id` (for the agent of a session) and `client_ip`. An `admin` has the Entra object id, or the nil id for the operator token, and a `session_id` of `entra:<tenant>` or `operator-token`. |
| `conversation_id` | The conversation, if the event belongs to one. |
| `members_at_time` | The members of the conversation when the event happened, with their kind and role. |
| `correlation` | `correlation_id`, with the optional `turn_id` and `trigger_message_id` of an agent turn. |
| `config_version` | The configuration version in force. |
| `policy_version` | The policy version in force, for agent actions. |
| `day`, `shard`, `seq` | The place in the chain. `seq` starts at 1 each day and shard. |
| `prev_hash`, `hash` | The chain links, as 64 lowercase hex digits. |
| `payload` | The fields of the kind, in clear text. |
| `sealed` | The payload sealed with the subject's key: `key_id`, `nonce` and `ciphertext`. A record has `payload` or `sealed`, never both. |

Optional fields are left out when they have no value. Timestamps are RFC 3339 in UTC with microseconds, such as `2026-12-20T09:30:00.123456Z`.

A reader refuses a line that repeats a key in any object, at any depth. It refuses an unknown key, or a `null` that the writer leaves out. It also refuses a line that has both `payload` and `sealed`, or neither.

### Payload rules

- An attachment has `sha256` only with `attachments: hash` or `bytes`. With `bytes` it also has `object`, the archive copy. With `metadata` it has neither. This holds for files as for images.
- An attachment has a `name`, the cleaned file name, which is empty for an image. The name is kept under every `content` and `attachments` setting, including `content: metadata`. A file has `kind: file`, and `scan_state` when it was scanned: `pending`, `clean` or `quarantined`. An image has neither field, so lines from before files read the same.
- `attachment.scanned` records the verdict of a content scan: its `attachment_id` and `scan_state`, `clean` or `quarantined`. The server is the actor. It is recorded for a file of a message that the trail recorded, and only while the family `attachments` is included. A file that was never scanned has no such record. A quarantined file keeps the copy that `attachments: bytes` made of it.
- A card answer in `message.sent` has `answer`, with `card_message_id` and the chosen `option_ids` in their order.
- `attachment.accessed` records who read an attachment. The actor is the reader.
- `agent.action` has an `action_id`. When the action was held, `held_action.decided` carries the same `action_id`.
- `audit.access` has an `action`: `export`, `load`, `query`, `status`, `rebuild_ledger` or `erase`. Its optional `filter` has the days and, optionally, a `conversation_id` and an `actor` with an `id` and a `mode`: `author`, `member` or `both`. A status read has no filter. A load queues one record with the action `load` and its filter, before the first day is loaded. It may add `records`, `target` and, for an export, an `export_id` (the same on its two records).
- Agent metadata uses labels, not free text. This covers tools, methods, connections, statuses, reasons, error codes and versions.
- A label is at most 128 ASCII letters, digits and `. _ - / : +` or `@`. It must not look like a secret.
- `mcp.call` has a `status` of `ok`, `error`, `timed_out` or `cancelled`. It may add the JSON-RPC `error_code`.
- Error messages are free text, so the trail never keeps them.

### Record kinds

| Family | Kinds |
| --- | --- |
| `messages` | `message.sent`, `message.backfilled` |
| `edits` | `message.edited` |
| `deletes` | `message.deleted` |
| `attachments` | `attachment.stored`, `attachment.accessed`, `attachment.scanned` |
| `calls` | `call.ended` |
| `system` | `conversation.created`, `conversation.renamed`, `membership.changed`, `conversation.hidden`, `contact.changed`, `invite.changed`, `policy.changed`, `agent.enrolled`, `account.deleted`, `held_action.decided`, `computer.changed`, `conversation.backfilled` |
| `agentActions` | `agent.turn`, `agent.action`, `mcp.call`, `permission.decided`, `agent.loop_paused`, `agent.actions_dropped` |
| always recorded | `audit.config`, `recording.changed`, `opt_out.changed`, `sink.outage`, `audit.access`, `keys.destroyed`, `archive.unverified`, `outbox.quarantined`, `attachment.copy_failed`, `backfill.started`, `backfill.finished` |

The family decides whether `include` in the settings records a kind. The trail's own kinds are always recorded. `crates/push-audit/tests/fixtures/records.jsonl` pins one line for each kind. It pins an attachment in each of the three modes too.

### Canonical encoding

Records and manifests are hashed in one canonical JSON form. Object keys are sorted, and there is no white space. Numbers are whole numbers, and a record with a float is refused. Bytes are standard base64 with padding.

### Hash chain

Each day and shard has its own chain. A record's `hash` is the SHA-256 of `prev_hash` as 32 bytes, followed by the canonical record without `hash`. The first record of a day links to the hash of the previous day's manifest. The very first day links to 64 zeros.

### Manifests

When a day closes, its manifest lists each archive object with its record count and SHA-256. It also holds the record count of the day, the first and last hash, and `previous`. That is the hash of the previous day's manifest. The manifest's own hash is the SHA-256 of its canonical JSON. A reader refuses a manifest with an unknown key, so its hash covers all of its contents. The hash is over the canonical JSON, not the exact text. Key order and spaces in the stored text do not change it.

### Verification

The verifier takes the expected shard and day range, and the hash the first manifest links to. It walks the days of that shard in order. It reports a missing, changed, unlisted or repeated object, and an unreadable line. It reports a record of another day or shard, a gap and a record out of order. It reports a broken link and a record changed after it was chained. It reports a record count, first hash or last hash that differs from the manifest. It also reports a manifest that does not link to the one before it. It reports a missing, repeated or out-of-range day, and a manifest of another shard. So a record that was edited, deleted, inserted or moved is found.

Links alone cannot show that the last days were dropped and rebuilt. So the verifier also takes an optional anchor. That is the hash of the last manifest of the range, kept where the archive cannot change it. Its `Assurance` states what was proven:

| Result | Meaning |
| --- | --- |
| `Complete` | No problems, and the last manifest matches the anchor. |
| `ConsistentOnly` | No problems, but there was no anchor. A rebuilt end of the archive cannot be ruled out. |
| `Failed` | At least one problem was found. |

### Redaction

Agent action arguments and MCP destinations are checked before they are recorded. A URL with a query string or credentials is refused. So are bearer and basic credentials, web tokens, well-known service tokens, private keys, and assignments to secret names. Values under secret key names are replaced with `[redacted]`. An entry whose key looks like a secret is dropped. Each URL in a text is checked on its own, from its scheme to the next URL. So a bracketed IPv6 host or a list of URLs does not hide a query string or credentials. Floats in arguments are recorded as text. An MCP destination keeps only its host and port. Message bodies are not redacted, because the trail must keep what was sent.

## Residual risks

These risks remain by design. Read them before you rely on the trail as evidence.

- **The outbox is visible to the chat database's administrators.** A record waits there for seconds, or for the length of an outage. Anyone who can change `messaging.audit_outbox` as the owner can change or drop a record before it is chained. The trail starts at the chain.
- **Whoever holds the locked container's rights can still destroy it.** The lock stops a change of an object. It does not stop the deletion of the storage account, a subscription, or the key. Keep the rights to do so apart from operators of the application.
- **A time-based lock can only be extended.** A locked policy that is too short for a new `retention.days` cannot be shortened or repaired. A wrong, long value cannot be undone either.
- **Forwarded copies are not immutable.** A SIEM holds plain lines, and neither retention nor `cryptoShred` reaches them. A sink may lose lines when it is slow or down, and the trail does not record that.
- **Expiry is logical with `erasure: none`.** The lock keeps every record for the longer period. A shorter `deletedAccountDays` only limits exports and the hot store.
- **The bundled PostgreSQL has one superuser.** It can read everything, and can change the outbox. Use an external server for production.
- **Clock skew.** Day boundaries, the lock probe and the sink queues use the clock of each pod. Five minutes of skew are allowed for the lock. More can refuse a start or make a record land on the neighbouring day.
- **Backfill claims little.** A backfilled message has no earlier witness. Its `stored_sent_at` is what the chat database says, and a message that was edited or deleted before shows only its last state.
- **The agent bridge reports what it reports.** The server cannot check it. See "Agent actions".
- **push-audit holds every key it needs.** It can unwrap the data key of each attachment, and with `cryptoShred` the key of each account. A compromised pod can read what it can reach.
- **A flood of failed sign-ins can lock the admin listener.** The limiter remembers 10 000 addresses, each for one minute. While live entries fill it, an address it does not know is refused with `429 too_many_failures`, even with a right token. That includes the operator. It clears when the minute is over, or when the pod restarts. Each replica counts alone. Keep the listener on a private network, so that only trusted addresses can reach it.
- **Azure is the only checked cloud.** The stand-in server of the tests cannot prove Azure's WORM storage. Rehearse the lock once against a real container with `deploy/minikube/audit-rehearsal.ps1`.

## What is not built

- Parquet as an archive format. It is planned, and the settings refuse it. It needs a large new dependency and an owner decision.
- A seed of member lists from days before a query's range.
- The owner route that opts an agent out: auth-svc and the SDK's owner calls. It waits for the agent owner changes in auth-svc.
- The admin listener shares its token check with auth-svc's admin API once `push_credentials::TokenDigests` replaces the copy there.
- A GCS archive sink, deferred because only Azure is used for now. It would check that the bucket's retention policy is locked and long enough. It would also check each object generation's retention and read by generation. Until then push-audit refuses a GCS archive at start.
- Expiry of the hot rows of a loaded day. A day loaded back from the archive brings back the plain lines of an account whose retention is over, until the keeper drops the loan. The retention loop deletes them at its next pass.
