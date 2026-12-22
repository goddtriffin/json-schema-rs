//! `jsonschemars lint`: reports likely mistakes in schema documents (the library's
//! `json_schema_rs::lint`), without validating anything. Why: DESIGN.md, *Schema lint*.

use super::CliFailure;
use super::documents::no_verdict;
use super::stderr::{Problem, write_diagnostic};
use super::stdout::write_stdout;
use super::utils::{display_schema_path, is_yaml, json_problem, with_openapi_document_uri};
use super::yaml;
use json_schema_rs::JsonSchemaSettings;
use json_schema_rs::diagnostics;
use json_schema_rs::lint::{LintFinding, LintRule, lint};
use json_schema_rs::schema_value_from_slice;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// How `lint` prints its findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LintOutput {
    /// One line per finding on stderr: `<severity>[<code>] <rule>: [<path>: ]<location>: <message>`.
    Text,
    /// A JSON array on stdout: the findings of one schema, or per schema `{"schema", "findings"}`
    /// (`{"schema", "error", "code", "name"}` for one that could not be read).
    Json,
}

/// Lints each schema in `schemas` (`-` for stdin) and prints the findings, leaving out those of
/// the rules in `allow`.
///
/// Exit code: 2 when a schema could not be read (an `OpenAPI` document parsing refuses included;
/// the others are still linted), else 1 when there is any finding, else 0.
pub(crate) fn run_lint(
    schemas: &[PathBuf],
    settings: &JsonSchemaSettings,
    allow: &[LintRule],
    output: LintOutput,
) -> Result<(), CliFailure> {
    let several: bool = schemas.len() > 1;
    let mut unreadable: usize = 0;
    let mut with_findings: usize = 0;
    let mut total: usize = 0;
    let mut records: Vec<Value> = Vec::new();
    for path in schemas {
        let name: String = display_schema_path(path);
        let findings: Vec<LintFinding> = match lint_schema(path, settings, allow) {
            Ok(findings) => findings,
            Err(problem) => {
                unreadable += 1;
                problem.write_error(&format!("{name}: "));
                if several && output == LintOutput::Json {
                    records.push(json!({
                        "schema": name,
                        "error": problem.message,
                        "code": problem.diagnostic.code,
                        "name": problem.diagnostic.name,
                    }));
                }
                continue;
            }
        };
        total += findings.len();
        with_findings += usize::from(!findings.is_empty());
        match output {
            LintOutput::Text => {
                let prefix: String = if several {
                    format!("{name}: ")
                } else {
                    String::new()
                };
                for finding in &findings {
                    write_diagnostic(
                        finding.rule.diagnostic().severity,
                        finding.rule.diagnostic(),
                        format_args!(
                            "{prefix}{}: {}",
                            finding.location.display_root_or_path(),
                            finding.message
                        ),
                    );
                }
            }
            LintOutput::Json => {
                let findings: Vec<Value> = findings.iter().map(finding_json).collect();
                records.push(if several {
                    json!({"schema": name, "findings": findings})
                } else {
                    Value::Array(findings)
                });
            }
        }
    }
    // One schema that could not be read prints nothing to stdout, as `validate` prints no
    // output for a payload without a verdict: `[]` would read as "no findings".
    let value: Option<Value> = match output {
        LintOutput::Json if several => Some(Value::Array(records)),
        LintOutput::Json => records.pop(),
        LintOutput::Text => None,
    };
    if let Some(value) = value {
        let mut text: String = serde_json::to_string_pretty(&value).map_err(|e| {
            no_verdict(Problem::new(
                diagnostics::WRITE_FAILED,
                format!("failed to serialize the findings: {e}"),
            ))
        })?;
        text.push('\n');
        write_stdout(&text).map_err(|e| {
            no_verdict(Problem::new(
                diagnostics::WRITE_FAILED,
                format!("failed to write the findings to stdout: {e}"),
            ))
        })?;
    }
    if unreadable > 0 {
        return Err(no_verdict(Problem::new(
            diagnostics::INPUT_FAILED,
            format!(
                "{unreadable} {} could not be read",
                plural(unreadable, "schema", "schemas")
            ),
        )));
    }
    if total == 0 {
        return Ok(());
    }
    let findings: &str = plural(total, "finding", "findings");
    Err(CliFailure::new(
        diagnostics::LINT_FINDINGS,
        if several {
            format!(
                "{with_findings} {} {} {total} lint {findings}",
                plural(with_findings, "schema", "schemas"),
                plural(with_findings, "has", "have")
            )
        } else {
            format!("lint found {total} {findings}")
        },
    ))
}

/// One finding as JSON: `{"code", "name", "rule", "severity", "location", "message"}`. The
/// rule is the name, kept for scripts that read it.
fn finding_json(finding: &LintFinding) -> Value {
    json!({
        "code": finding.rule.diagnostic().code,
        "name": finding.rule.diagnostic().name,
        "rule": finding.rule.diagnostic().name,
        "severity": finding.rule.diagnostic().severity.as_str(),
        "location": finding.location.as_str(),
        "message": finding.message,
    })
}

/// Reads and lints one schema document.
fn lint_schema(
    path: &Path,
    settings: &JsonSchemaSettings,
    allow: &[LintRule],
) -> Result<Vec<LintFinding>, Problem> {
    let document: Value = read_schema(path)?;
    lint(&document, &with_openapi_document_uri(path, settings), allow).map_err(|e| Problem::of(&e))
}

/// Reads a schema document: JSON, or YAML 1.2 when the file ends in `.yaml` or `.yml`; `-` is
/// stdin, read as JSON.
fn read_schema(path: &Path) -> Result<Value, Problem> {
    let read_failed = |e: io::Error| {
        Problem::new(
            diagnostics::READ_FAILED,
            format!("failed to read the schema: {e}"),
        )
    };
    let mut bytes: Vec<u8> = Vec::new();
    if path.as_os_str() == "-" {
        io::stdin()
            .lock()
            .read_to_end(&mut bytes)
            .map_err(read_failed)?;
    } else {
        bytes = fs::read(path).map_err(read_failed)?;
        if is_yaml(path) {
            return yaml::from_slice(&bytes).map_err(|e| {
                Problem::new(
                    diagnostics::INVALID_YAML,
                    format!("invalid YAML schema: {e}"),
                )
            });
        }
    }
    schema_value_from_slice(&bytes).map_err(|e| json_problem("schema", &e))
}

const fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}
