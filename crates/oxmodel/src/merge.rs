//! Combining scalar and array schemas that all have to hold (`allOf`).

use serde_json::{Map, Value, json};

/// One schema for several without properties; what can't be combined comes from the last one.
pub fn merge(schemas: &[&Value]) -> Value {
    let mut merged = Map::new();
    for schema in schemas.iter().filter_map(|s| s.as_object()) {
        for (key, value) in schema {
            let mut key = key.as_str();
            // The two spellings of tuples, see `lower::items`.
            let tuple = schema.get("items").is_some_and(Value::is_array);
            key = match key {
                "items" if tuple => "prefixItems",
                "additionalItems" if tuple => "items",
                "additionalItems" => "",
                key => key,
            };
            // The boolean `exclusiveMinimum` of OpenAPI 3.0 belongs to the `minimum` next to it:
            // written as a bound of its own, it can be combined with those of other schemas.
            for (bound, exclusive) in BOUNDS {
                if key == bound && schema.get(exclusive) == Some(&Value::Bool(true)) {
                    key = exclusive;
                } else if key == exclusive && value.is_boolean() {
                    key = "";
                }
            }
            if matches!(key, "" | "allOf" | "anyOf" | "oneOf" | "$ref" | "nullable") {
                continue;
            }
            let combined = match merged.get(key) {
                Some(known) if known != value => combine(key, known, value),
                _ => value.clone(),
            };
            merged.insert(key.into(), combined);
        }
    }
    Value::Object(merged)
}

const BOUNDS: [(&str, &str); 2] = [
    ("minimum", "exclusiveMinimum"),
    ("maximum", "exclusiveMaximum"),
];

fn combine(key: &str, a: &Value, b: &Value) -> Value {
    let pick = |larger: bool| match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if (x > y) == larger => a.clone(),
        _ => b.clone(),
    };
    match key {
        "minimum" | "exclusiveMinimum" | "minLength" | "minItems" | "minProperties" => pick(true),
        "maximum" | "exclusiveMaximum" | "maxLength" | "maxItems" | "maxProperties" => pick(false),
        "items" => json!({"allOf": [a, b]}),
        "enum" => match (a.as_array(), b.as_array()) {
            (Some(a), Some(b)) => a.iter().filter(|v| b.contains(v)).cloned().collect(),
            _ => b.clone(),
        },
        "type" => {
            let (a, b) = (type_names(a), type_names(b));
            let mut both: Vec<&str> = a.iter().filter(|t| b.contains(t)).copied().collect();
            // Integers are numbers.
            if !both.contains(&"integer")
                && ((a.contains(&"integer") && b.contains(&"number"))
                    || (a.contains(&"number") && b.contains(&"integer")))
            {
                both.push("integer");
            }
            json!(if both.is_empty() { b } else { both })
        }
        _ => b.clone(),
    }
}

/// The value of `type` as a list.
pub fn type_names(value: &Value) -> Vec<&str> {
    match value {
        Value::String(name) => vec![name],
        Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_narrower_side() {
        let a = json!({"type": "number", "minimum": 1, "maximum": 9, "enum": [1, 2, 3]});
        let b = json!({"type": "integer", "minimum": 3, "maximum": 20, "enum": [3, 2, 7]});
        assert_eq!(
            merge(&[&a, &b]),
            json!({"type": ["integer"], "minimum": 3, "maximum": 9, "enum": [2, 3]})
        );
    }

    #[test]
    fn boolean_exclusive_bounds_stay_with_their_bound() {
        let a = json!({"minimum": 0, "exclusiveMinimum": true});
        let b = json!({"minimum": 5, "exclusiveMinimum": false});
        assert_eq!(
            merge(&[&a, &b]),
            json!({"exclusiveMinimum": 0, "minimum": 5})
        );
    }
}
