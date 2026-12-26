//! Headers for fetching are secrets: who gets them, and where they never are.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;

use oxmodel::Options;
use oxmodel_cli::{Fetch, generate};

const SECRET: &str = "s3cr3t-value";

/// The paths that were asked for, and whether with the header.
type Asked = Arc<Mutex<Vec<(String, bool)>>>;

struct Server {
    listener: TcpListener,
    address: String,
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let address = format!("http://{}", listener.local_addr().unwrap());
        Self { listener, address }
    }

    /// Answer with a page, or a redirect if it is a URL or `/path`.
    fn run(self, pages: Vec<(&'static str, String)>) -> Asked {
        let asked = Asked::default();
        let log = Arc::clone(&asked);
        thread::spawn(move || {
            for stream in self.listener.incoming() {
                let mut stream = stream.unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let lines = lines
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty());
                let lines: Vec<String> = lines.collect();
                let path = lines[0].split(' ').nth(1).unwrap().to_string();
                let secret = lines.iter().any(|line| line.contains(SECRET));
                let page = pages.iter().find(|(page, _)| *page == path);
                let answer = match page {
                    None => "404 Not Found\r\nContent-Length: 0".into(),
                    Some((_, page)) if page.starts_with(['/', 'h', 'f']) => {
                        format!("302 Found\r\nLocation: {page}\r\nContent-Length: 0")
                    }
                    Some((_, page)) => format!("200 OK\r\nContent-Length: {}", page.len()),
                };
                let body = page.map_or("", |(_, page)| page);
                let body = if answer.starts_with("200") { body } else { "" };
                log.lock().unwrap().push((path, secret));
                let answer = format!("HTTP/1.1 {answer}\r\nConnection: close\r\n\r\n{body}");
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        asked
    }
}

/// Two servers, and a document of the first that leads to both, directly and by redirects.
fn servers() -> (String, String, Asked, Asked) {
    let (own, other) = (Server::new(), Server::new());
    let (base, away) = (own.address.clone(), other.address.clone());
    let document = format!(
        r##"{{"$defs": {{
            "A": {{"$ref": "a.json"}},
            "B": {{"$ref": "{away}/b.json"}},
            "C": {{"$ref": "to-other"}},
            "D": {{"$ref": "{away}/to-own"}},
            "E": {{"$ref": "moved/e"}},
            "F": {{"$ref": "loop"}},
            "G": {{"$ref": "gone"}},
            "H": {{"$ref": "to-file"}}
        }}}}"##
    );
    let page = |name: &str| format!(r#"{{"title": "{name}", "type": "string"}}"#);
    let asked_own = own.run(vec![
        ("/a.json", page("A")),
        ("/to-other", format!("{away}/c.json")),
        ("/d.json", page("D")),
        ("/moved/e", "/e.json".into()),
        ("/e.json", page("E")),
        ("/loop", "/loop".into()),
        ("/to-file", "file:///etc/hostname".into()),
    ]);
    let asked_other = other.run(vec![
        ("/b.json", page("B")),
        ("/c.json", page("C")),
        ("/to-own", format!("{base}/d.json")),
    ]);
    (base, document, asked_own, asked_other)
}

/// Each server saw what it should, and only the first one the header.
fn check_asked(own: &Asked, other: &Asked) {
    let sorted = |asked: &Asked| {
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        asked.dedup();
        asked
    };
    let with = |paths: &[&str], secret| {
        let paths = paths.iter().map(|path| (path.to_string(), secret));
        paths.collect::<Vec<_>>()
    };
    let paths = [
        "/a.json",
        "/d.json",
        "/e.json",
        "/gone",
        "/loop",
        "/moved/e",
        "/to-file",
        "/to-other",
    ];
    assert_eq!(sorted(own), with(&paths, true));
    assert_eq!(
        sorted(other),
        with(&["/b.json", "/c.json", "/to-own"], false)
    );
}

#[test]
fn only_the_base_gets_the_headers() {
    for name in ["Authorization", "X-Api-Key", "Cookie"] {
        let (base, document, own, other) = servers();
        let options = Options {
            location: Some(format!("{base}/openapi.json")),
            ..Options::default()
        };
        let fetch = Fetch::with_headers([(name, SECRET)], options.location.as_deref());
        let generated = generate(document.as_bytes(), &options, fetch.expect("a header"));
        let generated = generated.expect("a document");
        check_asked(&own, &other);
        assert!(!format!("{generated:?}").contains(SECRET));
        let warnings: Vec<_> = generated.warnings.iter().map(ToString::to_string).collect();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(generated.code.contains("type D = str"));
    }
}

fn command(folder: &std::path::Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oxmodel"));
    let output = command.args(args).current_dir(folder).output();
    output.expect("the command runs")
}

#[test]
fn the_command_never_shows_a_header() {
    let (base, document, own, other) = servers();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("a.json"), document).unwrap();
    let url = format!("{base}/openapi.json");
    let header = format!("X-Key: {SECRET}");
    let good = ["a.json", "--fetch", "--base", &url, "--header", &header];
    let output = command(folder.path(), &good);
    assert!(output.status.success());
    check_asked(&own, &other);
    let shown = |output: &Output| format!("{output:?}").contains(SECRET);
    assert!(!shown(&output));

    let (no_colon, line, joined) = (
        format!("X-Key {SECRET}"),
        format!("X-Key: a\r\n{SECRET}: b"),
        format!("--header=X-Key {SECRET}"),
    );
    for args in [
        &["a.json", "--header", &header][..],
        &["a.json", "--fetch", "--header", &header],
        &["a.json", "--fetch", "--base", "b.json", "--header", &header],
        &["a.json", "--fetch", "--base", &url, "--header", &no_colon],
        &["a.json", "--fetch", "--base", &url, "--header", &line],
        &["a.json", "--fetch", "--base", &url, &joined],
        // Without quotes.
        &[
            "a.json", "--fetch", "--base", &url, "--header", "X-Key:", SECRET,
        ],
        &["--fetch", "--base", &url, "--header", "X-Key:", SECRET],
        &["--fetch", "--base", &url, "--header", "X-Key:a", SECRET],
        &[
            "a.json",
            "--fetch",
            "--base",
            &url,
            "--header",
            &header,
            "--line-length",
            SECRET,
        ],
    ] {
        let output = command(folder.path(), args);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(!output.stderr.is_empty() && !shown(&output), "{output:?}");
    }
}
