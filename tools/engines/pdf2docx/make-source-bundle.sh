#!/bin/sh
# Bundle corresponding source for a24-pdf2docx (AGPL-3.0 §6).
set -eu

if [ "$#" -ne 2 ]; then
  echo "usage: make-source-bundle.sh <work_dir> <out_dir>" >&2
  exit 2
fi

work_dir=$1
out_dir=$2
here=$(CDPATH= cd "$(dirname "$0")" && pwd)

ENGINE_VERSION=
while IFS= read -r line || [ -n "$line" ]; do
  case "$line" in
    ENGINE_VERSION=*)
      ENGINE_VERSION=${line#ENGINE_VERSION=}
      break
      ;;
  esac
done < "$here/build.sh"
if [ -z "$ENGINE_VERSION" ]; then
  echo "ENGINE_VERSION not found in build.sh" >&2
  exit 1
fi

mkdir -p "$work_dir/sources" "$out_dir"

while IFS= read -r line || [ -n "$line" ]; do
  case "$line" in
    ''|'#'*) continue ;;
  esac
  name=${line%% *}
  rest=${line#* }
  sum=${rest%% *}
  url=${rest#* }
  dest="$work_dir/sources/$name"
  if [ ! -f "$dest" ]; then
    curl -fsSL -o "$dest" "$url"
  fi
  got=$(shasum -a 256 "$dest")
  got=${got%% *}
  if [ "$got" != "$sum" ]; then
    echo "sha256 mismatch: $name got $got expected $sum" >&2
    exit 1
  fi
done < "$here/sources.lock"

bundle_root="$work_dir/bundle/a24-pdf2docx-${ENGINE_VERSION}-source"
rm -rf "$bundle_root"
mkdir -p "$bundle_root/engine" "$bundle_root/upstream"

for f in "$here"/*; do
  base=$(basename "$f")
  if [ "$base" = tests ]; then
    continue
  fi
  cp -R "$f" "$bundle_root/engine/"
done

while IFS= read -r line || [ -n "$line" ]; do
  case "$line" in
    ''|'#'*) continue ;;
  esac
  cp "$work_dir/sources/${line%% *}" "$bundle_root/upstream/"
done < "$here/sources.lock"

{
  echo "This is the corresponding source for a24-pdf2docx ${ENGINE_VERSION}."
  echo "engine/build.sh is the build script."
  echo "upstream/ contains original source of each component (sha256 in engine/sources.lock)."
  echo "Modifications to pdf2docx and OpenCV are in engine/patches and engine/opencv."
} > "$bundle_root/README.txt"

archive="a24-pdf2docx-${ENGINE_VERSION}-source.tar.gz"
COPYFILE_DISABLE=1 tar -czf "$out_dir/$archive" -C "$work_dir/bundle" "a24-pdf2docx-${ENGINE_VERSION}-source"

sha=$(shasum -a 256 "$out_dir/$archive")
sha=${sha%% *}
echo "$sha  $archive" > "$out_dir/$archive.sha256"
size=$(stat -f %z "$out_dir/$archive")
printf '{"file":"%s","size":%s,"sha256":"%s"}\n' "$archive" "$size" "$sha"
