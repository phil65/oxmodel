"""Damage a document at random: the generator must not crash or hang, and its models must work.

uv run --project crates/oxmodel-py python scripts/fuzz.py openapi.yaml --seconds 30
"""

from __future__ import annotations

import argparse
import copy
import json
import random
import signal
import sys
import time
import warnings
from pathlib import Path
from types import ModuleType
from typing import Any, TypeAliasType, get_type_hints

import oxmodel

try:
    import msgspec
except ImportError:  # only for `--output-format msgspec`
    msgspec: Any = None
from conformance import load
from pydantic import TypeAdapter

KEYS = [
    "type",
    "allOf",
    "anyOf",
    "oneOf",
    "properties",
    "required",
    "items",
    "enum",
    "const",
    "default",
]
KEYS += [
    "additionalProperties",
    "$ref",
    "nullable",
    "format",
    "pattern",
    "minimum",
    "maxLength",
    "discriminator",
]
KEYS += ["$id", "$anchor", "$defs", "additionalItems", "unevaluatedProperties", "if", "not"]
KEYS += [
    "examples",
    "example",
    "x-extra",
    "prefixItems",
    "description",
    "title",
    "patternProperties",
    "deprecated",
    "multipleOf",
    "readOnly",
    "$dynamicRef",
    "$dynamicAnchor",
]
ODD: list[Any] = [
    None,
    True,
    False,
    0,
    -1,
    1e300,
    0.5,
    "",
    "object",
    "string",
    "null",
    "\n'\"\\",
    "é\u202e",
]
ODD += [
    [],
    {},
    [None],
    [1],
    ["object", "null"],
    {"type": "object"},
    {"": {}},
    [{}, {}],
    "import os",
    "class",
]
# Limits that make no sense, by type.
LIMITS: dict[str, list[dict[str, Any]]] = {
    "string": [{"pattern": "a{2,1}"}, {"pattern": "(?!a)[z-b]{0}"}, {"minLength": -1}],
    "array": [{"maxItems": -1}, {"minItems": 0.5}, {"minItems": 2, "maxItems": 1}],
    "object": [{"maxProperties": -1}, {"minProperties": "1"}],
}
LIMITS["number"] = LIMITS["integer"] = [{"multipleOf": n} for n in (0, 0.0, -1, 1e-320, 1.5)]

DRAFTS = ["http://json-schema.org/draft-04/schema#", "http://json-schema.org/draft-07/schema#"]
DRAFTS += ["https://json-schema.org/draft/2020-12/schema"]


def nodes(value: Any) -> list[Any]:
    out = [value]
    for item in value.values() if isinstance(value, dict) else value:
        if isinstance(item, dict | list):
            out += nodes(item)
    return out


def damage(schemas: dict[str, Any], rng: random.Random, refs: list[str]) -> None:
    every = nodes(schemas)
    for _ in range(rng.randint(1, 8)):
        node = rng.choice(every)
        other: Any = rng.choice(
            [rng.choice(ODD), copy.copy(rng.choice(every)), {"$ref": rng.choice(refs)}]
        )
        if isinstance(node, dict) and node.get("type") in list(LIMITS) and rng.random() < 0.2:
            node.update(rng.choice(LIMITS[node["type"]]))
        elif isinstance(node, dict):
            keys = [*node, *rng.sample(KEYS, 3)]
            key = rng.choice(keys)
            if rng.random() < 0.2:
                node.pop(key, None)
            else:
                node[key] = [other, {"$ref": rng.choice(refs)}] if key.endswith("Of") else other
        else:
            node.insert(rng.randint(0, len(node)), other)


def pointers(schema: Any, path: str) -> list[str]:
    """List references to schemas inside of other schemas."""
    out = []
    if isinstance(schema, dict):
        for name, item in (schema.get("properties") or {}).items():
            token = name.replace("~", "~0").replace("/", "~1")
            inner = f"{path}/properties/{token}"
            out += [inner, *pointers(item, inner)]
        if isinstance(schema.get("items"), dict):
            out += [f"{path}/items", *pointers(schema["items"], f"{path}/items")]
    return out


def build(code: str, target: str) -> None:
    """Import a module and complete all its types."""
    module = ModuleType("fuzzed_models")
    sys.modules[module.__name__] = module
    exec(compile(code, "models.py", "exec"), module.__dict__)
    for value in list(vars(module).values()):
        own = (
            isinstance(value, TypeAliasType) or getattr(value, "__module__", "") == module.__name__
        )
        if target == "msgspec":
            if own or isinstance(value, TypeAliasType):
                msgspec.json.Decoder(value)
        elif target != "pydantic" and isinstance(value, type) and own:
            get_type_hints(value)
            TypeAdapter(value)
        elif isinstance(value, TypeAliasType):
            TypeAdapter(value)
        elif hasattr(value, "model_rebuild") and value.__module__ == module.__name__:
            value.model_rebuild()


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate models from damaged documents")
    parser.add_argument("document", type=Path)
    parser.add_argument("--seconds", type=float, default=30)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--validators", action="store_true")
    parser.add_argument("--output-format", default="pydantic")
    args = parser.parse_args()
    warnings.simplefilter("ignore")
    document = load(args.document)
    schemas = (document.get("components") or {}).get("schemas")
    if not schemas:  # refer to all of them in the same way
        kind = "definitions" if "definitions" in document else "$defs"
        text = json.dumps(document[kind])
        schemas = json.loads(text.replace(f"#/{kind}/", "#/components/schemas/"))
    rng = random.Random(args.seed)
    start = time.monotonic()
    runs = 0
    while time.monotonic() - start < args.seconds:
        names = rng.sample(list(schemas), min(len(schemas), rng.randint(1, 12)))
        some = copy.deepcopy({name: schemas[name] for name in names})
        refs = [f"#/components/schemas/{name}" for name in names]
        refs += [f"#/components/schemas/{names[0]}/properties", "#", "x.json", "#/components"]
        for name in names:
            refs += pointers(some[name], f"#/components/schemas/{name}")[:20]
        damage(some, rng, refs)
        version = rng.choice(["3.0.0", "3.1.0", *DRAFTS])
        try:
            if version in DRAFTS:
                own = some[names[0]] if isinstance(some.get(names[0]), dict) else {}
                text = json.dumps({**own, "$schema": version, "$defs": some}, default=str)
                text = text.replace("#/components/schemas", "#/$defs")
            else:
                damaged = {"openapi": version, "components": {"schemas": some}}
                text = json.dumps(damaged, default=str)  # YAML has dates
        except ValueError:
            continue  # it contains itself now
        runs += 1
        try:
            signal.alarm(20)  # ends the process
            both = rng.random() < 0.5
            options: dict[str, Any] = {
                "operations": both,
                "merge_classes": both,
                "enum_classes": rng.random() < 0.5,
                "schema_extras": rng.random() < 0.5 and args.output_format == "pydantic",
                "output_format": args.output_format,
                "validators": args.validators,
                "only": list(some)[:1] if rng.random() < 0.2 else (),
            }
            build(oxmodel.generate(text, **options).code, args.output_format)
        except (Exception, BaseException) as error:
            if isinstance(error, KeyboardInterrupt):
                raise
            print(f"{type(error).__name__}: {error}\n{text[:3000]}")
            sys.exit(1)
    print(f"{args.document.name}: {runs} damaged documents, no problem")


if __name__ == "__main__":
    main()
