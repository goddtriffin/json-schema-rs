//! The diagnostic registry: a permanent code and a name for every error and warning the library,
//! the CLI and the playground report.
//!
//! Each [`Diagnostic`] has a code, `JSRS` and five digits (a two-digit [`Area`], then a
//! three-digit number), and a kebab-case name; a validation diagnostic is named for its JSON
//! Schema keyword (`min-length`). Neither ever changes or is given to another diagnostic: one
//! that is retired stays in [`ALL`], [`Lifecycle::Deprecated`] and then [`Lifecycle::Removed`].
//! Every error and warning type implements [`HasDiagnostic`]; its `Display` stays the plain
//! message, and output for people puts the code and name in front of it, rustc style
//! ([`Diagnostic::label`]):
//!
//! ```text
//! warning[JSRS02001] unknown-keyword: /minLenght: "minLenght" is not a draft 2020-12 keyword, so it is ignored; did you mean "minLength"?
//! ```
//!
//! [`ALL`] serializes to JSON (each entry's `code`, `name`, `area`, `severity`, `lifecycle` and
//! `summary`) for tools that read the registry. Why: DESIGN.md, *Diagnostics*.
//!
//! ```
//! use json_schema_rs::diagnostics::{self, Diagnostic, HasDiagnostic};
//! use json_schema_rs::{Schema, validate};
//! use serde_json::json;
//!
//! let schema: Schema = Schema::try_from(&json!({"minLength": 2})).unwrap();
//! let error = validate(&schema, &json!("a")).unwrap_err();
//! let diagnostic: &Diagnostic = error.diagnostic();
//! assert_eq!(("JSRS04015", "min-length"), (diagnostic.code, diagnostic.name));
//! assert_eq!(Some(diagnostic), diagnostics::find("jsrs04015"));
//! ```

use serde::Serialize;
use std::fmt;

/// The part of the library a diagnostic comes from: the first two digits of its code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Area {
    /// `01`: reading a schema document (JSON, keywords, `$schema`, `OpenAPI`).
    Parsing,
    /// `02`: schema lint.
    Lint,
    /// `03`: generating Rust, and the generated types at run time.
    Codegen,
    /// `04`: validating an instance, and compiling a schema to validate with.
    Validation,
    /// `05`: generating a schema from Rust types or Rust source.
    ReverseCodegen,
    /// `06`: `$ref`, `$id` and anchors, and loading the documents they name.
    Ref,
    /// `07`: `format`.
    Formats,
    /// `08`: the `jsonschemars` command line.
    Cli,
}

impl Area {
    /// The area of `code` (`JSRS` and five digits), from its first two digits.
    ///
    /// # Panics
    ///
    /// When the digits name no area: at compile time, for a registry entry.
    const fn of_code(code: &str) -> Area {
        let bytes: &[u8] = code.as_bytes();
        match (bytes[4], bytes[5]) {
            (b'0', b'1') => Area::Parsing,
            (b'0', b'2') => Area::Lint,
            (b'0', b'3') => Area::Codegen,
            (b'0', b'4') => Area::Validation,
            (b'0', b'5') => Area::ReverseCodegen,
            (b'0', b'6') => Area::Ref,
            (b'0', b'7') => Area::Formats,
            (b'0', b'8') => Area::Cli,
            _ => panic!("a diagnostic code's area is 01 to 08"),
        }
    }
}

/// How bad a diagnostic is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    /// No result: the input cannot be used, or the schema cannot mean what it says (the
    /// metaschema rejects it, or no instance of the type it describes is valid).
    Error,
    /// A result, but part of the input has no effect or is read another way than written.
    Warning,
}

impl Severity {
    /// The severity's name: `"error"` or `"warning"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a diagnostic is still reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lifecycle {
    /// Reported.
    Active,
    /// Still reported, but going away: a later release removes it.
    Deprecated,
    /// No longer reported. Its code and name stay taken.
    Removed,
}

/// One entry of the registry: a kind of error or warning, with its permanent code and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[non_exhaustive]
pub struct Diagnostic {
    /// `JSRS`, the two-digit [`Area`], then a three-digit number: `JSRS02001`.
    pub code: &'static str,
    /// Kebab case; a validation diagnostic's is its JSON Schema keyword's: `min-length`.
    pub name: &'static str,
    /// Where it comes from: the code's first two digits.
    pub area: Area,
    /// How bad it is where it is reported. A few are reported at either severity (a `cfg_attr`
    /// that hides a derive is an error for the root type and a warning elsewhere); this is the
    /// usual one.
    pub severity: Severity,
    /// Whether it is still reported.
    pub lifecycle: Lifecycle,
    /// What it means, in one sentence.
    pub summary: &'static str,
}

impl Diagnostic {
    /// The page that explains it: `https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword`.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://jsonschemars.com/diagnostics/{}-{}",
            self.code.to_ascii_lowercase(),
            self.name
        )
    }

    /// `message` with the diagnostic in front, rustc style, at the diagnostic's severity:
    /// `warning[JSRS02001] unknown-keyword: <message>`.
    #[must_use]
    pub const fn label<M: fmt::Display>(&'static self, message: M) -> Labeled<M> {
        self.label_as(self.severity, message)
    }

    /// `message` with the diagnostic in front at `severity`: `error[JSRS04015] min-length:
    /// <message>`.
    #[must_use]
    pub const fn label_as<M: fmt::Display>(
        &'static self,
        severity: Severity,
        message: M,
    ) -> Labeled<M> {
        Labeled {
            diagnostic: self,
            severity,
            message,
        }
    }
}

/// A message with its diagnostic in front (see [`Diagnostic::label`]).
#[derive(Debug, Clone, Copy)]
pub struct Labeled<M> {
    diagnostic: &'static Diagnostic,
    severity: Severity,
    message: M,
}

impl<M: fmt::Display> fmt::Display for Labeled<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}[{}] {}: {}",
            self.severity, self.diagnostic.code, self.diagnostic.name, self.message
        )
    }
}

/// An error or warning with a registry entry.
pub trait HasDiagnostic {
    /// Its registry entry. A wrapper or a list of errors gives its first inner error's.
    fn diagnostic(&self) -> &'static Diagnostic;

    /// Every problem it reports, each with its own registry entry and message, in order: itself
    /// for one error, each inner error for a list or a wrapper of one (with the wrapper's words
    /// in front of each), so a list of different errors is labelled line by line.
    fn problems(&self) -> Vec<(&'static Diagnostic, String)>
    where
        Self: fmt::Display,
    {
        vec![(self.diagnostic(), self.to_string())]
    }
}

/// `problems` with `prefix` in front of each message.
pub(crate) fn prefixed(
    prefix: &str,
    problems: Vec<(&'static Diagnostic, String)>,
) -> Vec<(&'static Diagnostic, String)> {
    problems
        .into_iter()
        .map(|(diagnostic, message): (&'static Diagnostic, String)| {
            (diagnostic, format!("{prefix}{message}"))
        })
        .collect()
}

/// The entry with this code (any case: `jsrs02001`) or name (`unknown-keyword`).
#[must_use]
pub fn find(code_or_name: &str) -> Option<&'static Diagnostic> {
    ALL.iter().copied().find(|diagnostic: &&Diagnostic| {
        diagnostic.code.eq_ignore_ascii_case(code_or_name) || diagnostic.name == code_or_name
    })
}

/// `code`'s five digits as a number: `JSRS05005` is 5005.
#[cfg(feature = "from-rust")]
pub(crate) fn code_number(code: &str) -> u16 {
    code.bytes()
        .skip("JSRS".len())
        .fold(0, |number: u16, digit: u8| {
            number
                .wrapping_mul(10)
                .wrapping_add(u16::from(digit.wrapping_sub(b'0')))
        })
}

/// The entry whose code's five digits are `number` (5005 is `JSRS05005`).
#[cfg(feature = "from-rust")]
pub(crate) fn find_number(number: u16) -> Option<&'static Diagnostic> {
    ALL.iter()
        .copied()
        .find(|diagnostic: &&Diagnostic| code_number(diagnostic.code) == number)
}

/// Declares each entry as a constant and lists them all in [`ALL`], in code order.
macro_rules! registry {
    ($($ident:ident: $code:literal, $name:literal, $severity:ident, $lifecycle:ident, $summary:literal;)*) => {
        $(
            #[doc = concat!("`", $code, "` `", $name, "`: ", $summary)]
            pub const $ident: &Diagnostic = &Diagnostic {
                code: $code,
                name: $name,
                area: Area::of_code($code),
                severity: Severity::$severity,
                lifecycle: Lifecycle::$lifecycle,
                summary: $summary,
            };
        )*

        /// Every entry, retired ones included, in code order.
        pub const ALL: &[&Diagnostic] = &[$($ident),*];
    };
}

registry! {
    // 01 parsing
    INVALID_JSON: "JSRS01001", "invalid-json", Error, Active,
        "The text is not valid JSON, or does not have the shape expected.";
    DISALLOWED_UNKNOWN_KEYWORD: "JSRS01002", "disallowed-unknown-keyword", Error, Active,
        "Strict parsing rejects a key the schema's draft does not define.";
    INVALID_KEYWORD_VALUE: "JSRS01003", "invalid-keyword-value", Error, Active,
        "A keyword's value is not of the type or shape its draft allows.";
    READ_FAILED: "JSRS01004", "read-failed", Error, Active,
        "A file or stdin could not be read.";
    UNKNOWN_SCHEMA_URI: "JSRS01005", "unknown-schema-uri", Error, Active,
        "`$schema` names no known draft or metaschema, and unknown ones are rejected.";
    UNKNOWN_SCHEMA_URI_FALLBACK: "JSRS01006", "unknown-schema-uri-fallback", Warning, Active,
        "`$schema` names no known draft or metaschema, so the default draft's rules apply.";
    UNSUPPORTED_DRAFT: "JSRS01007", "unsupported-draft", Warning, Active,
        "The draft (00 to 02) has no rule set of its own, so draft 4's rules apply.";
    METASCHEMA_VIOLATION: "JSRS01008", "metaschema-violation", Error, Active,
        "The schema does not conform to its draft's metaschema.";
    SCHEMA_NESTING_LIMIT: "JSRS01009", "schema-nesting-limit", Error, Active,
        "The schema nests deeper than the parser reads.";
    INVALID_JSON_POINTER: "JSRS01010", "invalid-json-pointer", Error, Active,
        "A JSON Pointer is not well formed (RFC 6901).";
    UNKNOWN_JSON_TYPE: "JSRS01011", "unknown-json-type", Error, Active,
        "A name is not one of the seven JSON types.";
    OPENAPI_MISSING_VERSION: "JSRS01012", "openapi-missing-version", Error, Active,
        "An OpenAPI document has no `openapi` version.";
    OPENAPI_UNSUPPORTED_VERSION: "JSRS01013", "openapi-unsupported-version", Error, Active,
        "The OpenAPI version is not 3.0, 3.1 or 3.2.";
    OPENAPI_INVALID_COMPONENTS: "JSRS01014", "openapi-invalid-components", Error, Active,
        "An OpenAPI document's `components` or `components/schemas` is not an object.";
    OPENAPI_UNKNOWN_SCHEMA: "JSRS01015", "openapi-unknown-schema", Error, Active,
        "The OpenAPI schema asked for is not in `components/schemas`.";
    OPENAPI_UNSUPPORTED_REFERENCE: "JSRS01016", "openapi-unsupported-reference", Error, Active,
        "A reference in an OpenAPI 3.0 document is not one this library follows.";
    OPENAPI_SCHEMA_WITHOUT_OPENAPI: "JSRS01017", "openapi-schema-without-openapi", Error, Active,
        "An OpenAPI schema name is set while the input is read as JSON Schema.";
    OPENAPI_INVALID_DOCUMENT_URI: "JSRS01018", "openapi-invalid-document-uri", Error, Active,
        "The OpenAPI document URI is not an absolute URI.";
    OPENAPI_NULLABLE_REF_WITHOUT_OPENAPI: "JSRS01019", "openapi-nullable-ref-without-openapi", Error, Active,
        "Nullable references are allowed while the input is read as JSON Schema.";
    OPENAPI_NULLABLE_REF_OUTSIDE_3_0: "JSRS01020", "openapi-nullable-ref-outside-3-0", Error, Active,
        "Nullable references are allowed for an OpenAPI 3.1 or 3.2 document, which has no `nullable`.";
    OPENAPI_OPERATION_SCHEMAS_WITHOUT_OPENAPI: "JSRS01021", "openapi-operation-schemas-without-openapi", Error, Active,
        "Operation schemas are included while the input is read as JSON Schema.";
    OPENAPI_INVALID_PATHS: "JSRS01022", "openapi-invalid-paths", Error, Active,
        "Operation schemas are included and an OpenAPI document's `paths` is not an object.";
    OPENAPI_INVALID_WEBHOOKS: "JSRS01023", "openapi-invalid-webhooks", Error, Active,
        "Operation schemas are included and an OpenAPI document's `webhooks` is not an object.";
    OPENAPI_UNRESOLVED_REFERENCE: "JSRS01024", "openapi-unresolved-reference", Error, Active,
        "An OpenAPI `$ref` to a parameter, response, request body or path item resolves to nothing.";
    OPENAPI_REFERENCE_CYCLE: "JSRS01025", "openapi-reference-cycle", Error, Active,
        "OpenAPI `$ref`s to parameters, responses, request bodies or path items form a cycle.";

    // 02 lint
    UNKNOWN_KEYWORD: "JSRS02001", "unknown-keyword", Warning, Active,
        "A key no draft defines, one or two edits from a keyword: likely a typo.";
    OTHER_DRAFT_KEYWORD: "JSRS02002", "other-draft-keyword", Warning, Active,
        "A keyword another draft defines, which the schema's draft ignores.";
    INAPPLICABLE_KEYWORD: "JSRS02003", "inapplicable-keyword", Warning, Active,
        "A keyword that constrains a type that `type` excludes, so it never applies.";
    REQUIRED_UNDECLARED: "JSRS02004", "required-undeclared", Error, Active,
        "A `required` property that `additionalProperties: false` forbids: no object is valid.";
    UNREACHABLE_DEFINITION: "JSRS02005", "unreachable-definition", Warning, Active,
        "A root `$defs` or `definitions` entry no `$ref` from the root reaches.";
    ITEMS_ARRAY: "JSRS02006", "items-array", Error, Active,
        "An array `items` in a draft where `items` is one schema (2020-12 writes a tuple as `prefixItems`).";
    ENUM_WITH_CONST: "JSRS02007", "enum-with-const", Warning, Active,
        "`enum` beside `const`: `const` alone decides.";
    EMPTY_COMBINATOR: "JSRS02008", "empty-combinator", Error, Active,
        "An empty `allOf`, `anyOf` or `oneOf`, which no draft allows.";

    // 03 codegen
    CODEGEN_WRITE_FAILED: "JSRS03001", "codegen-write-failed", Error, Active,
        "Generated code could not be written.";
    UNSUPPORTED_SUBSCHEMA: "JSRS03002", "unsupported-subschema", Error, Active,
        "A subschema has no Rust type the generator can write.";
    INVALID_CONVERSION_TYPE: "JSRS03003", "invalid-conversion-type", Error, Active,
        "A type conversion's Rust type is not a Rust type.";
    INEXACT_NUMBER: "JSRS03004", "inexact-number", Error, Active,
        "A number in the schema does not fit the Rust type generated for it exactly.";
    UNION_MISMATCH: "JSRS03005", "union-mismatch", Error, Active,
        "A value matched no variant (`anyOf`), or not exactly one (`oneOf`), of a generated enum.";
    NON_FINITE_NUMBER: "JSRS03006", "non-finite-number", Error, Active,
        "A generated type holds NaN or an infinity, which JSON cannot write.";
    NEWTYPE_PARSE_FAILED: "JSRS03007", "newtype-parse-failed", Error, Active,
        "A generated newtype's string did not parse into its inner type.";
    BUILDER_MISSING_FIELD: "JSRS03008", "builder-missing-field", Error, Active,
        "A generated builder's required field was not set.";
    BUILDER_CONVERSION_FAILED: "JSRS03009", "builder-conversion-failed", Error, Active,
        "A value given to a generated builder did not convert into the field's type.";
    UNKNOWN_ENUM_VALUE: "JSRS03010", "unknown-enum-value", Error, Active,
        "Text is not one of a generated string enum's values.";
    BOOLEAN_CONVERSION_SCHEMA: "JSRS03011", "boolean-conversion-schema", Error, Active,
        "A type conversion's schema is `true` or `false`, which has no keywords to match.";
    INVALID_CONVERSION_SCHEMA: "JSRS03012", "invalid-conversion-schema", Error, Active,
        "A type conversion's schema does not parse.";
    INVALID_REPLACEMENT_TYPE: "JSRS03013", "invalid-replacement-type", Error, Active,
        "A type replacement's Rust type is not a Rust type.";
    UNKNOWN_REPLACEMENT_TARGET: "JSRS03014", "unknown-replacement-target", Error, Active,
        "A type replacement names no generated type.";
    ROOT_TYPE_REPLACEMENT: "JSRS03015", "root-type-replacement", Error, Active,
        "A type replacement names a schema's root type, which cannot be replaced.";
    INVALID_DERIVE: "JSRS03016", "invalid-derive", Error, Active,
        "An extra derive is not a Rust path.";
    INVALID_EXTRA_ATTRIBUTE: "JSRS03017", "invalid-extra-attribute", Error, Active,
        "An extra attribute is not the text inside `#[...]`.";
    REFUSED_SERDE_ARGUMENT: "JSRS03018", "refused-serde-argument", Error, Active,
        "An extra attribute gives a serde container argument generated types refuse.";
    INVALID_ROOT_NAME: "JSRS03019", "invalid-root-name", Error, Active,
        "The root type's name is not a Rust identifier.";
    RESERVED_ROOT_NAME: "JSRS03020", "reserved-root-name", Error, Active,
        "The root type's name is a type the generated code uses.";
    INVALID_SHARED_PATH: "JSRS03021", "invalid-shared-path", Error, Active,
        "The shared module's path is not a Rust path.";
    INVALID_CRATE_PATH: "JSRS03022", "invalid-crate-path", Error, Active,
        "The crate path or macro crate path is not a Rust path.";
    CRATE_PATH_NOT_A_CRATE: "JSRS03023", "crate-path-not-a-crate", Error, Active,
        "The crate path or macro crate path starts with `self` or `super`, so it names no crate.";
    UNKNOWN_PATCH_TARGET: "JSRS03024", "unknown-patch-target", Error, Active,
        "A type patch names no generated type.";
    INVALID_PATCH_RENAME: "JSRS03025", "invalid-patch-rename", Error, Active,
        "A type patch's new name is not a Rust identifier.";
    PATCH_RENAME_CLASH: "JSRS03026", "patch-rename-clash", Error, Active,
        "A type patch renames a type to a name another type in its module has.";
    MALFORMED_RUST_TYPE_EXTENSION: "JSRS03027", "malformed-rust-type-extension", Error, Active,
        "An `x-rust-type` extension does not have the extension's shape.";
    INVALID_RUST_TYPE_VERSION: "JSRS03028", "invalid-rust-type-version", Error, Active,
        "An `x-rust-type` extension's `version` is not a semver requirement.";
    INVALID_RUST_TYPE_PATH: "JSRS03029", "invalid-rust-type-path", Error, Active,
        "An `x-rust-type` extension's `path` is not a Rust path in its crate.";
    UNKNOWN_RUST_TYPE_CRATE: "JSRS03030", "unknown-rust-type-crate", Error, Active,
        "An `x-rust-type` extension names a crate the settings do not list, and unknown crates are denied.";
    INVALID_RUST_TYPE_PARAMETERS: "JSRS03031", "invalid-rust-type-parameters", Error, Active,
        "An `x-rust-type` extension's `parameters` is not an array.";
    INVALID_RUST_TYPE_PARAMETER: "JSRS03032", "invalid-rust-type-parameter", Error, Active,
        "An `x-rust-type` extension's parameter is neither a schema object nor `true`.";
    EMBED_SERIALIZE_FAILED: "JSRS03033", "embed-serialize-failed", Error, Active,
        "A schema document could not be serialized to embed in self-validating generated code.";

    // 04 validation
    TYPE: "JSRS04001", "type", Error, Active,
        "The instance is not of a type `type` allows.";
    FALSE_SCHEMA: "JSRS04002", "false-schema", Error, Active,
        "The schema `false`, as the root or under a keyword without a code of its own, rejects every instance.";
    UNIQUE_ITEMS: "JSRS04003", "unique-items", Error, Active,
        "The array has two equal items.";
    MIN_ITEMS: "JSRS04004", "min-items", Error, Active,
        "The array has fewer items than `minItems`.";
    MAX_ITEMS: "JSRS04005", "max-items", Error, Active,
        "The array has more items than `maxItems`.";
    REQUIRED: "JSRS04006", "required", Error, Active,
        "The object lacks a property `required` lists.";
    ADDITIONAL_PROPERTIES: "JSRS04007", "additional-properties", Error, Active,
        "The object has a property `additionalProperties` rejects.";
    ENUM: "JSRS04008", "enum", Error, Active,
        "The instance is none of `enum`'s values.";
    CONST: "JSRS04009", "const", Error, Active,
        "The instance is not `const`'s value.";
    MINIMUM: "JSRS04010", "minimum", Error, Active,
        "The number is below `minimum`.";
    MAXIMUM: "JSRS04011", "maximum", Error, Active,
        "The number is above `maximum`.";
    EXCLUSIVE_MINIMUM: "JSRS04012", "exclusive-minimum", Error, Active,
        "The number is not above `exclusiveMinimum`.";
    EXCLUSIVE_MAXIMUM: "JSRS04013", "exclusive-maximum", Error, Active,
        "The number is not below `exclusiveMaximum`.";
    MULTIPLE_OF: "JSRS04014", "multiple-of", Error, Active,
        "The number is not a multiple of `multipleOf`.";
    MIN_LENGTH: "JSRS04015", "min-length", Error, Active,
        "The string is shorter than `minLength`.";
    MAX_LENGTH: "JSRS04016", "max-length", Error, Active,
        "The string is longer than `maxLength`.";
    PATTERN: "JSRS04017", "pattern", Error, Active,
        "The string does not match `pattern`.";
    CUSTOM_KEYWORD: "JSRS04018", "custom-keyword", Error, Active,
        "A custom keyword rejected the instance.";
    CONTENT_ENCODING: "JSRS04019", "content-encoding", Error, Active,
        "The string is not in `contentEncoding`'s encoding.";
    CONTENT_MEDIA_TYPE: "JSRS04020", "content-media-type", Error, Active,
        "The string's content is not of `contentMediaType`'s media type.";
    NOT: "JSRS04021", "not", Error, Active,
        "The instance matches `not`'s schema.";
    MIN_PROPERTIES: "JSRS04022", "min-properties", Error, Active,
        "The object has fewer properties than `minProperties`.";
    MAX_PROPERTIES: "JSRS04023", "max-properties", Error, Active,
        "The object has more properties than `maxProperties`.";
    DEPENDENT_REQUIRED: "JSRS04024", "dependent-required", Error, Active,
        "The object has a property without one `dependentRequired` (or `dependencies`) requires with it.";
    PROPERTY_NAMES: "JSRS04025", "property-names", Error, Active,
        "A property name does not match `propertyNames`.";
    CONTAINS: "JSRS04026", "contains", Error, Active,
        "No item of the array matches `contains`.";
    MIN_CONTAINS: "JSRS04027", "min-contains", Error, Active,
        "Fewer items of the array match `contains` than `minContains`.";
    MAX_CONTAINS: "JSRS04028", "max-contains", Error, Active,
        "More items of the array match `contains` than `maxContains`.";
    UNEVALUATED_PROPERTIES: "JSRS04029", "unevaluated-properties", Error, Active,
        "The object has a property no other keyword evaluated, which `unevaluatedProperties` rejects.";
    ANY_OF: "JSRS04030", "any-of", Error, Active,
        "The instance matches none of `anyOf`'s schemas.";
    ONE_OF: "JSRS04031", "one-of", Error, Active,
        "The instance matches none, or more than one, of `oneOf`'s schemas.";
    INSTANCE_DEPTH_LIMIT: "JSRS04032", "instance-depth-limit", Error, Active,
        "Evaluation went deeper than the depth limit, and stopped.";
    PATTERN_MEMORY_LIMIT: "JSRS04033", "pattern-memory-limit", Error, Active,
        "A regular expression needed more memory than its limit, and evaluation stopped.";
    INVALID_PATTERN: "JSRS04034", "invalid-pattern", Error, Active,
        "A `pattern` or `patternProperties` key is not a valid regular expression.";
    INVALID_CUSTOM_KEYWORD: "JSRS04035", "invalid-custom-keyword", Error, Active,
        "A custom keyword rejected its value in the schema.";
    CUSTOM_KEYWORD_STANDARD_NAME: "JSRS04036", "custom-keyword-standard-name", Error, Active,
        "A custom keyword has the name of a standard keyword.";
    INVALID_ERROR_MESSAGES: "JSRS04037", "invalid-error-messages", Error, Active,
        "An error-message template document is not valid.";
    ITEMS: "JSRS04038", "items", Error, Active,
        "The array has an item `items` rejects (`items: false`, or a `false` tuple entry).";
    PREFIX_ITEMS: "JSRS04039", "prefix-items", Error, Active,
        "The array has an item at a position whose `prefixItems` schema is `false`.";
    ADDITIONAL_ITEMS: "JSRS04040", "additional-items", Error, Active,
        "The array has an item past the tuple, which `additionalItems: false` rejects.";
    UNEVALUATED_ITEMS: "JSRS04041", "unevaluated-items", Error, Active,
        "The array has an item no other keyword evaluated, which `unevaluatedItems` rejects.";
    PROPERTIES: "JSRS04042", "properties", Error, Active,
        "The object has a property whose `properties` schema is `false`.";
    PATTERN_PROPERTIES: "JSRS04043", "pattern-properties", Error, Active,
        "The object has a property matching a `patternProperties` pattern whose schema is `false`.";
    DEPENDENT_SCHEMAS: "JSRS04044", "dependent-schemas", Error, Active,
        "The object has a property whose `dependentSchemas` (or `dependencies`) schema is `false`.";

    // 05 reverse codegen
    DUPLICATE_SCHEMA_ID: "JSRS05001", "duplicate-schema-id", Error, Active,
        "Two generated types have one `$id`.";
    DUPLICATE_SCHEMA_ANCHOR: "JSRS05002", "duplicate-schema-anchor", Error, Active,
        "Two generated types have one anchor in one resource.";
    INVALID_SCHEMA_ID: "JSRS05003", "invalid-schema-id", Error, Active,
        "A type's `$id` is not a valid URI reference.";
    INVALID_GENERATED_SCHEMA: "JSRS05004", "invalid-generated-schema", Error, Active,
        "A schema given to the generator is not valid.";
    UNREPRESENTABLE_KEYWORD: "JSRS05005", "unrepresentable-keyword", Error, Active,
        "A type needs a keyword the target dialect does not have.";
    UNFLATTENABLE_REFERENCE: "JSRS05006", "unflattenable-reference", Error, Active,
        "A flattened field's schema is a reference the generator cannot inline.";
    UNFLATTENABLE_KEYWORD: "JSRS05007", "unflattenable-keyword", Error, Active,
        "A flattened field's schema has a keyword the generator cannot merge into its parent.";
    FLATTEN_KEY_ORDER: "JSRS05008", "flatten-key-order", Error, Active,
        "Flattened fields' keys cannot be written in the order serde reads them.";
    INVALID_DEFINITIONS_PATH: "JSRS05009", "invalid-definitions-path", Error, Active,
        "The definitions path is not a valid JSON Pointer to an object.";
    DEFINITIONS_PATH_OCCUPIED: "JSRS05010", "definitions-path-occupied", Error, Active,
        "The definitions path is taken by a keyword the schema already has.";
    RESOURCE_OUTSIDE_DEFINITIONS: "JSRS05011", "resource-outside-definitions", Error, Active,
        "A resource with its own `$id` cannot go under the definitions path.";
    INVALID_META_SCHEMA_URI: "JSRS05012", "invalid-meta-schema-uri", Error, Active,
        "The `$schema` URI to write is not an absolute URI.";
    DYNAMIC_ANCHOR_CLASH: "JSRS05013", "dynamic-anchor-clash", Error, Active,
        "Two types write one `$dynamicAnchor` in one resource.";
    RECURSIVE_JSON_SCHEMA: "JSRS05014", "recursive-json-schema", Error, Active,
        "A type's schema refers to itself where the generator cannot write a reference.";
    REF_TO_IGNORED_ID: "JSRS05015", "ref-to-ignored-id", Error, Active,
        "A reference points at an `$id` the target dialect ignores beside `$ref`.";
    REF_TO_INERT_ANCHOR: "JSRS05016", "ref-to-inert-anchor", Error, Active,
        "A reference points at an anchor the target dialect does not define.";
    RUST_SYNTAX: "JSRS05017", "rust-syntax", Error, Active,
        "The Rust source is not valid Rust syntax.";
    RUST_ENCODING: "JSRS05018", "rust-encoding", Error, Active,
        "The Rust source is not UTF-8.";
    UNKNOWN_RUST_TYPE: "JSRS05019", "unknown-rust-type", Error, Active,
        "A type is neither in the file nor one the generator knows.";
    MISSING_DERIVE: "JSRS05020", "missing-derive", Error, Active,
        "A type in the file does not derive `ToJsonSchema`.";
    HAND_WRITTEN_IMPL: "JSRS05021", "hand-written-impl", Error, Active,
        "A type implements `ToJsonSchema` by hand, which only compiled Rust can run.";
    SCHEMA_FUNCTION: "JSRS05022", "schema-function", Error, Active,
        "`schema_with` names a Rust function, which only compiled Rust can run.";
    SCHEMA_TRANSFORM: "JSRS05023", "schema-transform", Error, Active,
        "`transform` is Rust code, which only compiled Rust can run.";
    UNEXPANDED_MACRO: "JSRS05024", "unexpanded-macro", Error, Active,
        "A macro would have to be expanded.";
    TRAIT_DEPENDENT_TYPE: "JSRS05025", "trait-dependent-type", Error, Active,
        "A type depends on trait resolution (`T::Item`, `dyn Trait`).";
    CONST_EXPRESSION: "JSRS05026", "const-expression", Error, Active,
        "An array length or const argument is not a literal.";
    GENERIC_ROOT: "JSRS05027", "generic-root", Error, Active,
        "The root type is generic and has no type arguments.";
    RUST_RECURSION_LIMIT: "JSRS05028", "rust-recursion-limit", Error, Active,
        "Text, types or generic instantiation nest too deep to read.";
    INVALID_ATTRIBUTE: "JSRS05029", "invalid-attribute", Error, Active,
        "A `serde` or `json_schema` attribute is not one the derive accepts.";
    INACTIVE_CFG_ATTR: "JSRS05030", "inactive-cfg-attr", Warning, Active,
        "A `cfg_attr`'s condition does not hold with nothing set, so what it holds is not read.";

    // 06 $ref
    RETRIEVAL_DISABLED: "JSRS06001", "retrieval-disabled", Error, Active,
        "A reference names a document that is not loaded, and retrieval is off.";
    DOCUMENT_NOT_FOUND: "JSRS06002", "document-not-found", Error, Active,
        "A referenced document does not exist.";
    UNSUPPORTED_URI_SCHEME: "JSRS06003", "unsupported-uri-scheme", Error, Active,
        "A referenced document's URI scheme is not one the retriever loads.";
    OUTSIDE_FILE_ROOT: "JSRS06004", "outside-file-root", Error, Active,
        "A referenced file is outside the directory the retriever may read.";
    FILE_ROOT_UNREADABLE: "JSRS06005", "file-root-unreadable", Error, Active,
        "The directory the retriever may read could not be resolved.";
    RETRIEVAL_IO_FAILED: "JSRS06006", "retrieval-io-failed", Error, Active,
        "A referenced file could not be read.";
    HTTP_RETRIEVAL_FAILED: "JSRS06007", "http-retrieval-failed", Error, Active,
        "A referenced document could not be fetched over HTTP.";
    RETRIEVED_NOT_JSON: "JSRS06008", "retrieved-not-json", Error, Active,
        "A retrieved document is not JSON.";
    RETRIEVAL_FAILED: "JSRS06009", "retrieval-failed", Error, Active,
        "A custom retriever could not load a referenced document.";
    INVALID_URI: "JSRS06010", "invalid-uri", Error, Active,
        "A `$ref`, `$id` or base URI is not a valid URI reference.";
    DUPLICATE_ID: "JSRS06011", "duplicate-id", Error, Active,
        "Two resources have one `$id`.";
    DUPLICATE_ANCHOR: "JSRS06012", "duplicate-anchor", Error, Active,
        "One resource has two anchors of one name.";
    UNRESOLVABLE_REF: "JSRS06013", "unresolvable-ref", Error, Active,
        "A reference resolves to no schema.";
    REF_TARGET_NOT_SCHEMA: "JSRS06014", "ref-target-not-schema", Error, Active,
        "A reference resolves to a value that is not a schema.";
    REFERENCED_DOCUMENT_INVALID: "JSRS06015", "referenced-document-invalid", Error, Active,
        "A referenced document is not valid JSON or not a valid schema.";
    UNSUPPORTED_VOCABULARY: "JSRS06016", "unsupported-vocabulary", Error, Active,
        "A metaschema requires a vocabulary this library does not know.";
    MIXED_DIALECTS: "JSRS06017", "mixed-dialects", Error, Active,
        "A reference crosses into a resource of another draft, which dereferencing cannot inline.";
    REF_CYCLE: "JSRS06018", "ref-cycle", Error, Active,
        "References lead back to themselves without consuming the instance.";
    SCHEMA_SERIALIZE_FAILED: "JSRS06019", "schema-serialize-failed", Error, Active,
        "A transformed schema could not be serialized.";

    // 07 formats
    FORMAT: "JSRS07001", "format", Error, Active,
        "The string is not in `format`'s format.";
    UNKNOWN_FORMAT: "JSRS07002", "unknown-format", Error, Active,
        "`format` names a format this library does not know, and unknown formats are rejected.";

    // 08 CLI
    USAGE: "JSRS08001", "usage", Error, Active,
        "The command line is not valid: a missing, unknown or conflicting argument.";
    INVALID_OPTION_VALUE: "JSRS08002", "invalid-option-value", Error, Active,
        "An option's value is not one it accepts.";
    WRITE_FAILED: "JSRS08003", "write-failed", Error, Active,
        "Output could not be written to a file or stdout.";
    INVALID_YAML: "JSRS08004", "invalid-yaml", Error, Active,
        "A `.yaml` or `.yml` file is not valid YAML 1.2, or not JSON-compatible.";
    NO_SCHEMA_FILES: "JSRS08005", "no-schema-files", Error, Active,
        "A directory given as input holds no schema files.";
    INPUT_FAILED: "JSRS08006", "input-failed", Error, Active,
        "Inputs could not be read or parsed, so the command has no result.";
    SCHEMA_UNUSABLE: "JSRS08007", "schema-unusable", Error, Active,
        "The schema cannot be used: its references or its compilation failed.";
    PAYLOADS_INVALID: "JSRS08008", "payloads-invalid", Error, Active,
        "One or more payloads do not conform to the schema.";
    LINT_FINDINGS: "JSRS08009", "lint-findings", Error, Active,
        "Lint found likely mistakes in the schemas.";
    GENERATION_FAILED: "JSRS08010", "generation-failed", Error, Active,
        "Code or schema generation failed for one or more inputs.";
    PAYLOAD_WITHOUT_SCHEMA: "JSRS08011", "payload-without-schema", Error, Active,
        "A payload validated without `--schema` has no `$schema` property naming its schema.";
}

#[cfg(test)]
mod tests {
    use super::{ALL, Area, Diagnostic, Lifecycle, find};
    use std::collections::BTreeSet;

    /// The ledger of every code ever assigned, one `CODE name lifecycle` line each, in code
    /// order. A line is only ever appended: a retired diagnostic stays in the registry as removed.
    const LEDGER: &str = include_str!("diagnostics.txt");

    #[test]
    fn registry_matches_the_ledger_of_assigned_codes() {
        let expected: Vec<String> = LEDGER
            .lines()
            .filter(|line: &&str| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_owned)
            .collect();
        let actual: Vec<String> = ALL
            .iter()
            .map(|diagnostic: &&Diagnostic| {
                let lifecycle: &str = match diagnostic.lifecycle {
                    Lifecycle::Active => "active",
                    Lifecycle::Deprecated => "deprecated",
                    Lifecycle::Removed => "removed",
                };
                format!("{} {} {lifecycle}", diagnostic.code, diagnostic.name)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Every `Diagnostic` the library reports is one of the registry's constants: only the
    /// `registry!` table builds one (it is `#[non_exhaustive]`, so no other crate can), and every
    /// `HasDiagnostic` implementation returns a constant.
    #[test]
    fn only_the_registry_builds_a_diagnostic() {
        fn sources(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("src is readable") {
                let path: std::path::PathBuf = entry.expect("a directory entry").path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    found.push(path);
                }
            }
        }
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let expected: Vec<String> = vec!["diagnostics.rs".to_owned()];
        let mut actual: Vec<String> = files
            .iter()
            .filter(|path: &&std::path::PathBuf| {
                // A struct expression: `Diagnostic {` that is not a declaration, an impl or a
                // signature, and
                // not part of a longer name (`SourceDiagnostic {`).
                let literal: &str = concat!("Diagnostic", " {");
                std::fs::read_to_string(path)
                    .expect("a readable source")
                    .lines()
                    .any(|line: &str| {
                        line.match_indices(literal).any(|(at, _): (usize, &str)| {
                            let before: Option<char> = line[..at].chars().next_back();
                            !before.is_some_and(|c: char| c.is_alphanumeric() || c == '_')
                                && !line.contains("struct ")
                                && !line.contains("impl")
                                && !line.contains("fn ")
                        })
                    })
            })
            .map(|path: &std::path::PathBuf| {
                path.file_name()
                    .expect("a file name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[test]
    fn codes_are_well_formed_and_numbered_without_gaps_per_area() {
        let expected: Vec<String> = Vec::new();
        let mut actual: Vec<String> = Vec::new();
        let mut previous: Option<(Area, u32)> = None;
        for diagnostic in ALL {
            let code: &str = diagnostic.code;
            let digits: &str = code.strip_prefix("JSRS").unwrap_or("");
            if digits.len() != 5 || !digits.bytes().all(|b: u8| b.is_ascii_digit()) {
                actual.push(format!("{code}: not JSRS and five digits"));
                continue;
            }
            let number: u32 = digits[2..].parse().expect("three digits");
            let follows: bool = match previous {
                Some((area, last)) if area == diagnostic.area => number == last + 1,
                Some((area, _)) => area < diagnostic.area && number == 1,
                None => number == 1,
            };
            if !follows {
                actual.push(format!("{code}: not the next code"));
            }
            previous = Some((diagnostic.area, number));
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn names_are_unique_kebab_case() {
        let expected: Vec<&str> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let actual: Vec<&str> = ALL
            .iter()
            .map(|diagnostic: &&Diagnostic| diagnostic.name)
            .filter(|name: &&str| {
                let kebab: bool = !name.is_empty()
                    && !name.starts_with('-')
                    && !name.ends_with('-')
                    && !name.contains("--")
                    && name
                        .bytes()
                        .all(|b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
                !kebab || !seen.insert(name)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn find_reads_a_code_in_any_case_or_a_name() {
        let expected: Vec<Option<&str>> = vec![
            Some("JSRS02001"),
            Some("JSRS02001"),
            Some("JSRS04015"),
            None,
        ];
        let actual: Vec<Option<&str>> = ["jsrs02001", "JSRS02001", "min-length", "minLength"]
            .iter()
            .map(|query: &&str| find(query).map(|diagnostic: &Diagnostic| diagnostic.code))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn url_is_the_lowercase_code_and_the_name() {
        let expected: &str = "https://jsonschemars.com/diagnostics/jsrs02001-unknown-keyword";
        let actual: String = super::UNKNOWN_KEYWORD.url();
        assert_eq!(expected, actual);
    }

    #[test]
    fn label_puts_severity_code_and_name_before_the_message() {
        let expected: &str = "warning[JSRS02001] unknown-keyword: /minLenght: a typo";
        let actual: String = super::UNKNOWN_KEYWORD
            .label("/minLenght: a typo")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn registry_serializes_each_entry_to_json() {
        let expected: serde_json::Value = serde_json::json!({
            "code": "JSRS04015",
            "name": "min-length",
            "area": "validation",
            "severity": "error",
            "lifecycle": "active",
            "summary": "The string is shorter than `minLength`.",
        });
        let actual: serde_json::Value =
            serde_json::to_value(super::MIN_LENGTH).expect("serializes");
        assert_eq!(expected, actual);
    }
}
