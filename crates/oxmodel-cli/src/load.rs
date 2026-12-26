//! Gets the documents that others refer to: files, and URLs if that is wanted.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fs, io, path};

use oxmodel::{Error, Generated, LoadError, Loaded, Options};
use ureq::http::header::LOCATION;
use ureq::http::{Response, Uri};
use ureq::tls::TlsConfig;
use ureq::{Agent, Body, ResponseExt};

use crate::headers::{Fetch, redirected};

/// For a whole request, redirects included.
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BYTES: u64 = 64 << 20;
const MAX_REDIRECTS: u32 = 5;
/// Documents could go on referring to new ones for ever.
const MAX_FETCHED: usize = 1000;

/// Generate models for a document that may refer to others. Files are read if `options.location`
/// is a file, URLs are fetched if `fetch` is `true` or a [`Fetch`].
///
/// # Errors
/// As for [`oxmodel::generate`].
pub fn generate(
    source: &[u8],
    options: &Options,
    fetch: impl Into<Fetch>,
) -> Result<Generated, Error> {
    let mut web = Web {
        fetch: fetch.into(),
        agent: None,
        fetched: 0,
    };
    oxmodel::generate_with(source, options, &mut |uri| match file_path(uri) {
        Some(path) => read(&path?),
        None => web.fetch(uri),
    })
}

/// The URI for [`Options::location`] from a URL or the path of a file or folder.
///
/// # Errors
/// If there is no such folder.
pub fn location(base: &OsStr) -> io::Result<String> {
    let text = base.to_string_lossy();
    let scheme = text.split_once("://").map(|(scheme, _)| scheme);
    if scheme.is_some_and(|s| {
        ["http", "https", "file"]
            .iter()
            .any(|k| s.eq_ignore_ascii_case(k))
    }) {
        return Ok(text.into_owned());
    }
    let path = Path::new(base);
    let names_folder = text.ends_with(path::is_separator);
    let (folder, file) = match path.file_name() {
        Some(file) if !names_folder && !path.is_dir() => {
            (path.parent().unwrap_or(path), Some(file))
        }
        _ => (path, None),
    };
    let folder = if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    };
    if !fs::metadata(folder)?.is_dir() {
        return Err(ErrorKind::NotADirectory.into());
    }
    // `..` after a link leads to where the link leads; Windows takes it as text.
    let folder = if cfg!(windows) || !folder.components().any(|c| c == Component::ParentDir) {
        path::absolute(folder)?
    } else {
        folder.canonicalize()?
    };
    let path = folder.join(file.unwrap_or_default());
    let path = path.to_string_lossy();
    let path = path
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F");
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path
    };
    let slash = if file.is_none() && !path.ends_with('/') {
        "/"
    } else {
        ""
    };
    let start = if path.starts_with("//") {
        "file:"
    } else if path.starts_with('/') {
        "file://"
    } else {
        "file:///"
    };
    Ok(format!("{start}{path}{slash}"))
}

/// The path of a `file:` URI; `None` for others.
fn file_path(uri: &str) -> Option<Result<PathBuf, LoadError>> {
    let path = uri.strip_prefix("file://")?;
    // What `Loader` promises to be escaped.
    let path = path
        .replace("%3F", "?")
        .replace("%23", "#")
        .replace("%25", "%");
    Some(if cfg!(windows) {
        let path = path.replace('\\', "/");
        let local = path.trim_start_matches('/');
        Ok(if local == path {
            format!("//{path}").into()
        } else if local.get(1..2) == Some(":") {
            local.into()
        } else {
            // One slash: with two it would be on another computer.
            format!("/{local}").into()
        })
    } else if path.starts_with('/') {
        Ok(path.into())
    } else {
        Err(LoadError::Failed("on another computer".into()))
    })
}

fn read(path: &Path) -> Result<Loaded, LoadError> {
    let failed = |error: io::Error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => LoadError::Missing,
        ErrorKind::PermissionDenied => LoadError::Failed("no permission to read it".into()),
        _ => LoadError::Failed(error.to_string()),
    };
    let kind = fs::metadata(path).map_err(failed)?;
    // Reading a device may never end.
    if kind.is_dir() {
        return Err(LoadError::Missing);
    }
    if !kind.is_file() {
        return Err(LoadError::Failed("not a file".into()));
    }
    Ok(Loaded {
        content: fs::read(path).map_err(failed)?,
        location: None,
    })
}

struct Web {
    fetch: Fetch,
    agent: Option<Agent>,
    fetched: usize,
}

impl Web {
    fn fetch(&mut self, url: &str) -> Result<Loaded, LoadError> {
        if !self.fetch.wanted {
            let reason = "URLs are only fetched with `--fetch` or `fetch=True`";
            return Err(LoadError::Failed(reason.into()));
        }
        if self.fetched == MAX_FETCHED {
            let reason = format!("not more than {MAX_FETCHED} URLs are fetched");
            return Err(LoadError::Failed(reason));
        }
        self.fetched += 1;
        let agent = self.agent.get_or_insert_with(agent);
        let failed = |error: ureq::Error| match error {
            ureq::Error::StatusCode(404 | 410) => LoadError::Missing,
            error => LoadError::Failed(error.to_string()),
        };
        let (mut response, location) = if self.fetch.has_headers() {
            get_with_headers(agent, url, &self.fetch, failed)?
        } else {
            let response = agent.get(url).call().map_err(failed)?;
            let location = response.get_uri().to_string();
            (response, location)
        };
        let body = response.body_mut().with_config().limit(MAX_BYTES);
        Ok(Loaded {
            content: body.read_to_vec().map_err(failed)?,
            location: Some(location),
        })
    }
}

/// Follow redirects one by one: each may lead to a place that must not get the headers.
fn get_with_headers(
    agent: &Agent,
    url: &str,
    fetch: &Fetch,
    failed: impl Fn(ureq::Error) -> LoadError,
) -> Result<(Response<Body>, String), LoadError> {
    let end = Instant::now() + TIMEOUT;
    let uri = url.parse::<Uri>().map_err(ureq::http::Error::from);
    let mut uri = uri.map_err(|error| failed(ureq::Error::Http(error)))?;
    for _ in 0..=MAX_REDIRECTS {
        // Zero would be no limit.
        let left = end.saturating_duration_since(Instant::now());
        let left = left.max(Duration::from_millis(1));
        let request = agent.get(&uri).config();
        let request = request.max_redirects(0).timeout_global(Some(left));
        let mut request = request.build();
        for (name, value) in fetch.headers_for(&uri) {
            request = request.header(name, value);
        }
        let response = request.call().map_err(&failed)?;
        let target = response.headers().get(LOCATION);
        let target = target.filter(|_| matches!(response.status().as_u16(), 301..=303 | 307 | 308));
        let Some(target) = target else {
            return Ok((response, uri.to_string()));
        };
        uri = redirected(&uri, target).ok_or_else(|| failed(ureq::Error::RedirectFailed))?;
    }
    Err(failed(ureq::Error::TooManyRedirects))
}

#[expect(
    deprecated,
    reason = "without post-quantum algorithms: enough to read public documents"
)]
fn agent() -> Agent {
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder().unversioned_rustls_crypto_provider(crypto);
    let config = Agent::config_builder()
        .tls_config(tls.build())
        .timeout_global(Some(TIMEOUT))
        .max_redirects(MAX_REDIRECTS)
        .user_agent(concat!("oxmodel/", env!("CARGO_PKG_VERSION")));
    config.build().new_agent()
}
