#!/usr/bin/env bash
set -euo pipefail

if [ -z "${CARGO_TRUSTED_OWNERS:-}" ] || [ -z "${CARGO_TRUSTED_OWNERS//[[:space:]]/}" ]; then
  echo "✘ CARGO_TRUSTED_OWNERS is unset or empty: set space-separated crates.io logins" >&2
  exit 1
fi

api=https://crates.io/api/v1
agent="update-own (${CARGO_UA_CONTACT:-https://github.com/victor-software-house})"
owned=$(
  for login in $CARGO_TRUSTED_OWNERS; do
    user=$(curl -fsS -A "$agent" "$api/users/$login") || {
      echo "✘ looking up crates.io user $login failed" >&2
      exit 1
    }
    id=$(jq -er '.user.id' <<<"$user")
    page=1
    while :; do
      url="$api/crates?user_id=$id&per_page=100&page=$page"
      crates=$(curl -fsS -A "$agent" "$url") || {
        echo "✘ listing crates of $login failed at page $page" >&2
        exit 1
      }
      jq -r '.crates[].name' <<<"$crates"
      [ "$(jq '.crates | length' <<<"$crates")" -ge 100 ] || break
      page=$((page + 1))
    done
  done | sort -u
)

manifest=$(cargo locate-project --workspace --message-format plain)
lock=$(dirname "$manifest")/Cargo.lock
[ -f "$lock" ] || {
  echo "✘ $lock not found" >&2
  exit 1
}

snapshot() {
  awk '
    function flush() {
      if (name != "") print name, version, (source == "" ? "path" : source)
      name = ""; version = ""; source = ""
    }
    /^\[/ { flush(); inpkg = ($0 == "[[package]]"); next }
    inpkg && /^(name|version|source) = / {
      value = $3; gsub(/"/, "", value)
      if ($1 == "name") name = value
      else if ($1 == "version") version = value
      else source = value
    }
    END { flush() }
  ' "$lock" | sort -u
}

locked=$(snapshot)
specs=()
while read -r name version source; do
  [ -n "$name" ] || continue
  case $source in
    registry+https://github.com/rust-lang/crates.io-index | sparse+https://index.crates.io/) ;;
    *) continue ;;
  esac
  if grep -qxF -- "$name" <<<"$owned"; then
    specs+=(-p "$name@$version")
  fi
done <<<"$locked"

if [ -z "${specs[*]-}" ]; then
  echo "No locked crate is owned by: $CARGO_TRUSTED_OWNERS"
  exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$lock" "$work/Cargo.lock"
printf '%s\n' "$owned" >"$work/owned"
snapshot >"$work/before"

echo "Updating past the cooldown: ${specs[*]//-p /}"
CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow cargo update "${specs[@]}"

snapshot >"$work/after"
comm -23 "$work/before" "$work/after" >"$work/removed"
comm -13 "$work/before" "$work/after" >"$work/added"
awk '
  FNR == NR { owned[$1] = 1; next }
  !($1 in owned) || (
    $3 != "registry+https://github.com/rust-lang/crates.io-index" &&
    $3 != "sparse+https://index.crates.io/"
  ) { print "  " $1 " " $2 }
' "$work/owned" "$work/added" >"$work/untrusted"

if [ -s "$work/untrusted" ]; then
  cp "$work/Cargo.lock" "$lock"
  {
    echo "✘ update changed crates outside trusted owners, so Cargo.lock is restored:"
    cat "$work/untrusted"
  } >&2
  exit 1
fi

awk '
  FNR == NR { old[$1] = old[$1] (old[$1] == "" ? "" : ",") $2; next }
  { new[$1] = new[$1] (new[$1] == "" ? "" : ",") $2 }
  END {
    for (name in new)
      print name " " (name in old ? old[name] : "(new)") " → " new[name]
  }
' "$work/removed" "$work/added" | sort >"$work/moved"

if [ -s "$work/moved" ]; then
  echo "Updated:"
  sed 's/^/  /' "$work/moved"
else
  echo "No owned crate moved."
fi
