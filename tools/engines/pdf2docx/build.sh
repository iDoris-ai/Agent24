#!/bin/sh
# Build a24-pdf2docx onedir for macOS arm64.
set -eu

ENGINE_VERSION=0.5.13-a24.2
PYTHON_URL="https://github.com/astral-sh/python-build-standalone/releases/download/20261124/cpython-3.12.16%2B20261124-aarch64-apple-darwin-install_only.tar.gz"
# 与上游 SHA256SUMS 核对过（11-28）。
PYTHON_SHA256=431b99a9c2cdd37ad9b06e425be0e520d2dbce0552abe454257abef592fe3634
# PyMuPDF 的 wheel 只带一行许可说明；AGPL-3.0 全文取其源码仓库同版本的 COPYING（钉 sha256）。
PYMUPDF_COPYING_URL="https://raw.githubusercontent.com/pymupdf/PyMuPDF/1.28.2/COPYING"
PYMUPDF_COPYING_SHA256=57c8ff33c9c0cfc3ef00e650a1cc910d7ee479a8bc509f6c9209a7c2a11399d6
OPENCV_SDIST_URL=https://files.pythonhosted.org/packages/1d/99/76b7c80252aa83c1af16393454aafd125a0287101afe8deb0a6821af0e30/opencv_python_headless-5.0.0.93.tar.gz
OPENCV_SDIST_SHA256=b82f9831daab90b725c7c1ee1b36cb5732c367096ac76d119e64e14eb70d5f3c

if [ "$#" -ne 2 ]; then
  echo "usage: build.sh <work_dir> <out_dir>" >&2
  exit 2
fi

work_dir=$1
out_dir=$2
here=$(CDPATH= cd "$(dirname "$0")" && pwd)

mkdir -p "$work_dir" "$out_dir"

tarball="$work_dir/cpython-3.12.16+20261124-aarch64-apple-darwin-install_only.tar.gz"
if [ ! -f "$tarball" ]; then
  curl -fsSL -o "$tarball" "$PYTHON_URL"
fi

got=$(shasum -a 256 "$tarball")
got=${got%% *}
if [ "$got" != "$PYTHON_SHA256" ]; then
  echo "sha256 mismatch: got $got expected $PYTHON_SHA256" >&2
  exit 1
fi

if [ ! -x "$work_dir/python/bin/python3" ]; then
  tar -xzf "$tarball" -C "$work_dir"
fi

# 编 cv2：从钉版源码包自编 opencv-python-headless（不带 FFmpeg/videoio）。
opencv_sdist="$work_dir/opencv_python_headless-5.0.0.93.tar.gz"
if [ ! -f "$opencv_sdist" ]; then
  curl -fsSL -o "$opencv_sdist" "$OPENCV_SDIST_URL"
fi
got=$(shasum -a 256 "$opencv_sdist")
got=${got%% *}
if [ "$got" != "$OPENCV_SDIST_SHA256" ]; then
  echo "sha256 mismatch: got $got expected $OPENCV_SDIST_SHA256" >&2
  exit 1
fi

rm -rf "$work_dir/opencv-src" "$work_dir/opencv-venv" "$work_dir/opencv-wheel" "$work_dir/opencv-wheels" "$work_dir/pyinstaller-wheels"
mkdir -p "$work_dir/opencv-src"
tar -xzf "$opencv_sdist" -C "$work_dir/opencv-src"
opencv_src="$work_dir/opencv-src/opencv_python_headless-5.0.0.93"
for p in "$here/opencv"/*.patch; do
  if [ -f "$p" ]; then
    patch -p1 --forward -d "$opencv_src" < "$p"
  fi
done

"$work_dir/python/bin/python3" -m venv "$work_dir/opencv-venv"
# 构建依赖按 macOS 13 arm64 取 wheel，先按锁文件 hash 下载，再离线装。
"$work_dir/opencv-venv/bin/python" -m pip download --only-binary=:all: --platform macosx_13_0_arm64 \
  --python-version 3.12 --implementation cp --no-deps --require-hashes \
  -r "$here/opencv/build.lock" -d "$work_dir/opencv-wheels"
"$work_dir/opencv-venv/bin/python" -m pip install --no-index --no-deps --require-hashes \
  --find-links "$work_dir/opencv-wheels" -r "$here/opencv/build.lock"

# PATH 用锁里的 cmake，不用系统的。
(
  PATH="$work_dir/opencv-venv/bin:$PATH"
  MACOSX_DEPLOYMENT_TARGET=13.0
  ENABLE_HEADLESS=1
  CMAKE_BUILD_PARALLEL_LEVEL=${A24_BUILD_JOBS:-6}
  CMAKE_ARGS="-DBUILD_LIST=core,imgproc,imgcodecs,python3 -DWITH_FFMPEG=OFF -DVIDEOIO_ENABLE_PLUGINS=OFF -DWITH_AVFOUNDATION=OFF -DWITH_OPENEXR=OFF -DBUILD_OPENEXR=OFF -DWITH_JASPER=OFF -DWITH_OPENJPEG=OFF -DWITH_TIFF=OFF -DWITH_WEBP=OFF -DWITH_AVIF=OFF -DWITH_JPEGXL=OFF -DWITH_SPNG=OFF -DBUILD_PNG=ON -DWITH_JPEG=OFF -DBUILD_ZLIB=ON -DWITH_IPP=OFF -DWITH_ITT=OFF -DWITH_OPENCL=OFF -DWITH_PROTOBUF=OFF -DWITH_LAPACK=OFF -DWITH_EIGEN=OFF -DWITH_ADE=OFF -DWITH_KLEIDICV=OFF -DWITH_UNIFONT=OFF -DWITH_FASTCV=OFF -DWITH_TBB=OFF -DWITH_OPENMP=OFF -DWITH_IMGCODEC_HDR=OFF -DWITH_IMGCODEC_SUNRASTER=OFF -DWITH_IMGCODEC_PXM=OFF -DWITH_IMGCODEC_PFM=OFF -DWITH_GDAL=OFF -DWITH_GDCM=OFF"
  export PATH MACOSX_DEPLOYMENT_TARGET ENABLE_HEADLESS CMAKE_BUILD_PARALLEL_LEVEL CMAKE_ARGS
  "$work_dir/opencv-venv/bin/pip" wheel --no-build-isolation --no-deps -w "$work_dir/opencv-wheel" "$opencv_src"
)

opencv_whl=""
opencv_whl_n=0
for f in "$work_dir/opencv-wheel"/opencv_python_headless-5.0.0.93-*.whl; do
  if [ -f "$f" ]; then
    opencv_whl=$f
    opencv_whl_n=$((opencv_whl_n + 1))
  fi
done
if [ "$opencv_whl_n" -ne 1 ]; then
  echo "expected exactly one opencv_python_headless-5.0.0.93 wheel, got $opencv_whl_n" >&2
  exit 1
fi

# 每次新建 venv：旧 venv 里已打过补丁的 pdf2docx 会让 patch --forward 失败（Codex L12-1 C3）。
rm -rf "$work_dir/venv" "$work_dir/wheels"
"$work_dir/python/bin/python3" -m venv "$work_dir/venv"
venv="$work_dir/venv"
# 依赖按 macOS 13 arm64 取 wheel（产品最低系统 13），不用构建机自己的平台：
# 先按锁文件的 hash 下载，再离线装。
wheels="$work_dir/wheels"
"$venv/bin/python" -m pip download --only-binary=:all: --platform macosx_13_0_arm64 \
  --python-version 3.12 --implementation cp --no-deps --require-hashes \
  -r "$here/requirements.lock" -d "$wheels"
"$venv/bin/python" -m pip install --no-index --no-deps --require-hashes \
  --find-links "$wheels" -r "$here/requirements.lock"
"$venv/bin/python" -m pip install --no-index --no-deps "$opencv_whl"
"$venv/bin/python" -m pip download --only-binary=:all: --platform macosx_13_0_arm64 \
  --python-version 3.12 --implementation cp --no-deps --require-hashes \
  -r "$here/pyinstaller.lock" -d "$work_dir/pyinstaller-wheels"
"$venv/bin/python" -m pip install --no-index --no-deps --require-hashes \
  --find-links "$work_dir/pyinstaller-wheels" -r "$here/pyinstaller.lock"

site=$("$venv/bin/python" -c "import sysconfig; print(sysconfig.get_path('purelib'))")
for p in "$here/patches"/*.patch; do
  if [ -f "$p" ]; then
    patch -p1 --forward -d "$site" < "$p"
  fi
done
if grep -q '| fitz.TEXT_MEDIABOX_CLIP' "$site/pdf2docx/page/RawPageFitz.py"; then
  echo "patch failed: TEXT_MEDIABOX_CLIP still present" >&2
  exit 1
fi

mkdir -p "$out_dir/dist"
"$venv/bin/pyinstaller" \
  --onedir \
  --noconfirm \
  --name a24-pdf2docx \
  --exclude-module tkinter \
  --workpath "$work_dir/pyinstaller" \
  --specpath "$work_dir" \
  --distpath "$out_dir/dist" \
  "$here/a24_pdf2docx.py"

dist="$out_dir/dist/a24-pdf2docx"

# 产品最低支持 macOS 13（engines/pdfkit/build.sh 同一口径）：包里任何 Mach-O 要求更高就失败。
too_new=$(find "$dist" -type f \( -perm -u+x -o -name '*.dylib' -o -name '*.so' \) -print | while read -r f; do
  minos=$(otool -l "$f" 2>/dev/null | awk '/LC_BUILD_VERSION/{b=1} b&&/minos/{print $2; exit}')
  [ -n "$minos" ] || continue
  major=${minos%%.*}
  if [ "$major" -gt 13 ]; then echo "$minos $f"; fi
done)
if [ -n "$too_new" ]; then
  echo "binaries need a macOS newer than 13:" >&2
  echo "$too_new" >&2
  exit 1
fi

# 不得带 FFmpeg/x264/TclTk，也不得有 cv2/.dylibs。
forbidden=$(find "$dist" \( \
  \( -type f \( \
    -name 'libav*' -o -name 'libsw*' -o -name 'libpostproc*' \
    -o -name 'libx264*' -o -name 'libx265*' -o -name '*ffmpeg*' \
    -o -name 'libtcl*' -o -name 'libtk*' \
  \) \) \
  -o -path '*/cv2/.dylibs' -o -path '*/cv2/.dylibs/*' \
\) -print)
if [ -n "$forbidden" ]; then
  echo "forbidden libraries in dist:" >&2
  echo "$forbidden" >&2
  exit 1
fi

cv2so="$dist/_internal/cv2/cv2.abi3.so"
if [ ! -f "$cv2so" ]; then
  echo "missing $cv2so" >&2
  exit 1
fi
bad_deps=$(otool -L "$cv2so" | awk 'NR > 1 {
  sub(/^[ \t]+/, "")
  p = $1
  if (p ~ /^\/usr\/lib\//) next
  if (p ~ /^\/System\/Library\//) next
  print p
}')
if [ -n "$bad_deps" ]; then
  echo "cv2.abi3.so has non-system dependencies:" >&2
  echo "$bad_deps" >&2
  exit 1
fi

lic="$dist/licenses"
mkdir -p "$lic"

pdf2docx_lic=""
for f in "$site"/pdf2docx-*.dist-info/LICENSE "$site"/pdf2docx-*.dist-info/licenses/LICENSE; do
  if [ -f "$f" ]; then
    pdf2docx_lic=$f
    break
  fi
done
if [ -z "$pdf2docx_lic" ]; then
  echo "pdf2docx LICENSE not found" >&2
  exit 1
fi
cp "$pdf2docx_lic" "$lic/pdf2docx-LICENSE"

# PyMuPDF（含 MuPDF）：AGPL-3.0 全文，钉版下载并核对 sha256（wheel 里只有一行说明，Codex L12-1 C2）。
copying="$work_dir/PyMuPDF-1.28.2-COPYING"
if [ ! -f "$copying" ]; then
  curl -fsSL -o "$copying" "$PYMUPDF_COPYING_URL"
fi
got=$(shasum -a 256 "$copying")
got=${got%% *}
if [ "$got" != "$PYMUPDF_COPYING_SHA256" ]; then
  echo "sha256 mismatch for PyMuPDF COPYING: got $got" >&2
  exit 1
fi
cp "$copying" "$lic/PyMuPDF-COPYING"

{
  echo "Complete corresponding source: a24-pdf2docx-${ENGINE_VERSION}-source.tar.gz in the same GitHub Release."
  echo "It contains the following upstream archives (file sha256 url):"
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      ''|'#'*) continue ;;
    esac
    echo "$line"
  done < "$here/sources.lock"
} > "$lic/SOURCE.txt"

cp -R "$here/patches" "$lic/patches"
cp "$here/a24_pdf2docx.py" "$lic/a24_pdf2docx.py"

# 运行 venv 各发行版的许可文件；打包专用依赖不复制，但 pyinstaller 要复制（引导程序在包里）。
for di in "$site"/*.dist-info; do
  [ -d "$di" ] || continue
  base=$(basename "$di")
  name=${base%.dist-info}
  case "$name" in
    altgraph-*|macholib-*|pyinstaller_hooks_contrib-*|pyinstaller-hooks-contrib-*|setuptools-*|packaging-*|pip-*)
      continue
      ;;
  esac
  dest="$lic/$name"
  for f in "$di"/LICENSE* "$di"/COPYING* "$di"/NOTICE* "$di"/AUTHORS*; do
    if [ -f "$f" ]; then
      mkdir -p "$dest"
      cp "$f" "$dest/"
    fi
  done
  if [ -d "$di/licenses" ]; then
    mkdir -p "$dest"
    cp -R "$di/licenses" "$dest/licenses"
  fi
done

cpython_lic="$work_dir/python/lib/python3.12/LICENSE.txt"
if [ ! -f "$cpython_lic" ]; then
  echo "CPython LICENSE.txt not found" >&2
  exit 1
fi
cp "$cpython_lic" "$lic/CPython-LICENSE.txt"

if [ ! -f "$here/THIRD-PARTY-NOTICES.md" ]; then
  echo "THIRD-PARTY-NOTICES.md not found" >&2
  exit 1
fi
cp "$here/THIRD-PARTY-NOTICES.md" "$dist/THIRD-PARTY-NOTICES.md"

cp -R "$here/opencv" "$lic/opencv"
# MuPDF、OpenCV、lxml 内含库的许可原文（取自各自源码包，见 THIRD-PARTY-NOTICES.md）。
cp -R "$here/third-party-licenses" "$lic/third-party"
mkdir -p "$lic/build"
cp "$here/build.sh" "$here/requirements.lock" "$here/pyinstaller.lock" \
  "$here/sources.lock" "$here/make-source-bundle.sh" "$lic/build/"

archive="a24-pdf2docx-${ENGINE_VERSION}-darwin-arm64.tar.gz"
COPYFILE_DISABLE=1 tar -C "$out_dir/dist" -czf "$out_dir/$archive" a24-pdf2docx

sha=$(shasum -a 256 "$out_dir/$archive")
sha=${sha%% *}
echo "$sha  $archive" > "$out_dir/$archive.sha256"
size=$(stat -f %z "$out_dir/$archive")
printf '{"version":"%s","file":"%s","size":%s,"sha256":"%s"}\n' \
  "$ENGINE_VERSION" "$archive" "$size" "$sha"
