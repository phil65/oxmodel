"""Generate Pydantic v2 models from OpenAPI documents and JSON Schemas."""

from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any

from oxmodel._oxmodel import OxmodelError, __version__
from oxmodel._oxmodel import generate as _generate

if TYPE_CHECKING:
    import os

__all__ = ["Generated", "OxmodelError", "Warning", "__version__", "generate"]


@dataclass(frozen=True, slots=True)
class Warning:  # noqa: A001
    """Something in the document the generated models don't express."""

    location: str
    """The component and the path below it (`Pet.tags[]`)."""
    message: str

    def __str__(self) -> str:
        return f"{self.location}: {self.message}"


@dataclass(frozen=True, slots=True)
class Generated:
    """A generated module."""

    code: str
    """The source of the module."""
    warnings: list[Warning] = field(default_factory=list)
    """Where the models accept more than the document says."""
    names: dict[str, str] = field(default_factory=dict)
    """The class or type alias of each named schema; a JSON Schema itself has the name `#`,
    schemas of operations have their JSON pointer, parameters that of the operation and their place
    (`#/paths/~1pets/get/parameters/query`), and schemas of other documents the reference that leads
    to them (`common.yaml#/$defs/Money`)."""


def generate(
    source: str | bytes | os.PathLike[str] | Mapping[str, Any],
    *,
    class_name: str | None = None,
    base_class: str | None = None,
    operations: bool = False,
    parameters: bool = False,
    fetch: bool = False,
    base: str | os.PathLike[str] | None = None,
    merge_classes: bool = False,
    constant_defaults: bool = False,
    descriptions: bool = True,
    snake_case: bool = False,
    camel_aliases: bool = False,
    alias_config: bool = True,
    formats: bool = True,
    line_length: int = 88,
) -> Generated:
    """Generate a Python module from an OpenAPI document or a JSON Schema.

    Args:
        source: The document: a path object, JSON or YAML text, or the parsed document. A `str`
            is always the text, never a path.
        class_name: Name for a JSON Schema itself (not its `$defs`), instead of its title or the
            name of its file
        base_class: Dotted path of a class to derive the models from, instead of
            `pydantic.BaseModel`
        operations: Whether to generate the schemas written inline in request bodies and
            responses too
        parameters: Whether to generate a class for the query, path, header and cookie parameters
            of each operation
        fetch: Whether to fetch the URLs that the document or its files refer to
        base: File, folder or URL that references to other documents are relative to. Without
            it, a path object as `source` can refer to files, and text or a parsed document
            can't
        merge_classes: Whether inline objects that are the same share a class
        constant_defaults: Whether required constants have their value as default, so that code
            doesn't have to pass them
        descriptions: Whether to write docstrings and field descriptions
        snake_case: Whether to name all fields in `snake_case`, with the original name as alias
        camel_aliases: Whether `base_class` has `alias_generator=to_camel` in its config: aliases
            that come from it are left out, which lets every type checker accept the Python names
            as arguments. Implies `alias_config=False`
        alias_config: Whether classes with aliases set `validate_by_name` and
            `serialize_by_alias`; otherwise `base_class` decides
        formats: Whether string formats (`date-time`, `uuid`, `uri`, ...) become Python types
            instead of `str`
        line_length: The longest line to aim for

    Returns:
        The code, with warnings about what it doesn't express

    Raises:
        OxmodelError: If the source is neither an OpenAPI document with component schemas nor a
            JSON Schema, or a name is not valid
        OSError: If the source can't be read or the folder of `base` doesn't exist
    """
    name = None
    match source:
        case bytes():
            data = source
        case str():
            data = source.encode()
        case Mapping():
            data = json.dumps(source).encode()
        case _:
            path = Path(source)
            name = path.name
            data = path.read_bytes()
            base = path if base is None else base
    code, warnings, names = _generate(
        data,
        class_name=class_name,
        base_class=base_class,
        operations=operations,
        parameters=parameters,
        fetch=fetch,
        base=None if base is None else str(base),
        merge_classes=merge_classes,
        constant_defaults=constant_defaults,
        descriptions=descriptions,
        snake_case=snake_case,
        camel_aliases=camel_aliases,
        alias_config=alias_config,
        formats=formats,
        line_length=line_length,
        source_name=name,
    )
    return Generated(code, [Warning(*warning) for warning in warnings], dict(names))
