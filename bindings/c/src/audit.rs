//! Audit disclosure (docs/audit-trail.md): the user's own status and opt-out, an invite's
//! notice before and after the redeem, and the notice an error carries.

use std::ffi::{CString, c_char};
use std::ptr;

use push_sdk::SdkError;
use push_sdk_ffi::json;
use serde_json::Value;

use crate::{PushClient, PushError, guard, handle, place, put_json, shield, text, wait};

/// `redeem_invite_with`: no notice confirmed.
pub const PUSH_CONFIRMED_NONE: i32 = -1;

/// The `audit` of an error's JSON, kept for `push_error_audit_json`.
pub(crate) fn notice_json(shown: &Value) -> Option<CString> {
    let audit = &shown["audit"];
    audit
        .is_object()
        .then(|| CString::new(audit.to_string()).unwrap_or_default())
}

/// `audit_notice_changed`: the current audit notice as JSON
/// `{recorded, retentionDays, reason, selfOptedOut}`, valid until `push_error_free`. NULL
/// for any other error and for a NULL error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_error_audit_json(error: *const PushError) -> *const c_char {
    shield(ptr::null(), || {
        unsafe { error.as_ref() }
            .and_then(|error| error.audit.as_ref())
            .map_or(ptr::null(), |audit| audit.as_ptr())
    })
}

/// The user's own audit status from the last connection or opt-out, as JSON
/// `{enabled, optOutAvailable, optedOut}`, or `null` while audit is off. Local data only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_audit_status(
    client: *const PushClient,
    status_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(status_json, "status_json")?;
        let this = unsafe { handle(client) }?;
        put_json(
            out,
            &json::optional_audit_self(this.client.audit_status()?.as_ref()),
        );
        Ok(())
    })
}

/// Asks the server for the user's own audit status and keeps it; `*status_json` gets it,
/// or `null` while audit is off. An opt-out on another device reaches an account without
/// conversations only this way.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_refresh_audit_status(
    client: *const PushClient,
    status_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(status_json, "status_json")?;
        let this = unsafe { handle(client) }?;
        put_json(
            out,
            &json::optional_audit_self(wait(this.client.refresh_audit_status())?.as_ref()),
        );
        Ok(())
    })
}

/// Opts the user out of the audit trail, or back in; `*status_json` gets the status now.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_set_audit_opt_out(
    client: *const PushClient,
    opted_out: bool,
    status_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(status_json, "status_json")?;
        let this = unsafe { handle(client) }?;
        let status = wait(this.client.set_audit_opt_out(opted_out))?;
        put_json(out, &json::audit_self(&status));
        Ok(())
    })
}

/// Shows what redeeming an invite would do and changes nothing; `*notice_json` gets
/// `{userId, audit}`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_preview_invite(
    client: *const PushClient,
    code: *const c_char,
    notice_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(notice_json, "notice_json")?;
        let this = unsafe { handle(client) }?;
        let code = unsafe { text(code, "code") }?;
        let notice = wait(this.client.preview_invite(code))?;
        put_json(out, &json::invite_notice(&notice));
        Ok(())
    })
}

/// Redeems an invite, confirming the notice the user was shown: `confirmed_recorded` is 1
/// (recorded), 0 (not recorded) or `PUSH_CONFIRMED_NONE`. `*notice_json` gets
/// `{userId, audit}`. A changed notice fails with `audit_notice_changed`, and
/// `push_error_audit_json` gives the current one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_redeem_invite_with(
    client: *const PushClient,
    code: *const c_char,
    confirmed_recorded: i32,
    notice_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(notice_json, "notice_json")?;
        let this = unsafe { handle(client) }?;
        let code = unsafe { text(code, "code") }?;
        let confirmed = confirmation(confirmed_recorded)?;
        let notice = wait(this.client.redeem_invite_with(code, confirmed))?;
        put_json(out, &json::invite_notice(&notice));
        Ok(())
    })
}

fn confirmation(confirmed_recorded: i32) -> Result<Option<bool>, SdkError> {
    match confirmed_recorded {
        PUSH_CONFIRMED_NONE => Ok(None),
        0 => Ok(Some(false)),
        1 => Ok(Some(true)),
        _ => Err(SdkError::Invalid(
            "confirmed_recorded is 1, 0 or PUSH_CONFIRMED_NONE".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{code, memory_store, open, servers, sign_in};

    #[test]
    fn a_confirmation_is_one_zero_or_none() {
        assert_eq!(confirmation(PUSH_CONFIRMED_NONE), Ok(None));
        assert_eq!(confirmation(0), Ok(Some(false)));
        assert_eq!(confirmation(1), Ok(Some(true)));
        assert_eq!(confirmation(2).unwrap_err().code(), "invalid");
    }

    #[test]
    fn only_a_changed_notice_keeps_its_audit() {
        let shown =
            serde_json::json!({"code": "audit_notice_changed", "audit": {"recorded": true}});
        let kept = notice_json(&shown).unwrap();
        assert_eq!(kept.to_str().unwrap(), r#"{"recorded":true}"#);
        assert_eq!(notice_json(&serde_json::json!({"audit": null})), None);
        assert!(unsafe { push_error_audit_json(ptr::null()) }.is_null());
    }

    /// Runs a call that puts JSON in its place: the JSON, or the error's code and notice.
    fn answer(
        call: impl FnOnce(*mut *mut c_char, *mut *mut PushError) -> i32,
    ) -> Result<Value, (String, Option<Value>)> {
        let (mut out, mut error) = (ptr::null_mut(), ptr::null_mut());
        if call(&mut out, &mut error) == crate::PUSH_OK {
            let text = unsafe { std::ffi::CStr::from_ptr(out) }.to_str().unwrap();
            let value = serde_json::from_str(text).unwrap();
            unsafe { crate::push_string_free(out) };
            return Ok(value);
        }
        assert!(out.is_null());
        let notice = unsafe { push_error_audit_json(error).as_ref() }
            .map(|audit| unsafe { std::ffi::CStr::from_ptr(audit) })
            .map(|audit| serde_json::from_str(audit.to_str().unwrap()).unwrap());
        Err((code(error), notice))
    }

    #[test]
    fn the_status_opt_out_preview_and_redeem_answer_json() {
        let servers = servers();
        servers.gateway.audit_on();
        let client = open(&servers, memory_store());
        sign_in(client);
        let connected = unsafe { crate::push_client_connect(client, ptr::null_mut()) };
        assert_eq!(connected, crate::PUSH_OK);
        let opted =
            answer(|out, error| unsafe { push_client_set_audit_opt_out(client, true, out, error) });
        assert_eq!(opted.unwrap()["optedOut"], true);
        let status = answer(|out, error| unsafe { push_client_audit_status(client, out, error) });
        assert_eq!(status.unwrap()["optOutAvailable"], true);
        let refreshed =
            answer(|out, error| unsafe { push_client_refresh_audit_status(client, out, error) });
        assert_eq!(refreshed.unwrap()["optedOut"], true);
        let code = c"ABCDEFGHJK".as_ptr();
        let preview =
            answer(|out, error| unsafe { push_client_preview_invite(client, code, out, error) });
        assert_eq!(preview.unwrap()["audit"]["selfOptedOut"], true);
        let redeem = |confirmed| {
            answer(|out, error| unsafe {
                push_client_redeem_invite_with(client, code, confirmed, out, error)
            })
        };
        let (changed, notice) = redeem(0).unwrap_err();
        assert_eq!(changed, "audit_notice_changed");
        assert_eq!(notice.unwrap()["recorded"], true);
        assert_eq!(redeem(2).unwrap_err(), ("invalid".to_owned(), None));
        assert!(redeem(PUSH_CONFIRMED_NONE).unwrap()["userId"].is_string());
        unsafe { crate::push_client_destroy(client) };
    }

    #[test]
    fn with_audit_off_the_status_and_notices_are_null() {
        let servers = servers();
        let client = open(&servers, memory_store());
        sign_in(client);
        let connected = unsafe { crate::push_client_connect(client, ptr::null_mut()) };
        assert_eq!(connected, crate::PUSH_OK);
        let refreshed =
            answer(|out, error| unsafe { push_client_refresh_audit_status(client, out, error) });
        assert_eq!(refreshed.unwrap(), Value::Null);
        let status = answer(|out, error| unsafe { push_client_audit_status(client, out, error) });
        assert_eq!(status.unwrap(), Value::Null);
        let opted =
            answer(|out, error| unsafe { push_client_set_audit_opt_out(client, true, out, error) });
        assert_eq!(opted.unwrap_err(), ("not_available".to_owned(), None));
        let code = c"ABCDEFGHJK".as_ptr();
        let preview =
            answer(|out, error| unsafe { push_client_preview_invite(client, code, out, error) });
        assert_eq!(preview.unwrap()["audit"], Value::Null);
        unsafe { crate::push_client_destroy(client) };
    }
}
