#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"

# The engine of remote connections, linked in.
"$ROOT/tools/build-ios-engine.sh"
export FASTREMOTE_ENGINE_LIBS="$ROOT/target/ios-engine"

echo "Building uulan-mobile-ffi for iOS (device + simulator, deployment target $IPHONEOS_DEPLOYMENT_TARGET)..."
# The crate is a Rust library (the Mac app links it as one); the static library is asked for here.
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo rustc --release -p uulan-mobile-ffi --lib --target "$target" --crate-type staticlib
done

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT
HEADERS_DIR="$STAGE_DIR/include"
mkdir -p "$HEADERS_DIR"

cp -f "$ROOT/crates/mobile-ffi/include/uulan_mobile.h" "$HEADERS_DIR/uulan_mobile.h"
cp -f "$ROOT/crates/mobile-ffi/include/fastremote_mobile.h" "$HEADERS_DIR/fastremote_mobile.h"
cat > "$HEADERS_DIR/module.modulemap" <<'EOF'
module UulanMobileFFI {
    header "uulan_mobile.h"
    header "fastremote_mobile.h"
    export *
}
EOF

OUT_DIR="$ROOT/mobile/ios/Frameworks/UulanMobileFFI.xcframework"
mkdir -p "$(dirname "$OUT_DIR")"
rm -rf "$OUT_DIR"

xcodebuild -create-xcframework \
  -library "$ROOT/target/aarch64-apple-ios/release/libuulan_mobile.a" \
  -headers "$HEADERS_DIR" \
  -library "$ROOT/target/aarch64-apple-ios-sim/release/libuulan_mobile.a" \
  -headers "$HEADERS_DIR" \
  -output "$OUT_DIR"

echo "Generated $OUT_DIR:"
find "$OUT_DIR" -maxdepth 4
