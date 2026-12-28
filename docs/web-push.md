# Web push: calls and messages while the web app is closed

A browser can wake a web app that is not open. push-messenger uses this for calls and for new
messages. Each subscribed device of the person gets a push and shows a notification. A tap on it
opens the app. Then a call goes on as in [calls.md](calls.md), and a message is read as always.

Web push is off by default. It needs calls. One setting turns on both, and each person chooses
calls, missed calls and messages for each device.

- [1. What the push services learn](#1-what-the-push-services-learn)
- [2. Set up](#2-set-up)
- [3. Change the key](#3-change-the-key)
- [4. Turn it off, or go back to an older version](#4-turn-it-off-or-go-back-to-an-older-version)
- [5. For authors of clients](#5-for-authors-of-clients)
- [6. Limits](#6-limits)
- [7. Metrics](#7-metrics)

## 1. What the push services learn

A push goes through the service of the browser maker: Google for Chrome, Apple for Safari,
Microsoft for Edge, Mozilla for Firefox. The message is encrypted for the one browser
(RFC 8291), so the service cannot read it.

| The service sees | It does not see |
|---|---|
| your server's address, your public key and the contact address you set | names, handles, texts |
| which browser gets a push, when, and how urgent it is | the id of a person, a device, a call or a conversation |
| a random value, the same for the ring and the end of one call on this browser | who calls or writes |
| another value, the same for all messages of one conversation on this browser | which conversation it is, and how many messages there are |
| how long to keep the message, and its size, which is always the same | what the message says, also not whether a call is a video call |

The service can guess that an urgent push is a call. It can also guess that a push which is not
urgent means that the person got something, such as a message. That cannot be prevented. It can tell a
missed call from other ends, because it keeps that message longer. We accept that, so that a
phone that was off still shows a missed call and no old "call ended". A person can turn the
notifications off for each device.

The contact address is for the people who run the push service. They use it when your server
causes trouble. **Use the `https:` address of your site.** A `mailto:` address works too, but
then every push shows it to the push service.

## 2. Set up

### Make the key

One private key signs all pushes. Make it with openssl:

```sh
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out web-push-private-key
```

The file starts with `-----BEGIN PRIVATE KEY-----`. A file that starts with
`-----BEGIN EC PRIVATE KEY-----` is another form and is refused. You do not have to store the
public key: message-svc computes it.

Keep a copy of the key in a safe place. If you lose it, every device has to subscribe again.

### Chart

**Add the key first, then turn web push on.** The chart does not make this key. Where it goes
depends on where your secrets are:

- **The chart's own Secret** (the default). Its name is the name of the release with `-secrets`.
  Install the chart with web push off, so that the Secret exists. Then add the key:

  ```sh
  kubectl -n push create secret generic push-secrets \
    --from-file=web-push-private-key=web-push-private-key \
    --dry-run=client -o yaml | kubectl apply --server-side -f -
  ```

  The command adds this one key and leaves the others alone.
- **A Secret of your own** (`secrets.existingSecret`): put the text of the file under the key
  `web-push-private-key`.
- **A volume** (`secrets.volume`): put the file there.

The chart only checks that its own Secret holds the key. It never copies the key into a release.
So an upgrade and a rollback leave the key alone, and a rollback does not bring an old key back.
`helm upgrade --force` replaces the whole Secret: add the key again after it. `helm template` has
no cluster to ask, so it checks nothing. The pod of message-svc then does not start without the
key, and its events name the key and the Secret.

**Never put the key in the values.** Helm stores the values with each release, so the key would
stay in its history. The chart refuses a field below `secrets` that it does not know.

Then set:

```yaml
calls:
  enabled: true
webPush:
  enabled: true
  subject: https://chat.example.com
networkPolicy:
  egress:
    # Only when egress.enabled is true.
    webPushCidrs: []   # the ranges of the push services
```

| Value | Default | Meaning |
|---|---|---|
| `webPush.enabled` | `false` | send calls and new messages to devices where the app is closed |
| `webPush.subject` | none | your contact address, `https:` or `mailto:`, at most 256 characters |
| `webPush.services` | `[google, apple, microsoft]` | the push services to use; `mozilla` is the fourth |
| `webPush.proxy` | none | an egress proxy for every push, see [below](#through-a-proxy) |
| `networkPolicy.egress.webPushCidrs` | `[]` | where message-svc may connect to on port 443 |
| `secrets.files.web-push-private-key` | `web-push-private-key` | the file name in `secrets.volume` |

Only message-svc gets the key, the settings and the way out. The chart refuses these settings
with a clear text:

- web push without calls or without a contact address;
- web push while the chart's own Secret has no key;
- a service that does not exist;
- egress rules that give message-svc no way to a push service;
- a range in `webPushCidrs` that holds a private address, such as `10.0.0.0/8` or `0.0.0.0/0`;
- a proxy with a URL of another form, without its pods while egress rules are on, or together with
  `webPushCidrs`.

A NetworkPolicy knows addresses, not names, so `webPushCidrs` needs the ranges that the push
services publish. They change from time to time. When a range is missing, the pushes to that
service count as `unreachable` ([§7](#7-metrics)).

Use `webPushCidrs`, not a wide `networkPolicy.egress.httpsCidrs`. The chart also accepts web push
with `httpsCidrs` or `extra` alone, but then it does not check the ranges. `httpsCidrs` also opens
them for the other application pods. With `egress.enabled: false`, the default, no pod has a limit.
message-svc checks each address itself in every case, except behind [a proxy](#through-a-proxy).

| Service | Host names |
|---|---|
| `google` | `fcm.googleapis.com` |
| `apple` | names below `push.apple.com` |
| `microsoft` | names below `notify.windows.com` |
| `mozilla` | `updates.push.services.mozilla.com` |

message-svc sends to these names only. Without a proxy it connects only to public addresses. With
one, the proxy has to see to that.

### Through a proxy

Use an egress proxy when your egress rules are strict. A NetworkPolicy can only allow address ranges.
They get old, and Microsoft gives none that fit well. A proxy can allow host names. message-svc then
needs no way to the internet for web push, and all four push services work.

The chart brings no proxy. Run a small forward proxy that knows `CONNECT`, and name it:

```yaml
webPush:
  proxy:
    url: http://web-push-proxy.egress.svc.cluster.local:4750
    # The pods of the proxy. Required with networkPolicy.egress.enabled.
    peer:
      namespaceSelector:
        kubernetes.io/metadata.name: egress
      podSelector:
        app: web-push-proxy
networkPolicy:
  egress:
    webPushCidrs: []   # must be empty with a proxy
```

The URL is `http://`, a host and a port. A path, a slash at the end, a user name or a password is
refused. With egress rules on, message-svc gets one rule to these pods on this port. A range in
`httpsCidrs` that holds a push service would still be a direct way, but message-svc does not use it.

**Every push goes through the proxy, also when the proxy fails.** Then there are no pushes, and calls
and messages go on. No other connection of message-svc uses the proxy. The variables `HTTPS_PROXY`,
`ALL_PROXY` and `NO_PROXY` count for nothing for web pushes, with and without this setting.

**The proxy has a duty.** Without a proxy, message-svc itself refuses each address that is not public.
With one, it no longer looks up the push service, so the proxy must do that. Set it up so that it:

- allows `CONNECT` to the names in the table above and to nothing else, for the services you use;
- allows port 443 only;
- looks the name up itself, and then refuses private, link-local, loopback and cluster addresses;
- takes connections from message-svc only. A NetworkPolicy at the proxy does that.

| The proxy sees | It does not see |
|---|---|
| which push service gets a push, and when | the address of the subscription |
| the address of message-svc, and the size | names, texts and ids |

TLS runs from message-svc to the push service, and message-svc checks its certificate. So the proxy
must not open the connection. The push services see the address of the proxy in place of yours.

### Without the chart

| Variable of message-svc | Meaning | Default |
|---|---|---|
| `PUSH_WEB_PUSH_ENABLED` | `true` or `false`; needs `PUSH_CALLS_ENABLED=1` | `false` |
| `PUSH_WEB_PUSH_SUBJECT` | the contact address | required when enabled |
| `PUSH_WEB_PUSH_SERVICES` | names separated by commas | `google,apple,microsoft` |
| `PUSH_WEB_PUSH_PROXY` | an egress proxy as `http://host:port`, see [above](#through-a-proxy) | none |
| `PUSH_WEB_PUSH_PRIVATE_KEY`, or `PUSH_WEB_PUSH_PRIVATE_KEY_FILE` | the text of the key file, or its path | required when enabled |

message-svc does not start with a missing or wrong setting. The error names the variable. It
never shows the key.

### Order of an upgrade

Migration 0036 adds a table. Upgrade message-svc, then auth-svc. Turn web push on when every
message-svc runs the new version: an older one does not push. auth-svc needs no setting.

## 3. Change the key

A subscription belongs to the key it was made with. With a new key the push services refuse the
old subscriptions. So change the key only when you must, for example when somebody else may have
it.

1. Make a new key and put it in place of the old one, with the same command as before.
2. Restart message-svc. It reads the key at start only, also with `secrets.reload`.
3. Each device subscribes again when its app is opened. Until then it hears of no call and no
   message while the app is closed. Its pushes count as `rejected`.

There is no time with two keys, because a browser subscribes with one key only.

## 4. Turn it off, or go back to an older version

**Turn it off:** set `webPush.enabled: false`. Nothing is sent, and the API answers
`404 not_found`. The stored subscriptions stay for up to 30 days, so you can turn it on again.

**Go back to an older version:** message-svc from before migration 0036 does not start on a
newer database, because it finds a migration that it does not know. Take the migration back
first:

1. Make a backup.
2. Stop every message-svc.
3. Run this in the message database (`push_messaging`) as its owner:

   ```sql
   BEGIN;
   DROP TABLE messaging.push_subscription;
   DELETE FROM public._sqlx_migrations WHERE version = 36;
   COMMIT;
   ```

4. Start the older version.

This deletes the subscriptions and nothing else. When you upgrade again, the migration runs
again, and each device subscribes when its app is opened. If later migrations ran too, take
those back first.

## 5. For authors of clients

### Subscribe

All requests go to `/v1/devices/current/push` on auth-svc with the access token of the device.

| Request | Answer |
|---|---|
| `GET` | `{public_key, subscribed, calls, missed_calls, messages}` |
| `PUT {endpoint, p256dh, auth, calls, missed_calls, messages?}` | `{who_key}` |
| `DELETE` | 204, also when there was no subscription |

- `404 not_found` means that web push is off, or that the caller is an agent. Hide the setting.
- Give `public_key` to `pushManager.subscribe` as `applicationServerKey`. When it differs from
  the key of the subscription you have, unsubscribe and subscribe again.
- Repeat the `PUT` each time the app starts. A subscription that is not renewed for 30 days ends.
- Call `DELETE` at sign-out. The server also deletes the subscription when the device is revoked.
- `calls`, `missed_calls` and `messages` are the person's choices. Send `messages: true` only when
  your service worker knows the kind `message`.
- A `PUT` can answer `503 unavailable` for up to 30 seconds after a password reset. A new device can
  get it too, until the server has passed the device on. Try again for about 35 seconds.

### The payload

The payload is JSON. A push always holds one of these three:

```json
{"v": 1, "kind": "ring", "id": "q83vEjRWeJCrze8SNFZ4kA", "who": "O3hcvsVn7p-UwlC8gMs4nQ", "expires_at": 1767225600000}
```

```json
{"v": 1, "kind": "ended", "reason": "missed", "id": "q83vEjRWeJCrze8SNFZ4kA", "who": "O3hcvsVn7p-UwlC8gMs4nQ", "expires_at": 1767312000000}
```

```json
{"v": 1, "kind": "message", "id": "iEgTuK5M58XxWIhMZ_hLEw", "who": "O3hcvsVn7p-UwlC8gMs4nQ", "expires_at": 1767312000000}
```

| Field | Meaning |
|---|---|
| `v` | the version, `1`. Show a general text for another one. |
| `kind` | `ring`: somebody calls. `ended`: the call no longer rings. `message`: there is something new in a conversation. |
| `reason` | only with `ended`, see below |
| `id` | for a call: a random value, the same for its ring and its end. For a message: a value that stands for the conversation on this device, see [below](#which-conversation). |
| `video` | `true` for a call that was started as a video call, with `ring` and with `ended`. An audio call does not have the field. |
| `who` | tells this device who calls or who wrote |
| `expires_at` | milliseconds since 1970. After this the push is of no more use. For a message it is 24 hours after the message. |

| `reason` | When | Text, for example |
|---|---|---|
| `missed` | nobody answered in time, or the caller gave up or lost the connection | "Missed call" |
| `answered` | another device of this person answered | "Answered on another device" |
| `ended` | anything else, such as a declined call; also a missed call on a device with `missed_calls` off | "Call ended" |

Rules for the service worker:

- Show a notification for **every** push. A browser takes the permission away from an app that
  shows none.
- Use `id` as the `tag` of the notification, so that the end replaces the ring.
- Messages can come late or in the wrong order. Show a ring after its `expires_at` as a missed
  call. Do not let a ring replace an end with the same `id`.
- On a tap, open the app or bring it to the front. It connects, and `CallSync` holds the call if
  it still rings. The payload does not hold the id of the call.
- For a `message`, write that there is something new and from whom, for example "New message from
  Anna". The payload holds no text and no number of messages. The next push of the same conversation
  has the same `id`, so it replaces the notification.
- On a tap on a `message`, open the conversation if the device knows its `id`, else the app.
- A push also comes while the app is open and connected. When the person is looking at the app, show
  a silent notification and close it.
- When the person reads the conversation, close its notification. The server sends no push for that.

### Who calls or writes

`who` is a hash of the user id of the caller or of the sender, made with `who_key`. Only the server
and this one device know that key. Keep a list on the device from `who` to the name of each contact.
Then the service worker can write "Anna is calling". Without a match, write "Someone is calling". In
a group, the sender of a message may be no contact, so a match can be missing. Delete the list and
the key at sign-out.

```text
who = base64url( first 16 bytes of HMAC-SHA-256( key, message ) )      22 characters, no "="

key      the 32 bytes of who_key, which the PUT answers in base64url
message  the 21 bytes of the ASCII text  push-messenger:who:v1
         one zero byte
         the 16 bytes of that user id, in the order the UUID is written
```

Check your code with these values:

```text
who_key  AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8
user id  0190e2a0-0000-7000-8000-000000000001
who      O3hcvsVn7p-UwlC8gMs4nQ
```

### Which conversation

The `id` of a `message` is a hash of the conversation id, made with the same key. It is the same for
each message of a conversation and differs between devices. Keep a list on the device from `id` to
the conversation, and delete it at sign-out.

```text
id = base64url( first 16 bytes of HMAC-SHA-256( key, message ) )      22 characters, no "="

key      the 32 bytes of who_key, as above
message  the 25 bytes of the ASCII text  push-messenger:message:v1
         one zero byte
         the 16 bytes of the conversation id, in the order the UUID is written
```

Check your code with these values:

```text
who_key          AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8
conversation id  0190e2a0-0000-7000-8000-000000000002
id               iEgTuK5M58XxWIhMZ_hLEw
```

### Which messages make a push

Each new message of a person or an agent makes one: a text, a card or attachments, in a direct chat
or a group. It goes to every other current member who is a person.

There is none for an edit, a deletion, a reaction, an answer to a card, a system entry, a receipt or
a contact request. The sender's own devices get none. The server does not check whether a device is
connected.

### What the caller sees

A call to somebody with a subscribed device rings, also when no device is connected. If the
push services refuse every push for good, the caller gets `UNREACHABLE` as without web push. If a
service is only busy or gives no answer, the call rings to its end.

## 6. Limits

- One subscription for each device. One browser belongs to one device.
- At most 6 calls in 10 minutes from one person to another are pushed. More calls ring only on
  connected devices.
- At most one push in 30 seconds for one conversation and one person. Later messages in this time
  send nothing, also not when it is over. The app gets them when it opens.
- A push service keeps a ring until the ringing ends, a missed call for 24 hours and another end
  for 5 minutes. It keeps the push of a message for 24 hours, and only the last one of a conversation.
- A message is stored and delivered as always when its push fails. The server does not try later.
- Messages have a queue and requests of their own. So many messages do not hold up a call.
- On an iPhone web push works only for an app on the Home Screen.

## 7. Metrics

message-svc counts the messages at `GET /metrics` on its health port:

`push_web_push_messages_total{kind, service, outcome, status}`

| `outcome` | Meaning | What to do |
|---|---|---|
| `accepted` | the push service took it | nothing |
| `gone` | the subscription no longer exists; it is deleted | nothing |
| `busy` | the service had no time, also at the second try | wait |
| `rejected` | the service refused it | after a new key this is normal; else check the key and the contact address |
| `unreachable` | no connection, or the proxy refused it or gave no answer | check DNS, `webPushCidrs` and your firewall; with a proxy, check that it runs and allows the names |
| `too_late` | the message lost its use before it could be sent | look for load on message-svc |
| `not_sealed` | the message could not be encrypted or signed | report it |
| `capped` | more than 6 calls in 10 minutes to one person, or another message of a conversation within 30 seconds | nothing |
| `queue_full` | too many calls or messages at once | add a replica of message-svc |

`kind` is `call` or `message`. `service` is `google`, `apple`, `microsoft`, `mozilla` or `none`.
`status` is the class of the answer, such as `2xx`, or `none`. No label names a person, a device, a
call or a conversation. The metric appears with the first push.
