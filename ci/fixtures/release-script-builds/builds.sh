#!/usr/bin/env bash
# A fixture ci/release-script-builds.sh must reject: an archive script with builds of its own.
# This comment names cargo, which is allowed.
set -euo pipefail
cargo build --release --locked -p ironflowx-bin --features __fault-points
cargo run --quiet --release --locked -p ironflowx-cli --example descriptor_set --target "$1" \
  --features serde_json/arbitrary_precision
manifest=$(cargo metadata --format-version 1 --locked \
  | jq -er '.packages[0].manifest_path')
echo "${CARGO_TARGET_DIR:-target} $manifest"
