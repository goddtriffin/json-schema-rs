//! The `jsonschemars` command-line tool.

// `println!` and `eprintln!` panic when the reader has gone away (`| head`); every write goes
// through `cli::stdout` or `cli::stderr` instead (DESIGN.md, *CLI `validate`*).
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod cli;

fn main() {
    cli::run();
}
