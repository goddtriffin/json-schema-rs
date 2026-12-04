//! Recursion through hand-written types that implement only
//! [`ToJsonSchema::json_schema`](super::ToJsonSchema::json_schema).
//!
//! `json_schema` takes no generator, so a derived type it asks for starts a new
//! [`SchemaGenerator`], which knows none of the types already being built. This module remembers,
//! per thread, the types whose `json_schema` is running. One met again is a [`marker`] `$ref`
//! instead of another call, and the outermost call turns every type a marker names into a
//! definition. A type that meets no marker is written as if this module did not exist.

use super::{
    GeneratedSchema, RESOURCE_REF_PREFIX, ReverseCodeGenError, ReverseCodeGenResult,
    SchemaGenerator, Scope, ToJsonSchema, for_each_ref, provisional_ref, ref_schema,
};
use crate::json_schema::JsonSchema;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// The standalone schemas being built on one thread. Types are told apart by
/// [`std::any::type_name`], the default [`ToJsonSchema::schema_id`].
#[derive(Debug, Default)]
struct Running {
    /// The types whose `json_schema` is running, outermost first.
    types: Vec<&'static str>,
    /// The schemas built since the outermost call began that hold a marker, by type.
    finished: BTreeMap<&'static str, JsonSchema>,
    /// How many markers were written since the outermost call began.
    markers: usize,
}

thread_local! {
    static RUNNING: RefCell<Running> = RefCell::default();
}

/// One running `json_schema` call. Dropping it (also when the call panics) ends the call, and
/// with the outermost one everything it recorded.
struct Call {
    depth: usize,
    markers: usize,
}

impl Call {
    /// `None` if a schema of the type `name` is being built or is finished.
    fn begin(name: &'static str) -> Option<Call> {
        RUNNING.with_borrow_mut(|running: &mut Running| {
            if running.types.contains(&name) || running.finished.contains_key(name) {
                return None;
            }
            running.types.push(name);
            Some(Call {
                depth: running.types.len() - 1,
                markers: running.markers,
            })
        })
    }

    /// Whether a marker was written since the call began.
    fn met_marker(&self) -> bool {
        RUNNING.with_borrow(|running: &Running| running.markers != self.markers)
    }

    /// Ends the call of the type `name`, which returned `schema` and met a marker. Returns the
    /// other schemas to define when this is the outermost call and `schema` holds a marker.
    fn end(self, name: &'static str, schema: &mut JsonSchema) -> Option<Recursive> {
        RUNNING.with_borrow_mut(|running: &mut Running| {
            if self.depth > 0 {
                running.finished.insert(name, schema.clone());
                return None;
            }
            // A marker may also be in a schema that was asked for and not used.
            holds_marker(schema).then(|| std::mem::take(&mut running.finished))
        })
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        RUNNING.with_borrow_mut(|running: &mut Running| {
            running.types.truncate(self.depth);
            if self.depth == 0 {
                // `types` keeps its allocation: most calls are outermost ones that meet no marker.
                running.finished.clear();
                running.markers = 0;
            }
        });
    }
}

/// The other schemas the outermost call has to define, by type.
type Recursive = BTreeMap<&'static str, JsonSchema>;

/// The provisional `$ref` to the type `name`, which the outermost call replaces.
fn marker(name: &str) -> String {
    format!("{RESOURCE_REF_PREFIX}{name}")
}

/// The type the [`marker`] `reference` names; `None` for any other ref.
fn marked_type(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(RESOURCE_REF_PREFIX)
        .filter(|name: &&str| {
            *name != "self" && !name.starts_with(|first: char| first.is_ascii_digit())
        })
}

/// Whether a ref in `schema` is a [`marker`].
fn holds_marker(schema: &mut JsonSchema) -> bool {
    let mut holds: bool = false;
    for_each_ref(schema, false, &mut |reference: &mut String| {
        holds |= marked_type(reference).is_some();
    });
    holds
}

/// A marker for the type `name`, recorded so that the calls it is in know they hold one.
fn marked(name: &str) -> JsonSchema {
    RUNNING.with_borrow_mut(|running: &mut Running| running.markers += 1);
    ref_schema(marker(name))
}

fn is_running(name: &str) -> bool {
    RUNNING.with_borrow(|running: &Running| running.types.contains(&name))
}

fn is_finished(name: &str) -> bool {
    RUNNING.with_borrow(|running: &Running| running.finished.contains_key(name))
}

fn finished(name: &str) -> Option<JsonSchema> {
    RUNNING.with_borrow(|running: &Running| running.finished.get(name).cloned())
}

/// The default [`ToJsonSchema::json_schema_with`].
pub(super) fn subschema<T: ToJsonSchema + ?Sized>(generator: &mut SchemaGenerator) -> JsonSchema {
    let name: &'static str = std::any::type_name::<T>();
    if let Some(&index) = generator.current_scope().standalone_definitions.get(name) {
        return ref_schema(provisional_ref(index));
    }
    let Some(call) = Call::begin(name) else {
        return marked(name);
    };
    match T::json_schema() {
        Ok(schema) if !call.met_marker() => {
            drop(call);
            generator.inline_subschema(schema)
        }
        Ok(mut schema) => match call.end(name, &mut schema) {
            Some(others) => define(generator, name, schema, others),
            // An enclosing call defines it once, however often it is met.
            None if is_finished(name) => marked(name),
            None => generator.inline_subschema(schema),
        },
        Err(errors) => {
            generator.report_errors(errors);
            JsonSchema::default()
        }
    }
}

/// The `json_schema` of a type serde reads as `T`.
pub(super) fn root<T: ToJsonSchema + ?Sized>() -> ReverseCodeGenResult {
    let name: &'static str = std::any::type_name::<T>();
    if is_running(name) {
        return Ok(marked(name));
    }
    if let Some(schema) = finished(name) {
        RUNNING.with_borrow_mut(|running: &mut Running| running.markers += 1);
        return Ok(schema);
    }
    let Some(call) = Call::begin(name) else {
        return Ok(marked(name));
    };
    let mut schema: JsonSchema = T::json_schema()?;
    if !call.met_marker() {
        return Ok(schema);
    }
    let Some(others) = call.end(name, &mut schema) else {
        return Ok(schema);
    };
    let mut generator: SchemaGenerator = SchemaGenerator::default();
    let body: JsonSchema = define(&mut generator, name, schema, others);
    generator
        .into_root_schema(body)
        .map(GeneratedSchema::into_schema)
}

/// `schema` where its object is merged into its parent's (`#[serde(flatten)]`): a marker is
/// replaced by the schema it stands for, which must be complete.
pub(super) fn flattened(generator: &mut SchemaGenerator, mut schema: JsonSchema) -> JsonSchema {
    let mut followed: Vec<String> = Vec::new();
    while let Some(name) = schema.ref_.as_deref().and_then(marked_type) {
        let name: String = name.to_string();
        let body: Option<JsonSchema> = finished(&name).filter(|_| !followed.contains(&name));
        let Some(body) = body else {
            generator.report_errors([ReverseCodeGenError::RecursiveJsonSchema { type_name: name }]);
            return JsonSchema::default();
        };
        followed.push(name);
        schema = generator.inline_subschema(body);
    }
    schema
}

/// The error for `reference` if it is a marker, at a position that needs the schema it names.
pub(super) fn unreadable_marker(reference: &str) -> Option<ReverseCodeGenError> {
    marked_type(reference).map(|name: &str| ReverseCodeGenError::RecursiveJsonSchema {
        type_name: name.to_string(),
    })
}

/// Adds `schema`, the one of the type `name`, and each of `others` its markers lead to as
/// definitions, and returns the `$ref` to `name`'s.
fn define(
    generator: &mut SchemaGenerator,
    name: &'static str,
    schema: JsonSchema,
    mut others: Recursive,
) -> JsonSchema {
    let root: usize = definition(generator, name);
    let mut waiting: Vec<(usize, JsonSchema)> = vec![(root, schema)];
    while let Some((index, mut schema)) = waiting.pop() {
        for_each_ref(&mut schema, true, &mut |reference: &mut String| {
            let Some(marked) = marked_type(reference) else {
                return;
            };
            if let Some((marked, body)) = others.remove_entry(marked) {
                waiting.push((definition(generator, marked), body));
            }
            let definitions: &BTreeMap<&'static str, usize> =
                &generator.current_scope().standalone_definitions;
            if let Some(&index) = definitions.get(marked) {
                *reference = provisional_ref(index);
            }
        });
        // What is left is in a schema resource, which a ref to a definition cannot leave, or
        // names a type whose errors a hand-written impl dropped.
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        for_each_ref(&mut schema, false, &mut |reference: &mut String| {
            errors.extend(
                unreadable_marker(reference)
                    .filter(|error: &ReverseCodeGenError| !errors.contains(error)),
            );
        });
        generator.report_errors(errors);
        let body: JsonSchema = generator.inline_subschema(schema);
        generator.set_definition_body(index, body);
    }
    ref_schema(provisional_ref(root))
}

/// The index of a new definition for the type `name`, its preferred `$defs` key the bare type
/// name (`Wrapper` for `a::Wrapper<b::Node>`).
fn definition(generator: &mut SchemaGenerator, name: &'static str) -> usize {
    let path: &str = name.split('<').next().unwrap_or(name);
    let bare: &str = path.rsplit("::").next().unwrap_or(path);
    let scope: &mut Scope = generator.current_scope();
    let index: usize = scope.push_definition(name, bare);
    scope.standalone_definitions.insert(name, index);
    index
}
