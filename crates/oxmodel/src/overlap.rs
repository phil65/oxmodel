//! Values that match several members of an `anyOf`.
//!
//! Pydantic picks one member of a union: the class with the most fields that are set. If another
//! member has a property that this one doesn't, the class has to keep what it doesn't know.
//! Members that no value matches together (another constant, another type) need nothing.
//!
//! If a member has any properties, one of them may be called like a field of another member is in
//! Python: that member must not take it for the field. Nor may it do so with a property that another
//! member has: such a field gets another name.

use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::Value;

use crate::Warning;
use crate::ir::{Atom, Body, DefId, Default, Extra, Field, Module, Ty};

/// The work for all unions together, in types that are looked at. Large specifications take about
/// 100,000.
const MAX_WORK: usize = 3_000_000;

/// Let the classes keep unknown properties that would lose a part of some values otherwise.
pub fn keep_properties(module: &mut Module) {
    let any_of = std::mem::take(&mut module.any_of);
    let one_of = std::mem::take(&mut module.one_of);
    let mut overlaps = Overlaps {
        module,
        meeting: HashMap::new(),
        compared: HashSet::new(),
        waiting: Vec::new(),
        lossy: HashMap::new(),
        only_aliases: HashMap::new(),
        rivals: HashMap::new(),
        exclusive: false,
        left: MAX_WORK,
    };
    overlaps.compare_all(&any_of);
    let lossy = std::mem::take(&mut overlaps.lossy);
    // A value matches one member of a `oneOf`, and loses nothing if that is taken.
    overlaps.exclusive = true;
    overlaps.compared.clear();
    overlaps.compare_all(&one_of);
    let gave_up = overlaps.left == 0;
    let only_aliases = overlaps.only_aliases;
    let rivals = overlaps.rivals.into_iter();
    let rivals: Vec<(DefId, BTreeSet<String>)> = rivals
        .map(|(id, wires)| (id, wires.into_iter().map(String::from).collect()))
        .collect();
    for (id, properties) in lossy {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.kept = Some(properties);
        }
    }
    for (id, fields) in only_aliases {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.only_aliases = fields;
        }
    }
    for (id, properties) in rivals {
        if let Body::Class(class) = &mut module.defs[id.0].body {
            class.rivals = properties;
        }
    }
    if gave_up {
        let message = "too many unions to compare: classes may lose properties that only another \
                       member of the union has";
        let warning = Warning {
            location: "#".into(),
            message: message.into(),
        };
        module.warnings.push((warning, Vec::new()));
    }
}

struct Overlaps<'a> {
    module: &'a Module,
    /// Whether a value can match both types; `true` while that is being found out.
    meeting: HashMap<(Place, Place), bool>,
    compared: HashSet<(Place, Place, bool)>,
    /// Types to compare, without aliases.
    waiting: Vec<(&'a Ty, &'a Ty, bool)>,
    /// With the properties of the other members.
    lossy: HashMap<DefId, BTreeSet<String>>,
    /// The classes that meet a member with any properties, and their fields.
    only_aliases: HashMap<DefId, BTreeSet<String>>,
    /// The properties of the members that each class meets, even if by the names in Python only.
    rivals: HashMap<DefId, HashSet<&'a str>>,
    /// Whether the unions are `oneOf`s.
    exclusive: bool,
    /// What is left of [`MAX_WORK`]; 0 if that wasn't enough.
    left: usize,
}

/// What tells types apart that can lead back to themselves.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Place {
    Class(DefId),
    Other(*const Ty),
}

fn places(a: &Ty, b: &Ty) -> (Place, Place) {
    let place = |ty: &Ty| match ty {
        Ty::Named(id) => Place::Class(*id),
        ty => Place::Other(ty),
    };
    let (a, b) = (place(a), place(b));
    (a.min(b), a.max(b))
}

/// What a class, a `dict` or `Any` knows of an object.
struct Object<'a> {
    class: Option<DefId>,
    fields: IndexMap<&'a str, &'a Field>,
    others: Others<'a>,
}

/// What happens to properties that are no fields.
#[derive(Clone, Copy, PartialEq)]
enum Others<'a> {
    Ignored,
    Forbidden,
    Kept(Option<&'a Ty>),
}

impl Object<'_> {
    /// Whether an object that matches both can have fields only `self` knows.
    fn has_more_than(&self, other: &Self) -> bool {
        other.others != Others::Forbidden
            && self.fields.keys().any(|k| !other.fields.contains_key(k))
    }
}

impl<'a> Overlaps<'a> {
    fn compare_all(&mut self, unions: &'a [Vec<Ty>]) {
        for members in unions {
            for (i, a) in members.iter().enumerate() {
                let others = members[i + 1..].iter();
                others.for_each(|b| self.compare(a, b, false));
            }
            while let Some((a, b, inside)) = self.waiting.pop() {
                self.compare_members(a, b, inside);
            }
        }
    }

    fn object(&mut self, ty: &'a Ty) -> Option<Object<'a>> {
        match ty {
            Ty::Named(id) if self.module.def(*id).class().is_some() => {
                let mut fields = IndexMap::new();
                for field in self.module.lineage(*id).flat_map(|class| &class.fields) {
                    fields.entry(field.wire.as_str()).or_insert(field);
                }
                self.left = self.left.saturating_sub(fields.len());
                let mut extras = self.module.lineage(*id).map(|class| &class.extra);
                let others = match extras.find(|extra| **extra != Extra::Unspecified) {
                    None | Some(Extra::Unspecified) => Others::Ignored,
                    Some(Extra::Forbid) => Others::Forbidden,
                    Some(Extra::Allow) => Others::Kept(None),
                    Some(Extra::Typed(ty)) => Others::Kept(Some(ty)),
                };
                Some(Object {
                    class: Some(*id),
                    fields,
                    others,
                })
            }
            Ty::Dict(value) => Some(Object {
                class: None,
                fields: IndexMap::new(),
                others: Others::Kept(Some(value)),
            }),
            Ty::Atom(Atom::Any) => Some(Object {
                class: None,
                fields: IndexMap::new(),
                others: Others::Kept(Some(ty)),
            }),
            _ => None,
        }
    }

    /// The members of a type, without aliases and constraints.
    fn alternatives(&mut self, ty: &'a Ty) -> Vec<&'a Ty> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            self.left = self.left.saturating_sub(1);
            match ty {
                Ty::Named(id) => match &self.module.def(*id).body {
                    Body::Class(_) | Body::Enum(_) => out.push(ty),
                    Body::Alias(target) if seen.insert(id) => stack.push(target),
                    Body::Alias(_) => {}
                },
                Ty::Nullable(inner) => {
                    out.push(&Ty::Atom(Atom::None));
                    stack.push(inner);
                }
                Ty::Constrained(inner, _) | Ty::Checked(inner, _) => stack.push(inner),
                Ty::Union(union) => stack.extend(&union.members),
                _ => out.push(ty),
            }
        }
        out
    }

    /// Whether a value can match both types; `true` if in doubt.
    fn meet(&mut self, a: &'a Ty, b: &'a Ty) -> bool {
        let others = self.alternatives(b);
        self.alternatives(a)
            .iter()
            .any(|a| others.iter().any(|b| self.members_meet(a, b)))
    }

    fn members_meet(&mut self, a: &'a Ty, b: &'a Ty) -> bool {
        self.left = self.left.saturating_sub(1);
        if self.left == 0 {
            return true;
        }
        let anything = |ty: &Ty| matches!(ty, Ty::Atom(Atom::Any) | Ty::Own(_, None));
        if anything(a) || anything(b) {
            return true;
        }
        match (self.module.constants(a), self.module.constants(b)) {
            (Some(a), Some(b)) => return a.iter().any(|value| b.contains(value)),
            (Some(values), None) => return values.iter().any(|value| kind_of(value) == kind(b)),
            (None, Some(values)) => return values.iter().any(|value| kind_of(value) == kind(a)),
            (None, None) => {}
        }
        match (a, b) {
            _ if kind(a) == Kind::Object && kind(b) == Kind::Object => {
                let key = places(a, b);
                if let Some(known) = self.meeting.get(&key) {
                    return *known;
                }
                self.meeting.insert(key, true);
                let meet = self.objects_meet(a, b);
                self.meeting.insert(key, meet);
                meet
            }
            _ => kind(a) == kind(b),
        }
    }

    fn objects_meet(&mut self, a: &'a Ty, b: &'a Ty) -> bool {
        let (Some(a), Some(b)) = (self.object(a), self.object(b)) else {
            return true;
        };
        let required = |field: &Field| field.default == Default::Required;
        for (own, other) in [(&a, &b), (&b, &a)] {
            for (wire, field) in &own.fields {
                let meet = match (other.fields.get(wire), other.others) {
                    (Some(same), _) => {
                        !(required(field) || required(same)) || self.meet(&field.ty, &same.ty)
                    }
                    (None, Others::Forbidden) => !required(field),
                    (None, Others::Kept(Some(ty))) => !required(field) || self.meet(&field.ty, ty),
                    (None, _) => true,
                };
                if !meet {
                    return false;
                }
            }
        }
        true
    }

    /// Whether a property that both require has other values in each: then it doesn't matter what
    /// the other ones are called.
    fn told_apart(&mut self, a: &Object<'a>, b: &Object<'a>) -> bool {
        let required = |field: &Field| field.default == Default::Required;
        a.fields.iter().any(|(wire, field)| {
            let same = b.fields.get(wire).filter(|same| required(same));
            required(field) && same.is_some_and(|same| !self.meet(&field.ty, &same.ty))
        })
    }

    /// Note what one class must not take for its fields, as it is a property of the other type.
    fn keep_names_apart(&mut self, own: &Object<'a>, other: &Object<'a>, meet: bool) {
        let Some(id) = own.class else {
            return;
        };
        self.left = self.left.saturating_sub(other.fields.len());
        self.rivals
            .entry(id)
            .or_default()
            .extend(other.fields.keys());
        if !matches!(other.others, Others::Kept(_)) {
            return;
        }
        // If a value has to match one of them only, it is taken for the wrong one just because of
        // a name if this one needs the field, or allows no other property.
        let any = (meet && !self.exclusive) || own.others == Others::Forbidden;
        let fields = own.fields.iter();
        let fields = fields.filter(|(_, field)| any || field.default == Default::Required);
        let wires = fields.map(|(wire, _)| (*wire).to_string());
        self.only_aliases.entry(id).or_default().extend(wires);
    }

    /// Find the classes in two types that lose something of a value that matches both. If they
    /// are `inside` of the members of a union, other things may decide which one is taken.
    fn compare(&mut self, a: &'a Ty, b: &'a Ty, inside: bool) {
        if self.left == 0 || same(a, b) {
            return;
        }
        let others = self.alternatives(b);
        for a in self.alternatives(a) {
            self.left = self.left.saturating_sub(others.len());
            if self.left == 0 {
                return;
            }
            for b in &others {
                let (x, y) = places(a, b);
                if x != y && self.compared.insert((x, y, inside)) {
                    self.waiting.push((a, b, inside));
                }
            }
        }
    }

    fn compare_members(&mut self, a: &'a Ty, b: &'a Ty, inside: bool) {
        if let (Some(first), Some(second)) = (items(a), items(b)) {
            for a in first {
                second.iter().for_each(|b| self.compare(a, b, true));
            }
            return;
        }
        let (Some(first), Some(second)) = (self.object(a), self.object(b)) else {
            return;
        };
        let meet = self.members_meet(a, b);
        if !self.told_apart(&first, &second) {
            self.keep_names_apart(&first, &second, meet);
            self.keep_names_apart(&second, &first, meet);
        }
        if !meet {
            return;
        }
        // A class with all fields of the other one has more that are set, and is taken, unless
        // it is what is in the fields that counts.
        let unclear = inside
            || first.fields.iter().any(|(wire, field)| {
                let same = second.fields.get(wire);
                same.is_some_and(|same| {
                    !self::same(&field.ty, &same.ty)
                        && [&field.ty, &same.ty].iter().any(|ty| {
                            let mut classes = false;
                            ty.walk(&mut |ty| {
                                classes |= matches!(ty, Ty::Named(_))
                                    && self.module.enum_class(ty).is_none();
                            });
                            classes
                        })
                })
            });
        for (own, other) in [(&first, &second), (&second, &first)] {
            let open = matches!(other.others, Others::Kept(_));
            let loses = open || (other.has_more_than(own) && (unclear || own.has_more_than(other)));
            if let Some(id) = own.class
                && own.others != Others::Forbidden
                && loses
            {
                let kept = self.lossy.entry(id).or_default();
                kept.extend(other.fields.keys().map(|wire| (*wire).to_string()));
            }
            for (wire, field) in &own.fields {
                match (other.fields.get(wire), other.others) {
                    (Some(same), _) => self.compare(&field.ty, &same.ty, true),
                    (None, Others::Kept(Some(ty))) => self.compare(&field.ty, ty, true),
                    _ => {}
                }
            }
        }
        if let (Others::Kept(Some(a)), Others::Kept(Some(b))) = (first.others, second.others) {
            self.compare(a, b, true);
        }
    }
}

/// Whether two types are the same, apart from their checks.
fn same(a: &Ty, b: &Ty) -> bool {
    let unchecked = |ty: &Ty| {
        ty.clone().map(&mut |ty| match ty {
            Ty::Checked(inner, _) => *inner,
            ty => ty,
        })
    };
    let mut checked = false;
    let mut look = |ty: &Ty| checked |= matches!(ty, Ty::Checked(..));
    a.walk(&mut look);
    b.walk(&mut look);
    a == b || (checked && unchecked(a) == unchecked(b))
}

fn items(ty: &Ty) -> Option<&[Ty]> {
    match ty {
        Ty::Atom(Atom::Any) => Some(std::slice::from_ref(ty)),
        Ty::List(item) => Some(std::slice::from_ref(&**item)),
        Ty::Tuple(items) => Some(items),
        _ => None,
    }
}

/// The types of JSON.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Null,
    Bool,
    Number,
    String,
    Array,
    Object,
}

fn kind_of(value: &Value) -> Kind {
    match value {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Bool,
        Value::Number(_) => Kind::Number,
        Value::String(_) => Kind::String,
        Value::Array(_) => Kind::Array,
        Value::Object(_) => Kind::Object,
    }
}

/// The kind of what [`Overlaps::alternatives`] gives, except literals, enum classes and `Any`.
fn kind(ty: &Ty) -> Kind {
    match ty {
        Ty::Atom(Atom::None) => Kind::Null,
        Ty::Atom(Atom::Bool) => Kind::Bool,
        Ty::Atom(Atom::Int | Atom::Float | Atom::NumberDecimal) => Kind::Number,
        Ty::List(_) | Ty::Tuple(_) => Kind::Array,
        Ty::Dict(_) | Ty::Named(_) => Kind::Object,
        _ => Kind::String,
    }
}
