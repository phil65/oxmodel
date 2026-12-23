//! URIs, as far as references need them, and the paths people write in their place.

use std::fmt::Write;

use crate::document::percent_decode;

/// Resolve a URI reference (without a fragment) against a base.
pub fn join(base: &str, reference: &str) -> String {
    if reference.is_empty() {
        return base.into();
    }
    if base.is_empty() || scheme(reference).is_some() {
        return reference.into();
    }
    if reference.starts_with("//") {
        let scheme = base.split_once("//").map_or("", |(scheme, _)| scheme);
        return format!("{scheme}{reference}");
    }
    // The query is no part of what references are relative to.
    let base = base.split('?').next().unwrap_or_default();
    if reference.starts_with('?') {
        return format!("{base}{reference}");
    }
    let path = base.find("://").map_or(0, |i| {
        let host = i + 3;
        base[host..].find('/').map_or(base.len(), |len| host + len)
    });
    let (origin, path) = base.split_at(path);
    let query = reference.find('?').unwrap_or(reference.len());
    let (reference, query) = reference.split_at(query);
    let whole = match path.rsplit_once('/') {
        _ if reference.starts_with('/') => reference.into(),
        Some((folder, _)) => format!("{folder}/{reference}"),
        None if origin.is_empty() => reference.into(),
        None => format!("/{reference}"),
    };
    format!("{origin}{}{query}", without_dots(&whole))
}

/// Where a reference (without its fragment) leads, in the one spelling that [`canonical`] gives it.
pub fn resolve(base: &str, reference: &str) -> String {
    let reference = without_backslashes(reference);
    let uri = canonical(&join(base, &reference));
    // `/x.yaml` next to `C:/a/b.yaml` is on the same drive.
    if let (Some(from), Some(path)) = (base.strip_prefix("file:///"), uri.strip_prefix("file:///"))
        && has_drive(from)
        && !has_drive(path)
    {
        return format!("file:///{}/{path}", &from[..2]);
    }
    uri
}

/// The same URI in one spelling: without `.` and `..`, the scheme and the host in small letters,
/// the path of a file with nothing escaped but `%`, `#` and `?`.
pub fn canonical(uri: &str) -> String {
    let Some((scheme, rest)) = uri.split_once(':').filter(|_| scheme(uri).is_some()) else {
        return normal_path(uri);
    };
    let scheme = scheme.to_ascii_lowercase();
    match scheme.as_str() {
        "file" => {
            let (host, path) = authority(rest);
            let host = if host.eq_ignore_ascii_case("localhost") {
                String::new()
            } else {
                host.to_ascii_lowercase()
            };
            let mut path = normal_path(path);
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            if path.get(1..).is_some_and(has_drive) {
                path[1..2].make_ascii_uppercase();
            }
            format!("file://{host}{path}")
        }
        "http" | "https" => {
            let (host, path) = authority(rest);
            let (user, host) = host.split_at(host.rfind('@').map_or(0, |at| at + 1));
            let end = path.find('?').unwrap_or(path.len());
            let (path, query) = path.split_at(end);
            let path = without_dots(if path.is_empty() { "/" } else { path });
            let host = host.to_ascii_lowercase();
            let mut out = format!("{scheme}://{user}{host}");
            for c in path.chars().chain(query.chars()) {
                if c.is_ascii_graphic()
                    && !matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}')
                {
                    out.push(c);
                } else {
                    for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                        write!(out, "%{byte:02X}").expect("a string takes everything");
                    }
                }
            }
            out
        }
        _ => uri.into(),
    }
}

/// `//host/path` → (`host`, `/path`).
fn authority(rest: &str) -> (&str, &str) {
    rest.strip_prefix("//").map_or(("", rest), |rest| {
        rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()))
    })
}

/// What stands before the first `:`, if it can be a scheme.
pub fn scheme(uri: &str) -> Option<&str> {
    let (scheme, _) = uri.split_once(':')?;
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    valid.then_some(scheme)
}

pub fn is_url(uri: &str) -> bool {
    scheme(uri).is_some_and(|s| {
        ["http", "https"]
            .iter()
            .any(|url| s.eq_ignore_ascii_case(url))
    })
}

pub fn is_file(uri: &str) -> bool {
    scheme(uri).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file"))
}

/// The host a file is on: empty for this computer.
pub fn file_host(uri: &str) -> &str {
    uri.split_once(':')
        .map_or("", |(_, rest)| authority(rest).0)
}

/// Paths of Windows as URI references: `a\b.yaml` → `a/b.yaml`, `C:\a.yaml` → `file:///C:/a.yaml`.
pub fn without_backslashes(reference: &str) -> String {
    let path = reference.replace('\\', "/");
    if has_drive(&path) {
        format!("file:///{path}")
    } else if reference.starts_with("\\\\") {
        format!("file:{path}")
    } else {
        path
    }
}

fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic())
}

/// A path without `.` and `..`, except for the `..` that lead out of a relative one.
fn without_dots(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.trim_start_matches('/').split('/') {
        match segment {
            "." => {}
            ".." => match segments.last() {
                None | Some(&"..") if !absolute => segments.push(".."),
                _ => {
                    segments.pop();
                }
            },
            _ => segments.push(segment),
        }
    }
    if path.ends_with("/.") || path.ends_with("/..") {
        segments.push("");
    }
    format!("{}{}", if absolute { "/" } else { "" }, segments.join("/"))
}

pub fn normal_path(path: &str) -> String {
    escape_path(&without_dots(&percent_decode(path)))
}

/// Escape what would end the path in a URI.
pub fn escape_path(path: &str) -> String {
    path.replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F")
}

/// The folder a document is in, with its slash.
pub fn folder(uri: &str) -> &str {
    let path = if is_url(uri) {
        uri.split('?').next().unwrap_or_default()
    } else {
        uri
    };
    &path[..path.rfind('/').map_or(0, |i| i + 1)]
}

/// The reference that leads from one canonical URI to another at the same place (scheme and host),
/// if it names a file.
pub fn relative(from: &str, to: &str) -> Option<String> {
    let split = |uri: &str| -> Option<(String, String)> {
        let (scheme, rest) = uri.split_once(':')?;
        let (host, path) = authority(rest);
        Some((format!("{scheme}://{host}"), path.into()))
    };
    let (from, to) = (split(from)?, split(to)?);
    if from.0 != to.0 || to.1.ends_with('/') {
        return None;
    }
    let from: Vec<&str> = folder(&from.1).split('/').collect();
    let to: Vec<&str> = to.1.split('/').collect();
    let common = from[..from.len() - 1]
        .iter()
        .zip(&to[..to.len() - 1])
        .take_while(|(a, b)| a == b)
        .count();
    let up = std::iter::repeat_n("..", from.len() - 1 - common);
    Some(
        up.chain(to[common..].iter().copied())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        for (base, reference, expected) in [
            ("", "a.json", "a.json"),
            ("a.json", "b.json", "b.json"),
            ("x/a.json", "b.json", "x/b.json"),
            (
                "https://a.example/x/y.json",
                "z.json",
                "https://a.example/x/z.json",
            ),
            (
                "https://a.example/x/y.json",
                "../z.json",
                "https://a.example/z.json",
            ),
            (
                "https://a.example/x/y.json",
                "/z.json",
                "https://a.example/z.json",
            ),
            ("https://a.example", "z.json", "https://a.example/z.json"),
            (
                "https://a.example/x.json",
                "../z.json",
                "https://a.example/z.json",
            ),
            ("x/a.json", "../b.json", "b.json"),
            ("https://a.example/x/y.json", ".", "https://a.example/x/"),
            ("https://a.example/x/y/z.json", "..", "https://a.example/x/"),
            (
                "https://a.example/x",
                "//b.example/y",
                "https://b.example/y",
            ),
            ("https://a.example/x", "urn:uuid:1", "urn:uuid:1"),
            ("https://a.example/x", "", "https://a.example/x"),
            ("x/a.json", "../../b.json", "../b.json"),
            ("../a.json", "../b.json", "../../b.json"),
            (
                "https://a.example/s/a.json",
                "?v=2",
                "https://a.example/s/a.json?v=2",
            ),
            (
                "https://a.example/s/a.json?v=1",
                "?v=2",
                "https://a.example/s/a.json?v=2",
            ),
            (
                "https://a.example?v=/1",
                "b.json",
                "https://a.example/b.json",
            ),
            (
                "https://a.example/s/a?v=/1",
                "b.json",
                "https://a.example/s/b.json",
            ),
            (
                "https://a.example/a",
                "b?p=/x/../y",
                "https://a.example/b?p=/x/../y",
            ),
        ] {
            assert_eq!(join(base, reference), expected, "{base} + {reference}");
        }
    }

    #[test]
    fn spellings_of_one_place() {
        for (base, reference, expected) in [
            ("file:///a/b.yaml", "./c.yaml", "file:///a/c.yaml"),
            ("file:///a/b.yaml", "x/../c.yaml", "file:///a/c.yaml"),
            ("file:///a/b.yaml", "../../../c.yaml", "file:///c.yaml"),
            ("file:///a/b.yaml", "my%20c.yaml", "file:///a/my c.yaml"),
            ("file:///a/b.yaml", "100%.yaml", "file:///a/100%25.yaml"),
            ("file:///a/b.yaml", "c%23d.yaml", "file:///a/c%23d.yaml"),
            ("file:///a/b.yaml", r"..\x\c.yaml", "file:///x/c.yaml"),
            ("file:///a/b.yaml", r"c:\x\y.yaml", "file:///C:/x/y.yaml"),
            ("file:///C:/a/b.yaml", "/x.yaml", "file:///C:/x.yaml"),
            ("file:///C:/a/b.yaml", "../x.yaml", "file:///C:/x.yaml"),
            ("file:///a/b.yaml", r"\\host\x.yaml", "file://host/x.yaml"),
            ("file:///a", "FILE://localhost/x.yaml", "file:///x.yaml"),
            (
                "https://a.example/v1?x=/y",
                "b.yaml",
                "https://a.example/b.yaml",
            ),
            ("", "HTTPS://A.example/x/./b c", "https://a.example/x/b%20c"),
            ("", "https://Me@A.example?q", "https://Me@a.example/?q"),
            ("", "./x/../a.yaml", "a.yaml"),
            ("", "../a.yaml", "../a.yaml"),
        ] {
            assert_eq!(resolve(base, reference), expected, "{base} + {reference}");
        }
    }

    #[test]
    fn relative_references() {
        for (from, to, expected) in [
            (
                "https://a.example/x/root.json",
                "https://a.example/x/b.json",
                Some("b.json"),
            ),
            (
                "https://a.example/x/root.json",
                "https://a.example/y/b.json",
                Some("../y/b.json"),
            ),
            (
                "https://a.example/root.json",
                "https://a.example/y/b.json",
                Some("y/b.json"),
            ),
            (
                "https://a.example/root.json",
                "https://b.example/b.json",
                None,
            ),
        ] {
            assert_eq!(relative(from, to).as_deref(), expected, "{from} to {to}");
        }
    }
}
