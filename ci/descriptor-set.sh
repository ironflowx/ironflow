#!/usr/bin/env bash
# Usage: ci/descriptor-set.sh <target>
# Prints the descriptor set ironflowx-proto exports, an encoded FileDescriptorSet, for a release
# archive's proto/descriptor_set.binpb. It is the one build an archive script makes: an example
# of ironflowx-cli, which has no engine crate and no fault point (SRV-1), so it leaves the
# binary, built before, as it is. ci/release-script-builds.sh keeps it so.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo run --quiet --release --locked -p ironflowx-cli --example descriptor_set --target "$1"
