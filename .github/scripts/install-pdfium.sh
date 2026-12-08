#!/usr/bin/env bash
# Downloads the pinned prebuilt PDFium library, verifies its SHA-256, unpacks it into <dir>,
# and exports PDFIUM_LIBRARY for the harness.
#   install-pdfium.sh <dir>
# Needs PDFIUM_RELEASE and PDFIUM_SHA256.
set -euo pipefail

dir=${1:?usage: install-pdfium.sh <dir>}
release=${PDFIUM_RELEASE:?PDFIUM_RELEASE is not set}
sha256=${PDFIUM_SHA256:?PDFIUM_SHA256 is not set}

mkdir -p "$dir"
curl -sSfL -o "$dir/pdfium.tgz" \
  "https://github.com/bblanchon/pdfium-binaries/releases/download/${release}/pdfium-linux-x64.tgz"
echo "${sha256}  $dir/pdfium.tgz" | sha256sum -c -
tar -xzf "$dir/pdfium.tgz" -C "$dir"
echo "PDFIUM_LIBRARY=$dir/lib/libpdfium.so" >> "${GITHUB_ENV:?}"
