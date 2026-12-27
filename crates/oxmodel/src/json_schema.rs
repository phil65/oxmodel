//! What JSON Schema documents have and OpenAPI doesn't: drafts, `$id` and anchors.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::Error;
use crate::document::percent_decode;
use crate::external::leads_out;
use crate::uri::join;

/// Keywords with a map of names to schemas: its keys are not keywords.
pub const NAMED: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];
/// Keywords with data that may look like a schema.
pub const DATA: &[&str] = &[
    "enum", "const", "default", "example", "examples", "required",
];

/// Whether an object without `openapi` or `swagger` is a JSON Schema.
pub fn is_schema(root: &Map<String, Value>) -> bool {
    [
        "$schema",
        "$id",
        "$ref",
        "$defs",
        "definitions",
        "type",
        "properties",
        "items",
        "prefixItems",
        "additionalProperties",
        "patternProperties",
        "enum",
        "const",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
    ]
    .iter()
    .any(|key| root.contains_key(*key))
}

/// What differs between drafts, and between the versions of OpenAPI.
#[derive(Clone, Copy)]
pub struct Dialect {
    /// The keyword with the URI of a schema; `None` in OpenAPI before 3.1.
    pub id_key: Option<&'static str>,
    /// Whether `$ref` can have siblings: since draft 2019-09.
    pub siblings: bool,
}

/// The dialect that a `$schema` names, or the newest.
pub fn dialect(schema: &Value) -> Result<Dialect, Error> {
    let draft = schema
        .get("$schema")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let is = |number: &str| draft.contains(&format!("draft-{number}/"));
    if ["01", "02", "03"].into_iter().any(is) {
        return Err(Error::Unsupported("JSON Schema before draft 4"));
    }
    Ok(Dialect {
        id_key: Some(if is("04") { "id" } else { "$id" }),
        siblings: !["04", "05", "06", "07"].into_iter().any(is),
    })
}

/// Rewrite all references to `#/...`, wherever `$id` and anchors allow it.
pub fn prepare(root: &mut Value) -> Result<Dialect, Error> {
    let dialect = dialect(root)?;
    let ids = Ids::new(root, dialect, "");
    ids.rewrite(root, "", &|schema, base| {
        if let Some(Value::String(reference)) = schema.get_mut("$ref")
            && let Some(local) = ids.local(reference, base)
        {
            *reference = local;
        }
    });
    // Another document could have one of the anchors as well.
    if dialect.siblings && has_dynamic(root) && !leads_out(root) {
        ids.rewrite(root, "", &|schema, base| {
            if schema.contains_key("$ref") {
                return;
            }
            for key in ["$dynamicRef", "$recursiveRef"] {
                if let Some(Value::String(reference)) = schema.get(key)
                    && let Some(local) = ids.only_target(key, reference, base)
                {
                    schema.remove(key);
                    schema.insert("$ref".into(), local.into());
                    return;
                }
            }
        });
    }
    Ok(dialect)
}

fn has_dynamic(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            ["$dynamicRef", "$recursiveRef"]
                .iter()
                .any(|key| map.contains_key(*key))
                || map.values().any(has_dynamic)
        }
        Value::Array(items) => items.iter().any(has_dynamic),
        _ => false,
    }
}

/// The places in a document that have a URI.
pub struct Ids {
    dialect: Dialect,
    /// Pointers of schemas by URI, and by URI and anchor (`https://a.example/b#anchor`).
    pub places: HashMap<String, String>,
    /// Pointers of the schemas with each `$dynamicAnchor`, and of those with a `$recursiveAnchor`.
    dynamic: HashMap<String, Vec<String>>,
    recursive: Vec<String>,
}

impl Ids {
    /// `location`: where the document is, if that is known.
    pub fn new(root: &Value, dialect: Dialect, location: &str) -> Self {
        let mut ids = Self {
            dialect,
            places: HashMap::from([(location.into(), String::new())]),
            dynamic: HashMap::new(),
            recursive: Vec::new(),
        };
        ids.collect(root, location, "");
        ids
    }

    /// The base URI inside of a schema, and the anchor its `$id` may contain (until draft 7).
    pub fn base<'v>(&self, schema: &'v Map<String, Value>, outer: &str) -> (String, &'v str) {
        let id = self.dialect.id_key.and_then(|key| schema.get(key));
        let id = id.and_then(Value::as_str);
        match id {
            Some(id) if self.dialect.siblings || !schema.contains_key("$ref") => {
                let (uri, anchor) = id.split_once('#').unwrap_or((id, ""));
                (join(outer, uri), anchor)
            }
            _ => (outer.into(), ""),
        }
    }

    fn collect(&mut self, value: &Value, base: &str, pointer: &str) {
        match value {
            Value::Object(schema) => {
                let (inner, anchor) = self.base(schema, base);
                if inner != base {
                    self.places
                        .entry(inner.clone())
                        .or_insert_with(|| pointer.into());
                }
                let anchors = ["$anchor", "$dynamicAnchor"].map(|key| schema.get(key));
                let anchors = anchors.into_iter().flatten().filter_map(Value::as_str);
                for anchor in anchors.chain([anchor]).filter(|anchor| !anchor.is_empty()) {
                    self.places
                        .entry(format!("{inner}#{anchor}"))
                        .or_insert_with(|| pointer.into());
                }
                if let Some(Value::String(anchor)) = schema.get("$dynamicAnchor") {
                    let same = self.dynamic.entry(anchor.clone()).or_default();
                    same.push(pointer.into());
                }
                if schema.get("$recursiveAnchor") == Some(&Value::Bool(true)) {
                    self.recursive.push(pointer.into());
                }
                for (key, value) in schema {
                    let pointer = format!("{pointer}/{}", escape(key));
                    match value {
                        Value::Object(named) if NAMED.contains(&key.as_str()) => {
                            for (name, value) in named {
                                self.collect(value, &inner, &format!("{pointer}/{}", escape(name)));
                            }
                        }
                        _ if DATA.contains(&key.as_str()) => {}
                        _ => self.collect(value, &inner, &pointer),
                    }
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.collect(item, base, &format!("{pointer}/{i}"));
                }
            }
            _ => {}
        }
    }

    /// Call `change` for each schema with what references in it are relative to.
    fn rewrite(
        &self,
        value: &mut Value,
        base: &str,
        change: &impl Fn(&mut Map<String, Value>, &str),
    ) {
        match value {
            Value::Object(schema) => {
                let (base, _) = self.base(schema, base);
                change(schema, &base);
                for (key, value) in schema {
                    match value {
                        Value::Object(named) if NAMED.contains(&key.as_str()) => {
                            for value in named.values_mut() {
                                self.rewrite(value, &base, change);
                            }
                        }
                        _ if DATA.contains(&key.as_str()) => {}
                        _ => self.rewrite(value, &base, change),
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.rewrite(item, base, change);
                }
            }
            _ => {}
        }
    }

    /// Where a `$dynamicRef` or `$recursiveRef` leads, if that is the same wherever it is reached
    /// from: it doesn't lead to a dynamic anchor, or there is no other one it could mean.
    fn only_target(&self, key: &str, reference: &str, base: &str) -> Option<String> {
        let target = self.local(reference, base)?;
        let anchors = if key == "$recursiveRef" {
            if reference != "#" {
                return None;
            }
            Some(&self.recursive)
        } else {
            let anchor = reference.split_once('#').map(|(_, fragment)| fragment);
            let anchor = anchor.filter(|anchor| !anchor.starts_with('/'));
            anchor.and_then(|anchor| self.dynamic.get(&*percent_decode(anchor)))
        };
        let dynamic = anchors.filter(|places| places.iter().any(|place| target[1..] == **place));
        dynamic
            .is_none_or(|places| places.len() == 1)
            .then_some(target)
    }

    /// The pointer for a reference; `None` if it leads out of the document.
    fn local(&self, reference: &str, base: &str) -> Option<String> {
        let (uri, fragment) = reference.split_once('#').unwrap_or((reference, ""));
        let uri = join(base, uri);
        if fragment.is_empty() || fragment.starts_with('/') {
            let place = self.places.get(&uri)?;
            Some(format!("#{place}{fragment}"))
        } else {
            let place = self
                .places
                .get(&format!("{uri}#{}", percent_decode(fragment)))?;
            Some(format!("#{place}"))
        }
    }
}

pub fn escape(token: &str) -> String {
    // `%` as well: pointers in references are percent-decoded.
    token
        .replace('%', "%25")
        .replace('~', "~0")
        .replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn references_become_pointers() {
        let mut schema = json!({
            "$id": "https://a.example/root.json",
            "properties": {
                "own": {"$ref": "https://a.example/root.json#/$defs/plain"},
                "anchor": {"$ref": "#here"},
                "bundled": {"$ref": "other.json"},
                "inside": {"$ref": "other.json#/$defs/x"},
                "outside": {"$ref": "https://b.example/y.json"},
                "$ref": {"$ref": "#"},
            },
            "$defs": {
                "plain": {"$anchor": "here", "default": {"$ref": "#here"}},
                "50% a/b": {"$id": "other.json", "$ref": "#/$defs/x", "$defs": {"x": {}}},
            },
        });
        assert!(prepare(&mut schema).unwrap().siblings);
        let refs = schema["properties"].as_object().unwrap();
        let refs: Vec<_> = refs.values().map(|v| v["$ref"].as_str().unwrap()).collect();
        assert_eq!(
            refs,
            [
                "#/$defs/plain",
                "#/$defs/plain",
                "#/$defs/50%25 a~1b",
                "#/$defs/50%25 a~1b/$defs/x",
                "https://b.example/y.json",
                "#",
            ]
        );
        assert_eq!(
            schema["$defs"]["50% a/b"]["$ref"],
            "#/$defs/50%25 a~1b/$defs/x"
        );
        assert_eq!(schema["$defs"]["plain"]["default"]["$ref"], "#here");
    }

    #[test]
    fn dynamic_references_with_one_target() {
        let prepared = |mut schema: Value| {
            prepare(&mut schema).unwrap();
            schema
        };
        let tree = json!({
            "$id": "https://a.example/tree",
            "$dynamicAnchor": "node",
            "properties": {
                "children": {"items": {"$dynamicRef": "#node"}},
                "plain": {"$dynamicRef": "#/$defs/x"},
                "both": {"$ref": "#/$defs/x", "$dynamicRef": "#node"},
                "nowhere": {"$dynamicRef": "#other"},
                "recursive": {"$recursiveRef": "#"},
            },
            "$defs": {"x": {}},
        });
        let properties = prepared(tree.clone())["properties"].take();
        assert_eq!(properties["children"]["items"], json!({"$ref": "#"}));
        assert_eq!(properties["plain"], json!({"$ref": "#/$defs/x"}));
        assert_eq!(properties["both"]["$dynamicRef"], "#node");
        assert_eq!(properties["nowhere"], json!({"$dynamicRef": "#other"}));
        assert_eq!(properties["recursive"], json!({"$ref": "#"}));
        // Another one with the same name may be what is meant, here or in another document.
        for other in [
            json!({"$id": "strict", "$dynamicAnchor": "node"}),
            json!({"$ref": "https://b.example/other"}),
        ] {
            let mut tree = tree.clone();
            tree["$defs"]["other"] = other;
            let items = &prepared(tree)["properties"]["children"]["items"];
            assert_eq!(*items, json!({"$dynamicRef": "#node"}));
        }
    }

    #[test]
    fn drafts() {
        let draft = |uri: &str| dialect(&json!({"$schema": uri})).map(|dialect| dialect.siblings);
        assert!(!draft("http://json-schema.org/draft-07/schema#").unwrap());
        assert!(draft("https://json-schema.org/draft/2019-09/schema").unwrap());
        assert!(draft("http://json-schema.org/draft-03/schema#").is_err());
        let mut old = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"a": {"id": "#a"}},
            "properties": {"id": {"$ref": "#a"}},
        });
        prepare(&mut old).unwrap();
        assert_eq!(old["properties"]["id"]["$ref"], "#/definitions/a");
    }
}
