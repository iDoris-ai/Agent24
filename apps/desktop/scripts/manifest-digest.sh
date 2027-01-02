#!/usr/bin/env bash
# Print the manifest digest of one file: `sha256:` plus the lowercase hex of
# its exact bytes. This is `agent24_os_proto::manifest::manifest_digest`
# (rust/crates/agent24-os-proto/src/manifest.rs). The development-install
# record stores that digest against the package name; it hashes the whole
# `domain-os.yml`, including a top-level `integrity` section when the file
# has one.
set -euo pipefail

manifest_digest_file() {
  local file="$1" hex
  [[ -f "$file" ]] || { echo "manifest-digest: missing $file" >&2; return 1; }
  if command -v shasum >/dev/null 2>&1; then
    hex="$(shasum -a 256 "$file" | awk 'NR==1 { print $1 }')"
  elif command -v sha256sum >/dev/null 2>&1; then
    hex="$(sha256sum "$file" | awk 'NR==1 { print $1 }')"
  else
    echo "manifest-digest: need shasum or sha256sum" >&2
    return 1
  fi
  [[ "$hex" =~ ^[0-9a-f]{64}$ ]] || { echo "manifest-digest: bad hash of $file" >&2; return 1; }
  printf 'sha256:%s\n' "$hex"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  [[ $# -eq 1 ]] || { echo "usage: manifest-digest.sh <file>" >&2; exit 1; }
  manifest_digest_file "$1"
fi
