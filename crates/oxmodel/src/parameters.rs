//! The parameters of operations as object schemas, one for each place that has some: they are
//! lowered like all others.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};
use typed_arena::Arena;

use crate::Warning;
use crate::document::{Document, Entry, Named, child, reference_to};
use crate::names::TypeNames;
use crate::operations::{PATHS, items, last, name_there, operations, with_suffix};

/// The values of `in`, and how the classes are called. `formData` is Swagger 2.0; its `body`
/// belongs to `operations`.
const PLACES: [(&str, &str); 5] = [
    ("query", "Query"),
    ("path", "Path"),
    ("header", "Headers"),
    ("cookie", "Cookies"),
    ("formData", "Body"),
];

/// OpenAPI 3 describes these elsewhere, and says that parameters for them have no effect.
const IGNORED_HEADERS: [&str; 3] = ["accept", "authorization", "content-type"];

/// The keywords of a schema that a parameter of Swagger 2.0 can have.
const KEYWORDS: &[&str] = &[
    "default",
    "enum",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "format",
    "items",
    "maxItems",
    "maxLength",
    "maximum",
    "minItems",
    "minLength",
    "minimum",
    "multipleOf",
    "nullable",
    "pattern",
    "type",
    "uniqueItems",
];

pub struct Parameters<'a> {
    pub schemas: Vec<Named<'a>>,
    /// Keys for one of the `schemas`, with the key it has there.
    pub same: Vec<(String, String)>,
    /// With the path they are about.
    pub warnings: Vec<(String, Warning)>,
}

struct Parameter<'a> {
    name: &'a str,
    place: &'a str,
    entry: Entry<'a>,
    /// What to call its schema if several operations have the parameter.
    shared: Option<String>,
}

pub fn schemas<'a>(document: &'a Document, arena: &'a Arena<Value>) -> Parameters<'a> {
    let mut found = Parameters {
        schemas: Vec::new(),
        same: Vec::new(),
        warnings: Vec::new(),
    };
    let mut shared = HashSet::new();
    // Several paths may be the same one in another file.
    let mut known: HashMap<[String; 2], String> = HashMap::new();
    let paths = PATHS.iter().flat_map(|key| {
        let items = document.map(&[key]).unwrap_or_default();
        items.into_iter().map(move |item| (*key, item))
    });
    for (key, item) in paths {
        for operation in operations(document, &item) {
            let at = child(&child("#", key), item.key);
            let at = child(&child(&at, operation.method), "parameters");
            let of_path = document.get(&item, "parameters");
            let places = [
                last(document, &operation.entry).pointer,
                of_path
                    .as_ref()
                    .map_or_else(String::new, |list| list.pointer.clone()),
            ];
            if let Some(first) = known.get(&places) {
                let same = PLACES.map(|(place, _)| (child(&at, place), child(first, place)));
                found.same.extend(same);
                continue;
            }
            known.insert(places, at.clone());
            let lists = [
                (true, of_path),
                (false, document.get(&operation.entry, "parameters")),
            ];
            let parameters = found.collect(document, item.key, &operation.id, lists);
            for (place, suffix) in PLACES {
                let mut properties = Map::new();
                let mut required = Vec::new();
                for parameter in parameters.iter().filter(|p| p.place == place) {
                    let value = parameter.entry.value;
                    let property = property(document, parameter, &mut shared, &mut found.schemas);
                    properties.insert(parameter.name.into(), property);
                    // A path without one of its parameters is another path.
                    if place == "path" || value.get("required") == Some(&Value::Bool(true)) {
                        required.push(parameter.name);
                    }
                }
                if properties.is_empty() {
                    continue;
                }
                let schema = json!({
                    "type": "object",
                    "properties": properties,
                    "required": required,
                });
                found.schemas.push(Named {
                    key: child(&at, place),
                    pointer: String::new(),
                    name: format!("{} {suffix}", operation.id),
                    schema: arena.alloc(schema),
                });
            }
        }
    }
    found
}

impl Parameters<'_> {
    /// The parameters of a path and those of its operation, which replace others.
    fn collect<'a>(
        &mut self,
        document: &'a Document,
        path: &str,
        id: &str,
        lists: [(bool, Option<Entry<'a>>); 2],
    ) -> Vec<Parameter<'a>> {
        let mut parameters: Vec<Parameter> = Vec::new();
        let mut warn = |message: String| {
            let location = TypeNames::candidate(id);
            let warning = Warning { location, message };
            self.warnings.push((path.into(), warning));
        };
        for (of_path, list) in lists {
            for item in list.map(|list| items(document, &list)).unwrap_or_default() {
                let entry = last(document, &item);
                let text = |key: &str| entry.value.get(key).and_then(Value::as_str);
                if let Some(reference) = text("$ref") {
                    // There are warnings for all references to other documents.
                    if document.unresolved_index(reference).is_none() {
                        let problem = document.problem(reference);
                        warn(format!("{problem}: the parameter is left out"));
                    }
                    continue;
                }
                let (Some(name), Some(place)) = (text("name"), text("in")) else {
                    warn("a parameter without `name` or `in` is left out".into());
                    continue;
                };
                if !PLACES.iter().any(|(known, _)| *known == place) {
                    if place != "body" {
                        warn(format!("parameters in {place:?} are left out"));
                    }
                    continue;
                }
                let header = place == "header";
                if header
                    && !document.is_swagger()
                    && IGNORED_HEADERS.iter().any(|h| h.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                let elsewhere = entry.pointer != item.pointer;
                let listed = entry.pointer.rsplit('/').next();
                let listed = listed.is_some_and(|key| key.parse::<usize>().is_ok());
                let shared = (of_path || elsewhere).then(|| {
                    if listed {
                        format!("{path} {name}")
                    } else {
                        name_there(document, &entry.pointer)
                    }
                });
                let parameter = Parameter {
                    name,
                    place,
                    entry,
                    shared,
                };
                let same = |known: &&mut Parameter| {
                    known.place == place
                        && (known.name == name || header && known.name.eq_ignore_ascii_case(name))
                };
                match parameters.iter_mut().find(same) {
                    Some(known) => *known = parameter,
                    None => parameters.push(parameter),
                }
            }
        }
        parameters
    }
}

/// The schema of a parameter, with what the parameter itself says about it.
fn property<'a>(
    document: &'a Document,
    parameter: &Parameter<'a>,
    seen: &mut HashSet<String>,
    schemas: &mut Vec<Named<'a>>,
) -> Value {
    let entry = &parameter.entry;
    let schema = document.get(entry, "schema").or_else(|| {
        let content = document.get(entry, "content")?;
        let media = document.entries(&content).into_iter().next()?;
        document.get(&last(document, &media), "schema")
    });
    let mut property = match (schema, &parameter.shared) {
        (Some(schema), Some(name)) if has_properties(schema.value) => {
            // One class for all operations.
            let reference = reference_to(&schema.pointer);
            if seen.insert(schema.pointer.clone()) {
                schemas.push(Named {
                    key: schema.pointer.clone(),
                    pointer: schema.pointer,
                    name: with_suffix(name, "Parameter"),
                    schema: schema.value,
                });
            }
            json!({"$ref": reference})
        }
        (Some(schema), _) => schema.value.clone(),
        (None, _) if document.is_swagger() => own_schema(entry.value),
        (None, _) => json!({}),
    };
    if property == Value::Bool(true) {
        property = json!({});
    }
    if let Some(property) = property.as_object_mut() {
        for key in ["description", "deprecated"] {
            if let Some(value) = entry.value.get(key) {
                property.insert(key.into(), value.clone());
            }
        }
        // Those of the parameter, in which each one of several is an object around the value.
        let examples = document.get(entry, "examples");
        let examples = examples.map(|examples| document.entries(&examples));
        let examples = examples.unwrap_or_default().into_iter();
        let examples = examples.filter_map(|e| document.get(&last(document, &e), "value"));
        let mut examples: Vec<Value> = examples.map(|example| example.value.clone()).collect();
        examples.extend(entry.value.get("example").cloned());
        if !examples.is_empty() {
            property.insert("examples".into(), examples.into());
        }
        let own = entry.value.as_object().into_iter().flatten();
        for (key, value) in own.filter(|(key, _)| key.starts_with("x-")) {
            property.insert(key.clone(), value.clone());
        }
    }
    property
}

/// Whether there is a class in a schema.
fn has_properties(schema: &Value) -> bool {
    match schema {
        Value::Object(map) => {
            map.get("properties").is_some_and(Value::is_object) || map.values().any(has_properties)
        }
        Value::Array(items) => items.iter().any(has_properties),
        _ => false,
    }
}

/// Swagger 2.0 has the keywords of the schema in the parameter.
fn own_schema(parameter: &Value) -> Value {
    let keywords = parameter.as_object().into_iter().flatten();
    let keywords = keywords.filter(|(key, _)| KEYWORDS.contains(&key.as_str()));
    let mut schema: Map<String, Value> = keywords
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if schema.get("type").is_some_and(|kind| kind == "file") {
        schema.insert("type".into(), "string".into());
        schema.insert("format".into(), "binary".into());
    }
    schema.into()
}
