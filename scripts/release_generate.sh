#!/usr/bin/env bash
#
# release_generate.sh: `make release_generate`. Regenerates .github/workflows/release.yml and the MSI definition with
# dist, then patches release.yml where dist 0.33.1 has no setting for what we need:
#
#   - dist's `curl ... installer.sh | sh` and `irm ... installer.ps1 | iex` become scripts/install_dist.sh, which
#     checks the archive against a pinned sha256 before it installs anything;
#   - the plan job fails unless the tagged commit is on main (it fetches main's history for that);
#   - comments on dist's defaults (`contents: write`, `secrets: inherit`).
#
# Each patch matches dist's text exactly and fails if it is missing, so a dist upgrade that changes the text stops
# here instead of silently dropping the patch. scripts/check_workflows.sh (part of `make test`) fails if release.yml
# loses any of them.
#
# Because release.yml is hand-patched, dist-workspace.toml sets `allow-dirty = ["ci"]`: otherwise `dist plan`,
# `dist build` and `dist host` refuse to run on a workflow that differs from what they would generate. With it,
# `dist generate` also skips the workflow, so this script drops that line for the one `dist generate` run.

set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "${root}"
dist="${DIST:-dist}"
config="dist-workspace.toml"
workflow=".github/workflows/release.yml"

allow_dirty='allow-dirty = ["ci"]'
grep -qxF "${allow_dirty}" "${config}" || { echo "error: ${config} has no '${allow_dirty}' line" >&2; exit 1; }
backup="$(mktemp)"
cp "${config}" "${backup}"
trap 'cp "${backup}" "${config}"; rm -f "${backup}"' EXIT
grep -vxF "${allow_dirty}" "${backup}" > "${config}"
"${dist}" generate
cp "${backup}" "${config}"

content="$(cat "${workflow}")"

# replace <count> <old> <new>: replaces every occurrence of <old>, which must occur exactly <count> times.
replace() {
  local count="$1" old="$2" new="$3" rest="${content}" found=0
  while [[ "${rest}" == *"${old}"* ]]; do
    rest="${rest#*"${old}"}"
    found=$((found + 1))
  done
  if [[ "${found}" != "${count}" ]]; then
    printf 'error: expected %s occurrence(s) in %s of:\n%s\nfound %s\n' "${count}" "${workflow}" "${old}" "${found}" >&2
    exit 1
  fi
  content="${content//"${old}"/"${new}"}"
}

# replace_any <old> <new>: replaces every occurrence of <old>, which must occur at least once.
replace_any() {
  [[ "${content}" == *"$1"* ]] || { printf 'error: no occurrence in %s of:\n%s\n' "${workflow}" "$1" >&2; exit 1; }
  content="${content//"$1"/"$2"}"
}

replace 1 'permissions:
  "contents": "write"' '# dist'"'"'s default: the host job creates the GitHub Release and uploads its assets with the GITHUB_TOKEN,
# which needs contents: write. The custom publish jobs below set their own, narrower permissions.
permissions:
  "contents": "write"'

replace 1 "          persist-credentials: false
          submodules: recursive
      - name: Install dist
        # we specify bash to get pipefail; it guards against the \`curl\` command
        # failing. otherwise \`sh\` won't catch that \`curl\` returned non-0
        shell: bash
        run: \"curl --proto '=https' --tlsv1.2 -LsSf https://github.com/axodotdev/cargo-dist/releases/download/v0.33.1/cargo-dist-installer.sh | sh\"" '          persist-credentials: false
          submodules: recursive
          # main'"'"'s history, for the next step.
          fetch-depth: 0
      # Releases come from main only: the tagged commit must be on it (patched in by scripts/release_generate.sh).
      - name: Check the tagged commit is on main
        shell: bash
        env:
          RELEASE_COMMIT: ${{ github.sha }}
        run: |
          if ! git merge-base --is-ancestor "$RELEASE_COMMIT" refs/remotes/origin/main; then
            echo "::error::$RELEASE_COMMIT is not on main: releases are tagged from main only"
            exit 1
          fi
      - name: Install dist
        # dist'"'"'s release archive, checked against a pinned sha256 (patched in by scripts/release_generate.sh).
        shell: bash
        run: scripts/install_dist.sh'

replace 1 '      - name: Install dist
        run: ${{ matrix.install_dist.run }}' '      - name: Install dist
        # dist'"'"'s release archive, checked against a pinned sha256 (patched in by scripts/release_generate.sh).
        shell: bash
        run: scripts/install_dist.sh'

replace 5 '    secrets: inherit' "    # dist's default for custom jobs: the called workflow gets this repository's secrets (crates.io and npm
    # publish through OIDC; winget and Scoop use WINGET_TOKEN and SCOOP_BUCKET_TOKEN).
    secrets: inherit"

# Each pinned action gets its version as a comment, from dist-workspace.toml's [dist.github-action-commits] lines
# (`"owner/repo" = "<sha>" # vX.Y.Z`).
pins=0
while IFS=' ' read -r action sha tag; do
  replace_any "uses: ${action}@${sha}" "uses: ${action}@${sha} # ${tag}"
  pins=$((pins + 1))
done < <(sed -n 's/^"\([^"]*\)" = "\([0-9a-f]\{40\}\)" # \(v[0-9.]*\)$/\1 \2 \3/p' "${config}")
[[ "${pins}" -gt 0 ]] || { echo "error: no pinned actions in ${config}" >&2; exit 1; }

printf '%s\n' "${content}" > "${workflow}"
"${root}/scripts/check_workflows.sh"
echo "==> regenerated and patched ${workflow}"
