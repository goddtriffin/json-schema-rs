//! Writes each 2019-09 `$recursiveRef` of a finished document whose target the document fixes
//! as the `$ref` it acts as, so the 2020-12 model applies it as the 2019-09 document does.
//!
//! In the 2020-12 model `$recursiveRef` is an unknown keyword, while the 2019-09 document
//! applies it, so a `$recursiveRef` left in the finished model gives [`GeneratedSchema::schema`]
//! and [`GeneratedSchema::to_value`] different verdicts. [`settle`] finds every one the
//! document reads as a keyword, wherever it came from (a nested resource
//! [`SchemaGenerator::inline_subschema`] keeps whole, a value it does not rewrite, a hand-written
//! root), and writes it as a `$ref` when its target in the document is its initial target
//! (2019-09 core §8.2.4.2): the initial target lacks `"$recursiveAnchor": true`, or no resource
//! root with the anchor can be in the dynamic scope (none but the initial target has it, and no
//! ref leaves the document), or the initial target is the document root and has the anchor
//! (it is the outermost resource). A `$recursiveRef` to nothing in the document dangles as the
//! `$ref` does. Any other one depends on the dynamic scope and stays as written.
//!
//! [`GeneratedSchema::schema`]: super::GeneratedSchema::schema
//! [`GeneratedSchema::to_value`]: super::GeneratedSchema::to_value
//! [`SchemaGenerator::inline_subschema`]: super::SchemaGenerator::inline_subschema

use super::{
    JsonEntry, REFERENCE_KEYWORDS, RESOURCE_REF_PREFIX, Reading, anchors, dynamic_anchors,
    escape_pointer_token, has_recursive_anchor, push_json_subschemas, recursive_ref_as_ref,
    resource_uri, to_json,
};
use crate::json_pointer::fragment_to_pointer;
use crate::json_schema::{Dialect, JsonSchema, Schema, SpecVersion};
use resource_uri::Placed;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Writes each `$recursiveRef` of the finished 2019-09 model (`body` with `definitions` under
/// `path`) whose target the document fixes as a `$ref` (see the module docs).
pub(super) fn settle(
    path: &str,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
) {
    let names: Vec<String> = definitions.keys().cloned().collect();
    let mut values: Vec<(String, Value)> = vec![(String::new(), to_json(&*body))];
    values.extend(definitions.iter().map(|(name, schema)| {
        let pointer: String = format!("{path}/{}", escape_pointer_token(name));
        (pointer, to_json(schema))
    }));
    let fixed: Vec<String> = fixed_recursive_refs(&values);
    let mut changed: BTreeSet<usize> = BTreeSet::new();
    for pointer in fixed {
        let (index, local): (usize, &str) = locate(&values, &pointer);
        let local: String = local.to_string();
        if let Some(Value::Object(object)) = values[index].1.pointer_mut(&local) {
            recursive_ref_as_ref(object);
            changed.insert(index);
        }
    }
    for index in changed {
        let value: Value = std::mem::take(&mut values[index].1);
        if index == 0 {
            if let Ok(schema) = serde_json::from_value::<JsonSchema>(value) {
                *body = schema;
            }
        } else if let Ok(schema) = serde_json::from_value::<Schema>(value) {
            definitions.insert(names[index - 1].clone(), schema);
        }
    }
}

/// The value of `values` (the document root at `""`, then each definition at its pointer) that
/// holds the document pointer `pointer`, and the rest of `pointer` inside it.
fn locate<'p>(values: &[(String, Value)], pointer: &'p str) -> (usize, &'p str) {
    values
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, (at, _)): (usize, &(String, Value))| {
            pointer
                .strip_prefix(at.as_str())
                .filter(|rest: &&str| rest.is_empty() || rest.starts_with('/'))
                .map(|rest: &str| (index, rest))
        })
        .unwrap_or((0, pointer))
}

/// The value at the document pointer `pointer` of `values`.
fn lookup<'v>(values: &'v [(String, Value)], pointer: &str) -> Option<&'v Value> {
    let (index, local): (usize, &str) = locate(values, pointer);
    values[index].1.pointer(local)
}

/// A `$recursiveRef` the walk found: its schema's document pointer, its value, the resource it
/// is in (an index into [`Scope::resources`]) and that resource's base URI.
type Candidate<'v> = (String, &'v str, usize, Placed);

/// Where a `$recursiveRef` initially points in the document.
enum Target {
    /// At no resource of the document (or at the generator's own ref): unknown here.
    Unknown,
    /// At a resource of the document but no location in it.
    Dangling,
    /// At this document pointer.
    At(String),
}

/// What [`walk`] learns of the document's resources and `$recursiveRef`s.
#[derive(Default)]
struct Scope<'v> {
    /// Each resource's base URI and its root's document pointer; the document's first.
    resources: Vec<(Placed, String)>,
    /// The document pointer of each plain-name anchor, by resource and name.
    anchors: BTreeMap<(usize, String), String>,
    /// The document pointers of the resource roots with `"$recursiveAnchor": true`.
    anchored_roots: BTreeSet<String>,
    /// Whether a ref can leave the document, so a resource outside it can be in the dynamic
    /// scope.
    leaves: bool,
    /// The `$recursiveRef`s the document reads as keywords.
    candidates: Vec<Candidate<'v>>,
}

impl Scope<'_> {
    /// Records the plain-name anchors of the schema `object` at `pointer` in resource `index`
    /// (with base URI `base`; `id` its `$id`, `anchors` whether its dialect defines `$anchor`)
    /// and where its refs lead, the ones out of the document into `outgoing`.
    fn record(
        &mut self,
        object: &serde_json::Map<String, Value>,
        (id, anchors): (Option<&str>, bool),
        (index, pointer, base): (usize, &str, &Placed),
        outgoing: &mut Vec<Placed>,
    ) {
        let fragment_id: Option<&str> = id
            .and_then(|id: &str| id.strip_prefix('#'))
            .filter(|name: &&str| !name.is_empty());
        let anchor: Option<&str> = object
            .get("$anchor")
            .and_then(Value::as_str)
            .filter(|_| anchors);
        for name in [fragment_id, anchor].into_iter().flatten() {
            if let Some(name) = fragment_to_pointer(name) {
                self.anchors
                    .entry((index, name.into_owned()))
                    .or_insert_with(|| pointer.to_string());
            }
        }
        for keyword in REFERENCE_KEYWORDS {
            let Some(reference) = object.get(keyword).and_then(Value::as_str) else {
                continue;
            };
            if reference.starts_with(RESOURCE_REF_PREFIX) {
                self.leaves = true;
            } else if !(reference.is_empty() || reference.starts_with('#')) {
                match resource_uri::place(base, reference) {
                    Ok(placed) => outgoing.push(placed),
                    Err(_) => self.leaves = true,
                }
            }
        }
    }
}

/// The document pointers of the schemas in `values` whose `$recursiveRef` (a keyword where the
/// schema is read as 2019-09) the document fixes to its initial target. None when an `$id`
/// there is no URI reference: the resources, and so the targets, are then unknown.
fn fixed_recursive_refs(values: &[(String, Value)]) -> Vec<String> {
    let Some(scope) = walk(values) else {
        return Vec::new();
    };
    let root_anchored: bool = scope.anchored_roots.contains("");
    let Scope {
        resources,
        anchors: anchors_by_name,
        anchored_roots,
        leaves,
        candidates,
    } = scope;
    candidates
        .into_iter()
        .filter(|(_, reference, index, base): &Candidate<'_>| {
            let target: String =
                match initial_target(reference, *index, base, &resources, &anchors_by_name) {
                    Target::Unknown => return false,
                    // The `$ref` dangles exactly as the `$recursiveRef`.
                    Target::Dangling => return true,
                    Target::At(target) => target,
                };
            let Some(value) = lookup(values, &target) else {
                return true;
            };
            !has_recursive_anchor(value)
                || target.is_empty() && root_anchored
                || !leaves
                    && !root_anchored
                    && anchored_roots.iter().all(|root: &String| *root == target)
        })
        .map(|(pointer, ..): Candidate<'_>| pointer)
        .collect()
}

/// Walks `values` read as the 2019-09 model, collecting its [`Scope`]; none when an `$id` is no
/// URI reference.
fn walk(values: &[(String, Value)]) -> Option<Scope<'_>> {
    let roots: Vec<&Value> = values.iter().map(|(_, value)| value).collect();
    let document_base: Placed = dynamic_anchors::bases(&roots);
    let model: Reading = Reading {
        dialect: Some(Dialect::for_spec_version(SpecVersion::Draft201909)),
        tables: anchors::Tables::for_model(Some(SpecVersion::Draft201909)),
    };
    let mut scope: Scope<'_> = Scope {
        resources: vec![(document_base.clone(), String::new())],
        ..Scope::default()
    };
    let mut outgoing: Vec<Placed> = Vec::new();
    let mut stack: Vec<JsonEntry<'_>> = values
        .iter()
        .rev()
        .map(|(pointer, value): &(String, Value)| {
            (value, pointer.clone(), model, None, document_base.clone())
        })
        .collect();
    while let Some((value, pointer, parent, resource, base)) = stack.pop() {
        let Value::Object(object) = value else {
            continue;
        };
        let top: bool = pointer.is_empty();
        let reading: Reading = if top {
            parent
        } else {
            Reading::of_raw(object, parent)
        };
        let defines = |keyword: &str| -> bool {
            reading
                .dialect
                .is_some_and(|dialect: Dialect| dialect.keyword(keyword).is_some())
        };
        let id_keyword: &str = reading
            .dialect
            .map_or("$id", |dialect: Dialect| dialect.id_keyword());
        let id: Option<&str> = object.get(id_keyword).and_then(Value::as_str);
        let (resource, base): (Option<&Value>, Placed) =
            match id.filter(|id: &&str| resource_uri::starts_resource(id)) {
                Some(id) => {
                    let placed: Placed = resource_uri::place(&base, id).ok()?;
                    if top {
                        scope.resources[0].0.clone_from(&placed);
                    } else {
                        scope.resources.push((placed.clone(), pointer.clone()));
                    }
                    (Some(value), placed)
                }
                None => (resource, base),
            };
        let index: usize = scope
            .resources
            .iter()
            .rposition(|(placed, _): &(Placed, String)| *placed == base)?;
        if (top || scope.resources[index].1 == pointer) && has_recursive_anchor(value) {
            scope.anchored_roots.insert(pointer.clone());
        }
        scope.record(
            object,
            (id, defines("$anchor")),
            (index, &pointer, &base),
            &mut outgoing,
        );
        if defines("$recursiveRef")
            && let Some(reference) = object.get("$recursiveRef").and_then(Value::as_str)
        {
            scope
                .candidates
                .push((pointer.clone(), reference, index, base.clone()));
        }
        for (keyword, child) in object {
            let at: (&str, Option<&Value>, &Placed) = (&pointer, resource, &base);
            push_json_subschemas(reading, keyword, child, at, &mut stack);
        }
    }
    scope.leaves = scope.leaves
        || outgoing.iter().any(|placed: &Placed| {
            !scope
                .resources
                .iter()
                .any(|(resource, _): &(Placed, String)| resource == placed)
        });
    Some(scope)
}

/// The initial target of `reference`, a `$recursiveRef` in resource `index` with base URI
/// `base`.
fn initial_target(
    reference: &str,
    index: usize,
    base: &Placed,
    resources: &[(Placed, String)],
    anchors_by_name: &BTreeMap<(usize, String), String>,
) -> Target {
    if reference.starts_with(RESOURCE_REF_PREFIX) {
        return Target::Unknown;
    }
    let (uri, fragment): (&str, &str) = reference.split_once('#').unwrap_or((reference, ""));
    let resource: usize = if uri.is_empty() {
        index
    } else {
        let Some(resource) =
            resource_uri::place(base, reference)
                .ok()
                .and_then(|placed: Placed| {
                    resources
                        .iter()
                        .rposition(|(resource, _): &(Placed, String)| *resource == placed)
                })
        else {
            return Target::Unknown;
        };
        resource
    };
    let Some(name) = fragment_to_pointer(fragment) else {
        return Target::Dangling;
    };
    let root: &str = &resources[resource].1;
    if name.is_empty() || name.starts_with('/') {
        return Target::At(format!("{root}{name}"));
    }
    anchors_by_name
        .get(&(resource, name.into_owned()))
        .map_or(Target::Dangling, |at: &String| Target::At(at.clone()))
}
