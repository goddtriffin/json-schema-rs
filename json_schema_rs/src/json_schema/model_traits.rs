//! `Drop`, `Clone`, `PartialEq`, `Debug` and `Serialize` of the schema model, without recursion
//! that the schema's depth can overflow (DESIGN.md, *Nesting limit*). Parsing bounds a parsed
//! schema, but one built in code, or a deep [`Value`] put in it, can nest without limit, and the
//! derived traits recurse once per level.
//!
//! `Drop`, `Clone` and `PartialEq` recurse natively, as fast as the derived impls, for the first
//! [`SCHEMA_NESTING_LIMIT`] levels (as deep as a parsed schema goes), and walk anything deeper
//! with an explicit stack.
//!
//! Each impl lists every field of [`JsonSchema`], so a new field fails to compile until it is
//! handled here.

use super::depth::{
    SCHEMA_NESTING_LIMIT, check_model_nesting, clone_value, detach_containers, drop_iteratively,
    is_container, values_eq,
};
use super::draft3;
use super::json_schema::{JsonSchema, Schema, SchemaRef};
use super::spec_version::SpecVersion;
use super::type_set::TypeSet;
use crate::number;
use serde::ser::{Error as _, SerializeMap};
use serde::{Serialize, Serializer};
use serde_json::{Map, Number, Value};
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

thread_local! {
    /// Schema objects and value containers that `Drop`, `Clone` and `PartialEq` are recursing
    /// through natively on this thread.
    static NATIVE_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// One level of native recursion in `Drop`, `Clone` or `PartialEq`; leaving it (by return or
/// unwind) gives the level back.
struct Native(());

impl Native {
    /// `None` once [`SCHEMA_NESTING_LIMIT`] levels are open on this thread: the caller then
    /// walks the rest with an explicit stack.
    fn enter() -> Option<Self> {
        NATIVE_DEPTH.with(|depth: &Cell<usize>| {
            let open: usize = depth.get();
            (open < SCHEMA_NESTING_LIMIT).then(|| {
                depth.set(open + 1);
                Native(())
            })
        })
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        NATIVE_DEPTH.with(|depth: &Cell<usize>| depth.set(depth.get() - 1));
    }
}

/// A part of a schema tree being dropped, taken out of its parent.
enum Detached {
    Schema(Schema),
    Value(Value),
}

/// Drops `value`, recursing natively within the budget.
fn drop_value(value: Value) {
    match value {
        Value::Array(items) => match Native::enter() {
            Some(_native) => items.into_iter().for_each(drop_value),
            None => drop_iteratively(Value::Array(items)),
        },
        Value::Object(map) => match Native::enter() {
            Some(_native) => map.into_iter().for_each(|(_, value)| drop_value(value)),
            None => drop_iteratively(Value::Object(map)),
        },
        _ => {}
    }
}

/// Within the budget, moves the schema object out to drop it natively here (its subschemas'
/// drops then see the budget), after its values. Past it, drops the tree with an
/// explicit stack: each schema object and each array or object value is emptied of its
/// subschema objects and containers before it drops, so its own drop recurses no further.
///
/// `Drop` sits on `Schema`, not on `JsonSchema`: a `Drop` there would forbid moving fields out of
/// it and building one with `..Default::default()`. So a bare `JsonSchema` drops its own fields
/// natively; each subschema in them is a `Schema` and drops as above, and only a deep value
/// held by the bare root itself recurses.
impl Drop for Schema {
    fn drop(&mut self) {
        let Schema::Object(root) = self else {
            return;
        };
        if let Some(_native) = Native::enter() {
            drop_values_natively(root);
            drop(std::mem::take(&mut **root));
            return;
        }
        let mut parts: Vec<Detached> = Vec::new();
        detach(root, &mut |part: Detached| parts.push(part));
        while let Some(mut part) = parts.pop() {
            match &mut part {
                Detached::Schema(Schema::Object(schema)) => {
                    detach(schema, &mut |part: Detached| parts.push(part));
                }
                Detached::Schema(Schema::Bool(_)) => {}
                Detached::Value(value) => {
                    let mut values: Vec<Value> = Vec::new();
                    detach_containers(value, &mut values);
                    parts.extend(values.into_iter().map(Detached::Value));
                }
            }
        }
    }
}

/// Drops the array and object values of `schema` within the budget: `Value`'s own drop has
/// none.
fn drop_values_natively(schema: &mut JsonSchema) {
    let JsonSchema {
        enum_values,
        const_value,
        default_value,
        examples,
        extensions,
        ..
    } = schema;
    for list in [enum_values, examples].into_iter().flatten() {
        if list.iter().any(is_container) {
            std::mem::take(list).into_iter().for_each(drop_value);
        }
    }
    for slot in [const_value, default_value] {
        if slot.as_ref().is_some_and(is_container) {
            slot.take().into_iter().for_each(drop_value);
        }
    }
    if !extensions.is_empty() {
        std::mem::take(extensions)
            .into_values()
            .for_each(drop_value);
    }
}

/// Moves the subschema objects and the array and object values out of `schema` into `sink`.
fn detach(schema: &mut JsonSchema, sink: &mut impl FnMut(Detached)) {
    let JsonSchema {
        schema: _,
        id: _,
        ref_: _,
        type_: _,
        defs,
        definitions,
        properties,
        additional_properties,
        required: _,
        title: _,
        description: _,
        comment: _,
        enum_values,
        const_value,
        items,
        unique_items: _,
        min_items: _,
        max_items: _,
        minimum: _,
        maximum: _,
        exclusive_minimum: _,
        exclusive_maximum: _,
        multiple_of: _,
        min_length: _,
        max_length: _,
        pattern: _,
        format: _,
        default_value,
        deprecated: _,
        examples,
        all_of,
        any_of,
        one_of,
        extensions,
        dialect_settings: _,
        forms_of: _,
        draft3_numeric_bounds: _,
        openapi: _,
    } = schema;
    let is_object = |schema: &Schema| matches!(schema, Schema::Object(_));
    let maps = [
        defs.take(),
        definitions.take(),
        Some(std::mem::take(properties)),
    ];
    for map in maps.into_iter().flatten() {
        map.into_values()
            .filter(is_object)
            .for_each(|schema: Schema| sink(Detached::Schema(schema)));
    }
    for slot in [additional_properties, items] {
        if let Some(schema) = slot.take().filter(is_object) {
            sink(Detached::Schema(schema));
        }
    }
    for list in [all_of.take(), any_of.take(), one_of.take()]
        .into_iter()
        .flatten()
    {
        list.into_iter()
            .filter(is_object)
            .for_each(|schema: Schema| sink(Detached::Schema(schema)));
    }
    for list in [enum_values.take(), examples.take()].into_iter().flatten() {
        list.into_iter()
            .filter(is_container)
            .for_each(|value: Value| sink(Detached::Value(value)));
    }
    for slot in [const_value, default_value] {
        if let Some(value) = slot.take().filter(is_container) {
            sink(Detached::Value(value));
        }
    }
    std::mem::take(extensions)
        .into_values()
        .filter(is_container)
        .for_each(|value: Value| sink(Detached::Value(value)));
}

/// A copy of `schema` in a subschema position: a schema object becomes an empty placeholder,
/// filled once its own copy is made.
fn placeholder(schema: &Schema) -> Schema {
    match schema {
        Schema::Bool(value) => Schema::Bool(*value),
        Schema::Object(_) => Schema::Object(Box::default()),
    }
}

/// A copy of `value`, recursing natively within the budget.
fn clone_value_native(value: &Value) -> Value {
    match value {
        Value::Array(items) => match Native::enter() {
            Some(_native) => Value::Array(items.iter().map(clone_value_native).collect()),
            None => clone_value(value),
        },
        Value::Object(map) => match Native::enter() {
            Some(_native) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), clone_value_native(value)))
                    .collect(),
            ),
            None => clone_value(value),
        },
        _ => value.clone(),
    }
}

/// A copy of `schema` whose subschemas are copied by `sub` and values by `value`.
fn clone_with(
    schema: &JsonSchema,
    sub: impl Fn(&Schema) -> Schema,
    value: impl Fn(&Value) -> Value,
) -> JsonSchema {
    let JsonSchema {
        schema,
        id,
        ref_,
        type_,
        defs,
        definitions,
        properties,
        additional_properties,
        required,
        title,
        description,
        comment,
        enum_values,
        const_value,
        items,
        unique_items,
        min_items,
        max_items,
        minimum,
        maximum,
        exclusive_minimum,
        exclusive_maximum,
        multiple_of,
        min_length,
        max_length,
        pattern,
        format,
        default_value,
        deprecated,
        examples,
        all_of,
        any_of,
        one_of,
        extensions,
        forms_of,
        draft3_numeric_bounds,
        dialect_settings,
        openapi,
    } = schema;
    let map = |map: &BTreeMap<String, Schema>| -> BTreeMap<String, Schema> {
        map.iter()
            .map(|(key, schema)| (key.clone(), sub(schema)))
            .collect()
    };
    let list = |list: &Vec<Schema>| -> Vec<Schema> { list.iter().map(&sub).collect() };
    let values = |values: &Vec<Value>| -> Vec<Value> { values.iter().map(&value).collect() };
    JsonSchema {
        schema: schema.clone(),
        id: id.clone(),
        ref_: ref_.clone(),
        type_: *type_,
        defs: defs.as_ref().map(map),
        definitions: definitions.as_ref().map(map),
        properties: map(properties),
        additional_properties: additional_properties.as_ref().map(&sub),
        required: required.clone(),
        title: title.clone(),
        description: description.clone(),
        comment: comment.clone(),
        enum_values: enum_values.as_ref().map(values),
        const_value: const_value.as_ref().map(&value),
        items: items.as_ref().map(&sub),
        unique_items: *unique_items,
        min_items: *min_items,
        max_items: *max_items,
        minimum: minimum.clone(),
        maximum: maximum.clone(),
        exclusive_minimum: exclusive_minimum.clone(),
        exclusive_maximum: exclusive_maximum.clone(),
        multiple_of: multiple_of.clone(),
        min_length: *min_length,
        max_length: *max_length,
        pattern: pattern.clone(),
        format: format.clone(),
        default_value: default_value.as_ref().map(&value),
        deprecated: *deprecated,
        examples: examples.as_ref().map(values),
        all_of: all_of.as_ref().map(list),
        any_of: any_of.as_ref().map(list),
        one_of: one_of.as_ref().map(list),
        extensions: extensions
            .iter()
            .map(|(key, data)| (key.clone(), value(data)))
            .collect(),
        forms_of: *forms_of,
        draft3_numeric_bounds: *draft3_numeric_bounds,
        dialect_settings: *dialect_settings,
        openapi: openapi.clone(),
    }
}

/// Within the budget, copies the subschemas natively. Past it, copies the tree in post-order
/// with an explicit stack: each schema object is copied with empty placeholders for its
/// subschema objects (in the positions [`JsonSchema::subschemas_mut`] gives them), filled once
/// their own copies are made.
impl Clone for JsonSchema {
    fn clone(&self) -> Self {
        if let Some(_native) = Native::enter() {
            return clone_with(self, Schema::clone, clone_value_native);
        }
        let mut done: Vec<JsonSchema> = Vec::new();
        let mut stack: Vec<(&JsonSchema, std::vec::IntoIter<&JsonSchema>, usize)> =
            vec![(self, self.subschemas().0.into_iter(), 0)];
        while let Some((_, children, _)) = stack.last_mut() {
            if let Some(child) = children.next() {
                stack.push((child, child.subschemas().0.into_iter(), done.len()));
                continue;
            }
            let Some((source, _, first)) = stack.pop() else {
                break;
            };
            let mut copy: JsonSchema = clone_with(source, placeholder, clone_value);
            for (slot, child) in copy.subschemas_mut().0.into_iter().zip(done.drain(first..)) {
                *slot = child;
            }
            done.push(copy);
        }
        done.pop().unwrap_or_default()
    }
}

/// Compares a pair of schema objects: natively, or by queueing it for later.
type Pairs<'p, 'a> = dyn FnMut(&'a JsonSchema, &'a JsonSchema) -> bool + 'p;

/// Whether the subschemas `a` and `b` are equal, comparing a pair of schema objects by `pairs`.
fn schemas_eq<'a>(a: &'a Schema, b: &'a Schema, pairs: &mut Pairs<'_, 'a>) -> bool {
    match (a, b) {
        (Schema::Bool(a), Schema::Bool(b)) => a == b,
        (Schema::Object(a), Schema::Object(b)) => pairs(a, b),
        _ => false,
    }
}

/// Whether the maps of subschemas `a` and `b` have the same keys and equal subschemas.
fn maps_eq<'a>(
    a: &'a BTreeMap<String, Schema>,
    b: &'a BTreeMap<String, Schema>,
    pairs: &mut Pairs<'_, 'a>,
) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((ka, a), (kb, b))| ka == kb && schemas_eq(a, b, pairs))
}

/// Whether the lists of subschemas `a` and `b` have the same length and equal subschemas.
fn lists_eq<'a>(a: &'a [Schema], b: &'a [Schema], pairs: &mut Pairs<'_, 'a>) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| schemas_eq(a, b, pairs))
}

/// Whether `a` and `b` are both absent, or both present and equal by `eq`.
fn options_eq<'a, T: ?Sized>(
    a: Option<&'a T>,
    b: Option<&'a T>,
    eq: impl FnOnce(&'a T, &'a T) -> bool,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => eq(a, b),
        _ => false,
    }
}

/// Whether `a` equals `b`, recursing natively within the budget.
fn values_eq_native(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(a_items), Value::Array(b_items)) => match Native::enter() {
            Some(_native) => {
                a_items.len() == b_items.len()
                    && a_items
                        .iter()
                        .zip(b_items)
                        .all(|(a, b)| values_eq_native(a, b))
            }
            None => values_eq(a, b),
        },
        (Value::Object(a_map), Value::Object(b_map)) => match Native::enter() {
            Some(_native) => {
                a_map.len() == b_map.len()
                    && a_map.iter().all(|(key, a)| {
                        b_map
                            .get(key)
                            .is_some_and(|b: &Value| values_eq_native(a, b))
                    })
            }
            None => values_eq(a, b),
        },
        (a, b) => a == b,
    }
}

/// Whether the value lists `a` and `b` are equal by `eq`.
fn value_lists_eq(a: &[Value], b: &[Value], eq: fn(&Value, &Value) -> bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| eq(a, b))
}

/// Whether `a` and `b` are equal, comparing their values by `value_eq` and their pairs of
/// subschema objects by `pairs`.
fn fields_eq<'a>(
    a: &'a JsonSchema,
    b: &'a JsonSchema,
    value_eq: fn(&Value, &Value) -> bool,
    pairs: &mut Pairs<'_, 'a>,
) -> bool {
    let JsonSchema {
        schema,
        id,
        ref_,
        type_,
        defs,
        definitions,
        properties,
        additional_properties,
        required,
        title,
        description,
        comment,
        enum_values,
        const_value,
        items,
        unique_items,
        min_items,
        max_items,
        minimum,
        maximum,
        exclusive_minimum,
        exclusive_maximum,
        multiple_of,
        min_length,
        max_length,
        pattern,
        format,
        default_value,
        deprecated,
        examples,
        all_of,
        any_of,
        one_of,
        extensions,
        forms_of,
        draft3_numeric_bounds,
        dialect_settings,
        openapi,
    } = a;
    *schema == b.schema
        && *id == b.id
        && *ref_ == b.ref_
        && *type_ == b.type_
        && *required == b.required
        && *title == b.title
        && *description == b.description
        && *comment == b.comment
        && *unique_items == b.unique_items
        && *min_items == b.min_items
        && *max_items == b.max_items
        && *minimum == b.minimum
        && *maximum == b.maximum
        && *exclusive_minimum == b.exclusive_minimum
        && *exclusive_maximum == b.exclusive_maximum
        && *multiple_of == b.multiple_of
        && *min_length == b.min_length
        && *max_length == b.max_length
        && *pattern == b.pattern
        && *format == b.format
        && *deprecated == b.deprecated
        && *forms_of == b.forms_of
        && *draft3_numeric_bounds == b.draft3_numeric_bounds
        && *dialect_settings == b.dialect_settings
        && *openapi == b.openapi
        && options_eq(enum_values.as_ref(), b.enum_values.as_ref(), |a, b| {
            value_lists_eq(a, b, value_eq)
        })
        && options_eq(const_value.as_ref(), b.const_value.as_ref(), value_eq)
        && options_eq(default_value.as_ref(), b.default_value.as_ref(), value_eq)
        && options_eq(examples.as_ref(), b.examples.as_ref(), |a, b| {
            value_lists_eq(a, b, value_eq)
        })
        && extensions.len() == b.extensions.len()
        && extensions
            .iter()
            .zip(&b.extensions)
            .all(|((ka, a), (kb, b))| ka == kb && value_eq(a, b))
        && options_eq(defs.as_ref(), b.defs.as_ref(), |a, b| maps_eq(a, b, pairs))
        && options_eq(definitions.as_ref(), b.definitions.as_ref(), |a, b| {
            maps_eq(a, b, pairs)
        })
        && maps_eq(properties, &b.properties, pairs)
        && options_eq(
            additional_properties.as_ref(),
            b.additional_properties.as_ref(),
            |a, b| schemas_eq(a, b, pairs),
        )
        && options_eq(items.as_ref(), b.items.as_ref(), |a, b| {
            schemas_eq(a, b, pairs)
        })
        && options_eq(all_of.as_ref(), b.all_of.as_ref(), |a, b| {
            lists_eq(a, b, pairs)
        })
        && options_eq(any_of.as_ref(), b.any_of.as_ref(), |a, b| {
            lists_eq(a, b, pairs)
        })
        && options_eq(one_of.as_ref(), b.one_of.as_ref(), |a, b| {
            lists_eq(a, b, pairs)
        })
}

/// Within the budget, compares the subschemas natively. Past it, compares the trees pair by
/// pair with an explicit stack.
impl PartialEq for JsonSchema {
    fn eq(&self, other: &Self) -> bool {
        if let Some(_native) = Native::enter() {
            return fields_eq(self, other, values_eq_native, &mut |a, b| a == b);
        }
        let mut pairs: Vec<(&JsonSchema, &JsonSchema)> = vec![(self, other)];
        while let Some((a, b)) = pairs.pop() {
            let mut later: Vec<(&JsonSchema, &JsonSchema)> = Vec::new();
            if !fields_eq(a, b, values_eq, &mut |a, b| {
                later.push((a, b));
                true
            }) {
                return false;
            }
            pairs.append(&mut later);
        }
        true
    }
}

thread_local! {
    /// Schema objects and value containers being formatted with `Debug` on this thread.
    static DEBUG_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// The schema being serialized on this thread, its depth already checked.
    static SERIALIZING: Cell<Writing> = const { Cell::new(Writing::Nothing) };
}

/// One level of a schema being formatted with `Debug`; leaving it (by return or unwind) closes
/// it. `None` past [`SCHEMA_NESTING_LIMIT`] levels, where the output stops with `..`.
struct DebugLevel(());

impl DebugLevel {
    fn enter() -> Option<Self> {
        DEBUG_DEPTH.with(|depth| {
            let open: usize = depth.get();
            (open < SCHEMA_NESTING_LIMIT).then(|| {
                depth.set(open + 1);
                DebugLevel(())
            })
        })
    }
}

impl Drop for DebugLevel {
    fn drop(&mut self) {
        DEBUG_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// A value formatted as `Value`'s `Debug` does, but cut off with `..` past
/// [`SCHEMA_NESTING_LIMIT`] levels.
struct DebugValue<'a>(&'a Value);

impl fmt::Debug for DebugValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !is_container(self.0) {
            return fmt::Debug::fmt(self.0, f);
        }
        let Some(_level) = DebugLevel::enter() else {
            return f.write_str("..");
        };
        match self.0 {
            Value::Array(items) => {
                f.write_str("Array ")?;
                f.debug_list()
                    .entries(items.iter().map(DebugValue))
                    .finish()
            }
            Value::Object(map) => {
                f.write_str("Object ")?;
                DebugMap(map).fmt(f)
            }
            scalar => fmt::Debug::fmt(scalar, f),
        }
    }
}

/// The values of a list, each formatted as a [`DebugValue`].
fn debug_values(values: &[Value]) -> Vec<DebugValue<'_>> {
    values.iter().map(DebugValue).collect()
}

/// A `Value` object formatted as a map of [`DebugValue`]s.
struct DebugMap<'a>(&'a Map<String, Value>);

impl fmt::Debug for DebugMap<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(key, value)| (key, DebugValue(value))))
            .finish()
    }
}

/// The `extensions` map formatted as a map of [`DebugValue`]s.
struct DebugExtensions<'a>(&'a BTreeMap<String, Value>);

impl fmt::Debug for DebugExtensions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(key, value)| (key, DebugValue(value))))
            .finish()
    }
}

/// Formats as `#[derive(Debug)]` would, but cut off with `..` past [`SCHEMA_NESTING_LIMIT`]
/// levels of schema objects and value containers.
impl fmt::Debug for JsonSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(_level) = DebugLevel::enter() else {
            return f.write_str("..");
        };
        let JsonSchema {
            schema,
            id,
            ref_,
            type_,
            defs,
            definitions,
            properties,
            additional_properties,
            required,
            title,
            description,
            comment,
            enum_values,
            const_value,
            items,
            unique_items,
            min_items,
            max_items,
            minimum,
            maximum,
            exclusive_minimum,
            exclusive_maximum,
            multiple_of,
            min_length,
            max_length,
            pattern,
            format,
            default_value,
            deprecated,
            examples,
            all_of,
            any_of,
            one_of,
            extensions,
            forms_of,
            draft3_numeric_bounds,
            dialect_settings,
            openapi,
        } = self;
        f.debug_struct("JsonSchema")
            .field("schema", schema)
            .field("id", id)
            .field("ref_", ref_)
            .field("type_", type_)
            .field("defs", defs)
            .field("definitions", definitions)
            .field("properties", properties)
            .field("additional_properties", additional_properties)
            .field("required", required)
            .field("title", title)
            .field("description", description)
            .field("comment", comment)
            .field("enum_values", &enum_values.as_deref().map(debug_values))
            .field("const_value", &const_value.as_ref().map(DebugValue))
            .field("items", items)
            .field("unique_items", unique_items)
            .field("min_items", min_items)
            .field("max_items", max_items)
            .field("minimum", minimum)
            .field("maximum", maximum)
            .field("exclusive_minimum", exclusive_minimum)
            .field("exclusive_maximum", exclusive_maximum)
            .field("multiple_of", multiple_of)
            .field("min_length", min_length)
            .field("max_length", max_length)
            .field("pattern", pattern)
            .field("format", format)
            .field("default_value", &default_value.as_ref().map(DebugValue))
            .field("deprecated", deprecated)
            .field("examples", &examples.as_deref().map(debug_values))
            .field("all_of", all_of)
            .field("any_of", any_of)
            .field("one_of", one_of)
            .field("extensions", &DebugExtensions(extensions))
            .field("forms_of", forms_of)
            .field("draft3_numeric_bounds", draft3_numeric_bounds)
            .field("dialect_settings", dialect_settings)
            .field("openapi", openapi)
            .finish()
    }
}

/// `schema` as a JSON value, without the nesting check of [`JsonSchema`]'s `Serialize`. Only for
/// models already bounded, or bounded later:
/// - codegen's schemas, which were parsed or went through a registry;
/// - models reverse codegen builds from Rust types, whose nesting the Rust source bounds: it
///   writes them as JSON to rewrite them and reads the rewrite back, which reports one past the
///   limit as an error of its own.
pub(crate) fn to_value_unchecked<T: Serialize + ?Sized>(
    schema: &T,
) -> Result<Value, serde_json::Error> {
    let _serializing: Option<Serializing> = Serializing::enter(Writing::Schema);
    serde_json::to_value(schema)
}

/// `schema` as a JSON value that reads back as the same model: unlike [`JsonSchema`]'s
/// `Serialize`, it keeps the empty lists and maps the model holds. The fields serde never reads
/// (`dialect_settings`, `openapi`) are not in it.
///
/// # Errors
///
/// `schema` nests past [`SCHEMA_NESTING_LIMIT`].
pub(crate) fn to_value_as_held(schema: &JsonSchema) -> Result<Value, serde_json::Error> {
    check_model_nesting(SchemaRef::Object(schema)).map_err(serde_json::Error::custom)?;
    let _serializing: Option<Serializing> = Serializing::enter(Writing::AsHeld);
    serde_json::to_value(schema)
}

/// `schema` as a JSON value to compare schemas of any draft by: [`to_value_unchecked`], except that
/// `required` is a list of names and an exclusive bound a number in drafts 0 to 3 too.
#[cfg(feature = "codegen")]
pub(crate) fn to_value_as_modelled(schema: &JsonSchema) -> Result<Value, serde_json::Error> {
    let _serializing: Option<Serializing> = Serializing::enter(Writing::Modelled);
    serde_json::to_value(schema)
}

/// `value`, a part of a model already bounded, as [`to_value_as_held`] writes one.
///
/// # Errors
///
/// `value` holds something JSON cannot.
pub(crate) fn held_value<T: Serialize + ?Sized>(value: &T) -> Result<Value, serde_json::Error> {
    let _serializing: Option<Serializing> = Serializing::enter(Writing::AsHeld);
    serde_json::to_value(value)
}

/// A schema object of one `type` of drafts 0 to 3 that holds schemas.
#[derive(Serialize)]
struct TypeUnion<'a> {
    #[serde(rename = "type")]
    any_of: TypeSchemas<'a>,
}

/// The schemas of a `type` of drafts 0 to 3, which from draft 2 on must be distinct as written:
/// two the model tells apart may be written alike (`"type": "string"` and `"type": ["string"]`),
/// and a model built in code may repeat one.
struct TypeSchemas<'a> {
    schemas: &'a [Schema],
    distinct: bool,
}

impl Serialize for TypeSchemas<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let TypeSchemas { schemas, distinct } = self;
        if schemas.len() < 2 || !distinct {
            return schemas.serialize(serializer);
        }
        let mut values: Vec<Value> = schemas
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(S::Error::custom)?;
        draft3::make_distinct(&mut values);
        values.serialize(serializer)
    }
}

/// An entry of the `extends` of drafts 0 to 3.
#[derive(Serialize)]
#[serde(untagged)]
enum Extended<'a> {
    Schema(&'a Schema),
    Union(TypeUnion<'a>),
    /// Requires properties the schema that extends it does not define.
    Requires {
        properties: BTreeMap<&'a str, RequiredOnly>,
    },
}

/// A property schema that only says the property must be there: `{"required": true}` in draft 3,
/// `{}` in drafts 0 to 2.
#[derive(Serialize)]
struct RequiredOnly {
    #[serde(skip_serializing_if = "Option::is_none")]
    required: Option<bool>,
}

/// The `properties` of a schema in the own form of a draft from 0 to 3 (`version`), which say
/// themselves whether they are `required` (draft-03 §5.7, draft-00 §5.4).
struct OwnProperties<'a> {
    properties: &'a BTreeMap<String, Schema>,
    required: &'a [String],
    version: SpecVersion,
}

impl Serialize for OwnProperties<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let required: BTreeSet<&str> = self.required.iter().map(String::as_str).collect();
        serializer.collect_map(self.properties.iter().map(|(name, schema)| {
            let property: OwnProperty<'_> = OwnProperty {
                schema,
                required: required.contains(name.as_str()),
                version: self.version,
            };
            (name, property)
        }))
    }
}

/// One of the [`OwnProperties`].
struct OwnProperty<'a> {
    schema: &'a Schema,
    required: bool,
    version: SpecVersion,
}

impl Serialize for OwnProperty<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Schema::Object(schema) = self.schema else {
            return self.schema.serialize(serializer);
        };
        let draft3: bool = self.version == SpecVersion::Draft03;
        let stated: Option<bool> = draft3::states_required(schema, self.version);
        // In draft 3, the `required` of a property joins the list.
        let joins: bool = draft3 && schema.extensions.contains_key("required");
        // A `$ref` that is not listed is as required as what it names says.
        if stated.unwrap_or(false) == self.required || (joins && !self.required) {
            return schema.serialize(serializer);
        }
        let presence: Presence = match (draft3, self.required) {
            (true, required) => Presence::Required(required),
            (false, required) => Presence::Optional(!required),
        };
        // Its own keyword would mean something else in a resource with a `$schema`, and nothing
        // beside a `$ref` in drafts 0 to 2; in draft 3 its name may be taken.
        if schema.schema.is_none() && stated.is_some() && !joins {
            return schema.write(serializer, presence);
        }
        let mut map: S::SerializeMap = serializer.serialize_map(None)?;
        match presence {
            // One it extends may say that it is optional.
            Presence::Optional(optional) => map.serialize_entry("optional", &optional)?,
            presence => presence.write(&mut map)?,
        }
        map.serialize_entry("extends", &[schema])?;
        map.end()
    }
}

/// What a property schema of drafts 0 to 3 is written to say of the property's presence.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Presence {
    /// What its [`extensions`](JsonSchema::extensions) hold.
    AsHeld,
    /// Draft 3's `required`.
    Required(bool),
    /// The `optional` of drafts 0 to 2, in place of any it holds.
    Optional(bool),
}

impl Presence {
    /// Writes the keyword into `map` unless it says what its absence does.
    fn write<M: SerializeMap>(self, map: &mut M) -> Result<(), M::Error> {
        match self {
            Presence::Required(true) => map.serialize_entry("required", &true),
            Presence::Optional(true) => map.serialize_entry("optional", &true),
            Presence::AsHeld | Presence::Required(false) | Presence::Optional(false) => Ok(()),
        }
    }
}

/// A numeric bound in the own form of drafts 0 to 3: the bound, and whether it is exclusive. Of an inclusive
/// and an exclusive one, the tighter (`tighter`, how the exclusive one compares when it is).
fn draft3_bound<'a>(
    inclusive: Option<&'a Number>,
    exclusive: Option<&'a Number>,
    tighter: Ordering,
) -> (Option<&'a Number>, Option<bool>) {
    match (inclusive, exclusive) {
        (Some(inclusive), Some(exclusive))
            if ![tighter, Ordering::Equal].contains(&number::cmp_num(exclusive, inclusive)) =>
        {
            (Some(inclusive), None)
        }
        (_, Some(exclusive)) => (Some(exclusive), Some(true)),
        (inclusive, None) => (inclusive, None),
    }
}

/// Writes `key: value` into `map` when `value` is present.
fn entry<M: SerializeMap, T: Serialize + ?Sized>(
    map: &mut M,
    key: &str,
    value: Option<&T>,
) -> Result<(), M::Error> {
    match value {
        Some(value) => map.serialize_entry(key, value),
        None => Ok(()),
    }
}

/// Writes `all_of` and `any_of` as the `extends` and `type` of drafts 0 to 3. When `type` holds
/// type names already (`beside_type`), the union is one more schema to extend; so is one that
/// requires the properties `missing`, which have no schema here to say so.
fn own_combined<M: SerializeMap>(
    map: &mut M,
    all_of: Option<&Vec<Schema>>,
    any_of: Option<TypeSchemas<'_>>,
    beside_type: bool,
    missing: BTreeMap<&str, RequiredOnly>,
) -> Result<(), M::Error> {
    let any_of: Option<TypeUnion<'_>> = any_of.map(|any_of| TypeUnion { any_of });
    let (union, any_of): (Option<TypeUnion<'_>>, Option<TypeUnion<'_>>) = if beside_type {
        (any_of, None)
    } else {
        (None, any_of)
    };
    let added: Vec<Extended<'_>> = union
        .map(Extended::Union)
        .into_iter()
        .chain((!missing.is_empty()).then_some(Extended::Requires {
            properties: missing,
        }))
        .collect();
    if added.is_empty() {
        entry(map, "extends", all_of)?;
    } else {
        let extends: Vec<Extended<'_>> = all_of
            .into_iter()
            .flatten()
            .map(Extended::Schema)
            .chain(added)
            .collect();
        entry(map, "extends", Some(&extends))?;
    }
    entry(map, "type", any_of.as_ref().map(|union| &union.any_of))
}

/// How a schema is being serialized.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Writing {
    /// None is.
    Nothing,
    /// Without the empty lists and maps, as `Serialize` writes one.
    Schema,
    /// With them ([`to_value_as_held`]).
    AsHeld,
    /// As [`Writing::Schema`], with the model's own `required` and exclusive bounds in place of
    /// those of drafts 0 to 3 ([`to_value_as_modelled`]).
    Modelled,
}

/// Marks this thread as serializing a schema whose depth is checked; leaving it (by return or
/// unwind) clears the mark.
struct Serializing(());

impl Serializing {
    /// `None` when an enclosing schema on this thread is already being serialized.
    fn enter(writing: Writing) -> Option<Self> {
        SERIALIZING.with(|serializing| {
            (serializing.get() == Writing::Nothing).then(|| {
                serializing.set(writing);
                Serializing(())
            })
        })
    }
}

impl Drop for Serializing {
    fn drop(&mut self) {
        SERIALIZING.with(|serializing| serializing.set(Writing::Nothing));
    }
}

/// Writes the schema object: each keyword the model holds, when present, under its JSON name and
/// in field order, then the `extensions`. Fails, writing nothing, when the document would nest
/// deeper than [`SCHEMA_NESTING_LIMIT`] (which no parser of this library would read back):
/// the outermost schema checks the whole tree first, so the recursion below it is bounded.
impl Serialize for JsonSchema {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.write(serializer, Presence::AsHeld)
    }
}

impl JsonSchema {
    /// [`Serialize`], as a property schema that says `presence` in a schema written in the own
    /// form of a draft from 0 to 3.
    #[expect(clippy::too_many_lines, reason = "one line per field")]
    fn write<S: Serializer>(&self, serializer: S, presence: Presence) -> Result<S::Ok, S::Error> {
        let _serializing: Option<Serializing> = match Serializing::enter(Writing::Schema) {
            Some(serializing) => {
                check_model_nesting(SchemaRef::Object(self)).map_err(S::Error::custom)?;
                Some(serializing)
            }
            None => None,
        };
        let JsonSchema {
            schema,
            id,
            ref_,
            type_,
            defs,
            definitions,
            properties,
            additional_properties,
            required,
            title,
            description,
            comment,
            enum_values,
            const_value,
            items,
            unique_items,
            min_items,
            max_items,
            minimum,
            maximum,
            exclusive_minimum,
            exclusive_maximum,
            multiple_of,
            min_length,
            max_length,
            pattern,
            format,
            default_value,
            deprecated,
            examples,
            all_of,
            any_of,
            one_of,
            extensions,
            forms_of,
            draft3_numeric_bounds,
            dialect_settings: _,
            openapi: _,
        } = self;
        let writing: Writing = SERIALIZING.with(Cell::get);
        let as_held: bool = writing == Writing::AsHeld;
        let own_values: Option<SpecVersion> = forms_of.filter(|_| writing != Writing::Modelled);
        let boolean_bounds: bool = own_values.is_some() && !*draft3_numeric_bounds;
        // Drafts 0 to 2 write `optional`, `minimumCanEqual` and `maximumCanEqual`.
        let before_draft3: bool = forms_of.is_some_and(|version| version != SpecVersion::Draft03);
        let mut map: S::SerializeMap = serializer.serialize_map(None)?;
        let defs: Option<&BTreeMap<String, Schema>> =
            defs.as_ref().filter(|m| as_held || !m.is_empty());
        let definitions: Option<&BTreeMap<String, Schema>> =
            definitions.as_ref().filter(|m| as_held || !m.is_empty());
        let properties: Option<&BTreeMap<String, Schema>> =
            Some(properties).filter(|m| !m.is_empty());
        let required: Option<&Vec<String>> = required.as_ref().filter(|r| as_held || !r.is_empty());
        let (listed, stated): (Option<&Vec<String>>, &[String]) = if own_values.is_some() {
            (None, required.map_or(&[], Vec::as_slice))
        } else {
            (required, &[])
        };
        let missing: BTreeMap<&str, RequiredOnly> = stated
            .iter()
            .filter(|name| properties.is_none_or(|properties| !properties.contains_key(*name)))
            .map(|name| {
                let required: Option<bool> = (!before_draft3).then_some(true);
                (name.as_str(), RequiredOnly { required })
            })
            .collect();
        let (minimum, above): (Option<&Number>, Option<bool>) = if boolean_bounds {
            draft3_bound(
                minimum.as_ref(),
                exclusive_minimum.as_ref(),
                Ordering::Greater,
            )
        } else {
            (minimum.as_ref(), None)
        };
        let (maximum, below): (Option<&Number>, Option<bool>) = if boolean_bounds {
            draft3_bound(maximum.as_ref(), exclusive_maximum.as_ref(), Ordering::Less)
        } else {
            (maximum.as_ref(), None)
        };
        let all_of: Option<&Vec<Schema>> = all_of.as_ref().filter(|l| as_held || !l.is_empty());
        let any_of: Option<&Vec<Schema>> = any_of.as_ref().filter(|l| as_held || !l.is_empty());
        let one_of: Option<&Vec<Schema>> = one_of.as_ref().filter(|l| as_held || !l.is_empty());
        entry(&mut map, "$schema", schema.as_ref())?;
        entry(&mut map, "$id", id.as_ref())?;
        entry(&mut map, "$ref", ref_.as_ref())?;
        // A repeated name is refused in draft 3 and says nothing in the others.
        match type_.filter(|_| as_held).and_then(TypeSet::repeated_names) {
            Some(names) => map.serialize_entry("type", &names)?,
            None => entry(&mut map, "type", type_.as_ref())?,
        }
        entry(&mut map, "$defs", defs)?;
        entry(&mut map, "definitions", definitions)?;
        if let Some(version) = own_values {
            let properties: Option<OwnProperties<'_>> =
                properties.map(|properties| OwnProperties {
                    properties,
                    required: stated,
                    version,
                });
            entry(&mut map, "properties", properties.as_ref())?;
        } else {
            entry(&mut map, "properties", properties)?;
        }
        entry(
            &mut map,
            "additionalProperties",
            additional_properties.as_ref(),
        )?;
        entry(&mut map, "required", listed)?;
        presence.write(&mut map)?;
        entry(&mut map, "title", title.as_ref())?;
        entry(&mut map, "description", description.as_ref())?;
        entry(&mut map, "$comment", comment.as_ref())?;
        entry(&mut map, "enum", enum_values.as_ref())?;
        entry(&mut map, "const", const_value.as_ref())?;
        entry(&mut map, "items", items.as_ref())?;
        entry(&mut map, "uniqueItems", unique_items.as_ref())?;
        entry(&mut map, "minItems", min_items.as_ref())?;
        entry(&mut map, "maxItems", max_items.as_ref())?;
        entry(&mut map, "minimum", minimum)?;
        entry(&mut map, "maximum", maximum)?;
        if boolean_bounds && before_draft3 {
            entry(
                &mut map,
                "minimumCanEqual",
                above.map(|above| !above).as_ref(),
            )?;
            entry(
                &mut map,
                "maximumCanEqual",
                below.map(|below| !below).as_ref(),
            )?;
        } else if boolean_bounds {
            entry(&mut map, "exclusiveMinimum", above.as_ref())?;
            entry(&mut map, "exclusiveMaximum", below.as_ref())?;
        } else {
            entry(&mut map, "exclusiveMinimum", exclusive_minimum.as_ref())?;
            entry(&mut map, "exclusiveMaximum", exclusive_maximum.as_ref())?;
        }
        // Drafts 0 and 1 have only multiples of a power of ten, by its decimal places.
        let places: Option<u64> = multiple_of
            .as_ref()
            .filter(|_| matches!(forms_of, Some(SpecVersion::Draft00 | SpecVersion::Draft01)))
            .and_then(number::decimal_places);
        if places.is_some() {
            entry(&mut map, "maxDecimal", places.as_ref())?;
        } else {
            let divisor: &str = if forms_of.is_some() {
                "divisibleBy"
            } else {
                "multipleOf"
            };
            entry(&mut map, divisor, multiple_of.as_ref())?;
        }
        entry(&mut map, "minLength", min_length.as_ref())?;
        entry(&mut map, "maxLength", max_length.as_ref())?;
        entry(&mut map, "pattern", pattern.as_ref())?;
        entry(&mut map, "format", format.as_ref())?;
        entry(&mut map, "default", default_value.as_ref())?;
        entry(&mut map, "deprecated", deprecated.as_ref())?;
        entry(&mut map, "examples", examples.as_ref())?;
        if let Some(version) = forms_of {
            let any_of: Option<TypeSchemas<'_>> = any_of.map(|schemas| TypeSchemas {
                schemas,
                distinct: !matches!(version, SpecVersion::Draft00 | SpecVersion::Draft01),
            });
            own_combined(&mut map, all_of, any_of, type_.is_some(), missing)?;
        } else {
            entry(&mut map, "allOf", all_of)?;
            entry(&mut map, "anyOf", any_of)?;
        }
        entry(&mut map, "oneOf", one_of)?;
        for (key, value) in extensions {
            if key == "optional" && matches!(presence, Presence::Optional(_)) {
                continue;
            }
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}
