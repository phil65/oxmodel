//! The typed representation between schemas and Python code.

use std::collections::BTreeSet;

use indexmap::IndexSet;
use serde_json::{Number, Value};

use crate::Warning;
use crate::extras::Extras;
use crate::validators::{CheckId, Checks};

/// Index of a definition in [`Module::defs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefId(pub usize);

/// A type that needs no parameters: its Python spelling and where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Atom {
    Any,
    None,
    Bool,
    Int,
    Float,
    Str,
    Bytes,
    Base64,
    Decimal,
    /// `type: number, format: decimal`: `Decimal` in Python, written back as a JSON number.
    NumberDecimal,
    Date,
    DateTime,
    Time,
    Uuid,
    Url,
    Ipv4,
    Ipv6,
}

impl Atom {
    /// How annotations spell the type.
    pub fn python(self) -> &'static str {
        match self {
            Self::Any => "Any",
            Self::None => "None",
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::Str => "str",
            Self::Bytes => "bytes",
            Self::Base64 => "Base64Bytes",
            Self::Decimal | Self::NumberDecimal => "Decimal",
            Self::Date => "dt.date",
            Self::DateTime => "AwareDatetime",
            Self::Time => "dt.time",
            Self::Uuid => "UUID",
            Self::Url => "AnyUrl",
            Self::Ipv4 => "IPv4Address",
            Self::Ipv6 => "IPv6Address",
        }
    }

    /// The name an annotation with this type looks up.
    pub fn root_name(self) -> &'static str {
        self.python()
            .split('.')
            .next()
            .expect("split yields one item")
    }
}

/// A keyword argument of `Field` that restricts a type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Constraint {
    Number(&'static str, Number),
    Length(&'static str, u64),
    Pattern(String),
    /// A pattern for Python's `re` (look-around, backreferences).
    PythonPattern(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    Atom(Atom),
    /// Strings, integers and booleans only.
    Literal(Vec<Value>),
    List(Box<Ty>),
    /// Fixed items (`prefixItems`).
    Tuple(Vec<Ty>),
    Dict(Box<Ty>),
    Named(DefId),
    /// A `Literal` of all members of an enum class, set by `finalize`.
    Members(DefId),
    /// A type of the options, an index of [`Module::own_types`], and what it stands for if that is
    /// a known format.
    Own(usize, Option<Atom>),
    Constrained(Box<Ty>, Vec<Constraint>),
    Nullable(Box<Ty>),
    Union(Union),
    /// With keywords the type itself doesn't express (option `validators`).
    Checked(Box<Ty>, Vec<CheckId>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Union {
    pub members: Vec<Ty>,
    /// Name of the tag property the document gives.
    pub declared_tag: Option<String>,
    /// Python name of the field that tells the members apart, set by `finalize`.
    pub discriminator: Option<String>,
}

impl Ty {
    pub const ANY: Self = Self::Atom(Atom::Any);

    pub fn nullable(self) -> Self {
        match self {
            Self::Atom(Atom::Any | Atom::None) | Self::Nullable(_) => self,
            other => Self::Nullable(Box::new(other)),
        }
    }

    pub fn list(self) -> Self {
        Self::List(Box::new(self))
    }

    pub fn dict(self) -> Self {
        Self::Dict(Box::new(self))
    }

    pub fn constrained(self, constraints: Vec<Constraint>) -> Self {
        if constraints.is_empty() {
            self
        } else {
            Self::Constrained(Box::new(self), constraints)
        }
    }

    /// Add checks, inside of `Nullable`: they have to hold for `null` then.
    pub fn checked(self, checks: Vec<CheckId>) -> Self {
        if checks.is_empty() {
            return self;
        }
        match self {
            Self::Nullable(inner) => inner.checked(checks).nullable(),
            Self::Checked(inner, mut known) => {
                known.extend(checks);
                let mut seen = IndexSet::new();
                known.retain(|check| seen.insert(*check));
                Self::Checked(inner, known)
            }
            other => Self::Checked(Box::new(other), checks),
        }
    }

    /// The union of some types: flat, without duplicates, and with `None` outside.
    pub fn union(types: Vec<Self>, tag: Option<String>) -> Self {
        let mut members: IndexSet<Self> = IndexSet::new();
        // One `Literal` for all values, at the place of the first.
        let mut literal: Option<(usize, IndexSet<Value>)> = None;
        let mut null = false;
        let mut add = |ty: Self| match ty {
            Self::Literal(new) => {
                let (_, values) = literal.get_or_insert_with(|| (members.len(), IndexSet::new()));
                values.extend(new);
            }
            ty => {
                members.insert(ty);
            }
        };
        for ty in types {
            let ty = match ty {
                Self::Atom(Atom::None) => {
                    null = true;
                    continue;
                }
                Self::Atom(Atom::Any) => return Self::ANY,
                // The checks are part of those for the union, see `Checker::has_no_type`.
                ty if ty.is_checked_any() => return Self::ANY,
                Self::Nullable(inner) => {
                    null = true;
                    *inner
                }
                other => other,
            };
            match ty {
                Self::Union(inner) if inner.declared_tag.is_none() => {
                    inner.members.into_iter().for_each(&mut add);
                }
                other => add(other),
            }
        }
        let mut members: Vec<Self> = members.into_iter().collect();
        if let Some((place, values)) = literal {
            members.insert(place, Self::Literal(values.into_iter().collect()));
        }
        let ty = match members.len() {
            0 => return Self::Atom(if null { Atom::None } else { Atom::Any }),
            1 => members.remove(0),
            _ => Self::Union(Union {
                members,
                declared_tag: tag,
                discriminator: None,
            }),
        };
        if null { ty.nullable() } else { ty }
    }

    /// Any value that satisfies some checks, or `null`.
    fn is_checked_any(&self) -> bool {
        match self {
            Self::Nullable(inner) => inner.is_checked_any(),
            Self::Checked(inner, _) => **inner == Self::ANY,
            _ => false,
        }
    }

    /// The type without its checks.
    pub fn unchecked(&self) -> &Self {
        match self {
            Self::Checked(inner, _) => inner,
            other => other,
        }
    }

    pub fn named(&self) -> Option<DefId> {
        match self {
            Self::Named(id) => Some(*id),
            _ => None,
        }
    }

    /// Call `f` for this type and every type in it, outside in.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Self)) {
        f(self);
        match self {
            Self::Atom(_)
            | Self::Literal(_)
            | Self::Named(_)
            | Self::Members(_)
            | Self::Own(..) => {}
            Self::List(inner)
            | Self::Dict(inner)
            | Self::Constrained(inner, _)
            | Self::Checked(inner, _)
            | Self::Nullable(inner) => inner.walk(f),
            Self::Tuple(items) => items.iter().for_each(|item| item.walk(f)),
            Self::Union(union) => union.members.iter().for_each(|member| member.walk(f)),
        }
    }

    /// Rebuild the type inside out.
    pub fn map(self, f: &mut impl FnMut(Self) -> Self) -> Self {
        let mapped = match self {
            Self::Atom(_)
            | Self::Literal(_)
            | Self::Named(_)
            | Self::Members(_)
            | Self::Own(..) => self,
            Self::List(inner) => Self::List(Box::new(inner.map(f))),
            Self::Dict(inner) => Self::Dict(Box::new(inner.map(f))),
            Self::Constrained(inner, c) => Self::Constrained(Box::new(inner.map(f)), c),
            // They may not hold for `null`, if that is new.
            Self::Checked(inner, checks) => match inner.map(f) {
                inner @ Self::Nullable(_) => Self::Checked(Box::new(inner), checks),
                inner => inner.checked(checks),
            },
            Self::Nullable(inner) => inner.map(f).nullable(),
            Self::Tuple(items) => Self::Tuple(items.into_iter().map(|t| t.map(f)).collect()),
            Self::Union(union) => {
                let members = union.members.into_iter().map(|t| t.map(f)).collect();
                Self::union(members, union.declared_tag)
            }
        };
        f(mapped)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Extra {
    /// Nothing said: Pydantic's default (ignored).
    Unspecified,
    Allow,
    Forbid,
    Typed(Ty),
}

/// What a field's right-hand side says about its default.
#[derive(Debug, Clone, PartialEq)]
pub enum Default {
    /// The field must be given.
    Required,
    /// The field may be missing; `None` then.
    Missing,
    /// A value of the annotated type.
    Value(Value),
    /// JSON that Pydantic has to turn into the annotated type.
    Validated(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The property in the document.
    pub wire: String,
    /// The attribute, set by `finalize`; before that, what it is called at best, or empty.
    pub name: String,
    pub ty: Ty,
    pub default: Default,
    pub description: Option<String>,
    pub deprecated: bool,
    pub extras: Extras,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    pub base: Option<DefId>,
    pub fields: Vec<Field>,
    pub extra: Extra,
    /// Properties of other members of an `anyOf` that a value may have too: the class keeps what
    /// it doesn't know, even if its schema says nothing about it. See `overlap`.
    pub kept: Option<BTreeSet<String>>,
    /// Fields that only their alias may fill: in a union with a member that has any properties,
    /// one called like the field is another property. See `overlap`.
    pub only_aliases: BTreeSet<String>,
    /// Properties of other members of a union: no field with an alias may be called like one, or
    /// a value for the other member would fill it. See `overlap`.
    pub rivals: BTreeSet<String>,
    /// The property that tells it apart in unions and its value, if that is no field: only for
    /// msgspec, see `targets`.
    pub tag: Option<Box<(String, String)>>,
    /// Keywords for its properties as a whole; subclasses inherit them.
    pub checks: Vec<CheckId>,
    /// Required properties with a default, see [`crate::Options::constant_defaults`].
    pub constants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumClass {
    pub values: Vec<Value>,
    /// The members, one for each value.
    pub names: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Body {
    Class(Class),
    Enum(EnumClass),
    Alias(Ty),
}

#[derive(Debug, Clone)]
pub struct Def {
    pub name: String,
    pub description: Option<String>,
    pub extras: Extras,
    /// The schema of a class also allows `null`: every use of the class does.
    pub nullable: bool,
    /// It has an own type instead: the alias for it is not written.
    pub replaced: bool,
    pub body: Body,
}

impl Def {
    /// The types in it: of an alias, or of the fields of a class in their order and then of its
    /// other properties.
    pub fn types(&self) -> Vec<&Ty> {
        match &self.body {
            Body::Enum(_) => Vec::new(),
            Body::Alias(ty) => vec![ty],
            Body::Class(class) => {
                let extra = match &class.extra {
                    Extra::Typed(ty) => Some(ty),
                    _ => None,
                };
                class
                    .fields
                    .iter()
                    .map(|field| &field.ty)
                    .chain(extra)
                    .collect()
            }
        }
    }

    /// The same types in the same order.
    pub fn types_mut(&mut self) -> Vec<&mut Ty> {
        match &mut self.body {
            Body::Enum(_) => Vec::new(),
            Body::Alias(ty) => vec![ty],
            Body::Class(class) => {
                let extra = match &mut class.extra {
                    Extra::Typed(ty) => Some(ty),
                    _ => None,
                };
                let fields = class.fields.iter_mut().map(|field| &mut field.ty);
                fields.chain(extra).collect()
            }
        }
    }

    pub fn class(&self) -> Option<&Class> {
        match &self.body {
            Body::Class(class) => Some(class),
            Body::Enum(_) | Body::Alias(_) => None,
        }
    }
}

pub struct Module {
    pub defs: Vec<Def>,
    /// Dotted paths of the types that are imported because of the options.
    pub own_types: Vec<String>,
    /// The schemas that have a name in the document.
    pub names: Vec<(String, DefId)>,
    /// What is wanted with all that it uses; `None`: everything.
    pub roots: Option<Vec<DefId>>,
    /// With the definitions they are about; none: the document as a whole.
    pub warnings: Vec<(Warning, Vec<DefId>)>,
    /// The members of each `anyOf`, until `overlap` has looked at them.
    pub any_of: Vec<Vec<Ty>>,
    pub one_of: Vec<Vec<Ty>>,
    pub checks: Checks,
}

impl Module {
    pub fn def(&self, id: DefId) -> &Def {
        &self.defs[id.0]
    }

    /// The class an id stands for, through aliases.
    pub fn resolve_class(&self, mut id: DefId) -> Option<(DefId, &Class)> {
        for _ in 0..=self.defs.len() {
            match &self.def(id).body {
                Body::Class(class) => return Some((id, class)),
                Body::Alias(ty) => id = ty.unchecked().named()?,
                Body::Enum(_) => return None,
            }
        }
        None
    }

    /// A class and its bases, the class first.
    pub fn lineage(&self, id: DefId) -> impl Iterator<Item = &Class> {
        let mut next = Some(id);
        std::iter::from_fn(move || {
            let class = self.def(next?).class()?;
            next = class.base;
            Some(class)
        })
    }

    /// The field for a property, inherited ones included.
    pub fn field(&self, id: DefId, wire: &str) -> Option<&Field> {
        self.lineage(id)
            .find_map(|class| class.fields.iter().find(|f| f.wire == wire))
    }
}
