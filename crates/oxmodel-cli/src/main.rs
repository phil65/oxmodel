//! `oxmodel openapi.yaml -o models.py`

use std::process::ExitCode;

fn main() -> ExitCode {
    oxmodel_cli::main_with(std::env::args_os()).into()
}
