//! Python literals.

use std::fmt::Write;

use serde_json::Value;

use crate::layout::Expr;

/// A string literal, with the quotes `ruff format` would pick.
pub fn string(text: &str) -> String {
    let (single, double) = text.chars().fold((0, 0), |(single, double), c| match c {
        '\'' => (single + 1, double),
        '"' => (single, double + 1),
        _ => (single, double),
    });
    let quote = if double > single { '\'' } else { '"' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        if c == quote {
            out.push('\\');
        }
        escape(c, &mut out);
    }
    out.push(quote);
    out
}

fn escape(c: char, out: &mut String) {
    match c {
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        c if is_invisible(c) => {
            let code = u32::from(c);
            let _ = match code {
                0..=0xff => write!(out, "\\x{code:02x}"),
                0x100..=0xffff => write!(out, "\\u{code:04x}"),
                _ => write!(out, "\\U{code:08x}"),
            };
        }
        c => out.push(c),
    }
}

/// Characters that hide or reorder text, or end a line for some tools.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}')
}

/// A docstring, its lines indented like the statement.
pub fn docstring(text: &str, indent: usize) -> String {
    let mut out = String::from("\"\"\"");
    let text = text.trim().replace('\t', "    ");
    let margin = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let lines = text.lines().skip(1).filter(|line| !line.trim().is_empty());
    let common = lines.map(margin).min().unwrap_or(0);
    for (i, line) in text.lines().enumerate() {
        let line = if i > 0 {
            line.get(common..).unwrap_or_default()
        } else {
            line
        }
        .trim_end();
        if i > 0 {
            out.push('\n');
            if !line.is_empty() {
                out.extend(std::iter::repeat_n(' ', indent));
            }
        }
        let mut quotes = 0;
        for c in line.chars() {
            quotes = if c == '"' { quotes + 1 } else { 0 };
            if quotes == 3 {
                out.push('\\');
                quotes = 0;
            }
            escape(c, &mut out);
        }
        // A quote at the very end that isn't escaped yet.
        if quotes > 0 && i + 1 == text.lines().count() {
            out.pop();
            out.push_str("\\\"");
        }
    }
    out.push_str("\"\"\"");
    out
}

/// A JSON value as a Python expression.
pub fn value(value: &Value) -> Expr {
    match value {
        Value::Null => Expr::atom("None"),
        Value::Bool(true) => Expr::atom("True"),
        Value::Bool(false) => Expr::atom("False"),
        Value::Number(number) => Expr::atom(number.to_string()),
        Value::String(text) => Expr::atom(string(text)),
        Value::Array(items) => Expr::list(items.iter().map(self::value).collect()),
        Value::Object(map) => Expr::dict(
            map.iter()
                .map(|(key, item)| Expr::prefixed(format!("{}: ", string(key)), self::value(item)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings() {
        assert_eq!(string("a"), r#""a""#);
        assert_eq!(string(r#"say "hi""#), r#"'say "hi"'"#);
        assert_eq!(string(r#"it's "1" "2""#), r#"'it\'s "1" "2"'"#);
        assert_eq!(string("a\\b\n\u{202e}\u{7}"), "\"a\\\\b\\n\\u202e\\x07\"");
    }

    #[test]
    fn docstrings() {
        assert_eq!(
            docstring("One.\n\n\tTwo \\d \n\t  - x", 4),
            "\"\"\"One.\n\n    Two \\\\d\n      - x\"\"\""
        );
        assert_eq!(
            docstring("ends with \"quote\"", 4),
            "\"\"\"ends with \"quote\\\"\"\"\""
        );
        assert_eq!(docstring("a \"\"\" b", 4), "\"\"\"a \"\"\\\" b\"\"\"");
    }
}
