# json-schema-rs-benchmark

Automated benchmark harness that measures `json-schema-rs` against competitor JSON Schema
libraries on the same fixtures and marks a per-category winner. This crate is a workspace
member and is **not published** (`publish = false`).

> Running `make benchmark` and putting its report in the PR body is a **hard requirement** for
> every PR that can change performance or generated output. See the repository [AGENTS.md](../AGENTS.md).

## Run it

```sh
make benchmark_smoke    # correctness only, no timing: every cell of our library + CLI probed once (~25 s warm, ~1 min cold)
make benchmark          # quick, every PR that can change performance or output: our library + CLI, main vs the working tree (~3-13 min)
make benchmark_full     # full: every tool, refreshes results.{json,md} (~60 min)
```

Where [admit](https://crates.io/crates/admit) is installed, the two timed modes run under it
with the Makefile's `BENCHMARK_ADMIT_FLAGS` (a long timeout and a memory reservation), so a full
run finishes and a run never starts short of memory. They never use the
[mbx](https://github.com/jdx/mr-boxington) build cache, which the Makefile uses for other targets where it is
installed (`MBX_SHIM=` turns it off).

### Smoke mode (`make benchmark_smoke`)

Checks that every cell still works, without timing anything, so it can run as often as a test
(why: DESIGN.md, *Smoke mode*). It builds the working tree in debug (`target/benchmark-smoke`, no
debug info, kept between runs), builds every fixture's generated types, and probes every cell of
our library and CLI once, as the timed modes do before measuring:
- every in-process cell, through the heap profilers' correctness checks;
- every CLI cell on every fixture, for every valid and invalid instance (stricter than the timed
  modes, which run each fixture's first).

Any failing cell fails the run, listed with its reason. It takes about 25 s when nothing changed
and about a minute from cold.

### Cost

What a quick run (`make benchmark`) costs, by what changed since the last run. Builds are
incremental and kept between runs (`target/` and `target/benchmark-quick/`), and the driver prints
the split at the end (`builds …, measurement …`).

| What changed since the last run | Builds | Measurement | Total |
|---|---|---|---|
| Nothing (a rerun) | seconds | about 3 min | about 3 min |
| The library, codegen or macros (the working tree's side) | about 1 min (library) + 4 min (generated types) | about 3 min | about 8 min |
| Also `main` (the base side) | the same again for the base | about 3 min | about 13 min |

The measurement is about 1.2 min screening the in-process cells (120 cells, three short rounds per
side), about a minute confirming the 20 to 36 cells screening passes on (more when the PR moves
many cells), most of which settle after three of their five rounds,
and under a minute of CLI. Screening is near its floor: per side and round, the 83 fastest cells
take about 0.07 s each, and the rest up to 0.6 s, because criterion takes at least 10 samples and
their calls take milliseconds. The generated-types build is the eight
model shards in parallel (the slowest, the data-warehouse model with constrained newtypes, about
2.5 min) and then the bench and heap profiler, linked in parallel in about 100 s. Each side's
benches build in the same cargo command as its other executables, so their links overlap, and
the model check (`cargo check`, which finds a model that does not compile) runs only when that
build fails: as separate steps they would cost about 1.5 min more per rebuilt side.

### Quick mode (`make benchmark`)

Measures only our library and CLI (`jsonschemars`), on two builds: the base commit (the merge
base of `main` and `HEAD`; set `BENCH_BASE` for another ref) and the working tree, uncommitted
changes included. Both sides are built with the benchmark profile, the base from a `git archive`
of its commit in `target/benchmark-quick/base-src` with the working tree's `Cargo.lock`, and
measured in the same session, interleaved cell by cell: in-process peak heap once per side (it is
exact), then criterion one cell at a time (`BENCH_CELL`), in two stages: **screening** runs each
cell's `BENCH_QUICK_ROUNDS` short rounds (default 3, of 0.02 s warm-up and 0.03 s measurement)
back to back, alternating which side goes first (base, head, head, base, base, head), and
**confirmation** runs each cell whose two sides differ by more than 1.5% there in up to
`BENCH_QUICK_CONFIRM_ROUNDS` full-length rounds (default 5, of 0.1 s warm-up and 0.3 s
measurement), in the same order, stopping a cell after three rounds when they settle it (see
*Early stop* below). Before timing anything, it generates every fixture with each
side's CLI and reports the generated code's size (see *Generated code*, about 2 s for both
sides). Then the CLI tier (hyperfine:
codegen, validate_valid, validate_invalid, and the startup row) in the same number of rounds, each
running every cell's two sides back to back. Both sides' timed executables run from copies at
paths of the same length (`target/benchmark-quick/run/{base,head}/`).

The `compare` binary then prints which cells moved beyond noise as the PR body's *Performance*
section, and writes it to `target/benchmark-quick/report.md`. Each round (one process) of a cell
is summarized by its **lowest sample**; each side by the **median of its rounds' lowest samples**,
with their standard deviation as the spread. A cell moved when the two sides differ by more than
3% of `main`'s value and by more than the sum of both spreads. An in-process cell that screening
passed on is judged on its confirmation rounds only; every other in-process cell stayed within
1.5%, so it is steady. A CLI cell that moved is measured again in `BENCH_CLI_CONFIRM_ROUNDS`
further rounds per side (default 4) and judged on all its rounds: a real change moves every
process, while a false move comes from rounds whose spread happened to be small. A cell that passes its
correctness probe on one side only is listed apart. Nothing committed changes.

Why this design: the machine is shared (other builds, benchmarks, sessions), and three effects
moved cells with no code change, each measured with A/A runs (both sides the same commit):

| Effect | What it did | Countered by |
|---|---|---|
| Drift: speed changes over minutes, load arrives in bursts of seconds | results from another day differ by up to 10% in-process; whole-tier rounds a minute apart disagreed on 44 of 48 in-process cells | interleaving per cell (5 of 48), the lowest sample per round |
| Paths: the executable's path sits on the process's stack; a path compiled into the binary shifts its layout | the same binary from a longer path ran a sub-microsecond cell 5.5% slower in all 8 processes; builds of one commit from two checkouts differed by up to 8% on one cell | equal-length executable paths; no absolute path compiled into the bench (the default fixture directory is read at run time) |
| Per-process layout: each process gets its own memory layout | some sub-microsecond cells run about 4% faster in some processes | the median across rounds, with their spread as the noise; confirmation rounds for every cell that moved |
| Build identity: on macOS a process's peak RSS depends on the executable's identity (its code signature), not only its code | copies of one build differing only in their UUID peaked from 21.6 to 22.4 MiB on many-defs codegen, each copy consistently; two builds of one commit peaked 3.2–3.4% apart in every round of two A/A runs | each CLI round runs its own variant of each side's `jsonschemars` (a copy with its own Mach-O UUID, re-signed; `src/bin/binary_variant.rs`), so the effect lands in the spread. In-process time showed no such effect |

The alternative of whole-tier rounds, pooled medians and unequal paths reported 3 of 174 cells
moved in an A/A run (up to +12%). Two A/A runs of this design reported none: 2 to 4 cells per run
moved after the first two rounds, and their confirmation rounds cleared every one. On A/A
captures with injected changes, the per-round rule caught 88% of cells at +4%, 93% at +5% and
all at +10% (pooled medians: 83%, 90%, 99.5%).

A code change also moves cells it does not reach, through the hot code's layout in the bench
binary. On [#594](https://github.com/goddtriffin/json-schema-rs/issues/594) /
[#606](https://github.com/goddtriffin/json-schema-rs/issues/606), whose `enum` and
`unevaluatedProperties` paths `medium/package-json` and `massive/k8s-deployment` never take,
each half of the change built alone moved those `validate (valid)` cells by -6% to +9%, and
which cells moved changed between builds. Such a cell is noise: the PR body counts only cells
on changed paths (AGENTS.md, *Pull request body*), and building each part alone tells which.

Round length: three rounds of 0.3 s per side are as accurate as two of 1 s and take half
the time. Measured on one day's A/A captures of the same 120 in-process cells, judged after the
first rounds (before confirmation), with injected slowdowns:

| Rounds per side | Warm-up / measurement | In-process time | False moves before confirmation (after) | Caught at +4% / +5% / +10% |
|---|---|---|---|---|
| 2 | 0.3 s / 1 s | 795 s | 8 (0) | 88% / 95% / 100% |
| 2 | 0.1 s / 0.3 s | 271 s | 7 (0) | 88% / 92% / 99% |
| 2 | 0.05 s / 0.15 s | 154 s | 6 (0) | 81% / 92% / 99% |
| **3** | **0.1 s / 0.3 s** | **386 s** | **3 (0)** | **89% / 96% / 99%** |

Two stages (why: DESIGN.md, *Quick mode*), with a 1.5% screening gate. Measured on one evening's
captures of all 120 in-process cells, every scheme replayed on the same rounds: A/A (one binary
against a copy of itself) with injected slowdowns, and A/B (two `main` commits between which 19
cells moved, on five full-length rounds):

| Scheme | In-process time: A/A / A/B | False moves (A/A) | Caught at +4% / +5% / +10% | A/B moves found |
|---|---|---|---|---|
| Every cell 3 full-length rounds, then 2 more for each that moved | 381 s / 416 s | 0 | 77% / 87% / 99% | 18 of 19 |
| Every cell 5 full-length rounds | 624 s / 624 s | 0 | 85% / 92% / 99% | 19 of 19 |
| Screening at 0.01 s per round, 1.5% gate, then 5 full-length rounds | 149 s / 253 s | 0 | 84% / 92% / 99% | 18 of 19 |
| **Screening at 0.03 s per round, 1.5% gate, then 5 full-length rounds** | **181 s / 332 s** | **0** | **82% / 92% / 99%** | **19 of 19** |
| Screening at 0.03 s per round, 2% gate, then 5 full-length rounds | 150 s / 275 s | 0 | 81% / 91% / 99% | 19 of 19 |

Early stop: after a cell's third confirmation round, `compare --settled` decides whether
it needs the other two (`settled_early` in `src/compare.rs`). It does not when the sides are back
within the 1.5% screening gate (steady: below the 3% rule) or moved beyond noise by more than 10%
(moved): either way the report reaches the same verdict on three rounds. Replayed on the same
captures, over five orderings of each cell's rounds:

| Confirmation | False moves (A/A) | Caught at +4% / +5% / +10% | A/B moves found | Confirmation rounds: A/A / A/B |
|---|---|---|---|---|
| Always 5 rounds | 0 | 82% / 92% / 99% | 19 of 19 | 170 / 460 |
| Always 3 rounds | 0.6 | 81% / 92% / 99% | 18.4 of 19 | 102 / 276 |
| **3 rounds, then 2 more unless settled (steady within 1.5%, moved by over 10%)** | **0** | **82% / 92% / 99%** | **19 of 19** | **115 / 330** |
| 3 rounds, then 2 more unless settled (steady within 1%, never stopped as moved) | 0 | 82% / 92% / 99% | 19 of 19 | 127 / 402 |
| 3 rounds, then 2 more unless settled (steady within 1.5%, moved by over 6%) | 0.2 | 82% / 93% / 100% | 19 of 19 | 114 / 324 |

An A/A run (both sides the same commit) settled 14 of its 20 confirmed cells after three rounds,
moved nothing, and measured in 3m06s.

Screening at 0.01 s missed a +5.6% A/B cell in two of four choices of screening rounds; at 0.03 s
with the 1.5% gate it found every A/B cell in three of four. A process costs about 0.07 s beyond
its warm-up and measurement time (`--nresamples 1` saves about 0.015 s of it: `compare` reads only
the raw samples, so criterion's bootstrap is unused). A cell that moved
but runs only code the PR did not touch is still noise; the PR body counts only cells on changed
code paths (see AGENTS.md).

The generated-types cells (see *What it measures*) come from each side's own build of
`isolated/`'s `generated-types` feature: that side's codegen generates the types, which link that
side's library. Each side builds into `target/benchmark-quick/isolated-{base,head}`, and both
build through the same two paths: symbolic links (`isolated-src`, `isolated-target`) pointed at
the side's root and target directory before its build, with every source and target path
remapped (`--remap-path-prefix`). `isolated/` is its own workspace and reaches the library through
path dependencies outside it, which cargo compiles under their absolute paths and hashes into
every symbol of the library and its dependents (`-C metadata`). Built from each side's own path,
the two benches of an A/A run had different symbols and 2.86 MB of their code laid out
differently, and three generated-types cells moved 3.5–5.8%. Through the links the A/A
benches are byte-identical.
Reverse codegen is not measured in quick mode: its models take minutes to build per side.

The first quick run builds the base side's dependencies from scratch into
`target/benchmark-quick/base-target`; later runs only rebuild what changed. When the base moves
(to any commit, older or newer), its tree is extracted again with every file stamped with the time
of extraction, so cargo rebuilds the base's crates: with the commit's own time, a base moved to an
older commit would look built already and the run would measure the other base.

### Reverse codegen mode (`make benchmark_reverse BASE=<commit>`)

Compares the working tree with `BASE` (default `HEAD`, a control that should show no change) on what
quick mode does not time in detail: schema generation for the reverse codegen page's examples and the
stress models, in three dialects, and the derive's expansion time. `BASE` must have
`scripts/reverse_ab.sh`. The script's header documents the method and its knobs.

`cargo bench -p json-schema-rs-benchmark --no-default-features --features from-rust --bench from_rust`
times the source path (`rust_to_json_schema`) on the same examples.

### Full mode (`make benchmark_full`)

The external tools must be installed first, or the run aborts up front with install hints (a
partial run would silently omit a competitor and misrepresent the comparison):

```sh
cargo install hyperfine                # CLI-tier timing
brew install node uv                   # runtimes for the non-Rust competitors
```

The competitors need no manual install. The driver installs the Rust competitor CLIs
(`jsonschema-cli`, `cargo-typify`) at the release the benchmark links, into
`target/benchmark-tools/` (see *Build profile*), and the non-Rust competitors from the committed
lock files, `npm ci` in `competitors/node/` and `uv sync --frozen` in `competitors/python/` (uv also
fetches the Python pinned in `.python-version`), into git-ignored directories.

Competitors must also be their newest stable release: the run aborts with the upgrade command
when a linked crate (`jsonschema`, `typify`, `boon`, `valico`, `jsonschema-valid`, `schemafy_lib`,
`jsonschema_code_generator` in `Cargo.lock`; `corvus-json-schema`, `jsonschema` and `schemars` in
`isolated/Cargo.lock`) is behind crates.io, or when an npm (`@sourcemeta/jsonschema`, `ajv`,
`ajv-draft-04`, `quicktype`, `json-schema-to-typescript`, `zod`, `ts-json-schema-generator`,
`@types/node`) or PyPI
(`jsonschema`, `fastjsonschema`, `datamodel-code-generator`, `pydantic`) competitor's pin is behind
the registry. Both lock files are first brought in line with the committed manifests
(`cargo update --workspace`, which only re-resolves what a manifest no longer allows), so a
worktree's uncommitted `isolated/Cargo.lock` never reports a crate the manifest already bumped.
A crate's version is the one the benchmark crate itself links; a competitor's own
dependency may lock an older copy (typify's `typespace` links an older `jsonschema`), which is not
checked. For a crate, bump the version in its workspace's `Cargo.toml` and run
`cargo update -p <crate>` (with `--manifest-path isolated/Cargo.toml` for the isolated crates); the
driver installs the matching CLI on the next run. For npm, `npm install --save-exact <package>@<version>` in
`competitors/node/`; for PyPI, `uv add <package>==<version>` in `competitors/python/` (keeping
its extras, such as `'datamodel-code-generator[http]==<version>'`).

Our own `jsonschemars` CLI, the `boon` wrapper, the `reverse_schema` wrapper and every in-process
competitor (linked crates) are built by the driver.

### Build profile

Every Rust tool, ours and every competitor's alike, is built with one profile, `benchmark` in
[`profile.toml`](profile.toml): `codegen-units = 1` and `lto = "thin"` on top of `release`, and
the functions it compiles aligned to 64 bytes (`-Cllvm-args=-align-all-functions=6`, set as
`build.rustflags` there because stable cargo has no per-profile rustflags; a `RUSTFLAGS` environment
variable would replace it). Functions std ships precompiled and does not instantiate in the build (its
non-generic ones) keep their default alignment. Release builds and the published crates are untouched. The
driver passes that file to every cargo command it runs (`--config profile.toml --profile
benchmark`): the workspace builds and benches, both isolated builds, and the `cargo install` of
each competitor CLI. Binaries land in `target/benchmark/`. The profile is recorded in the results
(the `rustc` row of the Tools table).

Why: with Cargo's default 16 codegen units, which unit a hot function lands in, and therefore what
gets inlined into it, shifts when unrelated code is added to a crate. Adding a module the benchmark
never calls moved in-process validation by up to 12%, a "regression" no code path caused. With one
codegen unit and thin LTO the same comparison moves no cell beyond noise; without LTO or with fat
LTO a few cells still moved 3-5%. Thin LTO is also the fastest of the three for every tool.

Function alignment: a change also moves the addresses of hot functions it never touches, and with
them which cache lines and fetch blocks their code straddles. On
[#731](https://github.com/goddtriffin/json-schema-rs/pull/731) the `generated/deep-nesting`
validate cells ran 7.5-15.6% slower although their hot functions compiled to identical machine
code at new addresses; with 64-byte alignment on both sides the PR was 2-3% faster.
On [#742](https://github.com/goddtriffin/json-schema-rs/pull/742) against its parent, without
alignment `make benchmark` reported `small/config` and `massive/k8s-deployment` validate (valid)
27-29% slower, `large/api-catalog` 14% and `medium/user-profile` 12%, on paths the change speeds up
or never reaches. With alignment, the same comparison moved no sub-microsecond cell more than 6.3%,
and 17 cells moved instead of 23. Alignment costs nothing measurable at run time; it grows the code:
`jsonschemars` (same profile, with and without the flag) has 6.24 MB of code instead of 6.13 MB
(+108 KB, +1.8%), a 7.36 MB binary instead of 7.25 MB (+1.5%).

The timings are therefore layout-pinned: they measure code at 64-byte alignment, not at the compiler's
default that a user's build gets. A cell can differ from a default build by as much as the layout shifts
above.

`results.md` and `results.json` were last refreshed before this alignment was added; they stay from the
unaligned profile until the next `make benchmark_full`.

Outputs, committed for PR review:

- `results.json` — raw measurements (median, stddev, min, max, samples), compatibility matrix,
  tool versions.
- `results.md` — methodology, category winners, one table per tier/operation/metric, and the
  compatibility matrix.

## What it measures

Two tiers, on shared fixtures (committed small / medium / large / massive, plus large synthetic
fixtures generated deterministically into `target/benchmark-fixtures/` on every run):

| Tier | How | Tools | Time | Memory |
|---|---|---|---|---|
| In-process | every tool linked as a library, called on in-memory inputs | validators: json-schema-rs, [jsonschema] (runtime, and its compile-time macro as `jsonschema-macros`), [boon], [valico], [jsonschema-valid], [corvus-json-schema]; codegens: json-schema-rs, [typify], [schemafy], [jsonschema_code_generator]; reverse codegen: json-schema-rs, [schemars]; generated types: json-schema-rs | [criterion] median ± stddev | peak heap per operation (counting allocator) |
| CLI | every tool's binary end to end, startup included | Rust: `jsonschemars`, `jsonschema-cli`, `boon_validate`, `cargo-typify`, `reverse_schema` (json-schema-rs and schemars); non-Rust: [Blaze], [ajv], [python-jsonschema], [fastjsonschema], [quicktype], [datamodel-code-generator], [json-schema-to-typescript], [pydantic], [zod], [ts-json-schema-generator] | [hyperfine] median ± stddev | peak RSS |

Operations: `codegen` (schema → source; Rust for every tool but datamodel-code-generator, which
emits pydantic, and json-schema-to-typescript, which emits TypeScript), `schema_compile`
(in-process only; not for `jsonschema-macros`, whose schemas compile when the benchmark is built),
`validate_valid`, `validate_invalid`, `reverse_codegen` (language-native models → JSON Schema:
`#[derive(ToJsonSchema)]`'s `T::json_schema()`, schemars' `schema_for!`, pydantic's
`model_json_schema()`, zod v4's `z.toJSONSchema`, ts-json-schema-generator's CLI, which runs from
`competitors/node`, so its timing includes resolving `@types/node`), and the
generated-types operations (ours only, in-process): the fixture's instance deserialized into the
types our codegen generates for its schema, `deserialize_valid` (plain `serde_json::from_str` of
the root type), `try_from_valid` and `try_from_invalid` (the root type's
`TryFrom<serde_json::Value>`, which validates the whole instance; the instance's clone is made
outside the timing), each also `*_no_newtypes` on types generated with
`constrained_newtypes(false)`. Lower is better everywhere.

`reverse_codegen` and the generated-types operations need a model per fixture, so the models are
generated from the fixture's schema at bench time, deterministically, and are never timed or
committed: our codegen emits the Rust types, one copy per tool carrying that tool's derive, plus
a copy without constrained newtypes (compiled into `isolated/`; a model that does not compile is
excluded from the build and recorded as that tool's compat failure), datamodel-code-generator emits
the pydantic models (`--class-name Root`), and quicktype emits the zod schemas
(`--lang typescript-zod`) and the TypeScript types for ts-json-schema-generator
(`--lang typescript --just-types --explicit-unions`, so a root union gets a name), registering the
fixture's resources with `-S` (datamodel-code-generator reads them as for its codegen, below). A
generator that fails, or emits models without the root type (quicktype names no root that is only
a map, such as the startup schema, and emits no root zod schema for a root union) or TypeScript that does not
type-check, is a compat failure for that tool and fixture. Before a cell is timed its emitted
schema must be accepted by our validator and accept every valid instance of the fixture, so a
fast-but-wrong schema is never timed. A generated-types cell is measured only when the types accept
the valid instance and (`try_from_invalid`) reject the invalid one.
The CLI tier times one process per run: `reverse_schema`
(our thin bin with every fixture's Rust models compiled in; `reverse_schema <jsonschemars|schemars>
<fixture>`), and the thin wrappers `competitors/python/pydantic_schema.py` and
`competitors/node/zod_schema.mjs` (pydantic and zod have no command line), each with the library's
default options.

`corvus-json-schema` and `jsonschema-macros` are built in [`isolated/`](isolated/Cargo.toml), a crate
outside the workspace, one build each: corvus turns on serde_json's `preserve_order`, which would
otherwise reach our library and every other tool, and the compile-time validators are generated
from the fixture set, which only exists once the driver has generated it. Both builds append to the
same raw captures as the main crate, so the report shows every tool side by side.

Non-Rust tools are CLI-tier only: in-process numbers across languages are not comparable. Node
and Python start slowly, so every CLI table opens with a *startup* row (each tool on a trivial
draft-07 object schema with one optional string property) that shows each tool's fixed per-process cost and never
counts toward a winner. The report's Tools table lists every tool's version and language/runtime.
ajv, python-jsonschema, fastjsonschema, pydantic and zod have no usable CLI, so thin wrappers in
`competitors/` call them the way `boon_validate` calls boon (DESIGN.md, *Fair comparison*, has
the options they set).

### Generated code

How much Rust our codegen generates for each fixture, next to the schema it came from.
Generated size drives the user's compile time and binary size. It is deterministic (the same
schema and codegen give the same output), so there is no noise to filter, and every change counts.

The driver generates each fixture with `jsonschemars generate rust` twice: with default settings
and with `--cgs-constrained-newtypes false`. The `code_size` binary then measures every generated
`.rs` file (`src/code_size.rs`):

- lines and bytes;
- types, by kind: structs, newtypes (tuple structs: the constrained newtypes), enums and aliases;
- lines and bytes by category:
  - **type definitions**: `pub struct`, `pub enum` and `pub type` items, with their fields and
    variants;
  - **serde impls**: `impl Serialize` / `impl Deserialize`, `deserialize_untagged!`,
    `deserialize_validated!` and serde helper functions;
  - **validation impls**: `impl TryFrom<serde_json::Value>`, `self_validating_types!` and
    `constrained_newtypes!`;
  - **inherent impls**: `impl Type { … }`, holding default accessors;
  - **embedded schema**: the `TYPE_VALIDATORS` static that self-validation reads;
  - **docs** and **attributes**: doc comments and `#[…]` lines, wherever they appear;
  - **other**: `use` and `mod` lines, blank lines, and any other item;
- the schema's size, including its resources: lines pretty-printed (so formatting does not count)
  and bytes as stored. The reports give generated size as a multiple of these.

A doc comment or attribute line is classified by its own syntax. Every other line takes the
category of the top-level item it belongs to: a line starting in column 0 opens an item, and
indented lines and closing brackets continue it.

The quick mode generates each fixture with both sides' CLIs and measures both with the working
tree's `code_size`, so a change to this classification never shows up as a change in generated
size. Its report gives the totals over every fixture (default settings) and lists every metric
that changed. The full mode commits each fixture's numbers in `results.{json,md}` (*Generated
code*), so the trend is visible in the history.

## Rules baked into the harness

- A cell is measured only when the tool is **correct** on it (codegen succeeds, schema compiles,
  valid accepted, invalid rejected); anything else is a compatibility failure with a reason.
- A tool is attempted only on the operations it declares. A cell whose operation the tool does not
  declare is **not applicable**: never attempted, `N/A` in the compatibility matrix, and left out
  of its totals.
- The run is **hermetic**. A fixture may vendor the documents its schema references under
  `resources/` (each with an absolute root `$id`); every tool gets them registered under that
  `$id` the way it accepts extra documents (in-process: our `$ref` registry / an in-memory
  retriever for codegen, a `jsonschema` registry, boon's `add_resource`; CLI: extra
  `jsonschemars generate` inputs, `jsonschemars validate -r`, `boon_validate -r`, Blaze's
  `--resolve`, the ajv and Python validator wrappers' `-r`, quicktype's `-S` for its codegen and
  model generation). datamodel-code-generator takes no extra documents, but with its `[http]`
  extra its `--http-local-ref-path <dir>` reads each http(s) `$ref` from `<dir>/<host>/<path>`
  instead of the network, so the driver first copies every resource there under its `$id`
  (`competitors/python/http_ref_mirror.py`, untimed), for its codegen and pydantic's model
  generation; a resource whose `$id` is not an http(s) URL it can map is left out, so only a
  `$ref` to it fails that cell. A tool that cannot take extra documents (typify, schemafy,
  jsonschema_code_generator, jsonschema-valid, `jsonschema-cli`,
  json-schema-to-typescript) fails that cell with "cannot load the fixture's resource
  documents". A fixture with a `$ref` to any document it does not vendor
  (checked across the schema and its resources) is not measured at all. In-process, our codegen
  reaches the resources through a retriever, so only the schema gets root types (as in every
  validator's registry); our CLI has no such option, so it takes them as extra inputs and also
  writes each resource's own types.
- A tool **wins** a cell only when at least two tools were measured and its lead beats both 3%
  and the sum of the two standard deviations; ties and single-tool cells are never bolded. `†`
  flags a measurement whose stddev exceeds 10% of its median.
- If **our** library fails a valid schema, that is filed as a GitHub issue (we aim to support
  100% of valid JSON Schema).

See [DESIGN.md](../DESIGN.md#benchmark-harness) for the full methodology.

## Considered, not benchmarked

- [facet-jsonschema] 0.46 (reverse codegen through `#[derive(Facet)]` reflection) implements too
  little of the spec for a fair comparison: it panics with `todo!()` on every enum and map and
  `unimplemented!()` on every `Option`, and recurses without a limit.

## Env knobs

Defaults are given as full mode / quick mode.

| Variable | Default | Effect |
|---|---|---|
| `BENCH_CRITERION_ARGS` | `--warm-up-time 0.5 --measurement-time 2 --sample-size 20` / `--warm-up-time 0.1 --measurement-time 0.3 --sample-size 20 --noplot --nresamples 1` | criterion arguments (per cell; in quick mode per confirmation round) |
| `BENCH_QUICK_SCREEN_ARGS` | — / `--warm-up-time 0.02 --measurement-time 0.03 --sample-size 10 --noplot --nresamples 1` | quick mode: criterion arguments per screening round |
| `BENCH_SKIP_CRITERION=1` | unset (full mode only) | skip in-process timing |
| `BENCH_CLI_WARMUP` | `3` / `2` | hyperfine warmup runs per CLI cell (and round) |
| `BENCH_CLI_RUNS` | `15` / `10` | hyperfine timed runs per CLI cell (and round) |
| `BENCH_BASE` | — / `main` | quick mode: the ref whose merge base with `HEAD` is the base side |
| `BENCH_QUICK_ROUNDS` | — / `3` | quick mode: screening rounds per side of every in-process cell, and rounds per side of every CLI cell |
| `BENCH_QUICK_CONFIRM_ROUNDS` | — / `5` | quick mode: confirmation rounds per side of each in-process cell screening passed on |
| `BENCH_CLI_CONFIRM_ROUNDS` | — / `4` | quick mode: further rounds per side of each CLI cell that moved (`0` skips) |
| `BENCH_TOOLS` | unset | comma-separated tool ids the in-process harness measures (quick mode sets `jsonschemars`) |
| `BENCH_CELL` | unset | one in-process cell the criterion bench checks and times, `<operation>/<fixture id>` (quick mode sets it per cell) |

## Layout

```
json_schema_rs_benchmark/
  src/lib.rs               # results model, statistics, winner rule, report rendering
  src/harness.rs           # the Adapter trait, correctness check, heap profiler, criterion runner
  src/adapters.rs          # every tool this crate links, behind the Adapter trait (in-process tier)
  src/fixtures.rs          # fixture discovery shared by both tiers
  src/bin/aggregate.rs     # raw captures -> results.{json,md}
  src/bin/heap_profile.rs  # per-operation peak heap + in-process compatibility
  src/bin/compare.rs       # quick mode: main vs the working tree, cells moved beyond noise
  src/code_size.rs         # generated code size: line classifier, metrics, reports
  src/bin/code_size.rs     # generated code -> code_size.tsv
  src/bin/binary_variant.rs # an executable copy with its own Mach-O UUID (quick mode's CLI rounds)
  src/bin/gen_fixtures.rs  # deterministic large synthetic fixtures
  src/bin/list_fixtures.rs # fixture list for the CLI tier
  src/bin/boon_validate.rs # thin boon CLI wrapper (boon-cli cannot register documents by $id)
  src/bin/model_build_failures.rs # cargo JSON messages -> models to exclude
  benches/cross_tool.rs    # criterion timing of every tool
  isolated/                # corvus-json-schema, jsonschema-macros and the models (reverse_codegen,
                           #   generated types), built apart (own workspace, one build per feature;
                           #   the two model features build together); build.rs generates one
                           #   compile-time validator per fixture; models/ holds the model
                           #   generator (gen/) and the 8 shard crates the models are spread over,
                           #   so they compile in parallel; src/bin/reverse_schema.rs is the
                           #   reverse_codegen CLI-tier wrapper
  scripts/run_benchmark.sh # full-mode driver (`make benchmark_full`)
  scripts/quick_benchmark.sh # quick-mode driver (`make benchmark`)
  scripts/tools.sh         # CLI-tier tool definitions
  competitors/node/        # pinned npm competitors (package.json + lock) + ajv_validate.mjs,
                           #   zod_schema.mjs; reverse-models/ (git-ignored) holds generated models
  competitors/python/      # pinned PyPI competitors (pyproject.toml + uv.lock) + validation wrappers,
                           #   pydantic_schema.py; reverse-models/ (git-ignored) holds generated models
  fixtures/<size>/<name>/  # schema.json, instances/{valid,invalid}/*.json, optional resources/*.json
  fixtures/manifest.json   # provenance and license of every committed schema, instance and resource
  results.json, results.md # committed aggregated results
```

[typify]: https://github.com/oxidecomputer/typify
[valico]: https://github.com/s-panferov/valico
[jsonschema-valid]: https://github.com/mdboom/jsonschema-valid
[corvus-json-schema]: https://github.com/corvus-dotnet/Corvus.JsonSchema
[schemafy]: https://github.com/Marwes/schemafy
[jsonschema_code_generator]: https://github.com/tim-hellhake/jsonschema_code_generator
[jsonschema]: https://github.com/Stranger6667/jsonschema
[boon]: https://github.com/santhosh-tekuri/boon
[criterion]: https://github.com/bheisler/criterion.rs
[hyperfine]: https://github.com/sharkdp/hyperfine
[Blaze]: https://github.com/sourcemeta/blaze
[ajv]: https://github.com/ajv-validator/ajv
[python-jsonschema]: https://github.com/python-jsonschema/jsonschema
[fastjsonschema]: https://github.com/horejsek/python-fastjsonschema
[quicktype]: https://github.com/glideapps/quicktype
[datamodel-code-generator]: https://github.com/koxudaxi/datamodel-code-generator
[json-schema-to-typescript]: https://github.com/bcherny/json-schema-to-typescript
[schemars]: https://github.com/GREsau/schemars
[facet-jsonschema]: https://github.com/facet-rs/facet
[pydantic]: https://github.com/pydantic/pydantic
[zod]: https://github.com/colinhacks/zod
[ts-json-schema-generator]: https://github.com/vega/ts-json-schema-generator
