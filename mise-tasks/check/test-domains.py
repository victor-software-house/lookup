#!/usr/bin/env python3
#MISE description="Test files and fixtures use only IANA/ICANN reserved domains and documentation IPs"
#MISE tags=["check"]
"""Reject non-reserved domains and public IP literals in test files and fixtures.

Scans every file under `crates/**/tests/**` and `tests/**` for URLs and email
addresses. Hosts must fall inside the strict IANA/ICANN reserved domain set
(RFC 2606, RFC 6761, RFC 8375, RFC 9476, ICANN `.internal`, IANA `example.edu`,
and IANA IDN test TLDs) or loopback/documentation IP ranges (RFC 1122, RFC 4291,
RFC 5737, RFC 3849, RFC 9637).

Non-fixture test files may declare narrow, reasoned exceptions in
`.config/test-domains.toml`. Fixture files under `fixtures/` never allow
exceptions.
"""

from __future__ import annotations

import ipaddress
import re
import subprocess
import sys
import tomllib
from pathlib import Path
from urllib.parse import urlsplit

CONFIG_PATH = Path(".config/test-domains.toml")

# Exact TLDs reserved by IANA/ICANN for testing, examples, invalid names,
# loopback, or private/non-DNS use. Deliberately excludes `.local` (mDNS) and
# `.onion` (Tor).
RESERVED_TLDS: frozenset[str] = frozenset(
    {
        "test",  # RFC 2606 §2, RFC 6761 §6.2
        "example",  # RFC 2606 §2, RFC 6761 §6.5
        "invalid",  # RFC 2606 §2, RFC 6761 §6.4
        "localhost",  # RFC 2606 §2, RFC 6761 §6.3
        "internal",  # ICANN Board resolution (2024-07-29)
        "alt",  # RFC 9476
        # IANA IDN evaluation test TLDs (A-labels and U-labels)
        "xn--kgbechtv",
        "إختبار",
        "xn--hgbk6aj7f53bba",
        "آزمایشی",
        "xn--0zwm56d",
        "测试",
        "xn--g6w251d",
        "測試",
        "xn--80akhbyknj4f",
        "испытание",
        "xn--11b5bs3a9aj6g",
        "परीक्षा",
        "xn--jxalpdlp",
        "δοκιμή",
        "xn--9t4b11yi5a",
        "테스트",
        "xn--deba0ad",
        "טעסט",
        "xn--zckzah",
        "テスト",
        "xn--hlcj6aya9esc7a",
        "பரிட்சை",
    }
)

# Exact second-level domains reserved by IANA/RFCs (exact or any subdomain).
RESERVED_SLDS: frozenset[str] = frozenset(
    {
        "example.com",  # RFC 2606 §3, RFC 6761 §6.5
        "example.net",  # RFC 2606 §3, RFC 6761 §6.5
        "example.org",  # RFC 2606 §3, RFC 6761 §6.5
        "example.edu",  # IANA-managed reserved example domain
        "home.arpa",  # RFC 8375
    }
)

# Loopback and documentation IP ranges only (no RFC 1918, link-local, or CGNAT).
RESERVED_NETS: tuple[ipaddress.IPv4Network | ipaddress.IPv6Network, ...] = (
    ipaddress.ip_network("127.0.0.0/8"),  # RFC 1122 loopback
    ipaddress.ip_network("::1/128"),  # RFC 4291 loopback
    ipaddress.ip_network("192.0.2.0/24"),  # RFC 5737 TEST-NET-1
    ipaddress.ip_network("198.51.100.0/24"),  # RFC 5737 TEST-NET-2
    ipaddress.ip_network("203.0.113.0/24"),  # RFC 5737 TEST-NET-3
    ipaddress.ip_network("2001:db8::/32"),  # RFC 3849 IPv6 documentation
    ipaddress.ip_network("3fff::/20"),  # RFC 9637 IPv6 documentation
)

URL_RE = re.compile(
    r"""(?i)\b(?:https?|wss?|ftp)://(?:\[[0-9a-f:.]+\]|[^\s"'<>`\\)\]]+)[^\s"'<>`\\)\]]*""",
)
PROTO_REL_RE = re.compile(
    r"""(?i)(?<=["'=])//([a-z0-9](?:[a-z0-9.-]*[a-z0-9])?)/""",
)
EMAIL_RE = re.compile(
    r"""(?i)(?<![/\w.-])[a-z0-9._%+-]+@((?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+(?:[a-z]{2,}|xn--[a-z0-9-]+))\b""",
)
TRAILING_PUNCT = ".,;:!?"


def normalize_host(raw: str) -> str:
    host = raw.strip().lower().rstrip(".")
    if host.startswith("[") and host.endswith("]"):
        host = host[1:-1]
    return host


def is_reserved_host(raw_host: str) -> bool:
    host = normalize_host(raw_host)
    if not host:
        return True
    try:
        ip = ipaddress.ip_address(host)
    except ValueError:
        pass
    else:
        if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped is not None:
            ip = ip.ipv4_mapped
        return any(ip in net for net in RESERVED_NETS)

    labels = host.split(".")
    if labels[-1] in RESERVED_TLDS:
        return True
    if len(labels) >= 2 and ".".join(labels[-2:]) in RESERVED_SLDS:
        return True
    return False


def is_fixture_path(rel_path: str) -> bool:
    parts = Path(rel_path).parts
    return "fixtures" in parts or "fixture" in parts


def load_allowlist(root: Path) -> tuple[dict[str, set[str]], list[str]]:
    cfg_file = root / CONFIG_PATH
    if not cfg_file.exists():
        return {}, []
    errors: list[str] = []
    with cfg_file.open("rb") as fh:
        data = tomllib.load(fh)
    unknown_top = set(data) - {"allow"}
    if unknown_top:
        errors.append(f"{CONFIG_PATH}: unknown top-level keys: {sorted(unknown_top)}")
    entries = data.get("allow", [])
    if not isinstance(entries, list):
        errors.append(f"{CONFIG_PATH}: `allow` must be an array of tables")
        return {}, errors

    allowed: dict[str, set[str]] = {}
    for idx, entry in enumerate(entries, start=1):
        if not isinstance(entry, dict):
            errors.append(f"{CONFIG_PATH}: allow[{idx}] must be a table")
            continue
        unknown = set(entry) - {"paths", "hosts", "reason"}
        if unknown:
            errors.append(f"{CONFIG_PATH}: allow[{idx}] unknown keys: {sorted(unknown)}")
        paths = entry.get("paths")
        hosts = entry.get("hosts")
        reason = entry.get("reason")
        if not isinstance(paths, list) or not paths or not all(isinstance(p, str) and p.strip() for p in paths):
            errors.append(f"{CONFIG_PATH}: allow[{idx}] requires non-empty string list `paths`")
            continue
        if not isinstance(hosts, list) or not hosts or not all(isinstance(h, str) and h.strip() for h in hosts):
            errors.append(f"{CONFIG_PATH}: allow[{idx}] requires non-empty string list `hosts`")
            continue
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"{CONFIG_PATH}: allow[{idx}] requires a non-empty `reason`")
            continue

        norm_hosts = {normalize_host(h) for h in hosts}
        for rel in paths:
            if is_fixture_path(rel):
                errors.append(
                    f"{CONFIG_PATH}: allow[{idx}] path `{rel}` targets fixtures; "
                    "fixtures must use only IANA/ICANN reserved domains"
                )
                continue
            if not (root / rel).exists():
                errors.append(f"{CONFIG_PATH}: allow[{idx}] path `{rel}` does not exist")
                continue
            allowed.setdefault(rel, set()).update(norm_hosts)
    return allowed, errors


def list_test_files(root: Path) -> list[str]:
    proc = subprocess.run(
        ["git", "-c", "core.quotePath=false", "ls-files", "--cached", "--others", "--exclude-standard"],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    )
    files: list[str] = []
    for rel in proc.stdout.splitlines():
        parts = Path(rel).parts
        if "tests" in parts and (root / rel).is_file():
            files.append(rel)
    return sorted(files)


def extract_hosts(line: str) -> tuple[list[str], list[str]]:
    hosts: list[str] = []
    malformed: list[str] = []
    for match in URL_RE.finditer(line):
        raw_url = match.group(0).rstrip(TRAILING_PUNCT)
        while raw_url.endswith("}") and raw_url.count("}") > raw_url.count("{"):
            raw_url = raw_url[:-1].rstrip(TRAILING_PUNCT)
        authority = raw_url.split("://", 1)[1].split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
        host_port = authority.rsplit("@", 1)[-1]
        if host_port.startswith("["):
            host_part = host_port.split("]", 1)[0]
        else:
            host_part = host_port.split(":", 1)[0]
        # Skip template URLs only when the host itself holds a placeholder;
        # still validate any literal domain prefix or suffix around placeholders
        # (e.g. `https://api.real-site.com{path}`, `https://api.{env}.real-site.com/v1`).
        if "{" in host_part or "}" in host_part:
            prefix = host_part.split("{", 1)[0].rstrip(".")
            if "." in prefix:
                hosts.append(normalize_host(prefix))
            tail = host_part.rsplit("}", 1)[-1].lstrip(".")
            if "." in tail or tail in RESERVED_TLDS:
                hosts.append(normalize_host(tail))
            continue
        sanitized = re.sub(r"\{[^}]*\}", "0", raw_url)
        try:
            parsed = urlsplit(sanitized)
        except ValueError:
            malformed.append(raw_url)
            continue
        if parsed.hostname:
            hosts.append(normalize_host(parsed.hostname))
    for match in PROTO_REL_RE.finditer(line):
        host = normalize_host(match.group(1))
        if "." in host or host == "localhost":
            hosts.append(host)
    for match in EMAIL_RE.finditer(line):
        hosts.append(normalize_host(match.group(1)))
    return hosts, malformed


def main() -> int:
    root = Path.cwd()
    allowed, config_errors = load_allowlist(root)
    findings: list[str] = list(config_errors)
    used_exceptions: set[tuple[str, str]] = set()

    for rel in list_test_files(root):
        file_allowed = allowed.get(rel, set())
        try:
            text = (root / rel).read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        for line_no, line in enumerate(text.splitlines(), start=1):
            hosts, malformed = extract_hosts(line)
            for bad_url in malformed:
                findings.append(f"{rel}:{line_no}: malformed URL `{bad_url}`")
            for host in hosts:
                if is_reserved_host(host):
                    continue
                if host in file_allowed:
                    used_exceptions.add((rel, host))
                    continue
                findings.append(
                    f"{rel}:{line_no}: disallowed non-reserved host `{host}` "
                    "(use a `.test` or RFC 2606 domain, or add a reasoned non-fixture entry in .config/test-domains.toml)"
                )

    for rel, hosts in sorted(allowed.items()):
        for host in sorted(hosts):
            if (rel, host) not in used_exceptions:
                findings.append(
                    f"{CONFIG_PATH}: unused allowlist entry `{host}` for `{rel}` (remove stale exception)"
                )

    if findings:
        for item in findings:
            print(f"✘ {item}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
