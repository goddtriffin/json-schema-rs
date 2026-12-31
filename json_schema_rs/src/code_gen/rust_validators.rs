//! Self-validating generated types ([`CodeGenSettings::self_validating`]): the embedded
//! documents, the `TypeValidators` statics and the per-type validation code the Rust backend
//! emits (see DESIGN.md, *Self-validating types*).
//!
//! Each output buffer gets one `TypeValidators` static per input schema whose registry its
//! types validate through: the documents of that registry (the input, the inputs and documents
//! its `$ref`s reached) as JSON text, and one entry per type, the schema locations
//! ([`ValidationTarget`]) the type must satisfy. The static compiles everything once, on first
//! use; codegen compiles the same data before emitting it, so the generated code never meets a
//! schema error.
//!
//! What a static embeds does not depend on the machine: a document read from a file is
//! identified by its path relative to the deepest directory holding every file document
//! (`file:///schemas/pet.json`), never by its absolute path. Each static's documents are pruned
//! to what its entries' validation reads ([`embedded_prune`](super::embedded_prune)), which
//! compiles to the same validator as the documents read by construction; the suite-wide tests in
//! `embedding_check_tests` check it.
//!
//! [`CodeGenSettings::self_validating`]: super::CodeGenSettings::self_validating

use super::embedded_prune::{Kept, prune};
use super::type_graph::{TargetSources, TypeGraph, TypeId, TypeNode, UnionKind, ValidationTarget};
use super::{CodeGenError, CodeGenResult};
use crate::json_schema::{
    DialectSettings, JsonSchema, JsonSchemaSettings, ReferenceTargets, Registry,
    RegistryDocumentKind, SchemaRef, Scope,
};
use crate::validator::{
    CompiledEntries, CompiledSchema, EmbeddedDocument, EmbeddedDocumentKind, Mutations, NodeId,
    TypeValidators, validation_classes,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;

/// One embedded document, owned (the generated code borrows it as `&'static str`).
#[derive(Debug, Clone)]
struct OwnedDocument {
    uri: String,
    json: String,
    kind: EmbeddedDocumentKind,
}

/// One input's registry as generated code embeds it.
#[derive(Debug, Clone)]
pub(crate) struct EmbeddedSet {
    /// The dialect settings retrieved documents are parsed with (`None`: the defaults).
    settings: Option<DialectSettings>,
    /// The registry's documents, the input first.
    documents: Vec<OwnedDocument>,
    /// How the URIs of documents read from files are made machine-independent.
    rebase: Arc<FileRebase>,
    /// The root document's URI and, when the root declares `$id`, its resource's URI, without
    /// fragment: entries resolve like a `$ref` written in the root, so an entry under either is
    /// embedded as its fragment alone (`#/$defs/a`).
    root_bases: Vec<String>,
    /// Per document URI as read, where an id opens a resource (JSON Pointer segments): the
    /// pruned document keeps those ids on the path to a compiled schema.
    resources: HashMap<String, Vec<Vec<String>>>,
    /// Whether the documents are embedded unpruned: two declare the same URI, and equal schemas
    /// could be pruned to different ones.
    whole: bool,
    /// The changes the types make to a value before they validate it.
    mutations: Mutations,
}

/// Maps the `file:` URIs of documents (and of the schemas in them) to their path relative to the
/// deepest directory holding every `file:` document of the generation: with
/// `file:///home/ada/api/schemas/` as that directory, `file:///home/ada/api/schemas/pet.json`
/// becomes `file:///pet.json` on every machine. Relative references between the documents
/// resolve exactly as before, since every one moves by the same prefix. A registry with an id or
/// reference that would resolve differently after the move (an absolute `file:` URI or path, a
/// `..` past the common directory) keeps its URIs as read ([`Registry::moves_with`]).
#[derive(Debug, Default)]
struct FileRebase {
    /// The common directory, ending in `/`; `None` without `file:` documents.
    root: Option<String>,
}

impl FileRebase {
    fn new<'u>(uris: impl Iterator<Item = &'u str>) -> FileRebase {
        let mut root: Option<&str> = None;
        for uri in uris.filter(|uri| uri.starts_with("file:")) {
            let directory: &str = uri.rfind('/').map_or(uri, |end| &uri[..=end]);
            root = Some(match root {
                None => directory,
                Some(current) => {
                    let common: usize = current
                        .bytes()
                        .zip(directory.bytes())
                        .take_while(|(a, b)| a == b)
                        .count();
                    let prefix: &str = &current[..common];
                    prefix.rfind('/').map_or("", |end| &prefix[..=end])
                }
            });
        }
        FileRebase {
            root: root
                .filter(|root| root.len() > "file:".len())
                .map(str::to_string),
        }
    }

    /// `uri` with the common directory replaced by `file:///`.
    fn apply(&self, uri: &str) -> String {
        match &self.root {
            Some(root) if uri.starts_with(root.as_str()) => {
                format!("file:///{}", &uri[root.len()..])
            }
            _ => uri.to_string(),
        }
    }
}

/// The embedded documents of every input's registry, for types that make `mutations`.
pub(crate) fn embedded_sets(
    registries: &[Registry<'_>],
    retrieval_settings: &JsonSchemaSettings,
    mutations: Mutations,
) -> CodeGenResult<Vec<EmbeddedSet>> {
    let settings: Option<DialectSettings> = non_default(retrieval_settings.dialect_settings());
    let rebase: Arc<FileRebase> = Arc::new(FileRebase::new(registries.iter().flat_map(|r| {
        r.embeddable_documents()
            .into_iter()
            .map(|document| document.uri)
    })));
    registries
        .iter()
        .map(|registry| {
            let targets: ReferenceTargets<'_> = registry.reference_targets();
            let documents: Vec<OwnedDocument> = registry
                .embeddable_documents()
                .into_iter()
                .map(|document| {
                    let json: String = registry.document_json(&document, &targets).map_err(|e| {
                        CodeGenError::EmbedSerialization {
                            uri: document.uri.to_string(),
                            reason: e.to_string(),
                        }
                    })?;
                    let kind: EmbeddedDocumentKind = match document.kind {
                        RegistryDocumentKind::Root | RegistryDocumentKind::Parsed => {
                            EmbeddedDocumentKind::Parsed(
                                document
                                    .schema
                                    .as_object()
                                    .and_then(|s| s.dialect_settings)
                                    .and_then(non_default),
                            )
                        }
                        RegistryDocumentKind::Loaded => EmbeddedDocumentKind::Loaded,
                    };
                    Ok(OwnedDocument {
                        uri: document.uri.to_string(),
                        json,
                        kind,
                    })
                })
                .collect::<CodeGenResult<Vec<OwnedDocument>>>()?;
            let document_scope: Scope = registry.root_scope();
            let resource_scope: Scope = match registry.root() {
                SchemaRef::Object(root) => registry.enter(document_scope, root),
                SchemaRef::Bool(_) => document_scope,
            };
            let mut root_bases: Vec<String> = Vec::new();
            for scope in [resource_scope, document_scope] {
                if let Some(uri) = registry.resource_uri(scope) {
                    let base: String = uri.trim_end_matches('#').to_string();
                    if !base.is_empty() && !root_bases.contains(&base) {
                        root_bases.push(base);
                    }
                }
            }
            let rebase: Arc<FileRebase> = if registry.moves_with(|uri| rebase.apply(uri)) {
                Arc::clone(&rebase)
            } else {
                log::debug!(
                    "json-schema-rs: an id or reference resolves differently under machine-independent URIs; embedding the URIs as read"
                );
                Arc::new(FileRebase::default())
            };
            let mut resources: HashMap<String, Vec<Vec<String>>> = HashMap::new();
            for (uri, pointer) in registry.resource_roots() {
                resources
                    .entry(uri.to_string())
                    .or_default()
                    .push(pointer.to_vec());
            }
            Ok(EmbeddedSet {
                settings,
                documents,
                rebase,
                root_bases,
                resources,
                whole: registry.has_copies(),
                mutations,
            })
        })
        .collect()
}

fn non_default(settings: DialectSettings) -> Option<DialectSettings> {
    (settings != DialectSettings::default()).then_some(settings)
}

/// Per type-graph node, what deduplication compares its validation by (see DESIGN.md,
/// *Self-validating types*, its **Identity** item): two nodes with equal keys validate every
/// instance identically, errors included, wherever their schemas sit. Each input's targets are
/// compiled once, from the schema objects the walk found them at (`sources`), and a target's key is
/// the [`validation_classes`] of its entry nodes. Only `candidates` (see `merge_candidates`) are
/// compiled; every other node, and every node of a registry that tracks the dynamic scope, is keyed
/// by location ([`ValidationTarget::key`]). `None` for a node without a target.
pub(crate) fn validation_keys<'r>(
    graph: &TypeGraph,
    registries: &'r [Registry<'r>],
    sources: &TargetSources<'r>,
    sets: &[EmbeddedSet],
    candidates: &[bool],
) -> CodeGenResult<Vec<Option<String>>> {
    /// One input's distinct entries, in first-use order: their URIs, their schema objects, and
    /// each URI list's index.
    #[derive(Default)]
    struct Group<'r> {
        uris: Vec<Vec<String>>,
        schemas: Vec<Vec<(&'r JsonSchema, Scope)>>,
        index: HashMap<Vec<String>, usize>,
    }
    let mut groups: BTreeMap<usize, Group<'r>> = BTreeMap::new();
    for (i, (target, &candidate)) in graph.targets.iter().zip(candidates).enumerate() {
        let Some(target) = target.as_ref().filter(|_| candidate) else {
            continue;
        };
        let group: &mut Group<'r> = groups.entry(target.schema).or_default();
        if !group.index.contains_key(&target.uris) {
            group.index.insert(target.uris.clone(), group.uris.len());
            group.uris.push(target.uris.clone());
            let id: TypeId = TypeId(u32::try_from(i).expect("fewer than 2^32 nodes"));
            group.schemas.push(sources[&id].clone());
        }
    }
    let mut compiled: Vec<(usize, CompiledEntries)> = Vec::with_capacity(groups.len());
    for (&schema, group) in &groups {
        // The schema objects in the input's own registry; the embedded documents when they do
        // not compile there (a `$ref` the registry resolved only through an entry), which
        // reports a schema the validator cannot compile as the generated static would.
        let mut entries: CompiledEntries = if let Ok(entries) =
            CompiledSchema::with_schema_entries(&registries[schema], &group.schemas)
        {
            entries
        } else {
            let set: &EmbeddedSet = &sets[schema];
            #[expect(
                clippy::redundant_closure_for_method_calls,
                reason = "the method path is bound to one `TypeValidators` lifetime; the closure is not"
            )]
            let compiled = compile(set.settings, &set.documents, &group.uris, |v| v.compile());
            compiled.map_err(|error| {
                // The candidates reach only part of the schema: compile every target of the
                // input, so one run reports every problem.
                let all: Vec<Vec<String>> = graph
                    .targets
                    .iter()
                    .flatten()
                    .filter(|target| target.schema == schema)
                    .map(|target| target.uris.clone())
                    .collect();
                #[expect(
                    clippy::redundant_closure_for_method_calls,
                    reason = "the method path is bound to one `TypeValidators` lifetime; the closure is not"
                )]
                let every = compile(set.settings, &set.documents, &all, |v| v.compile());
                CodeGenError::Batch {
                    index: schema,
                    source: Box::new(CodeGenError::SelfValidation(every.err().unwrap_or(error))),
                }
            })?
        };
        // Types that change values differently are different types (`validation_classes`).
        entries.0.mutations = sets[schema].mutations;
        compiled.push((schema, entries));
    }
    let schemas: Vec<&CompiledSchema> = compiled.iter().map(|(_, (schema, _))| schema).collect();
    let classes: Vec<Option<Vec<u32>>> = validation_classes(&schemas);
    let position: HashMap<usize, usize> = compiled
        .iter()
        .enumerate()
        .map(|(position, (schema, _))| (*schema, position))
        .collect();
    Ok(graph
        .targets
        .iter()
        .zip(candidates)
        .map(|(target, &candidate)| {
            let target: &ValidationTarget = target.as_ref()?;
            if !candidate {
                return Some(format!("location|{}", target.key()));
            }
            let at: usize = position[&target.schema];
            let Some(node_classes) = &classes[at] else {
                return Some(format!("location|{}", target.key()));
            };
            let entry: usize = groups[&target.schema].index[&target.uris];
            let nodes: &[NodeId] = &compiled[at].1.1[entry];
            let mut key: String = "validation".to_string();
            for node in nodes {
                let _ = write!(key, "|{}", node_classes[node.index()]);
            }
            Some(key)
        })
        .collect())
}

/// Where a type's validator lives in the generated code: its static and entry index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) validators: String,
    pub(crate) index: usize,
}

/// The validation code of one union: its own entry and one per branch, in branch order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnionEntries {
    pub(crate) validators: String,
    pub(crate) union: Option<usize>,
    pub(crate) variants: Vec<usize>,
    /// Per branch, the position of the variant that reads it (several branches merged into one
    /// enum share one variant).
    pub(crate) arms: Vec<usize>,
    /// The branches (positions in `variants`) of plain nullable unions: their entry is the
    /// non-null branch's, and they take `null` without validating.
    pub(crate) nullable: Vec<usize>,
}

/// The validators of one output buffer: per input schema, the entries its types use.
#[derive(Debug, Default)]
pub(crate) struct BufferValidators {
    /// Input schema → entries (URI lists) in first-use order.
    sets: BTreeMap<usize, Vec<Vec<String>>>,
    index: HashMap<(usize, Vec<String>), usize>,
    /// Named item → its entry (input schema, index).
    items: HashMap<TypeId, (usize, usize)>,
    /// `anyOf` / `oneOf` union → (input schema, its entries; `validators` is named on lookup).
    unions: HashMap<TypeId, (usize, UnionEntries)>,
}

impl BufferValidators {
    /// Registers the validators of `items` (the named items of one buffer); `unions`: whether
    /// `anyOf` / `oneOf` unions choose their variant by validation (self-validating types).
    pub(crate) fn new(graph: &TypeGraph, items: &[TypeId], unions: bool) -> BufferValidators {
        let mut out: BufferValidators = BufferValidators::default();
        for &id in items {
            let target: Option<&ValidationTarget> = graph.targets[id.index()].as_ref();
            if let Some(target) = target {
                let index: usize = out.register(target.schema, &target.uris);
                out.items.insert(id, (target.schema, index));
            }
            let TypeNode::Union(union) = graph.node(id) else {
                continue;
            };
            if !unions {
                continue;
            }
            if union.kind == UnionKind::TypeArray {
                continue;
            }
            // The variants' targets as the union's walk built them (a merged variant type may
            // carry an equivalent target elsewhere), so the union's registry resolves them; a
            // union without a target uses its first variant's registry.
            let Some(variant_targets) = graph.variant_targets.get(&id) else {
                continue;
            };
            let schema: Option<usize> = target.map(|t| t.schema).or_else(|| {
                variant_targets
                    .iter()
                    .find_map(|v| v.target.as_ref().map(|t| t.schema))
            });
            let Some(schema) = schema else {
                continue;
            };
            let union_index: Option<usize> = target.map(|_| out.items[&id].1);
            let variants: Vec<usize> = variant_targets
                .iter()
                .map(|v| {
                    // A branch with no target accepts any value (a `true` branch): the empty
                    // conjunction.
                    let uris: &[String] = v.target.as_ref().map_or(&[], |t| t.uris.as_slice());
                    out.register(schema, uris)
                })
                .collect();
            let arms: Vec<usize> = variant_targets.iter().map(|v| v.position).collect();
            let nullable: Vec<usize> = variant_targets
                .iter()
                .enumerate()
                .filter(|(_, v)| v.nullable)
                .map(|(position, _)| position)
                .collect();
            out.unions.insert(
                id,
                (
                    schema,
                    UnionEntries {
                        validators: String::new(),
                        union: union_index,
                        variants,
                        arms,
                        nullable,
                    },
                ),
            );
        }
        out
    }

    fn register(&mut self, schema: usize, uris: &[String]) -> usize {
        let key: (usize, Vec<String>) = (schema, uris.to_vec());
        if let Some(&index) = self.index.get(&key) {
            return index;
        }
        let entries: &mut Vec<Vec<String>> = self.sets.entry(schema).or_default();
        let index: usize = entries.len();
        entries.push(uris.to_vec());
        self.index.insert(key, index);
        index
    }

    /// The name of input `schema`'s static: `TYPE_VALIDATORS`, or with a numeric suffix on
    /// every one when the buffer has several.
    fn static_name(&self, schema: usize) -> String {
        if self.sets.len() == 1 {
            return "TYPE_VALIDATORS".to_string();
        }
        let position: usize = self
            .sets
            .keys()
            .position(|&s| s == schema)
            .expect("a registered schema");
        format!("TYPE_VALIDATORS{position}")
    }

    pub(crate) fn item(&self, id: TypeId) -> Option<Entry> {
        self.items.get(&id).map(|&(schema, index)| Entry {
            validators: self.static_name(schema),
            index,
        })
    }

    pub(crate) fn union(&self, id: TypeId) -> Option<UnionEntries> {
        self.unions.get(&id).map(|(schema, entries)| UnionEntries {
            validators: self.static_name(*schema),
            ..entries.clone()
        })
    }

    /// The statics, each under its lists of `items`, after compiling each one as the generated
    /// code will (an error here is a schema the validator cannot use, reported at generation
    /// time).
    pub(crate) fn render(
        &self,
        rt: &str,
        sets: &[EmbeddedSet],
        items: &ValidatedItems,
    ) -> CodeGenResult<String> {
        let mut out: String = String::new();
        for (&schema, entries) in &self.sets {
            let name: String = self.static_name(schema);
            items.render_lists(&mut out, rt, &name, sets[schema].mutations);
            let (documents, entries): (Vec<OwnedDocument>, Vec<Vec<String>>) =
                embedding(&sets[schema], entries).map_err(|e| CodeGenError::Batch {
                    index: schema,
                    source: Box::new(e),
                })?;
            let set: &EmbeddedSet = &sets[schema];
            let _ = writeln!(
                out,
                "static {name}: {rt}::TypeValidators<'static> = {rt}::TypeValidators::new("
            );
            let _ = writeln!(out, "    {},", dialect_settings_tokens(rt, set.settings));
            out.push_str("    &[\n");
            for document in &documents {
                let _ = writeln!(out, "        {rt}::EmbeddedDocument {{");
                let _ = writeln!(out, "            uri: {},", string_literal(&document.uri));
                let _ = writeln!(out, "            json: {},", raw_string(&document.json));
                let kind: String = match document.kind {
                    EmbeddedDocumentKind::Parsed(settings) => format!(
                        "{rt}::EmbeddedDocumentKind::Parsed({})",
                        dialect_settings_tokens(rt, settings)
                    ),
                    EmbeddedDocumentKind::Loaded => {
                        format!("{rt}::EmbeddedDocumentKind::Loaded")
                    }
                };
                let _ = writeln!(out, "            kind: {kind},");
                out.push_str("        },\n");
            }
            out.push_str("    ],\n    &[\n");
            for uris in &entries {
                let list: Vec<String> = uris.iter().map(|u| string_literal(u)).collect();
                let _ = writeln!(out, "        &[{}],", list.join(", "));
            }
            out.push_str("    ],\n)");
            if set.mutations.any() {
                let _ = write!(out, "\n.changing({})", mutations_tokens(rt, set.mutations));
            }
            out.push_str(";\n\n");
        }
        Ok(out)
    }
}

/// What one static embeds: its documents and its entries' URIs. Compiles `entries` against
/// `set` exactly as the generated static will (an error is a schema the validator cannot use),
/// then makes the URIs machine-independent, prunes the documents to the positions the compiled
/// schemas were built from, and writes each entry under the root resource as its fragment
/// alone. Each step keeps the validator the same by construction (see DESIGN.md, *Pruning
/// keeps validation*); the suite-wide tests in `embedding_check_tests` check it.
fn embedding(
    set: &EmbeddedSet,
    entries: &[Vec<String>],
) -> CodeGenResult<(Vec<OwnedDocument>, Vec<Vec<String>>)> {
    let (_, located) = compile(set.settings, &set.documents, entries, |v| {
        v.compile_located()
    })
    .map_err(CodeGenError::SelfValidation)?;
    let rebase = |uri: &str| -> String { set.rebase.apply(uri) };
    let mut kept: HashMap<&str, Kept<'_>> = HashMap::new();
    for document in &set.documents {
        kept.insert(document.uri.as_str(), Kept::default());
    }
    for position in &located {
        if let Some(kept) = kept.get_mut(position.uri.as_str()) {
            kept.insert(&position.pointer, position.reading);
        }
    }
    let keep_defaults: bool = set.mutations.apply_defaults;
    let whole: bool = set.whole
        || kept
            .values()
            .any(|kept| kept.enters_instances(keep_defaults));
    let documents: Vec<OwnedDocument> = set
        .documents
        .iter()
        .map(|read| {
            let uri: String = rebase(&read.uri);
            let mut value: Value =
                serde_json::from_str(&read.json).map_err(|e| CodeGenError::EmbedSerialization {
                    uri: uri.clone(),
                    reason: e.to_string(),
                })?;
            if let Some(kept) = kept.get_mut(read.uri.as_str()).filter(|_| !whole) {
                let resources: &[Vec<String>] =
                    set.resources.get(&read.uri).map_or(&[], Vec::as_slice);
                prune(&mut value, kept, resources, keep_defaults);
            }
            let json: String =
                serde_json::to_string(&value).map_err(|e| CodeGenError::EmbedSerialization {
                    uri: uri.clone(),
                    reason: e.to_string(),
                })?;
            Ok(OwnedDocument {
                uri,
                json,
                kind: read.kind,
            })
        })
        .collect::<CodeGenResult<Vec<OwnedDocument>>>()?;
    let root_bases: Vec<String> = set.root_bases.iter().map(|base| rebase(base)).collect();
    let short = |uri: &String| -> String {
        let uri: String = rebase(uri);
        root_bases
            .iter()
            .find_map(|base| {
                uri.strip_prefix(base.as_str())
                    .filter(|fragment| fragment.starts_with('#'))
            })
            .map_or_else(|| uri.clone(), str::to_string)
    };
    let entries: Vec<Vec<String>> = entries
        .iter()
        .map(|uris| uris.iter().map(short).collect())
        .collect();
    Ok((documents, entries))
}

/// The validator of `entries` over `set`'s documents as read, and over what [`embedding`]
/// embeds for them. `None` when the documents as read do not compile; an error when the embedded
/// documents do not compile, or compile to a validator [`CompiledSchema::same_validation`] tells
/// apart (its URIs mapped as embedding moves them).
#[cfg(test)]
pub(super) fn embedded_validators(
    set: &EmbeddedSet,
    entries: &[Vec<String>],
) -> Option<Result<(CompiledEntries, CompiledEntries), String>> {
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the method path is bound to one `TypeValidators` lifetime; the closure is not"
    )]
    let read: CompiledEntries =
        compile(set.settings, &set.documents, entries, |v| v.compile()).ok()?;
    let checked = || -> Result<(CompiledEntries, CompiledEntries), String> {
        let (documents, embedded_entries) = embedding(set, entries).map_err(|e| e.to_string())?;
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "the method path is bound to one `TypeValidators` lifetime; the closure is not"
        )]
        let embedded: CompiledEntries =
            compile(set.settings, &documents, &embedded_entries, |v| v.compile())
                .map_err(|e| format!("the embedded documents do not compile: {e}"))?;
        if read.1 != embedded.1
            || !read
                .0
                .same_validation(&embedded.0, |uri| set.rebase.apply(uri))
        {
            return Err(format!(
                "the embedded documents compile to another validator: {:?}",
                documents.iter().map(|d| &d.json).collect::<Vec<_>>()
            ));
        }
        Ok((read, embedded))
    };
    Some(checked())
}

/// Runs `check` on the static generated code holds for `entries` of `set`: over the documents
/// [`embedding`] embeds, changing values as `set` asks. `None` when they do not compile.
#[cfg(test)]
pub(super) fn with_embedded_static<T>(
    set: &EmbeddedSet,
    entries: &[Vec<String>],
    check: impl FnOnce(&TypeValidators<'_>) -> T,
) -> Option<T> {
    let (documents, embedded_entries) = embedding(set, entries).ok()?;
    let documents: Vec<EmbeddedDocument<'_>> = documents
        .iter()
        .map(|d| EmbeddedDocument {
            uri: &d.uri,
            json: &d.json,
            kind: d.kind,
        })
        .collect();
    let uris: Vec<Vec<&str>> = embedded_entries
        .iter()
        .map(|e| e.iter().map(String::as_str).collect())
        .collect();
    let types: Vec<&[&str]> = uris.iter().map(Vec::as_slice).collect();
    let Mutations {
        coerce_types,
        remove_additional,
        apply_defaults,
    } = set.mutations;
    let validators: TypeValidators<'_> = TypeValidators::new(set.settings, &documents, &types)
        .changing(coerce_types, remove_additional, apply_defaults);
    validators.check().ok()?;
    Some(check(&validators))
}

/// Per check (a schema `default` and the target of its type), whether the value satisfies the
/// target, as the generated type's own validation would check it. `false` for a check whose
/// schemas do not compile.
pub(crate) fn defaults_satisfy(
    sets: &[EmbeddedSet],
    checks: &[(&ValidationTarget, &Value)],
) -> Vec<bool> {
    let mut valid: Vec<bool> = vec![false; checks.len()];
    let mut by_schema: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, (target, _)) in checks.iter().enumerate() {
        by_schema.entry(target.schema).or_default().push(i);
    }
    for (schema, members) in by_schema {
        let set: &EmbeddedSet = &sets[schema];
        let entries: Vec<Vec<String>> = members.iter().map(|&i| checks[i].0.uris.clone()).collect();
        let _ = compile(set.settings, &set.documents, &entries, |v| {
            for (index, &i) in members.iter().enumerate() {
                valid[i] = v.is_valid(index, checks[i].1);
            }
            Ok(())
        });
    }
    valid
}

/// Runs `compile` on a [`TypeValidators`] over `documents` and `entries`, as the generated
/// static would.
fn compile<T>(
    settings: Option<DialectSettings>,
    documents: &[OwnedDocument],
    entries: &[Vec<String>],
    compile: impl FnOnce(&TypeValidators<'_>) -> Result<T, crate::validator::EmbeddedSchemaError>,
) -> Result<T, Arc<crate::validator::EmbeddedSchemaError>> {
    let documents: Vec<EmbeddedDocument<'_>> = documents
        .iter()
        .map(|d| EmbeddedDocument {
            uri: &d.uri,
            json: &d.json,
            kind: d.kind,
        })
        .collect();
    let uris: Vec<Vec<&str>> = entries
        .iter()
        .map(|e| e.iter().map(String::as_str).collect())
        .collect();
    let types: Vec<&[&str]> = uris.iter().map(Vec::as_slice).collect();
    compile(&TypeValidators::new(settings, &documents, &types)).map_err(Arc::new)
}

/// The items of a buffer that validate through its statics, collected as they are rendered and
/// written as lists just above the static they index (see [`BufferValidators::render`]).
#[derive(Debug, Default)]
pub(crate) struct ValidatedItems {
    /// Static → the rows of its lists.
    statics: BTreeMap<String, ValidatedRows>,
}

/// The rows of one static's lists.
#[derive(Debug, Default)]
struct ValidatedRows {
    /// `0 => Address`
    types: Vec<String>,
    /// `1 => string Name(String)`
    newtypes: Vec<String>,
    /// The newtypes again, as `1 => Name`.
    newtype_names: Vec<String>,
}

impl ValidatedItems {
    /// The item `name` gets `validate` and `TryFrom<serde_json::Value>`.
    pub(crate) fn push_type(&mut self, name: &str, entry: &Entry) {
        let Entry { validators, index } = entry;
        let rows: &mut ValidatedRows = self.statics.entry(validators.clone()).or_default();
        rows.types.push(format!("{index} => {name}"));
    }

    /// The constrained newtype `name` over `inner` gets its constructors and readers; `kind` is
    /// the form of `json_schema_rs::constrained_newtype!` it takes.
    pub(crate) fn push_newtype(&mut self, kind: &str, name: &str, inner: &str, entry: &Entry) {
        let Entry { validators, index } = entry;
        let rows: &mut ValidatedRows = self.statics.entry(validators.clone()).or_default();
        rows.newtypes
            .push(format!("{index} => {kind} {name}({inner})"));
        rows.newtype_names.push(format!("{index} => {name}"));
    }

    /// Appends the lists of the static `validators`: one `json_schema_rs::self_validating_types!`
    /// and one `json_schema_rs::constrained_newtypes!`, then one
    /// `json_schema_rs::newtypes_from_json!` when the types make `mutations` (only a
    /// `TryFrom<serde_json::Value>` changes a value). A list without rows is left out.
    fn render_lists(&self, out: &mut String, rt: &str, validators: &str, mutations: Mutations) {
        let Some(ValidatedRows {
            types,
            newtypes,
            newtype_names,
        }) = self.statics.get(validators)
        else {
            return;
        };
        for (list, rows, written) in [
            ("self_validating_types", types, true),
            ("constrained_newtypes", newtypes, true),
            ("newtypes_from_json", newtype_names, mutations.any()),
        ] {
            if rows.is_empty() || !written {
                continue;
            }
            let _ = writeln!(out, "{rt}::{list}!({validators} {{");
            for row in rows {
                let _ = writeln!(out, "    {row},");
            }
            out.push_str("});\n\n");
        }
    }
}

/// One variant of a generated union.
pub(crate) struct UnionVariant {
    pub(crate) name: String,
    /// Its Rust type.
    pub(crate) ty: String,
    /// It reads through `json_schema_rs::integer` (an integer type, or a container of them).
    pub(crate) integers: bool,
}

/// The `Deserialize` of an `anyOf` / `oneOf` union: one
/// `json_schema_rs::deserialize_validated!`, whose runtime reads the variant validation recorded
/// for the value, else buffers the value and takes the first variant whose branch it satisfies
/// (for `oneOf`, the one) and that deserializes. Each arm reads the variant of the branches at
/// its positions. A union on an in-place loop (`in_place_loop`, see
/// [`in_place_loops`](super::type_graph::passes::in_place_loops)) gets a trailing
/// `in_place_loop`, so its runtime fails a read of a value it is already reading. The branches
/// of plain nullable unions are listed after `nullable` (see
/// [`VariantTarget::nullable`](super::type_graph::VariantTarget::nullable)).
pub(crate) fn render_union_deserialize(
    rt: &str,
    name: &str,
    kind: UnionKind,
    entries: &UnionEntries,
    variants: &[UnionVariant],
    in_place_loop: bool,
) -> String {
    let mode: &str = match kind {
        UnionKind::OneOf => "OneOf",
        UnionKind::AnyOf | UnionKind::TypeArray => "AnyOf",
    };
    let union: String = entries
        .union
        .map_or_else(|| "None".to_string(), |i| format!("Some({i})"));
    let indexes: Vec<String> = entries.variants.iter().map(usize::to_string).collect();
    // The arm positions of each variant, gathered once (not a scan of every arm per variant).
    let mut variant_arms: Vec<Vec<String>> = vec![Vec::new(); variants.len()];
    for (position, &variant) in entries.arms.iter().enumerate() {
        if let Some(arms) = variant_arms.get_mut(variant) {
            arms.push(position.to_string());
        }
    }
    // The branches of plain nullable unions, which take `null` without validating.
    let nullable: String = if entries.nullable.is_empty() {
        String::new()
    } else {
        let positions: Vec<String> = entries.nullable.iter().map(usize::to_string).collect();
        format!(" nullable [{}],", positions.join(", "))
    };
    let mut out: String = String::new();
    let _ = writeln!(
        out,
        "{rt}::deserialize_validated!({name}, {}, {mode}, {union}, [{}],{nullable} {{",
        entries.validators,
        indexes.join(", ")
    );
    for (
        i,
        UnionVariant {
            name: variant,
            ty,
            integers,
        },
    ) in variants.iter().enumerate()
    {
        // The branches this variant reads (several when merged into one enum).
        let arm: String = if i + 1 == variants.len() {
            "_".to_string()
        } else {
            variant_arms[i].join(" | ")
        };
        let with: String = if *integers {
            format!(" = with({rt}::integer::deserialize)")
        } else {
            String::new()
        };
        let _ = writeln!(out, "    {arm} => {variant}({ty}{with}),");
    }
    out.push_str(if in_place_loop {
        "}, in_place_loop);\n\n"
    } else {
        "});\n\n"
    });
    out
}

/// A Rust string literal for `s`.
fn string_literal(s: &str) -> String {
    format!("{s:?}")
}

/// A raw string literal for `s`, with as many `#` as it needs.
pub(crate) fn raw_string(s: &str) -> String {
    let mut hashes: usize = 0;
    loop {
        let closing: String = format!("\"{}", "#".repeat(hashes));
        if !s.contains(&closing) {
            break;
        }
        hashes += 1;
    }
    let fence: String = "#".repeat(hashes);
    format!("r{fence}\"{s}\"{fence}")
}

/// The arguments of `TypeValidators::changing`.
fn mutations_tokens(rt: &str, mutations: Mutations) -> String {
    let field = |value: Option<String>| -> String {
        value.map_or_else(|| "None".to_string(), |v| format!("Some({v})"))
    };
    format!(
        "{}, {}, {}",
        field(
            mutations
                .coerce_types
                .map(|v| format!("{rt}::CoerceTypes::{v:?}"))
        ),
        field(
            mutations
                .remove_additional
                .map(|v| format!("{rt}::RemoveAdditional::{v:?}"))
        ),
        mutations.apply_defaults
    )
}

/// `None`, or the `DialectSettings` struct literal.
fn dialect_settings_tokens(rt: &str, settings: Option<DialectSettings>) -> String {
    let Some(s) = settings else {
        return "None".to_string();
    };
    let field = |value: Option<String>| -> String {
        value.map_or_else(|| "None".to_string(), |v| format!("Some({v})"))
    };
    format!(
        "Some({rt}::DialectSettings {{ forced_spec_version: {}, default_spec_version: {}, format_mode: {}, content_mode: {}, unknown_formats: {}, integer_semantics: {}, exclusive_bounds: {}, ref_siblings: {}, lenient_refs: {}, lenient_booleans: {}, lenient_draft3_keywords: {} }})",
        field(
            s.forced_spec_version
                .map(|v| format!("{rt}::SpecVersion::{v:?}"))
        ),
        field(
            s.default_spec_version
                .map(|v| format!("{rt}::SpecVersion::{v:?}"))
        ),
        field(s.format_mode.map(|v| format!("{rt}::FormatMode::{v:?}"))),
        field(s.content_mode.map(|v| format!("{rt}::ContentMode::{v:?}"))),
        field(
            s.unknown_formats
                .map(|v| format!("{rt}::UnknownFormats::{v:?}"))
        ),
        field(
            s.integer_semantics
                .map(|v| format!("{rt}::IntegerSemantics::{v:?}"))
        ),
        field(
            s.exclusive_bounds
                .map(|v| format!("{rt}::ExclusiveBounds::{v:?}"))
        ),
        field(s.ref_siblings.map(|v| format!("{rt}::RefSiblings::{v:?}"))),
        s.lenient_refs,
        s.lenient_booleans,
        s.lenient_draft3_keywords,
    )
}

#[cfg(test)]
mod tests {
    use super::{EmbeddedSet, FileRebase, compile, embedded_sets, embedding};
    use crate::json_schema::{InputFormat, JsonSchemaSettings, Registry, Schema};
    use crate::validator::{CompiledEntries, Mutations};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    /// The embedded documents carry a custom metaschema, so the static validates with its
    /// vocabularies (here format assertion), as the library does.
    #[test]
    fn embedded_documents_validate_with_a_custom_metaschemas_vocabularies() {
        let meta: Value = json!({
            "$id": "https://example.com/meta",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
                "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
            },
            "$dynamicAnchor": "meta"
        });
        let schema: Schema = Schema::new_from_serde_value(
            &json!({"$schema": "https://example.com/meta", "type": "string", "format": "ipv4"}),
            &JsonSchemaSettings::default(),
        )
        .expect("parses");
        let documents: BTreeMap<String, Value> =
            BTreeMap::from([("https://example.com/meta".to_string(), meta)]);
        let registry: Registry<'_> = Registry::builder()
            .retriever(documents)
            .build(&schema)
            .expect("builds");
        let sets: Vec<EmbeddedSet> = embedded_sets(
            &[registry],
            &JsonSchemaSettings::default(),
            Mutations::default(),
        )
        .expect("embeds");
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "the method path is bound to one `TypeValidators` lifetime; the closure is not"
        )]
        let (compiled, nodes): CompiledEntries = compile(
            sets[0].settings,
            &sets[0].documents,
            &[vec!["json-schema:///#".to_string()]],
            |v| v.compile(),
        )
        .expect("compiles");
        let expected: bool = false;
        let actual: bool = compiled.is_valid_at(&nodes[0], &json!("boom"));
        assert_eq!(expected, actual);
    }

    fn rebased(uris: &[&str], uri: &str) -> String {
        FileRebase::new(uris.iter().copied()).apply(uri)
    }

    #[test]
    fn rebase_keeps_the_path_below_the_common_directory() {
        let uris: [&str; 3] = [
            "file:///home/ada/api/a.json",
            "file:///home/ada/api/sub/b.json",
            "https://example.com/c.json",
        ];
        let expected: [String; 3] = [
            "file:///a.json".to_string(),
            "file:///sub/b.json#/$defs/x".to_string(),
            "https://example.com/c.json".to_string(),
        ];
        let actual: [String; 3] = [
            rebased(&uris, "file:///home/ada/api/a.json"),
            rebased(&uris, "file:///home/ada/api/sub/b.json#/$defs/x"),
            rebased(&uris, "https://example.com/c.json"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn rebase_common_directory_ends_at_a_segment_boundary() {
        let actual: String = rebased(
            &["file:///data/ab/x.json", "file:///data/ac/y.json"],
            "file:///data/ab/x.json",
        );
        let expected: String = "file:///ab/x.json".to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn rebase_drops_a_windows_drive_path() {
        let actual: String = rebased(
            &["file:///C:/Users/ada/s.json"],
            "file:///C:/Users/ada/s.json#",
        );
        let expected: String = "file:///s.json#".to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn rebase_without_file_documents_keeps_every_uri() {
        let actual: String = rebased(&["json-schema:///"], "json-schema:///#/a");
        let expected: String = "json-schema:///#/a".to_string();
        assert_eq!(expected, actual);
    }

    /// The embedded set of the registry with `documents[0]` as its root at its URI and the rest
    /// retrievable at theirs.
    fn set(documents: &[(&str, &str)]) -> EmbeddedSet {
        set_with(documents, &JsonSchemaSettings::default())
    }

    /// [`set`], read with `settings`.
    fn set_with(documents: &[(&str, &str)], settings: &JsonSchemaSettings) -> EmbeddedSet {
        let parse = |json: &str| -> Value { serde_json::from_str(json).expect("JSON") };
        let (root_uri, root_json) = documents[0];
        let schema: Schema =
            Schema::new_from_serde_value(&parse(root_json), settings).expect("parses");
        let others: BTreeMap<String, Value> = documents[1..]
            .iter()
            .map(|(uri, json)| ((*uri).to_string(), parse(json)))
            .collect();
        let registry: Registry<'_> = Registry::builder()
            .settings(settings.clone())
            .base_uri(root_uri)
            .retriever(others)
            .build(&schema)
            .expect("builds");
        let mut sets: Vec<EmbeddedSet> =
            embedded_sets(&[registry], settings, Mutations::default()).expect("embeds");
        sets.remove(0)
    }

    /// The embedded (URI, JSON) pairs and entries of `set`.
    fn embedded(
        set: &EmbeddedSet,
        entries: &[&[&str]],
    ) -> (Vec<(String, String)>, Vec<Vec<String>>) {
        let entries: Vec<Vec<String>> = entries
            .iter()
            .map(|uris| uris.iter().map(|u| (*u).to_string()).collect())
            .collect();
        let (documents, entries) = embedding(set, &entries).expect("embeds");
        (
            documents.into_iter().map(|d| (d.uri, d.json)).collect(),
            entries,
        )
    }

    #[test]
    fn an_id_beside_a_ref_the_draft_ignores_is_pruned_with_it() {
        // Draft 7 ignores `A`'s `$id` beside its `$ref`; the path to `C` does not keep the `$ref`,
        // so it drops the `$id` too: kept, it would make `A` a resource and move `C`'s URI.
        let json: &str = r##"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"https://example.com/root.json","definitions":{"A":{"$id":"https://example.com/a.json","$ref":"#/definitions/B","definitions":{"C":{"type":"string","title":"C"}}},"B":{}}}"##;
        let actual = embedded(
            &set(&[("https://example.com/root.json", json)]),
            &[&["https://example.com/root.json#/definitions/A/definitions/C"]],
        );
        let expected = (
            vec![(
                "https://example.com/root.json".to_string(),
                r#"{"$id":"https://example.com/root.json","$schema":"http://json-schema.org/draft-07/schema#","definitions":{"A":{"definitions":{"C":{"type":"string"}}}}}"#.to_string(),
            )],
            vec![vec!["#/definitions/A/definitions/C".to_string()]],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn entries_outside_the_root_resource_keep_their_full_uri() {
        let a: &str = r#"{"$ref":"b.json"}"#;
        let b: &str = r#"{"type":"string"}"#;
        let actual = embedded(
            &set(&[
                ("https://example.com/a.json", a),
                ("https://example.com/b.json", b),
            ]),
            &[
                &["https://example.com/a.json#"],
                &["https://example.com/b.json#"],
            ],
        );
        let expected = (
            vec![
                ("https://example.com/a.json".to_string(), a.to_string()),
                ("https://example.com/b.json".to_string(), b.to_string()),
            ],
            vec![
                vec!["#".to_string()],
                vec!["https://example.com/b.json#".to_string()],
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn documents_naming_an_absolute_file_uri_keep_their_uris_as_read() {
        let a: &str = r#"{"$ref":"file:///abs/dir/b.json"}"#;
        let b: &str = r#"{"type":"string"}"#;
        let actual = embedded(
            &set(&[("file:///abs/dir/a.json", a), ("file:///abs/dir/b.json", b)]),
            &[&["file:///abs/dir/a.json#"]],
        );
        let expected = (
            vec![
                ("file:///abs/dir/a.json".to_string(), a.to_string()),
                ("file:///abs/dir/b.json".to_string(), b.to_string()),
            ],
            vec![vec!["#".to_string()]],
        );
        assert_eq!(expected, actual);
    }

    /// The URIs of `set`'s embedded documents.
    fn embedded_uris(documents: &[(&str, &str)]) -> Vec<String> {
        let (documents, _) = embedded(&set(documents), &[&[]]);
        documents.into_iter().map(|(uri, _)| uri).collect()
    }

    #[test]
    fn documents_naming_an_absolute_path_keep_their_uris_as_read() {
        let actual: Vec<String> = embedded_uris(&[
            ("file:///abs/dir/a.json", r#"{"$ref":"/abs/dir/b.json"}"#),
            ("file:///abs/dir/b.json", r#"{"type":"string"}"#),
        ]);
        let expected: Vec<String> = vec![
            "file:///abs/dir/a.json".to_string(),
            "file:///abs/dir/b.json".to_string(),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn documents_naming_a_path_past_the_common_directory_keep_their_uris_as_read() {
        // `../../dir/b.json` climbs past `file:///abs/dir/`: from `file:///a.json` it would name
        // `file:///dir/b.json`, not the rebased `file:///b.json`.
        let actual: Vec<String> = embedded_uris(&[
            (
                "file:///abs/dir/a.json",
                r#"{"$ref":"../../abs/dir/b.json"}"#,
            ),
            ("file:///abs/dir/b.json", r#"{"type":"string"}"#),
        ]);
        let expected: Vec<String> = vec![
            "file:///abs/dir/a.json".to_string(),
            "file:///abs/dir/b.json".to_string(),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_id_naming_an_absolute_file_uri_keeps_the_uris_as_read() {
        let actual: Vec<String> = embedded_uris(&[(
            "file:///abs/dir/a.json",
            r#"{"$id":"file:///abs/dir/a.json","type":"string"}"#,
        )]);
        let expected: Vec<String> = vec!["file:///abs/dir/a.json".to_string()];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_relative_id_moves_with_its_document() {
        let a: &str = r#"{"$defs":{"n":{"$id":"sub/n.json","title":"N","$ref":"m.json"}},"$ref":"sub/n.json"}"#;
        let m: &str = r#"{"type":"string"}"#;
        let actual = embedded(
            &set(&[
                ("file:///abs/dir/a.json", a),
                ("file:///abs/dir/sub/m.json", m),
            ]),
            &[&["file:///abs/dir/a.json#"]],
        );
        let expected = (
            vec![
                (
                    "file:///a.json".to_string(),
                    r#"{"$defs":{"n":{"$id":"sub/n.json","$ref":"m.json"}},"$ref":"sub/n.json"}"#
                        .to_string(),
                ),
                ("file:///sub/m.json".to_string(), m.to_string()),
            ],
            vec![vec!["#".to_string()]],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_references_between_files_embed_rebased_and_pruned() {
        let a: &str = r#"{"title":"A","$ref":"sub/b.json"}"#;
        let b: &str = r#"{"description":"B","type":"string"}"#;
        let actual = embedded(
            &set(&[
                ("file:///abs/dir/a.json", a),
                ("file:///abs/dir/sub/b.json", b),
            ]),
            &[&["file:///abs/dir/a.json#"]],
        );
        let expected = (
            vec![
                (
                    "file:///a.json".to_string(),
                    r#"{"$ref":"sub/b.json"}"#.to_string(),
                ),
                (
                    "file:///sub/b.json".to_string(),
                    r#"{"type":"string"}"#.to_string(),
                ),
            ],
            vec![vec!["#".to_string()]],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_references_between_files_embed_rebased() {
        let a: &str = r#"{"$ref":"my type.json#/$defs/A<B>"}"#;
        let b: &str = r#"{"$defs":{"A<B>":{"type":"string"}}}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_refs(true).build();
        let actual = embedded(
            &set_with(
                &[
                    ("file:///abs/dir/a.json", a),
                    ("file:///abs/dir/my%20type.json", b),
                ],
                &settings,
            ),
            &[&["file:///abs/dir/a.json#"]],
        );
        let expected = (
            vec![
                ("file:///a.json".to_string(), a.to_string()),
                ("file:///my%20type.json".to_string(), b.to_string()),
            ],
            vec![vec!["#".to_string()]],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_from_a_loaded_openapi_document_to_the_root_embed_where_the_root_holds_the_schema()
    {
        // The embedded root is JSON Schema, with `T<a>` under `$defs`; a default response is under
        // no schema position, and the data of `A` is spelled like a reference.
        let root: &str = r#"{"openapi":"3.1.0","components":{"schemas":{"Pet":{"$ref":"common.json#/components/responses/default/schema"},"T<a>":{"type":"string"}}}}"#;
        let common: &str = r#"{"openapi":"3.1.0","components":{"responses":{"default":{"schema":{"$ref":"my api.json#/components/schemas/T<a>","enum":[{"$ref":"my api.json#/components/schemas/T<a>"}]}}}}}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Pet")
            .lenient_refs(true)
            .build();
        let documents: Vec<(String, String)> = embedded(
            &set_with(
                &[
                    ("https://example.com/my%20api.json", root),
                    ("https://example.com/common.json", common),
                ],
                &settings,
            ),
            &[&["https://example.com/common.json#/components/responses/default/schema"]],
        )
        .0;
        let expected: Option<&str> = Some(
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","components":{"responses":{"default":{"schema":{"$ref":"my api.json#/$defs/T%3Ca%3E","enum":[{"$ref":"my api.json#/components/schemas/T<a>"}]}}}}}"#,
        );
        let actual: Option<&str> = documents
            .iter()
            .find(|(uri, _)| uri.ends_with("common.json"))
            .map(|(_, json)| json.as_str());
        assert_eq!(expected, actual);
    }
}
