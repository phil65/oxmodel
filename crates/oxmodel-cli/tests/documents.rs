//! Documents that refer to files and URLs, through the command line's own functions.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use oxmodel::{Generated, Options};
use oxmodel_cli::{generate, location};
use tempfile::TempDir;

fn folder(files: &[(&str, &str)]) -> TempDir {
    let folder = tempfile::tempdir().expect("a folder for the test");
    for (name, content) in files {
        let path = folder.path().join(name);
        fs::create_dir_all(path.parent().expect("in the folder")).expect("a folder");
        fs::write(path, content).expect("a file");
    }
    folder
}

fn run(source: &str, base: Option<&Path>, fetch: bool) -> Generated {
    let options = Options {
        location: base.map(|base| location(base.as_os_str()).expect("it exists")),
        ..Options::default()
    };
    generate(source.as_bytes(), &options, fetch).expect("a valid document")
}

fn run_file(path: &Path, fetch: bool) -> Generated {
    run(&fs::read_to_string(path).unwrap(), Some(path), fetch)
}

fn names(generated: &Generated) -> Vec<&str> {
    generated
        .names
        .iter()
        .map(|(key, _)| key.as_str())
        .collect()
}

fn messages(generated: &Generated) -> Vec<String> {
    generated.warnings.iter().map(ToString::to_string).collect()
}

/// A web server for the paths; the content is all of a response after `HTTP/1.1 `, or `None` to
/// never answer. Returns its address and the paths that were asked for.
fn serve(pages: Vec<(&'static str, String)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
            let path = request.split(' ').nth(1).unwrap().to_string();
            let page = pages.iter().find(|(page, _)| *page == path);
            let missing = "404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let page = page.map_or(missing, |(_, page)| page.as_str());
            log.lock().unwrap().push(path);
            let _ = stream.write_all(format!("HTTP/1.1 {page}").as_bytes());
        }
    });
    (address, asked)
}

fn ok(body: &str) -> String {
    let length = body.len();
    format!("200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}")
}

fn redirect(target: &str) -> String {
    format!("302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

#[test]
fn files_next_to_the_input() {
    let folder = folder(&[
        (
            "api #1/openapi.yaml",
            "openapi: 3.1.0
components:
  schemas:
    Pet: {$ref: '../100% shared/my pet.yaml'}
    Owner: {$ref: '..\\100%25%20shared\\defs.json#/Owner'}
    Folder: {$ref: ..}
",
        ),
        (
            "100% shared/my pet.yaml",
            "properties: {owner: {$ref: './defs.json#/Owner'}, again: {$ref: '../api %231/openapi.yaml#/components/schemas/Pet'}}",
        ),
        (
            "100% shared/defs.json",
            r#"{"Owner": {"properties": {"name": {"type": "string"}}}}"#,
        ),
    ]);
    let path = folder.path().join("api #1").join("openapi.yaml");
    let generated = run_file(&path, false);
    assert_eq!(
        messages(&generated),
        [r#"Folder: external reference ".." (no such file): accepts anything"#]
    );
    assert_eq!(
        names(&generated),
        [
            "Pet",
            "Owner",
            "Folder",
            "../100%25 shared/my pet.yaml",
            "../100%25 shared/defs.json#/Owner",
        ]
    );
    let code = &generated.code;
    assert!(
        code.contains("    owner: Owner | None = None\n    again: Pet"),
        "{code}"
    );
    let place = folder.path().to_string_lossy().into_owned();
    assert!(!format!("{generated:?}").contains(&place));
}

#[test]
fn absolute_paths() {
    let folder = folder(&[
        ("a/pet.json", r#"{"properties": {"n": {"$ref": "n.json"}}}"#),
        ("a/n.json", r#"{"type": "integer"}"#),
    ]);
    let path = folder.path().join("a").join("pet.json");
    // On Windows with a drive and backslashes.
    let source = serde_json::json!({"$defs": {"A": {"$ref": path}}}).to_string();
    let generated = run(&source, Some(folder.path()), false);
    assert_eq!(names(&generated), ["A", "a/pet.json", "a/n.json"]);
    assert!(run(&source, None, false).code.contains("type A = Any"));
}

#[test]
fn urls_are_only_fetched_if_that_is_wanted() {
    let (address, asked) = serve(vec![
        (
            "/pet.json",
            ok(
                r#"{"properties": {"tag": {"$ref": "sub/tag.yaml#/Tag"}, "gone": {"$ref": "gone.json"}}}"#,
            ),
        ),
        ("/sub/tag.yaml", ok("Tag: {type: string}")),
    ]);
    let source = format!(r#"{{"$defs": {{"Pet": {{"$ref": "{address}/pet.json"}}}}}}"#);
    let generated = run(&source, None, false);
    let [warning] = &messages(&generated)[..] else {
        panic!("{:?}", generated.warnings)
    };
    assert!(warning.contains("--fetch"), "{warning}");
    assert!(asked.lock().unwrap().is_empty());
    let generated = run(&source, None, true);
    let expected = format!(
        r#"Pet.gone: external reference "{address}/gone.json" (not found): accepts anything"#
    );
    assert_eq!(messages(&generated), [expected]);
    let code = &generated.code;
    assert!(
        code.contains("class Pet(BaseModel):\n    tag: Tag | None"),
        "{code}"
    );
    assert_eq!(
        *asked.lock().unwrap(),
        ["/pet.json", "/sub/tag.yaml", "/gone.json"]
    );
    // A URL as `base` of a text.
    let options = Options {
        location: Some(location(format!("{address}/openapi.json").as_ref()).unwrap()),
        ..Options::default()
    };
    let source = r#"{"$defs": {"Tag": {"$ref": "sub/tag.yaml#/Tag"}}}"#;
    let generated = generate(source.as_bytes(), &options, true).unwrap();
    assert_eq!(messages(&generated), [""; 0]);
    assert_eq!(names(&generated), ["Tag", "sub/tag.yaml#/Tag"]);
}

#[test]
fn the_web_never_leads_to_a_file() {
    let folder = folder(&[("secret.json", r#"{"title": "Secret"}"#)]);
    let secret = location(folder.path().join("secret.json").as_os_str()).unwrap();
    let evil = format!(
        r#"{{"$defs": {{"a": {{"$ref": "{secret}"}}, "b": {{"$ref": "/redirect"}}, "c": {{"$ref": "/loop"}}}}}}"#
    );
    let all =
        r##"{"allOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}, {"$ref": "#/$defs/c"}],"##;
    let (address, _) = serve(vec![
        ("/evil", ok(&evil.replacen('{', all, 1))),
        ("/redirect", redirect(&secret)),
        ("/loop", redirect("/loop")),
    ]);
    let source = format!(r#"{{"$defs": {{"A": {{"$ref": "{address}/evil"}}}}}}"#);
    let generated = run(&source, Some(&folder.path().join("root.json")), true);
    let warnings = messages(&generated).join("\n");
    for (place, problem) in [
        ("secret.json", "only files may refer to files"),
        ("/redirect", "protocol: location header is malformed: file:"),
        ("/loop", "too many redirects"),
    ] {
        let expected = format!("{place}\" ({problem}");
        assert!(warnings.contains(&expected), "{warnings}");
    }
    assert!(!generated.code.contains("Secret"), "{}", generated.code);
}

#[test]
fn large_documents_are_not_fetched() {
    let mut page = String::from("200 OK\r\nConnection: close\r\n\r\n\"");
    page.push_str(&" ".repeat(65 << 20));
    let (address, _) = serve(vec![("/large", page)]);
    let source = format!(r#"{{"$defs": {{"A": {{"$ref": "{address}/large"}}}}}}"#);
    let warnings = messages(&run(&source, None, true));
    assert!(warnings[0].contains("limit"), "{warnings:?}");
}

#[test]
fn the_command_reads_files() {
    let folder = folder(&[
        ("root.yaml", "$defs: {A: {$ref: sub/a.yaml}}"),
        ("sub/a.yaml", "type: integer"),
        ("moved/root.yaml", "$defs: {A: {$ref: sub/a.yaml}}"),
    ]);
    let at = |name: &str| folder.path().join(name).into_os_string();
    let output = at("models.py");
    for (input, base) in [
        ("root.yaml", None),
        ("moved/root.yaml", Some(folder.path())),
    ] {
        let mut args = vec![
            "oxmodel".into(),
            at(input),
            "--strict".into(),
            "-o".into(),
            output.clone(),
        ];
        if let Some(base) = base {
            args.extend(["--base".into(), base.into()]);
        }
        assert_eq!(oxmodel_cli::main_with(args), 0, "{input}");
        assert!(
            fs::read_to_string(&output)
                .unwrap()
                .contains("type A = int")
        );
    }
    let args = [
        "oxmodel".into(),
        at("moved/root.yaml"),
        "--strict".into(),
        "-q".into(),
    ];
    assert_eq!(oxmodel_cli::main_with(args), 1);
}

#[test]
fn the_command_writes_two_modules() {
    let folder = folder(&[(
        "api.yaml",
        "$defs:
  Kind: {enum: [cat, dog]}
  Kinds: {type: array, items: {$ref: '#/$defs/Kind'}}
  Pet: {type: object, properties: {kinds: {$ref: '#/$defs/Kinds'}}}
  Pets: {type: array, items: {$ref: '#/$defs/Pet'}}",
    )]);
    let at = |name: &str| folder.path().join(name);
    let run = |output: &str, more: &[&str]| {
        let mut args = vec!["oxmodel".into(), at("api.yaml").into(), "-o".into()];
        args.push(at(output).into_os_string());
        args.extend(["--types-module", "app.kinds"].map(Into::into));
        args.extend(more.iter().map(Into::into));
        oxmodel_cli::main_with(args)
    };
    assert_eq!(run("models.py", &["--check"]), 1);
    assert_eq!(run("models.py", &[]), 0);
    assert_eq!(run("models.py", &["--check"]), 0);
    let types = fs::read_to_string(at("kinds.py")).unwrap();
    assert_eq!(
        types,
        "# Generated by oxmodel from api.yaml. Do not edit.

from __future__ import annotations

from typing import Literal


type Kind = Literal[\"cat\", \"dog\"]

type Kinds = list[Kind]
"
    );
    let models = fs::read_to_string(at("models.py")).unwrap();
    assert_eq!(
        models,
        "# Generated by oxmodel from api.yaml. Do not edit.

from __future__ import annotations

from app.kinds import Kinds
from pydantic import BaseModel


class Pet(BaseModel):
    kinds: Kinds | None = None


type Pets = list[Pet]
"
    );
    fs::write(at("kinds.py"), "").unwrap();
    assert_eq!(run("models.py", &["--check"]), 1);
    fs::create_dir(at("sub")).unwrap();
    for output in ["kinds.py", "Kinds.py", "sub"] {
        assert_eq!(run(output, &[]), 2);
    }
    assert_eq!(fs::read_to_string(at("kinds.py")).unwrap(), "");
}

#[test]
fn a_base_that_does_not_exist() {
    let folder = folder(&[("a.json", "{}")]);
    for base in ["missing/", "missing/a.json", "a.json/", "a.json/b.json"] {
        let base = folder.path().join(base);
        assert!(location(base.as_os_str()).is_err(), "{}", base.display());
    }
    // A file that is still to be written is fine.
    assert!(location(folder.path().join("new.json").as_os_str()).is_ok());
}

#[test]
fn a_folder_is_not_the_neighbour() {
    let (address, asked) = serve(vec![("/v1/pet", ok(r#"{"type": "integer"}"#))]);
    let folder = folder(&[("pet/other.json", "{}")]);
    let source =
        format!(r#"{{"$id": "{address}/v1/root.json", "$defs": {{"Pet": {{"$ref": "pet"}}}}}}"#);
    let generated = run(&source, Some(&folder.path().join("root.json")), true);
    assert_eq!(messages(&generated), [""; 0]);
    assert_eq!(*asked.lock().unwrap(), ["/v1/pet"]);
}
