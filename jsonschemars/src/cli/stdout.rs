//! Writing a subcommand's result to stdout.

use std::io::{self, Write};

/// Writes `text` to stdout and flushes it.
///
/// A reader that went away before reading everything (`jsonschemars validate ... | head`)
/// is not a failure: the write fails with `BrokenPipe` (Rust ignores `SIGPIPE`, and Windows
/// reports a closed pipe the same way), nobody is left to read the rest, so the rest is
/// dropped and `Ok(())` returned. The subcommand then ends as it would have with every byte
/// read, so its exit code does not depend on when the reader stopped. Any other error is
/// returned for the caller to report.
pub(crate) fn write_stdout(text: &str) -> io::Result<()> {
    let mut stdout: io::StdoutLock<'static> = io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}
