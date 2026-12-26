//! What the options say about single schemas: own types and class names.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{Lowerer, Part, ROOT, array, format_atom, is_substantive, reference, split_path};
use crate::document::normalize_ref;
use crate::ir::{DefId, Ty};
use crate::names::{home, is_identifier, is_keyword, normalize};
use crate::validators::IMPORTED;
use crate::{Error, Options, Warning};

/// Keywords that say more about a value than its type and format.
const LIMITS: &[&str] = &[
    "minLength",
    "maxLength",
    "pattern",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
];

/// Formats that only numbers have.
const NUMBER_FORMATS: &[&str] = &[
    "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "float", "double",
];

/// Formats that only strings have, besides those with a type.
const TEXT_FORMATS: &[&str] = &[
    "duration",
    "email",
    "idn-email",
    "hostname",
    "idn-hostname",
    "uri-reference",
    "iri",
    "iri-reference",
    "uri-template",
    "json-pointer",
    "relative-json-pointer",
    "regex",
    "password",
];

const NO_SCHEMA: &str = "no schema has this key, see `Generated.names`";

/// The types and names of the options, checked.
#[derive(Default)]
pub struct Own<'a> {
    /// Dotted paths; [`Ty::Own`] is an index.
    pub paths: Vec<String>,
    /// By format, with whether it is used.
    formats: HashMap<&'a str, (usize, bool)>,
    /// The types of schemas and properties.
    schemas: HashMap<*const Value, usize>,
    /// Those whose keywords are being checked, as they can be circular.
    checking: Vec<*const Value>,
}

fn invalid(option: &'static str, (key, value): &(String, String), problem: &str) -> Error {
    Error::Own {
        option,
        key: key.clone(),
        value: value.clone(),
        problem: problem.into(),
    }
}

/// The class a dotted path leads to.
pub fn class_of_path(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

impl<'a> Own<'a> {
    /// `base`: the path of the base class.
    pub fn new(options: &'a Options) -> Result<Self, Error> {
        let mut own = Self::default();
        for (option, given) in [
            ("name", &options.names),
            ("type", &options.types),
            ("format type", &options.format_types),
        ] {
            let mut keys = HashSet::new();
            if let Some(twice) = given.iter().find(|(key, _)| !keys.insert(key)) {
                return Err(invalid(option, twice, "the key is there twice"));
            }
        }
        for pair in &options.types {
            own.add("type", pair, options)?;
        }
        for pair in &options.format_types {
            let index = own.add("format type", pair, options)?;
            own.formats.insert(&pair.0, (index, false));
        }
        Ok(own)
    }

    fn add(
        &mut self,
        option: &'static str,
        pair: &(String, String),
        options: &Options,
    ) -> Result<usize, Error> {
        let path = normalize(pair.1.clone());
        let Ok((module, name)) = split_path(&path) else {
            let problem = "expected a dotted path like `package.module.Class`";
            return Err(invalid(option, pair, problem));
        };
        let mut home = home(name);
        if options.validators {
            let imported = IMPORTED.iter().find(|(_, known)| *known == name);
            home = home.or(imported.map(|(home, _)| *home));
            // The functions of the checks are called like this.
            home = home.or(name.starts_with('_').then_some(""));
        }
        if home.is_some_and(|home| home != module) {
            let problem = "the module needs this name itself, import the type from a module of \
                           yours where it is called something else";
            return Err(invalid(option, pair, problem));
        }
        let known = self.paths.iter().chain(&options.base_class);
        for known in known.filter(|known| **known != path) {
            if class_of_path(known) == name {
                let problem = format!("{known:?} has the same name");
                return Err(invalid(option, pair, &problem));
            }
        }
        let index = self.paths.iter().position(|known| *known == path);
        Ok(index.unwrap_or_else(|| {
            self.paths.push(path);
            self.paths.len() - 1
        }))
    }
}

impl<'a> Lowerer<'a> {
    /// Keep the names free that own types and classes will have.
    pub fn reserve_names(&mut self) -> Result<(), Error> {
        for path in &self.own.paths {
            self.names.reserve(class_of_path(path));
        }
        for pair in &self.options.names {
            let name = normalize(pair.1.clone());
            let problem = if !is_identifier(&name)
                || is_keyword(&name)
                || !name.starts_with(char::is_uppercase)
            {
                "expected a class name like `Settings`"
            } else if !self.names.is_free(&name) {
                "the name is in use for something else"
            } else {
                self.names.reserve(&name);
                continue;
            };
            return Err(invalid("name", pair, problem));
        }
        Ok(())
    }

    /// Give the named schemas the names and types of the options.
    pub fn apply_own(&mut self, ids: &[(String, DefId)]) -> Result<(), Error> {
        let mut named: HashSet<DefId> = HashSet::new();
        for pair in &self.options.names {
            let id = find(ids, &pair.0).ok_or_else(|| invalid("name", pair, NO_SCHEMA))?;
            if !named.insert(id) || (pair.0 == ROOT && self.options.class_name.is_some()) {
                return Err(invalid("name", pair, "the schema has another one already"));
            }
            self.slots[id.0].def.name = normalize(pair.1.clone());
        }
        for pair in &self.options.types {
            let path = normalize(pair.1.clone());
            let index = self.own.paths.iter().position(|known| *known == path);
            let index = index.expect("added above");
            let found = self.schemas_of(ids, &pair.0);
            if found.is_empty() {
                let problem = "no schema has this key, see `Generated.names`, and none has a \
                               property of its own that is called like this";
                return Err(invalid("type", pair, problem));
            }
            if let Some(checker) = &mut self.checker {
                let schemas = found.iter().copied();
                checker.replace(schemas, &self.own.paths[index]);
            }
            self.own
                .schemas
                .extend(found.into_iter().map(|schema| (schema, index)));
        }
        Ok(())
    }

    /// The schema with a name, or its property: `Pet`, `Pet.tag`.
    fn schemas_of(&self, ids: &[(String, DefId)], key: &str) -> Vec<*const Value> {
        let schema = |key: &str| find(ids, key).and_then(|id| self.slots[id.0].schema);
        if let Some(schema) = schema(key) {
            return vec![schema];
        }
        let dots = key.match_indices('.').rev();
        let mut found = dots.map(|(dot, _)| {
            let mut found = Vec::new();
            if let Some(schema) = schema(&key[..dot]) {
                own_properties(schema, &key[dot + 1..], &mut found);
            }
            found
        });
        found.find(|found| !found.is_empty()).unwrap_or_default()
    }

    /// Schemas with an own type have no warnings of their own, so what is combined with one here
    /// has those for its keywords.
    pub fn check_replaced(&mut self, schema: &'a Value) {
        if self.own.schemas.is_empty() || self.plain_ref(schema) && reference(schema).is_some() {
            return;
        }
        // Those that only pass on one schema.
        let transparent = |schema| {
            let combines = array(schema, "allOf").len() > 1 || is_substantive(schema);
            reference(schema).is_none() && !combines
        };
        if transparent(schema) {
            return;
        }
        let mut parts = vec![schema];
        let mut seen = HashSet::new();
        while let Some(part) = parts.pop() {
            parts.extend(array(part, "allOf"));
            let target = reference(part).and_then(|target| self.resolve(target));
            let Some(schema) = target.and_then(|id| self.slots[id.0].schema) else {
                continue;
            };
            let pointer = std::ptr::from_ref(schema);
            if !self.own.schemas.contains_key(&pointer) {
                let alias = transparent(schema) || self.plain_ref(schema);
                if alias && seen.insert(pointer) {
                    parts.push(schema);
                }
            } else if !self.own.checking.contains(&pointer) {
                self.own.checking.push(pointer);
                self.check_keywords(schema);
                self.own.checking.pop();
            }
        }
    }

    /// The own type for a schema or for one of several that a property has. It is up to the type
    /// what it accepts, but not whether there may be `null`.
    pub fn own_type(&mut self, schemas: &[&'a Value]) -> Option<Ty> {
        let mut schemas = schemas.iter();
        let index = schemas.clone().rev().find_map(|schema| {
            let schema: *const Value = *schema;
            self.own.schemas.get(&schema).copied()
        })?;
        let parts: Vec<Part> = schemas.by_ref().map(|schema| Part::Full(schema)).collect();
        let ty = Ty::Own(index, None);
        Some(if self.null_in_all(&parts) {
            ty.nullable()
        } else {
            ty
        })
    }

    /// The own type for the format of a schema, and which of its types it is for.
    pub fn format_type<'t>(
        &mut self,
        schema: &Value,
        types: &[&'t str],
    ) -> Option<(Ty, Vec<&'t str>)> {
        let format = schema.get("format")?.as_str()?;
        let (index, used) = self.own.formats.get_mut(format)?;
        let mut types = types.to_vec();
        types.retain(|name| matches!(*name, "string" | "integer" | "number"));
        if types.is_empty() {
            return None;
        }
        // `format: uuid` says nothing about the integers of `type: [string, integer]`.
        let atom = format_atom(format);
        let numeric = |name: &&str| *name != "string";
        if types.iter().any(numeric) && !types.iter().all(numeric) {
            if NUMBER_FORMATS.contains(&format) {
                types.retain(numeric);
            } else if TEXT_FORMATS.contains(&format) || atom.is_some() && format != "decimal" {
                types.retain(|name| *name == "string");
            }
        }
        *used = true;
        let ty = Ty::Own(*index, atom.filter(|_| types == ["string"]));
        if LIMITS.iter().any(|key| schema.get(key).is_some()) {
            self.warn(format!(
                "limits and pattern next to format {format:?} are not checked"
            ));
        }
        Some((ty, types))
    }

    /// A format that is nowhere may have a mistake in it.
    pub fn report_unused_formats(&mut self) {
        for (format, _) in &self.options.format_types {
            if !self.own.formats[&**format].1 {
                self.warnings.insert(Warning {
                    location: format!("format {format:?}"),
                    message: "no schema has it: its type is not used".into(),
                });
            }
        }
    }
}

pub fn find(ids: &[(String, DefId)], key: &str) -> Option<DefId> {
    let same = |known: &&(String, DefId)| known.0 == key;
    let normalized = normalize_ref(key);
    ids.iter()
        .find(same)
        .or_else(|| {
            ids.iter()
                .find(|known| normalize_ref(&known.0) == normalized)
        })
        .map(|(_, id)| *id)
}

/// The schemas of a property in a schema and its inline parts.
fn own_properties(schema: &Value, name: &str, found: &mut Vec<*const Value>) {
    let property = schema.get("properties").and_then(|all| all.get(name));
    found.extend(property.map(std::ptr::from_ref));
    for key in ["allOf", "anyOf", "oneOf"] {
        for part in array(schema, key) {
            if reference(part).is_none() {
                own_properties(part, name, found);
            }
        }
    }
}
