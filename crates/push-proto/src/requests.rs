//! Shorthands for request bodies.

use crate::v1::RedeemInvite;

impl RedeemInvite {
    /// A redeem of `code` that confirms no audit notice, as clients from before the notice
    /// send it.
    pub fn of(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            confirmed_recorded: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_redeem_confirms_nothing() {
        let redeem = RedeemInvite::of("ABCDEFGHJK");
        assert_eq!(
            (redeem.code.as_str(), redeem.confirmed_recorded),
            ("ABCDEFGHJK", None)
        );
    }
}
