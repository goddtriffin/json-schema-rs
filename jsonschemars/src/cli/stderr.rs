//! Writing a subcommand's messages to stderr.

use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by the first stderr write that fails; every later message is dropped.
static STDERR_FAILED: AtomicBool = AtomicBool::new(false);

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
