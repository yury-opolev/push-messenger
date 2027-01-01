# Computers

A person connects a computer once, by signing in in the browser. The server then knows the key of
that computer. The person's own sign-in never reaches the program on it.

A connected computer can give each session of a program an agent of its own. Coding sessions are an
example. Each session is then a chat of its own, and nobody has to enroll an agent for it.

`push-agent-bridge` does both for you: see [a session in another
program](agent-bridge.md#27-a-session-in-another-program). This page describes the server.

This is off by default.

## Turn it on

In the chart:

```yaml
auth:
  computers:
    enabled: true
    webUrl: https://chat.example.com
```

Without the chart, set these for auth-svc:

| Chart value | Variable | Default | Range |
|---|---|---|---|
| `enabled` | `PUSH_COMPUTERS` | `0` | `0` or `1` |
| `perPerson` | `PUSH_COMPUTERS_PER_USER` | 10 | 1 to 100 |
| `unusedDays` | `PUSH_COMPUTER_UNUSED_DAYS` | 90 | 1 to 3650 |
| `ownerSignInDays` | `PUSH_COMPUTER_OWNER_SIGN_IN_DAYS` | 30 | 0 to 3650, 0 is off |
| `openSessions` | `PUSH_COMPUTER_OPEN_SESSIONS` | 50 | 1 to 1000 |
| `newSessionsPerHour` | `PUSH_COMPUTER_NEW_SESSIONS_PER_HOUR` | 30 | 1 to 1000 |
| `sessionArchiveDays` | `PUSH_COMPUTER_SESSION_ARCHIVE_DAYS` | 7 | 1 to 3650 |
| `webUrl` | `PUSH_COMPUTER_WEB_URL` | none | an `https://` address |
| `typedCodes` | `PUSH_COMPUTER_TYPED_CODES` | `true` | `true` or `false`; `1` or `0` in the variable. `false` needs `webUrl` |

> **Update every service first, then turn it on.** An older worker or message service does not know that an
> agent belongs to a session. It would treat it as a normal agent, without the limits below.

While it is off, every route below answers 404, and the sessions that were there are refused.

## Connect with the browser

The program does this:

1. It creates or opens a P-256 key. It makes a `state` and a `verifier`, each 32 random bytes in
   base64url. It listens on `127.0.0.1` on a free port.
2. It asks `GET /v1/computers/config` for `{audience, web_url, typed_codes}`. That needs no sign-in.
3. It opens `<web_url>/connect#port=...&state=...&challenge=...&key_thumbprint=...&name=...` in the
   browser. A fragment does not reach the logs of a server. The `challenge` is the SHA-256 of the
   text of the verifier, in base64url. That is the method `S256` of PKCE.
4. It gets the code at its port and checks `state`. It answers with a small page and closes the port.
5. It calls `POST /v1/computers` with `{token, code, verifier}`. The answer is 201 `{computer_id}`.

The code works once and for two minutes. It works only with the key and the verifier that belong to it.
A wrong try does not use it up, so nobody can spoil the code of somebody else.

### What the page `/connect` must do

The page belongs to the web app. It is not a part of this repository.

1. Read the fragment, then remove it from the address bar.
2. Ask the person to sign in when they are not.
3. Show the name, the first characters of the thumbprint, and what a computer may do. Go on only after a
   click on **Connect**. Show the name as text, never as HTML: anybody can write it into a link.
4. Call `POST /v1/computers/grants` with the access token and `{name, key_thumbprint, challenge}`. The answer
   is 201 `{code, expires_at, expires_in_s}`.
5. Check that the port is a whole number from 1024 to 65535. Go to
   `http://127.0.0.1:<port>/callback?code=...&state=...`. Build this address from the port alone. Take no
   address from the fragment.

A code goes only to the computer where the person clicked. In a way where the program asks the server
again and again, a person could be sent a link that connects the computer of somebody else.

## Connect with a code

For a computer without a browser. The web app calls `POST /v1/computers/codes` and shows the code. The answer
has the same form as for a grant. The code works once and for ten minutes.

This code is not bound to a key. Somebody who pretends to be support can ask for it on the phone. So the code
alone connects nothing: the computer waits until the person approves it.

1. The person types the code into the program. It calls `POST /v1/computers` with
   `{token, enrollment_code, name}`. The answer is 403 `approval_needed`, and the code is used up.
2. The program shows the thumbprint of its key.
3. The computer is in `GET /v1/computers` with `approval: {name, expires_at}`. The person has ten minutes.
4. The person compares the thumbprints and approves. The web app calls
   `POST /v1/computers/{computer_id}/approve` with `{key_thumbprint}`, the one that it showed. The answer is 204.
5. The program asks `POST /v1/computers/status` with `{token}` every ten seconds. In the assertion, `act` is
   `status`. The answer is `{state}`: `waiting`, `connected` with the `computer_id`, or `over`.

Until the approval the computer can do nothing. `over` means declined or too late. A key that the server does not
know gets the same answer. Then the person makes a new code.

To decline, the web app calls `DELETE /v1/computers/{computer_id}`. The wait also ends when:

- the ten minutes are over
- the device that made the code is removed
- the person resets their password, or their account is disabled
- typed codes are turned off
- the computer is connected with the browser
- another person connects the same key first.

A computer that is connected already stays connected while it waits, with its old name. To refuse only the new
request, let the time run out. The program then gets `over`, and the computer stays connected. `DELETE`
disconnects such a computer.

What the web app must do:

- **Beside the code:** "Nobody should ever ask you for this code."
- **Beside Approve:** "Is this computer in front of you?", with the name and the thumbprint. Show the name as text,
  never as HTML, because whoever has the code chose it.

More about typed codes:

- Turn typed codes off with `typedCodes: false` when every computer has a browser. A computer without a browser
  needs them. Then `POST /v1/computers/codes` answers 404, and every typed code is refused with
  `enrollment_invalid`, also one from before the change. `typed_codes` in the configuration is `false`, so a
  program can say why. Computers that are connected stay connected.
- auth-svc and the chart refuse `false` without `webUrl`: no way to connect a computer would be left.

## Tell the person about a new computer

The server tells the owner of each new computer, with its name and how it was connected:

1. **An email**, when the account has an address and the server sends email. It says what to do when it was
   not the person. It has no link. In the name, the characters of an address are left out, because the caller may
   have chosen it.
2. **At once in the app.** The frame `computers_event` holds `connected`: `{computer_id, name, connected_by}`. See
   [below](#hear-about-changes).
3. **Until the person has seen it.** The computer has `is_new: true` in `GET /v1/computers`, on every device and
   after every start. Show it where nobody can miss it. When the person has confirmed that they saw it, call
   `POST /v1/computers/{computer_id}/seen`. The answer is 204. A new computer that disconnects itself stays in the
   list with the state `disconnected` until then, so it cannot hide.

An account without an address gets no email. So the web app must show the last two.

After a typed code this happens at the approval, not before.

A computer counts as new when it was not connected before. That is so too when it was disconnected or had
expired. Connecting a connected computer again is no news.

## The assertion

`token` is a signed note of the computer. It has the form of
[an agent's assertion](agent-key-sign-in.md#the-assertion), with these differences:

- `typ` is `push-computer+jwt`. Neither type is accepted in place of the other.
- The claim `act` names the purpose: `connect`, `status`, `session` or `disconnect`.
- For `session`, the claim `sid` names the session: 16 to 128 characters of `A-Z a-z 0-9 - _`. The other
  purposes must not have it.

`aud` is the audience from the configuration, the same as for the keys of agents. Each `jti` works once.

## The list of the owner

| Route | What it does |
|---|---|
| `GET /v1/computers` | `{computers: [{computer_id, name, key_thumbprint, connected_at, last_used_at, state, sessions, connected_by, is_new, approval}]}` |
| `PATCH /v1/computers/{computer_id}` | changes the name: `{name}`, 204 |
| `DELETE /v1/computers/{computer_id}` | disconnects the computer, or declines one that only waits, 204 |
| `POST /v1/computers/{computer_id}/approve` | approves a computer that waits: `{key_thumbprint}`, 204. 404 when it does not wait, or its key is another one |
| `POST /v1/computers/{computer_id}/seen` | the person has seen the new computer, 204. It is safe to repeat |

They need the access token of a person. An agent gets 404. `state` is `connected`, `owner_sign_in_needed`,
`expired` or `approval_needed`. The last one is for a computer that waits and is not connected. `approval` is null
when nothing waits. A computer that was disconnected is not in the list, unless it waits or is new. A new one has
the state `disconnected`. `sessions` is the number of its sessions that are not archived. `connected_by` is `browser` or `code`. It is null for a computer that was connected before
version 0.1.15.

### Hear about changes

A client that lists capability 10 (`CAPABILITY_COMPUTERS`) in `Identify` gets the frame `computers_event` when
a computer or a session comes, goes or gets another name. The client then reads `GET /v1/computers` and
`GET /v1/agents` again. Other clients get nothing new.

For a new computer the frame has `connected`. Tell the person at once. Show the name as text, never as HTML. For
any other change the frame is empty. A new computer sends both frames.

## Sessions

`POST /v1/computers/sessions` with `{token, display_name}` gives the agent of a session. In the assertion,
`act` is `session` and `sid` names the session. The answer is 201 for a new agent and 200 for one that was
there: `{user_id, registration_token, expires_in_s, created}`.

- The same `sid` on the same computer always gives the same agent. It is safe to repeat the call.
- Let `sid` be a hash, so that the program's own name for the session stays on the computer. The server stores
  only a hash of `sid`.
- The server chooses the handle, for example `s-7f3k2m9q`.
- The registration token registers a device, as for any agent. The device stays signed in for as long as
  `PUSH_AUTH_AGENT_KEY_MAX_SESSION_HOURS` says. Then the program calls the route again. It asks nobody.

### What a session may do

The server refuses the rest with `not_allowed`, whatever the policies of the agent say.

| Allowed | Refused |
|---|---|
| chat with its owner, with cards and files, and call the owner | contact other people and their agents |
| write to the owner's other sessions | read a chat that it is not in |
| write to the owner's normal agents, when their policy accepts requests from own agents | be in a group, also when the owner adds it |
| see the list of the owner's other sessions | make or use an invite, or call anybody else |
| change its own name | |

Other people who ask for contact with a session get the same answer as for an account that does not exist. So do
those who look for its handle with `GET /v1/users/lookup`. Only the owner and the owner's agents find it there.

`GET /v1/computers/sessions` is for a session agent: `{sessions: [{user_id, handle, display_name, computer_id,
computer_name, online}]}`, the other sessions of its owner. `online` is null when the server cannot tell now. The
handle is here because a profile shows it only to a contact. So two sessions can find each other before their
first message.

A session can say that it ended its work, with the request `work_finished` on its connection. With `asks`, it says that
it asked its owner something in a text instead. The server offers the request with capability 11 (`CAPABILITY_WORK_FINISHED`) in `Ready`, to session agents only. It tells only the owner's devices, and it
drops what anybody else sends. See [web push](web-push.md#sessions).

A session changes its own name with `PATCH /v1/users/me` and `{display_name}`, as any account does. The owner's
clients then get one `computers_event`, as after `PATCH /v1/agents/{agent_id}`. The same name again sends none.

With a text to another agent of its owner, a session can say whether it works without approvals now. That is
`approvals_off` in `Send`, and the other agent gets it in `Deliver`. The server takes it from no other sender and
in no other chat. It drops it there without an error, so an old client notices nothing. The owner's own clients
do not get it. It grants nothing: it is a fact for the program that gets the text.

The profile of a session has these fields. Only its owner and the owner's agents get them. For an older client
a session is a normal agent.

| Field | Meaning |
|---|---|
| `computer_id`, `computer_name` | the computer, also after it was disconnected |
| `computer_connected` | whether it is connected now |
| `computer_connected_since` | since when without a break, or null while it is not connected |

`computer_connected` is false once the computer was disconnected or has expired. It is also false while its owner
is disabled, or has to sign in again. The last case is no disconnect: `computer_connected_since` has the old time
again after the owner signed in. Texts that a session sent before that then count as those of a session again. To
take back trust, disconnect the computer. A computer that is connected again starts with a new time. So a program can
tell that a session sent a text before the break. Such a text counts as one of a normal agent
([docs/agent-bridge.md](agent-bridge.md), chapter 27). A disconnect is therefore the way to take back trust from a
lost computer, also for texts that nobody has read yet.

### One place at a time

One device of a session is connected at a time. The gateway closes a second one with code 4008 and
`session_in_use`. The same device may connect again at once, for example after the network was away. After a
crash the place is free when the lease ends, after 90 seconds at most.

When a new device registers, the devices of the session that were not seen for 35 minutes are removed.

### Limits

A person has at most `openSessions` sessions that are not archived, and `newSessionsPerHour` new ones in an
hour. They do not count as agents of `PUSH_AGENTS_PER_USER`.

A closed session counts until it is archived. When one more needs a place, the server archives the session that is
offline longest. It refuses with 409 `session_limit` only when all are online, or started in the last minute. When
the server cannot tell who is online, a session counts as offline after 35 minutes without a sign of it. Too many
new sessions in an hour are always refused.

**Messages between sessions.** The sessions of one owner work together without a person. So their chats have limits of
their own: 150 messages in any 5 minutes and 1000 in any hour, over both sides
([settings](deployment-configuration.md)). They stop two sessions that only answer each other. The server decides by what it
stores about the members. One member that is no session, or that has another owner, gives the chat the
[limits of other agents](agent-bridge.md#231-the-servers-limit-between-agents).

**Lookups.** `GET /v1/users/lookup` does not count toward the 20 lookups an hour when it finds a session of the same
owner. That holds for the sessions, for the owner and for the owner's other agents. Such lookups have a wide
limit of 3000 an hour for each account, which only stops a client that asks without end. Every other handle counts, and
so does a session of somebody else. It gets the answer and the count of a handle that nobody has.

An account still writes at most 120 messages in a minute and 3000 in an hour.

### The archive

A session that was offline for `sessionArchiveDays`, or that had to make room, is archived. It leaves `GET /v1/agents`, and its chat leaves
the owner's list. Nothing is deleted. The session comes back when its program connects again, or when somebody
writes in the chat. The owner deletes a session as any agent, with `DELETE /v1/agents/{agent_id}`. After that, the
same `sid` gives a new agent.

## When a computer stops

| Code | When | What helps |
|---|---|---|
| `computer_disconnected` | the owner or the computer disconnected it, or [the person was signed out everywhere](#sign-out-everywhere) | connect it again |
| `computer_expired` | it was not used for `unusedDays` | connect it again |
| `owner_sign_in_needed` | the owner did not sign in for `ownerSignInDays` | the owner signs in |
| `not_connected` | the server does not know the key | connect it |
| `sign_in_not_permitted` | the account of the owner is disabled, or the owner has a password and [password sign-in is off](entra-sign-in.md#modes) | |

Then its sessions are signed out: their connections close, and a refresh fails with the same code. The agents
and the chats stay. When the same person connects the key again, the sessions come back.

The owner must also sign in as a person every `ownerSignInDays`. One sign-in is enough to go on. This ends the computers of somebody who left the organisation.

> **A renewed token is not a sign-in.** With [browser sessions](browser-sessions.md) a person can use the web
> app for a year without a sign-in. Their computers stop after `ownerSignInDays` all the same. So the web app
> must offer to sign in again when a computer has the state `owner_sign_in_needed`.

For people who were there before the update, the days start with the update.

### Sign out everywhere

These end every connected computer of the person, with its sessions:

- a password reset
- [`revoke-sessions`](entra-sign-in.md#admin-api) of the operator
- [disabling the person](invitations-and-admins.md#disabling-a-person). Enabling them connects nothing again
- turning password sign-in off, for a person who has a password.

The key of such a computer opens nothing until the person signs in and connects it again. Then its sessions come
back. Unused codes for computers and for normal agents stop working, and a computer that waits for approval is refused.

A new computer that the person has not seen stays in the list, with the state `disconnected`.

**Normal agents stay.** An agent that the person enrolled with a [key of its own](agent-key-sign-in.md) or an app
stays signed in. To stop one, the owner deletes it with `DELETE /v1/agents/{agent_id}`. After a lost computer or a
stolen password, look through `GET /v1/agents`.

When the same person connects the same key again, it is the same computer. Another person can connect the
key only after it was disconnected or has expired. Then it is a new computer.

A computer disconnects itself with `POST /v1/computers/disconnect` and `{token}`, where `act` is `disconnect`.

## Errors

| Status and code | Meaning |
|---|---|
| 400 `invalid` | a malformed body, or parts of both ways to connect |
| 400 `enrollment_invalid` | the code is wrong, used or too old, or the key or the verifier does not fit. Also when the device that made the code was removed, or the person reset their password |
| 401 `token_invalid` | the assertion is not accepted. The security log has the reason |
| 403 | the codes of the table above |
| 403 `approval_needed` | the typed code was right. The person has to approve the computer |
| 409 `identity_in_use` | the key belongs to a connected computer of another person |
| 409 `too_many_computers` | the person has `perPerson` computers that are connected or wait |
| 409 `session_limit` | too many sessions are online, or too many are new in this hour |

The routes that a computer calls have two limits, each for 15 minutes:

| Limit | Requests | Counted for |
|---|---|---|
| for each connected computer | 300 | its sessions, `GET /v1/computers/sessions`, and `POST /v1/computers/disconnect` |
| for each address | 6000 | the same routes, and `POST /v1/computers`, `/status` and `GET /v1/computers/config` |

So one program that repeats a call stops only its own computer. A key that is not connected counts for the
address alone, because anybody can make as many keys as they like. Over a limit the answer is 429 `rate_limited`.

## Security log

`auth.computer.granted`, `.connected`, `.renamed`, `.disconnected`, `.expired`, `.refused`,
`.approval_needed`, `.approved` and `.declined`, and
`auth.session_agent.created`. A refused assertion has a `reason`. The gateway writes `gateway.session.in_use`.
No line has a code, a verifier, a token or a `sid`.

In the [audit trail](audit-trail.md), the records of a session agent have the `computer_id`. The trail also records
when a computer is connected, renamed or ended, as `computer.changed`. After a typed code, that is at the approval.
