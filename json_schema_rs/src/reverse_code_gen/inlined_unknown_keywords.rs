//! The schemas inside the unknown keywords of a standalone schema that
//! [`super::SchemaGenerator::inline_subschema`] inlines, whose refs it must rewrite.
//!
//! A registry reads the value of a keyword its dialect does not define (`x-defs`) only when a
//! ref's JSON Pointer passes through it (see [`super::unknown_keywords`]): such a keyword is
//! entered, and every object with a keyword of the dialect inside it is a schema. Its refs are
//! refs, so a same-document one into the standalone has to move with the standalone, exactly
//! like the refs of its typed subschemas. A `$ref` in a keyword no ref enters is data, and is
//! left as written.
//!
//! The standalone is read in the 2020-12 model, as the rest of the inline step reads it. Refs
//! and keywords inside nested resources are skipped: their pointers name places in the nested
//! resource, which moves as a whole.

use super::REFERENCE_KEYWORDS;
use super::resource_uri;
use super::unknown_keywords::RefPointers;
use crate::json_schema::registry::is_schema_content;
use crate::json_schema::{Dialect, JsonSchema, Schema, SpecVersion, SubschemaPosition};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;

/// A node [`entered_keywords`] still has to read.
enum Node<'a> {
    Typed(&'a JsonSchema),
    Raw(&'a Value),
}

/// The state of the walk of [`entered_keywords`].
struct Walk<'a> {
    dialect: Dialect,
    /// Each location as its parent's index (none for the root) and its last token.
    locations: Vec<(usize, Cow<'a, str>)>,
    /// The nodes still to read, each with the index of its location.
    stack: Vec<(Node<'a>, usize)>,
    /// The refs read.
    references: Vec<&'a str>,
    /// The unknown keywords read: the index of their schema's location, name and value.
    keywords: Vec<(usize, &'a str, &'a Value)>,
}

/// The index of the root's location, which has no tokens.
const ROOT: usize = usize::MAX;

impl<'a> Walk<'a> {
    /// Adds the location `token` under `parent`, returning its index.
    fn child(&mut self, parent: usize, token: Cow<'a, str>) -> usize {
        self.locations.push((parent, token));
        self.locations.len() - 1
    }

    /// Queues the schema `entry` at `token` under `parent`, when it is an object.
    fn push_typed(&mut self, parent: usize, token: Cow<'a, str>, entry: &'a Schema) {
        if let Some(object) = entry.as_object() {
            let place: usize = self.child(parent, token);
            self.stack.push((Node::Typed(object), place));
        }
    }

    /// Reads the typed schema `schema` at `at`.
    fn typed(&mut self, schema: &'a JsonSchema, at: usize) {
        if at != ROOT && resource_uri::is_resource(schema) {
            return;
        }
        self.references.extend(schema.ref_.as_deref());
        let maps: [(&'a str, Option<&'a BTreeMap<String, Schema>>); 3] = [
            ("$defs", schema.defs.as_ref()),
            ("definitions", schema.definitions.as_ref()),
            ("properties", Some(&schema.properties)),
        ];
        for (name, map) in maps {
            let Some(map) = map.filter(|map: &&BTreeMap<String, Schema>| !map.is_empty()) else {
                continue;
            };
            let container: usize = self.child(at, Cow::Borrowed(name));
            for (key, entry) in map {
                self.push_typed(container, Cow::Borrowed(key), entry);
            }
        }
        let singles: [(&'a str, Option<&'a Schema>); 2] = [
            (
                "additionalProperties",
                schema.additional_properties.as_ref(),
            ),
            ("items", schema.items.as_ref()),
        ];
        for (name, entry) in singles {
            if let Some(entry) = entry {
                self.push_typed(at, Cow::Borrowed(name), entry);
            }
        }
        let lists: [(&'a str, Option<&'a Vec<Schema>>); 3] = [
            ("allOf", schema.all_of.as_ref()),
            ("anyOf", schema.any_of.as_ref()),
            ("oneOf", schema.one_of.as_ref()),
        ];
        for (name, list) in lists {
            let Some(list) = list else {
                continue;
            };
            let container: usize = self.child(at, Cow::Borrowed(name));
            for (index, entry) in list.iter().enumerate() {
                self.push_typed(container, Cow::Owned(index.to_string()), entry);
            }
        }
        for (key, value) in &schema.extensions {
            self.keyword(key, value, at);
        }
    }

    /// Reads the raw keyword `key: value` of the schema at `at`: a ref is noted, the subschemas
    /// of a keyword of 2020-12 are queued, and an unknown keyword is noted with its value.
    fn keyword(&mut self, key: &'a str, value: &'a Value, at: usize) {
        if REFERENCE_KEYWORDS.contains(&key) {
            self.references.extend(value.as_str());
            return;
        }
        let Some(keyword) = self.dialect.keyword(key) else {
            self.keywords.push((at, key, value));
            return;
        };
        let Some(position) = keyword.subschemas else {
            return;
        };
        let container: usize = self.child(at, Cow::Borrowed(key));
        match (position, value) {
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    let place: usize = self.child(container, Cow::Owned(index.to_string()));
                    self.stack.push((Node::Raw(item), place));
                }
            }
            (SubschemaPosition::Map, Value::Object(map)) => {
                for (entry, item) in map {
                    let place: usize = self.child(container, Cow::Borrowed(entry));
                    self.stack.push((Node::Raw(item), place));
                }
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => {
                self.stack.push((Node::Raw(value), container));
            }
            _ => {}
        }
    }

    /// The JSON Pointer tokens of the location at `at`.
    fn tokens(&self, mut at: usize) -> Vec<String> {
        let mut tokens: Vec<String> = Vec::new();
        while at != ROOT {
            let (parent, token) = &self.locations[at];
            tokens.push(token.to_string());
            at = *parent;
        }
        tokens.reverse();
        tokens
    }
}

/// The locations (JSON Pointer tokens, the keyword's name last) of the unknown keywords of
/// `standalone` that a ref enters, outside nested resources. None are nested in another: the
/// walk does not look for keywords inside an unknown keyword's value, since
/// [`for_each_entered_schema`] reads all of it.
pub(super) fn entered_keywords(standalone: &JsonSchema) -> Vec<Vec<String>> {
    let mut walk: Walk<'_> = Walk {
        dialect: Dialect::for_spec_version(SpecVersion::Draft202012),
        locations: Vec::new(),
        stack: vec![(Node::Typed(standalone), ROOT)],
        references: Vec::new(),
        keywords: Vec::new(),
    };
    while let Some((node, at)) = walk.stack.pop() {
        match node {
            Node::Typed(schema) => walk.typed(schema, at),
            Node::Raw(Value::Object(object)) if !starts_resource(object) => {
                for (key, value) in object {
                    walk.keyword(key, value, at);
                }
            }
            Node::Raw(_) => {}
        }
    }
    if walk.keywords.is_empty() {
        return Vec::new();
    }
    let mut refs: RefPointers = RefPointers::new();
    for reference in &walk.references {
        refs.add(reference);
    }
    for (at, name, _) in &walk.keywords {
        refs.add_keyword(walk.tokens(*at), (*name).to_string());
    }
    while let Some(id) = refs.next_entered() {
        let mut value: Value = walk.keywords[id].2.clone();
        for_each_entered_schema(&mut value, &mut |schema: &mut Map<String, Value>| {
            for keyword in REFERENCE_KEYWORDS {
                if let Some(Value::String(reference)) = schema.get(keyword) {
                    refs.add(reference);
                }
            }
        });
    }
    walk.keywords
        .iter()
        .enumerate()
        .filter(|(id, _)| refs.is_entered(*id))
        .map(|(_, (at, name, _))| {
            let mut location: Vec<String> = walk.tokens(*at);
            location.push((*name).to_string());
            location
        })
        .collect()
}

/// Whether the raw schema `object` starts a resource.
fn starts_resource(object: &Map<String, Value>) -> bool {
    object
        .get("$id")
        .and_then(Value::as_str)
        .is_some_and(resource_uri::starts_resource)
}

/// Calls `visit` on each schema in `value`, the value of an entered unknown keyword, outside
/// nested resources, read as the conversion reads it (see [`super::unknown_keywords`]): an
/// object with a keyword of 2020-12 is a schema, any other object or array a container whose
/// values are read the same way; inside a schema, the subschema keywords hold schemas, other
/// keywords of 2020-12 hold none, and unknown keywords are containers.
pub(super) fn for_each_entered_schema(
    value: &mut Value,
    visit: &mut impl FnMut(&mut Map<String, Value>),
) {
    let dialect: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    // Each value, and whether it is a schema position (else to classify).
    let mut stack: Vec<(&mut Value, bool)> = vec![(value, false)];
    while let Some((value, schema)) = stack.pop() {
        let is_schema: bool = match &*value {
            Value::Object(map) => schema || is_schema_content(map, dialect),
            _ => false,
        };
        if !is_schema {
            match value {
                Value::Object(map) => {
                    stack.extend(map.values_mut().map(|child: &mut Value| (child, false)));
                }
                Value::Array(items) if !schema => {
                    stack.extend(items.iter_mut().map(|child: &mut Value| (child, false)));
                }
                _ => {}
            }
            continue;
        }
        let Value::Object(map) = value else {
            continue;
        };
        if starts_resource(map) {
            continue;
        }
        visit(map);
        for (key, child) in map.iter_mut() {
            let Some(keyword) = dialect.keyword(key) else {
                stack.push((child, false));
                continue;
            };
            match (keyword.subschemas, child) {
                (
                    Some(SubschemaPosition::Array | SubschemaPosition::SingleOrArray),
                    Value::Array(items),
                ) => {
                    stack.extend(items.iter_mut().map(|item: &mut Value| (item, true)));
                }
                (Some(SubschemaPosition::Map), Value::Object(entries)) => {
                    stack.extend(entries.values_mut().map(|entry: &mut Value| (entry, true)));
                }
                (
                    Some(SubschemaPosition::Single | SubschemaPosition::SingleOrArray),
                    child @ Value::Object(_),
                ) => {
                    stack.push((child, true));
                }
                _ => {}
            }
        }
    }
}

/// The value at `location` (JSON Pointer tokens, as [`entered_keywords`] gives them) in `piece`,
/// a part of the flattened standalone located at `piece_location`. None when `location` is
/// not under `piece_location`, or its place is no longer in `piece` (a hoisted definition,
/// moved to a piece of its own).
pub(super) fn value_at<'a>(
    piece: &'a mut JsonSchema,
    piece_location: &[String],
    location: &[String],
) -> Option<&'a mut Value> {
    let mut tokens = location.strip_prefix(piece_location)?.iter();
    let mut schema: &mut JsonSchema = piece;
    let mut value: &mut Value = loop {
        let token: &str = tokens.next()?;
        let entry: &mut Schema = match token {
            "properties" => schema.properties.get_mut(tokens.next()?.as_str())?,
            "$defs" => schema.defs.as_mut()?.get_mut(tokens.next()?.as_str())?,
            "definitions" => schema
                .definitions
                .as_mut()?
                .get_mut(tokens.next()?.as_str())?,
            "additionalProperties" => schema.additional_properties.as_mut()?,
            "items" => schema.items.as_mut()?,
            "allOf" | "anyOf" | "oneOf" => {
                let list: &mut Vec<Schema> = match token {
                    "allOf" => schema.all_of.as_mut()?,
                    "anyOf" => schema.any_of.as_mut()?,
                    _ => schema.one_of.as_mut()?,
                };
                list.get_mut(tokens.next()?.parse::<usize>().ok()?)?
            }
            _ => break schema.extensions.get_mut(token)?,
        };
        schema = entry.as_object_mut()?;
    };
    for token in tokens {
        value = match value {
            Value::Object(map) => map.get_mut(token.as_str())?,
            Value::Array(items) => items.get_mut(token.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}
