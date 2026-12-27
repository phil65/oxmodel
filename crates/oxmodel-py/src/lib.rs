//! Python bindings; the public API is in `python/oxmodel/__init__.py`.

use std::ffi::OsString;

use oxmodel::{InputFormat, Options, OutputFormat};
use pyo3::create_exception;
use pyo3::exceptions::{PyOSError, PyValueError};
use pyo3::prelude::*;

// For what Rust allocates; Python keeps its own allocator.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

create_exception!(
    oxmodel,
    OxmodelError,
    PyValueError,
    "The document can't be turned into models."
);

/// Code, warnings as (location, message), (schema name, Python name) pairs, and the types module.
type Parts = (
    String,
    Vec<(String, String)>,
    Vec<(String, String)>,
    Option<String>,
);

#[pyfunction]
#[pyo3(signature = (source, *, input_format, output_format, class_name, base_class, operations, parameters, response_headers, fetch, headers, base, merge_classes, enum_classes, names, types, format_types, only, only_paths, constant_defaults, descriptions, schema_extras, snake_case, camel_aliases, alias_config, formats, validators, line_length, types_module, source_name))]
#[expect(clippy::too_many_arguments, reason = "keyword arguments in Python")]
fn generate(
    py: Python<'_>,
    source: &[u8],
    input_format: Option<String>,
    output_format: &str,
    class_name: Option<String>,
    base_class: Option<String>,
    operations: bool,
    parameters: bool,
    response_headers: bool,
    fetch: bool,
    headers: Vec<(String, String)>,
    base: Option<OsString>,
    merge_classes: bool,
    enum_classes: bool,
    names: Vec<(String, String)>,
    types: Vec<(String, String)>,
    format_types: Vec<(String, String)>,
    only: Vec<String>,
    only_paths: Vec<String>,
    constant_defaults: bool,
    descriptions: bool,
    schema_extras: bool,
    snake_case: bool,
    camel_aliases: bool,
    alias_config: bool,
    formats: bool,
    validators: bool,
    line_length: usize,
    types_module: Option<String>,
    source_name: Option<String>,
) -> PyResult<Parts> {
    let location = base.map(|base| {
        let failed = |error| PyOSError::new_err(format!("{}: {error}", base.display()));
        oxmodel_cli::location(&base).map_err(failed)
    });
    let input_format = input_format.map(|name| {
        let unknown = || OxmodelError::new_err(format!("unknown input format {name:?}"));
        InputFormat::parse(&name).ok_or_else(unknown)
    });
    let unknown = || OxmodelError::new_err(format!("unknown output format {output_format:?}"));
    let output_format = OutputFormat::parse(output_format).ok_or_else(unknown)?;
    let options = Options {
        output_format,
        input_format: input_format.transpose()?,
        class_name,
        base_class,
        operations,
        parameters,
        response_headers,
        merge_classes,
        enum_classes,
        names,
        types,
        format_types,
        only,
        only_paths,
        constant_defaults,
        descriptions,
        schema_extras,
        snake_case,
        camel_aliases,
        alias_config,
        formats,
        validators,
        line_length,
        types_module,
        source_name,
        location: location.transpose()?,
    };
    let fetch = match (fetch, headers.is_empty()) {
        (fetch, true) => Ok(fetch.into()),
        (false, false) => Err("`headers` are only for `fetch=True`".into()),
        (true, false) => {
            let location = options.location.as_deref();
            oxmodel_cli::Fetch::with_headers(headers, location)
        }
    };
    let fetch = fetch.map_err(OxmodelError::new_err)?;
    let generated = py
        .detach(|| oxmodel_cli::generate(source, &options, fetch))
        .map_err(|error| OxmodelError::new_err(error.to_string()))?;
    let warnings = generated
        .warnings
        .into_iter()
        .map(|w| (w.location, w.message))
        .collect();
    Ok((generated.code, warnings, generated.names, generated.types))
}

/// Run the command line and return its exit code.
#[pyfunction]
fn run_cli(py: Python<'_>, args: Vec<OsString>) -> u8 {
    py.detach(|| oxmodel_cli::main_with(args))
}

#[pymodule(gil_used = false)]
fn _oxmodel(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("OxmodelError", m.py().get_type::<OxmodelError>())?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(generate, m)?)?;
    m.add_function(wrap_pyfunction!(run_cli, m)?)
}
