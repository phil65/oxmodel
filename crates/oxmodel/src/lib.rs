//! Generate Pydantic v2 models from OpenAPI documents.
//!
//! The pipeline: `document` parses JSON or YAML, `lower` turns the schemas into a small typed
//! IR (`ir`), `finalize` settles what needs the whole picture (field names, discriminators,
//! defaults), `order` sorts the definitions and `emit` writes formatted Python.

mod document;
mod emit;
mod finalize;
mod ir;
mod layout;
mod lower;
mod merge;
mod names;
mod order;
mod python;

use std::fmt;

pub use document::Error;

/// What the generated code looks like.
#[derive(Debug, Clone)]
pub struct Options {
    /// Dotted path of the class the models derive from, instead of `pydantic.BaseModel`.
    pub base_class: Option<String>,
    /// Write descriptions as docstrings and `Field(description=...)`.
    pub descriptions: bool,
    /// Rename all fields to `snake_case` (with an alias for the name in the document).
    pub snake_case: bool,
    /// Map string formats (`date-time`, `uuid`, `uri`, ...) to Python types; otherwise `str`.
    pub formats: bool,
    /// The longest line the layout aims for.
    pub line_length: usize,
    /// Name of the input for the header comment.
    pub source_name: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            base_class: None,
            descriptions: true,
            snake_case: false,
            formats: true,
            line_length: 88,
            source_name: None,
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
    /// Where the models accept more than the document says, in document order.
    pub warnings: Vec<Warning>,
    /// The class or type alias of each component schema: (schema name, Python name).
    pub names: Vec<(String, String)>,
}

/// Generate a Python module with one model or type alias per component schema of an OpenAPI
/// document (JSON or YAML).
///
/// # Errors
/// If the source is neither valid JSON nor YAML, or has no component schemas.
pub fn generate(source: &[u8], options: &Options) -> Result<Generated, Error> {
    let document = document::Document::parse(source)?;
    let arena = typed_arena::Arena::new();
    let mut module = lower::lower(&document, &arena, options)?;
    finalize::finalize(&mut module, options);
    let order = order::order(&module);
    let code = emit::emit(&module, &order, options);
    // The definitions of the components come first, in document order.
    let names = document.schemas()?.keys().zip(&module.defs);
    let names = names
        .map(|(schema, def)| (schema.clone(), def.name.clone()))
        .collect();
    Ok(Generated {
        code,
        warnings: module.warnings,
        names,
    })
}
