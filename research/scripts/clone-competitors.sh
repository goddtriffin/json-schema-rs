#!/usr/bin/env sh
# Clone or update competitor repos into research/repos/<lang>/<name>/. Runs from any directory.
# Idempotent: safe to run repeatedly. A failure on one competitor does not stop the rest; failures
# are listed at the end and the script exits 1.
#
#   clone-competitors.sh          every competitor at its latest upstream version
#                                 (`make research_clone`)
#   clone-competitors.sh pinned   only the repos of research/harvest-pins.txt, at their pinned
#                                 commits (`make harvest`); offline when they are there already
#   clone-competitors.sh repin    only those repos, at their latest commits, which become the pins
#                                 (`make harvest_update`)
set -e

MODE="${1-latest}"
case "$MODE" in
latest | pinned | repin) ;;
*)
	echo "usage: $0 [pinned|repin]" >&2
	exit 2
	;;
esac

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT"

PINS="$REPO_ROOT/research/harvest-pins.txt"
FAILURES=""

# checkout_pin <lang>/<dir> <url> <commit>: the clone (made when it is missing) at that commit.
checkout_pin() {
	CLONE="$REPO_ROOT/research/repos/$1"
	if [ ! -d "$CLONE/.git" ]; then
		git clone --depth 1 "$2" "$CLONE" || return 1
	fi
	if [ "$(git -C "$CLONE" rev-parse HEAD)" = "$3" ]; then
		return 0
	fi
	echo "==> $1 at $3"
	git -C "$CLONE" fetch --depth 1 "$2" "$3" &&
		git -C "$CLONE" checkout --quiet --force --detach "$3"
}

# git_clone_or_pull <lang> <dir> <url>: clone, or hard-reset an existing clone to the latest
# commit of the remote's default branch. Clones are read-only research copies, so local state is
# discarded. Clones are shallow (only the latest commit): the research reads the current source,
# and full histories cost gigabytes (one competitor's alone is several).
git_clone_or_pull() {
	lang="$1"
	dir="$2"
	url="$3"
	if [ "$MODE" != latest ]; then
		pin="$(awk -v repo="$lang/$dir" '$1 == repo { print $2 }' "$PINS")"
		if [ -z "$pin" ]; then
			return 0
		fi
		if [ "$MODE" = pinned ]; then
			checkout_pin "$lang/$dir" "$url" "$pin" || FAILURES="$FAILURES $lang/$dir"
			return 0
		fi
	fi
	LANG_REPOS="$REPO_ROOT/research/repos/$lang"
	mkdir -p "$LANG_REPOS"
	echo "==> $lang/$dir"
	if [ -d "$LANG_REPOS/$dir/.git" ]; then
		if ! (cd "$LANG_REPOS/$dir" &&
			git remote set-url origin "$url" &&
			git remote set-head origin --auto &&
			git fetch --depth 1 --prune origin &&
			git reset --hard origin/HEAD); then
			FAILURES="$FAILURES $lang/$dir"
			return 0
		fi
	else
		if ! git clone --depth 1 "$url" "$LANG_REPOS/$dir"; then
			FAILURES="$FAILURES $lang/$dir"
			return 0
		fi
	fi
	if [ "$MODE" = repin ]; then
		head="$(git -C "$LANG_REPOS/$dir" rev-parse HEAD)"
		awk -v repo="$lang/$dir" -v head="$head" '$1 == repo { $2 = head } 1' "$PINS" >"$PINS.new"
		mv "$PINS.new" "$PINS"
	fi
}

# Rust
git_clone_or_pull "rust" "Stranger6667-jsonschema-rs" "https://github.com/Stranger6667/jsonschema-rs"
git_clone_or_pull "rust" "Marwes-schemafy" "https://github.com/Marwes/schemafy"
git_clone_or_pull "rust" "oxidecomputer-typify" "https://github.com/oxidecomputer/typify"
git_clone_or_pull "rust" "GREsau-schemars" "https://github.com/GREsau/schemars"
git_clone_or_pull "rust" "santhosh-tekuri-boon" "https://github.com/santhosh-tekuri/boon"

# BelfordZ json_schema: crates.io tarball (no Git repo). Always resolves the latest stable
# version from the crates.io API and re-downloads when the local copy is a different version.
# Set REFRESH=1 to force re-download.
RUST_REPOS="$REPO_ROOT/research/repos/rust"
BELFORDZ_DIR="$RUST_REPOS/BelfordZ-json-schema"
BELFORDZ_CARGO="$BELFORDZ_DIR/Cargo.toml"
CRATES_UA="json-schema-rs-research (https://github.com/goddtriffin/json-schema-rs)"

if [ "$MODE" = latest ]; then
	echo "==> rust/BelfordZ-json-schema"
	JSON_SCHEMA_CRATE_VERSION="$(curl -sfL -A "$CRATES_UA" "https://crates.io/api/v1/crates/json_schema" |
		sed -n 's/.*"max_stable_version":"\([^"]*\)".*/\1/p')"
fi

if [ "$MODE" != latest ]; then
	: # not a source of the harvest
elif [ -z "$JSON_SCHEMA_CRATE_VERSION" ]; then
	FAILURES="$FAILURES rust/BelfordZ-json-schema"
else
	if [ -n "${REFRESH-}" ]; then
		rm -rf "$BELFORDZ_DIR"
	fi

	if [ -f "$BELFORDZ_CARGO" ] && grep -q 'name = "json_schema"' "$BELFORDZ_CARGO" && grep -q "^version = \"$JSON_SCHEMA_CRATE_VERSION\"" "$BELFORDZ_CARGO"; then
		echo "already at json_schema $JSON_SCHEMA_CRATE_VERSION"
	else
		CRATE_URL="https://crates.io/api/v1/crates/json_schema/$JSON_SCHEMA_CRATE_VERSION/download"
		TARBALL="$RUST_REPOS/json_schema-$JSON_SCHEMA_CRATE_VERSION.tar.gz"
		EXTRACTED="$RUST_REPOS/json_schema-$JSON_SCHEMA_CRATE_VERSION"

		if curl -sfL -A "$CRATES_UA" "$CRATE_URL" -o "$TARBALL" && tar -xzf "$TARBALL" -C "$RUST_REPOS"; then
			rm -rf "$BELFORDZ_DIR"
			mkdir -p "$BELFORDZ_DIR"
			( cd "$EXTRACTED" && tar cf - . ) | ( cd "$BELFORDZ_DIR" && tar xf - )
			echo "downloaded json_schema $JSON_SCHEMA_CRATE_VERSION"
		else
			FAILURES="$FAILURES rust/BelfordZ-json-schema"
		fi
		rm -rf "$EXTRACTED" "$TARBALL"
	fi
fi

# Python
git_clone_or_pull "python" "python-jsonschema-jsonschema" "https://github.com/python-jsonschema/jsonschema"
git_clone_or_pull "python" "koxudaxi-datamodel-code-generator" "https://github.com/koxudaxi/datamodel-code-generator"
git_clone_or_pull "python" "horejsek-python-fastjsonschema" "https://github.com/horejsek/python-fastjsonschema"
git_clone_or_pull "python" "pydantic-pydantic" "https://github.com/pydantic/pydantic"

# Go
git_clone_or_pull "go" "santhosh-tekuri-jsonschema" "https://github.com/santhosh-tekuri/jsonschema"
git_clone_or_pull "go" "omissis-go-jsonschema" "https://github.com/omissis/go-jsonschema"
git_clone_or_pull "go" "xeipuuv-gojsonschema" "https://github.com/xeipuuv/gojsonschema"

# Java
git_clone_or_pull "java" "networknt-json-schema-validator" "https://github.com/networknt/json-schema-validator"
git_clone_or_pull "java" "joelittlejohn-jsonschema2pojo" "https://github.com/joelittlejohn/jsonschema2pojo"
git_clone_or_pull "java" "java-json-tools-json-schema-validator" "https://github.com/java-json-tools/json-schema-validator"

# TypeScript (quicktype is a multi-language generator)
git_clone_or_pull "typescript" "ajv-validator-ajv" "https://github.com/ajv-validator/ajv"
git_clone_or_pull "typescript" "bcherny-json-schema-to-typescript" "https://github.com/bcherny/json-schema-to-typescript"
git_clone_or_pull "typescript" "glideapps-quicktype" "https://github.com/glideapps/quicktype"

# C
git_clone_or_pull "c" "netmail-open-wjelement" "https://github.com/netmail-open/wjelement"
git_clone_or_pull "c" "badicsalex-json_schema_to_c" "https://github.com/badicsalex/json_schema_to_c"
git_clone_or_pull "c" "helmut-jacob-jsonschema-c" "https://github.com/helmut-jacob/jsonschema-c"

# C++
git_clone_or_pull "cpp" "sourcemeta-blaze" "https://github.com/sourcemeta/blaze"
git_clone_or_pull "cpp" "pboettch-json-schema-validator" "https://github.com/pboettch/json-schema-validator"
git_clone_or_pull "cpp" "tristanpenman-valijson" "https://github.com/tristanpenman/valijson"

# Zig
git_clone_or_pull "zig" "pascalPost-json-schema-validator" "https://github.com/pascalPost/json-schema-validator"
git_clone_or_pull "zig" "travisstaloch-json-schema-gen" "https://github.com/travisstaloch/json-schema-gen"

# C#
git_clone_or_pull "csharp" "RicoSuter-NJsonSchema" "https://github.com/RicoSuter/NJsonSchema"
git_clone_or_pull "csharp" "json-everything-json-everything" "https://github.com/json-everything/json-everything"
git_clone_or_pull "csharp" "corvus-dotnet-Corvus.JsonSchema" "https://github.com/corvus-dotnet/Corvus.JsonSchema"

# PHP
git_clone_or_pull "php" "jsonrainbow-json-schema" "https://github.com/jsonrainbow/json-schema"
git_clone_or_pull "php" "opis-json-schema" "https://github.com/opis/json-schema"
git_clone_or_pull "php" "wol-soft-php-json-schema-model-generator" "https://github.com/wol-soft/php-json-schema-model-generator"

# Kotlin
git_clone_or_pull "kotlin" "pwall567-json-kotlin-schema-codegen" "https://github.com/pwall567/json-kotlin-schema-codegen"
git_clone_or_pull "kotlin" "pwall567-json-kotlin-schema" "https://github.com/pwall567/json-kotlin-schema"

# Lua
git_clone_or_pull "lua" "fperrad-lua-schema" "https://framagit.org/fperrad/lua-schema.git"
git_clone_or_pull "lua" "api7-jsonschema" "https://github.com/api7/jsonschema"

# Ruby
git_clone_or_pull "ruby" "davishmcclurg-json_schemer" "https://github.com/davishmcclurg/json_schemer"
git_clone_or_pull "ruby" "voxpupuli-json-schema" "https://github.com/voxpupuli/json-schema"

# Dart
git_clone_or_pull "dart" "Workiva-json_schema" "https://github.com/Workiva/json_schema"
git_clone_or_pull "dart" "jpedrosouza-json_schema_to_freezed" "https://github.com/jpedrosouza/json_schema_to_freezed"

# Swift
git_clone_or_pull "swift" "kylef-JSONSchema.swift" "https://github.com/kylef/JSONSchema.swift"
git_clone_or_pull "swift" "ajevans99-swift-json-schema" "https://github.com/ajevans99/swift-json-schema"

if [ -n "$FAILURES" ]; then
	echo "error: failed to clone or update:$FAILURES" >&2
	exit 1
fi
