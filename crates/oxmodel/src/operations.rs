//! Schemas written inline in the operations of an OpenAPI document.

use std::collections::HashSet;

use serde_json::Value;

use crate::document::{Document, Entry, Named, child, unescape};

const METHODS: &[&str] = &[
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

/// An operation, wherever the path leads.
pub struct Operation<'a> {
    /// Its `operationId`, or its method and path.
    pub id: String,
    pub method: &'static str,
    pub entry: Entry<'a>,
}

/// The operations of a path in the order of [`METHODS`].
pub fn operations<'a>(
    document: &'a Document,
    item: &Entry<'a>,
) -> impl Iterator<Item = Operation<'a>> {
    METHODS.iter().filter_map(|method| {
        let entry = document.get(item, method)?;
        let id = document.get(&entry, "operationId");
        let id = id.and_then(|id| id.value.as_str());
        Some(Operation {
            method,
            id: id.map_or_else(|| format!("{method} {}", item.key), String::from),
            entry,
        })
    })
}

/// Where the paths are.
pub const PATHS: [&str; 2] = ["paths", "webhooks"];

/// Bodies and responses with a schema of their own, those of `components` first.
pub fn inline_schemas(document: &Document) -> Vec<Named<'_>> {
    let mut found = Found {
        document,
        schemas: Vec::new(),
        seen: HashSet::new(),
        wherever: false,
    };
    for (kind, suffix) in [("requestBodies", "Body"), ("responses", "Response")] {
        // Swagger 2.0 has only `responses`, at the top.
        for keys in [&["components", kind][..], &[kind]] {
            for body in document.map(keys).unwrap_or_default() {
                found.contents(&body, &with_suffix(body.key, suffix));
            }
        }
    }
    for parameter in document.map(&["parameters"]).unwrap_or_default() {
        if is_body(parameter.value) {
            found.contents(&parameter, &with_suffix(parameter.key, "Body"));
        }
    }
    found.paths(|_| true);
    found.schemas
}

/// The schemas of bodies and responses in some paths, wherever these are. They have the pointers
/// that `inline_schemas` gives them.
pub fn schemas_of_paths(document: &Document, wanted: impl Fn(&str) -> bool) -> Vec<Named<'_>> {
    let mut found = Found {
        document,
        schemas: Vec::new(),
        seen: HashSet::new(),
        wherever: true,
    };
    found.paths(wanted);
    found.schemas
}

/// Whether there is a path like this.
pub fn has_path(document: &Document, wanted: impl Fn(&str) -> bool) -> bool {
    let paths = PATHS.iter().filter_map(|key| document.map(&[key]));
    paths.flatten().any(|item| wanted(item.key))
}

struct Found<'a> {
    document: &'a Document,
    schemas: Vec<Named<'a>>,
    /// Pointers of bodies and responses.
    seen: HashSet<String>,
    /// Whether those in `components` count where they are referred to.
    wherever: bool,
}

impl<'a> Found<'a> {
    fn paths(&mut self, wanted: impl Fn(&str) -> bool) {
        let document = self.document;
        let paths = PATHS.iter().filter_map(|key| document.map(&[key]));
        for item in paths.flatten().filter(|item| wanted(item.key)) {
            if let Some(parameters) = document.get(&item, "parameters") {
                self.parameters(&parameters, item.key);
            }
            for operation in operations(document, &item) {
                self.operation(&operation.entry, &operation.id);
            }
        }
    }

    fn operation(&mut self, operation: &Entry<'a>, id: &str) {
        if let Some(body) = self.document.get(operation, "requestBody") {
            self.body(&body, &format!("{id} Body"), "Body");
        }
        if let Some(parameters) = self.document.get(operation, "parameters") {
            self.parameters(&parameters, id);
        }
        let responses = self.document.get(operation, "responses");
        let responses = responses.map(|responses| self.document.entries(&responses));
        let responses = responses.unwrap_or_default();
        // The first success is what the operation is for; the others have their status in the name.
        let success = responses.iter().find(|r| r.key.starts_with('2'));
        let success = success.map(|response| response.key);
        for response in &responses {
            let name = if Some(response.key) == success {
                format!("{id} Response")
            } else {
                format!("{id} Response {}", response.key)
            };
            self.body(response, &name, "Response");
        }
    }

    /// Swagger 2.0 has the body among the parameters.
    fn parameters(&mut self, parameters: &Entry<'a>, id: &str) {
        for parameter in items(self.document, parameters) {
            let target = last(self.document, &parameter);
            if is_body(target.value) {
                self.body(&parameter, &format!("{id} Body"), "Body");
            }
        }
    }

    /// A body or response of an operation. One in another document is generated once, with the
    /// name it has there; one in `components` has been already.
    fn body(&mut self, body: &Entry<'a>, name: &str, suffix: &str) {
        let layers = self.document.follow(body);
        let Some(first) = layers.get(1) else {
            self.contents(body, name);
            return;
        };
        let target = layers.last().expect("there is a first");
        if self.wherever || !target.pointer.starts_with('#') {
            let name = name_there(self.document, &first.pointer);
            self.contents(target, &with_suffix(&name, suffix));
        }
    }

    /// The schemas of a body or response, one for each kind of content that has fields.
    fn contents(&mut self, body: &Entry<'a>, name: &str) {
        let document = self.document;
        let target = last(document, body);
        // Another one in the document itself has its own turn.
        let elsewhere = target.pointer != body.pointer && target.pointer.starts_with('#');
        if elsewhere || !self.seen.insert(target.pointer.clone()) {
            return;
        }
        let mut schemas: Vec<(&str, Entry)> = Vec::new();
        schemas.extend(document.get(&target, "schema").map(|schema| ("", schema)));
        let content = document.get(&target, "content");
        for media in content.map(|c| document.entries(&c)).unwrap_or_default() {
            if is_structured(media.key)
                && let Some(schema) = document.get(&last(document, &media), "schema")
            {
                schemas.push((media.key, schema));
            }
        }
        // JSON has the plain name, whatever comes first.
        schemas.sort_by_key(|(media, ..)| !media.contains("json"));
        let mut seen: Vec<&Value> = Vec::new();
        for (media, schema) in schemas {
            // The same as JSON and as a form: once.
            if !schema.value.is_object() || seen.contains(&schema.value) {
                continue;
            }
            let name = if seen.is_empty() {
                name.into()
            } else {
                format!("{name} {}", media.rsplit('/').next().unwrap_or_default())
            };
            seen.push(schema.value);
            self.schemas.push(Named {
                key: schema.pointer.clone(),
                pointer: schema.pointer,
                name,
                schema: schema.value,
            });
        }
    }
}

/// What an entry refers to in the end.
pub fn last<'a>(document: &'a Document, entry: &Entry<'a>) -> Entry<'a> {
    let last = document.follow(entry).pop();
    last.expect("the entry itself")
}

/// The items of a list.
pub fn items<'a>(document: &'a Document, list: &Entry<'a>) -> Vec<Entry<'a>> {
    let list = last(document, list);
    let items = list.value.as_array().into_iter().flatten().enumerate();
    items
        .map(|(i, value)| Entry {
            key: "",
            pointer: child(&list.pointer, &i.to_string()),
            value,
        })
        .collect()
}

/// The name something has in the document it is in: its key, or the name of the file.
pub fn name_there(document: &Document, pointer: &str) -> String {
    match pointer.split_once('#') {
        Some((_, path)) if !path.is_empty() => {
            unescape(path.rsplit('/').next().unwrap_or_default()).into_owned()
        }
        _ => document.words(pointer),
    }
}

pub fn with_suffix(name: &str, suffix: &str) -> String {
    if name.ends_with(suffix) {
        name.into()
    } else {
        format!("{name} {suffix}")
    }
}

fn is_body(parameter: &Value) -> bool {
    parameter.get("in").is_some_and(|place| place == "body")
}

fn is_structured(media: &str) -> bool {
    let media = media.split(';').next().unwrap_or_default().trim();
    media.ends_with("/json")
        || media.ends_with("+json")
        || matches!(
            media,
            "*/*" | "application/x-www-form-urlencoded" | "multipart/form-data"
        )
}
