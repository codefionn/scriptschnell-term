#!/usr/bin/env bash
# Signs the scriptschnell-term-remote image of a draft release with cosign on
# this machine, in every registry ci.yml pushed it to. packaging/linux/sign-release.sh
# runs it after the AppImage; release.yml then checks the signatures against
# cosign.pub next to this script and tags the signed digest.
#
#     packaging/oci/sign-release.sh v0.2.0
#
# It downloads the oci-unsigned artifact that ci.yml built for the tag, which
# names the image's digest and its repository on ghcr.io, quay.io and
# docker.io, signs IMAGE@DIGEST in each and checks each signature.
#
# The key: COSIGN_KEY is passed to `cosign sign --key` (a key file, a
# pkcs11: URI or a KMS URI). Without it cosign signs with the key in the PIV
# slot of a security key (--sk), asking for its PIN and a touch.
# cosign.pub must hold its public key: `cosign public-key --sk > cosign.pub`,
# or the .pub file of `cosign generate-key-pair`. cosign records each
# signature in the public Rekor log, as `cosign verify` expects;
# COSIGN_SIGN_ARGS adds arguments to `cosign sign`.
#
# Needs gh (logged in, with write access to the repository), cosign, jq and
# a login with push access to each registry (`cosign login` or
# `docker login`), since signatures are stored next to the image.
# SCRIPTSCHNELL_RELEASE_REPO names owner/name, by default this checkout's
# repository. crates/cmdterm-update/README.md ("Signing the image") has more.

set -euo pipefail

fail() {
  echo "sign-release.sh: $*" >&2
  exit 1
}

tag="${1:-}"
case "$tag" in
  v[0-9]*) ;;
  *) fail "usage: sign-release.sh v<version>" ;;
esac
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
public="$here/cosign.pub"

for program in gh cosign jq; do
  command -v "$program" >/dev/null || fail "$program is not installed"
done
[ -s "$public" ] || fail "$public is missing: add the public key of the signing key first"

repo="${SCRIPTSCHNELL_RELEASE_REPO:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}"
draft="$(gh release view "$tag" --repo "$repo" --json isDraft --jq .isDraft)" ||
  fail "$repo has no release $tag yet: wait for ci.yml"
[ "$draft" = true ] || fail "$tag of $repo is published already"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

sha="$(gh api "repos/$repo/commits/$tag" --jq .sha)"
run="$(gh run list --repo "$repo" --workflow ci.yml --event push --branch "$tag" --commit "$sha" \
  --status success --limit 1 --json databaseId --jq '.[0].databaseId')"
[ -n "$run" ] || fail "no successful ci.yml run for $tag"
gh run download "$run" --repo "$repo" --name oci-unsigned --dir "$work"

version="$(jq -r .version "$work/image.json")"
digest="$(jq -r .digest "$work/image.json")"
[ "v$version" = "$tag" ] || fail "oci-unsigned is for $version, not $tag"
case "$digest" in
  sha256:[0-9a-f]*) ;;
  *) fail "oci-unsigned names no digest" ;;
esac

if [ -n "${COSIGN_KEY:-}" ]; then
  key_args=(--key "$COSIGN_KEY")
else
  key_args=(--sk)
fi
# shellcheck disable=SC2206
extra=(${COSIGN_SIGN_ARGS:-})

while read -r image; do
  echo "signing $image@$digest" >&2
  cosign sign --yes "${key_args[@]}" "${extra[@]}" \
    --annotations "org.opencontainers.image.version=$version" "$image@$digest"
  cosign verify --key "$public" "$image@$digest" >/dev/null ||
    fail "$image@$digest does not verify against $public"
  echo "$image@$digest: good signature" >&2
done < <(jq -r '.images[]' "$work/image.json")
echo "signed $digest in every registry" >&2
