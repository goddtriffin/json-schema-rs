//! Writing a subcommand's result to stdout.

use std::io::{self, Write};

/// Writes `text` to stdout and flushes it.
///
/// A reader that went away (`| head`) is not a failure: the `BrokenPipe` write drops the rest
/// and returns `Ok(())` (Rust ignores `SIGPIPE`; Windows reports a closed pipe the same way).
/// Any other error is returned. Why: DESIGN.md, *CLI `validate`*.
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
