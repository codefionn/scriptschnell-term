#!/usr/bin/env bash
# Checks the GPG signature of a release's oci-image.json against the release
# key and prints the signed image, IMAGE@DIGEST for every registry.
#
#     packaging/oci/verify-image.sh oci-image.json [signature] [key file]
#
# The signature defaults to the file's name with .asc, the key file to
# packaging/linux/appimage-signing-key.asc. Pull or deploy the printed
# references: a tag such as :latest can move, a digest cannot.
# sign-release.sh runs this; users can too, with the two files from the
# release's assets. It needs gpg and jq, and the keyring it uses is a
# temporary one, never ~/.gnupg. release.yml does the same check inline.
set -euo pipefail

fail() {
  echo "verify-image.sh: $*" >&2
  exit 1
}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
signed="${1:-}"
signature="${2:-$signed.asc}"
keyfile="${3:-$here/../linux/appimage-signing-key.asc}"
[ -f "$signed" ] || fail "usage: verify-image.sh oci-image.json [signature] [key file]"
[ -r "$signature" ] || fail "cannot read $signature"
[ -r "$keyfile" ] || fail "cannot read $keyfile"
for program in gpg jq; do
  command -v "$program" >/dev/null || fail "$program is not installed"
done

work="$(mktemp -d)"
trap 'gpgconf --homedir "$work/gnupg" --kill all 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir -m 700 "$work/gnupg"
export GNUPGHOME="$work/gnupg"

expected="$(gpg --batch --quiet --with-colons --show-keys "$keyfile" | awk -F: '$1 == "fpr" { print $10; exit }')"
[ -n "$expected" ] || fail "$keyfile holds no public key"
gpg --batch --quiet --import "$keyfile"
gpg --batch --status-fd 3 --verify "$signature" "$signed" 3>"$work/status" 2>/dev/null ||
  fail "the signature of $signed does not verify against $keyfile"
# GOODSIG only for a key that has not expired or been revoked; VALIDSIG ends
# with the primary key's fingerprint.
grep -q '^\[GNUPG:\] GOODSIG ' "$work/status" ||
  fail "the signature of $signed is not good: $(grep '^\[GNUPG:\]' "$work/status" | tr '\n' ' ')"
signer="$(awk '$2 == "VALIDSIG" { print $NF }' "$work/status")"
[ "$signer" = "$expected" ] || fail "$signed is signed by ${signer:-(nobody)}, not $expected"

digest="$(jq -r .digest "$signed")"
case "$digest" in
  sha256:[0-9a-f]*) ;;
  *) fail "$signed names no digest" ;;
esac
echo "$(basename "$signed"): good signature from $expected, version $(jq -r .version "$signed")" >&2
jq -r --arg digest "$digest" '.images[] | "\(.)@\($digest)"' "$signed"
