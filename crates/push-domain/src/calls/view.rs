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
    let ringing = record.state == CallState::Ringing;
    let (peer, direction, this_device, camera) = if user == record.caller {
        let this_device = device == record.caller_device;
        let camera = record.video.callee;
        (record.callee, CallDirection::Out, this_device, camera)
    } else if user == record.callee {
        let this_device = if ringing {
            record.ringing_devices.contains(&device)
        } else {
            record.callee_device == Some(device)
        };
        let camera = record.video.caller;
        (record.caller, CallDirection::In, this_device, camera)
    } else {
        return None;
    };
    let takes_video = if ringing {
        direction == CallDirection::In && record.video.caller.is_able
    } else {
        record.video.is_taken()
    };
    let offer = if ringing && direction == CallDirection::In {
        record.offer.clone()
    } else {
        None
    };
    let (expires_at_ms, expires_in_ms) = if ringing {
        let left = (record.ring_deadline_ms - now_ms).clamp(0, i64::from(u32::MAX));
        (Some(record.ring_deadline_ms), u32::try_from(left).ok())
    } else {
        (None, None)
    };
    Some(CallView {
        call_id: record.call_id,
        peer,
        direction,
        status: record.state,
        offer,
        expires_at_ms,
        expires_in_ms,
        answered_ms: if ringing { None } else { record.answered_ms },
        this_device,
        is_video: record.video.started,
        peer_camera_on: camera.is_on,
        takes_video,
    })
}
