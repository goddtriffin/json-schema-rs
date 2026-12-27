//! Rewriting the same-document `$ref`s of a document built as 2020-12 so they resolve once the
//! dialect conversion (see [`super::dialect`]) has renamed the keywords along their pointers.
//! `$dynamicRef` and `$recursiveRef` first resolve like `$ref`, so "`$ref`" here means all
//! three ([`REFERENCE_KEYWORDS`]).
//!
//! The conversion moves schemas: `$defs` entries into `definitions` (draft 4 to 7), `prefixItems`
//! into `items` and `items` into `additionalItems` (draft 4 to 2019-09), and `dependentSchemas` /
//! `dependentRequired` entries into `dependencies` (draft 4 to 7, under an `allOf` when a property
//! has several), and `const` becomes `enum/0`, or `allOf/i/enum/0` beside a non-empty `enum`
//! (draft 4 and `OpenAPI` 3.0). `OpenAPI` 3.0 also splits a schema of several types into an
//! `anyOf` of one copy per type, so a pointer into it names the first copy, `anyOf/0`. A `$ref`
//! whose JSON Pointer passes through one of them names the schema where the unconverted document
//! holds it.
//! Before the conversion, each such pointer is followed through that
//! document, each embedded resource (see [`Source::of`]) read in the draft its `$schema` names (one
//! kept as written moves nothing), from the root of the resource it names: the ref's own schema
//! resource for a fragment-only ref, else the resource of this document its base URI resolves to (a
//! ref to another document is kept as written), and every token is mapped by what it is there: a
//! keyword of the schema it is read in, an entry name or an index. So a property named `$defs` or
//! `items` is never renamed. The pointer is percent-decoded and split into tokens first, and
//! written back with [`pointer_to_fragment`] only when a token changed. Tokens past the point where
//! the pointer stops resolving are kept as written. A pointer through a keyword the target lacks is
//! still mapped by its source position: the conversion reports that keyword as
//! [`super::ReverseCodeGenError::UnrepresentableKeyword`], so no document is produced.

use super::REFERENCE_KEYWORDS;
use super::dialect::{
    Source, const_joins_all_of, document_data, entered_data, holds_list, splits_types,
    subschema_position, written_as,
};
use super::resource_uri::{
    Placed, depth_within, place, placeholder_bases, placeholder_depth, starts_resource,
};
use super::settings::TargetDialect;
use super::unknown_keywords::{RefPointers, data_schema_depth, is_opaque, tokens_of, value_in};
use super::upgrade::{inert_original, is_model_schema_content};
use crate::json_pointer::{decode_token, fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::registry::has_id_in_effect;
use crate::json_schema::{Dialect, SubschemaPosition};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;

/// Keywords the conversion renames, or under which it moves schemas: only a pointer holding one
/// of these as a token, or an inert key ([`inert_original`]), can change. Each is written
/// without `~` or `%`, so a raw token equals its decoded form.
const MOVED: &[&str] = &[
    "$defs",
    "const",
    "dependencies",
    "dependentRequired",
    "dependentSchemas",
    "items",
    "prefixItems",
];

/// The 2020-12 document a conversion reads refs against: the root body and the definitions the
/// generator places under `path`, each still in 2020-12 form.
struct Document<'d> {
    target: TargetDialect,
    /// The target's own keyword table (`definitions`, `additionalItems`, `dependencies`).
    target_table: Option<Dialect>,
    /// Whether the target moves `$defs` into `definitions` and the dependent keywords into
    /// `dependencies` (draft 4 to 7).
    renames_containers: bool,
    /// The JSON Pointer tokens of the definitions path, decoded.
    path: Vec<String>,
    /// The JSON Pointer tokens of where the model holds the definitions, which its refs name.
    model_path: Vec<String>,
    root: &'d Value,
    definitions: &'d [(String, Value)],
    /// Whether each value [`Document::follow`] met inside an unknown keyword is a schema by its
    /// content: many refs may pass through one, and the check reads all its keys.
    schemas_by_content: RefCell<HashMap<ReadAs, bool>>,
}

/// A value, by its address, and the dialect it is read in.
type ReadAs = (*const Map<String, Value>, Dialect);

/// Where the next token of a pointer is read.
#[derive(Clone, Copy)]
enum Role {
    /// A schema: the token is one of its keywords.
    Schema,
    /// An object of named schemas (`properties`, `$defs`): the token is an entry name.
    Entries,
    /// An array of schemas (`allOf`, `prefixItems`): the token is an index.
    List,
    /// A value inside a keyword the schema's dialect does not define: a schema when its
    /// content says so ([`is_model_schema_content`]), else a container whose token is an entry name
    /// or an index (see [`super::unknown_keywords`]).
    Unknown,
    /// Any other value: the rest of the pointer is kept as written.
    Value,
}

/// An unknown keyword [`Document::collect`] left, to enter once every ref is known, or a data
/// keyword, a value inside which a ref may name.
struct Deferred<'d> {
    piece: Option<usize>,
    value: &'d Value,
    /// The JSON Pointer, within its piece, of the schema that holds the keyword.
    holder: String,
    keyword: &'d str,
    resource: usize,
    source: Source,
}

/// Where [`Document::collect_from`] starts.
struct Start<'d> {
    piece: Option<usize>,
    value: &'d Value,
    /// The JSON Pointer of `value` within its piece.
    location: String,
    resource: usize,
    source: Source,
    /// Whether `value` lies in an entered unknown keyword or a value a ref names in a data
    /// keyword, where unknown keywords are walked at once.
    in_unknown: bool,
    /// Whether `value` is a schema (else, in an entered unknown keyword, to be classified).
    schema: bool,
}

/// The base a fragment-only `$ref` resolves against: the document root, which holds the
/// generated definitions too, or the root of a nested schema resource.
#[derive(Clone, Copy)]
enum Base<'d> {
    Document,
    Resource(&'d Value),
}

/// One step of a walk to a schema: its parent's entry and its token.
#[derive(Clone, Copy)]
enum Step<'d> {
    Key(&'d str),
    Index(usize),
}

/// The schemas `value`, the value of the keyword `key` at `position`, holds, each with its step
/// from the value (`None` when the value is the schema itself).
fn subschemas_of<'d>(
    key: &str,
    position: SubschemaPosition,
    value: &'d Value,
) -> Vec<(Option<Step<'d>>, &'d Value)> {
    match value {
        Value::Array(items) if holds_list(key, position) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (Some(Step::Index(index)), item))
            .collect(),
        Value::Object(entries) if position == SubschemaPosition::Map => entries
            .iter()
            .map(|(name, entry)| (Some(Step::Key(name)), entry))
            .collect(),
        Value::Object(_) if position != SubschemaPosition::Array => vec![(None, value)],
        _ => Vec::new(),
    }
}

/// A schema resource of the document: the document itself (always the first) or one embedded
/// in it.
struct Resource<'d> {
    /// The resource it is embedded in, `None` for the document.
    parent: Option<usize>,
    /// Its `$id` (or, in draft 4, `id`), `None` for a document root without one.
    id: Option<&'d str>,
    /// The piece that holds it, and the JSON Pointer of its root within that piece.
    piece: Option<usize>,
    location: String,
    /// Where a fragment of a ref to it is read.
    base: Base<'d>,
    /// The dialect its root is written in.
    source: Source,
}

/// A ref with a base URI, mapped once every resource of the document is known.
struct Pending<'d> {
    piece: Option<usize>,
    location: String,
    /// The reference keyword ([`REFERENCE_KEYWORDS`]).
    keyword: &'static str,
    /// The resource the ref is written in, whose URI it resolves against.
    resource: usize,
    /// The part before `#`.
    uri: &'d str,
    /// The part after `#`.
    fragment: &'d str,
}

/// What a walk over the document found.
struct Walk<'d> {
    resources: Vec<Resource<'d>>,
    pending: Vec<Pending<'d>>,
    rewrites: Vec<Rewrite>,
    deferred: Vec<Deferred<'d>>,
    /// The opaque keywords outside every entered value ([`is_opaque`]): each one's piece, the JSON
    /// Pointer, within it, of the schema that holds the keyword, and its name.
    opaque: Vec<(Option<usize>, String, &'d str)>,
    /// The data keywords whose value may hold a schema a ref names (an object, or an array that
    /// holds one or another array), numbered as `refs` numbers them once registered.
    data: Vec<Deferred<'d>>,
    /// The refs found before any unknown keyword is entered, each with the resource it is written
    /// in. They are matched only once there is a keyword to enter: most documents have none.
    unadded: Vec<(&'d str, usize)>,
    /// The refs of the schemas walked outside unknown keywords, and of those inside the ones
    /// entered. None until [`Document::enter_unknown_keywords`] starts; from then on it knows
    /// every resource in `resources`, by the same number.
    refs: Option<RefPointers>,
    /// Each fragment-only ref's mapping, by the resource it is read in and its fragment: a
    /// document repeats refs to the same definition, and the mapping reads only the
    /// unchanged document.
    mapped: HashMap<(usize, &'d str), Option<String>>,
}

/// A reference to write: `(piece, location, keyword, new reference)`.
type Rewrite = (Option<usize>, String, &'static str, String);

/// Rewrites every `$ref` in `root` and `definitions` (placed under the JSON Pointer `path`, as
/// `(name, schema)`, sorted by name) that names a schema of this document by a pointer through
/// a keyword the conversion to `target` renames or moves: a fragment-only ref, or one whose base
/// URI resolves to a resource of this document (the root or a nested `$id`), whose URI part is
/// kept. A no-op for targets that move nothing (2020-12 and `OpenAPI` 3.1, which keep the
/// names); `OpenAPI` 3.0 moves only `const` (it reports the other keywords).
pub(super) fn convert_ref_tails(
    target: TargetDialect,
    path: &str,
    root: &mut Value,
    definitions: &mut [(String, Value)],
) {
    let renames_containers: bool = matches!(
        target,
        TargetDialect::Draft04 | TargetDialect::Draft06 | TargetDialect::Draft07
    );
    if !renames_containers
        && !matches!(
            target,
            TargetDialect::Draft201909 | TargetDialect::OpenApi30
        )
    {
        return;
    }
    debug_assert!(
        definitions.is_sorted_by(|a, b| a.0 < b.0),
        "the generated definitions are sorted by name"
    );
    let model_path: Vec<String> = tokens_of(super::model_definitions_path(target, path));
    let path: Vec<String> = tokens_of(path);
    // Found against the unchanged document first, written after: a ref names a schema where
    // the 2020-12 document holds it, whichever refs are rewritten before it.
    let rewrites: Vec<Rewrite> = {
        let document: Document<'_> = Document {
            target,
            target_table: target.spec_version().map(Dialect::for_spec_version),
            renames_containers,
            path,
            model_path,
            root,
            definitions,
            schemas_by_content: RefCell::default(),
        };
        let mut walk: Walk<'_> = Walk {
            resources: vec![Resource {
                parent: None,
                id: None,
                piece: None,
                location: String::new(),
                base: Base::Document,
                source: Source::model(),
            }],
            pending: Vec::new(),
            rewrites: Vec::new(),
            deferred: Vec::new(),
            opaque: Vec::new(),
            data: Vec::new(),
            unadded: Vec::new(),
            refs: None,
            mapped: HashMap::new(),
        };
        document.collect(None, root, &mut walk);
        for (index, (_, schema)) in definitions.iter().enumerate() {
            document.collect(Some(index), schema, &mut walk);
        }
        document.enter_unknown_keywords(&mut walk);
        document.map_pending(&mut walk);
        walk.rewrites
    };
    for (piece, location, keyword, reference) in rewrites {
        let value: &mut Value = match piece {
            None => &mut *root,
            Some(index) => &mut definitions[index].1,
        };
        if let Some(Value::Object(map)) = value.pointer_mut(&location) {
            map.insert(keyword.to_string(), Value::String(reference));
        }
    }
}

/// The `$id` (or, in draft 4, `id`) with which the schema `map`, written in `source`,
/// starts a schema resource of its own in `target`: one that is not fragment-only. At
/// an embedded resource's root, `enclosing` (the source around it) reads the identifier,
/// as [`Source::of`] does. A value `in_data` is as the document holds it
/// ([`Source::in_data`]).
pub(super) fn resource_id(
    target: TargetDialect,
    map: &Map<String, Value>,
    (source, enclosing): (Source, Option<Source>),
    in_data: bool,
) -> Option<&str> {
    let dialect: Dialect = if in_data {
        source.in_data(target)
    } else {
        source.dialect
    };
    // An embedded resource is named by the enclosing draft's id keyword (2020-12 core
    // §9.3), and a draft-4 `$id` declares nothing; the model names a resource by `$id`,
    // which a draft-4 target reads as `id`.
    let keywords: &[&str] = match enclosing {
        Some(enclosing) => &[enclosing.dialect.id_keyword()],
        None if source.is_model() && !in_data && target == TargetDialect::Draft04 => &["$id", "id"],
        None if source.is_model() && !in_data => &["$id"],
        // Before 2019-09 a `$ref` beside the identifier hides it.
        None if !has_id_in_effect(map, dialect) => &[],
        None => &[dialect.id_keyword()],
    };
    keywords.iter().find_map(|keyword: &&str| {
        map.get(*keyword)
            .and_then(Value::as_str)
            .filter(|id: &&str| starts_resource(id))
    })
}

impl<'d> Document<'d> {
    /// Records in `walk` the resources of `piece` (the root body for `None`, else that
    /// definition), every fragment-only ref there that the conversion would leave dangling,
    /// with its new form, every ref with a base URI whose pointer may move, and every unknown
    /// keyword to enter once every ref is known.
    fn collect(&self, index: Option<usize>, piece: &'d Value, walk: &mut Walk<'d>) {
        let start: Start<'d> = Start {
            piece: index,
            value: piece,
            location: String::new(),
            resource: 0,
            source: Source::model(),
            in_unknown: false,
            schema: true,
        };
        self.collect_from(start, walk);
    }

    /// Walks the unknown keywords [`Document::collect`] left that a ref may reach (see
    /// [`super::unknown_keywords`]), and the values refs name inside data keywords, as the
    /// registry reads them: it reads a ref's target as a schema whatever holds it.
    fn enter_unknown_keywords(&self, walk: &mut Walk<'d>) {
        if walk.deferred.is_empty() && walk.data.is_empty() {
            return;
        }
        let deferred: Vec<Deferred<'d>> = std::mem::take(&mut walk.deferred);
        let pieces = std::iter::once(self.root).chain(self.definitions.iter().map(|(_, d)| d));
        let mut refs: RefPointers = RefPointers::new(depth_within(pieces), walk.resources[0].id);
        // A resource comes after the one it is embedded in.
        for resource in &walk.resources {
            if let (Some(parent), Some(id)) = (resource.parent, resource.id) {
                let location: Vec<String> = self.model_tokens(resource.piece, &resource.location);
                refs.add_resource(parent, id, location);
            }
        }
        for (reference, resource) in std::mem::take(&mut walk.unadded) {
            refs.add(reference, resource);
        }
        for (piece, holder, keyword) in std::mem::take(&mut walk.opaque) {
            refs.add_opaque(self.model_tokens(piece, &holder), keyword.to_string());
        }
        for keyword in &deferred {
            refs.add_keyword(
                self.model_tokens(keyword.piece, &keyword.holder),
                keyword.keyword.to_string(),
            );
        }
        // Data keywords found from here on are registered as they are found.
        for keyword in &walk.data {
            refs.add_data_keyword(
                self.model_tokens(keyword.piece, &keyword.holder),
                keyword.keyword.to_string(),
            );
        }
        walk.refs = Some(refs);
        // Walking an entered keyword or a named value adds its refs, which may enter or name
        // more.
        while let Some(refs) = &mut walk.refs {
            let start: Start<'d> = if let Some(id) = refs.next_entered() {
                let keyword: &Deferred<'d> = &deferred[id];
                Start {
                    piece: keyword.piece,
                    value: keyword.value,
                    location: format!(
                        "{}/{}",
                        keyword.holder,
                        super::escape_pointer_token(keyword.keyword)
                    ),
                    resource: keyword.resource,
                    source: keyword.source,
                    in_unknown: true,
                    schema: false,
                }
            } else if let Some((id, rest)) =
                refs.next_data_target(|id: usize, tokens: &[String]| {
                    let keyword: &Deferred<'d> = &walk.data[id];
                    data_schema_depth(keyword.keyword, keyword.value, tokens, |object| {
                        has_id_in_effect(object, keyword.source.in_data(self.target))
                    })
                })
            {
                let keyword: &Deferred<'d> = &walk.data[id];
                let Some(value) = value_in(keyword.value, &rest).filter(|value| value.is_object())
                else {
                    continue;
                };
                let mut location: String = format!(
                    "{}/{}",
                    keyword.holder,
                    super::escape_pointer_token(keyword.keyword)
                );
                for token in &rest {
                    location.push('/');
                    location.push_str(&super::escape_pointer_token(token));
                }
                Start {
                    piece: keyword.piece,
                    value,
                    location,
                    resource: keyword.resource,
                    source: keyword.source,
                    in_unknown: true,
                    schema: true,
                }
            } else {
                break;
            };
            self.collect_from(start, walk);
        }
    }

    /// [`Document::collect`] from `start`. Inside an entered unknown keyword, an object is a
    /// schema when its content says so, else its values are classified the same way.
    fn collect_from(&self, start: Start<'d>, walk: &mut Walk<'d>) {
        let Start {
            piece: index,
            value: top,
            location: prefix,
            resource,
            source,
            in_unknown,
            schema,
        } = start;
        let document_root: bool = index.is_none() && !in_unknown;
        let in_data: bool = in_unknown && schema;
        let mut steps: Vec<(usize, Step<'d>)> = vec![(0, Step::Index(0))];
        let mut stack: Vec<(&'d Value, usize, usize, Source, bool)> =
            vec![(top, 0, resource, source, !schema)];
        let here = |steps: &[(usize, Step<'d>)], at: usize| -> String {
            format!("{prefix}{}", location(steps, at))
        };
        while let Some((value, at, resource, source, classify)) = stack.pop() {
            if classify
                && !value
                    .as_object()
                    .is_some_and(|map| is_model_schema_content(self.target, map, source.dialect))
            {
                for (step, child) in container_children(value) {
                    steps.push((at, step));
                    stack.push((child, steps.len() - 1, resource, source, true));
                }
                continue;
            }
            let Value::Object(map) = value else {
                continue;
            };
            let (source, enclosing): (Source, Option<Source>) = match (at != 0 || !document_root)
                .then(|| Source::of(self.target, map, source.dialect))
                .flatten()
            {
                Some(own) => (own, Some(source)),
                None => (source, None),
            };
            let resource: usize = match resource_id(self.target, map, (source, enclosing), in_data)
            {
                // The document root's own `$id` names the document: its refs still reach the
                // generated definitions.
                Some(id) if at == 0 && document_root => {
                    walk.resources[0].id = Some(id);
                    0
                }
                Some(id) => {
                    let location: String = here(&steps, at);
                    if let Some(refs) = &mut walk.refs {
                        refs.add_resource(resource, id, self.model_tokens(index, &location));
                    }
                    walk.resources.push(Resource {
                        parent: Some(resource),
                        id: Some(id),
                        piece: index,
                        location,
                        base: Base::Resource(value),
                        source,
                    });
                    walk.resources.len() - 1
                }
                None => resource,
            };
            self.collect_refs(map, index, resource, walk, || here(&steps, at));
            for (key, child) in map {
                let Some(position) = position(source, self.target_table, key) else {
                    let data: bool = self.is_data(in_unknown, source, key);
                    let kept: bool = is_kept(data, child);
                    if kept && !data && in_unknown {
                        steps.push((at, Step::Key(key)));
                        stack.push((child, steps.len() - 1, resource, source, true));
                    } else if kept {
                        let keyword: Deferred<'d> = Deferred {
                            piece: index,
                            value: child,
                            holder: here(&steps, at),
                            keyword: key,
                            resource,
                            source,
                        };
                        self.defer(keyword, data, walk);
                    }
                    continue;
                };
                if !in_unknown && is_opaque(key, source.dialect) {
                    walk.opaque.push((index, here(&steps, at), key));
                }
                let keyword: usize = steps.len();
                steps.push((at, Step::Key(key)));
                for (step, schema) in subschemas_of(key, position, child) {
                    let at: usize = step.map_or(keyword, |step: Step<'d>| {
                        steps.push((keyword, step));
                        steps.len() - 1
                    });
                    stack.push((schema, at, resource, source, false));
                }
            }
        }
    }

    /// Whether `key`, a keyword of a schema written in `source` that holds no subschemas, holds
    /// data: as read inside an entered unknown keyword or a named value when `in_unknown`
    /// ([`entered_data`]), else as the document reads it ([`Document::defines`]).
    fn is_data(&self, in_unknown: bool, source: Source, key: &str) -> bool {
        if in_unknown {
            entered_data(self.target, source, key)
        } else {
            self.defines(source, key)
        }
    }

    /// Records `keyword` in `walk`: a data keyword when `data` (registered at once when unknown
    /// keywords are already being entered, see [`Document::enter_unknown_keywords`]), else an
    /// unknown keyword to enter once every ref is known.
    fn defer(&self, keyword: Deferred<'d>, data: bool, walk: &mut Walk<'d>) {
        if !data {
            walk.deferred.push(keyword);
            return;
        }
        if let Some(refs) = &mut walk.refs {
            refs.add_data_keyword(
                self.model_tokens(keyword.piece, &keyword.holder),
                keyword.keyword.to_owned(),
            );
        }
        walk.data.push(keyword);
    }

    /// The refs (any of [`REFERENCE_KEYWORDS`]) of the schema `map` in `resource`, at the
    /// location `here` gives: a local fragment is mapped now, any other is left pending.
    fn collect_refs(
        &self,
        map: &'d Map<String, Value>,
        index: Option<usize>,
        resource: usize,
        walk: &mut Walk<'d>,
        here: impl Fn() -> String,
    ) {
        for keyword in REFERENCE_KEYWORDS {
            let Some(Value::String(reference)) = map.get(keyword) else {
                continue;
            };
            match &mut walk.refs {
                Some(refs) => refs.add(reference, resource),
                None => walk.unadded.push((reference, resource)),
            }
            match reference.split_once('#') {
                Some(("", fragment)) => {
                    let base: &Resource<'d> = &walk.resources[resource];
                    let mapped: &Option<String> = walk
                        .mapped
                        .entry((resource, fragment))
                        .or_insert_with(|| self.map_fragment(base.base, base.source, fragment));
                    if let Some(mapped) = mapped {
                        walk.rewrites.push((index, here(), keyword, mapped.clone()));
                    }
                }
                Some((uri, fragment)) if may_move(self.target, fragment) => {
                    walk.pending.push(Pending {
                        piece: index,
                        location: here(),
                        keyword,
                        resource,
                        uri,
                        fragment,
                    });
                }
                _ => {}
            }
        }
    }

    /// The JSON Pointer tokens, in the model, of `location` in the piece `index` (the body, or
    /// a definition).
    fn model_tokens(&self, index: Option<usize>, location: &str) -> Vec<String> {
        let mut tokens: Vec<String> = match index {
            None => Vec::new(),
            Some(index) => {
                let mut tokens: Vec<String> = self.model_path.clone();
                tokens.push(self.definitions[index].0.clone());
                tokens
            }
        };
        tokens.extend(tokens_of(location));
        tokens
    }

    /// Whether the document reads `key`, a keyword of a schema written in `source` that holds
    /// no subschemas, as data ([`document_data`]).
    fn defines(&self, source: Source, key: &str) -> bool {
        document_data(self.target, self.target_table, source, key)
    }

    /// Maps each ref with a base URI in `walk` that resolves to a resource of this document,
    /// reading its fragment from that resource like a fragment-only ref there. Each resource's
    /// URI is resolved under the two placeholder document bases (see [`placeholder_bases`]), and
    /// a ref counts as naming a resource only when it does under both: it then does not depend
    /// on where the document is loaded from. Any other ref names another document and is kept, but for
    /// its inert keys.
    fn map_pending(&self, walk: &mut Walk<'d>) {
        if walk.pending.is_empty() {
            return;
        }
        let mut nesting: Vec<usize> = Vec::with_capacity(walk.resources.len());
        for resource in &walk.resources {
            nesting.push(
                resource
                    .parent
                    .map_or(0, |parent: usize| nesting[parent] + 1),
            );
        }
        let ids = walk
            .resources
            .iter()
            .filter_map(|resource: &Resource<'d>| resource.id)
            .chain(walk.pending.iter().map(|pending: &Pending<'d>| pending.uri));
        let depth: usize = placeholder_depth(ids, nesting.iter().copied().max().unwrap_or(0) + 1);
        let bases: Placed = placeholder_bases(depth);
        // A resource comes after the one it is embedded in.
        let mut placed: Vec<Option<Placed>> = Vec::with_capacity(walk.resources.len());
        for resource in &walk.resources {
            let parent: Option<&Placed> = match resource.parent {
                None => Some(&bases),
                Some(parent) => placed[parent].as_ref(),
            };
            let here: Option<Placed> = match (parent, resource.id) {
                (Some(parent), Some(id)) => place(parent, id).ok(),
                (Some(parent), None) => Some(parent.clone()),
                (None, _) => None,
            };
            placed.push(here);
        }
        let mut by_uri: HashMap<[&str; 2], usize> = HashMap::new();
        for (index, uris) in placed.iter().enumerate() {
            if let Some([a, b]) = uris {
                by_uri.entry([a.as_str(), b.as_str()]).or_insert(index);
            }
        }
        for pending in &walk.pending {
            let target: Option<usize> = placed[pending.resource]
                .as_ref()
                .and_then(|from: &Placed| place(from, pending.uri).ok())
                .and_then(|[a, b]: Placed| by_uri.get(&[a.as_str(), b.as_str()]).copied());
            let mapped: Option<String> = match target {
                Some(target) => {
                    let resource: &Resource<'d> = &walk.resources[target];
                    self.map_fragment(resource.base, resource.source, pending.fragment)
                }
                None => self.map_tokens(pending.fragment, |tokens: &[String]| {
                    self.without_inert_keys(tokens.to_vec())
                }),
            };
            if let Some(mapped) = mapped {
                walk.rewrites.push((
                    pending.piece,
                    pending.location.clone(),
                    pending.keyword,
                    format!("{}{mapped}", pending.uri),
                ));
            }
        }
    }

    /// The fragment `fragment` of a ref to `base`, whose root is written in `source`, as it
    /// reads after the conversion, with its `#`: `None` when it stays as written (it is not a
    /// JSON Pointer, or no token changes).
    fn map_fragment(&self, base: Base<'d>, source: Source, fragment: &str) -> Option<String> {
        self.map_tokens(fragment, |tokens: &[String]| {
            self.without_inert_keys(self.follow(base, source, tokens))
        })
    }

    /// `tokens` with every inert key as the keyword it stands for. The model alone holds inert
    /// keys, so the document gets none, not even in a ref that names nothing the conversion finds.
    fn without_inert_keys(&self, tokens: Vec<String>) -> Vec<String> {
        tokens
            .into_iter()
            .map(|token: String| match inert_original(self.target, &token) {
                Some(keyword) => keyword.to_string(),
                None => token,
            })
            .collect()
    }

    /// The fragment `fragment` with the tokens of its JSON Pointer as `map` writes them, with its
    /// `#`: `None` when it is no JSON Pointer or no token changes.
    fn map_tokens(
        &self,
        fragment: &str,
        map: impl FnOnce(&[String]) -> Vec<String>,
    ) -> Option<String> {
        if !may_move(self.target, fragment) {
            return None;
        }
        let pointer: std::borrow::Cow<'_, str> = fragment_to_pointer(fragment)?;
        let raw: &str = pointer.strip_prefix('/')?;
        let tokens: Vec<String> = raw
            .split('/')
            .map(decode_token)
            .collect::<Result<Vec<String>, _>>()
            .ok()?;
        let mapped: Vec<String> = map(&tokens);
        if mapped == tokens {
            return None;
        }
        let mut converted: String = String::new();
        for token in &mapped {
            converted.push('/');
            converted.push_str(&super::escape_pointer_token(token));
        }
        Some(format!("#{}", pointer_to_fragment(&converted)))
    }

    /// The tokens of the pointer `tokens`, read from `base` (written in `source`), as they read
    /// after the conversion. An embedded resource along the way is read in the draft its
    /// `$schema` names (see [`Source::of`]).
    fn follow(&self, base: Base<'d>, mut source: Source, tokens: &[String]) -> Vec<String> {
        let mut mapped: Vec<String> = Vec::with_capacity(tokens.len() + 2);
        let (mut node, mut at, mut at_document_root): (Option<&'d Value>, usize, bool) = match base
        {
            Base::Resource(resource) => (Some(resource), 0, false),
            Base::Document => {
                let depth: usize = self.path.len();
                match tokens
                    .get(depth)
                    .filter(|_| tokens[..depth] == self.path[..])
                    .and_then(|name: &String| self.generated(name))
                {
                    Some(definition) => {
                        mapped.extend_from_slice(&tokens[..=depth]);
                        (Some(definition), depth + 1, false)
                    }
                    None => (Some(self.root), 0, true),
                }
            }
        };
        let mut role: Role = Role::Schema;
        while at < tokens.len() {
            let Some(current) = node else {
                break;
            };
            let token: &String = &tokens[at];
            if let (Role::Unknown, Value::Object(map)) = (role, current)
                && *self
                    .schemas_by_content
                    .borrow_mut()
                    .entry((std::ptr::from_ref(map), source.dialect))
                    .or_insert_with(|| {
                        #[cfg(test)]
                        super::WORK
                            .with(|work| work.content_keys_read.update(|keys| keys + map.len()));
                        is_model_schema_content(self.target, map, source.dialect)
                    })
            {
                role = Role::Schema;
            }
            match (role, current) {
                (Role::Schema, Value::Object(map)) => {
                    if !at_document_root {
                        source = Source::of(self.target, map, source.dialect).unwrap_or(source);
                    }
                    // `OpenAPI` 3.0 splits a schema of several types into an `anyOf` of
                    // copies, one per type: the first holds what the pointer names.
                    if self.target == TargetDialect::OpenApi30
                        && !source.as_written(self.target)
                        && splits_types(map)
                    {
                        mapped.extend(["anyOf".to_string(), "0".to_string()]);
                    }
                    let step: Mapped<'d> =
                        self.schema_step(map, source, &tokens[at..], at_document_root);
                    mapped.extend(step.tokens);
                    at += step.consumed;
                    node = step.node;
                    role = step.role;
                }
                (Role::Entries, Value::Object(entries)) => {
                    mapped.push(token.clone());
                    node = entries.get(token);
                    role = Role::Schema;
                    at += 1;
                }
                (Role::Unknown, Value::Object(entries)) => {
                    mapped.push(token.clone());
                    node = entries.get(token);
                    at += 1;
                }
                (Role::Unknown, Value::Array(items)) => {
                    mapped.push(token.clone());
                    node = token
                        .parse::<usize>()
                        .ok()
                        .and_then(|index: usize| items.get(index));
                    at += 1;
                }
                (Role::List, Value::Array(items)) => {
                    mapped.push(token.clone());
                    node = token
                        .parse::<usize>()
                        .ok()
                        .and_then(|index: usize| items.get(index));
                    role = Role::Schema;
                    at += 1;
                }
                _ => break,
            }
            at_document_root = false;
        }
        mapped.extend_from_slice(&tokens[at.min(tokens.len())..]);
        mapped
    }

    /// The first tokens of `rest` (at least one), read in the schema `map` (written in
    /// `source`), as they read after the conversion. Only the keywords `source` defines move,
    /// and none in a schema the target reads as written. `at_document_root` marks the document
    /// root, whose definitions container also holds the generated definitions.
    fn schema_step(
        &self,
        map: &'d Map<String, Value>,
        source: Source,
        rest: &[String],
        at_document_root: bool,
    ) -> Mapped<'d> {
        let token: &str = rest[0].as_str();
        let name: Option<&String> = rest.get(1);
        let converts: bool = !source.as_written(self.target);
        let moves =
            |keyword: &str| -> bool { converts && source.dialect.keyword(keyword).is_some() };
        match token {
            "$defs" | "definitions" if converts => {
                let renames: bool = self.renames_containers && moves("$defs");
                self.container_step(map, token, name, at_document_root, renames)
            }
            // The converter rewrites `prefixItems` for the targets this runs for (or reports
            // it, and writes no document).
            "prefixItems" if moves("prefixItems") => {
                Mapped::one("items", map.get(token), Role::List)
            }
            // `const` is a one-value `enum` on draft 4 and `OpenAPI` 3.0, last in the `allOf`
            // beside an `enum` (see [`super::dialect`]).
            "const"
                if moves("const")
                    && written_as("const", source.dialect, self.target.spec_version())
                        == "enum" =>
            {
                let mut tokens: Vec<String> = Vec::with_capacity(4);
                if const_joins_all_of(map) {
                    let index: usize = map
                        .get("allOf")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    tokens.extend(["allOf".to_string(), index.to_string()]);
                }
                tokens.extend(["enum".to_string(), "0".to_string()]);
                Mapped {
                    tokens,
                    consumed: 1,
                    node: map.get(token),
                    role: Role::Value,
                }
            }
            // A keyword the model holds inert is written back as the unknown keyword it was.
            _ if converts && source.is_model() && inert_original(self.target, token).is_some() => {
                let keyword: &str = inert_original(self.target, token).unwrap_or(token);
                Mapped::one(keyword, map.get(token), Role::Unknown)
            }
            "items" if moves("prefixItems") && map.contains_key("prefixItems") => {
                Mapped::one("additionalItems", map.get(token), Role::Schema)
            }
            "dependencies" | "dependentRequired" | "dependentSchemas"
                if self.renames_containers
                    && moves("dependentSchemas")
                    && merges_dependencies(map) =>
            {
                dependency_step(map, token, name)
            }
            _ => {
                let child: Option<&'d Value> = map.get(token);
                let role: Role = match position(source, self.target_table, token) {
                    _ if matches!(child, Some(Value::Array(_))) && token == "items" => Role::List,
                    Some(SubschemaPosition::Single) => Role::Schema,
                    Some(SubschemaPosition::Map) => Role::Entries,
                    Some(SubschemaPosition::Array) => Role::List,
                    Some(SubschemaPosition::SingleOrArray) => {
                        if matches!(child, Some(Value::Array(_))) {
                            Role::List
                        } else {
                            Role::Schema
                        }
                    }
                    None if self.defines(source, token) => Role::Value,
                    None => Role::Unknown,
                };
                Mapped::one(token, child, role)
            }
        }
    }

    /// The step through the definitions container `token` (`$defs` or `definitions`) of `map`
    /// and its entry `name`. When `renames` (draft 4 to 7, from a source with `$defs`),
    /// `$defs` is called `definitions`, whether or not `map` holds it (unless the two
    /// containers collide, which the conversion reports), and the document root's
    /// `definitions` also holds the generated definitions when they go there.
    fn container_step(
        &self,
        map: &'d Map<String, Value>,
        token: &str,
        name: Option<&String>,
        at_document_root: bool,
        renames: bool,
    ) -> Mapped<'d> {
        let defs: Option<&'d Value> = map.get("$defs");
        let definitions: Option<&'d Value> = map.get("definitions");
        let moved: bool = renames
            && match (definitions, defs) {
                (Some(Value::Object(existing)), Some(Value::Object(defs))) => {
                    defs.keys().all(|key: &String| !existing.contains_key(key))
                }
                (Some(_), Some(_)) => false,
                _ => true,
            };
        let container: &str = if token == "$defs" && moved {
            "definitions"
        } else {
            token
        };
        let Some(name) = name else {
            return Mapped::one(container, map.get(token), Role::Entries);
        };
        let generated: Option<&'d Value> =
            (at_document_root && self.renames_containers && self.path == ["definitions"])
                .then(|| self.generated(name))
                .flatten();
        let entry = |container: Option<&'d Value>| -> Option<&'d Value> {
            container?.as_object()?.get(name.as_str())
        };
        let found: Option<(&str, &'d Value)> = if token == "definitions" {
            entry(definitions)
                .or_else(|| moved.then(|| entry(defs)).flatten())
                .or(generated)
                .map(|schema: &'d Value| ("definitions", schema))
        } else {
            entry(defs)
                .map(|schema: &'d Value| (container, schema))
                .or_else(|| generated.map(|schema: &'d Value| ("definitions", schema)))
        };
        match found {
            Some((container, schema)) => Mapped {
                tokens: vec![container.to_string(), name.clone()],
                consumed: 2,
                node: Some(schema),
                role: Role::Schema,
            },
            None => Mapped {
                tokens: vec![container.to_string(), name.clone()],
                consumed: 2,
                node: None,
                role: Role::Value,
            },
        }
    }

    /// The generated definition `name`, found by binary search: the definitions are sorted by
    /// name, and a document may hold many of them.
    fn generated(&self, name: &str) -> Option<&'d Value> {
        self.definitions
            .binary_search_by(|(entry, _)| entry.as_str().cmp(name))
            .ok()
            .map(|index: usize| &self.definitions[index].1)
    }
}

/// Where `key` holds subschemas for either reader of a schema written in `source`: see
/// [`subschema_position`].
fn position(source: Source, target_table: Option<Dialect>, key: &str) -> Option<SubschemaPosition> {
    subschema_position(key, source.dialect, target_table)
}

/// Whether a walk that enters what refs name keeps `value`, the value of a keyword that holds no
/// subschemas: a data keyword's (`data`) when a ref may name a schema inside it (an object, or an
/// array that holds one or another array), an unknown keyword's when it may hold schemas (an
/// object or an array).
pub(super) fn is_kept(data: bool, value: &Value) -> bool {
    match value {
        Value::Object(_) => true,
        Value::Array(items) => {
            !data
                || items
                    .iter()
                    .any(|item: &Value| matches!(item, Value::Object(_) | Value::Array(_)))
        }
        _ => false,
    }
}

/// Whether the URI fragment `fragment` is a JSON Pointer holding a token the conversion for
/// `target` may rename or move under. On `OpenAPI` 3.0 that is any pointer: a schema of several
/// types anywhere along it moves into an `anyOf` branch.
fn may_move(target: TargetDialect, fragment: &str) -> bool {
    fragment_to_pointer(fragment).is_some_and(|pointer| {
        pointer.starts_with('/')
            && (target == TargetDialect::OpenApi30
                || pointer.split('/').any(|token: &str| {
                    MOVED.contains(&token) || inert_original(target, token).is_some()
                }))
    })
}

/// Tokens of a pointer read in one schema, as they read after the conversion.
struct Mapped<'d> {
    tokens: Vec<String>,
    /// How many tokens of the pointer they stand for.
    consumed: usize,
    /// The value the tokens name, `None` when the pointer stops resolving there.
    node: Option<&'d Value>,
    /// How the value reads the next token.
    role: Role,
}

impl<'d> Mapped<'d> {
    fn one(token: &str, node: Option<&'d Value>, role: Role) -> Self {
        Mapped {
            tokens: vec![token.to_string()],
            consumed: 1,
            node,
            role,
        }
    }
}

/// Whether the conversion merges `map`'s dependent keywords into `dependencies`: one of them is
/// present and none of the three is malformed (which the conversion reports instead).
fn merges_dependencies(map: &Map<String, Value>) -> bool {
    (map.contains_key("dependentRequired") || map.contains_key("dependentSchemas"))
        && ["dependencies", "dependentRequired", "dependentSchemas"]
            .iter()
            .all(|keyword: &&str| map.get(*keyword).is_none_or(Value::is_object))
}

/// The step through `map`'s dependency keyword `token` and its property `name`, in a schema
/// whose dependent keywords the conversion merges: the property's entries, from
/// `dependencies`, `dependentRequired` and `dependentSchemas` in that order, become
/// `dependencies/<name>`, or its `allOf` (a property-name list there as `{"required": [...]}`)
/// when there are several.
fn dependency_step<'d>(
    map: &'d Map<String, Value>,
    token: &str,
    name: Option<&String>,
) -> Mapped<'d> {
    let Some(name) = name else {
        return Mapped::one("dependencies", None, Role::Value);
    };
    let entries: Vec<(&str, &'d Value)> = ["dependencies", "dependentRequired", "dependentSchemas"]
        .into_iter()
        .filter_map(|keyword: &str| {
            map.get(keyword)?
                .as_object()?
                .get(name.as_str())
                .map(|entry: &'d Value| (keyword, entry))
        })
        .collect();
    let mut tokens: Vec<String> = vec!["dependencies".to_string(), name.clone()];
    let Some(position) = entries.iter().position(|(keyword, _)| *keyword == token) else {
        return Mapped {
            tokens,
            consumed: 2,
            node: None,
            role: Role::Value,
        };
    };
    let entry: &'d Value = entries[position].1;
    if entries.len() > 1 {
        tokens.push("allOf".to_string());
        tokens.push(position.to_string());
        if entry.is_array() {
            tokens.push("required".to_string());
        }
    }
    Mapped {
        tokens,
        consumed: 2,
        node: Some(entry),
        role: if entry.is_array() {
            Role::Value
        } else {
            Role::Schema
        },
    }
}

/// The RFC 6901 JSON Pointer of the step `at`.
fn location(steps: &[(usize, Step<'_>)], at: usize) -> String {
    let mut tokens: Vec<Step<'_>> = Vec::new();
    let mut current: usize = at;
    while current != 0 {
        let (parent, step): (usize, Step<'_>) = steps[current];
        tokens.push(step);
        current = parent;
    }
    let mut pointer: String = String::new();
    for step in tokens.into_iter().rev() {
        pointer.push('/');
        match step {
            Step::Key(key) => pointer.push_str(&super::escape_pointer_token(key)),
            Step::Index(index) => pointer.push_str(&index.to_string()),
        }
    }
    pointer
}

/// The entries of a container inside an entered unknown keyword that may hold a schema (an
/// object or array): an object's values by key, an array's by index.
fn container_children(value: &Value) -> Vec<(Step<'_>, &Value)> {
    let children: Vec<(Step<'_>, &Value)> = match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, child)| (Step::Key(key), child))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(position, child)| (Step::Index(position), child))
            .collect(),
        _ => Vec::new(),
    };
    children
        .into_iter()
        .filter(|(_, child)| matches!(child, Value::Object(_) | Value::Array(_)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::convert_ref_tails;
    use crate::reverse_code_gen::WORK;
    use crate::reverse_code_gen::settings::TargetDialect;
    use serde_json::{Value, json};

    /// `root` after the pre-pass for `target`, with no generated definitions.
    fn mapped(target: TargetDialect, root: Value) -> Value {
        let mut root: Value = root;
        convert_ref_tails(
            target,
            target.default_definitions_path(),
            &mut root,
            &mut [],
        );
        root
    }

    /// The `$ref` of the property `r` once `root` (which holds it) is mapped for `target`.
    fn mapped_ref(target: TargetDialect, root: Value) -> Value {
        mapped(target, root)["properties"]["r"]["$ref"].clone()
    }

    #[test]
    fn a_ref_through_an_unknown_keyword_names_definitions_on_draft_07() {
        let expected: Value = json!("#/x-defs/R/definitions/S");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({
                "x-defs": {"R": {"$defs": {"S": {"type": "string"}}}},
                "properties": {"r": {"$ref": "#/x-defs/R/$defs/S"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_a_container_under_an_unknown_keyword_names_items_on_draft_07() {
        let expected: Value = json!("#/x-defs/list/0/items/0");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({
                "x-defs": {"list": [{"prefixItems": [{"type": "string"}]}]},
                "properties": {"r": {"$ref": "#/x-defs/list/0/prefixItems/0"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// `#/x-defs/R` holding `{"$ref": "#/$defs/S"}`, entered by the property `r` when `reached`.
    fn ref_under_unknown_keyword(reached: bool) -> Value {
        let mut root: Value = json!({
            "$defs": {"S": {"type": "string"}},
            "x-defs": {"R": {"$ref": "#/$defs/S"}},
            "properties": {"r": {"type": "string"}}
        });
        if reached {
            root["properties"]["r"] = json!({"$ref": "#/x-defs/R"});
        }
        root
    }

    #[test]
    fn a_ref_in_an_unknown_keyword_a_ref_enters_names_definitions_on_draft_07() {
        let expected: Value = json!("#/definitions/S");
        let actual: Value =
            mapped(TargetDialect::Draft07, ref_under_unknown_keyword(true))["x-defs"]["R"]["$ref"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_an_unknown_keyword_no_ref_enters_is_kept_on_draft_07() {
        let expected: Value = json!("#/$defs/S");
        let actual: Value =
            mapped(TargetDialect::Draft07, ref_under_unknown_keyword(false))["x-defs"]["R"]["$ref"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_data_is_kept_on_draft_07() {
        let expected: Value = json!("#/properties/p/default/$defs/S");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({
                "properties": {
                    "p": {"default": {"$defs": {"S": 1}}},
                    "r": {"$ref": "#/properties/p/default/$defs/S"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_nested_defs_names_definitions_on_draft_07() {
        let expected: Value = json!("#/properties/x/definitions/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"$defs": {"Y": true}},
                "r": {"$ref": "#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_nested_defs_keeps_it_on_2019_09() {
        let expected: Value = json!("#/properties/x/$defs/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft201909,
            json!({"properties": {
                "x": {"$defs": {"Y": true}},
                "r": {"$ref": "#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_nested_defs_keeps_it_on_2020_12() {
        let expected: Value = json!("#/properties/x/$defs/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft202012,
            json!({"properties": {
                "x": {"$defs": {"Y": true}},
                "r": {"$ref": "#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_nested_defs_keeps_it_on_openapi_3_0() {
        let expected: Value = json!("#/properties/x/$defs/Y");
        let actual: Value = mapped_ref(
            TargetDialect::OpenApi30,
            json!({"properties": {
                "x": {"$defs": {"Y": true}},
                "r": {"$ref": "#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    /// `OpenAPI` 3.0 splits a schema of several types into an `anyOf` of one branch per type,
    /// each a copy of its other keywords: a ref into it names branch 0.
    #[test]
    fn a_ref_into_a_schema_of_several_types_names_its_first_branch_on_openapi_3_0() {
        let expected: Vec<Value> = vec![
            json!("#/properties/g/anyOf/0/enum/0"),
            json!("#/properties/g/anyOf/0/properties/x"),
            json!("#/properties/n/anyOf/0/allOf/1/enum/0"),
            json!("#/properties/n/anyOf/0/enum/1"),
            json!("#/properties/g/anyOf/0/properties/x/anyOf/0/items"),
            json!("#/properties/g"),
            json!("#/properties/one/properties/x"),
        ];
        let pointers: [&str; 7] = [
            "#/properties/g/const",
            "#/properties/g/properties/x",
            "#/properties/n/const",
            "#/properties/n/enum/1",
            "#/properties/g/properties/x/items",
            "#/properties/g",
            "#/properties/one/properties/x",
        ];
        let actual: Vec<Value> = pointers
            .iter()
            .map(|pointer: &&str| {
                mapped_ref(
                    TargetDialect::OpenApi30,
                    json!({"properties": {
                        "g": {
                            "type": ["string", "number"],
                            "const": 1,
                            "properties": {"x": {"type": ["array", "null", "object"], "items": true}}
                        },
                        "n": {
                            "type": ["string", "null", "integer"],
                            "const": 1,
                            "enum": [1, 2],
                            "allOf": [true]
                        },
                        "one": {"type": ["string", "null"], "properties": {"x": true}},
                        "r": {"$ref": pointer}
                    }}),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The split names branch 0 in a generated definition and at the document root too.
    #[test]
    fn a_ref_into_a_split_definition_or_root_names_its_first_branch_on_openapi_3_0() {
        let expected: Vec<Value> = vec![
            json!("#/components/schemas/G/anyOf/0/enum/0"),
            json!("#/anyOf/0/properties/x"),
        ];
        let actual: Vec<Value> = vec![
            mapped_ref_with(
                TargetDialect::OpenApi30,
                json!({"properties": {"r": {"$ref": "#/components/schemas/G/const"}}}),
                vec![(
                    "G".to_string(),
                    json!({"type": ["string", "number"], "const": 1}),
                )],
            ),
            mapped_ref(
                TargetDialect::OpenApi30,
                json!({
                    "type": ["object", "string"],
                    "properties": {"x": true, "r": {"$ref": "#/properties/x"}}
                }),
            ),
        ];
        assert_eq!(expected, actual);
    }

    /// Other targets keep a `type` array: a ref into the schema is unchanged.
    #[test]
    fn a_ref_into_a_schema_of_several_types_is_unchanged_on_draft_07() {
        let expected: Value = json!("#/properties/g/properties/x");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "g": {"type": ["string", "number"], "properties": {"x": true}},
                "r": {"$ref": "#/properties/g/properties/x"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_prefix_item_names_items_on_draft_06() {
        let expected: Value = json!("#/properties/x/items/1");
        let actual: Value = mapped_ref(
            TargetDialect::Draft06,
            json!({"properties": {
                "x": {"prefixItems": [true, {"type": "string"}]},
                "r": {"$ref": "#/properties/x/prefixItems/1"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_items_beside_prefix_items_names_additional_items_on_draft_07() {
        let expected: Value = json!("#/properties/x/additionalItems");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"prefixItems": [true], "items": {"type": "string"}},
                "r": {"$ref": "#/properties/x/items"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_items_without_prefix_items_keeps_items_on_draft_07() {
        let expected: Value = json!("#/properties/x/items");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"items": {"type": "string"}},
                "r": {"$ref": "#/properties/x/items"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_named_defs_is_not_renamed_on_draft_07() {
        let expected: Value = json!("#/properties/$defs/properties/prefixItems");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "$defs": {"properties": {"prefixItems": true}},
                "r": {"$ref": "#/properties/$defs/properties/prefixItems"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_defs_entry_named_items_is_not_renamed_on_draft_07() {
        let expected: Value = json!("#/definitions/items");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({
                "$defs": {"items": true},
                "prefixItems": [true],
                "properties": {"r": {"$ref": "#/$defs/items"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_defs_colliding_with_definitions_is_kept_on_draft_07() {
        let expected: Value = json!("#/properties/x/$defs/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"$defs": {"Y": true}, "definitions": {"Y": false}},
                "r": {"$ref": "#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_defs_disjoint_from_definitions_is_renamed_on_draft_07() {
        let expected: Value = json!("#/properties/x/definitions/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"$defs": {"Y": true}, "definitions": {"Z": false}},
                "r": {"$ref": "#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_single_dependent_schema_names_its_dependencies_entry_on_draft_07() {
        let expected: Value = json!("#/properties/x/dependencies/p/properties/q");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"dependentSchemas": {"p": {"properties": {"q": true}}}},
                "r": {"$ref": "#/properties/x/dependentSchemas/p/properties/q"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependent_schema_beside_an_existing_dependency_names_its_all_of_branch_on_draft_07() {
        let expected: Value = json!("#/properties/x/dependencies/p/allOf/1");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {
                    "dependencies": {"p": ["q"]},
                    "dependentSchemas": {"p": {"type": "object"}}
                },
                "r": {"$ref": "#/properties/x/dependentSchemas/p"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_existing_dependency_beside_a_dependent_schema_names_its_all_of_branch_on_draft_07() {
        let expected: Value = json!("#/properties/x/dependencies/p/allOf/0");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {
                    "dependencies": {"p": {"type": "object"}},
                    "dependentSchemas": {"p": {"type": "object"}}
                },
                "r": {"$ref": "#/properties/x/dependencies/p"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependent_schema_keeps_its_keyword_on_2019_09() {
        let expected: Value = json!("#/properties/x/dependentSchemas/p");
        let actual: Value = mapped_ref(
            TargetDialect::Draft201909,
            json!({"properties": {
                "x": {"dependentSchemas": {"p": {"type": "object"}}},
                "r": {"$ref": "#/properties/x/dependentSchemas/p"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_inside_a_nested_resource_is_read_from_that_resource_on_draft_07() {
        let expected: Value = json!("#/properties/t/additionalItems");
        let actual: Value = mapped(
            TargetDialect::Draft07,
            json!({"properties": {
                "t": {"items": true},
                "n": {
                    "$id": "https://example.com/n.json",
                    "properties": {
                        "t": {"prefixItems": [true], "items": true},
                        "r": {"$ref": "#/properties/t/items"}
                    }
                }
            }}),
        )["properties"]["n"]["properties"]["r"]["$ref"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_id_starts_a_resource() {
        let expected: Value = json!("#/properties/t/additionalItems");
        let actual: Value = mapped(
            TargetDialect::Draft04,
            json!({"properties": {
                "t": {"items": true},
                "n": {
                    "id": "https://example.com/n.json",
                    "properties": {
                        "t": {"prefixItems": [true], "items": true},
                        "r": {"$ref": "#/properties/t/items"}
                    }
                }
            }}),
        )["properties"]["n"]["properties"]["r"]["$ref"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_only_id_does_not_start_a_resource_on_draft_07() {
        let expected: Value = json!("#/properties/t/additionalItems");
        let actual: Value = mapped(
            TargetDialect::Draft07,
            json!({"properties": {
                "t": {"prefixItems": [true], "items": true},
                "n": {
                    "$id": "#n",
                    "properties": {
                        "t": {"items": true},
                        "r": {"$ref": "#/properties/t/items"}
                    }
                }
            }}),
        )["properties"]["n"]["properties"]["r"]["$ref"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// The `$ref` of the property `r` once `root` (which holds it) and the generated
    /// definitions `definitions` (under the target's default path) are mapped for `target`.
    fn mapped_ref_with(
        target: TargetDialect,
        root: Value,
        definitions: Vec<(String, Value)>,
    ) -> Value {
        let mut root: Value = root;
        let mut definitions: Vec<(String, Value)> = definitions;
        convert_ref_tails(
            target,
            target.default_definitions_path(),
            &mut root,
            &mut definitions,
        );
        root["properties"]["r"]["$ref"].clone()
    }

    /// The `$ref` of the property `r` of the nested resource `n` once `root` is mapped.
    fn mapped_nested_ref(target: TargetDialect, root: Value) -> Value {
        mapped(target, root)["properties"]["n"]["properties"]["r"]["$ref"].clone()
    }

    #[test]
    fn a_root_id_keeps_the_generated_definitions_in_reach_on_draft_07() {
        let expected: Value = json!("#/definitions/G/items/0");
        let actual: Value = mapped_ref_with(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "properties": {"r": {"$ref": "#/definitions/G/prefixItems/0"}}
            }),
            vec![("G".to_string(), json!({"prefixItems": [true]}))],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_id_keeps_the_generated_definitions_in_reach_on_2019_09() {
        let expected: Value = json!("#/$defs/G/items/0");
        let actual: Value = mapped_ref_with(
            TargetDialect::Draft201909,
            json!({
                "$id": "https://example.com/root.json",
                "properties": {"r": {"$ref": "#/$defs/G/prefixItems/0"}}
            }),
            vec![("G".to_string(), json!({"prefixItems": [true]}))],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_draft_04_id_keeps_the_generated_definitions_in_reach() {
        let expected: Value = json!("#/definitions/G/properties/x/definitions/Y");
        let actual: Value = mapped_ref_with(
            TargetDialect::Draft04,
            json!({
                "id": "https://example.com/root.json",
                "properties": {"r": {"$ref": "#/definitions/G/properties/x/$defs/Y"}}
            }),
            vec![(
                "G".to_string(),
                json!({"properties": {"x": {"$defs": {"Y": true}}}}),
            )],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_id_keeps_its_own_defs_mapped_on_draft_06() {
        let expected: Value = json!("#/definitions/X/properties/x/definitions/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft06,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"X": {"properties": {"x": {"$defs": {"Y": true}}}}},
                "properties": {"r": {"$ref": "#/$defs/X/properties/x/$defs/Y"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_generated_definition_with_an_id_is_a_resource_of_its_own_on_draft_07() {
        let expected: Value = json!("#/properties/t/additionalItems");
        let mut root: Value = json!({"$id": "https://example.com/root.json"});
        let mut definitions: Vec<(String, Value)> = vec![(
            "G".to_string(),
            json!({
                "$id": "g.json",
                "properties": {
                    "t": {"prefixItems": [true], "items": true},
                    "r": {"$ref": "#/properties/t/items"}
                }
            }),
        )];
        convert_ref_tails(
            TargetDialect::Draft07,
            "/definitions",
            &mut root,
            &mut definitions,
        );
        let actual: Value = definitions[0].1["properties"]["r"]["$ref"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_absolute_ref_to_the_root_from_a_nested_resource_is_mapped_on_draft_07() {
        let expected: Value = json!("https://example.com/root.json#/definitions/H/items/0");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"H": {"prefixItems": [true]}},
                "properties": {"n": {
                    "$id": "https://example.com/n.json",
                    "properties": {
                        "r": {"$ref": "https://example.com/root.json#/$defs/H/prefixItems/0"}
                    }
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_relative_ref_to_the_root_from_a_nested_resource_is_mapped_on_draft_07() {
        let expected: Value = json!("root.json#/definitions/H");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"H": true},
                "properties": {"n": {
                    "$id": "n.json",
                    "properties": {"r": {"$ref": "root.json#/$defs/H"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_to_the_root_reaches_the_generated_definitions_on_2019_09() {
        let expected: Value = json!("https://example.com/root.json#/$defs/G/items/0");
        let actual: Value = mapped_ref_with(
            TargetDialect::Draft201909,
            json!({
                "$id": "https://example.com/root.json",
                "properties": {
                    "r": {"$ref": "https://example.com/root.json#/$defs/G/prefixItems/0"}
                }
            }),
            vec![("G".to_string(), json!({"prefixItems": [true]}))],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_to_a_nested_resource_reads_that_resource_on_draft_07() {
        let expected: Value = json!("https://example.com/n.json#/properties/t/additionalItems");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "t": {"items": true},
                "n": {
                    "$id": "https://example.com/n.json",
                    "properties": {"t": {"prefixItems": [true], "items": true}}
                },
                "r": {"$ref": "https://example.com/n.json#/properties/t/items"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_from_one_nested_resource_to_another_is_mapped_on_draft_06() {
        let expected: Value = json!("m.json#/definitions/Y");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft06,
            json!({
                "$id": "https://example.com/dir/root.json",
                "properties": {
                    "m": {"$id": "m.json", "$defs": {"Y": true}},
                    "n": {"$id": "n.json", "properties": {"r": {"$ref": "m.json#/$defs/Y"}}}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_between_nested_resources_resolves_without_a_root_id_on_draft_07() {
        let expected: Value = json!("m.json#/definitions/Y");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "m": {"$id": "m.json", "$defs": {"Y": true}},
                "n": {"$id": "n.json", "properties": {"r": {"$ref": "m.json#/$defs/Y"}}}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_nested_resource_by_its_draft_04_id_is_mapped() {
        let expected: Value = json!("n.json#/properties/t/items/0");
        let actual: Value = mapped_ref(
            TargetDialect::Draft04,
            json!({
                "id": "https://example.com/root.json",
                "properties": {
                    "n": {"id": "n.json", "properties": {"t": {"prefixItems": [true]}}},
                    "r": {"$ref": "n.json#/properties/t/prefixItems/0"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_and_a_percent_encoded_fragment_is_re_encoded_on_draft_07() {
        let expected: Value = json!("root.json#/definitions/a%20b");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"a b": true},
                "properties": {"n": {
                    "$id": "n.json",
                    "properties": {"r": {"$ref": "root.json#/%24defs/a%20b"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_differently_spelled_base_uri_to_the_root_is_mapped_on_draft_07() {
        let expected: Value = json!("HTTPS://EXAMPLE.COM/./root.json#/definitions/H");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"H": true},
                "properties": {"n": {
                    "$id": "n.json",
                    "properties": {"r": {"$ref": "HTTPS://EXAMPLE.COM/./root.json#/$defs/H"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_naming_the_root_by_a_guessed_base_uri_is_kept_without_a_root_id_on_draft_07() {
        let expected: Value = json!("root.json#/$defs/H");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({
                "$defs": {"H": true},
                "properties": {"r": {"$ref": "root.json#/$defs/H"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_another_document_is_kept_beside_a_root_id_on_draft_07() {
        let expected: Value = json!("https://example.com/other.json#/$defs/H");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"H": true},
                "properties": {"r": {"$ref": "https://example.com/other.json#/$defs/H"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_and_an_anchor_fragment_is_kept_on_draft_07() {
        let expected: Value = json!("root.json#defs");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "properties": {"n": {
                    "$id": "n.json",
                    "properties": {"r": {"$ref": "root.json#defs"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_to_the_root_keeps_it_on_2020_12() {
        let expected: Value = json!("root.json#/$defs/H/prefixItems/0");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft202012,
            json!({
                "$id": "https://example.com/root.json",
                "$defs": {"H": {"prefixItems": [true]}},
                "properties": {"n": {
                    "$id": "n.json",
                    "properties": {"r": {"$ref": "root.json#/$defs/H/prefixItems/0"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_into_a_nested_resource_beside_the_root_reads_the_root_on_draft_07() {
        let expected: Value = json!("root.json#/properties/t/items");
        let actual: Value = mapped_nested_ref(
            TargetDialect::Draft07,
            json!({
                "$id": "https://example.com/root.json",
                "properties": {
                    "t": {"items": true},
                    "n": {
                        "$id": "n.json",
                        "properties": {
                            "t": {"prefixItems": [true], "items": true},
                            "r": {"$ref": "root.json#/properties/t/items"}
                        }
                    }
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_base_uri_is_kept_on_draft_07() {
        let expected: Value = json!("other.json#/properties/x/$defs/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"$defs": {"Y": true}},
                "r": {"$ref": "other.json#/properties/x/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_tail_is_decoded_then_re_encoded_on_draft_07() {
        let expected: Value = json!("#/properties/a%20b/definitions/Y%25");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "a b": {"$defs": {"Y%": true}},
                "r": {"$ref": "#/properties/a%20b/%24defs/Y%25"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_escaped_token_keeps_its_escape_on_draft_07() {
        let expected: Value = json!("#/properties/a~1b/definitions/c~0d");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "a/b": {"$defs": {"c~d": true}},
                "r": {"$ref": "#/properties/a~1b/$defs/c~0d"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_that_moves_nothing_is_kept_as_written_on_draft_07() {
        let expected: Value = json!("#/properties/%78");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {"x": true, "r": {"$ref": "#/properties/%78"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dangling_tail_keeps_its_tokens_and_renames_the_defs_by_position_on_draft_07() {
        let expected: Value = json!("#/properties/x/definitions/Missing/prefixItems/0");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"$defs": {"Y": true}},
                "r": {"$ref": "#/properties/x/$defs/Missing/prefixItems/0"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_tail_through_a_keyword_the_target_lacks_is_mapped_by_its_2020_12_position_on_draft_07() {
        let expected: Value = json!("#/properties/x/unevaluatedProperties/definitions/Y");
        let actual: Value = mapped_ref(
            TargetDialect::Draft07,
            json!({"properties": {
                "x": {"unevaluatedProperties": {"$defs": {"Y": true}}},
                "r": {"$ref": "#/properties/x/unevaluatedProperties/$defs/Y"}
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_generated_definition_under_a_custom_path_is_followed_into_it() {
        let expected: Value = json!("#/x/G/properties/a/definitions/Y");
        let mut root: Value = json!({"properties": {"r": {"$ref": "#/x/G/properties/a/$defs/Y"}}});
        let mut definitions: Vec<(String, Value)> = vec![(
            "G".to_string(),
            json!({"properties": {"a": {"$defs": {"Y": true}}}}),
        )];
        convert_ref_tails(TargetDialect::Draft07, "/x", &mut root, &mut definitions);
        let actual: Value = root["properties"]["r"]["$ref"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn many_refs_through_one_unknown_keyword_read_its_keys_once() {
        const COUNT: usize = 100;
        let names: Vec<String> = (0..COUNT).map(|index: usize| format!("u{index}")).collect();
        let held: serde_json::Map<String, Value> = names
            .iter()
            .map(|name: &String| (name.clone(), json!({"type": "string"})))
            .collect();
        let properties: serde_json::Map<String, Value> = names
            .iter()
            .map(|name: &String| {
                (
                    name.clone(),
                    json!({"$ref": format!("#/$defs/I/x-u/{name}")}),
                )
            })
            .collect();
        WORK.with(|work| work.content_keys_read.set(0));
        mapped(
            TargetDialect::Draft07,
            json!({"$defs": {"I": {"x-u": held}}, "properties": properties}),
        );
        let expected: usize = COUNT;
        let actual: usize = WORK.with(|work| work.content_keys_read.get());
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_into_each_of_many_generated_definitions_are_all_mapped_on_draft_07() {
        const COUNT: usize = 50_000;
        let names: Vec<String> = (0..COUNT)
            .map(|index: usize| format!("D{index:05}"))
            .collect();
        let expected: Vec<Value> = names
            .iter()
            .map(|name: &String| json!(format!("#/definitions/{name}/items/0")))
            .collect();
        let properties: serde_json::Map<String, Value> = names
            .iter()
            .map(|name: &String| {
                (
                    name.clone(),
                    json!({"$ref": format!("#/definitions/{name}/prefixItems/0")}),
                )
            })
            .collect();
        let mut root: Value = json!({"properties": properties});
        let mut definitions: Vec<(String, Value)> = names
            .iter()
            .map(|name: &String| (name.clone(), json!({"prefixItems": [true]})))
            .collect();
        convert_ref_tails(
            TargetDialect::Draft07,
            "/definitions",
            &mut root,
            &mut definitions,
        );
        let actual: Vec<Value> = names
            .iter()
            .map(|name: &String| root["properties"][name]["$ref"].clone())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_inside_a_generated_definition_is_mapped() {
        let expected: Value = json!("#/definitions/G/properties/a/items/0");
        let mut root: Value = json!({});
        let mut definitions: Vec<(String, Value)> = vec![(
            "G".to_string(),
            json!({"properties": {
                "a": {"prefixItems": [true]},
                "r": {"$ref": "#/definitions/G/properties/a/prefixItems/0"}
            }}),
        )];
        convert_ref_tails(
            TargetDialect::Draft07,
            "/definitions",
            &mut root,
            &mut definitions,
        );
        let actual: Value = definitions[0].1["properties"]["r"]["$ref"].clone();
        assert_eq!(expected, actual);
    }
}
