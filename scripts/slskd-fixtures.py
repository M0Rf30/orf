#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Gianluca Boiano
# SPDX-License-Identifier: GPL-3.0-or-later
"""Extracts what the slskd contract test needs from slskd's openapi.yml (commit f373cd3).

usage: scripts/slskd-fixtures.py /path/to/slskd/openapi.yml

Writes crates/orf-server/tests/fixtures/slskd/{paths,schemas}.json: every operation with the
schema of its success response and request body, and every component schema reduced to the
names, types, formats, nullability and enum values of its properties.
"""
import json
import sys
from pathlib import Path

import yaml

spec = yaml.safe_load(open(sys.argv[1]))
out = Path(__file__).resolve().parent.parent / "crates/orf-server/tests/fixtures/slskd"


def key_name(key):
    # YAML 1.1 reads a property called `on` or `off` as a boolean.
    return ("on" if key else "off") if isinstance(key, bool) else str(key)


def reduce(schema):
    if schema is None:
        return None
    if "$ref" in schema:
        return {"$ref": schema["$ref"].rsplit("/", 1)[1]}
    r = {}
    for key in ("type", "format", "nullable", "enum"):
        if key in schema:
            r[key] = schema[key]
    if "items" in schema:
        r["items"] = reduce(schema["items"])
    if "properties" in schema:
        r["properties"] = {key_name(k): reduce(v) for k, v in schema["properties"].items()}
    if "additionalProperties" in schema and isinstance(schema["additionalProperties"], dict):
        r["additionalProperties"] = reduce(schema["additionalProperties"])
    if "allOf" in schema:
        r["allOf"] = [reduce(s) for s in schema["allOf"]]
    return r


def content_schema(content):
    if not content:
        return None
    for media in ("application/json", "text/json", "application/*+json"):
        if media in content:
            return reduce(content[media].get("schema"))
    return {"type": "string", "media": next(iter(content))}


paths = {}
for path, item in spec["paths"].items():
    for method, op in item.items():
        if method not in ("get", "post", "put", "delete", "patch"):
            continue
        responses = {}
        for status, response in op.get("responses", {}).items():
            responses[status] = content_schema(response.get("content"))
        paths[f"{method} {path}"] = {
            "request": content_schema(op.get("requestBody", {}).get("content")),
            "responses": responses,
        }
schemas = {name: reduce(s) for name, s in spec["components"]["schemas"].items()}
out.mkdir(parents=True, exist_ok=True)
(out / "paths.json").write_text(json.dumps(paths, indent=1, sort_keys=True) + "\n")
(out / "schemas.json").write_text(json.dumps(schemas, indent=1, sort_keys=True) + "\n")
print(len(paths), "operations,", len(schemas), "schemas")
