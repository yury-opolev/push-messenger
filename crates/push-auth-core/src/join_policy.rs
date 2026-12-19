//! Who may join: anyone who can sign in, or only a person with an invitation.

use crate::error::AuthError;

/// Whether a new account needs an invitation (`PUSH_AUTH_JOIN_POLICY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JoinPolicy {
    /// Anyone who can sign in gets an account.
    #[default]
    Open,
    /// A new person needs an invitation.
    Invite,
}

impl JoinPolicy {
    /// The policy a setting names: missing or empty is `open`, then `open` or `invite`
    /// exactly.
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("" | "open") => Ok(Self::Open),
            Some("invite") => Ok(Self::Invite),
            Some(_) => Err("use open or invite".to_owned()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Invite => "invite",
        }
    }

    /// The code a new account must claim: `open` ignores any code; `invite` needs one.
    pub(crate) fn required_code(self, code: Option<&str>) -> Result<Option<&str>, AuthError> {
        match (self, code) {
            (Self::Open, _) => Ok(None),
            (Self::Invite, None) => Err(AuthError::InvitationRequired),
            (Self::Invite, Some(code)) => Ok(Some(code)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::JoinPolicy;
    use crate::error::AuthError;

    #[test]
    fn missing_and_empty_are_open() {
        assert_eq!(JoinPolicy::parse(None), Ok(JoinPolicy::Open));
        assert_eq!(JoinPolicy::parse(Some("")), Ok(JoinPolicy::Open));
        assert_eq!(JoinPolicy::default(), JoinPolicy::Open);
    }

    #[test]
    fn open_and_invite_parse() {
        assert_eq!(JoinPolicy::parse(Some("open")), Ok(JoinPolicy::Open));
        assert_eq!(JoinPolicy::parse(Some("invite")), Ok(JoinPolicy::Invite));
        assert_eq!(JoinPolicy::Open.as_str(), "open");
        assert_eq!(JoinPolicy::Invite.as_str(), "invite");
    }

    #[test]
    fn other_values_are_refused() {
        for bad in ["Invite", "closed", " invite"] {
            assert_eq!(
                JoinPolicy::parse(Some(bad)),
                Err("use open or invite".to_owned()),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn open_ignores_a_code() {
        assert_eq!(JoinPolicy::Open.required_code(None), Ok(None));
        assert_eq!(JoinPolicy::Open.required_code(Some("abc")), Ok(None));
    }

    #[test]
    fn invite_without_a_code_is_invitation_required() {
        assert_eq!(
            JoinPolicy::Invite.required_code(None),
            Err(AuthError::InvitationRequired)
        );
        assert_eq!(
            JoinPolicy::Invite.required_code(Some("abc")),
            Ok(Some("abc"))
        );
    }
}
