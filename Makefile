$(VERBOSE).SILENT:
.DEFAULT_GOAL := help

# `admit` (https://crates.io/crates/admit) throttles heavy jobs on shared machines. Optional: where it is not
# installed, ADMIT is empty and the commands run unchanged. Override with ADMIT=.
ADMIT ?= $(shell command -v admit >/dev/null 2>&1 && echo admit)
# `benchmark_full` outlasts admit's 1 h default timeout (it takes about an hour), and both timed
# benchmarks need a lot of memory, so they add these flags to ADMIT: a run starts only with 16G free.
# Override with BENCHMARK_ADMIT_FLAGS= (replaces both flags); with ADMIT= they run without admit.
BENCHMARK_ADMIT_FLAGS ?= --timeout 4h --force-mem 16G
BENCHMARK_ADMIT := $(if $(strip $(ADMIT)),$(ADMIT) $(BENCHMARK_ADMIT_FLAGS))

# mbx (https://github.com/jdx/mr-boxington) is a build cache shared by every checkout. Optional: where `mbx setup` has
# installed its `cargo` shim, recipes put the shim first on PATH. Turn it off with MBX_SHIM=.
ifeq ($(origin MBX_SHIM),undefined)
MBX_SHIM := $(shell for dir in "$${XDG_DATA_HOME:-$$HOME/.local/share}/mbx/bin" "$$HOME/Library/Application Support/mbx/bin"; do \
	if [ -x "$$dir/cargo" ] && [ -x "$$(head -n 1 "$$dir/mbx-target" 2>/dev/null)" ]; then echo "$$dir"; break; fi; done)
else ifeq ($(MBX_SHIM),)
export MBX_DISABLE := 1
endif
ifneq ($(MBX_SHIM),)
export PATH := $(MBX_SHIM):$(PATH)
endif
# Whatever measures time builds without mbx, even when the caller's PATH has the shim.
benchmark benchmark_reverse benchmark_full test_codegen_linear: export MBX_DISABLE := 1

.PHONY: help
help: # Prints out help
	@printf "%-30s %s\n" "target" "help"
	@printf "%-30s %s\n" "------" "----"
	@awk '/^[A-Za-z0-9_.-]+:.*## / { target = substr($$0, 1, index($$0, ":") - 1); text = substr($$0, index($$0, "## ") + 3); printf "\033[36m%-30s\033[0m %s\n", target, text }' $(MAKEFILE_LIST)
	@echo

.PHONY: lint
lint: ## checks the diagnostics ledger is append only, and formats the code with cargo fmt (the workspace and the isolated benchmark workspace) and the website's TypeScript with deno
	./scripts/check_diagnostics_ledger.sh
	cargo fmt
	cargo fmt --manifest-path $(BENCHMARK_ISOLATED)
	cd $(WEB) && deno fmt static/script/ && deno lint static/script/

# The benchmark competitors built apart from the workspace (their own workspace; see its
# Cargo.toml). `make test` lints it in each of its builds; `make benchmark` runs its
# generated-types build, `make benchmark_full` every build.
BENCHMARK_ISOLATED := json_schema_rs_benchmark/isolated/Cargo.toml

# Every feature except `arbitrary-precision`, which changes how every number is parsed and
# compared (exact beyond 64 bits). `make test` runs the workspace in both builds.
FEATURES_WITHOUT_ARBITRARY_PRECISION := json-schema-rs/uuid,json-schema-rs/chrono,json-schema-rs-macro/chrono,jsonschemars/chrono,json-schema-rs/http,json-schema-rs/indexmap,json-schema-rs-macro/uuid,json-schema-rs-macro/indexmap,jsonschemars/uuid,jsonschemars/http,jsonschemars/indexmap,json-schema-rs/linear-regex,jsonschemars/linear-regex,json-schema-rs-website/chrono,json-schema-rs-website/uuid,json-schema-rs/arrayvec,json-schema-rs-macro/arrayvec,json-schema-rs/bigdecimal,json-schema-rs-macro/bigdecimal,json-schema-rs/bytes,json-schema-rs-macro/bytes,json-schema-rs/either,json-schema-rs-macro/either,json-schema-rs/jiff,json-schema-rs-macro/jiff,json-schema-rs/raw_value,json-schema-rs-macro/raw_value,json-schema-rs/rust_decimal,json-schema-rs-macro/rust_decimal,json-schema-rs/smallvec,json-schema-rs-macro/smallvec,json-schema-rs/smol_str,json-schema-rs-macro/smol_str,json-schema-rs/url,json-schema-rs-macro/url,json-schema-rs/from-rust
# Every feature of the library, and of the macro crate, but `codegen` (with `--no-default-features`). One crate per
# build: with both selected, `json-schema-rs/uuid` would also turn on the macro crate's optional library dependency.
LIBRARY_FEATURES_WITHOUT_CODEGEN := uuid,chrono,http,async,indexmap,linear-regex,arbitrary-precision,arrayvec,bigdecimal,bytes,either,jiff,raw_value,rust_decimal,smallvec,smol_str,url,from-rust
MACRO_FEATURES_WITHOUT_CODEGEN := uuid,chrono,indexmap,arbitrary-precision,arrayvec,bigdecimal,bytes,either,jiff,raw_value,rust_decimal,smallvec,smol_str,url
# The macro crate's derive tests that need no `json_schema_to_rust!`, as `--test` flags.
DERIVE_TESTS := $(patsubst json_schema_rs_macro/tests/%.rs,--test %,$(filter-out %/derive_shared_payloads.rs,$(wildcard json_schema_rs_macro/tests/derive_*.rs)))

.PHONY: test
test: website ## builds the website, checks formatting, runs clippy and the tests in three builds (default features; every feature but arbitrary-precision; all features) and the library and derives without codegen, type-checks, lints and tests the website's TypeScript, and lints the isolated benchmark workspace and tests its adapters and model generator
	./scripts/check_workflows.sh
	./scripts/check_diagnostics_ledger.sh
	cargo fmt --check
	cargo fmt --check --manifest-path $(BENCHMARK_ISOLATED)
	cd $(WEB) && deno fmt --check static/script/ && deno lint static/script/ && deno check static/script/ && deno test static/script/
	# The playground's wasm builds (the workers' `Core`, without and with the Rust reader), which the native builds below never compile.
	$(ADMIT) cargo clippy -p json-schema-rs-playground --no-default-features --features wasm,schema --target wasm32-unknown-unknown
	$(ADMIT) cargo clippy -p json-schema-rs-playground --no-default-features --features wasm,reverse --target wasm32-unknown-unknown
	$(ADMIT) cargo check
	# Every crate's tests with default features alone, where feature-gated tests drop out.
	$(ADMIT) cargo clippy --tests
	$(ADMIT) cargo clippy --tests --features $(FEATURES_WITHOUT_ARBITRARY_PRECISION)
	$(ADMIT) cargo clippy --tests --all-features
	# Without the `codegen` feature (what a crate that only compiles generated code builds): the library and the
	# macro crate's derives, alone and with every other feature. The derive tests (below) build the macro crate
	# without `codegen`, but its dev-dependency on the library keeps the library's default features (`codegen`
	# included); the reverse-codegen integration crate covers the library without `codegen`.
	$(ADMIT) cargo clippy -p json-schema-rs -p json-schema-rs-macro --no-default-features
	$(ADMIT) cargo clippy -p json-schema-rs --no-default-features --features $(LIBRARY_FEATURES_WITHOUT_CODEGEN)
	$(ADMIT) cargo clippy -p json-schema-rs-macro --no-default-features --features $(MACRO_FEATURES_WITHOUT_CODEGEN)
	$(ADMIT) cargo clippy -p json-schema-rs-macro --no-default-features --lib $(DERIVE_TESTS)
	CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo clippy --all-targets --manifest-path $(BENCHMARK_ISOLATED) --features corvus
	CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo clippy --all-targets --manifest-path $(BENCHMARK_ISOLATED) --features jsonschema-macros
	# Fixture roots set to a directory without fixtures: only the built-in startup model is generated,
	# so this lints the harness code, not the generated models (whose lint cleanliness is codegen's).
	# Each model feature on its own and both together (the full run builds them together).
	BENCH_FIXTURE_ROOTS=$(CURDIR)/target/no-benchmark-fixtures CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo clippy --all-targets --manifest-path $(BENCHMARK_ISOLATED) --features reverse-codegen
	BENCH_FIXTURE_ROOTS=$(CURDIR)/target/no-benchmark-fixtures CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo clippy --all-targets --manifest-path $(BENCHMARK_ISOLATED) --features generated-types
	BENCH_FIXTURE_ROOTS=$(CURDIR)/target/no-benchmark-fixtures CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo clippy --all-targets --manifest-path $(BENCHMARK_ISOLATED) --features reverse-codegen,generated-types
	# The model generator's own tests (the schemars copy's translation).
	CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo clippy --all-targets --manifest-path $(BENCHMARK_ISOLATED) -p model-gen
	CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo test --manifest-path $(BENCHMARK_ISOLATED) -p model-gen
	# Each build's adapters against its tools' declared operations (no fixtures needed).
	BENCH_FIXTURE_ROOTS=$(CURDIR)/target/no-benchmark-fixtures CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo test --lib --manifest-path $(BENCHMARK_ISOLATED) --features corvus
	BENCH_FIXTURE_ROOTS=$(CURDIR)/target/no-benchmark-fixtures CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo test --lib --manifest-path $(BENCHMARK_ISOLATED) --features jsonschema-macros
	BENCH_FIXTURE_ROOTS=$(CURDIR)/target/no-benchmark-fixtures CARGO_TARGET_DIR=$(CURDIR)/target $(ADMIT) cargo test --lib --manifest-path $(BENCHMARK_ISOLATED) --features reverse-codegen,generated-types
	# Default features too (a plain `cargo test --workspace`), where tests that assume a feature fail.
	$(ADMIT) cargo test
	$(ADMIT) cargo test --features $(FEATURES_WITHOUT_ARBITRARY_PRECISION)
	$(ADMIT) cargo test --all-features
	$(ADMIT) cargo test -p json-schema-rs-macro --no-default-features --lib $(DERIVE_TESTS)
	$(MAKE) test_reverse_equivalence

# Where `make test_reverse_equivalence` logs each derived type's check.
EQUIVALENCE_LOG := $(CURDIR)/target/equivalence
# The macro crate's tests as `--test` flags. Selecting them by name over the whole workspace, not with `-p`, keeps
# the features `cargo test --all-features` resolves, so this runs that build's binaries instead of linking its own.
MACRO_TESTS := $(patsubst json_schema_rs_macro/tests/%.rs,--test %,$(wildcard json_schema_rs_macro/tests/*.rs))

.PHONY: test_reverse_equivalence
test_reverse_equivalence: ## runs the macro crate's tests with every derived root also built from its file's source (`from_rust`) and fails on any difference or any skip not in json_schema_rs_macro/tests/equivalence_skips.json (UPDATE=1 rewrites that list)
	rm -rf $(EQUIVALENCE_LOG) && mkdir -p $(EQUIVALENCE_LOG)
	JSON_SCHEMA_RS_EQUIVALENCE_LOG=$(EQUIVALENCE_LOG) $(ADMIT) cargo test --all-features $(MACRO_TESTS)
	JSON_SCHEMA_RS_EQUIVALENCE_LOG=$(EQUIVALENCE_LOG) $(ADMIT) cargo test --all-features --doc -- json_schema_rs_macro/
	JSON_SCHEMA_RS_EQUIVALENCE_LOG=$(EQUIVALENCE_LOG) JSON_SCHEMA_RS_EQUIVALENCE_REPORT=1 $(if $(UPDATE),JSON_SCHEMA_RS_EQUIVALENCE_UPDATE=1) $(ADMIT) cargo test --all-features --test equivalence_report -- --nocapture

.PHONY: fix
fix: ## applies cargo fix and clippy --fix to the workspace, even with uncommitted changes
	$(ADMIT) cargo fix --allow-dirty --allow-staged
	$(ADMIT) cargo clippy --fix --allow-dirty --allow-staged

.PHONY: vendor_specs
vendor_specs: ## download and vendor all JSON Schema specs from json-schema.org and IETF
	./specs/download.sh

.PHONY: publish_dry_run
publish_dry_run: ## dry run of publishing the workspace crates to crates.io, in order reverse core, library, macro, CLI, listing each package's files
	$(ADMIT) cargo publish --package json-schema-rs-reverse-core --package json-schema-rs --package json-schema-rs-macro --package jsonschemars --dry-run
	$(ADMIT) cargo package --package json-schema-rs-reverse-core --list
	$(ADMIT) cargo package --package json-schema-rs --list
	$(ADMIT) cargo package --package json-schema-rs-macro --list
	$(ADMIT) cargo package --package jsonschemars --list

# ---- Release: the `jsonschemars` CLI on every channel (dist-workspace.toml, .github/workflows/release.yml) ----------
#
# Needs dist (https://github.com/axodotdev/cargo-dist) at the version dist-workspace.toml pins. The tag that
# `make release VERSION=x.y.z RELEASE=1` pushes runs the release workflow, which builds every target and publishes
# every channel.

DIST ?= dist
CLI_IMAGE := jsonschemars:local
# What `make docker_run` passes to the CLI.
ARGS ?= --version

.PHONY: release
release: ## dry run of releasing VERSION=x.y.z (bump and dist plan, nothing pushed); RELEASE=1 opens the release PR, and once it merges, tags origin/main, which starts the release workflow
	RELEASE=$(RELEASE) ./scripts/release.sh "$(VERSION)"

.PHONY: release_dry_run
release_dry_run: ## plans the release for every target and channel, then builds the installers, Homebrew formula and npm package and the host's archive into target/distrib/, publishing nothing
	$(DIST) plan
	$(DIST) build --artifacts global
	$(ADMIT) $(DIST) build --artifacts local --target $$(rustc --print host-tuple)

.PHONY: release_generate
release_generate: ## regenerates .github/workflows/release.yml and the MSI definition from dist-workspace.toml, then applies the patches dist has no setting for (scripts/release_generate.sh)
	DIST=$(DIST) ./scripts/release_generate.sh

.PHONY: check_workflows
check_workflows: ## fails on any GitHub Actions `uses:` not pinned to a commit SHA, or a release.yml without scripts/release_generate.sh's patches (part of make test)
	./scripts/check_workflows.sh

.PHONY: docker_build
docker_build: ## builds the CLI's image (a static jsonschemars on an empty base) for the host's platform, or PLATFORM (linux/amd64 or linux/arm64)
	$(ADMIT) docker build \
		$(if $(PLATFORM),--platform $(PLATFORM)) \
		--label repo=json-schema-rs \
		--tag $(CLI_IMAGE) \
		--file jsonschemars/Dockerfile \
		.
	docker image prune -f --filter label=repo=json-schema-rs

.PHONY: docker_run
docker_run: ## runs the CLI's image with ARGS (default --version) as the caller's user, the current directory mounted at /work
	docker run --rm --label repo=json-schema-rs --read-only --cap-drop ALL --security-opt no-new-privileges \
		--user "$$(id -u):$$(id -g)" --volume "$(CURDIR):/work" $(CLI_IMAGE) $(ARGS)

.PHONY: research_clone
research_clone: ## clone or update competitor repos into research/repos/<lang>/<name>/ at their latest upstream version (includes BelfordZ crate, latest from crates.io); REFRESH=1 to force re-download BelfordZ
	@./research/scripts/clone-competitors.sh

.PHONY: harvest
harvest: ## generate Rust from every test schema of the competitors' code generators, cloned or moved to the commits in research/harvest-pins.txt first; known failures and skipped files are listed in json_schema_rs/tests/harvest.json
	@./research/scripts/clone-competitors.sh pinned
	$(ADMIT) cargo test -p json-schema-rs --test harvest -- --ignored

.PHONY: harvest_update
harvest_update: ## move the competitors' code generators and research/harvest-pins.txt to their latest upstream commits; then run make harvest and review what changed
	@./research/scripts/clone-competitors.sh repin

.PHONY: benchmark
benchmark: ## quick benchmark for every PR that can change performance or generated output; our library and CLI on main vs the working tree in one session; prints the PR's Performance section
	@$(BENCHMARK_ADMIT) ./json_schema_rs_benchmark/scripts/quick_benchmark.sh

.PHONY: benchmark_reverse
benchmark_reverse: ## reverse codegen A/B: the derive's schema generation and expansion time on BASE (default HEAD, an A/A control) vs the working tree
	@$(BENCHMARK_ADMIT) ./scripts/reverse_ab.sh $(or $(BASE),HEAD)

.PHONY: benchmark_smoke
benchmark_smoke: ## benchmark correctness check, no timing; every cell of our library and CLI probed once from a debug build
	@$(ADMIT) ./json_schema_rs_benchmark/scripts/smoke_benchmark.sh

.PHONY: benchmark_full
benchmark_full: ## full benchmark of every tool, ours and the competitors'; refreshes the committed results.{json,md}
	@$(BENCHMARK_ADMIT) ./json_schema_rs_benchmark/scripts/run_benchmark.sh

.PHONY: differential
differential: ## run the Bowtie differential-testing harness (our validator vs competitors on the official suite) and refresh committed results; needs uv + Docker + make vendor_test_suite
	@$(ADMIT) ./json_schema_rs_differential/scripts/run_differential.sh

.PHONY: docker-clean
docker-clean: ## remove this repo's Docker containers, images and volumes (label repo=json-schema-rs) and the Bowtie competitor images make differential pulled
	@./json_schema_rs_differential/scripts/docker_clean.sh

.PHONY: vendor_test_suite
vendor_test_suite: ## clone the JSON Schema Test Suite at its pinned commit (SUITE_REV) into research/json-schema-test-suite/
	@./research/scripts/clone-json-schema-test-suite.sh

.PHONY: test_json_schema_suite
test_json_schema_suite: ## run only the official JSON Schema Test Suite gate in both builds (also part of make test); run make vendor_test_suite first
	$(ADMIT) cargo test --features $(FEATURES_WITHOUT_ARBITRARY_PRECISION) --test json_schema_test_suite
	$(ADMIT) cargo test --all-features --test json_schema_test_suite

.PHONY: update_suite_xfail
update_suite_xfail: ## rewrite json_schema_rs/tests/suite_xfail.json (and suite_xfail_arbitrary_precision.json) to list exactly the suite tests that fail
	JSON_SCHEMA_RS_SUITE_XFAIL_UPDATE=1 $(ADMIT) cargo test --features $(FEATURES_WITHOUT_ARBITRARY_PRECISION) --test json_schema_test_suite
	JSON_SCHEMA_RS_SUITE_XFAIL_UPDATE=1 $(ADMIT) cargo test --all-features --test json_schema_test_suite

.PHONY: update_reverse_examples
update_reverse_examples: ## rewrite json_schema_rs_website/reverse/*.json: the schemas the reverse codegen page shows, from the derive
	JSON_SCHEMA_RS_WEBSITE_EXAMPLES_UPDATE=1 $(ADMIT) cargo test -p json-schema-rs-website --features json-schema-rs-website/chrono,json-schema-rs-website/uuid --test reverse_examples

# ---- Website (jsonschemars.com): json_schema_rs_website serves it, json_schema_rs_playground is its core ----------
#
# Needs: the wasm32-unknown-unknown target, wasm-bindgen-cli at the workspace's wasm-bindgen version, binaryen's
# wasm-opt, deno, and node (for sass through npx). The build writes to json_schema_rs_website/bin/ (served) and to
# json_schema_rs_website/static/{wasm,script/generated}/ (inputs to the hashing and the bundler); none is committed.
# The order is load-bearing: hashing reads the wasm, the bundler inlines the hash manifest, and the scripts are hashed
# once they exist.

WEB := json_schema_rs_website
WEB_BIN := json-schema-rs-website
WASM_BINDGEN ?= wasm-bindgen
WASM_OPT ?= wasm-opt
SASS ?= npx --yes sass@1.103.1
WEB_PORT ?= 8080
WEB_IMAGE := json-schema-rs-website:local
# Fake DSN for local runs: nothing is sent, the server and the page only need a well-formed one.
WEB_LOCAL_DSN := https://public@sentry.invalid/1
# The features the wasm uses (Rust's wasm32 defaults), so wasm-opt keeps them.
WASM_OPT_FEATURES := --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals --enable-reference-types --enable-multivalue

.PHONY: website_wasm
website_wasm: ## builds the playground's core to wasm with its JavaScript bindings, size-optimized: one for the validator and codegen pages, one with the Rust reader (feature `reverse`) for the reverse codegen page
	rm -rf $(WEB)/static/script/generated/core $(WEB)/static/script/generated/core-reverse $(WEB)/static/wasm
	mkdir -p $(WEB)/static/wasm
	$(MAKE) website_wasm_one FEATURES=wasm,schema GLUE=core WASM=json_schema_rs_playground_bg.wasm OPT_LEVEL=z
	# The Rust reader runs on every keystroke: opt-level s takes about a fifth less time than z
	# (the largest example's p95 is about 1 ms) for about 0.13 MB more gzipped download, on that page only.
	$(MAKE) website_wasm_one FEATURES=wasm,reverse GLUE=core-reverse WASM=json_schema_rs_playground_reverse_bg.wasm OPT_LEVEL=s

.PHONY: website_wasm_one
website_wasm_one: # builds one wasm: FEATURES at OPT_LEVEL, its glue in generated/GLUE, the module as static/wasm/WASM
	CARGO_PROFILE_WASM_OPT_LEVEL=$(OPT_LEVEL) $(ADMIT) cargo build --profile wasm -p json-schema-rs-playground --no-default-features --features $(FEATURES) --target wasm32-unknown-unknown
	mkdir -p $(WEB)/static/script/generated/$(GLUE)
	$(WASM_BINDGEN) --target web --remove-name-section --remove-producers-section \
		--out-dir $(WEB)/static/script/generated/$(GLUE) \
		target/wasm32-unknown-unknown/wasm/json_schema_rs_playground.wasm
	$(WASM_OPT) -Oz $(WASM_OPT_FEATURES) \
		-o $(WEB)/static/wasm/$(WASM) \
		$(WEB)/static/script/generated/$(GLUE)/json_schema_rs_playground_bg.wasm
	rm $(WEB)/static/script/generated/$(GLUE)/json_schema_rs_playground_bg.wasm

.PHONY: website_static
website_static: # copies the templates, images and wasm into bin
	rm -rf $(WEB)/bin/html $(WEB)/bin/static $(WEB)/bin/cache-buster.json
	mkdir -p $(WEB)/bin/static
	cp -R $(WEB)/html $(WEB)/bin/html
	cp -R $(WEB)/static/image $(WEB)/bin/static/image
	cp -R $(WEB)/static/wasm $(WEB)/bin/static/wasm

.PHONY: website_css
website_css: # compiles the Sass into bin
	$(SASS) --style=compressed --no-source-map $(WEB)/static/scss:$(WEB)/bin/static/stylesheet

.PHONY: website_assets
website_assets: # hashes every static asset but the scripts and writes the manifest module the bundler inlines
	cd $(WEB)/bin && WSB_ENVIRONMENT=local ./$(WEB_BIN) gen-static-assets
	mkdir -p $(WEB)/static/script/generated
	cp $(WEB)/bin/static/script/generated/cache-buster.ts $(WEB)/static/script/generated/cache-buster.ts

.PHONY: website_js
website_js: # bundles the TypeScript entry points into bin, then hashes them
	rm -rf $(WEB)/bin/static/script
	mkdir -p $(WEB)/bin/static/script
	cd $(WEB) && deno run --allow-read --allow-write --allow-env --allow-net --allow-run @todd/webserver-base/bundle
	cd $(WEB)/bin && WSB_ENVIRONMENT=local ./$(WEB_BIN) gen-static-scripts

.PHONY: website_tools
website_tools: # fails with what to install when a tool `make website` needs is not on PATH
	@missing=""; \
	for tool in $(firstword $(SASS)) deno $(WASM_BINDGEN) $(WASM_OPT); do \
		command -v "$$tool" > /dev/null || missing="$$missing $$tool"; \
	done; \
	if [ -n "$$missing" ]; then \
		echo "The website needs these on PATH:$$missing" >&2; \
		echo "  npx: Node.js, https://nodejs.org   deno: https://deno.com" >&2; \
		echo "  wasm-bindgen: cargo install wasm-bindgen-cli, at Cargo.lock's version   wasm-opt: https://github.com/WebAssembly/binaryen" >&2; \
		exit 1; \
	fi

.PHONY: website
website: website_tools ## builds the website into json_schema_rs_website/bin (the server, its wasm, styles, scripts and hashed assets)
	$(MAKE) website_wasm
	$(ADMIT) cargo build -p json-schema-rs-website --bin $(WEB_BIN)
	$(MAKE) website_static website_css
	cp target/debug/$(WEB_BIN) $(WEB)/bin/
	$(MAKE) website_assets website_js

.PHONY: website_dev
website_dev: website ## builds and serves the website on http://127.0.0.1:$(WEB_PORT) (local environment: nothing is sent to Sentry or Plausible)
	cd $(WEB)/bin && WSB_PORT=$(WEB_PORT) WSB_ENVIRONMENT=local WSB_SENTRY_SERVER_DSN=$(WEB_LOCAL_DSN) \
		WSB_SENTRY_BROWSER_DSN=$(WEB_LOCAL_DSN) ./$(WEB_BIN)

.PHONY: website_docker_build
website_docker_build: ## builds the website's production image for linux/amd64
	$(ADMIT) docker build \
		--platform linux/amd64 \
		--label repo=json-schema-rs \
		--tag $(WEB_IMAGE) \
		--file $(WEB)/Dockerfile \
		.
	docker image prune -f --filter label=repo=json-schema-rs

# The image run the way production runs it: read-only root, no capabilities, no new privileges, unprivileged user,
# loopback only. Production environment, so /metrics is live on container port 9000.
.PHONY: website_smoke_up
website_smoke_up: ## starts the built image on 127.0.0.1:$(WEB_PORT) (used by shakedown smoke)
	docker run --detach --rm \
		--name json-schema-rs-website-smoke-$(WEB_PORT) \
		--label repo=json-schema-rs \
		--read-only --cap-drop ALL --security-opt no-new-privileges --user 65534:65534 \
		--publish 127.0.0.1:$(WEB_PORT):8080 \
		--env WSB_ENVIRONMENT=production \
		--env WSB_SENTRY_SERVER_DSN=$(WEB_LOCAL_DSN) \
		--env WSB_SENTRY_BROWSER_DSN=$(WEB_LOCAL_DSN) \
		$(WEB_IMAGE) > /dev/null
	docker image inspect --format '{{.Id}}' $(WEB_IMAGE)

.PHONY: website_smoke_down
website_smoke_down: ## stops the smoke container (safe when it is not running)
	docker rm -f json-schema-rs-website-smoke-$(WEB_PORT) > /dev/null 2>&1 || true

.PHONY: website_smoke_logs
website_smoke_logs: ## prints the smoke container's output
	docker logs json-schema-rs-website-smoke-$(WEB_PORT) 2>&1 || true

.PHONY: test_codegen_linear
test_codegen_linear: ## times codegen on wide enums, unions, allOfs and same-named types at n and 16n in release, one test at a time, and fails on quadratic growth (not part of make test: timing)
	$(ADMIT) cargo test --release -p json-schema-rs --test codegen_linear -- --ignored --test-threads=1 --nocapture
