//! The order of definitions in the module.

use std::collections::{HashMap, HashSet};

use crate::ir::{Body, DefId, Extra, Module, Ty};

/// Definitions after the ones they use, as far as there are no cycles, else in document order.
/// A base class always comes before its subclasses, and a definition before its `second_names`.
pub fn order(module: &Module, second_names: &HashMap<DefId, DefId>) -> Vec<DefId> {
    let mut sorter = Sorter {
        module,
        state: vec![State::New; module.defs.len()],
        order: Vec::with_capacity(module.defs.len()),
    };
    // A definition whose base is still open is skipped, and found again in this loop.
    for id in (0..module.defs.len()).map(DefId) {
        sorter.visit(id);
    }
    if second_names.is_empty() {
        return sorter.order;
    }
    let mut names: HashMap<DefId, Vec<DefId>> = HashMap::new();
    for id in &sorter.order {
        if let Some(first) = second_names.get(id) {
            names.entry(*first).or_default().push(*id);
        }
    }
    let order = sorter.order.into_iter();
    order
        .filter(|id| !second_names.contains_key(id))
        .flat_map(|id| std::iter::once(id).chain(names.remove(&id).unwrap_or_default()))
        .collect()
}

/// The aliases that are only another name of a definition which uses them itself, or of a class
/// that uses itself, with that definition.
///
/// They are written as `A = B`: with `type A = B`, Pydantic 2.12 and 2.13 follow the first ones
/// without end, which ends the process. All versions take the others for circles of their own, if
/// they are used outside of a class or in one that waits for another class.
pub fn second_names(module: &Module) -> HashMap<DefId, DefId> {
    let target = |id: DefId| match module.def(id).body {
        Body::Alias(Ty::Named(target)) => Some(target),
        _ => None,
    };
    let aliases = (0..module.defs.len()).map(DefId);
    aliases
        .filter_map(|id| {
            let mut last = target(id)?;
            while let Some(next) = target(last) {
                last = next; // Not in a circle, see `finalize::break_alias_cycles`
            }
            let circular = leads_to(module, last, id)
                || (module.def(last).class().is_some() && leads_to(module, last, last));
            circular.then_some((id, last))
        })
        .collect()
}

fn leads_to(module: &Module, from: DefId, to: DefId) -> bool {
    let mut seen = HashSet::from([from]);
    let mut stack = vec![from];
    while let Some(id) = stack.pop() {
        let base = module.def(id).class().and_then(|class| class.base);
        for next in used(module, id).into_iter().chain(base) {
            if next == to {
                return true;
            }
            if seen.insert(next) {
                stack.push(next);
            }
        }
    }
    false
}

/// The definitions in the types of a definition.
fn used(module: &Module, id: DefId) -> Vec<DefId> {
    let mut used = Vec::new();
    let mut collect = |ty: &Ty| {
        ty.walk(&mut |ty| {
            if let Ty::Named(id) | Ty::Members(id) = ty {
                used.push(*id);
            }
        });
    };
    match &module.def(id).body {
        Body::Enum(_) => {}
        Body::Alias(ty) => collect(ty),
        Body::Class(class) => {
            class.fields.iter().for_each(|field| collect(&field.ty));
            if let Extra::Typed(ty) = &class.extra {
                collect(ty);
            }
        }
    }
    used
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    New,
    Open,
    Done,
}

struct Sorter<'a> {
    module: &'a Module,
    state: Vec<State>,
    order: Vec<DefId>,
}

impl Sorter<'_> {
    fn visit(&mut self, id: DefId) {
        if self.state[id.0] != State::New || self.base_is_open(id) {
            return;
        }
        self.state[id.0] = State::Open;
        let module = self.module;
        if let Some(base) = module.def(id).class().and_then(|class| class.base) {
            self.visit(base);
        }
        for id in used(module, id) {
            self.visit(id);
        }
        self.state[id.0] = State::Done;
        self.order.push(id);
    }

    fn base_is_open(&self, mut id: DefId) -> bool {
        while let Some(base) = self.module.def(id).class().and_then(|class| class.base) {
            if self.state[base.0] == State::Open {
                return true;
            }
            id = base;
        }
        false
    }
}
