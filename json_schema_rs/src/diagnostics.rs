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
//! [`Diagnostic::fix`] says what to change, and [`Diagnostic::example`] shows input that reports the
//! diagnostic and the same input fixed, where a test can check one.
//!
//! [`ALL`] serializes to JSON (each entry's `code`, `name`, `area`, `severity`, `lifecycle`,
//! `summary`, `fix` and `example`) for tools that read the registry. Why: DESIGN.md, *Diagnostics*.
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

use serde::ser::SerializeStruct as _;
use serde::{Serialize, Serializer};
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
    /// `09`: the playground's page on jsonschemars.com.
    Playground,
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
            (b'0', b'9') => Area::Playground,
            _ => panic!("a diagnostic code's area is 01 to 09"),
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// Input that reports a diagnostic, and the same input fixed: what its page on jsonschemars.com
/// shows. A test runs every one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Example {
    /// A schema that reports it (lint, parsing, `$ref` resolution or compiling), and the schema
    /// fixed.
    #[non_exhaustive]
    Schema {
        /// The schema that reports it.
        failing: &'static str,
        /// The schema fixed.
        fixed: &'static str,
    },
    /// A schema, an instance it rejects with this diagnostic, and an instance it accepts.
    #[non_exhaustive]
    Instance {
        /// The schema.
        schema: &'static str,
        /// An instance it rejects with this diagnostic.
        failing: &'static str,
        /// An instance it accepts.
        fixed: &'static str,
    },
    /// A schema, and an instance refused before validation because of how its text is written,
    /// with [`reject_duplicate_keys`](crate::InstanceSettings::reject_duplicate_keys) on.
    #[non_exhaustive]
    InstanceText {
        /// The schema.
        schema: &'static str,
        /// The text of an instance that is refused with this diagnostic.
        failing: &'static str,
        /// The text of an instance that is read and that the schema accepts.
        fixed: &'static str,
    },
    /// Rust source a derive, `json_schema_to_rust!` or `rust_to_json_schema` refuses, and the
    /// source fixed.
    #[non_exhaustive]
    Rust {
        /// The source that reports it.
        failing: &'static str,
        /// The source fixed.
        fixed: &'static str,
    },
    /// A `jsonschemars` command line that reports it, and the command line fixed, with the same
    /// files.
    #[non_exhaustive]
    Command {
        /// The files the commands read.
        files: &'static [ExampleFile],
        /// The command line that reports it.
        failing: &'static str,
        /// The command line fixed.
        fixed: &'static str,
    },
    /// A `jsonschemars` command line that reports it because of one file it reads, and that file
    /// fixed.
    #[non_exhaustive]
    File {
        /// The command line.
        command: &'static str,
        /// The files the command reads that stay as they are.
        files: &'static [ExampleFile],
        /// The path of the file that is fixed.
        path: &'static str,
        /// The text of the file that reports it.
        failing: &'static str,
        /// The text of the file fixed.
        fixed: &'static str,
    },
}

/// A file an [`Example`]'s command line reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[non_exhaustive]
pub struct ExampleFile {
    /// Its path, relative to the directory the command runs in.
    pub path: &'static str,
    /// Its text.
    pub text: &'static str,
}

/// What a registry entry says beyond its [`Diagnostic`]. Kept apart, and read only by
/// [`Diagnostic::fix`] and [`Diagnostic::example`], so a program that calls neither (generated
/// code, the CLI, the playground's wasm) does not hold these texts.
struct Help {
    code: &'static str,
    fix: &'static str,
    example: Option<Example>,
}

impl Diagnostic {
    /// Its help, which every entry has.
    fn help(&self) -> &'static Help {
        HELP.iter()
            .find(|help: &&Help| help.code == self.code)
            .expect("only the registry builds a diagnostic, each with its help")
    }

    /// How to fix it, in a sentence or two.
    #[must_use]
    pub fn fix(&self) -> &'static str {
        self.help().fix
    }

    /// Input that reports it, and the same input fixed. `None` where no input alone shows it (it
    /// takes a network failure, a caller's own Rust code or a bug, say).
    #[must_use]
    pub fn example(&self) -> Option<Example> {
        self.help().example
    }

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

/// The entry as JSON: its fields, its `fix` and its `example` (`null` for none).
impl Serialize for Diagnostic {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let help: &Help = self.help();
        let mut entry: S::SerializeStruct = serializer.serialize_struct("Diagnostic", 8)?;
        entry.serialize_field("code", self.code)?;
        entry.serialize_field("name", self.name)?;
        entry.serialize_field("area", &self.area)?;
        entry.serialize_field("severity", &self.severity)?;
        entry.serialize_field("lifecycle", &self.lifecycle)?;
        entry.serialize_field("summary", self.summary)?;
        entry.serialize_field("fix", help.fix)?;
        entry.serialize_field("example", &help.example)?;
        entry.end()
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

/// The words a message uses for the fix [`JsonSchemaSettings::lenient_refs`] would make
/// ([`REF_NEEDS_ENCODING`]). A front end with its own spelling of the setting (a CLI flag, a
/// macro attribute, a playground toggle) replaces them with [`spell_fixes`].
///
/// [`JsonSchemaSettings::lenient_refs`]: crate::JsonSchemaSettings::lenient_refs
pub const LENIENT_REFS_FIX: &str = "set JsonSchemaSettings::lenient_refs";

/// The words a message uses for the fix [`JsonSchemaSettings::lenient_booleans`] would make
/// ([`BOOLEAN_SUBSCHEMA`]); see [`LENIENT_REFS_FIX`].
///
/// [`JsonSchemaSettings::lenient_booleans`]: crate::JsonSchemaSettings::lenient_booleans
pub const LENIENT_BOOLEANS_FIX: &str = "set JsonSchemaSettings::lenient_booleans";

/// `message` with the library's words for the lenient settings' fixes ([`LENIENT_REFS_FIX`],
/// [`LENIENT_BOOLEANS_FIX`]) replaced by a front end's: `"rerun with --jss-lenient-refs"`.
#[must_use]
pub fn spell_fixes(message: &str, lenient_refs: &str, lenient_booleans: &str) -> String {
    if !message.contains("set JsonSchemaSettings::lenient_") {
        return message.to_string();
    }
    message
        .replace(LENIENT_REFS_FIX, lenient_refs)
        .replace(LENIENT_BOOLEANS_FIX, lenient_booleans)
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

/// Declares each entry as a constant, lists them all in [`ALL`], in code order, and their help in
/// [`HELP`]. An entry without a fix does not compile.
macro_rules! registry {
    (@option) => { None };
    (@option $value:expr) => { Some($value) };
    ($($ident:ident: $code:literal, $name:literal, $severity:ident, $lifecycle:ident, $summary:literal
        , fix: $fix:literal $(, example: $example:expr)?;)*) => {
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

        /// Every entry's help.
        static HELP: &[Help] = &[$(Help {
            code: $code,
            fix: $fix,
            example: registry!(@option $($example)?),
        }),*];
    };
}

registry! {
    // 01 parsing
    INVALID_JSON: "JSRS01001", "invalid-json", Error, Active,
        "The text is not valid JSON, gives a key twice in one object, or does not have the shape expected.",
        fix: "Fix the JSON syntax: a trailing comma, a missing quote or bracket, or a comment are the usual causes. Keep one of two equal keys.",
        example: Example::Schema {
            failing: r#"{"type": "string",}"#,
            fixed: r#"{"type": "string"}"#,
        };
    DISALLOWED_UNKNOWN_KEYWORD: "JSRS01002", "disallowed-unknown-keyword", Error, Active,
        "Strict parsing rejects a key the schema's draft does not define.",
        fix: "Correct or remove the key, or parse without strict keyword checking if the schema uses keywords of its own.",
        example: Example::File {
            command: "jsonschemars validate --schema schema.json --payload user.json --jss-disallow-unknown-fields",
            files: &[ExampleFile { path: "user.json", text: r#"{"name": "Ada"}"# }],
            path: "schema.json",
            failing: r#"{"type": "object", "x-owner": "accounts"}"#,
            fixed: r#"{"type": "object"}"#,
        };
    INVALID_KEYWORD_VALUE: "JSRS01003", "invalid-keyword-value", Error, Active,
        "A keyword's value is not of the type or shape its draft allows.",
        fix: "Give the keyword a value of the type its draft defines (a number for `minLength`, an array of strings for `required`). In draft 3, put `\"required\": true` in the property's own schema and a boolean `exclusiveMinimum` beside `minimum`, or accept the later drafts' forms with `--jss-lenient-draft3-keywords` (`JsonSchemaSettings::lenient_draft3_keywords`).",
        example: Example::Schema {
            failing: r#"{"minLength": "3"}"#,
            fixed: r#"{"minLength": 3}"#,
        };
    READ_FAILED: "JSRS01004", "read-failed", Error, Active,
        "A file or stdin could not be read.",
        fix: "Check that the path exists and is readable, or that stdin is open.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: "jsonschemars generate rust users.json -o out",
            fixed: "jsonschemars generate rust user.json -o out",
        };
    UNKNOWN_SCHEMA_URI: "JSRS01005", "unknown-schema-uri", Error, Active,
        "`$schema` names no known draft or metaschema, and unknown ones are rejected.",
        fix: "Set `$schema` to a draft's metaschema URI (such as `https://json-schema.org/draft/2020-12/schema`), register the custom metaschema, or allow unknown `$schema` URIs to fall back to the default draft.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --jss-unknown-schema-uri reject",
            files: &[],
            path: "user.json",
            failing: r#"{"$schema": "https://example.com/my-dialect", "type": "object"}"#,
            fixed: r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object"
}"#,
        };
    UNKNOWN_SCHEMA_URI_FALLBACK: "JSRS01006", "unknown-schema-uri-fallback", Warning, Active,
        "`$schema` names no known draft or metaschema, so the default draft's rules apply.",
        fix: "Set `$schema` to a draft's metaschema URI (such as `https://json-schema.org/draft/2020-12/schema`), or register the custom metaschema it names.",
        example: Example::Schema {
            failing: r#"{"$schema": "https://example.com/my-dialect", "type": "string"}"#,
            fixed: r#"{"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"}"#,
        };
    UNSUPPORTED_DRAFT: "JSRS01007", "unsupported-draft", Warning, Removed,
        "The draft had no rule set of its own, so draft 4's rules applied. Every draft has its own rules.",
        fix: "Nothing: the draft's own rules apply.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: "jsonschemars generate rust user.json -o out --jss-default-spec-version draft-02",
            fixed: "jsonschemars generate rust user.json -o out --jss-default-spec-version draft-04",
        };
    METASCHEMA_VIOLATION: "JSRS01008", "metaschema-violation", Error, Active,
        "The schema does not conform to its draft's metaschema.",
        fix: "Correct the keyword the message names so the schema conforms to its draft's metaschema.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --jss-metaschema-check validate",
            files: &[],
            path: "user.json",
            failing: r#"{"type": "object", "required": ["name", "name"]}"#,
            fixed: r#"{"type": "object", "required": ["name"]}"#,
        };
    SCHEMA_NESTING_LIMIT: "JSRS01009", "schema-nesting-limit", Error, Active,
        "The schema nests deeper than the parser reads.",
        fix: "Flatten the schema: move deeply nested subschemas into `$defs` and refer to them with `$ref`.";
    INVALID_JSON_POINTER: "JSRS01010", "invalid-json-pointer", Error, Active,
        "A JSON Pointer is not well formed (RFC 6901).",
        fix: "Write the pointer as RFC 6901 defines it: empty, or `/` before each segment, with `~` written `~0` and `/` inside a segment written `~1`.";
    UNKNOWN_JSON_TYPE: "JSRS01011", "unknown-json-type", Error, Active,
        "A name is not one of the seven JSON types.",
        fix: "Use one of `null`, `boolean`, `object`, `array`, `number`, `string` and `integer`.";
    OPENAPI_MISSING_VERSION: "JSRS01012", "openapi-missing-version", Error, Active,
        "An OpenAPI document has no `openapi` version.",
        fix: "Add the `openapi` field with the document's version, such as `3.1.0`.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi",
            files: &[],
            path: "api.json",
            failing: r#"{"components": {"schemas": {"Pet": {"type": "object"}}}}"#,
            fixed: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"#,
        };
    OPENAPI_UNSUPPORTED_VERSION: "JSRS01013", "openapi-unsupported-version", Error, Active,
        "The OpenAPI version is not 3.0, 3.1 or 3.2.",
        fix: "Use an OpenAPI 3.0, 3.1 or 3.2 document.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi",
            files: &[],
            path: "api.json",
            failing: r#"{"openapi": "2.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"#,
            fixed: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"#,
        };
    OPENAPI_INVALID_COMPONENTS: "JSRS01014", "openapi-invalid-components", Error, Active,
        "An OpenAPI document's `components` or `components/schemas` is not an object.",
        fix: "Make `components` and `components/schemas` objects.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi",
            files: &[],
            path: "api.json",
            failing: r#"{"openapi": "3.1.0", "components": {"schemas": [{"type": "object"}]}}"#,
            fixed: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"#,
        };
    OPENAPI_UNKNOWN_SCHEMA: "JSRS01015", "openapi-unknown-schema", Error, Active,
        "The OpenAPI schema asked for is not in `components/schemas`.",
        fix: "Name a schema the document defines under `components/schemas`.",
        example: Example::Command {
            files: &[ExampleFile { path: "api.json", text: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"# }],
            failing: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-schema Dog",
            fixed: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-schema Pet",
        };
    OPENAPI_UNSUPPORTED_REFERENCE: "JSRS01016", "openapi-unsupported-reference", Error, Active,
        "A reference in an OpenAPI document points at a component that is not under `components/schemas`.",
        fix: "Move the schema under `components/schemas` and reference it there, as `#/components/schemas/<Name>`.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi",
            files: &[],
            path: "api.json",
            failing: r##"{
  "openapi": "3.0.3",
  "components": {
    "schemas": {"Pet": {"$ref": "#/components/responses/Pet"}},
    "responses": {"Pet": {"description": "A pet"}}
  }
}"##,
            fixed: r##"{
  "openapi": "3.0.3",
  "components": {
    "schemas": {
      "Pet": {"$ref": "#/components/schemas/Animal"},
      "Animal": {"type": "object"}
    }
  }
}"##,
        };
    OPENAPI_SCHEMA_WITHOUT_OPENAPI: "JSRS01017", "openapi-schema-without-openapi", Error, Active,
        "An OpenAPI schema name is set while the input is read as JSON Schema.",
        fix: "Read the input as OpenAPI, or drop the schema name.",
        example: Example::Command {
            files: &[ExampleFile { path: "api.json", text: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"# }],
            failing: "jsonschemars generate rust api.json -o out --jss-input-format json-schema --jss-openapi-schema Pet",
            fixed: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-schema Pet",
        };
    OPENAPI_INVALID_DOCUMENT_URI: "JSRS01018", "openapi-invalid-document-uri", Error, Active,
        "The OpenAPI document URI is not an absolute URI.",
        fix: "Give an absolute URI, with a scheme (such as `file:///api.yaml` or `https://example.com/api.yaml`).";
    OPENAPI_NULLABLE_REF_WITHOUT_OPENAPI: "JSRS01019", "openapi-nullable-ref-without-openapi", Error, Active,
        "Nullable references are allowed while the input is read as JSON Schema.",
        fix: "Read the input as OpenAPI, or turn nullable references off.",
        example: Example::Command {
            files: &[ExampleFile { path: "api.json", text: r#"{"openapi": "3.0.3", "components": {"schemas": {"Pet": {"type": "object"}}}}"# }],
            failing: "jsonschemars generate rust api.json -o out --jss-input-format json-schema --jss-openapi-nullable-ref allows-null",
            fixed: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-nullable-ref allows-null",
        };
    OPENAPI_NULLABLE_REF_OUTSIDE_3_0: "JSRS01020", "openapi-nullable-ref-outside-3-0", Error, Active,
        "Nullable references are allowed for an OpenAPI 3.1 or 3.2 document, which has no `nullable`.",
        fix: "Turn nullable references off: in OpenAPI 3.1 and 3.2, write a nullable reference as `anyOf` with `{\"type\": \"null\"}`.",
        example: Example::Command {
            files: &[ExampleFile { path: "api.json", text: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"# }],
            failing: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-nullable-ref allows-null",
            fixed: "jsonschemars generate rust api.json -o out --jss-input-format openapi",
        };
    OPENAPI_OPERATION_SCHEMAS_WITHOUT_OPENAPI: "JSRS01021", "openapi-operation-schemas-without-openapi", Error, Active,
        "Operation schemas are included while the input is read as JSON Schema.",
        fix: "Read the input as OpenAPI, or leave operation schemas out.",
        example: Example::Command {
            files: &[ExampleFile { path: "api.json", text: r#"{"openapi": "3.1.0", "components": {"schemas": {"Pet": {"type": "object"}}}}"# }],
            failing: "jsonschemars generate rust api.json -o out --jss-input-format json-schema --jss-openapi-operation-schemas included",
            fixed: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-operation-schemas included",
        };
    OPENAPI_INVALID_PATHS: "JSRS01022", "openapi-invalid-paths", Error, Active,
        "An OpenAPI document's operation schemas are read and its `paths` is not an object.",
        fix: "Make `paths` an object, or leave operation schemas out.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-operation-schemas included",
            files: &[],
            path: "api.json",
            failing: r#"{"openapi": "3.1.0", "paths": ["/pets"]}"#,
            fixed: r#"{"openapi": "3.1.0", "paths": {"/pets": {}}}"#,
        };
    OPENAPI_INVALID_WEBHOOKS: "JSRS01023", "openapi-invalid-webhooks", Error, Active,
        "An OpenAPI document's operation schemas are read and its `webhooks` is not an object.",
        fix: "Make `webhooks` an object, or leave operation schemas out.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-operation-schemas included",
            files: &[],
            path: "api.json",
            failing: r#"{"openapi": "3.1.0", "webhooks": ["newPet"]}"#,
            fixed: r#"{"openapi": "3.1.0", "webhooks": {"newPet": {}}}"#,
        };
    OPENAPI_UNRESOLVED_REFERENCE: "JSRS01024", "openapi-unresolved-reference", Error, Active,
        "An OpenAPI `$ref` to a parameter, response, request body or path item resolves to nothing.",
        fix: "Point the `$ref` at a component the document defines, or define it.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-operation-schemas included",
            files: &[],
            path: "api.json",
            failing: r##"{
  "openapi": "3.1.0",
  "paths": {
    "/pets": {"parameters": [{"$ref": "#/components/parameters/Limit"}]}
  }
}"##,
            fixed: r##"{
  "openapi": "3.1.0",
  "paths": {
    "/pets": {"parameters": [{"$ref": "#/components/parameters/Limit"}]}
  },
  "components": {
    "parameters": {
      "Limit": {
        "name": "limit",
        "in": "query",
        "schema": {"type": "integer"}
      }
    }
  }
}"##,
        };
    OPENAPI_REFERENCE_CYCLE: "JSRS01025", "openapi-reference-cycle", Error, Active,
        "OpenAPI `$ref`s to parameters, responses, request bodies or path items form a cycle.",
        fix: "Break the cycle: at least one of the referenced objects must be written out rather than referenced.",
        example: Example::File {
            command: "jsonschemars generate rust api.json -o out --jss-input-format openapi --jss-openapi-operation-schemas included",
            files: &[],
            path: "api.json",
            failing: r##"{
  "openapi": "3.1.0",
  "paths": {
    "/pets": {"parameters": [{"$ref": "#/components/parameters/Limit"}]}
  },
  "components": {
    "parameters": {"Limit": {"$ref": "#/components/parameters/Limit"}}
  }
}"##,
            fixed: r##"{
  "openapi": "3.1.0",
  "paths": {
    "/pets": {"parameters": [{"$ref": "#/components/parameters/Limit"}]}
  },
  "components": {
    "parameters": {
      "Limit": {
        "name": "limit",
        "in": "query",
        "schema": {"type": "integer"}
      }
    }
  }
}"##,
        };
    BOOLEAN_SUBSCHEMA: "JSRS01026", "boolean-subschema", Error, Active,
        "A draft 4 schema holds a boolean subschema, which came in draft 6.",
        fix: "Write `true` as `{}` and `false` as `{\"not\": {}}`, or turn on lenient booleans (`--jss-lenient-booleans`, `JsonSchemaSettings::lenient_booleans`, the macro's `lenient_booleans = true`) to read them that way.",
        example: Example::Schema {
            failing: r#"{"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"name": true}}"#,
            fixed: r#"{"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"name": {}}}"#,
        };

    // 02 lint
    UNKNOWN_KEYWORD: "JSRS02001", "unknown-keyword", Warning, Active,
        "A key no draft defines, one or two edits from a keyword: likely a typo.",
        fix: "Correct the keyword's spelling. If the key is an annotation of your own, give it a name that is not one or two edits from a keyword.",
        example: Example::Schema {
            failing: r#"{"type": "string", "minLenght": 3}"#,
            fixed: r#"{"type": "string", "minLength": 3}"#,
        };
    OTHER_DRAFT_KEYWORD: "JSRS02002", "other-draft-keyword", Warning, Active,
        "A keyword another draft defines, which the schema's draft ignores.",
        fix: "Use the keyword the schema's draft defines for it, or set `$schema` to the draft the keyword belongs to.",
        example: Example::Schema {
            failing: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "dependentRequired": {"card": ["billing"]}}"#,
            fixed: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"card": ["billing"]}}"#,
        };
    INAPPLICABLE_KEYWORD: "JSRS02003", "inapplicable-keyword", Warning, Active,
        "A keyword that constrains a type that `type` excludes, so it never applies.",
        fix: "Remove the keyword, or add the type it constrains to `type`.",
        example: Example::Schema {
            failing: r#"{"type": "string", "minimum": 1}"#,
            fixed: r#"{"type": "string", "minLength": 1}"#,
        };
    REQUIRED_UNDECLARED: "JSRS02004", "required-undeclared", Error, Active,
        "A `required` property that `additionalProperties: false` forbids: no object is valid.",
        fix: "Declare the property in `properties`, or remove it from `required`.",
        example: Example::Schema {
            failing: r#"{"properties": {"name": {"type": "string"}}, "required": ["nmae"], "additionalProperties": false}"#,
            fixed: r#"{"properties": {"name": {"type": "string"}}, "required": ["name"], "additionalProperties": false}"#,
        };
    UNREACHABLE_DEFINITION: "JSRS02005", "unreachable-definition", Warning, Active,
        "A `$defs` or `definitions` entry that no `$ref` the schema uses reaches.",
        fix: "Refer to the definition with `$ref`, or remove it.",
        example: Example::Schema {
            failing: r##"{"$ref": "#/$defs/name", "$defs": {"name": {"type": "string"}, "unused": {"type": "integer"}}}"##,
            fixed: r##"{"$ref": "#/$defs/name", "$defs": {"name": {"type": "string"}}}"##,
        };
    ITEMS_ARRAY: "JSRS02006", "items-array", Error, Active,
        "An array `items` in a draft where `items` is one schema (2020-12 writes a tuple as `prefixItems`).",
        fix: "Write the tuple as `prefixItems`, or set `$schema` to a draft before 2020-12, where `items` takes an array.",
        example: Example::Schema {
            failing: r#"{"items": [{"type": "string"}, {"type": "integer"}]}"#,
            fixed: r#"{"prefixItems": [{"type": "string"}, {"type": "integer"}]}"#,
        };
    ENUM_WITH_CONST: "JSRS02007", "enum-with-const", Warning, Active,
        "`enum` beside `const`: `const` alone decides.",
        fix: "Keep one: `const` for a single value, `enum` for several.",
        example: Example::Schema {
            failing: r#"{"enum": ["a", "b"], "const": "a"}"#,
            fixed: r#"{"const": "a"}"#,
        };
    EMPTY_COMBINATOR: "JSRS02008", "empty-combinator", Error, Active,
        "An empty `allOf`, `anyOf` or `oneOf`, which no draft allows.",
        fix: "Give the keyword at least one schema, or remove it.",
        example: Example::Schema {
            failing: r#"{"type": "string", "anyOf": []}"#,
            fixed: r#"{"type": "string"}"#,
        };
    IGNORED_REF_SIBLING: "JSRS02009", "ignored-ref-sibling", Warning, Active,
        "A keyword beside a `$ref` in drafts 0 to 7, which ignore everything beside a `$ref`, or a `nullable: true` beside one in OpenAPI 3.0 when the schema it names rejects `null`.",
        fix: "Put the `$ref` in an `allOf` to apply both, or remove the keyword. From draft 2019-09 on, the keywords beside a `$ref` apply. For `nullable`, write `{\"anyOf\": [{\"$ref\": ...}, {\"enum\": [null]}]}`, or set `openapi_nullable_ref` to `AllowsNull`.",
        example: Example::Schema {
            failing: r##"{"$schema": "http://json-schema.org/draft-07/schema#", "properties": {"name": {"$ref": "#/definitions/text", "minLength": 1}}, "definitions": {"text": {"type": "string"}}}"##,
            fixed: r##"{"$schema": "http://json-schema.org/draft-07/schema#", "properties": {"name": {"allOf": [{"$ref": "#/definitions/text"}], "minLength": 1}}, "definitions": {"text": {"type": "string"}}}"##,
        };
    DEPENDENT_REQUIRED_UNDECLARED: "JSRS02010", "dependent-required-undeclared", Warning, Active,
        "`dependentRequired` (or an array in `dependencies`) names a property that `additionalProperties: false` forbids.",
        fix: "Declare the property in `properties`, or remove it from `dependentRequired`.",
        example: Example::Schema {
            failing: r#"{"properties": {"card": {"type": "string"}}, "dependentRequired": {"card": ["billing"]}, "additionalProperties": false}"#,
            fixed: r#"{"properties": {"card": {"type": "string"}, "billing": {"type": "string"}}, "dependentRequired": {"card": ["billing"]}, "additionalProperties": false}"#,
        };
    REQUIRED_UNEVALUATED: "JSRS02011", "required-unevaluated", Error, Active,
        "A `required` property that `unevaluatedProperties: false` forbids, as nothing evaluates it: no object is valid.",
        fix: "Declare the property in `properties`, there or in a schema applied with `allOf` or `$ref`, or remove it from `required`.",
        example: Example::Schema {
            failing: r##"{"$ref": "#/$defs/named", "required": ["name", "age"], "unevaluatedProperties": false, "$defs": {"named": {"properties": {"name": {"type": "string"}}}}}"##,
            fixed: r##"{"$ref": "#/$defs/named", "properties": {"age": {"type": "integer"}}, "required": ["name", "age"], "unevaluatedProperties": false, "$defs": {"named": {"properties": {"name": {"type": "string"}}}}}"##,
        };
    INAPPLICABLE_FORMAT: "JSRS02012", "inapplicable-format", Warning, Active,
        "A `format` that describes a type that `type` excludes, so it never applies.",
        fix: "Use the type the format describes (`email` strings, `int32` numbers), or remove the `format`.",
        example: Example::Schema {
            failing: r#"{"type": "integer", "format": "email"}"#,
            fixed: r#"{"type": "string", "format": "email"}"#,
        };

    // 03 codegen
    CODEGEN_WRITE_FAILED: "JSRS03001", "codegen-write-failed", Error, Active,
        "Generated code could not be written.",
        fix: "Check that the output path is a directory, not a file, and that it is writable.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: "jsonschemars generate rust user.json -o user.json",
            fixed: "jsonschemars generate rust user.json -o out",
        };
    UNSUPPORTED_SUBSCHEMA: "JSRS03002", "unsupported-subschema", Error, Active,
        "A subschema that is read only for code generation, such as a type parameter of `x-rust-type`, is not a valid schema.",
        fix: "Correct the keyword value the message names, inside the keyword it names (such as the `parameters` of `x-rust-type`).",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-crate ids@1.2.0",
            files: &[],
            path: "user.json",
            failing: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {
        "crate": "ids",
        "version": "1",
        "path": "ids::Id",
        "parameters": [{"type": "text"}]
      }
    }
  }
}"#,
            fixed: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {
        "crate": "ids",
        "version": "1",
        "path": "ids::Id",
        "parameters": [{"type": "string"}]
      }
    }
  }
}"#,
        };
    INVALID_CONVERSION_TYPE: "JSRS03003", "invalid-conversion-type", Error, Active,
        "A type conversion's Rust type is not a Rust type.",
        fix: "Give a Rust type path, such as `chrono::NaiveDate`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: r#"jsonschemars generate rust user.json -o out --cgs-convert 'my types::Name={"type": "string"}'"#,
            fixed: r#"jsonschemars generate rust user.json -o out --cgs-convert 'my_types::Name={"type": "string"}'"#,
        };
    INEXACT_NUMBER: "JSRS03004", "inexact-number", Error, Active,
        "A number in `enum` or `const` has no exact Rust literal, under the `arbitrary-precision` feature.",
        fix: "Write a number that an `i64`, a `u64` or a finite `f64` holds exactly, or build without the `arbitrary-precision` feature, which rounds such a number to the nearest `f64`.";
    UNION_MISMATCH: "JSRS03005", "union-mismatch", Error, Active,
        "A value matched no variant (`anyOf`), or not exactly one (`oneOf`), of a generated enum.",
        fix: "Give a value that matches one of the `anyOf` schemas, or exactly one of the `oneOf` schemas. If two `oneOf` schemas both match, make them exclude each other in the schema and generate the code again.";
    NON_FINITE_NUMBER: "JSRS03006", "non-finite-number", Error, Active,
        "A generated type holds NaN or an infinity, which JSON cannot write.",
        fix: "Set the field to a finite number before you serialize the value: JSON has no NaN and no infinity.";
    NEWTYPE_PARSE_FAILED: "JSRS03007", "newtype-parse-failed", Error, Active,
        "A generated newtype's string did not parse into its inner type.",
        fix: "Give a string its inner type can parse, as the schema's `format` describes: a date for `date`, a UUID for `uuid`.";
    BUILDER_MISSING_FIELD: "JSRS03008", "builder-missing-field", Error, Active,
        "A generated builder's required field was not set.",
        fix: "Call the builder's method for the field the message names before you convert the builder. For a field you may leave out, take it out of the schema's `required` and generate the code again.";
    BUILDER_CONVERSION_FAILED: "JSRS03009", "builder-conversion-failed", Error, Active,
        "A value given to a generated builder did not convert into the field's type.",
        fix: "Give the builder method a value the field's type accepts: the message has the conversion's own error, such as a string shorter than `minLength`.";
    UNKNOWN_ENUM_VALUE: "JSRS03010", "unknown-enum-value", Error, Active,
        "Text is not one of a generated string enum's values.",
        fix: "Use one of the schema's `enum` values, spelled exactly the same, or add the new value to the schema and generate the code again.";
    BOOLEAN_CONVERSION_SCHEMA: "JSRS03011", "boolean-conversion-schema", Error, Active,
        "A type conversion's schema is `true` or `false`, which has no keywords to match.",
        fix: "Give the conversion a schema with the keywords to match, such as `{\"type\": \"string\", \"format\": \"date\"}`. To change one generated type whatever its schema is, use a type replacement (`replace`, `--cgs-replace`).",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: "jsonschemars generate rust user.json -o out --cgs-convert 'my_types::Name=true'",
            fixed: r#"jsonschemars generate rust user.json -o out --cgs-convert 'my_types::Name={"type": "string"}'"#,
        };
    INVALID_CONVERSION_SCHEMA: "JSRS03012", "invalid-conversion-schema", Error, Active,
        "A type conversion's schema does not parse.",
        fix: "Correct the keyword the message names: the text after `=` in `--cgs-convert <TYPE=SCHEMA>`, or the schema given to `convert`, must be a valid JSON Schema object.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: r#"jsonschemars generate rust user.json -o out --cgs-convert 'my_types::Name={"type": "text"}'"#,
            fixed: r#"jsonschemars generate rust user.json -o out --cgs-convert 'my_types::Name={"type": "string"}'"#,
        };
    INVALID_REPLACEMENT_TYPE: "JSRS03013", "invalid-replacement-type", Error, Active,
        "A type replacement's Rust type is not a Rust type.",
        fix: "Give a Rust type path, such as `crate::model::Id`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-replace 'Address=my types::Address'",
            fixed: "jsonschemars generate rust user.json -o out --cgs-replace Address=my_types::Address",
        };
    UNKNOWN_REPLACEMENT_TARGET: "JSRS03014", "unknown-replacement-target", Error, Active,
        "A type replacement names no generated type.",
        fix: "Name a type the generator writes for this schema.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-replace Adress=my_types::Address",
            fixed: "jsonschemars generate rust user.json -o out --cgs-replace Address=my_types::Address",
        };
    ROOT_TYPE_REPLACEMENT: "JSRS03015", "root-type-replacement", Error, Active,
        "A type replacement names a schema's root type, which cannot be replaced.",
        fix: "Replace a type inside the schema instead, or do not generate this schema.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-replace User=my_types::User",
            fixed: "jsonschemars generate rust user.json -o out --cgs-replace Address=my_types::Address",
        };
    INVALID_DERIVE: "JSRS03016", "invalid-derive", Error, Active,
        "An extra derive is not a Rust path.",
        fix: "Give a Rust path, such as `Hash` or `schemars::JsonSchema`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-derive 'Partial Ord'",
            fixed: "jsonschemars generate rust user.json -o out --cgs-derive PartialOrd",
        };
    INVALID_EXTRA_ATTRIBUTE: "JSRS03017", "invalid-extra-attribute", Error, Active,
        "An extra attribute is not the text inside `#[...]`.",
        fix: "Give what goes inside `#[...]`, such as `non_exhaustive`, without the `#[` and `]`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-attr '#[must_use]'",
            fixed: "jsonschemars generate rust user.json -o out --cgs-attr must_use",
        };
    REFUSED_SERDE_ARGUMENT: "JSRS03018", "refused-serde-argument", Error, Active,
        "An extra attribute gives a serde container argument generated types refuse.",
        fix: "Only `deny_unknown_fields` and `rename` are taken, because the others change which JSON the type reads. Remove the argument, or put it on a wrapper type of your own.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-attr 'serde(default)'",
            fixed: "jsonschemars generate rust user.json -o out --cgs-attr 'serde(deny_unknown_fields)'",
        };
    INVALID_ROOT_NAME: "JSRS03019", "invalid-root-name", Error, Active,
        "The root type's name is not a Rust identifier.",
        fix: "Give a Rust identifier, such as `Config`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-root-name user-account",
            fixed: "jsonschemars generate rust user.json -o out --cgs-root-name UserAccount",
        };
    RESERVED_ROOT_NAME: "JSRS03020", "reserved-root-name", Error, Active,
        "The root type's name is a type the generated code uses.",
        fix: "Pick another name for the root type.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-root-name String",
            fixed: "jsonschemars generate rust user.json -o out --cgs-root-name UserAccount",
        };
    INVALID_SHARED_PATH: "JSRS03021", "invalid-shared-path", Error, Active,
        "The shared module's path is not a Rust path.",
        fix: "Give a Rust path, such as `crate::shared`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-shared-path crate::my-types",
            fixed: "jsonschemars generate rust user.json -o out --cgs-shared-path crate::my_types",
        };
    INVALID_CRATE_PATH: "JSRS03022", "invalid-crate-path", Error, Active,
        "The crate path or macro crate path is not a Rust path.",
        fix: "Give a Rust path, such as `::json_schema_rs`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-crate-path my-sdk",
            fixed: "jsonschemars generate rust user.json -o out --cgs-crate-path my_sdk",
        };
    CRATE_PATH_NOT_A_CRATE: "JSRS03023", "crate-path-not-a-crate", Error, Active,
        "The crate path or macro crate path starts with `self` or `super`, so it names no crate.",
        fix: "Start the path with a crate name or `crate`, such as `::json_schema_rs`.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            failing: "jsonschemars generate rust user.json -o out --cgs-crate-path super::my_sdk",
            fixed: "jsonschemars generate rust user.json -o out --cgs-crate-path crate::my_sdk",
        };
    UNKNOWN_PATCH_TARGET: "JSRS03024", "unknown-patch-target", Error, Active,
        "A type patch names no generated type.",
        fix: "Name a type the generator writes for this schema.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-patch patch.json",
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            path: "patch.json",
            failing: r#"{"Adress": {"rename": "HomeAddress"}}"#,
            fixed: r#"{"Address": {"rename": "HomeAddress"}}"#,
        };
    INVALID_PATCH_RENAME: "JSRS03025", "invalid-patch-rename", Error, Active,
        "A type patch's new name is not a Rust identifier.",
        fix: "Give a Rust identifier.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-patch patch.json",
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            path: "patch.json",
            failing: r#"{"Address": {"rename": "home-address"}}"#,
            fixed: r#"{"Address": {"rename": "HomeAddress"}}"#,
        };
    PATCH_RENAME_CLASH: "JSRS03026", "patch-rename-clash", Error, Active,
        "A type patch renames a type to a name another type in its module has.",
        fix: "Pick a name no other type in that module has.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-patch patch.json",
            files: &[ExampleFile { path: "user.json", text: r##"{
  "title": "User",
  "type": "object",
  "properties": {"home": {"$ref": "#/$defs/Address"}},
  "$defs": {
    "Address": {
      "type": "object",
      "properties": {"city": {"type": "string"}}
    }
  }
}"## }],
            path: "patch.json",
            failing: r#"{"Address": {"rename": "User"}}"#,
            fixed: r#"{"Address": {"rename": "HomeAddress"}}"#,
        };
    MALFORMED_RUST_TYPE_EXTENSION: "JSRS03027", "malformed-rust-type-extension", Error, Active,
        "An `x-rust-type` extension does not have the extension's shape.",
        fix: "Make `x-rust-type` an object with the strings `crate`, `version` and `path`, and `parameters` only if the type is generic.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-crate ids@1.2.0",
            files: &[],
            path: "user.json",
            failing: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "path": "ids::Id"}
    }
  }
}"#,
            fixed: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "version": "1", "path": "ids::Id"}
    }
  }
}"#,
        };
    INVALID_RUST_TYPE_VERSION: "JSRS03028", "invalid-rust-type-version", Error, Active,
        "An `x-rust-type` extension's `version` is not a semver requirement.",
        fix: "Give a semver requirement, such as `1.2`.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-crate ids@1.2.0",
            files: &[],
            path: "user.json",
            failing: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "version": "one", "path": "ids::Id"}
    }
  }
}"#,
            fixed: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "version": "1", "path": "ids::Id"}
    }
  }
}"#,
        };
    INVALID_RUST_TYPE_PATH: "JSRS03029", "invalid-rust-type-path", Error, Active,
        "An `x-rust-type` extension's `path` is not a Rust path in its crate.",
        fix: "Write the full path, starting with the crate's name with `_` for `-`: `my_crate::Id` for the crate `my-crate`.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-crate ids@1.2.0",
            files: &[],
            path: "user.json",
            failing: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "version": "1", "path": "Id"}
    }
  }
}"#,
            fixed: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "version": "1", "path": "ids::Id"}
    }
  }
}"#,
        };
    UNKNOWN_RUST_TYPE_CRATE: "JSRS03030", "unknown-rust-type-crate", Error, Active,
        "An `x-rust-type` extension names a crate the settings do not list, and unknown crates are denied.",
        fix: "List the crate in the settings, or allow unknown crates.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {"crate": "ids", "version": "1", "path": "ids::Id"}
    }
  }
}"# }],
            failing: "jsonschemars generate rust user.json -o out --cgs-unknown-crates deny",
            fixed: "jsonschemars generate rust user.json -o out --cgs-unknown-crates deny --cgs-crate ids@1.2.0",
        };
    INVALID_RUST_TYPE_PARAMETERS: "JSRS03031", "invalid-rust-type-parameters", Error, Active,
        "An `x-rust-type` extension's `parameters` is not an array.",
        fix: "Make `parameters` an array of schemas.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-crate ids@1.2.0",
            files: &[],
            path: "user.json",
            failing: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {
        "crate": "ids",
        "version": "1",
        "path": "ids::Id",
        "parameters": {"type": "string"}
      }
    }
  }
}"#,
            fixed: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {
        "crate": "ids",
        "version": "1",
        "path": "ids::Id",
        "parameters": [{"type": "string"}]
      }
    }
  }
}"#,
        };
    INVALID_RUST_TYPE_PARAMETER: "JSRS03032", "invalid-rust-type-parameter", Error, Active,
        "An `x-rust-type` extension's parameter is neither a schema object nor `true`.",
        fix: "Make each entry of `parameters` a schema object, such as `{\"type\": \"string\"}`, or `true` for any value.",
        example: Example::File {
            command: "jsonschemars generate rust user.json -o out --cgs-crate ids@1.2.0",
            files: &[],
            path: "user.json",
            failing: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {
        "crate": "ids",
        "version": "1",
        "path": "ids::Id",
        "parameters": ["string"]
      }
    }
  }
}"#,
            fixed: r#"{
  "properties": {
    "id": {
      "type": "string",
      "x-rust-type": {
        "crate": "ids",
        "version": "1",
        "path": "ids::Id",
        "parameters": [{"type": "string"}]
      }
    }
  }
}"#,
        };
    EMBED_SERIALIZE_FAILED: "JSRS03033", "embed-serialize-failed", Error, Active,
        "A schema document could not be serialized to embed in self-validating generated code.",
        fix: "This is a bug in json-schema-rs, not in your schema: report it at https://github.com/goddtriffin/json-schema-rs/issues with the schema. Until it is fixed, turn self-validating code off (`--cgs-self-validating false`).";
    UNSUPPORTED_SERDE_ATTRIBUTE: "JSRS03034", "unsupported-serde-attribute", Error, Active,
        "This library's `Deserialize` derive does not read this serde attribute.",
        fix: "Remove the attribute, or derive `serde::Deserialize` instead.",
        example: Example::Rust {
            failing: r#"#[derive(Deserialize)]
struct User {
    #[serde(alias = "nick")]
    name: String,
}"#,
            fixed: r#"#[derive(Deserialize)]
struct User {
    #[serde(rename = "nick")]
    name: String,
}"#,
        };
    INVALID_FLATTEN: "JSRS03035", "invalid-flatten", Error, Active,
        "`flatten` is on a second field, or beside an attribute it excludes, under this library's `Deserialize` derive.",
        fix: "Keep one `flatten` field, with no `rename` or `default`, in a type without `deny_unknown_fields`.",
        example: Example::Rust {
            failing: "#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct User {
    name: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}",
            fixed: "#[derive(Deserialize)]
struct User {
    name: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}",
        };
    DUPLICATE_SERDE_NAME: "JSRS03036", "duplicate-serde-name", Error, Active,
        "Two fields or two variants have the same name in JSON.",
        fix: "Rename one of them with `#[serde(rename = \"...\")]`.",
        example: Example::Rust {
            failing: r#"#[derive(Deserialize)]
struct User {
    name: String,
    #[serde(rename = "name")]
    nick: String,
}"#,
            fixed: r#"#[derive(Deserialize)]
struct User {
    name: String,
    #[serde(rename = "nick")]
    nick: String,
}"#,
        };
    UNDESERIALIZABLE_TYPE: "JSRS03037", "undeserializable-type", Error, Active,
        "This library's `Deserialize` derive cannot read this kind of type.",
        fix: "Derive `serde::Deserialize` instead: this derive reads structs with named fields and enums of unit variants, neither generic.",
        example: Example::Rust {
            failing: "#[derive(Deserialize)]
enum Contact {
    Email(String),
    Phone(String),
}",
            fixed: "#[derive(serde::Deserialize)]
enum Contact {
    Email(String),
    Phone(String),
}",
        };
    INVALID_MACRO_INPUT: "JSRS03038", "invalid-macro-input", Error, Active,
        "The arguments of `json_schema_to_rust!` do not parse.",
        fix: "Give one or more string literals (paths or inline JSON), then any settings as `name = value`, separated by commas.",
        example: Example::Rust {
            failing: r##"json_schema_to_rust!(
    builders = true,
    r#"{"title": "User", "type": "object"}"#,
);"##,
            fixed: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builders = true,
);"##,
        };
    UNKNOWN_MACRO_SETTING: "JSRS03039", "unknown-macro-setting", Error, Active,
        "`json_schema_to_rust!` has no setting, or `patch` no field, of this name.",
        fix: "Use one of the names the message lists.",
        example: Example::Rust {
            failing: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builder = true,
);"##,
            fixed: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builders = true,
);"##,
        };
    DUPLICATE_MACRO_SETTING: "JSRS03040", "duplicate-macro-setting", Error, Active,
        "A setting of `json_schema_to_rust!`, or a name inside one, is given more than once.",
        fix: "Keep one of them.",
        example: Example::Rust {
            failing: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builders = true,
    builders = false,
);"##,
            fixed: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builders = true,
);"##,
        };
    INVALID_MACRO_SETTING: "JSRS03041", "invalid-macro-setting", Error, Active,
        "A setting of `json_schema_to_rust!` has a value it does not take.",
        fix: "Give a value of the kind the message names.",
        example: Example::Rust {
            failing: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builders = "yes",
);"##,
            fixed: r##"json_schema_to_rust!(
    r#"{"title": "User", "type": "object"}"#,
    builders = true,
);"##,
        };
    MISSING_MACRO_FEATURE: "JSRS03042", "missing-macro-feature", Error, Active,
        "A setting of `json_schema_to_rust!` needs a feature `json-schema-rs-macro` is built without.",
        fix: "Turn on the feature the message names for `json-schema-rs-macro` in `Cargo.toml`.";
    MISSING_MANIFEST_DIR: "JSRS03043", "missing-manifest-dir", Error, Active,
        "`json_schema_to_rust!` ran without `CARGO_MANIFEST_DIR`, which its paths are relative to.",
        fix: "Build with Cargo, or set `CARGO_MANIFEST_DIR` to the crate's directory.";
    UNPARSABLE_GENERATED_CODE: "JSRS03044", "unparsable-generated-code", Error, Active,
        "The code `json_schema_to_rust!` generated is not valid Rust: a bug in json-schema-rs.",
        fix: "Report it at https://github.com/goddtriffin/json-schema-rs/issues with the schema.";
    CHANGE_WITHOUT_VALIDATION: "JSRS03045", "change-without-validation", Error, Active,
        "A setting that changes a value before validating it is on, but the types do not validate.",
        fix: "Turn on `self_validating`, or turn the setting off.",
        example: Example::Command {
            files: &[ExampleFile { path: "page.json", text: r#"{"title": "Page", "type": "object", "properties": {"size": {"type": "integer"}}}"# }],
            failing: "jsonschemars generate rust page.json -o out --cgs-coerce-types scalars --cgs-self-validating false",
            fixed: "jsonschemars generate rust page.json -o out --cgs-coerce-types scalars",
        };

    // 04 validation
    TYPE: "JSRS04001", "type", Error, Active,
        "The instance is not of a type `type` allows.",
        fix: "Change the value to a type `type` allows, or add its type to `type`.",
        example: Example::Instance {
            schema: r#"{"type": "string"}"#,
            failing: r"42",
            fixed: r#""42""#,
        };
    FALSE_SCHEMA: "JSRS04002", "false-schema", Error, Active,
        "The schema `false`, as the root or under a keyword without a code of its own, rejects every instance.",
        fix: "The schema `false` accepts nothing: change the instance so it does not reach that schema, or change the schema.",
        example: Example::Instance {
            schema: r#"{"if": {"type": "string"}, "then": false}"#,
            failing: r#""a""#,
            fixed: r"1",
        };
    UNIQUE_ITEMS: "JSRS04003", "unique-items", Error, Active,
        "The array has two equal items.",
        fix: "Remove the repeated items.",
        example: Example::Instance {
            schema: r#"{"uniqueItems": true}"#,
            failing: r"[1, 2, 1]",
            fixed: r"[1, 2, 3]",
        };
    MIN_ITEMS: "JSRS04004", "min-items", Error, Active,
        "The array has fewer items than `minItems`.",
        fix: "Add items until the array has at least `minItems`.",
        example: Example::Instance {
            schema: r#"{"minItems": 2}"#,
            failing: r"[1]",
            fixed: r"[1, 2]",
        };
    MAX_ITEMS: "JSRS04005", "max-items", Error, Active,
        "The array has more items than `maxItems`.",
        fix: "Remove items until the array has at most `maxItems`.",
        example: Example::Instance {
            schema: r#"{"maxItems": 2}"#,
            failing: r"[1, 2, 3]",
            fixed: r"[1, 2]",
        };
    REQUIRED: "JSRS04006", "required", Error, Active,
        "The object lacks a property `required` lists.",
        fix: "Add the missing property.",
        example: Example::Instance {
            schema: r#"{"required": ["name"]}"#,
            failing: r"{}",
            fixed: r#"{"name": "Ada"}"#,
        };
    ADDITIONAL_PROPERTIES: "JSRS04007", "additional-properties", Error, Active,
        "The object has a property `additionalProperties` rejects.",
        fix: "Remove the property, or declare it in `properties`.",
        example: Example::Instance {
            schema: r#"{"properties": {"name": {"type": "string"}}, "additionalProperties": false}"#,
            failing: r#"{"name": "Ada", "age": 36}"#,
            fixed: r#"{"name": "Ada"}"#,
        };
    ENUM: "JSRS04008", "enum", Error, Active,
        "The instance is none of `enum`'s values.",
        fix: "Use one of `enum`'s values.",
        example: Example::Instance {
            schema: r#"{"enum": ["red", "green"]}"#,
            failing: r#""blue""#,
            fixed: r#""red""#,
        };
    CONST: "JSRS04009", "const", Error, Active,
        "The instance is not `const`'s value.",
        fix: "Use `const`'s value.",
        example: Example::Instance {
            schema: r#"{"const": "v1"}"#,
            failing: r#""v2""#,
            fixed: r#""v1""#,
        };
    MINIMUM: "JSRS04010", "minimum", Error, Active,
        "The number is below `minimum`.",
        fix: "Use a number of at least `minimum`.",
        example: Example::Instance {
            schema: r#"{"minimum": 0}"#,
            failing: r"-1",
            fixed: r"0",
        };
    MAXIMUM: "JSRS04011", "maximum", Error, Active,
        "The number is above `maximum`.",
        fix: "Use a number of at most `maximum`.",
        example: Example::Instance {
            schema: r#"{"maximum": 100}"#,
            failing: r"101",
            fixed: r"100",
        };
    EXCLUSIVE_MINIMUM: "JSRS04012", "exclusive-minimum", Error, Active,
        "The number is not above `exclusiveMinimum`.",
        fix: "Use a number above `exclusiveMinimum`.",
        example: Example::Instance {
            schema: r#"{"exclusiveMinimum": 0}"#,
            failing: r"0",
            fixed: r"1",
        };
    EXCLUSIVE_MAXIMUM: "JSRS04013", "exclusive-maximum", Error, Active,
        "The number is not below `exclusiveMaximum`.",
        fix: "Use a number below `exclusiveMaximum`.",
        example: Example::Instance {
            schema: r#"{"exclusiveMaximum": 100}"#,
            failing: r"100",
            fixed: r"99",
        };
    MULTIPLE_OF: "JSRS04014", "multiple-of", Error, Active,
        "The number is not a multiple of `multipleOf`.",
        fix: "Use a multiple of `multipleOf`.",
        example: Example::Instance {
            schema: r#"{"multipleOf": 5}"#,
            failing: r"12",
            fixed: r"15",
        };
    MIN_LENGTH: "JSRS04015", "min-length", Error, Active,
        "The string is shorter than `minLength`.",
        fix: "Use a string of at least `minLength` characters.",
        example: Example::Instance {
            schema: r#"{"minLength": 3}"#,
            failing: r#""ab""#,
            fixed: r#""abc""#,
        };
    MAX_LENGTH: "JSRS04016", "max-length", Error, Active,
        "The string is longer than `maxLength`.",
        fix: "Use a string of at most `maxLength` characters.",
        example: Example::Instance {
            schema: r#"{"maxLength": 3}"#,
            failing: r#""abcd""#,
            fixed: r#""abc""#,
        };
    PATTERN: "JSRS04017", "pattern", Error, Active,
        "The string does not match `pattern`.",
        fix: "Change the string to match `pattern`, or correct the pattern.",
        example: Example::Instance {
            schema: r#"{"pattern": "^[a-z]+$"}"#,
            failing: r#""Abc""#,
            fixed: r#""abc""#,
        };
    CUSTOM_KEYWORD: "JSRS04018", "custom-keyword", Error, Active,
        "A custom keyword rejected the instance.",
        fix: "Change the instance to satisfy the custom keyword; its message says what it expects.";
    CONTENT_ENCODING: "JSRS04019", "content-encoding", Error, Active,
        "The string is not in `contentEncoding`'s encoding.",
        fix: "Encode the string in `contentEncoding`'s encoding.",
        example: Example::Instance {
            schema: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}"#,
            failing: r#""not base64!""#,
            fixed: r#""aGVsbG8=""#,
        };
    CONTENT_MEDIA_TYPE: "JSRS04020", "content-media-type", Error, Active,
        "The string's content is not of `contentMediaType`'s media type.",
        fix: "Make the string's content a document of `contentMediaType`'s media type.",
        example: Example::Instance {
            schema: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "contentMediaType": "application/json"}"#,
            failing: r#""{not json""#,
            fixed: r#""{\"a\": 1}""#,
        };
    NOT: "JSRS04021", "not", Error, Active,
        "The instance matches `not`'s schema.",
        fix: "Change the instance so it does not match `not`'s schema.",
        example: Example::Instance {
            schema: r#"{"not": {"type": "null"}}"#,
            failing: r"null",
            fixed: r"1",
        };
    MIN_PROPERTIES: "JSRS04022", "min-properties", Error, Active,
        "The object has fewer properties than `minProperties`.",
        fix: "Add properties until the object has at least `minProperties`.",
        example: Example::Instance {
            schema: r#"{"minProperties": 1}"#,
            failing: r"{}",
            fixed: r#"{"a": 1}"#,
        };
    MAX_PROPERTIES: "JSRS04023", "max-properties", Error, Active,
        "The object has more properties than `maxProperties`.",
        fix: "Remove properties until the object has at most `maxProperties`.",
        example: Example::Instance {
            schema: r#"{"maxProperties": 1}"#,
            failing: r#"{"a": 1, "b": 2}"#,
            fixed: r#"{"a": 1}"#,
        };
    DEPENDENT_REQUIRED: "JSRS04024", "dependent-required", Error, Active,
        "The object has a property without one `dependentRequired` (or `dependencies`) requires with it.",
        fix: "Add the properties the present property requires, or remove it.",
        example: Example::Instance {
            schema: r#"{"dependentRequired": {"card": ["billing"]}}"#,
            failing: r#"{"card": "4111"}"#,
            fixed: r#"{"card": "4111", "billing": "1 Main St"}"#,
        };
    PROPERTY_NAMES: "JSRS04025", "property-names", Error, Active,
        "A property name does not match `propertyNames`.",
        fix: "Rename the property so its name matches `propertyNames`.",
        example: Example::Instance {
            schema: r#"{"propertyNames": {"pattern": "^[a-z]+$"}}"#,
            failing: r#"{"Name": 1}"#,
            fixed: r#"{"name": 1}"#,
        };
    CONTAINS: "JSRS04026", "contains", Error, Active,
        "No item of the array matches `contains`.",
        fix: "Add an item that matches `contains`.",
        example: Example::Instance {
            schema: r#"{"contains": {"type": "integer"}}"#,
            failing: r#"["a"]"#,
            fixed: r#"["a", 1]"#,
        };
    MIN_CONTAINS: "JSRS04027", "min-contains", Error, Active,
        "Fewer items of the array match `contains` than `minContains`.",
        fix: "Add items that match `contains` until there are at least `minContains`.",
        example: Example::Instance {
            schema: r#"{"contains": {"type": "integer"}, "minContains": 2}"#,
            failing: r#"[1, "a"]"#,
            fixed: r"[1, 2]",
        };
    MAX_CONTAINS: "JSRS04028", "max-contains", Error, Active,
        "More items of the array match `contains` than `maxContains`.",
        fix: "Remove items that match `contains` until there are at most `maxContains`.",
        example: Example::Instance {
            schema: r#"{"contains": {"type": "integer"}, "maxContains": 1}"#,
            failing: r"[1, 2]",
            fixed: r#"[1, "a"]"#,
        };
    UNEVALUATED_PROPERTIES: "JSRS04029", "unevaluated-properties", Error, Active,
        "The object has a property no other keyword evaluated, which `unevaluatedProperties` rejects.",
        fix: "Remove the property, or declare it in `properties` (in this schema or a subschema it applies).",
        example: Example::Instance {
            schema: r#"{"properties": {"name": {"type": "string"}}, "unevaluatedProperties": false}"#,
            failing: r#"{"name": "Ada", "age": 36}"#,
            fixed: r#"{"name": "Ada"}"#,
        };
    ANY_OF: "JSRS04030", "any-of", Error, Active,
        "The instance matches none of `anyOf`'s schemas.",
        fix: "Change the instance to match at least one of `anyOf`'s schemas.",
        example: Example::Instance {
            schema: r#"{"anyOf": [{"type": "string"}, {"type": "integer"}]}"#,
            failing: r"1.5",
            fixed: r"1",
        };
    ONE_OF: "JSRS04031", "one-of", Error, Active,
        "The instance matches none, or more than one, of `oneOf`'s schemas.",
        fix: "Change the instance to match exactly one of `oneOf`'s schemas; if it may match several, use `anyOf`.",
        example: Example::Instance {
            schema: r#"{"oneOf": [{"type": "integer"}, {"minimum": 0}]}"#,
            failing: r"1",
            fixed: r"-1",
        };
    INSTANCE_DEPTH_LIMIT: "JSRS04032", "instance-depth-limit", Error, Active,
        "Evaluation went deeper than the depth limit, and stopped.",
        fix: "Nest the instance less deeply, or raise the limit (`--max-depth` in the CLI). If neither helps, check the schema for a `$ref` loop that never consumes the instance.",
        example: Example::Command {
            files: &[ExampleFile { path: "schema.json", text: r##"{"properties": {"child": {"$ref": "#"}}}"## }, ExampleFile { path: "tree.json", text: r#"{"child": {"child": {"child": {}}}}"# }],
            failing: "jsonschemars validate --schema schema.json --payload tree.json --max-depth 3",
            fixed: "jsonschemars validate --schema schema.json --payload tree.json --max-depth 100",
        };
    PATTERN_MEMORY_LIMIT: "JSRS04033", "pattern-memory-limit", Error, Active,
        "A regular expression needed more memory than its limit, and evaluation stopped.",
        fix: "Simplify the pattern: large counted repetitions (`{1000}`) and nested repetitions need the most memory.";
    INVALID_PATTERN: "JSRS04034", "invalid-pattern", Error, Active,
        "A `pattern` or `patternProperties` key is not a valid regular expression.",
        fix: "Correct the regular expression (ECMA-262 syntax).",
        example: Example::Schema {
            failing: r#"{"pattern": "^[a-z+$"}"#,
            fixed: r#"{"pattern": "^[a-z]+$"}"#,
        };
    INVALID_CUSTOM_KEYWORD: "JSRS04035", "invalid-custom-keyword", Error, Active,
        "A custom keyword rejected its value in the schema.",
        fix: "Give the custom keyword a value it accepts; its message says what it expects.";
    CUSTOM_KEYWORD_STANDARD_NAME: "JSRS04036", "custom-keyword-standard-name", Error, Active,
        "A custom keyword has the name of a standard keyword.",
        fix: "Register the custom keyword under a name no draft defines.";
    INVALID_ERROR_MESSAGES: "JSRS04037", "invalid-error-messages", Error, Active,
        "An error-message template document is not valid.",
        fix: "Make the document a JSON object whose keys are error kinds (`TooShort`, `MissingRequired`) and whose values are template strings. Use only the placeholders that kind has, and write a literal brace as `{{` or `}}`.",
        example: Example::File {
            command: "jsonschemars validate --schema schema.json --payload user.json --messages messages.json",
            files: &[ExampleFile { path: "schema.json", text: r#"{"minLength": 3}"# }, ExampleFile { path: "user.json", text: r#""Ada""# }],
            path: "messages.json",
            failing: r#"{"minLength": "Too short."}"#,
            fixed: r#"{"TooShort": "Too short."}"#,
        };
    ITEMS: "JSRS04038", "items", Error, Active,
        "The array has an item `items` rejects (`items: false`, or a `false` tuple entry).",
        fix: "Remove the items `items` rejects.",
        example: Example::Instance {
            schema: r#"{"prefixItems": [{"type": "string"}], "items": false}"#,
            failing: r#"["a", 1]"#,
            fixed: r#"["a"]"#,
        };
    PREFIX_ITEMS: "JSRS04039", "prefix-items", Error, Active,
        "The array has an item at a position whose `prefixItems` schema is `false`.",
        fix: "Remove the item at the position whose schema is `false`.",
        example: Example::Instance {
            schema: r#"{"prefixItems": [{"type": "string"}, false]}"#,
            failing: r#"["a", 1]"#,
            fixed: r#"["a"]"#,
        };
    ADDITIONAL_ITEMS: "JSRS04040", "additional-items", Error, Active,
        "The array has an item past the tuple, which `additionalItems: false` rejects.",
        fix: "Remove the items past the tuple, or allow them with an `additionalItems` schema.",
        example: Example::Instance {
            schema: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"type": "string"}], "additionalItems": false}"#,
            failing: r#"["a", 1]"#,
            fixed: r#"["a"]"#,
        };
    UNEVALUATED_ITEMS: "JSRS04041", "unevaluated-items", Error, Active,
        "The array has an item no other keyword evaluated, which `unevaluatedItems` rejects.",
        fix: "Remove the items no other keyword evaluated, or describe them with `prefixItems` or `items`.",
        example: Example::Instance {
            schema: r#"{"prefixItems": [{"type": "string"}], "unevaluatedItems": false}"#,
            failing: r#"["a", 1]"#,
            fixed: r#"["a"]"#,
        };
    PROPERTIES: "JSRS04042", "properties", Error, Active,
        "The object has a property whose `properties` schema is `false`.",
        fix: "Remove the property whose schema is `false`.",
        example: Example::Instance {
            schema: r#"{"properties": {"password": false}}"#,
            failing: r#"{"password": "hunter2"}"#,
            fixed: r"{}",
        };
    PATTERN_PROPERTIES: "JSRS04043", "pattern-properties", Error, Active,
        "The object has a property matching a `patternProperties` pattern whose schema is `false`.",
        fix: "Remove or rename the property whose name matches the pattern.",
        example: Example::Instance {
            schema: r#"{"patternProperties": {"^x-": false}}"#,
            failing: r#"{"x-debug": true}"#,
            fixed: r#"{"debug": true}"#,
        };
    DEPENDENT_SCHEMAS: "JSRS04044", "dependent-schemas", Error, Active,
        "The object has a property whose `dependentSchemas` (or `dependencies`) schema is `false`, or whose `requires` schema (drafts 0 to 2) it does not match for reasons given at another location.",
        fix: "Remove the property, or fix what its `requires` asks for.",
        example: Example::Instance {
            schema: r#"{"dependentSchemas": {"legacy": false}}"#,
            failing: r#"{"legacy": 1}"#,
            fixed: r"{}",
        };
    DUPLICATE_KEY: "JSRS04045", "duplicate-key", Error, Active,
        "An object in the instance repeats a key, and the setting that rejects duplicate keys is on (`--reject-duplicate-keys`, `reject_duplicate_keys`).",
        fix: "Keep one value for the key. With the setting off, the last one is validated and the others are ignored.",
        example: Example::InstanceText {
            schema: r#"{"properties": {"age": {"type": "integer"}}}"#,
            failing: r#"{"age": "x", "age": 5}"#,
            fixed: r#"{"age": 5}"#,
        };
    ERROR_LIMIT: "JSRS04046", "error-limit", Error, Active,
        "The instance has more errors than the error limit, so the list of errors is incomplete.",
        fix: "Fix the errors listed and validate again, or raise the limit (`--error-limit` in the CLI) if memory allows.";

    // 05 reverse codegen
    DUPLICATE_SCHEMA_ID: "JSRS05001", "duplicate-schema-id", Error, Active,
        "Two generated types have one `$id`.",
        fix: "Give each type its own `$id`.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/user")]
struct User {
    home: Address,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/user")]
struct Address {
    city: String,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/user")]
struct User {
    home: Address,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/address")]
struct Address {
    city: String,
}"#,
        };
    DUPLICATE_SCHEMA_ANCHOR: "JSRS05002", "duplicate-schema-anchor", Error, Active,
        "Two schemas declare one anchor in one resource.",
        fix: "Give one of the two schemas another anchor name, or its own `$id`, which makes it a resource of its own.",
        example: Example::Rust {
            failing: r##"#[derive(ToJsonSchema)]
struct User {
    home: Home,
    work: Work,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "#home")]
struct Home {
    city: String,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "#home")]
struct Work {
    city: String,
}"##,
            fixed: r##"#[derive(ToJsonSchema)]
struct User {
    home: Home,
    work: Work,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "#home")]
struct Home {
    city: String,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "#work")]
struct Work {
    city: String,
}"##,
        };
    INVALID_SCHEMA_ID: "JSRS05003", "invalid-schema-id", Error, Active,
        "A type's `$id` is not a valid URI reference.",
        fix: "Give a valid URI reference, such as `https://example.com/user.json`.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/my user")]
struct User {
    name: String,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/my-user")]
struct User {
    name: String,
}"#,
        };
    INVALID_GENERATED_SCHEMA: "JSRS05004", "invalid-generated-schema", Error, Active,
        "A schema given to the generator is not valid.",
        fix: "Correct the hand-written schema or the `transform` result the message shows: it must be a JSON object that is a valid schema of the draft its `$schema` names, or of 2020-12 without one.";
    UNREPRESENTABLE_KEYWORD: "JSRS05005", "unrepresentable-keyword", Error, Active,
        "A type needs a keyword the target dialect does not have.",
        fix: "Generate for a dialect that has the keyword, such as 2020-12 (the default), or change the type or attribute that needs it.",
        example: Example::Command {
            files: &[ExampleFile { path: "types.rs", text: "#[derive(ToJsonSchema)]
struct Point {
    at: (f64, f64),
}" }],
            failing: "jsonschemars generate json-schema types.rs --rcgs-dialect openapi-3.0",
            fixed: "jsonschemars generate json-schema types.rs --rcgs-dialect openapi-3.1",
        };
    UNFLATTENABLE_REFERENCE: "JSRS05006", "unflattenable-reference", Error, Active,
        "A flattened field's schema is a reference the generator cannot inline.",
        fix: "Remove `#[serde(flatten)]` from the field, or the `id` of the type the reference names. If the schema is hand-written, write it without the reference.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/node")]
struct Node {
    name: String,
    meta: Option<Box<Meta>>,
}

#[derive(ToJsonSchema)]
struct Meta {
    note: String,
    #[serde(flatten)]
    node: Option<Box<Node>>,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/node")]
struct Node {
    name: String,
    meta: Option<Box<Meta>>,
}

#[derive(ToJsonSchema)]
struct Meta {
    note: String,
    node: Option<Box<Node>>,
}"#,
        };
    UNFLATTENABLE_KEYWORD: "JSRS05007", "unflattenable-keyword", Error, Active,
        "A flattened field's schema has a keyword the generator cannot merge into its parent.",
        fix: "Take the keyword out of the flattened type's schema, or remove `#[serde(flatten)]` from the field.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
struct Event {
    note: Option<String>,
    #[serde(flatten)]
    kind: Kind,
}

#[derive(ToJsonSchema)]
#[serde(untagged)]
enum Kind {
    Known(Known),
    Other { name: String },
}

#[derive(ToJsonSchema)]
enum Known {
    #[json_schema(value = {"kind": "login"})]
    Login,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
struct Event {
    note: Option<String>,
    kind: Kind,
}

#[derive(ToJsonSchema)]
#[serde(untagged)]
enum Kind {
    Known(Known),
    Other { name: String },
}

#[derive(ToJsonSchema)]
enum Known {
    #[json_schema(value = {"kind": "login"})]
    Login,
}"#,
        };
    FLATTEN_KEY_ORDER: "JSRS05008", "flatten-key-order", Error, Active,
        "Two flattened fields may read the same key, so what each gets depends on the order of the keys, which a schema cannot see.",
        fix: "Rename the variant or the field so that no two flattened fields read the same key, or tag the enum with `#[serde(tag = \"...\", content = \"...\")]`. Beside a flattened map, which reads every key, only tagging works.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct Event {
    #[serde(flatten)]
    kind: Kind,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(ToJsonSchema)]
enum Kind {
    Login { user: String },
    note(String),
}

#[derive(ToJsonSchema)]
struct Extra {
    note: Option<String>,
}",
            fixed: "#[derive(ToJsonSchema)]
struct Event {
    #[serde(flatten)]
    kind: Kind,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(ToJsonSchema)]
enum Kind {
    Login { user: String },
    Note(String),
}

#[derive(ToJsonSchema)]
struct Extra {
    note: Option<String>,
}",
        };
    INVALID_DEFINITIONS_PATH: "JSRS05009", "invalid-definitions-path", Error, Active,
        "The definitions path is not a valid JSON Pointer to an object.",
        fix: "Give a JSON Pointer, such as `/$defs`.",
        example: Example::Command {
            files: &[ExampleFile { path: "types.rs", text: "#[derive(ToJsonSchema)]
struct User {
    name: String,
}" }],
            failing: "jsonschemars generate json-schema types.rs --rcgs-definitions-path definitions",
            fixed: "jsonschemars generate json-schema types.rs --rcgs-definitions-path /definitions",
        };
    DEFINITIONS_PATH_OCCUPIED: "JSRS05010", "definitions-path-occupied", Error, Active,
        "The definitions path is taken by a keyword the schema already has.",
        fix: "Pick a definitions path no keyword of the schema uses (`/$defs` is the default), or remove the value the schema has at that path.";
    RESOURCE_OUTSIDE_DEFINITIONS: "JSRS05011", "resource-outside-definitions", Error, Active,
        "A resource with its own `$id` cannot go under the definitions path.",
        fix: "Use the default definitions path, or remove the `id` from the type the message names.",
        example: Example::Command {
            files: &[ExampleFile { path: "types.rs", text: r#"#[derive(ToJsonSchema)]
struct User {
    home: Address,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/address")]
struct Address {
    city: String,
}"# }],
            failing: "jsonschemars generate json-schema types.rs --root User --rcgs-definitions-path /x-types",
            fixed: "jsonschemars generate json-schema types.rs --root User",
        };
    INVALID_META_SCHEMA_URI: "JSRS05012", "invalid-meta-schema-uri", Error, Active,
        "The `$schema` URI to write is not an absolute URI.",
        fix: "Give an absolute URI, such as `https://json-schema.org/draft/2020-12/schema`.",
        example: Example::Command {
            files: &[ExampleFile { path: "types.rs", text: "#[derive(ToJsonSchema)]
struct User {
    name: String,
}" }],
            failing: "jsonschemars generate json-schema types.rs --rcgs-meta-schema draft-07",
            fixed: "jsonschemars generate json-schema types.rs --rcgs-meta-schema https://json-schema.org/draft/2020-12/schema",
        };
    DYNAMIC_ANCHOR_CLASH: "JSRS05013", "dynamic-anchor-clash", Error, Active,
        "A `$dynamicAnchor` that an inlined schema needs would also capture another schema's reference.",
        fix: "Rename the `$dynamicAnchor` at the first place the message gives, and the `$dynamicRef`s meant for it.";
    RECURSIVE_JSON_SCHEMA: "JSRS05014", "recursive-json-schema", Error, Active,
        "A type's schema refers to itself where the generator cannot write a reference.",
        fix: "Implement `json_schema_with` for the type the message names, so that it can refer back to itself, and build its `json_schema` from that with `SchemaGenerator::into_root_schema_for`.";
    REF_TO_IGNORED_ID: "JSRS05015", "ref-to-ignored-id", Error, Active,
        "A reference points at an `$id` the target dialect ignores beside `$ref`.",
        fix: "Move the `$ref` beside the `$id` (`id` in draft 4) into an `allOf` (`{\"$id\": \"...\", \"allOf\": [{\"$ref\": \"...\"}]}`), or generate for 2019-09 or later, which read both.";
    REF_TO_INERT_ANCHOR: "JSRS05016", "ref-to-inert-anchor", Error, Active,
        "A reference points at an anchor the target dialect does not define.",
        fix: "Declare the anchor as the target draft does: a fragment `$id` (`\"#name\"`) in drafts 6 and 7, a fragment `id` in draft 4. Or give the hand-written schema its own `$schema`.";
    RUST_SYNTAX: "JSRS05017", "rust-syntax", Error, Active,
        "The Rust source is not valid Rust syntax.",
        fix: "Correct the Rust syntax the message points at.",
        example: Example::Rust {
            failing: "struct User {
    name String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    name: String,
}",
        };
    RUST_ENCODING: "JSRS05018", "rust-encoding", Error, Active,
        "The Rust source is not UTF-8.",
        fix: "Save the source as UTF-8.";
    UNKNOWN_RUST_TYPE: "JSRS05019", "unknown-rust-type", Error, Active,
        "A type is neither in the file nor one the generator knows.",
        fix: "Add the type's definition to the file, with `#[derive(ToJsonSchema)]`, or use a type the generator knows, such as those of `std`, `chrono`, `uuid` or `url`.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    home: Address,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    home: Address,
}

#[derive(ToJsonSchema)]
struct Address {
    city: String,
}",
        };
    MISSING_DERIVE: "JSRS05020", "missing-derive", Error, Active,
        "A type in the file does not derive `ToJsonSchema`.",
        fix: "Add `#[derive(ToJsonSchema)]` to the type.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    home: Address,
}

struct Address {
    city: String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    home: Address,
}

#[derive(ToJsonSchema)]
struct Address {
    city: String,
}",
        };
    HAND_WRITTEN_IMPL: "JSRS05021", "hand-written-impl", Error, Active,
        "A type implements `ToJsonSchema` by hand, which only compiled Rust can run.",
        fix: "Derive `ToJsonSchema` instead of implementing it, or compile the type and call its `json_schema` to get the schema.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    home: Address,
}

struct Address {
    city: String,
}

impl ToJsonSchema for Address {
    fn json_schema() -> Schema {
        address_schema()
    }
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    home: Address,
}

#[derive(ToJsonSchema)]
struct Address {
    city: String,
}",
        };
    SCHEMA_FUNCTION: "JSRS05022", "schema-function", Error, Active,
        "`schema_with` names a Rust function, which only compiled Rust can run.",
        fix: "Replace `schema_with` with attributes such as `#[json_schema(minimum = 0)]`, or compile the type and call its `json_schema` to get the schema.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
struct Item {
    #[json_schema(schema_with = "price")]
    price: f64,
}"#,
            fixed: "#[derive(ToJsonSchema)]
struct Item {
    #[json_schema(minimum = 0)]
    price: f64,
}",
        };
    SCHEMA_TRANSFORM: "JSRS05023", "schema-transform", Error, Active,
        "`transform` is Rust code, which only compiled Rust can run.",
        fix: "Remove `transform` to see the schema without it, or compile the type and call its `json_schema` to get the schema.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
#[json_schema(transform = add_owner)]
struct User {
    name: String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    name: String,
}",
        };
    UNEXPANDED_MACRO: "JSRS05024", "unexpanded-macro", Error, Active,
        "A macro would have to be expanded.",
        fix: "Write the type the macro expands to in place of the macro call.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    name: text_type!(),
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    name: String,
}",
        };
    TRAIT_DEPENDENT_TYPE: "JSRS05025", "trait-dependent-type", Error, Active,
        "A type depends on trait resolution (`T::Item`, `dyn Trait`).",
        fix: "Write the concrete type instead, such as `String` for `T::Item`.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    name: Box<dyn Display>,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    name: Box<str>,
}",
        };
    CONST_EXPRESSION: "JSRS05026", "const-expression", Error, Active,
        "An array length or const argument is not a literal.",
        fix: "Write the number itself, or define the constant in the file as a plain number, such as `const N: usize = 3;`.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct Color {
    rgb: [u8; 2 + 1],
}",
            fixed: "#[derive(ToJsonSchema)]
struct Color {
    rgb: [u8; 3],
}",
        };
    GENERIC_ROOT: "JSRS05027", "generic-root", Error, Active,
        "The root type is generic and has no type arguments.",
        fix: "Pick a concrete root, such as a type alias with its type arguments.",
        example: Example::Command {
            files: &[ExampleFile { path: "types.rs", text: "#[derive(ToJsonSchema)]
struct Page<T> {
    items: Vec<T>,
}" }],
            failing: "jsonschemars generate json-schema types.rs --root Page",
            fixed: "jsonschemars generate json-schema types.rs --root 'Page<String>'",
        };
    RUST_RECURSION_LIMIT: "JSRS05028", "rust-recursion-limit", Error, Active,
        "Text, types or generic instantiation nest too deep to read.",
        fix: "Break the loop the message names, such as a type alias that leads back to itself. If there is no loop, split the source and read fewer or less nested types at once.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    name: Name,
}

type Name = Alias;
type Alias = Name;",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    name: Name,
}

type Name = String;",
        };
    INVALID_ATTRIBUTE: "JSRS05029", "invalid-attribute", Error, Active,
        "A `serde` or `json_schema` attribute does not parse: a missing value, comma or parenthesis.",
        fix: "Write the attribute as `#[serde(key = \"value\")]` or `#[json_schema(key = value)]`, at the place the message points at.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length 1)]
    name: String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = 1)]
    name: String,
}",
        };
    INACTIVE_CFG_ATTR: "JSRS05030", "inactive-cfg-attr", Warning, Active,
        "A `cfg_attr`'s condition does not hold with nothing set, so what it holds is not read.",
        fix: "Nothing is wrong when the condition is off in your build. To see what the attribute does to the schema, write what it holds without `cfg_attr`.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
#[cfg_attr(feature = "camel", serde(rename_all = "camelCase"))]
struct User {
    first_name: String,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
#[serde(rename_all = "camelCase")]
struct User {
    first_name: String,
}"#,
        };
    UNKNOWN_ATTRIBUTE_KEY: "JSRS05031", "unknown-attribute-key", Error, Active,
        "A `json_schema` attribute has a key that does not exist.",
        fix: "Use one of the keys the message lists, or remove the key.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_len = 1)]
    name: String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = 1)]
    name: String,
}",
        };
    MISPLACED_ATTRIBUTE_KEY: "JSRS05032", "misplaced-attribute-key", Error, Active,
        "A `json_schema` key is on an item it does not apply to.",
        fix: "Move the key to a container, field or variant the message says it applies to.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
#[json_schema(min_length = 1)]
struct User {
    name: String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = 1)]
    name: String,
}",
        };
    DUPLICATE_ATTRIBUTE_KEY: "JSRS05033", "duplicate-attribute-key", Error, Active,
        "A `json_schema` key is given twice on one item.",
        fix: "Remove one of the two.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = 1, min_length = 2)]
    name: String,
}",
            fixed: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = 2)]
    name: String,
}",
        };
    INVALID_ATTRIBUTE_VALUE: "JSRS05034", "invalid-attribute-value", Error, Active,
        "An attribute key's value has the wrong type or is out of range.",
        fix: "Give a value of the kind the message names, such as a string literal or a non-negative integer.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = "one")]
    name: String,
}"#,
            fixed: "#[derive(ToJsonSchema)]
struct User {
    #[json_schema(min_length = 1)]
    name: String,
}",
        };
    UNKNOWN_RENAME_RULE: "JSRS05035", "unknown-rename-rule", Error, Active,
        "A `rename_all` or `rename_all_fields` rule is not one serde has.",
        fix: "Use one of serde's rules, such as `camelCase`, `snake_case` or `kebab-case`.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
#[serde(rename_all = "camel")]
struct User {
    first_name: String,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
#[serde(rename_all = "camelCase")]
struct User {
    first_name: String,
}"#,
        };
    MALFORMED_ATTRIBUTE_STRING: "JSRS05036", "malformed-attribute-string", Error, Active,
        "A string in an attribute is not the Rust type, path or bound its key takes.",
        fix: "Correct the Rust inside the string: `with` takes a type, `crate` and `schema_with` a path, `bound` where predicates.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
struct User {
    #[json_schema(with = "Vec<String")]
    tags: Tags,
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
struct User {
    #[json_schema(with = "Vec<String>")]
    tags: Tags,
}"#,
        };
    UNDERIVABLE_TYPE: "JSRS05037", "underivable-type", Error, Active,
        "`ToJsonSchema` cannot be derived for this kind of type.",
        fix: "Derive it on a struct or an enum, or implement `ToJsonSchema` by hand.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
union Number {
    int: u32,
    float: f32,
}",
            fixed: "#[derive(ToJsonSchema)]
enum Number {
    Int(u32),
    Float(f32),
}",
        };
    INVALID_TRANSPARENT: "JSRS05038", "invalid-transparent", Error, Active,
        "`#[serde(transparent)]` is on an enum, or on a struct with no field to read.",
        fix: "Remove `transparent`, or leave one field that is not skipped.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
#[serde(transparent)]
enum Name {
    Text(String),
}",
            fixed: "#[derive(ToJsonSchema)]
#[serde(transparent)]
struct Name(String);",
        };
    INTERNALLY_TAGGED_TUPLE: "JSRS05039", "internally-tagged-tuple", Error, Active,
        "An internally tagged enum has a tuple variant, which serde cannot deserialize.",
        fix: "Give the variant named fields, or add `content` to tag the enum adjacently.",
        example: Example::Rust {
            failing: r#"#[derive(ToJsonSchema)]
#[serde(tag = "type")]
enum Shape {
    Square(f64, f64),
}"#,
            fixed: r#"#[derive(ToJsonSchema)]
#[serde(tag = "type")]
enum Shape {
    Square { width: f64, height: f64 },
}"#,
        };
    MACRO_VERSION_MISMATCH: "JSRS05040", "macro-version-mismatch", Error, Active,
        "`json-schema-rs-macro` and `json-schema-rs` are different releases.",
        fix: "Pin both crates to the same exact version with `=` in `Cargo.toml`.";
    INVALID_REPR: "JSRS05041", "invalid-repr", Error, Active,
        "`#[json_schema(repr)]` is on an enum that `serde_repr` does not read as its integers.",
        fix: "Give the enum a `#[repr(...)]` with an integer type of at most 64 bits, unit variants only and no serde attribute, or remove `repr`.",
        example: Example::Rust {
            failing: "#[derive(ToJsonSchema)]
#[json_schema(repr)]
enum Level {
    Low = 1,
    High = 2,
}",
            fixed: "#[derive(ToJsonSchema)]
#[json_schema(repr)]
#[repr(u8)]
enum Level {
    Low = 1,
    High = 2,
}",
        };

    // 06 $ref
    RETRIEVAL_DISABLED: "JSRS06001", "retrieval-disabled", Error, Active,
        "A reference names a document that is not loaded, and retrieval is off.",
        fix: "Pass the referenced document to the registry, or turn retrieval on.";
    DOCUMENT_NOT_FOUND: "JSRS06002", "document-not-found", Error, Active,
        "A referenced document does not exist.",
        fix: "Correct the reference's URI, or create the document it names.";
    UNSUPPORTED_URI_SCHEME: "JSRS06003", "unsupported-uri-scheme", Error, Active,
        "A referenced document's URI scheme is not one the retriever loads.",
        fix: "Refer to the document with a `file:`, `http:` or `https:` URI, or load it yourself and give it to the registry under its URI. In the CLI, set the document's `$id` (`id` in draft 4) to that URI and pass it with `--resource` (to `generate rust`, as another input file).";
    OUTSIDE_FILE_ROOT: "JSRS06004", "outside-file-root", Error, Active,
        "A referenced file is outside the directory the retriever may read.",
        fix: "Move the referenced file under the directory the retriever may read, or widen that directory.";
    FILE_ROOT_UNREADABLE: "JSRS06005", "file-root-unreadable", Error, Active,
        "The directory the retriever may read could not be resolved.",
        fix: "Give the retriever a directory that exists and that you may read (`--file-root` in the CLI).";
    RETRIEVAL_IO_FAILED: "JSRS06006", "retrieval-io-failed", Error, Active,
        "A referenced file could not be read.",
        fix: "Check that the file exists, that it is a file and not a directory, and that you may read it.";
    HTTP_RETRIEVAL_FAILED: "JSRS06007", "http-retrieval-failed", Error, Active,
        "A referenced document could not be fetched over HTTP.",
        fix: "Open the URL yourself to check it and your connection; in the CLI, `--timeout` waits longer and `--cacert` trusts your own certificate authority. Or download the document, set its `$id` (`id` in draft 4) to the URL, and pass it with `--resource` (to `generate rust`, as another input file).";
    RETRIEVED_NOT_JSON: "JSRS06008", "retrieved-not-json", Error, Active,
        "A retrieved document is not JSON, or gives a key twice in one object.",
        fix: "Check that the URI leads to the JSON document itself and not to an HTML page, and correct the JSON: a trailing comma, a comment, or a key given twice.";
    RETRIEVAL_FAILED: "JSRS06009", "retrieval-failed", Error, Active,
        "The retriever could not load a referenced document, for the reason the message gives.",
        fix: "Follow the reason in the message. If remote references are off, download the document, set its `$id` (`id` in draft 4) to the URL, and pass it with `--resource` (to `generate rust`, as another input file); or pass `--allow-remote-refs`, which needs a build with the `http` feature.";
    INVALID_URI: "JSRS06010", "invalid-uri", Error, Active,
        "A `$ref`, `$id` or base URI is not a valid URI reference.",
        fix: "Write the reference as a valid URI reference: percent-encode spaces and other characters URIs do not allow.",
        example: Example::Schema {
            failing: r#"{"$id": "https://example.com/my user"}"#,
            fixed: r#"{"$id": "https://example.com/my-user"}"#,
        };
    DUPLICATE_ID: "JSRS06011", "duplicate-id", Error, Active,
        "Two resources have one `$id`.",
        fix: "Give each resource its own `$id`.",
        example: Example::Schema {
            failing: r#"{"$defs": {"a": {"$id": "https://example.com/a"}, "b": {"$id": "https://example.com/a"}}}"#,
            fixed: r#"{"$defs": {"a": {"$id": "https://example.com/a"}, "b": {"$id": "https://example.com/b"}}}"#,
        };
    DUPLICATE_ANCHOR: "JSRS06012", "duplicate-anchor", Error, Active,
        "One resource has two anchors of one name.",
        fix: "Give each anchor in a resource its own name.",
        example: Example::Schema {
            failing: r#"{"$defs": {"a": {"$anchor": "item"}, "b": {"$anchor": "item"}}}"#,
            fixed: r#"{"$defs": {"a": {"$anchor": "item"}, "b": {"$anchor": "other"}}}"#,
        };
    UNRESOLVABLE_REF: "JSRS06013", "unresolvable-ref", Error, Active,
        "A reference resolves to no schema.",
        fix: "Point the reference at a schema that exists, or define it. If the message says that a document could not be retrieved, pass the document to the CLI with `--resource` (to `generate rust`, as another input file). Unless the URI in the message is a `file:` one, set the document's `$id` (`id` in draft 4) to it. Or widen `--file-root`, or pass `--allow-remote-refs` (needs a build with the `http` feature).",
        example: Example::Schema {
            failing: r##"{"$ref": "#/$defs/missing"}"##,
            fixed: r##"{"$ref": "#/$defs/name", "$defs": {"name": {"type": "string"}}}"##,
        };
    REF_TARGET_NOT_SCHEMA: "JSRS06014", "ref-target-not-schema", Error, Active,
        "A reference resolves to a value that is not a schema.",
        fix: "Point the reference at a schema, not at a keyword's value inside one.",
        example: Example::Schema {
            failing: r##"{"$ref": "#/$defs/name/type", "$defs": {"name": {"type": "string"}}}"##,
            fixed: r##"{"$ref": "#/$defs/name", "$defs": {"name": {"type": "string"}}}"##,
        };
    REFERENCED_DOCUMENT_INVALID: "JSRS06015", "referenced-document-invalid", Error, Active,
        "A referenced document is not valid JSON or not a valid schema.",
        fix: "Correct the referenced document: it must be valid JSON and a valid schema.",
        example: Example::Schema {
            failing: r##"{"$ref": "#/x-shared/name", "x-shared": {"name": {"type": "text"}}}"##,
            fixed: r##"{"$ref": "#/x-shared/name", "x-shared": {"name": {"type": "string"}}}"##,
        };
    UNSUPPORTED_VOCABULARY: "JSRS06016", "unsupported-vocabulary", Error, Active,
        "A metaschema requires a vocabulary this library does not know.",
        fix: "Set the vocabulary to `false` in the metaschema's `$vocabulary` if the schema works without it. A program that implements it can declare it with `RegistryBuilder::vocabulary`.",
        example: Example::File {
            command: "jsonschemars validate --schema schema.json --payload user.json --resource dialect.json",
            files: &[ExampleFile { path: "schema.json", text: r#"{"$schema": "https://example.com/dialect", "type": "object"}"# }, ExampleFile { path: "user.json", text: r#"{"name": "Ada"}"# }],
            path: "dialect.json",
            failing: r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://example.com/dialect",
  "$vocabulary": {
    "https://json-schema.org/draft/2020-12/vocab/core": true,
    "https://example.com/vocab/units": true
  }
}"#,
            fixed: r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://example.com/dialect",
  "$vocabulary": {
    "https://json-schema.org/draft/2020-12/vocab/core": true,
    "https://example.com/vocab/units": false
  }
}"#,
        };
    MIXED_DIALECTS: "JSRS06017", "mixed-dialects", Error, Active,
        "A reference crosses into a resource of another draft, which dereferencing cannot inline.",
        fix: "Give both documents the same `$schema`, or use `jsonschemars bundle`, which keeps each document in its own draft.",
        example: Example::File {
            command: "jsonschemars dereference schema.json",
            files: &[ExampleFile { path: "schema.json", text: r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$ref": "person.json"
}"# }],
            path: "person.json",
            failing: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "type": "object"}"#,
            fixed: r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object"
}"#,
        };
    REF_CYCLE: "JSRS06018", "ref-cycle", Error, Active,
        "References lead back to themselves without consuming the instance.",
        fix: "Make every loop of references go through a keyword that steps into the instance, such as `properties` or `items`.",
        example: Example::File {
            command: "jsonschemars validate --schema schema.json --payload user.json",
            files: &[ExampleFile { path: "user.json", text: "{}" }],
            path: "schema.json",
            failing: r##"{"$ref": "#"}"##,
            fixed: r##"{"properties": {"child": {"$ref": "#"}}}"##,
        };
    SCHEMA_SERIALIZE_FAILED: "JSRS06019", "schema-serialize-failed", Error, Active,
        "A transformed schema could not be serialized.",
        fix: "This is a bug in json-schema-rs, not in your schema: report it at https://github.com/goddtriffin/json-schema-rs/issues with the schema.";
    REF_NEEDS_ENCODING: "JSRS06020", "ref-needs-encoding", Error, Active,
        "A reference holds characters a URI may not hold, such as `<`, `>` or a space.",
        fix: "Percent-encode them (`<` as `%3C`, `>` as `%3E`, a space as `%20`), or turn on lenient refs (`--jss-lenient-refs`, `JsonSchemaSettings::lenient_refs`, the macro's `lenient_refs = true`) to read them that way.",
        example: Example::Schema {
            failing: r##"{"$ref": "#/$defs/List<Item>", "$defs": {"List<Item>": {"type": "array"}}}"##,
            fixed: r##"{"$ref": "#/$defs/List%3CItem%3E", "$defs": {"List<Item>": {"type": "array"}}}"##,
        };
    DIFFERING_COPIES: "JSRS06021", "differing-copies", Error, Active,
        "A reference names a URI that two documents declare for different schemas.",
        fix: "Make the two schemas the same (if only their base URIs differ, write their relative references as absolute URIs), or give one of them another `$id`.",
        example: Example::File {
            command: "jsonschemars generate rust user.json shop.json office.json -o out",
            files: &[
                ExampleFile { path: "user.json", text: r#"{
  "title": "User",
  "properties": {"home": {"$ref": "https://example.com/address"}}
}"# },
                ExampleFile { path: "shop.json", text: r#"{
  "title": "Shop",
  "$defs": {"address": {"$id": "https://example.com/address", "type": "string"}}
}"# },
            ],
            path: "office.json",
            failing: r#"{
  "title": "Office",
  "$defs": {"address": {"$id": "https://example.com/address", "type": "object"}}
}"#,
            fixed: r#"{
  "title": "Office",
  "$defs": {"address": {"$id": "https://example.com/address", "type": "string"}}
}"#,
        };

    // 07 formats
    FORMAT: "JSRS07001", "format", Error, Active,
        "The string is not in `format`'s format.",
        fix: "Use a string in the format `format` names.",
        example: Example::Instance {
            schema: r#"{"$schema": "http://json-schema.org/draft-07/schema#", "format": "email"}"#,
            failing: r#""not an email""#,
            fixed: r#""ada@example.com""#,
        };
    UNKNOWN_FORMAT: "JSRS07002", "unknown-format", Error, Active,
        "`format` names a format this library does not know, and unknown formats are rejected.",
        fix: "Correct the format's name, register a format of that name, or let unknown formats be ignored.",
        example: Example::File {
            command: "jsonschemars validate --schema schema.json --payload user.json --jss-format-mode assertion --jss-unknown-formats reject",
            files: &[ExampleFile { path: "user.json", text: r#""ada@example.com""# }],
            path: "schema.json",
            failing: r#"{"format": "e-mail"}"#,
            fixed: r#"{"format": "email"}"#,
        };

    // 08 CLI
    USAGE: "JSRS08001", "usage", Error, Active,
        "The command line is not valid: a missing, unknown or conflicting argument.",
        fix: "Run `jsonschemars --help`, or `jsonschemars <command> --help`, and correct the command line.",
        example: Example::Command {
            files: &[ExampleFile { path: "schema.json", text: r#"{"type": "object"}"# }, ExampleFile { path: "user.json", text: "{}" }],
            failing: "jsonschemars validate --shema schema.json --payload user.json",
            fixed: "jsonschemars validate --schema schema.json --payload user.json",
        };
    INVALID_OPTION_VALUE: "JSRS08002", "invalid-option-value", Error, Active,
        "An option's value is not one it accepts.",
        fix: "Run `jsonschemars <command> --help` for the values the option accepts.",
        example: Example::Command {
            files: &[ExampleFile { path: "user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: "jsonschemars generate ruby user.json -o out",
            fixed: "jsonschemars generate rust user.json -o out",
        };
    WRITE_FAILED: "JSRS08003", "write-failed", Error, Active,
        "Output could not be written to a file or stdout.",
        fix: "Check that the output path is writable and the disk has room.",
        example: Example::Command {
            files: &[ExampleFile { path: "types.rs", text: "#[derive(ToJsonSchema)]
struct User {
    name: String,
}" }],
            failing: "jsonschemars generate json-schema types.rs -o .",
            fixed: "jsonschemars generate json-schema types.rs -o user.json",
        };
    INVALID_YAML: "JSRS08004", "invalid-yaml", Error, Active,
        "A `.yaml` or `.yml` file is not valid YAML 1.2, or not JSON-compatible.",
        fix: "Fix the YAML syntax, and use only JSON-compatible values (string keys, no anchors to non-JSON types).",
        example: Example::File {
            command: "jsonschemars generate rust user.yaml -o out",
            files: &[],
            path: "user.yaml",
            failing: "type: object
properties: {name: {type: string}",
            fixed: "type: object
properties: {name: {type: string}}",
        };
    NO_SCHEMA_FILES: "JSRS08005", "no-schema-files", Error, Active,
        "A directory given as input holds no schema files.",
        fix: "Point the command at a directory that holds `.json`, `.yaml` or `.yml` schema files.",
        example: Example::Command {
            files: &[ExampleFile { path: "docs/notes.txt", text: "Notes." }, ExampleFile { path: "schemas/user.json", text: r#"{"type": "object", "properties": {"name": {"type": "string"}}}"# }],
            failing: "jsonschemars generate rust docs -o out",
            fixed: "jsonschemars generate rust schemas -o out",
        };
    INPUT_FAILED: "JSRS08006", "input-failed", Error, Active,
        "Inputs could not be read or parsed, so the command has no result.",
        fix: "Fix each input by the errors listed above this line.";
    SCHEMA_UNUSABLE: "JSRS08007", "schema-unusable", Error, Active,
        "The schema cannot be used: its references or its compilation failed.",
        fix: "Fix the schema by the errors listed above this line.";
    PAYLOADS_INVALID: "JSRS08008", "payloads-invalid", Error, Active,
        "One or more payloads do not conform to the schema.",
        fix: "Fix each payload by the errors listed above this line.";
    LINT_FINDINGS: "JSRS08009", "lint-findings", Error, Active,
        "Lint found likely mistakes in the schemas.",
        fix: "Fix each finding listed above this line.";
    GENERATION_FAILED: "JSRS08010", "generation-failed", Error, Active,
        "Code or schema generation failed for one or more inputs.",
        fix: "Fix each input by the errors listed above this line.";
    PAYLOAD_WITHOUT_SCHEMA: "JSRS08011", "payload-without-schema", Error, Active,
        "A payload validated without `--schema` has no `$schema` property naming its schema.",
        fix: "Pass `--schema`, or add a `$schema` property that names the payload's schema.",
        example: Example::Command {
            files: &[ExampleFile { path: "schema.json", text: r#"{"type": "object"}"# }, ExampleFile { path: "user.json", text: r#"{"name": "Ada"}"# }],
            failing: "jsonschemars validate --payload user.json",
            fixed: "jsonschemars validate --schema schema.json --payload user.json",
        };

    // 09 playground
    PLAYGROUND_TIMEOUT: "JSRS09001", "playground-timeout", Error, Active,
        "The playground stopped a run that took too long.",
        fix: "Try a smaller input, or run the `jsonschemars` command line, which has no time limit.";
    PLAYGROUND_WORKER_FAILED: "JSRS09002", "playground-worker-failed", Error, Active,
        "The playground's engine stopped in the middle of a run.",
        fix: "Change the input to run it again; if it stops again, report the input as a bug.";
    PLAYGROUND_CHANGE_REFUSED: "JSRS09003", "playground-change-refused", Error, Active,
        "The playground could not apply an edit, so the page still shows the result before it.",
        fix: "Undo the edit, or reload the page.";
    PLAYGROUND_START_FAILED: "JSRS09004", "playground-start-failed", Error, Active,
        "The playground's engine did not load.",
        fix: "Check the connection and reload the page, in a browser that supports WebAssembly.";
    PLAYGROUND_REQUEST_UNREADABLE: "JSRS09005", "playground-request-unreadable", Error, Active,
        "The playground's engine could not read what the page sent it.",
        fix: "Reload the page, so the page and its engine are the same version.";
    SHARE_LINK_TOO_LARGE: "JSRS09006", "share-link-too-large", Error, Active,
        "The input is too large for a share link.",
        fix: "Share a smaller input, or send the files themselves.";
    SHARE_LINK_DAMAGED: "JSRS09007", "share-link-damaged", Error, Active,
        "A share link's data cannot be read.",
        fix: "Copy the whole link again.";
}

#[cfg(test)]
mod tests {
    use super::{ALL, Area, Diagnostic, Example, HasDiagnostic, Lifecycle, Severity, find};
    use crate::lint::lint;
    use crate::{
        InstanceSettings, JsonSchemaSettings, Schema, ValidateError, instance_value_from_str,
        resolve_dialect, validate,
    };
    use std::collections::BTreeSet;

    /// Every diagnostic the schema `text` reports: its parse errors, the warnings from choosing
    /// its draft, its lint findings, and the errors that make it unusable for validation.
    fn schema_reports(text: &str) -> Vec<&'static Diagnostic> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let mut reported: Vec<&'static Diagnostic> = Vec::new();
        if let Ok(document) = serde_json::from_str::<serde_json::Value>(text) {
            reported.extend(
                lint(&document, &settings, &[])
                    .expect("JSON Schema input")
                    .iter()
                    .map(HasDiagnostic::diagnostic),
            );
        }
        // A lint error (an array `items`) is one parsing reports too, as an invalid value.
        if reported
            .iter()
            .any(|d: &&Diagnostic| d.severity == Severity::Error)
        {
            return reported;
        }
        match Schema::new_from_str(text, &settings) {
            Err(errors) => reported.extend(errors.problems().into_iter().map(|(d, _)| d)),
            Ok(schema) => {
                if let Schema::Object(object) = &schema
                    && let Ok(resolved) = resolve_dialect(object, &settings)
                {
                    reported.extend(resolved.warnings.iter().map(HasDiagnostic::diagnostic));
                }
                if let Err(ValidateError::Schema(error)) =
                    validate(&schema, &serde_json::Value::Null)
                {
                    reported.extend(error.problems().into_iter().map(|(d, _)| d));
                }
            }
        }
        reported
    }

    /// The diagnostics reading the instance `instance` with `settings` and validating it against
    /// the schema `schema` report.
    fn instance_reports(
        schema: &str,
        instance: &str,
        settings: &InstanceSettings,
    ) -> Vec<&'static Diagnostic> {
        let schema: Schema = Schema::try_from(schema).expect("an example's schema parses");
        let instance: serde_json::Value = match instance_value_from_str(instance, settings) {
            Ok(instance) => instance,
            Err(error) => return vec![error.diagnostic()],
        };
        match validate(&schema, &instance) {
            Ok(()) => Vec::new(),
            Err(error) => error.problems().into_iter().map(|(d, _)| d).collect(),
        }
    }

    /// What the failing and the fixed input of `example` report. `None` for one another test runs:
    /// a command line and Rust that reverse codegen reads (`jsonschemars/tests/cli.rs`: this library
    /// may be built without `from-rust`), and Rust this library's macros refuse
    /// (`json_schema_rs_macro/src/codegen.rs`).
    fn example_reports(example: Example) -> Option<[Vec<&'static Diagnostic>; 2]> {
        match example {
            Example::Schema { failing, fixed } => {
                Some([schema_reports(failing), schema_reports(fixed)])
            }
            Example::Instance {
                schema,
                failing,
                fixed,
            }
            | Example::InstanceText {
                schema,
                failing,
                fixed,
            } => {
                let settings: InstanceSettings = InstanceSettings::builder()
                    .reject_duplicate_keys(matches!(example, Example::InstanceText { .. }))
                    .build();
                Some([failing, fixed].map(|instance: &str| {
                    let mut reported: Vec<&Diagnostic> = schema_reports(schema);
                    reported.retain(|d: &&Diagnostic| d.severity == Severity::Error);
                    reported.extend(instance_reports(schema, instance, &settings));
                    reported
                }))
            }
            Example::Rust { .. } | Example::Command { .. } | Example::File { .. } => None,
        }
    }

    /// Each entry's example reports it and nothing else, and its fixed input reports neither it nor any
    /// error: the pages on jsonschemars.com show these, so they must be true.
    #[test]
    fn examples_report_their_diagnostic_and_their_fix_does_not() {
        let expected: Vec<String> = Vec::new();
        let mut actual: Vec<String> = Vec::new();
        for diagnostic in ALL {
            let Some([failing, fixed]) = diagnostic.example().and_then(example_reports) else {
                continue;
            };
            if failing.is_empty() || failing.iter().any(|d: &&Diagnostic| d != diagnostic) {
                let codes: Vec<&str> = failing.iter().map(|d: &&Diagnostic| d.code).collect();
                actual.push(format!(
                    "{}: the failing example reports {codes:?}",
                    diagnostic.code
                ));
            }
            let still: Vec<&str> = fixed
                .iter()
                .filter(|d: &&&Diagnostic| **d == *diagnostic || d.severity == Severity::Error)
                .map(|d: &&Diagnostic| d.code)
                .collect();
            if !still.is_empty() {
                actual.push(format!(
                    "{}: the fixed example reports {still:?}",
                    diagnostic.code
                ));
            }
        }
        assert_eq!(expected, actual);
    }

    /// The entries without an example, by what keeps an example away.
    const WITHOUT_EXAMPLE: &[(&str, &[&str])] = &[
        (
            "a Rust program's own call reports it: a pointer, a type name, a document URI",
            &["JSRS01010", "JSRS01011", "JSRS01018"],
        ),
        ("the input is too large to show", &["JSRS01009"]),
        (
            "the build needs a feature that is off by default",
            &["JSRS03004", "JSRS03042", "JSRS04033"],
        ),
        (
            "generated code reports it at run time, on a value the program gives it",
            &[
                "JSRS03005",
                "JSRS03006",
                "JSRS03007",
                "JSRS03008",
                "JSRS03009",
                "JSRS03010",
            ],
        ),
        (
            "a bug or an environment without Cargo causes it, not the input",
            &["JSRS03033", "JSRS03043", "JSRS03044", "JSRS06019"],
        ),
        (
            "a program that registers custom keywords reports it",
            &["JSRS04018", "JSRS04035", "JSRS04036"],
        ),
        (
            "a hand-written `ToJsonSchema` or a transform causes it, which only a compiled program \
             runs",
            &[
                "JSRS05004",
                "JSRS05010",
                "JSRS05013",
                "JSRS05014",
                "JSRS05015",
                "JSRS05016",
            ],
        ),
        ("its input is bytes that are not text", &["JSRS05018"]),
        (
            "it ends a list of other errors, which are reported with it",
            &["JSRS04046"],
        ),
        ("two crates of different releases cause it", &["JSRS05040"]),
        (
            "a retriever returns it to a program that calls one; a `$ref` reports `unresolvable-ref` \
             with its message",
            &[
                "JSRS06001",
                "JSRS06002",
                "JSRS06003",
                "JSRS06004",
                "JSRS06005",
                "JSRS06006",
                "JSRS06007",
                "JSRS06008",
                "JSRS06009",
            ],
        ),
        (
            "the command line's closing line: the errors above it have their own entries",
            &[
                "JSRS08006",
                "JSRS08007",
                "JSRS08008",
                "JSRS08009",
                "JSRS08010",
            ],
        ),
        (
            "the playground's page reports it, about a browser, a link or a time limit",
            &[
                "JSRS09001",
                "JSRS09002",
                "JSRS09003",
                "JSRS09004",
                "JSRS09005",
                "JSRS09006",
                "JSRS09007",
            ],
        ),
    ];

    /// A new entry needs an example, or a place in [`WITHOUT_EXAMPLE`].
    #[test]
    fn an_entry_has_an_example_unless_it_is_listed_without_one() {
        let mut expected: Vec<&str> = WITHOUT_EXAMPLE
            .iter()
            .flat_map(|(_, codes): &(&str, &[&str])| codes.iter().copied())
            .collect();
        expected.sort_unstable();
        let actual: Vec<&str> = ALL
            .iter()
            .filter(|diagnostic: &&&Diagnostic| diagnostic.example().is_none())
            .map(|diagnostic: &&Diagnostic| diagnostic.code)
            .collect();
        assert_eq!(expected, actual);
    }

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
            "fix": "Use a string of at least `minLength` characters.",
            "example": {
                "kind": "instance",
                "schema": r#"{"minLength": 3}"#,
                "failing": r#""ab""#,
                "fixed": r#""abc""#,
            },
        });
        let actual: serde_json::Value =
            serde_json::to_value(super::MIN_LENGTH).expect("serializes");
        assert_eq!(expected, actual);
    }
}
