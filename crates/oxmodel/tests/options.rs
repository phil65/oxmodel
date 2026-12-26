//! Options that change what the models look like. `crates/oxmodel-py/tests` checks the behavior.

use oxmodel::{Error, Generated, Options, generate};
use serde_json::{Value, json};

fn run(schemas: &Value, options: &Options) -> Generated {
    let document = json!({"openapi": "3.1.0", "components": {"schemas": schemas}});
    generate(document.to_string().as_bytes(), options).expect("a valid document")
}

fn definitions(code: &str) -> &str {
    let start = ["\nclass ", "\ntype "].iter().filter_map(|s| code.find(s));
    &code[start.min().expect("a definition") + 1..]
}

#[track_caller]
fn check(actual: &str, expected: &str) {
    let expected = expected.trim_start_matches('\n');
    assert!(
        actual == expected,
        "--- expected\n{expected}\n--- actual\n{actual}"
    );
}

fn refer(name: &str) -> Value {
    json!({"$ref": format!("#/components/schemas/{name}")})
}

fn enum_classes() -> Options {
    Options {
        enum_classes: true,
        ..Options::default()
    }
}

#[test]
fn enums_become_classes() {
    let schemas = json!({
        "Color": {"enum": ["red", "light-green", null], "description": "A color."},
        "Level": {"type": "integer", "enum": [0, -1], "x-enum-varnames": ["Off", "mro"]},
        "Mixed": {"enum": [1, "1"]},
        "Single": {"enum": ["one"]},
        "Truth": {"enum": [true, false, "x"]},
        "Large": {"enum": [1, 18_446_744_073_709_551_615_u64]},
        "Model": {"anyOf": [{"type": "string"}, {"enum": ["a", "b"]}]},
        "Car": {
            "type": "object",
            "required": ["color", "gear"],
            "properties": {
                "color": refer("Color"),
                "gear": {"enum": ["", "+1"]},
                "parts": {"type": "array", "items": {"enum": ["x", "y"]}, "default": ["y"]},
                "level": {"allOf": [refer("Level")], "default": -1},
            },
        },
    });
    let generated = run(&schemas, &enum_classes());
    assert!(
        generated
            .code
            .contains("from enum import Enum, IntEnum, StrEnum\n")
    );
    check(
        definitions(&generated.code),
        r#"
class Color(StrEnum):
    """A color."""

    RED = "red"
    LIGHT_GREEN = "light-green"


class Level(IntEnum):
    Off = 0
    mro_ = -1


class Mixed(Enum):
    VALUE_1 = 1
    VALUE_1_2 = "1"


type Single = Literal["one"]

type Truth = Literal[True, False, "x"]

type Large = Literal[1, 18446744073709551615]


class ModelEnum(StrEnum):
    A = "a"
    B = "b"


type Model = str | ModelEnum


class CarGear(StrEnum):
    EMPTY = ""
    PLUS_1 = "+1"


class CarPartsItem(StrEnum):
    X = "x"
    Y = "y"


class Car(BaseModel):
    color: Color | None
    gear: CarGear
    parts: list[CarPartsItem] = [CarPartsItem.Y]
    level: Level = Level.mro_
"#,
    );
    assert_eq!(generated.warnings, []);
}

#[test]
fn enum_classes_that_other_types_could_take_over() {
    let schemas = json!({
        "Mixed": {"enum": [1, "1"]},
        "A": {"type": "object", "properties": {
            "time": {"anyOf": [{"enum": ["12:30", "now"]}, {"type": "string", "format": "time"}]},
            "flag": {"anyOf": [{"type": "boolean"}, refer("Mixed")]},
            "text": {"anyOf": [{"type": "string", "maxLength": 9}, {"enum": [1, 2]}]},
        }},
    });
    check(
        definitions(&run(&schemas, &enum_classes()).code)
            .split_once("class A(")
            .expect("A")
            .1,
        r#"
BaseModel):
    time: Literal[ATime.VALUE_12_30, ATime.NOW] | dt.time | None = None
    flag: bool | Literal[1, "1"] | None = None
    text: Annotated[str, Field(max_length=9)] | AText | None = None
"#,
    );
}

#[test]
fn enum_classes_as_discriminators() {
    let schemas = json!({
        "Kind": {"enum": ["cat", "dog"]},
        "Pet": {"type": "object", "required": ["kind"], "properties": {"kind": refer("Kind")}},
        "Puppy": {"allOf": [refer("Pet"), {"properties": {"age": {"type": "integer"}}}]},
        "Fish": {"type": "object", "required": ["kind"],
                 "properties": {"kind": {"const": "fish"}}},
        "Animal": {"oneOf": [refer("Puppy"), refer("Fish")],
                   "discriminator": {"propertyName": "kind"}},
    });
    let generated = run(&schemas, &enum_classes());
    assert_eq!(generated.warnings, []);
    let code = &generated.code;
    assert!(
        code.contains("class Pet(BaseModel):\n    kind: Literal[Kind.CAT, Kind.DOG]\n"),
        "{code}"
    );
    assert!(code.contains("[Puppy | Fish, Field(discriminator=\"kind\")]"));
}

#[test]
fn one_enum_class_for_one_enum() {
    let direction = json!({"enum": ["asc", "desc"]});
    let schemas = json!({
        "Color": {"enum": ["red", "green"]},
        // Only the type is repeated: still the same colors.
        "Base": {"type": "object", "properties": {"color": refer("Color"), "size": {"enum": [1, 2]}}},
        "Sub": {"allOf": [refer("Base"), {"properties": {
            "color": {"type": "string"}, "sort": direction}}]},
        "Other": {"type": "object", "properties": {
            "sort": direction, "size": {"$ref": "#/components/schemas/Base/properties/size"}}},
        // A name the module needs itself.
        "Enum": {"type": "object", "properties": {"sort": direction}},
    });
    let names = |options: &Options| {
        let code = run(&schemas, options).code;
        let classes = code.lines().filter_map(|line| line.strip_prefix("class "));
        classes
            .map(|line| line.split('(').next().expect("a name").to_string())
            .collect::<Vec<_>>()
    };
    let all = [
        "Color",
        "BaseSize",
        "Base",
        "SubSort",
        "Sub",
        "OtherSort",
        "Other",
        "Enum2Sort",
        "Enum2",
    ];
    assert_eq!(names(&enum_classes()), all);
    let merged = Options {
        merge_classes: true,
        ..enum_classes()
    };
    assert_eq!(
        names(&merged),
        [
            "Color", "BaseSize", "Base", "SubSort", "Sub", "Other", "Enum2"
        ]
    );
    assert!(names(&Options::default()).contains(&"Enum".into()));
}

#[test]
fn enum_classes_in_a_types_module() {
    let schemas = json!({
        "Color": {"enum": ["red", "green"]},
        "Colors": {"type": "array", "items": refer("Color")},
        "Car": {"type": "object", "properties": {
            "colors": {"$ref": "#/components/schemas/Colors", "default": ["red"]},
            "gear": {"enum": ["low", "high"], "default": "low"},
        }},
    });
    let options = Options {
        types_module: Some("shop.types".into()),
        ..enum_classes()
    };
    let generated = run(&schemas, &options);
    check(
        generated.code.split_once("annotations\n\n").expect("one").1,
        r#"
from pydantic import BaseModel
from shop.types import CarGear, Color, Colors


class Car(BaseModel):
    colors: Colors = [Color.RED]
    gear: CarGear = CarGear.LOW
"#,
    );
    let types = generated.types.expect("the other module");
    assert!(types.contains("class CarGear(StrEnum):") && !types.contains("pydantic"));
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let pairs = pairs.iter();
    pairs.map(|(a, b)| ((*a).into(), (*b).into())).collect()
}

#[test]
fn own_types_and_names() {
    let schemas = json!({
        "simple-user": {"type": "object", "required": ["cash"], "properties": {
            "cash": refer("Money"),
            "at": {"type": "string", "format": "date-time", "default": "2024-01-01T00:00:00Z"},
            "size": {"type": ["integer", "null"], "format": "bytes", "minimum": 0},
            // As much as for the usual types, a default has to be valid.
            "until": {"type": "string", "format": "date-time", "default": ""},
        }},
        // This name and that of an imported type are taken.
        "User": {"type": "object", "properties": {"Money": {"type": "string"}}},
        "money": {"type": "object", "properties": {
            "Path": {"type": "string"}, "a.b": {"type": ["string", "null"]}}},
        "Money": {"type": ["object", "null"], "not": {}, "properties": {"units": {"type": "integer"}}},
        "Price": {"allOf": [refer("Money"), {"properties": {"net": {"type": "boolean"}}}]},
        "a.b": {"allOf": [refer("money"), {"properties": {"a.b": {"maxLength": 3}}}]},
    });
    let options = Options {
        names: pairs(&[("simple-user", "User")]),
        types: pairs(&[("Money", "shop.Money"), ("money.a.b", "pathlib.Path")]),
        format_types: pairs(&[
            ("date-time", "datetime.datetime"),
            ("bytes", "shop.Size"),
            ("nope", "shop.Nope"),
        ]),
        ..Options::default()
    };
    let generated = run(&schemas, &options);
    check(
        generated.code.split_once("annotations\n\n").expect("one").1,
        r#"
from datetime import datetime
from pathlib import Path

from pydantic import BaseModel, ConfigDict, Field
from shop import Money, Size


class User(BaseModel):
    cash: Money | None
    at: datetime = Field(default="2024-01-01T00:00:00Z", validate_default=True)
    size: Size | None = None
    until: datetime | None = None


class User2(BaseModel):
    Money: str | None = None


class Money2(BaseModel):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    path: str | None = Field(default=None, alias="Path")
    a_b: Path | None = Field(default=None, alias="a.b")


class Price(BaseModel):
    units: int | None = None
    net: bool | None = None


class AB(Money2):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    a_b: Path | None = Field(default=None, alias="a.b")
"#,
    );
    let names: Vec<_> = generated.names.iter().map(|(key, _)| &**key).collect();
    assert_eq!(names, ["simple-user", "User", "money", "Price", "a.b"]);
    let warnings = generated.warnings.iter().map(ToString::to_string);
    let mut warnings: Vec<_> = warnings.collect();
    warnings.sort();
    assert_eq!(
        warnings,
        [
            "Price: `not` is not checked",
            r#"User.size: limits and pattern next to format "bytes" are not checked"#,
            r#"User.until: default "" does not match the type: left out"#,
            r#"format "nope": no schema has it: its type is not used"#,
        ]
    );
}

#[test]
fn keywords_of_a_schema_with_an_own_type_behind_others() {
    let more = json!({"properties": {"net": {"type": "boolean"}}});
    let schemas = json!({
        "Money": {"type": "object", "not": {}, "properties": {"units": {"type": "integer"}}},
        "Alias": refer("Money"),
        "Single": {"allOf": [refer("Alias")]},
        "Behind": {"allOf": [refer("Alias"), more]},
        "Nested": {"allOf": [{"allOf": [refer("Money")]}, more]},
        "Both": {"allOf": [refer("Single"), more]},
    });
    let options = Options {
        types: pairs(&[("Money", "shop.Money")]),
        ..Options::default()
    };
    let warnings = run(&schemas, &options).warnings;
    let mut warnings: Vec<_> = warnings.iter().map(ToString::to_string).collect();
    warnings.sort();
    let expected = ["Behind", "Both", "Nested"].map(|name| format!("{name}: `not` is not checked"));
    assert_eq!(warnings, expected);
}

#[test]
fn own_types_and_names_that_can_not_be() {
    let schemas = json!({"A": {"type": "object", "properties": {"x": {}}}, "B": {}, "f": {}});
    let document = json!({"openapi": "3.1.0", "components": {"schemas": schemas}}).to_string();
    let error = |names: &[(&str, &str)], types: &[(&str, &str)], formats: &[(&str, &str)]| {
        let options = Options {
            names: pairs(names),
            types: pairs(types),
            format_types: pairs(formats),
            base_class: Some("base.Base".into()),
            enum_classes: true,
            ..Options::default()
        };
        generate(document.as_bytes(), &options).err()
    };
    for (names, types, formats) in [
        (&[("C", "X")][..], &[][..], &[][..]),
        (&[("A.x", "X")], &[], &[]),
        (&[("A", "x")], &[], &[]),
        (&[("A", "X\nimport os")], &[], &[]),
        (&[("A", "None")], &[], &[]),
        (&[("A", "BaseModel")], &[], &[]),
        (&[("A", "StrEnum")], &[], &[]),
        (&[("A", "Base")], &[], &[]),
        (&[("A", "X"), ("B", "X")], &[], &[]),
        (&[("A", "X"), ("A", "Y")], &[], &[]),
        (&[("A", "X")], &[("B", "a.X")], &[]),
        (&[], &[("C", "a.X")], &[]),
        (&[], &[("A.y", "a.X")], &[]),
        (&[], &[("A", "X")], &[]),
        (&[], &[("A", "a.X; import os")], &[]),
        (&[], &[("A", "a.class")], &[]),
        (&[], &[("A", "a.str")], &[]),
        (&[], &[("A", "a.re")], &[]),
        (&[], &[("A", "a.\u{ff26}ield")], &[]),
        (&[], &[("A", "a.X")], &[("date", "b.X")]),
        (&[], &[("A", "other.Base")], &[]),
        (&[], &[], &[("date", "date")]),
    ] {
        let error = error(names, types, formats);
        assert!(
            matches!(error, Some(Error::Own { .. })),
            "{names:?} {types:?} {formats:?}: {error:?}"
        );
    }
    let fine = &[("A", "decimal.Decimal"), ("B", "base.Base")];
    assert!(error(&[], fine, &[("uuid", "uuid.UUID"), ("x", "builtins.str")]).is_none());
}

#[test]
fn a_name_for_a_json_schema_itself() {
    let schema = br##"{"title": "Old", "properties": {"next": {"$ref": "#"}}}"##;
    let mut options = Options {
        names: pairs(&[("#", "Node")]),
        ..Options::default()
    };
    let code = generate(schema, &options).expect("a schema").code;
    assert!(code.ends_with("class Node(BaseModel):\n    next: Node | None = None\n"));
    options.class_name = Some("Other".into());
    assert!(generate(schema, &options).is_err());
}

#[test]
fn only_some_schemas() {
    let items = json!({"type": "array", "items": {"type": "array", "uniqueItems": true}});
    let schemas = json!({
        "pet": {"type": "object", "properties": {"tag": {"properties": {"a": {}}}, "x": items}},
        "Pet": {"type": "object", "not": {}, "properties": {"y": {"type": "string"}}},
        // Both are taken apart, and what is inside of `x` has been seen in the first.
        "Both": {"allOf": [refer("pet"), refer("Pet")]},
        "Kind": {"enum": ["a", "b"]},
        "Kinds": {"type": "array", "items": refer("Kind")},
    });
    let only = |keys: &[&str]| {
        let options = Options {
            only: keys.iter().map(ToString::to_string).collect(),
            ..Options::default()
        };
        let generated = run(&schemas, &options);
        let warnings = generated.warnings.iter().map(ToString::to_string);
        (
            generated.code,
            generated.names,
            warnings.collect::<Vec<_>>(),
        )
    };
    // It keeps the name it has next to `Pet`.
    let (code, names, warnings) = only(&["pet"]);
    assert!(code.contains("class Pet2(BaseModel):\n    tag: Pet2Tag"));
    assert!(!code.contains("Pet(") && !code.contains("Both") && !code.contains("Kind"));
    assert_eq!(names, pairs(&[("pet", "Pet2")]));
    assert_eq!(warnings, ["Pet2.x[]: `uniqueItems` is not checked"]);

    let (code, names, warnings) = only(&["Both"]);
    assert!(
        code.contains("class Both(BaseModel):\n    tag: Pet2Tag"),
        "{code}"
    );
    assert!(!code.contains("class Pet2("));
    assert_eq!(names, pairs(&[("Both", "Both")]));
    // The same place in the schema, under the name it was found first.
    assert_eq!(warnings, ["Pet2.x[]: `uniqueItems` is not checked"]);

    let (code, names, warnings) = only(&["Kinds", "Kind"]);
    check(
        definitions(&code),
        "type Kind = Literal[\"a\", \"b\"]\n\ntype Kinds = list[Kind]\n",
    );
    assert_eq!(names, pairs(&[("Kind", "Kind"), ("Kinds", "Kinds")]));
    assert!(warnings.is_empty() && !code.contains("BaseModel"));
}

#[test]
fn only_some_paths() {
    let content = |schema: Value| json!({"content": {"application/json": {"schema": schema}}});
    let inline = |name: &str| json!({"type": "object", "properties": {name: {"type": "string"}}});
    let filter = json!({"name": "filter", "in": "query", "schema": inline("f")});
    let bad = json!({"name": "x", "in": "nowhere"});
    let document = json!({
        "openapi": "3.1.0",
        "components": {
            "schemas": {"Pet": inline("name"), "Error": inline("text"), "Shop": inline("open")},
            "responses": {"Failed": content(refer("Error")), "Sold": content(inline("price"))},
            "parameters": {"Filter": filter},
        },
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "parameters": [{"$ref": "#/components/parameters/Filter"}],
                    "responses": {
                        "200": content(json!({"type": "array", "items": refer("Pet")})),
                        "400": {"$ref": "#/components/responses/Failed"},
                    },
                },
            },
            "/pets/{id}": {
                "delete": {
                    "operationId": "sell",
                    "parameters": [{"name": "id", "in": "path", "schema": {"type": "string"}}],
                    "responses": {"200": {"$ref": "#/components/responses/Sold"}},
                },
            },
            "/shop": {
                "get": {"operationId": "shop", "parameters": [bad], "responses": {"200": content(refer("Shop"))}},
                "put": {"operationId": "build", "requestBody": content(refer("Gone"))},
            },
        },
    })
    .to_string();
    let names = |only_paths: &[&str], only: &[&str], operations: bool, parameters: bool| {
        let options = Options {
            operations,
            parameters,
            only: only.iter().map(ToString::to_string).collect(),
            only_paths: only_paths.iter().map(ToString::to_string).collect(),
            ..Options::default()
        };
        generate(document.as_bytes(), &options).map(|generated| {
            let names = generated.names.into_iter().map(|(_, name)| name);
            (names.collect::<Vec<_>>(), generated.warnings.len())
        })
    };
    let expect = |names: &[&str], warnings| {
        let names: Vec<String> = names.iter().map(ToString::to_string).collect();
        (names, warnings)
    };
    let pets = ["Pet", "Error", "ListPetsResponse"];
    assert_eq!(
        names(&["/pets"], &[], true, false).unwrap(),
        expect(&pets, 0)
    );
    assert_eq!(
        names(&["/pets/*"], &[], true, true).unwrap(),
        expect(&["SoldResponse", "SellPath"], 0)
    );
    assert_eq!(
        names(&["/pets"], &["Shop"], false, true).unwrap(),
        expect(&["Shop", "FilterParameter", "ListPetsQuery"], 0)
    );
    // `nowhere` and the schema that is not there.
    assert_eq!(
        names(&["/shop"], &[], true, true).unwrap(),
        expect(&["Shop"], 2)
    );
    let key = "#/paths/~1pets~1{id}/delete/parameters/path";
    assert_eq!(
        names(&[], &[key], true, true).unwrap(),
        expect(&["SellPath"], 0)
    );
    for error in [
        names(&["/pet"], &[], true, false),
        names(&["/pets"], &[], false, false),
        names(&[], &[key], true, false),
        names(&[], &["pet"], false, false),
    ] {
        assert!(matches!(error, Err(Error::Selection(..))), "{error:?}");
    }
}

#[test]
fn a_selection_of_merged_classes() {
    let same = json!({"type": "object", "not": {}, "properties": {"a": {"type": "string"}}});
    let schemas = json!({
        "First": {"type": "object", "properties": {"x": same}},
        "Other": {"type": "object", "properties": {"some": same, "b": {"type": "string"}}},
        "Last": {"type": "object", "properties": {"c": {"type": "string"}}},
    });
    let options = Options {
        merge_classes: true,
        only: vec!["Other".into()],
        ..Options::default()
    };
    let generated = run(&schemas, &options);
    let classes = ["class FirstX(", "class Other("];
    assert!(classes.iter().all(|class| generated.code.contains(class)));
    assert_eq!(generated.code.matches("class ").count(), 2);
    assert_eq!(generated.names, pairs(&[("Other", "Other")]));
    assert!(!generated.warnings.is_empty());
}

#[test]
fn schema_extras() {
    let schemas = json!({
        "Base": {
            "title": "The base",
            "type": "object",
            "deprecated": true,
            "x-tag": {"a": [1.5, null, true]},
            "properties": {
                "id": {
                    "type": "integer",
                    "title": "Id",
                    "description": "The id.",
                    "examples": [1, 2],
                    "x-order": 1,
                },
            },
        },
        "Child": {"allOf": [refer("Base"), {
            "type": "object",
            "properties": {
                "name": {"type": "string", "title": "it's", "example": "\"\"\"\n+", "deprecated": true},
            },
        }]},
        "Code": {"type": "string", "title": "A code", "example": "abc", "deprecated": true},
        "Grand": {"title": "Grand", "allOf": [refer("Child"), {
            "properties": {"z": {"$ref": "#/components/schemas/Code", "title": "Z", "x-z": 0}},
        }]},
        "Same": refer("Code"),
    });
    let options = Options {
        schema_extras: true,
        ..Options::default()
    };
    let generated = run(&schemas, &options);
    assert!(generated.warnings.is_empty(), "{:?}", generated.warnings);
    check(
        definitions(&generated.code),
        r#"
class Base(BaseModel):
    model_config = ConfigDict(
        title="The base",
        json_schema_extra={"deprecated": True, "x-tag": {"a": [1.5, None, True]}},
    )

    id: int | None = Field(
        default=None,
        title="Id",
        description="The id.",
        examples=[1, 2],
        json_schema_extra={"x-order": 1},
    )


class Child(Base):
    model_config = ConfigDict(title=None, json_schema_extra=None)

    name: str | None = Field(
        default=None, deprecated=True, title="it's", examples=['"""\n+']
    )


type Code = Annotated[
    str,
    Field(title="A code", json_schema_extra={"examples": ["abc"], "deprecated": True}),
]


class Grand(Child):
    model_config = ConfigDict(title="Grand", json_schema_extra=None)

    z: Code | None = Field(default=None, title="Z", json_schema_extra={"x-z": 0})


type Same = Code
"#,
    );
    let without = run(&schemas, &Options::default()).code;
    for extra in ["title", "examples", "json_schema_extra", "x-"] {
        assert!(!without.contains(extra), "{extra} in {without}");
    }
}

#[test]
fn schema_extras_of_parameters_and_merged_classes() {
    let part = |title: &str| json!({"type": "object", "title": title, "properties": {"a": {}}});
    let document = json!({
        "openapi": "3.0.3",
        "components": {
            "examples": {"Two": {"value": "y"}},
            "schemas": {"Outer": {"type": "object", "properties": {
                "first": part("One"), "second": part("One"), "third": part("Three"),
            }}},
        },
        "paths": {"/a": {"get": {"parameters": [
            {
                "name": "q",
                "in": "query",
                "x-p": 1,
                "schema": {"type": "string", "title": "Q", "example": "not this one"},
                "examples": {
                    "one": {"value": "x"},
                    "two": {"$ref": "#/components/examples/Two"},
                    "three": {"externalValue": "https://example.com"},
                },
            },
        ]}}},
    });
    let options = Options {
        schema_extras: true,
        merge_classes: true,
        parameters: true,
        ..Options::default()
    };
    let generated = generate(document.to_string().as_bytes(), &options).expect("a valid document");
    assert!(
        generated.code.contains(
            r#"
    q: str | None = Field(
        default=None, title="Q", examples=["x", "y"], json_schema_extra={"x-p": 1}
    )
"#
        ),
        "{}",
        generated.code
    );
    let classes = generated.code.matches("\nclass ").count();
    assert_eq!(classes, 4, "{}", generated.code);
}
