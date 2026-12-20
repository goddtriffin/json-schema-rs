//! Gating report of the source-equivalence check (`make test_reverse_equivalence`).
//!
//! With the `source-equivalence` feature every derived `json_schema_root` in the macro's tests
//! also builds its document from the text of the file that declares the type, through the
//! library's `from_rust` (a type a `macro_rules!` body writes, from the tokens the derive got, put
//! at the macro's call), and logs the outcome (`derive_support::equivalence`). This test reads
//! that log (the directory `JSON_SCHEMA_RS_EQUIVALENCE_LOG`) after the suite ran and fails on:
//!
//! - a **mismatch**: the two documents differ (fix the shared code, never list it);
//! - an **unexpected skip**: a type the source path cannot build that
//!   `tests/equivalence_skips.json` does not list with that reason kind;
//! - a **stale entry**: a listed skip that no longer skips (or was not checked at all).
//!
//! It prints the number of types per outcome and skips per kind. It runs only when
//! `JSON_SCHEMA_RS_EQUIVALENCE_REPORT` is set (the suite's own run passes it by); with
//! `JSON_SCHEMA_RS_EQUIVALENCE_UPDATE=1` it rewrites the skip list from the log instead.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LOG_ENV: &str = "JSON_SCHEMA_RS_EQUIVALENCE_LOG";
const REPORT_ENV: &str = "JSON_SCHEMA_RS_EQUIVALENCE_REPORT";
const UPDATE_ENV: &str = "JSON_SCHEMA_RS_EQUIVALENCE_UPDATE";

/// A skip: the file, the type's path in it, and the reason kind.
type SkipKey = (String, String, String);

#[test]
fn every_derived_root_matches_its_source_or_is_a_listed_skip() {
    if std::env::var_os(REPORT_ENV).is_none() {
        return;
    }
    let dir: PathBuf = std::env::var_os(LOG_ENV)
        .map(PathBuf::from)
        .expect("JSON_SCHEMA_RS_EQUIVALENCE_LOG names the log directory");
    let mut matched: BTreeSet<(String, String)> = BTreeSet::new();
    let mut mismatches: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut skips: BTreeMap<SkipKey, String> = BTreeMap::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()))
        .map(|entry| entry.expect("a log entry").path())
        .filter(|path: &PathBuf| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    entries.sort();
    assert!(
        !entries.is_empty(),
        "no log in {}: run the suite with the `source-equivalence` feature first",
        dir.display()
    );
    for path in &entries {
        let text: String = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        for line in text.lines() {
            let record: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("bad log line in {}: {error}", path.display()));
            let field = |name: &str| record[name].as_str().unwrap_or_default().to_owned();
            let ty: (String, String) = (field("file"), field("type"));
            match record["outcome"].as_str() {
                Some("match") => {
                    matched.insert(ty);
                }
                Some("skip") => {
                    skips
                        .entry((ty.0, ty.1, field("kind")))
                        .or_insert_with(|| field("message"));
                }
                _ => {
                    mismatches.entry(ty).or_insert_with(|| field("message"));
                }
            }
        }
    }

    let list_path: PathBuf =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/equivalence_skips.json");
    if std::env::var_os(UPDATE_ENV).is_some() {
        let list: Vec<Value> = skips
            .iter()
            .map(|((file, ty, kind), reason)| {
                json!({"file": file, "type": ty, "kind": kind, "reason": reason})
            })
            .collect();
        let mut text: String =
            serde_json::to_string_pretty(&list).expect("the skip list serializes");
        text.push('\n');
        std::fs::write(&list_path, text)
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", list_path.display()));
    }
    let listed: BTreeSet<SkipKey> = read_list(&list_path);

    let mut per_kind: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, _, kind) in skips.keys() {
        *per_kind.entry(kind.as_str()).or_default() += 1;
    }
    println!(
        "source equivalence: {} types match, {} mismatch, {} skips",
        matched.len(),
        mismatches.len(),
        skips.len()
    );
    for (kind, count) in &per_kind {
        println!("  {kind}: {count}");
    }

    let mut failures: Vec<String> = Vec::new();
    for ((file, ty), message) in &mismatches {
        failures.push(format!("mismatch: {file} `{ty}`\n{message}"));
    }
    for ((file, ty, kind), reason) in &skips {
        if !listed.contains(&(file.clone(), ty.clone(), kind.clone())) {
            failures.push(format!("unexpected skip: {file} `{ty}` ({kind}): {reason}"));
        }
    }
    for (file, ty, kind) in &listed {
        if !skips.contains_key(&(file.clone(), ty.clone(), kind.clone())) {
            failures.push(format!(
                "stale skip: {file} `{ty}` ({kind}) no longer skips; remove it from \
                 tests/equivalence_skips.json"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} problem(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(!matched.is_empty(), "no type was checked");
}

/// The listed skips.
fn read_list(path: &Path) -> BTreeSet<SkipKey> {
    let text: String = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let list: Vec<Value> = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not a JSON array: {error}", path.display()));
    list.iter()
        .map(|entry: &Value| {
            let field = |name: &str| {
                entry[name]
                    .as_str()
                    .unwrap_or_else(|| panic!("a skip without `{name}`: {entry}"))
                    .to_owned()
            };
            (field("file"), field("type"), field("kind"))
        })
        .collect()
}
