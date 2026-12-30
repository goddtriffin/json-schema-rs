//! `jsonschemars validate`. Exit codes, base URIs, several payloads and why: DESIGN.md,
//! *CLI `validate`*.

use super::CliFailure;
use super::documents::{Document, no_verdict, read_documents, registry_builder};
use super::retrieval::{CliRetriever, RefRetrieval};
use super::stderr::{Problem, write_diagnostic};
use super::stdout::write_stdout;
use super::utils::{
    display_schema_path, is_yaml, json_problem, read_payload_from_path, read_payload_from_reader,
};
use super::yaml;
use clap::ArgMatches;
#[cfg(feature = "linear-regex")]
use json_schema_rs::RegexEngine;
use json_schema_rs::diagnostics::{self, HasDiagnostic, Severity};
use json_schema_rs::{
    CoerceTypes, CompiledSchema, CompiledSchemaBuilder, ErrorMessages, InputFormat,
    InstanceSettings, JsonSchemaSettings, Output, OutputFormat, Registry, RemoveAdditional, Schema,
    ValidationError, ValidationResult, best_match, file_uri, schema_value_from_slice,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

/// Exit code when the payload does not conform to the schema.
const EXIT_INVALID: i32 = 1;

/// The compile options from `--regex-engine`, `--regex-size-limit`, `--max-depth`,
/// `--max-errors`, `--error-limit`, `--output`, `--coerce-types`, `--remove-additional` and
/// `--apply-defaults`. The regex options need the `linear-regex` feature; without it, using them
/// is a no-verdict failure.
#[cfg_attr(
    feature = "linear-regex",
    expect(
        clippy::unnecessary_wraps,
        reason = "fails only without the `linear-regex` feature"
    )
)]
pub(crate) fn compile_options(matches: &ArgMatches) -> Result<CompiledSchemaBuilder, CliFailure> {
    // Every format but `flag` reports the annotations of a valid payload.
    let annotations: bool = output_format(matches).is_some_and(|f| f != OutputFormat::Flag);
    let mut builder: CompiledSchemaBuilder = CompiledSchema::builder()
        .max_depth(matches.get_one::<usize>("max-depth").copied())
        .max_errors(matches.get_one::<NonZeroUsize>("max-errors").copied())
        .annotations(annotations)
        .coerce_types(
            match matches
                .get_one::<String>("coerce-types")
                .map(String::as_str)
            {
                Some("scalars") => Some(CoerceTypes::Scalars),
                Some("arrays") => Some(CoerceTypes::Arrays),
                _ => None,
            },
        )
        .remove_additional(
            match matches
                .get_one::<String>("remove-additional")
                .map(String::as_str)
            {
                Some("disallowed") => Some(RemoveAdditional::Disallowed),
                Some("undeclared") => Some(RemoveAdditional::Undeclared),
                _ => None,
            },
        )
        .apply_defaults(matches.get_flag("apply-defaults"));
    if let Some(limit) = matches.get_one::<usize>("error-limit") {
        builder = builder.error_limit(NonZeroUsize::new(*limit));
    }
    let engine: Option<&str> = matches
        .get_one::<String>("regex-engine")
        .map(String::as_str);
    let size_limit: Option<usize> = matches.get_one::<usize>("regex-size-limit").copied();
    #[cfg(feature = "linear-regex")]
    {
        let engine: RegexEngine = match engine {
            Some("linear") => RegexEngine::Linear,
            _ => RegexEngine::Ecma,
        };
        Ok(builder.regex_engine(engine).regex_size_limit(size_limit))
    }
    #[cfg(not(feature = "linear-regex"))]
    {
        if engine == Some("linear") || size_limit.is_some() {
            return Err(no_verdict(Problem::new(
                diagnostics::INVALID_OPTION_VALUE,
                "--regex-engine linear and --regex-size-limit need jsonschemars built with the `linear-regex` feature",
            )));
        }
        Ok(builder)
    }
}

/// How `validate` reports its verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Report<'a> {
    /// One line per error on stderr, without the payload's values when `masked` (`--masked`),
    /// with the templates of `messages` (`--messages`), and only the most relevant error of each
    /// payload when `best_match` (`--best-match`); with `rewrite` (`--coerce-types`,
    /// `--remove-additional` or `--apply-defaults`), the payload as they changed it on stdout
    /// when it conforms.
    Lines {
        masked: bool,
        messages: Option<&'a ErrorMessages>,
        best_match: bool,
        rewrite: bool,
    },
    /// The output format `--output` names, on stdout, leaving out conforming payloads when
    /// `errors_only` (`--errors-only`).
    Output {
        format: OutputFormat,
        errors_only: bool,
    },
}

/// How `--output`, `--errors-only`, `--masked`, `--messages` (read into `messages`),
/// `--best-match`, `--coerce-types`, `--remove-additional` and `--apply-defaults` ask the
/// verdicts to be reported.
pub(crate) fn report<'a>(matches: &ArgMatches, messages: Option<&'a ErrorMessages>) -> Report<'a> {
    match output_format(matches) {
        Some(format) => Report::Output {
            format,
            errors_only: matches.get_flag("errors-only"),
        },
        None => Report::Lines {
            masked: matches.get_flag("masked"),
            messages,
            best_match: matches.get_flag("best-match"),
            rewrite: matches.contains_id("coerce-types")
                || matches.contains_id("remove-additional")
                || matches.get_flag("apply-defaults"),
        },
    }
}

/// The message templates of the `--messages` file, if any (YAML 1.2 when it ends in `.yaml` or
/// `.yml`). Each problem with the file is an `error:` line, and then there is no verdict.
pub(crate) fn error_messages(matches: &ArgMatches) -> Result<Option<ErrorMessages>, CliFailure> {
    let Some(path) = matches.get_one::<PathBuf>("messages").map(PathBuf::as_path) else {
        return Ok(None);
    };
    let problems: Vec<Problem> = match read_messages(path) {
        Ok(templates) => match ErrorMessages::try_from(&templates) {
            Ok(messages) => return Ok(Some(messages)),
            Err(errors) => Problem::each(&errors),
        },
        Err(problem) => vec![problem],
    };
    let prefix: String = format!("{}: ", display_schema_path(path));
    for problem in &problems {
        problem.write_error(&prefix);
    }
    Err(no_verdict(Problem::new(
        diagnostics::INVALID_ERROR_MESSAGES,
        format!("--messages failed with {} error(s)", problems.len()),
    )))
}

/// Reads the `--messages` file. A repeated key is an error, as in a schema.
fn read_messages(path: &Path) -> Result<Value, Problem> {
    let bytes: Vec<u8> = std::fs::read(path).map_err(|e| {
        Problem::new(
            diagnostics::READ_FAILED,
            format!("failed to open messages file: {e}"),
        )
    })?;
    if is_yaml(path) {
        yaml::from_slice(&bytes).map_err(|e| {
            Problem::new(
                diagnostics::INVALID_YAML,
                format!("invalid YAML messages: {e}"),
            )
        })
    } else {
        schema_value_from_slice(&bytes).map_err(|e| json_problem("messages", &e))
    }
}

/// The format `--output` names, if any.
fn output_format(matches: &ArgMatches) -> Option<OutputFormat> {
    matches
        .get_one::<String>("output")
        .map(|format| match format.as_str() {
            "flag" => OutputFormat::Flag,
            "basic" => OutputFormat::Basic,
            "detailed" => OutputFormat::Detailed,
            _ => OutputFormat::Verbose,
        })
}

/// The files `validate` reads: the schema (`None`: each payload's `$schema` names it), the
/// payloads (none: one from stdin), how their text is read, and the resources.
pub(crate) struct Inputs<'a> {
    pub(crate) schema: Option<&'a Path>,
    pub(crate) payloads: &'a [PathBuf],
    pub(crate) payload_settings: &'a InstanceSettings,
    pub(crate) resources: &'a [PathBuf],
}

/// A payload read from the command line.
struct Payload {
    /// The `file:` URI a relative `$schema` in it resolves against.
    base_uri: Option<String>,
    value: Value,
}

/// What became of one payload.
enum Verdict {
    /// No verdict: the `schema error:` lines that say why, and a summary.
    None {
        problems: Vec<Problem>,
        summary: Problem,
    },
    /// Validated, for [`Report::Lines`].
    Result(ValidationResult),
    /// Evaluated, for [`Report::Output`].
    Output(Output),
}

pub(crate) fn run_validate(
    inputs: &Inputs<'_>,
    schema_settings: &JsonSchemaSettings,
    retrieval: &RefRetrieval,
    compile: &CompiledSchemaBuilder,
    report: Report<'_>,
) -> Result<(), CliFailure> {
    if inputs.payloads.len() > 1 && matches!(report, Report::Lines { rewrite: true, .. }) {
        return Err(no_verdict(Problem::new(
            diagnostics::USAGE,
            "--coerce-types, --remove-additional and --apply-defaults validate one payload, and print it as they changed it",
        )));
    }
    if inputs.schema.is_none() && schema_settings.input_format == InputFormat::OpenApi {
        // A payload's `$schema` names a document the registry loads, which is JSON Schema.
        return Err(no_verdict(Problem::new(
            diagnostics::USAGE,
            "--jss-input-format openapi needs --schema: the OpenAPI document to validate against",
        )));
    }
    let (schema, resources): (Option<Document>, Vec<Document>) =
        read_documents(inputs.schema, inputs.resources, schema_settings)?;
    let retriever: CliRetriever = CliRetriever::new(retrieval).map_err(no_verdict)?;
    let mut payloads: Vec<Result<Payload, Problem>> = if inputs.payloads.is_empty() {
        vec![
            read_payload_from_reader(io::stdin(), inputs.payload_settings).map(|value| Payload {
                base_uri: stdin_base_uri(),
                value,
            }),
        ]
    } else {
        inputs
            .payloads
            .iter()
            .map(|path| read_payload(path, inputs.payload_settings))
            .collect()
    };
    // Payloads that share a schema share its registry and compiled schema: (schema, its base URI)
    // → the payloads' indices.
    let mut groups: BTreeMap<(Option<String>, Option<String>), Vec<usize>> = BTreeMap::new();
    let mut verdicts: Vec<Option<Verdict>> = payloads.iter().map(|_| None).collect();
    for (index, payload) in payloads.iter().enumerate() {
        let key: Result<(Option<String>, Option<String>), Problem> = match payload {
            Err(e) => Err(e.clone()),
            Ok(_) if schema.is_some() => Ok((None, None)),
            Ok(payload) => {
                instance_schema(payload).map(|(reference, base)| (Some(reference), base))
            }
        };
        match key {
            Ok(key) => groups.entry(key).or_default().push(index),
            Err(summary) => {
                verdicts[index] = Some(Verdict::None {
                    problems: Vec::new(),
                    summary,
                });
            }
        }
    }
    let documents: Documents<'_> = Documents {
        schema: schema.as_ref(),
        resources: &resources,
        retriever: &retriever,
        settings: schema_settings,
        compile,
    };
    for ((reference, base_uri), indices) in groups {
        let compiled: Result<CompiledSchema, Vec<Problem>> =
            documents.compile(reference.as_deref(), base_uri.as_deref());
        for index in indices {
            let payload: &mut Payload = payloads[index]
                .as_mut()
                .expect("only payloads that were read are grouped");
            verdicts[index] = Some(judge(&compiled, payload, report));
        }
    }
    let named: Vec<(String, Option<Value>, Verdict)> = payloads
        .into_iter()
        .zip(verdicts)
        .zip(names(inputs.payloads))
        .map(|((payload, verdict), name)| {
            let value: Option<Value> = payload.ok().map(|p| p.value);
            (name, value, verdict.expect("every payload gets a verdict"))
        })
        .collect();
    print_verdicts(named, report)
}

/// What every payload's schema is compiled from.
struct Documents<'a> {
    /// The `--schema` document, if any.
    schema: Option<&'a Document>,
    resources: &'a [Document],
    retriever: &'a CliRetriever,
    settings: &'a JsonSchemaSettings,
    compile: &'a CompiledSchemaBuilder,
}

impl Documents<'_> {
    /// Compiles the `--schema` document or, without one, the schema `reference` (a payload's
    /// `$schema`) names, resolved against `base_uri`: one `schema error:` line per problem.
    fn compile(
        &self,
        reference: Option<&str>,
        base_uri: Option<&str>,
    ) -> Result<CompiledSchema, Vec<Problem>> {
        let wrapper: Schema;
        let (root, base_uri): (&Schema, Option<&str>) = match (self.schema, reference) {
            (Some(schema), _) => (&schema.schema, schema.uri.as_deref()),
            (None, Some(reference)) => {
                wrapper = Schema::new_from_serde_value(
                    &serde_json::json!({ "$ref": reference }),
                    self.settings,
                )
                .map_err(|errors| schema_error_lines(errors.iter()))?;
                (&wrapper, base_uri)
            }
            (None, None) => unreachable!("a payload without --schema is keyed by its $schema"),
        };
        let registry: Registry<'_> = registry_builder(
            base_uri,
            self.resources,
            self.retriever.clone(),
            self.settings,
        )
        .build(root)
        .map_err(|errors| schema_error_lines(errors.iter()))?;
        self.compile
            .build(&registry)
            .map_err(|errors| schema_error_lines(errors.iter()))
    }
}

/// Validates or evaluates one payload against its compiled schema, as `report` asks.
fn judge(
    compiled: &Result<CompiledSchema, Vec<Problem>>,
    payload: &mut Payload,
    report: Report<'_>,
) -> Verdict {
    match compiled {
        Err(problems) => Verdict::None {
            problems: problems.clone(),
            summary: Problem::new(
                diagnostics::SCHEMA_UNUSABLE,
                format!("the schema cannot be used: {} problem(s)", problems.len()),
            ),
        },
        Ok(compiled) => match report {
            Report::Output { format, .. } => {
                Verdict::Output(compiled.evaluate(&payload.value, format))
            }
            Report::Lines { rewrite: true, .. } => {
                Verdict::Result(compiled.validate_mut(&mut payload.value))
            }
            Report::Lines { .. } => Verdict::Result(compiled.validate(&payload.value)),
        },
    }
}

/// Each payload's name in messages: its path, or `stdin` when there are none.
fn names(paths: &[PathBuf]) -> Vec<String> {
    if paths.is_empty() {
        vec!["stdin".to_string()]
    } else {
        paths.iter().map(|p| p.display().to_string()).collect()
    }
}

/// Reads a payload file, with the `file:` URI its `$schema` resolves against.
fn read_payload(path: &Path, settings: &InstanceSettings) -> Result<Payload, Problem> {
    let value: Value = read_payload_from_path(path, settings)?;
    let base_uri: Option<String> = path.canonicalize().ok().and_then(|p| file_uri(&p));
    Ok(Payload { base_uri, value })
}

/// The URI a relative `$schema` in a payload on stdin resolves against: the current directory's.
fn stdin_base_uri() -> Option<String> {
    let directory: PathBuf = std::env::current_dir().ok()?;
    file_uri(&directory).map(|uri| format!("{}/", uri.trim_end_matches('/')))
}

/// The schema a payload names with its `$schema` property, and the base URI it resolves against
/// (`None` when it is an absolute URI, so payloads in different directories share it).
fn instance_schema(payload: &Payload) -> Result<(String, Option<String>), Problem> {
    let Some(reference) = payload.value.get("$schema").and_then(Value::as_str) else {
        return Err(Problem::new(
            diagnostics::PAYLOAD_WITHOUT_SCHEMA,
            "the payload has no `$schema` property naming its schema; pass one with --schema",
        ));
    };
    let base_uri: Option<String> = if has_scheme(reference) {
        None
    } else {
        payload.base_uri.clone()
    };
    Ok((reference.to_string(), base_uri))
}

/// Whether a URI reference starts with a scheme (RFC 3986 §3.1), so it resolves to itself.
fn has_scheme(reference: &str) -> bool {
    reference.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Each problem with the schema, its message after `schema: `.
fn schema_error_lines<'p, P: HasDiagnostic + std::fmt::Display + 'p>(
    problems: impl IntoIterator<Item = &'p P>,
) -> Vec<Problem> {
    problems
        .into_iter()
        .flat_map(Problem::all)
        .map(|problem: Problem| problem.prefixed("schema"))
        .collect()
}

/// One payload's output, when several are printed as an array.
#[derive(Serialize)]
struct Record {
    /// The payload's path.
    instance: String,
    output: Output,
}

/// Prints every payload's verdict in the order the payloads were given, and fails with `2` when
/// a payload got no verdict, else with `1` when one does not conform.
fn print_verdicts(
    verdicts: Vec<(String, Option<Value>, Verdict)>,
    report: Report<'_>,
) -> Result<(), CliFailure> {
    let several: bool = verdicts.len() > 1;
    let prefix = |name: &str| {
        if several {
            format!("{name}: ")
        } else {
            String::new()
        }
    };
    let mut no_verdict_count: usize = 0;
    let mut invalid: usize = 0;
    let mut error_count: usize = 0;
    let mut records: Vec<Record> = Vec::new();
    // The one payload's reason for no verdict, the failure's problem.
    let mut last_summary: Option<Problem> = None;
    for (name, value, verdict) in verdicts {
        match verdict {
            Verdict::None { problems, summary } => {
                for problem in &problems {
                    problem.write_error(&prefix(&name));
                }
                if several {
                    summary.write_error(&format!("{name}: "));
                }
                last_summary = Some(summary);
                no_verdict_count += 1;
            }
            Verdict::Result(Ok(())) => {
                if let (Report::Lines { rewrite: true, .. }, Some(value)) = (report, value) {
                    print_payload(&value)?;
                }
            }
            Verdict::Result(Err(errors)) => {
                invalid += 1;
                error_count += errors.len();
                print_errors(&prefix(&name), &errors, report);
            }
            Verdict::Output(output) => {
                let valid: bool = output.is_valid();
                if !valid {
                    invalid += 1;
                }
                if valid
                    && matches!(
                        report,
                        Report::Output {
                            errors_only: true,
                            ..
                        }
                    )
                {
                    continue;
                }
                records.push(Record {
                    instance: name,
                    output,
                });
            }
        }
    }
    if matches!(report, Report::Output { .. }) {
        print_records(records, several)?;
    }
    if no_verdict_count > 0 {
        return Err(no_verdict(match last_summary {
            Some(summary) if !several => summary,
            _ => Problem::new(
                diagnostics::INPUT_FAILED,
                format!("{no_verdict_count} payload(s) could not be validated"),
            ),
        }));
    }
    if invalid == 0 {
        return Ok(());
    }
    let message: String = match (report, several) {
        (Report::Output { .. }, false) => "validation failed".to_string(),
        (Report::Output { .. }, true) => format!("{invalid} payload(s) failed validation"),
        (Report::Lines { .. }, false) => format!("validation failed with {error_count} error(s)"),
        (Report::Lines { .. }, true) => {
            format!("{invalid} payload(s) failed validation with {error_count} error(s)")
        }
    };
    Err(CliFailure {
        problem: Problem::new(diagnostics::PAYLOADS_INVALID, message),
        exit_code: EXIT_INVALID,
    })
}

/// Prints a payload's errors, one line each after `prefix`, as `report` asks: only the best match
/// with `--best-match`, without the payload's values with `--masked`, with the `--messages`
/// templates.
fn print_errors(prefix: &str, errors: &[ValidationError], report: Report<'_>) {
    let Report::Lines {
        masked,
        messages,
        best_match: best,
        ..
    } = report
    else {
        return;
    };
    let shown: &[ValidationError] = if best {
        best_match(errors).map_or(&[], std::slice::from_ref)
    } else {
        errors
    };
    for e in shown {
        let diagnostic: &'static diagnostics::Diagnostic = e.diagnostic();
        if masked {
            write_diagnostic(
                Severity::Error,
                diagnostic,
                format_args!("{prefix}{}", e.masked()),
            );
        } else if let Some(messages) = messages {
            write_diagnostic(
                Severity::Error,
                diagnostic,
                format_args!("{prefix}{}", e.with_messages(messages)),
            );
        } else {
            write_diagnostic(Severity::Error, diagnostic, format_args!("{prefix}{e}"));
        }
    }
}

/// Prints the payload as `--coerce-types`, `--remove-additional` and `--apply-defaults`
/// changed it.
fn print_payload(value: &Value) -> Result<(), CliFailure> {
    let mut json: String = serde_json::to_string_pretty(value)
        .map_err(|e| write_failed(format!("failed to serialize the payload: {e}")))?;
    json.push('\n');
    write_stdout(&json)
        .map_err(|e| write_failed(format!("failed to write the payload to stdout: {e}")))
}

/// Output that could not be made or written: no verdict is shown.
fn write_failed(message: String) -> CliFailure {
    no_verdict(Problem::new(diagnostics::WRITE_FAILED, message))
}

/// Prints the `--output` records: the one payload's output, or an array of every record.
fn print_records(mut records: Vec<Record>, several: bool) -> Result<(), CliFailure> {
    let json: Option<Result<String, serde_json::Error>> = if several {
        Some(serde_json::to_string_pretty(&records))
    } else {
        records
            .pop()
            .map(|record| serde_json::to_string_pretty(&record.output))
    };
    if let Some(json) = json {
        let mut json: String =
            json.map_err(|e| write_failed(format!("failed to serialize the output: {e}")))?;
        json.push('\n');
        write_stdout(&json)
            .map_err(|e| write_failed(format!("failed to write the output to stdout: {e}")))?;
    }
    Ok(())
}
