//! One embedded schema resource per URI.
//!
//! A hand-written schema that [`super::SchemaGenerator::inline_subschema`] embeds can hold a
//! schema resource (a subschema with its own `$id`) that another embedded schema holds too: the
//! same resource on its own and nested in another standalone, nested in two standalones, or
//! inlined both in the document and in a derived resource. Each copy declares the same URI, and
//! a document may not hold two resources with one URI (2020-12 core §8.2.1; the registry's
//! `DuplicateId`).
//!
//! So, once the document is laid out, every copy but the first becomes a `$ref` to the `$id` it
//! declared, as written (without its fragment). The ref resolves against the same base URI the
//! `$id` did, so it names the same URI, now the one copy kept: instances validate the same. A
//! `$ref` that reaches into a copy that is gone by JSON Pointer (`#/properties/r/properties/x`)
//! is rewritten to reach the same place through the resource's URI
//! (`https://example.com/r.json#/properties/x`).
//!
//! Two schemas that declare one URI but differ (their `$id` spelling aside) are no copies: that
//! is a [`ReverseCodeGenError::DuplicateResourceId`] naming both by JSON Pointer.
//!
//! URIs are compared under the two placeholder document bases of [`super::resource_uri`], so two
//! relative `$id`s name one resource only when they do wherever the document is loaded from.

use super::anchors::{Node, Place, Walk, typed_id, visit_schemas};
use super::error::ReverseCodeGenError;
use super::escape_pointer_token;
use super::resource_uri::{Placed, parent_segments, place, placeholder_bases, reference};
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::registry::parse_uri;
use crate::json_schema::{JsonSchema, Schema, SpecVersion};
use fluent_uri::IriRef;
use serde_json::Value;
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A schema resource of the document: its root, or a subschema with its own `$id`.
struct Occurrence {
    /// The resource it is embedded in (itself for the document's root resource).
    parent: usize,
    /// Its `$id` as written (empty for a document root without one).
    id: String,
    /// Its JSON Pointer in the model.
    pointer: String,
    /// The tree it is in: 0 for the body, one more than the definition's position for a
    /// definition's.
    tree: usize,
}

/// What becomes of a resource.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// It stays where it is.
    Stays,
    /// It is a copy of the resource at this index, and becomes a `$ref` to it.
    Replaced(usize),
    /// It sits inside a copy that is replaced, so it goes with it.
    Gone,
}

/// The `$id` of a resource without its fragment: the `$ref` that names it from where it was
/// declared.
fn without_fragment(id: &str) -> &str {
    id.split_once('#').map_or(id, |(uri, _)| uri)
}

/// What can be told of the URI an `$id` names wherever it is embedded.
enum IdKey {
    /// An absolute `$id`: its URI in normal form, and that URI's last path segment.
    Absolute { uri: String, segment: String },
    /// A relative `$id` with a path: the last path segment of the URI it names under every base
    /// (empty when that URI ends in `/`).
    Relative(String),
    /// A relative `$id` with neither a path nor an authority (`?q`): it names its base's last
    /// segment, which may be any.
    AnySegment,
}

/// The [`IdKey`] of the resource `$id` `id`.
fn id_key(id: &str) -> IdKey {
    let uri: &str = without_fragment(id);
    if let Ok(parsed) = parse_uri(uri) {
        let segment: String = last_segment(parsed.path().as_str()).to_string();
        return IdKey::Absolute {
            uri: parsed.as_str().to_string(),
            segment,
        };
    }
    let Ok(reference) = IriRef::parse(uri) else {
        // Not a URI reference: the registry reports it, and no other `$id` names its URI.
        return IdKey::Absolute {
            uri: uri.to_string(),
            segment: String::new(),
        };
    };
    let path: &str = reference.path().as_str();
    if path.is_empty() && reference.authority().is_none() {
        return IdKey::AnySegment;
    }
    let segment: &str = last_segment(path);
    let dots: String = segment.to_ascii_lowercase().replace("%2e", ".");
    // A last `.` or `..` resolves to a directory: the URI ends in `/` (RFC 3986 §5.2.4).
    IdKey::Relative(if dots == "." || dots == ".." {
        String::new()
    } else {
        segment.to_string()
    })
}

/// The last segment of the URI path `path`.
fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The resource `$id`s of the hand-written schemas a generator embeds, grouped so that two `$id`s
/// that may name one URI wherever each is embedded are told apart from those that never do. An
/// absolute `$id` names one URI everywhere. A relative one names a URI with its own last path
/// segment, under a base that depends on where it is embedded, so it may name the URI of any
/// `$id` with that segment. Resolving against a base only changes the segments before the last
/// one, so `$id`s with different last segments never name one URI.
#[derive(Debug, Default)]
pub(super) struct HandWrittenIds {
    /// How many times each absolute URI occurs.
    absolute: HashMap<String, usize>,
    /// How many absolute `$id`s end in each last path segment.
    absolute_segments: HashMap<String, usize>,
    /// How many relative `$id`s end in each last path segment.
    relative_segments: HashMap<String, usize>,
    /// How many relative `$id`s have no path ([`IdKey::AnySegment`]).
    any_segment: usize,
    /// How many `$id`s there are.
    len: usize,
}

impl HandWrittenIds {
    /// Records the resource `$id`s of `schema`, its own included, read in `version`'s model.
    pub(super) fn add_resources(&mut self, version: Option<SpecVersion>, schema: &mut JsonSchema) {
        visit_schemas(
            version.unwrap_or(SpecVersion::Draft202012),
            schema,
            "",
            false,
            &mut |_, _, place: Place, id: Option<String>| {
                if let Some(id) = id {
                    self.add(&id);
                }
                Some(place.resource)
            },
        );
    }

    /// Records the resource `$id` `id`.
    fn add(&mut self, id: &str) {
        self.len += 1;
        match id_key(id) {
            IdKey::Absolute { uri, segment } => {
                *self.absolute.entry(uri).or_default() += 1;
                *self.absolute_segments.entry(segment).or_default() += 1;
            }
            IdKey::Relative(segment) => *self.relative_segments.entry(segment).or_default() += 1,
            IdKey::AnySegment => self.any_segment += 1,
        }
    }

    /// How many resource `$id`s there are.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Whether another recorded `$id` may name the URI the recorded `$id` `id` names.
    pub(super) fn may_repeat(&self, id: &str) -> bool {
        let count = |counts: &HashMap<String, usize>, key: &str| -> usize {
            counts.get(key).copied().unwrap_or(0)
        };
        match id_key(id) {
            IdKey::Absolute { uri, segment } => {
                count(&self.absolute, &uri) > 1
                    || count(&self.relative_segments, &segment) > 0
                    || self.any_segment > 0
            }
            IdKey::Relative(segment) => {
                count(&self.relative_segments, &segment) > 1
                    || count(&self.absolute_segments, &segment) > 0
                    || self.any_segment > 0
            }
            IdKey::AnySegment => self.len > 1,
        }
    }
}

/// Replaces every copy of a schema resource in `body` and `definitions` (whose entries sit under
/// the JSON Pointer `model_path` in the model, and `path` in the document) by a `$ref` to the
/// first, as the module docs say, and reports two different resources with one URI unless
/// `errors` already reports a [`ReverseCodeGenError::DuplicateResourceId`].
pub(super) fn share_repeated_resources(
    version: Option<SpecVersion>,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
    model_path: &str,
    path: &str,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    let version: SpecVersion = version.unwrap_or(SpecVersion::Draft202012);
    let roots: Vec<String> = definitions
        .keys()
        .map(|name: &String| format!("{model_path}/{}", escape_pointer_token(name)))
        .collect();
    let (occurrences, climbs): (Vec<Occurrence>, usize) =
        collect(version, body, definitions, &roots);
    if occurrences.len() < 3 {
        return;
    }
    let placed: Vec<Option<Placed>> = placed(&occurrences, climbs);
    let mut uris: HashSet<&Placed> = HashSet::new();
    if placed.iter().flatten().all(|uri: &Placed| uris.insert(uri)) {
        return;
    }
    // Only resources at one URI are compared, each tree serialised once: a resource's JSON is
    // read where it sits, not copied, so nested resources cost their depth, not its square.
    let trees: Vec<Value> = std::iter::once(crate::json_schema::to_value_unchecked(&*body))
        .chain(
            definitions
                .values()
                .map(crate::json_schema::to_value_unchecked),
        )
        .map(|tree| tree.unwrap_or(Value::Null))
        .collect();
    let same = |a: usize, b: usize| same_resources(&occurrences, &trees, &roots, a, b);
    let in_document = |pointer: &str| -> String {
        let pointer: String = match pointer.strip_prefix(model_path) {
            Some(rest) if rest.starts_with('/') => format!("{path}{rest}"),
            _ => pointer.to_string(),
        };
        format!("#{pointer}")
    };
    let (fates, first): (Vec<Fate>, HashMap<&Placed, usize>) =
        decide(&occurrences, &placed, &same, &in_document, errors);
    if !fates.iter().any(|fate| matches!(fate, Fate::Replaced(_))) {
        return;
    }
    let by_uri: HashMap<&Placed, usize> = first;
    let by_pointer: HashMap<&str, usize> = occurrences
        .iter()
        .enumerate()
        .filter(|(index, _)| fates[*index] != Fate::Gone)
        .map(|(index, occurrence)| (occurrence.pointer.as_str(), index))
        .collect();
    let shared = Shared {
        occurrences: &occurrences,
        placed: &placed,
        by_uri: &by_uri,
        copies: fates
            .iter()
            .enumerate()
            .filter_map(|(index, fate)| match fate {
                Fate::Replaced(kept) => Some((occurrences[index].pointer.as_str(), (index, *kept))),
                Fate::Stays | Fate::Gone => None,
            })
            .collect(),
    };
    let mut ats: Vec<usize> = vec![0; occurrences.len()];
    let mut rewrite = |node: &mut Node<'_>, walk: &Walk<'_>, place: Place, id: Option<String>| {
        let resource: usize = match id {
            Some(_) => {
                let pointer: String = pointer_below(walk, place, &ats, &occurrences);
                let resource: usize = *by_pointer.get(pointer.as_str())?;
                ats[resource] = place.at;
                resource
            }
            None => place.resource,
        };
        if let Fate::Replaced(_) = fates[resource] {
            let target: &str = without_fragment(&occurrences[resource].id);
            match node {
                Node::Typed(schema) => {
                    **schema = JsonSchema {
                        ref_: Some(target.to_string()),
                        ..JsonSchema::default()
                    };
                }
                Node::Raw(value) => {
                    **value = serde_json::json!({ "$ref": target });
                }
            }
            return None;
        }
        for keyword in ["$ref", "$dynamicRef"] {
            if let Some(reference) = node.reference_mut(keyword)
                && let Some(rewritten) = shared.rewritten(reference, resource)
            {
                *reference = rewritten;
            }
        }
        Some(resource)
    };
    visit_schemas(version, body, "", true, &mut rewrite);
    for (root, definition) in roots.iter().zip(definitions.values_mut()) {
        if let Some(object) = definition.as_object_mut() {
            visit_schemas(version, object, root, false, &mut rewrite);
        }
    }
}

/// The resources of `body` and of each of `definitions` (whose roots sit at the JSON Pointers
/// `roots`), the document's root first, and the most `..` segments any `$id` climbs.
fn collect(
    version: SpecVersion,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
    roots: &[String],
) -> (Vec<Occurrence>, usize) {
    let id_keywords: &[&str] = if version == SpecVersion::Draft04 {
        &["$id", "id"]
    } else {
        &["$id"]
    };
    let root_id: String = id_keywords
        .iter()
        .find_map(|key: &&str| typed_id(body, key))
        .filter(|id| super::resource_uri::starts_resource(id))
        .unwrap_or_default()
        .to_string();
    let mut occurrences: Vec<Occurrence> = vec![Occurrence {
        parent: 0,
        id: root_id,
        pointer: String::new(),
        tree: 0,
    }];
    let tree: Cell<usize> = Cell::new(0);
    let mut climbs: usize = 0;
    let mut ats: Vec<usize> = vec![0];
    let mut collect = |node: &mut Node<'_>, walk: &Walk<'_>, place: Place, id: Option<String>| {
        climbs = climbs.max(node.parent_segments());
        let Some(id) = id else {
            return Some(place.resource);
        };
        let pointer: String = pointer_below(walk, place, &ats, &occurrences);
        occurrences.push(Occurrence {
            parent: place.resource,
            id,
            pointer,
            tree: tree.get(),
        });
        ats.push(place.at);
        Some(occurrences.len() - 1)
    };
    visit_schemas(version, body, "", true, &mut collect);
    for (root, definition) in roots.iter().zip(definitions.values_mut()) {
        tree.set(tree.get() + 1);
        if let Some(object) = definition.as_object_mut() {
            visit_schemas(version, object, root, false, &mut collect);
        }
    }
    (occurrences, climbs)
}

/// The JSON Pointer of the resource reached at `place` in `walk`, read below the resource that
/// holds it, which `walk` reached at its entry of `ats`: each schema's token is read once per
/// resource above it at most, not once per resource below it.
fn pointer_below(
    walk: &Walk<'_>,
    place: Place,
    ats: &[usize],
    occurrences: &[Occurrence],
) -> String {
    match place.resource {
        // The document's root resource is the root of every tree walked.
        0 => walk.pointer(place.at),
        parent => walk.pointer_below(place.at, ats[parent], &occurrences[parent].pointer),
    }
}

/// The fate of each of `occurrences` (placed at `placed`, and the `same` schema but for their
/// `$id`s or not), and the resource kept at each URI. Reports two different resources with one
/// URI, by their pointers `in_document`, unless `errors` already reports a
/// [`ReverseCodeGenError::DuplicateResourceId`].
fn decide<'a>(
    occurrences: &[Occurrence],
    placed: &'a [Option<Placed>],
    same: &impl Fn(usize, usize) -> bool,
    in_document: &impl Fn(&str) -> String,
    errors: &mut Vec<ReverseCodeGenError>,
) -> (Vec<Fate>, HashMap<&'a Placed, usize>) {
    let report: bool = !errors
        .iter()
        .any(|error| matches!(error, ReverseCodeGenError::DuplicateResourceId { .. }));
    let mut fates: Vec<Fate> = vec![Fate::Stays; occurrences.len()];
    let mut first: HashMap<&Placed, usize> = HashMap::new();
    if !occurrences[0].id.is_empty()
        && let Some(uri) = &placed[0]
    {
        first.insert(uri, 0);
    }
    // Document order: the body's resources, then each definition's, each tree's outermost first,
    // so the copy kept is the first a reader meets, and one in the body (which every target reads
    // as schemas) before one in a definition.
    let mut order: Vec<usize> = (1..occurrences.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b): (&Occurrence, &Occurrence) = (&occurrences[a], &occurrences[b]);
        a.tree
            .cmp(&b.tree)
            .then_with(|| compare_pointers(&a.pointer, &b.pointer))
    });
    for index in order {
        let occurrence: &Occurrence = &occurrences[index];
        if fates[occurrence.parent] != Fate::Stays {
            fates[index] = Fate::Gone;
            continue;
        }
        let Some(uri) = &placed[index] else {
            continue;
        };
        let Some(&kept) = first.get(uri) else {
            first.insert(uri, index);
            continue;
        };
        if same(kept, index) {
            fates[index] = Fate::Replaced(kept);
        } else if report {
            errors.push(ReverseCodeGenError::DuplicateResourceId {
                first: in_document(&occurrences[kept].pointer),
                first_id: occurrences[kept].id.clone(),
                second: in_document(&occurrence.pointer),
                second_id: occurrence.id.clone(),
            });
        }
    }
    (fates, first)
}

/// The order of two JSON Pointers token by token, array indices by number: a pointer comes
/// before every pointer below it.
fn compare_pointers(a: &str, b: &str) -> Ordering {
    fn token(token: &str) -> (Option<usize>, &str) {
        (token.parse::<usize>().ok(), token)
    }
    a.split('/').map(token).cmp(b.split('/').map(token))
}

/// Whether the resources `a` and `b` of `occurrences`, read in `trees` (the body's JSON, then
/// each definition's, rooted at the JSON Pointers `roots`), are the same schema but for their
/// `$id`s. The document's root resource is no copy of any.
fn same_resources(
    occurrences: &[Occurrence],
    trees: &[Value],
    roots: &[String],
    a: usize,
    b: usize,
) -> bool {
    let json = |index: usize| -> Option<&Value> {
        let occurrence: &Occurrence = &occurrences[index];
        let root: &str = match occurrence.tree {
            0 => "",
            tree => &roots[tree - 1],
        };
        trees[occurrence.tree].pointer(occurrence.pointer.strip_prefix(root)?)
    };
    a != 0
        && b != 0
        && match (json(a), json(b)) {
            (Some(x), Some(y)) => equal_without_ids(x, &occurrences[a].id, y, &occurrences[b].id),
            _ => false,
        }
}

/// Whether the resources `a` and `b`, whose identifiers (the `$id`, or draft 4's `id`) are
/// `a_id` and `b_id`, are the same schema but for them.
fn equal_without_ids(a: &Value, a_id: &str, b: &Value, b_id: &str) -> bool {
    let (Value::Object(a), Value::Object(b)) = (a, b) else {
        return a == b;
    };
    let identifies = |key: &str, value: &Value, id: &str| -> bool {
        matches!(key, "$id" | "id") && value.as_str() == Some(id)
    };
    let kept = |map: &'_ serde_json::Map<String, Value>, id: &str| -> usize {
        map.iter()
            .filter(|(key, value)| !identifies(key, value, id))
            .count()
    };
    kept(a, a_id) == kept(b, b_id)
        && a.iter()
            .filter(|(key, value)| !identifies(key, value, a_id))
            .all(|(key, value)| {
                b.get(key)
                    .is_some_and(|other: &Value| other == value && !identifies(key, other, b_id))
            })
}

/// Each resource's URI under the placeholder document bases, deep enough for its `$id` and for
/// refs with `climbs` `..` segments. `None` for an `$id` that does not resolve.
fn placed(occurrences: &[Occurrence], climbs: usize) -> Vec<Option<Placed>> {
    // A resource comes after the one it is embedded in.
    let mut depths: Vec<usize> = Vec::with_capacity(occurrences.len());
    for occurrence in occurrences {
        let parent: usize = depths.get(occurrence.parent).copied().unwrap_or(0);
        depths.push(parent + parent_segments(&occurrence.id));
    }
    let deepest: usize = depths.iter().copied().max().unwrap_or(0);
    let bases: Placed = placeholder_bases(1 + deepest + climbs);
    let mut placed: Vec<Option<Placed>> = Vec::with_capacity(occurrences.len());
    for (index, occurrence) in occurrences.iter().enumerate() {
        let uri: Option<Placed> = if index == 0 {
            if occurrence.id.is_empty() {
                Some(bases.clone())
            } else {
                place(&bases, &occurrence.id).ok()
            }
        } else {
            placed[occurrence.parent]
                .as_ref()
                .and_then(|parent: &Placed| place(parent, &occurrence.id).ok())
        };
        placed.push(uri);
    }
    placed
}

/// What [`share_repeated_resources`] decided, for rewriting the refs that reach into a copy.
struct Shared<'s> {
    occurrences: &'s [Occurrence],
    placed: &'s [Option<Placed>],
    /// The resource kept at each URI.
    by_uri: &'s HashMap<&'s Placed, usize>,
    /// Each replaced copy, by its JSON Pointer, and the resource kept in its place.
    copies: HashMap<&'s str, (usize, usize)>,
}

impl Shared<'_> {
    /// `written`, a ref in the resource `from`, rewritten to reach its target through the
    /// URI of the replaced copy its JSON Pointer fragment goes into, if it goes into one.
    fn rewritten(&self, written: &str, from: usize) -> Option<String> {
        let (uri, fragment) = written.split_once('#')?;
        let pointer = fragment_to_pointer(fragment)?;
        if !pointer.starts_with('/') {
            return None;
        }
        let here: &Placed = self.placed[from].as_ref()?;
        let start: usize = if uri.is_empty() {
            from
        } else {
            *self.by_uri.get(&place(here, uri).ok()?)?
        };
        let mut target: String = format!("{}{pointer}", self.occurrences[start].pointer);
        let mut into: Option<(usize, String)> = None;
        while let Some((copy, kept)) = self.copy_holding(&target) {
            let rest: String = target[self.occurrences[copy].pointer.len()..].to_string();
            target = format!("{}{rest}", self.occurrences[kept].pointer);
            into = Some((copy, rest));
        }
        let (copy, rest) = into?;
        let to: &Placed = self.placed[copy].as_ref()?;
        let uri: String = reference(here, to, without_fragment(&self.occurrences[copy].id))?;
        Some(format!("{uri}#{}", pointer_to_fragment(&rest)))
    }

    /// The replaced copy whose subschemas hold the schema at `pointer`, and the resource kept in
    /// its place. Each parent of `pointer` below the document's root (which is no copy) is looked
    /// up once, so a ref costs its pointer's tokens
    /// whatever the number of copies. One copy at most holds it: a copy's own resources are gone.
    fn copy_holding(&self, pointer: &str) -> Option<(usize, usize)> {
        pointer.match_indices('/').skip(1).find_map(|(end, _)| {
            #[cfg(test)]
            super::WORK.with(|work| work.copies_looked_up.update(|steps| steps + 1));
            self.copies.get(&pointer[..end]).copied()
        })
    }
}
