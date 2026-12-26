//! What has to hold for a value, and whether it does for one that is known already (a default).

use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};

use indexmap::IndexSet;
use serde_json::{Map, Value};

use crate::finalize::satisfies;
use crate::ir::Constraint;

/// How many tests in one another, and how many in all, are tried on a value that is known.
const MAX_CALLS: usize = 200;
const MAX_STEPS: usize = 100_000;

/// Something a value has to satisfy, as Python tests it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Test {
    Anything,
    Nothing,
    Type(Vec<&'static str>),
    /// An integer that isn't written as `1.0`.
    Whole,
    Enum(Vec<Value>),
    /// A bound of a number or a length, for values of a type.
    Limit(&'static str, Constraint),
    Unique,
    Items(Vec<Test>, Box<Test>),
    Contains(Box<Test>, u64, Option<u64>),
    Required(Vec<String>),
    Properties {
        named: Vec<(String, Test)>,
        patterns: Vec<(String, Test)>,
        rest: Box<Test>,
    },
    PropertyNames(Box<Test>),
    /// What has to hold if a property is there.
    Dependent(Vec<(String, Test)>),
    All(Vec<Test>),
    Any(Vec<Test>),
    One(Vec<Test>),
    AtMostOne(Vec<Test>),
    Not(Box<Test>),
    If(Box<Test>, Box<Test>, Box<Test>),
    /// One of [`Checks::functions`].
    Call(usize),
}

impl Test {
    pub fn all(tests: Vec<Self>) -> Self {
        let mut all = IndexSet::new();
        for test in tests {
            match test {
                Self::Anything => {}
                Self::Nothing => return Self::Nothing,
                Self::All(inner) => all.extend(inner),
                other => {
                    all.insert(other);
                }
            }
        }
        match all.len() {
            0 => Self::Anything,
            1 => all.pop().expect("one"),
            _ => Self::All(all.into_iter().collect()),
        }
    }

    pub fn any(tests: Vec<Self>) -> Self {
        let mut any = IndexSet::new();
        for test in tests {
            match test {
                Self::Nothing => {}
                Self::Anything => return Self::Anything,
                Self::Any(inner) => any.extend(inner),
                other => {
                    any.insert(other);
                }
            }
        }
        match any.len() {
            0 => Self::Nothing,
            1 => any.pop().expect("one"),
            _ => Self::Any(any.into_iter().collect()),
        }
    }

    pub fn at_most_one(mut tests: Vec<Self>) -> Self {
        tests.retain(|test| *test != Self::Nothing);
        if tests.len() < 2 {
            Self::Anything
        } else {
            Self::AtMostOne(tests)
        }
    }

    pub fn not(self) -> Self {
        match self {
            Self::Anything => Self::Nothing,
            Self::Nothing => Self::Anything,
            Self::Not(inner) => *inner,
            other => Self::Not(Box::new(other)),
        }
    }

    pub fn items(prefix: Vec<Self>, rest: Self) -> Self {
        let mut prefix = prefix;
        while prefix.last() == Some(&rest) {
            prefix.pop();
        }
        if prefix.is_empty() && rest == Self::Anything {
            Self::Anything
        } else {
            Self::Items(prefix, Box::new(rest))
        }
    }

    pub fn properties(
        mut named: Vec<(String, Self)>,
        patterns: Vec<(String, Self)>,
        rest: Self,
    ) -> Self {
        if rest == Self::Anything {
            named.retain(|(_, test)| *test != Self::Anything);
            if named.is_empty() && patterns.iter().all(|(_, test)| *test == Self::Anything) {
                return Self::Anything;
            }
        }
        Self::Properties {
            named,
            patterns,
            rest: Box::new(rest),
        }
    }

    pub fn dependent(mut tests: Vec<(String, Self)>) -> Self {
        tests.retain(|(_, test)| *test != Self::Anything);
        if tests.is_empty() {
            Self::Anything
        } else {
            Self::Dependent(tests)
        }
    }

    pub fn walk<'t>(&'t self, f: &mut impl FnMut(&'t Self)) {
        f(self);
        match self {
            Self::Items(prefix, rest) => {
                prefix.iter().for_each(|test| test.walk(f));
                rest.walk(f);
            }
            Self::Properties {
                named,
                patterns,
                rest,
            } => {
                named.iter().for_each(|(_, test)| test.walk(f));
                patterns.iter().for_each(|(_, test)| test.walk(f));
                rest.walk(f);
            }
            Self::Dependent(tests) => tests.iter().for_each(|(_, test)| test.walk(f)),
            Self::Contains(test, ..) | Self::PropertyNames(test) | Self::Not(test) => test.walk(f),
            Self::All(tests) | Self::Any(tests) | Self::One(tests) | Self::AtMostOne(tests) => {
                tests.iter().for_each(|test| test.walk(f));
            }
            Self::If(test, then, other) => [test, then, other].iter().for_each(|test| test.walk(f)),
            Self::Anything
            | Self::Nothing
            | Self::Type(_)
            | Self::Whole
            | Self::Enum(_)
            | Self::Limit(..)
            | Self::Unique
            | Self::Required(_)
            | Self::Call(_) => {}
        }
    }
}

/// Index of a check in [`Checks::checks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CheckId(usize);

/// A test for a schema that is used in several places, or in itself.
pub struct Function {
    pub name: String,
    pub test: Test,
    /// What it leaves open, apart from the ones it calls.
    pub open: BTreeSet<String>,
}

/// All checks of a module.
#[derive(Default)]
pub struct Checks {
    /// With the keyword each is about.
    checks: IndexSet<(String, Test)>,
    pub functions: Vec<Function>,
}

impl Checks {
    pub fn add(&mut self, keyword: &str, test: Test) -> CheckId {
        CheckId(self.checks.insert_full((keyword.into(), test)).0)
    }

    /// The same check for a value that may be `null` as well.
    pub fn allow_null(&mut self, id: CheckId) -> CheckId {
        if self.hold(&[id], &Value::Null) == Some(true) {
            return id;
        }
        let (keyword, test) = self.get(id).clone();
        self.add(&keyword, Test::any(vec![Test::Type(vec!["null"]), test]))
    }

    pub fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }

    pub fn get(&self, id: CheckId) -> &(String, Test) {
        &self.checks[id.0]
    }

    /// Whether a check is nothing but a list with all of some values, and maybe `null`.
    pub fn only_lists(&self, id: CheckId, values: &[Value]) -> bool {
        let lists = match &self.get(id).1 {
            Test::Enum(_) => true,
            Test::Any(tests) => tests
                .iter()
                .all(|test| matches!(test, Test::Enum(_)) || *test == Test::Type(vec!["null"])),
            _ => false,
        };
        let holds = |value| self.hold(&[id], value) == Some(true);
        lists && values.iter().all(holds)
    }

    /// The tests that these need, those they need themselves first as far as that is possible.
    pub fn functions<'i>(&self, ids: impl IntoIterator<Item = &'i CheckId>) -> Vec<usize> {
        self.called(ids.into_iter().map(|id| &self.get(*id).1))
    }

    pub fn called<'t>(&self, tests: impl Iterator<Item = &'t Test>) -> Vec<usize> {
        fn visit(checks: &Checks, test: &Test, seen: &mut HashSet<usize>, out: &mut Vec<usize>) {
            let mut calls = Vec::new();
            test.walk(&mut |test| {
                if let Test::Call(function) = test {
                    calls.push(*function);
                }
            });
            for function in calls {
                if seen.insert(function) {
                    visit(checks, &checks.functions[function].test, seen, out);
                    out.push(function);
                }
            }
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for test in tests {
            visit(self, test, &mut seen, &mut out);
        }
        out
    }

    pub fn function(&self, index: usize) -> &Function {
        &self.functions[index]
    }

    /// Whether a value satisfies some checks; `None` if in doubt.
    pub fn hold(&self, ids: &[CheckId], value: &Value) -> Option<bool> {
        let steps = Cell::new(MAX_STEPS);
        let held = ids
            .iter()
            .map(|id| self.holds(&self.get(*id).1, value, 0, &steps));
        held.reduce(|a, b| match (a, b) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        })
        .unwrap_or(Some(true))
    }

    /// What Python makes of a test; `None` if in doubt.
    fn holds(&self, test: &Test, value: &Value, depth: usize, steps: &Cell<usize>) -> Option<bool> {
        // Functions may call themselves with the same value, or each other very often.
        steps.set(steps.get().checked_sub(1)?);
        if depth > MAX_CALLS {
            return None;
        }
        let holds = |test: &Test, value: &Value| self.holds(test, value, depth + 1, steps);
        let count = |tests: &[Test]| {
            tests.iter().try_fold(0, |count, test| {
                Some(count + usize::from(holds(test, value)?))
            })
        };
        let object = value.as_object();
        Some(match test {
            Test::Anything => true,
            Test::Nothing => false,
            Test::Type(names) => {
                let kind = kind(value);
                names.contains(&kind) || (kind == "integer" && names.contains(&"number"))
            }
            Test::Whole => value.is_i64() || value.is_u64(),
            Test::Enum(values) => values.iter().any(|other| equal(other, value)),
            Test::Limit(name, constraint) => {
                let kind = kind(value);
                let applies = kind == *name || (*name == "number" && kind == "integer");
                !applies || satisfies(constraint, value)
            }
            Test::Unique => value.as_array().is_none_or(|items| {
                let mut pairs = items.iter().enumerate();
                pairs.all(|(i, item)| !items[..i].iter().any(|other| equal(other, item)))
            }),
            Test::Items(prefix, rest) => {
                for (i, item) in value.as_array().into_iter().flatten().enumerate() {
                    if !holds(prefix.get(i).unwrap_or(rest), item)? {
                        return Some(false);
                    }
                }
                true
            }
            Test::Contains(test, min, max) => {
                let Some(items) = value.as_array() else {
                    return Some(true);
                };
                let mut count = 0;
                for item in items {
                    count += u64::from(holds(test, item)?);
                }
                count >= *min && max.is_none_or(|max| count <= max)
            }
            Test::Required(names) => {
                object.is_none_or(|map| names.iter().all(|name| map.contains_key(name)))
            }
            Test::Properties {
                named,
                patterns,
                rest,
            } => {
                for (key, item) in object.into_iter().flatten() {
                    let mut tests: Vec<&Test> = named
                        .iter()
                        .filter(|(name, _)| name == key)
                        .map(|(_, test)| test)
                        .collect();
                    for (pattern, test) in patterns {
                        let constraint = Constraint::PythonPattern(pattern.clone());
                        if satisfies(&constraint, &key.as_str().into()) {
                            tests.push(test);
                        }
                    }
                    if tests.is_empty() {
                        tests.push(rest);
                    }
                    for test in tests {
                        if !holds(test, item)? {
                            return Some(false);
                        }
                    }
                }
                true
            }
            Test::PropertyNames(test) => {
                for key in object.into_iter().flat_map(Map::keys) {
                    if !holds(test, &key.as_str().into())? {
                        return Some(false);
                    }
                }
                true
            }
            Test::Dependent(tests) => {
                for (name, test) in tests {
                    if object.is_some_and(|map| map.contains_key(name)) && !holds(test, value)? {
                        return Some(false);
                    }
                }
                true
            }
            Test::All(tests) => count(tests)? == tests.len(),
            Test::Any(tests) => count(tests)? > 0,
            Test::One(tests) => count(tests)? == 1,
            Test::AtMostOne(tests) => count(tests)? < 2,
            Test::Not(test) => !holds(test, value)?,
            Test::If(test, then, other) => {
                let next = if holds(test, value)? { then } else { other };
                holds(next, value)?
            }
            Test::Call(function) => holds(&self.functions[*function].test, value)?,
        })
    }
}

/// The type of a value; `1.0` is an integer.
pub fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) => {
            if number.as_f64().is_some_and(|number| number.fract() != 0.0) {
                "number"
            } else {
                "integer"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Equal in JSON, where `1` and `1.0` are the same number, wherever they are.
pub fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x == y || ((x.is_f64() || y.is_f64()) && x.as_f64() == y.as_f64())
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            let same = |(key, a): (&String, &Value)| b.get(key).is_some_and(|b| equal(a, b));
            a.len() == b.len() && a.iter().all(same)
        }
        _ => a == b,
    }
}
