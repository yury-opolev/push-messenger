//! What the tests of this module share.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The bytes of a base64url value as the RFCs print it, with spaces and line breaks.
pub(super) fn decode(printed: &str) -> Vec<u8> {
    let text: String = printed.split_whitespace().collect();
    URL_SAFE_NO_PAD.decode(text).unwrap()
}

/// [`decode`] for a value whose length is fixed.
pub(super) fn decode_array<const LENGTH: usize>(printed: &str) -> [u8; LENGTH] {
    decode(printed).try_into().unwrap()
}
