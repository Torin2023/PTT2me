#!/bin/bash
# Build only on developer machines. The binary itself checks hosted isolation.
set -euo pipefail
case "${1:-}" in
  --build-only|--preflight|--run) ;;
  *) echo "Usage: $0 --build-only|--preflight|--run" >&2; exit 2 ;;
esac
[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]]
cd "$(dirname "$0")/.."
TARGET="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
APP="$TARGET/runtime-gui/RuntimeFixture.app"
EXEC="$APP/Contents/MacOS/RuntimeFixture"
if [[ "$1" != --build-only ]]; then
  exec "$EXEC" "$1"
fi
cargo build --locked --example runtime_gui_fixture --features test-support
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks"
cp "$TARGET/debug/examples/runtime_gui_fixture" "$EXEC"
for lib in libsherpa-onnx-c-api.dylib libonnxruntime.1.17.1.dylib; do
  cp -L "$TARGET/debug/examples/$lib" "$APP/Contents/Frameworks/$lib"
  codesign --force --sign - "$APP/Contents/Frameworks/$lib"
done
install_name_tool -add_rpath '@executable_path/../Frameworks' "$EXEC"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "https://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.ptt2me.runtime-fixture</string>
<key>CFBundleName</key><string>PTT2me Runtime Fixture</string>
<key>CFBundleExecutable</key><string>RuntimeFixture</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>15.0</string>
</dict></plist>
PLIST
codesign --force --sign - "$APP"
codesign --verify --strict --deep "$APP"
