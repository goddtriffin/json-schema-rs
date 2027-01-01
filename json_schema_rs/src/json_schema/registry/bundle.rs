//! Bundling (2020-12 core §9.3): one document holding the root schema and every document its
//! references reach, each embedded as a schema resource (see [`Registry::bundle`]).

use super::{
    Copies, Document, Entered, INSTANCE_KEYWORDS, Node, ReferenceTargets, Registry, Resource,
    Scope, Segment, Target, Uri, encode_disallowed, encoded_spelling, holds_subschemas,
    is_schema_content, parse_uri, raw_entries_mut, raw_get, resolve_ref, resolve_uri,
    without_fragment,
};
use crate::json_pointer::{
    delimited_segments, fragment_to_pointer, push_delimited_fragment, push_fragment_char,
    push_percent_encoded,
};
use crate::json_schema::dialect::{Dialect, ExclusiveBounds, RefSiblings, SubschemaPosition};
use crate::json_schema::draft3;
use crate::json_schema::json_schema::SchemaRef;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

/// One document of the bundle: where its value goes, what it is called there, and how its
/// references read.
struct Part {
    /// The document's index in the registry.
    document: usize,
    /// The URI of the document's root resource (its root `$id`, or else its retrieval URI),
    /// without fragment.
    canonical: Uri,
    /// The document's dialect (the dialect of its root resource).
    dialect: Dialect,
    /// The anchor a draft 4–7 root id's plain-name fragment declares (`a` for `x.json#a`), as
    /// written.
    anchor: Option<String>,
}

/// Where the bundle holds what the references to a document's URI name.
pub(super) enum Moved {
    /// The document is a resource of this URI: its root `$id` names it so.
    Renamed(Uri),
    /// The keywords beside the document's root `$ref` are under this name in its `definitions`
    /// ([`ref_into_all_of`]), all but `definitions` itself.
    Siblings {
        name: String,
        /// What separates the names of a fragment in the document's draft, when it has no JSON
        /// Pointer ([`Dialect::fragment_delimiter`]).
        delimiter: Option<char>,
    },
}

/// What the bundle names otherwise than the registry.
#[derive(Default)]
pub(super) struct Moves {
    /// Where references by a document's retrieval URI go when not to that URI.
    documents: HashMap<Uri, Moved>,
    /// The URI of each resource whose own URI another document declares too: one document cannot
    /// hold both under it.
    copies: HashMap<Scope, Uri>,
}

/// A resolved reference [`rewrite_refs`] came upon.
pub(super) struct Reference<'r> {
    /// Whether it is in a keyword of the document's root other than `definitions`.
    sibling: bool,
    target: &'r Target,
}

impl Registry<'_> {
    /// One document holding the root schema and, embedded in it, every document its
    /// references reach: a schema that needs no retrieval and no other files (2020-12 core
    /// §9.3, *Compound Documents*).
    ///
    /// - Each referenced document is embedded whole, as a schema resource with its own `$id`,
    ///   under the root's `$defs` (`definitions` when the root is draft 4, 6 or 7), keyed by
    ///   that `$id`. Documents reached through other embedded documents are embedded too, each
    ///   once; the standard metaschemas are not.
    /// - An embedded document's `$id` is its URI written relative to the root's base URI
    ///   (`types/address.json`) when they share a scheme and authority, or else absolute, so a
    ///   bundle of local files names no absolute path and reads the same wherever it is moved.
    /// - References are kept as written, as §9.3.1 requires, with four exceptions: a reference
    ///   to a document by the URI it was retrieved from, when its root `$id` names it otherwise,
    ///   is rewritten to that `$id` (the bundle has no resource at the retrieval URI); one from
    ///   a loaded `OpenAPI` document back into an `OpenAPI` root names where the bundle holds the
    ///   schema (`api.json#/definitions/Pet`); one to a keyword beside a draft 3–7 root `$ref`
    ///   names where the bundle keeps it (below); and one read under
    ///   [`JsonSchemaSettings::lenient_refs`](crate::JsonSchemaSettings::lenient_refs)
    ///   is percent-encoded as it was read (`#/$defs/A<B>` as `#/$defs/A%3CB%3E`), so the bundle
    ///   needs no setting.
    /// - Data spelled like a reference is kept, so a reference to a schema inside a schema's
    ///   `default`, `const`, `enum` or `examples` may not resolve in the bundle. Nor may one to
    ///   an entry of those names in a map under an unknown keyword, when a keyword beside it
    ///   makes the map read as a schema (`{"$comment": "shared", "default": {"$ref": ...}}`).
    /// - Every `$id` and rewritten reference the bundle writes is a strict URI reference: each
    ///   non-ASCII character is percent-encoded as its UTF-8 bytes (`%C3%BC.json` for a
    ///   document at `ü.json` or `%c3%bc.json`), in the host and query too.
    /// - An embedded document of another draft than the root's gets its `$schema`, and both
    ///   `id` and `$id` when the two drafts name a resource with different keywords.
    /// - A draft 4–7 document whose root id has a path and an anchor (`x.json#a`) keeps the
    ///   anchor in the fragment of its own draft's id keyword, and of the root's when the root is
    ///   draft 4–7 too (a 2019-09 or later `$id` allows no fragment): a draft-4 document in a
    ///   2020-12 root is embedded as `{"$schema": ..., "$id": "x.json", "id": "x.json#a", ...}`.
    /// - A draft 3, 4, 6 or 7 document whose root has `$ref` ignores the `$id` and the embedded
    ///   documents beside it, so the `$ref` moves into `allOf` (`extends` in draft 3): `{"$id":
    ///   ..., "allOf": [{"$ref": ...}], "definitions": ...}`. The schema means the same; error
    ///   locations gain `/allOf/0`. The other keywords beside the `$ref`, ignored too, are left
    ///   out, unless a reference in use leads into them or one in them leads into an unknown
    ///   keyword: then they become one more definition, so they still apply to nothing, and `#/properties/a` becomes
    ///   `#/definitions/ref-siblings/properties/a` (`ref-siblings_2` when the name is taken).
    /// - A 2019-09 or later document whose root has `$ref`, embedded in a draft 4, 6 or 7 root
    ///   (which ignores every sibling of a `$ref`, the embedded `$id` and `$schema` included),
    ///   has its `$ref` appended to `allOf`, its siblings kept: the same verdicts and
    ///   annotations, since `$ref` applies in place beside its siblings in that document's draft.
    /// - A boolean document becomes an object: `true` as `{"$id": ...}`, `false` as
    ///   `{"$id": ..., "not": {}}`.
    ///
    /// A registry built from the bundle alone gives every instance the verdict the original
    /// documents give it. A root without an `$id` keeps its base URI from wherever the bundle
    /// is read, so an embedded document's reference back to the root expects the bundle where
    /// the root was.
    ///
    /// ```
    /// use json_schema_rs::{JsonSchemaSettings, Registry, Schema};
    /// use serde_json::{Value, json};
    ///
    /// let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    /// let root: Schema = Schema::new_from_serde_value(
    ///     &json!({"$id": "https://example.com/order", "properties": {"price": {"$ref": "money"}}}),
    ///     &settings,
    /// )
    /// .unwrap();
    /// let registry: Registry<'_> = Registry::builder()
    ///     .document("https://example.com/money", json!({"type": "number", "minimum": 0}))
    ///     .build(&root)
    ///     .unwrap();
    /// let bundle: Value = registry.bundle().unwrap();
    /// assert_eq!(
    ///     json!({
    ///         "$id": "https://example.com/order",
    ///         "properties": {"price": {"$ref": "money"}},
    ///         "$defs": {"money": {"$id": "money", "type": "number", "minimum": 0}}
    ///     }),
    ///     bundle
    /// );
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the [`serde_json::Error`] of a document that cannot be serialized to JSON.
    pub fn bundle(&self) -> Result<Value, serde_json::Error> {
        let mut moves: Moves = Moves {
            documents: HashMap::new(),
            copies: self.copy_uris(),
        };
        let parts: Vec<Part> = self.bundle_parts(&moves.copies);
        let targets: ReferenceTargets<'_> = self.reference_targets();
        let root: &Part = &parts[0];
        let mut values: Vec<Value> = Vec::with_capacity(parts.len());
        for part in &parts {
            let document: &Document<'_> = &self.documents[part.document];
            let mut value: Value = match document.root.schema_ref() {
                SchemaRef::Bool(b) => Value::Bool(b),
                SchemaRef::Object(schema) => serde_json::to_value(schema)?,
            };
            restore_draft4_bounds(&mut value, part.dialect);
            let retrieval: Uri = without_fragment(&self.resources[document.scope.index()].uri);
            if moves.copies.contains_key(&document.scope) {
                // The URI names another document's schema.
            } else if retrieval != part.canonical {
                let place: Moved = Moved::Renamed(part.canonical.clone());
                moves.documents.insert(retrieval, place);
            } else if parts.len() > 1 && moves_root_ref(&value, part.dialect) {
                let place: Moved = Moved::Siblings {
                    name: siblings_name(&value),
                    delimiter: part.dialect.fragment_delimiter(),
                };
                moves.documents.insert(retrieval, place);
            }
            values.push(value);
        }
        let moving: bool = !moves.documents.is_empty() || !moves.copies.is_empty();
        let mut references: Vec<Vec<Reference<'_>>> = Vec::with_capacity(parts.len());
        for (part, value) in parts.iter().zip(&mut values) {
            let document: &Document<'_> = &self.documents[part.document];
            references.push(
                if moving || document.lenient_refs || document.loaded_openapi {
                    rewrite_refs(self, value, document.scope, Some(&moves), &targets)
                } else {
                    Vec::new()
                },
            );
        }
        if parts.len() > 1 {
            let used: HashSet<usize> = self.used_siblings(&parts, &values, &references);
            for (part, value) in parts.iter().zip(&mut values) {
                if moves_root_ref(value, part.dialect) {
                    ref_into_all_of(value, part.dialect, used.contains(&part.document));
                }
            }
        }
        let mut values = values.into_iter();
        let Some(mut bundle) = values.next() else {
            unreachable!("a registry always has its root document");
        };
        if parts.len() == 1 {
            return Ok(bundle);
        }
        let container_key: &str = if root.dialect.keyword("$defs").is_some() {
            "$defs"
        } else {
            "definitions"
        };
        let Value::Object(object) = &mut bundle else {
            unreachable!("a boolean root references no document");
        };
        let container: &mut Value = object
            .entry(container_key)
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(container) = container else {
            unreachable!("the model holds `$defs` and `definitions` as maps");
        };
        for (part, value) in parts[1..].iter().zip(values) {
            let id: String = strict_reference(relative_uri(&root.canonical, &part.canonical));
            let value: Value = embedded(
                value,
                &id,
                part.anchor.as_deref(),
                part.dialect,
                root.dialect,
            );
            let mut key: String = id.clone();
            let mut suffix: usize = 2;
            while container.contains_key(&key) {
                key = format!("{id}_{suffix}");
                suffix += 1;
            }
            container.insert(key, value);
        }
        Ok(bundle)
    }

    /// The documents whose root `$ref` moves ([`moves_root_ref`]) and whose keywords beside it the
    /// bundle needs: a reference in use leads into them, or one in them enters a value
    /// ([`Entered`]), which without it might not declare the ids and anchors the references in use
    /// name. `values` and `references` are those of `parts`. In use is each reference the bundle
    /// holds: any but those in such keywords the bundle does not need, since nothing reads those.
    fn used_siblings(
        &self,
        parts: &[Part],
        values: &[Value],
        references: &[Vec<Reference<'_>>],
    ) -> HashSet<usize> {
        let entered: HashSet<(usize, &[String])> = parts
            .iter()
            .flat_map(|part| {
                self.documents[part.document]
                    .entered
                    .iter()
                    .map(|entered| (part.document, entered.pointer()))
            })
            .collect();
        let enters_value = |target: &Target| -> bool {
            let document: usize = self.resources[target.scope.index()].document;
            (0..=target.pointer.len())
                .any(|end| entered.contains(&(document, &target.pointer[..end])))
        };
        // What the references beside each root `$ref` name, until the bundle needs them.
        let mut waiting: HashMap<usize, Vec<&Target>> = HashMap::new();
        let mut in_use: Vec<&Target> = Vec::new();
        let mut used: HashSet<usize> = HashSet::new();
        for ((part, value), references) in parts.iter().zip(values).zip(references) {
            let moves: bool = moves_root_ref(value, part.dialect);
            let (beside, others): (Vec<&Reference<'_>>, Vec<&Reference<'_>>) = references
                .iter()
                .partition(|reference| moves && reference.sibling);
            let beside: Vec<&Target> = beside.iter().map(|reference| reference.target).collect();
            in_use.extend(others.iter().map(|reference| reference.target));
            if beside.iter().any(|&target| enters_value(target)) {
                used.insert(part.document);
                in_use.extend(beside);
            } else if moves {
                waiting.insert(part.document, beside);
            }
        }
        while let Some(target) = in_use.pop() {
            let document: usize = self.resources[target.scope.index()].document;
            if leads_to_sibling(&target.pointer)
                && let Some(references) = waiting.remove(&document)
            {
                used.insert(document);
                in_use.extend(references);
            }
        }
        used
    }

    /// The URI a bundle gives each resource that a `$ref` by its URI does not reach, since an
    /// earlier document declares it: its own with a `copy` query, so relative references in it
    /// resolve as before.
    fn copy_uris(&self) -> HashMap<Scope, Uri> {
        let mut copies: HashMap<Scope, Uri> = HashMap::new();
        if !self.has_copies() {
            return copies;
        }
        let mut used: HashSet<Uri> = self
            .resources
            .iter()
            .map(|resource| without_fragment(&resource.uri))
            .collect();
        let mut next: HashMap<Uri, usize> = HashMap::new();
        for (index, resource) in self.resources.iter().enumerate() {
            if resource.copies != Copies::Unnamed {
                continue;
            }
            let own: Uri = without_fragment(&resource.uri);
            let separator: char = if own.query().is_some() { '&' } else { '?' };
            let number: &mut usize = next.entry(own.clone()).or_insert(2);
            loop {
                let uri: String = format!("{own}{separator}copy={number}");
                *number += 1;
                let Ok(uri) = parse_uri(&uri) else {
                    unreachable!("a URI with a longer query is one");
                };
                if used.insert(uri.clone()) {
                    copies.insert(Scope::from_index(index), uri);
                    break;
                }
            }
        }
        copies
    }

    /// The documents of the bundle, in order: the root, then each document a reference
    /// reaches, breadth first (references in the order written). The standard metaschemas are
    /// left out: every implementation has them. `copies` is [`Moves::copies`].
    fn bundle_parts(&self, copies: &HashMap<Scope, Uri>) -> Vec<Part> {
        let mut seen: Vec<bool> = vec![false; self.documents.len()];
        let mut order: Vec<usize> = Vec::new();
        let mut queue: VecDeque<usize> = VecDeque::from([0]);
        seen[0] = true;
        // Resources by document, in discovery order.
        let mut resources_of: Vec<Vec<usize>> = vec![Vec::new(); self.documents.len()];
        for (index, resource) in self.resources.iter().enumerate() {
            resources_of[resource.document].push(index);
        }
        while let Some(document) = queue.pop_front() {
            order.push(document);
            for &resource in &resources_of[document] {
                let mut refs: Vec<(&String, Scope)> = self.resources[resource]
                    .refs
                    .iter()
                    .map(|(written, target)| (written, target.scope))
                    .collect();
                refs.sort_unstable_by(|a, b| a.0.cmp(b.0));
                for (_, scope) in refs {
                    let target: usize = self.resources[scope.index()].document;
                    if !seen[target] && self.documents[target].kind.is_some() {
                        seen[target] = true;
                        queue.push_back(target);
                    }
                }
            }
        }
        order
            .into_iter()
            .map(|document| {
                let scope: Scope = self.documents[document].scope;
                let scope: Scope = match self.documents[document].root.schema_ref() {
                    SchemaRef::Object(schema) => self.enter_node(scope, Node::Typed(schema)),
                    SchemaRef::Bool(_) => scope,
                };
                let resource: &Resource = &self.resources[scope.index()];
                // Drafts 4 to 7 name the root with its id's fragment; later drafts keep their
                // `$anchor` in the document itself.
                let anchor: Option<String> = if resource.dialect.keyword("$anchor").is_none() {
                    resource
                        .anchors
                        .iter()
                        .filter(|(_, pointer)| pointer.is_empty())
                        .map(|(name, _)| name)
                        .min()
                        .cloned()
                } else {
                    None
                };
                Part {
                    document,
                    canonical: copies
                        .get(&scope)
                        .cloned()
                        .unwrap_or_else(|| without_fragment(&resource.uri)),
                    dialect: resource.dialect,
                    anchor,
                }
            })
            .collect()
    }
}

/// `value`, an embedded document of `dialect`, made a schema resource named `id` inside a root
/// of `root_dialect`, its root named `anchor` too when given (a draft 4–7 plain-name fragment).
fn embedded(
    value: Value,
    id: &str,
    anchor: Option<&str>,
    dialect: Dialect,
    root_dialect: Dialect,
) -> Value {
    let mut object: Map<String, Value> = match value {
        Value::Object(object) => object,
        Value::Bool(true) => Map::new(),
        Value::Bool(false) => match super::super::json_schema::boolean_as_value(false) {
            Value::Object(object) => object,
            other => return other,
        },
        other => return other,
    };
    // A document of a draft that ignores the siblings of `$ref` has none at its root by now
    // ([`ref_into_all_of`]).
    if root_dialect.ref_siblings == RefSiblings::Ignored {
        sibling_ref_into_all_of(&mut object);
    }
    // The id keyword of each draft: both name the embedded resource.
    let mut keys: Vec<&str> = vec![dialect.id_keyword(), root_dialect.id_keyword()];
    keys.sort_unstable();
    keys.dedup();
    let mut out: Map<String, Value> = Map::with_capacity(object.len() + 3);
    if dialect.spec_version != root_dialect.spec_version && !object.contains_key("$schema") {
        out.insert(
            "$schema".to_string(),
            Value::String(dialect.spec_version.schema_uri().to_string()),
        );
    }
    // The anchor is written as each draft spells it: in the fragment of the document's own id
    // keyword and of a draft 4–7 root's, never in a 2019-09 or later root's `$id`, which allows
    // no fragment (2020-12 core §8.2.1); the document's own draft reads it from its own keyword.
    // The name is written percent-encoded where a fragment may not hold it as is (`ä` →
    // `%C3%A4`), so the id stays a strict URI reference; the registry decodes it back.
    let anchored: Option<String> = anchor.map(|anchor| {
        let mut anchored: String = String::with_capacity(id.len() + 1 + anchor.len() * 3);
        anchored.push_str(id);
        anchored.push('#');
        for c in anchor.chars() {
            push_fragment_char(c, &mut anchored);
        }
        anchored
    });
    for key in keys {
        let fragment_allowed: bool =
            key == dialect.id_keyword() || root_dialect.keyword("$anchor").is_none();
        let value: &str = match &anchored {
            Some(anchored) if fragment_allowed => anchored,
            _ => id,
        };
        out.insert(key.to_string(), Value::String(value.to_string()));
    }
    for (key, value) in object {
        out.entry(key).or_insert(value);
    }
    Value::Object(out)
}

/// Whether `value`, a document of `dialect`, has a root `$ref` that makes every keyword beside it
/// ignored, `$id` and the bundle's container included, so the bundle moves it
/// ([`ref_into_all_of`]).
fn moves_root_ref(value: &Value, dialect: Dialect) -> bool {
    dialect.ref_siblings == RefSiblings::Ignored && value.get("$ref").is_some()
}

/// Whether `pointer` leads into a keyword at the root of a document other than `definitions`, which
/// stays in place when the root `$ref` moves ([`ref_into_all_of`]).
fn leads_to_sibling(pointer: &[String]) -> bool {
    pointer
        .first()
        .is_some_and(|keyword| keyword != "definitions")
}

/// The name in the `definitions` of `document` for the keywords beside its root `$ref`: the first
/// of `ref-siblings`, `ref-siblings_2`, ... it does not have.
fn siblings_name(document: &Value) -> String {
    let definitions: Option<&Value> = document.get("definitions");
    let mut name: String = "ref-siblings".to_string();
    let mut suffix: usize = 2;
    while definitions.is_some_and(|definitions| definitions.get(&name).is_some()) {
        name = format!("ref-siblings_{suffix}");
        suffix += 1;
    }
    name
}

/// Moves the root `$ref` of `value`, a draft 3–7 document ([`moves_root_ref`]), into a subschema
/// of its own, so the keywords beside it count: `{"$schema", "allOf": [{"$ref"}], "definitions"}`
/// (`extends` in draft 3) is the same schema. Its other siblings had no effect: they are dropped,
/// or when `used`, since references lead into them, become (without the ignored id) one more entry
/// of `definitions` ([`siblings_name`]), a schema that applies to nothing, as before. In drafts 0
/// to 2 that entry keeps the `$ref` and is always there: the `$ref`s to the document name it
/// ([`rewrite_reference`]), so a property behind one still reads the `optional` and `requires` of
/// the schema the root's names.
fn ref_into_all_of(value: &mut Value, dialect: Dialect, used: bool) {
    let name: String = siblings_name(value);
    let Value::Object(object) = value else {
        return;
    };
    let mut siblings: Map<String, Value> = std::mem::take(object);
    let Some(reference) = siblings.remove("$ref") else {
        return;
    };
    let keeps_ref: bool = dialect.before_draft3();
    if keeps_ref {
        siblings.insert("$ref".to_string(), reference.clone());
    }
    if let Some(schema) = siblings.remove("$schema") {
        object.insert("$schema".to_string(), schema);
    }
    object.insert(
        dialect.all_of_keyword().to_string(),
        Value::Array(vec![Value::Object(Map::from_iter([(
            "$ref".to_string(),
            reference,
        )]))]),
    );
    if let Some(definitions) = siblings.remove("definitions") {
        object.insert("definitions".to_string(), definitions);
    }
    if !used && !keeps_ref {
        return;
    }
    // An id would name the definition.
    for keyword in ["$id", "id"] {
        if siblings.get(keyword).is_some_and(Value::is_string) {
            siblings.remove(keyword);
        }
    }
    let definitions: &mut Value = object
        .entry("definitions")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(definitions) = definitions else {
        unreachable!("the model holds `definitions` as a map");
    };
    definitions.insert(name, Value::Object(siblings));
}

/// Moves the root `$ref` of a 2019-09 or later document embedded in a draft 4–7 root into a
/// subschema of its own, appended to `allOf` (so the indexes of an `allOf` already there stay),
/// its siblings kept. The draft 4–7 root ignores every sibling of a `$ref`, the `$id` and
/// `$schema` that make it a resource of its own draft included; in 2019-09 and later `$ref` is
/// an in-place applicator beside its siblings, like an `allOf` entry, so verdicts and
/// annotations stay the same. An object without `$ref` is left as is.
fn sibling_ref_into_all_of(object: &mut Map<String, Value>) {
    let Some(reference) = object.remove("$ref") else {
        return;
    };
    let entry: Value = Value::Object(Map::from_iter([("$ref".to_string(), reference)]));
    match object.get_mut("allOf") {
        Some(Value::Array(entries)) => entries.push(entry),
        Some(_) => unreachable!("the model holds `allOf` as an array"),
        None => {
            object.insert("allOf".to_string(), Value::Array(vec![entry]));
        }
    }
}

/// `target` written relative to `base` (both absolute, without fragment): the shortest
/// reference that resolves against `base` to `target` when the two share a scheme and
/// authority and `target` has a hierarchical path, otherwise `target` itself.
fn relative_uri(base: &Uri, target: &Uri) -> String {
    let absolute: String = target.as_str().to_string();
    let (Some(base_tail), Some(target_tail)) = (hierarchical_tail(base), hierarchical_tail(target))
    else {
        return absolute;
    };
    let base_prefix: &str = &base.as_str()[..base.as_str().len() - base_tail.len()];
    let target_prefix: &str = &target.as_str()[..target.as_str().len() - target_tail.len()];
    if base_prefix != target_prefix {
        return absolute;
    }
    let base_path: &str = base.path().as_str();
    let target_path: &str = target.path().as_str();
    let base_dirs: Vec<&str> = base_path.split('/').collect();
    let base_dirs: &[&str] = &base_dirs[..base_dirs.len() - 1];
    let target_segments: Vec<&str> = target_path.split('/').collect();
    let (target_dirs, file) = target_segments.split_at(target_segments.len() - 1);
    let common: usize = base_dirs
        .iter()
        .zip(target_dirs)
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative: String = String::new();
    for _ in common..base_dirs.len() {
        relative.push_str("../");
    }
    for dir in &target_dirs[common..] {
        relative.push_str(dir);
        relative.push('/');
    }
    relative.push_str(file[0]);
    if let Some(query) = target.query() {
        relative.push('?');
        relative.push_str(query.as_str());
    }
    // A first segment with `:` would read as a scheme; an empty reference names the base.
    if relative.is_empty()
        || relative
            .split('/')
            .next()
            .is_some_and(|first| first.contains(':'))
    {
        relative.insert_str(0, "./");
    }
    // The safety net: a reference that does not resolve back stays absolute.
    match resolve_uri(base, &relative) {
        Ok(resolved) if without_fragment(&resolved) == *target => relative,
        _ => absolute,
    }
}

/// `reference`, an IRI reference built from normalised IRIs, as a strict URI reference
/// (RFC 3987 §3.1): each non-ASCII character percent-encoded as its UTF-8 bytes, upper-case
/// hex, in the host too (no punycode), so every `$id` and `$ref` the bundle writes is a
/// `uri-reference` whether the input spelled it raw or encoded (normalisation decodes it). The
/// registry reads it back to the same IRI. An ASCII reference is returned as is.
fn strict_reference(reference: String) -> String {
    if reference.is_ascii() {
        return reference;
    }
    let mut strict: String = String::with_capacity(reference.len() * 2);
    for c in reference.chars() {
        if c.is_ascii() {
            strict.push(c);
        } else {
            push_percent_encoded(c, &mut strict);
        }
    }
    strict
}

/// The path and query of `uri`, when its path is hierarchical (starts with `/`).
fn hierarchical_tail(uri: &Uri) -> Option<&str> {
    let text: &str = uri.as_str();
    let path: &str = uri.path().as_str();
    if !path.starts_with('/') {
        return None;
    }
    let start: usize = text.len() - path.len() - uri.query().map_or(0, |q| q.as_str().len() + 1);
    Some(&text[start..])
}

/// Rewrites the references in `value`, a document of `registry` entered from `scope`, that a
/// reader of the output could not resolve as the registry did ([`rewrite_reference`]); `targets`
/// is [`Registry::reference_targets`]. Each schema is read in its own resource's dialect, so only
/// the references that dialect defines are rewritten (`$ref` everywhere, `$recursiveRef` in
/// 2019-09, `$dynamicRef` in 2020-12); any other is an unknown keyword, kept as written (2020-12
/// core §9.3.1).
///
/// Outside the schema positions, only what a `$ref` entered is a schema ([`Entered`]): under an
/// unknown keyword it entered, each object whose content says so ([`is_schema_content`]), as
/// discovery found them; in the value of any other keyword, the object it names; in a value of the
/// wrong kind for its keyword (`{"allOf": {..}}`), the entry it leads into. A value no `$ref`
/// entered stays as written, even where it is spelled like a reference elsewhere.
///
/// The value of a keyword that holds instances ([`INSTANCE_KEYWORDS`]) stays as written even
/// where a `$ref` names it: rewriting it would change the instance. An object under an unknown
/// keyword that reads as a schema only because its entries have the names of keywords is a map of
/// schemas instead ([`is_schema_map`]), and holds none. The content decides this on the way to an
/// object a `$ref` names too, where the registry read no schema: those references stay as written.
/// Returns the references it came upon, resolved as the registry did. Iterative.
pub(super) fn rewrite_refs<'r>(
    registry: &'r Registry<'_>,
    value: &mut Value,
    scope: Scope,
    moves: Option<&Moves>,
    targets: &ReferenceTargets<'_>,
) -> Vec<Reference<'r>> {
    let mut references: Vec<Reference<'r>> = Vec::new();
    let document: usize = registry.resources[scope.index()].document;
    let entered: EnteredValues = EnteredValues::new(registry, document, value, targets);
    let mut stack: Vec<Visit<'_>> = vec![Visit::root(value, scope)];
    while let Some(visit) = stack.pop() {
        let Visit {
            node,
            parent,
            schema_position,
            read,
            typed,
            entry,
        } = visit;
        let named: bool = entered.is_schema(entry);
        let read: bool = read || named;
        // An array among the schemas of a list or map is a container, as discovery reads it.
        let known_schema: bool = schema_position || named;
        let schema: bool = !node.is_array()
            && (known_schema
                || node
                    .as_object()
                    .is_some_and(|object| is_schema_content(object, registry.dialect(parent))));
        if !schema {
            for (segment, child) in raw_entries_mut(node) {
                entered.push(&mut stack, child, parent, entered.below(entry, segment));
            }
            continue;
        }
        let Value::Object(object) = node else {
            continue;
        };
        // The base is the URI of the resource the schema is in, as the registry opened it: by
        // the enclosing resource's id keyword, unless a draft 4–7 `$ref` sibling makes it
        // ignored (2020-12 core §9.3), so a draft-4 `$id` moves no base. A schema the registry
        // did not read opened none.
        let scope: Scope = if read {
            registry.enter_raw(parent, object)
        } else {
            parent
        };
        let dialect: Dialect = registry.dialect(scope);
        let map: bool =
            !known_schema && !entered.is_target(entry) && is_schema_map(object, dialect);
        if read {
            references.extend(rewrite_references(
                registry,
                parent,
                scope,
                object,
                entry.sibling == Some(true),
                moves,
            ));
        }
        for (key, child) in object.iter_mut() {
            let entry: Entry = Entry {
                sibling: entry.sibling.or(Some(key != "definitions")),
                ..entered.below(entry, Segment::Key(key))
            };
            // Its entry where only what a `$ref` names is a schema.
            let data: Entry = Entry {
                in_unknown: false,
                ..entry
            };
            let typed: bool = typed && is_typed_field(key, child, dialect);
            let position: SubschemaPosition = match dialect.keyword(key) {
                Some(keyword) => {
                    let Some(position) = keyword.subschemas else {
                        if map || !INSTANCE_KEYWORDS.contains(&key.as_str()) {
                            entered.push(&mut stack, child, scope, data);
                        }
                        continue;
                    };
                    position
                }
                // The model reads `$defs` as schemas in every draft, so discovery does too.
                None if typed => SubschemaPosition::Map,
                None => {
                    entered.push(&mut stack, child, scope, entry);
                    continue;
                }
            };
            // In a schema the registry did not read, a `$ref` that names a map of schemas makes the
            // map a schema.
            if !read && entered.is_schema(entry) {
                entered.push(&mut stack, child, scope, data);
                continue;
            }
            // Nor did it read a value of the wrong kind, a container whatever its content.
            if !holds_subschemas(position, child) {
                for (segment, child) in raw_entries_mut(child) {
                    entered.push(&mut stack, child, scope, entered.below(data, segment));
                }
                continue;
            }
            push_position(position, child, |segment, child| {
                let entry: Entry = segment.map_or(entry, |segment| entered.below(entry, segment));
                if read || entered.is_entered(entry) {
                    stack.push(Visit {
                        node: child,
                        parent: scope,
                        schema_position: true,
                        read,
                        typed,
                        entry,
                    });
                }
            });
        }
    }
    references
}

/// Rewrites the references of the schema `object` itself, in `scope` ([`rewrite_reference`]), and
/// returns them, each with `sibling`. An object that opens a renamed copy, in the scope `parent`,
/// gets its new id ([`rename_copy`]).
fn rewrite_references<'r>(
    registry: &'r Registry<'_>,
    parent: Scope,
    scope: Scope,
    object: &mut Map<String, Value>,
    sibling: bool,
    moves: Option<&Moves>,
) -> Vec<Reference<'r>> {
    let dialect: Dialect = registry.dialect(scope);
    let mut references: Vec<Reference<'r>> = Vec::new();
    for keyword in ["$ref", "$dynamicRef", "$recursiveRef"] {
        if (keyword == "$ref" || dialect.keyword(keyword).is_some())
            && let Some(Value::String(reference)) = object.get_mut(keyword)
        {
            if let Some(target) = registry.resources[scope.index()]
                .refs
                .get(reference.as_str())
            {
                references.push(Reference { sibling, target });
            }
            rewrite_reference(registry, scope, reference, moves);
        }
    }
    if scope != parent
        && let Some(moves) = moves
    {
        rename_copy(registry, parent, scope, object, &moves.copies);
    }
    references
}

/// Writes the URI `copies` ([`Moves::copies`]) has for the resource `scope`, if any, as the id of
/// `object`, its root, in the resource `parent`.
fn rename_copy(
    registry: &Registry<'_>,
    parent: Scope,
    scope: Scope,
    object: &mut Map<String, Value>,
    copies: &HashMap<Scope, Uri>,
) {
    if let Some(uri) = copies.get(&scope)
        && let Some(Value::String(id)) = object.get_mut(registry.dialect(parent).id_keyword())
    {
        let base: Uri = copies
            .get(&parent)
            .cloned()
            .unwrap_or_else(|| without_fragment(&registry.resources[parent.index()].uri));
        let mut renamed: String = strict_reference(relative_uri(&base, uri));
        // The plain-name anchor of a draft 4–7 id.
        if let Some((_, anchor)) = id.split_once('#') {
            renamed.push('#');
            renamed.push_str(anchor);
        }
        *id = renamed;
    }
}

/// Rewrites `reference`, of a schema in `scope`: one from a loaded `OpenAPI` document back into
/// the root as written, to where the converted root holds the schema
/// ([`Registry::converted_reference`]). With `moves`, for a strict reader, also one read leniently
/// ([`encoded_spelling`]) to its encoded spelling, and one whose URI without fragment is a key
/// of [`Moves::documents`] to where the bundle holds what it names: a [`Moved::Renamed`] URI is
/// written relative to the base the reference is resolved against, and a JSON Pointer into
/// [`Moved::Siblings`] gains their place in front (an anchor still names its schema there).
fn rewrite_reference(
    registry: &Registry<'_>,
    scope: Scope,
    reference: &mut String,
    moves: Option<&Moves>,
) {
    let base: &Uri = &registry.resources[scope.index()].uri;
    let lenient: bool = registry.lenient_refs(scope);
    let Ok(mut resolved) = resolve_ref(base, reference, lenient) else {
        return;
    };
    if let Some(converted) = registry.converted_reference(scope, reference, &resolved) {
        *reference = converted;
        let Ok(in_root) = resolve_ref(base, reference, lenient) else {
            return;
        };
        resolved = in_root;
    }
    let Some(moves) = moves else {
        return;
    };
    // A copy naming itself.
    if moves.copies.contains_key(&scope) && without_fragment(&resolved) == without_fragment(base) {
        let fragment: Cow<'_, str> = kept_fragment(reference, &resolved).unwrap_or_default();
        *reference = strict_reference(format!("#{fragment}"));
        return;
    }
    let place: Option<&Moved> = moves.documents.get(&without_fragment(&resolved));
    if let Some(Moved::Renamed(target)) = place {
        let mut rewritten: String = relative_uri(&without_fragment(base), target);
        if let Some(fragment) = kept_fragment(reference, &resolved) {
            rewritten.push('#');
            rewritten.push_str(&fragment);
        }
        *reference = strict_reference(rewritten);
        return;
    }
    if let Some(encoded) = encoded_spelling(reference) {
        *reference = strict_reference(encoded);
    }
    if let Some(Moved::Siblings {
        name,
        delimiter: Some(delimiter),
    }) = place
    {
        // The name of the schema the root was: a property reads its `optional` and `requires`.
        let (uri, fragment) = reference
            .split_once('#')
            .unwrap_or((reference.as_str(), ""));
        let names: Vec<String> = delimited_segments(fragment, *delimiter).unwrap_or_default();
        if names.first().is_none_or(|first| first != "definitions") {
            let place = ["definitions", name.as_str()].into_iter();
            let mut rewritten: String = format!("{uri}#");
            push_delimited_fragment(
                place.chain(names.iter().map(String::as_str)),
                *delimiter,
                &mut rewritten,
            );
            *reference = strict_reference(rewritten);
        }
        return;
    }
    if let Some(Moved::Siblings {
        name,
        delimiter: None,
    }) = place
        && let Some((uri, fragment)) = reference.split_once('#')
        && let Some(pointer) = fragment_to_pointer(fragment)
        && pointer.starts_with('/')
        && pointer != "/definitions"
        && !pointer.starts_with("/definitions/")
    {
        *reference = strict_reference(format!("{uri}#/definitions/{name}{fragment}"));
    }
}

/// The fragment of `reference`, which resolves to `resolved`, for a strict reader. Resolving
/// decodes a `%2E`, but in drafts 0 and 1 a `.` separates the names of a fragment: one that holds
/// it is kept as written.
fn kept_fragment<'r>(reference: &'r str, resolved: &'r Uri) -> Option<Cow<'r, str>> {
    let (_, written) = reference.split_once('#')?;
    if written.contains("%2E") || written.contains("%2e") {
        return Some(encode_disallowed(written).map_or(Cow::Borrowed(written), Cow::Owned));
    }
    resolved
        .fragment()
        .map(|fragment| Cow::Borrowed(fragment.as_str()))
}

/// A value [`rewrite_refs`] has yet to walk.
struct Visit<'v> {
    node: &'v mut Value,
    /// The scope of the schema the value is in.
    parent: Scope,
    /// Whether the value is at a schema position.
    schema_position: bool,
    /// Whether the registry read the schemas here, so their references were resolved.
    read: bool,
    /// Whether the value is a schema the model holds typed (see [`is_typed_field`]).
    typed: bool,
    entry: Entry,
}

impl<'v> Visit<'v> {
    /// The root of a document entered from `scope`.
    fn root(node: &'v mut Value, scope: Scope) -> Visit<'v> {
        Visit {
            node,
            parent: scope,
            schema_position: true,
            read: true,
            typed: true,
            entry: EnteredValues::root(),
        }
    }
}

/// Whether `object`, a schema by its content alone ([`is_schema_content`]) that no `$ref` names,
/// is rather a map whose entries have the names of keywords (`{"default": {"$ref": ...}}`): each
/// value under one could be a schema.
fn is_schema_map(object: &Map<String, Value>, dialect: Dialect) -> bool {
    object.iter().all(|(key, value)| {
        dialect.keyword(key).is_none() || value.is_object() || value.is_boolean()
    })
}

/// Where a value lies relative to what the `$ref`s entered.
#[derive(Clone, Copy)]
struct Entry {
    /// Whether it is in the value of an unknown keyword a `$ref` entered.
    in_unknown: bool,
    /// Its node in [`EnteredValues`], when one is or lies below it.
    node: Option<usize>,
    /// Whether it is in a keyword of the root other than `definitions`; `None` for the root itself.
    sibling: Option<bool>,
}

/// The [`Entered`] values of one document and the targets of the references into it, as a tree of
/// JSON Pointer segments, so a walk from the root finds them without building the pointer of each
/// value. The nodes are indexes into one list, the root first.
struct EnteredValues(Vec<EnteredNode>);

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one value"
)]
struct EnteredNode {
    /// Whether an [`Entered::Unknown`] value is here.
    unknown: bool,
    /// Whether an [`Entered::Data`] value is here.
    schema: bool,
    /// Whether a reference names the value here.
    target: bool,
    /// Whether an [`Entered`] value is here or below.
    entered: bool,
    below: HashMap<String, usize>,
}

impl EnteredValues {
    /// The tree of the document at index `document` of `registry`, whose JSON is `value` and
    /// whose references' targets are among `targets`.
    fn new(
        registry: &Registry<'_>,
        document: usize,
        value: &Value,
        targets: &ReferenceTargets<'_>,
    ) -> Self {
        let mut tree: EnteredValues = EnteredValues(vec![EnteredNode::default()]);
        let mut unknown: bool = false;
        for entered in &registry.documents[document].entered {
            let at: usize = tree.insert(entered.pointer(), value, true);
            match entered {
                Entered::Unknown(_) => {
                    tree.0[at].unknown = true;
                    unknown = true;
                }
                Entered::Data(_) => tree.0[at].schema = true,
            }
        }
        // Outside the unknown keywords, a value a reference names is an entered one already.
        if unknown {
            for pointer in targets.get(&document).into_iter().flatten() {
                let at: usize = tree.insert(pointer, value, false);
                tree.0[at].target = true;
            }
        }
        tree
    }

    /// The node at `pointer` of `document`, added if missing; with `entered`, marks it and the
    /// nodes above it as holding an entered value. An array index is kept as its number is
    /// written, since a `$ref` may spell it with leading zeros (`allOf/01`).
    fn insert(&mut self, pointer: &[String], document: &Value, entered: bool) -> usize {
        let nodes: &mut Vec<EnteredNode> = &mut self.0;
        let mut at: usize = 0;
        nodes[at].entered |= entered;
        let mut value: Option<&Value> = Some(document);
        for segment in pointer {
            let key: String = match (value, segment.parse::<usize>()) {
                (Some(Value::Array(_)), Ok(index)) => index.to_string(),
                _ => segment.clone(),
            };
            value = value.and_then(|value| raw_get(value, segment));
            let new: usize = nodes.len();
            at = *nodes[at].below.entry(key).or_insert(new);
            if at == new {
                nodes.push(EnteredNode::default());
            }
            nodes[at].entered |= entered;
        }
        at
    }

    /// The entry of the document's root.
    fn root() -> Entry {
        Entry {
            in_unknown: false,
            node: Some(0),
            sibling: None,
        }
    }

    /// The entry of the value at `segment` of a value at `entry`.
    fn below(&self, entry: Entry, segment: Segment<'_>) -> Entry {
        let node: Option<usize> = entry.node.and_then(|at| {
            let below: &HashMap<String, usize> = &self.0[at].below;
            match segment {
                Segment::Key(key) => below.get(key),
                Segment::Index(index) => below.get(&index.to_string()),
            }
            .copied()
        });
        Entry {
            in_unknown: entry.in_unknown || node.is_some_and(|at| self.0[at].unknown),
            node,
            sibling: entry.sibling,
        }
    }

    /// Whether the value at `entry` is one a `$ref` names as a schema ([`Entered::Data`]).
    fn is_schema(&self, entry: Entry) -> bool {
        entry.node.is_some_and(|at| self.0[at].schema)
    }

    /// Whether a reference names the value at `entry`.
    fn is_target(&self, entry: Entry) -> bool {
        entry.node.is_some_and(|at| self.0[at].target)
    }

    /// Whether a `$ref` entered the value at `entry` or anything in it.
    fn is_entered(&self, entry: Entry) -> bool {
        entry.in_unknown || entry.node.is_some_and(|at| self.0[at].entered)
    }

    /// Pushes `node`, a value outside the schema positions, unless no `$ref` entered it or
    /// anything in it.
    fn push<'v>(
        &self,
        stack: &mut Vec<Visit<'v>>,
        node: &'v mut Value,
        parent: Scope,
        entry: Entry,
    ) {
        if self.is_entered(entry) {
            stack.push(Visit {
                node,
                parent,
                schema_position: false,
                read: entry.in_unknown,
                typed: false,
                entry,
            });
        }
    }
}

/// Whether the model holds `value`, the value of `keyword` in a schema it holds typed, as typed
/// subschemas: it does for these keywords whatever the draft (but in strict draft 3 `extends` and
/// `type` in place of draft 4's `allOf`, `anyOf` and `oneOf`), unless a value among them is not a
/// schema.
fn is_typed_field(keyword: &str, value: &Value, dialect: Dialect) -> bool {
    let schema = |value: &Value| matches!(value, Value::Object(_) | Value::Bool(_));
    match (keyword, value) {
        ("$defs" | "definitions" | "properties", Value::Object(map)) => map.values().all(schema),
        ("allOf" | "anyOf" | "oneOf", Value::Array(items)) => {
            !dialect.strict_draft3() && items.iter().all(schema)
        }
        ("extends", value) => dialect.strict_draft3() && draft3::are_schemas(value),
        ("type", value) => dialect.strict_draft3() && draft3::is_union(value, dialect),
        ("items" | "additionalProperties", value) => schema(value),
        _ => false,
    }
}

/// Calls `push` with every subschema directly under `object`, by `dialect`'s keyword table.
fn push_subschemas<'v>(
    object: &'v mut Map<String, Value>,
    dialect: Dialect,
    mut push: impl FnMut(&'v mut Value),
) {
    for (key, child) in object.iter_mut() {
        let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
            continue;
        };
        push_position(position, child, |_, child| push(child));
    }
}

/// Calls `push` with every subschema in `value`, the value of a keyword whose subschemas sit at
/// `position`, and its segment under it (`None` for `value` itself).
fn push_position<'v>(
    position: SubschemaPosition,
    value: &'v mut Value,
    mut push: impl FnMut(Option<Segment<'v>>, &'v mut Value),
) {
    match (position, value) {
        (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, value @ Value::Array(_))
        | (SubschemaPosition::Map, value @ Value::Object(_)) => {
            for (segment, child) in raw_entries_mut(value) {
                push(Some(segment), child);
            }
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => push(None, value),
        (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
    }
}

/// Rewrites the bounds the model normalises draft 4's boolean form into back into draft 4's own,
/// as `dialect` says, so a draft-4 implementation reads the bundle: under
/// [`ExclusiveBounds::BooleanModifier`] a numeric `exclusiveMinimum` without `minimum` becomes
/// `minimum` with `exclusiveMinimum: true` (likewise for `exclusiveMaximum`). Drafts 0 to 2 do not
/// define these keywords. Iterative.
pub(super) fn restore_draft4_bounds(value: &mut Value, dialect: Dialect) {
    if dialect.exclusive_bounds != ExclusiveBounds::BooleanModifier || dialect.before_draft3() {
        return;
    }
    let mut stack: Vec<&mut Value> = vec![value];
    while let Some(node) = stack.pop() {
        let Value::Object(object) = node else {
            continue;
        };
        for (modifier, bound) in [
            ("exclusiveMinimum", "minimum"),
            ("exclusiveMaximum", "maximum"),
        ] {
            if object.get(modifier).is_some_and(Value::is_number)
                && !object.contains_key(bound)
                && let Some(limit) = object.remove(modifier)
            {
                object.insert(bound.to_string(), limit);
                object.insert(modifier.to_string(), Value::Bool(true));
            }
        }
        push_subschemas(object, dialect, |child| stack.push(child));
    }
}

#[cfg(test)]
mod tests {
    use super::{relative_uri, strict_reference};
    use crate::json_pointer::push_uri_fragment;
    use crate::json_schema::json_schema::Schema;
    use crate::json_schema::registry::{OfflineRetriever, Registry, RegistryError, Uri, parse_uri};
    use crate::json_schema::settings::{InputFormat, JsonSchemaSettings};
    use crate::validator::CompiledSchema;
    use serde_json::{Map, Value, json};

    const ROOT_URI: &str = "https://example.com/schemas/root.json";

    /// The bundle of `root`, read from [`ROOT_URI`], with `documents` available by URI.
    fn bundle(root: &Value, documents: &[(&str, Value)]) -> Value {
        let schema: Schema = Schema::try_from(root).expect("parse root");
        let mut builder = Registry::builder().base_uri(ROOT_URI);
        for (uri, document) in documents {
            builder = builder.document(*uri, document.clone());
        }
        let registry: Registry<'_> = builder.build(&schema).expect("build registry");
        registry.bundle().expect("bundle")
    }

    /// Why a verdict could not be reached: the step that failed, with its error.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum RoundTripError {
        Parse(String),
        Build(Vec<RegistryError>),
        Compile(String),
        Bundle(String),
    }

    /// The verdict of each instance, or why there is none.
    type Verdicts = Result<Vec<bool>, RoundTripError>;

    /// The verdict of each of `instances` against `root` (read from [`ROOT_URI`] with
    /// `documents`), then against its bundle alone, read from `bundle_uri` with no retrieval;
    /// the step that failed in place of either.
    fn verdicts(
        root: &Value,
        documents: &[(&str, Value)],
        bundle_uri: &str,
        instances: &[Value],
    ) -> (Verdicts, Verdicts) {
        match original_verdicts_and_bundle(root, documents, instances) {
            Ok((original, bundle)) => (
                Ok(original),
                bundle_verdicts(&bundle, bundle_uri, instances),
            ),
            // No verdicts to compare: the original's error, against none, fails the test.
            Err(error) => (Err(error), Ok(Vec::new())),
        }
    }

    /// The verdict of each of `instances` against `root` (read from [`ROOT_URI`] with
    /// `documents`), and its bundle.
    fn original_verdicts_and_bundle(
        root: &Value,
        documents: &[(&str, Value)],
        instances: &[Value],
    ) -> Result<(Vec<bool>, Value), RoundTripError> {
        let schema: Schema =
            Schema::try_from(root).map_err(|e| RoundTripError::Parse(e.to_string()))?;
        let mut builder = Registry::builder().base_uri(ROOT_URI);
        for (uri, document) in documents {
            builder = builder.document(*uri, document.clone());
        }
        let registry: Registry<'_> = builder
            .build(&schema)
            .map_err(|e| RoundTripError::Build(e.into_vec()))?;
        let compiled: CompiledSchema =
            CompiledSchema::new(&registry).map_err(|e| RoundTripError::Compile(e.to_string()))?;
        let bundle: Value = registry
            .bundle()
            .map_err(|e| RoundTripError::Bundle(e.to_string()))?;
        Ok((
            instances.iter().map(|i| compiled.is_valid(i)).collect(),
            bundle,
        ))
    }

    /// The verdict of each of `instances` against `bundle` alone, read from `bundle_uri` with no
    /// retrieval.
    fn bundle_verdicts(bundle: &Value, bundle_uri: &str, instances: &[Value]) -> Verdicts {
        let schema: Schema =
            Schema::try_from(bundle).map_err(|e| RoundTripError::Parse(e.to_string()))?;
        let registry: Registry<'_> = Registry::builder()
            .base_uri(bundle_uri)
            .retriever(OfflineRetriever)
            .build(&schema)
            .map_err(|e| RoundTripError::Build(e.into_vec()))?;
        let compiled: CompiledSchema =
            CompiledSchema::new(&registry).map_err(|e| RoundTripError::Compile(e.to_string()))?;
        Ok(instances.iter().map(|i| compiled.is_valid(i)).collect())
    }

    fn uri(text: &str) -> Uri {
        parse_uri(text).expect("absolute URI")
    }

    // --- Embedding ---

    #[test]
    fn schema_without_external_references_bundles_to_itself() {
        let root: Value = json!({"$defs": {"a": {"type": "string"}}, "$ref": "#/$defs/a"});
        let expected: Value = root.clone();
        let actual: Value = bundle(&root, &[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_default_is_kept_in_root_and_embedded_documents() {
        let root: Value = json!({
            "properties": {
                "z": {"type": ["null", "string"], "default": null},
                "home": {"$ref": "address.json"}
            },
            "$defs": {"inner": {"$id": "inner.json", "default": null}}
        });
        let address: Value = json!({"properties": {"city": {"default": null}}});
        let expected: Value = json!({
            "properties": {
                "z": {"type": ["null", "string"], "default": null},
                "home": {"$ref": "address.json"}
            },
            "$defs": {
                "inner": {"$id": "inner.json", "default": null},
                "address.json": {
                    "$id": "address.json",
                    "properties": {"city": {"default": null}}
                }
            }
        });
        let actual: Value = bundle(
            &root,
            &[("https://example.com/schemas/address.json", address)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn absent_default_stays_absent() {
        let root: Value = json!({"properties": {"z": {"type": ["null", "string"]}}});
        let expected: Value = root.clone();
        let actual: Value = bundle(&root, &[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn referenced_document_is_embedded_under_defs_with_a_relative_id() {
        let root: Value = json!({"properties": {"home": {"$ref": "address.json"}}});
        let address: Value = json!({"type": "object", "required": ["city"]});
        let expected: Value = json!({
            "properties": {"home": {"$ref": "address.json"}},
            "$defs": {
                "address.json": {"$id": "address.json", "type": "object", "required": ["city"]}
            }
        });
        let actual: Value = bundle(
            &root,
            &[("https://example.com/schemas/address.json", address)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn documents_reached_through_embedded_documents_are_embedded_once() {
        let root: Value = json!({"properties": {
            "a": {"$ref": "types/a.json"},
            "b": {"$ref": "types/b.json#/$defs/x"}
        }});
        let a: Value = json!({"items": {"$ref": "b.json#/$defs/x"}});
        let b: Value = json!({"$defs": {"x": {"type": "integer"}, "back": {"$ref": "a.json"}}});
        let expected: Value = json!({
            "properties": {
                "a": {"$ref": "types/a.json"},
                "b": {"$ref": "types/b.json#/$defs/x"}
            },
            "$defs": {
                "types/a.json": {"$id": "types/a.json", "items": {"$ref": "b.json#/$defs/x"}},
                "types/b.json": {
                    "$id": "types/b.json",
                    "$defs": {"x": {"type": "integer"}, "back": {"$ref": "a.json"}}
                }
            }
        });
        let actual: Value = bundle(
            &root,
            &[
                ("https://example.com/schemas/types/a.json", a),
                ("https://example.com/schemas/types/b.json", b),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_a_retrieval_uri_is_rewritten_to_the_document_id() {
        let root: Value = json!({"$ref": "money.json#/$defs/amount"});
        let money: Value = json!({
            "$id": "https://other.org/money",
            "$defs": {"amount": {"type": "number"}}
        });
        let expected: Value = json!({
            "$ref": "https://other.org/money#/$defs/amount",
            "$defs": {
                "https://other.org/money": {
                    "$id": "https://other.org/money",
                    "$defs": {"amount": {"type": "number"}}
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/money.json", money)]);
        assert_eq!(expected, actual);
    }

    const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT_2019_09: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

    /// A document of `schema` retrieved from `money.json` whose `$id` names it otherwise.
    fn renamed_money(schema: &str) -> (&'static str, Value) {
        (
            "https://example.com/schemas/money.json",
            json!({"$schema": schema, "$id": "https://other.org/money", "type": "number"}),
        )
    }

    /// The same three references to `money.json` by its retrieval URI.
    fn three_references() -> Value {
        json!({
            "r": {"$ref": "money.json"},
            "d": {"$dynamicRef": "money.json"},
            "c": {"$recursiveRef": "money.json"}
        })
    }

    #[test]
    fn bundle_rewrites_only_ref_and_dynamic_ref_in_2020_12() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "properties": {
                "r": {"$ref": "https://other.org/money"},
                "d": {"$dynamicRef": "https://other.org/money"},
                "c": {"$recursiveRef": "money.json"}
            },
            "$defs": {"https://other.org/money": {
                "$schema": DRAFT_2020_12,
                "$id": "https://other.org/money",
                "type": "number"
            }}
        });
        let root: Value = json!({"$schema": DRAFT_2020_12, "properties": three_references()});
        let actual: Value = bundle(&root, &[renamed_money(DRAFT_2020_12)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn bundle_rewrites_only_ref_and_recursive_ref_in_2019_09() {
        let expected: Value = json!({
            "$schema": DRAFT_2019_09,
            "properties": {
                "r": {"$ref": "https://other.org/money"},
                "d": {"$dynamicRef": "money.json"},
                "c": {"$recursiveRef": "https://other.org/money"}
            },
            "$defs": {"https://other.org/money": {
                "$schema": DRAFT_2019_09,
                "$id": "https://other.org/money",
                "type": "number"
            }}
        });
        let root: Value = json!({"$schema": DRAFT_2019_09, "properties": three_references()});
        let actual: Value = bundle(&root, &[renamed_money(DRAFT_2019_09)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn bundle_rewrites_only_ref_in_draft7() {
        let expected: Value = json!({
            "$schema": DRAFT_07,
            "properties": {
                "r": {"$ref": "https://other.org/money"},
                "d": {"$dynamicRef": "money.json"},
                "c": {"$recursiveRef": "money.json"}
            },
            "definitions": {"https://other.org/money": {
                "$schema": DRAFT_07,
                "$id": "https://other.org/money",
                "type": "number"
            }}
        });
        let root: Value = json!({"$schema": DRAFT_07, "properties": three_references()});
        let actual: Value = bundle(&root, &[renamed_money(DRAFT_07)]);
        assert_eq!(expected, actual);
    }

    /// Each embedded resource is read in its own draft: a 2019-09 resource inside a 2020-12
    /// document rewrites its `$recursiveRef`, and a 2020-12 one inside a 2019-09 document its
    /// `$dynamicRef`, while their parents keep theirs as written.
    #[test]
    fn bundle_rewrites_the_references_of_each_resources_own_draft() {
        // [`three_references`] as a resource of `schema` writes them in the bundle.
        let written = |schema: &str| -> Value {
            let (d, c): (&str, &str) = if schema == DRAFT_2019_09 {
                ("money.json", "https://other.org/money")
            } else {
                ("https://other.org/money", "money.json")
            };
            json!({
                "r": {"$ref": "https://other.org/money"},
                "d": {"$dynamicRef": d},
                "c": {"$recursiveRef": c}
            })
        };
        let expected: Vec<Value> = [
            (DRAFT_2020_12, DRAFT_2019_09),
            (DRAFT_2019_09, DRAFT_2020_12),
        ]
        .map(|(outer, inner): (&str, &str)| {
            json!({
                "$schema": outer,
                "properties": written(outer),
                "$defs": {
                    "inner": {
                        "$schema": inner,
                        "$id": "https://example.com/schemas/inner.json",
                        "properties": written(inner)
                    },
                    "https://other.org/money": {
                        "$schema": outer,
                        "$id": "https://other.org/money",
                        "type": "number"
                    }
                }
            })
        })
        .to_vec();
        let actual: Vec<Value> = [
            (DRAFT_2020_12, DRAFT_2019_09),
            (DRAFT_2019_09, DRAFT_2020_12),
        ]
        .map(|(outer, inner): (&str, &str)| {
            let root: Value = json!({
                "$schema": outer,
                "properties": three_references(),
                "$defs": {"inner": {
                    "$schema": inner,
                    "$id": "https://example.com/schemas/inner.json",
                    "properties": three_references()
                }}
            });
            bundle(&root, &[renamed_money(outer)])
        })
        .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn existing_definition_keeps_its_key_and_the_document_takes_a_suffix() {
        let root: Value = json!({
            "$ref": "a.json",
            "$defs": {"a.json": {"type": "null"}}
        });
        let expected: Value = json!({
            "$ref": "a.json",
            "$defs": {
                "a.json": {"type": "null"},
                "a.json_2": {"$id": "a.json", "type": "string"}
            }
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/a.json",
                json!({"type": "string"}),
            )],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_documents_become_objects() {
        let root: Value = json!({"anyOf": [{"$ref": "yes.json"}, {"$ref": "no.json"}]});
        let expected: Value = json!({
            "anyOf": [{"$ref": "yes.json"}, {"$ref": "no.json"}],
            "$defs": {
                "no.json": {"$id": "no.json", "not": {}},
                "yes.json": {"$id": "yes.json"}
            }
        });
        let actual: Value = bundle(
            &root,
            &[
                ("https://example.com/schemas/yes.json", json!(true)),
                ("https://example.com/schemas/no.json", json!(false)),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn standard_metaschema_is_not_embedded() {
        let root: Value = json!({"$ref": "https://json-schema.org/draft/2020-12/schema"});
        let expected: Value = root.clone();
        let actual: Value = bundle(&root, &[]);
        assert_eq!(expected, actual);
    }

    // --- Drafts ---

    #[test]
    fn draft7_root_embeds_under_definitions() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": {"$ref": "item.json"}
        });
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": {"$ref": "item.json"},
            "definitions": {"item.json": {"$id": "item.json", "type": "integer"}}
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/item.json",
                json!({"type": "integer"}),
            )],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_document_with_root_ref_moves_the_ref_into_all_of() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "alias.json"
        });
        let alias: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "#/definitions/n",
            "type": "string",
            "definitions": {"n": {"type": "number"}}
        });
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "allOf": [{"$ref": "alias.json"}],
            "definitions": {
                "alias.json": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "alias.json",
                    "allOf": [{"$ref": "#/definitions/n"}],
                    "definitions": {"n": {"type": "number"}}
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/alias.json", alias)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newer_document_with_root_ref_in_a_draft7_root_moves_the_ref_into_all_of() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {"p": {"$ref": "ext.json"}}
        });
        let ext: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/a",
            "maxItems": 1,
            "$defs": {"a": {"type": "array"}}
        });
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {"p": {"$ref": "ext.json"}},
            "definitions": {
                "ext.json": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "ext.json",
                    "allOf": [{"$ref": "#/$defs/a"}],
                    "maxItems": 1,
                    "$defs": {"a": {"type": "array"}}
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/ext.json", ext)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newer_document_with_root_ref_and_all_of_in_a_draft4_root_appends_the_ref() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "items": {"$ref": "ext.json"}
        });
        let ext: Value = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$ref": "#/$defs/a",
            "allOf": [{"minimum": 0}],
            "$defs": {"a": {"type": "integer"}}
        });
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "items": {"$ref": "ext.json"},
            "definitions": {
                "ext.json": {
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "$id": "ext.json",
                    "id": "ext.json",
                    "allOf": [{"minimum": 0}, {"$ref": "#/$defs/a"}],
                    "$defs": {"a": {"type": "integer"}}
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/ext.json", ext)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn newer_document_with_root_ref_in_a_2019_09_root_keeps_the_ref() {
        let root: Value = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {"p": {"$ref": "ext.json"}}
        });
        let ext: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/a",
            "maxItems": 1,
            "$defs": {"a": {"type": "array"}}
        });
        let expected: Value = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {"p": {"$ref": "ext.json"}},
            "$defs": {
                "ext.json": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "ext.json",
                    "$ref": "#/$defs/a",
                    "maxItems": 1,
                    "$defs": {"a": {"type": "array"}}
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/ext.json", ext)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_document_in_a_newer_root_keeps_draft4_shapes() {
        let root: Value = json!({"$ref": "old.json"});
        let old: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "properties": {"n": {"id": "#n", "minimum": 0, "exclusiveMinimum": true}}
        });
        let expected: Value = json!({
            "$ref": "old.json",
            "$defs": {
                "old.json": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "$id": "old.json",
                    "id": "old.json",
                    "properties": {"n": {"id": "#n", "minimum": 0, "exclusiveMinimum": true}}
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/old.json", old)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_of_another_draft_gets_its_schema() {
        let root: Value = json!({"$ref": "new.json"});
        let new: Value = json!({"$schema": "https://json-schema.org/draft/2019-09/schema"});
        let expected: Value = json!({
            "$ref": "new.json",
            "$defs": {
                "new.json": {
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "$id": "new.json"
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/new.json", new)]);
        assert_eq!(expected, actual);
    }

    // --- Same verdicts ---

    #[test]
    fn bundle_validates_like_the_documents_it_holds() {
        let root: Value = json!({
            "type": "object",
            "properties": {
                "price": {"$ref": "money.json#/$defs/amount"},
                "tags": {"$ref": "types/list.json"}
            }
        });
        let documents: [(&str, Value); 3] = [
            (
                "https://example.com/schemas/money.json",
                json!({"$id": "https://other.org/money", "$defs": {"amount": {"minimum": 0}}}),
            ),
            (
                "https://example.com/schemas/types/list.json",
                json!({"type": "array", "items": {"$ref": "item.json"}}),
            ),
            (
                "https://example.com/schemas/types/item.json",
                json!({"type": "string", "maxLength": 3}),
            ),
        ];
        let instances: [Value; 4] = [
            json!({"price": 1, "tags": ["a"]}),
            json!({"price": -1}),
            json!({"tags": ["long"]}),
            json!({"tags": [1]}),
        ];
        let (expected, actual): (Verdicts, Verdicts) =
            verdicts(&root, &documents, ROOT_URI, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn bundle_validates_the_same_when_read_from_another_location() {
        let root: Value = json!({"items": {"$ref": "types/item.json"}});
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/types/item.json",
            json!({"type": "integer"}),
        )];
        let instances: [Value; 2] = [json!([1]), json!(["x"])];
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &root,
            &documents,
            "file:///elsewhere/bundle.json",
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_bundle_validates_like_the_documents_it_holds() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "alias.json"
        });
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/alias.json",
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$ref": "#/definitions/n",
                "type": "string",
                "definitions": {"n": {"type": "number"}}
            }),
        )];
        let instances: [Value; 2] = [json!(1), json!("x")];
        let (expected, actual): (Verdicts, Verdicts) =
            verdicts(&root, &documents, ROOT_URI, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_bundle_validates_like_the_documents_it_holds() {
        let root: Value = json!({"$ref": "old.json"});
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/old.json",
            json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "minimum": 0,
                "exclusiveMinimum": true
            }),
        )];
        let instances: [Value; 2] = [json!(0), json!(1)];
        let (expected, actual): (Verdicts, Verdicts) =
            verdicts(&root, &documents, ROOT_URI, &instances);
        assert_eq!(expected, actual);
    }

    /// The verdicts on `{"p": ...}` instances of a root of `root_schema` whose `p` references a
    /// document of `document_schema` with a root `$ref` beside `maxItems` and
    /// `unevaluatedItems`, unbundled and from its bundle alone.
    fn newer_document_with_root_ref_verdicts(
        root_schema: &str,
        document_schema: &str,
    ) -> (Verdicts, Verdicts) {
        let root: Value = json!({
            "$schema": root_schema,
            "properties": {"p": {"$ref": "ext.json"}}
        });
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/ext.json",
            json!({
                "$schema": document_schema,
                "$ref": "#/$defs/a",
                "maxItems": 2,
                "unevaluatedItems": false,
                "$defs": {"a": {"type": "array", "items": {"type": "integer"}}}
            }),
        )];
        let instances: [Value; 5] = [
            json!({"p": [1]}),
            json!({"p": [1, 2, 3]}),
            json!({"p": ["x"]}),
            json!({"p": "x"}),
            json!({}),
        ];
        verdicts(&root, &documents, ROOT_URI, &instances)
    }

    #[test]
    fn draft7_bundle_of_a_2020_12_document_with_root_ref_validates_the_same() {
        let (expected, actual): (Verdicts, Verdicts) =
            newer_document_with_root_ref_verdicts(DRAFT7, DRAFT2020);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_bundle_of_a_2019_09_document_with_root_ref_validates_the_same() {
        let (expected, actual): (Verdicts, Verdicts) =
            newer_document_with_root_ref_verdicts(DRAFT6, DRAFT2019);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_bundle_of_a_2020_12_document_with_root_ref_validates_the_same() {
        let (expected, actual): (Verdicts, Verdicts) =
            newer_document_with_root_ref_verdicts(DRAFT4, DRAFT2020);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_bundle_of_a_2020_12_document_with_root_ref_validates_the_same() {
        let (expected, actual): (Verdicts, Verdicts) =
            newer_document_with_root_ref_verdicts(DRAFT2019, DRAFT2020);
        assert_eq!(expected, actual);
    }

    // --- Strict URI references ---

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT2019: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT2020: &str = "https://json-schema.org/draft/2020-12/schema";

    /// A string document at `https://example.com/schemas/<name>`, referenced by the root as
    /// `name`.
    fn string_document_bundle(name: &str) -> Value {
        bundle(
            &json!({"$ref": name}),
            &[(
                &format!("https://example.com/schemas/{name}"),
                json!({"type": "string"}),
            )],
        )
    }

    #[test]
    fn percent_encoded_retrieval_uri_embeds_with_a_strict_id() {
        let expected: Value = json!({
            "$ref": "%C3%BC.json",
            "$defs": {"%C3%BC.json": {"$id": "%C3%BC.json", "type": "string"}}
        });
        let actual: Value = string_document_bundle("%C3%BC.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn raw_retrieval_uri_embeds_with_a_strict_id_and_keeps_the_ref_as_written() {
        let expected: Value = json!({
            "$ref": "ü.json",
            "$defs": {"%C3%BC.json": {"$id": "%C3%BC.json", "type": "string"}}
        });
        let actual: Value = string_document_bundle("ü.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn lower_case_hex_retrieval_uri_embeds_with_an_upper_case_strict_id() {
        let expected: Value = json!({
            "$ref": "%c3%bc.json",
            "$defs": {"%C3%BC.json": {"$id": "%C3%BC.json", "type": "string"}}
        });
        let actual: Value = string_document_bundle("%c3%bc.json");
        assert_eq!(expected, actual);
    }

    /// The bundle of a root that references `e.json#<fragment>` (from a schema with `$id`
    /// `nested_id` two directories down, when given), where `e.json`'s root `$id` is `id`.
    fn renamed_document_bundle(id: &str, fragment: &str, nested_id: Option<&str>) -> Value {
        let root: Value = match nested_id {
            Some(nested) => json!({"properties": {"x": {
                "$id": nested,
                "$ref": format!("../../e.json{fragment}")
            }}}),
            None => json!({"$ref": format!("e.json{fragment}")}),
        };
        bundle(
            &root,
            &[(
                "https://example.com/schemas/e.json",
                json!({"$id": id, "$defs": {"ö": {"type": "string"}}}),
            )],
        )
    }

    #[test]
    fn percent_encoded_root_id_is_rewritten_as_a_strict_relative_reference() {
        let expected: Value = json!({
            "$ref": "../%C3%A9",
            "$defs": {"../%C3%A9": {"$id": "../%C3%A9", "$defs": {"ö": {"type": "string"}}}}
        });
        let actual: Value = renamed_document_bundle("https://example.com/%C3%A9", "", None);
        assert_eq!(expected, actual);
    }

    #[test]
    fn raw_root_id_is_rewritten_as_a_strict_relative_reference() {
        let expected: Value = json!({
            "$ref": "../%C3%A9",
            "$defs": {"../%C3%A9": {"$id": "../%C3%A9", "$defs": {"ö": {"type": "string"}}}}
        });
        let actual: Value = renamed_document_bundle("https://example.com/é", "", None);
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewritten_reference_writes_its_fragment_strict() {
        let expected: Value = json!({
            "$ref": "../%C3%A9#/$defs/%C3%B6",
            "$defs": {"../%C3%A9": {"$id": "../%C3%A9", "$defs": {"ö": {"type": "string"}}}}
        });
        let actual: Value = renamed_document_bundle("https://example.com/é", "#/$defs/ö", None);
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewritten_reference_with_an_encoded_fragment_stays_strict() {
        let expected: Value = json!({
            "$ref": "../%C3%A9#/$defs/%C3%B6",
            "$defs": {"../%C3%A9": {"$id": "../%C3%A9", "$defs": {"ö": {"type": "string"}}}}
        });
        let actual: Value =
            renamed_document_bundle("https://example.com/%C3%A9", "#/$defs/%c3%b6", None);
        assert_eq!(expected, actual);
    }

    /// The document at `https://example.com/schemas/e.json` whose root `$id` is
    /// `https://example.com/é` and whose root resource declares the anchor `a` (a 2020-12
    /// `$anchor`, or a draft 7 fragment `$id`).
    fn anchored_renamed_document(draft7: bool) -> (&'static str, Value) {
        let document: Value = if draft7 {
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/é",
                "definitions": {"x": {"$id": "#a", "type": "string"}}
            })
        } else {
            json!({
                "$id": "https://example.com/é",
                "$defs": {"x": {"$anchor": "a", "type": "string"}}
            })
        };
        ("https://example.com/schemas/e.json", document)
    }

    #[test]
    fn reference_to_an_anchor_through_a_retrieval_uri_is_rewritten_with_its_anchor() {
        let root: Value = json!({"$ref": "e.json#a"});
        let expected: Value = json!({
            "$ref": "../%C3%A9#a",
            "$defs": {"../%C3%A9": {
                "$id": "../%C3%A9",
                "$defs": {"x": {"$anchor": "a", "type": "string"}}
            }}
        });
        let actual: Value = bundle(&root, &[anchored_renamed_document(false)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_reference_to_an_anchor_through_a_retrieval_uri_is_rewritten_with_its_anchor() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": {"$ref": "e.json#a"}
        });
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": {"$ref": "../%C3%A9#a"},
            "definitions": {"../%C3%A9": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "../%C3%A9",
                "definitions": {"x": {"$id": "#a", "type": "string"}}
            }}
        });
        let actual: Value = bundle(&root, &[anchored_renamed_document(true)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn bundle_of_an_anchor_through_a_retrieval_uri_validates_like_the_documents() {
        let root: Value = json!({"$ref": "e.json#a"});
        let instances: [Value; 2] = [json!("s"), json!(1)];
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &root,
            &[anchored_renamed_document(false)],
            ROOT_URI,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_bundle_of_an_anchor_through_a_retrieval_uri_validates_like_the_documents() {
        let root: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": {"$ref": "e.json#a"}
        });
        let instances: [Value; 2] = [json!(["s"]), json!([1])];
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &root,
            &[anchored_renamed_document(true)],
            ROOT_URI,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_rewritten_inside_a_nested_non_ascii_resource_is_strict_relative_to_it() {
        let expected: Value = json!({
            "properties": {"x": {
                "$id": "https://example.com/schemas/nested/ö/x.json",
                "$ref": "../../../%C3%A9"
            }},
            "$defs": {"../%C3%A9": {"$id": "../%C3%A9", "$defs": {"ö": {"type": "string"}}}}
        });
        let actual: Value = renamed_document_bundle(
            "https://example.com/é",
            "",
            Some("https://example.com/schemas/nested/ö/x.json"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_host_is_percent_encoded_in_the_id_and_the_rewritten_reference() {
        let expected: Value = json!({
            "$ref": "https://ex%C3%A4mple.com/h",
            "$defs": {
                "https://ex%C3%A4mple.com/h": {
                    "$id": "https://ex%C3%A4mple.com/h",
                    "$defs": {"ö": {"type": "string"}}
                }
            }
        });
        let actual: Value = renamed_document_bundle("https://exämple.com/h", "", None);
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_query_is_percent_encoded_in_the_id() {
        let expected: Value = json!({
            "$ref": "q.json?v=é",
            "$defs": {"q.json?v=%C3%A9": {"$id": "q.json?v=%C3%A9", "type": "string"}}
        });
        let actual: Value = string_document_bundle("q.json?v=é");
        assert_eq!(expected, actual);
    }

    #[test]
    fn documents_in_a_non_ascii_directory_get_strict_ids_and_keep_their_refs() {
        let root: Value = json!({"$ref": "tÿpes/a.json"});
        let expected: Value = json!({
            "$ref": "tÿpes/a.json",
            "$defs": {
                "t%C3%BFpes/a.json": {"$id": "t%C3%BFpes/a.json", "items": {"$ref": "b-ü.json"}},
                "t%C3%BFpes/b-%C3%BC.json": {
                    "$id": "t%C3%BFpes/b-%C3%BC.json",
                    "type": "integer"
                }
            }
        });
        let actual: Value = bundle(
            &root,
            &[
                (
                    "https://example.com/schemas/tÿpes/a.json",
                    json!({"items": {"$ref": "b-ü.json"}}),
                ),
                (
                    "https://example.com/schemas/tÿpes/b-ü.json",
                    json!({"type": "integer"}),
                ),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// The bundle of a `schema` root with `$ref: e.json`, where `e.json` (same draft) has the
    /// root id `https://example.com/%C3%A9` and references a local definition.
    fn renamed_draft_bundle(schema: &str, id_keyword: &str) -> Value {
        bundle(
            &json!({"$schema": schema, "$ref": "e.json"}),
            &[(
                "https://example.com/schemas/e.json",
                json!({
                    "$schema": schema,
                    id_keyword: "https://example.com/%C3%A9",
                    "allOf": [{"$ref": "#/definitions/ö"}],
                    "definitions": {"ö": {"type": "string"}}
                }),
            )],
        )
    }

    // --- References into the keywords beside a draft 3–7 root `$ref` ---

    const DRAFT3: &str = "http://json-schema.org/draft-03/schema#";

    /// Documents of the draft `schema` whose root `$ref` leads, some through another reference,
    /// into the keywords beside it, to a schema that takes strings only.
    fn root_ref_shapes(schema: &str) -> Vec<Value> {
        let string: Value = json!({"type": "string"});
        let id: &str = if [DRAFT3, DRAFT4].contains(&schema) {
            "id"
        } else {
            "$id"
        };
        let all_of: &str = if schema == DRAFT3 { "extends" } else { "allOf" };
        let mut shapes: Vec<Value> = vec![
            json!({"$ref": "#/definitions/X", "definitions": {"X": string}}),
            json!({"$ref": "#/$defs/X", "$defs": {"X": string}}),
            json!({"$ref": "#/properties/X", "properties": {"X": string}}),
            json!({"$ref": "#%2Fproperties/X", "properties": {"X": string}}),
            json!({"$ref": "#/x-d/X", "x-d": {"X": string}}),
            json!({"$ref": "#/x-d", "x-d": string}),
            json!({"$ref": "#/x-a%20b/c~1d", "x-a b": {"c/d": string}}),
            json!({"$ref": "#a", "properties": {"X": {id: "#a", "type": "string"}}}),
            json!({"$ref": "n.json", "properties": {"X": {id: "n.json", "type": "string"}}}),
            json!({"$ref": "n.json#/items", "properties": {"X": {id: "n.json", "items": string}}}),
            json!({
                "$ref": "#/definitions/X",
                "definitions": {"X": {"$ref": "#/properties/z"}},
                "properties": {"z": {"$ref": "#/items"}},
                "items": string
            }),
            json!({
                "$ref": "#/definitions/ref-siblings",
                "definitions": {"ref-siblings": {"$ref": "#/properties/X"}},
                "properties": {"X": string}
            }),
            json!({"$ref": format!("#/{all_of}/0"), all_of: [string]}),
            json!({"$ref": "#/default", "default": string}),
            json!({"$ref": "#/x-d/allOf/X", "x-d": {"allOf": {"X": string}}}),
            json!({
                "$ref": "#/properties/X",
                id: "https://example.org/ignored.json",
                "properties": {"X": string}
            }),
        ];
        for shape in &mut shapes {
            shape["$schema"] = json!(schema);
        }
        shapes
    }

    /// The instances for [`root_ref_shapes`], the first alone valid.
    fn shape_instances() -> Vec<Value> {
        vec![json!("a"), json!(1), json!({"X": 1, "z": 1})]
    }

    /// The verdicts, original and bundle, that every one of `count` shapes should have.
    fn shape_verdicts(count: usize) -> Vec<(Verdicts, Verdicts)> {
        let verdicts: Verdicts = Ok(vec![true, false, false]);
        vec![(verdicts.clone(), verdicts); count]
    }

    /// The verdicts of each shape of `schema` as the root, beside an embedded document.
    fn root_shape_verdicts(schema: &str) -> Vec<(Verdicts, Verdicts)> {
        root_ref_shapes(schema)
            .into_iter()
            .map(|mut root| {
                root["definitions"]["other"] = json!({"$ref": "other.json"});
                let documents: [(&str, Value); 1] = [(
                    "https://example.com/schemas/other.json",
                    json!({"$schema": schema, "type": "integer"}),
                )];
                verdicts(&root, &documents, ROOT_URI, &shape_instances())
            })
            .collect()
    }

    /// The verdicts of each shape of `schema` as a document embedded in a root of `root_schema`.
    fn embedded_shape_verdicts(root_schema: &str, schema: &str) -> Vec<(Verdicts, Verdicts)> {
        let root: Value = json!({
            "$schema": root_schema,
            "properties": {"a": {"$ref": "types/alias.json"}}
        });
        let instances: Vec<Value> = shape_instances()
            .into_iter()
            .map(|instance| json!({"a": instance}))
            .collect();
        root_ref_shapes(schema)
            .into_iter()
            .map(|alias| {
                let documents: [(&str, Value); 1] =
                    [("https://example.com/schemas/types/alias.json", alias)];
                verdicts(&root, &documents, ROOT_URI, &instances)
            })
            .collect()
    }

    #[test]
    fn draft3_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = root_shape_verdicts(DRAFT3);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft3_embedded_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT3, DRAFT3);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = root_shape_verdicts(DRAFT4);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_embedded_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT4, DRAFT4);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = root_shape_verdicts(DRAFT6);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_embedded_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT6, DRAFT6);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = root_shape_verdicts(DRAFT7);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_embedded_root_ref_into_its_own_document_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT7, DRAFT7);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_ref_embedded_in_a_draft2020_root_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT2020, DRAFT7);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_ref_embedded_in_a_draft4_root_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT4, DRAFT7);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_root_ref_embedded_in_a_draft7_root_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT7, DRAFT4);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft3_root_ref_embedded_in_a_draft2020_root_keeps_its_verdicts_in_the_bundle() {
        let actual: Vec<(Verdicts, Verdicts)> = embedded_shape_verdicts(DRAFT2020, DRAFT3);
        let expected: Vec<(Verdicts, Verdicts)> = shape_verdicts(actual.len());
        assert_eq!(expected, actual);
    }

    /// The bundle of a draft 7 `root`, `$schema` left out of `root` and of the bundle, that
    /// references `other.json`, a string schema.
    fn draft7_bundle_beside_other(mut root: Value) -> Value {
        root["$schema"] = json!(DRAFT7);
        let mut bundled: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/other.json",
                json!({"$schema": DRAFT7, "type": "string"}),
            )],
        );
        if let Value::Object(object) = &mut bundled {
            object.remove("$schema");
        }
        bundled
    }

    /// The entry of `other.json` in [`draft7_bundle_beside_other`].
    fn other_entry() -> Value {
        json!({"$id": "other.json", "$schema": DRAFT7, "type": "string"})
    }

    #[test]
    fn keywords_beside_a_root_ref_become_a_definition_when_a_reference_leads_into_one() {
        let expected: Value = json!({
            "allOf": [{"$ref": "#/definitions/ref-siblings/allOf/0"}],
            "definitions": {
                "ref-siblings": {
                    "allOf": [{"$ref": "#/definitions/ref-siblings/properties/a"}],
                    "properties": {"a": {"$ref": "other.json"}},
                    "minLength": 3
                },
                "other.json": other_entry()
            }
        });
        let actual: Value = draft7_bundle_beside_other(json!({
            "$id": "https://example.com/ignored.json",
            "$ref": "#/allOf/0",
            "allOf": [{"$ref": "#/properties/a"}],
            "properties": {"a": {"$ref": "other.json"}},
            "minLength": 3
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_only_unused_references_lead_into_beside_a_root_ref_are_dropped() {
        let expected: Value = json!({
            "allOf": [{"$ref": "#/definitions/a"}],
            "definitions": {"a": {"$ref": "other.json"}, "other.json": other_entry()}
        });
        let actual: Value = draft7_bundle_beside_other(json!({
            "$ref": "#/definitions/a",
            "definitions": {"a": {"$ref": "other.json"}},
            "properties": {"b": {"$ref": "#/items"}},
            "items": {"$ref": "#/properties/b"}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn definition_for_the_keywords_beside_a_root_ref_takes_a_free_name() {
        let expected: Value = json!({
            "allOf": [{"$ref": "#/definitions/ref-siblings_3/properties/a"}],
            "definitions": {
                "ref-siblings": {},
                "ref-siblings_2": {},
                "ref-siblings_3": {"properties": {"a": {"$ref": "other.json"}}},
                "other.json": other_entry()
            }
        });
        let actual: Value = draft7_bundle_beside_other(json!({
            "$ref": "#/properties/a",
            "definitions": {"ref-siblings": {}, "ref-siblings_2": {}},
            "properties": {"a": {"$ref": "other.json"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_named_like_the_definition_for_the_keywords_beside_a_root_ref_takes_a_suffix() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$ref": "#/properties/a",
            "properties": {"a": {"$ref": "ref-siblings"}}
        });
        let expected: Value = json!({
            "$schema": DRAFT7,
            "allOf": [{"$ref": "#/definitions/ref-siblings/properties/a"}],
            "definitions": {
                "ref-siblings": {"properties": {"a": {"$ref": "ref-siblings"}}},
                "ref-siblings_2": {"$id": "ref-siblings", "$schema": DRAFT7}
            }
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/ref-siblings",
                json!({"$schema": DRAFT7}),
            )],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_from_outside_reach_the_keywords_beside_an_embedded_root_ref() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "properties": {
                "a": {"$ref": "alias.json#/properties/p"},
                "b": {"$ref": "https://example.com/schemas/alias.json#/definitions/d"},
                "c": {"$ref": "alias.json#a"},
                "d": {"$ref": "alias.json"}
            }
        });
        let alias: Value = json!({
            "$schema": DRAFT7,
            "$ref": "#/definitions/d",
            "properties": {"p": {"type": "string"}, "q": {"$id": "#a", "type": "null"}},
            "definitions": {"d": {"type": "integer"}}
        });
        let expected: Value = json!({
            "$schema": DRAFT7,
            "properties": {
                "a": {"$ref": "alias.json#/definitions/ref-siblings/properties/p"},
                "b": {"$ref": "https://example.com/schemas/alias.json#/definitions/d"},
                "c": {"$ref": "alias.json#a"},
                "d": {"$ref": "alias.json"}
            },
            "definitions": {
                "alias.json": {
                    "$schema": DRAFT7,
                    "$id": "alias.json",
                    "allOf": [{"$ref": "#/definitions/d"}],
                    "definitions": {
                        "d": {"type": "integer"},
                        "ref-siblings": {
                            "properties": {
                                "p": {"type": "string"},
                                "q": {"$id": "#a", "type": "null"}
                            }
                        }
                    }
                }
            }
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/alias.json", alias)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_from_outside_keep_their_verdicts_in_the_bundle() {
        let root: Value = json!({
            "$schema": DRAFT2020,
            "properties": {
                "a": {"$ref": "alias.json#/properties/p"},
                "b": {"$ref": "alias.json#/definitions/d"},
                "c": {"$dynamicRef": "alias.json#a"},
                "d": {"$ref": "alias.json"}
            }
        });
        let alias: Value = json!({
            "$schema": DRAFT7,
            "$ref": "#/definitions/d",
            "properties": {"p": {"type": "string"}, "q": {"$id": "#a", "type": "null"}},
            "definitions": {"d": {"type": "integer"}}
        });
        let instances: [Value; 8] = [
            json!({"a": "s"}),
            json!({"a": 1}),
            json!({"b": 1}),
            json!({"b": "s"}),
            json!({"c": null}),
            json!({"c": 1}),
            json!({"d": 1}),
            json!({"d": "s"}),
        ];
        let expected: (Verdicts, Verdicts) = {
            let verdicts: Verdicts = Ok([true, false].repeat(4));
            (verdicts.clone(), verdicts)
        };
        let actual: (Verdicts, Verdicts) = verdicts(
            &root,
            &[("https://example.com/schemas/alias.json", alias)],
            ROOT_URI,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_reference_into_the_keywords_beside_a_root_ref_is_encoded() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_refs(true).build();
        let root: Schema = Schema::new_from_serde_value(
            &json!({
                "$schema": DRAFT7,
                "$ref": "#/properties/A<B>",
                "properties": {"A<B>": {"$ref": "other.json"}}
            }),
            &settings,
        )
        .expect("parse root");
        let registry: Registry<'_> = Registry::builder()
            .base_uri(ROOT_URI)
            .settings(settings)
            .document(
                "https://example.com/schemas/other.json",
                json!({"$schema": DRAFT7, "type": "string"}),
            )
            .build(&root)
            .expect("build registry");
        let expected: Value = json!({
            "$schema": DRAFT7,
            "allOf": [{"$ref": "#/definitions/ref-siblings/properties/A%3CB%3E"}],
            "definitions": {
                "ref-siblings": {"properties": {"A<B>": {"$ref": "other.json"}}},
                "other.json": other_entry()
            }
        });
        let actual: Value = registry.bundle().expect("bundle");
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_ref_and_its_siblings_stay_when_nothing_is_embedded() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "$ref": "#/properties/a",
            "properties": {"a": {"type": "string"}}
        });
        let expected: Value = root.clone();
        let actual: Value = bundle(&root, &[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_reached_through_a_wrong_kind_value_under_an_unknown_keyword_is_embedded() {
        let root: Value = json!({
            "$ref": "#/x-a/allOf/title",
            "x-a": {"allOf": {"title": {"$ref": "other.json"}}}
        });
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = verdicts(
            &root,
            &[(
                "https://example.com/schemas/other.json",
                json!({"type": "string"}),
            )],
            ROOT_URI,
            &[json!("a"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    /// The verdicts on a string and a number, original and bundle, of a draft 7 `root` that
    /// references `other.json`.
    fn draft7_verdicts_beside_other(mut root: Value) -> (Verdicts, Verdicts) {
        root["$schema"] = json!(DRAFT7);
        verdicts(
            &root,
            &[(
                "https://example.com/schemas/other.json",
                json!({"$schema": DRAFT7, "type": "null"}),
            )],
            ROOT_URI,
            &[json!("a"), json!(1)],
        )
    }

    #[test]
    fn reference_back_to_a_resource_in_a_wrong_kind_value_keeps_its_verdicts_in_the_bundle() {
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = draft7_verdicts_beside_other(json!({
            "$ref": "#/x/allOf/a/x-u/p",
            "x": {"allOf": {"a": {
                "$id": "n1.json",
                "x-u": {"p": {"$ref": "#/definitions/s"}},
                "definitions": {"s": {"type": "string"}}
            }}},
            "definitions": {"e": {"$ref": "other.json"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_naming_the_resource_it_is_in_in_a_wrong_kind_value_is_rewritten() {
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = draft7_verdicts_beside_other(json!({
            "$ref": "#/x/allOf/a/x-u/p",
            "x": {"allOf": {"a": {
                "$id": "n1.json",
                "type": "string",
                "x-u": {"p": {"$ref": "root.json#/x/allOf/a"}}
            }}},
            "definitions": {"e": {"$ref": "other.json"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn keywords_beside_a_root_ref_stay_when_only_they_enter_what_it_names() {
        // By anchor, by id, in a data value, and through a second unknown keyword: the pointer in
        // `properties` leads to what declares each.
        let roots: [Value; 4] = [
            json!({
                "$ref": "#foo",
                "definitions": {
                    "e": {"$ref": "other.json"},
                    "b": {"x-u": {"T": {"$id": "#foo", "type": "string"}}}
                },
                "properties": {"b": {"$ref": "#/definitions/b/x-u/T"}}
            }),
            json!({
                "$ref": "n.json",
                "definitions": {
                    "e": {"$ref": "other.json"},
                    "b": {"x-u": {"T": {"$id": "n.json", "type": "string"}, "U": {}}}
                },
                "properties": {"b": {"$ref": "#/definitions/b/x-u/U"}}
            }),
            json!({
                "$ref": "#foo",
                "definitions": {
                    "e": {"$ref": "other.json"},
                    "b": {"default": {"$id": "#foo", "type": "string"}}
                },
                "properties": {"b": {"$ref": "#/definitions/b/default"}}
            }),
            json!({
                "$ref": "#foo",
                "definitions": {
                    "e": {"$ref": "other.json"},
                    "b": {"x-u": {"T": {"$id": "#foo", "type": "string"}}},
                    "c": {"x-v": {"$ref": "#/definitions/b/x-u/T"}}
                },
                "properties": {"b": {"$ref": "#/definitions/c/x-v"}}
            }),
        ];
        let expected: [(Verdicts, Verdicts); 4] =
            std::array::from_fn(|_| (Ok(vec![true, false]), Ok(vec![true, false])));
        let actual: [(Verdicts, Verdicts); 4] = roots.map(draft7_verdicts_beside_other);
        assert_eq!(expected, actual);
    }

    /// The bundle [`renamed_draft_bundle`] gives for a draft 4–7 `schema`, which moves the
    /// root's `$ref` into `allOf`.
    fn expected_ref_into_all_of_bundle(schema: &str, id_keyword: &str) -> Value {
        json!({
            "$schema": schema,
            "allOf": [{"$ref": "../%C3%A9"}],
            "definitions": {
                "../%C3%A9": {
                    "$schema": schema,
                    id_keyword: "../%C3%A9",
                    "allOf": [{"$ref": "#/definitions/ö"}],
                    "definitions": {"ö": {"type": "string"}}
                }
            }
        })
    }

    #[test]
    fn draft4_bundle_writes_strict_ids_and_references() {
        let expected: Value = expected_ref_into_all_of_bundle(DRAFT4, "id");
        let actual: Value = renamed_draft_bundle(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_bundle_writes_strict_ids_and_references() {
        let expected: Value = expected_ref_into_all_of_bundle(DRAFT6, "$id");
        let actual: Value = renamed_draft_bundle(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_bundle_writes_strict_ids_and_references() {
        let expected: Value = expected_ref_into_all_of_bundle(DRAFT7, "$id");
        let actual: Value = renamed_draft_bundle(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_bundle_writes_strict_ids_and_references() {
        let expected: Value = json!({
            "$schema": DRAFT2019,
            "$ref": "../%C3%A9",
            "$defs": {
                "../%C3%A9": {
                    "$schema": DRAFT2019,
                    "$id": "../%C3%A9",
                    "allOf": [{"$ref": "#/definitions/ö"}],
                    "definitions": {"ö": {"type": "string"}}
                }
            }
        });
        let actual: Value = renamed_draft_bundle(DRAFT2019, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_document_in_a_newer_root_gets_strict_id_and_legacy_id() {
        let root: Value = json!({"$ref": "%C3%B6ld.json"});
        let expected: Value = json!({
            "$ref": "%C3%B6ld.json",
            "$defs": {
                "%C3%B6ld.json": {
                    "$schema": DRAFT4,
                    "$id": "%C3%B6ld.json",
                    "id": "%C3%B6ld.json"
                }
            }
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/öld.json",
                json!({"$schema": DRAFT4}),
            )],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_document_in_a_newer_root_keeps_its_subschema_ids_as_written() {
        let root: Value = json!({"$ref": "%C3%B6ld.json#b"});
        let expected: Value = json!({
            "$ref": "%C3%B6ld.json#b",
            "$defs": {
                "%C3%B6ld.json": {
                    "$schema": DRAFT4,
                    "$id": "%C3%B6ld.json",
                    "id": "%C3%B6ld.json",
                    "definitions": {"A": {"$id": "#a", "id": "#b", "type": "string"}}
                }
            }
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/öld.json",
                json!({
                    "$schema": DRAFT4,
                    "definitions": {"A": {"$id": "#a", "id": "#b", "type": "string"}}
                }),
            )],
        );
        assert_eq!(expected, actual);
    }

    /// The reference at `/properties/x/properties/y` of the bundle of a draft-4 root whose
    /// subschema `x` carries `id_keyword: "sub/"` and references `reference`, the document
    /// `https://example.com/schemas/e.json`, which its root `id` renames to
    /// `https://example.com/%C3%A9`.
    fn draft4_rewritten_reference_under(id_keyword: &str, reference: &str) -> Value {
        let root: Value = json!({
            "$schema": DRAFT4,
            "properties": {"x": {
                id_keyword: "sub/",
                "properties": {"y": {"$ref": reference}}
            }}
        });
        let bundled: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/e.json",
                json!({"$schema": DRAFT4, "id": "https://example.com/%C3%A9", "type": "string"}),
            )],
        );
        bundled["properties"]["x"]["properties"]["y"]["$ref"].clone()
    }

    #[test]
    fn draft4_stray_dollar_id_moves_no_rewrite_base() {
        let expected: Value = json!("../%C3%A9");
        let actual: Value = draft4_rewritten_reference_under("$id", "e.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_moves_the_rewrite_base() {
        let expected: Value = json!("../../%C3%A9");
        let actual: Value = draft4_rewritten_reference_under("id", "../e.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_key_of_a_non_ascii_document_is_reachable_by_its_pointer_fragment() {
        let mut bundled: Value = string_document_bundle("ü.json");
        let mut reference: String = "#".to_string();
        push_uri_fragment(["$defs", "%C3%BC.json"].into_iter(), &mut reference);
        bundled["$ref"] = Value::String(reference);
        let schema: Schema = Schema::try_from(&bundled).expect("parse bundle");
        let registry: Registry<'_> = Registry::builder()
            .base_uri(ROOT_URI)
            .retriever(OfflineRetriever)
            .build(&schema)
            .expect("build bundle registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile bundle");
        let expected: Vec<bool> = vec![true, false];
        let actual: Vec<bool> = vec![compiled.is_valid(&json!("a")), compiled.is_valid(&json!(1))];
        assert_eq!(expected, actual);
    }

    // --- Strict bundles validate the same ---

    #[test]
    fn non_ascii_bundle_validates_like_the_documents_it_holds() {
        let root: Value = json!({
            "type": "object",
            "properties": {
                "raw": {"$ref": "ü.json"},
                "encoded": {"$ref": "%C3%A4.json"},
                "lower": {"$ref": "%c3%b6.json"},
                "renamed": {"$ref": "e.json#/$defs/ö"},
                "host": {"$ref": "h.json"},
                "query": {"$ref": "q.json?v=é"},
                "nested": {"$id": "nested/ö/x.json", "$ref": "../../tÿpes/a.json"},
                "nested_renamed": {"$id": "nested/ö/y.json", "$ref": "../../e.json#/$defs/ö"}
            }
        });
        let documents: [(&str, Value); 8] = [
            (
                "https://example.com/schemas/ü.json",
                json!({"type": "string"}),
            ),
            (
                "https://example.com/schemas/ä.json",
                json!({"type": "integer"}),
            ),
            (
                "https://example.com/schemas/ö.json",
                json!({"type": "boolean"}),
            ),
            (
                "https://example.com/schemas/e.json",
                json!({"$id": "https://example.com/é", "$defs": {"ö": {"maxLength": 1}}}),
            ),
            (
                "https://example.com/schemas/h.json",
                json!({"$id": "https://exämple.com/h", "type": "null"}),
            ),
            (
                "https://example.com/schemas/q.json?v=é",
                json!({"minimum": 5}),
            ),
            (
                "https://example.com/schemas/tÿpes/a.json",
                json!({"items": {"$ref": "b-ü.json"}}),
            ),
            (
                "https://example.com/schemas/tÿpes/b-ü.json",
                json!({"type": "integer"}),
            ),
        ];
        let instances: [Value; 17] = [
            json!({"raw": "a", "encoded": 1, "lower": true, "renamed": "x", "host": null,
                   "query": 6, "nested": [1], "nested_renamed": "y"}),
            json!({"nested_renamed": "yz"}),
            json!({"nested_renamed": ""}),
            json!({"raw": 1}),
            json!({"encoded": "a"}),
            json!({"lower": 1}),
            json!({"renamed": "xy"}),
            json!({"host": 1}),
            json!({"query": 4}),
            json!({"nested": ["a"]}),
            json!({"raw": "b"}),
            json!({"encoded": 2}),
            json!({"lower": false}),
            json!({"renamed": ""}),
            json!({"host": null}),
            json!({"query": 5}),
            json!({"nested": []}),
        ];
        let (expected, actual): (Verdicts, Verdicts) =
            verdicts(&root, &documents, ROOT_URI, &instances);
        assert_eq!(expected, actual);
    }

    /// The verdicts [`verdicts`] gives for [`renamed_draft_bundle`]'s documents.
    fn renamed_draft_verdicts(schema: &str, id_keyword: &str) -> (Verdicts, Verdicts) {
        let root: Value = json!({"$schema": schema, "$ref": "e.json"});
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/e.json",
            json!({
                "$schema": schema,
                id_keyword: "https://example.com/%C3%A9",
                "allOf": [{"$ref": "#/definitions/ö"}],
                "definitions": {"ö": {"type": "string"}}
            }),
        )];
        verdicts(&root, &documents, ROOT_URI, &[json!("a"), json!(1)])
    }

    #[test]
    fn draft4_non_ascii_bundle_validates_like_the_documents_it_holds() {
        let (expected, actual): (Verdicts, Verdicts) = renamed_draft_verdicts(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_non_ascii_bundle_validates_like_the_documents_it_holds() {
        let (expected, actual): (Verdicts, Verdicts) = renamed_draft_verdicts(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_non_ascii_bundle_validates_like_the_documents_it_holds() {
        let (expected, actual): (Verdicts, Verdicts) = renamed_draft_verdicts(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_non_ascii_bundle_validates_like_the_documents_it_holds() {
        let (expected, actual): (Verdicts, Verdicts) = renamed_draft_verdicts(DRAFT2019, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_bundle_validates_the_same_when_read_from_another_location() {
        let root: Value = json!({"items": {"$ref": "tÿpes/%C3%BC.json"}});
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/tÿpes/ü.json",
            json!({"type": "integer"}),
        )];
        let instances: [Value; 2] = [json!([1]), json!(["x"])];
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &root,
            &documents,
            "file:///elsewhere/bündle.json",
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reference_of_an_ascii_reference_is_unchanged() {
        let expected: &str = "../a%20b.json?q=%25#/$defs/x";
        let actual: String = strict_reference(expected.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reference_percent_encodes_every_non_ascii_character_upper_case() {
        let expected: &str = "//ex%C3%A4mple.com/%C3%A9%25?%E6%97%A5#/%F0%9F%98%80";
        let actual: String = strict_reference("//exämple.com/é%25?日#/😀".to_string());
        assert_eq!(expected, actual);
    }

    // --- Root ids with a path and an anchor ---

    /// A string document of draft `schema` whose root `id_keyword` is `id`.
    fn string_document(schema: &str, id_keyword: &str, id: &str) -> Value {
        json!({"$schema": schema, id_keyword: id, "type": "string"})
    }

    /// The bundle of a root of draft `root_schema` (2020-12 when `None`) whose `items` reference
    /// `x.json#a`, where `x.json` is [`string_document`] with the root id `x.json#a`.
    fn anchored_root_id_bundle(root_schema: Option<&str>, schema: &str, id_keyword: &str) -> Value {
        let mut root: Value = json!({"items": {"$ref": "x.json#a"}});
        if let Some(root_schema) = root_schema {
            root["$schema"] = json!(root_schema);
        }
        bundle(
            &root,
            &[(
                "https://example.com/schemas/x.json",
                string_document(schema, id_keyword, "x.json#a"),
            )],
        )
    }

    #[test]
    fn draft4_root_id_anchor_is_kept_in_a_2020_root() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#a"},
            "$defs": {"x.json": {
                "$schema": DRAFT4,
                "$id": "x.json",
                "id": "x.json#a",
                "type": "string"
            }}
        });
        let actual: Value = anchored_root_id_bundle(None, DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_root_id_anchor_is_kept_in_a_2020_root() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#a"},
            "$defs": {"x.json": {"$schema": DRAFT6, "$id": "x.json#a", "type": "string"}}
        });
        let actual: Value = anchored_root_id_bundle(None, DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_is_kept_in_a_2020_root() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#a"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json#a", "type": "string"}}
        });
        let actual: Value = anchored_root_id_bundle(None, DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_root_id_anchor_is_kept_in_a_draft4_root() {
        let expected: Value = json!({
            "$schema": DRAFT4,
            "items": {"$ref": "x.json#a"},
            "definitions": {"x.json": {"$schema": DRAFT4, "id": "x.json#a", "type": "string"}}
        });
        let actual: Value = anchored_root_id_bundle(Some(DRAFT4), DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_is_kept_in_a_draft7_root() {
        let expected: Value = json!({
            "$schema": DRAFT7,
            "items": {"$ref": "x.json#a"},
            "definitions": {"x.json": {"$schema": DRAFT7, "$id": "x.json#a", "type": "string"}}
        });
        let actual: Value = anchored_root_id_bundle(Some(DRAFT7), DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_root_id_anchor_is_kept_in_both_ids_in_a_draft7_root() {
        let expected: Value = json!({
            "$schema": DRAFT7,
            "items": {"$ref": "x.json#a"},
            "definitions": {"x.json": {
                "$schema": DRAFT4,
                "$id": "x.json#a",
                "id": "x.json#a",
                "type": "string"
            }}
        });
        let actual: Value = anchored_root_id_bundle(Some(DRAFT7), DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_is_kept_in_both_ids_in_a_draft4_root() {
        let expected: Value = json!({
            "$schema": DRAFT4,
            "items": {"$ref": "x.json#a"},
            "definitions": {"x.json": {
                "$schema": DRAFT7,
                "$id": "x.json#a",
                "id": "x.json#a",
                "type": "string"
            }}
        });
        let actual: Value = anchored_root_id_bundle(Some(DRAFT4), DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2019_root_id_fragment_is_not_an_anchor_and_is_dropped() {
        let root: Value = json!({"items": {"$ref": "x.json"}});
        let expected: Value = json!({
            "items": {"$ref": "x.json"},
            "$defs": {"x.json": {"$schema": DRAFT2019, "$id": "x.json", "type": "string"}}
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/x.json",
                string_document(DRAFT2019, "$id", "x.json#a"),
            )],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_ignored_beside_a_ref_declares_no_anchor() {
        let root: Value = json!({"$schema": DRAFT7, "$ref": "x.json"});
        let expected: Value = json!({
            "$schema": DRAFT7,
            "allOf": [{"$ref": "x.json"}],
            "definitions": {"x.json": {
                "$schema": DRAFT7,
                "$id": "x.json",
                "allOf": [{"$ref": "#/definitions/n"}],
                "definitions": {"n": {"type": "number"}}
            }}
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/x.json",
                json!({
                    "$schema": DRAFT7,
                    "$id": "x.json#a",
                    "$ref": "#/definitions/n",
                    "definitions": {"n": {"type": "number"}}
                }),
            )],
        );
        assert_eq!(expected, actual);
    }

    /// The bundle of a 2020-12 root that references `e.json#a` (the retrieval URI) and
    /// `x.json#a` (the root id), where `e.json` is [`string_document`] with the root id
    /// `x.json#a`.
    fn anchored_renamed_root_id_bundle(schema: &str, id_keyword: &str) -> Value {
        bundle(
            &anchored_renamed_root_id_root(),
            &[(
                "https://example.com/schemas/e.json",
                string_document(schema, id_keyword, "x.json#a"),
            )],
        )
    }

    fn anchored_renamed_root_id_root() -> Value {
        json!({"properties": {
            "by_retrieval_uri": {"$ref": "e.json#a"},
            "then_by_id": {"$ref": "x.json#a"}
        }})
    }

    /// [`anchored_renamed_root_id_bundle`], with `embedded` under `x.json`.
    fn expected_anchored_renamed_root_id_bundle(embedded: &Value) -> Value {
        json!({
            "properties": {
                "by_retrieval_uri": {"$ref": "x.json#a"},
                "then_by_id": {"$ref": "x.json#a"}
            },
            "$defs": {"x.json": embedded}
        })
    }

    #[test]
    fn draft4_root_id_anchor_is_kept_through_the_retrieval_uri_and_the_id() {
        let expected: Value = expected_anchored_renamed_root_id_bundle(&json!({
            "$schema": DRAFT4,
            "$id": "x.json",
            "id": "x.json#a",
            "type": "string"
        }));
        let actual: Value = anchored_renamed_root_id_bundle(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_root_id_anchor_is_kept_through_the_retrieval_uri_and_the_id() {
        let expected: Value = expected_anchored_renamed_root_id_bundle(&json!({
            "$schema": DRAFT6,
            "$id": "x.json#a",
            "type": "string"
        }));
        let actual: Value = anchored_renamed_root_id_bundle(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_is_kept_through_the_retrieval_uri_and_the_id() {
        let expected: Value = expected_anchored_renamed_root_id_bundle(&json!({
            "$schema": DRAFT7,
            "$id": "x.json#a",
            "type": "string"
        }));
        let actual: Value = anchored_renamed_root_id_bundle(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_root_id_with_an_anchor_gets_a_strict_id_and_keeps_the_anchor() {
        let root: Value = json!({"items": {"$ref": "ü.json#a"}});
        let expected: Value = json!({
            "items": {"$ref": "ü.json#a"},
            "$defs": {"%C3%BC.json": {"$schema": DRAFT7, "$id": "%C3%BC.json#a", "type": "string"}}
        });
        let actual: Value = bundle(
            &root,
            &[(
                "https://example.com/schemas/ü.json",
                string_document(DRAFT7, "$id", "ü.json#a"),
            )],
        );
        assert_eq!(expected, actual);
    }

    /// The bundle of a 2020-12 root whose `items` reference `reference`, where `x.json` is
    /// [`string_document`] of draft `schema` with the root id `id`.
    fn non_ascii_anchor_bundle(reference: &str, schema: &str, id_keyword: &str, id: &str) -> Value {
        bundle(
            &json!({"items": {"$ref": reference}}),
            &[(
                "https://example.com/schemas/x.json",
                string_document(schema, id_keyword, id),
            )],
        )
    }

    #[test]
    fn draft7_non_ascii_root_id_anchor_is_percent_encoded() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#ä"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json#%C3%A4", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json#ä", DRAFT7, "$id", "x.json#ä");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_encoded_root_id_anchor_keeps_its_encoding() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#%C3%A4"},
            "$defs": {"x.json": {"$schema": DRAFT6, "$id": "x.json#%C3%A4", "type": "string"}}
        });
        let actual: Value =
            non_ascii_anchor_bundle("x.json#%C3%A4", DRAFT6, "$id", "x.json#%C3%A4");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_non_ascii_root_id_anchor_is_percent_encoded_in_its_own_id() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#ä"},
            "$defs": {"x.json": {
                "$schema": DRAFT4,
                "$id": "x.json",
                "id": "x.json#%C3%A4",
                "type": "string"
            }}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json#ä", DRAFT4, "id", "x.json#ä");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_with_a_percent_sign_is_written_encoded_once() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#a%25b"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json#a%25b", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json#a%25b", DRAFT7, "$id", "x.json#a%25b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_non_ascii_fragment_only_root_id_anchor_is_percent_encoded() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#ä"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json#%C3%A4", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json#ä", DRAFT7, "$id", "#ä");
        assert_eq!(expected, actual);
    }

    // --- Root ids with a path and an anchor validate the same ---

    /// [`verdicts`] for [`non_ascii_anchor_bundle`]'s documents.
    fn non_ascii_anchor_verdicts(
        reference: &str,
        schema: &str,
        id_keyword: &str,
        id: &str,
    ) -> (Verdicts, Verdicts) {
        verdicts(
            &json!({"items": {"$ref": reference}}),
            &[(
                "https://example.com/schemas/x.json",
                string_document(schema, id_keyword, id),
            )],
            ROOT_URI,
            &[json!(["s"]), json!([1])],
        )
    }

    #[test]
    fn draft4_non_ascii_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json#ä", DRAFT4, "id", "x.json#ä");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_non_ascii_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json#%C3%A4", DRAFT6, "$id", "x.json#ä");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_non_ascii_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json#ä", DRAFT7, "$id", "x.json#%C3%A4");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_percent_sign_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json#a%25b", DRAFT7, "$id", "x.json#a%25b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_ignored_beside_a_ref_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &json!({"items": {"$ref": "x.json"}}),
            &[(
                "https://example.com/schemas/x.json",
                json!({
                    "$schema": DRAFT7,
                    "$id": "x.json#a",
                    "$ref": "#/definitions/s",
                    "definitions": {"s": {"type": "string"}}
                }),
            )],
            ROOT_URI,
            &[json!(["s"]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    /// [`verdicts`] for a root of draft `root_schema` (2020-12 when `None`) whose `items`
    /// reference `x.json#a`, a string document of draft `schema` with the root id `x.json#a`.
    fn anchored_root_id_verdicts(
        root_schema: Option<&str>,
        schema: &str,
        id_keyword: &str,
        bundle_uri: &str,
    ) -> (Verdicts, Verdicts) {
        let mut root: Value = json!({"items": {"$ref": "x.json#a"}});
        if let Some(root_schema) = root_schema {
            root["$schema"] = json!(root_schema);
        }
        verdicts(
            &root,
            &[(
                "https://example.com/schemas/x.json",
                string_document(schema, id_keyword, "x.json#a"),
            )],
            bundle_uri,
            &[json!(["s"]), json!([1])],
        )
    }

    #[test]
    fn draft4_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(None, DRAFT4, "id", ROOT_URI);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(None, DRAFT6, "$id", ROOT_URI);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(None, DRAFT7, "$id", ROOT_URI);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_root_id_anchor_bundle_in_a_draft4_root_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(Some(DRAFT4), DRAFT4, "id", ROOT_URI);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_bundle_in_a_draft4_root_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(Some(DRAFT4), DRAFT7, "$id", ROOT_URI);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_root_id_anchor_bundle_in_a_draft7_root_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(Some(DRAFT7), DRAFT4, "id", ROOT_URI);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_id_anchor_bundle_validates_the_same_when_read_from_another_location() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_root_id_verdicts(None, DRAFT7, "$id", "file:///elsewhere/bundle.json");
        assert_eq!(expected, actual);
    }

    /// [`verdicts`] for [`anchored_renamed_root_id_root`], with `e.json` a string document of
    /// draft `schema` with the root id `x.json#a`.
    fn anchored_renamed_root_id_verdicts(schema: &str, id_keyword: &str) -> (Verdicts, Verdicts) {
        verdicts(
            &anchored_renamed_root_id_root(),
            &[(
                "https://example.com/schemas/e.json",
                string_document(schema, id_keyword, "x.json#a"),
            )],
            ROOT_URI,
            &[
                json!({"by_retrieval_uri": "s", "then_by_id": "s"}),
                json!({"by_retrieval_uri": 1}),
                json!({"then_by_id": 1}),
            ],
        )
    }

    #[test]
    fn draft4_root_id_anchor_through_the_retrieval_uri_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_renamed_root_id_verdicts(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_root_id_anchor_through_the_retrieval_uri_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_renamed_root_id_verdicts(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_anchor_through_the_retrieval_uri_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            anchored_renamed_root_id_verdicts(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    /// Documents of drafts 4, 6 and 7 at `d4.json`, `d6.json` and `d7.json`, each naming its
    /// root `a` with a root id with a path and an anchor, and a 2020-12 one at `d2020.json`
    /// naming its root `a` with `$anchor`.
    fn mixed_anchored_documents() -> [(&'static str, Value); 4] {
        [
            (
                "https://example.com/schemas/d4.json",
                json!({"$schema": DRAFT4, "id": "d4.json#a", "type": "string"}),
            ),
            (
                "https://example.com/schemas/d6.json",
                json!({"$schema": DRAFT6, "$id": "d6.json#a", "type": "integer"}),
            ),
            (
                "https://example.com/schemas/d7.json",
                json!({"$schema": DRAFT7, "$id": "d7.json#a", "type": "boolean"}),
            ),
            (
                "https://example.com/schemas/d2020.json",
                json!({"$schema": DRAFT2020, "$anchor": "a", "type": "null"}),
            ),
        ]
    }

    /// [`verdicts`] for a root of draft `root_schema` (2020-12 when `None`) referencing each of
    /// [`mixed_anchored_documents`] by its anchor `a`.
    fn mixed_anchored_verdicts(root_schema: Option<&str>) -> (Verdicts, Verdicts) {
        let mut root: Value = json!({"properties": {
            "d4": {"$ref": "d4.json#a"},
            "d6": {"$ref": "d6.json#a"},
            "d7": {"$ref": "d7.json#a"},
            "d2020": {"$ref": "d2020.json#a"}
        }});
        if let Some(root_schema) = root_schema {
            root["$schema"] = json!(root_schema);
        }
        verdicts(
            &root,
            &mixed_anchored_documents(),
            ROOT_URI,
            &[
                json!({"d4": "s", "d6": 1, "d7": true, "d2020": null}),
                json!({"d4": 1}),
                json!({"d6": "s"}),
                json!({"d7": 1}),
                json!({"d2020": 1}),
            ],
        )
    }

    #[test]
    fn mixed_dialect_root_id_anchor_bundle_in_a_2020_root_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) = mixed_anchored_verdicts(None);
        assert_eq!(expected, actual);
    }

    #[test]
    fn mixed_dialect_root_id_anchor_bundle_in_a_draft7_root_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) = mixed_anchored_verdicts(Some(DRAFT7));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mixed_dialect_root_id_anchor_bundle_in_a_draft4_root_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) = mixed_anchored_verdicts(Some(DRAFT4));
        assert_eq!(expected, actual);
    }

    #[test]
    fn mixed_dialect_root_id_anchor_bundle_in_a_2020_root() {
        let root: Value = json!({"properties": {
            "d4": {"$ref": "d4.json#a"},
            "d6": {"$ref": "d6.json#a"},
            "d7": {"$ref": "d7.json#a"},
            "d2020": {"$ref": "d2020.json#a"}
        }});
        let expected: Value = json!({
            "properties": {
                "d4": {"$ref": "d4.json#a"},
                "d6": {"$ref": "d6.json#a"},
                "d7": {"$ref": "d7.json#a"},
                "d2020": {"$ref": "d2020.json#a"}
            },
            "$defs": {
                "d4.json": {"$schema": DRAFT4, "$id": "d4.json", "id": "d4.json#a", "type": "string"},
                "d6.json": {"$schema": DRAFT6, "$id": "d6.json#a", "type": "integer"},
                "d7.json": {"$schema": DRAFT7, "$id": "d7.json#a", "type": "boolean"},
                "d2020.json": {
                    "$schema": DRAFT2020,
                    "$id": "d2020.json",
                    "$anchor": "a",
                    "type": "null"
                }
            }
        });
        let actual: Value = bundle(&root, &mixed_anchored_documents());
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_root_id_anchor_in_two_documents_and_the_root_validates_like_the_documents() {
        let root: Value = json!({
            "$schema": DRAFT7,
            "properties": {
                "root": {"$ref": "#a"},
                "x": {"$ref": "x.json#a"},
                "y": {"$ref": "y.json#a"}
            },
            "definitions": {"r": {"$id": "#a", "type": "null"}}
        });
        let documents: [(&str, Value); 2] = [
            (
                "https://example.com/schemas/x.json",
                json!({"$schema": DRAFT7, "$id": "x.json#a", "type": "string"}),
            ),
            (
                "https://example.com/schemas/y.json",
                json!({"$schema": DRAFT4, "id": "y.json#a", "type": "integer"}),
            ),
        ];
        let instances: [Value; 4] = [
            json!({"root": null, "x": "s", "y": 1}),
            json!({"root": 1}),
            json!({"x": 1}),
            json!({"y": "s"}),
        ];
        let (expected, actual): (Verdicts, Verdicts) =
            verdicts(&root, &documents, ROOT_URI, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_ascii_root_id_with_an_anchor_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &json!({"items": {"$ref": "ü.json#a"}}),
            &[(
                "https://example.com/schemas/ü.json",
                string_document(DRAFT7, "$id", "ü.json#a"),
            )],
            ROOT_URI,
            &[json!(["s"]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    // --- A root id fragment that does not percent-decode ---

    #[test]
    fn draft4_undecodable_root_id_fragment_declares_no_anchor_and_is_dropped() {
        let expected: Value = json!({
            "items": {"$ref": "x.json"},
            "$defs": {"x.json": {"$schema": DRAFT4, "$id": "x.json", "id": "x.json", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json", DRAFT4, "id", "x.json#%FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_undecodable_root_id_fragment_declares_no_anchor_and_is_dropped() {
        let expected: Value = json!({
            "items": {"$ref": "x.json"},
            "$defs": {"x.json": {"$schema": DRAFT6, "$id": "x.json", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json", DRAFT6, "$id", "x.json#%FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_undecodable_root_id_fragment_declares_no_anchor_and_is_dropped() {
        let expected: Value = json!({
            "items": {"$ref": "x.json"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json", DRAFT7, "$id", "x.json#%FF");
        assert_eq!(expected, actual);
    }

    // --- A root id fragment that is not URI syntax: no registry, so no bundle ---

    /// The verdicts and bundle of a 2020-12 root whose `items` reference `x.json`, where
    /// `x.json` is [`string_document`] of draft `schema` with the root id `id`.
    fn root_id_bundle_result(
        schema: &str,
        id_keyword: &str,
        id: &str,
    ) -> Result<(Vec<bool>, Value), RoundTripError> {
        original_verdicts_and_bundle(
            &json!({"items": {"$ref": "x.json"}}),
            &[(
                "https://example.com/schemas/x.json",
                string_document(schema, id_keyword, id),
            )],
            &[json!(["s"])],
        )
    }

    /// The build error for the document root id `value`.
    fn invalid_root_id(value: &str, reason: &str) -> Result<(Vec<bool>, Value), RoundTripError> {
        Err(RoundTripError::Build(vec![RegistryError::InvalidUri {
            value: value.to_string(),
            reason: reason.to_string(),
        }]))
    }

    #[test]
    fn draft4_root_id_fragment_with_a_space_is_not_bundled() {
        let expected = invalid_root_id("x.json#a b", "unexpected character at index 8");
        let actual = root_id_bundle_result(DRAFT4, "id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_root_id_fragment_with_a_bad_escape_is_not_bundled() {
        let expected = invalid_root_id("#a%zz", "invalid percent-encoded octet at index 2");
        let actual = root_id_bundle_result(DRAFT7, "$id", "#a%zz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft2020_root_id_fragment_with_a_space_is_not_bundled() {
        let expected = invalid_root_id("x.json#a b", "unexpected character at index 8");
        let actual = root_id_bundle_result(DRAFT2020, "$id", "x.json#a b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_undecodable_fragment_only_root_id_declares_no_anchor_and_is_dropped() {
        let expected: Value = json!({
            "items": {"$ref": "x.json"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json", DRAFT7, "$id", "#%FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_root_id_fragment_naming_an_undecodable_one_is_kept() {
        let expected: Value = json!({
            "items": {"$ref": "x.json#%25FF"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json#%25FF", "type": "string"}}
        });
        let actual: Value = non_ascii_anchor_bundle("x.json#%25FF", DRAFT7, "$id", "x.json#%25FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_undecodable_root_id_fragment_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json", DRAFT4, "id", "x.json#%FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_undecodable_root_id_fragment_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json", DRAFT6, "$id", "x.json#%FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_undecodable_root_id_fragment_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json", DRAFT7, "$id", "x.json#%FF");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_encoded_root_id_fragment_bundle_validates_like_the_documents() {
        let (expected, actual): (Verdicts, Verdicts) =
            non_ascii_anchor_verdicts("x.json#%25FF", DRAFT7, "$id", "x.json#%25FF");
        assert_eq!(expected, actual);
    }

    /// [`verdicts`] for a 2020-12 root whose `items` reference `x.json`, a document of draft
    /// `schema` whose `allOf` references `#%25FF`, beside a string subschema with the id
    /// `#%FF` and a number subschema with the id `#%25FF`: the reference reaches the number.
    fn undecodable_and_encoded_id_verdicts(schema: &str, id_keyword: &str) -> (Verdicts, Verdicts) {
        verdicts(
            &json!({"items": {"$ref": "x.json"}}),
            &[(
                "https://example.com/schemas/x.json",
                json!({
                    "$schema": schema,
                    id_keyword: "x.json",
                    "allOf": [{"$ref": "#%25FF"}],
                    "definitions": {
                        "raw": {id_keyword: "#%FF", "type": "string"},
                        "encoded": {id_keyword: "#%25FF", "type": "number"}
                    }
                }),
            )],
            ROOT_URI,
            &[json!([1]), json!(["s"])],
        )
    }

    #[test]
    fn draft4_undecodable_and_encoded_ids_bundle_validates_like_the_documents() {
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = undecodable_and_encoded_id_verdicts(DRAFT4, "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_undecodable_and_encoded_ids_bundle_validates_like_the_documents() {
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = undecodable_and_encoded_id_verdicts(DRAFT6, "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_undecodable_and_encoded_ids_bundle_validates_like_the_documents() {
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = undecodable_and_encoded_id_verdicts(DRAFT7, "$id");
        assert_eq!(expected, actual);
    }

    // --- A fragment-only root id ---

    /// A 2020-12 root whose `$ref` names the anchor `a` that the document at `x.json` declares
    /// with the fragment-only root id `#a` of `schema` (its `id_keyword`).
    fn fragment_only_root_id_documents(schema: &str, id_keyword: &str) -> (Value, Value) {
        (
            json!({"items": {"$ref": "x.json#a"}}),
            string_document(schema, id_keyword, "#a"),
        )
    }

    #[test]
    fn draft7_fragment_only_root_id_anchor_is_kept() {
        let (root, document): (Value, Value) = fragment_only_root_id_documents(DRAFT7, "$id");
        let expected: Value = json!({
            "items": {"$ref": "x.json#a"},
            "$defs": {"x.json": {"$schema": DRAFT7, "$id": "x.json#a", "type": "string"}}
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/x.json", document)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_fragment_only_root_id_anchor_is_kept() {
        let (root, document): (Value, Value) = fragment_only_root_id_documents(DRAFT4, "id");
        let expected: Value = json!({
            "items": {"$ref": "x.json#a"},
            "$defs": {"x.json": {
                "$schema": DRAFT4,
                "$id": "x.json",
                "id": "x.json#a",
                "type": "string"
            }}
        });
        let actual: Value = bundle(&root, &[("https://example.com/schemas/x.json", document)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_fragment_only_root_id_bundle_validates_like_the_documents() {
        let (root, document): (Value, Value) = fragment_only_root_id_documents(DRAFT7, "$id");
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &root,
            &[("https://example.com/schemas/x.json", document)],
            ROOT_URI,
            &[json!(["s"]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_fragment_only_root_id_bundle_validates_like_the_documents() {
        let (root, document): (Value, Value) = fragment_only_root_id_documents(DRAFT4, "id");
        let (expected, actual): (Verdicts, Verdicts) = verdicts(
            &root,
            &[("https://example.com/schemas/x.json", document)],
            ROOT_URI,
            &[json!(["s"]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    // --- Relative URIs ---

    #[test]
    fn relative_uri_in_the_same_directory_is_the_file_name() {
        let expected: &str = "b.json";
        let actual: String = relative_uri(&uri("file:///s/a.json"), &uri("file:///s/b.json"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_uri_climbs_to_a_parent_directory() {
        let expected: &str = "../c/d.json";
        let actual: String = relative_uri(&uri("file:///s/a/b.json"), &uri("file:///s/c/d.json"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_uri_keeps_the_query() {
        let expected: &str = "d?v=2";
        let actual: String = relative_uri(&uri("https://h/c/a?v=1"), &uri("https://h/c/d?v=2"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_uri_to_another_authority_is_absolute() {
        let expected: &str = "https://other.org/x";
        let actual: String =
            relative_uri(&uri("https://example.com/a"), &uri("https://other.org/x"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_uri_without_a_hierarchical_path_is_absolute() {
        let expected: &str = "urn:example:b";
        let actual: String = relative_uri(&uri("urn:example:a"), &uri("urn:example:b"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_uri_with_a_colon_in_its_first_segment_starts_with_a_dot() {
        let expected: &str = "./a:b.json";
        let actual: String = relative_uri(&uri("file:///s/x.json"), &uri("file:///s/a:b.json"));
        assert_eq!(expected, actual);
    }

    // --- References under unknown keywords ---

    /// A bundle of a root and `other.json` (without the embedded `other.json`), and the verdicts
    /// of the original documents and of the bundle.
    type Rewritten = (Value, (Verdicts, Verdicts));

    /// The [`Rewritten`] of `root`, with `other.json` a string schema whose root id renames it to
    /// `ids/other`: a reference to `other.json` reads `ids/other` in the bundle, data that only
    /// looks like one does not.
    fn rewritten(root: &Value, instances: &[Value]) -> Rewritten {
        const RENAMED: &str = "https://example.com/schemas/ids/other";
        let documents: [(&str, Value); 1] = [(
            "https://example.com/schemas/other.json",
            json!({"id": RENAMED, "$id": RENAMED, "$anchor": "s", "type": "string"}),
        )];
        let mut bundle: Value = bundle(root, &documents);
        if let Value::Object(root) = &mut bundle {
            for container in ["$defs", "definitions"] {
                if let Some(Value::Object(embedded)) = root.get_mut(container) {
                    embedded.remove("ids/other");
                    if embedded.is_empty() {
                        root.remove(container);
                    }
                }
            }
        }
        (bundle, verdicts(root, &documents, ROOT_URI, instances))
    }

    /// `bundle` with `verdicts` from both the original documents and the bundle.
    fn same_verdicts(bundle: Value, verdicts: &[bool]) -> Rewritten {
        (bundle, (Ok(verdicts.to_vec()), Ok(verdicts.to_vec())))
    }

    #[test]
    fn data_under_an_unknown_keyword_spelled_like_a_renamed_reference_is_kept() {
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {"a": {"$ref": "ids/other"}},
                "x-example": {"$ref": "other.json"},
                "x-list": [{"properties": {"b": {"$ref": "other.json"}}}]
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "properties": {"a": {"$ref": "other.json"}},
                "x-example": {"$ref": "other.json"},
                "x-list": [{"properties": {"b": {"$ref": "other.json"}}}]
            }),
            &[json!({"a": "s"}), json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_under_an_entered_unknown_keyword_are_rewritten_and_data_beside_it_is_kept() {
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {
                    "a": {"$ref": "#/x-defs/A"},
                    "again": {"$ref": "#/x-defs/A"},
                    "direct": {"$ref": "ids/other"}
                },
                "x-defs": {
                    "A": {"$ref": "ids/other", "x-nested": {"deep": [{"not": {"$ref": "ids/other"}}]}},
                    "unreferenced": {"$ref": "ids/other"}
                },
                "x-data": {"A": {"$ref": "other.json"}}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "properties": {
                    "a": {"$ref": "#/x-defs/A"},
                    "again": {"$ref": "#/x-defs/A"},
                    "direct": {"$ref": "other.json"}
                },
                "x-defs": {
                    "A": {"$ref": "other.json", "x-nested": {"deep": [{"not": {"$ref": "other.json"}}]}},
                    "unreferenced": {"$ref": "other.json"}
                },
                "x-data": {"A": {"$ref": "other.json"}}
            }),
            &[json!({"a": "s"}), json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_keyword_is_told_from_a_property_of_the_same_name() {
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {
                    "x-defs": {"$ref": "#/properties/x-defs/x-defs/A", "x-defs": {"A": {"$ref": "ids/other"}}},
                    "b": {"$ref": "ids/other", "x-defs": {"A": {"$ref": "other.json"}}}
                },
                "x-defs": {"A": {"$ref": "other.json"}}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "properties": {
                    "x-defs": {"$ref": "#/properties/x-defs/x-defs/A", "x-defs": {"A": {"$ref": "other.json"}}},
                    "b": {"$ref": "other.json", "x-defs": {"A": {"$ref": "other.json"}}}
                },
                "x-defs": {"A": {"$ref": "other.json"}}
            }),
            &[json!({"x-defs": "s"}), json!({"x-defs": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_unknown_keyword_is_entered_with_the_outer_one() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$ref": "#/x-outer/x-inner/A",
                "x-outer": {"x-inner": {"A": {"$ref": "ids/other"}}, "B": {"$ref": "ids/other"}},
                "x-inner": {"A": {"$ref": "other.json"}}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$ref": "#/x-outer/x-inner/A",
                "x-outer": {"x-inner": {"A": {"$ref": "other.json"}}, "B": {"$ref": "other.json"}},
                "x-inner": {"A": {"$ref": "other.json"}}
            }),
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_of_a_resource_embedded_under_an_unknown_keyword_are_rewritten() {
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {"a": {"$ref": "embedded.json"}, "b": {"$ref": "#/x-defs/E"}},
                "x-defs": {"E": {
                    "$id": "embedded.json",
                    "allOf": [{"$ref": "ids/other"}],
                    "x-own": {"$ref": "ids/other"}
                }},
                "x-data": {"$id": "data.json", "allOf": [{"$ref": "other.json"}]}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "properties": {"a": {"$ref": "embedded.json"}, "b": {"$ref": "#/x-defs/E"}},
                "x-defs": {"E": {
                    "$id": "embedded.json",
                    "allOf": [{"$ref": "other.json"}],
                    "x-own": {"$ref": "other.json"}
                }},
                "x-data": {"$id": "data.json", "allOf": [{"$ref": "other.json"}]}
            }),
            &[json!({"a": "s"}), json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_keyword_entered_by_an_escaped_and_percent_encoded_pointer_is_rewritten() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$ref": "#/x%20a~1b~0c/%C3%BC",
                "x a/b~c": {"ü": {"$ref": "ids/other"}},
                "x a": {"b~c": {"$ref": "other.json"}},
                "x%20a~1b~0c": {"ü": {"$ref": "other.json"}}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$ref": "#/x%20a~1b~0c/%C3%BC",
                "x a/b~c": {"ü": {"$ref": "other.json"}},
                "x a": {"b~c": {"$ref": "other.json"}},
                "x%20a~1b~0c": {"ü": {"$ref": "other.json"}}
            }),
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_keyword_entered_through_an_array_index_with_a_leading_zero_is_rewritten() {
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {"a": {"$ref": "#/allOf/01/x-defs/A"}},
                "allOf": [
                    {"x-defs": {"A": {"$ref": "other.json"}}},
                    {"x-defs": {"A": {"$ref": "ids/other"}}}
                ]
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "properties": {"a": {"$ref": "#/allOf/01/x-defs/A"}},
                "allOf": [
                    {"x-defs": {"A": {"$ref": "other.json"}}},
                    {"x-defs": {"A": {"$ref": "other.json"}}}
                ]
            }),
            &[json!({"a": "s"}), json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dynamic_reference_under_an_unknown_keyword_is_rewritten_only_where_entered() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$ref": "#/x-defs/A",
                "x-defs": {"A": {"$dynamicRef": "ids/other#s"}},
                "x-data": {"$dynamicRef": "other.json#s"}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$ref": "#/x-defs/A",
                "x-defs": {"A": {"$dynamicRef": "other.json#s"}},
                "x-data": {"$dynamicRef": "other.json#s"}
            }),
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn recursive_reference_under_an_unknown_keyword_is_kept_where_not_entered() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "properties": {
                    "a": {"$ref": "#/x-defs/A"},
                    "b": {"$ref": "ids/other"}
                },
                "x-defs": {"A": {"items": {"$recursiveRef": "#"}, "$ref": "ids/other"}},
                "x-data": {"$recursiveRef": "#", "$ref": "other.json"}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "properties": {
                    "a": {"$ref": "#/x-defs/A"},
                    "b": {"$ref": "other.json"}
                },
                "x-defs": {"A": {"items": {"$recursiveRef": "#"}, "$ref": "other.json"}},
                "x-data": {"$recursiveRef": "#", "$ref": "other.json"}
            }),
            &[json!({"a": "s"}), json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn data_keywords_are_kept_under_an_entered_unknown_keyword_too() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$ref": "#/x-defs/A",
                "x-defs": {"A": {
                    "properties": {"a": {"$ref": "ids/other"}},
                    "default": {"$ref": "other.json"},
                    "examples": [{"$ref": "other.json"}],
                    "not": {"enum": [{"$ref": "other.json"}]}
                }},
                "not": {"const": {"$ref": "other.json"}},
                "default": {"$ref": "other.json"},
                "examples": [{"$ref": "other.json"}]
            }),
            &[true, false, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$ref": "#/x-defs/A",
                "x-defs": {"A": {
                    "properties": {"a": {"$ref": "other.json"}},
                    "default": {"$ref": "other.json"},
                    "examples": [{"$ref": "other.json"}],
                    "not": {"enum": [{"$ref": "other.json"}]}
                }},
                "not": {"const": {"$ref": "other.json"}},
                "default": {"$ref": "other.json"},
                "examples": [{"$ref": "other.json"}]
            }),
            &[
                json!({"a": "s"}),
                json!({"a": 1}),
                json!({"$ref": "other.json"}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_7_defs_are_schemas_the_model_holds_and_an_unknown_keyword_below_a_raw_schema() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {"a": {"$ref": "#/$defs/items"}},
                "$defs": {
                    "items": {"$ref": "ids/other"},
                    "type": {"allOf": [{"$ref": "ids/other"}], "x-data": {"$ref": "other.json"}}
                },
                "not": {"required": ["never"], "$defs": {"A": {"$ref": "other.json"}}}
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {"a": {"$ref": "#/$defs/items"}},
                "$defs": {
                    "items": {"$ref": "other.json"},
                    "type": {"allOf": [{"$ref": "other.json"}], "x-data": {"$ref": "other.json"}}
                },
                "not": {"required": ["never"], "$defs": {"A": {"$ref": "other.json"}}}
            }),
            &[json!({"a": "s"}), json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_4_const_and_examples_are_unknown_keywords_rewritten_only_where_entered() {
        let expected: Rewritten = same_verdicts(
            json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "properties": {"a": {"$ref": "#/const/A"}, "b": {"$ref": "#/examples/1"}},
                "const": {"A": {"$ref": "ids/other"}},
                "examples": [{"$ref": "other.json"}, {"$ref": "ids/other"}],
                "definitions": {"D": {"const": {"A": {"$ref": "other.json"}}}}
            }),
            &[true, false, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "properties": {"a": {"$ref": "#/const/A"}, "b": {"$ref": "#/examples/1"}},
                "const": {"A": {"$ref": "other.json"}},
                "examples": [{"$ref": "other.json"}, {"$ref": "other.json"}],
                "definitions": {"D": {"const": {"A": {"$ref": "other.json"}}}}
            }),
            &[
                json!({"a": "s", "b": "s"}),
                json!({"a": 1}),
                json!({"b": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_a_reference_names_under_a_data_keyword_name_is_rewritten() {
        // `type` and `title` make the map read as a schema, whose keywords they then are.
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {"a": {"$ref": "#/x-defs/type"}, "b": {"$ref": "#/x-defs/B"}},
                "x-defs": {
                    "type": {"allOf": [{"$ref": "ids/other"}], "x-data": {"$ref": "other.json"}},
                    "title": {"$ref": "other.json"},
                    "B": {"$ref": "ids/other"}
                }
            }),
            &[true, false, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "properties": {"a": {"$ref": "#/x-defs/type"}, "b": {"$ref": "#/x-defs/B"}},
                "x-defs": {
                    "type": {"allOf": [{"$ref": "other.json"}], "x-data": {"$ref": "other.json"}},
                    "title": {"$ref": "other.json"},
                    "B": {"$ref": "other.json"}
                }
            }),
            &[
                json!({"a": "s", "b": "s"}),
                json!({"a": 1}),
                json!({"b": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// `{"$schema": schema, ...}` with a `$ref` to each of `names` in the map `x-defs`, whose
    /// entries under those names, and `beside`, are a `$ref` to `reference`.
    fn map_named_like_data(schema: &str, names: &[&str], reference: &str, beside: &str) -> Value {
        let entries: Map<String, Value> = names
            .iter()
            .map(|name| (name.to_string(), json!({"$ref": reference})))
            .chain([("title".to_string(), json!({"$ref": beside}))])
            .collect();
        let properties: Map<String, Value> = names
            .iter()
            .map(|name| {
                (
                    name.to_string(),
                    json!({"$ref": format!("#/x-defs/{name}")}),
                )
            })
            .collect();
        json!({"$schema": schema, "properties": properties, "x-defs": entries})
    }

    #[test]
    fn schemas_a_reference_names_in_a_map_under_the_names_of_data_keywords_are_rewritten() {
        // `title`, which no `$ref` names, makes the map read as a schema and is no reference.
        const NAMES: [&str; 4] = ["default", "const", "enum", "examples"];
        let drafts: [(&str, &[&str]); 6] = [
            // `const` and `examples` are unknown keywords before draft 6.
            (
                "http://json-schema.org/draft-03/schema#",
                &["default", "enum"],
            ),
            (
                "http://json-schema.org/draft-04/schema#",
                &["default", "enum"],
            ),
            ("http://json-schema.org/draft-06/schema#", &NAMES),
            ("http://json-schema.org/draft-07/schema#", &NAMES),
            ("https://json-schema.org/draft/2019-09/schema", &NAMES),
            ("https://json-schema.org/draft/2020-12/schema", &NAMES),
        ];
        let expected: Vec<Rewritten> = drafts
            .iter()
            .map(|(schema, names)| {
                same_verdicts(
                    map_named_like_data(schema, names, "ids/other", "other.json"),
                    &[true, false, false],
                )
            })
            .collect();
        let actual: Vec<Rewritten> = drafts
            .iter()
            .map(|(schema, names)| {
                rewritten(
                    &map_named_like_data(schema, names, "other.json", "other.json"),
                    &[
                        json!({"default": "s", "enum": "s"}),
                        json!({"default": 1}),
                        json!({"enum": 1}),
                    ],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_a_reference_names_below_a_data_keyword_name_in_a_map_is_rewritten() {
        let root = |reference: &str| {
            json!({
                "properties": {"a": {"$ref": "#/x-responses/default/content/schema"}},
                "x-responses": {
                    "default": {
                        "content": {"schema": {"$ref": reference}},
                        "data": {"$ref": "other.json"}
                    },
                    "x-note": "text"
                }
            })
        };
        let expected: Rewritten = same_verdicts(root("ids/other"), &[true, false]);
        let actual: Rewritten =
            rewritten(&root("other.json"), &[json!({"a": "s"}), json!({"a": 1})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_a_reference_names_in_a_schema_the_registry_did_not_read_is_rewritten() {
        // The `$id` beside `items` opened no resource, so the base stays the root's.
        let root = |reference: &str| {
            json!({
                "properties": {"a": {"$ref": "#/x-defs/default/items"}},
                "x-defs": {"default": {
                    "$id": "https://example.com/unread/schema",
                    "items": {"$ref": reference},
                    "not": {"$ref": "other.json"}
                }}
            })
        };
        let expected: Rewritten = same_verdicts(root("ids/other"), &[true, false]);
        let actual: Rewritten =
            rewritten(&root("other.json"), &[json!({"a": "s"}), json!({"a": 1})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_default_a_reference_passes_through_is_kept() {
        let root = |reference: &str| {
            json!({
                "default": {
                    "$id": "c.json",
                    "not": {"$ref": "other.json"},
                    "default": {"type": "string"}
                },
                "properties": {
                    "a": {"$ref": "#/default/default"},
                    "b": {"$ref": reference}
                }
            })
        };
        let expected: Rewritten = same_verdicts(root("ids/other"), &[true, false, true, false]);
        let actual: Rewritten = rewritten(
            &root("other.json"),
            &[
                json!({"a": "s"}),
                json!({"a": 1}),
                json!({"b": "s"}),
                json!({"b": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_to_and_below_a_schema_with_an_id_named_like_data_keep_one_base() {
        // `../other.json` is `other.json` only from the entry's `$id`.
        let root = |name: &str, reference: &str| {
            json!({
                "properties": {
                    "a": {"$ref": format!("#/x-defs/{name}")},
                    "b": {"$ref": format!("#/x-defs/{name}/items")}
                },
                "x-defs": {name: {"$id": "sub/", "items": {"$ref": reference}}}
            })
        };
        let names: [&str; 5] = ["type", "title", "format", "$ref", "required"];
        let expected: Vec<Rewritten> = names
            .iter()
            .map(|name: &&str| {
                same_verdicts(root(name, "../ids/other"), &[true, false, true, false])
            })
            .collect();
        let actual: Vec<Rewritten> = names
            .iter()
            .map(|name: &&str| {
                rewritten(
                    &root(name, "../other.json"),
                    &[
                        json!({"a": ["s"]}),
                        json!({"a": [1]}),
                        json!({"b": "s"}),
                        json!({"b": 1}),
                    ],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schemas_a_reference_names_where_a_keyword_of_an_unread_schema_holds_none_are_rewritten() {
        let root = |reference: &str| {
            json!({
                "properties": {
                    "a": {"$ref": "#/x-defs/default/not/0"},
                    "b": {"$ref": "#/x-defs/default/items/0"},
                    "c": {"$ref": "#/x-defs/default/allOf/key"},
                    "d": {"$ref": "#/x-defs/default/definitions"},
                    "e": {"$ref": "#/x-lists/allOf/key/additionalProperties"},
                    "f": {"$ref": "#/x-lists/dependencies/0/x-map/key"},
                    "g": {"$ref": "#/x-lists/anyOf/definitions/key"}
                },
                "x-defs": {"default": {
                    "not": [{"$ref": reference}, {"$ref": "other.json"}],
                    "items": [{"$ref": reference}],
                    "allOf": {"key": {"$ref": reference}},
                    "definitions": {"allOf": [{"$ref": reference}]}
                }},
                "x-lists": {
                    "allOf": {"key": {
                        "additionalProperties": {"$ref": reference},
                        "not": {"$ref": reference}
                    }},
                    "anyOf": {"definitions": {"key": {"$ref": reference}}},
                    "dependencies": [{
                        "x-map": {"key": {"$ref": reference}},
                        "not": {"$ref": reference}
                    }]
                }
            })
        };
        let names: [&str; 7] = ["a", "b", "c", "d", "e", "f", "g"];
        let instances: Vec<Value> = names
            .iter()
            .flat_map(|name: &&str| [json!({*name: "s"}), json!({*name: 1})])
            .collect();
        let expected: Rewritten = same_verdicts(root("ids/other"), &[true, false].repeat(7));
        let actual: Rewritten = rewritten(&root("other.json"), &instances);
        assert_eq!(expected, actual);
    }

    /// The bundle of `root` with a renamed `other.json`, as [`rewritten`] gives it.
    fn rewritten_bundle(root: &Value) -> Value {
        rewritten(root, &[]).0
    }

    #[test]
    fn data_of_a_schema_is_kept_where_a_reference_names_it_too() {
        // `default` is an instance in a schema at a schema position, in one a `$ref` names (the
        // map `x-defs`, `allOf/01`) and in one whose own keywords say it is no map of schemas.
        let roots: [Value; 6] = [
            json!({
                "properties": {
                    "a": {"$ref": "#/properties/b/default"},
                    "b": {"default": {"$ref": "other.json"}}
                }
            }),
            json!({
                "properties": {
                    "a": {"$ref": "#/x-defs/default"},
                    "b": {"$ref": "#/x-defs"}
                },
                "x-defs": {"default": {"$ref": "other.json"}}
            }),
            json!({
                "properties": {
                    "a": {"$ref": "#/x-defs/A/01/default"},
                    "b": {"$ref": "#/x-defs/A/01"}
                },
                "x-defs": {"A": [true, {"default": {"$ref": "other.json"}}]}
            }),
            json!({
                "properties": {"a": {"$ref": "#/x-defs/A/default"}},
                "x-defs": {"A": {"type": "object", "default": {"$ref": "other.json"}}}
            }),
            // The schema is itself an entry with the name of a data keyword.
            json!({
                "properties": {"a": {"$ref": "#/x-defs/default/enum/0"}},
                "x-defs": {"default": {"type": "object", "enum": [{"$ref": "other.json"}]}}
            }),
            json!({
                "properties": {"a": {"$ref": "#/x-defs/default/properties/b/default"}},
                "x-defs": {"default": {
                    "$ref": "other.json",
                    "properties": {"b": {"default": {"$ref": "other.json"}}}
                }}
            }),
        ];
        let expected: Vec<Value> = roots.to_vec();
        let actual: Vec<Value> = roots.iter().map(rewritten_bundle).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_in_an_array_among_the_schemas_of_an_entered_map_are_rewritten() {
        // `properties` makes the map read as a schema, and its `list` is no schema but holds one.
        let expected: Rewritten = same_verdicts(
            json!({
                "$ref": "#/x-defs/A",
                "x-defs": {
                    "A": {"$ref": "ids/other"},
                    "properties": {"list": [{"$ref": "ids/other"}]},
                    "not": [{"$ref": "other.json"}]
                }
            }),
            &[true, false],
        );
        let actual: Rewritten = rewritten(
            &json!({
                "$ref": "#/x-defs/A",
                "x-defs": {
                    "A": {"$ref": "other.json"},
                    "properties": {"list": [{"$ref": "other.json"}]},
                    "not": [{"$ref": "other.json"}]
                }
            }),
            &[json!("s"), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_keyword_is_entered_in_its_own_document_only() {
        let documents: [(&str, Value); 2] = [
            (
                "https://example.com/schemas/other.json",
                json!({"$id": "https://example.com/schemas/ids/other", "type": "string"}),
            ),
            (
                "https://example.com/schemas/loaded.json",
                json!({
                    "allOf": [{"$ref": "other.json"}],
                    "x-defs": {"A": {"$ref": "other.json"}},
                    "x-data": {"$ref": "other.json"}
                }),
            ),
        ];
        let root: Value = json!({
            "properties": {"a": {"$ref": "loaded.json#/x-defs/A"}, "b": {"$ref": "#/x-data/B"}},
            "x-defs": {"A": {"$ref": "other.json"}},
            "x-data": {"B": {"$ref": "other.json"}}
        });
        let expected: Rewritten = same_verdicts(
            json!({
                "properties": {"a": {"$ref": "loaded.json#/x-defs/A"}, "b": {"$ref": "#/x-data/B"}},
                "x-defs": {"A": {"$ref": "other.json"}},
                "x-data": {"B": {"$ref": "ids/other"}},
                "$defs": {
                    "ids/other": {"$id": "ids/other", "type": "string"},
                    "loaded.json": {
                        "$id": "loaded.json",
                        "allOf": [{"$ref": "ids/other"}],
                        "x-defs": {"A": {"$ref": "ids/other"}},
                        "x-data": {"$ref": "other.json"}
                    }
                }
            }),
            &[true, false, false],
        );
        let actual: Rewritten = (
            bundle(&root, &documents),
            verdicts(
                &root,
                &documents,
                ROOT_URI,
                &[
                    json!({"a": "s", "b": "s"}),
                    json!({"a": 1}),
                    json!({"b": 1}),
                ],
            ),
        );
        assert_eq!(expected, actual);
    }

    // --- `lenient_refs` ---

    /// The bundle of `root` read with `lenient_refs` from [`ROOT_URI`], with `documents`.
    fn lenient_bundle(root: &Value, documents: &[(&str, Value)]) -> Value {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_refs(true).build();
        let schema: Schema = Schema::new_from_serde_value(root, &settings).expect("parse root");
        documents
            .iter()
            .fold(
                Registry::builder().base_uri(ROOT_URI),
                |builder, (uri, document)| builder.document(*uri, document.clone()),
            )
            .build(&schema)
            .expect("build registry")
            .bundle()
            .expect("bundle")
    }

    #[test]
    fn lenient_refs_are_bundled_encoded_and_resolve_strictly() {
        let bundle: Value = lenient_bundle(
            &json!({"properties": {
                "a": {"$ref": "my type.json#/$defs/A<B>"},
                "b": {"$ref": "plain file.json"}
            }}),
            &[
                (
                    "https://example.com/schemas/my%20type.json",
                    json!({
                        "$id": "https://example.com/ids/type",
                        "$defs": {"A<B>": {"$ref": "#/$defs/List[Item]"}, "List[Item]": {"type": "string"}}
                    }),
                ),
                (
                    "https://example.com/schemas/plain%20file.json",
                    json!({"type": "integer"}),
                ),
            ],
        );
        let expected: (Value, Verdicts) = (
            json!({
                "properties": {
                    "a": {"$ref": "../ids/type#/$defs/A%3CB%3E"},
                    "b": {"$ref": "plain%20file.json"}
                },
                "$defs": {
                    "../ids/type": {
                        "$id": "../ids/type",
                        "$defs": {
                            "A<B>": {"$ref": "#/$defs/List%5BItem%5D"},
                            "List[Item]": {"type": "string"}
                        }
                    },
                    "plain%20file.json": {"$id": "plain%20file.json", "type": "integer"}
                }
            }),
            Ok(vec![true, false, false]),
        );
        let verdicts: Verdicts = bundle_verdicts(
            &bundle,
            ROOT_URI,
            &[
                json!({"a": "x", "b": 1}),
                json!({"a": 1}),
                json!({"b": "x"}),
            ],
        );
        let actual: (Value, Verdicts) = (bundle, verdicts);
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_refs_in_an_unknown_keyword_are_bundled_encoded_only_where_resolved() {
        let expected: Value = json!({
            "$ref": "#/x-defs/A",
            "x-defs": {"A": {"$ref": "#/x-defs/B%20C"}, "B C": {"type": "string"}},
            "x-note": {"$ref": "not read <here>"}
        });
        let actual: Value = lenient_bundle(
            &json!({
                "$ref": "#/x-defs/A",
                "x-defs": {"A": {"$ref": "#/x-defs/B C"}, "B C": {"type": "string"}},
                "x-note": {"$ref": "not read <here>"}
            }),
            &[],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn data_spelled_like_a_lenient_reference_elsewhere_is_kept() {
        let expected: Value = json!({
            "$ref": "#/$defs/A%3CB%3E",
            "$defs": {"A<B>": {"$ref": "#/x-defs/C%20D"}, "E<F>": true},
            "x-defs": {"C D": {"$ref": "#/$defs/E%3CF%3E"}},
            "$defs-data": {"$ref": "#/$defs/A<B>"},
            "x-data": [{"$ref": "#/x-defs/C D"}]
        });
        let actual: Value = lenient_bundle(
            &json!({
                "$ref": "#/$defs/A<B>",
                "$defs": {"A<B>": {"$ref": "#/x-defs/C D"}, "E<F>": true},
                "x-defs": {"C D": {"$ref": "#/$defs/E<F>"}},
                "$defs-data": {"$ref": "#/$defs/A<B>"},
                "x-data": [{"$ref": "#/x-defs/C D"}]
            }),
            &[],
        );
        assert_eq!(expected, actual);
    }

    // --- OpenAPI documents a `$ref` loads ---

    /// The bundled `common.json` of the `OpenAPI` root `root`, whose schema is its component
    /// `Pet`, read from `https://example.com/api.json`.
    fn bundled_openapi_common(root: &Value, common: Value) -> Value {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Pet")
            .build();
        let schema: Schema = Schema::new_from_serde_value(root, &settings).expect("parse root");
        let bundle: Value = Registry::builder()
            .base_uri("https://example.com/api.json")
            .settings(settings)
            .document("https://example.com/common.json", common)
            .build(&schema)
            .expect("build registry")
            .bundle()
            .expect("bundle");
        ["definitions", "$defs"]
            .iter()
            .find_map(|container| bundle.get(container)?.get("common.json"))
            .cloned()
            .expect("common.json is embedded")
    }

    #[test]
    fn data_spelled_like_a_reference_to_the_openapi_root_is_kept_unless_a_reference_enters_it() {
        // The root's `$ref` enters `components`, an unknown keyword, where `example` and `x-data`
        // are unknown keywords too and `default` and `enum` hold data.
        let written: &str = "api.json#/components/schemas/Tag";
        let versions: [(&str, &str); 2] = [
            ("3.0.3", "api.json#/definitions/Tag"),
            ("3.1.0", "api.json#/$defs/Tag"),
        ];
        let tag = || json!({"$ref": written});
        let common = |version: &str, entered: &str| {
            json!({
                "openapi": version,
                "x-data": tag(),
                "paths": {"/a": {"get": {"responses": {"200": {
                    "content": {"application/json": {"example": tag()}}
                }}}}},
                "components": {"schemas": {
                    "A": {
                        "type": "string",
                        "default": tag(),
                        "enum": ["a", tag()],
                        "example": {"$ref": entered},
                        "x-data": [{"$ref": entered}]
                    }
                }}
            })
        };
        let data = |document: &Value| -> Vec<Value> {
            [
                "/x-data",
                "/paths/~1a/get/responses/200/content/application~1json/example",
                "/components/schemas/A/default",
                "/components/schemas/A/enum/1",
                "/components/schemas/A/example",
                "/components/schemas/A/x-data/0",
            ]
            .iter()
            .map(|pointer| document.pointer(pointer).cloned().unwrap_or_default())
            .collect()
        };
        let expected: Vec<Vec<Value>> = versions
            .iter()
            .map(|(version, moved)| data(&common(version, moved)))
            .collect();
        let actual: Vec<Vec<Value>> = versions
            .iter()
            .map(|(version, _)| {
                let root: Value = json!({"openapi": version, "components": {"schemas": {
                    "Pet": {"$ref": "common.json#/components/schemas/A"},
                    "Tag": {"type": "string"}
                }}});
                data(&bundled_openapi_common(&root, common(version, written)))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn data_of_a_schema_in_a_default_response_is_kept_where_a_reference_names_it() {
        let versions: [&str; 2] = ["3.0.3", "3.1.0"];
        let written: Value = json!({"$ref": "api.json#/components/schemas/Tag"});
        let expected: Vec<Vec<Option<Value>>> = vec![vec![Some(written.clone()); 2]; 2];
        let actual: Vec<Vec<Option<Value>>> = versions
            .iter()
            .map(|version| {
                ["default", "200"]
                    .iter()
                    .map(|status| {
                        let pointer: String =
                            format!("/components/responses/{status}/content/j/schema/default");
                        let root: Value = json!({"openapi": version, "components": {"schemas": {
                            "Pet": {"$ref": format!("common.json#{pointer}")},
                            "Tag": {"type": "string"}
                        }}});
                        let response: Value = json!({"description": "d", "content": {"j": {
                            "schema": {"type": "object", "default": written.clone()}
                        }}});
                        let common: Value = json!({
                            "openapi": version,
                            "components": {"responses": {*status: response}}
                        });
                        bundled_openapi_common(&root, common)
                            .pointer(&pointer)
                            .cloned()
                    })
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn references_to_the_openapi_root_are_bundled_where_the_registry_read_them() {
        // `components` is entered, `paths` is not.
        let tag = |reference: &str| json!({"schema": {"$ref": reference}});
        let written: &str = "api.json#/components/schemas/Tag";
        let versions: [(&str, &str); 2] = [
            ("3.0.3", "api.json#/definitions/Tag"),
            ("3.1.0", "api.json#/$defs/Tag"),
        ];
        let common = |version: &str, reference: &str| {
            json!({
                "openapi": version,
                "paths": {"/a": {"parameters": [tag(written)]}},
                "components": {
                    "parameters": {"P": tag(reference)},
                    "responses": {
                        "default": {"content": {"a": tag(reference), "b": tag(written)}}
                    },
                    "schemas": {"A": {"x-schemas": {"B": tag(reference)}}}
                }
            })
        };
        let expected: Vec<Value> = versions
            .iter()
            .map(|(version, moved)| common(version, moved))
            .collect();
        let actual: Vec<Value> = versions
            .iter()
            .map(|(version, _)| {
                let root: Value = json!({"openapi": version, "components": {"schemas": {
                    "Pet": {"properties": {
                        "a": {"$ref": "common.json#/components/schemas/A"},
                        "d": {"$ref": "common.json#/components/responses/default/content/a/schema"}
                    }},
                    "Tag": {"type": "string"}
                }}});
                let mut document: Value = bundled_openapi_common(&root, common(version, written));
                if let Value::Object(document) = &mut document {
                    for keyword in ["$schema", "$id", "id"] {
                        document.remove(keyword);
                    }
                }
                document
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Two documents with a schema of their own for one `$id`, which only their own `$ref`s name.
    fn documents_with_differing_copies() -> [(&'static str, Value); 2] {
        ["string", "integer"].map(|schema_type| {
            let uri: &str = if schema_type == "string" {
                "https://example.com/a.json"
            } else {
                "https://example.com/b.json"
            };
            let document: Value = json!({
                "properties": {"v": {"$ref": "#/$defs/Item"}},
                "$defs": {"Item": {"$id": "https://example.com/item", "type": schema_type}}
            });
            (uri, document)
        })
    }

    #[test]
    fn differing_copies_of_one_id_get_uris_of_their_own() {
        let root: Value = json!({"properties": {
            "a": {"$ref": "https://example.com/a.json"},
            "b": {"$ref": "https://example.com/b.json"}
        }});
        let expected: Value = json!({
            "$defs": {
                "../a.json": {
                    "$id": "../a.json",
                    "properties": {"v": {"$ref": "#/$defs/Item"}},
                    "$defs": {"Item": {"$id": "https://example.com/item", "type": "string"}}
                },
                "../b.json": {
                    "$id": "../b.json",
                    "properties": {"v": {"$ref": "#/$defs/Item"}},
                    "$defs": {"Item": {"$id": "item?copy=2", "type": "integer"}}
                }
            },
            "properties": {
                "a": {"$ref": "https://example.com/a.json"},
                "b": {"$ref": "https://example.com/b.json"}
            }
        });
        let actual: Value = bundle(&root, &documents_with_differing_copies());
        assert_eq!(expected, actual);
    }

    #[test]
    fn bundle_with_differing_copies_validates_like_the_documents() {
        let root: Value = json!({"properties": {
            "a": {"$ref": "https://example.com/a.json"},
            "b": {"$ref": "https://example.com/b.json"}
        }});
        let instances: [Value; 3] = [
            json!({"a": {"v": "s"}, "b": {"v": 1}}),
            json!({"a": {"v": 1}}),
            json!({"b": {"v": "s"}}),
        ];
        let expected: (Verdicts, Verdicts) =
            (Ok(vec![true, false, false]), Ok(vec![true, false, false]));
        let actual: (Verdicts, Verdicts) = verdicts(
            &root,
            &documents_with_differing_copies(),
            ROOT_URI,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    /// `b.json` has an `$id` of its own, and `a.json` embeds another schema under `b.json`.
    #[test]
    fn bundle_validates_like_documents_of_which_one_declares_the_uri_of_another() {
        let documents: [(&str, Value); 2] = [
            (
                "https://example.com/a.json",
                json!({
                    "properties": {"v": {"$ref": "#/$defs/b"}},
                    "$defs": {"b": {"$id": "b.json", "type": "string"}}
                }),
            ),
            (
                "https://example.com/b.json",
                json!({
                    "$id": "https://example.com/canon/b",
                    "properties": {"v": {"$ref": "#/$defs/n"}},
                    "$defs": {"n": {"type": "integer"}}
                }),
            ),
        ];
        let instances: [Value; 3] = [
            json!({"a": {"v": "s"}, "b": {"v": 1}}),
            json!({"a": {"v": 1}}),
            json!({"b": {"v": "s"}}),
        ];
        let [a, b]: [Value; 2] =
            ["a.json", "canon/b"].map(|uri| json!({"$ref": format!("https://example.com/{uri}")}));
        let expected: [(Verdicts, Verdicts); 2] =
            [(); 2].map(|()| (Ok(vec![true, false, false]), Ok(vec![true, false, false])));
        let actual: [(Verdicts, Verdicts); 2] = [
            json!({"properties": {"a": a, "b": b}}),
            json!({"properties": {"b": b, "a": a}}),
        ]
        .map(|root| verdicts(&root, &documents, ROOT_URI, &instances));
        assert_eq!(expected, actual);
    }

    #[test]
    fn bundle_embeds_the_document_that_holds_the_id_a_ref_names() {
        let instances: [Value; 2] = [json!("s"), json!(1)];
        let expected: (Verdicts, Verdicts) = (Ok(vec![true, false]), Ok(vec![true, false]));
        let actual: (Verdicts, Verdicts) = verdicts(
            &json!({"$ref": "https://example.com/item"}),
            &documents_with_differing_copies()[..1],
            ROOT_URI,
            &instances,
        );
        assert_eq!(expected, actual);
    }
}
