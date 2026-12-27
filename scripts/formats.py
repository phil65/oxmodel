"""Check the models for Avro, GraphQL and Protobuf with data from the libraries for these formats.

The libraries make random data from a schema, and the models have to accept it and give it back.

    uv run --project crates/oxmodel-py --group formats python scripts/formats.py \
        scripts/samples/*.* --seconds 10
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import random
import sys
import tempfile
import time
import uuid
from decimal import Decimal
from io import BytesIO
from pathlib import Path
from typing import TYPE_CHECKING, Any

import oxmodel
from pydantic import TypeAdapter, ValidationError

if TYPE_CHECKING:
    from collections.abc import Callable, Iterator

MAX_DEPTH = 4
type Case = tuple[str, Any, Callable[[Any], bool]]
"""The key of a type, a value of it, and whether something is the same value."""


# ---- Avro


def avro_value(schema: Any, named: dict[str, Any], rng: random.Random, depth: int = 0) -> Any:
    if isinstance(schema, str):
        schema = named.get(schema, {"type": schema})
    if isinstance(schema, list):
        deep = depth > MAX_DEPTH and "null" in schema
        return None if deep else avro_value(rng.choice(schema), named, rng, depth + 1)
    moment = dt.datetime(2024, 1, 1, tzinfo=dt.UTC) + dt.timedelta(milliseconds=rng.getrandbits(36))
    match schema.get("logicalType"):
        case "date":
            return moment.date()
        case "time-millis" | "time-micros":
            return moment.time()
        case "timestamp-millis" | "timestamp-micros":
            return moment
        case "local-timestamp-millis" | "local-timestamp-micros":
            return moment.replace(tzinfo=None)
        case "uuid":
            return uuid.UUID(int=rng.getrandbits(128))
        case "decimal":
            digits = rng.randrange(10 ** min(schema["precision"], 9))
            return Decimal(digits).scaleb(-schema.get("scale", 0))
    count = 0 if depth > MAX_DEPTH else rng.randrange(3)
    match schema["type"]:
        case "record" | "error":
            fields = schema["fields"]
            return {f["name"]: avro_value(f["type"], named, rng, depth + 1) for f in fields}
        case "array":
            return [avro_value(schema["items"], named, rng, depth + 1) for _ in range(count)]
        case "map":
            keys = [f"key {i}" for i in range(count)]
            return {key: avro_value(schema["values"], named, rng, depth + 1) for key in keys}
        case "enum":
            return rng.choice(schema["symbols"])
        case "fixed":
            return rng.randbytes(schema["size"])
        case "null":
            return None
        case "boolean":
            return rng.random() < 0.5
        case "int":
            return rng.randint(-(2**31), 2**31 - 1)
        case "long":
            return rng.randint(-(2**63), 2**63 - 1)
        case "float":
            return rng.randrange(1000) / 8
        case "double":
            return rng.random()
        case "bytes":
            return rng.randbytes(rng.randrange(5))
        case "string":
            return rng.choice(["", "text", "é 名前", "12"])
        case inner:
            return avro_value(inner, named, rng, depth)


def avro(path: Path, rng: random.Random) -> Iterator[Case]:
    import fastavro

    named: dict[str, Any] = {}
    parsed = fastavro.parse_schema(json.loads(path.read_text(encoding="utf-8")), named)
    keys = oxmodel.generate(path).names
    # The names of the schema in the library are full ones.
    names = [(full.rsplit(".", 1)[-1], full) for full in named]
    names = [(short if short in keys else full, full) for short, full in names]
    del parsed
    while True:
        for key, full in names:
            schema = {**named[full], "__named_schemas": named, "__fastavro_parsed": True}
            buffer = BytesIO()
            try:
                fastavro.schemaless_writer(buffer, schema, avro_value(named[full], named, rng))
            except RecursionError:
                continue
            buffer.seek(0)
            value = fastavro.schemaless_reader(buffer, schema, None)
            yield key, value, lambda other, value=value: other == value


# ---- GraphQL


def graphql(path: Path, rng: random.Random) -> Iterator[Case]:
    import graphql as gql

    schema = gql.build_schema(path.read_text(encoding="utf-8"))

    def scalar(name: str) -> Any:
        match name:
            case "Int":
                return rng.randint(-(2**31), 2**31 - 1)
            case "Float":
                return rng.randrange(1000) / 8
            case "Boolean":
                return rng.random() < 0.5
            case "String" | "ID":
                return rng.choice(["", "text", "12"])
        return rng.choice(["text", 1, {"a": [1]}])

    def value(ty: Any, depth: int, *, abstract: bool = False) -> Any:
        if isinstance(ty, gql.GraphQLNonNull):
            return value(ty.of_type, depth)
        if rng.random() < 0.2 or depth > MAX_DEPTH:
            return None
        return not_null(ty, depth, abstract=abstract)

    def full(ty: Any, depth: int, *, abstract: bool = False) -> Any:
        """Make a value where `null` is not allowed."""
        if isinstance(ty, gql.GraphQLNonNull):
            return not_null(ty.of_type, depth, abstract=abstract)
        return value(ty, depth, abstract=abstract)

    def not_null(ty: Any, depth: int, *, abstract: bool = False) -> Any:
        if isinstance(ty, gql.GraphQLList):
            count = 0 if depth > MAX_DEPTH else rng.randrange(3)
            return [full(ty.of_type, depth + 1) for _ in range(count)]
        if isinstance(ty, gql.GraphQLEnumType):
            return rng.choice(list(ty.values))
        if isinstance(ty, gql.GraphQLScalarType):
            return scalar(ty.name)
        if isinstance(ty, gql.GraphQLInputObjectType):
            fields = {name: field.type for name, field in ty.fields.items()}
            if ty.is_one_of:
                name = rng.choice(list(fields))
                return {name: not_null(fields[name], depth + 1)}
        elif isinstance(ty, gql.GraphQLObjectType):
            fields = {name: field.type for name, field in ty.fields.items()}
        else:
            member = rng.choice(list(schema.get_possible_types(ty)))
            return not_null(member, depth, abstract=True)
        if depth > 30:
            raise RecursionError
        nullable = {n for n, f in fields.items() if not isinstance(f, gql.GraphQLNonNull)}
        left_out = {name for name in nullable if rng.random() < (0.3 + depth / 5)}
        out = {n: full(f, depth + 1) for n, f in fields.items() if n not in left_out}
        # Without its name, one type can look like another.
        return ({"__typename": ty.name} if abstract else {}) | out

    composite = (
        gql.GraphQLObjectType,
        gql.GraphQLInputObjectType,
        *gql.GraphQLAbstractType.__args__,
    )
    types = {name: ty for name, ty in schema.type_map.items() if not name.startswith("__")}
    while True:
        for name, ty in types.items():
            if isinstance(ty, composite):
                try:
                    made = not_null(ty, 0)
                except RecursionError, IndexError:  # an interface without objects
                    continue
                yield name, made, lambda other, made=made: other == made


# ---- Protobuf


def protobuf(path: Path, rng: random.Random) -> Iterator[Case]:
    from google.protobuf import descriptor_pb2, descriptor_pool, json_format, message_factory
    from grpc_tools import protoc

    # Their members only exist at runtime.
    descriptors: Any = descriptor_pb2
    pools: Any = descriptor_pool
    includes = [str(Path(protoc.__file__).parent / "_proto")]
    includes += [str(folder) for folder in path.resolve().parents]
    for folder in path.resolve().parents:
        with tempfile.NamedTemporaryFile() as file:
            arguments = [f"-I{folder}", *(f"-I{i}" for i in includes), "--include_imports"]
            own = str(path.resolve().relative_to(folder))
            if protoc.main(["protoc", *arguments, f"-o{file.name}", own]) == 0:
                files = descriptors.FileDescriptorSet.FromString(Path(file.name).read_bytes())
                break
    else:
        msg = f"protoc can't read {path}"
        raise SystemExit(msg)
    pool = pools.DescriptorPool()
    for file in files.file:
        pool.Add(file)
    main = pool.FindFileByName(files.file[-1].name)

    def scalar(field: Any) -> Any:
        match field.cpp_type:
            case field.CPPTYPE_BOOL:
                return rng.random() < 0.5
            case field.CPPTYPE_STRING if field.type == field.TYPE_BYTES:
                return rng.randbytes(rng.randrange(6))
            case field.CPPTYPE_STRING:
                return rng.choice(["", "text", "é"])
            case field.CPPTYPE_ENUM:
                return rng.choice([value.number for value in field.enum_type.values])
            case field.CPPTYPE_DOUBLE | field.CPPTYPE_FLOAT:
                return rng.randrange(1000) / 8
            case field.CPPTYPE_INT32:
                return rng.randint(-(2**31), 2**31 - 1)
            case field.CPPTYPE_INT64:
                return rng.randint(-(2**63), 2**63 - 1)
            case field.CPPTYPE_UINT32:
                return rng.randrange(2**32)
        return rng.randrange(2**64)

    def fill(message: Any, depth: int) -> None:
        name = message.DESCRIPTOR.full_name
        if name == "google.protobuf.Timestamp":
            message.FromMicroseconds(rng.getrandbits(50))
        elif name == "google.protobuf.Duration":
            message.FromNanoseconds(rng.getrandbits(50))
        elif name in {"google.protobuf.Struct", "google.protobuf.ListValue"}:
            data: Any = {"a": [1.5, None, "x"]}
            json_format.ParseDict(data if name.endswith("Struct") else data["a"], message)
        elif name == "google.protobuf.Value":
            json_format.ParseDict(rng.choice([1.5, "x", [True], {"b": 1.5}]), message)
        elif name == "google.protobuf.FieldMask":
            message.paths.extend(["a", "b.c"])
        # The wrappers (`Int64Value`) have a field like others.
        special = {"google.protobuf.Value", "google.protobuf.ListValue"}
        if name in special or (name.startswith("google.protobuf.") and "Value" not in name):
            return
        for field in message.DESCRIPTOR.fields:
            inner = field.message_type
            required = field.is_required
            if not required and rng.random() < 0.3 + (depth > MAX_DEPTH):
                continue
            if inner is not None and inner.GetOptions().map_entry:
                keys, values = inner.fields_by_name["key"], inner.fields_by_name["value"]
                for _ in range(rng.randrange(3)):
                    if values.message_type is None:
                        getattr(message, field.name)[scalar(keys)] = scalar(values)
                    else:
                        fill(getattr(message, field.name)[scalar(keys)], depth + 1)
            elif field.is_repeated:
                for _ in range(rng.randrange(3)):
                    if inner is None:
                        getattr(message, field.name).append(scalar(field))
                    else:
                        fill(getattr(message, field.name).add(), depth + 1)
            elif inner is None:
                setattr(message, field.name, scalar(field))
            else:
                getattr(message, field.name).SetInParent()
                fill(getattr(message, field.name), depth + 1)

    package = f"{main.package}." if main.package else ""

    def nested(message: Any) -> Iterator[Any]:
        if not message.GetOptions().map_entry:
            yield message
            for inner in message.nested_types:
                yield from nested(inner)

    keys = oxmodel.generate(path).names
    messages = [m for top in main.message_types_by_name.values() for m in nested(top)]
    while True:
        for descriptor in messages:
            key = descriptor.full_name.removeprefix(package)
            key = key if key in keys else descriptor.full_name
            message = message_factory.GetMessageClass(descriptor)()
            fill(message, 0)
            value = json_format.MessageToDict(
                message, preserving_proto_field_name=rng.random() < 0.3
            )

            def same(other: Any, message: Any = message) -> bool:
                return json_format.ParseDict(other, type(message)()) == message

            yield key, value, same


CASES = {".avsc": avro, ".proto": protobuf}


def check(path: Path, seconds: float, seed: int, **options: Any) -> int:
    kind = CASES.get(path.suffix, graphql)
    generated = oxmodel.generate(path, **options)
    types = {key: TypeAdapter(ty) for key, ty in generated.load().items()}
    mode = "json" if path.suffix == ".proto" else "python"
    end = time.monotonic() + seconds
    seen: set[str] = set()
    failures: dict[str, str] = {}
    count = 0
    for key, value, same in kind(path, random.Random(seed)):
        if time.monotonic() > end:
            break
        count += 1
        seen.add(key)
        try:
            model = types[key].validate_python(value)
            other = types[key].dump_python(model, mode=mode, by_alias=True, exclude_unset=True)
        except ValidationError as error:
            failures.setdefault(key, f"rejected {key}: {value}\n{error}")
            continue
        if not same(other):
            failures.setdefault(key, f"changed {key}: {value}\n      -> {other}")
    print(f"{path.name}: {count} values of {len(seen)} types, {len(failures)} types with problems")
    for text in list(failures.values())[:8]:
        print(text[:1500])
    return len(failures)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("documents", type=Path, nargs="+")
    parser.add_argument("--seconds", type=float, default=20)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--enum-classes", action="store_true")
    parser.add_argument("--validators", action="store_true")
    args = parser.parse_args()
    options = {"enum_classes": args.enum_classes, "validators": args.validators}
    bad = sum(check(path, args.seconds, args.seed, **options) for path in args.documents)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
