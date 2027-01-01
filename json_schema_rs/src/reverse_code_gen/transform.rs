//! Transforms: post-processing a generated schema as JSON (schemars' `Transform`).
//!
//! A [`Transform`] rewrites one schema, written as a [`serde_json::Value`]. Transforms run in
//! two places:
//!
//! - [`ReverseCodeGenSettings::transforms`](super::ReverseCodeGenSettings::transforms) run on
//!   the finished document, in the target dialect (after the generator has converted it), in
//!   order: each once on the document root (without its definitions) and once on each
//!   definition, those nested in a schema resource included.
//! - `#[json_schema(transform = expr)]` runs `expr` on the schema of one derived type or field,
//!   as the derive builds it (2020-12, before the target-dialect conversion).
//!
//! A closure `FnMut(&mut Value)` is a transform. The built-in transforms apply to every
//! subschema; [`RecursiveTransform`] makes any transform do so. Each built-in keeps the schema
//! valid in the dialect it is written in, so it suits every target: the rewrites that only turn
//! one dialect into another are what [`TargetDialect`](super::TargetDialect) does exactly.
//!
//! # Example
//!
//! ```
//! use json_schema_rs::transform::RemoveRefSiblings;
//! use json_schema_rs::{ReverseCodeGenSettings, SchemaGenerator};
//!
//! let mut settings = ReverseCodeGenSettings::default();
//! settings.transforms.push(Box::new(RemoveRefSiblings));
//! settings.transforms.push(Box::new(|schema: &mut serde_json::Value| {
//!     if let Some(object) = schema.as_object_mut() {
//!         object.insert("x-generated".to_string(), true.into());
//!     }
//! }));
//! let generated = SchemaGenerator::new(settings).into_root_schema_for::<u8>().unwrap();
//! assert_eq!(generated.to_value()["x-generated"], true);
//! ```

use crate::json_schema::{Dialect, SpecVersion, SubschemaPosition};
use serde_json::{Map, Value};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;

/// Rewrites a schema written as JSON.
///
/// Implemented for every `FnMut(&mut Value)`. A transform sees only the schema it is given; to
/// reach the subschemas too, call [`transform_subschemas`] from it or wrap it in
/// [`RecursiveTransform`].
pub trait Transform {
    /// Rewrites `schema` in place.
    fn transform(&mut self, schema: &mut Value);
}

impl<F: FnMut(&mut Value)> Transform for F {
    fn transform(&mut self, schema: &mut Value) {
        self(schema);
    }
}

/// A [`Transform`] the generator settings can hold: cloneable with the settings, `Send`, `Sync`
/// and `'static`, so a `Box<dyn GenTransform>` can be downcast to its type through [`Any`]
/// (`(transform.as_ref() as &dyn Any).downcast_ref::<RemoveRefSiblings>()`).
///
/// Implemented for every `Transform + Clone + Send + Sync + 'static`, closures included.
pub trait GenTransform: Transform + Any + Send + Sync {
    /// A boxed clone of this transform.
    fn clone_box(&self) -> Box<dyn GenTransform>;

    /// The transform's type name, which its [`Debug`](fmt::Debug) shows.
    fn type_name(&self) -> &'static str;
}

impl<T: Transform + Clone + Any + Send + Sync> GenTransform for T {
    fn clone_box(&self) -> Box<dyn GenTransform> {
        Box::new(self.clone())
    }

    fn type_name(&self) -> &'static str {
        std::any::type_name::<T>()
    }
}

impl Clone for Box<dyn GenTransform> {
    fn clone(&self) -> Self {
        (**self).clone_box()
    }
}

impl fmt::Debug for dyn GenTransform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.type_name())
    }
}

/// Every keyword of any dialect whose value holds subschemas, with where it holds them, sorted
/// by name: read from the dialects' keyword tables, so it cannot drift from them. A keyword whose
/// position differs between drafts (`items`: one schema in 2020-12, one or an array before)
/// takes the widest.
static SUBSCHEMA_KEYWORDS: LazyLock<Vec<(&'static str, SubschemaPosition)>> = LazyLock::new(|| {
    let mut by_name: BTreeMap<&'static str, SubschemaPosition> = BTreeMap::new();
    for spec_version in [
        SpecVersion::Draft00,
        SpecVersion::Draft01,
        SpecVersion::Draft02,
        SpecVersion::Draft03,
        SpecVersion::Draft04,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ] {
        for keyword in Dialect::for_spec_version(spec_version).keywords() {
            let Some(position) = keyword.subschemas else {
                continue;
            };
            by_name
                .entry(keyword.name)
                .and_modify(|seen: &mut SubschemaPosition| {
                    if *seen == SubschemaPosition::Single
                        && position == SubschemaPosition::SingleOrArray
                    {
                        *seen = position;
                    }
                })
                .or_insert(position);
        }
    }
    by_name.into_iter().collect()
});

/// Where `keyword`'s value holds subschemas in some dialect, or `None`.
fn subschema_position(keyword: &str) -> Option<SubschemaPosition> {
    let keywords: &[(&'static str, SubschemaPosition)] = &SUBSCHEMA_KEYWORDS;
    keywords
        .binary_search_by(|(name, _)| (*name).cmp(keyword))
        .ok()
        .map(|i| keywords[i].1)
}

/// The direct subschemas of `schema` with the keyword each sits under, in keyword order: every
/// keyword of any dialect that holds subschemas, read by its name. A value that is not a schema
/// (an object or a boolean) is left out.
fn keyed_subschemas_mut(schema: &mut Value) -> Vec<(&str, &mut Value)> {
    let mut found: Vec<(&str, &mut Value)> = Vec::new();
    let Value::Object(object) = schema else {
        return found;
    };
    let is_schema = |value: &&mut Value| matches!(**value, Value::Object(_) | Value::Bool(_));
    for (keyword, value) in object.iter_mut() {
        let keyword: &str = keyword.as_str();
        let Some(position) = subschema_position(keyword) else {
            continue;
        };
        match (position, value) {
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value)
                if is_schema(&value) =>
            {
                found.push((keyword, value));
            }
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                found.extend(items.iter_mut().filter(is_schema).map(|v| (keyword, v)));
            }
            (SubschemaPosition::Map, Value::Object(entries)) => {
                found.extend(entries.values_mut().filter(is_schema).map(|v| (keyword, v)));
            }
            _ => {}
        }
    }
    found
}

/// The direct subschemas of `schema` (see [`keyed_subschemas_mut`]).
fn subschemas_mut(schema: &mut Value) -> Vec<&mut Value> {
    keyed_subschemas_mut(schema)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

/// Runs `transform` on each direct subschema of `schema` (not on `schema`, and not deeper):
/// the values of every keyword of any dialect that holds subschemas, such as `properties`,
/// `items`, `allOf`, `$defs` and `additionalProperties`. A transform that calls it on the schema
/// it is given reaches the whole tree.
pub fn transform_subschemas<T: Transform + ?Sized>(transform: &mut T, schema: &mut Value) {
    for subschema in subschemas_mut(schema) {
        transform.transform(subschema);
    }
}

/// Runs `rewrite` on `schema` and then on every subschema of the result, outermost first.
/// Iterative.
fn walk(schema: &mut Value, mut rewrite: impl FnMut(&mut Value)) {
    let mut stack: Vec<&mut Value> = vec![schema];
    while let Some(node) = stack.pop() {
        rewrite(node);
        let mut children: Vec<&mut Value> = subschemas_mut(node);
        children.reverse();
        stack.extend(children);
    }
}

/// Runs the wrapped transform on the schema and on every subschema below it, outermost first:
/// each subschema is found in the schema as the transform has just rewritten it.
///
/// ```
/// use json_schema_rs::transform::{RecursiveTransform, Transform};
/// use serde_json::{Value, json};
///
/// let mut schema: Value = json!({"properties": {"a": {"type": "string"}}});
/// RecursiveTransform(|schema: &mut Value| {
///     if let Some(object) = schema.as_object_mut() {
///         object.insert("x-seen".to_string(), true.into());
///     }
/// })
/// .transform(&mut schema);
/// assert_eq!(schema, json!({"properties": {"a": {"type": "string", "x-seen": true}}, "x-seen": true}));
/// ```
#[derive(Debug, Clone)]
pub struct RecursiveTransform<T>(pub T);

impl<T: Transform> Transform for RecursiveTransform<T> {
    fn transform(&mut self, schema: &mut Value) {
        let inner: &mut T = &mut self.0;
        walk(schema, |node: &mut Value| inner.transform(node));
    }
}

/// Moves each `$ref` that has sibling keywords into an `allOf` entry of its own, for tools that
/// ignore the siblings of a `$ref` (as drafts 4 to 7 do): `{"$ref": "#/$defs/A", "description":
/// "d"}` becomes `{"allOf": [{"$ref": "#/$defs/A"}], "description": "d"}`, the `$ref` appended
/// to an `allOf` already there. Every subschema.
///
/// A draft 4 to 7 or `OpenAPI` 3.0 target already wraps them so; this suits the later ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoveRefSiblings;

impl Transform for RemoveRefSiblings {
    fn transform(&mut self, schema: &mut Value) {
        walk(schema, |node: &mut Value| {
            let Value::Object(object) = node else {
                return;
            };
            if object.len() < 2 {
                return;
            }
            let Some(reference) = object.remove("$ref") else {
                return;
            };
            let mut wrapped: Map<String, Value> = Map::new();
            wrapped.insert("$ref".to_string(), reference);
            match object.get_mut("allOf") {
                Some(Value::Array(all_of)) => all_of.push(Value::Object(wrapped)),
                _ => {
                    object.insert(
                        "allOf".to_string(),
                        Value::Array(vec![Value::Object(wrapped)]),
                    );
                }
            }
        });
    }
}

/// Writes each boolean schema as the object schema that means the same, for tools that read
/// only objects: `true` as `{}` and `false` as `{"not": {}}`. Every subschema, and the schema
/// itself.
///
/// A draft-04 or `OpenAPI` 3.0 target, which has no boolean schemas, already writes them so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplaceBoolSchemas {
    /// Keep a boolean `additionalProperties` (`"additionalProperties": false` is valid in every
    /// dialect, boolean schemas or not); its object value is still rewritten.
    pub skip_additional_properties: bool,
}

impl Transform for ReplaceBoolSchemas {
    fn transform(&mut self, schema: &mut Value) {
        let skip: bool = self.skip_additional_properties;
        let replace = |node: &mut Value| {
            if let Value::Bool(value) = node {
                *node = if *value {
                    Value::Object(Map::new())
                } else {
                    serde_json::json!({ "not": {} })
                };
            }
        };
        let mut stack: Vec<&mut Value> = vec![schema];
        while let Some(node) = stack.pop() {
            replace(node);
            let mut children: Vec<&mut Value> = keyed_subschemas_mut(node)
                .into_iter()
                .filter(|(keyword, value)| {
                    !(skip && *keyword == "additionalProperties" && value.is_boolean())
                })
                .map(|(_, value)| value)
                .collect();
            children.reverse();
            stack.extend(children);
        }
    }
}

/// Writes each `const` as the one-value `enum` that means the same, for tools that know only
/// `enum`: `{"const": 1}` becomes `{"enum": [1]}`. A schema that has an `enum` too gets the
/// one-value `enum` as an `allOf` entry, so both still hold. Every subschema.
///
/// A draft-04 or `OpenAPI` 3.0 target, which has no `const`, already writes it so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplaceConstValue;

impl Transform for ReplaceConstValue {
    fn transform(&mut self, schema: &mut Value) {
        walk(schema, |node: &mut Value| {
            let Value::Object(object) = node else {
                return;
            };
            let Some(value) = object.remove("const") else {
                return;
            };
            let one: Value = Value::Array(vec![value]);
            if !object.contains_key("enum") {
                object.insert("enum".to_string(), one);
                return;
            }
            let mut entry: Map<String, Value> = Map::new();
            entry.insert("enum".to_string(), one);
            match object.get_mut("allOf") {
                Some(Value::Array(all_of)) => all_of.push(Value::Object(entry)),
                _ => {
                    object.insert(
                        "allOf".to_string(),
                        Value::Array(vec![Value::Object(entry)]),
                    );
                }
            }
        });
    }
}

/// Removes each string `format` not in `allowed_formats`, for tools that reject formats they do
/// not know: `{"type": "integer", "format": "uint8"}` loses its `format` unless `uint8` is
/// allowed. Every subschema.
///
/// ```
/// use json_schema_rs::SpecVersion;
/// use json_schema_rs::transform::{RestrictFormats, Transform};
/// use serde_json::json;
///
/// let mut schema = json!({"properties": {"a": {"format": "uuid"}, "b": {"format": "email"}}});
/// RestrictFormats::defined_by(SpecVersion::Draft07).transform(&mut schema);
/// assert_eq!(schema, json!({"properties": {"a": {}, "b": {"format": "email"}}}));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestrictFormats {
    /// The formats kept.
    pub allowed_formats: BTreeSet<String>,
}

impl RestrictFormats {
    /// Keeps exactly the formats the specification of `spec_version` lists, under its own names:
    /// draft 7 has no `duration` or `uuid`, draft 5 calls `uri-reference` `uriref`, and drafts 0
    /// to 3 have `ip-address`. The media types drafts 0 to 2 also allow are not kept. `OpenAPI`
    /// defines formats of its own: add them to
    /// [`allowed_formats`](RestrictFormats::allowed_formats).
    #[must_use]
    pub fn defined_by(spec_version: SpecVersion) -> Self {
        let dialect: Dialect = Dialect::for_spec_version(spec_version);
        Self {
            allowed_formats: dialect.formats().map(str::to_string).collect(),
        }
    }
}

impl Transform for RestrictFormats {
    fn transform(&mut self, schema: &mut Value) {
        let allowed: &BTreeSet<String> = &self.allowed_formats;
        walk(schema, |node: &mut Value| {
            if let Value::Object(object) = node
                && let Some(Value::String(format)) = object.get("format")
                && !allowed.contains(format)
            {
                object.remove("format");
            }
        });
    }
}

/// One schema [`apply_to_document`] transforms, with its definitions taken out.
struct Part {
    schema: Value,
    /// The parts its definitions became, as `parts[start..start + keys.len()]`, or `None` when
    /// it had none.
    definitions: Option<(usize, Vec<String>)>,
}

/// Runs `transforms` on `document`, a finished document in the target dialect whose
/// definitions sit at the JSON Pointer `path`: each transform, in order, on the root with the
/// definitions taken out, then on each definition, also with its own definitions (a schema
/// resource's, at the same path inside it) taken out, so each schema is transformed exactly
/// once. The definitions go back where they were, with any object the path passed through that
/// the transform left in place. Iterative, so nested resources cannot overflow the stack.
pub(super) fn apply_to_document(
    transforms: &mut [Box<dyn GenTransform>],
    document: &mut Value,
    path: &str,
) {
    let tokens: Vec<String> = path
        .split('/')
        .skip(1)
        .map(|token: &str| token.replace("~1", "/").replace("~0", "~"))
        .collect();
    // Breadth-first: a part's definitions follow every part before them, so each parent sits
    // before its children.
    let mut parts: Vec<Part> = vec![Part {
        schema: std::mem::take(document),
        definitions: None,
    }];
    let mut next: usize = 0;
    while next < parts.len() {
        if let Some(entries) = take_at(&mut parts[next].schema, &tokens) {
            let start: usize = parts.len();
            let mut keys: Vec<String> = Vec::with_capacity(entries.len());
            for (key, schema) in entries {
                keys.push(key);
                parts.push(Part {
                    schema,
                    definitions: None,
                });
            }
            parts[next].definitions = Some((start, keys));
        }
        next += 1;
    }
    for transform in transforms.iter_mut() {
        for part in &mut parts {
            transform.transform(&mut part.schema);
        }
    }
    // Children before parents: each part's definitions are whole when it takes them back.
    let mut done: Vec<Option<Value>> = std::iter::repeat_with(|| None).take(parts.len()).collect();
    while let Some(part) = parts.pop() {
        let index: usize = parts.len();
        let mut schema: Value = part.schema;
        if let Some((start, keys)) = part.definitions {
            let entries: Map<String, Value> = keys
                .into_iter()
                .enumerate()
                .filter_map(|(offset, key)| done[start + offset].take().map(|v| (key, v)))
                .collect();
            put_at(&mut schema, &tokens, entries);
        }
        done[index] = Some(schema);
    }
    if let Some(root) = done.first_mut().and_then(Option::take) {
        *document = root;
    }
}

/// Takes the object at `tokens` out of `document`, and each object above it that is left empty.
fn take_at(document: &mut Value, tokens: &[String]) -> Option<Map<String, Value>> {
    let (last, parents) = tokens.split_last()?;
    let mut current: &mut Value = document;
    for token in parents {
        current = current.as_object_mut()?.get_mut(token)?;
    }
    let object: &mut Map<String, Value> = current.as_object_mut()?;
    if !object.get(last).is_some_and(Value::is_object) {
        return None;
    }
    let Some(Value::Object(entries)) = object.remove(last) else {
        return None;
    };
    // Drop the parents the definitions alone filled, innermost first.
    for depth in (0..parents.len()).rev() {
        let mut parent: &mut Value = document;
        for token in &parents[..depth] {
            let Some(next) = parent.as_object_mut().and_then(|o| o.get_mut(token)) else {
                return Some(entries);
            };
            parent = next;
        }
        let Some(object) = parent.as_object_mut() else {
            break;
        };
        if object
            .get(&parents[depth])
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            object.remove(&parents[depth]);
        } else {
            break;
        }
    }
    Some(entries)
}

/// Puts `entries` back at `tokens` in `document`, making the objects on the way. Where a
/// transform left something other than an object on the way, the entries stay out.
fn put_at(document: &mut Value, tokens: &[String], entries: Map<String, Value>) {
    let mut current: &mut Value = document;
    for token in tokens {
        let Value::Object(object) = current else {
            return;
        };
        current = object
            .entry(token.clone())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if let Value::Object(object) = current {
        object.extend(entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn transformed(mut transform: impl Transform, mut schema: Value) -> Value {
        transform.transform(&mut schema);
        schema
    }

    #[test]
    fn a_closure_is_a_transform() {
        let expected: Value = json!({"type": "string", "x": 1});
        let actual: Value = transformed(
            |schema: &mut Value| {
                schema["x"] = json!(1);
            },
            json!({"type": "string"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn transform_subschemas_reaches_each_direct_subschema_once() {
        let mut seen: Vec<Value> = Vec::new();
        let mut schema: Value = json!({
            "additionalProperties": false,
            "allOf": [{"a": 1}],
            "dependencies": {"d": ["x"], "e": {"e": 1}},
            "items": {"i": 1},
            "not": {"n": 1},
            "properties": {"p": {"p": {"deep": 1}}},
            "required": ["r"],
            "requires": {"r": 1},
            "type": "object"
        });
        transform_subschemas(&mut |s: &mut Value| seen.push(s.clone()), &mut schema);
        let expected: Vec<Value> = vec![
            json!(false),
            json!({"a": 1}),
            json!({"e": 1}),
            json!({"i": 1}),
            json!({"n": 1}),
            json!({"p": {"deep": 1}}),
            json!({"r": 1}),
        ];
        assert_eq!(expected, seen);
    }

    #[test]
    fn transform_subschemas_reaches_draft_03_disallow_extends_and_type_schemas() {
        let mut seen: Vec<Value> = Vec::new();
        let mut schema: Value = json!({
            "disallow": ["string", {"d": 1}],
            "extends": {"e": 1},
            "type": ["integer", {"t": 1}]
        });
        transform_subschemas(&mut |s: &mut Value| seen.push(s.clone()), &mut schema);
        let expected: Vec<Value> = vec![json!({"d": 1}), json!({"e": 1}), json!({"t": 1})];
        assert_eq!(expected, seen);
    }

    #[test]
    fn subschema_keywords_are_every_dialects_widest() {
        let expected: Vec<Option<SubschemaPosition>> = vec![
            Some(SubschemaPosition::SingleOrArray),
            Some(SubschemaPosition::SingleOrArray),
            Some(SubschemaPosition::SingleOrArray),
            Some(SubschemaPosition::Map),
            Some(SubschemaPosition::Array),
            None,
        ];
        let actual: Vec<Option<SubschemaPosition>> = [
            "items",
            "type",
            "disallow",
            "$defs",
            "prefixItems",
            "required",
        ]
        .into_iter()
        .map(subschema_position)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn recursive_transform_reaches_every_subschema_outermost_first() {
        let mut seen: Vec<Value> = Vec::new();
        let mut schema: Value = json!({"items": [{"properties": {"a": true}}], "x": {"not": {}}});
        RecursiveTransform(|s: &mut Value| seen.push(s.clone())).transform(&mut schema);
        let expected: Vec<Value> = vec![
            json!({"items": [{"properties": {"a": true}}], "x": {"not": {}}}),
            json!({"properties": {"a": true}}),
            json!(true),
        ];
        assert_eq!(expected, seen);
    }

    #[test]
    fn recursive_transform_walks_what_the_transform_wrote() {
        let expected: Value = json!({"not": {"seen": true}, "seen": true});
        let actual: Value = transformed(
            RecursiveTransform(|s: &mut Value| {
                if let Some(object) = s.as_object_mut() {
                    if object.remove("wrap").is_some() {
                        object.insert("not".to_string(), json!({}));
                    }
                    object.insert("seen".to_string(), json!(true));
                }
            }),
            json!({"wrap": true}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn recursive_transform_handles_deep_nesting_without_recursion() {
        let mut schema: Value = json!({});
        for _ in 0..10_000 {
            let mut wrapper: Map<String, Value> = Map::new();
            wrapper.insert("not".to_string(), schema);
            schema = Value::Object(wrapper);
        }
        let mut count: usize = 0;
        RecursiveTransform(|_: &mut Value| count += 1).transform(&mut schema);
        let expected: usize = 10_001;
        assert_eq!(expected, count);
        // Drop iteratively too.
        let mut current: Value = schema;
        while let Some(next) = current.get_mut("not").map(Value::take) {
            current = next;
        }
    }

    #[test]
    fn remove_ref_siblings_wraps_a_ref_with_siblings() {
        let expected: Value = json!({
            "allOf": [{"$ref": "#/$defs/A"}],
            "description": "d",
            "properties": {"b": {"allOf": [{"type": "string"}, {"$ref": "#/$defs/B"}], "title": "t"}}
        });
        let actual: Value = transformed(
            RemoveRefSiblings,
            json!({
                "$ref": "#/$defs/A",
                "description": "d",
                "properties": {"b": {"$ref": "#/$defs/B", "allOf": [{"type": "string"}], "title": "t"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn remove_ref_siblings_reaches_a_draft_03_disallow() {
        let expected: Value = json!({
            "disallow": [{"allOf": [{"$ref": "#/definitions/A"}], "description": "d"}]
        });
        let actual: Value = transformed(
            RemoveRefSiblings,
            json!({"disallow": [{"$ref": "#/definitions/A", "description": "d"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn remove_ref_siblings_keeps_a_lone_ref() {
        let expected: Value = json!({"items": {"$ref": "#/$defs/A"}});
        let actual: Value = transformed(RemoveRefSiblings, json!({"items": {"$ref": "#/$defs/A"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn replace_bool_schemas_writes_objects() {
        let expected: Value = json!({
            "additionalProperties": {"not": {}},
            "items": {},
            "properties": {"a": {"not": {}}}
        });
        let actual: Value = transformed(
            ReplaceBoolSchemas::default(),
            json!({"additionalProperties": false, "items": true, "properties": {"a": false}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn replace_bool_schemas_rewrites_a_boolean_root() {
        let expected: Value = json!({"not": {}});
        let actual: Value = transformed(ReplaceBoolSchemas::default(), json!(false));
        assert_eq!(expected, actual);
    }

    #[test]
    fn replace_bool_schemas_can_keep_a_boolean_additional_properties() {
        let expected: Value = json!({
            "additionalProperties": false,
            "properties": {
                "a": {"not": {}},
                "b": {"additionalProperties": {"properties": {"c": {}}}}
            }
        });
        let actual: Value = transformed(
            ReplaceBoolSchemas {
                skip_additional_properties: true,
            },
            json!({
                "additionalProperties": false,
                "properties": {
                    "a": false,
                    "b": {"additionalProperties": {"properties": {"c": true}}}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn replace_const_value_writes_a_one_value_enum() {
        let expected: Value = json!({"properties": {"a": {"enum": ["x"]}}});
        let actual: Value = transformed(
            ReplaceConstValue,
            json!({"properties": {"a": {"const": "x"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn replace_const_value_beside_an_enum_keeps_both() {
        let expected: Value = json!({"allOf": [{"enum": [1]}], "enum": [1, 2]});
        let actual: Value = transformed(ReplaceConstValue, json!({"const": 1, "enum": [1, 2]}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn restrict_formats_keeps_only_the_allowed() {
        let expected: Value = json!({"items": {"format": "uint8"}, "properties": {"a": {}}});
        let actual: Value = transformed(
            RestrictFormats {
                allowed_formats: BTreeSet::from(["uint8".to_string()]),
            },
            json!({"items": {"format": "uint8"}, "properties": {"a": {"format": "int32"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn restrict_formats_defined_by_keeps_the_formats_each_draft_lists() {
        let names: [&str; 8] = [
            "color",
            "host-name",
            "ip-address",
            "ipv4",
            "phone",
            "uri-reference",
            "uriref",
            "uuid",
        ];
        let expected: Vec<(SpecVersion, usize, Vec<&str>)> = vec![
            (
                SpecVersion::Draft00,
                17,
                vec!["color", "ip-address", "phone"],
            ),
            (
                SpecVersion::Draft01,
                17,
                vec!["color", "ip-address", "phone"],
            ),
            (
                SpecVersion::Draft02,
                17,
                vec!["color", "ip-address", "phone"],
            ),
            (
                SpecVersion::Draft03,
                13,
                vec!["color", "host-name", "ip-address", "phone"],
            ),
            (SpecVersion::Draft04, 6, vec!["ipv4"]),
            (SpecVersion::Draft05, 7, vec!["ipv4", "uriref"]),
            (SpecVersion::Draft06, 9, vec!["ipv4", "uri-reference"]),
            (SpecVersion::Draft07, 17, vec!["ipv4", "uri-reference"]),
            (
                SpecVersion::Draft201909,
                19,
                vec!["ipv4", "uri-reference", "uuid"],
            ),
            (
                SpecVersion::Draft202012,
                19,
                vec!["ipv4", "uri-reference", "uuid"],
            ),
        ];
        let actual: Vec<(SpecVersion, usize, Vec<&str>)> = expected
            .iter()
            .map(|(version, _, _)| {
                let allowed: BTreeSet<String> =
                    RestrictFormats::defined_by(*version).allowed_formats;
                let kept: Vec<&str> = names
                    .into_iter()
                    .filter(|name| allowed.contains(*name))
                    .collect();
                (*version, allowed.len(), kept)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_boxed_gen_transform_clones_debugs_and_downcasts() {
        let boxed: Box<dyn GenTransform> = Box::new(RemoveRefSiblings);
        let cloned: Box<dyn GenTransform> = boxed.clone();
        let expected: (String, bool) = (
            "json_schema_rs::reverse_code_gen::transform::RemoveRefSiblings".to_string(),
            true,
        );
        let actual: (String, bool) = (
            format!("{cloned:?}"),
            (cloned.as_ref() as &dyn Any).is::<RemoveRefSiblings>(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn apply_to_document_runs_on_the_root_and_each_definition_in_order() {
        let mut document: Value = json!({
            "$ref": "#/components/schemas/A",
            "components": {"schemas": {"A": {"type": "string"}, "B": {"type": "integer"}}}
        });
        let mut transforms: Vec<Box<dyn GenTransform>> = vec![
            Box::new(|s: &mut Value| s["first"] = json!(true)),
            Box::new(RemoveRefSiblings),
        ];
        apply_to_document(&mut transforms, &mut document, "/components/schemas");
        let expected: Value = json!({
            "allOf": [{"$ref": "#/components/schemas/A"}],
            "components": {"schemas": {
                "A": {"first": true, "type": "string"},
                "B": {"first": true, "type": "integer"}
            }},
            "first": true
        });
        assert_eq!(expected, document);
    }

    #[test]
    fn apply_to_document_runs_once_on_each_definition_nested_in_a_resource() {
        let mut document: Value = json!({
            "$defs": {
                "R": {
                    "$id": "https://example.com/r.json",
                    "$defs": {"Inner": {"$defs": {"Deep": {}}}},
                    "type": "object"
                },
                "S": {}
            }
        });
        let mut transforms: Vec<Box<dyn GenTransform>> = vec![Box::new(|s: &mut Value| {
            let count: u64 = s.get("n").and_then(Value::as_u64).unwrap_or(0);
            s["n"] = json!(count + 1);
            s["keys"] = json!(s.as_object().map_or(0, Map::len));
        })];
        apply_to_document(&mut transforms, &mut document, "/$defs");
        let expected: Value = json!({
            "$defs": {
                "R": {
                    "$defs": {"Inner": {"$defs": {"Deep": {"keys": 1, "n": 1}}, "keys": 1, "n": 1}},
                    "$id": "https://example.com/r.json",
                    "keys": 3,
                    "n": 1,
                    "type": "object"
                },
                "S": {"keys": 1, "n": 1}
            },
            "keys": 1,
            "n": 1
        });
        assert_eq!(expected, document);
    }

    #[test]
    fn apply_to_document_without_definitions_runs_on_the_root() {
        let mut document: Value = json!({"type": "string"});
        let mut transforms: Vec<Box<dyn GenTransform>> =
            vec![Box::new(|s: &mut Value| s["x"] = json!(1))];
        apply_to_document(&mut transforms, &mut document, "/$defs");
        let expected: Value = json!({"type": "string", "x": 1});
        assert_eq!(expected, document);
    }
}
