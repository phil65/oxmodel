//! Python expressions and how they are broken into lines, the way `ruff format` does it.

#[derive(Debug, Clone)]
pub enum Expr {
    Atom(String),
    /// Items in brackets after an optional head: `Field(...)`, `list[...]`, `[...]`, `{...}`.
    Group {
        open: String,
        close: char,
        items: Vec<Expr>,
        single_comma: bool,
    },
    /// `A | B`.
    Union(Vec<Expr>),
    /// `name=value` or `"key": value`.
    Prefixed(String, Box<Expr>),
}

const INDENT: usize = 4;

impl Expr {
    pub fn atom(text: impl Into<String>) -> Self {
        Self::Atom(text.into())
    }

    pub fn call(name: &str, args: Vec<Self>) -> Self {
        Self::Group {
            open: format!("{name}("),
            close: ')',
            items: args,
            single_comma: true,
        }
    }

    pub fn subscript(name: &str, args: Vec<Self>) -> Self {
        // A comma after a single argument would make it a tuple.
        Self::Group {
            open: format!("{name}["),
            close: ']',
            items: args,
            single_comma: false,
        }
    }

    pub fn list(items: Vec<Self>) -> Self {
        Self::Group {
            open: "[".into(),
            close: ']',
            items,
            single_comma: true,
        }
    }

    pub fn dict(items: Vec<Self>) -> Self {
        Self::Group {
            open: "{".into(),
            close: '}',
            items,
            single_comma: true,
        }
    }

    pub fn prefixed(prefix: impl Into<String>, value: Self) -> Self {
        Self::Prefixed(prefix.into(), Box::new(value))
    }

    /// All in one line.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        self.flat(&mut out);
        out
    }

    fn flat(&self, out: &mut String) {
        let join = |items: &[Self], separator: &str, out: &mut String| {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(separator);
                }
                item.flat(out);
            }
        };
        match self {
            Self::Atom(text) => out.push_str(text),
            Self::Group {
                open, close, items, ..
            } => {
                out.push_str(open);
                join(items, ", ", out);
                out.push(*close);
            }
            Self::Union(members) => join(members, " | ", out),
            Self::Prefixed(prefix, value) => {
                out.push_str(prefix);
                value.flat(out);
            }
        }
    }

    fn width(&self) -> usize {
        let sum = |items: &[Self], separator: usize| {
            items.iter().map(Self::width).sum::<usize>() + separator * items.len().saturating_sub(1)
        };
        match self {
            Self::Atom(text) => text.chars().count(),
            Self::Group { open, items, .. } => open.chars().count() + sum(items, 2) + 1,
            Self::Union(members) => sum(members, 3),
            Self::Prefixed(prefix, value) => prefix.chars().count() + value.width(),
        }
    }
}

/// Writes statements within a line length.
pub struct Writer {
    pub out: String,
    limit: usize,
}

impl Writer {
    pub fn new(limit: usize) -> Self {
        Self {
            out: String::new(),
            limit,
        }
    }

    pub fn line(&mut self, indent: usize, text: &str) {
        self.newline_indent(indent);
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// An expression with something right after it (`class A(B):`), not indented.
    pub fn statement(&mut self, expr: &Expr, end: &str) {
        self.write(expr, 0, 0, end.len());
        self.out.push_str(end);
        self.out.push('\n');
    }

    fn newline_indent(&mut self, indent: usize) {
        self.out.extend(std::iter::repeat_n(' ', indent));
    }

    /// `head: annotation = value`, or with another separator than `: ` at the end of `head`.
    pub fn assignment(&mut self, indent: usize, head: &str, left: &Expr, right: Option<&Expr>) {
        self.newline_indent(indent);
        self.out.push_str(head);
        let column = indent + head.chars().count();
        let right_width = right.map_or(0, |right| right.width() + 3);
        if column + left.width() + right_width <= self.limit {
            left.flat(&mut self.out);
            if let Some(right) = right {
                self.out.push_str(" = ");
                right.flat(&mut self.out);
            }
            self.out.push('\n');
            return;
        }
        // The right side is broken first, if what comes before it fits.
        let start = match right {
            Some(Expr::Group { open, items, .. }) if !items.is_empty() => 3 + open.chars().count(),
            Some(_) => 4,
            None => 0,
        };
        // A plain name is never put in parentheses, however long it is.
        let name = matches!(left, Expr::Atom(_));
        let fits = column + left.width() + start <= self.limit;
        // After one, the right side gets them if no line of it is then too long.
        let wrap = matches!(right, Some(right @ Expr::Group { .. })
            if self.fits_broken(right, indent + INDENT))
            && column + left.width() + 4 <= self.limit;
        if let Some(right) = right
            && (fits || (name && !wrap))
        {
            left.flat(&mut self.out);
            self.out.push_str(" = ");
            if let Expr::Atom(text) = right {
                // Parentheses, if they help.
                if indent + INDENT + right.width() <= self.limit {
                    self.out.push_str("(\n");
                    self.line(indent + INDENT, text);
                    self.newline_indent(indent);
                    self.out.push(')');
                } else {
                    self.out.push_str(text);
                }
            } else {
                self.broken(right, indent);
            }
        } else if let Some(right @ Expr::Group { .. }) = right
            && column + left.width() + 4 <= self.limit
        {
            // `annotation = (` fits where `annotation = Field(` does not.
            left.flat(&mut self.out);
            self.out.push_str(" = (\n");
            let inner = indent + INDENT;
            self.newline_indent(inner);
            self.write(right, inner, inner, 0);
            self.out.push('\n');
            self.newline_indent(indent);
            self.out.push(')');
        } else {
            match left {
                Expr::Atom(text) if indent + INDENT + left.width() <= self.limit => {
                    self.out.push_str("(\n");
                    self.line(indent + INDENT, text);
                    self.newline_indent(indent);
                    self.out.push(')');
                }
                Expr::Union(_) => {
                    self.out.push_str("(\n");
                    self.newline_indent(indent + INDENT);
                    self.write(left, indent + INDENT, indent + INDENT, 0);
                    self.out.push('\n');
                    self.newline_indent(indent);
                    self.out.push(')');
                }
                _ => self.broken(left, indent),
            }
            if let Some(right) = right {
                self.out.push_str(" = ");
                self.write(right, indent, indent + 4, 0);
            }
        }
        self.out.push('\n');
    }

    /// Whether each line of an expression that starts a line fits.
    fn fits_broken(&self, expr: &Expr, indent: usize) -> bool {
        let mut writer = Self::new(self.limit);
        writer.newline_indent(indent);
        writer.write(expr, indent, indent, 0);
        let mut lines = writer.out.lines();
        lines.all(|line| line.chars().count() <= self.limit)
    }

    /// Write an expression that starts at `column`, with `trail` characters to follow it.
    fn write(&mut self, expr: &Expr, indent: usize, column: usize, trail: usize) {
        if column + expr.width() + trail <= self.limit {
            expr.flat(&mut self.out);
        } else {
            self.broken(expr, indent);
        }
    }

    fn broken(&mut self, expr: &Expr, indent: usize) {
        match expr {
            Expr::Atom(text) => self.out.push_str(text),
            Expr::Prefixed(prefix, value) => {
                self.out.push_str(prefix);
                self.write(value, indent, indent + prefix.chars().count(), 1);
            }
            Expr::Union(members) => {
                for (i, member) in members.iter().enumerate() {
                    if i > 0 {
                        self.out.push('\n');
                        self.newline_indent(indent);
                        self.out.push_str("| ");
                    }
                    self.write(member, indent, indent + if i > 0 { 2 } else { 0 }, 0);
                }
            }
            Expr::Group {
                open,
                close,
                items,
                single_comma,
            } => {
                self.out.push_str(open);
                if !items.is_empty() {
                    self.out.push('\n');
                    let inner = indent + INDENT;
                    let width: usize = items.iter().map(|item| item.width() + 2).sum();
                    // Lists and dicts have each item in a line of its own.
                    let literal = open == "[" || open == "{";
                    if inner + width - 2 <= self.limit && !literal {
                        self.newline_indent(inner);
                        for (i, item) in items.iter().enumerate() {
                            if i > 0 {
                                self.out.push_str(", ");
                            }
                            item.flat(&mut self.out);
                        }
                        self.out.push('\n');
                    } else {
                        let comma = items.len() > 1 || *single_comma;
                        for item in items {
                            self.newline_indent(inner);
                            self.write(item, inner, inner, usize::from(comma));
                            self.out.push_str(if comma { ",\n" } else { "\n" });
                        }
                    }
                    self.newline_indent(indent);
                }
                self.out.push(*close);
            }
        }
    }
}
