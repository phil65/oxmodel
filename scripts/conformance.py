"""Check that generated models agree with the schemas they come from.

For every named schema of an OpenAPI document or a JSON Schema this makes random payloads, lets
`jsonschema` (which knows nothing of oxmodel) decide which are valid, and compares:

- a valid payload must be accepted by the generated model ("rejected" if not),
- and come back unchanged from `model_dump_json` ("changed" if not),
- a payload with one mistake in it should be refused ("loose" if not; reported, not an error,
  as oxmodel documents what it doesn't check).

    uv run --project crates/oxmodel-py python scripts/conformance.py openapi.yaml --seconds 40

With `--validators`, payloads are also broken in ways that matter for the keywords this option
enforces. What is accepted then, though such a keyword doesn't hold and there is no warning about
it, is "silent", which is an error too.
"""

from __future__ import annotations

import argparse
import copy
import json
import random
import re
import sys
import time
import warnings
from collections import Counter
from itertools import pairwise
from pathlib import Path
from types import ModuleType
from typing import TYPE_CHECKING, Any
from urllib.parse import quote, unquote

import jsonschema
import oxmodel
import yaml
from pydantic import TypeAdapter, ValidationError
from referencing import Registry, Resource
from referencing.exceptions import Unresolvable
from referencing.jsonschema import specification_with

if TYPE_CHECKING:
    from collections.abc import Callable, Iterable

TEXTS = {
    "date-time": ["2024-02-03T04:05:06Z", "2020-12-31T23:59:59+02:00"],
    "date": ["2024-02-03"],
    "time": ["04:05:06"],
    "duration": ["P1DT2H", "P1M", "P365D"],
    "uuid": ["7d444840-9dc0-11d1-b245-5ffdce74fad2"],
    "uri": ["https://example.com/a?b=c"],
    "url": ["https://example.com/a"],
    "ipv4": ["192.168.0.1"],
    "ipv6": ["::1"],
    "byte": ["aGVsbG8="],
    "decimal": ["12.5"],
}
# These come back in another spelling.
FORMATS = {"date-time", "time", "uri", "url", "decimal", "ipv6", "byte"}


def formats() -> jsonschema.FormatChecker:
    """Make the referee accept only the known texts for the formats that become types."""
    checker = jsonschema.FormatChecker(formats=())
    for name, texts in TEXTS.items():

        def known(value: object, texts: list[str] = texts) -> bool:
            return not isinstance(value, str) or value in texts

        checker.checks(name)(known)
    return checker


def modern(schema: Any) -> Any:
    """Rewrite the OpenAPI 3.0 dialect to JSON Schema 2020-12."""
    if isinstance(schema, list):
        return [modern(item) for item in schema]
    if not isinstance(schema, dict):
        return schema
    if "$ref" in schema and isinstance(schema["$ref"], str):
        ref = {"$ref": schema["$ref"]}
        return {"anyOf": [ref, {"type": "null"}]} if schema.get("nullable") is True else ref
    out = {}
    for key, value in schema.items():
        if key in {"properties", "patternProperties", "$defs"} and isinstance(value, dict):
            out[key] = {name: modern(item) for name, item in value.items()}
        elif key in {"example", "examples", "default", "enum", "const", "required"}:
            out[key] = value
        else:
            out[key] = modern(value)
    for bound, exclusive in (("minimum", "exclusiveMinimum"), ("maximum", "exclusiveMaximum")):
        if isinstance(out.get(exclusive), bool) and out.pop(exclusive) and bound in out:
            out[exclusive] = out.pop(bound)
    if out.pop("nullable", False) is True:
        return {"anyOf": [out, {"type": "null"}]}
    return out


class Maker:
    """Makes payloads from schemas; not all are valid, the referee sorts them out."""

    def __init__(
        self,
        document: dict[str, Any],
        rng: random.Random,
        accepts: Callable[[Any, Any], bool] | None = None,
    ) -> None:
        self.document = document
        self.rng = rng
        self.accepts = accepts

    def resolve(self, ref: str) -> Any:
        node: Any = self.document
        for token in unquote(ref).removeprefix("#").split("/")[1:]:
            token = token.replace("~1", "/").replace("~0", "~")  # noqa: PLW2901
            while isinstance(node, dict) and token not in node and "$ref" in node:
                node = self.resolve(node["$ref"])
            node = node[int(token)] if isinstance(node, list) else node[token]
        return node

    def flatten(
        self, schema: dict[str, Any], depth: int = 0, chosen: list[Any] | None = None
    ) -> dict[str, Any]:
        """Combine references, `allOf` and one member of each union into one schema.

        With a list for them, several members of an `anyOf`.
        """
        if depth > 12:
            return {}
        out = {k: v for k, v in schema.items() if k not in {"$ref", "allOf", "anyOf", "oneOf"}}
        parts = [self.resolve(schema["$ref"])] if "$ref" in schema else []
        parts += schema.get("allOf", [])
        if chosen is not None and len(members := schema.get("anyOf") or []) > 1:
            several = self.rng.sample(members, self.rng.randint(2, min(3, len(members))))
            chosen += several
            parts += several
        elif schema.get("anyOf"):
            parts.append(self.rng.choice(schema["anyOf"]))
        if schema.get("oneOf"):
            parts.append(self.rng.choice(schema["oneOf"]))
        for part in parts:
            if not isinstance(part, dict):
                continue
            for key, value in self.flatten(part, depth + 1, chosen).items():
                match key, out.get(key):
                    case "properties", dict() as known:
                        both = {k: {"allOf": [known[k], value[k]]} for k in known.keys() & value}
                        out[key] = known | value | both
                    case "required", list() as known:
                        out[key] = [*known, *value]
                    case "enum", list() as known:
                        out[key] = [v for v in known if v in value]
                    case _:
                        out[key] = value
        return out

    def make(self, schema: Any, depth: int = 0) -> Any:
        rng = self.rng
        if not isinstance(schema, dict):
            return rng.choice([1, "x"])
        if self.accepts and rng.random() < 0.3:
            chosen: list[Any] = []
            flat = self.flatten(schema, chosen=chosen)
            if chosen:
                value = self.fill(flat, depth)
                # Else, properties of a member it doesn't match may get lost.
                if all(self.accepts(member, value) for member in chosen):
                    return value
        return self.fill(self.flatten(schema), depth)

    def fill(self, schema: dict[str, Any], depth: int) -> Any:
        """Make a payload from a schema without references and unions."""
        rng = self.rng
        if "const" in schema:
            return schema["const"]
        if schema.get("enum"):
            return rng.choice(schema["enum"])
        kind = schema.get("type")
        if isinstance(kind, list):
            kind = rng.choice(kind)
        if kind is None:
            kind = next((k for k, v in KINDS.items() if v & schema.keys()), None)
        match kind:
            case "null":
                return None
            case "boolean":
                return rng.random() < 0.5
            case "integer" | "number":
                return self.number(schema, integer=kind == "integer")
            case "string":
                return self.text(schema)
            case "array":
                low = schema.get("minItems", 0)
                high = min(schema.get("maxItems", low + 2), low + 2)
                count = rng.randint(low, max(low, high)) if depth < 7 else low
                items = schema.get("items", {})
                first = schema.get("prefixItems", [])
                if isinstance(items, list):  # until draft 2019-09
                    first, items = items, schema.get("additionalItems", {})
                prefix = [self.make(item, depth + 1) for item in first]
                rest = range(len(prefix), count)
                return prefix + [self.make(items, depth + 1) for _ in rest]
            case "object":
                return self.object(schema, depth)
            case _:
                return rng.choice(["x", 1, True, {"any": [1]}])

    def object(self, schema: dict[str, Any], depth: int) -> dict[str, Any]:
        required = set(schema.get("required", []))
        chance = max(0.0, 0.6 - depth * 0.12)
        out = {
            name: self.make(item, depth + 1)
            for name, item in schema.get("properties", {}).items()
            if name in required or self.rng.random() < chance
        }
        extra = schema.get("additionalProperties")
        if isinstance(extra, dict) and self.rng.random() < 0.7:
            out["extra key"] = self.make(extra, depth + 1)
        elif extra is True:
            out["extra key"] = {"any": 1}
        return out

    def number(self, schema: dict[str, Any], *, integer: bool) -> float:
        low = schema.get("minimum", schema.get("exclusiveMinimum"))
        high = schema.get("maximum", schema.get("exclusiveMaximum"))
        low = low if low is not None else (min(0, high) if high is not None else 0)
        high = high if high is not None else low + 100
        if integer:
            return self.rng.choice([int(low), int(high), int((low + high) // 2)])
        return self.rng.choice([low, high, (low + high) / 2])

    def text(self, schema: dict[str, Any]) -> str:
        if schema.get("format") in TEXTS:
            return self.rng.choice(TEXTS[schema["format"]])
        if "pattern" in schema:
            pattern = schema["pattern"]
            samples = ["", "a", "abc", "A1", "123", "2024-01-01", "0" * 40, "a" * 64, "a/b", "en"]
            samples += ["#ff00aa", "ff00aa", "0.5", "1.2.3", "+15551234", "https://a.example/b"]
            return next((s for s in samples if re.search(pattern, s)), "x")
        low = schema.get("minLength", 0)
        text = self.rng.choice(["", "text", 'ünï "q"', "12"])
        return text.ljust(low, "x")[: schema.get("maxLength", 10**6)]


KINDS = {
    "object": {"properties", "additionalProperties"},
    "array": {"items", "prefixItems"},
}


def places(value: Any, path: tuple[Any, ...] = ()) -> list[tuple[Any, ...]]:
    items = value.items() if isinstance(value, dict) else enumerate(value)
    out = [path] if path else []
    for key, item in items:
        if isinstance(item, dict | list):
            out += places(item, (*path, key))
        else:
            out.append((*path, key))
    return out


# What `--validators` enforces, apart from constraints without a type.
ENFORCED = {"uniqueItems", "minProperties", "maxProperties", "patternProperties", "propertyNames"}
ENFORCED |= {"dependentRequired", "dependentSchemas", "dependencies", "contains", "not", "if"}
BOUNDS = {"minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "multipleOf", "pattern"}
BOUNDS |= {"minLength", "maxLength", "minItems", "maxItems", "required"}


OBJECT = ("properties", "additionalProperties", "items", "$ref")


def unenforced(errors: Iterable[jsonschema.ValidationError]) -> set[str]:
    """Return the keywords of `--validators` that a payload doesn't match."""
    found = set()
    for error in errors:
        keyword = str(error.validator)
        # In `properties`, these are names.
        path = ["", *map(str, error.absolute_schema_path)]
        pairs = pairwise(path)
        found |= {key for outer, key in pairs if outer != "properties"} & ENFORCED
        untyped = isinstance(error.schema, dict) and not error.schema.keys() & {"type", *OBJECT}
        several = keyword == "oneOf" and not error.context
        listed = keyword in {"enum", "const"} and isinstance(error.instance, dict | list | float)
        if several or listed or (keyword in BOUNDS and untyped):
            found.add(keyword)
    return found


def bend(value: Any, other: Any, rng: random.Random) -> Any:
    """Change the shape of a payload somewhere; `other` is another one for the same schema."""
    if isinstance(value, dict | list) and value and rng.random() < 0.6:
        value = copy.copy(value)
        key = rng.choice(list(value) if isinstance(value, dict) else range(len(value)))
        inner = other[key] if isinstance(other, dict) and key in other else None
        value[key] = bend(value[key], inner, rng)
        return value
    match value:
        case list():
            twice = [*value, *value[:1]]
            return rng.choice([twice, value[1:], [], [*value, None]])
        case dict():
            fewer = dict(rng.sample(sorted(value.items()), rng.randint(0, len(value))))
            more = value | {rng.choice(["x", "extra key", "a-b", "1", ""]): rng.choice([1, "x"])}
            both = value | other if isinstance(other, dict) else value
            return rng.choice([fewer, more, both, both])
        case bool():
            return rng.choice([int(value), not value])
        case int() | float():
            return rng.choice([0, -1, value + 0.5, 10**9, value == 1])
        case str():
            return rng.choice(["", "x" * 300, value + "!", value.upper()])
    return rng.choice([0, "", [], {}])


def spoil(value: Any, rng: random.Random) -> tuple[str, tuple[Any, ...], Any] | None:
    """Make one mistake somewhere in a payload."""
    options = places(value) if isinstance(value, dict | list) else []
    if not options:
        return None
    path = rng.choice(options)
    value = copy.deepcopy(value)
    node = value
    for key in path[:-1]:
        node = node[key]
    kind = rng.choice(["remove", "type", "null", "value"])
    match kind:
        case "remove":
            if not isinstance(node, dict):
                return None
            del node[path[-1]]
        case "type":
            node[path[-1]] = [["?"]] if isinstance(node[path[-1]], dict) else {"?": []}
        case "null":
            node[path[-1]] = None
        case _:
            if not isinstance(node[path[-1]], str):
                return None
            node[path[-1]] = "\N{SNOWMAN} no such value"
    return kind, path, value


def same(before: Any, after: Any, ignored: list[str], path: str = "") -> str | None:
    """Return the path of the first difference, if any."""
    match before, after:
        case dict(), dict():
            for key, item in before.items():
                if key not in after:
                    if key == "extra key":
                        continue
                    return f"{path}.{key} is missing"
                if problem := same(item, after[key], ignored, f"{path}.{key}"):
                    return problem
            added = after.keys() - before.keys()
            return f"{path}.{added.pop()} was added" if added else None
        case list(), list() if len(before) == len(after):
            pairs = enumerate(zip(before, after, strict=True))
            return next(
                (p for i, (a, b) in pairs if (p := same(a, b, ignored, f"{path}[{i}]"))), None
            )
        case str(), str() if before in ignored:
            return None
        case _:
            equal = before == after and isinstance(before, bool) == isinstance(after, bool)
            return None if equal else f"{path}: {before!r} became {after!r}"


def load(path: Path) -> dict[str, Any]:
    text = path.read_text(encoding="utf-8")
    # Python's `re` doesn't know these; what the referee gets is a subset of them.
    text = re.sub(r"\\{1,2}p\{\w+\}", "a-zA-Z", text)
    if text.lstrip().startswith("{"):
        return json.loads(text)
    return yaml.load(text, Loader=getattr(yaml, "CSafeLoader", yaml.SafeLoader))


def bundle(path: Path) -> dict[str, Any]:
    """Load a document with the files it refers to, which are put into `x-files`."""
    folder = path.resolve().parent
    files: dict[str, Any] = {}

    def local(value: Any, at: Path) -> Any:
        if isinstance(value, list):
            return [local(item, at) for item in value]
        if not isinstance(value, dict):
            return value
        value = {key: local(item, at) for key, item in value.items()}
        match value:
            case {"$ref": str(ref)} if at != path or not ref.startswith("#"):
                name, _, pointer = ref.partition("#")
                target = (at.parent / unquote(name)).resolve() if name else at
                if target != path.resolve():
                    value["$ref"] = f"#/x-files/{quote(add(target), safe='~')}{pointer}"
                else:
                    value["$ref"] = f"#{pointer}"
        return value

    def add(target: Path) -> str:
        name = target.relative_to(folder, walk_up=True).as_posix()
        if name not in files:
            files[name] = None
            files[name] = local(load(target), target)
        return name.replace("~", "~0").replace("/", "~1")

    document = local(load(path), path)
    return {**document, "x-files": files} if files else document


def pointer_of(name: str) -> str:
    """Return the pointer in a bundle for a name of `Generated.names`."""
    file, mark, pointer = name.partition("#")
    if not file:
        return name
    file = file.replace("~", "~0").replace("/", "~1") if mark else name.replace("/", "~1")
    return f"#/x-files/{quote(file, safe='~')}{pointer}"


def parameters(document: dict[str, Any], pointer: str) -> dict[str, Any]:
    """Make the object schema for the parameters of an operation in one place, or for headers."""
    resolve = Maker(document, random.Random()).resolve
    operation, _, place = pointer.rpartition("/parameters/")
    found = {}
    if pointer.endswith("/headers"):
        operation, place = pointer, "headers"
        for name, header in resolve(pointer).items():
            while "$ref" in header:
                header = resolve(header["$ref"])  # noqa: PLW2901
            if "swagger" in document or name.lower() != "content-type":
                found[name] = header
    path = operation.rpartition("/")[0].removesuffix("/additionalOperations")
    for holder in (path, operation) if place != "headers" else ():
        try:
            listed = resolve(f"{holder}/parameters")
        except KeyError:
            continue
        for parameter in listed:
            while "$ref" in parameter:
                parameter = resolve(parameter["$ref"])  # noqa: PLW2901
            if parameter["in"] == place:
                found[parameter["name"]] = parameter
    if place == "querystring":
        (parameter,) = found.values()
        return next(iter(parameter["content"].values()))["schema"]
    ignored = {"accept", "authorization", "content-type"} if "openapi" in document else set()
    if place == "header":
        found = {name: p for name, p in found.items() if name.lower() not in ignored}

    def schema(parameter: dict[str, Any]) -> Any:
        for media in (parameter, *parameter.get("content", {}).values()):
            if "schema" in media:
                return media["schema"]
        extra = {"format": "binary", "type": "string"} if parameter.get("type") == "file" else {}
        own = {k: v for k, v in parameter.items() if k not in {"name", "in", "required"}}
        return own | extra if "swagger" in document else {}

    return {
        "type": "object",
        "properties": {name: schema(parameter) for name, parameter in found.items()},
        "required": [name for name, p in found.items() if p.get("required") or place == "path"],
    }


def nesting(value: Any) -> int:
    items = value.values() if isinstance(value, dict) else value
    return 1 + max(map(nesting, items), default=0) if isinstance(value, dict | list) else 0


def is_json_schema(document: dict[str, Any]) -> bool:
    return not document.keys() & {"openapi", "swagger"}


def schema_validator(document: dict[str, Any], pointer: str, checker: Any) -> Any:
    """Make a validator for a place in a JSON Schema, in the draft it is written in."""
    draft = jsonschema.validators.validator_for(document, jsonschema.Draft202012Validator)
    uri = document.get("$schema", "https://json-schema.org/draft/2020-12/schema")
    resource = Resource(document, specification_with(uri))
    registry = Registry().with_resource("urn:document", resource)
    return draft({"$ref": f"urn:document{pointer}"}, registry=registry, format_checker=checker)


class Structs:
    """What of a `TypeAdapter` is needed here, for a type of msgspec."""

    def __init__(self, ty: Any) -> None:
        import msgspec

        self.json = msgspec.json
        self.decoder = msgspec.json.Decoder(ty)
        self.payload: Any = None

    def validate_json(self, text: str) -> Any:
        # `1.0` is an integer for JSON Schema, but not always for msgspec.
        self.payload = json.loads(
            text, parse_float=lambda n: int(f) if (f := float(n)).is_integer() else f
        )
        # Its `ValidationError` is a `ValueError`, too.
        return self.decoder.decode(json.dumps(self.payload))

    def dump_json(self, model: Any, *, exclude_unset: bool) -> bytes:
        back = json.loads(self.json.encode(model))
        return json.dumps(only(back, self.payload) if exclude_unset else back).encode()


def only(value: Any, wanted: Any) -> Any:
    """Leave out the defaults that were not in the payload."""
    match value, wanted:
        case dict(), dict():
            return {k: only(v, wanted[k]) for k, v in value.items() if k in wanted}
        case list(), list():
            rest = value[len(wanted) :]
            return [only(a, b) for a, b in zip(value, wanted, strict=False)] + rest
    return value


def check(
    path: Path, seconds: float, seed: int, limit: int, levels: int = 99, **options: Any
) -> int:
    target = options.get("output_format", "pydantic")
    document = bundle(path)
    generated = oxmodel.generate(path, **options)
    module = ModuleType("generated_models")
    sys.modules[module.__name__] = module
    exec(compile(generated.code, f"<models of {path.name}>", "exec"), module.__dict__)

    root = document.get("components") or {}
    prefix = "components/schemas" if root else "definitions"
    plain = is_json_schema(document)
    pointers: dict[str, str] = {}
    if plain:
        schemas = {}
        for key in ("definitions", "$defs"):
            schemas |= document.get(key, {})
            tokens = {n: n.replace("~", "~0").replace("/", "~1") for n in document.get(key, {})}
            pointers |= {n: f"#/{key}/{quote(token)}" for n, token in tokens.items()}
        if "#" in generated.names:
            schemas["#"], pointers["#"] = document, "#"
    else:
        schemas = root.get("schemas") or document.get("definitions", {})
    old = not plain and str(document.get("openapi", "2")).startswith(("2", "3.0"))
    # The schemas of operations and of other files have their pointer as name.
    places = [name for name in generated.names if name not in schemas]
    whole = Maker(document, random.Random())
    for name in places:
        pointer = pointer_of(name)
        inside = r"(parameters/[a-zA-Z]+|responses/[^/]+/headers)"
        of_operation = re.search(rf"^#/(?!components/).*/{inside}$", pointer)
        found = parameters(document, pointer) if of_operation else whole.resolve(pointer)
        schemas = {**schemas, name: found}
    pointers |= {name: pointer_of(name) for name in places}
    changed = {name: modern(schema) if old else schema for name, schema in schemas.items()}
    checker = formats()
    components = {name: schema for name, schema in changed.items() if name not in places}
    referee = {"components": {"schemas": components}} if root else {"definitions": components}
    files = document.get("x-files", {})
    referee["x-files"] = modern(files) if old else files
    rng = random.Random(seed)
    members: dict[int, Any] = {}

    def accepts(member: Any, value: Any) -> bool:
        if id(member) not in members:
            around = {k: v for k, v in document.items() if k in {"$schema", "definitions", "$defs"}}
            schema = {"allOf": [member], **(around if plain else referee)}
            draft = jsonschema.validators.validator_for(schema, jsonschema.Draft202012Validator)
            members[id(member)] = draft(schema, format_checker=checker)
        try:
            return members[id(member)].is_valid(value)
        except Unresolvable:  # a reference to another place in a JSON Schema
            return False

    maker = Maker(document if plain else referee, rng, accepts)
    formatted = [text for name in FORMATS for text in TEXTS.get(name, [])]

    counts: Counter[str] = Counter()
    kinds = ("rejected", "changed", "silent", "ignored", "loose", "broken")
    problems: dict[str, list[str]] = {kind: [] for kind in kinds}
    warned = " ".join(warning.message for warning in generated.warnings)
    covered = set()
    names = list(schemas)
    rng.shuffle(names)
    validators: dict[str, tuple[Any, TypeAdapter[Any]]] = {}
    start = time.monotonic()
    rounds = 0
    while time.monotonic() - start < seconds:
        rounds += 1
        for name in names:
            if time.monotonic() - start > seconds:
                break
            if name not in validators:
                pointer = name.replace("~", "~0").replace("/", "~1")
                own = changed[name] if name in places else {"$ref": f"#/{prefix}/{pointer}"}
                schema = {"allOf": [own], **referee}
                try:
                    ty = getattr(module, generated.names[name])
                    adapter: Any = Structs(ty) if target == "msgspec" else TypeAdapter(ty)
                except Exception as error:  # noqa: BLE001
                    problems["broken"].append(f"{name}: {error}")
                    names = [n for n in names if n != name]
                    continue
                validators[name] = (
                    schema_validator(document, pointers[name], checker)
                    if plain
                    else jsonschema.Draft202012Validator(schema, format_checker=checker),
                    adapter,
                )
            validator, adapter = validators[name]
            payload = maker.make(changed[name])
            if payload is None and isinstance(getattr(module, generated.names[name]), type):
                continue  # a class is never None; the annotations that use it allow it
            if nesting(payload) > levels:
                continue
            if not validator.is_valid(payload):
                counts["unusable"] += 1
                continue
            covered.add(name)
            counts["valid"] += 1
            text = json.dumps(payload)
            try:
                model = adapter.validate_json(text)
            except ValueError as error:
                counts["rejected"] += 1
                first: Any = error
                if isinstance(error, ValidationError):
                    first = error.errors(include_url=False, include_context=False)[0]
                problems["rejected"].append(f"{name}: {first} in {text[:200]}")
                continue
            back = json.loads(adapter.dump_json(model, exclude_unset=True))
            if difference := same(payload, back, formatted):
                # If a check refuses the member of a union that has the property, it is an unknown
                # one for the member that is left, and these are ignored.
                ignored = difference.endswith(" is missing") and validator.is_valid(back)
                # Other classes don't keep additional properties, and msgspec warns about it.
                other = target != "pydantic" and difference.endswith(" is missing")
                loses = other or (ignored and options.get("validators"))
                kind = "ignored" if loses else "changed"
                counts[kind] += 1
                problems[kind].append(f"{name}{difference}")
            for _ in range(6 if options.get("validators") else 0):
                wrong = bend(payload, maker.make(changed[name]), rng)
                keywords = unenforced(validator.iter_errors(wrong))
                if keywords and nesting(wrong) <= levels:
                    counts["bent"] += 1
                    try:
                        adapter.validate_json(json.dumps(wrong))
                    except ValidationError:
                        continue
                    silent = {k for k in keywords if f"`{k}`" not in warned}
                    counts["bent, accepted with a warning"] += not silent
                    if silent:
                        counts["silent"] += 1
                        text = json.dumps(wrong)[:200]
                        problems["silent"].append(f"{name}: {sorted(silent)} in {text}")
            for _ in range(3):
                if not (spoiled := spoil(payload, rng)):
                    continue
                kind, where, wrong = spoiled
                if validator.is_valid(wrong):
                    continue
                counts["invalid"] += 1
                try:
                    adapter.validate_json(json.dumps(wrong))
                except ValueError:
                    continue
                counts[f"loose: {kind}"] += 1
                problems["loose"].append(f"{name}: {kind} at {where}")

    print(f"{path.name}: {len(covered)} of {len(schemas)} schemas covered in {rounds} rounds")
    print("  ", dict(sorted(counts.items())))
    for kind, lines in problems.items():
        for line in list(dict.fromkeys(lines))[:limit]:
            print(f"   {kind}: {line[:500]}")
    return sum(counts[kind] for kind in ("rejected", "changed", "silent")) + len(problems["broken"])


def main() -> None:
    parser = argparse.ArgumentParser(description="Check generated models against their schemas")
    parser.add_argument("document", type=Path)
    parser.add_argument("--seconds", type=float, default=40)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--show", type=int, default=12, help="examples per kind of problem")
    parser.add_argument("--snake-case", action="store_true")
    parser.add_argument("--operations", action="store_true")
    parser.add_argument("--parameters", action="store_true")
    parser.add_argument("--response-headers", action="store_true")
    parser.add_argument(
        "--output-format", choices=["pydantic", "typed-dict", "msgspec"], default="pydantic"
    )
    parser.add_argument("--merge-classes", action="store_true")
    parser.add_argument("--validators", action="store_true")
    parser.add_argument("--enum-classes", action="store_true")
    parser.add_argument("--schema-extras", action="store_true")
    parser.add_argument(
        "--levels", type=int, default=99, help="skip deeper payloads (jsonschema can be slow)"
    )
    args = parser.parse_args()
    warnings.simplefilter("ignore")
    options = {
        key: getattr(args, key) for key in ("levels", "snake_case", "operations", "parameters")
    }
    options["response_headers"] = args.response_headers
    options["output_format"] = args.output_format
    options["merge_classes"] = args.merge_classes
    options["validators"] = args.validators
    options["enum_classes"] = args.enum_classes
    options["schema_extras"] = args.schema_extras
    bad = check(args.document, args.seconds, args.seed, args.show, **options)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
