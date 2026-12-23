__version__: str

class OxmodelError(ValueError): ...

def generate(
    source: bytes,
    *,
    class_name: str | None,
    base_class: str | None,
    operations: bool,
    parameters: bool,
    fetch: bool,
    base: str | None,
    merge_classes: bool,
    constant_defaults: bool,
    descriptions: bool,
    snake_case: bool,
    camel_aliases: bool,
    alias_config: bool,
    formats: bool,
    line_length: int,
    source_name: str | None,
) -> tuple[str, list[tuple[str, str]], list[tuple[str, str]]]: ...
def run_cli(args: list[str]) -> int: ...
