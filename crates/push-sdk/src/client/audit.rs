//! Audit disclosure (docs/audit-trail.md): the user's own status and opt-out, and the
//! notice of an invite before and after it is redeemed.

use push_domain::UserId;
use push_proto::v1::{self, PreviewInvite, RedeemInvite, SetAuditOptOut, request, response};
use uuid::Uuid;

use super::Client;
use super::requests::unexpected;
use crate::SdkError;
use crate::audit::{AuditDisclosure, AuditSelf, InviteNotice};
use crate::model::{Contact, ContactState, Event};

impl Client {
    /// The user's own audit status, for settings and profile screens, from the local
    /// data: what the server said at the last connection, opt-out or refresh, or in a
    /// conversation's notice. `None` while audit is off. An opt-out on another device
    /// reaches it through a notice, so an account without conversations needs
    /// [`Client::refresh_audit_status`].
    pub fn audit_status(&self) -> Result<Option<AuditSelf>, SdkError> {
        self.inner.shared.store().audit_status()
    }

    /// Asks the server for the user's own audit status, and keeps it. `None` while audit
    /// is off.
    pub async fn refresh_audit_status(&self) -> Result<Option<AuditSelf>, SdkError> {
        match self.audit_opt_out(None).await {
            Err(error) if error.code() == "not_available" => {
                self.inner.shared.learn_audit_status(None);
                Ok(None)
            }
            status => status.map(Some),
        }
    }

    /// Opts the user out of the audit trail, or back in; the status now. Offer it only
    /// while [`AuditSelf::opt_out_available`] is set: otherwise the server answers
    /// `not_allowed`, and `not_available` while audit is off. An agent's owner decides
    /// for the agent, so an agent gets `not_allowed` too.
    pub async fn set_audit_opt_out(&self, opted_out: bool) -> Result<AuditSelf, SdkError> {
        self.audit_opt_out(Some(opted_out)).await
    }

    /// `SetAuditOptOut`: without a choice, it only reads the status.
    async fn audit_opt_out(&self, opted_out: Option<bool>) -> Result<AuditSelf, SdkError> {
        let body = request::Body::SetAuditOptOut(SetAuditOptOut { opted_out });
        let response::Body::AuditOptOut(status) = self.request(body).await? else {
            return Err(unexpected());
        };
        let status = AuditSelf::from_wire(Some(&status)).ok_or_else(unexpected)?;
        self.inner.shared.learn_audit_status(Some(status));
        Ok(status)
    }

    /// Who an invite would make a contact, and whether their direct conversation would
    /// be recorded. Show the notice, then confirm it with [`Client::redeem_invite_with`].
    /// It changes nothing, and is refused as a redeem would be.
    pub async fn preview_invite(&self, code: &str) -> Result<InviteNotice, SdkError> {
        let body = request::Body::PreviewInvite(PreviewInvite {
            code: code.to_owned(),
        });
        let response::Body::InvitePreview(preview) = self.request(body).await? else {
            return Err(unexpected());
        };
        notice(&preview.user_id, preview.audit.as_ref())
    }

    /// Redeems an invite: its creator becomes an accepted contact. `confirmed_recorded`
    /// is the `recorded` of the notice the user confirmed; `None` redeems whatever the
    /// notice is. When the notice changed since, nothing is redeemed and the error is
    /// [`SdkError::AuditNoticeChanged`] with the current notice.
    pub async fn redeem_invite_with(
        &self,
        code: &str,
        confirmed_recorded: Option<bool>,
    ) -> Result<InviteNotice, SdkError> {
        let body = request::Body::RedeemInvite(RedeemInvite {
            code: code.to_owned(),
            confirmed_recorded,
        });
        let response::Body::InviteRedeemed(redeemed) = self.request(body).await? else {
            return Err(unexpected());
        };
        let redeemed = notice(&redeemed.user_id, redeemed.audit.as_ref())?;
        let contact = Contact {
            audit: redeemed.audit,
            ..Contact::new(redeemed.user_id, ContactState::Accepted)
        };
        if self.inner.shared.store().set_contact(contact)? {
            self.inner.shared.emit(Event::ContactChanged(contact));
        }
        Ok(redeemed)
    }
}

fn notice(user: &[u8], audit: Option<&v1::AuditDisclosure>) -> Result<InviteNotice, SdkError> {
    Ok(InviteNotice {
        user_id: UserId(Uuid::from_slice(user).map_err(|_| unexpected())?),
        audit: AuditDisclosure::from_wire(audit),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::audit::AuditReason;
    use crate::testing::{AUDIT_RETENTION_DAYS, AutoGateway, FakeAuth, UNKNOWN_INVITE};
    use crate::{Config, Events, MemorySecretStore, Platform};

    /// The fakes, with audit on when asked, before any client connects.
    async fn fakes(audit: bool) -> (FakeAuth, AutoGateway) {
        let auth = FakeAuth::start().await;
        let gateway = AutoGateway::start(auth.identity.clone()).await;
        if audit {
            gateway.audit_on();
        }
        (auth, gateway)
    }

    /// A client of the fakes, signed in and connected: one device of their user.
    async fn device(auth: &FakeAuth, gateway: &AutoGateway) -> (Client, Events) {
        let config = Config {
            request_timeout: Duration::from_secs(5),
            ..Config::new(&auth.url, &gateway.url, ":memory:")
        };
        let (client, events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
        client
            .sign_in("a@example.com", "password", "phone", Platform::Ios)
            .await
            .unwrap();
        client.connect().unwrap();
        client
            .wait_connected(Duration::from_secs(10))
            .await
            .unwrap();
        (client, events)
    }

    fn recorded(self_opted_out: bool) -> AuditDisclosure {
        AuditDisclosure {
            recorded: true,
            retention_days: AUDIT_RETENTION_DAYS,
            reason: AuditReason::MemberAudited,
            self_opted_out,
        }
    }

    const STATUS: AuditSelf = AuditSelf {
        enabled: true,
        opt_out_available: true,
        opted_out: false,
    };

    async fn status_event(events: &mut Events) -> Option<AuditSelf> {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.next())
                .await
                .expect("an event within 10 s")
                .expect("the client is open");
            if let Event::AuditStatusChanged(status) = event {
                return status;
            }
        }
    }

    #[tokio::test]
    async fn the_status_comes_with_ready_and_follows_the_opt_out() {
        let (auth, gateway) = fakes(true).await;
        let (client, mut events) = device(&auth, &gateway).await;
        assert_eq!(client.audit_status().unwrap(), Some(STATUS));
        assert_eq!(status_event(&mut events).await, Some(STATUS));
        let opted_out = AuditSelf {
            opted_out: true,
            ..STATUS
        };
        assert_eq!(client.set_audit_opt_out(true).await.unwrap(), opted_out);
        assert_eq!(client.audit_status().unwrap(), Some(opted_out));
        assert_eq!(status_event(&mut events).await, Some(opted_out));
        let opened = client.open_direct(UserId::new()).await.unwrap();
        assert_eq!(opened.audit, Some(recorded(true)), "recorded all the same");
    }

    #[tokio::test]
    async fn a_refresh_learns_an_opt_out_made_on_another_device() {
        let (auth, gateway) = fakes(true).await;
        let (first, _first_events) = device(&auth, &gateway).await;
        let (second, mut second_events) = device(&auth, &gateway).await;
        assert_eq!(status_event(&mut second_events).await, Some(STATUS));
        first.set_audit_opt_out(true).await.unwrap();
        assert_eq!(
            second.audit_status().unwrap(),
            Some(STATUS),
            "the cache is stale"
        );
        let refreshed = second.refresh_audit_status().await.unwrap();
        let opted_out = AuditSelf {
            opted_out: true,
            ..STATUS
        };
        assert_eq!(refreshed, Some(opted_out));
        assert_eq!(second.audit_status().unwrap(), Some(opted_out));
        assert_eq!(status_event(&mut second_events).await, Some(opted_out));
    }

    #[tokio::test]
    async fn a_redeem_confirms_the_notice_it_was_shown() {
        let (auth, gateway) = fakes(true).await;
        let (client, _events) = device(&auth, &gateway).await;
        let preview = client.preview_invite("ABCDEFGHJK").await.unwrap();
        assert_eq!(preview.audit, Some(recorded(false)));
        assert!(
            client.contacts().unwrap().is_empty(),
            "a preview changes nothing"
        );
        let other = client.preview_invite("ZYXWVUTSRQ").await.unwrap();
        assert_ne!(other.user_id, preview.user_id, "each code has its creator");

        let changed = client.redeem_invite_with("ABCDEFGHJK", Some(false)).await;
        let Err(error) = changed else {
            panic!("redeemed against a stale notice");
        };
        assert_eq!(error.code(), "audit_notice_changed");
        assert!(!error.is_retryable());
        assert_eq!(error.audit_notice(), Some(&recorded(false)));
        assert!(client.contacts().unwrap().is_empty());

        let redeemed = client.redeem_invite_with("ABCDEFGHJK", Some(true)).await;
        assert_eq!(redeemed.unwrap(), preview);
        let contact = Contact {
            audit: Some(recorded(false)),
            ..Contact::new(preview.user_id, ContactState::Accepted)
        };
        assert_eq!(client.contacts().unwrap(), [contact]);
        let again = client.redeem_invite("ABCDEFGHJK").await.unwrap();
        assert_eq!(again, preview.user_id);
    }

    #[tokio::test]
    async fn with_audit_off_nothing_carries_a_notice() {
        let (auth, gateway) = fakes(false).await;
        let (client, _events) = device(&auth, &gateway).await;
        assert_eq!(client.audit_status().unwrap(), None);
        assert_eq!(client.refresh_audit_status().await.unwrap(), None);
        let refused = client.set_audit_opt_out(true).await.unwrap_err();
        assert_eq!(refused.code(), "not_available");
        assert_eq!(client.open_direct(UserId::new()).await.unwrap().audit, None);
        let preview = client.preview_invite("ABCDEFGHJK").await.unwrap();
        assert_eq!(preview.audit, None);
        let redeemed = client.redeem_invite_with("ABCDEFGHJK", Some(true)).await;
        assert_eq!(
            redeemed.unwrap().audit,
            None,
            "not checked while audit is off"
        );
    }

    #[tokio::test]
    async fn an_unknown_invite_is_refused_before_and_at_the_redeem() {
        let (auth, gateway) = fakes(true).await;
        let (client, _events) = device(&auth, &gateway).await;
        let preview = client.preview_invite(UNKNOWN_INVITE).await.unwrap_err();
        assert_eq!(preview.code(), "invite_not_found");
        assert_eq!(preview.audit_notice(), None);
        let redeemed = client.redeem_invite_with(UNKNOWN_INVITE, Some(true)).await;
        assert_eq!(redeemed.unwrap_err().code(), "invite_not_found");
    }
}
