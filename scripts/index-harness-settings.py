"""Rebuild the Studio settings index from locally downloaded vendor references.

Usage: python3 scripts/index-harness-settings.py /path/to/snapshots
  codex.json    https://developers.openai.com/codex/config-schema.json
  agy.json      https://antigravity.google/schemas/v1/settings.json
  claude.md     https://code.claude.com/docs/en/settings-reference.md
  claude.txt    claude --help
  agy.txt       agy --help

Only key names go into Studio. This index grants no editing or execution rights.
"""
import json
from pathlib import Path
import re
import sys


def schema_keys(schema, node, prefix="", depth=0):
    for name, field in node.get("properties", {}).items():
        path = prefix + name
        yield path
        if depth >= 3:
            continue
        field = field.get("allOf", [field])[0]
        if "$ref" in field:
            target = schema
            for key in field["$ref"].split("/")[1:]:
                target = target[key]
            field = target
        yield from schema_keys(schema, field, path + ".", depth + 1)


def inventory(source):
    result = {}
    for kind in ("codex", "agy"):
        schema = json.loads((source / (kind + ".json")).read_text())
        result[kind] = set(schema_keys(schema, schema)) - {"$schema"}
    md = (source / "claude.md").read_text()
    result["claude"] = set(re.findall(r"^(?:### |\| \[)`([a-zA-Z][a-zA-Z0-9_.]+)`", md, re.M))
    for kind in ("agy", "claude"):
        help_text = (source / (kind + ".txt")).read_text()
        result[kind].update(re.findall(r"^  (?:-\w, )?(--[\w-]+)", help_text, re.M))
    # Meka HTTP API session/turn fields and the server-wide instructions endpoint.
    result["meka"] = set("""
        working_directory permission approvals profile project title pinned
        capabilities.supports_reasoning_stream capabilities.supports_permission_prompts
        message stream detach /v1/instructions
    """.split())
    return {kind: sorted(keys) for kind, keys in result.items()}


if __name__ == "__main__":
    index = inventory(Path(sys.argv[1]))
    out = Path(__file__).resolve().parents[1] / "studio/src/lib/harnessIndex.json"
    out.write_text(json.dumps(index, indent=2) + "\n")
