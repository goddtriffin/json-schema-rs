//! The jsonschemars.com playground's core.
//!
//! [`validate`] takes the documents the page holds (one or more schema documents, any number of
//! instances, the settings) and returns a [`Report`]: the schema's problems or each instance's
//! verdict, every message placed at a line and column of the document it is about. [`html`]
//! renders a report; the server renders the first view with it and the page's worker renders
//! every later one, so both draw the same markup. [`codegen`] does the same for the codegen
//! playground: schema documents in, the Rust the library generates for them out; `reverse` (the
//! `reverse` feature) for the reverse codegen playground: Rust source in, its JSON Schema out.
//! [`app`] is the engine app the worker runs, for every page.
//!
//! Nothing here reads files or the network: a `$ref` reaches only the documents given.

pub mod app;
mod clock;
pub mod codegen;
pub mod html;
pub mod locate;
#[cfg(feature = "reverse")]
pub mod reverse;
#[cfg(feature = "wasm")]
mod wasm;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::num::NonZeroUsize;

use json_schema_rs::diagnostics::{self, Diagnostic, HasDiagnostic};
use json_schema_rs::{
    CompiledSchema, FormatMode, InstanceParseError, InstanceSettings, JsonSchemaSettings,
    JsonSchemaSettingsBuilder, Registry, RegistryBuilder, Schema, SpecVersion, ValidationError,
    ValidationErrorKind, instance_value_from_str, schema_value_from_str,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use locate::Position;

/// The most errors reported per instance. A page of errors is enough to act on; the rest would
/// only cost time on every keystroke.
pub const MAX_ERRORS: usize = 100;

/// The most errors a validation records, `anyOf` / `oneOf` causes included, which [`MAX_ERRORS`]
/// does not count and the page does not show: about a hundred for each error it does.
const ERROR_LIMIT: usize = 10_000;

/// The URI a document named `name` is given to the registry under. Relative `$ref`s between the
/// documents resolve against it, so `{"$ref": "address.json"}` reaches the document named
/// `address.json`, as it would on disk.
#[must_use]
pub fn document_uri(name: &str) -> String {
    let encoded: String = name
        .split('/')
        .map(encode_segment)
        .collect::<Vec<String>>()
        .join("/");
    format!("file:///playground/{encoded}")
}

fn encode_segment(segment: &str) -> String {
    let mut out: String = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A document the page holds: its name (a file's path inside the folder it came from, or the
/// editor's default name) and its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub name: String,
    pub text: String,
}

impl Document {
    #[must_use]
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            text: text.into(),
        }
    }
}

/// Which draft a schema without `$schema` follows, or every schema follows when forced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dialect {
    /// Each document's `$schema`; 2020-12 without one.
    #[default]
    Auto,
    #[serde(rename = "draft-00")]
    Draft00,
    #[serde(rename = "draft-01")]
    Draft01,
    #[serde(rename = "draft-02")]
    Draft02,
    #[serde(rename = "draft-03")]
    Draft03,
    #[serde(rename = "draft-04")]
    Draft04,
    #[serde(rename = "draft-05")]
    Draft05,
    #[serde(rename = "draft-06")]
    Draft06,
    #[serde(rename = "draft-07")]
    Draft07,
    #[serde(rename = "2019-09")]
    Draft201909,
    #[serde(rename = "2020-12")]
    Draft202012,
}

impl Dialect {
    /// Every choice, in the order the selector lists them.
    pub const ALL: [Dialect; 11] = [
        Dialect::Auto,
        Dialect::Draft202012,
        Dialect::Draft201909,
        Dialect::Draft07,
        Dialect::Draft06,
        Dialect::Draft05,
        Dialect::Draft04,
        Dialect::Draft03,
        Dialect::Draft02,
        Dialect::Draft01,
        Dialect::Draft00,
    ];

    #[must_use]
    pub const fn spec_version(self) -> Option<SpecVersion> {
        match self {
            Dialect::Auto => None,
            Dialect::Draft00 => Some(SpecVersion::Draft00),
            Dialect::Draft01 => Some(SpecVersion::Draft01),
            Dialect::Draft02 => Some(SpecVersion::Draft02),
            Dialect::Draft03 => Some(SpecVersion::Draft03),
            Dialect::Draft04 => Some(SpecVersion::Draft04),
            Dialect::Draft05 => Some(SpecVersion::Draft05),
            Dialect::Draft06 => Some(SpecVersion::Draft06),
            Dialect::Draft07 => Some(SpecVersion::Draft07),
            Dialect::Draft201909 => Some(SpecVersion::Draft201909),
            Dialect::Draft202012 => Some(SpecVersion::Draft202012),
        }
    }

    /// The value the selector sends (the serde name).
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Dialect::Auto => "auto",
            Dialect::Draft00 => "draft-00",
            Dialect::Draft01 => "draft-01",
            Dialect::Draft02 => "draft-02",
            Dialect::Draft03 => "draft-03",
            Dialect::Draft04 => "draft-04",
            Dialect::Draft05 => "draft-05",
            Dialect::Draft06 => "draft-06",
            Dialect::Draft07 => "draft-07",
            Dialect::Draft201909 => "2019-09",
            Dialect::Draft202012 => "2020-12",
        }
    }

    /// The selector's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Dialect::Auto => "Auto ($schema)",
            Dialect::Draft00 => "Draft 0",
            Dialect::Draft01 => "Draft 1",
            Dialect::Draft02 => "Draft 2",
            Dialect::Draft03 => "Draft 3",
            Dialect::Draft04 => "Draft 4",
            Dialect::Draft05 => "Draft 5",
            Dialect::Draft06 => "Draft 6",
            Dialect::Draft07 => "Draft 7",
            Dialect::Draft201909 => "2019-09",
            Dialect::Draft202012 => "2020-12",
        }
    }
}

/// Whether `format` asserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Formats {
    /// What the draft says: asserted in drafts 0 to 7, an annotation in 2019-09 and 2020-12.
    #[default]
    Draft,
    Assert,
    Annotate,
}

/// The playground's settings.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one independent toggle of the page"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Settings {
    pub dialect: Dialect,
    /// Apply [`Settings::dialect`] to every schema, over its `$schema`.
    #[serde(default)]
    pub force_dialect: bool,
    #[serde(default)]
    pub formats: Formats,
    /// [`JsonSchemaSettings::lenient_refs`]: percent-encode the characters a `$ref` may not hold.
    #[serde(default)]
    pub lenient_refs: bool,
    /// [`JsonSchemaSettings::lenient_booleans`]: read `true` / `false` subschemas in draft 4.
    #[serde(default)]
    pub lenient_booleans: bool,
    /// [`JsonSchemaSettings::lenient_draft3_keywords`]: apply draft 4's keywords in draft 3.
    #[serde(default)]
    pub lenient_draft3_keywords: bool,
    /// [`InstanceSettings::reject_duplicate_keys`]: refuse an instance that repeats a key.
    #[serde(default)]
    pub reject_duplicate_keys: bool,
}

/// The playground's words for the fix [`Settings::lenient_refs`] makes: its toggle.
const LENIENT_REFS_FIX: &str = "turn on Settings > Lenient $ref spelling";

/// The playground's words for the fix [`Settings::lenient_booleans`] makes: its toggle.
const LENIENT_BOOLEANS_FIX: &str = "turn on Settings > Lenient booleans";

impl Settings {
    #[must_use]
    pub fn schema_settings(self) -> JsonSchemaSettings {
        let mut builder: JsonSchemaSettingsBuilder = JsonSchemaSettings::builder()
            .lenient_refs(self.lenient_refs)
            .lenient_booleans(self.lenient_booleans)
            .lenient_draft3_keywords(self.lenient_draft3_keywords);
        if let Some(version) = self.dialect.spec_version() {
            builder = if self.force_dialect {
                builder.forced_spec_version(version)
            } else {
                builder.default_spec_version(version)
            };
        }
        match self.formats {
            Formats::Draft => {}
            Formats::Assert => builder = builder.format_mode(FormatMode::Assertion),
            Formats::Annotate => builder = builder.format_mode(FormatMode::Annotation),
        }
        builder.build()
    }
}

/// Everything one validation reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Request {
    /// The root schema and the documents it may reference, in the order given.
    pub schemas: Vec<Document>,
    /// The root's name, when the user chose one; otherwise it is picked (see [`RootChoice`]).
    #[serde(default)]
    pub root: Option<String>,
    pub instances: Vec<Document>,
    #[serde(default)]
    pub settings: Settings,
    /// Whether this is the home page's demo, which has no Settings panel, so its problems point to
    /// the full playground's.
    #[serde(default)]
    pub demo: bool,
}

/// The playground's first view: a schema and an instance that break two of its rules. Each file's
/// final newline is dropped so the editor shows no empty last line.
#[must_use]
pub fn example() -> Request {
    Request {
        schemas: vec![Document::new(
            "schema.json",
            include_str!("example/schema.json").trim_end(),
        )],
        root: None,
        instances: vec![Document::new(
            "instance.json",
            include_str!("example/instance.json").trim_end(),
        )],
        settings: Settings::default(),
        demo: false,
    }
}

/// Which schema document is the root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootChoice {
    /// The root's name; `None` only when there are no schema documents.
    pub name: Option<String>,
    /// How it was chosen.
    pub by: ChosenBy,
    /// Every schema document's name, for the chooser.
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChosenBy {
    /// The only document.
    Only,
    /// The one document no other document references.
    Unreferenced,
    /// No document stands out: the first unreferenced one (or the first) is used, and the page
    /// asks the user to choose.
    Guess,
    /// The user's choice.
    User,
}

/// A problem with a document, placed where it is when that is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// The document it is in, when it is in one.
    pub document: Option<String>,
    /// Its diagnostic's permanent code (`JSRS01001`) and name (`invalid-json`).
    pub code: String,
    pub name: String,
    pub message: String,
    pub at: Option<Position>,
}

impl Problem {
    /// A problem of `diagnostic`'s kind; a lenient setting's fix in its message is in the
    /// playground's words (the toggle to turn on).
    #[must_use]
    pub fn new(
        diagnostic: &Diagnostic,
        document: Option<String>,
        message: &str,
        at: Option<Position>,
    ) -> Self {
        Self {
            document,
            code: diagnostic.code.to_string(),
            name: diagnostic.name.to_string(),
            message: diagnostics::spell_fixes(message, LENIENT_REFS_FIX, LENIENT_BOOLEANS_FIX),
            at,
        }
    }

    /// The problem as the home page's demo shows it ([`Request::demo`]): a toggle its message
    /// names is in the full playground.
    fn for_demo(self) -> Self {
        let there = |message: &str, toggle: &str| {
            message.replace(toggle, &format!("open the full playground and {toggle}"))
        };
        let message: String = there(&self.message, LENIENT_REFS_FIX);
        Self {
            message: there(&message, LENIENT_BOOLEANS_FIX),
            ..self
        }
    }
}

/// The schema's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum SchemaOutcome {
    Ready,
    Problems { problems: Vec<Problem> },
}

/// One validation error, placed in the instance and in the schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    /// Its diagnostic's permanent code (`JSRS04015`) and name (`min-length`).
    pub code: String,
    pub name: String,
    pub message: String,
    pub instance_location: String,
    pub keyword_location: String,
    /// Where [`Error::instance_location`] is in the instance's text.
    pub at: Option<Position>,
    /// The schema document holding the failing keyword, and where it is in it.
    pub schema_document: Option<String>,
    pub schema_at: Option<Position>,
}

/// One instance's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Outcome {
    Valid,
    /// `limited`: there were more than [`MAX_ERRORS`], or than the validator records (the last one
    /// then says so); the first ones are listed.
    Invalid {
        errors: Vec<Error>,
        limited: bool,
    },
    /// The instance cannot be read: it is not JSON, or it repeats a key that the settings refuse.
    Malformed {
        problem: Problem,
    },
    /// The schema has problems, so the instance was not validated.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceReport {
    pub name: String,
    pub outcome: Outcome,
}

/// How long the work took, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Timing {
    /// Parsing the schema documents, building the registry and compiling.
    pub compile_ms: f64,
    /// Parsing and validating every instance.
    pub validate_ms: f64,
}

/// The result of [`validate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub root: RootChoice,
    pub schema: SchemaOutcome,
    pub instances: Vec<InstanceReport>,
    pub timing: Timing,
}

impl Report {
    /// Counts of (valid, invalid, malformed or skipped) instances.
    #[must_use]
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut counts: (usize, usize, usize) = (0, 0, 0);
        for instance in &self.instances {
            match instance.outcome {
                Outcome::Valid => counts.0 += 1,
                Outcome::Invalid { .. } => counts.1 += 1,
                Outcome::Malformed { .. } | Outcome::Skipped => counts.2 += 1,
            }
        }
        counts
    }
}

/// A schema document read as JSON.
struct Parsed<'a> {
    document: &'a Document,
    value: Value,
    uri: String,
    /// Its root `$id` (`id` in draft 4) without a fragment: error locations name it.
    id: Option<String>,
}

/// Validates every instance of `request` against its root schema.
#[must_use]
pub fn validate(request: &Request) -> Report {
    let started: clock::Instant = clock::Instant::now();
    let root: RootChoice = choose_root(request);
    let compiled: Result<(CompiledSchema, Vec<Parsed<'_>>), Vec<Problem>> = compile(request, &root)
        .map_err(|problems| {
            if request.demo {
                problems.into_iter().map(Problem::for_demo).collect()
            } else {
                problems
            }
        });
    let compile_ms: f64 = started.elapsed_ms();

    let started: clock::Instant = clock::Instant::now();
    let instances: Vec<InstanceReport> = request
        .instances
        .iter()
        .map(|instance: &Document| InstanceReport {
            name: instance.name.clone(),
            outcome: judge(instance, request.settings, &compiled, root.name.as_deref()),
        })
        .collect();
    let validate_ms: f64 = started.elapsed_ms();

    Report {
        root,
        schema: match compiled {
            Ok(_) => SchemaOutcome::Ready,
            Err(problems) => SchemaOutcome::Problems { problems },
        },
        instances,
        timing: Timing {
            compile_ms,
            validate_ms,
        },
    }
}

fn compile<'a>(
    request: &'a Request,
    root: &RootChoice,
) -> Result<(CompiledSchema, Vec<Parsed<'a>>), Vec<Problem>> {
    let Some(root_name) = root.name.as_deref() else {
        return Err(vec![Problem::new(
            diagnostics::USAGE,
            None,
            "add a schema to validate against",
            None,
        )]);
    };
    let mut parsed: Vec<Parsed<'a>> = Vec::with_capacity(request.schemas.len());
    let mut problems: Vec<Problem> = Vec::new();
    for document in &request.schemas {
        match parse_schema(document) {
            Ok(value) => {
                let id: Option<String> = root_id(&value, request.settings);
                parsed.push(Parsed {
                    document,
                    value,
                    uri: document_uri(&document.name),
                    id,
                });
            }
            Err(problem) => problems.push(problem),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    let settings: JsonSchemaSettings = request.settings.schema_settings();
    let mut schemas: Vec<Schema> = Vec::with_capacity(parsed.len());
    for document in &parsed {
        match Schema::new_from_serde_value(&document.value, &settings) {
            Ok(schema) => schemas.push(schema),
            Err(errors) => problems.extend(errors.into_vec().into_iter().map(|error| {
                Problem::new(
                    error.diagnostic(),
                    Some(document.document.name.clone()),
                    &error.to_string(),
                    None,
                )
            })),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    let root_index: usize = parsed
        .iter()
        .position(|document: &Parsed<'_>| document.document.name == root_name)
        .expect("the root is one of the schema documents");
    let mut builder: RegistryBuilder<'_> = Registry::builder()
        .settings(settings)
        .base_uri(parsed[root_index].uri.clone());
    for (index, (document, schema)) in parsed.iter().zip(&schemas).enumerate() {
        if index != root_index {
            builder = builder.parsed_document(document.uri.clone(), schema);
        }
    }
    let registry: Registry<'_> = builder.build(&schemas[root_index]).map_err(|errors| {
        errors
            .into_vec()
            .into_iter()
            .map(|error| schema_problem(error.diagnostic(), &error.to_string(), &parsed, root_name))
            .collect::<Vec<Problem>>()
    })?;
    // One more than is reported, so an instance with exactly [`MAX_ERRORS`] is not called limited.
    let compiled: CompiledSchema = CompiledSchema::builder()
        .max_errors(NonZeroUsize::new(MAX_ERRORS + 1))
        .error_limit(NonZeroUsize::new(ERROR_LIMIT))
        .build(&registry)
        .map_err(|errors| {
            errors
                .into_vec()
                .into_iter()
                .map(|error| {
                    schema_problem(error.diagnostic(), &error.to_string(), &parsed, root_name)
                })
                .collect::<Vec<Problem>>()
        })?;
    Ok((compiled, parsed))
}

/// A registry or compile error: it names the document it is in when its message carries one of
/// the documents' URIs, and the root otherwise.
fn schema_problem(
    diagnostic: &Diagnostic,
    message: &str,
    parsed: &[Parsed<'_>],
    root_name: &str,
) -> Problem {
    let document: Option<&Parsed<'_>> = parsed.iter().find(|document: &&Parsed<'_>| {
        mentions(message, &document.uri)
            || document
                .id
                .as_deref()
                .is_some_and(|id: &str| mentions(message, id))
    });
    Problem::new(
        diagnostic,
        Some(document.map_or_else(
            || root_name.to_string(),
            |document: &Parsed<'_>| document.document.name.clone(),
        )),
        message,
        None,
    )
}

/// Whether `message` holds `uri` as a whole URI: not inside a longer one, so `.../a.json` does
/// not match `.../a.json5` or `.../a.json/b`. A fragment (`#...`) may follow, and so may a
/// sentence's closing `.`.
fn mentions(message: &str, uri: &str) -> bool {
    if uri.is_empty() {
        return false;
    }
    let continues =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~' | b'%' | b'/');
    let bytes: &[u8] = message.as_bytes();
    message.match_indices(uri).any(|(start, _): (usize, &str)| {
        let end: usize = start + uri.len();
        let before: bool =
            start == 0 || !(continues(bytes[start - 1]) || matches!(bytes[start - 1], b'.' | b':'));
        let after: bool = match bytes.get(end) {
            None => true,
            Some(b'.') => bytes
                .get(end + 1)
                .is_none_or(|&next: &u8| !(continues(next) || next == b'.')),
            Some(&next) => !continues(next),
        };
        before && after
    })
}

fn judge(
    instance: &Document,
    settings: Settings,
    compiled: &Result<(CompiledSchema, Vec<Parsed<'_>>), Vec<Problem>>,
    root_name: Option<&str>,
) -> Outcome {
    let value: Value = match parse_instance(instance, settings) {
        Ok(value) => value,
        Err(problem) => return Outcome::Malformed { problem },
    };
    let Ok((compiled, parsed)) = compiled else {
        return Outcome::Skipped;
    };
    match compiled.validate(&value) {
        Ok(()) => Outcome::Valid,
        Err(errors) => Outcome::Invalid {
            limited: errors.len() > MAX_ERRORS
                || errors.last().is_some_and(|error: &ValidationError| {
                    matches!(error.kind(), ValidationErrorKind::ErrorLimitReached { .. })
                }),
            errors: errors
                .iter()
                .take(MAX_ERRORS)
                .map(|error: &ValidationError| place(error, instance, parsed, root_name))
                .collect(),
        },
    }
}

/// `error` with its positions in the instance and in the schema document that holds its keyword.
fn place(
    error: &ValidationError,
    instance: &Document,
    parsed: &[Parsed<'_>],
    root_name: Option<&str>,
) -> Error {
    let (schema_document, schema_at): (Option<String>, Option<Position>) =
        schema_place(error, parsed, root_name).map_or((None, None), |(document, at)| {
            (Some(document.document.name.clone()), at)
        });
    Error {
        code: error.diagnostic().code.to_string(),
        name: error.diagnostic().name.to_string(),
        message: error.kind().to_string(),
        instance_location: error.instance_location().as_str().to_string(),
        keyword_location: error.keyword_location().as_str().to_string(),
        at: locate::locate(&instance.text, error.instance_location().as_str()),
        schema_document,
        schema_at,
    }
}

/// The schema document holding the failing keyword, and the keyword's position in it.
///
/// The absolute location names the document by its URI or root `$id`, with a pointer from that
/// document's root. Without one, evaluation crossed no reference, so the keyword location is a
/// pointer from the root document's root.
fn schema_place<'p, 'a>(
    error: &ValidationError,
    parsed: &'p [Parsed<'a>],
    root_name: Option<&str>,
) -> Option<(&'p Parsed<'a>, Option<Position>)> {
    if let Some(absolute) = error.absolute_keyword_location() {
        let (base, fragment): (&str, &str) = absolute.split_once('#').unwrap_or((absolute, ""));
        let document: &Parsed<'_> = parsed.iter().find(|document: &&Parsed<'_>| {
            document.uri == base || document.id.as_deref() == Some(base)
        })?;
        let pointer: String = percent_decode(fragment);
        return Some((document, locate::locate(&document.document.text, &pointer)));
    }
    let root: &Parsed<'_> = parsed
        .iter()
        .find(|document: &&Parsed<'_>| Some(document.document.name.as_str()) == root_name)?;
    Some((
        root,
        locate::locate(&root.document.text, error.keyword_location().as_str()),
    ))
}

/// A URI fragment's `%XX` escapes decoded (a pointer fragment escapes what a URI cannot hold).
fn percent_decode(fragment: &str) -> String {
    let bytes: &[u8] = fragment.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index: usize = 0;
    while index < bytes.len() {
        let escaped: Option<u8> = (bytes[index] == b'%')
            .then(|| fragment.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex: &str| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escaped {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| fragment.to_string())
}

/// A schema document's text as JSON, or where and why it is not. A repeated key is an error. One
/// leading byte order mark is skipped, as the library and the CLI do (a file a Windows tool wrote,
/// pasted in); positions still count it, since the editor holds it.
fn parse_schema(document: &Document) -> Result<Value, Problem> {
    schema_value_from_str(&document.text)
        .map_err(|error| json_problem(document, diagnostics::INVALID_JSON, &error))
}

/// An instance's text as JSON, as [`parse_schema`] reads a schema's, but a repeated key keeps its
/// last value unless [`Settings::reject_duplicate_keys`] is on, as in the CLI.
fn parse_instance(document: &Document, settings: Settings) -> Result<Value, Problem> {
    let settings: InstanceSettings = InstanceSettings::builder()
        .reject_duplicate_keys(settings.reject_duplicate_keys)
        .build();
    instance_value_from_str(&document.text, &settings).map_err(|error: InstanceParseError| {
        match &error {
            InstanceParseError::InvalidJson(cause) | InstanceParseError::DuplicateKey(cause) => {
                json_problem(document, error.diagnostic(), cause)
            }
            _ => Problem::new(
                error.diagnostic(),
                Some(document.name.clone()),
                &error.to_string(),
                None,
            ),
        }
    })
}

/// Where and why `document` cannot be read.
fn json_problem(
    document: &Document,
    diagnostic: &'static Diagnostic,
    error: &serde_json::Error,
) -> Problem {
    let message: String = error.to_string();
    // serde_json appends " at line L column C"; the position is reported on its own.
    let message: &str = message
        .rfind(" at line ")
        .map_or(message.as_str(), |end: usize| &message[..end]);
    Problem::new(
        diagnostic,
        Some(document.name.clone()),
        message,
        Some(locate::position_of_parse_error(
            &document.text,
            error.line(),
            error.column(),
        )),
    )
}

/// A schema's root `$id` (`id` in draft 4 and earlier), without its fragment. The draft is the
/// forced dialect, else the document's `$schema`, else the chosen default (2020-12 under Auto).
fn root_id(value: &Value, settings: Settings) -> Option<String> {
    let declared: Option<SpecVersion> = value
        .get("$schema")
        .and_then(Value::as_str)
        .and_then(SpecVersion::from_schema_uri);
    let chosen: Option<SpecVersion> = settings.dialect.spec_version();
    let version: Option<SpecVersion> = if settings.force_dialect && chosen.is_some() {
        chosen
    } else {
        declared.or(chosen)
    };
    let keyword: &str = match version {
        Some(
            SpecVersion::Draft00
            | SpecVersion::Draft01
            | SpecVersion::Draft02
            | SpecVersion::Draft03
            | SpecVersion::Draft04
            | SpecVersion::Draft05,
        ) => "id",
        _ => "$id",
    };
    let id: &str = value.get(keyword).and_then(Value::as_str)?;
    let base: &str = id.split_once('#').map_or(id, |(base, _)| base);
    (!base.is_empty()).then(|| base.to_string())
}

/// Picks the root among the schema documents: the user's choice when it names one; else the only
/// document; else the one document no other references; else a guess the page asks about.
#[must_use]
pub fn choose_root(request: &Request) -> RootChoice {
    let candidates: Vec<String> = request
        .schemas
        .iter()
        .map(|document: &Document| document.name.clone())
        .collect();
    if let Some(chosen) = request.root.as_ref()
        && candidates.contains(chosen)
    {
        return RootChoice {
            name: Some(chosen.clone()),
            by: ChosenBy::User,
            candidates,
        };
    }
    if candidates.len() <= 1 {
        return RootChoice {
            name: candidates.first().cloned(),
            by: ChosenBy::Only,
            candidates,
        };
    }
    let referenced: BTreeSet<usize> = referenced_documents(&request.schemas, request.settings);
    let unreferenced: Vec<&String> = candidates
        .iter()
        .enumerate()
        .filter(|(index, _)| !referenced.contains(index))
        .map(|(_, name)| name)
        .collect();
    let (name, by): (String, ChosenBy) = match unreferenced.as_slice() {
        [only] => ((*only).clone(), ChosenBy::Unreferenced),
        [first, ..] => ((*first).clone(), ChosenBy::Guess),
        [] => (candidates[0].clone(), ChosenBy::Guess),
    };
    RootChoice {
        name: Some(name),
        by,
        candidates,
    }
}

/// The indices of the documents another document's `$ref` names, by file name (relative or
/// absolute) or by root `$id`. Malformed documents reference nothing.
fn referenced_documents(documents: &[Document], settings: Settings) -> BTreeSet<usize> {
    let values: Vec<Option<Value>> = documents
        .iter()
        .map(|document: &Document| schema_value_from_str(&document.text).ok())
        .collect();
    let mut by_key: BTreeMap<String, usize> = BTreeMap::new();
    for (index, (document, value)) in documents.iter().zip(&values).enumerate() {
        by_key.insert(document_uri(&document.name), index);
        if let Some(id) = value
            .as_ref()
            .and_then(|value: &Value| root_id(value, settings))
        {
            by_key.insert(id, index);
        }
    }
    let mut referenced: BTreeSet<usize> = BTreeSet::new();
    for (index, (document, value)) in documents.iter().zip(&values).enumerate() {
        let Some(value) = value else { continue };
        let base: String = root_id(value, settings).unwrap_or_else(|| document_uri(&document.name));
        for reference in refs(value) {
            let target: &str = reference.split_once('#').map_or(reference, |(t, _)| t);
            if target.is_empty() {
                continue;
            }
            let resolved: String = resolve_reference(&base, target);
            let file: String = resolve_reference(&document_uri(&document.name), target);
            // A file name is encoded in its document's URI, whether the `$ref` encodes it or not
            // (`my defs.json`, which `lenient_refs` reads and strict reading reports).
            let encoded: String = resolve_reference(
                &document_uri(&document.name),
                &target
                    .split('/')
                    .map(|segment: &str| encode_segment(&percent_decode(segment)))
                    .collect::<Vec<String>>()
                    .join("/"),
            );
            if let Some(&target_index) = [resolved, file, encoded]
                .iter()
                .find_map(|uri: &String| by_key.get(uri))
                && target_index != index
            {
                referenced.insert(target_index);
            }
        }
    }
    referenced
}

/// Every `$ref` string in `value`, walked with an explicit stack.
fn refs(value: &Value) -> Vec<&str> {
    let mut found: Vec<&str> = Vec::new();
    let mut stack: Vec<&Value> = vec![value];
    while let Some(next) = stack.pop() {
        match next {
            Value::Object(map) => {
                for (key, child) in map {
                    if key == "$ref"
                        && let Value::String(reference) = child
                    {
                        found.push(reference);
                    } else {
                        stack.push(child);
                    }
                }
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    found
}

/// `reference` resolved against `base`, enough for matching document names: an absolute
/// reference stays, one starting with `/` replaces the path, any other replaces the last path
/// segment, with `.` and `..` segments removed.
fn resolve_reference(base: &str, reference: &str) -> String {
    if reference.contains("://") || reference.starts_with("urn:") {
        return reference.to_string();
    }
    let (origin, path): (&str, &str) = match base.find("://") {
        Some(scheme_end) => {
            let after: usize = scheme_end + 3;
            let path_start: usize = base[after..].find('/').map_or(base.len(), |i| after + i);
            (&base[..path_start], &base[path_start..])
        }
        None => ("", base),
    };
    let joined: String = if reference.starts_with('/') {
        reference.to_string()
    } else {
        let directory: &str = path.rfind('/').map_or("", |end: usize| &path[..=end]);
        format!("{directory}{reference}")
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "." => {}
            ".." => {
                if segments.len() > 1 {
                    segments.pop();
                }
            }
            _ => segments.push(segment),
        }
    }
    format!("{origin}{}", segments.join("/"))
}

#[cfg(test)]
mod codegen_tests;
#[cfg(all(test, feature = "reverse"))]
mod reverse_tests;
#[cfg(test)]
mod tests;
