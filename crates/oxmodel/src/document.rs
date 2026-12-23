//! Reading a document and resolving pointers into it.

use std::borrow::Cow;
use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::json_schema;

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
    #[error("not an OpenAPI document or JSON Schema: {0}")]
    UnknownDocument(&'static str),
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    #[error("invalid class name {0:?}: {1}")]
    ClassName(String, &'static str),
    #[error("invalid base class {0:?}: expected a dotted path like `package.module.Class`")]
    BaseClass(String),
    #[error("a base class is needed to leave aliases or their settings to it")]
    NoBaseForAliases,
}

/// A schema that gets a definition of its own.
pub struct Named<'a> {
    /// What the document calls it; for a schema without a name, its pointer.
    pub key: String,
    pub pointer: String,
    /// Text to make the class name from.
    pub name: String,
    pub schema: &'a Value,
}

/// A parsed OpenAPI document or JSON Schema.
pub struct Document {
    root: Value,
    /// Pointers of the maps with the named schemas.
    prefixes: &'static [&'static str],
    /// Whether the document itself is a schema.
    pub is_schema: bool,
    /// `$ref` can have siblings: in OpenAPI 3.1 and JSON Schema 2019-09 and later.
    pub json_schema_dialect: bool,
}

impl Document {
    pub fn parse(source: &[u8]) -> Result<Self, Error> {
        let text = std::str::from_utf8(source)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut root: Value = if text.trim_start().starts_with('{') {
            serde_json::from_str(text)?
        } else {
            parse_yaml(text)?
        };
        let Some(object) = root.as_object() else {
            return Err(Error::UnknownDocument("the top level is not an object"));
        };
        let version = object.get("openapi").map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        let (prefixes, is_schema): (&[&str], bool) = if version.is_some() {
            (&["#/components/schemas"], false)
        } else if object.contains_key("swagger") {
            (&["#/definitions"], false)
        } else if json_schema::is_schema(object) {
            (&["#/$defs", "#/definitions"], true)
        } else {
            let problem = "no `openapi` version and no schema keywords";
            return Err(Error::UnknownDocument(problem));
        };
        let json_schema_dialect = if is_schema {
            json_schema::prepare(&mut root)?
        } else {
            version.is_some_and(|v| !v.starts_with("3.0"))
        };
        Ok(Self {
            root,
            prefixes,
            is_schema,
            json_schema_dialect,
        })
    }

    pub fn root(&self) -> &Value {
        &self.root
    }

    /// The named schemas in document order.
    pub fn schemas(&self) -> Result<Vec<Named<'_>>, Error> {
        let mut schemas = Vec::new();
        let mut found = self.is_schema;
        for prefix in self.prefixes {
            let Some(named) = self.resolve(prefix).and_then(Value::as_object) else {
                continue;
            };
            found = true;
            schemas.extend(named.iter().map(|(name, schema)| {
                let token = name.replace('~', "~0").replace('/', "~1");
                Named {
                    key: name.clone(),
                    pointer: format!("{prefix}/{token}"),
                    name: name.clone(),
                    schema,
                }
            }));
        }
        let problem = "no component schemas (`components.schemas`)";
        found
            .then_some(schemas)
            .ok_or(Error::UnknownDocument(problem))
    }

    /// Follow a local reference (`#/a/b~1c/0`).
    pub fn resolve(&self, reference: &str) -> Option<&Value> {
        let pointer = reference.strip_prefix('#')?;
        if pointer.is_empty() {
            return Some(&self.root);
        }
        pointer
            .strip_prefix('/')?
            .split('/')
            .try_fold(&self.root, |value, token| {
                let token = unescape(token);
                match value {
                    Value::Object(map) => map.get(token.as_ref()),
                    Value::Array(items) => items.get(token.parse::<usize>().ok()?),
                    _ => None,
                }
            })
    }
}

/// The spelling of a reference that all equivalent ones share.
pub fn normalize_ref(reference: &str) -> String {
    let tokens = reference
        .split('/')
        .map(|token| unescape(token).replace('~', "~0").replace('/', "~1"));
    tokens.collect::<Vec<_>>().join("/")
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

fn parse_yaml(text: &str) -> Result<Value, Error> {
    let options = serde_saphyr::options! {
        // YAML 1.2, as OpenAPI wants it: `yes` and `on` are strings.
        strict_booleans: true,
        // Specifications of many MB are normal, and this isn't a server.
        budget: None,
        with_snippet: false,
    };
    serde_saphyr::from_str_with_options::<Loose>(text, options)
        .map(|loose| loose.0)
        .map_err(|e| Error::Yaml(e.to_string()))
}

/// A JSON value from YAML. Integers beyond 64 bits (`int64` limits that went through a float)
/// become floats, as in JSON.
struct Loose(Value);

impl<'de> Deserialize<'de> for Loose {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(LooseVisitor).map(Self)
    }
}

struct LooseVisitor;

#[expect(
    clippy::cast_precision_loss,
    reason = "that is what JSON readers do too"
)]
impl<'de> Visitor<'de> for LooseVisitor {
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
        while let Some(Loose(item)) = items.next_element()? {
            array.push(item);
        }
        Ok(Value::Array(array))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some((key, Loose(value))) = entries.next_entry::<String, Loose>()? {
            map.insert(key, value);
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
            let doc = Document::parse(source.as_bytes());
            assert!(doc.is_err(), "{source}");
        }
    }

    #[test]
    fn yaml_scalars_keep_their_json_types() {
        let doc = Document::parse(
            b"openapi: 3.0.0\ncomponents:\n  schemas:\n    A:\n      enum: [yes, 'no', 1.0, 2, true, null, 2020-01-01, 0x10, on, -9223372036854776000]\n",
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
