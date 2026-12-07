//! The nesting guard that keeps schema parsing from overflowing the stack (DESIGN.md, *Nesting
//! limit*).

use super::error::JsonSchemaParseError;
use crate::json_pointer::JsonPointer;
use serde::de;
use serde_json::Value;
use std::cell::Cell;

/// The deepest nesting of arrays and objects a schema document may have, counting the root
/// object as 1. It is the deepest nesting `serde_json` reads from text by default (its recursion
/// limit of 128 stops at the 128th container), so every document `serde_json` can read from text
/// parses from a [`Value`] too.
pub const SCHEMA_NESTING_LIMIT: usize = 127;

thread_local! {
    /// Schema objects being deserialized on this thread, outermost to innermost.
    static SCHEMA_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// One schema object being deserialized; leaving it (by return or unwind) closes the level.
pub(super) struct SchemaLevel(());

impl SchemaLevel {
    /// Opens a level, or fails with a `D::Error` when [`SCHEMA_NESTING_LIMIT`] schema objects are
    /// already open on this thread. `Deserialize` recurses once per schema object, and a
    /// deserializer other than `serde_json`'s text reader (a [`Value`], another format) may set
    /// no limit of its own.
    pub(super) fn enter<E: de::Error>() -> Result<Self, E> {
        SCHEMA_DEPTH.with(|depth| {
            let open: usize = depth.get();
            if open >= SCHEMA_NESTING_LIMIT {
                return Err(E::custom(format_args!(
                    "schema objects nested deeper than {SCHEMA_NESTING_LIMIT} levels"
                )));
            }
            depth.set(open + 1);
            Ok(SchemaLevel(()))
        })
    }
}

impl Drop for SchemaLevel {
    fn drop(&mut self) {
        SCHEMA_DEPTH.with(|depth| depth.set(depth.get() - 1));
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
/// order. Every later step (the model's `Deserialize`, which recurses, and `serde_json`'s own
/// recursive `Value` code for `const`, `enum`, `default` and unknown keywords) then stays within
/// the limit. Iterative.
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
