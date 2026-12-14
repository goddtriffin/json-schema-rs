//! The draft-03 target: the finished draft-04 document, rewritten in draft-03's keywords.
//!
//! Draft-03 (`draft-zyp-json-schema-03`) has no `allOf`, `anyOf`, `oneOf` or `not`, and spells
//! the rest of draft-04 differently. Each schema of the draft-04 document is rewritten in place:
//!
//! | draft-04 | draft-03 |
//! |---|---|
//! | `allOf` | `extends` (an array) |
//! | `anyOf` | `type` holding the schemas (draft-03 §5.1: an instance valid against one is valid) |
//! | `oneOf` whose branches no instance satisfies two of | `type` holding the schemas, as `anyOf` |
//! | `not` | `disallow` holding the schema (§5.25) |
//! | `required: ["a"]` | `"required": true` on `properties/a` (§5.7) |
//! | `multipleOf` | `divisibleBy` (§5.24) |
//! | `format` `ipv4`, `hostname` | `ip-address`, `host-name` (§5.23) |
//!
//! A schema that holds `type` and also `anyOf` or `oneOf` keeps one of them in `type` and moves
//! the others into `extends` entries (`{"type": [..]}`), as both must hold. A `$ref` draft-03
//! replaces its schema with (§5.28), so a required property whose schema is a `$ref` becomes
//! `{"extends": [{"$ref": ..}], "required": true}`. A required name with no `properties` entry
//! gets one that allows what `additionalProperties` allows (a `$ref` to it), since a name in
//! `properties` is no longer checked by `additionalProperties`.
//!
//! Every same-document `$ref` whose JSON Pointer passes through a renamed position (`allOf/0`,
//! now `extends/0`) is rewritten to the new position.
//!
//! What draft-03 cannot express is reported as
//! [`ReverseCodeGenError::UnrepresentableKeyword`]: `minProperties` and `maxProperties`, a
//! `oneOf` whose branches may overlap (draft-03's exact form would copy every branch once per
//! other branch; a branch holding `$ref` proves no disjointness), a plain-name `id` (`#a`, which
//! draft-03 does not define), an embedded `$schema` (the root's own is dropped: the written
//! metaschema's URI replaces it), a required name with no `properties` entry beside both
//! `additionalProperties` and `patternProperties` (reported as `patternProperties`), the draft-03
//! keywords `extends`, `disallow` and `divisibleBy` held as unknown keywords (draft-03 would read
//! them), and a `$ref` to a location the rewrite does not hold a schema at.

use super::error::ReverseCodeGenError;
use super::settings::TargetDialect;
use super::{escape_pointer_token, same_document_pointer};
use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Unknown keywords of a draft-04 document that draft-03 reads as keywords.
const DRAFT_03_KEYWORDS: [&str; 3] = ["extends", "disallow", "divisibleBy"];

/// Draft-04 keywords draft-03 has no form for.
const UNREPRESENTABLE: [&str; 3] = ["minProperties", "maxProperties", "$schema"];

/// The keywords whose schemas move to another position.
const MOVED: [&str; 4] = ["allOf", "anyOf", "oneOf", "not"];

/// Rewrites the draft-04 document `body` and its `definitions` (placed later under `path`) in
/// draft-03's keywords, reporting what draft-03 cannot express to `errors`.
pub(super) fn rewrite(
    body: &mut Value,
    definitions: &mut Map<String, Value>,
    path: &str,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    let mut pass: Pass = Pass {
        moved: HashMap::new(),
        schemas: HashSet::new(),
        resources: vec![Resource {
            old: String::new(),
            new: String::new(),
        }],
        refs: Vec::new(),
        errors,
    };
    // The written metaschema's URI replaces the root's own after the rewrite; below the root a
    // `$schema` is embedded, which draft-03 does not define.
    if let Value::Object(root) = body {
        root.remove("$schema");
    }
    pass.walk(body, None, "");
    for (name, schema) in definitions.iter_mut() {
        let at: String = format!("{path}/{}", escape_pointer_token(name));
        pass.walk(schema, Some(name), &at);
    }
    let refs: Vec<RefSite> = std::mem::take(&mut pass.refs);
    for site in refs {
        let holder: Option<&mut Value> = match &site.root {
            None => body.pointer_mut(&site.within),
            Some(name) => definitions
                .get_mut(name)
                .and_then(|schema: &mut Value| schema.pointer_mut(&site.within)),
        };
        if let Some(Value::Object(object)) = holder {
            pass.rewrite_ref(object, &site);
        }
    }
}

/// A schema resource of the document: where its root is, before and after the rewrite.
struct Resource {
    old: String,
    new: String,
}

/// A schema to rewrite.
struct Item {
    /// Its JSON Pointer in the walked value (a definition, or the body), after the rewrite.
    within: String,
    /// Its JSON Pointer in the document before the rewrite.
    old: String,
    /// Its JSON Pointer in the document after the rewrite.
    new: String,
    /// Index into [`Pass::resources`] of the resource it is in.
    resource: usize,
    /// Whether its parent requires the property it is the schema of.
    required: bool,
}

impl Item {
    /// The item at `old_suffix` below this one before the rewrite, `new_suffix` after.
    fn child(&self, old_suffix: &str, new_suffix: &str, required: bool) -> Item {
        Item {
            within: format!("{}{new_suffix}", self.within),
            old: format!("{}{old_suffix}", self.old),
            new: format!("{}{new_suffix}", self.new),
            resource: self.resource,
            required,
        }
    }
}

/// A schema holding a `$ref`, found by the walk.
struct RefSite {
    /// The definition it is in, or `None` for the body.
    root: Option<String>,
    within: String,
    /// Its JSON Pointer in the document, after the rewrite.
    new: String,
    resource: usize,
}

struct Pass<'e> {
    /// The new JSON Pointer of each schema the rewrite moved, by its old one.
    moved: HashMap<String, String>,
    /// The JSON Pointer of every schema in the rewritten document.
    schemas: HashSet<String>,
    resources: Vec<Resource>,
    refs: Vec<RefSite>,
    errors: &'e mut Vec<ReverseCodeGenError>,
}

impl Pass<'_> {
    fn report(&mut self, keyword: &str, pointer: &str) {
        self.errors
            .push(ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft03,
                keyword: keyword.to_string(),
                pointer: pointer.to_string(),
            });
    }

    /// Rewrites every schema of `root` (the definition `name`, or the body), which sits at `at`
    /// in the document. An explicit stack, so nesting depth costs no call stack.
    fn walk(&mut self, root: &mut Value, name: Option<&String>, at: &str) {
        let mut stack: Vec<Item> = vec![Item {
            within: String::new(),
            old: at.to_string(),
            new: at.to_string(),
            resource: 0,
            required: false,
        }];
        while let Some(mut item) = stack.pop() {
            let Some(node) = root.pointer_mut(&item.within) else {
                continue;
            };
            if item.old != item.new {
                self.moved.insert(item.old.clone(), item.new.clone());
            }
            self.schemas.insert(item.new.clone());
            let Value::Object(object) = node else {
                if item.required {
                    *node = required_schema(node);
                }
                continue;
            };
            if item.required && object.contains_key("$ref") {
                // Draft-03 replaces a schema holding `$ref` with its target, so `required` goes
                // beside it, and the `$ref` into `extends`.
                let inner: Map<String, Value> = std::mem::take(object);
                object.insert("extends".to_string(), json!([inner]));
                object.insert("required".to_string(), Value::Bool(true));
                item = item.child("", "/extends/0", false);
                self.moved.insert(item.old.clone(), item.new.clone());
                self.schemas.insert(item.new.clone());
                let Some(Value::Object(inner)) = root.pointer_mut(&item.within) else {
                    continue;
                };
                self.rewrite_object(inner, &item, name, &mut stack);
                continue;
            }
            self.rewrite_object(object, &item, name, &mut stack);
            if item.required {
                object.insert("required".to_string(), Value::Bool(true));
            }
        }
    }

    /// Rewrites the schema `object` at `item` in draft-03's keywords and pushes its subschemas.
    fn rewrite_object(
        &mut self,
        object: &mut Map<String, Value>,
        item: &Item,
        name: Option<&String>,
        stack: &mut Vec<Item>,
    ) {
        for keyword in DRAFT_03_KEYWORDS.into_iter().chain(UNREPRESENTABLE) {
            if object.contains_key(keyword) {
                self.report(keyword, &item.new);
            }
        }
        let mut item_resource: usize = item.resource;
        if let Some(Value::String(id)) = object.get("id") {
            if id.starts_with('#') {
                self.report("id", &item.new);
            } else {
                item_resource = self.resources.len();
                self.resources.push(Resource {
                    old: item.old.clone(),
                    new: item.new.clone(),
                });
            }
        }
        let item: Item = Item {
            within: item.within.clone(),
            old: item.old.clone(),
            new: item.new.clone(),
            resource: item_resource,
            required: item.required,
        };
        if let Some(value) = object.remove("multipleOf") {
            object.insert("divisibleBy".to_string(), value);
        }
        if let Some(Value::String(format)) = object.get_mut("format") {
            match format.as_str() {
                "ipv4" => *format = "ip-address".to_string(),
                "hostname" => *format = "host-name".to_string(),
                _ => {}
            }
        }
        let required: HashSet<String> = self.required_properties(object, &item);
        self.combinators(object, &item, stack);
        push_subschemas(object, &item, &required, stack);
        if let Some(Value::String(_)) = object.get("$ref") {
            self.refs.push(RefSite {
                root: name.cloned(),
                within: item.within.clone(),
                new: item.new.clone(),
                resource: item.resource,
            });
        }
    }

    /// Takes `object`'s `required` array and returns the names its `properties` hold, whose
    /// schemas then say `"required": true`; a name they do not hold gets an entry here.
    fn required_properties(
        &mut self,
        object: &mut Map<String, Value>,
        item: &Item,
    ) -> HashSet<String> {
        let Some(required) = object.remove("required") else {
            return HashSet::new();
        };
        let Value::Array(names) = required else {
            self.report("required", &item.new);
            return HashSet::new();
        };
        let additional: Option<Value> = object.get("additionalProperties").cloned();
        let constrains: bool = match &additional {
            None | Some(Value::Bool(true)) => false,
            Some(Value::Object(schema)) => !schema.is_empty(),
            Some(_) => true,
        };
        let patterns: bool = object
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|patterns: &Map<String, Value>| !patterns.is_empty());
        // Written at the old position, as every `$ref` is, so the ref pass moves it.
        let resource_root: &str = &self.resources[item.resource].old;
        let additional_ref: String = format!(
            "#{}",
            pointer_to_fragment(&format!(
                "{}/additionalProperties",
                item.old.strip_prefix(resource_root).unwrap_or(&item.old)
            ))
        );
        let mut held: HashSet<String> = HashSet::new();
        let mut unheld: Vec<String> = Vec::new();
        for name in names {
            let Value::String(name) = name else {
                continue;
            };
            let in_properties: bool = object
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties: &Map<String, Value>| properties.contains_key(&name));
            if in_properties {
                held.insert(name);
            } else {
                unheld.push(name);
            }
        }
        if unheld.is_empty() {
            return held;
        }
        if constrains && patterns {
            // Which of `patternProperties` and `additionalProperties` reads the name depends on
            // the patterns; a `properties` entry would stop both.
            self.report("patternProperties", &item.new);
            return held;
        }
        // The walk marks each entry required, and rewrites `false` and the `$ref`.
        let entry: Value = match &additional {
            Some(Value::Bool(false)) => Value::Bool(false),
            _ if constrains => json!({"$ref": additional_ref}),
            _ => json!({}),
        };
        let properties: &mut Value = object
            .entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(properties) = properties {
            for name in unheld {
                properties.insert(name.clone(), entry.clone());
                held.insert(name);
            }
        }
        held
    }

    /// Rewrites `allOf`, `anyOf`, `oneOf` and `not` as `extends`, `type` and `disallow`, and
    /// pushes the schemas they hold at their new positions.
    fn combinators(&mut self, object: &mut Map<String, Value>, item: &Item, stack: &mut Vec<Item>) {
        let all_of: Option<Value> = object.remove("allOf");
        let any_of: Option<Value> = object.remove("anyOf");
        let one_of: Option<Value> = object.remove("oneOf");
        let not: Option<Value> = object.remove("not");
        if let Some(Value::Array(branches)) = &one_of
            && !pairwise_disjoint(branches)
        {
            self.report("oneOf", &item.new);
        }
        let mut extends: Vec<Value> = Vec::new();
        if let Some(Value::Array(schemas)) = all_of {
            for (index, schema) in schemas.into_iter().enumerate() {
                let child: Item = item.child(
                    &format!("/allOf/{index}"),
                    &format!("/extends/{index}"),
                    false,
                );
                self.place(&schema, child, stack);
                extends.push(schema_object(schema));
            }
        }
        // Each disjunction: the keyword it was (`None` for `type`) and its value.
        let mut disjunctions: Vec<(Option<&str>, Value)> = Vec::new();
        if (any_of.is_some() || one_of.is_some())
            && let Some(types) = object.remove("type")
        {
            disjunctions.push((None, types));
        }
        if let Some(any_of) = any_of {
            disjunctions.push((Some("anyOf"), any_of));
        }
        if let Some(one_of) = one_of {
            disjunctions.push((Some("oneOf"), one_of));
        }
        // The last stays in `type`; each other one goes into an `extends` entry.
        let last: Option<(Option<&str>, Value)> = disjunctions.pop();
        for (keyword, value) in disjunctions {
            let at: String = format!("/extends/{}", extends.len());
            let value: Value = self.disjunction(keyword, value, item, &at, stack);
            extends.push(json!({"type": value}));
        }
        if let Some((keyword, value)) = last {
            let value: Value = self.disjunction(keyword, value, item, "", stack);
            object.insert("type".to_string(), value);
        }
        if !extends.is_empty() {
            object.insert("extends".to_string(), Value::Array(extends));
        }
        if let Some(schema) = not {
            self.place(&schema, item.child("/not", "/disallow/0", false), stack);
            object.insert(
                "disallow".to_string(),
                Value::Array(vec![schema_object(schema)]),
            );
        }
    }

    /// Pushes `child`, the new position of `schema`, to be rewritten; a boolean `schema` is
    /// already rewritten by [`schema_object`], so only its position is recorded.
    fn place(&mut self, schema: &Value, child: Item, stack: &mut Vec<Item>) {
        if schema.is_object() {
            stack.push(child);
        } else {
            self.moved.insert(child.old, child.new.clone());
            self.schemas.insert(child.new);
        }
    }

    /// The `type` value of a disjunction placed at `at` below `item`: a `type` as written, or
    /// the schemas of `keyword`, each pushed at its new position.
    fn disjunction(
        &mut self,
        keyword: Option<&str>,
        value: Value,
        item: &Item,
        at: &str,
        stack: &mut Vec<Item>,
    ) -> Value {
        let (Some(keyword), Value::Array(schemas)) = (keyword, &value) else {
            return value;
        };
        let mut types: Vec<Value> = Vec::with_capacity(schemas.len());
        for (index, schema) in schemas.iter().enumerate() {
            let child: Item = item.child(
                &format!("/{keyword}/{index}"),
                &format!("{at}/type/{index}"),
                false,
            );
            self.place(schema, child, stack);
            types.push(schema_object(schema.clone()));
        }
        Value::Array(types)
    }

    /// Points the `$ref` of `object` (found at `site`) at the rewritten position of its
    /// target, or reports it when the rewrite holds no schema there.
    fn rewrite_ref(&mut self, object: &mut Map<String, Value>, site: &RefSite) {
        let Some(Value::String(reference)) = object.get("$ref") else {
            return;
        };
        let Some(pointer) = same_document_pointer(reference) else {
            // A ref to another resource: only its pointer could name a moved position.
            let moved: bool = reference
                .split_once('#')
                .and_then(|(_, fragment)| fragment_to_pointer(fragment))
                .is_some_and(|pointer| {
                    pointer.starts_with('/')
                        && pointer.split('/').any(|token: &str| MOVED.contains(&token))
                });
            if moved {
                self.report("$ref", &site.new);
            }
            return;
        };
        let resource: &Resource = &self.resources[site.resource];
        let old: String = format!("{}{pointer}", resource.old);
        let new: String = moved_to(&self.moved, &old);
        if !self.schemas.contains(&new) {
            self.report("$ref", &site.new);
            return;
        }
        if new == old {
            return;
        }
        let Some(relative) = new.strip_prefix(resource.new.as_str()) else {
            self.report("$ref", &site.new);
            return;
        };
        let rewritten: String = format!("#{}", pointer_to_fragment(relative));
        object.insert("$ref".to_string(), Value::String(rewritten));
    }
}

/// Where the rewrite moved the location `old`: below the deepest moved schema holding it, or
/// `old` itself when none did. Each prefix that ends at a token boundary is looked up,
/// deepest first.
fn moved_to(moved: &HashMap<String, String>, old: &str) -> String {
    std::iter::once(old.len())
        .chain(old.rmatch_indices('/').map(|(boundary, _)| boundary))
        .find_map(|boundary: usize| {
            moved
                .get(&old[..boundary])
                .map(|new: &String| format!("{new}{}", &old[boundary..]))
        })
        .unwrap_or_else(|| old.to_string())
}

/// `schema` as a draft-03 schema object: `true` is `{}`, `false` a schema that disallows every
/// type.
fn schema_object(schema: Value) -> Value {
    match schema {
        Value::Bool(true) => json!({}),
        Value::Bool(false) => json!({"disallow": ["any"]}),
        schema => schema,
    }
}

/// The schema `schema` (not an object) of a required property.
fn required_schema(schema: &Value) -> Value {
    let mut object: Value = schema_object(schema.clone());
    if let Value::Object(map) = &mut object {
        map.insert("required".to_string(), Value::Bool(true));
    }
    object
}

/// Pushes the subschemas of `object` that stay where they are; `required` names the
/// `properties` entries to mark.
fn push_subschemas(
    object: &Map<String, Value>,
    item: &Item,
    required: &HashSet<String>,
    stack: &mut Vec<Item>,
) {
    for keyword in [
        "properties",
        "patternProperties",
        "dependencies",
        "definitions",
    ] {
        if let Some(Value::Object(entries)) = object.get(keyword) {
            for (name, schema) in entries {
                let marked: bool = keyword == "properties" && required.contains(name);
                if schema.is_object() || marked {
                    let at: String = format!("/{keyword}/{}", escape_pointer_token(name));
                    stack.push(item.child(&at, &at, marked));
                }
            }
        }
    }
    for keyword in ["additionalProperties", "additionalItems"] {
        if let Some(Value::Object(_)) = object.get(keyword) {
            let at: String = format!("/{keyword}");
            stack.push(item.child(&at, &at, false));
        }
    }
    match object.get("items") {
        Some(Value::Object(_)) => stack.push(item.child("/items", "/items", false)),
        Some(Value::Array(schemas)) => {
            for (index, schema) in schemas.iter().enumerate() {
                if schema.is_object() {
                    let at: String = format!("/items/{index}");
                    stack.push(item.child(&at, &at, false));
                }
            }
        }
        _ => {}
    }
}

// --- whether no instance satisfies two branches of a `oneOf` ---

/// Whether no instance is valid against two of `branches`, as far as their types, enums and
/// required properties show; `false` when that is not certain.
fn pairwise_disjoint(branches: &[Value]) -> bool {
    branches
        .iter()
        .enumerate()
        .all(|(index, a)| branches[index + 1..].iter().all(|b: &Value| disjoint(a, b)))
}

/// A branch and the inline schemas of its `allOf`, every one of which an instance satisfies. A
/// schema holding `$ref` is left out: draft-04 and draft-03 replace it with the `$ref`'s target
/// (draft-04 core §7, draft-03 §5.28), so the keywords beside the `$ref` say nothing.
fn conjuncts(schema: &Value) -> Vec<&Map<String, Value>> {
    let Some(object) = schema.as_object().filter(|object| !holds_ref(object)) else {
        return Vec::new();
    };
    let mut conjuncts: Vec<&Map<String, Value>> = vec![object];
    if let Some(Value::Array(all_of)) = object.get("allOf") {
        conjuncts.extend(
            all_of
                .iter()
                .filter_map(Value::as_object)
                .filter(|object: &&Map<String, Value>| !holds_ref(object)),
        );
    }
    conjuncts
}

/// Whether `schema` holds `$ref`, which replaces it in draft-04 and draft-03.
fn holds_ref(schema: &Map<String, Value>) -> bool {
    schema.contains_key("$ref")
}

fn disjoint(a: &Value, b: &Value) -> bool {
    let a: Vec<&Map<String, Value>> = conjuncts(a);
    let b: Vec<&Map<String, Value>> = conjuncts(b);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let leaves: bool = a.iter().any(|x: &&Map<String, Value>| {
        b.iter()
            .any(|y: &&Map<String, Value>| leaves_disjoint(x, y))
    });
    leaves || keys_disjoint(&a, &b) || keys_disjoint(&b, &a)
}

/// Whether `a` admits only objects that hold a property `b` forbids, or one whose values no
/// instance satisfies both of.
fn keys_disjoint(a: &[&Map<String, Value>], b: &[&Map<String, Value>]) -> bool {
    if !only_objects(a) {
        return false;
    }
    required_names(a).into_iter().any(|name: &str| {
        forbids(b, name)
            || (only_objects(b)
                && required_names(b).contains(&name)
                && property_schemas(a, name).into_iter().any(|x| {
                    property_schemas(b, name)
                        .into_iter()
                        .any(|y| leaves_disjoint(x, y))
                }))
    })
}

fn only_objects(conjuncts: &[&Map<String, Value>]) -> bool {
    conjuncts.iter().any(|object: &&Map<String, Value>| {
        types_of(object).is_some_and(|types: Vec<&str>| types == ["object"])
    })
}

fn required_names<'a>(conjuncts: &[&'a Map<String, Value>]) -> Vec<&'a str> {
    conjuncts
        .iter()
        .filter_map(|object: &&Map<String, Value>| object.get("required"))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn property_schemas<'a>(
    conjuncts: &[&'a Map<String, Value>],
    name: &str,
) -> Vec<&'a Map<String, Value>> {
    conjuncts
        .iter()
        .filter_map(|object: &&Map<String, Value>| object.get("properties"))
        .filter_map(|properties: &Value| properties.get(name))
        .filter_map(Value::as_object)
        .filter(|schema: &&Map<String, Value>| !holds_ref(schema))
        .collect()
}

/// Whether every object a conjunct admits lacks the property `name`.
fn forbids(conjuncts: &[&Map<String, Value>], name: &str) -> bool {
    conjuncts.iter().any(|object: &&Map<String, Value>| {
        let properties: Option<&Map<String, Value>> =
            object.get("properties").and_then(Value::as_object);
        if let Some(schema) = properties.and_then(|properties| properties.get(name)) {
            return never(schema);
        }
        let patterns: bool = object
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|patterns: &Map<String, Value>| !patterns.is_empty());
        !patterns && object.get("additionalProperties").is_some_and(never)
    })
}

/// Whether no instance is valid against `schema`: `false`, or `{"not": {}}`.
fn never(schema: &Value) -> bool {
    match schema {
        Value::Bool(value) => !value,
        Value::Object(object) => {
            object.len() == 1
                && object
                    .get("not")
                    .is_some_and(|not: &Value| not.as_object().is_some_and(Map::is_empty))
        }
        _ => false,
    }
}

/// The types `schema`'s `type` names, if it has one.
fn types_of(schema: &Map<String, Value>) -> Option<Vec<&str>> {
    match schema.get("type")? {
        Value::String(name) => Some(vec![name.as_str()]),
        Value::Array(names) => names.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

/// Whether two type names share an instance: `integer` is a `number`.
fn types_overlap(a: &str, b: &str) -> bool {
    a == b || matches!((a, b), ("integer", "number") | ("number", "integer"))
}

/// Whether the JSON type of `value` is one of `types`.
fn has_type(value: &Value, types: &[&str]) -> bool {
    types.iter().any(|name: &&str| match (*name, value) {
        ("null", Value::Null)
        | ("boolean", Value::Bool(_))
        | ("string", Value::String(_))
        | ("array", Value::Array(_))
        | ("object", Value::Object(_))
        | ("number", Value::Number(_)) => true,
        // An integral number is an integer in some drafts; counting it keeps this conservative.
        ("integer", Value::Number(number)) => {
            number.as_f64().is_some_and(|n: f64| n.fract() == 0.0)
        }
        _ => false,
    })
}

/// Whether `a` and `b` disagree on every instance by their `type` and `enum` alone.
fn leaves_disjoint(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let types: (Option<Vec<&str>>, Option<Vec<&str>>) = (types_of(a), types_of(b));
    if let (Some(x), Some(y)) = &types
        && !x
            .iter()
            .any(|t: &&str| y.iter().any(|u: &&str| types_overlap(t, u)))
    {
        return true;
    }
    let enums: (Option<&Vec<Value>>, Option<&Vec<Value>>) = (
        a.get("enum").and_then(Value::as_array),
        b.get("enum").and_then(Value::as_array),
    );
    if let (Some(x), Some(y)) = enums
        && !x
            .iter()
            .any(|v: &Value| y.iter().any(|w: &Value| same_instance(v, w)))
    {
        return true;
    }
    let enum_outside = |values: Option<&Vec<Value>>, types: &Option<Vec<&str>>| -> bool {
        match (values, types) {
            (Some(values), Some(types)) => {
                !values.iter().any(|value: &Value| has_type(value, types))
            }
            _ => false,
        }
    };
    enum_outside(enums.0, &types.1) || enum_outside(enums.1, &types.0)
}

/// Whether two JSON values are the same instance: numbers by value (`1` is `1.0`). An explicit
/// stack, so nesting depth costs no call stack.
fn same_instance(a: &Value, b: &Value) -> bool {
    let mut pairs: Vec<(&Value, &Value)> = vec![(a, b)];
    while let Some(pair) = pairs.pop() {
        match pair {
            (Value::Number(x), Value::Number(y)) => {
                if x != y && x.as_f64() != y.as_f64() {
                    return false;
                }
            }
            (Value::Array(x), Value::Array(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                pairs.extend(x.iter().zip(y));
            }
            (Value::Object(x), Value::Object(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for (key, value) in x {
                    let Some(other) = y.get(key) else {
                        return false;
                    };
                    pairs.push((value, other));
                }
            }
            (x, y) => {
                if x != y {
                    return false;
                }
            }
        }
    }
    true
}

/// The draft-03 reader the tests check each rewritten document with.
#[cfg(test)]
#[path = "../../tests/draft_03/mod.rs"]
mod draft_03_reader;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_schema::Schema;
    use std::sync::OnceLock;

    /// `body` (a draft-04 document with no definitions) rewritten in draft-03, the errors, and
    /// whether the rewritten document conforms to the draft-03 metaschema.
    fn rewritten(mut body: Value) -> (Value, Vec<ReverseCodeGenError>, bool) {
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        rewrite(&mut body, &mut Map::new(), "/definitions", &mut errors);
        let conforms: bool = conforms(&body);
        (body, errors, conforms)
    }

    /// Whether `document` conforms to the draft-03 metaschema.
    fn conforms(document: &Value) -> bool {
        static METASCHEMA: OnceLock<Schema> = OnceLock::new();
        let metaschema: &Schema = METASCHEMA.get_or_init(|| {
            Schema::try_from(draft_03_reader::metaschema().to_string()).expect("metaschema")
        });
        crate::validate(metaschema, document).is_ok()
    }

    fn unrepresentable(keyword: &str, pointer: &str) -> ReverseCodeGenError {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft03,
            keyword: keyword.to_string(),
            pointer: pointer.to_string(),
        }
    }

    #[test]
    fn all_of_becomes_extends() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"extends": [{"type": "string"}, {"maxLength": 3}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"allOf": [{"type": "string"}, {"maxLength": 3}]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_becomes_a_type_of_schemas() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"type": [{"type": "string"}, {"type": "null"}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"anyOf": [{"type": "string"}, {"type": "null"}]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_type_beside_any_of_moves_into_extends() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "extends": [{"type": "object"}],
                "type": [
                    {"properties": {"a": {"required": true}}},
                    {"properties": {"b": {"required": true}}}
                ]
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "type": "object",
            "anyOf": [{"required": ["a"]}, {"properties": {"b": {}}, "required": ["b"]}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_beside_one_of_moves_into_extends() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "extends": [{"type": [{"type": "string"}, {"type": "number"}]}],
                "type": [{"type": "string"}, {"type": "number"}]
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "anyOf": [{"type": "string"}, {"type": "number"}],
            "oneOf": [{"type": "string"}, {"type": "number"}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_of_disjoint_types_becomes_a_type_of_schemas() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"type": [{"type": "string", "enum": ["a"]}, {"type": "object"}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "oneOf": [{"type": "string", "enum": ["a"]}, {"type": "object"}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_of_tagged_objects_becomes_a_type_of_schemas() {
        let tagged = |tag: &str| -> Value {
            json!({
                "type": "object",
                "properties": {"kind": {"type": "string", "enum": [tag]}},
                "required": ["kind"]
            })
        };
        let marked = |tag: &str| -> Value {
            json!({
                "type": "object",
                "properties": {"kind": {"type": "string", "enum": [tag], "required": true}}
            })
        };
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"type": [marked("a"), marked("b")]}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"oneOf": [tagged("a"), tagged("b")]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_of_closed_objects_with_different_keys_is_disjoint() {
        let closed = |key: &str| -> Value {
            json!({
                "type": "object",
                "properties": {key: {}},
                "required": [key],
                "additionalProperties": false
            })
        };
        let expected: bool = true;
        let actual: bool = pairwise_disjoint(&[closed("a"), closed("b")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_branch_forbids_the_other_branch_key_is_disjoint() {
        let expected: bool = true;
        let actual: bool = pairwise_disjoint(&[
            json!({"type": "object", "properties": {"b": {"not": {}}}, "required": ["a"]}),
            json!({"type": "object", "properties": {"a": {"not": {}}}, "required": ["b"]}),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_integer_and_a_number_overlap() {
        let expected: bool = false;
        let actual: bool =
            pairwise_disjoint(&[json!({"type": "integer"}), json!({"type": "number"})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enums_holding_the_same_number_overlap() {
        let expected: bool = false;
        let actual: bool = pairwise_disjoint(&[json!({"enum": [1]}), json!({"enum": [1.0]})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_branches_may_overlap_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"oneOf": [{"type": "string"}, {"maxLength": 3}]}));
        assert_eq!(expected, actual);
    }

    /// Draft-04 and draft-03 replace a schema holding `$ref` with its target, so what sits beside
    /// the `$ref` proves nothing.
    #[test]
    fn a_one_of_whose_branches_differ_only_beside_a_ref_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "definitions": {"S": {"type": "string"}},
            "oneOf": [
                {"$ref": "#/definitions/S", "type": "string"},
                {"$ref": "#/definitions/S", "type": "number"}
            ]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_all_of_entry_differs_only_beside_a_ref_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "definitions": {"S": {"type": "string"}},
            "oneOf": [
                {"allOf": [{"$ref": "#/definitions/S", "type": "string"}]},
                {"type": "number"}
            ]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_one_of_whose_tags_differ_only_beside_a_ref_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("oneOf", "")];
        let tagged = |tag: &str| -> Value {
            json!({
                "type": "object",
                "properties": {"kind": {"$ref": "#/definitions/S", "enum": [tag]}},
                "required": ["kind"]
            })
        };
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "definitions": {"S": {"type": "string"}},
            "oneOf": [tagged("a"), tagged("b")]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn not_becomes_disallow() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"disallow": [{"type": "string"}]}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"not": {"type": "string"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_false_branch_disallows_any_type() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"extends": [{"disallow": ["any"]}]}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({"allOf": [false]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_becomes_a_boolean_on_each_property() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {"a": {"type": "string", "required": true}, "b": {}}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"type": "string"}, "b": {}},
            "required": ["a"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_ref_property_goes_into_extends_beside_required() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {"extends": [{"$ref": "#/definitions/A"}], "required": true}},
                "definitions": {"A": {}}
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"$ref": "#/definitions/A"}},
            "required": ["a"],
            "definitions": {"A": {}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_property_schema_with_its_own_required_keeps_both() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {"a": {
                "properties": {"b": {"required": true}},
                "required": true
            }}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"properties": {"b": {}}, "required": ["b"]}},
            "required": ["a"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_without_a_property_gets_one() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"properties": {"a": {"required": true}}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({"required": ["a"]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_closed_off_by_additional_properties_disallows_any_type() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {"required": true, "disallow": ["any"]}},
                "additionalProperties": false
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"required": ["a"], "additionalProperties": false}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_under_additional_properties_refers_to_them() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {
                    "required": true,
                    "extends": [{"$ref": "#/additionalProperties"}]
                }},
                "additionalProperties": {"type": "string"}
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "required": ["a"],
            "additionalProperties": {"type": "string"}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_required_name_under_patterns_and_additional_properties_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("patternProperties", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "required": ["a"],
            "patternProperties": {"^a": {}},
            "additionalProperties": false
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_becomes_divisible_by() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"type": "number", "divisibleBy": 1}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"type": "number", "multipleOf": 1}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_and_hostname_formats_take_their_draft_03_names() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"items": [{"format": "ip-address"}, {"format": "host-name"}, {"format": "uri"}]}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "items": [{"format": "ipv4"}, {"format": "hostname"}, {"format": "uri"}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn property_count_bounds_are_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![
            unrepresentable("minProperties", "/properties/a"),
            unrepresentable("maxProperties", "/properties/a"),
        ];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"minProperties": 1, "maxProperties": 2}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_03_keyword_held_as_an_unknown_keyword_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("extends", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"extends": {"type": "string"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_plain_name_id_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("id", "/definitions/A")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"definitions": {"A": {"id": "#a"}}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_a_moved_schema_names_its_new_position() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "extends": [{"type": [{"type": "string"}, {"type": "null"}]}],
                "properties": {"a": {"$ref": "#/extends/0/type/1"}}
            }),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "allOf": [{"anyOf": [{"type": "string"}, {"type": "null"}]}],
            "properties": {"a": {"$ref": "#/allOf/0/anyOf/1"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_a_resource_names_its_new_position_in_that_resource() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({"definitions": {"A": {
                "id": "https://example.com/a.json",
                "disallow": [{"type": "string"}],
                "properties": {"a": {"$ref": "#/disallow/0"}}
            }}}),
            vec![],
            true,
        );
        let actual: (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"definitions": {"A": {
                "id": "https://example.com/a.json",
                "not": {"type": "string"},
                "properties": {"a": {"$ref": "#/not"}}
            }}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_definition_is_kept() {
        let mut body: Value = json!({"properties": {"a": {"$ref": "#/definitions/A/allOf/0"}}});
        let mut definitions: Map<String, Value> =
            Map::from_iter([("A".to_string(), json!({"allOf": [{"type": "string"}]}))]);
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        rewrite(&mut body, &mut definitions, "/definitions", &mut errors);
        let expected: (Value, Vec<ReverseCodeGenError>, bool) = (
            json!({
                "properties": {"a": {"$ref": "#/definitions/A/extends/0"}},
                "definitions": {"A": {"extends": [{"type": "string"}]}}
            }),
            vec![],
            true,
        );
        if let Value::Object(root) = &mut body {
            root.insert("definitions".to_string(), Value::Object(definitions));
        }
        let conforms: bool = conforms(&body);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = (body, errors, conforms);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_location_holding_no_schema_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("$ref", "/properties/a")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "x-schemas": {"s": {"type": "string"}},
            "properties": {"a": {"$ref": "#/x-schemas/s"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_another_resource_through_a_moved_keyword_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("$ref", "")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) =
            rewritten(json!({"$ref": "https://example.com/a.json#/allOf/0"}));
        assert_eq!(expected, actual);
    }

    /// The written metaschema's URI replaces the root's own `$schema` after the rewrite.
    #[test]
    fn a_root_schema_uri_is_dropped() {
        let expected: (Value, Vec<ReverseCodeGenError>, bool) =
            (json!({"type": "string"}), vec![], true);
        let actual: (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string"
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_schema_uri_is_unrepresentable() {
        let expected: Vec<ReverseCodeGenError> = vec![unrepresentable("$schema", "/properties/a")];
        let (_, actual, _): (Value, Vec<ReverseCodeGenError>, bool) = rewritten(json!({
            "properties": {"a": {"$schema": "http://json-schema.org/draft-04/schema#"}}
        }));
        assert_eq!(expected, actual);
    }
}
