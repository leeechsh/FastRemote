#!/bin/zsh
# Makes FastRemote's own code-signing certificate, once, and gives it to this repository's CI:
#   tools/setup-signing.sh [OWNER/REPO]    (default: leeechsh/FastRemote; needs `gh auth login`)
#   tools/setup-signing.sh --local         only the files, nothing is uploaded
#
# Self-signed, not an Apple Developer ID. macOS ties Screen Recording / Accessibility to it: every
# release signed with it keeps them. Lose it and everyone has to allow them again after the next
# update, so BACK UP local/signing (not in git). A certificate that is there already is used again.
#   local/signing/FastRemote-signing.p12, p12-password    also used by tools/package-mac.sh
#   MACOS_SIGN_P12, MACOS_SIGN_P12_PASSWORD               the repository secrets (build.yml)
set -eu
ROOT=${0:A:h:h}
DIR=${FASTREMOTE_SIGNING_DIR:-$ROOT/local/signing}
P12=$DIR/FastRemote-signing.p12
PW=$DIR/p12-password
umask 077
mkdir -p $DIR
if [[ -f $P12 && -f $PW ]]; then
  echo "using the certificate in $DIR"
elif [[ -e $P12 || -e $PW ]]; then
  echo "only one of FastRemote-signing.p12 and p12-password is in $DIR: restore the other one from your backup" >&2
  exit 1
else
  work=$(mktemp -d)
  trap 'rm -rf $work' EXIT
  cat >$work/req.cnf <<'CNF'
[req]
prompt = no
distinguished_name = dn
x509_extensions = ext
[dn]
CN = FastRemote Release Signing
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF
  # The system's openssl: its .p12 files are ones `security import` reads.
  /usr/bin/openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 7300 -config $work/req.cnf \
    -keyout $work/key.pem -out $work/cert.pem 2>/dev/null
  printf '%s' "$(/usr/bin/openssl rand -hex 24)" >$work/pw
  /usr/bin/openssl pkcs12 -export -name 'FastRemote Release Signing' -inkey $work/key.pem -in $work/cert.pem \
    -passout file:$work/pw -out $work/out.p12
  mv $work/pw $PW
  mv $work/out.p12 $P12
  echo "made $P12"
fi
[[ ${1:-} == --local ]] && exit 0
repo=${1:-leeechsh/FastRemote}
base64 -i $P12 | gh secret set MACOS_SIGN_P12 --repo $repo
gh secret set MACOS_SIGN_P12_PASSWORD --repo $repo <$PW
echo "set MACOS_SIGN_P12 and MACOS_SIGN_P12_PASSWORD in $repo. Now back up $DIR."
