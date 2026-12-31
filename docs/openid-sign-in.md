# Sign-in through OpenID providers

People can sign in with an ID token of an OpenID provider, such as Google or Apple. You
may name at most five providers. It works beside the other ways to sign in. With no
provider set, nothing changes.

Your app gets the ID token from the provider. It sends it to `POST /v1/auth/{id}`, where
`id` is the provider's id in your setting. auth-svc checks the token and needs no client
secret. The answer and the devices work as with
[Microsoft Entra ID sign-in](entra-sign-in.md).

The body of the request is `{"token": "<ID token>"}`. It may also hold `handle`,
`invitation_code` and `device_id`.

## Before you switch it on

- **Say who may join.** The default join policy is `open`. Then anybody with an account at
  the provider can get an account here. Set `joinPolicy` to `invite`
  ([how](#ask-for-an-invitation)).
- **Use a client id for this app alone.** auth-svc accepts every token the provider made
  for that client id. A second app with the same id could sign its users in here.
- **Do not name Entra ID here. Use `entra`.** As an OpenID provider it passes by the
  required role, the scope and the allowed client apps that [`entra`](entra-sign-in.md)
  checks. Each person also gets a second account.
- **Accounts are not joined.** One person who uses two providers gets two accounts. The
  same mail address does not join them. A password or Entra ID account stays apart too.
- **Choose ids and issuers once.** An account is found by provider id, issuer and subject.
  A changed `id` or `issuer` gives every person of that provider a new, empty account.

## The setting

With the Helm chart:

```yaml
auth:
  signIn:
    oidc:
      providers:
        - id: example
          issuer: https://id.example.com
          jwksUrl: https://id.example.com/keys
          clientIds: ["<client id>"]
          maxSessionHours: 720
```

Without the chart, set `PUSH_OIDC_PROVIDERS` to a JSON list. The names differ a little:

```json
[{"id": "example", "issuer": "https://id.example.com",
  "jwks_url": "https://id.example.com/keys",
  "client_ids": ["<client id>"], "max_session_hours": 720}]
```

All five fields are needed, and no other field is allowed.

| Chart field | What it is |
|---|---|
| `id` | The route `/v1/auth/{id}`. It has 1 to 32 small letters, digits or `-`, and starts with a letter. |
| `issuer` | The `iss` of the provider's tokens. Write it letter by letter as the tokens have it, also a final `/`. It is an `https` address of at most 256 characters, without a user, a query or a fragment. |
| `jwksUrl` | Where the provider publishes its signing keys. It is an `https` address without a user or a fragment. |
| `clientIds` | The apps whose tokens are accepted, at least one. No spaces. |
| `maxSessionHours` | How long a device stays signed in, 1 to 720. [Browser sessions](browser-sessions.md) have times of their own. |

An id may not be `entra`, `entra-app`, `agent-key`, `signup`, `verify`, `login`,
`password`, `refresh`, `session` or `jwks`. No id is used twice. An authenticator of your own build
may not have the id of a provider.

A bad list stops auth-svc at start, and the message names the field. The chart refuses
most mistakes earlier, when it renders.

## Ask for an invitation

With `invite`, only a new person needs a code. A person who already has an account signs
in without one. See [invitations and admins](invitations-and-admins.md).

`invite` cannot be used with the `password` sign-in, which is the default. So
`auth.signIn.providers` (or `PUSH_AUTH_PROVIDERS`) must list other ways without
`password`. It cannot be empty. It takes `entra`, `entra-app`, `agent-key`, or `external`
for a build of your own. The chart does not offer `external`.

If you have no Entra ID, list `agent-key`. It needs no further settings:

```yaml
auth:
  joinPolicy: invite
  admin:
    enabled: true
  signIn:
    providers: agent-key
```

**Leaving out `password` is a large step on an existing installation.** auth-svc signs out
every device of every password account, and those accounts cannot sign in any more. Read
[the modes](entra-sign-in.md#modes) first. The worker then sends no email.

On a new installation, the operator makes the first invitation. Follow
[the bootstrap steps](invitations-and-admins.md#bootstrap-of-a-fresh-install).

## What auth-svc checks

A token is accepted only when all of these hold:

- It is at most 8 KiB, and signed with RS256 by a key from `jwksUrl`.
- Its header has no `crit`, and no claim is there twice.
- `iss` is the `issuer`, letter by letter.
- `aud` is one value, and it is in `clientIds`.
- `azp`, if there, is in `clientIds`.
- `exp` is there and not past. `iat` is there and at most ten minutes old. `nbf`, if
  there, is not in the future. Each allows 60 seconds of clock error.
- `sub` has 1 to 128 characters.
- `iat` is later than the last time the person was [signed out everywhere](entra-sign-in.md#admin-api) or disabled.

auth-svc does not check the `nonce`, because your app made it. Your app must check it, and
the `state`. A stolen token works here for about eleven minutes at most.

The name in the token is only a proposal for a new account. The mail address is kept only
when `email_verified` is true. It is never used to find an account. No claim makes a
person an admin.

A refused token answers 401 `token_invalid`. When the keys cannot be had, the answer is
503 `identity_unavailable`.

auth-svc logs a refused token as `auth.external.rejected`, with the provider's id and a
reason, never the token:

| Reason | What it means |
|---|---|
| `malformed` | Not a token auth-svc can read: over 8 KiB, no key id, no `exp` or `iat`, a claim of the wrong type or a claim twice. |
| `algorithm` | It is not signed with RS256. |
| `critical_header` | Its header has `crit`. |
| `unknown_key` | `jwksUrl` has no key with the token's key id. |
| `signature` | The key does not match the signature. |
| `issuer` | `iss` is not the `issuer`. |
| `audience` | `aud` is not one value in `clientIds`. |
| `client_app` | `azp` is not in `clientIds`. |
| `expired` | `exp` is past. |
| `too_old` | `iat` is more than ten minutes old. Get a new token. |
| `before_sign_out` | `iat` is not later than [the last sign-out everywhere](entra-sign-in.md#admin-api). Get a new token. |
| `issued_in_future` | `iat` is in the future. Check the clocks. |
| `not_yet_valid` | `nbf` is in the future. Check the clocks. |
| `subject` | `sub` is missing, too long or has a control character. |

A warning `auth.external.gave_up` means that a good token found no account and could not make
one. The answer is then 503 too. It names the provider and the reason `identity_conflict` or
`no_free_handle`, and nothing of the person.

A provider may write `iss` in another form than its address, for example without
`https://`. Such a token is refused with `issuer`. No setting accepts it, because `issuer`
must be an `https` address.

Keys are kept and fetched again as Entra ID's keys are. auth-svc fetches them at start and
once a day. It also fetches when a token names an unknown key, at most every five
minutes. If the provider is down, the kept keys work for up to two days.

## The network

auth-svc alone fetches the keys, over HTTPS on port 443. With
`networkPolicy.egress.enabled`, name the network ranges of each `jwksUrl` host:

```yaml
networkPolicy:
  egress:
    enabled: true
    oidcCidrs: [192.0.2.0/24]
```

`httpsCidrs` or `extra` rules also count. Without any of the three, the chart refuses to
render. `entraSignInCidrs` does not count, because it holds Microsoft's ranges. A provider
may change its ranges. Then sign-in stops after the kept keys run out, so compare the
ranges now and then.

The chart has no proxy or CA setting for the providers. When Entra ID sign-in is on, its
`httpsProxy` and `caConfigMap` apply to these requests too. A proxy needs a rule in
`extra`.

## Google and Apple

These values come from the providers' documents. **They have not been tried with a real
registration.** Check them before you rely on them.

| | Google | Apple |
|---|---|---|
| Register | A Google Cloud project, a consent screen and an OAuth client of type "Web application" | A paid developer account, an App ID and a Services ID |
| Redirect address | Your app's `https` address | Your domain and your app's `https` address |
| `clientIds` | The client id | The Services ID |
| `issuer` | `https://accounts.google.com` | `https://appleid.apple.com` |
| `jwksUrl` | `https://www.googleapis.com/oauth2/v3/certs` | `https://appleid.apple.com/auth/keys` |
| `response_type` of your app | `id_token` | `code id_token` |
| `scope` of your app | `openid email profile` | empty |

With an empty scope, Apple sends no name and no mail address. A scope would need a form
post back to your app. Your app drops the `code`.

Any other provider must let a client get an ID token without a secret, signed with RS256.

## Limits and ending access

- **Sign-ins for each address** are limited to 60 in 15 minutes. It is one count for all
  providers, Entra ID included. Each account may sign in 20 times in 15 minutes.
- **Taking a provider away** stops new sign-ins only. Devices that are signed in go on
  until `maxSessionHours` ends, and [browser sessions](browser-sessions.md) up to
  `longestHours` after the sign-in. To end them now,
  [disable the person](invitations-and-admins.md#disabling-a-person) or
  [sign them out](entra-sign-in.md#admin-api). Entra ID behaves the same way.
- **To sign a person out**, send the operator route
  `{"external": {"provider": "<id>", "issuer": "<issuer>", "subject": "<sub>"}}`, or their
  handle.

## Agents

A person who signed in through a provider can own agents, as a person with a password can.
A provider's token never signs in as an agent.

Take care with `entra-app` and exactly one tenant. A person without an Entra ID identity
can then reserve an agent for an app of that tenant. Redeeming the code still needs a token
of an app in that tenant. To stop it, lower `auth.agentsPerUser`
(`PUSH_AGENTS_PER_USER`). `0` stops new agents and unused codes for everybody. The
operator can set [a limit for one person](entra-sign-in.md#admin-api).

## For a build of your own

An [admission](entra-sign-in.md#your-own-wrapper) is asked for every provider. Claims of
different providers do not mean the same. So look at `principal.provider` before you trust
a claim such as `groups`.
