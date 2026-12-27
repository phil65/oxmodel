//! The command line, as a library: the Python wheel has the same command.

mod headers;
mod load;

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::{error, fs};

use clap::Parser;
use oxmodel::{InputFormat, Options, OutputFormat};

pub use headers::Fetch;
pub use load::{generate, location};

/// Generate Pydantic v2 models from an OpenAPI document, a JSON Schema or another format.
#[derive(Parser)]
#[command(name = "oxmodel", version)]
struct Args {
    /// OpenAPI document or JSON Schema, as JSON or YAML, or a file in another format, see
    /// `--input-format` (`-`: standard input)
    input: PathBuf,
    /// File to write (default: standard output); left alone if nothing changes
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Don't write; fail if the output file is not up to date
    #[arg(long, requires = "output")]
    check: bool,
    /// What the input is written in, if its extension doesn't say so (`.avsc`, `.graphql`, `.gql`,
    /// `.graphqls`, `.proto`; else `schema`: OpenAPI or JSON Schema). `example` is data to make
    /// models for
    #[arg(long, value_name = "FORMAT", value_parser = ["schema", "avro", "graphql", "protobuf", "example"])]
    input_format: Option<String>,
    /// What to generate: Pydantic models, or `TypedDict`s, dataclasses or `msgspec.Struct`s
    #[arg(long, value_name = "FORMAT", default_value = "pydantic",
          value_parser = ["pydantic", "typed-dict", "dataclass", "msgspec"])]
    output_format: String,
    /// Name for a JSON Schema itself, instead of its title or the file name
    #[arg(long, value_name = "NAME")]
    class_name: Option<String>,
    /// Class to derive the models from, instead of `pydantic.BaseModel`
    #[arg(long, value_name = "PACKAGE.CLASS")]
    base_class: Option<String>,
    /// Generate the schemas written inline in request bodies and responses too
    #[arg(long)]
    operations: bool,
    /// Generate a class for the query, path, header and cookie parameters of each operation
    #[arg(long)]
    parameters: bool,
    /// Generate a class for the headers of each response
    #[arg(long)]
    response_headers: bool,
    /// Fetch the URLs that the input or its files refer to
    #[arg(long)]
    fetch: bool,
    /// Header for fetching (repeatable), only sent to the scheme, host and port of `--base`. In
    /// double quotes, the shell puts variables in: `--header "Authorization: Bearer $TOKEN"`
    // Checked later, as errors of the parser show the value.
    #[arg(long = "header", value_name = "NAME: VALUE", requires = "fetch")]
    headers: Vec<String>,
    /// File, folder or URL that references are relative to, instead of the input file
    #[arg(long, value_name = "PATH|URL")]
    base: Option<PathBuf>,
    /// Use one class for inline objects that are the same
    #[arg(long)]
    merge_classes: bool,
    /// Write `StrEnum`, `IntEnum` and `Enum` classes instead of `Literal`s with several values
    #[arg(long)]
    enum_classes: bool,
    /// Name for the class of a schema (repeatable). The key is the name of the schema in the
    /// document, or whatever it has in `Generated.names`
    #[arg(long = "name", value_name = "KEY=CLASS", value_parser = pair)]
    names: Vec<(String, String)>,
    /// Type to import instead of generating a schema (`Money`) or for a property (`Pet.tag`), with
    /// the same keys (repeatable)
    #[arg(long = "type", value_name = "KEY=PACKAGE.TYPE", value_parser = pair)]
    types: Vec<(String, String)>,
    /// Type to import for a string or number format, such as `date-time` (repeatable)
    #[arg(long = "format-type", value_name = "FORMAT=PACKAGE.TYPE", value_parser = pair)]
    format_types: Vec<(String, String)>,
    /// Generate only this schema and those it uses, with the same keys as `--name` (repeatable)
    #[arg(long, value_name = "KEY")]
    only: Vec<String>,
    /// Generate only the operations, parameters or response headers of this path and what they use
    /// (repeatable); `*` stands for any text
    #[arg(long = "only-path", value_name = "PATH")]
    only_paths: Vec<String>,
    /// Give required constants their value as default, so that code doesn't have to pass them
    #[arg(long)]
    constant_defaults: bool,
    /// Name all fields in `snake_case`, with the original name as alias
    #[arg(long)]
    snake_case: bool,
    /// The base class has `alias_generator=to_camel`: leave out the aliases it makes
    #[arg(long, requires = "base_class")]
    camel_aliases: bool,
    /// Leave `validate_by_name` and `serialize_by_alias` to the base class
    #[arg(long, requires = "base_class")]
    no_alias_config: bool,
    /// Leave out docstrings and field descriptions
    #[arg(long)]
    no_descriptions: bool,
    /// Write titles, examples, `readOnly`, `writeOnly` and `x-` extensions as arguments of `Field` and `ConfigDict`
    #[arg(long)]
    schema_extras: bool,
    /// Use `str` for `date-time`, `uuid`, `uri` and other string formats
    #[arg(long)]
    no_formats: bool,
    /// Enforce what types can't express (`uniqueItems`, `not`, `if`, ...) with validators
    #[arg(long)]
    validators: bool,
    /// Put the types that need no class into a module of their own, next to the output file
    /// (`my.package.types`: `types.py`)
    #[arg(long, value_name = "PACKAGE.MODULE", requires = "output")]
    types_module: Option<String>,
    /// Longest line to aim for
    #[arg(long, default_value_t = 88)]
    line_length: usize,
    /// Fail if the models can't express something in the document
    #[arg(long)]
    strict: bool,
    /// Don't print warnings
    #[arg(short, long)]
    quiet: bool,
}

/// `KEY=VALUE`. A key may have a `=` in it, names and paths don't.
fn pair(text: &str) -> Result<(String, String), &'static str> {
    let (key, value) = text.rsplit_once('=').ok_or("there is no `=` in it")?;
    Ok((key.into(), value.into()))
}

/// Run the command with its arguments (the program name first) and return the exit code.
pub fn main_with(args: impl IntoIterator<Item = OsString>) -> u8 {
    let args: Vec<OsString> = args.into_iter().collect();
    let is_header = |arg: &OsString| arg.to_string_lossy().starts_with("--header");
    let secret = args.iter().any(is_header);
    let args = match Args::try_parse_from(args) {
        Ok(args) => args,
        // Without quotes, parts of a header are arguments of their own.
        Err(error) if secret && error.use_stderr() => {
            eprintln!(
                "error: {} (not shown, as it may be part of a header: these need quotes, \
                 `--header 'Name: value'`)",
                error.kind()
            );
            return 2;
        }
        Err(error) => {
            let _ = error.print();
            return u8::try_from(error.exit_code()).unwrap_or(2);
        }
    };
    run(&args).unwrap_or_else(|error| {
        eprintln!("error: {error}");
        2
    })
}

fn run(args: &Args) -> Result<u8, Box<dyn error::Error>> {
    let stdin = args.input == Path::new("-");
    let fetch = if args.headers.is_empty() {
        args.fetch.into()
    } else {
        let headers = args.headers.iter();
        let headers = headers.map(|header| header.split_once(':').unwrap_or_default());
        let base = args.base.as_ref().map(|base| base.to_string_lossy());
        Fetch::with_headers(headers, base.as_deref())?
    };
    let source = if stdin {
        let mut source = Vec::new();
        io::stdin().read_to_end(&mut source)?;
        source
    } else {
        fs::read(&args.input).map_err(|e| {
            // Without quotes, it may be the value of a header.
            if args.headers.is_empty() {
                format!("{}: {e}", args.input.display())
            } else {
                format!("the input file: {e}")
            }
        })?
    };
    let name = args.input.file_name().filter(|_| !stdin);
    let base = args.base.as_ref().or((!stdin).then_some(&args.input));
    let base = base.map(|base| {
        location(base.as_os_str()).map_err(|error| format!("{}: {error}", base.display()))
    });
    let options = Options {
        input_format: args.input_format.as_deref().and_then(InputFormat::parse),
        output_format: OutputFormat::parse(&args.output_format).expect("checked by clap"),
        class_name: args.class_name.clone(),
        base_class: args.base_class.clone(),
        operations: args.operations,
        parameters: args.parameters,
        response_headers: args.response_headers,
        merge_classes: args.merge_classes,
        enum_classes: args.enum_classes,
        names: args.names.clone(),
        types: args.types.clone(),
        format_types: args.format_types.clone(),
        only: args.only.clone(),
        only_paths: args.only_paths.clone(),
        constant_defaults: args.constant_defaults,
        descriptions: !args.no_descriptions,
        schema_extras: args.schema_extras,
        snake_case: args.snake_case,
        camel_aliases: args.camel_aliases,
        alias_config: !args.no_alias_config,
        formats: !args.no_formats,
        validators: args.validators,
        line_length: args.line_length,
        types_module: args.types_module.clone(),
        source_name: name.map(|name| name.to_string_lossy().into_owned()),
        location: base.transpose()?,
    };
    let generated = generate(&source, &options, fetch)?;
    if !args.quiet {
        for warning in &generated.warnings {
            eprintln!("warning: {warning}");
        }
    }
    if args.strict && !generated.warnings.is_empty() {
        eprintln!("error: {} warnings with --strict", generated.warnings.len());
        return Ok(1);
    }
    let Some(output) = &args.output else {
        io::stdout().write_all(generated.code.as_bytes())?;
        return Ok(0);
    };
    // Before the first of two files is written.
    if output.is_dir() {
        return Err(format!("{}: is a folder", output.display()).into());
    }
    let mut files = vec![(output.clone(), generated.code)];
    if let (Some(module), Some(types)) = (&args.types_module, generated.types) {
        let name = module.rsplit('.').next().unwrap_or_default();
        let path = output.with_file_name(format!("{name}.py"));
        // For Windows and macOS, `Types.py` is the same file.
        let same = |file: &Path| file.to_string_lossy().to_lowercase();
        if same(&path) == same(output) {
            return Err(format!("{}: both modules would be this file", path.display()).into());
        }
        // First, as the other one imports it.
        files.insert(0, (path, types));
    }
    let mut outdated = false;
    for (path, code) in files {
        let current = fs::read(&path).ok();
        // Git may have checked the file out with Windows line endings.
        let current = current.map(|c| String::from_utf8_lossy(&c).replace("\r\n", "\n"));
        if current.as_deref() == Some(code.as_str()) {
            continue;
        }
        if args.check {
            eprintln!("error: {} is not up to date", path.display());
            outdated = true;
        } else {
            fs::write(&path, code).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Ok(u8::from(outdated))
}
