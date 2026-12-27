__version__: str

class OxmodelError(ValueError): ...

def generate(
    source: bytes,
    *,
    input_format: str | None,
    output_format: str,
    class_name: str | None,
    base_class: str | None,
    operations: bool,
    parameters: bool,
    response_headers: bool,
    fetch: bool,
    headers: list[tuple[str, str]],
    base: str | None,
    merge_classes: bool,
    enum_classes: bool,
    names: list[tuple[str, str]],
    types: list[tuple[str, str]],
    format_types: list[tuple[str, str]],
    only: list[str],
    only_paths: list[str],
    constant_defaults: bool,
    descriptions: bool,
    schema_extras: bool,
    snake_case: bool,
    camel_aliases: bool,
    alias_config: bool,
    formats: bool,
    validators: bool,
    line_length: int,
    types_module: str | None,
    source_name: str | None,
) -> tuple[str, list[tuple[str, str]], list[tuple[str, str]], str | None]: ...
def run_cli(args: list[str]) -> int: ...
