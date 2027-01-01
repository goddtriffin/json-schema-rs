//! `jsonschemars generate json-schema`: the JSON Schema of a Rust file's root type, as
//! `#[derive(ToJsonSchema)]` describes it ([`rust_to_json_schema`]).

use super::CliFailure;
use super::stderr::{remember, write_stderr_line};
use super::stdout::write_stdout;
use super::utils::display_schema_path;
use clap::{Arg, ArgMatches};
use json_schema_rs::diagnostics::{self, Diagnostic, HasDiagnostic};
use json_schema_rs::transform::{RemoveRefSiblings, ReplaceBoolSchemas, ReplaceConstValue};
use json_schema_rs::{
    AdditionalProperties, Contract, FromRust, FromRustError, FromRustOptions, MetaSchema,
    NumberFormats, ReverseCodeGenSettings, RustSource, SourceDiagnostic, SourceSpan, TargetDialect,
    ValidationAttributes, rust_to_json_schema,
};
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;
use unicode_width::UnicodeWidthStr as _;

/// `--rcgs-dialect` values, paired with the dialect each selects.
const DIALECTS: [(&str, TargetDialect); 12] = [
    ("draft-00", TargetDialect::Draft00),
    ("draft-01", TargetDialect::Draft01),
    ("draft-02", TargetDialect::Draft02),
    ("draft-03", TargetDialect::Draft03),
    ("draft-04", TargetDialect::Draft04),
    ("draft-05", TargetDialect::Draft05),
    ("draft-06", TargetDialect::Draft06),
    ("draft-07", TargetDialect::Draft07),
    ("2019-09", TargetDialect::Draft201909),
    ("2020-12", TargetDialect::Draft202012),
    ("openapi-3.0", TargetDialect::OpenApi30),
    ("openapi-3.1", TargetDialect::OpenApi31),
];

/// `--rcgs-transform` values: the built-in transforms that take no parameters.
const TRANSFORMS: [&str; 3] = [
    "remove-ref-siblings",
    "replace-bool-schemas",
    "replace-const-value",
];

/// Whether the `generate` argument `id` belongs to `generate json-schema` only.
pub(crate) fn is_reverse_arg(id: &str) -> bool {
    id == "root" || id.starts_with("rcgs-")
}

/// `--root` and the Reverse Codegen Settings (`rcgs-`) arguments of `generate json-schema`.
pub(crate) fn reverse_args() -> [Arg; 11] {
    [
        Arg::new("root")
            .long("root")
            .value_name("TYPE")
            .help("json-schema: the root type, as Rust writes it in the file (`Page<User>`, `shapes::Circle`) (default: `type Root = ...;` when the file has one, else the first type deriving ToJsonSchema without generic parameters)"),
        Arg::new("rcgs-dialect")
            .long("rcgs-dialect")
            .value_name("DIALECT")
            .value_parser(DIALECTS.map(|(name, _)| name))
            .help("Reverse Codegen Settings: the dialect to write: any JSON Schema draft ever released, or OpenAPI; draft-05 names draft-04 in $schema, as draft 5 published no metaschema (default: 2020-12)"),
        Arg::new("rcgs-definitions-path")
            .long("rcgs-definitions-path")
            .value_name("POINTER")
            .help("Reverse Codegen Settings: a JSON Pointer to the root's definitions; every $ref to one is written to match (default: /$defs for 2019-09 and later, /definitions for drafts 00 to 07, /components/schemas for OpenAPI)"),
        Arg::new("rcgs-inline-subschemas")
            .long("rcgs-inline-subschemas")
            .action(clap::ArgAction::SetTrue)
            .help("Reverse Codegen Settings: write each named type's schema where it is used instead of in the definitions; a type that refers back to itself, or has an $id, keeps its definition (default: off)"),
        Arg::new("rcgs-meta-schema")
            .long("rcgs-meta-schema")
            .value_name("URI")
            .help("Reverse Codegen Settings: what the root $schema says: follow-dialect (the dialect's metaschema; none for OpenAPI), omit, or an absolute URI (default: follow-dialect)"),
        Arg::new("rcgs-number-formats")
            .long("rcgs-number-formats")
            .value_name("FORMATS")
            .value_parser(["openapi", "schemars"])
            .help("Reverse Codegen Settings: the `format` number types carry: openapi (int32, int64, float, double) or schemars (int8 .. uint64, float, double) (default: none)"),
        Arg::new("rcgs-untagged-enum-variant-titles")
            .long("rcgs-untagged-enum-variant-titles")
            .action(clap::ArgAction::SetTrue)
            .help("Reverse Codegen Settings: give each branch of an untagged enum its variant's serde name as title; a branch that has a title keeps it (default: off)"),
        Arg::new("rcgs-additional-properties")
            .long("rcgs-additional-properties")
            .value_name("POLICY")
            .value_parser(["deny"])
            .help("Reverse Codegen Settings: whether the objects of structs and struct variants accept unknown keys: deny (they reject them, as if each type had #[serde(deny_unknown_fields)]) (default: as serde reads each type)"),
        Arg::new("rcgs-contract")
            .long("rcgs-contract")
            .value_name("CONTRACT")
            .value_parser(["deserialize", "serialize"])
            .help("Reverse Codegen Settings: which side of serde the schema describes: deserialize (the values each type reads) or serialize (the values it writes) (default: deserialize)"),
        Arg::new("rcgs-validation-attributes")
            .long("rcgs-validation-attributes")
            .value_name("USE")
            .value_parser(["read"])
            .help("Reverse Codegen Settings: what the #[validate(...)] and #[garde(...)] rules of the validator and garde crates do: read (each becomes the constraint that says the same, or a looser one) (default: they are ignored)"),
        Arg::new("rcgs-transform")
            .long("rcgs-transform")
            .value_name("TRANSFORM")
            .value_parser(TRANSFORMS)
            .action(clap::ArgAction::Append)
            .help("Reverse Codegen Settings: rewrite the finished schema, once per flag, in order: remove-ref-siblings (a $ref with siblings into its own allOf entry), replace-bool-schemas (true / false as {} / {\"not\": {}}) or replace-const-value (const as a one-value enum) (default: none)"),
    ]
}

/// The Reverse Codegen Settings the `rcgs-` arguments give.
fn reverse_settings(matches: &ArgMatches) -> ReverseCodeGenSettings {
    let mut builder = ReverseCodeGenSettings::builder();
    if let Some(name) = matches.get_one::<String>("rcgs-dialect")
        && let Some((_, dialect)) = DIALECTS.iter().find(|(n, _)| n == name)
    {
        builder = builder.dialect(*dialect);
    }
    if let Some(path) = matches.get_one::<String>("rcgs-definitions-path") {
        builder = builder.definitions_path(path.as_str());
    }
    builder = builder.inline_subschemas(matches.get_flag("rcgs-inline-subschemas"));
    if let Some(meta) = matches.get_one::<String>("rcgs-meta-schema") {
        builder = builder.meta_schema(match meta.as_str() {
            "follow-dialect" => MetaSchema::FollowDialect,
            "omit" => MetaSchema::Omit,
            uri => MetaSchema::Uri(uri.to_owned()),
        });
    }
    match matches
        .get_one::<String>("rcgs-number-formats")
        .map(String::as_str)
    {
        Some("openapi") => builder = builder.number_formats(NumberFormats::OpenApi),
        Some("schemars") => builder = builder.number_formats(NumberFormats::Schemars),
        _ => {}
    }
    builder =
        builder.untagged_enum_variant_titles(matches.get_flag("rcgs-untagged-enum-variant-titles"));
    if matches.contains_id("rcgs-validation-attributes") {
        builder = builder.validation_attributes(ValidationAttributes::Read);
    }
    if matches.contains_id("rcgs-additional-properties") {
        builder = builder.additional_properties(AdditionalProperties::Deny);
    }
    match matches
        .get_one::<String>("rcgs-contract")
        .map(String::as_str)
    {
        Some("deserialize") => builder = builder.contract(Contract::Deserialize),
        Some("serialize") => builder = builder.contract(Contract::Serialize),
        _ => {}
    }
    for name in matches
        .get_many::<String>("rcgs-transform")
        .into_iter()
        .flatten()
    {
        builder = match name.as_str() {
            "remove-ref-siblings" => builder.transform(RemoveRefSiblings),
            "replace-bool-schemas" => builder.transform(ReplaceBoolSchemas::default()),
            _ => builder.transform(ReplaceConstValue),
        };
    }
    builder.build()
}

/// Runs `generate json-schema` with the `generate` command's matches.
pub(crate) fn run_reverse(matches: &ArgMatches) -> Result<(), CliFailure> {
    // The `generate rust` arguments mean nothing here: refuse them rather than ignore them.
    let mut foreign: Vec<String> = matches
        .ids()
        .map(clap::Id::as_str)
        .filter(|id| !matches!(*id, "lang" | "inputs" | "output") && !is_reverse_arg(id))
        .filter(|id| matches.value_source(id) == Some(clap::parser::ValueSource::CommandLine))
        .map(|id| format!("--{id}"))
        .collect();
    foreign.sort();
    if !foreign.is_empty() {
        return Err(CliFailure::usage(format!(
            "{} {} to `generate rust` only; `generate json-schema` takes --root, --output and the --rcgs-* settings",
            foreign.join(", "),
            if foreign.len() == 1 {
                "applies"
            } else {
                "apply"
            }
        )));
    }
    let inputs: Vec<&std::path::PathBuf> = matches
        .get_many::<std::path::PathBuf>("inputs")
        .map_or_default(Iterator::collect);
    let [input] = inputs.as_slice() else {
        return Err(CliFailure::usage(format!(
            "`generate json-schema` reads one Rust file (or \"-\" for stdin), not {}",
            inputs.len()
        )));
    };
    let root: Option<&str> = matches.get_one::<String>("root").map(String::as_str);
    let output: Option<&Path> = matches
        .get_one::<std::path::PathBuf>("output")
        .map(std::path::PathBuf::as_path);
    generate_json_schema(input, root, output, reverse_settings(matches))
}

/// Reads `input` (`-` is stdin), builds its root's schema and writes it to `output` or stdout.
fn generate_json_schema(
    input: &Path,
    root: Option<&str>,
    output: Option<&Path>,
    settings: ReverseCodeGenSettings,
) -> Result<(), CliFailure> {
    let name: String = display_schema_path(input);
    let bytes: Vec<u8> = if input.as_os_str() == "-" {
        let mut bytes: Vec<u8> = Vec::new();
        std::io::stdin().read_to_end(&mut bytes).map_err(|e| {
            CliFailure::new(
                diagnostics::READ_FAILED,
                format!("failed to read stdin: {e}"),
            )
        })?;
        bytes
    } else {
        std::fs::read(input).map_err(|e| {
            CliFailure::new(
                diagnostics::READ_FAILED,
                format!("failed to read {name}: {e}"),
            )
        })?
    };
    let source: RustSource<'_> =
        RustSource::from_utf8(&bytes).map_err(|diagnostic: SourceDiagnostic| {
            let place: String = diagnostic.span.as_ref().map_or_else(
                || name.clone(),
                |SourceSpan { start, .. }: &SourceSpan| {
                    format!("{name}:{}:{}", start.line, start.column)
                },
            );
            CliFailure::new(
                diagnostic.diagnostic(),
                format!("{place}: {}", diagnostic.message),
            )
        })?;
    let text: &str = source.text;
    let options: FromRustOptions<'_> = FromRustOptions { root, settings };
    let shown = |level: &str, diagnostics: &[SourceDiagnostic]| {
        if !diagnostics.is_empty() {
            Source::new(&name, text, root.is_some()).write(level, diagnostics);
        }
    };
    let generated: FromRust =
        rust_to_json_schema(&source, &options).map_err(|error: FromRustError| {
            shown("warning", &error.warnings);
            let errors: Vec<SourceDiagnostic> = error.shown().cloned().collect();
            shown("error", &errors);
            CliFailure::new(
                diagnostics::GENERATION_FAILED,
                format!("no schema written: {} in {name}", count(errors.len())),
            )
        })?;
    shown("warning", &generated.warnings);
    let schema = generated.into_schema().map_err(|error: FromRustError| {
        // The generator's errors name the root themselves.
        Source::new(&name, text, false).write("error", &error.diagnostics);
        CliFailure::new(
            diagnostics::GENERATION_FAILED,
            format!(
                "no schema written: {} in {name}",
                count(error.diagnostics.len())
            ),
        )
    })?;
    let mut json: String = serde_json::to_string_pretty(&schema.to_value()).map_err(|e| {
        CliFailure::new(
            diagnostics::SCHEMA_SERIALIZE_FAILED,
            format!("failed to serialize the schema: {e}"),
        )
    })?;
    json.push('\n');
    if let Some(path) = output {
        std::fs::write(path, json).map_err(|e| {
            CliFailure::new(
                diagnostics::WRITE_FAILED,
                format!("failed to write {}: {e}", path.display()),
            )
        })
    } else {
        write_stdout(&json).map_err(|e| {
            CliFailure::new(
                diagnostics::WRITE_FAILED,
                format!("failed to write the schema to stdout: {e}"),
            )
        })
    }
}

/// `1 error` or `N errors`.
fn count(n: usize) -> String {
    if n == 1 {
        "1 error".to_owned()
    } else {
        format!("{n} errors")
    }
}

/// The longest line of source shown under a diagnostic, in bytes. A longer one (a generated file
/// on one line) would fill the terminal once per diagnostic.
const SHOWN_LINE: usize = 1000;

/// The file diagnostics are about.
struct Source<'t> {
    name: &'t str,
    /// The lines of the text, after its byte order mark.
    lines: Vec<&'t str>,
    /// Whether `--root` gave the root, which is then what a diagnostic without a place is about.
    root_option: bool,
}

impl<'t> Source<'t> {
    fn new(name: &'t str, text: &'t str, root_option: bool) -> Self {
        let text: &str = text.strip_prefix('\u{feff}').unwrap_or(text);
        Self {
            name,
            lines: text.lines().collect(),
            root_option,
        }
    }

    /// Writes each of `diagnostics` to stderr with a blank line after it, as rustc writes them.
    fn write(&self, level: &str, diagnostics: &[SourceDiagnostic]) {
        for diagnostic in diagnostics {
            remember(diagnostic.diagnostic());
            write_stderr_line(format_args!("{}\n", self.render(level, diagnostic)));
        }
    }

    /// One diagnostic as rustc writes it: the `error[CODE] name: path:line:col: message` line,
    /// the source line with the span underlined, and the help. Without a place in the text: the
    /// `error[CODE] name: path: message` line (`--root` for the path of a root given by the
    /// option) and the help. `level` is the first word.
    ///
    /// ```text
    /// error[JSRS05022] schema-function: model.rs:4:19: `schema_with` calls a Rust function, which only compiled code can run
    ///   |
    /// 4 |     #[json_schema(schema_with = "money_schema")]
    ///   |                   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    ///   = help: ...
    /// ```
    fn render(&self, level: &str, diagnostic: &SourceDiagnostic) -> String {
        let name: &str = self.name;
        let message: &str = &diagnostic.message;
        let entry: &Diagnostic = diagnostic.diagnostic();
        let level: String = format!("{level}[{}] {}", entry.code, entry.name);
        let mut pad: String = " ".to_owned();
        let mut out: String = match &diagnostic.span {
            None if self.root_option => format!("{level}: --root: {message}"),
            None => format!("{level}: {name}: {message}"),
            Some(span) => {
                let SourceSpan { start, end, .. } = span;
                let mut out: String =
                    format!("{level}: {name}:{}:{}: {message}", start.line, start.column);
                let line: &str = self
                    .lines
                    .get(start.line.saturating_sub(1))
                    .copied()
                    .unwrap_or_default();
                if line.len() <= SHOWN_LINE {
                    pad = " ".repeat(start.line.to_string().len());
                    let first: usize = start.column.saturating_sub(1);
                    let last: usize = if end.line == start.line {
                        end.column.saturating_sub(1)
                    } else {
                        usize::MAX
                    };
                    let before: String = line.chars().take(first).collect();
                    let spanned: String = line
                        .chars()
                        .skip(first)
                        .take(last.saturating_sub(first))
                        .collect();
                    let _ = write!(
                        out,
                        "\n{pad} |\n{} | {}\n{pad} | {}{}",
                        start.line,
                        tabs_as_spaces(line).trim_end(),
                        " ".repeat(tabs_as_spaces(&before).width()),
                        "^".repeat(tabs_as_spaces(&spanned).width().max(1))
                    );
                }
                out
            }
        };
        if let Some(help) = &diagnostic.help {
            let _ = write!(out, "\n{pad} = help: {help}");
        }
        out
    }
}

/// `text` with 4 spaces for a tab, as rustc shows one, so the carets stay under their text.
fn tabs_as_spaces(text: &str) -> String {
    text.replace('\t', "    ")
}

#[cfg(test)]
mod tests {
    use super::{SHOWN_LINE, Source};
    use json_schema_rs::{FromRustOptions, RustSource, SourceDiagnostic, rust_to_json_schema};

    /// The first diagnostic of `text`, rendered.
    fn rendered(text: &str) -> String {
        Source::new("a.rs", text, false).render("error", &diagnostics(text)[0])
    }

    fn diagnostics(text: &str) -> Vec<SourceDiagnostic> {
        rust_to_json_schema(&RustSource::new(text), &FromRustOptions::default())
            .expect_err("the source has a problem")
            .diagnostics
    }

    #[test]
    fn render_underlines_the_span_under_a_tab_indent() {
        let text: &str = "#[derive(ToJsonSchema)]\nstruct A {\n\tx: other::Money,\n}\n";
        let diagnostic: &SourceDiagnostic = &diagnostics(text)[0];
        let rendered: String = rendered(text);
        let lines: Vec<&str> = rendered.lines().collect();
        assert!(
            lines[0].starts_with("error[JSRS05019] unknown-rust-type: a.rs:3:"),
            "{rendered}"
        );
        assert_eq!("  |", lines[1], "{rendered}");
        assert_eq!("3 |     x: other::Money,", lines[2], "{rendered}");
        let caret: &str = lines[3];
        let column: usize = diagnostic
            .span
            .as_ref()
            .expect("a place in the text")
            .start
            .column;
        // The tab before the span is 4 wide, so the carets start 3 later than the column.
        assert_eq!(
            format!("  | {}^", " ".repeat(column - 1 + 3)),
            caret[..=caret.find('^').expect("carets")],
            "{rendered}"
        );
        assert!(
            lines.iter().any(|line| line.starts_with("  = help: ")),
            "{rendered}"
        );
    }

    #[test]
    fn render_without_a_place_in_the_text_shows_no_source_line() {
        let text: &str = "struct A;";
        let expected: &str = "error[JSRS05020] missing-derive: a.rs: no type derives `ToJsonSchema`, so there is no root\n  \
                              = help: add `#[derive(ToJsonSchema)]` to a struct or enum, or \
                              `type Root = ...;`";
        let actual: String = rendered(text);
        assert_eq!(expected, actual);
    }

    #[test]
    fn render_names_the_root_option_for_a_root_that_is_not_there() {
        let text: &str = "#[derive(ToJsonSchema)]\nstruct A;";
        let options: FromRustOptions<'_> = FromRustOptions {
            root: Some("B"),
            ..FromRustOptions::default()
        };
        let diagnostics: Vec<SourceDiagnostic> =
            rust_to_json_schema(&RustSource::new(text), &options)
                .expect_err("there is no `B`")
                .diagnostics;
        let expected: &str = "error[JSRS05019] unknown-rust-type: --root: cannot find `B`: only this file's types and the types \
                              json-schema-rs maps are known here\n  = help: the root can be `A`";
        let actual: String = Source::new("a.rs", text, true).render("error", &diagnostics[0]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn render_puts_the_carets_under_text_after_wide_characters() {
        let text: &str = "#[derive(ToJsonSchema)]\nstruct A {\n    /* \u{6f22}\u{5b57} \u{1f980} e\u{301} */ x: Nope,\n}\n";
        let rendered: String = rendered(text);
        // Two CJK characters and an emoji take 2 columns each; the combining accent none.
        let expected: String = format!("  | {}^^^^", " ".repeat(23));
        let actual: &str = rendered.lines().nth(3).expect("carets");
        assert_eq!(expected, actual, "{rendered}");
    }

    #[test]
    fn render_leaves_out_a_line_too_long_to_show() {
        let text: String = format!(
            "#[derive(ToJsonSchema)] struct A {{ /*{}*/ x: Nope }}",
            "-".repeat(SHOWN_LINE)
        );
        let actual: String = rendered(&text);
        assert!(!actual.contains("---"), "{actual}");
        assert!(actual.contains(" = help: "), "{actual}");
    }
}
