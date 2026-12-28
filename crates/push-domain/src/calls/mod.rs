//! 1:1 calls: input checks, the call state machine and who may call whom
//! (docs/superpowers/specs/2026-11-03-voice-calls-design.md).

mod history;
mod machine;
mod policy;
mod sdp;
#[cfg(test)]
mod tests;
mod unreachable;
mod video;
mod view;

pub use history::{
    CallHistoryRow, CallKeys, DEFAULT_CALL_HISTORY_PAGE, HistoryCursor, MAX_CALL_HISTORY_PAGE,
    ended_rows, rows_of_kind,
};
pub use machine::{
    CallEvent, CallRecord, CallState, Candidate, Delivery, EndReason, MAX_ICE_PER_SIDE,
    MAX_PENDING_ICE, Outcome, RECORD_VERSION, Refusal, Side, Timing, start, transition,
};
pub use sdp::{
    CallInputError, CandidateInput, MAX_CANDIDATE_BYTES, MAX_SDP_BYTES, MAX_SDP_MID_BYTES,
    MAX_UFRAG_BYTES, check_candidate, check_sdp, check_sdp_with_video,
};
pub use unreachable::unreachable;
pub use video::{Camera, MAX_CAMERA_FRAMES, MAX_RENEGOTIATIONS, MediaKind, Video};
pub use view::{CallDirection, CallView, sync_view};
