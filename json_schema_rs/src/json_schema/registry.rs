//! The schema registry: every schema resource reachable from a root document, and where each
//! `$ref` in them points.
//!
//! A [`Registry`] is built once from a root schema and is immutable afterwards; the validator
//! and codegen both resolve `$ref` through it. Building it:
//!
//! 1. **Discovery.** An iterative walk (explicit stack) over every schema position of a document
//!    records each schema resource (the document root, under its retrieval URI, and every
//!    subschema with `$id` / draft-4 `id`), each anchor (`$anchor`, `$dynamicAnchor`, a draft
//!    4–7 plain-name fragment `$id`), and each `$ref` with the resource it appears in. Schema
//!    positions are the typed fields of [`JsonSchema`] plus, inside [`JsonSchema::extensions`],
//!    the keywords whose value holds subschemas in the resource's [`Dialect`] keyword table;
//!    an unknown keyword is not a schema position, so an `$id` inside it is not an identifier.
//! 2. **Resolution.** Each `$ref` is resolved against its resource's base URI (RFC 3986
//!    §5.2); the fragment is a JSON Pointer from the target resource's root or an
//!    anchor name. A URI that no loaded document defines waits until every `$ref` of the
//!    documents loaded so far is resolved (a pointer `$ref` there into an unknown keyword may
//!    still declare it), then is loaded: a document given to the [`RegistryBuilder`] under that
//!    URI or an embedded standard metaschema, then a given document with an embedded `$id` that
//!    names it, then the one the [`Retrieve`]r returns; the loaded document is
//!    discovered in turn, and the loop repeats until every `$ref` is resolved. A URI that
//!    cannot be loaded is reported only once nothing else is left, as a document loaded later
//!    may still declare it. When two documents have the URI, their schemas must be equal
//!    ([`RegistryError::DifferingCopies`]).
//! 3. **Targets outside the typed model.** A `$ref` may point into a value the typed model
//!    keeps as raw JSON (an unknown keyword, `examples`, a keyword the model does not hold).
//!    That value is parsed into a [`Schema`] once, at build time, and kept by the registry.
//!
//! Errors are typed and found at build time: a duplicate `$id` or anchor, a `$ref` that
//! resolves to nothing or to a location that is not a schema, a document that cannot be
//! retrieved or parsed, and a custom metaschema that requires an unknown vocabulary. Building
//! does not stop at the first: it reports every problem, one [`RegistryError`] each, in the
//! order found ([`RegistryErrors`]). After a problem it carries on with what does not depend on
//! it: an `$id` declared twice in one document keeps the first declaration under that URI, a duplicate anchor the
//! first location, a `$id` that is not a URI reference leaves its subschema in the parent
//! resource and declares no anchor, and an unsupported vocabulary leaves the resource in its
//! fallback dialect.
//!
//! Two documents may declare the same `$id`, as copies of one schema. A `$ref` to it is a
//! [`RegistryError::DifferingCopies`] when they are not the same; copies no `$ref` needs may differ.
//!
//! **Scopes.** A consumer walking a schema carries the [`Scope`] (resource) it is in. Before
//! looking at a node it calls [`Registry::enter`], which moves into the node's own resource when
//! the node has an `$id`. [`Registry::resolve`] then maps the node's `$ref` (as written) to the
//! target schema and the scope to carry into it.

use super::depth::{SCHEMA_NESTING_LIMIT, check_model_nesting, schema_fits, value_fits};
use super::dialect::{Dialect, FormatMode, RefSiblings, SubschemaPosition, VocabularyKind};
#[cfg(feature = "codegen")]
use super::draft3::{has_draft3_object, rewritten_places, subschemas_under, write_type_branches};
use super::error::{JsonSchemaParseError, JsonSchemaParseResult};
use super::json_schema::{
    JsonSchema, Schema, SchemaRef, boolean_document, opens_embedded_resource, read_unparsed_model,
};
use super::keyword_value::checked_shape;
use super::openapi::OpenApiSource;
use super::settings::{DialectSettings, JsonSchemaSettings};
use super::spec_version::SpecVersion;
use crate::error_list::ErrorList;
use crate::json_pointer::{
    JsonPointer, decode_token, delimited_segments, fragment_to_pointer, push_delimited_fragment,
    push_percent_encoded, push_uri_fragment,
};
use crate::shown::escaped;
use fluent_uri::{Iri, IriRef};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::BuildHasher;
#[cfg(feature = "codegen")]
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(feature = "codegen")]
use std::sync::{Mutex, PoisonError};

mod bundle;
mod canonicalize;
mod dereference;
mod embedded_ids;
#[cfg(feature = "async")]
mod retrieve_async;

pub(crate) use embedded_ids::EmbeddedIds;
use embedded_ids::{Differing, ParsedKey};

pub use dereference::DereferenceError;
#[cfg(feature = "async")]
pub use retrieve_async::{AsyncRetrieve, RetrieveFuture};

/// The base URI of a root document that has no retrieval URI and no absolute `$id`.
pub const DEFAULT_BASE_URI: &str = "json-schema:///";

/// An absolute URI in normal form (RFC 3986 §6.2.2, via `fluent-uri`): two spellings of one
/// identifier are equal.
pub(crate) type Uri = Iri<String>;

/// Parses and normalises an absolute URI (an IRI: non-ASCII characters are allowed), or says why
/// `text` is not one.
pub(crate) fn parse_uri(text: &str) -> Result<Uri, String> {
    match Iri::parse(text) {
        Ok(iri) => Ok(iri.normalize()),
        Err(_) if IriRef::parse(text).is_ok() => {
            Err("it has no scheme (it is a relative reference)".to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Resolves the URI reference `reference` against `base` (RFC 3986 §5.2.2, ignoring `base`'s
/// fragment) and normalises the result, which keeps the reference's fragment. Fails when
/// `reference` is not a URI reference, or is a relative path against a base without a
/// hierarchical path (a `urn:`; a fragment-only reference always resolves).
pub(crate) fn resolve_uri(base: &Uri, reference: &str) -> Result<Uri, String> {
    let reference: IriRef<&str> = parse_uri_reference(reference)?;
    reference
        .resolve_against(&base.strip_fragment())
        .map(|resolved| resolved.normalize())
        .map_err(|e| e.to_string())
}

/// Parses the URI reference `reference` (an IRI reference: non-ASCII characters are allowed,
/// RFC 3987 §2.2), fragment included, or says why it is not one.
fn parse_uri_reference(reference: &str) -> Result<IriRef<&str>, String> {
    IriRef::parse(reference).map_err(|e| e.to_string())
}

/// `uri` without its fragment.
fn without_fragment(uri: &Uri) -> Uri {
    uri.strip_fragment().normalize()
}

/// `uri` as a strict URI (RFC 3987 §3.1): each non-ASCII character percent-encoded as its UTF-8
/// bytes, in the host too (RFC 3986 §3.2.2), no punycode. `None` when `uri` is ASCII, so already
/// one: a normalised URI keeps a percent-encoding only for an octet the IRI may not hold as
/// written. [`parse_uri`] reads the result back to `uri`, since IRI normalisation decodes it.
fn strict_spelling(uri: &Uri) -> Option<Box<str>> {
    (!uri.as_str().is_ascii()).then(|| uri.to_uri().into_string().into_boxed_str())
}

/// Why a `$ref` is not a URI reference (see [`resolve_ref`]).
#[derive(Debug)]
pub(crate) enum BadRef {
    /// It is not one, even with the characters a URI may not hold percent-encoded: why.
    Invalid(String),
    /// It would be one with those characters percent-encoded (`encoded`), but
    /// [`JsonSchemaSettings::lenient_refs`] is off: why it is not one as written.
    NeedsEncoding { reason: String, encoded: String },
}

/// Resolves the `$ref` `reference` against `base` as the registry reads it: as written
/// ([`resolve_uri`]) or, when that fails and `lenient`
/// ([`JsonSchemaSettings::lenient_refs`] in the document that holds it), in its
/// [`encoded_spelling`]. Everything that resolves a written `$ref` again goes through here, so it
/// reads what the registry read. A standard `$ref` costs nothing more than [`resolve_uri`].
pub(crate) fn resolve_ref(base: &Uri, reference: &str, lenient: bool) -> Result<Uri, BadRef> {
    let reason: String = match resolve_uri(base, reference) {
        Ok(uri) => return Ok(uri),
        Err(reason) => reason,
    };
    let Some((encoded, uri)) = encoded_spelling(reference).and_then(|encoded| {
        resolve_uri(base, &encoded)
            .ok()
            .map(|uri: Uri| (encoded, uri))
    }) else {
        return Err(BadRef::Invalid(reason));
    };
    if lenient {
        Ok(uri)
    } else {
        Err(BadRef::NeedsEncoding { reason, encoded })
    }
}

/// `reference` with each character a URI reference may not hold percent-encoded, when it holds
/// one and is a URI reference once they are; `None` for a `$ref` standard as written, and for one
/// encoding does not fix.
fn encoded_spelling(reference: &str) -> Option<String> {
    encode_disallowed(reference).filter(|encoded| parse_uri_reference(encoded).is_ok())
}

/// `reference` with each ASCII character a URI reference may not hold where it stands (RFC 3986
/// §2: not unreserved, reserved or `%`; a space, `<`, `>`, `"`, `{`, `}`, `|`, `\`, `^`, a
/// backquote, a control character; `[` and `]` outside the authority, which alone holds them, in
/// an IP address, §3.2.2) percent-encoded, as browsers do. `None` when it holds none. Non-ASCII
/// characters are left as they are: an IRI reference may hold them.
fn encode_disallowed(reference: &str) -> Option<String> {
    let authority_end: usize = authority_end(reference);
    let allowed = |(at, c): (usize, char)| {
        !c.is_ascii()
            || c.is_ascii_alphanumeric()
            || "-._~:/?#@!$&'()*+,;=%".contains(c)
            || (matches!(c, '[' | ']') && at < authority_end)
    };
    if reference.char_indices().all(allowed) {
        return None;
    }
    let mut encoded: String = String::with_capacity(reference.len() + 8);
    for (at, c) in reference.char_indices() {
        if allowed((at, c)) {
            encoded.push(c);
        } else {
            push_percent_encoded(c, &mut encoded);
        }
    }
    Some(encoded)
}

/// Where the authority of `reference` ends (RFC 3986 §3.2: after `//`, at the next `/`, `?` or
/// `#`); 0 when it has none.
fn authority_end(reference: &str) -> usize {
    let delimiter: usize = reference
        .find([':', '/', '?', '#'])
        .unwrap_or(reference.len());
    // Past the scheme, when there is one.
    let start: usize = if reference[delimiter..].starts_with(':') {
        delimiter + 1
    } else {
        0
    };
    if !reference[start..].starts_with("//") {
        return 0;
    }
    let start: usize = start + 2;
    reference[start..]
        .find(['/', '?', '#'])
        .map_or(reference.len(), |end| start + end)
}

/// `before` (a `$ref` before its `#`) without the `/` after a file name (`a.json/`): `None` when
/// its path does not end in one. The host is not a file name (`https://example.com/`), and
/// neither are `.` and `..`.
fn without_slash_after_file(before: &str) -> Option<&str> {
    let reference: IriRef<&str> = parse_uri_reference(before).ok()?;
    if reference.query().is_some() {
        return None;
    }
    let file: &str = reference
        .path()
        .as_str()
        .strip_suffix('/')?
        .rsplit('/')
        .next()?;
    (file.contains('.') && !matches!(file, "." | ".."))
        .then(|| before.strip_suffix('/'))
        .flatten()
}

/// The most JSON Pointer tokens a spelling hint reads as one key whose `/` were not escaped
/// (`a/b/c`): past it the `$ref` still fails, without that hint. It keeps the search linear in
/// the length of the `$ref`.
const MAX_TOKENS_IN_KEY: usize = 32;

/// The step from `step` to what the start of `tokens` names when `/` may stand unescaped inside a
/// key: the shortest run of tokens that, joined by `/`, is a key there. Pushes the keys it went
/// through onto `keys` and returns the step with the number of tokens read, or `None` when no run
/// names anything.
fn spelled_step<'r>(
    step: Step<'r>,
    tokens: &[String],
    dialect: Dialect,
    keys: &mut Vec<String>,
) -> Option<(Step<'r>, usize)> {
    fn runs(tokens: &[String]) -> impl Iterator<Item = String> {
        let mut run: String = String::new();
        tokens
            .iter()
            .take(MAX_TOKENS_IN_KEY)
            .enumerate()
            .map(move |(i, token)| {
                if i > 0 {
                    run.push('/');
                }
                run.push_str(token);
                run.clone()
            })
    }
    let found = |step: Step<'r>| (!matches!(step, Step::NotSchema | Step::Missing)).then_some(step);
    // A typed map or list of schemas (`$defs`, `allOf`) is one step with the key below it.
    if let ([keyword, below @ ..], Step::Typed(_)) = (tokens, step) {
        for (i, key) in runs(below).enumerate() {
            let Some((next, 2)) = next_step(step, keyword, Some(&key), dialect) else {
                break;
            };
            if let Some(next) = found(next) {
                keys.extend([keyword.clone(), key]);
                return Some((next, i + 2));
            }
        }
    }
    runs(tokens).enumerate().find_map(|(i, key)| {
        let next: Step<'r> = found(next_step(step, &key, None, dialect)?.0)?;
        keys.push(key);
        Some((next, i + 1))
    })
}

/// The standard metaschemas, embedded so that `$ref` and `$schema` to them never need the
/// network: `(URI without fragment, document text)`.
pub(crate) const METASCHEMAS: &[(&str, &str)] = &[
    (
        "http://json-schema.org/draft-00/schema",
        include_str!("../../metaschemas/draft-00/schema.json"),
    ),
    (
        "http://json-schema.org/draft-01/schema",
        include_str!("../../metaschemas/draft-01/schema.json"),
    ),
    (
        "http://json-schema.org/draft-02/schema",
        include_str!("../../metaschemas/draft-02/schema.json"),
    ),
    (
        "http://json-schema.org/draft-03/schema",
        include_str!("../../metaschemas/draft-03/schema.json"),
    ),
    (
        "http://json-schema.org/draft-04/schema",
        include_str!("../../metaschemas/draft-04/schema.json"),
    ),
    (
        "http://json-schema.org/draft-06/schema",
        include_str!("../../metaschemas/draft-06/schema.json"),
    ),
    (
        "http://json-schema.org/draft-07/schema",
        include_str!("../../metaschemas/draft-07/schema.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/schema",
        include_str!("../../metaschemas/draft/2019-09/schema.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/meta/core",
        include_str!("../../metaschemas/draft/2019-09/meta/core.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/meta/applicator",
        include_str!("../../metaschemas/draft/2019-09/meta/applicator.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/meta/validation",
        include_str!("../../metaschemas/draft/2019-09/meta/validation.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/meta/meta-data",
        include_str!("../../metaschemas/draft/2019-09/meta/meta-data.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/meta/format",
        include_str!("../../metaschemas/draft/2019-09/meta/format.json"),
    ),
    (
        "https://json-schema.org/draft/2019-09/meta/content",
        include_str!("../../metaschemas/draft/2019-09/meta/content.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/schema",
        include_str!("../../metaschemas/draft/2020-12/schema.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/core",
        include_str!("../../metaschemas/draft/2020-12/meta/core.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/applicator",
        include_str!("../../metaschemas/draft/2020-12/meta/applicator.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/unevaluated",
        include_str!("../../metaschemas/draft/2020-12/meta/unevaluated.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/validation",
        include_str!("../../metaschemas/draft/2020-12/meta/validation.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/meta-data",
        include_str!("../../metaschemas/draft/2020-12/meta/meta-data.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/format-annotation",
        include_str!("../../metaschemas/draft/2020-12/meta/format-annotation.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/format-assertion",
        include_str!("../../metaschemas/draft/2020-12/meta/format-assertion.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/content",
        include_str!("../../metaschemas/draft/2020-12/meta/content.json"),
    ),
];

/// Why a document could not be retrieved.
///
/// Match on the variant to tell the reasons apart; `Display` gives the human-readable reason.
/// New reasons may be added, so a `match` needs a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RetrieveError {
    /// Retrieval is off, so no document reaches the registry unless it is given
    /// ([`OfflineRetriever`]).
    Disabled {
        /// The URI asked for.
        uri: String,
    },
    /// The retriever has no document at the URI: a key-lookup retriever (an in-memory map, or a
    /// caller's own) has no entry for it.
    ///
    /// The built-in file and HTTP retrievers do not return it: a missing file is
    /// [`RetrieveError::Io`] with kind [`std::io::ErrorKind::NotFound`], and an HTTP 404 is
    /// [`RetrieveError::Http`] with status `Some(404)`.
    NotFound {
        /// The URI asked for.
        uri: String,
    },
    /// The retriever does not read this URI: it does not parse, has a scheme the retriever does
    /// not serve, names a remote host for a local file, or decodes to a path that is not UTF-8.
    UnsupportedUri {
        /// Why the URI is not read.
        reason: String,
    },
    /// A `file:` URI names a file outside the retriever's root, after symbolic links and `..`
    /// are resolved ([`FileRetriever`](super::FileRetriever)).
    OutsideFileRoot {
        /// The file, canonical.
        path: PathBuf,
        /// The root, canonical.
        root: PathBuf,
    },
    /// The retriever's file root cannot be resolved.
    FileRootUnreadable {
        /// The root as configured.
        root: PathBuf,
        /// The I/O error's kind.
        kind: std::io::ErrorKind,
        /// The I/O error's message.
        message: String,
    },
    /// A file cannot be read (missing, unreadable, not a file).
    Io {
        /// The file.
        path: PathBuf,
        /// The I/O error's kind ([`std::io::ErrorKind::NotFound`] for a missing file).
        kind: std::io::ErrorKind,
        /// The I/O error's message.
        message: String,
    },
    /// An HTTP request failed: the client cannot be created, the request or its status failed,
    /// or the body cannot be read.
    Http {
        /// The response's HTTP status when the server answered with an error status (`Some(404)`
        /// for a missing document); `None` when no error status was received (the client cannot
        /// be created, the connection failed, or the body cannot be read).
        status: Option<u16>,
        /// The failure, with the HTTP client's message.
        reason: String,
    },
    /// The document is not JSON.
    NotJson {
        /// The file, or `None` for an HTTP response body.
        path: Option<PathBuf>,
        /// The JSON parser's message.
        message: String,
    },
    /// Any other reason, for a caller's own retriever.
    Other {
        /// Human-readable reason.
        reason: String,
    },
}

impl RetrieveError {
    /// A [`RetrieveError::Io`] for `path` from the I/O error that reading it gave, keeping the
    /// error's kind and message. For a caller's own file-reading retriever.
    #[must_use]
    pub fn io(path: PathBuf, error: &std::io::Error) -> Self {
        RetrieveError::Io {
            path,
            kind: error.kind(),
            message: error.to_string(),
        }
    }
}

impl fmt::Display for RetrieveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RetrieveError::Disabled { uri } => {
                write!(
                    f,
                    "retrieval is disabled; no document was given for \"{uri}\""
                )
            }
            RetrieveError::NotFound { uri } => write!(f, "no document for \"{uri}\""),
            RetrieveError::UnsupportedUri { reason }
            | RetrieveError::Http { reason, .. }
            | RetrieveError::Other { reason } => f.write_str(reason),
            RetrieveError::OutsideFileRoot { path, root } => write!(
                f,
                "{} is outside the file root {}",
                path.display(),
                root.display()
            ),
            RetrieveError::FileRootUnreadable { root, message, .. } => {
                write!(
                    f,
                    "the file root {} cannot be read: {message}",
                    root.display()
                )
            }
            RetrieveError::Io { path, message, .. } => {
                write!(f, "{} cannot be read: {message}", path.display())
            }
            RetrieveError::NotJson {
                path: Some(path),
                message,
            } => write!(f, "{} is not JSON: {message}", path.display()),
            RetrieveError::NotJson {
                path: None,
                message,
            } => write!(f, "the response is not JSON: {message}"),
        }
    }
}

impl std::error::Error for RetrieveError {}

/// Fetches schema documents that a registry needs and does not have.
///
/// The registry asks only for absolute URIs without a fragment, at most once each, and only
/// while it is being built. Embedded standard metaschemas, documents given to
/// [`RegistryBuilder::document`] or [`RegistryBuilder::parsed_document`] and schemas with an `$id`
/// inside those are never retrieved.
pub trait Retrieve {
    /// Returns the JSON document identified by `uri`. Read its text with
    /// [`schema_value_from_str`](crate::schema_value_from_str), which refuses a key repeated in
    /// one object: a [`Value`] cannot show one.
    ///
    /// # Errors
    ///
    /// Returns [`RetrieveError`] when the document is not available.
    fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError>;
}

impl<T: Retrieve + ?Sized> Retrieve for &T {
    fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError> {
        (**self).retrieve(uri)
    }
}

/// The default retriever: retrieves nothing, so a `$ref` to a document the registry was not
/// given is a build error.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OfflineRetriever;

impl Retrieve for OfflineRetriever {
    fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError> {
        Err(RetrieveError::Disabled {
            uri: uri.to_string(),
        })
    }
}

/// An in-memory retriever keyed by absolute URI (without fragment, in normalised form: lower-case
/// scheme and host, no default port), for tests and callers that load documents themselves.
impl<S: BuildHasher> Retrieve for HashMap<String, Value, S> {
    fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError> {
        self.get(uri)
            .cloned()
            .ok_or_else(|| RetrieveError::NotFound {
                uri: uri.to_string(),
            })
    }
}

/// An in-memory retriever keyed by absolute URI (without fragment).
impl Retrieve for BTreeMap<String, Value> {
    fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError> {
        self.get(uri)
            .cloned()
            .ok_or_else(|| RetrieveError::NotFound {
                uri: uri.to_string(),
            })
    }
}

/// Every problem building one [`Registry`] found, one [`RegistryError`] each.
pub type RegistryErrors = ErrorList<RegistryError>;

/// How the message of a [`RegistryError::Retrieve`] starts, and so the reason of a `$ref` to a
/// document that could not be loaded.
pub(crate) const COULD_NOT_RETRIEVE: &str = "could not retrieve";

/// Why a [`Registry`] could not be built.
///
/// New reasons may be added, so a `match` needs a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegistryError {
    /// A URI is not valid: the builder's base URI or a document URI given to it is not an
    /// absolute URI, or a `$id` is not a valid URI reference, its fragment included (`#a b`).
    InvalidUri {
        /// The string as written.
        value: String,
        /// Why it is not valid.
        reason: String,
    },
    /// Two schemas of one document have the same resource URI, by an `$id` or as the document's
    /// retrieval URI. The same URI in two documents is [`RegistryError::DifferingCopies`], if it is
    /// an error.
    DuplicateId {
        /// The resource URI.
        uri: String,
        /// JSON Pointer (within its document) of the schema that declared it first.
        first: String,
        /// JSON Pointer (within its document) of the schema that declared it again.
        second: String,
    },
    /// Two different schemas in one resource declare the same anchor.
    DuplicateAnchor {
        /// The resource URI.
        uri: String,
        /// The anchor name.
        anchor: String,
        /// JSON Pointer (within its document) of the schema that declared it first.
        first: String,
        /// JSON Pointer (within its document) of the schema that declared it again.
        second: String,
    },
    /// A `$ref` needs a resource URI that two documents have, by an `$id` or as retrieval URI, and
    /// the two schemas differ: in their JSON, in the draft they are read in, or in the base URI
    /// their relative references resolve against, when that gives a reference another target.
    DifferingCopies {
        /// The `$ref` as written.
        ref_str: String,
        /// JSON Pointer (within its document) of the schema that has the `$ref`.
        location: String,
        /// The resource URI.
        uri: String,
        /// URI of the document with the one schema.
        first: String,
        /// URI of the document with the other schema.
        second: String,
    },
    /// A `$ref` does not resolve to any schema.
    UnresolvableRef {
        /// The `$ref` as written.
        ref_str: String,
        /// JSON Pointer (within its document) of the schema that has the `$ref`.
        location: String,
        /// The absolute URI it resolved to.
        target: String,
        /// Why nothing is there.
        reason: String,
    },
    /// A `$ref` resolves to a location that is not a schema (e.g. `#/properties` or `#/title`).
    RefTargetNotSchema {
        /// The `$ref` as written.
        ref_str: String,
        /// JSON Pointer (within its document) of the schema that has the `$ref`.
        location: String,
        /// The absolute URI it resolved to.
        target: String,
    },
    /// A `$ref` is not a valid URI reference because it holds characters a URI may not hold
    /// (`<`, `>`, a space, ...), and percent-encoding them would make it one, which
    /// [`lenient_refs`](super::JsonSchemaSettings::lenient_refs) does. Its message names that
    /// setting.
    RefNeedsEncoding {
        /// The `$ref` as written.
        ref_str: String,
        /// JSON Pointer (within its document) of the schema that has the `$ref`.
        location: String,
        /// Why it is not a valid URI reference.
        reason: String,
        /// The `$ref` with those characters percent-encoded.
        encoded: String,
    },
    /// A `$ref` in a non-standard spelling some other tools resolve (a fragment without its
    /// leading `/`, `#/` for the root, a `/` before the `#`, an empty or unescaped `/` in a JSON
    /// Pointer) does not resolve; the message suggests the standard spelling. Its diagnostic is
    /// `error`'s.
    NonStandardRef {
        /// Why the `$ref` as written does not resolve.
        error: Box<RegistryError>,
        /// The standard spelling of what the `$ref` likely means.
        suggestion: String,
    },
    /// A referenced document could not be retrieved.
    Retrieve {
        /// The document's URI.
        uri: String,
        /// Why retrieval failed.
        error: RetrieveError,
    },
    /// A referenced document (or a raw value a `$ref` targets) is not a valid schema.
    Parse {
        /// The document's URI, with a fragment for a value inside it.
        uri: String,
        /// The parse error.
        reason: String,
    },
    /// A keyword the registry reads to name or find schemas (the draft's id keyword, `$schema`,
    /// `$anchor`, `$dynamicAnchor`, `$recursiveAnchor`, `$ref`, `$dynamicRef`, `$recursiveRef`)
    /// holds a value of the wrong type (`"$id": 5`); or, in a document with a draft-3 resource,
    /// any keyword does. Parsing refuses such a value; a model read with serde's `Deserialize`
    /// or built in code can hold one.
    InvalidKeywordValue {
        /// JSON Pointer (within its document) of the schema that has the keyword.
        location: String,
        /// The keyword.
        keyword: String,
        /// The shape the keyword needs (`a string`).
        expected: &'static str,
    },
    /// A custom metaschema requires a vocabulary this library does not know, so a schema using
    /// it cannot be processed (the specification requires refusing it).
    UnsupportedVocabulary {
        /// The metaschema URI.
        metaschema: String,
        /// The required vocabulary URI.
        vocabulary: String,
    },
}

impl RegistryError {
    /// The `$ref` this error is about, when it is about one.
    #[must_use]
    pub fn ref_str(&self) -> Option<&str> {
        match self {
            RegistryError::UnresolvableRef { ref_str, .. }
            | RegistryError::DifferingCopies { ref_str, .. }
            | RegistryError::RefTargetNotSchema { ref_str, .. }
            | RegistryError::RefNeedsEncoding { ref_str, .. } => Some(ref_str),
            RegistryError::NonStandardRef { error, .. } => error.ref_str(),
            RegistryError::InvalidUri { .. }
            | RegistryError::DuplicateId { .. }
            | RegistryError::DuplicateAnchor { .. }
            | RegistryError::Retrieve { .. }
            | RegistryError::Parse { .. }
            | RegistryError::InvalidKeywordValue { .. }
            | RegistryError::UnsupportedVocabulary { .. } => None,
        }
    }

    /// The location of the schema whose `$ref` this error is about, when it is about one.
    pub(crate) fn ref_location(&self) -> Option<&str> {
        match self {
            RegistryError::UnresolvableRef { location, .. }
            | RegistryError::DifferingCopies { location, .. }
            | RegistryError::RefTargetNotSchema { location, .. }
            | RegistryError::RefNeedsEncoding { location, .. } => Some(location),
            RegistryError::NonStandardRef { error, .. } => error.ref_location(),
            _ => None,
        }
    }

    /// [`RegistryError::ref_location`], to change it.
    fn ref_location_mut(&mut self) -> Option<&mut String> {
        match self {
            RegistryError::UnresolvableRef { location, .. }
            | RegistryError::DifferingCopies { location, .. }
            | RegistryError::RefTargetNotSchema { location, .. }
            | RegistryError::RefNeedsEncoding { location, .. } => Some(location),
            RegistryError::NonStandardRef { error, .. } => error.ref_location_mut(),
            _ => None,
        }
    }
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistryError::InvalidUri { value, reason } => {
                write!(f, "\"{value}\" is not a valid URI: {reason}")
            }
            RegistryError::DuplicateId { uri, first, second } => {
                let (first, second): (Cow<'_, str>, Cow<'_, str>) =
                    (escaped(first), escaped(second));
                write!(
                    f,
                    "duplicate schema resource \"{uri}\": declared at \"{first}\" and at \"{second}\""
                )
            }
            RegistryError::DuplicateAnchor {
                uri,
                anchor,
                first,
                second,
            } => {
                let (first, second): (Cow<'_, str>, Cow<'_, str>) =
                    (escaped(first), escaped(second));
                write!(
                    f,
                    "duplicate anchor \"{anchor}\" in schema resource \"{uri}\": declared at \"{first}\" and at \"{second}\""
                )
            }
            RegistryError::DifferingCopies {
                ref_str,
                location,
                uri,
                first,
                second,
            } => write!(
                f,
                "$ref \"{ref_str}\" at {} needs \"{uri}\", which the documents \"{first}\" and \"{second}\" both declare, and the two schemas are not the same (in their JSON, in the draft they are read in, or in the base URI their relative references resolve against)",
                display_location(location)
            ),
            RegistryError::UnresolvableRef {
                ref_str,
                location,
                target,
                reason,
            } => write!(
                f,
                "$ref \"{ref_str}\" at {} (\"{target}\") does not resolve: {reason}",
                display_location(location)
            ),
            RegistryError::RefTargetNotSchema {
                ref_str,
                location,
                target,
            } => write!(
                f,
                "$ref \"{ref_str}\" at {} (\"{target}\") points at a value that is not a schema",
                display_location(location)
            ),
            RegistryError::RefNeedsEncoding {
                ref_str,
                location,
                reason,
                encoded,
            } => write!(
                f,
                "$ref \"{ref_str}\" at {} is not a valid URI reference ({reason}): it holds characters a URI may not hold; {} to read it as \"{encoded}\"",
                display_location(location),
                crate::diagnostics::LENIENT_REFS_FIX
            ),
            RegistryError::NonStandardRef { error, suggestion } => {
                write!(f, "{error}; did you mean \"{suggestion}\"?")
            }
            RegistryError::Retrieve { uri, error } => {
                write!(f, "{COULD_NOT_RETRIEVE} \"{uri}\": {error}")
            }
            RegistryError::Parse { uri, reason } => {
                write!(f, "\"{uri}\" is not a valid schema: {reason}")
            }
            RegistryError::InvalidKeywordValue {
                location,
                keyword,
                expected,
            } => write!(
                f,
                "the value of \"{keyword}\" at {} must be {expected}",
                display_location(location)
            ),
            RegistryError::UnsupportedVocabulary {
                metaschema,
                vocabulary,
            } => write!(
                f,
                "metaschema \"{metaschema}\" requires the unsupported vocabulary \"{}\"",
                escaped(vocabulary)
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

/// A JSON Pointer as shown in messages: `root` for the empty pointer.
fn display_location(pointer: &str) -> Cow<'_, str> {
    if pointer.is_empty() {
        Cow::Borrowed("root")
    } else {
        escaped(pointer)
    }
}

/// A schema resource a consumer is evaluating in: the base URI for relative `$ref`s and the
/// dialect that applies. Obtained from [`Registry::root_scope`] and carried through
/// [`Registry::enter`] and [`Registry::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Scope(u32);

impl Scope {
    /// The scope of the resource at a position in [`Registry::resources`].
    fn from_index(index: usize) -> Scope {
        Scope(u32::try_from(index).unwrap_or(u32::MAX))
    }

    fn index(self) -> usize {
        self.0 as usize
    }
}

/// A schema a `$ref` resolved to, and the scope to evaluate it in (pass both to
/// [`Registry::enter`] before reading it).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resolved<'r> {
    /// The target schema.
    pub schema: SchemaRef<'r>,
    /// The scope the target sits in (before entering the target's own `$id`, if it has one).
    pub scope: Scope,
    /// The target's location: JSON Pointer segments from its document's root.
    pub pointer: &'r [String],
}

impl Resolved<'_> {
    /// The name of the `$defs` / `definitions` entry the target is, if it is one.
    #[must_use]
    pub fn definition_name(&self) -> Option<&str> {
        match self.pointer {
            [.., container, name] if container == "$defs" || container == "definitions" => {
                Some(name)
            }
            _ => None,
        }
    }
}

/// Why a `$ref` could not be resolved while evaluating (the registry does not know it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownRef {
    /// The `$ref` as written.
    pub ref_str: String,
}

impl fmt::Display for UnknownRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "$ref \"{}\" is not in this schema's registry (the schema is not part of it)",
            self.ref_str
        )
    }
}

/// The root schema of a loaded document.
#[derive(Debug, Clone)]
enum DocumentRoot<'a> {
    Borrowed(SchemaRef<'a>),
    Owned(Arc<Schema>),
}

impl DocumentRoot<'_> {
    fn schema_ref(&self) -> SchemaRef<'_> {
        match self {
            DocumentRoot::Borrowed(schema) => *schema,
            DocumentRoot::Owned(schema) => schema.as_schema_ref(),
        }
    }
}

#[derive(Debug)]
struct Document<'a> {
    root: DocumentRoot<'a>,
    /// The scope of the document's retrieval URI: the parent scope of its root.
    scope: Scope,
    /// How the document entered the registry; `None` for an embedded standard metaschema.
    kind: Option<RegistryDocumentKind>,
    /// Whether its `$ref`s are read leniently ([`JsonSchemaSettings::lenient_refs`]): the
    /// registry's settings say so, or the ones the document was parsed with.
    lenient_refs: bool,
    /// Whether it is an `OpenAPI` document read as one because the root was, so its `$ref`s back
    /// into the root name it as written ([`Registry::converted_reference`]).
    loaded_openapi: bool,
    /// The values outside its schema positions whose schemas were discovered because a `$ref`
    /// entered them: the only ones whose own `$ref`s were resolved.
    entered: Vec<Entered>,
}

impl Document<'_> {
    /// The dialect settings the document was parsed with; the defaults for one that was not
    /// parsed.
    fn dialect_settings(&self) -> DialectSettings {
        self.root
            .schema_ref()
            .as_object()
            .and_then(|root| root.dialect_settings)
            .unwrap_or_default()
    }
}

/// A value outside a document's schema positions that a pointer `$ref` entered, by its JSON
/// Pointer from the document's root.
#[derive(Debug)]
enum Entered {
    /// The value of an unknown keyword, whose schemas were all discovered by their content (see
    /// [`Builder::discover_unknown`]). One inside another is not listed.
    Unknown(Vec<String>),
    /// A value read as a schema only because of a `$ref`: in the value of a keyword that holds no
    /// schema (an entry named `type` in a map under an unknown keyword), one it names, or passes
    /// through when it has an id and the keyword holds no instances ([`INSTANCE_KEYWORDS`]); or
    /// one it names or passes through right under a value of the wrong kind for its keyword (an
    /// entry of an object where a list goes, `{"allOf": {..}}`).
    Data(Vec<String>),
}

impl Entered {
    /// The JSON Pointer of the value from the document's root.
    fn pointer(&self) -> &[String] {
        match self {
            Entered::Unknown(pointer) | Entered::Data(pointer) => pointer,
        }
    }
}

/// How a document entered a [`Registry`] (see [`Registry::embeddable_documents`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistryDocumentKind {
    /// The root document.
    Root,
    /// A document given with [`RegistryBuilder::parsed_document`].
    Parsed,
    /// A document given with [`RegistryBuilder::document`] or retrieved.
    Loaded,
}

/// A document of a [`Registry`] other than an embedded standard metaschema (see
/// [`Registry::embeddable_documents`]).
#[derive(Debug, Clone, Copy)]
#[cfg(feature = "codegen")]
pub(crate) struct RegistryDocument<'r> {
    /// The document's retrieval URI, normalised and strict (`json-schema:///` for a root without
    /// a base).
    pub(crate) uri: &'r str,
    /// The document's root schema.
    pub(crate) schema: SchemaRef<'r>,
    /// How it entered the registry.
    pub(crate) kind: RegistryDocumentKind,
    /// The scope of its retrieval URI when its references are written otherwise to be read without
    /// the `OpenAPI` root (see [`Registry::document_json`]).
    loaded_openapi: Option<Scope>,
    /// Its index in the registry's documents; `None` for a metaschema that is only a `$schema`.
    index: Option<usize>,
}

/// Where a `$ref` target's schema lives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetSchema {
    /// Reached through the typed model of a document, by `pointer`.
    Typed { document: usize },
    /// A raw value parsed into its own [`Schema`] (index into `Registry::detached`).
    Detached(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    schema: TargetSchema,
    pointer: Vec<String>,
    scope: Scope,
}

/// The JSON Pointers references go to in each document, by its index
/// ([`Registry::reference_targets`]).
pub(crate) type ReferenceTargets<'r> = HashMap<usize, Vec<&'r [String]>>;

#[derive(Debug)]
struct Resource {
    uri: Uri,
    /// `uri`'s strict spelling when it differs ([`strict_spelling`]).
    strict_uri: Option<Box<str>>,
    document: usize,
    pointer: Vec<String>,
    dialect: Dialect,
    /// Anchor name → JSON Pointer segments (in `document`).
    anchors: HashMap<String, Vec<String>>,
    /// `$dynamicAnchor` names (also in `anchors`).
    dynamic_anchors: HashMap<String, Vec<String>>,
    /// `$id` as written on a schema directly in this resource → the resource it declares.
    child_ids: HashMap<String, Scope>,
    /// The identifier as written that names this resource, in the enclosing resource's id
    /// keyword (2020-12 core §9.3): `None` for a document retrieved without one.
    id: Option<Box<str>>,
    /// `$ref` as written in this resource → its target.
    refs: HashMap<String, Target>,
    /// Whether another document declares its URI too.
    copies: Copies,
    /// Whether it opens in a value outside the schema positions that a `$ref` entered
    /// ([`Document::entered`]); set once the registry is built.
    #[cfg(feature = "codegen")]
    in_entered: bool,
}

/// Whether schemas of several documents declare a [`Resource`]'s URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copies {
    /// Only this one.
    None,
    /// Several, and the URI names this one.
    Named,
    /// Several, and the URI names another one. Only references inside it whose base is its URI
    /// reach it by that URI.
    Unnamed,
}

impl Resource {
    /// The resource's URI as a strict URI: borrowed, allocated once at build time only for a
    /// non-ASCII IRI.
    fn strict_uri(&self) -> &str {
        self.strict_uri.as_deref().unwrap_or(self.uri.as_str())
    }
}

/// One step of a JSON Pointer while walking, borrowed from the schema.
#[derive(Debug, Clone, Copy)]
enum Segment<'r> {
    Key(&'r str),
    Index(usize),
}

/// A schema node seen while discovering.
#[derive(Debug, Clone, Copy)]
enum Node<'r> {
    Typed(&'r JsonSchema),
    Raw(&'r Map<String, Value>),
}

impl<'r> Node<'r> {
    fn get_str(self, key: &str) -> Option<&'r str> {
        match self {
            Node::Typed(schema) => schema.extensions.get(key).and_then(Value::as_str),
            Node::Raw(obj) => obj.get(key).and_then(Value::as_str),
        }
    }

    /// The value of `key` as written, when the model keeps it raw: a typed node keeps a keyword
    /// it holds in a field there only when the value is not of the field's type.
    fn raw_value(self, key: &str) -> Option<&'r Value> {
        match self {
            Node::Typed(schema) => schema.extensions.get(key),
            Node::Raw(obj) => obj.get(key),
        }
    }

    fn get_bool(self, key: &str) -> Option<bool> {
        match self {
            Node::Typed(schema) => schema.extensions.get(key).and_then(Value::as_bool),
            Node::Raw(obj) => obj.get(key).and_then(Value::as_bool),
        }
    }

    /// The node's resource identifier, as written in `dialect`'s id keyword (draft 4's `id`, or
    /// `$id`): the other spelling is an unknown keyword there and declares nothing.
    fn id(self, dialect: Dialect) -> Option<&'r str> {
        match self {
            Node::Typed(schema) => schema.id_in(dialect),
            Node::Raw(obj) => obj.get(dialect.id_keyword()).and_then(Value::as_str),
        }
    }

    fn ref_(self) -> Option<&'r str> {
        match self {
            Node::Typed(schema) => schema.ref_.as_deref(),
            Node::Raw(_) => self.get_str("$ref"),
        }
    }

    fn schema_uri(self) -> Option<&'r str> {
        match self {
            Node::Typed(schema) => schema.schema.as_deref(),
            Node::Raw(_) => self.get_str("$schema"),
        }
    }

    /// The `$id` that takes effect: none when a draft-4–7 `$ref` sibling makes it ignored.
    fn effective_id(self, dialect: Dialect) -> Option<&'r str> {
        if dialect.ref_siblings == RefSiblings::Ignored && self.ref_().is_some() {
            return None;
        }
        self.id(dialect)
    }
}

/// Whether `dialect` reads a plain-name fragment of an id as an anchor (drafts 4 to 7).
fn reads_id_anchors(dialect: Dialect) -> bool {
    dialect.keyword("$anchor").is_none()
}

/// The anchor the id of `node`, which opens a resource of `dialect` with the id `id` (whose
/// part before `#` is `resource_part`), declares in that draft, beside what the enclosing draft
/// reads: the resource is processed with its own dialect (2020-12 core §9.3.2), so a draft 4–7
/// resource inside a 2019-09 or later one is named `a` by the fragment of its own id keyword
/// (`$id`, or draft 4's `id`) when that names the same resource. A draft-4 `id` read here that is
/// not a URI reference is an error, as `id` is: [`RegistryError::InvalidUri`].
fn own_draft_anchor<'r>(
    node: Node<'r>,
    id: &'r str,
    resource_part: &str,
    dialect: Dialect,
) -> Result<Option<&'r str>, RegistryError> {
    // A `$ref` beside the id makes it ignored in this draft, its fragment included.
    if !reads_id_anchors(dialect) || node.effective_id(dialect).is_none() {
        return Ok(None);
    }
    let own: &'r str = match dialect.id_keyword() {
        // `id` itself, which the caller checked.
        "$id" => id,
        keyword => match node.get_str(keyword) {
            Some(own) => {
                parse_uri_reference(own).map_err(|reason| RegistryError::InvalidUri {
                    value: own.to_string(),
                    reason,
                })?;
                own
            }
            None => return Ok(None),
        },
    };
    Ok(own
        .split_once('#')
        .and_then(|(own_resource, fragment)| (own_resource == resource_part).then_some(fragment)))
}

/// The anchor name a plain-name id `fragment` declares: the fragment percent-decoded, as a
/// `$ref` fragment is before its anchor is looked up, so `x.json#%C3%A4` and `x.json#ä` both
/// declare `ä`. A fragment that does not decode to UTF-8 (`#%FF`, valid URI syntax) declares no
/// anchor: no `$ref` can name it (a `$ref` fragment that does not decode is rejected), and
/// keeping it as written would make it collide with, and be reached by, the fragment that
/// decodes to the same text (`#%25FF`, which names `%FF`). A malformed escape (`#a%zz`) never
/// gets here: the id is not a URI reference ([`RegistryError::InvalidUri`]).
fn id_anchor_name(fragment: &str) -> Option<Cow<'_, str>> {
    fragment_to_pointer(fragment)
}

/// The anchor an id fragment declares, named as a `$ref` fragment names it (percent-decoded:
/// `%C3%A4` is `ä`): none for an empty fragment or a JSON Pointer.
fn plain_name_anchor(fragment: Option<&str>) -> Option<Cow<'_, str>> {
    fragment
        .and_then(id_anchor_name)
        .filter(|name| !name.is_empty() && !name.starts_with('/'))
}

/// The references `node` makes that the registry resolves: `$ref`, and, where `dialect` defines
/// them, `$dynamicRef` and `$recursiveRef` (which first resolve like `$ref`) and `#` for a
/// `$recursiveAnchor: true` (its resource root is the target of a dynamic `$recursiveRef`).
fn references(node: Node<'_>, dialect: Dialect) -> impl Iterator<Item = &str> {
    // The node's own keys first: they are usually absent, which skips the keyword-table lookup.
    let defined = |key: &str| dialect.keyword(key).is_some();
    let recursive_anchor: bool =
        node.get_bool("$recursiveAnchor") == Some(true) && defined("$recursiveAnchor");
    [
        node.ref_(),
        node.get_str("$dynamicRef")
            .filter(|_| defined("$dynamicRef")),
        node.get_str("$recursiveRef")
            .filter(|_| defined("$recursiveRef")),
        recursive_anchor.then_some("#"),
    ]
    .into_iter()
    .flatten()
}

/// The keywords whose values are instances, or hold them.
pub(crate) const INSTANCE_KEYWORDS: [&str; 4] = ["enum", "const", "default", "examples"];

/// What a walk along a JSON Pointer is looking at.
#[derive(Debug, Clone, Copy)]
enum Step<'r> {
    /// A schema in the typed model.
    Typed(SchemaRef<'r>),
    /// A raw value at a schema position.
    RawSchema(&'r Value),
    /// A raw keyword value (an array or a map) whose entries are schema positions: one more
    /// segment selects one.
    RawContainer(&'r Value),
    /// A raw value of a keyword the dialect defines with no subschemas (`title`, `required`, ...),
    /// or inside one: data, never a schema position.
    RawData(&'r Value),
    /// The same for a keyword that holds instances ([`INSTANCE_KEYWORDS`]).
    RawInstance(&'r Value),
    /// A raw value of a keyword the dialect does not define, or inside one, that its content
    /// does not show to be a schema (see [`is_schema_content`]): a container of other values.
    RawUnknown(&'r Value),
    /// A typed value that is not a schema (`properties` itself, `title`, `required`, ...).
    NotSchema,
    /// Nothing is there: a map without the key, a list without the index, an absent subschema.
    Missing,
}

/// A builder for a [`Registry`] with documents, a retriever, a base URI, or settings beyond the
/// defaults of [`Registry::new`].
pub struct RegistryBuilder<'b> {
    base_uri: Option<String>,
    documents: HashMap<String, Value>,
    parsed_documents: Vec<(String, SchemaRef<'b>)>,
    retriever: Box<dyn Retrieve + 'b>,
    /// See [`RegistryBuilder::async_retriever`].
    #[cfg(feature = "async")]
    async_retriever: Option<Box<dyn AsyncRetrieve + 'b>>,
    settings: JsonSchemaSettings,
    /// Absolute URIs resolved as if written as `$ref` in the root resource.
    entries: Vec<String>,
    /// See [`RegistryBuilder::vocabulary`].
    vocabularies: Vec<String>,
    /// See [`RegistryBuilder::embedded_ids`].
    embedded_ids: Option<(Arc<EmbeddedIds<'b>>, usize)>,
}

impl fmt::Debug for RegistryBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryBuilder")
            .field("base_uri", &self.base_uri)
            .field("documents", &self.documents.keys().collect::<Vec<_>>())
            .field(
                "parsed_documents",
                &self
                    .parsed_documents
                    .iter()
                    .map(|(uri, _)| uri)
                    .collect::<Vec<_>>(),
            )
            .field("settings", &self.settings)
            .field("entries", &self.entries)
            .field("vocabularies", &self.vocabularies)
            .finish_non_exhaustive()
    }
}

impl Default for RegistryBuilder<'_> {
    fn default() -> Self {
        RegistryBuilder {
            base_uri: None,
            documents: HashMap::new(),
            parsed_documents: Vec::new(),
            retriever: Box::new(OfflineRetriever),
            #[cfg(feature = "async")]
            async_retriever: None,
            settings: JsonSchemaSettings::default(),
            entries: Vec::new(),
            vocabularies: Vec::new(),
            embedded_ids: None,
        }
    }
}

impl<'b> RegistryBuilder<'b> {
    /// The root document's retrieval URI: the base for its relative `$id`s and `$ref`s.
    /// Default: [`DEFAULT_BASE_URI`].
    #[must_use]
    pub fn base_uri(mut self, uri: impl Into<String>) -> Self {
        self.base_uri = Some(uri.into());
        self
    }

    /// Adds a document the root may reference, identified by `uri` (absolute; normalised, and a
    /// fragment ignored). A `$ref` reaches it by `uri` or by an `$id` in it. It is parsed only if a
    /// `$ref` or `$schema` names it, or a `$ref` names no document given.
    /// A `uri` that is not an absolute URI makes [`RegistryBuilder::build`] fail. Read its text
    /// with [`schema_value_from_str`](crate::schema_value_from_str), which refuses a key repeated
    /// in one object: a [`Value`] cannot show one.
    #[must_use]
    pub fn document(mut self, uri: impl Into<String>, document: Value) -> Self {
        self.documents.insert(uri.into(), document);
        self
    }

    /// Adds an already parsed document the root may reference, retrieved from `uri` (absolute;
    /// normalised, and a fragment ignored). A `$ref` reaches it by `uri` or, when its root has an
    /// `$id`, by that `$id` resolved against `uri`; two documents that claim one URI must hold
    /// equal schemas for it ([`RegistryError::DifferingCopies`]). A `$ref` that no document's URI or root `$id` matches reaches it by an `$id`
    /// deeper in it. The registry borrows the document instead of parsing it again, so a
    /// consumer that walks it from several registries sees the same schema objects. It is
    /// discovered only if a `$ref` reaches it. A `uri` that is not an absolute URI makes
    /// [`RegistryBuilder::build`] fail.
    #[must_use]
    pub fn parsed_document(
        mut self,
        uri: impl Into<String>,
        document: impl Into<SchemaRef<'b>>,
    ) -> Self {
        self.parsed_documents.push((uri.into(), document.into()));
        self
    }

    /// The retriever for referenced documents that are neither embedded metaschemas nor given
    /// with [`RegistryBuilder::document`] or [`RegistryBuilder::parsed_document`], nor declared by
    /// an `$id` in one given. Default:
    /// [`OfflineRetriever`].
    #[must_use]
    pub fn retriever(mut self, retriever: impl Retrieve + 'b) -> Self {
        self.retriever = Box::new(retriever);
        self
    }

    /// The settings referenced documents are parsed with. Their own `$schema` decides their
    /// draft; one without `$schema` takes the draft of the resource that references it.
    #[must_use]
    pub fn settings(mut self, settings: JsonSchemaSettings) -> Self {
        self.settings = settings;
        self
    }

    /// Declares the vocabulary `uri` known, so a custom metaschema whose `$vocabulary` requires
    /// it is accepted rather than a [`RegistryError::UnsupportedVocabulary`]. Its keywords are
    /// whatever custom keywords the validator is given
    /// ([`CompiledSchemaBuilder::keyword`](crate::CompiledSchemaBuilder::keyword)). The URI is
    /// compared exactly as written.
    #[must_use]
    pub fn vocabulary(mut self, uri: impl Into<String>) -> Self {
        self.vocabularies.push(uri.into());
        self
    }

    /// Adds an entry: an absolute URI (its fragment a JSON Pointer, empty, or an anchor) resolved
    /// while building exactly like a `$ref` written in the root resource, so it may load a
    /// document given to the builder and reach a schema the typed model keeps raw. After
    /// building, [`Registry::resolve`] in [`Registry::root_scope`] returns its target. One that
    /// does not resolve is a [`RegistryError::UnresolvableRef`] (or
    /// [`RegistryError::RefTargetNotSchema`]) with an empty location.
    #[must_use]
    pub(crate) fn entry(mut self, uri: impl Into<String>) -> Self {
        self.entries.push(uri.into());
        self
    }

    /// Looks for embedded `$id`s in `ids`, whose document at `root` is the one to build for,
    /// instead of in the parsed documents given to this builder: registries that share it search
    /// its documents once. Each builder must have the same settings, and give a parsed document
    /// under its URI in `ids`.
    #[must_use]
    #[cfg(feature = "codegen")]
    pub(crate) fn embedded_ids(mut self, ids: Arc<EmbeddedIds<'b>>, root: usize) -> Self {
        self.embedded_ids = Some((ids, root));
        self
    }

    /// Builds the registry for `root`.
    ///
    /// # Errors
    ///
    /// Returns every problem found ([`RegistryErrors`], one [`RegistryError`] each, in the
    /// order found): a `$ref` that does not resolve, or whose URI two documents declare for
    /// schemas that differ, a resource or anchor declared twice in one document, a
    /// referenced document that cannot be retrieved or parsed, a custom metaschema that requires
    /// an unknown vocabulary. A base or document URI given to the builder that is not an
    /// absolute URI is reported before the root is looked at, as the only errors.
    pub fn build<'a>(self, root: impl Into<SchemaRef<'a>>) -> Result<Registry<'a>, RegistryErrors>
    where
        'b: 'a,
    {
        Builder::new(self)?.build(DocumentRoot::Borrowed(root.into()))
    }

    /// Builds the registry for an owned `root` (the registry keeps it).
    ///
    /// # Errors
    ///
    /// See [`RegistryBuilder::build`].
    pub fn build_owned(self, root: Schema) -> Result<Registry<'b>, RegistryErrors> {
        Builder::new(self)?.build(DocumentRoot::Owned(Arc::new(root)))
    }
}

/// Every schema resource reachable from a root schema, with each `$ref` resolved. See the
/// [module documentation](self).
#[derive(Debug)]
pub struct Registry<'a> {
    documents: Vec<Document<'a>>,
    detached: Vec<Schema>,
    resources: Vec<Resource>,
    /// The custom metaschemas a document's `$schema` named (and the ones their own `$schema`
    /// named in turn), each read only for its `$vocabulary` and base draft: retrieval URI, its
    /// strict spelling ([`strict_spelling`]) and root, in the order they were loaded.
    metaschemas: Vec<(Uri, Option<Box<str>>, Arc<Schema>)>,
    /// The detached schemas with an object read in draft 3, by their document and the length of
    /// their JSON Pointer in it, then by that pointer: finding the ones a location is in asks
    /// once per length, not once per schema.
    #[cfg(feature = "codegen")]
    written: BTreeMap<(usize, usize), HashMap<Vec<String>, Written>>,
}

/// A detached schema as its document writes it, where parsing may have rewritten it (DESIGN.md,
/// *Draft 3*).
#[cfg(feature = "codegen")]
#[derive(Debug)]
struct Written {
    /// As its document writes it, except that a `type` list with schemas has each of its names
    /// written as a schema too ([`write_type_branches`]), as in [`Registry::document_json`].
    value: Value,
    /// The scope it is entered from.
    scope: Scope,
    /// What it was parsed with.
    dialect: Dialect,
    settings: JsonSchemaSettings,
    /// [`rewritten_places`] of each object in `value` asked for so far, by its JSON Pointer
    /// segments in the document. Kept because working it out reads the whole of a form, once for
    /// each schema in it otherwise.
    places: Mutex<HashMap<Vec<String>, WrittenByRead>>,
}

/// Where each schema in the forms of an object is written, by where it is read: JSON Pointer
/// segments below the object.
#[cfg(feature = "codegen")]
type WrittenByRead = BTreeMap<Vec<String>, Vec<String>>;

/// A `$ref` waiting to be resolved: the scope it appears in, the reference as written, and where
/// the schema that has it is.
struct PendingRef {
    scope: Scope,
    ref_str: String,
    origin: RefOrigin,
}

/// What [`Builder::resolve_pending`] does with a `$ref` to a URI no resource has. One to an
/// anchor its resource does not declare yet is parked until [`RefStep::Report`].
#[derive(Clone, Copy)]
enum RefStep {
    /// Defer it: a pointer `$ref` still queued may enter the unknown keyword that declares it.
    Resolve,
    /// Load the document it names if that is one given to the builder or a standard metaschema.
    Given,
    /// Load the given document that declares its URI in an embedded `$id`.
    Embedded,
    /// Retrieve the document it names; when that fails, park it.
    Retrieve,
    /// Report it unresolvable: nothing is left that could declare its URI.
    Report,
}

/// Where a queued `$ref` is written.
enum RefOrigin {
    /// In a document walk: the walk and the node's visit number in it. The JSON Pointer is built
    /// only if the `$ref` does not resolve (see [`Builder::replay`]), since most do.
    Walk { walk: usize, visit: usize },
    /// In a raw value discovered as a `$ref` target: its encoded JSON Pointer.
    Located(String),
}

/// One discovery walk of a document from its root, kept so a failed `$ref`'s location can be
/// found again by replaying it.
struct Walk {
    document: usize,
    /// `(visit number, scope)` for each node whose scope differs from its parent's (a node with
    /// `$id`): with these the replay visits the same nodes in the same order.
    scope_changes: Vec<(usize, Scope)>,
}

/// How many documents, resources, errors and walks a [`Builder`] holds.
#[derive(Clone, Copy)]
struct Lengths {
    documents: usize,
    resources: usize,
    errors: usize,
    walks: usize,
}

/// The registry's error for `error`, found reading the document at `uri` as parsing would.
fn unread_error(uri: &Uri, error: &JsonSchemaParseError) -> RegistryError {
    match error {
        JsonSchemaParseError::InvalidKeywordValue {
            keyword,
            path,
            expected,
            ..
        }
        | JsonSchemaParseError::BooleanSubschema {
            keyword,
            path,
            expected,
            ..
        } => RegistryError::InvalidKeywordValue {
            location: path.to_string(),
            keyword: keyword.clone(),
            expected,
        },
        error => RegistryError::Parse {
            uri: uri.to_string(),
            reason: error.to_string(),
        },
    }
}

/// The error of `pending`, whose `uri` each of `documents` declares for another schema.
fn differing_copies(pending: PendingRef, uri: &Uri, documents: &Differing) -> RegistryError {
    RegistryError::DifferingCopies {
        ref_str: pending.ref_str,
        location: match pending.origin {
            RefOrigin::Located(location) => location,
            RefOrigin::Walk { .. } => String::new(),
        },
        uri: uri.to_string(),
        first: documents.0.to_string(),
        second: documents.1.to_string(),
    }
}

/// Build-time state around the registry being built.
struct Builder<'a, 'b> {
    registry: Registry<'a>,
    by_uri: HashMap<Uri, Scope>,
    root_base: Uri,
    documents: HashMap<String, Value>,
    /// The documents given as JSON, by URI: the URI, and whether the document was loaded.
    /// [`Builder::fetch_uncached`] takes them out of `documents`.
    given_json: BTreeMap<String, (Uri, bool)>,
    /// Parsed documents given to the builder: retrieval URI and root.
    parsed_documents: Vec<(Uri, SchemaRef<'b>)>,
    /// Where embedded `$id`s are looked for, if not in `parsed_documents`, and which of its
    /// documents is the root. See [`Builder::load_embedded`].
    embedded_ids: Option<(Arc<EmbeddedIds<'b>>, usize)>,
    /// Index in `parsed_documents` by what [`EmbeddedIds`] knows a document by. The first search
    /// fills it, and adds the documents only `embedded_ids` has.
    parsed_at: Option<HashMap<ParsedKey, usize>>,
    /// Index in `parsed_documents` by retrieval URI and by root `$id`.
    parsed_by_uri: HashMap<Uri, usize>,
    /// The URIs that two given documents have as retrieval URI or (parsed) root `$id`.
    claimed_twice: Vec<Uri>,
    /// Whether each of `parsed_documents` has been added (discovered).
    parsed_added: Vec<bool>,
    retriever: Box<dyn Retrieve + 'b>,
    settings: JsonSchemaSettings,
    /// What the root kept of the `OpenAPI` document it was parsed from
    /// ([`JsonSchema::openapi`]): when set, a loaded `OpenAPI` document is read as `OpenAPI` too
    /// (see [`Builder::fetch_uncached`]).
    openapi: Option<OpenApiSource>,
    /// Documents fetched (for a `$ref` or a custom `$schema`), by URI, before or after they
    /// are discovered.
    fetched: HashMap<Uri, Arc<Schema>>,
    /// Detached schemas by `(document, pointer)`.
    detached_at: HashMap<(usize, Vec<String>), usize>,
    /// Values of unknown keywords whose subtrees were classified and their schemas discovered, and
    /// values discovered because a `$ref` led into them, by `(document, pointer)`. See
    /// [`Builder::discover_unknown`] and [`Builder::enter_data`].
    discovered_unknown: HashSet<(usize, Vec<String>)>,
    /// [`is_schema_content`] verdicts for raw objects walked by [`Builder::locate`], by the
    /// object's address and the dialect. See [`Builder::classify`].
    schema_content: HashMap<(usize, Dialect), bool>,
    /// `$ref`s waiting to be resolved, in discovery order.
    pending: VecDeque<PendingRef>,
    /// `$ref`s to a URI no resource had when they were taken from `pending`, in that order.
    /// See [`Builder::build`].
    deferred: VecDeque<PendingRef>,
    /// Deferred `$ref`s whose URI names no given document, waiting to be looked for among the
    /// `$id`s embedded in them.
    unnamed: VecDeque<PendingRef>,
    /// `$ref`s whose URI no given document declares, waiting to be retrieved.
    remote: VecDeque<PendingRef>,
    /// Resources whose URI a resource of an earlier document has: that one and this one.
    copies: Vec<(Scope, Scope)>,
    /// The second of each of `copies`, by document and URI.
    copy_at: HashMap<(usize, Uri), Scope>,
    /// Deferred `$ref`s whose document could not be loaded, in that order; `None` once a
    /// resource with the URI appeared and the `$ref` went back to `pending`. See
    /// [`Builder::build`].
    parked: Vec<Option<PendingRef>>,
    /// Indexes in `parked` by the resource URI each waits for.
    parked_by_uri: HashMap<Uri, Vec<usize>>,
    /// Documents that could not be fetched, by URI, so each is tried once.
    fetch_failed: HashMap<Uri, RegistryError>,
    /// Every problem found so far, in the order found.
    errors: Vec<RegistryError>,
    /// Document walks, for [`Builder::replay`].
    walks: Vec<Walk>,
    /// See [`RegistryBuilder::entry`].
    entries: Vec<String>,
    /// See [`RegistryBuilder::vocabulary`].
    vocabularies: Vec<String>,
    /// The error of a model document (one the caller built, so the parser did not bound it)
    /// that nests past the limit; building stops at it. See [`Builder::add_document`].
    too_deep: Option<RegistryError>,
}

/// The URI the root `$id` of the parsed `document` gives it, if any.
fn root_id(document: SchemaRef<'_>, retrieval: &Uri) -> Option<Uri> {
    let schema: &JsonSchema = document.as_object()?;
    let id: &str = Node::Typed(schema).effective_id(schema.dialect())?;
    resolve_uri(retrieval, id)
        .ok()
        .map(|uri| without_fragment(&uri))
}

impl<'a, 'b: 'a> Builder<'a, 'b> {
    /// Checks the builder's URIs; every one that is not an absolute URI is an error.
    fn new(options: RegistryBuilder<'b>) -> Result<Self, RegistryErrors> {
        let invalid = |value: &str, reason: String| RegistryError::InvalidUri {
            value: value.to_string(),
            reason,
        };
        let mut errors: Vec<RegistryError> = Vec::new();
        let base_text: &str = options.base_uri.as_deref().unwrap_or(DEFAULT_BASE_URI);
        let root_base: Result<Uri, String> = parse_uri(base_text).map(|uri| without_fragment(&uri));
        if let Err(reason) = &root_base {
            errors.push(invalid(base_text, reason.clone()));
        }
        // Sorted, so invalid document URIs are reported in a stable order.
        let mut given: Vec<(String, Value)> = options.documents.into_iter().collect();
        given.sort_by(|(a, _), (b, _)| a.cmp(b));
        let mut documents: HashMap<String, Value> = HashMap::new();
        let mut given_json: BTreeMap<String, (Uri, bool)> = BTreeMap::new();
        for (uri, document) in given {
            match parse_uri(&uri) {
                Ok(parsed) => {
                    let parsed: Uri = without_fragment(&parsed);
                    documents.insert(parsed.to_string(), document);
                    given_json.insert(parsed.to_string(), (parsed, false));
                }
                Err(reason) => errors.push(invalid(&uri, reason)),
            }
        }
        let mut parsed_documents: Vec<(Uri, SchemaRef<'b>)> = Vec::new();
        let mut parsed_by_uri: HashMap<Uri, usize> = HashMap::new();
        let mut claimed_twice: Vec<Uri> = Vec::new();
        let mut claim = |uri: Uri, index: usize| {
            let first: usize = *parsed_by_uri.entry(uri.clone()).or_insert(index);
            if first != index || given_json.contains_key(uri.as_str()) {
                claimed_twice.push(uri);
            }
        };
        for (uri, document) in options.parsed_documents {
            let retrieval: Uri = match parse_uri(&uri) {
                Ok(parsed) => without_fragment(&parsed),
                Err(reason) => {
                    errors.push(invalid(&uri, reason));
                    continue;
                }
            };
            let index: usize = parsed_documents.len();
            claim(retrieval.clone(), index);
            if let Some(id) = root_id(document, &retrieval) {
                claim(id, index);
            }
            parsed_documents.push((retrieval, document));
        }
        if let Some(errors) = ErrorList::from_vec(errors) {
            return Err(errors);
        }
        let parsed_added: Vec<bool> = vec![false; parsed_documents.len()];
        let root_base: Uri =
            root_base.map_err(|reason| ErrorList::new(invalid(base_text, reason)))?;
        Ok(Builder {
            registry: Registry {
                documents: Vec::new(),
                detached: Vec::new(),
                resources: Vec::new(),
                metaschemas: Vec::new(),
                #[cfg(feature = "codegen")]
                written: BTreeMap::new(),
            },
            by_uri: HashMap::new(),
            root_base,
            given_json,
            claimed_twice,
            documents,
            parsed_documents,
            embedded_ids: options.embedded_ids,
            parsed_at: None,
            parsed_by_uri,
            parsed_added,
            retriever: options.retriever,
            settings: options.settings,
            openapi: None,
            fetched: HashMap::new(),
            detached_at: HashMap::new(),
            discovered_unknown: HashSet::new(),
            schema_content: HashMap::new(),
            pending: VecDeque::new(),
            deferred: VecDeque::new(),
            unnamed: VecDeque::new(),
            remote: VecDeque::new(),
            copies: Vec::new(),
            copy_at: HashMap::new(),
            parked: Vec::new(),
            parked_by_uri: HashMap::new(),
            fetch_failed: HashMap::new(),
            errors: Vec::new(),
            walks: Vec::new(),
            entries: options.entries,
            vocabularies: options.vocabularies,
            too_deep: None,
        })
    }

    /// Discovers the root, then resolves every `$ref` (loading and discovering the documents
    /// they name) until none is left. Each problem is recorded and building carries on; the
    /// registry is returned only when there was none.
    fn build(mut self, root: DocumentRoot<'a>) -> Result<Registry<'a>, RegistryErrors> {
        let base: Uri = self.root_base.clone();
        self.openapi = root
            .schema_ref()
            .as_object()
            .and_then(|object| object.openapi.clone());
        self.add_document(base, root, None, Some(RegistryDocumentKind::Root));
        if let Some(error) = self.too_deep.take() {
            return Err(RegistryErrors::new(error));
        }
        let root_scope: Scope = self.registry.documents[0].scope;
        for ref_str in std::mem::take(&mut self.entries) {
            self.pending.push_back(PendingRef {
                scope: root_scope,
                ref_str,
                origin: RefOrigin::Located(String::new()),
            });
        }
        // Failed `$ref`s whose location is still to be found: (error index, walk, visit).
        let mut unlocated: Vec<(usize, usize, usize)> = Vec::new();
        // A `$ref` to a URI no resource has is deferred; one is taken back, loading what it
        // names, only once every `$ref` of the documents at hand is resolved, so a pointer `$ref`
        // in them entering an unknown keyword declares its ids first whatever the order. One
        // whose document cannot be loaded is parked, not reported: a pointer `$ref` in a document
        // loaded later may still declare its URI, which sends it back to `pending`. Those still
        // parked once nothing else is left are reported, in parking order. A `$ref` to an anchor
        // its resource does not declare yet is parked too, and resolves then if a pointer `$ref`
        // entered the unknown keyword that declares it. Each `$ref` is deferred, parked and
        // reported at most once. The documents given are loaded for every `$ref` that names one
        // before an embedded `$id` is looked for, and that before anything is retrieved, so
        // which of two copies a URI names does not depend on the order of the `$ref`s.
        let mut reported: usize = 0;
        let complete: bool = loop {
            // The walks over a document nested past the limit would recurse too deep.
            if let Some(error) = self.too_deep.take() {
                self.errors.push(error);
                break false;
            }
            let (pending, step): (PendingRef, RefStep) =
                if let Some(pending) = self.pending.pop_front() {
                    (pending, RefStep::Resolve)
                } else if let Some(pending) = self.deferred.pop_front() {
                    (pending, RefStep::Given)
                } else if let Some(pending) = self.unnamed.pop_front() {
                    (pending, RefStep::Embedded)
                } else if let Some(pending) = self.remote.pop_front() {
                    (pending, RefStep::Retrieve)
                } else if let Some(slot) = self.parked.get_mut(reported) {
                    reported += 1;
                    match slot.take() {
                        Some(pending) => (pending, RefStep::Report),
                        None => continue,
                    }
                } else {
                    break true;
                };
            let walk_visit: Option<(usize, usize)> = match pending.origin {
                RefOrigin::Walk { walk, visit } => Some((walk, visit)),
                RefOrigin::Located(_) => None,
            };
            // Resolving may record other problems first (a document it loads), so the error's
            // index is taken after.
            if let Err(error) = self.resolve_pending(pending, step) {
                if let Some((walk, visit)) = walk_visit {
                    unlocated.push((self.errors.len(), walk, visit));
                }
                self.errors.push(error);
            }
        };
        self.locate_failed_refs(&unlocated);
        if complete {
            self.check_copies();
        }
        // A schema discovered twice (through the typed model and as a `$ref` target) reports
        // its problems twice; keep the first of each.
        let mut errors: Vec<RegistryError> = Vec::with_capacity(self.errors.len());
        for error in self.errors {
            if !errors.contains(&error) {
                errors.push(error);
            }
        }
        if let Some(errors) = ErrorList::from_vec(errors) {
            return Err(errors);
        }
        #[cfg(feature = "codegen")]
        self.registry.mark_entered_resources();
        Ok(self.registry)
    }

    /// Adds a document under its retrieval `uri` and discovers it.
    fn add_document(
        &mut self,
        uri: Uri,
        root: DocumentRoot<'a>,
        inherited: Option<Dialect>,
        kind: Option<RegistryDocumentKind>,
    ) {
        let before: Lengths = self.lengths();
        self.discover_document(uri.clone(), root, inherited, kind);
        // A model that was not parsed, or was parsed in another draft than the one it is read in
        // here, may hold draft 3's own forms, which parsing rewrites, and values it refuses: it
        // is read as parsing would, and discovered again if that rewrote it. Only a document
        // with a draft-3 resource needs it.
        if self.too_deep.is_some()
            || !self.registry.resources[before.resources..]
                .iter()
                .any(|resource| resource.dialect.draft3_forms())
        {
            return;
        }
        let document: &Document<'a> = &self.registry.documents[before.documents];
        // The document's own resource, in the dialect discovery gave it.
        let dialect: Dialect = self.registry.resources[before.resources].dialect;
        let Some(schema) = document.root.schema_ref().as_object() else {
            self.errors
                .push(unread_error(&uri, &boolean_document(dialect.spec_version)));
            return;
        };
        match read_unparsed_model(schema, Some(dialect)) {
            Ok(None) => {}
            Ok(Some(schema)) => {
                self.forget_since(before);
                self.discover_document(uri, DocumentRoot::Owned(Arc::new(schema)), inherited, kind);
            }
            Err(errors) => {
                self.errors
                    .extend(errors.iter().map(|error| unread_error(&uri, error)));
            }
        }
    }

    /// How much has been recorded so far (see [`Builder::forget_since`]).
    fn lengths(&self) -> Lengths {
        Lengths {
            documents: self.registry.documents.len(),
            resources: self.registry.resources.len(),
            errors: self.errors.len(),
            walks: self.walks.len(),
        }
    }

    /// Forgets the document discovered since `before`, as if it had not been added. A `$ref`
    /// taken back from `parked` for one of its URIs stays in `pending`.
    fn forget_since(&mut self, before: Lengths) {
        let known = |scope: Scope| scope.index() < before.resources;
        self.registry.documents.truncate(before.documents);
        self.registry.resources.truncate(before.resources);
        self.errors.truncate(before.errors);
        self.walks.truncate(before.walks);
        self.by_uri.retain(|_, scope| known(*scope));
        self.copies.retain(|(_, copy)| known(*copy));
        self.copy_at.retain(|_, copy| known(*copy));
        self.pending.retain(|pending| known(pending.scope));
    }

    /// Adds a document under its retrieval `uri` and walks it; see [`Builder::add_document`].
    fn discover_document(
        &mut self,
        uri: Uri,
        root: DocumentRoot<'a>,
        inherited: Option<Dialect>,
        kind: Option<RegistryDocumentKind>,
    ) {
        let document: usize = self.registry.documents.len();
        let dialect: Dialect = match root.schema_ref() {
            SchemaRef::Object(schema) => self.document_dialect(schema, inherited),
            SchemaRef::Bool(_) => inherited.unwrap_or_default(),
        };
        let retrieval: String = uri.to_string();
        let scope: Scope = self.add_resource(uri, document, Vec::new(), dialect);
        let walked: DocumentRoot<'a> = root.clone();
        let lenient_refs: bool = self.settings.lenient_refs
            || root
                .schema_ref()
                .as_object()
                .and_then(|schema| schema.dialect_settings)
                .is_some_and(|settings| settings.lenient_refs);
        let loaded_openapi: bool = self.openapi.is_some()
            && kind == Some(RegistryDocumentKind::Loaded)
            && root
                .schema_ref()
                .as_object()
                .and_then(|schema| schema.extensions.get("openapi"))
                .is_some_and(Value::is_string);
        self.registry.documents.push(Document {
            root,
            scope,
            kind,
            lenient_refs,
            loaded_openapi,
            entered: Vec::new(),
        });
        // A model the caller built (a borrowed root or parsed document, or an owned root) can
        // nest without limit, and the walks after discovery recurse over it, so discovery
        // checks its nesting. A retrieved document or metaschema was parsed here: bounded.
        let bound: bool = matches!(walked, DocumentRoot::Borrowed(_))
            || matches!(
                kind,
                Some(RegistryDocumentKind::Root | RegistryDocumentKind::Parsed)
            );
        let node: Option<Node<'_>> = walked.schema_ref().as_object().map(Node::Typed);
        if let Some(node) = node {
            let walk: usize = self.walks.len();
            self.walks.push(Walk {
                document,
                scope_changes: Vec::new(),
            });
            let fits: bool = self.discover(node, document, &[], scope, Some(walk), bound);
            // Only a model too deep is walked again, for the error's path.
            if !fits && let Err(error) = check_model_nesting(walked.schema_ref()) {
                self.too_deep.get_or_insert(RegistryError::Parse {
                    uri: retrieval,
                    reason: error.to_string(),
                });
            }
        }
    }

    /// The dialect of a document root: the forced draft when its parse settings force one;
    /// else its `$schema` (a custom metaschema is loaded for its `$vocabulary`); else `inherited`
    /// (the referencing resource's) for a loaded document without `$schema`, or the default draft
    /// for the root document. The document's per-flag overrides apply on top.
    fn document_dialect(&mut self, schema: &JsonSchema, inherited: Option<Dialect>) -> Dialect {
        let settings: DialectSettings = schema.dialect_settings.unwrap_or_default();
        if settings.forced_spec_version.is_some() {
            return schema.dialect();
        }
        let dialect: Dialect = match (schema.schema.as_deref(), inherited) {
            (None, Some(dialect)) => dialect,
            (uri, _) => self.dialect_for_schema_uri(uri, schema.dialect()),
        };
        settings.apply_overrides(dialect)
    }

    /// The dialect `$schema: uri` selects; `fallback` when absent or when a custom metaschema
    /// cannot be loaded. A required vocabulary neither this library nor
    /// [`RegistryBuilder::vocabulary`] knows is [`RegistryError::UnsupportedVocabulary`]; the
    /// dialect is then built without it.
    fn dialect_for_schema_uri(&mut self, uri: Option<&str>, fallback: Dialect) -> Dialect {
        let Some(uri) = uri else {
            return fallback;
        };
        if let Some(version) = SpecVersion::from_schema_uri(uri) {
            return Dialect::for_spec_version(version);
        }
        let Ok(meta_uri) = parse_uri(uri).map(|u| without_fragment(&u)) else {
            return fallback;
        };
        let metaschema: Arc<Schema> = match self.load_metaschema(&meta_uri) {
            Ok(m) => m,
            Err(e) => {
                log::debug!(
                    "custom metaschema \"{uri}\" could not be loaded ({e}); using {fallback:?}"
                );
                return fallback;
            }
        };
        self.record_metaschema(&meta_uri, &metaschema);
        let Some(meta) = metaschema.as_object() else {
            return fallback;
        };
        // The metaschema's own `$schema` decides the base draft (following a chain of custom
        // metaschemas until a standard one); a chain that never reaches one takes the fallback
        // draft (`default_spec_version`; DESIGN.md, *Custom metaschemas and `$vocabulary`*).
        let mut base: Option<SpecVersion> = None;
        let mut next: Option<String> = meta.schema.clone();
        let mut seen: Vec<Uri> = vec![meta_uri.clone()];
        while let Some(next_uri) = next.take() {
            if let Some(version) = SpecVersion::from_schema_uri(&next_uri) {
                base = Some(version);
                break;
            }
            let Ok(parsed) = parse_uri(&next_uri).map(|u| without_fragment(&u)) else {
                break;
            };
            if seen.contains(&parsed) {
                break;
            }
            seen.push(parsed.clone());
            if let Ok(doc) = self.load_metaschema(&parsed) {
                self.record_metaschema(&parsed, &doc);
                next = doc.as_object().and_then(|o| o.schema.clone());
            }
        }
        let mut dialect: Dialect = Dialect::for_spec_version(base.unwrap_or(fallback.spec_version));
        if let Some(Value::Object(vocabularies)) = meta.extensions.get("$vocabulary") {
            let mut active = super::dialect::VocabularySet::empty();
            for (vocabulary, required) in vocabularies {
                match VocabularyKind::from_uri(vocabulary) {
                    Some(kind) => active.insert(kind),
                    None if required.as_bool() == Some(true)
                        && !self.vocabularies.iter().any(|known| known == vocabulary) =>
                    {
                        self.errors.push(RegistryError::UnsupportedVocabulary {
                            metaschema: meta_uri.to_string(),
                            vocabulary: vocabulary.clone(),
                        });
                    }
                    None => {}
                }
            }
            active.insert(VocabularyKind::Core);
            dialect.active_vocabularies = active;
            if active.contains(VocabularyKind::FormatAssertion) {
                dialect.format_mode = FormatMode::Assertion;
            }
        }
        dialect
    }

    /// The custom metaschema at `uri`: a parsed document given to the builder under that URI or
    /// root `$id` (an input or a resource), else retrieved like any document.
    fn load_metaschema(&mut self, uri: &Uri) -> Result<Arc<Schema>, RegistryError> {
        if let Some(&index) = self.parsed_by_uri.get(uri) {
            let schema: Schema = match self.parsed_documents[index].1 {
                SchemaRef::Object(object) => Schema::Object(Box::new(object.clone())),
                SchemaRef::Bool(value) => Schema::Bool(value),
            };
            return Ok(Arc::new(schema));
        }
        self.fetch(uri, None)
    }

    /// Records a custom metaschema `$schema` led to (see [`Registry::embeddable_documents`]),
    /// once per URI.
    fn record_metaschema(&mut self, uri: &Uri, schema: &Arc<Schema>) {
        if !self
            .registry
            .metaschemas
            .iter()
            .any(|(known, _, _)| known == uri)
        {
            self.registry
                .metaschemas
                .push((uri.clone(), strict_spelling(uri), Arc::clone(schema)));
        }
    }

    /// Fetches and parses the document at `uri` (embedded metaschema, given document, or
    /// retriever), once. `draft` pins the draft of a document without `$schema`.
    fn fetch(
        &mut self,
        uri: &Uri,
        draft: Option<SpecVersion>,
    ) -> Result<Arc<Schema>, RegistryError> {
        if let Some(schema) = self.fetched.get(uri) {
            return Ok(Arc::clone(schema));
        }
        if let Some(error) = self.fetch_failed.get(uri) {
            return Err(error.clone());
        }
        let fetched: Result<Arc<Schema>, RegistryError> = self.fetch_uncached(uri, draft);
        match &fetched {
            Ok(schema) => {
                self.fetched.insert(uri.clone(), Arc::clone(schema));
            }
            Err(error) => {
                self.fetch_failed.insert(uri.clone(), error.clone());
            }
        }
        fetched
    }

    /// Retrieves and parses the document at `uri`; see [`Builder::fetch`]. A given document is
    /// moved out of the builder rather than copied: [`Builder::fetch`] reads each URI once.
    fn fetch_uncached(
        &mut self,
        uri: &Uri,
        draft: Option<SpecVersion>,
    ) -> Result<Arc<Schema>, RegistryError> {
        let embedded: Option<&str> = METASCHEMAS
            .iter()
            .find(|(known, _)| *known == uri.as_str())
            .map(|(_, text)| *text);
        let value: Value = if let Some(text) = embedded {
            serde_json::from_str(text).map_err(|e| RegistryError::Parse {
                uri: uri.to_string(),
                reason: e.to_string(),
            })?
        } else if let Some(value) = self.documents.remove(uri.as_str()) {
            value
        } else {
            self.retriever
                .retrieve(uri.as_str())
                .map_err(|e| RegistryError::Retrieve {
                    uri: uri.to_string(),
                    error: e,
                })?
        };
        self.parse_loaded(uri, value, draft, embedded.is_some())
    }

    /// The builder's settings, as lenient as those the root document was parsed with: a loaded
    /// document is read as leniently as the root.
    fn lenient_settings(&self) -> JsonSchemaSettings {
        let mut settings: JsonSchemaSettings = self.settings.clone();
        if !self.registry.documents.is_empty() {
            let root: DialectSettings = self.dialect_settings(0);
            settings.lenient_refs |= root.lenient_refs;
            settings.lenient_booleans |= root.lenient_booleans;
            settings.lenient_draft3_keywords |= root.lenient_draft3_keywords;
        }
        settings
    }

    /// Parses `value`, the document at `uri`; see [`Builder::fetch`]. `standard`: it is an embedded
    /// standard metaschema.
    fn parse_loaded(
        &self,
        uri: &Uri,
        value: Value,
        draft: Option<SpecVersion>,
        standard: bool,
    ) -> Result<Arc<Schema>, RegistryError> {
        // A loaded document follows its own `$schema`; without one it takes `draft` (the
        // referencing resource's). Forcing a draft applies to the root document only.
        let mut settings: JsonSchemaSettings = self.lenient_settings();
        settings.forced_spec_version = None;
        settings.default_spec_version = draft.or(settings.default_spec_version);
        settings.unknown_schema_uri = super::settings::UnknownSchemaUri::Fallback;
        // A loaded document is JSON Schema, whatever the root was read as.
        settings.input_format = super::settings::InputFormat::JsonSchema;
        settings.openapi_schema = None;
        settings.openapi_document_uri = None;
        settings.openapi_nullable_ref = super::settings::NullableRef::Ignored;
        settings.openapi_operation_schemas = super::settings::OperationSchemas::Ignored;
        if standard {
            // A standard metaschema conforms to its own draft's metaschema.
            settings.metaschema_check = super::settings::MetaschemaCheck::Skip;
        }
        // Under a root read from OpenAPI, an OpenAPI document is read as one, in place.
        let parsed: JsonSchemaParseResult<Schema> = match &self.openapi {
            Some(source) if !standard && super::openapi::is_openapi_document(&value) => {
                super::json_schema::parse_loaded_openapi(
                    value,
                    uri,
                    &self.root_base,
                    source,
                    &settings,
                )
            }
            _ => Schema::new_from_owned_serde_value(value, &settings),
        };
        let schema: Schema = parsed.map_err(|e| RegistryError::Parse {
            uri: uri.to_string(),
            reason: e.to_string(),
        })?;
        Ok(Arc::new(schema))
    }

    /// Registers a resource. A URI declared at another location is a duplicate: in one document
    /// a [`RegistryError::DuplicateId`], in two a copy ([`Builder::check_copies`]). It still gets a
    /// resource of its own (its anchors and relative `$ref`s are its own), but the URI keeps
    /// naming the first.
    fn add_resource(
        &mut self,
        uri: Uri,
        document: usize,
        pointer: Vec<String>,
        dialect: Dialect,
    ) -> Scope {
        // Whether the URI keeps naming another resource.
        let mut duplicate: bool = false;
        let mut copies: Copies = Copies::None;
        if let Some(existing) = self.by_uri.get(&uri).copied() {
            // This document may have a copy of the URI already: the location is compared with it.
            let earlier: Scope = self
                .copy_at
                .get(&(document, uri.clone()))
                .copied()
                .unwrap_or(existing);
            let next: Scope = Scope::from_index(self.registry.resources.len());
            let resource: &mut Resource = &mut self.registry.resources[earlier.index()];
            if resource.document != document {
                resource.copies = Copies::Named;
                copies = Copies::Unnamed;
                self.copies.push((existing, next));
                self.copy_at.insert((document, uri.clone()), next);
            } else if resource.pointer != pointer {
                self.errors.push(RegistryError::DuplicateId {
                    uri: uri.to_string(),
                    first: JsonPointer::from(resource.pointer.clone()).to_string(),
                    second: JsonPointer::from(pointer.clone()).to_string(),
                });
                duplicate = true;
            } else {
                // The same location again: a document root whose `$id` is its retrieval URI. The
                // `$id` resource replaces the retrieval one under that URI, so the root's anchors
                // are found there.
                copies = resource.copies;
            }
        }
        duplicate |= copies == Copies::Unnamed;
        let scope: Scope = Scope::from_index(self.registry.resources.len());
        self.registry.resources.push(Resource {
            strict_uri: strict_spelling(&uri),
            uri: uri.clone(),
            document,
            pointer,
            dialect,
            anchors: HashMap::new(),
            dynamic_anchors: HashMap::new(),
            child_ids: HashMap::new(),
            id: None,
            refs: HashMap::new(),
            copies,
            #[cfg(feature = "codegen")]
            in_entered: false,
        });
        if !duplicate {
            // `$ref`s parked for this URI go back to `pending`.
            if !self.parked_by_uri.is_empty()
                && let Some(waiting) = self.parked_by_uri.remove(&uri)
            {
                for index in waiting {
                    if let Some(pending) = self.parked[index].take() {
                        self.pending.push_back(pending);
                    }
                }
            }
            self.by_uri.insert(uri, scope);
        }
        scope
    }

    /// Records an anchor in `scope`. The same name at another location is a duplicate
    /// ([`RegistryError::DuplicateAnchor`]); the name keeps the first location.
    fn add_anchor(&mut self, scope: Scope, name: &str, pointer: Vec<String>, dynamic: bool) {
        let resource: &mut Resource = &mut self.registry.resources[scope.index()];
        if let Some(existing) = resource.anchors.get(name)
            && *existing != pointer
        {
            self.errors.push(RegistryError::DuplicateAnchor {
                uri: resource.uri.to_string(),
                anchor: name.to_string(),
                first: JsonPointer::from(existing.clone()).to_string(),
                second: JsonPointer::from(pointer).to_string(),
            });
            return;
        }
        if dynamic {
            resource
                .dynamic_anchors
                .insert(name.to_string(), pointer.clone());
            // A `$dynamicRef` landing on this resource dynamically resolves `#name` here.
            self.pending.push_back(PendingRef {
                scope,
                ref_str: format!("#{name}"),
                origin: RefOrigin::Located(JsonPointer::from(pointer.clone()).to_string()),
            });
        }
        let resource: &mut Resource = &mut self.registry.resources[scope.index()];
        resource.anchors.insert(name.to_string(), pointer);
    }

    /// Reports each keyword discovery reads from `node` whose value is not of the type its draft
    /// gives it ([`RegistryError::InvalidKeywordValue`]), where it would otherwise be ignored:
    /// the id keyword of `parent`, the enclosing resource's dialect (`$id`, or draft 4's `id`),
    /// and `$schema`, the anchors and the references that `dialect`, the node's own, defines.
    /// All are core keywords, checked whatever the vocabularies. `location` gives the node's
    /// JSON Pointer.
    fn check_read_keywords(
        &mut self,
        node: Node<'_>,
        parent: Dialect,
        dialect: Dialect,
        location: impl Fn() -> String,
    ) {
        const READ: [&str; 7] = [
            "$schema",
            "$anchor",
            "$dynamicAnchor",
            "$recursiveAnchor",
            "$ref",
            "$dynamicRef",
            "$recursiveRef",
        ];
        if let Node::Typed(schema) = node
            && schema.extensions.is_empty()
        {
            return;
        }
        let id: (&str, Dialect) = (parent.id_keyword(), parent);
        for (name, dialect) in std::iter::once(id).chain(READ.map(|name| (name, dialect))) {
            let Some(value) = node.raw_value(name) else {
                continue;
            };
            let Some(shape) = dialect
                .keyword(name)
                .and_then(|keyword| checked_shape(keyword, dialect, true))
            else {
                continue;
            };
            if !shape.fits(value) {
                self.errors.push(RegistryError::InvalidKeywordValue {
                    location: location(),
                    keyword: name.to_string(),
                    expected: shape.expected(),
                });
            }
        }
    }

    /// The dialect of the resource `node` opens in `document`, inside a resource of `dialect`:
    /// its own `$schema`, unless the settings force a spec version.
    fn resource_dialect(&mut self, node: Node<'_>, document: usize, dialect: Dialect) -> Dialect {
        let settings: DialectSettings = self.dialect_settings(document);
        if settings.forced_spec_version.is_some() {
            return dialect;
        }
        let own: Dialect = self.dialect_for_schema_uri(node.schema_uri(), dialect);
        settings.apply_overrides(own)
    }

    /// Records `id`, as written in the enclosing resource's id keyword, as the name of the
    /// resource `scope` (the first such name wins) and as a child of `parent_scope`.
    fn name_resource(&mut self, scope: Scope, parent_scope: Scope, id: &str) {
        self.registry.resources[scope.index()]
            .id
            .get_or_insert_with(|| id.into());
        self.registry.resources[parent_scope.index()]
            .child_ids
            .insert(id.to_string(), scope);
    }

    /// Walks every schema position under `node` (at `base_pointer` in `document`, whose parent
    /// scope is `parent_scope`), registering resources and anchors and queueing `$ref`s.
    ///
    /// With `bound`, `node` is a document root and the walk also checks that its arrays and
    /// objects nest within [`SCHEMA_NESTING_LIMIT`], counted as its serialized document nests
    /// them: each node's depth rides on its stack entry, and only the values the walk does not
    /// enter (data and unknown keywords) are checked on their own. Returns `false`, and stops,
    /// at the first node past the limit; always `true` without `bound`.
    fn discover(
        &mut self,
        node: Node<'_>,
        document: usize,
        base_pointer: &[String],
        parent_scope: Scope,
        walk: Option<usize>,
        bound: bool,
    ) -> bool {
        // Path arena: each entry is (parent entry, segment); materialised only when needed.
        let mut paths: Vec<(usize, Segment<'_>)> = Vec::new();
        let mut stack: DiscoveryStack<'_> = vec![(node, None, parent_scope, 1, true)];
        let materialise = |paths: &Vec<(usize, Segment<'_>)>, at: Option<usize>| -> Vec<String> {
            materialise(base_pointer, paths, at)
        };
        let mut visit: usize = 0;
        while let Some((node, path, parent_scope, depth, schema_position)) = stack.pop() {
            visit += 1;
            let dialect: Dialect = self.registry.resources[parent_scope.index()].dialect;
            let mut scope: Scope = parent_scope;
            if let Some(id) = node.effective_id(dialect) {
                let (resource_part, fragment): (&str, Option<&str>) = match id.split_once('#') {
                    Some((resource_part, fragment)) => (resource_part, Some(fragment)),
                    None => (id, None),
                };
                let mut anchor: Option<&str> = fragment.filter(|_| reads_id_anchors(dialect));
                let base: &Uri = &self.registry.resources[parent_scope.index()].uri;
                // The whole id is a URI reference, its fragment included (`#a b` is not one), in
                // every draft, whether or not the draft reads the fragment.
                let resolved: Result<Option<Uri>, String> = if resource_part.is_empty() {
                    parse_uri_reference(id).map(|_| None)
                } else {
                    resolve_uri(base, id).map(|uri| Some(without_fragment(&uri)))
                };
                let resolved: Option<Uri> = resolved.unwrap_or_else(|reason| {
                    // The subschema stays in its parent's resource, and declares no anchor.
                    self.errors.push(RegistryError::InvalidUri {
                        value: id.to_string(),
                        reason,
                    });
                    anchor = None;
                    None
                });
                if let Some(uri) = resolved {
                    let node_dialect: Dialect = self.resource_dialect(node, document, dialect);
                    let pointer: Vec<String> = materialise(&paths, path);
                    // Drafts 4 to 7: `x.json#a` inside the resource `x.json` names a location
                    // there, as `#a` does, and changes no base URI (draft-04 core §7.2.2: the
                    // id resolves against the enclosing scope to `x.json#a`; draft-07 core §8.2,
                    // §8.2.3). It opens no second resource `x.json`.
                    let names_enclosing: bool = plain_name_anchor(anchor).is_some()
                        && node_dialect == dialect
                        && self.is_enclosing_resource(parent_scope, &uri, document, &pointer);
                    if !names_enclosing {
                        if anchor.is_none() {
                            anchor = own_draft_anchor(node, id, resource_part, node_dialect)
                                .unwrap_or_else(|error| {
                                    self.errors.push(error);
                                    None
                                });
                        }
                        scope = match self.existing_at(&uri, document, &pointer) {
                            Some(existing) => existing,
                            None => self.add_resource(uri, document, pointer, node_dialect),
                        };
                        self.name_resource(scope, parent_scope, id);
                    }
                }
                if let Some(name) = plain_name_anchor(anchor) {
                    let pointer: Vec<String> = materialise(&paths, path);
                    self.add_anchor(scope, &name, pointer, false);
                }
            }
            if let Some(walk) = walk
                && scope != parent_scope
            {
                self.walks[walk].scope_changes.push((visit, scope));
            }
            let parent: Dialect = dialect;
            let dialect: Dialect = self.registry.resources[scope.index()].dialect;
            // A document's schema positions only: a schema object under a keyword the dialect
            // does not define, or whose vocabulary is not in force, is data.
            if walk.is_some() && schema_position {
                self.check_read_keywords(node, parent, dialect, || {
                    encoded_pointer(base_pointer, &paths, path)
                });
            }
            if dialect.keyword("$anchor").is_some()
                && let Some(name) = node.get_str("$anchor")
            {
                let pointer: Vec<String> = materialise(&paths, path);
                self.add_anchor(scope, name, pointer, false);
            }
            if dialect.keyword("$dynamicAnchor").is_some()
                && let Some(name) = node.get_str("$dynamicAnchor")
            {
                let pointer: Vec<String> = materialise(&paths, path);
                self.add_anchor(scope, name, pointer, true);
            }
            for ref_str in references(node, dialect) {
                let origin: RefOrigin = match walk {
                    Some(walk) => RefOrigin::Walk { walk, visit },
                    None => RefOrigin::Located(encoded_pointer(base_pointer, &paths, path)),
                };
                self.pending.push_back(PendingRef {
                    scope,
                    ref_str: ref_str.to_string(),
                    origin,
                });
            }
            let depth: Option<usize> = bound.then_some(depth);
            let children: ChildrenOf = ChildrenOf::new(path, scope, dialect, schema_position);
            if !push_children(&mut stack, &mut paths, node, children, depth) {
                return false;
            }
        }
        true
    }

    /// Fills in the location of each failed `$ref` in `unlocated` (error index, walk, visit) by
    /// replaying its walk.
    fn locate_failed_refs(&mut self, unlocated: &[(usize, usize, usize)]) {
        let mut by_walk: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &(_, walk, visit) in unlocated {
            by_walk.entry(walk).or_default().push(visit);
        }
        let mut found: HashMap<(usize, usize), String> = HashMap::new();
        for (walk, visits) in by_walk {
            for (visit, location) in self.replay(walk, &visits) {
                found.insert((walk, visit), location);
            }
        }
        for &(index, walk, visit) in unlocated {
            if let Some(location) = found.remove(&(walk, visit))
                && let Some(at) = self.errors[index].ref_location_mut()
            {
                *at = location;
            }
        }
    }

    /// The encoded JSON Pointer of each node of `walk` whose visit number is in `visits`.
    fn replay(&self, walk: usize, visits: &[usize]) -> Vec<(usize, String)> {
        let mut out: Vec<(usize, String)> = Vec::new();
        self.replay_nodes(walk, |visit, _, _, location| {
            if visits.contains(&visit) {
                out.push((visit, location()));
            }
        });
        out
    }

    /// Walks a document again exactly as [`Builder::discover`] did (same children, same order,
    /// the scopes it recorded), and calls `on_node` with each node: its visit number, the scope it
    /// is in, the node, and what gives its encoded JSON Pointer.
    fn replay_nodes(
        &self,
        walk: usize,
        mut on_node: impl FnMut(usize, Scope, Node<'_>, &dyn Fn() -> String),
    ) {
        let Walk {
            document,
            scope_changes,
        } = &self.walks[walk];
        let document: &Document<'a> = &self.registry.documents[*document];
        let root: DocumentRoot<'a> = document.root.clone();
        let Some(node) = root.schema_ref().as_object().map(Node::Typed) else {
            return;
        };
        let mut changes = scope_changes.iter().peekable();
        let mut paths: Vec<(usize, Segment<'_>)> = Vec::new();
        let mut stack: DiscoveryStack<'_> = vec![(node, None, document.scope, 1, true)];
        let mut visit: usize = 0;
        while let Some((node, path, parent_scope, _, schema_position)) = stack.pop() {
            visit += 1;
            let scope: Scope = match changes.next_if(|(at, _)| *at == visit) {
                Some((_, scope)) => *scope,
                None => parent_scope,
            };
            on_node(visit, scope, node, &|| encoded_pointer(&[], &paths, path));
            let dialect: Dialect = self.registry.resources[scope.index()].dialect;
            let children: ChildrenOf = ChildrenOf::new(path, scope, dialect, schema_position);
            push_children(&mut stack, &mut paths, node, children, None);
        }
    }

    /// Whether `uri` is the URI of `scope`, the resource enclosing the schema at `pointer` in
    /// `document`, and that schema is not `scope`'s own root.
    fn is_enclosing_resource(
        &self,
        scope: Scope,
        uri: &Uri,
        document: usize,
        pointer: &[String],
    ) -> bool {
        let resource: &Resource = &self.registry.resources[scope.index()];
        resource.uri == *uri && (resource.document != document || resource.pointer != pointer)
    }

    /// The resource already registered for `uri` at exactly this location (a second discovery
    /// of the same schema), if any.
    fn existing_at(&self, uri: &Uri, document: usize, pointer: &[String]) -> Option<Scope> {
        let copy: Option<&Scope> = if self.copy_at.is_empty() {
            None
        } else {
            self.copy_at.get(&(document, uri.clone()))
        };
        copy.or_else(|| self.by_uri.get(uri))
            .copied()
            .filter(|scope| {
                let resource: &Resource = &self.registry.resources[scope.index()];
                resource.document == document && resource.pointer == pointer && !pointer.is_empty()
            })
    }

    /// The dialect settings `document`'s root was parsed with: a forced draft covers every
    /// resource of the document, and the per-flag overrides apply to each resource's own draft.
    fn dialect_settings(&self, document: usize) -> DialectSettings {
        self.registry.documents[document].dialect_settings()
    }

    /// Resolves one queued `$ref` (once per resource and `$ref` string). When no resource has
    /// its URI, or the resource does not have its anchor, `step` says what happens: see [`RefStep`].
    fn resolve_pending(&mut self, pending: PendingRef, step: RefStep) -> Result<(), RegistryError> {
        if self.registry.resources[pending.scope.index()]
            .refs
            .contains_key(&pending.ref_str)
        {
            return Ok(());
        }
        let target_uri: Result<Uri, BadRef> =
            self.registry.target_uri(pending.scope, &pending.ref_str);
        let known: Option<Scope> = match &target_uri {
            Ok(target_uri) => {
                let resource_uri: Uri = without_fragment(target_uri);
                let own: &Resource = &self.registry.resources[pending.scope.index()];
                // A copy the URI does not name reads what it says of itself in itself.
                let known: Option<Scope> =
                    if own.copies == Copies::Unnamed && own.uri == resource_uri {
                        Some(pending.scope)
                    } else {
                        self.by_uri.get(&resource_uri).copied()
                    };
                // No resource has the URI. A pointer `$ref` resolved later may still enter
                // the unknown keyword that declares it, so wait until the documents at hand have
                // no `$ref` left before loading, and until nothing else is left before reporting
                // a failed load.
                match (known, step) {
                    (Some(_), _) | (None, RefStep::Report) => known,
                    (None, RefStep::Resolve) => {
                        self.deferred.push_back(pending);
                        return Ok(());
                    }
                    (None, RefStep::Given) if !self.names_given(&resource_uri) => {
                        self.unnamed.push_back(pending);
                        return Ok(());
                    }
                    (None, RefStep::Embedded) => {
                        match self.load_embedded(&resource_uri, own.dialect) {
                            Ok(Some(scope)) => Some(scope),
                            Ok(None) => {
                                self.remote.push_back(pending);
                                return Ok(());
                            }
                            Err(documents) => {
                                return Err(differing_copies(pending, &resource_uri, &documents));
                            }
                        }
                    }
                    (None, RefStep::Given | RefStep::Retrieve) => {
                        let referrer: Dialect = own.dialect;
                        if let Ok(scope) = self.load(&resource_uri, referrer) {
                            Some(scope)
                        } else {
                            self.park(resource_uri, pending);
                            return Ok(());
                        }
                    }
                }
            }
            Err(_) => None,
        };
        // A pointer `$ref` resolved later may enter the unknown keyword that declares the anchor.
        if !matches!(step, RefStep::Report)
            && let (Some(scope), Ok(target_uri)) = (known, &target_uri)
            && self.misses_anchor(scope, target_uri)
        {
            self.parked.push(Some(pending));
            return Ok(());
        }
        let scope: Scope = pending.scope;
        self.resolve_target(pending, known, target_uri)
            .map_err(|error| self.with_spelling_hint(scope, error))
    }

    /// `error`, a `$ref` in `scope` failing, with the standard spelling of the `$ref` suggested
    /// when it is in a non-standard form some other tools resolve (see
    /// [`RegistryError::NonStandardRef`]).
    fn with_spelling_hint(&mut self, scope: Scope, error: RegistryError) -> RegistryError {
        let suggestion: Option<String> = match &error {
            RegistryError::UnresolvableRef { ref_str, .. }
            | RegistryError::RefTargetNotSchema { ref_str, .. } => {
                self.standard_spelling(scope, ref_str)
            }
            _ => None,
        };
        match suggestion {
            Some(suggestion) => RegistryError::NonStandardRef {
                error: Box::new(error),
                suggestion,
            },
            None => error,
        }
    }

    /// The standard spelling (RFC 3986, RFC 6901) of `ref_str`, a `$ref` in `scope` that does not
    /// resolve, when it is in a non-standard form some other tools resolve: `/` unescaped inside a
    /// key (`#/$defs/a/b` for the key `a/b`), a fragment without its leading `/`
    /// (`#definitions/a`), `#/` for the document root (`a.json#/`), a `/` before the `#`
    /// (`a.json/#/x`), an empty token in a pointer (`#/definitions//a`). In a document of drafts 0
    /// to 2, whose fragments are property names joined by `.` or `/`, it is that spelling of a
    /// fragment written for another draft (`#/definitions/a`).
    ///
    /// `None` when it is in none of them, or when the document it would name has no schema there.
    /// How a fragment is spelled is for the draft of its document to say, so of one that is not
    /// loaded only a `/` before the `#` is corrected, and the fragment kept as written. The cost
    /// is a walk of the pointer, never of the document.
    fn standard_spelling(&mut self, scope: Scope, ref_str: &str) -> Option<String> {
        let encoded: Option<String> = encoded_spelling(ref_str);
        let (before, fragment) = encoded.as_deref().unwrap_or(ref_str).split_once('#')?;
        let base: &Uri = &self.registry.resources[scope.index()].uri;
        let loaded = |before: &str| -> Option<Scope> {
            let uri: Uri = resolve_uri(base, &format!("{before}#")).ok()?;
            self.by_uri.get(&without_fragment(&uri)).copied()
        };
        let (document, target): (&str, Option<Scope>) =
            match (loaded(before), without_slash_after_file(before)) {
                (None, Some(file)) => (file, loaded(file)),
                (target, _) => (before, target),
            };
        let Some(target) = target else {
            return (document != before).then(|| {
                if fragment.is_empty() {
                    document.to_string()
                } else {
                    format!("{document}#{fragment}")
                }
            });
        };
        let target_dialect: Dialect = self.registry.resources[target.index()].dialect;
        if let Some(delimiter) = target_dialect.fragment_delimiter() {
            let written: char = if fragment.contains('/') { '/' } else { '.' };
            let names: Vec<String> = delimited_segments(fragment.trim_start_matches('/'), written)?
                .iter()
                .map(|name| {
                    if written == '/' {
                        decode_token(name).ok()
                    } else {
                        Some(name.clone())
                    }
                })
                .collect::<Option<Vec<String>>>()?;
            let keys: Vec<String> = self.spelled_keys(target, &names)?;
            if keys.iter().any(String::is_empty) {
                return None;
            }
            let mut spelling: String = format!("{document}#");
            push_delimited_fragment(keys.iter().map(String::as_str), delimiter, &mut spelling);
            return (spelling != ref_str).then_some(spelling);
        }
        let pointer: Cow<'_, str> = fragment_to_pointer(fragment)?;
        if !pointer.contains('/') {
            // The whole document or an anchor: only the `/` before the `#` can be wrong.
            let exists: bool = pointer.is_empty()
                || self.registry.resources[self.registry.anchor_scope(target).index()]
                    .anchors
                    .contains_key(pointer.as_ref());
            return (exists && document != before).then(|| {
                if fragment.is_empty() {
                    document.to_string()
                } else {
                    format!("{document}#{fragment}")
                }
            });
        }
        let rooted: Option<&str> = pointer.strip_prefix('/');
        let tokens: Vec<String> = rooted
            .unwrap_or(&pointer)
            .split('/')
            .map(decode_token)
            .collect::<Result<Vec<String>, _>>()
            .ok()?;
        let named: Vec<String> = tokens
            .iter()
            .filter(|token| !token.is_empty())
            .cloned()
            .collect();
        // An empty token may be part of a key (`#/paths//pets` for the key `/pets`), so the
        // pointer is read whole before its empty tokens are dropped.
        let keys: Vec<String> = self.spelled_keys(target, &tokens).or_else(|| {
            (named.len() < tokens.len())
                .then(|| self.spelled_keys(target, &named))
                .flatten()
        })?;
        if document == before && rooted.is_some() && keys == tokens {
            return None;
        }
        let mut spelling: String = document.to_string();
        if !keys.is_empty() || document.is_empty() {
            spelling.push('#');
        }
        push_uri_fragment(keys.iter().map(String::as_str), &mut spelling);
        Some(spelling)
    }

    /// The keys from the root of the resource `target` to the schema that `tokens` (JSON Pointer
    /// tokens, unescaped) name there when a `/` may stand unescaped inside a key (see
    /// [`spelled_step`]); `None` when they name no schema.
    fn spelled_keys(&mut self, target: Scope, tokens: &[String]) -> Option<Vec<String>> {
        let resource: &Resource = &self.registry.resources[target.index()];
        let above: usize = resource.pointer.len();
        let document: &Document<'a> = &self.registry.documents[resource.document];
        let mut scope: Scope = document.scope;
        let root: DocumentRoot<'a> = document.root.clone();
        let tokens: Vec<String> = resource.pointer.iter().chain(tokens).cloned().collect();
        let mut keys: Vec<String> = Vec::with_capacity(tokens.len());
        let mut step: Step<'_> = Step::Typed(root.schema_ref());
        let mut read: usize = 0;
        while read < tokens.len() {
            #[cfg(test)]
            HINT_STEPS.with(|steps| steps.set(steps.get() + 1));
            step = self.classify(step, scope);
            scope = self.registry.enter_step(scope, step);
            let dialect: Dialect = self.registry.resources[scope.index()].dialect;
            let (next, count) = spelled_step(step, &tokens[read..], dialect, &mut keys)?;
            step = next;
            read += count;
        }
        let schema: bool = match self.classify(step, scope) {
            Step::Typed(_) => true,
            Step::RawSchema(value)
            | Step::RawData(value)
            | Step::RawInstance(value)
            | Step::RawUnknown(value) => {
                matches!(value, Value::Object(_) | Value::Bool(_))
            }
            Step::RawContainer(_) | Step::NotSchema | Step::Missing => false,
        };
        if !schema {
            return None;
        }
        // The root's own tokens each name a key, so they come first, one key each. Were they ever
        // joined into fewer, there would be no hint.
        keys.get(above..).map(<[String]>::to_vec)
    }

    /// Resolves a queued `$ref` whose resource is `known` (or is loaded now) at `target_uri`
    /// (see [`Builder::resolve_pending`]).
    fn resolve_target(
        &mut self,
        pending: PendingRef,
        known: Option<Scope>,
        target_uri: Result<Uri, BadRef>,
    ) -> Result<(), RegistryError> {
        let ref_str: &str = &pending.ref_str;
        // A walk's `$ref` gets its location only if it fails (see `Builder::replay`).
        let location: String = match pending.origin {
            RefOrigin::Located(location) => location,
            RefOrigin::Walk { .. } => String::new(),
        };
        let target_uri: Uri = target_uri.map_err(|bad| match bad {
            BadRef::Invalid(reason) => RegistryError::UnresolvableRef {
                ref_str: ref_str.to_string(),
                location: location.clone(),
                target: ref_str.to_string(),
                reason: format!("it is not a valid URI reference: {reason}"),
            },
            BadRef::NeedsEncoding { reason, encoded } => RegistryError::RefNeedsEncoding {
                ref_str: ref_str.to_string(),
                location: location.clone(),
                reason,
                encoded,
            },
        })?;
        let resource_uri: Uri = without_fragment(&target_uri);
        let unresolvable = |reason: String| RegistryError::UnresolvableRef {
            ref_str: ref_str.to_string(),
            location: location.clone(),
            target: target_uri.to_string(),
            reason,
        };
        let resource: Scope = if let Some(scope) = known {
            scope
        } else {
            // Reporting a parked `$ref`: the load fails again with the same reason, as a failed
            // fetch is not retried and a parsed document is added once.
            let referrer: Dialect = self.registry.resources[pending.scope.index()].dialect;
            self.load(&resource_uri, referrer).map_err(unresolvable)?
        };
        let fragment: String = match target_uri.fragment() {
            Some(fragment) => fragment
                .decode()
                .to_string()
                .map_err(|_| unresolvable("the decoded fragment is not UTF-8".to_string()))?
                .into_owned(),
            None => String::new(),
        };
        let resource_data: &Resource = &self.registry.resources[resource.index()];
        let document: usize = resource_data.document;
        let pointer: Vec<String> = if fragment.is_empty() {
            resource_data.pointer.clone()
        } else if let Some(delimiter) = resource_data.dialect.fragment_delimiter() {
            // From the `$ref` as written: normalizing the URI decodes the `.` of a name.
            let names: Vec<String> = ref_str
                .split_once('#')
                .and_then(|(_, fragment)| delimited_segments(fragment, delimiter))
                .unwrap_or_default();
            let mut pointer: Vec<String> = resource_data.pointer.clone();
            pointer.extend(names);
            pointer
        } else if fragment.starts_with('/') {
            let parsed: JsonPointer = JsonPointer::try_from(fragment.as_str())
                .map_err(|e| unresolvable(e.to_string()))?;
            let mut pointer: Vec<String> = resource_data.pointer.clone();
            pointer.extend(parsed.segments().map(str::to_string));
            pointer
        } else {
            self.registry.resources[self.registry.anchor_scope(resource).index()]
                .anchors
                .get(&fragment)
                .cloned()
                .ok_or_else(|| {
                    unresolvable(format!("no anchor \"{fragment}\" in \"{resource_uri}\""))
                })?
        };
        let target: Target = self.locate(document, pointer, ref_str, &location, &target_uri)?;
        self.registry.resources[pending.scope.index()]
            .refs
            .insert(pending.ref_str, target);
        Ok(())
    }

    /// Whether the fragment of `target_uri` is a plain name that `resource` declares no anchor for
    /// so far.
    fn misses_anchor(&self, resource: Scope, target_uri: &Uri) -> bool {
        // Drafts 0 to 2 have no anchors.
        if self.registry.resources[resource.index()]
            .dialect
            .before_draft3()
        {
            return false;
        }
        target_uri
            .fragment()
            .filter(|fragment| !fragment.as_str().is_empty())
            .and_then(|fragment| fragment.decode().to_string().ok())
            .is_some_and(|name| {
                !name.starts_with('/')
                    && !self.registry.resources[self.registry.anchor_scope(resource).index()]
                        .anchors
                        .contains_key(name.as_ref())
            })
    }

    /// Sets aside a deferred `$ref` whose document could not be loaded until a resource with
    /// `resource_uri` appears ([`Builder::add_resource`] sends it back to `pending`) or nothing
    /// else is left to resolve (it is reported).
    fn park(&mut self, resource_uri: Uri, pending: PendingRef) {
        self.parked_by_uri
            .entry(resource_uri)
            .or_default()
            .push(self.parked.len());
        self.parked.push(Some(pending));
    }

    /// Whether `resource_uri` names a document that needs no search of the given ones for embedded
    /// `$id`s: a given document, a standard metaschema, or, when none is given, any document.
    fn names_given(&self, resource_uri: &Uri) -> bool {
        let searchable: bool = !self.parsed_documents.is_empty()
            || !self.given_json.is_empty()
            || self
                .embedded_ids
                .as_ref()
                .is_some_and(|(ids, _)| ids.holds_several());
        !searchable
            || self.parsed_by_uri.contains_key(resource_uri)
            || self.given_json.contains_key(resource_uri.as_str())
            || METASCHEMAS
                .iter()
                .any(|(known, _)| *known == resource_uri.as_str())
    }

    /// Loads the document `resource_uri` names (a parsed document given to the builder, an
    /// embedded metaschema, or a given or retrieved one) for a `$ref` in a resource of
    /// `referrer`, and returns the resource with that URI; the error is why there is none.
    fn load(&mut self, resource_uri: &Uri, referrer: Dialect) -> Result<Scope, String> {
        let parsed: Option<usize> = self.parsed_by_uri.get(resource_uri).copied();
        match parsed {
            Some(index) if !self.parsed_added[index] => self.add_parsed(index, referrer),
            // Added already, but not under this URI: its `$id` is a duplicate.
            Some(_) => {}
            None => {
                let schema: Arc<Schema> = self
                    .fetch(resource_uri, Some(referrer.spec_version))
                    .map_err(|e| e.to_string())?;
                if let Some((_, loaded)) = self.given_json.get_mut(resource_uri.as_str()) {
                    *loaded = true;
                }
                let metaschema: bool = METASCHEMAS
                    .iter()
                    .any(|(known, _)| *known == resource_uri.as_str());
                let kind: Option<RegistryDocumentKind> =
                    (!metaschema).then_some(RegistryDocumentKind::Loaded);
                self.add_document(
                    resource_uri.clone(),
                    DocumentRoot::Owned(schema),
                    Some(referrer),
                    kind,
                );
            }
        }
        self.by_uri
            .get(resource_uri)
            .copied()
            .ok_or_else(|| "no schema resource has this URI".to_string())
    }

    /// Adds the parsed document at `index`, for a `$ref` in a resource of `referrer`, under its
    /// retrieval URI; discovery registers its root `$id`.
    fn add_parsed(&mut self, index: usize, referrer: Dialect) {
        self.parsed_added[index] = true;
        let (uri, document): (Uri, SchemaRef<'a>) = self.parsed_documents[index].clone();
        self.add_document(
            uri,
            DocumentRoot::Borrowed(document),
            Some(referrer),
            Some(RegistryDocumentKind::Parsed),
        );
    }

    /// Walks `pointer` from `document`'s root, tracking the scope, and returns the target of
    /// `ref_str` (at `location`).
    ///
    /// Inside an unknown keyword (2020-12 core §9.4.2 leaves such locations undefined) raw
    /// values are classified from their content alone ([`is_schema_content`]), the same whatever
    /// `$ref` or order reaches them: the first walk into an unknown keyword discovers every
    /// schema of its subtree ([`Builder::discover_unknown`]). The target itself is always a
    /// schema.
    fn locate(
        &mut self,
        document: usize,
        pointer: Vec<String>,
        ref_str: &str,
        location: &str,
        target_uri: &Uri,
    ) -> Result<Target, RegistryError> {
        let root: DocumentRoot<'a> = self.registry.documents[document].root.clone();
        let not_found = |reason: &str| RegistryError::UnresolvableRef {
            ref_str: ref_str.to_string(),
            location: location.to_string(),
            target: target_uri.to_string(),
            reason: reason.to_string(),
        };
        let not_schema = || RegistryError::RefTargetNotSchema {
            ref_str: ref_str.to_string(),
            location: location.to_string(),
            target: target_uri.to_string(),
        };
        let mut scope_before: Scope = self.registry.documents[document].scope;
        let mut step: Step<'_> = Step::Typed(root.schema_ref());
        // Whether the schemas around `step` are discovered: it lies inside an unknown keyword, or
        // inside a value only a `$ref` makes a schema.
        let mut discovered: bool = false;
        // Whether `step` is at a value of the wrong kind for its keyword, whose entries are schemas
        // only when a `$ref` leads into them.
        let mut wrong_kind: bool = false;
        // Whether `step` is such an entry, or in data: if it is a schema, only by a `$ref`.
        let mut by_ref: bool = false;
        let mut i: usize = 0;
        loop {
            step = self.classify(step, scope_before);
            if by_ref && let Step::RawSchema(Value::Object(entry)) = step {
                self.enter_data(document, &pointer[..i], entry, scope_before);
                discovered = true;
            }
            if i == pointer.len() {
                break;
            }
            // Enter the resource of the schema we are at before stepping into it.
            let scope: Scope = self.registry.enter_step(scope_before, step);
            let dialect: Dialect = self.registry.resources[scope.index()].dialect;
            let next_seg: Option<&str> = pointer.get(i + 1).map(String::as_str);
            let Some((next, consumed)) =
                next_step(step, &pointer[i], next_seg, dialect).filter(|(next, consumed)| {
                    !matches!(next, Step::NotSchema) || i + consumed == pointer.len()
                })
            else {
                return Err(not_found("no such location"));
            };
            if let Step::RawUnknown(value) = next
                && matches!(step, Step::Typed(_) | Step::RawSchema(_))
            {
                let at: &[String] = &pointer[..i + consumed];
                // One inside another was discovered with it.
                if self.discover_unknown(document, at, value, scope) {
                    self.registry.documents[document]
                        .entered
                        .push(Entered::Unknown(at.to_vec()));
                }
                discovered = true;
            }
            by_ref = wrong_kind || matches!(next, Step::RawData(_));
            wrong_kind = matches!(next, Step::RawContainer(value)
                if dialect
                    .keyword(&pointer[i])
                    .and_then(|keyword| keyword.subschemas)
                    .is_some_and(|position| !holds_subschemas(position, value)));
            scope_before = scope;
            step = next;
            i += consumed;
        }
        // Anything else the `$ref` makes a schema is discovered by `detach`.
        let discovered: bool = discovered && matches!(step, Step::RawSchema(_));
        if let Step::RawUnknown(value @ (Value::Object(_) | Value::Bool(_))) = step {
            step = Step::RawSchema(value);
        }
        match step {
            Step::Typed(_) => Ok(Target {
                schema: TargetSchema::Typed { document },
                pointer,
                scope: scope_before,
            }),
            Step::RawSchema(value) | Step::RawData(value) | Step::RawInstance(value)
                if matches!(value, Value::Object(_) | Value::Bool(_)) =>
            {
                let known: usize = self.registry.detached.len();
                let index: usize = self.detach(
                    document,
                    &pointer,
                    value,
                    scope_before,
                    target_uri,
                    !discovered,
                )?;
                if index == known && matches!(step, Step::RawData(_) | Step::RawInstance(_)) {
                    self.registry.documents[document]
                        .entered
                        .push(Entered::Data(pointer.clone()));
                }
                Ok(Target {
                    schema: TargetSchema::Detached(index),
                    pointer,
                    scope: scope_before,
                })
            }
            Step::Missing => Err(not_found("no such location")),
            Step::RawSchema(_)
            | Step::RawData(_)
            | Step::RawInstance(_)
            | Step::RawUnknown(_)
            | Step::RawContainer(_)
            | Step::NotSchema => Err(not_schema()),
        }
    }

    /// Discovers, once, `entry` at `pointer`, a schema (in a resource `scope`) only because a
    /// `$ref` names it or leads through it. That is before the `$ref` goes below it, so the ids it
    /// declares are the same whichever `$ref` came first.
    fn enter_data(
        &mut self,
        document: usize,
        pointer: &[String],
        entry: &Map<String, Value>,
        scope: Scope,
    ) {
        let at: Vec<String> = pointer.to_vec();
        if self.discovered_unknown.insert((document, at.clone())) {
            self.discover(Node::Raw(entry), document, &at, scope, None, false);
            self.registry.documents[document]
                .entered
                .push(Entered::Data(at));
        }
    }

    /// `step` read as a schema when its content shows it is one in the dialect of `scope`
    /// ([`shows_schema`]).
    ///
    /// Each verdict inside an unknown keyword is kept by the object's address and the dialect, so
    /// `$ref`s walking through the same large container do not rescan its keys each time. The
    /// documents are never moved or dropped while the registry is built, so an address names one
    /// object.
    fn classify<'r>(&mut self, step: Step<'r>, scope: Scope) -> Step<'r> {
        let dialect: Dialect = self.registry.resources[scope.index()].dialect;
        let schema: bool = match step {
            Step::RawUnknown(Value::Object(o)) => *self
                .schema_content
                .entry((std::ptr::from_ref(o).addr(), dialect))
                .or_insert_with(|| {
                    #[cfg(test)]
                    CLASSIFIED_KEYS.with(|keys| keys.set(keys.get() + o.len()));
                    shows_schema(step, dialect)
                }),
            _ => shows_schema(step, dialect),
        };
        match step {
            Step::RawUnknown(value) | Step::RawData(value) if schema => Step::RawSchema(value),
            _ => step,
        }
    }

    /// Classifies, once, the subtree of the unknown keyword value `value` at `pointer` (of a
    /// schema in `scope`) and discovers each schema in it.
    ///
    /// An object is a schema when [`is_schema_content`] says so; it is discovered with its
    /// subschemas, and the values of its own unknown keywords are classified the same way. Any
    /// other object, and any array, is a container whose values are classified. Data keyword
    /// values (`enum`, `const`, `examples`, `default`) are never entered. The walk uses an
    /// explicit stack and enters each value once. Returns whether this call classified it: `false`
    /// when an earlier one had.
    fn discover_unknown(
        &mut self,
        document: usize,
        pointer: &[String],
        value: &Value,
        scope: Scope,
    ) -> bool {
        if !self.discovered_unknown.insert((document, pointer.to_vec())) {
            return false;
        }
        let mut stack: ClassifyStack<'_> = vec![(value, pointer.to_vec(), scope, false)];
        while let Some((value, at, scope, known_schema)) = stack.pop() {
            let dialect: Dialect = self.registry.resources[scope.index()].dialect;
            match value {
                Value::Object(o) if known_schema || is_schema_content(o, dialect) => {
                    if !known_schema {
                        self.discover(Node::Raw(o), document, &at, scope, None, false);
                    }
                    let inner: Scope = self.registry.enter_node(scope, Node::Raw(o));
                    let dialect: Dialect = self.registry.resources[inner.index()].dialect;
                    for (key, child) in o.iter().rev() {
                        let mut child_pointer: Vec<String> = at.clone();
                        child_pointer.push(key.clone());
                        match dialect.keyword(key).map(|k| k.subschemas) {
                            None => {
                                if self
                                    .discovered_unknown
                                    .insert((document, child_pointer.clone()))
                                {
                                    stack.push((child, child_pointer, inner, false));
                                }
                            }
                            Some(None) => {}
                            Some(Some(position)) => {
                                let children: Vec<(String, &Value)> = match (position, child) {
                                    (
                                        SubschemaPosition::Single
                                        | SubschemaPosition::SingleOrArray,
                                        Value::Object(_),
                                    ) => {
                                        stack.push((child, child_pointer, inner, true));
                                        continue;
                                    }
                                    (
                                        SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                                        Value::Array(_),
                                    )
                                    | (SubschemaPosition::Map, Value::Object(_)) => {
                                        raw_entries(child)
                                    }
                                    _ => Vec::new(),
                                };
                                push_entries(&mut stack, children, &child_pointer, inner, true);
                            }
                        }
                    }
                }
                Value::Object(_) | Value::Array(_) => {
                    push_entries(&mut stack, raw_entries(value), &at, scope, false);
                }
                _ => {}
            }
        }
        true
    }

    /// Parses the raw `value` at `pointer` into a detached schema (once) and, when `discover`,
    /// discovers it.
    fn detach(
        &mut self,
        document: usize,
        pointer: &[String],
        value: &Value,
        scope: Scope,
        target_uri: &Uri,
        discover: bool,
    ) -> Result<usize, RegistryError> {
        let key: (usize, Vec<String>) = (document, pointer.to_vec());
        if let Some(index) = self.detached_at.get(&key) {
            return Ok(*index);
        }
        // Read as discovery reads it, wherever it sits (under an unknown keyword the document's
        // own parse never reached it): in its own `$schema`'s dialect when it opens a resource
        // (2020-12 core §8.1.1), else in the dialect of the resource it is in, and each resource
        // embedded in it in its own. Forcing a draft holds only where the document forced one.
        let parent: Dialect = self.registry.resources[scope.index()].dialect;
        let dialect: Dialect = match value {
            Value::Object(o)
                if opens_embedded_resource(parent, o.contains_key("$ref"), |key: &str| {
                    o.get(key).and_then(Value::as_str)
                }) =>
            {
                self.resource_dialect(Node::Raw(o), document, parent)
            }
            _ => parent,
        };
        let mut settings: JsonSchemaSettings = self.settings.clone();
        settings.disallow_unknown_fields = false;
        let recorded: DialectSettings = self.dialect_settings(document);
        settings.forced_spec_version = recorded.forced_spec_version;
        settings.lenient_refs |= recorded.lenient_refs;
        settings.lenient_booleans |= recorded.lenient_booleans;
        settings.lenient_draft3_keywords |= recorded.lenient_draft3_keywords;
        let schema: Schema = Schema::new_from_serde_value_in_dialect(value, dialect, &settings)
            .map_err(|e| RegistryError::Parse {
                uri: target_uri.to_string(),
                reason: e.to_string(),
            })?;
        #[cfg(feature = "codegen")]
        if has_draft3_object(value, dialect, &settings) {
            let mut value: Value = value.clone();
            write_type_branches(&mut value, dialect, &settings);
            let written: Written = Written {
                value,
                scope,
                dialect,
                settings,
                places: Mutex::default(),
            };
            self.registry
                .written
                .entry((document, pointer.len()))
                .or_default()
                .insert(pointer.to_vec(), written);
        }
        let index: usize = self.registry.detached.len();
        self.registry.detached.push(schema);
        self.detached_at.insert(key, index);
        // Discover it so the `$ref`s inside a value no schema position reached are resolved.
        if discover && let Value::Object(obj) = value {
            self.discover(Node::Raw(obj), document, pointer, scope, None, false);
        }
        Ok(index)
    }
}

#[cfg(test)]
thread_local! {
    /// The keys of the objects [`Builder::classify`] has classified on this thread, so a test
    /// can check its work grows linearly.
    static CLASSIFIED_KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The steps [`Builder::spelled_keys`] has walked on this thread, so a test can check that
    /// spelling hints cost a walk of the `$ref`, not of the document.
    static HINT_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The nodes [`push_children`] has checked for nesting on this thread, so a test can check
    /// that only the documents a registry uses are checked.
    static NESTING_CHECKED_NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A discovery work stack: a node, its path-arena entry, the scope of its parent, its depth
/// in arrays and objects (the document root is 1), and whether it is in a schema position (see
/// [`in_force`]).
type DiscoveryStack<'r> = Vec<(Node<'r>, Option<usize>, Scope, usize, bool)>;

/// What [`push_children`] needs to know about the node whose children it pushes.
#[derive(Clone, Copy)]
struct ChildrenOf {
    /// The node's path-arena entry (`None` = the walk's root).
    path: Option<usize>,
    /// The node's scope.
    scope: Scope,
    /// The dialect of the node's resource.
    dialect: Dialect,
    /// Whether the node is in a schema position.
    schema_position: bool,
}

impl ChildrenOf {
    const fn new(
        path: Option<usize>,
        scope: Scope,
        dialect: Dialect,
        schema_position: bool,
    ) -> Self {
        ChildrenOf {
            path,
            scope,
            dialect,
            schema_position,
        }
    }
}

/// Whether `keyword` holds schemas in `dialect`: the dialect defines it and its vocabulary is in
/// force. A schema object under any other keyword is data (the typed model walks `$defs`,
/// `properties` and the rest whatever the dialect, so their objects may be data), and so is
/// everything under it.
fn in_force(keyword: &str, dialect: Dialect) -> bool {
    dialect
        .keyword(keyword)
        .and_then(|k| checked_shape(k, dialect, true))
        .is_some()
}

/// Pushes the children of `node` (described by `of`) onto a discovery stack, so
/// they are popped in schema order. Children go straight onto the stack, and the children of one
/// keyword share that keyword's arena entry, so a node costs no allocation of its own.
///
/// `bound` is `node`'s depth when the walk checks nesting (see [`Builder::discover`]): a child
/// schema is one level deeper, or two under a keyword whose value is an object or array of
/// them. Returns whether `node` and the values the walk does not enter nest within the limit;
/// `true` without `bound`.
fn push_children<'r>(
    stack: &mut DiscoveryStack<'r>,
    paths: &mut Vec<(usize, Segment<'r>)>,
    node: Node<'r>,
    of: ChildrenOf,
    bound: Option<usize>,
) -> bool {
    let ChildrenOf {
        path,
        scope,
        dialect,
        schema_position,
    } = of;
    #[cfg(test)]
    if bound.is_some() {
        NESTING_CHECKED_NODES.with(|nodes| nodes.set(nodes.get() + 1));
    }
    let depth: usize = bound.unwrap_or(1);
    if depth > SCHEMA_NESTING_LIMIT {
        return false;
    }
    let start: usize = stack.len();
    let mut children: Children<'_, 'r> = Children {
        stack,
        paths,
        scope,
        parent: path.unwrap_or(usize::MAX),
        depth,
        bound: bound.is_some(),
        fits: true,
        dialect,
        schema_position,
    };
    match node {
        Node::Typed(schema) => {
            if bound.is_some() {
                children.fits = typed_data_fits(schema, depth);
            }
            let singles: [(&'r str, Option<&'r Schema>); 2] = [
                ("items", schema.items.as_ref()),
                (
                    "additionalProperties",
                    schema.additional_properties.as_ref(),
                ),
            ];
            for (keyword, single) in singles {
                if let Some(o) = single.and_then(Schema::as_object) {
                    children.single(keyword, Node::Typed(o));
                }
            }
            let maps: [(&'r str, Option<&'r BTreeMap<String, Schema>>); 3] = [
                ("properties", Some(&schema.properties)),
                ("$defs", schema.defs.as_ref()),
                ("definitions", schema.definitions.as_ref()),
            ];
            for (keyword, map) in maps {
                children.nested(
                    keyword,
                    map.into_iter().flatten().filter_map(|(key, s)| {
                        s.as_object().map(|o| (Segment::Key(key), Node::Typed(o)))
                    }),
                );
            }
            let lists: [(&'r str, Option<&'r Vec<Schema>>); 3] = [
                (schema.all_of_keyword(), schema.all_of.as_ref()),
                (schema.any_of_keyword(), schema.any_of.as_ref()),
                ("oneOf", schema.one_of.as_ref()),
            ];
            for (keyword, list) in lists {
                children.nested(
                    keyword,
                    list.into_iter().flatten().enumerate().filter_map(|(i, s)| {
                        s.as_object().map(|o| (Segment::Index(i), Node::Typed(o)))
                    }),
                );
            }
            children.keywords(&schema.extensions);
        }
        Node::Raw(obj) => children.keywords(obj),
    }
    let fits: bool = children.fits;
    stack[start..].reverse();
    fits
}

/// Whether the typed fields of the schema object `schema`, at `depth`, that discovery does not
/// walk nest within the limit: its data (`const`, `default`, `enum`, `examples`), and the
/// arrays and objects its keywords' values open. Its extensions are checked as they are walked
/// ([`Children::keywords`]), and its subschemas when they are visited.
fn typed_data_fits(schema: &JsonSchema, depth: usize) -> bool {
    // Every field is listed, so a new one fails to compile until it is placed here or walked.
    let JsonSchema {
        schema: _,
        id: _,
        ref_: _,
        // An array of strings, one level deeper: within the limit, as checked below.
        type_: _,
        required: _,
        // Subschemas, visited by the walk; their map or array is one level deeper.
        defs: _,
        definitions: _,
        properties: _,
        additional_properties: _,
        items: _,
        all_of: _,
        any_of: _,
        one_of: _,
        title: _,
        description: _,
        comment: _,
        enum_values,
        const_value,
        unique_items: _,
        min_items: _,
        max_items: _,
        minimum: _,
        maximum: _,
        exclusive_minimum: _,
        exclusive_maximum: _,
        multiple_of: _,
        min_length: _,
        max_length: _,
        pattern: _,
        format: _,
        default_value,
        deprecated: _,
        examples,
        // Checked as they are walked.
        extensions: _,
        forms_of: _,
        draft3_numeric_bounds: _,
        dialect_settings: _,
        openapi: _,
    } = schema;
    if depth >= SCHEMA_NESTING_LIMIT {
        // No container fits under it: the full check is as cheap and covers every field.
        return schema_fits(schema, depth);
    }
    let values = |values: &Vec<Value>| values.iter().all(|value| value_fits(value, depth + 2));
    const_value
        .as_ref()
        .is_none_or(|value| value_fits(value, depth + 1))
        && default_value
            .as_ref()
            .is_none_or(|value| value_fits(value, depth + 1))
        && enum_values.as_ref().is_none_or(values)
        && examples.as_ref().is_none_or(values)
}

/// The children [`push_children`] is pushing.
struct Children<'s, 'r> {
    stack: &'s mut DiscoveryStack<'r>,
    paths: &'s mut Vec<(usize, Segment<'r>)>,
    scope: Scope,
    /// The node's arena entry (`usize::MAX` = the walk's root).
    parent: usize,
    /// The node's depth (see [`DiscoveryStack`]).
    depth: usize,
    /// Whether the walk checks nesting.
    bound: bool,
    /// Whether every value checked so far nests within the limit.
    fits: bool,
    /// The dialect of the node's resource.
    dialect: Dialect,
    /// Whether the node is in a schema position (see [`in_force`]).
    schema_position: bool,
}

impl<'r> Children<'_, 'r> {
    /// Whether the children under `keyword` are in a schema position.
    fn schema_position(&self, keyword: &str) -> bool {
        self.schema_position && in_force(keyword, self.dialect)
    }

    fn entry(&mut self, parent: usize, segment: Segment<'r>) -> usize {
        self.paths.push((parent, segment));
        self.paths.len() - 1
    }

    /// The subschema that is the value of `keyword`.
    fn single(&mut self, keyword: &'r str, child: Node<'r>) {
        let at: usize = self.entry(self.parent, Segment::Key(keyword));
        let schema_position: bool = self.schema_position(keyword);
        self.stack
            .push((child, Some(at), self.scope, self.depth + 1, schema_position));
    }

    /// The subschemas in the value of `keyword`, each with its segment under it. The keyword's
    /// entry is pushed once, and only when it has a child.
    fn nested(&mut self, keyword: &'r str, items: impl Iterator<Item = (Segment<'r>, Node<'r>)>) {
        let mut keyword_at: Option<usize> = None;
        let schema_position: bool = self.schema_position(keyword);
        for (segment, child) in items {
            let parent: usize = match keyword_at {
                Some(at) => at,
                None => *keyword_at.insert(self.entry(self.parent, Segment::Key(keyword))),
            };
            let at: usize = self.entry(parent, segment);
            self.stack
                .push((child, Some(at), self.scope, self.depth + 2, schema_position));
        }
    }

    /// The subschemas in raw `keywords`: only the keywords whose value holds subschemas in
    /// the node's dialect. When the walk checks nesting, any other value is checked here.
    fn keywords(&mut self, keywords: impl IntoIterator<Item = (&'r String, &'r Value)>) {
        let dialect: Dialect = self.dialect;
        for (key, value) in keywords {
            match dialect.keyword(key).and_then(|k| k.subschemas) {
                Some(position) => self.raw(key, value, position),
                None if self.bound && self.fits => {
                    self.fits = value_fits(value, self.depth + 1);
                }
                None => {}
            }
        }
    }

    /// The subschemas of `value`, the value of a keyword at `position`. When the walk checks
    /// nesting, the parts of `value` that are not subschemas are checked here.
    fn raw(&mut self, keyword: &'r str, value: &'r Value, position: SubschemaPosition) {
        let check: bool = self.bound && self.fits;
        let inner: usize = self.depth + 2;
        match (position, value) {
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, Value::Object(o)) => {
                self.single(keyword, Node::Raw(o));
            }
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                if check {
                    self.fits = inner - 1 <= SCHEMA_NESTING_LIMIT
                        && items
                            .iter()
                            .all(|item| item.is_object() || value_fits(item, inner));
                }
                self.nested(
                    keyword,
                    items.iter().enumerate().filter_map(|(i, item)| {
                        item.as_object().map(|o| (Segment::Index(i), Node::Raw(o)))
                    }),
                );
            }
            (SubschemaPosition::Map, Value::Object(map)) => {
                if check {
                    self.fits = inner - 1 <= SCHEMA_NESTING_LIMIT
                        && map
                            .values()
                            .all(|item| item.is_object() || value_fits(item, inner));
                }
                self.nested(
                    keyword,
                    map.iter().filter_map(|(key, item)| {
                        item.as_object().map(|o| (Segment::Key(key), Node::Raw(o)))
                    }),
                );
            }
            _ => {
                if check {
                    self.fits = value_fits(value, self.depth + 1);
                }
            }
        }
    }
}

/// The JSON Pointer segments of path-arena entry `at` (`None` = `base` itself) under `base`.
fn materialise(base: &[String], paths: &[(usize, Segment<'_>)], at: Option<usize>) -> Vec<String> {
    let mut rev: Vec<String> = Vec::new();
    let mut cursor: Option<usize> = at;
    while let Some(i) = cursor {
        let (parent, segment) = paths[i];
        rev.push(match segment {
            Segment::Key(k) => k.to_string(),
            Segment::Index(i) => i.to_string(),
        });
        cursor = (parent != usize::MAX).then_some(parent);
    }
    let mut out: Vec<String> = base.to_vec();
    out.extend(rev.into_iter().rev());
    out
}

/// The encoded JSON Pointer of path-arena entry `at` (`None` = `base` itself) under `base`, built
/// in one allocation because discovery computes it for every `$ref`. The arena links each entry
/// to its parent, so segments come leaf first: each is written with its bytes reversed (escapes
/// included: `~0` as `0~`), then the whole buffer is reversed, which restores every segment's
/// bytes (UTF-8 sequences too) in root-first order.
fn encoded_pointer(base: &[String], paths: &[(usize, Segment<'_>)], at: Option<usize>) -> String {
    fn push_reversed(out: &mut Vec<u8>, segment: &str) {
        for c in segment.chars().rev() {
            match c {
                '~' => out.extend_from_slice(b"0~"),
                '/' => out.extend_from_slice(b"1~"),
                c => {
                    let mut buf: [u8; 4] = [0; 4];
                    out.extend(c.encode_utf8(&mut buf).bytes().rev());
                }
            }
        }
        out.push(b'/');
    }
    let mut out: Vec<u8> = Vec::new();
    let mut cursor: Option<usize> = at;
    while let Some(i) = cursor {
        let (parent, segment) = paths[i];
        match segment {
            Segment::Key(key) => push_reversed(&mut out, key),
            Segment::Index(mut index) => {
                // Digits least significant first, which is the reversed order.
                loop {
                    out.push(b'0' + u8::try_from(index % 10).unwrap_or_default());
                    index /= 10;
                    if index == 0 {
                        break;
                    }
                }
                out.push(b'/');
            }
        }
        cursor = (parent != usize::MAX).then_some(parent);
    }
    for segment in base.iter().rev() {
        push_reversed(&mut out, segment);
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// One step of a JSON Pointer into a typed schema: the value `seg` (and, for maps and arrays,
/// `next`) selects, and how many segments it consumed.
fn typed_step<'r>(
    s: &'r JsonSchema,
    seg: &str,
    next: Option<&str>,
    dialect: Dialect,
) -> (Step<'r>, usize) {
    let in_map = |map: Option<&'r BTreeMap<String, Schema>>| match (map, next) {
        (Some(map), Some(key)) => map
            .get(key)
            .map_or((Step::Missing, 2), |s| (Step::Typed(s.as_schema_ref()), 2)),
        _ => (Step::NotSchema, 1),
    };
    let in_list = |list: Option<&'r Vec<Schema>>| match (list, next.and_then(|n| n.parse().ok())) {
        (Some(list), Some(index)) => list
            .get::<usize>(index)
            .map_or((Step::Missing, 2), |s| (Step::Typed(s.as_schema_ref()), 2)),
        _ => (Step::NotSchema, 1),
    };
    // The model reads `const` and `examples` in every draft; a draft that does not define them
    // (draft 4) has them as unknown keywords.
    let value_step = |value: &'r Value| {
        if dialect.keyword(seg).is_some() {
            Step::RawInstance(value)
        } else {
            Step::RawUnknown(value)
        }
    };
    let in_values =
        |values: Option<&'r Vec<Value>>| match (values, next.and_then(|n| n.parse().ok())) {
            (Some(values), Some(index)) => values
                .get::<usize>(index)
                .map_or((Step::Missing, 2), |v| (value_step(v), 2)),
            _ => (Step::NotSchema, 1),
        };
    let single = |schema: Option<&'r Schema>| {
        schema.map_or((Step::Missing, 1), |s| (Step::Typed(s.as_schema_ref()), 1))
    };
    match seg {
        "properties" => in_map(Some(&s.properties)),
        "$defs" => in_map(s.defs.as_ref()),
        "definitions" => in_map(s.definitions.as_ref()),
        // Strict draft 3 has its own forms in those fields, and the draft 4 keywords, which it
        // does not know, in `extensions`.
        "extends" if s.forms_of.is_some() && s.all_of.is_some() => in_list(s.all_of.as_ref()),
        "type" if s.forms_of.is_some() && s.any_of.is_some() => in_list(s.any_of.as_ref()),
        "allOf" if !dialect.strict_draft3() => in_list(s.all_of.as_ref()),
        "anyOf" if !dialect.strict_draft3() => in_list(s.any_of.as_ref()),
        "oneOf" if !dialect.strict_draft3() => in_list(s.one_of.as_ref()),
        // The tuple form of `items` is kept raw in `extensions`.
        "items" => match (s.items.as_ref(), s.extensions.get("items")) {
            (None, Some(array)) => (Step::RawContainer(array), 1),
            (items, _) => single(items),
        },
        "additionalProperties" => single(s.additional_properties.as_ref()),
        "enum" => in_values(s.enum_values.as_ref()),
        "examples" => in_values(s.examples.as_ref()),
        "const" => s
            .const_value
            .as_ref()
            .map_or((Step::NotSchema, 1), |v| (value_step(v), 1)),
        "default" => s
            .default_value
            .as_ref()
            .map_or((Step::NotSchema, 1), |v| (value_step(v), 1)),
        _ => match s.extensions.get(seg) {
            Some(v) => (raw_keyword_step(v, seg, dialect), 1),
            None => (Step::NotSchema, 1),
        },
    }
}

/// The step from `step` through `seg` (`next` is the segment after it) in `dialect`, with the
/// number of segments it consumed, or `None` when there is no such location.
fn next_step<'r>(
    step: Step<'r>,
    seg: &str,
    next: Option<&str>,
    dialect: Dialect,
) -> Option<(Step<'r>, usize)> {
    Some(match step {
        Step::Typed(SchemaRef::Object(s)) => typed_step(s, seg, next, dialect),
        Step::RawSchema(Value::Object(o)) => (raw_keyword_step(o.get(seg)?, seg, dialect), 1),
        Step::Typed(SchemaRef::Bool(_)) | Step::RawSchema(_) | Step::NotSchema | Step::Missing => {
            return None;
        }
        Step::RawContainer(value) => (Step::RawSchema(raw_get(value, seg)?), 1),
        Step::RawData(value) => {
            let inner: &Value = raw_get(value, seg)?;
            let step: Step<'_> = if INSTANCE_KEYWORDS.contains(&seg) {
                Step::RawInstance(inner)
            } else {
                Step::RawData(inner)
            };
            (step, 1)
        }
        Step::RawInstance(value) => (Step::RawInstance(raw_get(value, seg)?), 1),
        Step::RawUnknown(value) => (Step::RawUnknown(raw_get(value, seg)?), 1),
    })
}

/// The step to `value`, the raw value of `keyword` in a schema of `dialect`: by where the
/// keyword's value holds subschemas, data for a keyword that holds none, unknown for one the
/// dialect does not define.
fn raw_keyword_step<'r>(value: &'r Value, keyword: &str, dialect: Dialect) -> Step<'r> {
    match dialect.keyword(keyword).map(|k| k.subschemas) {
        Some(Some(SubschemaPosition::Single)) => Step::RawSchema(value),
        Some(Some(SubschemaPosition::SingleOrArray)) if !value.is_array() => Step::RawSchema(value),
        Some(Some(_)) => Step::RawContainer(value),
        Some(None) if INSTANCE_KEYWORDS.contains(&keyword) => Step::RawInstance(value),
        Some(None) => Step::RawData(value),
        None => Step::RawUnknown(value),
    }
}

/// Whether a `$ref` that names or leads through the raw object at `step`, outside the schema
/// positions, reads it as a schema of `dialect` by its content: inside an unknown keyword an object
/// with a keyword ([`is_schema_content`]), in data one whose id opens a resource or declares an
/// anchor. Without this, a `$ref` below the id would have another base than one that names the
/// object. An id in an instance ([`INSTANCE_KEYWORDS`]) is only a value: there a `$ref` makes a
/// schema of what it names alone.
fn shows_schema(step: Step<'_>, dialect: Dialect) -> bool {
    match step {
        Step::RawUnknown(Value::Object(o)) => is_schema_content(o, dialect),
        Step::RawData(Value::Object(o)) => has_id_in_effect(o, dialect),
        _ => false,
    }
}

/// Whether `object`, read as a schema of `dialect`, has an id that takes effect: none when a
/// draft-4–7 `$ref` sibling makes it ignored.
pub(crate) fn has_id_in_effect(object: &Map<String, Value>, dialect: Dialect) -> bool {
    Node::Raw(object).effective_id(dialect).is_some()
}

/// Whether `pointer` (a JSON Pointer) names, in the raw schema `root` of `dialect`, a container of
/// schemas (the value of `properties`), which is no schema. In data only a schema with an id
/// ([`shows_schema`]) has one: a `$ref` makes any other object there a schema.
pub(crate) fn names_schema_container(root: &Value, pointer: &str, dialect: Dialect) -> bool {
    let mut step: Step<'_> = Step::RawSchema(root);
    for segment in pointer.split('/').skip(1) {
        if let Step::RawUnknown(value) | Step::RawData(value) = step
            && shows_schema(step, dialect)
        {
            step = Step::RawSchema(value);
        }
        let next: Option<(Step<'_>, usize)> = decode_token(segment)
            .ok()
            .and_then(|segment: String| next_step(step, &segment, None, dialect));
        let Some((next, _)) = next else {
            return false;
        };
        step = next;
    }
    matches!(step, Step::RawContainer(_))
}

/// Whether `value` is of the kind that holds subschemas at `position`: an array where one schema
/// goes, or one schema where a list goes, holds none.
fn holds_subschemas(position: SubschemaPosition, value: &Value) -> bool {
    match position {
        SubschemaPosition::Single => !value.is_array(),
        SubschemaPosition::SingleOrArray => true,
        SubschemaPosition::Array => value.is_array(),
        SubschemaPosition::Map => value.is_object(),
    }
}

/// Values left to classify inside an unknown keyword: (value, pointer, scope, whether the value
/// is at a schema position of a schema already discovered).
type ClassifyStack<'v> = Vec<(&'v Value, Vec<String>, Scope, bool)>;

/// Pushes `children` of the value at `at` onto `stack`, reversed so they pop (and are
/// discovered) in document order.
fn push_entries<'v>(
    stack: &mut ClassifyStack<'v>,
    children: Vec<(String, &'v Value)>,
    at: &[String],
    scope: Scope,
    schema: bool,
) {
    for (key, child) in children.into_iter().rev() {
        let mut child_pointer: Vec<String> = at.to_vec();
        child_pointer.push(key);
        stack.push((child, child_pointer, scope, schema));
    }
}

/// Whether the raw object `o` inside an unknown keyword is a schema of `dialect`, from its
/// content alone: it has at least one keyword the dialect defines. The dialect's identifier
/// (`$id`, or `id` in draft 4), `$anchor` and `$dynamicAnchor` are among them where it has them.
pub(crate) fn is_schema_content(o: &Map<String, Value>, dialect: Dialect) -> bool {
    o.keys().any(|key| dialect.keyword(key).is_some())
}

/// The entries of an object (by key) or the items of an array (by index); none otherwise.
fn raw_entries(value: &Value) -> Vec<(String, &Value)> {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, entry)| (key.clone(), entry))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item))
            .collect(),
        _ => Vec::new(),
    }
}

/// [`raw_entries`], to rewrite.
fn raw_entries_mut(value: &mut Value) -> impl Iterator<Item = (Segment<'_>, &mut Value)> {
    let (map, items) = match value {
        Value::Object(map) => (Some(map), None),
        Value::Array(items) => (None, Some(items)),
        _ => (None, None),
    };
    map.into_iter()
        .flatten()
        .map(|(key, entry)| (Segment::Key(key), entry))
        .chain(
            items
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, item)| (Segment::Index(index), item)),
        )
}

/// `value[seg]` for an object key or an array index.
fn raw_get<'r>(value: &'r Value, seg: &str) -> Option<&'r Value> {
    match value {
        Value::Object(o) => o.get(seg),
        Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    }
}

impl<'a> Registry<'a> {
    /// Builds the registry for `root` with the defaults: base URI [`DEFAULT_BASE_URI`], no
    /// documents but the embedded standard metaschemas, no retrieval.
    ///
    /// # Errors
    ///
    /// See [`RegistryBuilder::build`].
    pub fn new(root: impl Into<SchemaRef<'a>>) -> Result<Registry<'a>, RegistryErrors> {
        RegistryBuilder::default().build(root)
    }

    /// A builder for a registry with documents, a retriever, a base URI or settings.
    #[must_use]
    pub fn builder<'b>() -> RegistryBuilder<'b> {
        RegistryBuilder::default()
    }

    /// The root schema.
    #[must_use]
    pub fn root(&self) -> SchemaRef<'_> {
        self.documents[0].root.schema_ref()
    }

    /// The root schema when the registry holds its own: the one it was given had to be read (see
    /// [`Builder::add_document`]), or it was built with [`RegistryBuilder::build_owned`].
    #[cfg(feature = "codegen")]
    pub(crate) fn owned_root(&self) -> Option<&Schema> {
        match &self.documents[0].root {
            DocumentRoot::Borrowed(_) => None,
            DocumentRoot::Owned(schema) => Some(schema),
        }
    }

    /// The scope to evaluate the root schema in (pass it to [`Registry::enter`] with the root).
    #[must_use]
    pub fn root_scope(&self) -> Scope {
        self.documents[0].scope
    }

    /// The scope inside `schema`, which sits in `scope`: the resource `schema` declares with its
    /// `$id`, if it declares one, otherwise `scope`.
    #[must_use]
    pub fn enter(&self, scope: Scope, schema: &JsonSchema) -> Scope {
        self.enter_node(scope, Node::Typed(schema))
    }

    /// [`Registry::enter`] for a schema object the typed model keeps raw (under `not`, `if`,
    /// ...).
    pub(crate) fn enter_raw(&self, scope: Scope, schema: &Map<String, Value>) -> Scope {
        self.enter_node(scope, Node::Raw(schema))
    }

    /// The resource whose anchors a plain-name fragment of `scope`'s URI names. The retrieval
    /// URI of a document whose root `$id` names it otherwise is a second URI of the document's
    /// root resource (2020-12 core §9.1.2: a schema may have several URIs; RFC 3986 §3.5: the
    /// fragment is read in the retrieved document), so its anchors are the root resource's, the
    /// resource the root enters, just as its JSON Pointer fragments walk into it. A resource
    /// nested under its own `$id` keeps its anchors to itself.
    fn anchor_scope(&self, scope: Scope) -> Scope {
        let document: &Document<'a> = &self.documents[self.resources[scope.index()].document];
        match document.root.schema_ref() {
            SchemaRef::Object(root) if document.scope == scope => {
                self.enter_node(scope, Node::Typed(root))
            }
            _ => scope,
        }
    }

    /// The scope of the schema `step` is at, entered from `scope`; `scope` itself when `step`
    /// is at no schema object.
    fn enter_step(&self, scope: Scope, step: Step<'_>) -> Scope {
        match step {
            Step::Typed(SchemaRef::Object(s)) => self.enter_node(scope, Node::Typed(s)),
            Step::RawSchema(Value::Object(o)) => self.enter_node(scope, Node::Raw(o)),
            _ => scope,
        }
    }

    fn enter_node(&self, scope: Scope, node: Node<'_>) -> Scope {
        let resource: &Resource = &self.resources[scope.index()];
        match node.effective_id(resource.dialect) {
            Some(id) => resource.child_ids.get(id).copied().unwrap_or(scope),
            None => scope,
        }
    }

    /// The identifier as written that names the resource `scope` is in, when the schema at
    /// `pointer` (JSON Pointer within its document) is that resource's root: read in the
    /// enclosing resource's id keyword, as the resource was opened (2020-12 core §9.3), so a
    /// draft-4 resource inside a 2020-12 one is named by its `$id`, and a 2020-12 resource
    /// inside a draft-4 one by its `id`.
    #[cfg(feature = "codegen")]
    pub(crate) fn resource_id(&self, scope: Scope, pointer: &str) -> Option<&str> {
        let resource: &Resource = &self.resources[scope.index()];
        let id: &str = resource.id.as_deref()?;
        (JsonPointer::from_segments(resource.pointer.iter().map(String::as_str)).as_str()
            == pointer)
            .then_some(id)
    }

    /// Whether the `$ref`s of the document the resource `scope` is in are read leniently
    /// ([`JsonSchemaSettings::lenient_refs`]), as [`resolve_ref`] takes it.
    fn lenient_refs(&self, scope: Scope) -> bool {
        self.documents[self.resources[scope.index()].document].lenient_refs
    }

    /// The URI that `reference`, a reference of a schema in `scope`, names.
    fn target_uri(&self, scope: Scope, reference: &str) -> Result<Uri, BadRef> {
        let base: &Uri = &self.resources[scope.index()].uri;
        let lenient: bool = self.lenient_refs(scope);
        let written: Uri = resolve_ref(base, reference, lenient)?;
        match self.converted_reference(scope, reference, &written) {
            Some(converted) => resolve_ref(base, &converted, lenient),
            None => Ok(written),
        }
    }

    /// `reference`, a reference of a schema in `scope` that resolves to `resolved`, when it goes
    /// from an `OpenAPI` document a `$ref` loaded back into the root as written: the reference to
    /// where the converted root holds the schema ([`OpenApiSource::convert_reference`]). Asked
    /// only of what the registry reads as a schema, so data spelled like a reference stays as it is.
    fn converted_reference(&self, scope: Scope, reference: &str, resolved: &Uri) -> Option<String> {
        if !self.documents[self.resources[scope.index()].document].loaded_openapi {
            return None;
        }
        let root: &Document<'a> = &self.documents[0];
        root.root
            .schema_ref()
            .as_object()?
            .openapi
            .as_ref()?
            .convert_reference(&self.resources[root.scope.index()].uri, reference, resolved)
    }

    /// The dialect of the resource `scope` is in.
    #[must_use]
    pub fn dialect(&self, scope: Scope) -> Dialect {
        self.resources[scope.index()].dialect
    }

    /// The dialect settings the document `scope` is in was parsed with.
    pub(crate) fn dialect_settings(&self, scope: Scope) -> DialectSettings {
        self.documents[self.resources[scope.index()].document].dialect_settings()
    }

    /// The base URI of the resource `scope` is in, normalised and written as a strict URI (RFC
    /// 3987 §3.1: `https://example.com/%C3%BC.json` for the `$id` `https://example.com/ü.json`).
    #[must_use]
    pub fn base_uri(&self, scope: Scope) -> &str {
        self.resources[scope.index()].strict_uri()
    }

    /// Where the resource `scope` is in starts in the root document, as a JSON Pointer; `None` when
    /// it is in another document.
    pub(crate) fn root_resource_pointer(&self, scope: Scope) -> Option<String> {
        let resource: &Resource = &self.resources[scope.index()];
        (resource.document == 0).then(|| {
            JsonPointer::from_segments(resource.pointer.iter().map(String::as_str))
                .as_str()
                .to_string()
        })
    }

    /// The canonical URI of the schema at `pointer` (JSON Pointer segments from its document's
    /// root) in the resource `scope` (after [`Registry::enter`] on that schema): the resource's
    /// URI with the pointer from the resource's root as its fragment
    /// (`https://example.com/polygon#/$defs/point`), a strict URI (non-ASCII characters
    /// percent-encoded in the base and the fragment). It is a JSON Pointer in every draft, also
    /// where a `$ref` joins names with another delimiter (drafts 0 to 2): an error's location
    /// continues it with the path to the keyword. `None` when the resource's URI is the
    /// placeholder [`DEFAULT_BASE_URI`] (the schema declares no absolute URI) or the schema does
    /// not sit under the resource's root.
    ///
    /// In a document parsed from `OpenAPI` ([`JsonSchema::openapi`]), the pointer is the one into
    /// the `OpenAPI` document as written (`#/components/schemas/Pet`, not `#/definitions/Pet`)
    /// when the resource is the document's root; a resource a nested `$id` declares keeps its
    /// own pointers.
    pub(crate) fn canonical_uri(&self, scope: Scope, pointer: &[String]) -> Option<String> {
        let resource: &Resource = &self.resources[scope.index()];
        if resource.uri.as_str().starts_with("json-schema:") {
            return None;
        }
        let openapi: Option<&OpenApiSource> = if resource.pointer.is_empty() {
            self.documents[resource.document]
                .root
                .schema_ref()
                .as_object()
                .and_then(|root| root.openapi.as_ref())
        } else {
            None
        };
        match openapi {
            Some(source) => self.uri_with_fragment(scope, &source.restore(pointer), None),
            None => self.uri_with_fragment(scope, pointer, None),
        }
    }

    /// [`Registry::canonical_uri`], also under the placeholder [`DEFAULT_BASE_URI`]
    /// (`json-schema:///#/$defs/a`) and, in drafts 0 to 2, with the names a `$ref` joins as its
    /// fragment (`#properties.point`): an absolute URI that [`RegistryBuilder::entry`] and
    /// [`Registry::resolve`] in [`Registry::root_scope`] take back to the schema. `None` only when
    /// the schema does not sit under the resource's root.
    pub(crate) fn location_uri(&self, scope: Scope, pointer: &[String]) -> Option<String> {
        let delimiter: Option<char> = self.resources[scope.index()].dialect.fragment_delimiter();
        self.uri_with_fragment(scope, pointer, delimiter)
    }

    /// The URI of the resource `scope` with the way from its root to `pointer` as the fragment:
    /// names joined by `delimiter`, or a JSON Pointer without one.
    fn uri_with_fragment(
        &self,
        scope: Scope,
        pointer: &[String],
        delimiter: Option<char>,
    ) -> Option<String> {
        let resource: &Resource = &self.resources[scope.index()];
        let base: &str = resource.strict_uri();
        let base: &str = base.split_once('#').map_or(base, |(base, _)| base);
        let rest: &[String] = pointer.strip_prefix(resource.pointer.as_slice())?;
        let mut uri: String = String::with_capacity(base.len() + 1 + rest.len() * 8);
        uri.push_str(base);
        uri.push('#');
        let segments = rest.iter().map(String::as_str);
        match delimiter {
            Some(delimiter) => push_delimited_fragment(segments, delimiter, &mut uri),
            None => push_uri_fragment(segments, &mut uri),
        }
        Some(uri)
    }

    /// The URI of the resource `scope` is in, ending in `#`, as [`Registry::location_uri`] writes
    /// it, or of its document when a reference to that URI may reach another resource.
    #[cfg(feature = "codegen")]
    pub(crate) fn resource_uri(&self, scope: Scope) -> Option<String> {
        let pointer: &[String] = &self.resources[scope.index()].pointer;
        self.location_uri(self.reachable_scope(scope), pointer)
    }

    /// [`Registry::location_uri`] of a schema at `pointer` of the parsed schemas, naming it where
    /// its document writes it: the two differ below a `$ref` target that parsing rewrote from
    /// draft 3's forms. `None` also for a schema only the rewriting makes, which no document writes.
    #[cfg(feature = "codegen")]
    pub(crate) fn written_location_uri(&self, scope: Scope, pointer: &[String]) -> Option<String> {
        let document: usize = self.resources[scope.index()].document;
        // The innermost first: a target may lie in another, whose rewriting moves it.
        let mut around = self
            .written
            .range((document, 0)..=(document, pointer.len()))
            .rev()
            .filter_map(|(&(_, length), written)| {
                let (at, below) = pointer.split_at(length);
                Some((written.get(at)?, at, below))
            })
            .peekable();
        if around.peek().is_none() {
            return self.location_uri(self.reachable_scope(scope), pointer);
        }
        let written: Vec<String> =
            around.find_map(|(written, at, below)| self.written_place(written, at, below))?;
        self.location_uri(self.reachable_scope(scope), &written)
    }

    /// `scope`, or its document's when its resource opens below a keyword the dialect does not
    /// define or in data: only a `$ref` leading there finds its id, a JSON Pointer from the
    /// document's root always does. Also its document's when another document declares its URI: the
    /// two may differ, and a `$ref` by that URI is then an error.
    #[cfg(feature = "codegen")]
    fn reachable_scope(&self, scope: Scope) -> Scope {
        let resource: &Resource = &self.resources[scope.index()];
        if !resource.in_entered && resource.copies == Copies::None {
            return scope;
        }
        let document: &Document<'a> = &self.documents[resource.document];
        let named = |scope: &Scope| self.resources[scope.index()].copies != Copies::Unnamed;
        // By its root `$id` when its retrieval URI names another document's schema.
        Some(document.scope)
            .filter(named)
            .or_else(|| {
                let root: &JsonSchema = document.root.schema_ref().as_object()?;
                Some(self.enter_node(document.scope, Node::Typed(root))).filter(named)
            })
            .unwrap_or(scope)
    }

    /// Sets [`Resource::in_entered`].
    #[cfg(feature = "codegen")]
    fn mark_entered_resources(&mut self) {
        let entered: HashSet<(usize, &[String])> = self
            .documents
            .iter()
            .enumerate()
            .flat_map(|(index, document)| {
                document
                    .entered
                    .iter()
                    .map(move |entered| (index, entered.pointer()))
            })
            .collect();
        if entered.is_empty() {
            return;
        }
        for resource in &mut self.resources {
            resource.in_entered = (0..=resource.pointer.len())
                .any(|end| entered.contains(&(resource.document, &resource.pointer[..end])));
        }
    }

    /// Where the document of `from`, a target at `at` in it, writes what is at `below` in the
    /// schema parsed from it, as JSON Pointer segments of the document.
    #[cfg(feature = "codegen")]
    fn written_place(
        &self,
        from: &Written,
        at: &[String],
        below: &[String],
    ) -> Option<Vec<String>> {
        let mut place: Vec<String> = at.to_vec();
        let mut value: &Value = &from.value;
        let mut scope: Scope = from.scope;
        let mut left: &[String] = below;
        // `value` is a schema here each time round.
        while let Some(key) = left.first() {
            let Value::Object(object) = value else {
                return None;
            };
            scope = self.enter_node(scope, Node::Raw(object));
            let dialect: Dialect = self.resources[scope.index()].dialect;
            if dialect.draft3_forms() {
                let mut places = from.places.lock().unwrap_or_else(PoisonError::into_inner);
                let places: &WrittenByRead = places.entry(place.clone()).or_insert_with(|| {
                    rewritten_places(object, dialect)
                        .into_iter()
                        .map(|(written, read)| (read, written))
                        .collect()
                });
                // No schema of a form is read inside another, so the one `left` is in, if any, is
                // the last that does not sort after `left`.
                let rewritten: Option<(&Vec<String>, &Vec<String>)> = places
                    .range::<[String], _>((Bound::Unbounded, Bound::Included(left)))
                    .next_back()
                    .filter(|(read, _)| left.starts_with(read));
                if let Some((read, written)) = rewritten {
                    value = written.iter().try_fold(value, |v, key| raw_get(v, key))?;
                    place.extend_from_slice(written);
                    left = left.get(read.len()..)?;
                    continue;
                }
                if matches!(key.as_str(), "type" | "extends" | "disallow") {
                    return None;
                }
            }
            // How far the next schema is; below a keyword that holds none there is none.
            let steps: usize = match subschemas_under(key, dialect) {
                Some(SubschemaPosition::Single) => 1,
                Some(SubschemaPosition::SingleOrArray)
                    if object.get(key).is_some_and(Value::is_object) =>
                {
                    1
                }
                Some(_) => left.len().min(2),
                None => left.len(),
            };
            let (taken, rest) = left.split_at(steps);
            value = taken.iter().try_fold(value, |v, key| raw_get(v, key))?;
            place.extend_from_slice(taken);
            left = rest;
        }
        Some(place)
    }

    /// The target of `ref_str`, a `$ref` written in a schema whose scope (after
    /// [`Registry::enter`]) is `scope`.
    ///
    /// # Errors
    ///
    /// Returns [`UnknownRef`] when the registry has no such `$ref` in that scope: the schema
    /// being evaluated is not one the registry was built from.
    pub fn resolve(&self, scope: Scope, ref_str: &str) -> Result<Resolved<'_>, UnknownRef> {
        self.resources[scope.index()]
            .refs
            .get(ref_str)
            .and_then(|target| self.resolved(target))
            .ok_or_else(|| UnknownRef {
                ref_str: ref_str.to_string(),
            })
    }

    /// Whether a resource is read in draft 3.
    pub(crate) fn holds_draft3(&self) -> bool {
        self.resources
            .iter()
            .any(|resource| resource.dialect.draft3_forms())
    }

    /// The target of every `$ref` the registry resolved (one per resource and reference string,
    /// so a target may repeat): every schema [`Registry::resolve`] can return.
    pub(crate) fn ref_targets(&self) -> impl Iterator<Item = Resolved<'_>> {
        self.resources
            .iter()
            .flat_map(|resource| resource.refs.values())
            .filter_map(|target| self.resolved(target))
    }

    /// Every document but the embedded standard metaschemas, in the order they were added: the
    /// root first, then each document a `$ref` (or an entry) reached, then each custom
    /// metaschema a `$schema` named that no `$ref` reached ([`RegistryDocumentKind::Loaded`]:
    /// a registry given these documents builds the same dialects, since it reads the same
    /// `$vocabulary`).
    #[must_use]
    #[cfg(feature = "codegen")]
    pub(crate) fn embeddable_documents(&self) -> Vec<RegistryDocument<'_>> {
        let mut out: Vec<RegistryDocument<'_>> = self
            .documents
            .iter()
            .enumerate()
            .filter_map(|(index, document)| {
                Some(RegistryDocument {
                    uri: self.resources[document.scope.index()].strict_uri(),
                    schema: document.root.schema_ref(),
                    kind: document.kind?,
                    loaded_openapi: document.loaded_openapi.then_some(document.scope),
                    index: Some(index),
                })
            })
            .collect();
        for (uri, strict, schema) in &self.metaschemas {
            let uri: &str = strict.as_deref().unwrap_or(uri.as_str());
            if !out.iter().any(|document| document.uri == uri) {
                out.push(RegistryDocument {
                    uri,
                    schema: schema.as_schema_ref(),
                    kind: RegistryDocumentKind::Loaded,
                    loaded_openapi: None,
                    index: None,
                });
            }
        }
        out
    }

    /// Where every reference goes, by document.
    pub(crate) fn reference_targets(&self) -> ReferenceTargets<'_> {
        let mut targets: ReferenceTargets<'_> = HashMap::new();
        for target in self.resources.iter().flat_map(|r| r.refs.values()) {
            targets
                .entry(self.resources[target.scope.index()].document)
                .or_default()
                .push(&target.pointer);
        }
        targets
    }

    /// The JSON of `document` (one of [`Registry::embeddable_documents`]) for a registry given
    /// these documents as JSON Schema: an `OpenAPI` document's references back into the root name
    /// where the converted root holds each schema, and a draft-3 `type` that a detached schema has
    /// as written holds a schema for each of its names, so that every branch of the union it reads
    /// as has a location. `targets` is [`Registry::reference_targets`].
    #[cfg(feature = "codegen")]
    pub(crate) fn document_json(
        &self,
        document: &RegistryDocument<'_>,
        targets: &ReferenceTargets<'_>,
    ) -> Result<String, serde_json::Error> {
        let schema: &JsonSchema = match document.schema {
            SchemaRef::Bool(b) => return Ok(b.to_string()),
            SchemaRef::Object(schema) => schema,
        };
        let mut written = document
            .index
            .into_iter()
            .flat_map(|index| self.written.range((index, 0)..=(index, usize::MAX)))
            .flat_map(|(_, written)| written)
            .peekable();
        if document.loaded_openapi.is_none() && written.peek().is_none() {
            return serde_json::to_string(schema);
        }
        let mut value: Value = serde_json::to_value(schema)?;
        for (pointer, w) in written {
            let target: Option<&mut Value> =
                pointer.iter().try_fold(&mut value, |v, segment| match v {
                    Value::Object(o) => o.get_mut(segment),
                    Value::Array(a) => a.get_mut(segment.parse::<usize>().ok()?),
                    _ => None,
                });
            if let Some(target) = target {
                write_type_branches(target, w.dialect, &w.settings);
            }
        }
        if let Some(scope) = document.loaded_openapi {
            bundle::rewrite_refs(self, &mut value, scope, None, targets);
        }
        serde_json::to_string(&value)
    }

    /// The retrieval URI of the document the resource `scope` is in, as
    /// [`Registry::embeddable_documents`] gives it; `None` for an embedded standard metaschema.
    #[cfg(feature = "codegen")]
    pub(crate) fn document_uri(&self, scope: Scope) -> Option<&str> {
        let document: &Document<'a> = &self.documents[self.resources[scope.index()].document];
        document.kind?;
        Some(self.resources[document.scope.index()].strict_uri())
    }

    /// Where an identifier opens a resource: the retrieval URI of each document (as
    /// [`Registry::embeddable_documents`] gives it) with the JSON Pointer segments of every
    /// schema whose `$id` (or draft 4's `id`) names a resource. An id the draft ignores (beside a
    /// `$ref` in drafts 4 to 7), a fragment-only id and an id keyword the draft does not define
    /// open none. The root of a document that is also a custom metaschema counts too: its id
    /// names the metaschema.
    #[cfg(feature = "codegen")]
    pub(crate) fn resource_roots(&self) -> Vec<(&str, &[String])> {
        let metaschemas = self.metaschemas.iter().map(|(uri, strict, _)| {
            let uri: &str = strict.as_deref().unwrap_or(uri.as_str());
            (uri, [].as_slice())
        });
        self.resources
            .iter()
            .filter(|resource| resource.id.is_some())
            .filter_map(|resource| {
                let document: &Document<'a> = &self.documents[resource.document];
                document.kind?;
                let uri: &str = self.resources[document.scope.index()].strict_uri();
                Some((uri, resource.pointer.as_slice()))
            })
            .chain(metaschemas)
            .collect()
    }

    /// Whether two documents declare the same resource URI.
    pub(crate) fn has_copies(&self) -> bool {
        self.resources
            .iter()
            .any(|resource| resource.copies != Copies::None)
    }

    /// Whether the registry stays the same with every document moved to `map(uri)` (`uri` its
    /// retrieval URI, a strict URI): every `$id` and `$ref`, as written, resolves against its
    /// moved resource to the moved URI of what it named before, and no `$schema` names a moved
    /// document. A reference written as an absolute URI, an absolute path or with `..` past the
    /// moved part of a path names the same URI wherever its document moves, so it fails when the
    /// document it names moves. `map` must leave the fragment of a URI as it is.
    #[cfg(feature = "codegen")]
    pub(crate) fn moves_with(&self, map: impl Fn(&str) -> String) -> bool {
        let strict = |uri: &Uri| -> String {
            strict_spelling(uri).map_or_else(|| uri.as_str().to_string(), String::from)
        };
        let resources_move: bool = self.resources.iter().all(|resource| {
            let lenient: bool = self.documents[resource.document].lenient_refs;
            let Ok(moved) = parse_uri(&map(resource.strict_uri())) else {
                return false;
            };
            let names_moved = |reference: &str, before: &str| -> bool {
                resolve_ref(&moved, reference, lenient)
                    .is_ok_and(|after| strict(&after) == map(before))
            };
            resource.child_ids.iter().all(|(id, child)| {
                let before: &str = self.resources[child.index()].strict_uri();
                resolve_uri(&moved, id)
                    .is_ok_and(|after| strict(&without_fragment(&after)) == map(before))
            }) && resource.refs.keys().all(|reference| {
                resolve_ref(&resource.uri, reference, lenient)
                    .is_ok_and(|before| names_moved(reference, &strict(&before)))
            })
        });
        resources_move
            && self.metaschemas.iter().all(|(uri, strict_uri, _)| {
                let uri: &str = strict_uri.as_deref().unwrap_or(uri.as_str());
                map(uri) == uri
            })
    }

    /// Whether the target `resolved` has `"$recursiveAnchor": true` where its own resource's
    /// dialect defines the keyword (2019-09 only): elsewhere it is an unknown keyword, and a
    /// `$recursiveRef` to the target is static (2019-09 core §8.2.4.2).
    pub(crate) fn has_recursive_anchor(&self, resolved: &Resolved<'_>) -> bool {
        let SchemaRef::Object(schema) = resolved.schema else {
            return false;
        };
        schema.extensions.get("$recursiveAnchor") == Some(&Value::Bool(true))
            && self
                .dialect(self.enter(resolved.scope, schema))
                .keyword("$recursiveAnchor")
                .is_some()
    }

    /// Whether the resource `scope` is in declares the `$dynamicAnchor` `name` (resolvable in
    /// that scope as `#name`).
    pub(crate) fn has_dynamic_anchor(&self, scope: Scope, name: &str) -> bool {
        self.resources[scope.index()]
            .dynamic_anchors
            .contains_key(name)
    }

    /// Whether a dynamic reference evaluated below the resource `scope` is in may resolve to that
    /// resource: it declares a `$dynamicAnchor`, or has `"$recursiveAnchor": true` at its root.
    #[cfg(feature = "codegen")]
    pub(crate) fn may_redirect_dynamic_references(&self, scope: Scope) -> bool {
        !self.resources[scope.index()].dynamic_anchors.is_empty()
            || self
                .resolve(scope, "#")
                .is_ok_and(|root| self.has_recursive_anchor(&root))
    }

    /// Whether [`Registry::may_redirect_dynamic_references`] holds for any resource.
    #[cfg(feature = "codegen")]
    pub(crate) fn any_resource_may_redirect_dynamic_references(&self) -> bool {
        (0..self.resources.len())
            .any(|index| self.may_redirect_dynamic_references(Scope::from_index(index)))
    }

    /// The schema `target` names, found by the steps [`Builder::locate`] took: each in the
    /// dialect of the resource its schema is in, which need not be the target's (a draft-3
    /// resource may sit below the `allOf` of a newer one). `None` when a step fails, which is
    /// never for a target `locate` made: no other schema stands in for it.
    fn resolved<'s>(&'s self, target: &'s Target) -> Option<Resolved<'s>> {
        let schema: SchemaRef<'_> = match target.schema {
            TargetSchema::Detached(index) => self.detached[index].as_schema_ref(),
            TargetSchema::Typed { document } => {
                let document: &Document<'a> = &self.documents[document];
                let mut scope: Scope = document.scope;
                let mut current: SchemaRef<'_> = document.root.schema_ref();
                let mut left: &[String] = &target.pointer;
                while let [segment, below @ ..] = left {
                    let SchemaRef::Object(s) = current else {
                        return None;
                    };
                    scope = self.enter_node(scope, Node::Typed(s));
                    let dialect: Dialect = self.resources[scope.index()].dialect;
                    let next: Option<&str> = below.first().map(String::as_str);
                    let (Step::Typed(found), consumed) = typed_step(s, segment, next, dialect)
                    else {
                        return None;
                    };
                    current = found;
                    left = left.get(consumed..)?;
                }
                current
            }
        };
        Some(Resolved {
            schema,
            scope: target.scope,
            pointer: &target.pointer,
        })
    }
}

impl crate::diagnostics::HasDiagnostic for RetrieveError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            RetrieveError::Disabled { .. } => crate::diagnostics::RETRIEVAL_DISABLED,
            RetrieveError::NotFound { .. } => crate::diagnostics::DOCUMENT_NOT_FOUND,
            RetrieveError::UnsupportedUri { .. } => crate::diagnostics::UNSUPPORTED_URI_SCHEME,
            RetrieveError::OutsideFileRoot { .. } => crate::diagnostics::OUTSIDE_FILE_ROOT,
            RetrieveError::FileRootUnreadable { .. } => crate::diagnostics::FILE_ROOT_UNREADABLE,
            RetrieveError::Io { .. } => crate::diagnostics::RETRIEVAL_IO_FAILED,
            RetrieveError::Http { .. } => crate::diagnostics::HTTP_RETRIEVAL_FAILED,
            RetrieveError::NotJson { .. } => crate::diagnostics::RETRIEVED_NOT_JSON,
            RetrieveError::Other { .. } => crate::diagnostics::RETRIEVAL_FAILED,
        }
    }
}

impl crate::diagnostics::HasDiagnostic for RegistryError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            RegistryError::InvalidUri { .. } => crate::diagnostics::INVALID_URI,
            RegistryError::DuplicateId { .. } => crate::diagnostics::DUPLICATE_ID,
            RegistryError::DuplicateAnchor { .. } => crate::diagnostics::DUPLICATE_ANCHOR,
            RegistryError::DifferingCopies { .. } => crate::diagnostics::DIFFERING_COPIES,
            RegistryError::UnresolvableRef { .. } => crate::diagnostics::UNRESOLVABLE_REF,
            RegistryError::RefTargetNotSchema { .. } => crate::diagnostics::REF_TARGET_NOT_SCHEMA,
            RegistryError::RefNeedsEncoding { .. } => crate::diagnostics::REF_NEEDS_ENCODING,
            RegistryError::NonStandardRef { error, .. } => error.diagnostic(),
            RegistryError::Retrieve { error, .. } => error.diagnostic(),
            RegistryError::Parse { .. } => crate::diagnostics::REFERENCED_DOCUMENT_INVALID,
            RegistryError::InvalidKeywordValue { .. } => crate::diagnostics::INVALID_KEYWORD_VALUE,
            RegistryError::UnsupportedVocabulary { .. } => {
                crate::diagnostics::UNSUPPORTED_VOCABULARY
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::validator::ValidationErrorKind;

    /// A keyword location.
    fn kl(pointer: &str) -> crate::json_pointer::JsonPointer {
        crate::json_pointer::JsonPointer::try_from(pointer).expect("valid JSON Pointer")
    }
    use super::{
        CLASSIFIED_KEYS, DEFAULT_BASE_URI, HINT_STEPS, NESTING_CHECKED_NODES, Registry,
        RegistryDocumentKind, RegistryError, RegistryErrors, Resolved, RetrieveError, Scope,
        UnknownRef, encode_disallowed, parse_uri, strict_spelling,
    };
    use crate::diagnostics::HasDiagnostic;
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::dialect::{Dialect, FormatMode, VocabularyKind, VocabularySet};
    use crate::json_schema::json_schema::{JsonSchema, Schema, SchemaRef};
    use crate::json_schema::settings::{JsonSchemaSettings, MetaschemaCheck};
    use crate::json_schema::spec_version::SpecVersion;
    use crate::validator::{CompiledSchema, ValidationError, ValidationResult};
    use serde_json::{Map, Value, json};
    use std::collections::HashMap;

    /// Parses `value` with default settings.
    fn parse(value: &Value) -> JsonSchema {
        Schema::try_from(value)
            .expect("parse schema")
            .into_object()
            .expect("schema object")
    }

    /// The build error of a registry for `schema` with the defaults.
    fn build_error(schema: &JsonSchema) -> Result<(), Vec<RegistryError>> {
        Registry::new(schema)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec)
    }

    /// Validates `instance` against the root schema of `registry`, compiled for this call.
    fn validate_compiled(registry: &Registry<'_>, instance: &Value) -> ValidationResult {
        CompiledSchema::new(registry)
            .expect("compile schema")
            .validate(instance)
    }

    /// Validates `instance` against `schema` through a registry with the defaults.
    fn validate_default(schema: &JsonSchema, instance: &Value) -> ValidationResult {
        let registry: Registry<'_> = Registry::new(schema).expect("build registry");
        validate_compiled(&registry, instance)
    }

    /// The scope inside the root of `registry` (after its own `$id`, if any).
    fn root_inner_scope(registry: &Registry<'_>, schema: &JsonSchema) -> Scope {
        registry.enter(registry.root_scope(), schema)
    }

    // --- Discovery errors ---

    #[test]
    fn duplicate_id_is_a_build_error() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "a": {"$id": "https://example.com/s.json"},
                "b": {"$id": "https://example.com/s.json"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::DuplicateId {
            uri: "https://example.com/s.json".to_string(),
            first: "/$defs/a".to_string(),
            second: "/$defs/b".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_anchor_in_one_resource_is_a_build_error() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "a": {"$anchor": "x"},
                "b": {"$anchor": "x"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::DuplicateAnchor {
            uri: "json-schema:///".to_string(),
            anchor: "x".to_string(),
            first: "/$defs/a".to_string(),
            second: "/$defs/b".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_anchor_in_two_resources_is_not_a_duplicate() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "a": {"$id": "a.json", "$anchor": "x"},
                "b": {"$id": "b.json", "$anchor": "x"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_base_uri_is_a_build_error() {
        let schema: JsonSchema = parse(&json!({}));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .base_uri("relative/schema.json")
            .build(&schema)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "relative/schema.json".to_string(),
            reason: "it has no scheme (it is a relative reference)".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    // --- Resolution errors ---

    #[test]
    fn ref_to_missing_entry_of_present_defs_is_unresolvable() {
        let schema: JsonSchema =
            parse(&json!({"$defs": {"present": {}}, "$ref": "#/$defs/missing"}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/missing".to_string(),
            location: String::new(),
            target: "json-schema:///#/$defs/missing".to_string(),
            reason: "no such location".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_into_absent_defs_is_unresolvable() {
        let schema: JsonSchema = parse(&json!({"$ref": "#/$defs/missing"}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/missing".to_string(),
            location: String::new(),
            target: "json-schema:///#/$defs/missing".to_string(),
            reason: "no such location".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_unknown_anchor_is_unresolvable() {
        let schema: JsonSchema = parse(&json!({"$ref": "#nope"}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#nope".to_string(),
            location: String::new(),
            target: "json-schema:///#nope".to_string(),
            reason: "no anchor \"nope\" in \"json-schema:///\"".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_required_is_not_a_schema() {
        let schema: JsonSchema = parse(&json!({
            "required": ["a"],
            "properties": {"p": {"$ref": "#/required"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![RegistryError::RefTargetNotSchema {
                ref_str: "#/required".to_string(),
                location: "/properties/p".to_string(),
                target: "json-schema:///#/required".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_properties_map_is_not_a_schema() {
        let schema: JsonSchema = parse(&json!({
            "properties": {"p": {"$ref": "#/properties"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![RegistryError::RefTargetNotSchema {
                ref_str: "#/properties".to_string(),
                location: "/properties/p".to_string(),
                target: "json-schema:///#/properties".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_raw_number_is_not_a_schema() {
        let schema: JsonSchema = parse(&json!({
            "x-defs": {"n": 5},
            "properties": {"p": {"$ref": "#/x-defs/n"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![RegistryError::RefTargetNotSchema {
                ref_str: "#/x-defs/n".to_string(),
                location: "/properties/p".to_string(),
                target: "json-schema:///#/x-defs/n".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_with_malformed_percent_escape_is_unresolvable() {
        let schema: JsonSchema = parse(&json!({"$ref": "#/$defs/a%zz"}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/a%zz".to_string(),
            location: String::new(),
            target: "#/$defs/a%zz".to_string(),
            reason: "it is not a valid URI reference: invalid percent-encoded octet at index 9"
                .to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_percent_encoded_def_name_resolves() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {"a b": {"type": "string"}},
            "$ref": "#/$defs/a%20b"
        }));
        let actual: ValidationResult = validate_default(&schema, &json!(1));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    // --- Targets outside the typed model ---

    #[test]
    fn ref_into_unknown_keyword_resolves_leniently() {
        let schema: JsonSchema = parse(&json!({
            "x-defs": {"a": {"type": "string", "x-note": "kept"}},
            "properties": {"p": {"$ref": "#/x-defs/a"}}
        }));
        let actual: ValidationResult = validate_default(&schema, &json!({"p": 1}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root().push("p"),
            kl("/properties/p/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_inside_unknown_keyword_target_is_resolved() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {"s": {"type": "string"}},
            "x-defs": {"a": {"$ref": "#/$defs/s"}},
            "properties": {"p": {"$ref": "#/x-defs/a"}}
        }));
        let actual: ValidationResult = validate_default(&schema, &json!({"p": 1}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root().push("p"),
            kl("/properties/p/$ref/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_examples_entry_resolves() {
        let schema: JsonSchema = parse(&json!({
            "examples": [{"type": "string"}],
            "properties": {"p": {"$ref": "#/examples/0"}}
        }));
        let actual: ValidationResult = validate_default(&schema, &json!({"p": 1}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root().push("p"),
            kl("/properties/p/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_inside_enum_is_not_a_resource() {
        let schema: JsonSchema = parse(&json!({
            "enum": [{"$id": "https://example.com/e.json"}],
            "properties": {"p": {"$ref": "https://example.com/e.json"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "https://example.com/e.json".to_string(),
            location: "/properties/p".to_string(),
            target: "https://example.com/e.json".to_string(),
            reason: RegistryError::Retrieve {
                uri: "https://example.com/e.json".to_string(),
                error: RetrieveError::Disabled {
                    uri: "https://example.com/e.json".to_string(),
                },
            }
            .to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_inside_const_is_not_a_resource() {
        let schema: JsonSchema = parse(&json!({
            "const": {"$id": "https://example.com/c.json"},
            "properties": {"p": {"$ref": "https://example.com/c.json"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "https://example.com/c.json".to_string(),
            location: "/properties/p".to_string(),
            target: "https://example.com/c.json".to_string(),
            reason: RegistryError::Retrieve {
                uri: "https://example.com/c.json".to_string(),
                error: RetrieveError::Disabled {
                    uri: "https://example.com/c.json".to_string(),
                },
            }
            .to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    // --- Schemas inside unknown keywords (`components/schemas`, a custom definitions path) ---

    /// The verdict on each of `instances` of `schema` (parsed with the defaults), or the
    /// registry's build errors.
    fn unknown_keyword_verdicts(
        schema: &Value,
        instances: &[Value],
    ) -> Result<Vec<bool>, Vec<RegistryError>> {
        let schema: JsonSchema = parse(schema);
        let registry: Registry<'_> = Registry::new(&schema).map_err(RegistryErrors::into_vec)?;
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
        Ok(instances
            .iter()
            .map(|instance| compiled.is_valid(instance))
            .collect())
    }

    /// `UnresolvableRef` for a `$ref` the registry cannot retrieve.
    fn not_retrieved(ref_str: &str, location: &str) -> RegistryError {
        RegistryError::UnresolvableRef {
            ref_str: ref_str.to_string(),
            location: location.to_string(),
            target: ref_str.to_string(),
            reason: RegistryError::Retrieve {
                uri: ref_str.to_string(),
                error: RetrieveError::Disabled {
                    uri: ref_str.to_string(),
                },
            }
            .to_string(),
        }
    }

    /// `UnresolvableRef` for a JSON Pointer `$ref` to nothing in the root document.
    fn no_location(ref_str: &str, location: &str) -> RegistryError {
        RegistryError::UnresolvableRef {
            ref_str: ref_str.to_string(),
            location: location.to_string(),
            target: format!("json-schema:///{ref_str}"),
            reason: "no such location".to_string(),
        }
    }

    #[test]
    fn a_ref_to_an_anchor_in_an_unknown_keyword_resolves_before_or_after_the_pointer_ref() {
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![true, false]); 2];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = [
            json!([{"$ref": "#a"}, {"$ref": "#/x/A"}]),
            json!([{"$ref": "#/x/A"}, {"$ref": "#a"}]),
        ]
        .into_iter()
        .map(|all_of: Value| {
            unknown_keyword_verdicts(
                &json!({"x": {"A": {"$anchor": "a", "type": "string"}}, "allOf": all_of}),
                &[json!("s"), json!(1)],
            )
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_an_anchor_in_an_unknown_keyword_no_pointer_enters_is_unresolvable() {
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::UnresolvableRef {
                ref_str: "#a".to_string(),
                location: String::new(),
                target: "json-schema:///#a".to_string(),
                reason: "no anchor \"a\" in \"json-schema:///\"".to_string(),
            }]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(
            &json!({"x": {"A": {"$anchor": "a", "type": "string"}}, "$ref": "#a"}),
            &[],
        );
        assert_eq!(expected, actual);
    }

    /// The roots that hold a draft-04 resource under an unknown keyword: every later draft.
    const LATER_THAN_DRAFT4: [Option<&str>; 5] = [
        None,
        Some(DRAFT2020),
        Some(DRAFT2019),
        Some(DRAFT7),
        Some(DRAFT6),
    ];

    /// `schema` with the `$schema` `schema_uri` added (none: as is).
    fn with_schema_uri(mut schema: Value, schema_uri: Option<&str>) -> Value {
        if let (Some(uri), Value::Object(o)) = (schema_uri, &mut schema) {
            o.insert("$schema".to_string(), json!(uri));
        }
        schema
    }

    /// A draft-04 resource with exclusive bounds 5 and 9 (written as draft 4's booleans), its
    /// `#a` and `#/definitions/b` refs reaching draft-04 bounds of its own (1 and 8).
    fn draft4_resource_with_boolean_bounds() -> Value {
        json!({
            "$schema": DRAFT4,
            "id": "https://example.com/d.json",
            "$id": "https://example.com/d.json",
            "minimum": 5,
            "exclusiveMinimum": true,
            "maximum": 9,
            "exclusiveMaximum": true,
            "definitions": {
                "a": {"id": "#a", "minimum": 1, "exclusiveMinimum": true},
                "b": {"maximum": 8, "exclusiveMaximum": true}
            },
            "allOf": [{"$ref": "#a"}, {"$ref": "#/definitions/b"}]
        })
    }

    /// A schema's verdicts on its instances, or why its registry failed to build.
    type VerdictsResult = Result<Vec<bool>, Vec<RegistryError>>;

    #[test]
    fn a_draft4_resource_under_an_unknown_keyword_is_read_in_draft4_by_every_ref_form() {
        let refs: [&str; 4] = [
            "#/x/I",
            "#/x/I/allOf/0",
            "https://example.com/d.json",
            "https://example.com/d.json#/definitions/b",
        ];
        let instances: [Value; 5] = [json!(5), json!(6), json!(7.5), json!(8), json!(9)];
        let mut expected: Vec<(Option<&str>, &str, VerdictsResult)> = Vec::new();
        let mut actual: Vec<(Option<&str>, &str, VerdictsResult)> = Vec::new();
        for schema_uri in LATER_THAN_DRAFT4 {
            for ref_str in refs {
                let verdicts: Vec<bool> = match ref_str {
                    "#/x/I/allOf/0" => vec![true, true, true, true, true],
                    "https://example.com/d.json#/definitions/b" => {
                        vec![true, true, true, false, false]
                    }
                    _ => vec![false, true, true, false, false],
                };
                expected.push((schema_uri, ref_str, Ok(verdicts)));
                // The pointer into `x` declares the resource's id for the ref by id.
                let schema: Value = with_schema_uri(
                    json!({
                        "x": {"I": draft4_resource_with_boolean_bounds()},
                        "allOf": [{"$ref": "#/x/I/definitions/a"}, {"$ref": ref_str}]
                    }),
                    schema_uri,
                );
                actual.push((
                    schema_uri,
                    ref_str,
                    unknown_keyword_verdicts(&schema, &instances),
                ));
            }
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft4_resource_below_a_schema_under_an_unknown_keyword_is_read_in_draft4() {
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            vec![Ok(vec![false, true, true, false, false, true]); 5];
        let instances: [Value; 6] = [
            json!({"p": 5}),
            json!({"p": 6}),
            json!({"p": 7.5}),
            json!({"p": 8}),
            json!({"p": 9}),
            json!({"q": 1}),
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = LATER_THAN_DRAFT4
            .into_iter()
            .map(|schema_uri: Option<&str>| {
                // The shape `OpenAPI` 3.1 writes: entries under `components/schemas`.
                let schema: Value = with_schema_uri(
                    json!({
                        "components": {"schemas": {"Root": {
                            "properties": {
                                "p": draft4_resource_with_boolean_bounds(),
                                "q": {"$ref": "#/components/schemas/Q"}
                            }
                        }, "Q": {"type": "integer"}}},
                        "allOf": [{"$ref": "#/components/schemas/Root"}]
                    }),
                    schema_uri,
                );
                unknown_keyword_verdicts(&schema, &instances)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_later_draft_resource_under_a_draft4_roots_unknown_keyword_is_read_in_its_own_draft() {
        // Draft 4 reads a count written `2.0` as no integer; the later drafts read it as 2.
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![false, true]); 4];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            [DRAFT2020, DRAFT2019, DRAFT7, DRAFT6]
                .into_iter()
                .map(|own: &str| {
                    let schema: Value = json!({
                        "$schema": DRAFT4,
                        "x": {"I": {
                            "$schema": own,
                            "id": "https://example.com/l.json",
                            "minLength": 2.0
                        }},
                        "allOf": [{"$ref": "#/x/I"}]
                    });
                    unknown_keyword_verdicts(&schema, &[json!("a"), json!("ab")])
                })
                .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft4_schema_uri_that_opens_no_resource_under_an_unknown_keyword_is_ignored() {
        // Without an `$id` the object is no resource root, so its `$schema` names nothing
        // (2020-12 core §8.1.1) and its bounds are read in 2020-12, where a boolean is no bound.
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Err(vec![RegistryError::Parse {
            uri: "json-schema:///#/x/I".to_string(),
            reason: "invalid \"exclusiveMinimum\" value true at root: expected a number"
                .to_string(),
        }]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(
            &json!({
                "x": {"I": {"$schema": DRAFT4, "minimum": 5, "exclusiveMinimum": true}},
                "allOf": [{"$ref": "#/x/I"}]
            }),
            &[],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_along_a_pointer_into_an_unknown_keyword_scopes_the_refs_under_it() {
        let schema: Value = json!({
            "x": {"R": {
                "$id": "https://example.com/r",
                "$defs": {"I": {"$ref": "#/$defs/J"}, "J": {"type": "string"}}
            }},
            "$ref": "#/x/R/$defs/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn pointer_into_an_unknown_keyword_without_id_keeps_the_root_scope() {
        let schema: Value = json!({
            "x": {"R": {"$defs": {"I": {"$ref": "#/$defs/J"}, "J": {"type": "string"}}}},
            "$ref": "#/x/R/$defs/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s")]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![no_location("#/$defs/J", "/x/R/$defs/I")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_of_an_unknown_keyword_value_scopes_the_refs_under_it() {
        let schema: Value = json!({
            "x": {
                "$id": "https://example.com/x",
                "$defs": {"I": {"$ref": "#/$defs/J"}, "J": {"type": "string"}}
            },
            "$ref": "#/x/$defs/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_relative_ids_in_different_scopes_inside_an_unknown_keyword_are_not_duplicates() {
        let schema: Value = json!({
            "x": {
                "R": {
                    "$id": "https://example.com/r",
                    "$defs": {"S": {"$id": "s.json", "type": "string"}}
                },
                "S": {"$id": "s.json", "type": "integer"}
            },
            "anyOf": [{"$ref": "#/x/R/$defs/S"}, {"$ref": "#/x/S"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1), json!(true)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_id_on_two_entries_of_an_unknown_keyword_is_a_duplicate() {
        let schema: Value = json!({
            "x": {
                "A": {"$id": "https://example.com/s"},
                "B": {"$id": "https://example.com/s"}
            },
            "$ref": "#/x/A"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::DuplicateId {
                uri: "https://example.com/s".to_string(),
                first: "/x/A".to_string(),
                second: "/x/B".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_id_inside_an_entry_and_beside_it_in_an_unknown_keyword_is_a_duplicate() {
        let schema: Value = json!({
            "x": {
                "R": {"$defs": {"S": {"$id": "https://example.com/s"}}},
                "S": {"$id": "https://example.com/s"}
            },
            "$ref": "#/x/S"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::DuplicateId {
                uri: "https://example.com/s".to_string(),
                first: "/x/R/$defs/S".to_string(),
                second: "/x/S".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    /// Entry `R` of `x` refs its sibling `S` by `$id` (`r_id` → `s_ref` → `s_id`); the root
    /// reaches only `R`, by pointer.
    fn sibling_by_id(r_id: &str, s_ref: &str, s_id: &str) -> Value {
        json!({
            "$id": "https://example.com/root.json",
            "x": {
                "R": {"$id": r_id, "$ref": s_ref},
                "S": {"$id": s_id, "type": "string"}
            },
            "$ref": "#/x/R"
        })
    }

    #[test]
    fn entry_of_an_unknown_keyword_reaches_its_sibling_by_absolute_id() {
        let schema: Value = sibling_by_id(
            "https://example.com/r",
            "https://example.com/s",
            "https://example.com/s",
        );
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_of_an_unknown_keyword_reaches_its_sibling_by_relative_id() {
        let schema: Value = sibling_by_id("r.json", "s.json", "s.json");
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_of_an_unknown_keyword_reaches_its_sibling_by_dot_segment_id() {
        let schema: Value = sibling_by_id("a/r.json", "../b/s.json", "b/s.json");
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_of_an_unknown_keyword_misses_a_sibling_id_that_differs() {
        let schema: Value = sibling_by_id("a/r.json", "../b/s.json", "a/b/s.json");
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::UnresolvableRef {
                ref_str: "../b/s.json".to_string(),
                location: "/x/R".to_string(),
                target: "https://example.com/b/s.json".to_string(),
                reason: RegistryError::Retrieve {
                    uri: "https://example.com/b/s.json".to_string(),
                    error: RetrieveError::Disabled {
                        uri: "https://example.com/b/s.json".to_string(),
                    },
                }
                .to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_of_an_array_in_an_unknown_keyword_reaches_its_sibling_by_id() {
        let schema: Value = json!({
            "x": [
                {"$id": "https://example.com/r", "$ref": "s"},
                {"$id": "https://example.com/s", "type": "string"}
            ],
            "$ref": "#/x/0"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_resolved_after_a_pointer_reached_the_container_finds_the_entry() {
        let schema: Value = json!({
            "x": {"S": {"$id": "https://example.com/s", "type": "string"}, "T": {}},
            "allOf": [{"$ref": "#/x/T"}, {"$ref": "https://example.com/s"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_resolved_before_any_pointer_reaches_the_container_finds_the_entry() {
        let schema: Value = json!({
            "x": {"S": {"$id": "https://example.com/s", "type": "string"}, "T": {}},
            "allOf": [{"$ref": "https://example.com/s"}, {"$ref": "#/x/T"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    /// A schema in the dialect `schema_uri` (none: 2020-12) whose entry under an unknown keyword
    /// declares its id with `id_keyword`: property `a` refs `refs[0]`, `b` refs `refs[1]`.
    fn id_and_pointer_refs(schema_uri: Option<&str>, id_keyword: &str, refs: [&str; 2]) -> Value {
        let mut schema: Value = json!({
            "x-defs": {"R": {id_keyword: "https://example.com/r", "type": "string"}},
            "properties": {"a": {"$ref": refs[0]}, "b": {"$ref": refs[1]}}
        });
        if let (Some(uri), Value::Object(o)) = (schema_uri, &mut schema) {
            o.insert("$schema".to_string(), json!(uri));
        }
        schema
    }

    #[test]
    fn ref_by_id_into_an_unknown_keyword_resolves_in_either_order_in_every_dialect() {
        let dialects: [(Option<&str>, &str); 5] = [
            (None, "$id"),
            (Some("https://json-schema.org/draft/2019-09/schema"), "$id"),
            (Some("http://json-schema.org/draft-07/schema#"), "$id"),
            (Some("http://json-schema.org/draft-06/schema#"), "$id"),
            (Some("http://json-schema.org/draft-04/schema#"), "id"),
        ];
        let instances: [Value; 4] = [
            json!({"a": "s", "b": "t"}),
            json!({"a": 1}),
            json!({"b": 1}),
            json!({}),
        ];
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/r", "#/x-defs/R"],
            ["#/x-defs/R", "https://example.com/r"],
        ];
        let mut actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = Vec::new();
        for (schema_uri, id_keyword) in dialects {
            for refs in orders {
                let schema: Value = id_and_pointer_refs(schema_uri, id_keyword, refs);
                actual.push(unknown_keyword_verdicts(&schema, &instances));
            }
        }
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            vec![Ok(vec![true, false, false, true]); 10];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_into_an_unknown_keyword_wins_over_a_given_document_in_either_order() {
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/r", "#/x-defs/R"],
            ["#/x-defs/R", "https://example.com/r"],
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let schema: JsonSchema = parse(&id_and_pointer_refs(None, "$id", *refs));
                let registry: Registry<'_> = Registry::builder()
                    .document("https://example.com/r", json!({"type": "integer"}))
                    .build(&schema)
                    .map_err(RegistryErrors::into_vec)?;
                let compiled: CompiledSchema =
                    CompiledSchema::new(&registry).expect("compile schema");
                Ok(vec![
                    compiled.is_valid(&json!({"a": "s", "b": "t"})),
                    compiled.is_valid(&json!({"a": 1})),
                ])
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![true, false]); 2];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_to_a_nested_resource_or_anchor_in_an_unknown_keyword_resolves_in_every_order() {
        let orders: Vec<Vec<&'static str>> = every_order(
            &[
                "https://example.com/n",
                "https://example.com/r#s",
                "https://example.com/r#/$defs/M",
            ],
            "#/x-defs/R",
        );
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
                let schema: Value = json!({
                    "x-defs": {"R": {
                        "$id": "https://example.com/r",
                        "$defs": {
                            "N": {"$id": "n", "minLength": 1},
                            "S": {"$anchor": "s", "type": "string"},
                            "M": {"maxLength": 2}
                        }
                    }},
                    "allOf": all_of
                });
                unknown_keyword_verdicts(&schema, &[json!("ab"), json!(""), json!("abc"), json!(1)])
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            vec![Ok(vec![true, false, false, false]); 6];
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_fragment_id_in_an_unknown_keyword_resolves_before_the_pointer() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "x-defs": {"R": {
                "$id": "https://example.com/r",
                "definitions": {"S": {"$id": "#s", "type": "string"}}
            }},
            "allOf": [{"$ref": "https://example.com/r#s"}, {"$ref": "#/x-defs/R"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_entered_only_through_another_unknown_keyword_resolves_in_every_order() {
        // `x-b` is entered only by the `$ref` inside `A`, which `x-a` declares once the pointer
        // enters it: `https://example.com/b` needs both rounds.
        let orders: Vec<Vec<&'static str>> = every_order(
            &["https://example.com/b", "https://example.com/a", "#/x-a/A"],
            "#/$defs/any",
        );
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
                let schema: Value = json!({
                    "x-a": {"A": {
                        "$id": "https://example.com/a",
                        "properties": {"q": {"$ref": "json-schema:///#/x-b/B"}}
                    }},
                    "x-b": {"B": {"$id": "https://example.com/b", "minimum": 2}},
                    "$defs": {"any": {}},
                    "allOf": all_of
                });
                unknown_keyword_verdicts(
                    &schema,
                    &[json!(3), json!(1), json!({"q": 3}), json!({"q": 1})],
                )
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            vec![Ok(vec![true, false, true, false]); 6];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_into_an_unknown_keyword_no_pointer_enters_is_unresolvable_in_either_order() {
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/s", "#/y/T"],
            ["#/y/T", "https://example.com/s"],
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let schema: Value = json!({
                    "x": {"S": {"$id": "https://example.com/s", "type": "string"}},
                    "y": {"T": {}},
                    "allOf": [{"$ref": refs[0]}, {"$ref": refs[1]}]
                });
                unknown_keyword_verdicts(&schema, &[])
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![
            Err(vec![not_retrieved("https://example.com/s", "/allOf/0")]),
            Err(vec![not_retrieved("https://example.com/s", "/allOf/1")]),
        ];
        assert_eq!(expected, actual);
    }

    /// `n` properties `a{i}` each referencing `https://example.com/r{i}` by `$id` (`id` in draft
    /// 4), declared on entry `R{i}` of the unknown keyword `x-defs` (inside its entry `group` when
    /// `nested`). Pointer `$ref`s enter it: one to the first entry, or one `b{i}` per entry when
    /// `pointer_each`.
    fn many_refs_by_id(
        schema_uri: Option<&str>,
        id_keyword: &str,
        n: usize,
        nested: bool,
        pointer_each: bool,
    ) -> Value {
        let prefix: &str = if nested { "#/x-defs/group" } else { "#/x-defs" };
        let mut entries: Map<String, Value> = Map::new();
        let mut properties: Map<String, Value> = Map::new();
        for i in 0..n {
            let id: String = format!("https://example.com/r{i}");
            entries.insert(format!("R{i}"), json!({id_keyword: id, "type": "string"}));
            properties.insert(format!("a{i}"), json!({"$ref": id}));
            if pointer_each || i == 0 {
                properties.insert(format!("b{i}"), json!({"$ref": format!("{prefix}/R{i}")}));
            }
        }
        let defs: Value = if nested {
            json!({"group": entries})
        } else {
            Value::Object(entries)
        };
        let mut schema: Value = json!({"x-defs": defs, "properties": properties});
        if let (Some(uri), Value::Object(o)) = (schema_uri, &mut schema) {
            o.insert("$schema".to_string(), json!(uri));
        }
        schema
    }

    #[test]
    fn many_refs_by_id_into_an_unknown_keyword_classify_its_keys_linearly_in_every_dialect() {
        let dialects: [(Option<&str>, &str); 5] = [
            (None, "$id"),
            (Some("https://json-schema.org/draft/2019-09/schema"), "$id"),
            (Some("http://json-schema.org/draft-07/schema#"), "$id"),
            (Some("http://json-schema.org/draft-06/schema#"), "$id"),
            (Some("http://json-schema.org/draft-04/schema#"), "id"),
        ];
        let n: usize = 250;
        for (schema_uri, id_keyword) in dialects {
            for nested in [false, true] {
                for pointer_each in [false, true] {
                    let case: String =
                        format!("{schema_uri:?} nested={nested} each={pointer_each}");
                    // Keys classified for `n` and `4n` refs: 4 times as many when linear, 16
                    // times when every `$ref` rescans the container.
                    let mut keys: Vec<usize> = Vec::new();
                    for size in [n, 4 * n] {
                        let value: Value =
                            many_refs_by_id(schema_uri, id_keyword, size, nested, pointer_each);
                        let schema: JsonSchema = parse(&value);
                        CLASSIFIED_KEYS.with(|keys| keys.set(0));
                        let registry: Registry<'_> = Registry::new(&schema).expect(&case);
                        keys.push(CLASSIFIED_KEYS.with(std::cell::Cell::get));
                        let compiled: CompiledSchema =
                            CompiledSchema::new(&registry).expect("compile schema");
                        let last: String = format!("a{}", size - 1);
                        let verdicts: [bool; 3] = [
                            compiled.is_valid(&json!({"a0": "s", last.as_str(): "t"})),
                            compiled.is_valid(&json!({"a0": 1})),
                            compiled.is_valid(&json!({last.as_str(): 1})),
                        ];
                        assert_eq!([true, false, false], verdicts, "{case} size={size}");
                    }
                    assert!(keys[0] > 0, "{case}: {keys:?}");
                    assert!(keys[1] <= 4 * keys[0], "{case}: {keys:?}");
                }
            }
        }
    }

    #[test]
    fn nesting_is_checked_only_in_the_documents_a_registry_uses() {
        // Codegen gives each input's registry every other input as a parsed document, so a
        // check of every parsed document would cost inputs × their total size. Only the root
        // and the parsed document its `$ref` loads are walked: 1 node and 3 nodes.
        let documents: Vec<Schema> = (0..50)
            .map(|_| Schema::from(parse(&json!({"properties": {"a": {}, "b": {}}}))))
            .collect();
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/0.json"}));
        let expected: Vec<usize> = vec![1 + 3, 1 + 3];
        let actual: Vec<usize> = [1, documents.len()]
            .into_iter()
            .map(|count: usize| {
                let mut builder: super::RegistryBuilder<'_> = Registry::builder();
                for (i, document) in documents.iter().take(count).enumerate() {
                    builder =
                        builder.parsed_document(format!("https://example.com/{i}.json"), document);
                }
                NESTING_CHECKED_NODES.with(|nodes| nodes.set(0));
                builder.build(&root).expect("registry builds");
                NESTING_CHECKED_NODES.with(std::cell::Cell::get)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The verdict on each of `instances` of `schema`, built with `given` documents and a
    /// retriever holding `retrieved` (none: offline), or the registry's build errors.
    fn loaded_verdicts(
        schema: &Value,
        given: &[(&str, Value)],
        retrieved: Option<&[(&str, Value)]>,
        instances: &[Value],
    ) -> Result<Vec<bool>, Vec<RegistryError>> {
        let schema: JsonSchema = parse(schema);
        let mut builder: super::RegistryBuilder<'_> = Registry::builder();
        for (uri, document) in given {
            builder = builder.document(*uri, document.clone());
        }
        if let Some(retrieved) = retrieved {
            let documents: HashMap<String, Value> = retrieved
                .iter()
                .map(|(uri, document)| ((*uri).to_string(), document.clone()))
                .collect();
            builder = builder.retriever(documents);
        }
        let registry: Registry<'_> = builder.build(&schema).map_err(RegistryErrors::into_vec)?;
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
        Ok(instances
            .iter()
            .map(|instance| compiled.is_valid(instance))
            .collect())
    }

    /// A root in the dialect `schema_uri` (none: 2020-12) whose entry under an unknown keyword
    /// declares its id with `id_keyword`; each of `refs` is an `allOf` entry.
    fn entered_from_a_loaded_document(
        schema_uri: Option<&str>,
        id_keyword: &str,
        refs: &[&str],
    ) -> Value {
        let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
        let mut schema: Value = json!({
            id_keyword: "https://example.com/root",
            "x-defs": {"R": {id_keyword: "https://example.com/r", "type": "string"}},
            "allOf": all_of
        });
        if let (Some(uri), Value::Object(o)) = (schema_uri, &mut schema) {
            o.insert("$schema".to_string(), json!(uri));
        }
        schema
    }

    /// `https://example.com/e`: a document whose only `$ref` enters the root's `x-defs`.
    fn entering_document() -> (&'static str, Value) {
        (
            "https://example.com/e",
            json!({"$ref": "https://example.com/root#/x-defs/R"}),
        )
    }

    #[test]
    fn ref_by_id_entered_only_from_a_retrieved_document_resolves_in_either_order_in_every_dialect()
    {
        let dialects: [(Option<&str>, &str); 5] = [
            (None, "$id"),
            (Some("https://json-schema.org/draft/2019-09/schema"), "$id"),
            (Some("http://json-schema.org/draft-07/schema#"), "$id"),
            (Some("http://json-schema.org/draft-06/schema#"), "$id"),
            (Some("http://json-schema.org/draft-04/schema#"), "id"),
        ];
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/r", "https://example.com/e"],
            ["https://example.com/e", "https://example.com/r"],
        ];
        let mut actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = Vec::new();
        for (schema_uri, id_keyword) in dialects {
            for refs in orders {
                let schema: Value = entered_from_a_loaded_document(schema_uri, id_keyword, &refs);
                actual.push(loaded_verdicts(
                    &schema,
                    &[],
                    Some(&[entering_document()]),
                    &[json!("s"), json!(1)],
                ));
            }
        }
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![true, false]); 10];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_entered_only_from_a_given_document_resolves_offline_in_either_order() {
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/r", "https://example.com/e"],
            ["https://example.com/e", "https://example.com/r"],
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let schema: Value = entered_from_a_loaded_document(None, "$id", refs);
                loaded_verdicts(
                    &schema,
                    &[entering_document()],
                    None,
                    &[json!("s"), json!(1)],
                )
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![true, false]); 2];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_entered_only_at_the_end_of_a_chain_of_loaded_documents_resolves_in_every_order() {
        // `e1` only refs `e2`, and only `e2` enters `x-defs`.
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/r", "https://example.com/e1"],
            ["https://example.com/e1", "https://example.com/r"],
        ];
        let retrieved: [(&str, Value); 2] = [
            (
                "https://example.com/e1",
                json!({"$ref": "https://example.com/e2"}),
            ),
            (
                "https://example.com/e2",
                json!({"$ref": "https://example.com/root#/x-defs/R"}),
            ),
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let schema: Value = entered_from_a_loaded_document(None, "$id", refs);
                loaded_verdicts(&schema, &[], Some(&retrieved), &[json!("s"), json!(1)])
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![true, false]); 2];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_declared_by_resolving_another_set_aside_ref_resolves_in_every_order() {
        // `r1` is declared only once `r2#/x-more/S` enters `x-more`, and `r2` only once `e` is
        // loaded and enters `x-defs`: both by-id `$ref`s wait for documents loaded after them.
        let orders: Vec<Vec<&'static str>> = every_order(
            &[
                "https://example.com/r1",
                "https://example.com/r2#/x-more/S",
                "https://example.com/e",
            ],
            "#/$defs/any",
        );
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
                let schema: Value = json!({
                    "$id": "https://example.com/root",
                    "x-defs": {"R2": {
                        "$id": "https://example.com/r2",
                        "x-more": {
                            "S": {"minLength": 1},
                            "T": {"$id": "https://example.com/r1", "type": "string"}
                        }
                    }},
                    "$defs": {"any": {}},
                    "allOf": all_of
                });
                loaded_verdicts(
                    &schema,
                    &[],
                    Some(&[(
                        "https://example.com/e",
                        json!({"$ref": "https://example.com/root#/x-defs/R2"}),
                    )]),
                    &[json!("s"), json!(""), json!(1)],
                )
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            vec![Ok(vec![true, false, false]); 6];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_id_no_loaded_document_declares_is_reported_at_its_location_after_the_loaded_errors() {
        // `e` enters `x-defs` and has a dangling `$ref` of its own; `m1` and `m2` are declared
        // nowhere. The load failures come last, in the order their `$ref`s were taken back.
        let schema: Value = json!({
            "$id": "https://example.com/root",
            "x-defs": {"R": {"$id": "https://example.com/r", "type": "string"}},
            "properties": {
                "a": {"$ref": "https://example.com/m1"},
                "b": {"$ref": "https://example.com/e"},
                "c": {"$ref": "https://example.com/r"},
                "d": {"$ref": "https://example.com/m2"}
            }
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = loaded_verdicts(
            &schema,
            &[(
                "https://example.com/e",
                json!({"allOf": [{"$ref": "https://example.com/root#/x-defs/R"}, {"$ref": "#/nope"}]}),
            )],
            None,
            &[],
        );
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Err(vec![
            RegistryError::RefTargetNotSchema {
                ref_str: "#/nope".to_string(),
                location: "/allOf/1".to_string(),
                target: "https://example.com/e#/nope".to_string(),
            },
            not_retrieved("https://example.com/m1", "/properties/a"),
            not_retrieved("https://example.com/m2", "/properties/d"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_entered_only_from_a_retrieved_document_differs_from_a_given_document_in_either_order() {
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/e", "https://example.com/r"],
            ["https://example.com/r", "https://example.com/e"],
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let schema: Value = entered_from_a_loaded_document(None, "$id", refs);
                loaded_verdicts(
                    &schema,
                    &[("https://example.com/r", json!({"type": "integer"}))],
                    Some(&[entering_document()]),
                    &[json!("s"), json!(1)],
                )
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = ["/allOf/1", "/allOf/0"]
            .into_iter()
            .map(|location| {
                Err(vec![RegistryError::DifferingCopies {
                    ref_str: "https://example.com/r".to_string(),
                    location: location.to_string(),
                    uri: "https://example.com/r".to_string(),
                    first: "https://example.com/r".to_string(),
                    second: "json-schema:///".to_string(),
                }])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Known limit: when the builder has a document for the URI of a schema that another given
    /// document's pointer `$ref` enters in the document that asks for it, the outcome depends on
    /// which `$ref` is taken back first. Taking back `https://example.com/r` first loads the
    /// document at it, which then differs from the `$id` that `e` enters; taking back `e` first
    /// declares the `$id`, and a document uses the schema of its own.
    #[test]
    fn ref_by_id_entered_only_from_a_given_document_races_another_one_for_its_uri() {
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/e", "https://example.com/r"],
            ["https://example.com/r", "https://example.com/e"],
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let schema: Value = entered_from_a_loaded_document(None, "$id", refs);
                loaded_verdicts(
                    &schema,
                    &[
                        ("https://example.com/r", json!({"type": "integer"})),
                        entering_document(),
                    ],
                    None,
                    &[json!("s"), json!(1)],
                )
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![
            Ok(vec![true, false]),
            Err(vec![RegistryError::DifferingCopies {
                ref_str: "https://example.com/r".to_string(),
                location: "/allOf/0".to_string(),
                uri: "https://example.com/r".to_string(),
                first: "https://example.com/r".to_string(),
                second: "json-schema:///".to_string(),
            }]),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn stray_id_beside_an_entered_entry_wins_over_a_given_document_in_either_order() {
        let orders: [[&str; 2]; 2] = [
            ["https://example.com/r", "#/x-meta/Other"],
            ["#/x-meta/Other", "https://example.com/r"],
        ];
        let verdicts = |refs: [&str; 2]| -> Result<Vec<bool>, Vec<RegistryError>> {
            let schema: JsonSchema = parse(&json!({
                "x-meta": {
                    "stray": {"$id": "https://example.com/r", "type": "string"},
                    "Other": {}
                },
                "x-other": {"Other": {}},
                "properties": {"a": {"$ref": refs[0]}, "b": {"$ref": refs[1]}}
            }));
            let registry: Registry<'_> = Registry::builder()
                .document("https://example.com/r", json!({"type": "integer"}))
                .build(&schema)
                .map_err(RegistryErrors::into_vec)?;
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
            Ok(vec![
                compiled.is_valid(&json!({"a": "s", "b": "s"})),
                compiled.is_valid(&json!({"a": 1, "b": 1})),
            ])
        };
        // No pointer enters `x-meta` (only `x-other`): the stray `$id` declares nothing and the
        // document wins.
        let unentered: Result<Vec<bool>, Vec<RegistryError>> =
            verdicts(["https://example.com/r", "#/x-other/Other"]);
        let mut actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            orders.iter().map(|refs| verdicts(*refs)).collect();
        actual.push(unentered);
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![
            Ok(vec![true, false]),
            Ok(vec![true, false]),
            Ok(vec![false, true]),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn deferred_ref_error_is_reported_after_the_errors_of_the_documents_at_hand() {
        let schema: JsonSchema = parse(&json!({
            "properties": {"a": {"$ref": "https://nowhere/x"}, "b": {"$ref": "#/nope"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::RefTargetNotSchema {
                ref_str: "#/nope".to_string(),
                location: "/properties/b".to_string(),
                target: "json-schema:///#/nope".to_string(),
            },
            not_retrieved("https://nowhere/x", "/properties/a"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_an_unknown_keyword_no_ref_reaches_is_not_a_resource() {
        let schema: Value = json!({
            "x": {"S": {"$id": "https://example.com/s"}},
            "$ref": "https://example.com/s"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/s", "")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_ref_in_an_entry_beside_the_target_in_an_unknown_keyword_is_an_error() {
        let schema: Value = json!({
            "x": {"A": {}, "B": {"properties": {"p": {"$ref": "#/$defs/missing"}}}},
            "$ref": "#/x/A"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![no_location("#/$defs/missing", "/x/B/properties/p")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn pointer_into_an_entry_of_a_discovered_container_follows_its_data_keywords() {
        let schema: Value = json!({
            "x": {
                "A": {},
                "B": {"enum": [{"y": {"z": {}, "w": {"$id": "https://example.com/w"}}}]}
            },
            "allOf": [
                {"$ref": "#/x/A"},
                {"$ref": "#/x/B/enum/0/y/z"},
                {"$ref": "https://example.com/w"}
            ]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/w", "/allOf/2")]);
        assert_eq!(expected, actual);
    }

    /// `other` under `allOf`, which should be a list, in an entry of an unknown keyword.
    fn entry_with_a_misplaced_schema(other: &Value, refs: &[&str]) -> Value {
        let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
        json!({
            "$defs": {"s": {"type": "string"}},
            "x": {"A": {"allOf": {"title": other}}},
            "allOf": all_of
        })
    }

    #[test]
    fn refs_in_a_wrong_kind_value_under_an_unknown_keyword_are_resolved() {
        let schema: Value = entry_with_a_misplaced_schema(
            &json!({"properties": {"p": {"$ref": "#/$defs/s"}}}),
            &["#/x/A/allOf/title"],
        );
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!({"p": "s"}), json!({"p": 1})]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_to_a_schema_in_a_wrong_kind_value_and_below_it_share_its_ids() {
        let other: Value = json!({"properties": {"p": {
            "$id": "https://example.com/p",
            "properties": {"q": {"$ref": "#/items"}},
            "items": {"type": "string"}
        }}});
        let [outer, inner]: [&str; 2] = ["#/x/A/allOf/title", "#/x/A/allOf/title/properties/p"];
        let actual: [Result<Vec<bool>, Vec<RegistryError>>; 2] = [[outer, inner], [inner, outer]]
            .map(|refs| {
                unknown_keyword_verdicts(
                    &entry_with_a_misplaced_schema(&other, &refs),
                    &[json!({"q": "s"}), json!({"q": 1})],
                )
            });
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 2] =
            [Ok(vec![true, false]), Ok(vec![true, false])];
        assert_eq!(expected, actual);
    }

    /// The verdicts on `{"k0": "s"}`, `{"k0": 1}`, `{"k1": "s"}` and `{"k1": 1}` of a schema whose
    /// `k0` and `k1` are `$ref`s to `refs`. `x/allOf/t`, in an object where a list goes, opens a
    /// resource with its own `definitions/s`, a string where the root's is an integer.
    fn misplaced_resource_verdicts(refs: [&str; 2]) -> Result<Vec<bool>, Vec<RegistryError>> {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"s": {"type": "integer"}},
            "x": {"allOf": {"t": {
                "$id": "https://example.com/n1.json",
                "definitions": {"s": {"type": "string"}},
                "x-u": {"p": {"$ref": "#/definitions/s"}},
                "not": {"type": "null"}
            }}},
            "properties": {"k0": {"$ref": refs[0]}, "k1": {"$ref": refs[1]}}
        });
        let instances: [Value; 4] = [
            json!({"k0": "s"}),
            json!({"k0": 1}),
            json!({"k1": "s"}),
            json!({"k1": 1}),
        ];
        unknown_keyword_verdicts(&schema, &instances)
    }

    #[test]
    fn refs_through_a_resource_in_a_wrong_kind_value_enter_it_in_any_order() {
        let [outer, inner]: [&str; 2] = ["#/x/allOf/t", "#/x/allOf/t/x-u/p"];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            [[outer, inner], [inner, outer], [inner, inner]]
                .into_iter()
                .map(misplaced_resource_verdicts)
                .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![
            Ok(vec![true, true, true, false]),
            Ok(vec![true, false, true, true]),
            Ok(vec![true, false, true, false]),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_by_the_id_of_a_resource_in_a_wrong_kind_value_resolves_once_a_ref_passes_it() {
        let [id, inner]: [&str; 2] = ["https://example.com/n1.json", "#/x/allOf/t/x-u/p"];
        let actual: [Result<Vec<bool>, Vec<RegistryError>>; 2] =
            [[id, inner], [inner, id]].map(misplaced_resource_verdicts);
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 2] = [
            Ok(vec![true, true, true, false]),
            Ok(vec![true, false, true, true]),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_ref_beside_the_entry_a_ref_names_in_a_wrong_kind_value_is_not_an_error() {
        let schema: Value = json!({
            "x": {"allOf": {"t": {"type": "string"}, "u": {"$ref": "#/missing"}}},
            "$ref": "#/x/allOf/t"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    /// Entry `A` of `x` holds data: an `enum` whose items declare `https://example.com/e`; the
    /// root refs `refs` in order.
    fn entry_with_data(refs: &[&str]) -> Value {
        let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
        json!({
            "x": {
                "A": {"enum": [
                    {"type": "string"},
                    {"$id": "https://example.com/e"},
                    {"$id": "https://example.com/e"}
                ]},
                "B": {}
            },
            "allOf": all_of
        })
    }

    #[test]
    fn ref_through_a_data_keyword_of_an_entry_of_an_unknown_keyword_keeps_the_data() {
        let schema: Value = entry_with_data(&["#/x/A/enum/0"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_through_a_data_keyword_of_an_entry_after_its_sibling_keeps_the_data() {
        let schema: Value = entry_with_data(&["#/x/B", "#/x/A/enum/0"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s")]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_through_a_data_keyword_of_an_entry_before_its_sibling_keeps_the_data() {
        let schema: Value = entry_with_data(&["#/x/A/enum/0", "#/x/B"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s")]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_data_keyword_of_an_entry_of_an_unknown_keyword_is_not_a_resource() {
        let schema: Value = json!({
            "x": {"A": {"enum": [
                {"type": "string"},
                {"$id": "https://example.com/e", "type": "integer"}
            ]}},
            "allOf": [{"$ref": "#/x/A/enum/0"}, {"$ref": "https://example.com/e"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/e", "/allOf/1")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_through_defs_of_an_entry_without_id_brings_its_siblings_along() {
        let schema: Value = json!({
            "x": {
                "R": {"$defs": {"I": {"$ref": "https://example.com/s"}}},
                "S": {"$id": "https://example.com/s", "type": "string"}
            },
            "$ref": "#/x/R/$defs/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_a_map_inside_an_unknown_keyword_classifies_its_siblings_by_content() {
        let schema: Value = json!({
            "components": {
                "schemas": {"A": {}},
                "responses": {"$id": "https://example.com/r"},
                "x": {"$id": "https://example.com/r"}
            },
            "$ref": "#/components/schemas"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::DuplicateId {
                uri: "https://example.com/r".to_string(),
                first: "/components/responses".to_string(),
                second: "/components/x".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_ref_in_an_unknown_keyword_no_ref_reaches_is_not_an_error() {
        let schema: Value = json!({
            "x": {"A": {}, "B": {"properties": {"p": {"$ref": "#/missing"}}}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_resources_in_an_unknown_keyword_scope_their_own_refs() {
        let schema: Value = json!({
            "x": {"R": {
                "$id": "https://example.com/r/",
                "$defs": {"N": {
                    "$id": "n.json",
                    "$defs": {"M": {"type": "string"}},
                    "$ref": "#/$defs/M"
                }},
                "$ref": "n.json"
            }},
            "$ref": "#/x/R"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_resource_reached_through_two_unknown_keywords_scopes_its_refs() {
        let schema: Value = json!({
            "x": {"R": {
                "$id": "https://example.com/r",
                "y": {"N": {
                    "$id": "https://example.com/n",
                    "$defs": {"I": {"$ref": "#/$defs/J"}, "J": {"type": "string"}}
                }}
            }},
            "$ref": "#/x/R/y/N/$defs/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_on_an_entry_of_an_unknown_keyword_is_reached_from_its_sibling() {
        let schema: Value = json!({
            "x": {"A": {"$anchor": "a", "type": "string"}, "B": {"$ref": "#a"}},
            "$ref": "#/x/B"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_on_an_entry_of_a_resource_in_an_unknown_keyword_is_its_own() {
        let schema: Value = json!({
            "x": {
                "R": {"$id": "https://example.com/r", "$ref": "#a", "$defs": {"A": {"$anchor": "a", "type": "string"}}},
                "A": {"$anchor": "a", "type": "integer"}
            },
            "$ref": "#/x/R"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_anchor_on_two_entries_of_an_unknown_keyword_is_a_duplicate() {
        let schema: Value = json!({
            "x": {"A": {"$anchor": "a"}, "B": {"$anchor": "a"}},
            "$ref": "#/x/A"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::DuplicateAnchor {
                uri: "json-schema:///".to_string(),
                anchor: "a".to_string(),
                first: "/x/A".to_string(),
                second: "/x/B".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dynamic_anchor_on_an_entry_of_an_unknown_keyword_is_reached_from_its_sibling() {
        let schema: Value = json!({
            "x": {
                "A": {"$dynamicAnchor": "d", "type": "string"},
                "B": {"$dynamicRef": "#d"}
            },
            "$ref": "#/x/B"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_data_keyword_along_a_pointer_does_not_scope_the_refs_under_it() {
        let schema: Value = json!({
            "examples": [{"R": {
                "$id": "https://example.com/r",
                "$defs": {"J": {"type": "string"}},
                "I": {"$ref": "#/$defs/J"}
            }}],
            "$defs": {"J": {"type": "integer"}},
            "$ref": "#/examples/0/R/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![false, true]);
        assert_eq!(expected, actual);
    }

    /// The verdicts on `{"k0": "s"}`, `{"k0": 1}`, `{"k1": "s"}` and `{"k1": 1}` of a draft-7
    /// schema whose `k0` and `k1` are `$ref`s to `refs`. `x/<name>` opens a resource with its own
    /// `definitions/s`, a string where the root's is an integer, and uses it in `allOf/0`.
    fn named_resource_verdicts(
        name: &str,
        refs: &[String; 2],
    ) -> Result<Vec<bool>, Vec<RegistryError>> {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"s": {"type": "integer"}},
            "x": {name: {
                "$id": "https://example.com/n.json",
                "definitions": {"s": {"type": "string"}},
                "allOf": [{"$ref": "#/definitions/s"}]
            }},
            "properties": {"k0": {"$ref": refs[0]}, "k1": {"$ref": refs[1]}}
        });
        let instances: [Value; 4] = [
            json!({"k0": "s"}),
            json!({"k0": 1}),
            json!({"k1": "s"}),
            json!({"k1": 1}),
        ];
        unknown_keyword_verdicts(&schema, &instances)
    }

    #[test]
    fn refs_to_and_below_a_resource_named_like_a_keyword_in_a_map_share_its_id() {
        type Verdicts = (String, Result<Vec<bool>, Vec<RegistryError>>);

        // Not the keywords that hold a list or a map of schemas (`x/properties` is no schema), nor
        // those that hold instances.
        let names: [&str; 17] = [
            "$comment",
            "$id",
            "$ref",
            "$schema",
            "additionalProperties",
            "contentMediaType",
            "description",
            "format",
            "if",
            "items",
            "maximum",
            "not",
            "pattern",
            "required",
            "title",
            "type",
            "uniqueItems",
        ];
        let actual: Vec<Verdicts> = names
            .into_iter()
            .flat_map(|name: &str| {
                let outer: String = format!("#/x/{name}");
                let inner: String = format!("#/x/{name}/allOf/0");
                [[outer.clone(), inner.clone()], [inner, outer]]
                    .map(|refs| (name.to_string(), named_resource_verdicts(name, &refs)))
            })
            .collect();
        let expected: Vec<Verdicts> = names
            .into_iter()
            .flat_map(|name: &str| {
                [(); 2].map(|()| (name.to_string(), Ok(vec![true, false, true, false])))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The content of a keyword that holds instances names no resource, and so does an entry with
    /// the name of one in a map: a `$ref` below its id reads the base around it, one to the entry
    /// its id.
    #[test]
    fn ref_below_a_resource_named_like_an_instance_keyword_in_a_map_ignores_its_id() {
        type Verdicts = (String, Result<Vec<bool>, Vec<RegistryError>>);

        let actual: Vec<Verdicts> = super::INSTANCE_KEYWORDS
            .into_iter()
            .flat_map(|name: &str| {
                let outer: String = format!("#/x/{name}");
                let inner: String = format!("#/x/{name}/allOf/0");
                [[outer.clone(), inner.clone()], [inner, outer]]
                    .map(|refs| (name.to_string(), named_resource_verdicts(name, &refs)))
            })
            .collect();
        let expected: Vec<Verdicts> = super::INSTANCE_KEYWORDS
            .into_iter()
            .flat_map(|name: &str| {
                [
                    (name.to_string(), Ok(vec![true, false, false, true])),
                    (name.to_string(), Ok(vec![false, true, true, false])),
                ]
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_below_instances_with_the_same_id_each_read_their_own_target() {
        let schemas: [Value; 2] = [
            json!({
                "examples": [
                    {"$id": "abc", "v": {"type": "string"}},
                    {"$id": "abc", "v": {"type": "integer"}}
                ],
                "properties": {
                    "a": {"$ref": "#/examples/0/v"},
                    "b": {"$ref": "#/examples/1/v"}
                }
            }),
            json!({
                "$id": "https://example.com/root",
                "examples": [
                    {"$id": "https://example.com/root", "v": {"type": "string"}},
                    {"v": {"type": "integer"}}
                ],
                "properties": {
                    "a": {"$ref": "#/examples/0/v"},
                    "b": {"$ref": "#/examples/1/v"}
                }
            }),
        ];
        let instances: [Value; 4] = [
            json!({"a": "s"}),
            json!({"a": 1}),
            json!({"b": "s"}),
            json!({"b": 1}),
        ];
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = schemas
            .iter()
            .map(|schema: &Value| unknown_keyword_verdicts(schema, &instances))
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> =
            vec![Ok(vec![true, false, false, true]); 2];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dangling_ref_in_an_instance_a_ref_passes_through_is_data() {
        let schema: Value = json!({
            "default": {
                "$id": "abc",
                "v": {"type": "string"},
                "items": {"$ref": "#/nope"}
            },
            "properties": {"a": {"$ref": "#/default/v"}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!({"a": "s"}), json!({"a": 1})]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_an_enum_beside_a_ref_target_in_an_unknown_keyword_is_not_a_resource() {
        let schema: Value = json!({
            "x": {"A": {}, "B": {"enum": [{"$id": "https://example.com/e"}]}},
            "allOf": [{"$ref": "#/x/A"}, {"$ref": "https://example.com/e"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/e", "/allOf/1")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_known_raw_keyword_along_a_pointer_scopes_the_refs_under_it() {
        let schema: Value = json!({
            "patternProperties": {"^a": {
                "$id": "https://example.com/p",
                "$defs": {"I": {"$ref": "#/$defs/J"}, "J": {"type": "string"}}
            }},
            "$ref": "#/patternProperties/%5Ea/$defs/I"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_a_raw_keyword_map_is_not_a_schema() {
        let schema: Value = json!({
            "patternProperties": {"^a": {"type": "string"}},
            "$ref": "#/patternProperties"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::RefTargetNotSchema {
                ref_str: "#/patternProperties".to_string(),
                location: String::new(),
                target: "json-schema:///#/patternProperties".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_definitions_path_reaches_a_sibling_by_id() {
        let schema: Value = json!({
            "x y": {"a/b%": {
                "R": {"$id": "https://example.com/r.json", "$ref": "s.json"},
                "S": {"$id": "https://example.com/s.json", "type": "string"}
            }},
            "$ref": "#/x%20y/a~1b%25/R"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_along_a_pointer_into_an_unknown_keyword_scopes_the_refs_under_it() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "x": {"R": {
                "id": "https://example.com/r",
                "definitions": {"I": {"$ref": "#/definitions/J"}, "J": {"type": "string"}}
            }},
            "properties": {"p": {"$ref": "#/x/R/definitions/I"}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!({"p": "s"}), json!({"p": 1})]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_entry_of_an_unknown_keyword_reaches_its_sibling_by_id() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "x": {
                "R": {"id": "https://example.com/r", "allOf": [{"$ref": "s"}]},
                "S": {"id": "https://example.com/s", "type": "string"}
            },
            "properties": {"p": {"$ref": "#/x/R"}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!({"p": "s"}), json!({"p": 1})]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_beside_a_ref_along_a_pointer_into_an_unknown_keyword_is_ignored() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "x": {"R": {
                "$id": "https://example.com/r",
                "$ref": "#/definitions/K",
                "definitions": {"I": {"$ref": "#/definitions/J"}, "J": {"type": "string"}}
            }},
            "definitions": {"K": {}},
            "properties": {"p": {"$ref": "#/x/R/definitions/I"}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![no_location("#/definitions/J", "/x/R/definitions/I")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_beside_a_ref_along_a_pointer_into_an_unknown_keyword_scopes_from_2019_09() {
        let schema: Value = json!({
            "x": {"R": {
                "$id": "https://example.com/r",
                "$ref": "#/$defs/K",
                "$defs": {"I": {"$ref": "#/$defs/J"}, "J": {"type": "string"}, "K": {}}
            }},
            "properties": {"p": {"$ref": "#/x/R/$defs/I"}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!({"p": "s"}), json!({"p": 1})]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn errors_from_entries_of_an_unknown_keyword_follow_key_order_on_every_build() {
        let schema: Value = json!({
            "x": {
                "c": {"$ref": "#/missing/c"},
                "a": {"$ref": "#/missing/a"},
                "b": {"$ref": "#/missing/b"}
            },
            "$ref": "#/x/b"
        });
        let errors = || unknown_keyword_verdicts(&schema, &[]);
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 2] = [
            Err(vec![
                no_location("#/missing/a", "/x/a"),
                no_location("#/missing/b", "/x/b"),
                no_location("#/missing/c", "/x/c"),
            ]),
            Err(vec![
                no_location("#/missing/a", "/x/a"),
                no_location("#/missing/b", "/x/b"),
                no_location("#/missing/c", "/x/c"),
            ]),
        ];
        let actual: [Result<Vec<bool>, Vec<RegistryError>>; 2] = [errors(), errors()];
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_data_keyword_of_an_entry_is_not_a_resource_when_the_id_ref_comes_first() {
        let schema: Value = json!({
            "x": {"A": {"enum": [
                {"type": "string"},
                {"$id": "https://example.com/e", "type": "integer"}
            ]}},
            "allOf": [{"$ref": "https://example.com/e"}, {"$ref": "#/x/A/enum/0"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/e", "/allOf/0")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_an_enum_beside_a_ref_target_is_not_a_resource_when_the_id_ref_comes_first() {
        let schema: Value = json!({
            "x": {"A": {}, "B": {"enum": [{"$id": "https://example.com/e"}]}},
            "allOf": [{"$ref": "https://example.com/e"}, {"$ref": "#/x/A"}]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/e", "/allOf/0")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn pointer_into_data_of_an_entry_before_its_sibling_follows_its_data_keywords() {
        let schema: Value = json!({
            "x": {
                "A": {},
                "B": {"enum": [{"y": {"z": {}, "w": {"$id": "https://example.com/w"}}}]}
            },
            "allOf": [
                {"$ref": "#/x/B/enum/0/y/z"},
                {"$ref": "#/x/A"},
                {"$ref": "https://example.com/w"}
            ]
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/w", "/allOf/2")]);
        assert_eq!(expected, actual);
    }

    /// Entry `A` of `x` is a schema with an unknown keyword `x-foo` (itself a schema holding an
    /// `enum`), data keywords that declare `https://example.com/e`, and a property `p`; the root
    /// refs `refs` in order.
    fn entry_with_own_unknown_keyword(refs: &[&str]) -> Value {
        let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
        json!({
            "x": {"A": {
                "x-foo": {"enum": [{"type": "string"}]},
                "const": {"$id": "https://example.com/e", "type": "integer"},
                "default": {"$id": "https://example.com/e"},
                "properties": {"p": {}}
            }},
            "allOf": all_of
        })
    }

    #[test]
    fn ref_through_an_entrys_own_unknown_keyword_keeps_its_data_keywords_data() {
        let schema: Value = entry_with_own_unknown_keyword(&["#/x/A/x-foo/enum/0"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_through_an_entrys_own_unknown_keyword_after_its_property_keeps_its_data() {
        let schema: Value =
            entry_with_own_unknown_keyword(&["#/x/A/properties/p", "#/x/A/x-foo/enum/0"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_const_is_not_a_resource_after_a_ref_through_an_unknown_keyword_then_a_property() {
        let schema: Value = entry_with_own_unknown_keyword(&[
            "#/x/A/x-foo/enum/0",
            "#/x/A/properties/p",
            "https://example.com/e",
        ]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/e", "/allOf/2")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_in_a_const_is_not_a_resource_after_a_ref_to_a_property_then_an_unknown_keyword() {
        let schema: Value = entry_with_own_unknown_keyword(&[
            "#/x/A/properties/p",
            "#/x/A/x-foo/enum/0",
            "https://example.com/e",
        ]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![not_retrieved("https://example.com/e", "/allOf/2")]);
        assert_eq!(expected, actual);
    }

    /// Every order of `refs` (by Heap's algorithm), each followed by `last`.
    fn every_order(refs: &[&'static str], last: &'static str) -> Vec<Vec<&'static str>> {
        let mut items: Vec<&'static str> = refs.to_vec();
        let mut counters: Vec<usize> = vec![0; items.len()];
        let with_last = |items: &[&'static str]| {
            let mut order: Vec<&'static str> = items.to_vec();
            order.push(last);
            order
        };
        let mut out: Vec<Vec<&'static str>> = vec![with_last(&items)];
        let mut i: usize = 0;
        while i < items.len() {
            if counters[i] < i {
                items.swap(if i.is_multiple_of(2) { 0 } else { counters[i] }, i);
                out.push(with_last(&items));
                counters[i] += 1;
                i = 0;
            } else {
                counters[i] = 0;
                i += 1;
            }
        }
        out
    }

    #[test]
    fn every_order_of_pointer_refs_into_an_unknown_keyword_gives_the_same_registry() {
        let orders: Vec<Vec<&'static str>> = every_order(
            &[
                "#/x/A/x-foo/enum/0",
                "#/x/A/properties/p",
                "#/x/B",
                "#/x/C/items",
            ],
            "https://example.com/c",
        );
        let actual: Vec<Result<Vec<bool>, Vec<RegistryError>>> = orders
            .iter()
            .map(|refs| {
                let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
                let schema: Value = json!({
                    "x": {
                        "A": {
                            "x-foo": {"enum": [{"type": "string"}]},
                            "const": {"$id": "https://example.com/e"},
                            "default": {"$id": "https://example.com/e"},
                            "properties": {"p": {}}
                        },
                        "B": {},
                        "C": {"$id": "https://example.com/c", "type": "string", "items": {}}
                    },
                    "allOf": all_of
                });
                unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)])
            })
            .collect();
        let expected: Vec<Result<Vec<bool>, Vec<RegistryError>>> = vec![Ok(vec![true, false]); 24];
        assert_eq!(expected, actual);
    }

    /// `components/schemas` holds an entry named like a keyword (`items`) and `Pet`, by `$id`;
    /// the root refs `refs` in order.
    fn keyword_named_entry(refs: &[&str]) -> Value {
        let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
        json!({
            "components": {"schemas": {
                "items": {},
                "Pet": {"$id": "https://example.com/pet", "type": "string"}
            }},
            "allOf": all_of
        })
    }

    #[test]
    fn entry_named_like_a_keyword_is_a_target_and_its_siblings_stay_schemas() {
        let schema: Value =
            keyword_named_entry(&["#/components/schemas/items", "https://example.com/pet"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn sibling_of_an_entry_named_like_a_keyword_is_a_target_before_it() {
        let schema: Value =
            keyword_named_entry(&["#/components/schemas/Pet", "#/components/schemas/items"]);
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_an_entry_named_like_a_keyword_classifies_the_other_members_by_content() {
        let schema: Value = json!({
            "components": {
                "schemas": {"items": {}},
                "responses": {"$id": "https://example.com/r"},
                "x": {"$id": "https://example.com/r"}
            },
            "$ref": "#/components/schemas/items"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> =
            Err(vec![RegistryError::DuplicateId {
                uri: "https://example.com/r".to_string(),
                first: "/components/responses".to_string(),
                second: "/components/x".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn members_without_schema_content_are_containers_whatever_entry_a_ref_reaches() {
        let schema: Value = json!({
            "components": {
                "schemas": {"items": {}},
                "examples": {"E": {"value": {"enum": [{"$id": "https://example.com/v"}]}}},
                "x": {"F": {"value": {"enum": [{"$id": "https://example.com/v"}]}}}
            },
            "$ref": "#/components/schemas/items"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_entry_of_an_unknown_keyword_is_a_ref_target() {
        let schema: Value = json!({"x": {"A": {}}, "$ref": "#/x/A"});
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!("s"), json!(1)]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, true]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_with_extension_default_and_const_registers_only_its_schemas() {
        let schema: Value = json!({
            "components": {"schemas": {"Pet": {
                "$id": "https://example.com/pet",
                "type": "object",
                "properties": {"name": {"$ref": "https://example.com/name"}},
                "x-ext": {"$id": "https://example.com/name", "type": "string"},
                "default": {"$id": "https://example.com/name"},
                "const": {"$id": "https://example.com/name", "name": "rex"}
            }}},
            "$ref": "#/components/schemas/Pet"
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(
            &schema,
            &[
                json!({"$id": "https://example.com/name", "name": "rex"}),
                json!({"name": "rex"}),
            ],
        );
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true, false]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_id_alone_does_not_make_an_object_in_an_unknown_keyword_a_schema() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "x": {"A": {"$id": "https://example.com/s"}, "B": {"$id": "https://example.com/s"}},
            "properties": {"p": {"$ref": "#/x/A"}}
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> =
            unknown_keyword_verdicts(&schema, &[json!({"p": 1})]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Ok(vec![true]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_in_a_default_of_an_entry_is_not_a_resource() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "x": {"A": {
                "x-foo": {"enum": [{"type": "string"}]},
                "default": {"id": "https://example.com/e", "type": "integer"},
                "properties": {"p": {}}
            }},
            "properties": {
                "a": {"$ref": "#/x/A/x-foo/enum/0"},
                "b": {"$ref": "#/x/A/properties/p"},
                "c": {"$ref": "https://example.com/e"}
            }
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Err(vec![not_retrieved(
            "https://example.com/e",
            "/properties/c",
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_in_a_const_of_an_entry_is_not_a_resource() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "x": {"A": {
                "x-foo": {"enum": [{"type": "string"}]},
                "const": {"$id": "https://example.com/e", "type": "integer"},
                "properties": {"p": {}}
            }},
            "properties": {
                "a": {"$ref": "#/x/A/x-foo/enum/0"},
                "b": {"$ref": "#/x/A/properties/p"},
                "c": {"$ref": "https://example.com/e"}
            }
        });
        let actual: Result<Vec<bool>, Vec<RegistryError>> = unknown_keyword_verdicts(&schema, &[]);
        let expected: Result<Vec<bool>, Vec<RegistryError>> = Err(vec![not_retrieved(
            "https://example.com/e",
            "/properties/c",
        )]);
        assert_eq!(expected, actual);
    }

    // --- Documents, retrievers, base URIs ---

    /// Doc A (the root, at `https://example.com/a.json`) refs into doc B, which refs back.
    fn mutual_refs_root() -> JsonSchema {
        parse(&json!({
            "$defs": {"y": {"type": "integer"}},
            "properties": {"b": {"$ref": "b.json#/$defs/x"}}
        }))
    }

    fn mutual_refs_registry(root: &JsonSchema) -> Registry<'_> {
        Registry::builder()
            .base_uri("https://example.com/a.json")
            .document(
                "https://example.com/b.json",
                json!({
                    "$defs": {
                        "x": {
                            "type": "object",
                            "properties": {"a": {"$ref": "a.json#/$defs/y"}}
                        }
                    }
                }),
            )
            .build(root)
            .expect("build registry")
    }

    #[test]
    fn mutual_refs_across_documents_reject_through_both_hops() {
        let root: JsonSchema = mutual_refs_root();
        let registry: Registry<'_> = mutual_refs_registry(&root);
        let actual: ValidationResult = validate_compiled(&registry, &json!({"b": {"a": "s"}}));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "string".to_string(),
                },
                JsonPointer::root().push("b").push("a"),
                kl("/properties/b/$ref/properties/a/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/a.json#/$defs/y/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_refs_across_documents_accept_through_both_hops() {
        let root: JsonSchema = mutual_refs_root();
        let registry: Registry<'_> = mutual_refs_registry(&root);
        let actual: ValidationResult = validate_compiled(&registry, &json!({"b": {"a": 1}}));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn mutual_refs_first_hop_rejects_wrong_container() {
        let root: JsonSchema = mutual_refs_root();
        let registry: Registry<'_> = mutual_refs_registry(&root);
        let actual: ValidationResult = validate_compiled(&registry, &json!({"b": 1}));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedObject {
                    got: "number".to_string(),
                },
                JsonPointer::root().push("b"),
                kl("/properties/b/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/b.json#/$defs/x/type"),
        ]);
        assert_eq!(expected, actual);
    }

    /// The settings of an `OpenAPI` root that validates against `name`.
    fn openapi_root(name: &str) -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema(name)
            .build()
    }

    /// An `OpenAPI` 3.0 root whose `Pet` holds `code`, a `$ref` to `Code` in
    /// `https://example.com/common.json`, and `common` (that document), validating `instance`.
    fn validate_with_loaded_openapi(
        root_settings: &JsonSchemaSettings,
        common: Value,
        instance: &Value,
    ) -> ValidationResult {
        let root: Schema = Schema::new_from_serde_value(
            &json!({
                "openapi": "3.0.3",
                "info": {"title": "Pets", "version": "1"},
                "paths": {},
                "components": {"schemas": {"Pet": {
                    "type": "object",
                    "properties": {"code": {
                        "$ref": "https://example.com/common.json#/components/schemas/Code"
                    }}
                }}}
            }),
            root_settings,
        )
        .expect("parse");
        let documents: HashMap<String, Value> =
            HashMap::from([("https://example.com/common.json".to_string(), common)]);
        let registry: Registry<'_> = Registry::builder()
            .settings(root_settings.clone())
            .retriever(documents)
            .build(&root)
            .expect("build registry");
        validate_compiled(&registry, instance)
    }

    #[test]
    fn loaded_openapi_30_document_applies_nullable_under_openapi_input() {
        let common: Value = json!({
            "openapi": "3.0.3",
            "info": {"title": "Common", "version": "1"},
            "paths": {},
            "components": {"schemas": {"Code": {"type": "integer", "nullable": true}}}
        });
        let expected: bool = true;
        let actual: bool =
            validate_with_loaded_openapi(&openapi_root("Pet"), common, &json!({"code": null}))
                .is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_30_document_applies_nullable_ref_setting() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("Pet")
            .openapi_nullable_ref(crate::json_schema::settings::NullableRef::AllowsNull)
            .build();
        let common: Value = json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Code": {"$ref": "#/components/schemas/Number", "nullable": true},
                "Number": {"type": "integer"}
            }}
        });
        let expected: bool = true;
        let actual: bool =
            validate_with_loaded_openapi(&settings, common, &json!({"code": null})).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_30_nullable_ref_allows_null_where_the_component_does_not() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("Pet")
            .openapi_nullable_ref(crate::json_schema::settings::NullableRef::AllowsNull)
            .build();
        let common: Value = json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Code": {"$ref": "#/components/schemas/Number", "nullable": true},
                "Number": {"type": "integer", "nullable": true, "allOf": [{"type": "integer"}]}
            }}
        });
        let expected: bool = true;
        let actual: bool =
            validate_with_loaded_openapi(&settings, common, &json!({"code": null})).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_31_document_reads_as_2020_12_under_an_openapi_30_root() {
        // Draft 4 has no `const`; read as Draft 2020-12, the loaded document's `const` holds.
        let common: Value = json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Code": {"const": 1}}}
        });
        let expected: bool = false;
        let actual: bool =
            validate_with_loaded_openapi(&openapi_root("Pet"), common, &json!({"code": 2})).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_document_reference_to_its_own_uri_resolves() {
        let common: Value = json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Code": {"$ref": "common.json#/components/schemas/Number"},
                "Number": {"type": "integer", "nullable": true}
            }}
        });
        let expected: bool = true;
        let actual: bool =
            validate_with_loaded_openapi(&openapi_root("Pet"), common, &json!({"code": null}))
                .is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_document_fields_pass_strict_parsing() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("Pet")
            .disallow_unknown_fields(true)
            .build();
        let common: Value = json!({
            "openapi": "3.0.3",
            "info": {"title": "Common", "version": "1"},
            "servers": [],
            "paths": {},
            "tags": [],
            "x-owner": "pets",
            "components": {"schemas": {"Code": {"type": "integer", "example": 1}}}
        });
        let expected: bool = true;
        let actual: bool =
            validate_with_loaded_openapi(&settings, common, &json!({"code": 1})).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_document_with_an_unknown_root_field_fails_strict_openapi_parsing() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("Pet")
            .disallow_unknown_fields(true)
            .build();
        let root: Schema = Schema::new_from_serde_value(
            &json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {
                "$ref": "https://example.com/common.json#/components/schemas/Code"
            }}}}),
            &settings,
        )
        .expect("parse");
        let documents: HashMap<String, Value> = HashMap::from([(
            "https://example.com/common.json".to_string(),
            json!({"openapi": "3.0.3", "colour": "red", "components": {"schemas": {"Code": {}}}}),
        )]);
        let expected: bool = true;
        let actual: bool = Registry::builder()
            .settings(settings.clone())
            .retriever(documents)
            .build(&root)
            .err()
            .is_some_and(|errors| errors.to_string().contains("\"colour\""));
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_document_stays_json_schema_under_json_schema_input() {
        // Read as JSON Schema, `nullable` is an unknown keyword: `null` is not an integer.
        let root: JsonSchema = parse(&json!({
            "$ref": "https://example.com/common.json#/components/schemas/Code"
        }));
        let documents: HashMap<String, Value> = HashMap::from([(
            "https://example.com/common.json".to_string(),
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Code": {"type": "integer", "nullable": true}}}
            }),
        )]);
        let registry: Registry<'_> = Registry::builder()
            .retriever(documents)
            .build(&root)
            .expect("build registry");
        let expected: bool = false;
        let actual: bool = validate_compiled(&registry, &json!(null)).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_document_without_openapi_field_stays_json_schema_under_openapi_input() {
        let common: Value = json!({"components": {"schemas": {"Code": {
            "type": "integer", "nullable": true
        }}}});
        let expected: bool = false;
        let actual: bool =
            validate_with_loaded_openapi(&openapi_root("Pet"), common, &json!({"code": null}))
                .is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_outside_components_schemas_resolves_in_place() {
        // A loaded document keeps its layout, so its `$ref` to `components/parameters` resolves
        // as written, used or not.
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let root: Schema = Schema::new_from_serde_value(
            &json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {
                "type": "object",
                "properties": {"limit": {
                    "$ref": "https://example.com/common.json#/components/schemas/Limit"
                }}
            }}}}),
            &settings,
        )
        .expect("parse");
        let documents: HashMap<String, Value> = HashMap::from([(
            "https://example.com/common.json".to_string(),
            json!({"openapi": "3.0.3", "components": {
                "parameters": {"Limit": {
                    "name": "limit", "in": "query", "schema": {"type": "integer"}
                }},
                "schemas": {"Limit": {"$ref": "#/components/parameters/Limit/schema"}}
            }}),
        )]);
        let registry: Registry<'_> = Registry::builder()
            .settings(settings.clone())
            .retriever(documents)
            .build(&root)
            .expect("build registry");
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate_compiled(&registry, &json!({"limit": 1})).is_ok(),
            validate_compiled(&registry, &json!({"limit": "x"})).is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_30_integer_accepts_a_float_with_zero_fraction() {
        // `OpenAPI` 3.0's `integer` is numeric, in a loaded document as in the root.
        let common: Value = json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Code": {"type": "integer"}}}
        });
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate_with_loaded_openapi(
                &openapi_root("Pet"),
                common.clone(),
                &json!({"code": 1.0}),
            )
            .is_ok(),
            validate_with_loaded_openapi(&openapi_root("Pet"), common, &json!({"code": 1.5}))
                .is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_document_error_names_its_location_in_that_document() {
        let common: Value = json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Code": {"type": "integer"}}}
        });
        let expected: Vec<Option<String>> = vec![Some(
            "https://example.com/common.json#/components/schemas/Code/type".to_string(),
        )];
        let actual: Vec<Option<String>> =
            validate_with_loaded_openapi(&openapi_root("Pet"), common, &json!({"code": "x"}))
                .err()
                .unwrap_or_default()
                .into_iter()
                .map(|error| error.absolute_keyword_location().map(str::to_string))
                .collect();
        assert_eq!(expected, actual);
    }

    /// `Ok` for a valid instance, else each error's `absoluteKeywordLocation`.
    type Outcome = Result<(), Vec<Option<String>>>;

    /// The `absoluteKeywordLocation` of each error validating `instance` against the `OpenAPI`
    /// root `root` (read with `settings` from `https://example.com/api.json`), which loads `common`
    /// from `https://example.com/common.json`; `Ok` when it is valid.
    fn validate_with_back_reference(
        root: &Value,
        settings: &JsonSchemaSettings,
        common: Value,
        instance: &Value,
    ) -> Outcome {
        let root: Schema = Schema::new_from_serde_value(root, settings).expect("parse");
        let documents: HashMap<String, Value> =
            HashMap::from([("https://example.com/common.json".to_string(), common)]);
        let registry: Registry<'_> = Registry::builder()
            .base_uri("https://example.com/api.json")
            .settings(settings.clone())
            .retriever(documents)
            .build(&root)
            .expect("build registry");
        validate_compiled(&registry, instance).map_err(|errors| {
            errors
                .into_iter()
                .map(|error| error.absolute_keyword_location().map(str::to_string))
                .collect()
        })
    }

    #[test]
    fn loaded_openapi_reference_back_into_the_root_components_resolves() {
        // `common.json` refs back into the root as written; the converted root holds `Tag`
        // under `definitions`.
        let root: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"properties": {"owner": {
                "$ref": "common.json#/components/schemas/Owner"
            }}},
            "Tag": {"type": "string"}
        }}});
        let common: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Owner": {"properties": {
                "tag": {"$ref": "api.json#/components/schemas/Tag"},
                "name": {"$ref": "https://example.com/api.json#/components/schemas/Tag"}
            }}
        }}});
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let expected: (Outcome, Outcome) = (
            Ok(()),
            Err(vec![Some(
                "https://example.com/api.json#/components/schemas/Tag/type".to_string(),
            )]),
        );
        let actual: (Outcome, Outcome) = (
            validate_with_back_reference(
                &root,
                &settings,
                common.clone(),
                &json!({"owner": {"tag": "a", "name": "b"}}),
            ),
            validate_with_back_reference(
                &root,
                &settings,
                common,
                &json!({"owner": {"tag": 1, "name": "b"}}),
            ),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_back_into_a_root_31_component_resolves() {
        let root: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Pet": {"properties": {"owner": {
                "$ref": "common.json#/components/schemas/Owner"
            }}},
            "Tag": {"type": "string"}
        }}});
        let common: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Owner": {"properties": {"tag": {"$ref": "api.json#/components/schemas/Tag"}}}
        }}});
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate_with_back_reference(
                &root,
                &settings,
                common.clone(),
                &json!({"owner": {"tag": "a"}}),
            )
            .is_ok(),
            validate_with_back_reference(&root, &settings, common, &json!({"owner": {"tag": 1}}))
                .is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_back_into_a_root_operation_schema_resolves() {
        let root: Value = json!({"openapi": "3.0.3",
            "paths": {"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}}
            }}},
            "components": {"schemas": {"Pet": {"properties": {"owner": {
                "$ref": "common.json#/components/schemas/Owner"
            }}}}}
        });
        let common: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Owner": {"properties": {"body": {
                "$ref": "api.json#/paths/~1pets/post/requestBody/content/application~1json/schema"
            }}}
        }}});
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("Pet")
            .openapi_operation_schemas(crate::json_schema::settings::OperationSchemas::Included)
            .build();
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate_with_back_reference(
                &root,
                &settings,
                common.clone(),
                &json!({"owner": {"body": "a"}}),
            )
            .is_ok(),
            validate_with_back_reference(&root, &settings, common, &json!({"owner": {"body": 1}}))
                .is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_back_into_the_root_outside_schemas_resolves() {
        // `common.json` refs back into the root from a parameter, a response header, a path's
        // parameter and a nested `$id` resource (none reached), and from `A`, which `Pet` reaches;
        // its own parameter still resolves in place, and an `enum` value is data, left as written.
        let root: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"properties": {
                "a": {"$ref": "common.json#/components/schemas/A"},
                "p": {"$ref": "common.json#/components/parameters/Q/schema"}
            }},
            "Tag": {"type": "string"}
        }}});
        let common: Value = json!({"openapi": "3.0.3",
            "paths": {"/x": {"get": {"parameters": [{"name": "y", "in": "query",
                "schema": {"$ref": "api.json#/components/schemas/Tag"}}]}}},
            "components": {
                "parameters": {
                    "P": {"name": "p", "in": "query",
                        "schema": {"$ref": "api.json#/components/schemas/Tag"}},
                    "Q": {"name": "q", "in": "query", "schema": {"type": "integer"}},
                    "N": {"name": "n", "in": "query", "schema": {
                        "id": "https://example.com/nested/n.json",
                        "properties": {"t": {"$ref": "../api.json#/components/schemas/Tag"}},
                        "enum": [{"$ref": "api.json#/components/schemas/Tag"}]
                    }}
                },
                "responses": {"R": {"description": "r", "headers": {"H": {
                    "schema": {"$ref": "https://example.com/api.json#/components/schemas/Tag"}
                }}}},
                "schemas": {"A": {"$ref": "api.json#/components/schemas/Tag"}}
            }
        });
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let expected: (Outcome, Outcome) = (
            Ok(()),
            Err(vec![
                Some("https://example.com/api.json#/components/schemas/Tag/type".to_string()),
                Some(
                    "https://example.com/common.json#/components/parameters/Q/schema/type"
                        .to_string(),
                ),
            ]),
        );
        let actual: (Outcome, Outcome) = (
            validate_with_back_reference(
                &root,
                &settings,
                common.clone(),
                &json!({"a": "x", "p": 1}),
            ),
            validate_with_back_reference(&root, &settings, common, &json!({"a": 1, "p": "x"})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_31_reference_back_into_the_root_outside_schemas_resolves() {
        let root: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Pet": {"properties": {"a": {"$ref": "common.json#/components/schemas/A"}}},
            "Tag": {"type": "string"}
        }}});
        let common: Value = json!({"openapi": "3.1.0", "components": {
            "parameters": {"P": {"name": "p", "in": "query", "schema": {
                "$id": "https://example.com/nested/p.json",
                "$ref": "../api.json#/components/schemas/Tag"
            }}},
            "schemas": {"A": {"$ref": "api.json#/components/schemas/Tag"}}
        }});
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate_with_back_reference(&root, &settings, common.clone(), &json!({"a": "x"}))
                .is_ok(),
            validate_with_back_reference(&root, &settings, common, &json!({"a": 1})).is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_back_into_the_root_under_any_property_name_resolves() {
        // A subschema map (`properties`, `$defs`, ...) holds subschemas whatever their keys, so a
        // property named like a data keyword (`type`, `enum`) is still entered and its `$ref`
        // back into the root moves; so is each other subschema position. Each case puts the
        // `$ref` in an unreached parameter of `common.json`, which the registry still compiles.
        let tag = || json!({"$ref": "api.json#/components/schemas/Tag"});
        let named = |name: &str| json!({"properties": {name: tag()}});
        let cases: Vec<(&str, &str, Value)> = vec![
            ("3.0.3", "properties/type", named("type")),
            ("3.0.3", "properties/default", named("default")),
            ("3.0.3", "properties/format", named("format")),
            ("3.0.3", "properties/description", named("description")),
            ("3.0.3", "properties/example", named("example")),
            ("3.0.3", "properties/enum", named("enum")),
            ("3.0.3", "properties/const", named("const")),
            (
                "3.0.3",
                "properties/type/properties/enum",
                json!({"properties": {"type": named("enum")}}),
            ),
            (
                "3.0.3",
                "patternProperties/type",
                json!({"patternProperties": {"type": tag()}}),
            ),
            (
                "3.0.3",
                "definitions/enum",
                json!({"definitions": {"enum": tag()}}),
            ),
            (
                "3.0.3",
                "dependencies/default",
                json!({"dependencies": {"default": tag(), "a": ["b"]}}),
            ),
            (
                "3.0.3",
                "additionalProperties",
                json!({"type": "object", "additionalProperties": tag()}),
            ),
            ("3.0.3", "items", json!({"type": "array", "items": tag()})),
            (
                "3.0.3",
                "items/0",
                json!({"type": "array", "items": [tag()]}),
            ),
            ("3.0.3", "not", json!({"enum": ["a"], "not": tag()})),
            ("3.0.3", "allOf/0", json!({"allOf": [tag()]})),
            ("3.0.3", "anyOf/0", json!({"anyOf": [tag()]})),
            ("3.0.3", "oneOf/0", json!({"oneOf": [tag()]})),
            ("3.1.0", "properties/type", named("type")),
            ("3.1.0", "properties/examples", named("examples")),
            ("3.1.0", "$defs/const", json!({"$defs": {"const": tag()}})),
            (
                "3.1.0",
                "dependentSchemas/enum",
                json!({"dependentSchemas": {"enum": tag()}}),
            ),
            (
                "3.1.0",
                "patternProperties/default",
                json!({"patternProperties": {"default": tag()}}),
            ),
            ("3.1.0", "prefixItems/0", json!({"prefixItems": [tag()]})),
            ("3.1.0", "items", json!({"items": tag()})),
        ];
        let expected: Vec<(&str, &str, bool)> = cases
            .iter()
            .map(|(version, case, _)| (*version, *case, true))
            .collect();
        let actual: Vec<(&str, &str, bool)> = cases
            .iter()
            .map(|(version, case, schema)| {
                let root: Value = json!({"openapi": version, "components": {"schemas": {
                    "Pet": {"properties": {"a": {"$ref": "common.json#/components/schemas/A"}}},
                    "Tag": {"type": "string"}
                }}});
                let common: Value = json!({"openapi": version, "components": {
                    "parameters": {"P": {"name": "p", "in": "query", "schema": schema}},
                    "schemas": {"A": {"$ref": "api.json#/components/schemas/Tag"}}
                }});
                let ok: bool = validate_with_back_reference(
                    &root,
                    &openapi_root("Pet"),
                    common,
                    &json!({"a": "x"}),
                )
                .is_ok();
                (*version, *case, ok)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_back_into_the_root_from_a_default_response_resolves() {
        // `default` makes `responses` read as a schema, whose data keyword it then is, but the
        // `$ref` into it names a schema.
        let versions: [&str; 2] = ["3.0.3", "3.1.0"];
        let expected: Vec<(Outcome, usize)> = vec![(Ok(()), 1); 2];
        let actual: Vec<(Outcome, usize)> = versions
            .iter()
            .map(|version| {
                let root: Value = json!({"openapi": version, "components": {"schemas": {
                    "Pet": {"$ref": "common.json#/components/responses/default/content/a/schema"},
                    "Tag": {"type": "string"}
                }}});
                let common: Value = json!({"openapi": version, "components": {"responses": {
                    "default": {"description": "d", "content": {"a": {
                        "schema": {"$ref": "api.json#/components/schemas/Tag"}
                    }}}
                }}});
                let validate = |instance: &Value| {
                    validate_with_back_reference(
                        &root,
                        &openapi_root("Pet"),
                        common.clone(),
                        instance,
                    )
                };
                (
                    validate(&json!("a")),
                    validate(&json!(1)).err().map_or(0, |errors| errors.len()),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_back_into_the_root_in_data_keyword_values_stays_as_written() {
        // Under properties named `enum` and `const`, the `enum` and `const` values are data: a
        // `$ref`-shaped value there is never moved, so the instance equal to it as written is
        // valid, and one equal to the moved form is not.
        let data = || json!({"$ref": "api.json#/components/schemas/Tag"});
        let root: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"properties": {"e": {"$ref": "common.json#/components/parameters/E/schema"}}},
            "Tag": {"type": "string"}
        }}});
        let common: Value = json!({"openapi": "3.0.3", "components": {"parameters": {"E": {
            "name": "e", "in": "query", "schema": {"properties": {
                "enum": {"enum": [data()], "default": data()},
                "const": {"enum": [data(), 1], "example": data()}
            }}
        }}}});
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let moved = || json!({"$ref": "#/components/schemas/Tag"});
        let expected: (bool, bool, bool) = (true, false, false);
        let actual: (bool, bool, bool) = (
            validate_with_back_reference(
                &root,
                &settings,
                common.clone(),
                &json!({"e": {"enum": data(), "const": data()}}),
            )
            .is_ok(),
            validate_with_back_reference(
                &root,
                &settings,
                common.clone(),
                &json!({"e": {"enum": moved()}}),
            )
            .is_ok(),
            validate_with_back_reference(&root, &settings, common, &json!({"e": {"const": 2}}))
                .is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_json_schema_reference_into_an_openapi_root_keeps_the_converted_layout() {
        // A loaded file without `openapi` is JSON Schema and is not rewritten: it names the
        // converted root's own pointers, so `#/definitions/Tag` resolves and
        // `#/components/schemas/Tag` does not.
        let root: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"properties": {"owner": {"$ref": "common.json"}}},
            "Tag": {"type": "string"}
        }}});
        let settings: JsonSchemaSettings = openapi_root("Pet");
        let build = |reference: &str| {
            let root: Schema = Schema::new_from_serde_value(&root, &settings).expect("parse");
            let documents: HashMap<String, Value> = HashMap::from([(
                "https://example.com/common.json".to_string(),
                json!({"properties": {"tag": {"$ref": reference}}}),
            )]);
            Registry::builder()
                .base_uri("https://example.com/api.json")
                .settings(settings.clone())
                .retriever(documents)
                .build(&root)
                .is_ok()
        };
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            build("api.json#/definitions/Tag"),
            build("api.json#/components/schemas/Tag"),
        );
        assert_eq!(expected, actual);
    }

    /// The `absoluteKeywordLocation` of each error validating `instance` against `document`
    /// (`OpenAPI`, read from `https://example.com/api.json` with `settings`).
    fn openapi_error_locations(
        document: &Value,
        settings: &JsonSchemaSettings,
        instance: &Value,
    ) -> Vec<Option<String>> {
        let root: Schema = Schema::new_from_serde_value(document, settings).expect("parse");
        let registry: Registry<'_> = Registry::builder()
            .base_uri("https://example.com/api.json")
            .build(&root)
            .expect("build registry");
        validate_compiled(&registry, instance)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|error| error.absolute_keyword_location().map(str::to_string))
            .collect()
    }

    #[test]
    fn openapi_component_error_names_its_components_location() {
        let document: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"type": "object", "properties": {"name": {"type": "string"}}}
        }}});
        let expected: Vec<Option<String>> = vec![Some(
            "https://example.com/api.json#/components/schemas/Pet/properties/name/type".to_string(),
        )];
        let actual: Vec<Option<String>> =
            openapi_error_locations(&document, &openapi_root("Pet"), &json!({"name": 1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_component_reference_error_names_the_referenced_component() {
        let document: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Pet": {"properties": {"id": {"$ref": "#/components/schemas/Id"}}},
            "Id": {"type": "integer"}
        }}});
        let expected: Vec<Option<String>> = vec![Some(
            "https://example.com/api.json#/components/schemas/Id/type".to_string(),
        )];
        let actual: Vec<Option<String>> =
            openapi_error_locations(&document, &openapi_root("Pet"), &json!({"id": "x"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_operation_schema_error_names_its_path_location() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("CreatePetRequest")
            .openapi_operation_schemas(crate::json_schema::settings::OperationSchemas::Included)
            .build();
        let document: Value = json!({"openapi": "3.0.3", "paths": {"/pets": {"post": {
            "operationId": "createPet",
            "requestBody": {"content": {"application/json": {"schema": {"maximum": 3}}}}
        }}}});
        let expected: Vec<Option<String>> = vec![Some(
            "https://example.com/api.json#/paths/~1pets/post/requestBody/content/application~1json/schema/maximum"
                .to_string(),
        )];
        let actual: Vec<Option<String>> = openapi_error_locations(&document, &settings, &json!(9));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_parameter_schema_error_names_its_escaped_indexed_location() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(crate::json_schema::settings::InputFormat::OpenApi)
            .openapi_schema("ListPetsQueryLimit")
            .openapi_operation_schemas(crate::json_schema::settings::OperationSchemas::Included)
            .build();
        let document: Value = json!({"openapi": "3.0.3", "paths": {"/pets": {"get": {
            "operationId": "listPets",
            "parameters": [{"name": "limit", "in": "query", "schema": {"maximum": 3}}]
        }}}});
        let expected: Vec<Option<String>> = vec![Some(
            "https://example.com/api.json#/paths/~1pets/get/parameters/0/schema/maximum"
                .to_string(),
        )];
        let actual: Vec<Option<String>> = openapi_error_locations(&document, &settings, &json!(9));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_component_with_its_own_id_keeps_its_resource_location() {
        let document: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Pet": {"$id": "https://example.com/pet.json", "type": "object"}
        }}});
        let expected: Vec<Option<String>> =
            vec![Some("https://example.com/pet.json#/type".to_string())];
        let actual: Vec<Option<String>> =
            openapi_error_locations(&document, &openapi_root("Pet"), &json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_schema_definitions_error_keeps_its_definitions_location() {
        let document: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "allOf": [{"$ref": "#/definitions/Pet"}],
            "definitions": {"Pet": {"type": "object"}}
        });
        let expected: Vec<Option<String>> = vec![Some(
            "https://example.com/api.json#/definitions/Pet/type".to_string(),
        )];
        let actual: Vec<Option<String>> =
            openapi_error_locations(&document, &JsonSchemaSettings::default(), &json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn hash_map_retriever_supplies_remote_document() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/remote.json"}));
        let documents: HashMap<String, Value> = HashMap::from([(
            "https://example.com/remote.json".to_string(),
            json!({"type": "string"}),
        )]);
        let registry: Registry<'_> = Registry::builder()
            .retriever(documents)
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/remote.json#/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn differently_spelled_ref_reaches_normalised_resource() {
        let root: JsonSchema = parse(&json!({
            "$defs": {"a": {"$id": "https://example.com/a.json", "type": "string"}},
            "$ref": "HTTPS://EXAMPLE.com:443/./a.json"
        }));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/a.json#/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_uri_is_normalised_when_given_to_builder() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/remote.json"}));
        let registry: Registry<'_> = Registry::builder()
            .document("HTTPS://Example.com/remote.json", json!({"type": "string"}))
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/remote.json#/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_path_ref_against_urn_base_is_unresolvable() {
        let root: JsonSchema = parse(&json!({"$id": "urn:example:root", "$ref": "other.json"}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&root);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "other.json".to_string(),
            location: String::new(),
            target: "other.json".to_string(),
            reason: "it is not a valid URI reference: when base has a rootless path and no \
                     authority, reference should either have scheme, be empty or start with '#'"
                .to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_with_invalid_syntax_is_a_build_error() {
        let root: JsonSchema = parse(&json!({"$defs": {"a": {"$id": "a b.json"}}}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&root);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "a b.json".to_string(),
            reason: "unexpected character at index 1".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_uri_is_normalised() {
        let root: JsonSchema = parse(&json!({}));
        let registry: Registry<'_> = Registry::builder()
            .base_uri("HTTP://Example.COM:80/a/../root.json")
            .build(&root)
            .expect("build registry");
        let expected: &str = "http://example.com/root.json";
        let actual: &str = registry.base_uri(registry.root_scope());
        assert_eq!(expected, actual);
    }

    #[test]
    fn hash_map_retriever_without_document_is_unresolvable() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/remote.json"}));
        let documents: HashMap<String, Value> = HashMap::new();
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .retriever(documents)
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "https://example.com/remote.json".to_string(),
            location: String::new(),
            target: "https://example.com/remote.json".to_string(),
            reason: "could not retrieve \"https://example.com/remote.json\": no document for \"https://example.com/remote.json\"".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn offline_retriever_makes_remote_ref_unresolvable() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/remote.json#/$defs/a"}));
        let actual: Result<(), Vec<RegistryError>> = build_error(&root);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "https://example.com/remote.json#/$defs/a".to_string(),
            location: String::new(),
            target: "https://example.com/remote.json#/$defs/a".to_string(),
            reason: "could not retrieve \"https://example.com/remote.json\": retrieval is disabled; no document was given for \"https://example.com/remote.json\"".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_that_is_not_a_schema_is_unresolvable() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/bad.json"}));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .document("https://example.com/bad.json", json!(5))
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "https://example.com/bad.json".to_string(),
            location: String::new(),
            target: "https://example.com/bad.json".to_string(),
            reason: "\"https://example.com/bad.json\" is not a valid schema: invalid JSON Schema: invalid type: integer `5`, expected a schema (an object or a boolean)".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn metaschema_check_rejects_a_given_document_that_does_not_conform() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/bad.json"}));
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .build();
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .settings(settings)
            .document("https://example.com/bad.json", json!({"minLength": -1}))
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "https://example.com/bad.json".to_string(),
            location: String::new(),
            target: "https://example.com/bad.json".to_string(),
            reason: "\"https://example.com/bad.json\" is not a valid schema: does not conform to its metaschema: /minLength: value -1 is below minimum 0".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn metaschema_check_accepts_a_reference_to_a_standard_metaschema() {
        let root: JsonSchema =
            parse(&json!({"$ref": "https://json-schema.org/draft/2020-12/schema"}));
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .build();
        let expected: bool = true;
        let actual: bool = Registry::builder().settings(settings).build(&root).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_reference_to_the_draft3_metaschema_needs_no_retriever() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .build();
        let expected: Vec<Vec<bool>> = vec![vec![true, false]; 3];
        let actual: Vec<Vec<bool>> = [
            json!({"$ref": "http://json-schema.org/draft-03/schema#"}),
            json!({
                "$schema": "http://json-schema.org/draft-03/schema#",
                "$ref": "http://json-schema.org/draft-03/schema"
            }),
            json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "$ref": "http://json-schema.org/draft-03/schema#"
            }),
        ]
        .iter()
        .map(|root: &Value| {
            let root: JsonSchema = parse(root);
            let registry: Registry<'_> = Registry::builder()
                .settings(settings.clone())
                .build(&root)
                .expect("registry");
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("it compiles");
            [json!({"divisibleBy": 2}), json!({"divisibleBy": 0})]
                .iter()
                .map(|instance: &Value| compiled.is_valid(instance))
                .collect()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_relative_id_changes_base_for_relative_ref() {
        let schema: JsonSchema = parse(&json!({
            "$id": "https://example.com/root.json",
            "$defs": {
                "folder": {"$id": "folder/", "$ref": "item.json"},
                "item": {"$id": "folder/item.json", "type": "integer"}
            },
            "properties": {"p": {"$ref": "folder/"}}
        }));
        let actual: ValidationResult = validate_default(&schema, &json!({"p": "s"}));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "string".to_string(),
                },
                JsonPointer::root().push("p"),
                kl("/properties/p/$ref/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/folder/item.json#/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn entering_nested_id_moves_base_uri() {
        let schema: JsonSchema = parse(&json!({
            "$id": "https://example.com/root.json",
            "$defs": {"inner": {"$id": "folder/inner.json"}}
        }));
        let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
        let root_scope: Scope = root_inner_scope(&registry, &schema);
        let inner: &JsonSchema = schema.defs.as_ref().expect("$defs")["inner"]
            .as_object()
            .expect("object");
        let scope: Scope = registry.enter(root_scope, inner);
        let actual: String = registry.base_uri(scope).to_string();
        let expected: String = "https://example.com/folder/inner.json".to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_ref_sibling_id_is_ignored_for_base_uri() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        let schema: JsonSchema = Schema::new_from_serde_value(
            &json!({
                "$id": "https://example.com/root.json",
                "definitions": {
                    "a": {"$id": "other/", "$ref": "b.json"},
                    "b": {"$id": "b.json", "type": "integer"}
                },
                "properties": {"p": {"$ref": "#/definitions/a"}}
            }),
            &settings,
        )
        .expect("parse schema")
        .into_object()
        .expect("schema object");
        let actual: ValidationResult = validate_default(&schema, &json!({"p": "s"}));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "string".to_string(),
                },
                JsonPointer::root().push("p"),
                kl("/properties/p/$ref/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/b.json#/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_ref_sibling_id_changes_base_uri() {
        let schema: JsonSchema = parse(&json!({
            "$id": "https://example.com/root.json",
            "$defs": {
                "a": {"$id": "other/", "$ref": "b.json"},
                "b": {"$id": "b.json", "type": "integer"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "b.json".to_string(),
            location: "/$defs/a".to_string(),
            target: "https://example.com/other/b.json".to_string(),
            reason: "could not retrieve \"https://example.com/other/b.json\": retrieval is disabled; no document was given for \"https://example.com/other/b.json\"".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_plain_name_fragment_id_is_an_anchor() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        let schema: JsonSchema = Schema::new_from_serde_value(
            &json!({
                "definitions": {"a": {"$id": "#foo", "type": "integer"}},
                "properties": {"p": {"$ref": "#foo"}}
            }),
            &settings,
        )
        .expect("parse schema")
        .into_object()
        .expect("schema object");
        let actual: ValidationResult = validate_default(&schema, &json!({"p": "s"}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "string".to_string(),
            },
            JsonPointer::root().push("p"),
            kl("/properties/p/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_resolves_to_its_schema() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {"a": {"$anchor": "foo", "type": "integer"}},
            "properties": {"p": {"$ref": "#foo"}}
        }));
        let actual: ValidationResult = validate_default(&schema, &json!({"p": "s"}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "string".to_string(),
            },
            JsonPointer::root().push("p"),
            kl("/properties/p/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    // --- Anchors through a document's retrieval URI ---

    /// Where the anchor tests' document is retrieved from; its root `$id` names it otherwise.
    const RETRIEVAL_URI: &str = "https://example.com/schemas/e.json";

    /// The registry for `root`, with `document` given at [`RETRIEVAL_URI`], or its build errors.
    fn anchor_registry<'r>(
        root: &'r JsonSchema,
        document: &Value,
    ) -> Result<Registry<'r>, Vec<RegistryError>> {
        Registry::builder()
            .document(RETRIEVAL_URI, document.clone())
            .build(root)
            .map_err(RegistryErrors::into_vec)
    }

    /// The root that references `ref_str` in the draft `document` names with `$schema`.
    fn anchor_root(ref_str: &str, document: &Value) -> JsonSchema {
        let mut root: Value = json!({"$ref": ref_str});
        if let Some(schema) = document.get("$schema") {
            root["$schema"] = schema.clone();
        }
        parse(&root)
    }

    /// Validates `1` against a root that references `ref_str`, with `document` given at
    /// [`RETRIEVAL_URI`]; the build errors when the registry cannot be built.
    fn validate_through_anchor(
        ref_str: &str,
        document: &Value,
    ) -> Result<ValidationResult, Vec<RegistryError>> {
        let root: JsonSchema = anchor_root(ref_str, document);
        let registry: Registry<'_> = anchor_registry(&root, document)?;
        Ok(validate_compiled(&registry, &json!(1)))
    }

    /// The build error of a `$ref` to `anchor` through [`RETRIEVAL_URI`] that names no anchor.
    fn no_anchor_error(anchor: &str) -> Result<ValidationResult, Vec<RegistryError>> {
        Err(vec![RegistryError::UnresolvableRef {
            ref_str: format!("{RETRIEVAL_URI}#{anchor}"),
            location: String::new(),
            target: format!("{RETRIEVAL_URI}#{anchor}"),
            reason: format!("no anchor \"{anchor}\" in \"{RETRIEVAL_URI}\""),
        }])
    }

    /// A document of draft `schema` whose root `$id` is the non-ASCII `https://example.com/é`,
    /// holding the string schema `anchored` under `defs`.
    fn renamed_document(schema: &str, id_keyword: &str, defs: &str, anchored: &Value) -> Value {
        json!({
            "$schema": schema,
            id_keyword: "https://example.com/é",
            defs: {"x": anchored}
        })
    }

    #[test]
    fn draft4_fragment_id_anchor_resolves_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "http://json-schema.org/draft-04/schema#",
            "id",
            "definitions",
            &json!({"id": "#a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/definitions/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_fragment_id_anchor_resolves_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "http://json-schema.org/draft-06/schema#",
            "$id",
            "definitions",
            &json!({"$id": "#a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/definitions/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_fragment_id_anchor_resolves_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "http://json-schema.org/draft-07/schema#",
            "$id",
            "definitions",
            &json!({"$id": "#a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/definitions/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_fragment_id_anchor_resolves_through_the_relative_retrieval_uri() {
        let document: Value = renamed_document(
            "http://json-schema.org/draft-07/schema#",
            "$id",
            "definitions",
            &json!({"$id": "#a", "type": "string"}),
        );
        let root: JsonSchema = parse(&json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "e.json#a"
        }));
        let registry: Registry<'_> = Registry::builder()
            .base_uri("https://example.com/schemas/root.json")
            .document(RETRIEVAL_URI, document)
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/definitions/x/type",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_anchor_resolves_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2019-09/schema",
            "$id",
            "$defs",
            &json!({"$anchor": "a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/$defs/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_anchor_resolves_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$anchor": "a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/$defs/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_anchor_resolves_through_the_canonical_id() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$anchor": "a", "type": "string"}),
        );
        let root: JsonSchema = parse(&json!({
            "allOf": [{"$ref": format!("{RETRIEVAL_URI}#/$defs/x")}, {"$ref": "https://example.com/é#a"}]
        }));
        let registry: Registry<'_> = anchor_registry(&root, &document).expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let error = |at: &str| {
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl(at),
            )
            .with_absolute_keyword_location("https://example.com/%C3%A9#/$defs/x/type")
        };
        let expected: ValidationResult = Err(vec![
            error("/allOf/0/$ref/type"),
            error("/allOf/1/$ref/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_dynamic_anchor_resolves_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$dynamicAnchor": "a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/$defs/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_dynamic_ref_through_the_retrieval_uri_reaches_its_dynamic_anchor() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$dynamicAnchor": "a", "type": "string"}),
        );
        let root: JsonSchema = parse(&json!({"$dynamicRef": format!("{RETRIEVAL_URI}#a")}));
        let registry: Registry<'_> = anchor_registry(&root, &document).expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = expected_string_error(
            "/$dynamicRef/type",
            "https://example.com/%C3%A9#/$defs/x/type",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_anchor_in_a_nested_resource_is_not_found_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$id": "nested.json", "$anchor": "a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = no_anchor_error("a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_dynamic_anchor_in_a_nested_resource_is_not_found_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$id": "nested.json", "$dynamicAnchor": "a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = no_anchor_error("a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_anchor_in_a_nested_resource_is_not_found_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "http://json-schema.org/draft-07/schema#",
            "$id",
            "definitions",
            &json!({"$id": "nested.json#a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = no_anchor_error("a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_anchor_in_a_nested_resource_is_not_found_through_the_retrieval_uri() {
        let document: Value = renamed_document(
            "http://json-schema.org/draft-04/schema#",
            "id",
            "definitions",
            &json!({"id": "nested.json#a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = no_anchor_error("a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_anchor_in_a_nested_resource_resolves_through_its_own_uri() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$id": "nested.json", "$anchor": "a", "type": "string"}),
        );
        let root: JsonSchema = parse(&json!({
            "allOf": [
                {"$ref": RETRIEVAL_URI},
                {"$ref": "https://example.com/nested.json#a"}
            ]
        }));
        let registry: Registry<'_> = anchor_registry(&root, &document).expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = expected_string_error(
            "/allOf/1/$ref/type",
            "https://example.com/nested.json#/type",
        );
        assert_eq!(expected, actual);
    }

    /// A 2020-12 document at [`RETRIEVAL_URI`] whose root resource and nested resource both
    /// declare the anchor `a`: a string in the root resource, an integer in the nested one.
    fn colliding_anchors_document() -> Value {
        json!({
            "$id": "https://example.com/é",
            "$defs": {
                "x": {"$anchor": "a", "type": "string"},
                "n": {"$id": "nested.json", "$defs": {"y": {"$anchor": "a", "type": "integer"}}}
            }
        })
    }

    #[test]
    fn colliding_anchor_through_the_retrieval_uri_is_the_root_resource_one() {
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &colliding_anchors_document());
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/%C3%A9#/$defs/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn colliding_anchor_through_the_nested_uri_is_the_nested_resource_one() {
        let document: Value = colliding_anchors_document();
        let root: JsonSchema = parse(&json!({
            "allOf": [{"$ref": RETRIEVAL_URI}, {"$ref": "https://example.com/nested.json#a"}]
        }));
        let registry: Registry<'_> = anchor_registry(&root, &document).expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!("s"));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "string".to_string(),
                },
                JsonPointer::root(),
                kl("/allOf/1/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/nested.json#/$defs/y/type"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_resolves_when_the_retrieval_uri_is_the_root_id() {
        let document: Value = json!({
            "$id": RETRIEVAL_URI,
            "$defs": {"x": {"$anchor": "a", "type": "string"}}
        });
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/schemas/e.json#/$defs/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_resolves_in_a_document_without_root_id() {
        let document: Value = json!({"$defs": {"x": {"$anchor": "a", "type": "string"}}});
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#a"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = Ok(expected_string_error(
            "/$ref/type",
            "https://example.com/schemas/e.json#/$defs/x/type",
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn missing_anchor_through_the_retrieval_uri_is_unresolvable() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$anchor": "a", "type": "string"}),
        );
        let actual: Result<ValidationResult, Vec<RegistryError>> =
            validate_through_anchor(&format!("{RETRIEVAL_URI}#b"), &document);
        let expected: Result<ValidationResult, Vec<RegistryError>> = no_anchor_error("b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_document_anchor_resolves_through_its_base_uri() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/é",
            "$defs": {"x": {"$anchor": "a", "type": "string"}},
            "$ref": format!("{RETRIEVAL_URI}#a")
        }));
        let registry: Registry<'_> = Registry::builder()
            .base_uri(RETRIEVAL_URI)
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult =
            expected_string_error("/$ref/type", "https://example.com/%C3%A9#/$defs/x/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_document_anchor_resolves_through_its_retrieval_uri() {
        let root: JsonSchema = parse(&json!({"$ref": format!("{RETRIEVAL_URI}#a")}));
        let document: JsonSchema = parse(&json!({
            "$id": "https://example.com/é",
            "$defs": {"x": {"$anchor": "a", "type": "string"}}
        }));
        let actual: ValidationResult =
            validate_with_parsed(&root, &[(RETRIEVAL_URI, &document)], &json!(1));
        let expected: ValidationResult =
            expected_string_error("/$ref/type", "https://example.com/%C3%A9#/$defs/x/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn retrieved_document_anchor_resolves_through_its_retrieval_uri() {
        let root: JsonSchema = parse(&json!({"$ref": format!("{RETRIEVAL_URI}#a")}));
        let documents: HashMap<String, Value> = HashMap::from([(
            RETRIEVAL_URI.to_string(),
            json!({
                "$id": "https://example.com/é",
                "$defs": {"x": {"$anchor": "a", "type": "string"}}
            }),
        )]);
        let registry: Registry<'_> = Registry::builder()
            .retriever(documents)
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult =
            expected_string_error("/$ref/type", "https://example.com/%C3%A9#/$defs/x/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolved_anchor_through_the_retrieval_uri_is_in_the_root_resource() {
        let document: Value = renamed_document(
            "https://json-schema.org/draft/2020-12/schema",
            "$id",
            "$defs",
            &json!({"$anchor": "a", "type": "string"}),
        );
        let ref_str: String = format!("{RETRIEVAL_URI}#a");
        let root: JsonSchema = anchor_root(&ref_str, &document);
        let registry: Registry<'_> = anchor_registry(&root, &document).expect("build registry");
        let resolved: Resolved<'_> = registry
            .resolve(root_inner_scope(&registry, &root), &ref_str)
            .expect("resolve");
        let actual: (&str, Vec<String>) =
            (registry.base_uri(resolved.scope), resolved.pointer.to_vec());
        let expected: (&str, Vec<String>) = (
            "https://example.com/%C3%A9",
            vec!["$defs".to_string(), "x".to_string()],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_anchor_resolves_through_the_root_base_uri() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/é",
            "$defs": {"A": {"$anchor": "name"}}
        }));
        let entry: String = format!("{RETRIEVAL_URI}#name");
        let registry: Registry<'_> = Registry::builder()
            .base_uri(RETRIEVAL_URI)
            .entry(entry.as_str())
            .build(&root)
            .expect("build registry");
        let actual: Vec<String> = registry
            .resolve(registry.root_scope(), &entry)
            .expect("entry resolves")
            .pointer
            .to_vec();
        let expected: Vec<String> = vec!["$defs".to_string(), "A".to_string()];
        assert_eq!(expected, actual);
    }

    // --- Anchors in the id of an embedded resource of another draft ---

    /// Whether `instance` is valid against the single document `root`, or the registry's build
    /// errors.
    fn is_valid_alone(root: &Value, instance: &Value) -> Result<bool, Vec<RegistryError>> {
        let root: JsonSchema = parse(root);
        let registry: Registry<'_> = Registry::builder()
            .build(&root)
            .map_err(RegistryErrors::into_vec)?;
        Ok(validate_compiled(&registry, instance).is_ok())
    }

    /// A 2020-12 root that references `x.json#a`, with the embedded resource `embedded` under
    /// `$defs`.
    fn root_embedding(embedded: &Value) -> Value {
        json!({"$ref": "x.json#a", "$defs": {"x": embedded}})
    }

    #[test]
    fn draft7_resource_in_a_2020_root_declares_the_anchor_of_its_id() {
        let root: Value = root_embedding(&json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "x.json#a",
            "type": "string"
        }));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_resource_in_a_2020_root_declares_the_anchor_of_its_id() {
        let root: Value = root_embedding(&json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "$id": "x.json#a",
            "type": "string"
        }));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!("s"));
        let expected: Result<bool, Vec<RegistryError>> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_resource_in_a_2020_root_declares_the_anchor_of_its_own_id() {
        let root: Value = root_embedding(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "$id": "x.json",
            "id": "x.json#a",
            "type": "string"
        }));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    /// The build error of [`root_embedding`]'s `$ref` when `x.json` declares no anchor `a`.
    fn no_embedded_anchor_error() -> Result<bool, Vec<RegistryError>> {
        Err(vec![RegistryError::UnresolvableRef {
            ref_str: "x.json#a".to_string(),
            location: String::new(),
            target: "json-schema:///x.json#a".to_string(),
            reason: "no anchor \"a\" in \"json-schema:///x.json\"".to_string(),
        }])
    }

    #[test]
    fn draft4_resource_id_naming_another_resource_declares_no_anchor() {
        let root: Value = root_embedding(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "$id": "x.json",
            "id": "y.json#a",
            "type": "string"
        }));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = no_embedded_anchor_error();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_resource_in_a_2020_root_declares_no_anchor_from_its_id() {
        let root: Value = root_embedding(&json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "x.json#a",
            "type": "string"
        }));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = no_embedded_anchor_error();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_resource_declares_no_anchor_from_its_id() {
        let root: Value = root_embedding(&json!({"$id": "x.json#a", "type": "string"}));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = no_embedded_anchor_error();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_resource_in_a_draft7_root_declares_the_anchor_of_its_id() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "allOf": [{"$ref": "x.json#a"}],
            "definitions": {"x": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "x.json#a",
                "type": "string"
            }}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    /// A draft 4–7 resource of `schema` under [`root_embedding`] whose `id_keyword` is
    /// `x.json#a` beside a `$ref`, which makes that id ignored in its own draft.
    fn ref_sibling_id_embedding(schema: &str, id_keyword: &str) -> Value {
        let mut embedded: Value = json!({
            "$schema": schema,
            "$id": "x.json",
            "$ref": "#/definitions/s",
            "definitions": {"s": {"type": "string"}}
        });
        embedded[id_keyword] = json!("x.json#a");
        root_embedding(&embedded)
    }

    /// Whether the build of `root` fails with an `UnresolvableRef` for `x.json#a`.
    fn embedded_anchor_is_unresolvable(root: &Value) -> bool {
        is_valid_alone(root, &json!("s")).is_err_and(|errors| {
            errors.iter().any(|error| {
                matches!(error, RegistryError::UnresolvableRef { ref_str, .. } if ref_str == "x.json#a")
            })
        })
    }

    #[test]
    fn draft4_resource_id_beside_a_ref_declares_no_anchor() {
        let root: Value = ref_sibling_id_embedding("http://json-schema.org/draft-04/schema#", "id");
        let expected: bool = true;
        let actual: bool = embedded_anchor_is_unresolvable(&root);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_resource_id_beside_a_ref_declares_no_anchor() {
        let root: Value =
            ref_sibling_id_embedding("http://json-schema.org/draft-06/schema#", "$id");
        let expected: bool = true;
        let actual: bool = embedded_anchor_is_unresolvable(&root);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_resource_id_beside_a_ref_declares_no_anchor() {
        let root: Value =
            ref_sibling_id_embedding("http://json-schema.org/draft-07/schema#", "$id");
        let expected: bool = true;
        let actual: bool = embedded_anchor_is_unresolvable(&root);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_resource_id_without_a_ref_still_declares_its_anchor() {
        let root: Value = root_embedding(&json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "x.json#a",
            "allOf": [{"$ref": "#/definitions/s"}],
            "definitions": {"s": {"type": "string"}}
        }));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    // --- Draft 4 names a resource with `id`; its `$id` is an unknown keyword ---

    /// A draft-4 root whose `p` refers to `ref_str`, with the string schema `a` under `defs`.
    fn draft4_root_referring(ref_str: &str, defs: &str, a: &Value) -> Value {
        json!({
            "$schema": DRAFT4,
            "properties": {"p": {"$ref": ref_str}},
            defs: {"A": a}
        })
    }

    /// `UnresolvableRef` for the `$ref` `ref_str` of a root's property `p`, which names no
    /// anchor `anchor` in the resource `base`.
    fn no_anchor_from_p(ref_str: &str, base: &str, anchor: &str) -> Vec<RegistryError> {
        vec![RegistryError::UnresolvableRef {
            ref_str: ref_str.to_string(),
            location: "/properties/p".to_string(),
            target: format!("{base}#{anchor}"),
            reason: format!("no anchor \"{anchor}\" in \"{base}\""),
        }]
    }

    #[test]
    fn draft4_dollar_id_fragment_declares_no_anchor() {
        let root: Value =
            draft4_root_referring("#a", "definitions", &json!({"$id": "#a", "type": "string"}));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#a", DEFAULT_BASE_URI, "a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_id_fragment_under_dollar_defs_declares_no_anchor() {
        let root: Value =
            draft4_root_referring("#a", "$defs", &json!({"$id": "#a", "type": "string"}));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#a", DEFAULT_BASE_URI, "a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_fragment_declares_an_anchor() {
        let root: Value =
            draft4_root_referring("#a", "definitions", &json!({"id": "#a", "type": "string"}));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_fragment_under_dollar_defs_declares_an_anchor() {
        let root: Value =
            draft4_root_referring("#a", "$defs", &json!({"id": "#a", "type": "string"}));
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_fragment_beside_a_dollar_id_declares_the_anchor() {
        let root: Value = draft4_root_referring(
            "#a",
            "definitions",
            &json!({"$id": "#b", "id": "#a", "type": "string"}),
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_id_fragment_beside_an_id_declares_no_anchor() {
        let root: Value = draft4_root_referring(
            "#b",
            "definitions",
            &json!({"$id": "#b", "id": "#a", "type": "string"}),
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#b", DEFAULT_BASE_URI, "b"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_pointer_reaches_a_schema_with_a_dollar_id() {
        let root: Value = draft4_root_referring(
            "#/definitions/A",
            "definitions",
            &json!({"$id": "#a", "type": "string"}),
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_defs_pointer_reaches_a_schema_with_a_dollar_id() {
        let root: Value = draft4_root_referring(
            "#/$defs/A",
            "$defs",
            &json!({"$id": "#a", "type": "string"}),
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    /// A draft-4 root `https://example.com/root.json` whose string `B` is reached from inside
    /// definition `A`, which `id_keyword` names `https://example.com/other/a.json` and which
    /// holds its own integer `B`.
    fn draft4_nested_resource(id_keyword: &str) -> Value {
        json!({
            "$schema": DRAFT4,
            "id": "https://example.com/root.json",
            "properties": {"p": {"$ref": "#/definitions/A"}},
            "definitions": {
                "A": {
                    id_keyword: "https://example.com/other/a.json",
                    "allOf": [{"$ref": "#/definitions/B"}],
                    "definitions": {"B": {"type": "integer"}}
                },
                "B": {"type": "string"}
            }
        })
    }

    #[test]
    fn draft4_dollar_id_uri_starts_no_resource() {
        let root: Value = draft4_nested_resource("$id");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": "s"}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_uri_starts_a_resource() {
        let root: Value = draft4_nested_resource("id");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": "s"}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_id_uri_is_not_a_ref_target() {
        let root: Value = json!({
            "$schema": DRAFT4,
            "id": "https://example.com/root.json",
            "properties": {"p": {"$ref": "https://example.com/a.json"}},
            "definitions": {"A": {"$id": "https://example.com/a.json", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![not_retrieved(
            "https://example.com/a.json",
            "/properties/p",
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_uri_is_a_ref_target() {
        let root: Value = json!({
            "$schema": DRAFT4,
            "id": "https://example.com/root.json",
            "properties": {"p": {"$ref": "https://example.com/a.json"}},
            "definitions": {"A": {"id": "https://example.com/a.json", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    /// A draft-4 root `https://example.com/root.json` that refers to `a.json#b`, where resource
    /// `a.json` holds the string schema named `#b` by `id_keyword`.
    fn draft4_anchor_in_nested_resource(id_keyword: &str) -> Value {
        json!({
            "$schema": DRAFT4,
            "id": "https://example.com/root.json",
            "properties": {"p": {"$ref": "a.json#b"}},
            "definitions": {"A": {
                "id": "a.json",
                "definitions": {"B": {id_keyword: "#b", "type": "string"}}
            }}
        })
    }

    #[test]
    fn draft4_id_fragment_declares_an_anchor_in_a_nested_resource() {
        let root: Value = draft4_anchor_in_nested_resource("id");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_id_fragment_declares_no_anchor_in_a_nested_resource() {
        let root: Value = draft4_anchor_in_nested_resource("$id");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Err(no_anchor_from_p(
            "a.json#b",
            "https://example.com/a.json",
            "b",
        ));
        assert_eq!(expected, actual);
    }

    /// A root of draft `schema` whose `p` refers to `#a`, with the string `A` named `#a` by `id`.
    fn root_with_plain_id_anchor(schema: &str) -> Value {
        json!({
            "$schema": schema,
            "properties": {"p": {"$ref": "#a"}},
            "definitions": {"A": {"id": "#a", "type": "string"}}
        })
    }

    #[test]
    fn draft6_id_fragment_declares_no_anchor() {
        let root: Value = root_with_plain_id_anchor("http://json-schema.org/draft-06/schema#");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#a", DEFAULT_BASE_URI, "a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_fragment_declares_no_anchor() {
        let root: Value = root_with_plain_id_anchor("http://json-schema.org/draft-07/schema#");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#a", DEFAULT_BASE_URI, "a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_09_id_fragment_declares_no_anchor() {
        let root: Value = root_with_plain_id_anchor("https://json-schema.org/draft/2019-09/schema");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#a", DEFAULT_BASE_URI, "a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_12_id_fragment_declares_no_anchor() {
        let root: Value = root_with_plain_id_anchor("https://json-schema.org/draft/2020-12/schema");
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(no_anchor_from_p("#a", DEFAULT_BASE_URI, "a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_dollar_id_fragment_declares_an_anchor() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "properties": {"p": {"$ref": "#a"}},
            "definitions": {"A": {"$id": "#a", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_dollar_id_fragment_declares_an_anchor() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {"p": {"$ref": "#a"}},
            "definitions": {"A": {"$id": "#a", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": 1}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_12_id_uri_starts_no_resource() {
        let root: Value = json!({
            "$id": "https://example.com/root.json",
            "properties": {"p": {"$ref": "#/$defs/A"}},
            "$defs": {
                "A": {
                    "id": "https://example.com/other/a.json",
                    "allOf": [{"$ref": "#/$defs/B"}],
                    "$defs": {"B": {"type": "integer"}}
                },
                "B": {"type": "string"}
            }
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!({"p": "s"}));
        let expected: Result<bool, Vec<RegistryError>> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_resource_in_a_2020_root_reads_no_anchor_from_its_dollar_id_fragment() {
        let root: Value = json!({
            "$ref": "x.json#a",
            "$defs": {"x": {
                "$schema": DRAFT4,
                "$id": "x.json",
                "definitions": {"A": {"$id": "#a", "type": "string"}}
            }}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> =
            Err(vec![RegistryError::UnresolvableRef {
                ref_str: "x.json#a".to_string(),
                location: String::new(),
                target: format!("{DEFAULT_BASE_URI}x.json#a"),
                reason: format!("no anchor \"a\" in \"{DEFAULT_BASE_URI}x.json\""),
            }]);
        assert_eq!(expected, actual);
    }

    // --- A percent-encoded anchor in an id ---

    /// A 2020-12 root whose `$ref` is `reference`, embedding a string resource of draft
    /// `schema` whose `id_keyword` is `id`.
    fn encoded_anchor_root(reference: &str, schema: &str, id_keyword: &str, id: &str) -> Value {
        let mut embedded: Value = json!({"$schema": schema, "$id": "x.json", "type": "string"});
        embedded[id_keyword] = json!(id);
        json!({"$ref": reference, "$defs": {"x": embedded}})
    }

    #[test]
    fn draft7_encoded_id_anchor_is_reached_by_a_raw_ref() {
        let root: Value = encoded_anchor_root(
            "x.json#ä",
            "http://json-schema.org/draft-07/schema#",
            "$id",
            "x.json#%C3%A4",
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_raw_id_anchor_is_reached_by_an_encoded_ref() {
        let root: Value = encoded_anchor_root(
            "x.json#%C3%A4",
            "http://json-schema.org/draft-07/schema#",
            "$id",
            "x.json#ä",
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_encoded_id_anchor_is_reached_by_a_raw_ref() {
        let root: Value = encoded_anchor_root(
            "x.json#ä",
            "http://json-schema.org/draft-04/schema#",
            "id",
            "x.json#%C3%A4",
        );
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!("s"));
        let expected: Result<bool, Vec<RegistryError>> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_encoded_fragment_id_anchor_is_reached_by_a_raw_ref() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "allOf": [{"$ref": "#ä"}],
            "definitions": {"s": {"$id": "#%C3%A4", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_percent_in_an_id_anchor_is_one_anchor_name() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "allOf": [{"$ref": "#a%25b"}],
            "definitions": {"s": {"$id": "#a%25b", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        assert_eq!(expected, actual);
    }

    // --- An id fragment that does not percent-decode declares no anchor ---

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";

    /// A root of draft `schema` whose `allOf` references `reference`, with a string subschema
    /// whose `id_keyword` is `#%FF` (which does not decode) and, when `encoded`, a number
    /// subschema whose `id_keyword` is `#%25FF` (which names `%FF`).
    fn undecodable_id_root(
        schema: &str,
        id_keyword: &str,
        reference: &str,
        encoded: bool,
    ) -> Value {
        let mut root: Value = json!({
            "$schema": schema,
            "allOf": [{"$ref": reference}],
            "definitions": {"raw": {id_keyword: "#%FF", "type": "string"}}
        });
        if encoded {
            root["definitions"]["encoded"] = json!({id_keyword: "#%25FF", "type": "number"});
        }
        root
    }

    /// The verdict of each of `instances` against `root`, through `Registry::new`,
    /// `RegistryBuilder::build` and `RegistryBuilder::build_owned`, or each one's build
    /// errors.
    fn verdicts_on_every_build_path(
        root: &Value,
        instances: &[Value],
    ) -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        let schema: Schema = Schema::try_from(root).expect("parse schema");
        let verdicts = |registry: Result<Registry<'_>, RegistryErrors>| {
            let registry: Registry<'_> = registry.map_err(RegistryErrors::into_vec)?;
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
            Ok(instances.iter().map(|i| compiled.is_valid(i)).collect())
        };
        [
            verdicts(Registry::new(&schema)),
            verdicts(Registry::builder().build(&schema)),
            verdicts(Registry::builder().build_owned(schema.clone())),
        ]
    }

    /// [`verdicts_on_every_build_path`] for [`undecodable_id_root`] with both subschemas,
    /// referencing `#%25FF`: it reaches the number subschema, and the two ids do not collide.
    fn undecodable_and_encoded_id_verdicts(
        schema: &str,
        id_keyword: &str,
    ) -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        let root: Value = undecodable_id_root(schema, id_keyword, "#%25FF", true);
        verdicts_on_every_build_path(&root, &[json!(1), json!("s")])
    }

    #[test]
    fn draft4_undecodable_and_encoded_id_anchors_do_not_collide() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [
            Ok(vec![true, false]),
            Ok(vec![true, false]),
            Ok(vec![true, false]),
        ];
        let actual = undecodable_and_encoded_id_verdicts(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_undecodable_and_encoded_id_anchors_do_not_collide() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [
            Ok(vec![true, false]),
            Ok(vec![true, false]),
            Ok(vec![true, false]),
        ];
        let actual = undecodable_and_encoded_id_verdicts(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_undecodable_and_encoded_id_anchors_do_not_collide() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [
            Ok(vec![true, false]),
            Ok(vec![true, false]),
            Ok(vec![true, false]),
        ];
        let actual = undecodable_and_encoded_id_verdicts(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    /// The build errors of [`undecodable_id_root`] with only the `#%FF` subschema, referencing
    /// `#%25FF`, on every build path.
    fn encoded_ref_to_undecodable_id_errors(
        schema: &str,
        id_keyword: &str,
    ) -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        let root: Value = undecodable_id_root(schema, id_keyword, "#%25FF", false);
        verdicts_on_every_build_path(&root, &[json!(1)])
    }

    /// `#%25FF` written in the root's `allOf` does not resolve.
    fn unresolvable_encoded_ref() -> Result<Vec<bool>, Vec<RegistryError>> {
        Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#%25FF".to_string(),
            location: "/allOf/0".to_string(),
            target: "json-schema:///#%25FF".to_string(),
            reason: "no anchor \"%FF\" in \"json-schema:///\"".to_string(),
        }])
    }

    #[test]
    fn draft4_encoded_ref_does_not_reach_an_undecodable_id() {
        let expected = [
            unresolvable_encoded_ref(),
            unresolvable_encoded_ref(),
            unresolvable_encoded_ref(),
        ];
        let actual = encoded_ref_to_undecodable_id_errors(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_encoded_ref_does_not_reach_an_undecodable_id() {
        let expected = [
            unresolvable_encoded_ref(),
            unresolvable_encoded_ref(),
            unresolvable_encoded_ref(),
        ];
        let actual = encoded_ref_to_undecodable_id_errors(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_ref_does_not_reach_an_undecodable_id() {
        let expected = [
            unresolvable_encoded_ref(),
            unresolvable_encoded_ref(),
            unresolvable_encoded_ref(),
        ];
        let actual = encoded_ref_to_undecodable_id_errors(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    /// The pointer the entry `json-schema:///#%25FF` resolves to in a root of draft `schema`
    /// with a subschema whose `id_keyword` is `#%FF`, or the build errors.
    fn encoded_entry_to_undecodable_id(
        schema: &str,
        id_keyword: &str,
    ) -> Result<Vec<String>, Vec<RegistryError>> {
        let root: JsonSchema = parse(&json!({
            "$schema": schema,
            "definitions": {"raw": {id_keyword: "#%FF", "type": "string"}}
        }));
        entry_pointer(&root, "json-schema:///#%25FF")
    }

    /// The entry `json-schema:///#%25FF` does not resolve.
    fn unresolvable_encoded_entry() -> Result<Vec<String>, Vec<RegistryError>> {
        Err(vec![RegistryError::UnresolvableRef {
            ref_str: "json-schema:///#%25FF".to_string(),
            location: String::new(),
            target: "json-schema:///#%25FF".to_string(),
            reason: "no anchor \"%FF\" in \"json-schema:///\"".to_string(),
        }])
    }

    #[test]
    fn draft4_encoded_entry_does_not_reach_an_undecodable_id() {
        let expected = unresolvable_encoded_entry();
        let actual = encoded_entry_to_undecodable_id(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_encoded_entry_does_not_reach_an_undecodable_id() {
        let expected = unresolvable_encoded_entry();
        let actual = encoded_entry_to_undecodable_id(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_entry_does_not_reach_an_undecodable_id() {
        let expected = unresolvable_encoded_entry();
        let actual = encoded_entry_to_undecodable_id(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_entry_reaches_an_encoded_id() {
        let root: JsonSchema = parse(&json!({
            "$schema": DRAFT7,
            "definitions": {"encoded": {"$id": "#%25FF", "type": "number"}}
        }));
        let expected: Result<Vec<String>, Vec<RegistryError>> =
            Ok(vec!["definitions".to_string(), "encoded".to_string()]);
        let actual = entry_pointer(&root, "json-schema:///#%25FF");
        assert_eq!(expected, actual);
    }

    /// Whether `1` is valid against a 2020-12 root that references `x.json#%25FF`, embedding a
    /// string resource of draft `schema` whose `id_keyword` is `x.json#%FF` (read in that
    /// resource's own draft), or the build errors.
    fn encoded_ref_to_embedded_undecodable_id(
        schema: &str,
        id_keyword: &str,
    ) -> Result<bool, Vec<RegistryError>> {
        let root: Value = encoded_anchor_root("x.json#%25FF", schema, id_keyword, "x.json#%FF");
        is_valid_alone(&root, &json!(1))
    }

    /// `x.json#%25FF` written as the root `$ref` does not resolve.
    fn unresolvable_embedded_ref() -> Result<bool, Vec<RegistryError>> {
        Err(vec![RegistryError::UnresolvableRef {
            ref_str: "x.json#%25FF".to_string(),
            location: String::new(),
            target: "json-schema:///x.json#%25FF".to_string(),
            reason: "no anchor \"%FF\" in \"json-schema:///x.json\"".to_string(),
        }])
    }

    #[test]
    fn draft4_encoded_ref_does_not_reach_an_embedded_undecodable_id() {
        let expected = unresolvable_embedded_ref();
        let actual = encoded_ref_to_embedded_undecodable_id(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_encoded_ref_does_not_reach_an_embedded_undecodable_id() {
        let expected = unresolvable_embedded_ref();
        let actual = encoded_ref_to_embedded_undecodable_id(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_ref_does_not_reach_an_embedded_undecodable_id() {
        let expected = unresolvable_embedded_ref();
        let actual = encoded_ref_to_embedded_undecodable_id(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_with_a_bad_resource_part_declares_no_anchor() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "allOf": [{"$ref": "#a"}],
            "definitions": {"raw": {"$id": "x%zz.json#a", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![
            RegistryError::InvalidUri {
                value: "x%zz.json#a".to_string(),
                reason: "invalid percent-encoded octet at index 1".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#a".to_string(),
                location: "/allOf/0".to_string(),
                target: "json-schema:///#a".to_string(),
                reason: "no anchor \"a\" in \"json-schema:///\"".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_stray_percent_id_is_invalid_and_declares_no_anchor() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "allOf": [{"$ref": "#a%25zz"}],
            "definitions": {"raw": {"$id": "#a%zz", "type": "string"}}
        });
        let actual: Result<bool, Vec<RegistryError>> = is_valid_alone(&root, &json!(1));
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![
            RegistryError::InvalidUri {
                value: "#a%zz".to_string(),
                reason: BAD_ESCAPE_AT_2.to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#a%25zz".to_string(),
                location: "/allOf/0".to_string(),
                target: "json-schema:///#a%25zz".to_string(),
                reason: "no anchor \"a%zz\" in \"json-schema:///\"".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    // --- An id fragment that is not URI syntax is an invalid URI ---

    const DRAFT2019: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT2020: &str = "https://json-schema.org/draft/2020-12/schema";
    /// Why `#a%zz` (and `x.json#a%zz` at index 8) is not a URI reference.
    const BAD_ESCAPE_AT_2: &str = "invalid percent-encoded octet at index 2";
    const BAD_ESCAPE_AT_8: &str = "invalid percent-encoded octet at index 8";
    /// Why `#a b` (and `x.json#a b` at index 8) is not a URI reference.
    const SPACE_AT_2: &str = "unexpected character at index 2";
    const SPACE_AT_8: &str = "unexpected character at index 8";

    /// The `InvalidUri` error for the id `value`, on every build path.
    fn invalid_id_on_every_build_path(
        value: &str,
        reason: &str,
    ) -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        let error = || {
            Err(vec![RegistryError::InvalidUri {
                value: value.to_string(),
                reason: reason.to_string(),
            }])
        };
        [error(), error(), error()]
    }

    /// A root of draft `schema` with a string subschema whose `id_keyword` is `id`.
    fn subschema_id_root(schema: &str, id_keyword: &str, id: &str) -> Value {
        json!({
            "$schema": schema,
            "definitions": {"a": {id_keyword: id, "type": "string"}}
        })
    }

    /// [`verdicts_on_every_build_path`] for [`subschema_id_root`], with the instance `1`.
    fn subschema_id_verdicts(
        schema: &str,
        id_keyword: &str,
        id: &str,
    ) -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        verdicts_on_every_build_path(&subschema_id_root(schema, id_keyword, id), &[json!(1)])
    }

    #[test]
    fn draft4_id_fragment_with_a_bad_escape_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("#a%zz", BAD_ESCAPE_AT_2);
        let actual = subschema_id_verdicts(DRAFT4, "id", "#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_fragment_with_a_space_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("x.json#a b", SPACE_AT_8);
        let actual = subschema_id_verdicts(DRAFT4, "id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_id_fragment_with_a_space_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("#a b", SPACE_AT_2);
        let actual = subschema_id_verdicts(DRAFT6, "$id", "#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_id_fragment_with_a_bad_escape_after_a_path_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("x.json#a%zz", BAD_ESCAPE_AT_8);
        let actual = subschema_id_verdicts(DRAFT6, "$id", "x.json#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_fragment_with_a_bad_escape_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("#a%zz", BAD_ESCAPE_AT_2);
        let actual = subschema_id_verdicts(DRAFT7, "$id", "#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_fragment_with_a_space_after_a_path_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("x.json#a b", SPACE_AT_8);
        let actual = subschema_id_verdicts(DRAFT7, "$id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_with_a_second_hash_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("#a#b", SPACE_AT_2);
        let actual = subschema_id_verdicts(DRAFT7, "$id", "#a#b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_id_fragment_with_a_bad_escape_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("#a%zz", BAD_ESCAPE_AT_2);
        let actual = subschema_id_verdicts(DRAFT2019, "$id", "#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_id_fragment_with_a_space_after_a_path_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("x.json#a b", SPACE_AT_8);
        let actual = subschema_id_verdicts(DRAFT2019, "$id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_id_fragment_with_a_space_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("#a b", SPACE_AT_2);
        let actual = subschema_id_verdicts(DRAFT2020, "$id", "#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_id_fragment_with_a_bad_escape_after_a_path_is_an_invalid_uri() {
        let expected = invalid_id_on_every_build_path("x.json#a%zz", BAD_ESCAPE_AT_8);
        let actual = subschema_id_verdicts(DRAFT2020, "$id", "x.json#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_root_id_fragment_with_a_space_is_an_invalid_uri() {
        let root: Value = json!({"$schema": DRAFT2020, "$id": "https://example.com/r.json#a b"});
        let expected = invalid_id_on_every_build_path(
            "https://example.com/r.json#a b",
            "unexpected character at index 28",
        );
        let actual = verdicts_on_every_build_path(&root, &[json!(1)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_entry_with_an_id_fragment_with_a_space_is_an_invalid_uri() {
        let root: JsonSchema = parse(&subschema_id_root(DRAFT7, "$id", "#a b"));
        let expected: Result<Vec<String>, Vec<RegistryError>> =
            Err(vec![RegistryError::InvalidUri {
                value: "#a b".to_string(),
                reason: SPACE_AT_2.to_string(),
            }]);
        let actual = entry_pointer(&root, "json-schema:///#/definitions/a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_entry_with_an_id_fragment_with_a_bad_escape_is_an_invalid_uri() {
        let root: JsonSchema = parse(&subschema_id_root(DRAFT2020, "$id", "#a%zz"));
        let expected: Result<Vec<String>, Vec<RegistryError>> =
            Err(vec![RegistryError::InvalidUri {
                value: "#a%zz".to_string(),
                reason: BAD_ESCAPE_AT_2.to_string(),
            }]);
        let actual = entry_pointer(&root, "json-schema:///#/definitions/a");
        assert_eq!(expected, actual);
    }

    // The opposites: a fragment that is URI (IRI) syntax builds.

    #[test]
    fn draft7_non_ascii_and_encoded_id_fragments_build() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "allOf": [{"$ref": "#ä"}, {"$ref": "#a%20b"}],
            "definitions": {
                "raw": {"$id": "#ä", "type": "string"},
                "encoded": {"$id": "#a%20b", "minLength": 2}
            }
        });
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [
            Ok(vec![false, true, false]),
            Ok(vec![false, true, false]),
            Ok(vec![false, true, false]),
        ];
        let actual = verdicts_on_every_build_path(&root, &[json!(1), json!("ab"), json!("a")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_non_ascii_and_undecodable_id_fragments_build() {
        let root: Value = json!({
            "$schema": DRAFT2020,
            "$defs": {
                "raw": {"$id": "#ä", "type": "string"},
                "undecodable": {"$id": "x.json#%FF", "type": "string"}
            }
        });
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] =
            [Ok(vec![true]), Ok(vec![true]), Ok(vec![true])];
        let actual = verdicts_on_every_build_path(&root, &[json!(1)]);
        assert_eq!(expected, actual);
    }

    // An id beside `$ref` in drafts 4 to 7 is ignored, so it is not checked either.

    /// A root of draft `schema` whose `allOf` holds a `$ref` to a string subschema beside the
    /// `id_keyword` `id`.
    fn id_beside_ref_root(schema: &str, id_keyword: &str, id: &str) -> Value {
        json!({
            "$schema": schema,
            "allOf": [{id_keyword: id, "$ref": "#/definitions/s"}],
            "definitions": {"s": {"type": "string"}}
        })
    }

    #[test]
    fn draft4_id_fragment_with_a_space_beside_ref_is_ignored() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] =
            [Ok(vec![false]), Ok(vec![false]), Ok(vec![false])];
        let actual =
            verdicts_on_every_build_path(&id_beside_ref_root(DRAFT4, "id", "#a b"), &[json!(1)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_id_fragment_with_a_bad_escape_beside_ref_is_ignored() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] =
            [Ok(vec![false]), Ok(vec![false]), Ok(vec![false])];
        let actual = verdicts_on_every_build_path(
            &id_beside_ref_root(DRAFT6, "$id", "x.json#a%zz"),
            &[json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_fragment_with_a_space_beside_ref_is_ignored() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] =
            [Ok(vec![false]), Ok(vec![false]), Ok(vec![false])];
        let actual =
            verdicts_on_every_build_path(&id_beside_ref_root(DRAFT7, "$id", "#a b"), &[json!(1)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_bad_resource_part_beside_ref_is_ignored() {
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] =
            [Ok(vec![false]), Ok(vec![false]), Ok(vec![false])];
        let actual = verdicts_on_every_build_path(
            &id_beside_ref_root(DRAFT7, "$id", "x%zz.json#a"),
            &[json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_id_fragment_with_a_space_beside_ref_is_an_invalid_uri() {
        let root: Value = json!({
            "$schema": DRAFT2020,
            "allOf": [{"$id": "#a b", "$ref": "#/$defs/s"}],
            "$defs": {"s": {"type": "string"}}
        });
        let expected = invalid_id_on_every_build_path("#a b", SPACE_AT_2);
        let actual = verdicts_on_every_build_path(&root, &[json!(1)]);
        assert_eq!(expected, actual);
    }

    // A draft 4–7 resource inside a 2020-12 root.

    /// Whether `1` is valid against a 2020-12 root that references `#/$defs/x`, a string
    /// resource of draft `schema` with `"$id": "x.json"` and the `id_keyword` `id`, or the
    /// build errors.
    fn embedded_id_verdict(
        schema: &str,
        id_keyword: &str,
        id: &str,
    ) -> Result<bool, Vec<RegistryError>> {
        is_valid_alone(
            &encoded_anchor_root("#/$defs/x", schema, id_keyword, id),
            &json!(1),
        )
    }

    #[test]
    fn draft4_resource_in_a_2020_root_with_an_own_id_fragment_with_a_space_is_an_invalid_uri() {
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "x.json#a b".to_string(),
            reason: SPACE_AT_8.to_string(),
        }]);
        let actual = embedded_id_verdict(DRAFT4, "id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_resource_in_a_2020_root_with_an_own_id_of_another_resource_with_a_bad_escape_is_an_invalid_uri()
     {
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "y.json#a%zz".to_string(),
            reason: BAD_ESCAPE_AT_8.to_string(),
        }]);
        let actual = embedded_id_verdict(DRAFT4, "id", "y.json#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_resource_in_a_2020_root_with_a_non_ascii_own_id_fragment_builds() {
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        let actual = embedded_id_verdict(DRAFT4, "id", "x.json#ä");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_resource_in_a_2020_root_with_an_id_fragment_with_a_bad_escape_is_an_invalid_uri() {
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "x.json#a%zz".to_string(),
            reason: BAD_ESCAPE_AT_8.to_string(),
        }]);
        let actual = embedded_id_verdict(DRAFT6, "$id", "x.json#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_resource_in_a_2020_root_with_an_id_fragment_with_a_space_is_an_invalid_uri() {
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "x.json#a b".to_string(),
            reason: SPACE_AT_8.to_string(),
        }]);
        let actual = embedded_id_verdict(DRAFT7, "$id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_resource_in_a_2020_root_ignores_its_own_id_beside_ref() {
        let root: Value = json!({
            "$ref": "#/$defs/x",
            "$defs": {"x": {
                "$schema": DRAFT4,
                "$id": "x.json",
                "id": "x.json#a b",
                "$ref": "#/definitions/s",
                "definitions": {"s": {"type": "string"}}
            }}
        });
        let expected: Result<bool, Vec<RegistryError>> = Ok(false);
        let actual = is_valid_alone(&root, &json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_resource_in_a_2020_root_checks_its_id_beside_ref_as_the_root_reads_it() {
        let root: Value = json!({
            "$ref": "#/$defs/x",
            "$defs": {"x": {
                "$schema": DRAFT7,
                "$id": "x.json#a b",
                "$ref": "#/$defs/s"
            }, "s": {"type": "string"}}
        });
        let expected: Result<bool, Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "x.json#a b".to_string(),
            reason: SPACE_AT_8.to_string(),
        }]);
        let actual = is_valid_alone(&root, &json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn id_anchor_name_decodes_the_fragment_and_drops_one_that_does_not_decode() {
        let expected: [Option<&str>; 7] = [
            Some("ä"),
            Some("a%b"),
            Some("plain"),
            Some("%FF"),
            None,
            None,
            None,
        ];
        let actual: [Option<String>; 7] =
            ["%C3%A4", "a%25b", "plain", "%25FF", "%FF", "a%zz", "a%"]
                .map(|fragment| super::id_anchor_name(fragment).map(std::borrow::Cow::into_owned));
        assert_eq!(expected, actual.each_ref().map(Option::as_deref));
    }

    // --- An id naming its enclosing resource with a plain-name fragment ---

    const X_JSON: &str = "https://example.com/x.json";

    /// A draft `schema` root named `x.json` (by `id_keyword`) whose `allOf` references
    /// `reference`, with a string subschema at `/definitions/h` whose id is `h_id`.
    fn enclosing_fragment_id_root(
        schema: &str,
        id_keyword: &str,
        h_id: &str,
        reference: &str,
    ) -> Value {
        json!({
            "$schema": schema,
            id_keyword: X_JSON,
            "allOf": [{"$ref": reference}],
            "definitions": {"h": {id_keyword: h_id, "type": "string"}}
        })
    }

    /// The verdicts on `1` and `"s"` of [`enclosing_fragment_id_root`], on every build path.
    fn enclosing_fragment_id_verdicts(
        schema: &str,
        id_keyword: &str,
        h_id: &str,
        reference: &str,
    ) -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        let root: Value = enclosing_fragment_id_root(schema, id_keyword, h_id, reference);
        verdicts_on_every_build_path(&root, &[json!(1), json!("s")])
    }

    /// `1` fails and `"s"` passes, on every build path: the reference reached `h`.
    fn reaches_h() -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        [
            Ok(vec![false, true]),
            Ok(vec![false, true]),
            Ok(vec![false, true]),
        ]
    }

    #[test]
    fn draft4_absolute_id_with_fragment_in_its_own_resource_is_an_anchor() {
        let actual = enclosing_fragment_id_verdicts(
            DRAFT4,
            "id",
            "https://example.com/x.json#a",
            "https://example.com/x.json#a",
        );
        assert_eq!(reaches_h(), actual);
    }

    #[test]
    fn draft6_absolute_id_with_fragment_in_its_own_resource_is_an_anchor() {
        let actual = enclosing_fragment_id_verdicts(
            DRAFT6,
            "$id",
            "https://example.com/x.json#a",
            "https://example.com/x.json#a",
        );
        assert_eq!(reaches_h(), actual);
    }

    #[test]
    fn draft7_absolute_id_with_fragment_in_its_own_resource_is_an_anchor() {
        let actual = enclosing_fragment_id_verdicts(
            DRAFT7,
            "$id",
            "https://example.com/x.json#a",
            "https://example.com/x.json#a",
        );
        assert_eq!(reaches_h(), actual);
    }

    #[test]
    fn draft7_relative_id_with_fragment_in_its_own_resource_is_an_anchor() {
        let actual = enclosing_fragment_id_verdicts(DRAFT7, "$id", "x.json#a", "x.json#a");
        assert_eq!(reaches_h(), actual);
    }

    #[test]
    fn draft7_id_with_fragment_in_its_own_resource_is_reached_by_the_fragment_alone() {
        let actual = enclosing_fragment_id_verdicts(DRAFT7, "$id", "x.json#a", "#a");
        assert_eq!(reaches_h(), actual);
    }

    #[test]
    fn draft4_id_with_fragment_in_its_own_resource_is_reached_by_the_fragment_alone() {
        let actual = enclosing_fragment_id_verdicts(DRAFT4, "id", "x.json#a", "#a");
        assert_eq!(reaches_h(), actual);
    }

    #[test]
    fn draft7_id_with_fragment_in_its_own_resource_is_reached_by_its_pointer() {
        let actual =
            enclosing_fragment_id_verdicts(DRAFT7, "$id", "x.json#a", "x.json#/definitions/h");
        assert_eq!(reaches_h(), actual);
    }

    /// The base URI below `x.json#a` stays `x.json`: a JSON Pointer `$ref` inside it walks from
    /// the root of `x.json`, not from `h`.
    #[test]
    fn draft7_id_with_fragment_in_its_own_resource_keeps_the_base_uri() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$id": X_JSON,
            "allOf": [{"$ref": "#/definitions/h"}],
            "definitions": {
                "h": {"$id": "x.json#a", "allOf": [{"$ref": "#/definitions/n"}]},
                "n": {"type": "number"}
            }
        });
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [
            Ok(vec![true, false]),
            Ok(vec![true, false]),
            Ok(vec![true, false]),
        ];
        let actual = verdicts_on_every_build_path(&root, &[json!(1), json!("s")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_with_fragment_and_the_same_fragment_only_id_are_a_duplicate_anchor() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$id": X_JSON,
            "definitions": {"h": {"$id": "x.json#a"}, "k": {"$id": "#a"}}
        });
        let error = || {
            Err(vec![RegistryError::DuplicateAnchor {
                uri: X_JSON.to_string(),
                anchor: "a".to_string(),
                first: "/definitions/h".to_string(),
                second: "/definitions/k".to_string(),
            }])
        };
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [error(), error(), error()];
        let actual = verdicts_on_every_build_path(&root, &[json!(1)]);
        assert_eq!(expected, actual);
    }

    /// The `DuplicateId` error for `x.json` declared again at `/definitions/h`, on every build
    /// path.
    fn x_json_declared_again_at_h() -> [Result<Vec<bool>, Vec<RegistryError>>; 3] {
        let error = || {
            Err(vec![RegistryError::DuplicateId {
                uri: X_JSON.to_string(),
                first: String::new(),
                second: "/definitions/h".to_string(),
            }])
        };
        [error(), error(), error()]
    }

    /// An empty fragment names the resource itself: a second `x.json`.
    #[test]
    fn draft7_id_with_empty_fragment_in_its_own_resource_is_a_duplicate_id() {
        let actual = enclosing_fragment_id_verdicts(DRAFT7, "$id", "x.json#", "x.json#");
        assert_eq!(x_json_declared_again_at_h(), actual);
    }

    /// From 2019-09 an id fragment names no anchor (`$anchor` does): the id names `x.json`.
    #[test]
    fn draft2019_id_with_fragment_in_its_own_resource_is_a_duplicate_id() {
        let actual = enclosing_fragment_id_verdicts(DRAFT2019, "$id", "x.json#a", "x.json");
        assert_eq!(x_json_declared_again_at_h(), actual);
    }

    #[test]
    fn draft2020_id_with_fragment_in_its_own_resource_is_a_duplicate_id() {
        let actual = enclosing_fragment_id_verdicts(DRAFT2020, "$id", "x.json#a", "x.json");
        assert_eq!(x_json_declared_again_at_h(), actual);
    }

    /// A subschema whose own `$schema` names another draft opens an embedded resource, as the
    /// parser reads it: its id still names a second `x.json`.
    #[test]
    fn draft7_id_with_fragment_and_another_drafts_schema_in_its_own_resource_is_a_duplicate_id() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$id": X_JSON,
            "definitions": {"h": {"$schema": DRAFT6, "$id": "x.json#a"}}
        });
        let actual = verdicts_on_every_build_path(&root, &[json!(1), json!("s")]);
        assert_eq!(x_json_declared_again_at_h(), actual);
    }

    /// `x.json#a` inside `sub.json`, itself inside `x.json`, names an ancestor resource, not the
    /// enclosing one: it opens a second `x.json`.
    #[test]
    fn draft7_id_with_fragment_of_an_ancestor_resource_is_a_duplicate_id() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$id": X_JSON,
            "definitions": {
                "s": {"$id": "sub.json", "definitions": {"h": {"$id": "x.json#a"}}}
            }
        });
        let error = || {
            Err(vec![RegistryError::DuplicateId {
                uri: X_JSON.to_string(),
                first: String::new(),
                second: "/definitions/s/definitions/h".to_string(),
            }])
        };
        let expected: [Result<Vec<bool>, Vec<RegistryError>>; 3] = [error(), error(), error()];
        let actual = verdicts_on_every_build_path(&root, &[json!(1)]);
        assert_eq!(expected, actual);
    }

    /// An id fragment of another resource still opens that resource, named by the fragment.
    #[test]
    fn draft7_id_with_fragment_of_another_resource_opens_it() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$id": X_JSON,
            "allOf": [{"$ref": "y.json#a"}],
            "definitions": {"h": {"$id": "y.json#a", "type": "string"}}
        });
        let actual = verdicts_on_every_build_path(&root, &[json!(1), json!("s")]);
        assert_eq!(reaches_h(), actual);
    }

    // --- A keyword the registry reads holds a value of the wrong type ---

    /// The build errors of a registry for `schema` read with serde's `Deserialize`, which keeps
    /// a wrong-typed keyword value as written.
    fn serde_build_error(schema: &Value) -> Result<(), Vec<RegistryError>> {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("serde read");
        Registry::new(&schema)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec)
    }

    fn wrong_value(location: &str, keyword: &str, expected: &'static str) -> RegistryError {
        RegistryError::InvalidKeywordValue {
            location: location.to_string(),
            keyword: keyword.to_string(),
            expected,
        }
    }

    #[test]
    fn non_string_id_is_a_build_error() {
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![wrong_value("", "$id", "a string")]);
        let actual = serde_build_error(&json!({"$id": 5}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_string_id_in_a_raw_subschema_is_a_build_error() {
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![wrong_value("/not/properties/a", "$id", "a string")]);
        let actual = serde_build_error(&json!({"not": {"properties": {"a": {"$id": [1]}}}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_string_id_beside_a_draft7_ref_is_a_build_error() {
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![wrong_value("/definitions/a", "$id", "a string")]);
        let actual = serde_build_error(&json!({
            "$schema": DRAFT7,
            "definitions": {"a": {"$ref": "#", "$id": 5}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_non_string_id_is_a_build_error() {
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![wrong_value("/definitions/a", "id", "a string")]);
        let actual = serde_build_error(&json!({
            "$schema": DRAFT4,
            "definitions": {"a": {"id": 5}}
        }));
        assert_eq!(expected, actual);
    }

    /// Draft 4's identifier is `id`: its `$id` is an unknown keyword, and `id` from draft 6 on.
    #[test]
    fn non_string_id_keyword_of_another_draft_is_not_read() {
        let expected: [Result<(), Vec<RegistryError>>; 2] = [Ok(()), Ok(())];
        let actual: [Result<(), Vec<RegistryError>>; 2] = [
            serde_build_error(&json!({"$schema": DRAFT4, "$id": 5})),
            serde_build_error(&json!({"$schema": DRAFT7, "id": 5})),
        ];
        assert_eq!(expected, actual);
    }

    /// Each keyword the registry reads, in a draft defining it, with a wrong-typed value under
    /// `not`.
    #[test]
    fn every_read_keyword_with_a_wrong_value_is_a_build_error() {
        let cases: [(&str, &str, Value, &'static str); 8] = [
            (DRAFT2020, "$schema", json!(5), "a string"),
            (DRAFT2020, "$anchor", json!(5), "a string"),
            (DRAFT2020, "$dynamicAnchor", json!(null), "a string"),
            (DRAFT2020, "$ref", json!(5), "a string"),
            (DRAFT2020, "$dynamicRef", json!({}), "a string"),
            (DRAFT2019, "$recursiveAnchor", json!("x"), "a boolean"),
            (DRAFT2019, "$recursiveRef", json!(5), "a string"),
            (DRAFT6, "$ref", json!(true), "a string"),
        ];
        let expected: Vec<Result<(), Vec<RegistryError>>> = cases
            .iter()
            .map(|(_, keyword, _, shape)| Err(vec![wrong_value("/not", keyword, shape)]))
            .collect();
        let actual: Vec<Result<(), Vec<RegistryError>>> = cases
            .iter()
            .map(|(draft, keyword, value, _)| {
                serde_build_error(&json!({"$schema": draft, "not": {*keyword: value}}))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A keyword a draft does not define is an unknown keyword there, whatever its value.
    #[test]
    fn read_keyword_of_a_later_draft_with_a_wrong_value_is_not_read() {
        let expected: [Result<(), Vec<RegistryError>>; 3] = [Ok(()), Ok(()), Ok(())];
        let actual: [Result<(), Vec<RegistryError>>; 3] = [
            serde_build_error(&json!({"$schema": DRAFT7, "not": {"$anchor": 5}})),
            serde_build_error(&json!({"$schema": DRAFT2019, "not": {"$dynamicRef": 5}})),
            serde_build_error(&json!({"$schema": DRAFT2020, "not": {"$recursiveAnchor": 5}})),
        ];
        assert_eq!(expected, actual);
    }

    /// A value under an unknown keyword may be data, not a schema.
    #[test]
    fn wrong_id_under_an_unknown_keyword_is_not_read() {
        let expected: Result<(), Vec<RegistryError>> = Ok(());
        let actual = serde_build_error(&json!({"x-data": {"$id": 5, "type": "object"}}));
        assert_eq!(expected, actual);
    }

    /// `$defs` is no draft 7 keyword, and draft 4 has neither `$defs` nor `$id`: an object under
    /// it is data, even where the typed model reads it into a schema field.
    #[test]
    fn wrong_id_under_a_keyword_the_draft_does_not_define_is_not_read() {
        let expected: [Result<(), Vec<RegistryError>>; 3] = [Ok(()), Ok(()), Ok(())];
        let actual: [Result<(), Vec<RegistryError>>; 3] = [
            serde_build_error(&json!({"$schema": DRAFT7, "$defs": {"a": {"$ref": 5}}})),
            serde_build_error(&json!({"$schema": DRAFT7, "$defs": {"a": {"$id": 5}}})),
            serde_build_error(&json!({"$schema": DRAFT4, "$defs": {"a": {"id": 5}}})),
        ];
        assert_eq!(expected, actual);
    }

    /// Everything under a data position is data, schema keywords included.
    #[test]
    fn wrong_id_nested_under_a_keyword_the_draft_does_not_define_is_not_read() {
        let expected: Result<(), Vec<RegistryError>> = Ok(());
        let actual = serde_build_error(&json!({
            "$schema": DRAFT7,
            "$defs": {"a": {"properties": {"b": {"allOf": [{"$id": 5}]}}}}
        }));
        assert_eq!(expected, actual);
    }

    /// The parse path reads the draft 7 `$defs` value as data too.
    #[test]
    fn draft7_defs_with_a_wrong_ref_parses() {
        let expected: bool = true;
        let actual: bool =
            Schema::try_from(&json!({"$schema": DRAFT7, "$defs": {"a": {"$ref": 5}}}))
                .is_ok_and(|schema| Registry::new(&schema).is_ok());
        assert_eq!(expected, actual);
    }

    /// The same keyword in a draft that defines it is read.
    #[test]
    fn wrong_id_under_defs_in_draft2020_is_a_build_error() {
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![wrong_value("/$defs/a", "$ref", "a string")]);
        let actual = serde_build_error(&json!({"$schema": DRAFT2020, "$defs": {"a": {"$ref": 5}}}));
        assert_eq!(expected, actual);
    }

    /// The build errors of a registry for `schema`, read with serde, whose `$schema` is a custom
    /// 2020-12 metaschema with only the core and validation vocabularies.
    fn core_validation_build_error(schema: &Value) -> Result<(), Vec<RegistryError>> {
        let schema: Schema = serde_json::from_value(schema.clone()).expect("serde read");
        let vocabulary: Value = json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/validation": true
        });
        Registry::builder()
            .document("https://example.com/meta", custom_metaschema(&vocabulary))
            .build(&schema)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec)
    }

    /// Without the applicator vocabulary, `properties` and `allOf` are unknown keywords: their
    /// objects are data.
    #[test]
    fn wrong_id_under_an_applicator_out_of_force_is_not_read() {
        let expected: [Result<(), Vec<RegistryError>>; 2] = [Ok(()), Ok(())];
        let actual: [Result<(), Vec<RegistryError>>; 2] = [
            core_validation_build_error(&json!({
                "$schema": "https://example.com/meta",
                "properties": {"a": {"$ref": 5}}
            })),
            core_validation_build_error(&json!({
                "$schema": "https://example.com/meta",
                "allOf": [{"$id": 5}]
            })),
        ];
        assert_eq!(expected, actual);
    }

    /// `$defs` is core: in force under the same metaschema.
    #[test]
    fn wrong_id_under_defs_without_the_applicator_is_a_build_error() {
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![wrong_value("/$defs/a", "$id", "a string")]);
        let actual = core_validation_build_error(&json!({
            "$schema": "https://example.com/meta",
            "$defs": {"a": {"$id": 5}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_keyword_value_displays_its_location_and_shape() {
        let expected: [String; 2] = [
            "the value of \"$id\" at root must be a string".to_string(),
            "the value of \"$anchor\" at /not must be a string".to_string(),
        ];
        let actual: [String; 2] = [
            wrong_value("", "$id", "a string").to_string(),
            wrong_value("/not", "$anchor", "a string").to_string(),
        ];
        assert_eq!(expected, actual);
    }

    // --- Metaschemas and dialects ---

    fn embedded_metaschema_ref() -> JsonSchema {
        parse(&json!({"$ref": "https://json-schema.org/draft/2020-12/schema"}))
    }

    #[test]
    fn embedded_metaschema_rejects_negative_min_length() {
        let schema: JsonSchema = embedded_metaschema_ref();
        let actual: ValidationResult = validate_default(&schema, &json!({"minLength": -1}));
        let expected: ValidationResult = Err(vec![ValidationError::new(ValidationErrorKind::BelowMinimum { minimum: 0.into(), actual: (-1).into() }, JsonPointer::root().push("minLength"), kl("/$ref/allOf/3/$ref/properties/minLength/$ref/$ref/minimum")).with_absolute_keyword_location("https://json-schema.org/draft/2020-12/meta/validation#/$defs/nonNegativeInteger/minimum")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn embedded_metaschema_accepts_positive_min_length() {
        let schema: JsonSchema = embedded_metaschema_ref();
        let actual: ValidationResult = validate_default(&schema, &json!({"minLength": 1}));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    /// A 2020-12 metaschema at `https://example.com/meta` with the given `$vocabulary`.
    fn custom_metaschema(vocabulary: &Value) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/meta",
            "$vocabulary": vocabulary
        })
    }

    fn core_applicator_vocabulary() -> Value {
        json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        })
    }

    fn custom_meta_root() -> JsonSchema {
        parse(&json!({"$schema": "https://example.com/meta", "minimum": 5}))
    }

    #[test]
    fn custom_metaschema_vocabulary_sets_root_dialect() {
        let root: JsonSchema = custom_meta_root();
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&core_applicator_vocabulary()),
            )
            .build(&root)
            .expect("build registry");
        let actual: Dialect = registry.dialect(registry.root_scope());
        let expected: Dialect = Dialect {
            active_vocabularies: [VocabularyKind::Core, VocabularyKind::Applicator]
                .into_iter()
                .collect::<VocabularySet>(),
            ..Dialect::for_spec_version(SpecVersion::Draft202012)
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_without_validation_vocabulary_ignores_minimum() {
        let root: JsonSchema = custom_meta_root();
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&core_applicator_vocabulary()),
            )
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_without_meta_data_vocabulary_takes_any_title() {
        let root: JsonSchema = parse(&json!({"$schema": "https://example.com/meta", "title": 5}));
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&core_applicator_vocabulary()),
            )
            .build(&root)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_vocabulary_always_includes_core() {
        let root: JsonSchema = custom_meta_root();
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&json!({
                    "https://json-schema.org/draft/2020-12/vocab/validation": true
                })),
            )
            .build(&root)
            .expect("build registry");
        let actual: Dialect = registry.dialect(registry.root_scope());
        let expected: Dialect = Dialect {
            active_vocabularies: [VocabularyKind::Core, VocabularyKind::Validation]
                .into_iter()
                .collect::<VocabularySet>(),
            ..Dialect::for_spec_version(SpecVersion::Draft202012)
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_format_assertion_vocabulary_asserts_format() {
        let root: JsonSchema = custom_meta_root();
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&json!({
                    "https://json-schema.org/draft/2020-12/vocab/core": true,
                    "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
                })),
            )
            .build(&root)
            .expect("build registry");
        let actual: Dialect = registry.dialect(registry.root_scope());
        let expected: Dialect = Dialect {
            active_vocabularies: [VocabularyKind::Core, VocabularyKind::FormatAssertion]
                .into_iter()
                .collect::<VocabularySet>(),
            format_mode: FormatMode::Assertion,
            ..Dialect::for_spec_version(SpecVersion::Draft202012)
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_requiring_unknown_vocabulary_is_a_build_error() {
        let root: JsonSchema = custom_meta_root();
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&json!({
                    "https://json-schema.org/draft/2020-12/vocab/core": true,
                    "https://example.com/vocab/x": true
                })),
            )
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> =
            Err(vec![RegistryError::UnsupportedVocabulary {
                metaschema: "https://example.com/meta".to_string(),
                vocabulary: "https://example.com/vocab/x".to_string(),
            }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_optional_unknown_vocabulary_is_ignored() {
        let root: JsonSchema = custom_meta_root();
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&json!({
                    "https://json-schema.org/draft/2020-12/vocab/core": true,
                    "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                    "https://example.com/vocab/x": false
                })),
            )
            .build(&root)
            .expect("build registry");
        let actual: Dialect = registry.dialect(registry.root_scope());
        let expected: Dialect = Dialect {
            active_vocabularies: [VocabularyKind::Core, VocabularyKind::Applicator]
                .into_iter()
                .collect::<VocabularySet>(),
            ..Dialect::for_spec_version(SpecVersion::Draft202012)
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_chain_takes_base_draft_from_standard_ancestor() {
        let root: JsonSchema = parse(&json!({"$schema": "https://example.com/meta"}));
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/meta",
                json!({
                    "$schema": "https://example.com/meta-base",
                    "$vocabulary": {
                        "https://json-schema.org/draft/2019-09/vocab/core": true,
                        "https://json-schema.org/draft/2019-09/vocab/validation": true
                    }
                }),
            )
            .document(
                "https://example.com/meta-base",
                json!({"$schema": "https://json-schema.org/draft/2019-09/schema"}),
            )
            .build(&root)
            .expect("build registry");
        let actual: Dialect = registry.dialect(registry.root_scope());
        let expected: Dialect = Dialect {
            active_vocabularies: [VocabularyKind::Core, VocabularyKind::Validation]
                .into_iter()
                .collect::<VocabularySet>(),
            ..Dialect::for_spec_version(SpecVersion::Draft201909)
        };
        assert_eq!(expected, actual);
    }

    /// `value` parsed as a root with `settings`.
    fn parse_with(value: &Value, settings: &JsonSchemaSettings) -> JsonSchema {
        Schema::new_from_serde_value(value, settings)
            .expect("parse schema")
            .into_object()
            .expect("schema object")
    }

    /// The root dialect of `root` with the custom metaschemas `documents` (URI, document).
    fn root_dialect_with_metaschemas(root: &JsonSchema, documents: &[(&str, Value)]) -> Dialect {
        let registry: Registry<'_> = documents
            .iter()
            .fold(Registry::builder(), |builder, (uri, document)| {
                builder.document(*uri, document.clone())
            })
            .build(root)
            .expect("build registry");
        registry.dialect(registry.root_scope())
    }

    #[test]
    fn custom_metaschema_without_standard_ancestor_takes_default_spec_version() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft07)
            .build();
        let root: JsonSchema =
            parse_with(&json!({"$schema": "https://example.com/meta"}), &settings);
        let actual: Dialect =
            root_dialect_with_metaschemas(&root, &[("https://example.com/meta", json!({}))]);
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft07);
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_without_standard_ancestor_defaults_to_2020_12() {
        let root: JsonSchema = parse(&json!({"$schema": "https://example.com/meta"}));
        let actual: Dialect =
            root_dialect_with_metaschemas(&root, &[("https://example.com/meta", json!({}))]);
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_cycle_without_standard_ancestor_takes_default_spec_version() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft06)
            .build();
        let root: JsonSchema =
            parse_with(&json!({"$schema": "https://example.com/meta"}), &settings);
        let actual: Dialect = root_dialect_with_metaschemas(
            &root,
            &[
                (
                    "https://example.com/meta",
                    json!({"$schema": "https://example.com/meta-base"}),
                ),
                (
                    "https://example.com/meta-base",
                    json!({"$schema": "https://example.com/meta"}),
                ),
            ],
        );
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft06);
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_without_standard_ancestor_keeps_its_vocabulary_on_default_spec_version() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft201909)
            .build();
        let root: JsonSchema =
            parse_with(&json!({"$schema": "https://example.com/meta"}), &settings);
        let actual: Dialect = root_dialect_with_metaschemas(
            &root,
            &[(
                "https://example.com/meta",
                json!({"$vocabulary": {
                    "https://json-schema.org/draft/2019-09/vocab/core": true,
                    "https://json-schema.org/draft/2019-09/vocab/applicator": true
                }}),
            )],
        );
        let expected: Dialect = Dialect {
            active_vocabularies: [VocabularyKind::Core, VocabularyKind::Applicator]
                .into_iter()
                .collect::<VocabularySet>(),
            ..Dialect::for_spec_version(SpecVersion::Draft201909)
        };
        assert_eq!(expected, actual);
    }

    /// Draft 7 ignores a `$ref`'s sibling `type`, 2020-12 applies it: the default draft decides
    /// how a schema under a custom metaschema without a standard ancestor validates.
    #[test]
    fn custom_metaschema_without_standard_ancestor_validates_under_default_spec_version() {
        let schema: Value = json!({
            "$schema": "https://example.com/meta",
            "definitions": {"a": {}},
            "$ref": "#/definitions/a",
            "type": "string"
        });
        let validate = |settings: &JsonSchemaSettings| -> bool {
            let root: JsonSchema = parse_with(&schema, settings);
            let registry: Registry<'_> = Registry::builder()
                .document("https://example.com/meta", json!({}))
                .build(&root)
                .expect("build registry");
            validate_compiled(&registry, &json!(1)).is_ok()
        };
        let draft_07: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft07)
            .build();
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate(&draft_07),
            validate(&JsonSchemaSettings::default()),
        );
        assert_eq!(expected, actual);
    }

    /// A loaded document falls back like a root, to its referencing resource's draft.
    #[test]
    fn loaded_document_custom_metaschema_without_standard_ancestor_takes_referrer_draft() {
        let root: JsonSchema = parse(&json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "https://example.com/doc"
        }));
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/doc",
                json!({"$schema": "https://example.com/meta"}),
            )
            .document("https://example.com/meta", json!({}))
            .build(&root)
            .expect("build registry");
        let scope: Scope = registry
            .resolve(
                root_inner_scope(&registry, &root),
                "https://example.com/doc",
            )
            .expect("resolve")
            .scope;
        let actual: Dialect = registry.dialect(scope);
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft07);
        assert_eq!(expected, actual);
    }

    #[test]
    fn retrieve_error_display_names_the_reason() {
        let errors: Vec<RetrieveError> = vec![
            RetrieveError::Disabled {
                uri: "https://example.com/a.json".to_string(),
            },
            RetrieveError::NotFound {
                uri: "https://example.com/a.json".to_string(),
            },
            RetrieveError::UnsupportedUri {
                reason: "it is not a file: URI".to_string(),
            },
            RetrieveError::OutsideFileRoot {
                path: std::path::PathBuf::from("/a/b.json"),
                root: std::path::PathBuf::from("/c"),
            },
            RetrieveError::FileRootUnreadable {
                root: std::path::PathBuf::from("/c"),
                kind: std::io::ErrorKind::NotFound,
                message: "gone".to_string(),
            },
            RetrieveError::Io {
                path: std::path::PathBuf::from("/a/b.json"),
                kind: std::io::ErrorKind::NotFound,
                message: "gone".to_string(),
            },
            RetrieveError::Http {
                status: None,
                reason: "the request failed: timeout".to_string(),
            },
            RetrieveError::NotJson {
                path: Some(std::path::PathBuf::from("/a/b.json")),
                message: "EOF".to_string(),
            },
            RetrieveError::NotJson {
                path: None,
                message: "EOF".to_string(),
            },
            RetrieveError::Other {
                reason: "mine".to_string(),
            },
        ];
        let expected: Vec<&str> = vec![
            "retrieval is disabled; no document was given for \"https://example.com/a.json\"",
            "no document for \"https://example.com/a.json\"",
            "it is not a file: URI",
            "/a/b.json is outside the file root /c",
            "the file root /c cannot be read: gone",
            "/a/b.json cannot be read: gone",
            "the request failed: timeout",
            "/a/b.json is not JSON: EOF",
            "the response is not JSON: EOF",
            "mine",
        ];
        let actual: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unloadable_custom_metaschema_falls_back_to_default_dialect() {
        let root: JsonSchema = custom_meta_root();
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let actual: Dialect = registry.dialect(registry.root_scope());
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        assert_eq!(expected, actual);
    }

    /// A 2020-12 root with a draft-4 resource and a 2020-12 sibling, both `"type": "integer"`.
    /// The resource is named by `$id` and by `id`, so a root read in draft 4 (which names it by
    /// `id` only) finds it too.
    fn mixed_dialect_root() -> JsonSchema {
        parse(&json!({
            "$defs": {
                "old": {
                    "$id": "old.json",
                    "id": "old.json",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "type": "integer"
                },
                "new": {"type": "integer"}
            },
            "properties": {
                "old": {"$ref": "old.json"},
                "new": {"$ref": "#/$defs/new"}
            }
        }))
    }

    #[test]
    fn draft4_resource_in_2020_12_root_rejects_zero_fraction_float() {
        let schema: JsonSchema = mixed_dialect_root();
        let actual: ValidationResult = validate_default(&schema, &json!({"old": 1.0}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "number".to_string(),
            },
            JsonPointer::root().push("old"),
            kl("/properties/old/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_sibling_of_draft4_resource_accepts_zero_fraction_float() {
        let schema: JsonSchema = mixed_dialect_root();
        let actual: ValidationResult = validate_default(&schema, &json!({"new": 1.0}));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    /// A 2020-12 root holding a draft-4 resource with a boolean `exclusiveMinimum`.
    fn embedded_draft4_bound() -> JsonSchema {
        let value: Value = json!({
            "properties": {"n": {"$ref": "old.json"}},
            "$defs": {"old": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "$id": "old.json",
                "minimum": 0,
                "exclusiveMinimum": true
            }}
        });
        Schema::new_from_serde_value(&value, &JsonSchemaSettings::default())
            .expect("parse schema")
            .into_object()
            .expect("schema object")
    }

    #[test]
    fn embedded_draft4_exclusive_minimum_rejects_the_bound() {
        let schema: JsonSchema = embedded_draft4_bound();
        let actual: ValidationResult = validate_default(&schema, &json!({"n": 0}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotAboveExclusiveMinimum {
                exclusive_minimum: serde_json::Number::from(0),
                actual: serde_json::Number::from(0),
            },
            JsonPointer::root().push("n"),
            kl("/properties/n/$ref/exclusiveMinimum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn embedded_draft4_exclusive_minimum_accepts_above_the_bound() {
        let schema: JsonSchema = embedded_draft4_bound();
        let actual: ValidationResult = validate_default(&schema, &json!({"n": 1}));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    /// [`mixed_dialect_root`]'s schema text parsed with `settings`.
    fn mixed_dialect_root_with(settings: &JsonSchemaSettings) -> JsonSchema {
        let value: Value = serde_json::to_value(mixed_dialect_root()).expect("serialize");
        Schema::new_from_serde_value(&value, settings)
            .expect("parse schema")
            .into_object()
            .expect("schema object")
    }

    #[test]
    fn forced_spec_version_overrides_embedded_schema_keyword() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft202012)
            .build();
        let schema: JsonSchema = mixed_dialect_root_with(&settings);
        let actual: ValidationResult = validate_default(&schema, &json!({"old": 1.0}));
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_spec_version_yields_to_embedded_schema_keyword() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft07)
            .build();
        let schema: JsonSchema = mixed_dialect_root_with(&settings);
        let actual: ValidationResult = validate_default(&schema, &json!({"old": 1.0}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "number".to_string(),
            },
            JsonPointer::root().push("old"),
            kl("/properties/old/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_spec_version_applies_to_root_without_schema_keyword() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft04)
            .build();
        let schema: JsonSchema = mixed_dialect_root_with(&settings);
        let actual: ValidationResult = validate_default(&schema, &json!({"new": 1.0}));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "number".to_string(),
            },
            JsonPointer::root().push("new"),
            kl("/properties/new/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn format_mode_override_applies_to_embedded_resource_with_own_schema_keyword() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .format_mode(FormatMode::Annotation)
            .build();
        let schema: JsonSchema = Schema::new_from_serde_value(
            &json!({
                "$defs": {"inner": {
                    "$id": "inner.json",
                    "$schema": "http://json-schema.org/draft-07/schema#"
                }},
                "$ref": "inner.json"
            }),
            &settings,
        )
        .expect("parse schema")
        .into_object()
        .expect("schema object");
        let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
        let resolved: Resolved<'_> = registry
            .resolve(root_inner_scope(&registry, &schema), "inner.json")
            .expect("resolve");
        let inner: Scope = registry.enter(
            resolved.scope,
            resolved.schema.as_object().expect("schema object"),
        );
        let mut expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft07);
        expected.format_mode = FormatMode::Annotation;
        let actual: Dialect = registry.dialect(inner);
        assert_eq!(expected, actual);
    }

    #[test]
    fn forced_spec_version_does_not_apply_to_loaded_document() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft202012)
            .build();
        let schema: JsonSchema = Schema::new_from_serde_value(
            &json!({"$ref": "https://example.com/old.json"}),
            &settings,
        )
        .expect("parse schema")
        .into_object()
        .expect("schema object");
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/old.json",
                json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}),
            )
            .build(&schema)
            .expect("build registry");
        let actual: ValidationResult = validate_compiled(&registry, &json!(1.0));
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/old.json#/type"),
        ]);
        assert_eq!(expected, actual);
    }

    // --- Registry::resolve and Resolved ---

    #[test]
    fn resolve_returns_target_scope_and_pointer() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {"a": {"type": "string"}},
            "$ref": "#/$defs/a"
        }));
        let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
        let scope: Scope = root_inner_scope(&registry, &schema);
        let target: &Schema = &schema.defs.as_ref().expect("$defs")["a"];
        let pointer: Vec<String> = vec!["$defs".to_string(), "a".to_string()];
        let actual: Result<Resolved<'_>, UnknownRef> = registry.resolve(scope, "#/$defs/a");
        let expected: Result<Resolved<'_>, UnknownRef> = Ok(Resolved {
            schema: SchemaRef::from(target),
            scope: registry.root_scope(),
            pointer: &pointer,
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_unknown_ref_is_an_error() {
        let schema: JsonSchema = parse(&json!({}));
        let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
        let scope: Scope = root_inner_scope(&registry, &schema);
        let actual: Result<Resolved<'_>, UnknownRef> = registry.resolve(scope, "#/$defs/a");
        let expected: Result<Resolved<'_>, UnknownRef> = Err(UnknownRef {
            ref_str: "#/$defs/a".to_string(),
        });
        assert_eq!(expected, actual);
    }

    /// The definition name of the target of `ref_str`, a `$ref` on the root of `schema`.
    fn definition_name_of(schema: &JsonSchema, ref_str: &str) -> Option<String> {
        let registry: Registry<'_> = Registry::new(schema).expect("build registry");
        let scope: Scope = root_inner_scope(&registry, schema);
        registry
            .resolve(scope, ref_str)
            .expect("resolve")
            .definition_name()
            .map(str::to_string)
    }

    #[test]
    fn definition_name_of_defs_entry() {
        let schema: JsonSchema = parse(&json!({"$defs": {"Name": {}}, "$ref": "#/$defs/Name"}));
        let actual: Option<String> = definition_name_of(&schema, "#/$defs/Name");
        let expected: Option<String> = Some("Name".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn definition_name_of_definitions_entry() {
        let schema: JsonSchema =
            parse(&json!({"definitions": {"Name": {}}, "$ref": "#/definitions/Name"}));
        let actual: Option<String> = definition_name_of(&schema, "#/definitions/Name");
        let expected: Option<String> = Some("Name".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn definition_name_of_document_root_is_none() {
        let schema: JsonSchema = parse(&json!({"$ref": "#"}));
        let actual: Option<String> = definition_name_of(&schema, "#");
        let expected: Option<String> = None;
        assert_eq!(expected, actual);
    }

    #[test]
    fn build_owned_keeps_root() {
        let schema: JsonSchema = parse(&json!({"type": "string"}));
        let registry: Registry<'static> = Registry::builder()
            .build_owned(Schema::from(schema.clone()))
            .expect("build registry");
        let actual: SchemaRef<'_> = registry.root();
        let expected: SchemaRef<'_> = SchemaRef::from(&schema);
        assert_eq!(expected, actual);
    }

    // --- Every problem is reported ---

    #[test]
    fn every_dangling_ref_and_duplicate_id_is_reported_in_discovery_order() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "a": {"$id": "https://example.com/s.json"},
                "b": {"$id": "https://example.com/s.json"}
            },
            "properties": {
                "x": {"$ref": "#/$defs/missing"},
                "y": {"items": {"$ref": "#nope"}}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::DuplicateId {
                uri: "https://example.com/s.json".to_string(),
                first: "/$defs/a".to_string(),
                second: "/$defs/b".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: "/properties/x".to_string(),
                target: "json-schema:///#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#nope".to_string(),
                location: "/properties/y/items".to_string(),
                target: "json-schema:///#nope".to_string(),
                reason: "no anchor \"nope\" in \"json-schema:///\"".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_dangling_ref_at_two_locations_is_two_errors() {
        let schema: JsonSchema = parse(&json!({
            "properties": {
                "a": {"$ref": "#/$defs/missing"},
                "b": {"$ref": "#/$defs/missing"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: "/properties/a".to_string(),
                target: "json-schema:///#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: "/properties/b".to_string(),
                target: "json-schema:///#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_that_resolves_is_not_reported_next_to_one_that_does_not() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {"present": {}},
            "properties": {
                "a": {"$ref": "#/$defs/present"},
                "b": {"$ref": "#/$defs/missing"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/missing".to_string(),
            location: "/properties/b".to_string(),
            target: "json-schema:///#/$defs/missing".to_string(),
            reason: "no such location".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn anchor_declared_three_times_is_two_errors_against_the_first() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "a": {"$anchor": "x"},
                "b": {"$anchor": "x"},
                "c": {"$anchor": "x"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::DuplicateAnchor {
                uri: "json-schema:///".to_string(),
                anchor: "x".to_string(),
                first: "/$defs/a".to_string(),
                second: "/$defs/b".to_string(),
            },
            RegistryError::DuplicateAnchor {
                uri: "json-schema:///".to_string(),
                anchor: "x".to_string(),
                first: "/$defs/a".to_string(),
                second: "/$defs/c".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_id_resource_keeps_its_own_anchors() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "a": {"$id": "https://example.com/s.json", "$anchor": "x"},
                "b": {"$id": "https://example.com/s.json", "$anchor": "x"}
            }
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::DuplicateId {
            uri: "https://example.com/s.json".to_string(),
            first: "/$defs/a".to_string(),
            second: "/$defs/b".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_id_does_not_hide_later_problems() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {"a": {"$id": "http://[invalid"}},
            "$ref": "#/$defs/missing"
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::InvalidUri {
                value: "http://[invalid".to_string(),
                reason: "unexpected character at index 8".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: String::new(),
                target: "json-schema:///#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unsupported_vocabulary_does_not_hide_dangling_ref() {
        let root: JsonSchema = parse(&json!({
            "$schema": "https://example.com/meta",
            "$ref": "#/$defs/missing"
        }));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .document(
                "https://example.com/meta",
                custom_metaschema(&json!({
                    "https://json-schema.org/draft/2020-12/vocab/core": true,
                    "https://example.com/vocab/x": true
                })),
            )
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::UnsupportedVocabulary {
                metaschema: "https://example.com/meta".to_string(),
                vocabulary: "https://example.com/vocab/x".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: String::new(),
                target: "json-schema:///#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_invalid_builder_uri_is_reported() {
        let schema: JsonSchema = parse(&json!({}));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .base_uri("relative/schema.json")
            .document("b.json", json!({}))
            .document("a.json", json!({}))
            .build(&schema)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let reason: String = "it has no scheme (it is a relative reference)".to_string();
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::InvalidUri {
                value: "relative/schema.json".to_string(),
                reason: reason.clone(),
            },
            RegistryError::InvalidUri {
                value: "a.json".to_string(),
                reason: reason.clone(),
            },
            RegistryError::InvalidUri {
                value: "b.json".to_string(),
                reason,
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_beside_and_inside_nested_resource_have_their_locations() {
        let schema: JsonSchema = parse(&json!({
            "$defs": {
                "inner": {
                    "$id": "https://example.com/inner.json",
                    "properties": {"p": {"$ref": "#/$defs/missing"}}
                }
            },
            "properties": {"q": {"$ref": "#/$defs/gone"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/gone".to_string(),
                location: "/properties/q".to_string(),
                target: "json-schema:///#/$defs/gone".to_string(),
                reason: "no such location".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: "/$defs/inner/properties/p".to_string(),
                target: "https://example.com/inner.json#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_document_problems_come_before_the_ref_that_loaded_it() {
        let schema: JsonSchema = parse(&json!({
            "properties": {"a": {"$ref": "https://example.com/other.json"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .document(
                "https://example.com/other.json",
                json!({
                    "$defs": {"x": {"$anchor": "dup"}, "y": {"$anchor": "dup"}},
                    "items": {"$ref": "#/$defs/missing"}
                }),
            )
            .build(&schema)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![
            RegistryError::DuplicateAnchor {
                uri: "https://example.com/other.json".to_string(),
                anchor: "dup".to_string(),
                first: "/$defs/x".to_string(),
                second: "/$defs/y".to_string(),
            },
            RegistryError::UnresolvableRef {
                ref_str: "#/$defs/missing".to_string(),
                location: "/items".to_string(),
                target: "https://example.com/other.json#/$defs/missing".to_string(),
                reason: "no such location".to_string(),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_ref_inside_raw_ref_target_has_its_location() {
        let schema: JsonSchema = parse(&json!({
            "x-defs": {"a": {"properties": {"b": {"$ref": "#/$defs/missing"}}}},
            "$ref": "#/x-defs/a"
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/missing".to_string(),
            location: "/x-defs/a/properties/b".to_string(),
            target: "json-schema:///#/$defs/missing".to_string(),
            reason: "no such location".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_location_escapes_tilde_and_slash() {
        let schema: JsonSchema = parse(&json!({
            "properties": {"a/b~c": {"$ref": "#/$defs/missing"}}
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/missing".to_string(),
            location: "/properties/a~1b~0c".to_string(),
            target: "json-schema:///#/$defs/missing".to_string(),
            reason: "no such location".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn raw_ref_target_location_escapes_and_indexes() {
        let schema: JsonSchema = parse(&json!({
            "x-defs": {"é/1": {"anyOf": [{}, {"$ref": "#/$defs/missing"}]}},
            "$ref": "#/x-defs/%C3%A9~11"
        }));
        let actual: Result<(), Vec<RegistryError>> = build_error(&schema);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::UnresolvableRef {
            ref_str: "#/$defs/missing".to_string(),
            location: "/x-defs/é~11/anyOf/1".to_string(),
            target: "json-schema:///#/$defs/missing".to_string(),
            reason: "no such location".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    /// A retriever that counts its calls and retrieves nothing.
    struct CountingRetriever {
        calls: std::cell::Cell<usize>,
    }

    impl super::Retrieve for CountingRetriever {
        fn retrieve(&self, uri: &str) -> Result<Value, super::RetrieveError> {
            self.calls.set(self.calls.get() + 1);
            Err(super::RetrieveError::NotFound {
                uri: uri.to_string(),
            })
        }
    }

    #[test]
    fn unretrievable_document_is_retrieved_once_for_many_refs() {
        let schema: JsonSchema = parse(&json!({
            "properties": {
                "a": {"$ref": "https://example.com/remote.json#/$defs/a"},
                "b": {"$ref": "https://example.com/remote.json#/$defs/b"}
            }
        }));
        let retriever: CountingRetriever = CountingRetriever {
            calls: std::cell::Cell::new(0),
        };
        let _errors: Result<Registry<'_>, RegistryErrors> =
            Registry::builder().retriever(&retriever).build(&schema);
        let expected: usize = 1;
        let actual: usize = retriever.calls.get();
        assert_eq!(expected, actual);
    }

    #[test]
    fn registry_errors_display_one_problem_per_line() {
        let schema: JsonSchema = parse(&json!({
            "properties": {
                "a": {"$ref": "#/$defs/missing"},
                "b": {"$ref": "#/required"}
            },
            "required": ["a"]
        }));
        let expected: &str = "$ref \"#/$defs/missing\" at /properties/a (\"json-schema:///#/$defs/missing\") does not resolve: no such location\n$ref \"#/required\" at /properties/b (\"json-schema:///#/required\") points at a value that is not a schema";
        let actual: String = Registry::new(&schema)
            .map(|_| ())
            .expect_err("dangling refs")
            .to_string();
        assert_eq!(expected, actual);
    }

    /// The errors of validating `instance` against `root` with `documents` given as parsed
    /// documents (URI, schema), in order.
    fn validate_with_parsed(
        root: &JsonSchema,
        documents: &[(&str, &JsonSchema)],
        instance: &Value,
    ) -> ValidationResult {
        let builder = documents
            .iter()
            .fold(Registry::builder(), |builder, (uri, document)| {
                builder.parsed_document(*uri, *document)
            });
        let registry: Registry<'_> = builder.build(root).expect("build registry");
        validate_compiled(&registry, instance)
    }

    /// The `type: string` failure of the number `1` at the root, reached through `$ref`s:
    /// `keyword_location` is the evaluation path and `absolute` the target's canonical URI.
    fn expected_string_error(keyword_location: &str, absolute: &str) -> ValidationResult {
        Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl(keyword_location),
            )
            .with_absolute_keyword_location(absolute.to_string()),
        ])
    }

    #[test]
    fn parsed_document_is_reached_by_its_uri() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/b.json"}));
        let document: JsonSchema = parse(&json!({"type": "string"}));
        let actual: ValidationResult = validate_with_parsed(
            &root,
            &[("https://example.com/b.json", &document)],
            &json!(1),
        );
        let expected: ValidationResult =
            expected_string_error("/$ref/type", "https://example.com/b.json#/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_document_is_reached_by_its_root_id() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/id.json"}));
        let document: JsonSchema =
            parse(&json!({"$id": "https://example.com/id.json", "type": "string"}));
        let actual: ValidationResult =
            validate_with_parsed(&root, &[("file:///schemas/b.json", &document)], &json!(1));
        let expected: ValidationResult =
            expected_string_error("/$ref/type", "https://example.com/id.json#/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_document_relative_root_id_resolves_against_its_uri() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/dir/c.json"}));
        let document: JsonSchema = parse(&json!({"$id": "c.json", "type": "string"}));
        let actual: ValidationResult = validate_with_parsed(
            &root,
            &[("https://example.com/dir/b.json", &document)],
            &json!(1),
        );
        let expected: ValidationResult =
            expected_string_error("/$ref/type", "https://example.com/dir/c.json#/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_document_relative_ref_resolves_against_its_uri() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/dir/b.json"}));
        let b: JsonSchema = parse(&json!({"$ref": "c.json"}));
        let c: JsonSchema = parse(&json!({"type": "string"}));
        let actual: ValidationResult = validate_with_parsed(
            &root,
            &[
                ("https://example.com/dir/b.json", &b),
                ("https://example.com/dir/c.json", &c),
            ],
            &json!(1),
        );
        let expected: ValidationResult =
            expected_string_error("/$ref/$ref/type", "https://example.com/dir/c.json#/type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_documents_that_claim_one_uri_must_be_equal_in_either_order() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/id.json"}));
        let first: JsonSchema =
            parse(&json!({"$id": "https://example.com/id.json", "type": "string"}));
        let second: JsonSchema =
            parse(&json!({"$id": "https://example.com/id.json", "type": "number"}));
        let documents: [(&str, &JsonSchema); 3] = [
            ("file:///schemas/first.json", &first),
            ("file:///schemas/second.json", &second),
            ("file:///schemas/third.json", &first),
        ];
        let differing = |one: &str, other: &str| -> Option<Vec<RegistryError>> {
            Some(vec![RegistryError::DifferingCopies {
                ref_str: "https://example.com/id.json".to_string(),
                location: String::new(),
                uri: "https://example.com/id.json".to_string(),
                first: one.to_string(),
                second: other.to_string(),
            }])
        };
        let expected: [Option<Vec<RegistryError>>; 3] = [
            differing("file:///schemas/first.json", "file:///schemas/second.json"),
            differing("file:///schemas/second.json", "file:///schemas/first.json"),
            None,
        ];
        let actual: [Option<Vec<RegistryError>>; 3] = [[0, 1], [1, 0], [0, 2]].map(|order| {
            order
                .iter()
                .fold(Registry::builder(), |builder, index| {
                    let (uri, document): (&str, &JsonSchema) = documents[*index];
                    builder.parsed_document(uri, document)
                })
                .build(&root)
                .err()
                .map(RegistryErrors::into_vec)
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_target_in_parsed_document_is_the_borrowed_schema() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/b.json"}));
        let document: JsonSchema = parse(&json!({"type": "string"}));
        let registry: Registry<'_> = Registry::builder()
            .parsed_document("https://example.com/b.json", &document)
            .build(&root)
            .expect("build registry");
        let resolved: Resolved<'_> = registry
            .resolve(registry.root_scope(), "https://example.com/b.json")
            .expect("resolve");
        let actual: bool = matches!(
            resolved.schema,
            SchemaRef::Object(target) if std::ptr::eq(target, std::ptr::from_ref(&document))
        );
        assert!(actual, "the target is a copy, not the given document");
    }

    #[test]
    fn parsed_document_with_relative_uri_is_a_build_error() {
        let root: JsonSchema = parse(&json!({}));
        let document: JsonSchema = parse(&json!({}));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .parsed_document("b.json", &document)
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Err(vec![RegistryError::InvalidUri {
            value: "b.json".to_string(),
            reason: "it has no scheme (it is a relative reference)".to_string(),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_document_no_ref_reaches_is_not_discovered() {
        let root: JsonSchema = parse(&json!({"type": "string"}));
        let document: JsonSchema = parse(&json!({"$ref": "#/$defs/missing"}));
        let actual: Result<(), Vec<RegistryError>> = Registry::builder()
            .parsed_document("https://example.com/b.json", &document)
            .build(&root)
            .map(|_| ())
            .map_err(RegistryErrors::into_vec);
        let expected: Result<(), Vec<RegistryError>> = Ok(());
        assert_eq!(expected, actual);
    }

    /// The pointer `uri` (an entry of a registry built for `root`) resolves to.
    fn entry_pointer(root: &JsonSchema, uri: &str) -> Result<Vec<String>, Vec<RegistryError>> {
        let registry: Registry<'_> = Registry::builder()
            .entry(uri)
            .build(root)
            .map_err(RegistryErrors::into_vec)?;
        let resolved: Resolved<'_> = registry
            .resolve(registry.root_scope(), uri)
            .expect("entry resolves");
        Ok(resolved.pointer.to_vec())
    }

    #[test]
    fn entry_resolves_to_defs_schema() {
        let root: JsonSchema = parse(&json!({"$defs": {"A": {"type": "string"}}}));
        let expected: Result<Vec<String>, Vec<RegistryError>> =
            Ok(vec!["$defs".to_string(), "A".to_string()]);
        let actual: Result<Vec<String>, Vec<RegistryError>> =
            entry_pointer(&root, "json-schema:///#/$defs/A");
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_resolves_to_schema_inside_raw_keyword() {
        let root: JsonSchema = parse(&json!({"if": true, "then": {"properties": {"x": {}}}}));
        let expected: Result<Vec<String>, Vec<RegistryError>> = Ok(vec![
            "then".to_string(),
            "properties".to_string(),
            "x".to_string(),
        ]);
        let actual: Result<Vec<String>, Vec<RegistryError>> =
            entry_pointer(&root, "json-schema:///#/then/properties/x");
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_resolves_to_anchor() {
        let root: JsonSchema = parse(&json!({"$defs": {"A": {"$anchor": "name"}}}));
        let expected: Result<Vec<String>, Vec<RegistryError>> =
            Ok(vec!["$defs".to_string(), "A".to_string()]);
        let actual: Result<Vec<String>, Vec<RegistryError>> =
            entry_pointer(&root, "json-schema:///#name");
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_that_does_not_resolve_is_a_build_error_without_location() {
        let root: JsonSchema = parse(&json!({}));
        let expected: Result<Vec<String>, Vec<RegistryError>> =
            Err(vec![RegistryError::UnresolvableRef {
                ref_str: "json-schema:///#/$defs/A".to_string(),
                location: String::new(),
                target: "json-schema:///#/$defs/A".to_string(),
                reason: "no such location".to_string(),
            }]);
        let actual: Result<Vec<String>, Vec<RegistryError>> =
            entry_pointer(&root, "json-schema:///#/$defs/A");
        assert_eq!(expected, actual);
    }

    #[test]
    fn entry_loads_document_given_to_builder() {
        let root: JsonSchema = parse(&json!({}));
        let registry: Registry<'_> = Registry::builder()
            .document(
                "https://example.com/b.json",
                json!({"$defs": {"X": {"type": "integer"}}}),
            )
            .entry("https://example.com/b.json#/$defs/X")
            .build(&root)
            .expect("build registry");
        let expected: Result<Vec<String>, UnknownRef> =
            Ok(vec!["$defs".to_string(), "X".to_string()]);
        let actual: Result<Vec<String>, UnknownRef> = registry
            .resolve(registry.root_scope(), "https://example.com/b.json#/$defs/X")
            .map(|resolved| resolved.pointer.to_vec());
        assert_eq!(expected, actual);
    }

    /// `location_uri` of the schema at `pointer` in `root` (whose scope is entered along the
    /// way), and the pointer that URI resolves back to as an entry.
    fn location_uri_round_trip(root: &JsonSchema, pointer: &[&str]) -> (String, Vec<String>) {
        let registry: Registry<'_> = Registry::new(root).expect("build registry");
        let mut scope: Scope = registry.enter(registry.root_scope(), root);
        let mut current: &JsonSchema = root;
        let mut index: usize = 0;
        while index + 1 < pointer.len() && pointer[index] == "$defs" {
            let next: &JsonSchema = current.defs.as_ref().expect("$defs")[pointer[index + 1]]
                .as_object()
                .expect("schema object");
            scope = registry.enter(scope, next);
            current = next;
            index += 2;
        }
        let segments: Vec<String> = pointer.iter().map(|s| (*s).to_string()).collect();
        let uri: String = registry
            .location_uri(scope, &segments)
            .expect("under the resource root");
        let resolved: Vec<String> = entry_pointer(root, &uri).expect("entry resolves");
        (uri, resolved)
    }

    #[test]
    fn location_uri_of_defs_entry_round_trips() {
        let root: JsonSchema = parse(&json!({"$defs": {"A~b/c": {"type": "string"}}}));
        let expected: (String, Vec<String>) = (
            "json-schema:///#/$defs/A~0b~1c".to_string(),
            vec!["$defs".to_string(), "A~b/c".to_string()],
        );
        let actual: (String, Vec<String>) = location_uri_round_trip(&root, &["$defs", "A~b/c"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_percent_encodes_non_ascii_and_round_trips() {
        let root: JsonSchema = parse(&json!({"$defs": {"é a%": {"type": "string"}}}));
        let expected: (String, Vec<String>) = (
            "json-schema:///#/$defs/%C3%A9%20a%25".to_string(),
            vec!["$defs".to_string(), "é a%".to_string()],
        );
        let actual: (String, Vec<String>) = location_uri_round_trip(&root, &["$defs", "é a%"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_inside_nested_resource_with_non_ascii_names_round_trips() {
        let root: JsonSchema = parse(&json!({
            "$defs": {"日本": {"$id": "b.json", "properties": {"ü/~": {"type": "integer"}}}}
        }));
        let expected: (String, Vec<String>) = (
            "json-schema:///b.json#/properties/%C3%BC~1~0".to_string(),
            vec![
                "$defs".to_string(),
                "日本".to_string(),
                "properties".to_string(),
                "ü/~".to_string(),
            ],
        );
        let actual: (String, Vec<String>) =
            location_uri_round_trip(&root, &["$defs", "日本", "properties", "ü/~"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_inside_nested_resource_round_trips() {
        let root: JsonSchema = parse(&json!({
            "$defs": {"B": {"$id": "b.json", "properties": {"x": {"type": "integer"}}}}
        }));
        let expected: (String, Vec<String>) = (
            "json-schema:///b.json#/properties/x".to_string(),
            vec![
                "$defs".to_string(),
                "B".to_string(),
                "properties".to_string(),
                "x".to_string(),
            ],
        );
        let actual: (String, Vec<String>) =
            location_uri_round_trip(&root, &["$defs", "B", "properties", "x"]);
        assert_eq!(expected, actual);
    }

    /// Where a draft-3 document with `x/A` a `$ref` target writes what its parsed schemas hold
    /// at `pointer`, a JSON Pointer.
    #[cfg(feature = "codegen")]
    fn written_location(target: &Value, pointer: &str) -> Option<String> {
        let root: JsonSchema = parse(&json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "properties": {"a": {"$ref": "#/x/A"}},
            "x": {"A": target}
        }));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let pointer: JsonPointer = JsonPointer::try_from(pointer).expect("a JSON Pointer");
        let segments: Vec<String> = pointer.segments().map(str::to_string).collect();
        registry.written_location_uri(registry.root_scope(), &segments)
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_of_the_one_schema_of_a_draft3_form_has_no_index() {
        let target: Value = json!({"extends": {"properties": {"b": {"extends": {}}}}});
        let expected: Option<String> =
            Some("json-schema:///#/x/A/extends/properties/b/extends".to_string());
        let actual: Option<String> =
            written_location(&target, "/x/A/extends/0/properties/b/extends/0");
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_outside_the_draft3_targets_is_unchanged() {
        let expected: Option<String> = Some("json-schema:///#/properties/a".to_string());
        let actual: Option<String> = written_location(&json!({"extends": {}}), "/properties/a");
        assert_eq!(expected, actual);
    }

    /// Where a draft-3 document with `x` writes what its parsed schemas hold at `pointer`, a
    /// JSON Pointer; each of `targets` is the `$ref` of a property.
    #[cfg(feature = "codegen")]
    fn written_location_among(x: &Value, targets: &[&str], pointer: &str) -> Option<String> {
        let properties: Map<String, Value> = targets
            .iter()
            .map(|target| ((*target).to_string(), json!({"$ref": target})))
            .collect();
        let root: JsonSchema = parse(&json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "properties": properties,
            "x": x
        }));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let pointer: JsonPointer = JsonPointer::try_from(pointer).expect("a JSON Pointer");
        let segments: Vec<String> = pointer.segments().map(str::to_string).collect();
        registry.written_location_uri(registry.root_scope(), &segments)
    }

    /// `A` holds the target `A/extends/properties/b`, itself with a form.
    #[cfg(feature = "codegen")]
    const NESTED_TARGETS: [&str; 2] = ["#/x/A", "#/x/A/extends/properties/b"];

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_in_a_target_in_another_is_read_from_the_inner_one() {
        let expected: Option<String> =
            Some("json-schema:///#/x/A/extends/properties/b/extends".to_string());
        let actual: Option<String> = written_location_among(
            &json!({"A": {"extends": {"properties": {"b": {"extends": {}}}}}}),
            &NESTED_TARGETS,
            "/x/A/extends/properties/b/extends/0",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_in_a_target_in_another_is_found_through_the_outer_one() {
        let expected: Option<String> =
            Some("json-schema:///#/x/A/extends/properties/b/extends".to_string());
        let actual: Option<String> = written_location_among(
            &json!({"A": {"extends": {"properties": {"b": {"extends": {}}}}}}),
            &NESTED_TARGETS,
            "/x/A/extends/0/properties/b/extends/0",
        );
        assert_eq!(expected, actual);
    }

    /// The one schema of `A`'s `extends` is a target where it is written, `A/extends`, and read at
    /// `A/extends/0`, which that target does not hold.
    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_the_inner_target_lacks_is_found_through_the_outer_one() {
        let expected: Option<String> = Some("json-schema:///#/x/A/extends/extends".to_string());
        let actual: Option<String> = written_location_among(
            &json!({"A": {"extends": {"extends": {}}}}),
            &["#/x/A", "#/x/A/extends"],
            "/x/A/extends/0/extends/0",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_in_a_target_whose_name_starts_with_another_is_its_own() {
        let expected: Option<String> = Some("json-schema:///#/x/A10/extends".to_string());
        let actual: Option<String> = written_location_among(
            &json!({"A1": {"extends": [{}]}, "A10": {"extends": {}}}),
            &["#/x/A1", "#/x/A10"],
            "/x/A10/extends/0",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn location_beside_a_target_whose_name_starts_it_is_unchanged() {
        let expected: Option<String> = Some("json-schema:///#/x/A10/extends/0".to_string());
        let actual: Option<String> = written_location_among(
            &json!({"A1": {"extends": {}}, "A10": {"extends": {}}}),
            &["#/x/A1"],
            "/x/A10/extends/0",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_in_targets_with_escaped_names() {
        let expected: Vec<Option<String>> = [
            "json-schema:///#/x/a~1b/extends",
            "json-schema:///#/x/a~0b/extends",
            "json-schema:///#/x/%C3%A9/extends",
        ]
        .map(|uri| Some(uri.to_string()))
        .to_vec();
        let x: Value = json!({
            "a/b": {"extends": {}},
            "a~b": {"extends": {}},
            "é": {"extends": {}},
            "a": {"b": {"extends": [{}]}}
        });
        let targets: [&str; 4] = ["#/x/a~1b", "#/x/a~0b", "#/x/%C3%A9", "#/x/a/b"];
        let actual: Vec<Option<String>> =
            ["/x/a~1b/extends/0", "/x/a~0b/extends/0", "/x/é/extends/0"]
                .map(|pointer| written_location_among(&x, &targets, pointer))
                .to_vec();
        assert_eq!(expected, actual);
    }

    /// Entries past the tenth sort between the first ones (`extends/10` before `extends/2`).
    #[cfg(feature = "codegen")]
    #[test]
    fn written_locations_of_a_draft3_form_with_many_schemas() {
        let mut entries: Vec<Value> = vec![json!("null")];
        entries.extend((1..12).map(|i| json!({"extends": {"minimum": i}})));
        let x: Value = json!({"A": {"type": entries}});
        let expected: Vec<Option<String>> = (0..12)
            .map(|i| {
                let below: &str = if i == 0 { "" } else { "/extends" };
                Some(format!("json-schema:///#/x/A/type/{i}{below}"))
            })
            .collect();
        let actual: Vec<Option<String>> = (0..12)
            .map(|i| {
                let below: &str = if i == 0 { "" } else { "/extends/0" };
                written_location_among(&x, &["#/x/A"], &format!("/x/A/type/{i}{below}"))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn schema_only_the_rewriting_makes_has_no_written_location() {
        let expected: Option<String> = None;
        let actual: Option<String> =
            written_location(&json!({"disallow": ["string"]}), "/x/A/disallow/0");
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn written_location_in_a_resource_only_a_ref_leads_to_is_from_the_document_root() {
        let root: JsonSchema = parse(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/x/A",
            "x": {"A": {"$id": "https://example.com/a", "properties": {"b": {}}}}
        }));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let target: Resolved<'_> = registry
            .resolve(registry.root_scope(), "#/x/A")
            .expect("the target");
        let resource: &JsonSchema = target.schema.as_object().expect("an object");
        let scope: Scope = registry.enter(target.scope, resource);
        let pointer: Vec<String> = ["x", "A", "properties", "b"].map(str::to_string).to_vec();
        let expected: Option<String> = Some("json-schema:///#/x/A/properties/b".to_string());
        let actual: Option<String> = registry.written_location_uri(scope, &pointer);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn document_json_holds_a_schema_for_each_name_of_a_draft3_type_with_schemas() {
        let root: JsonSchema = parse(&json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "properties": {"a": {"$ref": "#/x/A"}},
            "x": {"A": {"type": ["null", {}]}, "B": {"type": ["null", {}]}}
        }));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let json: String = registry
            .document_json(
                &registry.embeddable_documents()[0],
                &registry.reference_targets(),
            )
            .expect("serialises");
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "properties": {"a": {"$ref": "#/x/A"}},
            "x": {"A": {"type": [{"type": "null"}, {}]}, "B": {"type": ["null", {}]}}
        });
        let actual: Value = serde_json::from_str(&json).expect("JSON");
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_of_raw_location_round_trips() {
        let root: JsonSchema = parse(&json!({"if": true, "then": {"properties": {"x": {}}}}));
        let expected: (String, Vec<String>) = (
            "json-schema:///#/then/properties/x".to_string(),
            vec![
                "then".to_string(),
                "properties".to_string(),
                "x".to_string(),
            ],
        );
        let actual: (String, Vec<String>) =
            location_uri_round_trip(&root, &["then", "properties", "x"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_outside_the_resource_root_is_none() {
        let root: JsonSchema = parse(&json!({"$defs": {"B": {"$id": "b.json"}}}));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let b: &JsonSchema = root.defs.as_ref().expect("$defs")["B"]
            .as_object()
            .expect("schema object");
        let scope: Scope = registry.enter(registry.root_scope(), b);
        let expected: Option<String> = None;
        let actual: Option<String> = registry.location_uri(scope, &["$defs".to_string()]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_spelling_of_an_ascii_uri_is_none() {
        let expected: Option<Box<str>> = None;
        let actual: Option<Box<str>> =
            strict_spelling(&parse_uri("https://example.com/a%20b?q=1").expect("uri"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_spelling_of_an_encoded_invalid_utf8_octet_is_none() {
        let expected: Option<Box<str>> = None;
        let actual: Option<Box<str>> =
            strict_spelling(&parse_uri("https://example.com/%ff").expect("uri"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_spelling_percent_encodes_every_non_ascii_character() {
        let expected: Option<Box<str>> =
            Some("https://%C3%BC@ex%C3%A4mple.com/%C3%A9?%E6%97%A5#%C3%B6".into());
        let actual: Option<Box<str>> =
            strict_spelling(&parse_uri("https://ü@exämple.com/é?日#ö").expect("iri"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_percent_encodes_a_non_ascii_root_id_and_round_trips() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/é",
            "$defs": {"ü": {"type": "string"}}
        }));
        let expected: (String, Vec<String>) = (
            "https://example.com/%C3%A9#/$defs/%C3%BC".to_string(),
            vec!["$defs".to_string(), "ü".to_string()],
        );
        let actual: (String, Vec<String>) = location_uri_round_trip(&root, &["$defs", "ü"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_of_a_percent_encoded_root_id_is_encoded_and_round_trips() {
        // IRI normalisation decodes `%C3%A9` to `é`; the URI is written encoded again.
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/%c3%a9",
            "$defs": {"ü": {"type": "string"}}
        }));
        let expected: (String, Vec<String>) = (
            "https://example.com/%C3%A9#/$defs/%C3%BC".to_string(),
            vec!["$defs".to_string(), "ü".to_string()],
        );
        let actual: (String, Vec<String>) = location_uri_round_trip(&root, &["$defs", "ü"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_inside_a_nested_non_ascii_relative_id_round_trips() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/root.json",
            "$defs": {"B": {"$id": "ü.json", "properties": {"x": {"type": "integer"}}}}
        }));
        let expected: (String, Vec<String>) = (
            "https://example.com/%C3%BC.json#/properties/x".to_string(),
            vec![
                "$defs".to_string(),
                "B".to_string(),
                "properties".to_string(),
                "x".to_string(),
            ],
        );
        let actual: (String, Vec<String>) =
            location_uri_round_trip(&root, &["$defs", "B", "properties", "x"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_percent_encodes_a_non_ascii_host_and_round_trips() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://exämple.com/s",
            "$defs": {"a": {"type": "string"}}
        }));
        let expected: (String, Vec<String>) = (
            "https://ex%C3%A4mple.com/s#/$defs/a".to_string(),
            vec!["$defs".to_string(), "a".to_string()],
        );
        let actual: (String, Vec<String>) = location_uri_round_trip(&root, &["$defs", "a"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_uri_percent_encodes_a_non_ascii_query_and_round_trips() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/s?name=é",
            "$defs": {"a": {"type": "string"}}
        }));
        let expected: (String, Vec<String>) = (
            "https://example.com/s?name=%C3%A9#/$defs/a".to_string(),
            vec!["$defs".to_string(), "a".to_string()],
        );
        let actual: (String, Vec<String>) = location_uri_round_trip(&root, &["$defs", "a"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn base_uri_of_a_non_ascii_id_is_a_strict_uri() {
        let root: JsonSchema = parse(&json!({"$id": "https://exämple.com/é?ü"}));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let scope: Scope = registry.enter(registry.root_scope(), &root);
        let expected: &str = "https://ex%C3%A4mple.com/%C3%A9?%C3%BC";
        let actual: &str = registry.base_uri(scope);
        assert_eq!(expected, actual);
    }

    #[test]
    fn raw_and_percent_encoded_refs_reach_the_same_non_ascii_resource() {
        let root: JsonSchema = parse(&json!({
            "$id": "https://example.com/root.json",
            "$defs": {"B": {"$id": "ü.json", "type": "string"}},
            "properties": {
                "raw": {"$ref": "ü.json"},
                "encoded": {"$ref": "%C3%BC.json"},
                "lower": {"$ref": "https://example.com/%c3%bc.json#"}
            }
        }));
        let registry: Registry<'_> = Registry::new(&root).expect("build registry");
        let scope: Scope = registry.enter(registry.root_scope(), &root);
        let pointer = |ref_str: &str| -> Option<Vec<String>> {
            registry
                .resolve(scope, ref_str)
                .ok()
                .map(|resolved| resolved.pointer.to_vec())
        };
        let b: Option<Vec<String>> = Some(vec!["$defs".to_string(), "B".to_string()]);
        let expected: Vec<Option<Vec<String>>> = vec![b.clone(), b.clone(), b];
        let actual: Vec<Option<Vec<String>>> = vec![
            pointer("ü.json"),
            pointer("%C3%BC.json"),
            pointer("https://example.com/%c3%bc.json#"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn embeddable_documents_name_non_ascii_documents_by_strict_uri() {
        let root: JsonSchema = parse(&json!({
            "$schema": "https://example.com/mëta",
            "$ref": "ü.json"
        }));
        let mut meta: Value = format_assertion_metaschema();
        meta["$id"] = json!("https://example.com/mëta");
        let registry: Registry<'_> = Registry::builder()
            .base_uri("https://example.com/é/root.json")
            .document("https://example.com/é/ü.json", json!({"type": "integer"}))
            .document("https://example.com/mëta", meta)
            .build(&root)
            .expect("build registry");
        let expected: Vec<(String, RegistryDocumentKind)> = vec![
            (
                "https://example.com/%C3%A9/root.json".to_string(),
                RegistryDocumentKind::Root,
            ),
            (
                "https://example.com/%C3%A9/%C3%BC.json".to_string(),
                RegistryDocumentKind::Loaded,
            ),
            (
                "https://example.com/m%C3%ABta".to_string(),
                RegistryDocumentKind::Loaded,
            ),
        ];
        let actual: Vec<(String, RegistryDocumentKind)> = registry
            .embeddable_documents()
            .into_iter()
            .map(|document| (document.uri.to_string(), document.kind))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn embeddable_documents_lists_root_parsed_and_loaded_but_not_metaschemas() {
        let root: JsonSchema = parse(&json!({
            "properties": {
                "a": {"$ref": "https://example.com/parsed.json"},
                "b": {"$ref": "https://example.com/loaded.json"},
                "c": {"$ref": "https://json-schema.org/draft/2020-12/schema"}
            }
        }));
        let parsed: JsonSchema = parse(&json!({"type": "string"}));
        let unreached: JsonSchema = parse(&json!({"type": "null"}));
        let registry: Registry<'_> = Registry::builder()
            .base_uri("https://example.com/root.json")
            .parsed_document("https://example.com/parsed.json", &parsed)
            .parsed_document("https://example.com/unreached.json", &unreached)
            .document(
                "https://example.com/loaded.json",
                json!({"type": "integer"}),
            )
            .build(&root)
            .expect("build registry");
        let expected: Vec<(String, RegistryDocumentKind)> = vec![
            (
                "https://example.com/root.json".to_string(),
                RegistryDocumentKind::Root,
            ),
            (
                "https://example.com/parsed.json".to_string(),
                RegistryDocumentKind::Parsed,
            ),
            (
                "https://example.com/loaded.json".to_string(),
                RegistryDocumentKind::Loaded,
            ),
        ];
        let actual: Vec<(String, RegistryDocumentKind)> = registry
            .embeddable_documents()
            .into_iter()
            .map(|document| (document.uri.to_string(), document.kind))
            .collect();
        assert_eq!(expected, actual);
    }

    /// A custom metaschema whose `$vocabulary` makes `format` assert.
    fn format_assertion_metaschema() -> Value {
        json!({
            "$id": "https://example.com/meta",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
                "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
            },
            "$dynamicAnchor": "meta"
        })
    }

    #[test]
    fn embeddable_documents_list_a_custom_metaschema_last() {
        let root: JsonSchema = parse(&json!({"$schema": "https://example.com/meta"}));
        let registry: Registry<'_> = Registry::builder()
            .base_uri("https://example.com/root.json")
            .document("https://example.com/meta", format_assertion_metaschema())
            .build(&root)
            .expect("build registry");
        let expected: Vec<(String, RegistryDocumentKind)> = vec![
            (
                "https://example.com/root.json".to_string(),
                RegistryDocumentKind::Root,
            ),
            (
                "https://example.com/meta".to_string(),
                RegistryDocumentKind::Loaded,
            ),
        ];
        let actual: Vec<(String, RegistryDocumentKind)> = registry
            .embeddable_documents()
            .into_iter()
            .map(|document| (document.uri.to_string(), document.kind))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_metaschema_given_as_a_parsed_document_sets_the_vocabularies() {
        let root: JsonSchema =
            parse(&json!({"$schema": "https://example.com/meta", "format": "ipv4"}));
        let meta: JsonSchema = parse(&format_assertion_metaschema());
        let registry: Registry<'_> = Registry::builder()
            .parsed_document("file:///schemas/meta.json", &meta)
            .build(&root)
            .expect("build registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compiles");
        let expected: bool = false;
        let actual: bool = compiled.is_valid(&json!("boom"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn embeddable_document_holds_the_parsed_schema() {
        let root: JsonSchema = parse(&json!({"$ref": "https://example.com/parsed.json"}));
        let parsed: JsonSchema = parse(&json!({"type": "string"}));
        let registry: Registry<'_> = Registry::builder()
            .parsed_document("https://example.com/parsed.json", &parsed)
            .build(&root)
            .expect("build registry");
        let expected: Vec<SchemaRef<'_>> =
            vec![SchemaRef::Object(&root), SchemaRef::Object(&parsed)];
        let actual: Vec<SchemaRef<'_>> = registry
            .embeddable_documents()
            .into_iter()
            .map(|document| document.schema)
            .collect();
        assert_eq!(expected, actual);
    }

    // --- Lenient `$ref` spelling (`lenient_refs`) and spelling hints ---

    /// The build error of a registry for `value` parsed with `settings`, with `documents`
    /// (URI, document) to load.
    fn build_error_with(
        value: &Value,
        settings: &JsonSchemaSettings,
        documents: &[(&str, Value)],
    ) -> Result<(), Vec<String>> {
        let schema: JsonSchema = parse_with(value, settings);
        documents
            .iter()
            .fold(
                Registry::builder().base_uri("https://example.com/root.json"),
                |builder, (uri, document)| builder.document(*uri, document.clone()),
            )
            .build(&schema)
            .map(|_| ())
            .map_err(|errors| errors.into_vec().iter().map(ToString::to_string).collect())
    }

    fn lenient_refs() -> JsonSchemaSettings {
        JsonSchemaSettings::builder().lenient_refs(true).build()
    }

    #[test]
    fn ref_with_angle_brackets_names_the_lenient_refs_setting() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"$defs": {"A<B>": {"type": "string"}}, "properties": {"a": {"$ref": "#/$defs/A<B>"}}}),
            &JsonSchemaSettings::default(),
            &[],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"#/$defs/A<B>\" at /properties/a is not a valid URI reference (unexpected character at index 9): it holds characters a URI may not hold; set JsonSchemaSettings::lenient_refs to read it as \"#/$defs/A%3CB%3E\"".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_with_angle_brackets_reports_ref_needs_encoding_diagnostic() {
        let schema: JsonSchema = parse(&json!({"$defs": {"A<B>": {}}, "$ref": "#/$defs/A<B>"}));
        let errors: Vec<RegistryError> = build_error(&schema).expect_err("strict refuses it");
        let expected: Vec<&str> = vec!["JSRS06020"];
        let actual: Vec<&str> = errors.iter().map(|e| e.diagnostic().code).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_resolves_ref_with_angle_brackets() {
        let schema: JsonSchema = parse_with(
            &json!({"$defs": {"A<B>": {"type": "string"}}, "$ref": "#/$defs/A<B>"}),
            &lenient_refs(),
        );
        let actual: ValidationResult = validate_default(&schema, &json!(1));
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/$ref/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_resolves_ref_with_a_space_in_a_loaded_document() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"$ref": "my defs.json#/definitions/d"}),
            &lenient_refs(),
            &[(
                "https://example.com/my%20defs.json",
                json!({"definitions": {"d": {"$ref": "#/definitions/A B"}, "A B": {}}}),
            )],
        );
        let expected: Result<(), Vec<String>> = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_still_refuses_ref_that_encoding_does_not_fix() {
        let actual: Result<(), Vec<String>> =
            build_error_with(&json!({"$ref": "#/$defs/a%zz"}), &lenient_refs(), &[]);
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"#/$defs/a%zz\" at root (\"#/$defs/a%zz\") does not resolve: it is not a valid URI reference: invalid percent-encoded octet at index 9".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn encode_disallowed_encodes_only_characters_a_uri_may_not_hold() {
        let expected: Option<String> = Some("my%20défs.json#/A%3CB%3E~1%7Cc".to_string());
        let actual: Option<String> = encode_disallowed("my défs.json#/A<B>~1|c");
        assert_eq!(expected, actual);
    }

    #[test]
    fn encode_disallowed_leaves_a_valid_reference_alone() {
        let expected: Option<String> = None;
        let actual: Option<String> = encode_disallowed("a.json#/$defs/x~1y");
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_without_leading_slash_suggests_the_pointer() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"definitions": {"product": {}}, "$ref": "#definitions/product"}),
            &lenient_refs(),
            &[],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"#definitions/product\" at root (\"https://example.com/root.json#definitions/product\") does not resolve: no anchor \"definitions/product\" in \"https://example.com/root.json\"; did you mean \"#/definitions/product\"?".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn hash_slash_for_the_root_suggests_the_document_alone() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"$ref": "b.json#/"}),
            &JsonSchemaSettings::default(),
            &[("https://example.com/b.json", json!({"type": "string"}))],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"b.json#/\" at root (\"https://example.com/b.json#/\") points at a value that is not a schema; did you mean \"b.json\"?".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn slash_before_the_hash_suggests_dropping_it() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"$ref": "b.json/#/definitions/x"}),
            &JsonSchemaSettings::default(),
            &[(
                "https://example.com/b.json",
                json!({"definitions": {"x": {}}}),
            )],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"b.json/#/definitions/x\" at root (\"https://example.com/b.json/#/definitions/x\") does not resolve: could not retrieve \"https://example.com/b.json/\": retrieval is disabled; no document was given for \"https://example.com/b.json/\"; did you mean \"b.json#/definitions/x\"?".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_pointer_token_suggests_collapsing_it() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"definitions": {"k": {}}, "$ref": "#/definitions//k"}),
            &JsonSchemaSettings::default(),
            &[],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"#/definitions//k\" at root (\"https://example.com/root.json#/definitions//k\") does not resolve: no such location; did you mean \"#/definitions/k\"?".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unescaped_slash_in_a_key_suggests_escaping_it() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"$defs": {"a/b/c": {}}, "$ref": "#/$defs/a~1b/c"}),
            &JsonSchemaSettings::default(),
            &[],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"#/$defs/a~1b/c\" at root (\"https://example.com/root.json#/$defs/a~1b/c\") does not resolve: no such location; did you mean \"#/$defs/a~1b~1c\"?".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_standard_ref_keeps_its_error_diagnostic() {
        let schema: JsonSchema =
            parse(&json!({"definitions": {"k": {}}, "$ref": "#/definitions//k"}));
        let errors: Vec<RegistryError> = build_error(&schema).expect_err("refused");
        let expected: Vec<&str> = vec!["JSRS06013"];
        let actual: Vec<&str> = errors.iter().map(|e| e.diagnostic().code).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn missing_standard_ref_gets_no_suggestion() {
        let actual: Result<(), Vec<String>> = build_error_with(
            &json!({"$ref": "#/definitions/missing"}),
            &JsonSchemaSettings::default(),
            &[],
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "$ref \"#/definitions/missing\" at root (\"https://example.com/root.json#/definitions/missing\") does not resolve: no such location".to_string(),
        ]);
        assert_eq!(expected, actual);
    }

    /// The spelling the error of `ref_str`, the root's `$ref`, suggests: `None` without one. The
    /// root is `https://example.com/root.json`, with `a%20b/c`, `100%/c`, `List[Item]` and `A<B>`
    /// under `$defs`, `/pets` under `paths`, and an anchor.
    fn suggested(ref_str: &str) -> Option<String> {
        let schema: JsonSchema = parse_with(
            &json!({
                "$ref": ref_str,
                "$defs": {
                    "a b/c": {}, "100%/c": {}, "A<B>": {"$anchor": "here"},
                    "embedded": {"$id": "sub/embedded.json", "$defs": {"x/y": {}}}
                },
                "definitions": {"product": {}},
                "paths": {"/pets": {"type": "string"}}
            }),
            &lenient_refs(),
        );
        let errors: Vec<RegistryError> = Registry::builder()
            .base_uri("https://example.com/root.json")
            .build(&schema)
            .err()
            .map_or_else(Vec::new, super::ErrorList::into_vec);
        errors.into_iter().find_map(|error| match error {
            RegistryError::NonStandardRef { suggestion, .. } => Some(suggestion),
            _ => None,
        })
    }

    #[test]
    fn suggested_spelling_is_a_uri_reference_to_a_schema_that_exists() {
        let cases: [(&str, Option<&str>); 24] = [
            // Encoded as a fragment holds it.
            ("#/$defs/a%20b/c", Some("#/$defs/a%20b~1c")),
            ("#/$defs/a b/c", Some("#/$defs/a%20b~1c")),
            ("#/$defs/100%25/c", Some("#/$defs/100%25~1c")),
            ("#$defs/A<B>", Some("#/$defs/A%3CB%3E")),
            // An empty token that is part of a key is kept.
            ("#/paths//pets", Some("#/paths/~1pets")),
            ("#/$defs//A%3CB%3E", Some("#/$defs/A%3CB%3E")),
            // Below an embedded resource, from its root.
            (
                "sub/embedded.json#/$defs/x/y",
                Some("sub/embedded.json#/$defs/x~1y"),
            ),
            // A `/` after a file name, before a pointer, an anchor or nothing.
            (
                "root.json/#/definitions/product",
                Some("root.json#/definitions/product"),
            ),
            ("root.json/#here", Some("root.json#here")),
            ("root.json/#", Some("root.json")),
            ("root.json/#/", Some("root.json")),
            // A document that is not loaded may be of any draft, so its fragment is kept.
            (
                "other.json/#/definitions/x",
                Some("other.json#/definitions/x"),
            ),
            (
                "other.json/#definitions/x",
                Some("other.json#definitions/x"),
            ),
            ("other.json#definitions/x", None),
            ("other.json#/definitions//x", None),
            // The document is loaded and has nothing there.
            ("root.json/#/definitions/missing", None),
            ("root.json/#missing", None),
            ("#definitions/missing", None),
            ("#/definitions//missing", None),
            // Not a schema.
            ("#/definitions/", None),
            // No file name before the `/`.
            ("https://example.com/#/definitions/x", None),
            ("https://example.com/dir/#/definitions/x", None),
            ("../#/definitions/x", None),
            ("./#/definitions/x", None),
        ];
        let expected: Vec<(&str, Option<String>)> = cases
            .iter()
            .map(|(ref_str, hint)| (*ref_str, hint.map(str::to_string)))
            .collect();
        let actual: Vec<(&str, Option<String>)> = cases
            .iter()
            .map(|(ref_str, _)| (*ref_str, suggested(ref_str)))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn encode_disallowed_keeps_brackets_only_in_the_authority() {
        let references: [&str; 5] = [
            "#/$defs/List[Item]",
            "#/$defs/Map<K[]>",
            "http://[::1]:80/a[0]?b[]",
            "//[::1]/a b",
            "a:b[0]",
        ];
        let expected: Vec<Option<String>> = [
            "#/$defs/List%5BItem%5D",
            "#/$defs/Map%3CK%5B%5D%3E",
            "http://[::1]:80/a%5B0%5D?b%5B%5D",
            "//[::1]/a%20b",
            "a:b%5B0%5D",
        ]
        .iter()
        .map(|encoded| Some((*encoded).to_string()))
        .collect();
        let actual: Vec<Option<String>> = references.iter().map(|r| encode_disallowed(r)).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_resolves_ref_with_square_brackets() {
        let schema: JsonSchema = parse_with(
            &json!({"$defs": {"List[Item]": {"type": "string"}}, "$ref": "#/$defs/List[Item]"}),
            &lenient_refs(),
        );
        let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile");
        let expected: [bool; 2] = [true, false];
        let actual: [bool; 2] = [json!("s"), json!(1)].map(|i| compiled.is_valid(&i));
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_booleans_reads_a_document_a_ref_loads() {
        let draft_4: &str = "http://json-schema.org/draft-04/schema#";
        let root: Value = json!({"$schema": draft_4, "$ref": "b.json"});
        let loaded: Value = json!({"$schema": draft_4, "properties": {"a": false}});
        let verdict = |lenient: bool| -> Result<bool, Vec<String>> {
            let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
                .lenient_booleans(lenient)
                .build();
            let schema: JsonSchema = parse_with(&root, &settings);
            let registry: Registry<'_> = Registry::builder()
                .base_uri("https://example.com/root.json")
                .document("https://example.com/b.json", loaded.clone())
                .build(&schema)
                .map_err(|errors| {
                    errors
                        .into_vec()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<String>>()
                })?;
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile");
            Ok(compiled.is_valid(&json!({"a": 1})))
        };
        let expected: [Result<bool, Vec<String>>; 2] = [
            Err(vec!["$ref \"b.json\" at root (\"https://example.com/b.json\") does not resolve: \"https://example.com/b.json\" is not a valid schema: invalid \"properties\" value {\"a\":false} at root: expected an object whose values are schemas (objects); boolean schemas came in draft 6: set JsonSchemaSettings::lenient_booleans to read true as {} and false as {\"not\": {}}".to_string()]),
            Ok(false),
        ];
        let actual: [Result<bool, Vec<String>>; 2] = [false, true].map(verdict);
        assert_eq!(expected, actual);
    }

    #[test]
    fn spelling_hint_joins_a_key_of_at_most_32_tokens() {
        // In a map of schemas, and under an unknown keyword.
        let hint = |keyword: &str, tokens: usize| -> Option<String> {
            let key: String = vec!["k"; tokens].join("/");
            let schema: JsonSchema = parse(&json!({
                (keyword): {(key.as_str()): {"type": "string"}},
                "$ref": format!("#/{keyword}/{key}")
            }));
            Registry::new(&schema)
                .err()
                .map_or_else(Vec::new, super::ErrorList::into_vec)
                .into_iter()
                .find_map(|error| match error {
                    RegistryError::NonStandardRef { suggestion, .. } => Some(suggestion),
                    _ => None,
                })
        };
        let joined: String = vec!["k"; 32].join("~1");
        let expected: [Option<String>; 4] = [
            Some(format!("#/$defs/{joined}")),
            None,
            Some(format!("#/x-defs/{joined}")),
            None,
        ];
        let actual: [Option<String>; 4] = [
            hint("$defs", 32),
            hint("$defs", 33),
            hint("x-defs", 32),
            hint("x-defs", 33),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn spelling_hints_walk_the_refs_not_the_document() {
        // Every `$ref` misses: `n` and `4n` of them, in a document that grows with them. Each
        // costs the steps of its own pointer, so 4 times as many steps, and none reads the
        // document.
        let steps = |n: usize, prefix: &str| -> usize {
            let defs: serde_json::Map<String, Value> =
                (0..n).map(|i| (format!("k/{i}"), json!({}))).collect();
            let properties: serde_json::Map<String, Value> = (0..n)
                .map(|i| (format!("p{i}"), json!({"$ref": format!("{prefix}{i}")})))
                .collect();
            let schema: JsonSchema = parse(&json!({"$defs": defs, "properties": properties}));
            HINT_STEPS.with(|steps| steps.set(0));
            Registry::new(&schema).expect_err("every $ref misses");
            HINT_STEPS.with(std::cell::Cell::get)
        };
        let expected: Vec<usize> = vec![250, 1000, 250, 1000];
        let actual: Vec<usize> = ["#/$defs/missing", "#/$defs/k/"]
            .into_iter()
            .flat_map(|prefix| [250, 1000].map(|n| steps(n, prefix)))
            .collect();
        assert_eq!(expected, actual);
    }
}
