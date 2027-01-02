//! Reads a hand-written standalone schema in the draft its own `$schema` names.
//!
//! The model is 2020-12, and a standalone schema loses its `$schema` when it is inlined (see
//! [`super::SchemaGenerator::inline_subschema`]). Left in its own draft's shape, its keywords
//! would be read again in 2020-12 (or, through the converter, in the target's draft): an array
//! `items` of draft 7 would become a 2020-12 `items` that holds one schema, and a 2019-09
//! `$dynamicAnchor` (not a keyword there) would become a live anchor. So before it is inlined,
//! such a schema is rewritten into the 2020-12 schema that reads as its own draft does:
//!
//! - a keyword its own draft does not define, but another draft does, is dropped: it is an
//!   unknown keyword there, so it never changes a verdict (`$defs` and `definitions` are
//!   kept, since refs may point into them);
//! - in a draft that ignores the siblings of `$ref` (4, 6 and 7), every sibling of a `$ref`
//!   that the draft or 2020-12 defines is dropped, except `definitions` and `$defs`;
//! - an array `items` becomes `prefixItems` and its `additionalItems` becomes `items`; an
//!   `additionalItems` beside a single `items` (or none) has no effect and is dropped;
//! - in draft 4 to 7, `dependencies` becomes `dependentRequired` (its array entries) and
//!   `dependentSchemas` (its schema entries);
//! - in draft 3, its own forms (`extends`, `disallow`, a `type` of schemas, `divisibleBy`) become
//!   draft 4's keywords, once the draft 4 keywords it does not define are dropped;
//! - in draft 3 and 4, a string `id` becomes `$id`, and a `$id` is dropped (it is not a keyword there).
//!
//! A dropped location that a ref still names is moved into the `$defs` of its schema resource
//! instead (and read in the same draft), so the ref keeps naming the schema it named. Every ref to
//! a moved location is rewritten to its new place: a fragment-only ref against its own schema
//! resource (a nested `$id` starts one), and a ref with a URI part against the resource of the
//! standalone it resolves to; a JSON Pointer that crosses into a nested resource continues in that
//! resource. A dropped value can hold resources (nested `$id`s) and anchors of its own: a ref that
//! names one, by URI, by anchor, or by a pointer that crosses such a nested `$id`, moves the
//! outermost resource root of that value that holds it (else the anchored subschema) into `$defs`
//! whole, `$id` included, so the rest of the ref still resolves in that resource. A ref that names
//! no schema of the standalone is left as written, and one to a dropped location that holds no
//! schema is a [`ReverseCodeGenError::UnrepresentableKeyword`].
//!
//! A standalone without `$schema`, or under one this crate does not know, is read in the target's
//! draft, and the model holds most of it as written: the converter writes the model's keywords
//! back in that draft, and the model's 2020-12 dialect reads `dependencies`, `definitions` and
//! (once [`super::SchemaGenerator::inline_subschema`] spells it `$id`) draft 4's `id` as the
//! target does. The array form of `items` is the exception:
//! 2020-12 gives `items` one schema, so [`read_array_items_in_target_draft`] rewrites only that
//! form (and its `additionalItems`) into `prefixItems` / `items`, by the same walk, and its refs
//! follow. The converter writes them back as array `items` / `additionalItems`. A keyword
//! 2020-12 defines and the target's draft does not ([`INERT_KEYWORDS`]: `prefixItems` below
//! 2020-12, `dependentRequired` and `dependentSchemas` below 2019-09, `const` and `$id` in draft 4,
//! and `$anchor` below 2019-09, but only in an unknown keyword a ref enters)
//! is unknown there, so before anything else reads the standalone, [`hold_inert_keywords`] renames
//! it, by the same walk, to a key under [`INERT_PREFIX`] that no draft defines: the model ignores
//! it, as the standalone does, and the converter writes it back as the keyword it was. The same
//! walk drops what a `$ref` hides in drafts 4, 6 and 7, as for a standalone that names its draft,
//! but only a sibling that asserts: annotations and identifiers stay as written.
//!
//! A subschema with a `$schema` of its own is left as written, and nothing inside it is read here:
//! it follows the rules of embedded resources. Only the keyword that names it is the enclosing
//! draft's (2020-12 core §9.3), so in draft 4 its `id` becomes `$id`, as the `id` of a standalone
//! draft-4 resource does. Neither is a schema held under a key no draft defines, except that the two
//! walks in the target's draft enter the unknown keywords a ref resolves into
//! ([`follow_refs`]). The draft-level rules that are not keywords (draft-4 integers, asserted
//! `format` and content keywords) are not converted, as the converter does not convert them either.

use super::dialect::{Source, asserts_nothing, defines, entered_data};
use super::error::ReverseCodeGenError;
use super::ref_tails::is_kept;
use super::resource_uri::{
    self, Placed, depth_of_chains, depth_within, place, placeholder_bases, uri_texts,
};
use super::settings::TargetDialect;
use super::unknown_keywords::{data_schema_depth, is_opaque, tokens_of, value_at_mut};
use super::{REFERENCE_KEYWORDS, escape_pointer_token, is_provisional_ref, same_document_pointer};
use crate::json_pointer::{decode_token, fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::draft3;
use crate::json_schema::registry::{
    COULD_NOT_RETRIEVE, INSTANCE_KEYWORDS, has_id_in_effect, is_schema_content,
    names_schema_container,
};
use crate::json_schema::{
    Dialect, ExclusiveBounds, JsonSchema, JsonSchemaSettings, RefSiblings, Registry, RegistryError,
    RegistryErrors, Schema, SpecVersion, SubschemaPosition, embedded_spec_version,
    normalize_raw_bounds,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::{Bound, Range};
use std::rc::Rc;

/// The prefix of the key under which the model holds a keyword of a standalone read in a draft
/// 4-7 or 2019-09 target that the target's draft does not define, while 2020-12 does: an unknown
/// keyword there, so it must not assert in the 2020-12 model either. No draft defines a key with
/// this prefix, so the model ignores it; the converter writes it back as the keyword it was, word
/// for word, and the refs into it follow (see [`super::ref_tails`]). Only a key that names such a
/// keyword ([`inert_original`]) is reserved: a standalone that holds one is an
/// [`ReverseCodeGenError::InvalidSchema`] ([`hold_inert_keywords`]). Any other key with the
/// prefix (`json-schema-rs:inert:type`) is a plain unknown keyword. Printable, so the model stays
/// storable anywhere JSON is (a NUL is not, in Postgres `jsonb`).
pub(super) const INERT_PREFIX: &str = "json-schema-rs:inert:";

/// The keywords [`hold_inert_keywords`] renames on a target whose draft does not define them
/// ([`is_inert_keyword`]): those of 2020-12 the converter would otherwise write in the target's
/// own form (array `items`, `dependencies`, a one-value `enum`), which asserts, and the identifiers
/// it would write as the target's own (`$id` as draft 4's `id`, `$anchor` as a fragment of either).
/// An `$anchor` is held only in an unknown keyword a ref enters: elsewhere
/// [`super::drop_inert_anchors`] drops it. The converter reports every other keyword that asserts and
/// the target lacks.
const INERT_KEYWORDS: [&str; 6] = [
    "$anchor",
    "$id",
    "const",
    "dependentRequired",
    "dependentSchemas",
    "prefixItems",
];

/// Whether the model holds `keyword` inert for `target`: its draft does not define it.
pub(super) fn is_inert_keyword(target: TargetDialect, keyword: &str) -> bool {
    INERT_KEYWORDS.contains(&keyword) && holds_inert_keywords(target) && !defines(target, keyword)
}

/// The key under which the model holds the inert `keyword`.
pub(super) fn inert_key(keyword: &str) -> String {
    format!("{INERT_PREFIX}{keyword}")
}

/// The keyword the model holds inert for `target` under `key`, if `key` holds one.
pub(super) fn inert_original(target: TargetDialect, key: &str) -> Option<&str> {
    key.strip_prefix(INERT_PREFIX)
        .filter(|keyword: &&str| is_inert_keyword(target, keyword))
}

/// Whether `map`, a value of the model inside an unknown keyword a ref enters, is a schema by its
/// content: it holds a keyword of `dialect`, or one the model holds inert for `target`.
pub(super) fn is_model_schema_content(
    target: TargetDialect,
    map: &Map<String, Value>,
    dialect: Dialect,
) -> bool {
    is_schema_content(map, dialect)
        || map
            .keys()
            .any(|key: &String| inert_original(target, key).is_some())
}

/// Whether the model holds keywords inert for `target` and its conversion writes them back:
/// the drafts below 2020-12 the converter writes (draft 4-7 and 2019-09).
fn holds_inert_keywords(target: TargetDialect) -> bool {
    matches!(
        target,
        TargetDialect::Draft04
            | TargetDialect::Draft06
            | TargetDialect::Draft07
            | TargetDialect::Draft201909
    )
}

/// Where a location of the standalone schema went.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Moved {
    /// To this JSON Pointer, relative to the same schema resource.
    To(String),
    /// Nowhere: its keyword was dropped.
    Dropped,
}

/// What [`convert`] rewrites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rewrite {
    /// Every keyword, into the 2020-12 schema that reads as the standalone's own draft does.
    OwnDraft,
    /// Only the array form of `items` and its `additionalItems`, the one shape of the target's
    /// draft the model would read differently. The rest of the schema stays in the target's
    /// draft, so its subschemas are found by the target's table as well as the model's.
    ArrayItems,
    /// Only what the target's draft ignores and the model would read: each of
    /// [`INERT_KEYWORDS`] the draft does not define becomes its [`inert_key`], and what a `$ref`
    /// hides ([`is_dropped_beside_ref`]) or a `$schema` that switches nothing
    /// ([`names_another_draft`]) is dropped. Subschemas are found as for
    /// [`Rewrite::ArrayItems`].
    Inert,
}

/// How [`convert`] reads and rewrites a standalone.
#[derive(Clone, Copy)]
struct Pass {
    /// The draft it is read in.
    dialect: Dialect,
    rewrite: Rewrite,
    target: TargetDialect,
}

/// When a conversion that knows every lift from the start would walk something. Of several
/// resources or anchors with one name, the first is the one named.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Order {
    /// Even for the standalone and then for each round of what its refs enter, and one more for
    /// what is lifted out of those.
    turn: usize,
    /// How many lifts it is inside. The lifts of one turn are walked in the order they are queued,
    /// so those inside another come after all that are not.
    depth: usize,
    /// Those lifts, the outermost first: the [`DroppedKeyword::index`] of each, and its location as
    /// written.
    lifts: Vec<(usize, Rc<str>)>,
}

impl Order {
    /// The order of the lift of `location` out of the keyword dropped here at `index`.
    fn lifted(&self, index: usize, location: &str) -> Rc<Self> {
        let mut lifts: Vec<(usize, Rc<str>)> = self.lifts.clone();
        lifts.push((index, Rc::from(location)));
        Rc::new(Order {
            turn: self.turn | 1,
            depth: lifts.len(),
            lifts,
        })
    }
}

/// One schema resource of the standalone (the standalone itself, or a nested `$id`).
struct Unit {
    /// JSON Pointer of its root in the standalone as written.
    written: String,
    /// JSON Pointer of its root in the converted standalone (empty for a dropped one).
    converted: String,
    /// The resource it is embedded in.
    parent: Option<usize>,
    /// When it was found. Those of one walk are in the order they were found.
    order: Rc<Order>,
    /// Its `$id` (draft-04 `id`), when it is a resource.
    id: Option<String>,
    /// The old place (relative to this resource) of every location recorded, and the new one.
    moves: BTreeMap<String, Moved>,
    /// The resources embedded in it, by the old place of their root.
    resources: BTreeMap<String, usize>,
    /// For a resource inside a dropped value: what a ref naming it lifts.
    dropped: Option<Hidden>,
    /// The plain-name anchors it declares inside dropped values, each with where it is declared
    /// and what a ref naming it lifts.
    anchors: BTreeMap<String, Vec<(String, Hidden)>>,
    /// Whether an identifier it holds was spelled for the model ([`spell_model_id`],
    /// [`spell_entered_id`]), or a `$schema` its draft ignores was dropped.
    respelled: bool,
}

/// What a ref to something inside a dropped value lifts.
#[derive(Clone)]
struct Hidden {
    /// The JSON Pointer as written of the outermost resource root of the dropped value that holds
    /// it, or of the anchored subschema when there is none.
    lift: String,
    /// When it was found.
    order: Rc<Order>,
    /// The length of the location as written of the dropped keyword.
    keyword: usize,
}

impl Unit {
    /// Whether the conversion changed this resource: a location moved or was dropped, or an
    /// identifier was respelled or a `$schema` dropped ([`Self::respelled`]).
    fn changed(&self) -> bool {
        self.respelled
            || self
                .moves
                .iter()
                .any(|(old, moved): (&String, &Moved)| *moved != Moved::To(old.clone()))
    }

    fn new(written: String, converted: String, parent: Option<usize>, id: Option<String>) -> Self {
        Unit {
            written,
            converted,
            parent,
            order: Rc::default(),
            id,
            moves: BTreeMap::new(),
            resources: BTreeMap::new(),
            dropped: None,
            anchors: BTreeMap::new(),
            respelled: false,
        }
    }
}

/// One schema object still to convert.
struct Node<'a> {
    value: &'a mut Value,
    /// Its JSON Pointer before conversion, relative to its schema resource.
    old: String,
    /// Its JSON Pointer after conversion, relative to its schema resource.
    new: String,
    /// Its JSON Pointer in the standalone as written.
    written: String,
    /// Its JSON Pointer in the converted standalone.
    converted: String,
    /// Index of its schema resource.
    unit: usize,
    region: Region,
    within: Within,
}

/// What a [`Node`] or an [`Enterable`] lies in, beside its [`Region`].
#[derive(Clone, Copy, Default)]
struct Within {
    /// In a value a ref makes a schema inside a data keyword. The converter leaves data as written,
    /// so no keyword is renamed there: only its refs are followed.
    data: bool,
    /// At or below a keyword that holds instances ([`INSTANCE_KEYWORDS`]), or an entry with such a
    /// name of an unknown keyword or of data. An identifier in data there is part of the instance,
    /// so it stays as written; in other data it is spelled for the model ([`spell_model_id`]).
    instance: bool,
    /// The length of the location in the converted standalone of the innermost `$defs` that holds it
    /// and that the target does not know, or that a schema of an unknown keyword was moved into, if
    /// any: the validator checks nothing there but what a ref names.
    unchecked: Option<usize>,
    /// Below a keyword other than `$defs` that the model defines and the target does not
    /// (`unevaluatedProperties` before 2019-09), which [`Rewrite::Inert`] walks: the validator
    /// checks nothing there either.
    ignored: bool,
}

impl Within {
    /// What the value of `key`, a keyword of no schema or an entry of its value, lies in.
    fn at(self, key: &str) -> Self {
        Within {
            instance: self.instance
                || INSTANCE_KEYWORDS.contains(&key.strip_prefix(INERT_PREFIX).unwrap_or(key)),
            ..self
        }
    }
}

/// Where a [`Node`] lies. [`Rewrite::OwnDraft`] enters no unknown keyword.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Region {
    /// Outside every unknown keyword.
    Document,
    /// A schema inside an unknown keyword a ref enters, or in a value a ref makes one inside a data
    /// keyword.
    Entered,
    /// A value inside an unknown keyword a ref enters: a schema when its content says so
    /// ([`is_model_schema_content`]), else a container of such values.
    Unclassified,
}

/// What [`walk`] found.
#[derive(Default)]
struct Walked {
    units: Vec<Unit>,
    /// The order of this walk.
    order: Rc<Order>,
    /// How many dropped keywords were found.
    dropped: usize,
    lifts: VecDeque<Lift>,
    /// The value of each dropped keyword, by its location as written.
    drops: BTreeMap<String, DroppedKeyword>,
    refs: Vec<Found>,
    /// Which of `refs` each walk found, by the location as written it started from.
    found: BTreeMap<String, Vec<Range<usize>>>,
    /// The names of the anchors found in dropped values since the last look.
    new_anchors: Vec<String>,
    /// The keywords a ref may enter (none for [`Rewrite::OwnDraft`]).
    enterable: Vec<Enterable>,
    /// The location as written of each schema object walked in data, which several refs may reach.
    seen_in_data: HashSet<String>,
    entered: Entered,
}

/// The keywords [`enter`] walked, by location in the converted standalone.
#[derive(Default)]
struct Entered {
    /// The location of each keyword's value, with its location as written.
    keywords: BTreeMap<String, String>,
    /// The location of the value of each data keyword, and the JSON Pointer below it a ref names,
    /// with the location of what that ref makes a schema.
    data: BTreeMap<(String, String), String>,
    /// The location of the value of each opaque keyword ([`is_opaque`]), entered or not.
    opaque: BTreeSet<String>,
}

impl Entered {
    /// The location of the innermost keyword value that holds `location`, if any.
    fn holder(&self, location: &str) -> Option<&str> {
        if self.keywords.is_empty() {
            return None;
        }
        ancestors(location)
            .chain([location])
            .rev()
            .find_map(|outer: &str| Some(self.keywords.get_key_value(outer)?.0.as_str()))
    }

    /// What a ref that names `location` reads, when its own tokens start past `start`, the length
    /// of the location of the resource it names: the keyword that holds each value it makes
    /// readable, with the location of that value. `opened` are the opaque keywords earlier refs
    /// passed through, whose keywords are not listed again.
    fn read_by(
        &self,
        location: &str,
        start: usize,
        opened: &mut HashSet<String>,
    ) -> Vec<(String, String)> {
        let mut read: Vec<(String, String)> = Vec::new();
        if self.keywords.is_empty() {
            return read;
        }
        for at in ancestors(location)
            .chain([location])
            .filter(|at: &&str| at.len() > start)
        {
            if self.opaque.contains(at) {
                if !opened.insert(at.to_string()) {
                    continue;
                }
                let below: String = format!("{at}/");
                read.extend(
                    starting_with(&self.keywords, &below)
                        .into_iter()
                        .filter(|keyword: &String| !self.is_data(keyword))
                        .map(|keyword: String| (keyword.clone(), keyword)),
                );
            } else if self.is_data(at) {
                let named: (String, String) = (at.to_string(), location[at.len()..].to_string());
                if let Some(value) = self.data.get(&named) {
                    read.push((named.0, value.clone()));
                }
            } else if self.keywords.contains_key(at) {
                read.push((at.to_string(), at.to_string()));
            }
        }
        read
    }

    /// Whether the value at `keyword` is a data keyword's.
    fn is_data(&self, keyword: &str) -> bool {
        self.data
            .range((keyword.to_string(), String::new())..)
            .next()
            .is_some_and(|((data, _), _)| data == keyword)
    }
}

/// A keyword outside every entered value whose value only a ref makes a schema, or a data keyword
/// anywhere: the locations of its value, as in [`Node`].
#[derive(Clone)]
struct Enterable {
    old: String,
    new: String,
    written: String,
    converted: String,
    unit: usize,
    /// Whether it is a data keyword, of which a ref makes only the value it leads to a schema
    /// ([`data_schema_depth`]). A ref into an unknown keyword enters its whole value.
    data: bool,
    /// The JSON Pointer below a data keyword's value of the value a ref names, empty before one
    /// does.
    named: String,
    /// Whether it is an opaque keyword ([`is_opaque`]), walked already: a ref into it enters every
    /// unknown keyword below it.
    opaque: bool,
    within: Within,
}

impl Enterable {
    /// This data keyword, entered by a ref that names the value `rest` (a JSON Pointer) below its
    /// own.
    fn at(&self, rest: &str) -> Self {
        Enterable {
            named: rest.to_string(),
            ..self.clone()
        }
    }

    /// The keyword.
    fn name(&self) -> String {
        tokens_of(&self.converted).pop().unwrap_or_default()
    }

    /// The JSON Pointer, below its value `value`, of what the ref that names [`Self::named`] makes
    /// a schema in `pass`.
    fn entered(&self, value: &Value, pass: Pass) -> &str {
        let depth: usize = data_schema_depth(
            &self.name(),
            value,
            &tokens_of(&self.named),
            |object: &Map<String, Value>| has_id_in_effect(object, pass.dialect),
        );
        self.named
            .match_indices('/')
            .nth(depth)
            .map_or(self.named.as_str(), |(end, _): (usize, &str)| {
                &self.named[..end]
            })
    }
}

/// The value of a dropped keyword.
struct DroppedKeyword {
    unit: usize,
    /// The keyword's JSON Pointer before conversion, relative to its schema resource.
    old: String,
    /// When it was found, and how many dropped keywords were found before it.
    order: Rc<Order>,
    index: usize,
    /// Whether the validator checks nothing of it but what a ref names: its draft does not know it,
    /// or its schema lies in a `$defs` the target does not know ([`Within::unchecked`]).
    unchecked: bool,
    value: Value,
}

/// A dropped subschema a ref names, to move into the `$defs` of its schema resource.
struct Lift {
    unit: usize,
    /// Its JSON Pointer before conversion, relative to its schema resource.
    old: String,
    /// Its JSON Pointer in the standalone as written.
    written: String,
    order: Rc<Order>,
    /// [`DroppedKeyword::unchecked`] of the keyword that held it.
    unchecked: bool,
    /// The subschema, as written.
    value: Value,
}

/// A ref found in the converted standalone.
struct Found {
    /// JSON Pointer of the schema object that holds it, in the converted standalone.
    at: String,
    keyword: &'static str,
    unit: usize,
    reference: String,
    /// [`Within::unchecked`] of the object that holds it.
    unchecked: Option<usize>,
}

/// What [`convert_object`] did to one schema object's keywords.
#[derive(Default)]
struct Changes {
    /// Each keyword renamed (to its new name) or dropped (to `None`).
    renamed: BTreeMap<String, Option<String>>,
    /// Locations below a keyword that moved on their own (relative to the object): the
    /// `dependencies` entries that became `dependentRequired` entries.
    entries: Vec<(String, String)>,
    /// Each dropped keyword and its value.
    dropped: Vec<(String, Value)>,
}

/// Rewrites `schema` into the 2020-12 shape that reads as its own `$schema` says, and drops that
/// `$schema`, when it names a draft this crate knows and `schema` is not a schema resource (a
/// resource keeps its `$schema` and is embedded whole, its draft-4 `id` moved into the model's
/// `$id`). Otherwise `schema` is left as it is.
///
/// Returns an [`ReverseCodeGenError::UnrepresentableKeyword`] for each ref to a dropped
/// location that holds no schema, its pointer relative to `schema`, written for `target`, and an
/// [`ReverseCodeGenError::InvalidSchema`] when the rewritten schema does not convert into the
/// model.
pub(super) fn read_in_own_draft(
    schema: &mut JsonSchema,
    target: TargetDialect,
) -> Vec<ReverseCodeGenError> {
    let Some(source) = schema
        .schema
        .as_deref()
        .and_then(SpecVersion::from_schema_uri)
    else {
        return Vec::new();
    };
    let dialect: Dialect = Dialect::for_spec_version(source);
    // A schema its draft's id keyword (draft-04 `id`) names a resource is left as written,
    // except for that keyword: the enclosing document's draft names an embedded resource
    // (2020-12 core §9.3), and the model's is `$id`.
    if schema
        .id_in(dialect)
        .is_some_and(resource_uri::starts_resource)
    {
        if dialect.id_keyword() == "id"
            && let Some(Value::String(id)) = schema.extensions.remove("id")
        {
            schema.id = Some(id);
        }
        return Vec::new();
    }
    convert_from_draft(schema, dialect, target)
}

/// Rewrites `schema`, read as `dialect`, into the model, without its `$schema`.
pub(super) fn convert_from_draft(
    schema: &mut JsonSchema,
    dialect: Dialect,
    target: TargetDialect,
) -> Vec<ReverseCodeGenError> {
    let mut original: Value = match crate::json_schema::to_value_unchecked(&*schema) {
        Ok(value) => value,
        Err(error) => return vec![invalid_schema(schema, error.to_string())],
    };
    if let Value::Object(object) = &mut original {
        object.remove("$schema");
    }
    rewrite(schema, &original, dialect, Rewrite::OwnDraft, target)
}

/// Rewrites the array form of `items` of `schema`, a standalone read in the `target`'s draft
/// (without `$schema`, or under one this crate does not know), into the model's form, at any
/// depth outside the embedded resources with a `$schema` of their own, inside the unknown keywords
/// a ref enters too: an array `items` becomes `prefixItems` and its `additionalItems` becomes
/// `items`, and every ref to what moved follows it. 2020-12 gives `items` one schema, so the model
/// would read the array as no schema at all, while the document the converter writes from
/// `prefixItems` reads it as the target does. A `prefixItems` written in the standalone is
/// no longer there: [`hold_inert_keywords`] renamed it first. On targets whose `items` is
/// 2020-12's (2020-12, `OpenAPI` 3.0 and 3.1), `schema` is left as it is.
///
/// Returns an [`ReverseCodeGenError::InvalidSchema`] when the rewritten schema does not convert
/// into the model.
pub(super) fn read_array_items_in_target_draft(
    schema: &mut JsonSchema,
    target: TargetDialect,
) -> Vec<ReverseCodeGenError> {
    // Draft 4 reads `items` as draft 6 does, and `inline_subschema` has already spelled its
    // `id` as the model's `$id`, which draft 6's table reads as the identifier.
    let dialect: Dialect = match target.spec_version() {
        Some(SpecVersion::Draft04 | SpecVersion::Draft06) => {
            Dialect::for_spec_version(SpecVersion::Draft06)
        }
        Some(version @ (SpecVersion::Draft07 | SpecVersion::Draft201909)) => {
            Dialect::for_spec_version(version)
        }
        _ => return Vec::new(),
    };
    let original: Value = match crate::json_schema::to_value_unchecked(&*schema) {
        Ok(value) => value,
        Err(error) => return vec![invalid_schema(schema, error.to_string())],
    };
    if !holds_array_items(&original) {
        return Vec::new();
    }
    rewrite(schema, &original, dialect, Rewrite::ArrayItems, target)
}

/// Whether any object in `value`, at any depth, holds an array `items`: a cheap check that
/// spares the walk of a schema with nothing to rewrite.
fn holds_array_items(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            object.get("items").is_some_and(Value::is_array)
                || object.values().any(holds_array_items)
        }
        Value::Array(values) => values.iter().any(holds_array_items),
        _ => false,
    }
}

/// Holds inert each keyword of `schema`, a standalone on a draft 4-7 or 2019-09 `target`, that
/// the target's draft does not define while 2020-12 does ([`INERT_KEYWORDS`]), when
/// `in_target_draft` (it has no `$schema`, or one this crate does not know): each is renamed to
/// its [`inert_key`] at any depth outside the embedded resources with a `$schema` of their own,
/// inside the unknown keywords a ref enters too, and every ref to what moved follows it. The
/// standalone ignores it as an unknown keyword, so the 2020-12 model must not read it either; the
/// converter writes it back word for word. Runs before anything else reads the standalone, since
/// every later walk reads it by the model's table, which would take the keyword's value for
/// subschemas. The same walk drops each keyword a `$ref` hides on a draft 4-7 `target`
/// ([`is_dropped_beside_ref`]).
///
/// Returns an [`ReverseCodeGenError::InvalidSchema`] when `schema` holds the [`inert_key`] of such
/// a keyword anywhere (with or without `$schema`): the converter would write it back as the
/// keyword. Nothing is renamed then. Also one when the rewritten schema does not
/// convert into the model.
pub(super) fn hold_inert_keywords(
    schema: &mut JsonSchema,
    target: TargetDialect,
    in_target_draft: bool,
) -> Vec<ReverseCodeGenError> {
    if !holds_inert_keywords(target) {
        return Vec::new();
    }
    // Read in the target's own draft: draft 4's `id` names its resources here, before
    // `inline_subschema` spells it `$id` (see `named_resource`).
    let Some(version) = target.spec_version() else {
        return Vec::new();
    };
    let original: Value = match crate::json_schema::to_value_unchecked(&*schema) {
        Ok(value) => value,
        Err(error) => return vec![invalid_schema(schema, error.to_string())],
    };
    let dialect: Dialect = Dialect::for_spec_version(version);
    let (reserved, inert): (Option<String>, bool) = scan_for_inert(&original, target, dialect);
    if let Some(key) = reserved {
        return vec![ReverseCodeGenError::InvalidSchema {
            json: original.to_string(),
            reason: format!(
                "the key {key:?} is reserved: the model holds a keyword the target ignores \
                 under {INERT_PREFIX:?} and its name"
            ),
        }];
    }
    if !in_target_draft || !inert {
        return Vec::new();
    }
    rewrite(schema, &original, dialect, Rewrite::Inert, target)
}

/// The first reserved key ([`inert_original`]) of any object in `value`, at any depth, and
/// whether any holds a keyword inert for `target`, one a `$ref` hides in its `dialect`, an
/// identifier the model reads otherwise or the draft allows nowhere, or a `$schema` the walk may drop
/// ([`names_another_draft`]): a cheap check that spares the walk of a schema with nothing to
/// rewrite.
fn scan_for_inert(
    value: &Value,
    target: TargetDialect,
    dialect: Dialect,
) -> (Option<String>, bool) {
    let model: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    let mut inert: bool = false;
    let mut stack: Vec<&Value> = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(object) => {
                let hides: bool = hides_ref_siblings(object, dialect);
                inert |= misspells_model_id(object, dialect)
                    || misplaces_id(object, dialect)
                    || names_another_draft(object, target);
                for (key, child) in object {
                    if inert_original(target, key).is_some() {
                        return (Some(key.clone()), inert);
                    }
                    inert |= is_inert_keyword(target, key)
                        || (hides && is_dropped_beside_ref(key, dialect, model));
                    stack.push(child);
                }
            }
            Value::Array(values) => stack.extend(values),
            _ => {}
        }
    }
    (None, inert)
}

/// Replaces `schema` with `original` (its JSON) rewritten as `rewrite` says, read as `dialect`,
/// with its refs following what moved. Nothing changes when nothing moved.
fn rewrite(
    schema: &mut JsonSchema,
    original: &Value,
    dialect: Dialect,
    rewrite: Rewrite,
    target: TargetDialect,
) -> Vec<ReverseCodeGenError> {
    let pass: Pass = Pass {
        dialect,
        rewrite,
        target,
    };
    // A conversion finds every dropped subschema a ref names, through the ones it lifts, but
    // where each belongs in `$defs` depends on all of them (one may hold another found before
    // it), so the one that writes the result starts with the whole set.
    let mut lifted: BTreeSet<String> = BTreeSet::new();
    let (mut value, walked): (Value, Walked) = loop {
        let mut value: Value = original.clone();
        let known: usize = lifted.len();
        let walked: Walked = convert(&mut value, original, pass, &mut lifted);
        if rewrite != Rewrite::OwnDraft && !walked.units.iter().any(Unit::changed) {
            return Vec::new();
        }
        if lifted.len() == known {
            break (value, walked);
        }
    };
    let mut errors: Vec<ReverseCodeGenError> =
        rewrite_refs(&mut value, original, &walked, &lifted, pass);
    errors.extend(
        dropped_dangling_refs(original, &walked, &lifted, dialect)
            .into_iter()
            .map(|reason: String| invalid_schema(schema, reason)),
    );
    match serde_json::from_value::<JsonSchema>(value) {
        Ok(converted) => {
            *schema = JsonSchema {
                dialect_settings: schema.dialect_settings,
                openapi: schema.openapi.take(),
                ..converted
            };
        }
        Err(error) => errors.push(invalid_schema(schema, error.to_string())),
    }
    errors
}

/// Why each `$ref` of `original` (read as `dialect`) that names nothing does so, when the
/// conversion dropped the keyword that holds it: the validator rejects every instance for such a
/// ref, which the result would not. A ref the generator still has to place is none, nor is one to
/// another document, which is not loaded here.
fn dropped_dangling_refs(
    original: &Value,
    walked: &Walked,
    lifted: &BTreeSet<String>,
    dialect: Dialect,
) -> Vec<String> {
    let holds_ref = |keyword: &DroppedKeyword| -> bool {
        let mut stack: Vec<&Value> = vec![&keyword.value];
        while let Some(value) = stack.pop() {
            match value {
                Value::Object(object) if object.contains_key("$ref") => return true,
                Value::Object(object) => stack.extend(object.values()),
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        false
    };
    if !walked.drops.values().any(holds_ref) {
        return Vec::new();
    }
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(dialect.spec_version)
        .build();
    // What the draft cannot read at all has no verdict to keep.
    let Ok(schema) = Schema::new_from_serde_value(original, &settings) else {
        return Vec::new();
    };
    Registry::builder()
        .settings(settings)
        .build(&schema)
        .err()
        .into_iter()
        .flat_map(RegistryErrors::into_vec)
        .filter(|error: &RegistryError| {
            let (Some(reference), Some(location)) = (error.ref_str(), error.ref_location()) else {
                return false;
            };
            !is_provisional_ref(reference)
                && !matches!(error, RegistryError::UnresolvableRef { reason, .. }
                    if reason.starts_with(COULD_NOT_RETRIEVE))
                && ancestors(location)
                    .chain([location])
                    .rev()
                    .find(|at: &&str| lifted.contains(*at) || walked.drops.contains_key(*at))
                    .is_some_and(|at: &str| !lifted.contains(at))
        })
        .map(|error: RegistryError| error.to_string())
        .collect()
}

/// The error for a standalone `schema` that does not convert into the model.
pub(super) fn invalid_schema(schema: &JsonSchema, reason: String) -> ReverseCodeGenError {
    ReverseCodeGenError::InvalidSchema {
        json: crate::json_schema::to_value_unchecked(schema)
            .map_or_else(|_| String::new(), |json: Value| json.to_string()),
        reason,
    }
}

/// Converts every schema object of `root` (`original` before conversion) as `pass` says, moving
/// each dropped subschema at a `lifted` location (JSON Pointer as written) into the `$defs` of its
/// schema resource, and returns what it found: each schema resource with where its locations went,
/// every ref, and what they enter.
/// Adds to `lifted` each other dropped subschema a ref names.
fn convert(
    root: &mut Value,
    original: &Value,
    pass: Pass,
    lifted: &mut BTreeSet<String>,
) -> Walked {
    let id: Option<String> = root
        .as_object()
        .and_then(|object: &Map<String, Value>| named_resource(object, pass));
    let mut walked: Walked = Walked {
        units: vec![Unit::new(String::new(), String::new(), None, id)],
        ..Walked::default()
    };
    let top: Node<'_> = Node {
        value: root,
        old: String::new(),
        new: String::new(),
        written: String::new(),
        converted: String::new(),
        unit: 0,
        region: Region::Document,
        within: Within::default(),
    };
    walk(top, true, pass, lifted, &mut walked);
    place_lifts(root, pass, lifted, &mut walked);
    follow_refs(root, original, pass, lifted, &mut walked);
    if pass.rewrite == Rewrite::OwnDraft {
        // Only the walk knows which `$defs` it moved an unchecked schema into.
        let unchecked: HashMap<String, usize> = std::mem::take(&mut walked.refs)
            .into_iter()
            .filter_map(|found: Found| Some((found.at, found.unchecked?)))
            .collect();
        walked.refs = find_refs(root, &walked.units, pass, &unchecked);
    }
    walked
}

/// Walks what the refs of `root` (`original` before conversion) make schemas, and what those refs
/// name in turn.
///
/// Outside [`Rewrite::OwnDraft`] that is, as the registry reads it (see
/// [`super::unknown_keywords`]), the value of each unknown keyword a ref resolves into, those held
/// inert included, and each value a ref makes a schema inside a data keyword
/// ([`data_schema_depth`]), where no keyword is renamed.
/// Once no ref enters more, each dropped subschema a ref names is added to `lifted` and lifted.
///
/// Each ref is resolved to the one location it names, as the converter, which writes back what is
/// renamed here, does with the refs of the result. A ref that led here through a keyword may name a
/// lifted schema in the result, or be dropped itself, so [`rewrite_refs`] puts back what no ref of
/// the result enters.
fn follow_refs(
    root: &mut Value,
    original: &Value,
    pass: Pass,
    lifted: &mut BTreeSet<String>,
    walked: &mut Walked,
) {
    if walked.enterable.is_empty() && walked.drops.is_empty() {
        return;
    }
    let enters: bool = pass.rewrite != Rewrite::OwnDraft;
    let mut resources: Resources = Resources::new(depth_within([original]));
    let mut pending: Pending = Pending::default();
    // The opaque keywords all lie outside every entered value, so they come in the first round,
    // before any location is named, or with what a later round lifts out of an entered value.
    // Each keyword and each location a ref names (both as written) meet once, whichever is found
    // first, so the work is linear in the refs' tokens and in what is entered.
    let mut waiting: BTreeMap<String, Enterable> = BTreeMap::new();
    // Each named location, with the length of the part its ref starts from (its resource's own
    // location): a ref passes only through what lies past it.
    let mut named: BTreeSet<(String, usize)> = BTreeSet::new();
    // The refs whose URI names no resource found yet, by that URI.
    let mut unplaced: HashMap<[String; 2], Vec<usize>> = HashMap::new();
    // The refs into resources inside dropped values, by the root of each as written. Lifting one
    // reads it again, as another resource or as none.
    let mut hidden: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    // The refs to read, and how many were ever put there.
    let mut unread: Vec<usize> = Vec::new();
    let mut read: usize = 0;
    let mut turn: usize = 0;
    loop {
        let mut reached: Vec<Enterable> = named_keywords(&named, &mut waiting, walked);
        for uris in resources.add(&walked.units) {
            unread.extend(unplaced.remove(&uris).unwrap_or_default());
            pending.retry(&Missing::Resource(uris));
        }
        for name in std::mem::take(&mut walked.new_anchors) {
            pending.retry(&Missing::Anchor(name));
        }
        if enters {
            unread.extend(read..walked.refs.len());
            read = walked.refs.len();
        }
        let mut locations: Vec<(String, usize)> = Vec::new();
        for index in unread.drain(..) {
            let found: &Found = &walked.refs[index];
            match resources.target(&found.reference, found.unit, &walked.units, lifted) {
                Some((Named::Unit(unit), pointer, _)) => {
                    let Unit {
                        written, dropped, ..
                    } = &walked.units[unit];
                    let location: String = format!("{written}{pointer}");
                    if dropped.is_some() {
                        hidden
                            .entry(written.clone())
                            .or_default()
                            .push((index, location.clone()));
                    }
                    locations.push((location, written.len()));
                }
                Some((Named::Unplaced(uris), _, _)) => {
                    unplaced.entry(uris).or_default().push(index);
                }
                None => {}
            }
        }
        for (location, start) in locations {
            let place: (String, usize) = (location, start);
            if named.contains(&place) {
                continue;
            }
            reach(&place.0, place.1, &mut waiting, &mut reached);
            named.insert(place);
        }
        if reached.is_empty() {
            let wanted: BTreeSet<String> = refs_into_drops(
                &mut pending,
                original,
                pass.dialect,
                &resources,
                lifted,
                walked,
            );
            if wanted.is_empty() {
                break;
            }
            for location in &wanted {
                for root in at_or_below(&hidden, location) {
                    for (index, location) in hidden.remove(&root).unwrap_or_default() {
                        named.remove(&(location, root.len()));
                        unread.push(index);
                    }
                }
            }
            forget_below(&wanted, walked, &mut pending.stale);
            lifted.extend(wanted.iter().cloned());
            queue_wanted(&wanted, lifted, walked);
            place_lifts(root, pass, lifted, walked);
            continue;
        }
        turn += 2;
        walked.order = Rc::new(Order {
            turn,
            ..Order::default()
        });
        enter(root, reached, pass, lifted, walked);
    }
}

/// Walks each value of `reached` in `root`, and what is lifted out of them.
fn enter(
    root: &mut Value,
    reached: Vec<Enterable>,
    pass: Pass,
    lifted: &BTreeSet<String>,
    walked: &mut Walked,
) {
    for keyword in reached {
        let Some(value) = root.pointer_mut(&keyword.converted) else {
            continue;
        };
        let (unit, data): (usize, bool) = (keyword.unit, keyword.data);
        let below: &str = keyword.entered(value, pass);
        let name: String = keyword.name();
        let tokens: Vec<String> = tokens_of(below);
        if pass.rewrite == Rewrite::Inert && data && !keyword.within.instance {
            // Ids the draft ignores on the way, which the model would read.
            walked.units[unit].respelled |= drop_ignored_ids(value, &name, &tokens);
        }
        let within: Within = std::iter::once(&name).chain(&tokens).fold(
            Within {
                data: data || keyword.within.data,
                ..keyword.within
            },
            |within: Within, key: &String| within.at(key),
        );
        let Some(value) = value
            .pointer_mut(below)
            .filter(|value: &&mut Value| !data || value.is_object())
        else {
            continue;
        };
        let at = |location: &str| -> String { format!("{location}{below}") };
        if !keyword.opaque {
            let entered: &mut Entered = &mut walked.entered;
            entered
                .keywords
                .insert(keyword.converted.clone(), keyword.written.clone());
            if data {
                let named: (String, String) = (keyword.converted.clone(), keyword.named.clone());
                entered.data.insert(named, at(&keyword.converted));
            }
        }
        let node: Node<'_> = Node {
            value,
            old: at(&keyword.old),
            new: at(&keyword.new),
            written: at(&keyword.written),
            converted: at(&keyword.converted),
            unit,
            region: if data {
                Region::Entered
            } else {
                Region::Unclassified
            },
            within,
        };
        walk(node, false, pass, lifted, walked);
    }
    place_lifts(root, pass, lifted, walked);
}

/// The new enterable keywords that one of the `named` locations lies in or below. The others are
/// added to `waiting`, as are all those in data, which a later ref may enter elsewhere.
fn named_keywords(
    named: &BTreeSet<(String, usize)>,
    waiting: &mut BTreeMap<String, Enterable>,
    walked: &mut Walked,
) -> Vec<Enterable> {
    let mut reached: Vec<Enterable> = Vec::new();
    for keyword in std::mem::take(&mut walked.enterable) {
        if keyword.opaque {
            walked.entered.opaque.insert(keyword.converted.clone());
        }
        let below: String = format!("{}/", keyword.written);
        let mut rests = named
            .range((keyword.written.clone(), 0)..=(keyword.written.clone(), usize::MAX))
            .chain(
                named
                    .range((below.clone(), 0)..)
                    .take_while(|(location, _)| location.starts_with(&below)),
            )
            .map(|(location, _)| &location[keyword.written.len()..]);
        if keyword.data {
            reached.extend(rests.map(|rest: &str| keyword.at(rest)));
        } else if rests.next().is_some() {
            reached.push(keyword);
            continue;
        }
        waiting.insert(keyword.written.clone(), keyword);
    }
    reached
}

/// Forgets what was read below each location of `wanted` when a part of it was lifted before the
/// whole: the whole is read again, where that part may be data. The refs found there go to `stale`.
fn forget_below(wanted: &BTreeSet<String>, walked: &mut Walked, stale: &mut HashSet<usize>) {
    for location in wanted {
        let below: String = format!("{location}/");
        for start in starting_with(&walked.found, &below) {
            stale.extend(walked.found.remove(&start).into_iter().flatten().flatten());
        }
        for keyword in starting_with(&walked.drops, &below) {
            walked.drops.remove(&keyword);
        }
    }
}

/// The keys of `map` that start with `prefix`.
fn starting_with<T>(map: &BTreeMap<String, T>, prefix: &str) -> Vec<String> {
    map.range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        .map(|(key, _): (&String, &T)| key)
        .take_while(|key: &&String| key.starts_with(prefix))
        .cloned()
        .collect()
}

/// The JSON Pointers among the keys of `map` that are `location` or below it.
fn at_or_below<T>(map: &BTreeMap<String, T>, location: &str) -> Vec<String> {
    let mut keys: Vec<String> = starting_with(map, location);
    keys.retain(|key: &String| holds(location, key));
    keys
}

/// The refs (indexes into [`Walked::refs`]) that may name a dropped value.
#[derive(Default)]
struct Pending {
    /// The ones to look at next: the ones a lift was for (what one names may be dropped again
    /// inside the lifted value), and the ones whose target was missing until now.
    next: Vec<usize>,
    /// How many refs were ever looked at.
    followed: usize,
    /// The ones that name nothing found yet, by what is missing.
    missing: HashMap<Missing, Vec<usize>>,
    /// The ones found in a value that was since lifted as part of a larger one.
    stale: HashSet<usize>,
}

/// What a ref needs before it names anything.
#[derive(PartialEq, Eq, Hash)]
enum Missing {
    /// A resource with this URI.
    Resource([String; 2]),
    /// An anchor with this name.
    Anchor(String),
}

impl Pending {
    /// Looks again at the refs that waited for `found`.
    fn retry(&mut self, found: &Missing) {
        self.next
            .extend(self.missing.remove(found).unwrap_or_default());
    }
}

/// The locations as written of what to lift for the refs of `pending` that name a dropped
/// subschema of `original` not yet `lifted`. Those refs stay in `pending`.
fn refs_into_drops(
    pending: &mut Pending,
    original: &Value,
    dialect: Dialect,
    resources: &Resources,
    lifted: &BTreeSet<String>,
    walked: &Walked,
) -> BTreeSet<String> {
    let mut wanted: BTreeSet<String> = BTreeSet::new();
    let mut refs: Vec<usize> = std::mem::take(&mut pending.next);
    refs.extend(pending.followed..walked.refs.len());
    pending.followed = walked.refs.len();
    for index in refs {
        if pending.stale.contains(&index) {
            continue;
        }
        let found: &Found = &walked.refs[index];
        match destination(found, &walked.units, resources, lifted) {
            Destination::Dropped(location) => {
                if !lifted.contains(&location)
                    && !names_schema_container(original, &location, dialect)
                {
                    pending.next.push(index);
                    wanted.insert(location);
                }
            }
            Destination::Unmoved => {
                if let Some(missing) = resources.missing(found, &walked.units, lifted) {
                    pending.missing.entry(missing).or_default().push(index);
                }
            }
            Destination::Moved { .. } => {}
        }
    }
    wanted
}

/// Queues in `walked.lifts` each outermost location of `wanted`, all of them in `lifted`, from
/// the dropped keyword that holds it.
fn queue_wanted(wanted: &BTreeSet<String>, lifted: &BTreeSet<String>, walked: &mut Walked) {
    for location in wanted {
        let holder: Option<(&str, &DroppedKeyword)> = ancestors(location)
            .chain([location.as_str()])
            .rev()
            .find_map(|at: &str| Some((at, walked.drops.get(at)?)));
        if let Some((keyword, drop)) = holder
            && !is_lifted_above(lifted, location, keyword.len())
        {
            let tail: &str = &location[keyword.len()..];
            walked.lifts.extend(lift(drop, tail, location));
        }
    }
}

/// Moves from `waiting`, by location as written, to `reached` what a ref to `location` makes
/// readable: each unknown keyword it passes through or names, and in a data keyword the value it
/// names. Past `start`, the length of the location of the ref's own resource, passing through an
/// opaque keyword also reaches every unknown keyword below it.
fn reach(
    location: &str,
    start: usize,
    waiting: &mut BTreeMap<String, Enterable>,
    reached: &mut Vec<Enterable>,
) {
    let ends = location
        .match_indices('/')
        .map(|(end, _): (usize, &str)| end)
        .chain([location.len()]);
    for end in ends {
        let Some(keyword) = waiting.get(&location[..end]) else {
            continue;
        };
        if keyword.data {
            reached.push(keyword.at(&location[end..]));
        } else if !keyword.opaque {
            reached.extend(waiting.remove(&location[..end]));
        } else if end > start {
            let below: String = format!("{}/", keyword.written);
            waiting.remove(&location[..end]);
            let inside: Vec<String> = waiting
                .range(below.clone()..)
                .take_while(|(written, _)| written.starts_with(&below))
                .filter(|(_, keyword)| !keyword.data)
                .map(|(written, _)| written.clone())
                .collect();
            reached.extend(
                inside
                    .iter()
                    .filter_map(|written: &String| waiting.remove(written))
                    .filter(|keyword: &Enterable| !keyword.opaque),
            );
        }
    }
}

/// Puts `value` into the `$defs` of the schema resource whose root is at `resource` in `root`,
/// under a name built from `old` (its JSON Pointer relative to that resource) that no entry of
/// its `$defs` or `definitions` holds yet, and returns its JSON Pointer relative to that
/// resource. `None` when that root is no object or its `$defs` is no object.
fn insert_definition(root: &mut Value, resource: &str, old: &str, value: Value) -> Option<String> {
    let Some(Value::Object(holder)) = root.pointer_mut(resource) else {
        return None;
    };
    let base: String = old
        .split('/')
        .skip(1)
        .map(|token: &str| decode_token(token).unwrap_or_else(|_| token.to_string()))
        .collect::<Vec<String>>()
        .join("-");
    let taken = |name: &str| -> bool {
        ["$defs", "definitions"].iter().any(|container: &&str| {
            holder
                .get(*container)
                .and_then(Value::as_object)
                .is_some_and(|entries: &Map<String, Value>| entries.contains_key(name))
        })
    };
    // Each taken name rules out at most one candidate, so one more than their count is enough.
    let entries: usize = ["$defs", "definitions"]
        .iter()
        .filter_map(|container: &&str| holder.get(*container).and_then(Value::as_object))
        .map(Map::len)
        .sum();
    let name: String = std::iter::once(base.clone())
        .chain((2..=entries + 2).map(|n: usize| format!("{base}-{n}")))
        .find(|name: &String| !taken(name))?;
    let Value::Object(definitions) = holder
        .entry("$defs")
        .or_insert_with(|| Value::Object(Map::new()))
    else {
        return None;
    };
    let new: String = format!("/$defs/{}", escape_pointer_token(&name));
    definitions.insert(name, value);
    Some(new)
}

/// Records in `moves` where the schema at `old` went (`new`), with the keys and entries
/// `changes` renamed or moved there.
fn record_moves(moves: &mut BTreeMap<String, Moved>, changes: &Changes, old: &str, new: &str) {
    moves.insert(old.to_string(), Moved::To(new.to_string()));
    for (key, renamed_to) in &changes.renamed {
        let location: Moved = renamed_to.as_ref().map_or(Moved::Dropped, |to: &String| {
            Moved::To(format!("{new}/{}", escape_pointer_token(to)))
        });
        moves.insert(format!("{old}/{}", escape_pointer_token(key)), location);
    }
    for (from, to) in &changes.entries {
        moves.insert(format!("{old}{from}"), Moved::To(format!("{new}{to}")));
    }
}

/// Converts the schema object `top` and everything below it as `pass` says (see [`convert`]);
/// `standalone_root` when it is the standalone itself.
fn walk(
    top: Node<'_>,
    standalone_root: bool,
    pass: Pass,
    lifted: &BTreeSet<String>,
    walked: &mut Walked,
) {
    let Pass {
        dialect, rewrite, ..
    } = pass;
    let known: usize = walked.units.len();
    let known_refs: usize = walked.refs.len();
    let start: String = top.written.clone();
    let model: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    let mut stack: Vec<Node<'_>> = vec![top];
    let mut is_root: bool = standalone_root;
    while let Some(Node {
        value,
        old,
        new,
        written,
        converted,
        unit,
        region,
        within,
    }) = stack.pop()
    {
        let root_node: bool = std::mem::take(&mut is_root);
        let schema: bool = region != Region::Unclassified
            || value.as_object().is_some_and(|map: &Map<String, Value>| {
                is_model_schema_content(pass.target, map, model)
                    // Alone, a draft-4 `id` makes it a schema too once spelled `$id` below.
                    || (rewrite == Rewrite::Inert && resource_id(map, dialect).is_some())
            });
        if !schema {
            let paths: [&str; 4] = [&old, &new, &written, &converted];
            push_container(value, paths, (unit, within), &mut stack);
            continue;
        }
        let Value::Object(object) = value else {
            walked.units[unit].moves.insert(old, Moved::To(new));
            continue;
        };
        if within.data && !walked.seen_in_data.insert(written.clone()) {
            continue;
        }
        // A subschema whose own `$schema` switches its dialect (an embedded resource) is read by
        // the rules of embedded resources, not converted here. One whose `$schema` switches
        // nothing (no `id` in draft 4, where a `$id` opens no resource) is read in this draft,
        // which ignores that `$schema`, so it is dropped and the subschema converted. In the
        // target's draft only one the converter would report goes.
        if !root_node && object.contains_key("$schema") {
            if embedded_spec_version(object, dialect).is_some() {
                let changes: Changes = rewrite_embedded_id(object, pass, within);
                if rewrite == Rewrite::Inert && region != Region::Document && !within.data {
                    walked.units[unit].respelled |=
                        name_embedded_resource_by_model_id(object, dialect);
                }
                record_moves(&mut walked.units[unit].moves, &changes, &old, &new);
                continue;
            }
            walked.units[unit].respelled |= drop_idle_schema_keyword(object, pass, within);
        }
        if rewrite == Rewrite::Inert && within.data && !within.instance {
            walked.units[unit].respelled |= spell_model_id(object, dialect);
        }
        let (unit, old, new): (usize, String, String) =
            match named_resource(object, pass).filter(|_| !root_node) {
                Some(id) => {
                    let resource: Unit =
                        Unit::new(written.clone(), converted.clone(), Some(unit), Some(id));
                    let child: usize = embed(resource, unit, [old, new], &mut walked.units);
                    (child, String::new(), String::new())
                }
                None => (unit, old, new),
            };
        let place: (usize, Option<usize>) = (unit, within.unchecked);
        if rewrite != Rewrite::OwnDraft {
            walked.refs.extend(refs_of(object, &converted, place));
        }
        let entered: bool = region != Region::Document && !within.data;
        let changes: Changes = if within.data {
            Changes::default()
        } else {
            rewrite_object(object, pass, model, (entered, within))
        };
        // Once a draft-4 `$id` is held, so that it is not taken for this one.
        if rewrite == Rewrite::Inert && entered {
            walked.units[unit].respelled |= spell_entered_id(object, dialect);
        }
        if rewrite == Rewrite::OwnDraft {
            walked.refs.extend(refs_of(object, &converted, place));
        }
        record_moves(&mut walked.units[unit].moves, &changes, &old, &new);
        object.extend(keep_dropped(
            changes.dropped,
            [&old, &written],
            (unit, within),
            pass,
            lifted,
            walked,
        ));
        let paths: [&str; 4] = [&old, &new, &written, &converted];
        push_children(
            object,
            &changes.renamed,
            pass,
            paths,
            (unit, region, within),
            &mut stack,
            &mut walked.enterable,
        );
    }
    record_walk(start, known, known_refs, walked);
}

/// Records what the walk from `start` (as written) found: the units from `known` on, and the refs
/// from `known_refs` on.
fn record_walk(start: String, known: usize, known_refs: usize, walked: &mut Walked) {
    for unit in &mut walked.units[known..] {
        unit.order = Rc::clone(&walked.order);
    }
    let found: Range<usize> = known_refs..walked.refs.len();
    walked.found.entry(start).or_default().push(found);
}

/// Adds the schema resource `child` to `units`, embedded in `parent` at `paths` (old and new, as in
/// [`Node`]), and returns its index.
fn embed(child: Unit, parent: usize, paths: [String; 2], units: &mut Vec<Unit>) -> usize {
    let [old, new] = paths;
    let index: usize = units.len();
    units[parent].moves.insert(old.clone(), Moved::To(new));
    units[parent].resources.insert(old, index);
    units.push(child);
    index
}

/// Records in `walked` the `dropped` keywords of the schema object at `paths` (old, as written, as
/// in [`Node`]) in the unit of `place`, which also says what that schema lies in: what a ref to a
/// location inside one needs, and what to lift out of them.
///
/// Returns an identifier in them for which the validator rejects the schema ([`scan_dropped`]), if
/// any, with its keyword in the converted schema: the schema must hold it in their place, so that
/// neither the model nor the document is one. It can replace the holder's own string `$id`, which is
/// fine as the document is meant to be no schema then.
fn keep_dropped(
    dropped: Vec<(String, Value)>,
    paths: [&str; 2],
    place: (usize, Within),
    pass: Pass,
    lifted: &BTreeSet<String>,
    walked: &mut Walked,
) -> Option<(String, Value)> {
    let dialect: Dialect = pass.dialect;
    let [old, written] = paths;
    let (unit, within): (usize, Within) = place;
    let unchecked: bool = within.unchecked.is_some();
    // The standalone's own draft is wholly converted for the model, the target's stays as written.
    let id_keyword: &str = if pass.rewrite == Rewrite::OwnDraft {
        "$id"
    } else {
        dialect.id_keyword()
    };
    let misplaced: Option<(String, Value)> =
        scan_dropped(&dropped, written, unit, dialect, lifted, walked)
            .filter(|_| !unchecked && !within.ignored)
            .map(|id: Value| (id_keyword.to_string(), id));
    for (key, value) in dropped {
        let token: String = escape_pointer_token(&key);
        let location: String = format!("{written}/{token}");
        let keyword: DroppedKeyword = DroppedKeyword {
            unit,
            old: format!("{old}/{token}"),
            order: Rc::clone(&walked.order),
            index: walked.dropped,
            unchecked: unchecked || dialect.keyword(&key).is_none(),
            value,
        };
        walked.dropped += 1;
        for target in outermost_under(lifted, &location) {
            let tail: &str = &target[location.len()..];
            walked.lifts.extend(lift(&keyword, tail, target));
        }
        walked.drops.insert(location, keyword);
    }
    misplaced
}

/// Queues on `stack` the values of the converted schema object `object` at `paths` (as in
/// [`Node`]) that hold subschemas, and in the passes in the target's draft collects in `enterable`
/// the keywords read only when a ref enters them. `renamed` is [`Changes::renamed`] of `object`,
/// and `place` its unit, its region and whether it lies in data.
fn push_children<'a>(
    object: &'a mut Map<String, Value>,
    renamed: &BTreeMap<String, Option<String>>,
    pass: Pass,
    paths: [&str; 4],
    place: (usize, Region, Within),
    stack: &mut Vec<Node<'a>>,
    enterable: &mut Vec<Enterable>,
) {
    let (unit, region, within): (usize, Region, Within) = place;
    let [old, new, written, converted] = paths;
    let original: BTreeMap<&str, &str> = renamed
        .iter()
        .filter_map(|(from, to)| Some((to.as_deref()?, from.as_str())))
        .collect();
    let array_items: bool = object.get("items").is_some_and(Value::is_array);
    for (key, child) in object.iter_mut() {
        let position: Option<SubschemaPosition> = child_position(key, pass.dialect, pass.rewrite);
        let data: bool = position.is_none() && entered_data(pass.target, Source::model(), key);
        if position.is_none() && (pass.rewrite == Rewrite::OwnDraft || !is_kept(data, child)) {
            continue;
        }
        let old_token: String =
            escape_pointer_token(original.get(key.as_str()).copied().unwrap_or(key));
        let token: String = escape_pointer_token(key);
        let old: String = format!("{old}/{old_token}");
        let new: String = format!("{new}/{token}");
        let written: String = format!("{written}/{old_token}");
        let converted: String = format!("{converted}/{token}");
        let within: Within = Within {
            unchecked: if key == "$defs" && pass.dialect.keyword(key).is_none() {
                Some(converted.len())
            } else {
                within.unchecked
            },
            ignored: within.ignored
                || pass.rewrite == Rewrite::Inert
                    && position.is_some()
                    && key != "$defs"
                    && pass.dialect.keyword(key).is_none(),
            ..within
        };
        let paths: [&str; 4] = [&old, &new, &written, &converted];
        let Some(position) = position else {
            // An unknown keyword inside an entered value is read by content at once, and any other
            // only when a ref enters it.
            if data || region == Region::Document {
                enterable.push(Enterable {
                    old,
                    new,
                    written,
                    converted,
                    unit,
                    data,
                    named: String::new(),
                    within,
                    opaque: false,
                });
            } else {
                let place: (usize, Region, Within) = (unit, Region::Unclassified, within.at(key));
                stack.push(child_node(child, paths, "", place));
            }
            continue;
        };
        // Beside an array `items`, it becomes the model's `items`.
        if pass.rewrite != Rewrite::OwnDraft
            && region == Region::Document
            && !within.data
            && !array_items
            && is_opaque(key, Source::model().dialect)
        {
            enterable.push(Enterable {
                old: old.clone(),
                new: new.clone(),
                written: written.clone(),
                converted: converted.clone(),
                unit,
                data: false,
                named: String::new(),
                within,
                opaque: true,
            });
        }
        // A schema's own subschemas are schemas, wherever it lies.
        let region: Region = if region == Region::Document {
            Region::Document
        } else {
            Region::Entered
        };
        let place: (usize, Region, Within) = (unit, region, within);
        match (position, child) {
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                for (index, item) in items.iter_mut().enumerate() {
                    stack.push(child_node(item, paths, &format!("/{index}"), place));
                }
            }
            (SubschemaPosition::Map, Value::Object(entries)) => {
                for (name, entry) in entries.iter_mut() {
                    stack.push(child_node(
                        entry,
                        paths,
                        &format!("/{}", escape_pointer_token(name)),
                        place,
                    ));
                }
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                stack.push(child_node(child, paths, "", place));
            }
            (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
        }
    }
}

/// Moves each subschema waiting in `walked.lifts` into the `$defs` of its schema resource, and
/// walks it there.
fn place_lifts(root: &mut Value, pass: Pass, lifted: &BTreeSet<String>, walked: &mut Walked) {
    while let Some(lift) = walked.lifts.pop_front() {
        walked.order = lift.order;
        let resource: String = walked.units[lift.unit].converted.clone();
        let Some(new) = insert_definition(root, &resource, &lift.old, lift.value) else {
            continue;
        };
        let converted: String = format!("{resource}{new}");
        let definitions: Option<usize> = converted.rfind('/');
        let Some(value) = root.pointer_mut(&converted) else {
            continue;
        };
        let node: Node<'_> = Node {
            value,
            old: lift.old,
            new,
            written: lift.written,
            converted,
            unit: lift.unit,
            region: Region::Document,
            within: Within {
                unchecked: definitions.filter(|_| lift.unchecked),
                ..Within::default()
            },
        };
        walk(node, false, pass, lifted, walked);
    }
}

/// The lift of the subschema `tail` below the value of the dropped `keyword`, at `location` as
/// written. `None` when it is no schema.
fn lift(keyword: &DroppedKeyword, tail: &str, location: &str) -> Option<Lift> {
    let value: &Value = keyword
        .value
        .pointer(tail)
        .filter(|found: &&Value| found.is_object() || found.is_boolean())?;
    Some(Lift {
        unit: keyword.unit,
        old: format!("{}{tail}", keyword.old),
        written: location.to_string(),
        order: keyword.order.lifted(keyword.index, location),
        unchecked: keyword.unchecked,
        value: value.clone(),
    })
}

/// Records, as units of their own, the schema resources (nested `$id`s) in the values of the
/// `dropped` keywords of the schema object at `written` (as written) in `unit`, and the
/// plain-name anchors there, read as `dialect`, so a ref that names one can lift it (see
/// [`rewrite_refs`]). What lies at or below a `lifted` location is skipped: its lift walks it.
///
/// Returns the first identifier found that is no string ([`misplaces_id`]) in a keyword `dialect`
/// defines, hidden or not: the validator checks what such a keyword holds, and nothing in others.
fn scan_dropped(
    dropped: &[(String, Value)],
    written: &str,
    unit: usize,
    dialect: Dialect,
    lifted: &BTreeSet<String>,
    walked: &mut Walked,
) -> Option<Value> {
    let mut misplaced: Option<Value> = None;
    let units: &mut Vec<Unit> = &mut walked.units;
    for (key, value) in dropped {
        let prefix: String = format!("{written}/{}", escape_pointer_token(key));
        let keyword: usize = prefix.len();
        let mut stack: Vec<Dropped<'_>> = Vec::new();
        let position: Option<SubschemaPosition> = dialect.keyword(key).and_then(|k| k.subschemas);
        match position {
            Some(position) => push_dropped(position, (value, prefix, unit, None), &mut stack),
            None => stack.push((value, prefix, unit, None)),
        }
        while let Some((node, at, mut here, mut root)) = stack.pop() {
            let Value::Object(object) = node else {
                continue;
            };
            if is_lifted(lifted, &at, keyword) {
                continue;
            }
            if let Some(id) = resource_id(object, dialect) {
                let child: usize = units.len();
                let outermost: String = root.clone().unwrap_or_else(|| at.clone());
                units.push(Unit {
                    dropped: Some(Hidden {
                        lift: outermost.clone(),
                        order: Rc::clone(&walked.order),
                        keyword,
                    }),
                    ..Unit::new(at.clone(), String::new(), Some(here), Some(id))
                });
                here = child;
                root = Some(outermost);
            }
            let lift: String = root.clone().unwrap_or_else(|| at.clone());
            // The fragment of an identifier, and the bare name of `$anchor` and `$dynamicAnchor`.
            let mut names: Vec<&str> = object
                .get(dialect.id_keyword())
                .and_then(Value::as_str)
                .and_then(|id: &str| Some(id.split_once('#')?.1))
                .into_iter()
                .collect();
            for keyword in ["$anchor", "$dynamicAnchor"] {
                if dialect.keyword(keyword).is_some()
                    && let Some(name) = object.get(keyword).and_then(Value::as_str)
                {
                    names.push(name);
                }
            }
            for name in names
                .into_iter()
                .filter(|name: &&str| !name.is_empty() && !name.starts_with('/'))
            {
                walked.new_anchors.push(name.to_string());
                units[here]
                    .anchors
                    .entry(name.to_string())
                    .or_default()
                    .push((
                        at.clone(),
                        Hidden {
                            lift: lift.clone(),
                            order: Rc::clone(&walked.order),
                            keyword,
                        },
                    ));
            }
            // A subschema whose own `$schema` switches its dialect is not read in this draft.
            if embedded_spec_version(object, dialect).is_some() {
                continue;
            }
            if position.is_some() && misplaced.is_none() && misplaces_id(object, dialect) {
                misplaced = object.get(dialect.id_keyword()).cloned();
            }
            for (key, child) in object {
                let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
                    continue;
                };
                let at: String = format!("{at}/{}", escape_pointer_token(key));
                push_dropped(position, (child, at, here, root.clone()), &mut stack);
            }
        }
    }
    misplaced
}

/// A value inside a dropped keyword: the value, its JSON Pointer as written, its unit, and the
/// outermost dropped resource root above it, if any.
type Dropped<'a> = (&'a Value, String, usize, Option<String>);

/// Queues on `stack` the subschemas that `value`, of a keyword whose value holds them at
/// `position`, holds.
fn push_dropped<'a>(
    position: SubschemaPosition,
    (value, at, unit, root): Dropped<'a>,
    stack: &mut Vec<Dropped<'a>>,
) {
    match (position, value) {
        (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
            stack.extend(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| (item, format!("{at}/{index}"), unit, root.clone())),
            );
        }
        (SubschemaPosition::Map, Value::Object(entries)) => {
            stack.extend(entries.iter().map(|(name, entry)| {
                let at: String = format!("{at}/{}", escape_pointer_token(name));
                (entry, at, unit, root.clone())
            }));
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => {
            stack.push((value, at, unit, root));
        }
        (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
    }
}

/// The node of `value`, whose JSON Pointers are `paths` (old, new, written, converted, as in
/// [`Node`]) followed by `suffix`, in `place`: its unit, its region and whether it lies in data.
fn child_node<'a>(
    value: &'a mut Value,
    paths: [&str; 4],
    suffix: &str,
    place: (usize, Region, Within),
) -> Node<'a> {
    let (unit, region, within): (usize, Region, Within) = place;
    let [old, new, written, converted] = paths;
    Node {
        value,
        old: format!("{old}{suffix}"),
        new: format!("{new}{suffix}"),
        written: format!("{written}{suffix}"),
        converted: format!("{converted}{suffix}"),
        unit,
        region,
        within,
    }
}

/// Queues on `stack` the values of the container `value` at `paths` (as in [`Node`]), to be read
/// by their content. `place` is its unit and whether it lies in data.
fn push_container<'a>(
    value: &'a mut Value,
    paths: [&str; 4],
    place: (usize, Within),
    stack: &mut Vec<Node<'a>>,
) {
    let (unit, within): (usize, Within) = place;
    let place: (usize, Region, Within) = (unit, Region::Unclassified, within);
    match value {
        Value::Object(entries) => stack.extend(entries.iter_mut().map(|(name, entry)| {
            let suffix: String = format!("/{}", escape_pointer_token(name));
            child_node(entry, paths, &suffix, place)
        })),
        Value::Array(items) => stack.extend(
            items
                .iter_mut()
                .enumerate()
                .map(|(index, item)| child_node(item, paths, &format!("/{index}"), place)),
        ),
        _ => {}
    }
}

/// The refs of the schema `object`, at `at` in the converted standalone, in the unit of `place`,
/// which also gives its [`Within::unchecked`].
fn refs_of(object: &Map<String, Value>, at: &str, place: (usize, Option<usize>)) -> Vec<Found> {
    let (unit, unchecked): (usize, Option<usize>) = place;
    REFERENCE_KEYWORDS
        .into_iter()
        .filter_map(|keyword: &'static str| {
            Some(Found {
                at: at.to_string(),
                keyword,
                unit,
                reference: object.get(keyword)?.as_str()?.to_string(),
                unchecked,
            })
        })
        .collect()
}

/// Whether the JSON Pointer `inner` is `outer` or below it.
fn holds(outer: &str, inner: &str) -> bool {
    inner.starts_with(outer)
        && (inner.len() == outer.len() || inner[outer.len()..].starts_with('/'))
}

/// The locations of `lifted` at or below `prefix` that no other one of them holds.
fn outermost_under<'a>(
    lifted: &'a BTreeSet<String>,
    prefix: &'a str,
) -> impl Iterator<Item = &'a String> {
    lifted
        .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        .take_while(move |target: &&String| target.starts_with(prefix))
        .filter(move |target: &&String| {
            holds(prefix, target) && !is_lifted_above(lifted, target, prefix.len())
        })
}

/// The JSON Pointers that hold `pointer`, without itself, the outermost first.
fn ancestors(pointer: &str) -> impl DoubleEndedIterator<Item = &str> {
    pointer
        .match_indices('/')
        .map(|(end, _): (usize, &str)| &pointer[..end])
}

/// Whether `lifted` has a location that holds `location` (without itself) and is `from` bytes long
/// or more: one in the dropped keyword whose location is that long.
fn is_lifted_above(lifted: &BTreeSet<String>, location: &str, from: usize) -> bool {
    !lifted.is_empty()
        && ancestors(location)
            .rev()
            .take_while(|outer: &&str| outer.len() >= from)
            .any(|outer: &str| lifted.contains(outer))
}

/// [`is_lifted_above`], or `location` itself is lifted.
fn is_lifted(lifted: &BTreeSet<String>, location: &str, from: usize) -> bool {
    lifted.contains(location) || is_lifted_above(lifted, location, from)
}

/// The identifier with which `object` starts a schema resource of its own in `pass`
/// ([`resource_id`]). One beside a `$ref` that hides its siblings (draft 7 and below) names
/// nothing.
fn named_resource(object: &Map<String, Value>, pass: Pass) -> Option<String> {
    if hides_ref_siblings(object, pass.dialect) {
        return None;
    }
    resource_id(object, pass.dialect)
}

/// The `$id` (in draft 4, the `id`) with which `object`, read as `dialect`, starts a schema
/// resource of its own.
fn resource_id(object: &Map<String, Value>, dialect: Dialect) -> Option<String> {
    object
        .get(dialect.id_keyword())
        .and_then(Value::as_str)
        .filter(|id: &&str| resource_uri::starts_resource(id))
        .map(str::to_string)
}

/// Drops the `$schema` of `object`, a subschema whose `$schema` switches nothing, as `pass` says:
/// [`Rewrite::Inert`] only one the converter would report ([`names_another_draft`]), and never in
/// data. Returns whether that alone makes the walk's result one to keep.
fn drop_idle_schema_keyword(object: &mut Map<String, Value>, pass: Pass, within: Within) -> bool {
    match pass.rewrite {
        Rewrite::OwnDraft => {
            object.remove("$schema");
            false
        }
        Rewrite::Inert if !within.data && names_another_draft(object, pass.target) => {
            object.remove("$schema");
            true
        }
        Rewrite::Inert | Rewrite::ArrayItems => false,
    }
}

/// Rewrites the identifiers of `object`, the root of an embedded resource with a `$schema` of its
/// own, for the model. [`Rewrite::Inert`] only holds a `$id` beside the draft-4 `id` that names
/// the resource: `inline_subschema` spells that `id` later, outside this pass, and [`walk`] itself
/// does in an unknown keyword a ref enters, which `inline_subschema` leaves alone.
fn rewrite_embedded_id(object: &mut Map<String, Value>, pass: Pass, within: Within) -> Changes {
    if pass.rewrite == Rewrite::Inert {
        if !within.data {
            return hold_keywords(object, ["$id"], pass.target);
        }
    } else if !(within.data && within.instance) {
        name_embedded_resource_by_model_id(object, pass.dialect);
    }
    Changes::default()
}

/// Spells the identifier of `object`, a subschema left as written (one with a `$schema` of its
/// own, or in a value a ref enters) inside a schema read as `dialect`, with the model's `$id` when
/// `dialect`'s id keyword (draft 4's `id`) names it a resource, and returns whether it did: the
/// enclosing draft's keyword names an embedded resource (2020-12 core §9.3). A `$id` beside a
/// draft-4 `id` names nothing: [`Rewrite::Inert`] has held it, and any other pass drops it.
fn name_embedded_resource_by_model_id(object: &mut Map<String, Value>, dialect: Dialect) -> bool {
    let keyword: &str = dialect.id_keyword();
    if keyword == "$id"
        || !object
            .get(keyword)
            .and_then(Value::as_str)
            .is_some_and(resource_uri::starts_resource)
    {
        return false;
    }
    if let Some(id) = object.remove(keyword) {
        object.insert("$id".to_string(), id);
    }
    true
}

/// Spells the identifier of `object`, a schema in an unknown keyword a ref enters, for the model:
/// one beside a `$ref` that hides it is dropped, and a draft-4 `id` becomes `$id`.
/// `inline_subschema` does so only outside entered values. Returns whether it spelled an `$id`,
/// which alone makes the walk's result one to keep.
fn spell_entered_id(object: &mut Map<String, Value>, dialect: Dialect) -> bool {
    if hides_ref_siblings(object, dialect) {
        object.remove(dialect.id_keyword());
        return false;
    }
    name_embedded_resource_by_model_id(object, dialect)
}

/// The `$id` with which the model reads `object`, a schema in data, as `dialect` does: draft 4's
/// `id`, and none beside a `$ref` that hides it.
fn model_id(object: &Map<String, Value>, dialect: Dialect) -> Option<&str> {
    if hides_ref_siblings(object, dialect) {
        return None;
    }
    let keyword: &str = dialect.id_keyword();
    object
        .get(keyword)
        .and_then(Value::as_str)
        .filter(|id: &&str| keyword == "$id" || resource_uri::starts_resource(id))
}

/// Whether the model reads another identifier in `object` than `dialect` does. A `$id` that is no
/// string is an unknown keyword of draft 4 that a ref may enter, so it stays.
fn misspells_model_id(object: &Map<String, Value>, dialect: Dialect) -> bool {
    let id: Option<&Value> = object.get("$id");
    id.is_none_or(Value::is_string) && id.and_then(Value::as_str) != model_id(object, dialect)
}

/// Gives `object`, a schema in data, the `$id` the model needs ([`model_id`]), and returns whether
/// that changed it. A draft-4 `id` stays beside it, since the converter leaves data as written.
fn spell_model_id(object: &mut Map<String, Value>, dialect: Dialect) -> bool {
    if !misspells_model_id(object, dialect) {
        return false;
    }
    match model_id(object, dialect).map(str::to_string) {
        Some(id) => {
            object.insert("$id".to_string(), Value::String(id));
        }
        None => {
            object.remove("$id");
        }
    }
    true
}

/// Drops each `$id` the model would read on the way through `value`, the value of the data keyword
/// `keyword`, to the schema at `tokens` in it ([`Enterable::entered`]: the draft ignores every one
/// of them), and returns whether there was one. Those in an instance stay ([`Within::instance`]).
fn drop_ignored_ids<'t>(mut value: &mut Value, mut keyword: &'t str, tokens: &'t [String]) -> bool {
    let mut dropped: bool = false;
    for token in tokens {
        if INSTANCE_KEYWORDS.contains(&keyword) {
            break;
        }
        if let Value::Object(object) = &mut *value
            && object.get("$id").is_some_and(Value::is_string)
        {
            object.remove("$id");
            dropped = true;
        }
        value = match value_at_mut(value, token) {
            Some(value) => value,
            None => break,
        };
        keyword = token;
    }
    dropped
}

/// Whether the `$schema` of `object` names a draft this crate knows, but not that of a draft 4-7
/// `target`: the converter reports one that opens no resource there. 2019-09 allows it anywhere.
fn names_another_draft(object: &Map<String, Value>, target: TargetDialect) -> bool {
    target != TargetDialect::Draft201909
        && object
            .get("$schema")
            .and_then(Value::as_str)
            .and_then(SpecVersion::from_schema_uri)
            .is_some_and(|named: SpecVersion| Some(named) != target.spec_version())
}

/// Whether `object`, read as `dialect`, holds a `$ref` that hides what stands beside it (draft 7
/// and below).
fn hides_ref_siblings(object: &Map<String, Value>, dialect: Dialect) -> bool {
    dialect.ref_siblings == RefSiblings::Ignored && object.contains_key("$ref")
}

/// Whether a `$ref` that hides its siblings hides `key`: a keyword of `dialect` or of `model` that
/// holds no definitions.
fn is_ref_sibling(key: &str, dialect: Dialect, model: Dialect) -> bool {
    (dialect.keyword(key).is_some() || model.keyword(key).is_some())
        && !["$ref", "definitions", "$defs"].contains(&key)
}

/// Whether [`Rewrite::Inert`] drops `key` beside a `$ref` that hides it: the model would read it.
/// An annotation asserts nothing, so it stays, and `inline_subschema` reads the identifiers itself.
fn is_dropped_beside_ref(key: &str, dialect: Dialect, model: Dialect) -> bool {
    is_ref_sibling(key, dialect, model)
        && !asserts_nothing(key)
        && !["$anchor", "$dynamicAnchor", "$id", "id"].contains(&key)
}

/// Rewrites the keywords of the schema object `object`, read as `dialect`, into the 2020-12
/// (`model`) keywords that read the same. `unchecked` when it lies in a [`Within::unchecked`].
fn convert_object(
    object: &mut Map<String, Value>,
    dialect: Dialect,
    model: Dialect,
    unchecked: bool,
) -> Changes {
    let mut changes: Changes = Changes::default();
    if unchecked {
        drop_misplaced_id(object, dialect, &mut changes);
    }
    let misplaced_id: bool = misplaces_id(object, dialect);
    let legacy_id: bool = dialect.id_keyword() == "id";
    if legacy_id {
        // `$id` is not a keyword in draft 4: it is dropped, and `id` is the identifier.
        if let Some(value) = object.remove("$id") {
            changes.renamed.insert("$id".to_string(), None);
            changes.dropped.push(("$id".to_string(), value));
        }
        if let Some(id) = object.remove("id") {
            object.insert("$id".to_string(), id);
            changes
                .renamed
                .insert("id".to_string(), Some("$id".to_string()));
        }
    }
    let ignores_ref_siblings: bool = hides_ref_siblings(object, dialect);
    let dropped: Vec<String> = object
        .keys()
        .filter(|key: &&String| {
            let key: &str = key.as_str();
            let unknown_here: bool = Dialect::is_standard_keyword(key)
                && dialect.keyword(key).is_none()
                && key != "$defs"
                && key != "definitions"
                && !(legacy_id && key == "$id");
            let ignored_beside_ref: bool = ignores_ref_siblings
                && is_ref_sibling(key, dialect, model)
                && !(misplaced_id && key == "$id");
            unknown_here || ignored_beside_ref
        })
        .cloned()
        .collect();
    for key in dropped {
        let Some(value) = object.remove(&key) else {
            continue;
        };
        let original: String = if legacy_id && key == "$id" && changes.renamed.contains_key("id") {
            "id".to_string()
        } else {
            key
        };
        changes.renamed.insert(original.clone(), None);
        changes.dropped.push((original, value));
    }
    if dialect.strict_draft3() {
        draft3_forms_to_draft4(object, &mut changes);
    }
    if dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier {
        normalize_raw_bounds(object);
    }
    if object.get("items").is_some_and(Value::is_array) {
        array_items_to_prefix_items(object, &mut changes);
    } else if let Some(value) = object.remove("additionalItems") {
        changes.renamed.insert("additionalItems".to_string(), None);
        changes.dropped.push(("additionalItems".to_string(), value));
    }
    if dialect.keyword("dependentSchemas").is_none()
        && object.get("dependencies").is_some_and(Value::is_object)
        && let Some(Value::Object(dependencies)) = object.remove("dependencies")
    {
        let (required, schemas): (Map<String, Value>, Map<String, Value>) = dependencies
            .into_iter()
            .partition(|(_, dependency): &(String, Value)| dependency.is_array());
        for name in required.keys() {
            let token: String = escape_pointer_token(name);
            changes.entries.push((
                format!("/dependencies/{token}"),
                format!("/dependentRequired/{token}"),
            ));
        }
        let renamed_to: &str = if schemas.is_empty() {
            "dependentRequired"
        } else {
            "dependentSchemas"
        };
        changes
            .renamed
            .insert("dependencies".to_string(), Some(renamed_to.to_string()));
        if !required.is_empty() {
            object.insert("dependentRequired".to_string(), Value::Object(required));
        }
        if !schemas.is_empty() {
            object.insert("dependentSchemas".to_string(), Value::Object(schemas));
        }
    }
    changes
}

/// Rewrites the draft-3 forms of `object` into draft 4's keywords ([`draft3::spell_as_draft4`]),
/// recording in `changes` where the schemas of an `extends` array and of a `type` of schemas
/// went. The other forms hold schemas that get a new place each; a ref to one names nothing there.
fn draft3_forms_to_draft4(object: &mut Map<String, Value>, changes: &mut Changes) {
    let forms: Vec<(&str, &str, Value)> = [("extends", "allOf"), ("type", "anyOf")]
        .into_iter()
        .filter_map(|(form, name)| Some((form, name, object.get(form)?.clone())))
        .collect();
    draft3::spell_as_draft4(object);
    for (form, name, value) in forms {
        if object.get(name) == Some(&value) {
            changes
                .renamed
                .insert(form.to_string(), Some(name.to_string()));
        }
    }
}

/// Rewrites the schema object `object` as `pass` says: wholly into
/// `model` (see [`convert_object`]), only its array `items`, or only the keywords the target's
/// draft ignores (see [`Rewrite::Inert`]). `place` says whether it is entered, where an anchor is
/// one of them, and what it lies in.
fn rewrite_object(
    object: &mut Map<String, Value>,
    pass: Pass,
    model: Dialect,
    place: (bool, Within),
) -> Changes {
    let (entered, within): (bool, Within) = place;
    let unchecked: bool = within.unchecked.is_some();
    let mut changes: Changes = Changes::default();
    match pass.rewrite {
        Rewrite::OwnDraft => return convert_object(object, pass.dialect, model, unchecked),
        Rewrite::ArrayItems => array_items_to_prefix_items(object, &mut changes),
        Rewrite::Inert => {
            changes = hold_keywords(
                object,
                INERT_KEYWORDS
                    .into_iter()
                    .filter(|keyword: &&str| entered || *keyword != "$anchor"),
                pass.target,
            );
            // In an ignored keyword only one a `$ref` hides: the converter writes some of those
            // keywords in the target's form, and reports the ones that hold no schema.
            let hidden: bool = within.ignored && hides_ref_siblings(object, pass.dialect);
            if (unchecked || hidden) && !entered {
                drop_misplaced_id(object, pass.dialect, &mut changes);
            }
            if hides_ref_siblings(object, pass.dialect) {
                let hidden: Vec<String> = object
                    .keys()
                    .filter(|key: &&String| is_dropped_beside_ref(key, pass.dialect, model))
                    .cloned()
                    .collect();
                for key in hidden {
                    if let Some(value) = object.remove(&key) {
                        changes.renamed.insert(key.clone(), None);
                        changes.dropped.push((key, value));
                    }
                }
            }
        }
    }
    changes
}

/// Whether `object`, read as `dialect`, holds an identifier (`$id`, or draft 4's `id`) that is no
/// string: it names nothing, and the validator rejects the schema for it wherever it is checked.
fn misplaces_id(object: &Map<String, Value>, dialect: Dialect) -> bool {
    object
        .get(dialect.id_keyword())
        .is_some_and(|id: &Value| !id.is_string())
}

/// Drops the identifier of `object` that is no string ([`misplaces_id`]) and records it in
/// `changes`, for a schema below a `$defs` that `dialect` does not know: nothing there is checked,
/// but the document writes it under `definitions`, where everything is. Anywhere else, beside a
/// `$ref` too, such an identifier stays, so the document is no schema either.
fn drop_misplaced_id(object: &mut Map<String, Value>, dialect: Dialect, changes: &mut Changes) {
    let keyword: &str = dialect.id_keyword();
    if misplaces_id(object, dialect)
        && let Some(value) = object.remove(keyword)
    {
        changes.renamed.insert(keyword.to_string(), None);
        changes.dropped.push((keyword.to_string(), value));
    }
}

/// Renames each of `keywords` the model holds inert for `target` in `object` to its inert key.
fn hold_keywords(
    object: &mut Map<String, Value>,
    keywords: impl IntoIterator<Item = &'static str>,
    target: TargetDialect,
) -> Changes {
    let mut changes: Changes = Changes::default();
    for keyword in keywords {
        if is_inert_keyword(target, keyword)
            && let Some(value) = object.remove(keyword)
        {
            let key: String = inert_key(keyword);
            object.insert(key.clone(), value);
            changes.renamed.insert(keyword.to_string(), Some(key));
        }
    }
    changes
}

/// Where the value of `key` holds subschemas, for the walk of `rewrite` over a schema read as
/// `dialect`: by the model's table once [`Rewrite::OwnDraft`] has rewritten the object into the
/// model's shape, and by the model's then the target's (the array form of `items`,
/// `additionalItems`) for the passes that leave it in the target's draft.
fn child_position(key: &str, dialect: Dialect, rewrite: Rewrite) -> Option<SubschemaPosition> {
    let model: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    match rewrite {
        Rewrite::OwnDraft => model.keyword(key).and_then(|k| k.subschemas),
        Rewrite::ArrayItems | Rewrite::Inert => super::anchors::Tables {
            own: model,
            target: Some(dialect),
        }
        .position(key),
    }
}

/// Renames an array `items` of `object` to `prefixItems` and its `additionalItems` to `items`,
/// recording both in `changes`. An `items` that is no array is left as it is.
fn array_items_to_prefix_items(object: &mut Map<String, Value>, changes: &mut Changes) {
    if !object.get("items").is_some_and(Value::is_array) {
        return;
    }
    if let Some(items) = object.remove("items") {
        object.insert("prefixItems".to_string(), items);
        changes
            .renamed
            .insert("items".to_string(), Some("prefixItems".to_string()));
    }
    if let Some(additional) = object.remove("additionalItems") {
        object.insert("items".to_string(), additional);
        changes
            .renamed
            .insert("additionalItems".to_string(), Some("items".to_string()));
    }
}

/// A ref by its number, with how it reads after the conversion when that differs.
type Rewritten = (usize, Option<String>);

/// Rewrites every ref in `root` (`original` converted by [`convert`], which found `walked`) that
/// names a moved location of the standalone, and returns an error for each that names a dropped
/// location, which is one with no schema: `lifted` has the others.
///
/// A ref inside a keyword [`enter`] walked is read only when a ref of the result still names that
/// keyword, so each is rewritten once one does. A keyword none names is put back as written: the
/// converter does not enter it either, so what was renamed there would stay in the document. Its
/// refs still give errors, since the validator resolves them when it reads the standalone.
fn rewrite_refs(
    root: &mut Value,
    original: &Value,
    walked: &Walked,
    lifted: &BTreeSet<String>,
    pass: Pass,
) -> Vec<ReverseCodeGenError> {
    let Walked {
        units,
        refs,
        entered,
        ..
    } = walked;
    let resources: Resources = Resources::of(
        units,
        refs.iter().map(|found: &Found| found.reference.as_str()),
    );
    let mut errors: Vec<ReverseCodeGenError> = Vec::new();
    let rejected: HashSet<String> = rejected_for_id(original, walked, pass);
    let checked: HashSet<usize> = if rejected.is_empty() {
        HashSet::new()
    } else {
        checked_refs(refs, units, &resources, lifted)
    };
    // Each ref that is read.
    let mut queue: VecDeque<Rewritten> = VecDeque::new();
    // Those inside each entered keyword, by its location and their own.
    let mut unread: BTreeMap<(String, String), Vec<Rewritten>> = BTreeMap::new();
    for (index, found) in refs.iter().enumerate() {
        let moved: Option<String> = match destination(found, units, &resources, lifted) {
            Destination::Moved { written, .. }
                if names_container_in_lift(original, lifted, &written, pass.dialect) =>
            {
                errors.push(unrepresentable_ref(found, pass.target));
                None
            }
            Destination::Moved { reference, .. } => Some(reference),
            Destination::Dropped(_) => {
                errors.push(unrepresentable_ref(found, pass.target));
                None
            }
            Destination::Unmoved => None,
        };
        if checked.contains(&index)
            && resources
                .resolve(&found.reference, found.unit, units, lifted)
                .and_then(|(unit, pointer, _)| moved_to(units, unit, &pointer))
                .is_some_and(|(_, written): (Moved, String)| rejected.contains(&written))
        {
            errors.push(unrepresentable_ref(found, pass.target));
        }
        match entered.holder(&found.at) {
            Some(keyword) => unread
                .entry((keyword.to_string(), found.at.clone()))
                .or_default()
                .push((index, moved)),
            None => queue.push_back((index, moved)),
        }
    }
    let mut read: HashSet<(String, String)> = HashSet::new();
    let mut opened: HashSet<String> = HashSet::new();
    while let Some((index, moved)) = queue.pop_front() {
        let found: &Found = &refs[index];
        // None for a ref that a `$ref` beside it hides, which was dropped.
        let Some(reference) = root
            .pointer_mut(&found.at)
            .and_then(|object: &mut Value| object.get_mut(found.keyword))
        else {
            continue;
        };
        if let Some(moved) = moved {
            *reference = Value::String(moved);
        }
        let Some((location, start)) = named_in_result(found, units, &resources, lifted) else {
            continue;
        };
        for value in entered.read_by(&location, start, &mut opened) {
            if read.contains(&value) {
                continue;
            }
            let inside: Vec<(String, String)> = unread
                .range(value.clone()..)
                .map(|(key, _)| key)
                .take_while(|(keyword, at)| *keyword == value.0 && at.starts_with(&value.1))
                .filter(|(_, at)| holds(&value.1, at))
                .cloned()
                .collect();
            for key in inside {
                queue.extend(unread.remove(&key).unwrap_or_default());
            }
            read.insert(value);
        }
    }
    for (keyword, written) in &entered.keywords {
        if !entered.is_data(keyword)
            && !read.contains(&(keyword.clone(), keyword.clone()))
            && let Some(value) = root.pointer_mut(keyword)
            && let Some(as_written) = original.pointer(written)
        {
            *value = as_written.clone();
        }
    }
    errors
}

/// The refs the validator may read, by their index in `refs`: those outside every `$defs` the target
/// does not know, and those in a schema there that one of them names, in turn. All of them once one
/// names no location found here: a plain-name `id` there may still be its target.
fn checked_refs(
    refs: &[Found],
    units: &[Unit],
    resources: &Resources,
    lifted: &BTreeSet<String>,
) -> HashSet<usize> {
    let mut checked: HashSet<usize> = HashSet::new();
    let mut queue: Vec<usize> = Vec::new();
    // The others, by the location of the innermost such `$defs` and their own.
    let mut unchecked: BTreeMap<&str, BTreeMap<&str, Vec<usize>>> = BTreeMap::new();
    for (index, found) in refs.iter().enumerate() {
        match found.unchecked {
            None => queue.push(index),
            Some(end) => unchecked
                .entry(&found.at[..end])
                .or_default()
                .entry(&found.at)
                .or_default()
                .push(index),
        }
    }
    while let Some(index) = queue.pop() {
        checked.insert(index);
        let Some((named, _)) = named_in_result(&refs[index], units, resources, lifted) else {
            return (0..refs.len()).collect();
        };
        let below: String = format!("{named}/");
        for definitions in ancestors(&named) {
            let Some(refs) = unchecked.get_mut(definitions) else {
                continue;
            };
            queue.extend(refs.remove(named.as_str()).unwrap_or_default());
            let inside: Vec<&str> = refs
                .range::<str, _>((Bound::Included(below.as_str()), Bound::Unbounded))
                .map(|(at, _)| *at)
                .take_while(|at: &&str| at.starts_with(&below))
                .collect();
            for at in inside {
                queue.extend(refs.remove(at).unwrap_or_default());
            }
        }
    }
    checked
}

/// The location as written of each schema of `original` that is checked with an identifier that was
/// dropped for being no string: the one that holds it, and those that hold that one as a
/// subschema. A `$ref` to one makes the validator reject every instance, which neither the model
/// nor a document without the identifier does.
fn rejected_for_id(original: &Value, walked: &Walked, pass: Pass) -> HashSet<String> {
    let mut rejected: HashSet<String> = HashSet::new();
    if pass.rewrite == Rewrite::ArrayItems {
        return rejected;
    }
    let suffix: String = format!("/{}", pass.dialect.id_keyword());
    for (location, keyword) in &walked.drops {
        if let Some(holder) = location.strip_suffix(suffix.as_str())
            && !keyword.value.is_string()
        {
            rejected.extend(checked_with(original, holder, pass.dialect));
        }
    }
    rejected
}

/// The JSON Pointers of the schemas of `root` that are checked with the one at `location`, itself
/// included: those it is a subschema of in `dialect`, up to the first keyword the draft does not
/// know or evaluates nothing of (`definitions`, `additionalItems` beside no array `items`).
fn checked_with(root: &Value, location: &str, dialect: Dialect) -> Vec<String> {
    let mut schemas: Vec<String> = vec![String::new()];
    // Whether the last location is a container of schemas, no schema.
    let mut container: bool = false;
    for (token, end) in tokens_of(location).iter().zip(
        location
            .match_indices('/')
            .skip(1)
            .map(|(end, _): (usize, &str)| end)
            .chain([location.len()]),
    ) {
        let at: &str = &location[..end];
        container = !container && {
            let idle: bool = token == "definitions"
                || token == "additionalItems"
                    && !location[..end]
                        .strip_suffix(token.as_str())
                        .and_then(|holder: &str| root.pointer(&format!("{holder}items")))
                        .is_some_and(Value::is_array);
            if idle
                || dialect
                    .keyword(token)
                    .and_then(|keyword| keyword.subschemas)
                    .is_none()
            {
                schemas.clear();
            }
            match child_position(token, dialect, Rewrite::Inert) {
                Some(SubschemaPosition::Array | SubschemaPosition::Map) => true,
                Some(SubschemaPosition::SingleOrArray) => {
                    root.pointer(at).is_some_and(Value::is_array)
                }
                Some(SubschemaPosition::Single) | None => false,
            }
        };
        if !container {
            schemas.push(at.to_string());
        }
    }
    schemas
}

/// The JSON Pointer in the converted standalone of what `found` names once rewritten, and the
/// length of the part its own tokens start after: the location of the resource it names.
fn named_in_result(
    found: &Found,
    units: &[Unit],
    resources: &Resources,
    lifted: &BTreeSet<String>,
) -> Option<(String, usize)> {
    let (unit, pointer, _) = resources.resolve(&found.reference, found.unit, units, lifted)?;
    if units[unit].dropped.is_some() {
        return None;
    }
    let (Moved::To(moved), _) = moved_to(units, unit, &pointer)? else {
        return None;
    };
    let resource: &str = &units[unit].converted;
    Some((format!("{resource}{moved}"), resource.len()))
}

/// Where what a ref names went.
enum Destination {
    /// Nowhere, or it is no location of the standalone.
    Unmoved,
    Moved {
        /// The ref to its new place.
        reference: String,
        /// Its JSON Pointer as written.
        written: String,
    },
    /// It was dropped: the JSON Pointer as written of what to lift so the ref keeps its target.
    Dropped(String),
}

/// Where what `found` names went (see [`rewrite_refs`]).
fn destination(
    found: &Found,
    units: &[Unit],
    resources: &Resources,
    lifted: &BTreeSet<String>,
) -> Destination {
    let Some((unit, pointer, uri)) = resources.resolve(&found.reference, found.unit, units, lifted)
    else {
        return dropped_anchor(found, units, resources, lifted)
            .map_or(Destination::Unmoved, Destination::Dropped);
    };
    // A resource inside a dropped value: its outermost dropped resource root.
    if let Some(hidden) = &units[unit].dropped {
        return Destination::Dropped(hidden.lift.clone());
    }
    match moved_to(units, unit, &pointer) {
        Some((Moved::To(moved), written)) if moved != pointer => Destination::Moved {
            reference: format!("{uri}#{}", pointer_to_fragment(&moved)),
            written,
        },
        // A pointer that crosses a nested `$id` inside the dropped value lifts the outermost such
        // resource root whole, so the rest resolves in that resource.
        Some((Moved::Dropped, written)) => Destination::Dropped(
            resources
                .dropped_root(&written, units, lifted)
                .unwrap_or(written),
        ),
        Some((Moved::To(_), _)) | None => Destination::Unmoved,
    }
}

/// The error for a ref whose target `target` cannot hold. Its pointer names each keyword held inert
/// as the document does.
fn unrepresentable_ref(found: &Found, target: TargetDialect) -> ReverseCodeGenError {
    ReverseCodeGenError::UnrepresentableKeyword {
        dialect: target,
        keyword: found.keyword.to_string(),
        pointer: tokens_of(&found.at).iter().fold(
            String::new(),
            |mut pointer: String, token: &String| {
                pointer.push('/');
                pointer.push_str(&escape_pointer_token(
                    inert_original(target, token).unwrap_or(token),
                ));
                pointer
            },
        ),
    }
}

/// Whether `written` names a container of schemas in a value of `original` that one of `lifted`
/// moves into `$defs`: data as written, where a ref makes the container a schema, but a schema
/// once moved, where it is none.
fn names_container_in_lift(
    original: &Value,
    lifted: &BTreeSet<String>,
    written: &str,
    dialect: Dialect,
) -> bool {
    written
        .match_indices('/')
        .map(|(end, _): (usize, &str)| written.split_at(end))
        .filter(|(outer, _): &(&str, &str)| lifted.contains(*outer))
        .filter_map(|(outer, rest): (&str, &str)| Some((original.pointer(outer)?, rest)))
        .any(|(value, rest): (&Value, &str)| names_schema_container(value, rest, dialect))
}

/// What to lift (as written) for `found` when it names a plain-name anchor declared inside a
/// dropped value and not `lifted` yet. `None` for any other ref.
fn dropped_anchor(
    found: &Found,
    units: &[Unit],
    resources: &Resources,
    lifted: &BTreeSet<String>,
) -> Option<String> {
    let (uri, name): (&str, &str) = found.reference.split_once('#')?;
    if name.is_empty() || name.starts_with('/') {
        return None;
    }
    let named: usize = if uri.is_empty() {
        resources.latest(found.unit, units)
    } else {
        resources.unit_at(&resources.uris(uri, found.unit)?, units, lifted)?
    };
    units[named]
        .anchors
        .get(name)?
        .iter()
        .filter(|(at, hidden): &&(String, Hidden)| !is_lifted(lifted, at, hidden.keyword))
        .min_by_key(|(_, hidden): &&(String, Hidden)| &hidden.order)
        .map(|(_, hidden): &(String, Hidden)| hidden.lift.clone())
}

/// Every ref in the converted standalone `root`, with the schema resource it is read in; its
/// subschemas are found as the walk of `pass` finds them. `unchecked` has the [`Within::unchecked`]
/// of each object with a ref that has one, by its location there.
fn find_refs(
    root: &Value,
    units: &[Unit],
    pass: Pass,
    unchecked: &HashMap<String, usize>,
) -> Vec<Found> {
    let by_converted: HashMap<&str, usize> = units
        .iter()
        .enumerate()
        .filter(|(_, unit): &(usize, &Unit)| unit.dropped.is_none())
        .map(|(index, unit): (usize, &Unit)| (unit.converted.as_str(), index))
        .collect();
    let mut found: Vec<Found> = Vec::new();
    let mut stack: Vec<(&Value, String, usize)> = vec![(root, String::new(), 0)];
    let mut is_root: bool = true;
    while let Some((node, at, unit)) = stack.pop() {
        let root_node: bool = std::mem::take(&mut is_root);
        let Value::Object(object) = node else {
            continue;
        };
        if !root_node && object.contains_key("$schema") {
            continue;
        }
        let unit: usize = match by_converted.get(at.as_str()) {
            Some(&own) if !root_node => own,
            _ => unit,
        };
        found.extend(refs_of(object, &at, (unit, unchecked.get(&at).copied())));
        for (key, child) in object {
            let Some(position) = child_position(key, pass.dialect, pass.rewrite) else {
                continue;
            };
            let at: String = format!("{at}/{}", escape_pointer_token(key));
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    stack.extend(
                        items
                            .iter()
                            .enumerate()
                            .map(|(index, item)| (item, format!("{at}/{index}"), unit)),
                    );
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    stack.extend(entries.iter().map(|(name, entry)| {
                        (entry, format!("{at}/{}", escape_pointer_token(name)), unit)
                    }));
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push((child, at, unit));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
    found
}

/// The [`Unit`]s of a standalone by their URI under the two placeholder document bases (see
/// [`placeholder_bases`]).
struct Resources {
    bases: Placed,
    /// Each unit's URI: the bases themselves for a standalone without an `$id` that resolves, and
    /// `None` for a nested `$id` that does not resolve.
    placed: Vec<Option<Placed>>,
    /// The units with each URI, in order.
    by_uri: HashMap<[String; 2], Vec<usize>>,
    /// The last unit added with each root as written: a lift walks again what was read as part of
    /// a dropped value, or of a value lifted before.
    by_root: HashMap<String, usize>,
}

/// The resource a ref names.
enum Named {
    Unit(usize),
    /// No unit has these URIs (yet).
    Unplaced([String; 2]),
}

impl Resources {
    /// No units, placed under bases `depth` directories deep.
    fn new(depth: usize) -> Self {
        Resources {
            bases: placeholder_bases(depth),
            placed: Vec::new(),
            by_uri: HashMap::new(),
            by_root: HashMap::new(),
        }
    }

    /// The unit that now has the root of `unit`.
    fn latest(&self, unit: usize, units: &[Unit]) -> usize {
        self.by_root
            .get(&units[unit].written)
            .copied()
            .unwrap_or(unit)
    }

    /// Whether `unit` still describes what is at its root: no later one does, and it is in no
    /// dropped value that was `lifted` since.
    fn is_current(&self, unit: usize, units: &[Unit], lifted: &BTreeSet<String>) -> bool {
        let Unit {
            written, dropped, ..
        } = &units[unit];
        self.latest(unit, units) == unit
            && !dropped
                .as_ref()
                .is_some_and(|hidden: &Hidden| is_lifted(lifted, written, hidden.keyword))
    }

    /// The first unit with the URIs `uris`.
    fn unit_at(
        &self,
        uris: &[String; 2],
        units: &[Unit],
        lifted: &BTreeSet<String>,
    ) -> Option<usize> {
        self.by_uri
            .get(uris)?
            .iter()
            .copied()
            .filter(|&unit: &usize| self.is_current(unit, units, lifted))
            .min_by_key(|&unit: &usize| &units[unit].order)
    }

    /// The outermost root (as written) of a resource inside a dropped value that holds the JSON
    /// Pointer `written` (as written), if any.
    fn dropped_root(
        &self,
        written: &str,
        units: &[Unit],
        lifted: &BTreeSet<String>,
    ) -> Option<String> {
        ancestors(written)
            .chain([written])
            .filter_map(|root: &str| self.by_root.get(root).copied())
            .filter(|&unit: &usize| self.is_current(unit, units, lifted))
            .find_map(|unit: usize| Some(units[unit].dropped.as_ref()?.lift.clone()))
    }

    /// `units`, with bases deep enough for `references`, the refs to resolve against them.
    fn of<'a>(units: &'a [Unit], references: impl Iterator<Item = &'a str>) -> Self {
        let ids = units
            .iter()
            .map(|unit: &Unit| (unit.parent, unit.id.as_deref()));
        let mut resources: Resources = Resources::new(depth_of_chains(ids, references));
        resources.add(units);
        resources
    }

    /// Adds the units of `units` past those added before, and returns their URIs.
    fn add(&mut self, units: &[Unit]) -> Vec<[String; 2]> {
        let mut added: Vec<[String; 2]> = Vec::new();
        // A unit comes after the one it is embedded in.
        for (index, unit) in units.iter().enumerate().skip(self.placed.len()) {
            let here: Option<Placed> = match (unit.parent, unit.id.as_deref()) {
                (None, id) => id
                    .and_then(|id: &str| place(&self.bases, id).ok())
                    .or_else(|| Some(self.bases.clone())),
                (Some(parent), Some(id)) => self.placed[parent]
                    .as_ref()
                    .and_then(|from: &Placed| place(from, id).ok()),
                (Some(_), None) => None,
            };
            if let Some(uris) = here.as_ref().map(uri_texts) {
                self.by_uri.entry(uris.clone()).or_default().push(index);
                added.push(uris);
            }
            self.by_root.insert(unit.written.clone(), index);
            self.placed.push(here);
        }
        added
    }

    /// The URIs that `uri`, read in `unit`, resolves to. `None` when it does not resolve.
    fn uris(&self, uri: &str, unit: usize) -> Option<[String; 2]> {
        let placed: Placed = place(self.placed[unit].as_ref()?, uri).ok()?;
        Some(uri_texts(&placed))
    }

    /// The resource a ref read in `unit` names, the JSON Pointer it names there, and its URI part
    /// (empty for a fragment-only ref). `None` for a plain-name fragment and a ref whose URI does
    /// not resolve.
    fn target<'r>(
        &self,
        reference: &'r str,
        unit: usize,
        units: &[Unit],
        lifted: &BTreeSet<String>,
    ) -> Option<(Named, String, &'r str)> {
        if let Some(pointer) = same_document_pointer(reference) {
            let unit: usize = self.latest(unit, units);
            return Some((Named::Unit(unit), pointer.into_owned(), ""));
        }
        let (uri, fragment): (&str, &str) = reference.split_once('#').unwrap_or((reference, ""));
        if uri.is_empty() {
            return None;
        }
        let pointer: String = fragment_to_pointer(fragment)?.into_owned();
        if !(pointer.is_empty() || pointer.starts_with('/')) {
            return None;
        }
        let uris: [String; 2] = self.uris(uri, unit)?;
        let named: Named = match self.unit_at(&uris, units, lifted) {
            Some(named) => Named::Unit(named),
            None => Named::Unplaced(uris),
        };
        Some((named, pointer, uri))
    }

    /// What `found` lacks to name anything: `None` when it names a location, or never can.
    fn missing(&self, found: &Found, units: &[Unit], lifted: &BTreeSet<String>) -> Option<Missing> {
        match self.target(&found.reference, found.unit, units, lifted) {
            Some((Named::Unplaced(uris), _, _)) => Some(Missing::Resource(uris)),
            Some((Named::Unit(_), _, _)) => None,
            None => {
                let (_, name): (&str, &str) = found.reference.split_once('#')?;
                Some(Missing::Anchor(name.to_string()))
            }
        }
    }

    /// [`Resources::target`] when it is a unit of the standalone.
    fn resolve<'r>(
        &self,
        reference: &'r str,
        unit: usize,
        units: &[Unit],
        lifted: &BTreeSet<String>,
    ) -> Option<(usize, String, &'r str)> {
        match self.target(reference, unit, units, lifted)? {
            (Named::Unit(unit), pointer, uri) => Some((unit, pointer, uri)),
            (Named::Unplaced(_), _, _) => None,
        }
    }
}

/// Where the JSON Pointer `pointer` (old, relative to the resource of `unit`) went, relative to
/// the same resource, and its JSON Pointer as written in the standalone: the deepest recorded
/// location that holds it decides, and one that is the root of a nested resource hands the
/// rest of the pointer to that resource. `None` when nothing holds it (never for a unit
/// [`convert`] built, which records its root).
fn moved_to(units: &[Unit], unit: usize, pointer: &str) -> Option<(Moved, String)> {
    let mut unit: usize = unit;
    let mut pointer: String = pointer.to_string();
    let mut prefix: String = String::new();
    loop {
        let current: &Unit = &units[unit];
        let mut holder: &str = &pointer;
        let location: &Moved = loop {
            if let Some(location) = current.moves.get(holder) {
                break location;
            }
            holder = &holder[..holder.rfind('/')?];
        };
        let rest: &str = &pointer[holder.len()..];
        if let (false, Some(&child), Moved::To(new)) =
            (rest.is_empty(), current.resources.get(holder), location)
        {
            prefix.push_str(new);
            let rest: String = rest.to_string();
            unit = child;
            pointer = rest;
            continue;
        }
        let written: String = format!("{}{pointer}", current.written);
        return Some(match location {
            Moved::To(new) => (Moved::To(format!("{prefix}{new}{rest}")), written),
            Moved::Dropped => (Moved::Dropped, written),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Dialect, Pass, Rewrite, convert};
    use crate::json_schema::{
        JsonSchema, JsonSchemaParseError, JsonSchemaSettings, JsonType, Schema, SpecVersion,
    };
    use crate::reverse_code_gen::{
        GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator,
        TargetDialect,
    };
    use serde_json::{Value, json};
    use std::collections::BTreeSet;

    const DRAFT_04: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT_06: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT_2019_09: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

    const TARGETS: [TargetDialect; 5] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
    ];

    /// `standalone` inlined as the root property `s` of an object
    /// schema written for `target`.
    fn generated(
        target: TargetDialect,
        standalone: &Value,
    ) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
        // By serde, which reads no draft: `Schema` would check the keywords as 2020-12.
        let parsed: JsonSchema = serde_json::from_value(standalone.clone()).expect("a schema");
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(target),
            ..ReverseCodeGenSettings::default()
        });
        let inlined: JsonSchema = generator.inline_subschema(parsed);
        let root: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: [("s".to_string(), inlined.into())].into_iter().collect(),
            ..JsonSchema::default()
        };
        generator.into_root_schema(root)
    }

    /// The document written for `target` with `standalone` inlined.
    fn document(
        target: TargetDialect,
        standalone: &Value,
    ) -> Result<Value, Vec<ReverseCodeGenError>> {
        generated(target, standalone).map(|generated: GeneratedSchema| generated.to_value())
    }

    /// The model (2020-12) with `standalone` inlined, written for `target`.
    fn model(target: TargetDialect, standalone: &Value) -> Value {
        let generated: GeneratedSchema = generated(target, standalone).expect("generated");
        serde_json::to_value(generated.schema()).expect("json")
    }

    /// For each target, whether each `{"s": instance}` is valid against the model and against
    /// the document, in that order.
    fn verdicts(standalone: &Value, instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
        TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let generated: GeneratedSchema = generated(*target, standalone).expect("generated");
                let model: Value = serde_json::to_value(generated.schema()).expect("json");
                let document: Value = generated.to_value();
                [&model, &document].map(|schema: &Value| {
                    let schema: Schema =
                        Schema::try_from(schema.to_string().as_str()).expect("a schema");
                    instances
                        .iter()
                        .map(|instance: &Value| {
                            crate::validate(&schema, &json!({"s": instance})).is_ok()
                        })
                        .collect()
                })
            })
            .collect()
    }

    /// For each target, whether each instance is valid against `standalone` itself, then
    /// whether each `{"s": instance}` is valid against the model and against the document.
    fn verdicts_beside_original(standalone: &Value, instances: &[Value]) -> Vec<[Vec<bool>; 3]> {
        let original: Schema = Schema::try_from(standalone.to_string().as_str()).expect("a schema");
        let own: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| crate::validate(&original, instance).is_ok())
            .collect();
        verdicts(standalone, instances)
            .into_iter()
            .map(|[model, document]: [Vec<bool>; 2]| [own.clone(), model, document])
            .collect()
    }

    /// The targets below 2020-12, whose drafts define no `prefixItems`.
    const TARGETS_BELOW_2020_12: [TargetDialect; 4] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
    ];

    /// [`verdicts_beside_target_reading_on`] the targets below 2020-12.
    fn verdicts_beside_target_reading(
        standalone: &Value,
        instances: &[Value],
    ) -> Vec<[Vec<bool>; 3]> {
        verdicts_beside_target_reading_on(&TARGETS_BELOW_2020_12, standalone, instances)
    }

    /// For each of `targets`, whether each instance is valid against `standalone` read
    /// in that target's draft (as `inline_subschema` reads a standalone without `$schema`), then
    /// whether each `{"s": instance}` is valid against the model and against the document.
    fn verdicts_beside_target_reading_on(
        targets: &[TargetDialect],
        standalone: &Value,
        instances: &[Value],
    ) -> Vec<[Vec<bool>; 3]> {
        targets
            .iter()
            .map(|target: &TargetDialect| {
                let mut read: Value = standalone.clone();
                if let (Value::Object(object), Some(uri)) = (&mut read, target.schema_uri()) {
                    object.insert("$schema".to_string(), json!(uri));
                }
                let read: Schema = Schema::try_from(read.to_string().as_str()).expect("a schema");
                let own: Vec<bool> = instances
                    .iter()
                    .map(|instance: &Value| crate::validate(&read, instance).is_ok())
                    .collect();
                let generated: GeneratedSchema = generated(*target, standalone).expect("generated");
                let model: Value = serde_json::to_value(generated.schema()).expect("json");
                let document: Value = generated.to_value();
                let [model, document]: [Vec<bool>; 2] =
                    [&model, &document].map(|schema: &Value| {
                        let schema: Schema =
                            Schema::try_from(schema.to_string().as_str()).expect("a schema");
                        instances
                            .iter()
                            .map(|instance: &Value| {
                                crate::validate(&schema, &json!({"s": instance})).is_ok()
                            })
                            .collect()
                    });
                [own, model, document]
            })
            .collect()
    }

    /// Every draft, oldest first.
    const DRAFTS: [TargetDialect; 9] = [
        TargetDialect::Draft00,
        TargetDialect::Draft01,
        TargetDialect::Draft02,
        TargetDialect::Draft03,
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
    ];

    /// `body` with the `$schema` of `draft`.
    fn in_draft(draft: TargetDialect, body: &Value) -> Value {
        let mut body: Value = body.clone();
        body["$schema"] = json!(draft.schema_uri());
        body
    }

    /// The document written for `target` with `body` as the root.
    fn root_document(
        target: TargetDialect,
        body: &Value,
    ) -> Result<Value, Vec<ReverseCodeGenError>> {
        let body: JsonSchema = serde_json::from_value(body.clone()).expect("a schema");
        SchemaGenerator::new(ReverseCodeGenSettings::builder().dialect(target).build())
            .into_root_schema(body)
            .map(|generated: GeneratedSchema| generated.to_value())
            .map_err(|errors| errors.into_iter().collect())
    }

    /// Asserts that `body`, as the root in each of `drafts`, accepts and rejects the same
    /// `instances` in that draft as in the document written for the draft and each later one.
    #[track_caller]
    fn assert_root_keeps_its_draft(drafts: &[TargetDialect], body: &Value, instances: &[Value]) {
        let accepted = |schema: &Value| -> Vec<bool> {
            let schema: Schema = Schema::try_from(schema.to_string().as_str()).expect("a schema");
            instances
                .iter()
                .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
                .collect()
        };
        let mut expected: Vec<(String, Vec<bool>)> = Vec::new();
        let mut actual: Vec<(String, Vec<bool>)> = Vec::new();
        for draft in drafts {
            let body: Value = in_draft(*draft, body);
            for target in DRAFTS.iter().skip_while(|target| *target != draft) {
                let written: Value = root_document(*target, &body)
                    .unwrap_or_else(|errors| panic!("{draft:?} to {target:?}: {errors:?}"));
                let name: String = format!("{draft:?} to {target:?}: {written}");
                expected.push((name.clone(), accepted(&body)));
                actual.push((name, accepted(&written)));
            }
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_body_of_drafts_0_to_2_is_read_in_its_draft() {
        assert_root_keeps_its_draft(
            &DRAFTS[..3],
            &json!({
                "minimum": 3, "minimumCanEqual": false, "const": 5, "exclusiveMinimum": 9,
                "properties": {"a": {"type": "integer"}, "b": {"optional": true}}
            }),
            &[
                json!(3),
                json!(4),
                json!({"a": 1}),
                json!({"b": 1}),
                json!({"a": "x"}),
            ],
        );
    }

    #[test]
    fn a_root_body_of_draft_3_is_read_in_its_draft() {
        assert_root_keeps_its_draft(
            &DRAFTS[3..4],
            &json!({
                "id": "http://example.com/r", "divisibleBy": 2, "multipleOf": 5,
                "disallow": "string", "minimum": 2, "exclusiveMinimum": true,
                "properties": {"a": {"required": true}}
            }),
            &[json!(2), json!(4), json!("x"), json!({}), json!({"a": 1})],
        );
    }

    #[test]
    fn the_boolean_bounds_of_a_root_body_stay_exclusive() {
        assert_root_keeps_its_draft(
            &DRAFTS[3..5],
            &json!({
                "minimum": 3, "exclusiveMinimum": true, "maximum": 9, "exclusiveMaximum": false
            }),
            &[json!(3), json!(4), json!(9), json!(10)],
        );
    }

    #[test]
    fn the_later_keywords_of_a_root_body_are_ignored() {
        assert_root_keeps_its_draft(
            &DRAFTS[4..8],
            &json!({
                "const": 1, "if": {"type": "string"}, "then": false, "contains": {"const": 7},
                "prefixItems": [{"type": "null"}], "dependentRequired": {"a": ["b"]}
            }),
            &[
                json!(1),
                json!(2),
                json!("x"),
                json!([7]),
                json!([null, 7]),
                json!({"a": 1}),
            ],
        );
    }

    #[test]
    fn the_array_items_of_a_root_body_stay_a_tuple() {
        for id in [
            json!({}),
            json!({"id": "http://example.com/r", "$id": "http://example.com/r"}),
        ] {
            let mut body: Value = id;
            body["items"] = json!([{"type": "string"}, {"$ref": "#/items/0"}]);
            body["additionalItems"] = json!(false);
            assert_root_keeps_its_draft(
                &DRAFTS[3..8],
                &body,
                &[
                    json!(["a", "b"]),
                    json!(["a", 1]),
                    json!([1]),
                    json!(["a", "b", "c"]),
                ],
            );
        }
    }

    #[test]
    fn what_a_ref_hides_in_a_root_body_stays_hidden() {
        assert_root_keeps_its_draft(
            &DRAFTS[4..8],
            &json!({
                "$ref": "#/definitions/A", "minimum": 5,
                "properties": {"x": {"type": "null"}, "y": {"type": "string"}},
                "definitions": {"A": {"properties": {"z": {"$ref": "#/properties/y"}}}}
            }),
            &[
                json!(1),
                json!({"x": 1}),
                json!({"z": "a"}),
                json!({"z": 1}),
            ],
        );
    }

    #[test]
    fn a_resource_of_an_older_draft_in_a_root_body_is_read_in_its_draft() {
        for (draft, exclusive) in [
            (TargetDialect::Draft02, json!({"minimumCanEqual": false})),
            (TargetDialect::Draft04, json!({"exclusiveMinimum": true})),
        ] {
            let mut resource: Value = in_draft(draft, &exclusive);
            resource["id"] = json!("http://example.com/r");
            resource["minimum"] = json!(3);
            assert_root_keeps_its_draft(
                &DRAFTS[4..5],
                &json!({
                    "properties": {"x": {"$ref": "http://example.com/r"}},
                    "definitions": {"R": resource}
                }),
                &[json!({"x": 3}), json!({"x": 4})],
            );
        }
    }

    /// The reasons of the [`ReverseCodeGenError::InvalidSchema`]s of `written`, and any other error
    /// as it prints.
    fn reasons(written: Result<Value, Vec<ReverseCodeGenError>>) -> Vec<String> {
        written
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|error: ReverseCodeGenError| match error {
                ReverseCodeGenError::InvalidSchema { reason, .. } => reason,
                other => other.to_string(),
            })
            .collect()
    }

    /// For each target among drafts 4 to 7, what [`reasons`] gives for `body`: as the root in that
    /// draft, inlined in it, and inlined without a `$schema`.
    fn dangling_reasons(body: &Value) -> Vec<[Vec<String>; 3]> {
        DRAFTS[4..7]
            .iter()
            .map(|target: &TargetDialect| {
                let marked: Value = in_draft(*target, body);
                [
                    reasons(root_document(*target, &marked)),
                    reasons(document(*target, &marked)),
                    reasons(document(*target, body)),
                ]
            })
            .collect()
    }

    #[test]
    fn a_ref_that_names_nothing_in_a_keyword_a_ref_hides_is_an_error() {
        let reason: String = "$ref \"#/nope\" at /properties/x (\"json-schema:///#/nope\") points at a value that is not a schema"
            .to_string();
        let expected: Vec<[Vec<String>; 3]> =
            vec![[vec![reason.clone()], vec![reason.clone()], vec![reason]]; 3];
        let actual: Vec<[Vec<String>; 3]> = dangling_reasons(&json!({
            "$ref": "#/definitions/A",
            "properties": {"x": {"$ref": "#/nope"}},
            "definitions": {"A": {}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_that_names_nothing_in_an_ignored_keyword_is_an_error() {
        let reason: String = "$ref \"#/nope\" at /additionalItems (\"json-schema:///#/nope\") points at a value that is not a schema"
            .to_string();
        // Without `$schema` the document keeps the keyword as written, ref included.
        let expected: Vec<[Vec<String>; 3]> = vec![[vec![reason.clone()], vec![reason], vec![]]; 3];
        let actual: Vec<[Vec<String>; 3]> =
            dangling_reasons(&json!({"additionalItems": {"$ref": "#/nope"}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_document_keeps_an_ignored_ref_that_names_nothing_without_schema() {
        let expected: Vec<[Vec<bool>; 2]> = vec![[vec![false], vec![false]]; 3];
        let actual: Vec<[Vec<bool>; 2]> = verdicts_beside_target_reading_on(
            &DRAFTS[4..7],
            &json!({"additionalItems": {"$ref": "#/nope"}}),
            &[json!(1)],
        )
        .into_iter()
        .map(|[own, _, document]: [Vec<bool>; 3]| [own, document])
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_another_document_in_a_dropped_keyword_is_no_error() {
        let expected: Vec<[Vec<String>; 3]> = vec![[vec![], vec![], vec![]]; 3];
        let actual: Vec<[Vec<String>; 3]> = dangling_reasons(&json!({
            "additionalItems": {"$ref": "http://example.com/other#/definitions/a"}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_that_names_nothing_in_a_schema_that_moves_stays() {
        let expected: Vec<[Vec<String>; 3]> = vec![[vec![], vec![], vec![]]; 3];
        let actual: Vec<[Vec<String>; 3]> = dangling_reasons(&json!({
            "properties": {"a": {"$ref": "#/additionalItems"}},
            "additionalItems": {"$ref": "#/nope"}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_without_schema_beside_an_array_items_is_ignored_below_2020_12() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 4];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading(
            &json!({"prefixItems": [{"type": "integer"}], "items": [{"type": "string"}]}),
            &[json!(["x"]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    /// For each target below 2020-12, `standalone` as the document written with it inlined
    /// holds it: in place at `s`, or in the definition `Inlined` it was hoisted into.
    fn inlined_below_2020_12(standalone: &Value) -> Vec<Value> {
        TARGETS_BELOW_2020_12
            .iter()
            .map(|target: &TargetDialect| {
                let document: Value = document(*target, standalone).expect("a document");
                ["definitions", "$defs"]
                    .iter()
                    .find_map(|container: &&str| document[*container].get("Inlined").cloned())
                    .unwrap_or_else(|| document["properties"]["s"].clone())
            })
            .collect()
    }

    #[test]
    fn a_prefix_items_without_schema_beside_an_array_items_is_kept_as_written_below_2020_12() {
        let standalone: Value =
            json!({"prefixItems": [{"type": "integer"}], "items": [{"type": "string"}]});
        let expected: Vec<Value> = vec![standalone.clone(); 4];
        let actual: Vec<Value> = inlined_below_2020_12(&standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_without_schema_alone_is_ignored_below_2020_12() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, true, false],
                vec![true, true, false],
                vec![true, true, false]
            ];
            4
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading(
            &json!({"type": "array", "prefixItems": [{"type": "string"}]}),
            &[json!([1]), json!(["a"]), json!({})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_without_schema_alone_is_kept_as_written_below_2020_12() {
        let standalone: Value = json!({"prefixItems": [{"type": "string"}]});
        let expected: Vec<Value> = vec![standalone.clone(); 4];
        let actual: Vec<Value> = inlined_below_2020_12(&standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_without_schema_is_inert_in_the_draft_07_model() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {
                "json-schema-rs:inert:prefixItems": [{"type": "integer"}],
                "prefixItems": [{"type": "string"}]
            }}
        });
        let actual: Value = model(
            TargetDialect::Draft07,
            &json!({"prefixItems": [{"type": "integer"}], "items": [{"type": "string"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_without_schema_asserts_on_a_2020_12_target() {
        let expected: Vec<bool> = vec![false, true];
        let generated: GeneratedSchema = generated(
            TargetDialect::Draft202012,
            &json!({"prefixItems": [{"type": "string"}]}),
        )
        .expect("generated");
        let schema: Schema =
            Schema::try_from(generated.to_value().to_string().as_str()).expect("a schema");
        let actual: Vec<bool> = [json!([1]), json!(["a"])]
            .iter()
            .map(|instance: &Value| crate::validate(&schema, &json!({"s": instance})).is_ok())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_values_of_a_prefix_items_without_schema_are_kept_as_written_on_draft_04() {
        let standalone: Value = json!({"prefixItems": [true, {"const": 1}, {"items": [false]}]});
        let expected: Value = standalone.clone();
        let actual: Value =
            document(TargetDialect::Draft04, &standalone).expect("a document")["properties"]["s"]
                .clone();
        assert_eq!(expected, actual);
    }

    /// A schema without `$schema` whose `x` names its `prefixItems`.
    fn ref_into_a_prefix_items_without_schema() -> Value {
        json!({
            "prefixItems": [{"type": "string"}],
            "properties": {"x": {"$ref": "#/prefixItems/0"}}
        })
    }

    #[test]
    fn a_ref_into_a_prefix_items_without_schema_keeps_its_schema_below_2020_12() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, false, true],
                vec![true, false, true],
                vec![true, false, true]
            ];
            4
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading(
            &ref_into_a_prefix_items_without_schema(),
            &[json!({"x": "a"}), json!({"x": 1}), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_prefix_items_without_schema_is_kept_as_written_below_2020_12() {
        // Hoisted into `Inlined` beside the ref, which follows it there.
        let expected: Vec<Value> = ["definitions", "definitions", "definitions", "$defs"]
            .iter()
            .map(|container: &&str| {
                json!({
                    "prefixItems": [{"type": "string"}],
                    "properties": {"x": {"$ref": format!("#/{container}/Inlined/prefixItems/0")}}
                })
            })
            .collect();
        let actual: Vec<Value> = inlined_below_2020_12(&ref_into_a_prefix_items_without_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_is_an_unknown_field_to_strict_ingestion_below_2020_12() {
        let versions: [SpecVersion; 4] = [
            SpecVersion::Draft04,
            SpecVersion::Draft06,
            SpecVersion::Draft07,
            SpecVersion::Draft201909,
        ];
        let expected: Vec<Vec<String>> = vec![vec!["prefixItems".to_string()]; 8];
        let actual: Vec<Vec<String>> = versions
            .iter()
            .flat_map(|version: &SpecVersion| {
                let forced: JsonSchemaSettings = JsonSchemaSettings::builder()
                    .disallow_unknown_fields(true)
                    .default_spec_version(*version)
                    .build();
                let strict: JsonSchemaSettings = JsonSchemaSettings::builder()
                    .disallow_unknown_fields(true)
                    .build();
                let with_schema: Value = json!({
                    "$schema": version.schema_uri(),
                    "prefixItems": [{"type": "string"}]
                });
                [
                    Schema::new_from_str(r#"{"prefixItems": [{"type": "string"}]}"#, &forced),
                    Schema::new_from_str(&with_schema.to_string(), &strict),
                ]
            })
            .map(|parsed| {
                parsed.err().map_or_else(Vec::new, |errors| {
                    errors
                        .into_iter()
                        .map(|error: JsonSchemaParseError| match error {
                            JsonSchemaParseError::UnknownField { key, .. } => key,
                            other => other.to_string(),
                        })
                        .collect()
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_prefix_items_beside_an_array_items_keeps_its_schema_below_2020_12() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, false, true, false],
                vec![true, false, true, false],
                vec![true, false, true, false]
            ];
            4
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading(
            &json!({
                "prefixItems": [{"type": "string"}],
                "items": [{"type": "integer"}],
                "properties": {"x": {"$ref": "#/prefixItems/0"}}
            }),
            &[json!({"x": "a"}), json!({"x": 1}), json!([1]), json!(["a"])],
        );
        assert_eq!(expected, actual);
    }

    /// A draft-7 tuple: one integer, then nothing else.
    fn draft_07_tuple() -> Value {
        json!({"$schema": DRAFT_07, "items": [{"type": "integer"}], "additionalItems": false})
    }

    #[test]
    fn a_draft_07_tuple_becomes_prefix_items_in_the_model() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {"prefixItems": [{"type": "integer"}], "items": false}}
        });
        let actual: Value = model(TargetDialect::Draft202012, &draft_07_tuple());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_07_tuple_is_written_as_a_tuple_on_every_target() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(json!({
                "$schema": DRAFT_04,
                "type": "object",
                "properties": {"s": {
                    "items": [{"type": "number", "multipleOf": 1}],
                    "additionalItems": false
                }}
            })),
            Ok(json!({
                "$schema": "http://json-schema.org/draft-06/schema#",
                "type": "object",
                "properties": {"s": {"items": [{"type": "integer"}], "additionalItems": false}}
            })),
            Ok(json!({
                "$schema": DRAFT_07,
                "type": "object",
                "properties": {"s": {"items": [{"type": "integer"}], "additionalItems": false}}
            })),
            Ok(json!({
                "$schema": DRAFT_2019_09,
                "type": "object",
                "properties": {"s": {"items": [{"type": "integer"}], "additionalItems": false}}
            })),
            Ok(json!({
                "$schema": DRAFT_2020_12,
                "type": "object",
                "properties": {"s": {"prefixItems": [{"type": "integer"}], "items": false}}
            })),
        ];
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = TARGETS
            .iter()
            .map(|target: &TargetDialect| document(*target, &draft_07_tuple()))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_07_tuple_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 2]> = vec![
            [
                vec![true, true, false, false],
                vec![true, true, false, false]
            ];
            5
        ];
        let actual: Vec<[Vec<bool>; 2]> = verdicts(
            &draft_07_tuple(),
            &[json!([]), json!([1]), json!([1, 2]), json!(["a"])],
        );
        assert_eq!(expected, actual);
    }

    /// A 2019-09 schema with a `$dynamicAnchor`, which is not a keyword in 2019-09.
    fn draft_2019_09_dynamic_anchor() -> Value {
        json!({"$schema": DRAFT_2019_09, "$dynamicAnchor": "node", "type": "integer"})
    }

    #[test]
    fn a_dynamic_anchor_of_a_draft_2019_09_schema_is_dropped_on_every_target() {
        let expected: Vec<Option<Value>> = vec![
            Some(json!({"type": "number", "multipleOf": 1})),
            Some(json!({"type": "integer"})),
            Some(json!({"type": "integer"})),
            Some(json!({"type": "integer"})),
            Some(json!({"type": "integer"})),
        ];
        let actual: Vec<Option<Value>> = TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                document(*target, &draft_2019_09_dynamic_anchor())
                    .ok()
                    .map(|document: Value| document["properties"]["s"].clone())
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_of_a_2020_12_schema_is_kept() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"$dynamicAnchor": "node", "type": "integer"}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": DRAFT_2020_12, "$dynamicAnchor": "node", "type": "integer"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_const_is_dropped() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {"type": "integer"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": DRAFT_04, "const": 1, "type": "integer"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_prefix_items_of_a_draft_07_schema_is_dropped_on_a_draft_07_target() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {"s": {"type": "array"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"$schema": DRAFT_07, "type": "array", "prefixItems": [{"type": "integer"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_additional_items_of_a_2020_12_schema_is_dropped_on_a_draft_07_target() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {"s": {"items": {"type": "integer"}}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"$schema": DRAFT_2020_12, "items": {"type": "integer"}, "additionalItems": false}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_additional_items_beside_a_single_items_is_dropped() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {"items": {"type": "integer"}}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": DRAFT_07, "items": {"type": "integer"}, "additionalItems": false}),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-7 schema whose `$ref` has a `minLength` sibling, which draft 7 ignores.
    fn draft_07_ref_with_sibling() -> Value {
        json!({
            "$schema": DRAFT_07,
            "definitions": {"A": {"type": "string"}},
            "$ref": "#/definitions/A",
            "minLength": 3
        })
    }

    #[test]
    fn a_sibling_of_a_draft_07_ref_is_dropped() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"A": {"type": "string"}},
            "properties": {"s": {"$ref": "#/$defs/A"}}
        });
        let actual: Value = model(TargetDialect::Draft202012, &draft_07_ref_with_sibling());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_07_ref_with_a_sibling_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 2]> = vec![[vec![true, false], vec![true, false]]; 5];
        let actual: Vec<[Vec<bool>; 2]> =
            verdicts(&draft_07_ref_with_sibling(), &[json!("ab"), json!(1)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_sibling_of_a_2019_09_ref_is_kept() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"A": {"type": "string"}},
            "properties": {"s": {"$ref": "#/$defs/A", "minLength": 3}}
        });
        let mut standalone: Value = draft_07_ref_with_sibling();
        standalone["$schema"] = json!(DRAFT_2019_09);
        let actual: Value = model(TargetDialect::Draft202012, &standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_tuple_entry_follows_it_into_prefix_items() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {
                "prefixItems": [{"type": "integer"}],
                "properties": {"x": {"$ref": "#/$defs/Inlined/prefixItems/0"}}
            }},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "items": [{"type": "integer"}],
                "properties": {"x": {"$ref": "#/items/0"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_additional_items_follows_it_into_items() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {
                "prefixItems": [true],
                "items": {"type": "string"},
                "properties": {"x": {"$ref": "#/$defs/Inlined/items"}}
            }},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "items": [true],
                "additionalItems": {"type": "string"},
                "properties": {"x": {"$ref": "#/additionalItems"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_definition_follows_its_tuple_entry() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"A": {"prefixItems": [{"type": "integer"}]}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A/prefixItems/0"}}}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "definitions": {"A": {"items": [{"type": "integer"}]}},
                "properties": {"x": {"$ref": "#/definitions/A/items/0"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_an_unknown_keyword_moves_its_subschema_into_defs() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"prefixItems-0": {"type": "integer"}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/prefixItems-0"}}}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_to_an_unknown_prefix_items(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_inside_a_nested_resource_follows_that_resource() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$id": "https://example.com/r.json",
                "prefixItems": [{"type": "integer"}],
                "properties": {"y": {"$ref": "#/prefixItems/0"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "properties": {"r": {
                    "$id": "https://example.com/r.json",
                    "items": [{"type": "integer"}],
                    "properties": {"y": {"$ref": "#/items/0"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_inside_a_nested_draft_04_resource_follows_that_resource() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$id": "https://example.com/r.json",
                "prefixItems": [{"type": "integer"}],
                "properties": {"y": {"$ref": "#/prefixItems/0"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_04,
                "properties": {"r": {
                    "id": "https://example.com/r.json",
                    "items": [{"type": "integer"}],
                    "properties": {"y": {"$ref": "#/items/0"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_dollar_id_starts_no_resource_and_is_dropped() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "prefixItems": [{"type": "integer"}],
                "properties": {"y": {"$ref": "#/$defs/Inlined/properties/r/prefixItems/0"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_04,
                "properties": {"r": {
                    "$id": "https://example.com/r.json",
                    "items": [{"type": "integer"}],
                    "properties": {"y": {"$ref": "#/properties/r/items/0"}}
                }}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_standalone_named_by_dollar_id_is_read_in_draft_04() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {"prefixItems": [{"type": "integer"}]}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_04,
                "$id": "https://example.com/s.json",
                "items": [{"type": "integer"}]
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_dollar_id_fragment_is_dropped_and_declares_no_anchor() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"A": {"type": "integer"}},
            "properties": {"s": {"properties": {"r": {"$ref": "#a"}}}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_04,
                "properties": {"r": {"$ref": "#a"}},
                "definitions": {"A": {"$id": "#a", "type": "integer"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_subschema_with_its_own_schema_keyword_is_left_as_written() {
        let nested: Value = json!({
            "$schema": DRAFT_07,
            "$id": "https://example.com/n.json",
            "prefixItems": [{"type": "integer"}]
        });
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"n": nested.clone()}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": DRAFT_2019_09, "properties": {"n": nested}}),
        );
        assert_eq!(expected, actual);
    }

    /// The `$schema` of each draft this crate knows from draft 4 on, except draft 5.
    const KNOWN_SCHEMAS: [&str; 5] = [
        DRAFT_04,
        "http://json-schema.org/draft-06/schema#",
        DRAFT_07,
        DRAFT_2019_09,
        DRAFT_2020_12,
    ];

    #[test]
    fn a_nested_schema_keyword_beside_a_dollar_id_is_ignored_on_draft_04() {
        let instances: [Value; 2] = [json!(["x"]), json!([1])];
        let read: Vec<bool> = vec![true, false];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = vec![vec![[read.clone(), read.clone(), read]]; 10];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = KNOWN_SCHEMAS
            .iter()
            .flat_map(|schema: &&str| {
                let nested: Value =
                    json!({"$schema": schema, "$id": "https://example.com/n", "type": "string"});
                [
                    json!({"items": nested}),
                    json!({"items": {"$ref": "#/definitions/N"}, "definitions": {"N": nested}}),
                ]
            })
            .map(|standalone: Value| {
                verdicts_beside_target_reading_on(
                    &[TargetDialect::Draft04],
                    &standalone,
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Draft 4 reads the subschema in draft 4, against the base around it: a ref below its `$id`
    /// names the root's definition, and its `prefixItems` is unknown.
    #[test]
    fn a_nested_schema_keyword_beside_a_dollar_id_switches_neither_draft_nor_base_on_draft_04() {
        let read: Vec<bool> = vec![true, false];
        let expected: Vec<[Vec<bool>; 3]> = vec![[read.clone(), read.clone(), read]];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft04],
            &json!({
                "properties": {"p": {
                    "$schema": DRAFT_2020_12,
                    "$id": "https://example.com/n",
                    "prefixItems": [{"type": "boolean"}],
                    "items": {"$ref": "#/definitions/A"},
                    "definitions": {"A": {"type": "integer"}}
                }},
                "definitions": {"A": {"type": "string"}}
            }),
            &[json!({"p": ["x"]}), json!({"p": [1]})],
        );
        assert_eq!(expected, actual);
    }

    /// The converter reports a `$schema` that opens no resource unless it names the target's own
    /// draft, so one that names another known draft is dropped and that one is kept.
    #[test]
    fn a_nested_schema_keyword_that_opens_no_resource_is_dropped_unless_it_names_the_target() {
        let expected: Vec<Value> = [
            DRAFT_04,
            "http://json-schema.org/draft-06/schema#",
            DRAFT_07,
        ]
        .into_iter()
        .flat_map(|own: &str| {
            KNOWN_SCHEMAS.map(|schema: &str| {
                if schema == own {
                    json!({"items": {"$schema": schema, "type": "string"}})
                } else {
                    json!({"items": {"type": "string"}})
                }
            })
        })
        .collect();
        let actual: Vec<Value> = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
        ]
        .into_iter()
        .flat_map(|target: TargetDialect| {
            KNOWN_SCHEMAS.map(|schema: &str| {
                let written: Value = document(
                    target,
                    &json!({"items": {"$schema": schema, "type": "string"}}),
                )
                .expect("a document");
                written["properties"]["s"].clone()
            })
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_schema_keyword_beside_a_dollar_id_leaves_no_inert_key_on_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_04,
            "type": "object",
            "properties": {"s": {"items": {
                "$id": "https://example.com/n",
                "prefixItems": [{"type": "string"}]
            }}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &json!({"items": {
                "$schema": DRAFT_2020_12,
                "$id": "https://example.com/n",
                "prefixItems": [{"type": "string"}]
            }}),
        );
        assert_eq!(expected, actual);
    }

    /// The draft-4 `id` opens a draft 7 resource, in an unknown keyword a ref enters.
    #[test]
    fn an_embedded_resource_a_ref_leads_to_is_named_by_its_id_beside_a_dollar_id_on_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_04,
            "type": "object",
            "properties": {"s": {"$ref": "#/definitions/Inlined"}},
            "definitions": {"Inlined": {
                "prefixItems": [{"definitions": {"A": {
                    "$id": "https://example.com/n",
                    "id": "b",
                    "enum": ["c"]
                }}}],
                "items": {"$ref": "#/definitions/Inlined/prefixItems/0"}
            }}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &json!({
                "prefixItems": [{"definitions": {"A": {
                    "$schema": DRAFT_07,
                    "$id": "https://example.com/n",
                    "id": "b",
                    "const": "c"
                }}}],
                "items": {"$ref": "#/prefixItems/0"}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_nested_schema_keyword_is_reported_on_draft_04() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft04,
                keyword: "$schema".to_string(),
                pointer: "/properties/s/items".to_string(),
            }]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft04,
            &json!({"items": {
                "$schema": "https://example.com/meta",
                "$id": "https://example.com/n",
                "type": "string"
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_resource_keeps_its_schema_keyword_and_its_draft_07_shape() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {
                "$schema": DRAFT_07,
                "$id": "https://example.com/s.json",
                "items": [{"type": "integer"}]
            }}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "$id": "https://example.com/s.json",
                "items": [{"type": "integer"}]
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_id_read_by_serde_names_a_resource_kept_whole() {
        let standalone: JsonSchema = serde_json::from_value(json!({
            "$schema": DRAFT_04,
            "id": "https://example.com/s.json",
            "type": "string"
        }))
        .expect("a schema");
        let written = |target: TargetDialect| -> Result<Value, Vec<ReverseCodeGenError>> {
            let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                ..ReverseCodeGenSettings::default()
            });
            let inlined: JsonSchema = generator.inline_subschema(standalone.clone());
            let root: JsonSchema = JsonSchema {
                type_: Some(JsonType::Object.into()),
                properties: [("s".to_string(), inlined.into())].into_iter().collect(),
                ..JsonSchema::default()
            };
            generator
                .into_root_schema(root)
                .map(|generated: GeneratedSchema| generated.to_value())
        };
        let expected: [Result<Value, Vec<ReverseCodeGenError>>; 2] = [
            Ok(json!({
                "$schema": DRAFT_07,
                "type": "object",
                "properties": {"s": {"$id": "https://example.com/s.json", "type": "string"}}
            })),
            Ok(json!({
                "$schema": DRAFT_2020_12,
                "type": "object",
                "properties": {"s": {
                    "$schema": DRAFT_04,
                    "$id": "https://example.com/s.json",
                    "type": "string"
                }}
            })),
        ];
        let actual: [Result<Value, Vec<ReverseCodeGenError>>; 2] =
            [TargetDialect::Draft07, TargetDialect::Draft202012].map(written);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_standalone_under_an_unknown_schema_keeps_its_keywords() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {"items": [{"type": "integer"}]}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": "https://example.com/meta", "items": [{"type": "integer"}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_standalone_without_schema_is_read_in_the_target_draft() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {"s": {"items": [{"type": "integer"}], "additionalItems": false}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({"items": [{"type": "integer"}], "additionalItems": false}),
        );
        assert_eq!(expected, actual);
    }

    // --- refs with a URI part, and pointers that cross into a nested resource ---

    /// A draft-7 schema whose `x` names the first tuple entry of its nested resource `r` with
    /// `reference`.
    fn draft_07_ref_into_a_nested_tuple(reference: &str) -> Value {
        json!({
            "$schema": DRAFT_07,
            "properties": {
                "r": {"$id": "https://example.com/r.json", "items": [{"type": "integer"}]},
                "x": {"$ref": reference}
            }
        })
    }

    #[test]
    fn a_ref_with_a_uri_part_follows_a_tuple_entry_of_its_resource() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "r": {"$id": "https://example.com/r.json", "prefixItems": [{"type": "integer"}]},
                "x": {"$ref": "https://example.com/r.json#/prefixItems/0"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_into_a_nested_tuple("https://example.com/r.json#/items/0"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_uri_part_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 5];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_ref_into_a_nested_tuple("https://example.com/r.json#/items/0"),
            &[json!({"x": 1}), json!({"x": "a"})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_pointer_into_a_nested_resource_follows_its_tuple_entry() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "r": {"$id": "https://example.com/r.json", "prefixItems": [{"type": "integer"}]},
                "x": {"$ref": "#/$defs/Inlined/properties/r/prefixItems/0"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_into_a_nested_tuple("#/properties/r/items/0"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_pointer_into_a_nested_resource_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 5];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_ref_into_a_nested_tuple("#/properties/r/items/0"),
            &[json!({"x": 1}), json!({"x": "a"})],
        );
        assert_eq!(expected, actual);
    }

    /// A draft-7 resource `r` whose `y` names its own first tuple entry by a relative URI.
    fn draft_07_relative_ref_inside_a_resource() -> Value {
        json!({
            "$schema": DRAFT_07,
            "properties": {"r": {
                "$id": "https://example.com/r.json",
                "items": [{"type": "integer"}],
                "properties": {"y": {"$ref": "r.json#/items/0"}}
            }}
        })
    }

    #[test]
    fn a_relative_ref_inside_a_resource_follows_its_tuple_entry() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$id": "https://example.com/r.json",
                "prefixItems": [{"type": "integer"}],
                "properties": {"y": {"$ref": "r.json#/prefixItems/0"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_relative_ref_inside_a_resource(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_relative_ref_inside_a_resource_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 5];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_relative_ref_inside_a_resource(),
            &[json!({"r": {"y": 1}}), json!({"r": {"y": "a"}})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_another_document_is_left_as_written() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "r": {"$id": "https://example.com/r.json", "prefixItems": [{"type": "integer"}]},
                "x": {"$ref": "https://example.com/other.json#/items/0"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_into_a_nested_tuple("https://example.com/other.json#/items/0"),
        );
        assert_eq!(expected, actual);
    }

    // --- a dropped location a ref names moves into `$defs` ---

    /// A draft-7 schema whose `x` names its `additionalItems`, which a single `items` makes
    /// inert.
    fn draft_07_ref_to_inert_additional_items() -> Value {
        json!({
            "$schema": DRAFT_07,
            "items": {"type": "integer"},
            "additionalItems": {"type": "string"},
            "properties": {"x": {"$ref": "#/additionalItems"}}
        })
    }

    #[test]
    fn a_ref_to_an_inert_additional_items_moves_it_into_defs() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"additionalItems": {"type": "string"}},
            "properties": {"s": {
                "items": {"type": "integer"},
                "properties": {"x": {"$ref": "#/$defs/additionalItems"}}
            }}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_to_inert_additional_items(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_an_inert_additional_items_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, false, true, false],
                vec![true, false, true, false],
                vec![true, false, true, false]
            ];
            5
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_ref_to_inert_additional_items(),
            &[
                json!({"x": "a"}),
                json!({"x": 1}),
                json!([1, 2]),
                json!(["a"]),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// A draft-7 schema whose `$ref` target names a `properties` beside that `$ref`, which
    /// draft 7 ignores.
    fn draft_07_ref_to_an_ignored_sibling() -> Value {
        json!({
            "$schema": DRAFT_07,
            "$ref": "#/definitions/A",
            "definitions": {"A": {"properties": {"p": {"$ref": "#/properties/q"}}}},
            "properties": {"q": {"type": "integer"}}
        })
    }

    #[test]
    fn a_ref_to_an_ignored_sibling_of_a_ref_moves_it_into_defs() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {
                "A": {"properties": {"p": {"$ref": "#/$defs/properties-q"}}},
                "properties-q": {"type": "integer"}
            },
            "properties": {"s": {"$ref": "#/$defs/A"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_to_an_ignored_sibling(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_an_ignored_sibling_of_a_ref_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, false, true],
                vec![true, false, true],
                vec![true, false, true]
            ];
            5
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_ref_to_an_ignored_sibling(),
            &[json!({"p": 1}), json!({"p": "a"}), json!({"q": "a"})],
        );
        assert_eq!(expected, actual);
    }

    /// A draft-7 schema whose `x` names its `prefixItems`, no keyword in draft 7.
    fn draft_07_ref_to_an_unknown_prefix_items() -> Value {
        json!({
            "$schema": DRAFT_07,
            "prefixItems": [{"type": "integer"}],
            "properties": {"x": {"$ref": "#/prefixItems/0"}}
        })
    }

    #[test]
    fn a_ref_into_an_unknown_keyword_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, false, true],
                vec![true, false, true],
                vec![true, false, true]
            ];
            5
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_ref_to_an_unknown_prefix_items(),
            &[json!({"x": 1}), json!({"x": "a"}), json!(["a"])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_moved_subschema_that_names_another_dropped_location_moves_it_too() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {
                "additionalItems": {"$ref": "#/$defs/prefixItems-0"},
                "prefixItems-0": {"type": "integer"}
            },
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/additionalItems"}}}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "additionalItems": {"$ref": "#/prefixItems/0"},
                "prefixItems": [{"type": "integer"}],
                "properties": {"x": {"$ref": "#/additionalItems"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_into_one_dropped_subschema_share_one_definition() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"additionalItems": {"properties": {"a": {"type": "string"}}}},
            "properties": {"s": {"properties": {
                "x": {"$ref": "#/$defs/additionalItems/properties/a"},
                "y": {"$ref": "#/$defs/additionalItems"}
            }}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "additionalItems": {"properties": {"a": {"type": "string"}}},
                "properties": {
                    "x": {"$ref": "#/additionalItems/properties/a"},
                    "y": {"$ref": "#/additionalItems"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-7 schema whose `x` names, by URI, the inert `additionalItems` of its nested
    /// resource `r`.
    fn draft_07_uri_ref_to_inert_additional_items() -> Value {
        json!({
            "$schema": DRAFT_07,
            "properties": {
                "r": {"$id": "https://example.com/r.json", "additionalItems": {"type": "string"}},
                "x": {"$ref": "https://example.com/r.json#/additionalItems"}
            }
        })
    }

    #[test]
    fn a_uri_ref_to_a_dropped_location_moves_it_into_the_defs_of_its_resource() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "r": {
                    "$id": "https://example.com/r.json",
                    "$defs": {"additionalItems": {"type": "string"}}
                },
                "x": {"$ref": "https://example.com/r.json#/$defs/additionalItems"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_uri_ref_to_inert_additional_items(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_uri_ref_to_a_dropped_location_accepts_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 5];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_uri_ref_to_inert_additional_items(),
            &[json!({"x": "a"}), json!({"x": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_dropped_location_that_holds_no_schema_is_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft202012,
                keyword: "$ref".to_string(),
                pointer: "/properties/x".to_string(),
            }]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_04,
                "const": 1,
                "properties": {"x": {"$ref": "#/const"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    // --- resources and anchors inside a dropped value ---

    /// For each target, the refs of the model and of the document that resolve to nothing.
    fn dangling(standalone: &Value) -> Vec<[Vec<String>; 2]> {
        TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let generated: GeneratedSchema = generated(*target, standalone).expect("generated");
                let model: Value = serde_json::to_value(generated.schema()).expect("json");
                [model, generated.to_value()]
                    .map(|schema: Value| crate::reverse_code_gen::tests::dangling_refs(&schema))
            })
            .collect()
    }

    /// A draft-7 schema whose `x` names, by `reference`, its inert `additionalItems`, a schema
    /// identified by `id`.
    fn draft_07_ref_to_a_resource_in_inert_additional_items(id: &str, reference: &str) -> Value {
        json!({
            "$schema": DRAFT_07,
            "items": {"type": "integer"},
            "additionalItems": {"$id": id, "type": "string"},
            "properties": {"x": {"$ref": reference}}
        })
    }

    #[test]
    fn a_uri_ref_to_a_resource_in_a_dropped_value_moves_it_into_defs_whole() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"additionalItems": {"$id": "https://example.com/a.json", "type": "string"}},
            "properties": {"s": {
                "items": {"type": "integer"},
                "properties": {"x": {"$ref": "https://example.com/a.json"}}
            }}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_ref_to_a_resource_in_inert_additional_items(
                "https://example.com/a.json",
                "https://example.com/a.json",
            ),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_resource_or_anchor_in_a_dropped_value_accepts_what_draft_07_accepts() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> =
            vec![vec![[vec![true, false], vec![true, false], vec![true, false]]; 5]; 3];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = [
            ("https://example.com/a.json", "https://example.com/a.json"),
            ("a.json", "a.json"),
            ("#a", "#a"),
        ]
        .iter()
        .map(|(id, reference): &(&str, &str)| {
            verdicts_beside_original(
                &draft_07_ref_to_a_resource_in_inert_additional_items(id, reference),
                &[json!({"x": "a"}), json!({"x": 1})],
            )
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_resource_or_anchor_in_a_dropped_value_resolves_on_every_target() {
        let expected: Vec<Vec<[Vec<String>; 2]>> = vec![vec![[Vec::new(), Vec::new()]; 5]; 3];
        let actual: Vec<Vec<[Vec<String>; 2]>> = [
            ("https://example.com/a.json", "https://example.com/a.json"),
            ("a.json", "a.json"),
            ("#a", "#a"),
        ]
        .iter()
        .map(|(id, reference): &(&str, &str)| {
            dangling(&draft_07_ref_to_a_resource_in_inert_additional_items(
                id, reference,
            ))
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// A draft-4 resource (`id`), a 2019-09 `$anchor`, and a resource nested in another one,
    /// each in an inert `additionalItems` and named by `x`.
    fn refs_into_dropped_values_of_other_drafts() -> Vec<Value> {
        vec![
            json!({
                "$schema": DRAFT_04,
                "items": {"type": "integer"},
                "additionalItems": {"id": "https://example.com/a.json", "type": "string"},
                "properties": {"x": {"$ref": "https://example.com/a.json"}}
            }),
            json!({
                "$schema": DRAFT_2019_09,
                "items": {"type": "integer"},
                "additionalItems": {"$anchor": "a", "type": "string"},
                "properties": {"x": {"$ref": "#a"}}
            }),
            json!({
                "$schema": DRAFT_07,
                "items": {"type": "integer"},
                "additionalItems": {
                    "$id": "https://example.com/o.json",
                    "properties": {"i": {"$id": "i.json", "type": "string"}}
                },
                "properties": {"x": {"$ref": "https://example.com/i.json"}}
            }),
        ]
    }

    #[test]
    fn a_ref_into_a_dropped_value_of_another_draft_accepts_what_its_draft_accepts() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> =
            vec![vec![[vec![true, false], vec![true, false], vec![true, false]]; 5]; 3];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = refs_into_dropped_values_of_other_drafts()
            .iter()
            .map(|standalone: &Value| {
                verdicts_beside_original(standalone, &[json!({"x": "a"}), json!({"x": 1})])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_dropped_value_of_another_draft_resolves_on_every_target() {
        let expected: Vec<Vec<[Vec<String>; 2]>> = vec![vec![[Vec::new(), Vec::new()]; 5]; 3];
        let actual: Vec<Vec<[Vec<String>; 2]>> = refs_into_dropped_values_of_other_drafts()
            .iter()
            .map(dangling)
            .collect();
        assert_eq!(expected, actual);
    }

    /// A draft-7 schema whose `x` names, by a pointer from the standalone's root, a `p` inside
    /// its inert `additionalItems`, a schema identified by `id` whose `p` names its own `d`;
    /// the standalone has a `d` of another type when `outer_d`.
    fn draft_07_pointer_through_a_resource_in_inert_additional_items(
        id: &str,
        outer_d: bool,
    ) -> Value {
        let mut standalone: Value = json!({
            "$schema": DRAFT_07,
            "items": {},
            "additionalItems": {
                "$id": id,
                "definitions": {"d": {"type": "string"}},
                "properties": {"p": {"$ref": "#/definitions/d"}}
            },
            "properties": {"x": {"$ref": "#/additionalItems/properties/p"}}
        });
        if outer_d {
            standalone["definitions"] = json!({"d": {"type": "integer"}});
        }
        standalone
    }

    #[test]
    fn a_pointer_through_a_resource_in_a_dropped_value_moves_that_resource_into_defs_whole() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {
                "additionalItems": {
                    "$id": "https://example.com/r.json",
                    "definitions": {"d": {"type": "string"}},
                    "properties": {"p": {"$ref": "#/definitions/d"}}
                },
                "d": {"type": "integer"}
            },
            "properties": {"s": {
                "items": {},
                "properties": {"x": {"$ref": "#/$defs/additionalItems/properties/p"}}
            }}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &draft_07_pointer_through_a_resource_in_inert_additional_items(
                "https://example.com/r.json",
                true,
            ),
        );
        assert_eq!(expected, actual);
    }

    /// The pointer-through-a-resource schemas: an absolute, a relative and a fragment-only
    /// `$id`, each with and without the standalone's own `d`, and a resource deeper inside
    /// the dropped value.
    fn pointers_through_dropped_values() -> Vec<Value> {
        let mut schemas: Vec<Value> = Vec::new();
        for id in ["https://example.com/r.json", "r.json", "#r"] {
            for outer_d in [true, false] {
                schemas.push(
                    draft_07_pointer_through_a_resource_in_inert_additional_items(id, outer_d),
                );
            }
        }
        schemas.push(json!({
            "$schema": DRAFT_07,
            "definitions": {"d": {"type": "integer"}},
            "items": {},
            "additionalItems": {"properties": {"r": {
                "$id": "https://example.com/r.json",
                "definitions": {"d": {"type": "string"}},
                "properties": {"p": {"$ref": "#/definitions/d"}}
            }}},
            "properties": {"x": {"$ref": "#/additionalItems/properties/r/properties/p"}}
        }));
        schemas
    }

    #[test]
    fn a_pointer_through_a_resource_in_a_dropped_value_accepts_what_draft_07_accepts() {
        // A fragment-only `$id` starts no resource, so `p` names the standalone's `d` (the
        // one without it, whose ref names nothing as written, is left out).
        let resource: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 5];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = vec![
            resource.clone(),
            resource.clone(),
            resource.clone(),
            resource.clone(),
            vec![[vec![false, true], vec![false, true], vec![false, true]]; 5],
            resource,
        ];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = pointers_through_dropped_values()
            .iter()
            .enumerate()
            .filter(|(index, _): &(usize, &Value)| *index != 5)
            .map(|(_, standalone): (usize, &Value)| {
                verdicts_beside_original(standalone, &[json!({"x": "a"}), json!({"x": 1})])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_pointer_through_a_resource_in_a_dropped_value_resolves_on_every_target() {
        let expected: Vec<Vec<[Vec<String>; 2]>> = vec![vec![[Vec::new(), Vec::new()]; 5]; 6];
        let actual: Vec<Vec<[Vec<String>; 2]>> = pointers_through_dropped_values()
            .iter()
            .enumerate()
            .filter(|(index, _): &(usize, &Value)| *index != 5)
            .map(|(_, standalone): (usize, &Value)| dangling(standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_resource_in_a_dropped_value_that_no_ref_names_is_dropped() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "properties": {"s": {"items": {}, "properties": {"x": {"type": "integer"}}}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "items": {},
                "additionalItems": {
                    "$id": "https://example.com/a.json",
                    "properties": {"i": {"$id": "#i", "type": "string"}}
                },
                "properties": {"x": {"type": "integer"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    // --- `dependencies` ---

    /// A draft-7 `dependencies` with a property list and a schema.
    fn draft_07_dependencies() -> Value {
        json!({
            "$schema": DRAFT_07,
            "dependencies": {"a": ["b"], "c": {"required": ["d"]}},
            "properties": {"x": {"$ref": "#/dependencies/c"}}
        })
    }

    #[test]
    fn draft_07_dependencies_become_dependent_keywords_in_the_model() {
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"c": {"required": ["d"]}},
                "properties": {"x": {"$ref": "#/$defs/Inlined/dependentSchemas/c"}}
            }},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(TargetDialect::Draft202012, &draft_07_dependencies());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_07_dependencies_are_dependent_keywords_on_a_2019_09_target() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "$schema": DRAFT_2019_09,
            "type": "object",
            "$defs": {"Inlined": {
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"c": {"required": ["d"]}},
                "properties": {"x": {"$ref": "#/$defs/Inlined/dependentSchemas/c"}}
            }},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::Draft201909, &draft_07_dependencies());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_07_dependencies_accept_what_draft_07_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, false, true, false, true, false],
                vec![true, false, true, false, true, false],
                vec![true, false, true, false, true, false]
            ];
            5
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_07_dependencies(),
            &[
                json!({}),
                json!({"a": 1}),
                json!({"a": 1, "b": 1}),
                json!({"c": 1}),
                json!({"c": 1, "d": 1}),
                json!({"x": {}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    // --- a 2019-09 source, an OpenAPI 3.1 target ---

    /// A 2019-09 tuple: one integer, then nothing else.
    fn draft_2019_09_tuple() -> Value {
        json!({"$schema": DRAFT_2019_09, "items": [{"type": "integer"}], "additionalItems": false})
    }

    #[test]
    fn a_draft_2019_09_tuple_accepts_what_2019_09_accepts_on_every_target() {
        let expected: Vec<[Vec<bool>; 3]> = vec![
            [
                vec![true, true, false, false],
                vec![true, true, false, false],
                vec![true, true, false, false]
            ];
            5
        ];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_original(
            &draft_2019_09_tuple(),
            &[json!([]), json!([1]), json!([1, 2]), json!(["a"])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_07_tuple_is_prefix_items_on_an_openapi_3_1_target() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "type": "object",
            "properties": {"s": {"prefixItems": [{"type": "integer"}], "items": false}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> =
            document(TargetDialect::OpenApi31, &draft_07_tuple());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_07_ref_to_an_ignored_sibling_is_written_for_openapi_3_1() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
            "type": "object",
            "components": {"schemas": {
                "A": {"properties": {"p": {"$ref": "#/components/schemas/properties-q"}}},
                "properties-q": {"type": "integer"}
            }},
            "properties": {"s": {"$ref": "#/components/schemas/A"}}
        }));
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::OpenApi31,
            &draft_07_ref_to_an_ignored_sibling(),
        );
        assert_eq!(expected, actual);
    }

    /// Every target, `OpenAPI` included.
    const ALL_TARGETS: [TargetDialect; 7] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi30,
        TargetDialect::OpenApi31,
    ];

    /// A draft-4 resource named by `id`, with a ref into its own `definitions`.
    fn draft_04_resource(id: &str) -> Value {
        json!({
            "$schema": DRAFT_04,
            "id": id,
            "definitions": {"A": {"type": "integer"}},
            "properties": {"x": {"$ref": "#/definitions/A"}}
        })
    }

    /// The instances [`draft_04_resource`] tells apart: valid, valid, valid, invalid.
    fn draft_04_resource_instances() -> [Value; 4] {
        [json!(1), json!("s"), json!({"x": 1}), json!({"x": "s"})]
    }

    /// One target's outcome: the verdicts against the model and the document and their dangling
    /// refs, or the errors.
    type Outcome = Result<([Vec<bool>; 2], [Vec<String>; 2]), Vec<ReverseCodeGenError>>;

    /// For each of [`ALL_TARGETS`], what `standalone` inlined as `s` gives: whether each
    /// `{"s": instance}` is valid against the model and against the document, and the dangling
    /// refs of each (none for `OpenAPI` 3.0, which is no JSON Schema document); or the errors.
    fn outcomes(standalone: &Value, instances: &[Value]) -> Vec<Outcome> {
        ALL_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let generated: GeneratedSchema = generated(*target, standalone)?;
                let written: [Value; 2] = [
                    serde_json::to_value(generated.schema()).expect("json"),
                    generated.to_value(),
                ];
                let verdicts: [Vec<bool>; 2] = written.clone().map(|schema: Value| {
                    let schema: Schema =
                        Schema::try_from(schema.to_string().as_str()).expect("a schema");
                    instances
                        .iter()
                        .map(|instance: &Value| {
                            crate::validate(&schema, &json!({"s": instance})).is_ok()
                        })
                        .collect()
                });
                let dangling: [Vec<String>; 2] = written
                    .map(|schema: Value| crate::reverse_code_gen::tests::dangling_refs(&schema));
                Ok((verdicts, dangling))
            })
            .collect()
    }

    /// What [`outcomes`] gives for a draft-4 resource embedded at `pointer` (the standalone's
    /// `s`, or a subschema in it) on each target: the verdicts of the resource itself where the
    /// target can embed or convert a draft-4 resource (every target but `OpenAPI` 3.0, which
    /// reports its keywords, and drafts 6 and 7, whose numeric `integer` cannot write the
    /// lexical one of its definition `A`).
    fn embedded_draft_04_outcomes(pointer: &str, verdicts: &[bool]) -> Vec<Outcome> {
        let unrepresentable = |dialect: TargetDialect, keywords: &[&str], at: &str| {
            Err(keywords
                .iter()
                .map(
                    |keyword: &&str| ReverseCodeGenError::UnrepresentableKeyword {
                        dialect,
                        keyword: (*keyword).to_string(),
                        pointer: format!("{pointer}{at}").replace(
                            "{defs}",
                            if dialect == TargetDialect::OpenApi30 {
                                "/components/schemas"
                            } else {
                                "/definitions"
                            },
                        ),
                    },
                )
                .collect())
        };
        let embeds = Ok((
            [verdicts.to_vec(), verdicts.to_vec()],
            [Vec::new(), Vec::new()],
        ));
        vec![
            embeds.clone(),
            unrepresentable(TargetDialect::Draft06, &["type"], "/definitions/A"),
            unrepresentable(TargetDialect::Draft07, &["type"], "/definitions/A"),
            embeds.clone(),
            embeds.clone(),
            unrepresentable(
                TargetDialect::OpenApi30,
                &["$schema", "$id", "definitions"],
                "",
            ),
            embeds,
        ]
    }

    #[test]
    fn a_standalone_draft_04_resource_named_by_id_reads_the_same_on_every_target() {
        let standalone: Value = draft_04_resource("https://example.com/s.json");
        let instances: [Value; 4] = draft_04_resource_instances();
        let original: Schema = Schema::try_from(standalone.to_string().as_str()).expect("a schema");
        let own: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| crate::validate(&original, instance).is_ok())
            .collect();
        let expected = (
            vec![true, true, true, false],
            embedded_draft_04_outcomes("/properties/s", &[true, true, true, false]),
        );
        let actual = (own, outcomes(&standalone, &instances));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_draft_04_resource_named_by_id_reads_the_same_on_every_target() {
        let standalone: Value = json!({
            "$schema": DRAFT_04,
            "properties": {"r": draft_04_resource("https://example.com/r.json")}
        });
        let instances: Vec<Value> = draft_04_resource_instances()
            .into_iter()
            .map(|instance: Value| json!({"r": instance}))
            .collect();
        let expected =
            embedded_draft_04_outcomes("{defs}/Inlined/properties/r", &[true, true, true, false]);
        let actual = outcomes(&standalone, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_resource_is_named_by_the_enclosing_drafts_id_keyword() {
        let resource = |id_keyword: &str| -> Value {
            json!({
                "$schema": DRAFT_04,
                id_keyword: "https://example.com/s.json",
                "definitions": {"A": {"type": "integer"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            })
        };
        let expected: [Result<Value, Vec<ReverseCodeGenError>>; 2] = [
            Ok(json!({
                "$schema": DRAFT_04,
                "type": "object",
                "properties": {"s": resource("id")}
            })),
            Ok(json!({
                "$schema": DRAFT_2020_12,
                "type": "object",
                "properties": {"s": resource("$id")}
            })),
        ];
        let standalone: Value = draft_04_resource("https://example.com/s.json");
        let actual: [Result<Value, Vec<ReverseCodeGenError>>; 2] =
            [TargetDialect::Draft04, TargetDialect::Draft202012]
                .map(|target: TargetDialect| document(target, &standalone));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_draft_04_resource_is_named_by_dollar_id_in_the_model_and_id_in_draft_04() {
        let nested = |id_keyword: &str| -> Value {
            json!({
                "$schema": DRAFT_04,
                id_keyword: "https://example.com/r.json",
                "definitions": {"A": {"type": "integer"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            })
        };
        let standalone: Value = json!({
            "$schema": DRAFT_04,
            "properties": {"r": {
                "$schema": DRAFT_04,
                "$id": "https://example.com/ignored.json",
                "id": "https://example.com/r.json",
                "definitions": {"A": {"type": "integer"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            }}
        });
        let expected: [Value; 3] = [
            json!({
                "$schema": DRAFT_2020_12,
                "type": "object",
                "$defs": {"Inlined": {"properties": {"r": nested("$id")}}},
                "properties": {"s": {"$ref": "#/$defs/Inlined"}}
            }),
            json!({
                "$schema": DRAFT_04,
                "type": "object",
                "definitions": {"Inlined": {"properties": {"r": nested("id")}}},
                "properties": {"s": {"$ref": "#/definitions/Inlined"}}
            }),
            json!({
                "$schema": DRAFT_2020_12,
                "type": "object",
                "$defs": {"Inlined": {"properties": {"r": nested("$id")}}},
                "properties": {"s": {"$ref": "#/$defs/Inlined"}}
            }),
        ];
        let actual: [Value; 3] = [
            model(TargetDialect::Draft202012, &standalone),
            document(TargetDialect::Draft04, &standalone).expect("a document"),
            document(TargetDialect::Draft202012, &standalone).expect("a document"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_draft_07_resource_in_a_draft_04_schema_is_named_by_its_id() {
        let standalone: Value = json!({
            "$schema": DRAFT_04,
            "properties": {"r": {
                "$schema": DRAFT_07,
                "id": "https://example.com/r.json",
                "$id": "https://example.com/ignored.json",
                "items": [{"type": "integer"}]
            }}
        });
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$schema": DRAFT_07,
                "$id": "https://example.com/r.json",
                "items": [{"type": "integer"}]
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(TargetDialect::Draft202012, &standalone);
        assert_eq!(expected, actual);
    }

    /// A fragment-only `id` opens no resource, so the nested `$schema` names nothing: the subschema
    /// is read as the draft-4 root reads it, where `#a` is the anchor `a`.
    #[test]
    fn a_nested_draft_04_subschema_with_a_fragment_id_is_read_as_its_parent_and_becomes_an_anchor()
    {
        let nested: Value = json!({"$schema": DRAFT_04, "id": "#a", "type": "integer"});
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {"$anchor": "a", "type": "integer"}}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": DRAFT_04, "properties": {"r": nested}}),
        );
        assert_eq!(expected, actual);
    }

    /// The verdicts of `standalone` itself on each of `instances`, and [`outcomes`].
    fn own_and_outcomes(standalone: &Value, instances: &[Value]) -> (Vec<bool>, Vec<Outcome>) {
        let original: Schema = Schema::try_from(standalone.to_string().as_str()).expect("a schema");
        let own: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| crate::validate(&original, instance).is_ok())
            .collect();
        (own, outcomes(standalone, instances))
    }

    #[test]
    fn a_nested_dollar_id_with_a_schema_in_draft_04_starts_no_resource_on_every_target() {
        for inner in [DRAFT_04, DRAFT_07] {
            let standalone: Value = json!({
                "$schema": DRAFT_04,
                "definitions": {"A": {"type": "integer"}},
                "properties": {"r": {
                    "$schema": inner,
                    "$id": "https://example.com/r.json",
                    "properties": {"a": {"$ref": "#/definitions/A"}}
                }}
            });
            let instances: [Value; 2] = [json!({"r": {"a": 1}}), json!({"r": {"a": "s"}})];
            let reads = Ok((
                [vec![true, false], vec![true, false]],
                [Vec::new(), Vec::new()],
            ));
            let expected = (vec![true, false], vec![reads; ALL_TARGETS.len()]);
            let actual = own_and_outcomes(&standalone, &instances);
            assert_eq!(expected, actual, "inner $schema {inner}");
        }
    }

    #[test]
    fn a_nested_draft_07_keyword_beside_a_dollar_id_in_draft_04_is_ignored_on_every_target() {
        let standalone: Value = json!({
            "$schema": DRAFT_04,
            "properties": {"r": {
                "$schema": DRAFT_07,
                "$id": "https://example.com/r.json",
                "const": 1
            }}
        });
        let instances: [Value; 2] = [json!({"r": 1}), json!({"r": 2})];
        let reads = Ok((
            [vec![true, true], vec![true, true]],
            [Vec::new(), Vec::new()],
        ));
        let expected = (vec![true, true], vec![reads; ALL_TARGETS.len()]);
        let actual = own_and_outcomes(&standalone, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_draft_04_resource_in_a_draft_07_schema_keeps_its_dollar_id_and_id() {
        let nested: Value = json!({
            "$schema": DRAFT_04,
            "$id": "https://example.com/r.json",
            "id": "https://example.com/other.json",
            "items": [{"type": "integer"}]
        });
        let expected: Value = json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": nested.clone()}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: Value = model(
            TargetDialect::Draft202012,
            &json!({"$schema": DRAFT_07, "properties": {"r": nested}}),
        );
        assert_eq!(expected, actual);
    }

    /// `standalone` inlined on `targets`, each as the document writes it.
    fn inlined_on(targets: &[TargetDialect], standalone: &Value) -> Vec<Value> {
        targets
            .iter()
            .map(|target: &TargetDialect| {
                let document: Value = document(*target, standalone).expect("a document");
                ["definitions", "$defs"]
                    .iter()
                    .find_map(|container: &&str| document[*container].get("Inlined").cloned())
                    .unwrap_or_else(|| document["properties"]["s"].clone())
            })
            .collect()
    }

    /// Why each error of generating `standalone` for `target` says the schema is invalid, or
    /// `Ok` when it generates.
    fn invalid_reasons(target: TargetDialect, standalone: &Value) -> Result<(), Vec<String>> {
        generated(target, standalone)
            .map(|_| ())
            .map_err(|errors: Vec<ReverseCodeGenError>| {
                errors
                    .into_iter()
                    .map(|error: ReverseCodeGenError| match error {
                        ReverseCodeGenError::InvalidSchema { reason, .. } => reason,
                        other => other.to_string(),
                    })
                    .collect()
            })
    }

    #[test]
    fn a_draft_04_id_in_an_inert_prefix_items_is_kept_as_written_on_draft_04() {
        let standalone: Value = json!({"prefixItems": [{"id": "#a", "type": "string"}]});
        let expected: Vec<Value> = vec![standalone.clone()];
        let actual: Vec<Value> = inlined_on(&[TargetDialect::Draft04], &standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_in_an_inert_prefix_items_is_kept_as_written_on_drafts_04_to_07() {
        let standalone: Value = json!({"prefixItems": [{"$anchor": "a"}]});
        let targets: [TargetDialect; 3] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
        ];
        let expected: Vec<Value> = vec![standalone.clone(); 3];
        let actual: Vec<Value> = inlined_on(&targets, &standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dollar_id_beside_a_ref_in_an_inert_prefix_items_is_kept_as_written_on_drafts_04_to_07() {
        let standalone: Value =
            json!({"prefixItems": [{"$id": "https://x/y", "$ref": "#/definitions/B"}]});
        let targets: [TargetDialect; 3] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
        ];
        let expected: Vec<Value> = vec![standalone.clone(); 3];
        let actual: Vec<Value> = inlined_on(&targets, &standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn identifiers_in_an_inert_prefix_items_leave_every_verdict_alone_below_2020_12() {
        let standalones: [Value; 2] = [
            json!({"prefixItems": [{"id": "#a", "type": "string"}]}),
            json!({"prefixItems": [{"$anchor": "a", "type": "string"}]}),
        ];
        let instances: [Value; 2] = [json!([1]), json!(["a"])];
        let expected: Vec<Vec<[Vec<bool>; 3]>> =
            vec![vec![[vec![true, true], vec![true, true], vec![true, true]]; 4]; 2];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = standalones
            .iter()
            .map(|standalone: &Value| verdicts_beside_target_reading(standalone, &instances))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_key_under_the_reserved_inert_prefix_is_rejected_on_draft_07_with_or_without_schema() {
        let reason: String = "the key \"json-schema-rs:inert:prefixItems\" is reserved: the model \
                              holds a keyword the target ignores under \"json-schema-rs:inert:\" \
                              and its name"
            .to_string();
        let expected: Vec<Result<(), Vec<String>>> = vec![Err(vec![reason]); 2];
        let actual: Vec<Result<(), Vec<String>>> = [
            json!({"properties": {"a": {"json-schema-rs:inert:prefixItems": []}}}),
            json!({"$schema": DRAFT_2020_12, "json-schema-rs:inert:prefixItems": []}),
        ]
        .iter()
        .map(|standalone: &Value| invalid_reasons(TargetDialect::Draft07, standalone))
        .collect();
        assert_eq!(expected, actual);
    }

    /// `OpenAPI` 3.0 reports every unknown keyword: the key is reported under its own name, never
    /// written back as `prefixItems`.
    #[test]
    fn a_key_under_the_reserved_inert_prefix_is_never_mapped_back_on_2020_12_or_openapi_3_0() {
        let standalone: Value = json!({"json-schema-rs:inert:prefixItems": [{"type": "string"}]});
        let expected: (Vec<Value>, Result<(), Vec<String>>) = (
            vec![standalone.clone()],
            Err(vec![
                ReverseCodeGenError::UnrepresentableKeyword {
                    dialect: TargetDialect::OpenApi30,
                    keyword: "json-schema-rs:inert:prefixItems".to_string(),
                    pointer: "/properties/s".to_string(),
                }
                .to_string(),
            ]),
        );
        let actual: (Vec<Value>, Result<(), Vec<String>>) = (
            inlined_on(&[TargetDialect::Draft202012], &standalone),
            invalid_reasons(TargetDialect::OpenApi30, &standalone),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_hand_written_prefix_items_is_the_model_tuple_in_the_schema_and_the_document_on_draft_07() {
        let root: JsonSchema = JsonSchema {
            extensions: [("prefixItems".to_string(), json!([{"type": "string"}]))]
                .into_iter()
                .collect(),
            ..JsonSchema::default()
        };
        let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft07),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema(root)
        .expect("generated");
        let model: Value = serde_json::to_value(generated.schema()).expect("json");
        let document: Value = generated.to_value();
        let instances: [Value; 2] = [json!([1]), json!(["a"])];
        let expected: [Vec<bool>; 2] = [vec![false, true], vec![false, true]];
        let actual: [Vec<bool>; 2] = [&model, &document].map(|schema: &Value| {
            let schema: Schema = Schema::try_from(schema.to_string().as_str()).expect("a schema");
            instances
                .iter()
                .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
                .collect()
        });
        assert_eq!(expected, actual);
    }

    // --- keywords the target's draft does not define, by draft ---

    /// The verdicts of a standalone, its model and its document, and the document's text of it.
    type Reading = ([Vec<bool>; 3], Value);

    /// The targets whose drafts define neither `dependentRequired` nor `dependentSchemas`.
    const DRAFTS_04_TO_07: [TargetDialect; 3] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
    ];

    /// The verdicts of [`verdicts_beside_target_reading_on`] beside `standalone` as the document
    /// holds it ([`inlined_on`]), for each of `targets`.
    fn verdicts_and_text(
        targets: &[TargetDialect],
        standalone: &Value,
        instances: &[Value],
    ) -> Vec<Reading> {
        verdicts_beside_target_reading_on(targets, standalone, instances)
            .into_iter()
            .zip(inlined_on(targets, standalone))
            .collect()
    }

    /// What [`verdicts_and_text`] gives when all three readings agree on `verdicts` and the
    /// document holds `standalone` as written.
    fn kept_as_written(
        targets: &[TargetDialect],
        standalone: &Value,
        verdicts: &[bool],
    ) -> Vec<Reading> {
        vec![([(); 3].map(|()| verdicts.to_vec()), standalone.clone()); targets.len()]
    }

    #[test]
    fn a_dependent_required_without_schema_is_ignored_and_kept_as_written_on_drafts_04_to_07() {
        let standalone: Value = json!({"dependentRequired": {"a": ["b"]}});
        let expected: Vec<Reading> = kept_as_written(&DRAFTS_04_TO_07, &standalone, &[true, true]);
        let actual: Vec<Reading> = verdicts_and_text(
            &DRAFTS_04_TO_07,
            &standalone,
            &[json!({"a": 1}), json!({"a": 1, "b": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependent_schemas_without_schema_is_ignored_and_kept_as_written_on_drafts_04_to_07() {
        let standalone: Value = json!({"dependentSchemas": {"a": {"required": ["b"]}}});
        let expected: Vec<Reading> = kept_as_written(&DRAFTS_04_TO_07, &standalone, &[true, true]);
        let actual: Vec<Reading> = verdicts_and_text(
            &DRAFTS_04_TO_07,
            &standalone,
            &[json!({"a": 1}), json!({"a": 1, "b": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn dependent_keywords_without_schema_assert_and_are_kept_as_written_on_2019_09() {
        let standalone: Value = json!({
            "dependentRequired": {"a": ["b"]},
            "dependentSchemas": {"c": {"required": ["d"]}}
        });
        let targets: [TargetDialect; 1] = [TargetDialect::Draft201909];
        let expected: Vec<Reading> = kept_as_written(&targets, &standalone, &[false, false, true]);
        let actual: Vec<Reading> = verdicts_and_text(
            &targets,
            &standalone,
            &[json!({"a": 1}), json!({"c": 1}), json!({"e": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dependencies_without_schema_asserts_beside_inert_dependent_keywords_on_drafts_04_to_07() {
        let standalone: Value = json!({
            "dependencies": {"a": ["c"], "e": {"required": ["f"]}},
            "dependentRequired": {"a": ["b"]},
            "dependentSchemas": {"e": {"required": ["g"]}}
        });
        let expected: Vec<Reading> =
            kept_as_written(&DRAFTS_04_TO_07, &standalone, &[false, true, false, true]);
        let actual: Vec<Reading> = verdicts_and_text(
            &DRAFTS_04_TO_07,
            &standalone,
            &[
                json!({"a": 1}),
                json!({"a": 1, "c": 1}),
                json!({"e": 1}),
                json!({"e": 1, "f": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_const_without_schema_is_ignored_and_kept_as_written_on_draft_04() {
        let targets: [TargetDialect; 1] = [TargetDialect::Draft04];
        let standalones: [Value; 2] = [json!({"const": 1}), json!({"const": 1, "enum": [1, 2]})];
        let expected: Vec<Vec<Reading>> = vec![
            kept_as_written(&targets, &standalones[0], &[true, true, true]),
            kept_as_written(&targets, &standalones[1], &[true, true, false]),
        ];
        let actual: Vec<Vec<Reading>> = standalones
            .iter()
            .map(|standalone: &Value| {
                verdicts_and_text(&targets, standalone, &[json!(1), json!(2), json!(3)])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_const_without_schema_asserts_and_is_kept_as_written_from_draft_06() {
        let targets: [TargetDialect; 3] = [
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
        ];
        let standalone: Value = json!({"const": 1});
        let expected: Vec<Reading> = kept_as_written(&targets, &standalone, &[true, false]);
        let actual: Vec<Reading> = verdicts_and_text(&targets, &standalone, &[json!(1), json!(2)]);
        assert_eq!(expected, actual);
    }

    /// This crate reads a numeric exclusive bound of a draft-04 schema as the bound it states,
    /// so it is no unknown keyword: the document writes it in draft 4's boolean form.
    #[test]
    fn numeric_exclusive_bounds_without_schema_assert_and_become_boolean_ones_on_draft_04() {
        let expected: Vec<Reading> = vec![(
            [(); 3].map(|()| vec![false, true, false]),
            json!({
                "minimum": 1, "exclusiveMinimum": true,
                "maximum": 5, "exclusiveMaximum": true
            }),
        )];
        let actual: Vec<Reading> = verdicts_and_text(
            &[TargetDialect::Draft04],
            &json!({"exclusiveMinimum": 1, "exclusiveMaximum": 5}),
            &[json!(1), json!(3), json!(5)],
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4's own boolean form, which 2020-12 does not parse, is written as it is.
    #[test]
    fn a_boolean_exclusive_minimum_without_schema_asserts_in_the_draft_04_document() {
        let standalone: Value = json!({"minimum": 1, "exclusiveMinimum": true});
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft04),
            ..ReverseCodeGenSettings::default()
        });
        let root: JsonSchema = generator
            .inline_subschema(serde_json::from_value(standalone.clone()).expect("a schema"));
        let document: Value = generator
            .into_root_schema(root)
            .expect("generated")
            .to_value();
        let schema: Schema = Schema::try_from(document.to_string().as_str()).expect("a schema");
        let verdicts: Vec<bool> = [json!(1), json!(2)]
            .iter()
            .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
            .collect();
        let expected: (Value, Vec<bool>) = (
            json!({"$schema": DRAFT_04, "minimum": 1, "exclusiveMinimum": true}),
            vec![false, true],
        );
        let actual: (Value, Vec<bool>) = (document, verdicts);
        assert_eq!(expected, actual);
    }

    #[test]
    fn each_keyword_draft_04_does_not_define_is_inert_in_its_model() {
        let expected: Value = json!({
            "json-schema-rs:inert:const": 1,
            "json-schema-rs:inert:dependentRequired": {"a": ["b"]},
            "json-schema-rs:inert:dependentSchemas": {"a": {"const": 1}},
            "json-schema-rs:inert:prefixItems": [{"const": 1}]
        });
        let actual: Value = model(
            TargetDialect::Draft04,
            &json!({
                "const": 1,
                "dependentRequired": {"a": ["b"]},
                "dependentSchemas": {"a": {"const": 1}},
                "prefixItems": [{"const": 1}]
            }),
        )["properties"]["s"]
            .clone();
        assert_eq!(expected, actual);
    }

    // --- refs into and inside what the model holds inert ---

    /// A schema whose property `x` refs `reference`, with the keywords of `rest`.
    fn x_naming(reference: &str, rest: &Value) -> Value {
        let mut standalone: Value = rest.clone();
        standalone["properties"] = json!({"x": {"$ref": reference}});
        standalone
    }

    /// `standalone` as the document of draft `target` holds it, its refs moved with it into the
    /// definition `Inlined`.
    fn moved_into_inlined(standalone: &Value) -> Value {
        let text: String = standalone
            .to_string()
            .replace("\"$ref\":\"#/", "\"$ref\":\"#/definitions/Inlined/");
        serde_json::from_str(&text).expect("json")
    }

    /// Whether, on each of `targets`, `{"x": instance}` has `verdicts` for all three readings of
    /// each of `standalones`, whose text the document keeps but for the refs, as (what that
    /// gives, what is generated).
    fn refs_kept_as_written(
        targets: &[TargetDialect],
        standalones: &[Value],
        instances: &[Value],
        verdicts: &[bool],
    ) -> [Vec<Vec<Reading>>; 2] {
        let instances: Vec<Value> = instances
            .iter()
            .map(|instance: &Value| json!({"x": instance}))
            .collect();
        [
            standalones
                .iter()
                .map(|standalone: &Value| {
                    kept_as_written(targets, &moved_into_inlined(standalone), verdicts)
                })
                .collect(),
            standalones
                .iter()
                .map(|standalone: &Value| verdicts_and_text(targets, standalone, &instances))
                .collect(),
        ]
    }

    #[test]
    fn refs_through_an_inert_dependent_schemas_keep_their_schemas_on_drafts_04_to_07() {
        let string: Value = json!({"type": "string"});
        let standalones: [Value; 4] = [
            x_naming(
                "#/dependentSchemas/a",
                &json!({"dependentSchemas": {"a": string}}),
            ),
            x_naming(
                "#/dependentSchemas/a",
                &json!({"dependentSchemas": {"a": {"$ref": "#/dependentSchemas/b"}, "b": string}}),
            ),
            x_naming(
                "#/dependentSchemas/dependentSchemas",
                &json!({"dependentSchemas": {"dependentSchemas": string}}),
            ),
            x_naming(
                "#/foo",
                &json!({
                    "dependentSchemas": {"a": string},
                    "foo": {"$ref": "#/dependentSchemas/a"}
                }),
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!(1), json!("a")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_through_an_inert_const_keep_their_schemas_on_draft_04() {
        let standalones: [Value; 2] = [
            x_naming("#/const", &json!({"const": {"type": "string"}})),
            x_naming(
                "#/const/dependentSchemas/a",
                &json!({"const": {"dependentSchemas": {"a": {"type": "string"}}}}),
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &[TargetDialect::Draft04],
            &standalones,
            &[json!(1), json!("a")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// A schema a ref names inside an inert or an unknown keyword is read in the target's draft
    /// too: what that draft does not define is inert in it.
    #[test]
    fn a_keyword_in_a_schema_a_ref_enters_is_ignored_and_kept_as_written_on_drafts_04_to_07() {
        let required: Value = json!({"dependentRequired": {"p": ["q"]}});
        let standalones: [Value; 5] = [
            x_naming(
                "#/dependentSchemas/a",
                &json!({"dependentSchemas": {"a": required}}),
            ),
            x_naming("#/prefixItems/0", &json!({"prefixItems": [required]})),
            x_naming("#/foo", &json!({"foo": required})),
            x_naming("#/foo/0/bar/a", &json!({"foo": [{"bar": {"a": required}}]})),
            x_naming(
                "#/foo",
                &json!({"foo": {"not": {"prefixItems": [false], "not": {}}}}),
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!({"p": 1}), json!([1])],
            &[true, true],
        );
        assert_eq!(expected, actual);
    }

    /// For each of `targets`, what [`verdicts_and_text`] gives for `standalone`, and that when
    /// all three readings give `verdicts` and the document holds `standalone` as written but for
    /// its refs, which name the definition `Inlined`.
    fn agreeing_and_actual(
        targets: &[TargetDialect],
        standalone: &Value,
        instances: &[Value],
        verdicts: &[bool],
    ) -> [Vec<Reading>; 2] {
        let expected: Vec<Reading> = targets
            .iter()
            .map(|target: &TargetDialect| {
                let inlined: String =
                    format!("\"$ref\":\"#{}/Inlined/", target.default_definitions_path());
                let text: String = standalone.to_string().replace("\"$ref\":\"#/", &inlined);
                (
                    [(); 3].map(|()| verdicts.to_vec()),
                    serde_json::from_str(&text).expect("json"),
                )
            })
            .collect();
        [expected, verdicts_and_text(targets, standalone, instances)]
    }

    /// A ref enters the unknown keyword it resolves to, not another one of that name deeper in
    /// the schema, which stays as written.
    #[test]
    fn an_unentered_dependent_schemas_named_like_an_entered_one_is_kept_as_written() {
        let [expected, actual]: [Vec<Reading>; 2] = agreeing_and_actual(
            &DRAFTS_04_TO_07,
            &json!({
                "dependentSchemas": {"b": {"type": "string"}},
                "properties": {
                    "c": {"$ref": "#/dependentSchemas/b"},
                    "n": {"dependentSchemas": {"k": {"dependentRequired": {"a": ["b"]}}}}
                }
            }),
            &[json!({"c": 1}), json!({"c": "a", "n": {"k": 1, "a": 1}})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unentered_prefix_items_named_like_an_entered_one_is_kept_as_written_on_2019_09() {
        let [expected, actual]: [Vec<Reading>; 2] = agreeing_and_actual(
            &[TargetDialect::Draft201909],
            &json!({
                "prefixItems": [{"type": "string"}],
                "properties": {
                    "c": {"$ref": "#/prefixItems/0"},
                    "n": {"prefixItems": [{"prefixItems": [true]}]}
                }
            }),
            &[json!({"c": 1}), json!({"c": "a", "n": [[1]]})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// The definition no ref names is left out of the document, as any such definition is.
    #[test]
    fn an_unentered_unknown_keyword_named_like_an_entered_one_is_kept_as_written_on_draft_04() {
        let standalone: Value = json!({
            "definitions": {"d": {"x-u": {"const": {"type": "string"}}}},
            "x-u": {"const": {"const": 1}},
            "properties": {
                "c": {"$ref": "#/x-u/const"},
                "n": {"x-u": {"const": {"const": 2}}}
            }
        });
        let document: Value = json!({
            "x-u": {"const": {"const": 1}},
            "properties": {
                "c": {"$ref": "#/definitions/Inlined/x-u/const"},
                "n": {"x-u": {"const": {"const": 2}}}
            }
        });
        let expected: Vec<Reading> = vec![([(); 3].map(|()| vec![true, true]), document)];
        let actual: Vec<Reading> = verdicts_and_text(
            &[TargetDialect::Draft04],
            &standalone,
            &[json!({"c": 1}), json!({"c": "a", "n": 3})],
        );
        assert_eq!(expected, actual);
    }

    /// The array form of `items` in a schema a ref enters is a tuple in the model too, whatever
    /// unknown keyword holds it, and the refs into it follow.
    #[test]
    fn an_array_items_in_a_schema_a_ref_enters_is_a_tuple_on_drafts_04_to_07() {
        let tuple: Value = json!({
            "items": [{"type": "string"}],
            "additionalItems": {"type": "number"}
        });
        let standalones: [Value; 4] = [
            x_naming(
                "#/dependentSchemas/b",
                &json!({"dependentSchemas": {"b": tuple}}),
            ),
            x_naming("#/foo", &json!({"foo": tuple})),
            x_naming("#/foo/0/bar", &json!({"foo": [{"bar": tuple}]})),
            x_naming(
                "#/bar",
                &json!({
                    "foo": tuple,
                    "bar": {
                        "items": [{"$ref": "#/foo/items/0"}],
                        "additionalItems": {"$ref": "#/foo/additionalItems"}
                    }
                }),
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!(["a", 1]), json!([1]), json!(["a", "b"])],
            &[true, false, false],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_array_items_alone_in_a_schema_a_ref_enters_is_a_tuple_on_drafts_04_to_07() {
        let standalones: [Value; 2] = ["dependentSchemas", "foo"].map(|keyword: &str| {
            x_naming(
                &format!("#/{keyword}/b"),
                &json!({keyword: {"b": {"items": [{"type": "string"}]}}}),
            )
        });
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!(["a", 1]), json!([1])],
            &[true, false],
        );
        assert_eq!(expected, actual);
    }

    /// A value a ref names inside a data keyword is a schema: its refs follow what the model
    /// holds inert or renames, and enter unknown keywords, while the value stays as written.
    #[test]
    fn a_ref_in_a_data_value_a_ref_names_keeps_its_schema_on_drafts_04_to_07() {
        let string: Value = json!({"type": "string"});
        let data: Value = json!({"allOf": [{"$ref": "#/dependentSchemas/s"}]});
        let standalones: [Value; 6] = [
            x_naming(
                "#/default",
                &json!({"dependentSchemas": {"s": string}, "default": {"$ref": "#/dependentSchemas/s"}}),
            ),
            x_naming(
                "#/enum/0",
                &json!({"dependentSchemas": {"s": string}, "enum": [data, {"x": 1}, {"x": "a"}]}),
            ),
            x_naming(
                "#/default/enum/0",
                &json!({"dependentSchemas": {"s": string}, "default": {"enum": [data]}}),
            ),
            x_naming(
                "#/foo/default",
                &json!({"dependentSchemas": {"s": string}, "foo": {"type": "null", "default": data}}),
            ),
            x_naming(
                "#/default",
                &json!({
                    "default": {"$ref": "#/foo"},
                    "foo": {"type": "string", "dependentRequired": {"p": ["q"]}}
                }),
            ),
            x_naming(
                "#/default",
                &json!({"items": [string], "default": {"$ref": "#/items/0"}}),
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!(1), json!("a")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// The value a ref names lies in inert keywords nested in each other, so its own ref is read
    /// back at the place it has in the document.
    #[test]
    fn a_ref_in_a_data_value_below_nested_inert_keywords_keeps_its_schema() {
        let targets: [TargetDialect; 4] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
        ];
        let standalone: Value = x_naming(
            "#/prefixItems/0/prefixItems/0/enum/0",
            &json!({"prefixItems": [
                {"prefixItems": [{"enum": [{"$ref": "#/prefixItems/1"}]}]},
                {"type": "string"}
            ]}),
        );
        let [expected, actual]: [Vec<Reading>; 2] = agreeing_and_actual(
            &targets,
            &standalone,
            &[json!({"x": 1}), json!({"x": "a"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// 2020-12 does not define `additionalItems`, so once a ref passes through one the model
    /// reads all of it, the refs in keywords no ref enters included.
    #[test]
    fn a_ref_through_an_additional_items_keeps_every_ref_below_it_on_drafts_04_to_07() {
        let string: Value = json!({"type": "string"});
        let inner: Value = json!({"$ref": "#/dependentSchemas/s"});
        let standalones: [Value; 3] = [
            x_naming(
                "#/additionalItems",
                &json!({
                    "dependentSchemas": {"s": string},
                    "additionalItems": {"type": "string", "dependentSchemas": {"b": inner}}
                }),
            ),
            x_naming(
                "#/additionalItems/properties/p",
                &json!({
                    "dependentSchemas": {"s": string},
                    "additionalItems": {
                        "properties": {"p": string},
                        "foo": {"additionalItems": {"dependentSchemas": {"b": inner}}}
                    }
                }),
            ),
            x_naming(
                "#/additionalItems/additionalItems",
                &json!({
                    "dependentSchemas": {"s": string},
                    "additionalItems": {
                        "dependentSchemas": {"b": inner},
                        "additionalItems": string
                    }
                }),
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!(1), json!("a")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_a_data_value_to_an_inert_const_keeps_its_token_on_draft_04() {
        let standalones: [Value; 1] = [x_naming(
            "#/default",
            &json!({"const": {"type": "string"}, "default": {"$ref": "#/const"}}),
        )];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &[TargetDialect::Draft04],
            &standalones,
            &[json!(1), json!("a")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4 ignores a `$id`, but the model and the document read the refs below it from there,
    /// so the ref below this one names nothing and enters no keyword.
    #[test]
    fn a_ref_below_a_dollar_id_on_draft_04_leaves_no_inert_key_in_the_document() {
        let named: &str = "#/definitions/dependentSchemas/d/dependentSchemas";
        let standalone: Value = json!({
            "definitions": {
                "additionalProperties": {"$id": "y/", "not": {"$ref": named}},
                "dependentSchemas": {"d": {"dependentSchemas": {}, "foo": {"$ref": named}}}
            }
        });
        let document: Value = document(TargetDialect::Draft04, &standalone).expect("a document");
        let expected: bool = false;
        let actual: bool = document.to_string().contains("json-schema-rs:inert:");
        assert_eq!(expected, actual);
    }

    /// A ref leads through `foo` to a keyword a `$ref` hides, which moves into the definitions and
    /// the ref with it, so no ref of the result enters `foo`.
    #[test]
    fn a_keyword_only_a_ref_to_a_moved_schema_led_through_is_kept_as_written() {
        let foo: Value = json!({
            "dependentSchemas": {"a": {"$ref": "#/foo", "not": {"type": "string"}}},
            "prefixItems": [{"const": 1}]
        });
        let standalone: Value = x_naming("#/foo/dependentSchemas/a/not", &json!({"foo": foo}));
        let expected: Vec<Value> = vec![foo; 3];
        let actual: Vec<Value> = inlined_on(&DRAFTS_04_TO_07, &standalone)
            .into_iter()
            .map(|inlined: Value| inlined["foo"].clone())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_moved_schema_reads_the_same_when_the_keyword_it_led_through_is_kept() {
        let standalone: Value = x_naming(
            "#/foo/dependentSchemas/a/not",
            &json!({
                "foo": {"dependentSchemas": {"a": {"$ref": "#/foo", "not": {"type": "string"}}}}
            }),
        );
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false]); 3];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &DRAFTS_04_TO_07,
            &standalone,
            &[json!({"x": "a"}), json!({"x": 1})],
        );
        assert_eq!(expected, actual);
    }

    /// `const` is unknown in draft 4, so its value has entries, whatever their names: `id` is one.
    #[test]
    fn an_entry_named_id_of_a_value_only_a_ref_makes_a_schema_is_kept_as_written_on_draft_04() {
        let standalone: Value = x_naming("#/const", &json!({"const": {"id": {"prefixItems": []}}}));
        let expected: Vec<Value> = vec![moved_into_inlined(&standalone)];
        let actual: Vec<Value> = inlined_on(&[TargetDialect::Draft04], &standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_error_for_a_ref_in_a_keyword_held_inert_names_the_keyword_as_written() {
        let standalone: Value = json!({
            "$ref": "#/prefixItems",
            "additionalItems": {},
            "prefixItems": [{"$ref": "#/additionalItems/definitions"}]
        });
        let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| {
                vec![ReverseCodeGenError::UnrepresentableKeyword {
                    dialect: *target,
                    keyword: "$ref".to_string(),
                    pointer: "/prefixItems/0".to_string(),
                }]
            })
            .collect();
        let actual: Vec<Vec<ReverseCodeGenError>> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| {
                document(*target, &standalone)
                    .expect_err("a ref to a hidden keyword's map is an error")
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Standalones that differ in the unknown keyword a ref leads through, the entry and the
    /// keyword it names there, how far it goes, and what the `$ref` that hides that keyword names.
    fn standalones_with_refs_through_unknown_keywords() -> Vec<Value> {
        let mut standalones: Vec<Value> = Vec::new();
        let innermost: Value = json!({
            "const": {"prefixItems": []},
            "dependentRequired": {"a": ["b"]},
            "id": {"dependentSchemas": {}}
        });
        for outer in [
            "foo",
            "const",
            "examples",
            "prefixItems",
            "dependentSchemas",
        ] {
            for entry in ["a", "id", "const", "0"] {
                for inner in ["not", "const", "prefixItems", "dependentSchemas", "bar"] {
                    let named: String = format!("#/{outer}/{entry}/{inner}");
                    let references: [String; 5] = [
                        named.clone(),
                        format!("{named}/id"),
                        format!("{named}/nowhere"),
                        format!("#/{outer}/{entry}"),
                        format!("#/{outer}"),
                    ];
                    for reference in &references {
                        for hiding in [None, Some(format!("#/{outer}")), Some(format!("{named}/x"))]
                        {
                            let mut holder: Value = json!({inner: innermost});
                            if let Some(hiding) = hiding {
                                holder["$ref"] = json!(hiding);
                            }
                            let value: Value = if entry == "0" {
                                json!([holder])
                            } else {
                                json!({entry: holder})
                            };
                            standalones.push(x_naming(reference, &json!({outer: value})));
                        }
                    }
                }
            }
        }
        // `examples` holds a list in the drafts that define it.
        standalones
            .retain(|standalone: &Value| Schema::try_from(standalone.to_string().as_str()).is_ok());
        standalones
    }

    /// Standalones that differ in where a keyword some draft lacks stands, and in the identifiers
    /// and the `$schema` beside it.
    fn standalones_with_identifiers_beside_unknown_keywords() -> Vec<Value> {
        let mut standalones: Vec<Value> = Vec::new();
        let schemas: [Option<&str>; 6] = [
            None,
            Some("http://json-schema.org/draft-04/schema#"),
            Some("http://json-schema.org/draft-06/schema#"),
            Some("http://json-schema.org/draft-07/schema#"),
            Some("https://json-schema.org/draft/2019-09/schema"),
            Some("https://json-schema.org/draft/2020-12/schema"),
        ];
        let identifiers: [Value; 8] = [
            json!({}),
            json!({"$id": "urn:b"}),
            json!({"id": "urn:b"}),
            json!({"$id": "urn:b", "id": "urn:c"}),
            json!({"$id": "#b"}),
            json!({"$id": "#b", "id": "urn:c"}),
            json!({"$id": 1, "id": "urn:c"}),
            json!({"$id": "urn:b", "id": {"const": 1}}),
        ];
        for schema in schemas {
            for identifier in &identifiers {
                for unknown in [
                    json!({"const": 1}),
                    json!({"dependentRequired": {"a": ["b"]}}),
                    json!({"dependentSchemas": {"a": {"$id": "urn:d", "const": 1}}}),
                    json!({"prefixItems": [{"id": "urn:d", "const": 1}]}),
                    json!({"properties": {"p": {"$ref": "#/definitions/A"}, "q": {"const": 1}}}),
                ] {
                    let mut inner: Value = identifier.clone();
                    if let (Value::Object(inner), Value::Object(unknown)) = (&mut inner, unknown) {
                        inner.extend(unknown);
                        if let Some(schema) = schema {
                            inner.insert("$schema".to_string(), json!(schema));
                        }
                    }
                    standalones.extend([
                        json!({"items": inner}),
                        json!({"definitions": {"A": inner}, "items": {"$ref": "#/definitions/A"}}),
                        json!({"foo": {"A": inner}, "items": {"$ref": "#/foo/A"}}),
                        json!({"$id": "urn:a", "definitions": {"A": {}}, "not": {"items": inner}}),
                        json!({"$ref": "#/definitions/A", "definitions": {"A": {"not": inner}}}),
                        json!({"foo": {"A": {"allOf": [inner]}}, "not": {"$ref": "#/foo/A"}}),
                    ]);
                }
            }
        }
        standalones
    }

    /// Each of [`standalones_with_refs_through_unknown_keywords`] and
    /// [`standalones_with_identifiers_beside_unknown_keywords`] whose document, or whose errors,
    /// for `target` hold an inert key.
    fn standalones_that_show_an_inert_key(target: TargetDialect) -> Vec<Value> {
        standalones_with_refs_through_unknown_keywords()
            .into_iter()
            .chain(standalones_with_identifiers_beside_unknown_keywords())
            .filter(|standalone: &Value| {
                let shown: String = match document(target, standalone) {
                    Ok(document) => document.to_string(),
                    Err(errors) => format!("{errors:?}"),
                };
                shown.contains(super::INERT_PREFIX)
            })
            .collect()
    }

    #[test]
    fn no_document_or_error_holds_an_inert_key_on_draft_04() {
        let expected: Vec<Value> = Vec::new();
        let actual: Vec<Value> = standalones_that_show_an_inert_key(TargetDialect::Draft04);
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_document_or_error_holds_an_inert_key_on_draft_06() {
        let expected: Vec<Value> = Vec::new();
        let actual: Vec<Value> = standalones_that_show_an_inert_key(TargetDialect::Draft06);
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_document_or_error_holds_an_inert_key_on_draft_07() {
        let expected: Vec<Value> = Vec::new();
        let actual: Vec<Value> = standalones_that_show_an_inert_key(TargetDialect::Draft07);
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_document_or_error_holds_an_inert_key_on_draft_2019_09() {
        let expected: Vec<Value> = Vec::new();
        let actual: Vec<Value> = standalones_that_show_an_inert_key(TargetDialect::Draft201909);
        assert_eq!(expected, actual);
    }

    /// Standalones with an identifier `keyword` no resource starts at, in every position, each of
    /// which accepts `{"x": {"p": "a"}}` and rejects `{"x": {"p": 1}}` through a `$ref` below it.
    /// `naming` is the identifier keyword of the draft.
    fn standalones_with_an_ignored_identifier(keyword: &str, naming: &str) -> Vec<Value> {
        let string: Value = json!({"type": "string"});
        let holder: Value = json!({"properties": {"p": {"$ref": "#/definitions/A"}}});
        let with = |mut schema: Value, entries: &[(&str, Value)]| -> Value {
            for (key, value) in entries {
                schema[*key] = value.clone();
            }
            schema
        };
        let ignored: Value = with(holder.clone(), &[(keyword, json!("urn:b"))]);
        vec![
            // In a subschema, the root, a definition, and a subschema of a definition.
            json!({"definitions": {"A": string}, "properties": {"x": ignored}}),
            json!({keyword: "urn:b", "definitions": {"A": string}, "properties": {"x": holder}}),
            json!({
                "definitions": {"A": string, "B": ignored},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }),
            json!({
                "definitions": {"A": string, "B": {"allOf": [ignored]}},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }),
            // In a value of an unknown keyword a ref enters.
            json!({
                "definitions": {"A": string},
                "foo": {"B": ignored},
                "properties": {"x": {"$ref": "#/foo/B"}}
            }),
            // Below an identifier the draft reads, and beside one.
            json!({naming: "urn:a", "definitions": {"A": string}, "properties": {"x": ignored}}),
            json!({"properties": {"x": with(
                ignored.clone(),
                &[(naming, json!("urn:c")), ("definitions", json!({"A": string}))],
            )}}),
            // The ref names the resource the draft reads, not the one it ignores.
            json!({
                "definitions": {
                    "A": {naming: "urn:c", "type": "string"},
                    "B": {keyword: "urn:c", "type": "integer"}
                },
                "properties": {"x": {"properties": {"p": {"$ref": "urn:c"}}}}
            }),
            // Twice, as a fragment, and as no string.
            json!({
                "definitions": {"A": with(string.clone(), &[(keyword, json!("urn:b"))])},
                "properties": {"x": ignored}
            }),
            json!({"definitions": {"A": string}, "properties": {
                "x": with(holder.clone(), &[(keyword, json!("#b"))])
            }}),
            json!({"definitions": {"A": string}, "properties": {
                "x": with(holder.clone(), &[(keyword, json!({"type": "integer"}))])
            }}),
        ]
    }

    /// For each of [`standalones_with_an_ignored_identifier`] for `target`, the verdicts of its
    /// three readings: expected, then actual.
    fn ignored_identifiers_expected_and_actual(
        target: TargetDialect,
        keyword: &str,
        naming: &str,
    ) -> [Vec<[Vec<bool>; 3]>; 2] {
        let standalones: Vec<Value> = standalones_with_an_ignored_identifier(keyword, naming);
        let instances: [Value; 2] = [json!({"x": {"p": "a"}}), json!({"x": {"p": 1}})];
        let actual: Vec<[Vec<bool>; 3]> = standalones
            .iter()
            .flat_map(|standalone: &Value| {
                verdicts_beside_target_reading_on(&[target], standalone, &instances)
            })
            .collect();
        [
            vec![[(); 3].map(|()| vec![true, false]); standalones.len()],
            actual,
        ]
    }

    #[test]
    fn a_dollar_id_opens_no_resource_on_draft_04() {
        let [expected, actual]: [Vec<[Vec<bool>; 3]>; 2] =
            ignored_identifiers_expected_and_actual(TargetDialect::Draft04, "$id", "id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_opens_no_resource_on_draft_06() {
        let [expected, actual]: [Vec<[Vec<bool>; 3]>; 2] =
            ignored_identifiers_expected_and_actual(TargetDialect::Draft06, "id", "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_opens_no_resource_on_draft_07() {
        let [expected, actual]: [Vec<[Vec<bool>; 3]>; 2] =
            ignored_identifiers_expected_and_actual(TargetDialect::Draft07, "id", "$id");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_opens_no_resource_on_draft_2019_09() {
        let [expected, actual]: [Vec<[Vec<bool>; 3]>; 2] =
            ignored_identifiers_expected_and_actual(TargetDialect::Draft201909, "id", "$id");
        assert_eq!(expected, actual);
    }

    /// Only the identifier `id` of draft 4 names a resource, so a `$id` stays the unknown keyword
    /// it is, with the unknown keywords beside it.
    #[test]
    fn a_dollar_id_beside_a_schema_keyword_is_kept_as_written_on_draft_04() {
        let standalone: Value = json!({"items": {
            "$id": "urn:b",
            "$schema": "http://json-schema.org/draft-04/schema#",
            "const": 1
        }});
        let expected: Vec<Reading> =
            kept_as_written(&[TargetDialect::Draft04], &standalone, &[true, true]);
        let actual: Vec<Reading> = verdicts_and_text(
            &[TargetDialect::Draft04],
            &standalone,
            &[json!([1]), json!([2])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dollar_id_beside_an_id_is_kept_as_written_on_draft_04() {
        let standalone: Value = json!({"items": {
            "$id": "urn:b",
            "$schema": "http://json-schema.org/draft-04/schema#",
            "const": 1,
            "id": "urn:c",
            "type": "integer"
        }});
        let expected: Vec<Reading> =
            kept_as_written(&[TargetDialect::Draft04], &standalone, &[true, false]);
        let actual: Vec<Reading> = verdicts_and_text(
            &[TargetDialect::Draft04],
            &standalone,
            &[json!([2]), json!(["a"])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_ignored_identifier_in_instance_data_is_kept_as_written_on_drafts_04_to_07() {
        let data: Value = json!({"$id": "urn:b", "id": "urn:c"});
        let standalone: Value = json!({"default": data, "items": {"enum": [data]}});
        let expected: Vec<Reading> = kept_as_written(&DRAFTS_04_TO_07, &standalone, &[true, false]);
        let actual: Vec<Reading> =
            verdicts_and_text(&DRAFTS_04_TO_07, &standalone, &[json!([data]), json!([1])]);
        assert_eq!(expected, actual);
    }

    /// A draft-4 `id` in an unknown keyword a ref enters names its resource in the model too.
    #[test]
    fn an_id_in_an_unknown_keyword_a_ref_enters_names_its_resource_on_draft_04() {
        let standalone: Value = json!({
            "foo": {"A": {
                "id": "urn:b",
                "definitions": {"A": {"type": "string"}},
                "items": {"$ref": "#/definitions/A"}
            }},
            "$ref": "#/foo/A"
        });
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft04],
            &standalone,
            &[json!(["a"]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    /// The enclosing 2019-09 schema's `$id` names an embedded draft-4 resource, so the anchor in
    /// it is not one of the document's.
    #[test]
    fn an_embedded_draft_04_resource_keeps_its_anchors_on_draft_2019_09() {
        let standalone: Value = json!({
            "definitions": {"B": {
                "$id": "urn:c",
                "$schema": "http://json-schema.org/draft-04/schema#",
                "dependencies": {"p": {"id": "#a"}}
            }},
            "properties": {"q": {"additionalProperties": {"$anchor": "a", "type": "string"}}}
        });
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft201909],
            &standalone,
            &[json!({"q": {"x": "a"}}), json!({"q": {"x": 1}})],
        );
        assert_eq!(expected, actual);
    }

    /// Data no ref names keeps what looks like a ref or a keyword the draft does not define.
    #[test]
    fn data_no_ref_names_is_kept_as_written_beside_a_keyword_a_ref_enters() {
        let data: Value = json!({"$ref": "dependentSchemas/s", "dependentRequired": {"a": ["b"]}});
        let [expected, actual]: [Vec<Reading>; 2] = agreeing_and_actual(
            &DRAFTS_04_TO_07,
            &json!({
                "dependentSchemas": {"s": {"type": "string"}},
                "default": data,
                "properties": {"x": {"$ref": "#/dependentSchemas/s"}, "y": {"enum": [data]}}
            }),
            &[json!({"x": 1}), json!({"x": "a"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn data_in_a_schema_a_ref_enters_is_kept_as_written_on_drafts_04_to_07() {
        let data: Value = json!({"const": 1, "dependentRequired": {"p": ["q"]}});
        let standalones: [Value; 1] = [x_naming(
            "#/foo",
            &json!({"foo": {"enum": [data], "default": {"prefixItems": []}}}),
        )];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[data, json!(1)],
            &[true, false],
        );
        assert_eq!(expected, actual);
    }

    /// A resource inside an unknown keyword a ref enters resolves its own refs into what it
    /// holds inert.
    #[test]
    fn a_ref_of_a_resource_a_ref_enters_follows_its_inert_keyword_on_drafts_06_and_07() {
        let resource: Value = json!({
            "$id": "https://example.com/r",
            "dependentSchemas": {"a": {"type": "string"}},
            "properties": {"y": {"$ref": "#/dependentSchemas/a"}}
        });
        let standalone: Value = x_naming("#/foo", &json!({"foo": resource}));
        let targets: [TargetDialect; 2] = [TargetDialect::Draft06, TargetDialect::Draft07];
        let written: Value = json!({
            "foo": resource,
            "properties": {"x": {"$ref": "#/definitions/Inlined/foo"}}
        });
        let expected: Vec<Reading> = kept_as_written(&targets, &written, &[false, true]);
        let actual: Vec<Reading> = verdicts_and_text(
            &targets,
            &standalone,
            &[json!({"x": {"y": 1}}), json!({"x": {"y": "a"}})],
        );
        assert_eq!(expected, actual);
    }

    /// For each (target, standalone, text), the verdicts and text of `standalone` when all three
    /// readings give `verdicts` and the document holds `text`, then the actual ones.
    fn read_as_and_actual(
        cases: &[(TargetDialect, Value, Value)],
        instances: &[Value],
        verdicts: &[bool],
    ) -> [Vec<Vec<Reading>>; 2] {
        [
            cases
                .iter()
                .map(|(target, _, text)| kept_as_written(&[*target], text, verdicts))
                .collect(),
            cases
                .iter()
                .map(|(target, standalone, _)| verdicts_and_text(&[*target], standalone, instances))
                .collect(),
        ]
    }

    /// `standalone` on `target`, kept as written, its refs included.
    fn unmoved(target: TargetDialect, standalone: Value) -> (TargetDialect, Value, Value) {
        (target, standalone.clone(), standalone)
    }

    #[test]
    fn refs_by_the_root_id_into_an_inert_dependent_schemas_keep_their_schemas() {
        let held = |id_keyword: &str, id: &str, reference: &str| -> Value {
            x_naming(
                reference,
                &json!({id_keyword: id, "dependentSchemas": {"a": {"type": "string"}}}),
            )
        };
        let uri: &str = "https://example.com/a/s.json";
        let absolute: String = format!("{uri}#/dependentSchemas/a");
        let relative: &str = "s.json#/dependentSchemas/a";
        let urn: &str = "urn:s#/dependentSchemas/a";
        let mut cases: Vec<(TargetDialect, Value, Value)> = Vec::new();
        for (target, id_keyword) in [
            (TargetDialect::Draft04, "id"),
            (TargetDialect::Draft06, "$id"),
            (TargetDialect::Draft07, "$id"),
        ] {
            for (id, reference) in [
                ("urn:s", urn),
                ("urn:s#", urn),
                (uri, absolute.as_str()),
                (uri, relative),
                ("s.json", relative),
                (uri, "#/dependentSchemas/a"),
            ] {
                cases.push(unmoved(target, held(id_keyword, id, reference)));
            }
        }
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &cases,
            &[json!({"x": 1}), json!({"x": "s"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_by_the_root_id_through_defs_into_an_inert_dependent_schemas_keeps_its_schema() {
        let through = |container: &str| -> Value {
            x_naming(
                &format!("https://example.com/s#/{container}/d/dependentSchemas/a"),
                &json!({
                    "$id": "https://example.com/s",
                    container: {"d": {"dependentSchemas": {"a": {"type": "string"}}}}
                }),
            )
        };
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &[(
                TargetDialect::Draft07,
                through("$defs"),
                through("definitions"),
            )],
            &[json!({"x": 1}), json!({"x": "s"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_by_a_nested_id_that_resolves_against_the_root_id_keeps_its_schema() {
        let nested = |id_keyword: &str| -> Value {
            x_naming(
                "https://example.com/a/n.json#/dependentSchemas/a",
                &json!({
                    id_keyword: "https://example.com/a/s.json",
                    "definitions": {"n": {
                        id_keyword: "n.json",
                        "dependentSchemas": {"a": {"type": "string"}}
                    }}
                }),
            )
        };
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &[
                unmoved(TargetDialect::Draft04, nested("id")),
                unmoved(TargetDialect::Draft06, nested("$id")),
                unmoved(TargetDialect::Draft07, nested("$id")),
            ],
            &[json!({"x": 1}), json!({"x": "s"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_beside_an_anchor_only_root_id_follows_its_inert_keyword_on_drafts_06_and_07() {
        let standalone: Value = x_naming(
            "#/dependentSchemas/a",
            &json!({"$id": "#x", "dependentSchemas": {"a": {"type": "string"}}}),
        );
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &[TargetDialect::Draft06, TargetDialect::Draft07],
            &[standalone],
            &[json!(1), json!("s")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// Drafts 4 to 7 ignore an identifier beside a `$ref`, so refs are read as if it were absent,
    /// at the root, below it and in what a ref enters. The document drops it.
    #[test]
    fn an_identifier_beside_a_ref_names_nothing_to_refs_into_an_inert_keyword() {
        let string: Value = json!({"type": "string"});
        let entered: Value = json!({"type": "string", "dependentRequired": {"a": ["b"]}});
        let entered_text: Value = moved_into_inlined(&json!({
            "dependentSchemas": {"y": entered},
            "foo": {"q": {"$ref": "#/dependentSchemas/y"}},
            "properties": {"x": {"$ref": "#/foo/q"}}
        }));
        let cases: [(TargetDialect, Value, Value); 4] = [
            (
                TargetDialect::Draft07,
                json!({
                    "$id": "urn:s",
                    "$ref": "#/dependentSchemas/r",
                    "dependentSchemas": {
                        "a": string,
                        "r": {"properties": {"x": {"$ref": "#/dependentSchemas/a"}}}
                    }
                }),
                json!({
                    "allOf": [{"$ref": "#/definitions/Inlined/dependentSchemas/r"}],
                    "dependentSchemas": {
                        "a": string,
                        "r": {"properties": {
                            "x": {"$ref": "#/definitions/Inlined/dependentSchemas/a"}
                        }}
                    }
                }),
            ),
            (
                TargetDialect::Draft07,
                json!({
                    "$id": "urn:s",
                    "dependentSchemas": {"a": string},
                    "properties": {"x": {"$id": "urn:q", "$ref": "urn:s#/dependentSchemas/a"}}
                }),
                json!({
                    "$id": "urn:s",
                    "dependentSchemas": {"a": string},
                    "properties": {"x": {"$ref": "urn:s#/dependentSchemas/a"}}
                }),
            ),
            (
                TargetDialect::Draft07,
                x_naming(
                    "#/foo/q",
                    &json!({
                        "dependentSchemas": {"y": entered},
                        "foo": {"q": {"$id": "n.json", "$ref": "#/dependentSchemas/y"}}
                    }),
                ),
                entered_text.clone(),
            ),
            (
                TargetDialect::Draft04,
                x_naming(
                    "#/foo/q",
                    &json!({
                        "dependentSchemas": {"y": entered},
                        "foo": {"q": {"id": "n.json", "$ref": "#/dependentSchemas/y"}}
                    }),
                ),
                entered_text,
            ),
        ];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &cases,
            &[json!({"x": 1}), json!({"x": "s"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_resource_with_the_root_id_is_an_error_beside_an_inert_dependent_schemas() {
        let standalone: Value = x_naming(
            "urn:s#/dependentSchemas/a",
            &json!({
                "$id": "urn:s",
                "definitions": {"n": {"$id": "urn:s"}},
                "dependentSchemas": {"a": {"type": "string"}}
            }),
        );
        let expected: Result<(), Vec<String>> = Err(vec![
            "`#/properties/s/definitions/n` ($id \"urn:s\") resolves to the same URI as \
             `#/properties/s` ($id \"urn:s\")"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = invalid_reasons(TargetDialect::Draft07, &standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_by_the_root_id_follows_a_tuple_entry_on_drafts_06_to_2019_09() {
        let standalone: Value = json!({
            "$id": "urn:s",
            "items": [{"type": "string"}],
            "additionalItems": {"$ref": "urn:s#/items/0"}
        });
        let cases: [(TargetDialect, Value, Value); 3] = [
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
        ]
        .map(|target: TargetDialect| unmoved(target, standalone.clone()));
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &cases,
            &[json!(["a", 1]), json!(["a", "b"])],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// A draft-4 `id` in what a ref enters names a resource, as the standalone reads it.
    #[test]
    fn a_draft_04_id_in_an_inert_dependent_schemas_a_ref_enters_names_its_schema() {
        let cases: [(TargetDialect, Value, Value); 2] = [
            json!({
                "dependentSchemas": {"a": {"id": "https://example.com/n", "type": "string"}},
                "properties": {
                    "w": {"$ref": "#/dependentSchemas/a"},
                    "x": {"$ref": "https://example.com/n"}
                }
            }),
            // An `id` alone is a schema too.
            json!({
                "dependentSchemas": {"a": {"id": "https://example.com/n"}},
                "properties": {
                    "w": {"$ref": "#/dependentSchemas/a"},
                    "x": {"allOf": [{"$ref": "https://example.com/n"}], "type": "string"}
                }
            }),
        ]
        .map(|standalone: Value| {
            let text: Value = moved_into_inlined(&standalone);
            (TargetDialect::Draft04, standalone, text)
        });
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &cases,
            &[json!({"x": 1}), json!({"x": "s"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// The converter matches a ref by the end of its pointer, so it reaches this second
    /// `dependentSchemas` too, which no ref names: what is in it is not reported.
    #[test]
    fn an_unentered_dependent_schemas_whose_schemas_cannot_convert_is_kept_as_written() {
        let standalone: Value = json!({
            "$id": "s.json",
            "dependentSchemas": {"a": {"type": "string"}},
            "properties": {
                "x": {"$ref": "#/dependentSchemas/a"},
                "y": {"dependentSchemas": {"b": {"prefixItems": [{}], "additionalItems": {}}}}
            }
        });
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = read_as_and_actual(
            &[unmoved(TargetDialect::Draft07, standalone)],
            &[json!({"x": 1}), json!({"x": "s"})],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    /// An identifier inside a keyword the target ignores names nothing there, so a second
    /// schema may carry it, and only that one is named by a ref.
    #[test]
    fn an_identifier_in_an_inert_dependent_schemas_or_const_names_nothing() {
        let cases: [(TargetDialect, Value, Value); 3] = [
            (
                TargetDialect::Draft07,
                json!({"dependentSchemas": {"a": {"$id": "https://example.com/r", "type": "string"}}}),
                json!({"$id": "https://example.com/r", "type": "integer"}),
            ),
            (
                TargetDialect::Draft07,
                json!({"dependentSchemas": {"a": {"$id": "#r", "type": "string"}}}),
                json!({"$id": "#r", "type": "integer"}),
            ),
            (
                TargetDialect::Draft04,
                json!({"const": {"id": "#r", "type": "string"}}),
                json!({"id": "#r", "type": "integer"}),
            ),
        ];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = vec![vec![[(); 3].map(|()| vec![true, false])]; 3];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = cases
            .iter()
            .map(|(target, standalone, named)| {
                let reference: &Value = named.get("$id").unwrap_or(&named["id"]);
                let mut standalone: Value = standalone.clone();
                standalone["properties"] = json!({"n": named, "x": {"$ref": reference}});
                verdicts_beside_target_reading_on(
                    &[*target],
                    &standalone,
                    &[json!({"x": 1}), json!({"x": "a"})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_error_inside_an_inert_dependent_schemas_names_the_keyword_as_written() {
        let expected: Result<(), Vec<String>> = Err(vec![
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: "unevaluatedProperties".to_string(),
                pointer: "/definitions/Inlined/dependentSchemas/a".to_string(),
            }
            .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = invalid_reasons(
            TargetDialect::Draft07,
            &x_naming(
                "#/dependentSchemas/a",
                &json!({"dependentSchemas": {"a": {"unevaluatedProperties": false}}}),
            ),
        );
        assert_eq!(expected, actual);
    }

    // --- keys under the inert prefix that name no inert keyword ---

    #[test]
    fn a_key_under_the_inert_prefix_that_names_no_inert_keyword_is_kept_as_written() {
        let cases: [(TargetDialect, Value); 3] = [
            (
                TargetDialect::Draft04,
                json!({"json-schema-rs:inert:type": "string"}),
            ),
            (
                TargetDialect::Draft07,
                json!({"json-schema-rs:inert:const": 1, "json-schema-rs:inert:": 1}),
            ),
            (
                TargetDialect::Draft201909,
                json!({"json-schema-rs:inert:dependentRequired": {"a": ["b"]}}),
            ),
        ];
        let expected: Vec<Vec<Reading>> = cases
            .iter()
            .map(|(target, standalone)| kept_as_written(&[*target], standalone, &[true]))
            .collect();
        let actual: Vec<Vec<Reading>> = cases
            .iter()
            .map(|(target, standalone)| {
                verdicts_and_text(&[*target], standalone, &[json!({"a": 1})])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_key_under_the_inert_prefix_that_names_no_inert_keyword_keeps_its_token() {
        let standalones: [Value; 1] = [x_naming(
            "#/json-schema-rs:inert:type",
            &json!({"json-schema-rs:inert:type": {"type": "string"}}),
        )];
        let [expected, actual]: [Vec<Vec<Reading>>; 2] = refs_kept_as_written(
            &DRAFTS_04_TO_07,
            &standalones,
            &[json!(1), json!("a")],
            &[false, true],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_hand_written_key_under_the_inert_prefix_that_names_no_inert_keyword_is_kept() {
        let root: Value = json!({
            "json-schema-rs:inert:type": "string",
            "properties": {"a": {"json-schema-rs:inert:type": "string"}}
        });
        let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft07),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema(serde_json::from_value(root.clone()).expect("a schema"))
        .expect("generated");
        let mut expected: Value = root;
        expected["$schema"] = json!(DRAFT_07);
        let actual: Value = generated.to_value();
        assert_eq!(expected, actual);
    }

    /// Only a standalone is read in the target's draft: a hand-written body is the model's.
    #[test]
    fn hand_written_dependent_keywords_and_const_are_the_models_on_draft_04() {
        let root: Value = json!({"properties": {
            "a": {"const": 1},
            "b": {"dependentRequired": {"p": ["q"]}},
            "c": {"dependentSchemas": {"p": {"required": ["q"]}}}
        }});
        let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft04),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema(serde_json::from_value(root).expect("a schema"))
        .expect("generated");
        let expected: Value = json!({"$schema": DRAFT_04, "properties": {
            "a": {"enum": [1]},
            "b": {"dependencies": {"p": ["q"]}},
            "c": {"dependencies": {"p": {"required": ["q"]}}}
        }});
        let actual: Value = generated.to_value();
        assert_eq!(expected, actual);
    }

    // --- keywords beside a `$ref` that hides them ---

    /// A schema whose property `x` is a `$ref` to anything beside `siblings`, with the keywords
    /// of `rest`.
    fn x_beside(siblings: &Value, rest: &Value) -> Value {
        let mut standalone: Value = rest.clone();
        standalone["definitions"] = json!({"t": {}});
        standalone["properties"]["x"] = siblings.clone();
        standalone["properties"]["x"]["$ref"] = json!("#/definitions/t");
        standalone
    }

    /// For each of `standalones`, the verdicts on `instances` for each of drafts 4 to 7.
    fn verdicts_on_drafts_04_to_07(
        standalones: &[Value],
        instances: &[Value],
    ) -> Vec<Vec<[Vec<bool>; 3]>> {
        standalones
            .iter()
            .map(|standalone: &Value| {
                verdicts_beside_target_reading_on(&DRAFTS_04_TO_07, standalone, instances)
            })
            .collect()
    }

    /// Each keyword that cannot be written for `target` in `standalone`, with its place.
    fn unrepresentable(target: TargetDialect, standalone: &Value) -> Vec<String> {
        document(target, standalone)
            .expect_err("an error")
            .iter()
            .map(|error: &ReverseCodeGenError| match error {
                ReverseCodeGenError::UnrepresentableKeyword {
                    keyword, pointer, ..
                } => format!("{keyword} at {pointer}"),
                other => other.to_string(),
            })
            .collect()
    }

    /// What [`verdicts_on_drafts_04_to_07`] gives when every reading of `count` standalones
    /// agrees on `verdicts`.
    fn agreeing(count: usize, verdicts: &[bool]) -> Vec<Vec<[Vec<bool>; 3]>> {
        vec![vec![[(); 3].map(|()| verdicts.to_vec()); 3]; count]
    }

    #[test]
    fn a_keyword_beside_a_ref_without_schema_is_ignored_on_drafts_04_to_07() {
        let siblings: [Value; 9] = [
            json!({"type": "string"}),
            json!({"allOf": [{"type": "string"}]}),
            json!({"minimum": 5}),
            json!({"enum": ["a"]}),
            json!({"const": "a"}),
            json!({"not": {}}),
            json!({"items": [{"type": "string"}]}),
            json!({"dependencies": {"a": ["b"]}}),
            json!({"dependentRequired": {"a": ["b"]}, "prefixItems": [false]}),
        ];
        let standalones: Vec<Value> = siblings
            .iter()
            .map(|siblings: &Value| x_beside(siblings, &json!({})))
            .collect();
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(9, &[true, true, true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> = verdicts_on_drafts_04_to_07(
            &standalones,
            &[json!({"x": 1}), json!({"x": {"a": 1}}), json!({"x": [1]})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_beside_a_ref_at_the_root_without_schema_is_ignored_on_drafts_04_to_07() {
        let standalones: [Value; 1] = [json!({
            "$ref": "#/definitions/t",
            "required": ["p"],
            "definitions": {"t": {"type": "object"}}
        })];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[true, false]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> =
            verdicts_on_drafts_04_to_07(&standalones, &[json!({}), json!(1)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_beside_a_ref_in_a_schema_a_ref_enters_is_ignored_on_drafts_04_to_07() {
        let standalones: [Value; 2] = ["foo", "dependentSchemas"].map(|keyword: &str| {
            let mut standalone: Value = x_naming(
                &format!("#/{keyword}/a"),
                &json!({"definitions": {"t": {}}}),
            );
            standalone[keyword] = json!({"a": {"$ref": "#/definitions/t", "type": "string"}});
            standalone
        });
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(2, &[true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> =
            verdicts_on_drafts_04_to_07(&standalones, &[json!({"x": 1})]);
        assert_eq!(expected, actual);
    }

    /// `y` names a schema inside a keyword the `$ref` of `x` hides: by its place, by its URI
    /// and by its anchor.
    #[test]
    fn a_ref_into_a_keyword_beside_a_ref_keeps_its_schema_on_drafts_04_to_07() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(4, &[true, false, true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> = [
            ("allOf", "#/properties/x/allOf/0"),
            ("enum", "#/properties/x/enum/0"),
            ("allOf", "http://example.com/s"),
            ("anyOf", "#s"),
        ]
        .into_iter()
        .map(|(keyword, reference): (&str, &str)| {
            DRAFTS_04_TO_07
                .iter()
                .flat_map(|target: &TargetDialect| {
                    let id: &str = match target {
                        TargetDialect::Draft04 => "id",
                        _ => "$id",
                    };
                    let mut named: Value = json!({"type": "string"});
                    if !reference.starts_with("#/") {
                        named[id] = json!(reference);
                    }
                    verdicts_beside_target_reading_on(
                        &[*target],
                        &x_beside(
                            &json!({keyword: [named]}),
                            &json!({"properties": {"y": {"$ref": reference}}}),
                        ),
                        &[json!({"x": 1}), json!({"y": 1}), json!({"y": "a"})],
                    )
                })
                .collect()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn what_asserts_nothing_beside_a_ref_without_schema_is_kept_on_drafts_04_to_07() {
        let standalone: Value = json!({
            "$ref": "#/definitions/t",
            "title": "T",
            "default": 1,
            "x-unknown": {"type": "string"},
            "type": "string",
            "definitions": {"t": {"type": "number"}}
        });
        let expected: Vec<Reading> = vec![
            (
                [(); 3].map(|()| vec![true, false]),
                json!({
                    "allOf": [{"$ref": "#/definitions/t"}],
                    "title": "T",
                    "default": 1,
                    "x-unknown": {"type": "string"}
                }),
            );
            3
        ];
        let actual: Vec<Reading> =
            verdicts_and_text(&DRAFTS_04_TO_07, &standalone, &[json!(1), json!("a")]);
        assert_eq!(expected, actual);
    }

    /// `if` and `unevaluatedProperties` cannot be written in every draft, but hidden they need
    /// not be.
    #[test]
    fn a_keyword_the_target_lacks_beside_a_ref_without_schema_is_no_error() {
        let standalones: [Value; 1] = [x_beside(
            &json!({"unevaluatedProperties": false, "if": {}, "then": false}),
            &json!({}),
        )];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> =
            verdicts_on_drafts_04_to_07(&standalones, &[json!({"x": {"a": 1}})]);
        assert_eq!(expected, actual);
    }

    /// The validator rejects a ref to the value of `properties`, which is no schema.
    #[test]
    fn a_ref_to_a_keyword_map_beside_a_ref_is_an_error_on_drafts_04_to_07() {
        let expected: Vec<Vec<String>> =
            vec![vec!["$ref at /properties/y".to_string()]; DRAFTS_04_TO_07.len() * 2];
        let actual: Vec<Vec<String>> = [
            (
                "#/properties/x/properties",
                json!({"properties": {"p": {}}}),
            ),
            (
                "#/properties/x/allOf/0/properties",
                json!({"allOf": [{"properties": {"p": {}}}]}),
            ),
        ]
        .iter()
        .flat_map(|(reference, siblings): &(&str, Value)| {
            let standalone: Value =
                x_beside(siblings, &json!({"properties": {"y": {"$ref": reference}}}));
            DRAFTS_04_TO_07.map(|target: TargetDialect| unrepresentable(target, &standalone))
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// In data a ref makes any object a schema, whatever its key.
    #[test]
    fn a_ref_to_a_value_in_an_enum_beside_a_ref_keeps_its_schema_on_drafts_04_to_07() {
        let standalones: [Value; 1] = [x_beside(
            &json!({"enum": [{"properties": {"type": "string"}}]}),
            &json!({"properties": {"y": {"$ref": "#/properties/x/enum/0/properties"}}}),
        )];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[false, true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> =
            verdicts_on_drafts_04_to_07(&standalones, &[json!({"y": 1}), json!({"y": "a"})]);
        assert_eq!(expected, actual);
    }

    /// The `enum` value moves into `definitions` as a schema, where the value of `dependencies` is none.
    #[test]
    fn a_ref_to_a_keyword_map_in_an_enum_another_ref_names_is_an_error_on_drafts_04_to_07() {
        let standalone: Value = json!({"properties": {
            "x": {"$ref": "#/properties/x/enum/0", "enum": [{"dependencies": {"a": ["b"]}}]},
            "y": {"$ref": "#/properties/x/enum/0/dependencies"},
        }});
        let expected: Vec<Vec<String>> =
            vec![vec!["$ref at /properties/y".to_string()]; DRAFTS_04_TO_07.len()];
        let actual: Vec<Vec<String>> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| unrepresentable(*target, &standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    /// `y` names an entry called like a keyword, which is a schema.
    #[test]
    fn a_ref_to_an_entry_named_like_a_keyword_beside_a_ref_keeps_its_schema() {
        let standalones: [Value; 1] = [x_beside(
            &json!({"properties": {"properties": {"type": "string"}}}),
            &json!({"properties": {"y": {"$ref": "#/properties/x/properties/properties"}}}),
        )];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[false, true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> =
            verdicts_on_drafts_04_to_07(&standalones, &[json!({"y": 1}), json!({"y": "a"})]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_beside_a_ref_without_schema_asserts_on_2019_09() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![false, true])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft201909],
            &x_beside(&json!({"type": "string"}), &json!({})),
            &[json!({"x": 1}), json!({"x": "a"})],
        );
        assert_eq!(expected, actual);
    }

    /// As above, in the draft the standalone names itself.
    #[test]
    fn a_ref_by_anchor_or_uri_into_a_keyword_beside_a_draft_07_ref_keeps_its_schema() {
        let standalones: [Value; 2] = [
            x_beside(
                &json!({"allOf": [{"$id": "#s", "type": "string"}]}),
                &json!({"$schema": DRAFT_07, "properties": {"y": {"$ref": "#s"}}}),
            ),
            x_beside(
                &json!({"properties": {"p": {"$id": "http://example.com/s", "type": "string"}}}),
                &json!({
                    "$schema": DRAFT_07,
                    "properties": {"y": {"$ref": "http://example.com/s"}}
                }),
            ),
        ];
        let expected: Vec<Vec<[Vec<bool>; 3]>> =
            vec![vec![[(); 3].map(|()| vec![true, false, true]); TARGETS.len()]; 2];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = standalones
            .iter()
            .map(|standalone: &Value| {
                verdicts_beside_original(
                    standalone,
                    &[json!({"x": 1}), json!({"y": 1}), json!({"y": "a"})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- where the model reads less, or more, than the standalone does ---

    /// A map of schemas is no schema, so the ref to it resolves to nothing in all three.
    #[test]
    fn a_ref_to_a_keyword_map_in_a_const_accepts_nothing_on_drafts_04_to_07() {
        let standalones: [Value; 1] = [x_naming(
            "#/const/dependencies",
            &json!({"const": {"dependencies": {}}, "enum": [{"x": 1}, {}]}),
        )];
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[false, false]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> =
            verdicts_on_drafts_04_to_07(&standalones, &[json!({"x": 1}), json!({})]);
        assert_eq!(expected, actual);
    }

    /// The same value is data and a schema, so it stays as written and only the model, which is
    /// 2020-12, reads its keywords differently.
    #[test]
    fn a_data_value_a_ref_names_is_read_in_2020_12_by_the_model_alone() {
        let required: Value = json!({"dependentRequired": {"a": ["b"]}});
        let standalones: [Value; 4] = [
            x_naming("#/enum/0", &json!({"enum": [required, {"x": {"a": 1}}]})),
            // An entry named like a data keyword is one to the walks.
            x_naming(
                "#/dependentSchemas/default",
                &json!({"dependentSchemas": {"default": required}}),
            ),
            x_naming("#/foo/default", &json!({"foo": {"default": required}})),
            x_beside(
                &json!({}),
                &json!({
                    "properties": {"y": {"$ref": "#/default"}},
                    "default": {"$ref": "#/definitions/t", "type": "string"}
                }),
            ),
        ];
        let expected: Vec<Vec<[Vec<bool>; 3]>> =
            vec![vec![[vec![true], vec![false], vec![true]]; 3]; 4];
        let actual: Vec<Vec<[Vec<bool>; 3]>> = standalones
            .iter()
            .map(|standalone: &Value| {
                let instance: Value = if standalone["properties"].get("y").is_some() {
                    json!({"y": 1})
                } else {
                    json!({"x": {"a": 1}})
                };
                verdicts_beside_target_reading_on(&DRAFTS_04_TO_07, standalone, &[instance])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The model keeps the anchor-only id of an entered keyword an `$id`, so its ref to the
    /// anchor resolves to nothing there.
    #[test]
    fn an_anchor_only_id_in_a_schema_a_ref_enters_is_an_anchor_in_the_document_alone() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[vec![true], vec![false], vec![true]]; 3];
        let actual: Vec<[Vec<bool>; 3]> = [
            (TargetDialect::Draft04, "id"),
            (TargetDialect::Draft06, "$id"),
            (TargetDialect::Draft07, "$id"),
        ]
        .into_iter()
        .flat_map(|(target, id): (TargetDialect, &str)| {
            let standalone: Value = json!({
                "properties": {"x": {"$ref": "#/dependentSchemas/a"}, "y": {"$ref": "#s"}},
                "dependentSchemas": {"a": {id: "#s", "type": "string"}}
            });
            verdicts_beside_target_reading_on(&[target], &standalone, &[json!({"y": "a"})])
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_defs_beside_definitions_in_an_inert_keyword_a_ref_enters_is_an_error() {
        let standalone: Value = x_naming(
            "#/const/definitions",
            &json!({
                "const": {"definitions": {"x": {"$ref": "#/prefixItems/0/$defs/x"}}},
                "prefixItems": [{"$defs": {"x": {}}, "definitions": {"x": {}}}]
            }),
        );
        let expected: Vec<Vec<String>> =
            vec![vec!["$defs at /definitions/Inlined/prefixItems/0".to_string()]; 3];
        let actual: Vec<Vec<String>> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| unrepresentable(*target, &standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Schemas hidden beside a `$ref`, each naming the next, by pointer, anchor and URI. The last
    /// names `last`.
    fn hidden_chain(last: &Value) -> Value {
        json!({
            "definitions": {"t": {}},
            "properties": {
                "x": {"$ref": "#/properties/a/not"},
                "a": {"$ref": "#/definitions/t", "not": {"$ref": "#b"}},
                "b": {"$ref": "#/definitions/t", "not": {"$id": "#b", "allOf": [{"$ref": "http://e.x/c"}]}},
                "c": {"$ref": "#/definitions/t", "not": {
                    "$id": "http://e.x/c",
                    "allOf": [{"$ref": "http://e.x/d#/allOf/0/not"}]
                }},
                "d": {"$ref": "#/definitions/t", "not": {
                    "$id": "http://e.x/d",
                    "allOf": [{"$ref": "#", "not": last}]
                }}
            }
        })
    }

    #[test]
    fn one_conversion_finds_every_hidden_schema_a_chain_of_refs_names() {
        let expected: Vec<Vec<&str>> = vec![
            vec![
                "/properties/a/not",
                "/properties/b/not",
                "/properties/c/not",
                "/properties/d/not",
                "/properties/d/not/allOf/0/not",
            ];
            2
        ];
        let standalone: Value = hidden_chain(&json!({"type": "string"}));
        let found: Vec<BTreeSet<String>> = [Rewrite::OwnDraft, Rewrite::Inert]
            .into_iter()
            .map(|rewrite: Rewrite| {
                let pass: Pass = Pass {
                    dialect: Dialect::for_spec_version(SpecVersion::Draft07),
                    rewrite,
                    target: TargetDialect::Draft07,
                };
                let mut lifted: BTreeSet<String> = BTreeSet::new();
                convert(&mut standalone.clone(), &standalone, pass, &mut lifted);
                lifted
            })
            .collect();
        let actual: Vec<Vec<&str>> = found
            .iter()
            .map(|lifted: &BTreeSet<String>| lifted.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_chain_of_refs_through_hidden_schemas_keeps_its_last_schema() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[vec![true, false], vec![true, false], vec![true, false]]; 2];
        let standalone: Value = hidden_chain(&json!({"type": "string"}));
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft06, TargetDialect::Draft07],
            &standalone,
            &[json!({"x": "a"}), json!({"x": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_loop_of_refs_through_hidden_schemas_moves_each_into_the_definitions() {
        let standalone: Value = json!({
            "definitions": {"t": {}},
            "properties": {
                "x": {"$ref": "#/properties/a/items"},
                "a": {"$ref": "#/definitions/t", "items": {"items": {"$ref": "#/properties/b/items"}}},
                "b": {"$ref": "#/definitions/t", "items": {"items": {"$ref": "#/properties/a/items"}}}
            }
        });
        let expected: Value = json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {"s": {"properties": {
                "x": {"$ref": "#/definitions/properties-a-items"},
                "a": {"$ref": "#/definitions/t"},
                "b": {"$ref": "#/definitions/t"}
            }}},
            "definitions": {
                "t": {},
                "properties-a-items": {"items": {"$ref": "#/definitions/properties-b-items"}},
                "properties-b-items": {"items": {"$ref": "#/definitions/properties-a-items"}}
            }
        });
        let actual: Value = document(TargetDialect::Draft07, &standalone).expect("generated");
        assert_eq!(expected, actual);
    }

    /// The names of the definitions of the draft 7 document with `standalone` inlined.
    fn definition_names(standalone: &Value) -> Vec<String> {
        document(TargetDialect::Draft07, standalone).expect("generated")["definitions"]
            .as_object()
            .expect("definitions")
            .keys()
            .cloned()
            .collect()
    }

    /// `x` is moved before `not`, which holds it and in which it is data, so its ref names nothing.
    #[test]
    fn a_ref_in_a_part_moved_before_the_whole_moves_nothing_when_the_whole_makes_it_data() {
        let expected: Value = json!({
            "Inlined": {"$ref": "#/$defs/Inlined/else"},
            "a": {"$ref": "#/$defs/not/default/x"},
            "allOf-0": {"$ref": "#/$defs/not/default/x/enum/0"},
            "b": {"$ref": "#/$defs/allOf-0"},
            "not": {"default": {"x": {
                "$ref": "#/$defs/Inlined/not",
                "enum": [{"$ref": "#/$defs/Inlined/if"}]
            }}}
        });
        let standalone: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "#/else",
            "definitions": {
                "a": {"$ref": "#/not/default/x"},
                "b": {"$ref": "#/allOf/0"}
            },
            "allOf": [{"$ref": "#/not/default/x/enum/0"}],
            "not": {"default": {"x": {
                "$ref": "#/not",
                "enum": [{"$ref": "#/if"}]
            }}},
            "if": {}
        });
        let mut document: Value =
            document(TargetDialect::Draft201909, &standalone).expect("generated");
        let actual: Value = document["$defs"].take();
        assert_eq!(expected, actual);
    }

    /// `items` is moved before the value of `a`, which holds it and is no schema, and names a schema
    /// in a resource that has to move first.
    #[test]
    fn a_ref_in_a_part_moved_before_the_whole_is_not_followed_once_the_whole_is_no_schema() {
        let expected: Vec<&str> = vec![
            "Inlined",
            "allOf-0-definitions-c-unevaluatedItems",
            "not-definitions-b-if-default",
            "not-not-dependentSchemas",
        ];
        let standalone: Value = json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "allOf": [{"definitions": {"c": {"unevaluatedItems": {
                "$id": "http://e.x/a",
                "$ref": "#/not/not/dependentSchemas",
                "allOf": [true]
            }}}}],
            "not": {
                "$ref": "#/not/definitions/b/if/default",
                "definitions": {"b": {
                    "$ref": "#/not/not/dependentSchemas/a/items",
                    "if": {"default": {"$ref": "#/not/not/dependentSchemas"}}
                }},
                "not": {"dependentSchemas": {"a": {"items": {
                    "$ref": "#/allOf/0/definitions/c/unevaluatedItems/allOf/0"
                }}}}
            }
        });
        let document: Value = document(TargetDialect::Draft07, &standalone).expect("generated");
        let actual: Vec<&String> = document["definitions"]
            .as_object()
            .expect("definitions")
            .keys()
            .collect();
        assert_eq!(expected, actual);
    }

    /// The anchor stands below an `$id` that names nothing once `contains` is moved, so its ref
    /// names nothing in the first round, and moves `b` with the part of it another ref names.
    #[test]
    fn a_ref_to_an_anchor_found_only_in_a_moved_value_is_followed_with_the_other_refs() {
        let expected: Value = json!({
            "Inlined": {},
            "a": {"$ref": "#anc"},
            "b": {"$ref": "#/$defs/contains-dependencies-b/x-foo"},
            "contains": {"$ref": "#/definitions/missing"},
            "contains-dependencies-b": {
                "$anchor": "anc",
                "x-foo": {"$ref": "#/$defs/Inlined/contains/dependencies/c/not"}
            }
        });
        let standalone: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "a": {"$ref": "#anc"},
                "b": {"$ref": "#/contains/dependencies/b/x-foo"}
            },
            "contains": {
                "id": "http://e.x/c",
                "$ref": "#/definitions/missing",
                "dependencies": {
                    "b": {"id": "#anc", "x-foo": {"$ref": "#/contains/dependencies/c/not"}},
                    "c": {"not": {}}
                }
            }
        });
        let mut document: Value =
            document(TargetDialect::Draft202012, &standalone).expect("generated");
        let actual: Value = document["$defs"].take();
        assert_eq!(expected, actual);
    }

    /// The `$id` stands beside a `$ref`, so it names nothing once its schema is moved, and the ref
    /// to it enters no `x`.
    #[test]
    fn a_ref_to_an_ignored_id_in_a_hidden_schema_enters_nothing_once_that_schema_is_moved() {
        let expected: Vec<&str> = vec!["properties-a-not", "t"];
        let actual: Vec<String> = definition_names(&json!({
            "definitions": {"t": {}},
            "properties": {
                "a": {"$ref": "#/definitions/t", "not": {
                    "$id": "http://e.x/b",
                    "$ref": "#/definitions/t",
                    "x": {"$ref": "#/properties/c/not"}
                }},
                "c": {"$ref": "#/definitions/t", "not": {}},
                "d": {"$ref": "#/properties/a/not"},
                "e": {"$ref": "http://e.x/b#/x/y"}
            }
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_an_id_two_hidden_schemas_share_moves_the_one_entered_first() {
        let expected: Vec<&str> = vec!["Inlined", "prefixItems-0-not"];
        let actual: Vec<String> = definition_names(&json!({
            "$ref": "#/prefixItems/0/x",
            "dependentSchemas": {"a": {
                "$ref": "#/x",
                "allOf": [{"items": [{"$id": "http://e.x/b"}]}],
                "dependentSchemas": {"b": {"x": {"y": {"$ref": "http://e.x/b"}}}}
            }},
            "prefixItems": [
                {"$ref": "#/x", "not": {"$id": "http://e.x/b"}},
                {"items": {"$ref": "#/dependentSchemas/a/dependentSchemas/b/x/y"}}
            ]
        }));
        assert_eq!(expected, actual);
    }

    /// Moving `contains` finds the second resource before `allOf` is moved, whose resource is the
    /// first even so: the second stays hidden, and no two schemas share the `$id`.
    #[test]
    fn a_ref_to_an_id_two_hidden_schemas_share_moves_only_the_one_that_comes_first() {
        let expected: Vec<&str> = vec!["not-allOf-0", "not-contains"];
        let standalone: Value = json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "not": {
                "$ref": "#/not/contains",
                "allOf": [{"$id": "http://e.x/a#"}],
                "contains": {
                    "$ref": "http://e.x/a",
                    "if": {"$id": "http://e.x/a#", "type": "array"}
                }
            }
        });
        let actual: Vec<String> = definition_names(&standalone);
        assert_eq!(expected, actual);
    }

    // --- anchors draft 4 to 7 ignore, in an unknown keyword a ref enters ---

    /// 2020-12 allows one `$anchor` of each name in a resource.
    #[test]
    fn a_duplicate_anchor_in_a_schema_beside_the_one_a_ref_names_is_ignored_on_drafts_04_to_07() {
        let standalone: Value = json!({
            "properties": {"p": {"$ref": "#/x-defs/A"}},
            "x-defs": {
                "A": {"type": "string"},
                "B": {"$anchor": "b", "items": {"$anchor": "b"}}
            }
        });
        let instances: [Value; 2] = [json!({"p": "a"}), json!({"p": 1})];
        let [expected, actual]: [Vec<Reading>; 2] =
            agreeing_and_actual(&DRAFTS_04_TO_07, &standalone, &instances, &[true, false]);
        assert_eq!(expected, actual);
    }

    /// Guards the lookup of anchors: this one is held inert, and must still be found and named as
    /// written.
    #[test]
    fn a_ref_to_an_anchor_in_an_entered_keyword_is_an_error_on_drafts_04_to_07() {
        let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| {
                Err(vec![ReverseCodeGenError::RefToInertAnchor {
                    dialect: *target,
                    keyword: "$anchor".to_string(),
                    anchor: "b".to_string(),
                    reference: "#b".to_string(),
                }])
            })
            .collect();
        let standalone: Value = json!({
            "properties": {"p": {"$ref": "#/x-defs/B"}, "q": {"$ref": "#b"}},
            "x-defs": {"B": {"$anchor": "b", "type": "string"}}
        });
        let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| document(*target, &standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    /// The document holds the data as written, where draft 4 reads no `$id`. Guards against a ref
    /// read under that `$id`, which would leave the `$anchor` under its inert key.
    #[test]
    fn a_ref_in_data_beside_a_draft_04_ignored_id_enters_what_the_target_resolves_it_to() {
        let expected: bool = false;
        let actual: bool = document(
            TargetDialect::Draft04,
            &json!({
                "allOf": [{"id": "s/", "foo": {"not": {"$anchor": "b"}}}],
                "default": [{"$id": "http://e.x/b#", "$ref": "s/#/foo/not"}],
                "properties": {"B": {"$ref": "#/default/0"}}
            }),
        )
        .map_or_else(
            |errors| format!("{errors:?}"),
            |document: Value| document.to_string(),
        )
        .contains("json-schema-rs:inert:");
        assert_eq!(expected, actual);
    }

    /// Drafts 4 to 7 ignore an identifier beside a `$ref`, and draft 4 every `$id`, so the ref names
    /// a keyword of the standalone. The model reads the identifier, which the data keeps.
    #[test]
    fn a_ref_in_data_beside_an_ignored_id_names_the_same_schema_in_the_document_on_drafts_04_to_07()
    {
        let expected: Vec<Value> = vec![json!("#/definitions/Inlined/foo"); 3];
        let actual: Vec<Value> = DRAFTS_04_TO_07
            .iter()
            .map(|target: &TargetDialect| {
                let document: Value = document(
                    *target,
                    &json!({
                        "allOf": [{"$ref": "#/default"}],
                        "default": {"$id": "r.json", "$ref": "#/foo"},
                        "foo": {"prefixItems": [], "type": "string"}
                    }),
                )
                .expect("generated");
                document["definitions"]["Inlined"]["default"]["$ref"].clone()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A `$schema` beside the `$id` opens no resource either: the `$ref` hides both, and draft 4
    /// knows no `$id`.
    #[test]
    fn a_ref_in_data_beside_an_ignored_id_and_a_schema_names_the_same_schema_in_the_document() {
        let expected: Vec<[Value; 2]> = [
            ("#/definitions/B", json!(null)),
            (
                "#/definitions/Inlined/x-defs/B",
                json!({"prefixItems": [], "type": "string"}),
            ),
            (
                "#/definitions/Inlined/x-defs/B",
                json!({"$anchor": "b", "type": "string"}),
            ),
        ]
        .into_iter()
        .flat_map(|(reference, named): (&str, Value)| vec![[json!(reference), named]; 3])
        .collect();
        let actual: Vec<[Value; 2]> = [
            ("definitions", json!({"type": "string"})),
            ("x-defs", json!({"prefixItems": [], "type": "string"})),
            ("x-defs", json!({"$anchor": "b", "type": "string"})),
        ]
        .into_iter()
        .flat_map(|(container, named): (&str, Value)| {
            DRAFTS_04_TO_07.map(|target: TargetDialect| {
                let document: Value = document(
                    target,
                    &json!({
                        container: {"B": named},
                        "default": [{
                            "$id": "r.json",
                            "$ref": format!("#/{container}/B"),
                            "$schema": DRAFT_07
                        }],
                        "properties": {"p": {"$ref": "#/default/0"}}
                    }),
                )
                .expect("generated");
                let inlined: &Value = &document["definitions"]["Inlined"];
                [
                    inlined["default"][0]["$ref"].clone(),
                    inlined["x-defs"]["B"].clone(),
                ]
            })
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// Draft 4 does not know `$defs`, which the document writes as `definitions`, where an `id`
    /// must be a string.
    #[test]
    fn a_draft_04_id_that_is_no_string_in_defs_is_dropped() {
        let expected: Value = json!({
            "$schema": DRAFT_04,
            "type": "object",
            "definitions": {"A": {"type": "string"}},
            "properties": {"s": {"properties": {"p": {"type": "boolean"}}}}
        });
        let actual: Value = document(
            TargetDialect::Draft04,
            &json!({
                "$defs": {"A": {"id": true, "type": "string"}},
                "properties": {"p": {"type": "boolean"}}
            }),
        )
        .expect("generated");
        assert_eq!(expected, actual);
    }

    /// The draft reads the `id` there, so neither the standalone nor the document is a schema.
    #[test]
    fn a_draft_04_id_that_is_no_string_outside_defs_stays_and_the_document_is_no_schema_either() {
        let expected: Vec<[bool; 2]> = vec![[false; 2]; 4];
        let actual: Vec<[bool; 2]> = [
            json!({"properties": {"x": {"id": 5}}}),
            json!({"id": true, "type": "string"}),
            json!({"definitions": {"A": {"id": true}}}),
            json!({"$defs": {"A": {}}, "definitions": {"A": {"not": {"id": true}}}}),
        ]
        .into_iter()
        .map(|mut standalone: Value| {
            let document: Value = document(TargetDialect::Draft04, &standalone).expect("generated");
            standalone["$schema"] = json!(DRAFT_04);
            [standalone, document]
                .map(|schema: Value| Schema::try_from(schema.to_string().as_str()).is_ok())
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// Nothing evaluates `definitions`, `additionalItems` beside no array `items`, or a schema in
    /// `$defs` that no ref from outside names.
    #[test]
    fn a_draft_04_id_that_is_no_string_where_nothing_is_checked_keeps_the_verdicts() {
        let standalones: [Value; 3] = [
            json!({
                "$defs": {"A": {"type": "string", "definitions": {"B": {"id": true}}}},
                "properties": {"p": {"$ref": "#/$defs/A"}}
            }),
            json!({
                "$defs": {"A": {"type": "string", "additionalItems": {"id": true}}},
                "properties": {"p": {"$ref": "#/$defs/A"}}
            }),
            json!({
                "$defs": {"A": {"$ref": "#/$defs/A", "id": true}},
                "properties": {"p": {"type": "string"}}
            }),
        ];
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false]); 3];
        let actual: Vec<[Vec<bool>; 3]> = standalones
            .iter()
            .flat_map(|standalone: &Value| {
                verdicts_beside_target_reading_on(
                    &[TargetDialect::Draft04],
                    standalone,
                    &[json!({"p": "a"}), json!({"p": 1})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The ref outside `$defs` names `A`, by its location or its plain name, and `A` names `B`.
    #[test]
    fn a_ref_in_defs_to_an_id_that_is_no_string_is_an_error_once_a_ref_outside_reaches_it() {
        let expected: Vec<Vec<String>> = vec![vec!["$ref at /$defs/A/items".to_string()]; 2];
        let actual: Vec<Vec<String>> = ["#/$defs/A", "#a"]
            .into_iter()
            .map(|reference: &str| {
                unrepresentable(
                    TargetDialect::Draft04,
                    &json!({
                        "$defs": {
                            "A": {"id": "#a", "items": {"$ref": "#/$defs/B"}},
                            "B": {"id": true}
                        },
                        "properties": {"p": {"$ref": reference}}
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The validator rejects every instance of such a standalone, since it checks what a `$ref`
    /// names.
    #[test]
    fn a_ref_to_a_draft_04_schema_with_an_id_that_is_no_string_is_an_error() {
        let expected: Vec<Option<Vec<ReverseCodeGenError>>> = vec![
            Some(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft04,
                keyword: "$ref".to_string(),
                pointer: "/properties/p".to_string(),
            }]),
            Some(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft04,
                keyword: "$ref".to_string(),
                pointer: "/properties/p".to_string(),
            }]),
            None,
            None,
        ];
        let actual: Vec<Option<Vec<ReverseCodeGenError>>> = [
            json!({"id": true}),
            json!({"properties": {"q": {"id": true}}}),
            json!({"$defs": {"B": {"id": true}}}),
            json!({"properties": {"q": {}}, "default": {"id": true}}),
        ]
        .into_iter()
        .map(|definition: Value| {
            document(
                TargetDialect::Draft04,
                &json!({"$defs": {"A": definition}, "properties": {"p": {"$ref": "#/$defs/A"}}}),
            )
            .err()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_draft_04_id_that_is_a_schema_keeps_the_verdicts() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft04],
            &json!({
                "$defs": {"A": {"id": {"type": "string"}}},
                "properties": {"p": {"$ref": "#/$defs/A/id"}}
            }),
            &[json!({"p": "a"}), json!({"p": 1})],
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4 hides the outer `id`, so the ref in `r.json` names a location in `r.json`.
    #[test]
    fn a_ref_in_a_resource_below_an_id_beside_a_ref_stays_in_that_resource_on_draft_04() {
        let resource: Value = json!({
            "id": "r.json",
            "properties": {"q": {"$ref": "#/x-defs/B"}},
            "x-defs": {"B": {"prefixItems": []}}
        });
        let expected: Value = resource.clone();
        let actual: Value = document(
            TargetDialect::Draft04,
            &json!({
                "not": {
                    "$ref": "#/definitions/A",
                    "$schema": DRAFT_04,
                    "definitions": {"A": resource},
                    "id": "r.json"
                }
            }),
        )
        .expect("generated")["definitions"]["Inlined"]["not"]["definitions"]["A"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_a_resource_below_an_id_beside_a_ref_keeps_the_verdicts() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft04],
            &json!({
                "definitions": {"A": {"$ref": "#/properties/p/definitions/A"}},
                "properties": {"p": {
                    "$ref": "#/definitions/A",
                    "$schema": DRAFT_04,
                    "definitions": {"A": {
                        "id": "s.json",
                        "properties": {"q": {"$ref": "#/x-defs/B"}},
                        "x-defs": {"B": {"type": "string"}}
                    }},
                    "id": "r.json"
                }}
            }),
            &[json!({"p": {"q": "a"}}), json!({"p": {"q": 1}})],
        );
        assert_eq!(expected, actual);
    }

    /// For each of drafts 4 to 7, whether `standalone`, the model and the document are schemas.
    /// `standalone` is given the draft's identifier keyword.
    fn are_schemas_on_drafts_04_to_07(standalone: fn(&str) -> Value) -> Vec<[bool; 3]> {
        [
            (TargetDialect::Draft04, "id"),
            (TargetDialect::Draft06, "$id"),
            (TargetDialect::Draft07, "$id"),
        ]
        .into_iter()
        .map(|(target, naming): (TargetDialect, &str)| {
            let mut standalone: Value = standalone(naming);
            let model: Value = model(target, &standalone);
            let document: Value = document(target, &standalone).expect("generated");
            standalone["$schema"] = json!(target.schema_uri());
            [standalone, model, document]
                .map(|schema: Value| Schema::try_from(schema.to_string().as_str()).is_ok())
        })
        .collect()
    }

    /// The validator checks the siblings of a `$ref`, which it does not evaluate.
    #[test]
    fn an_identifier_that_is_no_string_beside_a_ref_makes_no_schema() {
        let expected: Vec<[bool; 3]> = vec![[false; 3]; 3];
        let actual: Vec<[bool; 3]> = are_schemas_on_drafts_04_to_07(
            |naming: &str| json!({"definitions": {"A": {"$ref": "#", naming: 5}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_identifier_that_is_no_string_makes_no_schema() {
        let expected: Vec<[bool; 3]> = vec![[false; 3]; 3];
        let actual: Vec<[bool; 3]> = are_schemas_on_drafts_04_to_07(
            |naming: &str| json!({"properties": {"x": {naming: 5}}}),
        );
        assert_eq!(expected, actual);
    }

    /// Alone and beside a `$ref`.
    #[test]
    fn an_identifier_that_is_no_string_in_defs_keeps_the_verdicts_on_drafts_06_and_07() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, false]); 4];
        let actual: Vec<[Vec<bool>; 3]> = [json!({"$id": 5}), json!({"$id": 5, "$ref": "#"})]
            .into_iter()
            .flat_map(|definition: Value| {
                verdicts_beside_target_reading_on(
                    &[TargetDialect::Draft06, TargetDialect::Draft07],
                    &json!({
                        "$defs": {"A": definition},
                        "properties": {"p": {"type": "string"}}
                    }),
                    &[json!({"p": "a"}), json!({"p": 1})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Drafts 4 to 7 do not know the `dependentSchemas` that holds the ref to `B`, so nothing reads `B`.
    #[test]
    fn an_identifier_that_is_no_string_in_defs_keeps_the_verdicts_under_a_schema_keyword() {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[(); 3].map(|()| vec![true, false]); 3 * TARGETS.len()];
        let actual: Vec<[Vec<bool>; 3]> = [(DRAFT_04, "id"), (DRAFT_06, "$id"), (DRAFT_07, "$id")]
            .into_iter()
            .flat_map(|(draft, naming): (&str, &str)| {
                verdicts_beside_original(
                    &json!({
                        "$schema": draft,
                        "$defs": {
                            "A": {"dependentSchemas": {"x": {"$ref": "#/$defs/B"}}, "type": "string"},
                            "B": {naming: 5}
                        },
                        "properties": {"p": {"$ref": "#/$defs/A"}}
                    }),
                    &[json!({"p": "a"}), json!({"p": 1})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// `A` in `$defs`, then in a keyword the draft does not know.
    #[test]
    fn a_ref_to_an_identifier_that_is_no_string_is_an_error_under_a_schema_keyword() {
        let expected: Vec<Vec<String>> = vec![vec!["$ref at /properties/p".to_string()]; 6];
        let actual: Vec<Vec<String>> = [(DRAFT_04, "id"), (DRAFT_06, "$id"), (DRAFT_07, "$id")]
            .into_iter()
            .flat_map(|(draft, naming): (&str, &str)| {
                ["$defs", "dependentSchemas"].map(|container: &str| {
                    unrepresentable(
                        TargetDialect::Draft07,
                        &json!({
                            "$schema": draft,
                            container: {"A": {naming: 5}},
                            "properties": {"p": {"$ref": format!("#/{container}/A")}}
                        }),
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The validator rejects every instance of such a standalone.
    #[test]
    fn a_ref_to_a_schema_in_defs_with_an_identifier_that_is_no_string_is_an_error_on_drafts_06_and_07()
     {
        let expected: Vec<Vec<String>> = vec![vec!["$ref at /properties/p".to_string()]; 2];
        let actual: Vec<Vec<String>> = [TargetDialect::Draft06, TargetDialect::Draft07]
            .into_iter()
            .map(|target: TargetDialect| {
                unrepresentable(
                    target,
                    &json!({
                        "$defs": {"A": {"items": {"$id": 5}}},
                        "properties": {"p": {"$ref": "#/$defs/A"}}
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// `A` names itself beside its own identifier.
    #[test]
    fn an_unreached_ref_beside_an_identifier_that_is_no_string_keeps_the_verdicts_under_a_schema_keyword()
     {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[(); 3].map(|()| vec![true, false]); 3 * TARGETS.len()];
        let actual: Vec<[Vec<bool>; 3]> = [(DRAFT_04, "id"), (DRAFT_06, "$id"), (DRAFT_07, "$id")]
            .into_iter()
            .flat_map(|(draft, naming): (&str, &str)| {
                verdicts_beside_original(
                    &json!({
                        "$schema": draft,
                        "$defs": {"A": {"$ref": "#/$defs/A", naming: 5}},
                        "properties": {"p": {"type": "string"}}
                    }),
                    &[json!({"p": "a"}), json!({"p": 1})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unreached_ref_to_an_identifier_that_is_no_string_keeps_the_verdicts_under_a_schema_keyword()
     {
        let expected: Vec<[Vec<bool>; 3]> =
            vec![[(); 3].map(|()| vec![true, false]); 3 * TARGETS.len()];
        let actual: Vec<[Vec<bool>; 3]> = [(DRAFT_04, "id"), (DRAFT_06, "$id"), (DRAFT_07, "$id")]
            .into_iter()
            .flat_map(|(draft, naming): (&str, &str)| {
                verdicts_beside_original(
                    &json!({
                        "$schema": draft,
                        "$defs": {"A": {"$ref": "#/$defs/B"}, "B": {naming: 5}},
                        "properties": {"p": {"type": "string"}}
                    }),
                    &[json!({"p": "a"}), json!({"p": 1})],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The validator rejects every instance of such a standalone.
    #[test]
    fn a_reached_ref_to_an_identifier_that_is_no_string_is_an_error_under_a_schema_keyword() {
        let expected: Vec<Vec<String>> = vec![vec!["$ref at /$defs/A".to_string()]; 3];
        let actual: Vec<Vec<String>> = [(DRAFT_04, "id"), (DRAFT_06, "$id"), (DRAFT_07, "$id")]
            .into_iter()
            .map(|(draft, naming): (&str, &str)| {
                unrepresentable(
                    TargetDialect::Draft07,
                    &json!({
                        "$schema": draft,
                        "$defs": {"A": {"$ref": "#/$defs/B"}, "B": {naming: 5}},
                        "properties": {"p": {"$ref": "#/$defs/A"}}
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The validator checks the `items` a `$ref` hides, unlike the `$defs`.
    #[test]
    fn an_identifier_that_is_no_string_in_a_keyword_beside_a_ref_makes_no_schema() {
        let expected: Vec<[bool; 3]> = vec![[false; 3]; 3];
        let actual: Vec<[bool; 3]> = are_schemas_on_drafts_04_to_07(|naming: &str| {
            json!({
                "$defs": {"A": {naming: 5}},
                "definitions": {"X": {}},
                "properties": {"p": {"$ref": "#/definitions/X", "items": {naming: 5}}}
            })
        });
        assert_eq!(expected, actual);
    }

    /// Beside a `$ref`, then in an `additionalItems` that no `items` array gives a meaning.
    #[test]
    fn an_identifier_that_is_no_string_in_a_dropped_keyword_makes_no_schema_under_a_schema_keyword()
    {
        let expected: Vec<[bool; 3]> = vec![[false; 3]; 6];
        let actual: Vec<[bool; 3]> = [
            |naming: &str| {
                json!({
                    "$schema": if naming == "id" { DRAFT_04 } else { DRAFT_07 },
                    "$defs": {"A": {naming: 5}},
                    "definitions": {"X": {}},
                    "properties": {"p": {"$ref": "#/definitions/X", "items": {naming: 5}}}
                })
            },
            |naming: &str| {
                json!({
                    "$schema": if naming == "id" { DRAFT_04 } else { DRAFT_07 },
                    "$defs": {"A": {naming: 5}},
                    "additionalItems": {naming: 5}
                })
            },
        ]
        .into_iter()
        .flat_map(|standalone: fn(&str) -> Value| are_schemas_on_drafts_04_to_07(standalone))
        .collect();
        assert_eq!(expected, actual);
    }

    /// Drafts 4 to 7 do not know `unevaluatedProperties`, so the validator checks nothing in it.
    #[test]
    fn an_identifier_that_is_no_string_beside_a_ref_in_an_unknown_keyword_keeps_the_verdicts() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, true]); 3];
        let actual: Vec<[Vec<bool>; 3]> = [
            (TargetDialect::Draft04, "id"),
            (TargetDialect::Draft06, "$id"),
            (TargetDialect::Draft07, "$id"),
        ]
        .into_iter()
        .flat_map(|(target, naming): (TargetDialect, &str)| {
            verdicts_beside_target_reading_on(
                &[target],
                &json!({"unevaluatedProperties": {"$ref": "#", naming: 5}}),
                &[json!({"p": "a"}), json!(1)],
            )
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_identifier_that_is_no_string_in_data_beside_a_ref_keeps_the_verdicts() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, true])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft07],
            &json!({
                "definitions": {"X": {}},
                "properties": {"p": {"$ref": "#/definitions/X", "const": {"$id": 5}}}
            }),
            &[json!({"p": 1}), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    /// Draft 7 does not know `$defs`, so the validator checks nothing in it.
    #[test]
    fn an_identifier_that_is_no_string_beside_a_ref_in_unknown_defs_keeps_the_verdicts() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, true])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft07],
            &json!({
                "definitions": {"X": {}},
                "$defs": {"A": {"$ref": "#/definitions/X", "items": {"$id": 5}}}
            }),
            &[json!({"p": "a"}), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    /// The `items` a `$ref` hides lies in a keyword draft 7 does not know.
    #[test]
    fn an_identifier_that_is_no_string_in_a_dropped_keyword_of_an_unknown_one_keeps_the_verdicts() {
        let expected: Vec<[Vec<bool>; 3]> = vec![[(); 3].map(|()| vec![true, true])];
        let actual: Vec<[Vec<bool>; 3]> = verdicts_beside_target_reading_on(
            &[TargetDialect::Draft07],
            &json!({"unevaluatedProperties": {"$ref": "#", "items": {"$id": 5}}}),
            &[json!({"p": "a"}), json!(1)],
        );
        assert_eq!(expected, actual);
    }

    /// The converter writes `unevaluatedProperties` in draft 7's form, so it needs a schema there.
    #[test]
    fn an_identifier_that_is_no_string_in_an_unknown_keyword_without_a_ref_is_an_error() {
        let expected: Vec<String> = vec!["unevaluatedProperties at /properties/s".to_string()];
        let actual: Vec<String> = unrepresentable(
            TargetDialect::Draft07,
            &json!({"unevaluatedProperties": {"$id": 5}}),
        );
        assert_eq!(expected, actual);
    }

    // --- refs that end like the location of an unknown keyword they do not name ---

    /// The keyword `foo` at the root holds what the draft cannot write; the one in the resource
    /// `urn:r` is what the ref names.
    #[test]
    fn a_ref_inside_a_resource_enters_no_keyword_of_that_name_outside_it() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[true, false]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> = verdicts_on_drafts_04_to_07(
            &[json!({
                "foo": {"unevaluatedItems": {}},
                "properties": {"y": {
                    "$id": "urn:r",
                    "id": "urn:r",
                    "foo": {"type": "string"},
                    "items": {"$ref": "#/foo"}
                }}
            })],
            &[json!({"y": ["a"]}), json!({"y": [1]})],
        );
        assert_eq!(expected, actual);
    }

    /// As anywhere, a ref to a document that is not there makes the whole schema reject everything.
    #[test]
    fn a_dangling_ref_enters_no_keyword_its_pointer_would_name_here() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[false, false]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> = verdicts_on_drafts_04_to_07(
            &[json!({"foo": {"unevaluatedItems": {}}, "items": {"$ref": "y/#/foo"}})],
            &[json!([]), json!([1])],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_in_two_resources_enter_only_their_own_keywords_of_one_name() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[true, true]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> = verdicts_on_drafts_04_to_07(
            &[json!({
                "definitions": {
                    "A": {"properties": {"p": {"$ref": "#/x-defs/A/properties/p"}}},
                    "B": {
                        "$id": "r.json",
                        "id": "r.json",
                        "x-defs": {"B": {}},
                        "properties": {"q": {"$ref": "#/x-defs/B"}}
                    }
                },
                "x-defs": {"A": {
                    "$ref": "#/definitions/A",
                    "if": {},
                    "properties": {"p": {}}
                }}
            })],
            &[json!({"p": 1}), json!({"q": 1})],
        );
        assert_eq!(expected, actual);
    }

    /// The resource is known only once the first ref enters the keyword that holds it. The `x-in`
    /// at the root holds what the draft cannot write, and no ref names it.
    #[test]
    fn a_ref_to_a_resource_inside_an_entered_keyword_enters_its_keywords() {
        let expected: Vec<Vec<[Vec<bool>; 3]>> = agreeing(1, &[true, false]);
        let actual: Vec<Vec<[Vec<bool>; 3]>> = verdicts_on_drafts_04_to_07(
            &[json!({
                "properties": {
                    "a": {"$ref": "r.json#/x-in/T"},
                    "b": {"$ref": "#/x-defs/B"}
                },
                "x-in": {"U": {"unevaluatedItems": {}}},
                "x-defs": {
                    "B": {},
                    "R": {
                        "$id": "r.json",
                        "id": "r.json",
                        "type": "object",
                        "x-in": {"T": {"items": {"$ref": "#/x-in/U"}, "contentEncoding": "x"},
                                 "U": {"type": "string"}}
                    }
                }
            })],
            &[json!({"a": ["x"]}), json!({"a": [1]})],
        );
        assert_eq!(expected, actual);
    }

    /// Parsing rejects this standalone; only a value built without it reaches the generator.
    #[test]
    fn an_unparsed_boolean_exclusive_minimum_without_schema_stays_boolean_in_the_model() {
        let standalone: Value = json!({"minimum": 1, "exclusiveMinimum": true});
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft04),
            ..ReverseCodeGenSettings::default()
        });
        let root: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        let generated: GeneratedSchema = generator.into_root_schema(root).expect("generated");
        let expected: Value =
            json!({"$schema": DRAFT_2020_12, "minimum": 1, "exclusiveMinimum": true});
        let actual: Value = serde_json::to_value(generated.schema()).expect("json");
        assert_eq!(expected, actual);
    }
}
