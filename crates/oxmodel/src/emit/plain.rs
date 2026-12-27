//! Classes that are no Pydantic models: `TypedDict`s, dataclasses and msgspec's `Struct`s.

use std::collections::HashSet;

use serde_json::Value;

use super::Emitter;
use crate::finalize::{Fit, fit};
use crate::ir::{Atom, Body, Class, Def, Default, Extra, Field, Module, Ty};
use crate::layout::Expr;
use crate::names::{is_identifier, is_keyword};
use crate::{OutputFormat, python};

impl Emitter<'_> {
    pub(super) fn typed_dict(&mut self, def: &Def, class: &Class) {
        self.import("typing", "TypedDict");
        let fields = class.fields.iter().map(|field| {
            let ty = self.ty(&field.ty);
            let ty = if field.default == Default::Required {
                ty
            } else {
                self.import("typing", "NotRequired");
                Expr::subscript("NotRequired", vec![ty])
            };
            (field, ty)
        });
        let fields: Vec<(&Field, Expr)> = fields.collect();
        // The names that the annotations read: a key in the class body would hide them.
        let types: Vec<String> = fields.iter().map(|(_, ty)| ty.to_text()).collect();
        let words = types
            .iter()
            .flat_map(|text| text.split(|c: char| !(c.is_alphanumeric() || c == '_')));
        let read: HashSet<&str> = words.collect();
        let is_name = |field: &Field| {
            let name = &*field.wire;
            // Python changes `__name` in a class.
            is_identifier(name)
                && name.is_ascii()
                && !is_keyword(name)
                && !name.starts_with("__")
                && !read.contains(name)
        };
        if fields.iter().all(|(field, _)| is_name(field)) {
            self.header(&def.name, "TypedDict");
            self.docstring(def, fields.is_empty());
            for (field, ty) in &fields {
                self.out
                    .assignment(4, &format!("{}: ", field.wire), ty, None);
                self.attribute_docstring(field);
            }
            return;
        }
        let items = fields.iter().zip(&types).map(|((field, _), ty)| {
            let key = format!("{}: ", python::string(&field.wire));
            Expr::prefixed(key, Expr::atom(python::string(ty)))
        });
        let args = vec![
            Expr::atom(python::string(&def.name)),
            Expr::dict(items.collect()),
        ];
        let call = Expr::call("TypedDict", args);
        self.out
            .assignment(0, "", &Expr::atom(&def.name), Some(&call));
        if let Some(description) = &def.description {
            self.out.line(0, &python::docstring(description, 0));
        }
    }

    pub(super) fn dataclass(&mut self, def: &Def, class: &Class) {
        self.import("dataclasses", "dataclass");
        self.out.line(0, "@dataclass(kw_only=True, slots=True)");
        match class.base {
            Some(base) => {
                let base = self.name(base);
                self.header(&def.name, base);
            }
            None => self.out.line(0, &format!("class {}:", def.name)),
        }
        self.docstring(def, class.fields.is_empty());
        for field in &class.fields {
            let (ty, default) = match &field.default {
                Default::Missing => (field.ty.clone().nullable(), Some(Expr::atom("None"))),
                default => (field.ty.clone(), self.value(&field.ty, default)),
            };
            let mut args = Vec::new();
            let simple = default.as_ref().is_none_or(|default| !is_mutable(default));
            if field.name != field.wire {
                let name = Expr::prefixed("\"alias\": ", Expr::atom(python::string(&field.wire)));
                args.push(Expr::prefixed("metadata=", Expr::dict(vec![name])));
            }
            let value = if args.is_empty() && simple {
                default
            } else {
                self.import("dataclasses", "field");
                args.splice(0..0, default.map(default_argument));
                Some(Expr::call("field", args))
            };
            let ty = self.ty(&ty);
            self.out
                .assignment(4, &format!("{}: ", field.name), &ty, value.as_ref());
            self.attribute_docstring(field);
        }
    }

    pub(super) fn structure(&mut self, def: &Def, class: &Class) {
        self.packages.insert("msgspec");
        let mut head = vec![Expr::atom("msgspec.Struct"), Expr::atom("kw_only=True")];
        if class.extra == Extra::Forbid {
            head.push(Expr::atom("forbid_unknown_fields=True"));
        }
        if let Some((field, value)) = class.tag.as_deref() {
            head.push(Expr::atom(format!("tag_field={}", python::string(field))));
            head.push(Expr::atom(format!("tag={}", python::string(value))));
        }
        let head = Expr::call(&format!("class {}", def.name), head);
        self.out.statement(&head, ":");
        self.docstring(def, class.fields.is_empty());
        for field in &class.fields {
            let mut ty = self.ty(&field.ty);
            let default = match &field.default {
                Default::Missing => {
                    let unset = Expr::atom("msgspec.UnsetType");
                    ty = match ty {
                        // Anything, and so that it is not there.
                        Expr::Atom(name) if name == "Any" => Expr::Atom(name),
                        Expr::Union(mut members) => {
                            members.push(unset);
                            Expr::Union(members)
                        }
                        ty => Expr::Union(vec![ty, unset]),
                    };
                    Some(Expr::atom("msgspec.UNSET"))
                }
                default => self.value(&field.ty, default),
            };
            let simple = default.as_ref().is_none_or(|default| !is_mutable(default));
            let value = if simple && field.name == field.wire {
                default
            } else {
                let mut args: Vec<Expr> = default.map(default_argument).into_iter().collect();
                if field.name != field.wire {
                    args.push(Expr::atom(format!("name={}", python::string(&field.wire))));
                }
                Some(Expr::call("msgspec.field", args))
            };
            self.out
                .assignment(4, &format!("{}: ", field.name), &ty, value.as_ref());
            self.attribute_docstring(field);
        }
    }

    fn value(&self, ty: &Ty, default: &Default) -> Option<Expr> {
        match default {
            Default::Required | Default::Missing => None,
            Default::Value(value) | Default::Validated(value) => construct(self.module, ty, value),
        }
    }

    /// That of a class, or `pass` if there would be nothing in it.
    fn docstring(&mut self, def: &Def, empty: bool) {
        match &def.description {
            Some(description) => {
                self.out.line(4, &python::docstring(description, 4));
                if !empty {
                    self.out.out.push('\n');
                }
            }
            None if empty => self.out.line(4, "pass"),
            None => {}
        }
    }

    /// Editors show the text after a field.
    fn attribute_docstring(&mut self, field: &Field) {
        let deprecated = field.deprecated.then(|| String::from("Deprecated."));
        let parts = deprecated.into_iter().chain(field.description.clone());
        let text = parts.collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            self.out.line(4, &python::docstring(&text, 4));
        }
    }
}

fn is_mutable(value: &Expr) -> bool {
    match value {
        Expr::Group { open, .. } => !IMMUTABLE.contains(&&**open),
        _ => false,
    }
}

/// The calls that [`construct`] writes for values that never change.
const IMMUTABLE: [&str; 7] = [
    "dt.date.fromisoformat(",
    "dt.datetime.fromisoformat(",
    "dt.time.fromisoformat(",
    "UUID(",
    "Decimal(",
    "IPv4Address(",
    "IPv6Address(",
];

fn default_argument(value: Expr) -> Expr {
    if !is_mutable(&value) {
        return Expr::prefixed("default=", value);
    }
    match &value {
        Expr::Group { open, items, .. } if items.is_empty() && open == "[" => {
            Expr::atom("default_factory=list")
        }
        Expr::Group { open, items, .. } if items.is_empty() && open == "{" => {
            Expr::atom("default_factory=dict")
        }
        _ => Expr::prefixed("default_factory=lambda: ", value),
    }
}

/// A value from the document as an expression that makes one of the type; `None` if there is none.
pub fn construct(module: &Module, ty: &Ty, value: &Value) -> Option<Expr> {
    let text = |function: &str| {
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            _ => return None,
        };
        // Exactly the calls that `IMMUTABLE` has.
        Some(Expr::call(
            function,
            vec![Expr::atom(python::string(&text))],
        ))
    };
    match (ty, value) {
        (Ty::Nullable(_) | Ty::Atom(Atom::None), Value::Null) => Some(Expr::atom("None")),
        (Ty::Nullable(inner) | Ty::Constrained(inner, _) | Ty::Checked(inner, _), _) => {
            construct(module, inner, value)
        }
        (Ty::Atom(atom), _) => match atom {
            Atom::Date => text("dt.date.fromisoformat"),
            Atom::DateTime => text("dt.datetime.fromisoformat"),
            Atom::Time => text("dt.time.fromisoformat"),
            Atom::Uuid => text("UUID"),
            Atom::Decimal | Atom::NumberDecimal => text("Decimal"),
            Atom::Ipv4 => text("IPv4Address"),
            Atom::Ipv6 => text("IPv6Address"),
            Atom::Bytes => {
                let text = value.as_str().filter(|text| text.is_ascii())?;
                Some(Expr::atom(format!("b{}", python::string(text))))
            }
            Atom::Base64 => None,
            _ => Some(python::value(value)),
        },
        (Ty::Literal(_), _) => Some(python::value(value)),
        (Ty::Members(id) | Ty::Named(id), _) => match (&module.def(*id).body, value) {
            (Body::Alias(ty), _) => construct(module, ty, value),
            (Body::Enum(class), _) => {
                let member = class.member(value)?;
                Some(Expr::atom(format!("{}.{member}", module.def(*id).name)))
            }
            (Body::Class(_), Value::Object(map)) => {
                let mut args = Vec::new();
                for (key, value) in map {
                    let tag = module.def(*id).class()?.tag.as_deref();
                    if tag.is_some_and(|(wire, _)| wire == key) {
                        continue;
                    }
                    let field = module.field(*id, key)?;
                    let value = construct(module, &field.ty, value)?;
                    args.push(Expr::prefixed(format!("{}=", field.name), value));
                }
                Some(Expr::call(&module.def(*id).name, args))
            }
            (Body::Class(_), _) => None,
        },
        (Ty::List(inner), Value::Array(items)) => {
            let items = items.iter().map(|item| construct(module, inner, item));
            Some(Expr::list(items.collect::<Option<_>>()?))
        }
        (Ty::Dict(inner), Value::Object(map)) => {
            let items = map.iter().map(|(key, item)| {
                let key = format!("{}: ", python::string(key));
                Some(Expr::prefixed(key, construct(module, inner, item)?))
            });
            Some(Expr::dict(items.collect::<Option<_>>()?))
        }
        (Ty::Union(union), _) => {
            // The property with the tag is no field any more, which `fit` would look for.
            let tagged = union.members.iter().find(|ty| {
                let class = ty.named().and_then(|id| module.resolve_class(id));
                let tag = class.and_then(|(_, class)| class.tag.as_deref());
                tag.is_some_and(|(wire, tag)| value.get(wire).is_some_and(|value| value == tag))
            });
            if let Some(ty) = tagged {
                return construct(module, ty, value);
            }
            let fits = union.members.iter().map(|ty| (fit(module, ty, value), ty));
            // The first of the best ones.
            let best = fits.rev().max_by_key(|(fit, _)| *fit);
            let (_, ty) = best.filter(|(fit, _)| *fit != Fit::No)?;
            construct(module, ty, value)
        }
        // Only what is made from it knows.
        (Ty::Own(..) | Ty::List(_) | Ty::Dict(_) | Ty::Tuple(_), _) => None,
    }
}

/// `dt.datetime` for a time with an offset.
pub fn date_time(format: OutputFormat) -> Expr {
    let name = Expr::atom("dt.datetime");
    if format == OutputFormat::Msgspec {
        let meta = Expr::call("msgspec.Meta", vec![Expr::atom("tz=True")]);
        Expr::subscript("Annotated", vec![name, meta])
    } else {
        name
    }
}
