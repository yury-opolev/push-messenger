//! A call signal of message-svc as the frame for the client.

use push_proto::internal::v1::call_signal::Frame;
use push_proto::v1::CallMedia;
use push_proto::v1::frame::Body;

/// `frame` for a client that shows video. A ring says whether the call was started as a video call
/// and whether the caller's device can show video. Each connection then takes away what its client
/// does not show ([`crate::fallback`]).
pub(crate) fn call_frame(frame: Frame, (is_video, takes_video): (bool, bool)) -> Body {
    match frame {
        Frame::Incoming(mut incoming) => {
            incoming
                .media
                .extend(is_video.then_some(i32::from(CallMedia::Video)));
            incoming.takes_video = takes_video;
            Body::CallIncoming(incoming)
        }
        Frame::Accepted(accepted) => Body::CallAccepted(accepted),
        Frame::Taken(taken) => Body::CallTaken(taken),
        Frame::Ended(ended) => Body::CallEnded(ended),
        Frame::Ice(ice) => Body::PeerCallIce(ice),
        Frame::Renegotiate(renegotiate) => Body::PeerCallRenegotiate(renegotiate),
        Frame::Camera(camera) => Body::PeerCallCamera(camera),
        Frame::HistoryChanged(changed) => Body::CallHistoryChanged(changed),
    }
}
