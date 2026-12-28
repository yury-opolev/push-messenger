//! How one device sees a call, for `CallSync`.

use uuid::Uuid;

use super::machine::{CallRecord, CallState};
use crate::ids::{DeviceId, UserId};

/// Whether a call is incoming or outgoing for the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallDirection {
    In,
    Out,
}

/// A call as one device sees it (`CallState` in `CallSync`, spec §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallView {
    pub call_id: Uuid,
    pub peer: UserId,
    pub direction: CallDirection,
    pub status: CallState,
    /// The offer: for the callee while ringing.
    pub offer: Option<String>,
    /// The ring deadline, while ringing.
    pub expires_at_ms: Option<i64>,
    /// Milliseconds left to ring, while ringing.
    pub expires_in_ms: Option<u32>,
    /// When the call was answered, once active.
    pub answered_ms: Option<i64>,
    /// Whether this device is the call's device on its side: the caller's device, a
    /// ringing callee device, or the answering device.
    pub this_device: bool,
    /// Whether the call was started as a video call.
    pub is_video: bool,
    /// Whether the other party's camera is on, once active.
    pub peer_camera_on: bool,
    /// Whether video is possible. For the callee of a ringing call: as far as the caller's device
    /// goes.
    pub takes_video: bool,
}

/// How `device` of `user` sees the call; `None` if `user` is not a participant.
pub fn sync_view(
    record: &CallRecord,
    user: UserId,
    device: DeviceId,
    now_ms: i64,
) -> Option<CallView> {
    let video = &record.video;
    let view = if user == record.caller {
        CallView {
            peer: record.callee,
            direction: CallDirection::Out,
            this_device: device == record.caller_device,
            peer_camera_on: video.callee.is_on,
            ..common(record)
        }
    } else if user == record.callee {
        CallView {
            this_device: record.ringing_devices.contains(&device)
                || record.callee_device == Some(device),
            ..common(record)
        }
    } else {
        return None;
    };
    Some(match record.state {
        CallState::Ringing => ringing(view, record, now_ms),
        CallState::Active => CallView {
            answered_ms: record.answered_ms,
            takes_video: video.is_taken(),
            ..view
        },
    })
}

/// The call as any device of the callee sees it, without what depends on its state.
fn common(record: &CallRecord) -> CallView {
    CallView {
        call_id: record.call_id,
        peer: record.caller,
        direction: CallDirection::In,
        status: record.state,
        offer: None,
        expires_at_ms: None,
        expires_in_ms: None,
        answered_ms: None,
        this_device: false,
        is_video: record.video.started,
        peer_camera_on: record.video.caller.is_on,
        takes_video: false,
    }
}

/// `view` of a call that rings: only the callee gets the offer and learns of the caller's device.
fn ringing(view: CallView, record: &CallRecord, now_ms: i64) -> CallView {
    let left = (record.ring_deadline_ms - now_ms).clamp(0, i64::from(u32::MAX));
    let is_incoming = view.direction == CallDirection::In;
    CallView {
        offer: record.offer.clone().filter(|_| is_incoming),
        expires_at_ms: Some(record.ring_deadline_ms),
        expires_in_ms: u32::try_from(left).ok(),
        takes_video: is_incoming && record.video.caller.is_able,
        ..view
    }
}
