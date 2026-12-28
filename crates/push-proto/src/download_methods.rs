//! The forms in which a download may be asked for (docs/attachments.md): the gateway and
//! message-svc each take only these, and message-svc issues links only for these.

use std::str::FromStr;

/// The request header that carries the signature of a link in place of `sig` in its URL. A
/// credential, like `Authorization`: never logged.
pub const SIGNATURE_HEADER: &str = "x-attachment-signature";

/// The variable of both services that lists the forms.
pub const DOWNLOAD_METHODS_VARIABLE: &str = "PUSH_ATTACHMENT_DOWNLOAD_METHODS";

/// Which forms are on: all, unless a deployment lists fewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadMethods {
    /// `Authorization: Bearer <access token>`.
    pub token: bool,
    /// A link with its signature in [`SIGNATURE_HEADER`].
    pub header: bool,
    /// A link with its signature in the URL.
    pub query: bool,
}

impl Default for DownloadMethods {
    fn default() -> Self {
        Self {
            token: true,
            header: true,
            query: true,
        }
    }
}

impl DownloadMethods {
    /// Reads [`DOWNLOAD_METHODS_VARIABLE`] as it is set. An empty value is an empty list and
    /// is refused: it must not switch everything on.
    pub fn from_setting(value: Option<&str>) -> Result<Self, InvalidDownloadMethods> {
        value.map_or_else(|| Ok(Self::default()), str::parse)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("use one or more of token, header and query, with commas between them")]
pub struct InvalidDownloadMethods;

impl FromStr for DownloadMethods {
    type Err = InvalidDownloadMethods;

    /// `token,header,query`, or fewer of them, in any order.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut methods = Self {
            token: false,
            header: false,
            query: false,
        };
        for method in value.split(',') {
            match method.trim() {
                "token" => methods.token = true,
                "header" => methods.header = true,
                "query" => methods.query = true,
                _ => return Err(InvalidDownloadMethods),
            }
        }
        Ok(methods)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_is_on_unless_fewer_are_listed() {
        let read = |value| DownloadMethods::from_setting(value).unwrap();
        assert_eq!(read(None), DownloadMethods::default());
        assert_eq!(read(Some("query, header,token")), read(None));
        let only_header = DownloadMethods {
            token: false,
            header: true,
            query: false,
        };
        assert_eq!(read(Some("header")), only_header);
    }

    #[test]
    fn an_empty_or_unknown_list_is_refused() {
        for value in ["", " ", ",", "token,", "Token", "cookie", "token;query"] {
            let read = DownloadMethods::from_setting(Some(value));
            assert_eq!(read, Err(InvalidDownloadMethods), "{value:?}");
        }
    }
}
