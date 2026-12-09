#!/usr/bin/env bash
# Uses the checked Apple silicon archive to exercise platform-independent release checks.
# Usage: ci/release-archive-fixtures.sh <target> <version> <archive>
set -euo pipefail
target=$1 version=$2 archive=$3
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/original" "$work/pack" "$work/untrusted" "$work/extra-scope"
tar -xzf "$archive" -C "$work/original"
# proto/'s files, as the archive lists them; each fixture but those of the members holds all.
proto=()
while IFS= read -r file; do
  proto+=("$file")
done < <(cd "$work/original" && find proto -type f | LC_ALL=C sort)
fixture="$work/pack/fixture.tar.gz"
verify=ci/verify-release-archive.sh

repack() (
  cd "$work/pack"
  COPYFILE_DISABLE=1 tar -czf fixture.tar.gz -C "$work/original" "$@"
  shasum -a 256 fixture.tar.gz >fixture.tar.gz.sha256
)

repack ironflowx LICENSE "${proto[@]}"
printf 'corrupt' >> "$fixture"
reason="archive SHA-256 checksum does not match"
ci/must-reject.sh "$reason" -- "$verify" "$target" "$version" "$fixture"
repack ironflowx LICENSE "${proto[@]}"
(cd "$work/pack" && shasum -a 512 fixture.tar.gz >fixture.tar.gz.sha256)
ci/must-reject.sh "$reason" -- "$verify" "$target" "$version" "$fixture"

# The descriptor set sorts first, so the rest are the .proto files.
protos=("${proto[@]:1}")
members=(
  "ironflowx ${proto[*]}"
  "ironflowx LICENSE LICENSE ${proto[*]}"
  # No proto/, no descriptor set, a .proto file short, proto/ as a directory, and a file more.
  "ironflowx LICENSE"
  "ironflowx LICENSE ${protos[*]}"
  "ironflowx LICENSE proto/descriptor_set.binpb ${protos[*]:1}"
  "ironflowx LICENSE proto"
  "ironflowx LICENSE ${proto[*]} proto/more.proto"
)
for list in "${members[@]}"; do
  [[ $list != *more.proto ]] || touch "$work/original/proto/more.proto"
  # Split on purpose: no member's name holds a space.
  # shellcheck disable=SC2086
  repack $list
  ci/must-reject.sh 'unexpected archive members' -- "$verify" "$target" "$version" "$fixture"
done
rm "$work/original/proto/more.proto"

# A .proto file that is not foundation's at the pin, a descriptor set of other files, and one
# that is not the crate's.
schema=proto/ironflowx/v1/execution.proto
cp "$work/original/$schema" "$work/schema"
printf '// changed\n' >>"$work/original/$schema"
repack ironflowx LICENSE "${proto[@]}"
ci/must-reject.sh "archive proto/ does not match foundation's .proto files" -- \
  "$verify" "$target" "$version" "$fixture"
cp "$work/schema" "$work/original/$schema"
cp "$work/original/proto/descriptor_set.binpb" "$work/descriptor_set"
# A set of one file, of another name: field 1, a file, whose field 1 is its name.
printf '\012\032\012\030ironflowx/v1/other.proto' >"$work/original/proto/descriptor_set.binpb"
repack ironflowx LICENSE "${proto[@]}"
ci/must-reject.sh "archive descriptor set does not name the archive's .proto files" -- \
  "$verify" "$target" "$version" "$fixture"
# The crate's set with one field more, 15, empty: the same files, and not the same set.
cp "$work/descriptor_set" "$work/original/proto/descriptor_set.binpb"
printf '\172\000' >>"$work/original/proto/descriptor_set.binpb"
repack ironflowx LICENSE "${proto[@]}"
ci/must-reject.sh 'archive descriptor set is not the one ironflowx-proto exports' -- \
  "$verify" "$target" "$version" "$fixture"
cp "$work/descriptor_set" "$work/original/proto/descriptor_set.binpb"

printf 'wrong licence\n' >"$work/original/LICENSE"
repack ironflowx LICENSE "${proto[@]}"
ci/must-reject.sh 'archive licence does not match LICENSE' -- "$verify" "$target" "$version" "$fixture"
ci/must-reject.sh 'archive binary did not report version 0.0.0' -- "$verify" "$target" 0.0.0 "$archive"
cp LICENSE "$work/original/LICENSE"
mv "$work/original/ironflowx" "$work/real-ironflowx"

cat >"$work/original/ironflowx" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case "$RELEASE_FIXTURE_MODE:$1" in
  stale-commit:version)
    "$RELEASE_FIXTURE_BINARY" "$@" | jq '.commit |= ((if startswith("0") then "1" else "0" end) + .[1:])'
    ;;
  two-objects:version) "$RELEASE_FIXTURE_BINARY" "$@" | jq -c '(.version = "0.2.0"), .' ;;
  wrong-protocol:version) "$RELEASE_FIXTURE_BINARY" "$@" | jq '.protocol = "ironflowx.v0"' ;;
  untrusted:whoami) SSL_CERT_FILE=/dev/null exec "$RELEASE_FIXTURE_BINARY" "$@" ;;
  extra-scope:whoami) "$RELEASE_FIXTURE_BINARY" "$@" | jq '.scopes += ["extra"]' ;;
  *) exec "$RELEASE_FIXTURE_BINARY" "$@" ;;
esac
SH
cli="$work/original/ironflowx"
chmod +x "$cli"
export RELEASE_FIXTURE_BINARY="$work/real-ironflowx"
repack ironflowx LICENSE "${proto[@]}"
for mode in stale-commit two-objects wrong-protocol; do
  ci/must-reject.sh "archive binary did not report version $version" -- \
    env RELEASE_FIXTURE_MODE="$mode" "$verify" "$target" "$version" "$fixture"
done
ci/must-reject.sh '"code":"unavailable"' -- env RELEASE_FIXTURE_MODE=untrusted \
  python3 ci/release-https.py "$cli" "$work/untrusted"
ci/must-reject.sh "archive's HTTPS whoami did not authenticate as admin" -- \
  env RELEASE_FIXTURE_MODE=extra-scope python3 ci/release-https.py "$cli" "$work/extra-scope"
