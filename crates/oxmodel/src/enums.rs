//! Enum classes, with the option for them: which values get one and what its members are called.
//!
//! Pydantic takes a value for a member less exactly than for a `Literal`: `"1"` is a member of an
//! `IntEnum`, and `bool | Kind` reads the text `"true"` as `True`. So a `Literal` of all members
//! stands for the class next to types that could take its values, and in discriminators.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::finalize::behind_aliases;
use crate::ir::{Atom, Body, DefId, EnumClass, Extra, Module, Ty, Union};
use crate::lower::array;
use crate::names::{is_identifier, is_keyword, normalize, snake_case};
use crate::unicode::is_continue;

/// What the module imports for them, so that no other class can have these names.
pub const BASES: [&str; 3] = ["Enum", "IntEnum", "StrEnum"];

/// The extensions with names for the values, in the order of `enum`.
const NAMES: [&str; 2] = ["x-enum-varnames", "x-enumNames"];

/// Attributes that `Enum` has itself, or doesn't allow.
const RESERVED: [&str; 3] = ["mro", "name", "value"];

/// Whether some values get a class: strings and integers that Pydantic finds in one. For Python,
/// `True` is the same member as `1`.
pub fn has_class(values: &[Value]) -> bool {
    values.len() > 1 && values.iter().all(|v| v.is_string() || v.is_i64())
}

impl EnumClass {
    /// `given`: names for values, by [`text`].
    pub fn new(values: Vec<Value>, given: &HashMap<String, String>) -> Self {
        let wanted: Vec<String> = values
            .iter()
            .map(|value| {
                let value = text(value);
                let given = given.get(&value).and_then(|name| identifier(name, false));
                given.unwrap_or_else(|| member_name(&value))
            })
            .collect();
        let mut taken: HashSet<String> = wanted.iter().cloned().collect();
        let mut seen = HashSet::new();
        let mut names = Vec::with_capacity(wanted.len());
        for name in &wanted {
            let mut unique = name.clone();
            let mut number = 2;
            if !seen.insert(name) {
                while !taken.insert(unique.clone()) {
                    unique = format!("{name}_{number}");
                    number += 1;
                }
            }
            names.push(unique);
        }
        Self { values, names }
    }

    pub fn base(&self) -> &'static str {
        if self.values.iter().all(Value::is_string) {
            "StrEnum"
        } else if self.values.iter().all(Value::is_i64) {
            "IntEnum"
        } else {
            "Enum"
        }
    }

    pub fn member(&self, value: &Value) -> Option<&str> {
        let index = self.values.iter().position(|known| known == value)?;
        Some(&self.names[index])
    }
}

/// How a value is written, without quotes.
fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), String::from)
}

/// The names that schemas have for their values.
pub fn given_names<'a>(schemas: impl IntoIterator<Item = &'a Value>) -> HashMap<String, String> {
    let mut given = HashMap::new();
    for schema in schemas {
        let values = array(schema, "enum");
        let names = NAMES.iter().map(|key| array(schema, key));
        // With another number of names it is not clear which is whose.
        for names in names.filter(|names| names.len() == values.len()) {
            for (value, name) in values.iter().zip(names) {
                if let Some(name) = name.as_str() {
                    given.entry(text(value)).or_insert_with(|| name.into());
                }
            }
        }
    }
    given
}

/// `in-stock` → `IN_STOCK`, `-1` → `MINUS_1`, `2fa` → `VALUE_2FA`
fn member_name(value: &str) -> String {
    let mut chars = value.chars();
    let sign = match (chars.next(), chars.next()) {
        (Some('+'), Some(c)) if is_continue(c) => "PLUS_",
        (Some('-'), Some(c)) if is_continue(c) => "MINUS_",
        _ => "",
    };
    match identifier(value, true) {
        Some(name) if sign.is_empty() => name,
        Some(name) => format!("{sign}{}", name.strip_prefix("VALUE_").unwrap_or(&name)),
        None if value.is_empty() => "EMPTY".into(),
        None => "VALUE".into(),
    }
}

/// The name of a member for some text; `None` if there is no letter or digit in it.
fn identifier(text: &str, upper: bool) -> Option<String> {
    let mut name = String::with_capacity(text.len());
    for c in text.chars() {
        if is_continue(c) {
            name.push(c);
        } else if !name.ends_with('_') {
            name.push('_');
        }
    }
    if upper {
        let capital = |c: char| {
            let valid = c.to_uppercase().all(is_continue);
            if valid {
                c.to_uppercase().collect()
            } else {
                String::from(c)
            }
        };
        name = snake_case(&name).chars().map(capital).collect();
    }
    let name = normalize(name);
    // `_x` would be private, and `_x_` is for `Enum` itself.
    let name = name.trim_matches('_');
    if name.is_empty() {
        return None;
    }
    let mut name = String::from(name);
    if !is_identifier(&name) {
        name.insert_str(0, if upper { "VALUE_" } else { "value_" });
    }
    if is_keyword(&name) || RESERVED.contains(&&*name) {
        name.push('_');
    }
    is_identifier(&name).then_some(name)
}

impl Module {
    /// The enum class that a type is.
    pub fn enum_class<'a>(&'a self, ty: &'a Ty) -> Option<(DefId, &'a EnumClass)> {
        let (Ty::Named(id) | Ty::Members(id)) = behind_aliases(self, ty) else {
            return None;
        };
        match &self.def(*id).body {
            Body::Enum(class) => Some((*id, class)),
            _ => None,
        }
    }

    /// The values of a `Literal` or an enum class.
    pub fn constants<'a>(&'a self, ty: &'a Ty) -> Option<&'a [Value]> {
        match ty {
            Ty::Literal(values) => Some(values),
            ty => self.enum_class(ty).map(|(_, class)| &*class.values),
        }
    }
}

/// Write the members instead of the class in a union where Pydantic could mistake them.
pub fn settle_union(module: &Module, union: Union) -> Ty {
    let mut changed = false;
    let members: Vec<Ty> = union
        .members
        .iter()
        .enumerate()
        .map(|(i, member)| {
            let Some((id, class)) = module.enum_class(member) else {
                return member.clone();
            };
            let mut others = union.members.iter().enumerate().filter(|(j, _)| *j != i);
            let base = class.base();
            if base != "Enum" && others.all(|(_, other)| is_distinct(module, base, other)) {
                return member.clone();
            }
            changed = true;
            if base == "Enum" {
                // Pydantic doesn't find the members of these by their values.
                Ty::Literal(class.values.clone())
            } else {
                Ty::Members(id)
            }
        })
        .collect();
    if changed {
        Ty::union(members, union.declared_tag)
    } else {
        Ty::Union(union)
    }
}

/// Pydantic wants a `Literal` for the field that tells the members of a union apart.
pub fn settle_tags(module: &mut Module) {
    let mut tags = Vec::new();
    let mut find = |ty: &Ty| {
        ty.walk(&mut |ty| {
            let Ty::Union(union) = ty else { return };
            let Some(name) = &union.discriminator else {
                return;
            };
            for member in &union.members {
                let Ty::Named(id) = member else { continue };
                let mut next = module.resolve_class(*id);
                while let Some((id, class)) = next {
                    if let Some(index) = class.fields.iter().position(|field| field.name == *name) {
                        let tag = module.enum_class(&class.fields[index].ty);
                        tags.extend(tag.map(|(tag, _)| (id, index, tag)));
                        break;
                    }
                    next = class.base.and_then(|base| module.resolve_class(base));
                }
            }
        });
    };
    for def in &module.defs {
        match &def.body {
            Body::Alias(ty) => find(ty),
            Body::Class(class) => {
                class.fields.iter().for_each(|field| find(&field.ty));
                if let Extra::Typed(ty) = &class.extra {
                    find(ty);
                }
            }
            Body::Enum(_) => {}
        }
    }
    for (id, index, tag) in tags {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.fields[index].ty = Ty::Members(tag);
        }
    }
}

/// Whether a type leaves the values of an enum class with some base alone, or takes them over
/// without changing them.
fn is_distinct(module: &Module, base: &str, ty: &Ty) -> bool {
    match behind_aliases(module, ty) {
        Ty::Atom(Atom::Str | Atom::None) | Ty::List(_) | Ty::Tuple(_) | Ty::Dict(_) => true,
        Ty::Constrained(inner, _) | Ty::Nullable(inner) => is_distinct(module, base, inner),
        Ty::Union(union) => union
            .members
            .iter()
            .all(|member| is_distinct(module, base, member)),
        Ty::Literal(values) => values.iter().all(Value::is_string),
        Ty::Named(id) => match &module.def(*id).body {
            Body::Class(_) => true,
            Body::Enum(other) => base == "StrEnum" && other.base() == base,
            Body::Alias(_) => false,
        },
        Ty::Atom(_) | Ty::Members(_) | Ty::Own(..) => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn names_of_members() {
        for (value, name) in [
            ("cat", "CAT"),
            ("in-stock", "IN_STOCK"),
            ("userID", "USER_ID"),
            ("gpt-3.5", "GPT_3_5"),
            ("+1", "PLUS_1"),
            ("-1", "MINUS_1"),
            ("-created", "MINUS_CREATED"),
            ("2fa", "VALUE_2FA"),
            ("", "EMPTY"),
            ("*", "VALUE"),
            ("- -", "VALUE"),
            ("_x_", "X"),
            ("__class__", "CLASS"),
            ("None", "NONE"),
            ("名前", "名前"),
            ("\u{b5}s", "\u{39c}S"),
            ("\u{19b}a", "\u{19b}A"),
        ] {
            assert_eq!(member_name(value), name, "{value}");
        }
    }

    #[test]
    fn members_are_unique() {
        let names = |values: Value, given: &[(&str, &str)]| {
            let given = given.iter().map(|(k, v)| ((*k).into(), (*v).into()));
            let Value::Array(values) = values else {
                panic!("a list")
            };
            EnumClass::new(values, &given.collect()).names
        };
        assert_eq!(
            names(json!(["a", "A", "a_2", "a "]), &[]),
            ["A", "A_3", "A_2", "A_4"]
        );
        assert_eq!(
            names(
                json!([1, 2, 3, 4, 5, 6]),
                &[
                    ("1", "NotFound"),
                    ("2", "name"),
                    ("3", "class"),
                    ("4", "_private_"),
                    ("5", "2 b"),
                    ("6", "?")
                ]
            ),
            [
                "NotFound",
                "name_",
                "class_",
                "private",
                "value_2_b",
                "VALUE_6"
            ]
        );
    }
}
