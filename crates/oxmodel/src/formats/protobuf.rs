//! Protocol Buffers. The models are for messages in the JSON format of Protobuf ("ProtoJSON"), with
//! its names, `int64` that may be text, and the special forms of well-known types.

use std::collections::{HashMap, HashSet, VecDeque};

use indexmap::IndexMap;
use serde_json::{Map, Number, Value, json};

use super::lexer::{Language, Token, Tokens};
use super::{Definitions, FIELD_NAME, nullable, reference, short_names};
use crate::Error;
use crate::external::{LoadError, Loader};
use crate::uri;

/// Folders above that of the document in which an imported file is looked for.
const MAX_FOLDERS: usize = 16;
/// Messages in messages.
const MAX_DEPTH: usize = 64;

enum Label {
    /// A single value; whether it is known if it is there: with `optional`, in a `oneof`, ...
    Single {
        presence: bool,
    },
    Required,
    Repeated,
    /// With the type of its keys.
    Map,
}

struct Field {
    /// The name in JSON.
    name: String,
    /// The name in the document, which is accepted, too: the field is called like this.
    own: String,
    ty: String,
    label: Label,
    default: Option<Value>,
    deprecated: bool,
    description: Option<String>,
}

enum Body {
    /// With the groups of fields of which only one can be set.
    Message(Vec<Field>, Vec<(String, Vec<String>)>),
    Enum(Vec<String>),
}

struct Definition {
    /// How long the package is in the full name, with the dot.
    package: usize,
    description: Option<String>,
    body: Body,
}

/// All that is known of the files, by full name: `package.Outer.Inner`.
#[derive(Default)]
struct Files {
    types: IndexMap<String, Definition>,
    imports: VecDeque<String>,
    /// Messages that a file adds fields to.
    extended: Vec<String>,
}

pub fn read(
    source: &[u8],
    location: &str,
    loader: Option<&mut Loader<'_>>,
    definitions: &mut Definitions,
) -> Result<(), Error> {
    let mut files = Files::default();
    File::parse(source, &mut files)?;
    let own = files.types.len();
    let missing = files.load(location, loader)?;
    files.write(own, &missing, definitions);
    Ok(())
}

impl Files {
    /// Read the imported files, and those they import. The ones that are not there are returned
    /// with the reason.
    fn load(
        &mut self,
        location: &str,
        mut loader: Option<&mut Loader<'_>>,
    ) -> Result<Vec<(String, String)>, Error> {
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        while let Some(path) = self.imports.pop_front() {
            // Those are known, or only about options.
            if !seen.insert(path.clone()) || path.starts_with("google/protobuf/") {
                continue;
            }
            match find(&path, location, &mut loader) {
                Ok(source) => File::parse(&source, self).map_err(|error| match error {
                    Error::Syntax {
                        format,
                        line,
                        message,
                    } => Error::Syntax {
                        format,
                        line,
                        message: format!("{message} (in {path:?})"),
                    },
                    error => error,
                })?,
                Err(reason) => missing.push((path, reason)),
            }
        }
        Ok(missing)
    }

    /// The first `own` types are those of the document; of the others, only what these use is
    /// written.
    fn write(&self, own: usize, missing: &[(String, String)], definitions: &mut Definitions) {
        let mut wanted: Vec<usize> = (0..own).collect();
        let mut known: HashSet<usize> = wanted.iter().copied().collect();
        let mut next = 0;
        while let Some(index) = wanted.get(next) {
            let (name, definition) = self.types.get_index(*index).expect("an index");
            if let Body::Message(fields, _) = &definition.body {
                for field in fields {
                    let target = self.resolve(&field.ty, name);
                    let target = target.and_then(|target| self.types.get_index_of(&target));
                    wanted.extend(target.filter(|target| known.insert(*target)));
                }
            }
            next += 1;
        }
        let types: Vec<(&String, &Definition)> = wanted
            .iter()
            .map(|index| self.types.get_index(*index).expect("an index"))
            .collect();
        let keys = short_names(types.iter().map(|(name, d)| (&***name, &name[d.package..])));
        let mut unknown = false;
        for (name, definition) in types {
            let key = &keys[name];
            let mut schema = match &definition.body {
                Body::Enum(values) => json!({"type": "string", "enum": values}),
                Body::Message(fields, groups) => {
                    for (group, members) in groups.iter().filter(|(_, m)| m.len() > 1) {
                        let members = members.join("`, `");
                        let message = format!(
                            "oneof {group:?} is not checked: only one of `{members}` can be set"
                        );
                        definitions.problem(key, "", message);
                    }
                    let mut properties = Map::new();
                    let mut required = Vec::new();
                    for field in fields {
                        let property = self.property(field, name, &keys).unwrap_or_else(|| {
                            unknown = true;
                            let message = format!("unknown type {:?}: accepts anything", field.ty);
                            definitions.problem(key, format!(".{}", field.name), message);
                            json!({})
                        });
                        if matches!(field.label, Label::Required) {
                            required.push(&field.name);
                        }
                        properties.insert(field.name.clone(), property);
                    }
                    json!({"type": "object", "properties": properties, "required": required})
                }
            };
            if let Some(description) = &definition.description {
                schema["description"] = description.clone().into();
            }
            definitions.schemas.insert(key.clone(), schema);
        }
        if unknown {
            for (path, reason) in missing {
                definitions.problem(
                    "",
                    format!("import {path:?}"),
                    format!("{reason}: left out"),
                );
            }
        }
        for name in &self.extended {
            let message = "the fields it adds are left out";
            definitions.problem("", format!("extend {name}"), message);
        }
    }

    /// The full name of a type, which is looked for in all scopes around the message.
    fn resolve(&self, name: &str, message: &str) -> Option<String> {
        let is_known = |full: &str| self.types.contains_key(full) || well_known(full).is_some();
        if let Some(full) = name.strip_prefix('.') {
            return is_known(full).then(|| full.into());
        }
        let mut scope = message;
        loop {
            let full = format!("{scope}.{name}");
            if is_known(&full) {
                return Some(full);
            }
            match scope.rsplit_once('.') {
                Some((outer, _)) => scope = outer,
                None => return is_known(name).then(|| name.into()),
            }
        }
    }

    /// `None` if there is no such type.
    fn property(
        &self,
        field: &Field,
        message: &str,
        keys: &HashMap<String, String>,
    ) -> Option<Value> {
        // The default if a field without presence is not there.
        let mut empty = None;
        let ty = if let Some((schema, zero)) = scalar(&field.ty) {
            empty = Some(zero).filter(|zero| !zero.is_null());
            schema
        } else {
            let full = self.resolve(&field.ty, message)?;
            match self.types.get(&full) {
                Some(definition) => {
                    let own = reference(&keys[&full]);
                    match &definition.body {
                        // Numbers are values, too, and the only form of unknown ones.
                        Body::Enum(values) => {
                            empty = values.first().map(|value| value.clone().into());
                            json!({"anyOf": [own, {"type": "integer"}]})
                        }
                        Body::Message(..) => own,
                    }
                }
                None => well_known(&full)?,
            }
        };
        let (mut schema, zero) = match field.label {
            Label::Required => (ty, None),
            Label::Single { presence } => (nullable(ty), empty.filter(|_| !presence)),
            Label::Repeated => {
                let list = json!({"type": "array", "items": ty});
                (nullable(list), Some(json!([])))
            }
            Label::Map => {
                let map = json!({"type": "object", "additionalProperties": ty});
                (nullable(map), Some(json!({})))
            }
        };
        if !matches!(field.label, Label::Required)
            && let Some(default) = field.default.clone().or(zero)
        {
            schema["default"] = default;
        }
        schema[FIELD_NAME] = field.own.clone().into();
        if let Some(description) = &field.description {
            schema["description"] = description.clone().into();
        }
        if field.deprecated {
            schema["deprecated"] = true.into();
        }
        Some(schema)
    }
}

/// An imported file, from the folder of the document or one above it: imports start at the folder
/// that `protoc` was given, which is not known.
fn find(
    path: &str,
    location: &str,
    loader: &mut Option<&mut Loader<'_>>,
) -> Result<Vec<u8>, String> {
    // As `protoc` has it. No text can lead to any file.
    let inside = !path.starts_with('/')
        && !path.contains([':', '\\'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."));
    if !inside {
        return Err("not a path in the folder of the imports".into());
    }
    let Some(loader) = loader.as_mut().filter(|_| !location.is_empty()) else {
        return Err("there is no `base` to find it from".into());
    };
    let path = path.replace('%', "%25").replace('#', "%23");
    let path = path.replace('?', "%3F");
    let mut folder = String::from("./");
    let mut last = String::new();
    for _ in 0..MAX_FOLDERS {
        let target = uri::resolve(location, &format!("{folder}{path}"));
        // Above the top, it stays the same.
        if target == last {
            break;
        }
        match loader(&target) {
            Ok(loaded) => return Ok(loaded.content),
            Err(LoadError::Missing) => {}
            Err(LoadError::Failed(reason)) => return Err(reason),
        }
        folder.push_str("../");
        last = target;
    }
    Err("no such file".into())
}

/// The schema of a scalar and its default.
fn scalar(name: &str) -> Option<(Value, Value)> {
    Some(match name {
        "double" | "float" => (json!({"type": "number", "format": name}), json!(0.0)),
        "int32" | "sint32" | "sfixed32" => {
            (json!({"type": "integer", "format": "int32"}), json!(0))
        }
        "int64" | "sint64" | "sfixed64" => {
            (json!({"type": "integer", "format": "int64"}), json!(0))
        }
        "uint32" | "fixed32" | "uint64" | "fixed64" => {
            (json!({"type": "integer", "minimum": 0}), json!(0))
        }
        "bool" => (json!({"type": "boolean"}), json!(false)),
        "string" => (json!({"type": "string"}), json!("")),
        "bytes" => (json!({"type": "string", "format": "byte"}), Value::Null),
        _ => return None,
    })
}

/// Types that have a form of their own in JSON.
fn well_known(name: &str) -> Option<Value> {
    Some(match name.strip_prefix("google.protobuf.")? {
        "Timestamp" => json!({"type": "string", "format": "date-time"}),
        "Duration" => json!({"type": "string", "pattern": r"^-?[0-9]+(\.[0-9]{1,9})?s$"}),
        "FieldMask" => json!({"type": "string"}),
        "Any" | "Struct" | "Empty" => json!({"type": "object"}),
        "ListValue" => json!({"type": "array", "items": {}}),
        "Value" => json!({}),
        "NullValue" => json!({"type": "null"}),
        "DoubleValue" | "FloatValue" => scalar("double")?.0,
        "Int64Value" => scalar("int64")?.0,
        "UInt64Value" | "UInt32Value" => scalar("uint64")?.0,
        "Int32Value" => scalar("int32")?.0,
        "BoolValue" => scalar("bool")?.0,
        "StringValue" => scalar("string")?.0,
        "BytesValue" => scalar("bytes")?.0,
        _ => return None,
    })
}

/// `pet_id` → `petId`, as `protoc` does it.
fn json_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for c in name.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

// ---- parsing

struct File<'f> {
    tokens: Tokens,
    package: String,
    /// Whether single fields without a label have presence.
    presence: bool,
    files: &'f mut Files,
}

/// The options of a field that matter.
#[derive(Default)]
struct FieldOptions {
    json_name: Option<String>,
    default: Option<Value>,
    deprecated: bool,
    implicit: Option<bool>,
}

impl File<'_> {
    fn parse(source: &[u8], files: &mut Files) -> Result<(), Error> {
        let mut file = File {
            tokens: Tokens::new(source, Language::Protobuf)?,
            package: String::new(),
            presence: true,
            files,
        };
        while *file.tokens.peek() != Token::End {
            file.statement()?;
        }
        Ok(())
    }

    fn statement(&mut self) -> Result<(), Error> {
        if self.tokens.sign(';') {
            return Ok(());
        }
        let description = self.tokens.comment_before();
        let line = self.tokens.line();
        match self.tokens.name()?.as_str() {
            "syntax" => {
                self.tokens.expect('=')?;
                self.presence = self.tokens.next() != Token::Text("proto3".into());
                self.tokens.expect(';')
            }
            "edition" => self.skip_statement(),
            "package" => {
                self.package = self.path()?;
                self.tokens.expect(';')
            }
            "import" => {
                if !self.tokens.word("public") && !self.tokens.word("weak") {
                    self.tokens.word("option");
                }
                match self.tokens.next() {
                    Token::Text(path) => self.files.imports.push_back(path),
                    _ => return Err(self.tokens.error(line, "expected the path of the import")),
                }
                self.tokens.expect(';')
            }
            "option" => {
                if let Some(implicit) = self.option()?.implicit {
                    self.presence = !implicit;
                }
                self.tokens.expect(';')
            }
            "message" => {
                let package = self.package.clone();
                self.message(&package, description, 0)
            }
            "enum" => {
                let package = self.package.clone();
                self.enumeration(&package, description)
            }
            "extend" => self.extend(),
            "service" => self.skip_statement(),
            // Visibility since edition 2024.
            "export" | "local" => Ok(()),
            other => Err(self
                .tokens
                .error(line, &format!("unknown statement `{other}`"))),
        }
    }

    /// `a.b.c`, with a dot before it or not.
    fn path(&mut self) -> Result<String, Error> {
        let mut path = String::new();
        if self.tokens.sign('.') {
            path.push('.');
        }
        path.push_str(&self.tokens.name()?);
        while self.tokens.sign('.') {
            path.push('.');
            path.push_str(&self.tokens.name()?);
        }
        Ok(path)
    }

    /// Up to the next `;`, or to the end of a block.
    fn skip_statement(&mut self) -> Result<(), Error> {
        let mut open = 0_usize;
        loop {
            match self.tokens.next() {
                Token::Sign('{') => open += 1,
                Token::Sign('}') if open == 0 => return Err(self.tokens.unexpected("`;`")),
                Token::Sign('}') => {
                    open -= 1;
                    if open == 0 {
                        self.tokens.sign(';');
                        return Ok(());
                    }
                }
                Token::Sign(';') if open == 0 => return Ok(()),
                Token::End => return Err(self.tokens.unexpected("`;`")),
                _ => {}
            }
        }
    }

    fn extend(&mut self) -> Result<(), Error> {
        let name = self.path()?;
        // Those of options are not in messages.
        if !name.trim_start_matches('.').starts_with("google.protobuf.") {
            self.files.extended.push(name);
        }
        self.skip_statement()
    }

    fn define(
        &mut self,
        scope: &str,
        name: &str,
        description: Option<String>,
        body: Body,
        line: usize,
    ) -> Result<String, Error> {
        let full = full_name(scope, name);
        let package = if self.package.is_empty() {
            0
        } else {
            self.package.len() + 1
        };
        let definition = Definition {
            package,
            description,
            body,
        };
        if self.files.types.contains_key(&full) {
            let message = format!("`{full}` is defined twice");
            return Err(self.tokens.error(line, &message));
        }
        self.files.types.insert(full.clone(), definition);
        Ok(full)
    }

    /// A message, from its name on.
    fn message(
        &mut self,
        scope: &str,
        description: Option<String>,
        depth: usize,
    ) -> Result<(), Error> {
        let line = self.tokens.line();
        let name = self.tokens.name()?;
        self.message_body(scope, &name, description, depth, line)
    }

    fn message_body(
        &mut self,
        scope: &str,
        name: &str,
        description: Option<String>,
        depth: usize,
        line: usize,
    ) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(self.tokens.error(line, "too many messages in each other"));
        }
        // Before those in it.
        let empty = Body::Message(Vec::new(), Vec::new());
        let full = self.define(scope, name, description, empty, line)?;
        self.tokens.expect('{')?;
        let mut fields = Vec::new();
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        while !self.tokens.sign('}') {
            self.member(&full, &mut fields, &mut groups, depth)?;
        }
        let definition = self.files.types.get_mut(&full).expect("defined above");
        definition.body = Body::Message(fields, groups);
        Ok(())
    }

    fn member(
        &mut self,
        message: &str,
        fields: &mut Vec<Field>,
        groups: &mut Vec<(String, Vec<String>)>,
        depth: usize,
    ) -> Result<(), Error> {
        if self.tokens.sign(';') {
            return Ok(());
        }
        let description = self.tokens.comment_before();
        // A type can be called like a statement: `message.Kind x = 1;`, `option.A b = 2;`
        let first = self.path()?;
        let is_statement = matches!(self.tokens.peek(), Token::Name(_) | Token::Sign('(' | '.'))
            || matches!(&*first, "reserved" | "extensions");
        match &*first {
            // Visibility since edition 2024
            "export" | "local" if self.tokens.is_name("message") || self.tokens.is_name("enum") => {
                self.member(message, fields, groups, depth)
            }
            "message" if is_statement => self.message(message, description, depth + 1),
            "enum" if is_statement => self.enumeration(message, description),
            "extend" if is_statement => self.extend(),
            "reserved" | "extensions" => self.skip_statement(),
            "option" if is_statement => {
                self.option()?;
                self.tokens.expect(';')
            }
            "oneof" => {
                let name = self.tokens.name()?;
                self.tokens.expect('{')?;
                let first = fields.len();
                while !self.tokens.sign('}') {
                    if self.tokens.sign(';') {
                        continue;
                    }
                    let description = self.tokens.comment_before();
                    if self.tokens.word("option") {
                        self.option()?;
                        self.tokens.expect(';')?;
                        continue;
                    }
                    let ty = self.path()?;
                    let label = Label::Single { presence: true };
                    let field = self.field(message, ty, label, description, depth)?;
                    fields.push(field);
                }
                let members = fields[first..].iter().map(|field| field.name.clone());
                groups.push((name, members.collect()));
                Ok(())
            }
            _ => {
                let presence = self.presence;
                let single = Label::Single { presence };
                let (label, ty) = match &*first {
                    "optional" => (Some(Label::Single { presence: true }), None),
                    "required" => (Some(Label::Required), None),
                    "repeated" => (Some(Label::Repeated), None),
                    "map" if self.tokens.sign('<') => {
                        self.path()?;
                        self.tokens.expect(',')?;
                        let values = self.path()?;
                        self.tokens.expect('>')?;
                        (Some(Label::Map), Some(values))
                    }
                    _ => (None, Some(first)),
                };
                let ty = match ty {
                    Some(ty) => ty,
                    None => self.path()?,
                };
                let label = label.unwrap_or(single);
                let field = self.field(message, ty, label, description, depth)?;
                fields.push(field);
                Ok(())
            }
        }
    }

    /// A field from its name on.
    fn field(
        &mut self,
        message: &str,
        ty: String,
        mut label: Label,
        description: Option<String>,
        depth: usize,
    ) -> Result<Field, Error> {
        let line = self.tokens.line();
        let name = self.tokens.name()?;
        self.tokens.expect('=')?;
        if !matches!(self.tokens.next(), Token::Number(_)) {
            return Err(self.tokens.error(line, "expected the number of the field"));
        }
        let mut options = FieldOptions::default();
        if self.tokens.sign('[') {
            while !self.tokens.sign(']') {
                let own = self.option()?;
                options.json_name = own.json_name.or(options.json_name);
                options.default = own.default.or(options.default);
                options.deprecated |= own.deprecated;
                options.implicit = own.implicit.or(options.implicit);
                self.tokens.sign(',');
            }
        }
        if let (Label::Single { presence }, Some(implicit)) = (&mut label, options.implicit) {
            *presence = !implicit;
        }
        // proto2: a message and a field of it in one.
        if ty == "group" {
            self.message_body(message, &name, description.clone(), depth + 1, line)?;
            return Ok(Field {
                name: json_name(&name.to_lowercase()),
                own: name.to_lowercase(),
                ty: name,
                label,
                default: None,
                deprecated: options.deprecated,
                description: None,
            });
        }
        self.tokens.expect(';')?;
        let default = match options.default {
            // Written as characters, not in base64.
            Some(_) if ty == "bytes" => None,
            // `1` is `1.0` here.
            Some(Value::Number(number)) if matches!(&*ty, "double" | "float") => {
                number.as_f64().map(|number| json!(number))
            }
            default => default,
        };
        Ok(Field {
            name: options.json_name.unwrap_or_else(|| json_name(&name)),
            own: name,
            ty,
            label,
            default,
            deprecated: options.deprecated,
            description: description.or_else(|| self.tokens.comment_after()),
        })
    }

    /// `name = value`, or `(name).part = value`, without what is around it.
    fn option(&mut self) -> Result<FieldOptions, Error> {
        let mut name = String::new();
        loop {
            match self.tokens.next() {
                Token::Sign('=') => break,
                Token::Name(part) => name.push_str(&part),
                Token::Sign(sign @ ('.' | '(' | ')')) => name.push(sign),
                _ => return Err(self.tokens.unexpected("the name of an option")),
            }
        }
        let value = self.constant()?;
        let mut options = FieldOptions::default();
        let implicit = value == "IMPLICIT";
        match &*name {
            "json_name" => options.json_name = value.as_str().map(String::from),
            "default" => options.default = Some(value),
            "deprecated" => options.deprecated = value == true,
            "features.field_presence" => options.implicit = Some(implicit),
            _ => {}
        }
        Ok(options)
    }

    fn constant(&mut self) -> Result<Value, Error> {
        let minus = self.tokens.sign('-');
        if !minus {
            self.tokens.sign('+');
        }
        Ok(match self.tokens.peek().clone() {
            Token::Sign('{') => {
                self.skip_block()?;
                Value::Null
            }
            Token::Text(_) => {
                let mut text = String::new();
                while let Token::Text(part) = self.tokens.peek().clone() {
                    text.push_str(&part);
                    self.tokens.next();
                }
                text.into()
            }
            Token::Number(text) => {
                self.tokens.next();
                number(&text, minus).unwrap_or(Value::Null)
            }
            Token::Name(_) => match &*self.path()? {
                "true" => true.into(),
                "false" => false.into(),
                "inf" if minus => "-Infinity".into(),
                "inf" => "Infinity".into(),
                "nan" => "NaN".into(),
                name => name.into(),
            },
            _ => return Err(self.tokens.unexpected("a value")),
        })
    }

    fn skip_block(&mut self) -> Result<(), Error> {
        let mut open = 0_usize;
        loop {
            match self.tokens.next() {
                Token::Sign('{') => open += 1,
                Token::Sign('}') => open -= 1,
                Token::End => return Err(self.tokens.unexpected("`}`")),
                _ => {}
            }
            if open == 0 {
                return Ok(());
            }
        }
    }

    /// An enum from its name on.
    fn enumeration(&mut self, scope: &str, description: Option<String>) -> Result<(), Error> {
        let line = self.tokens.line();
        let name = self.tokens.name()?;
        self.tokens.expect('{')?;
        let mut values = Vec::new();
        let mut texts = Vec::new();
        while !self.tokens.sign('}') {
            if self.tokens.sign(';') {
                continue;
            }
            let before = self.tokens.comment_before();
            let value = self.tokens.name()?;
            let is_value = self.tokens.is_sign('=');
            if value == "reserved" && !is_value {
                self.skip_statement()?;
                continue;
            }
            if value == "option" && !is_value {
                self.option()?;
                self.tokens.expect(';')?;
                continue;
            }
            self.tokens.expect('=')?;
            self.constant()?;
            if self.tokens.sign('[') {
                while !self.tokens.sign(']') {
                    self.option()?;
                    self.tokens.sign(',');
                }
            }
            self.tokens.expect(';')?;
            if let Some(text) = before.or_else(|| self.tokens.comment_after()) {
                texts.push(format!("- `{value}`: {}", text.replace('\n', "\n  ")));
            }
            values.push(value);
        }
        let description = description.into_iter().chain([texts.join("\n")]);
        let description: Vec<String> = description.filter(|text| !text.is_empty()).collect();
        let description = (!description.is_empty()).then(|| description.join("\n\n"));
        self.define(scope, &name, description, Body::Enum(values), line)?;
        Ok(())
    }
}

fn full_name(scope: &str, name: &str) -> String {
    if scope.is_empty() {
        name.into()
    } else {
        format!("{scope}.{name}")
    }
}

fn number(text: &str, minus: bool) -> Option<Value> {
    let sign = if minus { "-" } else { "" };
    let radix = |digits: &str, radix: u32| {
        let value = i128::from_str_radix(digits, radix).ok()?;
        let value = if minus { -value } else { value };
        let value = i64::try_from(value).map(Number::from);
        Some(Value::Number(value.ok()?))
    };
    let lower = text.to_ascii_lowercase();
    if let Some(digits) = lower.strip_prefix("0x") {
        return radix(digits, 16);
    }
    if lower.len() > 1 && lower.starts_with('0') && lower.bytes().all(|b| b.is_ascii_digit()) {
        return radix(&lower, 8);
    }
    let is_integer = lower.bytes().all(|b| b.is_ascii_digit());
    if is_integer {
        return format!("{sign}{lower}")
            .parse::<Number>()
            .ok()
            .map(Value::Number);
    }
    let value: f64 = lower.trim_end_matches('f').parse().ok()?;
    Number::from_f64(if minus { -value } else { value }).map(Value::Number)
}
