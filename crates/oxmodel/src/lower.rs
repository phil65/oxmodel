//! From schemas to the IR.
//!
//! A schema is a conjunction of [`Part`]s: its own keywords, its `allOf` members and its unions.
//! Object parts become one class (with a base class if exactly one part refers to a class),
//! unions next to other parts are distributed over them, and scalar parts are merged.

use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value};
use typed_arena::Arena;

use crate::document::{Document, Named, document_name, is_inside_schema, normalize_ref, unescape};
use crate::enums::{self, given_names, has_class};
use crate::external::SIBLINGS;
use crate::extras::Extras;
use crate::formats::{EXCLUSIVE, FIELD_NAME};
use crate::ir::{
    Atom, Body, Class, Constraint, Def, DefId, Default, EnumClass, Extra, Field, Module, Ty,
};
use crate::merge::{count, is_valid, merge, permits, type_names};
use crate::names::{TypeNames, is_identifier, is_keyword, pascal_case};
use crate::operations::{PATHS, has_path, schemas_of_paths};
use crate::parameters::{self, Parameters};
use crate::select::{Selection, matches};
use crate::validators::{self, CheckId, Checker, Checks, is_nullable};
use crate::{Error, Options, Warning};

mod own;

use own::Own;
pub use own::class_of_path;

/// Unions next to other keywords are multiplied out up to this many combinations.
const MAX_COMBINATIONS: usize = 64;
/// The same for all unions of a document together, where one leads to the next.
const MAX_ALL_COMBINATIONS: usize = 5_000;
/// Deeper nesting (only possible in pathological documents) becomes `Any`.
const MAX_DEPTH: usize = 96;

/// What `check_keywords` looks at next to the `UNSUPPORTED` ones.
const CHECKED: &[&str] = &[
    "allOf",
    "patternProperties",
    "unevaluatedItems",
    "unevaluatedProperties",
    "uniqueItems",
];

/// Keywords that restrict values in a way the generated types don't check.
const UNSUPPORTED: &[&str] = &[
    "not",
    "if",
    "dependentRequired",
    "dependentSchemas",
    "dependencies",
    "contains",
    "propertyNames",
    "$dynamicRef",
    "$recursiveRef",
];

/// Keywords of a JSON Schema that don't make it more than a container for its `$defs`.
const CONTAINER: &[&str] = &[
    "$schema",
    "$id",
    "id",
    "$comment",
    "$vocabulary",
    "$defs",
    "definitions",
    "title",
    "description",
    "default",
    "examples",
];

/// Keywords that may allow further properties, depending on the value.
const CONDITIONAL: &[&str] = &[
    "if",
    "then",
    "else",
    "dependentSchemas",
    "dependencies",
    "patternProperties",
    "$dynamicRef",
    "$recursiveRef",
];

const OBJECTS_NOT_CHECKED: &str = "`enum` with arrays or objects is not checked";
const COUNT_NOT_CHECKED: &str = "the number of properties is not checked";

/// The name of the document's own schema in [`Module::names`].
const ROOT: &str = "#";

/// Keywords that say something about the values a schema's own part accepts.
const SUBSTANTIVE: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "patternProperties",
    "items",
    "prefixItems",
    "enum",
    "const",
    "format",
    "pattern",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "minProperties",
    "maxProperties",
    "unevaluatedProperties",
];

pub fn lower<'a>(
    document: &'a Document,
    arena: &'a Arena<Value>,
    options: &'a Options,
) -> Result<Module, Error> {
    if (options.camel_aliases || !options.alias_config) && options.base_class.is_none() {
        return Err(Error::NoBaseForAliases);
    }
    if let Some(path) = &options.types_module {
        split_path(path).map_err(|_| Error::TypesModule(path.clone()))?;
    }
    let base = options
        .base_class
        .as_deref()
        .map(|path| split_path(path).map(|(_, name)| name));
    let foreign = validators::foreign_dialect(document);
    let mut lowerer = Lowerer {
        document,
        arena,
        options,
        names: TypeNames::new(base.transpose()?),
        own: Own::new(options)?,
        selection: Selection::new(options)?,
        slots: Vec::new(),
        by_ref: HashMap::new(),
        memo: HashMap::new(),
        running: HashMap::new(),
        merging: Vec::new(),
        enums: HashMap::new(),
        bare_refs: HashMap::new(),
        warnings: IndexSet::new(),
        any_of: Vec::new(),
        one_of: Vec::new(),
        heard: Vec::new(),
        elsewhere: HashSet::new(),
        reported: HashSet::new(),
        path: Vec::new(),
        depth: 0,
        checker: (options.validators && foreign.is_none()).then(|| Checker::new(document, options)),
        given: Vec::new(),
        asked: Vec::new(),
        assumed: HashSet::new(),
        combinations: 0,
    };
    if options.validators {
        validators::IMPORTED
            .iter()
            .for_each(|(_, name)| lowerer.names.reserve(name));
        if let Some(name) = foreign {
            lowerer.warnings.insert(Warning {
                location: "$schema".into(),
                message: format!("the dialect {name:?} is not known: no validators"),
            });
        }
    }
    for name in options.output_format.reserved() {
        lowerer.names.reserve(name);
    }
    if options.enum_classes {
        for base in enums::BASES {
            lowerer.names.reserve(base);
        }
    }
    lowerer.reserve_names()?;
    let names = lowerer.register()?;
    lowerer.apply_own(&names)?;
    let roots = lowerer.roots(&names)?;
    let mut next = 0;
    // References to other places in the document add definitions while this runs.
    while next < lowerer.slots.len() {
        lowerer.ensure(DefId(next));
        next += 1;
    }
    lowerer.report_unresolved();
    lowerer.report_unused_formats();

    let mut warnings: Vec<_> = lowerer.warnings.into_iter().map(|w| (w, vec![])).collect();
    for (i, slot) in lowerer.slots.iter().enumerate() {
        for warning in &slot.warned {
            warnings[*warning].1.push(DefId(i));
        }
    }
    let mut index = 0..warnings.len();
    warnings.retain(|(_, ids)| {
        let index = index.next().expect("one for each");
        !ids.is_empty() || !lowerer.elsewhere.contains(&index)
    });
    let defs = lowerer.slots.into_iter().map(|slot| slot.def).collect();
    Ok(Module {
        defs,
        own_types: lowerer.own.paths,
        names,
        roots,
        warnings,
        any_of: lowerer.any_of,
        one_of: lowerer.one_of,
        checks: lowerer.checker.map_or_else(Checks::default, |c| c.checks),
    })
}

/// `package.module.Class` → (`package.module`, `Class`).
pub fn split_path(path: &str) -> Result<(&str, &str), Error> {
    path.rsplit_once('.')
        .filter(|_| {
            path.split('.')
                .all(|part| is_identifier(part) && !is_keyword(part))
        })
        .ok_or_else(|| Error::BaseClass(path.into()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Running,
    Done,
}

struct Slot<'a> {
    /// `None`: an inline schema, complete from the start.
    schema: Option<&'a Value>,
    state: State,
    def: Def,
    /// Numbers of the warnings about it.
    warned: Vec<usize>,
}

/// Something a value has to satisfy.
#[derive(Clone, Copy)]
enum Part<'a> {
    /// A whole schema.
    Full(&'a Value),
    /// A schema without its `$ref`, `allOf`, `anyOf` and `oneOf`.
    Own(&'a Value),
    /// The `anyOf` or `oneOf` of a schema.
    Union(&'a Value, &'static str),
}

type PartKey = (*const Value, u8);

/// What a type is made for: some parts, and the checks that its class has.
type Key = (Vec<PartKey>, Vec<CheckId>);

impl Part<'_> {
    fn key(&self) -> PartKey {
        match self {
            Self::Full(v) => (std::ptr::from_ref(*v), 0),
            Self::Own(v) => (std::ptr::from_ref(*v), 1),
            Self::Union(v, "anyOf") => (std::ptr::from_ref(*v), 2),
            Self::Union(v, _) => (std::ptr::from_ref(*v), 3),
        }
    }
}

/// Parts after following references and `allOf`.
#[derive(Default)]
struct Expanded<'a> {
    own: Vec<&'a Value>,
    unions: Vec<Union<'a>>,
    /// The definitions that were passed, for their names to be given first.
    refs: Vec<DefId>,
    /// The schemas that were passed: a value satisfies all of them.
    seen: Vec<*const Value>,
}

struct Union<'a> {
    branches: Vec<&'a Value>,
    /// Whether it is an `anyOf`.
    any_of: bool,
    /// The definitions that lead to it.
    via: Vec<DefId>,
}

/// Properties of several object schemas together.
struct Shape<'a> {
    props: IndexMap<&'a str, Vec<&'a Value>>,
    required: IndexSet<&'a str>,
    extra: ExtraSchema<'a>,
    /// How many properties there may be.
    count: Vec<Constraint>,
}

#[derive(Clone)]
enum ExtraSchema<'a> {
    Unspecified,
    Allow,
    Forbid,
    /// Schemas that all have to hold.
    Typed(Vec<&'a Value>),
}

impl<'a> ExtraSchema<'a> {
    /// What two schemas together say about additional properties.
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Forbid, _) | (_, Self::Forbid) => Self::Forbid,
            (Self::Typed(mut known), Self::Typed(own)) => {
                for schema in own {
                    if !known.contains(&schema) {
                        known.push(schema);
                    }
                }
                Self::Typed(known)
            }
            (Self::Typed(known), _) | (_, Self::Typed(known)) => Self::Typed(known),
            (Self::Allow, _) | (_, Self::Allow) => Self::Allow,
            (Self::Unspecified, Self::Unspecified) => Self::Unspecified,
        }
    }

    /// The same for a subclass; `Unspecified` if it adds nothing to what it inherits.
    fn in_subclass(self, base: &Self) -> Self {
        match (base, self) {
            (Self::Forbid, Self::Allow | Self::Typed(_)) | (Self::Typed(_), Self::Allow) => {
                Self::Unspecified
            }
            (Self::Typed(known), Self::Typed(own)) => {
                if own.iter().all(|schema| known.contains(schema)) {
                    Self::Unspecified
                } else {
                    Self::Typed(known.clone()).and(Self::Typed(own))
                }
            }
            (_, own) => own,
        }
    }
}

impl Shape<'_> {
    /// Without properties an object is a `dict`, unless nothing may be in it.
    fn is_class(&self) -> bool {
        !self.props.is_empty() || matches!(self.extra, ExtraSchema::Forbid)
    }

    /// `properties: {}` and nothing else: with a name of its own, that is a class without fields
    /// (Pydantic writes them like this). Inline it usually means any object.
    fn has_no_properties(&self, own: &[&Value]) -> bool {
        self.props.is_empty()
            && self.required.is_empty()
            && matches!(self.extra, ExtraSchema::Unspecified)
            && own.iter().any(|schema| schema.get("properties").is_some())
            && self.count.is_empty()
            && !own
                .iter()
                .any(|schema| schema.get("patternProperties").is_some())
    }
}

/// How several object parts become a type.
enum ObjectPlan<'a> {
    /// The other parts add nothing to a referenced class but what isn't checked.
    Same {
        class: DefId,
        required: Vec<&'a str>,
        count: Vec<Constraint>,
    },
    Dict(Shape<'a>),
    Class {
        base: Option<(DefId, Shape<'a>)>,
        shape: Shape<'a>,
    },
}

/// The schemas of other documents that are one definition: each is only a reference to the next.
struct Chain<'a> {
    references: Vec<String>,
    schema: &'a Value,
    description: Option<String>,
}

/// Where a class goes and what it is called.
#[derive(Clone)]
enum Target {
    Def(DefId),
    Inline(String),
}

struct Lowerer<'a> {
    document: &'a Document,
    arena: &'a Arena<Value>,
    options: &'a Options,
    names: TypeNames,
    own: Own<'a>,
    /// `None`: everything.
    selection: Option<Selection<'a>>,
    slots: Vec<Slot<'a>>,
    by_ref: HashMap<String, DefId>,
    /// Types of inline schemas, so that a property reached twice gives one class.
    memo: HashMap<Key, (Ty, Vec<usize>)>,
    /// What is being lowered, with the alias it gets if it leads back to itself, and its name.
    running: HashMap<Key, (Option<DefId>, String)>,
    /// The merged schemas that are being lowered: in a circle, the same ones come again.
    merging: Vec<&'a Value>,
    /// The enum classes of schemas, or of several for one property.
    enums: HashMap<(Vec<*const Value>, Vec<Value>), DefId>,
    /// The references of schemas where they have siblings, as schemas of their own.
    bare_refs: HashMap<*const Value, &'a Value>,
    warnings: IndexSet<Warning>,
    /// The members of each `anyOf`.
    any_of: Vec<Vec<Ty>>,
    /// And of the other unions.
    one_of: Vec<Vec<Ty>>,
    /// Numbers of the warnings since something was begun, from outside in: a type from the `memo`
    /// has them again wherever it is used.
    heard: Vec<Vec<usize>>,
    /// Numbers of the warnings about paths that are not selected.
    elsewhere: HashSet<usize>,
    /// The references that lead nowhere and have a warning.
    reported: HashSet<usize>,
    path: Vec<String>,
    depth: usize,
    /// Only with the option `validators`.
    checker: Option<Checker<'a>>,
    /// Checks that the caller of `lower_parts` adds itself.
    given: Vec<CheckId>,
    /// Checks of a whole schema, for the class that `lower_parts` makes for its parts.
    asked: Vec<CheckId>,
    /// Schemas that some types took for granted: those aren't right wherever their parts are.
    assumed: HashSet<*const Value>,
    /// How many combinations of unions there were, see [`MAX_ALL_COMBINATIONS`].
    combinations: usize,
}

impl<'a> Lowerer<'a> {
    /// Add the named schemas and, last, the document's own.
    fn register(&mut self) -> Result<Vec<(String, DefId)>, Error> {
        let operations = if self.options.operations {
            crate::operations::inline_schemas(self.document)
        } else {
            Vec::new()
        };
        let mut objects = Vec::new();
        let mut same = Vec::new();
        if self.options.parameters || self.options.response_headers {
            let mut found = Parameters::default();
            if self.options.parameters {
                found.extend(parameters::schemas(self.document, self.arena));
            }
            if self.options.response_headers {
                found.extend(parameters::response_headers(self.document, self.arena));
            }
            objects = found.schemas;
            same = found.same;
            let selection = self.selection;
            let warnings = found
                .warnings
                .into_iter()
                .filter(|(path, _)| selection.is_none_or(|selection| selection.touches_path(path)));
            self.warnings.extend(warnings.map(|(_, warning)| warning));
        }
        let mut schemas = match self.document.schemas() {
            Err(_)
                if !(operations.is_empty()
                    && objects.is_empty()
                    && self.document.external_schemas().is_empty()) =>
            {
                Vec::new()
            }
            schemas => schemas?,
        };
        let (inline, references): (Vec<_>, Vec<_>) = operations
            .into_iter()
            .partition(|named| reference(named.schema).is_none() || !self.plain_ref(named.schema));
        schemas.extend(inline);
        schemas.extend(objects);
        let mut names = vec![None; schemas.len()];
        if let Some(name) = &self.options.class_name {
            self.check_class_name(name)?;
        }
        let root = self.document.root();
        let own = self.document.is_schema && self.root_is_definition(&schemas);
        if own {
            schemas.push(Named {
                key: ROOT.into(),
                pointer: ROOT.into(),
                name: self.root_name(),
                schema: root,
            });
            // A name that was asked for goes first, others after those of the definitions.
            let name = self.options.class_name.as_deref();
            names.push(name.map(|name| self.names.take(name)));
        }
        // One with an own type needs no name, so another can have it.
        for (named, name) in schemas.iter().zip(&mut names) {
            if self.options.types.iter().any(|(key, _)| *key == named.key) {
                *name = Some(TypeNames::candidate(&named.name));
            }
        }
        // Schemas whose name is a class name already keep it, whatever the others are called.
        for exact in [true, false] {
            for (named, name) in schemas.iter().zip(&mut names) {
                let candidate = TypeNames::candidate(&named.name);
                if name.is_none() && (candidate == named.key) == exact {
                    *name = Some(self.names.take(&candidate));
                }
            }
        }
        let mut ids = Vec::new();
        let mut chains = self.adopt(&schemas);
        for (i, (named, name)) in schemas.into_iter().zip(names).enumerate() {
            let chain = chains.remove(&i);
            let schema = chain.as_ref().map_or(named.schema, |chain| chain.schema);
            let id = self.add_slot(Some(schema), name.expect("named above"));
            for reference in chain.iter().flat_map(|chain| &chain.references) {
                self.by_ref.insert(reference.clone(), id);
            }
            if let Some(chain) = chain {
                self.slots[id.0].def.description = chain.description;
            }
            if !named.pointer.is_empty() {
                self.by_ref.insert(named.pointer, id);
            }
            ids.push((named.key, id));
        }
        for (key, first) in same {
            if let Some((_, id)) = ids.iter().find(|(key, _)| *key == first) {
                ids.push((key, *id));
            }
        }
        self.register_external(&mut ids);
        // What operations only refer to is usually there already.
        for named in references {
            self.path = vec![TypeNames::candidate(&named.name)];
            self.heard.push(Vec::new());
            reference(named.schema).map(|target| self.resolve(target));
            self.path.clear();
            let heard = self.heard.pop().unwrap_or_default();
            if self.selection.is_some_and(|s| !s.touches_place(&named.key)) {
                self.elsewhere.extend(heard);
            }
        }
        // Or the document is only a reference to one of its definitions.
        if self.document.is_schema
            && !own
            && let Some(id) = reference(root).and_then(|r| self.resolve(r))
        {
            ids.push((ROOT.into(), id));
        }
        Ok(ids)
    }

    /// Follow a schema that is only a reference to another document, up to one that is more, or
    /// that is `known` already.
    fn chain(&self, schema: &'a Value, known: impl Fn(&str) -> bool) -> Chain<'a> {
        let mut chain = Chain {
            references: Vec::new(),
            schema,
            description: self.description(schema),
        };
        while let Some(target) = reference(chain.schema)
            && !target.starts_with('#')
            && self.plain_ref(chain.schema)
            && !allows_null(chain.schema)
            && let Some(schema) = self.document.resolve(target)
        {
            let target = normalize_ref(target);
            if known(&target) || chain.references.contains(&target) {
                break;
            }
            chain.references.push(target);
            chain.schema = schema;
            chain.description = chain.description.or_else(|| self.description(schema));
        }
        chain
    }

    /// A named schema that is only a reference to another document is that schema, not an alias.
    /// If there are several, it is the one with the name the schema has there, else the first.
    fn adopt(&self, schemas: &[Named<'a>]) -> HashMap<usize, Chain<'a>> {
        let mut taken: HashSet<String> = HashSet::new();
        let mut chains = HashMap::new();
        for same_name in [true, false] {
            for (i, named) in schemas.iter().enumerate() {
                if chains.contains_key(&i) {
                    continue;
                }
                let chain = self.chain(named.schema, |target| taken.contains(target));
                let candidate = TypeNames::candidate(&named.name);
                let same = |reference: &String| self.external_name(reference) == candidate;
                if chain.references.is_empty() || (same_name && !chain.references.iter().any(same))
                {
                    continue;
                }
                taken.extend(chain.references.iter().cloned());
                chains.insert(i, chain);
            }
        }
        chains
    }

    fn external_name(&self, reference: &str) -> String {
        TypeNames::candidate(&self.document.words(reference))
    }

    /// Add what is used as a schema in other documents, as if it was one of the named schemas.
    fn register_external(&mut self, ids: &mut Vec<(String, DefId)>) {
        let document = self.document;
        let mut chains: Vec<Chain> = Vec::new();
        // The chain each reference is part of.
        let mut parts: HashMap<String, usize> = HashMap::new();
        for target in document.external_schemas() {
            let start = &*self.arena.alloc(serde_json::json!({"$ref": target}));
            let known =
                |target: &str| self.by_ref.contains_key(target) || parts.contains_key(target);
            let mut chain = self.chain(start, known);
            // It may end at a schema that has a name already.
            let end = reference(chain.schema)
                .filter(|_| self.plain_ref(chain.schema) && !allows_null(chain.schema))
                .map(normalize_ref);
            let references = std::mem::take(&mut chain.references);
            if references.is_empty() {
                continue;
            }
            if let Some(id) = end.as_ref().and_then(|end| self.by_ref.get(end)).copied() {
                self.by_ref.extend(references.into_iter().map(|r| (r, id)));
            } else if let Some(index) = end.as_ref().and_then(|end| parts.get(end)).copied() {
                parts.extend(references.iter().map(|r| (r.clone(), index)));
                chains[index].references.extend(references);
            } else {
                parts.extend(references.iter().map(|r| (r.clone(), chains.len())));
                chains.push(Chain {
                    references,
                    ..chain
                });
            }
        }
        // An entry in a list of schemas has a name; a file that is a schema may just have a title.
        let texts = chains.iter().map(|chain| {
            let mut references = chain.references.iter();
            let named = references.find(|r| r.contains('#') && !is_inside_schema(r));
            let mut references = chain.references.iter();
            let named = named.or_else(|| references.find(|r| !r.contains('#')));
            document.words(named.unwrap_or(&chain.references[0]))
        });
        let texts: Vec<String> = texts.collect();
        let mut names = vec![None; chains.len()];
        for exact in [true, false] {
            for (text, name) in texts.iter().zip(&mut names) {
                let candidate = TypeNames::candidate(text);
                if name.is_none() && (candidate == *text) == exact {
                    *name = Some(self.names.take(&candidate));
                }
            }
        }
        for (chain, name) in chains.into_iter().zip(names) {
            let id = self.add_slot(Some(chain.schema), name.expect("named above"));
            self.slots[id.0].def.description = chain.description;
            for reference in chain.references {
                self.by_ref.insert(reference, id);
            }
        }
        let known: HashSet<String> = ids.iter().map(|(key, _)| key.clone()).collect();
        for target in document.external_schemas() {
            if let Some(id) = self.by_ref.get(&normalize_ref(target))
                && !known.contains(target)
            {
                ids.push((target.clone(), *id));
            }
        }
    }

    /// Warn about the references to other documents that no type is made from.
    fn report_unresolved(&mut self) {
        for (i, unresolved) in self.document.unresolved().iter().enumerate() {
            let wanted = self
                .selection
                .is_none_or(|s| s.touches_place(&unresolved.place));
            if wanted && !self.reported.contains(&i) {
                self.warnings.insert(Warning {
                    location: unresolved.place.clone(),
                    message: format!("{}: left out", unresolved.message()),
                });
            }
        }
    }

    fn check_class_name(&self, name: &str) -> Result<(), Error> {
        let problem = if !self.document.is_schema {
            "only a JSON Schema takes one, OpenAPI components have names"
        } else if !is_identifier(name) || is_keyword(name) || !name.starts_with(char::is_uppercase)
        {
            "expected a name like `Settings`"
        } else if !self.names.is_free(name) {
            "the module needs this name itself"
        } else {
            return Ok(());
        };
        Err(Error::ClassName(name.into(), problem))
    }

    /// Whether the document's own schema is more than a container or a reference.
    fn root_is_definition(&self, schemas: &[Named<'a>]) -> bool {
        let root = self.document.root();
        let container = root.as_object().is_some_and(|map| {
            map.iter()
                .all(|(k, v)| CONTAINER.contains(&k.as_str()) || (k == "type" && v == "object"))
        });
        let local = reference(root)
            .is_some_and(|r| r != ROOT && r.starts_with('#') && self.document.resolve(r).is_some());
        let alias = local && self.plain_ref(root);
        // Asking for the name the definition has anyway is no reason for a second one.
        let named = self.options.class_name.as_ref().is_some_and(|name| {
            let target = reference(root).map(normalize_ref);
            let mut called = schemas
                .iter()
                .filter(|named| TypeNames::candidate(&named.name) == *name);
            let same = called
                .next()
                .is_some_and(|named| Some(&*named.pointer) == target.as_deref());
            !(alias && same && called.next().is_none())
        });
        schemas.is_empty() || named || !(container || alias)
    }

    /// What to call the document's own schema.
    fn root_name(&self) -> String {
        let file = self.options.source_name.as_deref();
        TypeNames::candidate(&document_name(self.document.root(), file))
    }

    fn add_slot(&mut self, schema: Option<&'a Value>, name: String) -> DefId {
        let state = if schema.is_some() {
            State::Pending
        } else {
            State::Done
        };
        let description = schema.and_then(|s| self.description(s));
        let def = Def {
            name,
            description,
            extras: self.extras(schema),
            nullable: false,
            replaced: false,
            body: Body::Alias(Ty::ANY),
        };
        self.slots.push(Slot {
            schema,
            state,
            def,
            warned: Vec::new(),
        });
        DefId(self.slots.len() - 1)
    }

    fn warn(&mut self, message: impl Into<String>) {
        let (index, _) = self.warnings.insert_full(Warning {
            location: self.path.concat(),
            message: message.into(),
        });
        if let Some(heard) = self.heard.last_mut() {
            heard.push(index);
        }
    }

    /// The warnings since the last `push` to `heard`, which are also some of what is around it.
    fn heard(&mut self) -> Vec<usize> {
        let mut heard = self.heard.pop().unwrap_or_default();
        heard.sort_unstable();
        heard.dedup();
        if let Some(outer) = self.heard.last_mut() {
            outer.extend(&heard);
        }
        heard
    }

    fn extras<'v>(&self, schemas: impl IntoIterator<Item = &'v Value>) -> Extras {
        if self.options.schema_extras {
            Extras::new(schemas)
        } else {
            Extras::default()
        }
    }

    fn description(&self, schema: &Value) -> Option<String> {
        if !self.options.descriptions {
            return None;
        }
        let text = schema.get("description").and_then(Value::as_str);
        let text = text.map(str::trim).filter(|text| !text.is_empty());
        let parts: Vec<String> = text
            .map(String::from)
            .into_iter()
            .chain(constant_descriptions(schema))
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// The definitions that are selected.
    fn roots(&self, ids: &[(String, DefId)]) -> Result<Option<Vec<DefId>>, Error> {
        let Some(selection) = self.selection else {
            return Ok(None);
        };
        let mut roots = Vec::new();
        for key in selection.keys() {
            let problem = "no schema has this key, see `Generated.names`";
            let id = own::find(ids, key);
            roots.push(id.ok_or_else(|| Error::Selection(key.clone(), problem))?);
        }
        for pattern in selection.paths() {
            if !has_path(self.document, |path| matches(pattern, path)) {
                return Err(Error::Selection(pattern.clone(), "no path is like this"));
            }
        }
        if self.options.operations {
            for named in schemas_of_paths(self.document, |path| selection.has_path(path)) {
                let id = own::find(ids, &named.key).or_else(|| {
                    let target = reference(named.schema).map(normalize_ref)?;
                    self.by_ref.get(&target).copied()
                });
                roots.extend(id);
            }
        }
        for (key, id) in ids {
            let mut tokens = key.strip_prefix("#/").unwrap_or_default().split('/');
            let kind = tokens.next().unwrap_or_default();
            let path = tokens.next().filter(|_| PATHS.contains(&kind));
            // `parameters/query` or `responses/200/headers` of an operation there or in a callback
            let last: Vec<&str> = tokens.collect();
            let is_object = match last[..] {
                [.., "responses", _, "headers"] => true,
                [.., "parameters", place] => place.parse::<usize>().is_err(),
                _ => false,
            };
            if is_object && path.is_some_and(|path| selection.has_path(&unescape(path))) {
                roots.push(*id);
            }
        }
        Ok(Some(roots))
    }

    // ---- references

    fn resolve(&mut self, reference: &str) -> Option<DefId> {
        if let Some(id) = self.by_ref.get(reference) {
            return Some(*id);
        }
        let normalized = normalize_ref(reference);
        if let Some(id) = self.by_ref.get(&normalized) {
            return Some(*id);
        }
        let Some(schema) = self.document.resolve(reference) else {
            self.warn(format!(
                "{}: accepts anything",
                self.document.problem(reference)
            ));
            self.reported
                .extend(self.document.unresolved_index(reference));
            return None;
        };
        let name = if normalized == ROOT && self.document.is_schema {
            self.root_name()
        } else {
            // `#/components/schemas/Pet/properties/tag` → `PetTag`, `#/paths/...` likewise.
            TypeNames::candidate(&self.document.words(reference))
        };
        let name = self.names.take(&name);
        let id = self.add_slot(Some(schema), name);
        self.by_ref.insert(normalized, id);
        Some(id)
    }

    fn ensure(&mut self, id: DefId) {
        let slot = &mut self.slots[id.0];
        let (State::Pending, Some(schema)) = (slot.state, slot.schema) else {
            return;
        };
        slot.state = State::Running;
        if let Some(ty) = self.own_type(&[schema]) {
            let slot = &mut self.slots[id.0];
            slot.def.body = Body::Alias(ty);
            slot.def.replaced = true;
            slot.state = State::Done;
            return;
        }
        let slot = &mut self.slots[id.0];
        let outer = std::mem::replace(&mut self.path, vec![slot.def.name.clone()]);
        self.heard.push(Vec::new());
        let ty = self.lower(schema, &Target::Def(id));
        let ty = self.enum_definition(ty, schema, id);
        let def = &mut self.slots[id.0].def;
        match ty {
            Ty::Named(own) if own == id => {
                if matches!(def.body, Body::Alias(_)) {
                    self.warn("refers only to itself: accepts anything");
                }
            }
            Ty::Nullable(inner) if *inner == Ty::Named(id) => def.nullable = true,
            other => def.body = Body::Alias(other),
        }
        let heard = self.heard.pop().unwrap_or_default();
        self.slots[id.0].warned.extend(heard);
        self.slots[id.0].state = State::Done;
        self.path = outer;
    }

    /// The class a definition has become, through aliases. `None` for other types, and for
    /// definitions that are still being lowered (circular `allOf`).
    fn class_of(&self, mut id: DefId) -> Option<DefId> {
        for _ in 0..self.slots.len() {
            match &self.slots[id.0].def.body {
                Body::Class(_) => return Some(id),
                Body::Alias(ty) => id = ty.unchecked().named()?,
                Body::Enum(_) => return None,
            }
        }
        None
    }

    /// Leave out `allOf` members that refer to the definition they are in: they add nothing.
    fn without_self(&mut self, parts: Vec<Part<'a>>, id: DefId) -> Vec<Part<'a>> {
        if parts.len() < 2 {
            return parts;
        }
        let refers = |this: &mut Self, part: &Part<'a>| {
            matches!(part, Part::Full(v) if this.plain_ref(v)
                && reference(v).and_then(|r| this.resolve(r)) == Some(id))
        };
        parts
            .into_iter()
            .filter(|part| !refers(self, part))
            .collect()
    }

    /// Whether only the reference of a schema counts: always so in OpenAPI 3.0 and until draft 7.
    fn plain_ref(&self, schema: &Value) -> bool {
        // A schema of another document may be written in another dialect.
        let siblings = match schema.get(SIBLINGS) {
            Some(Value::Bool(siblings)) => *siblings,
            _ => self.document.json_schema_dialect,
        };
        !siblings || !(is_substantive(schema) || has_combinators(schema))
    }

    // ---- taking schemas apart

    /// The parts of a schema that say something. A single `Full` part stands for the schema.
    fn parts(&mut self, schema: &'a Value) -> Vec<Part<'a>> {
        let mut parts = Vec::new();
        if reference(schema).is_some() {
            if self.plain_ref(schema) {
                return vec![Part::Full(schema)];
            }
            let arena = self.arena;
            let bare = self.bare_refs.entry(schema);
            let bare =
                bare.or_insert_with(|| arena.alloc(serde_json::json!({"$ref": schema["$ref"]})));
            parts.push(Part::Full(bare));
        }
        for member in array(schema, "allOf") {
            if is_substantive(member) || has_combinators(member) || reference(member).is_some() {
                parts.push(Part::Full(member));
            }
        }
        for key in ["anyOf", "oneOf"] {
            let branches = self.branches(schema, key);
            match branches[..] {
                [] => {}
                [branch] => parts.push(Part::Full(branch)),
                _ => parts.push(Part::Union(schema, key)),
            }
        }
        if is_substantive(schema) {
            // `type: object` next to a reference or union that says so itself adds nothing.
            let redundant = only_type(schema)
                && !parts.is_empty()
                && parts.iter().all(|part| match part {
                    Part::Full(v) | Part::Own(v) => declares_type(v),
                    Part::Union(v, key) => {
                        array(v, key).iter().all(|b| is_null(b) || declares_type(b))
                    }
                });
            if !redundant {
                parts.push(Part::Own(schema));
            }
        }
        let mut seen = HashSet::new();
        parts.retain(|part| seen.insert(part.key()));
        parts
    }

    /// The members of a union that are types: without `null` and those that only require
    /// properties of the schema around them.
    fn branches(&mut self, schema: &'a Value, key: &str) -> Vec<&'a Value> {
        let members = array(schema, key);
        let conditions = |v: &Value| {
            v.as_object().is_some_and(|map| {
                map.contains_key("required")
                    && map
                        .keys()
                        .all(|k| matches!(k.as_str(), "required" | "description" | "title"))
            })
        };
        if !members.is_empty() && members.iter().any(conditions) {
            if self.checker.is_none() {
                self.warn(format!("`{key}` with `required` alone is not checked"));
            }
            if members.iter().all(conditions) {
                return Vec::new();
            }
        }
        members.iter().filter(|member| !is_null(member)).collect()
    }

    fn expand(&mut self, part: Part<'a>) -> Expanded<'a> {
        let mut out = Expanded::default();
        self.expand_into(part, &mut out, &mut Vec::new());
        out
    }

    fn expand_into(&mut self, part: Part<'a>, out: &mut Expanded<'a>, via: &mut Vec<DefId>) {
        match part {
            Part::Own(schema) => out.own.push(schema),
            Part::Union(schema, key) => out.unions.push(Union {
                branches: self.branches(schema, key),
                any_of: key == "anyOf" && schema.get(EXCLUSIVE).is_none(),
                via: via.clone(),
            }),
            Part::Full(schema) => {
                if out.seen.contains(&std::ptr::from_ref(schema)) {
                    return;
                }
                out.seen.push(schema);
                if let Some(target) = reference(schema)
                    && self.plain_ref(schema)
                {
                    if let Some(id) = self.resolve(target) {
                        out.refs.push(id);
                        if let Some(schema) = self.slots[id.0].schema {
                            via.push(id);
                            self.expand_into(Part::Full(schema), out, via);
                            via.pop();
                        }
                    }
                    return;
                }
                for part in self.parts(schema) {
                    self.expand_into(part, out, via);
                }
            }
        }
    }

    /// Leave out the unions with a branch that holds anyway: `A and (A or B)` is `A`.
    ///
    /// So it is for the subtypes of a base that lists them, `S: allOf [Base]` and
    /// `Base: oneOf [S, T]`, which would lead back to each other without end.
    ///
    /// `held` are the schemas a value satisfies next to the expanded ones.
    fn absorb(&mut self, expanded: &mut [Expanded<'a>], whole: &'a Value, held: &[*const Value]) {
        if expanded.iter().all(|e| e.unions.is_empty()) {
            return;
        }
        let mut seen: Vec<*const Value> = vec![whole];
        seen.extend(expanded.iter().flat_map(|e| &e.seen));
        for expanded in expanded {
            let mut circular: Vec<DefId> = Vec::new();
            for union in std::mem::take(&mut expanded.unions) {
                let branches = union.branches.iter().map(|b| self.definition(b));
                let branches: Vec<_> = branches.collect();
                if !branches.iter().any(|branch| seen.contains(branch)) {
                    let Some(branch) = branches.iter().find(|branch| held.contains(branch)) else {
                        expanded.unions.push(union);
                        continue;
                    };
                    self.assumed.insert(*branch);
                }
                // The definitions after the branch, if it leads to the union itself.
                let schema = |id: &DefId| self.slots[id.0].schema.map(std::ptr::from_ref);
                let branch = |id: &DefId| schema(id).is_some_and(|s| branches.contains(&s));
                let start = union.via.iter().rposition(branch).map_or(0, |i| i + 1);
                circular.extend(&union.via[start..]);
            }
            // They are unions, so no class can come from them. Lowered now, they would find the
            // branch unfinished.
            expanded.refs.retain(|id| !circular.contains(id));
        }
    }

    /// The schema at the end of a chain of references.
    fn definition(&self, mut schema: &'a Value) -> *const Value {
        for _ in 0..self.slots.len() {
            let target = reference(schema).filter(|_| self.plain_ref(schema));
            let id = target.and_then(|target| {
                let id = self.by_ref.get(target);
                id.or_else(|| self.by_ref.get(&normalize_ref(target)))
            });
            match id.and_then(|id| self.slots[id.0].schema) {
                Some(next) => schema = next,
                None => break,
            }
        }
        schema
    }

    /// Whether every part allows `null`, and at least one says so.
    fn null_in_all(&mut self, parts: &[Part<'a>]) -> bool {
        let mut verdicts = parts.iter().map(|part| match part {
            Part::Full(schema) => self.null_verdict(schema, &mut HashSet::new()),
            Part::Own(schema) => own_null_verdict(schema),
            Part::Union(schema, key) => self.union_null_verdict(schema, key, &mut HashSet::new()),
        });
        let mut said = false;
        verdicts.all(|verdict| {
            said |= verdict == Some(true);
            verdict != Some(false)
        }) && said
    }

    /// Whether a schema allows `null`; `None` if it doesn't say anything about types.
    fn null_verdict(
        &mut self,
        schema: &'a Value,
        seen: &mut HashSet<*const Value>,
    ) -> Option<bool> {
        // In a circle, the other members decide.
        if !seen.insert(schema) {
            return None;
        }
        if schema.get("nullable") == Some(&Value::Bool(true)) {
            return Some(true);
        }
        let mut verdicts = Vec::new();
        if let Some(target) = reference(schema) {
            let target = self.resolve(target).and_then(|id| self.slots[id.0].schema);
            verdicts.push(target.and_then(|target| self.null_verdict(target, seen)));
            if self.plain_ref(schema) {
                return verdicts[0];
            }
        }
        verdicts.push(own_null_verdict(schema));
        for member in array(schema, "allOf") {
            verdicts.push(self.null_verdict(member, seen));
        }
        for key in ["anyOf", "oneOf"] {
            verdicts.push(self.union_null_verdict(schema, key, seen));
        }
        verdicts
            .into_iter()
            .flatten()
            .reduce(|all, verdict| all && verdict)
    }

    fn union_null_verdict(
        &mut self,
        schema: &'a Value,
        key: &str,
        seen: &mut HashSet<*const Value>,
    ) -> Option<bool> {
        let members = array(schema, key).iter();
        let verdicts: Vec<_> = members.map(|m| self.null_verdict(m, seen)).collect();
        if verdicts.contains(&Some(true)) {
            Some(true)
        } else if verdicts.contains(&None) {
            None
        } else {
            verdicts.first().map(|_| false)
        }
    }

    // ---- lowering

    fn lower(&mut self, schema: &'a Value, target: &Target) -> Ty {
        let mut asked = std::mem::take(&mut self.asked);
        let ty = match schema {
            Value::Bool(true) => return Ty::ANY,
            Value::Object(_) => {
                self.check_keywords(schema);
                if is_null(schema) {
                    Ty::Atom(Atom::None)
                } else {
                    let mut parts = self.parts(schema);
                    if let Target::Def(id) = target {
                        parts = self.without_self(parts, *id);
                    }
                    asked.extend(self.needed(&[Part::Full(schema)]));
                    self.asked = asked;
                    self.lower_parts(parts, schema, target, &[])
                }
            }
            _ => {
                if let Some(checker) = &mut self.checker
                    && schema.is_boolean()
                {
                    return Ty::ANY.checked(vec![checker.never()]);
                }
                self.warn("not a schema that accepts values: accepts anything");
                return Ty::ANY;
            }
        };
        let ty = if allows_null(schema) {
            ty.nullable()
        } else {
            ty
        };
        let needed = self.needed(&[Part::Full(schema)]);
        self.with_missing(ty, needed, target)
    }

    /// `held`: the schemas a value satisfies that the parts don't show, see [`Self::absorb`].
    fn lower_parts(
        &mut self,
        mut parts: Vec<Part<'a>>,
        whole: &'a Value,
        target: &Target,
        held: &[*const Value],
    ) -> Ty {
        let given = std::mem::take(&mut self.given);
        let asked = std::mem::take(&mut self.asked);
        if self.depth >= MAX_DEPTH {
            self.warn("nested too deeply: accepts anything");
            return Ty::ANY;
        }
        let mut seen = HashSet::new();
        parts.retain(|part| seen.insert(part.key()));
        if parts.is_empty() {
            return Ty::ANY;
        }
        if let [Part::Full(part)] = parts[..]
            && self.plain_ref(part)
            && let Some(reference) = reference(part)
        {
            return self.resolve(reference).map_or(Ty::ANY, Ty::Named);
        }
        let mut checks = self.needed(&parts);
        let same_or_null = self.allow_null(checks.clone());
        let more = |check: &CheckId| !checks.contains(check) && !same_or_null.contains(check);
        let asked: Vec<CheckId> = asked.into_iter().filter(more).collect();
        checks.extend(asked);
        checks.retain(|check| !given.contains(check));
        let key: Key = (parts.iter().map(Part::key).collect(), checks);
        if let Some((known, warnings)) = self.memo.get(&key) {
            if let Some(heard) = self.heard.last_mut() {
                heard.extend(warnings);
            }
            return known.clone();
        }
        if let Some(id) = self.circle(&key) {
            return Ty::Named(id);
        }
        // What is taken for granted here may not hold where it comes again.
        if held.is_empty() {
            let name = self.target_name(target);
            self.running.insert(key.clone(), (None, name));
        }
        self.depth += 1;
        self.heard.push(Vec::new());
        let ty = match parts[..] {
            [Part::Full(part)] => {
                self.asked.clone_from(&key.1);
                self.lower(part, target)
            }
            [Part::Own(own)] if !is_object(own) => self.lower_simple(own, target),
            [Part::Union(schema, union)] => {
                let branches = self.branches(schema, union);
                let exclusive = schema.get(EXCLUSIVE).and_then(Value::as_bool);
                let any_of = union == "anyOf" && exclusive.is_none();
                let ty = self.lower_union(&branches, any_of, tag(schema), target);
                if exclusive == Some(false) {
                    // There is nothing to find out about the members.
                    self.one_of.pop();
                }
                ty
            }
            _ => {
                let ty = self.lower_conjunction(&parts, whole, target, &key, held);
                // The types of the parts are combined without `null`, which all have to allow.
                if self.null_in_all(&parts) {
                    ty.nullable()
                } else {
                    ty
                }
            }
        };
        self.depth -= 1;
        let mut ty = self.with_missing(ty, key.1.clone(), target);
        let heard = self.heard();
        if let Some((Some(id), _)) = self.running.remove(&key) {
            self.slots[id.0].def.body = Body::Alias(ty);
            self.slots[id.0].warned.extend(&heard);
            ty = Ty::Named(id);
        }
        if !self.assumes(held) {
            self.memo.insert(key, (ty.clone(), heard));
        }
        ty
    }

    /// The alias for a type that is being made and has itself in it, as `list[...]` of a schema
    /// that is combined with others can have. Without one there would be no end.
    fn circle(&mut self, key: &Key) -> Option<DefId> {
        let (known, name) = self.running.get(key)?;
        if known.is_some() {
            return *known;
        }
        let name = self.names.take(&name.clone());
        let id = self.add_slot(None, name);
        self.running.get_mut(key).expect("found above").0 = Some(id);
        Some(id)
    }

    /// Whether a type may only be right where these schemas hold.
    fn assumes(&self, held: &[*const Value]) -> bool {
        held.iter().any(|schema| self.assumed.contains(schema))
    }

    fn lower_union(
        &mut self,
        branches: &[&'a Value],
        any_of: bool,
        tag: Option<String>,
        target: &Target,
    ) -> Ty {
        let types = branches.iter().enumerate().map(|(i, branch)| {
            let name = self.variant_name(branch, i, target);
            self.lower(branch, &Target::Inline(name))
        });
        let types: Vec<Ty> = types.collect();
        if any_of {
            self.any_of.push(types.clone());
        } else {
            self.one_of.push(types.clone());
        }
        Ty::union(types, tag)
    }

    /// A name for an inline member of a union: its title, its tag or a number.
    fn variant_name(&self, branch: &Value, index: usize, target: &Target) -> String {
        let parent = self.target_name(target);
        if let Some(title) = branch.get("title").and_then(Value::as_str) {
            let title = pascal_case(title);
            if !title.is_empty() && title.len() <= 60 {
                let title = TypeNames::candidate(&title);
                let free = self.names.is_free(&title);
                return if free {
                    title
                } else {
                    format!("{parent}{title}")
                };
            }
        }
        let tag = branch
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|props| {
                let required = array(branch, "required");
                props
                    .iter()
                    .filter(|(k, _)| required.iter().any(|r| r == *k))
                    .find_map(|(_, p)| match (p.get("const"), array(p, "enum")) {
                        (Some(Value::String(tag)), _) | (None, [Value::String(tag)]) => {
                            Some(pascal_case(tag)).filter(|tag| !tag.is_empty())
                        }
                        _ => None,
                    })
            });
        match tag {
            Some(tag) => format!("{parent}{tag}"),
            None => format!("{parent}Variant{}", index + 1),
        }
    }

    fn target_name(&self, target: &Target) -> String {
        match target {
            Target::Def(id) => self.slots[id.0].def.name.clone(),
            Target::Inline(name) => name.clone(),
        }
    }

    fn lower_conjunction(
        &mut self,
        parts: &[Part<'a>],
        whole: &'a Value,
        target: &Target,
        key: &Key,
        held: &[*const Value],
    ) -> Ty {
        let mut expanded: Vec<Expanded> = parts.iter().map(|part| self.expand(*part)).collect();
        self.absorb(&mut expanded, whole, held);
        for id in expanded.iter().flat_map(|e| e.refs.clone()) {
            self.ensure(id);
        }
        if expanded.iter().any(|e| !e.unions.is_empty()) {
            let held = held.iter().chain(expanded.iter().flat_map(|e| &e.seen));
            let held: Vec<_> = held.copied().chain([std::ptr::from_ref(whole)]).collect();
            return self.distribute(parts, &expanded, whole, target, &held);
        }
        let own: Vec<&Value> = expanded
            .iter()
            .flat_map(|e| e.own.iter().copied())
            .collect();
        match (
            own.iter().any(|v| is_object(v)),
            own.iter().any(|v| is_scalar(v)),
        ) {
            (true, true) => {
                self.warn("`allOf` of objects and other types: accepts anything");
                Ty::ANY
            }
            (true, false) => {
                let mut constants = parts
                    .iter()
                    .zip(&expanded)
                    // Definitions have warnings of their own.
                    .filter(|(part, _)| {
                        !matches!(part, Part::Full(v) if reference(v).is_some() && self.plain_ref(v))
                    })
                    .flat_map(|(_, e)| &e.own);
                if self.checker.is_none()
                    && constants.any(|v| v.get("const").or_else(|| v.get("enum")).is_some())
                {
                    self.warn(OBJECTS_NOT_CHECKED);
                }
                let plan = match self.plan_object(parts, &expanded) {
                    ObjectPlan::Dict(mut shape)
                        if matches!(target, Target::Def(_)) && shape.has_no_properties(&own) =>
                    {
                        // Without any field, what is in it would be lost.
                        shape.extra = ExtraSchema::Allow;
                        ObjectPlan::Class { base: None, shape }
                    }
                    plan => plan,
                };
                // The memo is never asked about no parts.
                let parts = if self.assumes(held) { &[][..] } else { &key.0 };
                let key = (parts.to_vec(), key.1.clone());
                self.lower_object(plan, whole, target, &key)
            }
            (false, _) => {
                let (merged, lost) = merge(&own);
                lost.into_iter().for_each(|message| self.warn(message));
                let known = self.merging.iter().find(|known| ***known == merged);
                let merged = known.copied().unwrap_or_else(|| self.arena.alloc(merged));
                self.merging.push(merged);
                let ty = self.lower_simple(merged, target);
                self.merging.pop();
                ty
            }
        }
    }

    /// `A and (B or C)` → `(A and B) or (A and C)`.
    fn distribute(
        &mut self,
        parts: &[Part<'a>],
        expanded: &[Expanded<'a>],
        whole: &'a Value,
        target: &Target,
        held: &[*const Value],
    ) -> Ty {
        let given = self.needed(parts);
        let mut fixed: Vec<Part> = Vec::new();
        let mut unions: Vec<&Vec<&'a Value>> = Vec::new();
        for (part, expanded) in parts.iter().zip(expanded) {
            if expanded.unions.is_empty() {
                fixed.push(*part);
            } else {
                fixed.extend(expanded.own.iter().map(|own| Part::Own(own)));
                unions.extend(expanded.unions.iter().map(|union| &union.branches));
            }
        }
        let count = unions
            .iter()
            .map(|u| u.len())
            .try_fold(1usize, usize::checked_mul);
        // A single union, however large, isn't multiplied.
        if unions.len() > 1 && count.is_none_or(|count| count > MAX_COMBINATIONS) {
            self.warn("too many combinations of unions: accepts anything");
            return Ty::ANY;
        }
        let mut combinations: Vec<Vec<&'a Value>> = vec![Vec::new()];
        for union in unions {
            combinations = combinations
                .iter()
                .flat_map(|chosen| {
                    union
                        .iter()
                        .map(|branch| chosen.iter().copied().chain([*branch]).collect())
                })
                .collect();
        }
        self.combinations += combinations.len();
        if self.combinations > MAX_ALL_COMBINATIONS {
            self.warn("too many combinations of unions in the document: accepts anything");
            return Ty::ANY;
        }
        let types = combinations.iter().enumerate().map(|(i, branches)| {
            let name = self.combination_name(branches, i, target);
            let mut parts = fixed.clone();
            for branch in branches {
                if is_substantive(branch) || has_combinators(branch) || reference(branch).is_some()
                {
                    self.check_member(branch);
                    parts.push(Part::Full(branch));
                }
            }
            // `type: object` around branches that are objects themselves.
            if parts
                .iter()
                .any(|p| matches!(p, Part::Full(v) if declares_type(v)))
            {
                parts.retain(|p| !matches!(p, Part::Own(v) if only_type(v)));
            }
            self.given.clone_from(&given);
            self.lower_parts(parts, whole, &Target::Inline(name), held)
        });
        let types: Vec<Ty> = types.collect();
        if expanded.iter().flat_map(|e| &e.unions).any(|u| u.any_of) {
            self.any_of.push(types.clone());
        } else {
            self.one_of.push(types.clone());
        }
        let ty = Ty::union(types, tag(whole));
        let mut checks = Vec::new();
        if ty == Ty::ANY
            && let Some(checker) = &mut self.checker
        {
            // The checks for each combination are gone with their types.
            for own in expanded.iter().flat_map(|e| &e.own) {
                checks.extend(checker.without_type(own, None));
            }
        }
        ty.checked(checks)
    }

    fn combination_name(&self, branches: &[&Value], index: usize, target: &Target) -> String {
        if let [branch] = branches {
            if let Some(reference) = reference(branch) {
                let unresolved = self.document.unresolved_index(reference);
                let reference =
                    unresolved.map_or(reference, |i| &self.document.unresolved()[i].text);
                if !reference.contains('#') {
                    let name = self.document.words(reference);
                    return format!("{}{}", self.target_name(target), pascal_case(&name));
                }
                let last = reference.rsplit('/').next().unwrap_or_default();
                return format!(
                    "{}{}",
                    self.target_name(target),
                    pascal_case(&unescape(last))
                );
            }
            return self.variant_name(branch, index, target);
        }
        format!("{}Variant{}", self.target_name(target), index + 1)
    }

    // ---- objects

    fn shape(&self, schemas: &[&'a Value]) -> Shape<'a> {
        let mut props: IndexMap<&str, Vec<&Value>> = IndexMap::new();
        let mut required = IndexSet::new();
        let mut extra = ExtraSchema::Unspecified;
        let mut count: Vec<Constraint> = Vec::new();
        for schema in schemas {
            for limit in length(schema, "minProperties", "maxProperties") {
                let known = count.iter_mut().find_map(|known| match (known, &limit) {
                    (Constraint::Length(known, value), Constraint::Length(name, _))
                        if known == name =>
                    {
                        Some(value)
                    }
                    _ => None,
                });
                match (known, &limit) {
                    (Some(value), Constraint::Length("min_length", own)) => {
                        *value = (*value).max(*own);
                    }
                    (Some(value), Constraint::Length(_, own)) => *value = (*value).min(*own),
                    _ => count.push(limit),
                }
            }
            if let Some(own) = schema.get("properties").and_then(Value::as_object) {
                for (name, property) in own {
                    let known = props.entry(name).or_default();
                    if !known.contains(&property) {
                        known.push(property);
                    }
                }
            }
            required.extend(array(schema, "required").iter().filter_map(Value::as_str));
            let own = schema.get("additionalProperties");
            let own = own.or_else(|| {
                schema
                    .get("unevaluatedProperties")
                    .filter(|_| !self.evaluates_unknown(schema, true, &mut Vec::new()))
            });
            // The names of these are patterns, which no field can have.
            let patterns = schema
                .get("patternProperties")
                .is_some_and(|p| p != &Value::Object(Map::new()));
            extra = extra.and(match own {
                _ if patterns => ExtraSchema::Allow,
                None => ExtraSchema::Unspecified,
                Some(Value::Bool(false)) => ExtraSchema::Forbid,
                Some(Value::Object(map)) if !map.is_empty() => {
                    ExtraSchema::Typed(own.into_iter().collect())
                }
                Some(_) => ExtraSchema::Allow,
            });
        }
        Shape {
            props,
            required,
            extra,
            count,
        }
    }

    /// Whether other keywords of a schema may allow properties that can't be told from it alone:
    /// then nothing is known about its `unevaluatedProperties`.
    fn evaluates_unknown<'s>(
        &'s self,
        schema: &'s Value,
        outermost: bool,
        seen: &mut Vec<*const Value>,
    ) -> bool {
        if seen.contains(&std::ptr::from_ref(schema)) {
            return false;
        }
        seen.push(schema);
        let has = |key: &str| schema.get(key).is_some();
        let open = |key: &str| schema.get(key).is_some_and(|v| v != &Value::Bool(false));
        let nested = ["allOf", "oneOf", "anyOf"]
            .iter()
            .flat_map(|key| array(schema, key));
        let target = reference(schema).map(|r| self.document.resolve(&normalize_ref(r)));
        CONDITIONAL.iter().any(|key| has(key))
            || target == Some(None)
            || open("additionalProperties")
            || (open("unevaluatedProperties") && !outermost)
            // Several members may match, each with its own properties.
            || array(schema, "anyOf").iter().filter(|v| !is_null(v)).count() > 1
            || nested
                .chain(target.flatten())
                .any(|schema| self.evaluates_unknown(schema, false, seen))
    }

    fn plan_object(&mut self, parts: &[Part<'a>], expanded: &[Expanded<'a>]) -> ObjectPlan<'a> {
        let classes: Vec<Option<DefId>> = parts
            .iter()
            .map(|part| match part {
                Part::Full(schema) if self.plain_ref(schema) => {
                    let id = self.resolve(reference(schema)?)?;
                    self.class_of(id)
                }
                _ => None,
            })
            .collect();
        let all = |skip: Option<usize>| {
            let own = expanded
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != skip);
            let own: Vec<&Value> = own.flat_map(|(_, e)| e.own.iter().copied()).collect();
            self.shape(&own)
        };
        if classes.iter().flatten().count() == 1 {
            let index = classes.iter().position(Option::is_some).expect("counted");
            let base = classes[index].expect("found");
            let base_shape = self.shape(&expanded[index].own);
            let mut shape = all(Some(index));
            shape.props.retain(|name, own| {
                let known = base_shape.props.get(name);
                let narrower = known.is_none_or(|known| own.iter().any(|p| !known.contains(p)));
                narrower || (shape.required.contains(name) && !base_shape.required.contains(name))
            });
            for name in &shape.required {
                if !base_shape.required.contains(name) && base_shape.props.contains_key(name) {
                    shape.props.entry(name).or_default();
                }
            }
            shape.extra = shape.extra.in_subclass(&base_shape.extra);
            let same_extra = matches!(
                (&shape.extra, &base_shape.extra),
                (ExtraSchema::Unspecified, _)
                    | (ExtraSchema::Allow, ExtraSchema::Allow)
                    | (ExtraSchema::Forbid, ExtraSchema::Forbid)
            );
            if shape.props.is_empty() && same_extra {
                let known = |name: &str| {
                    base_shape.props.contains_key(name) || base_shape.required.contains(name)
                };
                let required = shape.required.iter().copied();
                return ObjectPlan::Same {
                    class: base,
                    required: required.filter(|name| !known(name)).collect(),
                    count: {
                        let mut count = shape.count;
                        count.retain(|limit| !base_shape.count.contains(limit));
                        count
                    },
                };
            }
            return ObjectPlan::Class {
                base: Some((base, base_shape)),
                shape,
            };
        }
        let shape = all(None);
        if shape.is_class() {
            ObjectPlan::Class { base: None, shape }
        } else {
            ObjectPlan::Dict(shape)
        }
    }

    fn lower_object(
        &mut self,
        plan: ObjectPlan<'a>,
        whole: &'a Value,
        target: &Target,
        key: &Key,
    ) -> Ty {
        let (base, shape) = match plan {
            ObjectPlan::Same {
                class,
                required,
                count,
            } => {
                let checks = self.unexpressed(&required, &count);
                return Ty::Named(class).checked(checks);
            }
            ObjectPlan::Dict(shape) => {
                let checks = self.unexpressed(&shape.required, &[]);
                let value = match shape.extra {
                    ExtraSchema::Typed(schemas) => self.lower_all(&schemas, target, "Value", "{}"),
                    _ => Ty::ANY,
                };
                return value.dict().constrained(shape.count).checked(checks);
            }
            ObjectPlan::Class { base, shape } => (base, shape),
        };
        self.heard.push(Vec::new());
        let mut checks = self.unexpressed(&[] as &[&str], &shape.count);
        let class = Class {
            base: base.as_ref().map(|(id, _)| *id),
            fields: Vec::new(),
            extra: Extra::Unspecified,
            kept: None,
            only_aliases: BTreeSet::new(),
            rivals: BTreeSet::new(),
            tag: None,
            checks: match &base {
                Some((base, _)) => self.missing(&Ty::Named(*base), key.1.clone(), target),
                None => key.1.clone(),
            },
            constants: Vec::new(),
        };
        let id = match target {
            Target::Def(id) => *id,
            Target::Inline(name) => {
                let name = self.names.take(name);
                let id = self.add_slot(None, name);
                self.slots[id.0].def.description = self.description(whole);
                self.slots[id.0].def.extras = self.extras([whole]);
                id
            }
        };
        self.slots[id.0].def.body = Body::Class(class.clone());
        // Known before its fields, which may lead back here.
        self.memo.insert(key.clone(), (Ty::Named(id), Vec::new()));
        let target = Target::Inline(self.slots[id.0].def.name.clone());

        let fields = shape.props.iter().map(|(name, own)| {
            let inherited = base.as_ref().and_then(|(_, shape)| shape.props.get(name));
            let mut schemas: Vec<&Value> = inherited.into_iter().flatten().copied().collect();
            schemas.extend(
                own.iter()
                    .filter(|p| !inherited.is_some_and(|i| i.contains(p))),
            );
            let required = shape.required.contains(name)
                || base
                    .as_ref()
                    .is_some_and(|(_, shape)| shape.required.contains(name));
            self.lower_field(name, &schemas, required, &target)
        });
        let fields = fields.collect();
        let known = |name: &str| {
            shape.props.contains_key(name)
                || base
                    .as_ref()
                    .is_some_and(|(_, shape)| shape.props.contains_key(name))
        };
        let undefined = shape.required.iter().filter(|name| !known(name));
        checks.extend(self.unexpressed(undefined, &[]));
        let extra = match shape.extra {
            ExtraSchema::Unspecified => Extra::Unspecified,
            ExtraSchema::Allow => Extra::Allow,
            ExtraSchema::Forbid => Extra::Forbid,
            ExtraSchema::Typed(schemas) => match self.lower_all(&schemas, &target, "Value", "{}") {
                Ty::Atom(Atom::Any) => Extra::Allow,
                ty => Extra::Typed(ty),
            },
        };
        checks.extend(&class.checks);
        let checks: IndexSet<CheckId> = checks.into_iter().collect();
        self.slots[id.0].def.body = Body::Class(Class {
            fields,
            extra,
            checks: checks.into_iter().collect(),
            ..class
        });
        let heard = self.heard();
        self.slots[id.0].warned.extend(heard);
        Ty::Named(id)
    }

    /// Checks, or else warnings, for required properties without a definition and for how many
    /// properties there may be.
    fn unexpressed<'n>(
        &mut self,
        undefined: impl IntoIterator<Item = &'n &'n str>,
        count: &[Constraint],
    ) -> Vec<CheckId> {
        let names: Vec<String> = undefined.into_iter().map(|name| (*name).into()).collect();
        if let Some(checker) = &mut self.checker {
            return checker.object(names, count);
        }
        for name in names {
            self.warn(format!(
                "required property {name:?} is not defined: not checked"
            ));
        }
        if !count.is_empty() {
            self.warn(COUNT_NOT_CHECKED);
        }
        Vec::new()
    }

    // ---- validators

    /// All checks that some parts ask for, with those of the schemas they refer to.
    fn needed(&mut self, parts: &[Part<'a>]) -> Vec<CheckId> {
        let mut found = IndexSet::new();
        if self.checker.is_some() {
            for part in parts {
                self.collect_checks(*part, false, &mut found, &mut HashSet::new());
            }
        }
        found.into_iter().collect()
    }

    /// `optional`: whether the caller allows `null` as well, with [`Self::allow_null`].
    fn collect_checks(
        &mut self,
        part: Part<'a>,
        optional: bool,
        found: &mut IndexSet<CheckId>,
        seen: &mut HashSet<(*const Value, bool)>,
    ) {
        let checker = self.checker.as_mut().expect("asked by `needed`");
        let schema = match part {
            Part::Own(schema) | Part::Union(schema, _) => {
                found.extend(checker.node(schema).checks);
                return;
            }
            Part::Full(schema) => schema,
        };
        if !schema.is_object() || !seen.insert((schema, optional)) {
            return;
        }
        let target = checker.target(schema);
        let optional = optional || is_nullable(schema);
        let mut inner = IndexSet::new();
        if reference(schema).is_none() || checker.has_siblings(schema) {
            found.extend(checker.node(schema).checks);
            for member in array(schema, "allOf") {
                self.collect_checks(Part::Full(member), optional, &mut inner, seen);
            }
            for key in ["anyOf", "oneOf"] {
                let members = array(schema, key);
                let mut types = members.iter().filter(|member| !is_null(member));
                if let (Some(member), None) = (types.next(), types.next()) {
                    let mut own = IndexSet::new();
                    let optional = optional || members.len() > 1;
                    self.collect_checks(Part::Full(member), optional, &mut own, seen);
                    if members.len() > 1 {
                        inner.extend(self.allow_null(own));
                    } else {
                        inner.extend(own);
                    }
                }
            }
        }
        if let Some(target) = target {
            self.collect_checks(Part::Full(target), optional, &mut inner, seen);
        }
        if is_nullable(schema) {
            found.extend(self.allow_null(inner));
        } else {
            found.extend(inner);
        }
    }

    fn allow_null(&mut self, checks: impl IntoIterator<Item = CheckId>) -> Vec<CheckId> {
        let Some(checker) = &mut self.checker else {
            return Vec::new();
        };
        let checks = checks.into_iter();
        checks
            .map(|check| checker.checks.allow_null(check))
            .collect()
    }

    /// The checks a type has already, or will have when it is complete.
    fn enforced(&mut self, ty: &Ty, target: &Target) -> HashSet<CheckId> {
        match ty {
            Ty::Checked(inner, checks) => {
                let mut found = self.enforced(inner, target);
                found.extend(checks);
                found
            }
            Ty::Nullable(inner) => {
                let found = self.enforced(inner, target);
                self.allow_null(found).into_iter().collect()
            }
            Ty::Constrained(inner, _) => self.enforced(inner, target),
            Ty::Named(id) => {
                let mut found = HashSet::new();
                let mut next = Some(*id);
                while let Some(id) = next {
                    let slot = &self.slots[id.0];
                    let class = slot.def.class();
                    next = class.and_then(|class| class.base);
                    found.extend(class.into_iter().flat_map(|class| &class.checks));
                    // The target is the one that is about to get them.
                    let done = !matches!(target, Target::Def(own) if *own == id);
                    if let Some(schema) = slot.schema.filter(|_| done) {
                        found.extend(self.needed(&[Part::Full(schema)]));
                    }
                }
                found
            }
            Ty::Union(union) => {
                let mut members = union.members.iter();
                let mut found = members.next().map(|ty| self.enforced(ty, target));
                for member in members {
                    let other = self.enforced(member, target);
                    found
                        .iter_mut()
                        .for_each(|f| f.retain(|c| other.contains(c)));
                }
                found.unwrap_or_default()
            }
            Ty::Atom(_)
            | Ty::Literal(_)
            | Ty::Members(_)
            | Ty::Own(..)
            | Ty::List(_)
            | Ty::Tuple(_)
            | Ty::Dict(_) => HashSet::new(),
        }
    }

    /// The checks that a type doesn't have.
    fn missing(&mut self, ty: &Ty, mut checks: Vec<CheckId>, target: &Target) -> Vec<CheckId> {
        if !checks.is_empty() {
            let mut enforced = self.enforced(ty, target);
            enforced.extend(self.allow_null(enforced.clone()));
            checks.retain(|check| !enforced.contains(check));
        }
        checks
    }

    /// Add the checks that a type doesn't have. A class got its own when it was made: here it may
    /// be one that others use, too.
    fn with_missing(&mut self, ty: Ty, checks: Vec<CheckId>, target: &Target) -> Ty {
        let missing = self.missing(&ty, checks, target);
        if let Some(checker) = &self.checker
            && !missing.is_empty()
        {
            let null = checker.checks.hold(&missing, &Value::Null);
            match (ty, null) {
                (Ty::Nullable(inner), Some(null)) => {
                    let ty = self.with_missing(*inner, missing, target);
                    if null { ty.nullable() } else { ty }
                }
                (Ty::Nullable(inner), None) => {
                    self.warn("whether `null` is valid takes too long to find out: accepted");
                    self.with_missing(*inner, missing, target).nullable()
                }
                (Ty::Atom(Atom::None), Some(true)) => Ty::Atom(Atom::None),
                (ty, _) => ty.checked(missing),
            }
        } else {
            ty
        }
    }

    /// Lower a schema inside another one.
    fn lower_inner(&mut self, schema: &'a Value, target: &Target, name: &str, path: &str) -> Ty {
        self.path.push(path.into());
        let name = format!("{}{name}", self.target_name(target));
        let ty = self.lower(schema, &Target::Inline(name.clone()));
        let ty = self.inline_enum(ty, &[schema], &name);
        self.path.pop();
        ty
    }

    /// The same for a value that several schemas are about, which all have to hold.
    fn lower_all(&mut self, schemas: &[&'a Value], target: &Target, name: &str, path: &str) -> Ty {
        if let [schema] = schemas {
            return self.lower_inner(schema, target, name, path);
        }
        self.path.push(path.into());
        let name = format!("{}{name}", self.target_name(target));
        for schema in schemas {
            self.check_member(schema);
        }
        let parts = schemas
            .iter()
            .filter(|s| !s.is_boolean())
            .map(|s| Part::Full(s))
            .collect();
        let whole = schemas[schemas.len() - 1];
        let ty = self.lower_parts(parts, whole, &Target::Inline(name.clone()), &[]);
        let ty = self.inline_enum(ty, schemas, &name);
        self.path.pop();
        if schemas.iter().all(|s| allows_null(s)) {
            ty.nullable()
        } else {
            ty
        }
    }

    fn lower_field(
        &mut self,
        wire: &str,
        schemas: &[&'a Value],
        required: bool,
        target: &Target,
    ) -> Field {
        let name = pascal_case(wire);
        let name = if name.is_empty() { "Field" } else { &name };
        let ty = match self.own_type(schemas) {
            Some(ty) => ty,
            None => self.lower_all(schemas, target, name, &format!(".{wire}")),
        };
        // "Never set": the field can only be left out.
        let ty = match ty {
            Ty::Constrained(_, constraints) if !required && impossible(&constraints) => {
                Ty::Atom(Atom::None)
            }
            ty => ty,
        };
        let last = |key: &str| schemas.iter().rev().find_map(|schema| schema.get(key));
        let default = match last("default") {
            _ if required => Default::Required,
            None => Default::Missing,
            Some(value) => Default::Value(value.clone()),
        };
        Field {
            wire: wire.into(),
            name: last(FIELD_NAME)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            ty,
            default,
            description: schemas
                .iter()
                .rev()
                .find_map(|schema| self.description(schema)),
            deprecated: last("deprecated") == Some(&Value::Bool(true)),
            extras: self.extras(schemas.iter().copied()),
        }
    }

    // ---- enum classes

    /// Make a definition an enum class if it is one. Next to other types, the class gets a name
    /// of its own.
    fn enum_definition(&mut self, ty: Ty, schema: &'a Value, id: DefId) -> Ty {
        let ty = self.without_enum_checks(ty);
        let (null, inner) = match &ty {
            Ty::Nullable(inner) => (true, &**inner),
            ty => (false, ty),
        };
        let Ty::Literal(values) = inner else {
            let name = format!("{}Enum", self.slots[id.0].def.name);
            return self.inline_enum(ty, &[schema], &name);
        };
        let key = (vec![std::ptr::from_ref(schema)], values.clone());
        if !self.options.enum_classes || !has_class(values) || self.enums.contains_key(&key) {
            return self.inline_enum(ty, &[schema], "");
        }
        let class = EnumClass::new(values.clone(), &given_names(self.enum_schemas(&[schema])));
        self.slots[id.0].def.body = Body::Enum(class);
        self.enums.insert(key, id);
        if null {
            Ty::Named(id).nullable()
        } else {
            Ty::Named(id)
        }
    }

    /// Leave out the checks that only keep `true` from being 1 if an `IntEnum` is made of the
    /// type: it takes `true` for 1 as `int` does, and `"1"` as well.
    fn without_enum_checks(&self, ty: Ty) -> Ty {
        match (ty, &self.checker) {
            (Ty::Nullable(inner), _) => self.without_enum_checks(*inner).nullable(),
            (Ty::Checked(inner, mut checks), Some(checker)) if self.options.enum_classes => {
                if let Ty::Literal(values) = &*inner
                    && has_class(values)
                    && values.iter().all(Value::is_i64)
                {
                    checks.retain(|check| !checker.checks.only_lists(*check, values));
                }
                inner.checked(checks)
            }
            (ty, _) => ty,
        }
    }

    /// Replace the `Literal` in the type of some schemas by an enum class. The same schemas have
    /// the same class.
    fn inline_enum(&mut self, ty: Ty, schemas: &[&'a Value], name: &str) -> Ty {
        match ty {
            _ if !self.options.enum_classes => ty,
            Ty::Nullable(inner) => self.inline_enum(*inner, schemas, name).nullable(),
            Ty::Checked(..) => match self.without_enum_checks(ty) {
                Ty::Checked(inner, checks) => {
                    self.inline_enum(*inner, schemas, name).checked(checks)
                }
                ty => self.inline_enum(ty, schemas, name),
            },
            Ty::Union(mut union) => {
                let members = union.members.into_iter();
                let members = members.map(|ty| self.inline_enum(ty, schemas, name));
                union.members = members.collect();
                Ty::Union(union)
            }
            Ty::Literal(values) if has_class(&values) => {
                let pointers = schemas.iter().map(|schema| std::ptr::from_ref(*schema));
                let key = (pointers.collect(), values);
                if let Some(known) = self.enums.get(&key) {
                    return Ty::Named(*known);
                }
                let schemas = self.enum_schemas(schemas);
                // All values of an enum that is referred to: no class of its own.
                let known = schemas.iter().find_map(|schema| {
                    let id = *self.by_ref.get(&normalize_ref(reference(schema)?))?;
                    let Body::Enum(class) = &self.slots[id.0].def.body else {
                        return None;
                    };
                    let same = class.values.len() == key.1.len()
                        && key.1.iter().all(|value| class.values.contains(value));
                    same.then_some(id)
                });
                let id = known.unwrap_or_else(|| {
                    let class = EnumClass::new(key.1.clone(), &given_names(schemas));
                    let name = self.names.take(name);
                    let id = self.add_slot(None, name);
                    self.slots[id.0].def.body = Body::Enum(class);
                    id
                });
                self.enums.insert(key, id);
                Ty::Named(id)
            }
            ty => ty,
        }
    }

    /// Some schemas and those that their values may come from.
    fn enum_schemas(&self, schemas: &[&'a Value]) -> Vec<&'a Value> {
        let mut found: Vec<&Value> = schemas.to_vec();
        let mut next = 0;
        while let Some(schema) = found.get(next).copied() {
            let combined = ["allOf", "anyOf", "oneOf"].iter();
            let combined = combined.flat_map(|key| array(schema, key));
            let referred = reference(schema).and_then(|target| self.document.resolve(target));
            for schema in combined.chain(referred) {
                if !found.iter().any(|known| std::ptr::eq(*known, schema)) {
                    found.push(schema);
                }
            }
            next += 1;
        }
        found
    }

    // ---- everything else

    fn check_keywords(&mut self, schema: &'a Value) {
        let Some(map) = schema.as_object() else {
            return;
        };
        self.check_replaced(schema);
        if let Some(checker) = &mut self.checker
            && (reference(schema).is_none() || checker.has_siblings(schema))
        {
            self.warn_invalid(map);
            let checker = self.checker.as_mut().expect("matched");
            let warnings = checker.node(schema).warnings;
            let open = checker.leaves_unevaluated(schema, "unevaluatedProperties");
            warnings.into_iter().for_each(|message| self.warn(message));
            if open && self.evaluates_unknown(schema, true, &mut Vec::new()) {
                self.warn("`unevaluatedProperties` next to conditions is not checked");
            }
            for member in array(schema, "allOf") {
                self.check_member(member);
            }
            return;
        }
        // Most schemas have none of them: one pass instead of a lookup for each.
        let checked = |(key, value): (&String, &Value)| {
            let key = key.as_str();
            CHECKED.contains(&key) || UNSUPPORTED.contains(&key) || !is_valid(key, value)
        };
        if !map.iter().any(checked) {
            return;
        }
        self.warn_invalid(map);
        for keyword in UNSUPPORTED
            .iter()
            .filter(|keyword| map.contains_key(**keyword))
        {
            self.warn(format!("`{keyword}` is not checked"));
        }
        if map
            .get("unevaluatedProperties")
            .is_some_and(|v| v != &Value::Bool(true))
            && !map.contains_key("additionalProperties")
            && self.evaluates_unknown(schema, true, &mut Vec::new())
        {
            self.warn("`unevaluatedProperties` next to conditions is not checked");
        }
        if map
            .get("unevaluatedItems")
            .is_some_and(|v| v != &Value::Bool(true))
        {
            self.warn("`unevaluatedItems` is not checked");
        }
        if array(schema, "allOf").contains(&Value::Bool(false)) {
            self.warn("`allOf` with `false` is not checked");
        }
        if map.get("uniqueItems") == Some(&Value::Bool(true)) {
            self.warn("`uniqueItems` is not checked");
        }
        if map
            .get("patternProperties")
            .is_some_and(|p| p != &Value::Object(Map::new()))
        {
            self.warn("`patternProperties` is not checked");
        }
        // Members of `allOf` become a part of this type; those with a name have their own warnings.
        for member in array(schema, "allOf") {
            self.check_member(member);
        }
    }

    fn warn_invalid(&mut self, schema: &Map<String, Value>) {
        // In YAML, a keyword without a value is `null`.
        for (key, value) in schema
            .iter()
            .filter(|(key, value)| !value.is_null() && !is_valid(key, value))
        {
            self.warn(format!("`{key}` can't be {value}: not checked"));
        }
    }

    /// Check a schema that becomes a part of a type; one with a name has warnings of its own.
    fn check_member(&mut self, schema: &'a Value) {
        if reference(schema).is_none() || !self.plain_ref(schema) {
            self.check_keywords(schema);
        }
    }

    fn lower_simple(&mut self, schema: &'a Value, target: &Target) -> Ty {
        let values = match (schema.get("const"), schema.get("enum")) {
            (Some(value), _) => Some(std::slice::from_ref(value)),
            (None, Some(Value::Array(values))) => Some(values.as_slice()),
            _ => None,
        };
        if let Some(values) = values {
            let permits = permits(schema);
            let permitted = values.iter().filter(|v| v.is_null() || permits(v));
            let mut permitted: Vec<Value> = permitted.cloned().collect();
            if permitted.iter().all(Value::is_null) && permitted.len() < values.len() {
                self.warn("no value of `enum` or `const` matches the keywords next to it: these are not checked");
                permitted = values.to_vec();
            }
            if let Some(literal) = self.lower_literal(&permitted, schema) {
                // `permits` doesn't look at this one.
                let checks = match (&mut self.checker, schema.get("multipleOf")) {
                    (Some(checker), Some(value @ Value::Number(step)))
                        if is_valid("multipleOf", value) =>
                    {
                        vec![checker.multiple_of(step)]
                    }
                    _ => Vec::new(),
                };
                return literal.checked(checks);
            }
        }
        let types = schema.get("type").map(type_names).unwrap_or_default();
        let types: Vec<&str> = types.into_iter().filter(|name| *name != "null").collect();
        if types.is_empty() {
            // Without a type, the keywords of one type don't exclude values of others. Arrays are
            // an exception: `items` without `type: array` is an oversight in practice.
            let array = schema.get("items").is_some() || schema.get("prefixItems").is_some();
            if array {
                return self.lower_array(schema, target);
            }
            let ignored = SUBSTANTIVE.iter().filter(|key| {
                !matches!(**key, "type" | "enum" | "const") && schema.get(**key).is_some()
            });
            for key in ignored {
                if self
                    .checker
                    .as_ref()
                    .is_none_or(|checker| !checker.covers(schema, key))
                {
                    self.warn(format!("`{key}` without a `type` is not checked"));
                }
            }
            let checker = self.checker.as_mut();
            let checks = checker.map(|checker| checker.without_type(schema, None));
            return Ty::ANY.checked(checks.unwrap_or_default());
        }
        let own = self.format_type(schema, &types);
        let types = types.iter().map(|name| match &own {
            Some((own, formatted)) if formatted.contains(name) => own.clone(),
            _ => self.lower_type(name, schema, target),
        });
        let types = types.collect();
        Ty::union(types, None)
    }

    fn lower_type(&mut self, name: &str, schema: &'a Value, target: &Target) -> Ty {
        match name {
            "string" => self.lower_string(schema),
            "integer" => {
                let mut checks = Vec::new();
                if let Some(Value::Number(step)) = schema.get("multipleOf")
                    && let Some(number) = step
                        .as_f64()
                        .filter(|step| *step > 0.0 && step.fract() != 0.0)
                    && !says_nothing_about_integers(number)
                {
                    match &mut self.checker {
                        Some(checker) => checks.push(checker.multiple_of(step)),
                        None => {
                            self.warn(format!("`multipleOf: {step}` of an integer is not checked"));
                        }
                    }
                }
                Ty::Atom(Atom::Int)
                    .constrained(bounds(schema, true))
                    .checked(checks)
            }
            "number" => {
                let decimal =
                    self.options.formats && schema.get("format").is_some_and(|f| f == "decimal");
                let atom = if decimal {
                    Atom::NumberDecimal
                } else {
                    Atom::Float
                };
                Ty::Atom(atom).constrained(bounds(schema, false))
            }
            "boolean" => Ty::Atom(Atom::Bool),
            "array" => self.lower_array(schema, target),
            "object" => {
                let plan = self.plan_object(
                    &[Part::Own(schema)],
                    &[Expanded {
                        own: vec![schema],
                        ..Expanded::default()
                    }],
                );
                // One of several types: not what the memo entry of the whole schema is about.
                self.lower_object(
                    plan,
                    schema,
                    &Target::Inline(self.target_name(target)),
                    &Key::default(),
                )
            }
            other => {
                self.warn(format!("unknown type {other:?}: accepts anything"));
                Ty::ANY
            }
        }
    }

    /// `None` if the values can't be a `Literal`; then the type around them is used.
    fn lower_literal(&mut self, values: &[Value], schema: &Value) -> Option<Ty> {
        let string = schema
            .get("type")
            .is_some_and(|t| type_names(t) == ["string"]);
        let mut literals: IndexSet<Value> = IndexSet::new();
        for value in values {
            let value = match value {
                Value::Null => continue,
                // Unquoted values in YAML.
                Value::Number(_) | Value::Bool(_) if string => Value::String(value.to_string()),
                Value::Number(number) if number.is_f64() => {
                    if self.checker.is_none() {
                        self.warn("`enum` with fractional numbers is not checked");
                    }
                    return None;
                }
                Value::Array(_) | Value::Object(_) => {
                    if self.checker.is_none() {
                        self.warn(OBJECTS_NOT_CHECKED);
                    }
                    return None;
                }
                other => other.clone(),
            };
            literals.insert(value);
        }
        if literals.is_empty() {
            let null = values.contains(&Value::Null);
            if !null && self.checker.is_none() {
                self.warn("an empty `enum` is not checked");
            }
            return null.then_some(Ty::Atom(Atom::None));
        }
        Some(Ty::Literal(literals.into_iter().collect()))
    }

    fn lower_string(&mut self, schema: &Value) -> Ty {
        let format = schema.get("format").and_then(Value::as_str);
        let atom = match format {
            Some(format) if self.options.formats => format_atom(format).unwrap_or(Atom::Str),
            Some("binary") => Atom::Bytes,
            _ => Atom::Str,
        };
        let mut constraints = length(schema, "minLength", "maxLength");
        if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
            constraints.push(Constraint::Pattern(pattern.into()));
        }
        if atom != Atom::Str {
            if let Some(checker) = &mut self.checker
                && checker.covers(schema, "pattern")
            {
                return Ty::Atom(atom).checked(checker.without_type(schema, Some("string")));
            }
            if !constraints.is_empty() {
                let format = format.unwrap_or_default();
                self.warn(format!(
                    "length and pattern next to format {format:?} are not checked"
                ));
            }
            return Ty::Atom(atom);
        }
        Ty::Atom(atom).constrained(constraints)
    }

    fn lower_array(&mut self, schema: &'a Value, target: &Target) -> Ty {
        let mut constraints = length(schema, "minItems", "maxItems");
        let (mut prefix, rest) = items(schema);
        if !prefix.is_empty() {
            let exact = rest == Some(&Value::Bool(false))
                || schema.get("maxItems").and_then(Value::as_u64) == Some(prefix.len() as u64);
            let complete =
                schema.get("minItems").and_then(Value::as_u64) == Some(prefix.len() as u64);
            if exact && complete {
                let items = prefix.iter().enumerate().map(|(i, item)| {
                    self.lower_inner(item, target, &format!("Item{}", i + 1), &format!("[{i}]"))
                });
                return Ty::Tuple(items.collect());
            }
            let max = constraints.iter().find_map(|constraint| match constraint {
                Constraint::Length("max_length", max) => usize::try_from(*max).ok(),
                _ => None,
            });
            let closed = rest == Some(&Value::Bool(false));
            if closed && max.is_none_or(|max| max > prefix.len()) {
                constraints.retain(|c| !matches!(c, Constraint::Length("max_length", _)));
                constraints.push(Constraint::Length("max_length", prefix.len() as u64));
            }
            let more = !closed && max.is_none_or(|max| max > prefix.len());
            prefix = &prefix[..max.map_or(prefix.len(), |max| max.min(prefix.len()))];
            let mut types: Vec<Ty> = Vec::new();
            for (i, item) in prefix.iter().enumerate() {
                let name = format!("Item{}", i + 1);
                types.push(self.lower_inner(item, target, &name, &format!("[{i}]")));
            }
            if more {
                types.push(
                    rest.map_or(Ty::ANY, |rest| self.lower_inner(rest, target, "Item", "[]")),
                );
            }
            if self.checker.is_none() && types.iter().any(|ty| *ty != types[0]) {
                self.warn(
                    "which item is where in `prefixItems` without a fixed length is not checked",
                );
            }
            return Ty::union(types, None).list().constrained(constraints);
        }
        let items = match rest {
            Some(items) => self.lower_inner(items, target, "Item", "[]"),
            None => Ty::ANY,
        };
        items.list().constrained(constraints)
    }
}

// ---- questions about single schemas

pub fn array<'a>(schema: &'a Value, key: &str) -> &'a [Value] {
    schema
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The schemas of the first items and of the rest. Until draft 2019-09, a list in `items` is
/// what `prefixItems` is now, and `additionalItems` is for the rest.
pub fn items(schema: &Value) -> (&[Value], Option<&Value>) {
    match schema.get("items") {
        Some(Value::Array(prefix)) => (prefix, schema.get("additionalItems")),
        rest => (array(schema, "prefixItems"), rest),
    }
}

pub fn reference(schema: &Value) -> Option<&str> {
    schema.get("$ref").and_then(Value::as_str)
}

fn tag(schema: &Value) -> Option<String> {
    schema
        .get("discriminator")?
        .get("propertyName")?
        .as_str()
        .map(String::from)
}

fn is_substantive(schema: &Value) -> bool {
    schema
        .as_object()
        .is_some_and(|map| map.keys().any(|k| SUBSTANTIVE.contains(&k.as_str())))
}

fn has_combinators(schema: &Value) -> bool {
    ["allOf", "anyOf", "oneOf"]
        .iter()
        .any(|key| !array(schema, key).is_empty())
}

fn only_type(schema: &Value) -> bool {
    schema.as_object().is_some_and(|map| {
        map.keys()
            .all(|k| k == "type" || !SUBSTANTIVE.contains(&k.as_str()))
    })
}

fn declares_type(schema: &Value) -> bool {
    [
        "$ref",
        "type",
        "properties",
        "enum",
        "const",
        "allOf",
        "anyOf",
        "oneOf",
    ]
    .iter()
    .any(|key| schema.get(key).is_some())
}

/// The schema of `null`, or an enum of nothing else.
pub fn is_null(schema: &Value) -> bool {
    schema
        .get("type")
        .is_some_and(|t| type_names(t) == ["null"])
        || schema.get("const") == Some(&Value::Null)
        || schema
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|v| v[..] == [Value::Null])
}

fn allows_null(schema: &Value) -> bool {
    schema.get("nullable") == Some(&Value::Bool(true))
        || schema
            .get("type")
            .is_some_and(|t| type_names(t).contains(&"null"))
        || (schema.get("type").is_none() && array(schema, "enum").contains(&Value::Null))
        || ["anyOf", "oneOf"]
            .iter()
            .any(|key| array(schema, key).iter().any(is_null))
}

/// Whether the own keywords of a schema allow `null`; `None` if they are about other types only,
/// as `properties` and `items` without a `type`.
fn own_null_verdict(schema: &Value) -> Option<bool> {
    let own_enum = schema.get("enum").and_then(Value::as_array);
    if schema.get("nullable") == Some(&Value::Bool(true)) || is_null(schema) {
        Some(true)
    } else if let Some(types) = schema.get("type") {
        Some(type_names(types).contains(&"null"))
    } else if let Some(values) = own_enum {
        Some(values.contains(&Value::Null))
    } else {
        schema.get("const").map(|_| false)
    }
}

/// Whether the schema's own keywords describe an object and nothing else.
pub fn is_object(schema: &Value) -> bool {
    match schema.get("type") {
        Some(types) => {
            let types = type_names(types);
            types.contains(&"object") && types.iter().all(|t| matches!(*t, "object" | "null"))
        }
        None => ["properties", "additionalProperties", "patternProperties"]
            .iter()
            .any(|key| schema.get(key).is_some()),
    }
}

/// Whether the schema's own keywords describe something else than an object.
fn is_scalar(schema: &Value) -> bool {
    !is_object(schema)
        && ["type", "enum", "const", "items", "prefixItems"]
            .iter()
            .any(|k| schema.get(k).is_some())
}

/// What an `enum` with a description for each value (`oneOf` with constants) says about them.
fn constant_descriptions(schema: &Value) -> Option<String> {
    let branches = ["oneOf", "anyOf"].map(|key| array(schema, key));
    let branches = branches.into_iter().find(|branches| !branches.is_empty())?;
    let mut lines = Vec::new();
    for branch in branches {
        let values = match (branch.get("const"), branch.get("enum")) {
            (Some(value), _) => std::slice::from_ref(value),
            (None, Some(Value::Array(values))) => values,
            _ if is_null(branch) => continue,
            _ => return None,
        };
        let text = branch.get("description").and_then(Value::as_str);
        let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
            continue;
        };
        let values: Vec<String> = values
            .iter()
            .map(|value| match value {
                Value::String(value) => format!("`{value}`"),
                value => format!("`{value}`"),
            })
            .collect();
        let text = text.replace('\n', "\n  ");
        lines.push(format!("- {}: {text}", values.join(", ")));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The type for the `format` of a string.
fn format_atom(format: &str) -> Option<Atom> {
    Some(match format {
        "date-time" => Atom::DateTime,
        "date" => Atom::Date,
        "time" => Atom::Time,
        "uuid" | "uuid4" => Atom::Uuid,
        "uri" | "url" => Atom::Url,
        "ipv4" => Atom::Ipv4,
        "ipv6" => Atom::Ipv6,
        "byte" => Atom::Base64,
        "binary" => Atom::Bytes,
        "decimal" => Atom::Decimal,
        _ => return None,
    })
}

/// Whether no length is left, as in `minLength: 1, maxLength: 0` for "never set".
fn impossible(constraints: &[Constraint]) -> bool {
    let length = |name: &str| {
        constraints.iter().find_map(|constraint| match constraint {
            Constraint::Length(own, value) if *own == name => Some(value),
            _ => None,
        })
    };
    matches!((length("min_length"), length("max_length")), (Some(min), Some(max)) if min > max)
}

pub fn length(schema: &Value, min: &str, max: &str) -> Vec<Constraint> {
    [("min_length", min), ("max_length", max)]
        .into_iter()
        .filter_map(|(name, key)| {
            let value = count(schema.get(key)?)?;
            (value > 0 || name == "max_length").then_some(Constraint::Length(name, value))
        })
        .collect()
}

pub fn bounds(schema: &Value, integer: bool) -> Vec<Constraint> {
    let mut constraints = Vec::new();
    for (key, exclusive, inclusive_name, exclusive_name) in [
        ("minimum", "exclusiveMinimum", "ge", "gt"),
        ("maximum", "exclusiveMaximum", "le", "lt"),
    ] {
        let strict = schema.get(exclusive) == Some(&Value::Bool(true));
        let name = if strict {
            exclusive_name
        } else {
            inclusive_name
        };
        for (value, name) in [
            (schema.get(key), name),
            (schema.get(exclusive), exclusive_name),
        ] {
            if let Some(Value::Number(number)) = value {
                constraints.push(Constraint::Number(name, number.clone()));
            }
        }
    }
    if let Some(value) = schema.get("multipleOf")
        && let Value::Number(number) = value
        && is_valid("multipleOf", value)
    {
        constraints.push(Constraint::Number("multiple_of", number.clone()));
    }
    if integer {
        constraints.retain_mut(|constraint| match constraint {
            Constraint::Number(name, number) => integer_bound(name, number),
            _ => true,
        });
    }
    constraints
}

/// Every integer is a multiple of 0.5 or 0.01.
fn says_nothing_about_integers(step: f64) -> bool {
    let steps = (1.0 / step).round();
    steps < 1e12 && (steps * step - 1.0).abs() < 1e-14
}

/// Make a bound of an integer an integer itself; `false` if it says nothing about integers.
pub fn integer_bound(name: &mut &'static str, number: &mut serde_json::Number) -> bool {
    if !number.is_f64() {
        return true;
    }
    let value = number.as_f64().expect("a float");
    let rounded = match *name {
        _ if value.fract() == 0.0 => value,
        "ge" | "gt" => {
            *name = "ge";
            value.ceil()
        }
        "le" | "lt" => {
            *name = "le";
            value.floor()
        }
        // An integer that is a multiple of 0.5 or 1.5: not worth more than leaving it out.
        _ => return false,
    };
    // Bounds beyond 64 bits come from `int64`/`uint64` limits written as floats.
    if rounded.abs() >= 9.2e18 {
        return false;
    }
    #[expect(clippy::cast_possible_truncation, reason = "checked")]
    let rounded = rounded as i64;
    *number = rounded.into();
    true
}
