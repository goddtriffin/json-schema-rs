//! Codegen on the schemas competitors test their own generators with (`make harvest`).
//!
//! `tests/harvest.json` names, per competitor clone under `research/repos/<lang>/<name>/`, the
//! directories holding its test schemas and their file extensions. `make harvest` first puts each
//! clone at its commit in `research/harvest-pins.txt`, so a run reads the same schemas everywhere;
//! `make harvest_update` moves the pins to the latest upstream commits.
//! Every such file under them, at any depth, is one reported test named `<lang>/<name>/<path>`:
//! it is parsed with the source's default draft for a document without `$schema`, then given to
//! [`generate_rust`] with default settings, from its own `file:` URI, so relative `$ref`s reach
//! its sibling files (a [`FileRetriever`] rooted at the clone). A `$ref` to another file's root
//! `$id` (`https://example.com/person.json`, or `/schemas/person.json` read against the file's own
//! URI) is served from that file, as the competitors' tests load every schema of a directory
//! together. The test passes when generation succeeds.
//!
//! The manifest also lists:
//!
//! - `exclude`: files under those directories that are not schemas to generate from (instances,
//!   expected output, configuration, schemas the competitor expects to be rejected), each with
//!   its reason; a key ending in `/` leaves out a whole directory;
//! - `xfail`: known failures, each with its `reason` (why the schema is invalid, or the issue that
//!   tracks it) and `errors`: every line of the failure must contain one of these texts, and each
//!   text must be in some line, so another failure of the same file still shows;
//! - `settings`: files read with an opt-in leniency on (`lenient_refs`, `lenient_booleans`),
//!   because the competitor reads their non-standard spelling, or with other files of their
//!   directory as further inputs (`inputs`), because a `$ref` names an `$id` inside one; every
//!   other file gets none.
//!
//! The run fails on an unexpected failure (another error than an `xfail` entry lists included), an
//! unexpected pass (an `xfail` entry that now generates: remove it), and a stale entry (an
//! `exclude` or `xfail` path, or a source directory, that does not exist, or a source without a
//! pin). Moving the pins can add, move or remove schemas: the run says which.
//!
//! The clones are not part of the repository, so every test is ignored and runs only with
//! `--ignored`: `make test` stays independent of them.

use fluent_uri::{Iri, IriRef};
use json_schema_rs::{
    CodeGenInput, CodeGenSettings, FileRetriever, JsonSchemaSettings, Retrieve, RetrieveError,
    Schema, SpecVersion, file_uri, generate_rust,
};
use libtest_mimic::{Arguments, Failed, Trial};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The manifest: the sources, then the files left out and the known failures, both keyed by
/// their path under `research/repos/`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    sources: Vec<Source>,
    exclude: BTreeMap<String, String>,
    xfail: BTreeMap<String, KnownFailure>,
    settings: BTreeMap<String, FileSettings>,
}

/// Why a file does not generate, and the texts its error lines contain.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownFailure {
    reason: String,
    errors: Vec<String>,
}

impl KnownFailure {
    /// Whether `error` is this failure and no other: every line contains one of the texts, and
    /// every text is in some line.
    fn matches(&self, error: &str) -> bool {
        error
            .lines()
            .all(|line| self.errors.iter().any(|text| line.contains(text.as_str())))
            && self
                .errors
                .iter()
                .all(|text| error.lines().any(|line| line.contains(text.as_str())))
    }
}

/// How one file is read.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSettings {
    #[serde(default)]
    lenient_refs: bool,
    #[serde(default)]
    lenient_booleans: bool,
    /// Files of the same directory given to codegen beside it.
    #[serde(default)]
    inputs: Vec<String>,
}

/// One competitor's test schemas.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    /// The clone, `<lang>/<name>` under `research/repos/`.
    clone: String,
    /// The draft the competitor reads a schema without `$schema` as.
    default_draft: String,
    /// The file extensions schemas have, without the dot (`json`; quicktype's are `schema`).
    extensions: Vec<String>,
    /// Directories under the clone whose files with those extensions are schemas, at any depth.
    dirs: Vec<String>,
}

/// Whether `exclude` leaves out the file `name`: by its path, or by a directory (a key ending in
/// `/`) it is under.
fn excluded(exclude: &BTreeMap<String, String>, name: &str) -> bool {
    exclude.contains_key(name)
        || exclude
            .keys()
            .any(|key| key.ends_with('/') && name.starts_with(key.as_str()))
}

/// The spec version a manifest's `default_draft` names.
fn spec_version(name: &str) -> SpecVersion {
    match name {
        "draft3" => SpecVersion::Draft03,
        "draft4" => SpecVersion::Draft04,
        "draft6" => SpecVersion::Draft06,
        "draft7" => SpecVersion::Draft07,
        "draft2019-09" => SpecVersion::Draft201909,
        "draft2020-12" => SpecVersion::Draft202012,
        other => panic!("harvest.json: unknown default_draft {other:?}"),
    }
}

/// Every file under `dir` with one of `extensions`, at any depth, sorted. Walks with an
/// explicit stack.
fn schema_files(dir: &Path, extensions: &[String]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = std::fs::read_dir(&current)
            .unwrap_or_else(|e| panic!("read directory {}: {e}", current.display()));
        for entry in entries {
            let path: PathBuf = entry.expect("directory entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extensions.iter().any(|wanted| wanted == extension))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The root `$id` (or draft-4 `id`) of each of a source's files, resolved against the file's
/// `file:` URI and without its fragment, mapped to the URIs of the files that declare it:
/// competitors load a directory of schemas and find a document by its `$id`, so a `$ref` to
/// `https://example.com/person.json` reaches the file whose `$id` that is.
type IdIndex = BTreeMap<String, Vec<String>>;

/// Adds `path`'s root identifier to `index`, when it has a valid one.
fn index_id(path: &Path, index: &mut IdIndex) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return;
    };
    let Some(id) = ["$id", "id"]
        .into_iter()
        .find_map(|key| root.get(key).and_then(serde_json::Value::as_str))
    else {
        return;
    };
    let Some(uri) = file_uri(path) else {
        return;
    };
    let base: Iri<&str> = Iri::parse(uri.as_str()).expect("a file URI is an absolute URI");
    let resolved: Option<Iri<String>> = IriRef::parse(id)
        .ok()
        .and_then(|id| id.resolve_against(&base).ok());
    if let Some(resolved) = resolved {
        let id: String = resolved.strip_fragment().normalize().into_string();
        index.entry(id).or_default().push(uri);
    }
}

/// How many leading characters `a` and `b` share.
fn common_prefix(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(a, b)| a == b).count()
}

/// Retrieves a document from the clone's files, or, when none is there, from the harvested file
/// whose `$id` names it; of several (each test directory has its own `person.json`), the one
/// nearest to the schema being generated.
struct HarvestRetriever {
    /// The `file:` URI of the schema being generated.
    schema: String,
    ids: Arc<IdIndex>,
    files: FileRetriever,
}

impl Retrieve for HarvestRetriever {
    fn retrieve(&self, uri: &str) -> Result<serde_json::Value, RetrieveError> {
        self.files.retrieve(uri).or_else(|error| {
            let nearest: Option<&String> = self.ids.get(uri).and_then(|files| {
                files
                    .iter()
                    .max_by_key(|file| common_prefix(file, &self.schema))
            });
            match nearest {
                Some(file) => self.files.retrieve(file),
                None => Err(error),
            }
        })
    }
}

/// Parses the schema at `path` and generates Rust from it.
fn generate(
    path: &Path,
    clone_root: &Path,
    ids: Arc<IdIndex>,
    default_draft: SpecVersion,
    file_settings: &FileSettings,
) -> Result<(), String> {
    let text: String =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(default_draft)
        .lenient_refs(file_settings.lenient_refs)
        .lenient_booleans(file_settings.lenient_booleans)
        .build();
    let uri_of = |path: &Path| -> Result<String, String> {
        file_uri(path).ok_or_else(|| format!("no file URI for {}", path.display()))
    };
    let schema: Schema = Schema::new_from_str(&text, &settings).map_err(|e| e.to_string())?;
    let uri: String = uri_of(path)?;
    let mut others: Vec<(String, Schema)> = Vec::new();
    for name in &file_settings.inputs {
        let path: PathBuf = path.with_file_name(name);
        let text: String =
            std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let schema: Schema = Schema::new_from_str(&text, &settings).map_err(|e| e.to_string())?;
        others.push((uri_of(&path)?, schema));
    }
    let mut input: CodeGenInput<'_> = CodeGenInput::new()
        .retriever(HarvestRetriever {
            schema: uri.clone(),
            ids,
            files: FileRetriever::new(clone_root),
        })
        .settings(settings)
        .schema_at(uri, &schema);
    for (uri, schema) in &others {
        input = input.schema_at(uri.clone(), schema);
    }
    generate_rust(input, &CodeGenSettings::default())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One schema file to generate from, with how it is read and whether it is a known failure.
struct Case {
    name: String,
    path: PathBuf,
    clone_root: PathBuf,
    ids: Arc<IdIndex>,
    draft: SpecVersion,
    settings: FileSettings,
    xfail: Option<KnownFailure>,
}

/// The trial for one schema: generation must succeed, or fail as its known failure says.
fn trial(case: Case) -> Trial {
    let Case {
        name,
        path,
        clone_root,
        ids,
        draft,
        settings,
        xfail,
    } = case;
    Trial::test(name, move || {
        let result: Result<(), String> = generate(&path, &clone_root, ids, draft, &settings);
        match (result, xfail) {
            (Ok(()), None) => Ok(()),
            (Err(error), None) => Err(Failed::from(error)),
            (Err(error), Some(known)) if known.matches(&error) => Ok(()),
            (Err(error), Some(known)) => Err(Failed::from(format!(
                "not the failure its xfail entry lists ({}; errors: {:?}):\n{error}",
                known.reason, known.errors
            ))),
            (Ok(()), Some(known)) => Err(Failed::from(format!(
                "unexpected pass: generation succeeds; remove its xfail entry ({})",
                known.reason
            ))),
        }
    })
}

/// The manifest's entries that name no file of `seen` (the harvested ones), and the known failures
/// that are excluded too.
fn stale_entries(manifest: &Manifest, seen: &BTreeSet<String>) -> Vec<String> {
    let mut stale: Vec<String> = Vec::new();
    for name in manifest
        .exclude
        .keys()
        .chain(manifest.xfail.keys())
        .chain(manifest.settings.keys())
    {
        let found: bool = if name.ends_with('/') {
            seen.iter().any(|seen| seen.starts_with(name.as_str()))
        } else {
            seen.contains(name)
        };
        if !found {
            stale.push(format!("manifest entry {name} names no harvested file"));
        }
    }
    for name in manifest.xfail.keys() {
        if excluded(&manifest.exclude, name) {
            stale.push(format!("{name} is both excluded and a known failure"));
        }
    }
    stale
}

fn main() {
    let args: Arguments = Arguments::from_args();
    if !args.ignored && !args.include_ignored {
        let trial: Trial = Trial::test("harvest (make harvest)", || Ok(())).with_ignored_flag(true);
        libtest_mimic::run(&args, vec![trial]).exit();
    }

    let crate_root: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repos: PathBuf = crate_root
        .join("../research/repos")
        .canonicalize()
        .expect("research/repos/ exists (run make harvest)");
    let manifest_text: String =
        std::fs::read_to_string(crate_root.join("tests/harvest.json")).expect("read harvest.json");
    let manifest: Manifest = serde_json::from_str(&manifest_text).expect("parse harvest.json");

    let mut trials: Vec<Trial> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stale: Vec<String> = Vec::new();
    let pins: String = std::fs::read_to_string(crate_root.join("../research/harvest-pins.txt"))
        .expect("read harvest-pins.txt");
    for source in &manifest.sources {
        if !pins
            .lines()
            .any(|line| line.split(' ').next() == Some(source.clone.as_str()))
        {
            stale.push(format!(
                "{} has no commit in research/harvest-pins.txt",
                source.clone
            ));
        }
        let clone_root: PathBuf = repos.join(&source.clone);
        let draft: SpecVersion = spec_version(&source.default_draft);
        let mut files: Vec<PathBuf> = Vec::new();
        for dir in &source.dirs {
            let dir_path: PathBuf = clone_root.join(dir);
            if dir_path.is_dir() {
                files.extend(schema_files(&dir_path, &source.extensions));
            } else {
                stale.push(format!(
                    "source directory {}/{dir} is missing (run make harvest)",
                    source.clone
                ));
            }
        }
        let mut ids: IdIndex = IdIndex::new();
        for path in &files {
            index_id(path, &mut ids);
        }
        let ids: Arc<IdIndex> = Arc::new(ids);
        for path in files {
            let relative: String = path
                .strip_prefix(&clone_root)
                .expect("file under its clone")
                .to_str()
                .expect("UTF-8 path")
                .replace('\\', "/");
            let name: String = format!("{}/{relative}", source.clone);
            if !seen.insert(name.clone()) {
                continue;
            }
            if excluded(&manifest.exclude, &name) {
                continue;
            }
            let xfail: Option<KnownFailure> = manifest.xfail.get(&name).cloned();
            let settings: FileSettings = manifest.settings.get(&name).cloned().unwrap_or_default();
            trials.push(trial(Case {
                name,
                path,
                clone_root: clone_root.clone(),
                ids: Arc::clone(&ids),
                draft,
                settings,
                xfail,
            }));
        }
    }
    stale.extend(stale_entries(&manifest, &seen));
    trials.push(Trial::test("harvest.json is current", move || {
        if stale.is_empty() {
            Ok(())
        } else {
            Err(Failed::from(stale.join("\n")))
        }
    }));
    // Ignored like the placeholder, so `--ignored` selects them.
    let trials: Vec<Trial> = trials
        .into_iter()
        .map(|trial| trial.with_ignored_flag(true))
        .collect();
    libtest_mimic::run(&args, trials).exit();
}
