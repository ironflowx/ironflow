#!/usr/bin/env bash
# Usage: ci/foundation-proto.sh
# Prints the directory of the foundation's .proto files that the binary is built on: proto/ in
# the ironflowx-proto source Cargo resolves, at the version or commit Cargo.lock pins, or in the
# checkout a [patch] puts in its place.
set -euo pipefail
cd "$(dirname "$0")/.."
manifest=$(cargo metadata --format-version 1 --locked \
  | jq -er '.packages[] | select(.name == "ironflowx-proto") | .manifest_path')
echo "$(dirname "$manifest")/proto"
