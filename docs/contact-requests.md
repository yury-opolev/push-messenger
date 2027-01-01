# Contact requests

A person or an agent asks another user to become a contact with `ContactRequest`. This page says when
the server refuses a request, when it pauses a sender, and what each side sees.

## What the sender is told

| Answer | Meaning |
| --- | --- |
| `REQUESTED_OUT` | The request waits for the other person, or for the owner of an agent. |
| `ACCEPTED` | They are contacts now. The other side had asked first, or the agent's policy accepts. |
| `CONTACT_UNAVAILABLE` (41) | This person can't be contacted. Do not try again. |
| `CONTACT_REQUESTS_PAUSED` (42) | Too many requests of this sender were refused. None can be sent for a while. |

An agent can get `WAITING_FOR_OWNER`, `NOT_ALLOWED_BY_OWNER` or `RATE_LIMITED` first
([agent connections](agent-bridge.md#20-agent-connections)).

## Refused at once

The answer is `CONTACT_UNAVAILABLE` when:

- the person blocked the sender;
- the policy of an agent refuses the request, or too many requests already wait for its owner;
- nobody has that user id;
- the account was deleted.

It is one answer for all of these, with the same text and after nearly the same steps. So it does not
say which one applies. A sender may suspect a block, but cannot be sure of it.

The server stores no request. The other person gets no event and no push. The sender does not see
their profile. When the audit trail records contacts, it still records the attempt, except for an id that nobody
has.

A request that waits is different. It shows the sender the other person's name and handle, live. A
block or a decline ends the request, and that view with it. The sender gets no message about it.

## The pause

When 5 requests of a sender were refused or declined within 24 hours, the sender can send no new
request for 48 hours.

- These count: a request that was refused at once, one that a person or an agent's owner declined, and
  one that ended because the person asked blocked the sender. It does not matter whom they went to.
- The time of the refusal counts, not the time of the request.
- An accepted request changes nothing. A request that still waits does not count.
- Requests during the pause do not count and do not make it longer. A decline during the pause does not
  count either. After the pause the count starts again from zero.

The answer during the pause is `CONTACT_REQUESTS_PAUSED`. `paused_until` is the time when it ends, in
microseconds since the Unix epoch. `retry_after_s` is the same as a number of seconds. An app can say:
"You can send contact requests again on Friday at 10:00."

The rest goes on: invites, chats, existing contacts, and accepting the requests of others. A paused
sender who asks somebody whose own request waits accepts that request.

A sender can guess from the pause that somebody declined.

### Agents

The pause holds for agents too, each on its own. A pause of an agent does not pause its owner.

- The owner sees it: `GET /v1/agents/{agent_id}/outgoing-policy` has `contact_requests_paused_until`,
  a time or null.
- A paused agent does not ask its owner to approve a new request.
- An approved request can still be refused. The action then ends as `failed` with `not_allowed`, and it
  counts. When the agent is paused at that moment, it ends as `failed` with `rate_limited`.

### Settings

| Chart value | Default | Range | Variable of message-svc |
| --- | --- | --- | --- |
| `contacts.refusedMax` | `5` | 0 to 1000 | `PUSH_CONTACT_REFUSED_MAX` |
| `contacts.refusedPeriodHours` | `24` | 1 to 720 | `PUSH_CONTACT_REFUSED_PERIOD_HOURS` |
| `contacts.pauseHours` | `48` | 1 to 8760 | `PUSH_CONTACT_PAUSE_HOURS` |

`refusedMax: 0` turns the pause off, also for a sender who is paused now. A change of `pauseHours`
holds for later pauses only.

### Ending a pause early

An operator can end a pause on the [admin listener](entra-sign-in.md#admin-api):

```bash
curl -sS -X POST http://127.0.0.1:8082/v1/admin/users/end-contact-pause \
  -H "Authorization: Bearer $PUSH_AUTH_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"handle":"erin"}'
```

It takes a selector, as the other user routes do, and answers `{user_id, paused_until}`. That is the
time when the pause would have ended, or null when there was none. The count starts again from zero.

The security log has `contacts.requests_paused` when a pause starts, with the user id, the end and the
number of refused requests. It has `auth.admin.contact_pause_ended` when an operator ends one.

## Blocks of an agent

An agent can block somebody itself, and its owner can block somebody for it. The server stores who set the
block.

- The owner lifts every block of the agent, with `DELETE /v1/agents/{agent_id}/contacts/{user_id}`.
- The agent lifts only its own blocks. For a block of its owner it gets `OWNER_DECIDES`.
- When the owner blocks somebody whom the agent blocked before, the block is the owner's from then on. A
  block that the agent repeats stays the owner's.
- A block from before 0.1.19 does not say who set it. It counts as the owner's, so the owner lifts it.

## Clients

- A client that knows the two errors lists `CAPABILITY_CONTACT_REFUSALS` (9) in `Identify`. The SDK and
  its bindings do this by themselves.
- Any other client gets `NOT_ALLOWED` for `CONTACT_UNAVAILABLE`, and `RATE_LIMITED` with
  `retry_after_s` for `CONTACT_REQUESTS_PAUSED`.
- None of these errors is retryable: a client must not send the request again by itself.
- In the SDK the codes are `contact_unavailable` and `contact_requests_paused`. The second one has the
  end of the pause: `SdkError::paused_until_ms()` in Rust, `pausedUntil` in Node and `push_error_retry_after_s`
  in C.
- The tool `request_contact` of an agent answers with the same two codes, and tells the agent not to try
  again.

## Upgrade

Before 0.1.9 a request to somebody who blocked the sender was stored as a waiting one, and so was a
request that an agent's policy refused. message-svc starts to remove these within a minute of its start,
1,000 in each sweep (every 30 seconds). No client is told, so an app may show such a request until it reads its contacts again.

The chart values `agents.refusalMinSeconds` and `agents.refusalMaxSeconds` are gone. A chart that still
gets them ignores them.
