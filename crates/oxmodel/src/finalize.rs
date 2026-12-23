//! What needs all definitions at once: `null` of referenced classes, field names,
//! discriminators, defaults and regex engines.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::ir::{Atom, Body, Constraint, DefId, Default, Extra, Module, Ty};
use crate::names::field_name;
use crate::{Options, Warning};

pub fn finalize(module: &mut Module, options: &Options) {
    let nullable: Vec<bool> = (0..module.defs.len())
        .map(|i| module.defs[i].nullable)
        .collect();
    map_types(module, |_, ty| match ty {
        Ty::Named(id) if nullable[id.0] => ty.nullable(),
        ty => ty,
    });
    break_alias_cycles(module);
    settle_patterns(module);
    name_fields(module, options);
    set_discriminators(module);
    settle_defaults(module);
}

fn ids(module: &Module) -> impl Iterator<Item = DefId> + use<> {
    (0..module.defs.len()).map(DefId)
}

/// Rebuild every type of the module; `f` sees the module as it was before.
fn map_types(module: &mut Module, mut f: impl FnMut(&Module, Ty) -> Ty) {
    let mut bodies = Vec::with_capacity(module.defs.len());
    for def in &module.defs {
        let mut map = |ty: &Ty| ty.clone().map(&mut |ty| f(module, ty));
        let mut body = def.body.clone();
        match &mut body {
            Body::Alias(ty) => *ty = map(ty),
            Body::Class(class) => {
                for field in &mut class.fields {
                    field.ty = map(&field.ty);
                }
                if let Extra::Typed(ty) = &mut class.extra {
                    *ty = map(ty);
                }
            }
        }
        bodies.push(body);
    }
    for (def, body) in module.defs.iter_mut().zip(bodies) {
        def.body = body;
    }
}

/// `type A = A | int` has no meaning; behind a list, a dict or a class it has.
fn break_alias_cycles(module: &mut Module) {
    fn direct(ty: &Ty, out: &mut Vec<DefId>) {
        match ty {
            Ty::Named(id) => out.push(*id),
            Ty::Nullable(inner) | Ty::Constrained(inner, _) => direct(inner, out),
            Ty::Union(union) => union.members.iter().for_each(|m| direct(m, out)),
            Ty::Atom(_) | Ty::Literal(_) | Ty::List(_) | Ty::Tuple(_) | Ty::Dict(_) => {}
        }
    }
    for id in ids(module) {
        let mut seen = HashSet::new();
        let mut stack = vec![id];
        let mut circular = false;
        while let Some(next) = stack.pop() {
            if let Body::Alias(ty) = &module.def(next).body {
                let mut targets = Vec::new();
                direct(ty, &mut targets);
                circular |= targets.contains(&id);
                stack.extend(targets.into_iter().filter(|t| seen.insert(*t)));
            }
        }
        if circular {
            warn(
                module,
                id,
                "",
                "refers to itself directly: accepts anything",
            );
            module.defs[id.0].body = Body::Alias(Ty::ANY);
        }
    }
}

fn warn(module: &mut Module, id: DefId, path: &str, message: &str) {
    let location = format!("{}{path}", module.def(id).name);
    module.warnings.push(Warning {
        location,
        message: message.into(),
    });
}

// ---- patterns

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    Rust,
    Python,
    Neither,
}

fn engine(pattern: &str) -> Engine {
    if regex::Regex::new(pattern).is_ok() {
        Engine::Rust
    } else if fancy_regex::Regex::new(pattern).is_ok() {
        Engine::Python
    } else {
        Engine::Neither
    }
}

/// Leave out patterns no engine reads, and find the classes that need Python's `re`.
fn settle_patterns(module: &mut Module) {
    let mut engines: HashMap<String, Engine> = HashMap::new();
    let mut python = vec![false; module.defs.len()];
    let mut dropped = Vec::new();
    for id in ids(module) {
        walk_types(module, id, |path, ty| {
            let Ty::Constrained(_, constraints) = ty else {
                return;
            };
            for constraint in constraints {
                let Constraint::Pattern(pattern) = constraint else {
                    continue;
                };
                match engines
                    .entry(pattern.clone())
                    .or_insert_with(|| engine(pattern))
                {
                    Engine::Rust => {}
                    Engine::Python => python[id.0] = true,
                    Engine::Neither => dropped.push((id, path.to_string(), pattern.clone())),
                }
            }
        });
    }
    for (id, path, pattern) in dropped {
        warn(
            module,
            id,
            &path,
            &format!("pattern {pattern:?} is not checked: invalid regex"),
        );
    }
    if engines.values().any(|engine| *engine == Engine::Neither) {
        map_types(module, |_, ty| match ty {
            Ty::Constrained(inner, mut constraints) => {
                constraints.retain(|c| {
                    !matches!(c, Constraint::Pattern(p) if engines.get(p) == Some(&Engine::Neither))
                });
                inner.constrained(constraints)
            }
            ty => ty,
        });
    }
    if !python.contains(&true) {
        return;
    }
    // A pattern in an alias counts for the classes that use the alias.
    loop {
        let mut changed = false;
        for id in ids(module) {
            let mut uses = false;
            walk_types(module, id, |_, ty| {
                uses |=
                    matches!(ty, Ty::Named(t) if python[t.0] && module.def(*t).class().is_none());
            });
            changed |= uses && !std::mem::replace(&mut python[id.0], true);
        }
        if !changed {
            break;
        }
    }
    for (def, python) in module.defs.iter_mut().zip(python) {
        if let Body::Class(class) = &mut def.body {
            class.python_regex = python;
        }
    }
}

fn walk_types<'a>(module: &'a Module, id: DefId, mut f: impl FnMut(&str, &'a Ty)) {
    match &module.def(id).body {
        Body::Alias(ty) => ty.walk(&mut |ty| f("", ty)),
        Body::Class(class) => {
            for field in &class.fields {
                let path = format!(".{}", field.wire);
                field.ty.walk(&mut |ty| f(&path, ty));
            }
            if let Extra::Typed(ty) = &class.extra {
                ty.walk(&mut |ty| f("{}", ty));
            }
        }
    }
}

// ---- field names

fn name_fields(module: &mut Module, options: &Options) {
    // Bases first: an overriding field keeps the name it has there.
    let mut order: Vec<DefId> = ids(module)
        .filter(|id| module.def(*id).class().is_some())
        .collect();
    order.sort_by_key(|id| module.lineage(*id).count());
    for id in order {
        let class = module.def(id).class().expect("filtered");
        // A field hides a type of the same name from the annotations in its class.
        let mut read: HashSet<&str> =
            HashSet::from(["Field", "ConfigDict", "Annotated", "Literal"]);
        walk_types(module, id, |_, ty| {
            read.insert(match ty {
                Ty::Atom(atom) => atom.root_name(),
                Ty::List(_) => "list",
                Ty::Tuple(_) => "tuple",
                Ty::Dict(_) => "dict",
                Ty::Named(id) => &module.def(*id).name,
                Ty::Literal(_) | Ty::Constrained(..) | Ty::Nullable(_) | Ty::Union(_) => return,
            });
        });
        if matches!(class.extra, Extra::Typed(_)) {
            read.insert("dict");
        }
        let inherited: HashMap<&str, &str> = module
            .lineage(id)
            .skip(1)
            .flat_map(|class| &class.fields)
            .map(|field| (field.wire.as_str(), field.name.as_str()))
            .collect();
        let mut taken: HashSet<String> = inherited.values().map(|name| (*name).into()).collect();
        let mut names: Vec<Option<String>> = class
            .fields
            .iter()
            .map(|field| {
                inherited
                    .get(field.wire.as_str())
                    .map(|name| (*name).into())
            })
            .collect();
        // Properties that can keep their name come before those that have to be changed.
        for keeps in [true, false] {
            for (field, slot) in class.fields.iter().zip(&mut names) {
                if slot.is_some() {
                    continue;
                }
                let name = field_name(&field.wire, options.snake_case, |name| {
                    taken.contains(name) || read.contains(name)
                });
                if (name == field.wire) == keeps {
                    taken.insert(name.clone());
                    *slot = Some(name);
                }
            }
        }
        if let Body::Class(class) = &mut module.defs[id.0].body {
            for (field, name) in class.fields.iter_mut().zip(names) {
                field.name = name.expect("both passes cover all");
            }
        }
    }
}

// ---- discriminators

fn set_discriminators(module: &mut Module) {
    let mut unusable = Vec::new();
    map_types(module, |module, ty| match ty {
        Ty::Union(mut union) => {
            union.discriminator =
                discriminator(module, &union.members, union.declared_tag.as_deref());
            if let (Some(tag), None) = (&union.declared_tag, &union.discriminator) {
                unusable.push(tag.clone());
            }
            Ty::Union(union)
        }
        ty => ty,
    });
    for tag in unusable {
        let message = "discriminator can't be used (needs a required constant string in every \
                       member): the members are tried instead";
        module.warnings.push(Warning {
            location: format!("discriminator {tag:?}"),
            message: message.into(),
        });
    }
}

/// The field whose constant tells the members of a union apart: the declared one, or any that
/// does so in all of them.
fn discriminator(module: &Module, members: &[Ty], declared: Option<&str>) -> Option<String> {
    let classes: Vec<DefId> = members
        .iter()
        .map(|member| match member {
            Ty::Named(id) => module.resolve_class(*id).map(|(id, _)| id),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let tells_apart = |wire: &str| {
        let mut seen = HashSet::new();
        let mut name = None;
        for id in &classes {
            let field = module.field(*id, wire)?;
            let Ty::Literal(values) = &field.ty else {
                return None;
            };
            let same_name = *name.get_or_insert(&field.name) == &field.name;
            if field.default != Default::Required || !same_name {
                return None;
            }
            for value in values {
                if !seen.insert(value.as_str()?) {
                    return None;
                }
            }
        }
        name.cloned()
    };
    if let Some(wire) = declared {
        return tells_apart(wire);
    }
    let first = *classes.first()?;
    module
        .lineage(first)
        .flat_map(|class| &class.fields)
        .find_map(|field| tells_apart(&field.wire))
}

// ---- defaults

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    No,
    Validated,
    Plain,
}

fn settle_defaults(module: &mut Module) {
    let mut changes = Vec::new();
    for id in ids(module) {
        let Some(class) = module.def(id).class() else {
            continue;
        };
        for (index, field) in class.fields.iter().enumerate() {
            let Default::Value(value) = &field.default else {
                continue;
            };
            let default = match fit(module, &field.ty, value, 0) {
                Fit::Plain => continue,
                Fit::Validated => Default::Validated(value.clone()),
                Fit::No => Default::Missing,
            };
            let warn = default == Default::Missing && !value.is_null();
            changes.push((
                id,
                index,
                default,
                warn.then(|| (field.wire.clone(), value.to_string())),
            ));
        }
    }
    for (id, index, default, problem) in changes {
        if let Some((wire, value)) = problem {
            let message = format!("default {value} does not match the type: left out");
            warn(module, id, &format!(".{wire}"), &message);
        }
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.fields[index].default = default;
        }
    }
}

/// How well a default from the document matches a type.
fn fit(module: &Module, ty: &Ty, value: &Value, depth: usize) -> Fit {
    if depth > 16 {
        return Fit::No;
    }
    let plain = |yes: bool| if yes { Fit::Plain } else { Fit::No };
    let fit = |ty: &Ty, value: &Value| fit(module, ty, value, depth + 1);
    match ty {
        Ty::Atom(atom) => match atom {
            Atom::Any => Fit::Plain,
            Atom::None => plain(value.is_null()),
            Atom::Bool => plain(value.is_boolean()),
            Atom::Int => plain(value.is_i64() || value.is_u64()),
            Atom::Float => plain(value.is_number()),
            Atom::Str => plain(value.is_string()),
            Atom::Decimal if value.is_number() => Fit::Validated,
            // An invalid date or URL would make every instance fail.
            Atom::Url
            | Atom::Decimal
            | Atom::Date
            | Atom::DateTime
            | Atom::Time
            | Atom::Duration
            | Atom::Uuid
            | Atom::Ipv4
            | Atom::Ipv6
            | Atom::Base64
            | Atom::Bytes => Fit::No.max(match value.as_str() {
                Some(text) if looks_valid(*atom, text) => Fit::Validated,
                _ => Fit::No,
            }),
        },
        Ty::Literal(values) => plain(values.contains(value)),
        Ty::Constrained(inner, _) => fit(inner, value),
        Ty::Nullable(inner) => {
            if value.is_null() {
                Fit::Plain
            } else {
                fit(inner, value)
            }
        }
        Ty::List(inner) => match value {
            Value::Array(items) => items
                .iter()
                .map(|item| fit(inner, item))
                .min()
                .unwrap_or(Fit::Plain),
            _ => Fit::No,
        },
        Ty::Dict(inner) => match value {
            Value::Object(map) => map
                .values()
                .map(|item| fit(inner, item))
                .min()
                .unwrap_or(Fit::Plain),
            _ => Fit::No,
        },
        // JSON has no tuples.
        Ty::Tuple(items) => match value {
            Value::Array(values) if values.len() == items.len() => {
                let fits = items.iter().zip(values).map(|(ty, value)| fit(ty, value));
                fits.min().unwrap_or(Fit::Validated).min(Fit::Validated)
            }
            _ => Fit::No,
        },
        Ty::Union(union) => union
            .members
            .iter()
            .map(|member| fit(member, value))
            .max()
            .unwrap_or(Fit::No),
        Ty::Named(id) => match (&module.def(*id).body, value) {
            (Body::Alias(ty), _) => fit(ty, value),
            (Body::Class(_), Value::Object(map)) => {
                let fields = module.lineage(*id).flat_map(|class| &class.fields);
                let mut fits = fields.map(|field| match map.get(&field.wire) {
                    Some(value) => fit(&field.ty, value),
                    None if field.default == Default::Required => Fit::No,
                    None => Fit::Plain,
                });
                if fits.any(|fit| fit == Fit::No) {
                    Fit::No
                } else {
                    Fit::Validated
                }
            }
            (Body::Class(_), _) => Fit::No,
        },
    }
}

/// A rough check, strict enough that Pydantic accepts what passes.
fn looks_valid(atom: Atom, text: &str) -> bool {
    let pattern = match atom {
        Atom::Url => r"^https?://[A-Za-z0-9.-]+(:\d{1,4})?(/[\x21-\x7e]*)?$",
        Atom::Decimal => r"^-?\d+(\.\d+)?$",
        Atom::Date => r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|1\d|2[0-8])$",
        Atom::DateTime => {
            r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|1\d|2[0-8])T([01]\d|2[0-3]):[0-5]\d:[0-5]\d(\.\d{1,6})?(Z|[+-]([01]\d|2[0-3]):[0-5]\d)$"
        }
        Atom::Time => r"^([01]\d|2[0-3]):[0-5]\d:[0-5]\d$",
        Atom::Duration => r"^P(\d{1,3}D)?(T(\d{1,3}H)?(\d{1,3}M)?\d{1,3}S)?$",
        Atom::Uuid => r"^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$",
        Atom::Ipv4 => r"^((1?\d?\d|2[0-4]\d)\.){3}(1?\d?\d|2[0-4]\d)$",
        Atom::Ipv6 => r"^::1?$",
        Atom::Bytes => return true,
        _ => return false,
    };
    text != "P"
        && regex::Regex::new(pattern)
            .expect("a valid pattern")
            .is_match(text)
}
