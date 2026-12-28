# Browser sessions

A web app has no safe place for its refresh token: every script of the page can read what the page
stores. With browser sessions, the server puts the token in a cookie that no script can read. People then
stay signed in for a long time and do not see the sign-in page of their provider each day.

This is off by default. Apps on phones and desktops, agents and bridges are not touched by it, and an agent cannot ask for it.

## Turn it on

In the chart:

```yaml
auth:
  browserSessions:
    enabled: true
    idleHours: 720       # 30 days without use end the session (1-2160)
    longestHours: 8760   # 365 days after the sign-in it ends in any case (1-8760, not less than idleHours)
```

Without the chart, set `PUSH_AUTH_BROWSER_SESSIONS=true` for auth-svc. The two times are
`PUSH_AUTH_BROWSER_SESSION_IDLE_HOURS` and `PUSH_AUTH_BROWSER_SESSION_LONGEST_HOURS`.

> **An account that is closed at the provider is noticed late.** The server asks the provider only when
> the person signs in again. That can take as long as `longestHours`. For these sessions, the two times
> replace the `maxSessionHours` of the provider. To end a session at once, remove the device,
> [sign the person out](entra-sign-in.md#admin-api) or disable the account here.

First update all of auth-svc, then turn it on. A process of the version before does not know these
sessions.

When you turn it off, the two routes below are gone and browsers sign in again.

The app and the API must have the same origin, for instance `https://chat.example.com` for both. The
cookie needs HTTPS.

## Sign in

Add `"session": "cookie"` to the request that gives the device its tokens:

| Request | When |
|---|---|
| `POST /v1/devices` | a new browser, with the registration token |
| `POST /v1/auth/{provider}` with `device_id` | a browser that is known |
| `POST /v1/auth/login` with `device_id` | the same with email and password |

The device must have the platform `web`. The answer is the usual one without `refresh_token`. The
token is only in the cookie:

```
Set-Cookie: __Host-push_session=<token>; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=<refresh_expires_in_s>
```

`POST /v1/auth/{provider}` without `device_id` gives a registration token as before. There the server
only checks the field, so send it again with `POST /v1/devices`.

| Status and code | Meaning |
|---|---|
| 400 `browser_sessions_disabled` | the setting is off. No device was made, and an invitation is still good |
| 400 `invalid` | another word than `cookie`, a device that is not `web`, or an agent |

A sign-in without `session` makes the device an ordinary one again.

## Renew

```http
POST /v1/auth/session/renew
X-Push-Session: 1
Content-Type: application/json

{"request_id": "5f0c7c1e-6a0b-4c52-9a3e-0d6f6f1f2a11"}
```

The browser adds the cookie. The answer has a new access token, and `Set-Cookie` holds the next refresh
token. `request_id` may be left out; the smallest body is `{}`. It works as in
[token renewal](token-renewal.md): the same request again gives the same cookie. Here that is not
limited to 24 hours. It works as long as the browser has the old cookie and the new one was not used. So
a page that was closed before the answer came can ask again days later.

The old cookie keeps its old end. With `idleHours` of 720, a renewal 29 days after the one before leaves
one day to ask again. After that the browser has no cookie, and the person signs in.

| Status and code | The cookie | What the app does |
|---|---|---|
| 200 | is replaced | goes on |
| 401 `no_session` | was not there | shows the sign-in |
| 401 `unauthorized` or `session_expired` | is deleted | shows the sign-in |
| 403 `forbidden_origin` | stays | sends the header, from its own page |
| 429, 5xx | stays | tries again later, with the same `request_id` |

## Sign out

`DELETE /v1/auth/session` with `X-Push-Session: 1` removes the device, as `DELETE /v1/devices/{id}`
does. It needs no access token. The answer is 204 and deletes the cookie, also when the session was
over already. The cookie from before a lost answer removes the device too. After a 5xx the cookie stays, so the app can try again.

## Advice for authors of web apps

- Keep the access token in memory only. After a reload, renew first.
- Send one renewal at a time, over all tabs. The Web Locks API does this. Two tabs that renew at once can leave the browser with a token that no longer works.
- Make the `request_id` before you send, and store it until the answer is there, also over a restart of the browser. `localStorage` is fine: it is no secret.
- Ask for the cookie only when the person wants to stay signed in on this computer.

## What the cookie is for

It keeps a person signed in, and nothing else. It holds a random token and no data about the person. It is
not used to follow anybody. The browser deletes it when the session ends: after `idleHours` without use, or
when the person signs out. Each renewal starts the idle time again, up to `longestHours` after the sign-in.

## What this means for security

- **A script cannot read the token.** A hostile script in the page can still act for the person while the page is open.
- **Another site cannot use the cookie.** The browser does not send it from there (`SameSite=Strict`). The two routes also want the header `X-Push-Session`, which another origin may not send. A browser that says the request came from elsewhere (`Sec-Fetch-Site`) is refused.
- **Another host of the same domain cannot set it.** Browsers take a name with `__Host-` only from the host itself. If the name comes twice, the server takes neither.
- **The two kinds of token do not mix.** A token from a cookie is refused at `/v1/auth/refresh`, and a token from JSON is refused here. That refusal ends no session.
- A token that was used is dead, and using it again later ends the session of the device, as for every other device.
- **A lost answer can be asked for again for more than a day,** until the old cookie ends. Who can do that has seen the old token and its `request_id`, and could have used the token itself. When a thief and the owner both have the new token, the second one to use it ends the session. Within 30 seconds that one gets another token instead, and the session ends when the first one renews again.
- The token is in no log, no audit entry and no error.
- The shorter `longestHours` is, the sooner a closed account is noticed. A smaller value also holds for sessions that began before, from their next renewal on.

Migration 0015 adds one empty column to the table of devices.
