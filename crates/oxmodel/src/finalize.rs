//! What needs all definitions at once: `null` of referenced classes, field names,
//! discriminators, defaults and regex engines.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::enums::{settle_tags, settle_unions};
use crate::ir::{Atom, Body, Constraint, DefId, Default, Extra, Module, Ty, Union};
use crate::lower::{class_of_path, integer_bound};
use crate::names::{TypeNames, field_name, is_attribute, is_builtin};
use crate::overlap::keep_properties;
use crate::pattern::{Spelling, portable, python_reads, very_end};
use crate::validators::CheckId;
use crate::{Options, OutputFormat, Warning};

pub fn finalize(module: &mut Module, options: &Options) {
    if module.defs.iter().any(|def| def.replaced) {
        map_types(module, |module, ty| match ty {
            Ty::Named(id) if module.def(id).replaced => behind_aliases(module, &ty).clone(),
            ty => ty,
        });
    }
    leave_to_own_types(module);
    if options.merge_classes {
        merge_classes(module);
    }
    let nullable: Vec<bool> = (0..module.defs.len())
        .map(|i| module.defs[i].nullable)
        .collect();
    map_types(module, |module, ty| match ty {
        Ty::Named(id) if nullable[id.0] => ty.nullable(),
        Ty::Checked(inner, checks) if module.checks.hold(&checks, &Value::Null) == Some(true) => {
            inner.checked(checks)
        }
        ty => ty,
    });
    keep_properties(module);
    if options.enum_classes {
        settle_unions(module);
    }
    map_types(module, |module, ty| match ty {
        Ty::Union(union) => Ty::Union(separate_numbers(
            module,
            order_string_formats(module, union),
        )),
        ty => ty,
    });
    break_alias_cycles(module);
    settle_patterns(module, options.output_format == OutputFormat::Msgspec);
    name_fields(module, options);
    set_discriminators(module);
    settle_tags(module);
    settle_defaults(module);
    if options.constant_defaults {
        constant_defaults(module);
    }
}

/// What an own type accepts is up to it: no checks for values that may be of one.
fn leave_to_own_types(module: &mut Module) {
    if module.own_types.is_empty() || module.checks.is_empty() {
        return;
    }
    let mut left = Vec::new();
    for id in ids(module) {
        walk_types(module, id, |path, ty| {
            if let Ty::Checked(inner, checks) = ty
                && let Some(own) = own_type(module, inner)
            {
                let keywords = checks.iter().map(|check| &module.checks.get(*check).0);
                let message = keywords
                    .map(|keyword| format!("`{keyword}` is not checked for the type {own}"));
                left.push((id, String::from(path), message.collect::<Vec<_>>()));
            }
        });
    }
    if left.is_empty() {
        return;
    }
    map_types(module, |module, ty| match ty {
        Ty::Checked(inner, _) if own_type(module, &inner).is_some() => *inner,
        ty => ty,
    });
    for (id, path, messages) in left {
        for message in messages {
            // The test of the keyword may have met the type already.
            let location = format!("{}{path}", module.def(id).name);
            let known = Warning { location, message };
            if !module.warnings.iter().any(|(warning, _)| *warning == known) {
                warn(module, id, &path, &known.message);
            }
        }
    }
}

/// The path of an own type that the values of a type may be of, not only those in them.
fn own_type<'a>(module: &'a Module, ty: &'a Ty) -> Option<&'a str> {
    let mut open = vec![ty];
    let mut seen = HashSet::new();
    while let Some(ty) = open.pop() {
        match ty {
            Ty::Own(index, _) => return Some(&module.own_types[*index]),
            Ty::Nullable(inner) | Ty::Constrained(inner, _) | Ty::Checked(inner, _) => {
                open.push(inner);
            }
            Ty::Union(union) => open.extend(&union.members),
            Ty::Named(id) if seen.insert(*id) => {
                if let Body::Alias(target) = &module.def(*id).body {
                    open.push(target);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn ids(module: &Module) -> impl Iterator<Item = DefId> + use<> {
    (0..module.defs.len()).map(DefId)
}

/// Rebuild every type of the module; `f` sees the module as it was before.
pub fn map_types(module: &mut Module, mut f: impl FnMut(&Module, Ty) -> Ty) {
    let mut types = Vec::new();
    let mut map = |ty: &Ty| types.push(ty.clone().map(&mut |ty| f(module, ty)));
    let unions = module.any_of.iter().chain(&module.one_of);
    unions.flatten().for_each(&mut map);
    for def in &module.defs {
        match &def.body {
            Body::Enum(_) => {}
            Body::Alias(ty) => map(ty),
            Body::Class(class) => {
                class.fields.iter().for_each(|field| map(&field.ty));
                if let Extra::Typed(ty) = &class.extra {
                    map(ty);
                }
            }
        }
    }
    // In the same order.
    let mut types = types.into_iter();
    let mut set = |ty: &mut Ty| *ty = types.next().expect("one for each");
    let unions = module.any_of.iter_mut().chain(&mut module.one_of);
    unions.flatten().for_each(&mut set);
    for def in &mut module.defs {
        match &mut def.body {
            Body::Enum(_) => {}
            Body::Alias(ty) => set(ty),
            Body::Class(class) => {
                class.fields.iter_mut().for_each(|field| set(&mut field.ty));
                if let Extra::Typed(ty) = &mut class.extra {
                    set(ty);
                }
            }
        }
    }
}

/// In JSON mode, Pydantic tries union members left to right and string-format types like
/// `AwareDatetime` or `dt.time` also accept plain strings (`"1700000000"`, `"12:30"`).
/// Putting `str` members before string-format members keeps plain strings unchanged and matches
/// Python validation. Likewise, `float` comes before `Decimal` so JSON integers stay numbers.
fn order_string_formats(module: &Module, mut union: Union) -> Union {
    fn inner<'a>(module: &'a Module, ty: &'a Ty) -> &'a Ty {
        let mut ty = behind_aliases(module, ty);
        if let Ty::Nullable(inner) = ty {
            ty = behind_aliases(module, inner);
        }
        ty
    }
    let is_str = |ty: &Ty| match inner(module, ty) {
        Ty::Atom(Atom::Str) => true,
        Ty::Constrained(base, _) => **base == Ty::Atom(Atom::Str),
        _ => false,
    };
    let is_float = |ty: &Ty| match inner(module, ty) {
        Ty::Atom(Atom::Float) => true,
        Ty::Constrained(base, _) => **base == Ty::Atom(Atom::Float),
        _ => false,
    };
    let is_format = |ty: &Ty| {
        let base = match inner(module, ty) {
            Ty::Constrained(base, _) => base.as_ref(),
            other => other,
        };
        matches!(
            base,
            Ty::Own(..)
                | Ty::Atom(
                    Atom::Date
                        | Atom::DateTime
                        | Atom::Time
                        | Atom::Uuid
                        | Atom::Url
                        | Atom::Ipv4
                        | Atom::Ipv6
                        | Atom::Base64
                        | Atom::Bytes
                        | Atom::Decimal
                )
        )
    };
    let is_decimal = |ty: &Ty| match inner(module, ty) {
        Ty::Atom(Atom::Decimal) => true,
        Ty::Constrained(base, _) => **base == Ty::Atom(Atom::Decimal),
        _ => false,
    };
    if union.members.iter().any(is_str) && union.members.iter().any(is_format) {
        union.members.sort_by_key(is_format);
    } else if union.members.iter().any(is_float) && union.members.iter().any(is_decimal) {
        union.members.sort_by_key(is_decimal);
    }
    union
}

/// For Python, `0 == False` and `1 == True`: Pydantic would read the integer 0 as `False` for
/// `float | Literal[False]`. With `int` as a member of its own and literals last it doesn't.
fn separate_numbers(module: &Module, mut union: Union) -> Union {
    // Pydantic doesn't check the type before it calls a serializer: with `Decimal` first, `True`
    // is written as `1.0` and the text `"12"` as `12.0`. As the last member it only gets numbers.
    let decimal = |ty: &Ty| match behind_aliases(module, ty) {
        Ty::Constrained(inner, _) => **inner == Ty::Atom(Atom::NumberDecimal),
        ty => *ty == Ty::Atom(Atom::NumberDecimal),
    };
    let has_decimal = union.members.iter().any(decimal);
    let literal = |ty: &Ty| match behind_aliases(module, ty) {
        Ty::Literal(values) => Some(values.iter().any(|value| !value.is_string())),
        Ty::Members(_) => Some(module.constants(ty)?.iter().any(|value| !value.is_string())),
        Ty::Atom(Atom::Bool) if has_decimal => Some(true),
        _ => None,
    };
    if !union.members.iter().any(|ty| literal(ty) == Some(true)) {
        union.members.sort_by_key(decimal);
        return union;
    }
    let mut members: Vec<Ty> = Vec::with_capacity(union.members.len() + 1);
    for member in union.members {
        let integer = match behind_aliases(module, &member) {
            Ty::Atom(Atom::Float | Atom::NumberDecimal) => Some(Ty::Atom(Atom::Int)),
            Ty::Constrained(inner, constraints)
                if matches!(**inner, Ty::Atom(Atom::Float | Atom::NumberDecimal)) =>
            {
                let mut constraints = constraints.clone();
                constraints.retain_mut(|constraint| match constraint {
                    Constraint::Number(name, number) => integer_bound(name, number),
                    _ => true,
                });
                Some(Ty::Atom(Atom::Int).constrained(constraints))
            }
            _ => None,
        };
        let integer = integer.map(|integer| integer.checked(checks_behind(module, &member)));
        members.extend(integer.filter(|integer| !members.contains(integer)));
        if !members.contains(&member) {
            members.push(member);
        }
    }
    members.sort_by_key(|ty| (decimal(ty), literal(ty).is_some()));
    union.members = members;
    union
}

/// The type that aliases without a type of their own stand for.
pub fn behind_aliases<'a>(module: &'a Module, mut ty: &'a Ty) -> &'a Ty {
    for _ in 0..=module.defs.len() {
        match ty {
            Ty::Checked(inner, _) => ty = inner,
            Ty::Named(id) => match &module.def(*id).body {
                Body::Alias(target) => ty = target,
                Body::Class(_) | Body::Enum(_) => return ty,
            },
            _ => return ty,
        }
    }
    ty
}

/// The checks that [`behind_aliases`] leaves out.
fn checks_behind<'a>(module: &'a Module, mut ty: &'a Ty) -> Vec<CheckId> {
    let mut found = Vec::new();
    for _ in 0..=module.defs.len() {
        match ty {
            Ty::Checked(inner, checks) => {
                found.extend(checks);
                ty = inner;
            }
            Ty::Named(id) => match &module.def(*id).body {
                Body::Alias(target) => ty = target,
                Body::Class(_) | Body::Enum(_) => break,
            },
            _ => break,
        }
    }
    found
}

/// Replace inline classes and enums that are the same as another one. The shortest name stays, or that of
/// a schema with a name in the document.
fn merge_classes(module: &mut Module) {
    let named: HashSet<DefId> = module.names.iter().map(|(_, id)| *id).collect();
    let mut order: Vec<DefId> = ids(module).collect();
    order.sort_by_key(|id| (!named.contains(id), module.def(*id).name.len()));
    // Classes can become the same when those in them have.
    loop {
        let mut known: HashMap<String, DefId> = HashMap::new();
        let mut instead: HashMap<DefId, DefId> = HashMap::new();
        for id in &order {
            let def = module.def(*id);
            if !matches!(def.body, Body::Alias(_)) {
                let content = format!(
                    "{:?}",
                    (&def.description, &def.extras, def.nullable, &def.body)
                );
                match known.get(&content) {
                    Some(same) if !named.contains(id) => {
                        instead.insert(*id, *same);
                    }
                    Some(_) => {}
                    None => {
                        known.insert(content, *id);
                    }
                }
            }
        }
        if instead.is_empty() {
            return;
        }
        // The others move up.
        let mut kept = 0;
        let moved = ids(module).map(|id| {
            let new = DefId(kept);
            kept += usize::from(!instead.contains_key(&id));
            new
        });
        let moved: Vec<DefId> = moved.collect();
        let target = |id: DefId| moved[instead.get(&id).unwrap_or(&id).0];
        map_types(module, |_, ty| match ty {
            Ty::Named(id) => Ty::Named(target(id)),
            ty => ty,
        });
        let mut index = 0;
        module.defs.retain(|_| {
            index += 1;
            !instead.contains_key(&DefId(index - 1))
        });
        for def in &mut module.defs {
            if let Body::Class(class) = &mut def.body {
                class.base = class.base.map(target);
            }
        }
        for (_, id) in &mut module.names {
            *id = target(*id);
        }
        let warned = module.warnings.iter_mut().flat_map(|(_, ids)| ids);
        for id in module.roots.iter_mut().flatten().chain(warned) {
            *id = target(*id);
        }
        order.retain(|id| !instead.contains_key(id));
        for id in &mut order {
            *id = moved[id.0];
        }
        // `named` ids move too: they are the first ones and none before them goes away.
    }
}

/// `type A = A | int` has no meaning; behind a list, a dict or a class it has.
fn break_alias_cycles(module: &mut Module) {
    fn direct(ty: &Ty, out: &mut Vec<DefId>) {
        match ty {
            Ty::Named(id) => out.push(*id),
            Ty::Nullable(inner) | Ty::Constrained(inner, _) | Ty::Checked(inner, _) => {
                direct(inner, out);
            }
            Ty::Union(union) => union.members.iter().for_each(|m| direct(m, out)),
            Ty::Atom(_)
            | Ty::Literal(_)
            | Ty::Members(_)
            | Ty::Own(..)
            | Ty::List(_)
            | Ty::Tuple(_)
            | Ty::Dict(_) => {}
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

pub fn warn(module: &mut Module, id: DefId, path: &str, message: &str) {
    let location = format!("{}{path}", module.def(id).name);
    let message = message.into();
    module
        .warnings
        .push((Warning { location, message }, vec![id]));
}

// ---- patterns

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    Rust,
    Python,
    Neither,
}

/// Which engine reads a pattern in its `portable` spelling.
fn engine(pattern: &str) -> Engine {
    let rust = portable(pattern, Spelling::Rust);
    if regex::Regex::new(&rust).is_ok() {
        return Engine::Rust;
    }
    let python = portable(pattern, Spelling::Python);
    // In this order: a huge look-behind takes `fancy_regex` minutes.
    if python_reads(&python) && fancy_regex::Regex::new(&for_fancy_regex(&python)).is_ok() {
        Engine::Python
    } else {
        Engine::Neither
    }
}

/// A pattern for `re.search`; `None` if Python doesn't read it like ECMA-262. `$` is the very end
/// there, and not before a line break.
pub fn python_pattern(pattern: &str) -> Option<String> {
    let python = portable(pattern, Spelling::Python);
    let reads = python_reads(&python) && fancy_regex::Regex::new(&for_fancy_regex(&python)).is_ok();
    reads.then(|| very_end(&python)).flatten()
}

/// A `portable` pattern without the flags for ASCII, which `fancy_regex` doesn't have: `é` is a
/// letter for its `\b`.
fn for_fancy_regex(pattern: &str) -> String {
    let mut pattern = pattern.to_owned();
    for (flagged, plain) in [
        (r"(?a:\b)", r"\b"),
        (r"(?a:\B)", r"\B"),
        (r"(?-u:\b)", r"\b"),
        (r"(?-u:\B)", r"\B"),
    ] {
        pattern = pattern.replace(flagged, plain);
    }
    // The very end, which is `\Z` for Python and `\z` elsewhere.
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '\\' {
            out.extend(chars.next().map(|c| if c == 'Z' { 'z' } else { c }));
        }
    }
    out
}

/// Leave out patterns no engine reads, and mark those for Python's `re`: with `python`, all of them.
fn settle_patterns(module: &mut Module, python: bool) {
    let mut engines: HashMap<String, Engine> = HashMap::new();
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
                let engine =
                    engines
                        .entry(pattern.clone())
                        .or_insert_with(|| match engine(pattern) {
                            Engine::Rust if python => {
                                let known = python_pattern(pattern).is_some();
                                if known {
                                    Engine::Python
                                } else {
                                    Engine::Neither
                                }
                            }
                            engine => engine,
                        });
                if *engine == Engine::Neither {
                    dropped.push((id, path.to_string(), pattern.clone()));
                }
            }
        });
    }
    let problem = if python {
        "no regex for Python"
    } else {
        "invalid regex"
    };
    for (id, path, pattern) in dropped {
        warn(
            module,
            id,
            &path,
            &format!("pattern {pattern:?} is not checked: {problem}"),
        );
    }
    let as_it_is = |(pattern, engine): (&String, &Engine)| {
        *engine == Engine::Rust && portable(pattern, Spelling::Rust) == **pattern
    };
    if engines.iter().all(as_it_is) {
        return;
    }
    map_types(module, |_, ty| match ty {
        Ty::Constrained(inner, constraints) => {
            let settled = constraints
                .into_iter()
                .filter_map(|constraint| match constraint {
                    Constraint::Pattern(pattern) => match engines[&pattern] {
                        Engine::Rust => {
                            let pattern = portable(&pattern, Spelling::Rust);
                            Some(Constraint::Pattern(pattern.into()))
                        }
                        Engine::Python => {
                            let pattern = portable(&pattern, Spelling::Python);
                            let pattern = very_end(&pattern).unwrap_or(pattern.into());
                            Some(Constraint::PythonPattern(pattern))
                        }
                        Engine::Neither => None,
                    },
                    other => Some(other),
                });
            inner.constrained(settled.collect())
        }
        ty => ty,
    });
}

pub fn walk_types<'a>(module: &'a Module, id: DefId, mut f: impl FnMut(&str, &'a Ty)) {
    match &module.def(id).body {
        Body::Enum(_) => {}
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

/// What the names of a class's fields must not collide with.
#[derive(Default, Clone)]
struct Family {
    /// Names in the annotations of the class and its subclasses. A field hides a type of the
    /// same name from the annotations in its class, and subclasses may define the field again.
    read: HashSet<String>,
    /// Properties of the class, its bases and its subclasses, those it keeps, and those of other
    /// members of its unions. A field with an alias is also filled by its name, so that must not be
    /// another property.
    wires: HashSet<String>,
}

/// Add the names of the enum classes that an alias leads to.
fn enums_behind(module: &Module, id: DefId, names: &mut HashSet<String>) {
    let mut open = vec![id];
    let mut seen = HashSet::new();
    while let Some(id) = open.pop() {
        let def = module.def(id);
        match &def.body {
            Body::Enum(_) => {
                names.insert(def.name.clone());
            }
            Body::Alias(ty) if seen.insert(id) => ty.walk(&mut |ty| {
                if let Ty::Named(id) | Ty::Members(id) = ty {
                    open.push(*id);
                }
            }),
            Body::Alias(_) | Body::Class(_) => {}
        }
    }
}

fn families(module: &Module, options: &Options) -> Vec<Family> {
    let mut families = vec![Family::default(); module.defs.len()];
    for id in ids(module) {
        let Some(class) = module.def(id).class() else {
            continue;
        };
        let read = options.output_format.read().iter();
        let mut read: HashSet<String> = read.copied().map(String::from).collect();
        walk_types(module, id, |_, ty| {
            let name = match ty {
                Ty::Atom(atom) => atom.root_name(),
                Ty::List(_) => "list",
                Ty::Tuple(_) => "tuple",
                Ty::Dict(_) => "dict",
                Ty::Named(id) | Ty::Members(id) => &module.def(*id).name,
                Ty::Own(index, _) => class_of_path(&module.own_types[*index]),
                Ty::Constrained(_, constraints)
                    if constraints
                        .iter()
                        .any(|c| matches!(c, Constraint::PythonPattern(_))) =>
                {
                    "re"
                }
                Ty::Literal(_)
                | Ty::Constrained(..)
                | Ty::Nullable(_)
                | Ty::Checked(..)
                | Ty::Union(_) => return,
            };
            read.insert(name.into());
            // Defaults have the members of an enum class behind an alias, too, and so do the
            // fields that tell the members of a union apart.
            if let Ty::Named(alias) = ty {
                enums_behind(module, *alias, &mut read);
            }
            if name == "dict" {
                read.insert("str".into());
            } else if matches!(ty, Ty::Atom(Atom::NumberDecimal)) {
                read.extend(["PlainSerializer".into(), "float".into()]);
            }
        });
        if matches!(class.extra, Extra::Typed(_)) {
            read.extend(["dict".into(), "str".into()]);
        }
        let mut above = Some(id);
        while let Some(ancestor) = above {
            let family = &mut families[ancestor.0];
            family.read.extend(read.iter().cloned());
            family
                .wires
                .extend(class.fields.iter().map(|field| field.wire.clone()));
            family.wires.extend(class.kept.iter().flatten().cloned());
            family.wires.extend(class.rivals.iter().cloned());
            above = module.def(ancestor).class().and_then(|class| class.base);
        }
    }
    for id in ids(module) {
        let inherited = module.lineage(id).skip(1).flat_map(|class| &class.fields);
        families[id.0]
            .wires
            .extend(inherited.map(|field| field.wire.clone()));
    }
    families
}

fn name_fields(module: &mut Module, options: &Options) {
    let families = families(module, options);
    // Bases first: an overriding field keeps the name it has there.
    let mut order: Vec<DefId> = ids(module)
        .filter(|id| module.def(*id).class().is_some())
        .collect();
    order.sort_by_key(|id| module.lineage(*id).count());
    for id in order {
        let class = module.def(id).class().expect("filtered");
        let Family { read, wires } = &families[id.0];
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
                let wanted = if field.name.is_empty() {
                    &field.wire
                } else {
                    &field.name
                };
                let pydantic = options.output_format == OutputFormat::Pydantic;
                let name = field_name(wanted, options.snake_case, |name| {
                    (pydantic && is_attribute(name))
                        || taken.contains(name)
                        || read.contains(name)
                        || (name != field.wire && wires.contains(name))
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

/// Rename what is called like a builtin and used by a class before it is defined, which happens in
/// circles: Pydantic finds the builtin then, where it would wait for any other name.
pub fn rename_builtins(module: &mut Module, order: &[DefId], base: Option<&str>) {
    if !module.defs.iter().any(|def| is_builtin(&def.name)) {
        return;
    }
    let mut defined = HashSet::new();
    let mut early = Vec::new();
    for id in order {
        // Aliases are read when a class needs them.
        if module.def(*id).class().is_some() {
            let mut seen = HashSet::new();
            let mut stack = vec![*id];
            while let Some(next) = stack.pop() {
                walk_types(module, next, |_, ty| {
                    // A class knows its own name, but aliases it uses don't.
                    if let Ty::Named(used) = ty
                        && (next, used) != (*id, id)
                        && seen.insert(*used)
                    {
                        let def = module.def(*used);
                        if !defined.contains(used) && is_builtin(&def.name) {
                            early.push(*used);
                        }
                        if def.class().is_none() {
                            stack.push(*used);
                        }
                    }
                });
            }
        }
        defined.insert(*id);
    }
    if early.is_empty() {
        return;
    }
    let mut names = TypeNames::new(base);
    for path in &module.own_types {
        names.reserve(class_of_path(path));
    }
    for def in &module.defs {
        names.reserve(&def.name);
        // A field would hide the type.
        for field in def.class().into_iter().flat_map(|class| &class.fields) {
            names.reserve(&field.name);
        }
    }
    for id in early {
        let name = &mut module.defs[id.0].name;
        if is_builtin(name) {
            *name = names.take(&format!("{name}Model"));
        }
    }
}

// ---- discriminators

fn set_discriminators(module: &mut Module) {
    map_types(module, |module, ty| match ty {
        Ty::Union(mut union) => {
            union.discriminator =
                discriminator(module, &union.members, union.declared_tag.as_deref());
            Ty::Union(union)
        }
        ty => ty,
    });
    let mut unusable = Vec::new();
    for id in ids(module) {
        walk_types(module, id, |_, ty| {
            if let Ty::Union(union) = ty
                && let (Some(tag), None) = (&union.declared_tag, &union.discriminator)
            {
                unusable.push((tag.clone(), id));
            }
        });
    }
    for (tag, id) in unusable {
        let message = "discriminator can't be used (needs a required constant string in every \
                       member): the members are tried instead";
        let warning = Warning {
            location: format!("discriminator {tag:?}"),
            message: message.into(),
        };
        module.warnings.push((warning, vec![id]));
    }
}

/// The field whose constant tells the members of a union apart: the declared one, or any that
/// does so in all of them.
pub fn discriminator(module: &Module, members: &[Ty], declared: Option<&str>) -> Option<String> {
    let classes: Vec<DefId> = members
        .iter()
        .map(|member| match member.unchecked() {
            Ty::Named(id) => module.resolve_class(*id).map(|(id, _)| id),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let tells_apart = |wire: &str| {
        let mut seen = HashSet::new();
        let mut name = None;
        for id in &classes {
            let field = module.field(*id, wire)?;
            let values = module.constants(&field.ty)?;
            // Pydantic wants to see the constants there, not a function that is called first.
            if !checks_behind(module, &field.ty).is_empty() {
                return None;
            }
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
pub enum Fit {
    No,
    Validated,
    Plain,
}

/// `kind: Literal["cat"]` → `kind: Literal["cat"] = "cat"`
fn constant_defaults(module: &mut Module) {
    let mut values = Vec::new();
    for (i, def) in module.defs.iter().enumerate() {
        for (j, field) in def
            .class()
            .into_iter()
            .flat_map(|c| c.fields.iter().enumerate())
        {
            if field.default == Default::Required
                && let Ty::Literal(options) = behind_aliases(module, &field.ty)
                && let [value] = options.as_slice()
            {
                values.push((i, j, value.clone()));
            }
        }
    }
    for (i, j, value) in values {
        if let Body::Class(class) = &mut module.defs[i].body {
            class.fields[j].default = Default::Value(value);
            let wire = class.fields[j].wire.clone();
            class.constants.push(wire);
        }
    }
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
            let default = match fit(module, &field.ty, value) {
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
pub fn fit(module: &Module, ty: &Ty, value: &Value) -> Fit {
    fit_inside(module, ty, value, 0, &mut HashMap::new())
}

/// The answers of [`fit_inside`]: many ways can lead to a definition.
type Fits = HashMap<(DefId, *const Value, usize), Fit>;

fn fit_inside(module: &Module, ty: &Ty, value: &Value, depth: usize, known: &mut Fits) -> Fit {
    if depth > 16 {
        return Fit::No;
    }
    let Ty::Named(id) = ty else {
        return fit_here(module, ty, value, depth, known);
    };
    let key = (*id, std::ptr::from_ref(value), depth);
    if let Some(fit) = known.get(&key) {
        return *fit;
    }
    let fit = fit_here(module, ty, value, depth, known);
    known.insert(key, fit);
    fit
}

fn fit_here(module: &Module, ty: &Ty, value: &Value, depth: usize, known: &mut Fits) -> Fit {
    let plain = |yes: bool| if yes { Fit::Plain } else { Fit::No };
    let mut fit = |ty: &Ty, value: &Value| fit_inside(module, ty, value, depth + 1, known);
    match ty {
        Ty::Atom(atom) => match atom {
            Atom::Any => Fit::Plain,
            Atom::None => plain(value.is_null()),
            Atom::Bool => plain(value.is_boolean()),
            Atom::Int => plain(value.is_i64() || value.is_u64()),
            Atom::Float => plain(value.is_number()),
            Atom::Str => plain(value.is_string()),
            Atom::NumberDecimal => {
                if value.is_number() {
                    Fit::Validated
                } else {
                    Fit::No
                }
            }
            Atom::Decimal if value.is_number() => Fit::Validated,
            // An invalid date or URL would make every instance fail.
            Atom::Url
            | Atom::Decimal
            | Atom::Date
            | Atom::DateTime
            | Atom::Time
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
        Ty::Members(_) => plain(module.constants(ty).is_some_and(|all| all.contains(value))),
        // Only Pydantic knows. `null` has been taken care of.
        Ty::Own(..) if value.is_null() => Fit::No,
        Ty::Own(_, Some(atom)) => fit(&Ty::Atom(*atom), value),
        Ty::Own(..) => Fit::Validated,
        Ty::Constrained(inner, constraints) => {
            let decimal = matches!(**inner, Ty::Atom(Atom::Decimal | Atom::NumberDecimal));
            if constraints.iter().all(|constraint| match constraint {
                Constraint::Number("multiple_of", step) if decimal => {
                    is_exact_multiple(value, step)
                }
                _ => satisfies(constraint, value),
            }) {
                fit(inner, value)
            } else {
                Fit::No
            }
        }
        Ty::Checked(inner, checks) => {
            if module.checks.hold(checks, value) == Some(true) {
                fit(inner, value)
            } else {
                Fit::No
            }
        }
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
            (Body::Enum(class), _) => plain(class.values.contains(value)),
            (Body::Class(_), Value::Object(map)) => {
                let fields = module.lineage(*id).flat_map(|class| &class.fields);
                let mut extra = module.lineage(*id).map(|class| &class.extra);
                let extra = extra.find(|extra| **extra != Extra::Unspecified);
                let extras_fit = map.iter().all(|(key, value)| match extra {
                    _ if module.field(*id, key).is_some() => true,
                    Some(Extra::Forbid) => false,
                    Some(Extra::Typed(ty)) => fit(ty, value) != Fit::No,
                    _ => true,
                });
                let mut fits = fields.map(|field| match map.get(&field.wire) {
                    Some(value) => fit(&field.ty, value),
                    None if field.default == Default::Required => Fit::No,
                    None => Fit::Plain,
                });
                let mut checks = module.lineage(*id).map(|class| &class.checks);
                let hold = checks.all(|checks| module.checks.hold(checks, value) == Some(true));
                if fits.any(|fit| fit == Fit::No) || !extras_fit || !hold {
                    Fit::No
                } else {
                    Fit::Validated
                }
            }
            (Body::Class(_), _) => Fit::No,
        },
    }
}

pub fn satisfies(constraint: &Constraint, value: &Value) -> bool {
    match constraint {
        Constraint::Number("multiple_of", step) => is_multiple(value, step),
        Constraint::Number(name, limit) => {
            let (Some(value), Some(limit)) = (value.as_f64(), limit.as_f64()) else {
                return true;
            };
            match *name {
                "ge" => value >= limit,
                "gt" => value > limit,
                "le" => value <= limit,
                _ => value < limit,
            }
        }
        Constraint::Length(name, limit) => {
            let length = match value {
                Value::String(text) => text.chars().count(),
                Value::Array(items) => items.len(),
                Value::Object(map) => map.len(),
                _ => return true,
            } as u64;
            if *name == "min_length" {
                length >= *limit
            } else {
                length <= *limit
            }
        }
        Constraint::Pattern(pattern) | Constraint::PythonPattern(pattern) => {
            let Some(text) = value.as_str() else {
                return true;
            };
            let pattern = for_fancy_regex(pattern);
            fancy_regex::Regex::new(&pattern).is_ok_and(|p| p.is_match(text).unwrap_or(false))
        }
    }
}

/// With a tolerance for fractions, the same as Pydantic's: 19.99 / 0.01 is no whole number.
fn is_multiple(value: &Value, step: &serde_json::Number) -> bool {
    if let (Some(value), Some(step)) = (value.as_i64(), step.as_i64()) {
        return value.checked_rem(step) == Some(0);
    }
    let (Some(value), Some(step)) = (value.as_f64(), step.as_f64()) else {
        return true;
    };
    let rest = (value % step).abs();
    let tolerance = value.abs() / 1e9;
    rest <= tolerance || (rest - step).abs() <= tolerance
}

/// Without a tolerance, as Pydantic does it for `Decimal`; `false` if in doubt.
fn is_exact_multiple(value: &Value, step: &serde_json::Number) -> bool {
    /// Digits and exponent: `1.5` is (15, -1)
    fn parts(number: &str) -> Option<(i128, i32)> {
        let (digits, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
        let fraction = digits.split_once('.').map_or("", |(_, fraction)| fraction);
        let exponent = exponent.parse::<i32>().ok()?;
        let exponent = exponent.checked_sub(i32::try_from(fraction.len()).ok()?)?;
        Some((digits.replace('.', "").parse().ok()?, exponent))
    }
    let rest = || {
        let (value, value_exponent) = parts(&value.as_number()?.to_string())?;
        let (step, step_exponent) = parts(&step.to_string())?;
        let exponent = value_exponent.min(step_exponent);
        let scaled = |digits: i128, own: i32| {
            digits.checked_mul(10_i128.checked_pow(own.abs_diff(exponent))?)
        };
        scaled(value, value_exponent)?.checked_rem(scaled(step, step_exponent)?)
    };
    rest() == Some(0)
}

/// A rough check, strict enough that Pydantic accepts what passes.
pub fn looks_valid(atom: Atom, text: &str) -> bool {
    const DATE: &str = concat!(
        r"[1-9]\d{3}-((0[13578]|1[02])-(0[1-9]|[12]\d|3[01])",
        r"|(0[469]|11)-(0[1-9]|[12]\d|30)|02-(0[1-9]|1\d|2[0-8]))",
    );
    const TIME: &str = r"([01]\d|2[0-3]):[0-5]\d:[0-5]\d(\.\d{1,6})?";
    const LABEL: &str = "[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?";
    let pattern = match atom {
        Atom::Ipv4 => return text.parse::<std::net::Ipv4Addr>().is_ok(),
        Atom::Ipv6 => return text.parse::<std::net::Ipv6Addr>().is_ok(),
        Atom::Bytes => return true,
        Atom::Url if text.to_ascii_lowercase().contains("xn--") => return false,
        // The last part of the host starts with a letter, so it is no IP address.
        Atom::Url => format!(
            r"https?://({LABEL}\.)*[A-Za-z]([A-Za-z0-9-]*[A-Za-z0-9])?(:\d{{1,4}})?(/[\x21-\x7e]*)?"
        ),
        Atom::Decimal => r"-?\d+(\.\d+)?".into(),
        Atom::Date => DATE.into(),
        Atom::Time => TIME.into(),
        Atom::DateTime => format!(r"{DATE}T{TIME}(Z|[+-]([01]\d|2[0-3]):[0-5]\d)"),
        Atom::Uuid => "[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}".into(),
        _ => return false,
    };
    let pattern = regex::Regex::new(&format!("^({pattern})$"));
    pattern.expect("a valid pattern").is_match(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines() {
        for (pattern, expected) in [
            ("^a$", Engine::Rust),
            (r"^\p{L}+$", Engine::Rust),
            ("^(?!a)b", Engine::Python),
            ("(?<=a)b", Engine::Python),
            (r"(a)\1", Engine::Python),
            (r"^(?!foo)\p{L}+$", Engine::Neither),
            ("(?<=a+)b", Engine::Neither),
            (r"^(?!foo)[\u0020-\u007e]+$", Engine::Python),
            ("(?i)(?!a)b", Engine::Python),
            ("(?U)(?!a)b", Engine::Neither),
            ("(?-i)(?!a)b", Engine::Neither),
            ("(?!a)(?-u:b)", Engine::Neither),
            ("(?(a)b|c)", Engine::Neither),
            ("(", Engine::Neither),
        ] {
            assert!(engine(pattern) == expected, "{pattern}");
        }
    }

    #[test]
    fn multiples() {
        let number = |value: f64| serde_json::Number::from_f64(value).unwrap();
        for (value, step, expected) in [
            (19.99, 0.01, true),
            (0.07, 0.01, true),
            (0.3, 0.1, true),
            (-0.3, 0.1, true),
            (2.5, 0.01, true),
            (0.0, 0.1, true),
            (19.995, 0.01, false),
            (0.35, 0.1, false),
        ] {
            let result = is_multiple(&number(value).into(), &number(step));
            assert_eq!(result, expected, "{value} {step}");
        }
        assert!(is_multiple(&10_000_000_000_i64.into(), &2.into()));
        assert!(!is_multiple(&10_000_000_001_i64.into(), &2.into()));
        assert!(!is_multiple(&1.into(), &0.into()));
    }

    #[test]
    fn multiples_of_decimals() {
        for (value, step, expected) in [
            ("19.99", "0.01", true),
            ("-2.50", "0.5", true),
            ("12", "0.1", true),
            ("0.3", "3", false),
            ("1e3", "2.5E-1", true),
            ("23573.550000000003", "0.05", false),
            ("1e300", "0.1", false),
            ("1", "0", false),
        ] {
            let result = is_exact_multiple(
                &serde_json::from_str(value).unwrap(),
                &serde_json::from_str(step).unwrap(),
            );
            assert_eq!(result, expected, "{value} {step}");
        }
        assert!(!is_exact_multiple(&"1".into(), &1.into()));
    }

    #[test]
    fn texts_pydantic_accepts() {
        for (atom, text, valid) in [
            (Atom::Date, "2024-01-31", true),
            (Atom::Date, "2024-04-31", false),
            (Atom::Date, "0000-01-01", false),
            (Atom::DateTime, "2024-01-31T10:00:00Z", true),
            (Atom::Ipv4, "192.168.1.254", true),
            (Atom::Ipv4, "01.02.03.04", false),
            (Atom::Url, "https://api.example.com/v1?x=1", true),
            (Atom::Url, "http://localhost:8080", true),
            (Atom::Url, "http://1.2.3.999", false),
        ] {
            assert_eq!(looks_valid(atom, text), valid, "{text}");
        }
    }
}
