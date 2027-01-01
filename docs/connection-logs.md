# Connection logs

The gateway writes a line when a device is connected and a line when its connection ends. With them
you can find out why an app loses its connection.

- [From a visit id to its lines](#from-a-visit-id-to-its-lines)
- [The two lines](#the-two-lines)
- [Why a connection ended](#why-a-connection-ended)
- [Personal data](#personal-data)
- [For authors of apps](#for-authors-of-apps)

## From a visit id to its lines

An app can make a random id for each visit and show it to the person. The person copies it and
sends it to you. Search the gateway's log for the id:

```sh
kubectl logs -n push -l app.kubernetes.io/name=gateway --prefix --all-containers --since=24h --tail=-1 | grep 0b0f6a52-5a2e-4b0c-9a57-2f9f1c1f7b11
```

This reads every gateway pod that runs now, as the chart names them. The lines of a pod that was replaced are gone, so keep the logs in a log store if you
need older ones.

You get the connections of the visit in order. The id of one connection is in the field `connection`.

**Compare `user` and `device` too.** An app chooses its visit id itself, so a search can also find lines of
somebody who sent the same id.

An app that sends no id has no field `session`. Then search for the device's id.

The lines "connection kicked", "sync failed" and "call attach failed" hold both ids too. The security
events of the gateway do not, because they hold the IP address.

## The two lines

`device connected` comes when the app has got its `Ready`. `connection ended` comes once for each socket,
also when the device was never known. It is missing only when the gateway itself is killed.

| Field | In | What it is for | Leads to a person |
|---|---|---|---|
| `connection` | both | the id of this connection. The gateway makes it for the log only | with the other fields |
| `session` | both | the visit id of the app. Nobody checks it, so it can be wrong on purpose | when they gave it to you |
| `session_id_usable` | both | `false` when the app sent an id that is not 16 bytes. The id itself is not logged | no |
| `user` | both | the user's id, from the token | yes |
| `device` | both | the device's id, from the token | yes |
| `calls_active`, `attachments_active` | connected | what the connection can use | no |
| `ready_after_ms` | connected | the time from the opening of the socket until `Ready` was sent | no |
| `phase` | ended | how far it came: `opened`, `identifying` or `ready` | no |
| `ended_by` | ended | `server`, `client`, or `lost` when nobody said goodbye | no |
| `reason` | ended | one of the [names below](#why-a-connection-ended) | no |
| `close_code` | ended | the WebSocket close code, if there was one | no |
| `lasted_ms` | ended | the time from the opening of the socket to its end | no |
| `frames_in`, `frames_out` | ended | how many frames the app sent and got | no |
| `frames` | ended | only for `too_many_frames`: the app's frames by kind, such as `ack=101 request=4 ping=1` | no |
| `lines_left_out` | ended | how many end lines of unknown sockets were left out before this one | no |

In `frames`, `unreadable` counts frames that could not be read, and frames that only the server may
send.

A socket that never shows a good token has no `user` and no `device`. Anybody can open many of them,
so each gateway limits these end lines. It writes at most 10 a second for sockets that said nothing. It
writes 10 more for sockets whose token was refused. The next such line says in `lines_left_out` how many are missing. Lines of
known devices are never left out. The security event for a refused token has no such limit.

## Why a connection ended

| `reason` | What happened |
|---|---|
| `client_closed` | the app closed the connection. `close_code` is the code that the app sent |
| `lost` | the connection broke and nobody closed it, for example when a phone lost its network |
| `aborted` | the gateway dropped the connection because of a fault of its own. Look for an error just before it |
| `identify_timeout` | the app opened a socket and did not say who it is within 5 seconds |
| `not_identify` | the first frame was something else, or could not be read |
| `bad_token` | the access token is not valid, or a new token belongs to another device |
| `token_expired` | the access token is too old, or the app did not renew it in time |
| `token_keys_unavailable` | the gateway could not get the keys to check tokens. Look at the auth service |
| `place_taken` | the app had not said who it is when the places for such connections were full, and a newer connection took its place |
| `too_many_connections` | the device connected more than 30 times in a minute |
| `refused_by_messaging` | the message service does not accept the device. See `close_code`: 4006, the device is new and can try again soon; 4003, it was removed; 4001, it signed in before a password change |
| `messaging_unavailable` | the message service did not answer |
| `too_many_frames` | the app sent more than 100 frames at once, or more than 20 a second for long. See `frames` |
| `idle` | the app sent nothing for two and a half heartbeats |
| `frame_too_big` | a frame was over 128 KiB |
| `write_failed` | a frame could not be sent, or the app did not take it within 10 seconds |
| `device_revoked` | the device was removed while it was connected |
| `password_reset` | the password was changed while the device was connected |
| `taken_over` | the same device made a newer connection |
| `session_in_use` | the session of this agent is open in another program. The place is free once that connection has ended |
| `shutting_down` | the gateway was stopped, for example for an update |
| `protocol_error` | the app broke the WebSocket protocol |

When two things end a connection at the same time, the line names the first one.

An app that sends one `Ack` for each message, with 300 messages waiting, looks like this:

```json
{"message": "connection ended", "phase": "ready", "ended_by": "server", "reason": "too_many_frames", "close_code": 4004, "lasted_ms": 412, "frames_in": 102, "frames_out": 301, "frames": "ack=101 identify=1"}
```

## Personal data

The ids of a user and a device are personal data, also without a name. The two lines never hold
message text, names, handles, e-mail addresses, tokens, invitation codes, the user agent or the IP
address. They also leave out the text that an app sends when it closes, because it can be anything.

**The gateway does not delete its logs.** Whoever runs the server decides how long they are kept, and
sets that up where the logs are stored.

The security events of the gateway (`"target": "security"`) are other lines. They do hold the IP
address.

## For authors of apps

- Make 16 random bytes when the app opens. Send them as `session_id` in each `Identify` of that visit.
- Keep the id in memory only. Do not store it, and make a new one for the next visit.
- Show it as a UUID where a person can copy it, for example beside "Report a problem".
- Do not use it for anything else. The server decides nothing by it and does not pass it on.

The field is optional. An older gateway ignores it. The Rust SDK does not send it yet.
