//! References to other documents. The files are in memory here; `oxmodel-cli` has tests with real
//! ones and with a web server.

use std::collections::HashMap;

use oxmodel::{Error, Generated, LoadError, Loaded, Options, generate, generate_with};
use serde_json::{Value, json};

const ROOT: &str = "file:///work/api/openapi.yaml";

struct Run {
    result: Result<Generated, Error>,
    /// What was asked for, in this order.
    loaded: Vec<String>,
}

impl Run {
    fn code(&self) -> String {
        let code = &self.result.as_ref().expect("a valid document").code;
        let start = ["\nclass ", "\ntype "].iter().filter_map(|s| code.find(s));
        code[start.min().expect("a definition") + 1..].into()
    }

    fn warnings(&self) -> Vec<String> {
        let generated = self.result.as_ref().expect("a valid document");
        generated.warnings.iter().map(ToString::to_string).collect()
    }

    fn names(&self) -> Vec<(&str, &str)> {
        let generated = self.result.as_ref().expect("a valid document");
        let names = generated.names.iter();
        names.map(|(a, b)| (a.as_str(), b.as_str())).collect()
    }
}

/// Generate with the files as (URI, content); URIs without a scheme are in the folder of the root.
fn run_at(location: Option<&str>, root: &Value, files: &[(&str, &str)], options: &Options) -> Run {
    let files: HashMap<String, &str> = files
        .iter()
        .map(|(uri, content)| {
            let uri = if uri.contains(':') {
                (*uri).into()
            } else {
                format!("file:///work/api/{uri}")
            };
            (uri, *content)
        })
        .collect();
    let options = Options {
        location: location.map(String::from),
        source_name: Some("openapi.yaml".into()),
        ..options.clone()
    };
    let mut loaded = Vec::new();
    let result = generate_with(root.to_string().as_bytes(), &options, &mut |uri| {
        loaded.push(uri.into());
        let content = files.get(uri).ok_or(LoadError::Missing)?;
        // `-> uri`: a redirect.
        let (content, location) = match content.strip_prefix("-> ") {
            Some(target) => (
                files.get(target).copied().unwrap_or("{}"),
                Some(target.into()),
            ),
            None => (*content, None),
        };
        Ok(Loaded {
            content: content.into(),
            location,
        })
    });
    Run { result, loaded }
}

fn run(root: &Value, files: &[(&str, &str)]) -> Run {
    run_at(Some(ROOT), root, files, &Options::default())
}

fn openapi(schemas: &Value) -> Value {
    json!({"openapi": "3.1.0", "components": {"schemas": schemas}})
}

fn response(schema: &Value) -> Value {
    json!({"description": "", "content": {"application/json": {"schema": schema}}})
}

#[track_caller]
fn check(actual: &str, expected: &str) {
    let expected = expected.trim_start_matches('\n');
    assert!(
        actual == expected,
        "--- expected\n{expected}\n--- actual\n{actual}"
    );
}

#[test]
fn one_class_however_it_is_written() {
    let root = openapi(&json!({
        "Pet": {"$ref": "./schemas/pet.yaml"},
        "Shop": {"properties": {
            "a": {"$ref": "schemas/pet.yaml"},
            "b": {"$ref": "x/../schemas/./pet.yaml#"},
            "c": {"$ref": "schemas%2Fpet.yaml"},
            "d": {"$ref": r"schemas\pet.yaml"},
            "e": {"$ref": "../api/schemas/pet.yaml"},
            "f": {"$ref": "/work/api/schemas/pet.yaml"},
            "g": {"$ref": "openapi.yaml#/components/schemas/Pet"},
            "h": {"$ref": "file:///work/api/schemas/pet.yaml"},
        }},
    }));
    let pet = "
type: object
properties:
  owner: {$ref: owner.json}
  self: {$ref: '#'}
";
    let owner = r##"{"properties": {
        "pet": {"$ref": "pet.yaml"},
        "root": {"$ref": "../openapi.yaml#/components/schemas/Pet"},
        "name": {"$ref": "pet.yaml#/properties/owner"}
    }}"##;
    let run = run(
        &root,
        &[("schemas/pet.yaml", pet), ("schemas/owner.json", owner)],
    );
    check(
        &run.code(),
        r"
class Owner(BaseModel):
    pet: Pet | None = None
    root: Pet | None = None
    name: Owner | None = None


class Pet(BaseModel):
    owner: Owner | None = None
    self: Pet | None = None


class Shop(BaseModel):
    a: Pet | None = None
    b: Pet | None = None
    c: Pet | None = None
    d: Pet | None = None
    e: Pet | None = None
    f: Pet | None = None
    g: Pet | None = None
    h: Pet | None = None
",
    );
    assert_eq!(run.warnings(), [""; 0]);
    assert_eq!(
        run.loaded,
        [
            "file:///work/api/schemas/pet.yaml",
            "file:///work/api/schemas/owner.json"
        ]
    );
    assert_eq!(
        run.names(),
        [
            ("Pet", "Pet"),
            ("Shop", "Shop"),
            ("schemas/pet.yaml", "Pet"),
            ("schemas/owner.json", "Owner"),
            ("schemas/pet.yaml#/properties/owner", "Owner"),
        ]
    );
}

#[test]
fn names_of_other_documents() {
    let root = openapi(&json!({
        "Money": {"type": "string"},
        "A": {"properties": {
            "a": {"$ref": "common.yaml#/components/schemas/Money"},
            "b": {"$ref": "defs.json#/Size"},
            "c": {"$ref": "linked-list.schema.json"},
            "d": {"$ref": "titled.yaml"},
            "e": {"$ref": "titled.yaml#/properties/inner"},
            "f": {"$ref": "../shared/v1.0/a%20b.yaml#/%24defs/x~1y"},
            "g": {"$ref": "other/defs.json#/Size"},
        }},
        // An inline class would be called like this too.
        "Defs": {"properties": {"x": {"properties": {"y": {}}}}},
        "Later": {"$ref": "defs.json#/DefsX"},
    }));
    let object = r#"{"properties": {"n": {"type": "integer"}}}"#;
    let files = [
        (
            "common.yaml",
            "components: {schemas: {Money: {properties: {n: {}}}}}",
        ),
        (
            "defs.json",
            r#"{"Size": {"enum": [1]}, "DefsX": {"type": "string"}, "Unused": {"$ref": "no.json"}}"#,
        ),
        ("other/defs.json", r#"{"Size": {"enum": [2]}}"#),
        ("linked-list.schema.json", object),
        (
            "titled.yaml",
            "title: Some thing\nproperties: {inner: {properties: {n: {}}}}",
        ),
        (
            "file:///work/shared/v1.0/a b.yaml",
            "$defs: {x/y: {properties: {n: {}}}}",
        ),
    ];
    let run = run(&root, &files);
    assert_eq!(
        run.names(),
        [
            ("Money", "Money"),
            ("A", "A"),
            ("Defs", "Defs"),
            ("Later", "Later"),
            ("common.yaml#/components/schemas/Money", "Money2"),
            ("defs.json#/Size", "Size"),
            ("linked-list.schema.json", "LinkedList"),
            ("titled.yaml", "SomeThing"),
            ("titled.yaml#/properties/inner", "SomeThingInner"),
            ("../shared/v1.0/a b.yaml#/$defs/x~1y", "XY"),
            ("other/defs.json#/Size", "Size2"),
            ("defs.json#/DefsX", "Later"),
        ]
    );
    assert_eq!(run.warnings(), [""; 0]);
}

#[test]
fn an_index_of_schemas() {
    let root = json!({
        "openapi": "3.0.3",
        "paths": {"/pets": {"get": {"responses": {
            "200": response(&json!({"$ref": "schemas/_index.yaml#/Pet"})),
            "404": response(&json!({"type": "array", "items": {"$ref": "schemas/_index.yaml#/Error"}})),
        }}}},
    });
    let index =
        "Pet: {$ref: ./pet-v2.yaml}\nError: {$ref: ./error.yaml}\nOther: {$ref: ./gone.yaml}";
    let files = [
        ("schemas/_index.yaml", index),
        (
            "schemas/pet-v2.yaml",
            "properties: {problem: {$ref: error.yaml}}",
        ),
        ("schemas/error.yaml", "properties: {text: {type: string}}"),
    ];
    let expected = r"
class Error(BaseModel):
    text: str | None = None


class Pet(BaseModel):
    problem: Error | None = None
";
    let found = run(&root, &files);
    check(&found.code(), expected);
    assert_eq!(found.warnings(), [""; 0]);
    // The same with the index as `components.schemas`.
    let mut root = root;
    root["components"] = json!({"schemas": {"$ref": "schemas/_index.yaml"}});
    root["paths"]["/pets"]["get"]["responses"]["200"] =
        response(&json!({"$ref": "#/components/schemas/Pet"}));
    let found = run(&root, &files);
    assert_eq!(
        found.warnings(),
        [r#"Other: external reference "schemas/gone.yaml" (no such file): accepts anything"#]
    );
    let code = found.code().replace("\n\ntype Other = Any\n", "");
    check(&code, expected);
    assert_eq!(found.names()[..2], [("Pet", "Pet"), ("Error", "Error")]);
}

#[test]
fn references_all_over_an_openapi_document() {
    let root = json!({
        "openapi": "3.1.0",
        "paths": {
            "/pets": {"$ref": "paths/pets.yaml"},
            "/pets/{id}": {"get": {"operationId": "getPet", "responses": {
                "200": {"$ref": "#/components/responses/Pet"},
                "404": {"$ref": "responses/not-found.yaml"},
                "default": {"$ref": "common.yaml#/components/responses/Problem"},
            }}},
        },
        "components": {
            "responses": {"Pet": {"$ref": "responses/pet.yaml"}},
            "requestBodies": {"New": {"$ref": "common.yaml#/components/requestBodies/New"}},
        },
    });
    let pets = "
post:
  operationId: createPet
  requestBody: {$ref: '../common.yaml#/components/requestBodies/New'}
  responses:
    '201': {$ref: ../responses/pet.yaml}
    '404': {$ref: ../responses/not-found.yaml}
    '409': {content: {application/json: {schema: {properties: {why: {type: string}}}}}}
";
    let common = "
components:
  requestBodies: {New: {content: {application/json: {schema: {properties: {name: {type: string}}}}}}}
  responses: {Problem: {content: {application/problem+json: {schema: {properties: {title: {type: string}}}}}}}
";
    let files = [
        ("paths/pets.yaml", pets),
        ("common.yaml", common),
        (
            "responses/pet.yaml",
            "content: {application/json: {schema: {$ref: ../pet.yaml}}}",
        ),
        (
            "responses/not-found.yaml",
            "content: {application/json: {schema: {properties: {id: {type: string}}}}}",
        ),
        ("pet.yaml", "properties: {name: {type: string}}"),
    ];
    let options = Options {
        operations: true,
        ..Options::default()
    };
    let run = run_at(Some(ROOT), &root, &files, &options);
    assert_eq!(
        run.names(),
        [
            (
                "common.yaml#/components/requestBodies/New/content/application~1json/schema",
                "NewBody"
            ),
            (
                "responses/not-found.yaml#/content/application~1json/schema",
                "NotFoundResponse"
            ),
            (
                "paths/pets.yaml#/post/responses/409/content/application~1json/schema",
                "CreatePetResponse409"
            ),
            (
                "common.yaml#/components/responses/Problem/content/application~1problem+json/schema",
                "ProblemResponse"
            ),
            ("pet.yaml", "Pet"),
        ]
    );
    assert_eq!(run.warnings(), [""; 0]);
    // Without the option there is still the schema.
    let run = run_at(Some(ROOT), &root, &files, &Options::default());
    check(
        &run.code(),
        "class Pet(BaseModel):\n    name: str | None = None\n",
    );
}

#[test]
fn schemas_only_a_discriminator_mentions() {
    let pet = "
required: [kind]
properties: {kind: {type: string}}
discriminator: {propertyName: kind, mapping: {cat: ./cat.yaml, dog: 'all.yaml#/components/schemas/Dog', cow: cow.yaml, x: Unknown}}
";
    let files = [
        ("schemas/pet.yaml", pet),
        (
            "schemas/cat.yaml",
            "allOf: [{$ref: pet.yaml}, {properties: {lives: {type: integer}}}]",
        ),
        (
            "schemas/all.yaml",
            "components:
  schemas:
    Dog: {discriminator: {propertyName: kind, mapping: {pug: Pug}}, properties: {kind: {type: string}}}
    Pug: {allOf: [{$ref: '#/components/schemas/Dog'}, {properties: {snores: {type: boolean}}}]}",
        ),
    ];
    let root = openapi(&json!({"Pet": {"$ref": "schemas/pet.yaml"}}));
    let run = run(&root, &files);
    let code = run.code();
    for class in ["Pet(BaseModel)", "Cat(Pet)", "Dog(BaseModel)", "Pug(Dog)"] {
        assert!(code.contains(&format!("class {class}")), "{code}");
    }
    assert_eq!(
        run.warnings(),
        [r#"schemas/pet.yaml: external reference "schemas/cow.yaml" (no such file): left out"#]
    );
}

#[test]
fn what_is_missing_is_a_warning() {
    let root = json!({
        "openapi": "3.1.0",
        "components": {"schemas": {"A": {"properties": {
            "gone": {"$ref": "gone.yaml#/x"},
            "broken": {"$ref": "sub/broken.json"},
            "old": {"$ref": "old.json"},
            "nowhere": {"$ref": "ok.yaml#/x/y"},
            "anchor": {"$ref": "ok.yaml#nope"},
            "url": {"$ref": "https://a.example/x.json#/y"},
            "ftp": {"$ref": "ftp://a.example/x.json"},
            "host": {"$ref": r"\\server\share\x.yaml"},
            "ok": {"$ref": "ok.yaml"},
        }}}},
        "paths": {"/a": {"$ref": "paths/a.yaml"}},
    });
    let files = [
        ("sub/broken.json", "{"),
        (
            "old.json",
            r#"{"$schema": "http://json-schema.org/draft-03/schema#"}"#,
        ),
        ("ok.yaml", "properties: {inner: {$ref: sub/missing.yaml}}"),
    ];
    let run = run(&root, &files);
    let warnings = run.warnings().join("\n");
    check(
        &warnings,
        r#"
A.gone: external reference "gone.yaml#/x" (no such file): accepts anything
A.broken: external reference "sub/broken.json" (invalid JSON: EOF while parsing an object at line 1 column 1): accepts anything
A.old: external reference "old.json" (JSON Schema before draft 4 is not supported): accepts anything
A.nowhere: unresolvable reference "ok.yaml#/x/y": accepts anything
A.anchor: unresolvable reference "ok.yaml#nope": accepts anything
A.url: external reference "https://a.example/x.json#/y" (not found): accepts anything
A.ftp: external reference "ftp://a.example/x.json" (neither a file nor a URL): accepts anything
A.host: external reference "\\\\server\\share\\x.yaml" (on another computer): accepts anything
Ok.inner: external reference "sub/missing.yaml" (no such file): accepts anything
#/paths/~1a: external reference "paths/a.yaml" (no such file): left out"#,
    );
    // With nothing left, the reason is in the error.
    let root = json!({"openapi": "3.1.0", "paths": {"/a": {"$ref": "paths/a.yaml"}}});
    let error = self::run(&root, &[]).result.unwrap_err().to_string();
    assert!(
        error.contains(r#""paths/a.yaml" (no such file)"#),
        "{error}"
    );
}

#[test]
fn inputs_without_a_location() {
    let root = openapi(&json!({"A": {"properties": {
        "file": {"$ref": "a.yaml"},
        "absolute": {"$ref": "/work/api/a.yaml"},
        "uri": {"$ref": "file:///work/api/a.yaml"},
        "drive": {"$ref": r"C:\a.yaml"},
        "url": {"$ref": "https://a.example/b.yaml"},
    }}}));
    let files = [
        ("a.yaml", "{}"),
        ("https://a.example/b.yaml", "type: string"),
    ];
    let run = run_at(None, &root, &files, &Options::default());
    assert_eq!(run.loaded, ["https://a.example/b.yaml"]);
    let warnings = run.warnings().join("\n");
    check(
        &warnings,
        r#"
A.file: external reference "a.yaml" (there is no `base` to find it from): accepts anything
A.absolute: external reference "/work/api/a.yaml" (there is no `base` to find it from): accepts anything
A.uri: external reference "file:///work/api/a.yaml" (only files may refer to files): accepts anything
A.drive: external reference "C:\\a.yaml" (only files may refer to files): accepts anything"#,
    );
    // Without a loader nothing is looked for.
    let generated = generate(root.to_string().as_bytes(), &Options::default()).unwrap();
    assert_eq!(
        generated.warnings[0].to_string(),
        r#"A.file: external reference "a.yaml": accepts anything"#
    );
}

#[test]
fn the_web_never_leads_to_a_file() {
    let evil = r##"{
        "$defs": {"based": {"$id": "file:///work/api/base.json", "properties": {"x": {"$ref": "secret.json"}}}},
        "properties": {
            "uri": {"$ref": "file:///work/api/secret.json"},
            "short": {"$ref": "file:secret.json"},
            "drive": {"$ref": "C:/work/secret.json"},
            "based": {"$ref": "#/$defs/based"},
            "redirect": {"$ref": "redirect.json"},
            "path": {"$ref": "/work/api/secret.json"},
            "known": {"$ref": "file:///work/api/openapi.yaml"}
        }
    }"##;
    let files = [
        ("https://a.example/x/evil.json", evil),
        (
            "https://a.example/x/redirect.json",
            "-> file:///work/api/secret.json",
        ),
        ("secret.json", r#"{"title": "Secret"}"#),
    ];
    let reference = json!({"A": {"$ref": "https://a.example/x/evil.json"}});
    for location in [Some(ROOT), Some("https://a.example/openapi.yaml"), None] {
        let run = run_at(location, &openapi(&reference), &files, &Options::default());
        let loaded: Vec<&str> = run.loaded.iter().map(String::as_str).collect();
        assert_eq!(
            loaded,
            [
                "https://a.example/x/evil.json",
                "https://a.example/x/redirect.json",
                "https://a.example/work/api/secret.json",
            ]
        );
        assert_eq!(run.warnings().len(), 7, "{:?}", run.warnings());
    }
}

#[test]
fn redirects_are_the_base() {
    let files = [
        (
            "https://a.example/latest.json",
            "-> https://a.example/v2/pet.json",
        ),
        (
            "https://a.example/v2/pet.json",
            r##"{"properties": {"tag": {"$ref": "tag.json"}, "me": {"$ref": "#"}, "too": {"$ref": "pet.json"}}}"##,
        ),
        ("https://a.example/v2/tag.json", r#"{"type": "string"}"#),
    ];
    let root = openapi(&json!({"Pet": {"$ref": "HTTPS://A.example/x/../latest.json"}}));
    let run = run(&root, &files);
    check(
        &run.code(),
        r"
type Tag = str


class Pet(BaseModel):
    tag: Tag | None = None
    me: Pet | None = None
    too: Pet | None = None
",
    );
    assert_eq!(run.names()[1].0, "https://a.example/latest.json");
}

#[test]
fn ids_come_before_loading() {
    let root = json!({
        "$id": "https://a.example/schemas/root.json",
        "properties": {
            "bundled": {"$ref": "bundled.json"},
            "neighbour": {"$ref": "sub/neighbour.json"},
            "again": {"$ref": "https://a.example/schemas/sub/neighbour.json"},
            "named": {"$ref": "https://b.example/named.json#here"},
            "web": {"$ref": "web.json"},
        },
        "$defs": {"bundled": {"$id": "bundled.json", "type": "integer"}},
    });
    let files = [
        ("bundled.json", r#"{"type": "string"}"#),
        (
            "sub/neighbour.json",
            r#"{
                "$id": "https://a.example/schemas/sub/neighbour.json",
                "properties": {"root": {"$ref": "../root.json"}},
                "$defs": {"x": {"$id": "https://b.example/named.json", "$defs": {"y": {"$anchor": "here", "enum": ["y"]}}}}
            }"#,
        ),
        (
            "https://a.example/schemas/web.json",
            r#"{"type": "boolean"}"#,
        ),
    ];
    let run = run_at(
        Some("file:///work/api/root.json"),
        &root,
        &files,
        &Options::default(),
    );
    check(
        &run.code(),
        r#"
type Bundled = int


class Neighbour(BaseModel):
    root: Openapi | None = None


type XY = Literal["y"]

type Web = bool


class Openapi(BaseModel):
    bundled: Bundled | None = None
    neighbour: Neighbour | None = None
    again: Neighbour | None = None
    named: XY | None = None
    web: Web | None = None
"#,
    );
    assert_eq!(
        run.loaded,
        [
            "file:///work/api/sub/neighbour.json",
            "file:///work/api/web.json",
            "https://a.example/schemas/web.json",
        ]
    );
}

#[test]
fn every_document_has_its_dialect() {
    let siblings = r##"{
        "SCHEMA": "URI",
        "definitions": {"base": {"properties": {"a": {"type": "string"}}}},
        "properties": {"x": {"$ref": "#/definitions/base", "properties": {"b": {"type": "string"}}, "required": ["b"]}}
    }"##;
    let new = siblings
        .replace("SCHEMA", "$schema")
        .replace("URI", "https://json-schema.org/draft/2020-12/schema");
    let old = siblings
        .replace("SCHEMA", "$schema")
        .replace("URI", "http://json-schema.org/draft-07/schema#");
    let files = [
        ("new.json", new.as_str()),
        ("old.json", old.as_str()),
        ("same.json", siblings),
    ];
    for (version, same) in [("3.0.3", "BaseModel"), ("3.1.0", "Base3")] {
        let root = json!({"openapi": version, "components": {"schemas": {
            "New": {"$ref": "new.json"}, "Old": {"$ref": "old.json"}, "Same": {"$ref": "same.json"},
        }}});
        let code = run(&root, &files).code();
        assert!(code.contains("class NewX(Base):\n    b: str\n"), "{code}");
        assert!(!code.contains("OldX"), "{code}");
        assert_eq!(
            code.contains(&format!("class SameX({same})")),
            version == "3.1.0",
            "{code}"
        );
    }
}

#[test]
fn a_component_with_more_than_a_reference() {
    let root = openapi(&json!({
        "Described": {"$ref": "pet.yaml", "description": "Mine."},
        "Again": {"$ref": "pet.yaml"},
        "Extended": {"$ref": "dog.yaml", "properties": {"b": {"type": "integer"}}},
        "Optional": {"$ref": "cat.yaml", "nullable": true},
    }));
    let files = [
        (
            "pet.yaml",
            "description: Theirs.\nproperties: {a: {type: string}}",
        ),
        ("dog.yaml", "properties: {a: {type: string}}"),
        ("cat.yaml", "properties: {a: {type: string}}"),
    ];
    let code = run(&root, &files).code();
    check(
        &code,
        r#"
class Described(BaseModel):
    """Mine."""

    a: str | None = None


type Again = Described


class Dog(BaseModel):
    a: str | None = None


class Extended(Dog):
    b: int | None = None


class Cat(BaseModel):
    a: str | None = None


type Optional = Cat | None
"#,
    );
}

#[test]
fn a_json_schema_that_is_a_file() {
    let run_schema = |root: Value, files: &[(&str, &str)]| {
        run_at(
            Some("file:///work/api/root.json"),
            &root,
            files,
            &Options::default(),
        )
    };
    let files = [("a.json", r#"{"properties": {"b": {"$ref": "root.json"}}}"#)];
    // The document itself is only a reference: it has the name of the document.
    let run = run_schema(json!({"title": "Main", "$ref": "a.json"}), &files);
    assert_eq!(run.names(), [("#", "Main"), ("a.json", "Main")]);
    check(
        &run.code(),
        "class Main(BaseModel):\n    b: Main | None = None\n",
    );
    // Files that only refer to each other.
    let circle = [
        ("a.json", r#"{"$ref": "b.json"}"#),
        ("b.json", r#"{"$ref": "a.json"}"#),
    ];
    let run = run_schema(json!({"properties": {"x": {"$ref": "a.json"}}}), &circle);
    assert_eq!(
        run.warnings(),
        ["A: refers only to itself: accepts anything"]
    );
    let code = run.code();
    assert!(code.contains("type A = Any"), "{code}");
}

#[test]
fn pointers_with_odd_characters() {
    let root = openapi(&json!({"A": {"properties": {
        "a": {"$ref": "odd%23%3F%2525.yaml#/50%25%20a~1b~0c/items/0"},
        "b": {"$ref": "odd%23?%2525.yaml#/50%25 a~1b~0c/items/0"},
    }}}));
    let files = [(
        "odd%23%3F%2525.yaml",
        "'50% a/b~c': {items: [{properties: {x: {$ref: '#/%25'}}}]}\n'%': {type: integer}",
    )];
    let run = run(&root, &files);
    assert_eq!(run.warnings(), [""; 0]);
    let code = run.code();
    assert!(code.contains("x: Model | None"), "{code}");
    assert_eq!(run.loaded.len(), 1);
}

fn json_schema(root: &Value, files: &[(&str, &str)]) -> Run {
    let location = Some("file:///work/api/root.json");
    run_at(location, root, files, &Options::default())
}

#[test]
fn a_refused_reference_is_no_label() {
    let evil = r#"{"$id": "file:///any/", "properties": {
        "refused": {"$ref": "secret.json"},
        "part": {"$ref": "secret.json#/properties/s"},
        "union": {"anyOf": [{"$ref": "secret.json"}, {"type": "integer"}], "properties": {"a": {}}}
    }}"#;
    let root = openapi(&json!({
        "Secret": {"$ref": "secret.json"},
        "Evil": {"$ref": "https://evil.example/evil.json"},
    }));
    let files = [
        (
            "secret.json",
            r#"{"properties": {"s": {"type": "string"}}}"#,
        ),
        ("https://evil.example/evil.json", evil),
    ];
    let run = run(&root, &files);
    let code = run.code();
    assert!(
        code.contains("refused: Any = None\n    part: Any = None\n"),
        "{code}"
    );
    assert!(
        !code.contains(": Secret") && !code.contains("[Secret"),
        "{code}"
    );
    let warnings = run.warnings().join("\n");
    for expected in [
        r#"Evil.refused: external reference "secret.json" (only files may refer to files): accepts anything"#,
        r#"Evil.part: external reference "secret.json#/properties/s" (only files may refer to files): accepts anything"#,
    ] {
        assert!(warnings.contains(expected), "{warnings}");
    }
    // Neither is one from a parameter that is lowered without a `schema`.
    let root = json!({
        "swagger": "2.0",
        "definitions": {"Secret": {"$ref": "secret.json"}},
        "paths": {"/a": {"get": {"parameters": [{"$ref": "https://evil.example/p.json"}]}}},
    });
    let items = r#"{"$id": "file:///any/", "name": "p", "in": "query", "type": "array",
        "items": {"properties": {"default": {"$ref": "secret.json"}}},
        "allOf": [{"properties": {"default": {"$ref": "secret.json"}}}]}"#;
    let files = [files[0], ("https://evil.example/p.json", items)];
    let options = Options {
        parameters: true,
        ..Options::default()
    };
    let code = run_at(Some(ROOT), &root, &files, &options).code();
    assert!(code.contains("class GetAQueryPItem"), "{code}");
    assert!(
        !code.contains(": Secret") && !code.contains("[Secret"),
        "{code}"
    );
}

#[test]
fn escaped_labels_of_shared_parameters() {
    let parameter = "Filter: {name: filter, in: query, schema: {properties: {'50%': {}}}}";
    let options = Options {
        parameters: true,
        ..Options::default()
    };
    for (reference, file) in [
        (
            "../100% #/params.yaml#/Filter",
            "file:///work/100%25 %23/params.yaml",
        ),
        (
            "https://a.example/my%20specs/p.yaml?a=%25#/Filter",
            "https://a.example/my%20specs/p.yaml?a=%25",
        ),
    ] {
        let reference = reference.replace(" #/p", " %23/p");
        let root = json!({"openapi": "3.1.0", "paths": {"/a": {"get": {
            "parameters": [{"$ref": reference}],
        }}}});
        let run = run_at(Some(ROOT), &root, &[(file, parameter)], &options);
        assert_eq!(run.warnings(), [""; 0]);
        let code = run.code();
        assert!(code.contains("filter: FilterParameter | None"), "{code}");
    }
}

#[test]
fn mappings_relative_to_another_file() {
    let animal = "
oneOf: [{$ref: feline.yaml}, {$ref: ../canine.yaml}]
discriminator: {propertyName: kind, mapping: {meow: ./feline.yaml, wuff: ../canine.yaml}}
";
    let files = |constants: bool| {
        let member = |kind: &str| {
            let schema = if constants {
                format!("const: {kind}")
            } else {
                "type: string".into()
            };
            format!("required: [kind]\nproperties: {{kind: {{{schema}}}}}")
        };
        (member("meow"), member("wuff"))
    };
    let root = openapi(&json!({"Animal": {"$ref": "sub/animal.yaml"}}));
    for constants in [true, false] {
        let (feline, canine) = files(constants);
        let files = [
            ("sub/animal.yaml", animal),
            ("sub/feline.yaml", feline.as_str()),
            ("canine.yaml", canine.as_str()),
        ];
        let run = run(&root, &files);
        // The tags are the constants of the members. Without them, the members are tried.
        let code = run.code();
        assert_eq!(code.contains("discriminator="), constants, "{code}");
        assert_eq!(run.warnings().len(), usize::from(!constants));
        assert_eq!(
            code.contains(r#"kind: Literal["meow"]"#),
            constants,
            "{code}"
        );
    }
}

#[test]
fn neighbours_of_a_file_with_an_id() {
    let neighbour = [("b.json", r#"{"title": "Near"}"#)];
    for id in [
        "https://a.example",
        "https://A.Example/root.json",
        "HTTPS://a.example/x/../root.json",
    ] {
        let root = json!({"$id": id, "properties": {"b": {"$ref": "https://a.example/b.json"}}});
        let run = json_schema(&root, &neighbour);
        assert_eq!(run.loaded, ["file:///work/api/b.json"], "{id}");
        assert_eq!(run.warnings(), [""; 0]);
    }
    let root = json!({
        "$id": "https://a.example/s/root.json",
        "properties": {"folder": {"$ref": "https://a.example/s/"}},
    });
    let run = json_schema(&root, &[("https://a.example/s/", r#"{"type": "string"}"#)]);
    assert_eq!(run.loaded, ["https://a.example/s/"]);
    assert!(!run.code().contains("folder: Openapi"), "{}", run.code());
}

#[test]
fn ignored_siblings_are_not_loaded() {
    let siblings = json!({
        "$ref": "#/definitions/Base",
        "properties": {"x": {"$ref": "https://a.example/unused.json"}},
        "allOf": [{"$ref": "unused.json"}],
        "discriminator": {"propertyName": "x", "mapping": {"a": "unused.json"}},
    });
    let object = json!({"properties": {"a": {"$ref": "used.json"}}});
    let files = [("used.json", r#"{"type": "string"}"#)];
    let mut root = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "properties": {"a": siblings},
        "definitions": {"Base": object},
    });
    let run = json_schema(&root, &files);
    assert_eq!(run.loaded, ["file:///work/api/used.json"]);
    assert_eq!(run.warnings(), [""; 0]);
    // The definitions of a document that is a reference itself are used.
    root["$ref"] = json!("#/definitions/Base");
    let run = json_schema(&root, &files);
    assert_eq!(run.loaded, ["file:///work/api/used.json"]);
    // Newer drafts use them.
    root["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    assert_eq!(
        json_schema(&root, &files).loaded,
        [
            "file:///work/api/unused.json",
            "file:///work/api/used.json",
            "https://a.example/unused.json"
        ]
    );
    // In OpenAPI, bodies and parameters have the same rule in all versions.
    let unused = response(&json!({"$ref": "unused.json"}));
    let mut body = unused.clone();
    body["$ref"] = json!("#/components/responses/Ok");
    let media = json!({"$ref": "media.yaml", "schema": {"$ref": "unused.json"}});
    let root = json!({
        "openapi": "3.1.0",
        "paths": {"/a": {"get": {"responses": {
            "200": body,
            "400": {"content": {"application/json": media}},
        }}}},
        "components": {"responses": {"Ok": response(&object)}},
    });
    let files = [files[0], ("media.yaml", "schema: {type: integer}")];
    let options = Options {
        operations: true,
        ..Options::default()
    };
    let run = run_at(Some(ROOT), &root, &files, &options);
    assert_eq!(run.warnings(), [""; 0]);
    let code = run.code();
    assert!(code.contains("Response400 = int"), "{code}");
}

#[test]
fn a_missing_list_of_schemas() {
    for root in [
        json!({"openapi": "3.1.0", "components": {"schemas": {"$ref": "gone.yaml"}}}),
        json!({"openapi": "3.1.0", "components": {"$ref": "gone.yaml"}}),
    ] {
        let error = run(&root, &[]).result.map(|g| g.code).unwrap_err();
        assert!(error.to_string().contains("gone.yaml"), "{error}");
    }
}

#[test]
fn pointers_through_references_in_a_file() {
    let other = "
components: {schemas: {$ref: '#/defs'}}
defs: {Pet: {properties: {a: {type: string}}}, Loop: {$ref: '#/defs/Loop/x'}}
";
    let root = openapi(&json!({
        "A": {"$ref": "other.yaml#/components/schemas/Pet"},
        "B": {"$ref": "other.yaml#/defs/Pet"},
        "C": {"$ref": "other.yaml#/defs/Loop"},
    }));
    let run = run(&root, &[("other.yaml", other)]);
    let code = run.code();
    assert!(code.contains("class A(BaseModel)"), "{code}");
    assert!(code.contains("type B = A"), "{code}");
    assert_eq!(run.warnings().len(), 1, "{:?}", run.warnings());
}

#[test]
fn labels_of_another_drive() {
    let root = openapi(&json!({"A": {"$ref": r"C:\shared\a.json"}}));
    let files = [
        (
            "file:///C:/shared/a.json",
            r#"{"properties": {"b": {"$ref": "./sub/../100% b.yaml"}}}"#,
        ),
        ("file:///C:/shared/100%25 b.yaml", "type: string"),
    ];
    let location = Some("file:///D:/api/openapi.yaml");
    let run = run_at(location, &root, &files, &Options::default());
    let names = run.names();
    assert_eq!(names[1].0, "C:/shared/a.json");
    assert_eq!(names[2].0, "C:/shared/100%25 b.yaml");
}
