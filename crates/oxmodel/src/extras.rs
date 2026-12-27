//! What schemas say for people and tools (title, examples, `x-` extensions), with the option for it.

use serde_json::{Map, Value};

use crate::formats::INTERNAL;
use crate::ir::{DefId, Module};
use crate::layout::Expr;
use crate::python;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extras {
    title: Option<String>,
    examples: Vec<Value>,
    /// Keywords that start with `x-`, `readOnly` and `writeOnly`.
    extensions: Map<String, Value>,
    deprecated: bool,
}

impl Extras {
    /// Those of a schema, or of several together, of which the last ones count.
    pub fn new<'a>(schemas: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut extras = Self::default();
        for schema in schemas.into_iter().filter_map(Value::as_object) {
            if let Some(title) = schema.get("title").and_then(Value::as_str) {
                extras.title = Some(title.into());
            }
            match (schema.get("examples"), schema.get("example")) {
                (Some(Value::Array(examples)), _) => extras.examples.clone_from(examples),
                (Some(example), _) | (None, Some(example)) => {
                    extras.examples = vec![example.clone()];
                }
                (None, None) => {}
            }
            if let Some(deprecated) = schema.get("deprecated") {
                extras.deprecated = *deprecated == Value::Bool(true);
            }
            let own = schema.iter();
            let own = own.filter(|(key, _)| key.starts_with("x-") && !key.starts_with(INTERNAL));
            extras
                .extensions
                .extend(own.map(|(key, value)| (key.clone(), value.clone())));
            for key in ["readOnly", "writeOnly"] {
                match schema.get(key) {
                    Some(Value::Bool(true)) => {
                        extras.extensions.insert(key.into(), true.into());
                    }
                    Some(_) => {
                        extras.extensions.shift_remove(key);
                    }
                    None => {}
                }
            }
        }
        extras
    }

    /// The arguments of `Field` for a property, which has `deprecated` and the title before them.
    pub fn after_description(&self) -> Vec<Expr> {
        let examples = (!self.examples.is_empty())
            .then(|| Expr::prefixed("examples=", python::value(&self.examples.clone().into())));
        let extensions = (!self.extensions.is_empty()).then(|| extra(self.extensions.clone()));
        examples.into_iter().chain(extensions).collect()
    }

    pub fn title(&self) -> Option<Expr> {
        let title = self.title.as_ref()?;
        Some(Expr::atom(format!("title={}", python::string(title))))
    }

    /// The arguments of `Field` for an alias. `deprecated=True` would do nothing there.
    pub fn of_alias(&self) -> Vec<Expr> {
        let extra = (!self.json().is_empty()).then(|| extra(self.json()));
        self.title().into_iter().chain(extra).collect()
    }

    /// What the JSON Schema gets as it is.
    fn json(&self) -> Map<String, Value> {
        let mut json = Map::new();
        if !self.examples.is_empty() {
            json.insert("examples".into(), self.examples.clone().into());
        }
        if self.deprecated {
            json.insert("deprecated".into(), true.into());
        }
        json.extend(self.extensions.clone());
        json
    }
}

/// The arguments of `ConfigDict` for a class. Classes inherit the configuration of their base, but
/// it is not about them.
pub fn of_class(module: &Module, id: DefId) -> Vec<Expr> {
    let own = &module.def(id).extras;
    let mut bases = Vec::new();
    let mut next = module.def(id).class().and_then(|class| class.base);
    while let Some(base) = next {
        bases.push(&module.def(base).extras);
        next = module.def(base).class().and_then(|class| class.base);
    }
    let mut args = Vec::new();
    if let Some(title) = own.title() {
        args.push(title);
    } else if bases.iter().any(|base| base.title.is_some()) {
        args.push(Expr::atom("title=None"));
    }
    let json = own.json();
    if !json.is_empty() {
        args.push(extra(json));
    } else if bases.iter().any(|base| !base.json().is_empty()) {
        args.push(Expr::atom("json_schema_extra=None"));
    }
    args
}

fn extra(json: Map<String, Value>) -> Expr {
    Expr::prefixed("json_schema_extra=", python::value(&json.into()))
}
