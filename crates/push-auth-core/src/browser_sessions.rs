//! Browser sessions (docs/browser-sessions.md): a device of the platform `web` may keep its
//! refresh token in a cookie that scripts cannot read. Such a session ends after a time
//! without use, and at the latest a fixed time after the sign-in. The routes are in
//! `session_routes`.

use crate::error::AuthError;
use crate::identity::AGENT_PROVIDERS;
use crate::rules::{Invalid, Platform};
use crate::service::{Auth, unix_now};
use crate::tokens::REFRESH_TOKEN_TTL;

/// The most hours without use that may be set: 90 days.
pub const MAX_IDLE_HOURS: u32 = 2160;
/// The most hours after the sign-in that may be set: 365 days.
pub const MAX_LONGEST_HOURS: u32 = 8760;

const HOUR: i64 = 3600;

/// How long browser sessions last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserSessions {
    idle_seconds: i64,
    longest_seconds: i64,
}

impl BrowserSessions {
    /// Sessions that end `idle_hours` after their last renewal, and `longest_hours` after the
    /// sign-in at the latest. The error says what to change.
    pub fn new(idle_hours: u32, longest_hours: u32) -> Result<Self, String> {
        if !(1..=MAX_IDLE_HOURS).contains(&idle_hours) {
            return Err(format!("the idle time must be 1 to {MAX_IDLE_HOURS} hours"));
        }
        if !(idle_hours..=MAX_LONGEST_HOURS).contains(&longest_hours) {
            return Err(format!(
                "the longest time must be at least the idle time and at most \
                 {MAX_LONGEST_HOURS} hours"
            ));
        }
        Ok(Self {
            idle_seconds: i64::from(idle_hours) * HOUR,
            longest_seconds: i64::from(longest_hours) * HOUR,
        })
    }

    /// The end of a session that is used now.
    fn end(self, signed_in_at: i64) -> i64 {
        (unix_now() + self.idle_seconds).min(signed_in_at + self.longest_seconds)
    }
}

/// Where a device keeps its refresh token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionKind {
    /// The app keeps it: the answers carry it as JSON.
    Ordinary,
    /// The browser keeps it in a cookie.
    Cookie,
}

impl SessionKind {
    /// Refuses a cookie session for a device that is no browser.
    pub(crate) fn check_platform(self, platform: &str) -> Result<(), AuthError> {
        if self == Self::Cookie && platform != Platform::Web.as_str() {
            return Err(AuthError::Invalid(Invalid {
                field: "session",
                reason: "cookie is only for devices with the platform web",
            }));
        }
        Ok(())
    }
}

/// The refusal of a cookie session for an agent. Its provider says how long an agent stays
/// signed in, and an agent has no browser.
pub(crate) fn not_for_agents() -> AuthError {
    AuthError::Invalid(Invalid {
        field: "session",
        reason: "cookie is only for people, not for agents",
    })
}

/// When the session of a device ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionTimes {
    /// The end now, in seconds since the Unix epoch; `None` for a password device.
    pub ends_at: Option<i64>,
    /// Only for a cookie session: when the person signed in.
    pub cookie_signed_in_at: Option<i64>,
}

impl SessionTimes {
    pub(crate) fn kind(self) -> SessionKind {
        match self.cookie_signed_in_at {
            Some(_) => SessionKind::Cookie,
            None => SessionKind::Ordinary,
        }
    }

    /// How long a refresh token given now lives. It never outlives the session (spec D8).
    /// The usual limit of 30 days is not for a cookie session: its idle time takes that place.
    pub(crate) fn refresh_seconds(self) -> i64 {
        let usual = REFRESH_TOKEN_TTL.as_secs() as i64;
        let most = match self.kind() {
            SessionKind::Ordinary => usual,
            SessionKind::Cookie => i64::MAX,
        };
        self.ends_at
            .map_or(usual, |end| (end - unix_now()).clamp(0, most))
    }
}

impl Auth {
    /// The service offering browser sessions, or none (the default).
    pub fn with_browser_sessions(mut self, sessions: Option<BrowserSessions>) -> Self {
        self.browser_sessions = sessions;
        self
    }

    pub(crate) fn offers_browser_sessions(&self) -> bool {
        self.browser_sessions.is_some()
    }

    fn browser_sessions(&self) -> Result<BrowserSessions, AuthError> {
        self.browser_sessions
            .ok_or(AuthError::BrowserSessionsDisabled)
    }

    /// [`Auth::asked_session`] for a sign-in through `provider`. An agent is refused here
    /// already, so that its enrollment code stays good.
    pub(crate) fn asked_session_of(
        &self,
        provider: &str,
        asked: Option<&str>,
    ) -> Result<SessionKind, AuthError> {
        let kind = self.asked_session(asked)?;
        if kind == SessionKind::Cookie && AGENT_PROVIDERS.contains(&provider) {
            return Err(not_for_agents());
        }
        Ok(kind)
    }

    /// The kind that the field `session` of a sign-in asks for. A handler asks this first, so
    /// a refusal changes nothing.
    pub(crate) fn asked_session(&self, asked: Option<&str>) -> Result<SessionKind, AuthError> {
        match asked {
            None => Ok(SessionKind::Ordinary),
            Some("cookie") => self.browser_sessions().map(|_| SessionKind::Cookie),
            Some(_) => Err(AuthError::Invalid(Invalid {
                field: "session",
                reason: "use cookie, or leave it out",
            })),
        }
    }

    /// The times of a session that starts with a sign-in at `signed_in_at`. `ordinary_end` is
    /// its end if it is no cookie session.
    pub(crate) fn new_session(
        &self,
        kind: SessionKind,
        signed_in_at: i64,
        ordinary_end: Option<i64>,
    ) -> Result<SessionTimes, AuthError> {
        Ok(match kind {
            SessionKind::Ordinary => SessionTimes {
                ends_at: ordinary_end,
                cookie_signed_in_at: None,
            },
            SessionKind::Cookie => SessionTimes {
                ends_at: Some(self.browser_sessions()?.end(signed_in_at)),
                cookie_signed_in_at: Some(signed_in_at),
            },
        })
    }

    /// The times of the same session once it is renewed now. The settings of today count, so
    /// a shorter longest time also ends sessions that began before.
    pub(crate) fn renewed_session(&self, times: SessionTimes) -> Result<SessionTimes, AuthError> {
        let Some(signed_in_at) = times.cookie_signed_in_at else {
            return Ok(times);
        };
        let times = self.new_session(SessionKind::Cookie, signed_in_at, None)?;
        if times.ends_at.is_some_and(|end| end <= unix_now()) {
            return Err(AuthError::SessionExpired);
        }
        Ok(times)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_of_the_times_are_kept() {
        for (idle, longest) in [(1, 1), (720, 8760), (2160, 2160), (2160, 8760)] {
            assert!(
                BrowserSessions::new(idle, longest).is_ok(),
                "{idle} {longest}"
            );
        }
        for (idle, longest) in [(0, 8760), (2161, 8760), (720, 719), (720, 8761), (1, 0)] {
            assert!(
                BrowserSessions::new(idle, longest).is_err(),
                "{idle} {longest}"
            );
        }
    }

    #[test]
    fn the_end_is_the_earlier_of_idle_and_longest() {
        let sessions = BrowserSessions::new(2, 10).unwrap();
        let now = unix_now();
        assert!((now + 2 * HOUR..=now + 2 * HOUR + 5).contains(&sessions.end(now)));
        assert_eq!(sessions.end(now - 9 * HOUR), now + HOUR);
    }

    #[test]
    fn only_a_cookie_session_outlives_the_usual_30_days() {
        let mut times = SessionTimes {
            ends_at: Some(unix_now() + 60 * 24 * HOUR),
            cookie_signed_in_at: None,
        };
        assert_eq!(times.refresh_seconds(), 30 * 24 * HOUR);
        times.cookie_signed_in_at = Some(unix_now());
        assert!(times.refresh_seconds() > 59 * 24 * HOUR);
        times.ends_at = Some(unix_now() - 1);
        assert_eq!(times.refresh_seconds(), 0);
    }
}
