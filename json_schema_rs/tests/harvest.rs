//! Codegen on the schemas competitors test their own generators with (`make harvest`).
//!
//! `tests/harvest.json` names, per competitor clone under `research/repos/<lang>/<name>/`
//! (`make research_clone`), the directories holding its test schemas and their file extensions.
//! Every such file under them, at any depth, is one reported test named `<lang>/<name>/<path>`:
//! it is parsed with the source's default draft for a document without `$schema`, then given to
//! [`generate_rust`] with default settings, from its own `file:` URI, so relative `$ref`s reach
//! its sibling files (a [`FileRetriever`] rooted at the clone). An absolute `$ref` to another
//! file's root `$id` (`https://example.com/person.json`) is served from that file, as the
//! competitors' tests load every schema of a directory together. The test passes when generation
//! succeeds.
//!
//! The manifest also lists:
//!
//! - `exclude`: files under those directories that are not schemas to generate from (instances,
//!   expected output, configuration, schemas the competitor expects to be rejected), each with
//!   its reason; a key ending in `/` leaves out a whole directory;
//! - `xfail`: known failures, each linked to the issue that tracks it;
//! - `settings`: files read with an opt-in leniency on (`lenient_refs`, `lenient_booleans`),
//!   because the competitor reads their non-standard spelling; every other file gets none.
//!
//! The run fails on an unexpected failure, an unexpected pass (an `xfail` entry that now
//! generates: remove it), and a stale entry (an `exclude` or `xfail` path, or a source
//! directory, that does not exist). Competitor clones track their latest upstream commit, so a
//! refresh can add, move or remove schemas: the run says which.
//!
//! The clones are not part of the repository, so every test is ignored and runs only with
//! `--ignored`: `make test` stays independent of them.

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
    xfail: BTreeMap<String, String>,
    settings: BTreeMap<String, FileSettings>,
}

/// The opt-in leniencies one file is read with.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSettings {
    #[serde(default)]
    lenient_refs: bool,
    #[serde(default)]
    lenient_booleans: bool,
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

/// The absolute root `$id` (or draft-4 `id`) of each of a source's files, without its fragment,
/// mapped to the file's `file:` URI: competitors load a directory of schemas and find a
/// document by its `$id`, so a `$ref` to `https://example.com/person.json` reaches the file
/// whose `$id` that is.
type IdIndex = BTreeMap<String, String>;

/// Adds `path`'s root identifier to `index` when it is an absolute URI (the first file to claim
/// one keeps it).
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
    let id: &str = id.split_once('#').map_or(id, |(base, _)| base);
    let absolute: bool = id
        .split_once(':')
        .is_some_and(|(scheme, _)| !scheme.is_empty() && !scheme.contains('/'));
    if let (true, Some(uri)) = (absolute, file_uri(path)) {
        index.entry(id.to_string()).or_insert(uri);
    }
}

/// Retrieves a document named by a harvested file's `$id` from that file, any other from the
/// clone's files.
struct HarvestRetriever {
    ids: Arc<IdIndex>,
    files: FileRetriever,
}

impl Retrieve for HarvestRetriever {
    fn retrieve(&self, uri: &str) -> Result<serde_json::Value, RetrieveError> {
        let base: &str = uri.split_once('#').map_or(uri, |(base, _)| base);
        match self.ids.get(base) {
            Some(file) => self.files.retrieve(file),
            None => self.files.retrieve(uri),
        }
    }
}

/// Parses the schema at `path` and generates Rust from it.
fn generate(
    path: &Path,
    clone_root: &Path,
    ids: Arc<IdIndex>,
    default_draft: SpecVersion,
    file_settings: FileSettings,
) -> Result<(), String> {
    let text: String =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(default_draft)
        .lenient_refs(file_settings.lenient_refs)
        .lenient_booleans(file_settings.lenient_booleans)
        .build();
    let schema: Schema = Schema::new_from_str(&text, &settings).map_err(|e| e.to_string())?;
    let uri: String =
        file_uri(path).ok_or_else(|| format!("no file URI for {}", path.display()))?;
    let input: CodeGenInput<'_> = CodeGenInput::new()
        .retriever(HarvestRetriever {
            ids,
            files: FileRetriever::new(clone_root),
        })
        .settings(settings)
        .schema_at(uri, &schema);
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
    xfail: Option<String>,
}

/// The trial for one schema: generation must succeed, or fail when it is a known failure.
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
        let result: Result<(), String> = generate(&path, &clone_root, ids, draft, settings);
        match (result, xfail) {
            (Ok(()), None) | (Err(_), Some(_)) => Ok(()),
            (Err(error), None) => Err(Failed::from(error)),
            (Ok(()), Some(issue)) => Err(Failed::from(format!(
                "unexpected pass: generation succeeds; remove its xfail entry ({issue})"
            ))),
        }
    })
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
        .expect("research/repos/ exists (run make research_clone)");
    let manifest_text: String =
        std::fs::read_to_string(crate_root.join("tests/harvest.json")).expect("read harvest.json");
    let manifest: Manifest = serde_json::from_str(&manifest_text).expect("parse harvest.json");

    let mut trials: Vec<Trial> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stale: Vec<String> = Vec::new();
    for source in &manifest.sources {
        let clone_root: PathBuf = repos.join(&source.clone);
        let draft: SpecVersion = spec_version(&source.default_draft);
        let mut files: Vec<PathBuf> = Vec::new();
        for dir in &source.dirs {
            let dir_path: PathBuf = clone_root.join(dir);
            if dir_path.is_dir() {
                files.extend(schema_files(&dir_path, &source.extensions));
            } else {
                stale.push(format!(
                    "source directory {}/{dir} is missing (run make research_clone)",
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
            let xfail: Option<String> = manifest.xfail.get(&name).cloned();
            let settings: FileSettings = manifest.settings.get(&name).copied().unwrap_or_default();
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
