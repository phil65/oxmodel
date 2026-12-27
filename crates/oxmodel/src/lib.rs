//! Generate Pydantic v2 models from OpenAPI documents and JSON Schemas, and other classes from other
//! formats, see [`InputFormat`] and [`OutputFormat`].
//!
//! The pipeline: `formats` turns other formats into JSON Schema, `document` parses JSON or YAML (`json_schema`: `$id`, anchors and drafts), `lower` turns the schemas into a small typed
//! IR (`ir`), `finalize` settles what needs the whole picture (field names, discriminators,
//! defaults), `order` sorts the definitions and `emit` writes formatted Python.

mod document;
mod emit;
mod enums;
mod external;
mod extras;
mod finalize;
mod formats;
mod ir;
mod json_schema;
mod layout;
mod lower;
mod merge;
mod names;
mod operations;
mod order;
mod overlap;
mod parameters;
mod pattern;
mod python;
mod select;
mod targets;
mod unicode;
mod uri;
mod validators;

use std::fmt;

use ir::DefId;

pub use document::Error;
pub use external::{LoadError, Loaded, Loader};
pub use formats::InputFormat;
pub use targets::OutputFormat;
pub use uri::resolve as resolve_uri;

/// What the generated code looks like.
#[derive(Debug, Clone)]
pub struct Options {
    /// What the source is written in; `None`: the extension of `source_name` says so, and without
    /// a known one it is OpenAPI or JSON Schema.
    pub input_format: Option<InputFormat>,
    /// What the generated classes are.
    pub output_format: OutputFormat,
    /// Name of the class for a JSON Schema itself (not its `$defs`), instead of its title or the
    /// name of its file.
    pub class_name: Option<String>,
    /// Dotted path of the class the models derive from, instead of `pydantic.BaseModel`.
    pub base_class: Option<String>,
    /// Generate the schemas written inline in request bodies and responses too.
    pub operations: bool,
    /// Generate a class for the query, path, header and cookie parameters of each operation.
    pub parameters: bool,
    /// Generate a class for the headers of each response of an operation.
    pub response_headers: bool,
    /// Use one class for inline objects that are the same.
    pub merge_classes: bool,
    /// Write `StrEnum`, `IntEnum` and `Enum` classes for enums with several values, instead of
    /// `Literal`s.
    pub enum_classes: bool,
    /// Names for the classes and aliases of schemas, by the key they have in [`Generated::names`].
    pub names: Vec<(String, String)>,
    /// Dotted paths of types to use instead of schemas (`Pet`) or their properties (`Pet.tag`),
    /// with the keys of [`Generated::names`].
    pub types: Vec<(String, String)>,
    /// Dotted paths of types for the `format` of texts and numbers.
    pub format_types: Vec<(String, String)>,
    /// Generate only the schemas with these keys of [`Generated::names`], and those they use.
    pub only: Vec<String>,
    /// Generate only the operations, parameters and response headers of these paths, and what they
    /// use. `*` stands for any text.
    pub only_paths: Vec<String>,
    /// Give required constants (`const`, an `enum` of one value) their value as default.
    pub constant_defaults: bool,
    /// Write descriptions as docstrings and `Field(description=...)`.
    pub descriptions: bool,
    /// Write titles, examples and `x-` extensions as arguments of `Field` and `ConfigDict`.
    pub schema_extras: bool,
    /// Rename all fields to `snake_case` (with an alias for the name in the document).
    pub snake_case: bool,
    /// The base class has `alias_generator=to_camel`: leave out the aliases that come from it.
    /// The settings for aliases are left to it too, as without `alias_config`.
    pub camel_aliases: bool,
    /// Write `validate_by_name` and `serialize_by_alias` for classes with aliases; otherwise
    /// the base class decides.
    pub alias_config: bool,
    /// Map string formats (`date-time`, `uuid`, `uri`, ...) to Python types; otherwise `str`.
    pub formats: bool,
    /// Enforce keywords that types can't express with validators, instead of a warning.
    pub validators: bool,
    /// The longest line the layout aims for.
    pub line_length: usize,
    /// Dotted path of a second module for the types that need no class (`Literal`s, constrained
    /// strings, ...), see [`Generated::types`].
    pub types_module: Option<String>,
    /// File name of the input, for the header comment (and the class of a JSON Schema without
    /// a title).
    pub source_name: Option<String>,
    /// Where the input is from, as a URI (`file:///...` or a URL): references to other documents
    /// are relative to it. Only an input that is a file itself can refer to files.
    pub location: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            input_format: None,
            output_format: OutputFormat::Pydantic,
            class_name: None,
            base_class: None,
            operations: false,
            parameters: false,
            response_headers: false,
            merge_classes: false,
            enum_classes: false,
            names: Vec::new(),
            types: Vec::new(),
            format_types: Vec::new(),
            only: Vec::new(),
            only_paths: Vec::new(),
            constant_defaults: false,
            descriptions: true,
            schema_extras: false,
            snake_case: false,
            camel_aliases: false,
            alias_config: true,
            formats: true,
            validators: false,
            line_length: 88,
            types_module: None,
            source_name: None,
            location: None,
        }
    }
}

/// Something in the document the generated models don't express.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Warning {
    /// Where: the component and the path below it (`Pet.tags[]`).
    pub location: String,
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.location, self.message)
    }
}

/// The result of [`generate`].
#[derive(Debug, Clone)]
pub struct Generated {
    /// A complete Python module.
    pub code: String,
    /// The module `types_module`, if that option is set. `code` imports what it uses from there.
    pub types: Option<String>,
    /// Where the models accept more than the document says, in document order.
    pub warnings: Vec<Warning>,
    /// The class or type alias of each named schema: (schema name, Python name), but for those
    /// with an own type. A JSON Schema
    /// itself has the name `#`, schemas of operations have their pointer, parameters that of the
    /// operation and their place (`#/paths/~1pets/get/parameters/query`), response headers theirs
    /// (`#/paths/~1pets/get/responses/200/headers`). Those of other documents
    /// have the reference that leads to them from the input (`common.yaml#/$defs/Money`).
    pub names: Vec<(String, String)>,
}

/// Generate a Python module with one model or type alias per component schema of an OpenAPI
/// document, or for a JSON Schema and its `$defs` (JSON or YAML).
///
/// # Errors
/// If the source is neither valid JSON nor YAML, has no component schemas and is no schema
/// itself, or if a name in the options is not a valid one.
pub fn generate(source: &[u8], options: &Options) -> Result<Generated, Error> {
    generate_from(source, options, None)
}

/// The same as [`generate`] for a document in several files: `loader` gets those it refers to.
/// What it can't get is `Any`, with a warning.
///
/// A document from the web never leads to a call of `loader` with a `file:` URI.
///
/// # Errors
/// As for [`generate`].
pub fn generate_with<'l>(
    source: &[u8],
    options: &Options,
    loader: &'l mut Loader<'l>,
) -> Result<Generated, Error> {
    generate_from(source, options, Some(loader))
}

fn generate_from<'l>(
    source: &[u8],
    options: &Options,
    mut loader: Option<&'l mut Loader<'l>>,
) -> Result<Generated, Error> {
    targets::check(options)?;
    let converted = formats::convert(source, options, loader.as_deref_mut())?;
    let json = converted.as_ref().is_none_or(|converted| converted.json);
    let (document, problems, mut own) = match converted {
        Some(converted) => {
            let document = document::Document::from_schema(converted.root);
            (document, converted.problems, converted.options)
        }
        None => {
            let location = options.location.as_deref();
            let document = document::Document::parse(source, location, loader)?;
            (document, Vec::new(), None)
        }
    };
    // These types are for JSON as it is, in which a date is a text.
    if json && options.output_format == OutputFormat::TypedDict {
        own.get_or_insert_with(|| options.clone()).formats = false;
    }
    let options = own.as_ref().unwrap_or(options);
    let arena = typed_arena::Arena::new();
    let mut module = lower::lower(&document, &arena, options)?;
    for problem in problems {
        let id = module.names.iter().find(|(key, _)| *key == problem.key);
        let id = id.map(|(_, id)| *id);
        let name = id.map_or("", |id| &module.def(id).name);
        let warning = Warning {
            location: format!("{name}{}", problem.path),
            message: problem.message,
        };
        // Of a type of its own, nothing has to be known.
        if id.is_none_or(|id| !module.def(id).replaced) {
            module.warnings.push((warning, id.into_iter().collect()));
        }
    }
    finalize::finalize(&mut module, options);
    targets::adapt(&mut module, options, json);
    let second_names = order::second_names(&module);
    let mut order = order::order(&module, &second_names);
    let base = options.base_class.as_deref();
    let base = base.and_then(|path| lower::split_path(path).ok());
    finalize::rename_builtins(&mut module, &order, base.map(|(_, name)| name));
    let roots = module.roots.as_ref();
    let used = roots.map(|roots| select::reachable(&module, roots));
    let is_used = |id: &DefId| used.as_ref().is_none_or(|used| used.contains(id));
    let defs = &module.defs;
    let written = |id: &DefId| !defs[id.0].replaced && is_used(id);
    order.retain(written);
    module.names.retain(|(_, id)| written(id));
    let about_used = |ids: &[DefId]| ids.is_empty() || ids.iter().any(is_used);
    module.warnings.retain(|(_, ids)| about_used(ids));
    let (code, types) = emit::emit(&module, &order, &second_names, options);
    let names = module.names.into_iter();
    let names = names
        .map(|(schema, id)| (schema, module.defs[id.0].name.clone()))
        .collect();
    Ok(Generated {
        code,
        types,
        warnings: module.warnings.into_iter().map(|(w, _)| w).collect(),
        names,
    })
}
