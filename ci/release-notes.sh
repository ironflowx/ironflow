#!/usr/bin/env bash
# Usage: ci/release-notes.sh [<changelog>]   (default: CHANGELOG.md)
# Prints the release notes of the root Cargo.toml's version: its CHANGELOG section, from the line
# that starts "## <version> " up to the next "## " heading. Fails when the section is missing or
# empty, so a manual run of release.yml catches it before the tag does.
set -euo pipefail
cd "$(dirname "$0")/.."
changelog=${1:-CHANGELOG.md}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
notes=$(awk -v v="## $version " 'index($0, v) == 1 { on = 1; next } /^## / { on = 0 } on' \
  "$changelog")
if [ -z "${notes//[[:space:]]/}" ]; then
  echo "release-notes: no section '## $version <title>' in $changelog" >&2
  exit 1
fi
printf '%s\n' "$notes"
