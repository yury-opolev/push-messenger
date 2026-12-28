# Token renewal

An app holds two tokens. The access token works for 30 minutes. The refresh token gets a new pair from
`POST /v1/auth/refresh`, and it can be used once. This page says what happens when the app sends the
same renewal twice.

A web app can keep the refresh token in a protected cookie instead. See [browser sessions](browser-sessions.md).
There the 24 hours of this page do not hold: the same request can be repeated until the old cookie ends.

## The request

```json
{"refresh_token": "…", "request_id": "5f0c7c1e-6a0b-4c52-9a3e-0d6f6f1f2a11"}
```

`request_id` is a UUID and may be left out. The answer has a new access token and a new refresh token.
A `request_id` that is not a UUID gets status 400. Then nothing has changed, and the token still works.

## When the answer is lost

A phone goes to sleep or loses its network, and the app never sees the answer. The app sends the same
request again:

| What the app sends | What it gets |
|---|---|
| the same token with the same `request_id`, within 24 hours | the same new refresh token, and a fresh access token |
| the same token without a `request_id`, or with another one, within 30 seconds | another new pair. The pair from before stops working |
| anything later | status 401, and the device must sign in again |

The first two rows hold only while nobody has used the new refresh token. As soon as it is used, the old
token is dead. Who sends the old one again then ends the session of the device: the server takes it for a
stolen token.

Only the `request_id` of the first request can be repeated for 24 hours. When another request got a new pair
within the 30 seconds, neither of the two can be repeated after them.

The account, the device and the end of the session are checked for each repeat too.

## Advice for authors of apps

- Make one random UUID for each refresh token, when you first want to renew it.
- Keep it where you keep the token. An app that saves its token saves the UUID with it, before it sends the request.
- Send the same UUID with every repeat for that token.
- Make a new UUID for the next token.
- Send one renewal at a time.

Older servers ignore the field, so you can send it to all of them. The SDK and the agent bridge do not
send it yet. For them the 30 seconds hold.

## Upgrading the server

Migration 0014 adds two empty columns. Processes of the version before that already run keep working. A
process of that version that starts later and runs migrations refuses the newer database, as with every
migration.

## What this means for security

- The database holds no token that works. It holds the hash of each token, the `request_id` and a random salt. The new token is made from the old token, the `request_id` and the salt. So a copy of the database is not enough, and the old token alone is not enough either.
- **An old refresh token works longer than before.** With its `request_id`, it works for up to 24 hours instead of 30 seconds, as long as the new token has not been used.
- Somebody who can repeat a request has seen the whole request. They could have used the token at that time too.
- The log says that a renewal was repeated. It does not hold the token, the `request_id` or the salt.
