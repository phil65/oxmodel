//! What Rust's `regex` and Python's `re` make of patterns that were written for ECMA-262.

use std::borrow::Cow;

use crate::names::is_identifier;

/// How an engine writes a `\b` or `\B` that only knows the letters of ASCII.
#[derive(Clone, Copy, PartialEq)]
pub enum Spelling {
    Rust,
    Python,
}

/// The pattern in a spelling that means the same to `regex` and `re`.
///
/// In a class, `[`, `--`, `&&` and `~~` are only characters in ECMA-262, but nested classes and
/// set operations in Rust (and maybe in a later Python). `\<` and `\>` are the characters too,
/// not the ends of a word. `\d`, `\w` and `\b` are about ASCII only, and `.` is no line break of
/// any kind.
pub fn portable(pattern: &str, spelling: Spelling) -> Cow<'_, str> {
    rewrite(pattern, spelling).map_or(Cow::Borrowed(pattern), Cow::Owned)
}

/// `None` if nothing has to change, or the pattern is not understood.
fn rewrite(pattern: &str, spelling: Spelling) -> Option<String> {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut changed = false;
    let any = !has_flag(pattern, 's');
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if c == '[' {
            let end = class_end(rest)?;
            let class = &rest[..end];
            let clear = class_is_clear(class) && !has_ascii_shorthand(class);
            changed |= !clear;
            if clear {
                out.push_str(class);
            } else {
                escape_class(class, &mut out);
            }
            rest = &rest[end..];
        } else {
            let atom = atom(rest);
            let dot = (any && atom == ".").then_some(NO_LINE_BREAK);
            let text = angle_bracket(atom)
                .or_else(|| ascii_shorthand(atom, spelling))
                .or(dot)
                .unwrap_or(atom);
            changed |= text != atom;
            out.push_str(text);
            rest = &rest[atom.len()..];
        }
    }
    changed.then_some(out)
}

/// `.` in ECMA-262; Rust and Python only leave out `\n`.
const NO_LINE_BREAK: &str = r"[^\n\r\u2028\u2029]";

/// Whether a group turns on a flag, which ECMA-262 has only had since 2025: `(?s)`, `(?im:a)`.
fn has_flag(pattern: &str, flag: char) -> bool {
    pattern.split("(?").skip(1).any(|group| {
        let flags = group.split([':', ')']).next().unwrap_or_default();
        flags.contains(flag) && flags.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    })
}

/// Shorthands that Rust and Python read as Unicode: `é` is a `\w` there.
fn ascii_shorthand(atom: &str, spelling: Spelling) -> Option<&'static str> {
    Some(match (atom, spelling) {
        (r"\d", _) => "[0-9]",
        (r"\D", _) => "[^0-9]",
        (r"\w", _) => "[A-Za-z0-9_]",
        (r"\W", _) => "[^A-Za-z0-9_]",
        (r"\b", Spelling::Rust) => r"(?-u:\b)",
        (r"\B", Spelling::Rust) => r"(?-u:\B)",
        (r"\b", Spelling::Python) => r"(?a:\b)",
        (r"\B", Spelling::Python) => r"(?a:\B)",
        _ => return None,
    })
}

/// The same inside of a class.
fn ascii_ranges(atom: &str) -> Option<&'static str> {
    Some(match atom {
        r"\d" => "0-9",
        r"\D" => r"\x00-/:-\U0010FFFF",
        r"\w" => "A-Za-z0-9_",
        r"\W" => r"\x00-/:-@\[-\^`{-\U0010FFFF",
        _ => return None,
    })
}

fn has_ascii_shorthand(class: &str) -> bool {
    let mut rest = class;
    while !rest.is_empty() {
        let atom = atom(rest);
        if ascii_ranges(atom).is_some() {
            return true;
        }
        rest = &rest[atom.len()..];
    }
    false
}

/// A character, or an escape (`\d`, `\x41`; of an unknown one, only the first character).
fn atom(text: &str) -> &str {
    let mut chars = text.chars();
    let first = chars.next().map_or(0, char::len_utf8);
    let length = if text.starts_with('\\') {
        let next = chars.next().map_or(0, char::len_utf8);
        escape_length(text).unwrap_or(first + next)
    } else {
        first
    };
    &text[..length]
}

fn angle_bracket(atom: &str) -> Option<&str> {
    matches!(atom, r"\<" | r"\>").then(|| &atom[1..])
}

/// The length of the class at the start of `text`. `None` if it has no end, or is one of `[]` and
/// `[^]`, which only ECMA-262 has.
fn class_end(text: &str) -> Option<usize> {
    let mut i = class_start(text);
    if text[i..].starts_with(']') {
        return None;
    }
    while i < text.len() {
        let atom = atom(&text[i..]);
        i += atom.len();
        if atom == "]" {
            return Some(i);
        }
    }
    None
}

fn class_start(class: &str) -> usize {
    if class.starts_with("[^") { 2 } else { 1 }
}

/// Whether the same class means the same everywhere.
fn class_is_clear(class: &str) -> bool {
    let inner = &class[class_start(class)..];
    let mut previous = "";
    let mut rest = inner;
    while !rest.is_empty() {
        let atom = atom(rest);
        let doubled = atom == previous && matches!(atom, "-" | "&" | "~");
        if doubled || atom == "[" || angle_bracket(atom).is_some() {
            return false;
        }
        previous = atom;
        rest = &rest[atom.len()..];
    }
    true
}

/// Write a class with escapes for all characters that can be more than that.
fn escape_class(class: &str, out: &mut String) {
    let push = |atom: &str, out: &mut String| {
        if matches!(atom, "-" | "&" | "~" | "[") {
            out.push('\\');
        }
        let text = angle_bracket(atom).or_else(|| ascii_ranges(atom));
        out.push_str(text.unwrap_or(atom));
    };
    let start = class_start(class);
    out.push_str(&class[..start]);
    let mut rest = &class[start..class.len() - 1];
    while !rest.is_empty() {
        let first = atom(rest);
        rest = &rest[first.len()..];
        push(first, out);
        if let Some(after) = rest.strip_prefix('-')
            && !after.is_empty()
        {
            // `a-z`; next to `\w`, the hyphen is a character.
            let last = atom(after);
            let range = !is_shorthand(first) && !is_shorthand(last);
            out.push_str(if range { "-" } else { r"\-" });
            push(last, out);
            rest = &after[last.len()..];
        }
    }
    out.push(']');
}

/// `\d` and the like, which are several characters.
fn is_shorthand(atom: &str) -> bool {
    matches!(
        atom,
        r"\d" | r"\D" | r"\w" | r"\W" | r"\s" | r"\S" | r"\p" | r"\P"
    )
}

/// `$` as `\Z`; `None` if it may stand for the end of a line.
pub fn very_end(pattern: &str) -> Option<String> {
    if has_flag(pattern, 'm') {
        return None;
    }
    let mut out = String::with_capacity(pattern.len() + 1);
    let mut rest = pattern;
    while !rest.is_empty() {
        let length = if rest.starts_with('[') {
            class_end(rest)?
        } else {
            atom(rest).len()
        };
        let part = &rest[..length];
        out.push_str(if part == "$" { r"\Z" } else { part });
        rest = &rest[length..];
    }
    Some(out)
}

/// Whether Python's `re` compiles a pattern that `fancy_regex` reads, and takes it for the same;
/// `false` if in doubt.
pub fn python_reads(pattern: &str) -> bool {
    Python::default().reads(pattern).is_some()
}

#[derive(Default)]
struct Python<'a> {
    /// The open groups.
    open: Vec<Group<'a>>,
    /// How many groups with a number there are, and which of them are complete.
    count: usize,
    closed: Vec<usize>,
    names: Vec<&'a str>,
}

struct Group<'a> {
    number: Option<usize>,
    name: Option<&'a str>,
    look_behind: bool,
}

impl<'a> Python<'a> {
    fn reads(mut self, pattern: &'a str) -> Option<()> {
        let mut rest = pattern;
        // Whether something comes before that can be repeated.
        let mut operand = false;
        while let Some(c) = rest.chars().next() {
            // What `portable` makes of `\b` and `\B`
            let boundary = rest.strip_prefix(r"(?a:\b)");
            if let Some(after) = boundary.or_else(|| rest.strip_prefix(r"(?a:\B)")) {
                (operand, rest) = (false, after);
                continue;
            }
            let quantifier = quantifier(rest)?;
            // Look-behind needs a fixed length.
            let look_behind = self.open.iter().any(|group| group.look_behind);
            if look_behind && (quantifier > 0 || matches!(c, '|' | '(')) {
                return None;
            }
            if quantifier > 0 {
                if !operand {
                    return None;
                }
                rest = &rest[quantifier..];
                rest = rest.strip_prefix(['?', '+']).unwrap_or(rest);
                operand = false;
                continue;
            }
            (operand, rest) = match c {
                '\\' => self.escape(rest, look_behind)?,
                '[' => (true, python_class(rest)?),
                '(' => self.open_group(rest, rest.len() == pattern.len())?,
                ')' => {
                    let group = self.open.pop()?;
                    self.closed.extend(group.number);
                    self.names.extend(group.name);
                    (true, &rest[1..])
                }
                '|' | '^' | '$' => (false, &rest[1..]),
                _ => (true, &rest[c.len_utf8()..]),
            };
        }
        self.open.is_empty().then_some(())
    }

    fn escape(&self, rest: &'a str, look_behind: bool) -> Option<(bool, &'a str)> {
        let atom = atom(rest);
        let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let number: usize = rest[1..=digits].parse().ok()?;
            let known = digits <= 2 && self.closed.contains(&number) && !look_behind;
            return known.then(|| (true, &rest[1 + digits..]));
        }
        match atom {
            r"\b" | r"\B" => Some((false, &rest[atom.len()..])),
            _ => Some((true, &rest[escape_length(atom)?..])),
        }
    }

    /// `(` and what tells the kind of the group.
    fn open_group(&mut self, rest: &'a str, first: bool) -> Option<(bool, &'a str)> {
        let mut group = Group {
            number: None,
            name: None,
            look_behind: false,
        };
        let inner = if let Some(rest) = rest.strip_prefix("(?") {
            if let Some(name) = rest.strip_prefix("P=") {
                let (name, rest) = name.split_once(')')?;
                return self.names.contains(&name).then_some((true, rest));
            }
            let flags = rest.trim_start_matches(['i', 'm', 's', 'x']);
            if flags.len() < rest.len()
                && let Some(rest) = flags.strip_prefix(')')
            {
                return first.then_some((false, rest));
            }
            if let Some(name) = rest.strip_prefix("P<") {
                let (name, rest) = name.split_once('>')?;
                let known = self.names.contains(&name)
                    || self.open.iter().any(|group| group.name == Some(name));
                if known || !is_identifier(name) {
                    return None;
                }
                group.name = Some(name);
                rest
            } else if let Some(rest) = rest.strip_prefix("<=").or_else(|| rest.strip_prefix("<!")) {
                group.look_behind = true;
                rest
            } else if let Some(rest) = rest.strip_prefix(['=', '!', '>']) {
                rest
            } else {
                flags.strip_prefix(':')?
            }
        } else {
            &rest[1..]
        };
        if group.name.is_some() || !rest.starts_with("(?") {
            self.count += 1;
            group.number = Some(self.count);
        }
        self.open.push(group);
        Some((false, inner))
    }
}

/// The length of `*`, `+`, `?`, `{2}`, `{2,}` or `{2,3}` at the start, 0 for anything else.
/// `None` for other braces.
fn quantifier(text: &str) -> Option<usize> {
    if text.starts_with(['*', '+', '?']) {
        return Some(1);
    }
    let Some(inner) = text.strip_prefix('{') else {
        return Some(0);
    };
    let (inner, _) = inner.split_once('}')?;
    let (min, max) = inner.split_once(',').unwrap_or((inner, ""));
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if min.is_empty() || !digits(min) || !digits(max) {
        return None;
    }
    // Python counts up to 2^32 - 2.
    let number = |text: &str| text.parse::<u32>().ok().filter(|n| *n < u32::MAX);
    let ordered = max.is_empty() || number(min)? <= number(max)?;
    (number(min).is_some() && ordered).then_some(inner.len() + 2)
}

/// The length of an escape that is one character or a shorthand for several.
fn escape_length(text: &str) -> Option<usize> {
    let hex = |length: usize| {
        let digits = text.get(2..2 + length)?;
        let valid = digits.bytes().all(|b| b.is_ascii_hexdigit());
        valid.then_some(2 + length)
    };
    match text[1..].chars().next()? {
        'd' | 'D' | 'w' | 'W' | 's' | 'S' | 'n' | 'r' | 't' | 'f' | 'v' => Some(2),
        'x' => hex(2),
        'u' => hex(4),
        'U' => hex(8),
        c if c.is_ascii_alphanumeric() => None,
        c => Some(1 + c.len_utf8()),
    }
}

/// The character an atom stands for, `None` for a shorthand.
fn code_point(atom: &str) -> Option<u32> {
    let Some(escaped) = atom.strip_prefix('\\') else {
        return atom.chars().next().map(u32::from);
    };
    let first = escaped.chars().next()?;
    match first {
        'x' | 'u' | 'U' => u32::from_str_radix(&escaped[1..], 16).ok(),
        'n' => Some(0x0a),
        'r' => Some(0x0d),
        't' => Some(0x09),
        'f' => Some(0x0c),
        'v' => Some(0x0b),
        _ if is_shorthand(atom) => None,
        c => Some(c.into()),
    }
}

/// What follows after the class at the start, if Python reads it.
fn python_class(text: &str) -> Option<&str> {
    let end = class_end(text)?;
    let class = &text[..end];
    if !class_is_clear(class) || class.contains("||") {
        return None;
    }
    let mut rest = &class[class_start(class)..end - 1];
    let mut in_range = false;
    let mut previous = None;
    while !rest.is_empty() {
        let first = atom(rest);
        if first.starts_with('\\') && escape_length(first).is_none() {
            return None;
        }
        rest = &rest[first.len()..];
        let before_hyphen = rest.len() > 1 && rest.starts_with('-');
        // `[\w-a]` and `[a-\w]` are errors.
        if is_shorthand(first) && (in_range || before_hyphen) {
            return None;
        }
        // `[z-a]` is an error too; `fancy_regex` doesn't look at what is repeated 0 times.
        let point = code_point(first);
        if in_range && previous > point {
            return None;
        }
        previous = point;
        in_range = !in_range && before_hyphen;
        if in_range {
            rest = &rest[1..];
        }
    }
    Some(&text[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_that_rust_takes_for_more() {
        for (pattern, expected) in [
            (r"^[+--/]$", r"^[+-\-/]$"),
            (r"^[--/]$", r"^[\--/]$"),
            (r"^[a-z&&b]+$", r"^[a-z\&\&b]+$"),
            (r"^[~~]&&--$", r"^[\~\~]&&--$"),
            (r"^\<a+\>$", r"^<a+>$"),
            (r"[\<a\\\<]", r"[<a\\<]"),
            (r"[^[\]]", r"[^\[\]]"),
            (r"[a[b]c]", r"[a\[b]c]"),
            (r"[\s--.]", r"[\s\-\-.]"),
            (r"[\x41-\x5a--]", r"[\x41-\x5a\-\-]"),
            (r"\\[a-z-]\[--]", r"\\[a-z-]\[--]"),
            (r"[[", r"[["),
            (r"[]--]", r"[]--]"),
        ] {
            assert_eq!(portable(pattern, Spelling::Rust), expected, "{pattern}");
        }
    }

    #[test]
    fn shorthands_are_about_ascii() {
        for (pattern, expected) in [
            (r"^\d\D\w\W$", r"^[0-9][^0-9][A-Za-z0-9_][^A-Za-z0-9_]$"),
            (r"[\w.-]", r"[A-Za-z0-9_.\-]"),
            (r"[^\d_]\s", r"[^0-9_]\s"),
            (r"[\W_]", r"[\x00-/:-@\[-\^`{-\U0010FFFF_]"),
            (r"[\D]", r"[\x00-/:-\U0010FFFF]"),
            (r"\\d[\\w][\s\S]", r"\\d[\\w][\s\S]"),
        ] {
            for spelling in [Spelling::Rust, Spelling::Python] {
                assert_eq!(portable(pattern, spelling), expected, "{pattern}");
            }
            assert!(
                python_reads(&portable(pattern, Spelling::Python)),
                "{pattern}"
            );
        }
        assert_eq!(portable(r"\b\B", Spelling::Rust), r"(?-u:\b)(?-u:\B)");
        assert_eq!(portable(r"\b\B", Spelling::Python), r"(?a:\b)(?a:\B)");
    }

    #[test]
    fn what_python_compiles() {
        for pattern in [
            r"^(?!x)(a)\1$",
            r"(?P<x>a)(?P=x)(?:b|c)*?",
            r"(?i)a{2}b{2,}c{2,3}?d++",
            r"(?i:a)(?<=a[)*])(?<!\w)",
            r"[\]a\-z\x41-\x5a\u0020-\u007e\w]",
            r"[^\w-]\u0020\.\/é",
            r"a||b--c",
            r"a{2,2}b{02,3}c{0,4294967294}",
            r"[a-a\t-\r\x41-Z+-]",
            r"(?a:\b)a(?<=a(?a:\B))",
        ] {
            assert!(python_reads(pattern), "{pattern}");
        }
        for pattern in [
            r"(a\1)",
            r"\1(a)",
            r"(a)\2",
            r"(?P<x>a(?P=x))",
            r"(?P<x>a)(?P<x>b)",
            r"(?P<x>a(?P<x>b))",
            r"(?P<x.y>a)",
            r"\N",
            r"\O",
            r"[\A]",
            r"[\B]",
            r"\A",
            r"\h",
            r"\p{L}",
            r"\x{41}",
            r"\u{41}",
            r"^{2}",
            r"^*",
            r"a|*",
            r"(+)",
            r"\b+",
            r"a**",
            r"a{2}{3}",
            r"a{,3}",
            r"a{2,1}",
            r"a{10,9}",
            r"a{4294967295}",
            r"a{1,99999999999}",
            r"[z-a]",
            r"[b-\]]",
            r"[\x5a-\u0041]",
            r"[a-\n]",
            r"[\w-a]",
            r"[a-\w]",
            r"[a||b]",
            r"(?<=[)]b+)",
            r"(?<=a|bc)",
            r"(a)(?<=\1)",
            r"a(?i)b",
            r"(?U)a",
            r"(?a:\w)",
        ] {
            assert!(!python_reads(pattern), "{pattern}");
        }
    }
}
