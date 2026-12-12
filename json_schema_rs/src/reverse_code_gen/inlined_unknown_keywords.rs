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
//! The standalone has two readers, the 2020-12 model and the document in the target's dialect,
//! and a `$ref` either one follows is rewritten ([`Reading`]). Refs and keywords inside nested
//! resources are skipped: their pointers name places in the nested resource, which moves as a
//! whole.

use super::REFERENCE_KEYWORDS;
use super::dialect::{holds_list, subschema_position, table_defines, written_as};
use super::resource_uri;
use super::unknown_keywords::RefPointers;
use crate::json_schema::registry::is_schema_content;
use crate::json_schema::{Dialect, JsonSchema, Schema, SpecVersion, SubschemaPosition};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;

/// How the two readers of an inlined standalone read a keyword of one of its schemas: the
/// model in 2020-12, and the document in the target's dialect, the way the converter reads it
/// (the subschema positions of [`subschema_position`]: 2020-12's, and the target's under the
/// name the conversion writes a keyword as; `items` holds a list in the drafts before 2020-12).
/// A value either reader may read as schemas is walked: a keyword that holds subschemas holds
/// schemas, one that both define holds data (the target under the name the converter writes it
/// as: `const` is a data `enum` on draft 4), and any other (one that the model or the target
/// does not define, such as `examples` on draft 4) is unknown, its value a container read by
/// content.
#[derive(Clone, Copy)]
pub(super) struct Reading {
    model: Dialect,
    /// The target's keyword table, none for `OpenAPI` 3.0.
    target: Option<SpecVersion>,
    target_table: Option<Dialect>,
}

/// What a keyword holds, as [`Reading::held`] reads it.
enum Held {
    /// Subschemas at the position, and whether an array value is a list of them.
    Schemas(SubschemaPosition, bool),
    Data,
    Unknown,
}

impl Reading {
    /// The reading for the target whose keyword table is `target`'s (none: `OpenAPI` 3.0's).
    pub(super) fn new(target: Option<SpecVersion>) -> Self {
        Reading {
            model: Dialect::for_spec_version(SpecVersion::Draft202012),
            target,
            target_table: target.map(Dialect::for_spec_version),
        }
    }

    /// What `key` holds.
    fn held(self, key: &str) -> Held {
        if let Some(position) = subschema_position(key, self.model, self.target_table) {
            return Held::Schemas(position, holds_list(key, position));
        }
        if self.model.keyword(key).is_some()
            && table_defines(self.target, written_as(key, self.model, self.target))
        {
            Held::Data
        } else {
            Held::Unknown
        }
    }
}

/// A node [`entered_keywords`] still has to read.
enum Node<'a> {
    Typed(&'a JsonSchema),
    Raw(&'a Value),
}

/// The state of the walk of [`entered_keywords`].
struct Walk<'a> {
    reading: Reading,
    /// Each location as its parent's index (none for the root) and its last token.
    locations: Vec<(usize, Cow<'a, str>)>,
    /// The nodes still to read, each with the index of its location.
    stack: Vec<(Node<'a>, usize)>,
    /// The refs read.
    references: Vec<&'a str>,
    /// The unknown keywords read.
    keywords: Vec<Keyword<'a>>,
    /// The root being read.
    root: usize,
}

/// An unknown keyword [`Walk`] read.
struct Keyword<'a> {
    /// The index of its schema's location.
    at: usize,
    name: &'a str,
    /// Its value: a copy for a typed keyword the model holds as a list (`examples`).
    value: Cow<'a, Value>,
    /// The root it sits in.
    root: usize,
}

impl Keyword<'_> {
    /// Its location: its schema's JSON Pointer tokens, then its name.
    fn location(&self, walk: &Walk<'_>) -> Vec<String> {
        let mut location: Vec<String> = walk.tokens(self.at);
        location.push(self.name.to_string());
        location
    }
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
        // The model holds `examples` as data, and the target may lack it (draft 4), which makes
        // it an unknown keyword there. Every target reads the model's other typed data keywords
        // (`const`, `default`, `enum`) as data, under the name the conversion writes them as.
        if let Some(examples) = &schema.examples
            && matches!(self.reading.held("examples"), Held::Unknown)
        {
            self.keywords.push(Keyword {
                at,
                name: "examples",
                value: Cow::Owned(Value::Array(examples.clone())),
                root: self.root,
            });
        }
        for (key, value) in &schema.extensions {
            self.keyword(key, value, at);
        }
    }

    /// Reads the raw keyword `key: value` of the schema at `at`: a ref is noted, the subschemas
    /// of a keyword that holds them are queued, and an unknown keyword ([`Reading::held`]) is
    /// noted with its value.
    fn keyword(&mut self, key: &'a str, value: &'a Value, at: usize) {
        if REFERENCE_KEYWORDS.contains(&key) {
            self.references.extend(value.as_str());
            return;
        }
        let (position, list): (SubschemaPosition, bool) = match self.reading.held(key) {
            Held::Unknown => {
                self.keywords.push(Keyword {
                    at,
                    name: key,
                    value: Cow::Borrowed(value),
                    root: self.root,
                });
                return;
            }
            Held::Data => return,
            Held::Schemas(position, list) => (position, list),
        };
        let container: usize = self.child(at, Cow::Borrowed(key));
        match (position, value) {
            (_, Value::Array(items)) if list => {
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
/// `standalone` that a ref enters, outside nested resources, read by `reading`. None are nested
/// in another: the walk does not look for keywords inside an unknown keyword's value, since
/// [`for_each_entered_schema`] reads all of it.
pub(super) fn entered_keywords(standalone: &JsonSchema, reading: Reading) -> Vec<Vec<String>> {
    let (walk, refs, _): (Walk<'_>, RefPointers, _) = enter(&[(&[], standalone)], reading);
    walk.keywords
        .iter()
        .enumerate()
        .filter(|(id, _)| refs.is_entered(*id))
        .map(|(_, keyword)| keyword.location(&walk))
        .collect()
}

/// The refs inside the unknown keywords that a ref enters in a document made of `roots`, each
/// a schema at its JSON Pointer tokens, outside nested resources (a root that starts a resource
/// is one too), read by `reading`. Each comes with the index of the root it sits in. A keyword
/// of the first root at or below the tokens `skipped` counts for entering others, but its refs
/// are not returned.
pub(super) fn refs_in_entered_keywords(
    roots: &[(&[String], &JsonSchema)],
    reading: Reading,
    skipped: &[String],
) -> Vec<(usize, String)> {
    let (walk, _, found): (Walk<'_>, RefPointers, Vec<(usize, String)>) = enter(roots, reading);
    found
        .into_iter()
        .filter(|(id, _)| {
            let keyword: &Keyword<'_> = &walk.keywords[*id];
            keyword.root != 0 || !keyword.location(&walk).starts_with(skipped)
        })
        .map(|(id, reference)| (walk.keywords[id].root, reference))
        .collect()
}

/// Walks `roots` (see [`refs_in_entered_keywords`]) and enters their unknown keywords: the walk,
/// the refs matched against its keywords, and each ref read inside an entered keyword with the
/// keyword's index.
fn enter<'a>(
    roots: &[(&[String], &'a JsonSchema)],
    reading: Reading,
) -> (Walk<'a>, RefPointers, Vec<(usize, String)>) {
    let mut walk: Walk<'a> = Walk {
        reading,
        locations: Vec::new(),
        stack: Vec::new(),
        references: Vec::new(),
        keywords: Vec::new(),
        root: 0,
    };
    for (root, &(tokens, schema)) in roots.iter().enumerate() {
        walk.root = root;
        let mut at: usize = ROOT;
        for token in tokens {
            at = walk.child(at, Cow::Owned(token.clone()));
        }
        walk.stack.push((Node::Typed(schema), at));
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
    }
    let mut refs: RefPointers = RefPointers::new();
    let mut found: Vec<(usize, String)> = Vec::new();
    if walk.keywords.is_empty() {
        return (walk, refs, found);
    }
    for reference in &walk.references {
        refs.add(reference);
    }
    for keyword in &walk.keywords {
        refs.add_keyword(walk.tokens(keyword.at), keyword.name.to_string());
    }
    while let Some(id) = refs.next_entered() {
        let mut value: Value = walk.keywords[id].value.clone().into_owned();
        for_each_entered_schema(&mut value, reading, &mut |schema: &mut Map<
            String,
            Value,
        >| {
            for keyword in REFERENCE_KEYWORDS {
                if let Some(Value::String(reference)) = schema.get(keyword) {
                    refs.add(reference);
                    found.push((id, reference.clone()));
                }
            }
        });
    }
    (walk, refs, found)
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
/// values are read the same way; inside a schema, a keyword is read by `reading`
/// ([`Reading::held`]): subschemas, data, or an unknown keyword's container.
pub(super) fn for_each_entered_schema(
    value: &mut Value,
    reading: Reading,
    visit: &mut impl FnMut(&mut Map<String, Value>),
) {
    let dialect: Dialect = reading.model;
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
            let (position, list): (SubschemaPosition, bool) = match reading.held(key) {
                Held::Unknown => {
                    stack.push((child, false));
                    continue;
                }
                Held::Data => continue,
                Held::Schemas(position, list) => (position, list),
            };
            let single: bool = matches!(
                position,
                SubschemaPosition::Single | SubschemaPosition::SingleOrArray
            );
            if child.is_object() && position != SubschemaPosition::Map {
                if single {
                    stack.push((child, true));
                }
                continue;
            }
            match child {
                Value::Array(items) if list => {
                    stack.extend(items.iter_mut().map(|item: &mut Value| (item, true)));
                }
                Value::Object(entries) => {
                    stack.extend(entries.values_mut().map(|entry: &mut Value| (entry, true)));
                }
                _ => {}
            }
        }
    }
}

/// Where [`value_at`] found a value: a raw value, or the model's typed `examples`.
pub(super) enum Slot<'a> {
    Value(&'a mut Value),
    Examples(&'a mut Vec<Value>),
}

impl Slot<'_> {
    /// Calls `visit` on the value, the typed `examples` as one array.
    pub(super) fn visit(self, visit: impl FnOnce(&mut Value)) {
        match self {
            Slot::Value(value) => visit(value),
            Slot::Examples(items) => {
                let mut value: Value = Value::Array(std::mem::take(items));
                visit(&mut value);
                if let Value::Array(visited) = value {
                    *items = visited;
                }
            }
        }
    }
}

/// The value (a raw one, or the typed `examples`) at `location` (JSON Pointer tokens, as
/// [`entered_keywords`] gives them) in `piece`, a part of the flattened standalone located at
/// `piece_location`. None when `location` is not under `piece_location`, or its place is not in
/// `piece` (a hoisted definition, moved to a piece of its own).
pub(super) fn value_at<'a>(
    piece: &'a mut JsonSchema,
    piece_location: &[String],
    location: &[String],
) -> Option<Slot<'a>> {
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
            "examples" if tokens.len() == 0 => {
                return schema.examples.as_mut().map(Slot::Examples);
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
    Some(Slot::Value(value))
}
