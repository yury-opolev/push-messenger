//! The full keys of a store's objects in its bucket. A store under a prefix names its objects
//! relative to it, as `object_store` does: the prefix as parsed, then the name.

use object_store::path::Path;

use super::SinkError;

/// The prefix of a store in its bucket, without slashes at its ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix(String);

impl Prefix {
    /// The prefix of a store, the path of its URL. It is parsed as push-blob parses it, so its
    /// escapes stay part of the key.
    pub fn parse(prefix: &str) -> Result<Prefix, SinkError> {
        let parsed = Path::parse(prefix.trim_matches('/'))
            .map_err(|_| SinkError::Open("the archive's prefix is not valid".into()))?;
        Ok(Prefix(parsed.to_string()))
    }

    /// The full key of `name`, as `object_store` writes it under the prefix: the prefix as
    /// parsed, then the name as the store names it. A trailing `/` of a name stays.
    pub fn key(&self, name: &str) -> String {
        let relative = Path::from(name);
        let mut key = match self.0.is_empty() {
            true => relative.to_string(),
            false => format!("{}/{relative}", self.0),
        };
        if name.ends_with('/') {
            key.push('/');
        }
        key
    }

    /// The name in the store of a full key. `None` for a key outside the prefix.
    pub fn name_of(&self, key: &str) -> Option<String> {
        match self.0.is_empty() {
            true => Some(key.to_string()),
            false => key
                .strip_prefix(&self.0)
                .and_then(|rest| rest.strip_prefix('/'))
                .map(str::to_string),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_the_parsed_prefix_and_the_name() {
        let prefix = Prefix::parse("/arch ive/").unwrap();

        assert_eq!(prefix.key("days/a"), "arch ive/days/a");
        assert_eq!(prefix.key("days/"), "arch ive/days/");
        assert_eq!(prefix.name_of("arch ive/days/a").as_deref(), Some("days/a"));
        assert_eq!(prefix.name_of("archived/x"), None);
        let empty = Prefix::parse("").unwrap();
        assert_eq!(empty.key("days/a"), "days/a");
        assert_eq!(empty.name_of("days/a").as_deref(), Some("days/a"));
        assert!(matches!(Prefix::parse("a//b"), Err(SinkError::Open(_))));
    }
}
