//! The parameters of operations as object schemas, one for each place that has some, and the headers
//! of responses: they are lowered like all others.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};
use typed_arena::Arena;

use crate::Warning;
use crate::document::{Document, Entry, Named, child, reference_to};
use crate::names::TypeNames;
use crate::operations::{items, last, name_there, operations, responses, with_suffix};

/// The values of `in`, and how the classes are called. `formData` is Swagger 2.0; its `body`
/// belongs to `operations`.
const PLACES: [(&str, &str); 5] = [
    ("query", "Query"),
    ("path", "Path"),
    ("header", "Headers"),
    ("cookie", "Cookies"),
    ("formData", "Body"),
];

/// Since OpenAPI 3.2: a parameter that is the whole query, so its schema is what is wanted.
const QUERY_STRING: &str = "querystring";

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

#[derive(Default)]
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
    /// What to call its schema if several operations can have the parameter.
    shared: Option<String>,
}

pub fn schemas<'a>(document: &'a Document, arena: &'a Arena<Value>) -> Parameters<'a> {
    let mut found = Parameters::default();
    let mut shared = HashSet::new();
    // Several paths may be the same one in another file.
    let mut known: HashMap<[String; 2], String> = HashMap::new();
    for operation in operations(document, |_| true) {
        let at = child(&operation.place, "parameters");
        let of_path = document.get(&operation.item, "parameters");
        let places = [
            last(document, &operation.entry).pointer,
            of_path
                .as_ref()
                .map_or_else(String::new, |list| list.pointer.clone()),
        ];
        if let Some(first) = known.get(&places) {
            let kinds = PLACES.iter().map(|(place, _)| *place);
            let same = kinds.chain([QUERY_STRING]);
            let same = same.map(|place| (child(&at, place), child(first, place)));
            found.same.extend(same);
            continue;
        }
        known.insert(places, at.clone());
        let lists = [
            (true, of_path),
            (false, document.get(&operation.entry, "parameters")),
        ];
        let names = [operation.path, operation.item.key, &operation.id];
        let parameters = found.collect(document, names, lists);
        for (place, suffix) in PLACES {
            let parameters = parameters.iter().filter(|p| p.place == place);
            let key = child(&at, place);
            let name = format!("{} {suffix}", operation.id);
            found.object(document, arena, parameters, &mut shared, key, name);
        }
        for parameter in parameters.iter().filter(|p| p.place == QUERY_STRING) {
            let schema = property(document, parameter, &mut shared, &mut found.schemas);
            found.schemas.push(Named {
                key: child(&at, QUERY_STRING),
                pointer: String::new(),
                name: format!("{} Query", operation.id),
                schema: arena.alloc(schema),
            });
        }
    }
    found
}

/// The headers of responses.
pub fn response_headers<'a>(document: &'a Document, arena: &'a Arena<Value>) -> Parameters<'a> {
    let mut found = Parameters::default();
    let mut shared = HashSet::new();
    // By the place of the headers: several operations may refer to a response.
    let mut known: HashMap<String, String> = HashMap::new();
    for operation in operations(document, |_| true) {
        for (suffix, response) in responses(document, &operation.entry) {
            let Some(headers) = document.get(&response, "headers") else {
                continue;
            };
            let at = child(&child(&operation.place, "responses"), response.key);
            let key = child(&at, "headers");
            if let Some(first) = known.get(&headers.pointer) {
                found.same.push((key, first.clone()));
                continue;
            }
            known.insert(headers.pointer.clone(), key.clone());
            let name = match document.follow(&response).get(1) {
                Some(first) => with_suffix(&name_there(document, &first.pointer), "Response"),
                None => format!("{} {suffix}", operation.id),
            };
            let mut parameters = Vec::new();
            for header in document.entries(&headers) {
                let entry = last(document, &header);
                if let Some(Value::String(reference)) = entry.value.get("$ref") {
                    let names = [operation.path, &operation.id];
                    found.left_out(document, names, reference, "header");
                } else if document.is_swagger() || !header.key.eq_ignore_ascii_case("content-type")
                {
                    let elsewhere = entry.pointer != header.pointer;
                    let shared = elsewhere.then(|| name_there(document, &entry.pointer));
                    parameters.push(Parameter {
                        name: header.key,
                        place: "header",
                        entry,
                        shared: shared.map(|name| with_suffix(&name, "Header")),
                    });
                }
            }
            let name = format!("{name} Headers");
            found.object(document, arena, parameters.iter(), &mut shared, key, name);
        }
    }
    found
}

impl<'a> Parameters<'a> {
    pub fn extend(&mut self, other: Self) {
        self.schemas.extend(other.schemas);
        self.same.extend(other.same);
        self.warnings.extend(other.warnings);
    }

    /// Add the schema of an object with a property for each parameter, if there are some.
    fn object<'p>(
        &mut self,
        document: &'a Document,
        arena: &'a Arena<Value>,
        parameters: impl Iterator<Item = &'p Parameter<'a>>,
        shared: &mut HashSet<String>,
        key: String,
        name: String,
    ) where
        'a: 'p,
    {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for parameter in parameters {
            let value = parameter.entry.value;
            let property = property(document, parameter, shared, &mut self.schemas);
            properties.insert(parameter.name.into(), property);
            // A path without one of its parameters is another path.
            if parameter.place == "path" || value.get("required") == Some(&Value::Bool(true)) {
                required.push(parameter.name);
            }
        }
        if properties.is_empty() {
            return;
        }
        let schema = json!({
            "type": "object",
            "properties": properties,
            "required": required,
        });
        self.schemas.push(Named {
            key,
            pointer: String::new(),
            name,
            schema: arena.alloc(schema),
        });
    }

    /// Warn about a reference to a parameter that is not there.
    fn left_out(
        &mut self,
        document: &Document,
        [path, id]: [&str; 2],
        reference: &str,
        what: &str,
    ) {
        // There are warnings for all references to other documents.
        if document.unresolved_index(reference).is_none() {
            let problem = document.problem(reference);
            let warning = Warning {
                location: TypeNames::candidate(id),
                message: format!("{problem}: the {what} is left out"),
            };
            self.warnings.push((path.into(), warning));
        }
    }

    /// The parameters of a path and those of its operation, which replace others. `names`: the
    /// path that is selected or not, the one with the parameters, and the operation.
    fn collect(
        &mut self,
        document: &'a Document,
        [selected, path, id]: [&str; 3],
        lists: [(bool, Option<Entry<'a>>); 2],
    ) -> Vec<Parameter<'a>> {
        let mut parameters: Vec<Parameter> = Vec::new();
        for (of_path, list) in lists {
            for item in list.map(|list| items(document, &list)).unwrap_or_default() {
                let entry = last(document, &item);
                let text = |key: &str| entry.value.get(key).and_then(Value::as_str);
                if let Some(reference) = text("$ref") {
                    self.left_out(document, [selected, id], reference, "parameter");
                    continue;
                }
                let mut warn = |message: String| {
                    let location = TypeNames::candidate(id);
                    let warning = Warning { location, message };
                    self.warnings.push((selected.into(), warning));
                };
                let (Some(name), Some(place)) = (text("name"), text("in")) else {
                    warn("a parameter without `name` or `in` is left out".into());
                    continue;
                };
                if !PLACES.iter().any(|(known, _)| *known == place) && place != QUERY_STRING {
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
                    let shared = if listed {
                        format!("{path} {name}")
                    } else {
                        name_there(document, &entry.pointer)
                    };
                    with_suffix(&shared, "Parameter")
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
                    name: name.clone(),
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
