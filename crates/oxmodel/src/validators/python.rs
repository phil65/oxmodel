//! Checks as Python code: calls of small helper functions, and those functions.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use indexmap::IndexMap;

use super::{CheckId, Checks, Test};
use crate::ir::Constraint;
use crate::layout::Expr;
use crate::python;

/// What the tests of a module need: helpers and imports.
#[derive(Default)]
pub struct Used {
    helpers: BTreeSet<&'static str>,
}

impl Used {
    fn call(&mut self, name: &'static str, args: Vec<Expr>) -> Expr {
        self.helpers.insert(name);
        Expr::call(name, args)
    }

    fn name(&mut self, name: &'static str) -> Expr {
        self.helpers.insert(name);
        Expr::atom(name)
    }

    /// `_check({"uniqueItems": _unique})`
    pub fn check(&mut self, checks: &Checks, ids: &[CheckId], names: &Renamed) -> Expr {
        let args = self.tests(checks, ids, names);
        self.call("_check", args)
    }

    /// The same for a class; `constants`: properties that have to be there, but may be left out in
    /// Python.
    pub fn check_model(
        &mut self,
        checks: &Checks,
        ids: &[CheckId],
        names: &Renamed,
        constants: &BTreeSet<&str>,
    ) -> Expr {
        let mut args = self.tests(checks, ids, names);
        let about = Subjects::of(checks, ids);
        let constants = constants
            .iter()
            .filter(|name| about.count || about.has(name));
        let constants: Vec<Expr> = constants
            .map(|name| Expr::atom(python::string(name)))
            .collect();
        if constants.is_empty() {
            self.call("_check_model", args)
        } else {
            args.insert(0, Expr::list(constants));
            self.call("_check_constants", args)
        }
    }

    fn tests(&mut self, checks: &Checks, ids: &[CheckId], names: &Renamed) -> Vec<Expr> {
        // Several with the same keyword have to hold together.
        let mut tests: IndexMap<&str, Vec<Test>> = IndexMap::new();
        for id in ids {
            let (keyword, test) = checks.get(*id);
            tests.entry(keyword).or_default().push(test.clone());
        }
        let tests = tests.into_iter().map(|(keyword, tests)| {
            let test = self.test(checks, &Test::all(tests), &HashSet::new());
            Expr::prefixed(format!("{}: ", python::string(keyword)), test)
        });
        let mut args = vec![Expr::dict(tests.collect())];
        let about = Subjects::of(checks, ids);
        let names = names.iter().filter(|(wire, _)| about.has(wire));
        let names: BTreeSet<&String> = names.flat_map(|(_, names)| names).collect();
        args.extend(names.iter().map(|name| Expr::atom(python::string(name))));
        args
    }

    /// `later`: functions that are not defined yet where this is.
    pub fn test(&mut self, checks: &Checks, test: &Test, later: &HashSet<usize>) -> Expr {
        let tests = |this: &mut Self, tests: &[Test]| -> Vec<Expr> {
            let tests = tests.iter().map(|test| this.test(checks, test, later));
            tests.collect()
        };
        let number = |number: &u64| Expr::atom(number.to_string());
        let texts = |texts: &[String]| {
            let texts = texts.iter().map(|text| Expr::atom(python::string(text)));
            texts.collect::<Vec<_>>()
        };
        let map = |this: &mut Self, map: &[(String, Test)]| {
            let items = map.iter().map(|(key, test)| {
                let test = this.test(checks, test, later);
                Expr::prefixed(format!("{}: ", python::string(key)), test)
            });
            Expr::dict(items.collect())
        };
        match test {
            Test::Anything => self.name("_anything"),
            Test::Nothing => self.name("_nothing"),
            Test::Type(names) => {
                let names = names.iter().map(|name| Expr::atom(python::string(name)));
                let names = names.collect();
                self.call("_type", names)
            }
            Test::Whole => self.name("_whole"),
            Test::Enum(values) => {
                let values = values.iter().map(python::value).collect();
                self.call("_enum", values)
            }
            Test::Limit(kind, constraint) => {
                let kind = Expr::atom(python::string(kind));
                match constraint {
                    Constraint::Number("multiple_of", step) => {
                        self.call("_multiple_of", vec![Expr::atom(step.to_string())])
                    }
                    Constraint::Number(name, limit) => {
                        let helper = match *name {
                            "ge" => "_at_least",
                            "gt" => "_above",
                            "le" => "_at_most",
                            _ => "_below",
                        };
                        self.call(helper, vec![Expr::atom(limit.to_string())])
                    }
                    Constraint::Length("min_length", length) => {
                        self.call("_min_size", vec![kind, number(length)])
                    }
                    Constraint::Length(_, length) => {
                        self.call("_max_size", vec![kind, number(length)])
                    }
                    Constraint::Pattern(pattern) | Constraint::PythonPattern(pattern) => {
                        self.call("_pattern", vec![Expr::atom(python::string(pattern))])
                    }
                }
            }
            Test::Unique => self.name("_unique"),
            Test::Items(prefix, rest) => {
                let mut args = vec![self.test(checks, rest, later)];
                args.extend(tests(self, prefix));
                self.call("_items", args)
            }
            Test::Contains(test, min, max) => {
                let mut args = vec![self.test(checks, test, later)];
                if *min != 1 || max.is_some() {
                    args.push(number(min));
                }
                args.extend(max.iter().map(number));
                self.call("_contains", args)
            }
            Test::Required(names) => self.call("_required", texts(names)),
            Test::Properties {
                named,
                patterns,
                rest,
            } => {
                let mut args = vec![map(self, named)];
                if !patterns.is_empty() || **rest != Test::Anything {
                    args.push(map(self, patterns));
                    args.push(self.test(checks, rest, later));
                    return self.call("_all_properties", args);
                }
                self.call("_properties", args)
            }
            Test::PropertyNames(test) => {
                let test = self.test(checks, test, later);
                self.call("_property_names", vec![test])
            }
            Test::Dependent(tests) => {
                let tests = map(self, tests);
                self.call("_dependent", vec![tests])
            }
            Test::All(all) => {
                let all = tests(self, all);
                self.call("_all_of", all)
            }
            Test::Any(any) => {
                let any = tests(self, any);
                self.call("_any_of", any)
            }
            Test::One(one) => {
                let one = tests(self, one);
                self.call("_one_of", one)
            }
            Test::AtMostOne(one) => {
                let one = tests(self, one);
                self.call("_at_most_one", one)
            }
            Test::Not(test) => {
                let test = self.test(checks, test, later);
                self.call("_not", vec![test])
            }
            Test::If(test, then, other) => {
                let all = [test, then, other].map(|test| self.test(checks, test, later));
                self.call("_if", all.into())
            }
            Test::Call(function) => {
                let name = &checks.functions[*function].name;
                Expr::atom(if later.contains(function) {
                    format!("lambda value: {name}(value)")
                } else {
                    name.clone()
                })
            }
        }
    }

    /// The code of the helpers and what they import, see [`Helper::imports`].
    pub fn code(&mut self) -> (String, Vec<(&'static str, &'static str)>) {
        loop {
            let needed = HELPERS.iter().filter(|h| self.helpers.contains(h.name));
            let needed: Vec<&str> = needed.flat_map(|h| h.needs.iter().copied()).collect();
            let before = self.helpers.len();
            self.helpers.extend(needed);
            if self.helpers.len() == before {
                break;
            }
        }
        let mut code = String::from(
            "\ntype _Test = Callable[[Any], bool]\ntype _Tests = dict[str, _Test]\n\
             type _Names = tuple[str, ...]\n",
        );
        let mut imports = vec![("collections.abc", "Callable"), ("typing", "Any")];
        for helper in HELPERS.iter().filter(|h| self.helpers.contains(h.name)) {
            code.push_str("\n\n");
            code.push_str(helper.code.trim_start_matches('\n'));
            imports.extend(helper.imports);
        }
        (code, imports)
    }
}

/// The names of attributes by the property they are for, where these differ.
pub type Renamed = BTreeMap<String, BTreeSet<String>>;

/// The properties that some checks look at.
struct Subjects<'t> {
    names: HashSet<&'t str>,
    /// They look at the names of all properties, or only at how many there are.
    all: bool,
    count: bool,
}

impl<'t> Subjects<'t> {
    fn of(checks: &'t Checks, ids: &[CheckId]) -> Self {
        let mut found = Self {
            names: HashSet::new(),
            all: false,
            count: false,
        };
        let own = ids.iter().map(|id| &checks.get(*id).1);
        let functions = checks.functions(ids).into_iter();
        for test in own.chain(functions.map(|index| &checks.functions[index].test)) {
            test.walk(&mut |test| match test {
                Test::Required(names) => found.names.extend(names.iter().map(String::as_str)),
                Test::Properties {
                    named, patterns, ..
                } => {
                    found
                        .names
                        .extend(named.iter().map(|(name, _)| name.as_str()));
                    found.all |= !patterns.is_empty();
                }
                Test::Dependent(tests) => {
                    found
                        .names
                        .extend(tests.iter().map(|(name, _)| name.as_str()));
                }
                Test::PropertyNames(_) | Test::Enum(_) => found.all = true,
                Test::Limit("object", _) => found.count = true,
                _ => {}
            });
        }
        found
    }

    fn has(&self, name: &str) -> bool {
        self.all || self.names.contains(name)
    }
}

struct Helper {
    name: &'static str,
    needs: &'static [&'static str],
    /// (module, name); a module without a name is imported itself.
    imports: &'static [(&'static str, &'static str)],
    code: &'static str,
}

const fn helper(
    name: &'static str,
    needs: &'static [&'static str],
    imports: &'static [(&'static str, &'static str)],
    code: &'static str,
) -> Helper {
    Helper {
        name,
        needs,
        imports,
        code,
    }
}

/// Names the code of the helpers imports, with their modules: no class can have them then.
pub const IMPORTED: &[(&str, &str)] = &[
    ("pydantic", "BeforeValidator"),
    ("collections.abc", "Callable"),
    ("fractions", "Fraction"),
    ("pydantic", "ValidationInfo"),
    ("pydantic", "model_validator"),
];

/// Python functions, in the order they are written in. All statements fit in a line of 88
/// characters, so there is nothing to format.
const HELPERS: &[Helper] = &[
    helper(
        "_check",
        &["_refuse"],
        &[
            ("pydantic", "BeforeValidator"),
            ("pydantic", "ValidationInfo"),
        ],
        r#"
def _check(tests: _Tests, *names: str) -> BeforeValidator:
    """Test a value as it comes in; `names` are attributes with an alias."""

    def check(value: Any, info: ValidationInfo) -> Any:
        _refuse(value, tests, names, info.mode)
        return value

    return BeforeValidator(check)
"#,
    ),
    helper(
        "_check_model",
        &["_refuse", "_is_payload"],
        &[
            ("pydantic", "ValidationInfo"),
            ("pydantic", "model_validator"),
        ],
        r#"
def _check_model(tests: _Tests, *names: str) -> Any:
    """Test the properties of a model as they come in."""

    def check(cls: type[Any], value: Any, info: ValidationInfo) -> Any:
        if info.mode == "json" or _is_payload(cls, value):
            _refuse(value, tests, names, info.mode)
        return value

    return model_validator(mode="before")(check)
"#,
    ),
    helper(
        "_check_constants",
        &["_refuse", "_is_payload"],
        &[
            ("pydantic", "ValidationInfo"),
            ("pydantic", "model_validator"),
        ],
        r#"
def _check_constants(constants: list[str], tests: _Tests, *names: str) -> Any:
    """The same for a model with constants that Python code can leave out."""

    def check(cls: type[Any], value: Any, info: ValidationInfo) -> Any:
        payload = info.mode == "json" or _is_payload(cls, value)
        if payload and info.mode != "json":
            # `constants` has those of subclasses too.
            own = {field.alias or name for name, field in cls.model_fields.items()}
            payload = all(name in value for name in constants if name in own)
        if payload:
            _refuse(value, tests, names, info.mode)
        return value

    return model_validator(mode="before")(check)
"#,
    ),
    helper(
        "_is_payload",
        &[],
        &[],
        r#"
def _is_payload(cls: type[Any], value: Any) -> bool:
    """Whether these are properties, not all attributes of a model that is changed."""
    if not isinstance(value, dict):
        return False
    assignable = cls.model_config.get("validate_assignment")
    return not (assignable and cls.model_fields.keys() <= value.keys())
"#,
    ),
    helper(
        "_refuse",
        &["_is_json"],
        &[],
        r#"
def _refuse(value: Any, tests: _Tests, names: _Names, mode: str) -> None:
    if mode == "strings":
        return
    for keyword, test in tests.items():
        try:
            valid = test(value)
        except (RecursionError, ValueError):
            continue  # Too deep, or not a number of JSON.
        # A test only knows JSON, not the objects that Python code may pass.
        if not valid and (mode == "json" or _is_json(value, names)):
            msg = f"does not match `{keyword}` of the schema"
            raise ValueError(msg)
"#,
    ),
    helper(
        "_is_json",
        &[],
        &[],
        r#"
def _is_json(value: Any, names: _Names) -> bool:
    if type(value) is dict:
        keys = all(type(key) is str and key not in names for key in value)
        return keys and all(_is_json(item, names) for item in value.values())
    if type(value) is list:
        return all(_is_json(item, names) for item in value)
    return value is None or type(value) in (str, bool, int, float)
"#,
    ),
    helper(
        "_kind",
        &[],
        &[],
        r#"
def _kind(value: Any) -> str:
    """The type in JSON Schema, where `1.0` is an integer."""
    if isinstance(value, float):
        return "integer" if value.is_integer() else "number"
    if value is None:
        return "null"
    names = {str: "string", bool: "boolean", int: "integer", list: "array"}
    return "object" if type(value) is dict else names.get(type(value), "")
"#,
    ),
    helper(
        "_key",
        &[],
        &[],
        r#"
def _key(value: Any) -> object:
    """The same for equal JSON: `1` and `1.0` are equal, `1` and `true` are not."""
    if isinstance(value, bool):
        return ("bool", value)
    if isinstance(value, list):
        return ("list", *map(_key, value))
    if isinstance(value, dict):
        return frozenset((key, _key(item)) for key, item in value.items())
    return value if value is None or isinstance(value, str | int | float) else id(value)
"#,
    ),
    helper(
        "_anything",
        &[],
        &[],
        "
def _anything(_value: Any) -> bool:
    return True
",
    ),
    helper(
        "_nothing",
        &[],
        &[],
        "
def _nothing(_value: Any) -> bool:
    return False
",
    ),
    helper(
        "_type",
        &["_kind"],
        &[],
        r#"
def _type(*names: str) -> _Test:
    kinds = {*names, "integer"} if "number" in names else {*names}
    return lambda value: _kind(value) in kinds
"#,
    ),
    helper(
        "_whole",
        &[],
        &[],
        r#"
def _whole(value: Any) -> bool:
    return type(value) is int
"#,
    ),
    helper(
        "_enum",
        &["_key"],
        &[],
        "
def _enum(*values: Any) -> _Test:
    keys = {_key(value) for value in values}
    return lambda value: _key(value) in keys
",
    ),
    helper(
        "_at_least",
        &["_number"],
        &[],
        "
def _at_least(limit: float) -> _Test:
    return lambda value: not _number(value) or value >= limit
",
    ),
    helper(
        "_above",
        &["_number"],
        &[],
        "
def _above(limit: float) -> _Test:
    return lambda value: not _number(value) or value > limit
",
    ),
    helper(
        "_at_most",
        &["_number"],
        &[],
        "
def _at_most(limit: float) -> _Test:
    return lambda value: not _number(value) or value <= limit
",
    ),
    helper(
        "_below",
        &["_number"],
        &[],
        "
def _below(limit: float) -> _Test:
    return lambda value: not _number(value) or value < limit
",
    ),
    helper(
        "_multiple_of",
        &["_number"],
        &[("fractions", "Fraction")],
        "
def _multiple_of(step: float) -> _Test:
    exact = Fraction(str(step))
    return lambda value: not _number(value) or Fraction(str(value)) % exact == 0
",
    ),
    helper(
        "_number",
        &[],
        &[],
        "
def _number(value: Any) -> bool:
    return type(value) in (int, float)
",
    ),
    helper(
        "_min_size",
        &["_kind"],
        &[],
        "
def _min_size(kind: str, size: int) -> _Test:
    return lambda value: _kind(value) != kind or len(value) >= size
",
    ),
    helper(
        "_max_size",
        &["_kind"],
        &[],
        "
def _max_size(kind: str, size: int) -> _Test:
    return lambda value: _kind(value) != kind or len(value) <= size
",
    ),
    helper(
        "_pattern",
        &[],
        &[("re", "")],
        "
def _pattern(pattern: str) -> _Test:
    search = re.compile(pattern).search
    return lambda value: not isinstance(value, str) or search(value) is not None
",
    ),
    helper(
        "_unique",
        &["_key"],
        &[],
        "
def _unique(value: Any) -> bool:
    return not isinstance(value, list) or len({*map(_key, value)}) == len(value)
",
    ),
    helper(
        "_items",
        &[],
        &[],
        r#"
def _items(rest: _Test, *first: _Test) -> _Test:
    """Test the first items with a test of their own, and the rest with one for all."""

    def test(value: Any) -> bool:
        if not isinstance(value, list):
            return True
        tests = (*first, *[rest] * (len(value) - len(first)))
        return all(test(item) for test, item in zip(tests, value, strict=False))

    return test
"#,
    ),
    helper(
        "_contains",
        &[],
        &[],
        "
def _contains(test: _Test, low: int = 1, high: float = float(\"inf\")) -> _Test:
    def check(value: Any) -> bool:
        return not isinstance(value, list) or low <= sum(map(test, value)) <= high

    return check
",
    ),
    helper(
        "_required",
        &[],
        &[],
        "
def _required(*names: str) -> _Test:
    return lambda value: not isinstance(value, dict) or value.keys() >= {*names}
",
    ),
    helper(
        "_properties",
        &[],
        &[],
        "
def _properties(tests: _Tests) -> _Test:
    def test(value: Any) -> bool:
        if not isinstance(value, dict):
            return True
        return all(test(value[name]) for name, test in tests.items() if name in value)

    return test
",
    ),
    helper(
        "_all_properties",
        &[],
        &[("re", "")],
        r#"
def _all_properties(tests: _Tests, patterns: _Tests, rest: _Test) -> _Test:
    """Test properties by name and by patterns, and those without either with `rest`."""
    searches = [(re.compile(key).search, test) for key, test in patterns.items()]

    def find(name: str) -> list[_Test]:
        found = [test for search, test in searches if search(str(name))]
        return [*found, tests[name]] if name in tests else found or [rest]

    def test(value: Any) -> bool:
        if not isinstance(value, dict):
            return True
        return all(test(item) for name, item in value.items() for test in find(name))

    return test
"#,
    ),
    helper(
        "_property_names",
        &[],
        &[],
        "
def _property_names(test: _Test) -> _Test:
    return lambda value: not isinstance(value, dict) or all(map(test, value))
",
    ),
    helper(
        "_dependent",
        &[],
        &[],
        r#"
def _dependent(tests: _Tests) -> _Test:
    """Test an object further if it has a property."""

    def test(value: Any) -> bool:
        if not isinstance(value, dict):
            return True
        return all(test(value) for name, test in tests.items() if name in value)

    return test
"#,
    ),
    helper(
        "_all_of",
        &[],
        &[],
        "
def _all_of(*tests: _Test) -> _Test:
    return lambda value: all(test(value) for test in tests)
",
    ),
    helper(
        "_any_of",
        &[],
        &[],
        "
def _any_of(*tests: _Test) -> _Test:
    return lambda value: any(test(value) for test in tests)
",
    ),
    helper(
        "_one_of",
        &[],
        &[],
        "
def _one_of(*tests: _Test) -> _Test:
    return lambda value: sum(test(value) for test in tests) == 1
",
    ),
    helper(
        "_at_most_one",
        &[],
        &[],
        "
def _at_most_one(*tests: _Test) -> _Test:
    return lambda value: sum(test(value) for test in tests) < 2
",
    ),
    helper(
        "_not",
        &[],
        &[],
        "
def _not(test: _Test) -> _Test:
    return lambda value: not test(value)
",
    ),
    helper(
        "_if",
        &[],
        &[],
        "
def _if(test: _Test, then: _Test, other: _Test) -> _Test:
    return lambda value: then(value) if test(value) else other(value)
",
    ),
];
