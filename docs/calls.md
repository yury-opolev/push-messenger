# Voice and video calls

1:1 WebRTC calls between accepted contacts (and between an owned agent and its
owner), signalled over the existing `push.v1` WebSocket. The server carries signalling
only: SDP offers and answers and ICE candidates travel through it, sound and picture go peer to
peer (DTLS-SRTP end to end) and the server never sees them. Design:
[spec 2026-11-03](superpowers/specs/2026-11-03-voice-calls-design.md). Where this guide
and the spec differ, this guide describes what the code does.

- [1. Status](#1-status)
- [2. Enabling calls](#2-enabling-calls)
- [3. Capability advertisement](#3-capability-advertisement)
- [4. Wire frames](#4-wire-frames)
- [5. Error codes](#5-error-codes)
- [6. Call flow](#6-call-flow)
- [7. Client rules](#7-client-rules)
- [8. Limits](#8-limits)
- [9. Privacy](#9-privacy)
- [10. Configuration](#10-configuration)
- [11. Metrics](#11-metrics)
- [12. Call history](#12-call-history)
- [13. TURN](#13-turn)
- [14. Browser recipe](#14-browser-recipe)
- [15. Testing: browser smoke, interoperability, load](#15-testing-browser-smoke-interoperability-load)
- [16. Troubleshooting](#16-troubleshooting)
- [17. Release notes and upgrade guide](#17-release-notes-and-upgrade-guide)
- [18. push-sdk](#18-push-sdk)
- [19. Media helper](#19-media-helper)
- [20. Video](#20-video)

## 1. Status

| Part | Status |
|---|---|
| Signalling (the frames below, the call engine in message-svc, the gateway relay) | available in this release, **off by default** |
| Video: calls that start as video calls, and a camera that each person switches on and off ([§20](#20-video)) | available with calls, for clients that ask for it. Not in the example page, push-sdk or the agents. |
| TURN credentials API (`GET /v1/calls/ice-servers`), the chart's coturn and `calls.turn` ([§13](#13-turn)) | available in this release, with calls |
| Call history (`GET /v1/calls`, `DELETE /v1/calls/{call_id}`, `CallHistoryChanged`, retention) | available in this release ([§12](#12-call-history)) |
| Browser recipe: a reference page ([`docs/examples/calls`](examples/calls)), its Playwright smoke test and the interoperability checklist ([§14](#14-browser-recipe), [§15](#15-testing-browser-smoke-interoperability-load)) | available in this release |
| push-load `calls` scenario: concurrent calls and setup latency ([§15.3](#153-load)) | available in this release |
| push-sdk calls API ([§18](#18-push-sdk)) | available in this release (Rust; the C and Node bindings follow) |
| push-sdk media helper `MediaCall` (feature `calls-media`: a native WebRTC audio peer, PCM in and out; [§19](#19-media-helper)) | available in this release (Rust) |
| Agents in calls: push-agent-bridge answers its owner's calls (phase 2's bridge voice pipeline, PR 7: transcripts as prompts, spoken replies, barge-in, voice answers to cards; [agent bridge §18](agent-bridge.md#18-voice-calls)) | available in this release (build with `--features voice`) |
| Agents' answering and calling policies (PR 8: `calls.answer: "ask"`, the agent calling its owner with `calls.notify_by_call`, do-not-disturb hours and a rate limit, the call state and the requests `mute` and `hangup` on the bridge's control channel; [agent bridge §18](agent-bridge.md#18-voice-calls)) | available in this release (build with `--features voice`) |
| Agents' voice adapter: speech in a separate, swappable process (`calls.adapter`, [`push-voice-adapter/1`](voice-adapter-protocol.md); calls advertised only while it is ready; [agent bridge §18](agent-bridge.md#voice-adapter)); the bridge carries the audio and has no speech engine of its own (its former built-in speech providers are removed) | available in this release (build with `--features voice`) |

This guide is meant to be enough to build a client without reading the server code. In
short, a browser client:

1. connects the WebSocket and lists `CAPABILITY_CALLS` in `Identify` ([§3](#3-capability-advertisement));
2. fetches `GET /v1/calls/ice-servers` for each call and builds an `RTCPeerConnection` with
   it ([§13.1](#131-the-api));
3. as the caller, puts its offer in `CallInvite`; as the callee, its answer in
   `CallAccept` ([§6](#6-call-flow));
4. trickles candidates with `CallIce`, queueing the peer's until the remote description is
   set ([§7](#7-client-rules));
5. reads `CallSync` after every reconnect and restarts ICE for its active call;
6. releases media on `CallEnded`, `CallTaken` or `CALL_NOT_FOUND` (which can overtake
   `CallEnded`, see [§7](#7-client-rules)).

[`docs/examples/calls/calls.js`](examples/calls/calls.js) does all of this in about 500
lines ([§14](#14-browser-recipe)).

Clients get their ICE servers (STUN and TURN, with short-lived credentials) from
`GET /v1/calls/ice-servers` ([§13.1](#131-the-api)). Group calls and recording are
not available; the wire leaves room for them (spec §4.8).

A call can also ring in a browser whose web app is closed. That is web push, it is off by
default, and [web-push.md](web-push.md) describes it.

## 2. Enabling calls

Calls are off until the operator sets `calls.enabled: true` in the chart, which switches
both the gateway and message-svc (`PUSH_CALLS_ENABLED=1` on each). Enable it only once
**every** gateway and message-svc replica runs a version with calls: during a rollout a
`Call` RPC that lands on an older message-svc answers `UNIMPLEMENTED`, which clients see
as a retryable `CallError UNAVAILABLE`, and devices on older gateways are never reachable.
See [§10](#10-configuration) for the other values.

## 3. Capability advertisement

- A client lists `CAPABILITY_CALLS` in `Identify.capabilities` only if it can take calls
  (it has call UI or a media helper). Only such connections ring.
- `Ready.capabilities` lists what the server offers on this connection: `CAPABILITY_CALLS`
  when the gateway has calls enabled **and** message-svc offers them. Servers from before
  calls never list anything. Hide call UI when `Ready` does not list it.
- A connection is **calls-active** only when both `Identify` and `Ready` list
  `CAPABILITY_CALLS`. Only calls-active connections receive call frames, ring, and may
  send call frames; a call frame on any other connection is answered
  `CallError NOT_AVAILABLE`.
- Right after `Ready`, every calls-active connection receives one `CallSync`.
- A callee with no calls-active device online cannot ring: the invite is answered at once
  with `CallEnded UNREACHABLE`. With [web push](web-push.md) on, a device that subscribed
  rings without a connection.
- Old clients never receive call frames: they do not advertise the capability.
- A client that can show video lists `CAPABILITY_VIDEO_CALLS` too. `Ready` lists it only for a client
  that asked, and only when message-svc serves it. A connection with both is **video-active**
  ([§20](#20-video)).

## 4. Wire frames

All frames are fields of `Frame.body` in
[`frame.proto`](../crates/push-proto/proto/push/v1/frame.proto), which documents every
field. Identifiers are 16-byte UUIDs; `call_id` is a **UUIDv7** the caller chooses for
`CallInvite` (version 7 is enforced) and every later frame of the call names it. Times
(`expires_at`, `answered_at`) are microseconds since the Unix epoch on the server's clock;
use the relative `expires_in_ms` for local timers.

Client to server (every refused frame is answered by a `CallError` with its `call_id`,
never by `Error`):

| Frame | # | Sent by | Effect |
|---|---|---|---|
| `call_invite` (`CallInvite`) | 11 | the caller's device | calls a contact, as an audio or a video call, with an audio-only offer; rings their devices, or is answered `CallEnded BUSY`/`UNREACHABLE` |
| `call_accept` (`CallAccept`) | 12 | a ringing callee device | answers with the SDP answer; the first accept wins |
| `call_decline` (`CallDecline`) | 13 | a ringing callee device | refuses the call, reason `DECLINED` (default) or `BUSY` |
| `call_cancel` (`CallCancel`) | 14 | the caller's device | withdraws a ringing call |
| `call_ice` (`CallIce`) | 15 | a party device | one trickled candidate, or `end_of_candidates` |
| `call_hangup` (`CallHangup`) | 16 | a party device | ends the call, reason `COMPLETED` (default) or `FAILED`; while ringing it cancels (caller) or declines (callee) |
| `call_renegotiate` (`CallRenegotiate`) | 17 | a party device, active calls only | a new offer or answer (ICE restart, the video line) |
| `call_camera` (`CallCamera`) | 18 | a party device, active calls that take video only | the camera of this side is on or off |

Server to client (only calls-active connections receive them):

| Frame | # | Who receives it |
|---|---|---|
| `call_incoming` (`CallIncoming`) | 44 | every calls-active device of the callee: caller, offer, `expires_at`, `expires_in_ms` |
| `call_accepted` (`CallAccepted`) | 45 | the caller's device: the answer and the answering device's id |
| `call_taken` (`CallTaken`) | 46 | the callee's other ringing devices: stop ringing, the call goes on elsewhere |
| `call_ended` (`CallEnded`) | 47 | every device involved: the caller's device, and the callee's ringing devices (while ringing) or answering device (once active), including the device whose frame ended the call; also the immediate answer to an invite that cannot ring |
| `call_error` (`CallError`) | 48 | the device whose frame was refused |
| `call_sync` (`CallSync`) | 49 | each calls-active connection, once after `Ready`: the user's calls as this device sees them |
| `call_history_changed` (`CallHistoryChanged`) | 52 | every calls-active device of the user, when a call of theirs ended or they hid one ([§12](#12-call-history)) |
| `peer_call_ice` (`CallIce`) | 50 | the other party's device: a candidate the peer sent, relayed as is |
| `peer_call_renegotiate` (`CallRenegotiate`) | 51 | the other party's device: a renegotiation the peer sent, relayed as is |
| `peer_call_camera` (`CallCamera`) | 59 | the other party's device, if it is video-active: the peer's camera went on or off |

A `CallSync` lists `CallState` entries: `call_id`, `peer_user_id`, `direction` (`IN` or
`OUT`), `status` (`RINGING` or `ACTIVE`), `media`, the offer (incoming ringing calls
only), `expires_at`/`expires_in_ms` (ringing only), `answered_at` (active only),
`peer_camera_on` (active only), `takes_video` and
`this_device` (the call's device on this side is this device: the caller's device for an
outgoing call, the answering device for an active incoming one, or a ringing device).

### 4.1 Field reference

Field names are as in `frame.proto` (protobuf.js with `keepCase: true` keeps them; most
generators turn them into camelCase). `bytes` ids are 16-byte UUIDs; proto3 `optional`
fields can be absent, which is not the same as zero.

| Message | Field (#) | Type | Meaning |
|---|---|---|---|
| `Identify` | `capabilities` (2) | `repeated Capability` | list `CAPABILITY_CALLS` to take calls |
| `Ready` | `capabilities` (4) | `repeated Capability` | `CAPABILITY_CALLS` when the server offers calls on this connection |
| `CallInvite` | `call_id` (1) | bytes | a new UUIDv7 chosen by the caller |
| | `callee_user_id` (2) | bytes | the user to call (not yourself) |
| | `offer_sdp` (3) | string | the SDP offer, audio only, ≤ 16384 bytes |
| | `media` (4) | `repeated CallMedia` | exactly `[CALL_MEDIA_AUDIO]`, or exactly `[CALL_MEDIA_AUDIO, CALL_MEDIA_VIDEO]` for a video call from a video-active connection |
| `CallAccept` | `call_id` (1), `answer_sdp` (2) | bytes, string | the SDP answer, audio only, ≤ 16384 bytes |
| `CallDecline` | `call_id` (1), `reason` (2, optional) | bytes, `CallEndReason` | `DECLINED` (default) or `BUSY` |
| `CallCancel` | `call_id` (1) | bytes | |
| `CallIce` (also `peer_call_ice`) | `call_id` (1) | bytes | |
| | `candidate` (2) | string | `RTCIceCandidate.candidate` (`candidate:…`, ≤ 512 bytes); empty with `end_of_candidates` |
| | `sdp_mid` (3, optional) | string | `RTCIceCandidate.sdpMid`, ≤ 32 bytes |
| | `sdp_mline_index` (4, optional) | uint32 | `RTCIceCandidate.sdpMLineIndex` |
| | `end_of_candidates` (5) | bool | no more candidates of this side for this ICE generation |
| | `username_fragment` (6, optional) | string | `RTCIceCandidate.usernameFragment`, ≤ 256 bytes; tells candidates of an ICE restart apart |
| `CallHangup` | `call_id` (1), `reason` (2, optional) | bytes, `CallEndReason` | `COMPLETED` (default) or `FAILED` |
| `CallRenegotiate` (also `peer_call_renegotiate`) | `call_id` (1), `sdp` (2), `type` (3) | bytes, string, `CallSdpType` | `CALL_SDP_TYPE_OFFER` or `CALL_SDP_TYPE_ANSWER` |
| `CallCamera` (also `peer_call_camera`) | `call_id` (1), `is_on` (2) | bytes, bool | the camera of the sender's side |
| `CallIncoming` | `call_id` (1), `caller_user_id` (2) | bytes | |
| | `offer_sdp` (3), `media` (4) | string, `repeated CallMedia` | the caller's offer. `media` also has `CALL_MEDIA_VIDEO` when the call was started as a video call |
| | `expires_at` (5) | int64 | ringing ends (µs since the epoch, server clock): display only |
| | `expires_in_ms` (6) | uint32 | ringing lasts this long from receipt: use it for the timer |
| | `takes_video` (7) | bool | the caller's device and this connection can both show video; also for an audio call |
| `CallAccepted` | `call_id` (1), `answer_sdp` (2), `answered_device_id` (3) | bytes, string, bytes | the callee's answer and the device that gave it |
| | `takes_video` (4) | bool | the caller's and the answering device can both show video |
| `CallTaken` | `call_id` (1) | bytes | another device of yours answered |
| `CallEnded` | `call_id` (1), `reason` (2), `duration_s` (3, optional) | bytes, `CallEndReason`, uint32 | `duration_s` only for answered calls |
| `CallError` | `call_id` (1), `code` (2), `message` (3), `retryable` (4), `retry_after_s` (5, optional) | bytes, `ErrorCode`, string, bool, uint32 | [§5](#5-error-codes) |
| `CallSync` | `calls` (1) | `repeated CallState` | the user's calls as this device sees them |
| `CallState` | `call_id` (1), `peer_user_id` (2), `direction` (3), `status` (4), `media` (5) | | `CALL_DIRECTION_IN`/`OUT`, `CALL_STATUS_RINGING`/`ACTIVE` |
| | `offer_sdp` (6, optional) | string | incoming ringing calls only |
| | `expires_at` (7), `expires_in_ms` (8) (optional) | int64, uint32 | ringing only |
| | `answered_at` (9, optional) | int64 | active only |
| | `this_device` (10) | bool | this device is the call's device on this side |
| | `peer_camera_on` (11) | bool | active only: the other party's camera is on |
| | `takes_video` (12) | bool | active: as in `CallAccepted`, for both parties. Ringing and incoming: as in `CallIncoming`. Ringing and outgoing: false |
| `CallHistoryChanged` | `latest_ended_at` (1, optional) | int64 | [§12](#12-call-history) |

Enums: `Capability` (`CAPABILITY_CALLS` = 1, `CAPABILITY_VIDEO_CALLS` = 8), `CallMedia`
(`AUDIO` = 1, `VIDEO` = 2), `CallEndReason` (`COMPLETED` 1, `MISSED` 2, `DECLINED` 3,
`CANCELLED` 4, `BUSY` 5, `FAILED` 6, `UNREACHABLE` 7), `CallSdpType` (`OFFER` 1, `ANSWER`
2), `CallDirection` (`IN` 1, `OUT` 2), `CallStatus` (`RINGING` 1, `ACTIVE` 2). Treat
unknown enum values and unknown frames as "ignore": later releases add values (such as
group calls) without breaking older clients.

## 5. Error codes

`CallError.code` is one of:

| Code | # | When | Retryable |
|---|---|---|---|
| `ERROR_CODE_ALREADY_ANSWERED` | 27 | `CallAccept` or `CallCancel` after a callee device answered | no |
| `ERROR_CODE_CALL_NOT_FOUND` | 28 | no such call for this device in this role: unknown, ended, another user's, or a frame the device may not send (for example `CallRenegotiate` while ringing, `CallIce` from a callee device before its accept). One answer for all: drop the call. It can overtake `CallEnded`: release the media, then wait briefly for the reason ([§7](#7-client-rules)) | no |
| `ERROR_CODE_IN_CALL` | 29 | the caller already has a call, ringing or active, on any of their devices | no |
| `ERROR_CODE_CALL_LIMIT` | 30 | the call's cap of `CallIce`, `CallRenegotiate` or `CallCamera` frames is reached ([§8](#8-limits)) | no |
| `ERROR_CODE_NOT_CONTACT` | 6 | not an accepted contact, a block either way, an agent rule, or no such user: indistinguishable | no |
| `ERROR_CODE_NOT_ALLOWED` | 31 | a call between two agents that are accepted contacts: agents talk in messages and cards only ([agent connections](superpowers/specs/2026-11-06-agent-connections-and-owner-view.md), D8); agents that are not contacts get `NOT_CONTACT` like anyone else | no |
| `ERROR_CODE_NOT_ALLOWED_BY_OWNER` | 34 | an owned agent's call to a person who is its accepted contact while its owner's call policy is `off` (the default) ([proactive agents](superpowers/specs/2026-11-09-proactive-agents.md)) | no: the owner changes the policy |
| `ERROR_CODE_WAITING_FOR_OWNER` | 33 | the same under the `ask` policy: a waiting action is stored and `CallError.action_id` names it | once the owner approves it: the agent may ring that person once within 15 minutes |
| `ERROR_CODE_INVALID` | 2 | malformed ids, a `call_id` that is not a UUIDv7, calling oneself, a bad or oversize SDP, video where it is not possible ([§20](#20-video)), a bad candidate, a reason the frame does not allow, the same `call_id` invited by another device | no |
| `ERROR_CODE_RATE_LIMITED` | 23 | too many `CallInvite` per hour, with `retry_after_s` | yes, after `retry_after_s` |
| `ERROR_CODE_NOT_AVAILABLE` | 24 | calls are not offered on this connection (not calls-active) | no |
| `ERROR_CODE_UNAVAILABLE` | 9 | Redis or message-svc unavailable, or too many concurrent changes to the call | yes |

Busy and unreachable callees are not errors: the invite is answered `CallEnded BUSY` or
`CallEnded UNREACHABLE`.

## 6. Call flow

The normal flow, a callee with two devices:

```mermaid
sequenceDiagram
    participant A as Caller device
    participant S as Server (gateway + message-svc)
    participant B1 as Callee device 1
    participant B2 as Callee device 2
    A->>S: CallInvite (call_id, offer)
    S->>B1: CallIncoming (offer, expires_in_ms)
    S->>B2: CallIncoming (offer, expires_in_ms)
    A->>S: CallIce (trickled, buffered while ringing)
    B1->>S: CallAccept (answer)
    S->>A: CallAccepted (answer, answered_device_id)
    S->>B2: CallTaken
    S->>B1: peer_call_ice (the buffered caller candidates, in order)
    A->>S: CallIce
    S->>B1: peer_call_ice
    B1->>S: CallIce
    S->>A: peer_call_ice
    Note over A,B1: audio flows peer to peer, never through the server
    A->>S: CallHangup (COMPLETED)
    S->>A: CallEnded (COMPLETED, duration_s)
    S->>B1: CallEnded (COMPLETED, duration_s)
```

How a call ends (`CallEnded.reason`):

| Reason | When | Sent to |
|---|---|---|
| `COMPLETED` | a party sent `CallHangup` (reason `COMPLETED` or absent) after the answer | both party devices, with `duration_s` |
| `MISSED` | nobody answered before ringing timed out (`calls.ringSeconds`), or an accept arrived after it | the caller's device and the ringing devices (a late accepter too) |
| `DECLINED` | a ringing callee device sent `CallDecline` (or `CallHangup`) | the caller's device and the ringing devices |
| `CANCELLED` | the caller sent `CallCancel` (or `CallHangup`) while ringing | the caller's device and the ringing devices |
| `BUSY` | the callee is in a call or ringing for one (immediate answer to the invite), or a ringing device declined with `BUSY` | the caller's device (and the ringing devices for a decline) |
| `FAILED` | a party hung up with `FAILED`, or a party device stayed disconnected longer than `calls.disconnectGraceSeconds` (also the caller's device while ringing) | every device involved (`duration_s` once answered) |
| `UNREACHABLE` | the callee has no calls-active device online, and [web push](web-push.md) reaches none (mostly the immediate answer to the invite) | the caller's device |

`duration_s` counts whole seconds from the answer to the end and is set only for calls
that were answered. A block does not end a call already ringing or active; it prevents the
next one.

A user has at most one call, ringing or active, across all their devices. Resending a
`CallInvite` with the same `call_id` from the same device while it rings is a harmless
retry; resending `CallAccept` from the answering device sends `CallAccepted` to the caller
again.

### 6.1 Every ending, step by step

In the diagrams `A` is the caller's device, `S` the server, `B1`/`B2` the callee's
devices. Frames the server sends to several devices are sent to each of them.

**Declined.** A ringing device refuses (`CallDecline`, or `CallHangup` while ringing). A
decline with `reason: BUSY` (the user is busy elsewhere, for example in a call in another
app) ends the call `BUSY` instead.

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device 1
    participant B2 as Callee device 2
    A->>S: CallInvite
    S->>B1: CallIncoming
    S->>B2: CallIncoming
    B1->>S: CallDecline (DECLINED)
    S->>A: CallEnded (DECLINED)
    S->>B1: CallEnded (DECLINED)
    S->>B2: CallEnded (DECLINED)
```

**Cancelled.** The caller gives up while it rings (`CallCancel`, or `CallHangup`). If an
accept won the race, the cancel is answered `CallError ALREADY_ANSWERED`: the call is
connected, hang it up.

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device
    A->>S: CallInvite
    S->>B1: CallIncoming
    alt the cancel wins
        A->>S: CallCancel
        S->>A: CallEnded (CANCELLED)
        S->>B1: CallEnded (CANCELLED)
    else B1 accepted first
        B1->>S: CallAccept
        S->>A: CallAccepted
        A->>S: CallCancel
        S->>A: CallError (ALREADY_ANSWERED)
        A->>S: CallHangup
        S->>A: CallEnded (COMPLETED)
        S->>B1: CallEnded (COMPLETED)
    end
```

**Missed.** Nobody answers within `calls.ringSeconds` (45 s). An accept that arrives after
the deadline ends the call `MISSED` too, for the late accepter as well. Clients also stop
ringing locally after `expires_in_ms`, in case the `CallEnded` is lost.

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device
    A->>S: CallInvite
    S->>B1: CallIncoming (expires_in_ms 45000)
    Note over S: 45 s pass
    S->>A: CallEnded (MISSED)
    S->>B1: CallEnded (MISSED)
```

**Busy.** The callee is in a call or ringing for one, on any device: the invite is
answered at once and nothing rings. A caller that already has a call gets `CallError
IN_CALL` instead.

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device (in another call)
    A->>S: CallInvite
    S->>A: CallEnded (BUSY)
    Note over B1: nothing is sent to the callee
```

**Unreachable.** No device of the callee is calls-active (offline, or only clients without
call support): the invite is answered at once. The callee gets no history row for it.
With [web push](web-push.md) on, a subscribed device rings instead. The caller gets
`UNREACHABLE` some seconds later when no push could be handed over.

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    A->>S: CallInvite
    S->>A: CallEnded (UNREACHABLE)
```

**Taken on another device.** The first accept wins; the other ringing devices stop.
A second accept is refused.

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device 1
    participant B2 as Callee device 2
    A->>S: CallInvite
    S->>B1: CallIncoming
    S->>B2: CallIncoming
    B1->>S: CallAccept
    S->>A: CallAccepted (answered_device_id = B1)
    S->>B2: CallTaken
    B2->>S: CallAccept (too late)
    S->>B2: CallError (ALREADY_ANSWERED)
```

**Failed: a disconnect longer than the grace.** A party device's connection drops (the
gateway sees the close, or the heartbeat times out after 2.5 heartbeats) and it does not
come back within `calls.disconnectGraceSeconds` (30 s). The same applies to the caller
while it rings. A party can also end a call `FAILED` itself (`CallHangup` with
`reason: FAILED`, for example when ICE never connects).

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device
    Note over A,B1: active call, audio peer to peer
    B1--xS: connection lost
    Note over S: grace (30 s) runs
    S->>A: CallEnded (FAILED, duration_s)
    Note over B1: on reconnect: CallSync without the call, so drop it
```

**Reconnect within the grace: CallSync and an ICE restart.** Media is peer to peer and
usually survives a signalling drop. After reconnecting, the device reads `CallSync`; for
its active call (`this_device`) it fetches fresh ICE servers, calls
`setConfiguration()`, creates an offer with `iceRestart: true` and sends it as
`CallRenegotiate`. (Create the offer explicitly: `restartIce()` relies on
`negotiationneeded`, which does not fire while an offer is pending, for example for a
caller that missed `CallAccepted` while it was away; the new offer replaces that one.)
Either side may restart; if both do at once, perfect negotiation resolves it
([§7](#7-client-rules)).

```mermaid
sequenceDiagram
    participant A as Caller
    participant S as Server
    participant B1 as Callee device
    Note over A,B1: active call
    B1--xS: connection lost (network change)
    B1->>S: reconnect, Identify (CAPABILITY_CALLS)
    S->>B1: Ready
    S->>B1: CallSync (the call: ACTIVE, this_device)
    B1->>S: GET /v1/calls/ice-servers (fresh TURN credentials)
    B1->>S: CallRenegotiate (offer, ICE restart)
    S->>A: peer_call_renegotiate (offer)
    A->>S: CallRenegotiate (answer)
    S->>B1: peer_call_renegotiate (answer)
    B1->>S: CallIce ...
    S->>A: peer_call_ice ...
    A->>S: CallIce ...
    S->>B1: peer_call_ice ...
    Note over A,B1: audio continues on the new path
```

**Renegotiation glare.** Both sides send an offer at once. The impolite caller ignores
the callee's offer and keeps its own; the polite callee rolls its own back, answers the
caller's offer, and renegotiates again later if it still needs to.

```mermaid
sequenceDiagram
    participant A as Caller (impolite)
    participant S as Server
    participant B1 as Callee (polite)
    A->>S: CallRenegotiate (offer a)
    B1->>S: CallRenegotiate (offer b)
    S->>B1: peer_call_renegotiate (offer a)
    S->>A: peer_call_renegotiate (offer b)
    Note over A: collision, impolite: ignore offer b
    Note over B1: collision, polite: roll back b, apply a
    B1->>S: CallRenegotiate (answer to a)
    S->>A: peer_call_renegotiate (answer)
```

## 7. Client rules

- **Only the caller makes the initial offer**, in `CallInvite`. The callee answers in
  `CallAccept`.
- **Renegotiation** (`CallRenegotiate`: ICE restart, later media changes) may come from
  either side once the call is active. Resolve glare with
  [perfect negotiation](https://developer.mozilla.org/en-US/docs/Web/API/WebRTC_API/Perfect_negotiation):
  the **callee is polite**, the caller impolite.
- **Trickle ICE**: send each local candidate as `CallIce` as it is gathered, then one with
  `end_of_candidates: true` and an empty candidate. The caller may trickle while ringing
  (the server buffers up to 32 and hands them to the answering device right after its
  accept). The callee sends `CallAccept` first and its candidates after (a callee
  `CallIce` before the accept is `CALL_NOT_FOUND`).
- **Buffer peer ICE**: `peer_call_ice` may arrive before the client has applied
  `CallAccepted` (caller) or set the remote description (callee). Queue candidates per
  `call_id` and add them once the remote description is set.
- **Ringing**: ring locally for `expires_in_ms` from receipt (not until `expires_at`: the
  device clock may be skewed); stop on `CallTaken` or `CallEnded`.
- **After every reconnect**, read `CallSync`: drop every local call it does not list; a
  listed ringing incoming call can still be answered (its offer is included); for a
  listed `ACTIVE` call with `this_device`, restart ICE with a `CallRenegotiate` offer
  created with `iceRestart`. A party device that stays away longer than the disconnect
  grace ends the call `FAILED`.
- **`CallCancel` answered `ALREADY_ANSWERED`** means the call connected: send
  `CallHangup` to end it.
- **`CALL_NOT_FOUND`**: the call is gone for this device; release its media at once. It can
  overtake `CallEnded`, so wait up to 2 seconds for `CallEnded` or `CallTaken` and show that
  reason. If a `CallSync` in that time lists the call as outgoing or active on this device,
  send `CallHangup`. A listed ringing incoming call rings again: a hang-up would decline it.
- On `CallEnded`, release the call's media and close the peer connection.
- **Offer/answer roles in short**: the initial offer is the caller's (`CallInvite`), the
  initial answer the callee's (`CallAccept`); never send `CallRenegotiate` before the call
  is active (it is `CALL_NOT_FOUND` while ringing). Ignore `negotiationneeded` until the
  call is active: browsers fire it for the first `addTrack`, which the invite already
  covers.
- **Perfect negotiation in code** (what [`calls.js`](examples/calls/calls.js) does): keep
  `makingOffer` while creating a renegotiation offer; on `peer_call_renegotiate` with an
  offer, `collision = makingOffer || pc.signalingState !== "stable"`; the caller
  (impolite) drops a colliding offer, the callee (polite) applies it with
  `setRemoteDescription` (which rolls back its own) and answers with
  `setLocalDescription()` sent as `CallRenegotiate` type `ANSWER`. Ignore
  `addIceCandidate` errors for candidates of an offer you ignored.
- **ICE restarts** make new ICE credentials: send `username_fragment` with each candidate
  so the peer can match candidates to the right generation, and send `end_of_candidates`
  once per generation. Fetch new ICE servers first: TURN credentials expire after
  `calls.turn.ttlSeconds`.
- **Restart ICE also when the path breaks**: on `connectionState` `failed` (or
  `disconnected` for longer than a few seconds) during an active call, restart ICE.
- **One call per user**: your own other devices cannot place or take a second call while
  you are in one (`IN_CALL`, `BUSY`); show that instead of an error.
- **Token refresh**: answer `AuthExpiring` with `ReAuth` as for messaging; a closed
  connection (4002) only starts the disconnect grace, so reconnect with a fresh token
  quickly.

## 8. Limits

| Limit | Value | Refused with |
|---|---|---|
| SDP (offer, answer, renegotiation) | at most 16 KiB (16384 bytes) of UTF-8; lines `<letter>=<value>`, first line `v=0`; at least one `m=audio` and no other `m=` kind. A renegotiation may also hold one `m=video` when the call takes video | `INVALID` |
| ICE candidate | at most 512 bytes of printable ASCII starting with `candidate:` (or empty with `end_of_candidates`); `sdp_mid` at most 32 bytes, `username_fragment` at most 256 | `INVALID` |
| `CallIce` per side per call | 200 | `CALL_LIMIT` |
| Caller `CallIce` buffered before the answer | 32 | `CALL_LIMIT` |
| `CallRenegotiate` per side per call | 20 | `CALL_LIMIT` |
| `CallCamera` per side per call, also when the state is the same | 200 | `CALL_LIMIT` |
| `CallInvite` per user per hour, refused or not | `calls.attemptsPerHour` (30) | `RATE_LIMITED` with `retry_after_s` |
| Calls per user | one, ringing or active, across all devices | `IN_CALL` (caller) or `CallEnded BUSY` (callee) |

Who may call whom: accepted contacts, and an owned agent with its owner (only its owner calls
an agent). An agent calls its owner at any time, and a person who is its accepted contact
under its owner's call policy ([proactive agents](superpowers/specs/2026-11-09-proactive-agents.md)):
`off` (the default) answers `NOT_ALLOWED_BY_OWNER`; `ask` answers `WAITING_FOR_OWNER` with
`CallError.action_id`, and once the owner approves, the agent may ring that person once
within 15 minutes; `allowed` lets it call, ten calls a day. Calls an agent starts are
marked `started_by_agent` in both participants' history. Two agents never call each other,
even when they are contacts (`NOT_ALLOWED`). An agent's owner reads the agent's call
history read only through `GET /v1/agents/{agent_id}/calls` ([agent connections](superpowers/specs/2026-11-06-agent-connections-and-owner-view.md#53-owner-view)).

## 9. Privacy

- The server never sees media: sound and picture go peer to peer, encrypted end to end by
  DTLS-SRTP.
- With video the server knows three more facts: whether a call was started as a video call,
  whether each device can show video, and whether a camera is on. The last two are only in the
  call's Redis record. The history keeps one word, `audio` or `video`.
- Camera changes are not logged, and the audit lines of a call do not mention video. When the
  gateway closes a connection for too many frames, it logs how many of each kind came. It counts
  `CallCamera` there as `call_renegotiate`.
- `takes_video` tells the person who is called that the caller's app can show video. It says
  nothing about a camera.
- It relays SDP and ICE candidates as opaque strings, after the contact policy, and only
  to the call's devices: the offer to the callee's ringing devices (in `CallIncoming` and
  `CallSync`), the answer to the caller's device, the callee's candidates only after the
  callee accepted, and the caller's pre-answer candidates only to the answering device
  (ringing devices never receive them). Ringing devices that did not answer never learn
  the caller's addresses from candidates.
- SDP and candidates are kept only in the call's Redis record while the call lives, and
  never appear in logs, metrics or audit lines (the audit records `call.started` and
  `call.ended` with ids, reason and duration only). The gateway never logs WebSocket
  payloads, even at `RUST_LOG=trace`.
- **Use trickle ICE** so the offer carries no candidates: then the callee's ringing
  devices, which receive the offer, learn none of the caller's addresses.
- `iceTransportPolicy: "relay"` with the servers of `GET /v1/calls/ice-servers` keeps
  both sides' IP addresses from each other (the peer sees only the relay). TURN
  credentials name the user they were minted for and are never logged.
- Call history holds ids, times, direction, duration, outcome and `audio` or `video` only (never
  SDP, candidates or addresses). Each participant has a row of their own; only they read or hide
  it ([§12](#12-call-history)). Rows are deleted after `calls.historyDays` (90 days).

## 10. Configuration

Chart values (validated by the chart and by the services at start):

| Value | Default | Range | Env |
|---|---|---|---|
| `calls.enabled` | `false` | `true` or `false` | `PUSH_CALLS_ENABLED` (`1`/`0`) on the gateway and message-svc |
| `calls.ringSeconds` | `45` | integer 10–120 | `PUSH_CALLS_RING_SECONDS` (message-svc) |
| `calls.disconnectGraceSeconds` | `30` | integer 5–120 | `PUSH_CALLS_DISCONNECT_GRACE_SECONDS` (message-svc) |
| `calls.attemptsPerHour` | `30` | integer 1–1000 | `PUSH_CALLS_ATTEMPTS_PER_HOUR` (gateway) |
| `calls.historyDays` | `90` | integer 1–3650 | `PUSH_CALLS_HISTORY_DAYS` (message-svc): call history retention, applied whether calls are enabled or not |
| `calls.turn.*` | `mode: internal` | see [§13.3](#133-chart-values) | `PUSH_TURN_*` (auth-svc), the coturn objects |
| `webPush.*` | `enabled: false` | see [web-push.md](web-push.md#2-set-up) | `PUSH_WEB_PUSH_*` (message-svc) |

The chart refuses an invalid value naming it, for example `"calls.historyDays must be an integer from 1 to 3650"`; the services refuse it at start naming the variable.

### 10.1 Validation messages

`helm install`/`upgrade` stops with one of these (`calls.turn.*` is validated when
`calls.enabled` is true, `calls.turn.mode` always):

| Value | Message |
|---|---|
| `calls.enabled` | `calls.enabled must be true or false` |
| `calls.ringSeconds`, `disconnectGraceSeconds`, `attemptsPerHour`, `historyDays` | `calls.<name> must be an integer from <min> to <max>` |
| `calls.turn.mode` | `calls.turn.mode must be internal, external or stun-only` |
| `calls.turn.ttlSeconds` | `calls.turn.ttlSeconds must be an integer from 60 to 86400` |
| `calls.turn.stunUrls` | `calls.turn.stunUrls must be a list of stun: or stuns: URLs`; with `stun-only`: `calls.turn.stunUrls must not be empty with calls.turn.mode stun-only` |
| `calls.turn.internal.enabled` | `calls.turn.internal.enabled must be true or false` |
| `calls.turn.internal.publicHost` | `calls.turn.internal.publicHost must be the DNS name or IP address clients reach coturn at` |
| `calls.turn.internal.realm` | `calls.turn.internal.realm must be empty or a DNS-like name` |
| `calls.turn.internal.externalIp` | `calls.turn.internal.externalIp must be empty or an IP address`; missing: `calls.turn.internal.externalIp must be set (or calls.turn.internal.service.loadBalancerIP, or an IP address as publicHost): coturn advertises it as its relay address` |
| `calls.turn.internal.ports.*` | `calls.turn.internal.ports.<udp\|tcp\|tls> must be an integer from 1 to 65535`; `calls.turn.internal.ports.tls must differ from calls.turn.internal.ports.tcp`; `calls.turn.internal.ports.<name> must not be within calls.turn.internal.relayPortRange` |
| `calls.turn.internal.relayPortRange` | `calls.turn.internal.relayPortRange must be "<min>-<max>" with 1024 <= min <= max <= 65535 and at most 500 ports` |
| `calls.turn.internal.tlsSecret` | `calls.turn.internal.tlsSecret must be empty or a Secret name` |
| `calls.turn.internal.service.*` | `calls.turn.internal.service.type must be LoadBalancer or ClusterIP`; `calls.turn.internal.service.annotations must be a string-valued annotation map`; `calls.turn.internal.service.loadBalancerIP must be empty or an IP address` |
| `calls.turn.internal.resources` | `calls.turn.internal.resources must be a map of Kubernetes container resources` |
| `calls.turn.internal.deniedPeerCidrs` | empty: `calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs`; a bad entry: `calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs (network addresses such as 10.244.0.0/16 or fd00:10:244::/56; at least /8 for IPv4, /16 for IPv6, not starting at ::), not <value>`; a malformed range: `files/coturn/denied-peers.txt or calls.turn.internal.deniedPeerCidrs holds "<value>", which is not a CIDR`; an IPv4-mapped entry: `calls.turn.internal.deniedPeerCidrs must not hold IPv4-mapped IPv6 CIDRs (within ::ffff:0:0/96; Kubernetes refuses them in NetworkPolicy ipBlock): list the IPv4 CIDR instead, not <value>` |
| `calls.turn.internal.quotas.*` | `calls.turn.internal.quotas.<user\|total\|maxBps\|capacityBps> must be an integer from <min> to <max>`; `calls.turn.internal.quotas.capacityBps must be 0 or a multiple of calls.turn.internal.quotas.maxBps` |
| `calls.turn.internal.image` | `calls.turn.internal.image must be <repository>:<tag>@sha256:<64 hex digits>` |
| `calls.turn.internal.metricsPeers` | `calls.turn.internal.metricsPeers requires namespaceSelector and podSelector as non-empty label maps on every peer` |
| `calls.turn.external.provider` | `calls.turn.external.provider must be generic, cloudflare or twilio` |
| `calls.turn.external.urls` | `calls.turn.external.urls must be a non-empty list of turn: or turns: URLs` |
| `calls.turn.external.*Secret`, `sharedSecret` | `<value> must name a key of the Secret, not hold the secret`; with `secrets.volume`: `<value> must be empty with secrets.volume: the file comes from secrets.files.<key>`; `external` without a consumer-managed Secret: `calls.turn.mode external needs the provider's secret in a consumer-managed Secret: set secrets.existingSecret or secrets.volume` |
| `calls.turn.external.cloudflare.keyId` | `calls.turn.external.cloudflare.keyId must be set to the TURN key id (1 to 64 letters and digits)` |
| `calls.turn.external.twilio.accountSid` | `calls.turn.external.twilio.accountSid must be AC followed by 32 hexadecimal digits` |

The services check their variables again at start and stop with an error that names the
variable and the rule, for example `PUSH_CALLS_RING_SECONDS` (10 to 120),
`PUSH_CALLS_DISCONNECT_GRACE_SECONDS` (5 to 120), `PUSH_CALLS_ATTEMPTS_PER_HOUR` (1 to
1000), `PUSH_CALLS_HISTORY_DAYS` (1 to 3650), `PUSH_CALLS_ENABLED` (`1` or `0`),
`PUSH_TURN_*` ([§13.3](#133-chart-values)); secret values are never echoed.

## 11. Metrics

message-svc serves Prometheus text (format 0.0.4) at `GET /metrics` on its health
listener (`PUSH_HEALTH_ADDR`, port 8081). While calls are disabled it holds only the call
history families.
Labels are reasons, codes and frame kinds only, never call content.

| Metric | Type | Labels |
|---|---|---|
| `push_calls_started_total` | counter | — |
| `push_calls_answered_total` | counter | — |
| `push_calls_ended_total` | counter | `reason`: completed, missed, declined, cancelled, busy, failed, unreachable |
| `push_call_frames_refused_total` | counter | `code`: not_contact, call_not_found, invalid, already_answered, in_call, call_limit, unavailable |
| `push_call_setup_seconds` | histogram | — (an accept received → `CallAccepted` published) |
| `push_call_signal_seconds` | histogram | `frame`: invite, accept, decline, cancel, ice, hangup, renegotiate, camera (time to handle and publish a call frame) |
| `push_calls_live` | gauge | — (calls ringing or active; absent while Redis does not answer) |
| `push_call_history_rows_deleted_total` | counter | — (rows deleted by the retention purge; also with calls disabled) |
| `push_call_history_write_failures_total` | counter | — (ended calls whose history rows could not be stored after 3 attempts; also with calls disabled) |

Rate-limited invites are refused by the gateway before they reach message-svc and are not
counted here. Web push has a metric of its own ([web-push.md](web-push.md#7-metrics)).

auth-svc serves its TURN credential counters the same way, at `GET /metrics` on its
health port (8081; empty without TURN settings), labelled by `mode` (`internal`,
`generic`, `cloudflare`, `twilio`, `stun-only`) only:

| Metric | Type | Labels |
|---|---|---|
| `push_turn_credentials_issued_total` | counter | `mode` (ICE server lists handed out) |
| `push_turn_credentials_failures_total` | counter | `mode` (requests answered `turn_unavailable`, also to agents of a disabled owner; one such agent that keeps asking adds up to 60 an hour) |
| `push_turn_provider_requests_total` | counter | `provider`, `outcome`: `ok`, `error` (cloudflare and twilio: calls to the provider; the rest were served from memory) |

coturn's own allocations and relayed traffic: [§13.4](#134-coturn-in-the-chart).

## 12. Call history

Calls are kept apart from conversations: nothing about a call is ever written into a
conversation (there are no "missed call" messages). Instead each participant has a call
history, served by auth-svc with the same access token as the rest of the HTTP API.

**What is recorded.** When a call ends, message-svc stores one row per participant: the
caller's (`direction: "out"`) always, and the callee's (`direction: "in"`) for every
outcome except `unreachable` (the callee never saw that call). Invites answered at once
with `CallEnded BUSY` are recorded too, for both sides; `UNREACHABLE` only for the caller.
Ringing and active calls are not in the history; they are in `CallSync`. The `outcome` is
the `CallEnded.reason` the call ended with.

### `GET /v1/calls`

```
GET /v1/calls?before=<cursor>&since=<cursor>&limit=50
Authorization: Bearer <access token>
```

All parameters are optional. The answer lists the caller's own calls that they did not
hide, **newest first** (by end time, then call id):

```json
{
  "calls": [
    {
      "call_id": "01937a4e-…",
      "peer_user_id": "01936f02-…",
      "direction": "in",
      "started_at": "2026-11-03T17:41:05.120Z",
      "answered_at": "2026-11-03T17:41:09.002Z",
      "ended_at": "2026-11-03T17:43:10.877Z",
      "duration_s": 121,
      "outcome": "completed",
      "started_by_agent": false,
      "media": "audio",
      "cursor": "MTc2MjE5MTc5MDg3NzAwMDowMTkzN2E0ZS0…"
    }
  ],
  "next": "MTc2MjE5MTc5MDg3NzAwMDowMTkzN2E0ZS0…"
}
```

| Field | Meaning |
|---|---|
| `call_id` | the call's id (the `call_id` of its frames) |
| `peer_user_id` | the other participant |
| `direction` | `out`: you called; `in`: you were called |
| `started_at` | when the call was invited (RFC 3339, UTC, milliseconds; server clock) |
| `answered_at` | when it was answered; absent for calls never answered |
| `ended_at` | when it ended |
| `duration_s` | whole seconds from the answer to the end; `0` for calls never answered |
| `outcome` | `completed`, `missed`, `declined`, `cancelled`, `busy`, `failed` or `unreachable` (as `CallEnded.reason`) |
| `started_by_agent` | `true` when the caller was an owned agent ([proactive agents](superpowers/specs/2026-11-09-proactive-agents.md)) |
| `media` | `video` when the call was started as a video call, also when nobody answered, or when a camera was on during it. Else `audio`. Both participants see the same |
| `cursor` | this call's position, for `before` and `since` |
| `next` | present only when the page is full (`limit` calls): the last call's cursor; ask again with `before=<next>` for older calls |

- `limit`: 1 to 100, default 50.
- `before=<cursor>`: only calls strictly older than that position (paging back).
- `since=<cursor>`: only calls strictly newer than that position (what is new since you
  last looked). `before` and `since` combine.
- Cursors are opaque strings (URL-safe, no padding); pass them back unchanged. Paging with
  `next` never repeats or skips a call, even when calls end in the same millisecond.
- Errors: `400 invalid` naming `limit`, `before`, `since` or `query` (a parameter given
  twice); `401` without a valid access token; `429 rate_limited` (120 requests per minute
  per user, 600 per IP, shared with `DELETE`); `503 unavailable` (retryable) when
  message-svc does not answer.
- Never cached (`Cache-Control: no-store`).

### `DELETE /v1/calls/{call_id}`

Hides the call from **your** history only: the other participant still sees it, and the
call itself is unaffected. Answers `204` whether or not you had such a call (the answer
never tells which calls exist); a hidden call stays hidden, even if it is recorded again.
`400 invalid` (`call_id`) when the id is not a UUID. Audited as `calls.history.hidden`
(the security log of auth-svc); reads are not audited.

### Missed-call badge: `CallHistoryChanged` and `since`

Every calls-active device of a user receives the server frame `call_history_changed`
(`CallHistoryChanged`, field 52) when a call of theirs ended and its row is stored
(`latest_ended_at`: the call's end, microseconds since the Unix epoch), or when one of
their devices hid a call (`latest_ended_at` absent). It never carries the call: refresh
the history. A recipe for a badge:

1. Keep the `cursor` of the newest call the user has seen (for example when they open the
   call list).
2. On `CallHistoryChanged`, and after every reconnect (the event is not replayed),
   `GET /v1/calls?since=<that cursor>`; count the calls with `direction: "in"` and
   `outcome: "missed"` (and `busy`, if you show those).
3. When the user opens the call list, store the newest `cursor` again.

Devices that are not calls-active (older clients, apps without call UI) do not receive
the frame; they can poll with `since`.

### Retention

message-svc deletes rows of calls that ended more than `calls.historyDays` days ago
(`PUSH_CALLS_HISTORY_DAYS`, default 90, 1 to 3650), hidden or not, every hour (and at
start), in batches of 1000. The purge runs whether calls are enabled or not, so history
recorded while calls were on still expires after they are switched off. Each replica
purges; deleting is idempotent. A shorter retention takes effect within an hour of the
change.

### Storage and privacy

- The rows live in message-svc's database (`messaging.call_history`, migration
  `0008_call_history.sql`, a new table only). They hold ids, times, direction, duration,
  outcome and media: never SDP, candidates or IP addresses.
- Migration `0039_call_media.sql` adds the column `media`. It does not rewrite the table. The
  calls from before it are `audio`.
- `GET` reads only the rows of the user in the access token; `DELETE` sets the hidden
  time on that user's row only. There is no way to name another user.
- A failed write (the database unavailable) is retried three times, then logged with the
  call id and counted (`push_call_history_write_failures_total`); the call has ended
  regardless.

## 13. TURN

Two devices behind symmetric NATs or restrictive firewalls cannot reach each other
directly: their media must go through a relay (TURN). auth-svc hands each signed-in user
short-lived TURN credentials for the relay the deployment chose:

| `calls.turn.mode` | Relay | Credentials |
|---|---|---|
| `internal` (default) | **coturn deployed by the chart** ([§13.4](#134-coturn-in-the-chart)) | TURN REST: `username = "<expiry unix seconds>:<user id>"`, `credential = base64(HMAC-SHA1(turn-shared-secret, username))`; coturn checks them with `use-auth-secret` |
| `external`, `provider: generic` | a provider or a coturn of your own speaking the TURN REST scheme (Xirsys, a self-run coturn, …) at `external.urls` | the same scheme with the provider's shared secret |
| `external`, `provider: cloudflare` | Cloudflare Realtime TURN | auth-svc calls `POST https://rtc.live.cloudflare.com/v1/turn/keys/<keyId>/credentials/generate-ice-servers` with the key's API token (`Bearer`) and `{"ttl": ttlSeconds}`, and hands out the `iceServers` of the answer (URLs on port 53 are dropped: browsers block them) |
| `external`, `provider: twilio` | Twilio Network Traversal Service | auth-svc calls `POST https://api.twilio.com/2010-04-01/Accounts/<accountSid>/Tokens.json` with Basic auth (account SID and auth token) and `Ttl=ttlSeconds`, and hands out its `ice_servers` (lifetime: the shorter of `ttlSeconds` and Twilio's `ttl`) |
| `stun-only` | none: `relay: false`. No relay: calls between strict networks fail | none |

Provider credentials are kept per user in auth-svc's memory and handed out again until a
minute (a fifth of `ttlSeconds` when that is shorter) before they expire; concurrent
requests of one user make one provider call. Each auth-svc replica keeps its own.

### 13.1 The API

`GET /v1/calls/ice-servers` with the access token (`Authorization: Bearer …`). It
answers `200`:

```json
{
  "ice_servers": [
    { "urls": ["stun:turn.example.com:3478"] },
    {
      "urls": [
        "turn:turn.example.com:3478?transport=udp",
        "turn:turn.example.com:3478?transport=tcp",
        "turns:turn.example.com:5349?transport=tcp"
      ],
      "username": "1793729000:0193f0c2-6f0e-7c4d-9a2b-1c3d4e5f6a7b",
      "credential": "VQi7KgKAXiAc6ZhbTP2coGjJMjw="
    }
  ],
  "expires_at": "2026-11-03T18:43:20Z",
  "relay": true
}
```

- `ice_servers` is the browser's `RTCConfiguration.iceServers` as is (`urls`,
  `username`, `credential`); STUN entries have no credentials. Pass it unchanged:
  `new RTCPeerConnection({ iceServers: body.ice_servers })`.
- `expires_at` (RFC 3339, UTC): the credentials stop working then; an allocation made
  before keeps working while it is refreshed. Fetch new servers for every call, or when
  fewer than 60 s are left, and hand them to a running call with
  `RTCPeerConnection.setConfiguration()` before an ICE restart.
- `relay`: whether a TURN server is among them (`false` in `stun-only` mode). Without a
  relay, calls between symmetric NATs fail: say so instead of ringing for nothing, or
  offer the call anyway.
- For IP privacy use `iceTransportPolicy: "relay"` (only with `relay: true`).

Errors use the API's format (`{"error": {"code", "message", "retryable"}}`):

| Status | `code` | When |
|---|---|---|
| 401 | `unauthorized`, `token_expired` | no or a bad access token |
| 429 | `rate_limited` (`Retry-After`) | more than 60 requests per user per hour (600 per IP) |
| 503 | `turn_unavailable` (`Retry-After: 30`, retryable) | no TURN configured (`calls.enabled` false), the provider failed or answered with nothing usable, or the caller is an agent whose owner is disabled. The answer does not say which. The API never returns servers that could not work |

Client SDKs: push-sdk's `Calls::ice_servers()` ([§18](#18-push-sdk)).

### 13.2 Security

- **Credentials** are scoped to the user (the username names them; provider credentials
  are minted per user), short-lived (`ttlSeconds`, 10 minutes by default), minted only for
  a valid access token, served with `Cache-Control: no-store` over HTTPS, and never
  logged: auth-svc's logs, audit lines and metrics carry no credential, username, secret
  or provider token (`Debug` output is redacted; tests check the logs). A leaked
  credential works until it expires, for at most `quotas.user` allocations.
- **An agent counts against its owner.** The user id in an agent's credentials is its
  owner's, so a person and all their agents share one `quotas.user`. An agent whose owner is
  disabled gets no credentials (`turn_unavailable`).
- **An open relay outlives its credentials.** coturn checks the expiry only when a relay is
  allocated. A client that keeps refreshing keeps the relay, also after its person was
  disabled. To end it, disable the person, wait `ttlSeconds`, then restart coturn. An
  earlier restart is not enough: credentials that are still valid open a new relay.
- **Provider secrets** (Cloudflare API token, Twilio auth token, a generic shared secret)
  come only from the Secret or a mounted file, never from chart values: the `…Secret`
  values name a Secret key. auth-svc calls providers over HTTPS with a 5 s timeout and
  logs only the HTTP status of a failure.
- **A public relay is an open UDP port range.** Anyone can reach coturn's ports; only
  holders of valid credentials can allocate. What keeps the relay from becoming an SSRF
  or lateral-movement tool is that coturn **never relays to internal addresses**
  (`denied-peer-ip`): RFC 1918, CGNAT (100.64/10, which includes Alibaba's metadata),
  loopback, link-local (169.254/16, the AWS/Azure/GCP metadata 169.254.169.254), Oracle's
  192.0.0.192, Azure's host address 168.63.129.16, multicast and reserved ranges,
  documentation ranges, and the IPv6 equivalents (ULA fc00::/7 with AWS's
  fd00:ec2::254, link-local, site-local, multicast, and the IPv4-embedding IPv4-mapped,
  IPv4-translated, NAT64, Teredo and 6to4 ranges, and special ranges such as benchmarking), plus your cluster's pod and service CIDRs
  (`deniedPeerCidrs`, required). The list is
  [`files/coturn/denied-peers.txt`](../deploy/helm/push-messenger/files/coturn/denied-peers.txt);
  an integration test proves the real coturn refuses these peers (403). The coturn pod's
  NetworkPolicy repeats the list as egress exceptions (less the IPv4-mapped range, which
  Kubernetes refuses in `ipBlock`, [§13.4](#134-coturn-in-the-chart)), as a second layer
  where the CNI enforces policies.
- **No TCP to peers.** `no-tcp-relay` is always set, and there is no value to change it.
  With TCP peers (RFC 6062) a signed-in person could use the relay as a TCP proxy to any
  public address. Calls never need them: browsers and the media helper ask for a UDP relay
  only. A client that cannot use UDP still reaches coturn itself over TCP or TLS. coturn
  refuses a TCP relay with 442. The NetworkPolicy lets the pod open UDP only.
- **No UDP to ports below 1024.** The NetworkPolicy keeps the relay away from DNS, NTP and
  other servers. A peer behind a rare router that uses such a port needs its own relay
  candidate. This holds only where the CNI enforces policies.
- **Bandwidth and allocation abuse** is bounded by four settings. Raise them only with a
  reason.
  - `user-quota`: 12 concurrent allocations per person, counted across credentials. See
    "One session can take two ports" below.
  - `total-quota`: 1200 allocations in all.
  - `max-bps`: 512000 bytes per second per session, each way. Opus audio needs about
    10 kB/s.
  - `bps-capacity` (`quotas.capacityBps`): the total cap. It is **not a shared meter**.
    coturn reserves `max-bps` of it for a normal session, used or not. When nothing is left
    it refuses a new session with 486. A client can ask for less bandwidth, and coturn then
    reserves only that. So it caps the bytes and **does not limit the number of sessions**.
    Use `total-quota` for that. Such a client can also leave a rest that is too small for
    the next caller's call. The default is what the relay ports allow anyway: 41 ports
    × 512000 = 20992000. It refuses nobody and limits nothing more.
- **To lower the most traffic the relay can carry**, lower `maxBps`, and set `capacityBps`
  to `maxBps` times the sessions you want. For example `maxBps: 32000` with
  `capacityBps: 640000` holds 20 normal sessions. A browser can open one session for each
  `turn:` or `turns:` URL and each network it is on, and coturn here has two or three URLs.
  With two URLs and one network, 20 sessions are 10 browsers, or 5 calls between browsers.
  Measure your own calls. The server can send out twice `capacityBps`, because each way
  counts on its own.
  The caps count bytes, not packets or new connections.
- **One session can take two ports.** A client can ask for a pair of ports (EVEN-PORT, RFC
  8656). coturn has no setting against it and counts one session. The second port stays taken
  for up to 300 seconds after the session ends, and no quota counts it. By opening and
  closing pairs, one person can hold about half of the ports, and `quotas.user` more. That
  is about 32 of the 41 ports with the defaults, and about 26 with `quotas.user: 6`. These
  numbers are calculated, not measured. Two people can take every port. New calls then get
  no relay (508). Choose `quotas.user` and `relayPortRange` together:
  - Keep `quotas.user` well below half the number of ports. No value of it keeps one person
    below about half of the ports.
  - Do not set `quotas.user` too low. A call takes two or three sessions for each browser
    of that person, and their agents share the quota.
  - `relayPortRange` can have up to 500 ports. Each one is a port of the Service.
- **The node's own public address is not denied by default.** The chart does not know it. A
  signed-in person may then reach UDP services of the node through the relay: from port 1024, or every port
  where the network does not enforce the NetworkPolicy.
  An example is the tunnel of the pod network (UDP 8472 with flannel's VXLAN).
  - **When:** the node holds its public address on its own network interface, such as one
    server with a public IP. The packets then stay inside the machine, and the cloud's
    firewall does not see them. Where the cloud translates the address outside the machine,
    its firewall probably still applies.
  - **How to deny it:** add every public address of the nodes to `deniedPeerCidrs`, IPv4 as
    `/32` and IPv6 as `/128`. coturn and the NetworkPolicy then both refuse it.
  - **What it costs:** if that address is also the relay's `externalIp`, a call can fail
    when both sides use the relay, because each side is then the other's peer at that
    address. This includes every call where both sides allow only the relay. On a single
    server such calls may fail already. Try one before you choose. If the relay has an
    address of its own (a load balancer), denying the nodes' addresses costs no call.
  - **Without that cost:** on the node itself, drop UDP from the coturn pod to the node's own
    addresses, except to the relay ports.
- **Requests without a login** get at most 50 answers a second for each source address over
  UDP (`unauthorized-ratelimit`). A forged sender gains little: an answer is 2 to 3 times
  the request. The limit does not cover plain STUN binding requests. A stranger who forges
  a person's address can use up their 50 answers. That person then gets no new relay over
  UDP, but still over TCP or TLS. If your own route hides the clients' addresses, all clients
  share the 50, and one stranger can stop new UDP relays for everybody. The chart's
  LoadBalancer Service asks to keep the addresses (`externalTrafficPolicy: Local`), but the
  load balancer decides. To check, ask coturn's `stun:` URL from outside: the server
  reflexive candidate (`srflx`) must show your public address. coturn's log does not show
  clients' addresses.
- RFC 5780 NAT discovery is off (`no-rfc5780`). DTLS listeners, the CLI, the web admin and
  mobility are off (coturn's defaults). TLS 1.0 and 1.1 are refused.
- **Trade-off of a local relay**: because private ranges are denied, coturn cannot relay
  to peers on private addresses, so on a LAN-only or local cluster setup relayed calls
  fail (use direct candidates or `stun-only` there, [§13.6](#136-local-clusters)).

### 13.3 Chart values

Validated when `calls.enabled` is true (the mode always); a failing render names the
field. Values under `calls.turn`:

| Value | Default | Rule (failure message names the field) |
|---|---|---|
| `mode` | `internal` | `internal`, `external` or `stun-only`: "calls.turn.mode must be internal, external or stun-only" |
| `ttlSeconds` | `600` | integer 60–86400 |
| `stunUrls` | `[]` | `stun:`/`stuns:` URLs, listed first; required with `stun-only` ("calls.turn.stunUrls must not be empty with calls.turn.mode stun-only") |
| `internal.enabled` | `true` | `false`: no coturn here; auth-svc still mints `internal` credentials for a coturn run elsewhere with the Secret's `turn-shared-secret` at `publicHost` and `ports` |
| `internal.publicHost` | `""` | required: the DNS name or IP clients reach coturn at, over UDP too ("calls.turn.internal.publicHost must be the DNS name or IP address clients reach coturn at") |
| `internal.realm` | `""` | empty: `publicHost` |
| `internal.ports` | `{udp: 3478, tcp: 3478, tls: 5349}` | the public Service ports, 1–65535 (coturn listens on 3478 and 5349; e.g. `tls: 443` for firewalls that only pass 443) |
| `internal.relayPortRange` | `"49160-49200"` | `"<min>-<max>"`, 1024 ≤ min ≤ max ≤ 65535, at most 500 ports; each port is a UDP Service port, so keep it small, but well above two times `quotas.user`, which does not count every port a person can hold ([§13.2](#132-security)) |
| `internal.tlsSecret` | `""` | a `kubernetes.io/tls` Secret: adds `turns:` on `ports.tls` |
| `internal.service` | `{type: LoadBalancer, annotations: {}, loadBalancerIP: ""}` | `LoadBalancer` or `ClusterIP` (not `NodePort`: node ports cannot carry the relay ports at their numbers); string annotations; an IP; the public ports lie outside the relay range, and `ports.tls` differs from `ports.tcp` (with `tlsSecret`) |
| `internal.resources` | `{}` | container resources |
| `internal.externalIp` | `""` | the public IP coturn advertises as its relay address; empty: `service.loadBalancerIP`, else `publicHost` when it is an IP. One of them is required ("calls.turn.internal.externalIp must be set …") |
| `internal.deniedPeerCidrs` | `[]` | required: the cluster's pod and service CIDRs (IPv4 and IPv6 network addresses, at least /8 and /16). Add the nodes' public addresses here as `/32` and `/128`, after reading what it costs ([§13.2](#132-security)) ("calls.turn.internal.deniedPeerCidrs must list the cluster's pod and service CIDRs") |
| `internal.quotas` | `{user: 12, total: 1200, maxBps: 512000, capacityBps: 0}` | integers 1–1000, 1–100000, 8000–1000000000, 0–4294967295 |
| `internal.quotas.capacityBps` | `0` | the total cap in bytes per second, not in sessions ([§13.2](#132-security)): a multiple of `maxBps`. `0`: the relay ports or `quotas.total`, whichever is less, times `maxBps`; no cap when that is over 4294967295 |
| `internal.image` | `ghcr.io/yury-opolev/push-coturn:4.19.2-alpine-20261231-610926c@sha256:0ce5cfcb…`: quick starts only; production builds [`deploy/docker/coturn.Dockerfile`](../deploy/docker/coturn.Dockerfile) into its own registry ([§13.7](#137-building-and-upgrading-coturn)) | `<repository>:<tag>@sha256:<digest>` |
| `internal.copyBinary` | `true` | `true`: an init container copies `/usr/bin/turnserver` without its file capabilities (any coturn image). `false`: no init step, coturn runs the image's `/opt/coturn/bin/turnserver` (images built from `coturn.Dockerfile`) |
| `internal.secretSource` | `config` | `config` or `database` (see "Secrets in coturn's database" in [§13.4](#134-coturn-in-the-chart)); `database` needs `mode: internal` with `internal.enabled` ("calls.turn.internal.secretSource database requires calls.turn.mode internal with calls.turn.internal.enabled") |
| `internal.metricsPeers` | `[]` | peers allowed to scrape coturn's port 9641 (both label maps, like `networkPolicy.adminPeers`) |
| `external.provider` | `generic` | `generic`, `cloudflare` or `twilio` |
| `external.urls` | `[]` | `generic`: required `turn:`/`turns:` URLs |
| `external.sharedSecret` | `""` | `generic`: the **name of the Secret key** with the shared secret (default `turn-shared-secret`) |
| `external.cloudflare` | `{keyId: "", apiTokenSecret: ""}` | the TURN key id (required) and the Secret key with its API token (default `turn-cloudflare-token`) |
| `external.twilio` | `{accountSid: "", authTokenSecret: ""}` | `AC` + 32 hex digits (required) and the Secret key with the auth token (default `turn-twilio-token`) |

`external` needs a consumer-managed Secret (`secrets.existingSecret`) or `secrets.volume`
(files `secrets.files.turn-*`); with `secrets.volume` the `…Secret` key names stay empty.
In `internal` mode a chart-managed Secret gets a generated `turn-shared-secret`; a
consumer-managed one must hold it ([deployment-configuration.md](deployment-configuration.md#credentials)).

auth-svc variables (rendered by the chart; for running it yourself):

| Variable | Meaning |
|---|---|
| `PUSH_TURN_MODE` | `internal`, `external`, `stun-only`; unset: `turn_unavailable` |
| `PUSH_TURN_TTL_SECONDS` | 60–86400 (600) |
| `PUSH_TURN_STUN_URLS`, `PUSH_TURN_URLS` | comma-separated STUN and TURN URLs (`internal`, `generic`) |
| `PUSH_TURN_PROVIDER` | `generic`, `cloudflare`, `twilio` |
| `PUSH_TURN_SHARED_SECRET` | `internal`, `generic`: at least 16 visible ASCII characters |
| `PUSH_TURN_CLOUDFLARE_KEY_ID`, `PUSH_TURN_CLOUDFLARE_TOKEN` | `cloudflare` |
| `PUSH_TURN_TWILIO_ACCOUNT_SID`, `PUSH_TURN_TWILIO_TOKEN` | `twilio` |

The secrets also accept `<name>_FILE`. Invalid values stop auth-svc at start, naming the
variable.

### 13.4 coturn in the chart

With `calls.enabled`, `mode: internal` and `internal.enabled`, the chart renders:

- **Deployment `<release>-coturn`**: one replica (an allocation and its relay port live
  in one process), `Recreate` updates, the pinned image as user 65534 with a read-only
  root, no capabilities and no service account token. An init container writes the
  configuration with `static-auth-secret` into memory (`/run/coturn`), so the secret is
  never in a ConfigMap or on a command line (with `secretSource: database` the secrets
  live in coturn's database instead, see below). With `copyBinary` (the default) a second one
  copies `/usr/bin/turnserver` to an `emptyDir` (`/opt/coturn/bin`), and coturn runs that
  copy; with `copyBinary: false` coturn runs the image's own `/opt/coturn/bin/turnserver`
  (see "Operating internal TURN" below). TCP readiness and liveness probes on 3478.
- **ConfigMap**: [`files/coturn/turnserver.conf`](../deploy/helm/push-messenger/files/coturn/turnserver.conf)
  plus `realm`, `external-ip`, `min-port`/`max-port`, the quotas, TLS (`cert`/`pkey` or
  `no-tls`) and one `denied-peer-ip` range per denied CIDR.
- **Service `<release>-coturn`** (`LoadBalancer` by default, `externalTrafficPolicy:
  Local` so coturn sees client addresses): `ports.udp`/UDP and `ports.tcp`/TCP to 3478,
  `ports.tls`/TCP to 5349 with `tlsSecret`, and every relay port over UDP. It is
  not an Ingress route: TURN is not HTTP.
- **Service `<release>-coturn-metrics`** (ClusterIP, 9641): coturn's Prometheus
  endpoint (`turn_total_allocations`, `turn_total_traffic_*`, `turn_auth_credential_failures`;
  without usernames as labels, coturn's default). The chart adds no scrape configuration.
- **NetworkPolicy `<release>-coturn`** (with `networkPolicy.enabled`): ingress from
  anywhere on 3478 (UDP/TCP), 5349 (TLS) and the relay range (UDP); 9641 only from
  `metricsPeers`; egress over UDP to ports 1024–65535 of `0.0.0.0/0` and `::/0` except every denied CIDR, in
  canonical form (`FD00:10:244:0:0:0:0:0/56` becomes `fd00:10:244::/56`), but the
  IPv4-mapped ones (`::ffff:0:0/96` and within): the API server refuses them in `ipBlock`
  ("must not have an IPv4-mapped IPv6 address"), a pod never sends to such an address,
  and the IPv4 exceptions cover the addresses they embed. coturn's `denied-peer-ip` still
  lists every denied CIDR, `::ffff:0:0/96` included. `deniedPeerCidrs` refuses IPv4-mapped
  entries (list the IPv4 CIDR). CI applies the chart to a real API server on kind for
  Kubernetes 1.34 to 1.37 (`pwsh deploy/helm/test-chart-cluster.ps1 -Context <context>`
  runs the same against any disposable cluster): it installs and upgrades the release in
  a namespace enforcing the `restricted` Pod Security Standard, waits for the coturn pod
  to be Ready (`kubectl rollout status deploy/<release>-coturn`; the application pods are
  not waited for, CI does not build their images there) and runs one TURN allocation and
  refresh against the Service with `turnutils_uclient` from the coturn image, with TURN
  REST credentials minted from `turn-shared-secret`. CI runs it with coturn built from
  `deploy/docker/coturn.Dockerfile` (pushed to kind's local registry, pinned by digest:
  `-CoturnImage <ref> -CopyBinary $false`), installed without the copy init container;
  the upgrade switches to the init container path.

**Room for video.** A relayed call with cameras uses far more than one with sound. Plan about
300 kB/s each way for a camera at 720p, against about 10 kB/s for sound. This is an estimate, not a
measurement. The default `quotas.maxBps` of 512000 leaves room for it. A value chosen for sound,
such as 32000, does not.

**Operating internal TURN.** The upstream image gives `/usr/bin/turnserver` the file
capability `cap_net_bind_service=ep` (so it can bind ports below 1024 as a non-root
user). The chart runs coturn with `capabilities.drop: [ALL]` and
`allowPrivilegeEscalation: false` (`no_new_privs`); the kernel then refuses to exec a
binary whose file capabilities it cannot grant (`exec /usr/bin/turnserver: operation not
permitted`, a crash loop). Instead of weakening the security context, the `turnserver`
init container copies the binary with a plain `cp`, which does not carry the
`security.capability` extended attribute, into an `emptyDir` mounted at
`/opt/coturn/bin`; the `coturn` container runs `/opt/coturn/bin/turnserver -c
/run/coturn/turnserver.conf` from it (read-only), with the image's own libraries. coturn
listens on 3478, 5349 and 9641 only, so it never needs the capability; the configuration
path, ports and probes are unchanged. Images built from
[`deploy/docker/coturn.Dockerfile`](../deploy/docker/coturn.Dockerfile) make the same copy
at build time (a plain `cp` as root, checked with `getcap` during the build) at
`/opt/coturn/bin/turnserver`, next to the untouched `/usr/bin/turnserver`; with them set
`calls.turn.internal.copyBinary: false` and the init step and its `emptyDir` go away. For
operators:

- **Production: build the image yourself**, like the other images of the chart, from
  `deploy/docker/coturn.Dockerfile` (upstream `coturn/coturn:<version>-alpine` pinned by
  digest, the current Alpine security updates, the capability-free copy; same
  `turnserver`, user, entrypoint and layout), push it to your registry, set
  `calls.turn.internal.image` to its digest and rebuild it when Alpine ships fixes
  ([§13.7](#137-building-and-upgrading-coturn)). The pod uses only that image (both init
  containers and coturn).
- The default `calls.turn.internal.image` is for quick starts only: the same Dockerfile
  built and published (public) by this repository, `ghcr.io/yury-opolev/push-coturn`. To
  run it anyway, mirror its multi-arch index digest (`az acr import --name <registry>
  --source ghcr.io/yury-opolev/push-coturn@sha256:<digest> --image push-coturn:<tag>`)
  and keep the digest.
- The pod passes the `restricted` Pod Security Standard: non-root (65534), no
  capabilities, no privilege escalation, read-only root, `RuntimeDefault` seccomp. Do not
  add `NET_BIND_SERVICE` or allow privilege escalation for coturn; neither is needed.
- A low public port such as 443 for `turns:` belongs on the Service (`ports.tls`); the
  container ports stay above 1024.
- With `copyBinary`, the copy is about 3 MB on the node's ephemeral storage (`emptyDir`, `sizeLimit:
  16Mi`), made at every pod start; a node mounting `emptyDir` volumes `noexec` would
  prevent it from running (not the case on AKS or kind).

**Secrets in coturn's database (`secretSource: database`).** With the default
`calls.turn.internal.secretSource: config`, the `config` init container writes the shared
secrets as `static-auth-secret` lines, read only at start, so changing a secret needs a
coturn restart (which drops relayed calls); the chart never restarts coturn on a Secret
change by itself. With `database`, coturn runs with `use-auth-secret`, `realm` and
`userdb=/var/lib/coturn/turndb` (SQLite on the `var-lib` `emptyDir`) and no
`static-auth-secret`, and consults the realm's secrets on every authentication:

- The init container `turn-secrets-seed` fills the database before coturn starts and fails
  the pod when the secret files are invalid, so coturn never starts with an empty set.
- The sidecar `turn-secrets-sync` (the same pinned image and hardened security context)
  runs [`files/coturn/turn-secret-sync.sh`](../deploy/helm/push-messenger/files/coturn/turn-secret-sync.sh)
  every `secrets.reloadIntervalSeconds`: it reads the mounted primary and, with
  `secrets.overlap`, secondary (distinct), adds the missing ones before
  deleting the others, so the realm's set equals {primary, secondary}. It reads a file as
  auth-svc does (only terminal CR/LF characters are removed) and rejects what auth-svc
  would refuse: a secret must be at least 16 visible ASCII characters (0x21 to 0x7E), so
  an embedded newline or space, a short or a non-ASCII value is refused with a message
  naming the key only, and the database is kept. It uses `turnadmin`,
  with flags verified for coturn 4.18.0 and 4.19.2: `turnadmin -s <secret> -r <realm> -b <db>`
  adds,
  `turnadmin -S -r <realm> -b <db>` lists (`<secret>[<realm>]` lines), `turnadmin -X
  <secret> -r <realm> -b <db>` deletes. It never prints a secret (turnadmin's output is
  discarded; logs carry counts and exit codes). turnadmin has no other input for a
  secret, so it receives the secret on its command line: visible only inside the sync
  container's process namespace (the pod does not share process namespaces), for as long
  as that turnadmin runs. turnadmin exits 0 even when it fails, so
  the sidecar lists the set again after a change to verify it; on any error it keeps the
  database and retries on the next pass.
- The pod is Ready only after a sync succeeded: the seed creates a marker file on the
  shared `var-tmp` `emptyDir` after its pass, and the sidecar's readiness probe tests it.
  The sidecar never removes the marker (it creates it again after a successful pass if it
  is missing), so a sidecar crash or restart never makes the pod NotReady, which would
  take coturn out of its Service endpoints.
- The secret files are mounted as whole directories, never through `subPath`, so a rotated
  Secret reaches the sidecar: the chart Secret or `secrets.existingSecret` at
  `/etc/coturn/secret` (only the TURN keys), or the `secrets.volume` at
  `secrets.mountPath` (with a `secret` source without `items`, a coturn volume
  `application-keys-coturn` projecting only `turn-shared-secret` and, with
  `secrets.overlap`, its secondary; see
  [deployment-configuration.md](deployment-configuration.md#secret-rotation-without-restarts-secretsreload)).
  This does not need
  `secrets.reload`, but auth-svc issues credentials with a new primary only after its own
  reload or a restart: combine it with `secrets.reload`
  ([deployment-configuration.md](deployment-configuration.md#secret-rotation-without-restarts-secretsreload))
  for a rotation that restarts nothing.
- Refused unless the chart deploys coturn (`calls.turn.mode: internal`,
  `internal.enabled: true`), e.g. with an external TURN provider.
- The database holds several secrets per realm at once, which gives the overlap. An
  allocation made with the previous secret keeps refreshing (coturn keeps its session
  key); the credential's expiry (`calls.turn.ttlSeconds`) bounds it. After the secret is
  removed, new allocations with its credentials fail.
- The strategy stays `Recreate` with one replica, now used only for image or configuration
  changes: rotations no longer restart coturn or drop calls. `test-chart-cluster.ps1`
  proves it on kind: it holds an allocation made with S1 open over TCP (through `kubectl
  port-forward`, [`deploy/helm/turn-tcp.ps1`](../deploy/helm/turn-tcp.ps1)), rotates the
  Secret to {S2, S1} (S2 allocates, the S1 allocation still refreshes) and then to {S2, S3}
  (new S1 allocations fail, S2 and S3 work), and checks that the coturn pod's UID and
  restart counts are unchanged and that no secret appears in the sync containers' logs.

**Security updates of the chart's images.** Every third-party image the chart deploys
(coturn, PostgreSQL, Redis; listed by
[`deploy/helm/chart-images.sh`](../deploy/helm/chart-images.sh)) is pinned by digest, and
so is the runtime base of this repository's own images:

- **Gate.** CI (`image-scan` in `.github/workflows/ci.yml`, one job per image; the
  `images` job for the images built here; `coturn-dockerfile` for a build of
  `deploy/docker/coturn.Dockerfile`) runs Trivy with a current database and fails
  on any HIGH or CRITICAL vulnerability that has a fix (`--severity HIGH,CRITICAL
  --ignore-unfixed --exit-code 1`). A finding is accepted only in
  `deploy/helm/trivyignore/<image name>.yaml` (`cc-debian13.yaml` for the runtime base
  of the images built here), with a reason, limited to the affected file (`paths`) or
  package version (`purls`, for OS packages, so a fixed digest no longer matches) where
  possible, and an expiry, so it is reviewed again; an entry is not a way to wait for a
  fix.
- **Unrelated PRs.** The third-party `image-scan` gate runs when rendered chart image
  references differ from the PR base, or when the image enumeration, scan workflows or
  exception policy change. Otherwise it is skipped; chart rendering/pin validation and
  the scans of images built by this repository still run. Main always scans all pins.
  Findings against unchanged third-party bytes belong in the daily rescan's tracking
  issue, assigned to `yury-opolev`, rather than blocking unrelated changes.
- **Rescan.** `.github/workflows/image-rescan.yml` scans the same pins, and a fresh
  build of `deploy/docker/coturn.Dockerfile`, on main every Monday (and on demand, `gh workflow run image-rescan.yml`), so a CVE published after an
  image was pinned fails the run and opens (or comments on) an issue labelled
  `image-vulnerability`.
- **Delivery.** coturn: consumers who build `deploy/docker/coturn.Dockerfile` rebuild it
  (`apk upgrade` picks up the Alpine fixes; no repository change needed) and set the new
  digest; if the fix needs a newer upstream base, the Dockerfile's `COTURN_BASE` moves in
  a pull request first. For the quick-start default, `.github/workflows/coturn-image.yml`
  rebuilds `ghcr.io/yury-opolev/push-coturn` (by hand, or on a
  `coturn-<version>-alpine-r<n>` tag), checks it (non-root, the copy runs without
  capabilities, Trivy clean) and publishes it with provenance and an SBOM; a pull request
  then pins the new digest in `values.yaml`. PostgreSQL and Redis: a new upstream digest
  pin. Consumers move their chart pin (submodule) and redeploy; coturn restarts once
  (calls relayed at that moment recover with an ICE restart).
- **Turnaround.** A fixable CRITICAL, or an actively exploited HIGH, is patched and
  pinned on main within one business day of the alert (CI or the rescan); other fixable
  HIGH findings within five business days. Unfixed findings are tracked until a fix is
  published, then follow the same path.

### 13.5 AKS

- **Public IP**: create a static Standard public IP (in the node resource group, or
  elsewhere with the annotation `service.beta.kubernetes.io/azure-load-balancer-resource-group`)
  and set `internal.service.loadBalancerIP` (or the annotation
  `service.beta.kubernetes.io/azure-pip-name`) and `internal.externalIp` to it. The
  Service mixes UDP and TCP on one LoadBalancer (supported by AKS on current Kubernetes).
- **DNS**: an `A` record for `publicHost` pointing to that IP (or
  `service.beta.kubernetes.io/azure-dns-label-name` for `<label>.<region>.cloudapp.azure.com`).
  For `turns:` the `tlsSecret` certificate must name `publicHost`.
- **NSG**: AKS opens the Service's ports on its managed NSG. With your own NSG on the
  node subnet, allow inbound from `Internet` to the public IP: **3478/UDP**, **3478/TCP**
  (or `ports.udp`/`ports.tcp`), **5349/TCP** (`ports.tls`, with TLS) and the relay range
  **49160–49200/UDP**; outbound UDP to the Internet must stay open (relayed media goes to
  the peers). The relay opens no outbound TCP.
- **deniedPeerCidrs**: `az aks show -g <rg> -n <cluster> --query
  "networkProfile.{pods:podCidr,services:serviceCidr}"` (kubenet and Azure CNI Overlay:
  e.g. `10.244.0.0/16` and `10.0.0.0/16`); with flat Azure CNI the pods use the VNet's
  addresses: list the VNet's address space. RFC 1918 ranges are denied anyway; list them
  so non-RFC 1918 cluster ranges are not forgotten. If a node has a public IP, read about the
  node's own address in [§13.2](#132-security).
- One coturn serves many calls (each relay session uses one port, or two); for more, run
  another release's coturn with its own IP, or a provider.

### 13.6 Local clusters

On minikube or kind both browsers are usually on the same machine or LAN, where direct
(host) candidates work: use `calls.turn.mode: stun-only` with a STUN URL (or no relay at
all). The chart's coturn denies private peers, so it cannot relay between private
addresses. To exercise coturn itself, run `minikube tunnel`, use the `EXTERNAL-IP` of
`kubectl get svc <release>-coturn` as `publicHost`/`externalIp`, and list minikube's
`10.244.0.0/16` and `10.96.0.0/12` in `deniedPeerCidrs`; the push-auth-core integration
test (`cargo test -p push-auth-core --test turn`) runs the same coturn in Docker.

The browser smoke test ([§15.1](#151-browser-smoke-test)) and the media helper's smoke
test ([§19.6](#196-smoke-test)) relay between two local peers through the pinned coturn
(`crates/push-smoke/tests/common/coturn.rs`) by adding one **test-only** line to the
chart's configuration, `allowed-peer-ip=172.16.0.0-172.31.255.255` (Docker's bridge
range, where the relay addresses are). Never add it to a deployment: it re-opens the
private range that `denied-peer-ip` closes. The chart has no value for it on purpose.

A minikube walk-through with the reference page:

1. `pwsh deploy/minikube/up.ps1` (or `up.sh`), then upgrade the release with
   `--set calls.enabled=true --set calls.turn.mode=stun-only --set
   calls.turn.stunUrls[0]=stun:stun.l.google.com:19302`.
2. Create two accounts that are contacts (the app, or `push-dev-accounts`), sign each in
   on its own browser profile and copy its access token.
3. `node docs/examples/calls/serve.mjs --api http://<the ingress host>` and open
   `http://127.0.0.1:8080/` in both profiles ([§14](#14-browser-recipe)).

### 13.7 Building and upgrading coturn

[`deploy/docker/coturn.Dockerfile`](../deploy/docker/coturn.Dockerfile) is upstream
`coturn/coturn:<version>-alpine` (`COTURN_BASE`, pinned by its multi-arch index digest)
plus `apk upgrade` (every Alpine security update available at build time) and the
capability-free copy `/opt/coturn/bin/turnserver`. The build fails if brotli-libs is older
than 1.2.1-r0 (CVE-2026-111497) or if the copy has file capabilities. It copies nothing from the
repository, so any directory works as the context; `deploy/docker` keeps it small.

Build it into your registry:

```sh
# Docker (any registry); multi-arch with buildx: --platform linux/amd64,linux/arm64 --push
docker build -f deploy/docker/coturn.Dockerfile -t <registry>/push-coturn:<tag> deploy/docker
docker push <registry>/push-coturn:<tag>

# Azure Container Registry, built in ACR (no local Docker)
az acr build --registry <acr> --image push-coturn:<tag> \
  --file deploy/docker/coturn.Dockerfile deploy/docker

# Azure Container Registry, the task file deploy/docker/coturn.acr.yaml (the --file path
# is relative to the context); tags the image with the run id
az acr run --registry <acr> --file coturn.acr.yaml deploy/docker

# ...or as a scheduled ACR task rebuilding weekly from the repository
az acr task create --registry <acr> --name push-coturn \
  --context https://github.com/yury-opolev/push-messenger.git#main:deploy/docker \
  --file coturn.acr.yaml --schedule "0 5 * * 1" \
  --commit-trigger-enabled false --pull-request-trigger-enabled false
```

Then pin the digest the push reported
(`az acr repository show --name <acr> --image push-coturn:<tag> --query digest -o tsv`,
or `docker buildx imagetools inspect <registry>/push-coturn:<tag>`):

```yaml
calls:
  turn:
    internal:
      image: <registry>/push-coturn:<tag>@sha256:<digest>
      copyBinary: false   # the image holds /opt/coturn/bin/turnserver; no init step
```

Rebuild and re-pin when Alpine ships a fix (the build picks it up with no repository
change) or when the Dockerfile moves. To move to a new coturn release:

1. Set `COTURN_BASE` in `deploy/docker/coturn.Dockerfile` to
   `coturn/coturn:<tag>@sha256:<digest>` (the `Digest:` line of `docker buildx imagetools
   inspect coturn/coturn:<tag>`) and the base labels below it.
2. Run `cargo test -p push-auth-core --test turn` (Docker) against the new build (set it
   as `calls.turn.internal.image` locally): it starts it with the chart's configuration
   and fails on any option coturn no longer knows, a refused credential or a private peer
   that is not denied.
3. Scan: `docker run --rm -v /var/run/docker.sock:/var/run/docker.sock
   aquasec/trivy:0.76.1 image --severity HIGH,CRITICAL --ignore-unfixed --exit-code 1
   <image>` (CI does the same).
4. `pwsh deploy/helm/test-chart.ps1`, and `test-chart-cluster.ps1 -CoturnImage <ref>
   -CopyBinary $false` on a disposable cluster; then release. The pod restarts once (calls
   in progress over the relay drop and recover with an ICE restart).
5. For the quick-start default: after the change is on main, `git tag
   coturn-<version>-alpine-r<n> && git push origin coturn-<version>-alpine-r<n>` (or `gh
   workflow run coturn-image.yml`) publishes `ghcr.io/yury-opolev/push-coturn`; the run's
   summary prints the reference to pin in `values.yaml`, `deploy/helm/test-chart.ps1` and
   `test-chart-cluster.ps1`.

### 13.8 Troubleshooting TURN

| Symptom | Check |
|---|---|
| `GET /v1/calls/ice-servers` answers 503 `turn_unavailable` | `calls.enabled` and `calls.turn` are set (auth-svc logs its TURN mode at start); for providers, auth-svc's warning "the TURN provider issued no usable credentials" shows the HTTP status (401/403: wrong token or key id) and `push_turn_provider_requests_total{outcome="error"}` grows; when only an agent gets it, its owner may be disabled |
| Calls connect only on the same network | no relay candidate: open the NSG/firewall ports above for UDP; check `externalIp` is the public IP (`external-ip` in the ConfigMap) and `publicHost` resolves to it |
| Relay candidates appear but no audio | the relay port range is not reachable over UDP, or the peer is on a denied range (expected for private peers) |
| Allocation fails with 401 | clock skew between auth-svc and coturn larger than the remaining lifetime, or the coturn pod reads another `turn-shared-secret` than auth-svc (restart coturn after rotating it) |
| Allocation fails with 486 | the person and their agents reached `quotas.user` concurrent allocations (stale tabs or devices), or the relay reached `quotas.total` or `quotas.capacityBps` |
| Allocation fails with 508 | every port of `relayPortRange` is taken: use a larger range or a lower `quotas.user` ([§13.2](#132-security)) |
| Corporate networks block UDP | use `turns:` on 443 (`ports.tls: 443` with `tlsSecret`) or a provider that offers TCP/TLS on 443 |

Rotate `turn-shared-secret` by changing it in the Secret and restarting auth-svc and
coturn together; credentials minted with the old secret stop working. With
`secrets.overlap` ([deployment-configuration.md](deployment-configuration.md#two-slot-secret-rotation-secretsoverlap))
coturn also reads `turn-shared-secret-secondary` and authenticates credentials minted with
either secret, so auth-svc can switch in between: restart coturn with the incoming secret
as the second; then swap the two values in the Secret and restart auth-svc (which issues
with `turn-shared-secret`) and coturn, which still accepts both; drop the old one after the
longest TURN credential minted with it (`calls.turn.ttlSeconds`, 60 to 86400) has expired.
This gives no guarantee for active calls: an allocation is authenticated when it is made
and refreshed, and restarting coturn drops its allocations, so calls in progress can
break at any restart. coturn 4.18.0 accepting two `static-auth-secret` entries is
unverified locally; only `test-chart-cluster.ps1` (CI, on kind) shows relay allocations
authenticating with each secret.

With `calls.turn.internal.secretSource: database` ([§13.4](#134-coturn-in-the-chart))
coturn needs no restart: its sidecar follows the Secret within the kubelet's update delay
plus `secrets.reloadIntervalSeconds`, and allocations made with the previous secret keep
refreshing. With `secrets.reload` auth-svc also follows without a restart; rotate in the
order of [deployment-configuration.md](deployment-configuration.md#secret-rotation-without-restarts-secretsreload):
the incoming secret as `turn-shared-secret-secondary`, then one update swapping the two,
then, after `calls.turn.ttlSeconds`, a fresh secondary. If allocations fail with 401 after
a rotation, check the `turn-secrets-sync` container's log ("turn secrets synced", or the
failure it retries).

With `secrets.reload` but `secretSource: config`, auth-svc switches to a new
`turn-shared-secret` by itself while coturn still has the secrets it read at start (the
chart's install notes warn about this combination): restart coturn after writing the
incoming secret as `turn-shared-secret-secondary` and before the flip, or allocations fail
with 401 until coturn restarts. Prefer `secretSource: database`.

## 14. Browser recipe

[`docs/examples/calls`](examples/calls) is a reference client in plain JavaScript, with no
build step: [`index.html`](examples/calls/index.html) (the page),
[`calls.js`](examples/calls/calls.js) (the `CallClient` class, the part to copy) and
[`serve.mjs`](examples/calls/serve.mjs) (a dependency-free Node server for trying it). It
uses [protobuf.js](https://github.com/protobufjs/protobuf.js) 8.8.1, pinned on jsDelivr
with a Subresource Integrity hash, and parses the repository's `frame.proto` at run time
(`keepCase: true`, so fields keep their proto names). An app with generated TypeScript
bindings uses those instead; the frames and the logic are the same.

### 14.1 Try it

```
node docs/examples/calls/serve.mjs --api https://push.example.com   # or http://127.0.0.1:<port>
```

Open `http://127.0.0.1:8080/` in two browser profiles, paste each user's access token
(from your app's sign-in), press **Connect**, and call the other user's id. The two
users must be accepted contacts and the deployment must have calls enabled (the status
says "calls not offered by this server" otherwise). `serve.mjs` serves the page, the
script and `frame.proto`, and forwards `/v1/*` (HTTP and the WebSocket) to the
deployment, because `GET /v1/calls/ice-servers` needs the page on the API's origin (the
API sends no CORS headers). Browsers give microphone access only to secure contexts:
`127.0.0.1` and `localhost` qualify, other hosts need HTTPS. Tick **Relay only** to force
`iceTransportPolicy: "relay"`.

### 14.2 What the client does

| Step | Code (`calls.js`) |
|---|---|
| Connect: `Identify{token, capabilities: [CAPABILITY_CALLS]}`; on `Ready` check `capabilities` and start a `Ping` every `heartbeat_ms` | `open()`, `onReady()` |
| Reconnect with backoff (0.5 s doubling to 8 s), except after 4001–4003 (token) and 4007 (takeover) | `reconnect()` |
| ICE servers for each call: `GET /v1/calls/ice-servers` → `new RTCPeerConnection({iceServers: body.ice_servers, iceTransportPolicy})` | `iceServers()`, `peerConnection()` |
| Call: a UUIDv7 `call_id`, `getUserMedia({audio: true})`, `createOffer` → `setLocalDescription` → `CallInvite` | `call()` |
| Incoming: `CallIncoming` → ring for `expires_in_ms`; Answer: `setRemoteDescription(offer)` → `createAnswer` → `setLocalDescription` → `CallAccept` | `incoming()`, `answer()` |
| Trickle out: each `icecandidate` → `CallIce`; `null` or an empty candidate → `end_of_candidates`; the callee holds its candidates until after `CallAccept` | `localCandidate()`, `flushLocalCandidates()` |
| Trickle in: `peer_call_ice` → `addIceCandidate`, queued until the remote description is set | `peerCandidate()`, `flushPeerCandidates()` |
| `CallAccepted` → `setRemoteDescription(answer)`; a repeated one is ignored | `accepted()` |
| Renegotiation: `negotiationneeded` (only once active) → `CallRenegotiate` offer; `peer_call_renegotiate` → perfect negotiation, callee polite | `onnegotiationneeded`, `renegotiate()` |
| `CallSync` after `Ready`: drop unlisted calls, add listed ringing incoming ones, end ones answered on another device, ICE restart for the active one (or `CallHangup FAILED` if this page lost its media, e.g. after a reload) | `sync()`, `restartIce()` |
| `connectionState` `failed` → ICE restart with fresh ICE servers (`setConfiguration`, then `createOffer({iceRestart: true})`) | `peerConnection()`, `restartIce()` |
| `CallEnded`, `CallTaken` and final `CallError`s → stop tracks, close the peer connection | `end()`, `callError()` |
| `CALL_NOT_FOUND` can overtake `CallEnded` → release the media, wait up to 2 s for the reason; a `CallSync` that lists it as outgoing or active → `CallHangup` | `awaitEndReason()`, `sync()` |
| A call without its media here: a late `CallAccepted` → `CallHangup`; a listed outgoing ringing one → `CallCancel` | `onFrame()`, `sync()` |
| `ALREADY_ANSWERED` for a cancel → `CallHangup` | `callError()` |

Left to the app on purpose: sign-in and token refresh (`AuthExpiring` → `ReAuth`), the
contact list and user names, call history ([§12](#12-call-history)), ringtones and
notifications, device selection (`getUserMedia` constraints, `setSinkId`), and showing
`relay: false` ("calls may fail on some networks").

## 15. Testing: browser smoke, interoperability, load

### 15.1 Browser smoke test

[`crates/push-smoke/tests/browser_calls.rs`](../crates/push-smoke/tests/browser_calls.rs)
starts the whole stack in one process (auth-svc, message-svc, the gateway and the worker,
on Postgres and Redis containers, with calls enabled), makes two verified accounts
contacts, serves the example page with `serve.mjs`, and runs
[Playwright](examples/calls/tests/calls.spec.mjs) with two Chromium contexts and fake
media devices (`--use-fake-device-for-media-stream --use-fake-ui-for-media-stream`). The
suite checks, for each TURN mode:

- a call rings, is answered, carries audio both ways (inbound RTP bytes grow on both
  pages) and ends `COMPLETED` on both;
- the callee's WebSocket drops mid-call: it reconnects, reads `CallSync` (the call is
  listed), restarts ICE through `CallRenegotiate`, audio keeps flowing, and the call ends
  `COMPLETED`;
- a declined call ends `DECLINED` on both sides.

[`call-not-found.spec.mjs`](examples/calls/tests/call-not-found.spec.mjs) runs in the same
suite. It forces `CALL_NOT_FOUND` to arrive before `CallEnded` with a fake WebSocket, so
it also runs without the stack:
`npx playwright test call-not-found.spec.mjs` in `docs/examples/calls/tests`.

| Test | TURN mode | ICE |
|---|---|---|
| `browsers_call_each_other_with_stun_only` | `stun-only` (`PUSH_TURN_MODE=stun-only`) | all candidates; host candidates connect the two local browsers |
| `browsers_call_each_other_through_the_internal_turn_relay` | `internal`: the chart's pinned coturn in Docker with the chart's `turnserver.conf` and every denied range, credentials minted by auth-svc | `iceTransportPolicy: "relay"`; the test asserts the selected pair's local candidate is `relay` |

The relay test adds the test-only `allowed-peer-ip` line described in
[§13.6](#136-local-clusters); without it the relay is refused (the chart's denial of
private peers works) and the test fails.

CI runs both in the `browser-calls` job (`.github/workflows/ci.yml`). Locally (Docker,
Node.js 20+ and Rust):

```
cd docs/examples/calls/tests
npm ci
npx playwright install chromium        # Linux: --with-deps chromium
cd ../../../..
PUSH_BROWSER_CALLS=1 cargo test -p push-smoke --test browser_calls -- --nocapture
```

(PowerShell: `$env:PUSH_BROWSER_CALLS = "1"`.) Without `PUSH_BROWSER_CALLS=1` the two
tests pass without running, so `cargo test --workspace` needs neither Node nor a browser.

### 15.2 Interoperability checklist

Automated coverage is Chromium (above). Before a release that changes the call frames or
the recipe, run this by hand with the example page on a deployment with TURN, for each
pair of browsers you support (at least each browser with itself and with Chromium):
**Chromium/Chrome, Edge, Firefox, Safari (macOS and iOS)**. Record browser versions and
results in the release notes.

| # | Check | Expect |
|---|---|---|
| 1 | Connect | status "ready"; no console errors; `Ready.capabilities` lists calls |
| 2 | A calls B; B answers | both hear each other within 2 s of the answer |
| 3 | Same with **Relay only** on both | audio flows; `chrome://webrtc-internals` / `about:webrtc` / Safari's WebRTC logging show a `relay` local candidate |
| 4 | B signed in twice (two devices, two access tokens), each in its own browser profile; answer on one | the other stops ringing (`TAKEN`) |
| 5 | Decline; cancel while ringing; let it ring 45 s | `DECLINED`; `CANCELLED`; `MISSED` on both sides |
| 6 | B calls A while A is in a call with C | B gets `BUSY` at once |
| 7 | Mid-call, switch B's network (Wi-Fi ↔ wired/cellular) or toggle airplane mode for < 30 s | B reconnects, `CallSync` lists the call, ICE restarts, audio resumes |
| 8 | Mid-call, close B's tab | after 30 s A gets `FAILED` |
| 9 | Hang up from either side | `COMPLETED` with a duration on both |
| 10 | Mute/unmute (`track.enabled = false`) | the peer hears silence, no renegotiation |
| 11 | Echo: both on speakers in one room | echo cancellation keeps it usable |

Known differences to watch:

- **Safari** asks for the microphone per page load and only after a user gesture; audio
  playback also needs a gesture (call `audio.play()` from the Answer/Call click). iOS
  pauses background tabs: expect a reconnect and an ICE restart when the tab comes back.
  Safari before 15.4 lacks parameterless `setLocalDescription()`/implicit rollback; the
  recipe needs a current Safari.
- **Firefox** sends end-of-candidates as an empty candidate string (handled) and shows
  ICE details in `about:webrtc`.
- **Edge** behaves as Chromium; check its tracking prevention does not block the page's
  CDN script (serve protobuf.js yourself if it does).
- Chromium hides host addresses behind mDNS `.local` names until microphone permission
  is granted; the recipe asks for the microphone before creating the offer.

### 15.3 Load

`push-load calls` places concurrent calls between prepared pairs of contacts over the
public API and measures signalling setup latency (`CallInvite` sent → `CallAccepted`
received; the load callee answers at once, so the callee's human response is excluded):
[load verification](consumer-verification.md#voice-calls). Targets:

- call setup relayed in **under 300 ms p95** within a region;
- **1,000 concurrent ringing or active calls per gateway replica** without errors.

A run needs two accounts per concurrent call (`prepare --sample-pairs N`) and a deployment
whose `calls.attemptsPerHour` covers the run. Watch Redis while it runs (CPU, ops/s,
memory; each call is one hash of under 100 KiB plus a lock; `--redis-url-file` adds
Redis `INFO commandstats` deltas per command to the report) and message-svc's
`push_call_signal_seconds`, `push_call_setup_seconds` and `push_calls_live`. CI runs a
small calls scenario against the in-process stack (`cargo test -p push-smoke --test
local`); full-scale runs are for a deployment you own.

## 16. Troubleshooting

Start with the browser's WebRTC page: `chrome://webrtc-internals` (Chromium, Edge),
`about:webrtc` (Firefox), Develop → WebRTC logging (Safari). It shows the candidates
gathered, the pair selected, and bytes sent and received per direction.

| Symptom | Likely cause | Check / fix |
|---|---|---|
| No call button / `NOT_AVAILABLE` | the connection is not calls-active | `Identify` lists `CAPABILITY_CALLS`? `Ready` lists it? `calls.enabled` on, every gateway and message-svc replica upgraded ([§2](#2-enabling-calls)) |
| Invite answered `UNREACHABLE` at once | the callee has no calls-active device online and none that [web push](web-push.md) reaches | the callee's app must advertise the capability and be connected, or subscribe to web push |
| Invite refused `NOT_CONTACT` | not accepted contacts, a block, or an agent rule | accept the contact request first |
| Invite refused `NOT_ALLOWED` | caller and callee are both agents | agents never call each other; use messages and cards |
| An agent's invite refused `NOT_ALLOWED_BY_OWNER` or `WAITING_FOR_OWNER` | the owner's call policy for the agent is `off` or `ask` | the owner changes the policy, or approves the waiting call (`action_id`) and the agent calls again within 15 minutes |
| Rings, answered, **no audio either way** | ICE never connected | look for `failed` in `iceConnectionState`. With `relay: false` (stun-only), two symmetric NATs or a firewall cannot connect: configure TURN. With TURN: no `relay` candidates means coturn's ports are unreachable or the credentials are refused ([§13.8](#138-troubleshooting-turn)) |
| **One-way audio** | one direction blocked or not sending | inbound bytes stay at 0 on one side: a firewall drops one direction (UDP to the relay range), a muted or ended local track (`track.enabled`, `track.readyState`), the microphone denied on that side, or `autoplay` blocked playback (bytes arrive but nothing plays: call `audio.play()` from a click) |
| Works on the same Wi-Fi, fails across networks | no relay | **symmetric NAT** (mobile carriers, many corporate NATs) gives a different public port per destination, so the peer cannot reach the address STUN learned. Only a relay that both sides reach can connect them: TURN is needed, not just STUN |
| Fails only in offices or hotels | UDP blocked, or only 80/443 allowed | offer `turns:` on TCP **443** (`calls.turn.internal.ports.tls: 443` with `tlsSecret`, or a provider with TLS on 443) and `turn:…?transport=tcp`; TLS on 443 passes most proxies and deep packet inspection |
| Audio stops after a network change | ICE did not restart | the client must restart ICE on `CallSync` and on `connectionState` `failed`; fetch fresh ICE servers first (expired TURN credentials make the restart fail with 401) |
| Call ends `FAILED` after ~30 s while audio was fine | the signalling connection dropped and did not come back | the app must reconnect the WebSocket while in a call (and refresh its token); half-open sockets count from detection (up to 2.5 heartbeats) |
| `CALL_LIMIT` | more than 200 ICE frames or 20 renegotiations per side | stop restarting in a loop; restarts need backoff |
| `RATE_LIMITED` on invite | `calls.attemptsPerHour` reached | wait `retry_after_s` |
| `INVALID` on invite or accept | SDP over 16 KiB, a video line, or a non-UUIDv7 id | audio-only tracks, also for a video call ([§20](#20-video)); trickle ICE keeps candidates out of the SDP |

## 17. Release notes and upgrade guide

**This release** adds 1:1 voice calls, off by default:

- signalling frames on `push.v1` (client frames 11–17, server frames 44–52), the call
  engine in message-svc with state in Redis, the gateway relay and `CallSync`;
- call history (`GET /v1/calls`, `DELETE /v1/calls/{call_id}`, `CallHistoryChanged`,
  retention `calls.historyDays`) in message-svc's database (migration
  `0008_call_history.sql`);
- TURN credentials (`GET /v1/calls/ice-servers`) and `calls.turn` with an `internal`
  coturn, `external` providers (generic, Cloudflare, Twilio) or `stun-only`;
- this guide, the browser recipe, its Playwright smoke test in CI, the interoperability
  checklist and the `push-load calls` scenario.

The protocol change is additive: no field or frame was renumbered or reused, old clients
never receive call frames, and every mix of old and new gateway, message-svc and client
keeps messaging working:

| Combination | Result |
|---|---|
| old client, any server | never advertises calls; callers see it as `UNREACHABLE`; messaging unchanged |
| new client, old gateway | `Ready` without capabilities: hide call UI |
| new gateway, old message-svc | calls not offered (`NOT_AVAILABLE`) |
| mixed message-svc replicas with calls on | a call frame on an old replica answers `UNAVAILABLE` (retryable) |
| mixed gateway replicas | devices on old gateways are unreachable for calls |

**Upgrading:**

1. Upgrade as usual with `calls.enabled: false` (the default)
   ([deployment-upgrade.md](deployment-upgrade.md)). message-svc applies the history
   migration; nothing else changes.
2. Wait until every gateway and message-svc replica runs this version.
3. Choose TURN ([§13](#13-turn)). For production use `internal` (public IP, DNS, NSG ports,
   `deniedPeerCidrs`, [§13.5](#135-aks)) or an `external` provider (its secret in your
   Secret). `stun-only` has no relay, so calls between strict networks fail.
4. Set `calls.enabled: true` with the `calls.turn` values and upgrade. Check
   `GET /v1/calls/ice-servers` answers 200 with `relay: true` (`false` with `stun-only`).
   Check coturn's pod is ready, and a test call between two networks connects (the example
   page, [§14](#14-browser-recipe)).
5. Optionally verify capacity with `push-load calls` ([§15.3](#153-load)) and alert on
   `push_calls_ended_total{reason="failed"}` and `push_turn_credentials_failures_total`.

**From a release with coturn 4.18 or with TCP relay ports** (only with
`calls.turn.mode: internal`):

1. Build `deploy/docker/coturn.Dockerfile` again and pin the new digest. coturn 4.19.1 fixes
   a hole that lets a stranger keep a relay thread busy over TCP
   ([§13.7](#137-building-and-upgrading-coturn)). The chart's default image has the fix.
2. Close the relay range over TCP in your own firewall. Only UDP is used now. Keep 3478/TCP
   and the TLS port open.
3. An agent now shares `quotas.user` with its owner. Raise it if one person runs many calls
   at once through agents, together with `relayPortRange` ([§13.2](#132-security)).
4. If a node has a public address, decide whether to add it to `deniedPeerCidrs`
   ([§13.2](#132-security)).
5. coturn restarts once. Relayed calls recover with an ICE restart.

**Rolling back:** set `calls.enabled: false` first (calls in progress end as their state
expires within two minutes; clients hide call UI on their next `Ready`), then roll back
the images. Call history rows stay until retention removes them; an older message-svc
ignores the table.

## 18. push-sdk

The Rust client core ([`crates/push-sdk`](../crates/push-sdk)) wraps everything above:
the frames of [§4](#4-wire-frames), the error codes of [§5](#5-error-codes), the history
of [§12](#12-call-history) and the ICE servers of [§13.1](#131-the-api). Media stays the
app's job (a WebRTC stack of its own), or the optional media helper's ([§19](#19-media-helper)).

**Opting in.** Set `Config::calls = true` (default `false`) only in an app that can take
calls: the client then lists `CAPABILITY_CALLS` in `Identify` and its connections ring.
`client.calls()` returns a `Calls` handle (a clone of the client: drop it before
`Client::close`). `Calls::available()` is true while the connection is up, it advertised
calls and its `Ready` offered them; hide call UI otherwise.
`Client::set_calls_advertised(bool)` changes the advertisement at runtime (an agent whose
speech service came up or went away): a change while connected reconnects at once, without
backoff, and identifies with the new capabilities (`CallSync` restores call state after it);
the same value again does nothing. Never change it during a call.

```rust
let calls = client.calls();
let servers = calls.ice_servers().await?;               // GET /v1/calls/ice-servers
let call = calls.invite(peer, &offer_sdp).await?;       // a new UUIDv7 CallId
calls.send_ice(call, candidate).await?;                 // trickle, then:
calls.send_ice(call, IceCandidate::end_of_candidates()).await?;
// on the callee: calls.accept(call, &answer_sdp), or decline(call, busy)
// later: renegotiate(call, &sdp, SdpKind::Offer), hangup(call, failed), cancel(call)
let page = calls.history(None, None, Some(50)).await?;  // GET /v1/calls
calls.hide(call).await?;                                 // DELETE /v1/calls/{call_id}
```

| Method | Frame or route | Notes |
|---|---|---|
| `invite(peer, offer_sdp) -> CallId` | `CallInvite` (audio) | the client chooses the UUIDv7 id; calling oneself is `invalid` |
| `accept(call, answer_sdp)` | `CallAccept` | |
| `decline(call, busy)` | `CallDecline` | reason `BUSY` when `busy`, else `DECLINED` |
| `cancel(call)` | `CallCancel` | `ALREADY_ANSWERED` back means it connected: `hangup` |
| `hangup(call, failed)` | `CallHangup` | reason `FAILED` when `failed`, else `COMPLETED` |
| `send_ice(call, IceCandidate)` | `CallIce` | `IceCandidate::end_of_candidates()` ends the trickle |
| `renegotiate(call, sdp, SdpKind)` | `CallRenegotiate` | active calls only |
| `ice_servers() -> IceServers` | `GET /v1/calls/ice-servers` | `servers` (`urls`, `username`, `credential`), `expires_at_ms`, `relay` |
| `history(before, since, limit) -> CallPage` | `GET /v1/calls` | cursors as given; `limit` 1–100 (`None`: 50) |
| `hide(call)` | `DELETE /v1/calls/{call_id}` | |

The frame methods are fire and forget, like activity: they check the input as the server
does ([§8](#8-limits): SDP and candidate rules, `invalid`), then need a live calls-active
connection (`offline` while connecting or reconnecting, `not_available` when `Ready` did
not offer calls) and return once the frame is queued. A refusal arrives later as
`CallEvent::Error`. The HTTP methods need only a signed-in client.

**Events.** Every server frame of a call becomes `Event::Call(CallEvent)`:

| `CallEvent` | Frame | Fields |
|---|---|---|
| `Incoming` | `CallIncoming` | `call_id`, `caller_id`, `offer_sdp`, `expires_at_ms` (this device's clock: receipt + `expires_in_ms`) |
| `Accepted` | `CallAccepted` | `call_id`, `answer_sdp`, `answered_device_id` |
| `Taken` | `CallTaken` | `call_id` |
| `Ended` | `CallEnded` | `call_id`, `reason` (`CallEndReason`), `duration_s` |
| `PeerIce` | `peer_call_ice` | `call_id`, `candidate` (`IceCandidate`) |
| `PeerRenegotiate` | `peer_call_renegotiate` | `call_id`, `sdp`, `kind` (`SdpKind`) |
| `Error` | `CallError` | `call_id`, `code` (`CallErrorCode`: `AlreadyAnswered`, `CallNotFound`, `InCall`, `CallLimit`, `NotContact`, `Invalid`, `RateLimited`, `NotAvailable`, `Unavailable`, `WaitingForOwner`, `NotAllowedByOwner`, `Other`), `error` (`SdkError::Server` with the code in snake case, `retryable`, `retry_after_s` and, for `WaitingForOwner`, `action_id`) |
| `Synced` | `CallSync` | `calls` (`CallState`: id, peer, direction, status, offer, expiry, `answered_at_ms`, `this_device`), `gone` |
| `HistoryChanged` | `CallHistoryChanged` | `latest_ended_at_ms` |

**After a reconnect** ([§7](#7-client-rules)) the client reports `Synced` with the calls
the server holds and, in `gone`, the calls this client knew live (invited, accepted,
incoming) that the server no longer lists: release their media. For a listed call with
`CallState::needs_ice_restart()` (active on this device) make an ICE restart offer and
send it with `renegotiate`. Calls invited or accepted on the new connection before its
`CallSync` arrived are never reported gone.

**Privacy.** The SDK never logs SDP, candidates or TURN credentials, and their `Debug`
output shows only lengths.

**Bindings.** The C and Node bindings carry the call events in their JSON form
([sdk-bindings.md](sdk-bindings.md)), but do not yet expose the methods or the `calls`
option, so they never advertise calls and receive no call frames; the bindings' calls API
follows.

## 19. Media helper

For apps without a WebRTC stack (agents, bots, push-agent-bridge, command-line tools),
push-sdk's optional feature `calls-media` runs a call's audio natively: `MediaCall` places
or answers a call through [`Calls`](#18-push-sdk), runs ICE, DTLS-SRTP and Opus, and hands
the app plain PCM: **16 kHz, mono, signed 16-bit, 20 ms frames** (320 samples).

```toml
push-sdk = { …, features = ["calls-media"] }
```

push-agent-bridge uses it to take its owner's calls and, with `calls.notify_by_call`, to call its owner (`Role::Caller`): [agent bridge §18](agent-bridge.md#18-voice-calls).
The bridge carries the call's audio to and from a
[voice adapter](agent-bridge.md#voice-adapter), a separate process that does the speech.
The helper's PCM, 16 kHz mono s16le in 20 ms frames of 320 samples, converted from and to
Opus at 48 kHz ([§19.4](#194-audio)), is exactly the audio format of the adapter protocol
[`push-voice-adapter/1`](voice-adapter-protocol.md#4-audio), so adapters never deal with
Opus or WebRTC. The bridge advertises calls only while its adapter is ready to listen,
switching with `Client::set_calls_advertised` ([§18](#18-push-sdk)) outside calls.

### 19.1 Requirements

| | |
|---|---|
| Rust | **1.91.1** with or without the feature (the workspace minimum) |
| Build tools | a C compiler and CMake (libopus through `opusic-sys`; AWS-LC through `aws-lc-sys`, NASM is bundled for Windows x64) |
| Platforms | Windows and Linux are built and tested in CI; macOS should build (untested) |
| Network | UDP to the peer or the TURN server, or TCP to the TURN server; IPv4 |

### 19.2 Placing and answering a call

```rust
use push_sdk::media::{MediaCall, MediaOptions, PcmFrame, Role};

let calls = client.calls();
let servers = calls.ice_servers().await?;                   // per call
let mut call = MediaCall::start(&calls, &servers, Role::Caller { peer }, MediaOptions::default()).await?;
// callee instead: Role::Callee { call_id, offer_sdp } from CallEvent::Incoming

// forward EVERY call event of the client to the helper:
//   Event::Call(event) => { call.handle(&event); }

let mut heard = call.incoming().expect("first take");      // PcmStream (also a Stream)
let say = call.outgoing();                                  // PcmSink, cheap to clone
call.connected().await?;                                    // audio flows
say.send(PcmFrame::from_slice(&samples).unwrap()).await;    // 320 samples
while let Some(frame) = heard.recv().await { /* frame.samples(): &[i16; 320] */ }
let ended = call.hangup().await;                            // or: call.on_ended().await
```

| API | |
|---|---|
| `MediaCall::start(&Calls, &IceServers, Role, MediaOptions) -> Result<MediaCall, SdkError>` | gathers candidates, then as `Role::Caller { peer }` invites with its offer (returns while it rings), as `Role::Callee { call_id, offer_sdp }` applies the offer and accepts |
| `handle(&CallEvent) -> bool` | the app forwards every call event; `true` when it was about this call. Include the events that arrived while `start` ran (the answer may): read the client's events on the task that awaits `start`, or keep the call's events for it. A caller whose answer never reaches the helper hangs up as failed after 90 s plus `connect_timeout` |
| `incoming() -> Option<PcmStream>` | the peer's audio (the first call takes it); `recv()`, `try_recv()`, `futures::Stream`; ends with the call. A reader more than 1 s behind loses the newest frames |
| `outgoing() -> PcmSink` | `send(frame).await` (waits while 5 s are queued), `try_send(frame)`, `clear()` drops what is queued (barge-in). One frame goes out every 20 ms once connected; nothing while the queue is empty, so queue faster than real time freely |
| `state() -> MediaState`, `connected()`, `on_ended() -> MediaEnded` | `Connecting`, `Connected`, `Ended(MediaEnded { reason, duration_s, cause })` |
| `hangup() -> MediaEnded` | hangs up (`COMPLETED`) and stops; dropping the `MediaCall` does the same, as does dropping `start`'s future once it invited or accepted |
| `call_id()` | |

`MediaOptions` (`Default` suits most calls): `relay_only` (`None`: relay-only exactly when
`IceServers::relay`), `gather_timeout` (5 s), `connect_timeout` (30 s from the answer),
`disconnect_timeout` (15 s).

`EndCause` says why it ended: `Server` (a `CallEnded`: hang-up, decline, cancel, missed,
busy, unreachable, with the server's reason and duration), `Local` (`hangup` or drop),
`MediaFailed` (no media within `connect_timeout`, or disconnected for longer than
`disconnect_timeout`: the helper hung up with `FAILED`), `Gone` (a `CallSync` after a
reconnect no longer lists the call) and `Refused(CallErrorCode)` (the server refused the
invite or the answer for good: `NOT_CONTACT`, `IN_CALL`, `RATE_LIMITED`,
`NOT_AVAILABLE`, `WAITING_FOR_OWNER`, `NOT_ALLOWED_BY_OWNER`, `ALREADY_ANSWERED`, `CALL_NOT_FOUND` while the call is being set up; a refused
candidate or renegotiation later leaves the call running, and `CALL_NOT_FOUND` for an
established call ends it as `Gone`).

The helper's task holds a clone of the client until the call ends: end calls before
`Client::close`.

### 19.3 What it does on the wire

It follows the client rules of [§7](#7-client-rules) and the browser recipe:

- **Candidates.** Without relay-only: a host candidate (one UDP socket on the address of
  the default route) and, when a STUN server answers, a server-reflexive one. With a TURN
  URL: one allocation (UDP URLs tried first, then TCP; `turns:` is skipped) and its relay
  candidate. Relay-only uses the relay candidate alone, so the peer never learns this
  host's addresses; without an allocation `start` fails (`network`). Gathering finishes
  before the offer or answer, which carries every candidate; the helper then sends only
  `IceCandidate::end_of_candidates()`.
- **The peer's candidates** (`PeerIce`) are held until the remote description is set, then
  applied; ones it cannot use (mDNS `.local` names, TCP) are skipped.
- **Reconnects.** On `Synced`, a call in `gone` ends (`Gone`); a listed call with
  `needs_ice_restart()` gets an ICE-restart offer through `renegotiate`. The helper's own
  sockets do not depend on the WebSocket, so audio usually keeps flowing meanwhile.
- **Renegotiation** (`PeerRenegotiate`): an offer is answered with `renegotiate(…,
  Answer)`; when both sides offer at once the callee is polite (it drops its own offer and
  answers), the caller ignores the callee's.
- **TURN.** Permissions are created for each peer address on first use (the data waits up
  to 64 packets); the allocation is refreshed while the call lasts and released at its
  end. Over TCP the stream carries the framed TURN messages.

### 19.4 Audio

Opus at 48 kHz mono, 20 ms packets, 32 kbit/s, in-band FEC on, the `VOIP` application.
Between 48 kHz and 16 kHz the helper resamples by 3 with a 96-tap windowed-sinc
(Blackman) low-pass FIR cut off at 7.2 kHz, as a polyphase decimator and interpolator
(flat to about 5.5 kHz; images and aliases from above 8.6 kHz below -50 dB, the band
just above 8 kHz folds back less attenuated). Incoming packets of any Opus frame size are decoded and
cut into 20 ms frames. Outgoing frames go out on a 20 ms clock that catches up late ticks
(after a stall over 100 ms it starts again instead), so a coarse timer (Windows' ~15.6 ms)
still sends 50 frames a second. There is no jitter buffer, packet-loss concealment or echo
cancellation: a speech recogniser or an agent's voice needs none of them; an app that
plays audio to a person adds its own buffer.

Audio, SDP and candidates never reach a log line, and `PcmFrame`'s `Debug` shows no
samples.

### 19.5 Libraries

| Need | Crate | Why |
|---|---|---|
| WebRTC (ICE, DTLS, SRTP, RTP) | `str0m` 0.25 (MIT/Apache-2.0), default features off, `aws-lc-rs` backend | sans-IO and runtime-agnostic, small tree (spec D21). Its `rust-crypto` backend also builds AWS-LC (its DTLS certificate generation does), so `aws-lc-rs` is used as is. Rust 1.89 |
| Opus | `opus` 0.4 over `opusic-sys` (libopus 1.5, BSD-3-Clause, built with CMake) | maintained (the spec's `audiopus` has had no release since 2021) |
| TURN client | `turn-client-proto` 0.7 (MIT/Apache-2.0) | sans-IO RFC 8656 client over UDP and TCP; str0m has none |

All pass `cargo deny check` (`deny.toml`); `ctutils` is pinned at 0.4.4 or later for
RUSTSEC-2026-0385. The `msrv` CI job builds the workspace's default features with Rust
1.91.1, which never compiles the feature: only push-smoke's tests enable it (a
dev-dependency).

### 19.6 Smoke test

[`crates/push-smoke/tests/calls_media.rs`](../crates/push-smoke/tests/calls_media.rs)
starts the whole stack in one process with calls on, signs in two SDK clients with calls
enabled, makes them contacts and calls one from the other with `MediaCall` on both
sides. The caller sends 3 s of a 440 Hz tone and the callee 3 s of 880 Hz; each checks
(Goertzel) that it hears the other's tone and not its own, then the caller hangs up and
both calls end `COMPLETED` (the callee's with a duration) and both PCM streams close.

| Test | TURN mode | ICE |
|---|---|---|
| `media_helpers_talk_with_stun_only` | `stun-only` | host candidates connect the two local clients |
| `media_helpers_talk_through_coturn_over_udp` | `internal`: the chart's pinned coturn in Docker, TURN REST credentials from auth-svc | relay-only, TURN over UDP |
| `media_helpers_talk_through_coturn_over_tcp` | the same | relay-only, TURN over TCP |

CI runs them in the `calls-media` job; `calls-media-windows` builds the feature on
Windows and runs its unit tests there, and the bridge's voice tests with it. The
`bridge-voice` job runs push-agent-bridge answering its owner's call (and asking first, and calling its owner) through the helper
([agent bridge §18](agent-bridge.md#testing)). Locally (Docker running):

```
PUSH_CALLS_MEDIA=1 cargo test -p push-smoke --test calls_media -- --nocapture
```

(PowerShell: `$env:PUSH_CALLS_MEDIA = "1"`.) Without `PUSH_CALLS_MEDIA=1` they pass
without running. push-sdk's own unit tests (run by `cargo test --workspace`) cover the
resampler, Opus, the ICE server URLs, the STUN binding and two helpers talking over host
candidates with an in-memory signalling wire.

## 20. Video

Two people can switch their cameras on and off in a call, and a call can start as a video call.
Both need a client that lists `CAPABILITY_VIDEO_CALLS`. For every other client, and for agents, each
call is an audio call as before.

### 20.1 In short

```mermaid
sequenceDiagram
    participant A as Caller (video-active)
    participant S as Server
    participant B as Callee (video-active)
    A->>S: CallInvite (media AUDIO, VIDEO, audio-only offer)
    S->>B: CallIncoming (media AUDIO, VIDEO, takes_video)
    B->>S: CallAccept (audio-only answer)
    S->>A: CallAccepted (takes_video)
    A->>S: CallRenegotiate (offer with one video line)
    S->>B: peer_call_renegotiate
    B->>S: CallRenegotiate (answer)
    S->>A: peer_call_renegotiate
    A->>S: CallCamera (is_on)
    S->>B: peer_call_camera (is_on)
    Note over A,B: each camera goes on and off with replaceTrack and one CallCamera
```

1. **Start.** `media` is `[AUDIO, VIDEO]` for a video call. The first offer and the first answer are
   audio only in every call, so an old client can always answer.
2. **Ring.** Show a video call when `CallIncoming.media` has `VIDEO`. When `takes_video` is false,
   do not open the camera: nobody would see it.
3. **Add the video line once.** When `CallAccepted.takes_video` is true, the caller sends one
   `CallRenegotiate` with one `m=video` line. Add a video transceiver without a track for it.
4. **Switch a camera.** Give the track to the sender with `replaceTrack`, or take it away with
   `replaceTrack(null)`, and send `CallCamera`. This needs no new offer.
5. **Come back.** After a reconnect, `CallState` has `takes_video` and `peer_camera_on`. Send your own
   `CallCamera` again.

This order was tried in Chromium. Firefox and Safari were not tried.

### 20.2 The rules

- **Who takes video.** A call takes video when both the caller's device and the answering device are
  video-active. The server decides it at the answer and keeps it with the call.
- **Audio calls take video too.** `takes_video` does not depend on how the call was started.
- **`media` never changes.** It says how the call was started, for the whole life of the call.
- **Cameras are off at the answer.** Send `CallCamera` after the answer if yours is on.
- **A repeated `CallCamera`** with the same state changes nothing and is not relayed. It still counts
  towards the 200 frames of a side.
- **A connection that is not video-active** always sees `[AUDIO]`, `takes_video` false and
  `peer_camera_on` false. It gets no `peer_call_camera`.

| Frame | When | Answer |
|---|---|---|
| `CallInvite` with `VIDEO` | the connection is not video-active | `INVALID`, "video is not available" |
| `CallInvite` or `CallAccept` | the SDP has a video line | `INVALID`, "video is not available" |
| `CallRenegotiate` | a video line in a call that does not take video, or two of them | `INVALID`, "video is not available" |
| `CallCamera` | the call does not take video | `INVALID`, "video is not available" |
| `CallCamera` | the call still rings, or the device is no party of it | `CALL_NOT_FOUND` |
| `CallCamera` | the 201st of this side | `CALL_LIMIT` |

### 20.3 During an upgrade

Old and new replicas can run side by side. `Ready` lists the capability only when both the gateway
and message-svc of this connection serve it. An older gateway shows every call as an audio call.

A video call that runs keeps its video when an older message-svc handles something of it. Three
things can still go wrong until every replica is new:

- A call that an older message-svc starts or answers takes no video until it ends. `takes_video` is
  then false, as in a call with an older client.
- An older message-svc refuses a video line and `CallCamera`. When `takes_video` was true, send the
  frame again a little later.
- An older message-svc that writes the end of the call to the history writes `audio`.
