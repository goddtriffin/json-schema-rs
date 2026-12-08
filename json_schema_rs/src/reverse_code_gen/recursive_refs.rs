//! Writes each 2019-09 `$recursiveRef` of a finished document whose target the document fixes
//! as the `$ref` it acts as, so the 2020-12 model applies it as the 2019-09 document does.
//!
//! In the 2020-12 model `$recursiveRef` is an unknown keyword, while the 2019-09 document applies
//! it, so a `$recursiveRef` left in the finished model gives [`GeneratedSchema::schema`] and
//! [`GeneratedSchema::to_value`] different verdicts. [`settle`] finds every one the document reads
//! as a keyword, wherever it came from (a nested resource [`SchemaGenerator::inline_subschema`]
//! keeps whole, a value it does not rewrite, a hand-written root), and writes it as a `$ref` when
//! its target in the document is its initial target (2019-09 core §8.2.4.2): the initial target
//! lacks `"$recursiveAnchor": true` (or has it where its own resource's dialect does not define the
//! keyword, as in an embedded draft-07 resource), or no resource root with the anchor can be in the
//! dynamic scope (no resource root anywhere in the document other than the initial target has it,
//! and no ref leaves the document), or the initial target is the document root and has the anchor
//! (it is the outermost resource). A `$recursiveRef` to nothing in the document dangles as the
//! `$ref` does. Any other one depends on the dynamic scope and stays as written in the document;
//! [`settle_model`] then writes it in the model as the `$dynamicRef` it acts as.
//!
//! [`settle_standalone`] applies the same rule to a standalone schema before it is inlined, so
//! an enclosing resource root with the anchor cannot capture what the standalone fixes, and so a
//! 2019-09 standalone on a target that does not read `$recursiveRef` keeps its targets.
//!
//! [`GeneratedSchema::schema`]: super::GeneratedSchema::schema
//! [`GeneratedSchema::to_value`]: super::GeneratedSchema::to_value
//! [`SchemaGenerator::inline_subschema`]: super::SchemaGenerator::inline_subschema

use super::{
    JsonEntry, REFERENCE_KEYWORDS, RESOURCE_REF_PREFIX, Reading, ReverseCodeGenError,
    TargetDialect, anchors, dynamic_anchors, escape_pointer_token, has_recursive_anchor,
    push_json_subschemas, read_back, recursive_ref_as_ref, resource_uri, to_json,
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
    errors: &mut Vec<ReverseCodeGenError>,
) {
    if !holds_recursive_ref(body, definitions) {
        return;
    }
    let names: Vec<String> = definitions.keys().cloned().collect();
    let mut values: Vec<(String, Value)> = vec![(String::new(), to_json(&*body))];
    values.extend(definitions.iter().map(|(name, schema)| {
        let pointer: String = format!("{path}/{}", escape_pointer_token(name));
        (pointer, to_json(schema))
    }));
    let Partition { fixed, .. } = partition_recursive_refs(&values, false);
    for index in write_as_refs(&mut values, fixed) {
        let value: Value = std::mem::take(&mut values[index].1);
        if index == 0 {
            if let Some(schema) = read_back::<JsonSchema>(value, &*body, errors) {
                *body = schema;
            }
        } else {
            let name: &String = &names[index - 1];
            if let Some(schema) = read_back::<Schema>(value, &definitions[name], errors) {
                definitions.insert(name.clone(), schema);
            }
        }
    }
}

/// Writes each `$recursiveRef` of the standalone schema `schema` (read in the 2020-12 model on a
/// 2019-09 target, or read as 2019-09 on another) whose target the standalone, as a document of
/// its own, fixes as a `$ref` (see the module docs), before
/// [`SchemaGenerator::inline_subschema`] inlines it. Once inlined, a resource root of the
/// enclosing document with `"$recursiveAnchor": true` is in every dynamic scope that reaches the
/// standalone, so it would capture a `$recursiveRef` the standalone resolves to one of its own
/// schemas; the `$ref` keeps that target wherever the standalone is written.
///
/// With `own_scope` (a target other than 2019-09, where no enclosing schema reads
/// `$recursiveAnchor`), only the standalone's anchors decide, along every path the enclosing
/// document can enter it: through its root, or straight into a nested `$id` resource, which can
/// then put itself in the dynamic scope before any ref it reaches. A `$recursiveRef` is fixed
/// exactly when its initial target lacks `"$recursiveAnchor": true`; or the initial target is
/// the only resource root with it and no ref leaves the standalone; or the standalone root is the
/// only resource root with it and the ref sits outside every nested resource or points at the
/// root, when it goes to the root (written `"$ref": "#"`). Any other one, such as one beside an
/// anchored nested resource root that is not its initial target, is left dynamic.
///
/// Returns the JSON Pointer in `schema` of every `$recursiveRef` left as written, whose target
/// depends on the path that reaches it (or is outside the standalone): an enclosing root with
/// the anchor, or a path straight into a nested resource, gives each of them a target other than
/// the standalone's.
///
/// [`SchemaGenerator::inline_subschema`]: super::SchemaGenerator::inline_subschema
pub(super) fn settle_standalone(
    schema: &mut JsonSchema,
    own_scope: bool,
    errors: &mut Vec<ReverseCodeGenError>,
) -> Vec<String> {
    if !holds_recursive_ref(schema, &BTreeMap::new()) {
        return Vec::new();
    }
    let mut values: Vec<(String, Value)> = vec![(String::new(), to_json(&*schema))];
    let Partition {
        mut fixed,
        to_root,
        dynamic,
        ..
    } = partition_recursive_refs(&values, own_scope);
    for pointer in &to_root {
        if let Some(Value::Object(object)) = values[0].1.pointer_mut(pointer) {
            object.insert("$recursiveRef".to_string(), Value::String("#".to_string()));
        }
    }
    fixed.extend(to_root);
    if !write_as_refs(&mut values, fixed).is_empty()
        && let Some(settled) =
            read_back::<JsonSchema>(std::mem::take(&mut values[0].1), &*schema, errors)
    {
        *schema = settled;
    }
    dynamic
        .into_iter()
        .map(|dynamic: Dynamic| dynamic.pointer)
        .collect()
}

/// The name [`settle_model`] gives the `$dynamicAnchor` it writes, unless the model uses it.
const MODEL_ANCHOR: &str = "recursiveAnchor";

/// Writes each `$recursiveRef` of the finished 2020-12 model of a 2019-09 document that
/// [`settle`] left dynamic as the `$dynamicRef` it acts as, so the model applies it as the
/// 2019-09 document does. Called after the document is converted, so only the model changes.
///
/// A `$recursiveRef` to an anchored resource root resolves to the outermost resource root in the
/// dynamic scope with `"$recursiveAnchor": true` (2019-09 core §8.2.4.2), and a `$dynamicRef` to
/// a `$dynamicAnchor` resolves to the outermost resource in the dynamic scope with that
/// `$dynamicAnchor` (2020-12 core §8.2.3.2). So each anchored resource root gets
/// `"$dynamicAnchor": "recursiveAnchor"` (a name no anchor or ref of the model uses, with a numeric
/// suffix otherwise), and each such `$recursiveRef` becomes a `$dynamicRef` to that anchor in its
/// initial target's resource (beside a `$dynamicRef` already there, in an appended `allOf`
/// entry). A `$recursiveRef` with no such form is an
/// [`ReverseCodeGenError::UnrepresentableKeyword`]: one whose initial target is outside the
/// document, is no resource root, or is a resource no URI reference from the ref's resource
/// names; any when a ref can leave the document (a resource outside it could capture them) or
/// a schema with its own `$schema` holds one or an anchor.
pub(super) fn settle_model(model: &mut JsonSchema, errors: &mut Vec<ReverseCodeGenError>) {
    if !holds_recursive_ref(model, &BTreeMap::new()) {
        return;
    }
    let mut values: Vec<(String, Value)> = vec![(String::new(), to_json(&*model))];
    let partition: Partition = partition_recursive_refs(&values, false);
    if partition.dynamic.is_empty() {
        return;
    }
    let name: String = unused_anchor_name(&values[0].1);
    let rewrites: Vec<(String, String)> = match dynamic_refs(&values, &partition, &name) {
        Ok(rewrites) => rewrites,
        Err(unrepresentable) => {
            report(unrepresentable, errors);
            return;
        }
    };
    let document: &mut Value = &mut values[0].1;
    let unrepresentable: Vec<String> =
        write_dynamic_refs(document, &partition.anchored_roots, rewrites, &name);
    if !unrepresentable.is_empty() {
        report(unrepresentable, errors);
        return;
    }
    if let Some(settled) = read_back::<JsonSchema>(std::mem::take(document), &*model, errors) {
        *model = settled;
    }
}

/// The document pointer of each `$recursiveRef` of `partition` left dynamic and the
/// `$dynamicRef` to the anchor `name` it becomes ([`settle_model`]), or the pointers of the
/// ones with no such form.
fn dynamic_refs(
    values: &[(String, Value)],
    partition: &Partition,
    name: &str,
) -> Result<Vec<(String, String)>, Vec<String>> {
    let embedded = |pointer: &str| -> bool {
        partition.own_schemas.iter().any(|own: &String| {
            pointer
                .strip_prefix(own.as_str())
                .is_some_and(|rest: &str| rest.is_empty() || rest.starts_with('/'))
        })
    };
    if partition.leaves
        || partition
            .dynamic
            .iter()
            .any(|dynamic: &Dynamic| embedded(&dynamic.pointer))
        || partition
            .anchored_roots
            .iter()
            .any(|root: &String| embedded(root))
    {
        return Err(partition
            .dynamic
            .iter()
            .map(|dynamic: &Dynamic| dynamic.pointer.clone())
            .collect());
    }
    let mut rewrites: Vec<(String, String)> = Vec::new();
    let mut unrepresentable: Vec<String> = Vec::new();
    for dynamic in &partition.dynamic {
        match dynamic_ref_uri(values, partition, dynamic) {
            Some(uri) => rewrites.push((dynamic.pointer.clone(), format!("{uri}#{name}"))),
            None => unrepresentable.push(dynamic.pointer.clone()),
        }
    }
    if unrepresentable.is_empty() {
        Ok(rewrites)
    } else {
        Err(unrepresentable)
    }
}

/// The URI reference (empty for its own resource) from the resource of `dynamic` to its
/// initial target's resource, when that target is an anchored resource root a URI reference
/// names.
fn dynamic_ref_uri(
    values: &[(String, Value)],
    partition: &Partition,
    dynamic: &Dynamic,
) -> Option<String> {
    let target: &String = dynamic
        .target
        .as_ref()
        .filter(|target: &&String| partition.anchored_roots.contains(*target))?;
    let resources: &[(Placed, String)] = &partition.resources;
    let target_resource: usize = resources
        .iter()
        .position(|(_, root): &(Placed, String)| root == target)?;
    if target_resource == dynamic.resource {
        return Some(String::new());
    }
    let id: &str = lookup(values, target)
        .and_then(|schema: &Value| schema.get("$id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id: &str = id.split_once('#').map_or(id, |(uri, _)| uri);
    resource_uri::reference(
        &resources[dynamic.resource].0,
        &resources[target_resource].0,
        id,
    )
}

/// Gives each of `anchored_roots` in `document` `"$dynamicAnchor": name` and writes the
/// `$recursiveRef` at each pointer of `rewrites` as its `$dynamicRef` ([`settle_model`]).
/// A root with a `$dynamicAnchor` already is skipped: 2019-09 does not define that keyword, so
/// the document is already an error there. Returns the pointers where a `$dynamicRef` cannot be
/// written (beside a `$dynamicRef` and an `allOf` that is no list).
fn write_dynamic_refs(
    document: &mut Value,
    anchored_roots: &BTreeSet<String>,
    rewrites: Vec<(String, String)>,
    name: &str,
) -> Vec<String> {
    let mut unrepresentable: Vec<String> = Vec::new();
    for root in anchored_roots {
        if let Some(Value::Object(object)) = document.pointer_mut(root)
            && !object.contains_key("$dynamicAnchor")
        {
            object.insert(
                "$dynamicAnchor".to_string(),
                Value::String(name.to_string()),
            );
        }
    }
    for (pointer, reference) in rewrites {
        let Some(Value::Object(object)) = document.pointer_mut(&pointer) else {
            continue;
        };
        if object
            .get("allOf")
            .is_some_and(|all_of: &Value| !all_of.is_array())
            && object.contains_key("$dynamicRef")
        {
            unrepresentable.push(pointer);
            continue;
        }
        object.remove("$recursiveRef");
        if object.contains_key("$dynamicRef") {
            if let Value::Array(entries) = object
                .entry("allOf")
                .or_insert_with(|| Value::Array(Vec::new()))
            {
                entries.push(serde_json::json!({"$dynamicRef": reference}));
            }
        } else {
            object.insert("$dynamicRef".to_string(), Value::String(reference));
        }
    }
    unrepresentable
}

/// Reports each document pointer of `pointers` as a 2019-09 `$recursiveRef` the model cannot
/// hold ([`settle_model`]).
fn report(mut pointers: Vec<String>, errors: &mut Vec<ReverseCodeGenError>) {
    pointers.sort();
    pointers.dedup();
    errors.extend(pointers.into_iter().map(|pointer: String| {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft201909,
            keyword: "$recursiveRef".to_string(),
            pointer,
        }
    }));
}

/// [`MODEL_ANCHOR`], with the first numeric suffix that makes it a name no `$anchor`,
/// `$dynamicAnchor` or `$id` fragment, and no plain-name fragment of a `$ref`, `$dynamicRef` or
/// `$recursiveRef`, anywhere in `document` uses. A ref to the name would otherwise resolve to
/// the minted anchor in the model while it dangles in the document.
fn unused_anchor_name(document: &Value) -> String {
    let mut used: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&Value> = vec![document];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(object) => {
                for keyword in ["$anchor", "$dynamicAnchor", "$id", "id"] {
                    if let Some(text) = object.get(keyword).and_then(Value::as_str) {
                        used.insert(text.rsplit_once('#').map_or(text, |(_, name)| name));
                    }
                }
                for keyword in ["$ref", "$dynamicRef", "$recursiveRef"] {
                    if let Some((_, fragment)) = object
                        .get(keyword)
                        .and_then(Value::as_str)
                        .and_then(|text: &str| text.split_once('#'))
                        && !fragment.is_empty()
                        && !fragment.starts_with('/')
                    {
                        used.insert(fragment);
                    }
                }
                stack.extend(object.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    let mut name: String = MODEL_ANCHOR.to_string();
    let mut suffix: usize = 1;
    while used.contains(name.as_str()) {
        suffix += 1;
        name = format!("{MODEL_ANCHOR}{suffix}");
    }
    name
}

/// Writes the `$recursiveRef` of each schema of `values` at a document pointer of `fixed` as a
/// `$ref` ([`recursive_ref_as_ref`]). Returns the indices of the values it changed.
fn write_as_refs(values: &mut [(String, Value)], fixed: Vec<String>) -> BTreeSet<usize> {
    let mut changed: BTreeSet<usize> = BTreeSet::new();
    for pointer in fixed {
        let (index, local): (usize, &str) = locate(values, &pointer);
        let local: String = local.to_string();
        if let Some(Value::Object(object)) = values[index].1.pointer_mut(&local) {
            recursive_ref_as_ref(object);
            changed.insert(index);
        }
    }
    changed
}

/// Whether `body` or one of `definitions` holds a `$recursiveRef` key in a schema's extensions
/// or in any object inside an extension's value: every place [`walk`] could find one. Reads the
/// model in place, building no JSON, so a model without one skips [`settle`] cheaply.
fn holds_recursive_ref(body: &JsonSchema, definitions: &BTreeMap<String, Schema>) -> bool {
    let mut schemas: Vec<&JsonSchema> = vec![body];
    schemas.extend(definitions.values().filter_map(Schema::as_object));
    let mut raw: Vec<&Value> = Vec::new();
    while let Some(schema) = schemas.pop() {
        let (children, extensions): (Vec<&JsonSchema>, &BTreeMap<String, Value>) =
            schema.subschemas();
        if extensions.contains_key("$recursiveRef") {
            return true;
        }
        raw.extend(extensions.values());
        schemas.extend(children);
    }
    while let Some(value) = raw.pop() {
        match value {
            Value::Object(object) => {
                if object.contains_key("$recursiveRef") {
                    return true;
                }
                raw.extend(object.values());
            }
            Value::Array(items) => raw.extend(items),
            _ => {}
        }
    }
    false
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
    /// Whether each schema the walk read has `"$recursiveAnchor": true` where its dialect
    /// defines the keyword (2019-09 only; elsewhere it is an unknown keyword), by document
    /// pointer.
    recursive_anchors: BTreeMap<String, bool>,
    /// The document pointers of the resource roots anchored so.
    anchored_roots: BTreeSet<String>,
    /// Whether a ref can leave the document, so a resource outside it can be in the dynamic
    /// scope.
    leaves: bool,
    /// The `$recursiveRef`s the document reads as keywords.
    candidates: Vec<Candidate<'v>>,
    /// The document pointers of the schemas below the root with a `$schema` of their own.
    own_schemas: Vec<String>,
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

/// A `$recursiveRef` whose target depends on the dynamic scope.
struct Dynamic {
    /// Its schema's document pointer.
    pointer: String,
    /// The resource it is in, an index into [`Partition::resources`].
    resource: usize,
    /// Its initial target's document pointer; none when that is outside the document.
    target: Option<String>,
}

/// The document pointers of the schemas holding a `$recursiveRef`, by where it resolves, and
/// the resources they resolve among.
#[derive(Default)]
struct Partition {
    /// Fixed to its initial target.
    fixed: Vec<String>,
    /// Fixed to the document root, though its initial target is another schema (only with
    /// `own_scope`; see [`settle_standalone`]).
    to_root: Vec<String>,
    /// Dependent on the dynamic scope.
    dynamic: Vec<Dynamic>,
    /// Each resource's base URI and its root's document pointer; the document's first.
    resources: Vec<(Placed, String)>,
    /// The document pointers of the resource roots with `"$recursiveAnchor": true`.
    anchored_roots: BTreeSet<String>,
    /// The document pointers of the schemas below the root with a `$schema` of their own.
    own_schemas: Vec<String>,
    /// Whether a ref can leave the document.
    leaves: bool,
}

/// Sorts the schemas in `values` whose `$recursiveRef` is a keyword (where the schema is read as
/// 2019-09) into a [`Partition`]. With `own_scope`, no resource outside `values` reads
/// `$recursiveAnchor`, and the document can also be entered straight at a nested resource (see
/// [`settle_standalone`]). All empty when an `$id` there is no URI reference: the resources, and
/// so the targets, are then unknown.
fn partition_recursive_refs(values: &[(String, Value)], own_scope: bool) -> Partition {
    let Some(scope) = walk(values) else {
        return Partition::default();
    };
    let root_anchored: bool = scope.anchored_roots.contains("");
    let Scope {
        resources,
        anchors: anchors_by_name,
        recursive_anchors,
        anchored_roots,
        leaves,
        candidates,
        own_schemas,
    } = scope;
    let mut partition: Partition = Partition::default();
    for (pointer, reference, index, base) in candidates {
        let target: Option<String> =
            match initial_target(reference, index, &base, &resources, &anchors_by_name) {
                Target::Unknown => {
                    partition.dynamic.push(Dynamic {
                        pointer,
                        resource: index,
                        target: None,
                    });
                    continue;
                }
                // The `$ref` dangles exactly as the `$recursiveRef`.
                Target::Dangling => None,
                Target::At(target) => Some(target),
            };
        let anchored: bool = target.as_ref().is_some_and(|target: &String| {
            match recursive_anchors.get(target) {
                Some(anchored) => *anchored,
                // A value the walk did not read as a schema: the anchor as written, which at
                // worst keeps a fixed `$recursiveRef` as written. Nothing there dangles.
                None => lookup(values, target).is_some_and(has_recursive_anchor),
            }
        });
        let target: String = target.unwrap_or_default();
        // Only the initial target can be an anchored resource in the dynamic scope.
        let only_target_anchored: bool =
            !leaves && !root_anchored && anchored_roots.iter().all(|root: &String| *root == target);
        // The root is the only anchored resource: no nested resource puts an anchor in the
        // dynamic scope before the ref.
        let only_root_anchored: bool = root_anchored && anchored_roots.iter().all(String::is_empty);
        // With `own_scope`, a ref in the root's resource has the root in every dynamic scope
        // that reaches it, as the outermost (and only) anchored resource.
        let to_root: bool = own_scope && index == 0 && only_root_anchored;
        let fixed: bool = !anchored
            || only_target_anchored
            || target.is_empty()
                && if own_scope {
                    only_root_anchored
                } else {
                    root_anchored
                };
        if fixed {
            partition.fixed.push(pointer);
        } else if to_root {
            partition.to_root.push(pointer);
        } else {
            partition.dynamic.push(Dynamic {
                pointer,
                resource: index,
                target: Some(target),
            });
        }
    }
    partition.resources = resources;
    partition.anchored_roots = anchored_roots;
    partition.own_schemas = own_schemas;
    partition.leaves = leaves;
    partition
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
    // The definitions sit under the root, so the root's `$id` is their base URI too.
    let root_base: Placed = match values[0].1.get("$id").and_then(Value::as_str) {
        Some(id) if resource_uri::starts_resource(id) => {
            resource_uri::place(&document_base, id).ok()?
        }
        _ => document_base,
    };
    let mut scope: Scope<'_> = Scope {
        resources: vec![(root_base.clone(), String::new())],
        ..Scope::default()
    };
    let mut outgoing: Vec<Placed> = Vec::new();
    let mut stack: Vec<JsonEntry<'_>> = values
        .iter()
        .rev()
        .map(|(pointer, value): &(String, Value)| {
            (value, pointer.clone(), model, None, root_base.clone())
        })
        .collect();
    while let Some((value, pointer, parent, resource, base)) = stack.pop() {
        let Value::Object(object) = value else {
            continue;
        };
        let top: bool = pointer.is_empty();
        if !top && object.contains_key("$schema") {
            scope.own_schemas.push(pointer.clone());
        }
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
                // The root's base URI is already `root_base`.
                Some(_) if top => (Some(value), base),
                Some(id) => {
                    let placed: Placed = resource_uri::place(&base, id).ok()?;
                    scope.resources.push((placed.clone(), pointer.clone()));
                    (Some(value), placed)
                }
                None => (resource, base),
            };
        let index: usize = scope
            .resources
            .iter()
            .rposition(|(placed, _): &(Placed, String)| *placed == base)?;
        let anchored: bool = defines("$recursiveAnchor") && has_recursive_anchor(value);
        scope
            .recursive_anchors
            .entry(pointer.clone())
            .or_insert(anchored);
        if (top || scope.resources[index].1 == pointer) && anchored {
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

#[cfg(test)]
mod tests {
    use super::holds_recursive_ref;
    use crate::json_schema::{JsonSchema, Schema};
    use std::collections::BTreeMap;

    /// Whether [`holds_recursive_ref`] finds a `$recursiveRef` in the model `body` with the
    /// definitions `definitions`.
    fn holds(body: serde_json::Value, definitions: serde_json::Value) -> bool {
        let body: JsonSchema = serde_json::from_value(body).expect("a schema");
        let definitions: BTreeMap<String, Schema> =
            serde_json::from_value(definitions).expect("definitions");
        holds_recursive_ref(&body, &definitions)
    }

    #[test]
    fn holds_recursive_ref_finds_one_in_every_typed_and_raw_place() {
        let places: [(serde_json::Value, serde_json::Value); 10] = [
            (
                serde_json::json!({"$recursiveRef": "#"}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"properties": {"a": {"$recursiveRef": "#"}}}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"$defs": {"A": {"$recursiveRef": "#"}}}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"items": {"allOf": [{"$recursiveRef": "#"}]}}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"additionalProperties": {"$recursiveRef": "#"}}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"anyOf": [true, {"oneOf": [{"$recursiveRef": "#"}]}]}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"prefixItems": [{"$recursiveRef": "#"}]}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"x-k": {"a": [{"$recursiveRef": "#"}]}}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({}),
                serde_json::json!({"A": {"$recursiveRef": "#"}}),
            ),
            (
                serde_json::json!({}),
                serde_json::json!({"A": {"definitions": {"B": {"$recursiveRef": "#"}}}}),
            ),
        ];
        let expected: Vec<bool> = vec![true; places.len()];
        let actual: Vec<bool> = places
            .into_iter()
            .map(|(body, definitions)| holds(body, definitions))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn holds_recursive_ref_finds_none_without_one_or_in_instance_data() {
        let places: [(serde_json::Value, serde_json::Value); 4] = [
            (serde_json::json!({}), serde_json::json!({})),
            (
                serde_json::json!({"properties": {"a": {"$ref": "#", "$recursiveAnchor": true}}}),
                serde_json::json!({"A": true, "B": {"type": "string"}}),
            ),
            (
                serde_json::json!({"const": {"$recursiveRef": "#"}}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"enum": [{"$recursiveRef": "#"}], "default": {"$recursiveRef": "#"}}),
                serde_json::json!({}),
            ),
        ];
        let expected: Vec<bool> = vec![false; places.len()];
        let actual: Vec<bool> = places
            .into_iter()
            .map(|(body, definitions)| holds(body, definitions))
            .collect();
        assert_eq!(expected, actual);
    }
}
