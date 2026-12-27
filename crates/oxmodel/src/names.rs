//! Python names for schemas and properties.

use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use crate::unicode::{is_continue, is_start};

const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Names a generated module may import or read, so no class can have them.
const RESERVED_TYPES: &[&str] = &[
    "Annotated",
    "Any",
    "AnyUrl",
    "AwareDatetime",
    "Base64Bytes",
    "BaseModel",
    "ConfigDict",
    "Decimal",
    "Field",
    "IPv4Address",
    "IPv6Address",
    "Literal",
    "PlainSerializer",
    "UUID",
];

/// The module a name is from that generated code reads: nothing else can be imported with it.
pub fn home(name: &str) -> Option<&'static str> {
    Some(match name {
        "Annotated" | "Any" | "Literal" | "NotRequired" | "TypedDict" => "typing",
        "dataclass" | "field" => "dataclasses",
        "Decimal" => "decimal",
        "Enum" | "IntEnum" | "StrEnum" => "enum",
        "IPv4Address" | "IPv6Address" => "ipaddress",
        "UUID" => "uuid",
        "bool" | "bytes" | "dict" | "float" | "int" | "list" | "str" | "tuple" => "builtins",
        // Names for whole modules.
        "dt" | "re" | "msgspec" => "",
        name if RESERVED_TYPES.contains(&name) => "pydantic",
        _ => return None,
    })
}

/// The builtins of Python 3.15 that a class can have the name of.
const BUILTINS: &[&str] = &[
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "BaseException",
    "BaseExceptionGroup",
    "BlockingIOError",
    "BrokenPipeError",
    "BufferError",
    "BytesWarning",
    "ChildProcessError",
    "ConnectionAbortedError",
    "ConnectionError",
    "ConnectionRefusedError",
    "ConnectionResetError",
    "DeprecationWarning",
    "EOFError",
    "Ellipsis",
    "EncodingWarning",
    "EnvironmentError",
    "Exception",
    "ExceptionGroup",
    "FileExistsError",
    "FileNotFoundError",
    "FloatingPointError",
    "FutureWarning",
    "GeneratorExit",
    "IOError",
    "ImportCycleError",
    "ImportError",
    "ImportWarning",
    "IndentationError",
    "IndexError",
    "InterruptedError",
    "IsADirectoryError",
    "KeyError",
    "KeyboardInterrupt",
    "LookupError",
    "MemoryError",
    "ModuleNotFoundError",
    "NameError",
    "NotADirectoryError",
    "NotImplemented",
    "NotImplementedError",
    "OSError",
    "OverflowError",
    "PendingDeprecationWarning",
    "PermissionError",
    "ProcessLookupError",
    "PythonFinalizationError",
    "RecursionError",
    "ReferenceError",
    "ResourceWarning",
    "RuntimeError",
    "RuntimeWarning",
    "StopAsyncIteration",
    "StopIteration",
    "SyntaxError",
    "SyntaxWarning",
    "SystemError",
    "SystemExit",
    "TabError",
    "TimeoutError",
    "TypeError",
    "UnboundLocalError",
    "UnicodeDecodeError",
    "UnicodeEncodeError",
    "UnicodeError",
    "UnicodeTranslateError",
    "UnicodeWarning",
    "UserWarning",
    "ValueError",
    "Warning",
    "WindowsError",
    "ZeroDivisionError",
];

/// Attributes of `BaseModel` and its metaclass a field would hide, and `Config`, which Pydantic
/// takes for the configuration.
const RESERVED_FIELDS: &[&str] = &[
    "Config",
    "construct",
    "copy",
    "dict",
    "from_orm",
    "json",
    "model_computed_fields",
    "model_config",
    "model_construct",
    "model_copy",
    "model_dump",
    "model_dump_json",
    "model_extra",
    "model_fields",
    "model_fields_set",
    "model_json_schema",
    "model_parametrized_name",
    "model_post_init",
    "model_rebuild",
    "model_validate",
    "model_validate_json",
    "model_validate_strings",
    "mro",
    "parse_file",
    "parse_obj",
    "parse_raw",
    "register",
    "schema",
    "schema_json",
    "update_forward_refs",
    "validate",
];

pub fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || is_start(c)) && chars.all(is_continue)
}

pub fn is_keyword(name: &str) -> bool {
    KEYWORDS.contains(&name)
}

pub fn is_builtin(name: &str) -> bool {
    BUILTINS.binary_search(&name).is_ok()
}

/// The form in which Python knows an identifier: `µs` with the micro sign is the same name as with
/// the Greek letter.
pub fn normalize(name: String) -> String {
    if name.is_ascii() {
        name
    } else {
        name.nfkc().collect()
    }
}

/// `simple-user` → `SimpleUser`, `cvss_v3` → `CvssV3`; capitals inside words stay.
pub fn pascal_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut start = true;
    for c in name.chars() {
        if c == '_' || !is_continue(c) {
            start = true;
        } else if start {
            // Some letters are older than their capital.
            if c.to_uppercase().all(is_continue) {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
            start = false;
        } else {
            out.push(c);
        }
    }
    normalize(out)
}

/// `userID` → `user_id`, `HTTPServer` → `http_server`.
pub fn snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let after_lower = i > 0 && (chars[i - 1].is_lowercase() || chars[i - 1].is_numeric());
            let ends_acronym = i > 0
                && chars[i - 1].is_uppercase()
                && chars.get(i + 1).is_some_and(|next| next.is_lowercase());
            if (after_lower || ends_acronym) && !out.ends_with('_') {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// What `pydantic.alias_generators.to_camel` returns; `None` for names that are not ASCII.
pub fn to_camel(name: &str) -> Option<String> {
    if !name.is_ascii() {
        return None;
    }
    let bytes = name.as_bytes();
    let unchanged = bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.iter().all(u8::is_ascii_alphanumeric)
        && !bytes
            .windows(2)
            .any(|pair| pair[0].is_ascii_digit() && pair[1].is_ascii_lowercase());
    if unchanged {
        return Some(name.into());
    }
    let mut out = String::with_capacity(name.len());
    let mut first = true;
    for (i, &c) in bytes.iter().enumerate() {
        let before = i.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(i + 1);
        if c.is_ascii_alphabetic() {
            let starts = !before.is_some_and(|c| c.is_ascii_alphabetic());
            // Only a letter with nothing but underscores before it is made small again.
            let upper = starts && !(first && bytes[..i].iter().all(|c| *c == b'_'));
            out.push(char::from(if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }));
            first = false;
        } else if c != b'_'
            || !before.is_some_and(|c| c.is_ascii_alphanumeric())
            || !after.is_some_and(u8::is_ascii_alphanumeric)
        {
            out.push(char::from(c));
        }
    }
    Some(out)
}

/// The names of classes and aliases, each given out once.
pub struct TypeNames {
    used: HashSet<String>,
}

impl TypeNames {
    /// `extra`: a further name the module imports.
    pub fn new(extra: Option<&str>) -> Self {
        let used = RESERVED_TYPES
            .iter()
            .copied()
            .chain(extra)
            .map(String::from)
            .collect();
        Self { used }
    }

    /// A valid class name for some text, not checked for being free.
    pub fn candidate(text: &str) -> String {
        let name = pascal_case(text);
        match name.chars().next() {
            None => "Model".into(),
            Some(c) if is_start(c) && !is_keyword(&name) => name,
            Some(_) => format!("Model{name}"),
        }
    }

    /// Don't give out a name that is in use elsewhere.
    pub fn reserve(&mut self, name: &str) {
        self.used.insert(name.into());
    }

    pub fn is_free(&self, name: &str) -> bool {
        !self.used.contains(name)
    }

    /// Take a name, with a number if it is in use (`Pet`, `Pet2`, ...).
    pub fn take(&mut self, name: &str) -> String {
        let mut candidate = normalize(name.into());
        if RESERVED_TYPES.contains(&&*candidate) {
            candidate.push_str("Model");
        }
        let stem = candidate.clone();
        let separator = if stem.ends_with(|c: char| c.is_ascii_digit()) {
            "_"
        } else {
            ""
        };
        let mut number = 2;
        while !self.used.insert(candidate.clone()) {
            candidate = format!("{stem}{separator}{number}");
            number += 1;
        }
        candidate
    }
}

/// Whether a field of a Pydantic model can't be called like this.
pub fn is_attribute(name: &str) -> bool {
    RESERVED_FIELDS.contains(&name)
}

/// The attribute for a property. `taken` tells which names can't be used in this class.
pub fn field_name(wire: &str, snake: bool, taken: impl Fn(&str) -> bool) -> String {
    let mut name = sanitize_field(wire);
    if snake {
        name = snake_case(&name);
    }
    let bad = |name: &str| is_keyword(name) || taken(name);
    if !bad(&name) {
        return name;
    }
    // A field with the name of its type (`Config: Config`): `config` reads better than `Config_`.
    let lower = snake_case(&name);
    if lower != name && !bad(&lower) {
        return lower;
    }
    name.push('_');
    let stem = name.clone();
    let mut number = 2;
    while bad(&name) {
        name = format!("{stem}{number}");
        number += 1;
    }
    name
}

fn sanitize_field(wire: &str) -> String {
    let (prefix, rest) = match wire.as_bytes() {
        [b'+', b'0'..=b'9', ..] => ("plus_", &wire[1..]),
        [b'-', b'0'..=b'9', ..] => ("minus_", &wire[1..]),
        _ => ("", wire),
    };
    let mut name = String::from(prefix);
    for c in rest.chars() {
        if is_continue(c) {
            name.push(c);
        } else if !name.ends_with('_') {
            name.push('_');
        }
    }
    let name = normalize(name);
    // A leading underscore makes a private attribute.
    let trimmed = name.trim_start_matches('_');
    let trimmed = if is_identifier(wire) {
        trimmed
    } else {
        trimmed.trim_end_matches('_')
    };
    match trimmed.chars().next() {
        None => "field".into(),
        Some(c) if is_start(c) => trimmed.into(),
        Some(_) => format!("field_{trimmed}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names() {
        for (text, name) in [
            ("simple-user", "SimpleUser"),
            ("billing.credit_grant", "BillingCreditGrant"),
            ("cvss_v3", "CvssV3"),
            ("HTTPError", "HTTPError"),
            ("404 response", "Model404Response"),
            ("", "Model"),
            ("none", "ModelNone"),
            ("größe", "Größe"),
            ("cafe\u{301}", "Café"),
            ("名前・カナ", "名前カナ"),
            ("\u{19b}a", "\u{19b}a"),
            ("\u{ff26}ield", "Field"),
        ] {
            assert_eq!(TypeNames::candidate(text), name);
        }
        let mut names = TypeNames::new(None);
        assert_eq!(names.take("Pet"), "Pet");
        assert_eq!(names.take("Pet"), "Pet2");
        assert_eq!(names.take("Field"), "FieldModel");
        assert_eq!(names.take("\u{ff26}ield"), "FieldModel2");
        assert_eq!(names.take("Sha1"), "Sha1");
        assert_eq!(names.take("Sha1"), "Sha1_2");
        assert!(BUILTINS.is_sorted());
        assert!(is_builtin("TimeoutError") && !is_builtin("Timeout"));
    }

    #[test]
    fn field_names() {
        for (wire, name) in [
            ("id", "id"),
            ("userName", "userName"),
            ("_links", "links"),
            ("+1", "plus_1"),
            ("-1", "minus_1"),
            ("@type", "type"),
            ("$ref", "ref"),
            ("content-type", "content_type"),
            ("in", "in_"),
            ("schema", "schema_"),
            ("register", "register_"),
            ("Config", "config"),
            ("model_config", "model_config_"),
            ("2fa", "field_2fa"),
            ("trailing_", "trailing_"),
            ("\u{b5}s", "\u{3bc}s"),
            ("cafe\u{301}", "café"),
            ("名前・カナ", "名前_カナ"),
            ("\u{558}", "field"),
            ("\u{ff43}lass", "class_"),
            ("a[]", "a"),
            ("", "field"),
            ("***", "field"),
        ] {
            assert_eq!(field_name(wire, false, is_attribute), name, "{wire}");
        }
        assert_eq!(field_name("Config", false, |n| n == "Config"), "config");
        assert_eq!(field_name("id", false, |n| n == "id" || n == "id_"), "id_2");
        assert_eq!(field_name("userID", true, |_| false), "user_id");
        assert_eq!(field_name("HTTPServer", true, |_| false), "http_server");
    }
}
