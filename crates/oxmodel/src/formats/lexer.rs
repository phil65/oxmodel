//! The tokens of GraphQL's and Protobuf's languages, which are much alike.

use std::collections::HashMap;

use crate::Error;

#[derive(Clone, Copy, PartialEq)]
pub enum Language {
    GraphQl,
    Protobuf,
}

impl Language {
    fn name(self) -> &'static str {
        match self {
            Self::GraphQl => "GraphQL",
            Self::Protobuf => "Protobuf",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Name(String),
    Number(String),
    Text(String),
    Sign(char),
    End,
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Self::Name(text) | Self::Number(text) => format!("`{text}`"),
            Self::Text(_) => "a string".into(),
            Self::Sign(sign) => format!("`{sign}`"),
            Self::End => "the end".into(),
        }
    }
}

pub struct Tokens {
    language: Language,
    /// With the line each is in.
    tokens: Vec<(Token, usize)>,
    position: usize,
    /// Comments right before a token, by its index.
    before: HashMap<usize, String>,
    /// Comments after a token in the same line, by the index of the next one.
    after: HashMap<usize, String>,
}

impl Tokens {
    pub fn new(source: &[u8], language: Language) -> Result<Self, Error> {
        let source = std::str::from_utf8(source)?;
        let mut tokens = Self {
            language,
            tokens: Vec::new(),
            position: 0,
            before: HashMap::new(),
            after: HashMap::new(),
        };
        tokens.read(source.trim_start_matches('\u{feff}'))?;
        Ok(tokens)
    }

    fn read(&mut self, source: &str) -> Result<(), Error> {
        let mut rest = source;
        let mut line = 1;
        // The comment before the next token, and the line after it.
        let mut comment: Option<(String, usize)> = None;
        while let Some(c) = rest.chars().next() {
            if c == '\n' {
                line += 1;
            }
            if c.is_whitespace() || (c == ',' && self.language == Language::GraphQl) {
                rest = &rest[c.len_utf8()..];
                continue;
            }
            if let Some((text, length)) = self.comment(rest, line)? {
                let own = self.tokens.last().is_none_or(|(_, last)| *last != line);
                let start = line;
                line += rest[..length].matches('\n').count();
                rest = &rest[length..];
                if !own {
                    self.after.entry(self.tokens.len()).or_insert(text);
                } else if let Some((known, next)) = &mut comment
                    && *next == start
                {
                    known.push('\n');
                    known.push_str(&text);
                    *next = line + 1;
                } else {
                    comment = Some((text, line + 1));
                }
                continue;
            }
            if let Some((text, next)) = comment.take()
                && next >= line
            {
                self.before.insert(self.tokens.len(), text);
            }
            let start = line;
            let (token, length) = self.token(rest, line)?;
            line += rest[..length].matches('\n').count();
            rest = &rest[length..];
            self.tokens.push((token, start));
        }
        self.tokens.push((Token::End, line));
        Ok(())
    }

    /// The text of a comment at the start, and how long it is.
    fn comment(&self, rest: &str, line: usize) -> Result<Option<(String, usize)>, Error> {
        let end = || rest.find('\n').unwrap_or(rest.len());
        let mark = match self.language {
            Language::GraphQl => rest.starts_with('#').then_some(1),
            Language::Protobuf => rest.starts_with("//").then_some(2),
        };
        if let Some(mark) = mark {
            let text = rest[mark..end()].trim_end();
            return Ok(Some((text.strip_prefix(' ').unwrap_or(text).into(), end())));
        }
        if self.language == Language::Protobuf
            && let Some(inner) = rest.strip_prefix("/*")
        {
            let Some(length) = inner.find("*/") else {
                return Err(self.error(line, "a comment without an end"));
            };
            let lines = inner[..length].trim_start_matches('*').lines();
            let lines = lines.map(|line| {
                let line = line.trim();
                let line = line.strip_prefix('*').unwrap_or(line);
                line.strip_prefix(' ').unwrap_or(line)
            });
            let text = lines.collect::<Vec<_>>().join("\n");
            return Ok(Some((text.trim().into(), length + 4)));
        }
        Ok(None)
    }

    fn token(&self, rest: &str, line: usize) -> Result<(Token, usize), Error> {
        let first = rest.chars().next().expect("not at the end");
        let span = |of: &dyn Fn(char) -> bool| rest.find(|c| !of(c)).unwrap_or(rest.len());
        if first.is_ascii_alphabetic() || first == '_' {
            let length = span(&|c| c.is_ascii_alphanumeric() || c == '_');
            return Ok((Token::Name(rest[..length].into()), length));
        }
        let digit = |text: &str| text.starts_with(|c: char| c.is_ascii_digit());
        // In Protobuf, the sign is a token of its own.
        let signed = first == '-' && self.language == Language::GraphQl;
        if digit(rest) || ((signed || first == '.') && digit(&rest[1..])) {
            let mut length = 1;
            for (i, c) in rest.char_indices().skip(1) {
                let exponent = rest[..i].ends_with(['e', 'E']) && !rest.starts_with("0x");
                if !(c.is_ascii_alphanumeric() || c == '.' || (matches!(c, '+' | '-') && exponent))
                {
                    break;
                }
                length = i + 1;
            }
            return Ok((Token::Number(rest[..length].into()), length));
        }
        if self.language == Language::GraphQl
            && let Some(inner) = rest.strip_prefix("\"\"\"")
        {
            let mut from = 0;
            while let Some(found) = inner[from..].find("\"\"\"") {
                let end = from + found;
                if !inner[..end].ends_with('\\') {
                    let text = block(&inner[..end].replace("\\\"\"\"", "\"\"\""));
                    return Ok((Token::Text(text), end + 6));
                }
                from = end + 3;
            }
            return Err(self.error(line, "a string without an end"));
        }
        if first == '"' || (first == '\'' && self.language == Language::Protobuf) {
            return self.text(rest, first, line);
        }
        if first.is_ascii_punctuation() {
            return Ok((Token::Sign(first), 1));
        }
        Err(self.error(line, &format!("unexpected character {first:?}")))
    }

    fn text(&self, rest: &str, quote: char, line: usize) -> Result<(Token, usize), Error> {
        let mut out = String::new();
        let mut chars = rest.char_indices().skip(1).peekable();
        while let Some((i, c)) = chars.next() {
            match c {
                '\n' => break,
                c if c == quote => return Ok((Token::Text(out), i + 1)),
                '\\' => {
                    let Some((_, escaped)) = chars.next() else {
                        break;
                    };
                    let mut digits = |most: usize, radix: u32| {
                        let mut value = 0;
                        for _ in 0..most {
                            let digit = chars.peek().and_then(|(_, c)| c.to_digit(radix));
                            let Some(digit) = digit else { break };
                            value = value * radix + digit;
                            chars.next();
                        }
                        value
                    };
                    let code = match escaped {
                        'n' => 0x0a,
                        'r' => 0x0d,
                        't' => 0x09,
                        'b' => 0x08,
                        'f' => 0x0c,
                        'v' if self.language == Language::Protobuf => 0x0b,
                        'a' if self.language == Language::Protobuf => 0x07,
                        'x' | 'X' => digits(2, 16),
                        'u' => digits(4, 16),
                        'U' => digits(8, 16),
                        '0'..='7' if self.language == Language::Protobuf => {
                            escaped as u32 - '0' as u32 + digits(0, 8)
                        }
                        c => c.into(),
                    };
                    out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                }
                c => out.push(c),
            }
        }
        Err(self.error(line, "a string without an end"))
    }

    // ---- reading them

    pub fn peek(&self) -> &Token {
        &self.tokens[self.position].0
    }

    pub fn line(&self) -> usize {
        self.tokens[self.position].1
    }

    pub fn next(&mut self) -> Token {
        let token = self.peek().clone();
        if self.position + 1 < self.tokens.len() {
            self.position += 1;
        }
        token
    }

    /// The comment right before the next token.
    pub fn comment_before(&self) -> Option<String> {
        self.before.get(&self.position).cloned()
    }

    /// The comment after the last token, in the same line.
    pub fn comment_after(&self) -> Option<String> {
        self.after.get(&self.position).cloned()
    }

    pub fn is_sign(&self, sign: char) -> bool {
        *self.peek() == Token::Sign(sign)
    }

    pub fn is_name(&self, name: &str) -> bool {
        matches!(self.peek(), Token::Name(own) if own == name)
    }

    /// Go past a sign if it is the next token.
    pub fn sign(&mut self, sign: char) -> bool {
        let found = self.is_sign(sign);
        if found {
            self.next();
        }
        found
    }

    pub fn word(&mut self, name: &str) -> bool {
        let found = self.is_name(name);
        if found {
            self.next();
        }
        found
    }

    pub fn expect(&mut self, sign: char) -> Result<(), Error> {
        if self.sign(sign) {
            return Ok(());
        }
        Err(self.unexpected(&format!("`{sign}`")))
    }

    pub fn name(&mut self) -> Result<String, Error> {
        match self.peek().clone() {
            Token::Name(name) => {
                self.next();
                Ok(name)
            }
            _ => Err(self.unexpected("a name")),
        }
    }

    pub fn unexpected(&self, wanted: &str) -> Error {
        let message = format!("expected {wanted}, found {}", self.peek().describe());
        self.error(self.line(), &message)
    }

    pub fn error(&self, line: usize, message: &str) -> Error {
        Error::Syntax {
            format: self.language.name(),
            line,
            message: message.into(),
        }
    }
}

/// A block string without the indentation that all of its lines have.
fn block(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let indent = |line: &&str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let filled = lines.iter().skip(1).filter(|line| !line.trim().is_empty());
    let common = filled.map(indent).min().unwrap_or(0);
    let lines = lines.iter().enumerate().map(|(i, line)| {
        if i == 0 {
            line
        } else {
            line.get(common..).unwrap_or_default()
        }
    });
    let text = lines.collect::<Vec<_>>().join("\n");
    text.trim_matches('\n').trim_end().into()
}
