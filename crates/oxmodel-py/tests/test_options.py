"""Options that change what the models look like."""

from __future__ import annotations

import datetime as dt
import json
import subprocess
import sys
from decimal import Decimal
from enum import IntEnum, StrEnum
from pathlib import Path
from typing import Any

import oxmodel
import pytest
from pydantic import TypeAdapter, ValidationError
from test_oxmodel import document, load, ref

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


def test_own_types_and_names():
    source = document(
        {
            "Money": {"type": "string"},
            "Kind": {"enum": ["a", "b"]},
            "simple-user": {
                "type": "object",
                "required": ["cash"],
                "properties": {
                    "cash": ref("Money"),
                    "born": {
                        "type": "string",
                        "format": "date-time",
                        "default": "2024-01-02T03:04:05Z",
                    },
                    "home": {"type": "string"},
                    "all": {"type": "array", "items": ref("Money"), "default": ["1.5"]},
                    "kind": {"anyOf": [ref("Kind"), ref("Money")]},
                },
            },
        }
    )
    source["paths"] = {
        "/a": {"get": {"parameters": [{"name": "x", "in": "query", "schema": {"type": "string"}}]}}
    }
    query = "#/paths/~1a/get/parameters/query"
    generated = oxmodel.generate(
        source,
        parameters=True,
        enum_classes=True,
        names={"simple-user": "User", query: "Query"},
        types={
            "Money": "decimal.Decimal",
            "simple-user.home": "pathlib.Path",
            f"{query}.x": "pathlib.Path",
        },
        format_types={"date-time": "datetime.datetime"},
    )
    assert generated.warnings == []
    assert generated.names == {"Kind": "Kind", "simple-user": "User", query: "Query"}
    types = generated.load()
    user = types["simple-user"].model_validate({"cash": "1.50", "home": "/tmp"})
    assert user.cash == Decimal("1.50")
    assert user.home == Path("/tmp")
    assert user.born == dt.datetime(2024, 1, 2, 3, 4, 5, tzinfo=dt.UTC)
    assert user.all == [Decimal("1.5")]
    assert types[query](x="/a").x == Path("/a")
    with pytest.raises(oxmodel.OxmodelError, match="no schema has this key"):
        oxmodel.generate(source, names={"SimpleUser": "User"})


def test_own_types_on_the_command_line(tmp_path: Path):
    source = tmp_path / "api.json"
    source.write_text(json.dumps(document({"a=b": {"type": "object", "properties": {"x": {}}}})))
    command = [sys.executable, "-m", "oxmodel", str(source), "--name", "a=b=Pair"]
    command += ["--type", "a=b.x=pathlib.Path"]
    result = subprocess.run(command, capture_output=True, text=True, check=True)
    assert "class Pair(BaseModel):\n    x: Path | None = None" in result.stdout
    result = subprocess.run([*command, "--type", "x"], capture_output=True, text=True, check=False)
    assert result.returncode == 2


def test_only_some_schemas(tmp_path: Path):
    path = tmp_path / "api.json"
    path.write_text(json.dumps(document(ENUMS)))
    assert oxmodel.generate(path, only=["Pet"]).names == {
        "Kind": "Kind",
        "Level": "Level",
        "Pet": "Pet",
    }
    command = [sys.executable, "-m", "oxmodel", str(path), "--only", "Mixed", "--only", "Fish"]
    code = subprocess.run(command, capture_output=True, text=True, check=True).stdout
    assert code == oxmodel.generate(path, only=("Fish", "Mixed")).code
    schema = {"properties": {"a": {"type": "integer"}}, "$defs": {"Unused": {"type": "string"}}}
    assert oxmodel.generate(schema, only=["#"]).names == {"#": "Model"}


def test_code_with_options_is_formatted_like_ruff(tmp_path: Path):
    long = {"enum": ["a" * 90, "b" * 70, "c"], "description": "A long one."}
    schemas = {**ENUMS, "Long": long, "Next": {"enum": [1, 2]}, "E" * 80: {"enum": ["a", "b"]}}
    options: dict[str, Any] = {"enum_classes": True}
    path = tmp_path / "models.py"
    path.write_text(oxmodel.generate(document(schemas), **options).code)
    command = [sys.executable, "-m", "ruff", "format", "--isolated", "--diff", str(path)]
    subprocess.run(command, check=True)
