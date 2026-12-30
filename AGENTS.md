# AGENTS.md — json-schema-rs

Rules for agents and contributors. They are **hard requirements**, not suggestions.
Consumers start at [README.md](README.md), with [COMPARE.md](COMPARE.md) for the
alternatives; the reasons behind the design are in [DESIGN.md](DESIGN.md).

## Priorities, in order

The backlog is the open GitHub issues and their labels; the
[`/next-issue` command](.claude/commands/next-issue.md) says how to pick one and lists the labels.
These priorities decide every trade-off.

1. **Spec adherence and correctness.** Behaviour matches the JSON Schema specification for
   every draft we support. Nothing outranks it.
2. **Performance: speed, then memory, then generated code size.** Measured with
   `make benchmark`. When speed and memory conflict, choose speed: a much faster design is
   worth somewhat more memory.
   When the valid and invalid paths conflict, the **valid instance** wins: most real input is
   valid, and reporting errors legitimately costs more. "Valid" is the instance's final
   verdict, not a keyword's: the branches `anyOf`, `oneOf`, `if`, `not` and `contains` reject
   while validating a valid instance are on the fast path too. An invalid instance may cost
   more, but only by a bounded factor (no super-linear blow-up, no re-evaluating subtrees
   over and over), since invalid input is often untrusted; and `is_valid` keeps its early exit
   cheap.
3. **The user-facing API.** Sane defaults and the behaviour users would most expect (library,
   CLI, generated code). Keep the spec-faithful default; offer a setting where users
   reasonably differ. One deliberate exception, chosen by the maintainer: codegen maps
   `format: "uuid"` to `Uuid` by default even where 2019-09 / 2020-12 only annotate formats
   (`FormatTypes::Typed`; `FollowDialect` is the spec-exact setting; see DESIGN.md, *format*).

**Tests adapt to the library, never the reverse.** Never shape the API, defaults or output to
make testing easier, deterministic or idempotent. When the best behaviour is hard to test, the
tests do the work (pin a setting, sort, compare as sets).

Backwards compatibility is **not** a priority and **never** a justification (requirement 4).

## Hard requirements for every code change

1. **Invoke the `contribution-guide` skill before writing or changing any code.** It defines
   the implementation workflow, testing standards and repository conventions.

2. **Read the relevant parts of [DESIGN.md](DESIGN.md) before implementing**, and record the
   decisions your change makes there (see *Documentation*).

3. **Run only the harnesses the PR needs, once, at the end.** Skip every step that is not
   relevant to the PR: a fast inner loop matters.
   - Correctness comes first. Only after `make lint test` passes and the change is done, run
     the harnesses below as the last step before opening (or updating) the PR. Each takes
     minutes: never run them mid-work or repeatedly. A PR that skips one says so in one line
     under its PR body section, with the reason (`n/a: no library change`).
   - **`make benchmark`**: run it on **every PR that can change performance or generated
     output**: the library, the CLI or the macros (`json_schema_rs/`, `json_schema_rs_macro/`,
     outside their tests), what they generate, their dependencies or features, or the
     benchmark harness. It measures our library and CLI from `main` and from the working tree
     side by side in the same session, so run-to-run drift cancels out, and prints the PR
     body's *Performance* section. It changes no committed file. It is the **guiding star** for performance (see
     [json_schema_rs_benchmark/README.md](json_schema_rs_benchmark/README.md)).
     `make benchmark_smoke` checks every cell without timing, safe to run mid-work whenever a
     change could break a cell.
   - **`make test_codegen_linear`**: run it on PRs that change how codegen scales with a
     wide keyword (`enum`, `oneOf`, `allOf`) or with many types wanting one name. It times
     generation at n and 16n in a release build, one test at a time, and fails above 50x (16x
     when linear, 256x when quadratic). Timing tests are noisy in debug or in parallel, so
     they are `#[ignore]`d and stay out of `make test` and CI.
   - **`make harvest`**: run it on PRs that change codegen, schema parsing or `$ref`
     resolution. It generates Rust from every test schema of the competitors' code generators
     (cloned at the commits in `research/harvest-pins.txt`) and fails on an unexpected failure
     or pass against `json_schema_rs/tests/harvest.json`, whose `xfail` entries give their reason
     and errors. It needs the clones, so it stays out of `make test` and CI. `make harvest_update`
     moves the pins to the latest upstream commits.
   - **`make differential`**: run it when the PR has **even the slightest chance of changing
     correctness** in what it measures: validator verdicts or errors, schema parsing, drafts
     and dialects, `$ref` resolution and the registry, regex, formats, numbers, the
     differential harness itself, or a dependency any of these use. When there is no such
     chance (codegen-only output, lint attributes, docs, tests, CI), skip it. It measures how
     much of the official JSON Schema Test Suite we pass next to other implementations (see
     [json_schema_rs_differential/README.md](json_schema_rs_differential/README.md)); when it
     runs, commit its refreshed `json_schema_rs_differential/results.{json,md}` so review sees
     the change in the diff. It needs [uv](https://docs.astral.sh/uv/) (it runs the latest
     Bowtie through `uvx`) and Docker; `make docker-clean` removes its images afterwards. The
     repository tracks the latest Bowtie and test suite: when either changes how it works,
     adapt our readers and bump the suite (DESIGN.md, *Official JSON Schema Test Suite*),
     never pin an old release.
   - **`make test_reverse_equivalence`**: run it on PRs that change the derive, its reader
     (`json_schema_rs_reverse_core/`), `derive_support` or `from_rust`. It builds every derived
     root of the macro crate's tests from source text too, and fails on any difference.
   - **`make benchmark_reverse BASE=<commit>`**: run it on the same PRs when speed could change:
     schema generation and derive expansion time, against that commit.
   - **`make benchmark_full`**: every tool, ours and the competitors', and it refreshes the
     committed `json_schema_rs_benchmark/results.{json,md}`. It takes about an hour: run it
     only right before a release or when the maintainer asks.
   - **A PR is not complete until the harnesses it needs have run** and the PR body carries
     the quick benchmark's report when it ran.

4. **No backwards compatibility before 1.0.** The crate is pre-1.0 (`0.x`): there are no
   users to keep working, so every change makes the API, behaviour and docs what they should
   be, directly. Rename, reshape or remove anything; never keep an old name, alias,
   re-export, redundant accessor, `#[deprecated]` shim, forwarding wrapper, old convention or
   "kept for compatibility" path because it existed before, and never ask whether to keep
   the old behaviour. Backwards compatibility is never a reason for any decision, in code,
   docs, issues or PRs: make the best thing possible. When you notice such a leftover outside
   your change, file a labelled issue for it. This is about *our own* earlier API; what a JSON
   Schema draft requires for schema authors (draft-04 `id`, `dependencies` in 2020-12,
   `definitions`) is spec behaviour and stays.

## Documentation

The code is the source of truth for **what** the library does. Docs and comments hold only
what the code cannot show, so nothing has to be kept in sync with it.

### Where knowledge goes

Every piece of knowledge has one home.

- **Something to do** (a bug, a finding, a measured opportunity, a follow-up that cannot land
  in the current PR) → a **GitHub issue**, with its evidence and numbers.
- **Why something is the way it is** (a decision, a rejected alternative, a trade-off, a spec
  divergence) → **DESIGN.md**, written in the PR that decides it.
- **How to work** (process, rules, checklists) → AGENTS.md and the skills. They hold only
  advice that stays true, never findings, backlogs, or numbers (numbers live in the README, COMPARE.md and results files).

### Each file's job

| File | Job | Goes in | Stays out |
|---|---|---|---|
| `README.md` | Landing page for consumers; it may describe what the code does, since consumers read it instead of the code | What the library does, install, features, short usage examples, compliance and performance numbers with their source, MSRV, license | Design reasoning, contributor process |
| `COMPARE.md` | How json-schema-rs compares with each other Rust JSON Schema library | Per library: what it does that we don't and the reverse, compliance, speed and memory from the committed results, when to pick it | Design reasoning, numbers not in a committed results file, unstable competitor figures |
| `DESIGN.md` | Why the code is the way it is | Decisions and their reasons, rejected alternatives, trade-offs, spec quirks and divergences (each linked to its spec section), constraints the code cannot show | Field lists, function walkthroughs, file maps, test matrices, settings tables that rustdoc already has |
| `AGENTS.md` | Rules for agents and contributors | Priorities, hard requirements, process, these documentation rules | Findings, numbers, backlogs, design reasoning |
| Skills and commands (`.claude/skills/*/SKILL.md`, `.claude/commands/*.md`) | The workflow for one kind of task | Steps, where to look, checklists | Copies of AGENTS.md rules (link them), findings, numbers |
| Harness READMEs (`json_schema_rs_benchmark/`, `json_schema_rs_differential/`) | How to run a harness and read its output | Setup, prerequisites, methodology | Results (they are in its `results.md`) |
| `json_schema_rs_website/README.md` | How to build and run jsonschemars.com locally | Prerequisites, make targets, layout, which environment variables it reads | Design reasoning (DESIGN.md), deploy settings, hostnames, secrets (the repo is public; deploys live in the infra repo) |
| Generated files (`results.{json,md}` of each harness) | A harness's output | Whatever the harness writes, under a header naming the command that generates it | Hand edits |
| Research (`research/**`) | What competitors do | Findings about other libraries, with their code locations; scripts that fetch and analyse them | Our own design (DESIGN.md) |
| `specs/README.md`, `.github/ISSUE_TEMPLATE/*` | How to fetch the specs; what an issue report needs | Setup steps; the fields a reporter fills in | Spec text, rules that belong in AGENTS.md |
| Code comments | What the code cannot say at that spot | Why, spec links, invariants, safety, non-obvious performance reasons; a known failure's `// --- #N: ... ---` group comment | Restating the code, history |
| Rustdoc | How a consumer uses a public item | Behaviour, errors, examples | Implementation details |
| PR bodies | What this PR changes and its measured effect | Summary, Decisions, spec parity, performance (see *Pull request body*) | Lasting rules or reasons: those go in AGENTS.md or DESIGN.md |
| Issues | Work to do, and the story | Bugs, findings with evidence, plans, discussion, history | — |

### Document or not

For DESIGN.md, comments and the other contributor docs: can a reader learn it from the code?
Then don't write it down.

- **Document** what the code cannot show: why, trade-offs, spec references and divergences,
  non-obvious constraints, setup.
- **Don't document** history ("fixed in #N", "was X"): it lives in issues and PRs. Nor plans
  and future work.

### Rules

- Succinct and simple, yet insightful and actionable.
- One home per fact: link to it, never copy it.
- Link spec sections instead of pasting spec text (a short quote is fine).
- Durable wording: describe what is, never "first pass", "not yet", "now", "in this release".
- Numbers are today's, with their source. Compliance and benchmark numbers are current and name
  the committed result and the command that produces it (`make differential`,
  `make benchmark_full`). Quote a competitor's results only if they are stable across runs.
- Generated files say which command generates them and are never edited by hand; rerun it.

### Upkeep

Every PR updates the docs its change affects, per these rules, in the same PR, and ticks the
PR template's docs checkbox. Reviewers check it.

## Code standards

Testing and code conventions live in the `contribution-guide` skill. These hold everywhere:

- Run `make lint test` before completing any change.
- Use `#[expect(...)]`, never `#[allow(...)]` (the workspace forbids `allow_attributes`).
- No *unbounded* recursion. Graph algorithms and tree walks (reference crawling, cycle
  detection, dedup, emission order, `Drop`, rendering) use an explicit stack or queue so deep
  inputs cannot overflow. The exceptions recurse with a depth limit that returns a typed error
  before the native stack can overflow: the validator's evaluator and the schema model's serde
  `Deserialize` (see DESIGN.md).
- Accept anything the spec allows. Restrict only for a concrete technical reason, stated precisely.
- No artificial limits on the schemas or instances we accept (pattern or string length, node counts,
  `$ref` hops, step budgets). Guards against a crash or exhausted memory are fine; add any other
  limit only when a user reports a real problem.
- Never reject a schema for being recursive. An in-place reference loop is an error only when an
  instance reaches it.

## Version control

Every change goes through a pull request that a human reviews and merges.

1. **Work on a feature branch**, never on `main` (e.g. `feat/<topic>`, `fix/<topic>`).
2. **Review your own changes before opening the PR.** Read the full diff, run `make lint test`,
   and fix what you find. Once it is correct, run the harnesses the PR needs as the final
   step (requirement 3). Only open a PR that is ready for a human to review.
3. **Commit, push, and open the PR** once it is ready. Link the issue it closes (`closes #N`).
   Write the body from the [PR template](.github/PULL_REQUEST_TEMPLATE/pull_request_template.md);
   see *Pull request body* below.
4. **Never merge a PR**, and never push to `main`. Wait for a human reviewer to approve and merge.
5. **After the PR is merged:** switch to `main`, pull, delete the local feature branch (and the
   remote one if GitHub did not), and close any related issues that did not close automatically.

## Dependencies

- **Declared once, at the workspace level.** Every dependency of every crate is in the root
  `Cargo.toml`'s `[workspace.dependencies]` (and, for the isolated benchmark workspace, in
  `json_schema_rs_benchmark/isolated/Cargo.toml`'s), with a full `M.m.p` requirement. Members
  inherit it (`name.workspace = true`) and add only their own `features` and `optional`; a
  member never names a version or path itself. This workspace's own crates are required at the
  exact version (`"=x.y.z"`; DESIGN.md, *Crates*), and `make release` bumps them with the workspace
  version.
- **Latest releases.** Add and upgrade dependencies at their latest stable release. Keep an older
  one only when another dependency's API requires it, and say why in a comment on its line.
- **Our crates only.** Upgrades never touch the vendored competitor clones under `research/repos`.
- **Toolchain bumps re-check generated code against the strictest lints.** Every new Rust,
  clippy and rustdoc release adds lints, and generated code must stay clean under the strictest
  set a consumer turns on (DESIGN.md, *Lint-clean output*). A PR that bumps `rust-version` or the
  toolchain runs `make test`, whose generated-code workspace test lints every scenario with that
  set and rustdoc's `-D warnings`, and fixes the codegen for any new finding (never by adding a
  lint attribute to the output). It also reads the release's new lints: a new clippy group lint
  is covered automatically, but a new restriction lint or rustdoc lint a strict consumer would
  enable goes into `STRICT_LINTS` in `json_schema_rs/tests/integration.rs` (or the doc step), and
  a new kind of output the scenarios do not exercise gets a scenario.

## Clean up after yourself

Never leave anything running or lying around that you are not actively using. The machine is
shared with other sessions, and whatever you leave behind costs them CPU, memory, disk and
benchmark accuracy.

- **Background processes:** stop every background shell, monitor, server, benchmark or smoke
  test as soon as you no longer need its result, and check that nothing of yours is still
  running before ending a turn. Never write wait or poll loops: run the job in the foreground,
  or in the background and wait on its own exit.
- **Files:** delete scratch files, copied binaries, temporary crates and their target directories
  once you are done with them. Run `cargo clean` after build-heavy work when the disk is tight.
- **Git:** once a PR is merged, clean up its branch (see *Version control*, step 5) and any
  worktree you created for it.

## Pull request body

Succinct, at-a-glance, actionable: what changed and why, then these two sections, both
measured against `main`. Highlight what matters most and give counts for the rest in the
visible text; full detail goes only in collapsed `<details>` blocks (the Performance tables),
and nothing the PR did not cause appears at all.

- **JSON Schema spec parity:** official-suite tests that failed on `main` and pass with this PR (and
  any that regressed). Sources: entries removed from (or added to)
  `json_schema_rs/tests/suite_xfail.json` (and `suite_xfail_arbitrary_precision.json` for the
  `arbitrary-precision` build), and the compliance/coverage change per draft in
  `json_schema_rs_differential/results.md`. Name the most relevant groups (keyword and
  draft) with counts. If nothing changed, write `n/a`.
- **Performance:** our library's time and memory (peak heap / peak RSS) versus `main`, from
  `make benchmark`'s report (`target/benchmark-quick/report.md`), which measures both in the
  same session. A cell counts only if it moved beyond noise (the report's rule: the median of
  each side's per-round minimums differs by more than 3% and more than the two sides' spreads)
  **and** sits on a code path the PR changed; a cell that moved but runs only code the PR did
  not touch is noise and is left out. When the PR also ran `make benchmark_full`, say how
  category winners changed. Write a short visible summary (the biggest few with before →
  after, the count of cells that moved, any change in category winners, and why things
  moved), then two tables, **Memory** and **Time**, each collapsed by default in its own
  `<details>` block, listing **every** counted cell: tier, fixture, operation, `main`, this
  PR, change (%), sorted by change. Leave a blank line after `<summary>` so the Markdown table
  renders. If nothing moved beyond noise, say so in one line and omit the tables. Then the
  report's **Generated code** part: the generated code's size per fixture is exact, so every
  change counts. Give its summary line (total lines and bytes, before → after) and why the
  output changed, with its table collapsed in a `<details>` block; if nothing changed, its
  one line.
