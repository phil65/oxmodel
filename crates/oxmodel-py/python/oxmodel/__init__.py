"""Generate Pydantic v2 models from OpenAPI documents and JSON Schemas."""

from __future__ import annotations

import datetime as dt
import itertools
import json
import sys
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field, replace
from pathlib import Path
from types import ModuleType
from typing import TYPE_CHECKING, Any, Literal, TypeAliasType, overload

from oxmodel._oxmodel import OxmodelError, __version__
from oxmodel._oxmodel import generate as _generate

if TYPE_CHECKING:
    import os

    from pydantic import BaseModel

type Source = str | bytes | os.PathLike[str] | Mapping[str, Any] | list[Any]
type InputFormat = Literal["schema", "avro", "graphql", "protobuf", "example"]
type OutputFormat = Literal["pydantic", "typed-dict", "dataclass", "msgspec"]

__all__ = [
    "Generated",
    "InputFormat",
    "OutputFormat",
    "OxmodelError",
    "Warning",
    "__version__",
    "generate",
    "load",
]

# No schema gets a name with an underscore in front.
_BASE_MODULE, _BASE = "oxmodel_given", "_OxmodelBase"

_loaded = itertools.count(1)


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
    """The class or type alias of each named schema, but for those with one of the `types`; a JSON
    Schema itself has the name `#`, schemas of operations have their JSON pointer, parameters that
    of the operation and their place (`#/paths/~1pets/get/parameters/query`), response headers
    theirs (`#/paths/~1pets/get/responses/200/headers`), and schemas of other documents the
    reference that leads to them (`common.yaml#/$defs/Money`)."""
    types: str | None = None
    """The source of the module `types_module`, if there is one."""
    output_format: OutputFormat = "pydantic"
    """What the classes are."""

    def load(self) -> dict[str, Any]:
        """Run the code and return the classes and type aliases by schema name, as in `names`.

        Pydantic has to be installed, or msgspec for its classes. They are in no module that can be
        imported, so they can't be pickled.
        """
        if self.types is not None:
            msg = "models with a `types_module` are in two modules: import them instead"
            raise ValueError(msg)
        return self._run({})

    def _run(self, given: dict[str, Any]) -> dict[str, Any]:
        """Run the code; `given` are names it has without importing them."""
        module = ModuleType(f"oxmodel.loaded{next(_loaded)}")
        namespace: dict[str, Any] = module.__dict__
        namespace.update(given)
        # Pydantic looks for names in the module of a class, and then in the builtins: without a
        # module, a class `Warning` would be the wrong one.
        sys.modules[module.__name__] = module
        done = False
        try:
            exec(compile(self.code, "<oxmodel>", "exec"), namespace)
            done = True
        finally:
            # Others than Pydantic look for names there when a class is used.
            if self.output_format == "pydantic" or not done:
                del sys.modules[module.__name__]
        if self.output_format != "pydantic":
            return {schema: namespace[name] for schema, name in self.names.items()}
        from pydantic import BaseModel

        # Those in circles still wait for the names that came later.
        for value in list(namespace.values()):
            if (
                isinstance(value, type)
                and issubclass(value, BaseModel)
                and value.__module__ == namespace["__name__"]
            ):
                value.model_rebuild(_types_namespace=namespace)
        return {schema: namespace[name] for schema, name in self.names.items()}


def _to_json(source: Mapping[str, Any] | list[Any]) -> bytes:
    def text(value: object) -> str:
        # YAML readers make these from unquoted dates.
        if isinstance(value, dt.date | dt.time):
            return value.isoformat()
        msg = f"a value of type {type(value).__name__!r} is not JSON"
        raise TypeError(msg)

    try:
        return json.dumps(source, default=text).encode()
    except (TypeError, ValueError, RecursionError) as error:
        msg = f"invalid document: {error}"
        raise OxmodelError(msg) from error


def generate(
    source: Source,
    *,
    input_format: InputFormat | None = None,
    output_format: OutputFormat = "pydantic",
    class_name: str | None = None,
    base_class: str | None = None,
    operations: bool = False,
    parameters: bool = False,
    response_headers: bool = False,
    fetch: bool = False,
    headers: Mapping[str, str] | None = None,
    base: str | os.PathLike[str] | None = None,
    merge_classes: bool = False,
    enum_classes: bool = False,
    names: Mapping[str, str] | None = None,
    types: Mapping[str, str] | None = None,
    format_types: Mapping[str, str] | None = None,
    only: Iterable[str] = (),
    only_paths: Iterable[str] = (),
    constant_defaults: bool = False,
    descriptions: bool = True,
    schema_extras: bool = False,
    snake_case: bool = False,
    camel_aliases: bool = False,
    alias_config: bool = True,
    formats: bool = True,
    validators: bool = False,
    line_length: int = 88,
    types_module: str | None = None,
) -> Generated:
    """Generate a Python module from an OpenAPI document, a JSON Schema or another format.

    Args:
        source: The document: a path object, JSON or YAML text, or the parsed document. A `str`
            is always the text, never a path.
        input_format: What the source is written in: `schema` (OpenAPI or JSON Schema), `avro`,
            `graphql`, `protobuf`, or `example` for data to make models for. By default, the
            extension of a path object says so (`.avsc`, `.graphql`, `.gql`, `.graphqls`,
            `.proto`), and everything else is a `schema`
        output_format: What to generate: models of `pydantic`, `typed-dict`s and `dataclass`es of
            the standard library, or `Struct`s of `msgspec`. `base_class`, `validators`,
            `schema_extras` and `types_module` are only for `pydantic`
        class_name: Name for a JSON Schema itself (not its `$defs`), instead of its title or the
            name of its file
        base_class: Dotted path of a class to derive the models from, instead of
            `pydantic.BaseModel`
        operations: Whether to generate the schemas written inline in request bodies and
            responses too
        parameters: Whether to generate a class for the query, path, header and cookie parameters
            of each operation
        response_headers: Whether to generate a class for the headers of each response
        fetch: Whether to fetch the URLs that the document or its files refer to
        headers: HTTP headers for fetching, such as `Authorization`. They are only sent to the
            scheme, host and port of `base`, which has to be a URL then
        base: File, folder or URL that references to other documents are relative to. Without
            it, a path object as `source` can refer to files, and text or a parsed document
            can't
        merge_classes: Whether inline objects that are the same share a class
        enum_classes: Whether enums with several values are `StrEnum`, `IntEnum` and `Enum`
            classes instead of `Literal`s
        names: Names for the classes of schemas, by the keys of `Generated.names`:
            `{"simple-user": "User"}`
        types: Dotted paths of types to import instead of generating a schema, or for one of its
            properties, by the same keys: `{"Money": "shop.Money", "Pet.tag": "shop.Tag"}`
        format_types: Dotted paths of types to import for string and number formats:
            `{"date-time": "datetime.datetime"}`
        only: Keys of `Generated.names`: only these schemas are generated, and those they use
        only_paths: Paths whose operations, parameters and response headers (as far as these are
            wanted) are generated, with all they use, and no others. `*` stands for any text
        constant_defaults: Whether required constants have their value as default, so that code
            doesn't have to pass them
        descriptions: Whether to write docstrings and field descriptions
        schema_extras: Whether to write titles, examples, `readOnly`, `writeOnly` and `x-`
            extensions as arguments of `Field` and `ConfigDict`, for the JSON Schema that Pydantic
            makes
        snake_case: Whether to name all fields in `snake_case`, with the original name as alias
        camel_aliases: Whether `base_class` has `alias_generator=to_camel` in its config: aliases
            that come from it are left out, which lets every type checker accept the Python names
            as arguments. Implies `alias_config=False`
        alias_config: Whether classes with aliases set `validate_by_name` and
            `serialize_by_alias`; otherwise `base_class` decides
        formats: Whether string formats (`date-time`, `uuid`, `uri`, ...) become Python types
            instead of `str`
        validators: Whether to enforce keywords that types can't express (`uniqueItems`, `not`,
            `if`, ...) with validators, instead of a warning
        line_length: The longest line to aim for
        types_module: Dotted path of a second module for the types that need no class (`Literal`s,
            constrained strings, ...): it can be imported without the models. Its source is
            `Generated.types`

    Returns:
        The code, with warnings about what it doesn't express

    Raises:
        OxmodelError: If the source is neither an OpenAPI document with component schemas nor a
            JSON Schema, has values JSON doesn't have, or a name, a key, a path or the path of a
            type is not valid
        OSError: If the source can't be read or the folder of `base` doesn't exist
    """
    name = None
    match source:
        case bytes():
            data = source
        case str():
            data = source.encode()
        case Mapping() | list():
            data = _to_json(source)
        case _:
            path = Path(source)
            name = path.name
            data = path.read_bytes()
            base = path if base is None else base
    code, warnings, found, types_code = _generate(
        data,
        input_format=input_format,
        output_format=output_format,
        class_name=class_name,
        base_class=base_class,
        operations=operations,
        parameters=parameters,
        response_headers=response_headers,
        fetch=fetch,
        headers=list((headers or {}).items()),
        base=None if base is None else str(base),
        merge_classes=merge_classes,
        enum_classes=enum_classes,
        names=list((names or {}).items()),
        types=list((types or {}).items()),
        format_types=list((format_types or {}).items()),
        only=list(only),
        only_paths=list(only_paths),
        constant_defaults=constant_defaults,
        descriptions=descriptions,
        schema_extras=schema_extras,
        snake_case=snake_case,
        camel_aliases=camel_aliases,
        alias_config=alias_config,
        formats=formats,
        validators=validators,
        line_length=line_length,
        types_module=types_module,
        source_name=name,
    )
    problems = [Warning(*warning) for warning in warnings]
    return Generated(code, problems, dict(found), types_code, output_format)


@overload
def load(
    source: Source,
    *,
    class_name: str | None = None,
    fetch: bool = False,
    headers: Mapping[str, str] | None = None,
    base: str | os.PathLike[str] | None = None,
    snake_case: bool = False,
    formats: bool = True,
    validators: bool = False,
) -> type[BaseModel]: ...


@overload
def load[T: BaseModel](
    source: Source,
    *,
    base_class: type[T],
    class_name: str | None = None,
    fetch: bool = False,
    headers: Mapping[str, str] | None = None,
    base: str | os.PathLike[str] | None = None,
    snake_case: bool = False,
    formats: bool = True,
    validators: bool = False,
) -> type[T]: ...


def load(
    source: Source,
    *,
    base_class: type[BaseModel] | None = None,
    class_name: str | None = None,
    fetch: bool = False,
    headers: Mapping[str, str] | None = None,
    base: str | os.PathLike[str] | None = None,
    snake_case: bool = False,
    formats: bool = True,
    validators: bool = False,
) -> type[BaseModel]:
    """The Pydantic model of a JSON Schema, at runtime.

    Pydantic has to be installed. For other types than objects, for OpenAPI documents or for the
    other options, use `generate(...).load()`.

    Args:
        source: The schema, as for `generate`
        base_class: Class to derive the models from, instead of `pydantic.BaseModel`
        class_name: Name of the class, instead of the title of the schema
        fetch: Whether to fetch the URLs that the schema refers to
        headers: HTTP headers for fetching, only sent to the scheme, host and port of `base`
        base: File, folder or URL that references to other documents are relative to
        snake_case: Whether to name all fields in `snake_case`, with the original name as alias
        formats: Whether string formats become Python types instead of `str`
        validators: Whether to enforce keywords that types can't express

    Raises:
        OxmodelError: If the source is no JSON Schema, or not one of an object with properties
        OSError: If the source can't be read or the folder of `base` doesn't exist
    """
    generated = generate(
        source,
        class_name=class_name,
        base_class=None if base_class is None else f"{_BASE_MODULE}.{_BASE}",
        fetch=fetch,
        headers=headers,
        base=base,
        snake_case=snake_case,
        formats=formats,
        validators=validators,
    )
    # The class may be local to a function: it is handed over, not imported.
    code = generated.code.replace(f"from {_BASE_MODULE} import {_BASE}\n", "", 1)
    given = {} if base_class is None else {_BASE: base_class}
    model = replace(generated, code=code)._run(given).get("#")
    while isinstance(model, TypeAliasType):  # the schema is only a `$ref`
        model = model.__value__
    if isinstance(model, type) and hasattr(model, "model_fields"):
        return model
    msg = "not the JSON Schema of an object with properties, so there is no class: use `generate`"
    raise OxmodelError(msg)
