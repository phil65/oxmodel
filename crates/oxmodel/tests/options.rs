//! Options that change what the models look like. `crates/oxmodel-py/tests` checks the behavior.

use oxmodel::{Generated, Options, generate};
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
