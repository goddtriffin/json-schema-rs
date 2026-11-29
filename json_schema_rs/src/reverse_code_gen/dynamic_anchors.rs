//! Keeps a `$dynamicAnchor` that [`SchemaGenerator::inline_subschema`] moves into the enclosing
//! resource from changing how another resource's `$dynamicRef` resolves (#334).
//!
//! A `$dynamicRef` resolves to the outermost resource in the dynamic scope that declares its
//! anchor (2020-12 core §8.2.3.2). An inlined body joins the resource it is written in, which
//! for the document root is outermost in every dynamic scope, so its `$dynamicAnchor` would
//! capture the `$dynamicRef` of every other resource that declares the same name. A standalone
//! schema is the outermost resource of its own dynamic scope, so its own `$dynamicAnchor` acts as
//! a plain anchor unless something it reaches can resolve through it dynamically: a nested
//! resource of it that declares the same name, or a resource outside the document it refers to.
//! [`downgrade`] writes each one that nothing can use dynamically as `$anchor`; the others are
//! kept, and [`report_clashes`] reports a kept one that another resource of the finished
//! document also declares.
//!
//! [`SchemaGenerator::inline_subschema`]: super::SchemaGenerator::inline_subschema

use super::{
    REFERENCE_KEYWORDS, Reading, RefNode, ReverseCodeGenError, anchors, escape_pointer_token,
    push_raw_by_tables, resource_uri, to_json,
};
use crate::json_schema::{Dialect, JsonSchema, Schema, SpecVersion, SubschemaPosition};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// What in a standalone schema could resolve through its own `$dynamicAnchor`s dynamically.
#[derive(Debug, Default)]
pub(super) struct DynamicUse {
    /// The `$dynamicAnchor` names a nested resource of it declares.
    nested: BTreeSet<String>,
    /// Whether it holds a reference that is not a same-document fragment, which may reach a
    /// resource outside the document.
    remote: bool,
    /// Its nested resources (hoisted `$defs` entries with `$id` too), as JSON.
    resources: Vec<Value>,
}

impl DynamicUse {
    /// The nested resources of the standalone schema, as JSON.
    pub(super) fn into_resources(self) -> Vec<Value> {
        self.resources
    }
}

/// A `$dynamicAnchor` an inlined schema keeps, and the resource it is kept in.
#[derive(Debug, Clone)]
pub(super) struct KeptDynamicAnchor {
    pub(super) anchor: String,
    /// Whether it is kept in the document root resource.
    pub(super) in_document: bool,
    /// The `$id` (as written) of the resource it is kept in, if that has one.
    pub(super) id: Option<String>,
    /// The nested resources of the standalone schema, which may declare it too.
    pub(super) own_resources: Vec<Value>,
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

    fn remove(&mut self, keyword: &str) {
        match self {
            Object::Typed(schema) => {
                schema.extensions.remove(keyword);
            }
            Object::Raw(object) => {
                object.remove(keyword);
            }
        }
    }

    fn insert(&mut self, keyword: &str, value: Value) {
        match self {
            Object::Typed(schema) => {
                schema.extensions.insert(keyword.to_string(), value);
            }
            Object::Raw(object) => {
                object.insert(keyword.to_string(), value);
            }
        }
    }

    /// Whether it holds a reference ([`REFERENCE_KEYWORDS`]) that is not a same-document
    /// fragment (`#...` or empty).
    fn refers_outside(&self) -> bool {
        let outside = |reference: &str| !reference.is_empty() && !reference.starts_with('#');
        let typed_ref: Option<&str> = match self {
            Object::Typed(schema) => schema.ref_.as_deref(),
            Object::Raw(_) => None,
        };
        typed_ref.is_some_and(outside)
            || REFERENCE_KEYWORDS
                .iter()
                .filter_map(|keyword: &&str| self.get(keyword).and_then(Value::as_str))
                .any(outside)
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

/// Whether a schema read as `reading` has the keyword `$dynamicAnchor`.
fn has_dynamic_anchor(reading: Reading) -> bool {
    reading
        .dialect
        .is_some_and(|dialect: Dialect| dialect.keyword("$dynamicAnchor").is_some())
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
            if inside
                && has_dynamic_anchor(reading)
                && let Some(name) = object.get("$dynamicAnchor").and_then(Value::as_str)
            {
                found.nested.insert(name.to_string());
            }
            found.remote |= object.refers_outside();
            Some((false, inside))
        },
    );
    found
}

/// Writes each `$dynamicAnchor` in `moved` (a schema an inlined standalone schema moves into the
/// enclosing resource, outside its nested resources) that nothing in `found` can resolve through
/// dynamically as `$anchor` of its name (or drops it beside an `$anchor` or fragment `$id` of
/// that name), and adds the name of every other one to `kept`. A schema that already has an
/// `$anchor` or a fragment `$id` of another name keeps its `$dynamicAnchor`, since a schema
/// declares one `$anchor`.
pub(super) fn downgrade(
    moved: RefNode<'_>,
    target: Option<SpecVersion>,
    found: &DynamicUse,
    kept: &mut Vec<String>,
) {
    walk(
        moved,
        moved_reading(target),
        (),
        |object: &mut Object<'_>, reading: Reading, ()| {
            if object.id().is_some_and(resource_uri::starts_resource) {
                return None;
            }
            let Some(name) = object
                .get("$dynamicAnchor")
                .and_then(Value::as_str)
                .filter(|_| has_dynamic_anchor(reading))
                .map(str::to_string)
            else {
                return Some(());
            };
            let anchor: Option<&Value> = object.get("$anchor");
            let fragment: Option<&str> = object
                .id()
                .and_then(|id: &str| id.split_once('#'))
                .map(|(_, fragment): (&str, &str)| fragment)
                .filter(|fragment: &&str| !fragment.is_empty());
            let same_name: bool = anchor.is_none_or(|anchor| anchor.as_str() == Some(&name))
                && fragment.is_none_or(|fragment| fragment == name);
            if found.remote || found.nested.contains(&name) || !same_name {
                kept.push(name);
                return Some(());
            }
            let declared: bool = anchor.is_some() || fragment.is_some();
            object.remove("$dynamicAnchor");
            if !declared {
                object.insert("$anchor", Value::String(name));
            }
            Some(())
        },
    );
}

/// One `$dynamicAnchor` of a kept name in the finished document.
struct Declaration {
    anchor: String,
    pointer: String,
    resource: usize,
}

/// A schema resource of the finished document: its `$id` as written and its JSON.
struct Resource<'a> {
    id: Option<&'a str>,
    value: &'a Value,
}

/// A schema object's subschemas in document order, each with its JSON Pointer (under
/// `pointer`), how it is read and the index of the resource it is in.
fn subschemas<'a>(
    object: &'a serde_json::Map<String, Value>,
    pointer: &str,
    reading: Reading,
    resource: usize,
) -> Vec<(&'a Value, String, Reading, usize)> {
    let mut children: Vec<(&Value, String, Reading, usize)> = Vec::new();
    for (keyword, child) in object {
        let Some(position) = reading.tables.position(keyword) else {
            continue;
        };
        let at: String = format!("{pointer}/{}", escape_pointer_token(keyword));
        match (position, child) {
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                children.extend(
                    items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| (item, format!("{at}/{index}"), reading, resource)),
                );
            }
            (SubschemaPosition::Map, Value::Object(entries)) => {
                children.extend(entries.iter().map(|(key, entry)| {
                    let at: String = format!("{at}/{}", escape_pointer_token(key));
                    (entry, at, reading, resource)
                }));
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                children.push((child, at, reading, resource));
            }
            (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
        }
    }
    children
}

/// Reports a [`ReverseCodeGenError::DynamicAnchorClash`] for each `kept` anchor that a schema
/// resource of the finished 2020-12 model (`body` with `definitions` under `path`) declares
/// outside the resource it is kept in and the standalone schema's own nested resources.
pub(super) fn report_clashes(
    kept: &[KeptDynamicAnchor],
    path: &str,
    body: &JsonSchema,
    definitions: &BTreeMap<String, Schema>,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    if kept.is_empty() {
        return;
    }
    let names: BTreeSet<&str> = kept.iter().map(|kept| kept.anchor.as_str()).collect();
    let body: Value = to_json(body);
    let definitions: Vec<(String, Value)> = definitions
        .iter()
        .map(|(name, schema)| {
            let pointer: String = format!("{path}/{}", escape_pointer_token(name));
            (pointer, to_json(schema))
        })
        .collect();
    let mut resources: Vec<Resource<'_>> = vec![Resource {
        id: body.get("$id").and_then(Value::as_str),
        value: &body,
    }];
    let mut declarations: Vec<Declaration> = Vec::new();
    let top: Reading = moved_reading(Some(SpecVersion::Draft202012));
    let mut stack: Vec<(&Value, String, Reading, usize)> = definitions
        .iter()
        .rev()
        .map(|(pointer, value)| (value, pointer.clone(), top, 0))
        .collect();
    stack.push((&body, String::new(), top, 0));
    let mut root: bool = true;
    while let Some((value, pointer, parent, resource)) = stack.pop() {
        let Value::Object(object) = value else {
            continue;
        };
        let reading: Reading = Reading::of(object.get("$schema").and_then(Value::as_str), parent);
        let id: Option<&str> = object.get("$id").and_then(Value::as_str);
        let resource: usize = if !root && id.is_some_and(resource_uri::starts_resource) {
            resources.push(Resource { id, value });
            resources.len() - 1
        } else {
            resource
        };
        root = false;
        if has_dynamic_anchor(reading)
            && let Some(name) = object.get("$dynamicAnchor").and_then(Value::as_str)
            && names.contains(name)
        {
            declarations.push(Declaration {
                anchor: name.to_string(),
                pointer: pointer.clone(),
                resource,
            });
        }
        stack.extend(
            subschemas(object, &pointer, reading, resource)
                .into_iter()
                .rev(),
        );
    }
    for claim in kept {
        let lands = |resource: usize| -> bool {
            (claim.in_document && resource == 0)
                || claim.id.is_some() && resources[resource].id == claim.id.as_deref()
        };
        let own = |resource: usize| -> bool {
            claim
                .own_resources
                .iter()
                .any(|value: &Value| value == resources[resource].value)
        };
        let of_name = || {
            declarations
                .iter()
                .filter(|declaration| declaration.anchor == claim.anchor)
        };
        let Some(kept_at) = of_name().find(|declaration| lands(declaration.resource)) else {
            continue;
        };
        for other in of_name().filter(|d| !lands(d.resource) && !own(d.resource)) {
            let error: ReverseCodeGenError = ReverseCodeGenError::DynamicAnchorClash {
                anchor: claim.anchor.clone(),
                kept: kept_at.pointer.clone(),
                other: other.pointer.clone(),
            };
            if !errors.contains(&error) {
                errors.push(error);
            }
        }
    }
}
