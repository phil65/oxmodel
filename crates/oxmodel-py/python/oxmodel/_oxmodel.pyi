__version__: str

class OxmodelError(ValueError): ...

def generate(
    source: bytes,
    *,
    base_class: str | None,
    descriptions: bool,
    snake_case: bool,
    formats: bool,
    line_length: int,
    source_name: str | None,
) -> tuple[str, list[tuple[str, str]], list[tuple[str, str]]]: ...
def run_cli(args: list[str]) -> int: ...
