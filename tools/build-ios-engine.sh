#!/usr/bin/env bash
# The engine of remote connections (the fastwire submodule) for the iOS app: one static library for
# iPhones and one for the simulator, target/ios-engine/<rust target>/libfastremote_engine.a, with
# everything it needs in it. tools/build-ios-ffi.sh runs this.
#   FASTREMOTE_ENGINE_DEPS  where its dependencies are built and kept (~/fastp2p-dev/cross)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WIRE="$ROOT/fastwire"
DEPS="${FASTREMOTE_ENGINE_DEPS:-$HOME/fastp2p-dev/cross}"
OUT="$ROOT/target/ios-engine"
PYTHON="${PYTHON:-python3}"

if [[ ! -f $WIRE/CMakeLists.txt ]]; then
  echo "error: no engine sources (git submodule update --init fastwire)" >&2
  exit 1
fi
mkdir -p "$OUT"

build() { # engine target, SDK, rust target
  local work="$OUT/build-$1" prefix="$DEPS/prefix/$1"
  cmake -S "$WIRE" -B "$work" -DCMAKE_BUILD_TYPE=MinSizeRel \
    -DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_SYSROOT="$2" -DCMAKE_OSX_ARCHITECTURES=arm64 \
    -DCMAKE_OSX_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}" \
    -DFASTP2P_BUILD_SHARED=OFF -DFASTP2P_BUILD_ENGINE=OFF -DFASTWIRE_TESTS=OFF -DFASTP2P_DEPS_ROOT="$prefix"
  cmake --build "$work" --target fastp2p --parallel 4
  mkdir -p "$OUT/$3"
  xcrun libtool -static -no_warning_for_no_symbols -o "$OUT/$3/libfastremote_engine.a" "$work"/libfastp2p*.a \
    "$prefix"/lib/lib{ngtcp2_crypto_ossl,ngtcp2,curl,json-c,ssl,crypto}.a
}

# One after the other: they unpack the same sources.
for target in ios-arm64 ios-simulator-arm64; do
  "$PYTHON" "$WIRE/scripts/build-deps.py" "$target" --work "$DEPS"
done
pids=()
build ios-arm64 iphoneos aarch64-apple-ios > "$OUT/ios-arm64.log" 2>&1 & pids+=($!)
build ios-simulator-arm64 iphonesimulator aarch64-apple-ios-sim > "$OUT/ios-simulator-arm64.log" 2>&1 & pids+=($!)
for pid in "${pids[@]}"; do
  wait "$pid" || { tail -n 40 "$OUT"/*.log >&2; exit 1; }
done
ls -l "$OUT"/*/libfastremote_engine.a
