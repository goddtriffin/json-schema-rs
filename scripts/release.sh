#!/usr/bin/env bash
#
# release.sh <version>: `make release VERSION=x.y.z`. One command for each of a release's two steps, picked from
# the state of origin/main:
#
#   1. origin/main is older than <version>: bump the workspace version (Cargo.toml, Cargo.lock) on a
#      `release/v<version>` branch and open the release PR (main is never pushed directly).
#   2. origin/main is at <version> (the release PR merged) and the tag does not exist: tag origin/main `v<version>`
#      and push the tag. The tag starts .github/workflows/release.yml, which builds and publishes every channel.
#
# Dry run unless RELEASE=1: each step checks everything and runs `dist plan` for the new tag in a throwaway
# worktree, then prints what it would do. Nothing is committed, pushed or tagged.
# Needs: git, cargo, dist (https://github.com/axodotdev/cargo-dist, the version in dist-workspace.toml) and,
# for step 1 with RELEASE=1, an authenticated gh.

set -euo pipefail

version="${1:-}"
release="${RELEASE:-0}"
remote="origin"
# The branch releases come from. Another branch only to try the dry run on it before it merges.
branch="${RELEASE_BRANCH:-main}"

die() {
  echo "error: $*" >&2
  exit 1
}

[[ "${version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "usage: make release VERSION=x.y.z (got '${version}')"
tag="v${version}"
root="$(git rev-parse --show-toplevel)"
cd "${root}"

git fetch --quiet --tags "${remote}" "${branch}"
base="$(git rev-parse "${remote}/${branch}")"

# The workspace version: the first `version = "..."` line (in [workspace.package]).
current="$(git show "${base}:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)"
[[ -n "${current}" ]] || die "no workspace version in ${remote}/${branch}'s Cargo.toml"

if git rev-parse --quiet --verify "refs/tags/${tag}" >/dev/null \
  || [[ -n "$(git ls-remote --tags "${remote}" "refs/tags/${tag}")" ]]; then
  die "${tag} already exists: ${version} is released"
fi

# A throwaway worktree of origin/main, so the checkout this runs from is never touched.
work="$(mktemp -d)"
cleanup() {
  git -C "${root}" worktree remove --force "${work}" >/dev/null 2>&1 || rm -rf "${work}"
}
trap cleanup EXIT
git worktree add --quiet --detach "${work}" "${base}"
cd "${work}"
[[ -f dist-workspace.toml ]] || die "${remote}/${branch} has no dist-workspace.toml: nothing to release with"

if [[ "${current}" == "${version}" ]]; then
  echo "==> step 2 of 2: ${remote}/${branch} ($(git rev-parse --short HEAD)) is at ${version}; tag it ${tag}"
  dist plan --tag="${tag}"
  if [[ "${release}" != "1" ]]; then
    echo "==> dry run: nothing tagged. RELEASE=1 tags ${remote}/${branch} ${tag} and pushes the tag, which starts the release workflow."
    exit 0
  fi
  git tag --annotate "${tag}" --message "${tag}" "${base}"
  git push "${remote}" "refs/tags/${tag}"
  echo "==> pushed ${tag}: the release workflow is running (gh run list --workflow release.yml)"
  exit 0
fi

newest="$(printf '%s\n%s\n' "${current}" "${version}" | sort --version-sort | tail -n 1)"
[[ "${newest}" == "${version}" ]] || die "${version} is older than ${remote}/${branch}'s ${current}"

echo "==> step 1 of 2: bump ${current} -> ${version} on release/${tag}"
# The workspace version and the path dependencies' version requirements (published crates need one).
sed -i.bak \
  -e "s/^version = \"${current}\"$/version = \"${version}\"/" \
  -e "s/^\(json-schema-rs[a-z-]* = { version = \)\"${current}\"\(, path = \)/\1\"${version}\"\2/" \
  Cargo.toml
rm Cargo.toml.bak
cargo update --workspace --offline --quiet
git diff --stat
[[ "$(git diff --name-only | sort | tr '\n' ' ')" == "Cargo.lock Cargo.toml " ]] || die "unexpected files changed by the bump"
dist plan --tag="${tag}"

if [[ "${release}" != "1" ]]; then
  echo "==> dry run: nothing committed or pushed. RELEASE=1 opens the release PR; after it merges, run this again to tag."
  exit 0
fi

git switch --quiet --create "release/${tag}"
git commit --quiet --all --message "Release ${tag}"
git push --quiet --set-upstream "${remote}" "release/${tag}"
gh pr create --assignee @me --base "${branch}" --head "release/${tag}" --title "Release ${tag}" --body "Bumps the workspace version ${current} -> ${version}.

After this merges, \`make release VERSION=${version} RELEASE=1\` tags \`${remote}/${branch}\` \`${tag}\`; the tag starts the release workflow."
echo "==> after the PR merges: make release VERSION=${version} RELEASE=1"
