# Computers

A person connects a computer once, by signing in in the browser. The server then knows the key of
that computer. The person's own sign-in never reaches the program on it.

This is off by default. It is the base for coding sessions that each have a chat of their own.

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
| `webUrl` | `PUSH_COMPUTER_WEB_URL` | none | an `https://` address |

First update all of auth-svc, then turn it on. While it is off, every route below answers 404.

## Connect with the browser

The program does this:

1. It creates or opens a P-256 key. It makes a `state` and a `verifier`, each 32 random bytes in
   base64url. It listens on `127.0.0.1` on a free port.
2. It asks `GET /v1/computers/config` for `{audience, web_url}`. That needs no sign-in.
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
has the same form as for a grant. The code works once and for ten minutes. The person types it into the
program, which calls `POST /v1/computers` with `{token, enrollment_code, name}`.

This code is not bound to a key. Let the person compare the thumbprint in the list with the one that
the program shows.

## The assertion

`token` is a signed note of the computer. It has the form of
[an agent's assertion](agent-key-sign-in.md#the-assertion), with these differences:

- `typ` is `push-computer+jwt`. Neither type is accepted in place of the other.
- The claim `act` names the purpose: `connect`, `session` or `disconnect`.
- For `session`, the claim `sid` names the session: 16 to 128 characters of `A-Z a-z 0-9 - _`. The other
  purposes must not have it.

`aud` is the audience from the configuration, the same as for the keys of agents. Each `jti` works once.

## The list of the owner

| Route | What it does |
|---|---|
| `GET /v1/computers` | `{computers: [{computer_id, name, key_thumbprint, connected_at, last_used_at, state}]}` |
| `PATCH /v1/computers/{computer_id}` | changes the name: `{name}`, 204 |
| `DELETE /v1/computers/{computer_id}` | disconnects the computer, 204 |

They need the access token of a person. An agent gets 404. `state` is `connected`, `owner_sign_in_needed`
or `expired`. A computer that was disconnected is not in the list.

## When a computer stops

| Code | When | What helps |
|---|---|---|
| `computer_disconnected` | the owner or the computer disconnected it | connect it again |
| `computer_expired` | it was not used for `unusedDays` | connect it again |
| `not_connected` | the server does not know the key | connect it |

The owner must also sign in as a person every `ownerSignInDays`. Else the state is `owner_sign_in_needed`.
One sign-in is enough to go on. This ends the computers of somebody who left the organisation.

> **A renewed token is not a sign-in.** With [browser sessions](browser-sessions.md) a person can use the web
> app for a year without a sign-in. Their computers stop after `ownerSignInDays` all the same. So the web app
> must offer to sign in again when a computer has the state `owner_sign_in_needed`.

For people who were there before the update, the days start with the update.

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
| 409 `identity_in_use` | the key belongs to a connected computer of another person |
| 409 `too_many_computers` | the person has `perPerson` connected computers |

The routes with a key allow 300 requests in 15 minutes for each address.

## Security log

`auth.computer.granted`, `.connected`, `.renamed`, `.disconnected`, `.expired` and `.refused`. A refused
assertion has a `reason`. No line has a code, a verifier or a token.
