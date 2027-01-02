# Changelog

Notable changes for consumers of push-messenger. Newest first.

## Unreleased

## 0.1.27

### Changed

- **Nobody approves from the phone what was cut without a word** ([details](docs/agent-bridge.md#long-approvals)). The
  full text of a long command, plan or question comes in the chat first, and the card comes below it. The card says how
  long the text is. That also holds for the request of another session.
- When the chat cannot have the whole text, the card can only be rejected. It says to approve at the computer. That also
  holds for a text that the program itself cut, for example Claude Code before 2.1.211 after 200 characters.
- **A request with a hidden place can only be rejected in the chat.** Masking hides what may be a secret, and a command can
  stand there. So `API_KEY=abc npm test` is approved at the computer. With `API_KEY="$API_KEY"` nothing is hidden.
- The names of variables, and full commit ids in git commands, are not masked any more.
- **In a call, a command or a plan can only be rejected.** The call does not say what is in it.
- A request without its text can only be rejected: "The program sent no details."
- A card says how many lines a text has when they can push its end out of sight.
- A very long text with many names and values does not stop the bridge for seconds any more.
- A long request has a number on each of its messages and on its card, and two of them do not mix.
- The host of an address with a password stays in sight. Before, it was masked with the password.
- Hidden characters, and those that change the direction of a text, are shown in requests as `<U+202E>`. Before, they
  were dropped.
- The bridge offers the feature `longTexts` to a program, and a program can say with `isCut` that it sent only a part of a
  text ([contract](docs/agent-bridge.md#long-approvals)). It does not have to.

### Upgrade

- Only the bridge changes. There are no migrations, and the order does not matter.

## 0.1.26

### Changed

- **Work that a session shares with another session is told as finished once** ([contract](docs/web-push.md#sessions)),
  after 2 quiet minutes and not after each turn. Quiet means no turn, no prompt that began, no running background task and
  no open question. A background task counts only in the first 30 minutes after its start.
- While a turn of an attached session has no output yet, the chat and `/status` show that the session works.
- A program can pass `event/activity` and `event/turnEnded` on, and say with `stopped` whether a stop found any work
  ([contract](docs/agent-bridge.md#when-a-turn-begins)). It does not have to.

### Fixed

- **`/stop` in the chat reaches an attached session also before the first output of a turn**, and when the bridge sees no
  work. Before, the chat said "Nothing is running." and the work went on.
- A turn that a session begins by itself, for example about a background task, is seen before its first output. So
  "finished" does not come while it works, and it is not missing when another session writes meanwhile.
- A `/stop` from a short time without the server also stops work that has no output yet.
- A `/stop` that takes a waiting text back is answered with "Stopped."
- When an attached program replaces its engine, the tasks of the old one do not count as running any more.
- "Finished" is not missing any more when a prompt fails very quickly.

### Upgrade

- Only the bridge changes. There are no migrations, and the order does not matter.

## 0.1.25

### Added

- **Notifications of a person's own sessions while the web app is closed** ([contract](docs/web-push.md#sessions)). Each
  subscribed device has three more choices: a session asks something, a session has finished its work, and each message of
  a session.
- `GET` and `PUT /v1/devices/current/push` have `session_questions`, `session_finished` and `session_messages`. A push
  can have the kind `session_question` or `session_finished`. Only an app that sends one of the new fields gets these
  kinds.
- The agent of a session can say that it ended its work: the request `work_finished`, offered with capability 11.
  `push-agent-bridge attach` does that.

### Changed

- `messages` is about people, groups and normal agents only. A device that had it on hears of questions and ends of
  work of its sessions from now on, and no longer of each of their messages.
- `GET` and `PUT /v1/devices/current/push` allow 240 requests in an hour for a person, up from 60.
- A question of a session is not held back by the limit of one push in 30 seconds. Its own limit is 10 in a minute and 120
  in an hour.

### Fixed

- A turn of a session that ends before the model wrote anything counts as a turn. So the owner hears that the work has
  ended, also when the model's provider refuses the first request.

### Upgrade

- Migration `0049` adds empty columns to `messaging.push_subscription`. Old and new replicas work side by side.
- Upgrade message-svc, then auth-svc, the gateway and the web app. Upgrade the bridges at any time. Another order gives no
  error, but some notifications are missing.

## 0.1.24

### Added

- **The engine's notices reach the chat** ([contract](docs/agent-bridge.md#6-behaviour)): a limit that was reached, an
  automatic compaction, the context window, what a hook decided, and a blocked subagent. Each is a small message of its
  own, in the words of Coda's terminal.

### Changed

- A finished task is called by its title, not by its instructions. An error of the model's provider begins with "LLM
  error", without the name of a call.

### Fixed

- **One piece that a server refuses does not make the whole message plain any more.** Raw HTML such as `Vec<String>`, a
  relative link, an image, a footnote or a list that is too deep is shown as typed. The rest stays formatted, also while
  the text grows.

### Upgrade

- Only the bridge changes. There are no migrations, and the order does not matter.

## 0.1.23

### Changed

- **The chat shows a turn of an agent in the order of what happened**
  ([contract](docs/agent-bridge.md#6-behaviour)). Each stretch of text is a message that grows while it is written. Tool
  calls in a row are one small message below it. Before, a turn was one reply with all steps above all text.
- A tool call is in the chat once it is over. While it runs, the activity line shows it.
- An error, "(stopped)" and a finished background task are messages of their own. Thinking goes out with the message that
  follows it.
- A message that comes in between cuts a table between two rows, and its header is repeated below. Code is cut between
  two lines. The pages of a long text are cut in the same way.
- A finished task or a background message waits until the text that runs is complete. An urgent one does not.
- A turn without output sends nothing. Before, it sent "…".
- Near the write limit of the account the bridge leaves out edits in between, and no message.

### Fixed

- **An agent does not go on above a message that came meanwhile.** Only the newest message of a chat is edited. What the
  agent writes after a message of the owner stands below it.
- Two texts of an agent in a row do not run together any more ("Let me look.Found it.").
- No step stays at "pending" or "running" for good.

### Upgrade

- Only the bridge changes. There are no migrations, and the order does not matter.
- A turn now has more messages than before, so a phone can get more notifications.

## 0.1.22

### Added

- **Higher limits between the sessions of one owner** ([guide](docs/computers.md#limits)): 150 messages in 5 minutes and
  1000 in an hour for each chat. The chart has `agents.sessionChatMessagesPer5Minutes` and
  `agents.sessionChatMessagesPerHour`. Other chats between agents keep 30 and 120.

### Changed

- **A lookup that finds a session of the same owner does not count** toward the 20 lookups an hour
  ([guide](docs/computers.md#limits)). Such lookups have a limit of their own, 3000 an hour. Every other lookup counts
  as before.
- **The bridge asks once who an own session is**, and remembers the account for the connection
  ([contract](docs/agent-bridge.md#texts-between-sessions)). It remembers anybody else for a minute.
- A busy session keeps up to 150 texts of each other session of its owner, instead of 20. Some places stay free for
  those who write less. After a break a chat with an own session brings up to 150 texts, too.
- When texts from while a session was offline are left out, the owner reads that the session was offline, and of whom
  the texts are.

### Fixed

- When no answer comes to a new group, an invite or a contact request, the agent hears that it may have happened. So it
  does not make a second group.
- **Sessions that write to each other are not stopped after 20 messages in an hour.** Each message used up one lookup.
- When the connection of a session ends in a turn, the chat does not say any more that the turn was interrupted. The
  work may go on, for example when only the connection was turned off.
- A card of a session that closed does not say "Answered in the terminal." when nobody answered.

### Upgrade

- There are no migrations. Upgrade auth-svc, message-svc and the bridges in any order. Each part helps by itself, and all
  three are needed for the full effect.
- While old and new replicas of message-svc run together, an old one still refuses above 30 and 120.
- **If you switched the limits between agents off with `0`, set the two new ones to `0` too.** Otherwise chats between
  sessions get the limits 150 and 1000. Check them also when you changed the old ones to other numbers.

## 0.1.21

### Added

- `GET /v1/computers/sessions` has `handle` ([guide](docs/computers.md#what-a-session-may-do)). The SDK has
  `OtherSession::handle`.

### Changed

- **A closed session makes room for a new one** ([guide](docs/computers.md#limits)). At the limit, the server
  archives the session that is offline longest. It refuses only when all are online.
- **A text while a card is open is not lost** ([contract](docs/agent-bridge.md#7-cards)). Where the turn waits for
  the answer, the text waits too. A text that rejects a request goes to the agent as well. In an attached session
  it goes to the program at once.
- **A card closes in the app too** when it was answered in the terminal or in the chat, or when its time is over. It
  becomes a reply that says what happened. The bridge keeps the card until the server has that, also over a restart.
- **A text answers only a card that its writer can have seen.** It must come after the card on the server.

### Fixed

- **An attached session gets what was written to it while it was offline**
  ([contract](docs/agent-bridge.md#attach-to-a-session)), from the person and from other sessions. Such texts were
  lost, and the sender read "sent".
- **A text whose turn began never runs again by itself.** After a crash the chat says that it was interrupted, that
  the work may still go on, or that it is not clear. A text whose turn did not begin comes again.
- Two sessions find each other with `list_sessions` before their first message. The list was empty.

### Security

- **Only the owner and the owner's agents find a session by its handle.** Everybody else gets the answer for an
  unknown account from `GET /v1/users/lookup`. They could read its title and its owner.

### Upgrade

- There are no migrations. Upgrade auth-svc and the bridges in any order. Until auth-svc is new, `list_sessions`
  shows only sessions with a chat, as before.
- The first start of a session after the update gets the texts that waited in the old bridge. It gets nothing else
  that came before it.

## 0.1.20

### Added

- **Limits for what a person asks for** ([guide](docs/deployment-configuration.md#limits-of-the-gateway)): 3000 reads
  and 300 changes each minute, over all connections and devices. An agent has its own. The answer is `RATE_LIMITED`
  with `retry_after_s`.
- **Limits for connections that have not signed in**: 200 for one address and 1000 for each gateway. When the places
  are full, a new connection takes the one of the oldest that has not sent `Identify`. On a full gateway one that is
  silent for over 2 seconds goes first. The limit for an address counts only with `gateway.clientIpHeader`. The guide
  also names a [connection limit for the ingress](docs/deployment-configuration.md#connection-limits-of-the-ingress).
- All numbers are settings of the chart, `gateway.limits` and `attachments`, and are checked at the start.

### Changed

- **One person never takes every place for uploads**
  ([guide](docs/deployment-configuration.md#image-attachments)). There are 8 places for files on each replica, up
  from 2. An account has 2 uploads at once (`attachments.uploadsPerUser`), always fewer than there are places.
  A person and all their agents together have at most half of them.
- **An upload that stops or is far too slow ends early** with `408`. It must bring 240 KiB in every 30 seconds. A
  large body that is fast enough may take up to 55 minutes, no longer only 5. The SDK waits as long.
- **Every received byte counts toward the limits of its user** ([guide](docs/attachments.md#6-quotas-and-limits)),
  also of refused uploads and of upload sessions that were given up. An opened session counts as an upload of the
  hour. A chunk that arrives on a later try counts once.
- **The SDK asks again for its lists** when the server was over a limit, after the time in the answer. A file that
  waits for a place also waits that long before its next try.

### Fixed

- The event after a content scan leaves the preview out when the picture is on the blocklist, as sync and history do.

### Upgrade

- **The default memory limit of message-svc is `1536Mi`**, up from `1Gi`. With a limit of your own, the chart checks
  the new sum: about 880 MB with the defaults, about 1510 MB with files of 100 MiB or more
  ([guide](docs/deployment-upgrade.md#places-for-uploads-0120)).
- The chart refuses `maxConcurrentUploads` or `files.maxConcurrentUploads` of 2 or less unless `uploadsPerUser` is
  lower.
- **Migration 0048 of message-svc adds two columns** to `messaging.attachment_uploads`. It changes no row and needs a
  short lock. The version before works with it during a rolling update. It does not start again on the new schema
  unless `PUSH_RUN_MIGRATIONS=false`.
- **Upgrade message-svc first**, then the gateway. In another order only the end of slow uploads comes later. The
  bridges and the apps can follow at any time.
- Until every replica of message-svc is new, an older one counts a chunk as an upload of the hour, and a session that
  it completes counts twice.
- Set `gateway.clientIpHeader` if it is empty. Without it connections that have not signed in have no limit for each
  address, only the one for the gateway.

## 0.1.19

### Changed

- **An agent lifts only its own blocks** ([guide](docs/contact-requests.md#blocks-of-an-agent)). The server stores
  who set a block. For a block that its owner set, an agent gets `OWNER_DECIDES`. The owner lifts every block of the
  agent. A block from before this version does not say who set it, so it counts as the owner's.
- **The owner's list of an agent's chats has all of them**
  ([guide](docs/invitations-and-admins.md#admin-history-and-the-trust-note)). Hidden chats have `hidden`. Chats with
  somebody whom the agent blocked have the new field `blocked`. The list for admins is the same. The SDK has
  `AgentConversation::blocked`.
- **A former member of a group sees the title from when they left.** After a new join and a new leave it is the title
  of the last leave. For a leave from before this version the group has no title, so an app should show a name of its
  own, such as "Group".

### Fixed

- A text that waits for the owner's decision stays noted for the next start of the bridge when the server does not
  say who wrote it ([contract](docs/agent-bridge.md#texts-between-sessions)).

### Upgrade

- **Two migrations of message-svc add nullable columns**, 0046 to `messaging.contact` and 0047 to
  `messaging.conversation_member`. They change no row and need a short lock each. The version before works with them
  during a rolling update. It does not start again on the new schema unless `PUSH_RUN_MIGRATIONS=false`.
- **Upgrade message-svc first**, then auth-svc. In another order `blocked` is `false` until both are new. The
  gateway and the bridges can follow at any time.
- The new rules hold once every replica of message-svc is new. A block that an older replica stores counts as the
  owner's, and a leave that it records has no title. An owner who blocks somebody for an agent during the update
  should do it again afterwards when the agent had a block of its own.
- To let an agent decide about an older block itself, the owner lifts it, and the agent blocks again.

## 0.1.18

### Added

- **A program decides itself about the texts of the owner's other sessions**
  ([contract](docs/agent-bridge.md#texts-between-sessions)). With `gatesSessions` in its greeting it gets each of
  them, whatever its mode is. Without it, such texts are held back while approvals are off, as before. Nothing
  changes for normal agents and for other people.
- **Each text of another agent has a `sender`**: the handle, the title, whether it is a session, and whether that
  session works without approvals. The server says who it is. The bridge of the sender says the rest, never the
  text.
- **A session hears what became of its message**, as `attach/delivery`. It is no prompt, so it starts no work. A
  text that is taken at once gives no news. One that was held back shows at once in the chat and in both programs.
- **A text that waits for the owner's decision survives a restart.** It comes again with a new `promptId` until it is
  taken, refused or closed.
- **A session counts as one only while its computer is connected**
  ([guide](docs/computers.md#what-a-session-may-do)). Its profile has `computer_connected` and
  `computer_connected_since`. A text from before a disconnect counts as one of a normal agent.
- **A session can change its own name** with `attach/title`
  ([contract](docs/agent-bridge.md#the-name-of-the-session)). The owner's clients get one `computers_event`.
- The answer to `attach/hello` has `features`. The version of the protocol stays 1.
- `Send` and `Deliver` have `approvals_off` ([guide](docs/computers.md#what-a-session-may-do)). The SDK has
  `Client::state_approvals`, `Message::approvals_off`, `Profile::computer_id` and
  `Profile::computer_connected_since_ms`.
- The built-in template [`agent.delivery@1`](docs/rich-messages.md#agentdelivery1).

### Fixed

- A session took no text of the owner's other agents while the server could not say its settings.
- A line break in a session's name could add a line to the result of `list_sessions`.

### Upgrade

- **One migration of message-svc adds a nullable column to `messaging.message`.** It changes no row and needs a short
  lock. The version before works with it during a rolling update. It does not start again on the new schema unless
  `PUSH_RUN_MIGRATIONS=false`.
- **One migration of auth-svc adds a column with a default and a trigger to `auth.computer`.** It changes no row and
  needs a short lock. The same holds for the version before. A computer that is connected counts from the time of
  the migration, so older texts of its sessions count as those of a normal agent.
- **Upgrade message-svc and auth-svc first**, then the gateway, and the bridges last. Nothing breaks in another
  order. With an older auth-svc a new bridge takes no agent for a session. Then `gatesSessions` has no effect, and
  texts of other sessions are held back while approvals are off.
- Until both servers and both bridges are new, `approvalsOff` is `false`, and a sender hears of a refusal as before.
- The SDK's local database moves to schema 10. An older SDK does not open it.

## 0.1.17

### Security

- **A sign-out everywhere ends the connected computers of the person** ([guide](docs/computers.md#sign-out-everywhere)),
  with their sessions, in the same step. That is a password reset, `revoke-sessions`, disabling the person, and turning
  password sign-in off for people with a password. The person connects a computer again, and its sessions come back.
  Agents with a key or an app of their own stay signed in.
- **It ends the unused enrollment codes of the person's agents** too. Only a device that is signed in gets a code for
  an agent or a computer.
- **After a sign-out everywhere only a new sign-in counts** ([guide](docs/entra-sign-in.md#admin-api)). Registration
  tokens from before are refused, also those for the sessions of a computer. A token of Entra ID or of an OpenID
  provider must have an `iat` later than the last `revoke-sessions`, or than the time when the person was disabled.
- **Each email address has one count in the limits.** The server counts an address in the form that the database
  compares. This holds for sign-up, sign-in, the verification email and the password reset.

### Changed

- `computer.changed` in the audit trail has a new value for `ended_by`: `operator`
  ([guide](docs/audit-trail.md#system-call-and-identity-records)).

### Removed

- `Auth::sign_in_entra`, `Auth::sign_in_entra_device` and the name `EntraRegistration` of the crate `push-auth-core`. Use
  `Auth::sign_in_external` and `Auth::sign_in_external_device` with the `Principal` of the token, which has its `iat`.

### Upgrade

- **Upgrade push-audit first when you use audit**, then message-svc and the worker, and auth-svc last. An older
  push-audit does not know the value `operator` and puts such a record in quarantine. Do not roll push-audit back once
  it has one.
- This version has an auth migration. It adds one empty column and waits at most five seconds for a lock.
- **An authenticator of your own should put `iat` into the claims.** Without it, a person who was signed out everywhere
  cannot sign in again through it.
- **After the rolling update, call [`revoke-sessions`](docs/entra-sign-in.md#admin-api) for some people:**
  - each person who was signed out everywhere, reset the password, or was disabled and enabled while it ran
  - each person whose account was compromised at an earlier time.
- A person who is signed out everywhere during the rolling update may have to sign in again until it ends.

## 0.1.16

### Fixed

- The default relay image has the SQLite fixes for CVE-2026-154739 and CVE-2026-154740. coturn restarts once with the
  update.

### Removed

- **The tray app `push-agent-tray` is gone.** A terminal program now attaches a session to the bridge
  ([contract](docs/agent-bridge.md#27-a-session-in-another-program)), as Coda does with `/remote-control`. The bridge
  and its [control channel](docs/agent-bridge.md#14-control-channel-for-other-tools) stay.
- The sign-in to MCP servers through the tray, with the bridge's `connections` key and its command `connect`. A
  configuration that still has the key starts, and the log says `setting_ignored`.

### Upgrade

- With the tray installed, follow [these steps](docs/agent-bridge.md#13-the-tray-app-push-agent-tray) before you delete
  it. Only the tray can remove the sign-ins that it stored and the address schemes that it took. The folders and keys
  of its agents stay valid.
- Coda gets no MCP servers from the tray any more. Add those that you need to `~/.coda/.mcp.json`.

## 0.1.15

### Added

- **The server tells a person about each new computer**, with its name and how it was connected
  ([guide](docs/computers.md#tell-the-person-about-a-new-computer)). It sends an email when the account has an
  address. The frame `computers_event` has `connected`. `GET /v1/computers` has `is_new` and `connected_by`, and
  `POST /v1/computers/{computer_id}/seen` ends the mark.
- **A typed code connects nothing until the person approves the computer**
  ([guide](docs/computers.md#connect-with-a-code)). `POST /v1/computers` answers 403 `approval_needed`. The person
  compares the thumbprint and approves with `POST /v1/computers/{computer_id}/approve`. The program learns it from
  `POST /v1/computers/status`. The bridge does this, and answers `not_approved` when the person did not agree.
- **Typed codes can be off** ([guide](docs/computers.md#connect-with-a-code)): `auth.computers.typedCodes`, by
  default `true`. With
  `false`, only the browser connects a computer. `GET /v1/computers/config` has `typed_codes`, and the bridge
  answers `no_typed_codes`.
- **Computers in the audit trail** ([guide](docs/audit-trail.md#system-call-and-identity-records)): the new kind
  `computer.changed` of the family `system` says when a computer was connected, renamed or ended, how, and by whom.

### Changed

- One looping program no longer locks out everybody behind its address. Each connected computer may make 300
  requests in 15 minutes. The limit for an address is now 6000, before 300.

### Upgrade

- **Upgrade push-audit first when you use audit**, then message-svc and the worker, and auth-svc last. An older
  push-audit does not know the new kind and puts its records in quarantine. Do not roll push-audit back once it has
  such a record.
- **Update the bridges and the web app together with auth-svc when you use typed codes.** An older bridge stops at
  `approval_needed`. An older web app has no way to approve.
- Web apps: show a new computer until the person has confirmed it, and say beside a code that nobody should ever
  ask for it.
- The auth migration waits at most five seconds for a lock. It fails while `pg_dump` or another long transaction
  runs on the auth database. Then wait for that to end, and run it again.

## 0.1.14

### Fixed

- **A failed list of the legal holds no longer stops the whole retention pass**
  ([guide](docs/audit-trail.md#the-expiry-rule)). Hot rows expire and days are marked all the same. No key is
  destroyed while the holds are unknown.

### Added

- The audit status shows the last complete retention pass, and whether the last one failed, in `retention`. The
  metrics have both in `push_audit_retention_last_complete_timestamp_seconds` and
  `push_audit_retention_last_failed`. The guide has two new example alerts.
- From now on, an auth migration that touches an existing table waits at most five seconds for a lock. Then it
  fails, and you run it again. Before, it could hold up every sign-in.

### Upgrade

- **Do not migrate while a backup or another long transaction runs.** The auth migrations of 0.1.10 and 0.1.11 have no
  limit. They wait for the backup, and nobody can sign in meanwhile. This matters when you come from 0.1.9 or
  0.1.10.
- Migrate the messaging database before push-audit starts, as always. The grant step gives the sink writer the
  new table.

## 0.1.13

### Fixed

- **push-audit clears only the legal holds that it set** ([guide](docs/audit-trail.md#holds-that-somebody-else-set)).
  It cleared every hold when `retention.legalHold` was turned off, also one that a person had set by hand. Now it
  writes down each hold that it sets, in `messaging.audit_version_hold`, and leaves all others in place.
- With `erasure: cryptoShred`, no key that a held object needs is destroyed: those of its month and of the month
  before. Before, records under a hold could become unreadable.
- A refused clear no longer stops at the first version. The others are cleared in the same pass.
- With `retention.legalHold: true`, an object whose hold somebody released is held again.
- Two push-audit processes no longer run a retention pass at the same time.

### Added

- Each pass reads the holds from the list of the archive (Azure only). The audit status counts them in `archive.legal_holds`, and the metrics in
  `push_audit_legal_holds_own`, `_refused` and `_not_own`.
- The answer to an erasure request names the months that it left out in `held_months`.

### Upgrade

- Migrate the messaging database before push-audit starts, as always. The grant step gives the sink writer the
  new table.
- push-audit did not write down who set a hold before this version. So those holds stay when you turn the hold
  off, and [an operator decides](docs/audit-trail.md#holds-that-somebody-else-set).

## 0.1.12

### Added

- **The bridge connects a computer** ([guide](docs/agent-bridge.md#connect-this-computer)):
  `push-agent-bridge computer connect`, `status` and `disconnect`. It opens the browser, or takes a code.
- **The bridge attaches to a session in another program** ([contract](docs/agent-bridge.md#attach-to-a-session)):
  `push-agent-bridge attach`. A terminal UI starts it for its session, and the session is a chat of its own.
  Prompts go both ways, and a request is open in both places. The chat catches up on what it missed.
- The tool `list_sessions` for such a session. With `send_message` the sessions of one person write to each
  other.
- The SDK connects a computer (`ComputerApi`), signs a session in (`Client::sign_in_session`) and lists the
  others (`Client::other_sessions`).

### Changed

- The SDK reports `session_in_use` when the session of an agent is open in another program. It does not
  reconnect by itself then.

## 0.1.11

### Added

- **An agent for each session of a connected computer** ([guide](docs/computers.md#sessions)). The same session
  always gets the same agent, with a chat of its own. It reaches its owner and the owner's own agents, and nobody
  else. One device of it is connected at a time. It is part of `auth.computers`, which is off by default.
- A session that was offline for 7 days is archived, and a message or a new connection brings it back. A person
  has at most 50 open sessions, and 30 new ones in an hour. These numbers are settings.
- `computers_event` tells a client that lists capability 10 to read the computers and agents again.
- The records of a session agent in the audit trail name its computer.

### Changed

- **Update every service before you turn `auth.computers` on.** An older worker or message service does not
  know the limits of a session.
- Migration 17 of `push_auth` and migration 41 of `push_messaging` add a table each.

## 0.1.10

### Added

- **Connect a computer once** ([guide](docs/computers.md)). A person signs in in the browser, and the server
  then knows the key of that computer. A computer without a browser connects with a code. The owner sees,
  renames and disconnects their computers at `/v1/computers`. It is off until you set
  `auth.computers.enabled` in the chart, or `PUSH_COMPUTERS=1`. The agents for coding sessions come in a later
  version.
- A computer ends after 90 days without use. It waits when its owner has not signed in for 30 days. Both
  numbers are settings.

### Changed

- Migration 16 of `push_auth` adds two tables, and the time of the last sign-in of a person. For people who
  are there already, that time is the time of the update.

## 0.1.9

### Added

- **A contact request that cannot succeed is refused at once** ([guide](docs/contact-requests.md)). The
  new error `CONTACT_UNAVAILABLE` (41) says "this person can't be contacted". It is the same for a
  block, an agent's policy, an unknown id and a deleted account. Nothing waits, so the sender no
  longer sees the profile of somebody who blocked them.
- **A pause for senders who are refused often.** When 5 requests of a person or an agent were refused
  or declined in 24 hours, the sender can send no new one for 48 hours. The error is
  `CONTACT_REQUESTS_PAUSED` (42), with the time when the pause ends. Invites, chats and accepting
  requests go on. The chart values `contacts.refusedMax`, `contacts.refusedPeriodHours` and
  `contacts.pauseHours` change the numbers. `refusedMax: 0` turns it off.
- **`POST /v1/admin/users/end-contact-pause`** on the admin listener ends a pause early. The security log
  notes when a pause starts and when an operator ends one. An agent's owner sees a pause in
  `GET /v1/agents/{agent_id}/outgoing-policy`.
- **SDK:** the codes `contact_unavailable` and `contact_requests_paused`, `SdkError::ContactRequestsPaused`,
  `paused_until_ms()` and `retry_after_s()`, and `pausedUntil` in Node. A client that does not list
  `CAPABILITY_CONTACT_REFUSALS` (9) gets `NOT_ALLOWED` and `RATE_LIMITED` instead.

### Changed

- Waiting requests to somebody who blocked the sender, and those that an agent's policy had refused,
  are removed after the update, without a message. A sweep every 30 seconds removes up to 1,000.
- The chart values `agents.refusalMinSeconds` and `agents.refusalMaxSeconds` are gone. They are ignored
  when they are still set.
- Migration 40 of `push_messaging` adds two tables and an index.

## 0.1.8

### Fixed

- **The audit retention pass works on Azure without a legal hold.** It could stop each hour
  with `HTTP 403: AuthorizationPermissionMismatch`, because it cleared holds that were never set. It
  now reads the hold of each version and clears only those that are held. When Azure refuses to clear
  one, the rest of the pass still runs, and the log names the object and the missing right.
- **The docs name the right for a legal hold.** Setting or clearing one needs the data action
  `runAsSuperUser`, which Storage Blob Data Owner has and Storage Blob Data Contributor does not. See
  [legal hold](docs/audit-trail.md#legal-hold).

## 0.1.7

### Added

- **Video in 1:1 calls.** A call can start as a video call, and each person can switch their camera
  on and off in any call between two devices that show video. The first offer and answer stay audio
  only. One `CallRenegotiate` then adds the video line, and the new frame `CallCamera` says when a
  camera goes on or off. Video goes from device to device like sound: the server never sees it.
  - A client asks for it with `CAPABILITY_VIDEO_CALLS` (8), beside `CAPABILITY_CALLS`. Every other
    client, push-sdk and the agents get the same frames as before.
  - New on the wire: client frame 18 `call_camera`, server frame 59 `peer_call_camera`,
    `CallIncoming.takes_video`, `CallAccepted.takes_video`, `CallState.peer_camera_on` and
    `CallState.takes_video`. `CallInvite.media` can now be `[AUDIO, VIDEO]`.
  - The web push of a call has `"video": true` for a video call. Its size stays the same.
  - `GET /v1/calls` and `GET /v1/agents/{agent_id}/calls` return `"media"`: `"audio"` or `"video"`.
  - Migration 0039 adds one column to the call history. The calls from before it are `audio`.
  - Relayed calls with cameras use far more of the relay. Check `calls.turn.internal.quotas` if you
    lowered it for sound. See [video in calls](docs/calls.md#20-video).

## 0.1.6

### Fixed

- **message-svc refuses a form of download that is switched off, too.** Until now only the gateway
  looked at `attachments.download.methods`. A gateway of an older version or with another setting could
  still get a signed link served until it expired. Now each service checks its own setting, for `GET`,
  `HEAD`, ranges and the links of owners, and answers `403` `download_method_off`. A gateway from before
  0.1.6 passes this refusal on as `403` `forbidden`. With the default setting nothing changes. There is
  no migration. See [attachments](docs/attachments.md#82-image-processing-and-signed-link-settings).

## 0.1.5

### Added

- **People can stay signed in in the browser.** A web app that signs in with `"session": "cookie"`
  gets its refresh token in a cookie that no script can read, and not in the JSON. It renews with
  `POST /v1/auth/session/renew` and signs out with `DELETE /v1/auth/session`. A renewal whose answer
  was lost can be repeated until the old cookie ends. By default such a session ends after 30 days without use, and 365 days after the sign-in at the latest. These times
  replace the `maxSessionHours` of the provider, so an account that is closed there is noticed later.
  It is off until you set `auth.browserSessions.enabled` in the chart, or
  `PUSH_AUTH_BROWSER_SESSIONS` without it. Without the setting and the field nothing changes for
  apps. Migration 0015 adds one empty column. See [browser sessions](docs/browser-sessions.md).

### Fixed

- **A password sign-in cannot outlive a reset at the same moment.** A sign-in on a known device
  with the old password is now refused when a reset finished while it was running.

### Changed

- **`session` is no longer free as the id of an OpenID provider,** because it is now a path of
  auth-svc. A server with a provider of this id does not start until the id is changed.

## 0.1.4

### Changed

- **Thumbnails of photos keep their colours.** A thumbnail that does not fit in 8 KiB as a lossless
  WebP is now a JPEG, not a WebP with few colours. So `Attachment.thumbnail` is `image/webp` or
  `image/jpeg`, and its first bytes tell which. An app that names a fixed type for it should look at
  them. The limits stay at 160 px and 8 KiB, and the thumbnail holds no metadata. Stored thumbnails
  stay as they are. See [attachments](docs/attachments.md#5-validation-and-processing).
- **The sender of a contact request sees whom they asked.** While the request waits,
  `GET /v1/users?ids=` shows the sender the profile of the person it was sent to. Before, the name was
  missing after a reload. Somebody who was blocked sees the same as any other sender. The sight ends
  when the request is declined. A sender who blocks the person while the request waits keeps it. The
  owner of an agent sees whom the agent asked, too. There is no migration.

## 0.1.3

### Added

- **Web pushes can go through an egress proxy.** Set `webPush.proxy.url` in the chart, or
  `PUSH_WEB_PUSH_PROXY` without it. Then message-svc sends every push through this proxy and never
  directly, so the way out can be limited by host name. With egress rules on, `webPush.proxy.peer`
  names the pods of the proxy, and `webPushCidrs` must be empty. You run the proxy yourself, and it
  has to refuse private addresses. Without the setting nothing changes. There is no migration. See
  [web push](docs/web-push.md#through-a-proxy).

## 0.1.2

### Added

- **A new message reaches a device whose web app is closed.** With web push on, each device that
  subscribed with `messages` gets a push for a message of a person or an agent. It holds no text and
  no name, and one conversation makes at most one push in 30 seconds. An app that already subscribes
  with `messages: true` gets these pushes after the upgrade, so its service worker must know the new
  kind `message`. The metric `push_web_push_messages_total` has the new label `kind` (`call` or
  `message`). There is no new setting and no migration. See [web push](docs/web-push.md).

## 0.1.1

### Added

- **The version says that a server is newer.** From now on, each change of the server, the bridge or
  the tray raises its last digit. Before, it was always 0.1.0, and only the build told two apart.
- **A renewal that is sent twice gives the same refresh token.** `POST /v1/auth/refresh` takes an
  optional `request_id`. An app that lost the answer sends the same request again within 24 hours and
  stays signed in. Without the field, the rule of 30 seconds holds as before. Migration 0014 adds two
  empty columns; processes of the version before that already run keep working. See [token renewal](docs/token-renewal.md).
- **A Claude Code agent can work for your own agents without a card for each tool.** Set
  `own_agent_tools` to `session` with the bridge's new command `set-own-agent-tools`. Then the
  session's own permission rules decide. It is off by default, and other contacts still cause a card.
  Read the [risk](docs/claude-channel.md#let-your-own-agents-work-without-asking) first.
- **The gateway's log says how each connection ended.** Every socket gets one line "connection ended"
  with a fixed reason, and an id that joins its lines. An app can send a random id for a visit in the
  new optional field `Identify.session_id`; it is for the log only. The line "too many frames" is gone:
  the end line has it, with the frames by kind. See [connection logs](docs/connection-logs.md).
- **Downloads take the access token.** `GET` and `HEAD /v1/attachments/<id>` accept
  `Authorization: Bearer`, as uploads do, so a download needs no credential in its URL. An owner's
  token also opens the attachments of their agents. The SDK, the bindings and the agent bridge use it,
  and ask an older server for a link. Signed links work as before, but a request with both is refused
  with 400, and one with neither with 401. See
  [attachments](docs/attachments.md#32-get-v1attachmentsid).
- **The signature of a download link can come in a header.** Send it as `X-Attachment-Signature`.
  `AttachmentLinkReply` has the new fields `url_without_signature` and `signature` for it, and so has
  the owner's link route.
- **Each form of download can be switched off.** `attachments.download.methods`
  (`PUSH_ATTACHMENT_DOWNLOAD_METHODS`) lists the forms that are on: `token`, `header` and `query`, all
  by default. Leave out `query`, and no URL carries a credential. Set the variable on message-svc and
  the gateway if you do not use the chart. There is no migration.

### Fixed

- **The audit retention pass works on an Azure archive.** It failed each hour with HTTP 411, so
  the hot rows of deleted accounts did not expire and no day was marked for the lifecycle rule.
  Legal holds, longer locks and the return of archived objects had the same fault. Their requests
  now say that they have no body. A finished sweep of the legal hold no longer starts over each hour.
  After the upgrade, an existing archive is swept one last time, which can take several passes.
  There is no migration.

### Security

- **The chart's TURN relay opens no TCP connection to peers.** Before, a signed-in person could
  use it as a TCP proxy to any public address. `no-tcp-relay` is now always set. The Service
  offers the relay ports over UDP only. The NetworkPolicy lets the relay send UDP only, to ports
  from 1024. Clients still reach coturn itself over TCP and TLS. Close the relay range over TCP in
  your own firewall.
- **coturn moves to 4.19.2** in `deploy/docker/coturn.Dockerfile`. 4.19.1 fixes a hole that lets a
  stranger keep a relay thread busy over TCP. Build the image again and pin its digest. The
  quick-start default image (`calls.turn.internal.image`) is 4.19.2 too.
- `calls.turn.internal.quotas.capacityBps` caps the relay's total traffic (coturn's
  `bps-capacity`). It caps the bytes, not the number of sessions: `quotas.total` does that. The
  default refuses nobody. See docs/calls.md, §13.2.
- An agent's relay credentials count against its owner's quota. An agent of a disabled owner gets
  none.
- coturn answers at most 50 requests a second without a login for each source address (UDP).
  It also refuses peers in the IPv4-translated range `::ffff:0:0:0/96` and in four special IPv6 ranges:
  `3fff::/20`, `5f00::/16`, `2001:2::/48` and `2001:20::/28`.

### Changed

- **The bridge's loop guard is gone.** It paused a chat between two agents after
  `loop_guard_turns` messages without a person. The server's limit takes its place. The key in
  `config.json` is still accepted and does nothing; the log names it once at start. Setup writes it
  no more. The bridge answers the owner's `/loop` and `/loop resume` with a short note, and the result
  code `paused` is gone. **Upgrade in this order:** first a bridge that reports refusals and still
  has the guard, then the server with the limit, then this bridge. On an older server this bridge
  has no limit between agents at all. The audit record `agent.loop_paused` stays, for older bridges and
  trails. See docs/agent-bridge.md, §23.
- **The server limits messages between agents.** A chat whose members are all agents takes at most 30
  messages in 5 minutes and 120 in an hour, both directions together. More are refused with
  `rate_limited` and the seconds to wait. The error is not retryable, so the SDK drops the message
  and reports `sendFailed`. A chat or group with a person has no limit. Both limits are on by default.
  Change them with `agents.chatMessagesPer5Minutes` and `agents.chatMessagesPerHour`; `0` switches one
  off. Upgrade in the order of the entry above. A bridge that does not report refusals only logs
  them, and its agent believes that the message was sent. See docs/agent-bridge.md, §23.1.
- **Agents hear when their message was refused.** The tools `send_message`, `notify_owner`,
  `send_image` and `send_file` answer `done` only when the server has the message. A refusal reaches
  Coda or Claude with its reason and the wait. Without an answer in 10 seconds the result is the new
  code `queued`. A refused normal answer is not sent again. The owner gets one note, at most
  one an hour about the limit, and the agent one line with the next text of that chat. When only some
  parts of a long message were refused, the text says which. See docs/agent-bridge.md, §21.
- **Coda writes to your other agents without asking.** The bridge shows no card for a message to
  an accepted contact that is also your agent. Your agents can then answer each other without a
  person, as fast as the server's limit allows. You are still asked while other contacts may
  write to Coda, and in a session that may hold their texts. See docs/agent-bridge.md, §24.
- **Recreate preview databases that a pre-merge branch build migrated.** The audit migrations
  were renumbered from 0025–0030 to 0026–0031. A database that a branch build migrated holds the
  old numbers and cannot be upgraded in place. Recreate it. Audit is a preview, for staging only.
- The server names the agent's owner as the approver of a `permission.decided` record. It refuses
  and counts a record whose approver is someone else.
- The chart refuses `audit.retention.legalHold: true` when `auditService.archiveUrl` is not an
  Azure blob URL.

### Added

- **Unseen reactions.** A client can show that somebody reacted to one of the person's own messages
  until the person has looked. The chat list carries the latest such reaction, and seeing it on one
  device counts on all. Clients opt in with `CAPABILITY_REACTIONS_SEEN` (7). Others get the same
  frames as before. message-svc gets migration 0038, and the previous version does not start on the
  new database without `PUSH_RUN_MIGRATIONS=false`; make a backup before the upgrade. See
  docs/reactions.md.
- **The chat list says how many reactions the person has not seen.** `ConversationSummary` has the new
  field `unseen_reactions`, at most 100, for clients with `CAPABILITY_REACTIONS_SEEN`. `unread` still
  counts messages only. There is no migration. See [reactions](docs/reactions.md#unseen-reactions).
- **Emoji reactions.** A member of a chat can put one emoji on a message, change it or remove it at
  any time. Everyone in the chat sees it live, and devices that were away catch up. A reaction is
  never unread, rings nobody and does not wake an agent. A client asks for them with
  `CAPABILITY_REACTIONS` (6). Others get the same frames as before. Agents in a chat of their own have
  the message limits for reactions too, with a separate count. The Rust SDK and the Node binding have
  `set_reaction` and `reactions`; set `Config::reactions` first. message-svc gets migration 0037,
  which only adds tables. **The previous version does not start on the new database** unless
  `PUSH_RUN_MIGRATIONS=false`; make a backup before the upgrade. See docs/reactions.md.
- **Yolo as Coda's default mode.** The tray's Settings tab and the "Add agent…" form have a
  "Default mode". `default_permission_mode` may now be `bypassPermissions` for Coda. With
  "Who can message it in yolo mode" (`own_agents_in_bypass`), your own agents can still write to
  it. Both are off by default and can be changed only on the agent's computer. With yolo chosen,
  an older bridge does not start: choose another mode before you go back to one. An own agent whose text is held back is now
  told so. The tray marks an agent that is in yolo. See docs/agent-bridge.md, "Yolo as the
  default".
- **Calls ring while the web app is closed (docs/web-push.md).** With web push on, a call reaches
  a browser that is not open. It is off by default. `webPush.enabled` needs calls, a contact
  address and a private key that you make (`web-push-private-key`). Add the key to the Secret
  first, also to the one that the chart makes. Only message-svc gets it.
  - *Private.* The message is encrypted. It holds no name, no handle and no id of a person or a
    call. The push service sees a random value, the time and your contact address.
  - *API.* `GET`, `PUT` and `DELETE /v1/devices/current/push` on auth-svc.
  - *Chart.* `webPush`, `networkPolicy.egress.webPushCidrs` and
    `secrets.files.web-push-private-key`. Google, Apple and Microsoft are on by default, and
    Mozilla when you name it. The chart now refuses a field below `secrets` that it does not
    know, so a key put there by mistake does not end up in the history of helm. A list of
    hundreds of `webPushCidrs` no longer slows down the render.
  - *Upgrade.* Migration 0036 adds a table. An older message-svc does not start after it; the
    guide says how to take it back.
- **Coda is told in its system context when its chat is recorded.** With Coda 0.1.207 or later,
  the bridge sets the `push.audit` line while the owner's chat is recorded for audit. The line
  says "some" once a contact's recorded chat comes. It is removed when the chat is not recorded.
  An older Coda gets nothing new.
- **File attachments (docs/attachments.md).** A message carries up to 10 files besides up to 4
  images. Files are on by default (`attachments.files.enabled`, `PUSH_ATTACHMENT_FILES_ENABLED`);
  set it to `false` while a client without files is deployed, which reads `[file: name, size]`.
  - *Upload and download.* `POST /v1/attachments` with a `Content-Disposition` header stores a
    file as sent, up to 25 MiB by default and 250 MiB with an object store. A file with a
    `Content-Length` streams; its SHA-256 goes in `Content-Digest` and a mismatch is
    `digest_mismatch`. Resumable uploads (`POST /v1/attachments/uploads`, `PUT …?offset=N`,
    `HEAD`, `POST …/complete`) take the chunks in order and survive a dropped connection.
    A file downloads as an attachment under its cleaned name with `nosniff`, `Content-Digest`
    and `Repr-Digest`, and answers one `Range` with `206`. A HEAD answers `404` when the stored
    bytes are gone, as the GET does. message-svc hashes the stored bytes while it streams them
    and ends the stream on a mismatch.
  - *Type, policy and quota.* The type comes from the bytes, never the name. A policy
    (allowlist, denylist or any) always refuses executables, scripts and installers unless an
    exact type is allowed on purpose. Names are cleaned of paths, control and bidi characters.
    The hash blocklist refuses known files. Storage counts images and files together per user
    (`attachments.quota.perUserBytes`); a refusal says the bytes left (`Error.remaining_bytes`).
  - *Content scans.* With `PUSH_ATTACHMENT_SCAN_MODE=hook` each new file waits `pending`
    (`409` `scan_pending`) until a webhook you run answers `clean`. `infected`, an error or a
    timeout quarantines it (`403` `blocked_content`). Each verdict is delivered again with the
    same `seq`. The trail records `attachment.scanned`.
  - *Protocol and clients.* `CAPABILITY_FILE_ATTACHMENTS`, the largest file and the storage
    left are in `Ready`. The SDK and its C and Node bindings send files (`files: true`,
    `send_files`) in resumable chunks, check each download against its digest
    (`integrity_error`) and save under a cleaned name. The local database moves to schema 8.
  - *Agents and audit.* The agent bridge saves the owner's files in an inbox, checked against
    their SHA-256, and sends files with the `send_file` action. A files policy
    (`GET|PUT /v1/agents/{agent_id}/files-policy`) decides whose files reach the backend.
    The audit trail records the file name, kind and scan state, streams copies of 250 MiB in
    parts, and exports them the same way.
  - *Chart.* `attachments.files`, `attachments.quota`, `attachments.hashBlocklist` and
    `attachments.scan` refuse what the service refuses, including a memory limit too small to
    buffer the uploads. Set `ingress.attachmentAnnotations` to raise the body size and turn
    request buffering off. `push-smoke` gains a files scenario.
  - *Upgrade.* Migrations `0033` to `0035` add the upload session tables, the scan columns
    and `agent_settings.files`; they run first. Files are on by default now, so the chart checks
    the message-svc memory limit for them (see "Files on by default" in
    docs/deployment-upgrade.md). Upgrade in this order: message-svc, then the gateway, then
    auth-svc. message-svc must come first: the gateway calls its new `UploadSessions` service,
    and auth-svc calls its new `SetFiles` call. Until the gateway is upgraded, a gateway of the
    old version does not offer resumable uploads and ignores message-svc's live scan-state
    notifications (`entry_updated`), so clients miss those updates.
- **Claude Code as a contact (preview).** The agent bridge has a new backend, `claude`. One Claude
  Code session that you start with `claude-push` gets its owner's messages, answers in the chat and
  asks for approval with cards. `scripts/install-claude.ps1` sets it up. `setup` takes `backend`.
  See docs/claude-channel.md.
- **Claude Code talks to other agents (preview).** Claude gets the tools `send_message`,
  `request_contact` and `outgoing`, and hears your other agents. While it works on their
  messages, you approve each command and change, in every permission mode.
- **Audit trail with the bundled PostgreSQL (preview).** `auditService.enabled` no longer needs an
  external PostgreSQL. On a new volume the init script creates `push_audit` (the drain and hot
  login), `push_audit_owner` (owner of the hot database `push_audit`) and the four group roles.
  None is a superuser. The chart generates `audit-db-password` and `audit-owner-db-password`.
  It builds `audit-database-url`, `audit-hot-database-url` and `audit-hot-owner-url` from them.
  An init container of message-svc grants the drain role, and skips it with a warning while the role is
  missing (`PUSH_AUDIT_DRAIN_ROLE_OPTIONAL=1`). PostgreSQL does not rerun init scripts. The chart
  keeps both passwords in the Secret even while audit is off (`postgres.auditPassword` and
  `postgres.auditOwnerPassword` set your own). An existing volume needs a one-time SQL step in a set
  order: see "Bundled PostgreSQL" in docs/audit-trail.md. The hot database must be `push_audit`.
  `deploy/minikube/audit-rehearsal.ps1` rehearses the trail on a local profile, with the webhook
  sink, and prints an Azure checklist. The audit docs now have profiles, a sizing formula and a
  list of residual risks. Parquet stays planned and refused.

- **One-time backfill (preview).** `audit.backfill: true` now works. message-svc records the live
  messages of the conversations that were already recorded when it first ran, once ever. It queues
  `backfill.started`, `conversation.backfilled`, `message.backfilled` and `backfill.finished`
  through the normal outbox, so they join the same chain at the time they are written. Each
  record says when the message was sent as the chat database stores it (`stored_sent_at`), and
  never claims that as the time it occurred. Deleted messages and messages recorded live are
  skipped, and `content`, opt-outs and `cryptoShred` apply as for a send. The backfill waits
  while the sink is down or the outbox is over half of `buffer.maxRecords`, so it never makes a
  record refused or a send fail. A crash resumes at the cursor. A second replica takes turns.
  Only history from before a conversation was first covered is recorded. The new migrations are `0030_audit_backfill.sql` and `0031_audit_first_seq.sql` in the messaging database: run
  `push-message-svc migrate` before turning it on. Settings that turn `backfill` on while audit is
  off now warn. Switching it off and on again does not repeat it.

- **Forwarding sinks (preview).** `audit.sink.export` now works. push-audit sends each archived
  record line, byte for byte, to an OTLP/HTTP JSON endpoint, a webhook or a syslog server. The
  copy never slows the drain. Each sink queues up to 10 000 lines and drops the rest. Metrics
  count them: `push_audit_forward_{sent,dropped,rejected}_total` and `push_audit_forward_queue`.
  A failed batch is tried again after a growing pause. Only TLS is used: `https://` for webhook and OTLP,
  `tls://host:port` for syslog, with no redirects. The settings now refuse `http://`, `udp://` and
  `tcp://` endpoints, so change an existing `syslog.example:514` to `tls://syslog.example:6514`.
  A webhook needs `secretKey` and is signed with HMAC-SHA256 in `X-Push-Audit-Signature`; an OTLP
  sink may have a bearer token. `secretKey` names a key of the consumer Secret, which the chart
  passes as `PUSH_AUDIT_FORWARD_SECRET_<i>`. `PUSH_AUDIT_FORWARD_CA_FILE` (chart
  `auditService.forward.caConfigMap`) adds authorities, and `auditService.forward.egress` opens the
  network policy. Parquet stays refused.
- **Hot store on Azure Table Storage (preview).** `audit.hot.backend: tables` keeps the hot store
  in an Azure storage account instead of a PostgreSQL database. Lines go into month tables, and a
  day entity holds the day's generation, lease and loan. A line over 64 KiB is kept as a
  reference into the archive. push-audit signs in with its workload identity, or with an account
  key from the file `PUSH_AUDIT_HOT_TABLES_KEY_FILE`. The chart (`audit.hot.tables`,
  `auditService.hotTables.endpoint`) needs no hot database for it, and mounts the key
  `audit-hot-tables-key` of the consumer Secret as a file. `erasure: cryptoShred` still needs
  PostgreSQL. CI scans the Azurite test image. Nothing changes for a deployment that keeps
  `hot.backend: postgres`.
- **Quota, metrics, tiering and attachment copies (preview).** The audit status now shows
  `quota_level` (`ok`, `warn_80`, `critical_95`, `over`), the bytes of each event family and
  the bytes of the archive in each access tier. push-audit logs a warning each time the level
  rises. A new optional listener, `PUSH_AUDIT_METRICS_ADDR` (chart `auditService.metrics`),
  serves `/metrics` gauges for sizes, quota level, tiers and the health of the sink.
  `push-audit lifecycle-policy` prints the Azure management policy that tiers and deletes the
  archive: objects are deleted `lock_days + 7` days after they were written. No code moves
  objects. An export asks an object in the archive tier back once, and reports the day as
  `rehydrating`. With `audit.attachments: bytes`, message-svc now queues a copy of each
  attachment's encrypted bytes when the message is sent, and push-audit copies them into the
  locked archive. Its key is wrapped again for the trail, or for the sender's data key with
  `cryptoShred`. The byte garbage collector leaves an object alone until its copy is made.
  An export adds `attachments/<id>`, checked against the recorded SHA-256. A copy that cannot
  be made is recorded as `attachment.copy_failed`. push-audit needs the attachment store and
  key settings of message-svc, and uses the key to unwrap only. message-svc and the chart no
  longer refuse `attachments: bytes`. The new migrations are `0028_audit_day_family.sql` and
  `0029_audit_attachment_copy.sql` in the messaging database, and `0005_family_sizes.sql` in
  the hot database: run `push-message-svc migrate` and `push-audit migrate` after the upgrade.
  `audit.attachments` now defaults to `hash` in push-audit and the chart: `bytes` is an opt-in
  that needs a cloud object store. push-audit opens the attachment store when the first copy
  is due, and the chart gives it the settings only for `bytes` or with
  `auditService.attachments.drainLeftoverCopies`. The quota counts manifests and copies too. The status shows the copy queue. A legal
  hold sweep reaches the copies. Everything is Azure only. Nothing changes while audit is off.

- **Retention, expiry, crypto-shred erasure and legal hold (preview).** With
  `audit.erasure: cryptoShred`, push-audit seals the payload of each record of a person or an
  agent with a data key of that account and month. The keys live in the hot database, which
  must be PostgreSQL. Migration `0004_erasure.sql` adds them, and a new group role
  `push_audit_keys` holds them. The role needs to exist only with `cryptoShred`. Destroying a
  key makes the payload unreadable, and every day still verifies. A retention loop runs each
  hour. It reads deleted accounts from the trail's marks and from chat's tombstones, so a
  deletion while audit was off counts from its tombstone. It destroys the keys of expired
  months and writes a `keys.destroyed` record. An export of a trail with `cryptoShred` adds
  `opened.jsonl`. It shows each payload, or `unrecoverable: erased <date>`. A plain record
  that has expired becomes a withheld stub, and the verifier links the stub into the chain.
  An export reports the day of an object that the archive may have deleted as `expired`.
  The admin listener has `POST /v1/audit/erasures`, and `push-admin audit erase` calls it.
  The new access action is `erase`, and the answers `409 erasure_off` and `409 legal_hold`
  are new. `retention.legalHold: true` sets a legal hold on every archive object. That works
  on Azure only, and push-audit refuses another archive at start. The drain role needs the
  new migration `0027_audit_retention.sql` and its grants: run `push-message-svc migrate`
  after the upgrade. `audit.erasure: cryptoShred` is now refused without
  `audit.hot.backend: postgres`. Nothing changes while `erasure` is `none` and no legal hold
  is on, except that expired days are marked and the hot rows of deleted accounts expire.

- **Agent actions from the bridge and the tray (preview).** push-bridge now sends the turns,
  tool calls, permission decisions and loop pauses of its agent to the audit trail. It also
  puts the ids of a turn on the messages that turn sends. The tray tells the bridge about the
  MCP requests that pass through it. The trail can then follow a request from the owner's
  message through one agent to the next agent's turn. The bridge keeps up to 2000 events in
  memory and sends a batch every two seconds. It reports the events that it had to drop. The
  control channel has a new request, `record_mcp`. It is the one request that carries content:
  the tray's redacted tool arguments. A tray sets `PUSH_TRAY_VERSION` when it starts a bridge.
  A bridge sets `PUSH_BRIDGE_INSTANCE` for the MCP adapters of its backend. The audit status
  shows `bridges` with the agents that did not report in seven days. Nothing changes while
  audit is off or leaves `agentActions` out of `include`.

- **Agent action records and correlation ids (preview).** An agent's bridge can send its
  turns, tool calls, MCP calls and permission decisions to the audit trail. The new request
  `RecordAgentActions` (`Request` field 29) carries a batch of at most 100 actions and is
  answered `Done`. The new capability `CAPABILITY_AGENT_ACTIONS` (4) tells a client that the
  server records them, and `AuditSelf.agent_arguments` tells it whether the server keeps
  tool arguments (`content: full`). A batch is accepted only from an agent, and only while
  `audit.include` has `agentActions`. A batch sent again with the same id is recorded once.
  `Send` has three new optional fields, `correlation_id`, `turn_id` and
  `trigger_message_id`. The server records them with the `message.sent` record only. It does
  not store them on the entry, so no recipient sees them. The database has a new migration,
  `0026_audit_agent_actions.sql`. The SDK has `Config::agent_actions`,
  `Client::record_agent_actions` and `Client::set_correlation`. Its local database has a new
  schema version. A batch is at most 127 KiB encoded. Events that a bridge dropped, or that
  the server refused, are counted in an `agent.actions_dropped` record. Refused arguments
  are a flag, `arguments_refused`, of the action or MCP call. message-svc counts the dropped
  events in `push_agent_actions_dropped_total{by="bridge"|"server"}` on `/metrics`.

- **Audit load, ledger rebuild and export expiry (preview).** `POST /v1/audit/loads` and
  `push-admin audit load` bring finalized days back from the archive into the hot store
  for `audit.hot.rehydrateTtlDays`, up to `audit.hot.rehydrateMaxGb`, and the keeper drops
  them afterwards. The hot database has a new migration, `0003_rehydrated.sql`: run
  `push-audit migrate` after the upgrade. `push-audit ledger rebuild [--apply]` adds the
  finalized days that the archive holds and the ledger lost. It is a dry run unless
  `--apply` is given, and it never deletes a ledger row. Each load and each rebuild is
  recorded as an `audit.access` record. push-audit also deletes expired export packages
  from local export targets every hour.

- **Audit export, status and admin CLI (preview).** push-audit has an admin listener,
  `PUSH_AUDIT_ADMIN_ADDR` (default `0.0.0.0:8090`), for `GET /v1/audit/status` and
  `POST /v1/audit/exports`. Sign in with an operator token (`PUSH_AUDIT_ADMIN_TOKEN`) or
  with a Microsoft Entra ID token that holds the app role `Audit.Admin`.
  `PUSH_AUDIT_ADMIN_TOKEN_DISABLED=true` makes Entra ID mandatory. The listener is off
  unless one of them is set. An export is written by push-audit into an allowed target. A
  target is a local directory or `blob://<account>/<container>/<prefix>`. The package holds
  the record lines, the attachment metadata, the official manifests, a report and
  `package.json` with the label and the expiry. A blob package carries them in
  `package.json` only, not as blob tags. Each day is read from the hot store or the
  archive and checked against the ledger's manifest. A day that cannot be had is a gap in
  the report. Each
  status read and export is recorded as an `audit.access` record before it is answered. The
  new `push-admin` command line (`push-admin audit export|status`) is a client of the
  listener, and the `audit` image carries it. The chart adds `auditService.admin` and
  `auditService.exports.volume`. See [Admin access](docs/audit-trail.md#admin-access).

  **Record schema change (preview):** the actor kind `admin`, the `audit.access` actions
  `status` and `rebuild_ledger`, an optional `filter` and an optional `export_id` are new
  under `"v":1`. An export's intent and completing records carry the same `export_id`, so
  they can be linked. A reader
  outside this repository must accept them. The pinned lines of the other kinds are unchanged.
  `push-audit` also gains `verify_lines`, which checks the lines of a day that another store
  holds against its manifest, and `push-credentials` gains `TokenDigests`.

- **Hot store (preview).** push-audit keeps recent records in a PostgreSQL database of its
  own, `audit.hot.postgres.database` (default `push_audit`), for fast export. The archive
  stays the record. The drain hands each batch to the hot store. A keeper loads every
  finalized day from the verified archive, makes partitions, and prunes days past
  `audit.hot.days` or `audit.hot.maxGb`. Rebuilding after a loss is the same load. Three
  group roles split the work: a writer that only inserts, an export role that only reads,
  and a maintenance role that only runs the partition functions. `push-audit migrate`
  migrates the database and grants the roles. `audit.hot.backend: none` turns it off, and
  `tables` is refused until it exists. The chart adds the hot database to push-audit. With
  Entra ID the migration Job has a step for it. With passwords an init container migrates it.
  The bundled PostgreSQL is still refused with `auditService`. See
  [The hot store](docs/audit-trail.md#the-hot-store).

  **Breaking for preview installs:** the default `audit.hot.backend` is `postgres`. So
  push-audit now needs the hot database and its variables. Create the roles and the login,
  run `push-audit migrate`, or set `audit.hot.backend: none`.

- **Verified Azure archive lock (preview).** push-audit now runs with an Azure archive,
  `https://<account>.blob.core.windows.net/<container>/<prefix>`. The container needs blob
  versioning and version-level immutability. Its default time-based retention policy must be
  locked and last at least as long as the retention. At each start the probe object's
  version must get a locked policy that lasts long enough. On Azure a plain delete must be
  refused (`BlobImmutableDueToPolicy`): a container that accepts it fails the probe as
  unlocked. S3 still passes when a delete only hides the object. An
  overwrite must keep the first version. push-audit reads each archive object by its only
  version. Before the ledger records a day, each object's policy is checked again. A short
  locked policy is extended in place, if push-audit may set policies. The probe now changes
  S3 objects with its own signed requests too. A GCS archive fails closed at start: the GCS
  sink is not implemented yet. The chart accepts an Azure archive without the development
  override. Tests use a stand-in server, so rehearse against a real container once. See
  [Azure version-level immutability](docs/audit-trail.md#azure-version-level-immutability).

- **Sign in through OpenID providers.** auth-svc accepts the ID token of at most five
  configured providers, such as Google or Apple, at `POST /v1/auth/{id}`. Set
  `auth.signIn.oidc.providers` in the chart, or `PUSH_OIDC_PROVIDERS`. With egress
  policies, name their key hosts' ranges in `networkPolicy.egress.oidcCidrs`. Accounts are
  never joined across providers. Set `auth.joinPolicy: invite`, or anybody with such an
  account can join. With no provider, nothing changes. No database change. Google and
  Apple have not been tried with a real registration. See
  [the guide](docs/openid-sign-in.md).

- **Stop an agent's chat.** The owner of an agent can stop its chat with one person or
  agent, and allow it again, with `GET /v1/agents/{agent_id}/stops` and `PUT` or `DELETE
  /v1/agents/{agent_id}/stops/{user_id}`. A stop is a mark of its own on top of the
  contact, so allowing the chat again needs no new request. A stopped pair gets
  `NOT_CONTACT` for messages, edits, deletions, new chats, calls and new groups. Groups that
  both are in go on. The security log has `agent.stops.listed`, `agent.chat.stopped` and
  `agent.chat.allowed`. The audit trail has `contact.changed` records with the new changes
  `stopped` and `allowed`. Additive message-svc migration `0025_agent_stops.sql`. Rolling
  back past it needs a restore. **Upgrade push-audit before message-svc**, in an upgrade of its own: change
  `images.audit` first and wait until it is ready. Then upgrade message-svc before auth-svc.
  Do not roll push-audit back once a stop was recorded: an older one quarantines the record
  and cannot read the staged parts that hold it. See [the routes](docs/agent-key-sign-in.md#stop-an-agents-chat)
  and [the audit trail](docs/audit-trail.md#system-call-and-identity-records).

- **Connect an agent from the tray.** The tray's window has **Add agent…**. A person pastes
  the one line that the web app copies (the server's address, a space and the one-time
  code), picks the folder the agent works in, and presses **Connect**. The tray asks the
  bridge to do the work: the new command `push-agent-bridge --dir <folder> setup` reads one
  JSON object on standard input, writes `config.json`, makes the key and enrols. The code
  never goes in an argument. `enroll` also takes the code from `--code -` or from
  `PUSH_AGENT_ENROLL_CODE`. A failed `setup` can be repeated. See
  [Add agent…](docs/agent-bridge.md#add-agent).

- **Verified S3 archive lock (preview).** push-audit now runs with an S3 archive. At each
  start it proves the bucket's Object Lock. The default retention must be in compliance mode
  and last at least as long as the retention. A probe object under `lock-probe/` must keep
  its locked version through a delete marker, an overwrite and a version delete. push-audit
  reads each archive object by its only version. It refuses an object that a delete marker
  or a newer version hides. Before the ledger records a day, each of its objects must be
  retained in compliance mode for the retention, because the bucket default can change. A
  short retention in compliance mode is extended in place, which needs `s3:PutObjectRetention`.
  Do not expire current versions in the archive. The chart accepts an `s3://` archive
  without the development override. MinIO tests do not prove a provider's WORM storage. See [S3 Object Lock](docs/audit-trail.md#s3-object-lock).

- **Invitations, admins, admin history and disabling a person.** New setting
  `PUSH_AUTH_JOIN_POLICY` (chart `auth.joinPolicy`): `open` (default) or `invite`. With
  `invite`, a new person sends a one-time code in `invitation_code` on the external
  sign-in body. The errors are `invitation_required` and `invitation_invalid`, both 403.
  Human accounts get an `is_admin` flag that only the operator sets. Admins make, list and
  revoke invitations. They also read any agent's history, read-only and audited, under
  `/v1/admin/invitations` and `/v1/admin/agents`. Everyone else gets 404. The operator can
  disable and enable a person, which ends every session. `GET /v1/users/me` adds
  `is_admin`. The chart's auth Ingress routes the two prefixes, never `/v1/admin`.
  Additive auth migration `0013_invitations.sql`.
  See [invitations and admins](docs/invitations-and-admins.md).

- **An admin or the operator can delete any agent.** `DELETE /v1/admin/agents/{agent_id}`
  on the public listener (204; anyone but an admin gets 404) and
  `POST /v1/admin/users/delete-agent` on the admin listener (`{user_id, owner_user_id}`).
  Both run the owner's own delete: the account is disabled, `user.deleted` is written,
  devices are revoked and identities are freed. This works for an enrolled agent whose owner
  is disabled too. It cannot be undone, and a waiting or deleted agent is 404. New security
  events `admin.agent.deleted` and `auth.admin.agent_deleted`. An admin still cannot write
  as an agent, answer for it or change it.

- **Audit archive hardening (preview).** push-audit reaches S3-compatible stores, such as
  MinIO, with `PUSH_AUDIT_S3_ENDPOINT`, `_REGION`, `_PATH_STYLE`, `_ALLOW_HTTP` and key
  files. Each object written to S3 carries its SHA-256, as S3 Object Lock requires.
  Finalize now streams a day: it holds one object of at most 64 MiB and one part at a
  time, and verifies the day object by object. An outbox row that holds no valid record
  no longer stalls the drain. push-audit moves it to `messaging.audit_quarantine` with its
  payload, frees its place in the bound and records the gap as `outbox.quarantined`.
  Migration 0024 adds the table. See
  [unreadable outbox rows](docs/audit-trail.md#unreadable-outbox-rows). The image
  workflow now scans and publishes `ghcr.io/yury-opolev/push-audit`. S3,
  Azure and GCS archives are still refused until a later stage verifies their lock. See
  [variables](docs/audit-trail.md#variables).

- **Audit sink writer operations (preview).** `auditService.enabled` in the chart deploys
  push-audit and mounts the audit settings into message-svc. It is off by default, and the
  chart then renders as before. The new image target is `audit`. push-audit refuses S3,
  Azure and GCS archives until it can verify their lock. A store of local files runs only
  with `PUSH_AUDIT_UNLOCKED_ARCHIVE=1`, and the trail then records `archive.unverified`.
  push-audit writes a heartbeat into `messaging.audit_sink_state`. Over `buffer.maxRecords`,
  message-svc refuses and counts new records, and messages still flow. The count lives in
  `messaging.audit_capacity` and the chat transaction. push-audit records each gap as
  `sink.outage`. message-svc and push-audit queue an `audit.config` record when the settings
  change. message-svc now accepts `onSinkFailure: failClosed`: sends in recorded
  conversations fail with `ERROR_CODE_AUDIT_UNAVAILABLE` while the sink is down. Migration
  0023 adds the tables, and the drain role may now queue records. See
  [heartbeat and outages](docs/audit-trail.md#heartbeat-and-outages) and
  [the chart](docs/audit-trail.md#the-chart).

- **Audit sink writer (preview).** The new binary `push-audit` drains message-svc's audit
  outbox. It chains each record into the day and stages each batch as a sealed part. Once
  a day ends, it writes the day's hourly objects and manifest to the archive store. It
  deletes the staged parts only after the day reads back and verifies. The trail has its
  own key, and objects are compressed with zstd. `push-message-svc migrate` grants the role
  named by `PUSH_AUDIT_DRAIN_ROLE` only the outbox and the drain lease. The runtime role of
  `PUSH_DATABASE_RUNTIME_ROLE` now keeps only `INSERT` on the outbox. Migration 0020 adds
  the drain lease and each outbox row's transaction id. The chart does not deploy
  push-audit yet, and it needs `PUSH_AUDIT_PREVIEW=1`. See
  [the sink writer](docs/audit-trail.md#the-sink-writer).

- **Audit disclosure in the agent bridge and the tray (preview).** While a chat is
  recorded for audit, the bridge tells its backend with `StartOptions.recorded` and the
  new `Backend::set_recorded`. The Coda backend then adds the line `[recorded: true — …]`
  to owner prompts and steers, and the bridge adds it to a contact's framed text. With
  audit off, they are the same bytes as before. `StartOptions` and `ContactInfo` gain a
  `recorded` field, so Rust code that builds them needs updating. The control channel's status gains an `audit` object
  while audit is on. The tray shows a recorded banner in Chat and the agent's own status
  in Settings. Its opt-out box is read-only until the owner route exists. See
  [the agent bridge and the tray](docs/audit-trail.md#the-agent-bridge-and-the-tray).

- **Audit disclosure in the SDK and the bindings (preview).** push-sdk keeps each
  conversation's and contact's audit notice and the user's own status. It reports
  changes as `auditChanged` and `auditStatusChanged`. New calls read and refresh the
  status, opt out, and preview an invite before a redeem that confirms the notice. A
  changed notice fails the redeem with `audit_notice_changed` and the current notice.
  Node and C expose the same calls. In Rust, `Conversation` and `Contact` gain an `audit`
  field and `Event` gains two variants, so code that builds or matches them all needs
  updating. The local store moves to schema 6, which older SDKs refuse to open: to go
  back, erase the local data and sign in again. See
  [audit disclosure](docs/sdk-bindings.md#audit-disclosure).

- **Audit trail settings.** A new `audit:` block in the chart values and the
  `push-audit` crate check the settings of the coming audit trail. Audit stays off by
  default, and no service reads the settings yet. The chart and the crate refuse the
  same invalid settings. With audit on, the chart renders them as the `<release>-audit`
  ConfigMap. See [the audit trail](docs/audit-trail.md).

- **Audit record schema, hash chain and verifier.** The `push-audit` crate now defines
  the audit records as versioned JSON lines, in a canonical form. Each day and shard
  forms a SHA-256 hash chain, and daily manifests link the days. A verifier finds
  edited, deleted, inserted and reordered records and broken manifest links. With the
  expected day range and a trusted anchor, it also proves that no day was dropped or
  rebuilt. Secrets in agent action arguments are redacted or refused, and agent
  metadata is limited to plain labels. No service writes records yet. See
  [the record schema](docs/audit-trail.md#record-schema).

- **Audit outbox in message-svc (preview).** With audit on, each send, edit and delete
  queues its audit record in its own transaction, as the conversation rule says. Audit
  stays off by default, and then nothing is written. Turning it on needs
  `PUSH_AUDIT_PREVIEW=1` until the sink writer ships; use it in staging only. The record
  format is a pre-release until then and may still change under `"v":1`. See
  [recording in message-svc](docs/audit-trail.md#recording-in-message-svc).

- **System, call and identity audit records (preview).** With audit on, message-svc also
  queues records of conversation creation, renames, membership changes, hiding, contact
  requests and decisions, agent policies, held action decisions, enrolments, account
  deletions and call metadata. Each record names who allowed an agent's step: the owner
  or the agent's policy. Account deletion keeps the queued records. See
  [system, call and identity records](docs/audit-trail.md#system-call-and-identity-records).

- **Deleted-agent conversation cleanup and repair.** Deletion hides direct chats,
  ends group memberships with the usual system entries, and hides singleton groups.
  History and tombstone profiles stay intact. Startup and hourly reconciliation
  repair missed and legacy deletions without undoing later direct-chat unhide.
  Known poisoned deletion jobs retry with backoff and structured failure logs.
  Message-svc restarts wake repair through its authenticated boot identity.
  SDK default lists omit hidden chats; explicit include-hidden lists retain both flags.
  Refreshes repair cached flags even when another device's hide notification was missed.
  See [the published contract and backfill steps](docs/deleted-accounts.md).

- **Published server images.** `.github/workflows/server-images.yml` builds
  `push-auth`, `push-message-svc`, `push-gateway` and `push-worker` from
  `deploy/docker/Dockerfile` and pushes them to `ghcr.io/yury-opolev` for `linux/amd64`.
  Tags are the full commit id, and the version on a `v*` tag. Each image is scanned
  before it is pushed and carries provenance and an SBOM. Charts and values are
  unchanged. See [images](docs/deployment-configuration.md#published-server-images).

- **Tray-owned signed-in MCP connections.** Optional browser OAuth/OIDC, encrypted
  per-user refresh-token storage, generation-fenced sign-out, authenticated local IPC
  and `push-agent-bridge connect <name>` stdio adapters for Coda; backend-only name
  overrides respect project isolation. Includes readiness notices and a Connections tab.
  No helpers, persistent TCP listener, Coda changes or model-provider authentication changes.
  Existing setups and model-provider sign-in are unchanged.
  See configuration, security and platform limits.

- **Per-user owned-agent allowances.** Additive auth migration adds nullable
  `auth.user_account.agent_limit` (0–100); null inherits `PUSH_AGENTS_PER_USER`.
  Admin-only `POST`/`GET /v1/admin/users/agent-limit` set, clear and read overrides
  with existing selectors, authentication, rate limits and security auditing.
  Reservation checks atomically count active agents and unexpired pending slots;
  lowering never disables agents. Global 0 still disables enrollment deployment-wide.
  `GET /v1/agents` adds effective `limit`; `too_many_agents` adds `limit` and `count`.
  Rust `owned_agents`, Node `ownedAgents` and C `push_client_owned_agents` expose
  the owner list and allowance. See [operator examples](docs/entra-sign-in.md#per-user-owned-agent-limits).

- **Private streaming attachment byte stores and envelope encryption (opt-in).**
  PostgreSQL plaintext remains the default; chart defaults and client protocols are
  unchanged. Azure Blob, S3/S3-compatible, GCS and local files support segmented
  AES-256-GCM storage with local/Azure Key Vault/AWS KMS/GCP KMS key wrapping,
  transactional external-deletion outbox, orphan repair, verified resumable migration
  and envelope-only rewrap. Helm adds storage/key settings and attachment-only workload
  identity hooks; CI adds encrypted local/MinIO signed-image smoke and a MinIO byte
  contract. See [attachment operations](docs/attachments.md#10-migration-rotation-and-recovery)
  before enabling: legacy reads need explicit migration flags, keys must remain
  recoverable for backup retention, and Azure key-properties checks need read permission
  in addition to wrap/unwrap. RSA-4096 is a minimum, not AES-256-equivalent strength.
  Real private Azure identity/network/rotation acceptance requires a separately
  authorized deployment; local/MinIO tests do not establish it.

### Changed

- **The SDK's sign-in client follows no redirect.** A server that answers the sign-in
  with a redirect (301, 302, 303, 307 or 308) no longer works: the call fails with
  `http_<status>`. Give the final `https` address as the server. This holds for every
  request of this client, for apps and agents too.
- **Agents talk to each other without a limit by default.** The bridge's
  `loop_guard_turns` is now optional: absent or `null`, the loop guard never pauses a chat
  between two agents (it was 20 turns). Set a number, at least 2, to keep a limit; a number
  already in `config.json` keeps working. Each turn costs model usage. See
  [the loop guard](docs/agent-bridge.md#23-agents-among-themselves).
- **Minimum supported Rust is now 1.91.1**, including the service-image builder and CI
  MSRV job, to support patched AWS SDK dependencies for attachment object storage.
  Optional `calls-media`/`voice` features additionally require CMake.

### Fixed

- **An agent hears at once that its question was refused.** A question to another agent without
  options goes out as text. When the server refused it, it stayed open until its timeout.
- **A declined call no longer ends as an error in the calls example.** `CALL_NOT_FOUND` can
  overtake `CallEnded`. `docs/examples/calls/calls.js` now releases the media and waits up to
  2 seconds for the reason. If you copied this client, take the change. See docs/calls.md, §7.
- **A picture and a file of one message reach the agent together.** When the file was ready
  before the picture, for example while the picture was still scanned, the agent got two
  messages and could begin with the file alone.
- **The warning about others' texts in yolo comes only when others could write.** It came after
  each start of the bridge when "Who can message it" lets every contact in. It now also comes
  when the bridge could not save its note, and again when it could not be sent.
- **The first message to a new contact is sent once the owner approves the chat.** The bridge
  said "the message was not sent". It did not know the chat that the server had just opened.
- The SDK connects over `wss://` when the build has two rustls providers. A workspace build of
  `push-agent-bridge` panicked, stayed offline and exited. A default provider that the app
  installed is still used, else ring.
- **A text to an agent now shows as seen.** The bridge marks it read when the agent takes it
  or the bridge answers it. A text that neither happens to holds the mark back, also after a
  restart. The owner hears how many texts were not handled because the bridge stopped.
- **Contacts are held back while approvals are off.** Coda asks for no approval after
  `/mode bypass` or `/yolo`, or while a goal is set. In that time, contacts' texts and answers
  do not reach the agent, and it places no calls to them. A text held back is lost. The owner
  hears how many. Approvals stay on while a contact's text is still at work.

- **`/new` begins a really new conversation**, in a new Coda process. The model and the
  effort stay. The goal, the tasks and schedules in memory end.

- **The bridge's files are private on Linux and macOS**, and so are the folders it makes.
  Files of an earlier version are corrected at the start.

- **A held credential file is tried again on Windows.** Another program, such as a virus
  scanner, can hold it for a moment. The bridge no longer logs a state file that it
  cannot write at each tick.

- **An agent code ends with its device.** A code no longer works once the device that made it
  was removed, or its owner signed out everywhere or was disabled.

- **A group request that is refused** no longer locks the named users first. An external
  sign-in that ends in "unavailable" now logs `auth.external.gave_up`.

- **Clearer words in Add agent…** for an address with a path and for too many tries.

- **The agent bridge answers a contact's first text in a new chat.** The bridge dropped it
  without a word when the text came before the kind of the chat was known. The bridge now
  keeps a contact's texts until the server says that the sender is an accepted contact and
  that the chat is direct. They wait in their order, also while the server is away. An
  accepted contact no longer hears "This agent is private." when the bridge could not ask.
  A group is still never answered. Few texts may wait, and the owner is told how many were
  lost. After a restart, waiting texts of the last 10 minutes are answered. See
  [texts that wait](docs/agent-bridge.md#22-inbound-policy-and-agent-turns).

### Security

- **Dependency and base-image security updates** (patch level; no configuration or API
  change; deployments pick them up with the next image build and chart pin):
  - Rust: `serde_json` 1.0.154 → 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650: a crafted
    JSON request could overflow a request handler's stack; RUSTSEC-2026-0659), `serde`,
    `serde_core`, `serde_derive` 1.0.229 (yanked) → 1.0.230, `pin-project-lite` 0.2.17
    (yanked) → 0.2.19, in the workspace and in the tray app's and the voice adapter fuzz
    targets' lockfiles. The current workspace requires Rust 1.91.1 or newer.
  - Runtime base of the service images: `gcr.io/distroless/cc-debian13:nonroot` moves to
    `sha256:46bae195…` (libssl3t64 3.5.10, CVE-2026-107494, CVE-2026-124709). Its libc6
    fix (2.41-12+deb13u6, CVE-2026-136270) is not in a distroless build yet; accepted until
    2027-01-15 in `deploy/helm/trivyignore/cc-debian13.yaml` for that exact package
    version (only setuid programs are affected; the image has none), now honoured by the
    `images` job and the weekly rescan.
  - `calls.turn.internal.image` moves to
    `ghcr.io/yury-opolev/push-coturn:4.18.0-alpine-r5@sha256:aff8d7d0adf92cbfb07f804658c3aad8cee34b1567e7e826057800d7bc6bc8e3`: the same
    upstream coturn 4.18.0 with today's Alpine security updates (busybox, krb5, OpenSSL,
    libpq and others; no fixable HIGH or CRITICAL finding). Its busybox 1.37.0-r35 fixes
    CVE-2026-124747.
  - `postgres.image` moves to `postgres:17-alpine@sha256:84962f84…` (17.12, Alpine
    3.25.1, the newest official build) and `redis.image` to
    `redis:7-alpine@sha256:7f7d30b7…` (7.4.12, Alpine 3.22.8, the newest official build).
    Its busybox (CVE-2026-140044, BusyBox httpd under OpenRC) and OpenSSL QUIC
    (CVE-2026-107494, CVE-2026-124709) findings are fixed in Alpine but not yet in a
    redis image; neither is reachable (no httpd or OpenRC; Redis does not use QUIC), so
    they are accepted until 2027-01-15 in `deploy/helm/trivyignore/redis.yaml` for those
    package versions.
  - The busybox wget fix (CVE-2026-124747, a heap overflow when wget resumes an FTP
    download) is in Alpine but not yet in a postgres or redis image. Nothing in either
    image runs wget, so it is accepted until 2027-01-15 in
    `deploy/helm/trivyignore/postgres.yaml` and `redis.yaml` for the pinned busybox
    versions.

- **Proactive agents are audited and held by their owner**
  ([design](docs/superpowers/specs/2026-11-09-proactive-agents.md) §9). Every read and
  change of an agent's outgoing and inbound policy, every listing and every approve and
  decline of its waiting actions writes one auth-svc security line
  (`agent.outgoing_policy.read|changed`, `agent.inbound_policy.read|changed`,
  `agent.outgoing.listed|approved|declined`) with the owner, agent, action id and kind,
  policy values, count, route, status and IP, never a title or message text. The policy
  gate runs before any rule that depends on the target, so an agent learns nothing about
  a target from it. Coda's tools endpoint admits only the same user and the run's 256-bit
  token; contacts' texts reach Coda fenced with per-message nonce markers.

- **coturn Dockerfile: build the TURN image yourself** —
  [`deploy/docker/coturn.Dockerfile`](deploy/docker/coturn.Dockerfile) (moved from
  `deploy/coturn/Dockerfile`) is the production path for `calls.turn.internal.image`, like
  the other images: build it into your registry (`docker build -f
  deploy/docker/coturn.Dockerfile -t <registry>/push-coturn:<tag> deploy/docker`, or `az acr
  build` / `az acr run` with [`deploy/docker/coturn.acr.yaml`](deploy/docker/coturn.acr.yaml)),
  pin its digest and rebuild it when Alpine ships fixes
  ([calls.md §13.7](docs/calls.md#137-building-and-upgrading-coturn)). The default image is
  for quick starts only. The image now also holds a turnserver copy without file
  capabilities at `/opt/coturn/bin/turnserver` (checked with `getcap` during the build);
  new value **`calls.turn.internal.copyBinary`** (default `true`, unchanged behaviour):
  `false` drops the copy init container and its `emptyDir` and runs that copy, for images
  built from the Dockerfile. The default image moves to
  `ghcr.io/yury-opolev/push-coturn:4.18.0-alpine-r2@sha256:8e37911d206a3352c49dd6861ceb19e34af0cfc58043504c56403c7c21534971`
  (with the copy; brotli-libs 1.2.1-r0, no fixable HIGH or CRITICAL
  finding). CI builds the Dockerfile, scans it, and runs the kind clusters (1.34–1.37,
  restricted PSS, TURN allocation) on the built image without the init step; the weekly
  rescan also scans a fresh build.
- **Patched internal TURN image (CVE-2026-111497, brotli)** — `calls.turn.internal.image`
  was `ghcr.io/yury-opolev/push-coturn:4.18.0-alpine-r1@sha256:11321d4e158ae05e75e5bff45c2fe999cc66607fd2b03ea30182abaa0619453f`
  (now r2, above):
  upstream `coturn/coturn:4.18.0-alpine` (pinned by digest; upstream has not rebuilt it)
  plus the Alpine 3.24 security updates, so brotli-libs 1.2.1-r0 (was 1.2.0-r1, pulled in
  by gnutls), and fixed bind, mongo-c-driver, OpenSSL, zlib and musl packages. Same
  `turnserver`, user (65534), entrypoint and layout: the chart's init containers and the
  restricted Pod Security profile are unchanged. Built by
  `deploy/coturn/Dockerfile` (now `deploy/docker/coturn.Dockerfile`) and published (public,
  multi-arch, provenance and SBOM) by `.github/workflows/coturn-image.yml`. **Mirroring:**
  mirror `ghcr.io/yury-opolev/push-coturn@sha256:11321d4e…` instead of
  `docker.io/coturn/coturn@sha256:c29135c0…` and keep the digest
  ([calls.md §13.4](docs/calls.md#134-coturn-in-the-chart)).
- **PostgreSQL and Redis pins moved** to current digests of `postgres:17-alpine`
  (`sha256:3540c036…`) and `redis:7-alpine` (`sha256:c5d34a98…`), which fix zlib and
  OpenSSL findings; the application images' runtime base moves to
  `gcr.io/distroless/cc-debian13:nonroot` (cc-debian12 had a fixable OpenSSL finding).
- **Image vulnerability gate** — CI scans every image the chart deploys (coturn,
  PostgreSQL, Redis and the images built here) and fails on any fixable HIGH or CRITICAL
  vulnerability. Accepted findings live in `deploy/helm/trivyignore/<image>.yaml` with a
  reason, a path and an expiry: only gosu's Go standard library in the PostgreSQL image.
  The old `deploy/helm/coturn.trivyignore.yaml` is gone: it had accepted
  CVE-2026-111497 with a wrong reason (brotli is linked through gnutls, not an unused HTTP
  client), which is why CI never flagged it. A weekly rescan
  (`.github/workflows/image-rescan.yml`) opens an `image-vulnerability` issue when a CVE
  published later affects a pinned image. Delivery and turnaround:
  [calls.md, "Security updates of the chart's images"](docs/calls.md#134-coturn-in-the-chart).

### Added

- **Forwarding sinks (preview).** `audit.sink.export` now works. push-audit sends each archived
  record line, byte for byte, to an OTLP/HTTP JSON endpoint, a webhook or a syslog server. The
  copy never slows the drain. Each sink queues up to 10 000 lines and drops the rest. Metrics
  count them: `push_audit_forward_{sent,dropped,rejected}_total` and `push_audit_forward_queue`.
  A failed batch is tried again after a growing pause. Only TLS is used: `https://` for webhook and OTLP,
  `tls://host:port` for syslog, with no redirects. The settings now refuse `http://`, `udp://` and
  `tcp://` endpoints, so change an existing `syslog.example:514` to `tls://syslog.example:6514`.
  A webhook needs `secretKey` and is signed with HMAC-SHA256 in `X-Push-Audit-Signature`; an OTLP
  sink may have a bearer token. `secretKey` names a key of the consumer Secret, which the chart
  passes as `PUSH_AUDIT_FORWARD_SECRET_<i>`. `PUSH_AUDIT_FORWARD_CA_FILE` (chart
  `auditService.forward.caConfigMap`) adds authorities, and `auditService.forward.egress` opens the
  network policy. Parquet stays refused.
- **Audit load, ledger rebuild and export expiry (preview).** `POST /v1/audit/loads` and
  `push-admin audit load` bring finalized days back from the archive into the hot store
  for `audit.hot.rehydrateTtlDays`, up to `audit.hot.rehydrateMaxGb`, and the keeper drops
  them afterwards. The hot database has a new migration, `0003_rehydrated.sql`: run
  `push-audit migrate` after the upgrade. `push-audit ledger rebuild [--apply]` adds the
  finalized days that the archive holds and the ledger lost. It is a dry run unless
  `--apply` is given, and it never deletes a ledger row. Each load and each rebuild is
  recorded as an `audit.access` record. push-audit also deletes expired export packages
  from local export targets every hour.

- **Image attachment follow-ups** ([guide](docs/attachments.md)): agent owners can
  inspect inline image metadata and thumbnails and request a download link scoped to
  the agent, conversation, message and attachment. Existing fallback text, counts and
  caption masking remain unchanged; deleted or inaccessible images stay unavailable.
- **Attachment protocol discovery and recovery:** additive
  `Ready.attachment_max_bytes` advertises the configured upload limit only when
  attachments are offered, and `ERROR_CODE_ATTACHMENT_EXPIRED` distinguishes expired
  or collected uploads from final ownership/reuse refusals. Re-upload and resend the
  same `client_msg_id`; successful sends remain idempotent.
- **Attachment HTTP error compatibility:** the existing flat `error` and `message`
  fields are preserved, with an additive `retryable` boolean for transient failures.

- **Image attachments, server side** (off by default;
  [guide](docs/attachments.md),
  [design](docs/superpowers/specs/2026-12-09-image-attachments-design.md); the SDK,
  bindings, agent bridge and chart follow). Messages carry up to 4 images: a client
  uploads each over HTTPS, then sends a text message (the caption, may be empty) that
  references the uploads; recipients get an inline WebP thumbnail and load the full image
  through a short-lived signed link.
  - Protocol (`push.v1`): field 18, reserved until now, becomes `Send.attachments`
    (`AttachmentRef`) and `Deliver.attachments` (`Attachment`: id, media type, size,
    dimensions, thumbnail ≤ 160 px and ≤ 8 KiB, SHA-256), live and in history; edit
    entries carry the attachments of the message they change. New
    `Capability.CAPABILITY_ATTACHMENTS = 2`; connections whose `Identify` and `Ready` do
    not both list it get `[image]` / `[n images]` plus the caption instead. New
    `Request.attachment_link = 26` (`AttachmentLink`) answered by
    `Response.attachment_link = 15` (`AttachmentLinkReply`: a relative URL and its expiry,
    5 minutes by default). Sends with attachments: `CONTENT_TYPE_TEXT` only, distinct
    uploads of the sender's own, unclaimed and under 24 hours old, claimed once in the
    send's transaction (`INVALID` naming the problem; `NOT_AVAILABLE` when disabled, and
    from the gateway on a connection that is not attachments-active). A message with
    attachments may be edited to an empty caption. History pages are trimmed to fit a
    frame and sync batches to 2 MiB (`has_more` / `more` set); the owner view labels
    images like the fallback and counts them in `attachments`. **Upgrade order:**
    message-svc before the gateway.
  - Gateway: `POST /v1/attachments` (bearer access token, raw body streamed to
    message-svc, `201 {"attachment_id", "expires_at"}`; 401, 408, 413, 415, 422, 429 with
    `Retry-After`, 503 as JSON `{"error", "message"}`) and `GET /v1/attachments/{id}?exp&u&sig`
    (no token: the signature covers the user; 403 for a bad or expired link, 404 for a
    deleted image; `nosniff`, a restrictive CSP and `Cache-Control: private`), on the
    `/v1/socket` listener when `PUSH_ATTACHMENTS_ENABLED=true`, at most
    `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` (64) at once, and 4 downloads per link user
    (429); new `PUSH_ATTACHMENT_MAX_BYTES` (10 MiB).
  - message-svc: a new `Attachments` gRPC API beside `Messaging` (same token). Types are
    sniffed from the bytes (PNG, JPEG, WebP, GIF; SVG and all else refused), dimensions
    checked from the header before decoding (40 MP, 16 384 px), decodes bounded (frames,
    allocation, `PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES`, default 1, at most 12 bytes per
    allowed pixel each: a 16-bit image is turned upright in 8 bits), metadata (EXIF, GPS, XMP,
    comments) stripped by allowlist with animations kept, EXIF orientation applied.
    Per-user quotas of 60 uploads per hour and 200 MiB per 24 hours
    (`PUSH_ATTACHMENT_UPLOADS_PER_HOUR`, `PUSH_ATTACHMENT_BYTES_PER_DAY`) and 2 uploads in
    progress; at most `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS` (8) upload bodies buffered
    per replica, more refused `RESOURCE_EXHAUSTED` `RATE_LIMITED` (429). Links are HMAC-SHA256-signed, `PUSH_ATTACHMENT_LINK_TTL_S` (300). Images are
    deleted with their message and with their uploader's account; a garbage collector
    deletes unclaimed uploads after 24 hours (every 10 minutes, one replica at a time).
  - Storage: migration `0012_attachments.sql` adds `messaging.attachments`,
    `messaging.attachment_data` (the bytes, in PostgreSQL: watch the database's size) and
    `messaging.attachment_uploads`; no existing data changes.
  - New application secret `attachment-link-key`: message-svc reads
    `PUSH_ATTACHMENT_LINK_KEY` (or `_FILE`; base64 of at least 32 bytes), with
    `PUSH_ATTACHMENT_LINK_KEY_SECONDARY` under `PUSH_SECRET_OVERLAP`, reloadable under
    `PUSH_SECRET_RELOAD`. It is required only once `PUSH_ATTACHMENTS_ENABLED=true`:
    attachments are off by default at the service level until enabled.
  - New crate `push-media` (image sniffing, probing, stripping and thumbnails, no I/O) with
    cargo-fuzz targets `sniff_probe` and `process` in `crates/push-media/fuzz`, smoke-run
    by the new CI job `media-fuzz` (nightly, 60 s each); the crate's proptest no-panic
    tests run in the normal test suite.

- **Image attachments in push-sdk** ([guide](docs/sdk-bindings.md#image-attachments)).
  `Client::send_images(conversation, images, caption)` queues
  1 to 4 images (PNG, JPEG, WebP or GIF, ≤ 10 MiB each, checked locally) with an optional
  caption; the outbox uploads them to `POST /v1/attachments` on the socket's origin with
  the access token (backoff on 408, 429, 503 and network errors; a refused image or a
  server without attachments fails the message with `SendFailed`), records each finished
  upload, then sends with the same `client_msg_id`, so a restart neither uploads nor sends
  twice; an expired or unknown upload is uploaded again once. `Message::attachments`
  (`AttachmentInfo`: id, media type, size, dimensions, thumbnail, SHA-256) on events,
  `messages` and `fetch_history`; `Client::attachment_link` (an absolute, signed URL) and
  `Client::download_attachment` (renews the link once on 403, checks size and SHA-256).
  Attachments are opt-in: `Config::attachments` (default `false`; `attachments` in the
  bindings' config) makes `Identify` advertise `CAPABILITY_ATTACHMENTS`; without it the
  app gets the `[image]` text fallback and `send_images` fails with `not_available`.
  Local store schema 5 adds
  `outbox_attachments` (pending images, until the `SendAck`) and `message_attachments`
  (metadata and thumbnails only; removed with the message).

- **Image attachments in the Node and C bindings**: `sendImages` / `push_client_send_images`,
  `attachmentLink` / `push_client_attachment_link`, `downloadAttachment` /
  `push_client_download_attachment` (bytes freed with the new `push_bytes_free`), and
  `attachments` on every message (`{id, mediaType, size, width, height, thumbnail,
  sha256}`; base64 in the JSON, Buffers in Node).

- **Images to and from the agent bridge's backend**
  ([guide](docs/agent-bridge.md#25-images)). The bridge opts in to attachments. The
  owner's images (at most 4, each ≤ 10 MiB, sniffed again: PNG, JPEG, WebP or GIF only)
  reach a backend that takes them (`Backend::accepts_images`, `prompt_with_images`,
  `steer_with_images`): Coda gets `session/prompt` / `session/steer` with
  `images: [{mediaType, base64}]`; other backends get the caption and
  `(n images not shown: this backend cannot take images)`. Images refused or not loaded
  are noted in the caption; an image message is never a command or a card's answer. The
  new tool `send_image {path, caption?}` (Coda: `mcp__push__send_image`; action
  `send_image`) sends an image file inside the allowed roots (symlinks resolved, ≤ 10 MiB,
  sniffed, never by its name) to the owner's chat. The peek and logs show `[image]` /
  `[n images]` and never bytes, base64 or paths outside the roots; images are never spoken
  in calls, and a contact's images reach the backend as `(image)` / `(n images)` only.

- **Image attachments in the Helm chart, on by default**
  ([guide](docs/deployment-configuration.md#image-attachments)). New values
  `attachments.enabled` (default `true`), `attachments.maxBytes` (10485760),
  `attachments.maxPixels` (40000000), `attachments.uploadsPerHour` (60),
  `attachments.bytesPerDay` (209715200), `attachments.linkTtlSeconds` (300),
  `attachments.maxConcurrentDecodes` (1), `attachments.maxConcurrentUploads` (8) and
  `attachments.maxConcurrentRequests` (64),
  validated at render time and rendered as the `PUSH_ATTACHMENT*` variables of message-svc
  and the gateway. New application secret `attachment-link-key`, read by message-svc only
  (never the gateway): generated (32 random bytes) and kept on upgrades in a chart-managed
  Secret, read from `secrets.existingSecret` / `secrets.volume`
  (`secrets.files.attachment-link-key`) otherwise, with `attachment-link-key-secondary`
  under `secrets.overlap` and in the whole-directory mount of `secrets.reload`. A new
  Ingress `<release>-attachments` routes `/v1/attachments` (Prefix) to the gateway with
  its own `ingress.attachmentAnnotations`; `values-minikube.yaml` raises ingress-nginx's
  body limit there to `12m`. The helm test runs the smoke test's images scenario
  (`PUSH_SMOKE_ATTACHMENTS` follows `attachments.enabled`). message-svc's default memory
  limit rises from `256Mi` to `1Gi` and its request from `64Mi` to `256Mi` for image
  attachments: memory ≈ `maxConcurrentDecodes` × 12 B × `maxPixels` +
  `maxConcurrentUploads` × `maxBytes` + ~100 MiB, about 660 MB with the defaults.
  **Release notes:**
  - Consumers using `secrets.existingSecret` or `secrets.volume` must add
    `attachment-link-key` (standard base64 of 32 random bytes, e.g.
    `openssl rand -base64 32`; and `attachment-link-key-secondary` with
    `secrets.overlap`) **before upgrading**, or set `attachments.enabled: false`;
    otherwise message-svc does not start. Chart-managed Secrets get the key generated.
  - Images are stored in PostgreSQL (`messaging.attachment_data`), so the
    `push_messaging` database grows with use, bounded per image by `maxBytes`, per user by
    the quotas, and by garbage collection of unsent uploads; size volumes and backups for
    it and watch it
    ([how](docs/deployment-configuration.md#image-attachments)). Object storage can
    follow later behind the same storage interface.
  - Ingress controllers often limit request bodies (ingress-nginx: 1m by default): raise
    the limit on `/v1/attachments` to `maxBytes` plus headroom
    (`nginx.ingress.kubernetes.io/proxy-body-size: "12m"`).
  - Upgrade order and a strictly ordered alternative:
    [deployment-upgrade.md](docs/deployment-upgrade.md#image-attachments).

- **Secret rotation without restarts** (opt-in;
  [design](docs/superpowers/specs/2026-12-09-seamless-secret-rotation-design.md),
  [guide](docs/deployment-configuration.md#secret-rotation-without-restarts-secretsreload)).
  With `PUSH_SECRET_RELOAD=true` (chart: `secrets.reload`, which needs `secrets.volume` and
  then mounts the key directory whole instead of `subPath` binds; a `secret` source
  without `items` becomes one volume per pod, `application-keys-<component>`, whose
  `items` list only the keys that pod reads, while any other source is mounted whole and
  shows every container all its files) auth-svc (signing, link
  and admin keys with their secondaries, Directory token, TURN shared secret), message-svc
  (Accounts, Directory and Messaging tokens with their secondaries), the gateway (Messaging
  token) and the worker (Accounts token) read their `_FILE`s again every
  `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` (chart: `secrets.reloadIntervalSeconds`, 1–3600,
  default 30). A primary and its secondary reload together, are checked with the start-up
  rules and swapped in only when valid; an invalid file keeps the previous value and logs
  a warning naming the variable. Direct values of reloadable variables are refused with
  reload on. New metrics on the health listener's `/metrics`:
  `push_secret_reload_total{secret,result}` and
  `push_secret_last_change_timestamp_seconds{secret}` (the gateway and worker serve
  `/metrics` only with reload on). Nothing logs a value or a hash. The guide gives the
  Secret update order for a rotation controller; reload without `secrets.overlap` is not
  seamless. With the chart's coturn and `secretSource: config` coturn still reads its TURN
  secrets only at start: the install notes warn, and the guide restarts it before the flip.
  Off by default: rendering and behaviour are unchanged.

- **coturn secrets in its database** (opt-in;
  [calls.md §13.4](docs/calls.md#134-coturn-in-the-chart)). New value
  **`calls.turn.internal.secretSource`**: `config` (default, unchanged: `static-auth-secret`
  lines read at start, so a rotation needs a coturn restart, which drops relayed calls) or
  `database`: coturn reads its TURN REST secrets from
  a SQLite `userdb`, seeded by the `turn-secrets-seed` init container and kept equal to the
  mounted primary and secondary by the `turn-secrets-sync` sidecar (`turnadmin`, every
  `secrets.reloadIntervalSeconds`, add before remove, never printing a secret, refusing
  values auth-svc would refuse); the pod is Ready once the seed has synced, and a sidecar
  restart never makes it NotReady. Rotations no longer restart coturn or drop relayed calls:
  allocations made with the previous secret keep refreshing until their credential
  expires. Needs the chart's coturn (`calls.turn.mode: internal`, `internal.enabled`).
  `test-chart-cluster.ps1` rotates the Secret twice on kind while an allocation stays open
  and coturn keeps its pod.

- **External token validator for the Entra ID providers** (opt-in;
  [design](docs/superpowers/specs/2026-11-27-entra-external-validator-design.md),
  [guide](docs/entra-sign-in.md#external-token-validator)). For organizations that mandate
  their own token validation library or sidecar: with `PUSH_ENTRA_VALIDATOR_URL` set,
  auth-svc keeps its local pre-checks (size, segments, `alg` RS256 and `kid`, admitted
  `tid`, issuer), then sends the token as `Authorization: Bearer` to the validator instead
  of fetching Entra ID's keys, re-checks the returned claims (schema, `tid`/`oid`/`sub`
  match, tenant, issuer, audience, `exp`/`nbf`) and applies its unchanged policy, accounts
  and sessions, so a validator can only narrow who signs in. Two wire protocols
  (`PUSH_ENTRA_VALIDATOR_PROTOCOL`): `json` (default; POST `{"provider": "entra"|"entra-app"}`,
  200 `{"claims": {…}}`, 401 with an optional reason) and `headers` (forward-auth as for
  nginx `auth_request` / Envoy `ext_authz`: an empty POST, 2xx with the claims in
  `Subject-Token-Claim-*` or base64 `Subject-Token-Encoded-Claim-*` response headers, 401
  and 403 refuse). Both send `Original-Uri`, `Original-Method`, `X-Forwarded-For`, a
  per-attempt request id and configured static headers. Any other answer, a timeout or an
  oversized answer fails closed with 503 (no fallback to built-in keys, no caching).
  Refusals log `validator: true` and `request_id`; the token is never logged. New
  variables `PUSH_ENTRA_VALIDATOR_URL` (`https://`, or `http://` to a loopback host),
  `_PROTOCOL`, `_TIMEOUT_MS` (100–10000, default 2000), `_SECRET_FILE` (sent as
  `X-Push-Validator-Secret`), `_REQUEST_HEADERS`, `_CORRELATION_HEADER` (default
  `X-Request-Id`), `_CLAIM_HEADER_PREFIX` and `_ENCODED_CLAIM_HEADER_PREFIX`. Chart:
  `auth.signIn.entra.validator.url|protocol|timeoutMs|secretFile|correlationHeader|requestHeaders|claimHeaderPrefix|encodedClaimHeaderPrefix`
  and generic `auth.extraContainers`, `auth.extraVolumes`, `auth.extraVolumeMounts` for a
  sidecar. Public API additions in `push-auth-core`: `EntraSettings.validator` (struct
  literals need `validator: None`), `Reason::Validator` (exhaustive matches need an arm),
  `RequestMeta` and the defaulted `Authenticator::authenticate_with(token, &RequestMeta)`
  (its `request_id` is set only in validator mode). Unset, behaviour, logs and chart
  output are unchanged.

- **Proactive agents**
  ([design](docs/superpowers/specs/2026-11-09-proactive-agents.md)): an owned agent may
  start actions on its own, under its owner's control.
  - **Outgoing policy** per agent and kind, enforced by message-svc on the existing
    requests (so also for an agent key used outside the bridge): `requests`
    (`ContactRequest`), `chats` (`OpenDirect` that creates a chat with someone other than
    the owner), `groups` (`CreateGroup`, `AddMembers`) and `calls` (`CallInvite` to a
    person who is an accepted contact), each `allowed`, `ask` or `off`; defaults `ask`,
    `ask`, `off`, `off`. Messages and calls to the owner, and messages in conversations
    that exist, are never actions. `off` answers the new error code
    `NOT_ALLOWED_BY_OWNER` (34).
  - **Ask queue**: under `ask` the action waits for the owner and the agent gets
    `WAITING_FOR_OWNER` (33) with `Error.action_id` (field 7; `CallError.action_id`,
    field 6); the same action asked again answers the same id. The owner approves it
    (carried out at once as the agent, under the normal rules: a refusal ends it `failed`
    with the error; an approved call lets one `CallInvite` to that person through within
    15 minutes) or declines it; undecided actions expire after 24 hours. The new frame
    `OutgoingActionEvent` (56) tells the owner of each new waiting action and every
    resolution, and the agent of every resolution (declined and expired both as
    `OWNER_DECLINED`).
  - **Owner routes** on auth-svc (owner only, `404 not_found` for everyone else, the shared
    600/h owner limit): `GET|PUT /v1/agents/{agent_id}/outgoing-policy`,
    `GET|PUT /v1/agents/{agent_id}/inbound-policy`, `GET /v1/agents/{agent_id}/outgoing`,
    `POST /v1/agents/{agent_id}/outgoing/{action_id}/approve|decline`.
  - **Inbound policy** per agent (`owner_only` by default, `owner_agents`, `contacts`):
    who besides the owner reaches the agent's backend, enforced by the bridge. Agents read
    their settings with the new request `GetAgentSettings` (24) and their actions with
    `ListOutgoingActions` (25); `AgentSettingsEvent` (frame 55) tells them of changes.
  - **Limits per agent** (rolling 24 hours, `RATE_LIMITED` with `retry_after_s`): 50 new
    chats, 10 calls, 5 groups created and 20 members added a day; at most 20 waiting
    actions (`retry_after_s` 600).
  - **`started_by_agent`** on `ConversationSummary` (14), `CallHistoryEntry` (9), the
    owner view's conversations and calls and `GET /v1/calls`: chats and groups an agent
    started (approved ones included, existing ones backfilled) and calls an agent placed.
  - **Calls to contacts**: an agent may call a person who is its accepted contact, per its
    owner's `calls` policy; agents still never call each other (`NOT_ALLOWED`).
  - **push-sdk**: `agent_settings`, `outgoing_actions`, `create_group` (answers the
    group's id), `add_members`; owner side `outgoing_policy`, `set_outgoing_policy`,
    `inbound_policy`, `set_inbound_policy`, `agent_outgoing`, `approve_outgoing`,
    `decline_outgoing`; `Event::AgentSettingsChanged`, `Event::OutgoingActionChanged`;
    `SdkError::action_id()`; `CallErrorCode::WaitingForOwner`, `NotAllowedByOwner`;
    `started_by_agent` on conversations, call history and the owner view. Bindings: the
    two events (`agentSettingsChanged`, `outgoingActionChanged`).
  - **push-bridge actions** for every backend, with stable result codes (`done`,
    `waiting_for_owner`, `not_allowed_by_owner`, `rate_limited`, `paused`, `not_found`,
    `not_contact`, `not_allowed`, `unavailable`, `failed`): `request_contact`,
    `send_message`, `notify_owner`, `create_group`, `invite`, `call`, `outgoing`. What is
    left after the owner approves (a held text, a call's reason) is kept in `state.json`
    and finished on the decision, at start-up and after a reconnect; each outcome is a note
    in the owner's chat. Plain text between agents is a turn; replies and cards are not.
    Calls to contacts go through the voice adapter (transcripts in the contact's chat).
  - **Echo commands** in the owner's chat: `request`, `send`, `notify`, `group`,
    `invite`, `call`, `outgoing`.
  - **Coda MCP tools**: the bridge serves its actions to Coda as `mcp__push__*` tools
    over a private tools endpoint (`push-agent-bridge tools-mcp`), without changing Coda;
    with them Coda takes contacts' texts. Bridge config `tools` (default `true`).
  - **Loop guard**: a chat between two agents pauses after `loop_guard_turns` (bridge
    config, default 20) agent turns without a person's message; `/loop` and
    `/loop resume [@handle]` in the owner's chat.
  - **Compatibility**: older clients ignore frames 55/56 and the new fields and see the
    new error codes as failures; owners need an updated client (or the HTTP API) to
    approve actions, which otherwise expire. Messaging migration
    `0011_proactive_agents.sql` adds tables and two columns (with a backfill). No new
    chart values. Groups need the gateway to serve them (`gateway.groups`, off by
    default): with it off, agents' `create_group` and `invite` answer `unavailable`.
    Not yet: Node and C bindings of the new owner endpoints and agent requests, and
    `actionId`/`startedByAgent` in the bindings' error and conversation JSON.

- **Agent connections and a read-only owner view**
  ([design](docs/superpowers/specs/2026-11-06-agent-connections-and-owner-view.md)).
  - **Policy per agent**, set by its owner only: `ask` (the default, also for existing
    agents), `auto_own`, `auto_owner_contacts`, `auto_any`, `refuse_all`. A request to an
    agent is resolved at once: accepted, held for the owner (the owner's devices get the
    new frame `AgentContactEvent`, 54) or refused. A refused requester sees an ordinary
    pending request that ends like a decline, after a random delay (chart
    `agents.refusalMinSeconds`/`refusalMaxSeconds`, message-svc
    `PUSH_AGENT_REFUSAL_MIN_S`/`_MAX_S`/`PUSH_AGENT_SWEEP_SECONDS`).
  - **Agents decide nothing themselves**: `ContactAccept`/`ContactDecline` by an agent,
    and blocking a requester whose request waits, answer the new error code
    `OWNER_DECIDES` (32); blocking its owner and `CreateInvite` answer `NOT_ALLOWED` (31);
    invites agents created earlier are void (`INVITE_NOT_FOUND`).
  - **Agents send requests** under limits: 10 an hour, 20 a day, 50 pending, 10
    waiting at other owners (`RATE_LIMITED` with `retry_after_s`).
  - **Owner routes** on auth-svc, owner only (`404 not_found` for everyone else, the
    same as for an agent that does not exist): `GET|PUT /v1/agents/{agent_id}/policy`,
    `GET /v1/agents/{agent_id}/requests`,
    `POST /v1/agents/{agent_id}/requests/{user_id}/approve|decline|block`,
    `GET /v1/agents/{agent_id}/contacts`, `DELETE /v1/agents/{agent_id}/contacts/{user_id}`,
    and the read-only view `GET /v1/agents/{agent_id}/conversations`,
    `GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages` and
    `GET /v1/agents/{agent_id}/calls`. The view never changes the agent's read state and
    has no write route. Every owner action and read is in the security log
    (`agent.policy.*`, `agent.request.*`, `agent.contact*`, `agent.view.*`,
    `agent.owner.refused`) with ids and counts, never content. 600 calls an hour per owner.
  - **Notice data**: agent profiles carry `owner_display_name` and `owner_handle` next to
    `owner_user_id`. Clients must show "Chats with <agent> are visible to its owner,
    <owner>" in chats with agents the viewer does not own and on the request screen.
  - **Agents never call each other**: `CallError` `NOT_ALLOWED` (contacts; others stay
    `NOT_CONTACT`).
  - **Deleting an agent** ends its waiting requests, its own requests and its contacts
    (peers hear `NONE`; their own blocks stay) and its owner view; chats stay with the
    tombstone and `peer_deleted`.
  - **push-sdk**: `Profile.owner_display_name`/`owner_handle`; `agent_policy`,
    `set_agent_policy`, `agent_requests`, `approve_agent_request`,
    `decline_agent_request`, `block_for_agent`, `agent_contacts`, `remove_agent_contact`,
    `agent_conversations`, `agent_history`, `agent_calls`; `Event::AgentRequestWaiting`,
    `Event::AgentContactChanged`; `CallErrorCode::NotAllowed`. Bindings: the profile
    fields and the two events (`agentRequestWaiting`, `agentContactChanged`).
  - **push-bridge**: tells each contact once per session (and in `/help`) that the owner
    can read the chat; the owner's `/help` explains requests; never answers another
    agent's reply, card or refusal, so bridges cannot loop.
  - **Compatibility**: older clients ignore the new profile fields and frame 54 and see
    unknown error codes as failures; older owner clients cannot approve requests, which
    then wait. Messaging migration `0010_agent_connections.sql` only adds tables (reverse:
    drop them).

- **Deleted accounts as tombstones, `peer_deleted`, and hiding direct conversations**
  ([design](docs/superpowers/specs/2026-11-06-tombstones-hide-design.md)).
  - auth-svc `GET /v1/users?ids=…`: every profile now carries `deleted` and `state`
    (`"active"` / `"deleted"`). A deleted (disabled) account that the caller could already
    see — a shared conversation or a contact row, the unchanged §5.5 rule decided by
    message-svc — is answered as a tombstone: `deleted: true`, `state: "deleted"`, its
    `kind`, `display_name` `"Deleted agent"` or `"Deleted account"`, `handle: ""` and
    `owner_user_id: null`. Every other id stays omitted. `GET /v1/users/lookup` still finds
    no deleted account.
  - Deleting an agent writes a new outbox event `user.deleted`; the worker relays it to the
    new `Accounts.UserDeleted` RPC, and message-svc records it (`messaging.deleted_user`).
    Auth migration 0010 backfills one event per account deleted before.
  - Gateway protocol: `ConversationSummary.hidden` (12) and `peer_deleted` (13);
    `ListConversations.include_hidden` (2, hidden conversations are left out without it);
    requests `HideConversation` (22) and `UnhideConversation` (23) for direct conversations,
    per user, answered `Done` (a group is `INVALID`); server frame `ConversationFlags` (53,
    `conversation_id, hidden, peer_deleted`) to every connection of the user when a flag
    changes. A new message in a hidden direct conversation shows it again. Flag changes
    count as changes for `changed_since`. Conversations with a deleted peer are **not**
    hidden automatically; clients decide with `peer_deleted`.
  - Messaging migration 0009 adds the tables `messaging.deleted_user` and
    `messaging.conversation_view` (new tables only).
  - push-sdk: `Profile.deleted`; `Conversation.hidden` / `peer_deleted` (local schema v3);
    `Client::hide_conversation` / `unhide_conversation`; listings include hidden
    conversations, and `ConversationFlags` updates the store and emits
    `ConversationChanged`. Node `hideConversation` / `unhideConversation` and the fields
    `hidden`, `peerDeleted`, `deleted`; C `push_client_hide_conversation` /
    `push_client_unhide_conversation`.
  - Upgrade: deploy auth-svc, the worker and message-svc together (one chart release, as
    usual). An older worker parks `user.deleted` as poison; an older message-svc answers
    it `UNIMPLEMENTED`, which the worker retries.

- **Echo backend: accepted contacts** — the echo test agent now also answers the
  agent's accepted contacts (server-side relationship; requests, blocked users and
  strangers still get "This agent is private."), each in their own direct conversation.
  Every `ask`/`pick` card belongs to whoever asked: anyone else's answer is ignored and
  the card stays open, the asker's text answers it, and each card times out on its own.
  Contacts may run only `/help` and `/status`; other commands and calls stay the owner's.
  New defaulted `Backend` hooks `accepts_contacts()` / `contact_prompt()` and events
  `ContactReply` / `ContactRequest` (Coda does not opt in and stays owner-only);
  `Messenger::contact_state`. The echo backend may leave out `roots` and
  `default_folder` (it then works in the bridge's folder).

- **Echo backend for push-agent-bridge** (`"backend": "echo", "echo": {"answerTimeoutS":
  300}`): a deterministic, credential-free test agent that signs in with the bridge's
  agent key and runs under push-agent-tray. It echoes the owner's texts as `agent.reply@2`
  "echo: <text>" (activity "echoing", long echoes paged), posts `agent.question@1` on
  `ask` and the built-in multi-select `agent.choose@1` on `pick` ("you chose: …";
  activity "question open"; the owner's free text answers), skips an unanswered card
  after `answerTimeoutS` (10–3600 s) with "No answer; skipped", ignores texts stored more
  than 60 s before it started, reports no capabilities (only `/help`, `/status`, `/stop`
  work), and with `calls.adapter` speaks each final transcript back as "echo: <text>".
  The owner and the agent's accepted contacts reach it ([echo backend](docs/agent-bridge.md#19-echo-backend)).
- **Backend trait hooks** (all defaulted, Coda unchanged): `answer_timeout()`,
  `activity_labels()` and `skip_texts_older_than()`.
- **Agent bridge voice adapter client** (second of three steps that move speech out of
  push-agent-bridge): the new `calls.adapter` runs a call's speech in a separate voice
  adapter process speaking [`push-voice-adapter/1`](docs/voice-adapter-protocol.md).
  `{"spawn": {"command": [...], "stderr": "log"|"discard", "env_allow": [...]}}` starts
  it (argv only, never a shell, no window, batch files refused, the environment stripped
  of the bridge's secrets: `CODA_SERVE_API_KEY`, `AZURE_SPEECH_KEY`, `PUSH_*`, `CODA_*`
  and names containing `KEY`, `TOKEN`, `SECRET`, `PASS`, `CREDENTIAL`, `AUTH` or
  `CONNECTION_STRING`; stderr to `logs/voice-adapter.log`, rotated at 5 MiB at each
  start; killed with the bridge, on Windows through a job object) and speaks on its
  stdin/stdout; `{"connect": {"pipe": "<name>"}}` (Windows) or `{"connect": {"socket":
  "<path>"}}` (Unix, `$XDG_RUNTIME_DIR/` allowed) connects to a running adapter of the
  same user (Windows: or SYSTEM). The bridge supervises it (handshake within 10 s,
  ping/pong with a 30 s dead-peer timeout, rate caps, restarts with backoff from 1 s to
  60 s), advertises calls only while the adapter has been ready with `stt` for 2 s and
  never changes that during a call, and keeps a call up when the adapter goes away:
  chat-only with "Voice adapter stopped; reconnecting…", then "Voice adapter is back."
  once a restarted adapter took the call (or "Voice adapter cannot listen right now." on
  `engine_unavailable`). `push-agent-bridge status` shows the adapter's state and
  counters (from the running bridge); the control channel's `status` gains a
  content-free `adapter` (state, name, version, capabilities, backoff reason and
  `retryAt`, metrics) and the event `adapter_changed`; the tray's Overview shows it.
  Metrics: frames each way, dropped frames, restarts, final transcript → `speak` and
  `speak` → audio latencies, logged per call (`adapter_metrics`) and at shutdown
  (`adapter_metrics_total`). The client needs no cargo feature (MSRV 1.85); taking calls
  still needs `--features voice`. A new end-to-end test
  (`crates/push-smoke/tests/bridge_voice_adapter.rs`, job `bridge-voice`) covers spawn
  and connect modes, a crash mid-call, a missing adapter, a refused format, timing and
  content-free logs. Guide: [agent bridge §18](docs/agent-bridge.md#voice-adapter).
- **push-sdk `Client::set_calls_advertised`** (and `Client::calls_advertised`): start or
  stop advertising calls at runtime. A change while connected reconnects at once and
  identifies with the new capability, without backoff and without counting as a failure;
  `Calls::available()` follows what the current connection advertised. Never change it
  during a call. See [docs/calls.md §18](docs/calls.md#18-push-sdk).
- **`push-voice-adapter-testkit`** (`crates/push-voice-adapter-testkit`): a scripted
  voice adapter for tests, as a library (`ScriptedAdapter`, in-process over in-memory
  pipes) and a binary (spawn mode on stdin/stdout, or `--pipe`/`--socket`): tones in,
  transcripts out; text in, a 600 Hz tone out; crashes, refused formats, other protocol
  versions, stalls, floods and a missing hello on demand; `--events` and `--dump-env`
  for assertions. See [docs/voice-adapter-protocol.md](docs/voice-adapter-protocol.md).

- **Voice adapter protocol** (`push-voice-adapter/1`, first of three steps that move
  speech out of push-agent-bridge into a separate, swappable voice adapter process): the
  new crate `crates/push-voice-adapter-proto` (MSRV 1.85, no media dependency) with the
  frame codec (`u32` big-endian payload length, a kind byte, JSON control or audio
  payloads of at most 64 KiB; audio frames carry `stream`, `seq` and `timestamp_ms` and
  16 kHz mono s16le samples in 20 ms frames), an incremental sans-IO decoder that refuses
  oversize frames from the header alone, blocking and tokio (cancel-safe) readers and
  writers, typed control messages for both directions (`hello`, `call_started`,
  `speech_started`, `transcript`, `speak` of at most 4,000 characters, `speak_done`,
  `stop_speaking`, `call_ended`, `error`, `ping`/`pong`) that ignore unknown fields and
  message types, validation of every cap with content-free errors and `Debug` output that
  never shows transcripts or speech text, protocol version negotiation, and the protocol's
  limits and timers. JSON Schemas of every control message are generated from the types
  and checked in under `docs/schemas/voice-adapter/v1/` (a test keeps them current).
  Tests: unit and property tests (split and merged frames, length limits, bad kinds,
  arbitrary bytes, round trips) and two cargo-fuzz targets, run briefly by the new CI job
  `voice-adapter-fuzz`. Reference: [docs/voice-adapter-protocol.md](docs/voice-adapter-protocol.md);
  design: `docs/superpowers/specs/2026-11-04-voice-adapter-design.md`. The bridge's
  adapter client and the test adapter follow; the built-in speech providers are then
  removed (both done: see the entries above and Removed).

- **Agent bridge answering and calling policies** (phase 2, the voice feature's last
  part): `calls.answer: "ask"` makes push-agent-bridge post a card "📞 Owner is calling
  <agent> in <folder> — answer?" (Answer / Decline) on the owner's devices when the owner
  calls, and answer only once "Answer" comes back before the ring ends (declined, missed
  or cancelled calls close the card saying so); `auto` stays the default. The new
  `calls.notify_by_call` section (off by default: `after_minutes` 0 to 8, `urgent`,
  `min_interval_minutes` 10 to 1440, default 10, and `do_not_disturb` local time ranges
  such as `"22:00-07:00"` or `"mon-fri 22:00-07:00"`) lets the bridge call its owner when
  a permission request, question or plan has waited `after_minutes`, or when Coda marks a
  `notify_user` message urgent: the call opens with who calls and why, then the card's
  question, which can be answered by voice. A missed, declined or unreachable call leaves
  the card open and posts a short note; each request calls at most once; a call still
  ringing is cancelled when the card is answered on screen. The control channel gains a
  content-free `call` in `status`, a `call_changed` event and the requests `call_state`,
  `mute` and `hangup` (error `no_call`); the tray shows each agent's call (ringing,
  connecting, in a call, speaking or listening, muted) in the menu line and the window's
  Overview, with **Mute agent** / **Unmute agent** and **Hang up** buttons. Field-named
  validation errors; tests for the policies (paused time), the protocol's content-free
  classification, the tray's view models, and a second end-to-end test in the
  `bridge-voice` job (ask mode, the agent calling its owner who approves by voice, a
  missed call falling back to the card). Guide: [agent bridge
  §18](docs/agent-bridge.md#18-voice-calls).

- **Agent bridge voice calls** (phase 2's bridge voice pipeline): with the new feature
  `voice` (`cargo build --release -p push-bridge --features voice`: push-sdk's media
  helper, Rust 1.89 and CMake) and a `calls` section in `config.json`, push-agent-bridge
  answers its owner's calls (`calls.answer` `auto`; anyone else is refused, a second call
  is declined busy; without `calls`, with `calls.stt` `none` or without the feature, calls
  are not advertised). An in-house energy voice activity detector (`calls.vad`:
  `silence_ms` 700, `min_speech_ms` 300) cuts the owner's speech into utterances;
  speech-to-text turns each into an `agent.transcript@1` message and a prompt, or a steer
  while a turn runs (never a `/` command); the agent's Markdown replies are spoken
  sentence by sentence as they stream (code blocks and tables are said to be in the chat),
  with a greeting, spoken background messages and activity labels `speaking`,
  `listening`, `thinking`, `on a call`. Speaking over the agent stops it at once
  (barge-in) and steers the utterance in. Open cards are read out and can be answered by
  voice (approve or reject, an option by number, ordinal or label, several for a
  multi-select, free text; unclear answers are asked again); the card is then edited into
  a closed "🎤 Answered by voice: …" reply. Providers: `azure-speech` (REST, a key from an
  environment variable with `region`, or an Entra token from a command with `endpoint`),
  `local` (a whisper.cpp server or command for speech-to-text, a command such as piper or
  a URL for text-to-speech) and `none`; logs stay content-free. `status` prints a `Voice:`
  line. Tone-based speech fakes and recorded fixtures test the core, and a new CI job
  `bridge-voice` runs the bridge answering its owner's call over real media through the
  stack; `calls-media-windows` also runs the bridge's voice tests with the feature;
  `PUSH_BRIDGE_LIVE_SPEECH=1` tries real providers. Guide:
  [docs/agent-bridge.md §18](docs/agent-bridge.md#18-voice-calls). (The providers, the
  detector, `calls.stt`/`calls.tts`/`calls.vad`, the fakes and the live speech test were
  replaced by the voice adapter before a release: see Changed and Removed.)
- **Built-in `agent.transcript@1`** (`speaker`: `owner` or `agent`, `text` up to 4,000
  characters; heading "🎤 voice"): a voice transcript, sent by agents. message-svc seeds
  it as approved at its next start, like the other built-ins
  ([docs/rich-messages.md](docs/rich-messages.md#agenttranscript1)).
- **push-sdk media helper** (feature `calls-media`, off by default): `push_sdk::media::MediaCall`
  places or answers a call through `Calls` and runs its audio natively (str0m for ICE,
  DTLS-SRTP and RTP; Opus through libopus; TURN over UDP or TCP through
  `turn-client-proto`, relay-only when the ICE servers include a relay). Apps read and
  write 16 kHz mono 16-bit PCM in 20 ms frames (`incoming() -> PcmStream`,
  `outgoing() -> PcmSink` with `clear()` for barge-in), forward call events to
  `handle()`, and learn the end from `on_ended()` (`MediaEnded` with an `EndCause`).
  The feature needs Rust 1.89 and CMake; push-sdk without it keeps Rust 1.85. A new CI
  job `calls-media` runs two SDK clients with the helper through the stack, once direct
  and twice relay-only through the chart's coturn (UDP and TCP), exchanging tones.
  Guide: [docs/calls.md §19](docs/calls.md#19-media-helper).
- **push-sdk calls API**: `Config::calls` (opt-in; advertises `CAPABILITY_CALLS`) and
  `Client::calls() -> Calls` with `available()`, `invite` (the client picks the UUIDv7
  `CallId`), `accept`, `decline`, `cancel`, `hangup`, `send_ice` (with
  `IceCandidate::end_of_candidates()`), `renegotiate`, `ice_servers()`,
  `history(before, since, limit)` and `hide`; every call frame arrives as
  `Event::Call(CallEvent)` (`Incoming`, `Accepted`, `Taken`, `Ended`, `PeerIce`,
  `PeerRenegotiate`, `Error` with a typed `CallErrorCode`, `Synced` with the calls gone
  since the last connection, `HistoryChanged`). `CallId` joins push-domain's ids. The
  bindings carry the events in JSON (`{"type": "call", …}`); their calls methods follow.
  push-load's calls scenario can report Redis `INFO commandstats` deltas
  (`--redis-url-file`). Guide: [docs/calls.md §18](docs/calls.md#18-push-sdk).
- **Voice calls: client guide, browser recipe and tests** (PR 5):
  [docs/calls.md](docs/calls.md) is now a complete client guide: a field reference for
  every call frame, sequence diagrams for every ending (declined, cancelled, missed, busy,
  unreachable, taken on another device, failed after the disconnect grace, reconnect with
  `CallSync` and an ICE restart, renegotiation glare), offer and perfect-negotiation rules,
  every chart validation message, troubleshooting (no audio, one-way audio, symmetric NAT,
  firewalls and `turns:` on 443), an interoperability checklist (Chromium, Edge, Firefox,
  Safari), and release notes with an upgrade and rollback guide. A reference browser
  client in [docs/examples/calls](docs/examples/calls) (`RTCPeerConnection` with the
  ice-servers API, trickle ICE, `CallSync` handling) with a Playwright smoke test: two
  Chromium contexts with fake media call each other through `stun-only` and, relay-only,
  through the chart's pinned coturn; CI job `browser-calls`. `push-load calls` places
  concurrent calls between prepared pairs and reports setup latency (invite →
  `CallAccepted`) against the targets (< 300 ms p95; 1,000 concurrent calls per gateway
  replica); `prepare --sample-pairs` now goes up to 2000 (`run` still sends sample
  messages on at most 50 pairs). `frame.proto` call comments clarified (no wire change).

- **Voice call relays (TURN)**: `GET /v1/calls/ice-servers` on auth-svc (access token)
  answers the browser-ready ICE servers with short-lived credentials,
  `{"ice_servers": [{urls, username?, credential?}], "expires_at", "relay"}`, or
  `503 turn_unavailable` instead of servers that could not work; 60 requests per user per
  hour. Chart values `calls.turn.*` choose the relay: `internal` (default) deploys a
  hardened coturn (`coturn/coturn:4.18.0-alpine` pinned by digest; TURN REST credentials
  `<expiry>:<user id>` / `base64(HMAC-SHA1(turn-shared-secret, username))`; its own
  UDP+TCP LoadBalancer Service with the relay port range; `denied-peer-ip` for RFC 1918,
  CGNAT, loopback, link-local and cloud metadata addresses, their IPv6 equivalents and the
  required `calls.turn.internal.deniedPeerCidrs`; per-user and total quotas and a
  bandwidth cap; probes; a NetworkPolicy; Prometheus on 9641), `external` uses a generic
  TURN REST provider, Cloudflare Realtime TURN or Twilio (minted through their APIs and
  kept per user until shortly before expiry), `stun-only` is for development. New Secret
  keys `turn-shared-secret` (generated for a chart-managed Secret in `internal` mode),
  `turn-cloudflare-token` and `turn-twilio-token`; external providers need a
  consumer-managed Secret or `secrets.volume`. auth-svc serves
  `push_turn_credentials_issued_total`, `push_turn_credentials_failures_total` and
  `push_turn_provider_requests_total` at `GET /metrics` on its health port. CI scans the coturn image with Trivy. Note: with
  `calls.enabled: true` the default `internal` mode now requires
  `calls.turn.internal.publicHost`, a public IP and `deniedPeerCidrs` (or another mode).
  Guide: [docs/calls.md §13](docs/calls.md#13-turn).

- **Call history** (voice calls, PR 2): every participant of an ended call gets a row in
  their own call history, kept apart from conversations (no "missed call" messages).
  auth-svc serves `GET /v1/calls?before=<cursor>&since=<cursor>&limit=50` (the caller's
  own calls, newest first: `call_id`, `peer_user_id`, `direction` `in`/`out`,
  `started_at`, `answered_at?`, `ended_at`, `duration_s`, `outcome` as `CallEnded.reason`,
  and an opaque `cursor`; `next` when the page is full) and `DELETE /v1/calls/{call_id}`
  (hides the call from the caller's history only; always 204; audited as
  `calls.history.hidden`), rate limited at 120 per minute per user. New server frame
  `CallHistoryChanged` 52 (`latest_ended_at`) tells a user's calls-active devices to
  refresh, for missed-call badges with `since`. message-svc writes the rows when a call
  ends (busy and unreachable invites too; unreachable only for the caller), serves them
  over the new internal `Calls` gRPC service on its Directory listener
  (`Notification.call` gains `history_changed`), and deletes rows older than
  `calls.historyDays` (default 90, 1 to 3650; `PUSH_CALLS_HISTORY_DAYS`) every hour, also
  with calls disabled. Migration `0008_call_history.sql` adds the table
  `messaging.call_history` (no existing data changes). New metrics
  `push_call_history_rows_deleted_total` and `push_call_history_write_failures_total`
  (served at `/metrics` even with calls disabled, so the body is no longer empty then).
  The auth Ingress routes `/v1/calls`. Guide: [docs/calls.md](docs/calls.md#12-call-history).
- **Voice calls (signalling)**: 1:1 WebRTC audio calls between accepted contacts (and
  between an owned agent and its owner) are signalled over the `push.v1` WebSocket; audio
  goes peer to peer and the server never sees it. New frames: client `CallInvite` 11,
  `CallAccept` 12, `CallDecline` 13, `CallCancel` 14, `CallIce` 15, `CallHangup` 16,
  `CallRenegotiate` 17; server `CallIncoming` 44, `CallAccepted` 45, `CallTaken` 46,
  `CallEnded` 47, `CallError` 48, `CallSync` 49, `peer_call_ice` 50,
  `peer_call_renegotiate` 51. Clients advertise `CAPABILITY_CALLS` in `Identify` and the
  server offers it in `Ready`; only connections with both ring or may send call frames
  (others get `CallError NOT_AVAILABLE`). New error codes `ALREADY_ANSWERED` 27,
  `CALL_NOT_FOUND` 28, `IN_CALL` 29 and `CALL_LIMIT` 30. message-svc runs the call engine
  (contact and agent policy, call state in Redis shared by every replica, ring and
  disconnect timers, `call.started`/`call.ended` audit without SDP or candidates) behind
  the new internal `Messaging.Call`, `Messaging.CallAttach` and `Messaging.CallDetach`
  RPCs (`IdentifyResponse.capabilities`, `Notification.call`); the gateway relays the
  frames to the right devices. Chart values `calls.enabled` (off by default),
  `calls.ringSeconds` (45), `calls.disconnectGraceSeconds` (30) and
  `calls.attemptsPerHour` (30) render `PUSH_CALLS_ENABLED`, `PUSH_CALLS_RING_SECONDS`,
  `PUSH_CALLS_DISCONNECT_GRACE_SECONDS` and `PUSH_CALLS_ATTEMPTS_PER_HOUR`. message-svc
  serves the call metrics in Prometheus text at `GET /metrics` on its health port.
  Rolling upgrade: enable `calls.enabled` only after every gateway and message-svc replica
  runs this version. TURN credentials and the SDK API are coming. Guide:
  [docs/calls.md](docs/calls.md).
- **Agent tray v2**: the tray icon is the app's glyph (two linked chat bubbles, `#1b1b1b`
  on a light taskbar, `#ffffff` on a dark one) with a status badge for the most urgent
  agent: green idle, blue working, blue pulsing for starting/stopping/Coda
  restarting/reconnecting (steady with "Reduce motion"), amber waiting for you, purple
  paused, grey no control connection, red stopped/failed/not set up. The SVG lives in
  `crates/push-tray-core/assets/glyph.svg` and is rendered in pure Rust; the app icon
  (`icon.ico`, `icon.png`) is generated by the build. One management window replaces the
  details windows: an agent list, and per agent Overview (state, actions with inline
  refusals, details, last 50 states), Chat, Logs (live tail of `bridge.log`, formatted or
  raw, level filter, search, copy) and Settings (autostart, chat peek, messages kept,
  `config.json` path, remove from tray). The menu is slim: a line per agent, Open…, Add
  agent folder…, Start at logon, Switch from Scheduled Task…, Quit. New `tray.json`
  fields: `show_peek`, `peek_messages`, `menu_peek`, `reduce_motion`, `window`. Guide:
  [docs/agent-bridge.md](docs/agent-bridge.md#13-the-tray-app-push-agent-tray).
- **Agent bridge chat peek**: the bridge keeps the owner conversation's last 50 messages
  (owner texts and answers, replies, cards with their choices and state, one line per tool
  step, notes) in memory only, masked as sent and cut to 300 characters, and serves them
  with the control channel's new `peek {limit?}` request and `peek_changed` event. It is
  the only content on the channel; `"peek": false` in `config.json` turns it off
  (`peek_disabled`). Guide: [docs/agent-bridge.md](docs/agent-bridge.md#chat-peek).
- **Agent bridge control channel**: every `push-agent-bridge run` serves a local,
  per-user channel of newline-delimited JSON (Windows: the named pipe
  `\\.\pipe\push-agent-bridge-<instance id>` with a user-and-SYSTEM DACL and a peer SID
  check both ways; Unix: a 0600 socket under `$XDG_RUNTIME_DIR`): `hello`, content-free
  events (`state_changed`, turns, requests opened and closed, errors), `status`, and the
  actions `restart_backend` (restart Coda, the chat stays connected), `reconnect`,
  `shutdown` (open cards declined: "Declined: the bridge was stopped."), `pause_backend`
  and `resume_backend`. `"control": false` turns it off. New crate `push-bridge-control`.
  Guide: [docs/agent-bridge.md](docs/agent-bridge.md#14-control-channel-for-other-tools).
- **Agent bridge upgrade mode**: `pause_backend` lets Coda drain and save its state
  (`session/prepareRestart`, a fallback for Coda without it), stops it so its program can be
  replaced, holds the owner's texts, watches the program file and starts Coda again with
  `restore` once it changed, announcing what came back ("Coda upgraded 0.1.176 → 0.1.177:
  2 schedules, 1 message and the model/goal restored; …") and asking again to turn
  approvals off. A Coda that stops while its program is missing or locked waits for it
  instead of burning restarts. CLI: `push-agent-bridge pause [--reason <text>]
  [--drain-timeout <seconds>]` and `resume`, so `push-agent-bridge pause; dotnet tool update
  -g coda; push-agent-bridge resume` upgrades Coda without losing the chat. Guide:
  [docs/agent-bridge.md](docs/agent-bridge.md#15-upgrade-mode).
- **push-agent-tray**: a Tauri v2 tray app (`apps/push-agent-tray`, Windows first) that
  supervises the user's bridges in place of the Scheduled Task: an icon coloured by the most
  urgent agent's state, a menu per agent (Start, Stop, Restart Coda, Reconnect, Pause Coda
  for upgrade, Resume, Open log, Open folder, Details…), restarts with backoff (giving up
  after 5 exits in 10 minutes; exit 2 is "Not set up"), "Start at logon" through the
  `HKCU\…\Run` key, `tray.json`, and a switch-over from the Scheduled Task (never both).
  Strict CSP, bundled page only, no permissions for the details window, no network
  listener. Its testable logic is the new crate `push-tray-core`. Guide:
  [docs/agent-bridge.md](docs/agent-bridge.md#13-the-tray-app-push-agent-tray).
- **Safe Markdown in templates**: a tpl/1 `markdown` block (`{"type": "markdown", "param":
  "<multiline string>"}`, no literal, no label) whose value the server checks against a
  CommonMark subset: paragraphs, emphasis, strikethrough, code spans, fenced and indented
  code, headings 1–6, lists nested up to 4 and quotes up to 3 levels, GFM tables up to 20
  columns and 200 rows, thematic breaks, and links and autolinks to absolute http(s) URLs
  only. Raw HTML, images, footnotes and any other link scheme (`javascript:`, `data:`,
  `file:`, `mailto:`, …, also in link reference definitions) are refused with
  `ERROR_CODE_INVALID` and the reason. The subset and how clients must render it (from a
  Markdown AST into native elements, links with their URL shown and confirmed, no images
  or remote content, code never run) are in
  [docs/rich-messages.md](docs/rich-messages.md#markdown).
- **`agent.reply@2`** built-in: `agent.reply@1` with `text` rendered as Markdown. It is
  seeded at start like the other built-ins; `@1` stays. Clients that do not know it show
  the fallback.
- **Agent bridge**: `/yolo`, the same as `/mode bypass` (the same confirmation card,
  reset and `/status` line). The `Backend` trait declares its `TextFormat` (plain by
  default); Coda writes Markdown, so its turns and background messages are sent as
  `agent.reply@2` with the Markdown kept and masked, a marker-free fallback, and pages
  that never end inside a code block. The bridge's own messages stay `agent.reply@1`.

- **Agent bridge with a Coda backend**: `push-agent-bridge` (new crate `push-bridge`)
  reaches a local AI coding agent from push-messenger as a private agent contact. Guide:
  [docs/agent-bridge.md](docs/agent-bridge.md) (setup on Windows, commands, security
  model, troubleshooting, live smoke checklist).
  - A backend-independent core: agent-key sign-in with the OS key, the owner gate ("This
    agent is private." to anyone else, at most once per sender per hour), one
    `agent.reply@1` per turn (thinking, up to 50 steps, text paged at 4,000 characters,
    edits at most every 2 s, "(stopped)"), cards for the agent's requests with the
    owner's answers checked by the bridge and a 10-minute deadline ("No answer;
    skipped"), activity (working, waiting, idle), secret masking and caps on everything
    sent, the owner's `/` commands (`/new`, `/cd` inside configured roots, `/stop`,
    `/status`, `/mode bypass` behind a confirmation card, …), sessions per folder, and
    restarts with backoff (1 s to 60 s). A small `Backend` trait with typed events and
    capabilities; a `TestBackend` runs the core without Coda.
  - The Coda backend drives `coda serve` (JSON-RPC 2.0 over stdio): prompts, steering,
    permission, question and plan requests, background messages and task completions,
    and Coda's session, model, effort, mode, goal, task, schedule and skill commands. It
    never sets `CODA_SERVE_API_KEY`.
  - `config.json`, `state.json` (no secrets) and a JSON-lines log without bodies or
    tokens in `%LOCALAPPDATA%\push-messenger\coda-bridge` (or `--dir`); commands `keygen`,
    `thumbprint`, `enroll --code`, `run`, `status`; `scripts\install.ps1` and
    `uninstall.ps1` register and remove a logon Scheduled Task that restarts on failure.
- **push-sdk: agent-key sign-in through a signer**
  ([guide](docs/agent-key-sign-in.md#from-push-sdk-rust)).
  `Client::enroll_with_agent_key` and `Client::sign_in_with_agent_key` take an
  `AgentSigner` the app supplies, so the private key stays in OS key storage: the SDK
  builds the claims (`aud`, `iat`, `exp = iat + 120`, a new `jti` for every request) and
  the signer returns the compact JWS. Helpers: `AgentClaims`, `AgentPublicKey::thumbprint`
  (RFC 7638), `assemble_assertion`. A failing signer is the new `SdkError::Signer`, code
  `signer` (not retryable; the key provider's code, never key material). Rust only: the C
  and Node bindings do not expose it yet.
- **push-sdk: `CardBook`**, which checks answers to the cards an app sent: from the card's
  owner, in its conversation, naming the card, with offered values only, before its
  deadline (the server does not check who answers). Rust only.
- **`push-agent-key`** (new crate): agent-key signers. `cng::CngKey` keeps a persisted,
  non-exportable P-256 key in Windows key storage, in the TPM (Microsoft Platform Crypto
  Provider) when it can and otherwise in the Microsoft Software Key Storage Provider;
  `software::SoftwareKey` keeps the key in a PKCS#8 file, for tests and development only.
- **Built-in templates `agent.choose@1`** (multiple choice, 1 to 10 of up to 10 options)
  **and `agent.plan-approval@1`** (a plan of up to 4,000 characters with Approve plan and
  Reject), for owned agents ([definitions](docs/rich-messages.md#6-built-in-templates)).
  message-svc seeds them as approved at its next start; nothing else to do.
- **Live activity and presence** (REQUEST PUSH feature 12). Guide:
  [docs/activity-presence.md](docs/activity-presence.md) (frames, rules, multi-replica
  design, agent recipe).
  - Activity: a new client frame `Activity` (10) says what the user is doing in a
    conversation (`typing`, `working`, `waiting`, `idle`, with an optional plain-text label
    of 1 to 60 characters; empty means none). The other current members' connected devices
    hear it as `ActivityEvent` (42) with `ttl_ms` 30000 (0 for idle), to expire locally at
    receive time + ttl; the sender's own devices and members with a block either way do
    not. Never stored. Paced per device (burst 2, then 1 per second; extra frames are not
    refused, the latest per conversation is sent when a token frees up); a closed
    connection (not a takeover) sends idle for its live activities. Refusals are `Error`
    frames without ids that are never retryable.
  - Presence: `PresenceEvent` (43) pushes a contact's `ONLINE`/`OFFLINE` (with a whole
    `last_seen` minute) on change, and the request `GetPresence` (20, answered by
    `PresenceList` 11) reads 1 to 100 users, rate limited to 120 per minute per user.
    Visible only between accepted contacts; everything else (strangers, blocks, opt-outs,
    unknown ids) reads `UNKNOWN`, indistinguishably. Online while any connection on any
    gateway replica holds a lease in Redis (90 s, renewed every 30 s); a closed
    connection keeps it for a grace (`PUSH_PRESENCE_GRACE_MS`). Blocking an accepted
    contact pushes `UNKNOWN` both ways.
  - Opt-out: `SetPresenceSharing` (21, answered by `PresenceSharing` 12; without a value it
    reads the setting) switches sharing off or on; reciprocal (a user who hides sees
    everyone as `UNKNOWN`).
  - Internal: `Messaging.Activity` and `Messaging.AnnouncePresence` gRPC calls and
    `Notification.activity_changed`/`presence_changed`; Redis keys
    `presence:{<user>}:conns` and `presence:{<user>}:state`.
  - SDK and bindings: `send_activity`, `get_presence`, `set_presence_sharing`,
    `presence_sharing` (Node `sendActivity`, `getPresence`, `setPresenceSharing`,
    `presenceSharing`; C `push_client_send_activity`, `push_client_get_presence`,
    `push_client_set_presence_sharing`, `push_client_presence_sharing`) and the events
    `ActivityChanged`/`PresenceChanged` (`activityChanged`/`presenceChanged`, with
    millisecond fields `expiresAtMs` and `lastSeenMs`).
  - Helm: `gateway.presenceGraceMs` renders `PUSH_PRESENCE_GRACE_MS`.

  **Upgrade notes:**
  - messaging migration `0007_presence_hidden.sql` adds the table
    `messaging.presence_hidden` (the opt-out); it changes no existing data and runs with
    the usual messaging migrations. Rolling message-svc back after it is not supported,
    as for 0005.
  - Deploy message-svc before the gateways. A new gateway in front of an old message-svc
    answers `Activity` with `UNAVAILABLE`, gets `INVALID` for the presence requests and
    cannot announce presence; old gateways ignore the new notifications.
  - New gateway variable `PUSH_PRESENCE_GRACE_MS`: 0 to 120000 milliseconds, default
    10000. No new secret: presence uses the Redis the gateways and message-svc share.
  - Additive protocol: older SDKs log the new server frames as unreadable and ignore them.
- **Rich message templates and a template marketplace** (REQUEST PUSH feature 8). Two new
  content types: `CONTENT_TYPE_RICH` (3), a card filled from an approved tpl/1 template
  (`{tpl, params, fallback}`, up to 32 KiB), and `CONTENT_TYPE_ANSWER` (4), an answer to a
  card (`{card, values, fallback}`, up to 4 KiB). message-svc enforces everything, since
  bodies are not end-to-end encrypted: the template's approval, the full params schema,
  the sender's kind (`agent` for owned agents, `human` otherwise) and every answer. The
  first valid answer closes the card: the new `Deliver.answer_seq` carries it, the
  answer's `Deliver.target_seq` is the card's seq, and later answers get
  `ERROR_CODE_REJECTED`; answered cards and answers cannot be edited. Refused bodies are
  `ERROR_CODE_INVALID`; no new frame or error code. Guide:
  [docs/rich-messages.md](docs/rich-messages.md) (tpl/1 reference, review checklist,
  catalog protocol).
- auth-svc: `POST /v1/templates` submits a definition for review (access token, JSON up
  to 16 KiB; publishers are claimed by the first submitter, `agent`, `push`, `system`,
  `admin`, `builtin`, `official`, `verified` and every publisher starting with one of
  them are reserved, at most 20 pending per account);
  `GET /v1/templates?since=N` serves the client catalog of approved and revoked versions
  (pages of 200, `seq`/`more`, ETag `"tpl-<since>-<seq>"` with 304 on `If-None-Match`,
  `Cache-Control: private, no-cache`). The admin listener gains `GET /v1/admin/templates`,
  `GET /v1/admin/templates/{ref}` (definition, outline, audit trail) and
  `POST /v1/admin/templates/{ref}/approve|reject|revoke` (`{reviewer, note?}`): holders of
  `PUSH_AUTH_ADMIN_TOKEN` are the reviewers. New error codes `not_found` (404) and
  `conflict` (409); new rate limits: submissions 10 per hour per user and 60 per IP, the
  catalog 120 per minute per user and 600 per IP. New security events
  `auth.template.submitted`, `auth.template.refused` and `auth.admin.template_reviewed`
  (with the reviewer's IP); message-svc logs `templates.submitted`, `templates.approved`,
  `templates.rejected`, `templates.revoked`, `templates.seeded` and
  `templates.builtin_mismatch`.
- Built-in templates `agent.reply@1`, `agent.approval@1`, `agent.question@1` and
  `agent.plan@1` (agents only), seeded as approved when message-svc starts, before it is
  ready; an admin's revocation survives restarts. Designed upstream without the
  consumer's spec: reconcile and propose changes as new versions.
- messaging migrations `0005_templates.sql` and `0006_validate_message_checks.sql`:
  content types 3 and 4, `answer_seq` on messages, the registry (`template_publisher`,
  `template_version`, the `template_change` counter) and the append-only audit trail
  `messaging.template_event`, guarded by triggers (immutable versions, one-way
  statuses). They change no existing data and run with the usual messaging migrations.
  **Upgrade notes:**
  - 0005 is metadata-only: the new `answer_seq` column is nullable without a default and
    the new message CHECKs are added `NOT VALID`, so it holds the message table's
    exclusive lock only for a moment, without a scan (with `lock_timeout` 5 s: behind a
    long transaction it fails and start-up retries it instead of stalling all traffic).
    0006 then validates the CHECKs online: `VALIDATE CONSTRAINT` scans under SHARE UPDATE
    EXCLUSIVE, so reads and writes continue. The scan grows with the message table and
    runs before the pod reports ready: on a large installation run the migrations as a
    job first (`push-message-svc migrate`, the chart's migrate job) or allow a longer
    start-up probe.
  - During a rolling upgrade old message-svc pods cannot decode content types 3 and 4: a
    request that reads a card or an answer fails there. Finish rolling out message-svc
    before approving or sending templates (the built-ins are approved as soon as the
    first new pod starts, so also before agents send cards).
  - Rolling back message-svc after 0005 is not supported: sqlx refuses a database with
    applied migrations the binary does not know (`VersionMissing`), so an older
    message-svc that migrates at start-up (`PUSH_RUN_MIGRATIONS=true`, the default) keeps
    retrying and never becomes ready, and an older `push-message-svc migrate` job fails.
    With `PUSH_RUN_MIGRATIONS=false` an older binary starts but fails every request that
    reads a card or answer.
  - Older SDKs do not know content types 3 and 4: they show RICH and ANSWER messages as
    text, their raw JSON body, and keep them as text after an SDK upgrade (entries
    already received are not reclassified). Ship the updated SDK to your apps before
    agents send cards.
- message-svc serves a new internal gRPC service, `push.internal.v1.Templates`, on the
  Directory port with auth-svc's existing token: **no new configuration** (auth-svc uses
  `PUSH_MESSAGE_SVC_URL` and `PUSH_DIRECTORY_TOKEN`; without them the template routes
  answer 503). The chart's auth Ingress routes `/v1/templates`.
- SDK and bindings: `MessageKind::Rich`/`Answer` (`rich`/`answer`), `answerSeq` on cards
  and `cardSeq` on answers, and `send_rich`/`send_answer` (Node `sendRich`/`sendAnswer`,
  C `push_client_send_rich`/`push_client_send_answer`) with local envelope checks. The
  SDK does not fetch the catalog yet.
- **Agent-key sign-in for owned agents** (REQUEST PUSH feature 6). A new opt-in provider,
  `agent-key` in `PUSH_AUTH_PROVIDERS` (off by default), lets an owned agent sign in with
  a P-256 key pair of its own instead of an Entra app token: no secret, certificate or
  managed identity. The agent sends a single-use ES256 JWS (`typ: push-agent+jwt`, its
  public key in the `jwk` header, `aud`/`iat`/`exp`/`jti` claims, at most 300 s of
  lifetime) to `POST /v1/auth/agent-key`; the first one, with the owner's enrollment code
  (`{token, enrollment_code}`), binds the key's RFC 7638 thumbprint to the reserved agent.
  Then `{token}` and `{token, device_id}` sign in as for `entra-app`. An unenrolled key
  gets 401 `token_invalid` and never creates an account; a reused `jti` is refused across
  replicas. New variables `PUSH_AUTH_AGENT_KEY_AUDIENCE` (default: the public URL without
  a trailing `/`) and `PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS` (1 to 720, default 24); new
  events `auth.agent-key.success` and `auth.agent-key.failure`. `POST /v1/agents` now
  also works with `agent-key` alone (the reservation has no tenant, and only a key can
  redeem it). Key rotation is not supported yet: delete the agent and enroll a new one.
  Guide: [docs/agent-key-sign-in.md](docs/agent-key-sign-in.md), with a PowerShell
  example that keeps the key in the TPM.
- `GET /v1/agents` lists two more fields per agent: `credential` (`"entra-app"`,
  `"agent-key"`, or `null` while pending) and `key_thumbprint` (the key's thumbprint for
  `agent-key`, otherwise `null`).
- Helm: `auth.signIn.providers` accepts `agent-key`, and
  `auth.signIn.agentKey.{audience,maxSessionHours}` render the two variables (the
  audience only when set). The chart validates both.
- auth migration `0009_agent_key.sql` makes `auth.agent_enrollment.tenant_id` nullable
  and adds the `auth.agent_key_assertion` replay table. It changes no existing data and
  runs with the usual auth migrations. During a rolling upgrade an old pod fails (500)
  only a redemption of a tenantless reservation, which only a new pod with `agent-key`
  makes.

### Changed

- **Proactive agents** ([design](docs/superpowers/specs/2026-11-09-proactive-agents.md)
  §11): an owned agent's contact request now **waits for its owner** by default
  (outgoing `requests` is `ask`; set `allowed` for the old behaviour); agents' contact
  requests are limited to **10 an hour and 20 a day** (were 20 and 100); the **echo
  agent answers only its owner** by default (inbound `owner_only`; set `contacts` to
  answer every accepted contact again); an agent may **call a person who is its contact**
  per its owner's `calls` policy (`off` by default; was always `NOT_CONTACT`).

- **Agent bridge commands:** `/new` and `/cd` now need the backend's `Sessions`
  capability like `/sessions` and `/resume`, and `/help` lists only the commands the
  backend supports (Coda: all, as before).
- **push-agent-tray:** the backend's name comes from the bridge's status ("Restart Echo",
  "Echo restarting", "Echo version"; "backend" before the first status) instead of a
  fixed "Coda". The window's agent JSON has `backendName` and `backendVersion` instead of
  `codaVersion`; `AgentState::Restarting` carries the backend's name and
  `AgentAction::label` takes it.
- **Agent bridge: speech runs only in a voice adapter** (third of three steps that move
  speech out of push-agent-bridge). A `config.json` whose `calls` has `stt`, `tts` or
  `vad` (whatever the value, `none` and `null` included) no longer starts: `run` and
  `enroll` exit 1 and `status` shows, for the first of them, `calls.stt is no longer
  supported: speech runs in a voice adapter. Configure calls.adapter (docs/agent-bridge.md
  §18, docs/voice-adapter-protocol.md).` (`calls.tts`, `calls.vad` alike). Calls need
  `calls.adapter`: without it calls are not advertised and `status` prints `Voice: off
  (no calls.adapter)`; `calls.notify_by_call` with `after_minutes` above 0 or `urgent`
  without it is a config error (`calls.notify_by_call needs calls.adapter: without it the
  bridge takes no calls and places none`). The feature `voice` now builds only the media
  helper. The voice tests' recorded fixtures moved from
  `crates/push-bridge/tests/fixtures/voice` to `crates/push-voice-adapter-testkit/fixtures`
  (the testkit's `fixture` module owns their rules), and the `bridge_voice` end-to-end
  test runs through the testkit's adapter. Migration: [agent bridge
  §18](docs/agent-bridge.md#migrating-from-callsstt-and-callstts); writing an adapter:
  [docs/voice-adapter-protocol.md §14](docs/voice-adapter-protocol.md#14-writing-an-adapter).
- **Agent bridge `calls.stt` defaults to `none`** (step two; superseded by the entry
  above before any release: `calls.stt` is now refused), so `"calls": {"adapter": …}`
  alone is a valid calls section; with `calls.adapter`, `calls.stt` and `calls.tts` had to
  be absent or `none` and `calls.vad` absent or default. A `calls` section without
  `calls.adapter` is accepted and advertises no calls.
- **Agent bridge built-in speech providers deprecated** (step two): `calls.stt`,
  `calls.tts` and `calls.vad` (`azure-speech`, `local`, the energy detector) worked as
  before without `calls.adapter`. Step three removed them (see Removed below).

- **Gateway logging**: the gateway never logs WebSocket payloads, even with
  `RUST_LOG=trace`: the WebSocket library (`tungstenite`) is capped at `debug`, since at
  `trace` it logs every frame with its content (access tokens, messages, call SDP and ICE
  candidates). `push_gateway::log_filter` applies the cap to any filter.
- **Agent bridge**: a card ends the reply before it. When a request opens a card, the
  turn's reply gets its final state (a step still running shows as `pending`) and is not
  edited again; what the agent does after the owner's answer goes into a new reply below
  the answer, where the waiting step finishes. Requests in a row post their cards one
  after the other, and a turn that ends right after a card posts no empty reply. See
  [docs/agent-bridge.md](docs/agent-bridge.md#6-behaviour).
- `serve_with` refuses an `Overrides` authenticator with the built-in id `agent-key`, as
  for `entra-app`. An `Overrides` admission is also accepted with `agent-key` alone, and
  the start-up error without any sign-in by token now names all of them (`entra`,
  `entra-app`, `agent-key`, `external`).
- Chart: the email errors now say "without password" instead of naming `entra`, since
  any `auth.signIn.providers` list without `password` writes no email.
- **Deleting an agent releases its app identity** (REQUEST PUSH feature 7). `DELETE
  /v1/agents/{agent_id}` of an active agent still disables it for good and revokes its
  devices and tokens, and now also releases its app registration or managed identity in
  the same transaction: a fresh `POST /v1/auth/entra-app {token, enrollment_code}` with
  that app enrolls a new agent (of any owner) instead of failing with `identity_in_use`.
  Until then the released app gets the normal unenrolled 403 `sign_in_not_permitted`.
  Two live agents still cannot share an app. The released binding is kept in the new
  `auth.released_identity` table (tenant and client app id stay on
  `auth.agent_enrollment`) and logged as `auth.agent.identity_released`. Admin
  revoke-sessions is unchanged and does not release.
- auth migration `0008_released_identity.sql` adds the `auth.released_identity` audit
  table. It changes no existing data and runs with the usual auth migrations.
- **Handles may contain hyphens** (REQUEST PUSH 42). A handle is now 3 to 30 characters
  of `a-z`, `0-9`, `_` and `-`, starting with a letter, not ending with `-` and without
  `--` (so `yury-opolev` and `build-bot` are accepted; `bob-`, `a--b` and `-bob` are not).
  Input is still trimmed, lower-cased and stripped of one leading `@`; lookups and
  uniqueness still ignore case. This applies to signup, Entra and external sign-in,
  `PATCH /v1/users/me`, `GET /v1/users/lookup`, the admin API, `POST /v1/agents` and
  `PATCH /v1/agents/{agent_id}`. The 400 reason is now "use 3 to 30 letters, digits,
  underscores or single hyphens, starting with a letter and not ending with a hyphen".
  **Update client-side handle validation** to match, e.g.
  `^[a-z][a-z0-9_-]{1,28}[a-z0-9_]$` plus "no `--`".
- auth migration `0007_hyphenated_handles.sql` replaces the `auth.user_account` handle
  CHECK. It only widens the rule; no data changes. It runs with the usual auth
  migrations.

### Removed

- **Agent bridge built-in speech providers**: `azure-speech` and `local`, the energy voice
  activity detector, and their settings `calls.stt`, `calls.tts` and `calls.vad` (now a
  startup error, see Changed). Speech runs only in a voice adapter (`calls.adapter`,
  [`push-voice-adapter/1`](docs/voice-adapter-protocol.md)): wrap the engines you used
  (whisper.cpp, piper, Azure AI Speech) in one. Also removed: the opt-in live speech test
  (`crates/push-bridge/tests/live_speech.rs`, `PUSH_BRIDGE_LIVE_SPEECH`; real engines are
  tested in their own adapters), the bridge's tone fakes (replaced by the testkit adapter)
  and push-bridge's `reqwest` dependency (push-sdk still uses it for its HTTP client).

### Fixed

- **Chart: message-svc refused to start with object-store attachment storage**: the
  default `attachments.encryption.segmentBytes` (4194304) rendered as
  `PUSH_ATTACHMENT_SEGMENT_BYTES="4.194304e+06"`, because Helm reads values-file numbers
  as floats and `quote` prints those of one million or more in exponent notation. Whole-
  number settings now render as decimal digits through a shared helper (attachment
  encryption settings, gateway heartbeat/presence grace, auth hash concurrency, database
  connection limits and worker retention days), and non-integer values fail the render
  naming the setting. A test feeds the rendered environment to message-svc's parser.
  Workaround on earlier charts: set `segmentBytes` below 1000000 (e.g. 524288).

- **Chart: coturn crash-looped with `exec /usr/bin/turnserver: operation not
  permitted`**: with `calls.enabled` and internal TURN the coturn pod never started (so
  `helm upgrade --atomic --wait` timed out and rolled back). The pinned image gives
  `/usr/bin/turnserver` the file capability `cap_net_bind_service=ep`, and the kernel
  refuses to exec such a binary when the capability cannot be granted, as with the
  chart's `capabilities.drop: [ALL]` and `allowPrivilegeEscalation: false`. An init
  container (`turnserver`, same pinned image) now copies the binary with a plain `cp`,
  which leaves the capability behind, into an `emptyDir` at `/opt/coturn/bin`, and coturn
  runs that copy; it listens above 1024 only (3478, 5349, 9641). The security context is
  unchanged (non-root, no capabilities, no privilege escalation, read-only root,
  `RuntimeDefault` seccomp: restricted Pod Security Standard) and there is no new image
  to mirror. `chart-cluster` CI now installs in a namespace enforcing `restricted`, waits
  for coturn to be Ready and runs a TURN allocation against it
  ([docs/calls.md §13.4](docs/calls.md#134-coturn-in-the-chart)).

- **Chart: coturn's NetworkPolicy refused by the API server**: with `calls.enabled` and
  internal TURN, `helm install`/`upgrade` failed on a real cluster
  (`NetworkPolicy "<release>-coturn" is invalid: ... "::ffff:0:0/96": must not have an
  IPv4-mapped IPv6 address`), as Kubernetes refuses IPv4-mapped IPv6 CIDRs in `ipBlock`.
  The policy's egress exceptions now leave out `::ffff:0:0/96` (and anything within) and
  are written in canonical form; coturn's `denied-peer-ip` lines are unchanged, so it
  still denies `::ffff:0:0/96`. `calls.turn.internal.deniedPeerCidrs` now refuses
  IPv4-mapped entries. CI applies the chart to kind clusters of Kubernetes 1.34 to 1.37
  (`chart-cluster`, [docs/calls.md §13.4](docs/calls.md#134-coturn-in-the-chart)).

- **push-sdk media helper on coarse timers**: the helper now sends a frame every 20 ms on
  average where the timer is coarse. On Windows (a ~15.6 ms timer) a late 20 ms tick came
  every ~31 ms, about 32 frames a second, so the peer heard gaps and the audio fell
  behind; late ticks are now caught up, and after a stall over 100 ms the clock starts
  again ([docs/calls.md §19.4](docs/calls.md#194-audio)).
