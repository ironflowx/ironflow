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
    cd "$proto" && find . -type f -name '*.proto' | sed 's|^\./|proto/|'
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
# The .proto files are foundation's at the pin, each byte for byte, with none more or less: its
# crates/ironflowx-proto/proto, as docs/executors.md says.
pin=$("$repo/ci/foundation-pin.sh")
if ! curl -fsSL --retry 3 --connect-timeout 10 --max-time 120 -o "$reference/foundation.tar.gz" \
  "https://github.com/ironflowx/foundation/archive/$pin.tar.gz"; then
  echo "cannot fetch foundation at $pin" >&2
  exit 1
fi
mkdir "$reference/foundation"
tar -xzf "$reference/foundation.tar.gz" -C "$reference/foundation" --strip-components 1
upstream=$reference/foundation/crates/ironflowx-proto/proto
find "$upstream" -type f ! -name '*.proto' -delete
if ! diff -r -x descriptor_set.binpb "$upstream" "$work/proto" >&2; then
  echo "archive proto/ does not match foundation's .proto files at $pin" >&2
  exit 1
fi
# The descriptor set is those files compiled: it names each of them, and nothing else of the
# package. Then it is the set ironflowx-proto exports, which Cargo compiled for the binary too.
set_files=$(python3 "$repo/ci/descriptor-files.py" "$work/proto/descriptor_set.binpb" \
  | grep '^ironflowx/' | LC_ALL=C sort) || true
proto_files=$(cd "$work/proto" && find . -type f -name '*.proto' | sed 's|^\./||' | LC_ALL=C sort)
if [ "$set_files" != "$proto_files" ]; then
  echo "archive descriptor set does not name the archive's .proto files: ${set_files//$'\n'/ }" >&2
  exit 1
fi
"$repo/ci/descriptor-set.sh" "$target" >"$reference/descriptor_set.binpb"
if ! cmp "$reference/descriptor_set.binpb" "$work/proto/descriptor_set.binpb" >&2; then
  echo "archive descriptor set is not the one ironflowx-proto exports" >&2
  exit 1
fi
echo "proto/ matches foundation at $pin, and its descriptor set ironflowx-proto's"
python3 "$repo/ci/release-https.py" "$work/ironflowx" "$work"
