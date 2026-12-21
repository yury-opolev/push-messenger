//! Cloud key ids in their canonical form, so two ids of one key compare equal.
//!
//! A key can be named with or without a version, in any letter case, and through aliases.
//! push-audit accepts only full ids, which name the key itself: a Key Vault key URL, a KMS
//! key ARN, or a Cloud KMS key name. Aliases cannot be resolved without asking the provider.

/// The key that a full id names, without its version, or `None` for an id that is not full.
pub fn canonical_key(id: &str) -> Option<String> {
    let id = id.trim().trim_end_matches('/');
    azure(id).or_else(|| aws(id)).or_else(|| gcp(id))
}

/// `https://<vault>/keys/<name>[/<version>]`. Vault hosts and key names ignore case.
fn azure(id: &str) -> Option<String> {
    let rest = id.strip_prefix("https://")?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [host, "keys", name] | [host, "keys", name, _] if !host.is_empty() && !name.is_empty() => {
            Some(format!("azure:{}/keys/{}", host, name).to_ascii_lowercase())
        }
        _ => None,
    }
}

/// `arn:<partition>:kms:<region>:<account>:key/<key id>`. An alias ARN is not full.
fn aws(id: &str) -> Option<String> {
    let parts: Vec<&str> = id.split(':').collect();
    match parts.as_slice() {
        ["arn", partition, "kms", region, account, key]
            if [partition, region, account]
                .iter()
                .all(|part| !part.is_empty())
                && key.strip_prefix("key/").is_some_and(|key| !key.is_empty()) =>
        {
            Some(format!("aws:{}", id.to_ascii_lowercase()))
        }
        _ => None,
    }
}

/// `projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>[/cryptoKeyVersions/<v>]`.
fn gcp(id: &str) -> Option<String> {
    let parts: Vec<&str> = id.split('/').collect();
    let key = match parts.as_slice() {
        [
            "projects",
            _,
            "locations",
            _,
            "keyRings",
            _,
            "cryptoKeys",
            _,
        ] => &parts[..],
        [
            "projects",
            _,
            "locations",
            _,
            "keyRings",
            _,
            "cryptoKeys",
            _,
            "cryptoKeyVersions",
            _,
        ] => &parts[..8],
        _ => return None,
    };
    if key.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(format!("gcp:{}", key.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_of_one_key_share_a_canonical_form() {
        let same = [
            (
                "https://trail.vault.azure.net/keys/Audit",
                "https://TRAIL.vault.azure.net/keys/audit/0123abcd/",
            ),
            (
                "arn:aws:kms:eu-west-1:000000000000:key/AB12",
                " arn:aws:kms:eu-west-1:000000000000:key/ab12/ ",
            ),
            (
                "projects/p/locations/l/keyRings/r/cryptoKeys/k",
                "projects/p/locations/l/keyRings/r/cryptoKeys/k/cryptoKeyVersions/3",
            ),
        ];
        for (one, other) in same {
            assert_eq!(canonical_key(one).unwrap(), canonical_key(other).unwrap());
        }
        assert_ne!(
            canonical_key("https://v.vault.azure.net/keys/trail"),
            canonical_key("https://v.vault.azure.net/keys/trail-2")
        );
    }

    #[test]
    fn aliases_and_partial_ids_are_not_full_ids() {
        for id in [
            "alias/trail",
            "arn:aws:kms:eu-west-1:000000000000:alias/trail",
            "arn:aws:kms::000000000000:key/1234",
            "https://v.vault.azure.net/secrets/trail",
            "https:///keys/trail",
            "projects/p/locations/l/keyRings/r",
            "projects//locations/l/keyRings/r/cryptoKeys/k",
            "trail",
        ] {
            assert_eq!(canonical_key(id), None, "{id}");
        }
    }
}
