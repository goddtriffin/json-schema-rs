# Comparison with other Rust JSON Schema libraries

How json-schema-rs compares with the other Rust libraries for validation, codegen (schema to Rust)
and schema generation (Rust to schema). Each section says what the other library does that we
don't, what we do that it doesn't, how it measures, and when to pick it.

The numbers come from two committed, generated files. Each number is for the version that file
lists; jsonschema is 0.47.0 in the compliance run and 0.66.0 in the benchmark.

- **Compliance**: [`json_schema_rs_differential/results.md`](json_schema_rs_differential/results.md)
  (`make differential`). It runs the official JSON Schema Test Suite through
  [Bowtie](https://bowtie.report). Bowtie runs json-schema-rs from `main`, jsonschema 0.47.0 and
  boon 0.6.1; it has no other Rust library.
- **Speed and memory**: [`json_schema_rs_benchmark/results.md`](json_schema_rs_benchmark/results.md)
  (`make benchmark_full`). It times 13 real and generated fixtures in-process (library calls) and
  through each CLI, and records peak heap and peak RSS. A tool is measured on a fixture only when it
  gets the fixture right. Its *Compatibility* section lists every failure with the reason.

"Faster on N of M" below compares the two libraries' medians fixture by fixture, over the M
fixtures both pass. "Wins" are the benchmark's own *Category winners*, which also require a lead
beyond 3% and the measurement noise.

Features of the other libraries come from the reports in [`research/reports/rust/`](research/reports/rust/)
where one exists, and from the benchmark otherwise.

For what json-schema-rs itself does, see the [README](README.md).

## Drafts

json-schema-rs is the only one here that reads and writes every draft ever released.

| Library | Reads | Writes |
|---|---|---|
| **json-schema-rs** | **0, 1, 2, 3, 4, 5, 6, 7, 2019-09, 2020-12** | **0, 1, 2, 3, 4, 5, 6, 7, 2019-09, 2020-12**, OpenAPI 3.0 and 3.1 |
| jsonschema | 4, 6, 7, 2019-09, 2020-12 | – |
| boon | 4, 6, 7, 2019-09, 2020-12 | – |
| corvus-json-schema | 4, 6, 7, 2019-09, 2020-12 | – |
| jsonschema-valid | 4, 6, 7 | – |
| valico | 7 | – |
| typify | 7 (through schemars 0.8) | – |
| schemafy | 4 | – |
| jsonschema_code_generator | 4 | – |
| schemars | – | 7, 2019-09, 2020-12, OpenAPI 3.0 |

Source: each library's own docs, or our report on it. –: the library does not do that.

## Validators

### jsonschema (with jsonschema-macros)

[jsonschema](https://github.com/Stranger6667/jsonschema) is a validator with a CLI. Its
`jsonschema-macros` crate generates a validator at compile time.

**What it does that we don't**

- Faster validation. Its compile-time macro wins valid instances on 12 of 13 fixtures; on invalid
  instances the runtime and the macro win 5 each.
- Its runtime validator is faster than ours on 11 of 13 fixtures for valid instances
  (`small/config`: 156.1 ns vs our 170.4 ns) and on 12 of 13 for invalid ones. On invalid
  instances it also has lower peak heap on all 13.
- Python, Ruby and WebAssembly bindings around the same core.
- Builds on older compilers (MSRV 1.85; ours is 1.100).

**What we do that it doesn't**

- Codegen and schema generation. jsonschema is a validator only.
- Fewer default dependencies: HTTP retrieval and TLS are opt-in features here (`http`) and on by
  default there.
- Faster schema compile on 11 of 13 fixtures (jsonschema leads on `generated/many-defs` and
  `medium/geojson`), with lower peak heap on all 13.
- Lower peak heap when validating valid instances, on all 13 fixtures (0.00 KiB on 12).
- In the CLI tier, faster than `jsonschema-cli` on 10 of 12 shared fixtures for valid instances
  and 11 of 12 for invalid ones, with lower peak RSS on all 12, and we load the
  `medium/package-json` resources that `jsonschema-cli` cannot take.

Both libraries have custom keywords and formats, annotations, the standard output formats, async
retrieval, a choice of regex engine and an instance representation trait.

**Compliance**: 100.00% of the required suite on the five drafts it reads, same as ours. Optional
suite on those five: 91.69% (ours 93.73%).

**When to pick it**: you only validate, you want the fastest validator, or you need bindings for
another language.

### boon

[boon](https://github.com/santhosh-tekuri/boon) is a validator with a CLI.

**What it does that we don't**

- On invalid instances in-process, faster than ours on 6 of 13 fixtures, and lower peak heap on 8
  of 13.
- A dual MIT or Apache-2.0 licence.

**What we do that it doesn't**

- Codegen and schema generation. boon is a validator only.
- Exact big numbers with the `arbitrary-precision` feature; boon compares through `f64`.
- Custom keywords, and annotation output (boon discards `default` and `title`).
- A depth limit on evaluation; boon's recursion has none.
- Faster schema compile and valid validation in-process, with lower peak heap, on all 13 fixtures.
- In the CLI tier, faster on all 13 validate fixtures (valid and invalid), with lower peak RSS on
  6 of 13 fixtures, valid and invalid.

**Compliance**: 100.00% of the required suite on the five drafts it reads, same as ours. Optional
suite on those five: 89.21% (ours 93.73%).

**When to pick it**: you want a small, focused validator, mostly reject invalid input, or need the
Apache-2.0 licence option.

### jsonschema-valid

[jsonschema-valid](https://github.com/mdboom/jsonschema-valid) is a validator. This repo has no
research report on it, so this section covers only the benchmark.

- **Speed and memory**: it wins schema compile, time and peak heap, on all 12 fixtures it loads.
  Validation is slower than ours on all 12, valid and invalid (`small/config`: 14.16 µs vs 170.4 ns).
- **Compatibility**: it cannot take the extra documents `medium/package-json` references.
- **Compliance**: not measured; Bowtie does not run it.
- **When to pick it**: you compile many schemas and validate each only a few times.

### valico

[valico](https://github.com/s-panferov/valico) is a validator. This repo has no research report on
it, so this section covers only the benchmark.

- **Speed and memory**: slower than ours on every fixture in every in-process operation. Its peak
  heap on valid instances grows with the instance (39.97 MiB on `generated/large-array`; ours
  0.00 KiB); on invalid instances it is lower than ours on 8 of 13.
- **Compatibility**: it passes every fixture it is given.
- **Compliance**: not measured; Bowtie does not run it.
- **When to pick it**: your code already uses its API.

### corvus-json-schema

[corvus-json-schema](https://github.com/corvus-dotnet/Corvus.JsonSchema) is a Rust validator from the
Corvus.JsonSchema project. This repo has no research report on the Rust crate, so this section
covers only the benchmark.

- **Speed and memory**: slower than ours on all 13 fixtures in schema compile and in validation,
  valid and invalid.
- **Compatibility**: it passes every fixture it is given, `medium/package-json` included. It turns on
  `serde_json`'s `preserve_order` feature for the whole build.
- **Compliance**: not measured; Bowtie does not run it.
- **When to pick it**: you want one evaluator across languages. The Rust crate is one of the
  Corvus.JsonSchema evaluator's ports to about 17 languages
  ([research report](research/reports/csharp/corvus-dotnet-Corvus.JsonSchema.md)).

## Codegen

### typify

[typify](https://github.com/oxidecomputer/typify) generates Rust types from a schema, through a
CLI (`cargo typify`), the `import_types!` macro or a builder.

**What it does that we don't**

- Takes schemars 0.8's `RootSchema` as input, so a schema built with schemars 0.8 goes straight in.
- Licensed Apache-2.0, for projects that need it.

**What we do that it doesn't**

- Every draft. typify reads draft-07-style schemas through schemars 0.8.
- External `$ref`s. typify resolves fragment references only.
- `if`/`then`/`else`, `unevaluated*` and the content keywords.
- Types that enforce the whole schema. typify's constrained newtypes cover string constraints only;
  numeric and array bounds are not enforced.
- Faster codegen with lower peak heap on 9 of 10 shared fixtures in-process (typify leads on
  `massive/k8s-deployment`), and in the CLI tier faster on 9 of 10 with lower peak RSS on all 10.

Both have constrained newtypes, builders, a configurable map type, `x-rust-type`, and type
replacement and patching (`--cgs-replace`, `--cgs-convert`, `--cgs-patch` here).

**Compatibility**: typify fails `large/circleci` (`if`/`then`/`else` not supported),
`small/prettierrc` (codegen error: value does not conform to the given schema) and
`medium/package-json` (external documents), in the measured typify 0.11.0. json-schema-rs passes
all 13.

**Compliance**: not measured; codegen has no suite in Bowtie.

**When to pick it**: draft-07-style schemas without external references, where typify's output
style matters more than enforcing the schema.

### schemafy

[schemafy](https://github.com/Marwes/schemafy) generates serde types from a draft 4 schema, through a
macro or a build step.

**What it does that we don't**

- The fastest codegen in the benchmark: it wins 7 of 12 fixtures, and is faster than ours on 10 of
  the 11 it passes, with lower peak heap on 9.
- Tiny: about 850 lines of core logic.

**What we do that it doesn't**

- Every other draft. schemafy reads draft 4 only.
- Validation: schemafy's types do not enforce `minLength`, `minimum` and other assertions, and most
  `anyOf`s become `serde_json::Value`.
- Maintained: schemafy's last commit is from October 2022.

**Compatibility**: schemafy fails `massive/data-warehouse` (`$defs`) and `medium/package-json`
(external documents). json-schema-rs passes all 13.

**Compliance**: not measured.

**When to pick it**: small draft 4 schemas where speed of generation matters and the types need only
the right shape.

### jsonschema_code_generator

[jsonschema_code_generator](https://github.com/tim-hellhake/jsonschema_code_generator) generates Rust
types from a schema. This repo has no research report on it, so this section covers only the
benchmark.

- **Speed and memory**: faster codegen than ours on every fixture it passes, with lower peak heap on
  every fixture it passes.
- **Compatibility**: it fails to parse `large/circleci` and `massive/k8s-deployment`, and cannot take
  the extra documents of `medium/package-json`. json-schema-rs passes all 13.
- **Compliance**: not measured.
- **When to pick it**: simple schemas that it parses, where only the shape matters.

## Schema generation

### schemars

[schemars](https://github.com/GREsau/schemars) generates a schema from Rust types with
`#[derive(JsonSchema)]`.

**What it does that we don't**

- Integrations: it implements its trait for many third-party types (chrono, uuid, url, jiff,
  bigdecimal and more) behind features.
- `no_std`, and builds on older compilers (MSRV 1.74; ours is 1.100).
- Faster on all 11 shared fixtures, in-process and in the CLI tier.
- Lower peak heap in-process on 5 of 11 shared fixtures and lower peak RSS in the CLI tier on all
  11.

**What we do that it doesn't**

- Draft 0, 1, 2, 3, 4, 5 and 6 output, and OpenAPI 3.1 (schemars emits 2020-12, 2019-09, draft-07 and
  OpenAPI 3.0).
- The other direction: codegen from a schema and validation, so a generated schema can be checked
  and turned back into types with one library.
- `medium/package-json` and `medium/geojson` pass. On `medium/package-json` schemars emits a schema
  with `$ref`s that do not resolve; on `medium/geojson` its schema rejects a valid instance
  (`collection.json`). schemars passes the other 11 fixtures.

**Compliance**: not measured; schema generation has no suite in Bowtie.

**When to pick it**: you need its third-party trait implementations or `no_std`.
