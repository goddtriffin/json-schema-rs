mod documents;
mod generate;
mod lint;
mod retrieval;
mod reverse;
mod stderr;
mod stdout;
mod transform;
mod utils;
mod validate;
mod yaml;

use clap::{Arg, ArgMatches, Command};
use json_schema_rs::diagnostics::{self, Diagnostic};
use json_schema_rs::lint::LintRule;
use json_schema_rs::{
    CompiledSchemaBuilder, ContentMode, ErrorMessages, ExclusiveBounds, FormatMode, InputFormat,
    InstanceSettings, IntegerSemantics, JsonSchemaSettings, MetaschemaCheck, NullableRef,
    OperationSchemas, RefSiblings, SpecVersion, UnknownFormats, UnknownSchemaUri,
};
use retrieval::RefRetrieval;
use std::path::PathBuf;
use stderr::{Problem, write_diagnostic, write_docs_links, write_stderr_line};
use transform::Transform;

/// Why a subcommand failed: the problem for the final `error[CODE] name:` line and the process
/// exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CliFailure {
    problem: Problem,
    exit_code: i32,
}

impl CliFailure {
    /// A failure with exit code 1.
    fn new(diagnostic: &'static Diagnostic, message: impl Into<String>) -> Self {
        CliFailure::from(Problem::new(diagnostic, message))
    }

    /// A misused command line, with clap's exit code for one (2).
    fn usage(message: String) -> Self {
        CliFailure {
            problem: Problem::new(diagnostics::USAGE, message),
            exit_code: 2,
        }
    }
}

impl From<Problem> for CliFailure {
    fn from(problem: Problem) -> Self {
        CliFailure {
            problem,
            exit_code: 1,
        }
    }
}

/// `--jss-forced-spec-version` / `--jss-default-spec-version` values, paired with the spec version each selects.
const SPEC_VERSIONS: [(&str, SpecVersion); 10] = [
    ("draft-00", SpecVersion::Draft00),
    ("draft-01", SpecVersion::Draft01),
    ("draft-02", SpecVersion::Draft02),
    ("draft-03", SpecVersion::Draft03),
    ("draft-04", SpecVersion::Draft04),
    ("draft-05", SpecVersion::Draft05),
    ("draft-06", SpecVersion::Draft06),
    ("draft-07", SpecVersion::Draft07),
    ("2019-09", SpecVersion::Draft201909),
    ("2020-12", SpecVersion::Draft202012),
];

/// JSON Schema Settings (`jss-`) arguments shared by every subcommand that reads a schema.
fn jss_args() -> [Arg; 18] {
    [
        Arg::new("jss-disallow-unknown-fields")
            .long("jss-disallow-unknown-fields")
            .action(clap::ArgAction::SetTrue)
            .help(
                "JSON Schema Settings: reject schema definitions with keys the draft does not define as keywords",
            ),
        Arg::new("jss-lenient-refs")
            .long("jss-lenient-refs")
            .action(clap::ArgAction::SetTrue)
            .help(
                "JSON Schema Settings: when a $ref is not a valid URI reference only because it holds characters a URI may not hold (a space, < or >), read it with those characters percent-encoded (default: strict RFC 3986 and RFC 6901)",
            ),
        Arg::new("jss-lenient-booleans")
            .long("jss-lenient-booleans")
            .action(clap::ArgAction::SetTrue)
            .help(
                "JSON Schema Settings: in draft 4, read a boolean where a schema goes as a schema: true as {} and false as {\"not\": {}} (default: an error)",
            ),
        Arg::new("jss-lenient-draft3-keywords")
            .long("jss-lenient-draft3-keywords")
            .action(clap::ArgAction::SetTrue)
            .help(
                "JSON Schema Settings: in draft 3, apply the draft 4 keywords it does not define: allOf, anyOf, oneOf, not, minProperties, maxProperties, multipleOf and definitions (default: ignored, as in the specification); also accept required as an array of names and exclusiveMinimum / exclusiveMaximum as numbers (default: an error)",
            ),
        Arg::new("jss-forced-spec-version")
            .long("jss-forced-spec-version")
            .value_name("VERSION")
            .value_parser(SPEC_VERSIONS.map(|(name, _)| name))
            .help("JSON Schema Settings: process the whole document (embedded resources included) with this draft's rules, ignoring every $schema; every draft ever released is supported (default: follow $schema)"),
        Arg::new("jss-default-spec-version")
            .long("jss-default-spec-version")
            .value_name("VERSION")
            .value_parser(SPEC_VERSIONS.map(|(name, _)| name))
            .help("JSON Schema Settings: the draft for a document without $schema (or with an unloadable one); every draft ever released is supported (default: 2020-12)"),
        Arg::new("jss-format-mode")
            .long("jss-format-mode")
            .value_name("MODE")
            .value_parser(["annotation", "assertion"])
            .help("JSON Schema Settings: check `format` (assertion) or only record it (annotation) (default: the draft's rule)"),
        Arg::new("jss-content-mode")
            .long("jss-content-mode")
            .value_name("MODE")
            .value_parser(["annotation", "assertion"])
            .help("JSON Schema Settings: check `contentEncoding` (base64) and `contentMediaType` (JSON) (assertion) or only record them (annotation) (default: the draft's rule, assertion only in draft 7)"),
        Arg::new("jss-unknown-formats")
            .long("jss-unknown-formats")
            .value_name("POLICY")
            .value_parser(["ignore", "reject"])
            .help("JSON Schema Settings: an asserted `format` naming a format the draft does not define is ignored, or makes the schema an error (reject) (default: ignore, except where the 2020-12 format-assertion vocabulary rejects it)"),
        Arg::new("jss-integer-semantics")
            .long("jss-integer-semantics")
            .value_name("RULE")
            .value_parser(["lexical", "numeric"])
            .help("JSON Schema Settings: `type: integer` accepts only numbers written without a fraction or exponent (lexical) or any number with a zero fractional part, such as 1.0 (numeric) (default: the draft's rule)"),
        Arg::new("jss-exclusive-bounds")
            .long("jss-exclusive-bounds")
            .value_name("SHAPE")
            .value_parser(["boolean-modifier", "numeric"])
            .help("JSON Schema Settings: read exclusiveMinimum/exclusiveMaximum as a boolean that makes minimum/maximum exclusive (boolean-modifier) or as the bound itself (numeric) (default: the draft's rule)"),
        Arg::new("jss-ref-siblings")
            .long("jss-ref-siblings")
            .value_name("RULE")
            .value_parser(["ignored", "evaluated"])
            .help("JSON Schema Settings: keywords next to $ref are ignored (ignored) or evaluated alongside it (evaluated) (default: the draft's rule)"),
        Arg::new("jss-unknown-schema-uri")
            .long("jss-unknown-schema-uri")
            .value_name("POLICY")
            .value_parser(["fallback", "reject"])
            .help("JSON Schema Settings: an unrecognised $schema falls back to 2020-12 with a warning, or is rejected (default: fallback)"),
        Arg::new("jss-metaschema-check")
            .long("jss-metaschema-check")
            .value_name("CHECK")
            .value_parser(["skip", "validate"])
            .help("JSON Schema Settings: check each schema document against its draft's metaschema before using it (validate), or not (skip) (default: skip)"),
        Arg::new("jss-input-format")
            .long("jss-input-format")
            .value_name("FORMAT")
            .value_parser(["json-schema", "openapi"])
            .help("JSON Schema Settings: read each schema document as JSON Schema, or as an OpenAPI 3.x document whose components/schemas are the definitions (openapi); resources stay JSON Schema, and a document a $ref loads too unless it is an OpenAPI document (default: json-schema)"),
        Arg::new("jss-openapi-schema")
            .long("jss-openapi-schema")
            .value_name("NAME")
            .requires("jss-input-format")
            .help("JSON Schema Settings: with --jss-input-format openapi, the components/schemas entry the document's root validates against (default: none; the root accepts any value)"),
        Arg::new("jss-openapi-nullable-ref")
            .long("jss-openapi-nullable-ref")
            .value_name("RULE")
            .value_parser(["ignored", "allows-null"])
            .requires("jss-input-format")
            .help("JSON Schema Settings: with --jss-input-format openapi, OpenAPI 3.0's nullable: true beside a $ref (or an allOf of one $ref) is ignored as the specification says (ignored), or allows null (allows-null; an error for OpenAPI 3.1 and 3.2, which have no nullable) (default: ignored)"),
        Arg::new("jss-openapi-operation-schemas")
            .long("jss-openapi-operation-schemas")
            .value_name("RULE")
            .value_parser(["ignored", "included"])
            .requires("jss-input-format")
            .help("JSON Schema Settings: with --jss-input-format openapi, the inline schemas of each operation's request body, responses, response headers and parameters under paths (callbacks included) and webhooks are ignored, or also become types (included; named after the operationId, e.g. CreatePetRequest, GetPetResponse200) (default: ignored)"),
    ]
}

fn jss_settings(matches: &ArgMatches) -> JsonSchemaSettings {
    let mut builder = JsonSchemaSettings::builder()
        .disallow_unknown_fields(matches.get_flag("jss-disallow-unknown-fields"))
        .lenient_refs(matches.get_flag("jss-lenient-refs"))
        .lenient_booleans(matches.get_flag("jss-lenient-booleans"))
        .lenient_draft3_keywords(matches.get_flag("jss-lenient-draft3-keywords"));
    if let Some(spec_version) = spec_version(matches, "jss-forced-spec-version") {
        builder = builder.forced_spec_version(spec_version);
    }
    if let Some(spec_version) = spec_version(matches, "jss-default-spec-version") {
        builder = builder.default_spec_version(spec_version);
    }
    if let Some(mode) = matches.get_one::<String>("jss-format-mode") {
        builder = builder.format_mode(match mode.as_str() {
            "assertion" => FormatMode::Assertion,
            _ => FormatMode::Annotation,
        });
    }
    if let Some(mode) = matches.get_one::<String>("jss-content-mode") {
        builder = builder.content_mode(match mode.as_str() {
            "assertion" => ContentMode::Assertion,
            _ => ContentMode::Annotation,
        });
    }
    if let Some(policy) = matches.get_one::<String>("jss-unknown-formats") {
        builder = builder.unknown_formats(match policy.as_str() {
            "reject" => UnknownFormats::Reject,
            _ => UnknownFormats::Ignore,
        });
    }
    if let Some(rule) = matches.get_one::<String>("jss-integer-semantics") {
        builder = builder.integer_semantics(match rule.as_str() {
            "lexical" => IntegerSemantics::Lexical,
            _ => IntegerSemantics::Numeric,
        });
    }
    if let Some(shape) = matches.get_one::<String>("jss-exclusive-bounds") {
        builder = builder.exclusive_bounds(match shape.as_str() {
            "boolean-modifier" => ExclusiveBounds::BooleanModifier,
            _ => ExclusiveBounds::Numeric,
        });
    }
    if let Some(siblings) = ref_siblings(matches) {
        builder = builder.ref_siblings(siblings);
    }
    if let Some(policy) = matches.get_one::<String>("jss-unknown-schema-uri") {
        builder = builder.unknown_schema_uri(match policy.as_str() {
            "reject" => UnknownSchemaUri::Reject,
            _ => UnknownSchemaUri::Fallback,
        });
    }
    if let Some(check) = matches.get_one::<String>("jss-metaschema-check") {
        builder = builder.metaschema_check(match check.as_str() {
            "validate" => MetaschemaCheck::Validate,
            _ => MetaschemaCheck::Skip,
        });
    }
    if let Some(format) = matches.get_one::<String>("jss-input-format") {
        builder = builder.input_format(match format.as_str() {
            "openapi" => InputFormat::OpenApi,
            _ => InputFormat::JsonSchema,
        });
    }
    if let Some(name) = matches.get_one::<String>("jss-openapi-schema") {
        builder = builder.openapi_schema(name.as_str());
    }
    if let Some(rule) = matches.get_one::<String>("jss-openapi-nullable-ref") {
        builder = builder.openapi_nullable_ref(match rule.as_str() {
            "allows-null" => NullableRef::AllowsNull,
            _ => NullableRef::Ignored,
        });
    }
    if let Some(rule) = matches.get_one::<String>("jss-openapi-operation-schemas") {
        builder = builder.openapi_operation_schemas(match rule.as_str() {
            "included" => OperationSchemas::Included,
            _ => OperationSchemas::Ignored,
        });
    }
    builder.build()
}

/// What `--jss-ref-siblings` picks, if given.
fn ref_siblings(matches: &ArgMatches) -> Option<RefSiblings> {
    matches
        .get_one::<String>("jss-ref-siblings")
        .map(|rule: &String| match rule.as_str() {
            "ignored" => RefSiblings::Ignored,
            _ => RefSiblings::Evaluated,
        })
}

/// The draft a `--jss-forced-spec-version` / `--jss-default-spec-version` flag names, if given.
fn spec_version(matches: &ArgMatches, flag: &str) -> Option<SpecVersion> {
    matches.get_one::<String>(flag).and_then(|name: &String| {
        SPEC_VERSIONS
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, spec_version)| *spec_version)
    })
}

/// The `jss-` arguments `lint` takes: the ones that pick how a schema is read (its draft, an
/// `OpenAPI` document's schemas, whether the keywords beside a `$ref` apply, whether draft 3 has
/// draft 4's keywords), and the other leniencies, so the flags another command needs for a schema
/// are not an error here. Lint refuses no value and reads references leniently, so those change
/// no finding.
const LINT_JSS_ARGS: [&str; 7] = [
    "jss-forced-spec-version",
    "jss-default-spec-version",
    "jss-input-format",
    "jss-ref-siblings",
    "jss-lenient-refs",
    "jss-lenient-booleans",
    "jss-lenient-draft3-keywords",
];

/// The arguments of `lint`.
fn lint_args(command: Command) -> Command {
    command
        .arg(
            Arg::new("schemas")
                .value_name("SCHEMA")
                .value_parser(utils::path_arg)
                .action(clap::ArgAction::Append)
                .required(true)
                .help("A JSON Schema file to lint (YAML 1.2 when it ends in .yaml or .yml). Use \"-\" for stdin. Repeatable; with several, each finding names its file"),
        )
        .arg(
            Arg::new("allow")
                .long("allow")
                .value_name("RULE")
                .value_parser(|rule: &str| rule.parse::<LintRule>())
                .action(clap::ArgAction::Append)
                .help("Leave out a rule's findings, which then do not affect the exit code, by the rule's name (unknown-keyword) or code. Repeatable"),
        )
        .arg(
            Arg::new("output")
                .long("output")
                .value_name("FORMAT")
                .value_parser(["text", "json"])
                .help("text = one line per finding on stderr; json = a JSON array of {\"rule\", \"severity\", \"location\", \"message\"} on stdout, or with several schemas an array of {\"schema\": FILE, \"findings\": [...]}, or {\"schema\": FILE, \"error\": PROBLEM} for a schema that could not be read (default: text)"),
        )
        .args(
            jss_args()
                .into_iter()
                .filter(|arg: &Arg| LINT_JSS_ARGS.contains(&arg.get_id().as_str())),
        )
}

/// The arguments of `bundle`, `dereference` and `canonicalize`: a schema and its resources in, one
/// document out.
fn transform_args(command: Command, output_help: &'static str) -> Command {
    command
        .arg(
            Arg::new("schema")
                .short('s')
                .long("schema")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .required_unless_present("schema_file")
                .conflicts_with("schema_file")
                .help("Path to the JSON Schema file. Use \"-\" for stdin."),
        )
        .arg(
            Arg::new("schema_file")
                .value_name("SCHEMA")
                .value_parser(utils::path_arg)
                .help("Path to the JSON Schema file, as an alternative to --schema"),
        )
        .arg(
            Arg::new("resource")
                .short('r')
                .long("resource")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .action(clap::ArgAction::Append)
                .help("A JSON Schema document the schema may reference, reached by its file: URI or its root $id. Repeatable."),
        )
        .arg(
            Arg::new("output")
                .short('o')
                .long("output")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .help(output_help),
        )
        .args(jss_args())
        .args(retrieval::retrieval_args())
}

/// The arguments of `generate`.
#[expect(clippy::too_many_lines)]
fn generate_args(command: Command) -> Command {
    command
        .arg(
            Arg::new("lang")
                .required(true)
                .value_name("LANG")
                .ignore_case(true)
                .help("What to generate: rust (Rust types from JSON Schema) or json-schema (a JSON Schema from Rust source)"),
        )
        .arg(
            Arg::new("output")
                .short('o')
                .long("output")
                .value_name("PATH")
                .value_parser(utils::path_arg)
                .required_if_eq("lang", "rust")
                .help("rust: the output directory (required); generated .rs files use sanitized paths and each dir has a mod.rs. json-schema: the file to write the schema to (default: stdout)"),
        )
        .arg(
            Arg::new("inputs")
                .required(true)
                .value_name("INPUT")
                .value_parser(utils::path_arg)
                .num_args(1..)
                .help("rust: JSON Schema file(s), directory(ies) to search for .json, or \"-\" for stdin. json-schema: one Rust file, or \"-\" for stdin"),
        )
        .args(reverse::reverse_args())
        .args(jss_args())
        .arg(
            Arg::new("cgs-model-name-source")
                .long("cgs-model-name-source")
                .value_name("SOURCE")
                .value_parser(["title-first", "property-key"])
                .help("Codegen Settings: primary source for struct/type names (default: title-first)"),
        )
        .arg(
            Arg::new("cgs-dedupe-mode")
                .long("cgs-dedupe-mode")
                .value_name("MODE")
                .value_parser(["disabled", "functional", "full"])
                .help("Codegen Settings: dedupe identical object schemas (default: full)"),
        )
        .arg(
            Arg::new("cgs-unknown-properties")
                .long("cgs-unknown-properties")
                .value_name("MODE")
                .value_parser(["capture", "drop"])
                .help("Codegen Settings: keep (capture) or ignore (drop) object keys the schema does not name, overriding additionalProperties (default: follow the schema)"),
        )
        .arg(
            Arg::new("cgs-unique-items")
                .long("cgs-unique-items")
                .value_name("TYPE")
                .value_parser(["vec", "hash-set", "btree-set", "index-set"])
                .help("Codegen Settings: Rust collection for uniqueItems arrays; a set rejects a duplicate item when deserializing (default: vec; index-set needs the `indexmap` feature)"),
        )
        .arg(
            Arg::new("cgs-map-type")
                .long("cgs-map-type")
                .value_name("TYPE")
                .value_parser(["btree-map", "hash-map", "index-map"])
                .help("Codegen Settings: Rust map type for objects' string-keyed entries (maps and a struct's additional properties) (default: btree-map; index-map needs the `indexmap` feature)"),
        )
        .arg(
            Arg::new("cgs-root-name")
                .long("cgs-root-name")
                .value_name("NAME")
                .help("Codegen Settings: the name of each schema's root type, used as written; it outranks the title and keeps it when another type wants the same name (default: from the title or file name)"),
        )
        .arg(
            Arg::new("cgs-visibility")
                .long("cgs-visibility")
                .value_name("VIS")
                .value_parser(["public", "crate"])
                .help("Codegen Settings: visibility of every generated item and field: public = pub, crate = pub(crate) (default: public)"),
        )
        .arg(
            Arg::new("cgs-shared-path")
                .long("cgs-shared-path")
                .value_name("PATH")
                .help("Codegen Settings: the Rust path each schema's file re-exports deduplicated types from (default: super::shared)"),
        )
        .arg(
            Arg::new("cgs-header")
                .long("cgs-header")
                .value_name("TEXT")
                .help("Codegen Settings: text written as // comments at the top of every generated file, one per line (e.g. a license or a regenerate command)"),
        )
        .arg(
            Arg::new("cgs-crate-path")
                .long("cgs-crate-path")
                .value_name("PATH")
                .help("Codegen Settings: the Rust path the generated code reaches json_schema_rs through, for a crate that depends on it through a re-export (default: json_schema_rs)"),
        )
        .arg(
            Arg::new("cgs-macro-crate-path")
                .long("cgs-macro-crate-path")
                .value_name("PATH")
                .help("Codegen Settings: the Rust path the generated code reaches the json_schema_rs_macro derives through (default: json_schema_rs_macro)"),
        )
        .arg(
            Arg::new("cgs-flatten-single-entry-combinators")
                .long("cgs-flatten-single-entry-combinators")
                .action(clap::ArgAction::SetTrue)
                .help("Codegen Settings: generate an anyOf / oneOf with exactly one entry as that entry's type instead of a one-variant enum (default: off)"),
        )
        .arg(
            Arg::new("cgs-builders")
                .long("cgs-builders")
                .action(clap::ArgAction::SetTrue)
                .help("Codegen Settings: generate a builder for every struct (Name::builder(), a setter per field, then try_into(); every missing or unconvertible field is reported, and a self-validating struct is validated) (default: off)"),
        )
        .arg(
            Arg::new("cgs-string-enum-impls")
                .long("cgs-string-enum-impls")
                .value_name("BOOL")
                .value_parser(clap::value_parser!(bool))
                .help("Codegen Settings: string enums implement Display, FromStr and as_str() with their JSON values (default: true)"),
        )
        .arg(
            Arg::new("cgs-schema-defaults")
                .long("cgs-schema-defaults")
                .action(clap::ArgAction::SetTrue)
                .help("Codegen Settings: a type with a schema default (its own, or a struct's property defaults) implements Default with it, when the default is valid for the type (default: off)"),
        )
        .arg(
            Arg::new("cgs-self-validating")
                .long("cgs-self-validating")
                .value_name("BOOL")
                .value_parser(clap::value_parser!(bool))
                .help("Codegen Settings: generated types validate themselves against their schema (validate(), TryFrom<serde_json::Value>, anyOf / oneOf variants chosen by validation); the generated code embeds the schema parts their validation reaches (default: true)"),
        )
        .arg(
            Arg::new("cgs-constrained-newtypes")
                .long("cgs-constrained-newtypes")
                .value_name("BOOL")
                .value_parser(clap::value_parser!(bool))
                .help("Codegen Settings: generate a newtype for each string / integer / number / boolean whose schema asserts more than its Rust type holds (minLength, maxLength, pattern, bounds, multipleOf, ...); it validates on construction and deserialization (default: true)"),
        )
        .arg(
            Arg::new("cgs-format-types")
                .long("cgs-format-types")
                .value_name("MODE")
                .value_parser(["typed", "follow-dialect"])
                .help("Codegen Settings: when a format with a Rust type gets it (uuid: uuid::Uuid with the `uuid` feature; date-time / date: chrono types with the `chrono` feature; ipv4 / ipv6: std::net): typed = always, even where 2019-09 / 2020-12 only annotate formats (a deliberate divergence); follow-dialect = only where the dialect asserts the format, else String (default: typed)"),
        )
        .arg(
            Arg::new("cgs-discriminators")
                .long("cgs-discriminators")
                .value_name("MODE")
                .value_parser(["ignored", "tagged"])
                .help("Codegen Settings: what an OpenAPI `discriminator` beside a oneOf / anyOf of $refs does: ignored = nothing; tagged = with --cgs-self-validating false, the tag property picks the variant a union deserializes (mapping, else the component name; defaultMapping for a missing or unmapped tag) when every variant's struct declares the tag as a required string (default: ignored)"),
        )
        .arg(
            Arg::new("cgs-read-write-only")
                .long("cgs-read-write-only")
                .value_name("MODE")
                .value_parser(["follow-required", "optional"])
                .help("Codegen Settings: what a required property marked readOnly or writeOnly (OpenAPI: sent only in responses / only in requests) becomes: follow-required = a required field, as `required` says; optional = an Option field, so one type holds both requests and responses (validate() still checks `required`) (default: follow-required)"),
        )
        .arg(
            Arg::new("cgs-coerce-types")
                .long("cgs-coerce-types")
                .value_name("MODE")
                .value_parser(["scalars", "arrays"])
                .help("Codegen Settings: TryFrom<serde_json::Value> and Validated<T> of a generated type first convert each value to a type its schema asks for, as `validate --coerce-types` does (a plain from_str or from_value never changes a value); needs --cgs-self-validating true (default: off)"),
        )
        .arg(
            Arg::new("cgs-remove-additional")
                .long("cgs-remove-additional")
                .value_name("MODE")
                .value_parser(["disallowed", "undeclared"])
                .help("Codegen Settings: TryFrom<serde_json::Value> and Validated<T> of a generated type first remove members, as `validate --remove-additional` does (a plain from_str or from_value never changes a value): disallowed = those its schema forbids; undeclared = also those it does not declare, in an object where it declares some; needs --cgs-self-validating true (default: off)"),
        )
        .arg(
            Arg::new("cgs-apply-defaults")
                .long("cgs-apply-defaults")
                .action(clap::ArgAction::SetTrue)
                .help("Codegen Settings: TryFrom<serde_json::Value> and Validated<T> of a generated type first insert the `default` of every missing property, as `validate --apply-defaults` does (a plain from_str or from_value never changes a value); needs --cgs-self-validating true (default: off)"),
        )
        .arg(
            Arg::new("cgs-derive")
                .long("cgs-derive")
                .value_name("PATH")
                .action(clap::ArgAction::Append)
                .help("Codegen Settings: a derive macro every generated struct, enum and union gets on top of its own (e.g. schemars::JsonSchema); repeatable"),
        )
        .arg(
            Arg::new("cgs-attr")
                .long("cgs-attr")
                .value_name("ATTR")
                .action(clap::ArgAction::Append)
                .help("Codegen Settings: an attribute every generated struct, enum and union gets, written as the text inside #[...] (e.g. non_exhaustive); repeatable"),
        )
        .arg(
            Arg::new("cgs-patch")
                .long("cgs-patch")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .help("Codegen Settings: a JSON file of changes to single generated types, keyed by generated name: {\"Veg\": {\"rename\": \"Vegetable\", \"derives\": [\"Hash\"], \"attrs\": [\"non_exhaustive\"]}}"),
        )
        .arg(
            Arg::new("cgs-convert")
                .long("cgs-convert")
                .value_name("TYPE=SCHEMA")
                .action(clap::ArgAction::Append)
                .help("Codegen Settings: generate TYPE wherever a subschema equals the JSON SCHEMA, ignoring annotations (e.g. 'rust_decimal::Decimal={\"type\":\"string\",\"format\":\"decimal\"}'); the first match wins; repeatable"),
        )
        .arg(
            Arg::new("cgs-replace")
                .long("cgs-replace")
                .value_name("NAME=TYPE")
                .action(clap::ArgAction::Append)
                .help("Codegen Settings: use TYPE in place of the generated type NAME, which is not generated (e.g. Ipv4=my::Ipv4); repeatable"),
        )
        .arg(
            Arg::new("cgs-crate")
                .long("cgs-crate")
                .value_name("[RENAME=]CRATE@VERSION")
                .action(clap::ArgAction::Append)
                .help("Codegen Settings: a crate the output depends on, whose types a subschema's x-rust-type extension may name; an extension whose version requirement VERSION meets uses the crate's type instead of generating one (e.g. my-types@1.2; * = any version, ! = never; RENAME= when the output knows the crate by another name); repeatable"),
        )
        .arg(
            Arg::new("cgs-unknown-crates")
                .long("cgs-unknown-crates")
                .value_name("MODE")
                .value_parser(["generate", "allow", "deny"])
                .help("Codegen Settings: what an x-rust-type naming a crate not given by --cgs-crate does: generate = ignore the extension and generate the type; allow = use the extension's type; deny = fail (default: generate)"),
        )
        .args(retrieval::retrieval_args())
}

/// The arguments of `validate`.
#[expect(clippy::too_many_lines)]
fn validate_args(command: Command) -> Command {
    command
        .arg(
            Arg::new("schema")
                .short('s')
                .long("schema")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .help("Path to the JSON Schema file (YAML 1.2 when it ends in .yaml or .yml). Use \"-\" for stdin. If omitted, each payload's `$schema` property names its schema, resolved against the payload's file"),
        )
        .arg(
            Arg::new("payload")
                .short('p')
                .long("payload")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .action(clap::ArgAction::Append)
                .help("Path to a JSON payload to validate (YAML 1.2 when it ends in .yaml or .yml). Repeatable; each payload gets its own verdict. If omitted, one payload is read from stdin."),
        )
        .arg(
            Arg::new("reject-duplicate-keys")
                .long("reject-duplicate-keys")
                .action(clap::ArgAction::SetTrue)
                .help("Refuse a JSON payload that repeats a key in one object, such as {\"age\": \"x\", \"age\": 5}. Without it the last value is validated and the others are ignored. A YAML payload that repeats a key is always refused."),
        )
        .arg(
            Arg::new("resource")
                .short('r')
                .long("resource")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .action(clap::ArgAction::Append)
                .help("A JSON Schema document the schema may reference, reached by its file: URI or its root $id. Repeatable."),
        )
        .arg(
            Arg::new("regex-engine")
                .long("regex-engine")
                .value_name("ENGINE")
                .value_parser(["ecma", "linear"])
                .help("The engine for pattern and patternProperties: ecma = ECMA-262 as the spec requires (backtracking); linear = linear-time matching for untrusted schemas, refusing backreferences and lookaround (linear needs the `linear-regex` feature; default: ecma)"),
        )
        .arg(
            Arg::new("regex-size-limit")
                .long("regex-size-limit")
                .value_name("BYTES")
                .value_parser(clap::value_parser!(usize))
                .help("The most memory one pattern may compile to under --regex-engine linear; a larger pattern is a schema error (needs the `linear-regex` feature; default: 10485760, 10 MiB)"),
        )
        .arg(
            Arg::new("max-depth")
                .long("max-depth")
                .value_name("LEVELS")
                .value_parser(clap::value_parser!(usize))
                .help("How deeply evaluation may nest subschemas before the instance fails; at most the built-in stack guard (default: the guard, 2048 levels in a release build)"),
        )
        .arg(
            Arg::new("max-errors")
                .long("max-errors")
                .value_name("COUNT")
                .value_parser(clap::value_parser!(std::num::NonZeroUsize))
                .conflicts_with("output")
                .help("Report at most this many errors, ending evaluation at the last one; anyOf / oneOf causes and the closing error of --error-limit are not counted (default: every error up to --error-limit)"),
        )
        .arg(
            Arg::new("error-limit")
                .long("error-limit")
                .value_name("COUNT")
                .value_parser(clap::value_parser!(usize))
                .help("The most errors to record, those of failed anyOf and oneOf branches included, before the list ends with an error saying it is incomplete; 0 removes the limit (default: 1000000)"),
        )
        .arg(
            Arg::new("masked")
                .long("masked")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with("output")
                .help("Print the errors without the payload's values (`/age: value is above maximum 10`), for logs of sensitive data"),
        )
        .arg(
            Arg::new("messages")
                .long("messages")
                .value_name("FILE")
                .value_parser(utils::path_arg)
                .conflicts_with_all(["output", "masked"])
                .help("A JSON object (YAML 1.2 when the file ends in .yaml or .yml) of message templates keyed by error kind, replacing those kinds' messages, for custom wording or another language: {\"AboveMaximum\": \"Wert {actual} ist größer als {maximum}\"}. Keys are the library's ValidationErrorKind variant names; placeholders are their fields"),
        )
        .arg(
            Arg::new("best-match")
                .long("best-match")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with_all(["output", "max-errors"])
                .help("Print only the one error most likely to say what is wrong with each payload, as the library's best_match picks it (the summary still counts every error)"),
        )
        .arg(
            Arg::new("coerce-types")
                .long("coerce-types")
                .value_name("MODE")
                .value_parser(["scalars", "arrays"])
                .conflicts_with("output")
                .help("Convert each value to a type its schema asks for before validating (\"5\" to 5, \"true\" to true, 1 to \"1\", \"\" to null; arrays also wraps a scalar into [x], unless a recursive schema asks for arrays without end, and unwraps a one-item array). With several allowed types, the first that works in the fixed order string, number/integer, boolean, null wins, whatever order the schema lists them in: \"1\" under {\"type\":[\"integer\",\"boolean\"]} becomes 1. Print the payload as changed to stdout when it conforms. Only schemas that apply whatever the payload holds change it, not anyOf, oneOf, not or if/then/else branches"),
        )
        .arg(
            Arg::new("remove-additional")
                .long("remove-additional")
                .value_name("MODE")
                .value_parser(["disallowed", "undeclared"])
                .conflicts_with("output")
                .help("Remove the members of an object its schema forbids before validating (disallowed: those additionalProperties: false or unevaluatedProperties: false reject; undeclared: also those it does not declare, in an object where it declares some), and print the payload as changed to stdout when it conforms"),
        )
        .arg(
            Arg::new("apply-defaults")
                .long("apply-defaults")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with("output")
                .help("Insert the `default` of every missing property the schema lists before validating, and print the payload with its defaults to stdout when it conforms"),
        )
        .arg(
            Arg::new("output")
                .long("output")
                .value_name("FORMAT")
                .value_parser(["flag", "basic", "detailed", "verbose"])
                .help("Print the result to stdout as JSON in a standard output format (2020-12 core §12): flag = the verdict; basic = a flat list of errors, or of the annotations of a valid payload; detailed = the same nested by schema structure; verbose = every subschema evaluated. With several payloads, a JSON array of {\"instance\": FILE, \"output\": ...} (default: one line per error on stderr)"),
        )
        .arg(
            Arg::new("errors-only")
                .long("errors-only")
                .action(clap::ArgAction::SetTrue)
                .requires("output")
                .help("With --output, leave out the output of every payload that conforms"),
        )
        .args(jss_args())
        .args(retrieval::retrieval_args())
}

#[expect(clippy::too_many_lines)]
pub fn run() {
    // Each subcommand's arguments are deferred: clap builds them only for the one that runs, so a
    // command's startup does not pay for the others' arguments.
    let cmd = Command::new("jsonschemars")
        .version(env!("CARGO_PKG_VERSION"))
        .about("JSON Schema tooling for every draft ever released (draft 0, 1, 2, 3, 4, 5, 6, 7, 2019-09 and 2020-12): validate JSON, generate Rust types or schemas, bundle, dereference and lint schemas")
        .subcommand(
            Command::new("generate")
                .about("Generate Rust types from JSON Schema files or directories (`generate rust`), or a JSON Schema from the #[derive(ToJsonSchema)] types of a Rust file (`generate json-schema`)")
                .defer(generate_args),
        )
        .subcommand(
            Command::new("validate")
                .about("Validate a JSON instance against a JSON Schema and the documents it references")
                .defer(validate_args),
        )
        .subcommand(
            Command::new("bundle")
                .about("Write one JSON Schema document that holds every document the schema references (2020-12 core §9.3)")
                .defer(|command: Command| {
                    transform_args(command, "Write the bundle to this file (default: stdout)")
                }),
        )
        .subcommand(
            Command::new("dereference")
                .about("Write the schema with every reference replaced by its target, for tools that do not resolve references (a recursive reference becomes a JSON Pointer to its ancestor)")
                .defer(|command: Command| {
                    transform_args(command, "Write the dereferenced schema to this file (default: stdout)")
                }),
        )
        .subcommand(
            Command::new("canonicalize")
                .about("Write the schema in one normal form (sorted keywords, deduplicated `type`, `enum`, `required` and `dependentRequired`, whole numbers as integers, no assertions that accept everything, `{}` as `true`), keeping its verdicts, annotations and references")
                .defer(|command: Command| {
                    transform_args(command, "Write the canonical schema to this file (default: stdout)")
                }),
        )
        .subcommand(
            Command::new("lint")
                .about("Report likely mistakes in JSON Schema documents (unknown keywords, keywords from another draft, `required` properties that `additionalProperties: false` forbids, unused definitions...) without validating anything. Only the documents given are linted: one that a `$ref` names is not loaded. Exit code: 0 no findings, 1 findings, 2 a schema could not be read")
                .defer(lint_args),
        );
    let matches: ArgMatches = cmd.try_get_matches().unwrap_or_else(|error: clap::Error| {
        if !error.use_stderr() {
            error.exit();
        }
        // clap's `error: ...` line, with the code and name of a misused command line.
        let text: String = error.render().to_string();
        let (first, rest): (&str, &str) = text.split_once('\n').unwrap_or((&text, ""));
        write_diagnostic(
            diagnostics::Severity::Error,
            diagnostics::USAGE,
            format_args!("{}", first.strip_prefix("error: ").unwrap_or(first)),
        );
        if !rest.trim().is_empty() {
            write_stderr_line(format_args!("{}", rest.trim_end()));
        }
        write_docs_links();
        std::process::exit(error.exit_code());
    });

    let result: Result<(), CliFailure> = match matches.subcommand() {
        Some(("generate", gen_m)) => 'generate: {
            let lang: &str = gen_m
                .get_one::<String>("lang")
                .map(String::as_str)
                .expect("required LANG");
            if lang.eq_ignore_ascii_case("json-schema") {
                break 'generate reverse::run_reverse(gen_m);
            }
            if !lang.eq_ignore_ascii_case("rust") {
                break 'generate Err(CliFailure::new(
                    diagnostics::INVALID_OPTION_VALUE,
                    format!("unsupported language: {lang}; supported: rust, json-schema"),
                ));
            }
            let mut reverse_only: Vec<String> = gen_m
                .ids()
                .map(clap::Id::as_str)
                .filter(|id| reverse::is_reverse_arg(id))
                .filter(|id| gen_m.value_source(id) == Some(clap::parser::ValueSource::CommandLine))
                .map(|id| format!("--{id}"))
                .collect();
            reverse_only.sort();
            if !reverse_only.is_empty() {
                break 'generate Err(CliFailure::usage(format!(
                    "{} {} to `generate json-schema` only",
                    reverse_only.join(", "),
                    if reverse_only.len() == 1 {
                        "applies"
                    } else {
                        "apply"
                    }
                )));
            }
            let output_dir: PathBuf = gen_m
                .get_one::<PathBuf>("output")
                .cloned()
                .expect("required --output");
            let inputs: Vec<PathBuf> = gen_m
                .get_many::<PathBuf>("inputs")
                .map_or_default(|it| it.cloned().collect());
            let schema_settings: JsonSchemaSettings = jss_settings(gen_m);
            let retrieval: RefRetrieval = RefRetrieval::from_matches(gen_m);
            generate::code_gen_settings(gen_m)
                .map_err(|message: String| {
                    CliFailure::new(diagnostics::INVALID_OPTION_VALUE, message)
                })
                .and_then(|code_gen_settings| {
                    generate::run_generate(
                        &inputs,
                        &output_dir,
                        &schema_settings,
                        &code_gen_settings,
                        &retrieval,
                    )
                })
        }
        Some(("validate", val_m)) => {
            let schema: Option<PathBuf> = val_m.get_one::<PathBuf>("schema").cloned();
            let payloads: Vec<PathBuf> = val_m
                .get_many::<PathBuf>("payload")
                .map_or_default(|it| it.cloned().collect());
            let resources: Vec<PathBuf> = val_m
                .get_many::<PathBuf>("resource")
                .map_or_default(|it| it.cloned().collect());
            let schema_settings: JsonSchemaSettings = jss_settings(val_m);
            let retrieval: RefRetrieval = RefRetrieval::from_matches(val_m);
            validate::error_messages(val_m).and_then(|messages: Option<ErrorMessages>| {
                let compile: CompiledSchemaBuilder = validate::compile_options(val_m)?;
                validate::run_validate(
                    &validate::Inputs {
                        schema: schema.as_deref(),
                        payloads: &payloads,
                        payload_settings: &InstanceSettings::builder()
                            .reject_duplicate_keys(val_m.get_flag("reject-duplicate-keys"))
                            .build(),
                        resources: &resources,
                    },
                    &schema_settings,
                    &retrieval,
                    &compile,
                    validate::report(val_m, messages.as_ref()),
                )
            })
        }
        Some((name @ ("bundle" | "dereference" | "canonicalize"), transform_m)) => {
            let transform: Transform = match name {
                "bundle" => Transform::Bundle,
                "dereference" => Transform::Dereference,
                _ => Transform::Canonicalize,
            };
            let schema: PathBuf = transform_m
                .get_one::<PathBuf>("schema")
                .or_else(|| transform_m.get_one::<PathBuf>("schema_file"))
                .cloned()
                .expect("--schema or SCHEMA is required");
            let resources: Vec<PathBuf> = transform_m
                .get_many::<PathBuf>("resource")
                .map_or_default(|it| it.cloned().collect());
            let output: Option<PathBuf> = transform_m.get_one::<PathBuf>("output").cloned();
            transform::run_transform(
                transform,
                &schema,
                &resources,
                output.as_deref(),
                &jss_settings(transform_m),
                &RefRetrieval::from_matches(transform_m),
            )
        }
        Some(("lint", lint_m)) => {
            let schemas: Vec<PathBuf> = lint_m
                .get_many::<PathBuf>("schemas")
                .map_or_default(|it| it.cloned().collect());
            let mut settings = JsonSchemaSettings::builder()
                .lenient_refs(lint_m.get_flag("jss-lenient-refs"))
                .lenient_booleans(lint_m.get_flag("jss-lenient-booleans"))
                .lenient_draft3_keywords(lint_m.get_flag("jss-lenient-draft3-keywords"));
            if let Some(version) = spec_version(lint_m, "jss-forced-spec-version") {
                settings = settings.forced_spec_version(version);
            }
            if let Some(version) = spec_version(lint_m, "jss-default-spec-version") {
                settings = settings.default_spec_version(version);
            }
            if lint_m
                .get_one::<String>("jss-input-format")
                .is_some_and(|format: &String| format == "openapi")
            {
                settings = settings.input_format(InputFormat::OpenApi);
            }
            if let Some(siblings) = ref_siblings(lint_m) {
                settings = settings.ref_siblings(siblings);
            }
            let allow: Vec<LintRule> = lint_m
                .get_many::<LintRule>("allow")
                .map_or_default(|it| it.copied().collect());
            let output: lint::LintOutput = match lint_m.get_one::<String>("output") {
                Some(format) if format == "json" => lint::LintOutput::Json,
                _ => lint::LintOutput::Text,
            };
            lint::run_lint(&schemas, &settings.build(), &allow, output)
        }
        _ => Err(CliFailure::new(
            diagnostics::USAGE,
            "expected subcommand: generate, validate, bundle, dereference, canonicalize or lint",
        )),
    };
    if let Err(failure) = result {
        failure.problem.write_error("");
        write_docs_links();
        std::process::exit(failure.exit_code);
    }
    write_docs_links();
}
