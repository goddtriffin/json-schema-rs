//! Reads the parts of a hand-written schema that are in drafts 0 to 2 as draft 3, before anything
//! else reads them, so the rest of the generator needs to know draft 3's forms only.
//!
//! | Drafts 0 to 2 | Draft 3 |
//! |---|---|
//! | a property, `"optional": true` or not, itself or inherited | its `required` |
//! | a member's `requires`, its own or one of a schema it stands for | `dependencies` of the object |
//! | `minimumCanEqual: false`, `maximumCanEqual: false` | `exclusiveMinimum: true`, `exclusiveMaximum: true` |
//! | `maxDecimal: n` | `divisibleBy: 10^-n` |
//! | `additionalProperties` beside an `items` array | also `additionalItems` |
//! | `#definitions.a`, `#definitions/a` | `#/definitions/a` |
//!
//! A schema that has no place in draft 3 (a `requires`, or a `$ref`'s target under a keyword that
//! only later drafts define) moves into the `definitions` of its resource, and the `$ref`s into it
//! follow. What cannot be written in draft 3 is reported, never left out.

use super::escape_pointer_token;
use crate::json_pointer::{JsonPointer, push_uri_fragment};
use crate::json_schema::draft3::{self, Others, is_required_property};
use crate::json_schema::registry::{parse_uri, resolve_ref};
use crate::json_schema::{
    DEFAULT_BASE_URI, Dialect, JsonSchema, JsonSchemaSettings, Registry, RegistryErrors, Retrieve,
    RetrieveError, Schema, Scope, SpecVersion, SubschemaPosition, to_value_unchecked,
};
use crate::number::JsonEqKey;
use crate::validator::{MemberSummaries, MemberSummary};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The keywords that only drafts 0 to 2 define and that are written otherwise in draft 3.
const REPLACED: [&str; 5] = [
    "maxDecimal",
    "maximumCanEqual",
    "minimumCanEqual",
    "optional",
    "requires",
];

/// What [`read_as_draft3`] could not write in draft 3: a keyword, and the location of the schema
/// that has it.
pub(super) type Lost = (&'static str, String);

/// Why a schema could not be read.
pub(super) type Unread = String;

/// Whether `uri` names a draft from 0 to 2.
pub(super) fn names_before_draft3(uri: &str) -> bool {
    SpecVersion::from_schema_uri(uri).is_some_and(is_before_draft3)
}

fn is_before_draft3(version: SpecVersion) -> bool {
    Dialect::for_spec_version(version).before_draft3()
}

/// Rewrites everything in `schema` that is read in drafts 0 to 2 into draft 3: the whole schema
/// or a resource in it, by the `$schema` or as parsed in such a draft
/// ([`JsonSchema::forms_of`]). `target` is the draft a document without `$schema` is read in.
/// Returns what draft 3 cannot hold. A `$ref` that leads nowhere in `schema` stays as written: it
/// may be one the generator still has to place.
///
/// # Errors
///
/// Why a schema is no valid one of its draft, or why a `$ref` leads nowhere that would lead
/// somewhere in draft 3 (`#/definitions/a`).
pub(super) fn read_as_draft3(
    schema: &mut JsonSchema,
    target: Option<SpecVersion>,
) -> Result<Vec<Lost>, Unread> {
    let mut lost: Vec<Lost> = Vec::new();
    let mut names_one: bool = false;
    let mut raw: Vec<&Value> = Vec::new();
    let mut marked: bool = false;
    let mut stack: Vec<(&JsonSchema, bool)> = vec![(schema, true)];
    while let Some((schema, is_root)) = stack.pop() {
        names_one |= schema.schema.as_deref().is_some_and(names_before_draft3);
        marked |= is_marked(schema, is_root);
        raw.extend(schema.extensions.values());
        stack.extend(schema.typed_subschemas().map(|child| (child, false)));
    }
    while let (false, Some(value)) = (names_one, raw.pop()) {
        match value {
            Value::Object(map) => {
                names_one |= map
                    .get("$schema")
                    .and_then(Value::as_str)
                    .is_some_and(names_before_draft3);
                raw.extend(map.values());
            }
            Value::Array(items) => raw.extend(items),
            _ => {}
        }
    }
    if marked {
        read_marked(schema, &mut lost)?;
    }
    if names_one {
        let value: Value = to_value_unchecked(&*schema).map_err(|error| error.to_string())?;
        let settings: JsonSchemaSettings = match target {
            Some(version) => JsonSchemaSettings::builder()
                .default_spec_version(version)
                .build(),
            None => JsonSchemaSettings::default(),
        };
        let value: Value = translate(&value, &settings, true, &mut lost)?;
        *schema = JsonSchema::deserialize(value).map_err(|error| error.to_string())?;
    }
    Ok(lost)
}

/// Whether `schema` was parsed in one of drafts 0 to 2, and its `$schema` does not say so where it
/// is: below the root, only that of a schema with an `id` counts.
fn is_marked(schema: &JsonSchema, is_root: bool) -> bool {
    schema.forms_of.is_some_and(is_before_draft3)
        && !(schema.schema.as_deref().is_some_and(names_before_draft3)
            && (is_root || schema.extensions.contains_key("id")))
}

/// [`read_as_draft3`] for each outermost schema that [`is_marked`] finds: a document of its own,
/// whose draft is the one it was parsed in. It becomes draft 4's forms, as a schema parsed in
/// draft 3 does, since nothing in it names a draft. A `$ref` from one inside `schema` starts at
/// `schema`, so one that only names something inside it is lost.
fn read_marked(schema: &mut JsonSchema, lost: &mut Vec<Lost>) -> Result<(), Unread> {
    let mut stack: Vec<(&mut JsonSchema, bool)> = vec![(schema, true)];
    while let Some((schema, is_root)) = stack.pop() {
        let Some(version) = schema.forms_of.filter(|_| is_marked(schema, is_root)) else {
            if schema.schema.as_deref().is_some_and(names_before_draft3) {
                continue;
            }
            let (children, _) = schema.subschemas_mut();
            stack.extend(children.into_iter().map(|child| (child, false)));
            continue;
        };
        let written: Option<String> = schema
            .schema
            .replace(version.schema_uri().to_string())
            .filter(|uri: &String| !names_before_draft3(uri));
        let value: Value = to_value_unchecked(&*schema).map_err(|error| error.to_string())?;
        let value: Value = translate(&value, &JsonSchemaSettings::default(), is_root, lost)?;
        let mut read: JsonSchema =
            JsonSchema::deserialize(value).map_err(|error| error.to_string())?;
        let refs = draft3::read_as_draft4(&mut read).map_err(|error| error.to_string())?;
        lost.extend(refs.into_iter().map(|at| ("$ref", at.as_str().to_string())));
        read.schema = written;
        *schema = read;
    }
    Ok(())
}

/// Serves every document as one that says nothing: what a `$ref` out of the schema names is not
/// known here.
struct Unknown;

impl Retrieve for Unknown {
    fn retrieve(&self, _uri: &str) -> Result<Value, RetrieveError> {
        Ok(json!({}))
    }
}

/// A schema object of the document being translated.
#[derive(Clone, Copy)]
struct Node {
    /// The resource it is in, its own when it opens one.
    scope: Scope,
    dialect: Dialect,
}

/// A `$ref` into the document.
struct Reference {
    /// The location it names.
    target: String,
    /// The location of the resource its part before `#` names, which its fragment starts from;
    /// `None` when the document has none by that name.
    base: Option<String>,
    /// Its part before `#`.
    uri: String,
}

/// Where a schema moves: below another, `inside`, which is around it.
struct Place {
    inside: String,
    /// The JSON Pointer from `inside`.
    below: String,
}

/// The document being translated, its schemas and where they go. Every location is a JSON
/// Pointer into the document as it was.
struct Translation<'v> {
    document: &'v Value,
    registry: &'v Registry<'v>,
    /// Whether `#` names the document.
    standalone: bool,
    members: MemberSummaries,
    nodes: BTreeMap<String, Node>,
    /// The `$ref`s, by the location of the schema that has it.
    references: BTreeMap<String, Reference>,
    edits: BTreeMap<String, Vec<Edit>>,
    moves: BTreeMap<String, Place>,
    /// By the resource that holds them, the names of the definitions that `moves` adds, each with
    /// the last number tried after it.
    named: HashMap<String, HashMap<String, usize>>,
    lost: BTreeSet<Lost>,
}

/// `document` with what is read in drafts 0 to 2 written in draft 3. `standalone` is whether `#`
/// names it.
fn translate(
    document: &Value,
    settings: &JsonSchemaSettings,
    standalone: bool,
    lost: &mut Vec<Lost>,
) -> Result<Value, Unread> {
    let parse = |value: &Value| -> Result<Schema, Unread> {
        Schema::new_from_serde_value(value, settings).map_err(|errors| errors.to_string())
    };
    // As parsed, with each form in the one shape the registry's locations speak of.
    let written: Value =
        to_value_unchecked(&parse(document)?).map_err(|error| error.to_string())?;
    let mut document: Value = written.clone();
    // A registry takes no `$ref` that leads nowhere. Nothing counts beside one in these drafts.
    let mut dangling: BTreeMap<String, String> = BTreeMap::new();
    let schema: Schema = loop {
        let schema: Schema = parse(&document)?;
        let Err(errors) = registry(&schema, settings) else {
            break schema;
        };
        let mut changed: bool = false;
        for error in &errors {
            if let Some(location) = error.ref_location()
                && let Some(Value::Object(map)) = document.pointer_mut(location)
            {
                if map.remove("$ref").is_some() {
                    changed = true;
                    dangling.insert(location.to_string(), error.to_string());
                }
                for keyword in ["extends", "optional", "requires"] {
                    map.remove(keyword);
                }
            }
        }
        if !changed {
            return Err(errors.to_string());
        }
    };
    let registry: Registry<'_> =
        registry(&schema, settings).map_err(|errors| errors.to_string())?;
    let mut translation: Translation<'_> = Translation {
        document: &document,
        registry: &registry,
        standalone,
        members: MemberSummaries::default(),
        nodes: BTreeMap::new(),
        references: BTreeMap::new(),
        edits: BTreeMap::new(),
        moves: BTreeMap::new(),
        named: HashMap::new(),
        lost: BTreeSet::new(),
    };
    translation.find_nodes();
    translation.find_edits();
    translation.place_asked();
    translation.place_hidden_targets();
    let mut translated: Value = written;
    translation.write(&mut translated);
    if standalone
        && let Some(reason) = gained_target(&translation, &translated, dangling, settings)?
    {
        return Err(reason);
    }
    lost.extend(translation.lost);
    let root: Dialect = registry.dialect(registry.root_scope());
    let root: Dialect = if root.before_draft3() {
        Dialect::for_spec_version(SpecVersion::Draft03)
    } else {
        root
    };
    draft3::keep_distinct(&mut translated, root, settings);
    Ok(translated)
}

/// Why one of `dangling` (each `$ref` that leads nowhere, by location, with the reason) does so,
/// when it leads somewhere in `translated`.
fn gained_target(
    translation: &Translation<'_>,
    translated: &Value,
    dangling: BTreeMap<String, String>,
    settings: &JsonSchemaSettings,
) -> Result<Option<String>, String> {
    if dangling.is_empty() {
        return Ok(None);
    }
    let schema: Schema =
        Schema::new_from_serde_value(translated, settings).map_err(|errors| errors.to_string())?;
    let still: HashSet<String> = registry(&schema, settings)
        .err()
        .into_iter()
        .flat_map(RegistryErrors::into_vec)
        .filter_map(|error| Some(error.ref_location()?.to_string()))
        .collect();
    Ok(dangling.into_iter().find_map(|(at, reason)| {
        let at: String = translation.relocated(&at, "").unwrap_or(at);
        (!still.contains(&at)).then_some(reason)
    }))
}

fn registry<'s>(
    schema: &'s Schema,
    settings: &JsonSchemaSettings,
) -> Result<Registry<'s>, RegistryErrors> {
    Registry::builder()
        .settings(settings.clone())
        .retriever(Unknown)
        .build(schema)
}

/// What a schema object gains.
enum Edit {
    /// Whether the object that has it as a property must have that property.
    Required(bool),
    /// The property that, when there, asks for the rest.
    Dependency(String, Vec<Asked>),
    /// Any member `properties` does not name asks for these.
    ExtraMembers(Vec<Asked>),
    /// It must have this property, whose schema cannot say so itself.
    Needs(String),
}

/// What a `requires` asks for.
#[derive(Clone)]
enum Asked {
    Name(String),
    /// The schema at this location.
    Schema(String),
}

impl Translation<'_> {
    /// Finds every schema object of the document and every `$ref` of one: where the draft has
    /// schemas, and where a `$ref` leads.
    fn find_nodes(&mut self) {
        // Each resource of the document, by its URI.
        let mut names: HashMap<String, String> = HashMap::new();
        let root: Scope = self.registry.root_scope();
        names.insert(self.registry.base_uri(root).to_string(), String::new());
        let mut found: Vec<(String, String, Scope, String)> = Vec::new();
        let mut stack: Vec<(&Value, Scope, String)> = vec![(self.document, root, String::new())];
        while let Some((value, scope, at)) = stack.pop() {
            let Value::Object(map) = value else {
                continue;
            };
            if self.nodes.contains_key(&at) {
                continue;
            }
            let scope: Scope = self.registry.enter_raw(scope, map);
            let dialect: Dialect = self.registry.dialect(scope);
            if let Some(root) = self.registry.root_resource_pointer(scope) {
                names
                    .entry(self.registry.base_uri(scope).to_string())
                    .or_insert(root);
            }
            if let Some(reference) = map.get("$ref").and_then(Value::as_str)
                && let Ok(resolved) = self.registry.resolve(scope, reference)
                && self
                    .registry
                    .root_resource_pointer(resolved.scope)
                    .is_some()
            {
                let target: String = pointer_of(resolved.pointer);
                if let Some(value) = self.document.pointer(&target) {
                    stack.push((value, resolved.scope, target.clone()));
                }
                found.push((at.clone(), reference.to_string(), scope, target));
            }
            for (key, child) in map {
                let Some(position) = draft3::subschemas_under(key, dialect) else {
                    continue;
                };
                let below: String = format!("{at}/{}", escape_pointer_token(key));
                match (position, child) {
                    (SubschemaPosition::Map, Value::Object(entries)) => {
                        stack.extend(entries.iter().map(|(name, entry)| {
                            let at: String = format!("{below}/{}", escape_pointer_token(name));
                            (entry, scope, at)
                        }));
                    }
                    (SubschemaPosition::Map, _) => {}
                    (_, Value::Array(items)) => {
                        stack.extend(
                            items
                                .iter()
                                .enumerate()
                                .map(|(index, item)| (item, scope, format!("{below}/{index}"))),
                        );
                    }
                    (_, child) => stack.push((child, scope, below)),
                }
            }
            self.nodes.insert(at, Node { scope, dialect });
        }
        for (at, reference, scope, target) in found {
            let (uri, _) = reference.split_once('#').unwrap_or((&reference, ""));
            let base: Option<String> = if uri.is_empty() {
                self.registry.root_resource_pointer(scope)
            } else {
                parse_uri(self.registry.base_uri(scope))
                    .ok()
                    .and_then(|base| resolve_ref(&base, uri, false).ok())
                    .and_then(|uri| names.get(uri.as_str()).cloned())
            };
            let uri: String = uri.to_string();
            self.references.insert(at, Reference { target, base, uri });
        }
    }

    /// Where the resource of the schema at `at` starts.
    fn resource(&self, at: &str) -> Option<String> {
        self.registry
            .root_resource_pointer(self.nodes.get(at)?.scope)
    }

    fn edit(&mut self, at: &str, edit: Edit) {
        self.edits.entry(at.to_string()).or_default().push(edit);
    }

    /// Finds what the members of each object say of it in drafts 0 to 2.
    fn find_edits(&mut self) {
        let objects: Vec<(String, Node)> = self
            .nodes
            .iter()
            .filter(|(_, node)| node.dialect.draft3_forms())
            .map(|(at, node)| (at.clone(), *node))
            .collect();
        for (at, node) in objects {
            let Some(Value::Object(object)) = self.document.pointer(&at) else {
                continue;
            };
            if object.contains_key("$ref") {
                continue;
            }
            let properties = object.get("properties").and_then(Value::as_object);
            for (name, property) in properties.into_iter().flatten() {
                let below: String = format!("{at}/properties/{}", escape_pointer_token(name));
                let (Some(own), Value::Object(map)) = (self.nodes.get(&below).copied(), property)
                else {
                    continue;
                };
                if !own.dialect.before_draft3() && !node.dialect.before_draft3() {
                    continue;
                }
                let summary: MemberSummary = self.members.of_raw(self.registry, map, own.scope);
                let required: bool =
                    is_required_property(own.dialect, node.dialect, Others::of_raw(map), |key| {
                        map.get(key)
                    })
                    .unwrap_or(summary.optional != Some(true));
                if own.dialect.draft3_forms() {
                    self.edit(&below, Edit::Required(required));
                } else if required {
                    self.edit(&at, Edit::Needs(name.clone()));
                }
                if summary.requires {
                    let asked: Vec<Asked> = self.asked(below);
                    self.edit(&at, Edit::Dependency(name.clone(), asked));
                }
            }
            if let Some(Value::Object(extra)) = object.get("additionalProperties")
                && self
                    .members
                    .of_raw(self.registry, extra, node.scope)
                    .requires
            {
                let asked: Vec<Asked> = self.asked(format!("{at}/additionalProperties"));
                self.edit(&at, Edit::ExtraMembers(asked));
            }
        }
    }

    /// What the member schema at `member` asks of its object: its `requires` and those of the
    /// schemas it stands for, each name once.
    fn asked(&self, member: String) -> Vec<Asked> {
        let mut asked: Vec<Asked> = Vec::new();
        let mut names: HashSet<&str> = HashSet::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = vec![member];
        while let Some(at) = stack.pop() {
            let (Some(node), Some(Value::Object(map))) =
                (self.nodes.get(&at), self.document.pointer(&at))
            else {
                continue;
            };
            if !node.dialect.before_draft3() || !seen.insert(at.clone()) {
                continue;
            }
            if let Some(reference) = self.references.get(&at) {
                stack.push(reference.target.clone());
                continue;
            }
            if let Some(Value::Array(bases)) = map.get("extends") {
                stack.extend(
                    (0..bases.len())
                        .rev()
                        .map(|index| format!("{at}/extends/{index}")),
                );
            }
            match map.get("requires") {
                Some(Value::String(name)) if names.insert(name) => {
                    asked.push(Asked::Name(name.clone()));
                }
                Some(Value::Object(_)) => asked.push(Asked::Schema(format!("{at}/requires"))),
                _ => {}
            }
        }
        asked
    }

    /// Gives each `requires` that is a schema its place: in the `dependencies` of the object when
    /// it is written inside the member, else in the `definitions` of its resource.
    fn place_asked(&mut self) {
        let mut others: Vec<(String, String)> = Vec::new();
        for (object, edits) in &self.edits {
            let owned: bool = self.nodes[object].dialect.before_draft3();
            for edit in edits {
                let (name, asked): (Option<&String>, &Vec<Asked>) = match edit {
                    Edit::Dependency(name, asked) => (Some(name), asked),
                    Edit::ExtraMembers(asked) => (None, asked),
                    Edit::Required(_) | Edit::Needs(_) => continue,
                };
                for (index, one) in asked.iter().enumerate() {
                    let Asked::Schema(at) = one else {
                        continue;
                    };
                    let Some(name) = name.filter(|name: &&String| {
                        let member: String =
                            format!("{object}/properties/{}/", escape_pointer_token(name));
                        owned
                            && at.starts_with(&member)
                            && self.resource_around(at) == self.resource(object)
                    }) else {
                        others.push((object.clone(), at.clone()));
                        continue;
                    };
                    let mut below: String = format!("/dependencies/{}", escape_pointer_token(name));
                    if asked.len() > 1 {
                        below = format!("{below}/extends/{index}");
                    }
                    let inside: String = object.clone();
                    self.moves.insert(at.clone(), Place { inside, below });
                }
            }
        }
        for (object, at) in others {
            if !self.place_in_definitions(&at, "requires") {
                self.lost.insert(("requires", object));
            }
        }
    }

    /// Where the resource that holds the schema at `at` starts, which is not the one it opens.
    fn resource_around(&self, at: &str) -> Option<String> {
        let around: Option<String> = at
            .match_indices('/')
            .rev()
            .find_map(|(end, _)| self.resource(&at[..end]));
        around
    }

    /// Gives the schema at `at` a place in the `definitions` of its resource, named like `name`,
    /// unless it has one. Returns whether it has one now.
    fn place_in_definitions(&mut self, at: &str, name: &str) -> bool {
        if self.moves.contains_key(at) {
            return true;
        }
        let Some(inside) = self.resource_around(at).filter(|_| self.standalone) else {
            return false;
        };
        let document: &Value = self.document;
        let root: &Value = document.pointer(&inside).unwrap_or(&Value::Null);
        let Some(container) = ["definitions", "$defs"]
            .into_iter()
            .find(|container| root.get(container).is_none_or(Value::is_object))
        else {
            return false;
        };
        let is_free = |key: &str| -> bool {
            root.get(container)
                .is_none_or(|entries| entries.get(key).is_none())
        };
        let named: &mut HashMap<String, usize> = self.named.entry(inside.clone()).or_default();
        let mut number: usize = named.get(name).copied().unwrap_or(1);
        let mut key: String = name.to_string();
        while named.contains_key(&key) || !is_free(&key) {
            number += 1;
            key = format!("{name}{number}");
        }
        named.insert(name.to_string(), number);
        let below: String = format!("/{container}/{}", escape_pointer_token(&key));
        named.entry(key).or_insert(1);
        self.moves.insert(at.to_string(), Place { inside, below });
        true
    }

    /// Gives a place to each target of a `$ref` that lies under a keyword draft 3 would read
    /// otherwise, or that goes.
    fn place_hidden_targets(&mut self) {
        let mut targets: Vec<(String, String)> = self
            .references
            .iter()
            .filter(|(_, reference)| self.is_hidden(&reference.target))
            .map(|(at, reference)| (reference.target.clone(), at.clone()))
            .collect();
        // The outer ones first: what is inside one that moves goes with it.
        targets.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.cmp(b)));
        for (target, at) in targets {
            let name: String = unescaped(target.rsplit('/').next().unwrap_or_default());
            if self.is_hidden(&target) && !self.place_in_definitions(&target, &name) {
                self.lost.insert(("$ref", at));
            }
        }
    }

    /// Whether a schema around `target` loses the keyword `target` is under, and `target` does not
    /// move out of it.
    fn is_hidden(&self, target: &str) -> bool {
        let mut inner: usize = target.len();
        for (end, _) in target.rmatch_indices('/') {
            if self.moves.contains_key(&target[..inner]) {
                return false;
            }
            let key: &str = &target[end + 1..inner];
            if self
                .nodes
                .get(&target[..end])
                .is_some_and(|node| is_taken_away(key, node.dialect))
            {
                return true;
            }
            inner = end;
        }
        false
    }

    /// The JSON Pointer from `base`, where a resource starts, to where the schema at `at` in it
    /// ends up.
    fn relocated(&self, at: &str, base: &str) -> Option<String> {
        let mut at: &str = at;
        let mut below: String = String::new();
        // Each step goes to a schema around the one before.
        while let Some((end, place)) = at
            .match_indices('/')
            .map(|(end, _)| end)
            .chain([at.len()])
            .filter(|end: &usize| *end > base.len())
            .filter_map(|end| Some((end, self.moves.get(&at[..end])?)))
            .last()
        {
            below = format!("{}{}{below}", place.below, &at[end..]);
            at = &place.inside;
        }
        Some(format!("{}{below}", at.strip_prefix(base)?))
    }

    /// The `$ref` from the schema at `from` to where the schema at `target` in the same document
    /// ends up, without the help of a `$ref` the document has. `None` when nothing names it.
    fn new_reference(&self, from: &str, target: &str) -> Option<String> {
        let base: String = if self.moves.contains_key(target) {
            self.resource_around(target)?
        } else {
            self.resource(target)?
        };
        let fragment: String = uri_fragment(&self.relocated(target, &base)?);
        if self.resource(from)? == base {
            return self.standalone.then_some(fragment);
        }
        let uri: &str = self.registry.base_uri(self.nodes.get(&base)?.scope);
        (!uri.starts_with(DEFAULT_BASE_URI)).then(|| format!("{uri}{fragment}"))
    }

    /// Whether a schema that `asked` lists for `object` is placed in `object` itself.
    fn is_inline(&self, at: &str, object: &str) -> bool {
        self.moves
            .get(at)
            .is_some_and(|place| place.inside == object && place.below.starts_with("/dependencies"))
    }

    /// A schema that asks for `asked`, for the schema at `object`. One placed in `object` is left
    /// out as `null`.
    fn asking_schema(&mut self, asked: Vec<Asked>, object: &str) -> Value {
        let mut schemas: Vec<Value> = Vec::with_capacity(asked.len());
        for asked in asked {
            schemas.push(match asked {
                Asked::Name(name) => needing(&name),
                Asked::Schema(at) if self.is_inline(&at, object) => Value::Null,
                Asked::Schema(at) => {
                    if let Some(reference) = self.new_reference(object, &at) {
                        json!({ "$ref": reference })
                    } else {
                        self.lost.insert(("requires", object.to_string()));
                        json!({})
                    }
                }
            });
        }
        if schemas.len() == 1 {
            schemas.remove(0)
        } else {
            json!({ "extends": schemas })
        }
    }

    /// Writes everything into `document`. Each schema comes after the ones inside it, so their
    /// locations are still the ones of the document as it was.
    fn write(&mut self, document: &mut Value) {
        let mut schemas: Vec<(String, Node)> = self
            .nodes
            .iter()
            .map(|(at, node)| (at.clone(), *node))
            .collect();
        schemas.sort_by_key(|(at, _)| std::cmp::Reverse(at.len()));
        let mut moved: HashMap<String, Vec<(String, Value)>> = HashMap::new();
        for (at, node) in schemas {
            let reference: Option<String> = self.written_reference(&at);
            let Some(schema) = document.pointer_mut(&at) else {
                continue;
            };
            if let Value::Object(map) = schema {
                if let Some(reference) = reference {
                    map.insert("$ref".to_string(), Value::String(reference));
                }
                if node.dialect.before_draft3() {
                    self.write_own_forms(map, &at, node.dialect);
                }
                for edit in self.edits.remove(&at).unwrap_or_default() {
                    self.write_edit(map, &at, node.dialect, edit);
                }
            }
            for (below, value) in moved.remove(&at).unwrap_or_default() {
                put(schema, &below, value);
            }
            if let Some(place) = self.moves.get(&at) {
                moved
                    .entry(place.inside.clone())
                    .or_default()
                    .push((place.below.clone(), schema.take()));
            }
        }
    }

    /// The `$ref` of the schema at `at` as draft 3 writes it, when that is another one: its target
    /// moves, or its fragment is one of drafts 0 to 2.
    fn written_reference(&mut self, at: &str) -> Option<String> {
        let Reference { target, base, uri } = self.references.get(at)?;
        let place: Option<String> = base
            .as_ref()
            .and_then(|base: &String| self.relocated(target, base));
        let unchanged: bool = match base {
            _ if target.is_empty() => true,
            Some(base) => {
                let delimited: bool = self
                    .nodes
                    .get(base)
                    .is_some_and(|node| node.dialect.before_draft3());
                target == base
                    || (!delimited && place.as_deref() == target.strip_prefix(base.as_str()))
            }
            None => false,
        };
        if unchanged {
            return None;
        }
        let in_outer: bool = !self.standalone && uri.is_empty() && base.as_deref() == Some("");
        if let Some(place) = place.filter(|_| !in_outer) {
            return Some(format!("{uri}{}", uri_fragment(&place)));
        }
        self.lost.insert(("$ref", at.to_string()));
        None
    }

    /// Writes what `map`, the schema at `at` read in `dialect`, a draft from 0 to 2, says itself.
    fn write_own_forms(&mut self, map: &mut Map<String, Value>, at: &str, dialect: Dialect) {
        let mut added: Vec<(&str, Value)> = Vec::new();
        for (bound, modifier, exclusive) in [
            ("minimum", "minimumCanEqual", "exclusiveMinimum"),
            ("maximum", "maximumCanEqual", "exclusiveMaximum"),
        ] {
            if map.contains_key(bound) && map.get(modifier) == Some(&Value::Bool(false)) {
                added.push((exclusive, Value::Bool(true)));
            }
        }
        if dialect.before_draft2() {
            if let Some(step) = map.get("maxDecimal").and_then(draft3::decimal_step) {
                added.push(("divisibleBy", Value::Number(step)));
            }
            // Only later metaschemas refuse a repeated one.
            if let Some(Value::Array(types)) = map.get_mut("type") {
                let mut seen: HashSet<String> = HashSet::new();
                for name in types.iter_mut() {
                    if let Value::String(text) = name
                        && !seen.insert(text.clone())
                    {
                        // Not removed: a `$ref` may name a schema after it by its place.
                        *name = json!({ "type": text });
                    }
                }
            }
            for keyword in ["disallow", "enum"] {
                if let Some(Value::Array(values)) = map.get_mut(keyword) {
                    drop_repeats(values);
                }
            }
        }
        if matches!(map.get("items"), Some(Value::Array(_)))
            && let Some(extra) = map.get("additionalProperties")
        {
            let extra_at: String = format!("{at}/additionalProperties");
            // Nothing beside a `$ref` counts.
            let only_refers: bool = extra.get("$ref").is_some_and(Value::is_string);
            let holds_schemas: bool = self
                .nodes
                .range(format!("{extra_at}/")..)
                .next()
                .is_some_and(|(at, _)| at.starts_with(&format!("{extra_at}/")));
            if only_refers || (!holds_schemas && extra.get("id").is_none()) {
                added.push(("additionalItems", extra.clone()));
            } else if let Some(reference) = self.new_reference(at, &extra_at) {
                added.push(("additionalItems", json!({ "$ref": reference })));
            } else {
                self.lost.insert(("additionalProperties", at.to_string()));
            }
        }
        if map
            .get("$schema")
            .and_then(Value::as_str)
            .is_some_and(names_before_draft3)
        {
            added.push(("$schema", json!(SpecVersion::Draft03.schema_uri())));
        }
        // An `id` that is no string names nothing here, and later drafts refuse it.
        map.retain(|key, value| !is_taken_away(key, dialect) && (key != "id" || value.is_string()));
        map.extend(
            added
                .into_iter()
                .map(|(key, value)| (key.to_string(), value)),
        );
    }

    /// Writes `edit` into `map`, the schema at `at` read in `dialect`.
    fn write_edit(&mut self, map: &mut Map<String, Value>, at: &str, dialect: Dialect, edit: Edit) {
        match edit {
            Edit::Required(false) => {
                map.remove("required");
            }
            Edit::Required(true) => {
                map.insert("required".to_string(), Value::Bool(true));
            }
            Edit::Needs(name) => extend(map, needing(&name)),
            Edit::Dependency(name, asked) => {
                let asked: Value = match asked.as_slice() {
                    [Asked::Name(other)] => Value::String(other.clone()),
                    _ => self.asking_schema(asked, at),
                };
                let others: &mut Value = map
                    .entry("dependencies")
                    .or_insert_with(|| Value::Object(Map::new()));
                match others {
                    Value::Object(others) if !others.contains_key(&name) => {
                        others.insert(name, asked);
                    }
                    _ => extend(map, json!({ "dependencies": { name: asked } })),
                }
            }
            Edit::ExtraMembers(asked) => {
                let free = |keyword: &str| -> Value {
                    map.get(keyword)
                        .and_then(Value::as_object)
                        .into_iter()
                        .flatten()
                        .map(|(name, _)| (name.clone(), json!({})))
                        .collect::<Map<String, Value>>()
                        .into()
                };
                let mut closed: Value =
                    json!({ "properties": free("properties"), "additionalProperties": false });
                if !dialect.before_draft3() && map.contains_key("patternProperties") {
                    closed["patternProperties"] = free("patternProperties");
                }
                let asking: Value = self.asking_schema(asked, at);
                extend(map, json!({ "type": [closed, asking] }));
            }
        }
    }
}

/// Whether `key` of a schema read in `dialect` goes: it is written otherwise in draft 3, or draft
/// 3 defines it and `dialect` does not.
fn is_taken_away(key: &str, dialect: Dialect) -> bool {
    dialect.before_draft3()
        && match dialect.keyword(key) {
            Some(_) => REPLACED.contains(&key),
            None => Dialect::for_spec_version(SpecVersion::Draft03)
                .keyword(key)
                .is_some(),
        }
}

/// A draft 3 schema of the objects that have the member `name`.
fn needing(name: &str) -> Value {
    json!({ "properties": { name: { "required": true } } })
}

/// Makes the draft 3 schema `map` extend `base` too.
fn extend(map: &mut Map<String, Value>, base: Value) {
    let extends: &mut Value = map.entry("extends").or_insert_with(|| json!([]));
    if let Value::Array(bases) = extends {
        bases.push(base);
    } else {
        *extends = json!([extends.take(), base]);
    }
}

/// Writes `value` at the JSON Pointer `below` of `schema`, whose last container may not be there
/// yet.
fn put(schema: &mut Value, below: &str, value: Value) {
    let Some((container, key)) = below.rsplit_once('/') else {
        return;
    };
    if let Some(Value::Array(items)) = schema.pointer_mut(container) {
        if let Some(item) = key
            .parse()
            .ok()
            .and_then(|index: usize| items.get_mut(index))
        {
            *item = value;
        }
        return;
    }
    if let Value::Object(map) = schema
        && let Some(container) = container.strip_prefix('/')
        && !container.contains('/')
    {
        map.entry(container).or_insert_with(|| json!({}));
    }
    if let Some(Value::Object(entries)) = schema.pointer_mut(container) {
        entries.insert(unescaped(key), value);
    }
}

/// Removes each value equal to one before it.
fn drop_repeats(values: &mut Vec<Value>) {
    let mut seen: HashSet<JsonEqKey<'_, Value>> = HashSet::with_capacity(values.len());
    let first: Vec<bool> = values
        .iter()
        .map(|value| seen.insert(JsonEqKey(value)))
        .collect();
    let mut first = first.into_iter();
    values.retain(|_| first.next().unwrap_or(true));
}

/// The name a token of a JSON Pointer stands for.
fn unescaped(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn pointer_of(segments: &[String]) -> String {
    JsonPointer::from_segments(segments.iter().map(String::as_str))
        .as_str()
        .to_string()
}

/// The fragment, with its `#`, that names the JSON Pointer `pointer`.
fn uri_fragment(pointer: &str) -> String {
    let segments: Vec<String> = pointer.split('/').skip(1).map(unescaped).collect();
    let mut fragment: String = "#".to_string();
    push_uri_fragment(segments.iter().map(String::as_str), &mut fragment);
    fragment
}

#[cfg(test)]
mod tests {
    use super::super::{
        GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator,
        TargetDialect,
    };
    use super::*;

    const TARGETS: [TargetDialect; 5] = [
        TargetDialect::Draft202012,
        TargetDialect::Draft07,
        TargetDialect::Draft04,
        TargetDialect::Draft03,
        TargetDialect::Draft02,
    ];

    /// `document` naming draft `draft`, its fragments written with `.` as drafts 0 and 1 do.
    fn in_draft(draft: u8, document: &Value) -> Value {
        let delimiter: &str = if draft == 2 { "/" } else { "." };
        let text: String = document.to_string().replace('~', delimiter);
        let mut document: Value = serde_json::from_str(&text).expect("JSON");
        document["$schema"] = json!(format!("http://json-schema.org/draft-0{draft}/schema#"));
        document
    }

    fn generated(
        target: TargetDialect,
        document: &Value,
    ) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
        let schema: JsonSchema = JsonSchema::deserialize(document).expect("schema");
        let settings: ReverseCodeGenSettings =
            ReverseCodeGenSettings::builder().dialect(target).build();
        SchemaGenerator::new(settings)
            .into_root_schema(schema)
            .map_err(|errors| errors.into_iter().collect())
    }

    fn verdicts(document: &Value, instances: &[Value]) -> Vec<bool> {
        let schema: Schema = Schema::try_from(document.to_string())
            .unwrap_or_else(|errors| panic!("{errors}: {document}"));
        instances
            .iter()
            .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
            .collect()
    }

    /// What `target` gives for a struct whose member `v` has the schema `document`.
    fn generated_member(
        target: TargetDialect,
        document: &Value,
    ) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
        let settings: ReverseCodeGenSettings =
            ReverseCodeGenSettings::builder().dialect(target).build();
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let schema: JsonSchema = JsonSchema::deserialize(document).expect("schema");
        let schema: JsonSchema = generator.inline_subschema(schema);
        let body: JsonSchema = JsonSchema {
            properties: [("v".to_string(), Schema::from(schema))]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        generator
            .into_root_schema(body)
            .map_err(|errors| errors.into_iter().collect())
    }

    /// Asserts that the schema each target gives for a type that returns `document`, in each of
    /// `drafts`, accepts of `instances` just those marked `true`, as `document` itself does.
    #[track_caller]
    fn assert_kept(drafts: &[u8], targets: &[TargetDialect], document: &Value, cases: &Value) {
        let cases: Vec<(Value, bool)> = serde_json::from_value(cases.clone()).expect("cases");
        let (instances, accepted): (Vec<Value>, Vec<bool>) = cases.into_iter().unzip();
        let members: Vec<Value> = instances
            .iter()
            .map(|value| json!({ "v": value }))
            .collect();
        let mut expected: Vec<(String, Vec<bool>)> = Vec::new();
        let mut actual: Vec<(String, Vec<bool>)> = Vec::new();
        for draft in drafts {
            let document: Value = in_draft(*draft, document);
            let root: Value = generated(TargetDialect::Draft04, &document)
                .unwrap_or_else(|errors| panic!("draft {draft}: {errors:?}"))
                .to_value();
            for (name, written) in [("source", document.clone()), ("root", root)] {
                let name: String = format!("draft {draft}, {name}: {written}");
                expected.push((name.clone(), accepted.clone()));
                actual.push((name, verdicts(&written, &instances)));
            }
            for target in targets {
                let written: Value = generated_member(*target, &document)
                    .unwrap_or_else(|errors| panic!("draft {draft}, {target:?}: {errors:?}"))
                    .to_value();
                let name: String = format!("draft {draft}, {target:?}: {written}");
                expected.push((name.clone(), accepted.clone()));
                actual.push((name, verdicts(&written, &members)));
            }
        }
        assert_eq!(expected, actual);
    }

    const ALL: [u8; 3] = [0, 1, 2];

    #[test]
    fn properties_are_required_unless_optional() {
        assert_kept(
            &ALL,
            &TARGETS,
            &json!({"properties": {"a": {}, "b": {"optional": true}, "c": {"optional": false}}}),
            &json!([
                [{"a": 1, "c": 1}, true], [{"a": 1}, false], [{"c": 1}, false],
                [{"a": 1, "b": 1, "c": 1}, true], [3, true]
            ]),
        );
    }

    #[test]
    fn a_ref_and_a_base_say_whether_a_property_is_optional() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "properties": {
                    "a": {"$ref": "#definitions~o"},
                    "b": {"extends": {"$ref": "#definitions~o"}},
                    "c": {"$ref": "#definitions~r"}
                },
                "definitions": {
                    "o": {"type": "integer", "optional": true},
                    "r": {"type": "string"}
                }
            }),
            &json!([
                [{"c": ""}, true], [{}, false], [{"c": 1}, false], [{"c": "", "a": ""}, false],
                [{"c": "", "b": ""}, false], [{"c": "", "a": 1, "b": 1}, true]
            ]),
        );
    }

    #[test]
    fn requires_names_and_schemas_are_dependencies() {
        assert_kept(
            &ALL,
            &TARGETS,
            &json!({"properties": {
                "a": {"optional": true, "requires": "b"},
                "b": {"optional": true},
                "c": {"optional": true, "requires": {"properties": {"d": {"type": "integer"}}}}
            }}),
            &json!([
                [{}, true], [{"a": 1}, false], [{"a": 1, "b": 1}, true], [{"c": 1}, false],
                [{"c": 1, "d": ""}, false], [{"c": 1, "d": 1}, true]
            ]),
        );
    }

    #[test]
    fn a_member_asks_for_the_requires_of_all_it_extends() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "properties": {
                    "a": {"optional": true, "requires": "b", "extends": [
                        {"$ref": "#definitions~asks"}, {"requires": {"properties": {"d": {}}}}
                    ]}
                },
                "definitions": {"asks": {"requires": {"properties": {"c": {"type": "integer"}}}}}
            }),
            &json!([
                [{}, true], [{"a": 1, "b": 1, "c": 1, "d": 1}, true],
                [{"a": 1, "c": 1, "d": 1}, false], [{"a": 1, "b": 1, "d": 1}, false],
                [{"a": 1, "b": 1, "c": "", "d": 1}, false], [{"a": 1, "b": 1, "c": 1}, false]
            ]),
        );
    }

    #[test]
    fn extra_members_ask_for_what_their_schema_requires() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "properties": {"a": {"optional": true}, "b": {"optional": true}},
                "additionalProperties": {"requires": "a"}
            }),
            &json!([[{}, true], [{"b": 1}, true], [{"x": 1}, false], [{"x": 1, "a": 1}, true]]),
        );
    }

    #[test]
    fn two_members_share_one_requires() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "properties": {"a": {"$ref": "#definitions~m"}, "b": {"$ref": "#definitions~m"}},
                "definitions": {"m": {"optional": true, "requires": {"properties": {"c": {}}}}}
            }),
            &json!([[{}, true], [{"a": 1}, false], [{"b": 1}, false], [{"a": 1, "b": 1, "c": 1}, true]]),
        );
    }

    #[test]
    fn a_name_required_twice_is_written_once() {
        let document = |base: &Value| -> Value {
            let member = json!({"extends": base, "optional": true, "requires": "b"});
            let document: Value = in_draft(2, &json!({"properties": {"a": member}}));
            generated(TargetDialect::Draft04, &document)
                .expect("written")
                .to_value()["dependencies"]
                .clone()
        };
        let expected: Value = document(&json!({}));
        let actual: Value = document(&json!({"optional": true, "requires": "b"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn requires_get_definitions_with_names_that_are_free() {
        let asking = json!({"optional": true, "requires": {"properties": {"z": {}}}});
        let document: Value = in_draft(
            2,
            &json!({
                "properties": {
                    "a": {"$ref": "#definitions~a"},
                    "b": {"$ref": "#definitions~b"},
                    "c": {"$ref": "#definitions~c"},
                },
                "definitions": {
                    "a": asking, "b": asking, "c": asking,
                    "requires": {}, "requires3": {},
                },
            }),
        );
        let expected: BTreeSet<&str> = [
            "a",
            "b",
            "c",
            "requires",
            "requires2",
            "requires3",
            "requires4",
            "requires5",
        ]
        .into();
        let written: Value = generated(TargetDialect::Draft04, &document)
            .expect("written")
            .to_value();
        let actual: BTreeSet<&str> = written["definitions"]
            .as_object()
            .expect("definitions")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_requires_follows_it() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({"properties": {
                "a": {"optional": true, "requires": {"properties": {"c": {"type": "integer"}}}},
                "b": {"optional": true, "extends": {"$ref": "#properties~a~requires"}},
                "d": {"optional": true, "extends": {"$ref": "#properties~a~requires~properties~c"}}
            }}),
            &json!([
                [{"a": 1}, false], [{"a": 1, "c": 1}, true], [{"b": {"c": ""}}, false],
                [{"b": {"c": 1}}, true], [{"d": ""}, false], [{"d": 1}, true]
            ]),
        );
    }

    #[test]
    fn a_requires_no_member_asks_keeps_its_target() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "requires": {"type": "integer"},
                "properties": {"a": {"$ref": "#requires"}}
            }),
            &json!([[{"a": 1}, true], [{"a": ""}, false], [{}, false]]),
        );
    }

    #[test]
    fn can_equal_makes_a_bound_exclusive() {
        assert_kept(
            &ALL,
            &TARGETS,
            &json!({"minimum": 1, "minimumCanEqual": false, "maximum": 3, "maximumCanEqual": true}),
            &json!([[1, false], [2, true], [3, true], [4, false]]),
        );
        assert_kept(
            &ALL,
            &TARGETS,
            &json!({"maximum": 3, "maximumCanEqual": false}),
            &json!([[-1, true], [3, false]]),
        );
    }

    #[test]
    fn max_decimal_is_a_divisor() {
        assert_kept(
            &[0, 1],
            &TARGETS[..4],
            &json!({"maxDecimal": 1}),
            &json!([[1, true], [1.5, true], [1.25, false], ["a", true]]),
        );
    }

    #[test]
    fn additional_properties_are_the_rest_of_a_tuple_too() {
        for extra in [
            json!({"type": "integer", "optional": true}),
            json!({"extends": {"type": "integer"}}),
            json!({"$ref": "#definitions~i"}),
        ] {
            assert_kept(
                &ALL,
                &TARGETS,
                &json!({
                    "type": ["array", "object"],
                    "items": [{"type": "string"}],
                    "additionalProperties": extra,
                    "definitions": {"i": {"type": "integer"}}
                }),
                &json!([
                    [["a", 1], true], [["a", "b"], false], [{"x": 1}, true], [{"x": ""}, false]
                ]),
            );
        }
    }

    #[test]
    fn a_negative_max_length_matches_no_string() {
        assert_kept(
            &ALL,
            &TARGETS,
            &json!({"maxLength": -1}),
            &json!([["", false], ["a", false], [1, true]]),
        );
    }

    #[test]
    fn repeated_values_of_the_older_drafts_are_written_once() {
        assert_kept(
            &[0, 1],
            &TARGETS[..4],
            &json!({
                "type": ["string", "string", {"type": "integer"}],
                "disallow": ["null", "null"],
                "enum": ["a", 1, 1.0]
            }),
            &json!([["a", true], [1, true], ["b", false], [null, false]]),
        );
    }

    #[test]
    fn keywords_of_later_drafts_say_nothing() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "required": true,
                "exclusiveMinimum": true,
                "minimum": 1,
                "patternProperties": {"^a": {"type": "integer"}},
                "dependencies": {"a": "b"},
                "allOf": [{"type": "object"}]
            }),
            &json!([[1, true], [{"a": ""}, true], ["a", true]]),
        );
    }

    #[test]
    fn a_cycle_of_refs_is_kept() {
        assert_kept(
            &ALL,
            &TARGETS[..4],
            &json!({
                "properties": {
                    "next": {"$ref": "#definitions~next"},
                    "v": {"type": "integer"}
                },
                "definitions": {"next": {"optional": true, "extends": {"$ref": "#"}}}
            }),
            &json!([
                [{"v": 1}, true], [{"v": 1, "next": {}}, false], [{"v": 1, "next": {"v": 2}}, true]
            ]),
        );
    }

    #[test]
    fn a_ref_by_an_id_keeps_its_uri() {
        assert_kept(
            &ALL,
            // Draft 7 cannot write a number that is an integer by its text in a schema with an id.
            &[
                TargetDialect::Draft202012,
                TargetDialect::Draft04,
                TargetDialect::Draft03,
            ],
            &json!({
                "id": "http://example.com/root",
                "properties": {
                    "a": {"$ref": "http://example.com/other#definitions~i"},
                    "b": {"$ref": "other"}
                },
                "definitions": {"o": {
                    "id": "http://example.com/other",
                    "type": "string",
                    "definitions": {"i": {"type": "integer", "optional": true}}
                }}
            }),
            &json!([
                [{"b": "x"}, true], [{}, false], [{"b": 1}, false], [{"a": "", "b": ""}, false],
                [{"a": 1, "b": ""}, true]
            ]),
        );
    }

    /// The errors of a draft 2 `document` for draft 2020-12, by keyword and place.
    fn lost(document: &Value) -> Vec<(String, String)> {
        generated(TargetDialect::Draft202012, document)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|error: ReverseCodeGenError| match error {
                ReverseCodeGenError::UnrepresentableKeyword {
                    keyword, pointer, ..
                } => (keyword, pointer),
                other => (other.to_string(), String::new()),
            })
            .collect()
    }

    const DRAFT2: &str = "http://json-schema.org/draft-02/schema#";

    #[test]
    fn a_ref_that_only_draft_3_would_resolve_is_an_error() {
        let document: Value = json!({
            "properties": {"a": {"optional": true, "$ref": "#/definitions/s"}},
            "definitions": {"s": {"type": "string"}}
        });
        let expected: Vec<usize> = vec![1; 6];
        let actual: Vec<usize> = (0..3)
            .flat_map(|draft: u8| {
                let document: Value = in_draft(draft, &document);
                [
                    generated(TargetDialect::Draft04, &document),
                    generated_member(TargetDialect::Draft202012, &document),
                ]
            })
            .map(|written| {
                written
                    .expect_err("errors")
                    .iter()
                    .filter(|error| error.to_string().contains("$ref \"#/definitions/s\" at"))
                    .count()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_that_names_nothing_in_draft_3_either_stays() {
        let document: Value = json!({"properties": {"a": {"$ref": "#definitions~s"}}});
        let expected: Vec<bool> = vec![false; 3];
        let actual: Vec<bool> = (0..3)
            .flat_map(|draft: u8| {
                let written: Value = generated(TargetDialect::Draft04, &in_draft(draft, &document))
                    .expect("generates")
                    .to_value();
                verdicts(&written, &[json!({"a": 1})])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_schema_below_that_names_its_draft_is_read_in_it() {
        let document: Value = json!({"properties": {"x": {
            "$schema": DRAFT2,
            "$id": "http://example.com/x",
            "properties": {"a": {}, "b": {"optional": true, "requires": "c"}}
        }}});
        let written: Value = generated(TargetDialect::Draft202012, &document)
            .expect("generates")
            .to_value();
        let expected: Vec<bool> = vec![true, false, false, true];
        let actual: Vec<bool> = verdicts(
            &written,
            &[
                json!({"x": {"a": 1}}),
                json!({"x": {}}),
                json!({"x": {"a": 1, "b": 1}}),
                json!({"x": {"a": 1, "b": 1, "c": 1}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// A schema parsed in draft 2, as a property of one that names no draft.
    fn below(document: &Value) -> JsonSchema {
        let parsed: Schema = Schema::try_from(document.to_string()).expect("schema");
        JsonSchema {
            properties: BTreeMap::from([("x".to_string(), parsed)])
                .into_iter()
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_schema_below_parsed_in_its_draft_is_read_in_it() {
        let schema: JsonSchema = below(&json!({
            "$schema": DRAFT2,
            "properties": {"a": {}, "b": {"optional": true, "requires": "c"}}
        }));
        let written: Value = SchemaGenerator::new(ReverseCodeGenSettings::default())
            .into_root_schema(schema)
            .expect("generates")
            .to_value();
        let expected: Vec<bool> = vec![true, false, false, true];
        let actual: Vec<bool> = verdicts(
            &written,
            &[
                json!({"x": {"a": 1}}),
                json!({"x": {}}),
                json!({"x": {"a": 1, "b": 1}}),
                json!({"x": {"a": 1, "b": 1, "c": 1}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_within_a_schema_below_without_an_id_is_lost() {
        let mut schema: JsonSchema = below(&json!({
            "$schema": DRAFT2,
            "properties": {"a": {"$ref": "#definitions/i"}},
            "definitions": {"i": {"type": "integer"}}
        }));
        let expected: Result<Vec<Lost>, Unread> = Ok(vec![("$ref", "/properties/a".to_string())]);
        let actual: Result<Vec<Lost>, Unread> = read_as_draft3(&mut schema, None);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_wrong_value_is_an_error() {
        let document: Value = json!({"$schema": DRAFT2, "properties": {"a": {"optional": "yes"}}});
        let expected: usize = 1;
        let actual: usize = lost(&document).len();
        assert_eq!(expected, actual);
    }

    /// Draft 3 refuses such an `id`, which drafts 0 to 2 ignore.
    #[test]
    fn an_id_that_is_no_string_is_dropped() {
        let document: Value = json!({
            "id": 5,
            "type": "object",
            "properties": {"id": {"id": {}, "type": "string"}}
        });
        let kept: Value = json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"]
        });
        for draft in 0..3 {
            let document: Value = in_draft(draft, &document);
            for target in [TargetDialect::Draft04, TargetDialect::Draft07] {
                let mut root: Value = kept.clone();
                root["$schema"] = json!(target.schema_uri());
                let expected: [Value; 2] = [root, kept.clone()];
                let actual: [Value; 2] = [
                    generated(target, &document).expect("generated").to_value(),
                    generated_member(target, &document)
                        .expect("generated")
                        .to_value()["properties"]["v"]
                        .take(),
                ];
                assert_eq!(expected, actual);
            }
        }
    }
}
