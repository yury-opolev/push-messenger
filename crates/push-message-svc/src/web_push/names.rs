//! Names made of hashes, for places where others can read them.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_domain::WhoKey;
use ring::{digest, hmac};
use uuid::Uuid;

use super::send::Topic;

/// How many bytes the id of a notification has.
pub(crate) const ID_BYTES: usize = 16;
/// Separates the hash of a topic from any other use of the key.
const TOPIC_DOMAIN: &[u8] = b"push-messenger:topic:v1\0";

/// What the push service sees of the notification `id` at the device that has `key`. Nobody
/// without the key can tell that the topics of two devices belong together.
pub(crate) fn topic(id: &[u8; ID_BYTES], key: &WhoKey) -> Topic {
    let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, &key.0));
    context.update(TOPIC_DOMAIN);
    context.update(id);
    Topic::from_hash(context.sign().as_ref())
}

/// A name for a counter in Redis about these two. It does not say who they are.
pub(crate) fn pair_name(one: Uuid, other: Uuid) -> String {
    let pair = [one.into_bytes(), other.into_bytes()].concat();
    let hash = digest::digest(&digest::SHA256, &pair);
    URL_SAFE_NO_PAD.encode(&hash.as_ref()[..16])
}
