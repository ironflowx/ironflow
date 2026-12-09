#!/usr/bin/env bash
# Usage: ci/release.sh VERSION [--dry-run]   (pushing the tag needs `gh auth login`)
# Tags and pushes vVERSION, which starts release.yml (ci/README.md, "Releases"). A pushed tag is
# public at once, and release.yml checks the version only after the push, so this refuses first:
# the tree must be exactly ironflowx/ironflow's main with green CI, Cargo.toml must say VERSION,
# Cargo.lock must pin foundation at that version, CHANGELOG.md must have its section, and no
# vVERSION may exist on another commit. --dry-run
# runs every check and prints the tag operations. A rerun after a failed push is safe. Then run
# the clean-machine trial on the released binary (ci/README.md, "The clean-machine trial").
# Foundation's ci/release.sh has the same shape; keep the two alike.
set -euo pipefail
usage() { echo "usage: release.sh VERSION [--dry-run], e.g. release.sh 0.5.0" >&2; exit 2; }
# A second argument, even an empty one, must be --dry-run: only one exact form publishes.
[ "$#" -eq 1 ] || { [ "$#" -eq 2 ] && [ "$2" = --dry-run ]; } || usage
version="$1"
dry_run="${2-}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || usage
cd "$(dirname "$0")/.."
tag="v$version"
repo=ironflowx/ironflow
# Checks and the push use the canonical URL, never origin, whose pushurl could name a fork.
url="https://github.com/$repo.git"

fail() { echo "release: $*" >&2; exit 1; }
run() { if [ -n "$dry_run" ]; then echo "would run: $*"; else echo "+ $*"; "$@"; fi; }

# Standalone assignments, so that set -e stops on a failed git or gh, not an empty answer.
remote_main() { git ls-remote --exit-code "$url" refs/heads/main | cut -f1; }
git fetch -q --tags "$url"
status="$(git status --porcelain --untracked-files=all)"
[ -z "$status" ] || fail "uncommitted or untracked files"
head="$(git rev-parse HEAD)"
[ "$(git branch --show-current)" = main ] || fail "not on main"
main="$(remote_main)"
[ "$head" = "$main" ] || fail "HEAD is not $repo's main; pull or push first"
ci="$(gh run list --repo "$repo" --workflow ci --commit "$head" --event push --json conclusion -q '.[0].conclusion')"
[ "$ci" = success ] || fail "CI on ${head:0:7} is '${ci:-not run}', not success"
# workspace.package.version by key: another table's `version` may come first.
cargo_version="$(awk '/^\[/ { in_ws = ($0 == "[workspace.package]") }
	in_ws && /^version *=/ { gsub(/^version *= *"|".*$/, ""); print; exit }' Cargo.toml)"
[ "$cargo_version" = "$version" ] || fail "Cargo.toml says $cargo_version, not $version"
# The binary carries foundation's release number, and its archive ships that tag's .proto files:
# no release from another version, or from the commit of an app pair.
pin="$(ci/foundation-pin.sh)"
[ "$pin" = "$tag" ] || fail "Cargo.lock pins foundation at $pin, not $tag"
ci/release-notes.sh CHANGELOG.md "$version" >/dev/null || fail "CHANGELOG.md has no $version notes"
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
	[ "$(git rev-list -n 1 "$tag")" = "$head" ] || fail "tag $tag exists on another commit"
else
	run git tag -a "$tag" -m "$tag" "$head"
fi
# The commit an annotated tag points at is its peeled ^{} line; a lightweight tag has none.
remote_tag="$(git ls-remote "$url" "refs/tags/$tag" "refs/tags/$tag^{}")"
if [ -n "$remote_tag" ]; then
	remote_commit="$(echo "$remote_tag" | awk '/\^\{\}$/ { peeled = $1 } { sha = $1 } END { print peeled ? peeled : sha }')"
	[ "$remote_commit" = "$head" ] || fail "$tag is on $repo at ${remote_commit:0:7}, not ${head:0:7}"
	echo "$tag is already on $repo; a failed release is rerun in its workflow run, not by a push"
	exit 0
fi
main="$(remote_main)"
[ "$head" = "$main" ] || fail "$repo's main moved to ${main:0:7} during the checks"
# Only this tag: push.followTags would also push any other annotated tag.
run git push --no-follow-tags "$url" "refs/tags/$tag:refs/tags/$tag"
[ -n "$dry_run" ] || echo "release.yml is building the archives: gh run list --repo $repo --workflow release -L 1"
