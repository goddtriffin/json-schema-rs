#!/usr/bin/env bash
#
# check_workflows.sh: part of `make test`. Fails if
#
#   - any `uses:` in .github/workflows/ is not pinned to a full commit SHA (local `./` workflows aside);
#   - .github/workflows/release.yml lost a patch scripts/release_generate.sh applies: dist installed through
#     scripts/install_dist.sh (sha256-checked), never a piped installer, and the plan job's check that the tagged
#     commit is on main.

set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "${root}"
status=0

fail() {
  echo "error: $*" >&2
  status=1
}

unpinned="$(grep -nE '^[[:space:]-]*uses:' .github/workflows/*.yml \
  | grep -vE 'uses:[[:space:]]*"?\./' \
  | grep -vE 'uses:[[:space:]]*"?[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}"?([[:space:]]+#.*)?$' || true)"
if [[ -n "${unpinned}" ]]; then
  fail "actions not pinned to a full commit SHA:"
  echo "${unpinned}" >&2
fi

release=".github/workflows/release.yml"
[[ "$(grep -cxF '        run: scripts/install_dist.sh' "${release}")" == "2" ]] \
  || fail "${release}: the plan and build jobs must install dist with scripts/install_dist.sh (run make release_generate)"
grep -qE 'cargo-dist-installer|install_dist\.run' "${release}" \
  && fail "${release}: installs dist through an unchecked installer script (run make release_generate)"
grep -qF 'git merge-base --is-ancestor "$RELEASE_COMMIT" refs/remotes/origin/main' "${release}" \
  || fail "${release}: the plan job must check the tagged commit is on main (run make release_generate)"

exit "${status}"
