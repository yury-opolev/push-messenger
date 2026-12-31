//! The limits for an email address. The database compares addresses without regard to case, by
//! the rules of its own locale. It also makes the form that is counted, so each address has one
//! count.

use std::net::IpAddr;

use super::{Action, Limits, Scope};
use crate::Auth;
use crate::error::AuthError;
use crate::rules;

impl Limits {
    /// [`Limits::check`] for an email address as the client sent it. The IP is counted first, so
    /// a flood from one address does not reach the database.
    pub(crate) async fn check_address(
        &self,
        action: Action,
        ip: Option<IpAddr>,
        (auth, address): (&Auth, &str),
    ) -> Result<(), AuthError> {
        let is_for_ip = |(scope, _): &&_| *scope == Scope::Ip;
        let (of_ip, of_account): (Vec<_>, Vec<_>) = action.limits().iter().partition(is_for_ip);
        self.count(action, &of_ip, (ip, None)).await?;
        let account = auth.compared_address(address).await?;
        self.count(action, &of_account, (ip, account)).await
    }
}

impl Auth {
    /// The address in the form in which `citext` compares it: `lower` in the locale of the
    /// database, after the same rules as before each lookup. It reads no account, so neither the
    /// answer nor its time says whether there is one. `None` for a text that is no address.
    async fn compared_address(&self, address: &str) -> Result<Option<String>, AuthError> {
        let Ok(address) = rules::email(address) else {
            return Ok(None);
        };
        let compared = sqlx::query_scalar("SELECT lower($1::text)")
            .bind(address)
            .fetch_one(&self.pool)
            .await?;
        Ok(Some(compared))
    }
}
