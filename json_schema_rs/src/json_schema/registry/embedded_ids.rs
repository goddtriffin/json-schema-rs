//! Which given document declares a URI in an embedded `$id`: what a `$ref` to a URI that names no
//! document looks up before anything is retrieved (see DESIGN.md, *Loading*).
//!
//! The ids are those discovery registers when it adds the document ([`Builder::add_document`]), so
//! each draft's rules on what is an id are stated once. The search reads every given document, so
//! it waits for the first `$ref` that needs it.

use super::{
    Builder, DocumentRoot, OfflineRetriever, Registry, RegistryBuilder, RegistryDocumentKind,
    RegistryError, RegistryErrors, Resource, Schema, SchemaRef, Scope, Uri, parse_uri, raw_get,
    references, without_fragment,
};
use crate::json_pointer::JsonPointer;
use crate::json_schema::dialect::Dialect;
use serde_json::Value;
#[cfg(feature = "codegen")]
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

/// A parsed document: its retrieval URI and the address of its root. Two documents may be given
/// under one URI.
pub(super) type ParsedKey = (Uri, usize);

/// What tells the parsed document `schema` at `uri` from the others.
pub(super) fn parsed_key(uri: &Uri, schema: SchemaRef<'_>) -> ParsedKey {
    let address: usize = match schema {
        SchemaRef::Object(object) => std::ptr::from_ref(object).addr(),
        SchemaRef::Bool(_) => 0,
    };
    (uri.clone(), address)
}

/// The embedded `$id`s of the documents given to one or more registries, found when first needed.
pub(crate) struct EmbeddedIds<'b> {
    /// Every parsed document; `None` for one whose URI is not absolute.
    parsed: Vec<Option<(Uri, SchemaRef<'b>)>>,
    /// By the dialect a document without `$schema` is read in: that of the `$ref` that loads it.
    found: Mutex<HashMap<Dialect, Arc<Index>>>,
}

#[cfg(feature = "codegen")]
impl<'b> EmbeddedIds<'b> {
    /// The ids embedded in `parsed`: each document's retrieval URI and root.
    pub(crate) fn new<'u>(parsed: impl IntoIterator<Item = (Cow<'u, str>, SchemaRef<'b>)>) -> Self {
        EmbeddedIds {
            parsed: parsed
                .into_iter()
                .map(|(uri, schema)| Some((without_fragment(&parse_uri(&uri).ok()?), schema)))
                .collect(),
            found: Mutex::new(HashMap::new()),
        }
    }
}

impl EmbeddedIds<'_> {
    /// Whether it is about a document besides one registry's root.
    pub(super) fn holds_several(&self) -> bool {
        self.parsed.len() > 1
    }
}

/// A given document that has embedded `$id`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Given {
    /// One given parsed.
    Parsed(ParsedKey),
    /// One given as JSON, by its URI.
    Json(Uri),
}

impl Given {
    /// The document's retrieval URI.
    pub(super) fn uri(&self) -> &Uri {
        match self {
            Given::Parsed((uri, _)) | Given::Json(uri) => uri,
        }
    }
}

/// A schema that declares a URI.
#[derive(Debug, Clone)]
struct Place {
    /// The document it is in.
    document: Given,
    /// Equal for the same schemas ([`content`]) among those that declare the URI.
    class: usize,
}

/// The URIs that schemas of the given documents declare, but each document's retrieval URI.
#[derive(Debug, Default)]
pub(super) struct Index {
    /// Parsed documents first, each kind in a stable order.
    places: HashMap<Uri, Vec<Place>>,
}

/// Where a resource is in its document, and how its root is read.
#[derive(Debug, Clone)]
pub(super) struct Declared {
    pointer: Vec<String>,
    /// The id keyword of the enclosing resource, which names this one.
    id_keyword: &'static str,
    dialect: Dialect,
}

impl Declared {
    /// What the resources of one URI are compared by, read from `document`, the JSON of the
    /// document this one is in: the dialect it is read in, and its JSON without how it spells its
    /// URI (the anchor in an id's fragment counts) and its draft (`$schema`). `None` when
    /// `document` does not hold it.
    pub(super) fn content(&self, document: &Value) -> Option<(Dialect, Value)> {
        let mut schema: Value = self
            .pointer
            .iter()
            .try_fold(document, |value, segment| raw_get(value, segment))?
            .clone();
        if let Value::Object(object) = &mut schema {
            object.remove("$schema");
            let id: Option<Value> = object.remove(self.id_keyword);
            let anchor: Option<&str> = id
                .as_ref()
                .and_then(Value::as_str)
                .and_then(|id| id.split_once('#'))
                .map(|(_, anchor)| anchor)
                .filter(|anchor| !anchor.is_empty());
            if let Some(anchor) = anchor {
                object.insert(self.id_keyword.to_string(), Value::from(anchor));
            }
        }
        Some((self.dialect, schema))
    }
}

impl Registry<'_> {
    /// Each of `scopes`, as [`Declared`].
    pub(super) fn declared(&self, scopes: impl IntoIterator<Item = Scope>) -> Vec<Declared> {
        let enclosing: HashMap<Scope, Dialect> = self
            .resources
            .iter()
            .flat_map(|resource| {
                resource
                    .child_ids
                    .values()
                    .map(|child| (*child, resource.dialect))
            })
            .collect();
        scopes
            .into_iter()
            .map(|scope| {
                let resource: &Resource = &self.resources[scope.0];
                Declared {
                    pointer: resource.pointer.clone(),
                    id_keyword: enclosing
                        .get(&scope)
                        .unwrap_or(&resource.dialect)
                        .id_keyword(),
                    dialect: resource.dialect,
                }
            })
            .collect()
    }
}

/// The JSON of a document, to compare its resources by ([`Declared::content`]); `null` for one that
/// cannot be written, which holds none.
pub(super) fn document_value(root: SchemaRef<'_>) -> Value {
    match root {
        SchemaRef::Bool(value) => Value::Bool(value),
        SchemaRef::Object(schema) => serde_json::to_value(schema).unwrap_or(Value::Null),
    }
}

/// The documents of two schemas that declare the same URI and differ.
pub(super) type Differing = Box<(Uri, Uri)>;

impl<'a, 'b: 'a> Builder<'a, 'b> {
    /// The ids embedded in the documents given to this builder, one without `$schema` read in
    /// `inherited`.
    fn embedded_index(&mut self, inherited: Dialect) -> Arc<Index> {
        let (ids, root): &(Arc<EmbeddedIds<'b>>, usize) =
            self.embedded_ids.get_or_insert_with(|| {
                let parsed: Vec<Option<(Uri, SchemaRef<'b>)>> =
                    self.parsed_documents.iter().cloned().map(Some).collect();
                // The root is none of them.
                let root: usize = parsed.len();
                let found: Mutex<HashMap<Dialect, Arc<Index>>> = Mutex::new(HashMap::new());
                (Arc::new(EmbeddedIds { parsed, found }), root)
            });
        let ids: Arc<EmbeddedIds<'b>> = Arc::clone(ids);
        if self.parsed_at.is_none() {
            let mut parsed_at: HashMap<ParsedKey, usize> = self
                .parsed_documents
                .iter()
                .enumerate()
                .map(|(index, (uri, schema))| (parsed_key(uri, *schema), index))
                .collect();
            for (index, document) in ids.parsed.iter().enumerate() {
                if let Some((uri, schema)) = document
                    && index != *root
                {
                    parsed_at
                        .entry(parsed_key(uri, *schema))
                        .or_insert_with(|| {
                            self.parsed_documents.push((uri.clone(), *schema));
                            self.parsed_added.push(false);
                            self.parsed_documents.len() - 1
                        });
                }
            }
            self.parsed_at = Some(parsed_at);
        }
        let mut found = ids.found.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = found.get(&inherited) {
            return Arc::clone(index);
        }
        let index: Index = self
            .find_embedded_ids(&ids.parsed, inherited)
            .unwrap_or_else(|errors| {
                unreachable!("the URIs were read when they were given: {errors}")
            });
        let index: Arc<Index> = Arc::new(index);
        found.insert(inherited, Arc::clone(&index));
        index
    }

    /// Adds each of `parsed`, and each document given as JSON, to a builder of its own, and lists
    /// the resources that gives. Nothing is retrieved for it. A document that cannot be read has
    /// none: a `$ref` that names it reports why.
    fn find_embedded_ids(
        &self,
        parsed: &[Option<(Uri, SchemaRef<'b>)>],
        inherited: Dialect,
    ) -> Result<Index, RegistryErrors> {
        let mut finder: Builder<'b, 'b> = Builder::new(RegistryBuilder {
            base_uri: Some(self.root_base.to_string()),
            documents: self.documents.clone(),
            parsed_documents: parsed
                .iter()
                .flatten()
                .map(|(uri, schema)| (uri.to_string(), *schema))
                .collect(),
            retriever: Box::new(OfflineRetriever),
            settings: self.lenient_settings(),
            vocabularies: self.vocabularies.clone(),
            ..RegistryBuilder::default()
        })?;
        finder.openapi.clone_from(&self.openapi);
        // Documents read already, custom metaschemas among them.
        finder.fetched.clone_from(&self.fetched);
        let mut roots: Vec<(Given, DocumentRoot<'b>)> = Vec::new();
        for (uri, schema) in parsed.iter().flatten() {
            let document: Given = Given::Parsed(parsed_key(uri, *schema));
            roots.push((document, DocumentRoot::Borrowed(*schema)));
        }
        for uri in &self.given_json {
            let Ok(uri) = parse_uri(uri) else {
                unreachable!("a given document's URI was read when it was given");
            };
            let fetched: Result<Arc<Schema>, RegistryError> =
                finder.fetch(&uri, Some(inherited.spec_version));
            match fetched {
                Ok(schema) => roots.push((Given::Json(uri), DocumentRoot::Owned(schema))),
                Err(error) => log::debug!("not searched for embedded ids: {error}"),
            }
        }
        let mut found: HashMap<Uri, Vec<(usize, Declared)>> = HashMap::new();
        for (index, (document, root)) in roots.iter_mut().enumerate() {
            for (uri, declared) in finder.resources_of(document, root, inherited) {
                found.entry(uri).or_default().push((index, declared));
            }
        }
        // Only a document that shares a URI with another is written as JSON.
        let mut written: HashMap<usize, Value> = HashMap::new();
        let mut places: HashMap<Uri, Vec<Place>> = HashMap::with_capacity(found.len());
        for (uri, schemas) in found {
            let several: bool = schemas.len() > 1;
            let mut classes: HashMap<Result<(Dialect, Value), usize>, usize> = HashMap::new();
            let places: &mut Vec<Place> = places.entry(uri).or_default();
            for (index, declared) in schemas {
                let (document, root) = &roots[index];
                let class: usize = if several {
                    let json: &Value = written
                        .entry(index)
                        .or_insert_with(|| document_value(root.schema_ref()));
                    let next: usize = classes.len();
                    // One without content is like no other.
                    let content: Result<(Dialect, Value), usize> =
                        declared.content(json).ok_or(index);
                    *classes.entry(content).or_insert(next)
                } else {
                    0
                };
                places.push(Place {
                    document: document.clone(),
                    class,
                });
            }
        }
        Ok(Index { places })
    }
}

impl<'b> Builder<'b, 'b> {
    /// The resources that adding `document`, whose root is `root`, gives, by URI, but the one its
    /// retrieval URI names. The builder forgets them again; `root` becomes the root as it was read.
    fn resources_of(
        &mut self,
        document: &Given,
        root: &mut DocumentRoot<'b>,
        inherited: Dialect,
    ) -> Vec<(Uri, Declared)> {
        let kind: RegistryDocumentKind = match document {
            Given::Parsed(_) => RegistryDocumentKind::Parsed,
            Given::Json(_) => RegistryDocumentKind::Loaded,
        };
        self.add_document(
            document.uri().clone(),
            root.clone(),
            Some(inherited),
            Some(kind),
        );
        // One nested past the limit is only partly read.
        let read: bool = self.too_deep.take().is_none();
        if let Some(document) = self.registry.documents.pop() {
            *root = document.root;
        }
        // Taken, not cleared: clearing a map costs its largest size so far.
        let mut named: Vec<(Uri, Scope)> = std::mem::take(&mut self.by_uri)
            .into_iter()
            .filter(|(uri, _)| read && uri != document.uri())
            .collect();
        named.sort_unstable_by_key(|(_, scope)| *scope);
        let declared: Vec<Declared> = self
            .registry
            .declared(named.iter().map(|(_, scope)| *scope));
        self.registry.resources.clear();
        self.pending.clear();
        self.errors.clear();
        self.walks.clear();
        self.detached_at = HashMap::new();
        self.discovered_unknown = HashSet::new();
        self.schema_content = HashMap::new();
        named
            .into_iter()
            .map(|(uri, _)| uri)
            .zip(declared)
            .collect()
    }
}

impl<'a, 'b: 'a> Builder<'a, 'b> {
    /// Loads the given document that declares `uri` in an embedded `$id`, for a `$ref` in a
    /// resource of `referrer`, and returns the resource with that URI; `None` when no document
    /// does. With several it is the first, when their schemas are the same.
    pub(super) fn load_embedded(
        &mut self,
        uri: &Uri,
        referrer: Dialect,
    ) -> Result<Option<Scope>, Differing> {
        let index: Arc<Index> = self.embedded_index(referrer);
        let mut waiting = index
            .places
            .get(uri)
            .into_iter()
            .flatten()
            .filter_map(|place| Some((place, self.unloaded(&place.document)?)));
        let Some((first, load)) = waiting.next() else {
            return Ok(None);
        };
        if let Some((second, _)) = waiting.find(|(place, _)| place.class != first.class) {
            return Err(Box::new((
                first.document.uri().clone(),
                second.document.uri().clone(),
            )));
        }
        self.searched_from
            .get_or_insert(self.registry.documents.len());
        match load {
            Unloaded::Parsed(index) => self.add_parsed(index, referrer),
            Unloaded::Json => {
                // One that does not parse is not in the index.
                self.load(first.document.uri(), referrer).ok();
            }
        }
        Ok(self.by_uri.get(uri).copied())
    }

    /// Whether a given document not loaded declares `uri` for another schema than the resource
    /// `known` has: the two documents. Asked for a `$ref` from another document than that of
    /// `known`, and only when that one was loaded once embedded `$id`s were searched: the `$ref`
    /// would have found both, had it come first ([`Builder::load_embedded`]).
    pub(super) fn differs_from_unloaded(
        &mut self,
        uri: &Uri,
        known: Scope,
        from: Scope,
    ) -> Result<(), Differing> {
        let resource: &Resource = &self.registry.resources[known.0];
        let document: usize = resource.document;
        if self.searched_from.is_none_or(|first| document < first)
            || self.registry.resources[from.0].document == document
            || self.names_given(uri)
        {
            return Ok(());
        }
        let dialect: Dialect = self.registry.resources[from.0].dialect;
        let index: Arc<Index> = self.embedded_index(dialect);
        let places: &[Place] = index.places.get(uri).map_or(&[], Vec::as_slice);
        let scope: Scope = self.registry.documents[document].scope;
        let loaded: &Uri = &self.registry.resources[scope.0].uri;
        let Some(at) = places
            .iter()
            .position(|place| place.document.uri() == loaded)
        else {
            return Ok(());
        };
        let other: Option<usize> = places.iter().position(|place| {
            place.class != places[at].class && self.unloaded(&place.document).is_some()
        });
        match other {
            Some(other) => Err(Box::new((
                places[at.min(other)].document.uri().clone(),
                places[at.max(other)].document.uri().clone(),
            ))),
            None => Ok(()),
        }
    }

    /// How to load `document`; `None` when it is loaded, or not given to this builder (another
    /// one's, or its root).
    fn unloaded(&self, document: &Given) -> Option<Unloaded> {
        match document {
            Given::Parsed(key) => self
                .parsed_at
                .as_ref()?
                .get(key)
                .copied()
                .filter(|index| !self.parsed_added[*index])
                .map(Unloaded::Parsed),
            Given::Json(uri) => (!self.by_uri.contains_key(uri)).then_some(Unloaded::Json),
        }
    }

    /// Checks the resources whose URI more than one document declares: a `$ref` that needs the URI
    /// is an error when their schemas differ. One inside a copy that names the copy itself does not
    /// need it.
    pub(super) fn check_copies(&mut self) {
        if self.copies.is_empty() {
            return;
        }
        let declared: Vec<Declared> = self
            .registry
            .declared(self.copies.iter().flat_map(|(first, copy)| [*first, *copy]));
        let mut written: HashMap<usize, Value> = HashMap::new();
        let mut contents = declared
            .iter()
            .zip(self.copies.iter().flat_map(|(first, copy)| [*first, *copy]))
            .map(|(declared, scope)| {
                let document: usize = self.registry.resources[scope.0].document;
                let json: &Value = written.entry(document).or_insert_with(|| {
                    document_value(self.registry.documents[document].root.schema_ref())
                });
                declared.content(json)
            });
        let mut differing: HashMap<&Uri, Differing> = HashMap::new();
        for (first, copy) in &self.copies {
            let (Some(one), Some(other)) = (contents.next(), contents.next()) else {
                unreachable!("two contents for each pair");
            };
            if one.is_none() || one != other {
                let uri_of = |scope: Scope| -> Uri {
                    let document: usize = self.registry.resources[scope.0].document;
                    let scope: Scope = self.registry.documents[document].scope;
                    self.registry.resources[scope.0].uri.clone()
                };
                differing
                    .entry(&self.registry.resources[first.0].uri)
                    .or_insert_with(|| Box::new((uri_of(*first), uri_of(*copy))));
            }
        }
        if differing.is_empty() {
            return;
        }
        // The `$ref`s that need one of them, each once per resource it is written in.
        let mut needing: BTreeMap<(Scope, String), &Uri> = BTreeMap::new();
        for (index, resource) in self.registry.resources.iter().enumerate() {
            for reference in resource.refs.keys() {
                let Ok(target) = self.registry.target_uri(Scope(index), reference) else {
                    continue;
                };
                if let Some((uri, _)) = differing.get_key_value(&without_fragment(&target))
                    && **uri != resource.uri
                {
                    needing.insert((Scope(index), reference.clone()), *uri);
                }
            }
        }
        if needing.is_empty() {
            return;
        }
        let mut errors: Vec<RegistryError> = Vec::with_capacity(needing.len());
        let mut report = |reference: &str, uri: &Uri, location: String| {
            let (first, second) = &*differing[uri];
            errors.push(RegistryError::DifferingCopies {
                ref_str: reference.to_string(),
                location,
                uri: uri.to_string(),
                first: first.to_string(),
                second: second.to_string(),
            });
        };
        for walk in 0..self.walks.len() {
            self.replay_nodes(walk, |_, scope, node, location| {
                let dialect: Dialect = self.registry.resources[scope.0].dialect;
                for reference in references(node, dialect) {
                    if let Some(uri) = needing.remove(&(scope, reference.to_string())) {
                        report(reference, uri, location());
                    }
                }
            });
        }
        // Entries, and `$ref`s in values that only another `$ref` makes a schema.
        for ((scope, reference), uri) in needing {
            let pointer: &[String] = &self.registry.resources[scope.0].pointer;
            let pointer: JsonPointer = JsonPointer::from(pointer.to_vec());
            report(&reference, uri, pointer.to_string());
        }
        self.errors.extend(errors);
    }
}

/// A given document still to be loaded.
#[derive(Debug, Clone, Copy)]
enum Unloaded {
    /// The parsed document at this index.
    Parsed(usize),
    /// One given as JSON.
    Json,
}

#[cfg(test)]
mod tests {
    use super::super::{Registry, RegistryError, RegistryErrors, Retrieve, RetrieveError};
    use crate::json_schema::{JsonSchemaSettings, Schema};
    use crate::validator::CompiledSchema;
    use serde_json::{Value, json};
    use std::cell::RefCell;

    /// A retriever that holds `documents` and records each URI it is asked for.
    struct Recorder<'d> {
        documents: &'d [(&'d str, Value)],
        asked: RefCell<Vec<String>>,
    }

    impl Retrieve for Recorder<'_> {
        fn retrieve(&self, uri: &str) -> Result<Value, RetrieveError> {
            self.asked.borrow_mut().push(uri.to_string());
            self.documents
                .iter()
                .find(|(known, _)| *known == uri)
                .map(|(_, document)| document.clone())
                .ok_or_else(|| RetrieveError::NotFound {
                    uri: uri.to_string(),
                })
        }
    }

    /// What a build gives: the verdict on each instance or the errors, and the URIs retrieved.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Outcome {
        verdicts: Result<Vec<bool>, Vec<RegistryError>>,
        retrieved: Vec<String>,
    }

    fn schema(value: &Value) -> Schema {
        Schema::new_from_serde_value(value, &JsonSchemaSettings::default()).expect("schema")
    }

    /// The outcomes for `root` with the documents `given`, first as JSON, then parsed, and a
    /// retriever that holds `remote`.
    fn outcomes(
        root: &Value,
        given: &[(&str, Value)],
        remote: &[(&str, Value)],
        instances: &[Value],
    ) -> [Outcome; 2] {
        let root: Schema = schema(root);
        let parsed: Vec<(&str, Schema)> = given
            .iter()
            .map(|(uri, document)| (*uri, schema(document)))
            .collect();
        [false, true].map(|as_parsed| {
            let recorder: Recorder<'_> = Recorder {
                documents: remote,
                asked: RefCell::new(Vec::new()),
            };
            let mut builder = Registry::builder().retriever(&recorder);
            if as_parsed {
                for (uri, document) in &parsed {
                    builder = builder.parsed_document(*uri, document);
                }
            } else {
                for (uri, document) in given {
                    builder = builder.document(*uri, document.clone());
                }
            }
            let verdicts: Result<Vec<bool>, Vec<RegistryError>> = builder
                .build(&root)
                .map_err(RegistryErrors::into_vec)
                .map(|registry| {
                    let compiled: CompiledSchema =
                        CompiledSchema::new(&registry).expect("compile schema");
                    instances.iter().map(|i| compiled.is_valid(i)).collect()
                });
            Outcome {
                verdicts,
                retrieved: recorder.asked.take(),
            }
        })
    }

    /// Both outcomes, when they are the same: these verdicts, and nothing retrieved.
    fn offline(verdicts: &[bool]) -> [Outcome; 2] {
        [(); 2].map(|()| Outcome {
            verdicts: Ok(verdicts.to_vec()),
            retrieved: Vec::new(),
        })
    }

    /// Both outcomes, when they are the same: this one error, and nothing retrieved.
    fn refused(error: &RegistryError) -> [Outcome; 2] {
        [(); 2].map(|()| Outcome {
            verdicts: Err(vec![error.clone()]),
            retrieved: Vec::new(),
        })
    }

    /// `https://example.com/item`, needed at `location`, differs in the documents `first` and
    /// `second`.
    fn differing_item(location: &str, first: &str, second: &str) -> RegistryError {
        RegistryError::DifferingCopies {
            ref_str: ITEM.to_string(),
            location: location.to_string(),
            uri: ITEM.to_string(),
            first: first.to_string(),
            second: second.to_string(),
        }
    }

    const ITEM: &str = "https://example.com/item";
    const A: &str = "https://example.com/a.json";
    const B: &str = "https://example.com/b.json";

    /// A document with an embedded schema for [`ITEM`] of this type.
    fn holding(schema_type: &str) -> Value {
        json!({"$defs": {"Item": {"$id": ITEM, "type": schema_type}}})
    }

    // --- Order ---

    #[test]
    fn a_ref_finds_an_id_embedded_in_a_given_document_without_retrieving() {
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": ITEM}),
            &[(A, holding("string"))],
            &[(ITEM, json!({"type": "integer"}))],
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_document_given_under_the_uri_wins_over_an_embedded_id() {
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": ITEM}),
            &[(A, holding("integer")), (ITEM, json!({"type": "string"}))],
            &[(ITEM, json!({"type": "boolean"}))],
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parsed_documents_root_id_wins_over_an_embedded_id() {
        let expected: Outcome = Outcome {
            verdicts: Ok(vec![true, false]),
            retrieved: Vec::new(),
        };
        let [_, actual]: [Outcome; 2] = outcomes(
            &json!({"$ref": ITEM}),
            &[
                (A, holding("integer")),
                (B, json!({"$id": ITEM, "type": "string"})),
            ],
            &[],
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_uri_no_given_document_declares_is_retrieved_after_the_embedded_ones() {
        let expected: [Outcome; 2] = [(); 2].map(|()| Outcome {
            verdicts: Ok(vec![true, false]),
            retrieved: vec!["https://example.com/other".to_string()],
        });
        let actual: [Outcome; 2] = outcomes(
            &json!({"properties": {
                "o": {"$ref": "https://example.com/other"},
                "i": {"$ref": ITEM}
            }}),
            &[(A, holding("string"))],
            &[("https://example.com/other", json!({"type": "integer"}))],
            &[json!({"o": 1, "i": "s"}), json!({"o": 1, "i": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_standard_metaschema_wins_over_an_embedded_id() {
        let uri: &str = "https://json-schema.org/draft/2020-12/schema";
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": uri}),
            &[(A, json!({"$defs": {"m": {"$id": uri, "type": "string"}}}))],
            &[],
            &[json!({"type": "string"}), json!("s")],
        );
        assert_eq!(expected, actual);
    }

    /// The retrieved document declares the id in a copy of its own, met only after the search.
    #[test]
    fn a_ref_in_a_retrieved_document_finds_an_id_embedded_in_a_given_document() {
        let expected: [Outcome; 2] = [(); 2].map(|()| Outcome {
            verdicts: Ok(vec![true, false]),
            retrieved: vec!["https://example.com/other".to_string()],
        });
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": "https://example.com/other"}),
            &[(A, holding("string"))],
            &[("https://example.com/other", json!({"$ref": "item"}))],
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    // --- What is an id ---

    #[test]
    fn an_embedded_id_is_found_by_the_rules_of_its_documents_draft() {
        let drafts: [(&str, &str); 5] = [
            ("http://json-schema.org/draft-04/schema#", "id"),
            ("http://json-schema.org/draft-06/schema#", "$id"),
            ("http://json-schema.org/draft-07/schema#", "$id"),
            ("https://json-schema.org/draft/2019-09/schema", "$id"),
            ("https://json-schema.org/draft/2020-12/schema", "$id"),
        ];
        let expected: Vec<[Outcome; 2]> = vec![offline(&[true, false]); 5];
        let actual: Vec<[Outcome; 2]> = drafts
            .iter()
            .map(|(draft, id)| {
                outcomes(
                    &json!({"$schema": draft, "allOf": [{"$ref": ITEM}]}),
                    &[(
                        A,
                        json!({"$schema": draft, "definitions": {
                            "Item": {*id: ITEM, "type": "string"}
                        }}),
                    )],
                    &[],
                    &[json!("s"), json!(1)],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Each document holds an object with the URI in a place where its draft reads no id.
    #[test]
    fn what_a_draft_does_not_read_as_an_id_is_not_found() {
        let draft4: &str = "http://json-schema.org/draft-04/schema#";
        let draft7: &str = "http://json-schema.org/draft-07/schema#";
        let documents: [Value; 7] = [
            json!({"$schema": draft4, "definitions": {"i": {"$id": ITEM}}}),
            json!({"$schema": draft7, "definitions": {"i": {"id": ITEM}}}),
            json!({"$schema": draft7, "definitions": {"i": {"$id": ITEM, "$ref": "#"}}}),
            json!({"enum": [{"$id": ITEM}]}),
            json!({"const": {"$id": ITEM}}),
            json!({"x-unknown": {"i": {"$id": ITEM}}}),
            json!({"properties": {"$id": {"const": ITEM}}}),
        ];
        let expected: Vec<Vec<String>> = vec![vec![ITEM.to_string(); 2]; 7];
        let actual: Vec<Vec<String>> = documents
            .iter()
            .map(|document| {
                outcomes(
                    &json!({"$ref": ITEM}),
                    &[(A, document.clone())],
                    &[(ITEM, json!(true))],
                    &[],
                )
                .into_iter()
                .flat_map(|outcome| outcome.retrieved)
                .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_schema_is_read_in_the_draft_its_own_schema_keyword_names() {
        // Draft 4's boolean `exclusiveMinimum`, in a 2020-12 document.
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": ITEM}),
            &[(
                A,
                json!({"$defs": {"i": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "id": ITEM,
                    "$id": ITEM,
                    "minimum": 1,
                    "exclusiveMinimum": true
                }}}),
            )],
            &[],
            &[json!(2), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    /// Relative to the document's root `$id`, to the `$id` around it, and to the retrieval URI.
    #[test]
    fn a_relative_embedded_id_resolves_against_its_base() {
        let documents: [(&str, Value); 3] = [
            (
                "https://elsewhere.example/a.json",
                json!({"$id": "https://example.com/dir/", "$defs": {
                    "i": {"$id": "../item", "type": "string"}
                }}),
            ),
            (
                "https://elsewhere.example/a.json",
                json!({"$defs": {"o": {"$id": "https://example.com/outer", "$defs": {
                    "i": {"$id": "item", "type": "string"}
                }}}}),
            ),
            (
                A,
                json!({"$defs": {"i": {"$id": "item", "type": "string"}}}),
            ),
        ];
        let expected: Vec<[Outcome; 2]> = vec![offline(&[true, false]); 3];
        let actual: Vec<[Outcome; 2]> = documents
            .iter()
            .map(|document| {
                outcomes(
                    &json!({"$ref": ITEM}),
                    std::slice::from_ref(document),
                    &[],
                    &[json!("s"), json!(1)],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_is_read_in_the_embedded_schema() {
        let document: Value = json!({"$defs": {"i": {"$id": ITEM, "$defs": {
            "p": {"type": "string"},
            "n": {"$anchor": "named", "type": "integer"}
        }}}});
        let expected: [Outcome; 2] = offline(&[true, false, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"properties": {
                "p": {"$ref": "https://example.com/item#/$defs/p"},
                "n": {"$ref": "https://example.com/item#named"}
            }}),
            &[(A, document)],
            &[],
            &[
                json!({"p": "s", "n": 1}),
                json!({"p": 1}),
                json!({"n": "s"}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_schema_leads_to_one_embedded_in_a_further_document() {
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": "https://example.com/first"}),
            &[
                (
                    A,
                    json!({"$defs": {"f": {"$id": "https://example.com/first", "items": {"$ref": "second"}}}}),
                ),
                (
                    B,
                    json!({"$defs": {"s": {"$id": "https://example.com/second", "items": {"$ref": "item"}}}}),
                ),
                ("https://example.com/c.json", holding("string")),
            ],
            &[],
            &[json!([["s"]]), json!([[1]])],
        );
        assert_eq!(expected, actual);
    }

    // --- Copies ---

    #[test]
    fn a_ref_to_equal_copies_resolves() {
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": ITEM}),
            &[(A, holding("string")), (B, holding("string"))],
            &[],
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    /// The copies spell the URI and the draft in other ways, which name the same.
    #[test]
    fn copies_that_spell_their_id_differently_are_equal() {
        let expected: [Outcome; 2] = offline(&[true, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"$ref": ITEM}),
            &[
                (A, holding("string")),
                (
                    B,
                    json!({"$defs": {"x": {"$defs": {"y": {
                        "$id": "item",
                        "$schema": "https://json-schema.org/draft/2020-12/schema",
                        "type": "string"
                    }}}}}),
                ),
            ],
            &[],
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_differing_copies_names_both_documents() {
        let expected: [Outcome; 2] = refused(&differing_item("/items", A, B));
        let actual: [Outcome; 2] = outcomes(
            &json!({"items": {"$ref": ITEM}}),
            &[(A, holding("string")), (B, holding("integer"))],
            &[(ITEM, json!(true))],
            &[],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn equal_json_read_in_two_drafts_differs() {
        let in_draft = |draft: &str| -> Value {
            json!({"$schema": draft, "definitions": {"i": {"$id": ITEM, "type": "string"}}})
        };
        let expected: [Outcome; 2] = refused(&differing_item("/items", A, B));
        let actual: [Outcome; 2] = outcomes(
            &json!({"items": {"$ref": ITEM}}),
            &[
                (A, in_draft("http://json-schema.org/draft-07/schema#")),
                (B, in_draft("https://json-schema.org/draft/2020-12/schema")),
            ],
            &[],
            &[],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn differing_copies_no_ref_needs_are_no_error() {
        let mut a: Value = holding("string");
        a["type"] = json!("array");
        let mut b: Value = holding("integer");
        b["maxItems"] = json!(1);
        let expected: [Outcome; 2] = offline(&[true, false, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"allOf": [{"$ref": A}, {"$ref": B}]}),
            &[(A, a), (B, b)],
            &[],
            &[json!([]), json!("s"), json!([1, 2])],
        );
        assert_eq!(expected, actual);
    }

    /// Whichever document is loaded first, and for whichever `$ref`.
    #[test]
    fn differing_copies_are_an_error_in_every_order_of_the_refs() {
        let orders: [[&str; 3]; 4] = [[A, B, ITEM], [ITEM, A, B], [A, ITEM, B], [B, ITEM, A]];
        let expected: Vec<(usize, bool)> = vec![(1, true); 8];
        let actual: Vec<(usize, bool)> = orders
            .iter()
            .flat_map(|refs| {
                let all_of: Vec<Value> = refs.iter().map(|r| json!({"$ref": r})).collect();
                outcomes(
                    &json!({"allOf": all_of}),
                    &[(A, holding("string")), (B, holding("integer"))],
                    &[],
                    &[],
                )
            })
            .map(|outcome| {
                let errors: Vec<RegistryError> = outcome.verdicts.expect_err("copies differ");
                let differing: bool = errors
                    .iter()
                    .all(|error| matches!(error, RegistryError::DifferingCopies { .. }));
                (errors.len(), differing)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Each document's own pointer `$ref` and the copy's `$ref` to its own URI stay in the copy.
    #[test]
    fn a_reference_inside_a_copy_to_its_own_uri_stays_in_the_copy() {
        let list = |schema_type: &str| -> Value {
            json!({
                "$ref": "#/$defs/List",
                "$defs": {"List": {
                    "$id": ITEM,
                    "properties": {"v": {"type": schema_type}, "next": {"$ref": ITEM}}
                }}
            })
        };
        let expected: [Outcome; 2] = offline(&[true, false, false]);
        let actual: [Outcome; 2] = outcomes(
            &json!({"properties": {"a": {"$ref": A}, "b": {"$ref": B}}}),
            &[(A, list("string")), (B, list("integer"))],
            &[],
            &[
                json!({"a": {"next": {"v": "s"}}, "b": {"next": {"v": 1}}}),
                json!({"a": {"next": {"v": 1}}}),
                json!({"b": {"next": {"v": "s"}}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_declared_twice_in_a_document_with_a_copy_is_a_duplicate() {
        let twice: Value = json!({"$defs": {
            "i": {"$id": ITEM, "type": "string"},
            "j": {"$id": ITEM, "type": "string"}
        }});
        let expected: [Outcome; 2] = refused(&RegistryError::DuplicateId {
            uri: ITEM.to_string(),
            first: "/$defs/i".to_string(),
            second: "/$defs/j".to_string(),
        });
        let actual: [Outcome; 2] = outcomes(
            &json!({"allOf": [{"$ref": A}, {"$ref": B}]}),
            &[(A, holding("string")), (B, twice)],
            &[],
            &[],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_retrieved_document_with_a_differing_copy_is_named_too() {
        let expected: [Outcome; 2] = [(); 2].map(|()| Outcome {
            verdicts: Err(vec![differing_item("/allOf/0", A, B)]),
            retrieved: vec![B.to_string()],
        });
        let actual: [Outcome; 2] = outcomes(
            &json!({"allOf": [{"$ref": ITEM}, {"$ref": B}]}),
            &[(A, holding("string"))],
            &[(B, holding("integer"))],
            &[],
        );
        assert_eq!(expected, actual);
    }

    // --- Documents that cannot be read ---

    #[test]
    fn a_given_document_that_is_no_schema_does_not_hide_the_others() {
        let root: Schema = schema(&json!({"$ref": ITEM}));
        let registry: Registry<'_> = Registry::builder()
            .document(B, json!([1]))
            .document(A, holding("string"))
            .build(&root)
            .expect("build registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
        let expected: [bool; 2] = [true, false];
        let actual: [bool; 2] = [json!("s"), json!(1)].map(|i| compiled.is_valid(&i));
        assert_eq!(expected, actual);
    }

    /// The search reads each document once, however many `$ref`s need it.
    #[test]
    fn a_chain_through_many_embedded_ids_resolves() {
        let count: usize = 2_000;
        let given: Vec<(String, Value)> = (0..count)
            .map(|n| {
                let next: Value = json!({"$ref": format!("https://example.com/id{}", n + 1)});
                let held: Value =
                    json!({"$id": format!("https://example.com/id{n}"), "items": next});
                (
                    format!("https://example.com/doc{n}"),
                    json!({"$defs": {"i": held}}),
                )
            })
            .collect();
        let root: Schema = schema(&json!({"$ref": "https://example.com/id0"}));
        let mut builder = Registry::builder().document(
            "https://example.com/last",
            json!({"$defs": {"i": {"$id": format!("https://example.com/id{count}")}}}),
        );
        for (uri, document) in given {
            builder = builder.document(uri, document);
        }
        let expected: usize = count + 2;
        let actual: usize = builder
            .build(&root)
            .expect("build registry")
            .documents
            .len();
        assert_eq!(expected, actual);
    }
}
