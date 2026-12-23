//! The address of a subscription. A user sends it, so nothing in it is trusted.

use std::fmt;

use reqwest::Url;

/// The longest address. Those of the known services are far shorter.
const MAX_ENDPOINT_BYTES: usize = 2048;

/// A push service that this server can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushService {
    Google,
    Apple,
    Microsoft,
    Mozilla,
}

/// The host names of a push service.
enum Hosts {
    /// This name only.
    Exactly(&'static str),
    /// Every name below this one, but not the name itself.
    Below(&'static str),
}

impl Hosts {
    /// `host` is in lower case. A dot at its end makes it another name, which is refused.
    fn contain(&self, host: &str) -> bool {
        match self {
            Self::Exactly(name) => host == *name,
            Self::Below(name) => host
                .strip_suffix(name)
                .and_then(|labels| labels.strip_suffix('.'))
                .is_some_and(|labels| labels.split('.').all(is_plain_label)),
        }
    }
}

/// Whether `label` is a part of a host name without letters from outside ASCII. Those would
/// show as `xn--`, and no push service uses them.
fn is_plain_label(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with("xn--")
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

impl PushService {
    /// Every push service there is.
    pub const ALL: [Self; 4] = [Self::Google, Self::Apple, Self::Microsoft, Self::Mozilla];
    /// How many there are.
    pub(crate) const COUNT: usize = Self::ALL.len();

    /// The push service with this [`name`](Self::name).
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|service| service.name() == name)
    }

    /// The name in the settings and in the log.
    pub fn name(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Apple => "apple",
            Self::Microsoft => "microsoft",
            Self::Mozilla => "mozilla",
        }
    }

    fn hosts(self) -> Hosts {
        match self {
            Self::Google => Hosts::Exactly("fcm.googleapis.com"),
            Self::Apple => Hosts::Below("push.apple.com"),
            Self::Microsoft => Hosts::Below("notify.windows.com"),
            Self::Mozilla => Hosts::Exactly("updates.push.services.mozilla.com"),
        }
    }
}

/// The push services that are switched on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Services(Vec<PushService>);

/// Those of the common browsers. Firefox uses Mozilla's, which has to be named.
impl Default for Services {
    fn default() -> Self {
        Self::new([
            PushService::Google,
            PushService::Apple,
            PushService::Microsoft,
        ])
    }
}

impl Services {
    pub fn new(services: impl IntoIterator<Item = PushService>) -> Self {
        Self(services.into_iter().collect())
    }

    fn with_host(&self, host: &str) -> Option<PushService> {
        self.0
            .iter()
            .copied()
            .find(|service| service.hosts().contain(host))
    }
}

/// Why an address was refused. It never repeats the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the address is too long")]
    TooLong,
    #[error("the address is not a URL")]
    NotAUrl,
    #[error("the address does not start with https")]
    NotHttps,
    #[error("the address holds a user name or a password")]
    UserInfo,
    #[error("the address names another port than 443")]
    Port,
    #[error("the address has a fragment")]
    Fragment,
    #[error("the host is not a push service that is switched on")]
    Host,
}

/// The address of one subscription at a known push service. Only [`Endpoint::parse`] makes one.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    url: Url,
    service: PushService,
}

impl Endpoint {
    /// Checks an address against the rules and the services that are switched on.
    pub fn parse(address: &str, services: &Services) -> Result<Self, Refused> {
        if address.len() > MAX_ENDPOINT_BYTES {
            return Err(Refused::TooLong);
        }
        // `Url::parse` drops spaces and turns a backslash into a slash. Nobody needs that here.
        if !address
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
        {
            return Err(Refused::NotAUrl);
        }
        let url = Url::parse(address).map_err(|_| Refused::NotAUrl)?;
        check_parts(&url)?;
        let service = url
            .host_str()
            .and_then(|host| services.with_host(host))
            .ok_or(Refused::Host)?;
        Ok(Self { url, service })
    }

    /// The address in its normal form. It is secret: who knows it can try to push to it.
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }

    pub fn service(&self) -> PushService {
        self.service
    }

    /// Whom a VAPID token for this address is made for: scheme and host.
    pub fn audience(&self) -> String {
        self.url.origin().ascii_serialization()
    }
}

/// Everything but the host.
fn check_parts(url: &Url) -> Result<(), Refused> {
    if url.as_str().len() > MAX_ENDPOINT_BYTES {
        return Err(Refused::TooLong);
    }
    if url.scheme() != "https" {
        return Err(Refused::NotHttps);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Refused::UserInfo);
    }
    // 443 is the usual port of https, so the normal form leaves it out.
    if url.port().is_some() {
        return Err(Refused::Port);
    }
    if url.fragment().is_some() {
        return Err(Refused::Fragment);
    }
    Ok(())
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Endpoint({})", self.service.name())
    }
}

#[cfg(test)]
mod tests;
