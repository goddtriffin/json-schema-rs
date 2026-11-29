//! Writing a subcommand's messages to stderr.

use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by the first stderr write that fails; every later message is dropped.
static STDERR_FAILED: AtomicBool = AtomicBool::new(false);

/// Writes `line` and a newline to stderr in one write.
///
/// A reader that went away (`jsonschemars validate ... 2>&1 | head`) fails the write with
/// `BrokenPipe`, like a closed stdout (see `write_stdout`): nobody is left to read the rest, so
/// this message and every later one are dropped. Any other error is dropped the same way,
/// since stderr is where it would be reported. Either way the subcommand ends with the exit
/// code it would have had with every message read.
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
