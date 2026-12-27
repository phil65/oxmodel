"""Other formats than OpenAPI, JSON Schema and Pydantic."""

from __future__ import annotations

import dataclasses
import datetime as dt
import subprocess
import sys
from typing import TYPE_CHECKING, Any, get_type_hints

import oxmodel
import pytest
from pydantic import TypeAdapter, ValidationError

if TYPE_CHECKING:
    from pathlib import Path

PROTO = """
syntax = "proto3";
message Order { int64 order_id = 1; Kind kind = 2; bytes raw = 3 [json_name = "blob"]; }
enum Kind { NONE = 0; BIG = 1; }
"""
SCHEMA: dict[str, Any] = {
    "title": "Order",
    "type": "object",
    "required": ["id", "_links"],
    "properties": {
        "id": {"type": "integer"},
        "_links": {"type": "array", "items": {"$ref": "#"}},
        "day": {"type": "string", "format": "date", "default": "2024-01-01"},
        "sizes": {
            "type": "object",
            "additionalProperties": {"type": "integer"},
            "default": {"a": 1},
        },
    },
}


def test_the_extension_of_a_file(tmp_path: Path):
    path = tmp_path / "order.proto"
    path.write_text(PROTO)
    order = oxmodel.generate(path).load()["Order"]
    # Both names, texts for `int64`, and numbers for enums
    for value in ({"orderId": "12", "kind": 5, "blob": "YQ=="}, {"order_id": 12, "raw": "YQ=="}):
        model = order.model_validate(value)
        assert (model.order_id, model.raw) == (12, b"a")
    assert order().model_dump() == {"orderId": 0, "kind": "NONE", "blob": None}


def test_texts_need_the_format():
    with pytest.raises(oxmodel.OxmodelError):
        oxmodel.generate(PROTO)
    assert "class Order" in oxmodel.generate(PROTO, input_format="protobuf").code
    with pytest.raises(oxmodel.OxmodelError, match="unknown input format"):
        oxmodel.generate(PROTO, input_format="xml")  # ty: ignore[invalid-argument-type]


def test_graphql_unions():
    schema = "type A { id: ID! } type B { id: ID!, b: Int } union U = A | B type Query { u: U }"
    types = oxmodel.generate(schema, input_format="graphql").load()
    query = types["Query"].model_validate({"u": {"__typename": "B", "id": "1"}})
    assert isinstance(query.u, types["B"])
    assert isinstance(types["Query"].model_validate({"u": {"id": "1", "b": 2}}).u, types["B"])
    with pytest.raises(ValidationError):
        types["Query"].model_validate({"u": {"__typename": "C", "id": "1"}})


def test_avro_values():
    fields = [
        {"name": "at", "type": {"type": "long", "logicalType": "local-timestamp-micros"}},
        {"name": "raw", "type": "bytes"},
    ]
    schema = {"type": "record", "name": "A", "fields": fields}
    model = oxmodel.generate(schema, input_format="avro").load()["A"]
    data = {"at": dt.datetime(2024, 1, 1), "raw": b"\xff"}
    assert model.model_validate(data).model_dump() == data


def test_example():
    generated = oxmodel.generate([{"a": 1}, {"a": None}], input_format="example")
    assert "a: int | None" in generated.code


def test_typed_dicts():
    generated = oxmodel.generate(SCHEMA, output_format="typed-dict")
    adapter = TypeAdapter(generated.load()["#"])
    data = {"id": 1, "_links": [{"id": 2, "_links": []}], "day": "2024-01-02"}
    assert adapter.validate_python(data) == data
    with pytest.raises(ValidationError):
        adapter.validate_python({"id": 1})


def test_dataclasses():
    order = oxmodel.generate(SCHEMA, output_format="dataclass").load()["#"]
    value = order(id=1, links=[order(id=2, links=[])])
    assert (value.day, value.sizes) == (dt.date(2024, 1, 1), {"a": 1})
    assert value.sizes is not value.links[0].sizes
    assert get_type_hints(order)["links"].__args__ == (order,)
    aliases = {f.name: f.metadata.get("alias") for f in dataclasses.fields(order)}
    assert aliases == {"id": None, "links": "_links", "day": None, "sizes": None}


def test_msgspec():
    msgspec = pytest.importorskip("msgspec")
    generated = oxmodel.generate(SCHEMA, output_format="msgspec")
    order = generated.load()["#"]
    text = b'{"id":1,"_links":[{"id":2,"_links":[],"day":"2024-01-02","sizes":{}}]}'
    value = msgspec.json.decode(text, type=order)
    assert (value.day, value.links[0].day) == (dt.date(2024, 1, 1), dt.date(2024, 1, 2))
    assert msgspec.json.decode(msgspec.json.encode(value))["_links"][0]["id"] == 2
    with pytest.raises(msgspec.ValidationError):
        msgspec.json.decode(b'{"id": "1", "_links": []}', type=order)


@pytest.mark.parametrize("output_format", ["typed-dict", "dataclass", "msgspec"])
def test_code_is_formatted_like_ruff(tmp_path: Path, output_format: oxmodel.OutputFormat):
    names = ["short", "with-hyphen", "a_rather_long_name_for_a_field_of_a_model", "x" * 70]
    types: list[dict[str, Any]] = [
        {"type": "string", "description": "Short."},
        {"enum": [f"value {i}" for i in range(12)], "default": "value 1"},
        {"type": "string", "pattern": "^" + "[a-z]" * 11 + "$", "maxLength": 99},
        {"type": "array", "items": {"$ref": "#"}, "minItems": 3},
        {"type": "array", "items": {"type": "string"}, "default": ["some text"] * 9},
        {"type": "string", "format": "date-time"},
    ]
    properties = {f"{name}_{i}": ty for name in names for i, ty in enumerate(types)}
    schema = {
        "title": "Root",
        "properties": properties,
        "$defs": {
            "N" * 70: {"type": "object", "properties": {"a": {}}, "additionalProperties": False},
            "O" * 76: {"properties": {"a-b": {"type": "string"}}},
        },
    }
    path = tmp_path / "models.py"
    path.write_text(oxmodel.generate(schema, output_format=output_format).code)
    command = [sys.executable, "-m", "ruff", "format", "--isolated", "--target-version", "py314"]
    result = subprocess.run([*command, "--diff", path], capture_output=True, text=True, check=False)
    assert result.stdout == ""


def test_options_that_do_not_go_together():
    with pytest.raises(oxmodel.OxmodelError, match="`validators` is only for Pydantic"):
        oxmodel.generate(SCHEMA, output_format="msgspec", validators=True)
