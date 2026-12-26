//! Enum classes, with the option for them: which values get one and what its members are called.
//!
//! Pydantic takes a value for a member less exactly than for a `Literal`: `"1"` is a member of an
//! `IntEnum`, and `bool | Kind` reads the text `"true"` as `True`. So a `Literal` of all members
//! stands for the class next to types that could take its values, and in discriminators.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::finalize::behind_aliases;
use crate::ir::{self, Atom, Body, DefId, EnumClass, Extra, Module, Ty};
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

/// A type in a definition, see [`Def::types`].
type Place = (DefId, usize);

/// A type and where it is written, so where it can be replaced.
type Use<'a> = (Place, &'a Ty);

/// Write the members instead of the class where Pydantic could mistake them in a union: it takes
/// `dt.time | Kind` for a time, and `list[dt.time] | list[Kind]` as well.
pub fn settle_unions(module: &mut Module) {
    let mut rivals = Rivals {
        module,
        open: Vec::new(),
        seen: HashSet::new(),
        found: HashSet::new(),
    };
    for (i, def) in module.defs.iter().enumerate() {
        for (index, ty) in def.types().into_iter().enumerate() {
            ty.walk(&mut |ty| {
                if let Ty::Union(union) = ty {
                    let place = (DefId(i), index);
                    for (i, one) in union.members.iter().enumerate() {
                        let others = &union.members[i + 1..];
                        let pairs = others.iter().map(|other| ((place, one), (place, other)));
                        rivals.open.extend(pairs);
                    }
                }
            });
        }
    }
    rivals.compare_all();
    let mut found: HashMap<Place, HashSet<DefId>> = HashMap::new();
    for (place, id) in rivals.found {
        found.entry(place).or_default().insert(id);
    }
    let mut settled = Vec::new();
    for (place, ids) in found {
        let ty = module.def(place.0).types()[place.1].clone();
        let ty = ty.map(&mut |ty| match ty {
            Ty::Named(id) if ids.contains(&id) => match &module.def(id).body {
                // Pydantic doesn't find the members of these by their values.
                Body::Enum(class) if class.base() == "Enum" => Ty::Literal(class.values.clone()),
                _ => Ty::Members(id),
            },
            ty => ty,
        });
        settled.push((place, ty));
    }
    for ((id, index), ty) in settled {
        *module.defs[id.0].types_mut().swap_remove(index) = ty;
    }
}

/// Types that the same value may be read as.
struct Rivals<'a> {
    module: &'a Module,
    /// Pairs still to compare.
    open: Vec<(Use<'a>, Use<'a>)>,
    seen: HashSet<(*const Ty, *const Ty)>,
    /// Enum classes, and where another type could take their values.
    found: HashSet<(Place, DefId)>,
}

impl<'a> Rivals<'a> {
    fn compare_all(&mut self) {
        while let Some((one, other)) = self.open.pop() {
            let pointers = (std::ptr::from_ref(one.1), std::ptr::from_ref(other.1));
            if pointers.0 != pointers.1
                && self.seen.insert(pointers)
                && !self.unfold(one, other)
                && !self.unfold(other, one)
            {
                self.check(one, other.1);
                self.check(other, one.1);
                self.compare_parts(one, other);
                self.compare_parts(other, one);
            }
        }
    }

    fn check(&mut self, (place, ty): (Place, &Ty), other: &Ty) {
        if let Ty::Named(id) = ty
            && let Body::Enum(class) = &self.module.def(*id).body
            && ty != other
            && (class.base() == "Enum" || !is_distinct(self.module, class.base(), other))
        {
            self.found.insert((place, *id));
        }
    }

    /// Compare what a type stands for instead, if it is no type of its own.
    fn unfold(&mut self, (place, ty): Use<'a>, other: Use<'a>) -> bool {
        match ty {
            Ty::Nullable(inner) | Ty::Constrained(inner, _) | Ty::Checked(inner, _) => {
                self.open.push(((place, inner), other));
            }
            Ty::Union(union) => {
                let members = union.members.iter();
                self.open
                    .extend(members.map(|member| ((place, member), other)));
            }
            Ty::Named(id) => match &self.module.def(*id).body {
                Body::Alias(target) => self.open.push((((*id, 0), target), other)),
                Body::Class(_) | Body::Enum(_) => return false,
            },
            _ => return false,
        }
        true
    }

    fn compare_parts(&mut self, (a, one): Use<'a>, (b, other): Use<'a>) {
        match (one, other) {
            (Ty::List(one), Ty::List(other)) | (Ty::Dict(one), Ty::Dict(other)) => {
                self.open.push(((a, one), (b, other)));
            }
            (Ty::Tuple(items), Ty::List(other)) => {
                let items = items.iter();
                self.open
                    .extend(items.map(|item| ((a, item), (b, &**other))));
            }
            (Ty::Tuple(items), Ty::Tuple(others)) => {
                let pairs = items.iter().zip(others);
                self.open
                    .extend(pairs.map(|(item, other)| ((a, item), (b, other))));
            }
            (Ty::Named(id), Ty::Dict(value)) => {
                let (fields, extra) = self.parts(*id);
                let parts = fields.into_iter().map(|(_, part)| part).chain(extra);
                self.open.extend(parts.map(|part| (part, (b, &**value))));
            }
            (Ty::Named(id), Ty::Named(other)) if !self.told_apart(*id, *other) => {
                let (fields, _) = self.parts(*id);
                let (others, extra) = self.parts(*other);
                let pairs = fields.iter().filter_map(|(wire, part)| {
                    let same = others.iter().find(|(name, _)| name == wire);
                    let same = same.map(|(_, other)| *other).or(extra)?;
                    Some((*part, same))
                });
                let pairs: Vec<(Use, Use)> = pairs.collect();
                // The other class may take a value that isn't for it. Pydantic only prefers this
                // one if the values are of exactly its types, which those of an enum class aren't.
                let converts = |((_, ty), (_, other)): &(Use, Use)| self.converts(ty, other);
                if pairs.iter().any(converts) {
                    for (_, (place, ty)) in fields {
                        self.find_enums(place, ty);
                    }
                }
                self.open.extend(pairs);
            }
            _ => {}
        }
    }

    /// Whether the second type takes values that only the first one is for, by converting them.
    fn converts(&self, ty: &Ty, other: &Ty) -> bool {
        let (from, to) = (self.atoms(ty), self.atoms(other));
        let has = |atoms: &[Atom]| atoms.iter().any(|atom| from.contains(atom));
        !to.contains(&Atom::Any)
            && to.iter().any(|to| match to {
                Atom::Bool => has(&[Atom::Any, Atom::Int, Atom::Float, Atom::Str]),
                Atom::Int | Atom::Float => has(&[Atom::Any, Atom::Bool, Atom::Str]),
                Atom::Str | Atom::None | Atom::Any => false,
                // Formats: a text may look like one.
                _ => has(&[Atom::Any, Atom::Int, Atom::Float, Atom::Str]),
            })
    }

    /// The simple types in a type, also those of constants, without those in classes.
    fn atoms(&self, ty: &Ty) -> HashSet<Atom> {
        let mut atoms = HashSet::new();
        let mut seen = HashSet::new();
        let mut open = vec![ty];
        while let Some(ty) = open.pop() {
            ty.walk(&mut |ty| match ty {
                Ty::Atom(atom) => _ = atoms.insert(*atom),
                Ty::Literal(values) => atoms.extend(values.iter().map(atom_of)),
                Ty::Named(id) | Ty::Members(id) if seen.insert(*id) => {
                    match &self.module.def(*id).body {
                        Body::Alias(target) => open.push(target),
                        Body::Enum(class) => atoms.extend(class.values.iter().map(atom_of)),
                        Body::Class(_) => {}
                    }
                }
                _ => {}
            });
        }
        atoms
    }

    /// Write the members of all enum classes in a type, and in the aliases it uses.
    fn find_enums(&mut self, place: Place, ty: &Ty) {
        let module = self.module;
        let mut seen = HashSet::new();
        let mut open = vec![(place, ty)];
        while let Some((place, ty)) = open.pop() {
            ty.walk(&mut |ty| {
                if let Ty::Named(id) = ty {
                    match &module.def(*id).body {
                        Body::Enum(_) => _ = self.found.insert((place, *id)),
                        Body::Alias(target) if seen.insert(*id) => open.push(((*id, 0), target)),
                        Body::Alias(_) | Body::Class(_) => {}
                    }
                }
            });
        }
    }

    /// The fields of a class by property, inherited ones included, and the type of other
    /// properties.
    fn parts(&self, id: DefId) -> (Vec<(&'a str, Use<'a>)>, Option<Use<'a>>) {
        let mut fields: Vec<(&str, Use)> = Vec::new();
        let mut extra = None;
        let mut next = Some(id);
        while let Some(id) = next
            && let Some(class) = self.module.def(id).class()
        {
            for (i, field) in class.fields.iter().enumerate() {
                if !fields.iter().any(|(wire, _)| *wire == field.wire) {
                    fields.push((&field.wire, ((id, i), &field.ty)));
                }
            }
            if let Extra::Typed(ty) = &class.extra {
                extra = extra.or(Some(((id, class.fields.len()), ty)));
            }
            next = class.base;
        }
        (fields, extra)
    }

    /// Whether no value fits two classes, as a required property has other constants in each.
    fn told_apart(&self, one: DefId, other: DefId) -> bool {
        let module = self.module;
        module.lineage(one).flat_map(|c| &c.fields).any(|field| {
            let Some(same) = module.field(other, &field.wire) else {
                return false;
            };
            let (Some(a), Some(b)) = (module.constants(&field.ty), module.constants(&same.ty))
            else {
                return false;
            };
            let required = [field, same]
                .iter()
                .all(|f| f.default == ir::Default::Required);
            required
                && a.iter()
                    .all(|value| value.is_string() && !b.contains(value))
        })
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
                let Ty::Named(id) = member.unchecked() else {
                    continue;
                };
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
        def.types().into_iter().for_each(&mut find);
    }
    for (id, index, tag) in tags {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.fields[index].ty = Ty::Members(tag);
        }
    }
}

/// The type of a constant.
fn atom_of(value: &Value) -> Atom {
    match value {
        Value::Null => Atom::None,
        Value::Bool(_) => Atom::Bool,
        Value::Number(number) if number.is_f64() => Atom::Float,
        Value::Number(_) => Atom::Int,
        _ => Atom::Str,
    }
}

/// Whether a type leaves the values of an enum class with some base alone, or takes them over
/// without changing them. Not for types that stand for others.
fn is_distinct(module: &Module, base: &str, ty: &Ty) -> bool {
    match ty {
        Ty::Atom(Atom::Str | Atom::None) | Ty::List(_) | Ty::Tuple(_) | Ty::Dict(_) => true,
        Ty::Literal(values) => values.iter().all(Value::is_string),
        Ty::Named(id) => match &module.def(*id).body {
            Body::Class(_) => true,
            Body::Enum(other) => base == "StrEnum" && other.base() == base,
            Body::Alias(_) => false,
        },
        _ => false,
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
