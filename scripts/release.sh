#!/usr/bin/env bash
# Publish a GitHub release: build the static binary, tag, upload with gh.
#
# Usage: scripts/release.sh
# Version comes from Cargo.toml; the tag is v<version>.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

target=x86_64-unknown-linux-musl
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml)
tag="v${version}"
asset="app_image_icons-${tag}-${target}"

say() { printf '%s\n' "$*" >&2; }
die() { say "release: $*"; exit 1; }

[ -n "$version" ] || die "cannot read version from Cargo.toml"
command -v gh >/dev/null 2>&1 || die "gh is not installed"
gh auth status >/dev/null 2>&1 || die "gh is not authenticated"

[ -z "$(git status --porcelain)" ] || die "working tree is dirty, commit first"
[ "$(git rev-parse --abbrev-ref HEAD)" = main ] || die "not on main"

git fetch --quiet origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "main is not pushed"

if git rev-parse -q --verify "refs/tags/${tag}" >/dev/null; then
	die "tag ${tag} already exists"
fi

say "building ${asset}"
cargo build --release --target "$target"

mkdir -p dist
cp "target/${target}/release/app_image_icons" "dist/${asset}"
(cd dist && sha256sum "${asset}" >"${asset}.sha256")

say "tagging ${tag}"
git tag -a "$tag" -m "$tag"
git push --quiet origin "$tag"

say "writing release notes"
notes=$(mktemp)
trap 'rm -f "$notes"' EXIT
repo=$(gh repo view --json url --jq .url)
prev=$(git describe --tags --abbrev=0 2>/dev/null || true)
{
	printf '## Changes\n\n'
	if [ -n "$prev" ]; then
		git log --no-merges --pretty='- %s (%h)' "${prev}..HEAD"
		printf '\n**Full changelog**: %s/compare/%s...%s\n' "$repo" "$prev" "$tag"
	else
		git log --no-merges --pretty='- %s (%h)' HEAD
	fi
} >"$notes"

say "publishing ${tag}"
gh release create "$tag" \
	"dist/${asset}" \
	"dist/${asset}.sha256" \
	--title "$tag" \
	--notes-file "$notes"

gh release view "$tag" --json url --jq .url
