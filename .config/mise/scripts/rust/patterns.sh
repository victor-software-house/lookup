#!/usr/bin/env bash
# Runs every Rust ast-grep practice rule configured in sgconfig.yml.
set -euo pipefail

if [ ! -f sgconfig.yml ] || ! compgen -G '.ast-grep/rules/*.yml' >/dev/null; then
  exit 0
fi

want_format=1
for arg in "$@"; do
  case $arg in
    -U | --update-all | -i | --interactive | --format | --format=* | --json | --json=*)
      want_format=0
      ;;
  esac
done
format_args=()
if [ "$want_format" -eq 1 ] && [ "${GITHUB_ACTIONS:-}" = "true" ]; then
  format_args=(--format github)
fi

ast-grep scan --globs '*.rs' ${format_args[@]+"${format_args[@]}"} \
  --error=unused-suppression --error=no-suppress-all "$@"
if compgen -G '.ast-grep/tests/*.yml' >/dev/null ||
  compgen -G '.ast-grep/tests/*.yaml' >/dev/null; then
  ast-grep test --skip-snapshot-tests
fi
