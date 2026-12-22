//! The archive object of an attachment copy: one JSON header line, then the encrypted bytes
//! exactly as the attachment store holds them. The header carries what opens them: the object's
//! envelope with its data key wrapped again for the trail, and the SHA-256 of the plain bytes.

use push_audit::Hash;
use push_blob::keys::Envelope;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::CopyError;

const VERSION: u32 = 1;

/// The first line of a copy object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyHeader {
    pub v: u32,
    pub attachment_id: Uuid,
    /// The SHA-256 of the plain bytes, as the record of the send holds it.
    pub sha256: Hash,
    /// The object's envelope. Its key is wrapped for the trail, not for attachments.
    pub envelope: Envelope,
}

impl CopyHeader {
    pub fn new(attachment_id: Uuid, sha256: Hash, envelope: Envelope) -> CopyHeader {
        CopyHeader {
            v: VERSION,
            attachment_id,
            sha256,
            envelope,
        }
    }
}

/// The header line and its newline. The encrypted bytes follow it in the object, appended by the
/// caller, so they are never held twice.
pub fn header_line(header: &CopyHeader) -> Result<Vec<u8>, CopyError> {
    let mut bytes = serde_json::to_vec(header).map_err(invalid)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The header and the encrypted bytes of a copy object.
pub fn decode(bytes: &[u8]) -> Result<(CopyHeader, &[u8]), CopyError> {
    let end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(|| CopyError::Invalid("a copy has no header line".into()))?;
    let header: CopyHeader = serde_json::from_slice(&bytes[..end]).map_err(invalid)?;
    if header.v != VERSION {
        return Err(CopyError::Invalid("a copy has another version".into()));
    }
    Ok((header, &bytes[end + 1..]))
}

fn invalid(error: serde_json::Error) -> CopyError {
    CopyError::Invalid(format!("a copy header: {error}"))
}

#[cfg(test)]
mod tests {
    use push_blob::keys::WrappedKey;

    use super::*;

    fn header() -> CopyHeader {
        let key = WrappedKey {
            key_id: "trail".into(),
            algorithm: "A256KW".into(),
            ciphertext: vec![1; 40],
        };
        let envelope = Envelope {
            format_version: 1,
            cipher: "c".into(),
            segment_bytes: 4,
            plaintext_bytes: 9,
            key,
        };
        CopyHeader::new(Uuid::nil(), Hash([7; 32]), envelope)
    }

    fn encode(ciphertext: &[u8]) -> Vec<u8> {
        let mut encoded = header_line(&header()).unwrap();
        encoded.extend_from_slice(ciphertext);
        encoded
    }

    #[test]
    fn a_copy_is_its_header_line_then_the_bytes_verbatim() {
        let encoded = encode(b"cipher\ntext");

        let (read, bytes) = decode(&encoded).unwrap();

        assert_eq!(read, header());
        assert_eq!(bytes, b"cipher\ntext");
    }

    #[test]
    fn a_copy_without_a_header_or_of_another_version_is_refused() {
        let encoded = encode(b"x");
        let other = String::from_utf8(encoded.clone())
            .unwrap()
            .replace("\"v\":1", "\"v\":2");

        for broken in [&b"no newline"[..], b"{}\nx", other.as_bytes()] {
            assert!(matches!(decode(broken), Err(CopyError::Invalid(_))));
        }
    }
}
