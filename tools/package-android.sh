#!/usr/bin/env bash
# Builds the signed release APK: dist/FastRemote-android-<version>.apk (version from
# mobile/android/version.properties).
#   tools/package-android.sh             Rust library, then the APK
#   tools/package-android.sh --skip-ffi  the APK only (tools/build-android-ffi.sh already ran)
#
# Every Android release must be signed with the same key, or installed copies can't update.
# The key comes from UULAN_ANDROID_KEYSTORE* (CI, from the ANDROID_KEYSTORE* secrets), else
# mobile/android/keystore.properties, else ~/fastremote-android-release.properties (see
# mobile/android/app/build.gradle.kts). Fails without one, and when the APK's certificate isn't
# FastRemote's release certificate (RELEASE_CERT_SHA256 below).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ANDROID_DIR="$ROOT/mobile/android"
export ANDROID_HOME="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
# SHA-256 of the certificate in ~/fastremote-android-release.jks (made 2026-12-30, valid to 2126).
RELEASE_CERT_SHA256=c0cc1dc625d323f269db11e46a80cfa14a726b773e3405fad1257b59c6f69e04

version=$(sed -n 's/^versionName=//p' "$ANDROID_DIR/version.properties" | tr -d '[:space:]')
[[ -n $version ]] || { echo "no versionName in $ANDROID_DIR/version.properties" >&2; exit 1; }

if [[ ${1:-} != --skip-ffi ]]; then
  "$ROOT/tools/build-android-ffi.sh"
fi

printf 'sdk.dir=%s\n' "$ANDROID_HOME" > "$ANDROID_DIR/local.properties"
out="$ANDROID_DIR/app/build/outputs/apk/release"
rm -rf "$out"
(cd "$ANDROID_DIR" && ./gradlew -q :app:assembleRelease)
apk="$out/app-release.apk"
if [[ ! -f $apk ]]; then
  echo "no signed APK in $out: no release key (see the top of this script)" >&2
  exit 1
fi

apksigner=$(ls -d "$ANDROID_HOME"/build-tools/*/apksigner | sort -V | tail -1)
cert=$("$apksigner" verify --print-certs "$apk" | sed -n 's/^.*Signer.* certificate SHA-256 digest: //p' | head -1)
if [[ $cert != "$RELEASE_CERT_SHA256" ]]; then
  echo "$apk is signed with certificate $cert, not FastRemote's release certificate" >&2
  exit 1
fi

mkdir -p "$ROOT/dist"
cp "$apk" "$ROOT/dist/.FastRemote-android.apk.tmp"
mv -f "$ROOT/dist/.FastRemote-android.apk.tmp" "$ROOT/dist/FastRemote-android-$version.apk"
echo "dist/FastRemote-android-$version.apk (versionName $version, signed with the release key)"
