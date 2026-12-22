use push_audit::Label;
use uuid::Uuid;

use super::*;

/// An action set that does nothing, and so leaves `erase` to its default.
struct Idle;

#[async_trait]
impl AdminActions for Idle {
    async fn status(&self, _: &AdminActor) -> Result<Status, ActionError> {
        Err(ActionError::Busy)
    }

    async fn load(&self, _: &AdminActor, _: LoadInput) -> Result<LoadDone, ActionError> {
        Err(ActionError::Busy)
    }

    async fn export(&self, _: &AdminActor, _: ExportInput) -> Result<ExportDone, ActionError> {
        Err(ActionError::Busy)
    }
}

#[tokio::test]
async fn a_trail_that_does_not_crypto_shred_refuses_to_erase() {
    let actor = AdminActor {
        id: Uuid::nil(),
        session: "operator-token".into(),
        client_ip: None,
    };
    let input = ErasureInput {
        subject: Uuid::from_u128(1),
        reason: Label::parse("gdpr_request").unwrap(),
        through: None,
    };

    let refused = Idle.erase(&actor, input).await.unwrap_err();

    assert!(matches!(refused, ActionError::ErasureOff));
    assert!(refused.to_string().contains("cryptoShred"), "{refused}");
}

#[test]
fn every_refusal_says_what_the_caller_may_do() {
    let words = [
        (ActionError::TargetNotAllowed, "allowed export target"),
        (ActionError::TargetUnsupported, "Azure Blob"),
        (ActionError::TargetMalformed, "valid directory or blob URL"),
        (ActionError::HotOff, "hot store is off"),
        (
            ActionError::LoadTooLarge(TooLarge { needed: 9, cap: 4 }),
            "needs about 9 bytes",
        ),
        (ActionError::Busy, "try again"),
        (ActionError::LegalHold, "legal hold"),
        (
            ActionError::Unavailable("a store is down".into()),
            "a store is down",
        ),
    ];

    for (error, text) in words {
        assert!(error.to_string().contains(text), "{error}");
    }
}
