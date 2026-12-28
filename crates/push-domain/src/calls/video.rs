//! Video in a call: which side can show it, whose camera is on, and what the history says.
//!
//! The server never sees a picture. It knows only what [`Video`] holds, and only while the call
//! lives. Afterwards the history keeps one word, see [`MediaKind`].

use serde::{Deserialize, Serialize};

use super::machine::{
    CallRecord, Delivery, Outcome, Refusal, Side, continues, party_side, peer_of,
};
use super::sdp::has_video;
use crate::ids::{DeviceId, UserId};

/// At most this many `CallCamera` frames per side per call.
pub const MAX_CAMERA_FRAMES: u32 = 200;
/// At most this many `CallRenegotiate` frames per side per call (spec D15).
pub const MAX_RENEGOTIATIONS: u32 = 20;

/// What a call was, for its history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MediaKind {
    #[default]
    Audio,
    /// The call was started as a video call, or a camera was on.
    Video,
}

impl MediaKind {
    /// The name in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }
}

/// The camera of one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Camera {
    /// The device of this side can show video and send it.
    pub is_able: bool,
    pub is_on: bool,
    /// The `CallCamera` frames of this side.
    pub frames: u32,
}

/// What the server knows about video in a call. The record of a call from before video has
/// nothing of it and reads as a call without video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    /// The call was started as a video call.
    pub started: bool,
    pub caller: Camera,
    /// The side of the answering device: nothing of it is known while the call rings.
    pub callee: Camera,
    /// A camera was on at some time.
    pub had_camera: bool,
}

impl Video {
    /// A new call from a device that `is_able` to take video.
    pub fn invited(started: bool, is_able: bool) -> Self {
        let caller = Camera {
            is_able,
            ..Camera::default()
        };
        Self {
            started,
            caller,
            ..Self::default()
        }
    }

    /// Whether both sides can take video. Never while the call rings.
    pub fn is_taken(&self) -> bool {
        self.caller.is_able && self.callee.is_able
    }

    /// What the history says about the call.
    pub fn kind(&self) -> MediaKind {
        if self.started || self.had_camera {
            MediaKind::Video
        } else {
            MediaKind::Audio
        }
    }

    fn side_mut(&mut self, side: Side) -> &mut Camera {
        match side {
            Side::Caller => &mut self.caller,
            Side::Callee => &mut self.callee,
        }
    }
}

/// `CallCamera` from `device` of `sender`. Every frame counts, but only a change is relayed.
pub(super) fn camera(
    record: &CallRecord,
    sender: UserId,
    device: DeviceId,
    is_on: bool,
) -> Result<Outcome, Refusal> {
    let side = party_side(record, sender, device).ok_or(Refusal::NotFound)?;
    if !record.video.is_taken() {
        return Err(Refusal::NoVideo);
    }
    let (user, to) = peer_of(record, side).ok_or(Refusal::NotFound)?;
    let mut next = record.clone();
    let camera = next.video.side_mut(side);
    if camera.frames >= MAX_CAMERA_FRAMES {
        return Err(Refusal::Limit);
    }
    camera.frames += 1;
    let is_change = camera.is_on != is_on;
    camera.is_on = is_on;
    next.video.had_camera |= is_on;
    let relayed = is_change.then_some(Delivery::Camera { user, to, is_on });
    Ok(continues(next, relayed.into_iter().collect()))
}

/// `CallRenegotiate` from `device` of `sender`. A video line needs two sides that take video, so
/// it is refused before anything else, also while the call rings.
pub(super) fn renegotiate(
    record: &CallRecord,
    sender: UserId,
    device: DeviceId,
    sdp: String,
    offer: bool,
) -> Result<Outcome, Refusal> {
    if has_video(&sdp) && !record.video.is_taken() {
        return Err(Refusal::NoVideo);
    }
    let side = party_side(record, sender, device).ok_or(Refusal::NotFound)?;
    let mut next = record.clone();
    let sent = match side {
        Side::Caller => &mut next.reneg_caller,
        Side::Callee => &mut next.reneg_callee,
    };
    if *sent >= MAX_RENEGOTIATIONS {
        return Err(Refusal::Limit);
    }
    *sent += 1;
    let (user, to) = peer_of(record, side).ok_or(Refusal::NotFound)?;
    let relayed = Delivery::Renegotiate {
        user,
        to,
        sdp,
        offer,
    };
    Ok(continues(next, vec![relayed]))
}
