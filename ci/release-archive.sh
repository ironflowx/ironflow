#!/usr/bin/env bash
# Usage: ci/release-archive.sh <target> (after the native release build in release.yml).
# An archive holds the binary, the licence and proto/: the .proto files of the foundation the
# binary is built on, and descriptor_set.binpb, the descriptor set ironflowx-proto compiles from
# them and exports (ci/README.md, "Releases").
set -euo pipefail
cd "$(dirname "$0")/.."

target=${1:?target triple required}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
archive=ironflowx-$version-$target.tar.gz
binary=${CARGO_TARGET_DIR:-target}/$target/release/ironflowx
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir -p dist
install -m 755 "$binary" "$work/ironflowx"
install -m 644 LICENSE "$work/LICENSE"
proto=$(ci/foundation-proto.sh)
members=(ironflowx LICENSE)
while IFS= read -r file; do
  mkdir -p "$work/proto/$(dirname "$file")"
  install -m 644 "$proto/$file" "$work/proto/$file"
done < <(cd "$proto" && find . -type f | sed 's|^\./||')
# An example of ironflowx-cli, which has no engine crate and no fault point to build (SRV-1): it
# prints the set and leaves the binary, built before this script ran, as it is.
cargo run --quiet --release --locked -p ironflowx-cli --example descriptor_set \
  --target "$target" >"$work/proto/descriptor_set.binpb"
# Each file by name, sorted: tar would add the directories, in the file system's order.
while IFS= read -r file; do
  members+=("$file")
done < <(cd "$work" && find proto -type f | LC_ALL=C sort)
COPYFILE_DISABLE=1 tar -czf "dist/$archive" -C "$work" "${members[@]}"
(
  cd dist
  shasum -a 256 "$archive" >"$archive.sha256"
)
ci/verify-release-archive.sh "$target" "$version" "dist/$archive"
if [[ "$target" == aarch64-apple-darwin ]]; then
  ci/release-archive-fixtures.sh "$target" "$version" "dist/$archive"
fi
