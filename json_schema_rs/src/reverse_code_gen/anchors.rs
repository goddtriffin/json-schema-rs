//! Plain-name anchors in the target dialect.
//!
//! Before 2019-09 a plain-name anchor is the fragment of a `$id` (`"$id": "#a"`, draft-04 core
//! §7.2, draft-07 core §8.2.3). From 2019-09 `$anchor` declares it, and `$id` MUST NOT hold a
//! non-empty fragment (2019-09 core §8.2.2 and §8.2.3, 2020-12 core §8.2.1 and §8.2.2; both
//! core metaschemas give `$id` the pattern `^[^#]*#?$`). So for a target with `$anchor`, every
//! `$id` with a plain-name fragment is written as the `$id` without it plus that `$anchor`
//! (`#a` becomes `"$anchor": "a"`, `https://x/y#a` becomes `"$id": "https://x/y"` and
//! `"$anchor": "a"`), which declares the same anchor in the same resource, so every `#a` ref
//! still resolves. An empty fragment (`#`, `https://x/y#`) is legal there and kept.
//!
//! A draft 4-7 target is converted from the same 2020-12 model, whose registry reads no anchor
//! from `$id` either, so its model is split the same way and the converter writes every
//! `$anchor` back as the `$id` fragment the draft reads (`dialect.rs`).
//!
//! The same walk reports an anchor declared twice in one resource, which the registry rejects
//! (2020-12 core §8.2.2): two fragment ids that were harmless as written can become two equal
//! `$anchor`s.
//!
//! The walk finds subschemas by the keyword table of the 2020-12 model, whatever the target,
//! plus the target's own table for the keywords 2020-12 lacks, exactly as the converter does
//! (`dialect.rs`), so every schema that reaches the output is visited (`prefixItems` on a
//! 2019-09 target, which converts it to `items`). The target draft decides only the anchor-name
//! grammar. A resource with its own `$schema` uses that draft's table and grammar.

use super::error::ReverseCodeGenError;
use super::escape_pointer_token;
use super::inlined_unknown_keywords::{Reading, refs_in_entered_keywords};
use super::resource_uri::{Placed, parent_segments, place, placeholder_bases, starts_resource};
use super::settings::TargetDialect;
use super::unknown_keywords::tokens_of;
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::{
    Dialect, JsonSchema, Schema, SpecVersion, SubschemaPosition, opens_embedded_resource,
};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

/// A class of bytes in an anchor-name grammar.
type ByteClass = fn(u8) -> bool;

/// Whether `name` is a legal `$anchor` value in `version`: a letter, then letters, digits, `-`,
/// `_`, `:` and `.` in 2019-09 (core §8.2.3); a letter or `_`, then letters, digits, `-`, `_` and
/// `.` in 2020-12 (core §8.2.2). `None` for a draft without `$anchor`.
pub(super) fn is_anchor_name(version: SpecVersion, name: &str) -> Option<bool> {
    let (first, rest): (ByteClass, ByteClass) = match version {
        SpecVersion::Draft201909 => (
            |c: u8| c.is_ascii_alphabetic(),
            |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b':' | b'.'),
        ),
        SpecVersion::Draft202012 => (
            |c: u8| c.is_ascii_alphabetic() || c == b'_',
            |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'),
        ),
        _ => return None,
    };
    let bytes: &[u8] = name.as_bytes();
    Some(
        bytes
            .first()
            .is_some_and(|&c| first(c) && bytes[1..].iter().all(|&c| rest(c))),
    )
}

/// A schema [`ids_to_anchors`] still has to visit.
pub(super) enum Node<'a> {
    Typed(&'a mut JsonSchema),
    Raw(&'a mut Value),
}

impl Node<'_> {
    /// The string the keyword `key` holds, for any keyword but `$ref`.
    fn string(&self, key: &str) -> Option<&str> {
        match self {
            Node::Typed(schema) => typed_id(schema, key),
            Node::Raw(value) => value.get(key)?.as_str(),
        }
    }

    /// The value of the keyword `key`, for any keyword the typed model keeps in `extensions`.
    fn value(&self, key: &str) -> Option<&Value> {
        match self {
            Node::Typed(schema) => schema.extensions.get(key),
            Node::Raw(value) => value.get(key),
        }
    }

    fn has_ref(&self) -> bool {
        match self {
            Node::Typed(schema) => schema.ref_.is_some(),
            Node::Raw(value) => value.get("$ref").is_some(),
        }
    }

    /// The `$schema` this schema, embedded in a schema of the dialect `enclosing`, is read by: a
    /// `$schema` switches the draft only at the root of an embedded resource, as the parser and
    /// the registry read it in the table the schema around it is written in.
    fn own_schema(&self, enclosing: Dialect) -> Option<&str> {
        let uri: Option<&str> = match self {
            Node::Typed(schema) => schema.schema.as_deref(),
            Node::Raw(value) => value.get("$schema").and_then(Value::as_str),
        };
        uri.filter(|_| {
            opens_embedded_resource(enclosing, self.has_ref(), |key: &str| self.string(key))
        })
    }

    /// The identifier that makes this schema, in the place `parent` (its own `$schema` aside), a
    /// resource of its own. In the model of a draft-4 target `id` may be one, like `$id`.
    fn resource_id(&self, parent: Place) -> Option<&str> {
        let enclosing: Dialect = parent.tables.own;
        if opens_embedded_resource(enclosing, self.has_ref(), |key: &str| self.string(key)) {
            return self.string(enclosing.id_keyword());
        }
        self.string("id")
            .filter(|id| model_spells_id(parent.version, parent.model) && starts_resource(id))
    }

    /// The most `..` segments a reference of this schema can climb.
    pub(super) fn parent_segments(&mut self) -> usize {
        ["$ref", "$dynamicRef"]
            .into_iter()
            .filter_map(|key: &str| self.reference_mut(key).map(|uri| parent_segments(uri)))
            .max()
            .unwrap_or(0)
    }

    /// The reference the keyword `key` (`$ref` or `$dynamicRef`) holds.
    pub(super) fn reference_mut(&mut self, key: &str) -> Option<&mut String> {
        let value: Option<&mut Value> = match self {
            Node::Typed(schema) => {
                if key == "$ref" {
                    return schema.ref_.as_mut();
                }
                schema.extensions.get_mut(key)
            }
            Node::Raw(value) => value.get_mut(key),
        };
        match value {
            Some(Value::String(reference)) => Some(reference),
            _ => None,
        }
    }
}

/// One step of a JSON Pointer below its parent.
enum Token<'a> {
    Keyword(&'static str),
    Key(&'a str),
    Index(usize),
}

/// The walk of one schema tree: the JSON Pointer of every schema reached, as its parent's index
/// and its last token, built into a string only when an error names it.
pub(super) struct Walk<'a> {
    /// The pointer of the tree's root.
    root: &'a str,
    steps: Vec<(usize, Token<'a>)>,
}

impl<'a> Walk<'a> {
    fn child(&mut self, parent: usize, token: Token<'a>) -> usize {
        self.steps.push((parent, token));
        self.steps.len() - 1
    }

    pub(super) fn pointer(&self, at: usize) -> String {
        self.pointer_below(at, 0, self.root)
    }

    /// The JSON Pointer of the schema reached at `at`, below the schema reached at `ancestor`
    /// (`0` for the tree's root), whose pointer is `ancestor_pointer`: a walk that knows the
    /// pointer of an enclosing schema reads only the tokens below it.
    pub(super) fn pointer_below(
        &self,
        at: usize,
        ancestor: usize,
        ancestor_pointer: &str,
    ) -> String {
        let mut tokens: Vec<&Token<'a>> = Vec::new();
        let mut current: usize = at;
        while current != ancestor && current != 0 {
            #[cfg(test)]
            super::WORK.with(|work| work.pointer_tokens.update(|steps| steps + 1));
            let (parent, token) = &self.steps[current];
            tokens.push(token);
            current = *parent;
        }
        let mut pointer: String = ancestor_pointer.to_string();
        for token in tokens.into_iter().rev() {
            pointer.push('/');
            match token {
                Token::Keyword(keyword) => pointer.push_str(keyword),
                Token::Key(key) => pointer.push_str(&escape_pointer_token(key)),
                Token::Index(index) => pointer.push_str(&index.to_string()),
            }
        }
        pointer
    }
}

/// The string the key `key` holds in the typed schema `schema`: the model's `$id` for `$id`,
/// any other key (draft 4's `id`, which the parser leaves among the extensions) from the
/// extensions. So a draft-4 reading, whose id keyword is `id`, never takes a `$id` for one.
pub(super) fn typed_id<'s>(schema: &'s JsonSchema, key: &str) -> Option<&'s str> {
    if key == "$id" {
        schema.id.as_deref()
    } else {
        schema.extensions.get(key).and_then(Value::as_str)
    }
}

/// Whether `version` declares plain-name anchors with `$anchor` (2019-09 on).
fn has_anchor(version: SpecVersion) -> bool {
    is_anchor_name(version, "a").is_some()
}

/// Whether the fragment of a `$id` (draft-04 `id`) declares a plain-name anchor in `version`
/// (draft 4, 6 and 7).
fn fragment_ids_are_anchors(version: SpecVersion) -> bool {
    matches!(
        version,
        SpecVersion::Draft04 | SpecVersion::Draft06 | SpecVersion::Draft07
    )
}

/// Applies [`split_id`] to a typed schema. A draft-04 `id` the typed model keeps raw declares
/// nothing in 2020-12, so it is split too. `false` when the identifier is unrepresentable.
fn split_typed_id(schema: &mut JsonSchema, version: SpecVersion, model: bool) -> bool {
    let raw_id: bool = schema.id.is_none() && model_spells_id(version, model);
    let id: Option<&str> = if raw_id {
        schema.extensions.get("id").and_then(Value::as_str)
    } else {
        schema.id.as_deref()
    };
    match split_id(version, model, id, schema.extensions.get("$anchor")) {
        Split::Keep => true,
        Split::Unrepresentable => false,
        Split::Anchor { id, anchor } => {
            if raw_id {
                schema.extensions.remove("id");
            }
            schema.id = id;
            schema
                .extensions
                .insert("$anchor".to_string(), Value::String(anchor));
            true
        }
    }
}

/// Applies [`split_id`] to a raw schema, its draft-04 `id` included (see [`split_typed_id`]).
/// `false` when the identifier is unrepresentable.
fn split_raw_id(
    map: &mut serde_json::Map<String, Value>,
    version: SpecVersion,
    model: bool,
) -> bool {
    let id_key: &str = if model_spells_id(version, model) && !map.contains_key("$id") {
        "id"
    } else {
        "$id"
    };
    let id: Option<&str> = map.get(id_key).and_then(Value::as_str);
    match split_id(version, model, id, map.get("$anchor")) {
        Split::Keep => true,
        Split::Unrepresentable => false,
        Split::Anchor { id, anchor } => {
            map.remove(id_key);
            match id {
                Some(id) => map.insert("$id".to_string(), Value::String(id)),
                None => map.remove("$id"),
            };
            map.insert("$anchor".to_string(), Value::String(anchor));
            true
        }
    }
}

/// Whether a hand-written schema of the 2020-12 model for a draft-04 target may spell its
/// identifier `id`, which the draft reads and 2020-12 does not.
fn model_spells_id(version: SpecVersion, model: bool) -> bool {
    model && version == SpecVersion::Draft04
}

/// The keyword that holds a schema's identifier in `version`: `id` in draft 4, `$id` after it.
fn id_keyword(version: SpecVersion) -> &'static str {
    if version == SpecVersion::Draft04 {
        "id"
    } else {
        "$id"
    }
}

/// The plain-name anchor the fragment of the identifier `id` declares where fragment ids are
/// anchors (`a` for `#a` and `x.json#a`), percent-decoded as the fragment of a `$ref` is: none
/// for an empty fragment, a JSON Pointer one (`#/a`), or one that does not decode.
fn fragment_anchor(id: Option<&str>) -> Option<Cow<'_, str>> {
    let (_, fragment) = id?.split_once('#')?;
    fragment_to_pointer(fragment).filter(|name| !name.is_empty() && !name.starts_with('/'))
}

/// The keyword tables that say where a schema's subschemas are.
#[derive(Clone, Copy)]
pub(super) struct Tables {
    /// The table the schema is written in: 2020-12 for the generator's model, or the draft of an
    /// embedded resource's own `$schema`.
    pub(super) own: Dialect,
    /// The target's table, for the keywords `own` lacks that the converter still walks
    /// (`additionalItems` and the array form of `items` before 2020-12). None inside a resource
    /// with its own `$schema`, and for a 2020-12 target.
    pub(super) target: Option<Dialect>,
}

impl Tables {
    /// The tables of the generator's 2020-12 model on a target of `version` (none for `OpenAPI`
    /// 3.0): the model's own, plus the target's when it is not 2020-12.
    pub(super) fn for_model(version: Option<SpecVersion>) -> Tables {
        Tables {
            own: Dialect::default(),
            target: version
                .filter(|version| *version != SpecVersion::Draft202012)
                .map(Dialect::for_spec_version),
        }
    }

    /// The tables of an embedded resource whose own `$schema` names `version`: that draft's
    /// alone.
    pub(super) fn for_resource(version: SpecVersion) -> Tables {
        Tables {
            own: Dialect::for_spec_version(version),
            target: None,
        }
    }

    /// Where the value of `keyword` holds subschemas, the way the converter reads it: by `own`,
    /// else by `target`; an `items` that `target` lets hold an array may hold one.
    pub(super) fn position(self, keyword: &str) -> Option<SubschemaPosition> {
        let own: Option<SubschemaPosition> = self.own.keyword(keyword).and_then(|k| k.subschemas);
        let target: Option<SubschemaPosition> = self
            .target
            .and_then(|table| table.keyword(keyword))
            .and_then(|k| k.subschemas);
        match (own, target) {
            (Some(SubschemaPosition::Single), Some(SubschemaPosition::SingleOrArray)) => {
                Some(SubschemaPosition::SingleOrArray)
            }
            (Some(position), _) | (None, Some(position)) => Some(position),
            (None, None) => None,
        }
    }
}

/// Where a schema sits: its index in [`Walk::steps`], the draft whose anchor grammar applies to
/// it, the keyword tables of its subschemas, and the index of the resource it sits in.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub(super) at: usize,
    version: SpecVersion,
    tables: Tables,
    pub(super) resource: usize,
    /// Whether the schema is in the generator's 2020-12 model, outside any embedded resource
    /// with its own `$schema`.
    model: bool,
}

impl Place {
    /// This place with the draft and tables `node`, the schema at it, is read by: its own
    /// `$schema`'s in an embedded resource that has one ([`Node::own_schema`]), else the ones
    /// around it. `None` when `node` is no schema object, or its `$schema` names no known draft.
    fn read(self, node: &Node<'_>, document_root: bool) -> Option<Place> {
        if matches!(node, Node::Raw(value) if !value.is_object()) {
            return None;
        }
        match node.own_schema(self.tables.own) {
            Some(uri) if !document_root => {
                let version: SpecVersion = SpecVersion::from_schema_uri(uri)
                    .filter(|version| has_anchor(*version) || fragment_ids_are_anchors(*version))?;
                Some(Place {
                    version,
                    tables: Tables::for_resource(version),
                    model: false,
                    ..self
                })
            }
            _ => Some(self),
        }
    }
}

/// A schema still to visit, and where it sits.
type Pending<'a> = (Node<'a>, Place);

/// The anchors seen so far, by resource index and name, each with the JSON Pointer of the
/// schema that declares it first.
type Declared = HashMap<(usize, String), String>;

/// For a target with `$anchor`, writes the plain-name fragment of every `$id` in `body` and in
/// `definitions` (whose entries sit under the JSON Pointer `path`, in the document's root
/// resource) as `$anchor`, as the module docs say, at any depth, through typed subschemas and
/// the subschema keywords of raw `extensions` values (found as [`Tables`] says). An embedded
/// resource with its own `$schema` follows that draft's keyword table and anchor-name grammar,
/// and one of a draft without `$anchor` (or an unknown `$schema`) is left as written, since its
/// fragment ids are its anchors. A fragment is percent-decoded before it is checked
/// (`#%61` becomes the `$anchor` `a`), as the registry decodes a `$ref`'s fragment.
///
/// A fragment that cannot become an `$anchor` is a [`ReverseCodeGenError::UnrepresentableKeyword`]
/// for `$id` and stays as written: one that is no anchor name of the draft (a JSON Pointer fragment
/// `#/a`, `#1a`, or `#a:b` in 2020-12), or one beside an `$anchor` of another name (a schema
/// declares one `$anchor`). Beside an `$anchor` of the same name only the fragment goes.
///
/// An anchor (`$anchor`, and `$dynamicAnchor` in 2020-12) that an earlier schema of the same
/// resource already declares is a [`ReverseCodeGenError::DuplicateAnchor`]. On a draft 4-7
/// target the 2020-12 model is rewritten all the same, so its `#a` refs resolve (the converter
/// writes each `$anchor` back as the `$id` fragment the target reads), and the anchors are
/// checked in the converted document ([`report_converted_anchors`]). An embedded resource whose
/// own `$schema` is draft 4-7 is never rewritten; the walk reports the plain-name fragment of a
/// `$id` (draft-04 `id`) that the same resource already declares the same way, which the
/// registry rejects too.
pub(super) fn ids_to_anchors(
    target: TargetDialect,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
    path: &str,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    let Some(version) = target
        .spec_version()
        .filter(|version| has_anchor(*version) || fragment_ids_are_anchors(*version))
    else {
        return;
    };
    let tables: Tables = Tables::for_model(Some(version));
    let mut declared: Declared = HashMap::new();
    let mut resources: usize = 1;
    let mut context = Context {
        target,
        model: true,
        declared: &mut declared,
        resources: &mut resources,
        errors,
    };
    context.walk(version, tables, Node::Typed(body), "", true);
    for (name, definition) in definitions.iter_mut() {
        let Some(object) = definition.as_object_mut() else {
            continue;
        };
        let root: String = format!("{path}/{}", escape_pointer_token(name));
        context.walk(version, tables, Node::Typed(object), &root, false);
    }
}

/// The errors [`ids_to_anchors`] reports, found in `body` and `definitions` (whose entries sit
/// under the JSON Pointer `path`) as converted to `target`, so each pointer names the schema's
/// position in the document the target gets (`items/0` and `dependencies/d` on draft 4-7, not
/// the model's `prefixItems/0` and `dependentSchemas/d`). Subschemas are found by the target's
/// own keyword table. [`ids_to_anchors`] has already rewritten the model the document was
/// converted from, so nothing is left to rewrite here.
pub(super) fn report_converted_anchors(
    target: TargetDialect,
    body: &mut Value,
    definitions: &mut serde_json::Map<String, Value>,
    path: &str,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    let Some(version) = target
        .spec_version()
        .filter(|version| has_anchor(*version) || fragment_ids_are_anchors(*version))
    else {
        return;
    };
    let tables: Tables = Tables::for_resource(version);
    let mut declared: Declared = HashMap::new();
    let mut resources: usize = 1;
    let mut context = Context {
        target,
        model: false,
        declared: &mut declared,
        resources: &mut resources,
        errors,
    };
    context.walk(version, tables, Node::Raw(body), "", true);
    for (name, definition) in definitions.iter_mut() {
        let root: String = format!("{path}/{}", escape_pointer_token(name));
        context.walk(version, tables, Node::Raw(definition), &root, false);
    }
}

/// A schema that a definition declares an identifier for.
struct Declaration {
    /// Its JSON Pointer in the document.
    pointer: String,
    /// Whether the identifier is a `$dynamicAnchor`.
    dynamic: bool,
    /// The definition it sits in, as an index into the definitions.
    definition: usize,
}

/// A schema resource, and what the definitions declare in it.
struct Resource {
    /// The resource it is embedded in (itself for the document's root resource).
    parent: usize,
    id: String,
    /// The schemas it identifies, by plain-name fragment: empty for the resource's own root
    /// (none in the document's root resource, which needs no definition). None in a resource
    /// outside the definitions.
    declared: HashMap<String, Declaration>,
}

/// The document's root resource, then those of the definitions, then those embedded in the root.
struct Resources {
    all: Vec<Resource>,
    /// The URI of each resource, resolved under the two placeholder document bases (see
    /// [`placeholder_bases`]), so a ref names a resource only when it does wherever the document
    /// is loaded from. The document's root resource always has one.
    placed: Vec<Option<Placed>>,
    /// Each resource by its URI.
    by_uri: HashMap<Placed, usize>,
}

impl Resources {
    /// Places `all`, deep enough for refs with `climbs` `..` segments.
    fn new(all: Vec<Resource>, climbs: usize) -> Resources {
        // A resource comes after the one it is embedded in.
        let mut depths: Vec<usize> = Vec::with_capacity(all.len());
        for resource in &all {
            let parent: usize = depths.get(resource.parent).copied().unwrap_or(0);
            depths.push(parent + parent_segments(&resource.id));
        }
        let deepest: usize = depths.iter().copied().max().unwrap_or(0);
        let bases: Placed = placeholder_bases(1 + deepest + climbs);
        let mut placed: Vec<Option<Placed>> = Vec::with_capacity(all.len());
        for (index, resource) in all.iter().enumerate() {
            let parent: Option<&Placed> = if index == 0 {
                Some(&bases)
            } else {
                placed[resource.parent].as_ref()
            };
            placed.push(parent.and_then(|parent| resolve(parent, &resource.id)));
        }
        if placed[0].is_none() {
            placed[0] = Some(bases);
        }
        let mut by_uri: HashMap<Placed, usize> = HashMap::new();
        for (index, uri) in placed.iter().enumerate() {
            let Some(uri) = uri else {
                continue;
            };
            // The registry finds a resource outside the definitions without a pointer, so a ref
            // to its URI names it, not a definition.
            if all[index].declared.is_empty() {
                by_uri.insert(uri.clone(), index);
            } else {
                by_uri.entry(uri.clone()).or_insert(index);
            }
        }
        Resources {
            all,
            placed,
            by_uri,
        }
    }

    /// The schema of a definition that `reference`, in the resource `from`, names by a URI, an
    /// anchor or both, and the JSON Pointer below it. `None` for any other ref, and for a
    /// `$dynamicRef` to a `$dynamicAnchor` when `is_dynamic_ref`.
    fn target(
        &self,
        from: usize,
        reference: &str,
        is_dynamic_ref: bool,
    ) -> Option<(&Declaration, String)> {
        let (uri, fragment) = reference.split_once('#').unwrap_or((reference, ""));
        let resource: usize = if uri.is_empty() {
            from
        } else {
            *self
                .by_uri
                .get(&resolve(self.placed[from].as_ref()?, uri)?)?
        };
        let fragment: Cow<'_, str> = fragment_to_pointer(fragment)?;
        let (name, below): (&str, &str) = if fragment.starts_with('/') {
            ("", &fragment)
        } else {
            (&fragment, "")
        };
        let declaration: &Declaration = self.all[resource]
            .declared
            .get(name)
            .filter(|declaration| !(is_dynamic_ref && declaration.dynamic))?;
        Some((declaration, below.to_string()))
    }
}

/// A `$ref` or `$dynamicRef` that stays as written: inside a resource embedded in the document's
/// root resource, or in a hand-written definition.
struct KeptRef {
    /// The resource it sits in.
    resource: usize,
    /// The definition it sits in, as an index into the definitions, or `None` in the body.
    definition: Option<usize>,
    reference: String,
}

/// The plain-name anchors `node`, read as `place` says, declares, each with whether it is a
/// `$dynamicAnchor`.
fn node_anchors(node: &Node<'_>, place: Place) -> Vec<(String, bool)> {
    let dialect: Dialect = place.tables.own;
    // The model declares every anchor as 2020-12 does, whatever its target.
    let version: SpecVersion = if place.model {
        SpecVersion::Draft202012
    } else {
        place.version
    };
    let id: Option<&str> = node.string(id_keyword(version));
    schema_anchors(version, dialect, id, |key: &str| node.value(key))
        .into_iter()
        .flatten()
        .map(|name: Cow<'_, str>| {
            let dynamic: bool = dialect.keyword("$dynamicAnchor").is_some()
                && node.string("$dynamicAnchor") == Some(&*name);
            (name.into_owned(), dynamic)
        })
        .collect()
}

/// The URI `uri` resolved against `bases`, when it is a URI reference.
fn resolve(bases: &Placed, uri: &str) -> Option<Placed> {
    #[cfg(test)]
    super::WORK.with(|work| work.uris_placed.update(|steps| steps + 1));
    place(bases, uri).ok()
}

/// The name of the root `$defs` entry that enters definitions for the registry (see
/// [`refs_to_pointers`]), before any suffix that keeps it apart from the names already there.
const ENTERING_DEFINITION: &str = "EnteredDefinitions";

/// The resources and identifiers the definitions declare, and the refs that stay as written.
struct Collected {
    resources: Vec<Resource>,
    /// The most `..` segments a ref climbs.
    climbs: usize,
    /// Each `$ref` and `$dynamicRef` that stays as written.
    kept: Vec<KeptRef>,
}

impl Collected {
    /// Collects the definition `unit`, at the JSON Pointer `root`. Its refs in the document's root
    /// resource become pointers when `rewritten`, and stay as written otherwise.
    fn definition(
        &mut self,
        version: SpecVersion,
        object: &mut JsonSchema,
        root: &str,
        unit: usize,
        rewritten: bool,
    ) {
        visit_schemas(
            version,
            object,
            root,
            false,
            &mut |node, walk, place, id| {
                let mut resource: usize = place.resource;
                if let Some(id) = id {
                    resource = self.resources.len();
                    let root: Declaration = Declaration {
                        pointer: walk.pointer(place.at),
                        dynamic: false,
                        definition: unit,
                    };
                    self.resources.push(Resource {
                        parent: place.resource,
                        id,
                        declared: HashMap::from([(String::new(), root)]),
                    });
                }
                for (name, dynamic) in node_anchors(node, place) {
                    let declaration: Declaration = Declaration {
                        pointer: walk.pointer(place.at),
                        dynamic,
                        definition: unit,
                    };
                    self.resources[resource].declared.insert(name, declaration);
                }
                self.refs(node, resource, Some(unit), rewritten);
                Some(resource)
            },
        );
    }

    /// Notes the refs of `node`, in `resource` and the definition `unit` (`None` in the body): how
    /// far each climbs, and, unless it becomes a pointer, the ref itself.
    fn refs(&mut self, node: &mut Node<'_>, resource: usize, unit: Option<usize>, rewritten: bool) {
        for keyword in ["$ref", "$dynamicRef"] {
            let Some(reference) = node.reference_mut(keyword) else {
                continue;
            };
            self.climbs = self.climbs.max(parent_segments(reference));
            if resource != 0 || !rewritten {
                self.kept.push(KeptRef {
                    resource,
                    definition: unit,
                    reference: reference.clone(),
                });
            }
        }
    }
}

/// Writes every `$ref` in the document's root resource to a schema that one of `definitions`
/// (whose entries sit under the JSON Pointer `path`) identifies, by `$id`, anchor or both, as the
/// JSON Pointer to that schema, in `body` and in `definitions`. A `$dynamicRef` becomes one unless
/// its target is a `$dynamicAnchor`: by pointer, it would be static (2020-12 core §8.2.3.2). Runs
/// after [`ids_to_anchors`], so every anchor of the model is an `$anchor` or a `$dynamicAnchor`.
///
/// The `hand_written` entries the root already holds at `path` declare identifiers too, but their
/// refs stay as written, as do those inside a resource embedded in the root resource, where `#/..`
/// would resolve against that resource, a `$dynamicRef` to a `$dynamicAnchor`, and those inside an
/// unknown keyword a ref enters, which may hold data. When such a ref names a schema of another
/// definition that no pointer from the body enters, and the build enters the definition the ref
/// sits in, a root `$defs` entry enters it with a pointer in its own `$defs` (see [`enter`]): the
/// registry resolves it while validation never evaluates it. With `separate`, each entry at `path`
/// is an unknown keyword of its own (the path ends at a schema); otherwise one pointer into `path`
/// enters all of them.
pub(super) fn refs_to_pointers(
    target: TargetDialect,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
    hand_written: &mut [(String, JsonSchema)],
    path: &str,
    separate: bool,
) {
    let Some(version) = target.spec_version() else {
        return;
    };
    let root_id: &str = ["$id", id_keyword(version)]
        .into_iter()
        .find_map(|key: &str| typed_id(body, key))
        .unwrap_or_default();
    let mut collected: Collected = Collected {
        resources: vec![Resource {
            parent: 0,
            id: root_id.to_string(),
            declared: HashMap::new(),
        }],
        climbs: 0,
        kept: Vec::new(),
    };
    // The definitions by name, generated ones first.
    let mut units: Vec<String> = Vec::with_capacity(definitions.len() + hand_written.len());
    let generated = definitions
        .iter_mut()
        .filter_map(|(name, definition)| Some((name.as_str(), definition.as_object_mut()?, true)));
    let written = hand_written
        .iter_mut()
        .map(|(name, definition)| (name.as_str(), definition, false));
    for (name, object, rewritten) in generated.chain(written) {
        let root: String = format!("{path}/{}", escape_pointer_token(name));
        collected.definition(version, object, &root, units.len(), rewritten);
        units.push(name.to_string());
    }
    if collected
        .resources
        .iter()
        .all(|resource| resource.declared.is_empty())
    {
        return;
    }
    if collected.resources.len() > 1 || !root_id.is_empty() {
        visit_schemas(version, body, "", true, &mut |node, _, place, id| {
            let mut resource: usize = place.resource;
            if let Some(id) = id {
                resource = collected.resources.len();
                collected.resources.push(Resource {
                    parent: place.resource,
                    id,
                    declared: HashMap::new(),
                });
            }
            collected.refs(node, resource, None, true);
            Some(resource)
        });
    }
    let Collected {
        resources,
        climbs,
        kept,
    } = collected;
    let by_name: HashMap<&str, usize> = units
        .iter()
        .enumerate()
        .map(|(unit, name)| (name.as_str(), unit))
        .collect();
    let resources: Resources = Resources::new(resources, climbs);
    let (mut entered, edges, kept_dynamic): (Vec<bool>, Vec<Vec<usize>>, Vec<KeptRef>) =
        write_pointers(
            version,
            body,
            definitions,
            &resources,
            path,
            &by_name,
            units.len(),
        );
    let mut kept: Vec<KeptRef> = kept;
    kept.extend(kept_dynamic);
    kept.extend(keep_refs_in_entered_keywords(
        version,
        body,
        definitions,
        &resources,
        path,
        &by_name,
        &mut entered,
    ));
    let needed: Vec<usize> =
        unentered_targets(&resources, &kept, &entered, edges, path, &by_name, separate);
    if !needed.is_empty() {
        let names: Vec<&str> = needed.iter().map(|&unit| units[unit].as_str()).collect();
        enter(body, path, &names);
    }
}

/// Keeps each ref inside an unknown keyword that a ref enters in `body` or in `definitions` at
/// `path`: such a keyword may hold data, so the ref stays as written, but the registry follows it.
/// A pointer from the body into a definition enters it; returns the other refs.
fn keep_refs_in_entered_keywords(
    version: SpecVersion,
    body: &JsonSchema,
    definitions: &BTreeMap<String, Schema>,
    resources: &Resources,
    path: &str,
    by_name: &HashMap<&str, usize>,
    entered: &mut [bool],
) -> Vec<KeptRef> {
    let mut kept: Vec<KeptRef> = Vec::new();
    // The refs inside unknown keywords that a ref enters stay as written, since such a keyword
    // may hold data, but the registry follows them.
    let path_tokens: Vec<String> = tokens_of(path);
    let definition_tokens: Vec<Vec<String>> = definitions
        .iter()
        .filter(|(_, definition)| definition.as_object().is_some())
        .map(|(name, _)| {
            let mut tokens: Vec<String> = path_tokens.clone();
            tokens.push(name.clone());
            tokens
        })
        .collect();
    let mut roots: Vec<(&[String], &JsonSchema)> = vec![(&[], body)];
    roots.extend(
        definition_tokens
            .iter()
            .map(Vec::as_slice)
            .zip(definitions.values().filter_map(Schema::as_object)),
    );
    let reading: Reading = Reading::new(Some(version));
    for (root, reference) in refs_in_entered_keywords(&roots, reading, &path_tokens) {
        let definition: Option<usize> = root.checked_sub(1);
        if definition.is_none()
            && resources.target(0, &reference, false).is_none()
            && let Some(unit) = pointer_unit(&reference, path, by_name)
        {
            entered[unit] = true;
            continue;
        }
        kept.push(KeptRef {
            resource: 0,
            definition,
            reference,
        });
    }
    kept
}

/// Writes each ref of the root resource, in `body` and in the generated `definitions`, that
/// `resources` resolves to a definition's schema as the pointer to it. Returns the definitions a
/// pointer in the body enters, and, for each of the `units` definitions, those its pointers enter.
fn write_pointers(
    version: SpecVersion,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
    resources: &Resources,
    path: &str,
    by_name: &HashMap<&str, usize>,
    units: usize,
) -> (Vec<bool>, Vec<Vec<usize>>, Vec<KeptRef>) {
    // The definitions a ref of the body enters by pointer, and those each definition's pointers
    // enter (once the build enters it).
    let mut entered: Vec<bool> = vec![false; units];
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); units];
    // Each `$dynamicRef` to a `$dynamicAnchor` of a definition, which stays as written.
    let mut kept: Vec<KeptRef> = Vec::new();
    let mut rewrite =
        |node: &mut Node<'_>, place: Place, id: Option<String>, from: Option<usize>| {
            if id.is_some() {
                return None;
            }
            for (keyword, is_dynamic_ref) in [("$ref", false), ("$dynamicRef", true)] {
                let Some(reference) = node.reference_mut(keyword) else {
                    continue;
                };
                let unit: Option<usize> = if let Some((declaration, below)) =
                    resources.target(0, reference, is_dynamic_ref)
                {
                    let pointer: String = format!("{}{below}", declaration.pointer);
                    *reference = format!("#{}", pointer_to_fragment(&pointer));
                    Some(declaration.definition)
                } else if is_dynamic_ref && resources.target(0, reference, false).is_some() {
                    kept.push(KeptRef {
                        resource: 0,
                        definition: from,
                        reference: reference.clone(),
                    });
                    None
                } else {
                    pointer_unit(reference, path, by_name)
                };
                match (unit, from) {
                    (Some(unit), None) => entered[unit] = true,
                    (Some(unit), Some(from)) => edges[from].push(unit),
                    (None, _) => {}
                }
            }
            Some(place.resource)
        };
    visit_schemas(version, body, "", true, &mut |node, _, place, id| {
        rewrite(node, place, id, None)
    });
    // The generated definitions are the first units, in this order.
    let objects = definitions.values_mut().filter_map(Schema::as_object_mut);
    for (unit, object) in objects.enumerate() {
        visit_schemas(version, object, "", false, &mut |node, _, place, id| {
            rewrite(node, place, id, Some(unit))
        });
    }
    (entered, edges, kept)
}

/// The definitions that the `kept` refs name a schema in and that the build must enter, beyond
/// those already `entered` (indexed by definition) by a pointer in the body. `edges` lists, for
/// each definition, the definitions its pointers enter.
///
/// With `separate`, a ref in a definition needs the definition it names entered when that is
/// another one, and only when the build enters the definition the ref sits in: from the body,
/// through pointers, or through another such ref. Otherwise entering the definition a ref sits in
/// enters them all, so only a ref in the body needs one, and only when none is entered. Linear in
/// the refs.
fn unentered_targets(
    resources: &Resources,
    kept: &[KeptRef],
    entered: &[bool],
    mut edges: Vec<Vec<usize>>,
    path: &str,
    by_name: &HashMap<&str, usize>,
    separate: bool,
) -> Vec<usize> {
    // Each kept ref with the definition it names a schema in, when it names one by identifier.
    let mut targets: Vec<(Option<usize>, usize)> = Vec::new();
    for kept in kept
        .iter()
        .filter(|kept| separate || kept.definition.is_none())
    {
        if let Some((declaration, _)) = resources.target(kept.resource, &kept.reference, false) {
            let unit: usize = declaration.definition;
            if let Some(from) = kept.definition {
                edges[from].push(unit);
            }
            targets.push((kept.definition, unit));
        } else if let (0, Some(from)) = (kept.resource, kept.definition)
            && let Some(unit) = pointer_unit(&kept.reference, path, by_name)
        {
            // A pointer in a hand-written entry, which stays as written.
            edges[from].push(unit);
        }
    }
    // The definitions the build enters: from the body, then along `edges`.
    let mut reachable: Vec<bool> = entered.to_vec();
    let mut stack: Vec<usize> = (0..entered.len()).filter(|&unit| entered[unit]).collect();
    for &(from, unit) in &targets {
        if from.is_none() && !reachable[unit] {
            reachable[unit] = true;
            stack.push(unit);
        }
    }
    while let Some(from) = stack.pop() {
        for &unit in &edges[from] {
            if !reachable[unit] {
                reachable[unit] = true;
                stack.push(unit);
            }
        }
    }
    let mut needed: Vec<usize> = targets
        .into_iter()
        .filter(|&(from, unit)| {
            from.is_none_or(|from: usize| reachable[from] && from != unit) && !entered[unit]
        })
        .map(|(_, unit)| unit)
        .collect();
    if !separate {
        needed.truncate(usize::from(!entered.contains(&true)));
    }
    needed
}

/// Adds to the root's `$defs` an entry whose own `$defs` holds a pointer to each of the definitions
/// `names` under `path`, by name: the registry resolves them, and so enters the definitions. An
/// entry of nested `$defs` is a type to forward codegen only once a ref names it, so the entry
/// adds no type (an `allOf` of the pointers would be one, merging the definitions).
fn enter(body: &mut JsonSchema, path: &str, names: &[&str]) {
    let pointers: BTreeMap<String, Schema> = names
        .iter()
        .map(|&name: &&str| {
            let pointer: String = format!("{path}/{}", escape_pointer_token(name));
            let reference: Schema = Schema::Object(Box::new(JsonSchema {
                ref_: Some(format!("#{}", pointer_to_fragment(&pointer))),
                ..JsonSchema::default()
            }));
            (name.to_string(), reference)
        })
        .collect();
    let entering: JsonSchema = JsonSchema {
        defs: Some(pointers),
        ..JsonSchema::default()
    };
    let name: String = entering_name(body, path);
    body.defs
        .get_or_insert_with(BTreeMap::new)
        .insert(name, Schema::Object(Box::new(entering)));
}

/// The definition, among those `by_name` names, that the pointer `reference` reaches into below
/// `path`.
fn pointer_unit(reference: &str, path: &str, by_name: &HashMap<&str, usize>) -> Option<usize> {
    let pointer: Cow<'_, str> = fragment_to_pointer(reference.strip_prefix('#')?)?;
    let below: &str = pointer.strip_prefix(path)?.strip_prefix('/')?;
    let token: &str = below.split('/').next().unwrap_or(below);
    by_name
        .get(token.replace("~1", "/").replace("~0", "~").as_str())
        .copied()
}

/// A name for the root `$defs` entry that enters definitions, apart from every name in the root's
/// `$defs` and `definitions` (a converted document merges the two) and from the container of the
/// definitions at `path`.
fn entering_name(body: &JsonSchema, path: &str) -> String {
    let container: Option<&str> = path
        .strip_prefix("/$defs/")
        .or_else(|| path.strip_prefix("/definitions/"))
        .map(|rest: &str| rest.split('/').next().unwrap_or(rest));
    let taken = |name: &str| {
        container
            .is_some_and(|container: &str| container.replace("~1", "/").replace("~0", "~") == name)
            || [body.defs.as_ref(), body.definitions.as_ref()]
                .into_iter()
                .flatten()
                .any(|map| map.contains_key(name))
    };
    let mut name: String = ENTERING_DEFINITION.to_string();
    let mut suffix: usize = 1;
    while taken(&name) {
        suffix += 1;
        name = format!("{ENTERING_DEFINITION}{suffix}");
    }
    name
}

/// Calls `visit` on `schema`, at the JSON Pointer `root`, and on the schemas below it, each with its
/// place and, when it is a resource of its own (the `document_root` never is one), its identifier.
/// `visit` returns the resource of the schema's subschemas, or `None` to skip them.
pub(super) fn visit_schemas(
    version: SpecVersion,
    schema: &mut JsonSchema,
    root: &str,
    document_root: bool,
    visit: &mut impl FnMut(&mut Node<'_>, &Walk<'_>, Place, Option<String>) -> Option<usize>,
) {
    let mut walk: Walk<'_> = Walk {
        root,
        steps: vec![(0, Token::Index(0))],
    };
    let place: Place = Place {
        at: 0,
        version,
        tables: Tables::for_model(Some(version)),
        resource: 0,
        model: true,
    };
    let mut stack: Vec<Pending<'_>> = vec![(Node::Typed(schema), place)];
    while let Some((mut node, parent)) = stack.pop() {
        let is_root: bool = document_root && parent.at == 0;
        let Some(place) = parent.read(&node, is_root) else {
            continue;
        };
        #[cfg(test)]
        super::WORK.with(|work| work.anchor_schemas.update(|steps| steps + 1));
        let id: Option<String> = node
            .resource_id(parent)
            .filter(|_| !is_root)
            .map(str::to_string);
        let Some(resource) = visit(&mut node, &walk, place, id) else {
            continue;
        };
        let place: Place = Place { resource, ..place };
        match node {
            Node::Typed(schema) => push_typed_children(schema, place, &mut walk, &mut stack),
            Node::Raw(Value::Object(map)) => {
                for (key, child) in map.iter_mut() {
                    push_raw(key, child, place, &mut walk, &mut stack);
                }
            }
            Node::Raw(_) => {}
        }
    }
}

/// What [`ids_to_anchors`] carries from one tree to the next.
struct Context<'c> {
    target: TargetDialect,
    /// Whether the walks visit the generator's 2020-12 model, not the converted document.
    model: bool,
    declared: &'c mut Declared,
    /// How many resources the walks have entered, the document's root resource (index 0) included.
    resources: &'c mut usize,
    errors: &'c mut Vec<ReverseCodeGenError>,
}

impl Context<'_> {
    /// [`ids_to_anchors`] for one tree at `root`, in the document's root resource.
    /// `document_root` marks the document's root, whose `$schema` the generator sets itself.
    fn walk(
        &mut self,
        version: SpecVersion,
        tables: Tables,
        node: Node<'_>,
        root: &str,
        document_root: bool,
    ) {
        let mut walk: Walk<'_> = Walk {
            root,
            steps: vec![(0, Token::Index(0))],
        };
        let place: Place = Place {
            at: 0,
            version,
            tables,
            resource: 0,
            model: self.model,
        };
        let mut stack: Vec<Pending<'_>> = vec![(node, place)];
        while let Some((node, parent)) = stack.pop() {
            let at: usize = parent.at;
            let Some(Place {
                version,
                tables,
                model,
                ..
            }) = parent.read(&node, document_root && at == 0)
            else {
                continue;
            };
            let dialect: Dialect = Dialect::for_spec_version(version);
            match node {
                Node::Typed(schema) => {
                    if !split_typed_id(schema, version, model) {
                        self.unrepresentable(&walk, at);
                    }
                    let id: Option<&str> = schema.id.as_deref();
                    let resource: usize =
                        self.resource(id, document_root && at == 0, parent.resource);
                    let anchors: [Option<Cow<'_, str>>; 2] =
                        schema_anchors(version, dialect, id, |key| schema.extensions.get(key));
                    self.declare(anchors, resource, &walk, at);
                    let here: Place = Place {
                        at,
                        version,
                        tables,
                        resource,
                        model,
                    };
                    push_typed_children(schema, here, &mut walk, &mut stack);
                }
                Node::Raw(value) => {
                    let Value::Object(map) = value else {
                        continue;
                    };
                    if !split_raw_id(map, version, model) {
                        self.unrepresentable(&walk, at);
                    }
                    // The enclosing schema's keyword names an embedded resource. Where the document
                    // around it is draft 4, a `$id` is an unknown keyword.
                    let id: Option<&str> = map
                        .get(id_keyword(version))
                        .or_else(|| {
                            let named: bool = model || id_keyword(parent.version) == "$id";
                            map.get("$id").filter(|_| named)
                        })
                        .and_then(Value::as_str);
                    let resource: usize =
                        self.resource(id, document_root && at == 0, parent.resource);
                    let anchors: [Option<Cow<'_, str>>; 2] =
                        schema_anchors(version, dialect, id, |key| map.get(key));
                    self.declare(anchors, resource, &walk, at);
                    let here: Place = Place {
                        at,
                        version,
                        tables,
                        resource,
                        model,
                    };
                    for (key, child) in map.iter_mut() {
                        push_raw(key, child, here, &mut walk, &mut stack);
                    }
                }
            }
        }
    }

    /// The resource a schema with the `$id` `id` sits in: a new one when the `$id` starts one
    /// (except at the document's root, the root resource), else its parent's.
    fn resource(&mut self, id: Option<&str>, document_root: bool, parent: usize) -> usize {
        if document_root || !id.is_some_and(starts_resource) {
            return parent;
        }
        *self.resources += 1;
        *self.resources - 1
    }

    /// Records the `anchors` the schema at `at` declares in `resource`, reporting each that
    /// another schema there already declares.
    fn declare(
        &mut self,
        anchors: [Option<Cow<'_, str>>; 2],
        resource: usize,
        walk: &Walk<'_>,
        at: usize,
    ) {
        for name in anchors.into_iter().flatten() {
            let pointer: String = walk.pointer(at);
            match self.declared.entry((resource, name.to_string())) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(pointer);
                }
                std::collections::hash_map::Entry::Occupied(entry) => {
                    self.errors.push(ReverseCodeGenError::DuplicateAnchor {
                        first: format!("#{}", entry.get()),
                        second: format!("#{pointer}"),
                        anchor: name.to_string(),
                    });
                }
            }
        }
    }

    fn unrepresentable(&mut self, walk: &Walk<'_>, at: usize) {
        self.errors
            .push(ReverseCodeGenError::UnrepresentableKeyword {
                dialect: self.target,
                keyword: "$id".to_string(),
                pointer: walk.pointer(at),
            });
    }
}

/// The plain-name anchors a schema whose identifier is `id` declares in `version`: its
/// `$anchor` and `$dynamicAnchor` from 2019-09, the fragment of `id` before it.
fn schema_anchors<'v>(
    version: SpecVersion,
    dialect: Dialect,
    id: Option<&'v str>,
    get: impl Fn(&str) -> Option<&'v Value>,
) -> [Option<Cow<'v, str>>; 2] {
    if has_anchor(version) {
        declared_anchors(dialect, get).map(|name| name.map(Cow::Borrowed))
    } else {
        [fragment_anchor(id), None]
    }
}

/// The plain-name anchors a schema whose keyword values `get` gives declares in `dialect`: its
/// `$anchor`, and its `$dynamicAnchor` where the dialect has one, once each.
fn declared_anchors<'v>(
    dialect: Dialect,
    get: impl Fn(&str) -> Option<&'v Value>,
) -> [Option<&'v str>; 2] {
    let anchor: Option<&str> = get("$anchor").and_then(Value::as_str);
    let dynamic: Option<&str> = get("$dynamicAnchor")
        .and_then(Value::as_str)
        .filter(|name| dialect.keyword("$dynamicAnchor").is_some() && anchor != Some(*name));
    [anchor, dynamic]
}

/// What becomes of one schema's `$id`.
enum Split {
    /// It has no non-empty fragment: kept as written.
    Keep,
    /// Its fragment cannot become an `$anchor`.
    Unrepresentable,
    /// It becomes `id` (none when it was fragment-only) and the `$anchor` `anchor`.
    Anchor { id: Option<String>, anchor: String },
}

/// How the `$id` `id` of a schema whose `$anchor` is `anchor` is written in `version`. The
/// fragment is percent-decoded first (RFC 3986 §2.1): `#%61` and `#a` name one anchor, and the
/// registry decodes a `$ref`'s fragment before it looks the anchor up, so `#a` and `#%61` refs
/// both reach `"$anchor": "a"`. A malformed escape or bytes that are not UTF-8 name no anchor.
///
/// Before 2019-09, which has no `$anchor`, a `$id` is kept in the converted document and in an
/// embedded resource of that draft: its fragment is the anchor. In the generator's 2020-12
/// `model` of such a target it is split all the same, so the model declares the anchor the
/// converted document does and its `#a` refs resolve; the converter writes the `$anchor` back
/// as the fragment (`dialect.rs`). There the anchor is the one the target reads, whatever its
/// name ([`fragment_anchor`]), and a fragment that declares none, or an `$anchor` of another
/// name beside it (which the converter reports), leaves the `$id` as written.
fn split_id(version: SpecVersion, model: bool, id: Option<&str>, anchor: Option<&Value>) -> Split {
    let Some((resource, fragment)) = id
        .filter(|_| has_anchor(version) || model)
        .and_then(|id| id.split_once('#'))
    else {
        return Split::Keep;
    };
    if fragment.is_empty() {
        return Split::Keep;
    }
    let anchor_id = |name: Cow<'_, str>| Split::Anchor {
        id: (!resource.is_empty()).then(|| resource.to_string()),
        anchor: name.into_owned(),
    };
    if !has_anchor(version) {
        return match fragment_anchor(id) {
            Some(name) if anchor.is_none_or(|anchor| anchor.as_str() == Some(&*name)) => {
                anchor_id(name)
            }
            _ => Split::Keep,
        };
    }
    let Some(name) =
        fragment_to_pointer(fragment).filter(|name| is_anchor_name(version, name) == Some(true))
    else {
        return Split::Unrepresentable;
    };
    if anchor.is_some_and(|anchor| anchor.as_str() != Some(&*name)) {
        return Split::Unrepresentable;
    }
    anchor_id(name)
}

/// Pushes the typed subschemas of `schema` and the raw ones its `extensions` hold.
fn push_typed_children<'a>(
    schema: &'a mut JsonSchema,
    parent: Place,
    walk: &mut Walk<'a>,
    stack: &mut Vec<Pending<'a>>,
) {
    let at: usize = parent.at;
    let mut push = |child: &'a mut Schema, index: usize| {
        if let Some(object) = child.as_object_mut() {
            stack.push((
                Node::Typed(object),
                Place {
                    at: index,
                    ..parent
                },
            ));
        }
    };
    for (keyword, map) in [
        ("$defs", schema.defs.as_mut()),
        ("definitions", schema.definitions.as_mut()),
        ("properties", Some(&mut schema.properties)),
    ] {
        let Some(map) = map else {
            continue;
        };
        let container: usize = walk.child(at, Token::Keyword(keyword));
        for (key, child) in map.iter_mut() {
            let index: usize = walk.child(container, Token::Key(key));
            push(child, index);
        }
    }
    for (keyword, child) in [
        (
            "additionalProperties",
            schema.additional_properties.as_mut(),
        ),
        ("items", schema.items.as_mut()),
    ] {
        if let Some(child) = child {
            let index: usize = walk.child(at, Token::Keyword(keyword));
            push(child, index);
        }
    }
    for (keyword, list) in [
        ("allOf", schema.all_of.as_mut()),
        ("anyOf", schema.any_of.as_mut()),
        ("oneOf", schema.one_of.as_mut()),
    ] {
        let Some(list) = list else {
            continue;
        };
        let container: usize = walk.child(at, Token::Keyword(keyword));
        for (position, child) in list.iter_mut().enumerate() {
            let index: usize = walk.child(container, Token::Index(position));
            push(child, index);
        }
    }
    for (key, child) in &mut schema.extensions {
        push_raw(key, child, parent, walk, stack);
    }
}

/// Pushes the subschemas the raw `keyword: value` of the schema at `parent` holds, per its
/// [`Tables`].
fn push_raw<'a>(
    keyword: &'a str,
    value: &'a mut Value,
    parent: Place,
    walk: &mut Walk<'a>,
    stack: &mut Vec<Pending<'a>>,
) {
    let at: usize = parent.at;
    let Some(position) = parent.tables.position(keyword) else {
        return;
    };
    let place = |index: usize| Place {
        at: index,
        ..parent
    };
    match (position, value) {
        (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
            let container: usize = walk.child(at, Token::Key(keyword));
            for (position, item) in items.iter_mut().enumerate() {
                let index: usize = walk.child(container, Token::Index(position));
                stack.push((Node::Raw(item), place(index)));
            }
        }
        (SubschemaPosition::Map, Value::Object(map)) => {
            let container: usize = walk.child(at, Token::Key(keyword));
            for (key, entry) in map.iter_mut() {
                let index: usize = walk.child(container, Token::Key(key));
                stack.push((Node::Raw(entry), place(index)));
            }
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => {
            let index: usize = walk.child(at, Token::Key(keyword));
            stack.push((Node::Raw(value), place(index)));
        }
        (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::is_anchor_name;
    use crate::json_schema::SpecVersion;

    #[test]
    fn anchor_names_follow_each_drafts_grammar() {
        let names: [&str; 7] = ["a", "a:b", "_a", "1a", "a-b.c", "", "a/b"];
        let expected: Vec<[Option<bool>; 3]> = vec![
            [Some(true), Some(true), None],
            [Some(true), Some(false), None],
            [Some(false), Some(true), None],
            [Some(false), Some(false), None],
            [Some(true), Some(true), None],
            [Some(false), Some(false), None],
            [Some(false), Some(false), None],
        ];
        let actual: Vec<[Option<bool>; 3]> = names
            .iter()
            .map(|name: &&str| {
                [
                    SpecVersion::Draft201909,
                    SpecVersion::Draft202012,
                    SpecVersion::Draft07,
                ]
                .map(|version: SpecVersion| is_anchor_name(version, name))
            })
            .collect();
        assert_eq!(expected, actual);
    }
}
