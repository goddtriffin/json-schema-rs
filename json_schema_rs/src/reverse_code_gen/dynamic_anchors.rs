//! Keeps a `$dynamicAnchor` that [`SchemaGenerator::inline_subschema`] moves into the enclosing
//! resource from changing how another resource's `$dynamicRef` resolves (#334).
//!
//! A `$dynamicRef` whose initial target is a `$dynamicAnchor` of its name resolves to the
//! outermost resource in the dynamic scope that declares that name (2020-12 core §8.2.3.2). An
//! inlined body joins the resource it is written in, so a `$dynamicAnchor` it moves there can
//! **capture** the `$dynamicRef` of another resource whose dynamic scope the landing resource
//! can be in. Such an anchor stays dynamic by default, so a schema that `$ref`s the inlined one
//! can still extend it. [`settle`] rewrites only an anchor that something in the finished
//! document captures: as an `$anchor` of its name, dropped beside one, or wrapped in an `allOf`
//! beside an anchor of another name. When the inlined schema needs the anchor dynamic itself
//! (one of its nested resources resolves through it, or it refers outside the document), no
//! rewrite keeps both meanings, and that is a [`ReverseCodeGenError::DynamicAnchorClash`].
//!
//! [`SchemaGenerator::inline_subschema`]: super::SchemaGenerator::inline_subschema

use super::{
    REFERENCE_KEYWORDS, Reading, RefNode, ReverseCodeGenError, anchors, escape_pointer_token,
    push_raw_by_tables, resource_uri, to_json,
};
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::{Dialect, JsonSchema, Schema, SpecVersion, SubschemaPosition};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// What in a standalone schema could resolve through its own `$dynamicAnchor`s dynamically.
#[derive(Debug, Default)]
pub(super) struct DynamicUse {
    /// The `$dynamicAnchor` names a nested resource of it declares.
    nested: BTreeSet<String>,
    /// The plain names a `$dynamicRef` in a nested resource of it refers to.
    nested_refs: BTreeSet<String>,
    /// Whether it holds a reference that is not a same-document fragment, which may reach a
    /// resource outside the document.
    remote: bool,
    /// Those references outside its nested resources, as written.
    moved_remote: BTreeSet<String>,
    /// Its nested resources (hoisted `$defs` entries with `$id` too), as JSON.
    resources: Vec<Value>,
}

impl DynamicUse {
    /// The claim of each of `names` (`$dynamicAnchor`s the standalone schema moves) kept in a
    /// resource: the document root when `in_document`, else the one whose `$id` is `id`.
    pub(super) fn claims(
        &self,
        names: &[String],
        in_document: bool,
        id: Option<&String>,
    ) -> Vec<KeptDynamicAnchor> {
        names
            .iter()
            .map(|anchor: &String| KeptDynamicAnchor {
                anchor: anchor.clone(),
                in_document,
                id: id.cloned(),
                needs_dynamic: self.remote
                    || (self.nested.contains(anchor) && self.nested_refs.contains(anchor)),
                own_resources: self.resources.clone(),
                own_remote: self.moved_remote.clone(),
            })
            .collect()
    }
}

/// A `$dynamicAnchor` an inlined schema moves into a resource, which [`settle`] keeps unless
/// something captures it.
#[derive(Debug, Clone)]
pub(super) struct KeptDynamicAnchor {
    anchor: String,
    /// Whether it is kept in the document root resource.
    in_document: bool,
    /// The `$id` (as written) of the resource it is kept in, if that has one.
    id: Option<String>,
    /// Whether the inlined schema itself may resolve through it dynamically, so writing it as
    /// `$anchor` would change what that schema means.
    needs_dynamic: bool,
    /// The nested resources of the standalone schema, as JSON: a `$dynamicRef` in one already
    /// had the anchor in its dynamic scope.
    own_resources: Vec<Value>,
    /// The references outside the document that the standalone schema moves along, as written.
    own_remote: BTreeSet<String>,
}

/// A schema object [`walk`] visits.
enum Object<'a> {
    Typed(&'a mut JsonSchema),
    Raw(&'a mut serde_json::Map<String, Value>),
}

impl Object<'_> {
    fn get(&self, keyword: &str) -> Option<&Value> {
        match self {
            Object::Typed(schema) => schema.extensions.get(keyword),
            Object::Raw(object) => object.get(keyword),
        }
    }

    fn id(&self) -> Option<&str> {
        match self {
            Object::Typed(schema) => schema.id.as_deref(),
            Object::Raw(object) => object.get("$id").and_then(Value::as_str),
        }
    }

    /// Its references ([`REFERENCE_KEYWORDS`]) that are not a same-document fragment (`#...`
    /// or empty).
    fn outside_refs(&self) -> Vec<String> {
        let typed_ref: Option<&str> = match self {
            Object::Typed(schema) => schema.ref_.as_deref(),
            Object::Raw(_) => None,
        };
        typed_ref
            .into_iter()
            .chain(
                REFERENCE_KEYWORDS
                    .iter()
                    .filter_map(|keyword: &&str| self.get(keyword).and_then(Value::as_str)),
            )
            .filter(|reference: &&str| !reference.is_empty() && !reference.starts_with('#'))
            .map(str::to_string)
            .collect()
    }

    fn to_json(&self) -> Value {
        match self {
            Object::Typed(schema) => to_json(&**schema),
            Object::Raw(object) => Value::Object((**object).clone()),
        }
    }
}

/// How the model reads a schema moved into it on `target`: in the target's dialect (the
/// standalone schema's own `$schema` is dropped), with the model's keyword tables.
fn moved_reading(target: Option<SpecVersion>) -> Reading {
    Reading {
        dialect: target.map(Dialect::for_spec_version),
        tables: anchors::Tables::for_model(target),
    }
}

/// Whether a schema read as `reading` has the keyword `keyword`.
fn has_keyword(reading: Reading, keyword: &str) -> bool {
    reading
        .dialect
        .is_some_and(|dialect: Dialect| dialect.keyword(keyword).is_some())
}

/// The `$id` keyword of a schema read as `reading`.
fn id_keyword(reading: Reading) -> &'static str {
    reading
        .dialect
        .map_or("$id", |dialect: Dialect| dialect.id_keyword())
}

/// Calls `visit` on every schema object in `node` with how it is read and the state its parent
/// gave, and descends into its subschemas (found as [`push_raw_by_tables`] finds them) with the
/// state `visit` returns, or not at all when it returns `None`. The top node is read as
/// `reading`, ignoring its own `$schema`.
fn walk<S: Copy>(
    node: RefNode<'_>,
    reading: Reading,
    state: S,
    mut visit: impl FnMut(&mut Object<'_>, Reading, S) -> Option<S>,
) {
    let mut stack: Vec<(RefNode<'_>, Reading, S, bool)> = vec![(node, reading, state, true)];
    while let Some((node, parent, state, top)) = stack.pop() {
        let mut children: Vec<(RefNode<'_>, Reading)> = Vec::new();
        let child: S = match node {
            RefNode::Typed(schema) => {
                let reading: Reading = if top {
                    parent
                } else {
                    Reading::of(schema.schema.as_deref(), parent)
                };
                let Some(child) = visit(&mut Object::Typed(&mut *schema), reading, state) else {
                    continue;
                };
                let (subschemas, extensions) = schema.subschemas_mut();
                for (keyword, value) in extensions {
                    push_raw_by_tables(reading, keyword, value, &mut children);
                }
                children.extend(
                    subschemas
                        .into_iter()
                        .map(|schema: &mut JsonSchema| (RefNode::Typed(schema), reading)),
                );
                child
            }
            RefNode::Raw(value) => {
                let Value::Object(object) = value else {
                    continue;
                };
                let reading: Reading = if top {
                    parent
                } else {
                    Reading::of(object.get("$schema").and_then(Value::as_str), parent)
                };
                let Some(child) = visit(&mut Object::Raw(&mut *object), reading, state) else {
                    continue;
                };
                for (keyword, value) in object.iter_mut() {
                    push_raw_by_tables(reading, keyword, value, &mut children);
                }
                child
            }
        };
        stack.extend(
            children
                .into_iter()
                .map(|(node, reading)| (node, reading, child, false)),
        );
    }
}

/// What in the standalone schema `schema` (not itself a resource) could resolve through its own
/// `$dynamicAnchor`s dynamically, read as the model reads it on `target`.
pub(super) fn dynamic_use(schema: &mut JsonSchema, target: Option<SpecVersion>) -> DynamicUse {
    let mut found: DynamicUse = DynamicUse::default();
    walk(
        RefNode::Typed(schema),
        moved_reading(target),
        (true, false),
        |object: &mut Object<'_>, reading: Reading, (top, inside): (bool, bool)| {
            let starts: bool = !top && object.id().is_some_and(resource_uri::starts_resource);
            if starts {
                found.resources.push(object.to_json());
            }
            let inside: bool = inside || starts;
            if inside && has_keyword(reading, "$dynamicAnchor") {
                if let Some(name) = object.get("$dynamicAnchor").and_then(Value::as_str) {
                    found.nested.insert(name.to_string());
                }
                if let Some((_, name)) = object
                    .get("$dynamicRef")
                    .and_then(Value::as_str)
                    .and_then(|reference: &str| reference.split_once('#'))
                {
                    found.nested_refs.insert(name.to_string());
                }
            }
            let outside: Vec<String> = object.outside_refs();
            found.remote |= !outside.is_empty();
            if !inside {
                found.moved_remote.extend(outside);
            }
            Some((false, inside))
        },
    );
    found
}

/// Adds the name of each `$dynamicAnchor` in `moved` (a schema an inlined standalone schema
/// moves into the enclosing resource), outside its nested resources, to `names`.
pub(super) fn moved_anchors(
    moved: RefNode<'_>,
    target: Option<SpecVersion>,
    names: &mut Vec<String>,
) {
    walk(
        moved,
        moved_reading(target),
        (),
        |object: &mut Object<'_>, reading: Reading, ()| {
            if object.id().is_some_and(resource_uri::starts_resource) {
                return None;
            }
            if has_keyword(reading, "$dynamicAnchor")
                && let Some(name) = object.get("$dynamicAnchor").and_then(Value::as_str)
            {
                names.push(name.to_string());
            }
            Some(())
        },
    );
}

/// A schema object of the finished document.
struct Node {
    /// Which of the roots (the body, then each definition) it is in.
    root: usize,
    /// Its JSON Pointer under that root.
    local: String,
    /// Its JSON Pointer in the finished document.
    pointer: String,
    resource: usize,
    reading: Reading,
}

/// A schema resource of the finished document.
struct Resource {
    /// Its `$id` as written (none for the document root without one).
    id: Option<String>,
    /// Its URI under each placeholder document base.
    placed: resource_uri::Placed,
    /// The JSON Pointer of its root in the finished document.
    pointer: String,
    /// The resource it is embedded in.
    parent: Option<usize>,
    value: Value,
}

/// Where a reference leads.
#[derive(Clone, Copy)]
enum Target {
    /// A schema object, and the resource the reference's fragment is read in.
    Node(usize, usize),
    /// Outside the document, or nowhere this walk can tell.
    Remote,
    /// Inside the document, to nothing.
    Dangling,
}

/// The finished model as a graph: its schema objects, resources, and what refers to what.
struct Graph<'v> {
    roots: Vec<&'v Value>,
    nodes: Vec<Node>,
    by_pointer: BTreeMap<String, usize>,
    resources: Vec<Resource>,
    /// Each node's subschemas the evaluation applies in place (not its definitions).
    applied: Vec<Vec<usize>>,
    /// Each node's references: keyword, value as written and where it leads.
    refs: Vec<Vec<(&'static str, String, Target)>>,
    /// The nodes declaring each `$dynamicAnchor` name.
    dynamic_anchors: BTreeMap<String, Vec<usize>>,
}

/// Whether `keyword` holds definitions, which the evaluation does not apply in place.
fn is_definitions(keyword: &str) -> bool {
    keyword == "$defs" || keyword == "definitions"
}

/// A schema object's subschemas in document order, each with its JSON Pointer (under
/// `pointer`) and whether the evaluation applies it in place.
fn subschemas<'a>(
    object: &'a serde_json::Map<String, Value>,
    pointer: &str,
    reading: Reading,
) -> Vec<(&'a Value, String, bool)> {
    let mut children: Vec<(&Value, String, bool)> = Vec::new();
    for (keyword, child) in object {
        let Some(position) = reading.tables.position(keyword) else {
            continue;
        };
        let applied: bool = !is_definitions(keyword);
        let at: String = format!("{pointer}/{}", escape_pointer_token(keyword));
        match (position, child) {
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                children.extend(
                    items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| (item, format!("{at}/{index}"), applied)),
                );
            }
            (SubschemaPosition::Map, Value::Object(entries)) => {
                children.extend(entries.iter().map(|(key, entry)| {
                    (
                        entry,
                        format!("{at}/{}", escape_pointer_token(key)),
                        applied,
                    )
                }));
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                children.push((child, at, applied));
            }
            (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
        }
    }
    children
}

/// The placeholder document bases deep enough for every `$id` in `roots`.
fn bases(roots: &[&Value]) -> resource_uri::Placed {
    let mut ids: Vec<&str> = Vec::new();
    let mut objects: usize = 0;
    let mut stack: Vec<&Value> = roots.to_vec();
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(object) => {
                objects += 1;
                ids.extend(
                    ["$id", "id"]
                        .iter()
                        .filter_map(|keyword: &&str| object.get(*keyword).and_then(Value::as_str)),
                );
                stack.extend(object.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    resource_uri::placeholder_bases(resource_uri::placeholder_depth(ids.into_iter(), objects))
}

/// One schema object [`Graph::read`] has yet to read.
struct Pending<'v> {
    value: &'v Value,
    root: usize,
    local: String,
    pointer: String,
    parent: Reading,
    /// The resource it is embedded in; none for the document root.
    within: Option<usize>,
    /// The node it is a subschema of, and whether that applies it in place; none for a root.
    parent_node: Option<(usize, bool)>,
}

impl<'v> Graph<'v> {
    /// Reads `roots`, each a schema object with its JSON Pointer in the finished document; the
    /// first is the document root and the others are in its resource.
    fn read(roots: &[(String, &'v Value)]) -> Graph<'v> {
        let values: Vec<&Value> = roots.iter().map(|(_, value)| *value).collect();
        let bases: resource_uri::Placed = bases(&values);
        let mut graph: Graph<'v> = Graph {
            roots: values,
            nodes: Vec::new(),
            by_pointer: BTreeMap::new(),
            resources: Vec::new(),
            applied: Vec::new(),
            refs: Vec::new(),
            dynamic_anchors: BTreeMap::new(),
        };
        let top: Reading = moved_reading(Some(SpecVersion::Draft202012));
        let mut stack: Vec<Pending<'v>> = roots
            .iter()
            .enumerate()
            .rev()
            .map(|(root, (pointer, value))| Pending {
                value,
                root,
                local: String::new(),
                pointer: pointer.clone(),
                parent: top,
                within: (root > 0).then_some(0),
                parent_node: None,
            })
            .collect();
        let mut pending_refs: Vec<(usize, &'static str, String)> = Vec::new();
        while let Some(pending) = stack.pop() {
            let Value::Object(object) = pending.value else {
                continue;
            };
            let reading: Reading = Reading::of(
                object.get("$schema").and_then(Value::as_str),
                pending.parent,
            );
            let id: Option<&str> = object
                .get(id_keyword(reading))
                .and_then(Value::as_str)
                .filter(|id: &&str| resource_uri::starts_resource(id));
            let resource: usize = graph.enter(&bases, &pending, id);
            let node: usize = graph.nodes.len();
            graph.by_pointer.insert(pending.pointer.clone(), node);
            graph.applied.push(Vec::new());
            graph.refs.push(Vec::new());
            if let Some((parent, true)) = pending.parent_node {
                graph.applied[parent].push(node);
            }
            if has_keyword(reading, "$dynamicAnchor")
                && let Some(name) = object.get("$dynamicAnchor").and_then(Value::as_str)
            {
                graph
                    .dynamic_anchors
                    .entry(name.to_string())
                    .or_default()
                    .push(node);
            }
            for keyword in REFERENCE_KEYWORDS {
                if has_keyword(reading, keyword)
                    && let Some(reference) = object.get(keyword).and_then(Value::as_str)
                {
                    pending_refs.push((node, keyword, reference.to_string()));
                }
            }
            for (child, local, applied) in subschemas(object, &pending.local, reading)
                .into_iter()
                .rev()
            {
                let pointer: String =
                    format!("{}{}", pending.pointer, &local[pending.local.len()..]);
                stack.push(Pending {
                    value: child,
                    root: pending.root,
                    local,
                    pointer,
                    parent: reading,
                    within: Some(resource),
                    parent_node: Some((node, applied)),
                });
            }
            graph.nodes.push(Node {
                root: pending.root,
                local: pending.local,
                pointer: pending.pointer,
                resource,
                reading,
            });
        }
        for (node, keyword, reference) in pending_refs {
            let target: Target = graph.resolve(node, &reference);
            graph.refs[node].push((keyword, reference, target));
        }
        graph
    }

    /// The resource of `pending`'s node: a new one when it is a root or declares `id`.
    fn enter(
        &mut self,
        bases: &resource_uri::Placed,
        pending: &Pending<'v>,
        id: Option<&str>,
    ) -> usize {
        match (pending.within, id) {
            (None, id) => {
                let placed: resource_uri::Placed = id
                    .and_then(|id: &str| resource_uri::place(bases, id).ok())
                    .unwrap_or_else(|| bases.clone());
                self.push_resource(id, placed, &pending.pointer, None, pending.value)
            }
            (Some(enclosing), Some(id)) => {
                let placed: resource_uri::Placed =
                    resource_uri::place(&self.resources[enclosing].placed, id)
                        .unwrap_or_else(|_| self.resources[enclosing].placed.clone());
                self.push_resource(
                    Some(id),
                    placed,
                    &pending.pointer,
                    Some(enclosing),
                    pending.value,
                )
            }
            (Some(enclosing), None) => enclosing,
        }
    }

    fn push_resource(
        &mut self,
        id: Option<&str>,
        placed: resource_uri::Placed,
        pointer: &str,
        parent: Option<usize>,
        value: &Value,
    ) -> usize {
        self.resources.push(Resource {
            id: id.map(str::to_string),
            placed,
            pointer: pointer.to_string(),
            parent,
            value: value.clone(),
        });
        self.resources.len() - 1
    }

    /// Where `reference`, written in `node`, leads.
    fn resolve(&self, node: usize, reference: &str) -> Target {
        let from: &resource_uri::Placed = &self.resources[self.nodes[node].resource].placed;
        let Ok(resolved) = resource_uri::place(from, reference) else {
            return Target::Remote;
        };
        let Some(resource) = self
            .resources
            .iter()
            .position(|resource: &Resource| resource.placed == resolved)
        else {
            return Target::Remote;
        };
        let fragment: &str = reference
            .split_once('#')
            .map_or("", |(_, fragment): (&str, &str)| fragment);
        let found: Option<usize> = if fragment.is_empty() {
            self.by_pointer
                .get(&self.resources[resource].pointer)
                .copied()
        } else if fragment.starts_with('/') {
            fragment_to_pointer(fragment).and_then(|pointer| {
                let at: String = format!("{}{pointer}", self.resources[resource].pointer);
                self.by_pointer.get(&at).copied()
            })
        } else {
            (0..self.nodes.len()).find(|candidate: &usize| {
                self.nodes[*candidate].resource == resource
                    && self.declares_anchor(*candidate, fragment)
            })
        };
        found.map_or(Target::Dangling, |target: usize| {
            Target::Node(target, resource)
        })
    }

    fn object(&self, node: usize) -> Option<&'v serde_json::Map<String, Value>> {
        let node: &Node = &self.nodes[node];
        self.roots[node.root]
            .pointer(&node.local)
            .and_then(Value::as_object)
    }

    /// Whether `node` declares the plain-name anchor `name`.
    fn declares_anchor(&self, node: usize, name: &str) -> bool {
        let Some(object) = self.object(node) else {
            return false;
        };
        let reading: Reading = self.nodes[node].reading;
        let named = |keyword: &str| -> bool {
            has_keyword(reading, keyword)
                && object.get(keyword).and_then(Value::as_str) == Some(name)
        };
        named("$anchor")
            || named("$dynamicAnchor")
            || object
                .get(id_keyword(reading))
                .and_then(Value::as_str)
                .and_then(|id: &str| id.split_once('#'))
                .is_some_and(|(resource, fragment): (&str, &str)| {
                    resource.is_empty() && fragment == name
                })
    }

    /// The anchor name a `$dynamicRef` `reference` resolves through dynamically: its fragment,
    /// when its initial target `target` declares it as `$dynamicAnchor`.
    fn bookend<'r>(&self, reference: &'r str, target: usize) -> Option<&'r str> {
        let (_, name) = reference.split_once('#')?;
        let object: &serde_json::Map<String, Value> = self.object(target)?;
        (!name.starts_with('/')
            && has_keyword(self.nodes[target].reading, "$dynamicAnchor")
            && object.get("$dynamicAnchor").and_then(Value::as_str) == Some(name))
        .then_some(name)
    }

    /// The resources that can be in the dynamic scope of each node: the ones it is embedded
    /// in, and every one on an evaluation path that reaches it through applied subschemas,
    /// references and the dynamic jumps of `$dynamicRef`s.
    fn scopes(&self) -> Vec<BTreeSet<usize>> {
        let mut scopes: Vec<BTreeSet<usize>> = self
            .nodes
            .iter()
            .map(|node: &Node| {
                let mut enclosing: BTreeSet<usize> = BTreeSet::new();
                let mut at: Option<usize> = Some(node.resource);
                while let Some(current) = at {
                    enclosing.insert(current);
                    at = self.resources[current].parent;
                }
                enclosing
            })
            .collect();
        let mut work: Vec<usize> = (0..self.nodes.len()).rev().collect();
        while let Some(node) = work.pop() {
            let mut next: Vec<usize> = self.applied[node].clone();
            for (keyword, reference, target) in &self.refs[node] {
                let Target::Node(target, _) = *target else {
                    continue;
                };
                next.push(target);
                if *keyword == "$dynamicRef"
                    && let Some(name) = self.bookend(reference, target)
                {
                    next.extend(self.dynamic_anchors.get(name).into_iter().flatten().filter(
                        |anchor: &&usize| scopes[node].contains(&self.nodes[**anchor].resource),
                    ));
                }
            }
            for successor in next {
                if !scopes[node].is_subset(&scopes[successor]) {
                    let added: BTreeSet<usize> = scopes[node].clone();
                    scopes[successor].extend(added);
                    work.push(successor);
                }
            }
        }
        scopes
    }

    /// The first node (in document order) whose reference the kept `$dynamicAnchor` copy `copy`
    /// of `claim` would capture: a bookended `$dynamicRef` of its name in another resource, or
    /// a reference outside the document, in a node its resource can be in the dynamic scope of.
    fn capture(
        &self,
        scopes: &[BTreeSet<usize>],
        claim: &KeptDynamicAnchor,
        copy: usize,
    ) -> Option<usize> {
        let resource: usize = self.nodes[copy].resource;
        let own = |at: usize| -> bool {
            claim
                .own_resources
                .iter()
                .any(|value: &Value| *value == self.resources[at].value)
        };
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by(|a: &usize, b: &usize| {
            (self.nodes[*a].root, &self.nodes[*a].local)
                .cmp(&(self.nodes[*b].root, &self.nodes[*b].local))
        });
        order.into_iter().find(|node: &usize| {
            let at: usize = self.nodes[*node].resource;
            !own(at)
                && scopes[*node].contains(&resource)
                && self.refs[*node]
                    .iter()
                    .any(|(keyword, reference, target)| match *target {
                        Target::Node(target, _) => {
                            *keyword == "$dynamicRef"
                                && self.nodes[target].resource != resource
                                && self.bookend(reference, target) == Some(claim.anchor.as_str())
                        }
                        Target::Remote => !(at == resource && claim.own_remote.contains(reference)),
                        Target::Dangling => false,
                    })
        })
    }
}

/// Writes the `$dynamicAnchor` of `object` as an `$anchor` of its name `name`: dropped beside an
/// `$anchor` or fragment `$id` of that name, renamed when there is neither, and otherwise kept
/// on a wrapper whose `allOf` holds every keyword of `object` but the resource's own (`$schema`,
/// a resource `$id`, definitions). Returns whether it wrapped.
fn downgrade(object: &mut serde_json::Map<String, Value>, name: &str) -> bool {
    object.remove("$dynamicAnchor");
    let anchor: Option<&str> = object.get("$anchor").and_then(Value::as_str);
    let id: Option<&str> = object.get("$id").and_then(Value::as_str);
    let fragment: Option<&str> = id
        .and_then(|id: &str| id.split_once('#'))
        .map(|(_, fragment): (&str, &str)| fragment)
        .filter(|fragment: &&str| !fragment.is_empty());
    if anchor == Some(name) || fragment == Some(name) {
        return false;
    }
    if anchor.is_none() && fragment.is_none() {
        object.insert("$anchor".to_string(), Value::String(name.to_string()));
        return false;
    }
    let starts: bool = id.is_some_and(resource_uri::starts_resource);
    let mut wrapper: serde_json::Map<String, Value> = serde_json::Map::new();
    for keyword in ["$schema", "$id", "$defs", "definitions"] {
        if (keyword != "$id" || starts)
            && let Some(value) = object.remove(keyword)
        {
            wrapper.insert(keyword.to_string(), value);
        }
    }
    wrapper.insert("$anchor".to_string(), Value::String(name.to_string()));
    wrapper.insert(
        "allOf".to_string(),
        Value::Array(vec![Value::Object(std::mem::take(object))]),
    );
    *object = wrapper;
    true
}

/// `pointer` after wrapping the object at `at` (both under one root or resource): a pointer
/// into what moved into the wrapper's `allOf` (anything but its definitions) goes through it,
/// and so does the object's own when `itself`.
fn through_wrapper(pointer: &str, at: &str, itself: bool) -> Option<String> {
    let rest: &str = pointer.strip_prefix(at)?;
    if rest.is_empty() {
        return itself.then(|| format!("{at}/allOf/0"));
    }
    let token: &str = rest
        .strip_prefix('/')?
        .split('/')
        .next()
        .unwrap_or_default();
    (!is_definitions(token)).then(|| format!("{at}/allOf/0{rest}"))
}

/// The copies of `kept` to write as `$anchor` (by root and pointer under it, so in document
/// order), each with its name, its resource and its pointer in that resource.
type Captured = BTreeMap<(usize, String), (String, usize, String)>;

/// A same-document JSON Pointer ref: its holder's root and pointer under it, its keyword, the
/// reference, and the resource of its target.
type PointerRef = (usize, String, &'static str, String, usize);

/// Finds the captured copies among `kept` in `values` (reporting a clash for each one its
/// inlined schema needs dynamic), and the pointer refs to fix after a wrap.
fn find_captures(
    kept: &[KeptDynamicAnchor],
    values: &[(String, Value)],
    errors: &mut Vec<ReverseCodeGenError>,
) -> (Captured, Vec<PointerRef>) {
    let mut captured: Captured = BTreeMap::new();
    let mut pointer_refs: Vec<PointerRef> = Vec::new();
    let roots: Vec<(String, &Value)> = values
        .iter()
        .map(|(pointer, value)| (pointer.clone(), value))
        .collect();
    let graph: Graph<'_> = Graph::read(&roots);
    let scopes: Vec<BTreeSet<usize>> = graph.scopes();
    for claim in kept {
        let lands = |resource: usize| -> bool {
            (claim.in_document && resource == 0)
                || (resource != 0 && claim.id.is_some() && graph.resources[resource].id == claim.id)
        };
        let copies = graph
            .dynamic_anchors
            .get(&claim.anchor)
            .into_iter()
            .flatten()
            .copied()
            .filter(|node: &usize| lands(graph.nodes[*node].resource));
        for copy in copies {
            let Some(capture) = graph.capture(&scopes, claim, copy) else {
                continue;
            };
            let node: &Node = &graph.nodes[copy];
            if claim.needs_dynamic {
                let error: ReverseCodeGenError = ReverseCodeGenError::DynamicAnchorClash {
                    anchor: claim.anchor.clone(),
                    kept: node.pointer.clone(),
                    other: graph.nodes[capture].pointer.clone(),
                };
                if !errors.contains(&error) {
                    errors.push(error);
                }
            } else {
                let within: String =
                    node.pointer[graph.resources[node.resource].pointer.len()..].to_string();
                captured.insert(
                    (node.root, node.local.clone()),
                    (claim.anchor.clone(), node.resource, within),
                );
            }
        }
    }
    for (index, node) in graph.nodes.iter().enumerate() {
        for (keyword, reference, target) in &graph.refs[index] {
            if let Target::Node(_, resource) = *target
                && reference
                    .split_once('#')
                    .is_some_and(|(_, fragment): (&str, &str)| fragment.starts_with('/'))
            {
                pointer_refs.push((
                    node.root,
                    node.local.clone(),
                    keyword,
                    reference.clone(),
                    resource,
                ));
            }
        }
    }
    (captured, pointer_refs)
}

/// Keeps each `kept` anchor of the finished 2020-12 model (`body` with `definitions` under
/// `path`) dynamic unless it would capture a reference ([`Graph::capture`]). A captured one is
/// written as an `$anchor` ([`downgrade`]), or, when the inlined schema needs it dynamic
/// itself, reported as a [`ReverseCodeGenError::DynamicAnchorClash`].
pub(super) fn settle(
    kept: &[KeptDynamicAnchor],
    path: &str,
    body: &mut JsonSchema,
    definitions: &mut BTreeMap<String, Schema>,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    if kept.is_empty() {
        return;
    }
    let names: Vec<String> = definitions.keys().cloned().collect();
    let mut values: Vec<(String, Value)> = vec![(String::new(), to_json(&*body))];
    values.extend(definitions.iter().map(|(name, schema)| {
        let pointer: String = format!("{path}/{}", escape_pointer_token(name));
        (pointer, to_json(schema))
    }));
    let (captured, pointer_refs): (Captured, Vec<PointerRef>) =
        find_captures(kept, &values, errors);
    if captured.is_empty() {
        return;
    }
    // Innermost first, so a wrap moves no copy still to rewrite.
    let mut wrapped: Vec<(usize, String, usize, String)> = Vec::new();
    for ((root, local), (name, resource, within)) in captured.iter().rev() {
        if let Some(Value::Object(object)) = values[*root].1.pointer_mut(local)
            && downgrade(object, name)
        {
            wrapped.push((*root, local.clone(), *resource, within.clone()));
        }
    }
    for (root, mut local, keyword, reference, resource) in pointer_refs {
        let Some((prefix, fragment)) = reference.split_once('#') else {
            continue;
        };
        let Some(mut pointer) = fragment_to_pointer(fragment).map(std::borrow::Cow::into_owned)
        else {
            continue;
        };
        for (wrapped_root, at, wrapped_resource, within) in &wrapped {
            if *wrapped_root == root
                && let Some(moved) = through_wrapper(&local, at, true)
            {
                local = moved;
            }
            if *wrapped_resource == resource
                && let Some(moved) = through_wrapper(&pointer, within, false)
            {
                pointer = moved;
            }
        }
        let rewritten: String = format!("{prefix}#{}", pointer_to_fragment(&pointer));
        if rewritten != reference
            && let Some(Value::Object(object)) = values[root].1.pointer_mut(&local)
        {
            object.insert(keyword.to_string(), Value::String(rewritten));
        }
    }
    let mut values = values.into_iter().map(|(_, value)| value);
    if let Some(Ok(schema)) = values.next().map(serde_json::from_value::<JsonSchema>) {
        *body = schema;
    }
    for (value, name) in values.zip(names) {
        if let Ok(schema) = serde_json::from_value::<Schema>(value) {
            definitions.insert(name, schema);
        }
    }
}
