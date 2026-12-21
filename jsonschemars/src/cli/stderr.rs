//! Writing a subcommand's messages to stderr: each problem as `severity[CODE] name: message`,
//! with the code and name from the diagnostic registry (`json_schema_rs::diagnostics`), and at
//! the end a link to the docs page of each code shown (DESIGN.md, *Diagnostics*).

use json_schema_rs::ErrorList;
use json_schema_rs::diagnostics::{Diagnostic, HasDiagnostic, Severity};
use std::fmt;
use std::io::{self, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by the first stderr write that fails; every later message is dropped.
static STDERR_FAILED: AtomicBool = AtomicBool::new(false);

/// The diagnostics written so far, each once, in the order first written.
static SHOWN: Mutex<Vec<&'static Diagnostic>> = Mutex::new(Vec::new());

/// Writes `line` and a newline to stderr in one write.
///
/// The first write that fails (any error, not only `BrokenPipe`) drops that message and every
/// later one, and the exit code is unchanged. Why: DESIGN.md, *CLI `validate`*.
pub(crate) fn write_stderr_line(line: fmt::Arguments<'_>) {
    if STDERR_FAILED.load(Ordering::Relaxed) {
        return;
    }
    let mut text: String = fmt::format(line);
    text.push('\n');
    if io::stderr().lock().write_all(text.as_bytes()).is_err() {
        STDERR_FAILED.store(true, Ordering::Relaxed);
    }
}

/// Writes `severity[CODE] name: message` (each line of a message that has several), and
/// remembers the diagnostic for [`write_docs_links`].
pub(crate) fn write_diagnostic(
    severity: Severity,
    diagnostic: &'static Diagnostic,
    message: fmt::Arguments<'_>,
) {
    remember(diagnostic);
    let message: String = fmt::format(message);
    for line in message.lines() {
        write_stderr_line(format_args!("{}", diagnostic.label_as(severity, line)));
    }
}

/// Remembers a diagnostic written to stderr another way (as a rendered source snippet), for
/// [`write_docs_links`].
pub(crate) fn remember(diagnostic: &'static Diagnostic) {
    let mut shown = SHOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !shown.iter().any(|d| d.code == diagnostic.code) {
        shown.push(diagnostic);
    }
}

/// Writes, once at the end, where each diagnostic written is explained: rustc's
/// `For more information about this error` line, one per code.
pub(crate) fn write_docs_links() {
    let shown = SHOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for diagnostic in shown.iter() {
        write_stderr_line(format_args!(
            "For more information about {}, see {}",
            diagnostic.code,
            diagnostic.url()
        ));
    }
}

/// One problem to report: its diagnostic and its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    pub(crate) diagnostic: &'static Diagnostic,
    pub(crate) message: String,
}

impl Problem {
    pub(crate) fn new(diagnostic: &'static Diagnostic, message: impl Into<String>) -> Self {
        Problem {
            diagnostic,
            message: message.into(),
        }
    }

    /// A library error, with its own diagnostic and message.
    pub(crate) fn of(error: &(impl HasDiagnostic + fmt::Display)) -> Self {
        Problem::new(error.diagnostic(), error.to_string())
    }

    /// Each problem of a library error, a list's entries (nested ones too) each with its own
    /// diagnostic.
    pub(crate) fn all(error: &(impl HasDiagnostic + fmt::Display)) -> Vec<Problem> {
        error
            .problems()
            .into_iter()
            .map(|(diagnostic, message)| Problem::new(diagnostic, message))
            .collect()
    }

    /// Each error of a library error list, with its own diagnostic.
    pub(crate) fn each<E: HasDiagnostic + fmt::Display>(errors: &ErrorList<E>) -> Vec<Problem> {
        Problem::all(errors)
    }

    /// The same problem, its message after `prefix: `.
    #[must_use]
    pub(crate) fn prefixed(self, prefix: &str) -> Self {
        Problem::new(self.diagnostic, format!("{prefix}: {}", self.message))
    }

    /// Writes the problem as an error, each line of its message after `prefix` (empty for none).
    pub(crate) fn write_error(&self, prefix: &str) {
        for line in self.message.lines() {
            write_diagnostic(
                Severity::Error,
                self.diagnostic,
                format_args!("{prefix}{line}"),
            );
        }
    }
}
