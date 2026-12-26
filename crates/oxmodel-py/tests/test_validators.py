"""Models generated with `validators=True` against the letter of JSON Schema."""

from __future__ import annotations

import datetime as dt
import json
import subprocess
import sys
from typing import TYPE_CHECKING, Any

import jsonschema
import oxmodel
import pytest
from pydantic import BaseModel, ConfigDict, TypeAdapter, ValidationError
from test_oxmodel import document, load, ref

if TYPE_CHECKING:
    from pathlib import Path


DRAFT = "https://json-schema.org/draft/2020-12/schema"


def adapter(schema: dict[str, Any], **options: Any) -> TypeAdapter[Any]:
    schema = {"$schema": DRAFT, **schema}
    generated = oxmodel.generate(schema, class_name="Root", validators=True, **options)
    assert generated.warnings == []
    return TypeAdapter(generated.load()["#"])


def accepts(model: TypeAdapter[Any], value: object) -> bool:
    try:
        model.validate_json(json.dumps(value))
    except ValidationError:
        with pytest.raises(ValidationError):
            model.validate_python(value)
        return False
    model.validate_python(value)
    return True


OBJECT = {"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "string"}}}
KEYWORDS: dict[str, tuple[dict[str, Any], list[Any], list[Any]]] = {
    "uniqueItems": (
        {"type": "array", "uniqueItems": True},
        [[], [1, True, "1", None], [0, False], [[1], [True]], [{"a": 1}, {"a": 2}]],
        [[1, 1.0], [{"a": 1, "b": [2]}, {"b": [2.0], "a": 1}], [None, None], [[0], [0.0]]],
    ),
    "minProperties": ({**OBJECT, "minProperties": 2}, [{"a": 1, "b": "x"}, {"x": 1, "y": 2}], [{}]),
    "maxProperties": ({**OBJECT, "maxProperties": 1}, [{}, {"a": 1}], [{"a": 1, "x": 2}]),
    "required": ({**OBJECT, "required": ["x"]}, [{"x": None}], [{}, {"a": 1}]),
    "patternProperties": (
        {**OBJECT, "patternProperties": {"^x-": {"type": "integer"}, "y$": {"minimum": 3}}},
        [{"x-a": 1, "z": "any"}, {"x-y": 3}, {"y": "no number"}],
        [{"x-a": "1"}, {"x-y": 2}, {"y": 1}],
    ),
    "propertyNames": (
        {"type": "object", "propertyNames": {"pattern": "^[a-z]+$", "maxLength": 3}},
        [{}, {"abc": 1}],
        [{"abcd": 1}, {"A": 1}],
    ),
    "dependentRequired": (
        {**OBJECT, "dependentRequired": {"a": ["b", "c"]}},
        [{}, {"b": "x"}, {"a": 1, "b": "x", "c": None}],
        [{"a": 1}, {"a": 1, "b": "x"}],
    ),
    "dependentSchemas": (
        {**OBJECT, "dependentSchemas": {"a": {"properties": {"b": {"minLength": 2}}}}},
        [{"b": "x"}, {"a": 1, "b": "xy"}],
        [{"a": 1, "b": "x"}],
    ),
    "contains": (
        {"type": "array", "contains": {"type": "integer"}},
        [["a", 1], [2.0]],
        [[], ["1"], [True], [1.5]],
    ),
    "minContains": (
        {"type": "array", "contains": {"const": 1}, "minContains": 2, "maxContains": 3},
        [[1, 1.0], [1, 1, 1, True]],
        [[1], [1, True], [1, 1, 1, 1]],
    ),
    "anyOf with required": (
        {**OBJECT, "anyOf": [{"required": ["a"]}, {"required": ["b"]}]},
        [{"a": 1}, {"a": 1, "b": "x"}],
        [{}, {"c": 1}],
    ),
    "oneOf with required": (
        {**OBJECT, "oneOf": [{"required": ["a"]}, {"required": ["b"]}]},
        [{"a": 1}, {"b": "x"}],
        [{}, {"a": 1, "b": "x"}],
    ),
    "enum": (
        {"enum": [[1, {"a": True}], {"b": None}, 0.5, "x"]},
        [[1.0, {"a": True}], {"b": None}, 0.5, "x"],
        [[1, {"a": 1}], {"b": 0}, {}, 0.25, "y", [], None],
    ),
    "const": ({"const": {"a": [False]}}, [{"a": [False]}], [{"a": [0]}, {}, [], None]),
    "const 1": ({"const": 1}, [1, 1.0], [True, 0]),
    "oneOf": (
        {"oneOf": [{"type": "integer", "minimum": 3}, {"type": "number", "maximum": 5}]},
        [2, 2.5, 6],
        [3, 5.0, 4],
    ),
    "not": ({"type": "string", "not": {"enum": ["a", "b"]}}, ["c", ""], ["a", "b"]),
    "not, of any type": ({"not": {"type": ["string", "null"]}}, [1, [], {}], ["", None]),
    "if": (
        {
            **OBJECT,
            "if": {"properties": {"a": {"const": 1}}, "required": ["a"]},
            "then": {"required": ["b"]},
            "else": {"required": ["c"]},
        },
        [{"a": 1, "b": ""}, {"a": 2, "c": 1}, {"c": 1}],
        [{"a": 1, "c": 1}, {"a": 2, "b": ""}, {}],
    ),
    "minimum without a type": ({"minimum": 3}, [3, "a", None, [], True], [2, 2.5, -1]),
    "multipleOf of an integer": ({"type": "integer", "multipleOf": 1.5}, [0, 3, 6.0], [1, 2, 4]),
    "multipleOf of constants": ({"enum": [1, 2, 3, "a"], "multipleOf": 1.5}, [3, "a"], [1, 2]),
    "minLength without a type": ({"minLength": 2}, ["ab", 1, [], {}], ["a", ""]),
    "pattern without a type": ({"pattern": "^a"}, ["ab", 1, ["b"]], ["b"]),
    "maxItems without a type": ({"maxItems": 1}, [[], [1], "abc", {}], [[1, 2]]),
    "anyOf with true inside": (
        {"anyOf": [{"allOf": [True, {"minimum": 5}]}, {"type": "string"}]},
        [6, "a", None],
        [1],
    ),
    "oneOf with true inside": (
        {"oneOf": [{"allOf": [True, {"not": {"type": "string"}}]}, {"type": "integer"}]},
        [1.5, []],
        ["a", 1],
    ),
    "not null, of a reference": (
        {
            "$defs": {"A": {"type": ["object", "null"], "properties": {"x": {}}}},
            "$ref": "#/$defs/A",
            "not": {"type": "null"},
        },
        [{}, {"x": 1}],
        [None],
    ),
    "never null": ({"type": "null", "not": {"type": "null"}}, [], [None, 1]),
    "null in one of two": (
        {
            "$defs": {"A": {"type": ["string", "null"], "not": {"const": None}}},
            "allOf": [{"anyOf": [{"type": "null"}, {"$ref": "#/$defs/A"}]}, {"$ref": "#/$defs/A"}],
        },
        ["a"],
        [None, 1],
    ),
    "false": ({"type": "object", "properties": {"a": False}}, [{}, {"b": 1}], [{"a": 1}]),
}


@pytest.mark.parametrize("name", KEYWORDS)
def test_keywords(name: str):
    schema, good, bad = KEYWORDS[name]
    judge = jsonschema.Draft202012Validator(schema)
    assert [judge.is_valid(value) for value in good + bad] == [True] * len(good) + [False] * len(
        bad
    )
    model = adapter(schema)
    assert [value for value in good if not accepts(model, value)] == []
    assert [value for value in bad if accepts(model, value)] == []


@pytest.mark.parametrize("name", KEYWORDS)
def test_without_the_option_nothing_changes(name: str):
    schema = {"$schema": DRAFT, **KEYWORDS[name][0]}
    generated = oxmodel.generate(schema, class_name="Root")
    assert generated.code == oxmodel.generate(schema, class_name="Root", validators=False).code
    assert "_check" not in generated.code
    model = TypeAdapter(generated.load()["#"])
    for value in KEYWORDS[name][1]:
        model.validate_json(json.dumps(value))


def test_integers_of_draft_4():
    """`1.0` is an integer since draft 6 only. Both are accepted, as by the types."""
    schema = {
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "array",
        "items": {"not": {"type": "integer"}},
    }
    generated = oxmodel.generate(schema, class_name="Root", validators=True)
    model = TypeAdapter(generated.load()["#"])
    assert accepts(model, [1.0, 1.5, "a"])
    assert not accepts(model, [1])


def test_patterns_end_at_the_end():
    """`$` is not before a last line break, as it is in Python."""
    model = adapter({"type": "object", "propertyNames": {"pattern": "^[a-z]+$"}})
    assert accepts(model, {"a": 1})
    assert not accepts(model, {"a\n": 1})


def test_recursive():
    """The members are told apart at any depth."""
    leaf = {"type": "object", "required": ["leaf"], "properties": {"leaf": {"type": "integer"}}}
    node = {"type": "object", "required": ["next"], "properties": {"next": {"$ref": "#/$defs/T"}}}
    tree = {"oneOf": [leaf, node]}
    model = adapter({"$defs": {"T": tree}, "$ref": "#/$defs/T"})
    assert accepts(model, {"next": {"next": {"leaf": 1}}})
    assert not accepts(model, {"next": {"next": {"leaf": 1, "next": {"leaf": 2}}}})
    deep: dict[str, Any] = {"leaf": 1}
    for _ in range(90):
        deep = {"next": deep}
    assert accepts(model, deep)


def test_defaults_that_do_not_hold():
    """A default is not validated by Pydantic: one that a check refuses would be a wrong value."""
    good = {"type": "array", "items": {"type": "integer"}, "uniqueItems": True, "default": [1, 2]}
    models = load(
        {"M": {"properties": {"good": good, "bad": {**good, "default": [1, 1]}}}}, validators=True
    )
    model = models.M()
    assert (model.good, model.bad) == ([1, 2], None)


PYTHON = {
    "Tag": {"type": "object", "properties": {"name": {"type": "string"}}, "minProperties": 1},
    "M": {
        "type": "object",
        "properties": {
            "_links": {"type": "string"},
            "class": {"type": "string"},
            "days": {
                "type": "array",
                "items": {"type": "string", "format": "date"},
                "uniqueItems": True,
            },
            "tags": {"type": "array", "items": ref("Tag"), "uniqueItems": True},
        },
        "dependentRequired": {"_links": ["class"]},
        "maxProperties": 3,
    },
}


def test_python_names():
    models = load(PYTHON, validators=True)
    model = models.M(links="a", class_="b")
    assert model.model_dump(exclude_unset=True) == {"_links": "a", "class": "b"}
    assert models.M(**{"_links": "a", "class": "b"}) == model
    with pytest.raises(ValidationError, match="dependentRequired"):
        models.M(_links="a")
    # In JSON, `links` is just another property.
    with pytest.raises(ValidationError, match="dependentRequired"):
        models.M.model_validate_json('{"_links": "a", "links": "b"}')


def test_python_objects():
    models = load(PYTHON, validators=True)
    day = dt.date(2024, 1, 2)
    tag = models.Tag(name="x")
    model = models.M(days=[day, day], tags=[tag, models.Tag(name="x")])
    assert model.days == [day, day]
    assert models.M.model_validate(model) is model
    assert models.M(tags=({"name": "x"}, {"name": "y"})).tags[1].name == "y"
    with pytest.raises(ValidationError, match="uniqueItems"):
        models.M(days=["2024-01-02", "2024-01-02"])
    with pytest.raises(ValidationError, match="uniqueItems"):
        models.M(tags=[{"name": "x"}, {"name": "x"}])
    with pytest.raises(ValidationError, match="minProperties"):
        models.Tag()


def test_assignment():
    """Pydantic hands a model validator all attributes then, also those that were not set."""

    class Base(BaseModel):
        model_config = ConfigDict(validate_assignment=True)

    tags = {"type": "array", "uniqueItems": True}
    schema = {
        "type": "object",
        "properties": {"class": {"type": "string"}, "tags": tags},
        "dependentRequired": {"tags": ["class"]},
        "maxProperties": 1,
    }
    model: Any = oxmodel.load(schema, base_class=Base, validators=True)
    with pytest.raises(ValidationError, match="maxProperties"):
        model.model_validate({"class": "b", "tags": []})
    item = model.model_validate({"class": "b"})
    item.class_ = "c"
    assert item.class_ == "c"
    with pytest.raises(ValidationError, match="uniqueItems"):
        item.tags = [1, 1]


def test_round_trip():
    models = load(PYTHON, validators=True)
    payload = {"_links": "a", "class": "b", "tags": [{"name": "x"}, {"name": "y"}]}
    model = models.M.model_validate_json(json.dumps(payload))
    assert model.model_dump(mode="json", exclude_unset=True) == payload
    assert models.M.model_validate(model.model_dump(exclude_unset=True)) == model


def test_strings_mode():
    schema = {"type": "array", "items": {"type": "integer"}, "contains": {"type": "integer"}}
    model = adapter({"type": "object", "additionalProperties": schema})
    assert not accepts(model, {"a": []})
    number = adapter({"type": "integer", "not": {"const": 3}})
    assert number.validate_strings("4") == 4


def test_constant_defaults():
    """A constant that Python code left out is not missing."""
    schemas = {
        "M": {
            "type": "object",
            "required": ["kind"],
            "properties": {"kind": {"const": "m"}, "a": {"type": "integer"}},
            "minProperties": 2,
        }
    }
    models = load(schemas, validators=True, constant_defaults=True)
    assert models.M(a=1).kind == "m"
    with pytest.raises(ValidationError, match="minProperties"):
        models.M(kind="m")
    with pytest.raises(ValidationError, match="minProperties"):
        models.M.model_validate_json('{"a": 1}')


def test_constant_defaults_of_subclasses():
    """The constant of a subclass is not missing in its base or in another subclass."""
    base = {"type": "object", "properties": {"a": {"type": "integer"}}, "minProperties": 2}
    subclasses = {
        name: {"allOf": [ref("Base"), {"required": [name], "properties": {name: {"const": name}}}]}
        for name in ("one", "two")
    }
    models = load({"Base": base, **subclasses}, validators=True, constant_defaults=True)
    assert models.One(a=1).one == "one"
    for make in (models.Base, lambda: models.Base(a=1), lambda: models.One(one="one")):
        with pytest.raises(ValidationError, match="minProperties"):
            make()


def test_inheritance():
    """The checks of a base hold for the classes that extend it as well."""
    base = {"type": "object", "properties": {"a": {"type": "integer"}}, "maxProperties": 2}
    more = {"properties": {"b": {"type": "string"}}, "dependentRequired": {"b": ["a"]}}
    models = load({"Base": base, "M": {"allOf": [ref("Base"), more]}}, validators=True)
    assert issubclass(models.M, models.Base)
    assert models.M(a=1, b="x").b == "x"
    for payload in ({"b": "x"}, {"a": 1, "b": "x", "c": 1}):
        with pytest.raises(ValidationError):
            models.M.model_validate(payload)


def test_several_members_of_any_of():
    """The classes that keep the properties of others are the same with checks."""
    unique = {"type": "array", "uniqueItems": True}
    members = [
        {"type": "object", "properties": {"a": unique, "b": {"type": "integer"}}},
        {"type": "object", "properties": {"a": unique, "c": {"type": "string"}}},
    ]
    schemas = {"M": {"anyOf": members}}
    value = {"a": [1], "b": 1, "c": "x"}
    for validators in (False, True):
        code = oxmodel.generate(document(schemas), validators=validators).code
        assert code.count('extra="allow"') == 2
        adapter = TypeAdapter(load(schemas, validators=validators).M)
        assert adapter.dump_python(adapter.validate_python(value), exclude_unset=True) == value


def test_null_next_to_a_check():
    nullable = {"type": ["array", "null"], "uniqueItems": True}
    model = adapter({"type": "object", "properties": {"a": nullable}, "required": ["a"]})
    assert accepts(model, {"a": None})
    assert not accepts(model, {"a": [1, 1]})


def test_null_of_a_long_chain_of_references():
    schema: dict[str, Any] = {"$schema": DRAFT, "type": ["string", "null"]}
    schema |= {"not": {"$ref": "#/$defs/D0"}, "$defs": {"D90": {"type": "integer"}}}
    for i in range(90):
        schema["$defs"][f"D{i}"] = {"$ref": f"#/$defs/D{i + 1}", "allOf": [{"type": "integer"}]}
    model = adapter(schema)
    assert accepts(model, None)
    assert accepts(model, "x")
    for i in range(90, 130):
        schema["$defs"][f"D{i}"] = {"$ref": f"#/$defs/D{i + 1}", "allOf": [{"type": "integer"}]}
    schema["$defs"]["D130"] = {"type": "integer"}
    generated = oxmodel.generate(schema, class_name="Root", validators=True)
    message = "whether `null` is valid takes too long to find out: accepted"
    assert message in {warning.message for warning in generated.warnings}
    assert accepts(TypeAdapter(generated.load()["#"]), None)


CLASS = {"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}}}
ITSELF = {"type": "object", "properties": {"b": {}, "in": ref("Restricted/allOf/0")}}
NO_B = {"not": {"required": ["b"]}}


@pytest.mark.parametrize(
    ("schemas", "valid"),
    [
        (
            {
                "Restricted": {"allOf": [ref("Holder/properties/x"), {"type": "object"}], **NO_B},
                "Free": ref("Holder/properties/x"),
                "Holder": {"type": "object", "properties": {"x": CLASS}},
            },
            {"Restricted": {"a": 1}, "Free": {"a": 1, "b": 2}, "Holder": {"x": {"b": 1}}},
        ),
        ({"Restricted": {"allOf": [ITSELF], **NO_B}}, {"Restricted": {"in": {"b": 1}}}),
        (
            {
                "Restricted": {"allOf": [CLASS, {"type": "object"}], **NO_B},
                "Free": ref("Restricted/allOf/0"),
            },
            {"Restricted": {"a": 1}, "Free": {"b": 1}},
        ),
        (
            {
                "Restricted": {"anyOf": [CLASS, {"type": "null"}], **NO_B},
                "Free": ref("Restricted/anyOf/0"),
            },
            {"Restricted": {"a": 1}, "Free": {"b": 1}},
        ),
    ],
)
def test_checks_stay_with_the_schema_that_asks(schemas: dict[str, Any], valid: dict[str, Any]):
    models = load(schemas, validators=True)
    for name, value in valid.items():
        assert accepts(TypeAdapter(getattr(models, name)), value)
    assert not accepts(TypeAdapter(models.Restricted), {"b": 1})


def test_several_lists_of_required_names():
    model = adapter({"allOf": [{"required": ["a"]}, {"required": ["b", "a"]}, {"required": ["c"]}]})
    assert accepts(model, {"a": 1, "b": 2, "c": 3})
    assert accepts(model, "text")
    for name in "abc":
        assert not accepts(model, {key: 1 for key in "abc" if key != name})


def test_formats_are_not_decided():
    """Whether `format` is an assertion is open: nothing is refused because of it."""
    schema = {"oneOf": [{"type": "string", "format": "email"}, {"type": "string", "maxLength": 3}]}
    generated = oxmodel.generate({"$schema": DRAFT, **schema}, class_name="Root", validators=True)
    assert [warning.message for warning in generated.warnings] == [
        '`oneOf` is not checked for format "email"'
    ]
    model = TypeAdapter(generated.load()["#"])
    model.validate_python("abc")
    model.validate_python("a@b.example")


@pytest.mark.parametrize(
    ("schema", "keyword", "valid", "invalid"),
    [
        ({"type": "number", "not": {"format": "int8"}}, "not", [1.5, 200], [1]),
        ({"type": "integer", "not": {"format": "uint8"}}, "not", [-1, 256], [1]),
        ({"not": {"format": "int64"}}, "not", [0.5, 2**63], [1, "x"]),
        (
            {"oneOf": [{"type": "integer", "format": "int8"}, {"type": "integer", "minimum": 0}]},
            "oneOf",
            [-5, 200],
            [5],
        ),
    ],
)
def test_formats_of_integers(
    schema: dict[str, Any], keyword: str, valid: list[Any], invalid: list[Any]
):
    """A fraction is no `int8`; whether 200 is one is as open as with other formats."""
    generated = oxmodel.generate({"$schema": DRAFT, **schema}, class_name="Root", validators=True)
    (warning,) = generated.warnings
    assert warning.message.startswith(f'`{keyword}` is not checked for format "')
    model = TypeAdapter(generated.load()["#"])
    assert [value for value in valid if not accepts(model, value)] == []
    assert [value for value in invalid if accepts(model, value)] == []


def test_one_of_with_a_member_that_leaves_something_open():
    """The first member may match a `b` as far as is known, but that is no second match."""

    def tagged(tag: str, **keywords: Any) -> dict[str, Any]:
        kind = {"properties": {"kind": {"const": tag}}, "required": ["kind"]}
        return {"type": "object", **kind, **keywords}

    members = [
        tagged("a", patternProperties={r"\p{L}": {"type": "string"}}),
        tagged("b", minProperties=2),
        tagged("b", maxProperties=3),
    ]
    schema = {"$schema": DRAFT, "type": "array", "contains": {"oneOf": members}}
    generated = oxmodel.generate(schema, class_name="Root", validators=True)
    (warning,) = generated.warnings
    assert warning.message.startswith("`contains` is not checked for ")
    model = TypeAdapter(generated.load()["#"])
    assert accepts(model, [{"kind": "b", "x": 1, "y": 2, "z": 3}])
    assert accepts(model, [{"kind": "a"}])
    assert not accepts(model, [{"kind": "b", "x": 1}])


def test_nullable_is_no_keyword_of_json_schema():
    schema = {"type": "array", "contains": {"type": "string", "nullable": True}}
    generated = oxmodel.generate({"$schema": DRAFT, **schema}, class_name="Root", validators=True)
    assert [w.message for w in generated.warnings] == ["`contains` is not checked for `nullable`"]
    model = TypeAdapter(generated.load()["#"])
    assert accepts(model, [None])
    assert not accepts(model, [1])
    models = load({"A": schema}, "3.0.0", validators=True)
    assert accepts(TypeAdapter(models.A), [None])


@pytest.mark.parametrize("leaf", [{"type": "integer"}, {"type": "string", "format": "date"}])
@pytest.mark.parametrize("keyword", ["if", "oneOf", "contains"])
def test_tests_for_both_sides_that_nest(keyword: str, leaf: dict[str, Any]):
    """These need a schema twice if it leaves something open: every level would double the code."""
    schema = leaf
    for _ in range(25):
        schema = {
            "if": {"if": schema, "then": {"type": ["integer", "string"]}},
            "oneOf": {"oneOf": [schema, {"type": "number", "minimum": 0}]},
            "contains": {"type": "array", "contains": schema, "maxContains": 1},
        }[keyword]
    generated = oxmodel.generate({"$schema": DRAFT, **schema}, class_name="Root", validators=True)
    assert len(generated.code) < 1_000_000
    TypeAdapter(generated.load()["#"])


@pytest.mark.parametrize("list_", [{"type": "array", "items": ref("Expr")}, ref("List")])
def test_values_that_nest_in_a_schema_that_leaves_something_open(list_: dict[str, Any]):
    """The same for the time: 2 ** 40 tests would never end."""
    on = {"type": "string", "format": "date"}
    members = [
        {"type": "object", "properties": {key: list_, "on": on}, "required": [key]}
        for key in ("and", "or")
    ]
    schemas = {"Expr": {"oneOf": members}, "List": {"type": "array", "items": ref("Expr")}}
    model = TypeAdapter(load(schemas, validators=True).Expr)
    value: dict[str, Any] = {"and": []}
    for _ in range(40):
        value = {"and": [value]}
    assert accepts(model, value)
    assert not accepts(model, {"and": [], "or": []})


def test_very_deep_payloads():
    """What nests too deeply for the tests is left to Pydantic."""
    schema = {"type": "array", "uniqueItems": True, "contains": {"not": {"type": "null"}}}
    value: list[Any] = []
    for _ in range(100_000):
        value = [value]
    assert adapter(schema).validate_python(value) is not None


@pytest.mark.parametrize("keyword", ["allOf", "properties", "not"])
def test_schemas_that_nest_very_deeply(keyword: str):
    schema: dict[str, Any] = {"type": "integer"}
    for _ in range(60):
        inner = {"allOf": [schema], "properties": {"a": schema}, "not": schema}
        schema = {keyword: inner[keyword]}
    schema = {"not": {"required": ["b"], **schema}}
    judge = jsonschema.Draft202012Validator(schema)
    model = adapter(schema)
    deep: dict[str, Any] = {"b": 1, "a": "x"}
    for _ in range(59):
        deep = {"a": deep}
    for value in ("a", 1, {}, {"b": 1}, deep, {**deep, "b": 1}):
        assert accepts(model, value) == judge.is_valid(value)


def test_exclusive_limits_of_another_draft():
    schema = {"$schema": DRAFT, "minimum": 3, "exclusiveMinimum": True}
    generated = oxmodel.generate(schema, class_name="Root", validators=True)
    assert "`minimum` without a `type` is not checked" in [w.message for w in generated.warnings]
    TypeAdapter(generated.load()["#"]).validate_python(3)


@pytest.mark.parametrize(
    ("format_", "value"),
    [
        ("uuid4", "00000000-0000-0000-0000-000000000000"),
        ("uri", "http://a.example/%ZZ"),
        ("uri", "http://-"),
    ],
)
def test_nearly_a_format(format_: str, value: str):
    """Only what every validator takes for one is refused by `not`."""
    schema = {"$schema": DRAFT, "type": "string", "not": {"format": format_}}
    generated = oxmodel.generate(schema, class_name="Root", validators=True)
    TypeAdapter(generated.load()["#"]).validate_python(value)


def test_default_with_a_pattern():
    names = {"type": "object", "propertyNames": {"pattern": "^a$"}}
    properties = {"good": {**names, "default": {"a": 1}}, "bad": {**names, "default": {"a\n": 1}}}
    model = load({"M": {"properties": properties}}, validators=True).M()
    assert (model.good, model.bad) == ({"a": 1}, None)


def test_types_module(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    schemas = {
        "Tags": {"type": "array", "items": {"type": "string"}, "uniqueItems": True},
        "M": {
            "type": "object",
            "properties": {"tags": ref("Tags"), "a": {"not": {"type": "string"}}},
            "maxProperties": 1,
        },
    }
    generated = oxmodel.generate(
        document(schemas), types_module="checked_models.types", validators=True
    )
    package = tmp_path / "checked_models"
    package.mkdir()
    (package / "__init__.py").write_text(generated.code)
    assert generated.types is not None
    (package / "types.py").write_text(generated.types)
    monkeypatch.syspath_prepend(tmp_path)
    code = """
from checked_models import M, Tags
from pydantic import TypeAdapter, ValidationError
assert M(tags=["a"]).tags == ["a"]
for value in ({"tags": ["a", "a"]}, {"a": "x"}, {"a": 1, "b": 2}):
    try:
        M.model_validate(value)
    except ValidationError:
        continue
    raise AssertionError(value)
"""
    subprocess.run([sys.executable, "-c", code], cwd=tmp_path, check=True)


@pytest.mark.parametrize("name", ["_check", "Callable", "BeforeValidator", "Fraction", "_unique"])
def test_names_of_helpers(name: str):
    schemas = {
        name: {"type": "object", "properties": {"a": {"type": "integer"}}, "minProperties": 1},
        "M": {
            "type": "object",
            "properties": {
                name: ref(name),
                "list": {"type": "array", "uniqueItems": True},
                "step": {"multipleOf": 0.1},
                "not": {"not": ref(name)},
            },
            "minProperties": 1,
        },
    }
    generated = oxmodel.generate(document(schemas), validators=True)
    model = generated.load()["M"]
    model.model_validate({name: {"a": 1}, "list": [1, 2], "step": 0.3, "not": 1})
    for bad in ({}, {name: {}}, {"list": [1, 1]}, {"step": 0.35}, {"not": {"a": 1}}):
        with pytest.raises(ValidationError):
            model.model_validate(bad)


def test_text_from_the_document_stays_text():
    text = '"""\'\\"); raise SystemExit(1) #\n{x}'
    schema = {
        "type": "object",
        "propertyNames": {"not": {"const": text + "."}},
        "dependentRequired": {text: [text + "!"]},
        "properties": {text: {"not": {"enum": [text, [text], {text: 1}]}}},
        "patternProperties": {'^"\\)': {"type": "integer"}},
    }
    model = adapter(schema)
    assert accepts(model, {text: 1, text + "!": 1})
    assert not accepts(model, {text: 1})
    assert not accepts(model, {text: [text], text + "!": 1})
    assert not accepts(model, {text + ".": 1})
    assert not accepts(model, {'")': "1"})


def test_code_is_formatted_like_ruff(tmp_path: Path):
    schemas = {f"S{i}": schema for i, (schema, _, _) in enumerate(KEYWORDS.values())}
    long = {f"property_with_a_long_name_{i}": {"type": "string", "minLength": i} for i in range(9)}
    schemas["Long"] = {"not": {"type": "object", "properties": long, "required": [*long]}}
    for i in range(50, 71):
        schemas["X" * i] = {**OBJECT, "minProperties": 1}
    schemas["Twice"] = {"not": ref("Long"), "if": ref("Long"), "then": {"required": ["a"]}}
    path = tmp_path / "models.py"
    path.write_text(oxmodel.generate(document(schemas), validators=True).code)
    for args in (["format", "--diff"], ["check", "--select", "F,I,UP,E,B,C4,PIE,SIM"]):
        command = [sys.executable, "-m", "ruff", *args, "--isolated", path]
        result = subprocess.run(command, capture_output=True, text=True, check=False)
        assert result.returncode == 0, result.stdout + result.stderr


def test_command(tmp_path: Path):
    source, target = tmp_path / "tags.json", tmp_path / "tags.py"
    source.write_text(json.dumps({"type": "array", "uniqueItems": True}))
    command = [sys.executable, "-m", "oxmodel", str(source), "-o", str(target), "--strict"]
    assert subprocess.run(command, capture_output=True, check=False).returncode == 1
    subprocess.run([*command, "--validators"], check=True)
    assert "_check" in target.read_text()
