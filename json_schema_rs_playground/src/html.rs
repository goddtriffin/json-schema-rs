//! A [`Report`] as HTML, and as a one-line summary. The server renders the first view with
//! these and the page's worker renders every later one, so both draw the same markup.
//!
//! Every place an error points to is a button carrying `data-pane` (`schema` or `instance`),
//! `data-doc` (the document's name), `data-line` and `data-col`; the page moves that editor's
//! caret there when it is pressed.

use std::fmt::Write as _;

use crate::{ChosenBy, Error, InstanceReport, Outcome, Position, Problem, Report, SchemaOutcome};

/// Text escaped for HTML content and double-quoted attribute values.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out: String = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(character),
        }
    }
    out
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// One line saying how it went, for the phone's collapsed status and the page title.
#[must_use]
pub fn summary(report: &Report) -> String {
    if let SchemaOutcome::Problems { problems } = &report.schema {
        return format!("Schema: {}", plural(problems.len(), "problem", "problems"));
    }
    match report.instances.as_slice() {
        [] => "Schema compiles; add an instance".to_string(),
        [only] => match &only.outcome {
            Outcome::Valid => "Valid".to_string(),
            Outcome::Invalid { errors, limited } => format!(
                "Invalid: {}{}",
                plural(errors.len(), "error", "errors"),
                if *limited { " (first ones)" } else { "" }
            ),
            Outcome::Malformed { .. } => "Instance is not valid JSON".to_string(),
            Outcome::Skipped => "Not validated".to_string(),
        },
        all => {
            let (valid, invalid, other): (usize, usize, usize) = report.counts();
            let mut line: String =
                format!("{} instances: {valid} valid, {invalid} invalid", all.len());
            if other > 0 {
                let _ = write!(line, ", {other} not JSON");
            }
            line
        }
    }
}

/// How long it took: `Compiled in 0.4 ms, validated in 0.1 ms`.
#[must_use]
pub fn timing(report: &Report) -> String {
    format!(
        "Compiled in {} ms, validated in {} ms",
        milliseconds(report.timing.compile_ms),
        milliseconds(report.timing.validate_ms)
    )
}

/// One decimal under 10 ms, none above.
fn milliseconds(value: f64) -> String {
    if value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    }
}

/// The status a summary stands for: `valid`, `invalid` or `problem`, for styling.
#[must_use]
pub fn status(report: &Report) -> &'static str {
    if matches!(report.schema, SchemaOutcome::Problems { .. }) {
        return "problem";
    }
    let (valid, invalid, other): (usize, usize, usize) = report.counts();
    if other > 0 {
        "problem"
    } else if invalid > 0 {
        "invalid"
    } else if valid > 0 {
        "valid"
    } else {
        "empty"
    }
}

/// The results pane's contents.
#[must_use]
pub fn render(report: &Report) -> String {
    let mut out: String = String::new();
    if report.root.by == ChosenBy::Guess
        && let Some(root) = &report.root.name
    {
        let _ = write!(
            out,
            "<p class=\"note\">More than one schema could be the root; using <code>{}</code>. \
             Choose another with Root.</p>",
            escape(root)
        );
    }
    match &report.schema {
        SchemaOutcome::Problems { problems } => {
            out.push_str(
                "<section class=\"result result--problem\"><h2 class=\"result__head\">\
                 <span class=\"badge badge--problem\">Schema</span>\
                 <span class=\"result__name\">The schema has problems</span></h2>\
                 <ol class=\"errors\">",
            );
            for problem in problems {
                render_problem(&mut out, problem, "schema");
            }
            out.push_str("</ol></section>");
            for instance in &report.instances {
                if let Outcome::Malformed { problem } = &instance.outcome {
                    render_malformed(&mut out, instance, problem);
                }
            }
        }
        SchemaOutcome::Ready => {
            if report.instances.is_empty() {
                out.push_str(
                    "<p class=\"note\">The schema compiles. Add an instance to validate.</p>",
                );
            }
            for instance in &report.instances {
                render_instance(&mut out, instance);
            }
        }
    }
    out
}

fn render_instance(out: &mut String, instance: &InstanceReport) {
    match &instance.outcome {
        Outcome::Valid => {
            let _ = write!(
                out,
                "<section class=\"result result--valid\"><h2 class=\"result__head\">\
                 <span class=\"badge badge--valid\">Valid</span>\
                 <span class=\"result__name\">{}</span></h2></section>",
                escape(&instance.name)
            );
        }
        Outcome::Invalid { errors, limited } => {
            let _ = write!(
                out,
                "<section class=\"result result--invalid\"><h2 class=\"result__head\">\
                 <span class=\"badge badge--invalid\">Invalid</span>\
                 <span class=\"result__name\">{}</span>\
                 <span class=\"result__count\">{}{}</span></h2><ol class=\"errors\">",
                escape(&instance.name),
                plural(errors.len(), "error", "errors"),
                if *limited { ", the first ones" } else { "" }
            );
            for error in errors {
                render_error(out, error, &instance.name);
            }
            out.push_str("</ol></section>");
        }
        Outcome::Malformed { problem } => render_malformed(out, instance, problem),
        Outcome::Skipped => {}
    }
}

fn render_malformed(out: &mut String, instance: &InstanceReport, problem: &Problem) {
    let _ = write!(
        out,
        "<section class=\"result result--problem\"><h2 class=\"result__head\">\
         <span class=\"badge badge--problem\">Not JSON</span>\
         <span class=\"result__name\">{}</span></h2><ol class=\"errors\">",
        escape(&instance.name)
    );
    render_problem(out, problem, "instance");
    out.push_str("</ol></section>");
}

fn jump(out: &mut String, pane: &str, document: &str, at: Position, label: &str) {
    let _ = write!(
        out,
        "<button type=\"button\" class=\"jump\" data-pane=\"{pane}\" data-doc=\"{}\" \
         data-line=\"{}\" data-col=\"{}\">{label}</button>",
        escape(document),
        at.line,
        at.column
    );
}

fn render_problem(out: &mut String, problem: &Problem, pane: &str) {
    let _ = write!(
        out,
        "<li class=\"error\"><p class=\"error__message\">{}</p>",
        escape(&problem.message)
    );
    match (&problem.document, problem.at) {
        (Some(document), Some(at)) => {
            out.push_str("<p class=\"error__where\">");
            let label: String = format!(
                "{} line {}, column {}",
                escape(document),
                at.line,
                at.column
            );
            jump(out, pane, document, at, &label);
            out.push_str("</p>");
        }
        (Some(document), None) => {
            let _ = write!(
                out,
                "<p class=\"error__where\"><span class=\"muted\">in {}</span></p>",
                escape(document)
            );
        }
        _ => {}
    }
    out.push_str("</li>");
}

fn render_error(out: &mut String, error: &Error, instance: &str) {
    let _ = write!(
        out,
        "<li class=\"error\"><p class=\"error__message\">{}</p><p class=\"error__where\">",
        escape(&error.message)
    );
    let at_label: String = format!(
        "at <code>{}</code>",
        escape(if error.instance_location.is_empty() {
            "(root)"
        } else {
            &error.instance_location
        })
    );
    match error.at {
        Some(at) => jump(out, "instance", instance, at, &at_label),
        None => out.push_str(&at_label),
    }
    let schema_label: String = format!("by <code>{}</code>", escape(&error.keyword_location));
    match (&error.schema_document, error.schema_at) {
        (Some(document), Some(at)) => jump(out, "schema", document, at, &schema_label),
        _ => {
            let _ = write!(out, "<span class=\"muted\">{schema_label}</span>");
        }
    }
    out.push_str("</p></li>");
}
