#!/usr/bin/env bash
# Print the keywords of draft 2020-12 (the `properties` keys of its vendored meta-schemas), one per
# line, sorted. Used by the competitor-json-schema-codegen-analysis skill for the keyword table.
# Needs `make vendor_specs` and jq. Runs from any directory.
# Usage: ./research/scripts/list_keywords.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
META_DIR="$REPO_ROOT/specs/json-schema.org/draft/2020-12/meta"

if ! command -v jq >/dev/null 2>&1; then
  echo "error: jq is required" >&2
  exit 1
fi

if [ ! -d "$META_DIR" ]; then
  echo "Meta dir not found: $META_DIR (run make vendor_specs?)" >&2
  exit 1
fi

for f in "$META_DIR"/*.json; do
  [ -f "$f" ] || continue
  jq -r '.properties // {} | keys[]' "$f"
done | sort -u
