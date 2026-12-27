//! A schema for data: what all of the examples have in common.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::Error;
use crate::document::parse_value;
use crate::finalize::looks_valid;
use crate::ir::Atom;

/// Texts of these formats are taken for them if all examples are.
const FORMATS: [(&str, Atom); 3] = [
    ("date-time", Atom::DateTime),
    ("date", Atom::Date),
    ("uuid", Atom::Uuid),
];

pub fn schema(source: &[u8]) -> Result<Value, Error> {
    let mut seen = Seen::default();
    match lines(source) {
        Some(documents) => documents.iter().for_each(|value| seen.add(value)),
        None => seen.add(&parse_value(source)?),
    }
    Ok(seen.schema())
}

/// The documents of a file with one in each line (JSON Lines), if there are several.
fn lines(source: &[u8]) -> Option<Vec<Value>> {
    let text = std::str::from_utf8(source).ok()?;
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let documents: Vec<Value> = lines
        .map(|line| serde_json::from_str(line).ok())
        .collect::<Option<_>>()?;
    (documents.len() > 1).then_some(documents)
}

/// What the values at one place are.
#[derive(Default)]
struct Seen {
    null: bool,
    boolean: bool,
    integer: bool,
    fraction: bool,
    /// The formats that all texts have.
    text: Option<Vec<&'static str>>,
    items: Option<Box<Seen>>,
    /// How many objects there are, and what is in them, with how many have it.
    objects: usize,
    properties: IndexMap<String, (usize, Seen)>,
}

impl Seen {
    fn add(&mut self, value: &Value) {
        match value {
            Value::Null => self.null = true,
            Value::Bool(_) => self.boolean = true,
            Value::Number(number) if number.is_f64() => self.fraction = true,
            Value::Number(_) => self.integer = true,
            Value::String(text) => {
                let formats = FORMATS.iter();
                let formats = formats.filter(|(_, atom)| looks_valid(*atom, text));
                let formats: Vec<&str> = formats.map(|(name, _)| *name).collect();
                match &mut self.text {
                    Some(known) => known.retain(|name| formats.contains(name)),
                    None => self.text = Some(formats),
                }
            }
            Value::Array(items) => {
                let seen = self.items.get_or_insert_default();
                items.iter().for_each(|item| seen.add(item));
            }
            Value::Object(map) => {
                self.objects += 1;
                for (key, value) in map {
                    let (count, seen) = self.properties.entry(key.clone()).or_default();
                    *count += 1;
                    seen.add(value);
                }
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.null |= other.null;
        self.boolean |= other.boolean;
        self.integer |= other.integer;
        self.fraction |= other.fraction;
        self.text = match (self.text.take(), other.text) {
            (Some(mut own), Some(formats)) => {
                own.retain(|name| formats.contains(name));
                Some(own)
            }
            (own, formats) => own.or(formats),
        };
        if let Some(items) = other.items {
            self.items.get_or_insert_default().merge(*items);
        }
        self.objects += other.objects;
        for (key, (count, seen)) in other.properties {
            let (known, own) = self.properties.entry(key).or_default();
            *known += count;
            own.merge(seen);
        }
    }

    fn schema(self) -> Value {
        let mut types = Vec::new();
        if self.boolean {
            types.push(json!({"type": "boolean"}));
        }
        if self.fraction {
            types.push(json!({"type": "number"}));
        } else if self.integer {
            types.push(json!({"type": "integer"}));
        }
        if let Some(formats) = self.text {
            types.push(match formats.first() {
                Some(format) => json!({"type": "string", "format": format}),
                None => json!({"type": "string"}),
            });
        }
        if let Some(items) = self.items {
            types.push(json!({"type": "array", "items": items.schema()}));
        }
        if self.objects > 0 {
            types.push(object(self.objects, self.properties));
        }
        // Nothing but `null` says nothing.
        if self.null && !types.is_empty() {
            types.push(json!({"type": "null"}));
        }
        match types.len() {
            0 => json!({}),
            1 => types.remove(0),
            _ => json!({"anyOf": types}),
        }
    }
}

fn object(count: usize, properties: IndexMap<String, (usize, Seen)>) -> Value {
    // Numbers and UUIDs are keys of a map, not names.
    let is_key = |key: &String| {
        looks_valid(Atom::Uuid, key) || key.bytes().all(|b| b.is_ascii_digit()) && !key.is_empty()
    };
    if properties.is_empty() {
        return json!({"type": "object"});
    }
    if properties.keys().all(is_key) {
        let mut values = Seen::default();
        properties
            .into_values()
            .for_each(|(_, seen)| values.merge(seen));
        return json!({"type": "object", "additionalProperties": values.schema()});
    }
    let mut required = Vec::new();
    let mut schemas = Map::new();
    for (key, (own, seen)) in properties {
        if own == count {
            required.push(key.clone());
        }
        schemas.insert(key, seen.schema());
    }
    json!({"type": "object", "properties": schemas, "required": required})
}
