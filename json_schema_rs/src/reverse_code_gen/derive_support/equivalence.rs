//! The source-equivalence check (test-only feature `source-equivalence`): with the macro
//! crate's feature of the same name, every derived `json_schema_root` also builds its document
//! from the source text of the file that declares the type, through
//! [`from_rust`](crate::reverse_code_gen::from_rust), and panics unless the two are equal.
//!
//! The source path does not expand macros, so an item a macro writes is not in the text. The
//! derive passes each item's own tokens too, and the check puts those of the macro-written
//! items a root reaches in front of the macro calls they come from ([`expanded_text`]).
//!
//! Each check is logged, once per type and settings, as a JSON line in
//! `$JSON_SCHEMA_RS_EQUIVALENCE_LOG/<pid>.jsonl` when that directory is set:
//! `{"file", "type", "outcome": "match" | "skip" | "mismatch", "kind", "message"}`. The macro
//! crate's `equivalence_report` test reads the log (`make test_reverse_equivalence`).

use crate::reverse_code_gen::from_rust::{ItemSkip, item_root};
use crate::reverse_code_gen::{GeneratedSchemaResult, ReverseCodeGenSettings, SchemaGenerator};
use json_schema_rs_reverse_core::source::{ScopeKind, SourceFile, SourceItem, SourceSpan, scan};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The directory the checks are logged in.
const LOG_ENV: &str = "JSON_SCHEMA_RS_EQUIVALENCE_LOG";

/// The kinds and names of nested modules and functions, outermost first.
type Scopes = Vec<(ScopeKind, &'static str)>;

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
    /// The item's own tokens, as the derive gets them (without its `derive` attributes).
    pub item: &'static str,
    /// The line (1-based) and column (1-based, in chars) of the outermost macro call the item
    /// comes from.
    pub call: (u32, u32),
}

/// A type the derives of this process have built a schema of, and its `type_name`.
#[derive(Debug, Clone, Copy)]
struct Declared {
    site: &'static Site,
    type_name: &'static str,
}

/// Every type [`declare`]d so far, the last one last. The derive builds a root before the check
/// does, so every type the root reaches is here by then.
static DECLARED: Mutex<Vec<Declared>> = Mutex::new(Vec::new());

/// The checks done so far in this process (type and settings), each one once.
static CHECKED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// The log file is written one line at a time.
static LOG: Mutex<()> = Mutex::new(());

/// Records where the type named `type_name` is declared.
pub fn declare(site: &'static Site, type_name: &'static str) {
    let mut declared = DECLARED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    declared.retain(|known: &Declared| {
        known.type_name != type_name
            || known.site.call != site.call
            || known.site.item != site.item
            || known.site.file != site.file
    });
    declared.push(Declared { site, type_name });
}

/// `root(generator)`, the derive's own `json_schema_root`, checked against the document the
/// source path builds for the same type (named by `type_name`, its
/// `type_name::<Self>()`) and settings.
///
/// # Panics
///
/// When the two differ.
pub fn checked_root(
    generator: SchemaGenerator,
    site: &'static Site,
    type_name: &'static str,
    root: impl FnOnce(SchemaGenerator) -> GeneratedSchemaResult,
) -> GeneratedSchemaResult {
    let settings = generator.settings().clone();
    let derived: GeneratedSchemaResult = root(generator);
    let key: String = format!(
        "{}:{}:{}:{:?}:{}:{type_name}:{settings:?}",
        site.file, site.line, site.column, site.call, site.item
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
    match source_root(Declared { site, type_name }, &settings) {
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

/// The root the source path builds for `root`, and its `type_name`.
fn source_root(
    root: Declared,
    settings: &ReverseCodeGenSettings,
) -> Result<(GeneratedSchemaResult, String), ItemSkip> {
    let (text, name): (String, Range<usize>) = expanded_text(root);
    item_root(
        &text,
        root.site.module_path,
        &name,
        root.type_name,
        settings,
    )
}

/// The names `declared`'s item is in, from the crate down to its own.
fn path_of(declared: Declared) -> Vec<&'static str> {
    let path: &str = declared
        .type_name
        .split('<')
        .next()
        .unwrap_or(declared.type_name);
    path.split("::").collect()
}

/// The text of `root`'s file with the macro-written items declared in it so far, and the byte
/// range `root`'s name is in (empty when the text does not have it).
///
/// Each such item goes in front of the macro call it comes from, inside the modules and
/// functions the macro writes around it (a module gets the imports the derive does not see:
/// `use super::*`, and the `BTreeMap` that `json_schema_to_rust!` imports in a module it writes). Two blocks may have types of one path: `root` comes first, then the
/// others of its call, the last built first (so the ones the derive has just built for `root`),
/// and a path that is taken is not put in again.
fn expanded_text(root: Declared) -> (String, Range<usize>) {
    let text: &str = root.site.text;
    let written: HashSet<(usize, usize)> = name_positions(text);
    let is_written = |site: &Site| written.contains(&(site.line, site.column));
    let mut items: Vec<Declared> = vec![root];
    {
        let declared = DECLARED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (same_call, others): (Vec<Declared>, Vec<Declared>) = declared
            .iter()
            .rev()
            .filter(|known: &&Declared| known.site.file == root.site.file)
            .partition(|known: &&Declared| known.site.call == root.site.call);
        items.extend(same_call.into_iter().chain(others));
    }
    let mut taken: HashSet<Vec<&str>> = HashSet::new();
    items.retain(|item: &Declared| !is_written(item.site) && taken.insert(path_of(*item)));
    let mut calls: BTreeMap<usize, Vec<Declared>> = BTreeMap::new();
    for item in items {
        let (line, column): (u32, u32) = item.site.call;
        if let Some(at) = byte_offset(text, line as usize, column as usize) {
            calls.entry(at).or_default().push(item);
        }
    }

    let mut root_at: Range<usize> = 0..0;
    let mut out: String = String::with_capacity(text.len());
    let mut copied: usize = 0;
    let file_name: Option<usize> = is_written(root.site)
        .then(|| byte_offset(text, root.site.line, root.site.column))
        .flatten();
    let scopes: Vec<Option<Vec<String>>> = call_scopes(text, calls.keys().copied());
    // The end of the text is a last piece to copy, with no items.
    let pieces = calls
        .into_iter()
        .zip(scopes)
        .chain([((text.len(), Vec::new()), None)]);
    for ((at, items), scope) in pieces {
        if let Some(name) = file_name.filter(|name: &usize| (copied..at).contains(name)) {
            let start: usize = out.len() + name - copied;
            root_at = start..start + 1;
        }
        out.push_str(&text[copied..at]);
        copied = at;
        let Some(scope) = scope else { continue };
        let mut by_scope: Vec<(Scopes, Vec<Declared>)> = Vec::new();
        for item in items {
            if let Some(inner) = scopes_from_macro(item, &scope) {
                match by_scope.iter_mut().find(|(known, _)| *known == inner) {
                    Some((_, items)) => items.push(item),
                    None => by_scope.push((inner, vec![item])),
                }
            }
        }
        for (inner, items) in by_scope {
            for (kind, name) in &inner {
                let head: String = match kind {
                    ScopeKind::Function => format!("fn {name}() {{\n"),
                    _ => {
                        format!("mod {name} {{ use super::*; use std::collections::BTreeMap;\n")
                    }
                };
                out.push_str(&head);
            }
            for item in items {
                let start: usize = out.len();
                out.push_str("#[derive(ToJsonSchema)]\n");
                out.push_str(item.site.item);
                out.push('\n');
                if item.site.call == root.site.call && item.type_name == root.type_name {
                    root_at = start..out.len();
                }
            }
            out.push_str(&"}".repeat(inner.len()));
            out.push('\n');
        }
    }
    (out, root_at)
}

/// Where the names of the items in `text` start (line and column, as [`Site`] has them).
fn name_positions(text: &str) -> HashSet<(usize, usize)> {
    let file: SourceFile = scan(text);
    file.items
        .iter()
        .filter_map(|item: &SourceItem| {
            let SourceSpan { start, .. } = file.position(item.input.ident.span())?;
            Some((start.line, start.column))
        })
        .collect()
}

/// The byte of `text` at `line` and `column` (1-based, in chars; a byte order mark is not
/// counted).
fn byte_offset(text: &str, line: usize, column: usize) -> Option<usize> {
    let bom: usize = text.len() - text.trim_start_matches('\u{feff}').len();
    let start: usize = match line.checked_sub(2) {
        None => bom,
        Some(newlines) => text.match_indices('\n').nth(newlines)?.0 + 1,
    };
    text[start..]
        .char_indices()
        .nth(column.checked_sub(1)?)
        .map(|(at, _): (usize, char)| start + at)
}

/// The names of the modules and functions around each of the byte offsets `calls` (ascending),
/// outermost first; `None` for a place the scan does not read items in.
fn call_scopes(text: &str, calls: impl Iterator<Item = usize>) -> Vec<Option<Vec<String>>> {
    const MARKER: &str = "__JsonSchemaRsCall";
    let mut marked: String = String::with_capacity(text.len());
    let mut copied: usize = 0;
    let mut count: usize = 0;
    for at in calls {
        marked.push_str(&text[copied..at]);
        let _ = write!(marked, "struct {MARKER}{count}; ");
        copied = at;
        count += 1;
    }
    marked.push_str(&text[copied..]);
    let file: SourceFile = scan(&marked);
    (0..count)
        .map(|index: usize| {
            let name: String = format!("{MARKER}{index}");
            let item: &SourceItem = file
                .items
                .iter()
                .find(|item: &&SourceItem| item.input.ident == name)?;
            Some(
                file.scope_path(item.scope)
                    .into_iter()
                    .map(ToString::to_string)
                    .collect(),
            )
        })
        .collect()
}

/// The modules and functions between the macro call, which is in the scopes `around` of its
/// file, and the item `declared` it writes. `None` when the text cannot have them (an item in a
/// closure, or in a file other than a crate's root, whose own module is not known here).
fn scopes_from_macro(declared: Declared, around: &[String]) -> Option<Scopes> {
    let is_crate_root: bool = Path::new(declared.site.file)
        .parent()
        .is_some_and(|directory: &Path| directory.ends_with("tests"));
    let path: Vec<&'static str> = path_of(declared);
    let (_, scopes): (&&str, &[&'static str]) = path.split_last()?;
    let modules: usize = declared.site.module_path.split("::").count();
    let start: usize = 1 + around.len();
    if !is_crate_root
        || scopes.len() < start
        || scopes[1..start] != *around
        || scopes.iter().any(|name: &&str| name.contains('{'))
    {
        return None;
    }
    Some(
        scopes
            .iter()
            .enumerate()
            .skip(start)
            .map(|(index, name): (usize, &&'static str)| {
                let kind: ScopeKind = if index < modules {
                    ScopeKind::Module { inline: true }
                } else {
                    ScopeKind::Function
                };
                (kind, *name)
            })
            .collect(),
    )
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
