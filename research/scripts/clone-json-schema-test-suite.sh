#!/usr/bin/env sh
# Clone the JSON Schema Test Suite into research/json-schema-test-suite/ at SUITE_REV (`make
# vendor_test_suite`). Runs from any directory. Idempotent: safe to run repeatedly.
#
# Why the suite is pinned, and how to bump SUITE_REV: DESIGN.md, *Official JSON Schema Test Suite*.
set -e

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT"

SUITE_URL="https://github.com/json-schema-org/JSON-Schema-Test-Suite"
SUITE_REV="e2a68a15cd490750fd6b95e604e4054d7d978d1f"
SUITE_DIR="$REPO_ROOT/research/json-schema-test-suite"

mkdir -p "$(dirname "$SUITE_DIR")"
if [ ! -d "$SUITE_DIR/.git" ]; then
	git clone "$SUITE_URL" "$SUITE_DIR"
fi
cd "$SUITE_DIR"
if ! git cat-file -e "${SUITE_REV}^{commit}" 2>/dev/null; then
	git fetch origin
fi
git checkout --quiet --detach "$SUITE_REV"
echo "JSON Schema Test Suite at $(git rev-parse --short HEAD) in $SUITE_DIR"
