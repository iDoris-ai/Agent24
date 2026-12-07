//! Loopback endpoint validation.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint(url::Url);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid loopback endpoint")]
pub(crate) struct InvalidEndpoint;

impl Endpoint {
    /// Accept an HTTP(S) origin with a literal loopback IP, never a DNS name.
    pub fn parse(input: &str) -> Result<Self, InvalidEndpoint> {
        let url = url::Url::parse(input).map_err(|_| InvalidEndpoint)?;
        // Check the original suffix too: URL parsing normalizes dot paths and
        // empty userinfo, which must not turn invalid input into a valid origin.
        let authority = input.split_once("://").ok_or(InvalidEndpoint)?.1;
        let suffix = authority.find(['/', '?', '#']).map(|i| &authority[i..]);
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !matches!(url.scheme(), "http" | "https")
            || !loopback
            || input
                .contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\' || c == '@')
            || !matches!(suffix, None | Some("/"))
            || url.port_or_known_default() == Some(0)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(InvalidEndpoint);
        }
        Ok(Self(url))
    }
}

#[cfg(test)]
mod tests;
