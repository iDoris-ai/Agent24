# a24-pdf2docx — third-party notices

a24-pdf2docx is the optional PDF → Word converter that Agent24 downloads on demand. It is a
separate program: Agent24 runs it as a child process and reads only its exit code. It is not
part of the Agent24 application.

Because it includes PyMuPDF / MuPDF, **this component as a whole is distributed under the
GNU Affero General Public License v3.0** (`licenses/PyMuPDF-COPYING`). The complete
corresponding source is published in the same GitHub Release as
`a24-pdf2docx-<version>-source.tar.gz` (see `licenses/SOURCE.txt`). It contains the original
source archives of every component listed below, our patches, and the build scripts.

The component does **not** contain FFmpeg or any other video library: OpenCV is built from
source with only the `core`, `imgproc` and `imgcodecs` modules (plus their dependencies `flann`
and `geometry`), without `videoio`, and links only macOS system libraries.

| Component | Version | License | License text in this package |
|---|---|---|---|
| a24-pdf2docx entry script and patches | — | Apache-2.0 (Agent24) | `licenses/a24_pdf2docx.py`, `licenses/patches/`, `licenses/opencv/` |
| PyMuPDF | 1.28.2 | AGPL-3.0 | `licenses/PyMuPDF-COPYING` |
| MuPDF (inside PyMuPDF) | 1.28.2 | AGPL-3.0 | `licenses/PyMuPDF-COPYING` |
| ↳ extract, jbig2dec | (MuPDF 1.28.2) | AGPL-3.0 | `licenses/PyMuPDF-COPYING`, `licenses/third-party/mupdf/jbig2dec-LICENSE` |
| ↳ FreeType | (MuPDF 1.28.2) | FreeType License (FTL) | `licenses/third-party/mupdf/freetype-FTL.TXT`, `freetype-LICENSE.TXT` |
| ↳ HarfBuzz | (MuPDF 1.28.2) | MIT ("Old MIT") | `licenses/third-party/mupdf/harfbuzz-COPYING` |
| ↳ Little CMS (lcms2mt) | (MuPDF 1.28.2) | MIT | `licenses/third-party/mupdf/lcms2-LICENSE` |
| ↳ OpenJPEG | (MuPDF 1.28.2) | BSD-2-Clause | `licenses/third-party/mupdf/openjpeg-LICENSE` |
| ↳ libjpeg (IJG) | (MuPDF 1.28.2) | IJG License | `licenses/third-party/mupdf/libjpeg-README` |
| ↳ zlib | (MuPDF 1.28.2) | Zlib | `licenses/third-party/mupdf/zlib-LICENSE` |
| ↳ Brotli | (MuPDF 1.28.2) | MIT | `licenses/third-party/mupdf/brotli-LICENSE` |
| ↳ Gumbo | (MuPDF 1.28.2) | Apache-2.0 | `licenses/third-party/mupdf/gumbo-parser-COPYING` |
| ↳ cmark-gfm | (MuPDF 1.28.2) | BSD-2-Clause and others | `licenses/third-party/mupdf/cmark-gfm-COPYING` |
| ↳ MuJS | (MuPDF 1.28.2) | ISC | `licenses/third-party/mupdf/mujs-COPYING` |
| ↳ Tesseract | (MuPDF 1.28.2) | Apache-2.0 | `licenses/third-party/mupdf/tesseract-LICENSE` |
| ↳ Leptonica | (MuPDF 1.28.2) | BSD-2-Clause | `licenses/third-party/mupdf/leptonica-LICENSE.txt` |
| ↳ Zint | (MuPDF 1.28.2) | BSD-3-Clause | `licenses/third-party/mupdf/zint-LICENSE` |
| ↳ ZXing-C++ | (MuPDF 1.28.2) | Apache-2.0 | `licenses/third-party/mupdf/zxing-cpp-LICENSE` |
| pdf2docx (patched, see `licenses/patches/`) | 0.5.13 | MIT | `licenses/pdf2docx-0.5.13/` |
| OpenCV (opencv-python-headless, built from source, see `licenses/opencv/`) | 5.0.0.93 | Apache-2.0 | `licenses/opencv_python_headless-5.0.0.93/LICENSE.txt` |
| ↳ FLANN | (OpenCV 5.0) | BSD-3-Clause | `licenses/third-party/opencv/flann-LICENSE.txt` |
| ↳ Carotene (NVIDIA) | (OpenCV 5.0) | BSD-3-Clause | `licenses/third-party/opencv/carotene-LICENSE.txt` |
| ↳ libpng | (OpenCV 5.0) | libpng License | `licenses/third-party/opencv/libpng-LICENSE` |
| ↳ zlib | (OpenCV 5.0) | Zlib | `licenses/third-party/opencv/zlib-LICENSE` |
| ↳ Rubik font | (OpenCV 5.0) | SIL OFL 1.1 | `licenses/third-party/opencv/Rubik-OFL.txt` |
| NumPy | 2.5.5 | BSD-3-Clause and others | `licenses/numpy-2.5.5/` |
| ↳ OpenBLAS, LAPACK (scipy-openblas64) | 0.3.34.237.2 | BSD-3-Clause | `licenses/numpy-2.5.5/` |
| ↳ libgfortran (GCC runtime) | (NumPy wheel) | GPL-3.0-or-later WITH GCC-exception-3.1 | `licenses/numpy-2.5.5/` |
| lxml | 6.2.0 | BSD-3-Clause | `licenses/lxml-6.2.0/` |
| ↳ libxml2, libxslt, libexslt | 2.14.6 / 1.1.43 | MIT | `licenses/lxml-6.2.0/` (LICENSES.txt) |
| ↳ GNU libiconv | 1.18 | LGPL-2.1-or-later | `licenses/third-party/lxml/libiconv-COPYING.LIB` |
| ↳ zlib | 1.4 | Zlib | `licenses/lxml-6.2.0/` (LICENSES.txt) |
| python-docx | 1.2.0 | MIT | `licenses/python_docx-1.2.0/` |
| fontTools | 4.69.1 | MIT | `licenses/fonttools-4.69.1/` |
| Python Fire | 0.7.1 | Apache-2.0 | `licenses/fire-0.7.1/` |
| termcolor | 3.3.0 | MIT | `licenses/termcolor-3.3.0/` |
| typing_extensions | 4.16.0 | PSF-2.0 | `licenses/typing_extensions-4.16.0/` |
| CPython (python-build-standalone 20261124) | 3.12.16 | PSF-2.0 | `licenses/CPython-LICENSE.txt` |
| ↳ OpenSSL | 3.5.9 | Apache-2.0 | `licenses/third-party/cpython/LICENSE.openssl-3.txt` |
| ↳ Expat | 2.11.0 | MIT | `licenses/third-party/cpython/LICENSE.expat.txt` |
| ↳ mpdecimal | 4.0.0 | BSD-2-Clause | `licenses/third-party/cpython/LICENSE.mpdecimal.txt` |
| ↳ libffi | 3.8.1 | MIT | `licenses/third-party/cpython/LICENSE.libffi.txt` |
| ↳ bzip2 | 1.0.8 | bzip2-1.0.6 | `licenses/third-party/cpython/LICENSE.bzip2.txt` |
| ↳ XZ Utils (liblzma) | 5.8.4 | 0BSD | `licenses/third-party/cpython/LICENSE.liblzma.txt` |
| ↳ SQLite | 3.54.1 | Public domain | `licenses/third-party/cpython/LICENSE.sqlite.txt` |
| ↳ libuuid | 1.0.3 | BSD-3-Clause | `licenses/third-party/cpython/LICENSE.libuuid.txt` |
| PyInstaller bootloader | 6.22.3 | GPL-2.0-or-later with the PyInstaller bootloader exception | `licenses/pyinstaller-6.22.3/` |

Notes

- "↳" rows are libraries compiled into the component above them. For MuPDF and OpenCV the
  source is inside that component's archive; for lxml (libiconv, libxml2, libxslt, zlib), CPython
  (OpenSSL, Expat, mpdecimal, libffi, bzip2, XZ, SQLite, libuuid) and NumPy (OpenBLAS, with its
  build repository openblas-libs) the source archives are included separately. Every archive is
  in `upstream/` of the source bundle and listed with its sha256 in `licenses/build/sources.lock`.
- CPython also uses the macOS system zlib, libedit and ncurses; they are not included.
- GNU libiconv is statically linked into lxml. Under LGPL-2.1 you may modify it and relink:
  the complete source of this component and its build script are in the source bundle.
- The libgfortran row: it is the runtime library of the GCC compiler that built OpenBLAS. It is
  covered by the GCC Runtime Library Exception, which permits distribution as part of this
  program, and as a library shipped with the compiler it falls under the "System Libraries"
  exclusion of AGPL-3.0 §1, so its source is not part of the corresponding source.
- `_internal/cv2/LICENSE-3RD-PARTY.txt` is the generic file shipped with every opencv-python
  build. It lists libraries (FFmpeg, Qt and others) that this build does not contain.
- The PyInstaller bootloader exception permits distributing the bootloader with programs of any
  license.
