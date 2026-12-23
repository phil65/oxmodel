//! Schemas written inline in the operations of an OpenAPI document.

use serde_json::Value;

use crate::document::{Document, Named};

const METHODS: &[&str] = &[
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

/// Bodies and responses with a schema of their own, those of `components` first.
pub fn inline_schemas(document: &Document) -> Vec<Named<'_>> {
    let mut found = Vec::new();
    for (kind, suffix) in [("requestBodies", "Body"), ("responses", "Response")] {
        // Swagger 2.0 has only `responses`, at the top.
        for parent in ["#/components", "#"] {
            let parent = format!("{parent}/{kind}");
            for (key, body) in entries(document, &parent) {
                let name = if key.ends_with(suffix) {
                    key.into()
                } else {
                    format!("{key} {suffix}")
                };
                contents(body, &pointer(&parent, key), &name, &mut found);
            }
        }
    }
    let parent = "#/parameters";
    for (key, parameter) in entries(document, parent) {
        if is_body(parameter) {
            let name = format!("{key} Body");
            let name = if key.ends_with("Body") { key } else { &name };
            contents(parameter, &pointer(parent, key), name, &mut found);
        }
    }
    for parent in ["#/paths", "#/webhooks"] {
        for (path, item) in entries(document, parent) {
            let item_pointer = pointer(parent, path);
            parameters(item, &item_pointer, path, &mut found);
            for method in METHODS {
                let Some(operation) = item.get(method) else {
                    continue;
                };
                let id = operation.get("operationId").and_then(Value::as_str);
                let id = id.map_or_else(|| format!("{method} {path}"), String::from);
                self::operation(operation, &pointer(&item_pointer, method), &id, &mut found);
            }
        }
    }
    found
}

fn operation<'a>(operation: &'a Value, at: &str, id: &str, found: &mut Vec<Named<'a>>) {
    if let Some(body) = operation.get("requestBody") {
        contents(
            body,
            &pointer(at, "requestBody"),
            &format!("{id} Body"),
            found,
        );
    }
    parameters(operation, at, id, found);
    let Some(responses) = operation.get("responses").and_then(Value::as_object) else {
        return;
    };
    // The first success is what the operation is for; the others have their status in the name.
    let success = responses.keys().find(|status| status.starts_with('2'));
    for (status, response) in responses {
        let name = if Some(status) == success {
            format!("{id} Response")
        } else {
            format!("{id} Response {status}")
        };
        let at = pointer(&pointer(at, "responses"), status);
        contents(response, &at, &name, found);
    }
}

/// Swagger 2.0 has the body among the parameters.
fn parameters<'a>(holder: &'a Value, at: &str, id: &str, found: &mut Vec<Named<'a>>) {
    let parameters = holder.get("parameters").and_then(Value::as_array);
    for (i, parameter) in parameters.into_iter().flatten().enumerate() {
        if is_body(parameter) {
            let at = pointer(&pointer(at, "parameters"), &i.to_string());
            contents(parameter, &at, &format!("{id} Body"), found);
        }
    }
}

fn is_body(parameter: &Value) -> bool {
    parameter.get("in").is_some_and(|place| place == "body")
}

/// The schemas of a body or response, one for each kind of content that has fields.
fn contents<'a>(body: &'a Value, at: &str, name: &str, found: &mut Vec<Named<'a>>) {
    let mut schemas: Vec<(&str, String, &Value)> = Vec::new();
    if let Some(schema) = body.get("schema") {
        schemas.push(("", pointer(at, "schema"), schema));
    }
    let content = body.get("content").and_then(Value::as_object);
    for (media, value) in content.into_iter().flatten() {
        if is_structured(media)
            && let Some(schema) = value.get("schema")
        {
            let at = pointer(&pointer(&pointer(at, "content"), media), "schema");
            schemas.push((media, at, schema));
        }
    }
    // JSON has the plain name, whatever comes first.
    schemas.sort_by_key(|(media, ..)| !media.contains("json"));
    let mut seen: Vec<&Value> = Vec::new();
    for (media, pointer, schema) in schemas {
        // The same as JSON and as a form: once.
        if !schema.is_object() || seen.contains(&schema) {
            continue;
        }
        let name = if seen.is_empty() {
            name.into()
        } else {
            format!("{name} {}", media.rsplit('/').next().unwrap_or_default())
        };
        seen.push(schema);
        found.push(Named {
            key: pointer.clone(),
            pointer,
            name,
            schema,
        });
    }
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

fn entries<'a>(
    document: &'a Document,
    pointer: &str,
) -> impl Iterator<Item = (&'a str, &'a Value)> + use<'a> {
    let map = document.resolve(pointer).and_then(Value::as_object);
    map.into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
}

fn pointer(parent: &str, token: &str) -> String {
    format!("{parent}/{}", token.replace('~', "~0").replace('/', "~1"))
}
