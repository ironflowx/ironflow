#!/usr/bin/env bash
# Usage: ci/conformance.sh <path-to-foundation>
# Runs this repository's lints and suite (the `clippy` and `test` jobs of .github/workflows/ci.yml)
# against the foundation checkout at <path>, in place of the crates.io version Cargo.toml pins (or
# the foundation commit, while an app pair waits for foundation to publish), through a [patch] of
# that source in a temporary .cargo/config.toml. Foundation's CI calls it for each foundation PR
# that changes more than docs/ and Markdown files. The vendored test helpers and run steps (the *.rs
# files under vendor/foundation/) are overwritten with <path>'s copies, so they build against
# <path>'s types; the vendored feature files stay at the pin. Cargo.lock and the vendored files are
# restored on exit. The build goes to target/conformance, unless CARGO_TARGET_DIR is set.
set -euo pipefail
foundation=$(cd "${1:?usage: ci/conformance.sh <path-to-foundation>}" && pwd -P)
cd "$(dirname "$0")/.."
[ -f "$foundation/crates/ironflowx-core/Cargo.toml" ] || {
  echo "conformance: $foundation is not a foundation checkout"
  exit 2
}
if [ -e .cargo/config.toml ]; then
  echo "conformance: .cargo/config.toml exists; move it aside first, as this run writes its own"
  exit 2
fi
lock=$(mktemp)
cp Cargo.lock "$lock"
vendored=$(mktemp -d)
cp -R vendor/foundation/. "$vendored"
mkdir -p .cargo
restore() {
  local status=$? file
  # A second interrupt must not cut the restore short; the copies inherit the ignore.
  trap '' INT TERM
  rm -f .cargo/config.toml || status=1
  rmdir .cargo 2>/dev/null || true
  mv "$lock" Cargo.lock || {
    echo "conformance: could not restore Cargo.lock; the pinned copy is $lock"
    status=1
  }
  # Only the helpers are overlaid, so only they are written back; one failure stops none.
  local kept=
  while IFS= read -r file; do
    cp "$vendored/${file#vendor/foundation/}" "$file" || {
      echo "conformance: could not restore $file"
      kept=1
    }
  done < <(find vendor/foundation -type f -name '*.rs')
  if [ -n "$kept" ]; then
    echo "conformance: the pinned copies are in $vendored"
    exit 1
  fi
  rm -rf "$vendored"
  exit "$status"
}
trap restore EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
while IFS= read -r file; do
  path=${file#vendor/foundation/}
  [ -f "$foundation/$path" ] || {
    echo "conformance: $path is not in $foundation"
    exit 2
  }
  cp "$foundation/$path" "$file"
done < <(find vendor/foundation -type f -name '*.rs' | sort)
# Every foundation crate Cargo.lock names, so none is left at the pin.
crates=()
while read -r crate; do
  [ -d "crates/$crate" ] || crates+=("$crate")
done < <(sed -n 's/^name = "\(ironflowx[a-z-]*\)"$/\1/p' Cargo.lock | sort -u)
# The source Cargo.lock takes foundation from: a git commit during an app pair, else crates.io.
source="crates-io"
if grep -q '^source = "git+https://github.com/ironflowx/foundation?' Cargo.lock; then
  source='"https://github.com/ironflowx/foundation"'
fi
{
  echo "[patch.$source]"
  for crate in "${crates[@]}"; do
    echo "$crate = { path = \"$foundation/crates/$crate\" }"
  done
} >.cargo/config.toml
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target/conformance}
# Take the patched crates into the lock, at the checkout's version even where it differs from the
# pin's, so the suite's --locked calls build them; then refuse a run that would test the pin.
cargo update "${crates[@]/#/--package=}"
ci/patched.sh "$foundation"
# The clippy job's two passes, with <path>'s helpers in: a helper change can leave an item unused,
# or an #[expect] unmet, in a test binary that includes it, and only the lints see that. First, as
# they fail in minutes and the suite takes many.
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --locked --features ironflowx-bin/__fault-points -- -D warnings
# The kit's link test reads the lock as pinned, not as this run moved it (kit.rs).
CONFORMANCE_PINNED_LOCK=$lock cargo test --workspace --locked
ci/serve-lifecycle.sh
ci/server-crash.sh
# In the target directory, so a failed run leaves nothing in TMPDIR; the next run starts it afresh.
https_work=$CARGO_TARGET_DIR/release-https
rm -rf "$https_work"
mkdir -p "$https_work"
python3 ci/release-https.py "$CARGO_TARGET_DIR/debug/ironflowx" "$https_work"
ci/clean-machine-trial.sh "$CARGO_TARGET_DIR/debug/ironflowx"
# The rejected trial keeps its logs, here, under the target directory, removed once it is rejected.
trial_work=$CARGO_TARGET_DIR/trial-fixture
rm -rf "$trial_work"
mkdir -p "$trial_work"
TMPDIR=$trial_work ci/must-reject.sh \
  "trial: sh, executor killed: steps' work ran as 'reserve pay reserve pay notify'" \
  -- ci/clean-machine-trial.sh "$CARGO_TARGET_DIR/debug/ironflowx" ci/fixtures/clean-machine-trial
rm -rf "$trial_work"
cargo test -p ironflowx-cli --locked --features serde_json/arbitrary_precision
echo "conformance: the suite passes against $foundation"
