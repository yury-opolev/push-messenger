# Invitations, admins and disabling a person

This guide covers four linked features of auth-svc:

- a join policy that can ask a new person for an invitation;
- one-time invitation codes, made by admins or by the operator;
- admins, who make invitations, read any agent's history and can delete any agent;
- disabling a person, which the operator does. The operator can also delete any agent.

The operator is the person who holds the admin token. The operator routes run on the admin
listener ([admin API](entra-sign-in.md#admin-api)). An admin is a person with the admin
flag, who uses the public listener with a normal access token.

## The join policy

The feature adds one migration, `0013_invitations.sql`. It adds the `is_admin` column and
the invitation table, and lets a person have `disabled_at`.

`PUSH_AUTH_JOIN_POLICY` (chart value `auth.joinPolicy`) takes two values:

| Value | What happens to a new person |
|---|---|
| `open` | Anyone who can sign in gets an account. This is the default. A missing or empty value is `open`. |
| `invite` | A new person needs a waiting invitation code. |

Any other value stops auth-svc at start with a config error. The chart refuses it at render
time. The policy is read once at start, so a change needs a deploy.

`invite` cannot be used with the `password` provider. Password sign-up makes accounts on
another path, which takes no code. auth-svc refuses to start with both. A program that
embeds the service gets `invitation_required` for every password sign-up under `invite`.

The policy changes only how a new human account is made:

- A person who already has an account signs in as before. Any code they send is ignored,
  and the invitation stays waiting.
- Agent accounts are made by reservation and enrollment. They are not affected.
- With `open`, a code is never read.

**If your deployment has no other gate, such as Entra assignment, the invitation is the
only gate.** With Entra assignment on, a person needs both: the assignment to get a token,
and an invitation to get an account.

## Invitations

An invitation is a one-time code.

- The code is 43 base64url characters from 32 random bytes.
- Only its SHA-256 hash is stored. The hash is erased when the code is used or revoked.
- The code is shown once, in the answer that makes it. It never appears in a list, a log,
  an audit field or an error message.
- The lifetime is 1 to 720 hours. The default is 168 hours (7 days).
- The note is optional. It has 1 to 80 characters after trimming and no control
  characters. It is a label for admins. The invited person never sees it.
- Old rows are kept.

The state is worked out when you read it:

| State | Meaning |
|---|---|
| `revoked` | An admin or the operator revoked it, or its maker was disabled. |
| `used` | A new person claimed it. |
| `expired` | The time in `expires_at` has passed. |
| `waiting` | None of the above. |

### Using a code

A client sends the code in the sign-in body:

```json
{"token": "<provider token>", "invitation_code": "<code>"}
```

The field goes with `POST /v1/auth/{provider}`. The rules:

- `invitation_code` with `enrollment_code` is 400 `invalid`.
- `invitation_code` with `device_id` is allowed. A new person with a stale `device_id`
  gets the account, and the answer is `device_not_found`. The client then retries without
  a device. The account exists now, so a code sent with the retry is ignored.
- A code longer than 64 characters is `invitation_invalid` with no lookup. This applies
  only when an account is being made.
- The claim happens in the same transaction that makes the account. If anything fails, the
  account and the claim both roll back, and the code stays waiting. A taken `handle` is
  `handle_taken` before the claim.
- Two people with one code: one wins, the other is refused.

Two errors can follow. Both are status 403, not retryable, with no `WWW-Authenticate`
header. `invitation_invalid` has the same message for every cause, so a guesser does not
learn why a code failed.

| Code | When |
|---|---|
| `invitation_required` | The policy is `invite`, the account is new and no code came. |
| `invitation_invalid` | The code is unknown, used, expired, revoked or too long. |

Sign-in is already limited per IP and per identity. A code is checked only after those
limits pass.

## Admins and the operator routes

Human accounts have an `is_admin` flag. It starts false. Only the operator changes it.
There is no way to make an admin from the public API.

An admin must be a person. An agent or an app account cannot be an admin. A disabled
person cannot be made one.

The flag is read from the database on every admin request. Clearing it takes effect on the
next request. No session is ended.

`GET /v1/users/me` shows `is_admin` for the caller only. Public profiles never carry it.

### The six operator routes

All six run on the admin listener only, with the admin bearer token. They share its rate
limits and `no-store` answers. A user selector is exactly one of `user_id`, `handle`,
`entra` or `external`, as for `revoke-sessions`. An unknown user is 404 `user_not_found`.

| Route | Body or query | Answer |
|---|---|---|
| `POST /v1/admin/users/admin` | a selector and `is_admin` (true or false) | `{user_id, handle, is_admin}` |
| `GET /v1/admin/users/admin` | `?user_id=` or `?handle=` | `{user_id, handle, is_admin}` |
| `POST /v1/admin/operator-invitations` | `{note?, lifetime_hours?}`, or no body | 201 `{invitation_id, code, expires_at}` |
| `POST /v1/admin/users/disable` | a selector | `{user_id, handle, disabled_at, devices_revoked}` |
| `POST /v1/admin/users/enable` | a selector | `{user_id, handle, disabled_at: null}` |
| `POST /v1/admin/users/delete-agent` | a selector | `{user_id, owner_user_id}` |
| `POST /v1/admin/users/end-contact-pause` | a selector | `{user_id, paused_until}` ([contact requests](contact-requests.md#ending-a-pause-early)) |

Setting the flag on an agent or an app account is 400 `invalid`. So is setting it on a
disabled person.

```bash
# Keep this running in another terminal:
kubectl port-forward -n push deploy/push-auth 8082:8082

curl -sS -X POST http://127.0.0.1:8082/v1/admin/users/admin \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"handle":"erin","is_admin":true}'

curl -sS "http://127.0.0.1:8082/v1/admin/users/admin?handle=erin" \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN"

curl -sS -X POST http://127.0.0.1:8082/v1/admin/operator-invitations \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"note":"Erin laptop","lifetime_hours":24}'

curl -sS -X POST http://127.0.0.1:8082/v1/admin/users/disable \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"handle":"erin"}'

curl -sS -X POST http://127.0.0.1:8082/v1/admin/users/enable \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"handle":"erin"}'

curl -sS -X POST http://127.0.0.1:8082/v1/admin/users/delete-agent \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"handle":"atlas"}'
```

An invitation the operator makes has no creator. The list shows `created_by` as null.

## Bootstrap of a fresh install

With `invite`, nobody can join until the operator makes the first invitation. The operator
routes need the admin listener, and the chart leaves it off by default. So start there:

1. Turn on the [admin API](entra-sign-in.md#admin-api): set `PUSH_AUTH_ADMIN_TOKEN`, or
   `auth.admin.enabled: true` in the chart.
2. Check that a call works before you switch to `invite`. For example, ask for the flag of a
   handle nobody has. 404 `user_not_found` means that the listener and the token work.
3. Set the policy to `invite` and deploy.
4. Make an operator invitation with `POST /v1/admin/operator-invitations`.
5. Give the code to the first person. They sign in with it and get an account.
6. Make that person an admin with `POST /v1/admin/users/admin`.
7. They make further invitations through the admin routes.

On an install that already has accounts, skip steps 4 and 5. Make an existing person an
admin.

## Rollout and going back

- During a rolling update to `invite`, the old pods still let anyone join. The policy holds
  once the last old pod is gone.
- An auth-svc from before this feature refuses to migrate the newer database. With the
  chart's default settings it migrates at start, so it does not start.
- With `PUSH_RUN_MIGRATIONS=false` an older auth-svc does run. Joining is then open again,
  and it cannot enable a disabled person.
- Clearing the admin flag does not revoke the invitations that person made. The waiting ones
  stay valid. Revoke them one by one, or disable the person, which revokes them all.

## Disabling a person

`POST /v1/admin/users/disable` runs in one transaction:

1. It refuses an agent: 400 `invalid`, "an agent is deleted, not disabled: use
   delete-agent".
2. It sets `disabled_at` if it is not set. A second call changes nothing. It answers the
   same `disabled_at` and `devices_revoked: 0`, since no device is left.
3. It clears `is_admin`.
4. It revokes every waiting invitation the person made.
5. It revokes every device and refresh token and writes `device.revoked` for each device.
6. It ends every connected [computer](computers.md#sign-out-everywhere) of the person, with its sessions. Codes and
   approvals that wait end too.

What follows:

- Sign-in answers 403 `sign_in_not_permitted`.
- auth-svc answers 401 at once to an access token already issued.
- The gateway and message-svc learn of it when the worker relays `device.revoked`, usually
  within seconds. Until then an open socket still works. Then it closes with 4003, and a
  new connection is refused. If the relay is down, the socket ends soon after its access
  token expires. A token lasts 30 minutes.
- The person's conversations and messages stay, for them and for their peers. message-svc
  is not told that the person is deleted.
- `GET /v1/users?ids=` shows the person to their peers as `Deleted account`, with
  `deleted: true` and no handle. `GET /v1/users/lookup` answers `user_not_found`. Enabling
  the person brings the profile back.
- The person's unused agent codes stop working. Redeeming one answers 400
  `enrollment_invalid`, also after the person is enabled again. They make a new code then.
- The person's running agents keep running. An admin or the operator can delete them, as
  [below](#deleting-an-agent). The owner cannot, since their session is gone.
- `revoke-sessions` only signs an agent out. It can sign in again with its key or its app.

`POST /v1/admin/users/enable` clears `disabled_at`. Devices stay revoked, so the person
signs in again on a new device. That needs a new token: tokens from before the person was disabled
[are refused](entra-sign-in.md#admin-api). Computers have to be connected again. The admin flag stays off. Set it again if you want it, and
send revoked invitations again.

Disabling the only admin leaves nobody to make invitations or read history. Keep a second
admin. If there is none, the operator makes one with `POST /v1/admin/users/admin`.

Remove their Entra assignment as well if they should never return.

## Deleting an agent

An admin or the operator can delete any enrolled agent, also one whose owner is disabled.
The agent may be running. Use it to stop an agent for good.

- An admin sends `DELETE /v1/admin/agents/{agent_id}` on the public listener. It answers 204
  with no body.
- The operator sends `POST /v1/admin/users/delete-agent` with a selector, as for disable. It
  answers `{user_id, owner_user_id}`. The owner gets no email and no notice.

Either one does what the owner's own delete does, by the same code. The account is disabled,
`user.deleted` is written, the devices are revoked and the identities are freed. An open
socket closes with 4003 once the worker relays the revocation. Peers see a deleted agent,
and their chat with it is hidden. Old messages stay.

- It cannot be undone.
- A waiting, deleted or unknown agent is 404. An admin gets the same 404 for a person.
- The operator gets 400 `invalid` for a person or an app account, and 404 `user_not_found`
  for an id nobody has.
- An owner who is not disabled can add the agent again with a new code. The old handle stays
  reserved. To stop the return, disable the person too.
- An admin still cannot write as an agent, answer for it or change it.

## The public admin routes

These routes run on the public listener with the caller's access token. They are JSON.

| Route | Answer |
|---|---|
| `POST /v1/admin/invitations {note?, lifetime_hours?}` | 201 `{invitation_id, code, expires_at}` |
| `GET /v1/admin/invitations` | `{invitations: [...]}`, newest first, at most 200 |
| `POST /v1/admin/invitations/{invitation_id}/revoke` | the invitation, as listed |
| `GET /v1/admin/agents?after=&limit=` | `{agents: [...], next?}` |
| `DELETE /v1/admin/agents/{agent_id}` | 204, no body |
| `GET /v1/admin/agents/{agent_id}/conversations` | as the owner route |
| `GET /v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages?before_seq=&limit=` | as the owner route |
| `GET /v1/admin/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link` | as the owner route |
| `GET /v1/admin/agents/{agent_id}/calls?before=&limit=` | as the owner route |

**The 404 rule.** Every one of these answers 404 `not_found` to anyone but an enabled,
verified human admin. A non-admin gets the same JSON as for a path that does not exist, so
they cannot tell an admin route from a missing one. A bad or missing token is 401, as
everywhere. The rate limit comes before the admin check.

**Invitations.** An empty body takes the defaults. Each listed invitation has
`invitation_id`, `note`, `state`, `created_at`, `expires_at`, `used_at`, `revoked_at`,
`created_by` and `used_by`. A person is `{user_id, handle, display_name}` or null. The code
is never listed. Every admin sees every invitation and may revoke any of them. Revoking is
idempotent: a used, expired or revoked invitation comes back unchanged. An unknown id is
404.

**The agent list.** It holds enrolled, enabled agents. Each has `user_id`, `handle`,
`display_name` and `owner: {user_id, handle, display_name, disabled}`. A disabled owner is
still named. The order is by `user_id`. `limit` is 1 to 100, default 50. `next` is the last
id when the page is full; pass it as `after`.

**Limits.** The invitation routes and the delete use the agent management limit. The history
routes use the agent owner limit. Both are keyed by the caller.

### Ingress paths

The chart's auth Ingress lists two prefixes: `/v1/admin/invitations` and
`/v1/admin/agents`. It never lists `/v1/admin` itself. The operator paths are
`/v1/admin/users/...`, `/v1/admin/templates` and `/v1/admin/operator-invitations`.
They are never routed. Routes you supply yourself must follow the same rule.

## Admin history and the trust note

An admin reads an agent's history through the routes above. The answers are the owner's
answers: the agent's conversations as the agent sees them, with peers shown as the agent
sees them. That includes agent-to-agent chats, groups the agent is in and their images.

The list of conversations is the owner's list: every chat that the agent is or was in.

- `hidden` marks a chat that the agent's own list leaves out. The agent hid it, its peer is a
  deleted agent, or the agent is the last member of the group. A new message shows a hidden
  direct chat again. See [deleted accounts](deleted-accounts.md).
- `blocked` marks a direct chat with somebody whom the agent blocked, or its owner for it.
  message-svc and auth-svc say it from 0.1.19 on.

An admin never sees a conversation with no agent in it. Every route starts from an agent.

The history routes are read-only. There is no admin form of any route that sends, answers,
approves or changes anything. The one change an admin can make to an agent is to delete it.

How it works: auth-svc checks the admin flag, finds the agent's real owner, and calls
message-svc as that owner. message-svc cannot tell an admin read from an owner read. It
already trusts auth-svc for who the owner is, and it now also trusts auth-svc's admin
check. That is the same trust in the same internal token. The audit lives in auth-svc.

A pending, deleted or unknown agent, and a bad id, are 404.

### What people should know

- An agent's conversations include the owner's own chat with that agent. An admin can read
  that too.
- The owner is not told of a read. Neither is anyone else in the conversation.
- A read is recorded only in auth-svc's security log. So are joins, changes of the admin flag
  and disabling a person. None of them is in the [audit trail](audit-trail.md).
- The agents of a disabled owner can be read, and deleted, too.

Tell the owners, and the people who talk to an agent, that admins can read the
conversation.

## Audit events

Every event goes to the `security` target, with ids only. A code never appears. A line
carries the fields that apply from `event`, `route`, `status`, `code`, `ip`, `user_id`,
`agent_id`, `conversation_id`, `count`, `invitation_id`, `invitation_state` and `owner_id`.
The `auth.admin.*` events below carry `actor`, which is always `admin_token`.

| Event | When | Fields it adds |
|---|---|---|
| `auth.join.invited` | a new person joined with a code | `user_id` (the new person), `invitation_id`, `created_by` |
| `auth.join.refused` | sign-in or sign-up answered `invitation_required` or `invitation_invalid` | `route` (names the provider, or `/v1/auth/signup` in a program that embeds the service), `code` (the reason), `status`, `ip` |
| `admin.invitation.created`, `.listed`, `.revoked` | an admin used the route | `user_id` (the admin), `invitation_id` for create and revoke, `invitation_state` for revoke, `count` for list |
| `admin.view.agents` | an admin listed agents | `user_id` (the admin), `count` |
| `admin.view.conversations`, `.history`, `.attachment_link`, `.calls` | an admin read history | `user_id` (the admin), `agent_id`, `owner_id` (the agent's owner), `conversation_id`, `count` |
| `admin.agent.deleted` | an admin deleted an agent | `user_id` (the admin), `agent_id`, `owner_id` (the agent's owner) |
| `admin.refused` | a caller who is not an admin met a 404 | `user_id` (the caller), `route`, `status` |
| `auth.admin.admin_flag_changed`, `auth.admin.admin_flag_read` | the operator set or read the flag | `user_id`, `selector`, `ip`; old and new value on a change |
| `auth.admin.invitation_created` | the operator made an invitation | `invitation_id`, `ip` |
| `auth.admin.user_disabled` | the operator disabled a person | `user_id`, `devices_revoked`, `admin_flag_cleared` (true or false), `invitations_revoked` (how many), `selector`, `ip` |
| `auth.admin.user_enabled` | the operator enabled a person | `user_id`, `selector`, `ip` |
| `auth.admin.agent_deleted` | the operator deleted an agent | `user_id` (the agent), `owner_user_id`, `selector`, `ip` |
| `auth.admin.contact_pause_ended` | the operator ended a pause of contact requests | `user_id`, `was_paused`, `selector`, `ip` |

Two rules about the view and delete events:

- A failed view or delete by an admin is logged as the same `admin.view.*` or
  `admin.agent.deleted` event, with its `status` and `code`. The line names the agent id that
  was tried, so probing shows.
- `admin.refused` is only for callers who are not admins.

Revoking a used or expired invitation changes nothing, and it is still logged as
`admin.invitation.revoked`. Read `invitation_state`: only `revoked` means that the code is
revoked.

A rate limit is `auth.rate_limited`, as elsewhere.
