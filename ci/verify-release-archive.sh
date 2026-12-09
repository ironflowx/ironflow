#!/usr/bin/env bash
# Usage: ci/verify-release-archive.sh <target> <version> <archive>
# Needs network: it reads foundation's .proto files at the ref Cargo.lock pins.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
target=${1:?target required}
version=${2:?version required}
archive=${3:?archive required}
commit=$(git -C "$repo" rev-parse HEAD)
work=$(mktemp -d)
# What the archive is checked against, apart from what it holds.
reference=$(mktemp -d)
trap 'rm -rf "$work" "$reference"' EXIT

"$repo/ci/release-checksum.sh" "$archive"
members=$(tar -tzf "$archive")
# The binary, the licence, then proto/'s files by name, sorted: the .proto files Cargo built the
# binary from, and the descriptor set.
proto=$("$repo/ci/foundation-proto.sh")
expected=$(
  printf '%s\n' ironflowx LICENSE
  {
    echo proto/descriptor_set.binpb
    cd "$proto" && find . -type f | sed 's|^\./|proto/|'
  } | LC_ALL=C sort
)
if [ "$members" != "$expected" ]; then
  echo "unexpected archive members: $members" >&2
  exit 1
fi
tar -xzf "$archive" -C "$work"
if ! cmp "$repo/LICENSE" "$work/LICENSE"; then
  echo "archive licence does not match LICENSE" >&2
  exit 1
fi
file "$work/ironflowx"
if [[ "$target" == *-linux-musl ]]; then
  "$repo/ci/release-static.sh" "$work/ironflowx"
fi
if ! "$work/ironflowx" version | jq -es --arg version "$version" --arg commit "$commit" \
  '. == [{version: $version, commit: $commit, protocol: "ironflowx.v1"}]' >/dev/null; then
  echo "archive binary did not report version $version, commit $commit and protocol ironflowx.v1" >&2
  exit 1
fi
# proto/ is foundation's crates/ironflowx-proto/proto at the pin, byte for byte, as
# docs/executors.md says, with no file more or less.
pin=$("$repo/ci/foundation-pin.sh")
if ! curl -fsSL -o "$reference/foundation.tar.gz" \
  "https://github.com/ironflowx/foundation/archive/$pin.tar.gz"; then
  echo "cannot fetch foundation at $pin" >&2
  exit 1
fi
mkdir "$reference/foundation"
tar -xzf "$reference/foundation.tar.gz" -C "$reference/foundation" --strip-components 1
if ! diff -r -x descriptor_set.binpb \
  "$reference/foundation/crates/ironflowx-proto/proto" "$work/proto" >&2; then
  echo "archive proto/ does not match foundation's .proto files at $pin" >&2
  exit 1
fi
# The set ironflowx-proto exports, which Cargo compiled from those files for the binary too.
(cd "$repo" && cargo run --quiet --release --locked -p ironflowx-cli --example descriptor_set \
  --target "$target") >"$reference/descriptor_set.binpb"
if ! cmp "$reference/descriptor_set.binpb" "$work/proto/descriptor_set.binpb" >&2; then
  echo "archive descriptor set is not the one ironflowx-proto exports" >&2
  exit 1
fi
echo "proto/ matches foundation at $pin, and its descriptor set ironflowx-proto's"
python3 "$repo/ci/release-https.py" "$work/ironflowx" "$work"
