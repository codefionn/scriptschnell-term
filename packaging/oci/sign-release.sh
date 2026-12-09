#!/usr/bin/env bash
# Signs the scriptschnell-term-remote image of a draft release with GPG on
# this machine. packaging/linux/sign-release.sh runs it after the AppImage;
# release.yml then checks the signature against
# packaging/linux/appimage-signing-key.asc and tags the signed digest.
#
#     packaging/oci/sign-release.sh v0.2.0
#
# It downloads the oci-unsigned artifact that ci.yml built for the tag. Its
# image.json names the version, the image's digest and its repositories on
# ghcr.io, quay.io and docker.io. gpg signs that file byte for byte, and the
# script uploads it to the draft as oci-image.json, next to the detached,
# armored signature oci-image.json.asc. The digest is the SHA-256 of the
# image index, which names every manifest and layer by hash, so the
# signature covers the whole image on both platforms.
#
# OCI_SIGNING_KEY names the key gpg signs with, by default the release key
# BC070532FE313455FAFDDFA4D826169BC45EC7A9 that signs the AppImage too.
# gpg picks its signing subkey; on a security key it waits for the PIN and a
# touch. The script checks the result with verify-image.sh, against
# OCI_SIGNING_KEYFILE when it is set.
#
# Needs gh (logged in, with write access to the repository), gpg and jq.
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
key="${OCI_SIGNING_KEY:-BC070532FE313455FAFDDFA4D826169BC45EC7A9}"
keyfile="${OCI_SIGNING_KEYFILE:-$here/../linux/appimage-signing-key.asc}"

for program in gh gpg jq; do
  command -v "$program" >/dev/null || fail "$program is not installed"
done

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
gh run download "$run" --repo "$repo" --name oci-unsigned --dir "$work/unsigned"

version="$(jq -r .version "$work/unsigned/image.json")"
digest="$(jq -r .digest "$work/unsigned/image.json")"
[ "v$version" = "$tag" ] || fail "oci-unsigned is for $version, not $tag"
case "$digest" in
  sha256:[0-9a-f]*) ;;
  *) fail "oci-unsigned names no digest" ;;
esac

mkdir "$work/upload"
cp "$work/unsigned/image.json" "$work/upload/oci-image.json"
echo "signing the image $digest with $key" >&2
gpg --local-user "$key" --armor --detach-sign \
  --output "$work/upload/oci-image.json.asc" "$work/upload/oci-image.json"
"$here/verify-image.sh" "$work/upload/oci-image.json" "$work/upload/oci-image.json.asc" "$keyfile" >/dev/null

gh release upload "$tag" --repo "$repo" --clobber "$work/upload"/*
echo "uploaded oci-image.json and oci-image.json.asc to $tag"
