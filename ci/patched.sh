#!/usr/bin/env bash
# Usage: ci/patched.sh <path-to-foundation>
# Checks that every foundation crate Cargo resolves for this workspace is built from the checkout
# at <path>, as ci/conformance.sh's [patch.crates-io] means it to be: a checkout whose version the
# lock cannot take would otherwise leave the published crates in its place, unnoticed.
set -euo pipefail
cd "$(dirname "$0")/.."
foundation=$(cd "${1:?usage: ci/patched.sh <path-to-foundation>}" && pwd -P)
unpatched=$(cargo metadata --format-version 1 --locked | jq -r --arg root "$foundation/" '
  [.workspace_members[]] as $own
  | .packages[]
  | select(.name | startswith("ironflowx"))
  | select(.id as $id | $own | index($id) | not)
  | select(.manifest_path | startswith($root) | not)
  | "patched: \(.name) \(.version) is not from \($root)"')
if [ -n "$unpatched" ]; then
  echo "$unpatched"
  exit 1
fi
echo "patched: every foundation crate is from $foundation"
