//! The nesting guard that keeps schema parsing from overflowing the stack (DESIGN.md, *Nesting
//! limit*).

use super::error::JsonSchemaParseError;
use crate::json_pointer::JsonPointer;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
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

/// Reads a keyword whose `null` means absent, as serde reads an `Option` field.
pub(super) struct Optional<S>(pub(super) S);

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for Optional<S> {
    type Value = Option<S::Value>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_option(self)
    }
}

impl<'de, S: DeserializeSeed<'de>> Visitor<'de> for Optional<S> {
    type Value = Option<S::Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("option")
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(deserializer).map(Some)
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

/// Reads an object, each value with `S`, as one nesting level. A repeated key keeps its last
/// value, as serde's `BTreeMap` does.
#[derive(Clone, Copy)]
pub(super) struct Entries<S>(pub(super) S);

impl<'de, S: DeserializeSeed<'de> + Copy> DeserializeSeed<'de> for Entries<S> {
    type Value = BTreeMap<String, S::Value>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, S: DeserializeSeed<'de> + Copy> Visitor<'de> for Entries<S> {
    type Value = BTreeMap<String, S::Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let _level: Level = Level::enter()?;
        let mut entries: BTreeMap<String, S::Value> = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            let value: S::Value = map.next_value_seed(self.0)?;
            entries.insert(key, value);
        }
        Ok(entries)
    }
}

/// Reads a JSON value in a data position (`const`, `enum`, `default`, `examples`, an unknown
/// keyword, an array `items`) exactly as `Value`'s own `Deserialize` does, but with one nesting
/// level per array and object, so a deep value fails with an error instead of overflowing the
/// stack.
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
        let first: Option<String> = map.next_key()?;
        #[cfg(feature = "arbitrary-precision")]
        if first.as_deref() == Some(crate::integer::NUMBER_TOKEN) {
            let text: String = map.next_value()?;
            return text
                .parse::<Number>()
                .map(Value::Number)
                .map_err(de::Error::custom);
        }
        let _level: Level = Level::enter()?;
        let mut object: Map<String, Value> = Map::new();
        if let Some(key) = first {
            object.insert(key, map.next_value_seed(self)?);
            while let Some(key) = map.next_key::<String>()? {
                let value: Value = map.next_value_seed(self)?;
                object.insert(key, value);
            }
        }
        Ok(Value::Object(object))
    }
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
            let segments: Vec<String> = stack
                .iter()
                .map(|(step, _)| *step)
                .chain([step])
                .filter_map(|step| match step {
                    Step::Root => None,
                    Step::Index(i) => Some(i.to_string()),
                    Step::Key(key) => Some(key.to_string()),
                })
                .collect();
            let path: JsonPointer = JsonPointer::from_segments(segments.iter().map(String::as_str));
            return Err(JsonSchemaParseError::DepthLimitExceeded {
                limit: SCHEMA_NESTING_LIMIT,
                path,
            });
        }
        stack.push((step, children));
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
