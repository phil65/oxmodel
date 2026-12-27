# AGENTS.md (`oxmodel`)

## Overview

`oxmodel` generates Pydantic v2 models from OpenAPI documents and JSON Schemas. It is not a port of
datamodel-code-generator: fewer options, its own output style, and the goal that the models
accept exactly what the schemas allow, or warn. The README is the user documentation (output, options,
what is missing, benchmarks); keep it in step with behavior changes.

## Layout

- `crates/oxmodel/`: the library, a pipeline:
  - `formats`: only for other formats: Avro, GraphQL, Protobuf (`lexer` for these two) and examples → JSON Schema, with
    what it can't say as warnings. Keywords that start with `x-oxmodel-` are for oxmodel itself.
  - `document`: JSON / YAML → `serde_json::Value`, references, named schemas.
  - `external`: only if references lead out of the document: loads the other ones (through a callback, there is no I/O
    in this crate) and rewrites the references to `#/pointer` or `label#/pointer`, see its module comment.
    `uri`: the one spelling of a place, and Windows paths.
  - `json_schema`: only for JSON Schema documents: rewrites references by `$id` and anchor to pointers (dynamic ones
    if there is one place they can lead to), drafts.
  - `operations`: all operations of a document, with those of callbacks. Only with the option: inline schemas of request
    bodies and responses, and their names.
  - `parameters`: only with the options: object schemas made from the parameters of operations and the headers of responses.
  - `lower`: schemas → IR. A schema is a list of `Part`s that all have to hold (own keywords, `allOf`
    members, unions). `plan_object` decides between base class, flattening and `dict`;
    `distribute` multiplies out unions next to other keywords; `merge` combines scalar schemas.
    `lower/own`: own types and names from the options.
  - `validators`: only with the option: keywords that types can't express as tests of the raw value (`Ty::Checked`,
    `Class::checks`). `Checker` reads schemas, `checks` has the tests and evaluates them for defaults, `python` writes them
    and has the helper functions for the module.
  - `ir`: types, classes, aliases.
  - `overlap`: which classes have to keep unknown properties, as a value may match several members of an `anyOf`.
  - `finalize`: what needs all definitions: identical classes (option), `overlap`, numbers next to boolean literals, `null` of referenced classes, regex engines, field names,
    discriminators, defaults (in this order: each step reads the ones before).
  - `targets`: only for other output formats than Pydantic: what the types become that these don't have (`msgspec` has many
    rules for unions), with warnings.
  - `enums`: only with the option: enum classes, their members, and where a `Literal` of the members is needed.
  - `select`: only with the options: what is generated of all definitions, and which warnings are about it
    (`Lowerer::heard`: a type from the `memo` brings its warnings along).
  - `extras`: only with the option: title, examples and extensions as arguments of `Field` and `ConfigDict`. Classes
    inherit the latter, so a subclass resets what its base says about itself.
  - `order`: definitions after those they use; bases always first.
  - `emit` + `layout` + `python`: Python code in the layout of `ruff format`; literals and docstrings. With `types_module`, two modules.
    `emit/plain`: the classes that are no Pydantic models, and defaults as Python values.
- `crates/oxmodel-cli/`: the `oxmodel` command (a library too, for the wheel). `load`: reads files and fetches URLs.
  `headers`: which place gets the headers for it.
- `crates/oxmodel-py/`: PyO3 bindings, PyPI `oxmodel`; the wheel has the command as well.
- `scripts/conformance.py`: the check that matters most, see below.

## Commands

```bash
cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test -p oxmodel -p oxmodel-cli
cd crates/oxmodel-py && uv sync && uv run pytest -q
uv sync --reinstall-package oxmodel            # after Rust changes (a dev build: quick, slow code)
uvx ruff format . && uvx ruff check .          # in the root
cd crates/oxmodel-py && uvx ty check python tests ../../scripts --python .venv --extra-search-path ../../scripts

# random payloads from the schemas, judged by jsonschema, against the generated models
uv run --project crates/oxmodel-py python scripts/conformance.py openapi.yaml --seconds 40
# damaged documents: no crash, no hang, and the models still work
uv run --project crates/oxmodel-py python scripts/fuzz.py openapi.yaml --seconds 30
# Avro, GraphQL and Protobuf against the libraries for them
uv run --project crates/oxmodel-py --group formats python scripts/formats.py scripts/samples/*.* --seconds 10
# the official JSON Schema suite (a clone of it); `--loose` shows what is accepted without a warning
uv run --project crates/oxmodel-py python scripts/suite.py JSON-Schema-Test-Suite --draft 2020
```

`conformance.py` reads documents in several files, and has `--operations`, `--parameters`, `--response-headers` and
`--output-format` (`fuzz.py` has it too, both need `--group formats` for `msgspec`). With `--validators`
(the other two have it too) it also breaks the keywords that the validators enforce: `silent` (accepted without a warning)
has to be 0 as well.
Both of the first two read JSON Schemas too (`--levels 6` for recursive ones, where `jsonschema` is slow).

Run the conformance check on a few large specifications (GitHub, Stripe, OpenAI, Kubernetes) after any
change in `lower`, `merge` or `finalize`. `rejected` and `changed` have to be 0.

## Invariants

- **Never reject a valid payload** (one deliberate exception: `validate_by_name`, see the README). Where a keyword can't be expressed, the type gets wider and there is
  a warning; a keyword is never dropped silently (`UNSUPPORTED`, `check_keywords`).
- **Validators only add checks**: without the option the output is the same as if they didn't exist, and with it
  the types are. Where the specification or a keyword leaves a test open, `Side` says which values it lets through: one that is
  valid in some reading is never refused, and there is a warning.
- **Bases are classes that exist.** `lower_conjunction` lowers what a schema refers to first; `class_of`
  looks at the result. In a circular `allOf` there is none yet, and the schema is flattened.
- **A field's name can't hide a type** that its class or a subclass reads, nor be another property of
  the family (`finalize::families`).
- **A document from the web never makes oxmodel read a file**, and neither does one without a location
  (`Source::is_local` in `external`; tests `the_web_never_leads_to_a_file`).
- **Headers are secrets**: `Fetch` sends them to one scheme, host and port, checked at every redirect, and no message has
  them, not even that about a wrong argument (`crates/oxmodel-cli/tests/headers.rs`).
- **No path of this computer in the output**: a label is what the references say (`Linker::label`).
- **Names don't depend on a selection** (`--only`), and nothing that is generated loses its warnings by one.
- **Names and paths in the options are checked** before they get into the code (`lower/own`), and none can collide with
  what the module imports (`names::home`).
- **Text from the document is data.** It gets into the code through `python::string`, `python::docstring` and
  `names` only; the test `text_from_the_document_stays_text` covers it.
- **No value changes silently**: a format becomes a Python type only if that keeps the value (`duration` is `str`). The
  README lists the exceptions under "Differences on the way back".
- The same property schema gives the same class (`memo`), however it is reached.
- Names don't depend on what refers to a component: components take their names first, those that are
  class names already before the others. Schemas of other documents come next, before all inline ones.
  The one exception are names of builtins (`Exception`) in circles, see `finalize::rename_builtins`.
- The output needs no formatter: `test_code_is_formatted_like_ruff`.

## Specs

| Spec | URL | Targets | Code | Update check |
|---|---|---|---|---|
| OpenAPI | https://spec.openapis.org/oas/latest.html | 3.0, 3.1, of 3.2 the methods and `querystring` (and `definitions` of Swagger 2.0) | `document.rs`, `lower.rs` | new minor versions |
| JSON Schema | https://json-schema.org/specification | draft 4 to 2020-12 (without a really dynamic `$dynamicRef`) | `json_schema.rs`, `lower.rs`, `merge.rs` | new drafts |
| Avro | https://avro.apache.org/docs/current/specification/ | 1.12 | `formats/avro.rs` | new logical types |
| GraphQL | https://spec.graphql.org/ | September 2025, type system documents | `formats/graphql.rs` | new editions |
| Protobuf | https://protobuf.dev/programming-guides/json/ | proto2, proto3, editions, as JSON | `formats/protobuf.rs` | new editions |
| msgspec | https://jcristharif.com/msgspec/ | 0.23 (types, constraints, tagged unions) | `targets.rs`, `emit/plain.rs` | new minor versions |
| Pydantic | https://docs.pydantic.dev/latest/ | 2.11+ (`validate_by_name`, `serialize_by_alias`) | `emit.rs`, `names.rs` (reserved names) | new minor versions |

## Conventions

Rust edition 2024, MSRV 1.95; Python >= 3.14 with the owner's ruff rules (`ruff.toml`) and ty. All packages
share the version in `Cargo.toml` (`[workspace.package]`, plus the `oxmodel` dependency in
`crates/oxmodel-cli/Cargo.toml`).

## Releasing

Bump both versions, `cargo update -w`, commit, push, tag `vX.Y.Z`, then publish a GitHub release for the tag. It runs
`release_python.yml` (PyPI), `release_crates.yml` (crates.io), both with Trusted Publishing, and `release_cli.yml`
(binaries attached to the release). Releasing needs the owner's OK.
