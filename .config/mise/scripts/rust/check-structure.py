#!/usr/bin/env python3
"""Check Rust source file sizes against limits and a shrinking baseline.

Measures each tracked Rust source file under src/ without its inline
#[cfg(test)] module, skips files loaded by `#[cfg(test)] mod <name>;`,
warns over 500 lines, and fails over 800 unless structure-baseline.toml
lists the file at that size or more. Stale baseline entries fail.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

WARN_LIMIT = 500
FAIL_LIMIT = 800
BASELINE_FILE = Path("structure-baseline.toml")

INLINE_TEST_MOD_RULE = r"""
id: inline-test-mod
language: rust
rule:
  all:
    - kind: mod_item
    - has:
        field: body
        kind: declaration_list
    - follows:
        all:
          - kind: attribute_item
          - regex: |
              (?x)^\#\[cfg\((?:(?:[^]"]|"[^"]*")*[(,\s])?
              test(?:[,\s)](?:[^]"]|"[^"]*")*)?\)\]$
          - not:
              regex: '\bnot\s*\((?:(?:[^)"]|"[^"]*")*[(,\s])?test[),\s]'
        stopBy:
          not:
            any:
              - kind: attribute_item
              - kind: line_comment
              - kind: block_comment
"""

OUTLINE_TEST_MOD_RULE = r"""
id: outline-test-mod
language: rust
rule:
  all:
    - kind: mod_item
    - not:
        has:
          field: body
          kind: declaration_list
    - follows:
        all:
          - kind: attribute_item
          - regex: |
              (?x)^\#\[cfg\((?:(?:[^]"]|"[^"]*")*[(,\s])?
              test(?:[,\s)](?:[^]"]|"[^"]*")*)?\)\]$
          - not:
              regex: '\bnot\s*\((?:(?:[^)"]|"[^"]*")*[(,\s])?test[),\s]'
        stopBy:
          not:
            any:
              - kind: attribute_item
              - kind: line_comment
              - kind: block_comment
"""

MOD_NAME_RE = re.compile(r"\bmod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
PATH_ATTR_RE = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]')


def tracked_rust_src_files() -> list[Path]:
    result = subprocess.run(
        ["git", "ls-files", "-z", "--", "*.rs"],
        check=True,
        capture_output=True,
    )
    paths: list[Path] = []
    for raw in result.stdout.split(b"\0"):
        if not raw:
            continue
        path = Path(raw.decode("utf-8"))
        if "src" in path.parts and path.is_file():
            paths.append(path)
    return sorted(paths)


def run_ast_grep(rule: str, files: list[Path]) -> list[dict]:
    if not files:
        return []
    cmd = ["ast-grep", "scan", "--inline-rules", rule, "--json=stream"]
    cmd.extend(str(p) for p in files)
    result = subprocess.run(cmd, check=False, capture_output=True, text=True)
    if result.returncode not in (0, 1):
        sys.stderr.write(result.stderr)
        sys.exit(result.returncode)
    return [json.loads(line) for line in result.stdout.splitlines() if line.strip()]


def inline_test_lines(files: list[Path]) -> dict[Path, int]:
    counts: dict[Path, int] = {}
    for match in run_ast_grep(INLINE_TEST_MOD_RULE, files):
        resolved = Path(match["file"]).resolve()
        start = match["range"]["start"]["line"]
        end = match["range"]["end"]["line"]
        lines = resolved.read_text(encoding="utf-8").splitlines()
        while start > 0 and lines[start - 1].strip().startswith("#["):
            start -= 1
        counts[resolved] = counts.get(resolved, 0) + (end - start + 1)
    return counts


def resolved_module_candidates(
    owner: Path, mod_name: str, explicit: str | None
) -> list[Path]:
    parent = owner.parent
    if explicit is not None:
        return [(parent / explicit).resolve()]
    if owner.name in ("lib.rs", "main.rs", "mod.rs"):
        base = parent
    else:
        base = parent / owner.stem
    return [(base / f"{mod_name}.rs").resolve(), (base / mod_name / "mod.rs").resolve()]


def explicit_path_attr(owner: Path, mod_line: int) -> str | None:
    lines = owner.read_text(encoding="utf-8").splitlines()
    idx = mod_line - 1
    while idx >= 0:
        stripped = lines[idx].strip()
        if not stripped or stripped.startswith("//"):
            idx -= 1
            continue
        if stripped.startswith("#["):
            found = PATH_ATTR_RE.search(stripped)
            if found:
                return found.group(1)
            idx -= 1
            continue
        break
    return None


def moved_test_files(files: list[Path]) -> set[Path]:
    skipped: set[Path] = set()
    for match in run_ast_grep(OUTLINE_TEST_MOD_RULE, files):
        owner = Path(match["file"])
        found = MOD_NAME_RE.search(match["text"])
        if not found:
            continue
        explicit = explicit_path_attr(owner, match["range"]["start"]["line"])
        for candidate in resolved_module_candidates(owner, found.group(1), explicit):
            skipped.add(candidate)
    return skipped


def measure_files(files: list[Path]) -> dict[str, int]:
    skipped = moved_test_files(files)
    test_lines = inline_test_lines(files)
    measured: dict[str, int] = {}
    for path in files:
        resolved = path.resolve()
        if resolved in skipped:
            continue
        key = path.as_posix()
        total = len(path.read_text(encoding="utf-8").splitlines())
        measured[key] = max(0, total - test_lines.get(resolved, 0))
    return measured


def load_baseline(path: Path) -> dict[str, int]:
    if not path.is_file():
        return {}
    with path.open("rb") as fh:
        data = tomllib.load(fh)
    files_table = data.get("files", {})
    return {str(k): int(v) for k, v in files_table.items()}


def write_baseline(path: Path, measured: dict[str, int]) -> None:
    header = (
        "# Tracked Rust source files over 800 non-test lines at adoption.\n"
        "# Entries may only shrink and must be removed once a file drops to 800 lines\n"
        "# or fewer. Regenerate once at adoption with\n"
        "# `mise run check:structure -- --write-baseline`.\n\n"
        "[files]\n"
    )
    entries = [
        f'"{name}" = {lines}\n'
        for name, lines in sorted(measured.items())
        if lines > FAIL_LIMIT
    ]
    path.write_text(header + "".join(entries), encoding="utf-8")


def evaluate(
    measured: dict[str, int], baseline: dict[str, int]
) -> tuple[list[str], list[str]]:
    warnings: list[str] = []
    errors: list[str] = []
    for name, lines in sorted(measured.items()):
        if lines > FAIL_LIMIT:
            limit = baseline.get(name)
            if limit is None:
                errors.append(f"✘ {name}: {lines} lines exceeds limit {FAIL_LIMIT}")
            elif lines > limit:
                errors.append(f"✘ {name}: {lines} lines grew past baseline {limit}")
        elif lines > WARN_LIMIT:
            warnings.append(
                f"▲ {name}: {lines} lines "
                f"(warns over {WARN_LIMIT}, fails over {FAIL_LIMIT})"
            )
    for name, limit in sorted(baseline.items()):
        actual = measured.get(name)
        if actual is None:
            errors.append(
                f"✘ {BASELINE_FILE}: stale entry {name} "
                "(file no longer measured); remove it"
            )
        elif actual <= FAIL_LIMIT:
            errors.append(
                f"✘ {BASELINE_FILE}: stale entry {name} "
                f"({actual} <= {FAIL_LIMIT}, was {limit}); remove it"
            )
    return warnings, errors


def main() -> int:
    parser = argparse.ArgumentParser(description="Check Rust source file line limits.")
    parser.add_argument(
        "--write-baseline",
        action="store_true",
        help="Write structure-baseline.toml from files currently over the fail limit.",
    )
    args = parser.parse_args()

    files = tracked_rust_src_files()
    measured = measure_files(files)
    if args.write_baseline:
        write_baseline(BASELINE_FILE, measured)
        return 0

    baseline = load_baseline(BASELINE_FILE)
    warnings, errors = evaluate(measured, baseline)
    for line in warnings:
        print(line, file=sys.stderr)
    for line in errors:
        print(line, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
