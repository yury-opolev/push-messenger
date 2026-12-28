//! Forms of download that are switched off: message-svc refuses them itself, whatever the
//! gateway in front of it takes.

use push_proto::DownloadMethods;
use push_proto::internal::v1::LinkForm;

use super::*;

const NONE: DownloadMethods = DownloadMethods {
    token: false,
    header: false,
    query: false,
};
const ONLY_TOKEN: DownloadMethods = DownloadMethods {
    token: true,
    ..NONE
};
const ONLY_HEADER: DownloadMethods = DownloadMethods {
    header: true,
    ..NONE
};

/// A world that takes `methods`, and a file in it that bob may read.
async fn taking(methods: DownloadMethods) -> (World, AttachmentId) {
    let directory = tempfile::tempdir().unwrap();
    let mut world = world(&directory.path().join("blocked"), true).await;
    let id = world.shared_file("a.pdf", PDF).await;
    let mut settings =
        AttachmentSettings::new(ReloadableSecret::fixed(LinkKeys::build(KEY, None).unwrap()));
    settings.download_methods = methods;
    world.attachments = AttachmentsApi::new(Arc::clone(&world.svc), Some(settings));
    (world, id)
}

fn linked(world: &World, id: AttachmentId, form: LinkForm) -> DownloadRequest {
    DownloadRequest {
        link_form: form.into(),
        ..world.link(id)
    }
}

async fn assert_off(world: &World, request: DownloadRequest) {
    let refused = world.fetch(request.clone()).await.unwrap_err();
    assert_eq!(refused.code(), Code::PermissionDenied, "{request:?}");
    let error = error_from_status(&refused);
    assert_eq!(error.code(), ErrorCode::DownloadMethodOff, "{request:?}");
    assert!(!error.retryable);
}

#[tokio::test]
async fn with_only_the_token_no_link_is_served_in_any_way() {
    let (world, id) = taking(ONLY_TOKEN).await;
    let expires = (world.clock.now() + TimeDelta::hours(1)).timestamp_micros();
    let keys = LinkKeys::build(KEY, None).unwrap();
    let (agent, owner) = (world.bob.0, world.alice.0.0);
    let owner_link = DownloadRequest {
        signature: keys.sign_owner(id.0, expires, agent, owner),
        ..world.link(id)
    };
    for link in [world.link(id), owner_link] {
        for form in [LinkForm::Unspecified, LinkForm::Header, LinkForm::Query] {
            let whole = DownloadRequest {
                link_form: form.into(),
                ..link.clone()
            };
            let head = DownloadRequest {
                head_only: true,
                ..whole.clone()
            };
            let part = DownloadRequest {
                range: "bytes=0-3".to_owned(),
                ..whole.clone()
            };
            for request in [whole, head, part] {
                assert_off(&world, request).await;
            }
        }
    }
    let read = world.queued(RecordKind::AttachmentAccessed).await;
    assert!(read.is_empty(), "a refusal is no access");
    let (_, bytes, _) = world.fetch(by_token(&world, id)).await.unwrap();
    assert_eq!(bytes, PDF);
}

#[tokio::test]
async fn without_the_token_a_caller_is_refused_and_each_link_form_counts_alone() {
    let (world, id) = taking(ONLY_HEADER).await;
    assert_off(&world, by_token(&world, id)).await;
    assert_off(&world, linked(&world, id, LinkForm::Query)).await;
    // A gateway from before the field does not say which form it was.
    for form in [LinkForm::Header, LinkForm::Unspecified] {
        let (_, bytes, _) = world.fetch(linked(&world, id, form)).await.unwrap();
        assert_eq!(bytes, PDF, "{form:?}");
    }
}

/// The form comes first, so the answer says nothing about the signature.
#[tokio::test]
async fn a_forged_link_in_a_form_that_is_off_gets_the_same_answer() {
    let (world, id) = taking(ONLY_TOKEN).await;
    let forged = DownloadRequest {
        signature: "AAAA".to_owned(),
        ..world.link(id)
    };
    assert_off(&world, forged).await;
}

#[tokio::test]
async fn by_default_every_form_is_served() {
    let (world, id) = taking(DownloadMethods::default()).await;
    let requests = [
        by_token(&world, id),
        linked(&world, id, LinkForm::Unspecified),
        linked(&world, id, LinkForm::Header),
        linked(&world, id, LinkForm::Query),
    ];
    for request in requests {
        let (_, bytes, _) = world.fetch(request).await.unwrap();
        assert_eq!(bytes, PDF);
    }
}
