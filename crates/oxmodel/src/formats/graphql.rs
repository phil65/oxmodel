//! Schemas in GraphQL's schema definition language.

use std::collections::HashSet;

use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Number, Value, json};

use super::lexer::{Language, Token, Tokens};
use super::{Definitions, EXCLUSIVE, nullable, reference};
use crate::Error;
use crate::names::{field_name, is_attribute};

/// What a query can ask for in all objects.
const TYPE_NAME: &str = "__typename";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Scalar,
    Object,
    Interface,
    Union,
    Enum,
    Input,
}

enum Type {
    Named(String),
    List(Box<Self>),
    Required(Box<Self>),
}

struct Field {
    name: String,
    description: Option<String>,
    ty: Type,
    default: Option<Value>,
    deprecated: bool,
}

/// A type with all of its extensions.
struct Definition {
    kind: Kind,
    description: Option<String>,
    fields: Vec<Field>,
    /// The members of a union, the values of an enum with their descriptions, or the interfaces of
    /// an object.
    names: IndexMap<String, Option<String>>,
    /// An input with exactly one field.
    one_of: bool,
}

#[derive(Default)]
struct Schema {
    types: IndexMap<String, Definition>,
    /// The types of the operations.
    roots: IndexSet<String>,
    /// Whether a field gets a name in Python that another one has, see [`EXCLUSIVE`].
    renamed: bool,
}

pub fn read(source: &[u8], snake_case: bool, definitions: &mut Definitions) -> Result<(), Error> {
    let mut tokens = Tokens::new(source, Language::GraphQl)?;
    let mut schema = Schema::default();
    while *tokens.peek() != Token::End {
        definition(&mut tokens, &mut schema)?;
    }
    if schema.roots.is_empty() {
        let names = ["Query", "Mutation", "Subscription"];
        schema.roots.extend(names.map(String::from));
    }
    let fields = schema.types.values().flat_map(|own| &own.fields);
    let mut names: HashSet<&str> = fields.map(|field| &*field.name).collect();
    names.insert(TYPE_NAME);
    schema.renamed = names.iter().any(|name| {
        let own = field_name(name, snake_case, is_attribute);
        own != **name && names.contains(&*own)
    });
    for (name, definition) in &schema.types {
        let own = schema.schema(name, definition, definitions);
        definitions.schemas.insert(name.clone(), own);
    }
    Ok(())
}

// ---- parsing

fn definition(tokens: &mut Tokens, schema: &mut Schema) -> Result<(), Error> {
    let description = description(tokens);
    let extends = tokens.word("extend");
    let line = tokens.line();
    let kind = match tokens.name()?.as_str() {
        "schema" => {
            directives(tokens)?;
            if tokens.sign('{') {
                while !tokens.sign('}') {
                    tokens.name()?;
                    tokens.expect(':')?;
                    schema.roots.insert(tokens.name()?);
                }
            }
            return Ok(());
        }
        "directive" => return directive_definition(tokens),
        "scalar" => Kind::Scalar,
        "type" => Kind::Object,
        "interface" => Kind::Interface,
        "union" => Kind::Union,
        "enum" => Kind::Enum,
        "input" => Kind::Input,
        "query" | "mutation" | "subscription" | "fragment" => {
            let message = "this is a document with operations, not a schema";
            return Err(tokens.error(line, message));
        }
        other => return Err(tokens.error(line, &format!("unknown definition `{other}`"))),
    };
    let name = tokens.name()?;
    let known = schema.types.get(&name);
    if known.is_some_and(|known| !extends || known.kind != kind) {
        let message = format!("`{name}` is defined twice");
        return Err(tokens.error(line, &message));
    }
    let own = schema.types.entry(name).or_insert_with(|| Definition {
        kind,
        description: None,
        fields: Vec::new(),
        names: IndexMap::new(),
        one_of: false,
    });
    if description.is_some() {
        own.description = description;
    }
    if matches!(kind, Kind::Object | Kind::Interface) && tokens.word("implements") {
        tokens.sign('&');
        while matches!(tokens.peek(), Token::Name(_)) {
            own.names.insert(tokens.name()?, None);
            tokens.sign('&');
        }
    }
    let found = directives(tokens)?;
    own.one_of |= kind == Kind::Input && found.iter().any(|name| name == "oneOf");
    match kind {
        Kind::Scalar => {}
        Kind::Object | Kind::Interface | Kind::Input => {
            if tokens.sign('{') {
                while !tokens.sign('}') {
                    let field = field(tokens)?;
                    own.fields.retain(|known| known.name != field.name);
                    own.fields.push(field);
                }
            }
        }
        Kind::Union => {
            if tokens.sign('=') {
                tokens.sign('|');
                own.names.insert(tokens.name()?, None);
                while tokens.sign('|') {
                    own.names.insert(tokens.name()?, None);
                }
            }
        }
        Kind::Enum => {
            if tokens.sign('{') {
                while !tokens.sign('}') {
                    let description = self::description(tokens);
                    let value = tokens.name()?;
                    directives(tokens)?;
                    own.names.insert(value, description);
                }
            }
        }
    }
    Ok(())
}

fn description(tokens: &mut Tokens) -> Option<String> {
    let Token::Text(text) = tokens.peek().clone() else {
        return None;
    };
    tokens.next();
    Some(text)
}

/// A field of an object or an input. What the arguments of one are is not in the data.
fn field(tokens: &mut Tokens) -> Result<Field, Error> {
    let description = description(tokens);
    let name = tokens.name()?;
    if tokens.sign('(') {
        while !tokens.sign(')') {
            field(tokens)?;
        }
    }
    tokens.expect(':')?;
    let ty = self::ty(tokens)?;
    let default = tokens.sign('=').then(|| value(tokens)).transpose()?;
    let directives = directives(tokens)?;
    Ok(Field {
        name,
        description,
        ty,
        default,
        deprecated: directives.iter().any(|name| name == "deprecated"),
    })
}

fn ty(tokens: &mut Tokens) -> Result<Type, Error> {
    // A list in a list in a list: each is a level of the stack.
    let mut depth = 0;
    while tokens.sign('[') {
        depth += 1;
        if depth > 32 {
            return Err(tokens.error(tokens.line(), "too many lists in each other"));
        }
    }
    let mut ty = Type::Named(tokens.name()?);
    loop {
        if tokens.sign('!') {
            ty = Type::Required(Box::new(ty));
        }
        if depth == 0 {
            return Ok(ty);
        }
        tokens.expect(']')?;
        depth -= 1;
        ty = Type::List(Box::new(ty));
    }
}

/// The names of the directives that come next.
fn directives(tokens: &mut Tokens) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    while tokens.sign('@') {
        names.push(tokens.name()?);
        if tokens.sign('(') {
            while !tokens.sign(')') {
                tokens.name()?;
                tokens.expect(':')?;
                value(tokens)?;
            }
        }
    }
    Ok(names)
}

fn directive_definition(tokens: &mut Tokens) -> Result<(), Error> {
    tokens.expect('@')?;
    tokens.name()?;
    if tokens.sign('(') {
        while !tokens.sign(')') {
            field(tokens)?;
        }
    }
    tokens.word("repeatable");
    if !tokens.word("on") {
        return Err(tokens.unexpected("`on`"));
    }
    tokens.sign('|');
    tokens.name()?;
    while tokens.sign('|') {
        tokens.name()?;
    }
    Ok(())
}

fn value(tokens: &mut Tokens) -> Result<Value, Error> {
    nested_value(tokens, 0)
}

fn nested_value(tokens: &mut Tokens, depth: usize) -> Result<Value, Error> {
    let line = tokens.line();
    if depth > 100 {
        return Err(tokens.error(line, "too many values in each other"));
    }
    Ok(match tokens.peek().clone() {
        Token::Sign('[') => {
            tokens.next();
            let mut items = Vec::new();
            while !tokens.sign(']') {
                items.push(nested_value(tokens, depth + 1)?);
            }
            items.into()
        }
        Token::Sign('{') => {
            tokens.next();
            let mut map = Map::new();
            while !tokens.sign('}') {
                let name = tokens.name()?;
                tokens.expect(':')?;
                map.insert(name, nested_value(tokens, depth + 1)?);
            }
            map.into()
        }
        token => {
            let value = match token {
                Token::Text(text) => text.into(),
                Token::Number(text) => match text.parse::<Number>() {
                    Ok(number) => Value::Number(number),
                    Err(_) => return Err(tokens.error(line, &format!("invalid number `{text}`"))),
                },
                Token::Name(name) => match &*name {
                    "true" => true.into(),
                    "false" => false.into(),
                    "null" => Value::Null,
                    _ => name.into(),
                },
                _ => return Err(tokens.unexpected("a value")),
            };
            tokens.next();
            value
        }
    })
}

// ---- types as schemas

impl Schema {
    fn schema(&self, name: &str, definition: &Definition, out: &mut Definitions) -> Value {
        let mut schema = match definition.kind {
            Kind::Scalar => {
                let message = "a scalar without a known type: accepts anything";
                out.problem(name, "", message);
                json!({})
            }
            Kind::Enum => {
                let values: Vec<&String> = definition.names.keys().collect();
                json!({"type": "string", "enum": values})
            }
            Kind::Union => self.one_of(name, definition.names.keys(), out),
            // What is there is one of the objects, with all that it has.
            Kind::Interface => {
                let objects = self
                    .types
                    .iter()
                    .filter(|(_, own)| own.kind == Kind::Object && own.names.contains_key(name));
                let objects: Vec<&String> = objects.map(|(name, _)| name).collect();
                if objects.is_empty() {
                    self.object(name, definition, out)
                } else {
                    self.one_of(name, objects.into_iter(), out)
                }
            }
            Kind::Object | Kind::Input => self.object(name, definition, out),
        };
        let values = definition.names.iter();
        let values =
            values.filter_map(|(value, text)| Some(format!("- `{value}`: {}", text.as_ref()?)));
        let values = values.collect::<Vec<_>>().join("\n");
        let parts = definition
            .description
            .clone()
            .into_iter()
            .chain(Some(values));
        let parts: Vec<String> = parts.filter(|part| !part.is_empty()).collect();
        if !parts.is_empty() {
            schema["description"] = parts.join("\n\n").into();
        }
        schema
    }

    fn one_of<'n>(
        &self,
        name: &str,
        members: impl Iterator<Item = &'n String>,
        out: &mut Definitions,
    ) -> Value {
        let mut members: Vec<Value> = members.map(|m| self.named(m, name, "", out)).collect();
        match members.len() {
            0 => json!({}),
            1 => members.remove(0),
            _ => json!({"anyOf": members, EXCLUSIVE: self.renamed}),
        }
    }

    fn object(&self, name: &str, definition: &Definition, out: &mut Definitions) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        // No answer has all fields of these.
        let root = self.roots.contains(name);
        // If a query asks for it, it tells the members of a union apart.
        match definition.kind {
            Kind::Object if !root => {
                properties.insert(TYPE_NAME.into(), json!({"const": name}));
            }
            Kind::Interface => {
                properties.insert(TYPE_NAME.into(), json!({"type": "string"}));
            }
            _ => {}
        }
        for field in &definition.fields {
            let path = format!(".{}", field.name);
            let mut property = self.ty(&field.ty, name, &path, out);
            if matches!(field.ty, Type::Required(_)) && field.default.is_none() && !root {
                required.push(&field.name);
            }
            if let Some(default) = &field.default {
                property["default"] = default.clone();
            }
            if let Some(description) = &field.description {
                property["description"] = description.clone().into();
            }
            if field.deprecated {
                property["deprecated"] = true.into();
            }
            properties.insert(field.name.clone(), property);
        }
        let mut schema = json!({
            "type": "object",
            "properties": properties,
            "required": required,
        });
        if definition.one_of {
            schema["minProperties"] = 1.into();
            schema["maxProperties"] = 1.into();
        }
        schema
    }

    fn ty(&self, ty: &Type, name: &str, path: &str, out: &mut Definitions) -> Value {
        match ty {
            Type::Required(inner) => self.not_null(inner, name, path, out),
            inner => nullable(self.not_null(inner, name, path, out)),
        }
    }

    fn not_null(&self, ty: &Type, name: &str, path: &str, out: &mut Definitions) -> Value {
        match ty {
            Type::Named(own) => self.named(own, name, path, out),
            Type::List(items) => {
                let items = self.ty(items, name, &format!("{path}[]"), out);
                json!({"type": "array", "items": items})
            }
            Type::Required(inner) => self.not_null(inner, name, path, out),
        }
    }

    fn named(&self, target: &str, name: &str, path: &str, out: &mut Definitions) -> Value {
        if self.types.contains_key(target) {
            return reference(target);
        }
        match target {
            "Int" => json!({"type": "integer", "format": "int32"}),
            "Float" => json!({"type": "number"}),
            "Boolean" => json!({"type": "boolean"}),
            "String" | "ID" => json!({"type": "string"}),
            _ => {
                let message = format!("unknown type {target:?}: accepts anything");
                out.problem(name, path, message);
                json!({})
            }
        }
    }
}
