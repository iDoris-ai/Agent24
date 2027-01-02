#!/usr/bin/env bash
# Check the semantic digest (excluding top-level integrity) against the kernel list.
# Usage: [AGENT24_CLI=/path/to/agent24] check-staged-manifest.sh <package-name> <domain-os.yml>
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
name="${1:?package name}"
manifest="${2:?domain-os.yml}"
list="$repo/locks/first-party-packages.json"
# build:mac and release-mac.sh build the backend before staging either module.
cli="${AGENT24_CLI:-${CARGO_TARGET_DIR:-$repo/rust/target}/release/agent24}"

[[ -f "$cli" && -x "$cli" ]] || { echo "check-staged-manifest: missing executable $cli (set AGENT24_CLI)" >&2; exit 1; }
[[ -f "$manifest" ]] || { echo "check-staged-manifest: missing $manifest" >&2; exit 1; }
[[ -f "$list" ]] || { echo "check-staged-manifest: missing $list" >&2; exit 1; }

actual="$("$cli" package-integrity manifest-digest "$manifest")"
expected="$(node -e '
const fs = require("fs")
const name = process.argv[2]
const list = JSON.parse(fs.readFileSync(process.argv[1], "utf8"))
if (!Array.isArray(list)) {
  console.error("check-staged-manifest: list is not an array")
  process.exit(1)
}
const rows = list.filter((row) => row && row.name === name)
if (rows.length !== 1 || !Array.isArray(rows[0].manifest_digests)) {
  console.error("check-staged-manifest: list has no single manifest_digests row for " + name)
  process.exit(1)
}
process.stdout.write(rows[0].manifest_digests.join("\n"))
' "$list" "$name")"

if ! grep -qxF -- "$actual" <<<"$expected"; then
  echo "check-staged-manifest: manifest digest mismatch for $name" >&2
  echo "  list:   ${expected//$'\n'/, }" >&2
  echo "  staged: $actual" >&2
  exit 1
fi
