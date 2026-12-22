use super::stderr::{Problem, write_diagnostic};
use super::yaml;
use json_schema_rs::diagnostics::{self, HasDiagnostic, Severity};
use json_schema_rs::sanitizers::unique_module_names;
use json_schema_rs::skip_bom_bytes;
use json_schema_rs::{
    Dialect, DialectWarning, InputFormat, InstanceParseError, InstanceSettings, JsonSchemaSettings,
    Schema, file_path, file_uri, instance_value_from_slice, resolve_dialect,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The name stdin's schema is generated under (`stdin.rs`).
const STDIN_NAME: &str = "stdin";

/// A file or directory argument (the value parser of every flag that names one): a plain path, or
/// a `file:` URI ([RFC 8089](https://www.rfc-editor.org/rfc/rfc8089)) of an absolute local path
/// (`file:///a/b%20c.json`, `file://localhost/a.json`, `file:///C:/a.json` on Windows), read as
/// that path. Another `scheme://` URI is refused: these flags read local files only.
pub(crate) fn path_arg(text: &str) -> Result<PathBuf, String> {
    let scheme: Option<&str> = text
        .split_once(':')
        .map(|(scheme, _)| scheme)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file"));
    if scheme.is_none() {
        // `C:\a` is a Windows path, not a URI: a scheme is two or more characters (`http://...`).
        if let Some((scheme, rest)) = text.split_once("://")
            && scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && !rest.is_empty()
        {
            return Err(format!(
                "only local files are read here, not {scheme}: URIs; give a path or a file: URI"
            ));
        }
        return Ok(PathBuf::from(text));
    }
    // A query or fragment names nothing in a file; dropping it would read a file other than the
    // one the URI means (`?` and `#` in a file name are percent-encoded).
    if text.contains(['?', '#']) {
        return Err(
            "the file: URI has a query or fragment, which no file has; percent-encode a ? or # in the file name (%3F, %23)"
                .to_string(),
        );
    }
    let path: PathBuf =
        file_path(text).map_err(|reason| format!("the file: URI names no local file: {reason}"))?;
    if !path.is_absolute() {
        return Err(
            "the file: URI holds a relative path; write file:///absolute/path or a plain path"
                .to_string(),
        );
    }
    Ok(path)
}

pub(crate) fn read_schema_from_reader<R: Read>(
    mut r: R,
    schema_settings: &JsonSchemaSettings,
) -> Result<Schema, Vec<Problem>> {
    let mut buf: Vec<u8> = Vec::new();
    r.read_to_end(&mut buf).map_err(|e| {
        vec![Problem::new(
            diagnostics::READ_FAILED,
            format!("failed to read schema: {e}"),
        )]
    })?;
    Schema::new_from_slice(&buf, schema_settings).map_err(|e| Problem::each(&e))
}

/// `settings` for the document at `path`: an `OpenAPI` document's own file URI is set, so a `$ref`
/// that spells out its file name is local.
pub(crate) fn with_openapi_document_uri<'a>(
    path: &Path,
    settings: &'a JsonSchemaSettings,
) -> Cow<'a, JsonSchemaSettings> {
    if settings.input_format == InputFormat::OpenApi
        && path.as_os_str() != "-"
        && let Some(uri) = path.canonicalize().ok().as_deref().and_then(file_uri)
    {
        let mut settings: JsonSchemaSettings = settings.clone();
        settings.openapi_document_uri = Some(uri);
        Cow::Owned(settings)
    } else {
        Cow::Borrowed(settings)
    }
}

/// Reads and parses a schema document (`-` is stdin). Its dialect warnings wait for
/// [`print_dialect_warnings`], once every document is read.
pub(crate) fn read_schema_from_path(
    path: &Path,
    schema_settings: &JsonSchemaSettings,
) -> Result<Schema, Vec<Problem>> {
    let settings: Cow<'_, JsonSchemaSettings> = with_openapi_document_uri(path, schema_settings);
    let schema_settings: &JsonSchemaSettings = &settings;
    let schema: Schema = if path.as_os_str() == "-" {
        read_schema_from_reader(io::stdin(), schema_settings)?
    } else if is_yaml(path) {
        let bytes: Vec<u8> = fs::read(path).map_err(|e| vec![open_failed(&e)])?;
        let value: serde_json::Value = yaml::from_slice(&bytes).map_err(|e| {
            vec![Problem::new(
                diagnostics::INVALID_YAML,
                format!("invalid YAML schema: {e}"),
            )]
        })?;
        Schema::new_from_serde_value(&value, schema_settings).map_err(|e| Problem::each(&e))?
    } else {
        let f = File::open(path).map_err(|e| vec![open_failed(&e)])?;
        read_schema_from_reader(f, schema_settings)?
    };
    if let Some(object) = schema.as_object() {
        resolve_dialect(object, schema_settings).map_err(|e| vec![Problem::of(&e)])?;
    }
    Ok(schema)
}

/// Prints each document's dialect warnings to stderr (`warning: <path>: ...`). Documents are
/// (path, schema, the `file:` URI it was read from). An unknown `$schema` that names one of the
/// documents (by that URI or its root `$id`) is no warning: the registry reads that document as a
/// custom metaschema (DESIGN.md, *Custom metaschemas and `$vocabulary`*).
pub(crate) fn print_dialect_warnings(
    documents: &[(&Path, &Schema, Option<&str>)],
    schema_settings: &JsonSchemaSettings,
) {
    let known: BTreeSet<&str> = documents
        .iter()
        .flat_map(|(_, schema, uri)| {
            // A document root is named in its own draft's id keyword (draft 4's `id`).
            let id: Option<&str> = schema.as_object().and_then(|o| {
                let dialect: Dialect = resolve_dialect(o, schema_settings).ok()?.dialect;
                o.id_in(dialect)
            });
            uri.iter().copied().chain(id)
        })
        .map(|uri| uri.trim_end_matches('#'))
        .collect();
    for (path, schema, _) in documents {
        let Some(object) = schema.as_object() else {
            continue;
        };
        let Ok(resolved) = resolve_dialect(object, schema_settings) else {
            continue;
        };
        for warning in resolved.warnings {
            if let DialectWarning::UnknownSchemaUri { uri, .. } = &warning
                && known.contains(uri.trim_end_matches('#'))
            {
                continue;
            }
            write_diagnostic(
                Severity::Warning,
                warning.diagnostic(),
                format_args!("{}: {warning}", display_schema_path(path)),
            );
        }
    }
}

pub(crate) fn display_schema_path(path: &Path) -> String {
    if path.as_os_str() == "-" {
        "stdin".to_string()
    } else {
        path.display().to_string()
    }
}

/// A schema file that could not be opened or read.
fn open_failed(e: &io::Error) -> Problem {
    Problem::new(
        diagnostics::READ_FAILED,
        format!("failed to open schema file: {e}"),
    )
}

pub(crate) fn read_payload_from_reader<R: Read>(
    mut r: R,
    settings: &InstanceSettings,
) -> Result<serde_json::Value, Problem> {
    let mut buf: Vec<u8> = Vec::new();
    r.read_to_end(&mut buf).map_err(|e| {
        Problem::new(
            diagnostics::READ_FAILED,
            format!("failed to read payload: {e}"),
        )
    })?;
    parse_payload(&buf, settings)
}

pub(crate) fn read_payload_from_path(
    path: &Path,
    settings: &InstanceSettings,
) -> Result<serde_json::Value, Problem> {
    let bytes: Vec<u8> = fs::read(path).map_err(|e| {
        Problem::new(
            diagnostics::READ_FAILED,
            format!("failed to open payload file: {e}"),
        )
    })?;
    if is_yaml(path) {
        yaml::from_slice(&bytes).map_err(|e| {
            Problem::new(
                diagnostics::INVALID_YAML,
                format!("invalid YAML payload: {e}"),
            )
        })
    } else {
        parse_payload(&bytes, settings)
    }
}

/// Parses a payload's JSON text: a repeated key keeps its last value, or with
/// `--reject-duplicate-keys` is a problem.
fn parse_payload(bytes: &[u8], settings: &InstanceSettings) -> Result<serde_json::Value, Problem> {
    instance_value_from_slice(bytes, settings).map_err(|error| match error {
        InstanceParseError::InvalidJson(e) => json_problem("payload", &e),
        InstanceParseError::DuplicateKey(_) => Problem::new(
            error.diagnostic(),
            format!("the payload repeats a key: {error}"),
        ),
    })
}

/// Parses JSON text that is neither a schema nor a payload (after a byte order mark), naming what
/// it is in the problem. A repeated key keeps its last value.
pub(crate) fn parse_json(bytes: &[u8], what: &str) -> Result<serde_json::Value, Problem> {
    serde_json::from_slice(skip_bom_bytes(bytes)).map_err(|e| json_problem(what, &e))
}

/// JSON text, named by `what` it is (`payload`, `schema`), that could not be read.
pub(crate) fn json_problem(what: &str, error: &serde_json::Error) -> Problem {
    Problem::new(
        diagnostics::INVALID_JSON,
        format!("invalid JSON {what}: {error}"),
    )
}

/// Whether a file (given on the command line, or a `file:` document a `$ref` names) is read as
/// YAML. Stdin and `http:` / `https:` documents stay JSON (DESIGN.md, *CLI `validate`*).
pub(crate) fn is_yaml(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"))
}

/// An INPUT that names no readable file or directory.
fn input_failed(message: String) -> Problem {
    Problem::new(diagnostics::READ_FAILED, message)
}

/// Every `.json` file under `dir`, with its path relative to `dir`, sorted by that path so the
/// output names do not depend on the order the file system lists entries in.
fn find_schema_files_under(dir: &Path) -> Result<Vec<(PathBuf, PathBuf)>, Problem> {
    let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = fs::read_dir(&current)
            .map_err(|e| input_failed(format!("failed to read dir {}: {e}", current.display())))?;
        for entry in entries {
            let entry = entry.map_err(|e| input_failed(format!("failed to read entry: {e}")))?;
            let path: PathBuf = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "json") {
                let relative: PathBuf = path
                    .strip_prefix(dir)
                    .map_err(|e| input_failed(format!("schema path not under input dir: {e}")))?
                    .to_path_buf();
                out.push((path, relative));
            }
        }
    }
    out.sort_by(|(_, a), (_, b)| a.cmp(b));
    Ok(out)
}

/// The INPUTs (files, directories or `-`) as (input path, output path relative to the output
/// directory), each file once by its canonical path. A file input goes in the output root, and a
/// directory input's files keep their paths under it.
pub(crate) fn collect_schema_entries(
    inputs: &[PathBuf],
) -> Result<Vec<(PathBuf, PathBuf)>, Problem> {
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    // Each input with its path as written relative to the output directory (`a-b/type.json`).
    let mut entries: Vec<(PathBuf, PathBuf)> = Vec::new();
    for path in inputs {
        if path.as_os_str() == "-" {
            entries.push((PathBuf::from("-"), PathBuf::from(STDIN_NAME)));
            continue;
        }
        if path.is_file() {
            let canonical = path
                .canonicalize()
                .map_err(|e| input_failed(format!("{}: {e}", path.display())))?;
            if seen.insert(canonical.clone()) {
                let name: PathBuf = PathBuf::from(path.file_name().unwrap_or_default());
                entries.push((canonical, name));
            }
        } else if path.is_dir() {
            let canonical = path
                .canonicalize()
                .map_err(|e| input_failed(format!("{}: {e}", path.display())))?;
            let files = find_schema_files_under(&canonical)?;
            for (file_path, relative) in files {
                let canonical_file = file_path
                    .canonicalize()
                    .map_err(|e| input_failed(format!("{}: {e}", file_path.display())))?;
                if seen.insert(canonical_file.clone()) {
                    entries.push((canonical_file, relative));
                }
            }
        } else {
            return Err(input_failed(format!(
                "not a file or directory: {}",
                path.display()
            )));
        }
    }
    let relatives: Vec<PathBuf> = entries
        .iter()
        .map(|(_, relative)| relative.clone())
        .collect();
    Ok(entries
        .into_iter()
        .map(|(input, _)| input)
        .zip(output_relatives(&relatives))
        .collect())
}

/// A file or subdirectory of an input directory, which becomes a module of its output directory.
enum Child {
    /// A subdirectory, by its input path.
    Dir(PathBuf),
    /// A file, by its index in the relative input paths.
    File(usize),
}

/// The output path (`a_b/type_mod.rs`) of each relative input path (`a-b/type.json`), in order.
/// Every directory and file stem becomes a module name unique in its directory
/// ([`unique_module_names`] over all of the directory's entries), so each `mod.rs` declares
/// distinct modules that are valid identifiers, an already-valid name never changes when a file
/// is added, and a file never shares a name, in any case, with a directory beside it (`sub.rs`
/// beside `sub/mod.rs` would be ambiguous). Two input directories with the same path share one
/// output directory.
fn output_relatives(relatives: &[PathBuf]) -> Vec<PathBuf> {
    // Each input directory (as written) → its entries in input order, each with its unsanitized
    // name (a directory name or file stem).
    let mut children: BTreeMap<PathBuf, Vec<(String, Child)>> =
        BTreeMap::from([(PathBuf::new(), Vec::new())]);
    for (index, relative) in relatives.iter().enumerate() {
        let components: Vec<&OsStr> = relative
            .components()
            .map(std::path::Component::as_os_str)
            .collect();
        let (file, parents): (&&OsStr, &[&OsStr]) =
            components.split_last().expect("an input path names a file");
        let mut input_dir: PathBuf = PathBuf::new();
        for parent in parents {
            let child: PathBuf = input_dir.join(parent);
            if !children.contains_key(&child) {
                children
                    .get_mut(&input_dir)
                    .expect("a directory is listed before its children")
                    .push((
                        parent.to_string_lossy().into_owned(),
                        Child::Dir(child.clone()),
                    ));
                children.insert(child.clone(), Vec::new());
            }
            input_dir = child;
        }
        let stem: String = Path::new(file)
            .file_stem()
            .unwrap_or(file)
            .to_string_lossy()
            .into_owned();
        children
            .get_mut(&input_dir)
            .expect("a file's directory is listed before it")
            .push((stem, Child::File(index)));
    }
    // A directory's path sorts before its subdirectories', so each is named before its children.
    let mut output_dirs: BTreeMap<PathBuf, PathBuf> =
        BTreeMap::from([(PathBuf::new(), PathBuf::new())]);
    let mut outputs: Vec<PathBuf> = vec![PathBuf::new(); relatives.len()];
    for (input_dir, entries) in &children {
        let output_dir: PathBuf = output_dirs
            .get(input_dir)
            .expect("a directory is named before its children")
            .clone();
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        for ((_, child), name) in entries.iter().zip(unique_module_names(&names)) {
            match child {
                Child::Dir(dir) => {
                    output_dirs.insert(dir.clone(), output_dir.join(name));
                }
                Child::File(index) => {
                    if let Some(output) = outputs.get_mut(*index) {
                        *output = output_dir.join(format!("{name}.rs"));
                    }
                }
            }
        }
    }
    outputs
}

/// Each output directory (relative; the root is empty) → the modules its `mod.rs` declares:
/// its files' stems and its subdirectories.
pub(crate) fn mod_rs_content_by_dir(
    output_relatives: &[PathBuf],
) -> BTreeMap<PathBuf, BTreeSet<String>> {
    let mut by_dir: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for rel in output_relatives {
        let components: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        let Some((file, dirs)) = components.split_last() else {
            continue;
        };
        let module_name: String = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("schema")
            .to_string();
        let mut dir: PathBuf = PathBuf::new();
        for sub in dirs {
            by_dir.entry(dir.clone()).or_default().insert(sub.clone());
            dir.push(sub);
        }
        by_dir.entry(dir).or_default().insert(module_name);
    }
    by_dir
}

/// Writes a `mod.rs` in `output_dir` and in every subdirectory, declaring its modules. With
/// `has_shared`, each subdirectory's `mod.rs` re-exports its parent's `shared` (DESIGN.md,
/// *Entry points*).
pub(crate) fn write_mod_rs_files(
    output_dir: &Path,
    output_relatives: &[PathBuf],
    has_shared: bool,
    header: Option<&str>,
) -> Result<(), Problem> {
    let by_dir = mod_rs_content_by_dir(output_relatives);
    for (dir_rel, modules) in by_dir {
        let is_root: bool = dir_rel.as_os_str().is_empty();
        let mod_rs_path = if is_root {
            output_dir.join("mod.rs")
        } else {
            output_dir.join(&dir_rel).join("mod.rs")
        };
        if let Some(parent) = mod_rs_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                write_failed(format!(
                    "failed to create output dir {}: {e}",
                    parent.display()
                ))
            })?;
        }
        let mut content: String = String::new();
        if let Some(header) = header {
            for line in header.lines() {
                content.push_str("//");
                if !line.is_empty() {
                    content.push(' ');
                    content.push_str(line);
                }
                content.push('\n');
            }
            content.push('\n');
        }
        for name in &modules {
            content.push_str("pub mod ");
            content.push_str(name);
            content.push_str(";\n");
        }
        if has_shared && !is_root {
            content.push_str("\npub use super::shared;\n");
        }
        let mut f = File::create(&mod_rs_path).map_err(|e| {
            write_failed(format!("failed to create {}: {e}", mod_rs_path.display()))
        })?;
        f.write_all(content.as_bytes())
            .map_err(|e| write_failed(format!("failed to write {}: {e}", mod_rs_path.display())))?;
        f.flush()
            .map_err(|e| write_failed(format!("failed to flush {}: {e}", mod_rs_path.display())))?;
    }
    Ok(())
}

/// A generated file that could not be written.
fn write_failed(message: String) -> Problem {
    Problem::new(diagnostics::CODEGEN_WRITE_FAILED, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_arg_keeps_a_plain_path() {
        let expected: Result<PathBuf, String> = Ok(PathBuf::from("dir/a:b.json"));
        let actual: Result<PathBuf, String> = path_arg("dir/a:b.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_keeps_stdin() {
        let expected: Result<PathBuf, String> = Ok(PathBuf::from("-"));
        let actual: Result<PathBuf, String> = path_arg("-");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_keeps_a_windows_drive_path() {
        let expected: Result<PathBuf, String> = Ok(PathBuf::from("C://a.json"));
        let actual: Result<PathBuf, String> = path_arg("C://a.json");
        assert_eq!(expected, actual);
    }

    #[cfg(unix)]
    #[test]
    fn path_arg_reads_a_file_uri_as_its_path() {
        let expected: Result<PathBuf, String> = Ok(PathBuf::from("/a/b c.json"));
        let actual: Result<PathBuf, String> = path_arg("file:///a/b%20c.json");
        assert_eq!(expected, actual);
    }

    #[cfg(unix)]
    #[test]
    fn path_arg_reads_a_file_uri_with_the_localhost_authority() {
        let expected: Result<PathBuf, String> = Ok(PathBuf::from("/a.json"));
        let actual: Result<PathBuf, String> = path_arg("FILE://localhost/a.json");
        assert_eq!(expected, actual);
    }

    #[cfg(windows)]
    #[test]
    fn path_arg_reads_a_file_uri_with_a_drive_letter() {
        let expected: Result<PathBuf, String> = Ok(PathBuf::from("C:/a/b c.json"));
        let actual: Result<PathBuf, String> = path_arg("file:///C:/a/b%20c.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_refuses_a_relative_file_uri() {
        let expected: Result<PathBuf, String> = Err(
            "the file: URI holds a relative path; write file:///absolute/path or a plain path"
                .to_string(),
        );
        let actual: Result<PathBuf, String> = path_arg("file:a.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_refuses_a_file_uri_of_another_host() {
        let expected: Result<PathBuf, String> = Err(
            "the file: URI names no local file: it names the host \"example.com\"; only local files are read"
                .to_string(),
        );
        let actual: Result<PathBuf, String> = path_arg("file://example.com/a.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_refuses_an_encoded_slash() {
        let expected: Result<PathBuf, String> = Err(
            "the file: URI names no local file: its path encodes a path separator (%2F) inside a segment, which no file name holds"
                .to_string(),
        );
        let actual: Result<PathBuf, String> = path_arg("file:///d%2Fe/a.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_refuses_a_query() {
        let expected: Result<PathBuf, String> = Err(
            "the file: URI has a query or fragment, which no file has; percent-encode a ? or # in the file name (%3F, %23)"
                .to_string(),
        );
        let actual: Result<PathBuf, String> = path_arg("file:///a.json?q=1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_refuses_a_fragment() {
        let expected: Result<PathBuf, String> = Err(
            "the file: URI has a query or fragment, which no file has; percent-encode a ? or # in the file name (%3F, %23)"
                .to_string(),
        );
        let actual: Result<PathBuf, String> = path_arg("file:///a.json#frag");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_reports_why_a_path_is_not_utf8() {
        let expected: Result<PathBuf, String> =
            Err("the file: URI names no local file: its decoded path is not UTF-8".to_string());
        let actual: Result<PathBuf, String> = path_arg("file:///a%FF.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_arg_refuses_another_scheme() {
        let expected: Result<PathBuf, String> = Err(
            "only local files are read here, not https: URIs; give a path or a file: URI"
                .to_string(),
        );
        let actual: Result<PathBuf, String> = path_arg("https://example.com/a.json");
        assert_eq!(expected, actual);
    }

    /// The output paths of `relatives`, as strings.
    fn outputs(relatives: &[&str]) -> Vec<String> {
        let relatives: Vec<PathBuf> = relatives.iter().map(PathBuf::from).collect();
        output_relatives(&relatives)
            .iter()
            .map(|path: &PathBuf| path.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn output_relatives_plain_names_unchanged() {
        let expected: Vec<&str> = vec!["a.rs", "sub/b.rs"];
        let actual: Vec<String> = outputs(&["a.json", "sub/b.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_keyword_file_and_directory_get_mod_suffix() {
        let expected: Vec<&str> = vec!["type_mod.rs", "crate_mod/enum_mod.rs"];
        let actual: Vec<String> = outputs(&["type.json", "crate/enum.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_hyphenated_and_leading_digit_names() {
        let expected: Vec<&str> = vec!["schema_1.rs", "sub_dir/schema_2.rs", "schema_3d.rs"];
        let actual: Vec<String> = outputs(&["schema-1.json", "sub-dir/schema-2.json", "3d.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_same_stem_in_one_directory_numbered() {
        let expected: Vec<&str> = vec!["item.rs", "item_2.rs", "type_mod_2.rs", "type_mod.rs"];
        let actual: Vec<String> =
            outputs(&["item.json", "item.json", "type.json", "type_mod.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_same_stem_in_different_directories_kept() {
        let expected: Vec<&str> = vec!["a/item.rs", "b/item.rs"];
        let actual: Vec<String> = outputs(&["a/item.json", "b/item.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_directories_equal_after_sanitizing_numbered() {
        let expected: Vec<&str> = vec!["a_b_2/x.rs", "a_b/y.rs", "a_b_2/z.rs"];
        let actual: Vec<String> = outputs(&["a-b/x.json", "a_b/y.json", "a-b/z.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_file_and_directory_differing_in_case_differ() {
        let expected: Vec<&str> = vec!["Sub.rs", "sub_2/x.rs"];
        let actual: Vec<String> = outputs(&["Sub.json", "sub/x.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_directory_differing_in_case_first() {
        let expected: Vec<&str> = vec!["sub/x.rs", "Sub_2.rs"];
        let actual: Vec<String> = outputs(&["sub/x.json", "Sub.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_adding_a_file_keeps_valid_names() {
        let expected: Vec<&str> = vec!["a_b_2.rs", "type_mod_2.rs", "a_b.rs", "type_mod.rs"];
        let actual: Vec<String> = outputs(&["a-b.json", "type.json", "a_b.json", "type_mod.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_file_and_directory_of_one_name_differ() {
        let expected: Vec<&str> = vec!["sub.rs", "sub_2/x.rs"];
        let actual: Vec<String> = outputs(&["sub.json", "sub/x.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_shared_is_never_a_schema_module() {
        let expected: Vec<&str> = vec!["shared_2.rs", "sub/shared_2.rs"];
        let actual: Vec<String> = outputs(&["shared.json", "sub/shared.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn output_relatives_underscore_and_stdin() {
        let expected: Vec<&str> = vec!["__mod.rs", "stdin.rs", "stdin_2.rs"];
        let actual: Vec<String> = outputs(&["_.json", STDIN_NAME, "stdin.json"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn find_schema_files_under_sorted_by_relative_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        for name in [
            "z.json", "a_b.json", "a-b.json", "m/x.json", "a.json", "m.json", "note.txt",
        ] {
            let path: PathBuf = dir.path().join(name);
            fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
            fs::write(&path, "{}").expect("write file");
        }
        let expected: Vec<PathBuf> = [
            "a-b.json", "a.json", "a_b.json", "m/x.json", "m.json", "z.json",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let actual: Vec<PathBuf> = find_schema_files_under(dir.path())
            .expect("walk")
            .into_iter()
            .map(|(_, relative)| relative)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn mod_rs_content_by_dir_single_root_file() {
        let paths = vec![PathBuf::from("a.rs")];
        let actual = mod_rs_content_by_dir(&paths);
        let mut expected: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
        expected
            .entry(PathBuf::new())
            .or_default()
            .insert("a".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn mod_rs_content_by_dir_root_and_subdir() {
        let paths = vec![
            PathBuf::from("schema_1.rs"),
            PathBuf::from("sub_dir/schema_2.rs"),
        ];
        let actual: BTreeMap<PathBuf, BTreeSet<String>> = mod_rs_content_by_dir(&paths);
        let expected: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::from([
            (
                PathBuf::new(),
                BTreeSet::from(["schema_1".to_string(), "sub_dir".to_string()]),
            ),
            (
                PathBuf::from("sub_dir"),
                BTreeSet::from(["schema_2".to_string()]),
            ),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn mod_rs_content_by_dir_two_levels_deep() {
        let paths: Vec<PathBuf> = vec![PathBuf::from("a/b/c.rs")];
        let actual: BTreeMap<PathBuf, BTreeSet<String>> = mod_rs_content_by_dir(&paths);
        let expected: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::from([
            (PathBuf::new(), BTreeSet::from(["a".to_string()])),
            (PathBuf::from("a"), BTreeSet::from(["b".to_string()])),
            (PathBuf::from("a/b"), BTreeSet::from(["c".to_string()])),
        ]);
        assert_eq!(expected, actual);
    }
}
