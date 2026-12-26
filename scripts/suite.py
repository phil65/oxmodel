"""Check generated models against the official JSON Schema test suite.

Every payload the suite calls valid must be accepted. Payloads of a type the schema doesn't
mention are left out: `{"properties": ...}` also allows a number by the letter of the
specification, but means an object, and that is what oxmodel generates.

    git clone --depth 1 https://github.com/json-schema-org/JSON-Schema-Test-Suite
    uv run --project crates/oxmodel-py python scripts/suite.py JSON-Schema-Test-Suite --draft 7
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter
from pathlib import Path
from types import ModuleType
from typing import Any

import oxmodel
from pydantic import TypeAdapter, ValidationError

DRAFTS = {
    4: "http://json-schema.org/draft-04/schema#",
    6: "http://json-schema.org/draft-06/schema#",
    7: "http://json-schema.org/draft-07/schema#",
    2019: "https://json-schema.org/draft/2019-09/schema",
    2020: "https://json-schema.org/draft/2020-12/schema",
}
OBJECT = {"properties", "additionalProperties", "patternProperties"}
ARRAY = {"items", "prefixItems"}


def compatible(rule: str | None, draft: int) -> bool:
    """Read `7`, `<=2019`, `=2020`, and lists: `6,<=7` is a range, `=3,7` are alternatives."""
    if rule is None:
        return True
    parts = rule.split(",")
    exact = [int(p[1:]) for p in parts if p.startswith("=")]
    if draft in exact:
        return True
    rest = [p for p in parts if not p.startswith("=")]
    low = [int(p) for p in rest if p.isdigit()]
    high = [int(p[2:]) for p in rest if p.startswith("<=")]
    if low and high and low[0] > high[0]:
        return draft >= low[0] or draft <= high[0]
    return bool(rest) and all(draft >= n for n in low) and all(draft <= n for n in high)


def implied(schema: Any, data: Any) -> bool:
    """Whether keywords without a `type` are about values of this type at all."""
    if "type" in schema:
        return True
    text = json.dumps(schema)
    if not isinstance(data, dict) and any(f'"{key}"' in text for key in OBJECT):
        return False
    return isinstance(data, list) or not any(f'"{key}"' in text for key in ARRAY)


def main() -> None:
    parser = argparse.ArgumentParser(description="Check models against the JSON Schema suite")
    parser.add_argument("suite", type=Path)
    parser.add_argument("--draft", type=int, choices=DRAFTS, default=2020)
    parser.add_argument("--show", type=int, default=40)
    parser.add_argument("--loose", action="store_true", help="show what is accepted silently")
    parser.add_argument("--validators", action="store_true")
    args = parser.parse_args()
    counts: Counter[str] = Counter()
    problems = []
    for path in sorted((args.suite / "validation" / "tests").glob("*.json")):
        for case in json.loads(path.read_text(encoding="utf-8"))["tests"]:
            schema = case["schema"]
            if not compatible(case.get("compatibility"), args.draft) or isinstance(schema, bool):
                continue
            where = f"{path.stem}: {case['description']}"
            schema = {"$schema": DRAFTS[args.draft], **schema}
            counts["schemas"] += 1
            try:
                generated = oxmodel.generate(schema, class_name="Root", validators=args.validators)
                module = ModuleType("suite_models")
                sys.modules[module.__name__] = module
                exec(generated.code, module.__dict__)
                adapter = TypeAdapter(module.__dict__["Root"])
            except Exception as error:  # noqa: BLE001
                problems.append(f"broken {where}: {type(error).__name__} {str(error)[:200]}")
                continue
            for test in case["tests"]:
                data = test["data"]
                if not compatible(test.get("compatibility"), args.draft):
                    continue
                if test["valid"] and not implied(schema, data):
                    counts["valid, another type"] += 1
                    continue
                try:
                    adapter.validate_json(json.dumps(data))
                    accepted = True
                except ValidationError as error:
                    accepted = False
                    # Further inside, the same as in `implied`.
                    kinds = {e["type"] for e in error.errors(include_url=False)}
                    if test["valid"] and kinds == {"model_type"} and "'type'" not in str(schema):
                        counts["valid, another type"] += 1
                        continue
                counts[f"{'valid' if test['valid'] else 'invalid'}, accepted: {accepted}"] += 1
                if test["valid"] and not accepted:
                    problems.append(f"rejected {where}: {test['description']}: {json.dumps(data)}")
                elif not test["valid"] and accepted and not generated.warnings:
                    counts["invalid, accepted without a warning"] += 1
                    if args.loose:
                        print(f"  loose {where}: {test['description']}: {json.dumps(data)}")
    print(f"draft {args.draft}:", dict(sorted(counts.items())))
    for problem in problems[: args.show]:
        print(f"  {problem[:300]}")
    sys.exit(1 if problems or not counts["schemas"] else 0)


if __name__ == "__main__":
    main()
