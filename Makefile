$(VERBOSE).SILENT:
.DEFAULT_GOAL := help

# `admit` (crate `stokehold`) throttles heavy jobs on shared machines. Optional: where it is not
# installed, ADMIT is empty and the commands run unchanged. Override with ADMIT=.
ADMIT ?= $(shell command -v admit >/dev/null 2>&1 && echo admit)
# `benchmark_full` outlasts admit's 1 h default timeout (it takes about an hour), and both timed
# benchmarks need a lot of memory, so they add these flags to ADMIT: a run starts only with 16G free.
# Override with BENCHMARK_ADMIT_FLAGS= (replaces both flags); with ADMIT= they run without admit.
BENCHMARK_ADMIT_FLAGS ?= --timeout 4h --force-mem 16G
BENCHMARK_ADMIT := $(if $(strip $(ADMIT)),$(ADMIT) $(BENCHMARK_ADMIT_FLAGS))

.PHONY: help
help: # Prints out help
	@IFS=$$'\n' ; \
	help_lines=(`fgrep -h "##" $(MAKEFILE_LIST) | fgrep -v fgrep | sed -e 's/\\$$//' | sed -e 's/##/:/'`); \
	printf "%-30s %s\n" "target" "help" ; \
	printf "%-30s %s\n" "------" "----" ; \
	for help_line in $${help_lines[@]}; do \
			IFS=$$':' ; \
			help_split=($$help_line) ; \
			help_command=`echo $${help_split[0]} | sed -e 's/^ *//' -e 's/ *$$//'` ; \
			help_info=`echo $${help_split[2]} | sed -e 's/^ *//' -e 's/ *$$//'` ; \
			printf '\033[36m'; \
			printf "%-30s %s" $$help_command ; \
			printf '\033[0m'; \
			printf "%s\n" $$help_info; \
	done
	@echo

.PHONY: lint
lint: ## formats the code with cargo fmt (the workspace and the isolated benchmark workspace)
	cargo fmt
	cargo fmt --manifest-path $(BENCHMARK_ISOLATED)

# The benchmark competitors built apart from the workspace (their own workspace; see its
# Cargo.toml). `make test` lints it in each of its builds; `make benchmark` runs its
# generated-types build, `make benchmark_full` every build.
BENCHMARK_ISOLATED := json_schema_rs_benchmark/isolated/Cargo.toml

# Every feature except `arbitrary-precision`, which changes how every number is parsed and
# compared (exact beyond 64 bits). `make test` runs the workspace in both builds.
FEATURES_WITHOUT_ARBITRARY_PRECISION := json-schema-rs/uuid,json-schema-rs/chrono,json-schema-rs-macro/chrono,jsonschemars/chrono,json-schema-rs/http,json-schema-rs/indexmap,json-schema-rs-macro/uuid,json-schema-rs-macro/indexmap,jsonschemars/uuid,jsonschemars/http,jsonschemars/indexmap,json-schema-rs/linear-regex,jsonschemars/linear-regex

.PHONY: test
test: ## checks formatting, runs clippy and the tests in three builds (default features; every feature but arbitrary-precision; all features) and lints the isolated benchmark workspace and tests its adapters and model generator
	cargo fmt --check
	cargo fmt --check --manifest-path $(BENCHMARK_ISOLATED)
	$(ADMIT) cargo check
	# Every crate's tests with default features alone, where feature-gated tests drop out.
	$(ADMIT) cargo clippy --tests
	$(ADMIT) cargo clippy --tests --features $(FEATURES_WITHOUT_ARBITRARY_PRECISION)
	$(ADMIT) cargo clippy --tests --all-features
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

.PHONY: fix
fix: ## applies cargo fix and clippy --fix to the workspace, even with uncommitted changes
	$(ADMIT) cargo fix --allow-dirty --allow-staged
	$(ADMIT) cargo clippy --fix --allow-dirty --allow-staged

.PHONY: vendor_specs
vendor_specs: ## download and vendor all JSON Schema specs from json-schema.org and IETF
	./specs/download.sh

.PHONY: publish_dry_run
publish_dry_run: ## dry run of publishing the workspace crates to crates.io, in order library, macro, CLI, listing each package's files
	$(ADMIT) cargo publish --package json-schema-rs --dry-run
	$(ADMIT) cargo package --package json-schema-rs --list
	$(ADMIT) cargo publish --package json-schema-rs-macro --dry-run
	$(ADMIT) cargo package --package json-schema-rs-macro --list
	$(ADMIT) cargo publish --package jsonschemars --dry-run
	$(ADMIT) cargo package --package jsonschemars --list

.PHONY: research_clone
research_clone: ## clone or update competitor repos into research/repos/<lang>/<name>/ at their latest upstream version (includes BelfordZ crate, latest from crates.io); REFRESH=1 to force re-download BelfordZ
	@./research/scripts/clone-competitors.sh

.PHONY: benchmark
benchmark: ## quick benchmark for every PR that can change performance or generated output; our library and CLI on main vs the working tree in one session; prints the PR's Performance section
	@$(BENCHMARK_ADMIT) ./json_schema_rs_benchmark/scripts/quick_benchmark.sh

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

.PHONY: research_harvest_tests
research_harvest_tests: ## stub for harvesting test schemas from competitor repos; prints a notice and exits 1
	@echo "Not implemented. See research/test-harvest/README.md for the plan."
	@exit 1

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
