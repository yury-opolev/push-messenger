use crate::ConnectionConfig;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Redirect {
    Scheme(String),
    Loopback(LoopbackRedirect),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopbackRedirect {
    pub host: String,
    pub path: String,
    pub port: u16,
}

pub(crate) fn raw_uri_path(value: &str) -> Option<&str> {
    let base = value.split(['?', '#']).next()?;
    let (_, rest) = base.split_once(':')?;
    Some(if let Some(authority) = rest.strip_prefix("//") {
        authority.find('/').map_or("", |n| &authority[n..])
    } else {
        rest
    })
}

pub(crate) fn valid_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.iter().enumerate().all(|(offset, byte)| {
        *byte != b'%'
            || (bytes.get(offset + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(offset + 2).is_some_and(u8::is_ascii_hexdigit))
    })
}

pub fn private_redirect(value: &str) -> Result<url::Url, String> {
    let uri = url::Url::parse(value).map_err(|_| "invalid private redirect URI")?;
    let scheme = uri.scheme();
    if [
        "ms-",
        "web+",
        "x-apple.",
        "com.apple.",
        "microsoft.",
        "vnd.",
    ]
    .iter()
    .any(|prefix| scheme.starts_with(prefix))
        || [
            "http",
            "https",
            "file",
            "javascript",
            "data",
            "mailto",
            "tel",
            "sms",
            "ftp",
            "ssh",
            "ws",
            "wss",
            "about",
            "blob",
            "shell",
            "search",
            "ms-settings",
            "com.apple",
            "com.microsoft",
            "com.google",
            "org.freedesktop",
            "smb",
            "afp",
            "nfs",
            "telnet",
            "news",
            "nntp",
            "sip",
            "sips",
            "callto",
            "facetime",
            "facetime-audio",
            "itms",
            "itmss",
            "itms-apps",
            "applenews",
            "applefeedback",
            "photos",
            "x-man-page",
            "apt",
            "snap",
            "magnet",
            "calculator",
            "microsoft-edge",
            "msteams",
            "vscode",
            "vscode-insiders",
        ]
        .contains(&scheme)
        || !(2..=128).contains(&scheme.len())
        || uri.query().is_some()
        || uri.fragment().is_some()
        || !uri.username().is_empty()
        || uri.password().is_some()
        || uri.port().is_some()
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.contains('\\')
        || !valid_percent_encoding(value)
        || raw_uri_path(value) != Some(uri.path())
        || value
            .split_once("://")
            .is_some_and(|(_, rest)| rest.split('/').next().unwrap_or("").contains('@'))
    {
        return Err("redirect requires an application-owned private scheme of 2-128 characters (not a drive letter), no credentials, port, query or fragment".into());
    }
    Ok(uri)
}

impl ConnectionConfig {
    pub fn private_redirect(&self) -> Option<&str> {
        match &self.redirect {
            Some(Redirect::Scheme(uri)) => Some(uri),
            _ => None,
        }
    }

    pub fn loopback_redirect(&self) -> Option<(&str, &str, u16)> {
        match &self.redirect {
            None => Some(("127.0.0.1", "/callback", self.redirect_port)),
            Some(Redirect::Loopback(r)) => Some((&r.host, &r.path, r.port)),
            _ => None,
        }
    }

    pub(crate) fn validate_redirect(&self) -> Result<(), String> {
        if let Some(uri) = self.private_redirect() {
            private_redirect(uri)?;
        }
        if let Some((host, path, _)) = self.loopback_redirect() {
            if !["127.0.0.1", "::1", "localhost"].contains(&host)
                || (!path.is_empty() && !path.starts_with('/'))
                || path.starts_with("//")
                || path.contains(['?', '#', '\\', '\0', '\r', '\n'])
                || !valid_percent_encoding(path)
            {
                return Err("loopback redirect requires localhost, 127.0.0.1 or ::1 and an absolute or empty path".into());
            }
            let uri = url::Url::parse(&format!("http://localhost{path}"))
                .map_err(|_| "invalid loopback path")?;
            if uri.path() != if path.is_empty() { "/" } else { path } {
                return Err("loopback path must not be normalized by URL parsing".into());
            }
        }
        Ok(())
    }
}

pub fn validate_configs(configs: &[ConnectionConfig]) -> Result<(), String> {
    if configs.len() > 32 {
        return Err("at most 32 tray connections".into());
    }
    let mut names = std::collections::BTreeSet::new();
    let mut schemes = std::collections::BTreeSet::new();
    for config in configs {
        config.validate()?;
        if !names.insert(&config.name) {
            return Err("duplicate connection name".into());
        }
        if let Some(uri) = config.private_redirect()
            && !schemes.insert(private_redirect(uri)?.scheme().to_owned())
        {
            return Err("private redirect schemes must be unique across connections".into());
        }
    }
    Ok(())
}
