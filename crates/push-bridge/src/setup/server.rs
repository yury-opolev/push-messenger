//! The real [`Enroller`]: the agent's key and the server.

use std::path::Path;

use async_trait::async_trait;
use push_sdk::SdkError;

use super::{Enroller, SetupDone, SetupProblem, failed};
use crate::agent_client::{SignInError, sign_in_once};
use crate::config::Config;
use crate::signer::key_exists;

/// Uses the key that the configuration names, and the server it names.
pub struct ServerEnroller;

#[async_trait]
impl Enroller for ServerEnroller {
    async fn has_key(&self, config: &Config, dir: &Path) -> Result<bool, SetupProblem> {
        key_exists(&config.key, dir).map_err(|_| SetupProblem::KeyFailed)
    }

    async fn enroll(
        &self,
        config: &Config,
        dir: &Path,
        code: &str,
    ) -> Result<SetupDone, SetupProblem> {
        signed_in(config, dir, Some(code)).await
    }

    async fn sign_in(&self, config: &Config, dir: &Path) -> Result<SetupDone, SetupProblem> {
        signed_in(config, dir, None).await
    }
}

async fn signed_in(
    config: &Config,
    dir: &Path,
    code: Option<&str>,
) -> Result<SetupDone, SetupProblem> {
    let agent = sign_in_once(config, dir, code)
        .await
        .map_err(|error| problem(&error))?;
    Ok(SetupDone {
        user_id: agent.account.user_id.to_string(),
        thumbprint: agent.thumbprint,
    })
}

/// What a failed sign-in means for the person who pasted the code.
fn problem(error: &SignInError) -> SetupProblem {
    match error {
        SignInError::Key(_) | SignInError::Server(SdkError::Signer(_)) => SetupProblem::KeyFailed,
        SignInError::Server(SdkError::Server { code, .. }) => refusal(code),
        // An answer that is no JSON counts as `Network` too.
        SignInError::Server(
            SdkError::Network(_) | SdkError::Timeout | SdkError::Offline | SdkError::Disconnected,
        ) => SetupProblem::Unreachable,
        SignInError::State(_) => failed("state.json could not be read"),
        SignInError::Client(_) | SignInError::Server(_) => {
            failed("the agent's client could not work")
        }
    }
}

/// What a refusal without a problem of its own means. The server's own words and an
/// unknown code are never shown: a bad server could put the one-time code there.
fn cause_of(code: &str) -> &'static str {
    match code {
        "token_invalid" => {
            "the server did not accept the key's signature: check this computer's clock and the server's address"
        }
        "enrollment_not_permitted" => "agents are switched off on this server",
        _ => "the server refused, for a reason that setup does not know",
    }
}

/// The cause of a redirect, which the SDK does not follow.
fn redirect_note(code: &str) -> Option<&'static str> {
    match code {
        "http_301" | "http_302" | "http_303" | "http_307" | "http_308" => {
            Some("the server sends to another address: use that address, with https, as the server")
        }
        _ => None,
    }
}

/// What the server's error code means.
fn refusal(code: &str) -> SetupProblem {
    match code {
        "enrollment_invalid" => SetupProblem::CodeRefused,
        "identity_in_use" => SetupProblem::KeyInUse,
        "rate_limited" | "http_429" => SetupProblem::RateLimited,
        "not_found" | "unavailable" => SetupProblem::Unreachable,
        // The SDK's `http_<status>`: an error without auth-svc's JSON.
        _ if code.starts_with("http_") => {
            if let Some(note) = redirect_note(code) {
                eprintln!("push-agent-bridge: {note}");
            }
            SetupProblem::Unreachable
        }
        _ => failed(cause_of(code)),
    }
}

#[cfg(test)]
mod tests {
    use push_sdk::testing::{BAD_ENROLLMENT_CODE, FakeAuth};

    use super::*;
    use crate::config::{CodaConfig, KeyConfig, KeyStorage};
    use crate::signer::SOFTWARE_KEY_FILE;
    use crate::state::{self, StateError};
    use crate::test_dir::TestDir;

    /// A configuration with a key file, so that a test makes no key in Windows.
    fn config(server: &str) -> Config {
        let json = serde_json::json!({
            "api_url": server,
            "key": KeyConfig {
                name: "push-messenger-agent-test".to_owned(),
                storage: KeyStorage::SoftwareFile,
            },
            "backend": "coda",
            "coda": CodaConfig { exe: "coda".into(), args: Vec::new() },
        });
        serde_json::from_value(json).unwrap()
    }

    fn refused(code: &str) -> SignInError {
        SignInError::Server(SdkError::Server {
            code: code.to_owned(),
            message: String::new(),
            retryable: false,
            retry_after_s: None,
            action_id: None,
        })
    }

    #[tokio::test]
    async fn a_new_key_is_enrolled_and_then_signs_in_alone() {
        let server = FakeAuth::start().await;
        let dir = TestDir::new();
        let config = config(&server.url);
        assert_eq!(ServerEnroller.has_key(&config, dir.path()).await, Ok(false));
        assert!(!dir.path().join(SOFTWARE_KEY_FILE).exists());

        let enrolled = ServerEnroller
            .enroll(&config, dir.path(), "GOODCODE")
            .await
            .unwrap();
        assert_eq!(enrolled.user_id, server.user.to_string());
        assert_eq!(enrolled.thumbprint.len(), 43);
        assert_eq!(ServerEnroller.has_key(&config, dir.path()).await, Ok(true));

        assert_eq!(
            ServerEnroller.sign_in(&config, dir.path()).await,
            Ok(enrolled)
        );
        let bodies = server.agent_key_bodies.lock().unwrap().clone();
        assert_eq!(bodies[0]["enrollment_code"], "GOODCODE");
        assert!(bodies[1].get("enrollment_code").is_none());
    }

    #[tokio::test]
    async fn a_refused_code_and_a_missing_key_are_told_apart() {
        let server = FakeAuth::start().await;
        let dir = TestDir::new();
        let config = config(&server.url);
        assert_eq!(
            ServerEnroller.sign_in(&config, dir.path()).await,
            Err(SetupProblem::KeyFailed)
        );
        assert_eq!(
            ServerEnroller
                .enroll(&config, dir.path(), BAD_ENROLLMENT_CODE)
                .await,
            Err(SetupProblem::CodeRefused)
        );
    }

    #[tokio::test]
    async fn a_broken_key_file_is_a_key_problem() {
        let dir = TestDir::new();
        std::fs::write(dir.path().join(SOFTWARE_KEY_FILE), "no key").unwrap();
        assert_eq!(
            ServerEnroller
                .has_key(&config("https://push.example.com"), dir.path())
                .await,
            Err(SetupProblem::KeyFailed)
        );
    }

    #[tokio::test]
    async fn a_server_that_is_not_there_is_unreachable() {
        // Bound and let go: nothing listens on this port.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let dir = TestDir::new();
        assert_eq!(
            ServerEnroller
                .enroll(&config(&format!("http://{address}")), dir.path(), "CODE")
                .await,
            Err(SetupProblem::Unreachable)
        );
    }

    #[test]
    fn a_failure_says_what_is_known_and_nothing_of_the_servers() {
        for (code, words) in [
            ("token_invalid", "clock"),
            ("enrollment_not_permitted", "switched off"),
            ("SECRET-CODE", "refused"),
        ] {
            assert!(cause_of(code).contains(words), "{code}");
            assert!(!cause_of(code).contains("SECRET-CODE"));
        }
    }

    #[test]
    fn a_redirect_is_named_and_nothing_else_is() {
        for status in [301, 302, 303, 307, 308] {
            let note = redirect_note(&format!("http_{status}")).unwrap();
            assert!(note.contains("another address"), "{status}");
        }
        for code in [
            "http_404",
            "http_502",
            "http_3",
            "http_3010",
            "not_found",
            "",
        ] {
            assert_eq!(redirect_note(code), None, "{code}");
        }
    }

    #[test]
    fn every_error_has_its_problem() {
        for (error, expected) in [
            (refused("enrollment_invalid"), SetupProblem::CodeRefused),
            (refused("identity_in_use"), SetupProblem::KeyInUse),
            // An answer that is no push-messenger answer has only its status.
            (refused("http_404"), SetupProblem::Unreachable),
            (refused("http_502"), SetupProblem::Unreachable),
            (refused("not_found"), SetupProblem::Unreachable),
            (refused("unavailable"), SetupProblem::Unreachable),
            (refused("rate_limited"), SetupProblem::RateLimited),
            // A proxy in front of the server answers without auth-svc's JSON.
            (refused("http_429"), SetupProblem::RateLimited),
            (refused("token_invalid"), SetupProblem::Failed),
            (
                SignInError::Server(SdkError::Network("x".to_owned())),
                SetupProblem::Unreachable,
            ),
            (
                SignInError::Server(SdkError::Timeout),
                SetupProblem::Unreachable,
            ),
            (
                SignInError::Server(SdkError::Signer("x".to_owned())),
                SetupProblem::KeyFailed,
            ),
            (SignInError::Server(SdkError::Closed), SetupProblem::Failed),
            (SignInError::Client(SdkError::Closed), SetupProblem::Failed),
            (
                SignInError::State(StateError::Read {
                    path: state::FILE_NAME.to_owned(),
                    message: "x".to_owned(),
                }),
                SetupProblem::Failed,
            ),
        ] {
            assert_eq!(problem(&error), expected, "{error:?}");
        }
    }
}
