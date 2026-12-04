#!/usr/bin/env bash
# Usage: ci/release.sh VERSION [--dry-run]   (pushing the tag needs `gh auth login`)
# Tags and pushes vVERSION, which starts release.yml (ci/README.md, "Releases"). A pushed tag is
# public at once, and release.yml checks the version only after the push, so this refuses first:
# the tree must be exactly origin/main with green CI, Cargo.toml must say VERSION, CHANGELOG.md
# must have its section, and no vVERSION may exist on another commit. --dry-run runs every check
# and prints the tag operations. A rerun after a failed push is safe. Then run the clean-machine
# trial on the released binary (ci/README.md, "The clean-machine trial").
# Foundation's ci/release.sh has the same shape; keep the two alike.
set -euo pipefail
usage() { echo "usage: release.sh VERSION [--dry-run], e.g. release.sh 0.5.0" >&2; exit 2; }
version="${1:-}"
dry_run="${2:-}"
case "$version" in [0-9]*.[0-9]*.[0-9]*) ;; *) usage ;; esac
[ -z "$dry_run" ] || [ "$dry_run" = --dry-run ] || { echo "unknown option: $dry_run" >&2; exit 2; }
cd "$(dirname "$0")/.."
tag="v$version"

fail() { echo "release: $*" >&2; exit 1; }
run() { if [ -n "$dry_run" ]; then echo "would run: $*"; else echo "+ $*"; "$@"; fi; }

git fetch -q --tags origin
[ -z "$(git status --porcelain --untracked-files=no)" ] || fail "uncommitted changes"
head="$(git rev-parse HEAD)"
[ "$(git branch --show-current)" = main ] || fail "not on main"
[ "$head" = "$(git rev-parse origin/main)" ] || fail "HEAD is not origin/main; pull or push first"
ci="$(gh run list --workflow ci --commit "$head" --event push --json conclusion -q '.[0].conclusion')"
[ "$ci" = success ] || fail "CI on ${head:0:7} is '${ci:-not run}', not success"
cargo_version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
[ "$cargo_version" = "$version" ] || fail "Cargo.toml says $cargo_version, not $version"
ci/release-notes.sh CHANGELOG.md "$version" >/dev/null || fail "CHANGELOG.md has no $version notes"
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
	[ "$(git rev-list -n 1 "$tag")" = "$head" ] || fail "tag $tag exists on another commit"
else
	run git tag -a "$tag" -m "$tag" "$head"
fi
run git push origin "$tag"
[ -n "$dry_run" ] || echo "release.yml is building the archives: gh run list --workflow release -L 1"
