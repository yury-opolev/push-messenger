//! When a person was last signed out everywhere, and what that ends besides the devices. A
//! registration token names the sign-out that its sign-in knew, so a later one ends it whatever
//! the clocks say. A token of a provider has only its `iat` in whole seconds, by the provider's
//! clock: it must be later than the sign-out.

use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::AuthError;
use crate::identity::{AGENT_PROVIDERS, Principal, rejected};
use crate::service::unix_now;

/// Notes that the person is signed out everywhere now. The caller holds the lock of the account.
/// Each time is another one, also twice in one second.
pub(crate) async fn record_sign_out(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<(), AuthError> {
    sqlx::query(
        "UPDATE auth.user_account SET signed_out_at = greatest($2, signed_out_at + 1) \
         WHERE user_id = $1",
    )
    .bind(user_id)
    .bind(unix_now())
    .execute(connection)
    .await?;
    Ok(())
}

/// The last sign-out everywhere, in seconds since the Unix epoch; 0 when there was none. For the
/// agent of a session, that of its owner counts too: the later one. Every other agent has a
/// credential of its own, so only its own counts.
pub(crate) async fn last_sign_out(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<i64, AuthError> {
    let at: Option<i64> = sqlx::query_scalar(
        "SELECT greatest(a.signed_out_at, o.signed_out_at) FROM auth.user_account a \
         LEFT JOIN auth.session_agent s ON s.user_id = a.user_id \
         LEFT JOIN auth.user_account o ON s.user_id IS NOT NULL AND o.user_id = a.owner_user_id \
         WHERE a.user_id = $1",
    )
    .bind(user_id)
    .fetch_one(connection)
    .await?;
    Ok(at.unwrap_or(0))
}

/// Refuses the token of a person's provider that is not later than the last sign-out, which it
/// returns. The caller holds the lock of the account. The credential of an agent is not the
/// person's sign-in, so it is not checked.
pub(crate) async fn check_provider_token(
    connection: &mut PgConnection,
    principal: &Principal,
    user_id: Uuid,
) -> Result<i64, AuthError> {
    let signed_out_at = last_sign_out(connection, user_id).await?;
    if !AGENT_PROVIDERS.contains(&principal.provider.as_str()) {
        check_issued(principal.claims.get("iat"), signed_out_at)
            .map_err(|reason| rejected(&principal.provider, reason))?;
    }
    Ok(signed_out_at)
}

/// A token without a time is refused too, once there was a sign-out.
fn check_issued(iat: Option<&Value>, signed_out_at: i64) -> Result<(), &'static str> {
    if signed_out_at == 0 {
        return Ok(());
    }
    match iat.and_then(whole_seconds) {
        Some(issued) if issued > signed_out_at => Ok(()),
        Some(_) => Err("before_sign_out"),
        None => Err("no_issue_time"),
    }
}

/// A fraction is rounded down.
fn whole_seconds(time: &Value) -> Option<i64> {
    time.as_i64()
        .or_else(|| time.as_f64().map(|seconds| seconds.floor() as i64))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_token_must_be_later_than_the_sign_out_by_a_whole_second() {
        for (iat, expected) in [
            (json!(99), Err("before_sign_out")),
            (json!(100), Err("before_sign_out")),
            (json!(100.9), Err("before_sign_out")),
            (json!(-1), Err("before_sign_out")),
            (json!(101), Ok(())),
            (json!(101.0), Ok(())),
            (json!(u64::MAX), Ok(())),
            (json!("101"), Err("no_issue_time")),
            (Value::Null, Err("no_issue_time")),
        ] {
            assert_eq!(check_issued(Some(&iat), 100), expected, "{iat}");
            assert_eq!(check_issued(Some(&iat), 0), Ok(()), "{iat}");
        }
        assert_eq!(check_issued(None, 100), Err("no_issue_time"));
        assert_eq!(check_issued(None, 0), Ok(()));
    }
}
