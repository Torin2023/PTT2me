#!/bin/bash
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
VERSION=2.0.4
NAME="sherpa-onnx-v$VERSION-osx-arm64-shared-lib"
SHA256=9a4eed2cc5315d1de1edd5bba8c826605f1c2e319410c50c900f1b5df172751c
CACHE="$ROOT/target/native"
ARCHIVE="$CACHE/$NAME.tar.bz2"
DEST="$CACHE/sherpa-onnx-$VERSION"
[[ "$(uname -s):$(uname -m)" == Darwin:arm64 ]] || {
    echo "PTT2me's native runtime requires an Apple Silicon Mac" >&2
    exit 1
}
[[ $# -le 1 ]] || { echo "usage: $0 [verified-archive-path]" >&2; exit 2; }
[[ ! -L "$ROOT/target" && ! -L "$CACHE" && ! -L "$DEST" && ! -L "$DEST/lib" ]] || {
    echo "refusing a symlinked native cache directory" >&2
    exit 1
}
mkdir -p "$CACHE"
STAGING="$(mktemp -d "$CACHE/.sherpa-XXXXXX")"
trap 'rm -rf -- "$STAGING"' EXIT
check_archive() {
    [[ -f "$1" && ! -L "$1" ]] &&
        [[ "$(shasum -a 256 "$1" | awk '{print $1}')" == "$SHA256" ]]
}
if ! check_archive "$ARCHIVE"; then
    if [[ $# -eq 1 ]]; then
        cp -- "$1" "$STAGING/$NAME.tar.bz2"
    else
        curl --fail --silent --show-error --location --proto '=https' \
            --connect-timeout 20 --max-time 900 --max-filesize 9616335 \
            --output "$STAGING/$NAME.tar.bz2" \
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/v$VERSION/$NAME.tar.bz2"
    fi
    check_archive "$STAGING/$NAME.tar.bz2" || {
        echo "sherpa-onnx archive SHA-256 mismatch" >&2
        exit 1
    }
    mv -f -- "$STAGING/$NAME.tar.bz2" "$ARCHIVE"
fi
tar -xjf "$ARCHIVE" -C "$STAGING" "$NAME/lib"
mkdir -p "$DEST/lib"
# Only the two linked arm64 libraries are needed. Restoring the checked inputs
# atomically also replaces any stale symlink at the destination.
for lib in libsherpa-onnx-c-api.dylib libonnxruntime.dylib; do
    input="$STAGING/$NAME/lib/$lib"
    [[ -f "$input" && ! -L "$input" && "$(lipo -archs "$input")" == arm64 ]] || {
        echo "missing or invalid library in verified archive: $lib" >&2
        exit 1
    }
    mv -f -- "$input" "$DEST/lib/$lib"
done
echo "Verified sherpa-onnx $VERSION native runtime"
