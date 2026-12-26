//! Keywords that types can't express, as tests of the value as it came in (option `validators`).
//!
//! A check ([`Checks`]) is a keyword of a schema that has to hold for a value, whatever type the value gets.
//! Subschemas (in `not`, `if`, `oneOf`, ...) are tested by the letter of JSON Schema, without the
//! conversions of Pydantic. Where the letter leaves something open (is `format` an assertion?), or
//! a keyword is not supported, there are two readings, see [`Side`]: a value is refused only if it
//! is wrong in all of them.

mod checks;
mod python;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::{Map, Number, Value};

use crate::Options;
use crate::document::{Document, normalize_ref};
use crate::external::SIBLINGS;
use crate::finalize::{python_pattern, satisfies};
use crate::ir::Constraint;
use crate::lower::{array, bounds, is_null, is_object, items, length, reference};
use crate::merge::{is_valid, type_names};
use crate::names::TypeNames;

pub use checks::{CheckId, Checks};
pub use python::{IMPORTED, Renamed, Used};

use checks::{Function, Test, equal, kind};

/// Which values a test lets through where it can't tell.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    /// It can always tell.
    Exact,
    /// Those that may be valid.
    May,
    /// Only those that are valid for sure.
    Must,
}

impl Side {
    fn flip(self) -> Self {
        match self {
            Self::Exact => Self::Exact,
            Self::May => Self::Must,
            Self::Must => Self::May,
        }
    }
}

/// Why a keyword isn't tested exactly.
enum Doubt {
    /// It isn't tested at all.
    Unknown(String),
    /// The two sides differ.
    Sides,
}

const UNEVALUATED: &str = "`unevaluatedProperties` or `unevaluatedItems` next to conditions";

/// Keywords by what is tested together, each group under the name of its first one.
const GROUPS: &[&[&str]] = &[
    &["type"],
    &["const"],
    &["enum"],
    &["required"],
    &[
        "properties",
        "patternProperties",
        "additionalProperties",
        "unevaluatedProperties",
    ],
    &["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"],
    &["multipleOf"],
    &["minLength", "maxLength"],
    &["pattern"],
    &["format"],
    &["minItems", "maxItems"],
    &["uniqueItems"],
    &[
        "items",
        "prefixItems",
        "additionalItems",
        "unevaluatedItems",
    ],
    &["contains"],
    &["minProperties", "maxProperties"],
    &["propertyNames"],
    &["dependentRequired"],
    &["dependentSchemas"],
    &["dependencies"],
    &["allOf"],
    &["anyOf"],
    &["oneOf"],
    &["not"],
    &["if"],
    &["$dynamicRef"],
    &["$recursiveRef"],
];

/// Tests of schemas in schemas stop here.
const MAX_NESTING: usize = 48;

/// And so do those that take two tests each, for both sides of what is open: every level doubles
/// the code.
const MAX_DOUBLED: usize = 4;

/// Lists of values of a union with more than this many are not compared.
const MAX_VALUES: usize = 10_000;

/// Keywords that apply other schemas to the same value.
const IN_PLACE: &[&str] = &[
    "$ref",
    "allOf",
    "anyOf",
    "oneOf",
    "if",
    "dependentSchemas",
    "dependencies",
    "$dynamicRef",
    "$recursiveRef",
];

/// What a schema says about a value without looking at one, to see which can't match both of two.
#[derive(Clone, Default)]
struct Facts {
    /// Bits of the types it allows.
    kinds: u8,
    /// All values it allows, if there is a list.
    values: Option<Vec<Value>>,
    required: HashSet<String>,
    /// Properties with a list of values.
    properties: HashMap<String, Vec<Value>>,
}

const KINDS: [&str; 7] = [
    "null", "boolean", "integer", "number", "string", "array", "object",
];
const ALL_KINDS: u8 = 0x7f;
const OBJECT: u8 = 0x40;

fn kind_bits(name: &str) -> u8 {
    match KINDS.iter().position(|kind| *kind == name) {
        Some(3) => 0b1100, // integers are numbers
        Some(i) => 1 << i,
        None => ALL_KINDS,
    }
}

impl Facts {
    fn and(&mut self, other: Self) {
        self.kinds &= other.kinds;
        self.values = self.values.take().or(other.values);
        self.required.extend(other.required);
        self.properties.extend(other.properties);
    }

    /// Whether no value can match both.
    fn excludes(&self, other: &Self) -> bool {
        let disjoint = |a: &[Value], b: &[Value]| !a.iter().any(|a| b.iter().any(|b| equal(a, b)));
        let common = self.kinds & other.kinds;
        common == 0
            || matches!((&self.values, &other.values), (Some(a), Some(b)) if disjoint(a, b))
            || (common == OBJECT
                && self.properties.iter().any(|(name, values)| {
                    (self.required.contains(name) || other.required.contains(name))
                        && other
                            .properties
                            .get(name)
                            .is_some_and(|others| disjoint(values, others))
                }))
    }
}

/// What a schema has to be checked for, next to its type.
#[derive(Clone, Default)]
pub struct Node {
    pub checks: Vec<CheckId>,
    /// What is not checked, or not for all values.
    pub warnings: Vec<String>,
}

/// Notes from making a test.
#[derive(Default)]
struct Notes {
    open: BTreeSet<String>,
    depth: usize,
    /// How many tests around are taken for both sides.
    doubled: usize,
    /// The function that the test is for.
    function: Option<usize>,
    /// Whether the test is the second one of a schema.
    second: bool,
}

/// Makes checks from schemas.
pub struct Checker<'a> {
    document: &'a Document,
    /// The years of the drafts the documents are written in; 4, 6 and 7 for the older ones.
    drafts: Vec<u16>,
    /// `nullable` is a keyword.
    has_nullable: bool,
    pub checks: Checks,
    nodes: HashMap<*const Value, Node>,
    /// Paths of the own types that stand for schemas, or for those with a format.
    replaced: HashMap<*const Value, String>,
    own_formats: &'a [(String, String)],
    /// Whether the tests of a schema and all it leads to are exact.
    exact: HashMap<*const Value, bool>,
    /// Schemas that lead to themselves for the same value.
    circular: HashSet<*const Value>,
    by_schema: HashMap<(*const Value, Side), usize>,
    /// The functions that one calls, and whether in the second test of a schema.
    calls: HashMap<usize, Vec<(usize, bool)>>,
    formats: HashMap<&'static str, usize>,
    names: HashSet<String>,
    /// By the depth they were asked for, as they end at one.
    facts: RefCell<HashMap<(*const Value, usize), Facts>>,
    without_type: RefCell<HashMap<(*const Value, usize), bool>>,
}

impl<'a> Checker<'a> {
    pub fn new(document: &'a Document, options: &'a Options) -> Self {
        let is_30 = |root: &Value| {
            let version = root.get("openapi").map(ToString::to_string);
            root.get("swagger").is_some()
                || version.is_some_and(|version| version.trim_matches('"').starts_with("3.0"))
        };
        let mut drafts: Vec<u16> = document.roots().filter_map(draft).collect();
        if draft(document.root()).is_none() {
            drafts.push(2020);
        }
        Self {
            document,
            drafts,
            has_nullable: is_30(document.root()),
            checks: Checks::default(),
            nodes: HashMap::new(),
            replaced: HashMap::new(),
            own_formats: &options.format_types,
            exact: HashMap::new(),
            circular: HashSet::new(),
            by_schema: HashMap::new(),
            calls: HashMap::new(),
            formats: HashMap::new(),
            names: HashSet::new(),
            facts: RefCell::default(),
            without_type: RefCell::default(),
        }
    }

    /// Leave some schemas to an own type.
    pub fn replace(&mut self, schemas: impl Iterator<Item = *const Value>, path: &str) {
        self.replaced
            .extend(schemas.map(|schema| (schema, path.into())));
        self.without_type.borrow_mut().clear();
    }

    /// The own type that is used instead of a schema: what it accepts is not known.
    fn own_type(&self, schema: &Value) -> Option<&str> {
        if let Some(path) = self.replaced.get(&std::ptr::from_ref(schema)) {
            return Some(path);
        }
        let format = schema
            .get("format")
            .filter(|_| !self.own_formats.is_empty())?;
        let (_, path) = self.own_formats.iter().find(|(name, _)| format == name)?;
        let types = schema.get("type").map(type_names)?;
        let formatted = types
            .iter()
            .any(|name| matches!(*name, "string" | "integer" | "number"));
        let listed = ["const", "enum"].iter().find_map(|key| values(schema, key));
        (formatted && !listed.is_some_and(is_literal)).then_some(path)
    }

    /// Whether a keyword means something in all drafts the documents are written in.
    fn knows(&self, keyword: &str) -> bool {
        let known = match keyword {
            "const" | "contains" | "propertyNames" => 6..=u16::MAX,
            "if" => 7..=u16::MAX,
            "minContains"
            | "maxContains"
            | "dependentRequired"
            | "dependentSchemas"
            | "unevaluatedItems"
            | "unevaluatedProperties" => 2019..=u16::MAX,
            "prefixItems" => 2020..=u16::MAX,
            "additionalItems" => 0..=2019,
            "dependencies" => 0..=7,
            _ => return true,
        };
        self.drafts.iter().all(|draft| known.contains(draft))
    }

    /// Whether other keywords count next to a `$ref`.
    pub fn has_siblings(&self, schema: &Value) -> bool {
        match schema.get(SIBLINGS) {
            Some(Value::Bool(siblings)) => *siblings,
            _ => self.document.json_schema_dialect,
        }
    }

    pub fn target(&self, schema: &Value) -> Option<&'a Value> {
        self.document.resolve(&normalize_ref(reference(schema)?))
    }

    // ---- the checks of a schema

    /// What the types don't express of a schema's own keywords.
    pub fn node(&mut self, schema: &'a Value) -> Node {
        if let Some(node) = self.nodes.get(&std::ptr::from_ref(schema)) {
            return node.clone();
        }
        let mut node = Node::default();
        for (keyword, test, open) in self.keyword_checks(schema) {
            if !open.is_empty() {
                let open: Vec<String> = open.into_iter().collect();
                node.warnings.push(if test == Test::Anything {
                    format!("`{keyword}` is not checked: {}", open.join(", "))
                } else {
                    format!("`{keyword}` is not checked for {}", open.join(", "))
                });
            }
            if test != Test::Anything {
                let check = self.checks.add(keyword, test);
                node.checks.push(if is_nullable(schema) {
                    self.checks.allow_null(check)
                } else {
                    check
                });
            }
        }
        self.nodes.insert(schema, node.clone());
        node
    }

    fn keyword_checks(&mut self, schema: &'a Value) -> Vec<(&'static str, Test, BTreeSet<String>)> {
        let has = |key: &str| schema.get(key).is_some();
        let mut found = Vec::new();
        let mut add =
            |this: &mut Self, keyword, make: &mut dyn FnMut(&mut Self, &mut Notes) -> Test| {
                let mut notes = Notes::default();
                let test = make(this, &mut notes);
                let open = this.open(&test, notes);
                found.push((keyword, test, open));
            };
        for keyword in [
            "not",
            "if",
            "dependentRequired",
            "dependentSchemas",
            "dependencies",
            "contains",
            "propertyNames",
            "$dynamicRef",
            "$recursiveRef",
        ] {
            if has(keyword) {
                add(self, keyword, &mut |this, notes| {
                    this.group(schema, keyword, Side::May, notes)
                });
            }
        }
        if schema.get("uniqueItems") == Some(&Value::Bool(true)) {
            add(self, "uniqueItems", &mut |_, _| Test::Unique);
        }
        if array(schema, "allOf").contains(&Value::Bool(false)) {
            add(self, "allOf", &mut |_, _| Test::Nothing);
        }
        if schema
            .get("patternProperties")
            .is_some_and(|p| p != &Value::Object(Map::new()))
        {
            add(self, "patternProperties", &mut |this, notes| {
                this.properties(schema, false, Side::May, notes)
            });
        }
        let (prefix, rest) = items(schema);
        let length = |key: &str| schema.get(key).and_then(Value::as_u64);
        let fixed = length("minItems") == Some(prefix.len() as u64)
            && (rest == Some(&Value::Bool(false)) || length("maxItems") == length("minItems"));
        let closed = rest.is_none()
            && schema
                .get("unevaluatedItems")
                .is_some_and(|v| v != &Value::Bool(true));
        if (!prefix.is_empty() && !fixed) || closed {
            let keyword = if closed {
                "unevaluatedItems"
            } else {
                "prefixItems"
            };
            add(self, keyword, &mut |this, notes| {
                this.group(schema, "items", Side::May, notes)
            });
        }
        // With a type, this is the same as `additionalProperties`, see `Lowerer::shape`.
        if has("unevaluatedProperties") && !has("type") && !is_object(schema) {
            let open = self.leaves_unevaluated(schema, "unevaluatedProperties");
            add(self, "unevaluatedProperties", &mut |this, notes| {
                if open {
                    Self::unsure(Side::May, UNEVALUATED, notes)
                } else {
                    this.properties(schema, false, Side::May, notes)
                }
            });
        }
        for keyword in ["const", "enum"] {
            let values = values(schema, keyword);
            let typed = values.is_none_or(|values| {
                is_literal(values) && !mixes_booleans(values) && !is_object(schema)
            });
            if !typed {
                add(self, keyword, &mut |this, notes| {
                    this.group(schema, keyword, Side::May, notes)
                });
            }
        }
        for keyword in ["anyOf", "oneOf"] {
            let members = array(schema, keyword);
            // Nothing of these is left in a union.
            if members.iter().any(|m| self.has_no_type(m, 0)) {
                add(self, keyword, &mut |this, notes| {
                    this.group(schema, keyword, Side::May, notes)
                });
            } else if keyword == "oneOf" {
                add(self, keyword, &mut |this, notes| {
                    this.only_one(schema, Side::May, notes)
                });
            }
        }
        found
    }

    /// Checks for keywords about one type in a schema that doesn't say which.
    /// `kind`: only those about this type.
    pub fn without_type(&mut self, schema: &Value, kind: Option<&str>) -> Vec<CheckId> {
        let mut tests = Vec::new();
        let doubt = self.doubt(schema, "minimum").is_some();
        for constraint in bounds(schema, false) {
            if doubt && !matches!(constraint, Constraint::Number("multiple_of", _)) {
                continue;
            }
            tests.push((keyword_of(&constraint), Test::Limit("number", constraint)));
        }
        for (min, max, name) in LENGTHS {
            for constraint in length(schema, min, max) {
                let keyword = if matches!(constraint, Constraint::Length("min_length", _)) {
                    min
                } else {
                    max
                };
                tests.push((keyword, Test::Limit(name, constraint)));
            }
        }
        if let Some(pattern) = schema.get("pattern").and_then(Value::as_str)
            && let Some(pattern) = python_pattern(pattern)
        {
            let constraint = Constraint::PythonPattern(pattern);
            tests.push(("pattern", Test::Limit("string", constraint)));
        }
        let required = strings(array(schema, "required"));
        if !required.is_empty() {
            tests.push(("required", Test::Required(required)));
        }
        let mut checks = Vec::new();
        for (keyword, test) in tests {
            if kind.is_none() || matches!(test, Test::Limit(own, _) if Some(own) == kind) {
                checks.push(self.checks.add(keyword, test));
            }
        }
        checks
    }

    /// The check for a step that is no integer, in a schema of integers.
    pub fn multiple_of(&mut self, step: &Number) -> CheckId {
        let constraint = Constraint::Number("multiple_of", step.clone());
        self.checks
            .add("multipleOf", Test::Limit("number", constraint))
    }

    /// The check for the schema `false`.
    pub fn never(&mut self) -> CheckId {
        self.checks.add("false", Test::Nothing)
    }

    /// Checks for the properties of an object as a whole.
    pub fn object(&mut self, required: Vec<String>, count: &[Constraint]) -> Vec<CheckId> {
        let mut checks = Vec::new();
        for limit in count {
            let keyword = if matches!(limit, Constraint::Length("min_length", _)) {
                "minProperties"
            } else {
                "maxProperties"
            };
            let test = Test::Limit("object", limit.clone());
            checks.push(self.checks.add(keyword, test));
        }
        if !required.is_empty() {
            checks.push(self.checks.add("required", Test::Required(required)));
        }
        checks
    }

    /// Whether a keyword without a type is checked, here or in [`node`](Self::node).
    pub fn covers(&self, schema: &Value, keyword: &str) -> bool {
        match keyword {
            "format" => false,
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                self.doubt(schema, "minimum").is_none()
            }
            "unevaluatedProperties" => !self.leaves_unevaluated(schema, keyword),
            "pattern" => schema
                .get("pattern")
                .and_then(Value::as_str)
                .is_none_or(|pattern| python_pattern(pattern).is_some()),
            _ => true,
        }
    }

    /// Whether the type of a schema is `Any`, with checks or without. If it says nothing at all,
    /// the test for the union turns out to be needless.
    fn has_no_type(&self, schema: &Value, depth: usize) -> bool {
        if schema.is_boolean() {
            return true;
        }
        if self.own_type(schema).is_some() {
            return false;
        }
        let has = |key: &str| schema.get(key).is_some();
        let listed = ["const", "enum"].iter().find_map(|key| values(schema, key));
        if depth > 16 || is_null(schema) {
            return depth > 16;
        }
        if has("type") || has("items") || has("prefixItems") || is_object(schema) {
            return false;
        }
        if let Some(values) = listed {
            return !is_literal(values);
        }
        let key = (std::ptr::from_ref(schema), depth);
        if let Some(known) = self.without_type.borrow().get(&key) {
            return *known;
        }
        let next = |schema: &Value| self.has_no_type(schema, depth + 1);
        let target = reference(schema).map(|_| self.target(schema));
        let all = array(schema, "allOf");
        let unions = ["anyOf", "oneOf"].map(|key| array(schema, key));
        let has_none = target.is_none_or(|target| target.is_none_or(next))
            && all.iter().all(next)
            && unions
                .iter()
                .all(|members| members.is_empty() || members.iter().any(next));
        self.without_type.borrow_mut().insert(key, has_none);
        has_none
    }

    // ---- which schemas are exact

    /// The schemas in a schema, and whether they are about the same value.
    fn children(&self, schema: &'a Value) -> Vec<(&'a Value, bool)> {
        let mut out = Vec::new();
        out.extend(self.target(schema).map(|target| (target, true)));
        if reference(schema).is_some() && !self.has_siblings(schema) {
            return out;
        }
        for key in ["allOf", "anyOf", "oneOf"] {
            out.extend(array(schema, key).iter().map(|member| (member, true)));
        }
        for key in ["not", "if", "then", "else"] {
            out.extend(schema.get(key).map(|child| (child, true)));
        }
        for key in ["dependentSchemas", "dependencies"] {
            let members = schema.get(key).and_then(Value::as_object);
            let schemas = members.into_iter().flat_map(Map::values);
            let schemas = schemas.filter(|member| !member.is_array());
            out.extend(schemas.map(|member| (member, true)));
        }
        for key in ["properties", "patternProperties"] {
            let members = schema.get(key).and_then(Value::as_object);
            out.extend(
                members
                    .into_iter()
                    .flat_map(Map::values)
                    .map(|m| (m, false)),
            );
        }
        for key in ["items", "prefixItems"] {
            out.extend(array(schema, key).iter().map(|member| (member, false)));
        }
        for key in [
            "items",
            "additionalItems",
            "unevaluatedItems",
            "contains",
            "additionalProperties",
            "unevaluatedProperties",
            "propertyNames",
        ] {
            let child = schema.get(key).filter(|child| !child.is_array());
            out.extend(child.map(|child| (child, false)));
        }
        out
    }

    /// Whether the test of a schema is exact: nothing it leads to leaves something open.
    fn is_exact(&mut self, root: &'a Value) -> bool {
        let key = |schema: &Value| std::ptr::from_ref(schema);
        if let Some(exact) = self.exact.get(&key(root)) {
            return *exact;
        }
        let mut new: IndexMap<*const Value, &'a Value> = IndexMap::new();
        let mut users: HashMap<*const Value, Vec<*const Value>> = HashMap::new();
        let mut stack = vec![root];
        while let Some(schema) = stack.pop() {
            if self.exact.contains_key(&key(schema)) || new.contains_key(&key(schema)) {
                continue;
            }
            new.insert(key(schema), schema);
            for (child, _) in self.children(schema) {
                users.entry(key(child)).or_default().push(key(schema));
                stack.push(child);
            }
        }
        // Every circle has a reference in it.
        for schema in new.values().filter(|schema| reference(schema).is_some()) {
            let mut seen: HashSet<*const Value> = HashSet::new();
            let mut stack = vec![*schema];
            while let Some(next) = stack.pop() {
                for (child, in_place) in self.children(next) {
                    if in_place && seen.insert(key(child)) {
                        stack.push(child);
                    }
                }
            }
            if seen.contains(&key(schema)) {
                self.circular.insert(key(schema));
            }
        }
        let mut open: Vec<*const Value> = Vec::new();
        for (pointer, schema) in &new {
            if self.leaves_open(schema) {
                open.push(*pointer);
            }
        }
        let known = users.keys().filter(|p| self.exact.get(*p) == Some(&false));
        open.extend(known.copied());
        self.exact
            .extend(new.keys().map(|pointer| (*pointer, true)));
        let mut done: HashSet<*const Value> = HashSet::new();
        while let Some(pointer) = open.pop() {
            if done.insert(pointer) {
                self.exact.insert(pointer, false);
                open.extend(users.get(&pointer).into_iter().flatten());
            }
        }
        self.exact[&key(root)]
    }

    fn leaves_open(&self, schema: &'a Value) -> bool {
        if schema.is_boolean() {
            return false;
        }
        if !schema.is_object()
            || self.own_type(schema).is_some()
            || self.circular.contains(&std::ptr::from_ref(schema))
            || (reference(schema).is_some() && self.target(schema).is_none())
            || (is_nullable(schema) && !self.is_surely_nullable(schema))
            || self.nests_deeper(schema, MAX_NESTING)
        {
            return true;
        }
        if reference(schema).is_some() && !self.has_siblings(schema) {
            return false;
        }
        GROUPS.iter().any(|group| {
            group.iter().any(|key| schema.get(key).is_some())
                && self.doubt(schema, group[0]).is_some()
        })
    }

    /// Whether there are schemas in schemas for more than some levels, without references.
    fn nests_deeper(&self, schema: &'a Value, levels: usize) -> bool {
        let target = self.target(schema).map(std::ptr::from_ref);
        let mut children = self.children(schema).into_iter().map(|(child, _)| child);
        children.any(|child| {
            Some(std::ptr::from_ref(child)) != target
                && (levels == 0 || self.nests_deeper(child, levels - 1))
        })
    }

    /// `nullable` as OpenAPI 3.0 has it.
    fn is_surely_nullable(&self, schema: &Value) -> bool {
        self.has_nullable
            && schema.get("type").is_some()
            && reference(schema).is_none()
            && is_nullable(schema)
    }

    /// Whether `unevaluatedProperties` or `unevaluatedItems` depends on other schemas: which of
    /// them have looked at a property is not known here.
    pub fn leaves_unevaluated(&self, schema: &Value, keyword: &str) -> bool {
        let (others, looks) = if keyword == "unevaluatedItems" {
            (items(schema).1, schema.get("contains"))
        } else {
            (schema.get("additionalProperties"), None)
        };
        let has = |key: &&str| schema.get(key).is_some();
        others.is_none()
            && schema.get(keyword).is_some_and(|v| v != &Value::Bool(true))
            && (looks.is_some() || IN_PLACE.iter().any(has) || !self.knows(keyword))
    }

    /// The own type for a value of a schema, also through references, `allOf` and unions.
    fn leads_to_own_type(&self, schema: &Value, seen: &mut HashSet<*const Value>) -> Option<&str> {
        if !seen.insert(schema) {
            return None;
        }
        self.own_type(schema).or_else(|| {
            let members = ["allOf", "anyOf", "oneOf"].map(|key| array(schema, key));
            let mut next = self
                .target(schema)
                .into_iter()
                .chain(members.into_iter().flatten());
            next.find_map(|schema| self.leads_to_own_type(schema, seen))
        })
    }

    /// The own type of a property that `patternProperties` are about as well.
    fn own_property_with_pattern(&self, schema: &Value) -> Option<&str> {
        let map = |key: &str| schema.get(key).and_then(Value::as_object);
        let patterns = map("patternProperties")?;
        map("properties")?.iter().find_map(|(name, property)| {
            let own = self.leads_to_own_type(property, &mut HashSet::new())?;
            let name = Value::from(name.as_str());
            let matches =
                |pattern: &String| satisfies(&Constraint::Pattern(pattern.clone()), &name);
            patterns.keys().any(matches).then_some(own)
        })
    }

    /// What is open about a group of keywords, apart from the schemas in it.
    fn doubt(&self, schema: &Value, group: &str) -> Option<Doubt> {
        let unknown = |text: String| Some(Doubt::Unknown(text));
        let value = schema.get(group);
        if !self.knows(group) && value.is_some() {
            return unknown(format!("`{group}` in this draft"));
        }
        let group_keys = GROUPS.iter().find(|keys| keys[0] == group);
        let mut set = group_keys.into_iter().flat_map(|keys| *keys);
        if let Some((key, value)) = set.find_map(|key| {
            let value = schema
                .get(key)
                .filter(|v| !v.is_null() && !is_valid(key, v))?;
            Some((key, value))
        }) {
            return unknown(format!("`{key}: {value}`"));
        }
        match group {
            "type" => {
                let names = type_names(value?);
                if let Some(name) = names.iter().find(|name| !KINDS.contains(name)) {
                    return unknown(format!("type {name:?}"));
                }
                let strict = self.drafts.contains(&4) && names.contains(&"integer");
                strict.then_some(Doubt::Sides)
            }
            // Unquoted values in YAML, see `lower_literal`.
            "enum" | "const" => {
                let string = schema.get("type").map(type_names) == Some(vec!["string"]);
                let unquoted = |v: &Value| v.is_number() || v.is_boolean();
                let quirk = string && values(schema, group)?.iter().any(unquoted);
                quirk.then(|| Doubt::Unknown(format!("numbers in the `{group}` of a string")))
            }
            // Numbers in the drafts where these are booleans, and the other way round.
            "minimum" => {
                let old = self.has_nullable || self.drafts.contains(&4);
                let mut limits = ["exclusiveMinimum", "exclusiveMaximum"].into_iter();
                limits.find_map(|key| {
                    let value = schema.get(key).filter(|v| v.is_boolean() != old)?;
                    unknown(format!("`{key}: {value}` in this draft"))
                })
            }
            "pattern" => {
                let pattern = value?.as_str()?;
                python_pattern(pattern)
                    .is_none()
                    .then(|| Doubt::Unknown(format!("pattern {pattern:?}")))
            }
            "format" => format_of(schema).map(|_| Doubt::Sides),
            "properties" => {
                let patterns = schema.get("patternProperties").and_then(Value::as_object);
                let mut patterns = patterns.into_iter().flat_map(Map::keys);
                if let Some(bad) = patterns.find(|pattern| python_pattern(pattern).is_none()) {
                    return unknown(format!("pattern {bad:?}"));
                }
                if let Some(own) = self.own_property_with_pattern(schema) {
                    return unknown(format!("the type {own}"));
                }
                self.leaves_unevaluated(schema, "unevaluatedProperties")
                    .then_some(Doubt::Sides)
            }
            "items" => {
                let list = value.is_some_and(Value::is_array);
                if list && !self.knows("additionalItems") {
                    return unknown("a list in `items` in this draft".into());
                }
                if schema.get("prefixItems").is_some() && !self.knows("prefixItems") {
                    return unknown("`prefixItems` in this draft".into());
                }
                self.leaves_unevaluated(schema, "unevaluatedItems")
                    .then_some(Doubt::Sides)
            }
            "contains" => {
                let limits = ["minContains", "maxContains"];
                let mut limits = limits.iter().filter(|key| schema.get(**key).is_some());
                let limit = limits.find(|key| !self.knows(key))?;
                unknown(format!("`{limit}` in this draft"))
            }
            "$dynamicRef" | "$recursiveRef" => unknown(format!("`{group}`")),
            _ => None,
        }
    }

    // ---- tests

    /// What a test leaves open, with all it calls.
    fn open(&self, test: &Test, notes: Notes) -> BTreeSet<String> {
        let mut open = notes.open;
        for function in self.checks.called(std::iter::once(test)) {
            open.extend(self.checks.functions[function].open.iter().cloned());
        }
        open
    }

    fn unsure(side: Side, reason: impl Into<String>, notes: &mut Notes) -> Test {
        debug_assert!(
            side != Side::Exact,
            "a doubt that `leaves_open` doesn't know"
        );
        notes.open.insert(reason.into());
        if side == Side::Must {
            Test::Nothing
        } else {
            Test::Anything
        }
    }

    /// The test for a schema by the letter.
    fn test(&mut self, schema: &'a Value, side: Side, notes: &mut Notes) -> Test {
        let side = if self.is_exact(schema) {
            Side::Exact
        } else if side == Side::Exact {
            Side::May
        } else {
            side
        };
        match schema {
            Value::Bool(true) => return Test::Anything,
            Value::Bool(false) => return Test::Nothing,
            Value::Object(_) => {}
            _ => return Self::unsure(side, "something that is no schema", notes),
        }
        if let Some(own) = self.own_type(schema) {
            return Self::unsure(side, format!("the type {own}"), notes);
        }
        let mut tests = Vec::new();
        if let Some(target) = reference(schema) {
            tests.push(if self.circular.contains(&std::ptr::from_ref(schema)) {
                Self::unsure(side, "a schema that refers to itself", notes)
            } else {
                match self.target(schema) {
                    // Not a function that only says that it doesn't know.
                    Some(schema) if self.own_type(schema).is_some() => {
                        self.test(schema, side, notes)
                    }
                    Some(schema) => self.call(schema, target, side, notes),
                    None => Self::unsure(side, self.document.problem(target), notes),
                }
            });
        }
        if reference(schema).is_none() || self.has_siblings(schema) {
            for group in GROUPS {
                if group.iter().any(|key| schema.get(key).is_some()) {
                    tests.push(self.group(schema, group[0], side, notes));
                }
            }
        }
        let test = Test::all(tests);
        self.or_null(schema, test, side, notes)
    }

    /// The tests of a schema for a side and for the other one. Exact ones are the same.
    fn both(&mut self, schema: &'a Value, side: Side, notes: &mut Notes) -> (Test, Test) {
        if self.is_exact(schema) {
            let test = self.test(schema, side, notes);
            return (test.clone(), test);
        }
        if notes.doubled >= MAX_DOUBLED {
            let reason = "what is nested deeply";
            return (
                Self::unsure(side, reason, notes),
                Self::unsure(side.flip(), reason, notes),
            );
        }
        notes.doubled += 1;
        let test = self.test(schema, side, notes);
        let second = std::mem::replace(&mut notes.second, true);
        let other = self.test(schema, side.flip(), notes);
        notes.second = second;
        notes.doubled -= 1;
        (test, other)
    }

    /// Allow `null` for a schema that is `nullable`.
    fn or_null(&self, schema: &Value, test: Test, side: Side, notes: &mut Notes) -> Test {
        let sure = self.is_surely_nullable(schema);
        if is_nullable(schema) && !sure {
            notes.open.insert("`nullable`".into());
        }
        if is_nullable(schema) && (sure || side == Side::May) {
            Test::any(vec![Test::Type(vec!["null"]), test])
        } else {
            test
        }
    }

    /// The test for a schema that is referred to: a function.
    fn call(&mut self, schema: &'a Value, target: &str, side: Side, notes: &mut Notes) -> Test {
        let side = if self.is_exact(schema) {
            Side::Exact
        } else {
            side
        };
        let key = (std::ptr::from_ref(schema), side);
        let known = self.by_schema.get(&key).copied();
        let caller = notes.function.filter(|_| side != Side::Exact);
        if let Some(function) = known {
            if let Some(caller) = caller {
                if self.doubles(caller, function, notes.second) {
                    return Self::unsure(side, "a schema that refers to itself", notes);
                }
                let calls = self.calls.entry(caller).or_default();
                calls.push((function, notes.second));
            }
            return Test::Call(function);
        }
        let prefix = match side {
            Side::Exact => "_is",
            Side::May => "_may_be",
            Side::Must => "_must_be",
        };
        let name = TypeNames::candidate(&self.document.words(target));
        let function = self.function(format!("{prefix}_{name}"));
        self.by_schema.insert(key, function);
        if let Some(caller) = caller {
            let calls = self.calls.entry(caller).or_default();
            calls.push((function, notes.second));
        }
        let mut own = Notes {
            function: Some(function),
            ..Notes::default()
        };
        self.checks.functions[function].test = self.test(schema, side, &mut own);
        self.checks.functions[function].open = own.open;
        Test::Call(function)
    }

    /// Whether a function would lead back to itself by a second test with one more call. Every
    /// level of a value would take twice as long then.
    fn doubles(&self, caller: usize, function: usize, second: bool) -> bool {
        let calls = |from: usize| self.calls.get(&from).into_iter().flatten().copied();
        let reachable = |from: usize| {
            let mut seen = HashSet::from([from]);
            let mut stack = vec![from];
            while let Some(next) = stack.pop() {
                stack.extend(calls(next).map(|(to, _)| to).filter(|to| seen.insert(*to)));
            }
            seen
        };
        let behind = reachable(function);
        if !behind.contains(&caller) {
            return false;
        }
        let circle = |id: usize| behind.contains(&id) && reachable(id).contains(&caller);
        second
            || behind
                .iter()
                .any(|from| circle(*from) && calls(*from).any(|(to, second)| second && circle(to)))
    }

    fn function(&mut self, name: String) -> usize {
        let mut free = name.clone();
        let mut number = 2;
        while !self.names.insert(free.clone()) {
            free = format!("{name}_{number}");
            number += 1;
        }
        self.checks.functions.push(Function {
            name: free,
            test: Test::Anything,
            open: BTreeSet::new(),
        });
        self.checks.functions.len() - 1
    }

    /// The test for a group of keywords.
    fn group(&mut self, schema: &'a Value, group: &str, side: Side, notes: &mut Notes) -> Test {
        if let Some(Doubt::Unknown(reason)) = self.doubt(schema, group) {
            return Self::unsure(side, reason, notes);
        }
        // Exact ones don't nest any deeper, see `leaves_open`.
        if notes.depth > MAX_NESTING && side != Side::Exact {
            return Self::unsure(side, "what is nested deeply", notes);
        }
        notes.depth += 1;
        let test = self.known_group(schema, group, side, notes);
        notes.depth -= 1;
        test
    }

    fn known_group(
        &mut self,
        schema: &'a Value,
        group: &str,
        side: Side,
        notes: &mut Notes,
    ) -> Test {
        let limit = |kind, constraint| Test::Limit(kind, constraint);
        let child = |key: &str| schema.get(key);
        match group {
            "type" => {
                let names = child("type").map(type_names).unwrap_or_default();
                let names = KINDS.iter().copied().filter(|kind| names.contains(kind));
                let mut names: Vec<&'static str> = names.collect();
                if side == Side::Must && self.drafts.contains(&4) && names.contains(&"integer") {
                    names.retain(|name| *name != "integer");
                    let mut tests = vec![Test::Whole];
                    if !names.is_empty() {
                        tests.push(Test::Type(names));
                    }
                    return Test::any(tests);
                }
                Test::Type(names)
            }
            "const" | "enum" => match values(schema, group) {
                Some(values) => Test::Enum(values.to_vec()),
                None => Test::Anything,
            },
            "required" => {
                let names = strings(array(schema, "required"));
                if names.is_empty() {
                    Test::Anything
                } else {
                    Test::Required(names)
                }
            }
            "properties" => self.properties(schema, true, side, notes),
            "minimum" => {
                let limits = bounds(schema, false).into_iter();
                let limits = limits.filter(|c| !matches!(c, Constraint::Number("multiple_of", _)));
                let limits = limits.map(|constraint| limit("number", constraint));
                Test::all(limits.collect())
            }
            "multipleOf" => match child("multipleOf") {
                Some(Value::Number(step)) => {
                    limit("number", Constraint::Number("multiple_of", step.clone()))
                }
                _ => Test::Anything,
            },
            "minLength" | "minItems" | "minProperties" => {
                let lengths = LENGTHS.iter().find(|(min, ..)| *min == group);
                let (min, max, kind) = lengths.expect("one of them");
                let limits = length(schema, min, max).into_iter();
                Test::all(limits.map(|constraint| limit(kind, constraint)).collect())
            }
            "pattern" => {
                let pattern = child("pattern").and_then(Value::as_str);
                let pattern = pattern.and_then(python_pattern);
                pattern.map_or(Test::Anything, |pattern| {
                    limit("string", Constraint::PythonPattern(pattern))
                })
            }
            "format" => self.format(schema, side, notes),
            "uniqueItems" => {
                if child("uniqueItems") == Some(&Value::Bool(true)) {
                    Test::Unique
                } else {
                    Test::Anything
                }
            }
            "items" => {
                let (prefix, rest) = items(schema);
                let rest = rest.or_else(|| child("unevaluatedItems"));
                let prefix = prefix.iter().map(|item| self.test(item, side, notes));
                let prefix = prefix.collect();
                let rest = match rest {
                    _ if self.leaves_unevaluated(schema, "unevaluatedItems") => {
                        Self::unsure(side, UNEVALUATED, notes)
                    }
                    Some(rest) => self.test(rest, side, notes),
                    None => Test::Anything,
                };
                Test::items(prefix, rest)
            }
            "contains" => self.contains(schema, side, notes),
            "propertyNames" => match self.test(&schema["propertyNames"], side, notes) {
                Test::Anything => Test::Anything,
                test => Test::PropertyNames(Box::new(test)),
            },
            "dependentRequired" | "dependentSchemas" | "dependencies" => {
                let members = child(group).and_then(Value::as_object);
                let tests = members.into_iter().flatten().map(|(name, member)| {
                    let test = match member {
                        Value::Array(names) if names.is_empty() => Test::Anything,
                        Value::Array(names) => Test::Required(strings(names)),
                        schema => self.test(schema, side, notes),
                    };
                    (name.clone(), test)
                });
                Test::dependent(tests.collect())
            }
            "allOf" => Test::all(self.members(schema, "allOf", side, notes)),
            "anyOf" if array(schema, "anyOf").is_empty() => Test::Anything,
            "anyOf" => Test::any(self.members(schema, "anyOf", side, notes)),
            "oneOf" if array(schema, "oneOf").is_empty() => Test::Anything,
            "oneOf" => {
                let overlapping = self.overlapping(schema);
                let (mut any, mut others) = (Vec::new(), Vec::new());
                let mut same = true;
                for (i, member) in array(schema, "oneOf").iter().enumerate() {
                    if overlapping.contains(&i) {
                        let (test, other) = self.both(member, side, notes);
                        same &= test == other;
                        any.push(test);
                        others.push(other);
                    } else {
                        // What may match only is no reason to refuse another member.
                        same &= self.is_exact(member);
                        any.push(self.test(member, side, notes));
                    }
                }
                if same && !others.is_empty() {
                    return Test::One(any);
                }
                Test::all(vec![Test::any(any), Test::at_most_one(others)])
            }
            "not" => self.test(&schema["not"], side.flip(), notes).not(),
            "if" => self.condition(schema, side, notes),
            _ => Test::Anything,
        }
    }

    fn members(
        &mut self,
        schema: &'a Value,
        key: &str,
        side: Side,
        notes: &mut Notes,
    ) -> Vec<Test> {
        let members = array(schema, key).iter();
        members
            .map(|member| self.test(member, side, notes))
            .collect()
    }

    /// `own`: test the ones in `properties` too, not only the others.
    fn properties(&mut self, schema: &'a Value, own: bool, side: Side, notes: &mut Notes) -> Test {
        if let Some(Doubt::Unknown(reason)) = self.doubt(schema, "properties") {
            return Self::unsure(side, reason, notes);
        }
        let map = |key: &str| schema.get(key).and_then(Value::as_object);
        let mut named = Vec::new();
        for (name, property) in map("properties").into_iter().flatten() {
            let test = if own {
                self.test(property, side, notes)
            } else {
                Test::Anything
            };
            named.push((name.clone(), test));
        }
        let mut patterns = Vec::new();
        for (pattern, property) in map("patternProperties").into_iter().flatten() {
            let pattern = python_pattern(pattern).expect("no doubt about it");
            patterns.push((pattern, self.test(property, side, notes)));
        }
        let rest = schema.get("additionalProperties");
        let rest = rest.or_else(|| schema.get("unevaluatedProperties"));
        let rest = match rest {
            _ if self.leaves_unevaluated(schema, "unevaluatedProperties") => {
                // `check_keywords` has a warning for the ones that aren't in a subschema.
                let mut ignored = Notes::default();
                Self::unsure(side, UNEVALUATED, if own { notes } else { &mut ignored })
            }
            Some(rest) => self.test(rest, side, notes),
            None => Test::Anything,
        };
        Test::properties(named, patterns, rest)
    }

    fn contains(&mut self, schema: &'a Value, side: Side, notes: &mut Notes) -> Test {
        let limit = |key: &str| {
            let limit = schema.get(key)?;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a count"
            )]
            let whole = |limit: f64| limit.max(0.0) as u64;
            limit.as_u64().or_else(|| limit.as_f64().map(whole))
        };
        let (min, max) = (limit("minContains").unwrap_or(1), limit("maxContains"));
        let Some(max) = max else {
            let test = self.test(&schema["contains"], side, notes);
            return if min == 0 {
                Test::Anything
            } else {
                Test::Contains(Box::new(test), min, None)
            };
        };
        let (test, other) = self.both(&schema["contains"], side, notes);
        if test == other {
            return Test::Contains(Box::new(test), min, Some(max));
        }
        Test::all(vec![
            Test::Contains(Box::new(test), min, None),
            Test::Contains(Box::new(other), 0, Some(max)),
        ])
    }

    fn condition(&mut self, schema: &'a Value, side: Side, notes: &mut Notes) -> Test {
        let (then, other) = (schema.get("then"), schema.get("else"));
        if then.is_none() && other.is_none() {
            return Test::Anything;
        }
        let mut branch = |this: &mut Self, schema: Option<&'a Value>| {
            schema.map_or(Test::Anything, |schema| this.test(schema, side, notes))
        };
        let (then, other) = (branch(self, then), branch(self, other));
        let (yes, sure) = self.both(&schema["if"], side, notes);
        if yes == sure {
            return match (then, other) {
                (Test::Anything, Test::Anything) => Test::Anything,
                (then, Test::Anything) => Test::any(vec![yes.not(), then]),
                (Test::Anything, other) => Test::any(vec![yes, other]),
                (then, other) => Test::If(Box::new(yes), Box::new(then), Box::new(other)),
            };
        }
        Test::all(vec![
            Test::any(vec![sure.not(), then]),
            Test::any(vec![yes, other]),
        ])
    }

    /// The members of a `oneOf` that don't exclude each other anyway.
    fn overlapping(&self, schema: &'a Value) -> Vec<usize> {
        let members = array(schema, "oneOf");
        let facts: Vec<Facts> = members.iter().map(|m| self.facts(m, 0)).collect();
        let overlaps = |i: &usize| {
            let mut others = facts.iter().enumerate().filter(|(j, _)| j != i);
            others.any(|(_, other)| !facts[*i].excludes(other))
        };
        (0..members.len()).filter(overlaps).collect()
    }

    /// `oneOf` without "at least one".
    fn only_one(&mut self, schema: &'a Value, side: Side, notes: &mut Notes) -> Test {
        let members = array(schema, "oneOf");
        let overlapping = self.overlapping(schema).into_iter();
        let tests = overlapping.map(|i| self.test(&members[i], side.flip(), notes));
        Test::at_most_one(tests.collect())
    }

    /// Formats may be assertions or not: only a text in the usual spelling is of the format for
    /// sure.
    fn format(&mut self, schema: &Value, side: Side, notes: &mut Notes) -> Test {
        let Some(format) = format_of(schema) else {
            return Test::Anything;
        };
        let integers = match format {
            "int8" => Some((i8::MIN.into(), i8::MAX.into())),
            "int16" => Some((i16::MIN.into(), i16::MAX.into())),
            "int32" => Some((i32::MIN.into(), i32::MAX.into())),
            "int64" => Some((Number::from(i64::MIN), Number::from(i64::MAX))),
            "uint8" => Some((0.into(), u8::MAX.into())),
            "uint16" => Some((0.into(), u16::MAX.into())),
            "uint32" => Some((0.into(), u32::MAX.into())),
            "uint64" => Some((0.into(), Number::from(u64::MAX))),
            _ => None,
        };
        if let Some((min, max)) = integers {
            if side != Side::Must {
                return Test::Anything;
            }
            let limits = [("ge", min), ("le", max)];
            let limits = limits.map(|(name, n)| Test::Limit("number", Constraint::Number(name, n)));
            notes.open.insert(format!("format {format:?}"));
            let mut tests = limits.to_vec();
            // Next to such a format, a fraction is none of its integers.
            let types = schema.get("type").map(type_names);
            if types.is_none_or(|types| types.contains(&"number")) {
                let others = KINDS
                    .iter()
                    .filter(|kind| !matches!(**kind, "integer" | "number"));
                tests.push(Test::any(vec![
                    Test::Type(others.copied().collect()),
                    Test::Whole,
                ]));
            }
            return Test::all(tests);
        }
        let known = FORMATS.iter().find(|(name, ..)| *name == format);
        if side == Side::Must || known.is_some() {
            notes.open.insert(format!("format {format:?}"));
        }
        // Unknown ones are never assertions here, as in the types.
        if side != Side::Must {
            return Test::Anything;
        }
        let Some((name, function, pattern)) = known else {
            return Test::Type(vec!["null", "boolean", "number", "array", "object"]);
        };
        if let Some(function) = self.formats.get(name) {
            return Test::Call(*function);
        }
        let index = self.function((*function).into());
        self.formats.insert(name, index);
        let pattern = Constraint::PythonPattern(format!(r"^(?:{pattern})\Z"));
        self.checks.functions[index].test = Test::Limit("string", pattern);
        Test::Call(index)
    }

    // ---- facts

    fn facts(&self, schema: &'a Value, depth: usize) -> Facts {
        if depth > 12 || !schema.is_object() {
            return Facts {
                kinds: ALL_KINDS,
                ..Facts::default()
            };
        }
        let key = (std::ptr::from_ref(schema), depth);
        let known = self.facts.borrow().get(&key).cloned();
        known.unwrap_or_else(|| {
            let facts = self.find_facts(schema, depth);
            self.facts.borrow_mut().insert(key, facts.clone());
            facts
        })
    }

    fn find_facts(&self, schema: &'a Value, depth: usize) -> Facts {
        let mut facts = Facts {
            kinds: ALL_KINDS,
            ..Facts::default()
        };
        if reference(schema).is_some() {
            if let Some(target) = self.target(schema) {
                facts = self.facts(target, depth + 1);
            }
            if !self.has_siblings(schema) {
                facts.kinds |= u8::from(schema.get("nullable").is_some());
                facts.values = facts.values.filter(|_| schema.get("nullable").is_none());
                return facts;
            }
        }
        if let Some(types) = schema.get("type") {
            let kinds = type_names(types).into_iter().map(kind_bits);
            facts.kinds &= kinds.fold(0, |all, kind| all | kind);
        }
        for key in ["const", "enum"] {
            if let Some(values) = values(schema, key)
                && self.doubt(schema, key).is_none()
            {
                let kinds = values.iter().map(|value| kind_bits(kind(value)));
                facts.kinds &= kinds.fold(0, |all, kind| all | kind);
                facts.values = Some(values.to_vec());
            }
        }
        facts.required.extend(strings(array(schema, "required")));
        let properties = schema.get("properties").and_then(Value::as_object);
        for (name, property) in properties.into_iter().flatten() {
            if let Some(values) = self.facts(property, depth + 4).values {
                facts.properties.insert(name.clone(), values);
            }
        }
        for member in array(schema, "allOf") {
            facts.and(self.facts(member, depth + 1));
        }
        for key in ["anyOf", "oneOf"] {
            let members = array(schema, key).iter();
            let members: Vec<Facts> = members.map(|m| self.facts(m, depth + 1)).collect();
            if members.is_empty() {
                continue;
            }
            facts.kinds &= members.iter().fold(0, |all, member| all | member.kinds);
            let values = members.into_iter().map(|member| member.values);
            let values: Option<Vec<Vec<Value>>> = values.collect();
            // Unions in unions multiply them.
            let values = values.filter(|v| v.iter().map(Vec::len).sum::<usize>() <= MAX_VALUES);
            facts.values = facts.values.or_else(|| values.map(|v| v.concat()));
        }
        if is_nullable(schema) {
            facts.kinds |= kind_bits("null");
            facts.values = None;
        }
        facts
    }
}

/// The `format` of a schema, unless it says nothing about the values the schema is for.
fn format_of(schema: &Value) -> Option<&str> {
    let format = schema.get("format")?.as_str()?;
    let types = schema.get("type").map(type_names);
    let has = |kinds: &[&str]| {
        types
            .as_ref()
            .is_none_or(|types| types.iter().any(|name| kinds.contains(name)))
    };
    let about = match format {
        "float" | "double" | "password" | "binary" => false,
        "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32" | "uint64" => {
            has(&["integer", "number"])
        }
        _ => has(&["string"]),
    };
    about.then_some(format)
}

/// The draft a document is written in, if it says so.
fn draft(document: &Value) -> Option<u16> {
    if document.get("openapi").is_some() || document.get("swagger").is_some() {
        // OpenAPI 3.0 has fewer keywords; those of later drafts are meant like there.
        return Some(2020);
    }
    let name = document.get("$schema")?.as_str()?;
    let drafts = [
        ("draft-04/", 4),
        ("draft-05/", 4),
        ("draft-06/", 6),
        ("draft-07/", 7),
        ("draft/2019-09/", 2019),
    ];
    let draft = drafts.iter().find(|(part, _)| name.contains(part));
    Some(draft.map_or(2020, |(_, draft)| *draft))
}

/// The first `$schema` that is none of the known ones: what its keywords mean is up to it.
pub fn foreign_dialect(document: &Document) -> Option<&str> {
    let names = document
        .roots()
        .filter_map(|root| root.get("$schema")?.as_str());
    let known = ["json-schema.org/", "spec.openapis.org/"];
    names
        .into_iter()
        .find(|name| !known.iter().any(|known| name.contains(known)))
}

const LENGTHS: [(&str, &str, &str); 3] = [
    ("minLength", "maxLength", "string"),
    ("minItems", "maxItems", "array"),
    ("minProperties", "maxProperties", "object"),
];

fn keyword_of(constraint: &Constraint) -> &'static str {
    match constraint {
        Constraint::Number("ge", _) => "minimum",
        Constraint::Number("gt", _) => "exclusiveMinimum",
        Constraint::Number("le", _) => "maximum",
        Constraint::Number("lt", _) => "exclusiveMaximum",
        _ => "multipleOf",
    }
}

pub fn is_nullable(schema: &Value) -> bool {
    schema.get("nullable") == Some(&Value::Bool(true))
}

fn strings(values: &[Value]) -> Vec<String> {
    let strings = values.iter().filter_map(Value::as_str);
    strings.map(String::from).collect()
}

/// The values of `const` or `enum`.
fn values<'v>(schema: &'v Value, key: &str) -> Option<&'v [Value]> {
    match schema.get(key)? {
        value if key == "const" => Some(std::slice::from_ref(value)),
        Value::Array(values) => Some(values),
        _ => None,
    }
}

/// Whether `Literal` can have all of these values.
fn is_literal(values: &[Value]) -> bool {
    !values.is_empty()
        && !values.iter().any(|value| match value {
            Value::Array(_) | Value::Object(_) => true,
            Value::Number(number) => number.is_f64(),
            _ => false,
        })
}

/// Whether a `Literal` of these also accepts a boolean for a number, or the other way round: for
/// Python, `1 == True`.
fn mixes_booleans(values: &[Value]) -> bool {
    [(0, false), (1, true)].iter().any(|(number, boolean)| {
        values.contains(&(*number).into()) != values.contains(&(*boolean).into())
    })
}

const DATE: &str = concat!(
    r"[0-9]{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12][0-9]|3[01])",
    r"|(?:0[469]|11)-(?:0[1-9]|[12][0-9]|30)|02-(?:0[1-9]|1[0-9]|2[0-8]))",
);
const TIME: &str = r"(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]+)?";
const ZONE: &str = r"(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])";
const BYTE: &str = "(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])";

/// Formats that become types, the name of their test, and what every validator accepts.
static FORMATS: std::sync::LazyLock<Vec<(&str, &str, String)>> = std::sync::LazyLock::new(|| {
    let uuid = "[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}";
    let uuid4 =
        "[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-4[0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}";
    let label = "[a-zA-Z0-9]+(?:-[a-zA-Z0-9]+)*";
    let path = "(?:/(?:[a-zA-Z0-9_.~/=&?-]|%[0-9a-fA-F]{2})*)?";
    let url = format!(r"https?://{label}(?:\.{label})*(?::[0-9]{{1,4}})?{path}");
    vec![
        ("date-time", "_is_date_time", format!("{DATE}T{TIME}{ZONE}")),
        ("date", "_is_date", DATE.into()),
        ("time", "_is_time", format!("{TIME}{ZONE}")),
        ("uuid", "_is_uuid", uuid.into()),
        ("uuid4", "_is_uuid4", uuid4.into()),
        ("uri", "_is_uri", url.clone()),
        ("url", "_is_uri", url),
        ("ipv4", "_is_ipv4", format!(r"{BYTE}(?:\.{BYTE}){{3}}")),
        (
            "ipv6",
            "_is_ipv6",
            "(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}|::1".into(),
        ),
        (
            "byte",
            "_is_byte",
            "(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?".into(),
        ),
        ("decimal", "_is_decimal", r"-?[0-9]+(?:\.[0-9]+)?".into()),
    ]
});
