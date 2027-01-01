<p align="center"><img src="/assets/logo.svg" alt="json-schema-rs logo" width="96" height="96"></p>

# json-schema-rs

**Every JSON Schema draft ever released. 100% spec compliant** ([proof](#compliance)).

Draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12. Validate, generate Rust types, or generate schemas
in any of them, from Rust or the CLI.

Try it in the browser at **[jsonschemars.com](https://www.jsonschemars.com)**. API docs:
[docs.rs/json-schema-rs](https://docs.rs/json-schema-rs).

Priorities, in order: **1** spec compliance, **2** speed, **3** memory, **4** generated code size.

| Tool | What it does |
|---|---|
| Validator | Validates JSON against a schema of any draft, following each document's `$schema` (2020-12 when absent). Reports every error, the standard output formats (flag, basic, detailed, verbose) and annotations. |
| Codegen | Generates Rust types from a schema of any draft: a library call, the `jsonschemars generate` CLI, or the `json_schema_to_rust!` macro. Generated types are **self-validating**: they check the whole schema, not just its shape. |
| Schema generation | `#[derive(ToJsonSchema)]` emits a schema from a Rust type, in any draft or OpenAPI 3.0 and 3.1. Draft 5 output is labelled draft 4, as draft 5 has no metaschema; sets need draft 2 or later. Also [from Rust source text](#generate-a-schema-from-rust-source), with nothing compiled. |
| Lint | `jsonschemars lint` and `json_schema_rs::lint::lint` report likely mistakes a schema's validation silently accepts: misspelt or other-draft keywords, a `required` property `additionalProperties: false` forbids, keywords ignored beside a `$ref`, a `format` that does not fit its `type`, unused definitions and more. |
| CLI | `jsonschemars`: `generate`, `validate`, `bundle`, `dereference`, `canonicalize` and `lint`. |

## Install

```sh
cargo add json-schema-rs json-schema-rs-macro
cargo add serde --features derive
cargo add serde_json
cargo install --locked jsonschemars  # CLI
```

`json-schema-rs` is the validator, codegen and schema generation; `json-schema-rs-macro` has
`json_schema_to_rust!` and `#[derive(ToJsonSchema)]`. Generated code uses `json-schema-rs`,
`json-schema-rs-macro`, `serde` and `serde_json`, so a crate that compiles it depends on all four.

A crate that only compiles code `jsonschemars generate rust` wrote needs no codegen. Without the default
`codegen` feature it builds sooner: the macro crate then compiles alongside the library instead of after it.

```sh
cargo add json-schema-rs@=<version> json-schema-rs-macro@=<version> --no-default-features
```

Or in `Cargo.toml`:

```toml
json-schema-rs = { version = "=<version>", default-features = false }
json-schema-rs-macro = { version = "=<version>", default-features = false }
```

Pin both to the same exact version with `=`: without `codegen` Cargo no longer keeps them in step, so a caret
requirement can pair a newer macro with an older library, and every derive then stops the build. Turn on the
features the generated code needs (`chrono`, `uuid`, ...) on `json-schema-rs`.

### Install the CLI

`cargo install --locked jsonschemars` builds the CLI from source. **Coming with the next release:**
prebuilt binaries for macOS, Linux (glibc and musl) and Windows, each on x86_64 and aarch64, through
every channel below.

If linking fails on Linux, set `JSONSCHEMARS_NO_LINKER_SCRIPT=1`: the build then leaves out the linker script that
lowers the CLI's memory use.

| Channel | Command |
|---|---|
| Shell (macOS, Linux) | `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/goddtriffin/json-schema-rs/releases/latest/download/jsonschemars-installer.sh \| sh` |
| PowerShell (Windows) | `powershell -ExecutionPolicy Bypass -c "irm https://github.com/goddtriffin/json-schema-rs/releases/latest/download/jsonschemars-installer.ps1 \| iex"` |
| Homebrew | `brew install goddtriffin/tap/jsonschemars` |
| npm | `npx @goddtriffin/jsonschemars --help`, or `npm install --global @goddtriffin/jsonschemars` |
| cargo-binstall | `cargo binstall jsonschemars` |
| winget | `winget install goddtriffin.jsonschemars` |
| Scoop | `scoop bucket add goddtriffin https://github.com/goddtriffin/scoop-bucket`, then `scoop install goddtriffin/jsonschemars` |
| Docker | `docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" ghcr.io/goddtriffin/jsonschemars validate -s schema.json -p data.json` |
| MSI, archives | [GitHub Releases](https://github.com/goddtriffin/json-schema-rs/releases) |

Some channels need a one-time manual step. Each release updates them after that.

| Channel | One-time step |
|---|---|
| npm | Published as `@goddtriffin/jsonschemars` (npm rejected the plain name as too similar to `jsonschema`). Trusted publishing is set up for `goddtriffin/json-schema-rs`, workflow `release.yml`; a release skips npm only if the package does not exist. |
| winget | The release skips winget until `microsoft/winget-pkgs` has the package. After the first release, submit its first version (`wingetcreate new` with the release's MSI URLs, identifier `goddtriffin.jsonschemars`). |
| Docker | The first push creates `ghcr.io/goddtriffin/jsonschemars` as a private package; make it public in its package settings. |

The prebuilt CLI has the `chrono`, `uuid`, `indexmap` and `linear-regex` features.
`--allow-remote-refs` needs the `http` feature: `cargo install --locked jsonschemars --features http`.

### Cargo features

Every feature but `codegen` is off by default.

| Feature | Crates | Effect |
|---|---|---|
| `codegen` | lib, macro | On by default. Codegen (`generate_rust`, `sanitizers`) and `json_schema_to_rust!`. Generated code and the derives do not need it. |
| `uuid` | lib, macro, CLI | Codegen types `format: "uuid"` as `uuid::Uuid`. |
| `chrono` | lib, macro, CLI | Codegen types `format: "date-time"` and `"date"` as `chrono` types; `ToJsonSchema` covers them. |
| `indexmap` | lib, macro, CLI | Codegen can type `uniqueItems` arrays as `indexmap::IndexSet`. |
| `arrayvec`, `bigdecimal`, `bytes`, `either`, `jiff`, `raw_value`, `rust_decimal`, `smallvec`, `smol_str`, `url` | lib, macro | `ToJsonSchema` for the crate's types (`raw_value`: `serde_json::value::RawValue`), as schemars' `*1`/`*04` features do: `schemars/rust_decimal1` becomes `rust_decimal`. |
| `arbitrary-precision` | lib, macro, CLI | Exact numbers beyond 64 bits. Turns on `serde_json/arbitrary_precision`, which changes number handling for every crate in your dependency graph, so it is off by default ([why](DESIGN.md#arbitrary-precision)). |
| `http` | lib, CLI | Retrieves `http:` and `https:` documents a `$ref` names (`HttpRetriever`). |
| `linear-regex` | lib, CLI | `RegexEngine::Linear`: linear-time `pattern` matching for untrusted schemas. |
| `from-rust` | lib | `rust_to_json_schema`: [a schema from Rust source text](#generate-a-schema-from-rust-source), without compiling it. The CLI has it built in. |
| `async` | lib | `RegistryBuilder::async_retriever` and `build_async`: fetches referenced documents concurrently. |

## Usage

### Validate

```rust
use json_schema_rs::{CompiledSchema, Registry, Schema};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let schema: Schema = Schema::try_from(&json!({
        "type": "object",
        "properties": { "name": { "type": "string", "minLength": 1 } },
        "required": ["name"]
    }))?;
    let registry: Registry<'_> = Registry::builder().build(&schema)?;
    let compiled: CompiledSchema = CompiledSchema::new(&registry)?;

    assert!(compiled.is_valid(&json!({ "name": "Ada" })));
    if let Err(errors) = compiled.validate(&json!({ "name": "" })) {
        for error in &errors {
            println!("{error}"); // /name: string has 0 code points, minLength is 1
        }
    }
    Ok(())
}
```

`json_schema_rs::validate(&schema, &instance)` does all three steps in one call.
`json_schema_rs::best_match(&errors)` picks the one error most likely to say what is wrong
(python-jsonschema's `best_match`), for a CLI or an API response that shows a single error.
A validation records at most 1,000,000 errors, those inside `anyOf` / `oneOf` errors included; past that the
list ends with `ErrorLimitReached` and the verdict stays right. `CompiledSchema::builder().error_limit(...)`
(CLI `--error-limit`) changes the limit, `None` (`0`) removes it.
`ErrorMessages` replaces chosen kinds' messages with templates for custom wording or another language:
with `{"AboveMaximum": "Wert {actual} ist größer als das Maximum {maximum}"}`,
`error.with_messages(&messages)` displays `/age: Wert 15 ist größer als das Maximum 10`.

`CompiledSchema::validate_mut(&mut value)` changes the instance before validating it, as the builder
asks (opt-in, outside the specification; `validate` and `is_valid` never change anything):
`coerce_types(Some(CoerceTypes::Scalars))` turns `"2"` into `2` where the schema wants an integer
(`CoerceTypes::Arrays` also wraps `"a"` into `["a"]`, unless a recursive schema asks for arrays without
end; where `type` allows several types they are tried in a fixed order, string, number / integer,
boolean, null, whatever order the schema lists them in, so `"1"` under `{"type":["integer","boolean"]}`
becomes `1`), `remove_additional(Some(RemoveAdditional::Disallowed))` drops the members
`additionalProperties: false` rejects (`Undeclared`: also those no `properties` names), and
`apply_defaults(true)` inserts missing properties' `default`. Only schemas that apply whatever the
value holds change it, never `anyOf` / `oneOf` / `if` branches
([why](DESIGN.md#changing-the-instance-validate_mut)).

A schema document may nest arrays and objects at most 127 levels deep (`SCHEMA_NESTING_LIMIT`), the
depth `serde_json` reads from text. A deeper `serde_json::Value`, or deeper input from any serde
Deserializer, is a parse error, never a stack overflow.

A schema that gives a key twice in one object, at any depth, is an error. A `serde_json::Value` cannot
show that, so read schema text you pass as a `Value` (a retriever of your own, `RegistryBuilder::document`)
with `schema_value_from_str`.

### Generate self-validating types

```rust
use json_schema_rs_macro::json_schema_to_rust;

json_schema_to_rust!(
    r#"{
        "type": "object",
        "properties": {
            "name": { "type": "string", "minLength": 1 },
            "tags": { "type": "array", "items": { "type": "string" }, "maxItems": 2 }
        },
        "required": ["name"]
    }"#
);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    use schema_0::{Name, Root};

    let root: Root = serde_json::from_str(r#"{"name": "Ada", "tags": ["x"]}"#)?;
    assert_eq!("Ada", root.name.as_str());

    // `name` is a constrained newtype: an empty string never deserializes.
    assert!(Name::try_from("").is_err());
    // `Root::try_from` checks the whole schema, `maxItems` included.
    assert!(Root::try_from(serde_json::json!({"name": "Ada", "tags": ["x", "y", "z"]})).is_err());
    Ok(())
}
```

The macro also takes paths to schema files, relative to the crate's manifest directory. The same code comes from the library and the CLI:

```rust
use json_schema_rs::{CodeGenSettings, Schema, generate_rust};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let schema: Schema = Schema::try_from(r#"{"type": "object", "properties": {"id": {"type": "integer"}}}"#)?;
    let output = generate_rust(&[schema], &CodeGenSettings::builder().build())?;
    println!("{}", std::str::from_utf8(&output.per_schema[0])?);
    Ok(())
}
```

```sh
jsonschemars generate rust -o src/generated schema.json
```

Wrap a generated type in `json_schema_rs::Validated<T>` where a framework deserializes for you
(`axum::Json<Validated<Pet>>`): deserializing it checks the whole schema.

Generated types can change a value before they validate it, as [`validate_mut`](#validate-an-instance)
does: `coerce_types`, `remove_additional` and `apply_defaults`, off by default
(`--cgs-coerce-types scalars`, `--cgs-remove-additional disallowed`, `--cgs-apply-defaults`):

```rust
use json_schema_rs_macro::json_schema_to_rust;

json_schema_to_rust!(
    r#"{
        "type": "object",
        "properties": {
            "page": { "type": "integer", "minimum": 1 },
            "sort": { "type": "string", "default": "name" }
        },
        "additionalProperties": false
    }"#,
    coerce_types = Scalars,
    remove_additional = Disallowed,
    apply_defaults = true
);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    use schema_0::Root;

    let query: Root = Root::try_from(serde_json::json!({"page": "2", "utm": "x"}))?;
    assert_eq!(serde_json::json!({"page": 2, "sort": "name"}), serde_json::to_value(&query)?);
    Ok(())
}
```

Read with `TryFrom<serde_json::Value>` or `Validated<T>` to get the changes. A plain `serde_json::from_str` or
`from_value` never changes a value: it checks only what it checks without these settings. `validate(&self)`
checks the value as it is. A root that is a type alias (`pub type Root = Option<RootInner>`) has no `TryFrom`, so
no changes ([details](DESIGN.md#changing-what-a-generated-type-reads)).

### OpenAPI input

An OpenAPI 3.0, 3.1 or 3.2 document can be the input for validation and codegen. Set
`input_format` to `OpenApi`; each schema in `components/schemas` becomes a type named by its key.
`openapi_schema` names the component the document validates against (without it, any value is valid).

```rust
use json_schema_rs::{InputFormat, JsonSchemaSettings, Schema};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .input_format(InputFormat::OpenApi)
        .openapi_schema("Pet")
        .build();
    let schema: Schema = Schema::new_from_str(
        r#"{"openapi": "3.0.3", "components": {"schemas": {"Pet": {
            "type": "object",
            "properties": {"tag": {"type": "string", "nullable": true}}
        }}}}"#,
        &settings,
    )
    .map_err(|errors| format!("{errors:?}"))?;
    assert!(json_schema_rs::validate(&schema, &serde_json::json!({"tag": null})).is_ok());
    Ok(())
}
```

```sh
jsonschemars generate rust -o src/generated petstore.yaml --jss-input-format openapi
jsonschemars validate -s petstore.yaml -p pet.json --jss-input-format openapi --jss-openapi-schema Pet
```

The macro takes `input_format = OpenApi` and `openapi_schema = "Pet"`; it reads JSON only, so convert a
YAML document such as `petstore.yaml` to JSON first (the CLI reads both). OpenAPI 3.0 `nullable: true`
adds `null` to the schema's `type`, and 3.0 schemas follow draft 4 otherwise. A `$ref` that names the
document's own file (`petstore.yaml#/components/schemas/Pet`) and `discriminator.mapping` and
`defaultMapping` values follow
the components. With `disallow_unknown_fields`, the OpenAPI annotation fields (`discriminator`,
`example`, `xml`, `externalDocs`, `x-*`, and 3.0's `nullable`, `readOnly`, `writeOnly`, `deprecated`) are
accepted. OpenAPI 3.0 ignores `nullable: true` beside a `$ref`; `openapi_nullable_ref = AllowsNull`
(`--jss-openapi-nullable-ref allows-null`) makes it allow `null` (OpenAPI 3.0 documents only). `validate` with
`--jss-input-format openapi` needs `--schema`. Inline schemas in paths, parameters, request bodies,
responses, response headers, callbacks and (3.1+) webhooks become types under
`openapi_operation_schemas = Included` (`--jss-openapi-operation-schemas included`), named from the
`operationId` (`CreatePetRequest`, `GetPetResponse200`, `GetPetResponse200HeaderXRateLimit`) or else the
path or webhook name and method (`PetsPetIdGetResponse200`, `NewPetPostRequest`). Reference Objects
(`"requestBody": {"$ref": "#/components/requestBodies/NewPet"}`) give the same types as the inline form;
a ref that names nothing or loops is an error. Parse errors and validation errors'
`absoluteKeywordLocation` point at `/components/schemas/...`, `/components/<kind>/...`, `/paths/...` and
`/webhooks/...`. A `$ref` into another OpenAPI document (`common.json#/components/schemas/Error`) reads
that document as OpenAPI too (its 3.0 `nullable`, its own version's draft); `--resource` files stay
JSON Schema.
With self-validating types off, `discriminators = Tagged` (`--cgs-discriminators tagged`) makes a
`oneOf`/`anyOf` of component `$ref`s with a `discriminator` deserialize by its tag (`mapping`, the
component names and `defaultMapping`) instead of taking the first variant that fits; validation is
unchanged. `read_write_only = Optional` (`--cgs-read-write-only optional`) makes a required `readOnly` or
`writeOnly` property an `Option` field, so one `Pet` reads a request body without its server-set `id` and a
response without its `password`; `validate()` still reports them missing. A component's `$schema` naming
the OAS 3.1+ dialect reads as 2020-12.

### Generate a schema from Rust types

```rust
use json_schema_rs::ToJsonSchema;
use json_schema_rs_macro::ToJsonSchema;

#[derive(serde::Deserialize, ToJsonSchema)]
#[serde(rename_all = "camelCase")]
struct Config {
    /// The server's host name.
    host_name: String,
    #[json_schema(minimum = 1)]
    port: u16,
    tags: Option<Vec<String>>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let schema = Config::json_schema().map_err(|errors| format!("{errors:?}"))?;
    println!("{:#}", schema.to_value());
    Ok(())
}
```

It prints a 2020-12 schema that follows the serde attributes: `hostName` with its doc comment as
`description`, `port` with `minimum` 1 and `maximum` 65535, and only `hostName` and `port` required.
It accepts keys `Config` does not name, as serde does; `#[serde(deny_unknown_fields)]` rejects them,
and the setting [`additional_properties`](#reject-unknown-keys) does so for every type.
It describes what serde reads; the setting [`contract`](#describe-what-serde-writes) switches to what serde
writes, and [`validation_attributes`](#read-validator-and-garde-attributes) adds the rules of the `validator` and
`garde` crates.
`SchemaGenerator` with `ReverseCodeGenSettings` targets any other draft or OpenAPI.
Transforms post-process the output, as schemars' do: `settings.transforms.push(Box::new(RemoveRefSiblings))`
rewrites the whole document, `#[json_schema(transform = add_x)]` one type or field. The built-ins are in
`json_schema_rs::transform`.

`#[json_schema(...)]` adds what serde does not know:

| Attribute | On | Effect |
|---|---|---|
| `example = 3` | type, field | An entry of `examples`; repeat it for more |
| `extend("x-unit" = "cm", "x-min" = 0)` | type, field | Writes the keywords, replacing ones the schema has. Put all in one list: a second `extend` is an error. Not checked. `$id` is an error: use `id = "..."` |
| `deprecated` | type, field | `deprecated: true`. Rust's `#[deprecated]` does the same; `deprecated = false` leaves it out |
| `rename = "T"` | type | The type's name in `$defs` |
| `inline` | type | Written in place at each use, with no definition |
| `repr` | enum | The integers of a `#[repr(u8)]` enum that derives `serde_repr`'s traits |
| `crate = "path"` | type | The path of this library |

```rust
#[derive(ToJsonSchema)]
#[json_schema(example = 3, extend("x-unit" = "cm"))]
struct Length(u8);
```

`ReverseCodeGenSettings::inline_subschemas` inlines every type, and `untagged_enum_variant_titles` gives each
branch of an untagged enum its variant's name as `title`.

#### Describe what serde writes

`contract: Some(Contract::Serialize)` describes the JSON `Serialize` writes, for an API's responses for example.
The default, `Contract::Deserialize`, describes what `Deserialize` reads. A type needs no change for either:

```rust
use json_schema_rs::{Contract, ReverseCodeGenSettings, SchemaGenerator};

let settings = ReverseCodeGenSettings::builder()
    .contract(Contract::Serialize)
    .build();
let schema = SchemaGenerator::new(settings).into_root_schema_for::<Config>();
```

| | `Deserialize` | `Serialize` |
|---|---|---|
| Names | `rename(deserialize = ..)` and every `alias` | `rename(serialize = ..)` |
| Left out | `skip`, `skip_deserializing` | `skip`, `skip_serializing` |
| Optional | An `Option`, or a field with a `default` | Only a field with `skip_serializing_if` |
| Another type's JSON | `from`, `try_from` | `into` |

- A field with `deserialize_with` or `serialize_with` has its type's schema in both. Say what the function reads or
  writes with `#[json_schema(with = "Type")]`; `#[json_schema(...)]` applies in both contracts.
- `skip_serializing_if = "Option::is_none"` also drops `null` from the field's schema, as it is never written.
- An `f32` or `f64` is a `number`, but serde_json writes NaN and infinities as `null`.
- A hand-written `ToJsonSchema` gives the same schema in both, unless it implements `json_schema_with` and passes
  its generator on.
- The derive needs `ToJsonSchema` on the `into` type, and on the type of a `skip_deserializing` field.

#### Read `validator` and `garde` attributes

`validation_attributes: Some(ValidationAttributes::Read)` turns `#[validate(...)]` and `#[garde(...)]` rules into
constraints. It is off by default: serde does not run those rules, so it reads values they reject.

```rust
use json_schema_rs::{ReverseCodeGenSettings, SchemaGenerator, ValidationAttributes};

#[derive(ToJsonSchema)]
struct Signup {
    #[validate(length(min = 1), email)]
    email: String, // {"type": "string", "minLength": 1, "format": "email"}
}

let settings = ReverseCodeGenSettings::builder()
    .validation_attributes(ValidationAttributes::Read)
    .build();
let schema = SchemaGenerator::new(settings).into_root_schema_for::<Signup>();
```

| `validator` | `garde` | Schema |
|---|---|---|
| `length` | `length(chars)` | `minLength`, `maxLength` |
| | `length`, `length(bytes)`, `length(utf16)` | The same, looser: a character is up to 4 bytes or 2 UTF-16 units, so `min` is divided by that |
| | `length(graphemes)` | `minLength` only |
| `length` on a list or set | `length` | `minItems`, `maxItems` |
| `length` on a map | `length` | `minProperties`, `maxProperties` |
| `range` | `range` | `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum` |
| `email` | `email` | `format: "email"` |
| `ip`, `ip(v4)`, `ip(v6)` | `ip`, `ipv4`, `ipv6` | `format: "ipv4"`, `"ipv6"`, or `anyOf` the two |
| `contains` | `contains`, `prefix`, `suffix` | `pattern` |
| `does_not_contain` | | `not` with a `pattern` (nothing in drafts 0 to 2, whose `disallow` names only types) |
| `non_control_character` | `ascii` | `pattern` |
| | `pattern("literal")` | `pattern`, when it means the same in ECMA-262 (no `\d`, `\w`, `\s`, `\b`, `\p`, flags) |
| `required` | `required` | The `Option` is required |
| | `inner(...)` | The same rules on the items |

- Nothing is written for any other rule (`url`, `credit_card`, `custom`, `regex`, `if`, `schema`, ...), for a bound or
  pattern that is not a literal, or for a field type the derive does not know by name, a type alias included.
- The schema accepts every value the crate accepts, but not the reverse. There are two exceptions. Where a validator
  checks `format`, `email` rejects addresses both crates accept, such as `a..b@example.com` or `a@é.com`. And a struct's
  rules apply wherever it is used, also in a field without `nested` or `dive`, which the crates do not look into.
- An `Option` without `required` is described as without the setting: optional, and not `null`.
- `#[json_schema(...)]` wins over a rule for the same keyword, `required = false` included. Rules of both crates on
  one field all apply.
- The derive owns the attribute names `validate` and `garde`, as schemars' does: your own attribute macro of either name
  is ambiguous on a type that derives `ToJsonSchema`, a compile error, unless written by its path
  (`#[my_macros::validate]`).
- A flattened field, the fields of a tuple struct with several and those of a tuple variant get no constraints.

#### Reject unknown keys

`additional_properties: Some(AdditionalProperties::Deny)` closes the object of every derived struct and
struct variant, as if each type had `#[serde(deny_unknown_fields)]`:

```rust
use json_schema_rs::{AdditionalProperties, ReverseCodeGenSettings, SchemaGenerator};

let settings = ReverseCodeGenSettings::builder()
    .additional_properties(AdditionalProperties::Deny)
    .build();
let schema = SchemaGenerator::new(settings).into_root_schema_for::<Config>();
```

- The schema accepts everything serde writes for the type. The exception is a type written in another shape
  than it is read (`into`, `from` without `into`, `serialize_with`): the default contract describes what serde reads,
  also where such a type is a variant of an untagged enum or a flattened `Option`. A key serde writes but does
  not read (a `skip_deserializing` field) is accepted with any value.
- A struct with `#[serde(flatten)]` is closed once, over its own keys and those of its parts.
- Maps stay open. So does an object that flattens a map, a type with a hand-written `ToJsonSchema`, or a type
  that does not say which keys it writes: `#[serde(into = "...")]`, or an enum with a variant serde writes but
  does not read, or writes under another name. Under `Contract::Serialize` the last two are closed.
- A unit variant of an internally tagged enum stays open, as with `deny_unknown_fields`.
- The setting leaves a hand-written `ToJsonSchema` as it is. To keep one derived type open, write
  `#[json_schema(extend("additionalProperties" = true))]` on it. An `extend` that replaces the keys
  (`properties`, `allOf`, `$ref`, ...) leaves the type open too.
- A `#[json_schema(transform = ...)]` sees and edits the closed schema, as with `deny_unknown_fields`.
- OpenAPI 3.0 and drafts 0 to 3 cannot name the keys of one enum variant only. A struct that flattens an
  internally tagged or untagged enum accepts the keys of every variant there. So does one that flattens an
  externally tagged enum with a variant that has an `alias` or is itself `untagged`.
- On drafts 4 to 7, a type with its own `id` that flattens an enum stays open where another type refers to it. So
  does a type that flattens an enum and is defined inside the resource of that `id`.

### Generate a schema from Rust source

The same schema, from the text of a Rust file, with nothing compiled. Three ways:

- In the browser: the [reverse codegen playground](https://www.jsonschemars.com/playground/reverse-codegen).
- On the command line: `jsonschemars generate json-schema src/model.rs` (see [CLI](#cli)).
- In code: `rust_to_json_schema`, with the library's `from-rust` feature:

```sh
cargo add json-schema-rs --features from-rust
```

```rust
use json_schema_rs::{FromRustOptions, GeneratedSchema, RustSource, rust_to_json_schema};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = "#[derive(ToJsonSchema)] struct Config { port: u16 }";
    let options = FromRustOptions::default();
    let schema: GeneratedSchema =
        rust_to_json_schema(&RustSource::new(text), &options)?.into_schema()?;
    println!("{:#}", schema.to_value());
    Ok(())
}
```

An error says what is wrong, why, and where in the text; `FromRust::warnings` holds what the schema may
lack although it was generated. It keeps each distinct name it reads for the life
of the process, so a server that reads other people's files should do it in a process it restarts.

It reads one file, plus the std and third-party types the library maps. These need compiled code, so each
is an error at its line and column, if the root type reaches it:

| Not supported | Instead |
|---|---|
| `#[json_schema(schema_with = "...")]` | Describe the field with `#[json_schema(...)]` attributes |
| `#[json_schema(transform = ...)]` | `--rcgs-transform` for a built-in, else the derive |
| A hand-written `impl ToJsonSchema` | Derive it |
| A type from another file or crate | Put the type in the file |
| A type a macro writes, `include_str!` and `env!` in attributes | Write it out |
| `value`, `example` or `extend` in `#[json_schema(...)]` holding a Rust expression | A JSON literal |
| A computed discriminant of a `#[json_schema(repr)]` enum (`A = BASE + 1`) | A literal (`7`, `-7`, `b'a'`), or a `const` set to one that is not negative |
| Associated types (`T::Item`), `dyn`, `impl Trait`, function pointers | Name the concrete type |
| A computed array length or const argument (`[u8; N * 2]`) | A literal, or a `const` set to a literal |
| A generic root without arguments (`Page<T>`) | `type Root = Page<User>;`, or pass the root as `Page<User>` |

`cfg` is read with nothing set: `#[cfg(feature = "a")]` is off and `#[cfg(not(feature = "a"))]` is on. A
`cfg_attr` that is off and holds `serde` or `json_schema` attributes is a warning, as your own build may apply
them. A std type outside the prelude needs its `use`, as in Rust. Nothing checks that the file compiles.

### CLI

```sh
jsonschemars validate --schema schema.json --payload data.json
jsonschemars validate --schema schema.json --payload data.json --output basic
jsonschemars validate --schema schema.json --payload data.json --best-match
jsonschemars validate --schema schema.json --payload data.json --messages messages.de.json
jsonschemars validate --schema schema.json --payload data.json --reject-duplicate-keys
jsonschemars validate --schema schema.json --payload query.json --coerce-types scalars --remove-additional disallowed --apply-defaults
jsonschemars bundle schema.json --resource defs.json -o bundled.json
jsonschemars dereference schema.json -o dereferenced.json
jsonschemars canonicalize schema.json
jsonschemars generate json-schema src/model.rs --root Order -o schema.json
jsonschemars lint schema.json other.yaml --output json
jsonschemars lint schema.json --allow unknown-keyword --allow unreachable-definition
```

`generate json-schema` prints the schema `#[derive(ToJsonSchema)]` gives the file's root type, without
compiling it: `--root` (default: `type Root = ...;`, else the first derived type without generic
parameters) and the Reverse Codegen Settings (`--rcgs-dialect`, `--rcgs-definitions-path`,
`--rcgs-inline-subschemas`, `--rcgs-meta-schema`, `--rcgs-number-formats`,
`--rcgs-untagged-enum-variant-titles`, `--rcgs-additional-properties`, `--rcgs-contract`,
`--rcgs-validation-attributes`, `--rcgs-transform`). What [only compiled code can run](#generate-a-schema-from-rust-source) is an error at its line and column, the
way rustc shows one:

```text
error[JSRS05022] schema-function: model.rs:3:5: `schema_with = "price"` calls a Rust function, which only compiled code can run
  |
3 |     #[json_schema(schema_with = "price")]
  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
  = help: remove `schema_with` to see the schema of the field's own type, or describe the field with `#[json_schema(...)]` attributes
```

A warning (an inactive `cfg_attr`) has the same form, on stderr, and the exit code stays 0.

`lint` prints one line per likely mistake and exits 1 when there is any, so it can fail a CI step:

```text
warning[JSRS02001] unknown-keyword: /properties/name/minLenght: "minLenght" is not a draft 2020-12 keyword, so it is ignored; did you mean "minLength"?
error[JSRS02004] required-undeclared: /required/1: "age" is required, but "additionalProperties": false forbids it (no "properties" or "patternProperties" entry allows it), so no object is valid
```

The rules, each with an example: [`json_schema_rs::lint`](https://docs.rs/json-schema-rs/latest/json_schema_rs/lint/).
`--allow <rule>`, repeatable, leaves a rule out: its findings are not printed and do not affect the exit
code. An OpenAPI document (`--jss-input-format openapi`) has its component schemas and the inline schemas
of its `paths` and `webhooks` linted.

Every error and warning has a permanent code and name: `JSRS`, a two-digit area (01 parsing, 02 lint,
03 codegen, 04 validation, 05 reverse codegen, 06 `$ref`, 07 formats, 08 CLI, 09 playground), then a three-digit
number. A code is never reused. The CLI puts them before each message, rustc style, and ends with a link
for each code it showed (`For more information about JSRS02001, see https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword`).
`lint --output json` findings and `validate --output` error units carry `code` and `name` fields. In
Rust, every error type implements
[`HasDiagnostic`](https://docs.rs/json-schema-rs/latest/json_schema_rs/diagnostics/trait.HasDiagnostic.html),
and [`json_schema_rs::diagnostics::ALL`](https://docs.rs/json-schema-rs/latest/json_schema_rs/diagnostics/constant.ALL.html)
lists the registry.

Three opt-in leniencies read schemas other generators accept, on every front end (library
`JsonSchemaSettings`, CLI `--jss-*`, the `json_schema_to_rust!` setting, Settings in the validator and codegen
playgrounds):

| Setting | CLI | Reads |
|---|---|---|
| `lenient_refs` | `--jss-lenient-refs` | a `$ref` with a space, `<`, `>`, `[` or `]` (`#/$defs/Line Item`) as if percent-encoded; `bundle` and `canonicalize` write it encoded |
| `lenient_booleans` | `--jss-lenient-booleans` | a draft-4 `true` / `false` subschema as `{}` / `{"not": {}}`; drafts 0 to 3 always refuse one |
| `lenient_draft3_keywords` | `--jss-lenient-draft3-keywords` | in draft 3, the draft 4 keywords it does not define (`allOf`, `anyOf`, `oneOf`, `not`, `minProperties`, `maxProperties`, `multipleOf`, `definitions`) as draft 4 does, an array `required`, and numeric `exclusiveMinimum` / `exclusiveMaximum` |

Without the first two such a schema is an error that names the setting. Without the third the keywords are
ignored, as every draft ignores a keyword it does not define (`lint` reports them, and a `$ref` into
`#/definitions/...` resolves either way); the array and the numbers are errors that name the setting. A
`$ref` spelled another non-standard way (`#definitions/x`, `a.json#/`, `#/a//b`) is always an error, with
"did you mean …?" and the standard spelling.

JSON data that repeats a key in one object (`{"age": "x", "age": 5}`) is validated with the last value, as
JSON readers keep it. To refuse it instead, use `validate --reject-duplicate-keys`, the toggle in the validator
playground's Settings, or in the library read the text with
[`instance_value_from_str`](https://docs.rs/json-schema-rs/latest/json_schema_rs/fn.instance_value_from_str.html)
and `InstanceSettings::builder().reject_duplicate_keys(true).build()`. A `serde_json::Value` you already parsed cannot be
checked: it holds only the last value. A YAML payload that repeats a key is always refused.

`jsonschemars <command> --help` lists every option. Every file or directory argument also takes a
`file:` URI of an absolute path (`file:///home/me/my%20schema.json`, `file:///C:/schemas/a.json`).

Coming from another CLI: `jsonschema-cli validate schema.json -i a.json -i b.json` and
`boon schema.json a.json b.json` become `jsonschemars validate -s schema.json -p a.json -p b.json`.
jsonschema-cli's `--output list` and boon's `--output basic` are `--output basic`; jsonschema-cli's
`--output hierarchical` and boon's `--output detailed` are `--output detailed`.

## Compliance

Every draft ever released, and what proves each:

| Draft | Required tests | json-schema-rs (`main`) | jsonschema 0.47.0 | boon 0.6.1 |
|---|---|---|---|---|
| 0 | our own, rule by rule | all pass | – | – |
| 1 | our own, rule by rule | all pass | – | – |
| 2 | our own, rule by rule | all pass | – | – |
| 3 | 603 official | 100.00% | – | – |
| 4 | 666 official | 100.00% | 100.00% | 100.00% |
| 5 | draft 4's | all pass | – | – |
| 6 | 869 official | 100.00% | 100.00% | 100.00% |
| 7 | 955 official | 100.00% | 100.00% | 100.00% |
| 2019-09 | 1292 official | 100.00% | 100.00% | 100.00% |
| 2020-12 | 1319 official | 100.00% | 100.00% | 100.00% |
| Optional tests, draft 3 | 98 official | 92.86% | – | – |
| Optional tests, drafts 4, 6, 7, 2019-09 and 2020-12 | 686 official | 93.73% | 91.69% | 89.21% |

- **Drafts 3, 4, 6, 7, 2019-09 and 2020-12**: the official
  [JSON Schema Test Suite](https://github.com/json-schema-org/JSON-Schema-Test-Suite), run through
  [Bowtie](https://bowtie.report).
- **Draft 5**: has no official tests. It has draft 4's keywords, so `make test` runs draft 4's tests on it. All
  pass, except the optional one that says `1.0` is not an integer: in draft 5 it is.
- **Drafts 0, 1 and 2**: have no official tests. [Our own](json_schema_rs/tests/drafts0_to_2_rules.rs) go
  through the spec texts rule by rule. Where a text and its official metaschema disagree (a schema inside
  `disallow`), we follow the metaschema.
- **–**: Bowtie does not run that library on the draft.

Source of the percentages: [`json_schema_rs_differential/results.md`](json_schema_rs_differential/results.md),
made by `make differential`. Our figures come from a build with the
[`arbitrary-precision`](#cargo-features) feature. Through Bowtie, the default build fails 10 more
optional tests, the `optional/bignum.json` integers beyond 64 bits: `serde_json` reads such a number
as the nearest `f64`, so it loses precision. The default build's full list of expected failures is
[`suite_xfail.json`](json_schema_rs/tests/suite_xfail.json).

The optional tests we fail through Bowtie, every one of them by every implementation:

| Tests | Draft | Group (`optional/bignum.json`) | Reason |
|---|---|---|---|
| 50 | 7 in drafts 3 and 4, 9 in each other | float comparison with high precision (and on negative numbers), enum, const and uniqueItems comparison with high precision | Bowtie reads the suite with Python's `json`, which rounds each decimal to a float before any implementation sees it ([#472](https://github.com/goddtriffin/json-schema-rs/issues/472)). The `arbitrary-precision` build passes them in `make test`. |

Bowtie skips the suite's `format-assertion` cases; `make test` runs every suite test in both builds,
those included.

## Performance

Selected results against the Rust libraries in the benchmark, on 13 real and generated fixtures:

| Operation | Result |
|---|---|
| Validate (valid), in-process | Lowest peak heap on all 13 fixtures (0.00 KiB on 12). jsonschema-macros wins 12 of 13. The jsonschema runtime is faster than ours on 11 of 13 (`small/config`: 156.1 ns vs 170.4 ns); on `generated/wide-object` no tool wins, and ours has the lowest median (190.2 µs). |
| Schema compile, in-process | jsonschema-valid wins 11 of 13. On `medium/package-json`, which jsonschema-valid cannot load, ours (15.91 ms) and jsonschema (17.25 ms) are within noise. |
| Codegen, in-process | schemafy wins 7 of 12. Ours is the only codegen that passes all 13 fixtures. Its output is under 0.1× to 1.9× the schema's pretty-printed lines (*Generated code*). |
| Generated types, in-process | Measured for ours only: no other codegen in the benchmark generates types that check the whole schema. `TryFrom<serde_json::Value>` validates the instance and builds the typed value in 1.7× to 6.5× the time of our validator alone (median 3.3×); `small/config`: 512.0 ns. `serde_json::from_str` into the types, which checks only shape, constrained newtypes and union variants (below a `$dynamicRef` leniently: an outer resource may allow more): 385.6 ns (it parses the text; `TryFrom` starts from a `Value`). |
| Schema generation, in-process | schemars is faster on all 11 fixtures and has lower peak heap on 5 of 11. |
| CLI | Validate: fastest on 11 of 13 fixtures for valid instances and 12 of 13 for invalid ones; lowest peak RSS on 6 of 13 for valid and for invalid instances (boon 6, fastjsonschema 1). Codegen: faster than typify on 9 of the 10 fixtures it passes, with lower peak RSS on all 10. Startup, from the validate (valid) table: 1.6 ms (jsonschema-cli 1.9 ms, boon 4.2 ms). |

Source: [`json_schema_rs_benchmark/results.md`](json_schema_rs_benchmark/results.md), made by
`make benchmark_full`. It has every number, the methodology and the non-Rust tools. A tool "wins" a
fixture when it leads by more than 3% and the measurement noise; other counts compare medians.

## Why this library

One crate covers validation, codegen and schema generation on the same compliant core, and its
generated types enforce the whole schema. If you only need a validator, jsonschema is faster (see
[Performance](#performance)) and has more integrations. [COMPARE.md](COMPARE.md) compares each Rust library.

## Status

Actively maintained, even when there are no recent commits.
[Open an issue](https://github.com/goddtriffin/json-schema-rs/issues) for a bug, a missing feature
or a spec question.

MSRV: Rust 1.100. License: [MIT](LICENSE).

Made by [Todd Everett Griffin](https://www.toddgriffin.me/).
