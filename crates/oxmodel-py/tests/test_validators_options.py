"""`validators=True` together with the options that change the types."""

from __future__ import annotations

import importlib
import json
from enum import IntEnum, StrEnum
from typing import TYPE_CHECKING, Any

import oxmodel
import pytest
from pydantic import GetCoreSchemaHandler, TypeAdapter, ValidationError
from pydantic_core import CoreSchema, core_schema
from test_oxmodel import document, load, ref
from test_validators import KEYWORDS, accepts, adapter

if TYPE_CHECKING:
    from pathlib import Path

OWN = f"{__name__}.Money"


class Money:
    """An own type that takes anything, but only its instances from Python code."""

    def __init__(self, value: object) -> None:
        self.value = value

    @classmethod
    def __get_pydantic_core_schema__(cls, _: Any, __: GetCoreSchemaHandler) -> CoreSchema:
        return core_schema.json_or_python_schema(
            json_schema=core_schema.no_info_plain_validator_function(cls),
            python_schema=core_schema.is_instance_schema(cls),
        )


def takes(model: Any, payload: object) -> bool:
    try:
        TypeAdapter(model).validate_json(json.dumps(payload))
    except ValidationError:
        return False
    return True


@pytest.mark.parametrize("keyword", KEYWORDS)
@pytest.mark.parametrize("option", ["enum_classes", "schema_extras", "merge_classes"])
def test_keywords_with_other_options(keyword: str, option: str):
    schema, valid, invalid = KEYWORDS[keyword]
    model = adapter({"title": "Root", "x-a": 1, **schema}, **{option: True})
    assert [value for value in valid if not accepts(model, value)] == []
    assert [value for value in invalid if accepts(model, value)] == []


# ---- enum classes


def test_enum_classes_have_the_names_they_have_without_checks():
    schemas = {
        "Level": {"enum": [0, 1, 2]},
        "Pet": {
            "type": "object",
            "properties": {
                "level": {**ref("Level"), "default": 1},
                "tags": {
                    "type": "array",
                    "items": {"enum": ["a", "b"]},
                    "uniqueItems": True,
                    "default": ["a"],
                },
                "size": {"enum": ["s", "m"], "not": {"const": "m"}, "default": "s"},
            },
        },
    }
    models = load(schemas, enum_classes=True, validators=True)
    assert issubclass(models.Level, IntEnum)
    assert issubclass(models.PetTagsItem, StrEnum)
    pet = models.Pet()
    assert pet.level is models.Level.VALUE_1
    assert pet.tags[0] is models.PetTagsItem.A
    assert pet.size is models.PetSize.S
    assert takes(models.Pet, {"tags": ["a", "b"], "size": "s", "level": 2})
    assert not takes(models.Pet, {"tags": ["a", "a"]})
    assert not takes(models.Pet, {"size": "m"})
    # Members are no JSON, but they are fine from Python.
    assert models.Pet(tags=[models.PetTagsItem.B], level=models.Level.VALUE_2).level == 2


def test_an_enum_with_a_check_is_an_alias_for_the_class():
    schemas = {"Size": {"enum": ["s", "m"], "not": {"const": "m"}}}
    models = load(schemas, enum_classes=True, validators=True)
    assert issubclass(models.SizeEnum, StrEnum)
    assert TypeAdapter(models.Size).validate_json('"s"') is models.SizeEnum.S
    assert not takes(models.Size, "m")


def test_checks_and_discriminators_with_enum_classes():
    def tagged(values: list[str], **keywords: Any) -> dict[str, Any]:
        properties = {"kind": {"enum": values}, "a": {}, "b": {}}
        return {"type": "object", "properties": properties, "required": ["kind"], **keywords}

    checked = tagged(["x", "y"])
    checked["properties"]["kind"]["not"] = {"const": "x"}
    schemas = {
        "Cat": tagged(["cat", "lion"], dependentRequired={"a": ["b"]}),
        "Dog": tagged(["dog", "wolf"]),
        "Pet": {"oneOf": [ref("Cat"), ref("Dog")]},
        # Pydantic takes no field with a check to tell the members apart.
        "Checked": checked,
        "Other": tagged(["z", "w"]),
        "Both": {"anyOf": [ref("Checked"), ref("Other")]},
        # The check is around the member.
        "Member": {"oneOf": [{**ref("Cat"), "maxProperties": 2}, ref("Dog")]},
    }
    generated = oxmodel.generate(document(schemas), enum_classes=True, validators=True)
    models = load(schemas, enum_classes=True, validators=True)
    assert "type Both = Checked | Other" in generated.code
    assert 'type Pet = Annotated[Cat | Dog, Field(discriminator="kind")]' in generated.code
    assert takes(models.Pet, {"kind": "lion", "a": 1, "b": 2})
    assert not takes(models.Pet, {"kind": "lion", "a": 1})
    assert takes(models.Both, {"kind": "y"})
    assert takes(models.Both, {"kind": "w"})
    assert not takes(models.Both, {"kind": "x"})
    assert takes(models.Member, {"kind": "cat", "b": 1})
    assert not takes(models.Member, {"kind": "cat", "a": 1, "b": 1})


def test_checked_enum_classes_next_to_types_that_take_their_values():
    time = {"type": "string", "format": "time"}
    kind = {"enum": ["12:30", "noon"], "not": {"const": "noon"}}
    models = load({"When": {"anyOf": [time, kind]}}, enum_classes=True, validators=True)
    when = TypeAdapter(models.When).validate_json('"12:30"')
    assert when is models.WhenEnum("12:30")
    assert not takes(models.When, "noon")


def test_true_and_the_enum_class_for_1():
    """An `IntEnum` takes what `int` takes, but an `Enum` doesn't take `true` instead of `1`."""
    both = {"anyOf": [{"enum": [1, "1"]}, {"type": "string"}]}
    model = adapter(both, enum_classes=True)
    assert not accepts(model, True)
    assert accepts(model, 1)
    assert accepts(model, "1")
    assert accepts(adapter({"enum": [1, 2]}, enum_classes=True), True)
    # What a value is converted to is not checked again, as without a class.
    for enum in ({"enum": [1, 2]}, {"type": "integer"}):
        model = adapter({**enum, "not": {"const": 1}}, enum_classes=True)
        assert not accepts(model, 1)
        assert accepts(model, True)


@pytest.mark.parametrize(
    "schema",
    [
        {"enum": [1, 2], "maximum": 1},
        {"enum": [1, 1]},
        {"allOf": [{"enum": [1, 2]}, {"enum": [1, 3]}]},
        {"enum": [1, 2, None], "maximum": 1},
    ],
)
def test_true_and_an_enum_with_one_value_left(schema: dict[str, Any]):
    """Without a class, `true` is refused as without the option."""
    models = load(
        {"A": schema, "B": {"properties": {"a": schema}}}, enum_classes=True, validators=True
    )
    for model, wrap in ((models.A, lambda value: value), (models.B, lambda value: {"a": value})):
        assert takes(model, wrap(1))
        assert not takes(model, wrap(True))


@pytest.mark.parametrize(
    "schema",
    [
        {"enum": [1, 2, 3], "maximum": 2},
        {"enum": [1, 2, None]},
        {"allOf": [{"enum": [1, 2, 3]}, {"enum": [1, 2, 4]}]},
    ],
)
def test_int_enums_have_no_check_for_true(schema: dict[str, Any]):
    schemas = {"A": schema, "B": {"properties": {"a": schema, "r": ref("A")}}}
    options: dict[str, Any] = {"enum_classes": True}
    code = oxmodel.generate(document(schemas), validators=True, **options).code
    assert code == oxmodel.generate(document(schemas), **options).code


def test_checked_enum_classes_next_to_fields_that_convert():
    schemas = {
        "A": {"type": "object", "properties": {"b": {}, "a": {"type": "boolean"}}},
        "B": {"type": "object", "properties": {"class": ref("Level"), "a": {}}},
        "Level": {"enum": [1, 2], "not": {"const": 1}},
        "Either": {"oneOf": [ref("A"), ref("B")]},
    }
    models = load(schemas, enum_classes=True, validators=True)
    data = {"b": "x", "class": 2, "a": 0}
    for either in (
        TypeAdapter(models.Either).validate_python(data),
        TypeAdapter(models.Either).validate_json(json.dumps(data)),
    ):
        assert isinstance(either, models.B)
        assert either.class_ is models.LevelEnum.VALUE_2
    assert not takes(models.Level, 1)


# ---- own types


def test_checks_leave_values_to_own_types():
    when = {"type": "string", "format": "date-time"}
    schemas = {
        "Money": {"type": "object", "required": ["v"], "minProperties": 2},
        "X": {
            "type": "object",
            "properties": {
                "photo": {"type": "string"},
                "when": {**when, "not": {"const": "never"}},
                "either": {"anyOf": [when, {"type": "integer"}], "not": {"const": 5}},
                "one": {"oneOf": [ref("Money"), {"type": "object", "properties": {"w": {}}}]},
                "all": {"type": "array", "contains": ref("Money"), "uniqueItems": True},
                "free": {"not": ref("Money")},
                "list": {"type": "array", "items": when, "uniqueItems": True},
            },
            "patternProperties": {"^p": {"type": "string", "maxLength": 2}},
            "minProperties": 1,
        },
    }
    options: dict[str, Any] = {
        "types": {"Money": OWN, "X.photo": OWN},
        "format_types": {"date-time": OWN},
        "validators": True,
    }
    generated = oxmodel.generate(document(schemas), **options)
    assert sorted((w.location, w.message) for w in generated.warnings) == [
        ("X", f"`patternProperties` is not checked: the type {OWN}"),
        ("X.all", f"`contains` is not checked for the type {OWN}"),
        ("X.either", f"`not` is not checked for the type {OWN}"),
        ("X.free", f"`not` is not checked: the type {OWN}"),
        ("X.one", f"`oneOf` is not checked: the type {OWN}"),
        ("X.when", f"`not` is not checked for the type {OWN}"),
    ]
    models = generated.load()
    for payload in [
        {"photo": "long text"},
        {"photo": [1]},
        {"when": "never"},
        {"when": 1},
        {"either": 5},
        {"one": {"v": 1, "w": 2}},
        {"one": 1},
        {"all": ["x", {"v": 1, "w": 1}]},
        {"free": {"v": 1, "w": 1}},
        {"list": [1, "x"]},
    ]:
        assert takes(models["X"], payload), payload
    # What is not about these values is checked.
    assert not takes(models["X"], {})
    assert not takes(models["X"], {"list": ["x", "x"]})
    assert not takes(models["X"], {"all": []})
    money = Money(1)
    assert models["X"](photo=money, list=[money, money]).list_ == [money, money]


@pytest.mark.parametrize(
    "price",
    [
        ref("Money"),
        ref("Alias"),
        {"allOf": [ref("Money")], "description": "What it costs"},
        {"anyOf": [{"type": "integer"}, ref("Alias")]},
    ],
)
def test_own_types_behind_references_next_to_patterns(price: dict[str, Any]):
    schemas = {
        "Money": {"type": "string"},
        "Alias": ref("Money"),
        "Pet": {
            "type": "object",
            "properties": {"price": price},
            "patternProperties": {"^p": {"type": "string", "maxLength": 2}},
        },
    }
    generated = oxmodel.generate(document(schemas), types={"Money": OWN}, validators=True)
    assert [(warning.location, warning.message) for warning in generated.warnings] == [
        ("Pet", f"`patternProperties` is not checked: the type {OWN}")
    ]
    assert takes(generated.load()["Pet"], {"price": "long text"})


def test_one_of_with_an_own_type():
    integers = [{"type": "integer", "minimum": 0}, {"type": "integer", "maximum": 10}]
    member = {"type": "string", "format": "date"}
    schema = {"type": "array", "contains": {"oneOf": [member, *integers]}}
    models = load({"A": schema}, format_types={"date": OWN}, validators=True)
    assert takes(models.A, [-5])


@pytest.mark.parametrize("path", ["shop._check", "shop.Callable", "shop.Fraction"])
def test_own_types_with_names_of_the_helpers(path: str):
    schema = document({"Pet": {"type": "object", "properties": {"a": {}}}})
    oxmodel.generate(schema, types={"Pet.a": path})
    with pytest.raises(oxmodel.OxmodelError, match="the module needs this name itself"):
        oxmodel.generate(schema, types={"Pet.a": path}, validators=True)


def test_own_types_that_the_helpers_import_too():
    step = {"type": "integer", "multipleOf": 1.5}
    schema = {"type": "object", "properties": {"a": {"type": "string"}, "b": step}}
    options: dict[str, Any] = {"types": {"Pet.a": "fractions.Fraction"}, "validators": True}
    model = load({"Pet": schema}, **options).Pet
    assert model(a="1/3", b=3).a.denominator == 3


# ---- selection, titles, types module


def test_only_what_is_selected_has_checks():
    unique = {"type": "array", "uniqueItems": True}
    schemas = {
        "Pet": {"type": "object", "patternProperties": {"^x": {"type": "integer"}}},
        "Person": {
            "type": "object",
            "properties": {"class": {}, "tags": unique},
            "dependentRequired": {"class": ["tags"]},
        },
        "Named": {"not": ref("Person")},
        "Tag": {"type": "string", "format": "uri", "not": {"format": "uri"}},
    }
    pet = oxmodel.generate(document(schemas), validators=True, only=["Pet"])
    everything = oxmodel.generate(document(schemas), validators=True)
    assert pet.warnings == []
    assert "class_" not in pet.code
    for helper in ("_unique", "_dependent", "_required", "_not", "_is_Person"):
        assert f"def {helper}(" not in pet.code
        assert helper in everything.code
    assert "_all_properties(" in pet.code
    assert not takes(pet.load()["Pet"], {"x": "a"})
    named = oxmodel.generate(document(schemas), validators=True, only=["Named"])
    assert "_is_Person = " in named.code
    assert not takes(named.load()["Named"], {"class": 1, "tags": []})
    tag = oxmodel.generate(document(schemas), validators=True, only=["Tag"])
    assert [warning.location for warning in tag.warnings] == ["Tag"]


def test_warnings_in_a_checked_type_are_about_all_that_use_it():
    tags = {"type": ["array", "null"], "items": {"type": "odd"}, "not": {"const": None}}
    schemas = {
        "Tagged": {
            "type": "object",
            "properties": {"tags": tags},
            "additionalProperties": False,
        },
        "Other": {
            "type": "object",
            "properties": {"x": {}},
            "additionalProperties": {"type": "integer"},
        },
        "Both": {"allOf": [ref("Tagged"), ref("Other")]},
    }
    generated = oxmodel.generate(document(schemas), validators=True, only=["Both"])
    assert [warning.message for warning in generated.warnings] == [
        'unknown type "odd": accepts anything'
    ]


def test_titles_and_examples_next_to_checks():
    tags = {"type": "array", "uniqueItems": True, "title": "Tags", "x-a": 1}
    schemas = {
        "Tags": tags,
        "Pet": {
            "type": "object",
            "title": "A pet",
            "minProperties": 1,
            "properties": {"tags": {**tags, "examples": [["x"]]}, "more": ref("Tags")},
        },
    }
    models = load(schemas, schema_extras=True, validators=True)
    schema = models.Pet.model_json_schema()
    assert schema["title"] == "A pet"
    assert schema["properties"]["tags"]["examples"] == [["x"]]
    assert schema["$defs"]["Tags"] == {"items": {}, "title": "Tags", "type": "array", "x-a": 1}
    assert takes(models.Pet, {"tags": [1], "more": [1]})
    for wrong in ({}, {"tags": [1, 1]}, {"more": [1, 1]}):
        assert not takes(models.Pet, wrong)


def test_checks_in_both_modules(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    schemas = {
        "Tags": {"type": "array", "uniqueItems": True, "items": {"enum": ["a", "b"]}},
        "Pet": {"type": "object", "properties": {"tags": ref("Tags")}, "minProperties": 1},
    }
    options: dict[str, Any] = {"types_module": "checked_shop.types", "enum_classes": True}
    generated = oxmodel.generate(document(schemas), validators=True, **options)
    assert generated.types is not None
    assert "class TagsItem(StrEnum)" in generated.types
    assert "def _unique(" in generated.types
    assert "def _unique(" not in generated.code
    assert "def _min_size(" in generated.code
    assert "def _min_size(" not in generated.types
    package = tmp_path / "checked_shop"
    package.mkdir()
    (package / "types.py").write_text(generated.types)
    (package / "models.py").write_text(generated.code)
    monkeypatch.syspath_prepend(tmp_path)
    model = importlib.import_module("checked_shop.models").Pet
    assert takes(model, {"tags": ["a", "b"]})
    assert not takes(model, {"tags": ["a", "a"]})
    assert not takes(model, {})
