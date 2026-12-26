#!/usr/bin/env python3
"""Check two-segment Rust paths for stuttering module prefix repetition."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path

GENERATED_EXCLUDES = ["crates/api-auth/src/support.rs", "crates/exa-api/src/generated.rs", "crates/exa-api/src/generated/**", "crates/perplexity-api/src/generated.rs", "crates/perplexity-api/src/generated/**", "crates/firecrawl-api/src/generated.rs", "crates/firecrawl-api/src/generated/**", "crates/typesafe-api/src/generated.rs", "crates/typesafe-api/src/generated/**", "crates/parallel-api/src/generated.rs", "crates/parallel-api/src/generated/**", "tests/fixtures/**", "crates/*/tests/fixtures/**", "crates/*/tests/it/fixtures/**"]
PATH_KEYWORDS = frozenset({"crate", "super", "self"})
MOD_IDENT_RE = re.compile(r"^[a-z][a-z0-9_]*$")
ALLOW_MARKER = "allow-path-prefix-repetition"
MIN_PASCAL_PREFIX_LEN = 2
PAIR_SEGMENTS = 2

TWO_SEGMENT_PATH_RULE = r"""
id: two-segment-module-path
language: rust
rule:
  all:
    - any:
        - kind: scoped_identifier
        - kind: scoped_type_identifier
    - has:
        field: path
        kind: identifier
        regex: '^[a-z][a-z0-9_]*$'
    - has:
        field: name
        any:
          - kind: identifier
          - kind: type_identifier
    - not:
        any:
          - inside:
              kind: use_declaration
              stopBy: end
          - inside:
              kind: attribute_item
              stopBy: end
          - inside:
              kind: inner_attribute_item
              stopBy: end
          - inside:
              kind: visibility_modifier
              stopBy: end
          - inside:
              kind: scoped_identifier
              field: path
          - inside:
              kind: scoped_type_identifier
              field: path
          - inside:
              kind: generic_type
              field: type
              inside:
                kind: scoped_identifier
                field: path
                stopBy: neighbor
          - inside:
              kind: generic_type
              field: type
              inside:
                kind: scoped_type_identifier
                field: path
                stopBy: neighbor
"""


def has_generated_header(path: Path) -> bool:
    try:
        with path.open("r", encoding="utf-8", errors="ignore") as handle:
            for _ in range(12):
                line = handle.readline()
                if not line:
                    break
                if line.startswith("// @generated"):
                    return True
                if not line.startswith("//"):
                    return False
    except OSError:
        return False
    return False


def repeats_module_prefix(module: str, name: str) -> bool:
    if module in PATH_KEYWORDS or not MOD_IDENT_RE.match(module):
        return False
    if name == module or name.startswith(f"{module}_"):
        return True
    upper = module.upper()
    if name == upper or name.startswith(f"{upper}_"):
        return True
    compact = module.replace("_", "")
    if (
        len(compact) >= MIN_PASCAL_PREFIX_LEN
        and name
        and name[0].isupper()
        and name.lower().startswith(compact)
    ):
        rest = name[len(compact) :]
        if not rest or rest[0].isupper() or rest[0].isdigit():
            return True
    return False


def read_lines(path: str, cache: dict[str, list[str]]) -> list[str]:
    if path not in cache:
        try:
            cache[path] = Path(path).read_text(encoding="utf-8").splitlines()
        except OSError:
            cache[path] = []
    return cache[path]


def is_suppressed(lines: list[str], line_idx: int) -> bool:
    if 0 <= line_idx < len(lines) and ALLOW_MARKER in lines[line_idx]:
        return True
    return line_idx > 0 and ALLOW_MARKER in lines[line_idx - 1]


def build_rule_yaml() -> str:
    if not GENERATED_EXCLUDES:
        return TWO_SEGMENT_PATH_RULE
    ignores = "\n".join(f"  - {json.dumps(pattern)}" for pattern in GENERATED_EXCLUDES)
    return f"{TWO_SEGMENT_PATH_RULE.rstrip()}\nignores:\n{ignores}\n"


def parse_finding(
    raw_line: str,
    line_cache: dict[str, list[str]],
    generated_cache: dict[str, bool],
) -> tuple[str, int, int, str] | None:
    match = json.loads(raw_line)
    file_path = match["file"]
    if file_path not in generated_cache:
        generated_cache[file_path] = has_generated_header(Path(file_path))
    if generated_cache[file_path]:
        return None
    text = match["text"]
    parts = text.split("::")
    if len(parts) != PAIR_SEGMENTS:
        return None
    if not repeats_module_prefix(parts[0].strip(), parts[1].strip()):
        return None
    start = match["range"]["start"]
    line_idx = start["line"]
    if is_suppressed(read_lines(file_path, line_cache), line_idx):
        return None
    return (file_path, line_idx + 1, start["column"] + 1, text)


def collect_findings(stdout: str) -> list[tuple[str, int, int, str]]:
    line_cache: dict[str, list[str]] = {}
    generated_cache: dict[str, bool] = {}
    findings: list[tuple[str, int, int, str]] = []
    for raw_line in stdout.splitlines():
        stripped = raw_line.strip()
        if not stripped:
            continue
        finding = parse_finding(stripped, line_cache, generated_cache)
        if finding is not None:
            findings.append(finding)
    return findings


def main() -> int:
    cmd = [
        "ast-grep",
        "scan",
        "--globs",
        "*.rs",
        "--inline-rules",
        build_rule_yaml(),
        "--json=stream",
        *sys.argv[1:],
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        return proc.returncode

    findings = collect_findings(proc.stdout)
    github_actions = os.environ.get("GITHUB_ACTIONS") == "true"
    for file_path, line_no, col, text in findings:
        msg = (
            f"Two-segment path `{text}` repeats its module prefix; "
            f"import `{text}` with `use` (or alias with `as`)"
        )
        if github_actions:
            print(
                f"::error file={file_path},line={line_no},col={col}::"
                f"error[no-path-prefix-repetition]: {msg}"
            )
        else:
            print(f"error[no-path-prefix-repetition]: {msg}")
            print(f"  --> {file_path}:{line_no}:{col}")

    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())
