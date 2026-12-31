#!/bin/sh
# Builds agent24d's system-authentication helper (CORE-2 D7) into $1 (default:
# the current directory). macOS only: it links the system's LocalAuthentication.
# The daemon looks for `agent24-sysauth` next to its own binary, nowhere else.
set -eu
out="${1:-.}"
here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$out"
# Same floor as engines/pdfkit/build.sh: left to swiftc, the oldest macOS the
# helper starts on would be the build machine's own.
xcrun swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos13.0" \
  -framework LocalAuthentication \
  -o "$out/agent24-sysauth" "$here/main.swift"
