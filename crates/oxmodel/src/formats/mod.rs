//! Other formats than OpenAPI and JSON Schema: each becomes a JSON Schema, and what that can't say a
//! [`Problem`].

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::external::Loader;
use crate::{Error, Options};

mod avro;
mod example;
mod graphql;
mod lexer;
mod protobuf;

/// Keywords that start with this are only for oxmodel itself.
pub const INTERNAL: &str = "x-oxmodel-";
/// On an `anyOf`: each value is meant for one member, even if others would accept it as well.
/// `false`: and no member has a property that is called like a field of another one is in Python.
pub const EXCLUSIVE: &str = "x-oxmodel-exclusive";
/// On a property: what to call the field.
pub const FIELD_NAME: &str = "x-oxmodel-field-name";

/// The format of a naive date and time, which JSON Schema doesn't have.
const LOCAL_DATE_TIME: &str = "x-oxmodel-local-date-time";

/// What the source is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputFormat {
    /// OpenAPI or JSON Schema, as JSON or YAML.
    Schema,
    /// The schema of Apache Avro as JSON (`.avsc`).
    Avro,
    /// The schema definition language of GraphQL.
    GraphQl,
    /// Protocol Buffers (`.proto`): the models are for messages as JSON.
    Protobuf,
    /// Not a schema, but data as an example: one or several JSON documents, or YAML.
    Example,
}

impl InputFormat {
    /// The name of the format in the options of the command and in Python.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "schema" => Self::Schema,
            "avro" => Self::Avro,
            "graphql" => Self::GraphQl,
            "protobuf" => Self::Protobuf,
            "example" => Self::Example,
            _ => return None,
        })
    }

    /// The format of a file with this name.
    fn of_file(name: &str) -> Self {
        let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
        match extension.to_ascii_lowercase().as_str() {
            "avsc" => Self::Avro,
            "graphql" | "graphqls" | "gql" => Self::GraphQl,
            "proto" => Self::Protobuf,
            _ => Self::Schema,
        }
    }
}

/// Something that the JSON Schema doesn't express.
pub struct Problem {
    /// The definition it is about, empty for the whole document.
    pub key: String,
    /// Where it is in there: `.tags[]`.
    pub path: String,
    pub message: String,
}

/// A document as JSON Schema.
pub struct Converted {
    pub root: Value,
    pub problems: Vec<Problem>,
    /// Whether the models are for JSON, and not for data that has Python's types already.
    pub json: bool,
    /// The options that go with it, if they differ.
    pub options: Option<Options>,
}

/// `None` if the source is a schema already.
pub fn convert(
    source: &[u8],
    options: &Options,
    loader: Option<&mut Loader<'_>>,
) -> Result<Option<Converted>, Error> {
    let by_name = || options.source_name.as_deref().map(InputFormat::of_file);
    let format = options.input_format.or_else(by_name);
    let mut definitions = Definitions::default();
    let mut own = None;
    match format.unwrap_or(InputFormat::Schema) {
        InputFormat::Schema => return Ok(None),
        InputFormat::Example => {
            return Ok(Some(Converted {
                root: example::schema(source)?,
                problems: Vec::new(),
                json: true,
                options: None,
            }));
        }
        InputFormat::Avro => {
            avro::read(source, options.formats, &mut definitions)?;
            let known = |(format, _): &(String, String)| format == LOCAL_DATE_TIME;
            if definitions.local_date_time && !options.format_types.iter().any(known) {
                let own = own.insert(options.clone());
                let path = "datetime.datetime";
                own.format_types.push((LOCAL_DATE_TIME.into(), path.into()));
            }
        }
        InputFormat::GraphQl => graphql::read(source, options.snake_case, &mut definitions)?,
        InputFormat::Protobuf => {
            let location = options.location.as_deref().unwrap_or_default();
            protobuf::read(source, location, loader, &mut definitions)?;
        }
    }
    if definitions.schemas.is_empty() {
        return Err(Error::UnknownDocument("there are no types in it"));
    }
    if options.class_name.is_some() {
        let name = options.class_name.clone().unwrap_or_default();
        return Err(Error::ClassName(
            name,
            "the types in the document have names",
        ));
    }
    Ok(Some(Converted {
        root: json!({"$defs": definitions.schemas}),
        problems: definitions.problems,
        json: format != Some(InputFormat::Avro),
        options: own,
    }))
}

/// The types of a document by their key.
#[derive(Default)]
struct Definitions {
    schemas: Map<String, Value>,
    problems: Vec<Problem>,
    /// Whether [`LOCAL_DATE_TIME`] is used.
    local_date_time: bool,
}

impl Definitions {
    fn problem(&mut self, key: &str, path: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem {
            key: key.into(),
            path: path.into(),
            message: message.into(),
        });
    }
}

/// The reference to a definition.
fn reference(key: &str) -> Value {
    let token = key.replace('~', "~0").replace('/', "~1");
    json!({"$ref": format!("#/$defs/{}", token.replace('%', "%25"))})
}

fn nullable(schema: Value) -> Value {
    match schema {
        Value::Object(map) if map.is_empty() => Value::Object(map),
        schema => json!({"anyOf": [schema, {"type": "null"}]}),
    }
}

/// Keys for full names (`com.example.Pet`): without the namespace, unless that is ambiguous.
fn short_names<'a>(names: impl Iterator<Item = (&'a str, &'a str)>) -> HashMap<String, String> {
    let names: Vec<(&str, &str)> = names.collect();
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (_, short) in &names {
        *count.entry(short).or_default() += 1;
    }
    let key = |(full, short): &(&str, &str)| {
        let key = if count[short] == 1 { short } else { full };
        (String::from(*full), String::from(*key))
    };
    names.iter().map(key).collect()
}
