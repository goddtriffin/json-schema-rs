#!/usr/bin/env bash
#
# check_diagnostics_ledger.sh: part of `make lint` and `make test`. Fails if
# json_schema_rs/src/diagnostics.txt, the ledger of every diagnostic code ever assigned, dropped or
# changed a line of the base ledger (origin/main's by default): every base code must still be there
# with the same name, and its lifecycle may only move forward (active, then deprecated, then removed).
# New codes may be added anywhere. Skips when origin/main has no ledger; fails when there is no
# origin/main (fetch it first).
#
# Usage: check_diagnostics_ledger.sh [BASE_LEDGER_FILE]

set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "${root}"
ledger="json_schema_rs/src/diagnostics.txt"

if [[ $# -gt 0 ]]; then
  base="$(cat "$1")"
else
  if ! git rev-parse --verify -q origin/main >/dev/null; then
    echo "error: check_diagnostics_ledger: no origin/main to compare with; fetch origin/main first" >&2
    exit 1
  fi
  if ! git cat-file -e "origin/main:${ledger}" 2>/dev/null; then
    echo "check_diagnostics_ledger: origin/main has no ${ledger}; skipping"
    exit 0
  fi
  base="$(git show "origin/main:${ledger}")"
fi

awk '
  function rank(lifecycle) {
    if (lifecycle == "" || lifecycle == "active") return 0
    if (lifecycle == "deprecated") return 1
    if (lifecycle == "removed") return 2
    return -1
  }
  /^#/ || NF == 0 { next }
  FNR == NR {
    if ($1 in base_name) { print "error: " $1 " appears twice in the base ledger" > "/dev/stderr"; bad = 1 }
    if (rank($3) < 0) { print "error: " $1 " has an unknown lifecycle \"" $3 "\" in the base ledger" > "/dev/stderr"; bad = 1 }
    base_name[$1] = $2; base_lifecycle[$1] = $3; order[++n] = $1; next
  }
  {
    if ($1 in name) { print "error: " $1 " appears twice in the ledger" > "/dev/stderr"; bad = 1 }
    name[$1] = $2; lifecycle[$1] = $3
    if (rank($3) < 0) { print "error: " $1 " has an unknown lifecycle \"" $3 "\"" > "/dev/stderr"; bad = 1 }
  }
  END {
    for (i = 1; i <= n; i++) {
      code = order[i]
      if (!(code in name)) {
        print "error: " code " " base_name[code] " was deleted from the ledger" > "/dev/stderr"; bad = 1
      } else if (name[code] != base_name[code]) {
        print "error: " code " was renamed from " base_name[code] " to " name[code] > "/dev/stderr"; bad = 1
      } else if (rank(lifecycle[code]) < rank(base_lifecycle[code])) {
        print "error: " code " " name[code] " moved back from " base_lifecycle[code] " to " lifecycle[code] > "/dev/stderr"; bad = 1
      }
    }
    exit bad
  }
' <(printf '%s\n' "${base}") "${ledger}" || {
  echo "error: ${ledger} is append only; see its header" >&2
  exit 1
}
