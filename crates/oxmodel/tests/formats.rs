//! Avro, GraphQL, Protobuf and examples. `scripts/formats.py` compares the models with the libraries
//! for these formats.

use oxmodel::{Error, Generated, InputFormat, LoadError, Loaded, Options, generate, generate_with};
use serde_json::json;

fn run(source: &str, format: InputFormat) -> Generated {
    let options = Options {
        input_format: Some(format),
        ..Options::default()
    };
    generate(source.as_bytes(), &options).expect("a valid document")
}

fn body(generated: &Generated) -> &str {
    let code = &generated.code;
    let start = ["\nclass ", "\ntype "].iter().filter_map(|s| code.find(s));
    &code[start.min().expect("a definition") + 1..]
}

fn warnings(generated: &Generated) -> Vec<String> {
    generated.warnings.iter().map(ToString::to_string).collect()
}

fn error(source: &str, format: InputFormat) -> String {
    let options = Options {
        input_format: Some(format),
        ..Options::default()
    };
    let error = generate(source.as_bytes(), &options).expect_err("not a valid document");
    error.to_string()
}

#[track_caller]
fn check(actual: &str, expected: &str) {
    let expected = expected.trim_start_matches('\n');
    assert!(
        actual == expected,
        "--- expected\n{expected}\n--- actual\n{actual}"
    );
}

#[test]
fn avro_records() {
    let schema = json!({
        "type": "record", "name": "Order", "namespace": "com.shop", "doc": "An order.",
        "fields": [
            {"name": "id", "type": {"type": "string", "logicalType": "uuid"}},
            {"name": "state", "type": {"type": "enum", "name": "State", "symbols": ["NEW", "PAID"]}, "default": "NEW"},
            {"name": "local", "type": {"type": "long", "logicalType": "local-timestamp-millis"}},
            {"name": "day", "type": ["null", {"type": "int", "logicalType": "date"}], "default": null, "doc": "Of delivery."},
            {"name": "odd", "type": {"type": "string", "logicalType": "date"}},
            {"name": "raw", "type": "bytes", "default": "\u{ff}"},
            {"name": "parent", "type": ["null", "Order"]},
            {"name": "pay", "type": [
                {"type": "record", "name": "Card", "fields": [{"name": "number", "type": "long"}]},
                {"type": "record", "name": "com.other.State", "fields": []},
            ]},
            {"name": "tags", "type": {"type": "map", "values": {"type": "array", "items": "int"}}},
            {"name": "gone", "type": "com.other.Gone"},
        ],
    });
    let generated = run(&schema.to_string(), InputFormat::Avro);
    check(
        body(&generated),
        r#"
type ComShopState = Literal["NEW", "PAID"]


class Card(BaseModel):
    number: int


class ComOtherState(BaseModel):
    model_config = ConfigDict(extra="allow")


class Order(BaseModel):
    """An order."""

    id: UUID
    state: ComShopState = "NEW"
    local: datetime
    day: dt.date | None = Field(default=None, description="Of delivery.")
    odd: str
    raw: bytes | None = None
    parent: Order | None
    pay: Card | ComOtherState
    tags: dict[str, list[int]]
    gone: Any
"#,
    );
    assert_eq!(
        warnings(&generated),
        [
            "Order.raw: the default is left out: it has bytes above 127",
            "Order.gone: unknown type \"com.other.Gone\": accepts anything",
        ]
    );
    let keys: Vec<&str> = generated.names.iter().map(|(key, _)| &**key).collect();
    assert_eq!(keys, ["Order", "com.shop.State", "Card", "com.other.State"]);
}

const GRAPHQL: &str = r#"
schema { query: Root }
"When."
scalar Time @specifiedBy(url: "https://a.example")
directive @auth(role: String = "x") repeatable on FIELD_DEFINITION | OBJECT
interface Node { id: ID! }
"""
A pet.
"""
type Pet implements Node & Named @auth(role: "a") {
  id: ID! # no description
  "Its name."
  name(upper: Boolean = false, in: [Int!] = [1, 2]): String!
  born: Time
  tags: [String]!
  kind: Kind @deprecated(reason: "no")
}
interface Named { name: String! }
type Owner implements Node { id: ID!, pets: [Pet!] }
union Found = | Pet | Owner
enum Kind { "Meow" CAT, DOG @deprecated }
type Root { node(id: ID!): Node!, named: Named, search: [Found!]! }
input Filter @oneOf { kind: Kind, name: String }
input Page { limit: Int! = 20, kinds: [Kind!] = [DOG], filter: Filter! }
extend type Owner { email: String }
"#;

#[test]
fn graphql_schemas() {
    let generated = run(GRAPHQL, InputFormat::GraphQl);
    check(
        body(&generated),
        r#"
type Time = Any
"""When."""

type Kind = Literal["CAT", "DOG"]
"""- `CAT`: Meow"""


class Pet(BaseModel):
    """A pet."""

    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    typename: Literal["Pet"] | None = Field(default=None, alias="__typename")
    id: str
    name: str = Field(description="Its name.")
    born: Time | None = None
    tags: list[str | None]
    kind: Kind | None = Field(default=None, deprecated=True)


class Owner(BaseModel):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    typename: Literal["Owner"] | None = Field(default=None, alias="__typename")
    id: str
    pets: list[Pet] | None = None
    email: str | None = None


type Node = Pet | Owner

type Named = Pet

type Found = Pet | Owner


class Root(BaseModel):
    node: Node | None = None
    named: Named | None = None
    search: list[Found] | None = None


class Filter(BaseModel):
    kind: Kind | None = None
    name: str | None = None


class Page(BaseModel):
    limit: int = 20
    kinds: list[Kind] | None = ["DOG"]
    filter: Filter
"#,
    );
    assert_eq!(
        warnings(&generated),
        [
            "Filter: the number of properties is not checked",
            "Time: a scalar without a known type: accepts anything",
        ]
    );
}

const PROTO: &str = r#"
// License

syntax = "proto3";
package shop.v1;
import "google/protobuf/timestamp.proto";
import "shop/common/money.proto";
/* An order.
 * Second line. */
message Order {
  // Its number.
  int64 order_id = 1;
  optional string note = 2; // Free text.
  repeated Item items = 3 [deprecated = true];
  map<string, common.Money> prices = 4;
  google.protobuf.Timestamp created_at = 5;
  oneof payment { string card = 8; Item.Kind voucher = 9; }
  bytes raw_data = 11 [json_name = "blob"];
  reserved 20 to 30, 40; reserved "x";
  message Item { enum Kind { NONE = 0; BIG = 0x1; } Kind kind = 2; Gone gone = 3; }
}
service Orders { rpc Get (Order) returns (stream Order) { option deprecated = true; } }
"#;

#[test]
fn protobuf_messages() {
    let options = Options {
        source_name: Some("order.proto".into()),
        location: Some("file:///repo/shop/v1/order.proto".into()),
        ..Options::default()
    };
    let mut asked = Vec::new();
    let mut loader = |uri: &str| {
        asked.push(String::from(uri));
        if uri != "file:///repo/shop/common/money.proto" {
            return Err(LoadError::Missing);
        }
        let content = "syntax = 'proto3'; package shop.common; message Money { int64 units = 1; } message Unused {}";
        Ok(Loaded {
            content: content.into(),
            location: None,
        })
    };
    let generated = generate_with(PROTO.as_bytes(), &options, &mut loader).unwrap();
    check(
        body(&generated),
        r#"
type OrderItemKind = Literal["NONE", "BIG"]


class OrderItem(BaseModel):
    kind: OrderItemKind | int | None = "NONE"
    gone: Any = None


class Money(BaseModel):
    units: int | None = 0


class Order(BaseModel):
    """An order.
    Second line."""

    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    order_id: int | None = Field(default=0, alias="orderId", description="Its number.")
    note: str | None = Field(default=None, description="Free text.")
    items: list[OrderItem] | None = Field(default=[], deprecated=True)
    prices: dict[str, Money] | None = {}
    created_at: AwareDatetime | None = Field(default=None, alias="createdAt")
    card: str | None = None
    voucher: OrderItemKind | int | None = None
    raw_data: Base64Bytes | None = Field(default=None, alias="blob")
"#,
    );
    assert_eq!(
        warnings(&generated),
        [
            "Order: oneof \"payment\" is not checked: only one of `card`, `voucher` can be set",
            "OrderItem.gone: unknown type \"Gone\": accepts anything",
        ]
    );
    assert_eq!(asked.len(), 3, "{asked:?}");
}

#[test]
fn old_protobuf_and_editions() {
    let old = r#"
        syntax = "proto2";
        message Old {
          required string name = 1;
          optional int32 n = 2 [default = -0x10, deprecated = true];
          repeated group Result = 4 { required string url = 1; }
          extensions 100 to max;
        }
        extend Old { optional int32 more = 100; }"#;
    let generated = run(old, InputFormat::Protobuf);
    check(
        body(&generated),
        r"
class OldResult(BaseModel):
    url: str


class Old(BaseModel):
    name: str
    n: int | None = Field(default=-16, deprecated=True)
    result: list[OldResult] | None = []
",
    );
    assert_eq!(
        warnings(&generated),
        ["extend Old: the fields it adds are left out"]
    );
    let edition = r#"
        edition = "2024";
        option features.field_presence = IMPLICIT;
        export message New { int32 a = 1; int32 b = 2 [features.field_presence = EXPLICIT]; }"#;
    check(
        body(&run(edition, InputFormat::Protobuf)),
        r"
class New(BaseModel):
    a: int | None = 0
    b: int | None = None
",
    );
}

#[test]
fn imports_stay_inside_of_their_folder() {
    for path in [
        "/etc/passwd",
        "../x.proto",
        "file:///x.proto",
        "a\\\\b.proto",
        "a//b",
    ] {
        let source = format!("import \"{path}\"; message A {{ B b = 1; }}");
        let options = Options {
            input_format: Some(InputFormat::Protobuf),
            location: Some("file:///repo/a.proto".into()),
            ..Options::default()
        };
        let mut loader = |uri: &str| panic!("asked for {uri}");
        let generated = generate_with(source.as_bytes(), &options, &mut loader).unwrap();
        let problem = "not a path in the folder of the imports: left out";
        assert!(warnings(&generated)[1].ends_with(problem), "{path}");
    }
}

#[test]
fn examples() {
    let lines = r#"
{"id": 1, "at": "2024-01-01T10:00:00Z", "day": "2024-01-01", "score": 1, "tags": ["a"], "by": {"12": {"n": 1}, "13": {"n": 2}}, "none": null}
{"id": 2, "at": "2024-01-02T10:00:00Z", "day": "soon", "score": 1.5, "tags": [], "by": {}, "none": null, "more": [1, "x", null]}
"#;
    let generated = run(lines, InputFormat::Example);
    check(
        body(&generated),
        r"
class ModelByValue(BaseModel):
    n: int


class Model(BaseModel):
    id: int
    at: AwareDatetime
    day: str
    score: float
    tags: list[str]
    by: dict[str, ModelByValue]
    none: Any
    more: list[int | str | None] | None = None
",
    );
    assert_eq!(warnings(&generated), [""; 0]);
    let yaml = run("- a: 1\n- a: 2\n  b: x\n", InputFormat::Example);
    assert!(yaml.code.contains("b: str | None = None"), "{}", yaml.code);
}

#[test]
fn mistakes() {
    for (source, format, expected) in [
        (
            "type A {\n  a: }",
            InputFormat::GraphQl,
            "invalid GraphQL, line 2: expected a name, found `}`",
        ),
        (
            "query { a }",
            InputFormat::GraphQl,
            "invalid GraphQL, line 1: this is a document with operations, not a schema",
        ),
        (
            "type A { a: Int } type A { b: Int }",
            InputFormat::GraphQl,
            "invalid GraphQL, line 1: `A` is defined twice",
        ),
        (
            "\"\"\"x",
            InputFormat::GraphQl,
            "invalid GraphQL, line 1: a string without an end",
        ),
        (
            "message A {",
            InputFormat::Protobuf,
            "invalid Protobuf, line 1: expected a name, found the end",
        ),
        (
            "message A { int32 a = x; }",
            InputFormat::Protobuf,
            "invalid Protobuf, line 1: expected the number of the field",
        ),
        (
            "/* x",
            InputFormat::Protobuf,
            "invalid Protobuf, line 1: a comment without an end",
        ),
        (
            "{\"type\": \"record\"}",
            InputFormat::Avro,
            "invalid Avro schema: a type `record` without a name",
        ),
        (
            "{\"a\": 1}",
            InputFormat::Avro,
            "invalid Avro schema: an object without `type` is no schema",
        ),
        (
            "\"int\"",
            InputFormat::Avro,
            "not an OpenAPI document or JSON Schema: there are no types in it",
        ),
    ] {
        assert_eq!(error(source, format), expected);
    }
    let options = Options {
        source_name: Some("a.GQL".into()),
        class_name: Some("A".into()),
        ..Options::default()
    };
    let error = generate(b"type A { a: Int }", &options);
    assert!(matches!(error, Err(Error::ClassName(..))));
}
