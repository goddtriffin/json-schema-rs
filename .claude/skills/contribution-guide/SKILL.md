---
name: contribution-guide
description: Use when contributing to the json-schema-rs crate (adding features, fixing bugs, understanding code layout, researching specs and competitors). Rules for every change are in AGENTS.md; consumer information is in README.md; design reasoning is in DESIGN.md.
---

# json-schema-rs (contribution guide)

This skill is **how to contribute**: the implementation workflow and resources. The rules every change follows (priorities, requirements, documentation) are in [AGENTS.md](../../../AGENTS.md); the reasons behind the design are in [DESIGN.md](../../../DESIGN.md).

## Purpose

The json-schema-rs crate provides **three tools**:

1. **JSON Schema → Rust struct** (codegen): generate Rust types from a JSON Schema.
2. **Rust struct → JSON Schema** (reverse codegen): generate a JSON Schema from Rust types, either compiled (`#[derive(ToJsonSchema)]`) or read as text (`from_rust`: the CLI's `generate json-schema` and the playground). Both use one reader, `json_schema_rs_reverse_core`, and one set of `derive_support` functions; see DESIGN.md, *Schema from Rust source*.
3. **JSON Schema validator**: two inputs—JSON Schema definition and JSON instance—output validation result.

**For every feature we develop, update, or fix, implement it for each of these three tools** where the feature applies (some features may apply to only one or two tools).

## Resources

When implementing a feature, use these resources. Each is described by **what it is**, **how to use it**, and **when to use it**.

- **JSON Schema specs** (`specs/`) — *What:* Local copy of JSON Schema drafts (draft-00 through 2020-12), obtained by running `make vendor_specs` (or `./specs/download.sh`). They are gitignored and not in the repo. *How:* Read HTML/JSON under `specs/json-schema.org/`; run `./research/scripts/list_keywords.sh` (needs `jq`) for the canonical 2020-12 keyword list. Use **only** these local specs—no web. If specs are missing, run `make vendor_specs`. *When:* At the start of every feature (understand how the keyword is defined and how it behaves in each draft); when recording a spec quirk or divergence in DESIGN.md.

- **Research reports** (`research/reports/<lang>/{org}-{repo}.md`) — *What:* Structured reports on competitor libraries (what they support, how they implement features). *How:* Read the report for the feature you're implementing; rank approaches by our priorities (AGENTS.md, *Priorities*); add or update sections when you learn something new. *When:* When implementing a feature (see how others did it before writing code); after implementing (contribute back so the report stays the knowledge source). See the **competitor-json-schema-codegen-analysis** skill for how reports are produced and the report template.

- **Cloned competitor repos** (`research/repos/<lang>/<name>/`) — *What:* Git-ignored vendored clones of competitor codebases. *How:* Read source code when the research report lacks detail. Do not run untrusted code without review. *When:* After reading the research report, when you need code-level or high-granularity detail. Prefer the report first; use clones for depth.

- **DESIGN.md** (repo root) — *What:* Why the code is the way it is: decisions and their reasons, trade-offs, spec quirks and divergences. *How:* Read the relevant section(s) before implementing; record the decisions your change makes, per AGENTS.md, *Documentation*. The code is the source of truth for what it does. *When:* At the start of a feature, and in the PR that makes a decision.

- **README.md** (repo root) — *What:* The landing page for consumers. *How:* Update it when you change anything users see (features, CLI, spec support), per AGENTS.md, *Documentation*. *When:* In the PR that changes it.

## Implementation workflow

### Before implementing

**Always read the relevant parts of these resources** before implementing a new feature, so you're aware of everything you need to be aware of:

- **DESIGN.md** — Our decisions for the keyword/feature, and its spec quirks and divergences.
- **README.md** — What we currently expose to users; which specs we support; how the library is presented.
- **JSON Schema specs** (`specs/`) — How the keyword is defined and how it behaves in each draft we care about. Download with `make vendor_specs`; they are gitignored.
- **Competitor research reports** (`research/reports/<lang>/{org}-{repo}.md`) — How other libraries implement this feature; rank by our priorities (AGENTS.md).
- **Locally cloned competitor repos** (`research/repos/<lang>/<name>/`) — When the research report lacks detail, read the source for code-level insight.

Read as much as needed from each; don't skip this step. It ensures we stay spec-aligned, avoid duplicating work, and learn from competitors.

### Implement

Schema model, codegen/validation behavior, tests, examples. Follow Contribution Guidelines below.

### After implementing

1. **Update the docs** your change affects, per AGENTS.md, *Documentation*: DESIGN.md for each decision and spec divergence, README.md for anything users see.
2. **Update the research report** — If you learned something new about a competitor (from a cloned repo or elsewhere) that isn't already covered by the research report, add or update the report so we retain that knowledge for next time.

### When implementing a new JSON Schema feature or updating/verifying an existing one

Follow these steps for **every** new JSON Schema feature and for **every** update or verification of an existing feature (e.g. a keyword or related behavior like `type: "object"`):

1. **Spec audit:** Check the keyword (and related behavior) against **all** JSON Schema specifications we support (draft-00 through 2020-12) using **only** the local specs under `specs/` (`make vendor_specs`): how the keyword is defined and how it behaves in each relevant draft.
2. **DESIGN.md:** Record the decisions, the draft differences that shape the code, and any divergence from the spec, each linked to its spec section.
3. **Dialect and settings:** If spec versions handle the feature differently, put the difference in the **`Dialect`** (`json_schema/dialect.rs`): a keyword in each draft's keyword table (with its subschema position), and a behaviour as a flag with each draft's default in `Dialect::for_spec_version`. Code reads `schema.dialect()`; never branch on `SpecVersion`. When the flag gets its first consumer, add its per-flag override to `JsonSchemaSettings` (an `Option`, `None` = follow the draft; an enum when the setting is a choice of modes) and apply it in `resolve_dialect`. A shape difference the model cannot hold (draft 4's boolean `exclusiveMinimum`) is normalised once at parse time; one it can hold stays as written, and its readers follow the dialect (draft-4 `id`, read through the id keyword). See DESIGN.md, *Drafts, dialects and vocabularies*.
4. **Default = latest spec:** With no `$schema` and no settings, the dialect is Draft 2020-12 (the latest we support); `JsonSchemaSettings::default()` pins nothing and follows each document's `$schema`.
5. **All tools:** Implement or update the feature for **every applicable tool**: JSON Schema → Rust codegen (and all frontends: library golden, CLI, generated Rust build + deserialize, macro), and the **validator**. Add tests for each. A derive attribute or a newly mapped type goes in the shared reader or the kernels, so `from_rust` gets it too; a new third-party type also needs its entry in `from_rust/table.rs`. `make test_reverse_equivalence` checks that both paths give the same schema.

**Checklist** (copy when starting a new feature or verification):

- [ ] Spec audit (local specs only; draft-00 through 2020-12)
- [ ] DESIGN.md: decisions, draft differences, divergences
- [ ] Dialect table/flag (+ settings override) if spec versions differ
- [ ] Default dialect = Draft 2020-12
- [ ] All tools: codegen (all frontends) + validator; tests

## Working style

These apply to **every** change, not only JSON Schema features.

### Prefer `make` targets over hand-written commands

Always drive repo workflows through their **Makefile target** rather than a manually crafted command, wherever a target exists: `make test` (not a bare `cargo test`), `make lint`, `make benchmark` (and `make benchmark_full`), `make differential`, `make vendor_specs`, `make vendor_test_suite`, and so on. The targets encode the correct flags — for example, `make test` runs every build (default features, every feature but `arbitrary-precision`, and all features), so feature-gated code (like the `uuid` feature) is always compiled and exercised, whereas a raw `cargo test` silently skips optional features and drifts from what reviewers run. Reach for a raw `cargo`/shell command only when no target covers the task (e.g. a one-off `cargo test <name>` while iterating on a single test); when a raw workflow recurs, add or extend a `make` target instead.

### Run only the harnesses the PR needs

Run only the harnesses a PR needs, once, as the final step after correctness is confirmed: which ones, and when, is AGENTS.md, requirement 3. See `json_schema_rs_differential/README.md` for the differential harness's prerequisites. To bump the official test suite, see DESIGN.md, *Official JSON Schema Test Suite*.

### Documentation

The rules live in [AGENTS.md](../../../AGENTS.md), *Documentation*: each file's job, the "document or not" test, the rules and upkeep.

### Performance work

For any speed, memory or generated-code-size work, use the **optimize-library** skill: how to find a target by measuring, the correctness and measurement rules, and the data-oriented lenses.

### Orchestrate with subagents

Default to **fanning work out to subagents** and keeping the main agent as an **orchestrator**. This serves two goals: it keeps large reads, searches, and iterative compile/test loops out of the main context (saving context budget), and it **parallelizes** independent implementation work. Decompose a change into independent units (e.g. distinct tools, files, or scenarios), dispatch each to a subagent with a precise, self-contained brief, and have the orchestrator integrate and verify the results. Give each subagent a **narrow, non-overlapping** scope so they never edit the same files concurrently. Implement directly (no fan-out) only for small, tightly-coupled changes where coordination overhead would exceed the benefit.

### Verify at the end of a round — never mid-flight

Run `make test` to confirm correctness at the **end of an implementation round**, once the code is actually ready for linting and testing. **Do not** run `make test`/`make lint`/`make benchmark` in the *middle* of development — and especially not while subagents are still working. Mid-round verification at best slows the round down, and at worst breaks a subagent's in-flight work because that code was not yet ready to compile, lint, or test. The orchestrator runs the full verification pass **once**, after all subagents have returned and their work is integrated. The harnesses take several minutes each: run the ones the PR needs only once the change is correct, as the very last step before opening or updating the PR, never in the middle of work. (A subagent may run a **narrow, targeted** check on its own isolated piece before returning; the *full* `make test` / `make benchmark` sweep is the orchestrator's job at the end.)

## Contribution Guidelines

### Git

- **Branch, PR, never merge.** Work on a feature branch, review your own diff, then commit, push and open a PR once it is ready for human review. Never merge a PR or push to `main`; a human reviewer merges. After the merge, reset the local checkout to `main` and close any related issues that did not close automatically. See [AGENTS.md](../../../AGENTS.md), *Version control*.

### Testing

- **Inlined tests**: Most tests have input and expected output inlined in the test method (no file loading).
- **File-based test**: When the test suite includes file-based tests (schema + expected output), **always update those files** when implementing new features so the file-based test exercises the new behavior.
- **Unit tests**: Add `#[cfg(test)]` tests in the relevant module(s) for feature-specific logic. **Always write exhaustive unit tests** so that every new feature is fully verified. At a minimum, have unit tests that cover **success and failure conditions**, and **edge cases** that you are aware of. Aim for one unit test per **code path** (e.g. one test for each possible outcome or branch), plus **opposite pairings** such as success vs failure, enabled vs disabled, bounds present vs absent, or fallback vs non-fallback.
- **Test shape**: Prefer **one assertion per test**. Each test should have an `expected` value, an `actual` value, and a single comparison (e.g. `assert_eq!(expected, actual)`). Test the **whole scenario**: avoid asserting on subsets of `actual` (e.g. no `actual.contains(...)` or checking only one field); compare the full value so the test validates the entire behavior. **Exceptions**: When the type does not support `PartialEq` (e.g. some error types), use a single `assert!(matches!(actual, ...))` with a named `actual`; document the expected variant in a comment if helpful.
- **Test names describe behaviour**: name a test for what it checks (`integer_accepts_zero_fraction_float`), never for an issue, PR or bug number (`issue_29_...`). A test outlives the issue that prompted it; the link lives in the `known_failure(N, ...)` argument and the file's `// --- #N: ... ---` group comment, both of which go away when the bug is fixed.
- **Assertions**: Always use named `expected` and `actual` and a single comparison; for string output use full expected strings and `assert_eq!(expected, actual)`.
- **Integration tests**: Integration tests use the public API; keep them in the integration test module.
- **Official suite gate and known failures**: `make test` runs the official JSON Schema Test Suite against the known-failure manifest `json_schema_rs/tests/suite_xfail.json` (`suite_xfail_arbitrary_precision.json` in the `arbitrary-precision` build; `make test` runs both builds) and fails on unexpected failures **and** unexpected passes. When a change makes suite tests pass, remove their entries (or run `make update_suite_xfail` and review the diff). Every open bug has a test wrapped in `known_failure` / `known_failure_in_child_process` (`tests/known_failures.rs` in each crate); when fixing a bug, unwrap its tests into plain `#[test]`s. When filing a bug you do not fix in the same change, add such a test. See DESIGN.md, *Official JSON Schema Test Suite* and *Known failures*.
- **Codegen scenario × frontend coverage**: For **codegen** features and edge cases, treat each as a **scenario** (e.g. "single required string", "nested object", "hyphenated key", "dedupe", "model name source"). **Requirement:** Implement the same scenario (same schema(s) and expectations) across every **applicable** codegen frontend: **Golden string** (library API: unit in `rust_backend.rs` and/or integration in `integration.rs` with full expected string); **CLI** (run `jsonschemars generate rust -o DIR ...`, assert output files and content); **Generated Rust build + deserialize** (a member of the workspace `generated_rust_build_and_deserialize_all_scenarios` in `integration.rs` builds, lints and runs; see DESIGN.md, *Codegen tests*); **Macro** (single inline, single path, multiple inline, multiple path as applicable). When adding a **new scenario**, add tests for all applicable frontends. When adding a **new frontend**, add tests for all existing scenarios that apply. This ensures codegen behavior stays in lockstep for every consumer entry point.
- **Debugging a test**: dev builds carry file and line numbers only. To see variables in a debugger, run `CARGO_PROFILE_DEV_DEBUG=full cargo test <name>`.
- **Inspecting generated code**: the last run of `generated_rust_build_and_deserialize_all_scenarios`, passed or failed, leaves its Rust sources in `target/integration_codegen/generated/scenarios/<scenario>/src/` and its programs in `target/integration_codegen/debug/compile_test_<scenario>`; the next run deletes them.
- **Large struct construction in tests:** When a test creates an instance of a large struct (e.g. `JsonSchema`), only manually set the fields that are relevant to the test. Use `..Default::default()` to fill in the rest. This makes it clear which fields and behavior the test cares about.

### Code Conventions

- **Priorities, backwards compatibility, `#[expect]` over `#[allow]`, no unbounded recursion and durable wording:** see [AGENTS.md](../../../AGENTS.md). They apply to every change.
- **Rust conventions and style:** We care greatly that our code adheres to **idiomatic Rust**—standard types, traits, patterns, and the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/). We often review competitor libraries implemented in other languages; our library is written in Rust and **must** follow Rust conventions, coding style, and best practices (e.g. use `Result` for fallible operations, prefer enums over stringly-typed errors). Do not mirror non-Rust idioms from competitors when they conflict with Rust conventions. This applies to production code and tests.
- Run `make lint test` at the **end of an implementation round**, never mid-development, and the harnesses the PR needs once, last, before the PR. See [Verify at the end of a round](#verify-at-the-end-of-a-round--never-mid-flight).
- Never fail silently; log errors internally (customer-facing message can differ).
- Follow existing patterns: custom Error enum, BTreeMap for ordering, explicit type annotations on all variables.

### Adding New JSON Schema Support

- Add a schema model field only when the library reads the keyword: add the field to `JsonSchema` (`json_schema/json_schema.rs`), its key to the `schema_fields!` table there, and its `set!` arm to the hand-written `Deserialize` (the next index; grow `seen`). Then handle it where the compiler points: the hand-written `Serialize` (its JSON name and when it is skipped), `Clone`, `PartialEq`, `Debug` and `Drop` in `json_schema/model_traits.rs`, the nesting check in `json_schema/depth.rs` and `typed_data_fits` in `json_schema/registry.rs` if it holds a subschema or a container. Every other key stays in `JsonSchema::extensions`. See DESIGN.md, *Schema model: struct, not enum*.
- For an unsupported keyword or type, decide the behaviour (ignore or fail) and record it in DESIGN.md, and in README.md if users see it.

## Repository layout

- **Workspace**: the library `json_schema_rs/`, the `jsonschemars` CLI `jsonschemars/`, the macros `json_schema_rs_macro/`, and the harnesses `json_schema_rs_benchmark/` and `json_schema_rs_differential/`. The root `Cargo.toml` defines the workspace.
- **JSON Schema specs** (downloaded via `make vendor_specs`, gitignored): `specs/`
- **Competitor clones**: `research/repos/<lang>/<name>/`
- **Research reports**: `research/reports/<lang>/{org}-{repo}.md`
- **Design reasoning**: `DESIGN.md` (repo root)
