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
//! A data keyword (`examples`, `enum`, `const`, `default`) is never entered as a whole, yet the
//! registry reads a ref's target as a schema whatever holds it: the value a ref names exactly
//! inside one (`#/examples/0`) is a schema, whose refs are refs too, and so is an object with an
//! id a ref passes through in any other data keyword ([`data_schema_depth`]). The rest of the
//! keyword stays data and is left as written.
//!
//! The standalone has two readers, the 2020-12 model and the document in the target's dialect,
//! and a `$ref` either one follows is rewritten ([`Reading`]). Refs and keywords inside nested
//! resources are skipped: their pointers name places in the nested resource, which moves as a
//! whole.

use super::REFERENCE_KEYWORDS;
use super::dialect::{holds_list, subschema_position, table_defines, written_as};
use super::ref_tails::is_kept;
use super::resource_uri;
use super::unknown_keywords::{RefPointers, data_schema_depth, is_opaque, value_in};
use crate::json_schema::registry::{has_id_in_effect, is_schema_content};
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

    /// The dialect that reads the identifiers in an entered value, `in_data` when a ref names it
    /// inside a data keyword: the document holds data as written, so the target reads those.
    fn identifiers(self, in_data: bool) -> Dialect {
        self.target_table.filter(|_| in_data).unwrap_or(self.model)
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
    /// The refs read, each with the root it sits in.
    references: Vec<(&'a str, usize)>,
    /// The unknown keywords read.
    keywords: Vec<Keyword<'a>>,
    /// The opaque keywords read ([`is_opaque`]): the index of each one's schema's location, and
    /// its name.
    opaque: Vec<(usize, &'a str)>,
    /// The data keywords read whose value may hold a schema a ref names (an object, or an array
    /// that holds one or another array).
    data: Vec<Keyword<'a>>,
    /// The values refs name in `data`: each keyword's index, and the tokens past it.
    targets: Vec<(usize, Vec<String>)>,
    /// The root being read.
    root: usize,
}

/// An unknown keyword [`Walk`] read.
struct Keyword<'a> {
    /// The index of its schema's location.
    at: usize,
    name: Cow<'a, str>,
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
        let root: usize = self.root;
        self.references
            .extend(schema.ref_.as_deref().map(|reference| (reference, root)));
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
        let lists: [(&'a str, Option<&'a Vec<Value>>); 2] = [
            ("examples", schema.examples.as_ref()),
            ("enum", schema.enum_values.as_ref()),
        ];
        for (name, list) in lists {
            let Some(list) = list else {
                continue;
            };
            match self.reading.held(name) {
                Held::Unknown => self.keywords.push(Keyword {
                    at,
                    name: Cow::Borrowed(name),
                    value: Cow::Owned(Value::Array(list.clone())),
                    root: self.root,
                }),
                Held::Data if list.iter().any(may_hold_schema) => self.data.push(Keyword {
                    at,
                    name: Cow::Borrowed(name),
                    value: Cow::Owned(Value::Array(list.clone())),
                    root: self.root,
                }),
                Held::Data | Held::Schemas(..) => {}
            }
        }
        let singles: [(&'a str, Option<&'a Value>); 2] = [
            ("const", schema.const_value.as_ref()),
            ("default", schema.default_value.as_ref()),
        ];
        for (name, value) in singles {
            if let Some(value) = value
                && is_kept(true, value)
                && matches!(self.reading.held(name), Held::Data)
            {
                self.data.push(Keyword {
                    at,
                    name: Cow::Borrowed(name),
                    value: Cow::Borrowed(value),
                    root: self.root,
                });
            }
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
            let root: usize = self.root;
            self.references
                .extend(value.as_str().map(|reference| (reference, root)));
            return;
        }
        let (position, list): (SubschemaPosition, bool) = match self.reading.held(key) {
            Held::Unknown => {
                self.keywords.push(Keyword {
                    at,
                    name: Cow::Borrowed(key),
                    value: Cow::Borrowed(value),
                    root: self.root,
                });
                return;
            }
            Held::Data => {
                if value.is_object()
                    || value
                        .as_array()
                        .is_some_and(|items| items.iter().any(may_hold_schema))
                {
                    self.data.push(Keyword {
                        at,
                        name: Cow::Borrowed(key),
                        value: Cow::Borrowed(value),
                        root: self.root,
                    });
                }
                return;
            }
            Held::Schemas(position, list) => (position, list),
        };
        if is_opaque(key, self.reading.model) {
            self.opaque.push((at, key));
        }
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

    /// Records the data keywords of the schemas in `value` (see [`data_keywords_in`]), entered
    /// at the location `place` of root `root`, in `walk.data` and `refs`.
    fn add_data_keywords_in(
        &mut self,
        value: &Value,
        schema: bool,
        place: usize,
        root: usize,
        refs: &mut RefPointers,
    ) {
        for (tokens, name, data) in data_keywords_in(value, schema, self.reading) {
            let mut holder: usize = place;
            for token in tokens {
                holder = self.child(holder, Cow::Owned(token));
            }
            refs.add_data_keyword(self.tokens(holder), name.clone());
            self.data.push(Keyword {
                at: holder,
                name: Cow::Owned(name),
                value: Cow::Owned(data),
                root,
            });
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

/// A value of a standalone whose refs are refs, though its schema is not walked to it: the value
/// of an unknown keyword a ref enters, or a value a ref names inside a data keyword.
pub(super) struct Entered {
    /// Its JSON Pointer tokens in the standalone.
    pub(super) location: Vec<String>,
    /// Whether it is a schema itself (a ref names it), else a container read by content.
    pub(super) schema: bool,
}

/// The values of `standalone` whose refs [`for_each_entered_schema`] finds, outside nested
/// resources, read by `reading`: the unknown keywords a ref enters, and the values refs name
/// inside data keywords. None of these unknown keywords is nested in another: the walk does not
/// look for keywords inside an unknown keyword's value, since [`for_each_entered_schema`] reads
/// all of it. The data keywords inside an entered keyword, or inside a value a ref names in a
/// data keyword, are read once it is entered, so a value a ref names in one is found too.
pub(super) fn entered_keywords(standalone: &JsonSchema, reading: Reading) -> Vec<Entered> {
    let (walk, refs, _): (Walk<'_>, RefPointers, _) = enter(&[(&[], standalone)], reading);
    let keywords = walk
        .keywords
        .iter()
        .enumerate()
        .filter(|(id, _)| refs.is_entered(*id))
        .map(|(_, keyword)| Entered {
            location: keyword.location(&walk),
            schema: false,
        });
    let targets = walk
        .targets
        .iter()
        .map(|(id, rest): &(usize, Vec<String>)| {
            let mut location: Vec<String> = walk.data[*id].location(&walk);
            location.extend(rest.iter().cloned());
            Entered {
                location,
                schema: true,
            }
        });
    keywords.chain(targets).collect()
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
    let (walk, _, found): (Walk<'_>, RefPointers, Vec<(Found, String)>) = enter(roots, reading);
    found
        .into_iter()
        .filter_map(|(found, reference)| {
            let keyword: &Keyword<'_> = match found {
                Found::Keyword(id) => &walk.keywords[id],
                Found::Data(id) => &walk.data[id],
            };
            (keyword.root != 0 || !keyword.location(&walk).starts_with(skipped))
                .then_some((keyword.root, reference))
        })
        .collect()
}

/// Where [`enter`] read a ref: in an entered unknown keyword, or in a value a ref names inside a
/// data keyword (each by its index in the walk).
#[derive(Clone, Copy)]
enum Found {
    Keyword(usize),
    Data(usize),
}

/// Walks `roots` (see [`refs_in_entered_keywords`]) and enters their unknown keywords and the
/// values refs name in their data keywords: the walk (with those values), the refs matched
/// against its keywords, and each ref read inside an entered keyword or a named value, with
/// where.
fn enter<'a>(
    roots: &[(&[String], &'a JsonSchema)],
    reading: Reading,
) -> (Walk<'a>, RefPointers, Vec<(Found, String)>) {
    let mut walk: Walk<'a> = Walk {
        reading,
        locations: Vec::new(),
        stack: Vec::new(),
        references: Vec::new(),
        keywords: Vec::new(),
        opaque: Vec::new(),
        data: Vec::new(),
        targets: Vec::new(),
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
                Node::Raw(Value::Object(object))
                    if !starts_resource(object, reading.identifiers(false)) =>
                {
                    for (key, value) in object {
                        walk.keyword(key, value, at);
                    }
                }
                Node::Raw(_) => {}
            }
        }
    }
    let mut found: Vec<(Found, String)> = Vec::new();
    if walk.keywords.is_empty() && walk.data.is_empty() {
        return (walk, RefPointers::new(0, None), found);
    }
    let (mut refs, resources): (RefPointers, Vec<usize>) = root_resources(roots, &walk);
    add_walked(&walk, &resources, &mut refs);
    // Reading an entered keyword or a named value adds its refs, which may enter or name more.
    loop {
        let (mut value, schema, at, place, root): (Value, bool, Found, usize, usize) =
            if let Some(id) = refs.next_entered() {
                let keyword: &Keyword<'a> = &walk.keywords[id];
                let (value, holder, name, root) = (
                    keyword.value.clone().into_owned(),
                    keyword.at,
                    keyword.name.clone(),
                    keyword.root,
                );
                let place: usize = walk.child(holder, name);
                (value, false, Found::Keyword(id), place, root)
            } else if let Some((id, rest)) =
                refs.next_data_target(|id: usize, tokens: &[String]| {
                    let keyword = &walk.data[id];
                    data_schema_depth(&keyword.name, &keyword.value, tokens, |object| {
                        has_id_in_effect(object, reading.identifiers(true))
                    })
                })
            {
                let Some(value) = value_in(&walk.data[id].value, &rest).filter(|v| v.is_object())
                else {
                    continue;
                };
                let value: Value = value.clone();
                let (holder, name, root) = (
                    walk.data[id].at,
                    walk.data[id].name.clone(),
                    walk.data[id].root,
                );
                let mut place: usize = walk.child(holder, name);
                for token in &rest {
                    place = walk.child(place, Cow::Owned(token.clone()));
                }
                walk.targets.push((id, rest));
                (value, true, Found::Data(id), place, root)
            } else {
                break;
            };
        // The data keywords of the schemas in there: a ref may name a value inside one too.
        walk.add_data_keywords_in(&value, schema, place, root, &mut refs);
        for_each_entered_schema(&mut value, schema, reading, &mut |schema: &mut Map<
            String,
            Value,
        >| {
            for keyword in REFERENCE_KEYWORDS {
                if let Some(Value::String(reference)) = schema.get(keyword) {
                    refs.add(reference, resources[root]);
                    found.push((at, reference.clone()));
                }
            }
        });
    }
    (walk, refs, found)
}

/// Adds to `refs` the refs `walk` read, each in the resource of its root (`resources`), and the
/// keywords they may enter or name a value inside.
fn add_walked(walk: &Walk<'_>, resources: &[usize], refs: &mut RefPointers) {
    for &(reference, root) in &walk.references {
        refs.add(reference, resources[root]);
    }
    for &(at, name) in &walk.opaque {
        refs.add_opaque(walk.tokens(at), name.to_string());
    }
    for keyword in &walk.keywords {
        refs.add_keyword(walk.tokens(keyword.at), keyword.name.to_string());
    }
    for keyword in &walk.data {
        refs.add_data_keyword(walk.tokens(keyword.at), keyword.name.to_string());
    }
}

/// The refs to match against the keywords of `walk`, none yet, and the resource each of `roots`
/// is in: its own when it starts one, else the document's, which the first root names.
fn root_resources(
    roots: &[(&[String], &JsonSchema)],
    walk: &Walk<'_>,
) -> (RefPointers, Vec<usize>) {
    let ids: Vec<Option<&str>> = roots
        .iter()
        .map(|(_, schema)| {
            schema
                .id
                .as_deref()
                .filter(|id: &&str| resource_uri::starts_resource(id))
        })
        .collect();
    let read = walk.references.iter().map(|&(reference, _)| reference);
    let values = walk.keywords.iter().chain(&walk.data).map(|k| &*k.value);
    // A root's resource lies in the document's, and nested resources are not read.
    let resources = ids
        .iter()
        .enumerate()
        .map(|(root, id)| ((root > 0).then_some(0), *id));
    let depth: usize =
        resource_uri::depth_of_chains(resources, read) + resource_uri::depth_within(values);
    let mut refs: RefPointers = RefPointers::new(depth, ids.first().copied().flatten());
    let resources: Vec<usize> = ids
        .iter()
        .zip(roots)
        .enumerate()
        .map(|(root, (id, (tokens, _)))| match id {
            Some(id) if root > 0 => refs.add_resource(0, id, tokens.to_vec()),
            _ => 0,
        })
        .collect();
    (refs, resources)
}

/// The data keywords ([`Reading::held`]) of the schemas in `value`, read as
/// [`for_each_entered_schema`] reads it, whose value may hold a schema a ref names (an object,
/// or an array that holds one or another array): each with the JSON Pointer tokens of its schema
/// within `value`, its name and its value.
fn data_keywords_in(
    value: &Value,
    schema: bool,
    reading: Reading,
) -> Vec<(Vec<String>, String, Value)> {
    let dialect: Dialect = reading.model;
    let identifiers: Dialect = reading.identifiers(schema);
    let mut found: Vec<(Vec<String>, String, Value)> = Vec::new();
    // Each value, its tokens, and whether it is a schema position (else to classify).
    let mut stack: Vec<(&Value, Vec<String>, bool)> = vec![(value, Vec::new(), schema)];
    let child = |tokens: &[String], token: String| -> Vec<String> {
        let mut tokens: Vec<String> = tokens.to_vec();
        tokens.push(token);
        tokens
    };
    while let Some((value, tokens, schema)) = stack.pop() {
        let map: &Map<String, Value> = match value {
            Value::Object(map) if schema || is_schema_content(map, dialect) => map,
            Value::Object(map) => {
                for (key, item) in map {
                    stack.push((item, child(&tokens, key.clone()), false));
                }
                continue;
            }
            Value::Array(items) if !schema => {
                for (index, item) in items.iter().enumerate() {
                    stack.push((item, child(&tokens, index.to_string()), false));
                }
                continue;
            }
            _ => continue,
        };
        if starts_resource(map, identifiers) {
            continue;
        }
        for (key, item) in map {
            let (position, list): (SubschemaPosition, bool) = match reading.held(key) {
                Held::Unknown => {
                    stack.push((item, child(&tokens, key.clone()), false));
                    continue;
                }
                Held::Data => {
                    let holds: bool = item.is_object()
                        || item
                            .as_array()
                            .is_some_and(|items| items.iter().any(may_hold_schema));
                    if holds {
                        found.push((tokens.clone(), key.clone(), item.clone()));
                    }
                    continue;
                }
                Held::Schemas(position, list) => (position, list),
            };
            let at: Vec<String> = child(&tokens, key.clone());
            let single: bool = matches!(
                position,
                SubschemaPosition::Single | SubschemaPosition::SingleOrArray
            );
            match item {
                Value::Object(_) if position != SubschemaPosition::Map => {
                    if single {
                        stack.push((item, at, true));
                    }
                }
                Value::Array(items) if list => {
                    for (index, entry) in items.iter().enumerate() {
                        stack.push((entry, child(&at, index.to_string()), true));
                    }
                }
                Value::Object(entries) => {
                    for (key, entry) in entries {
                        stack.push((entry, child(&at, key.clone()), true));
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// Whether `value`, an entry of a data keyword's list, may hold a schema a ref names: an object,
/// or an array, which may hold one.
fn may_hold_schema(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

/// Whether the raw schema `object`, whose identifiers `dialect` reads, starts a resource.
fn starts_resource(object: &Map<String, Value>, dialect: Dialect) -> bool {
    has_id_in_effect(object, dialect)
        && object
            .get(dialect.id_keyword())
            .and_then(Value::as_str)
            .is_some_and(resource_uri::starts_resource)
}

/// Calls `visit` on each schema in `value`, outside nested resources, read as the conversion
/// reads it (see [`super::unknown_keywords`]): `value` is a schema when `schema` holds (a value
/// a ref names), else the value of an entered unknown keyword, where an object with a keyword of
/// 2020-12 is a schema, any other object or array a container whose values are read the same
/// way; inside a schema, a keyword is read by `reading` ([`Reading::held`]): subschemas, data,
/// or an unknown keyword's container.
pub(super) fn for_each_entered_schema(
    value: &mut Value,
    schema: bool,
    reading: Reading,
    visit: &mut impl FnMut(&mut Map<String, Value>),
) {
    let dialect: Dialect = reading.model;
    let identifiers: Dialect = reading.identifiers(schema);
    // Each value, and whether it is a schema position (else to classify).
    let mut stack: Vec<(&mut Value, bool)> = vec![(value, schema)];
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
        if starts_resource(map, identifiers) {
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
            "examples" | "enum" => {
                let list: &mut Vec<Value> = match token {
                    "examples" => schema.examples.as_mut()?,
                    _ => schema.enum_values.as_mut()?,
                };
                break list.get_mut(tokens.next()?.parse::<usize>().ok()?)?;
            }
            "const" if schema.const_value.is_some() => break schema.const_value.as_mut()?,
            "default" if schema.default_value.is_some() => break schema.default_value.as_mut()?,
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
