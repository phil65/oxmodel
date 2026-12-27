//! Classes for the parameters of operations.

use oxmodel::{Generated, LoadError, Loaded, Options, generate, generate_with};
use serde_json::{Value, json};

fn options() -> Options {
    Options {
        parameters: true,
        ..Options::default()
    }
}

fn run(document: &Value) -> Generated {
    generate(document.to_string().as_bytes(), &options()).expect("a valid document")
}

fn body(generated: &Generated) -> &str {
    let code = &generated.code;
    let start = ["\nclass ", "\ntype "].iter().filter_map(|s| code.find(s));
    &code[start.min().expect("a definition") + 1..]
}

fn warnings(generated: &Generated) -> Vec<String> {
    generated.warnings.iter().map(ToString::to_string).collect()
}

fn names(generated: &Generated) -> Vec<(&str, &str)> {
    let names = generated.names.iter();
    names.map(|(a, b)| (a.as_str(), b.as_str())).collect()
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
fn a_class_for_each_place() {
    let document = json!({
        "openapi": "3.1.0",
        "paths": {"/pets/{petId}": {
            "parameters": [
                {"name": "petId", "in": "path", "required": true, "schema": {"type": "string", "format": "uuid"}},
                {"name": "limit", "in": "query", "schema": {"type": "string"}},
                {"name": "X-Trace", "in": "header", "schema": {"type": "string"}},
            ],
            "get": {
                "operationId": "getPet",
                "parameters": [
                    {"$ref": "#/components/parameters/Limit"},
                    {"name": "filter[kind]", "in": "query", "required": true, "description": "Only these.",
                     "schema": {"type": "array", "items": {"enum": ["cat", "dog"]}, "description": "Kinds."}},
                    {"name": "old", "in": "query", "deprecated": true, "schema": {"type": "boolean"}},
                    {"name": "x-trace", "in": "header", "required": true, "schema": {"type": "integer"}},
                    {"name": "Authorization", "in": "header", "schema": {"type": "string"}},
                    {"name": "session", "in": "cookie", "schema": {"type": "string"}},
                ],
            },
            "delete": {},
        }},
        "components": {"parameters": {"Limit": {
            "name": "limit", "in": "query", "description": "How many.",
            "schema": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20},
        }}},
    });
    let generated = run(&document);
    check(
        body(&generated),
        r#"
class GetPetQuery(BaseModel):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    limit: Annotated[int, Field(ge=1, le=100)] = Field(
        default=20, description="How many."
    )
    filter_kind: list[Literal["cat", "dog"]] = Field(
        alias="filter[kind]", description="Only these."
    )
    old: bool | None = Field(default=None, deprecated=True)


class GetPetPath(BaseModel):
    petId: UUID


class GetPetHeaders(BaseModel):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    x_trace: int = Field(alias="x-trace")


class GetPetCookies(BaseModel):
    session: str | None = None


class DeletePetsPetIdQuery(BaseModel):
    limit: str | None = None


class DeletePetsPetIdPath(BaseModel):
    petId: UUID


class DeletePetsPetIdHeaders(BaseModel):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    X_Trace: str | None = Field(default=None, alias="X-Trace")
"#,
    );
    assert_eq!(
        names(&generated)[..2],
        [
            (
                "#/paths/~1pets~1{petId}/get/parameters/query",
                "GetPetQuery"
            ),
            ("#/paths/~1pets~1{petId}/get/parameters/path", "GetPetPath"),
        ]
    );
    assert_eq!(warnings(&generated), [""; 0]);
    // Only with the option.
    assert!(generate(document.to_string().as_bytes(), &Options::default()).is_err());
}

#[test]
fn shared_parameters_have_one_class() {
    let filter = json!({"type": "object", "properties": {"kind": {"type": "string"}}});
    let list = |id: &str| {
        json!({"operationId": id, "parameters": [
            {"$ref": "#/components/parameters/Filter"},
            {"$ref": "#/components/parameters/Page"},
            {"name": "own", "in": "query", "content": {"application/json": {"schema": filter}}},
        ]})
    };
    let document = json!({
        "openapi": "3.0.3",
        "paths": {
            "/a": {"get": list("listA"), "head": list("headA"), "parameters": [
                {"name": "deep", "in": "query", "schema": {"type": "array", "items": filter}},
            ]},
        },
        "components": {
            "parameters": {
                "Filter": {"name": "filter", "in": "query", "content": {"application/json": {"schema": filter}}},
                "Page": {"name": "page", "in": "query", "description": "Which.", "schema": {"$ref": "#/components/schemas/Page"}},
            },
            "schemas": {
                "Page": {"type": "object", "properties": {"number": {"type": "integer"}}},
                "ListAQuery": {"type": "string"},
            },
        },
    });
    let generated = run(&document);
    let code = body(&generated);
    let query = r#"
    deep: ADeepParameter | None = None
    filter: FilterParameter | None = None
    page: Page | None = Field(default=None, description="Which.")
"#;
    for name in ["ListA", "HeadA"] {
        let number = if name == "ListA" { "2" } else { "" };
        let class = format!(
            "class {name}Query{number}(BaseModel):{query}    own: {name}Query{number}Own | None = None\n"
        );
        assert!(code.contains(&class), "{class}\n{code}");
    }
    assert_eq!(code.matches("\nclass FilterParameter").count(), 1);
    assert!(code.contains("type ADeepParameter = list[ADeepParameterItem]"));
    assert_eq!(
        names(&generated)[2..4],
        [
            ("#/paths/~1a/parameters/0/schema", "ADeepParameter"),
            (
                "#/components/parameters/Filter/content/application~1json/schema",
                "FilterParameter"
            ),
        ]
    );
}

#[test]
fn parameters_of_swagger() {
    let document = json!({
        "swagger": "2.0",
        "parameters": {"token": {"name": "Authorization", "in": "header", "required": true, "type": "string"}},
        "paths": {"/files": {"post": {"operationId": "upload", "parameters": [
            {"$ref": "#/parameters/token"},
            {"name": "ids", "in": "query", "type": "array", "items": {"type": "integer"}, "collectionFormat": "csv", "maxItems": 5},
            {"name": "sort", "in": "query", "type": "string", "enum": ["up", "down"], "default": "up", "description": "Order."},
            {"name": "file", "in": "formData", "type": "file", "required": true},
            {"name": "note", "in": "formData", "type": "string"},
        ]}, "put": {"operationId": "replace", "parameters": [
            {"name": "body", "in": "body", "schema": {"type": "object", "properties": {"a": {"type": "string"}}}},
        ]}}},
    });
    let generated = run(&document);
    check(
        body(&generated),
        r#"
class UploadQuery(BaseModel):
    ids: Annotated[list[int], Field(max_length=5)] | None = None
    sort: Literal["up", "down"] = Field(default="up", description="Order.")


class UploadHeaders(BaseModel):
    Authorization: str


class UploadBody(BaseModel):
    file: bytes
    note: str | None = None
"#,
    );
    assert_eq!(warnings(&generated), [""; 0]);
}

#[test]
fn parameters_that_can_not_be_read() {
    let document = json!({
        "openapi": "3.2.0",
        "paths": {"/a": {"get": {"parameters": [
            {"$ref": "#/components/parameters/Gone"},
            {"$ref": "gone.yaml"},
            {"name": "all", "in": "fragment", "content": {}},
            {"schema": {}},
            {"name": "no schema", "in": "query"},
        ]}}},
    });
    let generated = run(&document);
    assert_eq!(
        warnings(&generated),
        [
            r##"GetA: unresolvable reference "#/components/parameters/Gone": the parameter is left out"##,
            r#"GetA: parameters in "fragment" are left out"#,
            "GetA: a parameter without `name` or `in` is left out",
            r##"#/paths/~1a/get/parameters/1: external reference "gone.yaml": left out"##,
        ]
    );
    assert!(body(&generated).contains("no_schema: Any = Field("));
}

#[test]
fn parameters_in_other_files() {
    let document = json!({
        "openapi": "3.0.3",
        "paths": {"/v1/pets": {"$ref": "paths/pets.yaml"}, "/v2/pets": {"$ref": "paths/pets.yaml"}},
    });
    let files = |uri: &str| match uri.rsplit('/').next().unwrap() {
        "pets.yaml" => {
            "
parameters: [{$ref: ../parameters.yaml#/Filter}]
get:
  operationId: listPets
  parameters: [{$ref: ../parameters.yaml#/Limit}, {$ref: ../parameters/sort-order.yaml}]
post: {parameters: [{name: dry, in: query, schema: {type: boolean}}]}
"
        }
        "parameters.yaml" => {
            "
Filter: {name: filter, in: query, schema: {properties: {money: {$ref: 'money.yaml'}}}}
Limit: {name: limit, in: query, schema: {type: integer}}
"
        }
        "sort-order.yaml" => {
            "{\"name\": \"sort\", \"in\": \"query\", \"schema\": {\"properties\": {\"by\": {\"type\": \"string\"}}}}"
        }
        "money.yaml" => "type: string",
        _ => "",
    };
    let options = Options {
        location: Some("file:///api/openapi.yaml".into()),
        ..options()
    };
    let generated = generate_with(document.to_string().as_bytes(), &options, &mut |uri| {
        let content = files(uri);
        if content.is_empty() {
            return Err(LoadError::Missing);
        }
        Ok(Loaded {
            content: content.into(),
            location: None,
        })
    })
    .unwrap();
    check(
        body(&generated),
        r"
type Money = str


class FilterParameter(BaseModel):
    money: Money | None = None


class SortOrderParameter(BaseModel):
    by: str | None = None


class ListPetsQuery(BaseModel):
    filter: FilterParameter | None = None
    limit: int | None = None
    sort: SortOrderParameter | None = None


class PostV1PetsQuery(BaseModel):
    filter: FilterParameter | None = None
    dry: bool | None = None
",
    );
    assert_eq!(
        names(&generated),
        [
            ("parameters.yaml#/Filter/schema", "FilterParameter"),
            ("parameters/sort-order.yaml#/schema", "SortOrderParameter"),
            ("#/paths/~1v1~1pets/get/parameters/query", "ListPetsQuery"),
            (
                "#/paths/~1v1~1pets/post/parameters/query",
                "PostV1PetsQuery"
            ),
            ("#/paths/~1v2~1pets/get/parameters/query", "ListPetsQuery"),
            (
                "#/paths/~1v2~1pets/post/parameters/query",
                "PostV1PetsQuery"
            ),
            ("money.yaml", "Money"),
        ]
    );
}

/// An operation with callbacks (one of them shared, and leading back to itself), a method of its
/// own, and responses with headers.
fn subscriptions() -> Value {
    let body = |name: &str| json!({"content": {"application/json": {"schema": {"properties": {name: {"type": "string"}}}}}});
    let missing = json!({"$ref": "#/components/responses/NotFound"});
    json!({
        "openapi": "3.2.0",
        "paths": {"/subs": {
            "post": {
                "operationId": "subscribe",
                "callbacks": {
                    "onData": {"{$request.body#/url}": {
                        "parameters": [{"name": "trace", "in": "header", "schema": {"type": "string"}}],
                        "post": {
                            "parameters": [{"name": "n", "in": "query", "schema": {"type": "integer"}}],
                            "requestBody": body("data"),
                            "responses": {"200": body("ok")},
                        },
                    }},
                    "done": {"$ref": "#/components/callbacks/Finished"},
                },
                "responses": {
                    "201": {"headers": {
                        "Location": {"required": true, "schema": {"type": "string"}},
                        "X-Rate": {"$ref": "#/components/headers/Rate"},
                        "Content-Type": {"schema": {"type": "string"}},
                        "Gone": {"$ref": "#/components/headers/Gone"},
                    }},
                    "404": missing,
                },
            },
            "additionalOperations": {"COPY": {
                "parameters": [{"name": "all", "in": "querystring", "content": {
                    "application/x-www-form-urlencoded": {"schema": {"properties": {"to": {"type": "string"}}, "required": ["to"]}},
                }}],
                "responses": {"404": missing},
            }},
        }},
        "components": {
            "headers": {"Rate": {"description": "Left.", "schema": {"type": "integer"}}},
            "responses": {"NotFound": {"headers": {"Retry": {"schema": {"type": "integer"}}}}},
            "callbacks": {"Finished": {"{$request.body#/url}": {
                "post": {"requestBody": body("id"), "callbacks": {"again": {"$ref": "#/components/callbacks/Finished"}}},
                "put": {"requestBody": body("other")},
            }}},
        },
    })
}

#[test]
fn callbacks_and_other_methods() {
    let options = Options {
        operations: true,
        ..options()
    };
    let document = subscriptions();
    let generated = generate(document.to_string().as_bytes(), &options).unwrap();
    let on_data = "#/paths/~1subs/post/callbacks/onData/{$request.body#~1url}/post";
    let content = "content/application~1json/schema";
    let finished = "#/components/callbacks/Finished/{$request.body#~1url}";
    assert_eq!(
        names(&generated),
        [
            (
                &*format!("{on_data}/requestBody/{content}"),
                "SubscribeOnDataBody"
            ),
            (
                &*format!("{on_data}/responses/200/{content}"),
                "SubscribeOnDataResponse"
            ),
            (
                &*format!("{finished}/put/requestBody/{content}"),
                "FinishedPutBody"
            ),
            (
                &*format!("{finished}/post/requestBody/{content}"),
                "FinishedPostBody"
            ),
            (
                "#/paths/~1subs/additionalOperations/COPY/parameters/querystring",
                "CopySubsQuery"
            ),
            (
                &*format!("{on_data}/parameters/query"),
                "SubscribeOnDataQuery"
            ),
            (
                &*format!("{on_data}/parameters/header"),
                "SubscribeOnDataHeaders"
            ),
        ]
    );
    assert!(
        generated
            .code
            .contains("class CopySubsQuery(BaseModel):\n    to: str\n")
    );
    assert_eq!(warnings(&generated), [""; 0]);
    // They belong to the path with the callback.
    let mut selected = options.clone();
    selected.only_paths = vec!["/subs".into()];
    let selected = generate(document.to_string().as_bytes(), &selected).unwrap();
    assert_eq!(selected.code, generated.code);
}

#[test]
fn headers_of_responses() {
    let options = Options {
        response_headers: true,
        ..Options::default()
    };
    let document = subscriptions();
    let generated = generate(document.to_string().as_bytes(), &options).unwrap();
    check(
        body(&generated),
        r#"
class SubscribeResponseHeaders(BaseModel):
    model_config = ConfigDict(validate_by_name=True, serialize_by_alias=True)

    Location: str
    X_Rate: int | None = Field(default=None, alias="X-Rate", description="Left.")


class NotFoundResponseHeaders(BaseModel):
    Retry: int | None = None
"#,
    );
    let subs = "#/paths/~1subs";
    assert_eq!(
        names(&generated),
        [
            (
                &*format!("{subs}/post/responses/201/headers"),
                "SubscribeResponseHeaders"
            ),
            (
                &*format!("{subs}/post/responses/404/headers"),
                "NotFoundResponseHeaders"
            ),
            (
                &*format!("{subs}/additionalOperations/COPY/responses/404/headers"),
                "NotFoundResponseHeaders"
            ),
        ]
    );
    assert_eq!(
        warnings(&generated),
        ["Subscribe: unresolvable reference \"#/components/headers/Gone\": the header is left out"]
    );
    let mut selected = options.clone();
    selected.only_paths = vec!["/subs".into()];
    let selected = generate(document.to_string().as_bytes(), &selected).unwrap();
    assert_eq!(selected.code, generated.code);

    let old = json!({"swagger": "2.0", "paths": {"/a": {"get": {"responses": {"404": {"headers": {
        "X-Rate": {"type": "integer", "minimum": 0},
    }}}}}}});
    let old = generate(old.to_string().as_bytes(), &options).unwrap();
    assert!(
        old.code
            .contains("class GetAResponse404Headers(BaseModel):")
    );
    assert!(old.code.contains("Annotated[int, Field(ge=0)]"));
}
