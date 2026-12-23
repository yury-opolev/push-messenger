//! Images in the core (spec 2026-12-09 image attachments §5) against a
//! [`TestBackend`](crate::test_backend::TestBackend) and a
//! [`TestMessenger`](crate::messenger::TestMessenger), in paused time: the owner's images
//! to the backend (or a note), `send_image` to the owner, and what the peek shows.

use std::time::Duration;

use push_bridge_control::{PeekFrom, PeekKind};
use push_sdk::{ImageUpload, SdkError};

use super::tests::{Harness, peeked, permission, settle};
use crate::actions::{Action, ActionCode, ActionRequest, ActionResult};
use crate::backend::{BackendEvent, PromptImage, SteerOutcome, TurnSource};
use crate::images::tests::png;
use crate::images::{MAX_IMAGE_BYTES, refused};
use crate::messenger::Call;

/// The backend asks for `action`; its result.
pub(super) async fn act(h: &Harness, action: Action) -> ActionResult {
    let (request, result) = ActionRequest::new(action);
    h.backend.emit(BackendEvent::Action(request));
    tokio::time::timeout(Duration::from_secs(60), result)
        .await
        .expect("answered in time")
        .expect("an answer")
}

fn send_image(path: &str, caption: Option<&str>) -> Action {
    Action::SendImage {
        path: path.into(),
        caption: caption.map(str::to_owned),
    }
}

fn downloads(h: &Harness) -> usize {
    h.messenger
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::DownloadAttachment { .. }))
        .count()
}

/// The last `prompt …` or `steer …` call.
pub(super) fn last_prompt(h: &Harness) -> String {
    h.backend
        .calls()
        .into_iter()
        .rev()
        .find(|call| call.starts_with("prompt") || call.starts_with("steer"))
        .expect("a prompt")
}

#[tokio::test(start_paused = true)]
async fn an_owner_s_image_reaches_a_backend_that_takes_images_as_an_image() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger
        .owner_sends_images("what is this?", &[("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(last_prompt(&h), "prompt what is this? [image/png 21 B]");
    assert_eq!(
        h.backend.images(),
        [PromptImage {
            media_type: "image/png".into(),
            bytes: png(),
        }]
    );
}

#[tokio::test(start_paused = true)]
async fn a_backend_without_images_gets_the_caption_and_a_note() {
    let h = Harness::started().await;
    h.messenger
        .owner_sends_images("look", &[("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        last_prompt(&h),
        "prompt look\n(1 image not shown: this backend cannot take images)"
    );
    h.messenger
        .owner_sends_images("", &[("image/png", png()), ("image/gif", png())]);
    h.backend.wait_for("prompt", 2).await;
    assert_eq!(
        last_prompt(&h),
        "prompt (2 images not shown: this backend cannot take images)"
    );
    assert_eq!(downloads(&h), 0, "nothing is downloaded for it");
    assert!(h.backend.images().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_image_without_a_caption_never_answers_an_open_card() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let mut answer = h.backend.request(permission());
    h.card(1).await;
    h.messenger.owner_sends_images("", &[("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(last_prompt(&h), "prompt  [image/png 21 B]");
    settle().await;
    assert!(answer.try_recv().is_err(), "the card is still open");
    assert!(h.replies().is_empty(), "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn an_image_that_cannot_be_downloaded_is_noted() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger
        .fail_next("download_attachment", SdkError::Network("gone".into()));
    h.messenger
        .owner_sends_images("look", &[("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        last_prompt(&h),
        "prompt look\n(1 image could not be loaded)"
    );
    assert!(h.backend.images().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_download_that_is_no_image_is_refused_and_the_others_go_on() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let html = b"<html><script>alert(1)</script></html>".to_vec();
    h.messenger
        .owner_sends_images("two", &[("image/png", html), ("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        last_prompt(&h),
        format!(
            "prompt two\n{} [image/png 21 B]",
            refused(1, MAX_IMAGE_BYTES)
        )
    );
    assert_eq!(h.backend.images().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn at_most_four_images_reach_the_backend() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let five: Vec<(&str, Vec<u8>)> = (0..5).map(|_| ("image/png", png())).collect();
    h.messenger.owner_sends_images("many", &five);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(h.backend.images().len(), 4);
    assert_eq!(downloads(&h), 4);
    assert!(last_prompt(&h).starts_with(&format!("prompt many\n{}", refused(1, MAX_IMAGE_BYTES))));
}

#[tokio::test(start_paused = true)]
async fn an_image_during_a_turn_steers_it_with_the_image() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    h.messenger
        .owner_sends_images("also this", &[("image/png", png())]);
    h.backend.wait_for("steer", 1).await;
    assert_eq!(last_prompt(&h), "steer also this [image/png 21 B]");
}

/// The replies so far, without a turn's placeholder.
fn told(h: &Harness) -> Vec<String> {
    h.replies()
        .into_iter()
        .filter(|reply| reply != "…")
        .collect()
}

/// The prompts so far, in order.
fn prompts(h: &Harness) -> Vec<String> {
    h.backend
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("prompt"))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn an_image_waits_for_the_turn_when_the_backend_cannot_steer_images() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.backend.set_steers_images(false);
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    h.messenger
        .owner_sends_images("also this", &[("image/png", png())]);
    settle().await;
    settle().await;
    assert!(
        !h.backend
            .calls()
            .iter()
            .any(|call| call.starts_with("steer")),
        "{:?}",
        h.backend.calls()
    );
    h.backend.turn_ended(false);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(prompts(&h), ["prompt also this [image/png 21 B]"]);
    assert!(told(&h).is_empty(), "{:?}", told(&h));
}

#[tokio::test(start_paused = true)]
async fn an_image_steer_refused_for_queue_capacity_becomes_the_next_prompt() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.backend
        .next_steer(Ok(SteerOutcome::Rejected("attachmentCapacity".into())));
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    h.messenger
        .owner_sends_images("also this", &[("image/png", png())]);
    h.backend.wait_for("steer", 1).await;
    settle().await;
    h.backend.turn_ended(false);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(prompts(&h), ["prompt also this [image/png 21 B]"]);
    assert!(told(&h).is_empty(), "{:?}", told(&h));
}

#[tokio::test(start_paused = true)]
async fn an_image_steer_refused_for_the_image_tells_the_owner_plainly() {
    for reason in ["imagesUnsupported", "invalidImage"] {
        let h = Harness::started().await;
        h.backend.set_accepts_images(true);
        h.backend
            .next_steer(Ok(SteerOutcome::Rejected(reason.into())));
        h.backend.turn_started(TurnSource::Prompt);
        settle().await;
        h.messenger
            .owner_sends_images("also this", &[("image/png", png())]);
        h.backend.wait_for("steer", 1).await;
        settle().await;
        let replies = told(&h);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert!(
            replies[0].starts_with("Test could not take the image"),
            "{replies:?}"
        );
        assert!(!replies[0].contains(reason), "{replies:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_image_larger_than_the_backend_takes_is_refused_unread() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.backend.set_max_image_bytes(1024 * 1024);
    let mut big = png();
    big.resize(1024 * 1024 + 1, 0);
    h.messenger
        .owner_sends_images("look", &[("image/png", big), ("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        last_prompt(&h),
        format!("prompt look\n{} [image/png 21 B]", refused(1, 1024 * 1024))
    );
    assert!(refused(1, 1024 * 1024).contains("of up to 1 MiB each"));
    assert_eq!(downloads(&h), 1);
}

#[tokio::test(start_paused = true)]
async fn a_text_after_an_image_waits_for_the_image_s_download() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let release = h.messenger.hold_next_download();
    h.messenger
        .owner_sends_images("first", &[("image/png", png())]);
    h.messenger.owner_says("second");
    settle().await;
    settle().await;
    assert!(prompts(&h).is_empty(), "{:?}", prompts(&h));
    let _ = release.send(());
    h.backend.wait_for("prompt", 1).await;
    settle().await;
    settle().await;
    assert_eq!(prompts(&h), ["prompt first\n\nsecond [image/png 21 B]"]);
    assert_eq!(h.backend.images().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_download_gives_up_after_its_deadline_with_a_note() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let _release = h.messenger.hold_next_download();
    h.messenger
        .owner_sends_images("first", &[("image/png", png())]);
    h.messenger.owner_says("second");
    tokio::time::sleep(Duration::from_secs(200)).await;
    assert!(prompts(&h).is_empty(), "{:?}", prompts(&h));
    tokio::time::sleep(Duration::from_secs(15)).await;
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        prompts(&h),
        ["prompt first\n(1 image could not be loaded)\n\nsecond"]
    );
    assert!(h.backend.images().is_empty());
}

#[tokio::test(start_paused = true)]
async fn at_most_eight_images_wait_for_downloads() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    let first = h.messenger.hold_next_download();
    let second = h.messenger.hold_next_download();
    let four: Vec<(&str, Vec<u8>)> = (0..4).map(|_| ("image/png", png())).collect();
    for caption in ["a", "b"] {
        h.messenger.owner_sends_images(caption, &four);
        settle().await;
    }
    h.messenger.owner_sends_images("c", &[("image/png", png())]);
    settle().await;
    settle().await;
    let replies = told(&h);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains("1 image was dropped"), "{replies:?}");
    assert_eq!(downloads(&h), 2, "only the first images of a and b");
    let _ = second.send(());
    settle().await;
    assert!(prompts(&h).is_empty(), "{:?}", prompts(&h));
    let _ = first.send(());
    h.backend.wait_for("prompt", 1).await;
    settle().await;
    assert_eq!(h.backend.images().len(), 8);
    let prompt = prompts(&h).remove(0);
    assert!(
        prompt.starts_with("prompt a\n\nb\n\nc\n(1 image dropped: too many were waiting)"),
        "{prompt}"
    );
}

#[tokio::test(start_paused = true)]
async fn at_most_eight_images_wait_for_a_turn() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.backend.set_steers_images(false);
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    let four: Vec<(&str, Vec<u8>)> = (0..4).map(|_| ("image/png", png())).collect();
    for caption in ["a", "b", "c"] {
        h.messenger.owner_sends_images(caption, &four);
        settle().await;
        settle().await;
    }
    let replies = told(&h);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains("4 images were dropped"), "{replies:?}");
    h.backend.turn_ended(false);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(h.backend.images().len(), 8);
    let prompt = prompts(&h).remove(0);
    assert!(prompt.starts_with("prompt a\n\nb\n\nc"), "{prompt}");
}

#[tokio::test(start_paused = true)]
async fn the_peek_shows_images_as_labels_never_their_bytes() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger
        .owner_sends_images("see", &[("image/png", png()), ("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    h.messenger.owner_sends_images("", &[("image/png", png())]);
    h.backend.wait_for("prompt", 2).await;
    let shown: Vec<_> = peeked(&h)
        .into_iter()
        .map(|entry| (entry.from, entry.kind, entry.text))
        .collect();
    assert_eq!(
        shown,
        [
            (PeekFrom::Owner, PeekKind::Text, "[2 images] see".to_owned()),
            (PeekFrom::Owner, PeekKind::Text, "[image]".to_owned()),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn send_image_sends_an_allowed_image_to_the_owner_s_chat() {
    let h = Harness::started().await;
    std::fs::write(h.work.join("chart.png"), png()).unwrap();
    let result = act(&h, send_image("chart.png", Some("the chart"))).await;
    assert_eq!(result.code, ActionCode::Done, "{result:?}");
    assert_eq!(
        h.messenger.sent_images(),
        [(
            h.messenger.conversation(),
            vec![ImageUpload {
                bytes: png(),
                media_type: "image/png".into(),
            }],
            "the chart".to_owned()
        )]
    );
    let last = peeked(&h).pop().unwrap();
    assert_eq!(
        (last.from, last.kind, last.text.as_str()),
        (PeekFrom::Agent, PeekKind::Reply, "[image] the chart")
    );
}

#[tokio::test(start_paused = true)]
async fn send_image_refuses_what_is_no_allowed_image_inside_the_roots() {
    let h = Harness::started().await;
    std::fs::write(h.dir().join("outside.png"), png()).unwrap();
    std::fs::write(h.work.join("page.png"), b"<html>hi</html>").unwrap();
    std::fs::write(h.work.join("logo.svg"), b"<svg></svg>").unwrap();
    let mut huge = png();
    huge.resize(MAX_IMAGE_BYTES + 1, 0);
    std::fs::write(h.work.join("huge.png"), huge).unwrap();

    let outside = act(&h, send_image("../../outside.png", None)).await;
    assert_eq!(outside.code, ActionCode::NotAllowed, "{outside:?}");
    assert!(outside.detail.contains("outside the allowed roots"));
    let dir = h.dir().to_string_lossy().into_owned();
    assert!(!outside.detail.contains(&dir), "{outside:?}");
    assert!(!outside.detail.contains("outside.png"), "{outside:?}");
    for (path, detail) in [
        ("page.png", "not a PNG, JPEG, WebP or GIF image"),
        ("logo.svg", "not a PNG, JPEG, WebP or GIF image"),
        ("huge.png", "larger than 10 MiB"),
    ] {
        let result = act(&h, send_image(path, None)).await;
        assert_eq!(result.code, ActionCode::Failed, "{path}: {result:?}");
        assert!(result.detail.contains(detail), "{path}: {result:?}");
    }
    let missing = act(&h, send_image("nope.png", None)).await;
    assert_eq!(missing.code, ActionCode::NotFound, "{missing:?}");
    assert!(h.messenger.sent_images().is_empty());
}

#[tokio::test(start_paused = true)]
async fn send_image_refuses_a_symlink_out_of_the_roots() {
    let h = Harness::started().await;
    let target = h.dir().join("secret.png");
    std::fs::write(&target, png()).unwrap();
    let link = h.work.join("innocent.png");
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&target, &link);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &link);
    if linked.is_err() {
        eprintln!("note: this host does not allow file symlinks; skipped");
        return;
    }
    let result = act(&h, send_image("innocent.png", None)).await;
    assert_eq!(result.code, ActionCode::NotAllowed, "{result:?}");
    assert!(h.messenger.sent_images().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_send_image_step_hides_a_path_outside_the_roots() {
    let h = Harness::started().await;
    let outside = h.dir().join("outside.png");
    std::fs::write(&outside, png()).unwrap();
    std::fs::write(h.work.join("inside.png"), png()).unwrap();
    h.backend.turn_started(TurnSource::Prompt);
    for (id, target) in [
        ("1", outside.to_string_lossy().into_owned()),
        ("2", "inside.png".into()),
    ] {
        h.backend.emit(BackendEvent::ToolStarted {
            id: id.into(),
            tool: "mcp__push__send_image".into(),
            target,
            task: None,
        });
        h.backend.emit(BackendEvent::ToolFinished {
            id: id.into(),
            failed: false,
        });
    }
    h.backend.text("Sent.");
    h.backend.turn_ended(false);
    h.idle().await;
    let steps: Vec<String> = peeked(&h)
        .into_iter()
        .filter(|entry| entry.kind == PeekKind::Step)
        .map(|entry| entry.text)
        .collect();
    assert_eq!(
        steps,
        [
            "✓ mcp__push__send_image [outside roots]",
            "✓ mcp__push__send_image inside.png"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_images_reach_the_backend_as_a_marker_only() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.backend.set_accepts_images(true);
    h.messenger.set_inbound(push_sdk::InboundPolicy::Contacts);
    h.start();
    h.backend.wait_for("start", 1).await;
    let alice = h.messenger.add_user("alice", false);
    h.messenger
        .set_contact(alice, push_sdk::ContactState::Accepted);
    h.messenger
        .sends_images(alice, "hi", &[("image/png", png()), ("image/png", png())]);
    h.backend.wait_for("contact", 1).await;
    let call = h
        .backend
        .calls()
        .into_iter()
        .find(|call| call.starts_with("contact"))
        .unwrap();
    assert!(call.ends_with(" hi\n(2 images)"), "{call}");
    assert_eq!(downloads(&h), 0);
}
