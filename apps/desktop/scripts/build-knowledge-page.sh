#!/bin/bash
# Builds the knowledge page the local WeKnora Lite serves (FU-271) into
# assets/knowledge-page. The Lite is headless: it serves the page only from a
# directory the host names. Source = the commit the Lite itself is pinned to
# (src/main/weknora-lite-pin.ts), so page and server always match.
#
#   scripts/build-knowledge-page.sh <WeKnora checkout>
#
# Run it again whenever the pin changes; knowledge-page.test.ts fails until then.
set -euo pipefail
repo="${1:?usage: build-knowledge-page.sh <WeKnora checkout>}"
here="$(cd "$(dirname "$0")/.." && pwd)"
sha="$(sed -n "s/^  sourceSha: '\([0-9a-f]\{40\}\)',$/\1/p" "$here/src/main/weknora-lite-pin.ts")"
[ -n "$sha" ] || { echo "no pinned sourceSha" >&2; exit 1; }
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git -C "$repo" archive "$sha" frontend LICENSE | tar -x -C "$work"
cd "$work/frontend"
npm ci --ignore-scripts --no-audit --no-fund >/dev/null
npm run build:embed-admin
out="$here/assets/knowledge-page"
rm -rf "$out"
cp -R dist-embed-admin "$out"
# What the bundle contains: WeKnora's own code plus these packages.
{
  printf 'This knowledge page is built from WeKnora %s (frontend/src/embed-admin).\n' "$sha"
  printf 'It bundles the packages below. DOMPurify is used under the Apache License 2.0.\n'
  for pkg in vue @vue/shared @vue/reactivity @vue/runtime-core @vue/runtime-dom vue-router marked dompurify; do
    printf '\n===== %s %s =====\n\n' "$pkg" "$(node -p "require('./node_modules/$pkg/package.json').version")"
    cat "node_modules/$pkg/LICENSE" 2>/dev/null || cat "node_modules/$pkg/LICENSE.md"
  done
  printf '\n===== WeKnora =====\n\n'
  cat "$work/LICENSE"
} > "$out/THIRD_PARTY_NOTICES.txt"
node -e '
const fs = require("fs"), path = require("path"), crypto = require("crypto")
const [out, sourceSha] = process.argv.slice(1)
const files = {}
for (const name of ["embed-admin.html", ...fs.readdirSync(path.join(out, "assets")).sort().map((f) => "assets/" + f)]) {
  files[name] = crypto.createHash("sha256").update(fs.readFileSync(path.join(out, name))).digest("hex")
}
fs.writeFileSync(path.join(out, "source.json"), JSON.stringify({ sourceSha, files }, null, 2) + "\n")
' "$out" "$sha"
