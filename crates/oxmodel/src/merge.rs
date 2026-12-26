//! Combining scalar and array schemas that all have to hold (`allOf`).

use std::collections::HashSet;

use fancy_regex::Regex;
use serde_json::{Map, Value, json};

/// One schema for several without properties, and messages about what it doesn't express. What
/// can't be combined comes from the last one.
pub fn merge(schemas: &[&Value]) -> (Value, Vec<String>) {
    let mut merged = Map::new();
    let mut lost = Vec::new();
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
            if matches!(key, "" | "allOf" | "anyOf" | "oneOf" | "$ref" | "nullable")
                || !is_valid(key, value)
            {
                continue;
            }
            let combined = match merged.get(key) {
                Some(known) if known != value => combine(key, known, value, &mut lost),
                _ => value.clone(),
            };
            merged.insert(key.into(), combined);
        }
    }
    let mut lengths = schemas.iter().filter_map(|schema| tuple_length(schema));
    let first = lengths.next();
    if merged.contains_key("items") && lengths.any(|length| Some(length) != first) {
        lost.push(
            "`prefixItems` of different lengths in `allOf`: `items` is not checked for all of them"
                .into(),
        );
    }
    (Value::Object(merged), lost)
}

fn tuple_length(schema: &Value) -> Option<usize> {
    let items = |key: &str| schema.get(key).and_then(Value::as_array);
    items("prefixItems")
        .or_else(|| items("items"))
        .map(Vec::len)
}

const BOUNDS: [(&str, &str); 2] = [
    ("minimum", "exclusiveMinimum"),
    ("maximum", "exclusiveMaximum"),
];

fn combine(key: &str, a: &Value, b: &Value, lost: &mut Vec<String>) -> Value {
    let pick = |larger: bool| match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if (x > y) == larger => a.clone(),
        _ => b.clone(),
    };
    match key {
        "minimum" | "exclusiveMinimum" | "minLength" | "minItems" | "minProperties" => pick(true),
        "maximum" | "exclusiveMaximum" | "maxLength" | "maxItems" | "maxProperties" => pick(false),
        "items" => json!({"allOf": [a, b]}),
        "enum" => match (a.as_array(), b.as_array()) {
            (Some(first), Some(second)) => {
                let both = first.iter().filter(|v| second.iter().any(|w| same(v, w)));
                let both: Vec<Value> = both.cloned().collect();
                if both.is_empty() {
                    // Often a schema that means to replace the values of another one
                    lost.push(
                        "no value is in all `enum`s of `allOf`: the values of all are accepted"
                            .into(),
                    );
                    first.iter().chain(second).cloned().collect()
                } else {
                    both.into()
                }
            }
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
            if both.is_empty() {
                lost.push("no value has all types in `allOf`: only the last one is checked".into());
                both = b;
            }
            json!(both)
        }
        "const" if !same(a, b) => {
            lost.push(format!(
                "no value is both {a} and {b} (`const` in `allOf`): only the last one is checked"
            ));
            b.clone()
        }
        "pattern" => {
            lost.push(format!("only one `pattern` in `allOf` is checked, not {a}"));
            b.clone()
        }
        "multipleOf" => common_multiple(a, b).unwrap_or_else(|| {
            lost.push(format!(
                "only one `multipleOf` in `allOf` is checked, not {a}"
            ));
            b.clone()
        }),
        "format" => match (known_format(a), known_format(b)) {
            (Some(_), None) => a.clone(),
            (Some(known), Some(other)) if known != other => {
                lost.push(format!(
                    "no text has both formats in `allOf`, {a} and {b}: not checked"
                ));
                Value::Null
            }
            _ => b.clone(),
        },
        "prefixItems" => match (a.as_array(), b.as_array()) {
            (Some(a), Some(b)) => {
                let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
                let both = long.iter().zip(short);
                let both = both.map(|(a, b)| {
                    if a == b {
                        a.clone()
                    } else {
                        json!({"allOf": [a, b]})
                    }
                });
                both.chain(long[short.len()..].iter().cloned()).collect()
            }
            _ => b.clone(),
        },
        "required" => match (a.as_array(), b.as_array()) {
            (Some(a), Some(b)) => {
                let more = b.iter().filter(|name| !a.contains(name));
                a.iter().chain(more).cloned().collect()
            }
            _ => b.clone(),
        },
        "uniqueItems" => json!(a == &Value::Bool(true) || b == &Value::Bool(true)),
        _ => b.clone(),
    }
}

/// Whether a keyword has a value it can have: `multipleOf: 0` and `minLength: -1` mean nothing.
pub fn is_valid(key: &str, value: &Value) -> bool {
    match key {
        "multipleOf" => value.as_f64().is_some_and(|step| step > 0.0),
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties" | "maxProperties" => {
            count(value).is_some()
        }
        "minimum" | "maximum" => value.is_number(),
        // A boolean in OpenAPI 3.0 and draft 4
        "exclusiveMinimum" | "exclusiveMaximum" => value.is_number() || value.is_boolean(),
        "pattern" => value.is_string(),
        "enum" => value.is_array(),
        _ => true,
    }
}

/// A length, which may be written as `2.0`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "checked, and saturates"
)]
pub fn count(value: &Value) -> Option<u64> {
    let whole = |value: &f64| *value >= 0.0 && value.fract() == 0.0;
    let float = || value.as_f64().filter(whole).map(|value| value as u64);
    value.as_u64().or_else(float)
}

/// Equal in JSON, where `1` and `1.0` are the same number.
fn same(a: &Value, b: &Value) -> bool {
    a == b || matches!((a.as_f64(), b.as_f64()), (Some(a), Some(b)) if (a - b).abs() == 0.0)
}

/// The formats that become a type of their own; those with the same type are the same here.
fn known_format(format: &Value) -> Option<&str> {
    match format.as_str()? {
        "uuid4" => Some("uuid"),
        "url" => Some("uri"),
        format @ ("date-time" | "date" | "time" | "uuid" | "uri" | "ipv4" | "ipv6" | "byte"
        | "binary" | "decimal") => Some(format),
        _ => None,
    }
}

fn common_multiple(a: &Value, b: &Value) -> Option<Value> {
    let (x, y) = (a.as_u64()?, b.as_u64()?);
    let (mut divisor, mut rest) = (x, y);
    while rest > 0 {
        (divisor, rest) = (rest, divisor % rest);
    }
    Some(x.checked_div(divisor)?.checked_mul(y)?.into())
}

/// Tells whether a value of `enum` or `const` satisfies the keywords next to it; `true` if in
/// doubt. One function for all values: a pattern can take 80 ms to compile, and an `enum` can have
/// thousands of values.
pub fn permits(schema: &Value) -> impl Fn(&Value) -> bool {
    let pattern = schema.get("pattern").and_then(Value::as_str);
    let pattern = pattern.and_then(compile);
    let listed = schema.get("enum").and_then(Value::as_array);
    let known: HashSet<&Value> = listed.into_iter().flatten().collect();
    move |value| {
        let is_listed = || {
            known.contains(value)
                || listed.is_none_or(|listed| listed.iter().any(|other| same(other, value)))
        };
        fits(schema, pattern.as_ref(), value) && is_listed()
    }
}

fn fits(schema: &Value, pattern: Option<&Regex>, value: &Value) -> bool {
    let types = schema.get("type").map(type_names).unwrap_or_default();
    let fits_type = types.is_empty()
        || types.iter().any(|name| match value {
            // Unquoted values in YAML, see `lower_literal`.
            Value::Number(_) | Value::Bool(_) if types == ["string"] => true,
            Value::Null => *name == "null",
            Value::Bool(_) => *name == "boolean",
            Value::Number(number) => {
                let whole = || number.as_f64().is_none_or(|number| number.fract() == 0.0);
                *name == "number" || (*name == "integer" && whole())
            }
            Value::String(_) => *name == "string",
            Value::Array(_) => *name == "array",
            Value::Object(_) => *name == "object",
        });
    let number = |key: &str| {
        let value = schema.get(key).filter(|value| is_valid(key, value));
        value.and_then(Value::as_f64)
    };
    let strict = |key: &str| schema.get(key) == Some(&Value::Bool(true));
    let fits = match value {
        Value::Number(own) => {
            own.as_f64().is_none_or(|own| {
                number("minimum")
                    .is_none_or(|min| own > min || (own >= min && !strict("exclusiveMinimum")))
                    && number("maximum")
                        .is_none_or(|max| own < max || (own <= max && !strict("exclusiveMaximum")))
                    && number("exclusiveMinimum").is_none_or(|min| own > min)
                    && number("exclusiveMaximum").is_none_or(|max| own < max)
            }) && match (
                value.as_i64(),
                schema.get("multipleOf").and_then(Value::as_i64),
            ) {
                (Some(own), Some(step)) => own.checked_rem(step).is_none_or(|rest| rest == 0),
                _ => true,
            }
        }
        Value::String(text) => {
            let length = || f64::from(u32::try_from(text.chars().count()).unwrap_or(u32::MAX));
            number("minLength").is_none_or(|min| length() >= min)
                && number("maxLength").is_none_or(|max| length() <= max)
                && (!text.is_ascii() || pattern.is_none_or(|p| p.is_match(text).unwrap_or(true)))
        }
        _ => true,
    };
    fits_type && fits
}

/// `None` for a pattern that Rust may read in another way than ECMA-262. It does so for texts
/// with letters beyond ASCII too, see `fits`.
fn compile(pattern: &str) -> Option<Regex> {
    let set_operations = ["--", "&&", "~~", r"\<", r"\>"];
    let mut in_class = false;
    let mut escaped = false;
    let nested = pattern.chars().any(|c| {
        let special = !escaped;
        escaped = c == '\\' && special;
        let nested = special && in_class && c == '[';
        in_class = (in_class && !(special && c == ']')) || (special && c == '[');
        nested
    });
    if nested || set_operations.iter().any(|set| pattern.contains(set)) {
        return None;
    }
    Regex::new(pattern).ok()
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
            merge(&[&a, &b]).0,
            json!({"type": ["integer"], "minimum": 3, "maximum": 9, "enum": [2, 3]})
        );
    }

    #[test]
    fn combines_what_it_can() {
        for (key, a, b, expected) in [
            ("multipleOf", json!(4), json!(6), json!(12)),
            ("format", json!("uuid"), json!("x-id"), json!("uuid")),
            ("format", json!("x-id"), json!("date"), json!("date")),
            ("format", json!("uri"), json!("url"), json!("url")),
            ("uniqueItems", json!(true), json!(false), json!(true)),
            ("const", json!(1), json!(1.0), json!(1.0)),
            (
                "prefixItems",
                json!([true, {"minimum": 1}]),
                json!([true, {"maximum": 2}]),
                json!([true, {"allOf": [{"minimum": 1}, {"maximum": 2}]}]),
            ),
        ] {
            let (merged, lost) = merge(&[&json!({key: a}), &json!({key: b})]);
            assert_eq!(merged, json!({key: expected}), "{a} {b}");
            assert_eq!(lost, Vec::<String>::new());
        }
        for (key, a, b, expected) in [
            ("multipleOf", json!(4), json!(0.3), json!(0.3)),
            ("multipleOf", json!(u64::MAX), json!(2), json!(2)),
            ("format", json!("date"), json!("uuid"), json!(null)),
            ("const", json!("a"), json!("b"), json!("b")),
            ("enum", json!(["a"]), json!(["b"]), json!(["a", "b"])),
            ("pattern", json!("^a"), json!("b$"), json!("b$")),
            (
                "type",
                json!("string"),
                json!("integer"),
                json!(["integer"]),
            ),
        ] {
            let (merged, lost) = merge(&[&json!({key: a}), &json!({key: b})]);
            assert_eq!(merged, json!({key: expected}), "{a} {b}");
            assert_eq!(lost.len(), 1, "{a} {b}");
        }
    }

    #[test]
    fn tuples_of_different_lengths() {
        let long = json!({"prefixItems": [true, {"type": "string"}]});
        let short = json!({"prefixItems": [true]});
        assert_eq!(merge(&[&long, &short]), (long.clone(), vec![]));
        let short = json!({"items": [true], "additionalItems": {"minLength": 1}});
        assert_eq!(merge(&[&long, &short]).1.len(), 1);
    }

    #[test]
    fn values_and_the_keywords_next_to_them() {
        for (schema, good, bad) in [
            (
                json!({"type": "integer"}),
                json!([1, 2.0]),
                json!(["a", 1.5, true]),
            ),
            (
                json!({"type": ["string", "null"]}),
                json!(["a", null]),
                json!([1]),
            ),
            (
                json!({"type": "string"}),
                json!(["a", 1, true]),
                json!([[], null]),
            ),
            (
                json!({"minimum": 1, "exclusiveMaximum": 3}),
                json!([1, 2, "x"]),
                json!([0, 3]),
            ),
            (
                json!({"minimum": 1, "exclusiveMinimum": true}),
                json!([2]),
                json!([1]),
            ),
            (json!({"multipleOf": 3}), json!([0, -3]), json!([1])),
            (
                json!({"minLength": 1, "maxLength": 2}),
                json!(["é", "ab", 1]),
                json!(["", "abc"]),
            ),
            (json!({"pattern": "^a"}), json!(["a", "é", 1]), json!(["b"])),
            (json!({"pattern": "^[+--/]$"}), json!(["-", "x"]), json!([])),
            (json!({"pattern": r"^[a[b]$"}), json!(["[", "x"]), json!([])),
            (
                json!({"enum": [1, "a"]}),
                json!([1.0, "a"]),
                json!([2, "b"]),
            ),
        ] {
            for (values, expected) in [(good, true), (bad, false)] {
                for value in values.as_array().unwrap() {
                    assert_eq!(permits(&schema)(value), expected, "{schema} {value}");
                }
            }
        }
    }

    #[test]
    fn boolean_exclusive_bounds_stay_with_their_bound() {
        let a = json!({"minimum": 0, "exclusiveMinimum": true});
        let b = json!({"minimum": 5, "exclusiveMinimum": false});
        assert_eq!(
            merge(&[&a, &b]).0,
            json!({"exclusiveMinimum": 0, "minimum": 5})
        );
    }
}
