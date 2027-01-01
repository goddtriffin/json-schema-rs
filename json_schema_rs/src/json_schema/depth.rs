//! The nesting guard that keeps schema parsing from overflowing the stack (DESIGN.md, *Nesting
//! limit*).

use super::error::JsonSchemaParseError;
use super::json_schema::{JsonSchema, Schema, SchemaRef};
use crate::json_pointer::JsonPointer;
use crate::shown::shown_key;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::map::Entry;
use serde_json::{Map, Number, Value};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;

/// The deepest nesting of arrays and objects a schema document may have, counting the root
/// object as 1. It is the deepest nesting `serde_json` reads from text by default (its recursion
/// limit of 128 stops at the 128th container), so every document `serde_json` can read from text
/// parses from a [`Value`] or any other Deserializer too, and no deeper one does.
pub const SCHEMA_NESTING_LIMIT: usize = 127;

thread_local! {
    /// Arrays and objects of a schema document being deserialized on this thread.
    static OPEN_CONTAINERS: Cell<usize> = const { Cell::new(0) };
}

/// One array or object being deserialized; leaving it (by return or unwind) closes the level.
pub(super) struct Level(());

impl Level {
    /// Opens a level, or fails with a `D::Error` when [`SCHEMA_NESTING_LIMIT`] arrays and objects
    /// are already open on this thread. Deserializing recurses once per container, and a
    /// deserializer other than `serde_json`'s text reader (a [`Value`], another format) may set
    /// no limit of its own.
    pub(super) fn enter<E: de::Error>() -> Result<Self, E> {
        OPEN_CONTAINERS.with(|open| {
            let depth: usize = open.get();
            if depth >= SCHEMA_NESTING_LIMIT {
                return Err(E::custom(format_args!(
                    "arrays and objects nested deeper than {SCHEMA_NESTING_LIMIT} levels"
                )));
            }
            open.set(depth + 1);
            Ok(Level(()))
        })
    }
}

impl Drop for Level {
    fn drop(&mut self) {
        OPEN_CONTAINERS.with(|open| open.set(open.get() - 1));
    }
}

/// Reads an array, each element with `S`, as one nesting level.
#[derive(Clone, Copy)]
pub(super) struct List<S>(pub(super) S);

impl<'de, S: DeserializeSeed<'de> + Copy> DeserializeSeed<'de> for List<S> {
    type Value = Vec<S::Value>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, S: DeserializeSeed<'de> + Copy> Visitor<'de> for List<S> {
    type Value = Vec<S::Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let _level: Level = Level::enter()?;
        let mut items: Vec<S::Value> = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024));
        while let Some(item) = seq.next_element_seed(self.0)? {
            items.push(item);
        }
        Ok(items)
    }
}

/// Reads a JSON value in a data position (`const`, `enum`, `default`, `examples`, an unknown
/// keyword, an array `items`), or a whole document read as a `Value`, as `Value`'s own
/// `Deserialize` does but for two things: a key repeated in one object is an error (`Value` keeps
/// its last value), and each array and object is one nesting level, so a deep value fails with an
/// error instead of overflowing the stack.
#[derive(Clone, Copy)]
pub(super) struct DataValue;

impl<'de> DeserializeSeed<'de> for DataValue {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for DataValue {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Value, E> {
        <Number as de::Deserialize>::deserialize(de::value::I128Deserializer::<E>::new(v))
            .map(Value::Number)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Value, E> {
        <Number as de::Deserialize>::deserialize(de::value::U128Deserializer::<E>::new(v))
            .map(Value::Number)
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_string()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        self.deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Value, A::Error> {
        List(self).visit_seq(seq).map(Value::Array)
    }

    /// An object, or, with the `arbitrary-precision` feature, a number as `serde_json` hands it
    /// over (a one-entry map holding its text), which is no container and opens no level.
    /// Without the feature that map is an object like any other, as in `serde_json`'s own `Value`.
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        #[cfg(feature = "arbitrary-precision")]
        let first: Option<String> = match map.next_key_seed(FirstKey)? {
            Some(None) => {
                let text: String = map.next_value()?;
                return text
                    .parse::<Number>()
                    .map(Value::Number)
                    .map_err(de::Error::custom);
            }
            Some(key) => key,
            None => None,
        };
        #[cfg(not(feature = "arbitrary-precision"))]
        let first: Option<String> = map.next_key()?;
        let _level: Level = Level::enter()?;
        let mut object: Map<String, Value> = Map::new();
        let mut next: Option<String> = first;
        while let Some(key) = next {
            match object.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(map.next_value_seed(self)?);
                }
                Entry::Occupied(entry) => return Err(repeated_key(entry.key())),
            }
            next = map.next_key()?;
        }
        Ok(Value::Object(object))
    }
}

/// Reads an object's first key: `None` is the key `serde_json` hands a number over under, told apart
/// without copying it.
#[cfg(feature = "arbitrary-precision")]
struct FirstKey;

#[cfg(feature = "arbitrary-precision")]
impl<'de> DeserializeSeed<'de> for FirstKey {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

#[cfg(feature = "arbitrary-precision")]
impl Visitor<'_> for FirstKey {
    type Value = Option<String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string key")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok((v != crate::integer::NUMBER_TOKEN).then(|| v.to_string()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok((v != crate::integer::NUMBER_TOKEN).then_some(v))
    }
}

/// The error for a key an object holds twice, worded as serde's `duplicate_field`, the key as
/// [`shown_key`] shows it. Raised before the second value is read, so the position `serde_json`
/// adds is the second key's end, or after the whitespace that follows it, which the reader of a
/// whole text corrects.
#[cold]
pub(super) fn repeated_key<E: de::Error>(key: &str) -> E {
    E::custom(format_args!("{REPEATED_KEY}{}`", shown_key(key)))
}

/// How [`repeated_key`]'s message starts.
const REPEATED_KEY: &str = "duplicate field `";

/// Whether `error`, from reading a [`DataValue`], is [`repeated_key`]'s: `serde_json` keeps no more
/// of a custom error than its message.
pub(crate) fn is_repeated_key(error: &serde_json::Error) -> bool {
    error.is_data() && error.to_string().starts_with(REPEATED_KEY)
}

/// How the walk reached a container, for the pointer of the error.
#[derive(Clone, Copy)]
enum Step<'v> {
    Root,
    Index(usize),
    Key(&'v str),
}

/// The containers left to visit in one open container.
enum Children<'v> {
    Array(std::iter::Enumerate<std::slice::Iter<'v, Value>>),
    Object(serde_json::map::Iter<'v>),
}

impl<'v> Children<'v> {
    fn of(value: &'v Value) -> Option<Self> {
        match value {
            Value::Array(items) => Some(Children::Array(items.iter().enumerate())),
            Value::Object(map) => Some(Children::Object(map.iter())),
            _ => None,
        }
    }

    fn next(&mut self) -> Option<(Step<'v>, &'v Value)> {
        match self {
            Children::Array(items) => items.next().map(|(i, v)| (Step::Index(i), v)),
            Children::Object(map) => map.next().map(|(k, v)| (Step::Key(k), v)),
        }
    }
}

/// Fails with [`JsonSchemaParseError::DepthLimitExceeded`] when `value` nests arrays and objects
/// deeper than [`SCHEMA_NESTING_LIMIT`], pointing at the first container past it in document
/// order: the same documents the model's `Deserialize` rejects with its [`Level`] counter, but
/// with a typed error and its pointer. Iterative.
pub(super) fn check_nesting(value: &Value) -> Result<(), JsonSchemaParseError> {
    let Some(children) = Children::of(value) else {
        return Ok(());
    };
    let mut stack: Vec<(Step<'_>, Children<'_>)> = vec![(Step::Root, children)];
    while let Some((_, open)) = stack.last_mut() {
        let Some((step, child)) = open.next() else {
            stack.pop();
            continue;
        };
        let Some(children) = Children::of(child) else {
            continue;
        };
        if stack.len() == SCHEMA_NESTING_LIMIT {
            return Err(too_deep(stack.iter().map(|(step, _)| *step).chain([step])));
        }
        stack.push((step, children));
    }
    Ok(())
}

/// The error for the container reached through `steps`, the first past the limit.
fn too_deep<'v>(steps: impl Iterator<Item = Step<'v>>) -> JsonSchemaParseError {
    let segments: Vec<String> = steps
        .filter_map(|step| match step {
            Step::Root => None,
            Step::Index(i) => Some(i.to_string()),
            Step::Key(key) => Some(key.to_string()),
        })
        .collect();
    let path: JsonPointer = JsonPointer::from_segments(segments.iter().map(String::as_str));
    JsonSchemaParseError::DepthLimitExceeded {
        limit: SCHEMA_NESTING_LIMIT,
        path,
    }
}

/// One container of the document a schema model serializes to.
#[derive(Clone, Copy)]
enum Node<'v> {
    /// A schema object.
    Schema(&'v JsonSchema),
    /// An object of subschemas (`$defs`, `definitions`, `properties`).
    Schemas(&'v BTreeMap<String, Schema>),
    /// An array of subschemas (`allOf`, `anyOf`, `oneOf`).
    List(&'v [Schema]),
    /// An array of values (`enum`, `examples`).
    Values(&'v [Value]),
    /// An array or object value.
    Value(&'v Value),
    /// An array of strings (`type`, `required`): it holds no container.
    Strings,
}

impl<'v> Node<'v> {
    /// The node of a schema in a subschema position: a boolean schema is no container.
    fn schema(schema: &'v Schema) -> Option<Self> {
        schema.as_object().map(Node::Schema)
    }

    /// The node of a value: only arrays and objects are containers.
    fn value(value: &'v Value) -> Option<Self> {
        matches!(value, Value::Array(_) | Value::Object(_)).then_some(Node::Value(value))
    }

    /// Appends the containers this one holds, in the order [`Serialize`](serde::Serialize)
    /// writes them.
    fn children(self, out: &mut Vec<(Step<'v>, Node<'v>)>) {
        match self {
            Node::Schema(schema) => schema_children(schema, out),
            Node::Schemas(map) => out.extend(
                map.iter()
                    .filter_map(|(key, schema)| Some((Step::Key(key), Node::schema(schema)?))),
            ),
            Node::List(list) => out.extend(
                list.iter()
                    .enumerate()
                    .filter_map(|(i, schema)| Some((Step::Index(i), Node::schema(schema)?))),
            ),
            Node::Values(values) => out.extend(
                values
                    .iter()
                    .enumerate()
                    .filter_map(|(i, value)| Some((Step::Index(i), Node::value(value)?))),
            ),
            Node::Value(value) => {
                if let Some(mut children) = Children::of(value) {
                    while let Some((step, child)) = children.next() {
                        if let Some(node) = Node::value(child) {
                            out.push((step, node));
                        }
                    }
                }
            }
            Node::Strings => {}
        }
    }
}

/// Appends the containers of the object `schema` serializes to, as its `Serialize` writes
/// them: every field is listed, so a new one fails to compile until it is placed here.
fn schema_children<'v>(schema: &'v JsonSchema, out: &mut Vec<(Step<'v>, Node<'v>)>) {
    let JsonSchema {
        schema: _,
        id: _,
        ref_: _,
        type_,
        defs,
        definitions,
        properties,
        additional_properties,
        required,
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
        draft3_forms: _,
        draft3_numeric_bounds: _,
        dialect_settings: _,
        openapi: _,
    } = schema;
    let mut push = |key: &'static str, node: Option<Node<'v>>| {
        if let Some(node) = node {
            out.push((Step::Key(key), node));
        }
    };
    push(
        "type",
        type_
            .as_ref()
            .filter(|types| types.single().is_none())
            .map(|_| Node::Strings),
    );
    let schemas =
        |map: &'v BTreeMap<String, Schema>| (!map.is_empty()).then_some(Node::Schemas(map));
    push("$defs", defs.as_ref().and_then(schemas));
    push("definitions", definitions.as_ref().and_then(schemas));
    push("properties", schemas(properties));
    push(
        "additionalProperties",
        additional_properties.as_ref().and_then(Node::schema),
    );
    push(
        "required",
        required
            .as_ref()
            .filter(|names| !names.is_empty())
            .map(|_| Node::Strings),
    );
    push("enum", enum_values.as_deref().map(Node::Values));
    push("const", const_value.as_ref().and_then(Node::value));
    push("items", items.as_ref().and_then(Node::schema));
    push("default", default_value.as_ref().and_then(Node::value));
    push("examples", examples.as_deref().map(Node::Values));
    let list = |list: &'v Vec<Schema>| (!list.is_empty()).then_some(Node::List(list));
    push("allOf", all_of.as_ref().and_then(list));
    push("anyOf", any_of.as_ref().and_then(list));
    push("oneOf", one_of.as_ref().and_then(list));
    out.extend(
        extensions
            .iter()
            .filter_map(|(key, value)| Some((Step::Key(key), Node::value(value)?))),
    );
}

/// How many schemas `schema` holds, itself and the boolean schemas of its maps and lists
/// included; an array or object of a keyword kept as a value counts as one too, since it can hold
/// schemas. Iterative.
#[cfg(feature = "from-rust")]
pub(crate) fn schema_count(schema: &JsonSchema) -> usize {
    let booleans =
        |count: usize, schema: &Schema| count + usize::from(schema.as_object().is_none());
    let mut count: usize = 0;
    let mut open: Vec<(Step<'_>, Node<'_>)> = vec![(Step::Root, Node::Schema(schema))];
    while let Some((_, node)) = open.pop() {
        count += match node {
            Node::Schema(_) | Node::Value(_) => 1,
            Node::Schemas(map) => map.values().fold(0, booleans),
            Node::List(list) => list.iter().fold(0, booleans),
            Node::Values(_) | Node::Strings => 0,
        };
        node.children(&mut open);
    }
    count
}

/// The memory, in bytes, of what the schemas in `schema` hold beside themselves: their values
/// (`enum`, `examples`, `default`, unknown keywords), names and texts. Iterative.
#[cfg(feature = "from-rust")]
pub(crate) fn content_size(schema: &JsonSchema) -> usize {
    /// What `value` holds, without the arrays and objects in it.
    fn held(value: &Value) -> usize {
        match value {
            Value::String(text) => text.len(),
            Value::Array(values) => list(values),
            Value::Object(map) => map
                .iter()
                .map(|(key, value)| key.len() + size_of::<(String, Value)>() + scalar(value))
                .sum(),
            Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        }
    }
    fn scalar(value: &Value) -> usize {
        value.as_str().map_or(0, str::len)
    }
    fn list(values: &[Value]) -> usize {
        size_of_val(values) + values.iter().map(scalar).sum::<usize>()
    }
    let texts = |schema: &JsonSchema| -> usize {
        let texts: usize = [
            &schema.title,
            &schema.description,
            &schema.comment,
            &schema.pattern,
        ]
        .into_iter()
        .flatten()
        .map(String::len)
        .sum();
        let values: usize = [&schema.default_value, &schema.const_value]
            .into_iter()
            .flatten()
            .map(scalar)
            .sum();
        let extensions: usize = schema
            .extensions
            .iter()
            .map(|(key, value)| key.len() + size_of::<(String, Value)>() + scalar(value))
            .sum();
        texts + values + extensions
    };
    let mut size: usize = 0;
    let mut open: Vec<(Step<'_>, Node<'_>)> = vec![(Step::Root, Node::Schema(schema))];
    while let Some((_, node)) = open.pop() {
        size += match node {
            Node::Schema(schema) => texts(schema),
            Node::Schemas(map) => map.keys().map(String::len).sum(),
            Node::Values(values) => list(values),
            Node::Value(value) => held(value),
            Node::List(_) | Node::Strings => 0,
        };
        node.children(&mut open);
    }
    size
}

/// Whether the containers of the schema object `schema`, at `depth`, all nest within the limit,
/// counted as [`schema_children`] counts them. Recurses, at most [`SCHEMA_NESTING_LIMIT`] + 1
/// levels deep: it allocates nothing, so it is the fast path of [`check_model_nesting`].
pub(super) fn schema_fits(schema: &JsonSchema, depth: usize) -> bool {
    let JsonSchema {
        schema: _,
        id: _,
        ref_: _,
        type_,
        defs,
        definitions,
        properties,
        additional_properties,
        required,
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
        draft3_forms: _,
        draft3_numeric_bounds: _,
        dialect_settings: _,
        openapi: _,
    } = schema;
    if depth > SCHEMA_NESTING_LIMIT {
        return false;
    }
    let child: usize = depth + 1;
    let room: bool = child <= SCHEMA_NESTING_LIMIT;
    let sub = |schema: &Schema, depth: usize| match schema {
        Schema::Object(schema) => schema_fits(schema, depth),
        Schema::Bool(_) => true,
    };
    let map = |map: &BTreeMap<String, Schema>| {
        map.is_empty() || (room && map.values().all(|schema| sub(schema, child + 1)))
    };
    let list = |list: &Vec<Schema>| {
        list.is_empty() || (room && list.iter().all(|schema| sub(schema, child + 1)))
    };
    let values = |values: &Vec<Value>| {
        room && values
            .iter()
            .all(|value: &Value| value_fits(value, child + 1))
    };
    type_
        .as_ref()
        .is_none_or(|types| types.single().is_some() || room)
        && required
            .as_ref()
            .is_none_or(|names| names.is_empty() || room)
        && defs.as_ref().is_none_or(map)
        && definitions.as_ref().is_none_or(map)
        && map(properties)
        && additional_properties
            .as_ref()
            .is_none_or(|schema| sub(schema, child))
        && items.as_ref().is_none_or(|schema| sub(schema, child))
        && all_of.as_ref().is_none_or(list)
        && any_of.as_ref().is_none_or(list)
        && one_of.as_ref().is_none_or(list)
        && enum_values.as_ref().is_none_or(values)
        && examples.as_ref().is_none_or(values)
        && const_value
            .as_ref()
            .is_none_or(|value| value_fits(value, child))
        && default_value
            .as_ref()
            .is_none_or(|value| value_fits(value, child))
        && extensions.values().all(|value| value_fits(value, child))
}

/// Whether `value`, at `depth`, nests its containers within the limit. Recurses, at most
/// [`SCHEMA_NESTING_LIMIT`] + 1 levels deep.
pub(super) fn value_fits(value: &Value, depth: usize) -> bool {
    match value {
        Value::Array(items) => {
            depth <= SCHEMA_NESTING_LIMIT && items.iter().all(|item| value_fits(item, depth + 1))
        }
        Value::Object(map) => {
            depth <= SCHEMA_NESTING_LIMIT && map.values().all(|item| value_fits(item, depth + 1))
        }
        _ => true,
    }
}

/// Fails with [`JsonSchemaParseError::DepthLimitExceeded`] when the document `schema`
/// serializes to nests arrays and objects deeper than [`SCHEMA_NESTING_LIMIT`], pointing at the
/// first container past it in the order `Serialize` writes them; so a schema built in code
/// passes exactly when its document parses back. [`schema_fits`] decides it; only a schema too
/// deep is walked again, with an explicit stack, for the error's path.
pub(super) fn check_model_nesting(schema: SchemaRef<'_>) -> Result<(), JsonSchemaParseError> {
    let SchemaRef::Object(root) = schema else {
        return Ok(());
    };
    if schema_fits(root, 1) {
        return Ok(());
    }
    let mut path: Vec<Step<'_>> = Vec::new();
    let mut stack: Vec<(usize, Step<'_>, Node<'_>)> = vec![(1, Step::Root, Node::Schema(root))];
    let mut children: Vec<(Step<'_>, Node<'_>)> = Vec::new();
    while let Some((depth, step, node)) = stack.pop() {
        path.truncate(depth - 1);
        path.push(step);
        if depth > SCHEMA_NESTING_LIMIT {
            return Err(too_deep(path.iter().copied()));
        }
        node.children(&mut children);
        stack.extend(
            children
                .drain(..)
                .rev()
                .map(|(step, node)| (depth + 1, step, node)),
        );
    }
    Ok(())
}

/// Drops `value` without recursion: `Value`'s own `Drop` recurses once per level, so a document
/// rejected for its nesting could overflow the stack on its way out.
pub(super) fn drop_iteratively(value: Value) {
    let mut stack: Vec<Value> = vec![value];
    while let Some(mut value) = stack.pop() {
        match &mut value {
            Value::Array(items) => stack.append(items),
            Value::Object(map) => stack.extend(std::mem::take(map).into_iter().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// Whether `value` is an array or an object, which `Value`'s own `Drop`, `Clone`, `PartialEq`
/// and `Debug` recurse into.
pub(super) fn is_container(value: &Value) -> bool {
    matches!(value, Value::Array(_) | Value::Object(_))
}

/// Takes the arrays and objects out of `value` into `out`, leaving it shallow: dropping it then
/// recurses no further. [`drop_iteratively`] for a value inside a schema being dropped.
pub(super) fn detach_containers(value: &mut Value, out: &mut Vec<Value>) {
    match value {
        Value::Array(items) => out.extend(std::mem::take(items).into_iter().filter(is_container)),
        Value::Object(map) => out.extend(
            std::mem::take(map)
                .into_iter()
                .map(|(_, v)| v)
                .filter(is_container),
        ),
        _ => {}
    }
}

/// The empty container of `value`'s kind, or a copy of a scalar.
fn shallow_copy(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(Vec::with_capacity(items.len())),
        Value::Object(_) => Value::Object(Map::new()),
        scalar => scalar.clone(),
    }
}

/// Puts `child`, reached through `step`, into the container `parent` being copied.
fn put(parent: &mut Value, step: Step<'_>, child: Value) {
    match (parent, step) {
        (Value::Array(items), Step::Index(_)) => items.push(child),
        (Value::Object(map), Step::Key(key)) => {
            map.insert(key.to_string(), child);
        }
        _ => {}
    }
}

/// A copy of `value`, as `Value::clone` makes it but without recursion.
pub(super) fn clone_value(value: &Value) -> Value {
    let Some(children) = Children::of(value) else {
        return value.clone();
    };
    let mut stack: Vec<(Step<'_>, Children<'_>, Value)> =
        vec![(Step::Root, children, shallow_copy(value))];
    while let Some((_, open, copy)) = stack.last_mut() {
        if let Some((step, child)) = open.next() {
            match Children::of(child) {
                Some(children) => stack.push((step, children, shallow_copy(child))),
                None => put(copy, step, child.clone()),
            }
            continue;
        }
        let Some((step, _, done)) = stack.pop() else {
            break;
        };
        match stack.last_mut() {
            Some((_, _, parent)) => put(parent, step, done),
            None => return done,
        }
    }
    Value::Null
}

/// Whether `a` equals `b`, as `Value`'s `PartialEq` decides but without recursion.
pub(super) fn values_eq(a: &Value, b: &Value) -> bool {
    let mut stack: Vec<(&Value, &Value)> = vec![(a, b)];
    while let Some((a, b)) = stack.pop() {
        match (a, b) {
            (Value::Array(a), Value::Array(b)) => {
                if a.len() != b.len() {
                    return false;
                }
                stack.extend(a.iter().zip(b));
            }
            (Value::Object(a), Value::Object(b)) => {
                if a.len() != b.len() {
                    return false;
                }
                for (key, a) in a {
                    let Some(b) = b.get(key) else {
                        return false;
                    };
                    stack.push((a, b));
                }
            }
            // Different kinds, or two scalars: compared without recursion.
            (a, b) => {
                if a != b {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(all(test, feature = "from-rust"))]
mod tests {
    use super::{JsonSchema, Value, content_size};

    #[test]
    fn content_size_counts_the_slots_of_an_array() {
        let schema: JsonSchema = JsonSchema {
            examples: Some(vec![Value::from(1), Value::from(2)]),
            ..JsonSchema::default()
        };
        let expected: usize = 2 * size_of::<Value>();
        let actual: usize = content_size(&schema);
        assert_eq!(expected, actual);
    }
}
