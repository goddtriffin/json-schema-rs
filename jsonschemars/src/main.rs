//! CLI entry point for jsonschemars: generate Rust from JSON Schema, validate JSON against a schema.

// `println!` and `eprintln!` panic when the reader of the stream has gone away (`| head`);
// every write goes through `cli::stdout` or `cli::stderr`, which end quietly instead.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod cli;

fn main() {
    cli::run();
}
