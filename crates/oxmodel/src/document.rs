//! Reading a document and resolving pointers into it.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;

use serde::de::{Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use serde_saphyr::Spanned;

use crate::external::{self, Links, Loader, Unresolved};
use crate::json_schema::{self, Dialect};
use crate::merge::type_names;
use crate::names::pascal_case;

/// Why a document can't be turned into models.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("the source is not valid UTF-8: {0}")]
    Encoding(#[from] std::str::Utf8Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid YAML: {0}")]
    Yaml(String),
    #[error("invalid {format}, line {line}: {message}")]
    Syntax {
        format: &'static str,
        line: usize,
        message: String,
    },
    #[error("invalid Avro schema: {0}")]
    Avro(String),
    #[error("not an OpenAPI document or JSON Schema: {0}")]
    UnknownDocument(&'static str),
    #[error("nothing to generate, as other documents are missing: {0}")]
    MissingDocuments(String),
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    #[error("invalid class name {0:?}: {1}")]
    ClassName(String, &'static str),
    #[error("invalid base class {0:?}: expected a dotted path like `package.module.Class`")]
    BaseClass(String),
    #[error("invalid types module {0:?}: expected a dotted path like `package.module`")]
    TypesModule(String),
    #[error("invalid {option} {key:?} = {value:?}: {problem}")]
    Own {
        /// What it is: a name, a type, ...
        option: &'static str,
        key: String,
        value: String,
        problem: String,
    },
    #[error("can't select {0:?}: {1}")]
    Selection(String, &'static str),
    #[error("`{0}` is only for Pydantic models, not for other output formats")]
    OnlyPydantic(&'static str),
    #[error("a base class is needed to leave aliases or their settings to it")]
    NoBaseForAliases,
}

/// A schema that gets a definition of its own.
pub struct Named<'a> {
    /// What the document calls it; for a schema without a name, its pointer.
    pub key: String,
    /// Empty if the schema itself is not in the document.
    pub pointer: String,
    /// Text to make the class name from.
    pub name: String,
    pub schema: &'a Value,
}

/// Something in the document, or in one it refers to.
#[derive(Clone)]
pub struct Entry<'a> {
    /// Its key in the map it is from.
    pub key: &'a str,
    pub pointer: String,
    pub value: &'a Value,
}

/// A parsed OpenAPI document or JSON Schema, with the documents it refers to.
pub struct Document {
    root: Value,
    links: Links,
    /// Where the maps with the named schemas are.
    prefixes: &'static [&'static [&'static str]],
    /// Whether the document itself is a schema.
    pub is_schema: bool,
    /// `$ref` can have siblings: in OpenAPI 3.1 and JSON Schema 2019-09 and later.
    pub json_schema_dialect: bool,
}

impl Document {
    /// `location`: the URI that references are relative to; `loader` gets what they lead to.
    pub fn parse<'l>(
        source: &[u8],
        location: Option<&str>,
        loader: Option<&'l mut Loader<'l>>,
    ) -> Result<Self, Error> {
        let mut root = parse_value(source)?;
        let Some(object) = root.as_object() else {
            return Err(Error::UnknownDocument("the top level is not an object"));
        };
        let (prefixes, is_schema): (&[&[&str]], bool) = if object.contains_key("openapi") {
            (&[&["components", "schemas"]], false)
        } else if object.contains_key("swagger") {
            (&[&["definitions"]], false)
        } else if json_schema::is_schema(object) {
            (&[&["$defs"], &["definitions"]], true)
        } else {
            let problem = "no `openapi` version and no schema keywords";
            return Err(Error::UnknownDocument(problem));
        };
        let dialect = if is_schema {
            json_schema::prepare(&mut root)?
        } else {
            openapi_dialect(object)
        };
        let location = location.unwrap_or_default();
        let links = external::link(&mut root, is_schema, dialect, location, loader);
        Ok(Self {
            root,
            links,
            prefixes,
            is_schema,
            json_schema_dialect: dialect.siblings,
        })
    }

    /// A JSON Schema that refers to nothing but itself.
    pub fn from_schema(root: Value) -> Self {
        Self {
            root,
            links: Links::default(),
            prefixes: &[&["$defs"]],
            is_schema: true,
            json_schema_dialect: true,
        }
    }

    pub fn is_swagger(&self) -> bool {
        self.root.get("swagger").is_some() && self.root.get("openapi").is_none()
    }

    pub fn root(&self) -> &Value {
        &self.root
    }

    /// This document and those it refers to.
    pub fn roots(&self) -> impl Iterator<Item = &Value> {
        std::iter::once(&self.root).chain(self.links.files.values())
    }

    /// The named schemas in document order.
    pub fn schemas(&self) -> Result<Vec<Named<'_>>, Error> {
        let mut schemas = Vec::new();
        let mut found = self.is_schema;
        for prefix in self.prefixes {
            let Some(named) = self.map(prefix) else {
                continue;
            };
            found = true;
            schemas.extend(named.into_iter().map(|entry| Named {
                key: entry.key.into(),
                pointer: entry.pointer,
                name: entry.key.into(),
                schema: entry.value,
            }));
        }
        if found {
            return Ok(schemas);
        }
        let missing = self.links.unresolved.iter();
        let missing = missing.filter(|unresolved| unresolved.reason.is_some());
        let missing: Vec<_> = missing.take(3).map(Unresolved::message).collect();
        Err(if missing.is_empty() {
            Error::UnknownDocument("no component schemas (`components.schemas`)")
        } else {
            Error::MissingDocuments(missing.join(", "))
        })
    }

    /// What is used as a schema in the documents this one refers to, as references.
    pub fn external_schemas(&self) -> &[String] {
        &self.links.schemas
    }

    /// The references to other documents that lead nowhere.
    pub fn unresolved(&self) -> &[Unresolved] {
        &self.links.unresolved
    }

    /// Which of the [`unresolved`](Self::unresolved) ones a reference is.
    pub fn unresolved_index(&self, reference: &str) -> Option<usize> {
        let index = reference.strip_prefix("#?")?.parse().ok()?;
        (index < self.links.unresolved.len()).then_some(index)
    }

    /// What to say about a reference that leads nowhere.
    pub fn problem(&self, reference: &str) -> String {
        match self.unresolved_index(reference) {
            Some(index) => self.links.unresolved[index].message(),
            None if reference.starts_with('#') => format!("unresolvable reference {reference:?}"),
            None => format!("external reference {reference:?}"),
        }
    }

    /// The map at some keys of the document. The `$ref` of what is in the way is followed.
    pub fn map(&self, keys: &[&'static str]) -> Option<Vec<Entry<'_>>> {
        let root = Entry {
            key: "",
            pointer: "#".into(),
            value: &self.root,
        };
        let entry = keys.iter().try_fold(root, |at, key| self.get(&at, key))?;
        let layers = self.follow(&entry);
        let entries = self.entries(&entry);
        // An empty map is one, a reference that leads nowhere is not.
        let last = layers.last()?.value.as_object();
        let is_map = last.is_some_and(|map| !map.get("$ref").is_some_and(Value::is_string));
        (is_map || !entries.is_empty()).then_some(entries)
    }

    /// The members of an object, or of what it refers to.
    pub fn entries<'a>(&'a self, entry: &Entry<'a>) -> Vec<Entry<'a>> {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for layer in self.follow(entry) {
            for (key, value) in layer.value.as_object().into_iter().flatten() {
                let reference = key == "$ref" && value.is_string();
                if !reference && seen.insert(key) {
                    entries.push(Entry {
                        key,
                        pointer: child(&layer.pointer, key),
                        value,
                    });
                }
            }
        }
        entries
    }

    /// A member of an object, or of what it refers to.
    pub fn get<'a>(&'a self, entry: &Entry<'a>, key: &'a str) -> Option<Entry<'a>> {
        self.follow(entry).into_iter().find_map(|layer| {
            Some(Entry {
                key,
                pointer: child(&layer.pointer, key),
                value: layer.value.get(key)?,
            })
        })
    }

    /// Something and what it refers to: the last one is it.
    pub fn follow<'a>(&'a self, entry: &Entry<'a>) -> Vec<Entry<'a>> {
        let mut layers = vec![entry.clone()];
        let mut last = entry.value;
        while let Some(reference) = last.get("$ref").and_then(Value::as_str)
            && let Some(value) = self.resolve(reference)
            && !layers.iter().any(|layer| std::ptr::eq(layer.value, value))
        {
            layers.push(Entry {
                key: entry.key,
                pointer: normalize_ref(reference),
                value,
            });
            last = value;
        }
        layers
    }

    /// The words to name something after that has no name of its own: those of the pointer, or
    /// the title or file name of a document. `#/components/schemas/Pet/properties/tag` → `Pet tag`.
    pub fn words(&self, reference: &str) -> String {
        let (label, pointer) = reference.split_once('#').unwrap_or((reference, ""));
        let mut tokens = pointer.split('/').skip(1).map(unescape).peekable();
        let whole = !label.is_empty() && tokens.peek().is_none_or(|token| is_part(token));
        let file = whole.then(|| {
            let value = self.links.files.get(label).unwrap_or(&Value::Null);
            Cow::Owned(document_name(value, Some(&file_name(label))))
        });
        let words = tokens.filter(|token| {
            !matches!(
                token.as_ref(),
                "components"
                    | "schemas"
                    | "$defs"
                    | "definitions"
                    | "properties"
                    | "paths"
                    | "content"
                    | "application/json"
                    | "schema"
                    | "allOf"
                    | "anyOf"
                    | "oneOf"
            )
        });
        file.into_iter().chain(words).collect::<Vec<_>>().join(" ")
    }

    /// Follow a reference in the document (`#/a/b~1c/0`), or to one of the others
    /// (`file.yaml#/a`).
    pub fn resolve(&self, reference: &str) -> Option<&Value> {
        let (label, pointer) = match reference.split_once('#') {
            Some(parts) => parts,
            None => (reference, ""),
        };
        let root = if reference.starts_with('#') {
            &self.root
        } else {
            self.links.files.get(label)?
        };
        if pointer.is_empty() {
            return Some(root);
        }
        pointer
            .strip_prefix('/')?
            .split('/')
            .try_fold(root, |value, token| {
                let token = unescape(token);
                match value {
                    Value::Object(map) => map.get(token.as_ref()),
                    Value::Array(items) => items.get(token.parse::<usize>().ok()?),
                    _ => None,
                }
            })
    }
}

/// The dialect a document says it is written in.
pub fn declared_dialect(document: &Value) -> Result<Option<Dialect>, Error> {
    let Some(object) = document.as_object() else {
        return Ok(None);
    };
    if object.contains_key("openapi") || object.contains_key("swagger") {
        return Ok(Some(openapi_dialect(object)));
    }
    let named = object.get("$schema").is_some_and(Value::is_string);
    named.then(|| json_schema::dialect(document)).transpose()
}

fn openapi_dialect(document: &Map<String, Value>) -> Dialect {
    let new = document
        .get("openapi")
        .is_some_and(|version| match version {
            Value::String(version) => !version.starts_with("3.0"),
            other => !other.to_string().starts_with("3.0"),
        });
    Dialect {
        id_key: new.then_some("$id"),
        siblings: new,
    }
}

/// A pointer as a reference, which is percent-decoded after the `#`.
pub fn reference_to(pointer: &str) -> String {
    match pointer.split_once('#') {
        Some((label, path)) => format!("{label}#{}", path.replace('%', "%25")),
        None => pointer.into(),
    }
}

/// The pointer of a member.
pub fn child(pointer: &str, key: &str) -> String {
    let separator = if pointer.contains('#') { "" } else { "#" };
    let token = key.replace('~', "~0").replace('/', "~1");
    format!("{pointer}{separator}/{token}")
}

/// Whether a key leads from a schema to a part of it.
fn is_part(key: &str) -> bool {
    matches!(
        key,
        "properties"
            | "items"
            | "prefixItems"
            | "additionalProperties"
            | "allOf"
            | "anyOf"
            | "oneOf"
    )
}

/// Whether a reference leads to a part of another schema.
pub fn is_inside_schema(reference: &str) -> bool {
    let pointer = reference.split_once('#').map_or("", |(_, pointer)| pointer);
    pointer.split('/').any(is_part)
}

/// The name of a file or of what is at a URL.
pub fn file_name(label: &str) -> String {
    let path = label.split('?').next().unwrap_or_default();
    let path = path.split_once("://").map_or(path, |(_, rest)| {
        rest.split_once('/').map_or("", |(_, path)| path)
    });
    let last = path.trim_end_matches('/').rsplit('/').next();
    percent_decode(last.unwrap_or_default()).into_owned()
}

/// What to call the schema that a document is: by its title, or by its file.
pub fn document_name(document: &Value, file: Option<&str>) -> String {
    let title = document.get("title").and_then(Value::as_str);
    let title = title.map(pascal_case).filter(|name| name.len() <= 60);
    let file = file.map(|file| {
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        pascal_case(stem.strip_suffix(".schema").unwrap_or(stem))
    });
    let mut names = [title, file].into_iter().flatten();
    names.find(|name| !name.is_empty()).unwrap_or_default()
}

/// The spelling of a reference that all equivalent ones share.
pub fn normalize_ref(reference: &str) -> String {
    let Some((label, pointer)) = reference.split_once('#') else {
        return reference.into();
    };
    let tokens = pointer
        .split('/')
        .map(|token| unescape(token).replace('~', "~0").replace('/', "~1"));
    format!("{label}#{}", tokens.collect::<Vec<_>>().join("/"))
}

/// Undo the escaping of a pointer token: percent encoding first (it is a URI fragment), then `~`.
pub fn unescape(token: &str) -> Cow<'_, str> {
    let token = percent_decode(token);
    if token.contains('~') {
        Cow::Owned(token.replace("~1", "/").replace("~0", "~"))
    } else {
        token
    }
}

pub fn percent_decode(token: &str) -> Cow<'_, str> {
    if !token.contains('%') {
        return Cow::Borrowed(token);
    }
    let bytes = token.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2)))
        {
            out.push(u8::try_from(high * 16 + low).expect("two hex digits"));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_or(Cow::Borrowed(token), Cow::Owned)
}

/// Read JSON or YAML. JSON may have comments and trailing commas.
pub fn parse_value(source: &[u8]) -> Result<Value, Error> {
    let text = std::str::from_utf8(source)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(content) = after_comments(text).strip_prefix('{') else {
        return parse_yaml(text);
    };
    let error = match serde_json::from_str(text) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    // A quoted key means JSON. YAML would take its mistakes for text: `flase`, `None`, `// this`
    if after_comments(content).starts_with(['"', '\'']) {
        let json = serde_json::from_str(&without_comments(text));
        // With a `#` comment at the start it can be YAML, too
        if json.is_ok() || !text.trim_start().starts_with('#') {
            return Ok(json?);
        }
    }
    // YAML can start like this, too: `{a: 1}`
    if let Some(line) = line_of_slash_comment(text) {
        return Err(Error::Yaml(format!(
            "line {line}: `//` and `/*` start no comment in YAML, use `#` or quotes"
        )));
    }
    parse_yaml(text).map_err(|_| Error::Json(error))
}

/// What comes after space and comments at the start of `text`.
fn after_comments(text: &str) -> &str {
    let mut rest = text.trim_start();
    while let Some(end) = end_of_comment(rest, 0) {
        rest = rest[end..].trim_start();
    }
    rest
}

/// JSON with spaces instead of comments and trailing commas, so that errors still have the
/// right line and column.
fn without_comments(text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    // The last comma, if it follows a value and nothing but space and comments came after it
    let mut comma = None;
    let mut last = b'{';
    let mut i = 0;
    while let Some(&byte) = text.as_bytes().get(i) {
        if let Some(end) = end_of_comment(text, i) {
            for byte in &mut out[i..end] {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
            i = end;
            continue;
        }
        if !byte.is_ascii_whitespace() {
            if let (b'}' | b']', Some(comma)) = (byte, comma) {
                out[comma] = b' ';
            }
            comma = (byte == b',' && !b"{[,:".contains(&last)).then_some(i);
            last = byte;
        }
        i = if byte == b'"' {
            end_of_string(text, i)
        } else {
            i + 1
        };
    }
    String::from_utf8(out).expect("only whole comments are replaced")
}

/// Line of the first `//` or `/*` in YAML in flow style (`{a: 1}`) that somebody took for a
/// comment: it is where a key or value starts, or after one word (`{a: 1 // b`). Not in quotes,
/// a `#` comment, a longer text or a word (`https://`).
fn line_of_slash_comment(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let last_end = text.rfind("*/").unwrap_or(0);
    // How many words the current key or value has so far
    let mut words = 0;
    let mut in_word = false;
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        let mut end = i + 1;
        if b"{}[],".contains(&byte) {
            (words, in_word) = (0, false);
        } else if byte.is_ascii_whitespace() {
            in_word = false;
        } else if in_word {
            if byte == b':' && bytes.get(end).is_none_or(u8::is_ascii_whitespace) {
                words = 0;
            }
        } else if byte == b'#' {
            end = end_of_comment(text, i).unwrap_or(end);
        } else if matches!(&bytes[i..], [b'/', b'/' | b'*', ..]) {
            let open = bytes[i + 1] == b'*' && last_end < i + 2;
            // `//: a note` is a key that JSON has for comments
            let is_key = bytes[i..].starts_with(b"//:");
            if !is_key && (words == 0 || (words == 1 && !open)) {
                return Some(text[..i].matches('\n').count() + 1);
            }
        } else if words == 0 && matches!(byte, b'"' | b'\'') {
            end = end_of_string(text, i);
            // `"a":b`
            if bytes.get(end) == Some(&b':') {
                end += 1;
            } else {
                words = 1;
            }
        } else {
            words += usize::from(byte != b':');
            in_word = true;
        }
        i = end;
    }
    None
}

/// The place after the comment at `start`, if there is one: `//`, `/* */` or `#`.
fn end_of_comment(text: &str, start: usize) -> Option<usize> {
    let rest = &text.as_bytes()[start..];
    let end = if rest.starts_with(b"//") || rest.starts_with(b"#") {
        rest.iter().position(|byte| *byte == b'\n')
    } else if rest.starts_with(b"/*") {
        let end = rest[2..].windows(2).position(|two| two == b"*/");
        end.map(|length| length + 4)
    } else {
        return None;
    };
    Some(end.map_or(text.len(), |length| start + length))
}

/// The place after the string at `start`. In single quotes, YAML has no `\`.
fn end_of_string(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != quote {
        i += if bytes[i] == b'\\' && quote == b'"' {
            2
        } else {
            1
        };
    }
    (i + 1).min(bytes.len())
}

fn parse_yaml(text: &str) -> Result<Value, Error> {
    let options = serde_saphyr::options! {
        // YAML 1.2, as OpenAPI wants it: `yes` and `on` are strings.
        strict_booleans: true,
        // Specifications of many MB are normal, and this isn't a server.
        budget: None,
        with_snippet: false,
    };
    serde_saphyr::with_deserializer_from_str_with_options(text, options, |deserializer| {
        let loose = Loose {
            source: Some(text),
            written: None,
        };
        loose.deserialize(deserializer)
    })
    .map_err(|e| Error::Yaml(e.to_string()))
}

/// A JSON value from YAML. Integers beyond 64 bits (`int64` limits that went through a float)
/// become floats, as in JSON.
///
/// In an `enum` or `const` for strings, numbers are the text in the document: `3.10` and `01`
/// without quotes are not `3.1` and `1`.
#[derive(Default)]
struct Loose<'a> {
    /// The document; without it, numbers are just numbers.
    source: Option<&'a str>,
    /// Gets the text of each item, if the value is a list and the item a number.
    written: Option<&'a mut Vec<Option<String>>>,
}

impl<'de> DeserializeSeed<'de> for Loose<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// A value whose place is of interest.
struct Constant(Value);

impl<'de> Deserialize<'de> for Constant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Loose::default().deserialize(deserializer).map(Self)
    }
}

/// The value, and its text if it is a number.
fn written(constant: Spanned<Constant>, source: &str) -> (Value, Option<String>) {
    let Constant(value) = constant.value;
    let place = constant.defined.span();
    let text = || {
        let start = usize::try_from(place.byte_offset()?).ok()?;
        let length = usize::try_from(place.byte_len()?).ok()?;
        source.get(start..start + length)
    };
    let Some(text) = value.as_number().and_then(|_| text()) else {
        return (value, None);
    };
    // `08` is an integer in YAML 1.2
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let integer = digits.bytes().all(|byte| byte.is_ascii_digit());
    let integer = integer.then(|| text.parse::<i64>().ok()).flatten();
    (integer.map_or(value, Value::from), Some(text.into()))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "that is what JSON readers do too"
)]
impl<'de> Visitor<'de> for Loose<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value JSON has too")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i128<E>(self, value: i128) -> Result<Value, E> {
        Ok(i64::try_from(value).map_or_else(|_| (value as f64).into(), Value::from))
    }

    fn visit_u128<E>(self, value: u128) -> Result<Value, E> {
        Ok(u64::try_from(value).map_or_else(|_| (value as f64).into(), Value::from))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut array = Vec::new();
        if let (Some(source), Some(texts)) = (self.source, self.written) {
            while let Some(item) = items.next_element()? {
                let (value, text) = written(item, source);
                array.push(value);
                texts.push(text);
            }
        } else {
            let item = || Loose {
                source: self.source,
                written: None,
            };
            while let Some(item) = items.next_element_seed(item())? {
                array.push(item);
            }
        }
        Ok(Value::Array(array))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        let (mut enum_texts, mut const_text) = (Vec::new(), None);
        while let Some(key) = entries.next_key::<String>()? {
            let value = match (self.source, &*key) {
                (Some(source), "const") => {
                    let (value, text) = written(entries.next_value()?, source);
                    const_text = text;
                    value
                }
                (source, name) => entries.next_value_seed(Loose {
                    source,
                    written: (name == "enum").then_some(&mut enum_texts),
                })?,
            };
            map.insert(key, value);
        }
        let types = map.get("type").map(type_names).unwrap_or_default();
        if types.contains(&"string") && types.iter().all(|ty| matches!(*ty, "string" | "null")) {
            if let (Some(value), Some(text)) = (map.get_mut("const"), const_text) {
                *value = text.into();
            }
            if let Some(Value::Array(values)) = map.get_mut("enum") {
                for (value, text) in values.iter_mut().zip(enum_texts) {
                    if let Some(text) = text {
                        *value = text.into();
                    }
                }
            }
        }
        Ok(Value::Object(map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointers() {
        let doc = Document::parse(
            br#"{"openapi":"3.1.0","components":{"schemas":{"a/b c":{"x":[1,2]}}}}"#,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            doc.schemas().unwrap()[0].pointer,
            "#/components/schemas/a~1b c"
        );
        assert_eq!(
            doc.resolve("#/components/schemas/a~1b%20c/x/1"),
            Some(&Value::from(2))
        );
        assert_eq!(
            normalize_ref("#/components/schemas/a~1b%20c"),
            "#/components/schemas/a~1b c"
        );
        assert!(doc.resolve("other.yaml#/x").is_none());
        assert!(doc.json_schema_dialect);
    }

    #[test]
    fn rejects_other_documents() {
        for source in ["[1]", "{}", "a: 1", "{\"openapi\": \"3.0.0\""] {
            let doc = Document::parse(source.as_bytes(), None, None);
            assert!(doc.is_err(), "{source}");
        }
    }

    #[test]
    fn yaml_can_start_like_json() {
        let value = serde_json::json!({"type": "object", "enum": [1, "b", "https://a/*"]});
        for source in [
            "{type: object, enum: [1, b, https://a/*]}",
            "# x\n{\"type\": object, 'enum': [1, b, https://a/*]}",
            "# x\n{ # it's // no comment\ntype: 'object', enum: [1, \"b\", 'https://a/*',],}",
        ] {
            assert_eq!(parse_value(source.as_bytes()).unwrap(), value, "{source}");
        }
        let texts =
            parse_value(b"{//: x, a: b c // d, e: if it's /* f */ g, h: [i /* j]}").unwrap();
        assert_eq!(
            texts,
            serde_json::json!({"//": "x", "a": "b c // d", "e": "if it's /* f */ g", "h": ["i /* j"]})
        );
        for source in ["{type: object", "{{ a }}: b"] {
            let error = parse_value(source.as_bytes()).unwrap_err();
            assert!(matches!(error, Error::Json(_)), "{error}");
        }
        for source in [
            "{type: object,\n// a\nenum: [1]}",
            "{'a':'// b', c: {d: 'e'},\n f: 1 /* a */}",
            "// a\n{type: object}",
        ] {
            let source = source.replacen("'a'", "a", 1);
            let error = parse_value(source.as_bytes()).unwrap_err().to_string();
            assert!(error.contains("start no comment in YAML"), "{error}");
            assert_eq!(
                error.contains("line 1:"),
                source.starts_with("//"),
                "{error}"
            );
        }
    }

    #[test]
    fn json_with_comments() {
        let value = serde_json::json!({
            "//": "/* text */", "type": "object", "enum": ["a,]", "b\\", "\"#"], "é": 1.5,
        });
        for source in [
            r##"{"//": "/* text */", "type": "object", "enum": ["a,]", "b\\", "\"#"], "é": 1.5}"##,
            r##"// é "
                /* { */ # x
                { /* é
                  " */ "//": "/* text */", // "a": 1
                  "type": /**/ "object", # it's
                  "enum": ["a,]", "b\\", "\"#", // c
                  ],
                  "é": 1.5, /* d */ } // e"##,
        ] {
            assert_eq!(parse_value(source.as_bytes()).unwrap(), value, "{source}");
        }
    }

    /// YAML reads them, but as other values than JSON would have.
    #[test]
    fn mistakes_in_json_are_errors() {
        for (source, place) in [
            ("{\"a\": flase}", "line 1 column 8"),
            ("{\"a\": 1,\n // b\n \"c\": None}", "line 3 column 7"),
            ("{\"a\": /* é */ tru}", "line 1 column 19"),
            ("{\"a\": 1, b: 2}", "line 1 column 10"),
            ("{\"a\": 'b'}", "line 1 column 7"),
            ("{'a': None}", "line 1 column 2"),
            ("{\"a\": 01}", "line 1 column 8"),
            ("{\"a\": NaN}", "line 1 column 7"),
            ("{\"a\": \"b\tc\"}", "line 1 column 9"),
            ("{\"a\": 1} b", "line 1 column 10"),
            ("{\"a\": [1,,]}", "line 1 column 10"),
            ("{\"a\": [,]}", "line 1 column 8"),
            ("{\"a\":,}", "line 1 column 6"),
            ("{\"a\": 1 \"b\": 2}", "line 1 column 9"),
            ("{\"a\": 1 /* }", "line 1 column 12"),
            ("{\"a\": \"b\\", "line 1 column 9"),
        ] {
            let error = parse_value(source.as_bytes()).unwrap_err();
            assert!(matches!(error, Error::Json(_)), "{source}: {error}");
            assert!(error.to_string().ends_with(place), "{source}: {error}");
        }
    }

    #[test]
    fn numbers_among_texts_are_as_written() {
        for (schema, expected) in [
            (
                "type: string, enum: [01, 3.10, 1.0, 0x1F, 1e3, -5, '07', a, true, null]",
                r#"["01","3.10","1.0","0x1F","1e3","-5","07","a",true,null]"#,
            ),
            (
                "enum: [&x 1.10, *x], type: [string, 'null']",
                r#"["1.10","1.10"]"#,
            ),
            ("type: integer, enum: [01, 08, -007]", "[1,8,-7]"),
            ("type: number, enum: [1.50, 2]", "[1.5,2]"),
            ("type: [string, number], enum: [1.0]", "[1.0]"),
            (
                "enum: {type: string, enum: [1.0]}",
                r#"{"type":"string","enum":["1.0"]}"#,
            ),
        ] {
            let value = parse_value(format!("é: ß # x\na: {{{schema}}} # y").as_bytes()).unwrap();
            assert_eq!(value["a"]["enum"].to_string(), expected, "{schema}");
        }
        let constant = parse_value(b"const: 3.10 # x\ntype: string").unwrap();
        assert_eq!(constant["const"], "3.10");
    }

    #[test]
    fn yaml_scalars_keep_their_json_types() {
        let doc = Document::parse(
            b"openapi: 3.0.0\ncomponents:\n  schemas:\n    A:\n      enum: [yes, 'no', 1.0, 2, true, null, 2020-01-01, 0x10, on, -9223372036854776000]\n",
            None,
            None,
        )
        .unwrap();
        assert!(!doc.json_schema_dialect);
        let values = doc
            .resolve("#/components/schemas/A/enum")
            .unwrap()
            .to_string();
        assert_eq!(
            values,
            r#"["yes","no",1.0,2,true,null,"2020-01-01",16,"on",-9.223372036854776e+18]"#
        );
    }
}
