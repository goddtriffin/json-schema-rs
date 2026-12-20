//! The source-equivalence check (test-only feature `source-equivalence`): with the macro
//! crate's feature of the same name, every derived `json_schema_root` also builds its document
//! from the source text of the file that declares the type, through
//! [`from_rust`](crate::reverse_code_gen::from_rust), and panics unless the two are equal.
//!
//! Each check is logged, once per type and settings, as a JSON line in
//! `$JSON_SCHEMA_RS_EQUIVALENCE_LOG/<pid>.jsonl` when that directory is set:
//! `{"file", "type", "outcome": "match" | "skip" | "mismatch", "kind", "message"}`. The macro
//! crate's `equivalence_report` test reads the log (`make test_reverse_equivalence`).

use crate::reverse_code_gen::from_rust::{ItemSkip, item_root};
use crate::reverse_code_gen::{GeneratedSchemaResult, SchemaGenerator};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

/// The directory the checks are logged in.
const LOG_ENV: &str = "JSON_SCHEMA_RS_EQUIVALENCE_LOG";

/// Where a derived type is declared, as the derive sees it.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    /// `file!()` of the item, for the log.
    pub file: &'static str,
    /// The text of that file.
    pub text: &'static str,
    /// The line (1-based) and column (1-based, in chars) where the type's name starts.
    pub line: usize,
    /// See `line`.
    pub column: usize,
    /// `module_path!()` at the item.
    pub module_path: &'static str,
}

/// The checks done so far in this process (type and settings), each one once.
static CHECKED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// The log file is written one line at a time.
static LOG: Mutex<()> = Mutex::new(());

/// `root(generator)`, the derive's own `json_schema_root`, checked against the document the
/// source path builds for the same type (named by `type_name`, its
/// `type_name::<Self>()`) and settings.
///
/// # Panics
///
/// When the two differ.
pub fn checked_root(
    generator: SchemaGenerator,
    site: &Site,
    type_name: &'static str,
    root: impl FnOnce(SchemaGenerator) -> GeneratedSchemaResult,
) -> GeneratedSchemaResult {
    let settings = generator.settings().clone();
    let derived: GeneratedSchemaResult = root(generator);
    let key: String = format!(
        "{}:{}:{}:{type_name}:{settings:?}",
        site.file, site.line, site.column
    );
    {
        let mut checked = CHECKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !checked.get_or_insert_with(HashSet::new).insert(key) {
            return derived;
        }
    }
    let ty: String = type_key(type_name);
    match item_root(
        site.text,
        site.module_path,
        (site.line, site.column),
        type_name,
        &settings,
    ) {
        Err(ItemSkip { kind, message }) => log(site, &ty, "skip", &kind, &message),
        Ok((source, source_type_name)) => {
            let mut problems: Vec<String> = Vec::new();
            if source_type_name != type_name {
                problems.push(format!(
                    "type_name: derive `{type_name}`, source `{source_type_name}`"
                ));
            }
            if source != derived {
                problems.push(format!(
                    "document with {settings:?}:\n--- derive\n{}\n--- source\n{}",
                    render(&derived),
                    render(&source)
                ));
            }
            if problems.is_empty() {
                log(site, &ty, "match", "", "");
            } else {
                let message: String = problems.join("\n");
                log(site, &ty, "mismatch", "Mismatch", &message);
                panic!(
                    "source equivalence: `{type_name}` ({}:{}:{}) differs between the derive and \
                     from_rust\n{message}",
                    site.file, site.line, site.column
                );
            }
        }
    }
    derived
}

/// The type's path in its file, without the crate or generic arguments (`tests::Page`).
fn type_key(type_name: &str) -> String {
    let path: &str = type_name.split('<').next().unwrap_or(type_name);
    path.split_once("::")
        .map_or(path, |(_, rest)| rest)
        .to_owned()
}

/// A result as text, for a mismatch's message.
fn render(result: &GeneratedSchemaResult) -> String {
    match result {
        Ok(schema) => serde_json::to_string_pretty(schema)
            .unwrap_or_else(|error: serde_json::Error| format!("unserializable: {error}")),
        Err(errors) => format!("errors: {errors:?}"),
    }
}

/// Appends one check to the log, when `JSON_SCHEMA_RS_EQUIVALENCE_LOG` is set.
fn log(site: &Site, ty: &str, outcome: &str, kind: &str, message: &str) {
    let Some(dir) = std::env::var_os(LOG_ENV) else {
        return;
    };
    let line: String = serde_json::json!({
        "file": site.file,
        "type": ty,
        "outcome": outcome,
        "kind": kind,
        "message": message,
    })
    .to_string();
    let path: PathBuf = PathBuf::from(dir).join(format!("{}.jsonl", std::process::id()));
    let _guard = LOG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()));
    if let Err(error) = written {
        panic!(
            "source equivalence: cannot write {}: {error}",
            path.display()
        );
    }
}
