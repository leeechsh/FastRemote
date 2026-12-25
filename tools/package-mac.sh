#!/bin/zsh
# Builds the Mac app and packages it as dist/FastRemote.app (signed), plus the bare binary
# dist/FastRemote for running from Terminal.
#   tools/package-mac.sh              build (release), package, sign
#   tools/package-mac.sh --no-build   package what target/release already has
#   tools/package-mac.sh --intel      for Intel Macs, as dist/intel/FastRemote.app (also with --no-build).
#                                     Needs `rustup target add x86_64-apple-darwin`.
#
# macOS ties the Screen Recording / Accessibility grants to the bundle id and the signing
# certificate. Releases are signed with FastRemote's own certificate ("FastRemote Release Signing", the
# MACOS_SIGN_P12 repository secret), so a build signed with it here, under the same bundle id,
# shares the released app's grants: allowed once, kept by every release and dev build.
#
# Signing, the first that is there:
#   $UULAN_SIGN_ID (identity name or SHA-1; CI sets it after importing the secret)
#   $UULAN_SIGN_P12, by default local/signing/FastRemote-signing.p12 (the same certificate; password
#     in p12-password next to it), imported into a keychain of its own under target/ (not the
#     login keychain, and not added to the keychain search list)
#   the first "Apple Development" or "Developer ID Application" identity in the keychain
#   ad-hoc: changes with every build, so the app has to be allowed again after each one
# $FASTREMOTE_ENGINE_LIB: FastPeer's libfastp2p.dylib, for remote connections. Without it the app
# has none, and shows nothing of them.
# $UULAN_BUNDLE_ID overrides the bundle id (io.github.leeechsh.fastremote).
set -eu
ROOT=${0:A:h:h}
zparseopts -D -F -- -no-build=no_build -intel=intel || exit 2
DIST=$ROOT/dist${intel:+/intel}
BIN=$ROOT/target/${intel:+x86_64-apple-darwin/}release/uulan
APP=$DIST/FastRemote.app
cd $ROOT

if [[ -z $no_build ]]; then
  if [[ -n $intel ]]; then
    # (Without it: 10.12, rustc's own.)
    MACOSX_DEPLOYMENT_TARGET=14.0 cargo build --release -p uulan --target x86_64-apple-darwin
  else
    cargo build --release -p uulan
  fi
fi
[[ -x $BIN ]] || { echo "no $BIN: build first"; exit 1; }

version=$(sed -n 's/^version = "\(.*\)"/\1/p' client/Cargo.toml | head -1)
build=$(date +%Y%m%d%H%M)

tmp=$DIST/.FastRemote.app.tmp
rm -rf $tmp
mkdir -p $tmp/Contents/MacOS $tmp/Contents/Resources
cp $BIN $tmp/Contents/MacOS/FastRemote
cp client/macos/AppIcon.icns $tmp/Contents/Resources/
sed -e "s/@VERSION@/$version/" -e "s/@BUILD@/$build/" client/macos/Info.plist > $tmp/Contents/Info.plist
printf 'APPL????' > $tmp/Contents/PkgInfo
if [[ -n ${UULAN_BUNDLE_ID:-} ]]; then
  /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $UULAN_BUNDLE_ID" $tmp/Contents/Info.plist
fi

id=${UULAN_SIGN_ID:-}
kc_args=()
p12=${UULAN_SIGN_P12:-$ROOT/local/signing/FastRemote-signing.p12}
if [[ -z $id && -f $p12 ]]; then
  kc=$ROOT/target/FastRemote-signing.keychain-db
  kpw_file=$ROOT/target/FastRemote-signing.keychain-pw
  if [[ ! -f $kc || ! -f $kpw_file || $p12 -nt $kc ]]; then
    search=("${(@f)$(security list-keychains -d user | tr -d ' "')}")
    rm -f $kc
    mkdir -p ${kc:h}
    (umask 077; openssl rand -hex 16 > $kpw_file)
    security create-keychain -p "$(<$kpw_file)" $kc
    security list-keychains -d user -s $search  # keep it out of the search list
    security set-keychain-settings $kc          # no auto-lock
    security unlock-keychain -p "$(<$kpw_file)" $kc
    security import $p12 -k $kc -P "$(<${p12:h}/p12-password)" -T /usr/bin/codesign >/dev/null
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$(<$kpw_file)" $kc >/dev/null
  fi
  security unlock-keychain -p "$(<$kpw_file)" $kc
  id=$(security find-identity -p codesigning $kc | awk '/"FastRemote Release Signing"/ {print $2; exit}')
  [[ -n $id ]] || { echo "no \"FastRemote Release Signing\" identity in $p12"; exit 1; }
  kc_args=(--keychain $kc)
fi
if [[ -z $id ]]; then
  id=$(security find-identity -v -p codesigning | awk '/"(Apple Development|Developer ID Application):/ {print $2; exit}')
fi
engine=
if [[ -n ${FASTREMOTE_ENGINE_LIB:-} ]]; then
  engine=$tmp/Contents/Frameworks/libfastp2p.dylib
  mkdir -p ${engine:h}
  cp -L $FASTREMOTE_ENGINE_LIB $engine
fi
if [[ -n $id ]]; then
  if [[ -n $engine ]]; then codesign --force --sign "$id" $kc_args --timestamp=none $engine; fi
  codesign --force --sign "$id" $kc_args --timestamp=none $tmp
  how="signed ($(codesign -dvv $tmp 2>&1 | sed -n 's/^Authority=\([^:]*\).*/\1/p' | head -1))"
else
  if [[ -n $engine ]]; then codesign --force --sign - $engine; fi
  codesign --force --sign - $tmp
  how="ad-hoc signed: Screen Recording / Accessibility must be allowed again after each update"
fi
codesign --verify --strict $tmp

# Swap in. For a running app macOS checks Screen Recording against its executable, which must
# still exist, and the bundle at the path it was launched from, which must carry the same
# signature identity. Delete the old bundle and the running FastRemote fails every capture until it
# is restarted; rename it and put the new one in its place and it keeps working. So a bundle
# FastRemote still runs from is kept as dist/.FastRemote.app.old-* and removed by a later run once unused.
pids_of() { lsof -t $1/Contents/MacOS/FastRemote 2>/dev/null | tr '\n' ' ' }
for stale in $DIST/.FastRemote.app.old-*(N) $APP.old(N); do
  if [[ -z $(pids_of $stale) ]]; then rm -rf $stale; fi
done
running=
if [[ -e $APP ]]; then
  running=$(pids_of $APP)
  prev=$DIST/.FastRemote.app.old-$(date +%s)
  mv $APP $prev
  mv $tmp $APP
  if [[ -z $running ]]; then rm -rf $prev; fi
else
  mv $tmp $APP
fi
cp $BIN $DIST/.FastRemote.tmp && mv -f $DIST/.FastRemote.tmp $DIST/FastRemote
echo "${APP#$ROOT/} $version ($build), ${UULAN_BUNDLE_ID:-io.github.leeechsh.fastremote}, $how"
if [[ -n $running ]]; then
  echo "FastRemote (pid ${running% }) still runs the previous build: quit and reopen it to use this one"
fi
