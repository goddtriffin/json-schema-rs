//! A [`Report`] as HTML, and as a one-line summary. The server renders the first view with
//! these and the page's worker renders every later one, so both draw the same markup.
//!
//! Every place an error points to is a button carrying `data-pane` (`schema` or `instance`),
//! `data-doc` (the document's name), `data-line` and `data-col`; the page moves that editor's
//! caret there when it is pressed.

use std::fmt::Write as _;

use json_schema_rs::diagnostics::{self, Diagnostic};

use crate::codegen::{CodegenOutcome, CodegenReport};
#[cfg(feature = "reverse")]
use crate::reverse::{ReverseOutcome, ReverseProblem, ReverseReport};
use crate::{ChosenBy, Error, InstanceReport, Outcome, Position, Problem, Report, SchemaOutcome};

/// The most entries the results pane lists: across every instance (an error, a malformed
/// instance's problem or a valid instance's line each count one), or of the Rust source's
/// problems. A folder of thousands of invalid instances still draws quickly; the summary counts
/// them all.
pub const MAX_RENDERED: usize = 1000;

/// Text escaped for HTML content and double-quoted attribute values.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out: String = String::with_capacity(text.len());
    push_escaped(&mut out, text);
    out
}

/// Appends `text` to `out`, escaped as [`escape`] does: the runs between escapes are copied whole.
fn push_escaped(out: &mut String, text: &str) {
    let mut copied: usize = 0;
    for (at, byte) in text.bytes().enumerate() {
        if let Some(escaped) = escaped(byte) {
            out.push_str(&text[copied..at]);
            out.push_str(escaped);
            copied = at + 1;
        }
    }
    out.push_str(&text[copied..]);
}

/// What an ASCII character HTML reserves is written as.
const fn escaped(byte: u8) -> Option<&'static str> {
    match byte {
        b'&' => Some("&amp;"),
        b'<' => Some("&lt;"),
        b'>' => Some("&gt;"),
        b'"' => Some("&quot;"),
        b'\'' => Some("&#39;"),
        _ => None,
    }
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
            Outcome::Malformed { problem } if repeats_a_key(problem) => {
                "Instance repeats a key".to_string()
            }
            Outcome::Malformed { .. } => "Instance is not valid JSON".to_string(),
            Outcome::Skipped => "Not validated".to_string(),
        },
        all => {
            let (valid, invalid, other): (usize, usize, usize) = report.counts();
            let mut line: String =
                format!("{} instances: {valid} valid, {invalid} invalid", all.len());
            let repeated: usize = all
                .iter()
                .filter(|instance: &&InstanceReport| {
                    matches!(&instance.outcome, Outcome::Malformed { problem } if repeats_a_key(problem))
                })
                .count();
            if other > repeated {
                let _ = write!(line, ", {} not JSON", other - repeated);
            }
            if repeated > 0 {
                let _ = write!(line, ", {repeated} with a repeated key");
            }
            line
        }
    }
}

/// Whether an instance that could not be read is JSON, refused for a repeated key.
fn repeats_a_key(problem: &Problem) -> bool {
    problem.name == diagnostics::DUPLICATE_KEY.name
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

/// The results pane when the documents could not be read (a damaged shared link).
#[must_use]
pub fn unreadable(error: &str) -> String {
    let problem: &'static Diagnostic = diagnostics::PLAYGROUND_REQUEST_UNREADABLE;
    let mut out: String = "<section class=\"result result--problem\"><h2 class=\"result__head\">\
         <span class=\"badge badge--problem\">Error</span>\
         <span class=\"result__name\">The documents could not be read</span></h2>\
         <ol class=\"errors\">"
        .to_string();
    open_problem(&mut out, problem.code, problem.name, error);
    out.push_str("</li></ol></section>");
    out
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
            let malformed: Vec<(&InstanceReport, &Problem)> = report
                .instances
                .iter()
                .filter_map(|instance: &InstanceReport| match &instance.outcome {
                    Outcome::Malformed { problem } => Some((instance, problem)),
                    _ => None,
                })
                .collect();
            for (instance, problem) in malformed.iter().take(MAX_RENDERED) {
                render_malformed(&mut out, instance, problem);
            }
            more_instances(&mut out, malformed.len().saturating_sub(MAX_RENDERED));
        }
        SchemaOutcome::Ready => {
            if report.instances.is_empty() {
                out.push_str(
                    "<p class=\"note\">The schema compiles. Add an instance to validate.</p>",
                );
            }
            let mut budget: usize = MAX_RENDERED;
            for (index, instance) in report.instances.iter().enumerate() {
                if budget == 0 {
                    more_instances(&mut out, report.instances.len() - index);
                    break;
                }
                render_instance(&mut out, instance, &mut budget);
            }
        }
    }
    out
}

/// The line saying `count` instances were left out of the pane.
fn more_instances(out: &mut String, count: usize) {
    not_listed(out, count, "more instance", "more instances");
}

/// The line saying `count` entries were left out of the pane.
fn not_listed(out: &mut String, count: usize, one: &str, many: &str) {
    if count > 0 {
        let _ = write!(
            out,
            "<p class=\"note\">{} not listed; the summary counts every one.</p>",
            plural(count, one, many)
        );
    }
}

/// One instance's section, listing at most `budget` entries and taking them from it.
fn render_instance(out: &mut String, instance: &InstanceReport, budget: &mut usize) {
    match &instance.outcome {
        Outcome::Valid => {
            *budget = budget.saturating_sub(1);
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
            let shown: usize = errors.len().min(*budget).max(1);
            for error in errors.iter().take(shown) {
                render_error(out, error, &instance.name);
            }
            if shown < errors.len() {
                let _ = write!(
                    out,
                    "<li class=\"error\"><p class=\"error__message muted\">{} not listed</p></li>",
                    plural(errors.len() - shown, "more error", "more errors")
                );
            }
            out.push_str("</ol></section>");
            *budget = budget.saturating_sub(shown);
        }
        Outcome::Malformed { problem } => {
            *budget = budget.saturating_sub(1);
            render_malformed(out, instance, problem);
        }
        Outcome::Skipped => {}
    }
}

fn render_malformed(out: &mut String, instance: &InstanceReport, problem: &Problem) {
    let badge: &str = if repeats_a_key(problem) {
        "Repeated key"
    } else {
        "Not JSON"
    };
    let _ = write!(
        out,
        "<section class=\"result result--problem\"><h2 class=\"result__head\">\
         <span class=\"badge badge--problem\">{badge}</span>\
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

/// The start of one listed problem: its diagnostic, linked to the page that explains it, and its
/// message, rustc style (`[JSRS04015] min-length: ...`).
fn open_problem(out: &mut String, code: &str, name: &str, message: &str) {
    out.push_str("<li class=\"error\"><p class=\"error__message\">");
    match diagnostics::find(code) {
        Some(diagnostic) => {
            let _ = write!(
                out,
                "<a class=\"error__code\" href=\"{}\" target=\"_blank\" rel=\"noopener\">\
                 [{}] {}</a>: ",
                escape(&diagnostic.url()),
                escape(code),
                escape(name)
            );
        }
        None => {
            let _ = write!(out, "[{}] {}: ", escape(code), escape(name));
        }
    }
    let _ = write!(out, "{}</p>", escape(message));
}

fn render_problem(out: &mut String, problem: &Problem, pane: &str) {
    open_problem(out, &problem.code, &problem.name, &problem.message);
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
    open_problem(out, &error.code, &error.name, &error.message);
    out.push_str("<p class=\"error__where\">");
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
    // A space between the two places, so they read as words, not one path.
    out.push(' ');
    let schema_label: String = format!("by <code>{}</code>", escape(&error.keyword_location));
    match (&error.schema_document, error.schema_at) {
        (Some(document), Some(at)) => jump(out, "schema", document, at, &schema_label),
        _ => {
            let _ = write!(out, "<span class=\"muted\">{schema_label}</span>");
        }
    }
    out.push_str("</p></li>");
}

/// One line saying how a generation went, for the phone's collapsed status.
#[must_use]
pub fn codegen_summary(report: &CodegenReport) -> String {
    match &report.outcome {
        CodegenOutcome::Empty => "Open or paste a schema".to_string(),
        CodegenOutcome::Code { root_types, .. } => match root_types.as_slice() {
            [only] => format!("Generated {only}"),
            all => format!("Generated {}", plural(all.len(), "schema", "schemas")),
        },
        CodegenOutcome::Problems { problems } => {
            format!("Schema: {}", plural(problems.len(), "problem", "problems"))
        }
    }
}

/// The status a generation's summary stands for: `valid`, `problem` or `empty`, for styling.
#[must_use]
pub const fn codegen_status(report: &CodegenReport) -> &'static str {
    match report.outcome {
        CodegenOutcome::Empty => "empty",
        CodegenOutcome::Code { .. } => "valid",
        CodegenOutcome::Problems { .. } => "problem",
    }
}

/// How long it took: `Generated in 0.4 ms`.
#[must_use]
pub fn codegen_timing(report: &CodegenReport) -> String {
    format!("Generated in {} ms", milliseconds(report.generate_ms))
}

/// The generated Rust's opening tags. Its lines scroll sideways inside the output box (the
/// embedded schema is one long line), which the device review's off-screen rule would flag.
pub const CODE_OPEN: &str = "<pre class=\"code\" data-shakedown-ignore=\"off-screen\" \
    data-shakedown-why=\"long generated lines scroll sideways inside the output box\"><code>";

/// The output pane's contents: the highlighted Rust, or why there is none.
#[must_use]
pub fn render_codegen(report: &CodegenReport) -> String {
    match &report.outcome {
        CodegenOutcome::Empty => {
            "<p class=\"note\">Open or paste a schema to see the Rust generated for it.</p>"
                .to_string()
        }
        CodegenOutcome::Code { code, .. } => {
            format!("{CODE_OPEN}{}</code></pre>", rust(code))
        }
        CodegenOutcome::Problems { problems } => {
            let mut out: String = String::from(
                "<section class=\"result result--problem\"><h2 class=\"result__head\">\
                 <span class=\"badge badge--problem\">Schema</span>\
                 <span class=\"result__name\">No Rust was generated</span></h2>\
                 <ol class=\"errors\">",
            );
            for problem in problems {
                render_problem(&mut out, problem, "schema");
            }
            out.push_str("</ol></section>");
            out
        }
    }
}

/// One line saying how a reverse generation went, for the phone's collapsed status.
#[cfg(feature = "reverse")]
#[must_use]
pub fn reverse_summary(report: &ReverseReport) -> String {
    let outcome: String = match &report.outcome {
        ReverseOutcome::Empty => "Paste Rust types".to_string(),
        ReverseOutcome::Schema { root, .. } => root.clone(),
        ReverseOutcome::Problems { problems } => plural(problems.len(), "problem", "problems"),
    };
    if report.warnings.is_empty() {
        return outcome;
    }
    format!(
        "{outcome}, {}",
        plural(report.warnings.len(), "warning", "warnings")
    )
}

/// The status a reverse generation's summary stands for: `valid`, `warning` (a schema, with
/// warnings), `problem` or `empty`.
#[cfg(feature = "reverse")]
#[must_use]
pub const fn reverse_status(report: &ReverseReport) -> &'static str {
    match report.outcome {
        ReverseOutcome::Empty => "empty",
        ReverseOutcome::Schema { .. } if !report.warnings.is_empty() => "warning",
        ReverseOutcome::Schema { .. } => "valid",
        ReverseOutcome::Problems { .. } => "problem",
    }
}

/// How long it took: `Generated in 0.3 ms`.
#[cfg(feature = "reverse")]
#[must_use]
pub fn reverse_timing(report: &ReverseReport) -> String {
    format!("Generated in {} ms", milliseconds(report.generate_ms))
}

/// The generated schema's opening tags; long lines (a pattern, a description) scroll sideways
/// inside the output box.
#[cfg(feature = "reverse")]
const SCHEMA_OPEN: &str = "<pre class=\"code\" data-shakedown-ignore=\"off-screen\" \
    data-shakedown-why=\"long schema lines scroll sideways inside the output box\"><code>";

/// The output pane's contents: the warnings, then the highlighted schema, or why there is none.
/// While there are problems, `last` (the last schema generated) stays below them, dimmed and
/// labelled, so the page does not jump while the visitor types.
#[cfg(feature = "reverse")]
#[must_use]
pub fn render_reverse(report: &ReverseReport, last: Option<&str>) -> String {
    let mut out: String = String::new();
    if !report.warnings.is_empty() {
        out.push_str(
            "<section class=\"result result--warning\"><h2 class=\"result__head\">\
             <span class=\"badge badge--warning\">Warning</span>\
             <span class=\"result__name\">Not all of the source was read</span></h2>\
             <ol class=\"errors\">",
        );
        render_reverse_problems(&mut out, &report.warnings, "more warning", "more warnings");
    }
    match &report.outcome {
        ReverseOutcome::Empty => out.push_str(
            "<p class=\"note\">Paste Rust types that derive <code>ToJsonSchema</code> to see \
             their JSON Schema.</p>",
        ),
        ReverseOutcome::Schema { json: text, .. } => {
            let _ = write!(out, "{SCHEMA_OPEN}{}</code></pre>", json(text));
        }
        ReverseOutcome::Problems { problems } => {
            out.push_str(
                "<section class=\"result result--problem\"><h2 class=\"result__head\">\
                 <span class=\"badge badge--problem\">Rust</span>\
                 <span class=\"result__name\">No schema was generated</span></h2>\
                 <ol class=\"errors\">",
            );
            render_reverse_problems(&mut out, problems, "more problem", "more problems");
            if let Some(last) = last {
                let _ = write!(
                    out,
                    "<section class=\"stale\"><h2 class=\"stale__head\">\
                     <span class=\"badge badge--stale\">Out of date</span>\
                     <span>Schema from before this problem</span></h2>{SCHEMA_OPEN}{}</code></pre></section>",
                    json(last)
                );
            }
        }
    }
    out
}

/// The first [`MAX_RENDERED`] of `problems` to the end of their section, and how many more there
/// are (`one` or `many`).
#[cfg(feature = "reverse")]
fn render_reverse_problems(out: &mut String, problems: &[ReverseProblem], one: &str, many: &str) {
    for problem in problems.iter().take(MAX_RENDERED) {
        render_reverse_problem(out, problem);
    }
    out.push_str("</ol></section>");
    not_listed(out, problems.len().saturating_sub(MAX_RENDERED), one, many);
}

/// One problem: what and why, how to fix it, and a button that selects its span in the editor
/// (`data-end-line` and `data-end-col` beside the jump's start).
#[cfg(feature = "reverse")]
fn render_reverse_problem(out: &mut String, problem: &ReverseProblem) {
    open_problem(out, &problem.code, &problem.name, &problem.message);
    if let Some(help) = &problem.help {
        let _ = write!(out, "<p class=\"error__help\">{}</p>", escape(help));
    }
    if let (Some(at), Some(end)) = (problem.at, problem.end) {
        let _ = write!(
            out,
            "<p class=\"error__where\"><button type=\"button\" class=\"jump\" \
             data-pane=\"source\" data-line=\"{}\" data-col=\"{}\" data-end-line=\"{}\" \
             data-end-col=\"{}\">line {}, column {}</button></p>",
            at.line, at.column, end.line, end.column, at.line, at.column
        );
    }
    out.push_str("</li>");
}

/// Rust's strict keywords, `Self` among them. Contextual ones such as `union` are left plain:
/// they are ordinary identifiers everywhere else.
const KEYWORDS: [&str; 38] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

/// Generated Rust as escaped HTML, with `<span class="tok-…">` around comments (`tok-c`),
/// strings and char literals (`tok-s`), attributes (`tok-a`), keywords (`tok-k`), types (`tok-t`), macros
/// (`tok-m`) and numbers (`tok-n`). It reads only what codegen writes; anything it does not
/// know is left plain.
#[must_use]
pub fn rust(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut out: String = String::with_capacity(code.len() * 2);
    let mut at: usize = 0;
    // The brackets still open in the attribute being drawn, 0 outside one.
    let mut attribute: usize = 0;
    while at < chars.len() {
        let character: char = chars[at];
        let next: Option<char> = chars.get(at + 1).copied();
        if character == '/' && next == Some('/') {
            let end: usize = line_end(&chars, at);
            span_chars(&mut out, "tok-c", &chars[at..end]);
            at = end;
        } else if let Some(end) = string_end(&chars, at).or_else(|| char_end(&chars, at)) {
            span_chars(&mut out, "tok-s", &chars[at..end]);
            at = end;
        } else if attribute == 0
            && character == '#'
            && (next == Some('[') || (next == Some('!') && chars.get(at + 2) == Some(&'[')))
        {
            out.push_str("<span class=\"tok-a\">");
            let open: usize = if next == Some('!') { at + 3 } else { at + 2 };
            push_escaped_chars(&mut out, &chars[at..open]);
            attribute = 1;
            at = open;
        } else if attribute > 0 && (character == '[' || character == ']') {
            out.push(character);
            if character == '[' {
                attribute += 1;
            } else {
                attribute -= 1;
                if attribute == 0 {
                    out.push_str("</span>");
                }
            }
            at += 1;
        } else if character.is_alphabetic() || character == '_' {
            let end: usize = word_end(&chars, at);
            let word: String = chars[at..end].iter().collect();
            let class: Option<&str> = if attribute > 0 {
                None
            } else if chars.get(end) == Some(&'!') {
                Some("tok-m")
            } else if KEYWORDS.contains(&word.as_str()) {
                Some("tok-k")
            } else if word.starts_with(char::is_uppercase) {
                Some("tok-t")
            } else {
                None
            };
            match class {
                Some(class) => span_chars(&mut out, class, &chars[at..end]),
                None => push_escaped_chars(&mut out, &chars[at..end]),
            }
            at = end;
        } else if character.is_ascii_digit() {
            let end: usize = word_end(&chars, at);
            if attribute > 0 {
                push_escaped_chars(&mut out, &chars[at..end]);
            } else {
                span_chars(&mut out, "tok-n", &chars[at..end]);
            }
            at = end;
        } else {
            push_escaped_chars(&mut out, &chars[at..=at]);
            at += 1;
        }
    }
    if attribute > 0 {
        out.push_str("</span>");
    }
    out
}

fn line_end(chars: &[char], from: usize) -> usize {
    chars[from..]
        .iter()
        .position(|c: &char| *c == '\n')
        .map_or(chars.len(), |offset: usize| from + offset)
}

fn word_end(chars: &[char], from: usize) -> usize {
    chars[from..]
        .iter()
        .position(|c: &char| !(c.is_alphanumeric() || *c == '_'))
        .map_or(chars.len(), |offset: usize| from + offset)
}

/// Where the string literal starting at `from` ends (past its closing quote), when one starts
/// there: `"…"` with escapes, `r"…"` or `r#"…"#` with any number of `#`, and their `b` forms.
fn string_end(chars: &[char], from: usize) -> Option<usize> {
    if from > 0 && (chars[from - 1].is_alphanumeric() || chars[from - 1] == '_') {
        return None;
    }
    let mut at: usize = from;
    if chars.get(at) == Some(&'b') {
        at += 1;
    }
    if chars.get(at) == Some(&'r') {
        at += 1;
        let hashes: usize = chars[at..]
            .iter()
            .take_while(|c: &&char| **c == '#')
            .count();
        at += hashes;
        if chars.get(at) != Some(&'"') {
            return None;
        }
        at += 1;
        while at < chars.len() {
            if chars[at] == '"'
                && chars[at + 1..]
                    .iter()
                    .take(hashes)
                    .filter(|c: &&char| **c == '#')
                    .count()
                    == hashes
            {
                return Some(at + 1 + hashes);
            }
            at += 1;
        }
        return Some(chars.len());
    }
    if chars.get(at) != Some(&'"') {
        return None;
    }
    at += 1;
    while at < chars.len() {
        match chars[at] {
            '\\' => at += 2,
            '"' => return Some(at + 1),
            _ => at += 1,
        }
    }
    Some(chars.len())
}

/// Where the char literal starting at `from` ends (past its closing quote), when one starts
/// there: `'x'`, an escape such as `'\''` or `'\u{2028}'`, and their `b` forms. A lifetime
/// (`'a`, `'static`) has no closing quote after one character, so it is not one.
fn char_end(chars: &[char], from: usize) -> Option<usize> {
    if from > 0 && (chars[from - 1].is_alphanumeric() || chars[from - 1] == '_') {
        return None;
    }
    let mut at: usize = from;
    if chars.get(at) == Some(&'b') {
        at += 1;
    }
    if chars.get(at) != Some(&'\'') {
        return None;
    }
    at += 1;
    if chars.get(at) == Some(&'\\') {
        // An escape: everything up to the next quote on this line, past the escaped character.
        at += 2;
        while at < chars.len() && chars[at] != '\n' {
            if chars[at] == '\'' {
                return Some(at + 1);
            }
            at += 1;
        }
        return None;
    }
    match (chars.get(at), chars.get(at + 1)) {
        (Some(c), Some('\'')) if *c != '\n' => Some(at + 2),
        _ => None,
    }
}

/// JSON as escaped HTML, with `<span class="tok-…">` around object keys (`tok-p`), other strings
/// (`tok-s`), numbers (`tok-n`) and `true`, `false` and `null` (`tok-k`). It reads pretty-printed
/// JSON; punctuation and anything it does not know are left plain.
#[must_use]
pub fn json(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: String = String::with_capacity(text.len() * 3);
    let mut at: usize = 0;
    while let Some(&byte) = bytes.get(at) {
        let (end, class): (usize, Option<&str>) = if byte == b'"' {
            let end: usize = json_string_end(bytes, at);
            let key: bool = text[end..].trim_start().starts_with(':');
            (end, Some(if key { "tok-p" } else { "tok-s" }))
        } else if byte == b'-' || byte.is_ascii_digit() {
            let end: usize = end_of_run(text, at, |c: char| {
                c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')
            });
            (end, Some("tok-n"))
        } else if byte.is_ascii_alphabetic() {
            let end: usize = end_of_run(text, at, |c: char| c.is_alphanumeric() || c == '_');
            let literal: bool = matches!(&text[at..end], "true" | "false" | "null");
            (end, literal.then_some("tok-k"))
        } else {
            // Punctuation and white space, up to the next token.
            let end: usize = end_of_run(text, at, |c: char| {
                !(c == '"' || c == '-' || c.is_ascii_alphanumeric())
            });
            (end, None)
        };
        if let Some(class) = class {
            open_span(&mut out, class);
            push_escaped(&mut out, &text[at..end]);
            out.push_str("</span>");
        } else {
            push_escaped(&mut out, &text[at..end]);
        }
        at = end;
    }
    out
}

/// Where the characters `keep` takes end, from `at` on.
fn end_of_run(text: &str, at: usize, keep: impl Fn(char) -> bool) -> usize {
    text[at..]
        .find(|c: char| !keep(c))
        .map_or(text.len(), |offset: usize| at + offset)
}

/// The index just past the JSON string opening at `at`, or the text's end when it never closes.
fn json_string_end(bytes: &[u8], at: usize) -> usize {
    let mut end: usize = at + 1;
    while let Some(byte) = bytes.get(end) {
        end += 1;
        match byte {
            b'\\' => end += 1,
            b'"' => return end,
            _ => {}
        }
    }
    bytes.len()
}

fn open_span(out: &mut String, class: &str) {
    out.push_str("<span class=\"");
    out.push_str(class);
    out.push_str("\">");
}

fn span_chars(out: &mut String, class: &str, text: &[char]) {
    open_span(out, class);
    push_escaped_chars(out, text);
    out.push_str("</span>");
}

fn push_escaped_chars(out: &mut String, text: &[char]) {
    for character in text {
        match u8::try_from(*character).ok().and_then(escaped) {
            Some(escaped) => out.push_str(escaped),
            None => out.push(*character),
        }
    }
}
