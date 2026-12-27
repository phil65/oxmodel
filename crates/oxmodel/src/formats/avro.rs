//! Avro schemas. The models are for records as Python libraries like `fastavro` have them, with
//! `bytes`, dates and decimals, and not for Avro's encoding in JSON.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{Definitions, EXCLUSIVE, LOCAL_DATE_TIME, nullable, reference, short_names};
use crate::Error;
use crate::document::parse_value;

const PRIMITIVES: &[&str] = &[
    "null", "boolean", "int", "long", "float", "double", "bytes", "string",
];

/// `logical`: whether logical types are Python types.
pub fn read(source: &[u8], logical: bool, definitions: &mut Definitions) -> Result<(), Error> {
    let source = parse_value(source)?;
    let mut reader = Reader {
        logical,
        named: Vec::new(),
        keys: HashMap::new(),
        definitions,
    };
    // A protocol has a list of types; its messages are no data.
    let (root, namespace) = match source.get("protocol") {
        Some(_) => (source.get("types"), text(&source, "namespace")),
        None => (Some(&source), None),
    };
    let root = root.unwrap_or(&Value::Null);
    let namespace = namespace.unwrap_or_default();
    reader.collect(root, namespace)?;
    let names = reader.named.iter();
    let names = names.map(|(full, ..)| (&**full, full.rsplit('.').next().unwrap_or(full)));
    reader.keys = short_names(names);
    let mut order: Vec<_> = reader.named.clone().into_iter().collect();
    for (full, namespace, schema) in order.drain(..) {
        let key = reader.keys[&full].clone();
        let schema = reader.definition(&key, &namespace, schema);
        reader.definitions.schemas.insert(key, schema);
    }
    Ok(())
}

struct Reader<'a, 'd> {
    logical: bool,
    /// Full names, the namespaces inside of them, and the types.
    named: Vec<(String, String, &'a Value)>,
    /// By full name.
    keys: HashMap<String, String>,
    definitions: &'d mut Definitions,
}

fn text<'a>(schema: &'a Value, key: &str) -> Option<&'a str> {
    schema.get(key).and_then(Value::as_str)
}

/// The full name of a definition and the namespace inside of it.
fn full_name(schema: &Value, outer: &str) -> Option<(String, String)> {
    let name = text(schema, "name")?;
    if let Some((namespace, _)) = name.rsplit_once('.') {
        return Some((name.into(), namespace.into()));
    }
    let namespace = text(schema, "namespace").unwrap_or(outer);
    Some((join(namespace, name), namespace.into()))
}

fn join(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.into()
    } else {
        format!("{namespace}.{name}")
    }
}

impl<'a> Reader<'a, '_> {
    /// Find all types with a name, wherever they are defined.
    fn collect(&mut self, schema: &'a Value, namespace: &str) -> Result<(), Error> {
        match schema {
            Value::Array(members) => {
                members
                    .iter()
                    .try_for_each(|m| self.collect(m, namespace))?;
            }
            Value::Object(_) => match schema.get("type") {
                Some(Value::String(kind))
                    if matches!(&**kind, "record" | "error" | "enum" | "fixed") =>
                {
                    let Some((full, inner)) = full_name(schema, namespace) else {
                        return Err(Error::Avro(format!("a type `{kind}` without a name")));
                    };
                    if self.named.iter().any(|(known, ..)| *known == full) {
                        return Err(Error::Avro(format!("two types are called {full:?}")));
                    }
                    self.named.push((full, inner.clone(), schema));
                    let fields = schema.get("fields").and_then(Value::as_array);
                    for field in fields.into_iter().flatten() {
                        let ty = field.get("type").unwrap_or(&Value::Null);
                        self.collect(ty, &inner)?;
                    }
                }
                Some(Value::String(_)) => {
                    let inner = [schema.get("items"), schema.get("values")];
                    let mut inner = inner.into_iter().flatten();
                    inner.try_for_each(|inner| self.collect(inner, namespace))?;
                }
                Some(inner) => self.collect(inner, namespace)?,
                None => return Err(Error::Avro("an object without `type` is no schema".into())),
            },
            Value::String(_) => {}
            _ => return Err(Error::Avro("expected a type or a list of types".into())),
        }
        Ok(())
    }

    fn definition(&mut self, key: &str, namespace: &str, schema: &Value) -> Value {
        let mut out = match text(schema, "type").unwrap_or_default() {
            "enum" => {
                let symbols = schema.get("symbols").cloned();
                json!({"type": "string", "enum": symbols.unwrap_or_else(|| json!([]))})
            }
            "fixed" => {
                let ty = self.logical_type(schema, "fixed", key, "");
                ty.unwrap_or_else(|| {
                    let message = "the `size` is not checked";
                    self.definitions.problem(key, "", message);
                    json!({"type": "string", "format": "binary"})
                })
            }
            _ => self.record(key, namespace, schema),
        };
        if let Some(doc) = schema.get("doc") {
            out["description"] = doc.clone();
        }
        out
    }

    fn record(&mut self, key: &str, namespace: &str, schema: &Value) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        let fields = schema.get("fields").and_then(Value::as_array);
        for field in fields.into_iter().flatten() {
            let Some(name) = text(field, "name") else {
                self.definitions
                    .problem(key, "", "a field without a name is left out");
                continue;
            };
            let path = format!(".{name}");
            let ty = field.get("type").unwrap_or(&Value::Null);
            let mut property = self.ty(ty, namespace, key, &path);
            if let Some(doc) = field.get("doc") {
                property["description"] = doc.clone();
            }
            match field.get("default") {
                None => required.push(name),
                // The bytes are written as the characters with these numbers, but Python takes
                // what isn't ASCII for UTF-8.
                Some(default) if has_bytes(&property) && !is_ascii(default) => {
                    let message = "the default is left out: it has bytes above 127";
                    self.definitions.problem(key, path, message);
                }
                Some(default) => property["default"] = default.clone(),
            }
            properties.insert(name.into(), property);
        }
        json!({"type": "object", "properties": properties, "required": required})
    }

    fn ty(&mut self, schema: &Value, namespace: &str, key: &str, path: &str) -> Value {
        match schema {
            Value::String(name) => self.reference(name, namespace, key, path),
            Value::Array(members) => {
                let null = members
                    .iter()
                    .any(|m| m == "null" || text(m, "type") == Some("null"));
                let rest = members
                    .iter()
                    .filter(|m| *m != "null" && text(m, "type") != Some("null"));
                let mut types: Vec<Value> =
                    rest.map(|m| self.ty(m, namespace, key, path)).collect();
                match types.len() {
                    0 => json!({"type": "null"}),
                    1 if null => nullable(types.remove(0)),
                    1 => types.remove(0),
                    _ => {
                        types.extend(null.then(|| json!({"type": "null"})));
                        json!({"anyOf": types, EXCLUSIVE: true})
                    }
                }
            }
            Value::Object(_) => match schema.get("type") {
                Some(Value::String(kind)) => match &**kind {
                    "record" | "error" | "enum" | "fixed" => {
                        let (full, _) = full_name(schema, namespace).expect("checked before");
                        reference(&self.keys[&full])
                    }
                    "array" => {
                        let items = schema.get("items").unwrap_or(&Value::Null);
                        let items = self.ty(items, namespace, key, &format!("{path}[]"));
                        json!({"type": "array", "items": items})
                    }
                    "map" => {
                        let values = schema.get("values").unwrap_or(&Value::Null);
                        let values = self.ty(values, namespace, key, &format!("{path}{{}}"));
                        json!({"type": "object", "additionalProperties": values})
                    }
                    kind => self
                        .logical_type(schema, kind, key, path)
                        .unwrap_or_else(|| self.reference(kind, namespace, key, path)),
                },
                inner => self.ty(inner.unwrap_or(&Value::Null), namespace, key, path),
            },
            _ => json!({}),
        }
    }

    fn reference(&mut self, name: &str, namespace: &str, key: &str, path: &str) -> Value {
        match name {
            "null" => return json!({"type": "null"}),
            "boolean" => return json!({"type": "boolean"}),
            "int" => return json!({"type": "integer", "format": "int32"}),
            "long" => return json!({"type": "integer", "format": "int64"}),
            "float" | "double" => return json!({"type": "number", "format": name}),
            "bytes" => return json!({"type": "string", "format": "binary"}),
            "string" => return json!({"type": "string"}),
            _ => debug_assert!(!PRIMITIVES.contains(&name)),
        }
        let own = if name.contains('.') {
            name.into()
        } else {
            join(namespace, name)
        };
        // Without a namespace of its own, it may still be one that has none.
        if let Some(target) = self.keys.get(&own).or_else(|| self.keys.get(name)) {
            return reference(target);
        }
        let message = format!("unknown type {name:?}: accepts anything");
        self.definitions.problem(key, path, message);
        json!({})
    }

    /// `None` for unknown ones, and those that don't fit to the type: Avro says to ignore them.
    fn logical_type(&mut self, schema: &Value, kind: &str, key: &str, path: &str) -> Option<Value> {
        let logical = text(schema, "logicalType").filter(|_| self.logical)?;
        let format = match (logical, kind) {
            ("date", "int") => "date",
            ("time-millis", "int") | ("time-micros", "long") => "time",
            ("timestamp-millis" | "timestamp-micros" | "timestamp-nanos", "long") => "date-time",
            (
                "local-timestamp-millis" | "local-timestamp-micros" | "local-timestamp-nanos",
                "long",
            ) => {
                self.definitions.local_date_time = true;
                LOCAL_DATE_TIME
            }
            ("uuid", "string" | "fixed") => "uuid",
            ("decimal", "bytes" | "fixed") => {
                let message = "`precision` and `scale` are not checked";
                self.definitions.problem(key, path, message);
                "decimal"
            }
            _ => return None,
        };
        Some(json!({"type": "string", "format": format}))
    }
}

fn has_bytes(schema: &Value) -> bool {
    match schema {
        Value::Object(map) => {
            map.get("format").is_some_and(|f| f == "binary") || map.values().any(has_bytes)
        }
        Value::Array(items) => items.iter().any(has_bytes),
        _ => false,
    }
}

fn is_ascii(value: &Value) -> bool {
    match value {
        Value::String(text) => text.is_ascii(),
        Value::Array(items) => items.iter().all(is_ascii),
        Value::Object(map) => map.values().all(is_ascii),
        _ => true,
    }
}
