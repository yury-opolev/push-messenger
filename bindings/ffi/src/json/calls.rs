//! Calls (docs/calls.md): a call's state and its events, with the SDP and candidates the
//! app needs.

use push_sdk::{CallDirection, CallEvent, CallState, CallStatus, IceCandidate, SdpKind};
use serde_json::{Value, json};

use super::{error, list};

/// `{candidate, sdpMid, sdpMLineIndex, usernameFragment, endOfCandidates}`, as an
/// `RTCIceCandidateInit` plus the end-of-candidates flag.
pub fn ice_candidate(candidate: &IceCandidate) -> Value {
    json!({
        "candidate": candidate.candidate,
        "sdpMid": candidate.sdp_mid,
        "sdpMLineIndex": candidate.sdp_mline_index,
        "usernameFragment": candidate.username_fragment,
        "endOfCandidates": candidate.end_of_candidates,
    })
}

/// `{callId, peerUserId, direction, status, offerSdp, expiresAtMs, answeredAtMs,
/// thisDevice}`: `direction` is `incoming` or `outgoing`, `status` `ringing` or `active`.
pub fn call_state(state: &CallState) -> Value {
    let direction = match state.direction {
        CallDirection::Incoming => "incoming",
        CallDirection::Outgoing => "outgoing",
    };
    let status = match state.status {
        CallStatus::Ringing => "ringing",
        CallStatus::Active => "active",
    };
    json!({
        "callId": state.call_id.to_string(),
        "peerUserId": state.peer_user_id.to_string(),
        "direction": direction,
        "status": status,
        "offerSdp": state.offer_sdp,
        "expiresAtMs": state.expires_at_ms,
        "answeredAtMs": state.answered_at_ms,
        "thisDevice": state.this_device,
    })
}

/// A call event: `{"type": "incoming" | "accepted" | "taken" | "ended" | "peerIce" |
/// "peerRenegotiate" | "error" | "synced" | "historyChanged", …}` (see
/// `docs/sdk-bindings.md`). The SDP and candidates are included: the app needs them.
pub fn call_event(event: &CallEvent) -> Value {
    let sdp_kind = |kind: &SdpKind| match kind {
        SdpKind::Offer => "offer",
        SdpKind::Answer => "answer",
    };
    match event {
        CallEvent::Incoming {
            call_id,
            caller_id,
            offer_sdp,
            expires_at_ms,
        } => json!({
            "type": "incoming",
            "callId": call_id.to_string(),
            "callerId": caller_id.to_string(),
            "offerSdp": offer_sdp,
            "expiresAtMs": expires_at_ms,
        }),
        CallEvent::Accepted {
            call_id,
            answer_sdp,
            answered_device_id,
        } => json!({
            "type": "accepted",
            "callId": call_id.to_string(),
            "answerSdp": answer_sdp,
            "answeredDeviceId": answered_device_id.to_string(),
        }),
        CallEvent::Taken { call_id } => {
            json!({"type": "taken", "callId": call_id.to_string()})
        }
        CallEvent::Ended {
            call_id,
            reason,
            duration_s,
        } => json!({
            "type": "ended",
            "callId": call_id.to_string(),
            "reason": reason.as_str(),
            "durationS": duration_s,
        }),
        CallEvent::PeerIce { call_id, candidate } => json!({
            "type": "peerIce",
            "callId": call_id.to_string(),
            "candidate": ice_candidate(candidate),
        }),
        CallEvent::PeerRenegotiate { call_id, sdp, kind } => json!({
            "type": "peerRenegotiate",
            "callId": call_id.to_string(),
            "sdp": sdp,
            "kind": sdp_kind(kind),
        }),
        CallEvent::Error {
            call_id,
            error: failure,
            ..
        } => json!({
            "type": "error",
            "callId": call_id.to_string(),
            "error": error(failure),
        }),
        CallEvent::Synced { calls, gone } => json!({
            "type": "synced",
            "calls": list(calls, call_state),
            "gone": gone.iter().map(ToString::to_string).collect::<Vec<_>>(),
        }),
        CallEvent::HistoryChanged { latest_ended_at_ms } => json!({
            "type": "historyChanged",
            "latestEndedAtMs": latest_ended_at_ms,
        }),
    }
}
