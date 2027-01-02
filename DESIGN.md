# json-schema-rs design

Why the code is the way it is: decisions and their reasons, rejected alternatives, trade-offs, and where
the JSON Schema specifications are quirky or where we diverge from them. The code is the source of truth
for what the library does. The [README](README.md) describes it for consumers, [COMPARE.md](COMPARE.md)
compares it with the other Rust libraries, and [AGENTS.md](AGENTS.md) holds the rules for contributors,
including what belongs in this file (*Documentation*).

Sections follow the 2020-12 specification's order (core, then validation), with each draft's differences in
the keyword's own section; then the validator, codegen, schema generation, the architecture and testing.

## Principles

The priorities that decide every trade-off are in [AGENTS.md, *Priorities, in
order*](AGENTS.md#priorities-in-order). What the library does is in the [README](README.md). The principles
below add to them.

- **One feature, every tool.** A keyword or feature is built for the validator, codegen and schema
  generation wherever it applies to that tool. The three share one schema model and one registry, so a
  feature one tool lacks makes them disagree about the same schema.
- **Deterministic output.** The same input always gives the same output: generated code, emitted
  schemas, bundles and the order of errors. Ordered maps (`BTreeMap`) and sorted tables, never hash
  order, so reruns and diffs stay stable. This covers what the library *writes*; a type a user picks for
  their own data (a `HashSet` for `uniqueItems`) may be unordered.
- **Report every problem, one error per problem.** A fallible walk (parsing, registry building,
  compiling) does not stop at the first problem. Each one is its own error, with its own kind and location
  (never one error holding many, never one per kind), and the walk carries on with whatever does not
  depend on it, so a user fixes everything in one pass. It stops early only where going on cannot give
  meaningful errors: invalid JSON, a document that is not a schema, a `$schema` refused before its draft
  is known. The collection is `ErrorList<E>`, not a `Vec`, because it must implement `Error` (for `?` and
  `Box<dyn Error>`) and is never empty.
- **In-memory core, I/O at the edges.** Parsing, codegen and schema generation take and return in-memory
  values (strings, `Value`s, buffers). Files and the network are read only at the edges (`new_from_path`,
  retrievers, the CLI, the macro), so the same core serves a proc-macro, a build script and a library call.
- **Hand-written error impls.** Error types implement `Debug`, `Display`, `Error` and `From` by hand, not
  through a derive crate: every dependency of the library reaches every consumer of generated code (see
  [Architecture](#architecture)).

## Specification

### Drafts, dialects and vocabularies

Spec: [2020-12 core §8.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.1)
(`$schema` §8.1.1, `$vocabulary` §8.1.2, embedded dialects
[§9.3.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.3.2)),
[2019-09 core §8.1](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.1),
[draft 7 core §7](https://json-schema.org/draft-07/draft-handrews-json-schema-01.html#rfc.section.7),
[draft 6 core §7](https://json-schema.org/draft-06/draft-wright-json-schema-01.html#rfc.section.7),
[draft 4 core §6](https://json-schema.org/draft-04/draft-zyp-json-schema-04.html#rfc.section.6)

#### One dialect per document

Everything that differs between drafts lives in one value, the `Dialect`: the effective rules for a
schema resource. Draft-dependent code reads the dialect and never branches on `SpecVersion`, so a
setting can change one rule (say, `format` asserting) without code checking both the draft and the
setting. Each draft's keyword table is the single answer to "does this draft define this keyword" and
"where does its value hold subschemas"; strict parsing, normalisation and the registry all read it.

| Rule | Draft 4 | Draft 6 | Draft 7 | 2019-09 | 2020-12 |
|---|---|---|---|---|---|
| id keyword | `id` | `$id` | `$id` | `$id` | `$id` |
| `ref_siblings` | `Ignored` | `Ignored` | `Ignored` | `Evaluated` | `Evaluated` |
| `integer_semantics` | `Lexical` (`1.0` is not an integer) | `Numeric` | `Numeric` | `Numeric` | `Numeric` |
| `format_mode` | `Assertion` | `Assertion` | `Assertion` | `Annotation` | `Annotation` |
| `content_mode` | (no content keywords) | (no content keywords) | `Assertion` | `Annotation` | `Annotation` |
| `exclusive_bounds` | `BooleanModifier` | `Numeric` | `Numeric` | `Numeric` | `Numeric` |
| vocabularies | — | — | — | metaschema's six (`format` optional) | metaschema's seven (all required) |

- Draft 3 has draft 4's rules and a keyword table of its own, and its forms are given one shape at parse
  time ([Draft 3](#draft-3)). Drafts 0 to 2 are read the same way, by tables of their own
  ([Drafts 0 to 2](#drafts-0-to-2)).
- Draft 5 is draft 4 with two differences. It adds the format `uriref`
  ([validation §7.3.7](https://datatracker.ietf.org/doc/html/draft-wright-json-schema-validation-00#section-7.3.7)),
  and `1.0` is an integer: it drops draft 4's "without a fraction or exponent part", and its numbers are values
  whose trailing zeros are insignificant
  ([core §4.2, §4.3](https://datatracker.ietf.org/doc/html/draft-wright-json-schema-00#section-4.2)). Its
  "integer JSON numbers SHOULD NOT be encoded with a fractional part"
  ([core §5.3](https://datatracker.ietf.org/doc/html/draft-wright-json-schema-00#section-5.3)) is advice to
  writers, and presupposes that an integer can be written so. It has no metaschema of its own, so draft 4's
  decides what loads, with draft 5's integers (`"minLength": 2.0` loads).
- Draft 7 asserts the content keywords because its validation spec allows it and its optional suite
  expects it; 2019-09 and later must not decode by default
  ([Content](#content)).
- Each rule can be overridden in `JsonSchemaSettings` (`format_mode`, `content_mode`, `unknown_formats`,
  `integer_semantics`, `exclusive_bounds`, `ref_siblings`), applied on top of whatever draft each resource
  ends up in. Modes are enums, not booleans, so a call site names the behaviour it picks.

#### Choosing the draft

For the document root, in order: `forced_spec_version`; else the root's `$schema` when it names a
standard metaschema; else `default_spec_version`; else **2020-12**, the latest draft. An embedded resource
(a subschema with an id) without `$schema` takes its enclosing resource's dialect, as 2020-12 §9.3.2
requires; with a standard `$schema` it is read in that draft.

**Two draft settings, two use cases.** The spec leaves a root without `$schema` implementation-defined
(2020-12 §8.1.1).
- `default_spec_version` applies only where `$schema` is absent or cannot be loaded; an explicit
  `$schema` always wins. The test harnesses use it (the suite directory's draft, Bowtie's `dialect`).
- `forced_spec_version` overrides every `$schema` of the document, the root's and each embedded
  resource's, for documents whose `$schema` is wrong or missing in places. Documents a `$ref` loads are
  not the caller's and still follow their own `$schema`. Forced beats default.
- Rejected: one setting for both. boon's `set_default_draft` is a default only; jsonschema's
  `with_draft` forces the root but lets embedded resources follow their own `$schema`, which fixes
  neither use case fully.

**One matching rule for `$schema`.** `SpecVersion::from_schema_uri` is the only place a URI is matched to
a draft; parsing, the metaschema check, the registry and schema generation all call it. It strips one
trailing empty fragment and compares the rest exactly with the metaschema id, so
`http://json-schema.org/draft-07/schema` and `.../schema#` are both draft 7. Drafts 4 to 7 spell their id
with `#` and 2019-09 / 2020-12 without; 2020-12 §8.2.1 makes a URI with an empty fragment the same
resource as the URI without it, and Python `referencing`, python-jsonschema and Bowtie strip it the same
way. Nothing else is normalised: another scheme, a trailing slash, whitespace, a query or a non-empty
fragment is an unknown `$schema`, because accepting look-alikes would let a typo pick a draft silently.
Draft 4's legacy `http://json-schema.org/schema#` maps to draft 4.

**Writing `$schema`.** A root `$schema` the library writes (the derive, schema generation's target
draft, a bundle) is the canonical `SpecVersion::schema_uri()`. An embedded resource's `$schema` is kept as
spelt: it is the user's text, and both spellings name the same draft.

**Unknown `$schema`.** The default (`UnknownSchemaUri::Fallback`) uses the default draft and returns a
`DialectWarning::UnknownSchemaUri`; `Reject` makes it a parse error. Fallback is the default because the
URI may name a custom metaschema, which only the registry can load (below). A forced draft ignores
`$schema`, so it never warns.

**Warnings are data.** Dialect warnings are returned as typed values and also logged at `debug` through
`log`, as library code should; the CLI prints them to stderr.

**Following `$schema` needs no setup.** A parsed root records the dialect settings it was parsed with
(`JsonSchema::dialect_settings`, `None` when all are default), not a resolved dialect, and
`JsonSchema::dialect()` resolves from `$schema` and those settings. So `Schema::try_from(text)` followed
by `validate` follows the document's draft, and a hand-built `JsonSchema` follows its `$schema` too.

#### Custom metaschemas and `$vocabulary`

At parse time an unrecognised `$schema` is just unknown: no other documents are known yet. The registry
then loads it like any document (given documents by URI or root `$id`, the CLI's `--resource` files, then
the retriever), except that an `$id` embedded in a given document is not searched for: finding one depends on
the document's draft, which is what is being decided. When found:
- Its `$vocabulary` decides the active vocabularies. `core` is always active. A known vocabulary is
  active whether marked `true` or `false` (the value matters only to an implementation that does not
  know it, §8.1.2). An unknown one marked `true` is refused with `RegistryError::UnsupportedVocabulary`,
  as the spec requires, unless the user declares it with `RegistryBuilder::vocabulary(uri)`, whose
  keywords are then custom keywords ([Validator](#validator)). An unknown optional one is ignored.
- Without `$vocabulary` the standard set stays in force: a validator should assume every standard
  vocabulary (§8.1.2.1).
- Only the metaschema's own `$vocabulary` counts, never one it references: vocabularies are not
  inherited (§8.1.2.2).
- The `format-assertion` vocabulary makes `format` assert ([format](#format)).
- The metaschema's own `$schema`, followed through further custom metaschemas until a standard one,
  decides the base draft. A chain that never reaches one (no `$schema`, an unknown one, or a cycle) takes
  the same fallback as an unloadable metaschema: `default_spec_version` (2020-12 when unset) for a root
  document, the referencing resource's draft for a loaded one. The spec leaves the draft of such a dialect
  to the implementation (2020-12 §8.1.1 names the dialect only by its metaschema), and a caller who set a
  default has said which draft unknown dialects should follow; a fixed 2020-12 would ignore that.

Only when the metaschema cannot be loaded does the fallback apply (logged at `debug`). The validator skips
the `validation` and `applicator` keywords when their vocabulary is not in force, and codegen
[builds no type from them](#codegen-intermediate-representation). A loaded custom
metaschema is embedded in generated types (pruned to `$schema`, `$id` and `$vocabulary`) so they validate
with the same vocabularies as the library ([Self-validating types](#self-validating-types)).
`UnknownSchemaUri::Reject` refuses before any registry exists, so custom metaschemas need `Fallback`.

#### Metaschema check

`MetaschemaCheck::Validate` checks a document against its draft's standard metaschema while parsing,
reporting each failure as its own `JsonSchemaParseError::Metaschema`; the default is `Skip`. The check
reads the document as written, before draft-4 normalisation. `json_schema_rs::meta::validate` is the
same check for a caller holding a `Value` (python-jsonschema's `check_schema`, ajv's `validateSchema`).

- **Why opt-in:** no draft requires a validator to check a schema against its metaschema (a
  nonconforming schema has undefined behaviour), so the spec-exact default parses what it can. The check
  costs a large share of parse, registry and compile time on every load, and most schemas come from their
  author's own repository, already checked. Competitors differ (ajv checks by default; jsonschema, boon and
  python-jsonschema's `validate()` check, their lower-level entry points do not), so it is a setting.
- **Not checked:** a custom metaschema (known only once the registry loads it). Drafts 0 to 2 are checked
  against `schema`, not `hyper-schema`, which adds only keywords that are not for validation. The embedded
  standard metaschemas are trusted and never checked.
- Documents the registry loads are checked with the builder's settings, so a `$ref` to a nonconforming
  document is unresolvable.
- **Each resource by its own draft.** An embedded resource of another draft (see *Embedded resources of
  another draft*) is checked against its own draft's metaschema, and the enclosing resource is checked with
  a placeholder in its place, so each keyword is judged once, by the draft that reads it. Placeholders are equal
  exactly when their resources are, since drafts 2 and 3 want the schemas of a `type` distinct. Failures point
  into the whole document. A metaschema's recursion into subschemas (`$ref: "#"`, `$recursiveRef`,
  `$dynamicRef: "#meta"`) ignores an embedded `$schema` and carries the enclosing draft into the resource, which
  is why the check splits the document rather than validating it in one pass.
- **Lenient settings do not loosen it.** The check reads what the document says, not what a setting makes of
  it: with `lenient_booleans` a `"true"` still fails, and with `lenient_draft3_keywords` so do an array
  `required` and a numeric exclusive bound in draft 3, whose metaschema takes only booleans there. Draft 4's
  other keywords are unknown to it, so they pass. Rejected: a looser metaschema for each setting, which would
  be nobody's published one.
- **Draft 3's `format: "uri"` is not asked of `id` and `$ref`.** The published metaschema sets it, but the text
  lets both be relative (§5.27, §5.28), a relative reference is no `uri`, and the metaschema itself writes
  `{"$ref": "#"}`. The check leaves that format out when it compiles the document; the embedded copy is as
  published, so a user's `$ref` to it asserts the format, as the document says.

#### Strict parsing

One keyword table and one model serve both modes; there is no second strict struct.
- **Lenient** (default) keeps every key the model does not hold in `JsonSchema::extensions` and ignores
  it, as every draft asks of unknown keywords.
- **Strict** (`disallow_unknown_fields(true)`) first walks every schema object the keyword table reaches
  (also under keywords the model does not hold, such as `not`) and reports each key the draft does not
  define as its own `UnknownField` error, then still builds the model. It is spec-exact: it accepts every
  keyword the draft defines, implemented or not, and rejects the rest (`$defs` in draft 7, `$id` in draft
  4, `additionalItems` in 2020-12). Keys in data positions (`enum`, `const`, property names) are not
  checked. Errors come root first, then depth-first in map order, so a document always reports the same
  errors in the same order.
- The walk runs before draft-4 normalisation, so a draft-4 document is held to its keys as written. It
  also rejects a draft-4 boolean `exclusiveMinimum` / `exclusiveMaximum` without its bound (see
  [minimum, maximum, exclusiveMinimum, exclusiveMaximum](#minimum-maximum-exclusiveminimum-exclusivemaximum)),
  which lenient parsing drops.

#### Schema lint

`lint::lint(&Value, &JsonSchemaSettings, allow: &[LintRule])` reports likely mistakes that every draft
silently accepts. It is a separate read of the document as written: parsing, compiling and validating
never run it, so their behaviour and speed do not change, and a finding never changes a verdict.
- **Findings** are typed: a `LintRule` with a stable kebab-case id (`unknown-keyword`), a fixed
  `Severity`, the JSON Pointer of the keyword at fault and a one-sentence message. They are sorted by
  location, then rule, so a document always reports the same findings in the same order.
- **Rules** are few and high-signal: each fires only where the schema cannot mean what it says.
  `unknown-keyword` (no draft defines it and it is within one or two edits of a keyword, case
  ignored, an adjacent swap counting as one), `other-draft-keyword` (another draft defines it; names
  the replacement),
  `inapplicable-keyword` (`minLength` beside a `type` without `string`; `integer` counts as a
  number), `required-undeclared` (a `required` name no `properties` or `patternProperties` entry
  allows beside `additionalProperties: false`; a pattern that does not compile counts as allowing it),
  `dependent-required-undeclared` (the same for a name in `dependentRequired` or an array in
  `dependencies`), `required-unevaluated`, `ignored-ref-sibling`, `inapplicable-format`,
  `unreachable-definition` (a `$defs` or `definitions` entry, at any depth, that no reference reachable
  from the root schema reaches), `items-array` (an array `items` in 2020-12), `enum-with-const` and
  `empty-combinator`.
- **`ignored-ref-sibling`** reports each keyword beside a `$ref` that the draft (4 to 7) ignores, unless
  `ref_siblings` evaluates them. Not reported, as nothing is lost: annotations, `$schema`, ids, definitions
  containers, unknown keywords, a keyword a reference points into, and a keyword that only restates what
  the `$ref`'s target says (`"type": "object"` beside a `$ref` to an object, over half the hits in
  SchemaStore). The target is the schema the chain of `$ref`s ends at, as a keyword beside a `$ref` on the
  way is ignored too. It is resolved against ids and anchors in the document, and the values are compared
  as JSON Schema does (`1` equals `1.0`). A target in another document, or that does not resolve, restates
  nothing. When the target is not sure (two schemas claim its URI, or the chain reaches a draft that
  evaluates the siblings), no sibling is reported. The rules that judge a keyword's value skip the ignored
  ones; the typo and other-draft rules still read them. In `OpenAPI` 3.0 it also reports `nullable: true`
  beside a `$ref`, which authors write to allow null (each of the 3 found in the more than 600 `OpenAPI` 3.0
  documents of the harvested libraries meant that), but only when the target surely rejects null, as nothing
  is lost otherwise. It does when a `type` or `enum` of it does (`nullable: true` adds null to a `type`
  beside it, never to an `enum`), or an `allOf` branch, or every branch of an `anyOf` or `oneOf`; each is
  followed through `$ref`s, and a schema that leads back to itself rejects null only if another part of it
  does. Anything else that may reject null (`not`, a `oneOf` with two branches that match it) counts as
  unsure, so it is not reported. Nor is a `$ref` that ends at no schema here: lint does not read other
  documents, whose schema may allow null, a circle of `$ref`s names no schema, and a missing target has its
  own error. The message advises an `anyOf` of the `$ref` and `{"enum": [null]}`, or `openapi_nullable_ref`,
  which both allow null whatever the target is; `nullable` on the target would not (no `type` beside it, an
  `enum` without null, an `allOf`). The rule is silent under that setting, and
  when `ref_siblings` evaluates the siblings: the author chose how to read them, though `nullable` still has
  no effect without a `type` beside it. `nullable: false` is the default, so nothing is lost.
- **`required-unevaluated`** reports a `required` name beside `unevaluatedProperties: false` that nothing can
  evaluate. It looks through every keyword that applies in place (`allOf`, `anyOf`, `oneOf`, `if` / `then` /
  `else`, `dependentSchemas`) and through `$ref`s to a JSON Pointer in the document, counting a branch as
  evaluating what it might. It stays silent when it cannot be sure: a dynamic or recursive reference, a
  reference to an anchor or another document, one that does not resolve, or any reference in a document
  that embeds resources.
- **`inapplicable-format`** knows the formats of the drafts, the `OpenAPI` registry and the common numeric
  ones (`int32`, `uint8`, `float`), each with the types it can describe. An unknown format is never
  reported, and `byte` counts for both (base64 in `OpenAPI`, an unsigned 8-bit number elsewhere).
- **Leaving a rule out**: `allow` drops the findings of the rules it lists. `LintRule` parses from a
  name or a code; docs and examples use the name, the form a reader understands.
- **Extensions are not mistakes.** Every draft allows unknown keywords, and real schemas carry many
  (`nullable`, `discriminator`, `errorMessage`, `markdownDescription`, `x-*`), so `unknown-keyword`
  reports only a likely typo of a keyword of the schema's draft. Keys too long or short to be within
  the edit limit are not compared, so a huge key costs only its length. `other-draft-keyword` skips
  annotation-only keywords (`examples`, `readOnly`, `$comment`), which change no verdict in any
  draft, and a keyword a reference points into: `#/$defs/a` in draft 7 resolves as a plain JSON
  Pointer, so that `$defs` works. References are found by the walk of *Reachability* below, from every
  schema, so one under an unknown keyword counts when another reference leads there.
- **Severity**: `error` where the metaschema rejects the schema or no object of the type is valid
  (`required-undeclared`, `required-unevaluated`, `items-array`, `empty-combinator`); `warning` where part
  of the schema has no effect. The CLI exits 1 on either, so lint fails a CI step by default.
- **Draft** follows [Choosing the draft](#choosing-the-draft) and switches at an embedded resource
  with its own `$schema`, as parsing does. Where the draft is not known (an unrecognised `$schema`, a
  custom metaschema's own keywords, and draft 3 under `lenient_draft3_keywords`), the keyword rules (`unknown-keyword`,
  `other-draft-keyword`, `items-array`), `ignored-ref-sibling`, `required-unevaluated` and
  `unreachable-definition` do not run, so a custom vocabulary never reads as typos. Drafts 0 to 3
  have no `allOf`, `anyOf`, `oneOf` or `const`, so `empty-combinator` and `enum-with-const` do not run there
  either.
- **Keywords of drafts 0 to 3 only** (`extends`, `optional`, ...) are another draft's keywords in drafts 0 to 2,
  whose authors mix up those drafts, and extensions from draft 3 on, except `optional` and `requires`: a schema
  that still has one of these accepts objects its author means to refuse, and `requires` would otherwise read as
  a typo of `required`, which means something else. Advice names what the draft at hand has: `extends` for
  `allOf`, `"optional": true` for `required`, `dependentRequired` or `dependentSchemas` for `requires`.
- **`OpenAPI`** documents are linted under `InputFormat::OpenApi` (`--jss-input-format openapi`), as
  parsing reads them ([`OpenAPI` input](#openapi-input)): each `components/schemas` entry and each inline
  schema under `paths` and `webhooks`, at its location in the document, in the draft of its `OpenAPI`
  version, with the Schema Object's own fields (`nullable`, `example`, `discriminator`, `xml`,
  `externalDocs` in 3.0; the base vocabulary in 3.1 and 3.2) as keywords, so `example` is not a typo of
  `examples`. The inline schemas are found by the walk that hoists them under `openapi_operation_schemas =
  Included`, whatever that setting says, but each shared part of the document is read once, so a schema
  that several operations share is linted once (only a path item is read again, for each path that adds
  `parameters` or methods beside its `$ref`). A schema that is only a `$ref`, which hoisting skips, is
  read too, as it may point into a keyword. A document parsing refuses (`openapi` missing or not 3.x, a
  malformed `paths`) is an `OpenApiError`. Every component is an entry point, so `unreachable-definition`
  does not run. Lint does not guess the format from the document, as parsing does not: a standalone Schema
  Object file is JSON Schema.
- **Walk**: iterative, over the positions the keyword table gives subschemas, as in
  [Strict parsing](#strict-parsing). Data (`enum`, `const`, `default`) and values of unknown keywords
  are not schemas and are not linted.
- **Reachability** counts a reference as reaching a definition when its fragment is a JSON Pointer
  through it, whatever the URI before `#`, and follows references inside reached definitions. A bare
  fragment is read from the document's root and from its own resource, so one in an embedded resource
  that validation cannot resolve may still count, and hide a finding. A definition with an id or an
  anchor in it counts as reached, since another document may name it. A schema with no assertion of its
  own (only `$schema`, `$id`, annotations and definitions) is a library of definitions for other
  documents, and none of its definitions is reported. Of nested unreachable definitions only the
  outermost is reported.
- **CLI** `jsonschemars lint SCHEMA...` reads JSON, or YAML by extension, and `-` for stdin. It
  prints `<severity>: <finding>` per line on stderr (prefixed by the file with several schemas), or
  `--output json` on stdout, where a schema that could not be read is `{"schema", "error"}` among
  several, and one alone prints nothing (never `[]`, which reads as no findings). Exit codes match
  `validate`: 0 no findings, 1 findings, 2 a schema could
  not be read (the others are still linted). `--allow <rule>`, repeatable, leaves a rule out, so its
  findings do not affect the exit code; an unknown rule is a usage error that lists the rules. Only the
  `--jss-` flags that change what lint reads apply: the draft, the input format and `--jss-ref-siblings`.

#### Keyword values

A keyword's value is type-checked only where the draft, and the vocabularies in force, define that
keyword, at every position: the root, a typed subschema and a subschema the model keeps raw (under
`not`, say) are judged alike. Any other key takes any value (draft 4's `$comment`, `examples` or `$id`;
`title` under a custom metaschema without the meta-data vocabulary), as every draft asks of unknown
keywords.
- **One table.** `keyword_value` gives each keyword's shape (a string, a count, a schema, a map of
  schemas, ...) and the vocabulary that defines it. The parser and the compiler read the same table, so
  they cannot disagree on a value.
- **The model's `Deserialize` is tolerant.** A value of the wrong type for its field is kept raw in
  `extensions` instead of failing serde, so the parser can report it with its keyword, its JSON Pointer
  path and what was expected (`invalid "type" value 5 at /properties/a: expected a type name or an array
  of type names`), never serde's line and column, and every wrong value is reported, not only the first.
  Only a duplicate key and the nesting limit still fail the read itself.
- **One walk after the read.** Parsing walks the model once with an explicit stack, carrying each
  resource's dialect (an embedded resource of another draft switches it, see below) and checks every
  key against the table, then normalises draft-4 boolean bounds ([Draft-4 normalisation](#draft-4-normalisation)).
  Typed fields are right by construction, so the walk only has work where `extensions` holds a keyword
  of some draft, or (in draft 4) where a typed field holds a boolean schema. The read marks each schema
  object whose subtree holds one, by address; a document with no mark skips the walk, and the walk
  descends only into marked typed subschemas (raw ones are always walked). A stale address of an object
  freed during the read can only add a visit, never skip one. The three keywords only draft 3 defines
  (`divisibleBy`, `extends`, `disallow`) have a mark of their own, which counts only when the document
  holds a draft-3 schema ([Draft 3](#draft-3)); elsewhere it is an unknown key that must not cost a walk.
  Containers (`type`, `required`, `allOf`, `properties`, ...) are read typed until the first wrong
  entry, then kept whole as written, so the usual case costs no extra copy.
- **Draft 4 has no boolean schemas.** Only `additionalProperties` and `additionalItems` take a boolean
  there; `"not": true` or `"properties": {"a": true}` is a `BooleanSubschema` error with its path, which
  names the fix. No draft-4 case of the JSON Schema Test Suite uses one elsewhere.
- **Lenient booleans (opt-in, `lenient_booleans`).** Some generators' own draft-4 tests use boolean
  subschemas anyway (typify, datamodel-code-generator). With the setting the read rewrites each one where
  a schema goes, typed or raw (`not`), to `{}` for `true` and `{"not": {}}` for `false`, the forms draft 6
  later gave them, so every consumer sees a plain draft-4 schema. Strict stays the default because a
  draft-4 validator must reject these documents. The setting is recorded in the root's dialect settings, so
  a document a `$ref` loads is read the same way. It does nothing in draft 3, where a boolean schema is an
  error (`InvalidKeywordValue`) with or without it ([Draft 3](#draft-3)).
- **A key given twice in one object is an error**, with no setting: parsers disagree on which value wins
  (Todd, 2026-12-20, #779). It holds at every depth of a schema document: a keyword, a name in `properties`
  or `$defs`, a key inside an unknown keyword's value or inside `enum`, `const`, `default` and `examples`
  data. Keys are compared unescaped (`"a"` and `"\u0061"` are one key), and the error names the key and the
  line and column where its second occurrence ends (`invalid-json`; `retrieved-not-json` inside the
  `$ref`'s error for a document a `$ref` loads).
  - *One reader.* `serde_json`'s `Value` keeps the last value silently, so schema text is never read
    with it: `DataValue` reads every data position of the model and every document that is needed as a
    `Value` (strict parsing, the metaschema check, OpenAPI, some draft-4 documents), and the public
    `schema_value_from_str` / `schema_value_from_slice` give it to `FileRetriever`, `HttpRetriever`, the
    CLI's `lint`, `--cgs-convert`, `--cgs-patch` and `--messages`, the macro's `convert` and the playground.
    It finds a repeated key as it inserts it, with one lookup per key. Rejected: a check of its own over the
    text, which reads every document twice.
  - *What arrives as a `Value` cannot be checked*: `Schema::new_from_serde_value` (and
    `TryFrom<&Value>`), `RegistryBuilder::document`, a user's own `Retrieve` or `AsyncRetrieve`,
    `lint::lint` and `CodeGenSettings::convert`. Their callers read the text with `schema_value_from_str`.
  - *Instances are not schemas*: a JSON instance keeps the last value unless the caller asks otherwise
    ([A key given twice in an instance](#a-key-given-twice-in-an-instance)).
- **A draft-4 bound that is not a number** keeps its `exclusiveMinimum` / `exclusiveMaximum` flag as
  written, so the error names `minimum` / `maximum`, the keyword actually wrong.
- **An unknown `$schema`** is resolved only by the registry, so at parse time the vocabularies are not
  known: only core keywords (`$id`, `$ref`, `$defs`, ...) are checked there, and the compiler checks the
  rest once the metaschema's `$vocabulary` is known ([Compiled form](#compiled-form)). `format` belongs to
  the format vocabularies and `definitions` / `dependencies` to the standard metaschemas, not to core, so
  an unknown `$schema` leaves them unchecked too.
- **An array `items` is left to the compiler**, in 2020-12 too, where it is not a schema: reverse codegen
  reads draft-less standalone documents, whose tuple `items` a 2020-12 default would otherwise refuse. In
  draft 3 its entries are checked at load.
- **A model read straight through serde** (`serde_json::from_str::<Schema>`) or built in code skips the
  walk. Codegen reads each input as parsing would (`read_unparsed_model`, in the draft its `$schema` and
  `dialect_settings` give) and returns `CodeGenError::InvalidSchema` in the input's `Batch` error. The
  registry does the same for a document with a draft-3 resource (`RegistryError::InvalidKeywordValue`),
  whose forms must be rewritten before it is compiled ([Draft 3](#draft-3)), in the draft it resolved: a
  document without `$schema` is read in that of the resource that refers to it.
  - *Only a model that needs it is copied.* A read-only pass first looks for a value the walk would refuse
    or rewrite, with the walk's own tables. A parsed model has none, so it costs that pass. Rejected: a mark
    on parsed models, which a model changed after parsing would still carry.
  - *In the other drafts the validator relies on the compiler*, which checks the same table for the types of
    the values and only in the schemas it reaches: a `multipleOf` of 0, or a wrong value in an unused
    definition, is refused by parsing and codegen but not by the validator.

#### Nesting limit

- **A schema document may nest arrays and objects at most `SCHEMA_NESTING_LIMIT` (127) levels deep**,
  counting the root object as 1. Deeper input is an error, never a stack overflow: from the crate's parse
  functions, `JsonSchemaParseError::DepthLimitExceeded` with the pointer to the first container past the
  limit.
- **127 is serde_json's text limit** (its recursion limit of 128 stops at the 128th container), so every
  document `serde_json` reads from text also parses from a `serde_json::Value`, and text input
  (`new_from_str`, `new_from_slice`, the CLI, the macro, the playground) behaves as before. Real schemas nest
  far less: the deepest schema in the JSON Schema Test Suite and the benchmark fixtures,
  `massive/k8s-deployment`, nests 27 levels. The CLI's YAML reader stops at 64.
- **Every path counts the same thing: arrays and objects.** The model's `Deserialize` recurses once per
  container, in schema positions and in the `Value`s it keeps in data positions (`const`, `enum`, `default`,
  `examples`, unknown keywords, an array `items`) alike. So every container, wherever it sits, opens one
  level of a per-thread counter, which fails with a serde `custom` error at the 128th. The data positions
  are read through a seed that builds the `Value` itself, level by level, instead of `Value`'s own
  unbounded `Deserialize`; a number `serde_json` hands over as a one-entry map (`arbitrary_precision`)
  is no container. Text, a `serde_json::Value` and any other Deserializer (`serde_json::from_value`,
  `Schema::deserialize(&value)`, another format) therefore accept exactly the same documents.
- **Values are checked before they are deserialized.** `new_from_serde_value`, `TryFrom<&Value>`, the
  registry's documents and retrieved values, and every raw subschema the registry, compiler and codegen
  parse first walk the value with an explicit stack, so the error is the typed `DepthLimitExceeded` with
  its pointer. The owned path (registry documents) tears a rejected value down with an explicit stack,
  since `Value`'s own `Drop` recurses. `serde_json::from_value` drops the rest of a rejected value itself,
  recursively, so a value deep enough to overflow `Value`'s own `Drop` can still overflow there; pass the
  value by reference (`new_from_serde_value`, `Schema::deserialize(&value)`) instead.
- **Reverse codegen reads some rewrites back.** Settling `$recursiveRef`s (2019-09) and `$dynamicAnchor`s
  (2020-12) writes the model as JSON, rewrites it and reads it back. A model built in code that nests past
  the limit does not read back: that is a `ReverseCodeGenError::InvalidSchema`, and the model keeps the
  unrewritten form.
- **Rejected: growing the stack** (`stacker`). It adds a C build step for every user, does nothing on wasm,
  and turns a stack overflow into unbounded memory. **Rejected: an iterative `Deserialize`**: serde drives
  the recursion, so a generic `Deserialize` cannot avoid it.
- **A schema built in code is bounded where it is used.** Nothing bounds a model assembled field by field,
  or a deep `Value` put into `extensions`, `const`, `enum`, `default` or `examples`, so the model's own
  traits and the passes over it never recurse once per level unchecked:
  - `Serialize` (hand-written) checks the whole tree first and fails with the `DepthLimitExceeded` message
    when the document it would write nests past the limit. The check recurses at most one level past the
    limit and allocates nothing; only a tree that fails is walked again, with an explicit stack, for the
    error's path. It counts the
    containers exactly as that document nests them (an empty `properties` or `allOf` is skipped, a `type`
    of one type is a string), so a model serializes exactly when its document parses back. Only the
    outermost schema on a thread checks; the recursion under it is then bounded. Reverse codegen writes
    its models without the check: it reads each rewrite back, which reports one past the limit.
  - The `Registry` checks each model document it uses (its root and each `parsed_document` a `$ref`
    loads) as it discovers it, and stops with `RegistryError::Parse`. Each stack entry of the discovery
    walk carries its depth, so only the values the walk does not enter (data and unknown keywords) are
    checked on their own, and only a document that fails is walked again, for the error's path. A
    `parsed_document` nothing loads is never walked: codegen gives each input's registry every other input,
    and checking them all would cost inputs × their total size. Retrieved documents and metaschemas were
    parsed, so they are bounded already. Codegen, the compiler and `validate` all build a registry first,
    so none of their recursive walks sees a model past the limit.
  - `Drop`, `Clone` and `PartialEq` recurse natively for the first `SCHEMA_NESTING_LIMIT` levels on a
    thread (as deep as the derived impls went on a parsed schema, and as fast), and walk anything deeper
    with an explicit stack. A walk that only ever used the stack made compiling a schema 10–20% slower,
    by `make benchmark`.
  - `Drop` sits on `Schema`; past the budget it empties each schema object and array or object value
    into the stack before it drops. `JsonSchema` gets no `Drop`: that would forbid moving fields out of it and
    building one with `..Default::default()`. So a `Schema::Object` can no longer be destructured by value
    (`Schema::into_object` takes it out), and a bare `JsonSchema` drops a deep value it holds itself with
    `Value`'s own recursive `Drop`; its subschemas still drop as above.
  - `Debug` keeps the derived format but prints `..` past `SCHEMA_NESTING_LIMIT` levels.
  - Each of these impls destructures every field of `JsonSchema`, so a new field fails to compile until it
    is handled in `json_schema/model_traits.rs`, in the nesting check in `json_schema/depth.rs` and in the
    registry's (`typed_data_fits`).

#### Embedded resources of another draft

A subschema that opens a resource (an id its enclosing draft reads, not ignored as a draft 4 to 7 `$ref`
sibling) and names a standard metaschema in `$schema` is parsed in that draft, as the registry reads it,
unless a draft is forced. So a draft-4 resource inside a 2020-12 document gets its boolean bounds
normalised, its counts checked lexically and its keys checked against draft 4, and a draft-3 resource gets
its own forms rewritten ([Draft 3](#draft-3)). The id that opens it is
read by the *enclosing* draft. A subschema with `$schema` but no id is not a resource and stays in the
enclosing draft.

#### Draft-4 normalisation

Draft 4's boolean `exclusiveMinimum` / `exclusiveMaximum` is rewritten at parse time into the numeric
bound the model holds ([Numbers](#numbers)); identifiers are not normalised (see [$id](#id)). The rewrite
is structural: the [keyword-value walk](#keyword-values) applies it to every schema object read under
`BooleanModifier`, typed or kept raw (`not`, `dependencies`, `patternProperties`, `additionalItems`, ...),
with no scan of the text. Lenient parsing goes straight from text to the model and re-parses through a
`Value` only when needed (a count checked lexically, or a draft-4 metaschema URI). Strict parsing always
goes through a `Value`, because the dialect must be known before unknown keys are rejected.
- **A model the parser never saw** (read straight through serde, or built in code) keeps a boolean bound in
  `extensions`; the compiler reads it there under `BooleanModifier` with the same rules, so
  `{"minimum": 100, "exclusiveMinimum": true}` rejects 100 whichever way the model was made. Codegen
  rewrites it first ([Keyword values](#keyword-values)), one without its bound included, so the types are
  the parsed schema's.

#### Draft 3

Draft 3 (`Draft::Draft3`) has draft 4's flags and a keyword table of its own: draft 4's without the
keywords draft 4 added (`allOf`, `anyOf`, `oneOf`, `not`, `minProperties`, `maxProperties`, `multipleOf`,
`definitions`), with `extends`, `disallow` and `divisibleBy`, and with `type` holding subschemas. A
draft-3 schema that writes one of draft 4's gets what any draft does with a keyword it does not define:
nothing is asserted, its value may be anything, strict parsing refuses it, and lint reports it
(`other-draft-keyword`). A `$ref` into `#/definitions/X` still resolves, as `#/$defs/X` does in draft 4,
and what it names is checked when it is used. Draft 3's own forms are rewritten there, and in `$defs`, with
or without the setting below.

Draft 3's own forms are given one shape each, once, on the `Value` (`json_schema/draft3.rs`, explicit
stack, pre-order):

| Draft 3 ([draft-03](https://datatracker.ietf.org/doc/html/draft-zyp-json-schema-03)) | Becomes | Field of the model |
|---|---|---|
| `"required": true` on a property schema (§5.7) | the name joins the parent's `required` array; `false`, or a boolean elsewhere, is dropped | `required` |
| `"any"` in `type` (§5.1) | `type` dropped | |
| a type name draft 3 does not define (§5.1: a validator may allow any value) | as `type`, any value; in `disallow`, no value | |
| `type` holding schemas | a `type` of one schema per entry (`{"type": name}` or the schema) | `any_of` |
| a string `dependencies` value (§5.8) | a one-name array | `extensions` |
| a negative `maxLength` (§5.18) | `maxLength: 0` with a `minLength` of at least 1: no string is that short | `max_length`, `min_length` |
| `extends` (§5.26), one schema or an array | an array | `all_of` |
| `disallow` (§5.25) | an array of schemas, each forbidden | `extensions` |
| `divisibleBy` (§5.24) | as written | `multiple_of` |

- **The official metaschema decides what loads**
  ([draft-03 schema](http://json-schema.org/draft-03/schema#)). A value it refuses is an
  `InvalidKeywordValue` at load, one for each wrong value, and what it accepts loads:
  - `type` and `disallow` are a name or an array of distinct names and schemas. One bare schema object is
    an error whose message says to put it in an array; so is a repeated entry, and a boolean schema.
  - A schema is an object, so a document that is a boolean is refused when it is read.
  - `enum` has at least one value, and no two equal ones. Equal is JSON equality, as for `uniqueItems`: `1`
    and `1.0` are one value.
  - `required` is a boolean. `exclusiveMinimum` and `exclusiveMaximum` are booleans and need `minimum` and
    `maximum` beside them. An explicit `exclusive_bounds` setting wins, as in every draft: with `Numeric`
    they are numbers, and a boolean is refused.
  - `"type": []` is allowed and rejects every value, since none is of a listed type. `"disallow": []` is
    allowed and forbids nothing.
  - Where the metaschema is stricter than the text, the metaschema counts: the text lets an `enum` be empty or
    repeat a value (§5.19), only advises against `divisibleBy: 0` (§5.24), and says nothing of a negative
    `divisibleBy`, `minItems`, `maxItems` or `minLength`, of repeats in `type` and `disallow`, or of an exclusive
    bound without its bound. Where it is looser, it counts too: a `type` list of fewer than two entries (§5.1),
    `additionalItems: true` (§5.6) and a negative `maxLength` load.
  - Not checked at load: a `pattern` that is no regular expression and a `$ref` that finds nothing, which
    are found when the schema is compiled or resolved.

  One check (`keyword_value::ValueShape`) serves the parser, the registry and codegen, so a model read
  straight through serde is refused where a parsed one is. `tests/draft3_metaschema.rs` holds the loader to
  the metaschema. What draft 3 does not define is not checked where it stands, `definitions` included; the
  compiler refuses a wrong value there, or a boolean for a schema, when a `$ref` reaches it. Dereferencing
  compiles first and refuses the same: inlining rewrites or drops a wrong value, which would leave a valid
  schema. Codegen gives each of the root's `definitions` a type, so it checks them all, with or without a
  `$ref`.
- **What we write is held to the same rule.** Rewriting a form can make two entries of a `type` or
  `disallow` equal (`["string", {"type": "string"}]`), as can pruning, canonicalising, dereferencing and
  writing draft 3 from a Rust type. A later one then gets `extends` entries that say nothing (`{}`), so the
  output loads and the entries keep their places. Rejected: dropping it (every `$ref` and location after it
  would name another entry).
- **The fields hold what a form means, the mark says how it is written.** The validator and codegen read
  `all_of`, `any_of` and `multiple_of` and need no draft-3 case. An object whose fields came from draft 3's
  forms is marked with that draft (`JsonSchema::forms_of`), and serialising it writes `extends`, `type`,
  `divisibleBy`, a boolean `required` on each property and boolean exclusive bounds again (numbers when
  the setting made them numeric: `JsonSchema::draft3_numeric_bounds`), so a parsed schema written out
  means the same when it is read. A draft 4 keyword the document wrote is an unknown one and stays in
  `extensions` as written; that is how it is told from ours, also in a model read through serde and in a
  schema already rewritten. Rejected: rewriting into draft 4's keywords and renaming the user's (the
  written schema would then have names nobody wrote), and rewriting in place without a mark (a model could
  not say which `allOf` counts).
- **The setting `lenient_draft3_keywords` (opt-in)** makes draft 3 a superset: draft 4's keywords apply as
  well, and `definitions` is a keyword. The forms then become draft 4's keywords themselves (`anyOf`,
  `allOf`, `not`, `multipleOf`), and one whose keyword is there already joins `allOf` as a schema of its
  own, so both apply. Schemas that name draft 3 but were written for draft 4 need it. It is a dialect
  setting, so documents a `$ref` loads inherit it. Lint judges no draft-3 keyword under it. Where the two
  drafts give a keyword different values, both are taken: `required` as a boolean or an array of names, the
  exclusive bounds as booleans or numbers. The other rules above hold.
- **Drafts mix by resource.** A draft-3 resource in a newer root, or a document reached by `$ref` without
  `$schema`, ignores what draft 3 lacks; a newer resource in a draft-3 root keeps its keywords. A pointer
  that crosses from one into the other takes each step in the draft of the schema it is in.
- **Wrong shapes stay.** The rewriting leaves a value without its keyword's draft-3 shape as written, so
  what a `$ref` reaches below an unknown keyword is refused with the value its document has.
- **When it runs.** After the keyword checks (which read the forms as written) and before the model is
  built. Lenient parsing takes the `Value` path for a draft-3 root, or when the text names draft 3; a
  borrowed `Value` is copied only when a draft-3 object is in it. Documents the registry loads go through
  the same parse.
- **What it costs.** The errors of an invalid instance name the draft 4 counterpart (`/allOf/0`, `/anyOf`,
  `/not`), with one `not` for each `disallow` entry that matches. A JSON Pointer `$ref` into a form that was
  one schema (`#/extends`, `#/disallow`) does not resolve, since the form is an array now; one into an array
  of schemas (`#/extends/0`, `#/type/1`, `#/disallow/0`) does, unless a name beside them in a `type` allows any
  value (`"any"` or an unknown name): that `type` is dropped. Rejected: keeping an empty schema in the name's
  place, since codegen would then write an enum of `Value` and each schema's type for a field that holds any
  value. A `disallow` does keep one (`"any"` forbids everything), as codegen reads no type from it. Under the
  lenient setting neither kind resolves. A boolean `required` beside `$ref` is lifted anyway (as
  python-jsonschema does).
- **Dereferencing** rewrites a target that parsing left as written (below an unknown keyword) before it takes
  the reference's place, where its boolean `required` would name the property that refers to it.
- **Codegen names a schema where its document writes it.** The forms a `$ref` finds below an unknown keyword
  are rewritten in the parsed target only; the document, and the copy generated code embeds, keeps them as
  written. So a schema the parsed target holds at `extends/0` may be written at `extends`.
  `draft3::rewritten_places` maps the two by running the rewriting itself on numbered stand-ins: one rule for
  every form, which cannot fall behind the rewriting. Entry URIs (`Registry::written_location_uri`) and
  [pruning](#self-validating-types) use it. The names of a `type` list that also holds schemas are the one form
  with nothing to point at: the embedded copy writes each as the schema it stands for (`{"type": "integer"}`),
  so a union variant made from one has a schema to validate against.
- **A model read straight through serde or built in code** holds draft 3's forms as unknown keywords and
  draft 4's in their fields, without the mark. The registry and codegen rewrite and check a copy of it
  ([Keyword values](#keyword-values)), so it means and is refused what the parsed document is. The copy is
  written with its empty lists and maps, which serialising a schema otherwise leaves out: an `anyOf` of `[]`
  allows nothing. The registry looks for the forms only in a document with a draft-3 resource, so other
  documents pay one look at each resource's flags. A count written `2.0` in a typed field is lost before
  that: the model holds 2. A name given twice in a `type` is not: `TypeSet` keeps which ones were, outside
  the set it compares and prints as, because the other drafts read repeats as one name.
- **Codegen.** `"required": true` makes a required field; `"type": "any"` is an untyped schema, so the
  field is `serde_json::Value`.

#### Drafts 0 to 2

Draft 0 and draft 1 have the same keywords with the same meaning, so they share a table (`Draft::Draft0`);
draft 2 adds `uniqueItems` and has `divisibleBy` for `maxDecimal` (`Draft::Draft2`). Both have draft 4's flags
and draft 3's names, `definitions` left out like the rest of what came later. What draft 3 rewrites is
rewritten by the same code, and everything in [Draft 3](#draft-3) that is not named here holds. What is new
([draft-00](https://datatracker.ietf.org/doc/html/draft-zyp-json-schema-00),
[draft-01](https://datatracker.ietf.org/doc/html/draft-zyp-json-schema-01),
[draft-02](https://datatracker.ietf.org/doc/html/draft-zyp-json-schema-02); sections of draft 0, where draft 2
counts one more from §5.13 on):

| Drafts 0 to 2 | Becomes | Field of the model |
|---|---|---|
| a property that does not say `"optional": true` (§5.4) | the name joins the parent's `required`, when the property's schema says so itself | `required` |
| the same, when the property's schema is a `$ref` or has an `extends` and no `optional` | read when the schema is compiled, from the schemas it leads to | |
| `requires` (§5.6), a name or a schema | checked by a keyword of its own (`Keyword::Requires`) on the object that holds the property | `extensions` |
| `minimumCanEqual: false`, `maximumCanEqual: false` (§5.9, §5.10) | the exclusive bound | `exclusive_minimum`, `exclusive_maximum` |
| `maxDecimal: n` (§5.22, drafts 0 and 1) | `multipleOf: 10^-n` | `multiple_of` |
| `additionalProperties` beside an `items` array (§5.3) | also the schema of the items after the array's | |
| `disallow` (§5.23), names only | checked as names | `extensions` |

- **The official metaschema decides what loads, the text what it means.** Each draft has two: `schema`, and
  `hyper-schema`, which extends it and alone defines `$ref`, `$schema` and `id`. Where they and the text differ:
  - The text lets `disallow` hold schemas; the metaschemas take type names only, so a schema there is refused.
  - `minimumCanEqual` and `maximumCanEqual` need `minimum` and `maximum` beside them (the metaschema's
    `requires`).
  - `type`, `disallow` and `enum` must be distinct from draft 2 on; drafts 0 and 1 take repeats.
  - The metaschemas set no type for `$ref`, `$schema` and `id`, so a `$ref` or `id` that is no string loads and
    means nothing. A `$schema` that is no string names no draft and is refused, as in every draft.
- **`optional` is inherited.** §5.24 says nothing of `optional`, which speaks of the parent. Draft 2's
  hyper-schema decides it: its `links` schema gives `targetSchema` a `$ref` to the hyper-schema, which has no
  `optional` of its own and `extends` `schema`, whose root is `"optional": true`. Were it not inherited, every
  link would need a `targetSchema`, and the hyper-schema's own links have none. So the property's own
  `optional` wins, else a base that says `false`, else one that says `true`, else the property is required.
  Each `requires` on the way holds.
- **Nothing beside a `$ref` counts,** `optional` and `requires` included: the hyper-schema gives it the
  relation `full`, where the target replaces the schema (§6.1). The target's own `optional` counts.
- **Why not one rewriting for both.** A `required` array has to name the property at load, and a `$ref` may
  lead to a document that is not loaded yet. The compiler has every target, so it follows them there
  (explicit stack, a circle ends) and the compiled schema pays nothing at
  validation. `required` in the model therefore lists the properties known to be required. Rejected:
  draft 4's `dependencies` for `requires`, which would move it from the property to the parent and lose the
  place errors name, and cannot carry one that is behind a `$ref`.
- **Validator and generator read members with the same code** (`validator/member_summary.rs`): what a schema
  says of the member it describes, whether `optional` and whether a `requires` is on the way. So a generated
  field is an `Option` exactly where the validator lets the property be absent. The answer is kept per schema:
  members that share a long chain would otherwise cost members times its length. For the same reason the
  compiler searches what lies behind a `$ref` for `requires` once for all the members that get there by the same
  steps. A member that itself extends several schemas that lead to a `requires` is searched on its own, so such
  members cost their number times the length of the chains. Each member still has an entry of its own for each
  `requires` it inherits, since errors name the member and the way, so many `requires` in one chain cost members
  times `requires`. Codegen checks every root `definitions` entry, as it writes a type for each, and the
  validator only those a `$ref` reaches, as in draft 3.
- **`requires` speaks of the object that holds the member,** whichever keyword gives the member its schema:
  `properties`, or `additionalProperties` for a member the object has. Items are no members. It is compiled
  once per schema, and where nothing asks it too, so a wrong value in it is refused before an output writes
  it.
- **A `requires` already being checked on the same object holds.** Two members that require each other
  (`lat` and `lon`, each `requires` a schema whose `properties` holds the other) lead back to the same question.
  The drafts say nothing of it, and only this answer lets such an object be valid at all. An object is then
  valid exactly when the schemas that lead to each other can all hold together (the greatest fixed point), which
  is also what reading the conditions one by one, without a loop, gives. `requires: {"$ref": "#"}` is the
  smallest case. A loop of references alone keeps its `RefCycle` error ([in-place
  loops](#recursion-and-in-place-loops)): no member asked for it.
  - The compiler marks the `requires` that lie in such a loop (`recursion::mark_requires_loops`), so the others, and
    schemas without one, pay nothing.
  - Each schema of a `requires` is checked once per object for its verdict, however many ways lead to it
    (`RequiresChecks`). A failure stands, since it was found with everything under way assumed to hold. That one
    holds may rest on such an assumption, so it is forgotten when a `requires` it was found under fails.
  - The errors of a loop, and the trace (`annotations()`, the output formats) of every `requires`, show such a schema
    in full the first time it is met on an object, and only its verdict from then on, so their size is bounded by the
    number of schemas times the number of objects. Showing it at every place grows with the number of ways instead:
    gigabytes for a few members that require each other, nested three deep. The cost: a title or a default in it is
    listed at one location, not at each.
    A failure met again is one `UnmetRequires`, unless its errors are in the same list already: the causes of an
    `anyOf` or `oneOf` are a list of their own, and would else be empty.
    Both look for the verdict first, so nothing is shown that an assumption could still overturn.
  - The reading has an answer only while nothing in the loop fails because something holds. Drafts 0 to 2 have no
    such keyword, but a `$ref` to a later draft may lead through `not`, `if` or `oneOf`. Such a loop
    gives `UndecidableRequires`, which names the member, as the whole result.
  - On the way to what it asks, a `requires` counts a level of the depth guard for each `$ref` and `extends` and two
    for a schema, near what these take of the stack. [The plan](#the-plan) counts the same levels when it rules
    the limit out. So a long chain of members that require each other gives the
    depth error and never overflows a 2 MiB thread stack.
  - Rejected: an error for every such loop, which refuses objects the drafts allow;
    the [verdicts remembered](#remembered-verdicts) for schemas with unions, whose entries outlive the assumption.
- **The schema of a `requires` evaluates nothing for `unevaluated*`.** No draft has both keywords, so only a `$ref`
  between drafts mixes them, and no spec says what that means. `requires` is a condition one member puts on its
  object, not a description of the object. So a verdict says all there is to know of it, and can be used again
  wherever the schema is met.
- **A `$ref` fragment is the draft's own.** The hyper-schema's default is dot-delimited in drafts 0 and 1
  (`#definitions.a`, draft-01 §6.2.1) and slash-delimited in draft 2 (`#definitions/a`, §6.2.2): property
  names from the root, percent-decoded, with `#` for the root. The draft of the document pointed into decides,
  since the fragment is its media type's. A JSON Pointer (`#/definitions/a`) reads as an empty first name, so it does
  not resolve, and the error gives the right spelling. `fragmentResolution` is ignored: it is about instances
  (§6.2). `id` names a document, never a fragment. Lint reads fragments by the same
  rule (`Dialect::fragment_pointer`); schema generation sees JSON Pointers only, as it rewrites these drafts first
  ([Writing drafts 0 to 2](#writing-drafts-0-to-2)).
- **Formats** are in [`format`](#format). `contentEncoding` is an annotation: §5.20 names no encoding a validator
  must know.
- **Errors** name `optional`'s failure as `required`, at the object's schema, since the keyword that fails is
  the one that is not there. `requires`, `minimumCanEqual`, `maximumCanEqual` and `maxDecimal` keep their names
  in locations; the rest follow [Draft 3](#draft-3). An absolute location has a JSON Pointer for its fragment in
  these drafts too: it goes on below the `$ref`'s target, to keywords, and the output formats define it so.
- **Settings.** `lenient_draft3_keywords` does nothing in these drafts, and neither does `exclusive_bounds`.

### OpenAPI input

Spec: [OAS 3.0.3 Schema Object](https://spec.openapis.org/oas/v3.0.3#schema-object),
[OAS 3.1.0 Schema Object](https://spec.openapis.org/oas/v3.1.0#schema-object),
[OAS 3.2.0](https://spec.openapis.org/oas/v3.2.0)
([#230](https://github.com/goddtriffin/json-schema-rs/issues/230))

An OpenAPI document is rewritten into a JSON Schema document before parsing; parsing, the registry,
validation and codegen then see only JSON Schema.

- **Selected by a setting, never detected.** `JsonSchemaSettings::input_format` (`--jss-input-format`,
  macro `input_format`) is `JsonSchema` by default, so a JSON Schema with an `openapi` property is read
  as written. An explicit setting keeps the spec-exact default unchanged, and a misspelt document fails
  loudly instead of silently becoming a schema that accepts everything. The default parse path skips the
  rewrite entirely.
- **Which schemas become types.** Every entry of `components/schemas` moves to the draft's container
  (`definitions` for 3.0, `$defs` for 3.1+, or `definitions` when the dialect is a draft before 2019-09,
  where a schema under `$defs` would be the value of an unknown keyword: neither checked nor normalised),
  so each becomes a type named by its key, the same as a definitions bundle. A
  `#/components/schemas/...` `$ref` is rewritten to the container; other refs are kept. The rewrite walks
  only the subschema positions of the Schema Object's draft and of the dialect's (an array `items`,
  `extends`), so a `const`, `enum` or `example` holding
  a `$ref`-shaped value is untouched: data stays exactly as written, since an `enum` compares against it. A
  `$ref` may name such a value (`#/components/schemas/E/enum/0`), and the registry reads a ref's target as a
  schema. When rewriting it as one would change it (a ref inside follows the container, or its `nullable`
  applies), a rewritten copy becomes a component of its own (`EEnum0`, named like a hoisted operation
  schema) and every `$ref` to the value names that component. Under a nested `$id` the copy would resolve its
  refs against another base, so there the value and its refs stay as written (as on `main`). Rejected:
  rewriting the value in place (changes what the `enum` accepts); leaving it as written (its ref to
  `#/components/schemas` dangles, `UnresolvableRef`); resolving such refs through the old locations in the
  registry (a special case there, and `nullable` would still be missed). Rewriting before parsing (instead
  of keeping `components` in place) is what lets refs carry the component's key as the type name.
- **Component names.** A component keeps its key as its type name, also beside the root: a component `Root`
  stays `Root` and the empty root of a document without `openapi_schema` takes `Root0`
  ([Name allocation](#name-allocation)). Keys that sanitize to one name (`pet-name`, `pet_name`) clash and are
  numbered like any other clash (`PetName0`, `PetName1`), in key order (`-` sorts before `_`), so the result is
  the same on every run.
- **Own-file refs.** A `$ref` that spells out the document's own file (`petstore.yaml#/components/schemas/Pet`,
  `./petstore.yaml#...`, or the absolute `file:` URI) is reduced to its fragment and then rewritten like a
  fragment ref (`#` when it has none). The document's URI is `JsonSchemaSettings::openapi_document_uri`,
  which the CLI, the macro (for a path input) and `Schema::new_from_path` fill in from the file; it is no
  CLI flag or macro argument, and other entry points leave it unset, so there such a ref stays as written.
  Each ref resolves against the base its nested id gives, as the registry would resolve it. A ref to
  another file is kept. A URI that is not absolute is an `OpenApiError::InvalidDocumentUri`.
- **`discriminator.mapping` and `defaultMapping`.** Each value (and OAS 3.2's `defaultMapping`) that names a component (`Cat`) becomes the `$ref` to it under the
  container, and one that refers to a component (`#/components/schemas/Cat`, or through the own file) moves
  like a `$ref`. A component name wins over reading the value as a relative URI (OAS 3.0.3 §4.7.25 allows
  both forms). Any other value is kept, with no error: `discriminator` is an annotation and is never
  resolved. Codegen reads it only under `discriminators = Tagged` (see *Discriminator tags* in
  [Codegen: unions](#anyof)).
- **The OAS dialect in a component.** In 3.1+ a schema's `$schema` naming the OAS dialect
  (`https://spec.openapis.org/oas/3.1/dialect/base`, any version) is rewritten to the 2020-12 URI, which
  it extends only with annotations. Without this, a component that declares it (with an `$id`) is read
  through a failed metaschema load. Only `.../oas/<version>/dialect/...` URIs count, here and in the
  document's `jsonSchemaDialect`; any other `$schema` (including the vocabulary meta-schema
  `.../oas/3.1/meta/base`) is kept.
- **Strict parsing.** Under `disallow_unknown_fields`, the OAS annotation fields are not unknown in an
  OpenAPI input: in 3.0 `nullable` (a non-boolean one stays in the document), `discriminator`, `readOnly`,
  `writeOnly`, `xml`, `externalDocs`, `example` and `deprecated` (the 3.0.3 fields draft 4 lacks); in 3.1
  and 3.2 the OAS base vocabulary (`discriminator`, `xml`, `externalDocs`, `example`). Both accept `x-`
  extensions. They are accepted anywhere in the converted document, as the Schema Object allows them in
  every schema. A 3.1+ document whose `jsonSchemaDialect` is another dialect accepts none, since that
  dialect defines its keywords. A JSON Schema input is checked exactly as before.
- **3.0 `nullable` beside a `$ref` (opt-in).** OAS 3.0 ignores every sibling of `$ref`, so
  `{"$ref": "...", "nullable": true}` (and `allOf` of one `$ref`) rejects `null` by default. Under
  `openapi_nullable_ref = AllowsNull` (`--jss-openapi-nullable-ref allows-null`, macro
  `openapi_nullable_ref = AllowsNull`) such a schema becomes `{"anyOf": [<schema>, {"type": "null"}]}`, as
  many generators read it; codegen then types it `Option<T>`. An `allOf` with more than one entry is not
  wrapped, and neither is a ref to a component known to allow null already: its `type` shows it (the `type`
  includes null or has `nullable: true` beside it, or the component is itself such a nullable ref or a ref to
  one) and nothing that applies in place (its `enum`, `allOf`, `anyOf`, `oneOf` and `not`, followed through
  refs) rejects null. Where that is not sure (a ref out of `components/schemas`, a circle of refs) the ref is
  wrapped: a spare null branch changes nothing, since codegen gives one `Option` either way (`flatten_options`
  in [Passes](#passes)), while a missing one rejects null. A forced draft 3 has no `anyOf`, so there the wrapper
  is its union, `{"type": [<schema>, {"type": "null"}]}` (unless `lenient_draft3_keywords`), and every such ref
  is wrapped: `extends` and `disallow` can reject null too, and judging them would only save a spare branch.
  3.1+ has no `nullable`, so the setting there is `OpenApiError::NullableRefOutsideOpenApi30`; under JSON
  Schema input it is `OpenApiError::NullableRefWithoutOpenApi`.
- **CLI `validate` needs `--schema`.** Without it each payload's `$schema` names its schema, which the
  registry loads as JSON Schema; so `--jss-input-format openapi` without `--schema` is a usage error
  (exit 2) rather than a confusing parse error.
- **Only `components/schemas` is kept.** The rest of `components` is dropped, so a schema `$ref` into it
  (`#/components/parameters/P/schema`, `#/components/responses/R`) is an `OpenApiError::UnsupportedReference`
  naming the ref, not an unresolved ref. A loaded OpenAPI document (below) keeps its layout, so there such a
  `$ref` stays as written and resolves in place. Reference Objects (a parameter, body, response, header, path
  item, callback or 3.2 media type that is a `$ref`) are followed when operation schemas are read, below.
- **Validation against a named component.** `openapi_schema` (`--jss-openapi-schema`) makes the root
  `{"allOf": [{"$ref": "#/<container>/<name>"}]}`, so codegen emits the component as the root type and
  the validator checks it. Without it the root is empty: it accepts any value and codegen emits
  `pub type Root = serde_json::Value;` beside the component types. A name not in `components/schemas` is
  an `OpenApiError::UnknownSchema`; naming one under JSON Schema input is `SchemaWithoutOpenApi`.
- **Version.** `openapi: 3.0.x` reads as draft 4 (the 3.0 Schema Object is an extended draft-4 subset:
  boolean `exclusiveMinimum`, draft-4 `format` handling). 3.1.x and 3.2.x read as 2020-12, or as the
  document's `jsonSchemaDialect` when it is not the OAS dialect (whose vocabulary only adds annotations).
  Any other version is an error.
- **3.0 `nullable`.** `nullable: true` adds `"null"` to an explicit `type`, as datamodel-code-generator
  does and as OAS 3.0.3 defines it ("a `true` value adds `null` to the allowed types"). Without `type` it
  changes nothing, since such a schema already allows null (networknt's `handleNullableField` also
  accepts null for a typed schema; with `type` both agree). `enum` is kept as written, as 3.0.3 says. A
  boolean `nullable` is removed after use.
- **3.0 integers.** 3.0 sets `integer_semantics = Numeric` unless the caller set it, so `1.0` is an
  integer as in draft 6+, in 3.0.4 and in most OpenAPI tools, although 3.0.0 to 3.0.3 define it lexically.
  Schema generation keeps `integer` on this target too ([Conversions](#conversions)).
- **Loaded OpenAPI documents.** Under a root read from OpenAPI, a document a `$ref` loads whose root has a
  string `openapi` field (`common.yaml#/components/schemas/Error`) is read as OpenAPI too, in place: its
  `components/schemas` get the root's rewrite (3.0 `nullable`, `openapi_nullable_ref`, references to its own
  URI and `discriminator` names) but stay where they are, so every pointer into the file still names what it
  named, and its root gets the `$schema` of its own `openapi` version (a 3.1 file under a 3.0 root is Draft
  2020-12). Strict parsing accepts the OpenAPI Object's fields (`info`, `paths`, `components`, `x-*`, ...) at
  its root. The OpenAPI specs say a Reference Object's target is read as a Schema Object of the target
  document's version (OAS 3.0.3 §4.7.24, OAS 3.1.0 §4.8.24), so plain JSON Schema would misread `nullable`.
  The root carries the trigger (`JsonSchema::openapi`, set by parsing), so a JSON Schema root never reads a
  loaded file as OpenAPI, and a loaded file without `openapi` stays JSON Schema. A `$ref` (or `discriminator`
  value) in it back into the root as written (`api.yaml#/components/schemas/Pet`, or an operation schema's
  `api.yaml#/paths/...` under `openapi_operation_schemas = Included`) moves to where the converted root holds
  that schema (`api.yaml#/definitions/Pet`), through the origins the root recorded; the part before `#` stays as
  written. Under the file's `components/schemas` parsing moves it. Everywhere else only the registry knows
  which objects are schemas ([Schemas inside unknown keywords](#schemas-inside-unknown-keywords)), so it moves
  a `$ref` when it resolves it, and data spelled like one stays as written unless a `$ref` enters it. A bundle and the documents generated
  code embeds hold the moved spelling, since their root is plain JSON Schema. Rejected: a second walk at parse
  time that guesses which objects are schemas, which rewrites data and misses schemas whenever it disagrees with
  the registry. The root's URI is the registry's base URI. A `$ref` into a part of
  the root the conversion dropped (`api.yaml#/components/parameters/...`) stays as written and does not
  resolve, while one into the loaded file's own `#/components/parameters/...` resolves in place. Not covered: a CLI
  `--resource` (parsed before the root, as JSON Schema) and operation schemas of a loaded file (only its
  components are read; a Reference Object to another file under `paths` is still skipped).
- **Operation schemas (opt-in).** `openapi_operation_schemas = Included` (`--jss-openapi-operation-schemas
  included`, macro `openapi_operation_schemas = Included`) also hoists every inline schema under `paths`
  into the container, so each becomes a type. The default `Ignored` reads only `components/schemas`, as
  datamodel-code-generator's default `--openapi-scopes schemas` does; hoisting adds types the caller may
  not want, so it is the caller's choice. Read: path-level and operation `parameters` (`schema`, or the
  `content` schema), `requestBody.content`, and each `responses` entry's `content`, for the methods
  `get put post delete options head patch trace query` and 3.2's `additionalOperations`. Each name is
  the words below in PascalCase (split at non-alphanumerics and case changes, as codegen splits type
  names; done in the parser, so the name is the same without the `codegen` feature):

  | Schema | Words | Type |
  |---|---|---|
  | request body of `operationId: createPet` | `createPet Request` | `CreatePetRequest` |
  | `200` response of `getPet` | `getPet Response 200` | `GetPetResponse200` |
  | `default` / `4XX` response | `getPet Response default` | `GetPetResponseDefault`, `...Response4xx` |
  | query parameter `limit` of `listPets` | `listPets query limit` | `ListPetsQueryLimit` |
  | path-level parameter `petId` on `/pets/{petId}` | `/pets/{petId} path petId` | `PetsPetIdPathPetId` |
  | no `operationId`: `GET /pets/{petId}` 200 | `/pets/{petId} get Response 200` | `PetsPetIdGetResponse200` |
  | a body with several media types | `createPet Request application/json` | `CreatePetRequestApplicationJson` |

  The media type is added only when more than one media type of that body has a schema. A name already
  taken (by a component key, its sanitized form, or an earlier operation schema) gets `2`, `3`, ...
  (`CreatePetRequest2`; after a status code `GetPetResponse2002`, as codegen suffixes a collision);
  components always keep their own names. "Earlier" is a
  fixed order: paths, response statuses, media types and `additionalOperations` methods by sorted key
  (not as written, so the numbers do not change with `serde_json/preserve_order`), `parameters` as
  listed, and per path its parameters, then each operation in the method order above. A path-level
  parameter that every operation of its path overrides (one with the same `name` and `in`) adds nothing;
  one that some operation still uses keeps its type. A schema that is only a `$ref` adds nothing (it
  already names a type).

  Also read: each response's `headers` (after its `content`; `Content-Type` is skipped, as the spec says
  it is ignored), each operation's `callbacks` (right after the path item that holds them) and, for 3.1+,
  top-level `webhooks` (after all paths; 3.0 has none and ignores the field):

  | Schema | Words | Type |
  |---|---|---|
  | header `X-Rate-Limit` of `getPet`'s `200` | `getPet Response 200 header X-Rate-Limit` | `GetPetResponse200HeaderXRateLimit` |
  | callback `onEvent` `{$request.body#/callbackUrl}` POST body of `subscribe` (no `operationId`) | `subscribe onEvent {$request.body#/callbackUrl} post Request` | `SubscribeOnEventRequestBodyCallbackUrlPostRequest` |
  | webhook `newPet` POST body (no `operationId`) | `newPet post Request` | `NewPetPostRequest` |

  A callback operation with an `operationId` is named from it, like any operation.

  Reference Objects are followed, so a `$ref` gives the same types as the inline form written at the
  place of use (names come from where it is used, so a component used twice gives two types). They are
  resolved against the document as written, before conversion: a parameter, request body, response,
  header, callback, path item or 3.2 media type (`components/mediaTypes`) that is a `$ref`, chains of
  them, and refs anywhere in the document (`#/paths/...`) or through the document's own URI. Beside a
  path item `$ref`, the item's own fields win over the referenced item's (the spec leaves the result
  undefined). A ref into another document is skipped (only the root document is read as OpenAPI).
  A ref that names nothing is `OpenApiError::UnresolvedReference`, and one that leads back to itself is
  `OpenApiError::ReferenceCycle`; both happen only under `Included`. A callback or path item reached
  again through its own chain of callbacks adds nothing, so recursive callbacks end. Each callback is
  read at most once, by where it is written: when the item or operation holding it is read again
  through another `$ref`, the callback adds nothing the second time. Callbacks that fan out to the same
  path item (`a` and `b` both naming `P1`, whose callbacks name `P2`, ...) are then read in time
  polynomial in the document's size, not exponential in its depth.

  A part that a `$ref` leads to (operation, path-level parameters, request body, response, parameter,
  header) is read once: each further use adds what the first read found, under its own words. A schema that
  several uses share is converted and parsed once, under the first of its names in the converted
  document, and the parsed model is cloned under the others, so the output is the same as reading each use. The
  model still holds one copy per use, so memory grows with uses times schema size. A document with an
  error in a schema is parsed again with every copy in place, so that each use reports it. So is one whose
  definitions stay raw JSON, with no parsed model to clone: under an unknown `$schema`, whose keywords are
  not checked at parse time, one definition that is no schema (`null`) leaves them all unparsed.

  A `paths` that is not an object is `OpenApiError::InvalidPaths`, a `webhooks` that is not an object
  `OpenApiError::InvalidWebhooks`; naming the setting under JSON Schema input is
  `OpenApiError::OperationSchemasWithoutOpenApi`.
  `openapi_schema` can name a hoisted schema (`CreatePetRequest`).
- **Error locations.** Parse errors (unknown fields, invalid keyword values, depth, metaschema) point into
  the OpenAPI document: `/components/schemas/Pet/...` and, for operation schemas,
  `/paths/~1pets/post/requestBody/content/application~1json/schema/...`. Inside a schema wrapped by
  `openapi_nullable_ref` the location has an extra `/anyOf/0`. Validation errors' `absoluteKeywordLocation`
  names the same places (`api.yaml#/components/schemas/Pet/properties/name/type`, not
  `#/definitions/Pet/...`): the parsed root keeps the conversion's origins (`JsonSchema::openapi`, not
  serialized) and the compiler maps each reference target's canonical URI through them, once, at compile
  time; validation itself is unchanged. A component with its own `$id` keeps its resource's URI. The
  `keywordLocation` (evaluation path) still follows the converted root (`/allOf/0/$ref/...`), and registry
  errors (an unresolvable `$ref`) still name the converted document; self-validating generated types embed
  the converted document, so their errors name it too.

### $id

Spec: [2020-12 core §8.2.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.1),
[2019-09 core §8.2.2](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.2),
[draft 7 core §8.2](https://json-schema.org/draft-07/draft-handrews-json-schema-01.html#rfc.section.8.2),
[draft 6 core §9.2](https://json-schema.org/draft-06/draft-wright-json-schema-01.html#rfc.section.9.2),
[draft 4 core §7.2](https://json-schema.org/draft-04/draft-zyp-json-schema-04.html#rfc.section.7.2)

An id declares a schema resource in the [registry](#schema-registry): it resolves against the enclosing
resource's base URI (RFC 3986) and becomes the base for relative `$ref`s inside it. Two schemas of one
document declaring the same resource URI are a `RegistryError::DuplicateId`. An `$id` in a data position (`enum`, `const`)
is not an identifier ([Schema registry](#schema-registry) covers unknown keywords).

| | Draft 4 | Draft 6, 7 | 2019-09, 2020-12 |
|---|---|---|---|
| Keyword | `id` | `$id` | `$id` |
| Fragment-only id (`"#foo"`) | plain-name anchor | plain-name anchor | not an anchor (`$anchor` is) |
| Beside `$ref` | ignored | ignored | applies |

- **Drafts 4 to 7: an id naming its own resource with a plain-name fragment is an anchor.** Inside the
  resource `x.json`, `"x.json#a"` (relative or absolute) names the location `x.json#a`, like `"#a"`
  (draft 4 core §7.2.2, draft 7 core §8.2 and §8.2.3), so it declares the anchor `a` in `x.json` and opens no
  second `x.json`; the base URI inside it stays `x.json`. Only the immediately enclosing resource counts:
  another URI opens that resource with the anchor, as before, and an empty fragment (`"x.json#"`), a JSON
  Pointer fragment, a node whose own `$schema` switches the draft (the parser reads it as an embedded
  resource) and every 2019-09 or 2020-12 `$id` still name the resource, so a second `x.json` is a
  `DuplicateId`. The draft-7 spec calls an id matching a base URI other than its parent's an open question;
  that case stays a `DuplicateId`.

**Draft 4's `id` is not normalised into `$id`.** The model's `id` field holds `$id`; draft 4's `id` stays
in `extensions` and round-trips as written. A draft-4 `$id` is an unknown keyword and declares nothing,
though the model keeps it in its field.
- Rewriting `id` into `$id` would make the two indistinguishable, so a draft-4 `$id` would declare what
  draft 4 does not. Moving a draft-4 `$id` into `extensions` instead would write the key twice on
  serialize.
- So every reader of an identifier asks for its draft's keyword through `JsonSchema::id_in(dialect)`:
  the registry, codegen's annotations and registry keys, bundling and dereferencing, and the CLI's list of
  documents a custom `$schema` may name.
- An embedded resource is named by the keyword of the draft that encloses it (2020-12 §9.3), as the
  registry opens it. Codegen's `id` annotation on a resource root is the identifier the registry opened it
  with, so a draft-4 resource inside a 2020-12 document is named by its `$id`.
- Schema generation's model is 2020-12: a draft-4 resource it keeps as written has its `id` moved into the
  `$id` field, and the converter writes it back as `id` for a draft-4 target. A `$id` that draft 4 ignores is
  held inert there (see Schema generation), so the two stay apart.

### $anchor and $dynamicAnchor

Spec: [2020-12 core §8.2.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.2),
[2019-09 core
§8.2.3](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.3)
(`$recursiveAnchor`
[§8.2.4.2.2](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.4.2.2)),
[draft 7 core §8.2.3](https://json-schema.org/draft-07/draft-handrews-json-schema-01.html#rfc.section.8.2.3)

The registry records each anchor in the resource it appears in, and a `$ref` whose fragment is not a JSON
Pointer (`"#foo"`, `"other.json#foo"`) resolves to it. Two schemas in one resource with the same anchor
are a `RegistryError::DuplicateAnchor`; the same name in two resources is fine. Neither keyword is a
model field: both stay in `extensions` and round-trip.

- **Drafts.** `$anchor` exists from 2019-09 and is read only where the draft defines it, so a `$anchor`
  in a draft-7 document is an unknown keyword, not an anchor. Drafts 4 to 7 express an anchor as a
  fragment-only id ([$id](#id)). A draft 4 to 7 resource inside a 2019-09 or later document is processed
  in its own dialect (§9.3.2), so the fragment of its own id names an anchor there too.
- **Anchor names** are percent-decoded, as a `$ref` fragment is before lookup, so `#%C3%A4` and `#ä`
  name the same anchor. An id fragment that does not decode to UTF-8 declares no anchor: no `$ref` could
  name it, and keeping it as written would collide with the fragment that decodes to the same text.
- **`$dynamicAnchor`** (2020-12 only) is also a plain anchor, as 2020-12 defines, and is kept separately
  per resource for `$dynamicRef`. The registry resolves `#name` in every resource that declares one, so
  the validator can compile each possible dynamic target ahead of time ([$ref](#ref)).
- **`$recursiveAnchor`** (2019-09 only) is a boolean, not a name; `true` on a resource root makes it a
  target of `$recursiveRef` ([$ref](#ref)).

### $ref

Spec: [2020-12 core §8.2.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.3) ([§8.2.3.1 `$ref`](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.3.1), [§8.2.3.2 `$dynamicRef`](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.3.2)), [2019-09 core §8.2.4](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.4) (`$recursiveRef`: [§8.2.4.2](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.4.2)), [draft 7 core §8.3](https://json-schema.org/draft-07/draft-handrews-json-schema-01.html#rfc.section.8.3), [draft 6 core §8](https://json-schema.org/draft-06/draft-wright-json-schema-01.html#rfc.section.8), [draft 4 core §7](https://json-schema.org/draft-04/draft-zyp-json-schema-04.html#rfc.section.7)

| | Draft 4 | Draft 6 | Draft 7 | 2019-09 | 2020-12 |
|---|---|---|---|---|---|
| Keywords beside `$ref` | ignored | ignored | ignored | evaluated | evaluated |
| `$id` beside `$ref` | ignored (`id`) | ignored | ignored | applies | applies |
| Dynamic reference | — | — | — | `$recursiveRef` + `$recursiveAnchor` | `$dynamicRef` + `$dynamicAnchor` |
| Definitions container | `definitions` | `definitions` | `definitions` | `$defs` | `$defs` |

**Resolution.** Every `$ref` in every reachable document is resolved once, when the [Schema
registry](#schema-registry) is built, against the base URI of the resource it appears in. Validator and
codegen share that result, so a dangling `$ref` or one that points at a non-schema (`#/properties`,
`#/required`, `#/title`, `#/patternProperties`) is a build error, never a run-time surprise. A JSON Pointer
may go anywhere a schema can be: typed keywords, keywords the model keeps raw (`not`, `if`), unknown keywords
(`#/components/schemas/A`) and data keywords (`#/examples/0`). A raw target is parsed once and kept by the
registry.

**Lenient `$ref` spelling.** A `$ref` is read as an RFC 3986 URI reference whose fragment is an RFC 6901
JSON Pointer, nothing else. Generators in the wild accept six non-standard spellings; only the first can be
read without guessing, so only it has a setting (Todd, 2026-12-20, #778):

| Form | Example | Read |
|---|---|---|
| 1. characters a URI may not hold there | `#/$defs/Line Item`, `my defs.json`, `#/$defs/A<B>`, `#/$defs/List[Item]` | with `lenient_refs`: percent-encoded (`Line%20Item`) |
| 2. unescaped `/` in a key | `#/$defs/a/b` for the key `a/b` | error: did you mean `#/$defs/a~1b`? |
| 3. fragment without its leading `/` | `#definitions/x` | error: did you mean `#/definitions/x`? |
| 4. `#/` for a document's root | `b.json#/` | error: did you mean `b.json`? |
| 5. `/` before the `#` | `a.json/#/x` | error: did you mean `a.json#/x`? |
| 6. an empty pointer token | `#/definitions//k` | error: did you mean `#/definitions/k`? |

- **Form 1.** `lenient_refs` (`--jss-lenient-refs`, the macro's `lenient_refs = true`, the toggle in both
  playgrounds) percent-encodes ASCII characters a URI may not hold (space, `<`, `>`, `"`, `{`, `}`, `|`, `\`,
  `^`, `` ` ``, and `[` and `]` outside the authority, where only an IP address holds them), and only when the
  strict reading fails, so a valid reference is never read twice and strict resolution costs nothing more.
  Without the setting the `RefNeedsEncoding` error names it and shows the encoded reference. The setting is
  recorded in the root's dialect settings, so loaded documents follow it.
- **One reading.** Whatever resolves a written `$ref` again (moving embedded documents, bundling, an `OpenAPI`
  document's references to itself) goes through the registry's own `resolve_ref`; a strict second reading
  would lose the lenient ones silently.
- **Output needs no setting.** `bundle` and `canonicalize` write a lenient `$ref` percent-encoded, so a strict
  reader resolves what they write, and in the canonical form one meaning has one spelling. That covers
  `contentSchema` and the unknown keywords a `$ref` enters (see *Bundling*). The value of `enum`, `const`,
  `default` or `examples` is never rewritten, since it is an instance too, so a lenient `$ref` inside one stays
  as written.
- **Forms 2 to 6** are never accepted: each is a valid reference to another place (or an anchor), and
  guessing would resolve some to the wrong schema. When such a `$ref` fails, the error adds "did you mean
  …?" with the standard spelling. The hint names a schema that exists in the loaded document. A document that
  is not loaded may be of any draft, and the draft says how a fragment is spelled, so there only form 5 has a
  hint, with the fragment as written. A hint walks the pointer, never the document, since a
  schema can hold thousands of failing references. It joins at most 32 tokens into one key, which keeps the
  walk linear in the reference's length.
- Each front end names its own fix in the message: the library's `set JsonSchemaSettings::lenient_refs`
  becomes "rerun with --jss-lenient-refs" in the CLI, "add `lenient_refs = true`" in the macro, and the
  toggle in the playgrounds (`diagnostics::spell_fixes`); likewise for `lenient_booleans`. The home page's demo
  has no Settings panel, so its message sends the reader to the full playground.
- **`lint` takes these flags** so a schema's flags work on every command that reads it, but they change no
  finding: lint reads a `$ref` leniently as it is and refuses no value.

**Siblings.** The registry follows the draft: in drafts 4–7 a sibling `$id` does not move the base URI. The
validator follows the dialect's `ref_siblings`, which `JsonSchemaSettings::ref_siblings` overrides; evaluating
siblings in drafts 4–7 is an opt-in divergence for schemas written against later drafts' habits.

**Validator.** The target is compiled into a node once and evaluated in place beside the other keywords (alone
in drafts 4–7). A chain or loop that re-enters the same target at the same instance location fails that branch
with `RefCycle` instead of overflowing (see [Validator](#validator)).

**Codegen.** A `$ref` with only annotations beside it (any `$ref` in drafts 4–7) is its target's type; with
assertions beside it, it is a conjunction of the target and its siblings, like `allOf`. A loop of bare `$ref`s
with no other keywords (`A` → `B` → `A`) constrains nothing and becomes `serde_json::Value`. A `$ref` that
does not resolve is a `CodeGenError`, never a silent `serde_json::Value`, so a typo cannot widen a field's
type. Recursion handling and naming: see [Codegen](#codegen).

**Dynamic references.** `$dynamicRef` (2020-12) and `$recursiveRef` (2019-09) first resolve like `$ref` (the
initial target). Only when that target declares the matching `$dynamicAnchor` (the "bookend"), or has
`$recursiveAnchor: true`, does the validator resolve at run time to the outermost resource in the dynamic
scope that declares it; otherwise the reference is a plain `$ref`.

- The dynamic scope (the stack of resources entered) is tracked only when a schema uses such a reference, so
  schemas without one pay nothing.
- Run time resolves no URIs: the registry resolves `#name` in every resource that declares a `$dynamicAnchor`
  and `#` in every resource with `$recursiveAnchor`, and the compiled validator keeps a `(resource, anchor) →
  node` table.
- Codegen does not read dynamic references; schema generation rewrites them like `$ref` when inlining.

**Dynamic references across drafts.** Each consumer reads a keyword in the dialect of the resource that holds it:

- In 2020-12, `$recursiveRef` and `$recursiveAnchor` are unknown keywords. Its metaschema still checks their
  syntax (marked deprecated), but no 2020-12 vocabulary defines them. So a 2020-12 `$recursiveRef` never
  resolves or applies (even one that resolves to nothing or is not a string), its `$recursiveAnchor` never
  extends the dynamic scope, both are annotations, dereferencing keeps them as written and strict parsing
  rejects them. Likewise `$dynamicRef` / `$dynamicAnchor` are unknown in 2019-09.
- A 2019-09 resource embedded in a 2020-12 document keeps both its keywords.
- A 2019-09 `$recursiveRef` whose target is a 2020-12 (or draft 4–7) resource with `$recursiveAnchor: true` is
  static, and such a resource never becomes the outermost anchor in the dynamic scope.

### $defs

Spec: [2020-12 core §8.2.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.4), [2019-09 core §8.2.5](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.5), [draft 7 validation §9](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.9), [draft 6 validation §7.1](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.7.1), [draft 4 validation §5.5.7](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.7)

- **Containers only.** `$defs` and `definitions` have no validation effect; the validator reads an entry only
  when a `$ref` reaches it.
- **Both are kept in every draft, never converted.** `definitions` stays known in 2019-09 and 2020-12 (their
  metaschemas keep it for compatibility); `$defs` is an unknown keyword before 2019-09, so strict parsing of a
  draft 4–7 schema rejects it. A `$ref` pointer names its container (`#/$defs/…` or `#/definitions/…`) and is
  followed as written, whatever the draft. Normalising one into the other would break round-trip and every
  pointer into the renamed container.
- **Codegen emits every root entry**, referenced or not, so a type reachable only through `$defs` still gets a
  Rust type. The entry key is the strongest name proposal for its type, ahead of `title` or a property key. An
  entry that is only a `$ref` (an alias) is its target's type, so no alias item is emitted.

### $comment

Spec: [2020-12 core §8.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.3),
[2019-09 core §8.3](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.3),
[draft 7 core §9](https://json-schema.org/draft-07/draft-handrews-json-schema-01.html#rfc.section.9)

Parsed, stored and serialized (round-trip); no effect on validation and never collected as an annotation,
as the spec requires.
- **Not emitted into generated code.** The spec says implementations must not present it to end users,
  and generated rustdoc is read by users of the types; `description` is the documentation keyword.
  Most implementations parse and keep it without emitting it; jsonschema2pojo emits it as Javadoc, which
  this rule argues against.
- **Drafts.** Defined from draft 7. Drafts 4 and 6 do not define it, so there it is an unknown keyword:
  ignored when lenient, rejected by strict parsing.

### Schema registry

Spec: [2020-12 core §9](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9) (loading [§9.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.1), bundling [§9.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.3), non-schemas [§9.4.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.4.2)), [§8.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2)

One `Registry` resolves every reference, for the validator, codegen, bundling, dereferencing and
canonicalisation alike, so they cannot disagree on what a `$ref` means. Schema generation reuses its URI
parsing and resolution to place schema resources (see [Schema generation (reverse
codegen)](#schema-generation-reverse-codegen)). Competitor behaviour cited below comes from `research/`; the
library crates depend on no competitor code ([Crates](#crates)).

- **Built once, immutable.** Building loops: discover a document, resolve its `$ref`s, load a document a
  `$ref` names that is not known yet, repeat. Nothing is fetched after the build, so validation never does I/O
  and every reference error is known up front.
- **The typed model is the document store.** It keeps every key (unknown ones in `extensions`), so the
  registry holds no second raw `Value` copy.
- **Iterative.** Discovery and resolution use explicit stacks and a FIFO queue (see
  [Principles](#principles)); pointer paths are kept in a parent-linked arena and turned into strings only for
  resources and anchors.

- **Wrong-typed keywords it reads are errors.** A keyword the registry reads to name or find schemas
  (the draft's id keyword, `$schema`, `$anchor`, `$dynamicAnchor`, `$recursiveAnchor`, `$ref`,
  `$dynamicRef`, `$recursiveRef`) holding a value of the wrong type (`"$id": 5`) is a
  `RegistryError::InvalidKeywordValue` with its location and expected type, not a keyword ignored. Parsing
  already refuses such a value; a model read with serde's `Deserialize` or built in code can hold one in
  `extensions`. Only keywords the node's draft defines are checked ([Keyword values](#keyword-values)), at
  schema positions of the documents the build walks: a node reached only through keywords the parent's
  dialect defines with their vocabulary in force. The typed model reads `$defs`, `definitions`,
  `properties` and the applicators into schema fields in every draft, so an object under draft 7's `$defs`,
  or under `properties` with the applicator vocabulary out of force, is data and is not checked, nor is
  anything under it. Draft 7 ignores `$ref` siblings, yet a wrong-typed id beside `$ref`
  (`{"$ref": "#", "$id": 5}`) is an error on both read paths, as the parser already refuses it.

#### Discovery

Schema positions are the typed keywords plus, among unknown keys, those the resource's dialect keyword table
marks as holding subschemas. An unknown keyword or a data keyword (`enum`, `const`, `examples`, `default`) is
not a schema position, so an `$id` or `$anchor` inside it declares nothing (official suite
`unknownKeyword.json`, `optional/id.json`, `optional/non-schemas.json`).

#### Schemas inside unknown keywords

2020-12 core §9.4.2 leaves a location inside an unknown keyword undefined, yet OpenAPI 3.1's
`components/schemas` and any custom definitions path (schema generation's `definitions_path`) keep schemas
there and reach them by `$ref`.

**The rule reads content only.** Inside an unknown keyword:

- an object with at least one keyword its dialect defines (an id keyword, `$anchor` / `$dynamicAnchor` where
  the dialect has them, but not a draft-4 `$id`) is a schema. Inside it every keyword keeps its meaning:
  subschema keywords hold schemas, data keywords hold data that is never entered, and its own unknown keywords
  are classified again by this rule;
- any other object, and any array, is a container whose values are classified;
- `const` and `examples` in draft 4, which defines neither, are unknown keywords like any other, but a `$ref`
  into an `examples` list reads only the item it enters (a `const` list is read whole);
- the target of a `$ref` is always a schema whatever its content, so `{}` is a usable target;
- a value of the wrong kind for its keyword (`"allOf": {"title": …}`) holds no schemas but the entries a
  `$ref` leads into. The first `$ref` that names one or passes through it discovers it, so its `$id` is the
  base of the `$ref`s below it whichever `$ref` comes first;
- in data (the value of `title` or `type`, or a map entry with such a name) an object with an id is a schema
  once a `$ref` names it or passes through it, for the same reason: otherwise a `$ref` to it and one below it
  (`#/x/type` and `#/x/type/allOf/0`) read the same inner `$ref` against two bases, which one bundle cannot
  hold. This holds outside unknown keywords too. Data without an id stays data on the way to a target.
  Rejected: reading data by content like an unknown keyword, which makes `default/properties` a map of schemas
  and breaks a `$ref` that names it;
- below `enum`, `const`, `default` and `examples` an id counts only in the object a `$ref` names itself. Their
  content is instances, where an `$id` is an ordinary property: two examples may share one, or repeat the
  root's. The limit goes by name, so it also covers a map entry with one of these names, at any depth in data:
  a `$ref` to `#/x/default` reads the entry against its own id, and one to `#/x/default/allOf/0` against the
  base around it.

Because only content is read, the registry is the same whichever `$ref` reached the keyword and in whatever
order (`#/x/A/x-foo/enum/0` makes `A` a schema because `A` has `properties`, and `A`'s `const` stays data).

**Dialect.** A schema there is parsed as discovery reads it, as it would be under `$defs`: one whose id opens a
resource in its own `$schema`'s dialect (2020-12 core §8.1.1), any other in the dialect of the resource it is
in, and each resource embedded in it in its own. So a draft-04 resource under OpenAPI 3.1's
`components/schemas` keeps draft 4's boolean `exclusiveMinimum`. A `$schema` beside no id opens nothing and
names nothing, there as under `$defs`.

**When.** The first `$ref` whose pointer enters an unknown keyword classifies that keyword's whole subtree
once and discovers every schema in it, as for `$defs`: ids, anchors and dynamic anchors see each other, an id
opens its resource for the `$ref`s under it, collisions are `DuplicateId` / `DuplicateAnchor`, and a dangling
`$ref` there is reported. Classifying on first entry, not every unknown keyword up front, keeps extension data
no `$ref` reaches (`x-*` annotations) from declaring resources or failing the build. So an entry named only by
`$id`, in a keyword no pointer ever enters, does not resolve. A pointer walk keeps each object's verdict per
dialect, so many `$ref`s through one large unknown keyword do not rescan it.

**Order.** A `$ref` to a URI no resource has yet waits until every `$ref` of the documents at hand is
resolved, since a pointer `$ref` among them may still enter the keyword that declares it. Waiting `$ref`s are
then taken back one at a time, each followed by the `$ref`s it brings, and only then is a document loaded for
one. One whose document cannot be loaded (not given, not retrievable, not parseable) is parked: it resolves
when a resource with its URI appears later, and is reported only once nothing else is left. So a `$ref` by
`$id` into an unknown keyword resolves in any order, as long as some pointer `$ref` the build reaches enters
that keyword. Each `$ref` is deferred, parked and reported at most once, and parked ones are indexed by URI,
so the cost stays linear. An `$id` that a pointer `$ref` in the documents at hand entered wins over a document
the builder or retriever has for the same URI, which is then never loaded.

A `$ref` to an anchor its resource does not declare yet (`#x`) is parked the same way, so it too resolves
whether the entering pointer `$ref` comes before or after it.

**Known order dependence.** When the entering pointer `$ref` sits in a given document *and* another given
document declares the same URI with another schema, the result depends on order: a `$ref` by `$id` taken back
first loads the other document, and the `$id` entered afterwards is a `DifferingCopies`; in the other order the
`$id` wins. Removing this needs a rule for which source wins when one loaded document would shadow another (two
documents can each declare the other's URI), so it is accepted. A retrieved document does not have it: given
documents are loaded first, so both orders give `DifferingCopies`. [Loading](#loading) lists the order dependences
that copies of one schema have. Rejected:

- re-checking parked `$ref`s in rounds until none resolves: quadratic on chains;
- loading given documents in a fixed order by URI: trades order dependence for dependence on URI spelling;
- rules keyed on the `$ref` path (an object is a schema when the pointer leaves it through a keyword, or a
  target's siblings are schemas): the same document gave different registries for different `$ref`s or orders
  (data promoted to schemas, spurious `DuplicateId`);
- reading the first entry the walk passes as a schema: makes `components/schemas` a schema and `schemas/A` an
  unknown keyword, the case this exists for.

**What the rule accepts in OpenAPI.** An entry named like a keyword (`components/schemas/items`) makes its map
a schema, so `items` is its subschema and the other entries are its unknown keywords, classified again: every
entry still comes out a schema, `items: {}` included. OpenAPI objects that carry a JSON Schema keyword name (a
Response's `description`, a Parameter's `required`) read as schemas too; harmless, since they declare no id or
anchor and their nested `schema` / `content` are unknown keywords, classified in turn. The one misreading is
an OpenAPI `example` (singular) whose value has keywords; it matters only if that value declares an id or
anchor.

#### Resource URIs

- **Normalised.** A resource URI is absolute, fragment-free and in RFC 3986 §6.2.2 normal form (scheme and
  host case, percent-escape case, unreserved decoding, dot segments, default port, IPv6), through the
  `fluent-uri` crate, so two spellings of one identifier are one resource. IRIs (RFC 3987) are accepted. Any
  scheme works, URNs included; a relative-path `$ref` against a base with no hierarchical path (`urn:…`) does
  not resolve, a fragment-only one does.
- **No `fluent-uri` type in the public API.** `Retrieve::retrieve` and `Registry::base_uri` take and give the
  normalised URI as `&str`, so a `fluent-uri` release cannot force a breaking release here.
- **Default base.** A root without a retrieval URI gets `json-schema:///` (`DEFAULT_BASE_URI`).
- **A document can have two URIs.** A root `$id` that differs from the retrieval URI makes a second resource
  for the same location, and the retrieval URI stays a URI of it (2020-12 core §9.1.2: a schema may have
  several URIs; RFC 3986 §3.5: a fragment is read in the retrieved representation, whichever URI named it). So
  `e.json#a` and `<root $id>#a` reach one schema. An anchor of a resource nested under its own `$id` is not
  found through the outer document's URI.
- **An embedded resource is read in its own dialect** (2020-12 core §9.3.2), including which id fragments
  declare anchors; see [$anchor and $dynamicAnchor](#anchor-and-dynamicanchor). This is what lets a bundle
  keep a draft 4–7 anchor inside a 2020-12 root.
- **Collisions.** The same URI at two locations of one document is `DuplicateId`; in two documents, a
  retrieval URI included, it is two copies of one schema (see *Copies* in [Loading](#loading)). The same anchor
  twice in one resource is `DuplicateAnchor`.

#### Loading

A URI no resource has is looked up, in order, in:

1. the parsed documents given to the builder, by retrieval URI and root `$id`;
2. the embedded standard metaschemas (every draft's, with their vocabulary metaschemas);
3. the raw documents given to the builder, by URI;
4. the `$id`s embedded in the given documents, parsed or raw;
5. the `Retrieve`r.

- **Embedded `$id`s of given documents.** The caller handed these documents over, so a schema in one is used
  before anything is fetched. Each step runs for every waiting `$ref` before the next one starts, so which
  document answers does not depend on the order of the `$ref`s. An embedded schema may refer to one embedded in a
  further document; its document is discovered whole and its `$ref`s go through the same steps.
- **What counts as an embedded `$id`** is what discovery opens a resource for: the search runs discovery itself on
  each document, so every draft's rules hold (draft 4 `id`, an id beside a draft 4–7 `$ref`, data keywords, unknown
  keywords, a nested `$schema`, relative ids). A second reader of ids would drift from it.
- **The search is lazy and linear.** It starts at the first URI steps 1 to 3 do not have, reads each document
  once per inherited draft, and codegen shares the result between the registries of all its inputs. A build whose
  `$ref`s all resolve earlier pays nothing, unless one names a URI that two documents have (see *Copies*).
- **Copies.** Vendored files often each hold a copy of one shared schema. Copies are the same when their JSON is
  equal, they are read in the same draft and their references name the same URIs; the spelling of the id and of
  `$schema` is left out, since `item` and `https://example.com/item` name one URI. Equal JSON in two drafts is not the
  same schema: draft 7 ignores what is beside a `$ref`, 2020-12 does not. Nor is equal JSON under two base URIs, when
  a relative reference in it names another URI under each: a document's root `$id` replaces its retrieval URI as the
  base. The URIs the references give are compared, not the bases, so a copy without relative references may have any
  base. Copies that differ are `DifferingCopies`, naming both documents, but only when a `$ref` needs the URI: a file
  nobody asks about must not fail a build. A `$ref` inside a copy to its own URI stays in that copy. A URI counts
  however a document has it: as an embedded `$id`, its root `$id` or its retrieval URI.
  Rejected: the first document given wins, which makes the meaning of a schema depend on argument order.
- **Copies are compared once every `$ref` is resolved**, so neither the order of the `$ref`s nor that of the documents
  decides whether two are compared. Compared are the loaded documents, given or retrieved, and these given documents
  that no `$ref` loaded: all of them when embedded `$id`s were searched, else only those whose retrieval URI (or, when
  parsed, root `$id`) a `$ref` names. When several documents hold equal copies, the one whose URI sorts first is loaded.
- **Accepted: what a copy is not compared with.** Each of these uses the loaded schema without an error:
  - a differing copy embedded in a given document that is not loaded, when every `$ref` resolves without a search.
    Finding it means reading every given document in every build. A document given as JSON is not read either, so its
    root `$id` is such a copy;
  - a given document that is not loaded, for a `$ref` to a schema of the `$ref`'s own document;
  - a document the `Retrieve`r has for a URI that a loaded document declares. It is never fetched, so of two
    such documents that declare each other's URI, the one the first `$ref` names is used;
  - a standard metaschema, for a `$ref` to its URI after a document that declares the URI was loaded. After the
    metaschema was loaded, a differing copy is an error only once its document is loaded too.
- **Accepted: which copy is loaded can depend on the order of the `$ref`s.** Only the document a copy is loaded from
  brings its other schemas and `$ref`s. Example: D3 embeds `i1` and an `i0` that differs from the root's; D4 embeds an
  equal `i1`, and `i2`. `$ref`s `[i1, i2]` load D3 for `i1` and fail on `i0`; `[i2, i1]` load D4 for `i2`, find `i1`
  there, and build. In the same way a given document that a `$ref` names is not loaded when an equal copy of it already
  is, so an error elsewhere in it shows in one order only; and a build with several errors can report other ones.
  Loading every document that holds a copy would remove this, at the cost of failing builds on files no `$ref` needs.

- **Offline by default.** The default `OfflineRetriever` retrieves nothing, so an unknown external URI is a
  typed error. `FileRetriever` and `HttpRetriever` exist but are used only when a caller passes one.
- **Files are sandboxed** to a root (after resolving symlinks and `..`), because the proc-macro and the CLI
  read files a schema names, and a schema must not read arbitrary files on the generating machine.
- **Network is opt-in** (cargo feature `http`, off by default; see [README](README.md#cargo-features)),
  because retrieving a URL lets the schema make requests from the machine. No size or time caps beyond
  `reqwest`'s defaults (see [Principles](#principles)).
- **Parsed documents are borrowed**, not parsed again, and are reached by retrieval URI and by root `$id` (two
  that claim one URI are copies, see above). Codegen hands every input schema to every other input's
  registry, so each registry sees the same schema objects. A parsed document is discovered only when a `$ref`
  reaches it.
- **Draft of a loaded document.** It is parsed with the builder's settings; without `$schema` it takes the
  referencing resource's draft.
  It is read as JSON Schema, except an OpenAPI document under a root read from OpenAPI
  ([OpenAPI input](#openapi-input)).
- **Parsed from the owned `Value`, never a copy.** A given document is moved out of the builder (each URI is
  fetched once). With a copy, the given value, the copy and the parsed model were alive at once, which
  measurably raised peak memory on schemas with many loaded documents
  ([#57](https://github.com/goddtriffin/json-schema-rs/issues/57)).

#### Asynchronous retrieval

Cargo feature `async`, off by default: `RegistryBuilder::async_retriever` and `build_async`.

- **Rounds over the synchronous build.** Each round runs `build` with an in-memory retriever that serves the
  documents fetched so far and records every URI it lacks. When a round asks for nothing new, its result is
  returned; otherwise the new URIs are fetched concurrently and the next round runs. A failed fetch is served
  as that same `RetrieveError`, so the final round *is* `build` with a retriever that returns what the
  asynchronous one did: errors, dialects (a custom `$schema` metaschema is fetched like any document) and
  resolution cannot differ.
- **Each round searches the given documents again** for embedded `$id`s when it needs them, since a round is a
  build of its own. Reusing the search would save CPU next to network latency.
- **Rejected: a builder that suspends mid-walk** at each missing document. It would make every discovery step
  resumable for one path. Rounds cost one rebuild per level of the reference chain between remote documents:
  CPU next to the network latency they wait on, and the synchronous `build` stays untouched.
- **No new dependencies, no runtime.** `AsyncRetrieve::retrieve` returns a boxed `Send` future
  (`RetrieveFuture`), so the trait is object-safe without `async-trait`, and the concurrent join is a small
  `poll_fn` loop rather than a `futures` dependency. `build_async`'s future is `Send`, so it can be spawned on
  a multi-threaded runtime.
- **Not offered: a built-in async HTTP retriever**, because it would choose a runtime and HTTP stack for the
  user, and wrapping their own client is a few lines. Not on the CLI or the macro: both run synchronously (the
  macro runs inside rustc).

#### Cross-document `$ref`

Codegen resolves every `$ref` through each input schema's registry, so a reference to another document follows
RFC 3986 against the referrer's base URI (the input's retrieval URI, or its `$id`).

- **Inputs see each other offline.** Each input is given to every other input's registry as a parsed document,
  reachable by retrieval URI and by root `$id`: two SchemaStore files that refer to each other by absolute
  `https://` `$id` resolve with no retrieval when both are inputs. An `$id` embedded anywhere in an input is
  reached too, by the validator's own lookup ([Loading](#loading)), so codegen and validation cannot disagree.
- **Other documents** go, last of all, to the input's `Retrieve`r, behind a cache shared by all of a generation's
  registries, so each URI is retrieved once.
- **One type per shared schema.** Types from another document go through the same build, naming and dedup
  passes as local ones: a type two inputs use is one item in the shared buffer under dedup; a retrieved
  document used by one input is generated in that input's buffer; with dedup disabled each input keeps its own
  copy.
- **Sources are explicit per entry point.** The library retrieves nothing unless given a retriever. The CLI
  gives each input file its `file:` URI, reads other files only inside `--file-root` (default: the current
  directory), and fetches `http:` / `https:` only with `--allow-remote-refs`. These two flags carry no `jss-`
  / `cgs-` prefix because they configure the retriever, not `JsonSchemaSettings` or `CodeGenSettings`. The
  macro reads only inside `CARGO_MANIFEST_DIR` and never uses the network.
- **Why this policy.** It follows datamodel-code-generator: resolve against `$id`, read local files, fetch
  remote only on opt-in. Generators that fetch files and HTTP by default (quicktype,
  json-schema-to-typescript) let a schema make requests at build time; those that resolve against the file
  path and ignore `$id` (go-jsonschema, jsonschema2pojo) break schemas that refer to each other by `$id`.

#### Errors

- **Every problem, one error each** (see [Principles](#principles)). The builder's own URIs are checked first
  and, when any is invalid, are the only errors; otherwise discovery and resolution record each problem and
  carry on: a duplicate `$id` gets its own resource (its anchors and relative `$ref`s stay its own) while the
  URI keeps naming the first; a duplicate anchor keeps the first location; an invalid `$id` leaves its
  subschema in the parent resource; an unsupported vocabulary leaves the dialect without it; an unresolved
  `$ref` is left out.
- **Located.** `UnresolvableRef` / `RefTargetNotSchema` carry the JSON Pointer of the schema holding the
  `$ref`, so the same dangling `$ref` written twice is two errors. Building that pointer for every `$ref`
  during discovery measurably slowed `$ref`-heavy builds, so discovery records each `$ref`'s walk position,
  and a failing `$ref`'s pointer is rebuilt by replaying its document walk.
- **Ordered like the walk.** `$ref`s resolve in discovery order, so errors come as the root document's
  problems, then each `$ref`'s, each loaded document's where it is loaded, and last each `$ref` whose document
  could not be loaded. Exact duplicates (a schema discovered through the typed model and again as a raw
  target) are dropped; a document that fails to load is tried once and every `$ref` into it reports that
  failure.
- **Ids are checked whole, fragment included, in every draft**, since every draft's metaschema makes an id a
  `uri-reference`: `#a b` and `#a%zz` are `InvalidUri` even in 2019-09 and later, where a fragment declares
  nothing, while `#ä` is a valid IRI reference. An id that a draft 4–7 `$ref` beside it makes ignored is not
  checked; the official suite has no case either way.
- No limits on document count, size or `$ref` hops.
- **Retrieval errors are typed.** `RetrieveError` has one variant per reason the built-in retrievers give
  (`OutsideFileRoot`, `Io` with its `io::ErrorKind`, `Http` with its status, `NotJson`, ...) plus `NotFound`
  and `Other` for a caller's own, and
  `RegistryError::Retrieve` carries it whole, so a caller (the CLI's `--file-root` hint) matches the reason,
  never the message. Underlying errors are kept as messages, not as `io::Error` or `reqwest::Error`, so it
  stays `Clone` and `Eq`: the codegen cache and the asynchronous rounds hand the same failure to every
  registry that asks. `RetrieveError` and `RegistryError` are `#[non_exhaustive]` (their variants are not), so
  a new reason is not a breaking change and a caller's retriever still builds the variants.

#### Bundling

Spec: [2020-12 core §9.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.3)

`Registry::bundle()` (CLI `bundle`) writes one document holding the root and every document its references
reach, each embedded whole under the root's `$defs` (`definitions` before 2019-09), keyed and identified by
its root URI. It reads the built registry instead of re-resolving, so the bundle is exactly the set of
documents the validator uses.

- **References stay as written** (§9.3.1), except a lenient one (see *Lenient `$ref` spelling*), one from a
  loaded OpenAPI document back into the root (see *Loaded OpenAPI documents*), one to a keyword beside a draft
  3–7 root `$ref` (below) and one by a stale URI: a reference by retrieval URI to a document whose root `$id`
  names it otherwise becomes that `$id`, since the bundle has no resource at the retrieval URI. The rewrite
  resolves against the resource the registry entered there, so a draft-4 `$id` moves no base. It touches only
  the keywords the resource's dialect defines (`$ref` everywhere, `$recursiveRef` in 2019-09, `$dynamicRef` in
  2020-12).
- **Only what the registry read as a reference is one.** Outside the schema positions an object with a `$ref`
  may be plain data, even with the text of a reference elsewhere, so its position decides: the registry keeps
  the pointer of each unknown keyword a `$ref` entered (outermost only, since entering one discovers all of
  it), of each schema a `$ref` leads to in a data keyword (the value it names, and an object with an id it
  passes through), and of each entry one leads into in a value of the wrong kind for its keyword (`{"allOf": {...}}`),
  and only there are references rewritten. The walk follows those pointers as a tree, so it stays linear, and
  skips every other unknown keyword. A schema's `enum`, `const`, `default` and `examples` values are kept even
  where a `$ref` names one: they are instances, and rewriting one would change what it accepts or documents.
  So no object a `$ref` only passes through there is a schema: the bundle could not carry its base. The cost
  is that a `$ref` into one may not resolve in the bundle. Rejected: keeping the pointer of every reference
  found, which grows with each schema in a large `components/schemas`.
- **A map whose entries have keyword names holds no instances.** Under an unknown keyword the content rule reads
  `{"default": {"$ref": ...}, "enum": {"$ref": ...}}` as a schema, but it is as likely a map of schemas (an
  OpenAPI `responses` has a `default` entry). It is taken for a map when no `$ref` names the object itself and
  every keyword in it has an object or boolean value; the entries a `$ref` names are then rewritten as schemas
  and the rest is kept. Any other keyword value (`"type": "object"`), or a `$ref` to the object, makes it a
  schema. The same rule reads each entry, so a schema named `default` keeps its own `enum` values.
- **Copies of one `$id`.** Two documents may each hold their own schema for one `$id` (see *Copies* in
  [Loading](#loading)), but one bundle may not. The first keeps the URI; each further one gets `?copy=2`, `?copy=3`,
  ..., and the references that reach it are rewritten. Refusing would lose a set of documents that validates.
- **Relative ids.** An embedded `$id` is written relative to the root's base when they share scheme and
  authority, so a bundle of local files names no absolute path and reads the same wherever it moves. Cost: a
  root without `$id` takes its base from wherever the bundle is read, so a reference from an embedded document
  back to the root expects the bundle where the root was.
- **Strict URI references out.** Every `$id`, `$defs` key and rewritten reference the bundle writes is
  computed from the normalised IRI, then has each non-ASCII character percent-encoded as upper-case UTF-8
  (`%C3%BC.json` for `ü.json`, `%c3%bc.json` or `%C3%BC.json`). `$id` and `$ref` are `uri-reference`s in every
  metaschema, and normalisation decodes the author's encoding, so writing the IRI would emit a spelling a
  strict consumer rejects and the author never wrote. The registry normalises it back, so the bundle resolves.
  The key equals the `$id` so an entry has one spelling; a pointer to it encodes the `%`
  (`#/$defs/%25C3%25BC.json`). References kept as written keep the author's spelling.
- **Other drafts.** An embedded document of another draft gets its `$schema`, and both `id` and `$id` when the
  drafts name a resource with different keywords, so either reader finds it.
- **Draft 4–7 root anchors.** A draft 4–7 document whose root id has a path and a plain-name fragment
  (`x.json#a`) keeps the anchor in its own draft's id keyword, and in the root's id keyword only when the root
  is draft 4–7 too (2019-09 and later forbid a non-empty `$id` fragment, 2020-12 core §8.2.1). So a draft-4
  document in a 2020-12 root becomes `"$id": "x.json", "id": "x.json#a"`. Rejected: `$anchor` beside a
  fragment-free `$id`, which is no keyword of the embedded document's draft, so no draft 4–7 reader would see
  it. The anchor is percent-encoded like the rest of the id; the registry decodes id and `$ref` fragments
  alike, so `#ä` and `#%C3%A4` name one anchor. A fragment that declares no anchor (2019-09+ `$id`, an id
  ignored beside a draft 4–7 `$ref`, one not decoding to UTF-8 such as `#%FF`) is dropped. `#%FF` declares
  none because no `$ref` can name it, and keeping it would collide with `#%25FF`.
- **Draft 3–7 root with `$ref`.** It ignores what is beside it, the `$id` and the `definitions` that hold the
  embedded documents included, so the `$ref` moves into `allOf` (`extends` in draft 3): same verdict, error
  locations gain `/allOf/0`. The other siblings must stay ignored: they are dropped, or, when needed, become
  a schema of their own in `definitions`, which applies to nothing yet reads as before (same base URI, anchors
  and nested ids; their ignored `$id` goes), and a JSON Pointer into them gains its place:

  ```
  {"$ref": "#/allOf/0", "allOf": [{"type": "string"}]}
  {"allOf": [{"$ref": "#/definitions/ref-siblings/allOf/0"}],
   "definitions": {"ref-siblings": {"allOf": [{"type": "string"}]}, …}}
  ```

  They are needed when a reference in use leads into one, or when one of theirs leads into an unknown keyword
  (or another value only a `$ref` makes a schema): `"$ref": "#foo"` finds `foo` in `definitions/b/x-u` only
  because `properties` holds a pointer into `x-u`. The second rule does not ask whether another reference
  enters the same value, or whether its ids are used: that may keep siblings nothing needs, which costs size.
  A reference is in use unless it is beside a root `$ref` whose siblings are not needed. A document keeps all
  of them or none: which nested ids and anchors the registry knows can depend on the references in any of them
  (*Schemas inside unknown keywords*).
  `definitions` stays where it is, and so do the references into it. Rejected: leaving the root document as it
  is, since a reader that ignores every sibling of `$ref` does not see the embedded documents.
- **Boolean documents** become `{"$id": …}` or `{"$id": …, "not": {}}`.
- **2019-09+ document with root `$ref` in a draft 4–7 root.** The root's draft reads the embedded object
  first and ignores every sibling of its `$ref`, the `$id` and `$schema` that make it a resource included, so
  the `$ref` is appended to `allOf` and the siblings stay. In the document's own draft `$ref` applies in place
  like an `allOf` entry, so verdicts and annotations (`unevaluated*`) are unchanged; appending keeps the
  indexes of an existing `allOf`. Rejected: failing `bundle`, since the rewrite is exact.
- **Not embedded:** the standard metaschemas (built into the library), and a custom metaschema named only by
  `$schema`, since `$schema` is not a reference the bundle may rewrite and a reader needs it as a resource.

#### Dereferencing

`Registry::dereference()` (CLI `dereference`) writes the root with every reference replaced by its target, for
tools that do not resolve references (code generators, form builders, documentation), as
`@apidevtools/json-schema-ref-parser` and jsonschema-rs do. It reads the built registry, in one explicit-stack
walk. **Contract:** a registry built from the output gives every instance the original's verdict; the official
suite gate dereferences every group's schema and fails any case whose verdict changes.

- **Placement.** A `$ref` alone, or with siblings in drafts 4–7 (which ignore them), is replaced by its
  target. In 2019-09 and later the target is merged in when the siblings are only annotations it lacks,
  keeping "reference plus description" flat; any other sibling moves the target into `allOf`, the one
  placement that keeps both sides' assertions and annotations (`unevaluated*` sees through `allOf`). Several
  references in one schema (`$ref` beside `$dynamicRef`) each get an `allOf` entry but the first.
- **Copies, not sharing.** A target is copied at every reference, so the output can grow exponentially when
  shared definitions reference each other level after level. Sharing needs references, which is what bundling
  is for.
- **Recursion.** A reference to an ancestor on the walk becomes a JSON Pointer `$ref` to where the ancestor
  sits in the output (`#/properties/tree`), percent-encoded as a strict `uri-reference`. The output is one
  resource with only local pointers, which any tool that follows `#/...` reads. ref-parser uses object
  identity, which JSON cannot serialise; jsonschema-rs leaves the original `$ref`, which no longer resolves
  once `$defs` are gone. A recursive draft 4–7 reference drops its siblings, as the draft does.
- **Dynamic references are resolved, not refused.** The walk carries the dynamic scope (only resources
  declaring a `$dynamicAnchor` or `$recursiveAnchor: true`) and resolves each dynamic reference as the
  validator would there. A schema's identity on the walk is its location plus that scope, so it is copied once
  per distinct scope and recursion is detected per scope; the scope is bounded by the number of
  anchor-declaring resources, so the walk terminates. jsonschema-rs leaves dynamic references in place.
- **Dropped:** `$defs` / `definitions`, every anchor keyword, and the `$id` and `$schema` of every schema but
  the root. Both definitions keywords go in every draft, also where it lacks one (draft 3 `definitions`,
  draft 7 `$defs`): the model reads the schemas there, and their references would name places the output does
  not have.
- **Mixed dialects are an error** (`DereferenceError::MixedDialects`): an inlined schema would be read in the
  root's dialect. Bundling keeps each document's dialect.

#### Canonicalisation

`Registry::canonicalize()` (CLI `canonicalize`) writes the root document in one normal form, so equivalent
schemas written differently compare equal more often (deduplication, diffing) and tools read a simpler schema.
**Contract:** stronger than dereferencing's, every rewrite keeps the verdict **and the annotations** of every
instance, so the output can replace the input anywhere, `unevaluated*` included. The official suite gate
canonicalises every group's schema, fails any changed verdict, and checks that canonicalising the output
returns it unchanged.

- **Local rewrites, children first**, each only where the schema's dialect defines the keyword and its
  vocabulary is active, so a subschema a rewrite empties becomes `true` before its parent is looked at. Bounds
  are compared exactly or not at all: integers as `i128`, decimals as the `f64` the parser read, and an integer
  beyond 2^53 is not compared with a decimal. With `arbitrary-precision` they always are, in the validator's
  own order.
- **Positions are kept.** No rewrite moves, merges or removes a subschema, so every JSON Pointer into the
  document (a `$ref`, an error's keyword location) still reaches the same schema, and references stay as
  written; removing them is `dereference`'s job, and the two compose. This rules out flattening nested
  `allOf`, deduplicating `anyOf` / `oneOf` branches and dropping `allOf: [true]`, which shift indices.
- **Annotations are kept.** `items: true`, `additionalProperties: {}` and `true` property entries accept
  everything but mark items and properties evaluated for `unevaluated*` and appear in output formats, so they
  stay (`{}` written as `true`). An empty `patternProperties` or `dependentSchemas` applies to no member and
  annotates no name, so it goes, as an empty `properties` does.
- **`contentSchema` is left as written.** Its value is the annotation it produces
  ([2020-12 validation §8.5](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-8.5)), so
  rewriting inside it would change an annotation (`{}` would become `true`). The one exception is a lenient `$ref`
  (see *Lenient `$ref` spelling*): left as written, a strict reader would refuse the whole output.
- **`enum` values are equal as the validator compares them** (`json_equal`: `1` equals `1.0`, nested values
  included). Of equal values the shortest spelling is kept, then the first by JSON text, so the result does
  not depend on the order they are written in.
- **Whole numbers are written as integers** (`2.0`, `2e0` as `2`; `-0.0` as `0`) in `const` and `enum`, nested
  values included, and in the numeric and count keywords, which all read a number by value. In the default build
  a decimal from 2^53 up is left alone: it may be a rounded neighbour (`9007199254740993.0` reads as the same
  `f64` as `9007199254740992.0`). A fraction that `f64` rounds to a whole number is lost at any size when the
  JSON is parsed, so `0.99999999999999999999` is written `1` and `1e-400` `0`; the validator reads them so
  too. With
  `arbitrary-precision` every digit is known, and the limit is `i128`, the integers of the
  [number model](#number-model): writing out `1e100000000000` would exhaust memory. Past the limit, equal
  numbers can keep different spellings.
- **Numbers in annotations are left as written** (`default`, `examples`, unknown keywords): the value is the
  annotation, as for `contentSchema`, and an unknown keyword's meaning is not known.
- **Errors may name another keyword** (`const` for a one-value `enum`, `exclusiveMinimum` for a dropped
  `minimum`): the verdict is the contract, not the error text.
- **Not offered: a value-set algebra** like jsonschema-rs's experimental `canonical` module (intersections,
  unions, negation, subsumption). It answers other questions (is a schema satisfiable, does one accept
  everything another does), drops annotations and restructures applicators, so it cannot meet this contract.

### Applicators

General rules for every applicator: the validator compiles each subschema once and collects every error
(see [Validator](#validator)); codegen builds one type per *conjunction* of schemas (see
[Codegen intermediate representation](#codegen-intermediate-representation)). A keyword codegen does not
model adds no shape: the type accepts a superset of the valid instances, never rejects a valid one, and
[Self-validating types](#self-validating-types) enforce the rest. The one exception is a schema without `type`,
whose type is inferred from its keywords (see [type](#type)).

#### allOf

Spec: [2020-12 core §10.2.1.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.1.1),
[draft 4 validation
§5.5.3](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.3)

- **Validator:** every branch is applied in place; all their errors are collected. No merging.
- **Codegen: merge into one conjunction.** `allOf` branches, a `$ref` target with its siblings (2019-09 and
  later) and the schema's own keywords are one conjunction, so `allOf`, `$ref` siblings and `allOf` of a
  `$ref` are the same operation. Keywords combine as the spec implies: `type` sets intersect, `properties`
  and `required` unite (a key in several branches gets the conjunction of its schemas), bounds keep the
  tightest (compared exactly), `enum` / `const` intersect, two patterns both apply, `uniqueItems` holds if
  any branch says so. Annotations take the first non-empty value in conjunction order (the schema, its
  `$ref` target, then branches).
- **A `$ref` to a union is held, not distributed.** When the conjunction is a plain object part S (open, no
  union of its own, at least one property) beside exactly one `$ref` whose target holds a union of two or
  more branches, the node is a struct of S's properties plus `#[serde(flatten)]` of the target's own type
  (`ObjectNode::rest`). Distributing instead gives one merged struct per branch, and definitions that reach
  each other this way multiply exponentially; holding keeps the code linear in their number. It applies
  only where the split is exact: S's keys (`required` included) are disjoint from every key the target
  names, neither side has a keyword that sees the whole object (`additionalProperties` other than `true`,
  `patternProperties`, `propertyNames`, `min/maxProperties`, `dependent*`, `unevaluated*`, `not`,
  `if`/`then`/`else`, `enum`/`const`, dynamic refs), so each side reads only its own keys and validation is
  unchanged. Anything else merges. A nullable target is held without its `Option`, since the struct reads
  only objects. Where S has no `type`, that is the [inferred type](#type): a string that a branch of the target
  takes is refused, which a distributed union would hold; exactness there would cost the growth above. A nullable
  target whose one other branch is no object type of its own (an array, a string, a number, any value) is not
  held, since no struct can read its other keys into such a type: that branch merges with S, and as S reads only
  objects, an array or a string leaves an enum with no variants. The flattened type reads the keys S leaves
  (`flattened!` implements `AdditionalProperties` for it, collecting them into a map). Rejected: a flattened field for
  every `$ref`, which changes the shape of every merged struct for no size gain.
- **Cycles:** flattening keeps a visited set, so a circular `allOf` / `$ref` chain contributes each schema
  once; a loop with no keywords (`{"$ref": "#"}`) is any value.
- **Unsatisfiable is not an error.** A conjunction no value satisfies (disjoint types, empty enum
  intersection, empty numeric range, a `false` branch) is valid JSON Schema, so codegen emits an enum with
  no variants, which compiles and rejects every instance; the validator explains why a given instance fails.
- **Schema generation:** no Rust construct emits `allOf`, so an `allOf` does not survive a codegen →
  derive round trip (see [Schema generation (reverse codegen)](#schema-generation-reverse-codegen)).

Draft differences: none from draft 4. Draft 3 has no `allOf`; its `extends`, which drafts
0 to 2 share, means the same ([Draft 3](#draft-3)).

#### anyOf

Spec: [2020-12 core §10.2.1.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.1.2),
[draft 4 validation
§5.5.4](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.4)

**Validator.**

- Branches are evaluated in the verdict mode; the first pass decides, unless annotations are being
  collected for `unevaluated*` (every passing branch annotates, so all are evaluated).
- When none passes, one `NoSubschemaMatched` carries every branch's errors as causes: the branches are
  evaluated again in the collect mode, only on failure, so the passing path never pays for error collection.
- **Empty array.** The metaschema requires at least one entry (`minItems: 1`), but schemas in the wild have
  `[]`. It is accepted and matches nothing.
- **Discriminated unions** (`anyOf` and `oneOf` alike). At compile time a union gets a discriminator when
  every branch that can accept an object pins one property to strings no other branch pins (a `const`
  string or an `enum` of strings in its `properties`, directly or through `$ref` / `allOf`), and at least
  two branches do; the first such property by name. A branch whose own `type` excludes `object` (the
  `{"type": "null"}` of a nullable union) needs no pin. An object whose value there is a string can then
  pass only the branch that pins it, so only that branch is evaluated. The verdict and annotations are those
  of evaluating every branch. When the picked branch fails, or no branch pins the string, the verdict mode
  answers `false` at once and the collect mode evaluates every branch as usual, so errors never change;
  without the property (or with a non-string value) every branch is evaluated.
  Without such a property, a union whose every branch pins the instance itself to strings no other branch
  pins (`{"enum": ["always"]}`, `{"type": "string", "enum": ["avoid"]}`, on the branch node itself; their
  `type` may exclude objects) is discriminated by the instance: a string picks the one branch that lists
  it, and any other instance passes no branch, with the same fallbacks. Why: unions of single-value enums
  are common in config schemas, and each one otherwise evaluated every branch in full.

**Codegen: unions.** `anyOf` and `oneOf` lower the same way, in this order:

1. **Distribution.** The union's other keywords (and the rest of its conjunction) apply to every branch,
   so each variant is the conjunction of its branch with them; annotations stay on the union. The
   exception is a union reached through a `$ref` beside object properties, which is held whole (see
   [allOf](#allof)). A carried
   `type` the branch already implies is dropped, so `{"type": "object", "oneOf": [{"$ref": "#/$defs/A"}]}`
   reuses `A`.
   A union the conjunction already answers is not distributed again (see
   [unions that lead back](#unions-that-lead-back-to-each-other)).
2. **String enums.** When every branch is a string `enum` / `const`, the union is one string enum of all the
   values: distinct strings never overlap, so this is exact for `oneOf` too. When two or more (not all)
   branches are, they share one string-enum variant; a self-validating union still validates each merged
   branch at its own location, so `oneOf` counts matches exactly. This keeps a union of dozens of literals
   plus a free-form string at two variants.
3. **Nullable.** `null`-only branches beside one other branch give `Option<T>`; beside several, `Option`
   of the union of the others (no `Null(())` variant to match on). The inner union validates as the whole
   `anyOf` / `oneOf`: a non-`null` value fails every `null` branch, so match counts stay exact.
4. **Otherwise** a Rust enum with one newtype variant per branch, in schema order with integer variants
   before number variants (the first variant that accepts wins, and an integer is also a number).
   `oneOf` adds `#[json_schema(one_of)]` so schema generation writes `oneOf` back. An empty `anyOf` /
   `oneOf` is an enum with no variants.

**Choosing the variant.** Untagged deserialization takes the first variant that deserializes, which is
exact only when branches hold different JSON types or a required `const` tag separates them. With
self-validating types (the default) the union deserializes by validation instead: a variant is taken only if
the value satisfies its branch, and `oneOf` needs exactly one (see
[Self-validating types](#self-validating-types)). With the setting off, overlapping branches go to the first
that fits and `oneOf` exclusivity is not checked.

**Discriminator tags (opt-in).** `CodeGenSettings::discriminators = Tagged` (`--cgs-discriminators
tagged`, macro `discriminators = Tagged`; default `Ignored`) reads an OpenAPI `discriminator` as a
codegen hint when self-validating types are off: the union's `Deserialize` reads the tag property and
reads the variant it names (`deserialize_tagged!`), instead of the first variant that fits. Validation
never reads `discriminator` (an annotation), and self-validating unions already pick the one branch the
spec accepts, so the setting changes nothing there. The tags come from `mapping` (a value that names a
branch's `$ref`, textually or by resolving to the same schema), else each branch's implicit name (the last
segment of a `#/$defs/X`, `#/definitions/X` or `#/components/schemas/X` ref); `defaultMapping` reads any
other tag. It is read from any input, since the model does not know the input was OpenAPI. The union
stays untagged (the current output) when any branch is not a `$ref`, is not an object requiring the
tag property as a string (or string enum), when `propertyName` is not a string, a mapping value names no
branch, two branches share a tag, or `defaultMapping` names no branch. `Serialize` stays
`#[serde(untagged)]`: each branch struct already writes its tag field, so `#[serde(tag)]` would write it
twice (and remove it before the struct reads it). An unknown tag (without `defaultMapping`) is serde's
`unknown variant` error; a missing one is `missing field`.

**Rejected: serde's internal tagging (`#[serde(tag = "...")]`),** even for discriminated unions. Its
derive buffers through serde's private `Content`, which breaks typed numbers under `arbitrary_precision`
(see [Numbers](#numbers)), and tag dispatch would not validate the variant. The variant is chosen by
validation, and the validator's discriminator already dispatches to the one matching branch. For the same
`Content` reason no union uses serde's derived untagged `Deserialize`; it keeps `#[serde(untagged)]` for
`Serialize` only (see [Codegen](#codegen)).

**Single-entry `anyOf` / `oneOf`** (`CodeGenSettings::flatten_single_entry_combinators`, off by default).
`{"anyOf": [X]}` accepts exactly what `X` does, so with the setting the entry joins the conjunction like a
one-entry `allOf` and the result is `X`'s type. Only a written one-entry array counts (`[X, false]` stays a
union). Off by default because the one-variant union keeps the combinator through the derive, so the
default round trip loses nothing; turning it on trades that for the simpler type. Prior art: typify always
unwraps a one-entry `allOf` / `oneOf`; go-jsonschema has a similar opt-in, limited to a lone `$ref`.

**Schema generation:** an `#[serde(untagged)]` enum of newtype variants emits `anyOf` of the payloads
(`oneOf` with `#[json_schema(one_of)]`), and `Option<T>` in a nullable position emits
`{"anyOf": [T, {"type": "null"}]}` when `null` cannot join `T`'s type set (see
[Schema generation (reverse codegen)](#schema-generation-reverse-codegen)).

Draft differences: none from draft 4.

#### oneOf

Spec: [2020-12 core §10.2.1.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.1.3),
[draft 4 validation
§5.5.5](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.5)

- **Validator:** as [anyOf](#anyof) (empty array, discriminator, causes), except that it needs exactly one
  match: zero is `NoSubschemaMatched`, two or more `MultipleSubschemasMatched`. The verdict mode stops at
  the second match; the collect mode counts them all for the error. Only the one passing branch's
  annotations count for `unevaluated*`.
- **Codegen:** a union exactly as [anyOf](#anyof). Exclusivity is enforced only by self-validating types.

Draft differences: none from draft 4.

#### not

Spec: [2020-12 core §10.2.1.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.1.4),
[draft 4 validation
§5.5.6](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.6)

- **Validator:** the subschema is evaluated in the verdict mode; a match is `NotSchemaMatched`. Its
  annotations never count for `unevaluated*`. A branch cut short by the depth guard does not make `not`
  pass (an unfinished evaluation is not a failure).
- **Codegen:** no effect on the type. `not` only removes instances and adds no shape, so it is an assertion
  like `multipleOf`; self-validating types enforce it. No surveyed generator types it.

Draft differences: none from draft 4.

#### if / then / else

Spec: [2020-12 core §10.2.2.1–3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.2),
[draft 7 validation
§6.6](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.6.6)

- **Validator:** `if` is evaluated in the verdict mode (its errors are never reported); `then` applies when
  it passes, `else` otherwise, and a missing branch passes. `if`'s annotations count for `unevaluated*`
  only when it passes. `then` / `else` without `if` do nothing, in codegen too
  ([§10.2.2.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.2.2)):
  they are not parsed and shape no type.
- **Codegen: branches add optional fields.** `then` and `else` hold conditionally, so the properties they
  add are optional fields (their `required` does not apply) and the type keeps every field while accepting
  every valid instance. `if` itself adds nothing.
  - A key both branches define is the `anyOf` of the two (one of them always applies). Codegen builds that
    schema; it sits at no location in the document (its pointer starts with `#built`, which is not a JSON
    Pointer), so it has no validation target of its own and the self-validating parent checks it.
  - A key the base schema defines keeps the base's type.
  - A key only one branch defines is unconstrained whenever the other branch applies, so it takes the type
    the base gives keys it does not name (its `additionalProperties`, else any value), and under
    `additionalProperties: false` it is no field. Typing it by its branch would reject valid instances
    (`{"kind": "b", "x": 5}` when `then` makes `x` a string and `if` fails).
  - The raw `then` / `else` are parsed once before the walk, each in its resource's draft (a resource
    embedded in one in its own), with the settings the document was parsed with.

Draft differences: from draft 7; in drafts 4 and 6 they are unknown keywords and ignored by both the
validator and codegen.

#### dependentSchemas

Spec: [2020-12 core §10.2.2.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.2.4),
[draft 7 validation
§6.5.7](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.6.5.7)
(`dependencies`)

- **Validator:** when a listed property is present, the whole object is validated in place against its
  schema; its annotations count for `unevaluatedProperties`.
- **Codegen:** no shape; self-validating types enforce it.

Draft differences: from 2019-09. Drafts 4–7 write it as `dependencies` with a schema value, which compiles
to the same check. `dependencies` is also honoured in 2019-09 and 2020-12: their metaschemas keep it for
compatibility, and honouring it is what schemas written across the transition expect.

#### prefixItems

Spec: [2020-12 core §10.3.1.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.1.1),
[draft 7 validation
§6.4.1–2](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.6.4.1)
(array `items`, `additionalItems`)

- **Validator:** the leading items are validated against the schemas in order, `items` against the rest.
  The draft 4–2019-09 tuple (array `items` + `additionalItems`) compiles to the same check.
- **Codegen:** an array with a prefix is not typed element by element: its items are
  `serde_json::Value`. One `Vec<T>` cannot hold a tuple, and `items` then applies only after the prefix,
  so it does not type every element (`[1, "a"]` is valid for
  `{"prefixItems": [{"type": "integer"}], "items": {"type": "string"}}`).

Draft differences: 2020-12 only; earlier drafts write the tuple as an array `items`.

#### items

Spec: [2020-12 core §10.3.1.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.1.2),
[draft 7 validation
§6.4.1](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.6.4.1),
[draft 4 validation
§5.3.1](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.3.1)

- **Validator:** a single schema applies to every element (after the prefix, if any); `false` admits only
  the empty array.
- **Codegen:** a single-schema `items` with no prefix types the elements: `Vec<T>`. Absent, `true` or `{}`
  gives `Vec<serde_json::Value>`; `false` adds no shape (the type stays wider, the validator rejects).
- **Schema generation:** `serde_json::Value` derives as the empty schema `{}`, so a generated
  `Vec<serde_json::Value>` field round-trips.

| Draft | Array form of `items` |
|---|---|
| 4 – 2019-09 | A tuple, with `additionalItems` for the rest. Kept raw; validated, not typed (see [prefixItems](#prefixitems)). |
| 2020-12 | Not a schema: compiling the schema fails. Tuples use `prefixItems`. |

#### contains

Spec: [2020-12 core §10.3.1.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.1.3),
[draft 6 validation
§6.14](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.6.14)

- **Validator:** items are matched in the verdict mode and counted against `minContains` / `maxContains`
  (see [Arrays](#arrays)); counting stops early once the verdict is known and nothing needs the matches.
- **Codegen:** no shape; self-validating types enforce it.

Draft differences: from draft 6. In 2020-12 the matched items count as evaluated for `unevaluatedItems`;
in 2019-09 they do not (2019-09 core §9.3.1.3 lists only `items`, `additionalItems` and `unevaluatedItems`).

#### properties

Spec: [2020-12 core §10.3.2.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.2.1),
[draft 4 validation
§5.4.4](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.4.4)

- **Validator:** each present member is validated against its schema; the names count as evaluated.
- **Codegen:** an object with properties (or one that forbids others) is a struct with one field per
  property; required vs optional and nullable field shapes, key sanitizing and serde names are general
  codegen (see [Codegen](#codegen)). A `false` property schema is no field (the key is never valid); `true`
  or `{}` is `serde_json::Value`. A property in several conjuncts gets the conjunction of its schemas, and
  its doc comment and `deprecated` come from the property schema itself, not its `$ref` target.

Draft differences: none from draft 4.

#### patternProperties

Spec: [2020-12 core §10.3.2.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.2.2),
[draft 4 validation
§5.4.4](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.4.4)

- **Validator:** each member whose name matches a pattern (unanchored ECMA-262, compiled once; see
  [Strings](#strings)) is validated against that pattern's schema; a member can match several. Matched
  members are not "additional" and count as evaluated.
- **Codegen: the value type of unnamed keys.** A key the schema does not name is checked against every
  pattern it matches, and against `additionalProperties` only when it matches none, so its value is valid
  against one of those schemas. The map of unnamed keys (see [additionalProperties](#additionalproperties))
  takes that schema's type when there is one, and their `anyOf` when there are several (a built schema at
  no location, checked by the self-validating parent, as for [if / then / else](#if--then--else)). Key
  names are not part of the type, and a key matching two patterns satisfies both, so the `anyOf` is wider
  than needed but never narrower.
  - A `false` pattern contributes no schema (no key it matches is valid). A `true` or annotation-only
    pattern, or an absent / `true` `additionalProperties`, allows any value (`serde_json::Value`).
  - Every pattern `false` and `additionalProperties: false`: no unnamed key is valid, so the struct denies
    unknown fields.
  - A pattern's schema is parsed as a raw `then` is (see [if / then / else](#if--then--else)), and a
    pattern makes the schema an object type as `properties` does.

Draft differences: none from draft 4.

#### additionalProperties

Spec: [2020-12 core §10.3.2.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.2.3),
[draft 4 validation
§5.4.4](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.4.4)

"Additional" means a key neither in the same schema object's `properties` nor matched by its
`patternProperties`; absent means `true`.

- **Validator:** `false` reports each additional key as `DisallowedAdditionalProperty`; a schema validates
  each additional value.
- **Codegen: keep unknown keys.** Keys the schema does not name are valid data unless
  `additionalProperties` is `false`, so structs keep them for a lossless round trip:

  | `additionalProperties` | Struct gets |
  |---|---|
  | absent, `true` | a last field `#[serde(flatten)] additional: BTreeMap<String, serde_json::Value>` |
  | schema | the same field typed `BTreeMap<String, T>` |
  | `false` | `#[serde(deny_unknown_fields)]`, no field |

  When `allOf` or `$ref` puts `false` beside a schema, `false` wins: no unnamed key is valid under both, so
  the struct denies them and has no map.
  An object with no properties is the map itself. With `patternProperties`, the two type unnamed keys
  together (see [patternProperties](#patternproperties)).
- **`UnknownProperties` setting overrides the schema:** `Capture` puts the map on every struct, `Drop`
  never emits it (`false` still denies). A struct without the map ignores unknown keys, so its derived
  schema accepts them, as the input did.
- **No serde `flatten` buffering.** serde's derived `flatten` buffers every entry through its private
  `Content`, which is slower and, under `arbitrary_precision`, cannot deserialize non-integer numbers (see
  [Numbers](#numbers)). Generated structs use this crate's `Deserialize` derive, whose visitor reads every
  key that is not a field straight into the map (a repeated key keeps its last value); only unknown keys
  allocate a `String`. The flattened field is any `AdditionalProperties` type: a map, or a held union
  (see [allOf](#allof)), which collects the keys into a `serde_json::Map` and reads itself from it once the
  object ends (`insert` per key, then `finish`).
- **Map type** (`CodeGenSettings::map_type`). `BTreeMap` is the default: the spec has no key order, so
  deterministic output is the less surprising choice (serializing is byte-identical across runs), and it
  derives `Hash` / `Ord`, so a struct holding one can be a `uniqueItems` set item. `HashMap` (faster
  lookups; typify's default) and `IndexMap` (keeps the instance's key order; `indexmap` feature) derive
  neither, so with them such types stay out of sets.
- **Schema generation:** the schema accepts the keys serde accepts. serde ignores the keys a struct does not
  name, so a struct emits no `additionalProperties`; `#[serde(deny_unknown_fields)]` emits
  `additionalProperties: false` (`unevaluatedProperties: false` beside an `allOf` part). A map emits
  `type: "object"` with `additionalProperties` of its value type (left out for `serde_json::Value`, since
  absent means any value), and a flattened catch-all map types the keys no field names. Enums follow the
  same rule: an internally tagged struct variant and an adjacently tagged object deny other keys only when
  the enum is `deny_unknown_fields`, and an internally tagged unit or tuple variant never does (serde
  ignores every key but the tag). The one closure kept is serde_json's own: an externally tagged object has
  exactly one key (flattened into a parent that ignores unknown keys, it needs only one of its keys; see
  *Key order*). Rejected: closing every struct by policy (rejects keys serde ignores, such as a key a
  flattened struct reads beside a closed one).

Draft differences: none from draft 4 (absent and `true` allow, `false` forbids, a schema validates each
additional value).

#### propertyNames

Spec: [2020-12 core §10.3.2.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.3.2.4),
[draft 6 validation
§6.22](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.6.22)

- **Validator:** every member name is validated as a string instance in the verdict mode; each failing
  name is one `InvalidPropertyName` at that member. It produces no annotations.
- **Codegen:** no shape (key names are not part of the type); self-validating types enforce it.

Draft differences: from draft 6.

### unevaluatedItems and unevaluatedProperties

Spec: [2020-12 core §11.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-11.2),
[§11.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-11.3), [2019-09 core
§9.3.1.3](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.9.3.1.3),
[§9.3.2.4](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.9.3.2.4)

- **Validator:** each runs after the other keywords of its node and applies to the items / members that
  no keyword of the node, or of a passing in-place subschema, evaluated. How evaluated locations are
  tracked, and why annotations from failing branches and from `not` are dropped, is in
  [Validator](#validator). `unevaluatedProperties: false` reports each member as
  `DisallowedUnevaluatedProperty`; `unevaluatedItems: false` reports each item as `FalseSchema` at its
  index. Afterwards every item / member counts as evaluated, for an enclosing `unevaluated*`.
- What counts as evaluated for `unevaluatedItems`: `prefixItems`, `items`, `additionalItems`, and in
  2020-12 also `contains` (see [contains](#contains)).
- **Codegen:** no shape; self-validating types enforce them.

Draft differences: from 2019-09 (in the applicator vocabulary there; their own `unevaluated` vocabulary in
2020-12).

### type, enum and const

Equality for `enum` and `const` is JSON Schema equality: numbers by mathematical value (`1.0` equals `1`),
objects regardless of key order, never `0` equal to `false` (see [Numbers](#numbers)).

#### type

Spec: [2020-12 validation §6.1.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.1.1),
[draft 4 validation
§5.5.2](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.2)

- **Model:** a string or an array of type names, held as one type set; an unknown name is a parse error.
- **Validator:** the instance must match one of the types; `integer` follows the dialect's rule (see
  [Numbers](#numbers)).
- **Codegen:**
  - A conjunction's type set is the intersection of its schemas' sets (`number` ∩ `integer` is
    `integer`). Without `type` it is inferred from the keywords present (object, array, string or number
    keywords; a lone `format` means string); with no type information at all the type is
    `serde_json::Value`.
  - **Inferring the type is narrower than the schema, on purpose.** `{"properties": {...}}` accepts `"s"`: the
    object keywords ask nothing of a string. Its struct refuses it, as the `Vec` of a lone `items` does, and as
    every variant of a union does whose branches or siblings have only object keywords
    (`{"properties": {...}, "anyOf": [{"required": ["p"]}, ...]}`). Authors leave `type` out of schemas they mean
    for objects all the time, and the exact type would be `serde_json::Value` for each of them, or a union with a
    variant for "anything else" at every such place. The value is refused with an error that names the Rust type
    (`invalid type: string "s", expected struct Root`), not as invalid, and `validate` still accepts it. Writing
    the other types in `type` gives a type that holds them.
  - `[T, "null"]` (either order) is nullable: `Option<T>`.
  - Two or more non-null types are an untagged union with one variant per type, integer before number.
  - `[]`, or an empty intersection, is an enum with no variants (no value is valid).

Draft differences:

| Drafts | `type` |
|---|---|
| 00 – 02 | Allow schema objects and `"any"` in the array. Both are parse errors: these drafts take draft 4's rules ([Drafts, dialects and vocabularies](#drafts-dialects-and-vocabularies)). |
| 3 | Schema objects in the array work as `anyOf`'s; a bare one and repeated entries are errors; `[]` rejects every value; `"any"` or a name draft 3 does not define drops `type` ([Draft 3](#draft-3)). `integer` is lexical. |
| 4 | `integer` is lexical (no fraction or exponent written). |
| 6 – 2020-12 | `integer` is any number with a zero fractional part. |

#### enum

Spec: [2020-12 validation §6.1.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.1.2),
[draft 4 validation
§5.5.1](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.5.1)

- **Validator:** the instance must equal one of the values; a miss is `NotInEnum`. Strings are found by
  one index lookup when the list has several, other values by a hash lookup when the list has more than
  eight of them (see [Fast paths](#fast-paths)). An empty `enum` rejects every instance (no value to equal).
  Duplicates are accepted. `NotInEnum::allowed` is an `Arc<[String]>` serialized once per list and shared
  by every error against it, so many misses against a large `enum` cost linear time and memory.
- **Codegen:** the values (intersected across the conjunction by JSON equality, deduplicated, filtered by
  the conjunction's type set) become a Rust enum.
  - **All strings:** unit variants with the value as serde's name (`rename_all` / `rename`; see
    [Codegen](#codegen)), sorted, deriving `PartialEq, Eq, Hash, PartialOrd, Ord` so they work as map
    keys and `uniqueItems` set items. They derive `json_schema_rs_macro::Deserialize`, which reads a
    variant from its JSON string only: serde's derive also reads an externally tagged unit variant from
    `{"a": null}` (and, from a buffered copy, `{"a": {}}`), which the schema rejects. Unknown strings get
    serde's `unknown variant` message, other input `invalid type: ..., expected enum Name`.
  - **Other or mixed values:** serde cannot name a non-string unit variant, so the enum gets a
    hand-written `Serialize` (the exact JSON value) and `Deserialize` (through `serde_json::Value`, matched
    by JSON equality, so `1.0` matches `1`), and each variant carries `#[json_schema(value = <json>)]` for
    schema generation.
  - **Number literals hold the exact value.** Values are written as literals inside `serde_json::json!`,
    where an unsuffixed integer is an `i32`: beyond it the literal would not compile (`overflowing_literals`),
    and inside the macro's expansion, where lints are not reported, it would wrap to another value. So an
    integer outside `i32` carries the suffix of the type that holds it (`3_000_000_000_i64`, `_u64` above
    `i64::MAX`), a non-integer is its `f64` text, and long digit runs are grouped for
    `clippy::unreadable_literal`. An integer beyond `u64` is in the default build already the nearest `f64`
    when the schema is read (see [Arbitrary precision](#arbitrary-precision)), and is written as that float.
    With `arbitrary-precision` a number keeps its text, and one that no `i64`, `u64` or finite `f64` holds
    exactly (`2^64 + 1`, `0.10000000000000000001`, `1e400`) fails generation with
    `CodeGenError::InexactNumber` rather than change value: generated code compares through the user's
    `serde_json`, which may not have the feature. The error names the number's location as a URI with a
    JSON Pointer to it (`json-schema:///#/properties/p/enum/1`).
  - `null` among other values makes the enum `Option<Enum>`; no values is an enum with no variants.
  - Variant names avoid clippy's `enum_variant_names` (see [Lint-clean output](#lint-clean-output)).
  - A union whose branches are string enums becomes one string enum (see [anyOf](#anyof)).
- **String enum impls** (`CodeGenSettings::string_enum_impls`, on by default): every string enum gets
  `as_str()`, `Display` and `FromStr` using the JSON values (`"sweet potato"`, not the variant name), as
  typify does. It changes no serialization or validation, only adds what users otherwise write by hand,
  so it stays on. `FromStr` goes through the enum's own `Deserialize`, so the two can never disagree.
- **Schema generation:** a unit enum emits `"type": "string"` and its serde names as `enum`.

Draft differences:

| Drafts | Metaschema / spec text |
|---|---|
| 00 – 02 | Any array. |
| 3, 4 | MUST have at least one element, unique (draft 4 metaschema: `minItems: 1`). |
| 6 – 2020-12 | SHOULD have at least one element, unique; the metaschema allows any array. |

Empty and duplicate-holding arrays are accepted in every draft (codegen deduplicates).

#### const

Spec: [2020-12 validation §6.1.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.1.3),
[draft 6 validation
§6.24](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.6.24)

- **Validator:** the instance must equal the value (`NotConst`). `"const": null` is a present constraint,
  not an absent keyword. `const` and `enum` are independent: when both are present, both must hold.
  `NotConst::expected` is an `Arc<str>` serialized at the first error and shared by every later error
  against the same `const`, so many misses against a large `const` cost linear time and memory.
- **Codegen:** a one-value `enum` (same node, same emission), so in a conjunction consts and enums
  intersect, and conflicting values leave an enum with no variants. A required `const` string field makes
  untagged variants exact (see [anyOf](#anyof)).
- **Schema generation:** a one-variant unit enum emits `"const"` instead of a one-value `enum`.

Draft differences: from draft 6. In drafts 4 and earlier `const` is an unknown keyword: the validator and
codegen both ignore it, so `{"const": "a"}` generates the type `{}` does. Each embedded resource follows its own
draft. Reverse codegen writes a one-value `enum` for a draft 4 target.

### Arrays

#### type: "array"

Spec: [2020-12 validation §6.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.4)

The meaning is the same in every draft. The array keywords below apply to every array instance, with or
without `type`. Codegen maps an array to `Vec<T>` (element type from [items](#items)) at any position,
root included, or to a set under `uniqueItems` (below).

#### minItems / maxItems

Spec: [2020-12 validation §6.4.1–2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.4.1),
[draft 4 validation
§5.3.2–3](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.3.2)

- **Validator:** `TooFewItems` / `TooManyItems`. Values are non-negative integers read by the shared
  parser, so `2.0` is accepted from draft 6 and rejected in draft 4 (see
  [minLength / maxLength](#minlength--maxlength)).
- **Codegen:** the collection type does not carry the bounds; self-validating types enforce them. The
  field carries `#[json_schema(min_items = N, max_items = M)]` so schema generation writes them back. In a
  conjunction the largest minimum and smallest maximum win.

Draft differences: none in meaning; draft 4's metaschema types them `positiveInteger`, later drafts
`nonNegativeInteger`.

#### uniqueItems

Spec: [2020-12 validation §6.4.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.4.3),
[draft 4 validation
§5.3.4](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.3.4)

- **Validator:** no two elements may be JSON-equal (`[1, 1.0]` and two objects differing only in key
  order are duplicates); a duplicate is `DuplicateArrayItems`. Short arrays (up to 15 elements, the same
  cut-over jsonschema-rs uses) are compared pairwise; longer ones go through one hash-set pass whose hash
  agrees with JSON equality (a whole number hashes as an integer, object entries in key order).
- **Codegen: `Vec<T>` by default** (`CodeGenSettings::unique_items` picks the collection). An array is an
  ordered list and array equality is item by item (2020-12 core §4.2); `uniqueItems` only asserts
  uniqueness, it does not make order irrelevant. A `Vec` keeps the instance exactly (a round trip is
  JSON-equal), works for every item type, and leaves uniqueness to the validator and self-validating
  types. It is the default because it is the most correct and least surprising behaviour.
  Every `uniqueItems` field carries `#[json_schema(unique_items)]` so the derive writes it back.
- **Sets (opt-in): `HashSet`, `BTreeSet`, `IndexSet`.** Uniqueness becomes part of the type, at a cost
  the default must not impose: `HashSet` serializes in an order that changes between runs (diffs, caches,
  signatures), `BTreeSet` sorts, and `IndexSet` adds `indexmap` to the user's code (`indexmap` feature).
  - A plain serde set silently drops a duplicate, turning an invalid instance into a different valid one,
    so generated set fields deserialize through a helper that fails on the first duplicate. That hook is
    a field's `deserialize_with`, so a set applies only where a property's own value is the array; arrays
    elsewhere (items, map values, variants, a root) stay `Vec`.
  - **Which item types qualify.** A set is correct only when Rust equality is JSON equality for the item
    type: JSON-equal items must deserialize to equal values (else the set keeps a duplicate) and
    different items to different values (else it rejects a valid array). Codegen computes the greatest
    set of types with that property (`set_item_nodes`, whose rustdoc lists what is blocked and why:
    floats, `serde_json::Value`, typed formats, structs that drop unknown keys or hold sets, unions that
    could read `1` and `1.0` into different variants); an ineligible item type stays `Vec`.
  - `Hash` and `Ord` are derived only on structs and unions a set's item type reaches, since
    `serde_json::Value` and floats implement neither; with the default `Vec` nothing changes.
  - Prior art: most generators emit a list because they ignore `uniqueItems`. Those that act on it often
    emit a set, and openapi-generator's Java `Set` loses order, which users patch back to a list.
    datamodel-code-generator matches this design: a list by default, a set as an opt-in.
- **Schema generation:** `HashSet`, `BTreeSet` and `IndexSet` emit `uniqueItems: true`; a `Vec` only
  with the field attribute.

Draft differences: none.

#### minContains / maxContains

Spec: [2020-12 validation §6.4.4–5](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.4.4)

- **Validator:** with [contains](#contains), fewer matches than `minContains` (1 when absent) is
  `TooFewContains`, more than `maxContains` `TooManyContains`. `minContains: 0` makes an array with no
  match, the empty one included, valid. Without `contains` they do nothing.
- **Codegen:** no shape; self-validating types enforce them.

Draft differences: from 2019-09; earlier drafts ignore them as unknown keywords.

### Objects

#### type: "object"

Spec: [2020-12 validation §6.5](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.5)

The meaning is the same in every draft. The object keywords apply to every object instance, with or
without `type`. Codegen gives an object with properties (or with `additionalProperties: false`) a struct,
any other object a map (see [properties](#properties) and [additionalProperties](#additionalproperties)),
at any position, root included.

#### required

Spec: [2020-12 validation §6.5.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.5.3),
[draft 4 validation
§5.4.3](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.4.3)

- **Validator:** each absent name is one `MissingRequired`.
- **Codegen:** a required property is a non-optional field (the field shapes for required, optional and
  nullable are in [Codegen](#codegen)). `required` unites across a conjunction, so a name required in one
  conjunct makes the property declared in another a required field. The `required` of `then` / `else` is
  ignored (see [if / then / else](#if--then--else)). A required name with no property schema gets no field;
  the key is kept with the unknown keys.

Draft differences: draft 3's boolean `required` on a property joins the parent's array
([Draft 3](#draft-3)); in drafts 0 to 2 a property is required unless it is `optional`
([Drafts 0 to 2](#drafts-0-to-2)). Draft 4's metaschema needs at least one name; from draft 6 `[]` is allowed. Both are accepted.

#### minProperties / maxProperties

Spec: [2020-12 validation §6.5.1–2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.5.1),
[draft 4 validation
§5.4.1–2](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.4.1)

- **Validator:** member counts outside the bounds are `TooFewProperties` / `TooManyProperties`. Values are
  non-negative integers, `2.0` accepted from draft 6 (see [minLength / maxLength](#minlength--maxlength)).
- **Codegen:** no shape; self-validating types enforce them.

Draft differences: none from draft 4.

#### dependentRequired

Spec: [2020-12 validation §6.5.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.5.4),
[draft 7 validation
§6.5.7](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.6.5.7)
(`dependencies`)

- **Validator:** when a listed property is present, each name it requires that is absent is one
  `MissingDependentProperty`.
- **Codegen:** no shape (a cross-field rule); self-validating types enforce it.

Draft differences: from 2019-09. Drafts 4–7 write it as `dependencies` with an array value, which
compiles to the same check, and is also honoured in 2019-09 and 2020-12 (see
[dependentSchemas](#dependentschemas)); draft 3's string value names one property
([Draft 3](#draft-3)).

### Numbers

Spec: [2020-12 core §4.2.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-4.2.1), [§6.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-6.3); [2020-12 validation §6.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.2); [draft 4 core §3.5](https://json-schema.org/draft-04/draft-zyp-json-schema-04.html#rfc.section.3.5)

Every number is held and compared **exactly**; there is no epsilon anywhere (`number.rs`).

#### Number model

- **Storage.** Numeric keywords are `serde_json::Number`s, so a bound keeps the kind it was written as
  (`9007199254740993` stays that integer, `1.5` is an `f64`). Converting to `f64` at parse time would
  round large integers and make `minimum: 9007199254740993` reject nothing it should.
- **Comparison (`cmp_num`).** Integers compare as `i128` (so `u64` above `i64::MAX` and negatives mix),
  two `f64`s as `f64`s. An integer against an `f64` first rounds the integer to the nearest `f64`: if
  that differs from the float, rounding cannot have crossed it, so the order stands; if equal, the
  float is a whole number within ±2^64 and the two compare as integers. This is exact without
  big-number arithmetic. (For comparison, from `research/`: jsonschema-rs reaches the same answers with
  a `BigFraction` fallback, boon's `as_f64()` does not.)
- **Equality (`json_equal`)**, used by `const`, `enum` and `uniqueItems`, compares numbers by value
  (`1 == 1.0`) and never across kinds (`0 != false`). `json_hash` agrees with it: a whole number within
  `i128` hashes as that integer, so `1` and `1.0` collide as they must. An object that repeats a name
  counts, in both, as if it had only the name's last value
  ([Instance representations](#instances-other-than-serde_jsonvalue)).
- **Validator.** The numeric keywords apply to every numeric instance whatever `type` says
  (`{"minimum": 1.1}` rejects `0.6`), and errors carry the bound and instance as written, so a message
  never shows a rounded value. A `type: "integer"` instance with a fraction reports both
  `ExpectedInteger` and any bound it breaks.

#### Arbitrary precision

**Default build.** `serde_json` without `arbitrary_precision` reads an integer beyond `u64` / `i64` as
the nearest `f64`, and a number beyond `f64` range (`1e400`) is a parse error. So `2^64` and `2^64 + 1`
compare equal, `1e-400` reads as `0`, and draft 4's lexical integer rule cannot see that a bignum was
written without a fraction. The suite cases this fails are listed in
[Known failures](#known-failures).

**`arbitrary-precision` feature.** Every `Number` keeps its text, and each is lowered to `i128` when its
text is an integer within range, else to a normalised decimal (sign, significant digits with no leading
or trailing zeros, `i64` exponent; zero is one value, `-0 == 0.0 == 0e5`). Every rule is then exact on
the decimal with no power of ten ever built:

- comparison: sign, then digit count plus exponent, then the digit strings;
- `multipleOf`: modular arithmetic on the digits (square-and-multiply for `10^shift mod d`), `u128`
  when the divisor's digits fit `u64`, `num-bigint` only beyond, so `1e100000000` against
  `1e-100000000` takes a few dozen steps;
- the exponent saturates beyond ±2^62: two numbers differing only in exponents beyond that range compare
  equal. Nothing panics.

**Why off by default.** Cargo feature unification turns `serde_json/arbitrary_precision` on for every
crate in the user's build, and with it serde's `#[serde(flatten)]`, `#[serde(untagged)]` and internally
tagged enums buffer input through serde's private `Content`, where a number is a map and no typed
number deserializes from it (`1.5` into `enum U { Num(f64), Text(String) }` fails). Users opt in knowing
that. Generated code never relies on `Content` (see [Codegen](#codegen)), so it works in both builds.
Precedent: jsonschema-rs's own `arbitrary-precision` feature.

#### integer

What counts as an integer differs by draft; the dialect's `integer_semantics` records it, and
`JsonSchemaSettings::integer_semantics` overrides it either way.

| Draft | Rule | `1.0` | Setting |
|---|---|---|---|
| 3 and 4 (and 00–02, which use draft 4's rules) | "a JSON number without a fraction or exponent part" | not an integer | `Lexical` |
| 6 and later | any number with a zero fractional part ([draft 6 validation §6.25](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.6.25)) | integer | `Numeric` |

- **`Lexical` in the default build** accepts what `serde_json` read as `u64` / `i64`. A bignum written
  without fraction or exponent is an integer by draft 4's rule, but it has already become an `f64`
  indistinguishable from `1e52`, so it is rejected (a known failure); with `arbitrary-precision` the
  text is read and the rule is exact.
- **The same rule governs count keywords** in draft 4 (see [minLength / maxLength](#minlength--maxlength)).

**Codegen.** An integer schema becomes the narrowest of `u8`…`u64` (range starting at zero or above) or
`i8`…`i64` that holds every integer the bounds allow: the lowest is the tighter of `⌈minimum⌉` and
`⌊exclusiveMinimum⌋ + 1`, the highest the tighter of `⌊maximum⌋` and `⌈exclusiveMaximum⌉ − 1`. An
unbounded side, or a range no 64-bit type holds, gives `i64`; an empty range gives an uninhabited type
(an enum with no values). Consequence: a valid integer beyond `i64` fails to deserialize into an
unbounded field; bounds choose `u64`, and the `arbitrary-precision` validator is the exact path.

**Generated integers follow the draft's rule when deserializing.** Serde rejects `1.0` for an integer
type, so under `Numeric` a valid instance would fail to deserialize. Every value holding integers
(directly or through `Option`, `Vec`, maps, `Box`) reads through `json_schema_rs::integer`, which
accepts a whole number the type holds whatever its spelling, exactly (with `arbitrary_precision`, from
the text, never through `f64`). Under `Lexical`, serde's own integer `Deserialize` already is the rule.
The type node carries the rule, so two otherwise equal integer types of different drafts stay separate
types. A generated type alias of a std type (`pub type Root = Vec<i64>;`) has serde's `Deserialize`;
`json_schema_rs::integer::Integer<Root>` reads it by the rule.

#### number

**Codegen emits `f64`, bounded or not.** Bounds say nothing about precision: `f32` for a range that fits
it would turn a valid `0.123456789` under `(0, 1]` into `0.12345679` (a longitude bounded to ±180 keeps
about 7 significant digits) while the type still called it valid. typify, quicktype and pydantic also
use `f64`.

**Schema generation** writes each Rust numeric type's range as exact bounds (`u64` →
`0`..`18446744073709551615` as an integer, not a rounded float; `f32` / `f64` their finite range).

#### boolean

No draft differences in meaning; codegen emits `bool`.

#### minimum, maximum, exclusiveMinimum, exclusiveMaximum

Spec: [2020-12 validation §6.2.2–§6.2.5](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.2.2); [draft 4 validation §5.1.2](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.1.2), [§5.1.3](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.1.3)

| Draft | `exclusiveMinimum` / `exclusiveMaximum` | Setting |
|---|---|---|
| 4 (and earlier) | a **boolean** that makes `minimum` / `maximum` exclusive; requires the bound beside it | `ExclusiveBounds::BooleanModifier` |
| 6 and later | a **number** that is itself the bound | `ExclusiveBounds::Numeric` |

- **One model shape.** Parsing normalises the draft 4 form: `"minimum": m, "exclusiveMinimum": true` becomes
  `"exclusiveMinimum": m` with `minimum` removed; `false` is removed. A boolean with no `minimum` is a malformed
  draft 4 schema (§5.1.3 requires `minimum`; likewise `maximum`, §5.1.2) that changes nothing. Lenient parsing
  removes it (logged at debug); strict parsing (`disallow_unknown_fields`) rejects it with
  `InvalidKeywordValue`, as `MetaschemaCheck::Validate` does through the metaschema's `dependencies`. The
  validator and codegen never see it. Everything downstream (validator,
  codegen, serialization) then handles one form, and a normalised draft 4 schema serializes in the numeric
  form.
- Under `BooleanModifier` a numeric `exclusiveMinimum` is also accepted and kept as the bound it
  states: its meaning is unambiguous. Any other value (`null`, a string) is an `InvalidKeywordValue` that
  expects "a boolean", draft 4's type. Under `Numeric` a boolean is a parse error, like any keyword of
  the wrong type.
- A model read straight through serde or built in code is not normalised; the compiler applies the same
  rules to the boolean it finds in `extensions` ([Draft-4 normalisation](#draft-4-normalisation)). `JsonSchemaSettings::exclusive_bounds` overrides the draft.
- `minimumCanEqual: false` / `maximumCanEqual: false` in drafts 0 to 2 fill the same fields
  ([Drafts 0 to 2](#drafts-0-to-2)). Those drafts have no `exclusiveMinimum`, so the setting does nothing there.
- **Codegen.** Exclusive bounds count for integer type selection (`exclusiveMinimum: -1` with
  `exclusiveMaximum: 256` gives `u8`). Across an `allOf`, each bound keeps the tighter value, compared
  exactly; bounds no number satisfies give an uninhabited type.

#### multipleOf

Spec: [2020-12 validation §6.2.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.2.1); [draft 4 validation §5.1.1](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.1.1)

The test is exact, never an epsilon:

- **Both integers:** `%` in `i128`.
- **Otherwise each number is the decimal it was written as**: an integer as itself, an `f64` as the
  shortest decimal that round-trips to it (`0.1` is `1 · 10^-1`, not the binary value nearest it). That
  is what the author wrote and what the suite expects (`0.0075` is a multiple of `0.0001`; an exact
  rational of the binary values would say no). With both mantissas split into powers of 2, powers of 5
  and a rest coprime to 10, divisibility reduces to comparing exponents and one remainder, all within
  `u128` / `i64`, so `1e308` against `0.123456789` needs no big-integer arithmetic.
- **Why exact decimal:** neither draft says how to divide ("the result of the division … is an
  integer"), so implementations using `f64` division disagree on decimals
  (`optional/float-overflow.json` tests one case); exact decimal arithmetic agrees with the suite
  everywhere.
- **Valid values.** Every draft requires a value strictly greater than 0 (draft 4: "MUST be strictly
  greater than 0", metaschema `minimum: 0, exclusiveMinimum: true`; draft 6+: "MUST be a number,
  strictly greater than 0"), so parsing rejects `0` and negatives in lenient and strict mode alike. A
  hand-built model that bypasses parsing still gets a defined answer: only `0` is a multiple of `0`, and
  signs are ignored.
- **Draft differences:** drafts 2 and 3 call it `divisibleBy`, and drafts 0 and 1 have `maxDecimal`, a
  number of decimal places. All fill the same field ([Draft 3](#draft-3), [Drafts 0 to 2](#drafts-0-to-2)).
- **Codegen.** `multipleOf` does not change the emitted type; the generated type checks it (see
  [Self-validating types](#self-validating-types)). A constrained newtype's `#[json_schema(...)]`
  attributes carry one value: across a conjunction, the least common multiple of its values, in the same
  exact decimal arithmetic (`4` and `6` give `12`, `0.5` and `0.3` give `1.5`; typify merges the same way).
  A number is a multiple of each value exactly when it is a multiple of their LCM, so schema generation
  keeps the constraint. When the LCM does not fit in `u128` digits, or a `serde_json::Number` cannot hold it
  exactly (beyond `u64` or `f64` precision without `arbitrary-precision`), the attribute is left out rather
  than rounded; the self-validating type still checks every value.

### Strings

Spec: [2020-12 validation §4.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-4.1), [§6.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.3)

`type: "string"` means the same in every draft. String keywords ignore non-strings.

#### minLength / maxLength

Spec: [2020-12 validation §6.3.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.3.1), [§6.3.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.3.2); [draft 4 validation §5.2.1](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.5.2.1)

- **Length is Unicode code points** (`chars().count()`), not UTF-8 bytes, as the spec's "number of its
  characters as defined by RFC 8259" means.
- **Count keyword values.** All count keywords (`minLength`, `maxLength`, `minItems`, `maxItems`,
  `minProperties`, `maxProperties`, `minContains`, `maxContains`) share one rule. From draft 6 the value
  is a non-negative integer **by value**, so any number with a zero fraction below 2^64 is accepted
  (`2`, `2.0`, `2e0`, `-0.0` as `0`; the suite's "… with a decimal" cases) and stored as `u64`, so it
  serializes back as an integer. A fraction, a negative or a value of 2^64 or more is a parse error.
- **Draft 4** types them `integer` in its metaschema, and draft 4's integer is lexical, so `2.0` there is
  `JsonSchemaParseError::InvalidKeywordValue`, in lenient and strict mode alike. It follows the
  dialect's `integer_semantics` (the setting overrides it). The model stores `2.0` as `2`, so the
  written form is checked on the `Value`, in the same walk as strict parsing's unknown-key check. It
  covers count keywords the model does not hold too, because it decides whether the schema is valid.
- **Codegen.** Across an `allOf` the largest `minLength` and the smallest `maxLength` win.

#### pattern

Spec: [2020-12 validation §6.3.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-6.3.3), [2020-12 core §6.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-6.4); [draft 4 validation §3.3](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.3.3)

ECMA-262, unanchored (a match anywhere succeeds). Drafts 4 to 2019-09 ask for "the ECMA 262 regular
expression dialect"; 2020-12 adds the `u` flag "or equivalent" Unicode support. The dialect below
satisfies both, so no draft-specific setting exists. Everything here applies to `pattern`,
`patternProperties` and `format: "regex"`.

**Engine.** Patterns compile with `regress` (ECMA-262) in Unicode mode (`u`), so `\p{Letter}` is a
property escape and `.` matches a whole code point, as the suite's `ecmascript-regex` tests expect.
Each pattern compiles once per schema compilation, interned by source, so equal `pattern` and
`patternProperties` keys share one regex. A pattern that does not compile makes the schema unusable
(`CompileError::InvalidPattern`). `PatternMismatch::pattern` is an `Arc<str>` holding the interned source,
so every error against one pattern shares it.

**Accepted dialect** (`ecma_regex.rs`). The spec asks for Unicode **semantics**, not the stricter `u`
**grammar**, so we accept the ECMA-262 grammar without `u` and evaluate with `u` semantics. When
`regress` refuses a pattern, two constructs are rewritten once and it is compiled again (a pattern that
compiles is never rewritten, so its compile cost is unchanged):

- an identity escape of a character that is not a syntax character, `/` or `ID_Continue` (`\-`, `\:`,
  `\"`, ECMA-262 `IdentityEscape[~U]`) becomes `\u{…}`, always one atom, so it cannot merge with its
  neighbours into other syntax;
- a lone `]`, `{` or `}` (Annex B `ExtendedPatternCharacter`, normative only for browsers) is escaped.
  Every surveyed validator accepts them and real-world schemas use them. A `{` starting a braced
  quantifier is kept, so a quantifier with nothing to repeat stays an error, as in Annex B.

Everything else stays an error, reported for the pattern as written: identity escapes of
`ID_Continue` characters (`\a`, `\_`: invalid in both grammars; the suite requires `\a` to be an
invalid `format: "regex"`) and the other Annex B extensions (quantified lookaheads, class ranges with a
class escape, legacy octal escapes), which are outside the grammar the specs point to. A quantified
assertion is an error in both grammars (`^*`, `(?<=a)*`, `\b+`, `\B{2}`); `regress` accepts a quantified
`\b` or `\B`, so a linear scan refuses those after it compiles. A permanent test
enumerates every short pattern that compiles only after the rewrite and checks it matches like the
original without `u`.

**Lone surrogates** (`ecma_regex.rs`). A Rust string holds no surrogate, so a lone surrogate escape
(`\ud83d` with no low surrogate escape after it, `\u{d83d}`) matches nothing, but a quantifier with a
minimum of 0 still matches it zero times: `^a\ud83d*$` matches `"a"`, as Node.js does with `u`.
`regress` 0.12.0's backtracker fails the whole quantified term instead, so before `regress` sees a
pattern each lone surrogate escape outside a class becomes the empty class `[]`, which matches nothing
and repeats zero times. A surrogate pair written as two escapes (`\ud83d\ude00`) is one code point and
stays; inside a class a surrogate is a member or a range endpoint, which `regress` handles, so classes
stay as written. The linear engine translates lone surrogates to a class that matches nothing itself.

**Long alternations** (`ecma_regex.rs`). `regress` builds `a|b|c|…` as a chain nested one level per
alternative and walks it recursively, in time quadratic in its length: 60,000 alternatives (a 120 KB
string) overflow an 8 MiB stack, and a `format: "regex"` instance is untrusted input. So before
`regress` sees a pattern, every alternation of more than 8 alternatives is regrouped into a balanced
tree of non-capturing groups of at most 8 (`(?:a|…|h)|(?:i|…)`). Alternation is associative and tried
left to right, and the groups capture nothing, so matches and group numbers are unchanged. The rewrite
is linear in the pattern, however deep its groups nest: one scan counts each alternation's
alternatives, and a second writes the output once, slices of the pattern between the added `(?:` and
`)`. `regress` nests at most 256 disjunctions, so with at most 8 alternatives in each its recursion
fits a 2 MiB thread stack, also in a debug build. Both scans stop at a `(` nested past that limit,
which `regress` refuses without reading on. The added groups count towards the limit (one level per
factor of 8 in an alternation's length): a pattern nested within a few levels of it is refused when it
holds a long alternation, a guard against a crash (AGENTS.md).

`regress` lowers a named backreference to several groups of one name (`(?<n>a)|(?<n>b)|…` then
`\k<n>`) into a chain nested one level per group; 2,500 groups overflow a 256 KiB stack. Two or more
groups of a name are written out first as the concatenation of the numbered backreferences they stand
for, in group order, in a non-capturing group (`(?:\1\2…)`). That is exact under ECMA-262: at most one
group of a name takes part in a match, and a backreference to a group that did not takes part matches
empty, so the concatenation matches the participating group's capture and nothing else. (An
alternation would not: an unset group's alternative matches empty and wins.) It is flat, so it needs
no regrouping. A group name written with a `\u` escape is left to `regress`, which decodes it.

- **Why not refuse long alternations:** a length or count limit rejects valid patterns, an artificial
  limit; regrouping keeps every pattern `regress` could compile, bar the nesting case above.
- **Why not a separate grammar check for `format: "regex"`:** its verdict must be `regress`'s, and
  `pattern` compiles through `regress` anyway, so a second parser would have to track it exactly.

**Loops inside loops** (`ecma_regex.rs`, `EcmaRegex`). `regress` 0.12.0's backtracking backend loses
a loop's iteration count when a loop inside another loop starts over and the match later backtracks
into an earlier run of it. The count is then wrong: `(?:(?:a?b?)?c)*(?=x)` against `"ac"` pushes
backtracking states until memory runs out and the process aborts, and `(?:(?:a?a){2})+a` misses
`"aaa"`. A linear scan of the compiled pattern finds every quantified group or backreference inside a
quantified group, and such a pattern, unless the regular-subset automaton decides it (see *Fast path
for the regular subset*), is matched by `regress`'s PikeVM backend instead. That backend
copies every loop count into each path it tries, so it answers exactly as ECMA-262 does (backreferences
and lookaround included). Every other pattern keeps the backtracker. The scan over-reports rather than
under-reports (a quantified one-character group counts as a loop), which costs speed, never a verdict.

- **The real cost.** `regress` 0.12's "PikeVM" is not linear: it is a depth-first search that clones its
  whole state, every capture group and loop count, at each split, and holds about one pending state per
  byte of the string. Memory is linear in the string times the pattern's groups and loops: the hostname
  pattern `^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$` needs 152 MB on a 1 MB string (the backtracker
  4.6 MB), and 64 capturing groups inside a loop inside a loop need more than 4 GiB on 5 MB. Time is several
  times the backtracker's (10x on that hostname case); an unanchored pattern also loses `regress`'s
  first-character prefilter, so its search starts at every position (`(?:(?:ab)+c)+` over 10 MB of `z`:
  0.28 s against 0.001 s). An ambiguous loop outside the regular subset stays exponential in the string
  (see *What stays exponential* below).
- **A memory limit bounds it** (`PIKEVM_MEMORY_LIMIT`, 64 MiB). Before a match, the PikeVM's memory is
  estimated as the string's length in bytes × (1 + capturing groups + quantifiers) × 32 bytes, a bound
  over the measured cost (152, 105 and 137 bytes per byte against estimates of 256, 128 and 160). Over the
  limit no engine runs: validation fails with `PatternMemoryLimitExceeded` (pattern, string length,
  limit). Like `DepthLimitExceeded` it is a crash guard (AGENTS.md) and the whole result, never one failed
  branch, so `not` cannot pass on it; a `patternProperties` key too long to match fires it the same way.
  The hostname pattern admits 256 KiB, a thousand times the longest hostname. Strings that long under such
  a pattern can use `RegexEngine::Linear`, which needs no PikeVM. A constant, not a builder option: the
  limit only stands in for the upstream fix and goes with it.
- **Why not a backtracking budget:** `regress` 0.12.0 has no hook to stop a match; the estimate needs
  none, since it is decided before the match from the pattern and the string's length.
- **Why not refuse such patterns:** loops inside loops are common (`^([a-z0-9]+(-[a-z0-9]+)*\.)+[a-z]+$`)
  and valid ECMA-262; refusing them is an artificial limit.
- **Why not a patched or vendored `regress`:** a crates.io release cannot depend on a git fork, and a
  copy of the engine is code we would have to maintain.
- **`regress` is pinned to `=0.12.0`** (root `Cargo.toml`): `regress::backends` is `#[doc(hidden)]`, outside
  semver. The pin, the PikeVM routing and its limit go once a release holds the upstream fix (941e2d8 on
  `master`, ridiculousfish/regress#219).

**Fast path for the regular subset** (`simple_pattern.rs`, inside `EcmaRegex`). `regress` backtracks
and allocates on every match, and an ambiguous loop (`^(a+)+b$`, `^(a|aa)+b$`, `^(a*)*b$`) makes it
try every way to split the string: exponential time, and even `a*c` is quadratic. A pattern with no
backreference, lookaround or word boundary (literal characters, `.`, `\d` `\w` `\s` and their
negations, classes, groups, named groups, alternation, quantifiers, `^` / `$` only at the edges of a
top-level alternative) describes a regular language, so whether it matches does not depend on the
order a backtracker tries paths. Such a pattern compiles to a Glushkov automaton (at most 128 states,
one `u128` state set) determinized to at most 256 states: its verdict is exactly `regress`'s, it reads
each character once and allocates nothing, so every ambiguous loop in the subset is linear in the
string. ASCII runs one table lookup per byte; a non-ASCII character is decoded and found by binary
search among the intervals no set of the pattern splits (U+0080 to U+10FFFF cut where any class, `.`
or `\s` changes), each interval a column of the table. Every caller goes through it: `pattern`,
`patternProperties`, and reverse codegen's name checks. Determinizing costs
compile time per distinct pattern; a bitset simulation without it compiled faster but matched slower.

- **What stays exponential:** a pattern outside the subset, under the default `Ecma` engine: one with a
  backreference, lookaround, `\b`, a `\p{…}` property, a `\u` escape, a flag group, `^` / `$` inside a
  group, more than 128 positions or more than 256 automaton states (`^(\p{L}+)+$`, `^(a+)+\1$`,
  `(?=(a+)+b)` against a long non-matching string). Both `regress` backends can take time exponential in
  the string there. `RegexEngine::Linear` bounds all of them but backreferences and lookaround, which it
  refuses.
- **Why not a step budget for the rest:** `regress` 0.12.0 has no hook to stop a match, and its matcher
  is private; a budget means vendoring it (see *Loops inside loops*). A length cap before the match
  would refuse valid strings well below any cost worth stopping.
- **Why `\p{…}` and case folding are outside the subset:** each would have to match `regress` code
  point for code point, through tables of its own.

**Untrusted schemas: the linear engine** (`RegexEngine::Linear`, `linear_regex.rs`). A schema author
can make one `regress` match take time exponential in the string (`^(a+)+$` against `aaa…b`). `Linear`
runs `pattern` and `patternProperties` on the `regex` crate, linear in the string for every pattern.

- A pattern first compiles as ECMA-262, so both engines reject the same invalid patterns with the same
  reason. Its `u`-grammar form is then translated construct by construct into a `regex` pattern that
  matches the same strings (ECMA-262's `.`, `\d`, `\w`, `\s`, `\b` written out; every literal escaped so
  nothing means something else in `regex`; groups non-capturing; surrogate pairs joined, lone surrogates
  matching nothing).
- **What has no linear-time form is refused, never approximated:** a backreference, lookaround, or a
  property name `regex` lacks is `CompileError::InvalidPattern`. The regular-subset automaton still
  answers first under either engine (its verdicts are exact).
- **Memory is bounded by default.** A pattern's compiled program is capped at 10 MiB (`regex`'s own
  default), so the 22-byte `^(?:\p{L}{300}){300}$`, which asks for 4 GiB, is
  `CompileError::InvalidPattern` instead of exhausting memory. Choosing `Linear` is enough to be safe;
  `regex_size_limit` raises or lowers the cap (`None` keeps 10 MiB), a guard against exhausted memory
  that AGENTS.md allows. The lazy DFA's cache keeps `regex`'s 2 MiB default whatever the cap: it is a
  cache, not a limit on what is accepted, so a full one costs speed, never a verdict, and a long string
  cannot grow it.
- `format: "regex"` stays ECMA-262 under either engine: it parses the string, never matches with it.
- **Under the default `Ecma` engine, memory is bounded too, for one case:** a pattern with a loop inside a
  loop runs on `regress`'s PikeVM, whose memory grows with the string; a match estimated over 64 MiB is
  not run and fails with `PatternMemoryLimitExceeded` (see *pattern*, *Loops inside loops*). Time is
  bounded only for patterns in the regular subset (see *Fast path for the regular subset*); elsewhere only
  `Linear` bounds it.
- **Why not a time limit on `regress`** (as corvus's `pattern_match_limit` or jsonschema's
  `backtrack_limit` on fancy-regex): `regress` has no hook to stop a match, and a linear engine removes
  the cost instead of capping it.
- **Why opt-in:** the spec requires ECMA-262, backreferences and lookaround included, so the default
  stays spec-exact; refusing a few constructs is the price of bounded time on untrusted input.
- **Why not on the macro or generated types:** their schema is the developer's own, read at build time.
- **Why behind the `linear-regex` feature:** `regex` noticeably grows the CLI binary and every run's
  peak memory, even trimmed to the Unicode tables the translation needs (`\d`/`\w`/`\s` are written
  out, so no Perl-class or case-folding tables), a cost every user would pay for an option few use.

**Codegen.** Two different patterns in one `allOf` both apply: the field's `pattern` attribute is
`^(?=[\s\S]*?(?:a))(?=[\s\S]*?(?:b))`, each lookahead an unanchored search over the whole string, as
`pattern` is.

### format

Spec: [2020-12 validation §7](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-7); [2019-09 validation §7](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-validation-02.html#rfc.section.7); [draft 7 validation §7](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.7); [draft 4 validation §7](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.7)

#### Assertion or annotation

| Draft | Default | What the spec says |
|---|---|---|
| 0 to 3 | asserted | a validator MAY check; the suite's `format-assertion` cases cover draft 3 |
| 4, 6, 7 | asserted | an implementation SHOULD check, with an option to turn it off |
| 2019-09 | annotation | the metaschema declares the format vocabulary `false`; asserting is optional |
| 2020-12 | annotation | assertion "MUST be disabled by default"; asserted with the `format-assertion` vocabulary (a custom metaschema listing it, see [Drafts, dialects and vocabularies](#drafts-dialects-and-vocabularies)) |

`JsonSchemaSettings::format_mode` overrides either way. In annotation mode the validator runs no format
check. Non-strings are ignored.

**A format is checked only in the drafts that define it** (drafts 0 to 3: `date`, `date-time`, `email`,
`ip-address`, `ipv6`, `regex`, `time`, `uri`, and in draft 3 `color` and `host-name`; draft 4: `date-time`, `email`, `hostname`,
`ipv4`, `ipv6`, `uri`; draft 6 adds `json-pointer`, `uri-reference`, `uri-template`; draft 7 adds
`date`, `time`, `idn-email`, `idn-hostname`, `iri`, `iri-reference`, `regex`, `relative-json-pointer`;
2019-09 adds `duration`, `uuid`; draft 5 has draft 4's and `uriref`, which draft 6 renamed `uri-reference`).
Elsewhere it is an unknown format.

**Known, not checked** (drafts 0 to 3): `phone`, `style`, `utc-millisec`, and in drafts 0 to 2 the address
formats, media types and `color`. The texts give no grammar for them: drafts 0 to 2 say only "a CSS color",
of no CSS version, where draft 3 names CSS 2.1. Any string passes, and `UnknownFormats::Reject` accepts the
name.

**Unknown formats.** Ignored by default (drafts 4 to 2019-09: unknown formats SHOULD be ignored, and many
schemas use custom names as documentation), except under the 2020-12 `format-assertion` vocabulary, which MUST
fail on them
([§7.2.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-7.2.3)),
so there it is `CompileError::UnknownFormat`. `UnknownFormats::Reject` (opt-in) makes every unknown format a
compile error wherever formats are asserted, so a typo (`"emial"`) or a format the draft lacks (`uuid` in
draft 7) is reported instead of silently accepting every string; it matches jsonschema-rs
`should_ignore_unknown_formats(false)`, ajv `strict` and JsonSchema.Net `OnlyKnownFormats`. It never rejects
where formats are annotations: nothing is checked, so nothing is unknown. User-defined formats are checked in
every draft and replace a built-in of the same name (see [Validator](#validator)).

#### Checks

Hand-written, allocation-free. Spec choices the code cannot show:

- `date-time`, `time`: RFC 3339; a leap second is valid only at `23:59:60` UTC. `duration`: RFC 3339
  appendix A. The `time` of drafts 0 to 3 is `hh:mm:ss`. It names no zone, and a leap
  second falls at a different local minute in each, so second 60 is valid in any minute.
- `ip-address` is `ipv4` and `host-name` is `hostname`, and an error names them so.
- `color` (draft 3): a CSS 2.1 color: a keyword (system colors included), `#rgb`, `#rrggbb` or `rgb()`.
- `email` / `idn-email`: RFC 5321 / 6531, quoted local parts and address literals included.
- `uri`, `uri-reference`, `iri`, `iri-reference`: `fluent-uri`. `uri-template`: RFC 6570 level 4, with
  literals as corrected by Verified Errata 6937 (so `'` is a literal); non-ASCII literals are RFC 3987
  `ucschar` / `iprivate`.
- `regex`: compiles under the [pattern](#pattern) dialect.

**`hostname`** is RFC 1123 section 2.1 with A-labels: LDH labels of 1–63 characters, no leading or
trailing hyphen, at most 253 characters. Hyphens in both the third and fourth positions (RFC 5890
"R-LDH") stay valid, since RFC 1123 allows them and the suite asserts `ab--cd.example`. The spec allows
"host names produced using the Punycode algorithm specified in RFC 5891, section 4.4", so a label
starting `xn--` (any case) must be a real A-label (RFC 5891 §5.3): its Punycode (RFC 3492, Verified
Erratum 265) decodes to a U-label with a non-ASCII code point that is NFC and valid by RFC 5891 §5.4 /
RFC 5892, and encodes back to exactly the lowercased input (`xn---9uc` fails). A name with a
right-to-left A-label must also satisfy the RFC 5893 Bidi rule (RFC 5891 §4.2.3.4 makes it a MUST).

**`idn-hostname`** follows the JSON Schema format registry: "IDNA2008 using the UTS #46 mapping". The
check is UTS 46 §4 processing, Nontransitional, with `UseSTD3ASCIIRules`, `CheckHyphens`, `CheckBidi`,
`CheckJoiners` and `VerifyDnsLength`: map each code point (deviations ß, ς, ZWJ, ZWNJ kept), split at
`.` (so mapped U+3002, U+FF0E, U+FF61 separate labels), NFC each label. An ASCII label is then a
`hostname` label, except that an R-LDH label other than `xn--` is invalid (`CheckHyphens`); an `xn--`
label, including one the mapping produced, is an A-label as above. Any other label is a U-label by RFC
5891 §5.4 and RFC 5892, with every `CONTEXTJ` / `CONTEXTO` rule met for every occurrence (Verified
Erratum 3312), and its A-label fits 63 octets (RFC 5890 §2.3.2.1 with Verified Errata 4695, 4696).

- **Validity is IDNA2008's table, not UTS 46's `valid` status**, so code points UTS 46 marks valid only
  for IDNA 2003 compatibility (`NV8`: U+0640, U+3031–U+3035, U+302E, U+303B) stay invalid, as the suite
  requires.
- A Bidi domain name (a label containing R, AL or AN, RFC 5893 §1.4) needs every label, ASCII ones
  included, to satisfy RFC 5893 §2. `idn-email` checks its domain the same way.

**Unicode tables are ours** (`idna_table.rs`, `uts46_table.rs`, `nfc_table.rs`, generated by
`research/scripts/gen_idna_table.py` from one Unicode version, which also asserts the assumptions the
code makes), rather than the `idna` and `unicode-normalization` crates', so every table is the same
Unicode version and the check stays allocation-free: a label maps into a fixed buffer of 63 × 4 code
points (the longest canonical decomposition), which is exact, since a longer label cannot fit 63
characters after NFC.

#### Typed formats (codegen)

A string with one of these formats gets a Rust type instead of `String`:

| format | Rust type | feature |
|---|---|---|
| `uuid` | `uuid::Uuid` | `uuid` |
| `date-time` | `chrono::DateTime<chrono::FixedOffset>` | `chrono` |
| `date` | `chrono::NaiveDate` | `chrono` |
| `ipv4` / `ipv6` | `std::net::Ipv4Addr` / `Ipv6Addr` | none |

Chosen by probing each candidate against the suite's `format-assertion` cases:

- `chrono::DateTime<FixedOffset>` accepts every valid RFC 3339 date-time and keeps the offset and a leap
  second. Rejected: `jiff::Timestamp` (converts to UTC, losing the written offset, and turns `:60` into
  `:59`) and `jiff::Zoned` (needs a `[time zone]` suffix, so rejects every RFC 3339 string). For `date`
  both crates work; one crate for both formats wins. `chrono` is built without default features.
- `Ipv4Addr` / `Ipv6Addr` accept exactly the suite's valid addresses and need no crate, so no feature.
- `time` stays `String`: no type holds a time of day with an offset (`chrono::NaiveTime` drops it).
- `uri` stays `String`: `url::Url` (WHATWG) rejects valid RFC 3986 URIs (a port above 65535, a
  `[v1.x]` literal), normalizes others (no round trip), and pulls in many crates.
- Every other format has no matching type.

Types are rendered as full paths, so a schema's own `$defs` named `DateTime` or `Ipv4Addr` keeps its
name; only `Uuid` is imported.

**The parsers are looser than the formats** (`Uuid::parse_str` takes braced and `urn:uuid:` forms,
`chrono` an unpadded `2024-1-5` and lowercase `t` / `z`, `Ipv6Addr` respells embedded IPv4). So where
the dialect asserts the format, the field is still a constrained newtype that checks the string with the
validator before parsing it (see [Codegen](#codegen)). In annotation mode the typed field accepts what
its parser accepts.

**`FormatTypes::Typed` (the default) types these formats whatever the format mode, a deliberate
divergence from 2019-09 and 2020-12**, where `format` is an annotation by default and every string
satisfies `"format": "uuid"`. Why: a schema author who writes `uuid` (or `date-time`, `ipv4`) means one,
and a `String` field would lose that. The drafts made `format` an annotation because validators checked
formats inconsistently (loose or strict `email`, `hostname`) and many schemas used `format` as
documentation; neither applies to these single-definition formats. This is the one place codegen's
default is not the spec-faithful choice (AGENTS.md, *Priorities*). `FormatTypes::FollowDialect` is
spec-exact: the typed field only where a conjunct's dialect asserts the format, else `String`. With
`Typed` in annotation mode, a string that is not one passes the validator but fails to deserialize into
the typed field.

**Schema generation.** These types implement `ToJsonSchema` as `{"type": "string", "format": ...}`,
inlined as scalar leaves rather than `$defs` entries. That follows from the impl, not the field's
tokens, so a user's own type named `Uuid` deriving `ToJsonSchema` is a named type with its own `$defs`
entry. The validator checks `uuid` with or without the `uuid` feature.

### Content

Spec: [2020-12 validation §8](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-8); [2019-09 validation §8](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-validation-02.html#rfc.section.8); [draft 7 validation §8](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.8)

| Draft | Keywords | Default here | What the spec says (§8.2) |
|---|---|---|---|
| 4, 6 | none | not keywords (ignored, or rejected by strict parsing) | |
| 7 | `contentEncoding`, `contentMediaType` | asserted | they "function as both annotations and as assertions"; implementations MAY assert and SHOULD offer an option to disable it |
| 2019-09, 2020-12 | plus `contentSchema` | annotations | implementations "MUST NOT automatically decode, parse, and/or validate the string contents by default"; they MAY offer it, reporting each decoded document's result separately |

The dialect's `content_mode` decides; `JsonSchemaSettings::content_mode` overrides it, which is the
off switch draft 7 asks for.

**Why draft 7 asserts by default:** correctness first. Draft 7 allows it, its optional suite
(`optional/content.json`) expects it, and the `jsonschema` crate and fastjsonschema do the same (others
assert only behind an option, or never). Under 2019-09 and 2020-12, `ContentMode::Assertion` is an
explicit opt-in beyond the spec's default: a failure is then an ordinary validation error, not a
separate result.

**What is checked** (strings only):

- `base64` (name case-insensitive, as MIME's are): RFC 4648 §4, standard alphabet, length a multiple of
  four, at most two `=` only at the end; no whitespace or URL-safe characters. Non-zero pad bits are
  accepted (§3.5 lets a decoder reject them, but does not require it).
- `application/json` and any `+json` type (RFC 6839): a JSON text, after decoding when `base64`.
  Parameters and case are ignored.
- Any other encoding or media type is an annotation, and so is a media type under an encoding that
  cannot be decoded (the content cannot be read). A string that does not decode fails only its
  encoding.
- `contentSchema` is an annotation in every mode: we never validate the decoded document against it.

**User encodings and media types** (`CompiledSchemaBuilder::content_encoding`, `content_media_type`
and their `without_` forms). An encoding is a decoder whose bytes the media type then checks. Media
types match by essence (lowercase `type/subtype`), so registering or removing `application/json` covers
that type only and leaves the `+json` rule for the rest. A user entry wins over the built-in; they apply
only where `content_mode` asserts. They resolve at compile time into a boxed payload behind an `Arc`, so
the compiled keyword keeps its size and the evaluator has no new arm. Two compilations compare equal only
when they share the registration (`Arc::ptr_eq`): closures cannot be compared. Not on the CLI or the
macro: a decoder is code, and turning every content check off is the `content_mode` setting.

**Codegen.** A string whose content keywords are checked becomes a constrained newtype, validated
through the embedded schema like a checked `format`; the embedded schema keeps `contentEncoding` /
`contentMediaType` and drops `contentSchema`. Where they are annotations the field stays `String`.
Codegen reads only the built-in encodings and media types, as it does for formats.

### Annotations

Spec: [2020-12 validation §9](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9); [2019-09 validation §9](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-validation-02.html#rfc.section.9); [draft 7 validation §10](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.10); [draft 6 validation §7](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.7); [draft 4 validation §6](https://json-schema.org/draft-04/draft-fge-json-schema-validation-00.html#rfc.section.6)

None of these affects validation. They are accepted whatever `$schema` says (a keyword a draft lacks is
still stored).

| Keyword | Drafts |
|---|---|
| `title`, `description`, `default` | all |
| `examples` | 6 and later |
| `readOnly`, `writeOnly` | 7 and later |
| `deprecated` | 2019-09 and later |

Across an `allOf` (and a `$ref` target), codegen collects the annotations of every applied subschema,
as [2020-12 core §7.7.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-7.7.1)
collects them. A `$ref` names a shared type, so annotations beside it do not re-annotate that type, and a
branch with nothing but annotations (`{"examples": [...]}`) follows the same rule: it is never part of a
type's identity, and it applies only beside a branch that shapes the type without a `$ref` in between.
`{"allOf": [{"$ref": "#/$defs/Base"}, {"description": ...}]}` is plain `Base`, exactly like
`{"$ref": "#/$defs/Base", "description": ...}`; `Base`'s own annotation-only branches describe it wherever
it is referenced. Giving each annotated use its own type instead would split one definition into
renamed copies (`Base0`, `Base1`, ...) that hold the same values, and a title on such a branch cannot
name a shared type without that split, so it names nothing there.

- `examples`: every subschema's values, concatenated in conjunction order with duplicates kept, the flat array
  draft 7 ([§10.4](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.10.4))
  asks for.
- `deprecated`: `true` when any subschema says `true`
  ([2020-12 validation §9.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.3)),
  for types and for a property declared in several conjuncts.
- `title`, `description`, `$comment`, `default`, `$id`: one value each, and the specification does not say which
  wins when subschemas disagree. Codegen takes the first in conjunction order (discovery order: the schema
  itself, then its `$ref` target and `allOf` branches depth first), so the result is deterministic and the
  outermost schema's wording wins.

In deduplication, `DedupeMode::Full`
compares every annotation and `Functional` only `title` (see [Codegen](#codegen)); a schema `default` that
becomes an `impl Default` always takes part.

#### title

Spec: [2020-12 validation §9.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.1)

**Model name source.** A non-empty `title` names the generated type by default
(`ModelNameSource::TitleFirst`); `PropertyKeyFirst` prefers the property key. `title` is the name the
schema author chose for the type. Most generators do the same (typify, quicktype, datamodel-code-generator,
and the PHP, Kotlin and C# ones); schemafy ignores `title`; go-jsonschema and jsonschema2pojo make it
configurable, as we do. `CodeGenSettings::root_name` and then a `$defs` key outrank either; the full
naming order is in [Name allocation](#name-allocation).

#### description

Spec: [2020-12 validation §9.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.1)

Codegen writes it as `///` docs on the struct, enum or field; empty or whitespace-only is no
description.

**Rendered for the lints.** A description is plain text, but `///` is Markdown that clippy's
documentation lints and rustdoc check, and generated code is a module of the consumer's crate, so it
cannot opt out. Copied verbatim it fails them (`max_retries` without backticks, a bare URL, `<port>` as
an HTML tag, `[x::y]` as a broken intra-doc link, an unlabelled fence compiled as a doctest, a lazy list
continuation, a tab). So it is rendered as Markdown showing the same text (`doc_text.rs`):

- identifiers `doc_markdown` flags go in backticks, found with clippy's own word splitting so nothing it
  checks is missed, and also when clippy's `doc-valid-idents` would exempt them, since a consumer can
  configure that list away;
- URLs become autolinks without trailing punctuation (a one-letter scheme such as `C:/tmp`, which rustdoc
  treats as a URL but cannot autolink, gets backticks); `\ < > [ ]` are escaped;
- every fence is labelled `text` (rustdoc highlights only Rust, so nothing is lost, and no fence becomes
  a doctest);
- control and bidirectional formatting characters, which rustc rejects in comments, become `\u{..}`.

**Lossless round trip.** When the rendered lines do not read back (through the derive's trimming) as the
description, the item also carries `#[json_schema(description = "...")]`, which the derive prefers to
doc comments, so backticks and escapes never reach the reverse-generated schema. Plain prose, the common
case, needs no attribute.

**Schema generation** reads doc comments as `description`. A doc value that is a macro rustc expands to
a string (`#[doc = include_str!("README.md")]`, `concat!`) is emitted as an expression and evaluated,
rather than skipped, so no doc text is dropped.

#### default

Spec: [2020-12 validation §9.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.2)

**Validator.** `validate` and `is_valid` ignore it, as the spec requires.
`CompiledSchemaBuilder::apply_defaults(true)` makes `CompiledSchema::validate_mut(&mut instance)` insert
the `default` of every missing property, then validate the filled instance: the opt-in divergence users of
ajv `useDefaults`, valico `supply_defaults` and similar expect. Which schemas insert defaults is the rule
of [Changing the instance](#changing-the-instance-validate_mut).

- A missing property takes its own subschema's `default`, else that of the first schema it applies in
  place (a `$ref` target). Before 2019-09, `default` beside `$ref` is ignored with the other siblings.
- **A default is inserted whole and never filled in further:** a recursive schema
  (`{"properties": {"a": {"$ref": "#", "default": {}}}}`) would otherwise grow the instance without
  end, and a default is the author's complete value. It is not coerced either.
- Missing tuple items are not padded: an array has no absent positions short of its length.
- The filled instance is validated as usual, so a non-conforming default is reported; the defaults stay
  in place either way.
- **One entry point:** `validate_mut` replaced `validate_with_defaults` (removed, not deprecated), so
  defaults, coercion and removal share one walk and one rule for which schemas change the instance.

**Codegen: the generated type holds the instance, not the instance with defaults applied**, so a
deserialize → serialize round trip writes back exactly the keys the instance had.

- An optional property with a `default` is `Option<T>` with no serde default: absent is `None` and is
  not serialized.
- A required property with a `default` is required: absence is a deserialize error, as the schema says.
- The default is exposed as a `<field>_or_default()` accessor (for a scalar default that fits the type)
  and as `#[json_schema(default = ...)]` for a string, number or boolean default, which schema
  generation reads back. A `null`, array or object default has neither: there is no attribute literal
  for it. `schema_defaults` adds an `impl Default` built from the defaults, to every struct, enum,
  union and newtype whose schema (or, for a struct, a property) has one, recursive array and map
  newtypes (`struct A(pub Vec<A>)`) included.
- **Whether a default fits the Rust type is a graph search.** `Option`, `Box`, a union and a held type
  read the same value as the types they lead to, so for one value each of those types is visited once,
  however many union variants or cycles lead to it, and the answer for a nested value is kept. Following
  every path instead doubles the work per level of a union whose variants name the union itself
  (`{"default": 1, "anyOf": [{"$ref": "#"}, {"$ref": "#"}]}`). A held type is asked about the whole object,
  not about the keys the structs around it leave: it names none of theirs and takes any key it does not name
  (see *allOf*), so the answer is the same. Asking per set of keys left would visit a type once per set, of
  which there can be exponentially many.
- **Rejected: materializing the default** (`#[serde(default = "fn")]`): every defaulted option would be
  written back out, so `{"tabWidth": 4}` would come back as a different instance, and a required field's
  absence (an invalid instance) would be accepted. typify, go-jsonschema, jsonschema2pojo, NJsonSchema,
  pydantic / datamodel-code-generator and others materialize it; schemafy drops the default;
  Corvus.JsonSchema keeps the JSON untouched and returns the default from the getter, the design we
  follow.

#### examples

Spec: [2020-12 validation §9.5](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.5); [draft 6 validation §7.4](https://json-schema.org/draft-06/draft-wright-json-schema-validation-01.html#rfc.section.7.4)

Codegen writes each example as compact JSON in a `json` block under `# Examples` in the item's docs,
fenced with more backticks than any run inside it so no lint reads the JSON as prose. The item then
states its description in `#[json_schema(description = "...")]` (empty for none), so the section is not
read back into `description`.

#### deprecated

Spec: [2020-12 validation §9.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.3)

The validator emits no deprecation warnings. Codegen puts `#[deprecated]` (with the description's first
line as its note, when there is one) on the field, struct or newtype.

**Deprecated types in generated code.** rustc reports every mention of a deprecated item as the
consumer's use, and generated code names its own types everywhere (derives, `self_validating_types!`,
builders, fields, union variants, aliases), so `-D warnings` builds would fail. Only the consumer's own
uses should warn:

- The library's macro and derive expansions carry `#[allow(deprecated)]`, as serde's derive does
  (`#[expect]` would fail where no deprecated type is named). This crate forbids `allow_attributes`,
  which also fires on in-crate expansions, so the tests expanding those macros live in
  `json_schema_rs/tests`.
- Written generated source cannot carry `#[allow]` (the generated-code lints forbid it), so each field,
  variant, alias or flattened map whose type names a deprecated item carries `#[expect(deprecated)]`,
  always fulfilled there. A mention inside the deprecated item itself is exempt, since rustc does not
  fire there (a self-referencing deprecated struct; in a mutual pair only the other item's mention
  counts). Default accessors naming a deprecated item get the same `#[expect]`.
- A std `derive(Eq)` asserts each field's type is `Eq` in code no attribute reaches, so an item naming a
  deprecated item writes `impl ::core::cmp::Eq for Name {}` instead, also replacing a user-requested
  `Eq` derive.

#### readOnly / writeOnly

Spec: [2020-12 validation §9.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.4); [draft 7 validation §10.3](https://json-schema.org/draft-07/draft-handrews-json-schema-validation-01.html#rfc.section.10.3)

Annotations only, as the spec leaves acting on them to the application. The validator reports them as
annotations, and they do not affect deduplication or `TypeConversion` matching.

By default (`CodeGenSettings::read_write_only = FollowRequired`) codegen ignores them: generated types read
and write every property, and a required property is a plain field. `ReadWriteOnly::Optional`
(`--cgs-read-write-only optional`, macro `read_write_only = Optional`) makes a required property marked
`readOnly: true` or `writeOnly: true` an `Option` field, so one type reads both an API's request body
(without the server-set `id`) and its response (without the client-only `password`):

```rust
// {"required": ["id", "name"], "properties": {"id": {"type": "integer", "readOnly": true}, "name": {"type": "string"}}}
pub struct Pet {
    pub id: Option<i64>, // `i64` under FollowRequired
    pub name: String,
}
```

- **The mark is found in the property's own schema, a `$ref` target and `allOf` branches**, followed
  recursively (a ref loop ends the search). A mark beside a `$ref` counts only where the dialect evaluates
  `$ref` siblings (2019-09 and later), as validation reads it.
- **Read in every draft.** The keywords arrived in draft 7, but OpenAPI 3.0 schemas follow draft 4 and keep
  them, so an earlier draft's `readOnly` counts too.
- **Only the Rust shape changes.** `validate()` and `TryFrom<Value>` still report the missing property, since
  the schema still requires it; validating by access direction is a separate concern.
- **Rejected: separate request and response types** (`PetRequest` without `id`, `PetResponse` without
  `password`). That doubles every type reachable from a marked property and needs to know which schemas
  are request bodies and which are responses, which only an OpenAPI document's operations tell.

### Changing the instance (`validate_mut`)

`CompiledSchema::validate_mut(&mut Value)` changes the instance as `CompiledSchemaBuilder` asks, then
validates it like `validate`. Three opt-in changes, each a divergence from the specification (which
never changes the instance) that users of ajv expect: `coerce_types` (ajv `coerceTypes`),
`remove_additional` (ajv `removeAdditional`) and `apply_defaults` (ajv `useDefaults`, see
[default](#default)). The CLI's `--coerce-types`, `--remove-additional` and `--apply-defaults` print the
changed payload when it conforms. Generated types do the same with the settings of the same names
([Changing what a generated type reads](#changing-what-a-generated-type-reads)).

- **`validate` and `is_valid` are untouched:** a separate method keeps their `&Value` signature, and the
  settings and `default` values sit in cold fields only `validate_mut` reads.
- **One walk, value by value, with an explicit stack** of disjoint `&mut` borrows of the values (no
  recursion and no paths, so instance depth costs heap, not stack, and reaching a value is O(1)). At each value it gathers every schema that applies to it in place, then: coerces it, removes
  members, inserts defaults, and queues its members and items with the schemas that apply to each. A
  removed member is never visited; an inserted default is never visited (so neither coerced nor filled).
- **Only schemas that apply whatever the value holds change it:** `$ref` and `allOf` in place;
  `properties`, `patternProperties`, `additionalProperties`, `items`, `prefixItems` (array `items` and
  `additionalItems` before 2020-12) to members and items. `anyOf`, `oneOf`, `not`, `if` / `then` /
  `else`, `dependentSchemas`, `contains`, `unevaluated*` and dynamic references never change it.
  - Why: whether a branch applies depends on the instance, so a change made for a branch can make a
    valid instance invalid, or depend on branch order. ajv's well-known pitfall: under `removeAdditional`,
    `anyOf: [{properties: {a}, additionalProperties: false}, {properties: {b}, ...}]` strips `b` while
    trying the first branch, and the second branch then fails. Here branches never change anything, and
    the verdict is the verdict of the changed instance, which is deterministic.
  - Rejected: change from the first branch that passes. It is order-dependent and needs a trial
    evaluation per branch; it stays open if users ask for it.

**Coercion** (`CoerceTypes::Scalars`, `Arrays`). A value is coerced only when some `type` that applies
fails it; the result must satisfy **every** `type` that applies (an `allOf` of `type`s is their
intersection). Targets are tried in a **fixed order, string, number / integer, boolean, null**, and the
first conversion every `type` accepts wins, whatever order the schema lists the types in.

- Example: `"1"` under `{"type":["integer","boolean"]}` becomes `1`; `true` under
  `{"type":["integer","string"]}` becomes `"true"` (string comes first), not `1`.
- Why fixed: `type` is parsed into a `TypeSet`, a bitset, so the order written in the schema is lost.
  Keeping it would cost every schema a list for a feature few use; a fixed order is also one answer
  for every schema, the order ajv uses.
- Documented where users look: `CompiledSchemaBuilder::coerce_types`, `CoerceTypes`,
  `validate_mut`, the README and `--coerce-types --help`.

| From → to | string | number / integer | boolean | null |
|---|---|---|---|---|
| string | | JSON number literal only (`"1e3"`, not `" 5"` or `"+5"`); an integer literal stays an integer (`"-0"` is `0`) | `"true"` / `"false"` | `""` |
| number | its text; integral without fraction (`2.0` is `"2"`, `-0.0` is `"0"`), as JavaScript's `String` | | `1` / `0` | `0` |
| boolean | `"true"` / `"false"` | `1` / `0` | | `false` |
| null | `""` | `0` | `false` | |

- `integer` follows the draft: `"1.0"` becomes `1.0`, an integer from draft 6 on, but not in draft 4.
- Objects and arrays never become scalars. `Arrays` also wraps a scalar into `[x]` (coercing `x` to the
  items' type happens when the item is visited) and unwraps a one-item array where no array is allowed.
- **A scalar is wrapped only when the wrapping ends.** An array of arrays of integers turns `1` into `[[1]]`.
  Under a recursive schema such as `{"type":"array","items":{"$ref":"#"}}`, the item of every array must be
  an array again, so no number of arrays makes a scalar valid: it stays as it is and validation reports it.
  - How: before the first array, the schemas of the first item, of its first item and so on are followed
    without touching the value, until some level accepts the scalar, converts it or refuses an array (then
    that many arrays are added), or until the same set of schemas comes back (then none is). Comparing whole
    sets keeps a schema that two levels share without recursion from looking like a cycle.
  - Cycles of different lengths that apply together bring the same set back only after their least common
    multiple, which can grow exponentially with the schema. So more arrays than the schema has nodes also
    counts as never ending; without recursion no schema asks for that many.
  - Following them that far costs up to the square of the schema's size, so a wrapping found never to end is
    remembered for the rest of the call: many scalars under one recursive schema follow it once. The answer
    depends on the scalar too (a level that takes integers ends the wrapping of `1`, not of `"a"`), but only
    on the types it has or converts to, so those are part of what is remembered.
  - ajv (8.20.0, `coerceTypes: "array"`) wraps until the call stack overflows and throws a `RangeError`,
    leaving the value thousands of arrays deep, so it has no result to match.
  - Rejected: wrap once, then stop (`[1]`). It changes the value without bringing it closer to valid.

**Removal** (`RemoveAdditional::Disallowed`, `Undeclared`).

- `Disallowed` removes a member that an applying `additionalProperties: false` rejects (one not named by
  its `properties` nor matched by its `patternProperties`).
- It also removes a member that an applying `unevaluatedProperties: false` would surely reject: one no
  schema reachable in place from it could evaluate, through `$ref`, `allOf`, `anyOf`, `oneOf`, `if` /
  `then` / `else` and `dependentSchemas`, whichever branches pass. That is conservative: a member any
  branch could evaluate stays, so validation reports it if the branch fails. An `additionalProperties`
  or non-`false` `unevaluatedProperties` schema, or a dynamic reference, in reach keeps every member.
- `Undeclared` also removes the members no schema in that reach declares, when some of them declare
  members (`properties`, `patternProperties`): a missing `additionalProperties` is read as `false`. A
  name `required`, `dependentRequired` or array `dependencies` mentions counts as declared: removing it
  would turn a valid object invalid. An
  explicit `additionalProperties` schema (or `true`) keeps them, unlike ajv's `"all"`, which removes even
  those: the author wrote that they are allowed.
- A pattern too long to match within the regex memory limit keeps the member; validation reports it.
- Rejected: ajv's `"failing"` (remove members whose `additionalProperties` schema fails). It removes data
  the schema describes as wrong rather than unknown, hiding errors; it stays open if users ask.

### Output formats

Spec: [2020-12 core §12](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-12), [§7.7](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-7.7)

#### Validation errors and their locations

Spec: [2020-12 core §12.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-12.3)

- **Schema problems are never instance errors.** A `$ref` that does not resolve, an invalid pattern or a
  keyword value of the wrong shape means no verdict was reached, whatever the instance, so it is a
  `SchemaError` (registry or compile), never a `ValidationErrorKind`. The CLI keeps the same split in its
  exit codes (see [CLI `validate`](#cli-validate)).
- **Locations are those of §12.3.** `keyword_location` is the evaluation path, every `$ref`,
  `$dynamicRef` and `$recursiveRef` crossed included (`/properties/width/$ref/minimum`).
  `absolute_keyword_location` is the canonical URI of the last reference target crossed plus the path
  after it; it is `None` when no reference was crossed or the target's resource has only the placeholder
  base `json-schema:///`, the two cases §12.3.2 lets an implementation omit it.
- **Conventions** where the specification leaves a choice:
  - An error ends at its keyword (`/minimum`); a `false` subschema's error ends at that subschema.
  - `required` and `dependentRequired` assert on the object, so the object is the instance location and
    the missing name is in the kind, as in the specification's example.
  - Errors about a member the instance should not have (`additionalProperties: false`,
    `unevaluatedProperties: false`, `propertyNames`) have the member as instance location.
  - `RefCycle` ends at the reference that closed the loop.
  - Each draft's spelling is kept: `items/0` and `additionalItems` before 2020-12, `dependencies` before
    2019-09, `minContains` only when the schema has it.
- **Instance values are cut at 128 characters**, ending in `...`: the value quoted by `const`, `enum` and
  `uniqueItems` errors (`actual`, `invalid_value`, `duplicate_value`). It is written straight from the
  instance, which stops reading at the cut, so an error costs the same whatever the subtree's size. Why: a
  value failing at every level of a deep instance otherwise wrote its whole subtree at each level
  (quadratic in size). Shorter values read as before (`serde_json`'s compact form). Allowed sets, expected
  values and lengths are never cut. Display is the instance location, then the message.
- **Locations cost nothing until an error is found.** The location frames the evaluator already keeps on
  the native stack also record the schema step, and they are read only in the cold error builder (see
  [Evaluator](#evaluator)).
- **An error's details are built when they are read.** A failing document can have thousands of errors, and a
  failing combinator hundreds of causes, of which a caller often reads a few or only the count. So the
  builder copies what the stack frames hold (steps, names, the quoted text) into one buffer of about the size
  they take. Reading builds the details and keeps them: the first read of a location builds all three locations,
  and the kind with them unless the kind was made with the error.
  - The API is methods, not public fields, because a field cannot build itself. `into_parts()` moves the four
    values out; `new` and the `with_…` methods make an error from values.
  - The error owns its buffer and shares only `Arc`s with the schema, so it has no lifetime and stays
    `Send + Sync`: it outlives the instance and the schema, and threads may read one error at once.
  - Printing an unread error (`Display`, `masked`, `with_messages`, a `TypeValidationError`), asking for its
    diagnostic and ranking it (`best_match`) keep nothing, so writing a long list to a log does not grow it.
    `==` and `Debug` read, and so keep.
  - Kinds that are only numbers, or that hold causes or a custom keyword's message, are made with the error: that
    costs no more than packing them. So is a kind quoting more than 1,024 bytes of text, which reading would
    otherwise hold twice. Calling `kind()` on such an error builds nothing.
  - What it costs: a caller who reads every detail pays for the copy and the later build, some tens of
    nanoseconds per error, and the buffer stays beside the details. A document with one error, or a failed
    combinator whose causes are all read, takes about a tenth longer than building at once.
  - The output formats take each error's locations out of it instead of copying them.
  - Rejected: building at once (the time went into details nobody read); an error borrowing the schema and the
    instance (a lifetime in every signature, and no error could outlive its instance); dropping the buffer
    after the first read (needs a lock on every read).
- **Building the details stays cheap:** a `JsonPointer` is one allocation whatever its depth, each reference
  target's canonical URI is computed at compile time, and each `enum` list's display strings are serialized
  once, at the first error that reports them. The price is that `JsonPointer::len` and `segment_at` walk the
  pointer; `last_segment` does not.

#### URI encoding

Spec: [RFC 3986 §3.5](https://www.rfc-editor.org/rfc/rfc3986#section-3.5),
[RFC 3987 §3.1](https://www.rfc-editor.org/rfc/rfc3987#section-3.1)

- **Fragments are strict URI syntax.** The canonical URI's fragment is the JSON Pointer from the
  resource's root, percent-encoded as UTF-8 bytes wherever RFC 3986 §3.5 forbids a character, `%` and
  non-ASCII included (`#/$defs/%C3%A9/properties/a%20b`), so the registry resolves it back to the same
  schema. One helper (`json_pointer::push_uri_fragment`) writes every fragment the library builds: error
  locations, dereferencing's recursive refs, canonical URIs and the generator's refs.
- **The base is the IRI mapped to a URI** by RFC 3987 §3.1: every non-ASCII character percent-encoded
  (`https://example.com/%C3%BC.json`), the same whether the `$id` was written raw or already encoded, since
  IRI normalisation decodes it. The registry keys resources by the normalised IRI, so both spellings, and a
  `$ref` in either, reach the same resource (see [Schema registry](#schema-registry)). `Registry::base_uri`,
  the generator's embedded documents and entry URIs, dereferencing's `MixedDialects` location and a
  bundle's `$id`s and rewritten `$ref`s (see [Bundling](#bundling)) use the same strict spelling. Error
  messages keep the IRI as written.
- **A non-ASCII host is percent-encoded, not punycode** (`https://ex%C3%A4mple.com/`, valid by
  [RFC 3986 §3.2.2](https://www.rfc-editor.org/rfc/rfc3986#section-3.2.2)). Rejected: IDNA. §3.1 makes it
  optional and for DNS schemes only, punycode is not reversed by percent-decoding (so the URI would no longer
  round-trip through the registry's normalisation), and it would need an IDNA dependency for one rare case.
- The strict spelling is computed once per resource when the registry is built, and only for a non-ASCII
  IRI; an ASCII one is borrowed.
- **`keyword_location` and `instance_location` stay unencoded** (`/$ref/properties/a b`, `/é`): they are
  plain JSON Pointers, not URIs.

#### Causes of combinator failures

A failing `anyOf`, or a `oneOf` no branch matched, carries `causes`: every error of every branch, in branch
order, each with its own locations (`/anyOf/1/$ref/...`); a nested combinator failure nests its causes.

- **Branches run in the verdict mode first; causes come from a second, collect-mode pass** made only after
  the combinator failed. The valid path (including branches a valid instance rejects) never pays for
  causes. The re-run costs only failing evaluations, one per nesting level of failing combinators, a
  bounded factor (AGENTS.md, *Priorities*).
  The trace (see [Annotations and the kept rule](#annotations-and-the-kept-rule)) already evaluates every
  branch in full, so it keeps their errors instead of re-running them, and builds them only while they can
  still become causes (once a branch passes, the rest of its combinator's errors are never built).
- A branch cut by the [in-place loop guard](#recursion-and-in-place-loops) reports `RefCycle` as its
  cause, so `{"anyOf":[{"type":"string"},{"$ref":"#"}]}` against `{"x":1}` explains itself:
  `ExpectedString` at `/anyOf/0/type`, then the nested `anyOf` at `/anyOf/1/$ref/anyOf` with
  `ExpectedString` and `RefCycle` at `/anyOf/1/$ref/anyOf/1/$ref` (the loop is detected at the second
  re-entry of the root, the same rule that decides the verdict).
- `MultipleSubschemasMatched` and `NotSchemaMatched` have no causes: the branches passed.

#### Output formats: flag, basic, detailed, verbose

Spec: [2020-12 core §12.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-12.4)

| Format | Built from | Why |
|---|---|---|
| `flag` | `is_valid` | The verdict alone; the early exit stays. |
| `basic` | the error list | Flat: every error, each combinator failure followed by its causes, depth first. |
| `detailed` | the error list | No extra evaluation: the subschemas an error passed through are recovered from its keyword location. |
| `verbose` | the trace (below) | Needs every subschema unit, passing ones included, which the error list does not hold. |

- **`detailed` reads structure from keyword locations.** Each applicator segment followed by more segments
  marks a subschema the path entered, in place or one instance segment down. Units are shared between
  errors, a branch with a single child is replaced by it (§12.4.3), causes nest under their combinator's
  unit, and the root unit is always kept. A unit gets an absolute location only when no reference lies
  between it and the error.
- **Every unit has `valid`**, since the specification's output schema requires it.
- **Rendering never recurses** (built over an arena; `verbose`'s tree is built in reverse), so no instance
  depth overflows it.
- **`verbose` past the depth limit** falls back to `detailed`'s rendering of the guard error: there is no
  full trace to render.
- **Not offered: other format names.** `--output` keeps the 2020-12 names; other CLIs' names are mapped in
  [README.md, CLI](README.md#cli), not aliased.

#### Annotations and the kept rule

Spec: [2020-12 core §7.7](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-7.7),
[§7.7.1.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-7.7.1.2),
[§10.2.1.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.1.2)

- **Off by default** (`CompiledSchemaBuilder::annotations`). With it off, compile records nothing and
  `validate` / `is_valid` are unchanged, so the fast path pays nothing for a feature most callers do not use.
- **The trace is a fourth monomorphisation of the one evaluator**, not a second evaluator: it appends one
  unit per subschema entered and annotation to a flat record, each pointing at its parent unit.
  `annotations` and `evaluate` in `basic` / `detailed` run it when the schema keeps annotations, and
  `verbose` always; `validate` and `is_valid` never do. In the trace, `anyOf`, `contains` and the
  discriminator shortcut evaluate every branch instead of stopping at the first match, since every
  passing branch contributes annotations (§10.2.1.2).
- **One evaluation per call.** Validity is unknown until the evaluation ends, so the trace builds the
  error list too, exactly as the collect mode does: the errors of a branch whose outcome alone counts
  (`anyOf`, `oneOf`, `not`, `if`, `contains`, `propertyNames`) are set aside, and become the causes when
  no `anyOf` / `oneOf` branch passed. Rejected: collecting the errors first and tracing only a valid
  instance, which evaluates every valid instance twice, or tracing first and collecting only an
  invalid one, which evaluates every invalid instance twice. With annotations kept, an invalid
  instance in `basic` / `detailed` pays the trace instead of the cheaper collect mode: what a valid
  instance pays, a bounded factor (AGENTS.md, *Priorities*). The one exception is error recovery: the
  trace runs branches to the end, so its depth guard can fire where the collect mode's verdict stops
  first. `basic` / `detailed` then run the collect mode for the verdict and errors, with no annotations,
  and `annotations` returns the guard's error.
- **Only `verbose` records errors and passing assertions as units** (a runtime flag of the trace): no
  other output reads them.
- **Outside `verbose`, the trace records only what can be kept.** Those outputs read the record only for a
  valid instance, and the kept rule drops everything under a failing subschema. So a `propertyNames`
  subschema (it applies to a name, not the instance, and annotates nothing) records no unit and nor does
  anything under it, a scope (the whole evaluation or one set-aside branch) stops recording once it has an
  error, a failing subschema's units are removed when it returns, and errors of a set-aside branch that can
  never become causes are not built. Each costs one flag check on the hot path. Other subschemas record
  their unit even when nothing below them annotates.
- **A unit holds its step, not its locations.** Every subschema is entered exactly one frame below its
  parent's, so a subschema unit stores only that frame's segments (at most one instance segment, two schema
  segments, and a reference's target); a member name is copied into one string arena. Locations are
  rendered only for the units an output keeps, by walking the unit's chain of parents and building each
  pointer whole. Rejected: rendering each subschema's locations once from its parent's, which measured
  slower, since appending to a cloned pointer allocates more than building it in one go.
- **The kept rule:** an annotation is kept when every subschema unit above it passed (§7.7.1.2: a failing
  subschema's annotations are dropped, also under `not` and in a failing `anyOf` branch). One forward pass
  over the record decides it, since a parent always precedes its children.
- **Which keywords annotate**, where the drafts differ (the keywords' own meaning is under
  [Annotations](#annotations) and [Content](#content)):
  - The metadata keywords and `format` annotate in every draft, draft 4 included, where they are only
    metadata: the annotation suite expects them.
  - Unknown keywords (any key the draft does not define and no custom keyword claims) annotate with their
    value in every draft: [2020-12 core
    §6.5](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-6.5) asks for it,
    and the annotation suite expects it in every draft.
  - Applicators annotate only in 2019-09 and 2020-12 (core §10.2–§10.3,
    [§11](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-11)); the earlier
    drafts define no applicator annotations, so compile marks each node with its draft's rule. `contains`
    annotates in 2020-12 only. Applicator annotations come from the same evaluated-positions bitset
    `unevaluated*` reads, so a keyword with nothing to apply to (an empty array) annotates nothing.
- **Locations:** an annotation has its keyword location as evaluated and, only when the schema has a base
  URI, an absolute location.
- **Passing assertions in `verbose`** get a unit each (no annotation, no error). The trace skips the
  [leaf fast path](#fast-paths) in every output: a leaf's subschema unit holds its annotations.
- The official annotation suite runs every case in every draft its `compatibility` admits.

## Validator

A schema is compiled once and validates any number of instances. Usage is in
[README.md, Validate](README.md#validate); errors and output are under [Output formats](#output-formats).

### Compiled form

- **An arena of nodes linked by `u32` ids** (boon / Blaze style), one node per schema object. `CompiledSchema`
  owns everything it needs, so the registry can be dropped after compiling.
- **Keywords are a closed enum, matched exhaustively**, ordered so cheap assertions run first (type, `const`,
  `enum`, numeric, string, array, object), then references, then applicators, `unevaluated*` last: in the
  verdict mode a cheap failure skips the expensive work.
- **`Keyword` is kept small** (a test pins its size): rare or large payloads are boxed, and lists that repeat
  across a schema live once in side tables. `enum` lists are interned by value *as written*, so `[1]` and
  `[1.0]` stay apart and every error shows its schema's own spelling. A `properties` list is shared with the
  node's `additionalProperties`, which skips those names.
- **Draft differences are lowered at compile time, so evaluation never branches on the draft.** Ignored
  `$ref` siblings (drafts 4–7) are dropped; tuple `items` + `additionalItems` and `prefixItems` + `items`
  become one tuple keyword; `dependencies` splits into its two 2019-09 keywords; `format` becomes a check
  only where the dialect asserts formats. Each keyword is read only when the resource's dialect defines it
  and its vocabulary is active.
- **Raw keywords are compiled in place.** Keywords the typed model keeps in `extensions` are read from the
  raw JSON, not re-parsed. A raw keyword whose value has the wrong shape (`{"not":{"required":[1]}}`) is a
  compile error, never dropped, matching what parsing rejects. A typed object read straight through
  serde or built in code may hold a wrong-typed model keyword in `extensions` (the tolerant read), so
  the compiler reads the model's keywords there too and refuses the wrong value. Compile errors are
  collected, every problem with its location.
- **Raw identifiers and annotations are type-checked too**, against the draft's metaschema, so `null` or
  `5` under `readOnly`, `$anchor` or draft 4's `id` is an `InvalidKeywordValue` like any assertion's.
  Strings: `id`, `$id`, `$schema`, `$anchor`, `$dynamicAnchor`, `$comment`, `title`, `description`,
  `contentEncoding`, `contentMediaType`. Booleans: `readOnly`, `writeOnly`, `deprecated`,
  `$recursiveAnchor`. `examples` is an array, `$defs` and `definitions` objects of schemas, `$vocabulary`
  an object of booleans, `contentSchema` a schema. Only keywords the draft defines are checked, and the
  meta-data and content ones only while their vocabulary is active (so `title: 5` under a custom
  metaschema without the meta-data vocabulary is accepted); `default` takes any value. Parsing checks the
  same table ([Keyword values](#keyword-values)). Why types only: the anchor-name pattern, `$id`'s no-fragment rule and the URI formats stay unchecked, as before.
- **Every `$ref` resolves to a node at compile time.** A schema reached twice (two `$ref`s to one
  definition, recursion) is one node, keyed by address and scope, so cycles compile to cycles and nothing is
  rejected for being recursive. Only `$ref` targets and boolean schemas enter that map; any other subschema
  is reached from its parent alone, which is compiled once. Dynamic references are resolved at run time (see
  [$ref](#ref)).
- **The compiler's integer-keyed maps use a small multiplicative hasher**, not SipHash: their keys are
  addresses and scopes, never attacker-chosen input. What a node needs from its dialect is worked out once
  per dialect.
- **Each distinct regular expression is compiled once and interned**, with a byte automaton for the subset
  it decides exactly (see [pattern](#pattern)).

### Evaluator

- **One evaluator, monomorphised per mode**, and the only code that builds errors; the [plan](#the-plan) saves
  it work: verdict (`is_valid`: stops at the first failing keyword,
  allocates nothing for errors), collect (`validate`: every error), limited (see [Error
  limits](#error-limits-the-lazy-error-iterator-and-masked-errors)) and trace (see [Annotations and the kept
  rule](#annotations-and-the-kept-rule)). The suite gate runs the verdict and collect modes on every case and
  fails when they disagree.
- **Branches whose outcome is all that matters** (`anyOf`, `oneOf`, `not`, `if`, `contains`,
  `propertyNames`) run in the verdict mode, so a valid instance never builds errors a branch throws away.
  `oneOf` stops at the second match in the verdict mode and counts every match when collecting.
- **Instance locations are a linked list on the native stack**, turned into a `JsonPointer` only when an
  error is built. In-place applicators push a frame of their own, which the in-place loop guard steps
  through.
- **Errors are built in a cold, out-of-line helper** so they take no room in the recursive frames, and each
  keyword is its own function so a recursion holds only the frames of the keywords it passes through.
- **Annotations for `unevaluated*` are collected only by nodes that have such a keyword**, as a bitset of
  evaluated positions (the first 64 inline), so schemas without `unevaluated*` pay nothing. The keywords'
  semantics are under [unevaluatedItems and unevaluatedProperties](#unevaluateditems-and-unevaluatedproperties).

### The plan

- **What:** compiling a schema also compiles each node into one ready-made operation per JSON kind
  (`validator/plan.rs`). References and `allOf` are spliced in, union branches that reject the kind are
  dropped, a tagged union picks its branch by the tag, and an object's keywords become one table, checked in one
  walk over the members with the plain values decided on the spot. The walk counts the required names it meets;
  a member that can take long (a union, a loop, a large list) waits until all of them are there.
- **Why:** walking the keyword list of each node decides again, for each value, what the schema and the kind
  of the value had already settled.
- **For a verdict** (`is_valid`, and the branches of `anyOf`, `not`, `if` and the like) the plan answers alone. A
  keyword without an operation of its own (`contains`, `prefixItems`, the `dependent*` family, `propertyNames`
  with more than string keywords, the content keywords, custom keywords and formats, the bounds and `maxDecimal` of
  drafts 0 to 2, a `requires` that names properties) runs as the evaluator's code for it.
- **For all errors** (`validate`) the evaluator runs, and the plan's table replaces the member keywords
  (`properties`, `patternProperties`, `additionalProperties`) of each object. The one walk decides the members that
  pass and calls the evaluator for each that fails; the errors are then put in the order in which the keywords one
  after the other would have given them. The plan also decides each union and `propertyNames` first, and the
  evaluator runs them only to describe a failure. Measured on the nine benchmark fixtures of
  [#143](https://github.com/goddtriffin/json-schema-rs/issues/143), against the evaluator alone: valid
  documents take up to 48% less time (median 19%), invalid ones up to 22% less (median 12%). A
  small document that fails at once can take a quarter more instructions to start the walk.
- **The look at the nesting** comes first in a recursive schema, and reads the objects and arrays that can lead to a
  loop, with all their members. The evaluator alone takes an instance where that is more than 16,384 values (small
  flat members are not counted) or more than 256 nested ones. A larger instance does not
  stay in the processor's cache, so after the look the plan would fetch it from memory again: on trees of 300,000
  values that made `validate` up to 40% slower than the evaluator alone, though it ran a quarter fewer instructions.
  In a long chain of small objects the look itself costs more than the plan saves. The bound also limits what an
  instance costs that fails at once further in: at most one look, about 0.1 ms.
- **`validate` without the plan is a mode of its own** (`Unplanned`). The plan calls back into the evaluator's
  collect mode, and with these further callers the compiler no longer turns the evaluator into one function: up to
  13% more instructions, and up to a quarter more time on large instances.
- **At the error limit** the errors found so far may not be the first ones where the walk took an object's errors out
  of the evaluator's order: one with patterns, or with rules for unlisted members. Only then does the evaluator
  start again without the plan. Repeating after every reached limit doubled the time of such an instance.
- **What it costs:** building the plan is part of compiling a schema, and the compiled schema takes 1.14 to 1.30 times
  the memory. Keywords are looked up by their first letter, which saves more than the plan takes. Most of a naive plan
  would be second copies, so it shares: the names of `properties` and their index are the evaluator's, and the strings
  of an `enum` stay in its interned list. A union of strings makes one list of its branches', up to 64 strings and 1
  KB from each: a branch can be a reference to strings that thousands of unions share. The rest sits in flat lists
  addressed by 32-bit positions, and what few objects have (patterns, `propertyNames`, `dependent*`) in a list of its
  own. Sharing and packing cost a small document up to a tenth of its `validate` time, against a plan with its own
  copy of everything.
- **The evaluator alone decides** where the plan could not give the same answer or error location: a node that reaches
  a dynamic reference, or a pattern that may exceed the memory limit; a node with `unevaluated*` (its members and
  items have plans); a node whose members have a `requires` with a schema, or one behind a `$ref` or `extends`, since
  these add levels to the depth and the error at the limit names its location, neither of which the plan keeps, and
  everything that leads to that node; a node with more than 1024 pairs of a listed name and a pattern, whose table
  would take time and memory that grow with their product; a schema with a loop that stays at one value; an instance
  type without `UNIQUE_NAMES`; an instance of a recursive schema that is large or may reach the depth limit, which a
  look at its nesting rules out beforehand, only in the members that can lead to a loop; and the limited and trace
  modes outside union branches.
- **Generated types use the same plan, and it records their union choices** (see
  [Self-validating types](#self-validating-types)). In a schema compiled for them, a union on an object or an array
  is an operation of its own (`Op::Choose`), which keeps every branch under its number and notes the one that
  passed. Where the schema has a dynamic reference, the evaluator records alone, since there the dynamic scope is
  part of the choice. A schema compiled for `validate` alone has none of this and takes no more memory.
  Rejected: letting the evaluator decide every value that may hold a choice and the plan the rest. In a schema whose
  unions nest (circleci), that is nearly every value.
- **Recursive unions stay linear** as in the evaluator: both share one table of remembered verdicts (see
  [Remembered verdicts](#remembered-verdicts)). A value reached through a spliced reference counts as the two nodes
  the evaluator would enter, so that remembering starts at the same point.
- **Kept equal by a test:** `tests_plan.rs` compares random schemas of every draft, with and without the plan:
  verdicts, whole error lists, limits, output formats, `validate_mut`, and the choices that generated types read. Each
  instance is also compared with its members shuffled, since `serde_json`'s sorted maps hide an error order that
  follows the names instead of the members.
- Rejected:
  - Running the plan first and, for an invalid instance, the evaluator from the beginning: small invalid
    documents pay for two whole walks, up to a third more time than the evaluator alone.
  - Asking the plan for a verdict on each container and building errors only for those that fail, with or without
    the place of the failure: 28 to 60% more time on small invalid documents, whose failing path is walked at
    every level.
  - Building the errors in the plan: a second copy of every keyword's errors, and the plan's spliced references
    no longer know their keyword locations.
  - Running the plan first with a trail of what it decided, for the evaluator to resume from: 8 to 17% fewer
    instructions on valid documents, 10 to 53% more on most small invalid ones.
  - Letting the evaluator ask the plan for each small part of a large instance: up to a third less time on some
    shapes, but 30 to 50% more on trees and wide objects, whose parts are too small to be worth a look each.
  - Counting the depth inside the plan instead of looking at the nesting: a branch that the plan drops or leaves
    early may be the one in which the evaluator reaches the limit.
  - A compiled unit for chains of `if`/`then`/`else`: no gain.
  - Leaving objects of at most one member to the evaluator's keyword loop, or compiling its dispatch into that loop,
    to spare small invalid documents the fixed costs: the first made them slower, the second sped up two of them and
    slowed most others by up to 15%.

### Fast paths

Each fast path gives exactly the result and errors of the general path. Reasons are qualitative; the
measurements are in [#143](https://github.com/goddtriffin/json-schema-rs/issues/143). The evaluator's own still
count where it decides without [the plan](#the-plan): the metaschema check, schemas with a loop at one value, the
limited mode.

- **Leaf nodes.** A node whose keywords all assert on the instance alone (type, `const`, `enum`, numeric,
  string length, `pattern`, `format`, custom keywords, `false`) is decided by one small function. A passing
  leaf returns at once in both modes; a failing one is evaluated again by the general path in collect mode
  to build its errors. The `properties`, `additionalProperties` and `items` loops try it before building the
  child's location frame, only while the depth guard allows the child, so results match. Why: most nodes of
  real schemas are leaves, and on them the general path's bookkeeping (depth, dynamic scope, location frame,
  per-keyword dispatch) cost more than the checks. Rejected: reading a string once for all of a leaf's keywords,
  which sped up no valid instance and slowed invalid ones.
  - The function tests `type` and `enum` in place and calls a function of its own for each other group of
    keywords. Compiled as one body, the rare arms' work (converting a number, saving registers for the regex
    engine) was hoisted ahead of the dispatch and paid by every leaf. Rejected: the same split of the general
    path's dispatch, or peeling a leading `type`, `required` or `$ref` off it, which each sped up one
    fixture and slowed others.
- **Nodes with only `type`** carry their type set on the node, and the member loops test it in place, without
  calling the leaf function. Why: `type` alone is the most common leaf, and the call and the walk over a
  one-keyword list cost more than the bit test. The check that a number is an integer sits out of line
  there: compiled in place, it slowed the loops' other members. The `items` loop keeps it in place, as a call per
  item slowed arrays of integers.
- **`items` with a leaf schema swaps the loops**: each keyword once over every item, so the dispatch leaves
  the per-item loop. Safe because a leaf's keywords only assert, so order changes no verdict; a failure in
  collect mode falls back to the per-item path for its errors. `type` is one bit test against the type set.
- **Array leaves**: a node whose keywords are leaf keywords, `minItems`, `maxItems` and an `items` with a leaf
  schema (no `unevaluatedItems`) is decided by the same leaf function when a `properties`,
  `additionalProperties` or `items` loop meets it as a child: arrays of numbers or strings skip the node's
  dispatch and location frame. It reads two instance levels, so it is taken only where the items still sit
  below the depth limit (`Node::leaf_levels`). In place (`allOf`, `$ref`) it is evaluated in full, since there
  its `items` annotates for `unevaluatedItems`. Rejected: deciding it in the general node path too, which won
  on arrays but cost small objects about 5% (a wider check on every node). Also rejected: deciding an `if`
  whose first keyword is a `required` the object lacks without entering it; circleci, whose job types are such
  an `if` chain, did not move, as entering a failing condition was a small share of its time.
- **Reference leaves**: a node whose keywords are leaf keywords and a `$ref` to a leaf (array leaves
  included) is decided the same way, by the target's keywords. Compiling marks it, and gives a lone `$ref` its
  target's lone `type`, so a member that refers to a simple type costs about what the type written in place
  does. The node stays its own: a failure is evaluated again through the reference, so the error's locations and
  text are the general path's, and the leaf check takes one level of the depth limit more, as following the
  reference does. Only one reference is followed, to a target without one, so the check's nesting has a fixed
  bound (`MOST_LEAF_LEVELS`), and a leaf applies nothing in place, so the reference cannot close a loop. A
  value that fails is checked once more before its errors are built, which only invalid data pays for. A node
  with a second reference (a static `$dynamicRef` or `$recursiveRef`) is evaluated in full.
  Rejected: replacing the node by its target, which loses the reference's keyword location.
- **Union leaves**: a node whose keywords are leaf keywords and an `anyOf` / `oneOf` of leaves that pin the
  instance to their own strings (`oneOf` of `{"enum": ["always"]}`, `{"enum": ["avoid"]}`) is decided the same
  way: one search of the strings picks the only branch that can pass, and it is checked in place when it
  asserts more than its strings. Only a string passes such a union, and a union's choice is recorded only for
  objects and arrays, so skipping the evaluation loses no record.
- **Unions of plain types** (`oneOf` of `{"type": "null"}` and `{"type": "object"}`) are compiled to the one
  `type` they amount to, as in nodes with only `type`. The branches of a `oneOf` must share no type. An object
  or an array can pass such a union, so when choices are recorded for generated types it takes the general path
  (`Node::chooses`).
- **Branches of other unions**: without annotations to collect, a branch is first tried as a leaf, or
  rejected by its leading `type`, before its location frame is built. Why: most branches fail, and most of those
  on their `type`.
- **Name lookup is a head table** (`validator/name_index.rs`): sorted names with their length and first and
  last eight bytes in parallel arrays, an open-addressed index over the heads for longer lists, a linear head
  scan for short ones. Why: binary search or a merge walk over sorted names cost a `memcmp` call and a
  mispredicted branch per step, and on objects much smaller than their lists those comparisons dominated. A
  head comparison decides almost every probe without reading the name. Rejected: comparing eight-byte
  prefixes inside the sorted walks, which saved nothing because the time went to the branches and loads, not
  the call. The lookup is always inlined into the member walks, as a call per member costs more than a probe of
  a short list. The short-list threshold is where scanning stopped beating hashing. Compiling tries a few hash
  multipliers and keeps the first that costs few probes past the first, or else the one that costs the fewest,
  counting listed and unlisted names, since each such probe is a mispredicted branch for every object. Rejected:
  always trying them all, which spreads names little better and costs every compile, and trying more than one on
  a long list, which places every name again (names with equal heads collide under all of them).
- **`properties` picks its side**: it looks members up in its table, or its names up in the object when the
  object is much larger than the list (with unsorted maps, only when that keeps errors in the names' order),
  and only when the representation's names are unique (see
  [Instances other than `serde_json::Value`](#instances-other-than-serde_jsonvalue)).
- **`required` merge walk**: when maps iterate in key order and the object and the name list are of
  comparable size, it walks both; the schema-order list still builds the errors. Whether maps are
  sorted is checked when the schema is compiled, since serde_json's `preserve_order` is decided by the final
  binary. It asks of each key only whether it is the next name, which the lengths mostly decide. Rejected:
  ordering the two, to stop at the first key past a missing name, which costs a `memcmp` per key of every
  valid object.
- **`required` inside the walk over the members**: when `properties`, open or with `additionalProperties:
  false` (next bullet), directly follows `required` and lists every required name, its table marks those names
  and the walk counts the ones it meets, so a valid object is walked once. The `required` step then only
  rejects, in the verdict mode, an object with fewer members than required names. In collect mode a short
  count looks the names up in schema order and puts their errors first, where `required` had them.
  - **The early check**: in the verdict mode the count is only relied on while each member met is decided in
    bounded time. Before the first other member, the walk checks every required name and stops if one is
    missing. Why: a missing name is what tells the branches of most unions apart, and it must reject the object
    before a member's value is evaluated. Found only after the walk, it makes a union evaluate each nested
    object once per branch, and makes a wrong branch read a large member in full. The price: `is_valid` of an
    object that lacks a name may take longer than with the check first, as it decides the bounded members it
    meets before that; accepted, since a valid object is walked once.
  - **Bounded** (`Node::bounded`) is a leaf that reads a text once at most (its length, an `enum`, a `const`
    string, a `pattern` our own automaton decides), or an array of items with a lone `type`, on a string or
    array of at most 64 bytes or items. Another `pattern`, a `format`, a `const` or an `enum` that may hold an
    object, and an exact number take time that grows with the value, so they wait for the check.
  - Rejected: looking every member of a small object up first, into an array on the stack, and evaluating in a
    second walk, so the count is complete before anything is evaluated. It cost small open objects more than the
    check it saved.
  - **Long lists keep the separate check** (`WALK_LIMIT`), so what the walk does before it finds a name missing
    is bounded by a constant.
  - The **limited mode** (`max_errors`, the first error of `iter_errors`) also keeps it, as a missing name may be
    the last error it needs. So do representations whose member names may repeat, which counting would
    miscount, and the trace, which records each keyword on its own. So does an object whose members have fewer
    than five levels left to the depth limit (`MOST_LEAF_LEVELS`), since deciding even a bounded member too near
    it may record the guard's error.
  - Only when adjacent: a keyword between the two would have its errors reordered. Rejected: redoing the
    `required` check on every failed walk instead of passing on whether the count was short, which slowed invalid
    objects.
  - **`additionalProperties` with a schema stays a walk of its own in the evaluator.** In one walk the verdict mode
    would evaluate an unlisted member before a listed one that fails, which in a recursive schema can take
    exponential time. The plan does take one walk, because a schema with two ways round a cycle
    remembers its verdicts (see [Remembered verdicts](#remembered-verdicts)).
- **`properties` + `additionalProperties: false`** (no `patternProperties`) compile to one keyword that looks
  each member up once. Collect mode moves the unknown members' errors ahead of the members' own (the two
  keywords' order). In the verdict mode, where `additionalProperties` would have failed before any member was
  evaluated, a failed walk that met an unknown member undoes what evaluating members left (the depth guard's
  error, recorded union choices), so `not` of such a schema still passes. Rejected: stopping the walk at the
  first unknown member, which cost the valid path as much as the second lookup it saved. The verdict mode
  rejects at once an object with more members than names, when names are unique.
- **`enum` over strings** looks a string up in an index of the list's distinct strings (the same head
  table), and rejects a non-string at once when the list holds only strings. The index stores only heads, at
  their values' positions, so it copies no string, and a one-string list gets none. Rejected: copying,
  sorting and deduplicating the strings, and indexing one-value lists, which slowed compile on schemas with
  many small enums more than the lookups saved.
- **`enum` over other values** keeps the non-string values' JSON hashes (the `uniqueItems` hash, which
  agrees with JSON equality: `1` and `1.0` hash alike, objects by sorted key, exact numbers normalised)
  sorted with their positions, when there are more than eight. An instance is hashed once, and only the
  values sharing its hash are compared with JSON equality, so a collision costs a comparison, never a
  wrong verdict. Why: a 16,000-integer list was a linear scan per instance
  ([#594](https://github.com/goddtriffin/json-schema-rs/issues/594)). Up to eight values stay a scan, where
  hashing the instance cost more than the comparisons.
- **`properties` under `unevaluatedProperties`** must mark what it evaluated, so it walked every member of
  the object even when the object was much larger than its list: `allOf` of many one-name branches was
  quadratic ([#606](https://github.com/goddtriffin/json-schema-rs/issues/606)). From the third such walk of
  one object of at least 64 members within a call (under annotations, every `properties` walk counts), it
  builds an index from each member value's address to its position (kept in the call's context; a nested
  object sets the outer one aside and restores it), then looks its names up in the object and finds their
  positions there. The found members are sorted by position, so errors and evaluation keep the walk's
  order. Why lazy: a single walk is cheaper than building the index, and most objects are walked once or
  twice. An instance whose members share an address (zero-sized values) or a name (a custom `Instance`
  without unique names; a lookup finds one of them) keeps the walk. `additionalProperties`, `patternProperties` and the closed
  object form read every member anyway and are unchanged.
- **Other unions are not leaves**: which branch passed may have to be recorded for generated types, and a
  branch may annotate. Rejected: looking a discriminator's tag up in the head table instead of a binary
  search, which moved no benchmark beyond noise. Also rejected: plain nested loops in place of
  `patternProperties`' iterator chain, which moved nothing, and trying
  `patternProperties`' members as leaves, which saved instructions but no time in `validate`.
- Smaller ones: `minLength` passes from the byte length when that suffices (a code point is at most four
  bytes); `const` / `enum` compare scalars without the work stack; `propertyNames` reuses one string buffer; the
  integer check takes an `f64`'s fraction from an `i64` round trip (every `f64` from 2^52 up is whole), not
  `f64::fract`, which on the baseline x86-64 target calls `trunc` through the dynamic linker, and which the
  compiler hoisted into every `type` check of a number, `u64` and `i64` ones included.

### Recursion and in-place loops

Spec: [2020-12 core §9.4.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.4.1)

- **The evaluator recurses, with a depth limit**, as every fast validator does (`research/synthesis.md` O7).
  It is one of two exceptions to AGENTS.md's no-unbounded-recursion rule; the other is the
  [nesting limit](#nesting-limit) on parsing.
- **The limit is a crash guard**, `DEPTH_LIMIT`: 2,048 nested subschemas in a release build, 512 in a debug
  build. It is sized from the costliest shapes on a 2 MiB thread (the default for spawned threads), keeping a
  margin of more than two in each profile. A schema that spends four levels per instance level still accepts
  512 nested instance levels in release, above serde_json's default parse limit of 128.
- **Hitting it gives exactly one `DepthLimitExceeded`** as the whole result: a branch cut short must not
  read as a branch that failed, which would make `not` pass.
- **`max_depth` (CLI `--max-depth`) lowers it** for untrusted input (corvus `max_depth`); a value above the
  guard is lowered to it, since the guard is what keeps the stack from overflowing. The error reports the
  limit in force. An evaluation starts its counter that many levels below the guard, so the hot check still
  compares with a constant. Rejected: reading the limit from a field, measured slower.
- **In-place loops** (undefined by the specification, which only requires termination) are detected at run
  time with boon's rule: re-entering the same `$ref` target at the same instance location on the current
  path fails that branch with `RefCycle`. Each reference followed in place adds a step to the location's
  linked list, so the guard reads the steps since the location was entered and keeps no state of its own.
  `{"anyOf":[{"type":"string"},{"$ref":"#"}]}` gives a normal error for `{"x":1}` and still accepts `"hi"`.
  A loop that goes through a `requires` of drafts 0 to 2 [ends there](#drafts-0-to-2) instead.
- **A re-entry under a larger dynamic scope is not a loop**: once the scope gained a resource that declares
  a dynamic anchor, a `$dynamicRef` / `$recursiveRef` inside may resolve elsewhere. That set only grows
  along a path and is finite, so every loop still ends.
- Productive recursion (a tree schema against a nested instance) is unaffected: each step moves to a child
  location.

#### Remembered verdicts

When two subschemas of one object both lead back to the schema (the branches of a recursive `anyOf`, two
`allOf` branches that read the same member), each evaluates the nested value, so without help the evaluations
double at every level: a chain of 40 objects would never finish. The evaluator remembers the verdict of a
(node, instance address, dynamic scope) triple within one validation (`validator/recursion.rs`), which bounds
the evaluations by nodes times locations times the dynamic scopes they are entered in.

- **Only where it can matter.** Compiling finds the cycles of the node graph in which some node has two edges
  that stay in the cycle and can apply to one value, and the cycles such a cycle, or one that goes on beside
  the edge, leads to. It marks the nodes those cycles enter at a member or an item. Linked lists, trees and
  nullable references have one way round and are not marked. Other schemas pay a flag test per node evaluated
  in full. In the graph all targets of one `$dynamicAnchor` name (and of `$recursiveRef`) hang off one stand-in
  node, so compiling stays linear in references plus anchors.
- **Only once there is work.** Work is counted in nodes evaluated plus the members and items of their values.
  The first 1,024 units only count, so an ordinary document allocates no table and hashes nothing. After that
  only verdicts that took at least 16 units are kept, so the many small values of a document are not.
- **Only while it pays.** After 256 lookups that saved less work than there were lookups, everything is
  forgotten and remembering pauses for sixteen times the work done meanwhile; each such trial has twice as many
  lookups as the one before. A large document that repeats nothing thus spends a small share of its time on
  them (about a tenth at worst, where nearly every value is an object of a marked schema). One that
  repeats itself late, or a few values among thousands that do not, is still caught, because the trials grow
  until one spans the repeats. Rejected: a trial of fixed length judged by its hit rate. A level with more
  values that do not repeat than a trial has lookups then never remembers, and stays exponential.
- **What makes a remembered verdict the true one:** only evaluations that enter a member or an item are
  remembered, where the loop guard and the annotations start afresh; the key holds the anchor-declaring
  resources of the dynamic scope; an entry keeps how many levels its evaluation needed and is used only where
  they fit below the depth limit; and nothing a crash guard cut short, or that began before a pause, is
  kept.
  The collect modes use only passing verdicts, as a failure has errors to build.
- **Union choices recorded for generated types** are kept when a closed object undoes its walk, if the schema
  remembers: a remembered verdict would not record them again.
- **Past the depth limit.** A closed object with an unknown member is invalid whatever its other members say,
  so it undoes the depth guard they make fire, and the next branch goes down again. Once that has happened,
  closed objects look for unknown members before they evaluate any. Only the objects already entered can then
  undo another guard, so the work is at most about the square of the depth limit. Stopping at the first guard
  instead would change verdicts: the unknown member decides, not the depth.
- **What is not remembered:** a schema without a cycle that spells out many levels, each with two ways to the
  next, doubles its evaluations per level it spells out. The schema's size bounds that, not the instance's
  depth, and telling it from the many schemas that reach one definition by different members would need an
  analysis of paths rather than of cycles. Work inside one string (a slow pattern) is not counted, so it may
  repeat until the threshold is reached. A schema whose nesting enters exponentially many different dynamic
  scopes evaluates a value once per scope.
- **What still grows exponentially**, on an invalid instance whose failure sits deep in such a schema: the
  errors. A failing `anyOf` / `oneOf` lists each branch's errors as its `causes`, and those hold the nested
  union's, so the list itself doubles per level (`allOf` branches repeat their errors likewise). The error
  limit (next section) bounds it. `is_valid` builds none of it.
- Rejected: only moving the cheap failures (an unknown member, `const` on a later member) ahead of nested
  members. It costs the valid path a second look at each object, and cannot help when both branches must read
  the nested value to decide. Also rejected: remembering from the first evaluation, which made small
  recursive documents about 30% slower.

### Error limits, the lazy error iterator and masked errors

- **`max_errors` (CLI `--max-errors`; opis `max_errors`)** ends `validate` at the `n`-th error, so a large
  invalid payload from an untrusted source costs about as much as finding `n` errors.
  - It is its own evaluator mode, so the verdict and collect modes compile without the check (it sits
    behind a constant that is `false` there).
  - Once the limit is reached evaluation stops building errors and fails outward; failing never turns a
    result valid.
  - The result is the first `n` errors of the unlimited result, in its order: the one reordering (closed
    objects, above) unmarks the stop around the errors it puts first, and the list is truncated at the end.
  - **The depth guard differs on purpose:** under a limit evaluation ends early anyway, so the guard's error
    follows the errors found before it, a prefix the user can trust, instead of replacing them.
  - **Only `validate` (and `iter_errors`, `validate_mut`, which return its errors) is limited.**
    `evaluate`'s output formats and `annotations()` ignore `max_errors`, as the specification's output lists
    every error; only the error limit cuts them short.
- **`error_limit` (CLI `--error-limit`)** guards against a list of errors that uses up the memory: definitions
  whose `oneOf`s refer to each other give a one-byte instance more errors than any machine holds. It is always
  on, as users do not know that their schema does this.
  - It counts every error recorded, causes included, because the causes are what multiplies. An `anyOf` /
    `oneOf` error is counted before its causes, so they always have an error to hang from.
  - The check sits where an error is recorded, so `is_valid` and valid instances do not pay for it.
  - In the collect modes an error always means an invalid instance, so evaluation ends at the limit, as at the
    depth guard. The errors found are kept and `ErrorLimitReached` ends the list. In the trace (annotations,
    verbose output) an error may belong to a branch that does not matter, so evaluation goes on for the verdict
    alone. Annotations of a valid instance are then taken again from the passing subschemas only, and are
    complete.
  - Outside `verbose`, the trace also counts the errors it drops (those of `not`, or of an `anyOf` one branch
    of which passed). They take no memory and end no list, but finding them can take exponential time where the
    verdict does not. Past 1,000,000 of them, whatever the error limit, the trace goes on as above. Rejected:
    taking each such branch's verdict first, which evaluates every passing branch twice, however small the
    instance.
  - **The default is 1,000,000**, far above what anyone reads. A full list from `validate` takes about 150 MB
    for a flat list of short paths, 450 MB for mutually referring definitions and 720 MB for paths of 400
    bytes. The output formats build a tree of units with their locations as text: 0.4 to 1.2 GB for `basic`,
    1.6 to 6.5 GB for `detailed` and `verbose`. Lower the limit for those on untrusted input.
  - It bounds the number of errors, not their bytes: each error keeps its instance path and the values it
    quotes, so a member name of 3 KB on the way to the errors, or a failing string of 3 KB, takes a full list
    to more than 3 GB (a `pattern` or `format` error quotes the string; a `const`, `enum` or length error does
    not).
  - It does not bound units without errors: when several branches that all pass evaluate the same value at each
    level, `verbose` (and `basic` / `detailed` with annotations) doubles its units per level of the instance,
    which only `max_depth` bounds.
  - `max_errors` does not count causes: it would return `anyOf` / `oneOf` errors explained in part, and the
    error limit already bounds them.
- **`iter_errors`** (jsonschema `iter_errors`, jsonschema-valid's lazy errors): the first `next()` runs the
  limited mode with a limit of 1, so the usual "is it valid, and why not" costs about one error; the second
  runs `validate` and skips the error already given. Rejected: a true generator, which would need the
  recursive evaluator rewritten as an explicit state machine and would slow the path every validation takes.
  Two evaluations bound taking every error at about twice `validate`'s cost (AGENTS.md, *Priorities*).
  Collected, it equals `validate`, except that an error found before the depth guard fired stays ahead of
  the guard's.
- **`masked()` (jsonschema `masked()`; CLI `--masked`)** displays an error without the instance's values,
  for logs of sensitive data. A custom keyword's message, which may quote the value, is replaced by the
  keyword's name. Kept: locations, property names, lengths and type names, since they are the payload's
  shape and an error without them cannot be acted on. Generated types' errors are `ValidationError`s, so
  `masked()` applies there too.
- `--max-errors`, `--masked` and `--messages` conflict with `--output`: the output formats report every
  error up to the error limit, with the values and messages the specification's output carries. `--messages`
  also conflicts with `--masked`, since a template may quote the value.
- The macro takes no validator setting: generated types validate through their embedded schema with the
  defaults, the error limit's included.

### Best match

`best_match(&errors)` (python-jsonschema's `best_match`; CLI `--best-match`) picks the one error most likely
to say what is wrong, for a CLI line or an API response that shows a single error.

- **A function over a finished error list**, not a validator setting or output format: it changes no
  verdict and no error, works on every list the library hands out (`validate`, `ValidateError::Instance`,
  generated types' `TypeValidationError::Invalid`), and costs nothing until it is called, so `is_valid`
  and `validate` are untouched. Neither the macros nor `--output` take it: generated types return the same
  `Vec<ValidationError>`, and the output formats list all errors (up to the error limit) by specification.
- **The ranking, in order:**
  1. Among the list, the error nearest the instance's root wins: an error higher up means more is wrong
     (python-jsonschema's rule). At the same depth an `anyOf` / `oneOf` error loses to any other
     (python-jsonschema's weak keywords), and the first in the list wins a tie. The error that
     says the list is incomplete is picked only when it is alone.
  2. A failed `anyOf` / `oneOf` is entered through its `causes`, at the branch that came closest: first the
     branch whose kind of value the instance is (none of its errors is a type mismatch or a `false` schema
     at the combinator's value, or a tag failing on that value or one of its members), then the
     branch with the deepest error (the one the instance got furthest into), then the branch with the
     fewest errors. Rule 1 then picks within that branch, and entering repeats for nested combinators.
  3. When two branches rank equal, nothing singles one out, and the `anyOf` / `oneOf` error itself is the
     pick rather than an arbitrary branch's.
- **Deterministic**: the pick depends on the list alone, never on hashing or evaluation timing, and a tie
  falls to list order, which `validate` fixes.
- **A tag is a `const` or a single-value `enum`, on the value or one level down.** Tagged unions (OpenAPI's
  discriminator, the unions codegen generates) select a branch with a tag on a member, so a branch whose
  tag differs is the wrong branch, however deep its other errors are. A single-value `enum` means what a
  `const` does, and is how draft 4 and OpenAPI 3.0, which have no `const`, write a tag. A tag deeper down
  is a value constraint and ranks like any other error, and so does an `enum` of several values, which
  more often constrains a value than selects a branch.
- **Rejected:**
  - python-jsonschema's exact key. It ranks a type match only by whether the error's own subschema has a
    `type` the instance matches (which a branch without `type` never does), and its descent prefers the
    deepest error even when a `const` tag says the branch is the wrong one.
  - Counting each branch's passing keywords (gojsonschema's score): it would cost the valid path a counter
    on every keyword.
  - A ranking callback or weak/strong keyword sets: no caller has needed one, and the rules above cover
    the keywords that branch.
  - `--best-match` with `--max-errors`: a cut list ranks only its prefix, so the CLI refuses the pair;
    the library documents it.

### A key given twice in an instance

`{"age":"x","age":5}` against `{"properties":{"age":{"type":"integer"}}}` is valid: JSON readers keep the
last value, so only 5 is validated. A program that keeps the first reads `"x"`, which nothing checked. An
opt-in setting refuses such an instance (Todd, 2026-12-22, #814):

| | Off (default) | `reject_duplicate_keys` |
|---|---|---|
| `{"age":"x","age":5}` | valid (reads 5) | `duplicate-key`: ``duplicate field `age` at line 1 column 16`` |
| `{"a":{"k":1},"b":{"k":1}}` | valid | valid: two objects |

- **Where.** `InstanceSettings::reject_duplicate_keys`, given to `instance_value_from_str` /
  `instance_value_from_slice`; `validate --reject-duplicate-keys`; the validator playground's toggle, kept in
  its share links (a link without it reads as off).
- **Its own settings type.** `JsonSchemaSettings` says how a *schema* is read, and also reaches the macros and
  codegen, where no instance is read. `CompiledSchemaBuilder` configures a validator, which takes a `Value`,
  where a repeated key can no longer be seen. So the setting belongs to the step that reads the text. The CLI
  flag has no `--jss-` prefix for the same reason.
- **One read.** Off is `serde_json::from_str` and nothing else. On reads the text once with `DataValue`, the
  reader schemas use, so a repeated key is found at any depth, compared unescaped, at the second key.
- **The position is where the second key ends.** `serde_json` skips the whitespace after a key before it notes
  the position (`"a"   : 2` would be off by three columns), and its errors' position cannot be set. So the
  error, and only the error, reads the text again up to the end of the key. Schemas do the same.
- **Its own code**, `duplicate-key` (JSRS04045), not `invalid-json`: the text repeats a key, which only the
  setting refuses. Reading stops at the second key, so what follows it may not be JSON
  (`{"a":1,"a":nope}` is a `duplicate-key` too). It is no `ValidationErrorKind`, because no schema keyword
  failed.
- **Room to grow.** `InstanceSettings` has a builder, as `JsonSchemaSettings` has, and `InstanceParseError` is
  `#[non_exhaustive]`, as `RegistryError` is, so a new setting or reason does not break a caller.
- **Not covered.** A `Value` the caller parsed; a generated type read straight from text with
  `serde_json::from_str` (read a `Value` with `instance_value_from_str`, then `serde_json::from_value`); JSON
  inside a string (`contentMediaType`), which is data of its own.
- **YAML** payloads that repeat a key are refused with or without the setting: YAML 1.2 requires a mapping's
  keys to be unique, and JSON (RFC 8259) only recommends it. `serde-saphyr` refuses equal YAML keys; `1` and
  `"1"` are two YAML keys but one JSON key, so the CLI refuses those itself.

### Custom and localised messages

`ErrorMessages` (CLI `--messages FILE`) replaces the messages of chosen error kinds with templates, for
custom wording or another language. `error.with_messages(&messages)` displays `<location>: <message>`, and
`error.kind().with_messages(&messages)` the message alone. A kind with no template keeps its default message.

| | Template (`{"AboveMaximum": ...}`) | Display of `{"maximum":10}` on `/age` = 15 |
|---|---|---|
| Default | none | `/age: value 15 is above maximum 10` |
| Custom | `"must be at most {maximum}"` | `/age: must be at most 10` |
| Localised | `"Wert {actual} ist größer als das Maximum {maximum}"` | `/age: Wert 15 ist größer als das Maximum 10` |

- **A display over finished errors**, not a validator setting: the templates change no verdict and no error,
  so `is_valid`, `validate` and the default `Display` cost nothing more, and the default messages stay
  byte-identical. It composes with `best_match`. The macros take no argument, because generated types
  return the same `ValidationError`s.
- **Keyed by `ValidationErrorKind` variant name** (`AboveMaximum`, `MissingRequired`), with the variant's
  fields as `{placeholders}` and `{{` / `}}` as literal braces (precedent: gojsonschema's `Locale`,
  JsonSchema.Net's `ErrorMessages`, json_schemer's i18n keys, opis's `{placeholders}`). Keyword names were
  rejected: one keyword has several kinds (`type` has 8, `oneOf` has 2) with different fields. `causes`
  is not a placeholder; a list prints as its items joined with `, `, and a non-string `InvalidFormat`
  value prints as JSON.
- **Keys follow the Rust names.** A release that renames a variant or field renames its key or
  placeholder, and a template file with the old name is refused, not silently ignored. A test reads the
  enum's source and fails until the table of kinds and fields matches it.
- **An unknown kind names the closest one** (`"maximum"` or `"above_maximum"`: did you mean
  `AboveMaximum`?), by case-insensitive match, then containment, then at most two edits; with no close
  kind, the message lists every kind.
- **Checked when set**: an unknown kind, an unknown placeholder or an unmatched brace is refused, every
  problem collected into one `ErrorList` (the crate's rule), so rendering cannot fail.
- **Rejected:**
  - A message closure per kind: Rust callers who need logic match on `kind`, and a closure cannot come
    from a file, which the CLI and translators need.
  - A built-in catalogue of languages (ajv-i18n, JsonSchema.Net's resources): translations go stale with
    every new kind, and a file per language is a caller's choice.
  - A schema-level `errorMessage` keyword (ajv-errors): it is non-standard, and templates in a file
    keep a schema portable.

### User-defined formats

- **Two methods**, `format` (a `&str` check; other instance types pass, like the built-in formats) and
  `value_format` (any instance, for formats such as OpenAPI's `int32` / `double` that describe numbers).
  Rejected: one generic method, because a closure whose argument type is not written out infers cleanly only
  against a single `Fn` bound, and the common string case stays short.
- **Resolved at compile time like built-in formats**: applied only where the dialect asserts formats, and
  known in every draft, so neither the `format-assertion` vocabulary nor `UnknownFormats::Reject` rejects it
  as unknown (see [format](#format)).
- A user format replaces a built-in one of the same name; registering a name twice keeps the last.
- The failure's value is a `serde_json::Value`, so a non-string failure keeps its value.
- Precedent: jsonschema-rs and boon (a closure per name); boon and ajv also let a format see non-strings.

### Custom keywords

- **A factory and a trait, not a closure per instance.** The factory runs once per schema object that has
  the keyword, on its value, at compile time; the `CustomKeyword` it returns checks each instance. So the
  value is parsed once, a bad value is a compile error (not a per-instance failure), and the built keyword
  keeps what it precomputed. This is the shape of jsonschema-rs `with_keyword`, ajv `addKeyword` with
  `compile` and santhosh-tekuri `RegisterExtension`.
- **`is_valid` is a provided method** defaulting to `validate(..).is_ok()`: the verdict mode and the
  branches it decides call `is_valid`, so an implementation whose message is costly overrides it.
- **A custom keyword is a leaf assertion**: it gets the leaf fast path and the `items` loop swap, and runs
  before `unevaluated*`. Its call in the leaf function is kept out of line: inlining it grew that function,
  which every leaf runs, and slowed validation with no custom keyword defined.
- **Not offered: applicator custom keywords** (a value holding subschemas the evaluator walks). They would
  put the evaluator's location frames, annotations and depth guard in the public API; a keyword that needs a
  subschema checked can compile one itself.
- **Names some draft defines are refused** (`StandardKeywordName`), checked against every draft: the
  standard keyword would always win, and the typed model keeps some other-draft keywords in its own fields,
  where a custom keyword could not read them. Defining a name twice keeps the last factory.
- **Where it runs:** every draft, whatever vocabularies the metaschema lists, since the specification
  leaves unknown keywords to the implementation and the user defining one decides. Not beside a `$ref` in
  drafts 4–7, which ignore `$ref`'s siblings. A metaschema whose `$vocabulary` *requires* the keyword's
  vocabulary is refused unless that vocabulary is declared on the registry builder.
- With none registered nothing changes: an unknown keyword stays in `extensions`, and compile skips the
  lookup. Strict parsing (`disallow_unknown_fields`) rejects the keyword as unknown, so such schemas are
  parsed with it off.
- **Not offered on the CLI or the macro** (a keyword is code). Self-validating generated types do not run
  custom keywords: their embedded validator is compiled without the user's builder.

### Instances other than `serde_json::Value`

Every entry point that reads an instance is generic over the `Instance` trait; the evaluator is
monomorphised per representation, so the `Value` path costs nothing for the abstraction.

- **Arrays are slices of the representation's own values** (`&[I]`). Every array keyword indexes, slices or
  walks items several times (`prefixItems`, `uniqueItems`' pairwise scan, `contains` counting,
  `unevaluatedItems` positions), and a slice gives all of that. Rejected: jsonschema-rs's associated node
  type, which supports non-contiguous arrays at the cost of a handle on every access; representations in
  practice (serde_json, simd-json, YAML and TOML trees, PyO3 lists copied into a `Vec`) hold vectors.
- **Numbers are a `Cow<serde_json::Number>`.** Every numeric keyword already compares `Number`s exactly (see
  [Numbers](#numbers)), so a representation lends or builds one. Rejected: a second numeric trait
  (jsonschema-rs's `JsonNumber`) that would have to reproduce the exact comparisons. `Value` lends, so its
  path allocates nothing.
- **Strings are `&str`**, which every representation can lend.
- **Object members iterate in a stable order, and positions identify them**: `unevaluatedProperties` and
  annotations mark members by position, so every `iter` call must give the same order. The sorted merge
  walks run only when the representation declares sorted keys (`InstanceObject::SORTED_KEYS`) *and* the
  compiled schema found serde_json's maps sorted; any other representation takes the by-name path, with the
  same results.
- **Repeated member names are evaluated like any member**: a custom representation may hold two members of
  one name (serde_json cannot), and every keyword then evaluates each, as a walk over `iter` does. The paths
  that assume one member per name (`properties` looking its names up with `get`, the closed-object form
  reading extra members as unknown and counting the required ones, the member index's name check) depend on `InstanceObject::UNIQUE_NAMES`,
  a constant, so serde_json's maps (which declare it) pay nothing and other representations walk unless
  they declare it. The name-presence keywords (`required`, `dependentRequired`, `dependentSchemas`) need no
  flag, since a repeat changes no answer. Rejected: requiring unique names of every `Instance` with a debug
  assertion, which gives wrong verdicts in release builds for an input the trait can express, and a
  release-build check, which costs a sort per object on every path.
- **Compared as a whole value, such an object has only each name's last value**, as JSON readers keep it and
  as `to_value` builds it: `{"a":1,"a":2}` equals `{"a":2}`. So `const`, `enum` and `uniqueItems` give the
  answer the object would get after a trip through a reader, in either order of the two sides, and
  `json_hash` hashes only those members.
  - Cost: a pair of objects that both declare `UNIQUE_NAMES` pays nothing. Any other pair is matched name by
    name, by position where the two list the same name there, and one side's names are then checked for a
    repeat: against each other for a few, through a bitmap on the stack for up to 256, sorted beyond. Only
    objects that repeat a name, or have many names in another order, are copied and sorted. Objects with different member counts are unequal
    only once a name of the longer one is missing in the shorter, so that takes more than one comparison.
  - At most 128 names are looked up, then both sides are sorted: a type's `get` may scan its members, and one
    scan per name is quadratic. Up to 128 members the sort would cost more than the lookups.
  - Rejected: sorting both sides at the first name out of place, and no bitmap. The code is shorter, but
    comparing two objects of 64 to 256 members with different names takes over ten times the instructions
    (the first lookup settles most such pairs), and two that list their names alike, unsorted, up to three
    times.
  - Rejected: comparing the members as a list with repeats (`{"a":1,"a":2}` differs from `{"a":2}`). It would
    make `uniqueItems` pass where the same text read into a `Value` fails.
- **`to_value` for what needs a `Value`**: custom keywords, whole-value user formats, error details that
  carry the instance and output annotations. None runs on a valid instance unless the schema uses it, so the
  valid path of any representation never converts.
- **Keywords view the instance only when they need its type.** Dispatch matches the keyword alone, and each
  type-specific arm calls `view` for the one variant it reads; for `Value` that folds into one tag test.
  Rejected: viewing once before the match, which built the whole view for every keyword (two jump tables,
  even for keywords that ignore the type) and measured slower
  ([#261](https://github.com/goddtriffin/json-schema-rs/issues/261)).
- **Generated types stay on `Value`**: their deserialization reads the union choices recorded on a `Value`
  tree, so `Validated<T>` and the generated validators check `Value` only.
- **No CLI flag or macro setting**: the CLI reads JSON and YAML into `Value`, and the macros generate types;
  neither has another representation to offer.

### CLI `validate`

Usage and flags are in [README.md, CLI](README.md#cli) and `jsonschemars validate --help`.

- **Exit codes:** `0` conforms, `1` does not, `2` no verdict (a document unreadable or unparseable, or a
  registry or compile problem, one `schema error:` line each). Keeping `2` apart mirrors the library's split
  between schema and instance errors ([Output formats](#validation-errors-and-their-locations)).
- **Several payloads share one compiled schema**, each with its own verdict: the exit code is the worst
  (`2` over `1` over `0`), every payload is reported in order (error lines prefixed with its path;
  `--output` as one JSON array of `{"instance", "output"}` records, so a reader gets one document), and an
  unreadable payload does not stop the others. A single payload gets no prefix and no array.
  `--coerce-types`, `--remove-additional` and `--apply-defaults` take one payload, since they print the
  changed payload.
- **Documents are all read before failing**, one `error: <path>: <problem>` line each, like `generate`. A
  resource of `-` is refused, since stdin carries the schema or payload.
- **Base URIs:** the schema file is read from the `file:` URI of its canonical path (stdin has the default
  base), so its relative `$ref`s reach the files beside it. Each `-r/--resource` is a registry document
  reached by its `file:` URI, root `$id` and embedded `$id`s without retrieval, which is how a schema whose `$ref`s name
  `https://` documents validates offline. Other documents go through the retriever (see
  [Cross-document `$ref`](#cross-document-ref)).
- **Without `-s`, each payload's `$schema` names its schema**: the CLI compiles a root
  `{"$ref": <the payload's $schema>}` based at the payload's `file:` URI, so the value resolves and is
  retrieved exactly like any `$ref`; payloads naming the same schema share one compile. The price is a
  `/$ref` prefix on evaluation paths, which is honest: evaluation does go through that `$ref`.
- **YAML:** `.yaml` / `.yml` schema, resource and payload files are parsed with `serde-saphyr` into a
  `Value`, and so is a `file:` document a `$ref` names whose path (as the `$ref` wrote it, before symbolic
  links) ends in `.yaml` / `.yml`: the CLI's retriever reads it through `FileRetriever::read_text` (the same
  file-root checks) and parses it itself, so the library takes no YAML dependency. Stdin stays JSON (no
  extension to go by), and so do `http:` / `https:` documents. Plain scalars resolve by the
  [YAML 1.2 core schema](https://yaml.org/spec/1.2.2/#103-core-schema), the one JSON-compatible YAML is
  written against: only `true` / `false` (any of their three cases) are booleans, so `NO` and `on` are
  strings, `<<` is an ordinary key, and a number spelling outside the schema (`1_000`, `0b11`, `-0x10`)
  is a string. `serde-saphyr` follows YAML 1.1 for the rest and has no setting that reads `012` as the
  core schema's decimal integer 12 (it gives the float 12.0, which draft 4's `integer` rejects), so the
  CLI reads every scalar with its source span and re-resolves each number from its written text.
  An explicit tag is the author's choice and wins over the core schema: `!!int` reads the scalar as an
  integer in any spelling `serde-saphyr` accepts (`0b11` is 3, `0xff`, `1_000`), `!!float` makes a float
  (`1` is 1.0), `!!str` stays a string, and a quoted scalar under `!!int` / `!!float` is read from its
  content (`!!int "12"` is 12). `!!bool` follows `serde-saphyr`'s strict booleans, so `!!bool yes` is an
  error. `serde-saphyr` does not report tags to a visitor, so the CLI reads them from the source in
  front of the scalar (the `!!` and verbatim `!<tag:yaml.org,2002:...>` forms, anchors allowed between),
  on the scalar's own line. A tag on the line before its scalar (`a: !!float` then `1` on the next
  line) is ignored, so the value reads by the core rules and is 1; a tag word in a comment never tags.
  `!!int 012` stays `serde-saphyr`'s `invalid u64` error.
- **`file:` URIs as arguments:** every file or directory argument of every subcommand goes through one clap
  value parser that reads a `file:` URI ([RFC 8089](https://www.rfc-editor.org/rfc/rfc8089)) as the local path
  it names, so a URI another tool prints works as is and the document's base URI is the one its plain path
  gets. A `file:` URI is anything starting `file:` (any case), so a file whose name starts `file:` needs a
  `./` in front. A relative `file:` URI or one naming another host is refused, since there is no base to resolve
  it against and no remote file to read. Any other `scheme://` is refused with a pointer to the path or
  `file:` forms rather than read as a missing file; without `//` (`a:b.json`, `C:\a`) the argument stays a
  path, since a colon is legal in a Unix file name and a drive letter is not a scheme. A query or fragment is
  refused too: no file has one, and dropping it would read a file the URI does not name.
- **Encoded separators in `file:` URIs:** `file_path` (and so `FileRetriever`, a `$ref` and every CLI argument)
  refuses `%2F` in a path, and `%5C` on Windows. Decoding it would merge two segments into one path
  (`d%2Fe/a.json` → `d/e/a.json`), so another file than the URI names would be read.
- **HTTP options** (`--connect-timeout`, `--timeout`, `-k/--insecure`, `--cacert`, all needing
  `--allow-remote-refs`) live in the CLI only: it builds a `reqwest` blocking client and hands it to
  `HttpRetriever::with_client`. Rejected: a library options struct restating reqwest's builder, and TLS
  backend features. A library user configures the client directly and picks native-tls through reqwest's
  own feature (feature unification) and `use_native_tls()`.
- **A closed stdout** (`validate ... | head`): every subcommand writes stdout through one helper that treats
  `BrokenPipe` as the reader being done, drops the rest and carries on silently, so the run ends with the
  exit code it would have had with every byte read (`0` for a transform, the verdict for `validate`). The
  exit code then does not depend on when the reader stopped, and a `pipefail` pipeline still sees an invalid
  payload as `1`. Any other stdout error is reported (`1` for a transform, `2` for `validate`). Rejected:
  - exiting `141` (128 + `SIGPIPE`): a Unix signal convention with no meaning on Windows, and it hides the
    verdict;
  - restoring the default `SIGPIPE` handler through libc: Unix-only.
- **A closed stderr** (`2>&1 | head`): every message goes through a second helper that writes each line in
  one write and, on the first failed write, drops it and every later message; the exit code stays the one
  the run would have had (clap's usage errors already ignore write errors and exit `2`). This covers every
  stderr error, not only `BrokenPipe`: stderr is the only place an error could be reported. Rejected:
  - changing the exit code (gnulib's `close_stdout` exits with failure when stderr cannot be closed): it
    would hide the verdict, the one result a caller of `validate` relies on;
  - retrying each line: dropping the rest keeps a half-written line from being followed by later ones and
    skips formatting messages nobody reads.
- The CLI crate denies `clippy::print_stdout` and `clippy::print_stderr`, so a `println!` or `eprintln!`
  cannot bypass the two helpers.

## Codegen

### Codegen backends

Codegen sits behind one trait, `CodeGenBackend`: a backend takes a `CodeGenInput` (the input schemas, their
optional retrieval URIs, a retriever and the settings retrieved documents are parsed with) and `CodeGenSettings`,
and returns one buffer per input schema, an optional shared buffer and each schema's root type name. The CLI, the
library (`generate_rust`) and the macro all go through it, so they produce the same code. Rust (`RustBackend`) is
the only backend. It lowers a language-neutral type graph (see
[Codegen intermediate representation](#codegen-intermediate-representation)), so another language implements
`CodeGenBackend` over the same graph and only adds its own lowering and a CLI language name.

No library crate depends on another generator ([Architecture](#crates)).

#### Entry points

What each entry point does and takes is in rustdoc and the [README](README.md#usage); these are the reasons
behind it.

- **Shared items without text rewriting.** Items used by several schemas go to one shared buffer, and every
  per-schema buffer reaches them as `super::shared::Name`. The CLI writes `shared.rs` beside a `mod.rs` that
  declares it, and every subdirectory's `mod.rs` re-exports its parent's (`pub use super::shared;`), so that path is
  right at any depth, whether the output directory is a crate root or a submodule. The library leaves placement to
  the caller (the shared buffer goes in a sibling module named `shared`); the macro emits that module itself.
- **All inputs are attempted.** The CLI reports every schema that fails to parse, then exits with failure and
  writes nothing, so one run shows every broken input.
- **The macro exposes every setting.** Its arguments are the `CodeGenSettings` and `JsonSchemaSettings` fields,
  named like the builder methods and built field by field with no `..`, so a new field fails to compile in the
  macro until the macro accepts it. Two settings cannot apply to an expansion and are left out: `shared_path` (the
  macro places the `shared` module itself) and `header` (comments are not tokens).
- **Macro errors are collected and placed.** Every problem (an unknown or repeated setting, an ill-typed value, a
  feature-gated value without its feature, each schema parse error, an unreadable file) is its own compile error
  at its span, so one build shows them all. Each starts with its code and name
  ([Diagnostics](#diagnostics)). A parse error adds no other prefix: the span already names the schema, as the
  CLI's `<file>: ` prefix does.
- **Macro rebuild tracking.** Cargo reruns a proc macro only when the invoking crate changes, so the expansion
  emits an unused `const _: &[u8] = include_bytes!(..)` for every file it read (each path input and each file a
  `$ref` retrieved); the compiler lists them in dep-info and Cargo rebuilds when one changes. The path is
  `concat!(env!("CARGO_MANIFEST_DIR"), "/<relative>")`, so the expansion names no absolute path of the build
  machine. typify's `import_types!` uses an absolute path; schemafy tracks nothing; `proc_macro::tracked_path`
  is the proper tool but is unstable.
- **No re-export of the macro from the main crate.** The macro crate depends on the main crate for codegen, so a
  re-export would make the workspace's dependencies cyclic. Consumers add `json-schema-rs`, `json-schema-rs-macro`,
  `serde` and `serde_json`.

#### Customization

Extra derives and attributes, per-type patches, conversions, replacements and the `x-rust-type` extension give
parity with typify (`with_derive` / `with_attr` / `with_patch`, `with_conversion` / `with_replacement`,
`with_crate` / `with_unknown_crates`) and jsonschema2pojo's type mappings. With none set, output is byte-identical
to output without them.

- **Keyed by the allocated name.** Patches and replacements name a type as the user sees it in the output (typify
  does the same), so they apply after name allocation. Renames are checked after every patch applies, so two
  patches can swap names.
- **Every problem is an error, collected into one `CodeGenError::Customization`.** A key that names no generated
  type, a rename that is not an identifier or clashes, a derive that is not a path, an empty or `#[`-wrapped
  attribute, a replaced root. A silently ignored key is a typo that hides; typify ignores unknown patch keys.
- **A derive is added only when the type lacks it**, compared by last path segment (`serde::Deserialize` matches
  `json_schema_rs_macro::Deserialize`). `Serialize` and `Deserialize` are never added: every item implements both,
  derived or by hand, and a second would conflict. A derive the type cannot satisfy (`Hash` over a
  `serde_json::Value` field) is the user's to fix, as with typify. A plain `pub type` alias takes nothing: an
  alias cannot carry derives or attributes.
- **`serde(deny_unknown_fields)` is left off where serde cannot take it.** The settings docs use it as their
  example, so it must leave every type compiling. A closed object is already `deny_unknown_fields` (serde
  rejects the argument twice), and an open one that keeps unknown keys in a `#[serde(flatten)]` map (the default,
  and every object under `Capture`) cannot take it beside the map, so codegen drops the argument there. An open
  object under `UnknownProperties::Drop` has no map, so it keeps the attribute and rejects unknown keys, as the
  user asked. A value enum has no serde derive to read any `serde(...)`, so it gets none of them. Only that
  argument goes; the rest of the `serde(...)` stays, and a `cfg_attr` gets the same rule for each attribute it
  holds. String enums and unions keep it, where serde accepts it and it changes nothing.
- **Of serde's container arguments, generating takes only `deny_unknown_fields` and `rename`.** The schema
  decides how a generated type reads JSON, so an argument that changes that is refused, with the attribute and
  the reason, rather than producing a type that reads keys into the wrong place. `rename_all` (and
  `rename_all_fields`) is refused: each field and variant already reads the key or value its schema names,
  through codegen's own `rename_all` or per-member `rename`. A second rule would either repeat codegen's (serde
  rejects it) or move snake_case keys away from their fields into the catch-all map, silently. Folding it in
  instead would make it do nothing. `default` is refused: it lets a key the schema `required`s be absent, and a
  struct whose keys are all optional already reads an absent key as `None`. The others (`tag`, `untagged`,
  `transparent`, `from`, `into`, `bound`, ...) change the shape codegen writes or are arguments the generated
  `Deserialize` does not read. `rename` is kept: it changes only the type's name in serde's messages (and
  formats that write type names), never a key, so the generated `Deserialize` accepts it as serde's does.
  The check runs on the attribute text, inside a `cfg_attr` too, for every item, value enums included.
- **A conversion matches a subschema equal to its schema, annotations ignored.** typify compares whole schemas,
  so a described property never matches there. Every other keyword must match, since the user's type might not
  hold a constraint the conversion's schema lacks. A subschema whose `type` adds `"null"` to the schema's type
  matches too and becomes `Option<T>`: nullable copies are common and typify misses them. The first matching
  conversion wins.
- **Conversions match during the type-graph build**, before deduplication and naming, so a converted subschema
  never becomes a generated type.
- **A converted field keeps its subschema for [reverse codegen](#schema-generation-reverse-codegen).** The
  target type need not implement `ToJsonSchema` (`rust_decimal::Decimal` does not), so each used conversion gets
  a marker type (`json_schema_rs::schema_marker!`) and its fields `#[json_schema(with = "...")]`.
- **Self-validating output validates before conversion.** The embedded schema keeps the converted subschema, so
  `TryFrom<Value>` and `Validated<T>` check it, and a union picks a converted branch only after validating. A
  plain `Deserialize` checks only the Rust shape: validating the user's type would mean wrapping it, which changes
  the field's type. typify does not validate at all.
- **A replacement removes a whole named type** (and whatever only it reached), so the user's type must implement
  everything generated types derive, `ToJsonSchema` included: its reverse schema stands for the replaced type's.
  Replacing the root is an error, since the root is the output's entry point.
- **`x-rust-type` is ignored by default** (`UnknownCrates::Generate`, no crates): JSON Schema ignores unknown
  keywords, so plain schemas and spec-exact output are unaffected and a malformed extension is no error. typify's
  default is the same.
- **The crate's version is the user's, the requirement is the schema's.** The schema says which versions its
  type is compatible with; the settings say which version the output depends on. A listed crate is used when its
  version satisfies the requirement (parsed leniently, as cargo reads `1.2`); an unlisted one follows
  `unknown_crates`, and `Deny` reports every offending extension at once.
- **Paths are absolute (`::crate::rest`)** so a generated module or type of the same name cannot shadow the crate;
  a rename maps a dependency renamed in `Cargo.toml`.
- **`parameters` are ordinary subschemas**, generated or matched like any other and collected raw so their
  `$ref`s resolve.
- **The extension is read after conversions.** A conversion still matches by equality, and a subschema with the
  extension never equals a conversion schema without it, so the two do not compete. On a flattened `allOf`, the
  first conjunct's extension wins, and flattening keeps that conjunct.
- **The named type supplies `Serialize`, `Deserialize` and `ToJsonSchema` itself.** The extension exists to reuse
  types already generated from the same schema, which derive all three, so no `with` marker is emitted (unlike a
  conversion). Self-validating output still embeds the subschema.

### Codegen intermediate representation

Rust codegen is a pipeline over a language-neutral **type graph**, lowered to Rust only at the end. Background and
the competitor survey: `research/synthesis.md` §12–§18.

- **No recursion, no hidden order.** Every step is iterative (explicit stacks, work queues, union-find), so no
  schema depth can overflow the stack, and every ordering is explicit, so output is byte-identical across runs.
- **One registry per input schema**, built once; every `$ref` resolves through it in the scope it was written in
  (see [Schema registry](#schema-registry)).
- **A node is a conjunction.** Each node is built from the schema objects an instance must satisfy together (a
  schema, its `$ref` target, its `allOf` branches, and with `flatten_single_entry_combinators` the entry of a
  one-entry `anyOf` / `oneOf`). Its identity is that set of objects plus a type mask.
- **Ids are reserved before nodes are built**: the root and every `$defs` / `definitions` entry first, then each
  child as it is requested. A `$ref` back to a node under construction reaches its reserved id, so recursive
  schemas terminate and recursion is a cycle in the graph; `$defs` entries nobody references are still emitted.
- **Only evaluated keywords shape a type.** The builder reads a schema only through `Keywords`
  (`type_graph/keywords.rs`), which hides what the validator does not evaluate there: `$ref` siblings a draft
  ignores, keywords the draft does not define, and the applicator or validation keywords of a dialect without
  that vocabulary. Which vocabulary a keyword needs is the owner in its [keyword-value](#keyword-values) entry, so a
  new keyword cannot be forgotten here. A type built from a hidden keyword would reject what the schema accepts:
  without the applicator vocabulary `properties` and `allOf` give any value, not a struct. This holds the same for a
  root and for a schema another names, since the dialect is read per schema. A `$defs` entry is still emitted, as any
  value when no keyword of it counts. One view, not a check at each use: a forgotten check is invisible until a
  schema with an unusual dialect meets it.
- **Boolean schemas are conjunctions too.** A `true` root is the empty conjunction (any value); `false` is an
  unsatisfiable conjunction, an enum with no values.
- **Constraints that do not change the Rust type** (`minLength`, `pattern`, `minItems`, ...) ride on the node for
  the `#[json_schema(...)]` round-trip attributes and for [self-validating types](#self-validating-types).
- **A child type is never narrower than its parent allows.** A keyword types a child only where it applies
  unconditionally, so a key only `then` or `else` defines, the unnamed keys under several `patternProperties`,
  and the elements after a 2020-12 `prefixItems` take a wider type (see [Applicators](#applicators)). What the
  wider type does not check, a self-validating parent does. It follows that a child is valid whenever its parent
  is, which [trusted deserialization](#self-validating-types) relies on. An [inferred type](#type) is the exception
  at every level alike: a value it cannot hold is refused, never read wrongly.

#### Unions that lead back to each other

A union's branch can lead back to the union at the same value: a base whose `oneOf` names children that are each
an `allOf` of the base, or definitions whose `anyOf` name each other. Each step round such a loop adds a schema to
the conjunction, so distributing every union gives a type for each *set* of schemas the loop can gather, 2^n for n
of them. The builder finds the loops as the strongly connected components of the schemas applied in place through
`$ref`, `allOf`, `anyOf` and `oneOf` (`type_graph/loops.rs`; a property, an item, `not`, `if` or `dependentSchemas`
is not a step, since a union there shapes another type or none).

**Rule.** The branches of a union with a branch that leads back to its owner are first read through the unions
inside them: a branch on the loop that is only a union (besides a `type`, annotations and keywords that only
validate, such as `required`, `enum` or `minLength`), written in place or named by a `$ref`, stands for its own
branches. `{"anyOf": [{"$ref": X}, {"type": "null"}]}` is then decided as `{"$ref": X}` is; left whole, the wrapper
is a schema of its own that no conjunction holds, and every set of wrappers gets a type.

A wrapper's validation keywords go with each of its branches: a variant's conjunction holds the wrapper too, its
union consumed, so the variant validates at the whole wrapper and a property the wrapper requires is a required
field. They have no say in whether a union is answered, which the branches alone decide. With
self-validating types, a `null` branch with such keywords around it stays a variant, since an `Option` would read
`null` without checking them.

The union is *answered* when one of these branches is in the conjunction, or the same union was distributed into it
before. An answered union adds only the branches that add something to the type:

- a branch that leaves the loop;
- a branch on the loop through which a value can be valid without returning to a schema of the conjunction, unless a
  union distributed before offered it. That union may have offered it only to some values (under a `required`, say):
  the others still read, with the branch's properties as unknown keys, since asking for the same keywords too would
  build a type for each set of them;
- a branch for values the rest would refuse. A conjunction of untyped objects is a struct
  ([inferred type](#type)), and a loop can admit `null` or a string beside it. So a branch off the loop whose
  keywords say another type, and add nothing else, stays a variant, and when a branch was offered only to some
  values, so do those by which the loop's other schemas leave it; neither when a union distributed before has the
  same variant for the same values. A branch that says no type (`{}`) is that struct again, in a loop or not, so
  values that are no objects are refused although it accepts them;
- when the conjunction holds no branch that leaves the loop yet, those by which the loop's other schemas leave it
  (the schemas in the conjunction, and those with a way out). The last variant takes the values that leave there,
  before a union further out is asked, and would leave their properties untyped.

With none to add, the conjunction is one struct: a child holds the base's properties and its own. Otherwise the
variants are those branches, then the conjunction without the union, which reads every value the others do not take.

| Loop | Types |
|------|-------|
| a base and n children that name it | n + 1, and one per child definition when self-validating |
| n definitions that each name all the others | one struct per pair, one union per definition |
| the same, each reference inside a union with `null` | the same |
| the same, with validation keywords beside each of those unions | the same |
| n definitions that each name all the others, each reference inside a union with a way out of its own | a pair's struct per way out: about n^4 / 2 when self-validating, else about 3n^2 / 2 |

- **Sound for `anyOf` and `oneOf` alike.** Beyond the inferred type of untyped objects, a type may read more than its
  schema accepts, never less, and the verdict is the validator's, which still applies the whole keyword (`oneOf`'s
  exactly one included). Leaving out a branch only leaves out properties: a value that has them keeps them as unknown
  keys, as a value of two `anyOf` branches keeps those of the branch not taken. The last variant also accepts what the
  others do, and branches read through a union inside a `oneOf` can overlap, so such a union is written as an `anyOf`,
  and it has no discriminator tags; the tags on the union that is distributed first are unaffected.
- **Independent of order.** A union is answered by what the conjunction holds, and all unions of a conjunction are
  decided at once, round by round. A wrapper named twice, each time beside another `type`, is read for the types of
  both places. The branches kept stay in schema order, those of other schemas after them, then
  what adds nothing: the conjunction without the union, or a branch that is the union's owner again.
- **Limits.** With `UnknownProperties::Drop`, the properties of a branch that was left out are dropped as unknown,
  and a value that holds through several branches keeps the properties of the first variant that takes it, as in
  any `anyOf`. A wrapper that is more than a union (it has properties of its own, or two unions) is a schema like
  any other of the loop, and so is a union reached a second time with other validation keywords around it: opened
  once per path, a chain of n unions that each name the next under two sets of `required` would have 2^n branches.
  Wrappers that name each other, each with its own `required`, therefore give more types than wrappers without (still
  polynomially many).
  The number of types stays exponential where the combinations are real: a loop with exponentially many paths on
  which no schema names an earlier one, and definitions that name only later ones (no loop). Every combination is
  then a set of typed properties that a value can have.
- Rejected: `serde_json::Value` for a branch that leads back (small loops lose their typed variants); a limit on
  the number of types; answering a union by any branch in the conjunction without a loop, which changes types that
  are small and exact.

#### Passes

Run in this order, each for a reason the next one needs:

1. **`collapse_wrapper_cycles`.** A cycle of only `Option` / `Box` nodes
   (`{"anyOf": [{"$ref": "#"}, {"type": "null"}]}`) holds no type information and becomes `Any`, so later passes
   can peel wrappers without looping.
2. **`order_variants`.** Integers come before numbers in every union, since serde tries untagged variants in
   order.
3. **`record_variant_targets`.** Each union records the schemas it validates its variants against, before the
   next two passes change what a variant's type holds.
4. **`flatten_options`.** "`X` or null" for an `X` that allows null itself (a ref to a nullable definition) is
   an `Option` of an `Option`, which becomes one. Both levels mean JSON `null`, and reading never gives
   `Some(None)`. It is a pass because `X` may still be unbuilt when the union around it is.
5. **`dedup`** (see *Deduplication*).
6. **`name_option_inners`.** A nullable definition (`{"anyOf": [X, {"type": "null"}]}`) is an `Option` node
   holding the definition's key and title; the node for `X` comes from `X`'s own location, which proposes no
   name. When it has none of its own, it takes the `Option`'s proposals, so it is named after the key as
   `"type": ["object", "null"]` is, not `Unnamed`. A node that proposes a name keeps it, so a `$ref` branch
   keeps its target's name.
7. **`name_container_cycles`.** A cycle with no struct, enum or union (an array or map of itself,
   `{"items": {"$ref": "#"}}`) has no Rust type, since `type A = Vec<A>` is not valid Rust. One node of each such
   cycle becomes a recursive newtype, `pub struct A(pub Vec<A>);` (`#[serde(transparent)]`, so the JSON is
   unchanged; with an entry, it validates itself like a root newtype). A depth-first walk over unnamed nodes names
   the node at each back-edge, below any `Option` / `Box` (a nullable definition is `Option<A>` with
   `A(Vec<Option<A>>)`), and gives it those wrappers' name proposals. Every cycle holds a back-edge, and each
   node is visited once. Every later step stops at named nodes, so this keeps them finite.
8. **`break_cycles`.** Boxes each back-edge of by-value containment only (struct fields and union variants,
   through `Option`); `Vec`, maps and `Box` already give indirection. It starts from each root, then its
   definitions, so the same edges are boxed on every run.
9. **`in_place_loops`.** Marks the unions on an in-place loop: the members of each strongly connected component
   with a cycle, over the edges from a union to the unions its variants are (through `Option` and `Box`; a
   struct's fields and an array's items are other values). Only these unions guard their reads against an
   in-place loop (see *Self-validating types*).
10. **`box_large_values`** (see *Large values are boxed*).

**Deduplication.** Structurally identical named types merge, within a schema and across schemas, unless
`DedupeMode::Disabled`. The pass refines a partition (start with classes by own content, split by children's
classes until stable), so recursive types compare exactly by their unfolding. Name proposals of every member are
pooled, so a root identical to a `$defs` entry takes the `$defs` name. A named type used by two or more schemas,
with everything it reaches, goes to the shared buffer. With self-validating types on, merging also requires
equal validation (see *Identity* under [Self-validating types](#self-validating-types)).

**Large values are boxed.** Codegen nests every non-recursive definition by value, so a type's size is the sum
of everything it reaches, and deserializing a modestly nested valid instance of a schema with many definitions
overflows a small thread stack (a spawned thread's default, tokio's), with serde's derive as with ours, because
every nested visitor's frame holds its struct's slots. The pass boxes a field or union variant whose struct or
union is estimated over **256 bytes** by value. The estimate uses fixed 64-bit sizes from the node kinds alone,
so output does not depend on the build machine. Children are visited first, so a parent counts its boxed children
as pointers; map values and array items are on the heap already and are never boxed. 256 was measured: smaller
limits traded speed between fixtures for more allocations
([#120](https://github.com/goddtriffin/json-schema-rs/issues/120)).

**Render.** Items come out in dependency order (children before parents, fields in JSON key order), each buffer's
imports are exactly those its rendered types recorded: no text is scanned or rewritten after rendering.

#### Fields

Absent and `null` are different values, and the field type keeps them apart:

| Property | Rust type | Why |
|---|---|---|
| required, not nullable | `T` | |
| optional | `Option<T>`, skipped when `None` | absent stays absent on output |
| required, nullable | `Option<T>` read with `Option::deserialize` | absence is still an error |
| optional, nullable | `json_schema_rs::Nullable<T>` | three states: absent, `null`, value |
| optional, of a type that holds `null` itself (`Value`, a union with a null branch) | `Option<T>` through `deserialize_some` | `None` is absent, `Some(Null)` is `null` |

- **`Nullable`, not `Option<Option<T>>`.** The double `Option` keeps the three states apart too, but clippy's
  pedantic `option_option` fires on every such field wherever generated code is not exported API (see
  [Lint-clean output](#lint-clean-output)), and `Some(Some(x))` reads badly. `Nullable` names the states.
- **Round trip.** With the defaults, deserializing a valid instance and serializing it back gives a JSON-equal
  instance: absent stays absent, unknown keys are kept in a flattened map, arrays keep order, and `default` is
  never filled in.
- **A property schema `false` is omitted**; `true` or `{}` is `serde_json::Value`.
- **Docs and `deprecated` come from the property schema**, not its `$ref` target: they describe the property.
- **`rename_all` only when it saves lines.** A struct or string enum gets one container `rename_all` when its
  members mostly follow one of serde's case rules, and only the members the rule misses keep their own `rename`.
  The rule is serde's conversion character for character (`sanitizers::RenameRule`), chosen to leave the fewest
  own `rename`s, and written only when it plus the remaining `rename`s is shorter than the `rename`s without it.
- **Defaults.** A string, number or boolean `default` becomes `#[json_schema(default = ..)]` so reverse codegen
  gives it back. An optional field whose default fits its Rust type also gets a `<field>_or_default()` accessor;
  one that does not fit (a string for a number, `300` for a `u8`) gets none, since it would not compile. A method
  lives in its struct's namespace, so accessor names never clash with fields or types.
- **Every string literal is escaped.** Renames, titles, patterns, defaults and enum values are written as Rust
  literals with every control character escaped, so no schema text can break or inject code.

#### Struct `Deserialize`

Every generated struct derives `json_schema_rs_macro::Deserialize`, not serde's. An optimized build of serde's
derive takes time superlinear in a struct's field count: its `visit_map` inlines every field's
`next_value::<T>()` into one function, and LLVM optimizes that function superlinearly, so schemas with
structs of several hundred fields (package.json's ESLint rules) take minutes to build.

- **A linear visitor.** One typed slot per field (left to inference, thousands of slots slow type checking), and
  per key one call to a shared generic `read_field`, so the visitor stays a flat list of calls. `read_field` is
  not `#[inline(never)]`: forcing it out of line made nested small structs read measurably slower.
- **Above 32 fields each read is a call of its own** (`APART_STRUCT_FIELDS`, `read_field_apart`). When LLVM
  inlines the reads of a struct with many fields, it keeps the slots in registers and stack copies that it moves
  again at every key, which costs more than the calls.
- **A newtype field reads its raw value.** A field whose type is a [constrained newtype](#constrained-newtypes),
  or an `Option` of one, reads the newtype's raw value (its inner type, its string, or `integer::Integer` of its
  integer) through the shared generic `read_raw`, then checks it into the newtype with `Newtype::check`, which
  no input format is generic over. So the code that reads from each input format exists once per raw type, not
  once per newtype. Read through `read_field`, a schema's newtypes would be most of its instantiations: one copy
  per newtype and format. The derive picks the reader by method lookup on `Reader<FieldType>` (autoref
  specialization): the newtype reader where `Newtype` holds, else `read_field`. Results and errors are the
  newtype `Deserialize`'s, which reads the same way. Containers (`Vec`, maps, `Box`) and `deserialize_with`
  fields read through `read_field`, which reads through `read_raw` too, so a `String` field and a
  `String`-backed newtype share one copy.
- **Keys are matched once**, by a non-generic `__field_index` emitted beside the visitor, so each input format
  dispatches on an integer and the key strings are compiled once. `KeySeed` is generic over that function, not a
  `fn` pointer, which is slower on small structs.
- **Two build strategies, split at 64 fields** (`WIDE_STRUCT_FIELDS`). Up to 64, each slot is moved into the
  struct expression, as serde does: the fastest code. But each field's `?` then drops a different set of values,
  and an optimized build compiles that cleanup in time quadratic in the field count. Above 64, values are taken
  out of their slots one by one and the struct is built with no fallible step left, so every early return drops
  the same slots and the cleanup stays linear. Taking costs small structs a little, hence the threshold.
- **Cold paths stay out of line**: the `missing field` error, skipping unknown values.
- **Semantics and messages are serde's derive's** for the attributes codegen emits, which are exactly the ones it
  accepts; any other attribute, a generic type, an enum with a payload variant or a tuple struct is a compile
  error at its span. It reads a JSON object only: serde also reads a struct from a JSON array positionally,
  which no object schema allows.
- **`#[allow(deprecated)]` on the impl**, as serde's derive does: a deprecated field would warn, and `#[expect]`
  cannot be used because the lint fires only when such a field exists. This is inside the derive's expansion,
  not in the generated source.
- **String enums** (unit variants only; container `rename_all`, variant `rename`) derive it too: the visitor
  takes a JSON string only (`deserialize_str`), matched to a variant by a non-generic `__variant`, so
  `{"a": null}` is rejected (see [enum](#enum)). Unions, value enums and newtypes keep their own
  `Deserialize` (hand-written, or serde's under `#[serde(transparent)]`).

### Names

Every function that turns schema text into a Rust identifier (type, field, variant, module and path component)
lives in `sanitizers.rs`, one source of truth.

- **Always valid, never raw.** Keywords take a trailing `_` (`type_`, `Self_`; as module names, every keyword and
  a lone `_` take `_mod`: `type_mod`, `crate_mod`), leading digits a prefix, and invalid or non-ASCII characters
  become `_`, so output never needs raw identifiers. Field names are checked again after case conversion, because
  heck drops leading `_` (`_1a` gives `field_1a`, `__` gives `empty`). Case conversion uses heck (as typify does)
  with an explicit keyword set (strict and reserved, from the Rust Reference). schemafy uses Inflector with the same trailing-underscore escape.
- **Field names are snake case as rustc's `non_snake_case` lint reads it**, so consumer code compiles without
  warnings. A digit-led key goes through heck only when its `field_` name is not snake case already (`1A` gives
  `field_1a`, `1a_` keeps `field_1a_`): heck also trims underscores, and a name that is already clean stays as
  it is.
- **A `rename` whenever the serde name differs from the JSON key**, so sanitizing never changes the wire format.
- **Module names are unique where they are declared, and adding a file never renames another.** File stems and
  directory names become modules through `sanitize_module_name`, one `sanitizers::unique_module_names` call per
  place they are declared (one expansion, one playground file, one directory of CLI output); CLI, macro and
  playground share it. It allocates in two passes:
  1. a name that is already a valid, non-keyword module name keeps it exactly, first come in input order;
  2. the rest (names sanitizing changes, and repeats) are sanitized in sorted order, and one already taken gets
     `_2`, `_3`, ...

  So `type.json` beside `type_mod.json` gives `type_mod_2` and leaves `type_mod`, `a-b.json` beside `a_b.json`
  gives `a_b_2` and leaves `a_b`, and two `item.json` inputs or `sub.json` beside `sub/` all compile. The CLI sorts
  each directory walk (file systems list entries in no fixed order), so the same input always gives the same
  modules. Names collide ASCII case-insensitively but keep their casing (`Foo.json` and `foo.json` give `Foo` and
  `foo_2`; `Sub.json` beside `sub/` gives `Sub` and `sub_2`), because `Sub.rs` and `sub/mod.rs`, or `Foo.rs` and
  `foo.rs`, clash on macOS and Windows file systems. `shared` is always taken, so a `shared.json` keeps one module
  name (`shared_2`) whether or not the output has shared items. A suffix rather than the parent directory as a
  prefix (as type names do): a file input has no parent the output keeps, and the macro takes bare paths.
- **CLI module names changed from 0.1.1** to match the macro and playground, deliberately:
  - a leading digit takes a `schema_` prefix: `3d.json` was `_3d`, now `schema_3d`;
  - characters other than letters, digits, `_`, `-`, `.`, space and non-ASCII are dropped: `a+b.json` was `a_b`,
    now `ab`;
  - `shared.json` becomes `shared_2`, since `shared` is reserved for shared items.
- **Stable.** Generated code is vendored and diffed, so sanitizer output is deterministic and a change to it
  renames consumers' types; unit tests lock golden input/output pairs.
- **Numeric suffixes have no underscore** (`Accept0`, `Accept1`), keeping UpperCamelCase per the
  [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/naming.html). Fields of one struct and variants
  of one enum follow the same rule.

#### Name allocation

Names are proposals collected during the build, in tiers: `CodeGenSettings::root_name` for a schema's root
(`NameTier::Given`, used as written), then a `$defs` key, then the title (or property key, with
`ModelNameSource::PropertyKeyFirst`), then `Root` for a schema's root, then the property key (or title). Each item
takes its best proposal (lowest tier, then lowest schema index and JSON Pointer), so allocation does not depend
on traversal order.

- **`Root` outranks a key that refers back to the root**, so `{"children": {"items": {"$ref": "#"}}}` keeps the
  root named `Root`.
- **A nullable root's alias keeps the root's name.** A root that allows `null` beside a struct, enum, union or
  newtype is an alias, `pub type Root = Option<RootInner>;`: only the `Option` reads every valid instance, so it
  is the root type (`GenerateRustOutput::root_types`, `root_name`), and the inner type wanting the same name
  (`Root`, the title or `root_name`) takes `Inner` after it. An inner type named by a `$defs` key keeps it
  (`pub type Root = Option<Foo>;`). When another type already wants `RootInner` (a `$defs/RootInner`, a title or
  a property `rootInner`), that type keeps it and the root's type takes the first free `RootInner0`,
  `RootInner1`, .... A patch keyed by the root's name renames the alias, and its derives and attributes land on
  the inner type, since a plain alias takes none. The rejected alternative, the struct keeping the name and the alias taking
  a new one (`NullableRoot`), would make `root_name` name a type that rejects `null`.
- **A `$defs` key keeps its name over the default `Root`.** When a root without a title or `root_name` and a
  `$defs` key would both be `Root` (`{"$defs": {"Root": {...}}}`, or an OpenAPI component `Root` with no
  `openapi_schema`), the key keeps `Root` and the root takes the first free `Root0`, `Root1`, ...: the key is a
  name the author wrote, `Root` only a default.
- **A proposal with no letters or digits** (a title `"!!"`) is skipped rather than sanitized to nothing.
- **Clashes are resolved by context first.** Two items clash when they want the same name and would be visible in
  one module (the same module, or a shared item and a module that uses `shared`). A clashing item takes its
  parent's name as a prefix (`type` under `GeoJSON Point` and `GeoJSON Polygon`: `GeoJsonPointType`,
  `GeoJsonPolygonType`), unless that adds nothing (the name already starts with the parent) or does not tell the
  items apart (two `Item`s under one parent). The prefix is the parent's own name as its proposals rank: with
  `ModelNameSource::PropertyKeyFirst` the parent's key (`Root` for the root) comes before its title, so
  `config` under `first` (titled `First Title`) is `FirstConfig`, not `FirstTitleConfig`. Why: numeric suffixes say nothing about a type and renumber when a
  branch is added, churning vendored diffs; a parent always exists and is stable.
- **What still clashes is suffixed on every member** (`Item0`, `Item1`), never dropped or aliased.
- **Clashes are found by grouping, not by comparing pairs.** Items are grouped by wanted name, then by module;
  only the first item of each module is compared with the other modules, and a suffix is checked against the
  modules already holding it. Comparing every pair was quadratic in the items wanting one name (thousands of
  `Item`s took a minute); grouping gives the same names in time close to linear.
- **Union variants are named by what tells the branch apart**: its single string value (`const` or one-value
  `enum`), a property only it requires, a JSON type only it has, else the one property it declares in
  `properties`, only when every branch declares exactly one and no other branch declares or requires it, else
  its position. A name is never built from several property names: one branch declaring two leaves the whole
  union on positions, since picking one of its keys would name the branch after an arbitrary field. These survive
  reordering better than positions. The label names both the branch's type and its variant in the enum
  (`Key(AuthKey)`, `Object(FooObject)`, `Run(StepRun)`): a branch with a title, a `$ref` or a scalar type is
  still named after that (`String(String)`), and only a branch nothing tells apart (every branch declaring the
  same properties) keeps its position (`Variant1(StepVariant1)`). A label equal to another branch's name (an
  object alone in requiring `string` beside a `string` branch) names only the type: the variant keeps its
  position (`String(String)`, `Variant1(RootString)`).
- **A titled branch takes its title over its position.** Under `ModelNameSource::PropertyKeyFirst` an
  unlabelled branch with a title is named after it (`GeoJsonPoint`, variant `Point(GeoJsonPoint)` in
  GeoJSON's `geometry`), as it is under `TitleFirst`; its title also outranks a property only it declares. A
  string value, required property or JSON type still outranks the title under `PropertyKeyFirst`, since it
  comes from the schema's keys (`GeometryGeometries`).
- **A `$defs` key names only that definition's own type.** A pure `$ref`, a `$ref` with annotations beside it,
  and an `allOf` of a `$ref` and annotations are the definition and take its key. A conjunction that adds to the
  definition (`"owner": {"allOf": [{"$ref": "#/$defs/Person"}, {"required": ["id"]}]}`, or a branch of a union
  definition carrying the definition's properties) is another type: it is named by what holds it (`Owner`, or
  the branch label `XB`), not by its first `$ref`, and its own children are qualified by that name.
- **A definition nothing refers to is still named after its key.** Such a conjunction
  (`"B": {"allOf": [{"$ref": "#/$defs/A"}, {"required": ["b"]}]}`) has no holder to name it, so its key is a spare
  proposal, taken only when no other tier has one (`NameTier::SpareDefinition`): referred to by a property `owner` it
  stays `Owner`. Once taken, the key counts as any `$defs` key does, in clashes and as the prefix of its children, but it
  gives way to a definition named after its own key and to a schema's root, titled or not (the spare one becomes
  `Root0`): adding a definition nothing refers to must not rename the type of the document. The
  items of an array definition get the singular of its key the same way (`Tags` → `Tag`,
  `NameTier::SpareItem`), but yield to every key: beside a definition `Tag` they are `TagsTag`. Why spare tiers and
  not the key's own tier: that would rename the type of every such definition that is referred to.
- **A schema's root union takes the root's name without a suffix** (`Root`, the title, or `root_name`:
  `{"title": "Config", "oneOf": [...]}` is `Config`), unless another item wants that name (a `$defs/Root`, a
  property `config`): then it keeps the suffix (`RootOneOf`). Other unions not named by a `$defs` key take
  `AnyOf` or `OneOf` after their name (`PetAnyOf` for a property `pet`), so the union and its branches
  (`PetCat`) stay apart.
- **A `$defs` key outranks names derived from context.** When a branch label, a parent prefix or an `allOf`
  holder gives a name a `$defs` key also has, the key keeps it and the derived name is qualified by its
  parent or numbered (`$defs/StepRun` stays `StepRun`; the `step` branch declaring `run` is `StepRun0`). Only
  when two keys (or a given root name) want one name are they qualified or numbered alike.
- **Array items take the singular of the property key** (`roles` → `Role`, `policies` → `Policy`); a key that
  does not look plural is kept.
- **Names the generated code uses from std or its imports** (`String`, `Vec`, `Option`, `Uuid`, `Serialize`,
  ...) are reserved, so an item titled `String` is renamed rather than shadowing it.
- **Generation alone or in a batch gives the same names** for a schema that shares nothing with the others.

Enum variant names may also be shortened for clippy's `enum_variant_names`: see
[Lint-clean output](#lint-clean-output).

### Self-validating types

With `CodeGenSettings::self_validating` (on by default), generated types enforce their whole schema by delegating
to the library's own validator (the Corvus model, `research/synthesis.md` §17). There is one set of semantics:
exact numbers, `regress` patterns, code-point lengths, every keyword, and the same `ValidationError`s the library
gives. Generating per-type check code (ajv standalone, typify's newtypes) would duplicate the validator and drift
from it.

- **Why on by default.** Generated types sit mostly at a service boundary, where the schema's constraints are the
  contract; on by default gives every user `validate`, `TryFrom` and spec-exact `anyOf` / `oneOf` deserialization
  with no setup. Off is for plain data types (validation happens elsewhere, no run-time dependency on
  `json-schema-rs` is wanted, or a schema the validator cannot compile, such as an invalid `pattern`, should still
  give types): only the Rust shape is checked, and a union takes the first variant whose shape fits. Choosing a
  variant correctly needs every branch evaluated, which is a validator run over the embedded schema, so off
  cannot keep exact union behaviour without being on. Shapes, derives and the round trip are the same either way.
- **Validation target.** Each node records its target: the absolute locations of its conjunction's schema objects,
  minus any an earlier conjunct already reaches (validating that one validates it). The type mask is not part of
  it: the Rust type already rejects other JSON types. A node with no single location (any value, or a property
  both `then` and `else` define) has no target and no methods; its parent's validator covers it.
- **A root that only wraps `allOf` or `$ref` keeps its place in the dynamic scope.** Such a root shapes nothing,
  so it shares the type of the schema it names and validates there. That leaves out the resources evaluation goes
  through on the way, and a `$dynamicRef` / `$recursiveRef` below could resolve elsewhere, accepting what the root
  rejects. So when one of those resources declares an anchor the root's compiled schema uses dynamically, the root
  gets a type of its own that validates at the root (`Builder::scope_keeper`). Every other root stays shared, so
  schemas without dynamic references generate the same code. Only roots need this: any other type read on its own
  has no outer scope, and one read inside a root is judged by the root's validator. For the same reason, when a
  resource of the registry declares such an anchor, no type lists a second target that it already reaches
  through a wrapper. One question per document is enough: where no dynamic reference is below, that second
  check only repeats the first, and looking below each conjunction makes codegen quadratic.
- **Reached means evaluated.** A target counts as reached only through keywords the validator evaluates there:
  not through `allOf` beside a `$ref` whose draft ignores its siblings, or in a dialect without the applicator
  vocabulary. Otherwise a check the first target never makes would be dropped. Conjunctions follow the same
  [evaluated keywords](#codegen-intermediate-representation), so nothing is reached that is not evaluated.
- **Identity.** With the setting on, a schema object with an assertion or applicator the type graph does not
  model (`multipleOf`, `not`, `if`, `patternProperties`, `dependentRequired`, ...; every non-annotation dialect
  keyword in `extensions`) stays in its conjunction instead of being dropped as shapeless, so
  `{"$ref": "#/$defs/Item", "not": ...}` is its own type, not `Item`. Deduplication adds each node's validation
  key to its signature: two types merge only when their targets validate every instance identically, errors
  included, in one document or in two. Codegen compiles every input's targets once, before deduplication, and
  partitions the compiled nodes of all of them into classes (`validator/equivalence.rs`); a target's key is its
  entry nodes' classes. Why each choice:
  - **The compiled form, not the schema text.** It is everything validation reads, so annotations, `$defs`
    placement and spelling do not keep apart what validates the same, and nothing the validator reads is missed.
  - **A partition, not pairwise comparison.** Comparing candidate pairs is quadratic in the types of a wide
    generation; refinement is one pass per nesting level over all nodes, and it handles cycles (two recursive
    types are equal exactly when their unfoldings are).
  - **A `$ref` edge carries its target's URI.** Errors past a `$ref` carry the target's absolute location, so two
    identical `$defs` entries stay apart where `$ref`s reach them, while the two entries as types of their own
    (evaluated from their own frame) merge.
  - **Dynamic scope keeps location identity.** Where the compiled schema tracks the dynamic scope (`$dynamicRef` /
    `$recursiveRef`), evaluation also depends on the resources a node is reached through, so targets are keyed by
    location. Locations under the placeholder base `json-schema:///` mean something only within one registry, so
    they compare equal only between inputs whose registries hold the same documents.
  - **One member's target is embedded.** The merged type validates at its class's lowest id's target, possibly in
    another input's registry (the type then lives in `shared`). A union keeps validating its variants at the
    targets its own walk built, recorded before merging: those are the entries its compiled branches and recorded
    choices refer to.
  - **Checked against the validator, not trusted** (`code_gen/merge_check_tests.rs`). Every merged pair is
    validated at both original targets on every instance (and nested value) of the official test suite and the
    benchmark fixtures, and verdicts and errors must match. The partition itself is checked the same way on every
    compiled node of the suite, since Rust shapes already keep many types apart and would hide a flaw.
  - **Only types that could merge are compiled.** A type whose own content matches no other type with a different
    target merges with nothing new, so its location decides.
  - **Cost.** One extra compilation of the candidates at generation time: small schemas generate somewhat slower,
    large ones faster since there is less to emit. Comparison keys are written by hand into one flat buffer
    (`Debug` text and `Vec` keys in a hash map are much slower). Two string `enum` / `const` branches of a union
    are not combined into one variant, since the combination has no single location.
- **One row per type.** Every struct, enum and union with a target gets `validate(&self)` (serialize, then
  validate) and `TryFrom<serde_json::Value>` (validate, then deserialize) from its row in one
  `json_schema_rs::self_validating_types!` list per static, so all types share one implementation. A file has one
  static per input schema its types validate through (`shared.rs` may have several). Each list sits just above the
  static it indexes, so a row's number and the entry it names are read together and the types above are
  only types; a macro line after each type repeated the macro's and the static's names. Its `try_from` names
  `TypeValidationError`, never `Self::Error`: an enum with a variant `Error` would make `Self::Error` ambiguous.
- **Macros compile for every name codegen gives a type.** A schema may name a type `TryFrom`, `From` or `D`, and
  `macro_rules!` paths resolve where the macro is called, so the macros generated code calls write absolute paths
  (`::core::result::Result`), and `__`-prefixed generics where a type's name is in scope. The two row lists instead alias each type outside a block
  that imports the names the impls use, since `self_validating!` and `constrained_newtype!` write them bare; rustdoc
  shows the type, not the alias. The files themselves write `Option`, `Vec`, `String` and the other
  `RESERVED_NAMES` bare, so a patch that renames a type to one of those may not compile.
- **Root maps and arrays are newtypes.** A nested map or array is checked by the struct or union holding it, but a
  root has no parent, so an alias would accept `maxItems`, `maxProperties` or `patternProperties` violations.
  Every root map or array is a `#[serde(transparent)]` newtype, not only those missing a constraint, so the root's
  shape does not flip when a keyword is added. Other unnamed roots (a scalar, `Value`, an `Option`) stay `pub type`
  aliases: their constraints make them [constrained newtypes](#constrained-newtypes), and otherwise the Rust type
  holds exactly what the schema allows.
- **Unions deserialize by validation.** An `anyOf` / `oneOf` union buffers the value once and returns the first
  variant, in order, whose target the value satisfies and that deserializes. A variant's target is its branch's
  location, not that of the type inside its `Option`: a nullable branch (`anyOf: [X, {"type": "null"}]`) reads as
  `Option<X>`, and X's location rejects the `null` the branch accepts. A *plain* nullable branch is the
  exception: the union lists its variant as `nullable` (`UnionVariants::NULLABLE`), which matches `null` directly
  and validates every other value at X alone, so a valid value skips evaluating the branch's `anyOf` / `oneOf`
  around X. That is exact only for a branch that is nothing but the two (no `$ref` or other assertion beside
  them, a null branch of only `{"type": "null"}`, and for `oneOf` an X that statically rejects `null`: a `type`
  without `null`, or a non-null `const` or `enum`); every other branch keeps its own location. `TryFrom`'s
  recorded choice names the branch, which no variant's entry holds, so the lookup steps to the nullable
  variant whose entry is one of the branch's branches. `anyOf` evaluates lazily; `oneOf`
  evaluates every variant (stopping at a second match) unless read trusted. With no fit, the error holds the
  union's own validation errors. `type`-array unions (and every union with the setting off) use
  `deserialize_untagged!` instead: their variants hold different JSON types, so first match is exact.
- **An in-place loop fails the read, as it fails the branch.** A variant can lead back to its own union at the same
  value (`{"anyOf": [{"anyOf": [{"type": "string"}, {"$ref": "#"}]}, {"type": "integer"}]}`), and its target
  accepts the value through the validator's [loop guard](#recursion-and-in-place-loops), so reading it would
  recurse forever. A union that starts reading a value it is already reading fails, and the union outside it
  tries its next variant: `1` reads as the `integer` variant. The unions being read are a thread-local stack;
  a union's value is its address (through `ValueRef`, which a buffered union's variants read its buffer with too,
  the buffer standing for the value it was given), and only the unions reading the same value are checked.
  Only unions the `in_place_loops` pass marks pay for this: their `deserialize_validated!` ends in `in_place_loop` and
  reads through `deserialize_union_in_place`; every other union reads as before, with no stack. That is enough,
  since a union reached in place between two members of a loop is itself a member, and an unmarked union outside
  the loop is never on the stack: the first marked union under it starts the stack, buffering the value when it
  was given no address.
  Rejected: depth-counting re-entries to mirror the validator's path, which reads the same JSON as a deeper
  nesting of the same variants, and picks a variant the validator never chose; guarding every union, which costs
  union-heavy fixtures with no loop (k8s-deployment deserialize +13%).
- **A union that answers itself is validated as a whole.** The last variant of an
  [answered union](#unions-that-lead-back-to-each-other) is the conjunction without the union, so its target is the
  union's own, which `deserialize_union` sees as the last variant's type being the union's. The value is validated
  against it once (not when trusted), each other variant asks only whether its branch holds too, and the last one
  reads whatever the others do not take.
- **A union reads every value its schema accepts.** Each variant is asked alone, starting inside the loop, and there a
  `oneOf` can give another verdict than from the union: its [loop guard](#recursion-and-in-place-loops) cuts at a
  different schema. With `D0: oneOf [D3, D2]`, `D1: {p1, anyOf: [D0, D3]}`,
  `D2: {p2 required, anyOf: [Leaf, D1]}` and
  `D3: {p3 required, oneOf: [oneOf [D1, Leaf], D2, oneOf [D2, Leaf]]}`, the value
  `{"leaf": 1, "p2": "s", "p3": "s"}` is a valid `D1`, but two variants of a `oneOf` inside it match. So the variants
  only choose how the value is read: when they disagree with the union's own schema, or the value was already
  accepted as part of its parent, the first variant that matches and reads is taken, else the first that reads. The
  validator's verdict is the only one that refuses a value, unless no variant can hold it because its type was
  [inferred](#type): the error then says so and gives the first matching variant's own error, since the schema has
  nothing to report.
- **On a loop, a target starts where the value enters.** On an in-place loop the
  [loop guard](#recursion-and-in-place-loops) cuts at a schema that depends on where evaluation starts, so starting
  elsewhere can reject a valid value. A type that is one definition's conjunction validates at that definition: `Cat`,
  an `allOf` of `Pet` whose `oneOf` names `Cat`, starts at `Cat`; started at `Pet`, `Cat` would count as one more
  matching branch. A field read by plain `Deserialize` can still differ from the whole document's verdict there: a
  union that names itself (`oneOf: [itself, true]`) counts itself once more when evaluation starts at it. `TryFrom`
  has the validator's verdict.
- **A plain read of a type inside another resource refuses only what every known outer scope refuses.**
  `serde_json::from_str` of a struct reads its fields on their own, where a `$dynamicRef` below a union or a constrained
  newtype [resolves](#dynamic-references) without the resources around the struct. So when a union or a newtype refuses
  a value, it is asked again in each dynamic scope its type can be read in below another generated type, and read when
  one accepts it, by the union choices made there. Refusing a valid value is worse than leaving an invalid one to
  `TryFrom`, which validates in the full scope; a check that no scope lifts (a `minimum` beside the reference) still
  holds. Those scopes are a walk over the static references from every type (`validator/outer_scope.rs`), done once,
  when a type first refuses a value. A schema without dynamic references skips all of this. Two limits:
  - **Only types of one set of validators know of each other.** When several inputs share a type (separate files or
    macro inputs), the shared module has validators of its own, which hold the types of that module alone. A scope that
    only a type outside it gives is not asked, so a plain read can refuse a value inside such a type that its `TryFrom`
    accepts. `TryFrom` is not affected: it validates in the full scope.
  - **At most 32 scopes are asked.** A schema can give one type exponentially many. Past the limit only the checks that
    no scope can change are made: a `minLength` beside the reference still holds, while the reference itself,
    `unevaluatedProperties`, `unevaluatedItems` and an `if`, `not`, `contains` or `propertyNames` over a reference
    count as satisfied, and a `oneOf` asks for one matching branch.
- **A type can be narrower than what an outer resource makes of its schema.** Codegen types a branch by the keywords
  beside its `$dynamicRef`, so the variant the document's scope chose may not hold the value. Such a value, already
  accepted, is read a second time without the recorded choices, as any variant that holds it, since the validator's
  verdict decides what is refused. Every union below tries its variants then, so what a union found for a value is
  kept until that read ends; without it, the time would double with each level of nesting. It is kept by the value's
  content, as the variants read copies that share no address. Only this read pays for it.
- **Plain `Deserialize` of structs and enums does not validate**, so it costs what a plain read costs; `TryFrom`
  is the validating constructor.
- **Error messages.** A generated type's errors give a location only within the value: a newtype, or a union
  read as a field, does not know where it sits, so "root" would name the wrong value (`TryFrom<Value>` on the
  whole document gives real pointers). A value enum's `Deserialize` fails with the validator's wording
  (`value 4 not in enum (allowed: 1, 2, 3)`), never the type's name, which means nothing to the JSON's author.
- **`Validated<T>` for frameworks.** `axum::Json`, `actix_web::web::Json` and `reqwest`'s `json` deserialize
  through `Deserialize`, where `TryFrom` is out of reach. `Validated<T>` reads a `Value` and calls `T::try_from`,
  costing exactly those two calls. Why a wrapper and not a validating `Deserialize`: a type's `Deserialize` also
  reads it as a field, a `$defs` type or a union variant, where validating again would evaluate each subtree once
  per nesting level and make every plain read pay for buffering. A "root types only" setting cannot work, since
  any type may be another's field. The wrapper is chosen at the boundary and generates nothing.

#### Each value validated once per entry point

Deserialization right after its value passed validation is *trusted*: `TryFrom<Value>` deserializes in a trusted
scope after validating the whole instance, and a union reads its chosen variant in one after the value satisfied
the variant's target. There a constrained newtype skips its check and a `oneOf` takes the first matching variant.
Both are sound because a child type is never narrower than a valid parent allows (see
[Codegen intermediate representation](#codegen-intermediate-representation)), so a valid parent implies every
newtype below it is valid and exactly one `oneOf` variant matches. The scope is a thread-local depth, left on
drop (so also on panic) and entered only around those reads, so a plain `serde_json::from_str` still checks
every newtype and union it reads (below a dynamic reference, against
[every outer scope](#self-validating-types)) and `TryFrom` still gives exactly the validator's errors.

**Union choices are recorded, not recomputed.** `TryFrom`'s validation records the branch each union chose for
each value, keyed by the value's and the union's address, and the instance is read through `ValueRef`, a
deserializer over the borrowed `Value` that keeps those addresses. A union's `Deserialize` signals through
`deserialize_newtype_struct` with a private name: `ValueRef` notes the address, any other deserializer just visits
the newtype, so plain reads keep the buffered path. With a recorded choice the union reads that variant directly,
evaluating nothing; recomputing would evaluate the chosen subtree again at every nesting level. Guards:

- **Objects and arrays only.** Scalar unions are decided by JSON type, and their variant order (integers before
  numbers) is not their branch order.
- **In the dynamic scope of the entry point.** With `$dynamicRef` / `$recursiveRef`, a union below another resource can
  decide otherwise there than on its own. The recorded choice is the one made inside the value being read, which is
  the one that counts.
- **Any recorded choice is true.** It is the union's own verdict at that value wherever it was evaluated (inside a
  failing branch, `not`, `if`).
- **A union that chose differently at the same value records nothing.** An
  [in-place loop](#recursion-and-in-place-loops) evaluates a union again inside itself at the same value, and the
  guard that cuts the loop makes the inner verdict depend on the depth, which the key cannot tell. Reading either
  choice back can lead into the loop, so that union takes the buffered path. So does one reached at the same value
  through two dynamic scopes.
- **Branch to variant by node.** A branch's compiled node (or a `$ref`-only branch's target) must be in exactly
  one variant's entries; otherwise the union takes the buffered path.
- **Only schemas with unions record**; others validate and move the instance.
- **A sorted list, not a hash map.** A `HashMap` paid its hasher's setup on every `TryFrom` and more memory per
  entry; choices are pushed, sorted once and binary-searched.
- **Borrowing copies each string** (moving is free), small next to the evaluation saved. An instance with no
  recorded choice is still moved.
- **A recorded variant that cannot hold the value gives way to the next one.** The first branch that accepts a
  value may be one whose type is narrower than its schema (`{"required": ["a"]}` accepts an array and is a
  struct), so an `anyOf` then reads the next variant that matches in the dynamic scope the choice was made in, kept
  beside it. Only a mismatch at the value itself counts, noted by the borrowing deserializer when a type refuses the
  value before it reads any of it: trying the next variant after an error further down would read a deep value once
  per variant at every level.

#### Changing what a generated type reads

`CodeGenSettings::coerce_types`, `remove_additional` and `apply_defaults` (macro arguments of the same
names; `--cgs-coerce-types`, `--cgs-remove-additional`, `--cgs-apply-defaults`) make generated types change
a value before they validate it, by the rules of
[`validate_mut`](#changing-the-instance-validate_mut). All are off by default, and then the output is what
it is without them. On, the static ends in `.changing(..)`, and `newtypes_from_json!` gives the constrained
newtypes the `TryFrom<serde_json::Value>` that every other validated type has:

```rust
// coerce_types = Scalars
static TYPE_VALIDATORS: json_schema_rs::TypeValidators<'static> = json_schema_rs::TypeValidators::new(..)
.changing(Some(json_schema_rs::CoerceTypes::Scalars), None, false);
```

- **Only `TryFrom<serde_json::Value>` and `Validated<T>` change a value**, for structs, enums, unions and
  newtypes. A plain `Deserialize` never does: it checks exactly what it checks without the settings. A type's
  `Deserialize` runs wherever the type is a field, a `$defs` type or a variant, and does not know what holds it.
  Changing there would break the rules of `validate_mut`: a newtype in a branch of an `anyOf` would coerce `"5"`,
  where nothing inside a branch may change; `""` for an optional `["integer", "null"]` property would meet the
  newtype, which cannot hold the `null` it becomes. It would also buffer every newtype as a `Value`, which loses
  line and column in errors and needs a self-describing format.
- **Once, by the whole schema of the type being read.** The types inside read their values
  [trusted](#each-value-validated-once-per-entry-point) and as they are. Changing again per level would coerce
  and fill inserted defaults, which `validate_mut` leaves whole.
- **`validate_mut`'s own walk.** The static's compiled schema changes the value at the entry of the type, then
  validates it, then reads it. A root type that validates as its own schema gives `validate_mut`'s verdict, value
  and errors. A root that only wraps `allOf` or `$ref` validates as the schemas it names, with these settings off
  too, so it can report one error twice, or with a keyword location that starts at the named schema. (One that
  redirects a dynamic reference below validates as its own schema, see
  [Self-validating types](#self-validating-types).) Checked by
  `code_gen/mutation_check_tests.rs` over the official test suite and the benchmark fixtures, and on compiled
  types by `json_schema_rs_macro/tests/macro_changing_values.rs`.
- **An alias gets no changes.** A nullable root (`pub type Root = Option<RootInner>;`) and a root that is a plain
  scalar or `Value` (`pub type Root = String;`) have no `TryFrom` of their own to change a value in. The inner type
  of a nullable root has one when it is a generated type, as `RootInner` is; `Option<Vec<i64>>` has none.
- **Unions change as a whole, before a variant is chosen**, by the schema holding the `anyOf` / `oneOf`.
  Nothing inside a branch changes a value, as in `validate_mut`. A one-entry `anyOf` / `oneOf` flattened
  into its type (`flatten_single_entry_combinators`) therefore keeps the schema around it as target.
- **`validate(&self)`, builders and `TryFrom` a newtype's inner type only validate.** They have a value to
  judge, not one to read, and a Rust `u8` already has a type the schema takes.
- **`schema_defaults` is separate.** `Default` is the schema's `default` as written; `<field>_or_default()` still
  covers a value read without `apply_defaults`.
- **Typed formats** change and validate as JSON strings, then parse. **`additionalProperties: false`**:
  removed members never reach serde's `deny_unknown_fields`. **`readOnly` / `writeOnly`** play no part.
- **What the Rust type cannot hold is a read error** (`TypeValidationError::Json`), as for the same value
  written without coercion: `"99999999999999999999"` becomes an integer past `i64`. So is the `null` that
  `""` becomes under `["integer", "null"]` when the property's newtype is read alone: the `Option` is its
  field's.
- **Two types whose nested `default`s differ stay apart** under `apply_defaults`, and the embedded documents
  keep the `default`s of the positions validation reads; otherwise both ignore them.
- **Without `self_validating` the settings are an error** (`JSRS03045`), also with constrained newtypes on:
  only the newtypes could act, and the rest would be silently unchanged.
- Rejected: a second, changing validator beside the static (it would compile every schema twice), and
  changing in `Deserialize`, of every type or of the newtypes and unions alone (above).

#### Embedded runtime

- **One static per input registry.** Each buffer holds one `static TYPE_VALIDATORS` per input registry its types use
  (numbered when a shared buffer needs several): the documents as JSON text with their URIs and one entry (URI list)
  per type. Entry URIs under the root resource are written as fragments alone (`#/$defs/Item`), so the root's URI
  does not repeat per type: entries resolve in the root document, where `#…` names the same schema as the full URI
  (a plain-name fragment resolves in the root resource either way). Nothing runs until first use; then the documents
  are parsed once and every entry compiles into one shared `CompiledSchema`.
- **Errors match validating that subschema as a root**, so a root type gives exactly `CompiledSchema::validate`'s
  errors. Entries evaluate from the same root frame as `validate`, keeping the evaluator's hot path unchanged (a
  frame variant giving entries absolute locations slowed the deepest fixtures).
- **Schema problems surface at generation time.** Codegen compiles each static's entries with a `TypeValidators`
  over the documents as read, once, before embedding them, so a schema the validator cannot compile is
  `CodeGenError::SelfValidation` and the generated code never meets one; at run time a schema problem is an error,
  never a panic.
- **Why the documents are embedded.** Generated code runs where the schema files are not (a service that vendored
  the module), and a type's validation can depend on any part of its documents: `$ref`s, `$id` / `$anchor`
  targets, `$dynamicRef` scopes, keywords the Rust type does not show.
- **Machine-independent output.** Generated code is vendored and diffed, so it must be byte-identical on every
  machine and from every directory. Documents read from files are embedded under their path relative to the
  deepest directory holding every `file:` document of the generation (`/home/ada/api/schemas/pet.json` becomes
  `file:///pet.json`), and every entry URI moves with it; relative references still resolve since all move by the
  same prefix. `https:` and `$id` URIs are the schema's own and stay. A registry where some `$id` or `$ref`, as
  written, would resolve elsewhere after the move (an absolute `file:` URI or path, a `..` past the common
  directory) keeps its URIs as read; the registry checks every one against the moved URIs (`Registry::moves_with`).
- **Pruning.** Each static embeds only what its types' validation reads (`code_gen/embedded_prune.rs`): at every
  position a compiled node came from, every keyword its dialect defines and may assert stays; annotations (except
  `default` under `apply_defaults`), keywords the dialect does not define (another draft's too) and unreached `$defs`
  go; where the draft ignores what is beside a `$ref`, only the `$ref` and anchors stay (and draft 3's boolean
  `required`, which the schema holding the property reads); a subschema no node came from (a `then` without an `if`)
  becomes `{}`; on the path from a document's root only `$schema` and `$vocabulary` stay (they decide dialects), and
  `$id` / `id` where the registry found it opening a resource or naming a custom metaschema (it decides scopes).
  Members are removed, never renumbered (an array element off the path becomes `{}`), so every JSON Pointer, and every
  error location, is unchanged. A type that needs one field of a large schema embeds that field's schema, not the
  document. When a `$ref` leads into an `enum`, a `const` or an inserted `default`, all documents stay whole: the
  value cannot be cut, and the registry resolves every reference in it. They stay whole too when two of them declare
  one `$id`: which copy a `$ref` reaches depends on the document around it.
- **Pruning keeps validation, by construction.** Each entry compiles once, from the documents as read; that compile
  reports the positions its nodes came from and how it read each (its dialect, and whether a `$ref` hid the rest),
  and the pruner keeps what a node there can read and nothing it cannot. One rule decides what validation reads, so
  no `$ref` can stay whose target went: the registry resolves every `$ref` it finds, also under keywords validation
  ignores. What the pruner drops changes no compiled node: annotations and unknown keywords assert nothing, an
  unreached `$defs` entry compiles to nothing, and an `$id` off the compiled positions opens no resource the
  registry did not find (the draft-7 case: an `$id` beside a `$ref` is ignored, so it goes with the `$ref` rather
  than start counting). A dropped `$ref` cannot hide a document either: the static reaches every embedded document
  by its URI, so the `$id`s in it stay known (an entry may name one). An `$id` below an unknown keyword is known only
  once a `$ref` leads there, so an entry in such a resource is a JSON Pointer from the document's root. Rebasing and
  fragment entries keep every resolution by the checks above. Equivalence is tested, not re-proven per generation: the
  suite-wide tests (`code_gen/embedding_check_tests.rs`) embed every target of every JSON-Schema-Test-Suite schema and
  benchmark fixture, together and alone (up to 16 per input), and so for schemas that hold every schema keyword where
  its dialect ignores or lacks it and for draft 3's forms below an unknown keyword, and require the same compiled form
  (`CompiledSchema::same_validation`) and the same result on every instance, errors included; the root type must also
  reject what the validator of the schema itself does, for the same reasons. Codegen does not compile the pruned text
  again: that compile would be about a fifth of generation on the largest fixture.

Competitors: Corvus generates types backed by its evaluator and chooses union branches by evaluation, stopping at
the second `oneOf` match (the model followed here); wol-soft checks `oneOf` exclusivity at run time in generated
PHP; typify generates constrained newtypes for some scalars and assumes `oneOf` branches are exclusive; schemafy
and quicktype take the first match or merge branches; datamodel-code-generator relies on pydantic validators.

### Constrained newtypes

With `CodeGenSettings::constrained_newtypes` (on by default), a scalar whose schema asserts more than its Rust type
holds is a newtype with a private field (`pub struct Name(String);`), so every value it holds was validated. The
check runs on construction and on deserialization, field by field, so an invalid value is a serde error at that
field.

- **When a scalar is a newtype.** When the validator would reject a value the Rust type holds: a string with a
  length bound or `pattern`, or a `format` / content keyword its dialect asserts (a typed format too, since its
  parser is looser than the format; see [format](#format)); an integer bounded narrower than its Rust type
  (`0..=255` stays `u8`); a number with any bound; any scalar with an assertion the type graph does not model (the
  same rule as *Identity*). A scalar without a validation target stays plain, checked by its parent. `enum` /
  `const` are enums, never newtypes.
- **Checks are the validator's.** `TryFrom` and `Deserialize` run the same embedded runtime as self-validating
  types (one entry per newtype; pruned, machine-independent), so lengths count code points, patterns are
  `regress`, bounds and `multipleOf` are exact, every keyword applies, and errors are the library's. Hand-written
  checks (typify, go-jsonschema) duplicate the validator and drift: typify enforces no number constraints;
  go-jsonschema's float `multipleOf` uses an epsilon and its regexes are RE2. The value is moved into the instance
  and out again, so a string is never copied. A non-finite float is not a JSON number and is rejected. A newtype
  over a typed format validates the string before parsing it.
- **API: typify's shape, plus what it lacks.** Accessors, `TryFrom`, `FromStr`, `Deref`, `Display` and
  conversions out; strings, integers, booleans and UUIDs are `Eq` / `Hash` / `Ord` so they can be set items. No
  unchecked constructor. The impls come from a row of a `json_schema_rs::constrained_newtypes!` list, so
  every newtype shares one implementation and output stays small on schemas with many constrained scalars. Its
  `Deserialize` reads the raw value, then checks it with its `Newtype::check` (not generic over the input format); a
  struct field reads the same way (see [Struct `Deserialize`](#struct-deserialize)).
- **Named and merged like structs.** A newtype is a named item (a `$defs` key, a property key or title, a root's
  title or `Root`; no alias). Newtypes need validation targets, so the graph records them when either setting is
  on; with self-validating types off, only newtype nodes keep theirs, so struct and union identity and output are
  unaffected. Two newtypes merge only when they validate against the same locations.
- **Fields.** A newtype field carries no constraint attributes (the newtype has them). `<field>_or_default()`
  returns the plain scalar: `default` is an annotation that need not satisfy the constraints, so it is never made
  into a newtype value.
- **Round trip.** The newtype's container `#[json_schema(...)]` holds the keywords it can express (title, `$id`,
  length, pattern, bounds, a single `multipleOf`); reverse codegen gives the inner type's schema with them as a
  `$defs` entry. Keywords the attributes cannot express (`not`, `format`) do not come back, as for struct fields.
- **With self-validating types** both share one static, and a struct's `TryFrom<Value>` deserializes trusted, so
  its newtype fields are not checked twice (see
  [Each value validated once per entry point](#each-value-validated-once-per-entry-point)).
- **Why on by default.** A type that cannot hold an invalid value is the stronger guarantee, and the strongest
  generators validate scalars at parse by default (pydantic via datamodel-code-generator, go-jsonschema; typify for
  strings, with no setting). Without newtypes even a self-validating struct's plain `Deserialize` accepts `""` for
  a `minLength: 1` field. The costs: building a struct by hand is fallible (`Name::try_from("Ada")?`), each newtype
  adds a type and a validator entry (generation is slower on schemas with many constrained scalars), and
  deserializing stops at the first invalid field, where `TryFrom<Value>` reports every error. Off, such scalars
  are plain and checked only by a self-validating parent.

### Lint-clean output

Generated code, docs included, has no findings under the strictest lint set a consumer can reasonably enable:
rustc's defaults with `unused` denied and `unsafe_code` forbidden; clippy's `all` and `pedantic` groups with
the default configuration (`nursery` holds unfinished lints; `cargo` checks package metadata, not code); the
common restriction lints (`unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `string_slice`,
`unreachable`, `unimplemented`, `todo`, `exit`); `allow_attributes` and `unfulfilled_lint_expectations`
forbidden; rustdoc with `-D warnings`. Generated code is a module of the consumer's crate, so a consumer with
these lints includes it as is. The generated-code workspace test enforces it for every scenario (see
[Testing](#testing)).

- **No lint attributes in the output.** An `#[expect]` is unfulfilled for consumers who do not run the lint, and an
  `#[allow]` would hide findings the shapes should not have; a consumer forbidding `allow_attributes` could not
  build it anyway. Findings are fixed in the emitter.
- **Checked as private code.** The gate lints with `avoid-breaking-exported-api = false`, as clippy treats a binary
  crate or private module, where generated code usually sits, so lints clippy skips on exported API
  (`option_option`, `wrong_self_convention`, ...) are checked too.
- **One lint is allowed: `struct_field_names`** (`street_address` in `Address`). Field names are the schema's
  property keys; renaming them to please a naming lint would hide the key a field reads.
- **Emitter rules this forces**, for example: an import is written only where the file uses it, and `validate()`
  documents its errors under `# Errors`.
- **The macro crate's derives are imported once per file** (`use json_schema_rs_macro::{Deserialize, ToJsonSchema};`,
  through the set macro crate path) and named bare in every derive, which shortens every derive line. The
  bare `Deserialize` always means that derive: code that needs serde's trait or derive (a value enum's hand-written
  impl, a root newtype) writes `serde::Deserialize`. Codegen names no item `Deserialize` itself
  (`RESERVED_NAMES`), but a patch may rename one to it; that compiles, since the import brings in only a macro and
  a type may share a macro's name. A buffer that defines an item named `ToJsonSchema` keeps that derive's full path,
  since the import would clash with it; renaming the item instead would change a public type's name for a size gain.
- **What else was weighed for size and left as is.** Shares are of each benchmark schema's generated bytes.
  - **`skip_serializing_if = "Option::is_none"`** on every optional field (2 to 10% on nine of thirteen schemas,
    most on `wide-object`): serde has no container-level form, and a shorter one (`serde_with`, or a derive of our
    own) is a new dependency or a second serializer to keep in step with serde.
  - **Descriptions written twice**, as `///` docs and in `#[json_schema(description = "...")]` where the docs do not
    hold the exact text (22.6% on `k8s-deployment`, 11.2% on `package-json`, under 1% elsewhere): the attribute is
    what reverse codegen reads back, so dropping it changes the derived schema. A shorter form needs a new
    public derive attribute. An attribute macro that writes the doc comments from `description = "..."` was turned
    down ([#883](https://github.com/goddtriffin/json-schema-rs/issues/883)): it only saves source size, and adds a
    macro step and a public feature.
  - **Sharing the embedded schema between files:** each file's validators compile on their own; sharing is a
    redesign of the runtime's documents. Within a file it is already pruned to what the types reach.
  - **Entry URIs** repeat no base URI: they are written as fragments of the first document.
  - **Structurally identical types** are already merged where the settings allow it (`DedupeMode`);
    derives a type may not need are public API. Merging or dropping more changes the generated types.
  - **`deserialize_with` paths of integers** (at most 1.7%, `prettierrc`) and the **static's fixed text** (about 400
    bytes a file, whatever the schema): too little to add a name the reader must look up.

#### Enum variant names

Clippy's `enum_variant_names` (style; enums of three or more variants) reports variants that all start or all end
with the same camel-case word (`OptOne`, `OptTwo`, `OptThree`), and a variant that starts or ends with its enum's
name (`KindFoo` in `Kind`). It fires on `pub` enums under the gate's configuration. The output may carry no lint
attribute, so the emitter changes the names of every generated enum (string enums, value enums, unions) in one
pass after collision resolution (`code_gen/variant_names.rs`):

- **Shared words are dropped.** Every leading, else trailing, word all variants share is cut, keeping at least one
  word per variant (`OptOne`, `OptOneTwo` → `One`, `OneTwo`). Words split as clippy splits them: at every capital
  for a name ending in a lowercase letter (`HTTPOne` is `H`, `T`, `T`, `P`, `One`). Clippy reads a name not
  ending in a lowercase letter (`Opt1`, `OptA`) as one word, so one such variant means nothing is reported and the
  enum is left alone (numeric value enums keep `N1`, `NMinus3`).
- **The enum's name is dropped from a variant** that starts or ends with it (`ShapeCircle` in `Shape` →
  `Circle`). A variant that is only the enum's name becomes `Value` (else `Member`, `Case`).
- **Cuts stay valid and unique.** A cut leaving a leading digit or `Self` takes a prefix (`E`, or `V`, `X`, `Z`
  when `E` would start with the enum's name); names that become equal take the numeric suffix. Cuts repeat until
  clippy would report nothing, with a bounded loop that falls back to `Variant{i}`.
- **The schema's values never change.** A string enum's variant carries `#[serde(rename = "...")]` with the exact
  value; a value enum carries its literal in `#[json_schema(value = ...)]`; a union is untagged, so variant names
  are free.
- **Rejected:** a lint attribute on the enum (forbidden, and an `#[expect]` is unfulfilled for consumers who do not
  run the lint); keeping the schema's names (needs the attribute); a per-enum opt-out setting (the cut is lossless,
  so there is nothing to choose).

## Schema generation (reverse codegen)

`#[derive(ToJsonSchema)]` (crate `json_schema_rs_macro`) and the `ToJsonSchema` trait build a JSON Schema
from Rust types. Forward codegen puts the derive on every type it emits, so a generated type can give its
schema back without a stored constant. The model is schemars' (a generator that owns the definitions), but
the library never depends on schemars ([Architecture](#crates)); comparisons for users are in
[COMPARE.md](COMPARE.md#schemars).

### Generator model

- **Two trait methods.** `json_schema()` returns a standalone root schema (or every error, one per
  problem); `json_schema_with(generator)` returns the schema as a subschema of the document being built. The
  default `json_schema_with` inlines `json_schema()` through `SchemaGenerator::inline_subschema`, so a
  hand-written impl needs only `json_schema`.
- **Recursion through a hand-written `json_schema` is an error.** `json_schema()` takes no generator, so a
  type that holds itself through one starts over without end. A thread-local holds the `json_schema` functions
  being called through the library, and meeting one again is `RecursiveJsonSchema`. Function pointers tell
  them apart, since two types can share a `type_name`. Making the recursion a `$ref` instead was rejected:
  only a generator knows which document a `$ref` resolves in, so a schema that the impl caches, or one whose
  type shares its name, would silently be wrong. An impl that passes the generator on gets the `$ref`.
- **Named types and cycles.** Every derived struct and enum is a named type: `named_subschema` returns a
  `$ref` and builds the body the first time its identity is seen. An identity already in the generator's
  **pending set** returns its `$ref` unbuilt, so a cycle of any length terminates and each body is built at
  most once per generator. Descent is bounded by the distinct named types plus source-level container
  nesting; hoisting, ref rewriting and serialization use explicit stacks.
- **The type decides whether it is named**, not the field's tokens: `uuid::Uuid` (a library impl with the
  default `json_schema_with`) inlines as `{"type":"string","format":"uuid"}`, while a user `struct Uuid` gets
  a definition. No name heuristic.
- **`$schema` only on the root.** The generator adds it when it finishes any root (so a `Vec<T>` root or a
  hand-written root has it too), never in a definition: 2020-12 core §8.1.1 forbids it in a subschema that is
  not a resource root. When a nested type refers back to a non-resource root, the root body is also placed in
  `$defs` so the `$ref` resolves.
- **Field overrides never force inlining.** A field's schema is `<FieldType>::json_schema_with` with the
  field attributes on top, so an override on a named type sits beside its `$ref`
  (`{"$ref": "#/$defs/Address", "deprecated": true}`), and on a `Vec<Node>` it lands on the array schema.
  `$ref` siblings are valid from 2019-09; earlier targets get the wrap described under
  [Target dialect](#target-dialect-and-document-layout).

### Definitions: identity and naming

Spec: [2020-12 core §8.2.4](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.4), [RFC 6901](https://www.rfc-editor.org/rfc/rfc6901)

- **Keyed by identity, never by name.** A named type's identity is `ToJsonSchema::schema_id()`; the derive
  returns `concat!(module_path!(), "::", "Name")`, expanded where the type is defined, so `a::Config` and
  `b::Config` are two entries. A type with a type or const parameter returns `std::any::type_name::<Self>()`
  instead, so each instantiation is an entry of its own (`Page<u8>` and `Page<String>`); see *Generic
  types*. A proc macro sees only the path written at the field, which cannot tell whether `Config` and
  `crate::a::Config` are one type (schemars uses the same `schema_id` approach). The default `schema_id`
  (`std::any::type_name`) serves hand-written impls.
- **Names are assigned in one pass after generation**, because `$ref` strings are emitted while bodies are
  still being built and the full set of identities is known only at the end. `named_subschema` returns a
  provisional `#/$defs/#<index>` (a second `#` is not a valid URI character, so no hand-written `$ref` can
  match it), and `into_root_schema` rewrites them all.
- **A raw identifier is named without its `r#`**, which only Rust syntax needs: `struct r#type` is
  `$defs/type`, as a field `r#type` is the property `type` and as `type_name` prints it in a generic's
  arguments. The identity keeps the `r#` that `module_path!()` keeps; it only orders entries.
- **`#[json_schema(rename = "T")]` replaces the Rust name** in `$defs`. The identity stays, so two types
  with one name still get two entries. A generic type keeps its arguments: `rename = "Paged"` on `Page<T>`
  gives `Paged_for_User`, since a name without them would give every instantiation the same one. A `from` or
  `try_from` type has no definition to name, so there it is an error.
- **`#[json_schema(inline)]` writes one type in place at each use**, as `inline_subschemas` does for every
  type, with the same limits: a recursive type keeps its definition. With `id` it is an error, since a
  resource is always referred to by its URI.
- **Collision rule.** A name used once stays bare; when several entries share it, **every** one is suffixed
  (`Config0`, `Config1`) in identity order, skipping a suffixed name already taken. Nothing is first-wins and
  no schema is dropped.
- **Hoisting hand-written definitions.** `inline_subschema` takes `$defs` and draft 4-7 `definitions` out of a
  standalone schema at every depth and rewrites its pointer refs (including refs into a definition, such as
  `#/definitions/Inner/properties/x`), so a hand-written draft-07 schema does not dangle once it is a
  subschema. Both containers hoist alike: the keyword is the container, a property named `definitions` is
  not. A bare `#/$defs/Inner` with no top-level `Inner` resolves to a nested `Inner` only when exactly one
  exists. Before naming, a hoisted entry whose name and body equal another's merges into it, repeated until
  nothing merges; conflicting ones are both kept and suffixed. Inlining an equal standalone again reuses its
  entries, so a recursive hand-written schema used twice is defined once. Neither step scans every entry:
  a ref finds its entry by looking up each prefix of its pointer. Merging files each body under its shape
  (the body without the indices its refs name, which no merge changes) and the entries its refs name, so an
  entry meets only equal bodies; a merge refiles only the bodies that refer to the merged entry, and the
  refs are rewritten once at the end. The result is that of merging the earliest mergeable entry first: a
  heap holds every entry that can merge, since an entry can only become mergeable when its body changes or a
  body joins its class, and then it is the body itself or one of the two earliest entries of that class.
- **A ref into the standalone body itself** (`#`, `#/properties/a`, `#/items`, a pointer into a container that
  is not hoisted) has nowhere to point once the body is inlined: the body may be written at several fields,
  merged into another schema by `flatten`, or moved by the caller. So such a body becomes a definition
  (preferred key `Inlined`), those refs are rewritten into it, and the subschema returned is a `$ref` to it.
  A body with no such ref is written in place. Rejected: rewriting refs to the place the body is written
  (unknown while building, and not one place when reused or merged); writing the body both in place and as a
  definition (declares its anchors and nested resources twice). The generator's own self-ref inside a
  resource stays provisional (`#/$id/#self`) until the end, so it is never mistaken for one. Detection costs
  no extra walk: the definition's index is reserved before the rewrite and used only if it meets such a ref.
- **A hand-written root that already holds an entry under a wanted name** (its `$defs`, its `definitions`,
  or the object at a custom `definitions_path`): those names are reserved. A generated definition whose
  final body equals the entry *is* that entry (not written again, refs go to it); any other is suffixed. The
  hand-written entry is never renamed and no `$ref` in the root changes. Which definitions merge is the
  **greatest fixpoint**: all are assumed merged, bodies compared under that assumption, mismatches dropped
  until stable, so a self- or mutually recursive definition equal to its hand-written twin merges (compared
  under the round's own names it never would, since the generated body names itself `Node0`). Under a custom
  path on a converted target the names are reserved but never merged into, since the converter enters a root
  extension only where a ref walks into it, so a merge would make conversion depend on which refs exist. A
  definition that is not merged but resolves to the same `$id` as a hand-written entry (also one in `$defs` or
  `definitions` when the definitions go elsewhere) is `DuplicateResourceId`; each `$id` is resolved once and
  matched by its URI, never pairwise.
- **Draft 4-7 targets keep definitions in `$defs` in the model.** The 2020-12 model places them in `$defs`
  and writes `#/$defs/..`; the converter moves them to `definitions` and rewrites the refs. A ref may name a
  definition in either container (`#/definitions/N` is the draft-07 habit), so the model rewrites each ref
  to the container that holds `N`, matched on the decoded token and decided against final names (a final
  name never equals a hand-written entry's). A name in both hand-written containers is left alone (conversion
  reports it). The merge comparison reads both sides in this normalized form. Rejected: keeping
  `#/definitions/..` in the model (refs from hand-written `$defs` entries dangle, and never equal the
  hand-written form); rewriting the user's `#/$defs/G` to `#/definitions/G` (changes what the user wrote and
  needs a `definitions` field in the model). A custom `definitions_path` is the same in model and document,
  so only the hand-written part applies there. Placement never replaces an entry silently.
- **Every ref is a URI reference.** Path and name are written as a JSON Pointer (`~0`, `~1`), then every
  character RFC 3986 §3.5 disallows in a fragment, `%` included, is percent-encoded as UTF-8 (`A B` is
  `#/$defs/A%20B`, `é` is `#/$defs/%C3%A9`). Non-ASCII is encoded rather than kept as an IRI character
  because `$ref` is a `uri-reference` in every metaschema. Every reader (inlining, the model alias, the
  conversion) decodes as the registry does (RFC 6901 §6: percent-decode, split, unescape), so
  `#/%24defs/A B` and `#/$defs/A%20B` both name `A B`. A ref whose container alone changes keeps its tail
  as written.

### Schema resources

Spec: [2020-12 core §8.2.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.1), [§9.2.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-9.2.1), [Appendix B.1](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#appendix-B.1)

A type with `#[json_schema(id = "...")]` is its own schema resource. Inside it, a fragment `$ref` resolves
against its `$id`, so the generator bundles per Appendix B.1: an embedded resource behaves exactly as it would
as a separate document.

- **Own scope.** A resource's body is built in a child scope with its own definitions, pending set and
  inline cache, and is finalized before it leaves, so its named types land in its own `$defs`. A non-`$id`
  type used inside and outside is defined once per scope. Descent stays bounded: each `$id` type is built once
  per generator and each named type once per scope. A resource already being built higher up gets a
  provisional ref, so cycles across resources terminate.
- **A fragment-only or empty `id` is an anchor, not a resource** (`resource_uri::starts_resource`, the
  registry's rule): such a type is a definition of the enclosing scope. It is never written in place under
  `inline_subschemas`, since a second copy would declare the anchor twice. Rejecting it at compile time was
  rejected: `resource_subschema` is public, so hand-written impls need the rule anyway; `#a` is a legitimate
  anchor in every draft; `""` is harmless. Every inlining path decides "starts a resource" through the same
  function.
- **Self-reference is `#`**, from the body or any entry of its `$defs` (they share its base URI). A derived
  `$id` root never appears in its own `$defs`.
- **Refs resolve from the referrer's base URI** (RFC 3986 §5.2), because a relative `$id` means different
  URIs in different resources. Each resource is embedded in the root `$defs`; the root refers to it as
  `#/$defs/<Name>`, any other referrer writes the first candidate that resolves correctly: the `$id` as
  written (always so for an absolute `$id`), else a relative path (`a/ping.json` to `pong.json` is
  `../pong.json`), else path-absolute or network-path, else the absolute URI.
- **Unknown document base.** Without an absolute root `$id`, the document's base is wherever it is loaded
  from, so URIs are computed under two placeholder bases (`resource_uri.rs`) differing in scheme, authority,
  directories and file name, with directories deeper than any `..` the ids climb; a reference counts only if
  it works under both. When none does (an absolute `$id` referring to a relative one; `../common/a.json`
  referring to `users/user.json`), the referrer gets **its own copy** of the target in its `$defs`, which has
  a different URI and so is no duplicate. Copies are made on demand, breadth-first, at most one per way a
  URI can depend on the base (none, scheme, authority, directory, file), so the layout terminates. Rejected:
  forbidding relative ids (the spec allows them; §9.3.1 only recommends absolute ones) and rewriting an `$id`
  to absolute (it is user data).
- **Duplicate URIs.** Two types whose `$id`s resolve to one URI and whose serialized schemas are equal
  (`$id` included, so `node.json` vs `./node.json` conflicts) are embedded once, like ajv's deep-equal rule.
  Different schemas would put two resources at one URI (the registry's `DuplicateId`), so it is
  `DuplicateResourceId` naming both. An `$id` is never renamed. No surveyed type-to-schema generator handles
  this (schemars and pydantic pass them through, jsonschema-rs's bundler keeps one silently,
  json-everything never embeds `$id` types); validators (boon, ajv) reject them, and so do we.
- **Hand-written resources.** `inline_subschema` embeds a schema with `$id` whole and rewrites no `$ref`
  inside an embedded resource (it resolves against that resource). A standalone that is itself a resource and
  is used once is written in place, with the keys a field or variant sets on it when each is an annotation the
  resource does not have (a doc comment, `deprecated`). An assertion (`minLength`) or an annotation the
  resource has (its own `description`) would change or replace what its URI means for every `$ref` to it, so
  then the resource is a definition and the keys sit beside its `$ref`, as when it is used twice. An equal one
  inlined again in the same scope makes it one `Inlined` definition that every use refers to, each use's keys
  beside its `$ref`, since a second copy would declare its URI twice (the registry's
  `DuplicateId`). A flattened position applies that definition whole (`allOf`), as it would the resource in
  place, instead of copying its keys. Rejected: a `$ref` by URI from the second use (it dangles when the
  first use is dropped or sits in another resource) and always a definition (it changes the document of
  every single use). A fragment-only `$id` starts no resource and is hoisted like a schema without one;
  `https://x/y#` (empty fragment) starts one. On a draft 4 target, an `$id` in a schema without `$schema`
  starts none (an unknown keyword there, held inert), so a field's `minLength` replaces the type's, as for any
  other type; a type that means a resource on every target names its `$schema`.
- **Hand-written resources across scopes.** One resource can also reach the document through several
  standalones or scopes: on its own and nested in another standalone, nested in two standalones, or inlined
  in the document and in a derived resource. Once the document is laid out, one walk of it (body, then each
  definition, outermost first) keeps the first copy at each URI and turns every later copy whose JSON
  equals it (`$id` spelling aside) into a `$ref` to the `$id` it declared, without its fragment. That ref
  resolves against the base the `$id` did, so it names the kept copy; URIs are compared under the
  placeholder bases above, so `r.json` and `./r.json` meet and the same relative `$id` under two bases does
  not. A `$ref` by JSON Pointer into a removed copy is rewritten to the kept one through its URI
  (`https://e.com/r.json#/properties/x`). Copies that differ are two schemas at one URI:
  `DuplicateResourceId`, naming both by JSON Pointer into the document (`#/properties/p0`), on every target
  (where the definitions are no schemas the registry would accept it, but every `$ref` to that URI would
  be ambiguous). A resource whose `$id` may name the URI of another hand-written `$id` is never written in
  place with a field's annotations, which would make its copies differ. An absolute `$id` may only when the
  same URI occurs again; a relative one names a URI with its own last path segment under a base that depends
  on where it is embedded, so it may whenever another `$id` ends in that segment (any, for a path-less `?q`).
  The walk runs only when the standalones hold two resources or more, and stays linear: each resource's
  pointer is read below the resource holding it, only resources at one URI are compared (read in place in
  one serialisation of the document), and a pointer ref looks up its parent pointers among the copies. Rejected: renaming an `$id` (user data) and
  making the scope-local `Inlined` definition document-wide (a resource scope's definitions are its own).
- **Duplicate anchors.** One walk of the finished document reports an anchor two schemas of one resource
  declare as `DuplicateAnchor`, with both places as JSON Pointers into the document the target gets (so on
  draft 4-7 they read `items/0`, `definitions/A`, not the model's `prefixItems/0`, `$defs/A`).
- **An inlined schema that declares an identifier is one definition.** A standalone with an `$id`, draft-04
  `id`, `$anchor`, `$dynamicAnchor` or a meaningful `$recursiveAnchor: true` anywhere (found by the target's
  keyword table as well as 2020-12's) becomes an `Inlined` definition, and each use is a `$ref`, so reuse
  declares each anchor once. Equal hoisted definitions that declare an identifier merge whatever their names.
  Two different schemas declaring one anchor in a resource are `DuplicateAnchor`. Rejected: renaming the
  second anchor (an anchor is a public name an outside `$ref` may use, and it cannot say which copy it
  means); writing the first use in place and moving it out on a second use (the first is already written).
- **Refs in raw keywords move with their schema.** Every walk that finds, rewrites or counts refs while
  inlining reads raw extensions by the target's keyword table as well as 2020-12's (an embedded `$schema`'s
  own table inside it), so a `$ref`, `$recursiveRef` or resource ref in an `additionalItems`, an `items` list
  or `dependencies` that the target reads as a schema is rewritten like a typed one. Rejected: storing the
  target on the scope (scopes are built by default, so a stale target would pass silently).
- **An `$id` beside `$ref` in draft 4-7.** Those drafts ignore every `$ref` sibling, `$id` included, so it
  starts no resource. `inline_subschema` reads hand-written input in the dialect its own `$schema` names
  (or the nearest enclosing one), else the target's; where that is draft 4-7 it drops such `$id`s at any
  depth, then hoists the schema normally. Where it is 2019-09 or later the `$id` stays a resource on every
  target, its `$ref` wrapped into an `allOf` on older ones. Rejected: deciding by the target alone (it
  retargets the `$ref` of a 2020-12 standalone whose `$id` scopes its own `$defs`); keeping the `$id` and
  resolving the wrapped `$ref` against the outer base (the 2020-12 model cannot express it, and the outer
  base is unknown while inlining). On OpenAPI 3.0 an input without `$schema` keeps it, so the conversion
  still reports it. Hand-written schemas the document holds read the same way: on a draft 4-7 target
  `into_root_schema` drops an `$id` (draft-04 `id`) beside a `$ref` at any depth of the root body, each
  resource body and every definition (where `schema_with` and hand-written `json_schema_with` results land),
  when it names another resource than the base around it, so the `$ref` resolves against that base in
  `schema()` and `to_value()` alike; kept, the converter's `allOf` wrap would resolve it against the `$id` and
  leave it dangling. An `$id` that keeps the base (a fragment-only `#a`, or `x.json#a` inside
  `x.json`) changes nothing about the `$ref` and is kept as written, so a `$ref` to `#a` still resolves. A `$ref`
  that names the resource of a dropped `$id` is a `RefToIgnoredId` error instead of a dangling ref. It skips
  the definitions `inline_subschema` hoisted (read already, and a 2020-12 standalone's `$id` there is kept on
  purpose) and keeps the identifier the generator declares itself: the top of a resource body, of the root
  resource and of an anchor's definition (`resource_subschema` with a fragment-only `id`). A schema naming its
  own `$schema` is read by the converter as an embedded resource, which wraps its `$ref`. It keeps its `$id`
  when that `$schema` names 2019-09 or later (or an unknown draft), whose `$ref` siblings apply, or when its
  `$ref` resolves inside the resource (fragment-only or naming the `$id`'s URI, with an empty fragment, a
  pointer the schema holds, or a plain name the resource declares in its draft's own identifier keyword,
  outside its nested resources; drafts 4-7 have no `$anchor`), as draft-07 resources with their own
  definitions do. Else its `$schema` names a draft 4-7 that ignores both siblings, so the `$id` and the
  `$schema` are dropped together and the `$ref` resolves against the base around it; a `$ref` to that `$id`
  is a `RefToIgnoredId` error. A relative `$id` inside a dropped one was resolved against it, so once it is
  dropped that resource sits elsewhere: a `$ref` to where it was is a `RefToIgnoredId` error too, as for
  any dropped `$id`. Rejected: keeping the `$id` for it (its draft ignores that `$id`, so the document would
  read differently). 2019-09 and later are unchanged.
  Rejected: tracking which nodes are hand-written (every builder would need it, for the same answer).
- **A standalone's own `$schema` decides how its keywords read.** `inline_subschema` drops a non-resource
  standalone's `$schema`, so its keywords would be re-read as 2020-12 (a draft-07 array `items`, a 2019-09
  `$dynamicAnchor` becoming live). So when that `$schema` names a known draft, `upgrade::read_in_own_draft`
  first rewrites it into the 2020-12 schema that reads as its draft does: keywords its draft lacks go
  (`$defs` stays), draft 4-7 `$ref` siblings go, array `items` / `additionalItems` become
  `prefixItems` / `items`, `dependencies` splits, draft-04 `id` becomes `$id` (and a draft-04 `$id` goes).
  Refs follow what moved; a dropped subschema a ref still names moves into its resource's `$defs` (a whole
  resource or anchored subschema when the ref names it by URI or anchor), and only a ref to a dropped
  non-schema (`#/const` in draft 4) is `UnrepresentableKeyword`. Rejected: an error for every ref into a
  dropped location (refused schemas the target reads correctly); keeping the `$schema` as an embedded
  resource (needs a minted `$id`, an identifier no outer document chose). Deliberately not converted, so
  verdicts can differ from the source draft: a schema under a key no draft defines reached by `$ref`;
  `format` that asserts in draft 4-7; draft 4's integer that rejects `1.0`. A draft-04 standalone that its `id` makes a
  resource is kept as written. A root body that names an older draft is read the same way
  (`SchemaGenerator::read_root_in_own_draft`), with or without an id: the document has one `$schema`, the target's.
- **A standalone without `$schema` names its identifiers in the target's draft.** On a draft-04 target,
  `inline_subschema` first spells every draft-04 `id` of such a standalone as the model's `$id`, at any depth
  outside an embedded resource with its own `$schema`, so the walks that read the model's `$id` (embedding a
  resource whole, anchors, refs) see the resources and anchors draft 4 reads. It is the identifier part of
  `read_in_own_draft` alone: the rest of that conversion drops keywords draft 4 lacks, while the model of a
  draft-04 target may hold them. A `$id` in it is no identifier of draft 4 and is held inert first (next
  bullets), so it never meets the `id`. Hand-written schemas the document holds read their `id` the same way:
  `into_root_schema` spells the draft-04 `id` of the root body, each resource body and every definition (where
  `schema_with` and hand-written `json_schema_with` results land) as `$id` first, since the converter writes
  the model's `$id` as `id` and the draft-04 document reads any `id` as the identifier; left an extension,
  `schema()` would ignore what `to_value()` reads. Rejected: teaching each walk to read `id` (every walk would
  need it, and `schema()` would keep an `id` 2020-12 ignores).
- **A standalone without `$schema` reads array `items` in the target's draft.** So does one under a `$schema`
  this crate does not know. On a draft 4-7 or 2019-09 target, the model holds such a standalone as written,
  and the converter writes it back in the target's draft, except array `items`: 2020-12 gives `items` one
  schema, so `schema()` would reject every array the standalone and `to_value()` accept. So
  `upgrade::read_array_items_in_target_draft` renames only that form (array `items` to `prefixItems`, its
  `additionalItems` to `items`), at any depth, nested and kept-whole resources and what a ref enters (see
  below) included, outside an embedded resource with its own `$schema`; refs to what moved follow it
  (`#/items/0` becomes `#/prefixItems/0`). It runs the walk of `read_in_own_draft`, but renames only, so a
  standalone without an array `items` is untouched (a cheap scan skips the walk then).
- **A keyword the target's draft does not define is held inert.** The standalone validator ignores
  `prefixItems` below 2020-12, `dependentRequired` and `dependentSchemas` below 2019-09, and `const` and `$id`
  in draft 4, as unknown keywords. The model is 2020-12 and would read them, and the converter would write
  them in the target's own form (array `items`, `dependencies`, `enum`, an `id` that moves the base of the
  refs below it), so `upgrade::hold_inert_keywords` runs first in `inline_subschema`, before any walk that
  reads subschemas by the model's table (identifier reading, the `$id`-beside-`$ref` drop, array `items`), and
  renames each such keyword (`upgrade::INERT_KEYWORDS`, where the target's table lacks it) to its inert key:
  the printable, namespaced prefix `json-schema-rs:inert:` before the keyword (`upgrade::inert_key`, read back
  by `upgrade::inert_original`). 2020-12 leaves that key unknown, so no later walk enters it and what it holds
  stays word for word (a draft 4 `id`, an `$anchor`, an `$id` beside a `$ref`). It reads identifiers in the
  target's own draft, so it names resources as the standalone does. Of a resource with a `$schema` of its own,
  whose content stays as written, it holds only a `$id` beside the draft 4 `id` that names it. Refs into it
  follow it, so a `$ref` to `#/prefixItems/0` still enters it as unknown-keyword content, as the target's
  draft does; a keyword nested in one a ref enters is held inert too. The converter writes each inert key back
  under its keyword, unconverted (a ref into it is the only way in, as for any unknown keyword), and
  `ref_tails` maps its pointer token back. Both do so only on draft 4-7 and 2019-09 targets; on 2020-12 and
  OpenAPI 3.0 nothing is held inert and a key with the prefix is an ordinary unknown keyword. The standalone,
  `schema()` and `to_value()` thus agree, beside an array `items` or alone, and the document keeps what was
  written. `GeneratedSchema::schema` documents the key. A standalone that already holds an inert key of its
  target, anywhere (values included), is an `InvalidSchema` (`JSRS05004`) on those targets, with or without
  `$schema`: the converter would write it back as a keyword. Any other key with the prefix
  (`json-schema-rs:inert:type`, or `json-schema-rs:inert:const` on draft 7) is a plain unknown keyword, kept
  as written. Keywords the converter reports instead of converting (`contains`, `if`, `unevaluated*`) are not
  held inert: they fail loudly. A numeric `exclusiveMinimum` or `exclusiveMaximum` in draft 4 is not one
  either: the validator reads it as the bound it states, as the model does. The boolean form is not converted
  either: parsing rejects it in a standalone without `$schema`, so only a `JsonSchema` value read by serde
  holds it, and then `to_value()` asserts it and `schema()` keeps a boolean 2020-12 does not define. A
  hand-built Rust `JsonSchema` value holding the key is model vocabulary and is written back by design. Strict
  ingestion (`disallow_unknown_fields`) still rejects a `prefixItems` in a draft 4-7 or 2019-09 document as an
  unknown field: this happens at parse time, before any of this. A standalone that means a 2020-12 tuple says
  so with `$schema`. Rejected: dropping it (the document would lose what was written), holding it as written
  (the model and document asserted what the standalone ignores), the whole `read_in_own_draft` conversion (it
  drops keywords the target's model may hold, as for identifiers above), and a NUL-prefixed key for
  `prefixItems` alone (unprintable, and one constant per keyword).
- **A keyword a `$ref` hides is dropped.** Drafts 4, 6 and 7 ignore what stands beside a `$ref`; the 2020-12
  model reads it, and the converter would write it where the target reads it too (`allOf: [{$ref}]` beside
  it). So on those targets `upgrade::hold_inert_keywords` also drops, in the same walk, each keyword beside a
  `$ref` that the target's draft or 2020-12 defines, as `read_in_own_draft` does for a standalone that names
  its draft. A ref into a dropped keyword, by pointer, anchor or URI, moves the schema it names into the
  definitions. What cannot change a verdict stays as written: annotations (`title`, `default`), `definitions`
  and `$defs`, identifiers and unknown keywords. A hidden keyword the target cannot express (`if`,
  `unevaluatedProperties`) is no error, since it is not written. A ref to a dropped keyword's map of schemas
  (`#/properties/x/properties`) is an `UnrepresentableKeyword`: no draft calls the map a schema, and moved into
  the definitions it would become one. So is a ref to such a map inside a data value that another ref moves
  there. An empty hidden `properties`, which the model omits, is no error: the ref dangles, and the document
  rejects every value it applies to. Rejected: holding a hidden keyword under an
  inert key. The reserved keys would grow to every keyword, and the converter would have to tell a hidden
  sibling from one the model means when it wraps the `$ref` in an `allOf`.
- **A ref that names nothing in a dropped keyword is an error.** The validator resolves ignored and hidden refs
  too, and rejects every value when one has no target. The document would lose that ref and accept values, so it
  is an `InvalidSchema` that names the ref (`upgrade::dropped_dangling_refs`, which asks the validator's
  registry). Limit: a ref to another document is not checked, as the generator loads none.
- **An older draft cannot hold a newer keyword the generator made.** A body whose `$schema` names an older draft
  is read wholly in it, so a tuple's `prefixItems` from `json_schema_with` would be lost. That is an
  `InvalidSchema` that names the keyword. A newer keyword written by hand is still dropped without an error. To
  tell them apart, the generator remembers the newer keywords, with a hash of their values, of the schemas it
  hands out in place (`handed_out.rs`). An inlined schema counts only those made while its type was being built;
  a root counts all but those in definitions. Limits: a value edited after it was made is not recognised, nor is the
  `anyOf` of an `IpAddr` (ignored in drafts 0 to 3), and a hand-written keyword equal to one that counts is refused.
- **One conversion follows every ref into a dropped keyword.** A moved schema can name another dropped one, and
  so on, so `upgrade::follow_refs` moves each as soon as a ref names it and reads its refs in turn. When a
  value moves after a part of it did, what was read in that part is forgotten: it may be data there. A second
  conversion, which knows them all from the start, writes the result, since the definitions' names depend on
  the order they are moved in. Of several hidden resources or anchors with one name, a ref names the one the
  second conversion meets first, so the first conversion keeps that order (`upgrade::Order`) for what it finds
  out of turn. Otherwise it would move a schema the result has no ref to, and with it a second resource with
  the same `$id`. Rejected: one conversion for each link of the chain, which is quadratic.
- **The renaming walks enter what a ref resolves into, exactly.** The two walks above rename keywords in the
  model that the converter must find again, so a keyword they rename and it does not would leave an inert key
  in the document. They resolve each ref against the resource it stands in and enter only the unknown keyword
  it lands in (`upgrade::follow_refs`). The hoister, `ref_tails` and the converter do the same with the refs
  of the result (`RefPointers`). A ref can also lead the walks through a keyword and
  then name a schema moved into the definitions, or be dropped beside another `$ref`. So when the refs are
  rewritten (`upgrade::rewrite_refs`), an entered keyword that no ref of the result names is put back as
  written, and its refs are not rewritten; one that names a dropped map of schemas is still an error. Rejected:
  matching a ref's tokens against the end of a keyword's location without resolving it. A ref to another
  resource, or to nothing, then enters a keyword that only ends alike, whose content is data: the converter
  reported what the target lacks there, and refused a standalone the validator reads. Also rejected: entering a
  keyword in the converter because it holds an inert key. The hoister and `ref_tails` would have to do the same.
  - Every walk must see the same resources, or a ref resolves in one and not in the next. An identifier hidden
    beside a `$ref` opens none in drafts 4 to 7, so draft 4's is never spelled `$id`, not even until it is
    dropped: beside a `$schema` it would switch the draft of everything below it, whose `id`s would then stay
    unread (`read_draft_04_ids_as_model_ids`).
  - A value that only a ref makes a schema, with no keyword of its draft, is a container to every walk: each of
    its entries is read by its content, one named like a data keyword (draft 4 `id`) included.
  - `ref_tails` restores the inert keys in a ref it cannot resolve.
  - A ref that names a value inside a data keyword (`#/default`, `#/enum/0`) makes that value a schema, or,
    outside `enum`, `const`, `default` and `examples`, the outermost object with an id it passes through. Its
    refs are rewritten in the model and mapped back in the document. Its keywords stay as written, since the
    same value is still data, so what the target reads differently (`const` in draft 4, `dependentRequired` and
    `dependentSchemas` in drafts 4 to 7, an array `items` below 2020-12, a keyword beside a `$ref` in drafts 4
    to 7) reads as 2020-12 in `schema()`, while `to_value()` agrees with the standalone. An entry of an unknown
    keyword that is named like a data keyword (`#/foo/default`, `#/dependentSchemas/const` in drafts 4 to 7)
    counts as one. Data no ref names is untouched.
  - In drafts 4 to 7 the identifiers of that schema, and those on the way to it, are spelled for the model
    there: a `$id` the target ignores is dropped, and a draft 4 `id` gets an equal `$id` beside it
    (`upgrade::spell_model_id`). Draft 4 reads no `$id`, so replacing another one beside the `id` changes no
    verdict; one that is no string stays, since a ref may enter it. The document keeps data as written, so the
    hoister, `ref_tails` and the converter read the identifiers in it in the target's draft
    (`Reading::identifiers`, `Source::in_data`), where every other schema is still the model's. A value of the
    wrong kind for its keyword (`{"allOf": {...}}`) is not walked, so a `$id` a `$ref` hides there is still a
    base in `schema()`.
  - At and below `enum`, `const`, `default` and `examples`, or an entry of an unknown keyword with such a name,
    identifiers stay as written whatever a ref names: they are part of the instance, and an instance must match
    `enum` and `const` with them. So a ref in or through such a value may read another base in `schema()` than
    in the standalone: the model ignores a draft 4 `id` there and counts a `$id` the target ignores.
    `to_value()` agrees with the standalone. In draft 4, `const` and `examples` are unknown keywords, so only
    data inside them follows this rule; their schemas are spelled like those in any unknown keyword.
  - A standalone's own `$id` (draft 4 `id`) places it, so a ref may name it by that URI (`urn:s#/items/0`). A
    ref that names a resource only because of where the document was loaded from is left as written.
  - In a standalone that holds such a keyword, what a ref enters spells its identifiers as the model reads
    them: a draft 4 `id` as `$id`, and none beside a `$ref` that hides it. An anchor-only `$id` (`#a`,
    draft 4 `id`) there is not made an `$anchor`, so a ref to `#a` resolves in `to_value()` and not in
    `schema()`, which rejects every value there. The same holds in any unknown keyword a ref enters: three later
    walks read anchors, and none of them enters what a ref names.
  - A schema a ref enters in an unknown keyword that holds both `$defs` and `definitions` with a name in common
    is an `UnrepresentableKeyword` on drafts 4 to 7, which write both as `definitions`.
  - An `additionalItems` beside no array `items` is a schema in drafts 4 to 2019-09 and unknown to the 2020-12
    model, whose registry reads all of it once a ref passes through it, refs in nested unknown keywords
    included. So such a ref enters every unknown keyword below it, in all four walks
    (`unknown_keywords::is_opaque`).
- **A hand-written body's keywords are the model's,** unless it is a root body whose `$schema` names an older
  draft (above). A root body, a `schema_with` body or a hand-written
  `json_schema_with` body is a Rust `JsonSchema` value: the model's own vocabulary, which the derive also
  writes (a positional tuple emits `prefixItems`). The two cannot be told apart, so such a body's `prefixItems`
  (and `const`, `dependentRequired`, `dependentSchemas`) is never held inert; `into_root_schema` reads only its
  identifiers in the target's draft. The model and `to_value()` agree there (the converter writes the tuple as
  array `items`). Its array `items` is likewise the model's one-schema `items`, not the target's tuple form. A
  JSON-based body (`json_schema_with`'s default, or `from_rust`) goes through `inline_subschema` and is held
  inert as above.
- **One rule for where `$schema` switches dialect.** Every reader (the parser, the converter's upgrade walk,
  the anchor and dynamic-anchor walks, identifier detection) calls `opens_embedded_resource`: a `$schema`
  names a subschema's dialect only where the enclosing draft's id keyword is a string with a non-empty part
  before `#` and no `$ref` beside it hides it, which is where the registry opens a resource. Elsewhere the
  subschema reads as its surroundings. The standalone root of `inline_subschema` is the one exception (its own
  `$schema` always names its draft). In a standalone read in a draft 4-7 target's draft, a nested `$schema`
  that opens no resource (a draft 4 subschema with a `$id` and no `id`, or any subschema without an
  identifier) is ignored, as the standalone validator ignores it, so `hold_inert_keywords` drops one that
  names another known draft (`upgrade::names_another_draft`): the converter would report it, though its
  removal changes no verdict. This is what a hand-written type gets when it embeds a derived root schema. One
  that names the target's draft is kept, and one this crate does not know stays an error. Rejected: switching
  on `$schema` alone, which made `schema()` and `to_value()` disagree with the parser and registry.
- **Fragment ids become `$anchor` from 2019-09.** From 2019-09 `$id` must not carry a non-empty fragment
  ([2019-09 core
  §8.2.2](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.2); the
  metaschemas pattern `^[^#]*#?$`), so on 2019-09, 2020-12 and OpenAPI 3.1 targets `anchors.rs` rewrites `#a`
  as `"$anchor": "a"` and `https://x/y#a` as `$id` plus `$anchor` in the model, the same anchor in the same
  resource. The fragment is percent-decoded first (RFC 3986 makes `#%61` and `#a` one fragment, and the
  registry decodes a ref's fragment before anchor lookup). A fragment that is no anchor name of the draft
  (2019-09 `^[A-Za-z][-A-Za-z0-9.:_]*$`, 2020-12 `^[A-Za-z_][-A-Za-z0-9._]*$`), or one beside an `$anchor` of
  another name, is `UnrepresentableKeyword`: an error, never invalid output. The rewrite can make two
  once-distinct fragment ids equal anchors, which is `DuplicateAnchor`. Rejected: mapping to `$anchor` only in
  the converter (2020-12 and OpenAPI 3.1 output is the model itself, which would fail its metaschema, and its
  `#a` refs would dangle, since the 2020-12 registry reads no anchor from `$id`).
- **On draft 4-7 targets the model uses `$anchor` too**, because `schema()` is 2020-12 whatever the target;
  the converter writes it back as the fragment of `$id` / `id`. Here any non-empty, non-pointer fragment
  counts (the draft 4-7 registry's rule, with no grammar check), so `#a:b` is still an anchor; a needless
  escape comes back decoded (`#%61` is written `#a`). Beside an `$anchor` of another name the converter
  reports `$anchor`, since draft 4-7 cannot hold both. Embedded resources with their own `$schema` are left as
  written by both passes.
- **A hand-written `$anchor` is inert below 2019-09.** A hand-written schema without `$schema` (a root body,
  a `schema_with` result, an inlined standalone) is read in a draft 4-7 target's draft, where `$anchor` names
  nothing and only the target's naming keyword does (`$id` on drafts 6 and 7, `id` on draft 4, where a fragment
  `$id` names nothing either). So every such `$anchor` (and on draft 4 every fragment `$id` of a hand-written
  body; an inlined standalone's is held inert, above) is dropped before the model reads it
  (`drop_inert_anchors`), and a `$ref` that only such an anchor would satisfy (`#foo`, or the resource's
  identifier with that fragment) is `RefToInertAnchor`: an error, never a ref that resolves in the model and
  dangles in the standalone. Beside an identifier of the target's that declares the same name in the same
  resource, `#foo` names that schema, as the target reads it, and no error or `DuplicateAnchor` is raised. An
  identifier beside `$ref` is ignored there, so it declares nothing. An anchor inside data or an unknown
  keyword's value is left as written, but a ref into the value makes it a schema in the model only, so a ref
  to its name is `RefToInertAnchor` too. The model's own anchors stay (`model_anchors`): a type's fragment
  `$id`, draft 4's `id` read as `$id`, and the `$anchor`s a standalone read in its own draft (2019-09 or
  later) keeps; an inert anchor that shares a name with one of them is kept. Rejected: keeping a lone
  `$anchor` as a model anchor written in the target's naming form (the model and the document resolve a ref
  the standalone leaves dangling).
  In an unknown keyword a ref enters nothing drops it, and there the model would read it: two of one name, which
  the target ignores, made every value invalid. So `hold_inert_keywords` holds it inert there, like `prefixItems`,
  and the document keeps it. A ref to its name is still `RefToInertAnchor`. Everywhere else it is not held, since
  dropping it is enough.
- **An identifier that is no string is dropped from `$defs`, and kept elsewhere.** Drafts 4 to 7 do not know
  `$defs`, so the validator reads `{"$defs": {"A": {"$id": 5}}}` (`id` on draft 4). The document writes `$defs`
  as `definitions`, and the model knows `$defs`; both require a string, so keeping the identifier would make the
  whole document invalid. It names nothing, so it goes, as an ignored `$schema` or `$id` does
  (`upgrade::misplaces_id`); a ref into one that is a schema moves that schema into the definitions, as for any
  dropped keyword. A ref to the schema that holds the identifier, or to one that holds that one as a subschema,
  is an `UnrepresentableKeyword`: the validator checks what a ref names and rejects every value, which a
  document without the identifier would not. The same holds in a schema moved into the definitions out of a
  keyword its own draft does not know. A ref in `$defs` that no ref from outside reaches is never checked,
  so it raises no error. The exception: when any checked ref names no location found here (such as one to
  another document), `checked_refs` treats every ref as checked, so such a ref can still be reported. Outside
  `$defs` the validator rejects the schema for such an identifier, beside a `$ref` too, so it stays there, spelled
  `$id` in the model, and neither the model nor the document is a schema. The validator checks a keyword that is
  dropped (one a `$ref` hides, or an `additionalItems` without an `items` array) in the same way, so an
  identifier inside one moves to the schema that held the keyword. A keyword the schema's draft does not define
  does not count: the validator checks nothing in it, so an identifier in one beside a `$ref`
  (`{"unevaluatedProperties": {"$ref": "#", "$id": 5}}`) goes, as in `$defs`. In a nested resource of another
  draft it stays in `$defs` too, and the document is then no schema. In an unknown keyword a ref enters, and in
  data, it stays as written. A wrong value of any other keyword (`{"minimum": "x"}`) is not dropped from
  `$defs`: dropping it would hide the mistake.
  Rejected: an error for every such identifier (the document without it is right).
- **Known limit: what drafts 4 to 7 ignore in `$defs`, the document's `definitions` checks.** A ref in `$defs`
  that names nothing, and that nothing reaches, is never read in the standalone; the document rejects every
  value for it (`{"$defs": {"A": {"$ref": "other.json"}}}`). A ref to `#/definitions/A` names nothing beside
  `{"$defs": {"A": {}}}`; in the document it names `A`. Both need a schema that is broken as written. Rejected:
  writing such a `$defs` back as written, like the other unknown keywords: every standalone with a `$defs` would
  then have refs into a keyword its draft does not know, which few readers follow. Also rejected: an error for a
  ref that names nothing here: it may name a document the reader has.

### Dynamic references

Spec: [2020-12 core §8.2.3.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-8.2.3.2), [2019-09 core §8.2.4.2](https://json-schema.org/draft/2019-09/draft-handrews-json-schema-02.html#rfc.section.8.2.4.2)

- **Rewritten like `$ref`.** `$dynamicRef` and `$recursiveRef` first resolve exactly like `$ref`, so every ref
  walker treats the three alike: a pointer is rewritten into a hoisted entry or the `Inlined` body
  (`$recursiveRef: "#"` becomes `#/$defs/Inlined`), a plain name and refs inside nested resources stay.
  `$recursiveRef` is a reference keyword only on a 2019-09 target and in a standalone read as 2019-09;
  elsewhere it is left as written.
- **`$recursiveRef` becomes `$ref` wherever its target is fixed.** On 2019-09 an inlined body is no resource
  root, so its `$recursiveAnchor` does not end the dynamic scope, and a rewritten `$recursiveRef` does not
  read `"#"`, the one value 2019-09 defines it for. So a `$recursiveRef` whose target is fixed is written as
  the `$ref` it acts as (beside an existing `$ref`, appended to `allOf` so existing pointers hold). It is
  fixed when its initial target lacks `"$recursiveAnchor": true` (or has it where its resource's dialect does
  not define it); when it is the document root with the anchor (the generated document is the outermost
  resource, so a hand-written anchored root gives up being extended from outside); or when no other resource
  root has the anchor and no ref leaves the document. A ref to nothing stays a dangling `$ref`. This runs on
  the finished document (`recursive_refs::settle`), since only it knows all resources, and first on the
  standalone as a document of its own (`settle_standalone`), since once inlined an anchored root of the
  enclosing document would capture a `$recursiveRef` the standalone resolves to its own resource. Any other
  `$recursiveRef` depends on the evaluation path and stays as written in the document.
- **In the 2020-12 model, a 2019-09 `$recursiveRef` left dynamic is a `$dynamicRef`.** The model reads
  `$recursiveRef` as an unknown keyword, so it would accept what the document rejects. Once the document is
  converted (`recursive_refs::settle_model`), each anchored resource root of the model gets
  `"$dynamicAnchor": "recursiveAnchor"` (a numeric suffix when an anchor, an `$id` fragment or a plain-name ref fragment uses the name), and
  each such `$recursiveRef` becomes `"$dynamicRef": "#recursiveAnchor"` (prefixed by a URI reference to its
  initial target's resource when that is another resource; beside a `$dynamicRef`, in an appended `allOf`
  entry). Both resolve to the outermost resource in the dynamic scope with the anchor, so model and document
  give one verdict, and `to_value()` is unchanged. The name is minted only in the model, never in a written
  document, so the 2020-12 rejection below does not apply. `UnrepresentableKeyword` where the forms differ:
  an initial target outside the document or no resource root (a `$dynamicAnchor` counts anywhere in its
  resource, `$recursiveAnchor` only on its root), a resource no URI reference from the ref's resource names
  (the document root without `$id`), a ref that leaves the document (an outside resource could capture it),
  and a ref or anchored root inside a schema with its own `$schema`. Rejected: leaving the model as written
  (model and document disagree); erroring on every dynamic `$recursiveRef` (refuses documents 2019-09 writes
  exactly).
- **Off 2019-09, a standalone read as 2019-09 settles its own `$recursiveRef`s.** On every other target
  `$recursiveRef` is an unknown keyword, so one kept from a 2019-09 standalone applies nothing (or, in a
  validator that resolves it anyway, goes to the document root). No schema outside the standalone reads
  `$recursiveAnchor` there, so only the standalone's anchors decide, along every path the document can
  enter it: through its root, or straight into a nested `$id` resource by its URI, which then puts itself
  in the dynamic scope before any ref it reaches. So a `$recursiveRef` is fixed exactly when: its initial
  target lacks `"$recursiveAnchor": true` (it goes there); or its initial target is the only resource root
  with the anchor and no ref leaves the standalone (it goes there); or the standalone root is the only
  resource root with the anchor and the ref sits outside every nested resource or points at the root (it
  goes to the root, written `"$ref": "#"`). `settle_standalone` writes each fixed one as that `$ref`, which
  the ref walkers then point at the inlined body. Any other one is `UnrepresentableKeyword` at its
  standalone pointer, a correct error over a silently wrong schema: an anchored nested resource that is
  not the initial target may enter the scope first (`m: {"$id": ".../n", "$recursiveAnchor": true,
  "$ref": ".../r#/$defs/A"}` sends A's ref to `n`), so it errors even when nothing refs back. Reported once
  per pointer however often the standalone is inlined; `OpenAPI` 3.0 reports it while converting, as every
  unknown keyword. Rejected: `$dynamicRef` with a minted `$dynamicAnchor` on 2020-12 (invents a public anchor name, and draft 4-7 and `OpenAPI` 3.0 have no form anyway). A
  standalone without `$schema` reads in the target's draft, and a 2019-09 resource keeps its `$schema`, so
  both keep `$recursiveRef` as written.
- **Errors where no form is faithful (2019-09).** A path-dependent `$recursiveRef` that an anchored resource
  root of the enclosing document can reach is `UnrepresentableKeyword`, reported once per pointer;
  reachability is per resource, so it may over-report but never misses a capture. Under a standalone root
  with the anchor, a `$recursiveRef` to another anchored schema or to a plain name (outside the spec's letter;
  implementations disagree), and the root's anchor itself when something outside can reach it dynamically
  (`{"$ref": ".../2019-09/meta/core"}` beside it, the classic metaschema extension), are errors. Pointers name
  the upgraded 2020-12 form (`/prefixItems/..`); mapping back to the input was not worth a second location
  table. Rejected: keeping the keyword (a rewritten value is not `"#"`, validators resolving every
  `$recursiveRef` as `"#"` go to the document root, and an enclosing anchored root captures it);
  round-tripping through `$dynamicRef` (2019-09 has none).
- **`$dynamicRef` keeps its keyword**, so its dynamic behaviour holds wherever the target still declares the
  anchor. Rejected: converting it to `$ref` (drops the extension an outer schema may rely on); making the body
  a resource so `#` keeps meaning it (needs an invented `$id`). Draft 4-7 have neither keyword nor anchor, and
  2019-09 lacks `$dynamicRef` / `$dynamicAnchor`: each is `UnrepresentableKeyword`.
- **An inlined `$dynamicAnchor` never redirects another resource's `$dynamicRef`.** Inlining moves a
  standalone's anchor into the enclosing resource, where it could capture a `$dynamicRef #N` below it.
  Default: keep it dynamic, so an outer schema can still extend it. `dynamic_anchors.rs` acts only on a real
  capture: some path reaches a `$dynamicRef #N` (initial target a `$dynamicAnchor N` in another resource, or a
  ref out of the document, conservatively) with the landing resource in scope **without passing through the
  standalone's moved content**. Moved content is marked by position (`Scope::finish` adds an internal key that
  `settle` strips). Dynamic scope is a fixpoint over a worklist (embedding resources, applied subschemas,
  static ref targets, and dynamic jumps to same-name anchors already in scope). On a capture the copy is
  downgraded to `$anchor N` (wrapped as `{"$anchor": N, "allOf": [rest]}` beside an anchor of another name,
  with pointers into it gaining `/allOf/0`), so every static `#N` still resolves; only a captured anchor loses
  outward extensibility. When the standalone itself needs it dynamic, no rewrite keeps both meanings:
  `DynamicAnchorClash`. 2019-09 cannot hit this: `$recursiveAnchor` counts only on a resource root, and a moved
  body is never one. Rejected: downgrading every moved anchor (breaks extension where nothing is captured); a
  clash whenever another resource declares the name (false error without a capturing ref); a jump to every
  same-name anchor (flags resources that never meet); recognising the standalone by JSON equality (exempts an
  unrelated equal resource); minting an `$id` for the moved body (invents a public URI). Trade-off: the marks
  take part in the equality that merges a parent definition with a finished resource body, so such a merge
  can be missed: a larger document, never a changed verdict.

### Target dialect and document layout

`ReverseCodeGenSettings` picks the target dialect (draft 0 to 2020-12, OpenAPI 3.0 / 3.1), the definitions
path, inlining, the `$schema` written, number formats and transforms; the default is spec-exact 2020-12.

- **Build as 2020-12, convert once.** The derive, containers and hand-written impls all produce 2020-12 and
  none knows the target, so one pass over the finished document (`dialect.rs`, explicit stack) converts it.
  A per-keyword branch in each impl would scatter the dialect rules. The pass is skipped for 2020-12 and
  OpenAPI 3.1, so the default path adds no conversion and no clone. It runs eagerly, so every
  `UnrepresentableKeyword` comes back with the other errors, not at serialization.
- **Library only.** There is no CLI schema-generation command (it needs compiled Rust types), and the
  dialect is not a derive attribute: one document has one dialect, and types of different dialects compose
  into one document. `json_schema_to_rust!` and `generate rust` are forward codegen, which reads the
  dialect from the schema's `$schema`. So the dialect belongs to the generator.
- **`GeneratedSchema`.** The typed `JsonSchema` holds numeric exclusive bounds, so it cannot hold draft 4's
  boolean ones; keeping them in `extensions` behind a marker would validate differently in memory, which is
  wrong. Root calls therefore return a `GeneratedSchema`: `schema()` is the exact normalized 2020-12 model
  (validates in memory as the types define), and `Serialize` / `to_value()` write the target form. For
  2020-12 and OpenAPI 3.1 that is the model itself; otherwise the converted plain JSON is stored beside it
  (keys sorted, where the model serializes in field order), at the cost of one `serde_json::to_value` per
  document and definition, only on converted targets.

- **Ids and anchors in definitions the dialect does not look for.** The registry reads a schema under
  `components/schemas`, or under a custom definitions path that is no map of schemas (`/x/y`, `/$defs/models`),
  only once a pointer `$ref` enters it (see [Schemas inside unknown keywords](#schemas-inside-unknown-keywords)).
  So every `$ref` in the document's root resource to an `$id` or anchor there (`https://e.com/x`,
  `https://e.com/x#y`, `#x`) is written as a pointer (`#/components/schemas/X`). Both forms name the same
  schema. Refs to `$defs` and `definitions` stay as written. A URI names a resource only if it does wherever
  the document is loaded from (see the placeholder bases in `resource_uri.rs`). The entries the root already
  holds at the path count as definitions, so a generated definition merged into one is reached the same way.
  - A ref inside a nested resource stays: `#/..` would resolve against that resource. So does every ref in a
    hand-written entry, a `$dynamicRef` to a `$dynamicAnchor` (by pointer it would be static,
    [2020-12 core §8.2.3.2](https://json-schema.org/draft/2020-12/json-schema-core#section-8.2.3.2)), and a ref
    inside an unknown keyword a ref enters (see [Schemas inside unknown keywords](#schemas-inside-unknown-keywords);
    the keyword may hold data, so it is never rewritten). When such a ref names a schema in another definition
    that no pointer from the document body enters, and the ref sits in the body or in a definition the build
    enters (from the body, or by a pointer or such a ref in an entered definition), a root `$defs` entry enters
    it: `"EnteredDefinitions": {"$defs": {"X": {"$ref": "#/$defs/models/X"}}}` (a suffix `2`, `3`, ... keeps it
    apart from the names the root has). The build
    resolves the entry, and validation never evaluates it. Forward codegen builds no type from it: the entry
    has no keywords of its own, and nothing names its nested pointers. An `allOf` of the pointers would build
    a type merging the definitions it enters. Under `/$defs/models` it points at each such
    definition, since every definition is an unknown keyword of its own. Under `/x/y` or
    `components/schemas` one pointer enters them all, so the entry appears only when no pointer enters any.
  - Rejected for refs that stay: an absolute pointer (`https://e.com/root#/$defs/models/X`). A root with no
    `$id` has no URI to write. Also rejected: moving the target into `$defs`, which breaks the path the user
    chose (and OpenAPI components).
  - A ref to an `$id` that a schema in the root also has stays: the registry finds that schema, and a pointer
    would make it read both (`DuplicateId`).
  - Rejected: pointers only where the ref would dangle. Whether it does depends on which keyword each pointer
    enters: under `/$defs/models` every definition is an unknown keyword of its own, and a definition named
    `enum` makes `components/schemas` read as a schema, whose `enum` is data.
  - Rejected: classifying every unknown keyword up front (extension data would declare anchors and ids).

#### Conversions

Each conversion is exact, except `integer` on OpenAPI 3.0 (below the table). Rows follow the order of `convert_keywords` in `dialect.rs`.

| Construct | Target | Written as | Why / quirk |
|---|---|---|---|
| `$schema` below the root | drafts 4-7, OpenAPI 3.0 | kept if it opens a resource of the target's own draft, else `UnrepresentableKeyword` | drafts 6-7 forbid `$schema` in a subschema; 2019-09 reads it, so keeps it |
| `$defs` | drafts 4-7 | `definitions` (merged with one beside it; a name collision is an error) | the root's go to the definitions path (`components/schemas` for OpenAPI) |
| `$ref` with siblings | before 2019-09, OpenAPI 3.0 | `allOf: [..., {"$ref"}]` | siblings of `$ref` are ignored there; a root `$ref` is wrapped too when `$schema` or definitions sit beside it, or their meaning would be lost |
| `$anchor` | drafts 4-7 | fragment of `$id` / `id` | an `$anchor` beside a fragment id of another name is an error |
| `$id` | draft 4 | `id` | the model's identifier; one a draft-4 standalone wrote is an unknown keyword, held inert and written back as `$id` |
| `prefixItems` / `items` | 2019-09, drafts 4-7 | array `items` / `additionalItems` | `prefixItems` beside an `additionalItems` (no 2020-12 keyword) is an error, since the rename would take its place; OpenAPI 3.0 has no array `items` |
| empty `enum` | drafts 4-7, OpenAPI 3.0 | `"not": {}`, or `{"not": {}}` last in `allOf` beside a `not` (a malformed `allOf`: error) | their metaschemas require an `enum` member; both match nothing. Runs before `const`, which then has no `enum` beside it |
| `const` | draft 4, OpenAPI 3.0 | one-value `enum`; with a non-empty `enum` present, `{"enum": [value]}` last in `allOf`, ahead of a wrapped `$ref` (a malformed `allOf`: error) | the `enum` keeps its members, so a ref into it names the same value; draft 4's metaschema requires a non-empty `enum` |
| numeric `exclusiveMinimum` / `exclusiveMaximum` | draft 4, OpenAPI 3.0 | boolean modifier on `minimum` / `maximum` | keeps the tighter of the two bounds, the exclusive one on a tie |
| `type` `integer` | draft 4 | `number` with `multipleOf: 1` (the least common multiple with a `multipleOf` there; a whole one with no exact least common multiple stays; else `{"multipleOf": 1}` in `allOf`); dropped beside `number` | draft 4's [integer](#integer) is lexical, so `1.0` would stop matching; a whole `multipleOf` applies only to numbers, as `integer` does. A malformed `allOf` and `multipleOf` leave no place: error |
| `type` `integer` of a draft-04 resource | drafts 6-7 | `UnrepresentableKeyword`, unless `number` is beside it | draft 4's [integer](#integer) is lexical and rejects `1.0`; the numeric `integer` of drafts 6-7 accepts it, and no keyword there tells the two apart |
| `dependentRequired` / `dependentSchemas` | before 2019-09 | `dependencies`; a property in both becomes an `allOf` of `{"required"}` and the schema | not an object: error (nothing to move) |
| `examples` | OpenAPI 3.0 | one `example` | several: error |
| any other keyword the target lacks | all | `UnrepresentableKeyword` | see *Errors, never approximations* |
| `type` with `null` | OpenAPI 3.0 | `nullable: true` beside the one other type; several types become an `anyOf` of one single-type schema each, carrying every other keyword; `null` alone is `{"nullable": true, "enum": [null]}` (the 3.0.3 idiom); beside an `enum` with another member, the `enum` and a `not` stay and the idiom goes last in `allOf` (a malformed `allOf`: error) | exact: each keyword ignores instances of other types; the `enum` keeps its members, so a ref into it names the same value; the branches are copies, so a ref into the split schema names branch 0 (`G/properties/x` → `G/anyOf/0/properties/x`, `G/const` → `G/anyOf/0/enum/0`) |
| boolean subschemas | draft 4, OpenAPI 3.0 | `{}` / `{"not": {}}` | except where `additionalProperties` / `additionalItems` take a boolean |

- **Draft 4 gets a whole `number`, not `integer`.** The document must give the model's verdicts, and the
  model's `integer` takes `1.0`. Rejected: keeping `integer` for a derived Rust integer, whose serde rejects
  `1.0` too (the converter cannot tell derived from hand-written schemas, and `schema()` and `to_value()`
  would disagree); reporting `integer` as unrepresentable (no integer field could target draft 4). A
  draft-04 resource kept as written keeps its `integer`.
- **OpenAPI 3.0 keeps `integer`, a deliberate divergence before 3.0.4.** 3.0.4 defines `integer`
  mathematically ("both `1` and `1.0` are equivalent",
  [Data Types](https://spec.openapis.org/oas/v3.0.4.html#data-types)), as the model does, so there it is
  exact. 3.0.0 to 3.0.3 define it lexically ("a JSON number without a fraction or exponent part",
  [Data Types](https://spec.openapis.org/oas/v3.0.3#data-types)), so a validator that follows them rejects
  `1.0` where the model accepts it, and under `not` the verdicts flip: `{"not": {"type": "integer"}}` accepts
  `1.0` there and the model rejects it. The draft-4 rewrite would be exact for every 3.0 version, but OpenAPI
  documents mostly feed client generators, which emit `int` for `integer` and `double` for `number` with
  `multipleOf: 1`: every integer field would become a float. Rejected: that rewrite always, for this reason;
  an opt-in setting for it, which makes the caller choose between exact verdicts and integer client types.
- **An embedded resource converts by its own `$schema`.** A subschema the parser and registry read as a
  resource of another draft (where `opens_embedded_resource` says so; drafts 0-5 read as draft 4, draft 3's own forms spelled as draft 4's) is converted
  from that draft. 2019-09 keeps such a resource whole. Drafts 4-7 keep one in their own draft as written and
  convert one in another draft, dropping its `$schema` (it reads as the target's). Every rule reads the source
  draft: keywords move only where the source defines them, siblings are wrapped only where the source
  evaluates them. A draft-4 resource's boolean bounds are numeric in the model (the parser rewrites them) and
  come back as booleans when kept as written; its lexical `integer` (alone, or in a `type` list without
  `number`) has no spelling on drafts 6-7 and is an error there; inside it a draft-4 `id` names a resource and
  a `$id` names nothing, so on drafts 6-7 each `id` is spelled `$id` and a stray `$id` is an error. Before
  2019-09 a `$ref` hides the `$id` beside it, so a resource whose root is a `$ref` is wrapped when the source
  evaluates siblings, or when nothing beside it asserts; else `$ref` is an error. A keyword the source ignores
  but the target would evaluate (`if` from draft 6 to 7, `const` from 4 to 6, content keywords from 4 or 6 to
  7) is an error, and so are draft 7's asserting content keywords on drafts 4 and 6. A 2020-12 or OpenAPI 3.1
  target writes the model as is, except that an embedded draft-4 resource's bounds are written back as
  booleans in the JSON beside the model (its `$schema` reads them as draft 4 there too); the model keeps them
  numeric.
- **Refs follow the schemas the conversion moves.** Renames along a pointer (`$defs`, `prefixItems`,
  `items`, `dependent*`) would leave `#/properties/x/$defs/Y` dangling, so `ref_tails.rs` maps each
  fragment ref token by token by what the token is at that spot (keyword, entry name, index), reading each
  resource in its own draft, and rewrites only when a token changed. A property named `$defs` is never
  renamed. Rejected: string rewriting `#/$defs/` to `#/definitions/` (missed nested containers and array
  tails, and hit names). A ref with a URI part is mapped when it names a resource of this document under both
  placeholder bases; refs to other documents are kept. A pointer through a keyword the target lacks maps by
  its 2020-12 position, since that keyword is reported anyway, so no dangling document is returned. Only
  schema-moving keywords are mapped: a `$ref` must point at a schema.
- **A schema under an unknown keyword a ref walks into is converted.** The registry reads an unknown
  keyword's value only when a `$ref` pointer passes through it (see [Schema registry](#schema-registry)), so
  the converter and the ref-tail walk enter an unknown keyword exactly when some followable ref's pointer
  names it, and read it as the registry does (an object with a keyword of its dialect, or a value a ref names,
  is a schema). Each ref is resolved to its resource, and its pointer is read from that resource's root; one that
  names no resource of the document, or nothing in it, enters nothing. A looser match is no harmless superset:
  converting data can fail on a keyword the target lacks. Entering runs to a fixpoint (refs inside an
  entered keyword can enter others), matched via rolling hashes so it stays linear. Rejected: converting
  every unknown keyword (OpenAPI `x-*` holds arbitrary data; rewriting it or failing OpenAPI 3.0 on an `$id`
  in it would change documents no validator reads as schemas). The decision is deferred to the end of the
  walk, so a document with no unknown keyword stays at one walk; buffering refs until the first unknown
  keyword measured no gain, so refs are indexed as they come.
- **`inline_subschema` rewrites refs inside the unknown keywords a ref enters**, by the same rule
  (`inlined_unknown_keywords`), since the registry follows them. Inside, keywords are read for both readers
  (the 2020-12 model and the target document): a keyword either dialect walks for schemas is walked, the target
  reading it under the name the conversion writes it as. 2020-12's `prefixItems` is the `items` of drafts 4 to
  2019-09, one schema or a list, so a `prefixItems` written as one schema (invalid 2020-12, no schema to the
  model) is walked too; the converter and the ref-tail walk share this reading (`subschema_position`). So refs in
  OpenAPI 3.0's `example` are rewritten, which changes data in the 3.0 document but no verdict, and the model
  needs it. A keyword is data or unknown by the document's reading: one the model defines but the target lacks is
  unknown there, so on draft 4 the model's `examples` is entered and its refs rewritten like any unknown
  keyword's, in the converted document and when inlined. A `$ref` in data (`default`, an `x-` value no ref
  enters) stays as written. Rejected: rewriting every `$ref` under every unknown keyword (rewrites data);
  generating the standalone at the root (no inlining).
- **A value a ref names inside a data keyword is a schema** (`#/examples/0`, `#/$defs/H/enum/0`), since the
  registry reads a ref's target as a schema whatever holds it, so its refs are rewritten like any schema's: into
  the hoisted entries when inlined, through moved keywords (`$defs` to `definitions`) in the converted document.
  Only that value is entered (`RefPointers::add_data_keyword`), never the whole keyword: the rest of `examples`,
  `enum`, `const` or `default` stays data and is left as written. In any other keyword, a ref through an object
  with an id enters that object instead, whole, as the registry does (`data_schema_depth`). Inside the value,
  keywords are read as inside a schema of an entered unknown keyword. The walks register a data keyword only when
  its value is an object or a list holding one (or a list), so documents without such data pay nothing.
  A data keyword inside an entered unknown keyword or a named value is read once that value is entered, by
  both walks, so a value a ref names there is entered too. The converter leaves a named value as written: a
  ref through a `$defs` inside it follows it as written, and a `$anchor` inside it names nothing below
  2019-09, so a ref to its name is `RefToInertAnchor`. On draft 4 and OpenAPI 3.0, `const` is a one-value
  `enum`, so a ref to `const` names `enum/0`, or `allOf/i/enum/0` beside a non-empty `enum`, which keeps its
  members so a ref into it is unchanged. OpenAPI 3.0 splits a schema of several types into an `anyOf` of
  copies, one per type (each keyword ignores the other types), so a ref into it names the same keyword in
  branch 0 (`dialect::splits_types`, shared by the converter and the ref-tail walk); on OpenAPI 3.0 every
  pointer is followed, since a split can sit anywhere along it. Rejected: reporting a ref into a split schema
  (branch 0 is exact), and a branch per type picked by the named value (the copies are equal).
  Rejected: narrowing the `enum` to the value (a ref to `enum/1` would dangle or name another value) and
  reporting `const` beside `enum` as an error (both are common). Rejected: copying the named value into a new
  definition and pointing the ref there (a ref from outside the document would still name the old place).
  The OpenAPI input reader does hoist a copy (*`OpenAPI` input*): there the refs are rewritten before parsing,
  so every ref that names the value is known, and the input must keep the data byte for byte.

#### Draft 5 and draft 3

- **Draft 5 is written as draft 4.** Draft 5 has draft 4's keywords and published no metaschema, so a draft-05 target
  writes the draft-04 document byte for byte, `$schema` `http://json-schema.org/draft-04/schema#` included.
  Errors name `Draft05`. Rejected: a draft-05 `$schema` URI (no metaschema answers it, so no validator reads
  it).
- **A draft-3 schema given to the generator** (a type's `json_schema()` that names draft 3, or a body that
  carries the parser's mark) is first spelled in draft 4's keywords, and the draft 4 keywords it wrote, which
  draft 3 ignores, are dropped (`draft3::read_as_draft4`): the generator's own model has draft 4's. A root body
  that names draft 3 is read as any older draft's, which follows its refs.
  A `$ref` by JSON Pointer into a keyword respelled or dropped there (`#/extends/0`, `#/allOf/0`) is an
  `UnrepresentableKeyword`: it would name nothing, or the schema another keyword puts at that place.
- **Draft 3 rewrites the draft-4 document.** It runs the whole draft-4 conversion, then one pass
  (`draft_03.rs`, explicit stack) over the draft-4 JSON. What it writes uses only keywords draft 3 defines, so
  it reads back the same with the default settings: equal entries of a `type` or `disallow` are made
  distinct, and an exclusive bound without its bound is dropped ([Draft 3](#draft-3)). Its tests read it
  back through a test-only translator into draft 4 (the parser's own reading is in [Draft 3](#draft-3)):
  the draft-03 metaschema, translated, checks each document (every unit-test golden too), and the
  translated document must accept and reject what the model does.

| Draft 4 | Draft 3 | Why / quirk |
|---|---|---|
| `allOf` | `extends` (an array) | |
| `anyOf` | `type` holding the schemas | a union type: valid against any member |
| `oneOf` | `type` holding the schemas, when no instance can match two branches; else `UnrepresentableKeyword` | the exact form needs every pair negated, quadratic in size |
| `not` | `disallow: [S]` | |
| `type` beside `anyOf` or `oneOf`, or both of those | the last disjunction stays in `type`; each other one is an `extends` entry `{"type": ...}` | one `type` per schema |
| `required: [names]` | `"required": true` on each named property schema | a `$ref` property is wrapped `{"extends": [{"$ref"}], "required": true}`, since draft 3 replaces a schema holding `$ref` with its target |
| a required name with no `properties` entry | an entry: `{"required": true}`, `{"required": true, "disallow": ["any"]}` under `additionalProperties: false`, or `{"required": true, "extends": [{"$ref": ".../additionalProperties"}]}` under a schema there | a `properties` entry takes the name from `additionalProperties`; beside `patternProperties` too: `UnrepresentableKeyword` naming `patternProperties` (which one reads it depends on the patterns) |
| `multipleOf` | `divisibleBy` | |
| `format` `ipv4`, `hostname` | `ip-address`, `host-name` | |
| boolean schema in a moved position | `{}` / `{"disallow": ["any"]}` | |
| `minProperties`, `maxProperties`, `$schema` below the root, a fragment-only `id` | `UnrepresentableKeyword` | draft 3 lacks them (a draft-3 `id` is a URI only) |
| the root's own `$schema` | dropped, then the draft-3 URI written as for any target | |
| `extends`, `disallow`, `divisibleBy` passed through as unknown keywords | `UnrepresentableKeyword` | draft 3 would read them |

- **A `oneOf` is kept only when its branches are disjoint**, judged syntactically pair by pair, each branch
  with its inline `allOf` members: their `type`s do not overlap (`integer` is inside `number`), their `enum`s
  share no value or one's values are outside the other's types, one requires a property the other forbids
  (a `never` schema, or closed `additionalProperties` without it), or both require a property whose schemas
  are disjoint leaves (a tag). A schema holding `$ref` proves nothing, as draft 4 and draft 3 ignore what
  sits beside the `$ref`. The derive's tagged enums all pass; an untagged enum is an `anyOf`.
  Rejected: approximating an overlapping `oneOf` as `anyOf` (accepts instances the model rejects).
- **Refs follow moved schemas.** Each schema the pass moves records its old and new pointer, and every
  same-document pointer `$ref` is remapped by its deepest moved prefix, relative to the resource (`id`) it
  is in. A ref whose target is no schema of the rewritten document, or a ref to another resource whose
  pointer passes through `allOf`, `anyOf`, `oneOf` or `not`, is an error.
- **A `$ref` to a required property's own schema points past the mark.** Draft 3 replaces a schema holding
  `$ref` with its target, so a ref to `#/properties/a` would carry `"required": true` along. When some ref of
  the document ends with a marked property's pointer, or the schema has a URI `id` and some ref names a URI,
  that schema moves into `{"extends": [S], "required": true}`: a pointer ref then names `.../extends/0`, and a
  URI ref finds the `id`, which moved with it. The check resolves no ref against its base URI, so it may wrap
  a schema no ref reaches; the wrapped form is exact all the same. Rejected: hoisting an unmarked
  copy into `definitions` (it duplicates the schema and any `id` in it).

#### Writing drafts 0 to 2

- **A schema of drafts 0 to 2 given to the generator** is first read as draft 3 (`before_draft3.rs`), then goes
  the way of a draft-3 one ([above](#draft-5-and-draft-3)). `optional`, its own or inherited, becomes the
  parent's `required`, a member's `requires` the object's `dependencies`, and a delimited fragment a JSON
  Pointer. What draft 3 cannot hold is an error, except `contentEncoding`, an annotation, which is left
  out. A `$ref` that names nothing in its own draft but would in draft 3 (`#/definitions/A`) is an
  `InvalidSchema`, as the document would resolve it. Rejected: reading it straight into draft 4, which needs
  every one of draft 3's rewrites a second time.
- **Drafts 0 to 2 are the draft-3 pass with a different spelling.** The same pass (`draft_03.rs`) takes
  the draft as a parameter. Draft 0 and draft 1 differ only in wording; draft 2 adds `divisibleBy` and
  `uniqueItems` and drops `maxDecimal`. Their tests read each document back with the loader
  ([Drafts 0 to 2](#drafts-0-to-2)): each draft's official metaschema checks every golden, and the read-back
  document must accept and reject what the model does.

| Draft 4 | Drafts 0 to 2 | Why / quirk |
|---|---|---|
| a property `required` does not name | `"optional": true` on its schema | a property is required by default ([draft-02 §5.4](https://datatracker.ietf.org/doc/html/draft-zyp-json-schema-02#section-5.4)); a `$ref` property is wrapped in `extends`, as in draft 3 |
| `dependencies: {"a": ["b"]}` | `"requires": "b"` on `properties/a` | §5.6: a string names a property the instance must also have |
| `dependencies: {"a": ["b", "c"]}` | `"requires": {"properties": {"b": {}, "c": {}}}` | a schema the containing instance must match; its properties are required by default |
| `dependencies: {"a": [names]}` with a name that is no string | `UnrepresentableKeyword` naming `dependencies` | |
| `dependencies: {"a": S}` | `"requires": S` | a ref to `#/dependencies/a` follows it to `properties/a/requires` |
| a dependency of a name with no `properties` entry | an entry, as for a required name | `requires` lives on the property's schema |
| `exclusiveMinimum: true`, `exclusiveMaximum: true` | `minimumCanEqual: false`, `maximumCanEqual: false` | §5.9, §5.10; written beside its bound only, as draft 4 ignores an exclusive flag with no bound |
| `multipleOf: 10^-n` | drafts 0, 1: `maxDecimal: n`; draft 2: `divisibleBy` | read from the number's decimal text by value, so `0.01` is 2 places and `10e-1` is 0; any other divisor in drafts 0, 1: `UnrepresentableKeyword` |
| `uniqueItems: true` | draft 2: kept; drafts 0, 1: `UnrepresentableKeyword` | `false` is dropped |
| `not: {}`, `not: {"type": T}` | `disallow: ["any"]`, `disallow: T` | the metaschemas allow only type names in `disallow`; annotations beside the types (`title`, `description`, `default`, `examples`, `$comment`) are ignored; any other `not`: `UnrepresentableKeyword` |
| `additionalItems` beside an `items` array | `additionalProperties`, where that changes nothing | in these drafts `additionalProperties` also checks a tuple's extra items (§5.3): kept when both say the same, moved when the schema is `type: "array"` alone (where draft 4's `additionalProperties` checks nothing and is dropped), dropped when it is `type: "object"` alone, else `UnrepresentableKeyword` naming the one that constrains |
| `patternProperties` (non-empty), `minProperties`, `maxProperties` | `UnrepresentableKeyword` | these drafts lack them; an empty `patternProperties` is dropped |
| `$ref: "#/definitions/A"` | drafts 0, 1: `#definitions.A`; draft 2: `#definitions/A` | dot- and slash-delimited fragment resolution, the hyper-schema default; a delimiter inside a name is percent-encoded; a pointer through an empty name: `UnrepresentableKeyword` |
| a `$ref` to another document with a non-empty fragment | `UnrepresentableKeyword` | its document's fragment resolution is unknown |
| `format` `ipv4` | `ip-address` | `hostname` stays (no host-name format before draft 3) |
| `$schema` | `http://json-schema.org/draft-0N/hyper-schema#` | the hyper-schema defines `$ref` (its `full` link) and `id` |
| unknown keywords these drafts read (`extends`, `disallow`, `optional`, `requires`, `minimumCanEqual`, `maximumCanEqual`, `maxDecimal` in 0, 1, `divisibleBy` in 2, and the hyper-schema's `links`, `fragmentResolution`, `root`, `readonly`, `pathStart`, `mediaType`, `alternate`) | `UnrepresentableKeyword` | they would change the meaning |

- **The hyper-schema URI, not the core one.** Rejected: `draft-0N/schema#`. That schema does not define
  `$ref` or `id` (only the hyper-schema's links do). `SpecVersion::from_schema_uri` reads both.
- **The draft-2 fragment has no leading slash.** Draft 2 §6.2.1 and §6.2.2 resolve `#definitions/A` from the
  root, property name by property name. Rejected: `#/definitions/A`, which reads as an empty first name there.
- **A `$ref` to a property's own schema points past `optional` and `requires`,** as in draft 3: the schema
  moves into `{"extends": [S], "optional": true, "requires": ...}` and the ref to `#properties.a.extends.0`
  (draft 2: `#properties/a/extends/0`).

#### Errors, never approximations

Every construct the target cannot express is `UnrepresentableKeyword { dialect, keyword, pointer }`, all
collected, the schema left unconverted there. A lossy schema silently accepts or rejects wrong instances, so
approximations (`unevaluatedProperties` dropped, `Option<$ref>` as `allOf` + `nullable`, a `null`-only type
as `nullable` alone) are rejected; the one exception is `integer` on OpenAPI 3.0 ([Conversions](#conversions)).
Notable cases: `unevaluatedItems` before 2019-09, `unevaluatedProperties`
on OpenAPI 3.0 and wherever drafts 4-7 have no exact form (see below); in OpenAPI 3.0 every key that is neither its Schema Object's nor `x-` (3.0 forbids them;
the drafts ignore unknown keywords, so there they pass through). A field of type `Option<T>` is optional,
not nullable, so it stays a plain `$ref`.

#### `unevaluatedProperties` on drafts 4-7

Drafts 4-7 lack the keyword, but its verdict can be written exactly in most documents the derive emits (a
`deny_unknown_fields` parent closing over flattened enums and `Option` parts), so before the conversion
(`unevaluated_properties::distribute`) each schema `S` with `unevaluatedProperties: U` is rewritten. What the
in-place subschemas evaluate is collected per *condition*: a set of subschemas that must pass for their
annotations to count ([2020-12 core §11.3](https://json-schema.org/draft/2020-12/json-schema-core#section-11.3)
drops a failing subschema's). `allOf` and `$ref` add none, each `anyOf` / `oneOf` branch adds itself, `then`
adds `if`, `else` adds `{"not": if}`, a `dependentSchemas` entry adds `{"required": [k]}`, and `not` evaluates
nothing. The rewrite only has to be exact when the rest of `S` passes, which makes every `allOf` part pass:

| Input (2020-12) | Draft 7 output |
|---|---|
| `{"properties": {"a": {}}, "allOf": [{"properties": {"b": {}}}], "unevaluatedProperties": false}` | `{"properties": {"a": {}, "b": true}, "allOf": [...], "additionalProperties": false}` |
| `{"oneOf": [{"properties": {"b": {}}, "required": ["b"]}, ...], "unevaluatedProperties": false}` | `{"properties": {"b": true, ...}, "oneOf": [...], "additionalProperties": false, "allOf": [{"anyOf": [{"$ref": "#/oneOf/0"}, {"properties": {"b": false}}]}, ...]}` |
| a branch with `additionalProperties` (it evaluates every key) | the `additionalProperties: U` check moves into `{"anyOf": [{"$ref": <branch>}, <check>]}` |
| `U` is `true` or `{}`, or `S` has `additionalProperties` | the keyword is removed |

- Keys evaluated unconditionally join `S`'s `properties` / `patternProperties` as `true`, and `U` becomes
  `S`'s `additionalProperties`. A key only some conditions evaluate is exempt there too, and gets one check
  per distinct set of conditions: `{"anyOf": [<each condition>, {"properties": {<keys>: U}}]}`, so it must
  match `U` unless a subschema that evaluates it passes.
- A condition is a `$ref` to the subschema where it is (a branch that is only a `$ref` is named by that ref):
  a pointer, so nothing is copied and recursive definitions stay finite. The refs are written against the
  2020-12 document, and the ref-tail rewrite maps them with the others.
- Output size grows with the number of distinct sets of conditions a property is evaluated under, not
  with the number of paths to it. A document whose branches nest deeply can still produce large output.
  Time is bounded by the schemas reached times the condition sets each is reached under. Each
  `(schema, conditions)` pair is visited once, and a separate walk reads each schema once to find
  in-place `$ref` cycles. A chain of definitions that each apply the next twice through `allOf` costs
  linear time, not `2^n`.
- Kept as an error (no exact form found): a condition-dependent `patternProperties`, a `$ref` that is not a
  same-resource JSON Pointer (an anchor, a URI), `$dynamicRef` / `$recursiveRef`, an in-place `$ref` cycle, a
  nested resource (`$id`, `$schema`) on the way, a ref anywhere in the document that points into or through
  an `unevaluatedProperties` (this keeps the keyword in every schema of the document, since rewriting any
  of them could break that ref), a property name the pattern engine cannot decide against a static
  pattern, and a `U` that
  declares an identifier or anchor or holds another `unevaluatedProperties` (it is copied). OpenAPI 3.0 always
  reports it. Rejected: copying the parent's properties and closure into each branch, which is not
  exact for `anyOf` (several passing branches evaluate the union of their keys) or `oneOf` (copying the
  parent into each branch changes which branches pass).

Annotation-only keywords a draft ignores without losing an assertion (`$comment`, `deprecated`, `examples`,
`readOnly`, `writeOnly`, `contentEncoding`, `contentMediaType`) are kept on drafts 4-7 rather than
reported. **Content keywords in draft 7:** draft-07 validation §8 lets an implementation assert them, where
2020-12 only annotates, so an asserting draft-7 validator (ours by default, see [Content](#content)) can
reject what the 2020-12 form accepts. They are kept anyway: same keyword, same value, the difference is an
implementation option, and refusing would make every hand-written schema with a content keyword unusable for
draft 7. The derive emits none of them.

#### Settings

- **`definitions_path`** applies to the document root only; resource scopes keep their dialect's own
  container. Refs are written `#<path>/<name>` during name assignment, so no second walk. A first token that
  is a keyword is rejected (it would collide with schema semantics). An existing object at the path is merged
  into, never replaced. A resource outside `$defs` / `definitions` is `ResourceOutsideDefinitions`: a
  `$ref` by `$id` cannot find a resource that is not a subschema. A non-standard path is written as raw JSON
  (the model has no field for it), so its keys are sorted. Rejected: defaulting 2020-12 to `/definitions`.
- **`inline_subschemas`** writes a named type's body at each use. A recursive reference keeps its `$ref` and
  definition; hoisted hand-written `$defs` stay definitions; `$id` resources are never inlined (their
  identity is their URI). A non-recursive body is cached by `schema_id` per scope, so it is built once.
- **`meta_schema`** is written only on the root, by the generator rather than the derive, so every root
  gets one. OpenAPI documents get none from `FollowDialect` (they declare their dialect elsewhere); a custom
  URI must be absolute.
- **`number_formats`** is written only by `json_schema_with` (a standalone number `json_schema()` has no
  generator). In the OpenAPI mapping `u64` has no format: OpenAPI defines no unsigned 64-bit one.
- **`untagged_enum_variant_titles`** gives each untagged branch the variant's serde name as `title`, for tools
  that name a union's members after it. The JSON does not hold the name, so it is off by default. A branch
  that has a title keeps it. A branch that is a `$ref` gets the title beside it.
- **`additional_properties`** decides whether derived objects accept unknown keys. Serde accepts them, so the
  default does. `Deny` closes every object: see
  [Closing every object](#closing-every-object). It is an enum in an `Option`, so another policy can join it.
- **`contract`** decides whether the schema describes what serde reads (the default) or what it writes: see
  [The serialize contract](#the-serialize-contract).
- **`validation_attributes`** reads the rules of the `validator` and `garde` crates. Serde does not run them, so the
  default leaves them out: see [Validation attributes](#validation-attributes).

#### Transforms

schemars' `Transform`, for output tools need in a shape the spec does not require.

- **A transform rewrites JSON** (`transform::Transform`, `fn transform(&mut self, &mut Value)`; any
  `FnMut(&mut Value)` is one). The output in a target dialect is JSON, not the model, so a transform must see
  JSON to see what is written. `transform_subschemas` reaches the direct subschemas by keyword name across
  every dialect, the names read from the dialects' keyword tables (draft 3's `disallow` and schemas in
  `type`, and drafts 0 to 2's `requires` included) so the list cannot drift from them; `RecursiveTransform` walks the whole tree (explicit stack, outermost first, so it walks
  what the transform just wrote).
- **`ReverseCodeGenSettings::transforms` run after the target-dialect conversion**, in order, each once on
  the root (its definitions taken out) and once on each definition, whatever the definitions path
  (`/$defs`, `/definitions`, `/components/schemas`, a custom one), down through the definitions a schema
  resource holds at that path inside it. The definitions come out so the root's
  pass does not see them as siblings and no definition is rewritten twice. They change `to_value()` and
  `Serialize`; `schema()` stays the exact 2020-12 model the types define. None by default, and the default
  path skips the step: no clone, no walk. Rejected: running them before the conversion, on the model, as
  then they could not see or fix what the conversion writes (`definitions`, `nullable`, draft 4's bounds),
  and the model cannot hold another dialect's shapes. schemars runs them once on the whole document, so they
  miss `components/schemas`.
- **`#[json_schema(transform = expr)]`** on a struct, newtype, enum or named field runs `expr` on that
  schema as the derive builds it, after every other key; `expr` is any expression whose value is a
  `Transform` (a function path, a closure, a built-in), never a string (an error that names the expression
  form). It is a 2020-12 schema then, before the conversion, so the conversion still writes the result
  exactly; refs to other types are `$ref`s to definitions not yet named. The schema is written as JSON,
  transformed and read back; a result that is not a schema object is `InvalidSchema` and the schema stays.
  Not on variants or tuple fields: their schemas are parts the enum builds, not a schema of their own. Not
  on a `#[serde(flatten)]` field either (an error in the derive, the CLI and the playground): its keys
  merge into the enclosing object, so there is no schema of the field's own to rewrite.
- **Built-ins keep the schema valid in the dialect it is written in**, so each suits every target:
  `RemoveRefSiblings` (`$ref` with siblings into its own `allOf` entry), `ReplaceBoolSchemas`
  (`true` / `false` as `{}` / `{"not": {}}`; `skip_additional_properties` keeps a boolean
  `additionalProperties` but still rewrites an object one), `ReplaceConstValue` (`const` as a one-value
  `enum`, into an `allOf` entry beside an existing `enum` so both still hold; schemars overwrites it) and
  `RestrictFormats` (drops each `format` not allowed; `defined_by(SpecVersion)` allows the formats that
  draft defines, since a definition carries no `$schema` to infer them from).
- **Dropped: the built-ins that only turn one dialect into another**, which the target dialect does exactly:
  `ReplacePrefixItems` (draft-07 and 2019-09 targets write `items` / `additionalItems`; on 2020-12 it
  changes what `items` means), `ReplaceUnevaluatedProperties` (drafts 4 to 7 distribute
  `unevaluatedProperties` exactly; schemars' version approximates), `AddNullable` and `SetSingleExample`
  (`nullable` and `example` are OpenAPI 3.0 keywords, which the OpenAPI 3.0 target writes).
- **The CLI's `--rcgs-transform` offers the built-ins without parameters** (`remove-ref-siblings`,
  `replace-bool-schemas`, `replace-const-value`), repeatable and run in order. `RestrictFormats` needs a format
  list, and a custom transform is Rust code; both stay library-only.
- **`from_rust` reports `#[json_schema(transform = expr)]`** at the expression, as it does `schema_with`:
  the expression is Rust code only compiled code can run, and a schema written without it would be wrong
  without saying so.

### Required, optional and nullable fields

- A field of type `Option<T>` is optional with `T`'s schema: the derive strips that one `Option`, because an
  absent key and `None` are the same value to serde with `skip_serializing_if`. A field serde reads with
  `deserialize_with` or `with` and no default is required, so it is not stripped (see
  [Serde contract](#serde-contract)). Everywhere else
  `Option<T>` means **nullable**: `null` joins `T`'s type set when `T` constrains only by `type` (a `$ref`,
  `enum`, `const`, `allOf`, `anyOf` or `oneOf` would still reject `null`), `{}` stays as is, anything else
  becomes `anyOf: [T, {"type": "null"}]`.
- `json_schema_rs::Nullable<T>` (what forward codegen emits for an optional nullable property) is optional
  and nullable. `#[json_schema(required)]` on an `Option<T>` field keeps the `Option`: required and
  nullable (codegen pairs it with `deserialize_with = "Option::deserialize"` so a missing key fails).
- **The type says whether a field may be absent** (`ToJsonSchema::READS_ABSENT`), as serde asks it: an
  `Option`, a `Nullable`, a `Box` of one, an alias to one, and a `transparent`, `from` or `try_from` type that
  reads as one. A newtype struct over an `Option` is required. Only a field type written `Option` is stripped;
  the others are optional and nullable. A hand-written impl sets the constant when its `Deserialize` reads an
  `Option`.
  - A field with `#[json_schema(with)]` or `schema_with` may have a type without `ToJsonSchema`, so its type's
    name decides, through std's wrappers (`Rc<Option<T>>`, `Cell<Option<T>>`).
  - `try_from` follows its source type; a conversion that rejects `None` is not modelled.
  - A `transparent`, `from` or `try_from` type that holds only itself (`struct T(Box<T>)`) has no value and is
    a compile error (a constant that needs itself).
  - Rejected: matching names alone (misses aliases and user types), and running the type's `Deserialize`
    while generating the schema (runs user code and compiles more of it).

### Serde contract

By default the derived schema describes exactly what serde's derived `Deserialize` accepts, so a type moves from
schemars by changing only the derive name, and the schema accepts the type's own serialized output. Every
serde attribute that changes accepted JSON is read, in its `deserialize = ...` form where it has one; `into`
and `serialize_with` change only output and count only in
[the serialize contract](#the-serialize-contract); `remote` is not modelled. Names follow serde's
eight `rename_all` rules character for character (`rename_rule.rs`), `r#` stripped; an unknown rule is a
compile error. Errors serde would raise only at run time (an internally tagged tuple variant) are compile
errors at the attribute.

- **`deserialize_with` / `with`**: serde does not ask the type about a missing key (an `Option` or
  `Nullable` too), so the field is required unless it has a default. The function decides what it accepts,
  so the field has its type's schema, read as the function delegating to the type's `Deserialize`. A
  required `Option<T>` field keeps its `Option` (nullable), as `#[json_schema(required)]` does: no absent key
  stands for `None`. With a default it is stripped like any optional `Option` field, so generated code
  (`default, deserialize_with = "json_schema_rs::integer::deserialize"`) gives its source schema back. The
  schema then rejects `null`, which serde reads as `None`: the optional `Option` field's known divergence.
- **`transparent`** is a named newtype of its read field with the container's constraints on top, which
  codegen's constrained newtypes need. The read field is the one serde_derive's `check_transparent` picks:
  not skipped, no field-level `default`, not a `PhantomData` (by its last path segment, as serde matches
  it). A container `default` gives no field a default there, so it changes nothing. Where no field or more
  than one qualifies, serde's `Deserialize` derive rejects the type itself, but a type that only derives
  `Serialize` is valid, so the derive reads the first field that is not skipped; it errors only when every
  field is skipped. **`from` / `try_from`** give the source type's schema with nothing of the container on
  top. Such a type has no definition of its own, unless it holds itself with no named type
  on the way (`from = "Vec<Self>"`): then it has one, named after it, and the recursion is a `$ref` to it.
  Where several such types hold each other, only the first one met again has a definition.
  Rejected: a definition for every such type, which would add one to schemas that need none. Flattened, such
  a type (`from = "Option<Box<Self>>"`) accepts no object: serde calls itself without end on every one.
- **`alias`:** serde reads a field from any of its names and rejects a second as a duplicate field. So each
  alias is a property with the field's schema, and an `allOf` part enforces at most one name: `oneOf` of
  `required` per name for a required field, `not anyOf` of every pair for an optional one. The parts check
  presence only and evaluate no property, so they never force `unevaluatedProperties`. A variant alias joins
  the tag's `enum`; an aliased externally tagged variant with payload is a `oneOf` of one single-key object
  per name.
- **`skip` in tuples:** a tuple struct or tuple variant is an array of exactly the fields serde reads, so a
  field marked `skip` or `skip_deserializing` takes no element (every field skipped: an empty array), as a
  skipped named field takes no property. `skip_serializing` alone keeps its element, as serde reads it.
  A newtype struct reads its one field whatever its attributes, as serde does. A newtype variant whose field
  is skipped reads as a unit variant (serde_derive's `effective_style`), except adjacently tagged, where
  serde reads an absent content as the field's type (optional for an `Option`, required otherwise), and a
  present content must be `null`.
  An internally tagged tuple variant is still an error by its declared field count, as in serde.
- **`default` in tuples:** serde reads a tuple's elements in order and, once the array runs out, fills in
  each remaining field from its default (the field's `default`, or the tuple struct's) or rejects the
  array. So `minItems` is one past the last read field without a default (`0` under a container
  `default`), and `maxItems` stays the number of read fields. serde_derive allows a default before a field
  without one only in a tuple variant; nothing may be left out there. A newtype reads its field's value,
  never an array, so a default there changes nothing.
- `#[json_schema(with = "Type")]` and `schema_with = "path"` mirror schemars' attributes of the same names.

### Std types

Every std type serde reads has a `ToJsonSchema` impl whose schema matches what `serde_json` reads and
writes, so a derive holding any of them compiles.

| Type | Schema |
|---|---|
| `isize`, `usize` | an integer in the type's range on the build target |
| `i128`, `u128` | an integer in the type's range; under the buffered reader and in a flattened map nothing, since serde's `Content` holds no 128-bit integer |
| `NonZero*` | the integer's schema without `0`: `minimum: 1` when unsigned, `not: {const: 0}` when signed |
| `char` | a string of exactly one character (`minLength` = `maxLength` = 1) |
| `(T0, ..., T15)` | an array of one item per element (`prefixItems`), as a tuple struct |
| `[T; N]` | an array of `T` with `minItems` = `maxItems` = `N`; `[T; 0]` is `maxItems: 0` alone |
| `[T]`, `VecDeque`, `LinkedList`, `BinaryHeap` | an array of `T`, as `Vec<T>` |
| `str`, `Path`, `PathBuf`, `SocketAddr`, `SocketAddrV4`, `SocketAddrV6` | any string |
| `IpAddr` | a string matching `format` `ipv4` or `ipv6` |
| `Box`, `Rc`, `Arc`, `Cow`, `Cell`, `RefCell`, `Mutex`, `RwLock`, `Wrapping`, `Reverse` | what they hold, flattened and absent alike |
| `Duration` | `{"secs": u64, "nanos": u32}`, both required, no other key |
| `&T`, `&mut T` | what they point to |
| `rc::Weak`, `sync::Weak` | what `Option<T>` reads (serde reads `null` or a value as a dropped `Weak`), absent alike |
| `AtomicBool`, `AtomicI*`, `AtomicU*` | what they hold, on targets with the atomic |
| `PhantomData` | `null`, as a unit struct |
| `Result<T, E>` | `{"Ok": T}` or `{"Err": E}`, as an externally tagged enum, flattened alike |
| `Bound<T>` | `"Unbounded"`, `{"Included": T}` or `{"Excluded": T}` |
| `Range`, `RangeInclusive` | `{"start": T, "end": T}`; `RangeFrom` `{"start"}`, `RangeTo` `{"end"}`; required, no other key |
| `SystemTime` | `{"secs_since_epoch": u64, "nanos_since_epoch": u32}`, both required, no other key |
| `OsString`, `OsStr` | `{"Unix": [u8]}` on Unix, `{"Windows": [u16]}` on Windows: the one variant the build reads |
| `CString`, `CStr` | a string or an array of bytes, without NUL |
| `Saturating<T>` | any integer from `i64::MIN` to `u64::MAX` (serde clamps it); `Saturating<i128>`, `Saturating<u128>` the inner type |

Decisions:

- **Arrays** use `items` with equal `minItems` and `maxItems` rather than one `prefixItems` entry per index: the
  same set of instances, a schema that does not grow with `N`, and one every draft and OpenAPI 3.0 reads.
- **Tuples** reuse the tuple-struct schema, so on OpenAPI 3.0, which has no positional arrays, they are
  unrepresentable like tuple structs.
- **Socket addresses** are any string: JSON Schema has no format for one, and a pattern copying Rust's parser
  would only approximate it.
- **`Duration`** is the object serde writes. serde also reads `[secs, nanos]`, left out as for every struct
  (see *Buffered struct variants*). The schema accepts a `secs` near `u64::MAX` whose `nanos` carry past it,
  which serde rejects as an overflow.
- **Ranges, `SystemTime`** are closed objects, as `Duration`, and leave out the array serde also reads.
  `SystemTime` accepts offsets past the platform's range, which serde rejects as an overflow.
- **`OsString`** follows the build target: a schema made on Unix rejects the `Windows` variant serde on
  Unix rejects too.
- **`Saturating`** of a 64-bit or narrower integer reads every integer `serde_json` holds and clamps it, so
  its schema is the `i64`-to-`u64` range, not the inner type's.
- **`Weak`** reads like `Option<T>`, so a `Weak` field may be absent.

### Third-party types

Each optional feature (off by default, no dependency in the default build) adds `ToJsonSchema` for a crate's
types. The names follow schemars' without the version suffix: `schemars/rust_decimal1` is `rust_decimal`,
`chrono04` is `chrono`, `url2` is `url`, and so on, with no change to the derive. Each schema matches what the
crate's serde impl reads and writes with its default features.

| Feature | Type | Schema |
|---|---|---|
| `chrono` | `DateTime<Tz>`, `NaiveDate` | `format` `date-time`, `date` |
| `chrono` | `NaiveDateTime`, `NaiveTime` | any string |
| `chrono` | `Weekday`, `Month` | a pattern of the names chrono parses: the first three letters or the whole name, any ASCII case |
| `chrono` | `TimeDelta` | `[seconds, nanoseconds]`: seconds in chrono's range, nanoseconds `0..=999_999_999` |
| `jiff` | `Timestamp`, `ZonedDateTime`, `Span`, `SignedDuration`, `civil::{Date, Time, DateTime, ISOWeekDate}` | any string |
| `url` | `Url` | any string |
| `rust_decimal`, `bigdecimal` | `Decimal`, `BigDecimal` | a number or a string |
| (none) | `semver::Version` | semver.org's pattern |
| (none) | `semver::VersionReq`, `Comparator` | any string |
| `bytes` | `Bytes`, `BytesMut` | an array of bytes or a string |
| `smallvec` | `SmallVec<A>` | an array of `A::Item` |
| `arrayvec` | `ArrayVec<T, CAP>`, `ArrayString<CAP>` | an array of `T` with `maxItems: CAP`; a string with `maxLength: CAP` |
| `either` | `Either<L, R>` | `{"Left": L}` or `{"Right": R}` |
| `smol_str` | `SmolStr` | any string |
| `raw_value` | `serde_json::value::RawValue` | any value |
| `uuid`, `indexmap` | `Uuid`, `IndexMap`, `IndexSet` | as before |

Decisions:

- **`format` only where exact.** `Url::parse` follows WHATWG, which takes strings RFC 3986's `uri` rejects
  (`https://example.com/a b`), so `Url` is any string. chrono's naive types and jiff's parsers take more than
  any format names, so they are strings too.
- **Decimals** are a number or a string with no pattern: both crates read integers, floats and strings
  (with their own digit and exponent grammar), and write a string. Their `serde-str`, `serde-float` and
  string-only features change that form; the schema follows the default. Under `arbitrary-precision`,
  `serde_json` hands `rust_decimal` any number beyond `i64`/`u64` integers as a map it rejects (unless its
  `serde-arbitrary-precision` feature is on), so there `Decimal` is an integer in that range or a string.
  Three gaps follow. The schema allows `-0` there, which `Decimal` rejects. A `rust_decimal` with its own
  `serde-arbitrary-precision` feature (turned on by the user) also takes `12.5`, which the schema rejects.
  The branch keys on this crate's `arbitrary-precision` feature, not `serde_json`'s, so another crate that
  enables `serde_json/arbitrary_precision` leaves the schema number-or-string while `serde_json` hands
  `Decimal` maps.
- **`jiff`** targets jiff 1.x, while schemars' `jiff02` targets jiff 0.2, so a project on jiff 0.2 cannot
  move from schemars unchanged.
- **`raw_value`** keeps schemars' feature name rather than the repo's kebab-case (`arbitrary-precision`,
  `linear-regex`), so that moving from schemars changes no feature line; it is also the name of
  `serde_json`'s own feature, which it turns on.
- **`semver`** is already a dependency, so its impls need no feature. The pattern is semver.org's, which the
  strict parser follows; it does not say that each number fits in a `u64`.
- **`TimeDelta`** at chrono's extreme seconds takes only part of a second's nanoseconds; the schema does not
  say so.
- **`ArrayString<CAP>`** limits UTF-8 bytes; `maxLength` counts characters, so the schema rejects only what
  serde rejects but takes some strings over `CAP` bytes. `ArrayString<3>` with "ééé" (6 bytes) is
  accepted by the schema and rejected by serde; a test pins it.
- **The CLI** needs none of these features: `generate json-schema` reads source text, and
  [`from_rust`](#schema-from-rust-source-from_rust) knows every one of these types whether or not its feature
  is on.
- **Map keys** come from the `ToJsonSchemaKey` trait, which says which property names serde reads as the key
  type (`KeyNames`). `String`, `Box<str>`, `Cow<str>`, `Rc<str>` and `Arc<str>` read any name, so the map
  is `additionalProperties: V`. The integers read a JSON integer in their range (no `+`, no leading zero, no
  fraction or exponent; `-0` only for `i128`, whose reader takes it as `0`), `bool` reads `true` and `false`,
  and `char` one character. Those maps are `patternProperties: {pattern: V}` with
  `additionalProperties: false`, rather than `propertyNames`, which draft 4 lacks; OpenAPI 3.0 has neither,
  so they are unrepresentable there. The integer pattern lists each digit bound (`u8`:
  `^(?:0|[1-9][0-9]{0,1}|1[0-9]{2}|2[0-4][0-9]|25[0-4]|255)$`).
- **Keys read from a copy**: under the buffered reader and in a flattened map, serde hands each key over as
  a string `Content`, which its integer and `bool` readers reject (`serde-rs/serde#1183`), so such a map
  reads only `{}`: `additionalProperties: {"not": {}}`. `{"not": {}}` rather than `false`, since in a
  flattened part `false` means the part takes no leftover key, not that it rejects them. A `char` key reads
  from a copy as from the text.
- **Known divergences**: the strict reader also stands for an untagged enum's borrowed copy, which it cannot
  tell from the text, so there integer and `bool` keys and 128-bit integers are looser than serde. Without
  `arbitrary_precision` the 128-bit bounds round to `f64`.
  In a flattened map, a 128-bit integer value reads nothing, as serde's borrowed copy has no
  `deserialize_i128`: the schema matches nothing there, as under the buffered reader. An integer map key
  written with a JSON escape (`{"1": true}` for `BTreeMap<u8, bool>`) is rejected by `serde_json`, which
  reads the raw bytes, but the schema sees the name `"1"` and accepts it; no schema can tell the two apart.

### Flattened fields

A `#[serde(flatten)]` field's keys come from the parent object. The derive asks the field type for its inline
body (`json_schema_flattened`), then:

1. a **plain object** (as a derived struct is) merges its properties into the parent and its `required`
   joins the parent's. A required key the parent or an earlier part already takes makes the object reject
   everything (`allOf` gains `{"not": {}}`), since serde never hands that key over. A key an earlier flattened
   field reads but leaves in the buffer (an internally tagged enum's tag) has both fields' schemas, in an
   `allOf` when they differ. A key an earlier `allOf` part takes whenever it is there (an adjacently tagged
   enum's tag and content) is `true`: the later field never sees it and reads its default, so the key holds
   whatever the part accepts. An `Option` part takes its keys the same way, but for an adjacently tagged
   enum's content (`FlattenedKeys::content`): serde reads tag and content in key order, so when the tag comes
   first and serde rejects it, the content stays for the later field, which judges it. That is stricter than
   serde where the tag is one it accepts: with `Option<enum {A(u8), B(String)}>` (tag `t`, content `c`)
   before `{#[serde(default)] c: u8}`, `{"t": "A", "c": "s"}` is read in every order (serde takes the
   content after the tag `A`, or before any tag) but rejected. Rejected: judging the content only beside a
   tag outside the variant names (serde also accepts a variant's index there, so it needs the enum's
   variants in the parent). Only the earlier field's schema applies when the later one may read without the
   key: an `Option` field, or a key a type that flattens one may read through it. Such a type lists the keys
   it always reads (`FlattenedKeys::strict`), as its schema does not say which of them the `Option` reads. Keys
   after an `Option` that names none of its own (a map, a struct that flattens) are not listed, which accepts
   some values serde rejects. An `Option` field (one whose type serde reads as an `Option`: also an alias, and
   a `Box`, newtype, `transparent`, `from` or `try_from` type over one, at any depth)
   requires none of its keys: serde gives `None` on any error (a missing key, a value of the wrong type).
   Its properties merge as `true`, its map value and its checks are dropped, and only a closed object's
   `additionalProperties: false` stays (its keys still join the parent's closure). serde still takes each
   of its keys out of the buffer as it reads it, whatever the outcome, and stops at the first error: a
   value it rejects, or a second name of an aliased field (a duplicate field), so that key and those
   before it are gone and the ones after it stay. A key left is judged
   when the parent is `deny_unknown_fields`, or a later flattened field reads the whole map or takes that
   key too; which keys are left depends on the map's order, so an `allOf` check accepts the object only
   when no order leaves a judged key: none is there, or every key is valid save at most the only judged
   key there (the failing key itself is taken), and no two names of an aliased field are there with a
   judged key besides them (the names are the type's `FlattenedKeys::alias_groups`, less those taken
   before it). For each field, that `not` is of two of its names together with a judged key outside them,
   and of each three of its names holding a judged one, so it grows with the pairs plus the judged keys,
   not with their product. With `Option<{a: u8, c: u8}>`, `{"a": "x"}`
   is read (`None`) and so is `{"c": "x", "z": 1}` beside an enum reading `a` and `z`, while a closed
   parent rejects `{"a": 1, "c": "x"}` (serde leaves `a` when `c` comes first). With
   `Option<{#[serde(alias = "y")] a: u8, b: u8}>`, a closed parent reads `{"a": 1, "y": 1}` (the second
   name is the last key taken) but rejects `{"a": 1, "y": 1, "b": 1}` (`b` stays when both names come
   first). A field of one key never leaves a key, so it needs no check. The check types only keys the
   object names, so it moves up through merged parents like a presence check. It is stricter than serde
   where the judging reader would accept the key left: `{"a": 300, "c": 1}` beside a later
   `BTreeMap<String, u8>` is read in every order (the map reads `c`), but rejected, and so is
   `{"a": 1, "y": 1, "b": 1}` for the aliased struct there. A later flattened `Option` struct that
   takes the key left is such a reader too, also under a closed parent: closed
   `{s: Option<{#[serde(alias = "y")] a, b}>, t: Option<{#[serde(alias = "y", alias = "z", alias = "w")]
   a, b}>}` rejects `{"a": 1, "b": 1, "y": 1}`, which serde reads (`t` takes the `b` that `s` leaves). Rejected: typing the properties whenever a
   later reader may judge them (rejects `{"A": 1, "B": 1}` for `Option<{B: String}>` before
   `enum {A(u8), B(String)}`, which serde reads, as `B` is taken whether or not the struct fails);
   merging as `true` with no check (accepts `{"a": "x", "c": 1}` that a `deny_unknown_fields` parent
   rejects when `a` comes first);
2. a **map** sets the parent's `additionalProperties`. Serde hands a map every key no field and no earlier
   flattened field took, including keys a later part reads too, so when another part may evaluate a key the
   map sees, each map becomes an `allOf` check `{"properties": {<taken before>: true}, "additionalProperties":
   <value>}` and the parent stays open. A struct of only such checks still merges, its checks moving up, so no
   `unevaluatedProperties` is needed and drafts 4-7 keep working. Presence checks (an alias's "one of these
   names" `required` branches) move up the same way, with the parent's keys hidden, so an alias inside a
   flattened map-plus-struct also stays on drafts 4-7;
3. **anything else** (an enum, a struct with its own flatten) becomes an `allOf` part, and a
   `deny_unknown_fields` parent closes itself with `unevaluatedProperties: false`; an `Option` field wraps the
   part as `anyOf: [part, true]`. An `Option` part that takes no key (a struct that flattens, an internally
   tagged or untagged enum) is left out: it always holds, and a parent with such a part judges keys with a
   closure check and map checks, never `unevaluatedProperties`, so what it evaluates is never read. serde
   gives `None` when it rejects, and the parent's schema already judges every key it leaves. Editors lose that
   part's hints; keeping them would copy the part once per set of keys its ancestors take (exponential for
   structs that flatten each other as `Option`s). When the parent's `unevaluatedProperties` judges keys
   (`false`, or a later map's value schema), the `true` becomes branches that evaluate the keys serde takes
   when the part rejects the object and gives `None` (`rejected_takes`), so only the keys serde leaves are
   judged. An adjacently tagged enum takes its tag whenever it is there (`{"properties": {"t": true}}`), and
   its content unless the tag comes first and serde rejects it (`{"properties": {"t": <tags>, "c": true}}`;
   `<tags>` is what serde reads as a tag before the content: a variant name or alias, any string with a
   `#[serde(other)]` variant, or a one-key object of one holding `null` or `{}`). An externally tagged enum
   takes the one variant key there (`{"properties": {<keys>: true}, "oneOf": [{"required": [<key>]}, ...]}`);
   with two or more, the order decides which, so none counts (`{"not": {"oneOf": ...}}`). A key the parent or
   an earlier part takes drops out, but for an earlier `Option` part's adjacently tagged content, which that
   part leaves when it rejects the tag before it. An adjacently tagged enum of one variant is a plain object,
   but an `Option` of it is such a part too, not merged as a struct. Any other part keeps `true`: a reader of
   the whole map takes nothing, and a struct stops at the first key it rejects, so which keys it took depends
   on the order (stricter than serde where such a part takes keys before it fails). A reader of the whole map
   (a struct that flattens, an internally tagged or untagged enum, an untagged variant) that is not
   `deny_unknown_fields` leaves keys it does not read to later fields, and its schema does not close over them
   either, so the parent judges them. A closed reader keeps its closure (see below), and so does an externally
   tagged enum read as a newtype payload (serde_json reads it from a one-key object). A closure that names the
   content an earlier `Option` part may leave (a `deny_unknown_fields` parent's own, without
   `unevaluatedProperties`, or a closed reader's after the part) gains `{"anyOf": [{"properties": {"t":
   <tags>}}, {"not": {"required": ["c"]}}]}`: the content after a tag serde rejects is an unknown key there,
   unless a later field reads it. Like the rest, it assumes the tag comes first (`{"c": 1, "t": "X"}` reads
   but is rejected).

A `deny_unknown_fields` closure carries across these (see [`deny_unknown_fields` across
flatten](#what-a-flattened-part-sees)).

**The type says that it is an `Option`** (`FlattenedKeys::optional`), since the derive sees only how a field's
type is written. A type that holds itself with no struct or enum between (`FlattenedKeys::endless`) is none:
serde never ends on it. A flattened `Nullable` is one: its `Deserialize` is `Option`'s, so it has the
`Option`'s flattened schema and keys, and the same errors (a `deny_unknown_fields` parent with an `Option`
part that takes keys closes with `unevaluatedProperties`, which OpenAPI 3.0 lacks and drafts 4-7 write in
their own form, see [`unevaluatedProperties` on drafts 4-7](#unevaluatedproperties-on-drafts-4-7)). An `Option` of a map leaves the
object `additionalProperties: true`, not just open, so that an `unevaluatedProperties` around it sees the keys
as read. Rejected: an `anyOf: [T, true]` in the
`Option`'s own flattened schema, as an internally tagged payload has that schema too and is never `None`.

A type already being inlined falls back to its `$ref`, so self-flattening terminates. **Why not always
`allOf` + `unevaluatedProperties`:** the merged form is what codegen and readers handle best, works on drafts
4-7, and is what schemars emits for the common case.

A flattened position that is a `$ref` to a whole definition (the `Inlined` body, a hoisted entry, a named
type, by pointer or anchor, following alias chains) reads as that definition's body and merges as above;
a plain body becomes a plain object of `$ref`s to each of its properties, so the parent stays closed with
`additionalProperties` and anchors are declared once. A body with identifiers is copied without them, with
every subschema that carries one becoming a `$ref` into the definition. Rejected: copying the body's
properties into the parent (declares their anchors twice); keeping the `$ref` to the whole body (a closed
body rejects the parent's keys).

#### What a flattened part sees

Serde reads the parent's own fields first and hands a flattened field only the keys left. Which keys a part
takes cannot be read off its schema, so the derive asks the type (`json_schema_flattened_keys`):

- a struct read with `deserialize_struct` takes its fields' keys and aliases; an adjacently tagged enum its
  tag and content; newtype, transparent, `from`, `Box` and `Option` take what they read as;
- an externally tagged enum takes only the **first** of its variant names and aliases present, in key order;
- an internally tagged or untagged enum, an enum with an untagged variant, a map, or a struct that flattens
  takes nothing (it reads a buffered copy).

**Key order (`FlattenKeyOrder`).** When an externally tagged enum may see two of its keys and a later reader
may read one, serde's verdict depends on key order (with `enum E { #[serde(rename = "k")] K(u8), J(u8) }`
beside a struct needing `k`, serde reads `{"J": 1, "k": 1}` and rejects `{"k": 1, "J": 1}` from text). A
schema cannot see key order, so this is a typed error. An earlier reader is none: serde reads the flattened
fields in order, so it has read its keys before the enum takes one (an `Option` reader that fails still
takes keys by order: see [Flattened fields](#flattened-fields)). Nor is a later struct that requires every
key the enum may see: the enum takes one whenever one is there, so serde rejects every order and the object
is `{"not": {}}`. It is conservative: the derive does not compare schemas, so it also reports cases serde
reads either way (`K(u8)`, `J(u8)` before a `BTreeMap<String, u8>`, or an untagged fallback that reads any
map). A parent that ignores unknown keys is no reader: serde reads
the first of the enum's keys and the parent ignores the rest, so the enum's part requires any of its keys
(names and aliases) and types each one present (`{"properties": {"A": ..., "B": ...}, "anyOf":
[{"required": ["A"]}, {"required": ["B"]}]}`). That accepts exactly what serde accepts in every key order:
`{"A": 1, "B": "s"}` is read whichever comes first, `{"A": "s", "B": 1}` never, and `{"A": 1, "B": 1}`
(read only when `A` comes first) is rejected. A `deny_unknown_fields` parent rejects the keys after the
first, so there the part keeps one closed single-key branch per key. The view is rebuilt in the parent, not
in the enum's flattened schema, since an internally tagged newtype variant reuses that schema and serde
reads it there as a value, which takes exactly one key. Rejected: the typed error there too (no struct
could flatten an enum of two variants); an `anyOf` of the variants' branches (accepts `{"A": 1, "B": 1}`,
which serde rejects when `B` comes first); keeping the one-key branches (rejects `{"A": 1, "B": "s"}`,
which serde reads in every order). An enum nested in a flattened struct, or in a variant of a
buffering enum, reads its own copy of the map, so it passes its keys up (with a path such as `p.e` or
`t.V.e`; an internally tagged variant never sees the tag) and is checked against the outer readers. An
`Option` flattened field passes nothing up: serde gives it `None` when its keys do not match, so order
decides only whether it reads. A newtype payload's own first-only keys do not count (serde reads it as a
value, where an externally tagged enum needs exactly one key).

**Hidden keys.** An `allOf` part sees the whole object, so wherever it rejects keys it does not name it must
accept exactly the keys serde hides from it (`K`), and every keyword that sees keys must ignore them: serde
rejects `{"name": "n", "a": "s", "y": 1}` when a flattened untagged enum's closed variant names only `a`, so
the schema must too. Each schema of the part is rewritten to judge an object as it would without `K`, exact
for every object the parent accepts (the parent's required, unaliased keys and an internal tag are always
present there):

- closures (`additionalProperties`, `unevaluatedProperties` other than `true` / `{}`) gain `k: true`
  properties; `propertyNames X` becomes `anyOf: [{enum: K}, X]`; `properties` of a hidden key becomes `true`
  (its value is the parent's);
- a `patternProperties` pattern `p` matching hidden keys becomes `^(?!(?:k1|...)$)[\s\S]*?(?:p)` (compiled
  as the validator does, ECMA-262 with `u`); this needs lookahead, which the `linear-regex` engine refuses;
- `required` of a hidden key can never hold: `allOf` gains `{"not": {}}` (not `false`, which draft 4 lacks;
  appended so no pointer moves). A schema of a copy that holds a reference and declares no identifier, anchor
  or definitions in it becomes `{"not": {}}` whole instead: a failing schema gives no annotations, so nothing
  else in it counts, and the twins its refs would call for are never made (structs that flatten each other
  would make one for each set of keys their ancestors hide). Dependencies triggered by a hidden key go; one
  requiring a hidden key becomes `{"not": {}}` in the same keyword family, so a target that ignores one
  ignores both;
- `minProperties` / `maxProperties` add the count of hidden keys when it is fixed;
  `UnflattenableKeyword` when a hidden key may be absent (an exact count over optional keys needs a branch
  per subset), and for an object-valued `const` or `enum` (compares the whole object).

**Flattened twins.** A `$ref` inside the part to a schema that rejects keys points at a twin definition
`<Name>Flattened`, a copy rewritten with `K`, one per schema and key set (a set, so key order never splits
them), shared by equal uses; the original stays closed where used as a value. A nested flatten twins the
origin with the union of hidden keys. A twin of a schema resource is copied into the part's scope without its
`$id`, its refs to its own definitions pointing at twinned copies. Twins are named after every other
definition, so a user type `CFlattened` keeps its name. Unreached twins, and named types a flattened position
copied or twinned with nothing else referring to them (and no identifier), are not emitted. **Why a twin, not an inline
copy:** a copy repeats the body at every use and never terminates on a self-referring definition. Rejected:
removing the closure (accepts keys serde rejects); leaving the `$ref` to a resource (rejects the parent's
keys) or moving the copy into the resource (changes what other uses see). `UnflattenableReference`: a
resource that cannot be copied exactly (declares an identifier, holds a dynamic ref, has an unresolvable ref,
or is still being built), and a `$dynamicRef` / `$recursiveRef` whose target rejects keys, since its target
depends on where evaluation starts and no twin can stand in.

**A part that reads only its own keys** (an externally or adjacently tagged enum, a `deserialize_struct`
struct) leaves every other key for later fields, so it is rewritten to judge the object **projected onto its
visible keys** `V`: `properties` keep only `V`; `patternProperties` and `additionalProperties` become explicit
entries for visible keys; `propertyNames X` becomes `anyOf: [{not: {enum: V}}, X]`; dependencies triggered
outside `V` go. Every other key is left unevaluated: a `deny_unknown_fields` parent judges it with
`unevaluatedProperties`, and any other parent ignores it, as serde does. `UnflattenableKeyword` for `unevaluatedProperties` without
`additionalProperties` beside a key-evaluating applicator, and for `min/maxProperties`. Rejected: hiding the
keys of later parts too (needs every later reader's keys and still fails beside a map, which reads any key).

**`deny_unknown_fields` across flatten.** Serde rejects every key left in a closed struct's flatten buffer
once its flattened fields have read, and a reader that takes nothing (a map, a struct that flattens, an
internally tagged or untagged enum) leaves every key it read there. A closed type read that way (a closed
struct that flattens; an internally tagged or untagged enum whose every variant is a struct variant of a
closed enum or a closed newtype payload) sees every key no earlier reader took, a later field's included, and
rejects those it does not read. `json_schema_flattened_keys` reports both (`denies`, `closed`), and the
schema rejects what serde rejects:

- a **closed parent** allows only its own keys and those its flattened fields take. When every key it names
  is one of those, and every part takes keys of its own with no map check beside it, its
  `additionalProperties: false` (`unevaluatedProperties: false` with parts) says so. Otherwise an `allOf`
  closure check `{"properties": {<allowed>: true}, "additionalProperties": false}` does and the parent
  stays open, so drafts 4-7 keep working. So a closed parent beside a flattened map is closed, and one
  beside an internally tagged or untagged enum rejects everything;
- a **merged closed reader** adds the same check, allowing the keys taken before it and its own
  properties. Its checks move up through merged parents like a map's; an `Option` field drops them (serde
  gives `None`).

Why a check, not the parent's closure keyword: the merged properties name keys serde still rejects (`a`
of a struct that flattens), and a part or a map check evaluates keys `unevaluatedProperties` would then let
through. Rejected: stating the intended shape (accepts input serde rejects).

#### Closing every object

`AdditionalProperties::Deny` gives each derived object the schema `deny_unknown_fields` gives it. One rule
decides the rest: **the schema never rejects what serde writes for the type**.

- **An object is closed where it ends, not where it is declared.** A flattened struct and the payload of an
  internally tagged variant share their object with other keys. They are built open and report their keys, and
  the outermost object closes over all of them. The same type used as a value is closed on its own.
- **`additionalProperties: false` when the object names every key itself, else `unevaluatedProperties: false`**
  beside its `allOf`. Drafts 4 to 7 get the usual exact rewrite. OpenAPI 3.0 and drafts 0 to 3 have none, so
  there the object lists the keys of every branch as `true` and closes with `additionalProperties: false`: looser
  (a key of another variant passes), never stricter. Rejected: leaving it open there, which accepts any key.
- **Not `deny_unknown_fields` itself on a flattening struct.** Serde does not support the two together: a closed
  part rejects its parent's keys. `Deny` states the intended shape instead.
- **A part that does not say its keys keeps the object open**: a map, a hand-written type, a type whose
  transform changed its schema, a type that flattens itself. A hand-written type that returns a derived type's
  schema says that type's keys.
- **Keys serde writes but does not read are allowed with any value** (`true`): a `skip_deserializing` field, a
  `rename(serialize = ..)`, the `tag` of a struct. The schema describes what serde reads, so it has nothing to say
  of their values. When such keys have no names (a flattened `skip_deserializing` field, a flattened
  `serialize_with`, `into`), the object stays open.
- **A type serde may write in a shape the schema does not know stays open, and so do the payloads written in
  it**: a type with `into`, and an enum with a variant that is written but not read (`skip_deserializing`) or
  is read by another name (`rename(serialize = ..)`, `rename_all(serialize = ..)`; an untagged variant's name is
  never written, so its rename opens nothing). The named types it refers to are closed as everywhere else, since
  their definitions are shared.
- **A type's own choice wins.** `deny_unknown_fields` writes what it writes without the setting. An
  `extend` of `additionalProperties` or `unevaluatedProperties` starts from the open schema, and so does one of
  any keyword that names keys (`properties`, `allOf`, `$ref`, ...), as the keys it replaces are unknown. There
  is no attribute of our own: those two close and open one type already.
- **A transform sees and edits the closed schema**, as it sees the one `deny_unknown_fields` gives.
- **A unit variant of an internally tagged enum stays open**, as with `deny_unknown_fields`: serde ignores the
  keys beside its tag.
- **A flattened `Option` accepts unknown keys inside its payload**: serde then reads `None`.
- **A second variant key passes for a flattened enum with an aliased variant on OpenAPI 3.0 and drafts 0 to 3**:
  the enum takes the form it has in an open object, since draft 3 cannot write a branch with several names
  exactly. Any other flattened externally tagged enum takes one variant key there, as in the other dialects.
- **On drafts 4 to 7 a type with its own `id` stays open when its parts name its keys**, unless it is the root,
  and so does each such type defined inside its resource: the rewrite of `unevaluatedProperties` does not enter a
  nested resource. Rejected: an error, as the type generates without the setting.
- **Not covered**: a value serde writes in another shape than it reads (`from` without the same `into`,
  a field's `serialize_with`). The default contract describes the reading side, with or without `Deny`;
  [the serialize contract](#the-serialize-contract) describes the other.
  Inside an untagged enum or a flattened `Option`, the open schema may accept such a value by chance; closed, it
  does not. Rejected: leaving a type with `from` open, which opens every type that is only read.

#### The serialize contract

`Contract::Serialize` describes what serde's derived `Serialize` writes. One rule decides: **every value
serde_json writes for the type validates, and the schema is as tight as that allows**.

- **One reader, two views.** `reader.rs` reads the written view of a type by mapping each serde argument to the
  reading one with the same effect (`rename(serialize)` to `rename`, `skip_serializing` to `skip`, `into` to `from`,
  `serialize_with` to `deserialize_with`) and dropping those that act only on input (`alias`, `default`, `from`).
  Everything after it is shared. Rejected: a second reader, which would drift from the first.
- **A type read and written alike is described once.** A scan of the attributes decides, so most types expand to
  one description. Others carry both, and the setting picks one while generating.
- **An error only in the written view** (a wrong attribute on a `skip_deserializing` field) is reported when that
  contract is asked for: by `from_rust` as a diagnostic, by the derive as an `InvalidWrittenType` with the same code
  and message. Rejected: a compile error, which would break a type that is only read; and the reading schema, which
  can reject what serde writes.
- **One contract per document.** The generator holds it, so every definition has the same one. A hand-written
  `json_schema` has no generator: a derived type it asks for is described as read.
- **Required** is every written field, an `Option` (as `null`) and one with a `default` included. Only
  `skip_serializing_if` makes a field optional, over `#[json_schema(required)]` too. When its function is
  `Option::is_none` on an `Option`, `null` is dropped from the field's schema, a tuple's element included; any other
  function may let it through.
- **`into`** gives the target type's schema; the type's own `json_schema` annotations stay off it, as for `from`.
- **Tuples:** serde leaves out an element with `skip_serializing_if` and moves the later ones up, so each position
  accepts every element that can end there.
- **`deny_unknown_fields`** closes the written object as well, as in schemars: its keys are known. An object that
  flattens a map stays open. The openings `Deny` needs because reading and writing differ are not made.
- **Buffering limits do not apply:** a flattened `u128` or a map with number keys cannot be read back, but is
  written.
- **Two parts that write one key** (a flattened struct with a key of its parent) accept any value for that key when
  both names are known. A flattened map that holds a key of its parent is not modelled.
- **A flattened `Option` of a struct** makes that struct's keys optional one by one, not together.
- **NaN and infinities** are the exception to the rule: serde_json writes them as `null`, and a float stays a
  `number`, as in schemars. Rejected: `null` in every float, which would make each one nullable for its readers.
- **Std and third-party types** have one schema for both contracts, so one that reads more forms than it writes (a
  `Decimal` as a number, a weekday's short name) is looser than what is written. `Decimal` is described for its
  default string output, not for `rust_decimal`'s own number features.
- **No macro argument.** A type is used in documents of both kinds, and one that chose for itself would mix contracts
  in one document. What a single type needs is already serde's: `rename(serialize = ..)`, `into`.

#### Validation attributes

`ValidationAttributes::Read` reads `#[validate(...)]` (`validator` 0.21) and `#[garde(...)]` (`garde` 0.23). One rule
decides: **the schema never rejects a value the crate accepts**. A rule with no exact form gets the nearest looser one,
or nothing. `email` and a field without `nested` are the two exceptions. The README has the table of rules.

- **Rules become constraints in the shared reader** (`json_schema_rs_reverse_core/src/validation.rs`), so the derive and
  `from_rust` cannot differ. They are static data in the field's spec, applied where `#[json_schema(...)]` constraints
  are, which win. A field without rules expands to what it did before.
- **The reader decides by the written name of the field's type** (`String`, integers, floats, std and `indexmap`
  collections, through `Option`, references, `Box`, `Rc`, `Arc` and `Cow`), as a macro cannot resolve a type. An alias or
  another type gets nothing: `length` on it may count something else. Rejected: deciding from the generated schema's
  `type`, as schemars does; a type written as a string may have a length that is not its characters.
- **Never an error.** The two crates own their attributes, so an unknown rule, a malformed one or a bound that is not a
  literal is skipped and its siblings are read. `from_rust` resolves constants only for discriminants and array
  lengths and a derive cannot evaluate them, so neither uses a constant bound.
- **`length` counts characters**, as JSON Schema does, in `validator` and in garde's `chars`. garde's default counts the
  bytes of a string: a character is 1 to 4 of them, so `min = 5` gives `minLength: 2` and `max = 9` gives
  `maxLength: 9`. UTF-16 units are 1 or 2 per character. A grapheme has no longest form, so its `max` is left out.
- **Fewer keys or members than JSON text.** Two JSON items may read as one member of a set, and two keys as one key of
  a map. `maxItems` is written for a set only when equal members have one JSON form (strings, integers, `bool`,
  `char`), and `maxProperties` only for `String` keys.
- **`f32` bounds are rounded outwards** to the midpoint with the next `f32`: serde reads `0.09999999999` as the `f32`
  nearest to 0.1, which passes `min = 0.1`.
- **`email` is `format: "email"`, an exception to the rule.** Both crates follow HTML's grammar, which accepts dots
  anywhere before the `@`, and international domains. A validator that asserts formats rejects those. It is what users
  of schemars expect, and most validators only record it. Rejected: `idn-email`, which few tools know and drafts before 7
  lack; and a pattern of HTML's grammar, which is long and still narrower than the international domains.
- **`url` is left out.** Both crates parse the WHATWG way, which accepts `http://a/b c`; `uri` is RFC 3986.
- **`does_not_contain`** is `not: {"type": "string", "pattern": "text"}`, one pattern of alternatives for several rules.
  Without the `type` it would reject `null`, which matches any `pattern`. It is another keyword than `pattern`, so
  `#[json_schema(pattern = ...)]` leaves it. Drafts 0 to 2 get nothing: their `disallow` names only types. Rejected:
  `^(?![\s\S]*text)`, as `RegexEngine::Linear` and every RE2-like engine refuse a lookahead, and with it the whole
  schema.
- **garde's literal `pattern` is translated only where Rust's `regex` and ECMA-262 agree.** `.` is written `[^\n]`, as it
  also excludes `\r`, U+2028 and U+2029 in ECMA-262. Classes such as `\d` are Unicode in Rust, and flags, named groups,
  nested classes and class operators differ or do not exist, so such a pattern is left out. A `regex` rule names a
  static, which cannot be read.
- **Several patterns:** the first is `pattern`, the others are branches of `allOf`.
- **`required`** makes the key required, where it is the `Option` that made it optional: not with a serde `default`, as
  serde then fills in the value. Under `Contract::Serialize` the key was required already, and loses its `null`.
  `#[json_schema(required = false)]` drops the rule, so the field is as without it: its written value may be `null`.
- **A field whose JSON is not its type's** (`with`, `deserialize_with`, `schema_with`) gets nothing: the rules check the
  Rust value.
- **`skip` drops the field's rules; `if`, `adapt` and `custom` give nothing**, as they depend on code.
- **`nested` and `dive` change nothing, an exception to the rule.** A type's own rules are in its definition, which all
  its uses share, so a field without `nested` refers to constraints the crate does not check there. Rejected: a second definition of the
  type, and dropping every rule of a type that is once used without it.
- **Written values:** with `Contract::Serialize` the constraints describe values that passed validation. `Serialize` does
  not check, so a program that writes unvalidated values should leave the setting off.
- **`validate` and `garde` are helper attributes of the derive**, as in schemars, so a type may carry them without either
  crate's derive.
- **No macro argument.** Whether the document describes validated values is a property of the document. A single type
  that wants constraints always has `#[json_schema(...)]`.

### Enums

Serde's representations, variants in declaration order.

- **Value enums** (all unit, externally tagged): each value is `#[json_schema(value = <JSON literal>)]`, else
  the serde name. The literal goes through `serde_json::json!` in the generated code, so it is checked at
  compile time. `type: string` is written only when every value is a serde name. One variant is `const`; no
  variants is `"enum": []`, matching nothing (an uninhabited type).
- **Tagged** representations (external, internal, adjacent) use `oneOf`, because tags make branches disjoint.
  An adjacently tagged unit variant's content is optional `null`, as serde reads it. serde reads an absent
  content through its missing-field deserializer: a newtype variant's content is optional when its field's
  type reads an absent value (`ToJsonSchema::READS_ABSENT`: `Option`, `Nullable`, a `Box` or transparent
  wrapper of one) and the variant has no `deserialize_with`. A tuple or struct variant always needs it, as
  does `()`. serde reads the adjacent tag with `deserialize_enum`, so read from an owned buffered copy
  (`#[serde(flatten)]`, an internally tagged payload) the tag is also a one-key object naming the variant (any
  other key for a `#[serde(other)]` variant) and holding `null` or `{}`. Elsewhere it is the string only (see
  *Adjacent tag as `{"Name": null}`* below). A tagged object
  accepts keys it does not name as serde does (see [additionalProperties](#additionalproperties)).
- **`#[json_schema(repr)]`** describes an enum read and written by the `serde_repr` crate: the integers of
  its variants, `{"type": "integer", "enum": [1, 2]}`. It is a key and not the default, because serde's own
  derive writes the names of a `#[repr(u8)]` enum, and a derive cannot see which other derives the type has.
  The integers are the discriminants, counted as Rust counts them, so `value` does not apply. `from_rust`
  evaluates literals and a `const` of the file set to one that is not negative, as it does for array lengths.
  What `serde_repr` does not read is an error (`invalid-repr`): no `#[repr(<integer>)]`, a variant with fields, no
  variants. So is a `#[serde(...)]` attribute, which `serde_repr` ignores, and its one exception,
  `#[serde(other)]`, which makes every integer valid. A 128-bit `repr` is an error too: the model holds
  integers of at most 64 bits.
- **Untagged** uses `anyOf` (branches may overlap); `#[json_schema(one_of)]` is for users who know they are
  disjoint. A variant-level `#[serde(untagged)]` gives `anyOf` of the tagged `oneOf` then the untagged
  payloads, the order serde tries them. `#[serde(other)]`'s tag is a string `not` in the other tags;
  externally tagged, it is that string itself, except under `#[serde(flatten)]`, where serde reads no unknown name.
- **Internal tag as a variant index.** serde reads an internal tag from an owned buffered copy (flattened, an
  internally tagged payload, a field of an internally tagged variant) with `deserialize_identifier`, which
  also takes an unsigned integer as the index of a variant among those it reads with a tag (skipped and
  untagged variants have none). There each tag is `{"type": ["integer", "string"], "enum": [<names>,
  <index>]}`, and a `#[serde(other)]` variant (the last) also takes every index from its own up. From draft 6
  on, `integer` takes any number with a zero fractional part and `enum`, `minimum` and `maximum` compare
  numbers by value, so a tag written `0.0` or `1e0` also matches index 0 or 1 there, looser than serde:
  serde_json buffers those as floats, which `deserialize_identifier` rejects. Drafts 4 and 5 (and OpenAPI 3.0)
  take `integer` as a number written without a fraction or exponent, so they reject them as serde does. Read
  from the text the tag is a string, so there a tag stays the names, as serde reads it. An enum read both ways
  is a definition each way. Rejected: names only everywhere (the schema would reject data serde reads); the
  `{"Name": null}` forms read from the text (see below).
- **Internal tag as a variant index in a borrowed copy.** serde reads the index from a borrowed copy too, but
  there the schema accepts only the names, stricter than serde. This covers an internally tagged enum anywhere
  inside a variant of an untagged enum or a `#[serde(untagged)]` variant, a flattened map's value, or an own
  field of a flattened struct that itself flattens (except one flattened as an `Option`, whose part is left
  out of the schema, so any value passes), however deep (newtype and tuple variants, `Option`, `Box`,
  sequences, maps, tagged payloads, nested untagged enums), up to where an owned copy starts, inside which
  the index is accepted. Only the index form is lost: every name-tagged value serde reads is accepted. That is
  deliberate: serde never writes an index, and untagged enums are common. The indexes would turn the tag of
  every internally tagged enum under one from `{"const": "text"}` into `{"enum": ["text", 0]}`, no longer a
  string discriminator for OpenAPI and TypeScript clients, and codegen would give the tag's Rust enum a second
  variant for the number. An enum also read from the text would gain a `<Type>Buffered` definition, as would
  each ancestor on the path. Rejected: describing the index there; reading a borrowed copy as an owned one
  (units would accept `{}`, which serde rejects there).
- **Unit variant as `{"Name": null}`.** serde_json also reads an externally tagged unit variant `C` from
  `{"C": null}`, but the schema accepts only the string `"C"`, stricter than serde. That is deliberate: a
  two-branch `oneOf` would double every unit enum's schema, give OpenAPI and TypeScript clients an awkward
  union, and break the codegen round trip (`enum Color { Red, Green }` would come back as
  `String(ColorString)` / `Object(ColorObject)`). Read from a buffered copy (a flattened field), the
  schema already allows `{"C": null}` (see *Buffered reads*).
- **Adjacent tag as `{"Name": null}`.** serde_json also reads an adjacent tag `{"t": "A"}` as `{"t": {"A": null}}`,
  but outside a buffered copy the schema accepts only the string, stricter than serde for the same reasons as
  the unit variant above. Read from a buffered copy (flattened, an internally tagged payload), the tag also
  takes the map form.
- **Struct as an array of its fields.** serde also reads a derived struct (no flatten) from an array of its
  fields in order, and a struct variant from `{"Variant": [..]}`. The schema accepts only the object form,
  stricter than serde on purpose: an `anyOf` of object and array would double every struct schema, turn
  OpenAPI and TypeScript clients into unions, and hurt codegen round trips. The array form is rarely used
  on purpose. The flattened enum view already allows the array (#564).
- **Buffered reads.** serde reads some values from an owned buffered copy of the input (its private
  `Content`, through `ContentDeserializer`), which is more lenient than the text: `()` and a unit variant's
  value read `{}` as well as `null`, a unit struct reads `null`, `{}` or `[]`, and an externally tagged unit
  variant also reads `{"Name": null}` or `{"Name": {}}`. It reads from an owned copy the fields of an
  internally tagged variant, the payloads of a flattened enum, the fields of a flattened struct that
  flattens nothing (`deserialize_struct`), and everything nested in them (fields, elements, `Option`,
  `Box`, newtypes). It reads from a borrowed copy (`ContentRefDeserializer`, as strict as the text on units) the
  variants of an untagged enum or a `#[serde(untagged)]` variant, the values of a flattened map, and the own
  fields of a flattened struct that itself flattens (`deserialize_map`), so a struct that flattens reads its
  own fields leniently only when it is itself inside an owned copy. The generator tracks which reader a
  value is under and the derive builds units for it. A named type reached under an owned copy gets a
  buffered definition, merged into the type's own when the two are equal (a greatest fixpoint, so recursive
  types merge too) and named `<Type>Buffered` otherwise, so a type that holds no unit costs nothing. A
  recursive `from` or `try_from` type's own definition is merged the same way. A type read only from an
  owned copy keeps its own name, ahead of any `<Type>Buffered`. Every ancestor on the path to a lenient unit
  gets its own copy: `A1 → B1 → C1 { u: Option<UnitS> }` read both ways adds `A1Buffered`, `B1Buffered`,
  `C1Buffered` and `UnitSBuffered`. An
  adjacently tagged unit variant's content stays `null` (serde reads it with `deserialize_any` and accepts
  only unit). The adjacently tagged content serde buffers only when it comes before the tag (`{"c": {},
  "t": "U"}` reads, `{"t": "U", "c": {}}` does not) is rejected, since a schema cannot see key order (see
  *Key order*). A schema resource or anchor (`$id`) is built as read directly, its identifier declared once.
  Reached under an owned copy, the position refers instead to a lenient copy built in the referring
  resource without the identifier, `<Type>Buffered`, unless it equals a strict copy built there alike; then
  the position keeps the type's own `$ref` and neither copy is emitted. The resource itself is always
  emitted with its `$id`, even when every position uses the lenient copy, so a hand-written `$ref` to its
  URI resolves. Definitions the copies add are dropped when nothing else refers to them, so a nested anchor
  is not declared in the referring resource by a copy that merged. Known gap: when the kept copy would
  declare an anchor the referring resource already declares (a nested `#a` beside the referrer's own
  `#a`), the position falls back to the type's own `$ref` and reads it strictly, so it rejects `{}` for a
  unit inside it where serde reads one. Only the derive builds the lenient copy (a hidden
  `derived_resource_subschema` taking a `fn`, since it builds the body more than once); a hand-written
  `ToJsonSchema` calling `SchemaGenerator::resource_subschema` keeps the strict body everywhere. Rejected:
  making every `$ref` definition lenient (accepts `{}` where serde reads the text); copying the lenient body
  in place at each buffered use (never terminates on a recursive type); keeping resources strict (rejects
  what serde reads); a lenient copy that keeps the `$id` (declares it twice).
- **Buffered struct variants.** Read from a buffered copy, a struct variant without flattened fields is its
  object or the array of its fields in declaration order (an `Option` field may be `null`; trailing
  `#[serde(default)]` fields may be left out; no extra elements). Read directly it is its object only.
  OpenAPI 3.0 cannot describe the array, so there a struct variant keeps only its object, stricter than
  serde (the array form is not modeled outside the flattened view either); a tuple variant still reports
  `prefixItems`. Rejected: the positional array for every struct, which serde also reads directly (it would
  double every derived object's schema).
- **Wrapped payloads.** A newtype or transparent struct has its field's flattened schema under
  `#[serde(flatten)]` and as an internally tagged payload, so wrapping a type never changes what is accepted.
  An `Option` there has its inner type's: what serde reads is an object, never `null`. It has its keys too, so
  a newtype over an `Option` of an externally tagged enum, flattened beside a map, is a `FlattenKeyOrder`
  error, as the enum itself is. A payload must match the inner type; a flattened field need not, as serde
  then reads `None` (see [Flattened fields](#flattened-fields)). An internally tagged unit payload allows
  no key but the tag, as serde does.
- **Shared payloads.** An internally tagged newtype variant's payload that is not a plain object (an enum,
  say) is a part of its variant's `allOf`. When more than one variant in the document holds it, it is a
  definition `<Type>Flattened`, so enums nested in each other grow the document by one definition a level.
  Payloads of one name are numbered in the order they are met. Held once (a recursive root and its own
  definition count as one holder), it is written in place, as is every payload under `inline_subschemas` and
  one that declares an identifier. A payload and its closed copies (see [Flattened twins](#flattened-fields))
  are named alike. The flattened body of a type is built once per resource, even one that holds a `$ref` to a
  type still being built: the ref is the same wherever the body goes. A flattened named type's part is shared
  the same way, so structs that flatten each other grow the document by one definition a struct, and the work
  and the document grow linearly with their flattened fields, not with the ways through them. The keys of a
  type that flattens or holds others (`KeyWalk`) are read once a walk, those that depend on the way to them (a
  type below holds one on the way again) included: a struct that flattens reads a buffered copy and takes no
  keys either way. Keys the same on every way are kept for later walks. Structs that flatten each other as
  `Option`s stay linear too: such a part takes no key and is left out (see
  [Flattened fields](#flattened-fields)). Tagged enums that hold each other in place in a cycle still grow
  exponentially.
  Unused definitions go and payloads settle before resources are placed or merged, so neither leaves a
  resource nothing refers to, nor keeps equal resources apart. Rejected: a definition for a payload held once
  (small types would read worse).
- **`flatten_single_entry`** makes a one-variant untagged enum its payload's schema with the container's
  annotations on top (the derive's side of codegen's `flatten_single_entry_combinators`). A payload that is
  a schema resource keeps the combinator, since moving it would change what its `$id` and refs resolve
  against.

### `#[json_schema]` keys

- **Each position takes exactly the keys the derive reads there**; anything else is a compile error at the
  key: an unknown or misspelled key, a key that would do nothing where it sits (`one_of` on a struct, `one_of`
  or `flatten_single_entry` on an enum that is not `#[serde(untagged)]`, a constraint on a newtype's field
  instead of the newtype, `title` on a `from` type, whose schema is the source type's), a key given twice, or
  a value of the wrong type (at the value). A silently ignored key is a typo that hides, as with codegen's
  customization keys. Every problem in the input is reported at once.
- **The error lists the position's keys.** For a key valid at another position it says where the key applies
  (`min_length` applies to newtype structs and named fields); otherwise it **suggests the nearest** by optimal
  string alignment distance (a swap of two adjacent characters is one edit), within one edit per three
  characters, so `titel`, `min_lenght` and `minLength` get a suggestion and an unrelated word does not. It is
  a few lines, so no dependency.
- **Checked by syntax, not by use**: a field serde skips or a `from` type's field is checked like any other,
  so a typo fails even where it would have no effect today. The `Deserialize` derive shares the attribute,
  reads only `crate` and leaves the rest to `ToJsonSchema`, since a type usually derives both.

### Annotations and extra keywords

`example`, `extend` and `deprecated` go on a struct, an enum or a named field.

- **`example = <JSON literal>`** adds one entry to `examples`; repeat it for more. A field's list replaces the
  one its type has. An example is not checked against the schema.
- **`extend("name" = <JSON literal>, ...)`** writes keywords into the schema as given. A keyword the schema
  has is replaced whole: `extend("minimum" = 1)` on a `u8` replaces its `minimum`, and `extend("properties" =
  {})` drops every property. Rejected: merging (each keyword would need its own rule), and an error (changing
  a keyword is a common reason to use `extend`). Nothing checks the result, as with `transform`, so `extend`
  can make a schema that serde does not follow. A name given twice is an error, and so is a second `extend`.
  `$id` is an error too: it makes the schema a resource of its own, so `#/$defs/..` refs in it would point
  nowhere. `#[json_schema(id = "...")]` moves the definitions along. Draft 3 and 4's `id` is not checked: the
  attribute reader does not know the draft, and in later drafts `id` is an unknown keyword.
- **Rust's `#[deprecated]` gives `deprecated: true`**, as `#[json_schema(deprecated)]` does: forward codegen
  writes the attribute for the keyword, so reading it gives the schema back.
  `#[json_schema(deprecated = false)]` leaves it out. A variant's `#[deprecated]` is not read: a unit variant
  is one value of an `enum` list, which has no place for an annotation. Nor is one on a tuple field, a
  flattened field, or a `from` or `try_from` type.
- **Order**: the other keys, then `deprecated`, `example` and `extend`, then `transform`, so `extend` wins over
  `example` and a transform sees all of them.
- **Merged into another object** (`#[serde(flatten)]`, an internally tagged payload), a type's `examples` and
  `deprecated` are left out: they are about the whole value, and the merged object is another one. Its
  `extend` keywords stay. On a flattened field, `example` and `extend` are errors, as `transform` is.

### `macro_rules!` fragments and `#[serde]` values

A `$t:literal`, `$e:expr` or `$t:ty` fragment reaches a derive inside an invisible group (several when macros
nest), which the derive looks through, so a type written by a macro has the schema of the same type written
by hand. A `#[serde]` value the derive reads takes only the forms serde takes; any other is a compile error
at the value. Rejected: skipping what it cannot read (serde reads it, so the schema is silently wrong).

### Expansion shape: constant code per type

Forward codegen puts the derive on every generated type, and generated objects can be very wide, so the
expansion must not grow code with field or variant count. Inlining each field's overrides into the body fn
monomorphized one block per field and made the expansion of a wide struct a large share of an optimized
build. So the derive emits static data (`FieldSpec`, `EnumSpec`, `ObjectSpec`, value lists; numbers kept as
written literals) and one call into the non-generic, `#[doc(hidden)]` `reverse_code_gen::derive_support`,
which applies the attributes at run time. Per-field cost is the constant plus the field type's own
`json_schema_with`, which exists once per type; compile time grows linearly and only in static data. The
data is an inline `const { &... }` block, promoted to a static, rather than a named `static`: an item cannot
use the impl's generic parameters or `Self`, and a const block can, so one shape serves generic and plain
types alike and a field type keeps `Self` as written.

### Generic types

A struct or enum with type, lifetime or const parameters derives like any other; the impls carry its
generics and where clause.

- **Bounds are inferred as serde and schemars infer them**: `T: ToJsonSchema` for each type parameter the
  schema reads, so `Page<T>` with `items: Vec<T>` gets `where T: ToJsonSchema` and `Page<NoSchema>` still
  works when nothing reads `T`. Read means what the derive calls `json_schema_with` on: a field's type (or
  its `with` type), a newtype's field, a transparent field, the `from`/`try_from` source. A skipped field or
  variant, a `schema_with` field, and `PhantomData<T>` add no bound. An associated type (`T::Repr`,
  `<T as Tr>::Out`) is bounded whole, not its parameter, since `T` itself need not have a schema. Lifetime
  and const parameters need none.
- **`#[json_schema(bound = "...")]` replaces the inferred bounds** with the given where predicates (`""`
  adds none), for what inference gets wrong, such as a hand-written impl that needs no bound on `T`. The
  derive reads its own attribute only, not `#[serde(bound)]`, as schemars does: serde's bounds are about
  `Deserialize`, not `ToJsonSchema`.
- **Identity per instantiation**: `schema_id` is `std::any::type_name::<Self>()`, which names the arguments,
  so `Page<u8>` and `Page<String>` never share a `$defs` entry and `Page<u8>` used twice is one. Lifetimes
  are erased in `type_name` (`'_`), matching that they cannot change a schema. A type whose only parameters
  are lifetimes keeps the `module_path!` identity. schemars builds its id at run time into a
  `Cow<'static, str>`; here `schema_id` returns `&'static str`, which `type_name` already is, so no
  allocation or API change is needed. `type_name` is not guaranteed unique, but it includes the full path
  of each argument, which is what the plain identity relies on too.
- **Names are schemars-style, using Rust type names**: `Page_for_User`, `Pair_for_u8_and_String`,
  `Page_for_Page_for_u8`, built at run time from `type_name` by `derive_support::generic_name` (each path
  cut to its last segment, tuples `Tuple_of_...`, arrays `Array_of_...`, `()` `unit`, lifetimes left out).
  schemars spells the arguments differently (`Page_for_uint8` where this is `Page_for_u8`). Two
  instantiations that print the same name (`Page<a::User>`, `Page<b::User>`) are two identities, so the
  usual collision rule suffixes both. The name is built when a type's definition is first added, not at
  every use.
- **Defaulted arguments are not named**: `type_name` leaves out generic arguments that equal their
  defaults, so `Def<u8, 3>` with defaults `T = u8, N = 3` is plain `Def`, and `Page<HashMap<String, u8>>` is
  `Page_for_HashMap_for_String_and_u8` because `RandomState` is hidden. A test pins both, so a change in
  rustc fails loudly.
- **`from`/`try_from` sources are keyed by `type_name`**, not `TypeId`, so a source type with a lifetime
  (which `TypeId` cannot take, as it needs `'static`) works.

### Schema from Rust source (`from_rust`)

`reverse_code_gen::from_rust::rust_to_json_schema` (feature `from-rust`, off by default) builds the schema
of a type from the text of one Rust file, without compiling it: the playground's and the CLI's reverse
codegen. Its output equals what `#[derive(ToJsonSchema)]` gives for the same source, byte for byte, in every
dialect and setting.

- **One reader, one set of specs.** The file is scanned once (`json_schema_rs_reverse_core::source`), each
  derived type is read by the derive's own `read_model`, and the schema is built by the same
  `derive_support` functions the derive's expansion calls. Only the step the compiler does for the derive,
  naming the type behind each path, is new: `from_rust` resolves the file's items, modules, `use`s,
  aliases, generic parameters and `Self`, then a table of the types the library implements. No second
  description of the attributes or the serde contract exists to drift.
  The two front ends each map a body kind to the `derive_support` function that builds it: the derive emits
  the call, so a program links only the functions its own types use, and `from_rust` makes it. One shared
  dispatch over a body enum costs the derive more (4% more `cargo check` instructions and 1.3% more
  expansion on the benchmark's models, and a larger binary), so the mapping stays in both. Every rule about
  which shape applies (a value enum's tagged form, say) is in the shared model. `make
  test_reverse_equivalence` guards that mapping: it also builds every root the macro's tests derive from its
  file's text, and any difference fails. A type that a `macro_rules!` body writes is checked from the tokens
  the derive received, put at the macro's call.
- **The table is the impls.** std types are described by their compiled `ToJsonSchema` impls themselves
  (`LeafVTable`), so they cannot differ. A third-party type's crate may be left out of the build, so its
  entry is built from the same kernels its impl uses, and a parity test compares each entry with the real
  impl in the all-features build. A third-party type is known whether or not its feature is on, since the
  file being read is not built with this crate's features.
- **Identity as the compiler would print it.** A type's `schema_id` is the derive's: `module_path::Name`,
  with `RustSource::module_path` standing in for `module_path!()`, and for a generic type the
  `type_name` the instantiation would have (trailing arguments equal to their defaults left out, lifetimes
  `'_`, a reference's lifetime dropped unless a function pointer declares it, by itself or through the
  arguments of an alias). Arguments that never reach a schema (a hasher, a `PhantomData` marker, a time zone)
  may be types with no schema, so the ordinary resolver lowers them for their name only: through aliases,
  imports and generic arguments, but not into a type's body, and with no need of a derive. A type that only
  the compiler can name (`dyn` and `impl` types, associated types, macros, a type a glob of another file
  gives, and one with a const argument other than an unsigned integer literal or a constant defined as one, so
  `true`, `'a'`, `{-1}`, `{1 + 2}` and `{self::N}`) keeps its written text. A number that `generic_name`
  leaves out tells apart the places it is written, and in one place the arguments of the parameters it may
  depend on: every lifetime, the types and constants it mentions, and all of them when it holds a macro.
  So two types are never one definition, but one type written in two places is two, and an associated type
  is named as written (`Out`). A std or external type that is not in the table may also be two when it is
  imported by two paths. Rejected: comparing scope and text, as the same text can be two types there (a
  macro defined again, a `dyn` whose lifetime comes from the type around it).
- **What only a compiler sees is a diagnostic, not a guess.** Each problem is a `SourceDiagnostic`
  with its kind, what is wrong, why in plain words, and the exact span (none for a problem that is in no
  one place: the root option, or a limit a chain of types crosses): `Syntax`, `Encoding`,
  `UnknownType` (another file or crate), `NoDerive`, `HandWrittenImpl`, `SchemaFunction`
  (`schema_with`, reported at its attribute), `Macro`, `TraitDependent` (associated types, `dyn`, `impl`,
  function pointers), `ConstExpr` (a const length or argument other than a literal or a named literal
  const), `GenericRoot` and `RecursionLimit`. A problem is reported only when the root reaches it, and
  a generic argument's problem only when a schema reads that argument.
- **A bare name is one the file declares or imports, or the std prelude's.** A std or third-party type
  needs its `use`, as in Rust: without one, or when a glob of another file may give the name, the type it
  would be taken for may not be the one the build uses. The diagnostic names the glob, or the `use` to add.
- **A glob gives what a path import gives, and only what its module lets the importer see.** One table
  (`table::homes`) says where each mapped type lives, and both a `use` path and a glob read it, so
  `use chrono::*;` finds `DateTime` exactly when `use chrono::DateTime;` would. A glob gives a name only if
  the importer can see it there (`pub`, `pub(crate)`, `pub(super)`, or private in an ancestor), as rustc
  checks; path segments are not checked, as `use a::b::C` needs `b` to be visible only for rustc's own
  error, which the build reports anyway. Rejected: a second list of what each glob gives (it drifted from
  the path list).
- **Globs that import each other are one group.** Scopes linked by globs form a graph; its cycles (`use
  super::*;` in a child whose parent globs the child) are found once (Tarjan's algorithm, iterative) and
  each cycle is looked up as one group, with its members' declarations indexed by name. A lookup that
  meets itself through a cycle is "not found yet", never cached as missing, so the order in which names
  are asked never changes the answer. Each name costs work in proportion to the groups and globs it may
  pass, once per file, and a test counts that work at two sizes. Rejected: a breadth-first walk per name
  with a work cap, which reported a "too many `use`s" that was not there, and cached a name half-looked-up
  as missing.
- **`cfg` is read with nothing set**, on every item, `use`, module, field and variant: the text alone does not
  say what a build sets, and one fixed reading is predictable (`cfg(feature = "a")` is off, `cfg(not(..))`
  of it on). A `cfg_attr` that is off is dropped the same way, but the schema may then differ from the
  build's in a way nothing shows, so one that holds `serde` or `json_schema` attributes is a warning
  (`FromRust::warnings`), and one that holds the derive of a type the root needs is the error's reason.
- **Bounded, whatever the text.** The text is anyone's, so nothing in it may overflow the stack, hang or take
  all memory; each bound ends in `RecursionLimit`. The scan measures every item's nesting without recursion
  before `syn`, whose parsers recurse, sees it; one pass over the bytes first clears the files that surely
  nest little, so an ordinary file does not pay for the walk of its tokens. Names are looked up in an index of each scope, globs
  through their groups (below), and what an import gives is kept, so a lookup costs at most the file's
  globs. Aliases, generic instantiations (polymorphic recursion such as `A<T>` holding
  `A<Vec<T>>`), the types one written type expands to, and type names each have a limit; instantiations
  are a work queue, not recursion. A type without parameters counts toward none of them.
  The derive has none of these limits, its attribute strings (`with`, `from`, `bound`) included: its input is
  the author's own program, which rustc reads first, and a type that compiles must keep its schema.
- **The generator's nesting is bounded here, not in the generator.** A definition's body is built inside the
  one that first uses it, so a chain of types takes stack for each. The compiled derive does the same, on
  types a program's author wrote. `from_rust` builds on the caller's stack up to a nesting every main thread
  holds, and past it starts again on a thread with the stack its limit needs, so ordinary files pay for no
  thread; WebAssembly has no threads, so there the limit is what its stack has left, and the playground links
  a bigger stack than the default. A type written in place at every use (`inline_subschemas`, `flatten`) can
  double at each step, and a closed type below several flattened ones has a copy for each set of keys they
  hide, so the schemas of copies are counted too, as written: a body that became a `$ref` counts as one.
  A copy counts with what it holds (`enum`, `examples`, `default`, `extend` and texts), since a few types can
  hold a lot; that size is taken once per type, not per copy.
  Their bound is memory (512 MiB of schemas, `COPIES_MIB`), not a count picked by hand, so a moderate
  schema whose shared types are each written in place many times still generates. A chain too deep
  names the innermost type of the file at the level that crosses the limit, not a std wrapper.
- **What a deep item needs is read; the rest by name.** An item nested past the limit that does not
  derive `ToJsonSchema` is read only for its `cfg`, visibility, keyword and name: a type that uses it
  gets `NoDerive`, as for any type that does not derive, and a file that does not use it is not
  rejected for it. Binary operators (`a + b`) do not nest, so four after an operand count as one level;
  unary ones (`- - - 1`) nest in `syn`'s parser and count one each.
- **A chain of aliases expands innermost first.** `type A0 = A1; .. type A999 = u8;` is a chain without
  nesting, so each plain alias is expanded once, from the end, before the one that names it; the chain
  costs no depth. An alias cycle is still expanded level by level, to the nesting limit.
- **One rule and one wording for both front ends.** `FromRustError::shown` keeps the diagnostics to
  show: after a syntax error, not a missing name, a type that does not derive or a constant that is not
  known, since the item the syntax error hides may be the one that has it. `FromRust::into_schema` words
  the generator's errors (``the schema of `A` cannot be written: ..``, with help where there is a next
  step). The CLI and the playground both use them, so they never disagree on what failed.
- **Strings the specs need as `&'static str`** (keys, aliases, tags, ids) are interned: one leak per
  distinct string, so a long session (the playground) grows only with the distinct names it has seen. A
  process that reads text from strangers without end grows with it; the function's documentation says so.
- **The reader parses each attribute once per call.** `read_model` asks for the same `#[serde]` list and
  `#[json_schema]` attribute many times (a container's once per variant, a field's once per key it
  reads); a cache keyed by the attribute's address, emptied when the call starts and ends, holds each
  parse. It is a pure function of the attribute, so the derive's output and errors do not change, and it
  makes the derive's expansion faster too.

### Cost of the finishing passes

Correctness outranks speed (AGENTS.md, *Priorities, in order*), and schema generation and forward codegen pay
for it with passes over the whole document after it is built. Schema generation settles definitions, rewrites
fragment `$id`s into `$anchor`s and reports duplicate anchors, converts ref tails and keywords to the target
dialect, settles `$dynamicAnchor` and `$recursiveRef`, and shares repeated embedded resources; forward codegen
checks names, resources and references and merges structurally identical types. Each pass walks the document
once, so its cost is linear, and on small inputs, where the work itself is a few microseconds, it is most of the
time. That is why schema generation trails schemars and codegen trails schemafy, which do neither, most on the
small fixtures (`json_schema_rs_benchmark/results.md` has the numbers). Schema compile has no such pass. A pass
is added only when a spec rule needs it.

A pass also skips the work its input cannot need. A document whose only embedded resource is its root (a root
type with an `$id`) checks that `$id` and goes straight to finishing: no ref leaves the root, so there is nothing
to copy, merge, lay out or rewrite. With other resources, the root's targets are the document's, so its refs are
collected once. The ref-tail conversion maps each distinct fragment once per resource, since a document repeats
refs to the same definition, and indexes ref pointers only once it enters an unknown keyword, which is the only
step that reads them. A standalone schema inlined again reuses what it produced before, found by a hash of its
shape, so `n` standalones cost linear time, not a comparison with each one inlined before. The conversion keeps one JSON copy of the document: the converter rewrites JSON, and the
2020-12 model is returned beside it.

## Architecture

### Crates

| Crate | Role |
|---|---|
| `json_schema_rs` | The library: model, registry, validator, codegen (the default `codegen` feature), schema generation |
| `json_schema_rs_reverse_core` | The derive's reader: a Rust type and its `serde` / `json_schema` attributes read into a model of its schema (`syn` and `proc-macro2` only). Its `source` feature adds the scanner that finds the types in a file's text |
| `json_schema_rs_macro` | Proc macros: `json_schema_to_rust!` (the default `codegen` feature), `#[derive(ToJsonSchema)]` and the `Deserialize` derive generated code uses |
| `jsonschemars` | The CLI |
| `json_schema_rs_benchmark`, `json_schema_rs_differential` | Harnesses, not published ([Testing](#testing)) |
| `json_schema_rs_playground`, `json_schema_rs_website` | jsonschemars.com: the playground's core and the server, not published ([Website](#website)) |

**The CLI is its own crate**, not a binary of the library behind a `cli` feature. Generated code depends on
the library at run time, so everything the library's package pulls in reaches every consumer of generated
code, and a binary's dependencies are package dependencies: `clap` alone would be a large share of a
consumer's dependency tree. A separate crate also makes `cargo install jsonschemars` work with no feature
flags.

**Codegen is a default feature, `codegen`, of the library and of the macro crate**, so a crate that only
compiles generated code (`jsonschemars generate rust` output) can turn it off. Generated code needs the
validator and the derives, not codegen. With `codegen` the macro crate depends on the library, since
`json_schema_to_rust!` runs codegen while compiling, so Cargo builds the macro after the whole library and a
consumer waits for both in series. Without it the macro crate does not depend on the library at all and the two
build in parallel; the library also drops `heck` and its codegen modules. The derives need only `RenameRule`
from the library while expanding, so the reverse core keeps its own copy (`rename_rule.rs`), and a test in the
macro crate with `codegen` on checks that both give the same names. The cut is a feature, not a separate derive crate: a
proc-macro crate cannot re-export another's macros, so a third crate would change the paths users and
generated code write (`json_schema_rs_macro::Deserialize`). `codegen` is on by default so `cargo add` still
gives everything. The macro crate's features that forward to the library (`uuid`, `chrono`, ...) are weak
(`json-schema-rs?/uuid`) and do nothing without `codegen`: they matter only for `json_schema_to_rust!`'s
output. `jsonschemars` and the playground name `codegen` on their dependency, so they keep it however
features unify. Cargo unifies features across a build, so if anything in a build enables `codegen`, the
consumer waits for it again: that costs build time, never correctness.

**`#[derive(ToJsonSchema)]` is a reader and an emitter.** `json_schema_rs_reverse_core` reads the type and its
attributes into a `TypeModel` (every check and error, at the spans the user wrote); the macro crate emits the impls
from it. The reader writes no tokens and the emitter reads no attribute, so the library's
[`from_rust`](#schema-from-rust-source-from_rust) (the CLI and the playground) shares the reader without the macro. It depends only on `syn` and `proc-macro2`, so the derive
still compiles alongside the library.

**This workspace's crates require each other at the exact version** (`version = "=x.y.z"` in the root
`Cargo.toml`), as `serde` requires `serde_derive`. The macros' expansions name the library's `#[doc(hidden)]`
items (`derive_support` struct literals among them), which change in patch releases, so a macro compiles only
against the library release it came from. A caret requirement would let a lockfile pair a newer macro with an
older library and fail to compile. The library depends only on the reverse core (the
optional `from-rust` feature), so crates.io takes them in
dependency order: reverse core, library, macro, CLI. A project that depends on both always resolves one
version of each, the same one; a lockfile or requirement that holds the library at another version fails in
resolution, with Cargo naming both requirements, rather than in the macro's expansion. Without `codegen` the
macro crate does not depend on the library, so Cargo cannot enforce the pair, and the README tells such crates
to require both at `=x.y.z`. Each derive therefore appends `const _: () = json_schema_rs::__check_macro_version("x.y.z",
"<message>");` with its own version and a message the macro builds, since only the macro knows its version: a
mismatch is one compile error that names the macro's version, the library version it needs and the fix (pin
both with `=`), instead of errors about missing `#[doc(hidden)]` items. Publish order is
unchanged, since the macro still depends on the library when `codegen` is on.

**Library crates never touch competitor code.** `json_schema_rs`, `json_schema_rs_macro` and
`jsonschemars` never depend on, emit, derive or implement a competitor's code. Competitors live only in
the harnesses (`json_schema_rs_benchmark`, behind its own features, and `json_schema_rs_differential`
for the validators it compares against) and under `research/`. A consumer of the library must not
pay for, or be changed by, another library's code: Cargo unifies a shared dependency's features across a
build, so a competitor that turns on, say, `serde_json/arbitrary_precision` would change our number
handling. For the same reason the benchmark's `isolated/` directory is its own workspace, so its
competitors' dependency features never reach ours. The rule covers dev-dependencies too: the library
crates' tests check our output against our own expected values or the official test suite's, never
against a competitor's.

### Schema model: struct, not enum

The parsed schema is one struct, `JsonSchema`, with an optional field per keyword, not an enum of schema
kinds (`ObjectSchema | StringSchema | ...`).

- **It mirrors the spec.** A schema is a single JSON object with optional keys. `serde_json::Value` is an
  enum because a JSON value is exactly one of several kinds; a schema is not.
- **Type-specific keywords are orthogonal.** Each applies to instances of its type and ignores the rest,
  with or without `type`: `{"minLength": 2, "minimum": 3}` means "strings need 2 characters, numbers must
  be at least 3", and `{"type": ["string", "number"], ...}` needs both sets at once. A per-type enum cannot
  hold these without a catch-all variant that re-imports the flat field bag, and it would duplicate shared
  keywords (`title`) across variants.
- **Exhaustive per-keyword dispatch lives in the compiled forms.** The validator's compiled schema and
  the [Codegen intermediate representation](#codegen-intermediate-representation) lower each keyword to an
  enum variant and `match` exhaustively; the struct is their input.
- Competitor Rust libraries use a typed struct or a wrapped `Value`; none uses an enum of schema kinds
  ([research/synthesis.md](research/synthesis.md#1-schema-representation)).

**Only what the library reads is a field.** Every other key (keywords the model does not hold, `x-`
extensions, unknown keys) goes into `JsonSchema::extensions` and is written back after the fields, so a
parse and serialize loses nothing but key order. Unknown keys are never an error unless strict parsing is
on ([Drafts, dialects and vocabularies](#drafts-dialects-and-vocabularies)).

**`Deserialize` is hand-written**, not `#[serde(flatten)]` into `extensions`: flatten buffers the whole
object into serde's `Content` at every nesting level, and does not compose with `serde_json`'s
`arbitrary_precision` (the `arbitrary-precision` feature, [Numbers](#numbers)). One macro table generates
the field list, so the keys held and the keys parsed cannot drift apart.

**`null` is a wrong type, not an absent key.** A field reads its present key as the keyword's type, not
as serde's `Option`, which reads `null` as `None`: `"enum": null` is kept raw in `extensions` like
`"enum": 5` and is a parse error ([Keyword values](#keyword-values)), instead of a schema that drops the
constraint and accepts everything. Only an absent key leaves a field
`None`. `null` stays a value where a keyword takes data: `const`, `default` and the members of `enum` and
`examples`. A keyword the model does not hold is read raw by the validator, which reports `null` there as
it reports any other wrong type.

**`Schema = Bool | Object`** at every subschema position and for a whole document, so `true` and `false`
need no special case anywhere. Boolean schemas are accepted in every draft, draft 4 included, which
defines them only for `additionalProperties`: a boolean there is an invalid draft-4 schema with undefined
behaviour, and reading it as in later drafts changes no valid schema's meaning.

### Settings and spec version

- **One parse entry point.** `Schema::new_from_*` (with `JsonSchemaSettings`) and `TryFrom` (default
  settings) are the only ways to parse a document. Codegen, the CLI and the macro take the `Schema` they
  return, so draft resolution, strict parsing and the metaschema check happen in one place.
- **A leading byte order mark is skipped** wherever JSON text is read: `Schema::new_from_*`,
  `schema_value_from_*`, `FileRetriever`, `HttpRetriever`, the CLI's payloads and `--cgs-patch` file, and
  the playground's panes, all through the public `skip_bom` and `skip_bom_bytes`. The playground's positions still count it, one
  column on the first line, because its editor holds the character and places the caret by it. Windows tools write one by
  default (PowerShell's `Out-File -Encoding utf8`, Notepad's "UTF-8 with BOM"), and
  [RFC 8259 §8.1](https://www.rfc-editor.org/rfc/rfc8259#section-8.1) lets a parser ignore it. Only the
  first character: a second BOM, or one after whitespace, is still invalid JSON. Rejected: an error that
  names the BOM, since editors show such a file as plain JSON. `serde-saphyr` already skips one in YAML.
- **Settings follow the pipeline stage.** `JsonSchemaSettings` decide how a schema is read (draft,
  dialect overrides, strictness); `CodeGenSettings` decide what codegen writes and are
  language-agnostic, passed to every `CodeGenBackend`. The CLI's flag prefixes mirror them: `--jss-` for
  JSON Schema settings, `--cgs-` for codegen settings.
- **`SpecVersion` has a variant for every vendored draft**, 00 through 2020-12, and each runs by
  its own rules. How a draft is chosen and what each one changes is in [Drafts, dialects and vocabularies](#drafts-dialects-and-vocabularies).

### Diagnostics

Every error and warning the library, the CLI and the playground report has an entry in one registry,
`json_schema_rs::diagnostics` (decided in goddtriffin/json-schema-rs#788).

- **Code and name.** A code is `JSRS`, a two-digit area, then a three-digit number: `JSRS02001`. The
  areas are 01 parsing, 02 lint, 03 codegen, 04 validation, 05 reverse codegen, 06 `$ref`, 07 formats,
  08 CLI and 09 playground (what the page reports itself). Severity is not part of the code. Names are kebab case; a validation diagnostic is named
  after its keyword (`min-length`), and a lint rule keeps its rule name. Codes and names are
  `&'static str`.
- **One source of truth.** The `registry!` table makes each entry a `&'static Diagnostic` constant and
  lists them all in `ALL`, which serializes for the docs pages and `--allow`. Its tests check that codes
  and names are unique and well formed, that each area is numbered from 001 without gaps, and that the
  registry matches `src/diagnostics.txt`, the append-only ledger of every code ever assigned, one
  `CODE name lifecycle` line each. A retired entry is marked deprecated, then removed, and stays in the
  registry and the ledger: a code is never given to another diagnostic.
- **The ledger is checked against `main`.** `scripts/check_diagnostics_ledger.sh`, in `make lint` and
  `make test`, fails when a line of `origin/main`'s ledger was deleted or renamed, or its lifecycle moved
  back (active, deprecated, removed is the only order). It skips when `origin/main` has no ledger.
- **Every error type implements `HasDiagnostic`.** A unit or field variant maps to its entry with one
  exhaustive `match`; a wrapper or a list of errors gives its first inner error's. A test checks that
  only the registry builds a `Diagnostic` (no other crate can: it is `#[non_exhaustive]`), so nothing is
  reported without an entry. A problem the same entry covers in several places (an invalid
  keyword value, read anywhere) shares one code; distinct problems never do. Settings that cannot be
  applied are `CustomizationError`s, one variant and code each, and the reverse generator's errors keep
  their own codes in its `DiagnosticKind::Generator { code }`.
- **Each problem of a list keeps its code.** `HasDiagnostic::problems` flattens an error into
  `(diagnostic, message)` pairs: a list (and a wrapper of one, such as `CodeGenError::Batch` or
  `SelfValidation`) gives one pair per entry, its message after the wrapper's prefix. The CLI and the
  playground print one line per pair, so two registry errors in one schema show two codes.
- **Messages show keys escaped and cut.** A schema or an instance may come from anyone, so a key in a message
  has its control characters, line separators and text-direction marks written as JSON escapes (`\u001b`), and
  is cut after 128 characters (`...`), the limit quoted values have. A location (a JSON Pointer) in a message
  is escaped but never cut, since a cut one leads nowhere. The errors' values and the JSON output's locations
  hold the text as it is.
- **Display stays the plain message.** The library's `Display` text is unchanged; output layers add the
  label. `Diagnostic::label` gives the rustc form, `error[JSRS04015] min-length: <message>`, and
  `Diagnostic::url` the page that explains it,
  `https://jsonschemars.com/diagnostics/jsrs04015-min-length`. Rejected: putting the code in every
  `Display`, which would put it twice in messages that nest another error's.
- **The registry's severity is the usual one.** A few diagnostics are reported at either severity (a
  `cfg_attr` that hides a derive is an error for the root type and a warning elsewhere); `label_as`
  takes the severity the caller reports.
- **Validation costs nothing more.** A `ValidationError`'s entry is chosen when it is asked for, from its
  kind and, for kinds two keywords share (`contains` and `minContains`, `anyOf` and `oneOf`), the last
  segment of its keyword location. A `false` subschema is named for the keyword it sits under, read
  from the keyword location from the root (`items`, `prefix-items`, `additional-items`,
  `unevaluated-items`, `properties`, `pattern-properties`, `dependent-schemas`); the root and other
  keywords keep `false-schema`. Validation stores nothing new and looks nothing up. Output units
  carry optional `code` and `name` fields, filled only for error units.
- **The CLI labels every stderr line** and ends with `For more information about <CODE>, see <url>`
  once per code it showed, on success or failure, as rustc does. clap's own errors are `usage`. `lint`
  findings drop their `[rule]` suffix in text output, since the label names the rule; `--output json`
  keeps `rule` and adds `code` and `name`. A problem with the schema under `validate` reads
  `error[CODE] name: schema: <message>`.
- **The playground** shows each problem's code and name before its message, linked to its page; its
  report JSON carries `code` and `name`.
- **Every entry says how to fix it, and most show it.** `Diagnostic::fix` is a sentence or two on what to change,
  or on what to do instead when the input is not at fault (a bug, a full disk). The registry does not compile an
  entry without one. `Diagnostic::example` is an input that reports the entry and the same input fixed, of the
  kind the reader has in front of them: `Example::Schema`; `Example::Instance` with its schema (or
  `Example::InstanceText`, for an instance refused while its text is read, with `reject_duplicate_keys` on);
  `Example::Rust`; `Example::Command`, a `jsonschemars` command line and the files it reads, where the options are
  at fault; and `Example::File`, one of those files, where the options only make the problem reachable.
- **Every example is run.** The failing input reports its entry and nothing else, and the fixed one neither it nor
  any error, so the website never shows an example that stopped working. The library's tests run schemas
  and instances; the macro crate's run the Rust its derive and `json_schema_to_rust!` refuse; the CLI's run the
  command lines and the Rust that reverse codegen reads, as the CLI always has `from-rust` and the library may not.
- **An entry without an example is on a list with the reason** (`WITHOUT_EXAMPLE` in the registry's tests): it needs
  a compiled program (its own calls, generated code at run time, custom keywords, a hand-written `ToJsonSchema` or
  a transform), crates of two releases, a feature that is off by default, a retriever, the playground's page, or a
  bug or missing Cargo; its input is too large to show or is not text; or it is the CLI's closing line. The test
  fails for an entry in neither place and for one in both.
- **Help text is not in a program that doesn't ask for it.** `Diagnostic` holds only what a message needs. Fixes and
  examples are in a table of their own that only `fix`, `example` and the entry's serialization read, so the linker
  drops it from the CLI, the playground's wasm and any program that only reports diagnostics. Rejected: fields of
  `Diagnostic`, which put every text in each of them.
- **Compile errors carry the label in their message** (goddtriffin/json-schema-rs#792): rustc prints
  `error: [JSRS05031] unknown-attribute-key: <message>`, so the severity is not repeated, and there is no
  link, which would add a line to every error. `json_schema_to_rust!` depends on the library and labels from
  the registry. The derives and `json_schema_rs_reverse_core` cannot (without the macro's `codegen` feature
  there is no library to depend on, and the library depends on the reader), so the codes they use are
  written again in `json_schema_rs_reverse_core/src/codes.rs`. `json_schema_rs/tests/compile_error_codes.rs`
  checks that table against the registry. Rejected: `include_str!` of the ledger (a file outside the crate
  directory is not in the published package, and parsing it would cost every derive), a crate of codes shared
  by all three (one more crate to publish for a short table), and one code for every compile error.
- **What syn raises gets the entry point's code.** Malformed Rust is `rust-syntax`, an attribute that does not
  parse `invalid-attribute`, and malformed `json_schema_to_rust!` input `invalid-macro-input`. A narrower place
  labels first where it knows more: inside a setting's value it is `invalid-macro-setting`, and an attribute
  value of the wrong kind is `invalid-attribute-value`. `codes::coded` adds the code to each error without one
  and keeps the tokens it covers.
- **A compile error without a code fails a test.** `compile_error_codes.rs` reads the sources of the macro and
  the reader: every `syn::Error` they make takes its message from `label`, and only the one function that
  applies the fallback turns errors into tokens. The message is the only thing a `syn::Error` carries, so
  `from_rust` reads the code back out of it (`codes::split`) for its `DiagnosticKind::Attribute { code }`.
- **The playground page has codes for what the core cannot report**: a timeout, a failed worker, a share link.
  They are written in `static/script/lib/problems.ts`, which a test of the site checks against the registry.

### Website

jsonschemars.com is `json_schema_rs_website`, a webserver-base server, and `json_schema_rs_playground`, the
playground's core. The validator playground is at `/playground/validate`; `/playground` redirects there with
a 301. The codegen playground (schema in, Rust out) is at `/playground/codegen`, and the reverse codegen
playground (Rust in, schema out) is at `/playground/reverse-codegen`.

- **A page per diagnostic code** (goddtriffin/json-schema-rs#789). `src/diagnostics.rs` builds them at boot
  from `json_schema_rs::diagnostics::ALL`, so none is written by hand: `/diagnostics` lists every entry by
  area with its severity and lifecycle, and each entry has a static page at the path of `Diagnostic::url`
  (`/diagnostics/jsrs02001-unknown-keyword`), with its own title, meta description and `rel=canonical`, in
  the sitemap. Deprecated and removed entries keep their pages, marked as such. Any other spelling (the code
  in any case, the code followed by `-` and anything, or the name in any case) gets a server 301 to the
  page, and anything else under `/diagnostics/` the site's 404; redirects are not in the sitemap. Names
  never change, so there are no old-name redirects. Pages show no since-version (the registry has none).
- **The diagnostics are easy to find, and quieter than the playgrounds** (goddtriffin/json-schema-rs#813).
  The header links them outside the playgrounds' tabs, behind a divider, because they are a reference and not a
  playground; the link is current on the index and on every code's page. At 560px and below the three tabs
  fill the bar, so the link is hidden there, and the home page's section and the footer link the index. The
  home page shows one real message, which the server gets from the linter at boot, and the number of codes
  from the registry, so neither goes stale.
- **Every code the site shows links to its page.** Tests in `tests/site.rs` read every page, and the core's
  results for every registry example, and fail on a code outside a link to its own page. Exceptions: a code
  page's own heading, and code samples in `pre`.
- **One core, two places.** The core validates and renders the results' HTML. The server runs it natively
  to render the first view, the example already validated, so the page shows results with no script and no
  loading state. The page's module worker runs the same core as wasm for every later edit, so both draw the
  same markup and typing never waits on the main thread. Nothing leaves the visitor's device: the core reads
  no files and no network, and a `$ref` reaches only the documents the visitor gave it.
- **The worker coalesces.** The page sends one change at a time and waits for its report before sending the
  next, merging the changes made meanwhile. A burst of keystrokes costs at most two validations, not one per
  key.
- **A hung or failed worker is replaced.** A reply that takes over 10 s (a pathological pattern under the
  ECMAScript regex engine), or a worker that fails, gets the worker terminated and the reason shown in the
  results; the next change boots a new worker from the page's documents. An action the core refuses shows
  its error and does not stall the ones after it.
- **Timings come from `performance.now()`** in the worker: `std::time::Instant` panics on
  `wasm32-unknown-unknown`, and a timing is the one value the playground shows that is not a pure function
  of its input.
- **Errors per instance stop at 100** (`MAX_ERRORS`): a page of errors is enough to act on, and the rest
  would cost time on every keystroke. The results pane lists at most 1,000 entries across all instances
  (`MAX_RENDERED`) and says how many more there are, so a folder of thousands of invalid instances still
  draws quickly; the summary counts every one.
- **The root schema.** With several schema documents, the root is the one the visitor picks, else the only
  one no other document references, else a guess by name; the page says when it guessed.
- **Share links live in the fragment** (`#v1=`, the state deflated and base64url-encoded). A fragment never
  reaches the server, so a shared schema stays between the people who hold the link. `v1` lets the format
  change without breaking old links. A link's fragment is at most 64 KiB (longer links break in chat apps,
  mail clients and shorteners; the page says the state is too large instead), and a link that inflates past
  10 MB is refused unread. A link's settings must be ones the page offers; any other becomes the default,
  and a boot the core cannot read shows that error instead of results. Why a link did not open is known only
  after the server's example is on screen, so the notice lies over the bottom edge of the results and moves nothing.
  The browser Sentry SDK sends the page's URL with every event (request URL, navigation breadcrumbs, span
  data), so the playground registers an event processor (`lib/reports.ts`) that cuts every `#v1=` fragment
  out of each string an event holds before it is sent.
- **A dropped core download is not an error report.** A wasm fetch that gets no response (the network
  dropped, or leaving the page aborted it) is the visitor's connection, not a site fault: the page shows that
  the validator could not start, the next edit retries, and nothing goes to Sentry. A response that is not
  2xx is a site fault and is reported.
- **The editor is a plain textarea** with a line-number gutter, behind one small interface so it can be
  swapped: it makes the server-rendered page the working editor (no script swaps it out, so nothing shifts
  or waits at load), and at typical schema sizes it types as fast as CodeMirror 6, which wins only on
  documents of hundreds of kilobytes.
- **The codegen playground is the same core and the same page machinery.** The core's app holds one tool,
  picked by the boot (`"tool": "codegen"`), so the validator and codegen pages share one wasm file (one download, cached
  across both) and one worker, session, editor, layout and share-link format. It calls the library's
  own `generate_rust`, so the page shows the code the library generates, with the visitor's settings. Each
  schema is generated from `file:///<name>`, so relative `$ref`s between opened files resolve as they do for the
  CLI and the embedded schema URI names only the file; remote `$ref`s are not fetched, and the page says both. One schema gives its file as generated; several give one file
  with the shared items in `mod shared` and each schema in a module named after its file, as the macro lays
  them out, so there is one text to copy and one `.rs` to download. The page offers the dialect, the four
  settings that change what a reader sees most (self-validating types, constrained newtypes, builders,
  schema defaults) and the leniencies (`lenient_refs`, `lenient_booleans`, `lenient_draft3_keywords`), starting at
  the library's defaults; the rest keep the library's defaults. The output is
  highlighted by a small Rust tokenizer in the core (comments, strings, attributes, keywords, types, macros,
  numbers), so the server's first paint and the worker's updates draw the same markup with no highlighter
  script. Share links use the same `#v1=` fragment and the same Sentry scrub, which runs on every page.
- **The reverse codegen playground reads Rust as text.** `#[derive(ToJsonSchema)]` runs when Rust compiles,
  and compiling a visitor's Rust in the browser is out of reach, so the page runs the library's
  `rust_to_json_schema` (feature `from-rust`): it parses the source with `syn` and lowers the derived types
  through the derive's own model, so it writes the schema the derive would, live on every keystroke, through
  the same session, editor, layout and `#v1=` share links as the codegen page (boot `"tool": "reverse"`).
  What it cannot read (a macro, a hand-written impl, a type from another crate, a syntax error) is reported,
  each problem saying what and why with a hint, and its exact span underlined in the editor (a layer behind
  the textarea; the location button selects it); after a syntax error only syntax errors are listed, and
  past a cap a count stands for the rest. A problem that is in no place of the source (no type derives
  `ToJsonSchema`) has no location button. The last schema generated stays below the problems, dimmed and
  labelled as the earlier source's, so typing through a half-written line does not blank the output. The
  worker sends a schema to the page once, and the page builds the share link when it is asked for, so
  neither costs a keystroke. The first derived type is the root unless the source names one (`type Root = ..;`) or
  the visitor picks one; the page offers the target dialect and inlining definitions. The page has its
  own wasm (`reverse-worker.ts`). The playground crate's `schema` feature holds the validator and codegen
  tools and `reverse` holds this one; each wasm is built with one of them and the server with both. So the
  other pages do not download `syn`, and this one does not download the validator and Rust codegen. It is built at opt-level `s`, not `z`: it runs on every keystroke, and `s` takes about
  a fifth less time than `z` (the largest example's p95 is about 1 ms in the browser) for about 0.13 MB more
  gzipped download, on that page only. Level 3 is about 20% faster again but 0.4 MB larger. Six examples cover the derive's range (a documented struct; unit, internally and
  adjacently tagged enums; `Option`, `Nullable` and serde defaults; nested and recursive types; validation
  attributes; maps, sets, `serde_json::Value` and the `chrono` and `uuid` types), each a Rust file in
  `json_schema_rs_website/reverse/` with its schemas in all seven target dialects in the JSON file beside it.
  `tests/reverse_examples.rs` compiles every example with the real derive and fails when a schema file
  differs from what `SchemaGenerator` writes (`make update_reverse_examples` rewrites them), and fails when
  the page's reader gives anything else for the unedited example, so the reader and the derive cannot drift
  apart on what the page shows first; the `collections` example's derive check runs in the builds with the
  website's `chrono` and `uuid` features, which `make test` runs. "Validate" carries the schema (and the
  example's valid instance, while the example is unedited) to the validator in a `#v1=` share link; it is
  hidden for the `OpenAPI` dialects, whose schema objects the validator does not take as documents. The
  header names the page "Reverse codegen", shortened to "Reverse" on phones so three tabs fit beside the
  GitHub and maintainer icons.
- **The home page sells with the real thing.** Its small playground is the validator playground's core
  behind the same session module (`lib/validator.ts`), with one schema and one instance and no settings; the
  server renders the example already validated, as on the full page. Its boxes have fixed heights, so
  validating never moves the page. The worker and its wasm load only once the playground nears the viewport
  or takes focus, so a visitor who never scrolls there downloads none of it. "Open in the full playground"
  carries the documents over in a share link, rebuilt after each edit, so continuing takes one click.
- **Charts and compliance are read from the committed results** when the server compiles
  (`json_schema_rs_benchmark/results.json`, `json_schema_rs_differential/results.md`), so the page cannot
  disagree with the files it links, and a refreshed run updates the page with no edit. The charts are
  server-rendered SVG in table rows (tool, bar, value): no chart script, text that keeps its size on a
  phone, and a table that is its own accessible view. Three charts: validating in process (the hot path),
  and codegen and reverse codegen through the CLI (where the other languages' tools are). Each bar is the
  tool's geometric mean of its medians over the fixtures every tool in the chart completes (the caption
  names them; the CLI `startup` row is left out), so no single fixture, picked or lucky, decides the order.
  Under each chart a line counts who wins each contested fixture outright, by the benchmark report's rule
  (lead over the runner-up beyond 3% and the summed standard deviations), so it matches the report's
  category winners; ours is shown wherever we lose. Bars scale linearly from zero to the slowest tool, with
  a 1% floor so a bar hundreds of times shorter stays visible; the exact value sits beside each bar.
- **Content-Security-Policy.** Scripts run only from this origin or with the response's nonce.
  `'wasm-unsafe-eval'` lets the worker compile the core and allows nothing else; `'unsafe-eval'` is never
  set. Plausible and the browser Sentry SDK are relayed through the site's own origin, so `'self'` covers
  them; Cloudflare's analytics beacon is the one other origin. The policy goes into webserver-base's
  `SecurityHeaders`, which sends it as one header with `frame-ancestors 'none'` merged in, along with its
  defaults (`nosniff`, `X-Frame-Options: DENY`, a strict referrer policy, and a permissions policy that denies
  camera, microphone, geolocation, payment and USB). The site keeps every default: it is never framed, and it
  uses only file reading, drag and drop, a module worker with wasm, and clipboard writes, which none restrict.

### CLI memory

Most of a short `jsonschemars` run's peak memory is the binary itself: Linux maps file pages in 64 KB windows
around each first touch, so a run pays for every window its code touches, not for the code it runs. Codegen
runs functions on about 2.8 MB of pages spread over the whole text, so code it never runs costs memory wherever
it sits between code it does.

- **Code is linked in groups by who runs it.** `jsonschemars/cold_code.ld`, passed by `jsonschemars/build.rs`, puts
  ahead of the shared code: what most commands never run (backtraces, YAML, schema generation with `syn`), what only
  codegen runs, what only validation runs, and what few inputs reach. Otherwise rustc orders a crate's functions by
  definition and shared generics by name, which interleaves them all, and the Rust-source reader and the schema
  generator raise every other command's peak by 15 to 17%. Grouping the rare code alone leaves `cargo install`
  builds 1 to 4% higher, from the relocations and generics that code adds; the other groups win that back.
- **A linker script in a build script**, because it reaches `cargo install` (a profile or a `.cargo/config.toml` in
  this workspace does not) and the generic functions of `syn` and the standard library (an attribute cannot).
  It only moves functions: the code in them is the same.
- **Optimized Linux builds only, and only where the linker takes the script.** mold and gold do not, and either can be
  the system's `ld` with nothing in the build's settings naming it. So the build script first links an empty program
  with the same compiler, target, linker, flags and script, and leaves the script out if that fails. Anywhere else,
  or with `JSONSCHEMARS_NO_LINKER_SCRIPT=1`, the binary links as usual and only uses more memory.

### Release

A `v*` tag runs `.github/workflows/release.yml`, which [dist](https://github.com/axodotdev/cargo-dist) generates
from `dist-workspace.toml`; `make release VERSION=x.y.z` makes the tag (`make help` lists the steps).

- **dist, not hand-written scripts.** One config gives the archives, checksums, shell and PowerShell installers,
  the Homebrew formula, the npm package and the MSIs for eight targets, and the cargo-binstall layout follows
  its archives. The channels dist lacks (crates.io, ghcr.io, winget, Scoop) are reusable workflows it calls
  (`publish-*.yml`), so one tag and one workflow run publish everything.
- **No long-lived registry tokens where a registry has trusted publishing.** crates.io and npm publish
  through GitHub Actions OIDC; ghcr.io uses the run's own `GITHUB_TOKEN`. Only the channels that push to
  another repository (the Homebrew tap, the Scoop bucket, winget-pkgs) need a token.
- **The version is bumped through a PR.** `main` is never pushed directly, so step 1 opens a release PR and
  step 2, after it merges, tags `origin/main`. Each step is a dry run unless `RELEASE=1`, which runs on `main` only;
  step 2 also needs CI green on the commit it tags, and the workflow's plan job fails unless that commit is on `main`.
- **Nothing in the workflow runs unverified code.** Every action is pinned to a commit SHA (dist's through
  `github-action-commits`), and dist is installed from its release archive checked against a pinned sha256
  (`scripts/install_dist.sh`), not its piped installer. dist 0.33.1 has no setting for the installer or the `main`
  check, so `make release_generate` patches them into what dist generates (`scripts/release_generate.sh`, which fails
  if dist's text changes), `allow-dirty = ["ci"]` lets dist accept the patched file, and `make test` fails if a
  `uses:` is unpinned or `release.yml` loses a patch (`scripts/check_workflows.sh`).
- **Publishing reruns cleanly.** `publish-crates.yml` publishes the four crates one at a time, in dependency order, and skips any
  version crates.io already has, so a rerun after a partial failure finishes the rest.
- **A channel that needs a manual first version is skipped until it has one.** npm trusted publishing can be set up
  only on a package that exists, and winget-pkgs takes a new package only by hand. `publish-npm.yml` publishes
  only when the registry has the package (a 404 skips with a notice), and `publish-winget.yml` only when
  winget-pkgs has its manifests directory; any other answer fails the job. A failed npm job would stop the winget and
  Scoop jobs, which run only once every publish job passes.
- **Release binaries carry every feature but two.** `http` brings a TLS stack that builds C code, which every
  cross-compiled target would have to carry (`cargo install --features http` has it); `arbitrary-precision`
  changes how every number compares, which is a choice, not an addition.
- **The image is the static musl binary on `scratch`**, compiled on the build machine for each platform (no
  emulation): the release build has no C dependencies, so rustc links it with its own self-contained musl.

## Testing

Correctness is checked three ways: the official suite as a gate in `make test`, our own tests (known
failures, codegen scenarios), and the differential harness against other implementations. Speed and
memory are measured by the benchmark harness. How to run each harness is in its README; this section
holds the reasons behind them.

Competitor code stays out of the library crates ([Crates](#crates)); where a comparison needs a
competitor's trait (a schemars model of a `Nullable<T>` field), the harness adapts on its side.

### Official JSON Schema Test Suite

The [JSON Schema Test Suite](https://github.com/json-schema-org/JSON-Schema-Test-Suite) is a gating test
in `make test` (`json_schema_rs/tests/json_schema_test_suite.rs`). It is the Docker-free, cargo-native
regression gate; the [Differential-testing harness](#differential-testing-harness) is the
cross-implementation view. Both run the same pinned suite commit.

- **Every case, once per draft it applies to.** The suite keeps all drafts' cases in the same files and
  tags each with a `compatibility`; the gate runs drafts 3, 4, 5, 6, 7, 2019-09 and 2020-12, required and
  `optional/` (not the unaccepted `proposals/`), each with that draft as `default_spec_version` (a
  schema's own `$schema` still wins). The matching follows the suite's own algorithm, in one module
  shared by every reader of the suite, so the gate and the annotation-suite gate cannot disagree on
  which cases apply.
- **The suite does not name draft 5.** Draft 5 has draft 4's keywords, so the gate runs draft 4's cases on
  it, except the one that says `1.0` is not an integer ([Drafts](#drafts-dialects-and-vocabularies)).
- **The suite starts at draft 3.** For drafts 0 to 2 our own tests (`json_schema_rs/tests/drafts0_to_2_*.rs`) go through their
  texts rule by rule instead, and the official metaschemas decide what loads
  ([Drafts 0 to 2](#drafts-0-to-2)).
- **Tags are handled deliberately.** `format-assertion` and `format-annotation` select the
  [`format`](#format) mode the suite asks for; an unknown tag fails the run, so a new tag is never
  silently ignored.
- **Default settings, as consumers run them.** Strict parsing (`disallow_unknown_fields`) is not used:
  the suite gives schemas keys their draft does not define (`$comment` in draft 4 and 6, `const` in
  draft 4, `optional/unknownKeyword.json`) precisely to check they are ignored, and strict parsing
  rejects them ([#142](https://github.com/goddtriffin/json-schema-rs/issues/142)).
- **The suite doubles as a consistency oracle.** It is the broadest corpus we have, so each case also
  checks that `validate` and `is_valid` agree and that the dereferenced and canonicalized forms of the
  schema give the same verdicts. A disagreement fails the case whatever the manifest says.
- **External schemas.** Each group's schema gets a `Registry` whose retriever serves that group's own
  `externalSchemas`, as the suite specifies (it has no shared `remotes/` folder). A custom metaschema
  (`vocabulary.json`, `optional/format-assertion.json`) is found the same way.
- **A panic fails its case, not the run**, so one crash cannot hide every other result.

**Known-failure manifest.** `json_schema_rs/tests/suite_xfail.json` lists every case that fails; the
`arbitrary-precision` build reads `suite_xfail_arbitrary_precision.json` (exact numbers pass cases the
default build fails), and `make test` runs both builds. The run fails on an unexpected failure, an
unexpected pass, and a stale entry (a case no longer in the suite). So the manifest changes only
deliberately, and a reviewer sees every change in the diff. How to update it is in the
[contribution guide](.claude/skills/contribution-guide/SKILL.md) (*Official suite gate and known
failures*).

**Latest suite and Bowtie.** The repository tracks the newest suite and the newest Bowtie, and adapts
its readers when either changes how it works (a new layout, property or tag), never the reverse.
Pinning an older Bowtie was rejected: it would measure us with a harness and suite nobody else runs.
The suite itself is pinned (`SUITE_REV` in `research/scripts/clone-json-schema-test-suite.sh`) only
because the manifest is keyed to one revision. **Bumping the suite:** set `SUITE_REV` to the latest
commit, run `make vendor_test_suite update_suite_xfail`, review the manifest diff (a new failure is a
real bug: file it), and refresh `make differential`.

### Competitors' test schemas

`make harvest` (`json_schema_rs/tests/harvest.rs`) runs codegen on every schema the competitor code
generators test with, read from their clones under `research/repos/`. The aim is that we generate from
anything they do.

- **Pinned.** `research/harvest-pins.txt` holds one commit per clone, and `make harvest` puts each clone
  there first (cloning a missing one; no network when nothing moves), so a failure is a change of ours,
  never of theirs. `make harvest_update` moves the pins to the latest upstream commits: run `make harvest`
  after it and review what the new schemas do. Without a deliberate bump, new upstream schemas go unseen.
  `make research_clone` still takes every clone to its latest commit, for the research reports.
  Both refuse a clone with local changes, or with commits on no branch: moving it would lose them, and
  the harvest would read them as the competitor's files.

- **Manifest, not copies.** `json_schema_rs/tests/harvest.json` lists each clone's schema directories,
  file extension and default draft (the draft the competitor assumes without `$schema`). Vendoring
  thousands of files under several licences was rejected; the run reports a stale entry when a new pin
  moves a file.
- **What is left out.** `exclude` names files that are not schemas to generate from, each with a reason:
  instances and templates, schemas the competitor expects to fail, refs to missing files or the network,
  and inputs our documented decisions reject (non-ECMA regexes, numbers beyond `f64`, invalid keyword
  values, duplicate keys).
- **Known failures.** `xfail` names files that must fail, each with its reason and the texts its error
  lines contain. A pass is an error, so a fix must remove its entries, and so is another error, so a bug
  elsewhere in the same file still shows. They are files we should accept but do not, each with its issue;
  files we reject on purpose although their competitor accepts them (the `$ref` spellings of #778 that
  would need a guess, the duplicate keys of #779), each linked to the issue that decided it, so the decision
  stays visible beside the schemas it costs; and invalid schemas, whose error is worth checking. Prefer it
  to `exclude` for a schema we must refuse.
- **Settings.** `settings` names files generated with an opt-in leniency on (`lenient_refs`,
  `lenient_booleans`), because the competitor reads their non-standard spelling. Every other file gets the
  defaults, so the run still measures strict reading. `inputs` names files of the same directory given to codegen
  beside a file, for a `$ref` to an `$id` embedded in one of them.
- **Loaded together.** Competitors' tests load a directory's schemas at once, so a `$ref` to another
  file's root `$id` is served from that file (the nearest one, when several directories declare it). Otherwise each file resolves on its own, through a
  `FileRetriever` rooted at its clone.
- **Out of `make test`.** It needs the clones, which are not in the repository.

### Known failures

Every open bug has at least one regression test that asserts the **correct** behaviour, wrapped so it
passes while the bug is present and fails as soon as the bug is fixed: the same "unexpected pass" rule
as the suite manifest. A fix therefore cannot land unnoticed, and nothing that passes can silently
break. Bugs the suite also covers have both a dedicated test and manifest entries.

- **Two files.** Validator, parser and codegen bugs live in `json_schema_rs/tests/known_failures.rs`,
  derive bugs in `json_schema_rs_macro/tests/known_failures.rs`. They are separate test crates, so each
  carries its own copy of the helpers. A helper no open bug uses carries `#[expect(dead_code)]` or a harness self-test; the attribute
  becomes an error once a test uses it, so it cannot outlive its reason.
- **`known_failure`** catches a panic in-process.
- **`known_failure_in_child_process`** is for bugs that abort the process (stack overflow) or never
  terminate: an abort would take down the whole test binary and a hang would stall it, so the test
  re-runs itself as a filtered child with a timeout. A crash, non-zero exit or timeout is "still
  failing". A clean exit without the pass marker (a wrong test name) fails the test, because otherwise
  a typo would read as "still failing" forever.
- **Repro shapes hold memory flat while they hang.** A shape that allocates while it hangs would
  exhaust memory before the timeout; such a bug is tested by its fix's golden tests instead.

Naming, unwrapping on a fix, and adding a test when filing a bug are process rules: see the
[contribution guide](.claude/skills/contribution-guide/SKILL.md) (*Test names describe behaviour*,
*Official suite gate and known failures*).

### Codegen tests

Codegen is reachable through four entry points (library API, `jsonschemars generate`, the
`json_schema_to_rust!` macro, and the generated code a user compiles), and each can drift from the
others. So every codegen **scenario** (a named situation: a required string, a hyphenated key, a
dedupe) is tested on every frontend it applies to, and a new frontend gets every existing scenario.
The rule is in the [contribution guide](.claude/skills/contribution-guide/SKILL.md) (*Codegen scenario
× frontend coverage*); the tests themselves show the coverage.

- **Golden strings compare the whole output**, so any change to generated code shows up in review.
- **Generated code is built and run, not only compared.** A golden string cannot show that the output
  compiles, deserializes, round-trips or rejects what it should.
  `generated_rust_build_and_deserialize_all_scenarios` (`json_schema_rs/tests/integration.rs`) writes every
  scenario as a member of one workspace, builds it once (so the library and macro path dependencies compile
  once, not per scenario), and runs each member's assertions. Each run deletes the previous run's sources and
  programs when it starts, not when it ends: the last run stays open to inspection, and the disk never holds
  two. The compiled dependencies stay, so a run does not rebuild them.
- **The same workspace is the lint gate.** It runs clippy with the strictest lint set and rustdoc with
  `-D warnings` over the generated code; see [Lint-clean output](#lint-clean-output) for why and
  AGENTS.md (*Dependencies*) for keeping the set current.

### Differential-testing harness

The suite gate checks us only against the suite's expected values, so it cannot tell an ambiguous case
from our bug. `json_schema_rs_differential` (`make differential`) asks whether we return the same
verdicts as mature implementations, across languages, and whether our error messages are as useful.
Setup, prerequisites, output files and the competitor list are in
[its README](json_schema_rs_differential/README.md).

- **Bowtie is the source of truth for verdicts.** [Bowtie](https://github.com/bowtie-json-schema/bowtie)
  is the JSON Schema organization's cross-implementation harness, so our numbers are measured the way
  every other implementation's are. We use it as it works out of the box, with no extra pass for
  cases it skips: it runs only the format cases whose tag it expects for a dialect (no
  `format-assertion` cases, no `format-annotation` before 2019-09). The in-repo gate runs them all, and
  `results.md` says so.
- **Draft 3 has one competitor.** Of the implementations compared, only Python's `jsonschema` declares draft 3
  to Bowtie, so nobody else has a draft 3 figure and the majority there is its verdict alone.
- **No per-response timeout.** Bowtie's default stops waiting for a harness's response after a few
  seconds and then reads that late response as the answer to the next case, so one slow moment under
  machine load turns every later case of that implementation's run into an error, a different tail on
  every run. The driver therefore passes `read_timeout_sec=0` to every implementation, and the counts
  depend only on the inputs. A harness that truly hangs still fails the whole run through
  `DIFF_BOWTIE_TIMEOUT` rather than being counted.
- **The harness is built with `arbitrary-precision`.** Bowtie runs one binary per implementation, so
  the feature cannot be switched on per case. That build passes the whole suite with no expected
  failures (`suite_xfail_arbitrary_precision.json` is empty), so its figures show everything the library
  can pass; the default build differs only on big numbers ([Arbitrary precision](#arbitrary-precision)).
  The Dockerfile turns it on with `--features json-schema-rs/arbitrary-precision` for that one binary,
  not as a feature of the harness crate: the report builder's in-process message comparison links
  `jsonschema` and `boon`, and `serde_json/arbitrary_precision` would change their number handling too.
- **Blaze runs on the required suite only**: its harness sends a malformed response when a schema has a
  `$ref` it cannot resolve, which crashes or hangs Bowtie.
- **Coverage vs correctness.** Our harness parses with default settings, as the gate does. A schema we
  cannot parse is reported as a **skip** with a structured reason, never as a verdict; a keyword we do
  not implement is parsed and ignored, so it shows as wrong verdicts. Skips measure coverage, wrong
  verdicts measure correctness, and the unsupported reasons ranked by tests affected are the signal for
  keyword work. Only the first problem becomes the skip reason, so results stay comparable across runs.
- **Majority diff.** Each disagreement with the competitors' strict majority is listed with whether the
  majority matches the suite's expected value, which separates a likely bug of ours from an ambiguous
  case.
- **Error messages are compared in-process** against the `jsonschema` and `boon` crates, because
  Bowtie's protocol carries only valid/invalid.
- **Results are byte-deterministic** for the same inputs, so the committed `results.{json,md}` diff
  shows only real changes; the raw Bowtie reports are not committed.

### Benchmark harness

`json_schema_rs_benchmark` measures speed and memory. Its [README](json_schema_rs_benchmark/README.md)
covers the modes, cost, what each tier and operation measures, the build profile, the winner rule and
the env knobs; this section holds the reasons. `make benchmark_full` compares us with competitors and
refreshes the committed results (only before a release or when the maintainer asks; see AGENTS.md);
`make benchmark` (*Quick mode*) compares `main` with the PR on our library only; `make benchmark_smoke`
checks every cell without timing.

#### Two tiers

- **In-process** is the head-to-head for Rust: every tool is linked and called on in-memory inputs, so
  process startup and file I/O do not blur the operation. Every tool sits behind one `Adapter` trait
  and is timed, probed and heap-profiled by the same code. Peak heap is counted by `peak_alloc` (the
  workspace forbids `unsafe`, so we do not write our own `GlobalAlloc`); every tool runs under the same
  allocator, so memory is exact and deterministic.
- **CLI** is what a command-line user pays: startup, I/O, the work, exit. It is also the only tier for
  non-Rust tools, because in-process numbers across languages are not comparable. Node and Python boot
  slowly, which would dominate small fixtures, so each CLI table opens with a *startup* row that is
  reported and never contested.
- CLI details that keep the numbers honest: typify runs as the `cargo-typify` binary, not through
  `cargo`, so the dispatcher's process tree does not count; each cell is its own hyperfine invocation,
  because hyperfine carries peak RSS over across commands in one invocation.

#### Isolated builds

Cargo unifies a dependency's features across one build, so a competitor that turns on a feature of a
shared dependency changes every tool built with it. `corvus-json-schema` turns on serde_json's
`preserve_order`, which would change our maps (and, from a workspace member, reach `make test`).
jsonschema's compile-time validators and the reverse-codegen and generated-types models need the
fixture set at build time, which exists only once the driver has generated it. These therefore live in
`json_schema_rs_benchmark/isolated/`, outside the workspace, one build per feature. A schema the
`jsonschema` macro cannot compile would fail the whole build, so each is first compiled by the same
release's runtime validator and a rejected one becomes a compatibility failure.

#### Reverse codegen and generated types

- **Models are generated from the fixtures at bench time, never committed.** Our codegen writes one
  copy per tool, each carrying that tool's derive. The schemars copy restates every `#[json_schema(...)]`
  as the attribute a schemars user would write, so both derives describe the same constraints. A
  `Nullable<T>` field gets `#[schemars(with = "Option<T>")]`: the library implements no competitor trait
  ([Crates](#crates)) and the orphan rule keeps the models from doing it, and `Option<T>` under
  `#[serde(default)]` is the schema our derive gives `Nullable<T>`.
- **Build-time constraints.** The models are large, and rustc's front end is serial within a crate, so
  they are spread over shard crates, largest first, to compile in parallel. The isolated crate's tables
  reference the shards' statics rather than copying them: a copy would get its own function pointers,
  whose generic instances would be compiled again in every binary
  ([#112](https://github.com/goddtriffin/json-schema-rs/issues/112)). The model-exclusion file is
  written only when its content changes, because every shard's build script reruns on its modification
  time. A model that fails to compile is found with `cargo check` only after the build fails, since
  failures are rare and a check before every build costs more.
- **Correctness probes.** An emitted schema must compile in our validator and accept every valid
  instance of the fixture, so a fast but wrong schema is never timed. Generated types must accept the
  valid instance and reject the invalid one through `TryFrom`; a valid instance our types reject is a
  codegen bug and is filed. `deserialize_valid` (plain serde) has no invalid counterpart, because plain
  deserialization does not promise to reject an invalid instance.
- **Not benchmarked:** `facet-jsonschema` ([README, *Considered, not
  benchmarked*](json_schema_rs_benchmark/README.md#considered-not-benchmarked)).

#### Fair comparison

- **One build profile for every Rust tool** (`profile.toml`: one codegen unit, thin LTO; reasons in the
  [benchmark README, *Build profile*](json_schema_rs_benchmark/README.md#build-profile)). It is a config-file
  profile, not a `Cargo.toml` one, because only that reaches the isolated crate's own workspace and the
  competitor CLIs' own packages.
- **Full error-report APIs.** Every validator is called through the API that collects every error, in
  both verdict paths, with default settings, so no tool gets a cheaper boolean path. valico counts as
  valid only with no error and no unresolved `$ref`, because it otherwise reports an unresolvable
  reference as valid.
- **Every codegen cell ends at Rust source text**: token-stream generators are pretty-printed the same
  way typify's CLI does. `jsonschema_code_generator` reads schemas only from files, so its timing
  includes the read; the fixture path in its messages is rewritten so the committed report is
  machine-independent.
- **Wrappers for tools without a usable CLI** mirror `jsonschemars validate`'s flags and exit codes and
  keep the library's defaults: ajv (ajv-cli is unmaintained, takes one draft per run instead of reading
  `$schema`, and its strict mode rejects valid schemas; the wrapper sets `strict: false`, a lint rather
  than spec behaviour, and loads only the ajv class the draft needs, as an application does),
  python-jsonschema (its CLI is deprecated) and fastjsonschema (no validation command). boon gets
  `boon_validate` because boon-cli cannot register documents by `$id`. datamodel-code-generator runs
  with `--formatters builtin` so it does not shell out to black and isort.
- **Only correct cells are measured**, so a fast failure never looks like a fast result.
- **Hermetic.** A fixture vendors the documents it references; one that needs any other document is not
  measured. Without network a tool would fail to resolve; with it, the measurement would include the
  download. Beyond `$ref`, a tool may fetch other documents (an unrecognised `$schema` meta-schema), so
  each CLI correctness probe runs with the network denied (`sandbox-exec` on macOS, `unshare -rn` on
  Linux); timed runs are not sandboxed, because the sandbox adds milliseconds per process. Linked
  crates are built without HTTP resolution. A tool that can read the vendored documents in any
  offline way gets them: datamodel-code-generator registers no extra documents, but resolves remote
  `$ref`s from a local host/path mirror (`--http-local-ref-path`), so the driver lays the resources
  out there under their `$id` before timing instead of failing its cells.
- **Winners only when the data supports one** (rule in the README), so noise never crowns a tool.
- **Hard failures rather than silent gaps.** A missing required tool aborts the run, because omitting a
  competitor would misrepresent the comparison. Every competitor must be its newest stable release, so
  we never optimize against a target that has already moved.
- **Fixtures.** Synthetic fixtures are generated deterministically on every run and sized so timing
  noise does not dominate. Each invalid instance breaks exactly one rule at its last or deepest point,
  so a validator that stops at the first error still traverses the whole document.

#### Smoke mode

Correctness only, no timing, so it can run as often as a test. It builds in debug: nothing is timed, the
cold build is much shorter, and generated code runs with debug assertions and debug-sized stack frames,
which catches bugs the release build hides. Every cell of our tool passes, so it needs no baseline.

#### Quick mode

`make benchmark` builds our library from the base commit (the merge base with `main`) and from the
working tree, and measures only our tool, cell by cell. Its mechanics, the A/A measurements behind each
choice and their numbers are in the README (*Quick mode*, *Cost*); the reasons:

- **Why the same session.** Comparing against `main`'s committed results from another day reads
  machine drift as change, on in-process cells and even on every tool's CLI startup row.
- **Why this design.** The machine is shared with other builds, benchmarks and sessions, and A/A runs
  (both sides one commit) found effects that move a cell with no code change: drift and bursts of load,
  the executable's path length, per-process memory layout, and (macOS, peak RSS) the executable's
  identity. Each has its counter (the README's table): interleaving each cell's rounds, summarizing a
  round by its lowest sample (the one no burst reached) and a side by the median across rounds,
  equal-length executable paths, no absolute path compiled into the bench, and a re-signed binary
  variant per CLI round.
- **Rejected alternatives.** A pooled lowest sample across whole-tier rounds is biased: under falling
  load, whichever side ran last got the quietest minutes. Whole-tier rounds disagreed with each other
  far more than rounds interleaved per cell. Raising the benchmark's scheduling priority does nothing
  (its main thread already runs at the highest QoS, and macOS has no core pinning). A run-wide
  calibration check would not fire: no run was slow as a whole.
- **Two stages.** Most cells do not move, and a short screening round is enough to tell a cell that
  might have moved; only those get full-length confirmation rounds. The screening gate sits below the
  3% rule and ignores the spread, because a cell screening misses is never measured again. A cell is
  timed alone (`BENCH_CELL`) because a criterion filter would still run every cell's correctness check.
- **Same paths for both sides' generated-types builds.** The isolated crate reaches the library through
  path dependencies, whose absolute paths cargo hashes into every symbol; built from different paths,
  identical code got different layouts and moved cells
  ([#129](https://github.com/goddtriffin/json-schema-rs/issues/129)). Both sides therefore build
  through the same symbolic links with remapped paths.
- **Functions aligned to 64 bytes.** A change moves the addresses of hot functions it never touches,
  and an identical function placed across a different cache-line or fetch-block boundary ran
  sub-microsecond cells up to 30% apart. The benchmark profile aligns every function on both sides
  (and every competitor) so placement luck stops reading as a regression; release builds keep the
  compiler's default.
- **Each side's own harness measures it**, so a PR that changes the library's API still compares; a CLI
  cell's commands are the working tree's, pointed at each side's binary.
- **Reverse codegen is left out**: its models take minutes to build per side.
- A cell that moved on code the PR did not touch is still noise: the PR body counts only cells on
  changed paths (AGENTS.md, *Pull request body*).

