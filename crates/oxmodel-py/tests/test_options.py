"""Options that change what the models look like."""

from __future__ import annotations

import json
import subprocess
import sys
from enum import IntEnum, StrEnum
from typing import TYPE_CHECKING, Any

import oxmodel
import pytest
from pydantic import TypeAdapter, ValidationError
from test_oxmodel import document, load, ref

if TYPE_CHECKING:
    from pathlib import Path

ENUMS: dict[str, Any] = {
    "Kind": {"enum": ["cat", "dog"]},
    "Level": {"enum": [0, 1, 2], "x-enum-varnames": ["name", "value", "On"]},
    "Mixed": {"enum": [1, "1", "x"]},
    "Pet": {
        "type": "object",
        "required": ["kind"],
        "properties": {
            "kind": ref("Kind"),
            "level": {**ref("Level"), "default": 2},
            "odd": {"enum": ["", "name", "mro", "None", "_x_", "+1", "-1", "title"]},
        },
    },
    "Fish": {"type": "object", "required": ["kind"], "properties": {"kind": {"const": "fish"}}},
    "Animal": {"oneOf": [ref("Pet"), ref("Fish")]},
}


def test_enum_classes():
    models = load(ENUMS, enum_classes=True)
    assert issubclass(models.Kind, StrEnum)
    assert issubclass(models.Level, IntEnum)
    pet = TypeAdapter(models.Animal).validate_json('{"kind": "dog"}')
    assert type(pet) is models.Pet
    assert pet.kind is models.Kind.DOG
    assert pet.level is models.Level.On
    assert models.Pet(kind=models.Kind.CAT, odd="name").model_dump(mode="json") == {
        "kind": "cat",
        "level": 2,
        "odd": "name",
    }
    for value in ENUMS["Pet"]["properties"]["odd"]["enum"]:
        assert models.Pet(kind="cat", odd=value).odd == value
    with pytest.raises(ValidationError):
        TypeAdapter(models.Animal).validate_json('{"kind": "cow"}')


@pytest.mark.parametrize(
    "members",
    [
        [{"enum": ["12:30", "now"]}, {"type": "string", "format": "time"}],
        [{"type": "string", "format": "duration"}, {"enum": ["PT60S", "x"]}],
        [{"type": "boolean"}, {"enum": [0, 1]}, {"enum": ["true", "1"]}],
        [{"type": "integer"}, {"enum": ["1", "2"]}],
        [{"type": "number"}, ref("Mixed")],
        [{"type": "boolean"}, ref("Mixed")],
        [ref("Level"), {"enum": ["0", "1"]}],
        [ref("Level"), {"type": "string"}],
        [ref("Level"), {"type": "string", "format": "decimal"}, {"enum": ["1", "2"]}],
        [ref("Kind"), {"type": "string"}, {"type": "null"}],
    ],
)
def test_enum_classes_in_unions(members: list[dict[str, Any]]):
    adapter = TypeAdapter(load({**ENUMS, "A": {"anyOf": members}}, enum_classes=True).A)
    values = {"boolean": [True, False], "string": ["1", "0", "cat"], "integer": [0, 1, 7]}
    for member in members:
        name = member.get("$ref", "").rpartition("/")[2]
        found = (ENUMS[name] if name else member).get("enum")
        if found is None and "format" not in member:
            found = values.get(member["type"], [])
        for value in found or []:
            text = json.dumps(value)
            assert adapter.dump_json(adapter.validate_json(text)).decode() == text


def test_code_with_options_is_formatted_like_ruff(tmp_path: Path):
    long = {"enum": ["a" * 90, "b" * 70, "c"], "description": "A long one."}
    schemas = {**ENUMS, "Long": long, "Next": {"enum": [1, 2]}, "E" * 80: {"enum": ["a", "b"]}}
    options: dict[str, Any] = {"enum_classes": True}
    path = tmp_path / "models.py"
    path.write_text(oxmodel.generate(document(schemas), **options).code)
    command = [sys.executable, "-m", "ruff", "format", "--isolated", "--diff", str(path)]
    subprocess.run(command, check=True)
