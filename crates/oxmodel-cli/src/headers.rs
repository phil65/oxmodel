//! HTTP headers for fetching, which are secrets: they go to one place only and into no message.

use oxmodel::resolve_uri;
use ureq::http::{HeaderName, HeaderValue, Uri};

/// Whether URLs may be fetched, and with what. No `Debug`, as headers are secrets.
#[derive(Default)]
pub struct Fetch {
    pub(crate) wanted: bool,
    headers: Vec<(HeaderName, HeaderValue)>,
    /// The only place that gets the headers.
    origin: Option<Origin>,
}

impl From<bool> for Fetch {
    fn from(wanted: bool) -> Self {
        Self {
            wanted,
            ..Self::default()
        }
    }
}

impl Fetch {
    /// Fetch URLs, and send headers (name and value) to the scheme, host and port of `location`:
    /// that of [`Options::location`](oxmodel::Options::location).
    ///
    /// # Errors
    /// If `location` is no URL or something is no header. The message doesn't have the header.
    pub fn with_headers<N: AsRef<str>, V: AsRef<str>>(
        headers: impl IntoIterator<Item = (N, V)>,
        location: Option<&str>,
    ) -> Result<Self, String> {
        let headers = headers.into_iter().enumerate().map(|(i, (name, value))| {
            let name = HeaderName::from_bytes(name.as_ref().trim().as_bytes()).ok();
            let value = value.as_ref().trim();
            let value = HeaderValue::from_str(value).ok().filter(|v| !v.is_empty());
            // A mistake may have put the secret anywhere.
            let problem = || format!("header {} is not like `Name: value` (not shown)", i + 1);
            let mut value = value.ok_or_else(problem)?;
            value.set_sensitive(true);
            Ok((name.ok_or_else(problem)?, value))
        });
        let headers = headers.collect::<Result<Vec<_>, String>>()?;
        // In the spelling that the URLs to fetch have.
        let origin =
            location.and_then(|location| Origin::of(&resolve_uri("", location).parse().ok()?));
        if !headers.is_empty() && origin.is_none() {
            return Err(
                "headers are only sent to the host of the base, so that has to be a URL".into(),
            );
        }
        Ok(Self {
            wanted: true,
            headers,
            origin,
        })
    }

    pub(crate) fn has_headers(&self) -> bool {
        !self.headers.is_empty()
    }

    /// The headers for a request.
    pub(crate) fn headers_for(&self, uri: &Uri) -> &[(HeaderName, HeaderValue)] {
        let origin = Origin::of(uri);
        if origin.is_some() && origin == self.origin {
            &self.headers
        } else {
            &[]
        }
    }
}

/// Scheme, host and port.
#[derive(PartialEq, Eq)]
struct Origin(String, String, u16);

impl Origin {
    fn of(uri: &Uri) -> Option<Self> {
        let scheme = uri.scheme_str()?.to_ascii_lowercase();
        let default = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let host = uri.host().filter(|host| !host.is_empty())?;
        let port = uri.port_u16().unwrap_or(default);
        Some(Self(scheme, host.to_ascii_lowercase(), port))
    }
}

/// The URL that a redirect leads to.
pub(crate) fn redirected(from: &Uri, target: &HeaderValue) -> Option<Uri> {
    let target = target.to_str().ok()?;
    let target = target.split('#').next().unwrap_or_default();
    let uri: Uri = resolve_uri(&from.to_string(), target).parse().ok()?;
    Origin::of(&uri).map(|_| uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_place_gets_headers() {
        let base = "https://API.example.com/v1/openapi.yaml";
        let fetch = Fetch::with_headers([("X-Key", "secret")], Some(base)).ok();
        let fetch = fetch.expect("a header");
        for (uri, expected) in [
            ("https://api.example.com/other", true),
            ("https://api.example.com:443/", true),
            ("https://me@api.example.com/", true),
            ("http://api.example.com/", false),
            ("http://api.example.com:443/", false),
            ("https://api.example.com:8443/", false),
            ("https://example.com/", false),
            ("https://api.example.com.evil.example/", false),
            ("https://api.example.com@evil.example/", false),
            ("https://api.example.com:443@evil.example/", false),
            ("https://evil.example/api.example.com", false),
        ] {
            let sent = !fetch.headers_for(&uri.parse().unwrap()).is_empty();
            assert_eq!(sent, expected, "{uri}");
        }
    }

    #[test]
    fn redirects() {
        let from: Uri = "https://a.example/x/y?z=1".parse().unwrap();
        for (target, expected) in [
            ("https://b.example/c", Some("https://b.example/c")),
            ("//b.example/c#d", Some("https://b.example/c")),
            (r"\\b.example\c", None),
            ("/c", Some("https://a.example/c")),
            ("c?d", Some("https://a.example/x/c?d")),
            ("file:///etc/passwd", None),
            ("ftp://a.example/x", None),
        ] {
            let uri = redirected(&from, &HeaderValue::from_static(target));
            let uri = uri.map(|uri| uri.to_string());
            assert_eq!(uri.as_deref(), expected, "{target}");
        }
    }

    #[test]
    fn mistakes_are_not_shown() {
        let base = Some("https://a.example/");
        for (name, value, location) in [
            ("Authorization Bearer secret", "x", base),
            ("X", "secret\r\nY: z", base),
            ("X", "secret\u{e9}", base),
            ("secret", " ", base),
            ("", "secret", base),
            ("X", "secret", None),
            ("X", "secret", Some("file:///secret.yaml")),
        ] {
            let error = Fetch::with_headers([(name, value)], location).err();
            assert!(error.is_some_and(|error| !error.contains("secret")));
        }
    }
}
