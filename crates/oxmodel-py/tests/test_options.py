"""Options that change what the models look like."""

from __future__ import annotations

import datetime as dt
import json
import subprocess
import sys
from decimal import Decimal
from enum import IntEnum, StrEnum
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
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


def test_enum_classes_in_parts_of_unions():
    """What Pydantic reads as another type if the class is there, but not with a `Literal`."""
    time = {"type": "string", "format": "time"}

    def of(schema: dict[str, Any], **more: Any) -> dict[str, Any]:
        properties = {"x": schema, "z": {"type": "integer"}}
        return {"type": "object", "required": ["x"], "properties": properties, **more}

    schemas = {
        "When": {"enum": ["12:30", "now", None]},
        "Level": {"enum": [0, 1, None]},
        "Plain": {"enum": ["12:30", "now"]},
        "OptWhen": ref("When"),
        "OptLevel": ref("Level"),
        "WhenOrPet": {"anyOf": [ref("When"), of({"type": "string"})]},
        "Loop": {"anyOf": [ref("Plain"), {"type": "array", "items": ref("Loop")}]},
        "Aliases": {"anyOf": [ref("OptWhen"), time]},
        "Numbers": {"anyOf": [{"type": "boolean"}, ref("OptLevel")]},
        "Unions": {"anyOf": [ref("WhenOrPet"), time]},
        "Loops": {"anyOf": [ref("Loop"), time]},
        "Endless": {"anyOf": [ref("Endless2"), ref("Plain")]},
        "Endless2": {"anyOf": [ref("Endless"), time]},
        "Lists": {
            "anyOf": [{"type": "array", "items": time}, {"type": "array", "items": ref("Plain")}]
        },
        "Base": of(ref("Plain")),
        "Sub": {"allOf": [ref("Base"), {"properties": {"y": {"type": "integer"}}}]},
        "Classes": {"anyOf": [ref("Sub"), of(time)]},
    }
    values: list[tuple[str, Any]] = [
        ("Aliases", "12:30"),
        ("Aliases", None),
        ("Numbers", 0),
        ("Numbers", False),
    ]
    values += [("Unions", "12:30"), ("Loops", "12:30"), ("Endless", "12:30"), ("Lists", ["12:30"])]
    for models in (load(schemas), load(schemas, enum_classes=True)):
        for name, value in values:
            adapter = TypeAdapter(getattr(models, name))
            text = json.dumps(value).replace(" ", "")
            assert adapter.dump_json(adapter.validate_json(text)).decode() == text, name
        found = TypeAdapter(models.Classes).validate_json('{"x": "12:30"}')
        assert type(found) is models.Sub
        assert found.x == "12:30"


DATE = {"type": "string", "format": "date"}
BOOLEAN = {"type": "boolean"}


@pytest.mark.parametrize("union", ["oneOf", "anyOf"])
@pytest.mark.parametrize(
    ("converted", "kept", "value"),
    [
        (BOOLEAN, {}, 0),
        ({"type": "integer"}, {}, "1"),
        (DATE, {"type": "string"}, "2020-01-01"),
        (DATE, {"const": "2020-01-01"}, "2020-01-01"),
        (BOOLEAN, {"const": 0}, 0),
        (BOOLEAN, ref("Level"), 1),
        (BOOLEAN, {"type": "array", "items": {"enum": ["true", "x"]}}, ["true"]),
    ],
)
def test_enum_classes_next_to_fields_that_convert(
    union: str, converted: Any, kept: Any, value: Any
):
    """`False` is no `0`: the class with the enum has what the other one would change."""
    if "items" in kept:
        converted = {"type": "array", "items": converted}
    schemas = {
        "A": {"type": "object", "properties": {"b": {}, "a": converted}},
        "B": {"type": "object", "properties": {"class": ref("Level"), "a": kept}},
        "Level": {"enum": [1, 2]},
        "Either": {union: [ref("A"), ref("B")]},
    }
    models = load(schemas, enum_classes=True)
    found = TypeAdapter(models.Either).validate_python({"b": "x", "class": 2, "a": value})
    assert isinstance(found, models.B)
    assert found.class_ is models.Level.VALUE_2
    assert found.a == value


@pytest.mark.parametrize("nested", [False, True])
def test_aliases_of_enum_classes_next_to_fields_that_convert(nested: bool):
    kind = {"type": "array", "items": ref("Alias")} if nested else ref("Alias")
    schemas = {
        "A": {"type": "object", "properties": {"b": {}, "a": BOOLEAN}},
        "B": {"type": "object", "properties": {"class": kind, "a": {}}},
        "Alias": ref("Level"),
        "Level": {"enum": [1, 2]},
        "Either": {"oneOf": [ref("A"), ref("B")]},
    }
    models = load(schemas, enum_classes=True)
    data = {"b": "x", "class": [2] if nested else 2, "a": 0}
    found = TypeAdapter(models.Either).validate_python(data)
    assert isinstance(found, models.B)
    assert found.class_ == data["class"]


def test_names_of_enum_classes_behind_aliases():
    """A field called like the class must not hide it."""
    models = load(
        {
            "Color": {"enum": ["red", "green"]},
            "Colors": {"type": "array", "items": ref("Color")},
            "Kind": {"enum": ["cat", "dog"]},
            "KindAlias": ref("Kind"),
            "Pet": {
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "Color": {"type": "string"},
                    "Kind": {"type": "string"},
                    "colors": {**ref("Colors"), "default": ["red"]},
                    "kind": ref("KindAlias"),
                },
            },
            "Fish": {
                "type": "object",
                "required": ["kind"],
                "properties": {"kind": {"const": "fish"}},
            },
            "Animal": {"oneOf": [ref("Pet"), ref("Fish")]},
        },
        enum_classes=True,
    )
    pet = TypeAdapter(models.Animal).validate_python({"kind": "cat", "Kind": "x"})
    assert pet.colors == [models.Color.RED]
    assert pet.model_dump(mode="json", exclude_none=True) == {
        "Kind": "x",
        "colors": ["red"],
        "kind": "cat",
    }


def test_own_types_for_formats_of_several_types():
    """A format says nothing about values of the other types."""
    several = {"type": ["string", "integer"]}
    text = {"type": ["string", "null"], "format": "date-time"}
    source = document(
        {
            "Id": {**several, "format": "uuid"},
            "Time": {**several, "format": "date-time"},
            "Span": {**several, "format": "duration"},
            "Large": {**several, "format": "int64"},
            "Money": {**several, "format": "money"},
            "Model": {"type": "object", "properties": {"x": {**text, "default": "never"}}},
        }
    )
    generated = oxmodel.generate(
        source,
        format_types={
            "uuid": "uuid.UUID",
            "date-time": "datetime.datetime",
            "duration": "datetime.timedelta",
            "int64": "decimal.Decimal",
            "money": "decimal.Decimal",
        },
    )
    types = generated.load()
    for name, value in [("Id", 42), ("Time", 42), ("Span", 42), ("Large", "hello")]:
        assert TypeAdapter(types[name]).validate_python(value) == value
    assert TypeAdapter(types["Large"]).validate_python(3) == Decimal(3)
    assert TypeAdapter(types["Money"]).validate_python("1.5") == Decimal("1.5")
    assert [warning.location for warning in generated.warnings] == ["Model.x"]
    assert types["Model"]().x is None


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


def test_headers():
    asked: list[tuple[str, str | None]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            asked.append((self.path, self.headers["X-Key"]))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"type": "integer"}')

        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            pass

    source = {"properties": {"a": {"$ref": "a.json"}}}
    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        base = f"http://127.0.0.1:{server.server_port}/api.json"
        options: dict[str, Any] = {"headers": {"X-Key": "s3cr3t"}, "base": base}
        generated = oxmodel.generate(source, fetch=True, **options)
        model = oxmodel.load(source, fetch=True, **options)
        server.shutdown()
        thread.join()
    assert asked == [("/a.json", "s3cr3t")] * 2
    assert "s3cr3t" not in repr(generated)
    assert model(a=1).model_dump() == {"a": 1}
    mistakes: list[dict[str, Any]] = [
        {},
        {"fetch": True, "base": None},
        {"fetch": True, "headers": {"s3cr3t: x": "y"}},
        {"fetch": True, "headers": {"X-Key": "s3cr3t\n"}, "base": "."},
        {"fetch": True, "headers": {"X-Key": "s3cr3t\nX: y"}},
    ]
    for wrong in mistakes:
        with pytest.raises(oxmodel.OxmodelError) as error:
            oxmodel.generate(source, **(options | wrong))
        assert "s3cr3t" not in str(error.value)


def test_read_only_and_write_only():
    properties = {
        "id": {"type": "integer", "readOnly": True},
        "secret": {"type": "string", "writeOnly": True, "x-a": 1},
        "name": {"type": "string", "readOnly": False},
    }
    schemas = {"A": {"type": "object", "properties": properties}}
    found = load(schemas, schema_extras=True).A.model_json_schema()["properties"]
    assert found["id"]["readOnly"] is True
    assert (found["secret"]["writeOnly"], found["secret"]["x-a"]) == (True, 1)
    assert "readOnly" not in found["name"]


def test_schema_extras():
    text = '"""\\\n\'] + [evil'
    extras = {"title": text, "examples": [text, {"a": [None, 1.5]}], "x-é": {text: [True, 1e300]}}
    schemas = {
        "Base": {"type": "object", "properties": {"a": {"type": "string", **extras}}, **extras},
        "Child": {"allOf": [ref("Base"), {"properties": {"b": {"type": "integer"}}}]},
        "Alias": {"type": "array", "items": {"type": "string"}, "deprecated": True, **extras},
    }
    models = load(schemas, schema_extras=True)
    base = models.Base.model_json_schema()
    for schema in (base, base["properties"]["a"], TypeAdapter(models.Alias).json_schema()):
        assert {key: schema[key] for key in extras} == extras
    assert TypeAdapter(models.Alias).json_schema()["deprecated"] is True
    child = models.Child.model_json_schema()
    assert child["title"] == "Child"
    assert "examples" not in child
    assert models.Child(a="x", b=1).model_dump() == {"a": "x", "b": 1}
    assert "examples" not in load(schemas).Base.model_json_schema()


def test_code_with_options_is_formatted_like_ruff(tmp_path: Path):
    long = {"enum": ["a" * 90, "b" * 70, "c"], "description": "A long one."}
    schemas = {**ENUMS, "Long": long, "Next": {"enum": [1, 2]}, "E" * 80: {"enum": ["a", "b"]}}
    extras = {"title": "T" * 30, "examples": [["a"], {"b": 1}], "x-a": {"c" * 50: ["d" * 40]}}
    schemas["Extras"] = {
        "type": "object",
        "required": ["list", "name"],
        "properties": {
            "list": {"type": "array", "items": {"enum": ["a", "b"]}, **extras},
            "name": {**ref("E" * 80), "title": "A title", "description": "d" * 60},
            "long": {**ref("E" * 80), "description": "d" * 90},
            "default": {"type": "array", "items": {}, "default": ["x" * 30, "y" * 30, "z" * 5]},
        },
        **extras,
    }
    # The annotation leaves no room for `Field(`.
    schemas["n" * 66] = {"type": "string"}
    schemas["Narrow"] = {
        "type": "object",
        "required": ["aaaaaa"],
        "properties": {
            "aaaaaa": {**ref("n" * 66), "title": "A title", "description": "d" * 60},
            "bbbbbb": {**ref("n" * 58), "description": "d" * 60},
        },
    }
    schemas["n" * 58] = {"type": "string", **extras}
    options: dict[str, Any] = {"enum_classes": True, "schema_extras": True}
    path = tmp_path / "models.py"
    path.write_text(oxmodel.generate(document(schemas), **options).code)
    command = [sys.executable, "-m", "ruff", "format", "--isolated", "--diff", str(path)]
    subprocess.run(command, check=True)
