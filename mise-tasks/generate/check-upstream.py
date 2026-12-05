#!/usr/bin/env python3
#MISE description="Check pinned upstream OpenAPI specs with outage-resilient retry and drift classification"
"""Check pinned upstream provider OpenAPI specs for outages, breaking changes, or drift.

Each provider entry defines its canonical upstream OpenAPI URL, vendored file path,
wire format (`yaml` or `json`), `to-3.0.jq` filter, and required HTTP paths.

Status classification per provider:
- `unchanged`: parsed upstream document matches the vendored document.
- `additive_drift`: upstream document changed, all required paths remain present,
  every internal `$ref` resolves, and `to-3.0.jq` converts cleanly.
- `breaking`: permanent HTTP 4xx (other than 408/429), malformed OpenAPI payload,
  removed required path, unresolved internal `$ref`, or `to-3.0.jq` conversion failure.
- `outage`: transient network failure, timeout, or HTTP 408/429/5xx exhausted across
  retries with exponential backoff; never modifies vendored files or raises a false
  breaking-change alarm.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import email.utils
import http.client
import json
import os
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

TRANSIENT_HTTP_CODES: frozenset[int] = frozenset({408, 429, 500, 502, 503, 504})
USER_AGENT = "lookup-openapi-freshness/1 (+https://github.com/victor-software-house/lookup)"
MAX_RESPONSE_BYTES = 32 * 1024 * 1024


@dataclasses.dataclass(frozen=True)
class ProviderSpec:
    """Declarative specification for one pinned upstream provider OpenAPI document."""

    name: str
    url: str
    spec_path: Path
    jq_path: Path
    fmt: str  # "yaml" or "json"
    required_paths: tuple[str, ...]


PROVIDERS: tuple[ProviderSpec, ...] = (
    ProviderSpec(
        name="exa",
        url="https://exa.ai/docs/exa-spec.yaml",
        spec_path=Path("crates/exa-api/openapi/exa.yaml"),
        jq_path=Path("crates/exa-api/openapi/to-3.0.jq"),
        fmt="yaml",
        required_paths=("/search", "/contents", "/answer"),
    ),
    ProviderSpec(
        name="perplexity",
        url="https://docs.perplexity.ai/openapi.json",
        spec_path=Path("crates/perplexity-api/openapi/perplexity.json"),
        jq_path=Path("crates/perplexity-api/openapi/to-3.0.jq"),
        fmt="json",
        required_paths=("/search", "/v1/context", "/v1/agent", "/v1/decisions"),
    ),
    ProviderSpec(
        name="firecrawl",
        url="https://docs.firecrawl.dev/api-reference/v2-openapi.json",
        spec_path=Path("crates/firecrawl-api/openapi/firecrawl.json"),
        jq_path=Path("crates/firecrawl-api/openapi/to-3.0.jq"),
        fmt="json",
        required_paths=("/scrape", "/map"),
    ),
    ProviderSpec(
        name="typesafe",
        url="https://api.typesafe.ai/openapi.json",
        spec_path=Path("crates/typesafe-api/openapi/typesafe.json"),
        jq_path=Path("crates/typesafe-api/openapi/to-3.0.jq"),
        fmt="json",
        required_paths=("/v1/models", "/v1/systemone"),
    ),
    ProviderSpec(
        name="parallel",
        url="https://docs.parallel.ai/public-openapi.json",
        spec_path=Path("crates/parallel-api/openapi/parallel.json"),
        jq_path=Path("crates/parallel-api/openapi/to-3.0.jq"),
        fmt="json",
        required_paths=("/v1/search", "/v1/extract"),
    ),
)


class TransientFetchError(Exception):
    """Raised when an upstream fetch fails due to a transient outage or rate limit."""


class PermanentFetchError(Exception):
    """Raised when an upstream endpoint fails with a non-transient HTTP error."""


def parse_retry_after(header_value: str | None, cap_seconds: float) -> float | None:
    """Parse an HTTP `Retry-After` header (delta seconds or HTTP date)."""
    if not header_value:
        return None
    raw = header_value.strip()
    if raw.isdigit():
        return min(float(raw), cap_seconds)
    try:
        target = email.utils.parsedate_to_datetime(raw)
    except (TypeError, ValueError):
        return None
    if target.tzinfo is None:
        target = target.replace(tzinfo=dt.timezone.utc)
    delta = (target - dt.datetime.now(dt.timezone.utc)).total_seconds()
    return min(max(delta, 0.0), cap_seconds)


def fetch_with_retry(
    url: str,
    *,
    max_attempts: int = 4,
    base_backoff: float = 2.0,
    max_backoff: float = 30.0,
    timeout: float = 25.0,
) -> tuple[bytes, int]:
    """Fetch `url` with bounded exponential backoff on transient failures.

    Returns `(body_bytes, attempts_used)`.
    """
    last_error = "unknown fetch failure"
    for attempt in range(1, max_attempts + 1):
        req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                data = resp.read(MAX_RESPONSE_BYTES + 1)
                if len(data) > MAX_RESPONSE_BYTES:
                    raise PermanentFetchError(
                        f"response exceeded {MAX_RESPONSE_BYTES} byte safety cap"
                    )
                return data, attempt
        except urllib.error.HTTPError as err:
            code = err.code
            retry_after = parse_retry_after(err.headers.get("Retry-After"), max_backoff)
            if code in TRANSIENT_HTTP_CODES:
                last_error = f"HTTP {code} {err.reason}"
                if attempt < max_attempts:
                    delay = (
                        retry_after
                        if retry_after is not None
                        else min(base_backoff * (2 ** (attempt - 1)), max_backoff)
                    )
                    time.sleep(delay)
                    continue
                raise TransientFetchError(
                    f"transient upstream error after {attempt} attempts: {last_error}"
                ) from err
            raise PermanentFetchError(f"HTTP {code} {err.reason}") from err
        except (
            urllib.error.URLError,
            TimeoutError,
            socket.timeout,
            OSError,
            http.client.HTTPException,
        ) as err:
            last_error = str(err)
            if attempt < max_attempts:
                delay = min(base_backoff * (2 ** (attempt - 1)), max_backoff)
                time.sleep(delay)
                continue
            raise TransientFetchError(
                f"network outage after {attempt} attempts: {last_error}"
            ) from err
    raise TransientFetchError(last_error)


def decode_spec_bytes(raw: bytes, fmt: str) -> dict[str, Any]:
    """Parse YAML or JSON OpenAPI bytes into a Python mapping."""
    if fmt == "json":
        parsed = json.loads(raw.decode("utf-8"))
    elif fmt == "yaml":
        proc = subprocess.run(
            ["yq", "-o", "json", "."],
            input=raw,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            detail = proc.stderr.decode("utf-8", errors="replace").strip()
            raise ValueError(f"yq failed to parse YAML: {detail}")
        parsed = json.loads(proc.stdout.decode("utf-8"))
    else:
        raise ValueError(f"unsupported spec format: {fmt}")
    if not isinstance(parsed, dict):
        raise ValueError("OpenAPI root document must be a JSON/YAML object")
    return parsed


def unescape_json_pointer(token: str) -> str:
    """Decode RFC 6901 JSON Pointer escapes."""
    return token.replace("~1", "/").replace("~0", "~")


def resolve_internal_pointer(doc: dict[str, Any], ref: str) -> bool:
    """Return True when internal `#/...` JSON pointer resolves inside `doc`."""
    if not ref.startswith("#/"):
        return ref == "#"
    current: Any = doc
    for raw_token in ref[2:].split("/"):
        token = unescape_json_pointer(raw_token)
        if isinstance(current, dict) and token in current:
            current = current[token]
        elif isinstance(current, list):
            try:
                index = int(token)
                current = current[index]
            except (ValueError, IndexError):
                return False
        else:
            return False
    return True


def collect_refs(node: Any, out: set[str]) -> None:
    """Collect every `$ref` string anywhere inside a parsed JSON/YAML value."""
    if isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str):
            out.add(ref)
        for value in node.values():
            collect_refs(value, out)
    elif isinstance(node, list):
        for item in node:
            collect_refs(item, out)


def validate_openapi_document(
    doc: dict[str, Any],
    required_paths: tuple[str, ...],
) -> list[str]:
    """Return breaking validation issues for an OpenAPI document."""
    issues: list[str] = []
    if not isinstance(doc.get("openapi"), str) or not doc["openapi"].strip():
        issues.append("missing or empty top-level `openapi` version string")

    paths = doc.get("paths")
    if not isinstance(paths, dict):
        issues.append("missing top-level `paths` object")
        return issues

    missing_paths = [p for p in required_paths if p not in paths]
    for missing in missing_paths:
        issues.append(f"required path removed: {missing}")

    # Collect internal `$ref`s reachable from kept paths and validate each target.
    seen_refs: set[str] = set()
    todo: list[str] = []
    for req_path in required_paths:
        if req_path in paths:
            found: set[str] = set()
            collect_refs(paths[req_path], found)
            for ref in sorted(found):
                if ref.startswith("#") and ref not in seen_refs:
                    seen_refs.add(ref)
                    todo.append(ref)

    broken_refs: list[str] = []
    while todo:
        ref = todo.pop()
        if not resolve_internal_pointer(doc, ref):
            broken_refs.append(ref)
            continue
        target: Any = doc
        if ref.startswith("#/"):
            for raw_token in ref[2:].split("/"):
                token = unescape_json_pointer(raw_token)
                target = target[int(token)] if isinstance(target, list) else target[token]
        nested: set[str] = set()
        collect_refs(target, nested)
        for child in sorted(nested):
            if child.startswith("#") and child not in seen_refs:
                seen_refs.add(child)
                todo.append(child)

    for ref in sorted(broken_refs):
        issues.append(f"unresolved $ref: {ref}")

    return issues


def run_jq_conversion(doc: dict[str, Any], jq_path: Path) -> tuple[dict[str, Any] | None, str | None]:
    """Run the provider's `to-3.0.jq` conversion against `doc` and verify JSON output."""
    payload = json.dumps(doc).encode("utf-8")
    proc = subprocess.run(
        ["jq", "-f", str(jq_path)],
        input=payload,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        detail = proc.stderr.decode("utf-8", errors="replace").strip()
        return None, f"{jq_path} failed: {detail}"
    try:
        converted = json.loads(proc.stdout.decode("utf-8"))
    except json.JSONDecodeError as err:
        return None, f"{jq_path} emitted invalid JSON: {err}"
    if not isinstance(converted, dict):
        return None, f"{jq_path} did not emit a JSON object"
    return converted, None


def format_spec_for_write(raw: bytes, spec: ProviderSpec, today: str) -> bytes:
    """Format fetched upstream bytes for committing to `spec.spec_path`."""
    text = raw.decode("utf-8")
    if spec.fmt == "yaml":
        lines = text.splitlines()
        while lines and (
            lines[0].startswith("# Upstream:") or lines[0].startswith("# Retrieved:")
        ):
            lines.pop(0)
        header = f"# Upstream: {spec.url}\n# Retrieved: {today}\n"
        body = "\n".join(lines).rstrip("\n") + "\n"
        return (header + body).encode("utf-8")
    parsed = json.loads(text)
    return (json.dumps(parsed, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def check_provider(
    spec: ProviderSpec,
    *,
    apply_updates: bool,
    max_attempts: int,
    base_backoff: float,
    timeout: float,
    today: str,
) -> dict[str, Any]:
    """Fetch, validate, and classify one provider spec."""
    try:
        upstream_raw, attempts = fetch_with_retry(
            spec.url,
            max_attempts=max_attempts,
            base_backoff=base_backoff,
            timeout=timeout,
        )
    except TransientFetchError as err:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "outage",
            "attempts": max_attempts,
            "details": [str(err)],
        }
    except PermanentFetchError as err:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "breaking",
            "attempts": 1,
            "details": [str(err)],
        }

    try:
        upstream_doc = decode_spec_bytes(upstream_raw, spec.fmt)
    except (ValueError, UnicodeDecodeError, json.JSONDecodeError) as err:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "breaking",
            "attempts": attempts,
            "details": [f"failed to parse upstream OpenAPI spec: {err}"],
        }

    issues = validate_openapi_document(upstream_doc, spec.required_paths)
    if issues:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "breaking",
            "attempts": attempts,
            "details": issues,
        }

    converted, jq_err = run_jq_conversion(upstream_doc, spec.jq_path)
    if jq_err is not None or converted is None:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "breaking",
            "attempts": attempts,
            "details": [jq_err or "unknown jq conversion failure"],
        }

    converted_issues = validate_openapi_document(converted, spec.required_paths)
    if converted_issues:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "breaking",
            "attempts": attempts,
            "details": [f"post-conversion: {item}" for item in converted_issues],
        }

    vendored_doc = decode_spec_bytes(spec.spec_path.read_bytes(), spec.fmt)
    if upstream_doc == vendored_doc:
        return {
            "provider": spec.name,
            "url": spec.url,
            "spec_path": str(spec.spec_path),
            "status": "unchanged",
            "attempts": attempts,
            "details": [],
        }

    upstream_version = str((upstream_doc.get("info") or {}).get("version") or "unknown")
    vendored_version = str((vendored_doc.get("info") or {}).get("version") or "unknown")
    if apply_updates:
        spec.spec_path.write_bytes(format_spec_for_write(upstream_raw, spec, today))

    return {
        "provider": spec.name,
        "url": spec.url,
        "spec_path": str(spec.spec_path),
        "status": "additive_drift",
        "attempts": attempts,
        "applied": apply_updates,
        "vendored_version": vendored_version,
        "upstream_version": upstream_version,
        "details": [
            f"spec content changed (info.version {vendored_version} -> {upstream_version})"
        ],
    }


def write_github_outputs(summary: dict[str, Any]) -> None:
    """Export workflow step outputs when running inside GitHub Actions."""
    output_path = os.environ.get("GITHUB_OUTPUT")
    if not output_path:
        return
    counts = summary["counts"]
    lines = [
        f"has_additive={'true' if counts['additive_drift'] > 0 else 'false'}",
        f"has_breaking={'true' if counts['breaking'] > 0 else 'false'}",
        f"has_outage={'true' if counts['outage'] > 0 else 'false'}",
    ]
    with Path(output_path).open("a", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--apply",
        action="store_true",
        help="Write validated additive upstream spec updates to the vendored files",
    )
    parser.add_argument(
        "--report",
        type=Path,
        help="Write machine-readable JSON report to this path",
    )
    parser.add_argument(
        "--provider",
        action="append",
        dest="providers",
        help="Limit check to one or more provider names",
    )
    parser.add_argument("--max-attempts", type=int, default=4)
    parser.add_argument("--base-backoff", type=float, default=2.0)
    parser.add_argument("--timeout", type=float, default=25.0)
    parser.add_argument(
        "--fail-on-breaking",
        action="store_true",
        help="Exit non-zero immediately when breaking drift is detected",
    )
    args = parser.parse_args(argv)

    selected = PROVIDERS
    if args.providers:
        wanted = set(args.providers)
        selected = tuple(p for p in PROVIDERS if p.name in wanted)
        unknown = wanted - {p.name for p in selected}
        if unknown:
            print(f"unknown provider(s): {', '.join(sorted(unknown))}", file=sys.stderr)
            return 2

    today = dt.datetime.now(dt.timezone.utc).date().isoformat()
    results = [
        check_provider(
            spec,
            apply_updates=args.apply,
            max_attempts=args.max_attempts,
            base_backoff=args.base_backoff,
            timeout=args.timeout,
            today=today,
        )
        for spec in selected
    ]

    counts = {
        "unchanged": sum(1 for r in results if r["status"] == "unchanged"),
        "additive_drift": sum(1 for r in results if r["status"] == "additive_drift"),
        "breaking": sum(1 for r in results if r["status"] == "breaking"),
        "outage": sum(1 for r in results if r["status"] == "outage"),
    }
    summary = {
        "checked_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "counts": counts,
        "results": results,
    }

    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    write_github_outputs(summary)

    for entry in results:
        status = entry["status"]
        marker = {
            "unchanged": "✔",
            "additive_drift": "→",
            "outage": "▲",
            "breaking": "✘",
        }[status]
        detail = f" ({'; '.join(entry['details'])})" if entry["details"] else ""
        print(f"{marker} {entry['provider']}: {status}{detail}")

    if args.fail_on_breaking and counts["breaking"] > 0:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
