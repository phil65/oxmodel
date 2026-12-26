//! The order of definitions in the module.

use crate::ir::{Body, DefId, Extra, Module, Ty};

/// Definitions after the ones they use, as far as there are no cycles, else in document order.
/// A base class always comes before its subclasses.
pub fn order(module: &Module) -> Vec<DefId> {
    let mut sorter = Sorter {
        module,
        state: vec![State::New; module.defs.len()],
        order: Vec::with_capacity(module.defs.len()),
    };
    // A definition whose base is still open is skipped, and found again in this loop.
    for id in (0..module.defs.len()).map(DefId) {
        sorter.visit(id);
    }
    sorter.order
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
        for id in used {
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
