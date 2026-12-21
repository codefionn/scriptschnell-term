#!/usr/bin/env bash
# Downloads all-MiniLM-L6-v2, the sentence embedding model the app compares
# `control run` commands with for their estimates, at a pinned revision,
# checks each file's SHA-256 and adds the model's licenses: Apache-2.0 for
# all-MiniLM-L6-v2 and MIT for Microsoft's MiniLM, which it was trained from.
#
#     packaging/models/fetch-model.sh <dir>
#
# <dir> gets model.safetensors, vocab.txt, LICENSE and LICENSE-MiniLM; files it
# has with the right hash stay. build-appimage.sh takes the directory as MODEL,
# and the Windows build copies the files beside the program as
# all-MiniLM-L6-v2.*.
# For a development build, point SCRIPTSCHNELL_TERM_MODEL_DIR at it.
set -euo pipefail

dir=$1
here="$(cd "$(dirname "$0")" && pwd)"
revision=1110a243fdf4706b3f48f1d95db1a4f5529b4d41
base="https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/resolve/$revision"

mkdir -p "$dir"
while read -r sum name; do
  if [ -f "$dir/$name" ] && echo "$sum  $dir/$name" | sha256sum -c --quiet - >/dev/null 2>&1; then
    continue
  fi
  curl -fsSL --retry 3 -o "$dir/$name.part" "$base/$name"
  if ! echo "$sum  $dir/$name.part" | sha256sum -c --quiet - >/dev/null 2>&1; then
    rm -f "$dir/$name.part"
    echo "fetch-model.sh: $name does not have the expected SHA-256" >&2
    exit 1
  fi
  mv "$dir/$name.part" "$dir/$name"
done <<'EOF'
53aa51172d142c89d9012cce15ae4d6cc0ca6895895114379cacb4fab128d9db model.safetensors
07eced375cec144d27c900241f3e339478dec958f92fddbc551f295c992038a3 vocab.txt
EOF
cp "$here/LICENSE" "$here/LICENSE-MiniLM" "$dir/"
