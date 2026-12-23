//! `oxmodel openapi.yaml -o models.py`

use std::process::ExitCode;

// Documents are very many small strings and maps.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    oxmodel_cli::main_with(std::env::args_os()).into()
}
