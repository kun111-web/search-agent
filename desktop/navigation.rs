//! Shared URL validation and address bar semantics.
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

pub fn valid_address(raw: &str) -> bool {
    raw.len() <= 32768
        && !raw.chars().any(char::is_control)
        && Url::parse(raw).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

pub fn normalize(input: &str) -> Option<String> {
    static HOST_PORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[\w-]+(?:\.[\w-]+)*|\[[0-9a-fA-F:]+\]):\d+(?:[/?#]|$)").unwrap()
    });
    static SCHEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());
    static WEB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:localhost|[\w-]+(?:\.[\w-]+)+|\[[0-9a-f:]+\])(?:[:/?#]|$)").unwrap()
    });
    let s = input.trim();
    if s.is_empty() || s.len() > 32768 || s.chars().any(char::is_control) {
        return None;
    }
    let port = HOST_PORT.is_match(s);
    if !port && SCHEME.is_match(s) {
        return valid_address(s)
            .then(|| Url::parse(s).ok().map(|u| u.to_string()))
            .flatten();
    }
    if port || WEB.is_match(s) {
        let mut url = Url::parse(&format!("https://{s}")).ok()?;
        let private = match url.host()? {
            url::Host::Ipv4(h) => h.is_private() || h.is_loopback() || h.is_unspecified(),
            url::Host::Ipv6(h) => h.is_loopback() || h.is_unique_local(),
            url::Host::Domain(s) => s == "localhost",
        };
        if private {
            url.set_scheme("http").ok()?;
        }
        return valid_address(url.as_str()).then(|| url.to_string());
    }
    let encoded: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
    Some(format!(
        "https://www.bing.com/search?q={}",
        encoded.replace('+', "%20")
    ))
}

pub fn same_page(a: &str, b: &str) -> bool {
    if let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) {
        a.origin() == b.origin() && a.path() == b.path()
    } else {
        a == b
    }
}

pub fn blob_allowed(blob: &str, source: &str) -> bool {
    blob.starts_with("blob:")
        && valid_address(source)
        && Url::parse(blob)
            .ok()
            .zip(Url::parse(source).ok())
            .is_some_and(|(a, b)| a.origin() == b.origin())
}
