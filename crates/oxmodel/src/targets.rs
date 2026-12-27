//! Other code than Pydantic models: what the types become that a target doesn't have. This is the last
//! step before the definitions are sorted and written, see `emit::plain`.

use std::collections::{HashMap, HashSet};

use indexmap::IndexSet;
use serde_json::Value;

use crate::emit::plain::construct;
use crate::finalize::{discriminator, ids, map_types, walk_types, warn};
use crate::ir::{Atom, Body, Constraint, DefId, Default, Extra, Module, Ty};
use crate::{Error, Options};

/// What the generated classes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OutputFormat {
    /// Models that derive from Pydantic's `BaseModel`.
    Pydantic,
    /// `TypedDict`s: types for the data as it is, which nothing checks when it runs.
    TypedDict,
    /// Dataclasses of the standard library.
    Dataclass,
    /// `msgspec.Struct`s.
    Msgspec,
}

impl OutputFormat {
    /// The name of the format in the options of the command and in Python.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "pydantic" => Self::Pydantic,
            "typed-dict" => Self::TypedDict,
            "dataclass" => Self::Dataclass,
            "msgspec" => Self::Msgspec,
            _ => return None,
        })
    }

    /// Names of types that a module with these classes needs itself.
    pub fn reserved(self) -> &'static [&'static str] {
        match self {
            Self::TypedDict => &["NotRequired", "TypedDict"],
            _ => &[],
        }
    }

    /// Names that a class body reads, besides those of types.
    pub fn read(self) -> &'static [&'static str] {
        match self {
            Self::Pydantic => &["Field", "ConfigDict", "Annotated", "Literal"],
            Self::TypedDict => &["Annotated", "Literal"],
            Self::Dataclass => &["field", "Annotated", "Literal"],
            Self::Msgspec => &["msgspec", "Annotated", "Literal"],
        }
    }
}

/// Whether the options are possible for the format.
pub fn check(options: &Options) -> Result<(), Error> {
    if options.output_format == OutputFormat::Pydantic {
        return Ok(());
    }
    for (used, name) in [
        (options.base_class.is_some(), "base_class"),
        (options.validators, "validators"),
        (options.schema_extras, "schema_extras"),
        (options.types_module.is_some(), "types_module"),
    ] {
        if used {
            return Err(Error::OnlyPydantic(name));
        }
    }
    Ok(())
}

/// `json`: whether the data comes from JSON, and is not of Python types already.
pub fn adapt(module: &mut Module, options: &Options, json: bool) {
    let format = options.output_format;
    if format == OutputFormat::Pydantic {
        return;
    }
    if format == OutputFormat::Msgspec {
        drop_empty_classes(module);
        break_circles(module);
    }
    if format != OutputFormat::Dataclass {
        flatten(module);
    }
    map_types(module, |module, ty| match ty {
        Ty::Atom(atom) => Ty::Atom(self::atom(atom, format, json)),
        Ty::Constrained(inner, _) if format != OutputFormat::Msgspec => *inner,
        Ty::Members(_) if format == OutputFormat::Msgspec => {
            Ty::Literal(module.constants(&ty).unwrap_or_default().to_vec())
        }
        ty => ty,
    });
    if format == OutputFormat::Msgspec {
        limits(module);
        literals(module);
        tags(module);
        unions(module);
        additional_properties(module);
    }
    if format != OutputFormat::TypedDict {
        defaults(module);
    }
}

fn atom(atom: Atom, format: OutputFormat, json: bool) -> Atom {
    match (format, atom) {
        (OutputFormat::Dataclass, Atom::Url | Atom::Base64) => Atom::Str,
        // Formats are off for JSON, so these are the only ones that are there.
        (OutputFormat::TypedDict, Atom::Bytes) if json => Atom::Str,
        (OutputFormat::TypedDict | OutputFormat::Msgspec, Atom::NumberDecimal) => Atom::Float,
        (OutputFormat::Msgspec, Atom::Url | Atom::Ipv4 | Atom::Ipv6) => Atom::Str,
        // It reads all `bytes` as base64.
        (OutputFormat::Msgspec, Atom::Bytes) if json => Atom::Str,
        (OutputFormat::Msgspec, Atom::Base64) => Atom::Bytes,
        (_, atom) => atom,
    }
}

/// All fields in each class, without bases: a subclass of a `TypedDict` can't change a field, and that
/// of a `Struct` has its tag.
fn flatten(module: &mut Module) {
    let mut changes = Vec::new();
    for id in ids(module) {
        if module
            .def(id)
            .class()
            .is_none_or(|class| class.base.is_none())
        {
            continue;
        }
        let mut fields = indexmap::IndexMap::new();
        let lineage: Vec<_> = module.lineage(id).collect();
        for class in lineage.iter().rev() {
            for field in &class.fields {
                fields.insert(field.wire.clone(), field.clone());
            }
        }
        let extras = lineage.iter().map(|class| &class.extra);
        let extra = extras.clone().find(|extra| **extra != Extra::Unspecified);
        changes.push((
            id,
            fields.into_values().collect(),
            extra.cloned().unwrap_or(Extra::Unspecified),
        ));
    }
    for (id, fields, extra) in changes {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.base = None;
            class.fields = fields;
            class.extra = extra;
        }
    }
}

/// A `Struct` only keeps its fields: without any, it is a `dict`.
fn drop_empty_classes(module: &mut Module) {
    let mut changes = Vec::new();
    for id in ids(module) {
        if module.def(id).class().is_none()
            || module.lineage(id).any(|class| !class.fields.is_empty())
        {
            continue;
        }
        let mut extras = module.lineage(id).map(|class| &class.extra);
        let extra = extras.find(|extra| **extra != Extra::Unspecified);
        let values = match extra {
            Some(Extra::Forbid) => continue,
            Some(Extra::Typed(ty)) => ty.clone(),
            _ => Ty::ANY,
        };
        changes.push((id, values.dict()));
    }
    let gone: HashSet<DefId> = changes.iter().map(|(id, _)| *id).collect();
    for (id, ty) in changes {
        module.defs[id.0].body = Body::Alias(ty);
    }
    for def in &mut module.defs {
        if let Body::Class(class) = &mut def.body {
            class.base = class.base.filter(|base| !gone.contains(base));
        }
    }
}

/// An alias can't lead back to itself but through a class.
fn break_circles(module: &mut Module) {
    fn aliases(module: &Module, id: DefId) -> Vec<DefId> {
        let mut found = Vec::new();
        if let Body::Alias(ty) = &module.def(id).body {
            ty.walk(&mut |ty| found.extend(ty.named()));
        }
        found
    }
    let leads_to = |module: &Module, from: DefId, to: DefId| {
        let mut seen = HashSet::new();
        let mut open = vec![from];
        while let Some(id) = open.pop() {
            if id == to {
                return true;
            }
            if seen.insert(id) {
                open.extend(aliases(module, id));
            }
        }
        false
    };
    for id in ids(module) {
        let targets: HashSet<DefId> = aliases(module, id).into_iter().collect();
        let back = targets.into_iter().filter(|to| leads_to(module, *to, id));
        let back: HashSet<DefId> = back.collect();
        if back.is_empty() {
            continue;
        }
        if let Body::Alias(ty) = &module.def(id).body {
            let ty = ty.clone().map(&mut |ty| match ty {
                Ty::Named(id) if back.contains(&id) => Ty::ANY,
                ty => ty,
            });
            module.defs[id.0].body = Body::Alias(ty);
            let message = "msgspec has no recursive aliases: accepts anything inside of itself";
            warn(module, id, "", message);
        }
    }
}

/// Change types, with a warning for those `f` has a message for.
fn change(module: &mut Module, f: impl Fn(&Module, &Ty) -> Option<(Ty, Option<String>)>) {
    // From the inside: what is in a type may have changed when it is asked about.
    let mut messages = Vec::new();
    for id in ids(module) {
        walk_types(module, id, |path, ty| {
            // The types in it have their own turn; the last one is the type itself.
            let mut left = 0;
            ty.walk(&mut |_| left += 1);
            let settled = ty.clone().map(&mut |inner| {
                left -= 1;
                match f(module, &inner) {
                    Some((new, _)) if left > 0 => new,
                    _ => inner,
                }
            });
            if let Some((_, Some(message))) = f(module, &settled) {
                messages.push((id, String::from(path), message));
            }
        });
    }
    for (id, path, message) in messages {
        warn(module, id, &path, &message);
    }
    map_types(module, |module, ty| match f(module, &ty) {
        Some((new, _)) => new,
        None => ty,
    });
}

/// Leave out the limits that msgspec doesn't have.
fn limits(module: &mut Module) {
    change(module, |_, ty| {
        let Ty::Constrained(inner, constraints) = ty else {
            return None;
        };
        let mut left_out = Vec::new();
        let mut kept: Vec<Constraint> = Vec::new();
        for constraint in constraints {
            let possible = match (&**inner, constraint) {
                (Ty::Atom(Atom::Int), Constraint::Number(_, number)) => number.is_i64(),
                // 19.99 is no multiple of 0.01 for it.
                (Ty::Atom(Atom::Float), Constraint::Number("multiple_of", number)) => {
                    number.as_f64().is_some_and(|number| number.fract() == 0.0)
                }
                (Ty::Atom(Atom::Float), Constraint::Number(..))
                | (Ty::Atom(Atom::Str), Constraint::Pattern(_) | Constraint::PythonPattern(_)) => {
                    true
                }
                (
                    Ty::Atom(Atom::Str) | Ty::List(_) | Ty::Dict(_),
                    Constraint::Length(_, length),
                ) => i64::try_from(*length).is_ok(),
                _ => false,
            };
            if possible {
                kept.push(constraint.clone());
            } else {
                left_out.push(match constraint {
                    Constraint::Number(name, number) => format!("{name}={number}"),
                    Constraint::Length(name, length) => format!("{name}={length}"),
                    Constraint::Pattern(_) | Constraint::PythonPattern(_) => "pattern".into(),
                });
            }
        }
        // It takes one of `ge` and `gt` only.
        for (inclusive, exclusive) in [("ge", "gt"), ("le", "lt")] {
            let find = |name: &str| {
                kept.iter().find_map(|constraint| match constraint {
                    Constraint::Number(own, number) if *own == name => number.as_f64(),
                    _ => None,
                })
            };
            if let (Some(closed), Some(open)) = (find(inclusive), find(exclusive)) {
                let open_is_stricter = if inclusive == "ge" {
                    open >= closed
                } else {
                    open <= closed
                };
                let gone = if open_is_stricter {
                    inclusive
                } else {
                    exclusive
                };
                kept.retain(|c| !matches!(c, Constraint::Number(name, _) if *name == gone));
            }
        }
        if kept == *constraints {
            return None;
        }
        let message = (!left_out.is_empty())
            .then(|| format!("msgspec can't check `{}` here", left_out.join("`, `")));
        Some(((**inner).clone().constrained(kept), message))
    });
}

/// `Literal`s and enums only have texts or integers of 64 bits.
fn literals(module: &mut Module) {
    for def in &mut module.defs {
        if let Body::Enum(class) = &def.body {
            let texts = class.values.iter().filter(|value| value.is_string());
            if ![0, class.values.len()].contains(&texts.count()) {
                def.body = Body::Alias(Ty::Literal(class.values.clone()));
            }
        }
    }
    change(module, |_, ty| {
        let Ty::Literal(values) = ty else {
            return None;
        };
        let possible = |value: &&Value| value.is_string() || value.is_i64();
        if values.iter().all(|value| possible(&value)) {
            return None;
        }
        let mut types = Vec::new();
        if values.iter().any(Value::is_boolean) {
            types.push(Ty::Atom(Atom::Bool));
        }
        if values
            .iter()
            .any(|value| value.is_number() && !value.is_i64())
        {
            types.push(Ty::Atom(Atom::Int));
        }
        let rest: Vec<Value> = values.iter().filter(possible).cloned().collect();
        if !rest.is_empty() {
            types.push(Ty::Literal(rest));
        }
        let all = values.contains(&true.into()) && values.contains(&false.into());
        let message = "msgspec can't check constants but texts and integers of 64 bits";
        Some((Ty::union(types, None), (!all).then(|| message.into())))
    });
}

/// The members of a type without aliases.
fn leaves<'a>(module: &'a Module, ty: &'a Ty) -> Vec<&'a Ty> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut open = vec![ty];
    while let Some(ty) = open.pop() {
        match ty {
            Ty::Nullable(inner) => {
                found.push(&Ty::Atom(Atom::None));
                open.push(inner);
            }
            Ty::Checked(inner, _) => open.push(inner),
            Ty::Union(union) => open.extend(union.members.iter().rev()),
            Ty::Named(id) => match &module.def(*id).body {
                Body::Alias(target) if seen.insert(id) => open.push(target),
                Body::Alias(_) => {}
                Body::Class(_) | Body::Enum(_) => found.push(ty),
            },
            _ => found.push(ty),
        }
    }
    found
}

/// Structs that are the members of a union need a constant that tells them apart: their tag, which is
/// then no field any more.
fn tags(module: &mut Module) {
    let mut tags: HashMap<DefId, (String, String)> = HashMap::new();
    for id in ids(module) {
        walk_types(module, id, |_, ty| {
            if !matches!(ty, Ty::Union(_)) {
                return;
            }
            let leaves = leaves(module, ty).into_iter();
            let members: IndexSet<Ty> = leaves
                .filter(|ty| {
                    ty.named()
                        .is_some_and(|id| module.def(id).class().is_some())
                })
                .cloned()
                .collect();
            let members: Vec<Ty> = members.into_iter().collect();
            let Some(name) = (members.len() > 1)
                .then(|| discriminator(module, &members, None))
                .flatten()
            else {
                return;
            };
            let own = members.iter().map(|member| {
                let id = member.named()?;
                let mut fields = module.def(id).class()?.fields.iter();
                let field = fields.find(|field| field.name == name)?;
                match module.constants(&field.ty)? {
                    [Value::String(value)] => {
                        let tag = (field.wire.clone(), value.clone());
                        let free = tags.get(&id).is_none_or(|known| *known == tag);
                        free.then_some((id, tag))
                    }
                    _ => None,
                }
            });
            if let Some(own) = own.collect::<Option<Vec<_>>>() {
                tags.extend(own);
            }
        });
    }
    for (id, tag) in tags {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.fields.retain(|field| field.wire != tag.0);
            class.tag = Some(Box::new(tag));
        }
    }
}

/// What msgspec tells apart in a union; it takes only one of each.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Null,
    Bool,
    Int,
    Float,
    Text,
    List,
    Object,
}

fn kinds(module: &Module, ty: &Ty) -> Option<Vec<Kind>> {
    let of_values = |values: &[Value]| {
        let kind = |value: &Value| {
            if value.is_string() {
                Kind::Text
            } else {
                Kind::Int
            }
        };
        let kinds: IndexSet<Kind> = values.iter().map(kind).collect();
        kinds.into_iter().collect()
    };
    Some(match ty {
        Ty::Constrained(inner, _) => return kinds(module, inner),
        Ty::Literal(values) => of_values(values),
        Ty::Atom(atom) => vec![match atom {
            Atom::Any => return None,
            Atom::None => Kind::Null,
            Atom::Bool => Kind::Bool,
            Atom::Int => Kind::Int,
            Atom::Float => Kind::Float,
            _ => Kind::Text,
        }],
        Ty::List(_) | Ty::Tuple(_) => vec![Kind::List],
        Ty::Dict(_) => vec![Kind::Object],
        Ty::Named(_) => match module.enum_class(ty) {
            Some((_, class)) => of_values(&class.values),
            None => vec![Kind::Object],
        },
        _ => return None,
    })
}

fn unions(module: &mut Module) {
    change(module, |module, ty| {
        if !matches!(ty, Ty::Union(_)) {
            return None;
        }
        let leaves = leaves(module, ty).into_iter();
        let (null, leaves): (Vec<&Ty>, Vec<&Ty>) =
            leaves.partition(|ty| **ty == Ty::Atom(Atom::None));
        let count = leaves.len();
        let leaves: IndexSet<&Ty> = leaves.into_iter().collect();
        // An alias of one of the others is a second one of its kind.
        let twice = leaves.len() < count;
        let all: Option<Vec<Vec<Kind>>> = leaves.iter().map(|ty| kinds(module, ty)).collect();
        let Some(all) = all else {
            let message = "msgspec can't have this type in a union: accepts anything";
            return Some((Ty::ANY, Some(message.into())));
        };
        let of = |kind: Kind| {
            let members = leaves.iter().zip(&all);
            members
                .filter(move |(_, kinds)| kinds.contains(&kind))
                .map(|(ty, _)| *ty)
        };
        let tag = |ty: &&Ty| module.def(ty.named()?).class()?.tag.as_deref();
        let mut lost = Vec::new();
        let mut types = Vec::new();
        let mut merged = HashSet::new();
        for (kind, instead, name) in [
            (Kind::Text, Ty::Atom(Atom::Str), "texts"),
            (Kind::Int, Ty::Atom(Atom::Int), "integers"),
            (Kind::List, Ty::ANY.list(), "lists"),
            (Kind::Object, Ty::ANY.dict(), "objects"),
        ] {
            let members: Vec<&Ty> = of(kind).collect();
            let tags: Option<HashSet<&(String, String)>> = members.iter().map(tag).collect();
            let tagged = tags.is_some_and(|tags| {
                let fields: HashSet<&String> = tags.iter().map(|(field, _)| field).collect();
                kind == Kind::Object && fields.len() == 1 && tags.len() == members.len()
            });
            if members.len() < 2 || tagged {
                continue;
            }
            merged.insert(kind);
            if !members.contains(&&instead) {
                lost.push(name);
            }
            types.push(instead);
        }
        if merged.is_empty() && !twice {
            return None;
        }
        // What isn't merged stays, in its place.
        let rest = leaves.iter().zip(&all).filter_map(|(ty, kinds)| match ty {
            Ty::Literal(values) => {
                let kept = values.iter().filter(|value| {
                    let kind = if value.is_string() {
                        Kind::Text
                    } else {
                        Kind::Int
                    };
                    !merged.contains(&kind)
                });
                let kept: Vec<Value> = kept.cloned().collect();
                (!kept.is_empty()).then_some(Ty::Literal(kept))
            }
            ty => (!kinds.iter().any(|kind| merged.contains(kind))).then(|| (*ty).clone()),
        });
        let rest: Vec<Ty> = rest.collect();
        let message = (!lost.is_empty()).then(|| {
            let lost = lost.join(" or ");
            format!("msgspec has no unions of several types of {lost}: accepts any of them")
        });
        let ty = Ty::union(rest.into_iter().chain(types).collect(), None);
        let ty = if null.is_empty() { ty } else { ty.nullable() };
        Some((ty, message))
    });
}

fn additional_properties(module: &mut Module) {
    for id in ids(module) {
        let open = |extra: &Extra| matches!(extra, Extra::Allow | Extra::Typed(_));
        if module
            .def(id)
            .class()
            .is_some_and(|class| open(&class.extra))
        {
            warn(module, id, "", "msgspec doesn't keep additional properties");
        }
    }
}

/// Leave out the defaults that can't be written as Python values.
fn defaults(module: &mut Module) {
    let mut gone = Vec::new();
    for id in ids(module) {
        let fields = module.def(id).class().map(|class| &class.fields);
        for (index, field) in fields.into_iter().flatten().enumerate() {
            if let Default::Value(value) | Default::Validated(value) = &field.default
                && construct(module, &field.ty, value).is_none()
            {
                gone.push((id, index, field.wire.clone(), value.to_string()));
            }
        }
    }
    for (id, index, wire, value) in gone {
        let message = format!("default {value} can't be written as a value of the type: left out");
        warn(module, id, &format!(".{wire}"), &message);
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.fields[index].default = Default::Missing;
        }
    }
}
