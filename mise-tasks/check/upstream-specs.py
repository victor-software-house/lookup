#!/usr/bin/env python3
#MISE description="Offline self-test for OpenAPI upstream drift checker and vendored spec integrity"
#MISE tags=["check"]
"""Offline checks for `mise-tasks/generate/check-upstream.py`.

1. Verifies every declared provider spec and `to-3.0.jq` filter exists on disk and
   every currently vendored OpenAPI document passes required-path and `$ref` checks.
2. Runs local loopback HTTP server tests proving retry/backoff on 503/429 outages,
   outage isolation, removed-path detection, unresolved `$ref` detection, unchanged
   detection, and additive drift updates.
"""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import Any

SCRIPT_PATH = Path("mise-tasks/generate/check-upstream.py")


def load_checker_module() -> Any:
    spec = importlib.util.spec_from_file_location("check_upstream", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None, f"failed to load {SCRIPT_PATH}"
    mod = importlib.util.module_from_spec(spec)
    sys.modules["check_upstream"] = mod
    spec.loader.exec_module(mod)
    return mod


def verify_vendored_specs(mod: Any) -> None:
    for provider in mod.PROVIDERS:
        assert provider.spec_path.is_file(), f"missing spec: {provider.spec_path}"
        assert provider.jq_path.is_file(), f"missing jq filter: {provider.jq_path}"
        doc = mod.decode_spec_bytes(provider.spec_path.read_bytes(), provider.fmt)
        issues = mod.validate_openapi_document(doc, provider.required_paths)
        assert not issues, f"vendored {provider.name} failed validation: {issues}"


def run_mock_server_tests(mod: Any) -> None:
    base_doc = {
        "openapi": "3.1.0",
        "info": {"title": "Mock API", "version": "1.0.0"},
        "paths": {
            "/search": {
                "post": {
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": {"$ref": "#/components/schemas/SearchResp"}
                                }
                            },
                        }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "SearchResp": {
                    "type": "object",
                    "properties": {"ok": {"type": "boolean"}},
                }
            }
        },
    }
    additive_doc = json.loads(json.dumps(base_doc))
    additive_doc["info"]["version"] = "1.1.0"
    additive_doc["components"]["schemas"]["SearchResp"]["properties"]["requestId"] = {
        "type": "string"
    }

    missing_path_doc = json.loads(json.dumps(base_doc))
    missing_path_doc["paths"] = {}

    broken_ref_doc = json.loads(json.dumps(base_doc))
    broken_ref_doc["components"]["schemas"] = {}

    flaky_calls = {"count": 0}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:  # noqa: A002
            return

        def do_GET(self) -> None:  # noqa: N802
            if self.path == "/flaky":
                flaky_calls["count"] += 1
                if flaky_calls["count"] == 1:
                    self.send_response(503)
                    self.end_headers()
                    return
                if flaky_calls["count"] == 2:
                    self.send_response(429)
                    self.send_header("Retry-After", "0")
                    self.end_headers()
                    return
                self._send_json(200, base_doc)
            elif self.path == "/outage":
                self.send_response(503)
                self.end_headers()
            elif self.path == "/missing-path":
                self._send_json(200, missing_path_doc)
            elif self.path == "/broken-ref":
                self._send_json(200, broken_ref_doc)
            elif self.path == "/additive":
                self._send_json(200, additive_doc)
            else:
                self.send_response(404)
                self.end_headers()

        def _send_json(self, code: int, payload: dict[str, Any]) -> None:
            raw = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    server = HTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            spec_file = tmp_dir / "mock.json"
            jq_file = tmp_dir / "to-3.0.jq"
            spec_file.write_text(json.dumps(base_doc, indent=2) + "\n", encoding="utf-8")
            jq_file.write_text(".", encoding="utf-8")

            def make_spec(route: str) -> Any:
                return mod.ProviderSpec(
                    name="mock",
                    url=f"http://127.0.0.1:{port}{route}",
                    spec_path=spec_file,
                    jq_path=jq_file,
                    fmt="json",
                    required_paths=("/search",),
                )

            # 1. Transient 503 + 429 recovers on attempt 3 -> unchanged.
            flaky = mod.check_provider(
                make_spec("/flaky"),
                apply_updates=False,
                max_attempts=3,
                base_backoff=0.01,
                timeout=5.0,
                today="2026-12-05",
            )
            assert flaky["status"] == "unchanged", f"expected unchanged, got {flaky}"
            assert flaky["attempts"] == 3, f"expected 3 attempts, got {flaky}"

            # 2. Persistent 503 -> outage (never breaking, file untouched).
            outage = mod.check_provider(
                make_spec("/outage"),
                apply_updates=True,
                max_attempts=2,
                base_backoff=0.01,
                timeout=5.0,
                today="2026-12-05",
            )
            assert outage["status"] == "outage", f"expected outage, got {outage}"

            # 3. Removed required path -> breaking.
            removed = mod.check_provider(
                make_spec("/missing-path"),
                apply_updates=True,
                max_attempts=2,
                base_backoff=0.01,
                timeout=5.0,
                today="2026-12-05",
            )
            assert removed["status"] == "breaking", f"expected breaking, got {removed}"
            assert any("/search" in d for d in removed["details"]), removed

            # 4. Unresolved $ref -> breaking.
            broken = mod.check_provider(
                make_spec("/broken-ref"),
                apply_updates=True,
                max_attempts=2,
                base_backoff=0.01,
                timeout=5.0,
                today="2026-12-05",
            )
            assert broken["status"] == "breaking", f"expected breaking, got {broken}"
            assert any("SearchResp" in d for d in broken["details"]), broken

            # 5. Additive drift -> updates vendored file when apply_updates=True.
            additive = mod.check_provider(
                make_spec("/additive"),
                apply_updates=True,
                max_attempts=2,
                base_backoff=0.01,
                timeout=5.0,
                today="2026-12-05",
            )
            assert additive["status"] == "additive_drift", f"expected additive_drift, got {additive}"
            written = json.loads(spec_file.read_text(encoding="utf-8"))
            assert written["info"]["version"] == "1.1.0", written
    finally:
        server.shutdown()
        server.server_close()


def main() -> int:
    mod = load_checker_module()
    verify_vendored_specs(mod)
    run_mock_server_tests(mod)
    print("✔ upstream OpenAPI checker self-tests and vendored spec checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
