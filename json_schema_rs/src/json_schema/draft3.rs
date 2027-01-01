//! The keyword forms of drafts 0 to 3, rewritten once at parse time into the forms the model holds
//! (DESIGN.md, *Draft 3* and *Drafts 0 to 2*). A schema object read in draft 3 has:
//!
//! - `"required": true` on a property schema (draft-03 §5.7): the property's name joins the
//!   `required` list of the object that holds `properties`; `"required": false`, or a
//!   boolean anywhere else, is dropped;
//! - `"any"` in `type` (§5.1): `type` is dropped, since any value matches; a `type` array that
//!   holds schemas becomes an `anyOf` of one branch per entry (`{"type": name}` or the schema);
//! - a type name draft 3 does not define (§5.1 lets a validator allow any value for one): as
//!   `type`, any value matches; in `disallow`, no value does;
//! - a string `dependencies` value (§5.8): the one-name array it stands for;
//! - `extends` (§5.26): its schema, or each of its schemas, joins `allOf`;
//! - `disallow` (§5.25): `not` of what the same value would allow as `type`;
//! - `divisibleBy` (§5.24): `multipleOf`;
//! - a negative `maxLength` (§5.18, whose metaschema sets no minimum): no string is that short, so
//!   `maxLength: 0` with a `minLength` of at least 1.
//!
//! That is with [`JsonSchemaSettings::lenient_draft3_keywords`], where `allOf`, `anyOf`, `not` and
//! `multipleOf` are keywords of the document too: when the keyword a form becomes is already in the
//! object, the form joins `allOf` as a schema of its own instead, so both apply. Without it, the
//! default, those are unknown keywords a document may hold, so the four forms that become one keep
//! their names and take one shape each: `type`, `extends` and `disallow` an array of schemas.
//! [`adopt`] then moves the first two and `divisibleBy` into the model's fields, marked with
//! [`JsonSchema::forms_of`], and reads the booleans `required`, `exclusiveMinimum` and
//! `exclusiveMaximum` there. Schemas the model holds raw keep their booleans.
//!
//! Drafts 0 to 2 ([`Dialect::before_draft3`]) are read that second way, with the names they have
//! for draft 3's keywords: [`adopt`] reads `optional`, `minimumCanEqual`, `maximumCanEqual` and
//! `maxDecimal`. Their `disallow` holds only type names and stays as written, and so does
//! `requires`, which the validator reads in each property.
//!
//! The parser has checked the document as written by then. A value that does not have its keyword's
//! draft-3 shape is left as written: it is only there where nothing checks it, and the validator
//! refuses it if a `$ref` reaches it.

use super::dialect::{Dialect, ExclusiveBounds, SubschemaPosition};
use super::json_schema::{
    JsonSchema, Schema, embedded_dialect, normalize_raw_bounds, opens_embedded_resource,
};
use super::model_traits::{held_value, to_value_unchecked};
use super::settings::JsonSchemaSettings;
use super::spec_version::SpecVersion;
use super::type_set::JsonType;
use crate::json_pointer::{JsonPointer, decode_token, fragment_to_pointer};
use crate::number::{self, JsonEqKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

/// Where the subschemas in the value of `key` sit, for a walk that finds the draft 0 to 3 objects of a
/// document of `dialect`: as `dialect` says, and in `$defs` and `definitions` even where it does
/// not define them. The model reads the schemas in those two whatever the draft, and a `$ref`
/// may name one.
pub(crate) fn subschemas_under(key: &str, dialect: Dialect) -> Option<SubschemaPosition> {
    match dialect.keyword(key) {
        Some(keyword) => keyword.subschemas,
        None => matches!(key, "$defs" | "definitions").then_some(SubschemaPosition::Map),
    }
}

/// Whether some schema object of `root`, a document of `dialect`, is read in a draft from 0 to 3:
/// the root, or an embedded resource whose own `$schema` names one. Iterative; reads only.
pub(crate) fn has_draft3_object(
    root: &Value,
    dialect: Dialect,
    settings: &JsonSchemaSettings,
) -> bool {
    let mut stack: Vec<(&Value, Dialect, bool)> = vec![(root, dialect, true)];
    while let Some((node, parent, is_root)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let dialect: Dialect = if is_root {
            parent
        } else {
            embedded_dialect(map, parent, settings).unwrap_or(parent)
        };
        if dialect.draft3_forms() {
            return true;
        }
        for (key, child) in map {
            let Some(position) = subschemas_under(key, dialect) else {
                continue;
            };
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => stack.extend(items.iter().map(|item| (item, dialect, false))),
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    stack.extend(entries.values().map(|entry| (entry, dialect, false)));
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push((child, dialect, false));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
    false
}

/// Rewrites the forms of every schema object of `root` read in a draft from 0 to 3 (see the module
/// documentation). Each object is rewritten before its subschemas are visited, so a property
/// schema's boolean `required` is lifted into its parent before the property is reached, and
/// the schemas moved into `anyOf`, `allOf` or `not` are visited at their new place. Iterative.
pub(crate) fn normalize(root: &mut Value, dialect: Dialect, settings: &JsonSchemaSettings) {
    // The document's own repeats stay, for whatever reads the array to refuse.
    let wrong: HashSet<String> = type_lists(root, dialect, settings)
        .into_iter()
        .filter(|list| list.repeats)
        .map(|list| list.at.as_str().to_string())
        .collect();
    rewrite_objects(root, dialect, settings, |map, dialect| {
        rewrite(map, dialect, settings);
    });
    for list in type_lists(root, dialect, settings).iter().rev() {
        if !wrong.contains(list.at.as_str())
            && let Some(Value::Array(items)) = root.pointer_mut(list.at.as_str())
        {
            make_distinct(items);
        }
    }
}

/// Makes the schemas of each `type` and `disallow` array distinct again, in every schema object
/// of `root` read in draft 2 or strict draft 3, whose metaschemas refuse a repeated one: rewriting can give
/// two that were written differently the same text (`"string"` and `{"type": "string"}`). None is
/// removed, since a `$ref` may name it by its place: a repeated one gets a schema to extend that
/// asserts nothing. Iterative.
pub(crate) fn keep_distinct(root: &mut Value, dialect: Dialect, settings: &JsonSchemaSettings) {
    for list in type_lists(root, dialect, settings).iter().rev() {
        if let Some(Value::Array(items)) = root.pointer_mut(list.at.as_str()) {
            make_distinct(items);
        }
    }
}

/// A `type` or `disallow` array of two entries or more.
struct TypeList {
    /// Where it is once [`normalize`] has put the one schema of an `extends` in an array.
    at: JsonPointer,
    /// Whether it has two equal entries.
    repeats: bool,
}

/// The [`TypeList`]s of the schema objects of `root` read in draft 2 or strict draft 3, each after
/// the ones it is inside. Iterative.
fn type_lists(root: &Value, dialect: Dialect, settings: &JsonSchemaSettings) -> Vec<TypeList> {
    let mut lists: Vec<TypeList> = Vec::new();
    let mut stack: Vec<(&Value, Dialect, JsonPointer)> = vec![(root, dialect, JsonPointer::root())];
    while let Some((node, parent, at)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let dialect: Dialect = if at.is_empty() {
            parent
        } else {
            embedded_dialect(map, parent, settings).unwrap_or(parent)
        };
        for (key, child) in map {
            let Some(position) = subschemas_under(key, dialect) else {
                continue;
            };
            let below: JsonPointer = at.push(key);
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    if dialect.strict_draft3()
                        && !dialect.before_draft2()
                        && matches!(key.as_str(), "type" | "disallow")
                        && items.len() > 1
                    {
                        lists.push(TypeList {
                            at: below.clone(),
                            repeats: number::first_duplicate(items).is_some(),
                        });
                    }
                    let items = items.iter().enumerate();
                    stack.extend(
                        items.map(|(index, item)| (item, dialect, below.push(&index.to_string()))),
                    );
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    let entries = entries.iter();
                    stack.extend(entries.map(|(name, entry)| (entry, dialect, below.push(name))));
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    let below: JsonPointer = if dialect.strict_draft3() && key == "extends" {
                        below.push("0")
                    } else {
                        below
                    };
                    stack.push((child, dialect, below));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
    lists
}

/// [`keep_distinct`] for the entries of one array.
pub(crate) fn make_distinct(items: &mut [Value]) {
    // What a round adds may be what another entry has: the next round goes on with that one. No
    // round changes the first of equal entries, so there are at most as many as entries.
    while number::first_duplicate(items).is_some() {
        let mut seen: HashMap<JsonEqKey<'_, Value>, usize> = HashMap::with_capacity(items.len());
        let repeats: Vec<usize> = items
            .iter()
            .map(|item| {
                let count: &mut usize = seen.entry(JsonEqKey(item)).or_insert(0);
                *count += 1;
                *count - 1
            })
            .collect();
        let mut changed: bool = false;
        for (item, repeat) in items.iter_mut().zip(repeats) {
            if repeat > 0
                && let Value::Object(schema) = item
            {
                changed |= add_nothing(schema, repeat);
            }
        }
        if !changed {
            return;
        }
    }
}

/// Adds schemas that assert nothing to the `extends` of `schema`, others for each `number` (from
/// 1), and few for a large one: they are its digits in base 2 with the digits 1 (`{}`) and 2
/// (`{"extends": []}`). Returns whether it could: not when `extends` holds no schemas.
fn add_nothing(schema: &mut Map<String, Value>, mut number: usize) -> bool {
    let extends: &mut Value = schema
        .entry("extends")
        .or_insert_with(|| Value::Array(Vec::new()));
    if extends.is_object() {
        *extends = Value::Array(vec![extends.take()]);
    }
    let Value::Array(extends) = extends else {
        return false;
    };
    while number > 0 {
        let one: bool = number % 2 == 1;
        extends.push(if one {
            json!({})
        } else {
            json!({"extends": []})
        });
        number = if one { number / 2 } else { number / 2 - 1 };
    }
    true
}

/// Writes each name of a `type` list that also holds schemas as the schema it stands for
/// (`{"type": name}`), in every schema object of `root` read in drafts 0 to 3: [`normalize`] reads the
/// same from it, and each of its branches is then a schema the document holds.
#[cfg(feature = "codegen")]
pub(crate) fn write_type_branches(
    root: &mut Value,
    dialect: Dialect,
    settings: &JsonSchemaSettings,
) {
    rewrite_objects(root, dialect, settings, |map, dialect| {
        if let Some(types @ Value::Array(_)) = map.get_mut("type")
            && let Types::Union(branches) = classify(types, Unknown::MatchesAll, dialect)
        {
            *types = Value::Array(branches);
        }
    });
}

/// Applies `rewrite` to every schema object of `root` read in a draft from 0 to 3, given that object's
/// dialect, before its subschemas are visited. Iterative.
fn rewrite_objects(
    root: &mut Value,
    dialect: Dialect,
    settings: &JsonSchemaSettings,
    rewrite: impl Fn(&mut Map<String, Value>, Dialect),
) {
    let mut stack: Vec<(&mut Value, Dialect, bool)> = vec![(root, dialect, true)];
    while let Some((node, parent, is_root)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let dialect: Dialect = if is_root {
            parent
        } else {
            embedded_dialect(map, parent, settings).unwrap_or(parent)
        };
        if dialect.draft3_forms() {
            rewrite(map, dialect);
        }
        for (key, child) in map.iter_mut() {
            let Some(position) = subschemas_under(key, dialect) else {
                continue;
            };
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => stack.extend(items.iter_mut().map(|item| (item, dialect, false))),
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    stack.extend(entries.values_mut().map(|entry| (entry, dialect, false)));
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push((child, dialect, false));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
}

/// Whether [`normalize`] rewrites `value` under `key` in a schema object read in `dialect`, a
/// draft from 0 to 3: a form only those drafts have, with that form's shape, that is not written yet as
/// [`normalize`] writes it.
pub(crate) fn is_form(key: &str, value: &Value, dialect: Dialect) -> bool {
    if dialect.strict_draft3() {
        match (key, value) {
            ("type" | "extends" | "disallow", value) if are_schemas(value) => return false,
            ("divisibleBy", _) => return false,
            ("disallow" | "dependencies", _) if dialect.before_draft3() => return false,
            _ => {}
        }
    }
    match key {
        "type" => {
            repeats_names(value)
                || matches!(
                    classify(value, Unknown::MatchesAll, dialect),
                    Types::Any | Types::Union(_)
                )
        }
        "required" => value.is_boolean() && !dialect.strict_draft3(),
        "maxLength" => is_negative_count(value, dialect),
        "dependencies" => value
            .as_object()
            .is_some_and(|dependencies| dependencies.values().any(Value::is_string)),
        "extends" => match value {
            Value::Array(items) => items.iter().all(Value::is_object),
            value => value.is_object(),
        },
        "disallow" => !matches!(
            classify(value, Unknown::MatchesNothing, dialect),
            Types::Invalid
        ),
        "divisibleBy" => is_divisor(value),
        _ => false,
    }
}

/// Whether `value` is an array of type names, one of them twice.
fn repeats_names(value: &Value) -> bool {
    value.as_array().is_some_and(|items| {
        items.iter().all(Value::is_string) && number::first_duplicate(items).is_some()
    })
}

/// Whether `value` is a negative integer, which drafts 0 to 3 allow as `maxLength`.
fn is_negative_count(value: &Value, dialect: Dialect) -> bool {
    value
        .as_number()
        .is_some_and(|n| number::is_negative_integer(n, dialect.integer_semantics))
}

/// Rewrites the forms of one schema object read in a draft from 0 to 3.
fn rewrite(map: &mut Map<String, Value>, dialect: Dialect, settings: &JsonSchemaSettings) {
    if !dialect.strict_draft3() {
        lift_required(map, dialect, settings);
    }
    if map
        .get("maxLength")
        .is_some_and(|value| is_negative_count(value, dialect))
    {
        let least: Option<Value> = match map.get("minLength") {
            None => Some(json!(1)),
            Some(Value::Number(n)) if number::non_negative_integer(n) == Some(0) => Some(json!(1)),
            Some(_) => None,
        };
        map.insert("maxLength".to_string(), json!(0));
        if let Some(least) = least {
            map.insert("minLength".to_string(), least);
        }
    }
    if let Some(Value::Array(names)) = map.get_mut("type").filter(|types| repeats_names(types)) {
        if dialect.before_draft2() {
            let mut seen: HashSet<String> = HashSet::new();
            names.retain(|name| {
                name.as_str()
                    .is_some_and(|name| seen.insert(name.to_string()))
            });
        } else {
            // The model's set of type names would hold a repeated one once, and so hide it.
            for name in names {
                *name = json!({ "type": name.take() });
            }
        }
    }
    if !dialect.before_draft3()
        && let Some(Value::Object(dependencies)) = map.get_mut("dependencies")
    {
        for value in dependencies.values_mut() {
            if let Value::String(name) = value {
                *value = Value::Array(vec![Value::String(std::mem::take(name))]);
            }
        }
    }
    if dialect.strict_draft3() {
        rewrite_in_place(map, dialect);
    } else {
        rewrite_to_draft4(map, dialect);
    }
}

/// Where the rewriting of [`normalize`] puts each schema in the `type`, `extends` and `disallow`
/// of `map`, a schema object read in `dialect`: its JSON Pointer segments below `map` as written
/// and as rewritten. A schema the rewriting drops (one beside `"any"` in `type`) is not listed.
/// The rewriting itself says it, run on numbered stand-ins for the schemas.
#[cfg(feature = "codegen")]
pub(crate) fn rewritten_places(
    map: &Map<String, Value>,
    dialect: Dialect,
) -> Vec<(Vec<String>, Vec<String>)> {
    const NUMBER: &str = "#";
    let mut places: Vec<Vec<String>> = Vec::new();
    let mut stand_in = |place: Vec<String>| -> Value {
        places.push(place);
        json!({ NUMBER: places.len() - 1 })
    };
    let mut forms: Map<String, Value> = Map::new();
    for key in ["type", "extends", "disallow"] {
        let form: Value = match map.get(key) {
            None => continue,
            Some(Value::Object(_)) if key == "extends" => stand_in(vec![key.to_string()]),
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(index, item)| match item {
                    Value::Object(_) => stand_in(vec![key.to_string(), index.to_string()]),
                    other => other.clone(),
                })
                .collect(),
            Some(other) => other.clone(),
        };
        forms.insert(key.to_string(), form);
    }
    if places.is_empty() {
        return Vec::new();
    }
    if dialect.strict_draft3() {
        rewrite_in_place(&mut forms, dialect);
    } else {
        // What is there already decides where a form goes.
        for key in ["allOf", "anyOf", "not"] {
            let taken: Value = match map.get(key) {
                None => continue,
                Some(Value::Array(items)) => vec![Value::Null; items.len()].into(),
                Some(_) => Value::Null,
            };
            forms.insert(key.to_string(), taken);
        }
        rewrite_to_draft4(&mut forms, dialect);
    }
    let mut found: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut stack: Vec<(&Value, Vec<String>)> = forms
        .iter()
        .map(|(key, value)| (value, vec![key.clone()]))
        .collect();
    while let Some((value, at)) = stack.pop() {
        let below = |segment: String| -> Vec<String> { [at.as_slice(), &[segment]].concat() };
        match value {
            Value::Object(object) => {
                let written: Option<&Vec<String>> = object
                    .get(NUMBER)
                    .and_then(Value::as_u64)
                    .and_then(|number| places.get(usize::try_from(number).ok()?));
                if let Some(written) = written {
                    found.push((written.clone(), at));
                } else {
                    stack.extend(
                        object
                            .iter()
                            .map(|(key, value)| (value, below(key.clone()))),
                    );
                }
            }
            Value::Array(items) => {
                let items = items.iter().enumerate();
                stack.extend(items.map(|(index, item)| (item, below(index.to_string()))));
            }
            _ => {}
        }
    }
    found
}

/// Gives the forms of one schema object the one shape each that [`normalize`] writes, under their
/// own names (see the module documentation).
fn rewrite_in_place(map: &mut Map<String, Value>, dialect: Dialect) {
    if let Some(types) = map.get_mut("type") {
        match classify(types, Unknown::MatchesAll, dialect) {
            Types::Any => {
                map.remove("type");
            }
            Types::Union(branches) => *types = Value::Array(branches),
            Types::Names | Types::Nothing | Types::Invalid => {}
        }
    }
    if let Some(extends @ Value::Object(_)) = map.get_mut("extends") {
        let schema: Value = extends.take();
        *extends = Value::Array(vec![schema]);
    }
    if !dialect.before_draft3()
        && let Some(disallow) = map.get_mut("disallow")
    {
        let holds_schemas: bool = disallow
            .as_array()
            .is_some_and(|items| items.iter().any(Value::is_object));
        let schemas: Vec<Value> = match classify(disallow, Unknown::MatchesNothing, dialect) {
            Types::Any if !holds_schemas => vec![json!({})],
            Types::Names => vec![json!({ "type": disallow.take() })],
            Types::Any | Types::Union(_) => match disallow.take() {
                Value::Array(items) => items.into_iter().map(disallowed_schema).collect(),
                single => vec![disallowed_schema(single)],
            },
            Types::Nothing => {
                map.remove("disallow");
                return;
            }
            Types::Invalid => return,
        };
        *disallow = Value::Array(schemas);
    }
}

/// The schema that matches what `item`, one entry of a `disallow` that holds schemas, does. Each
/// entry gives one, so a `$ref` to a schema in the array still names it.
fn disallowed_schema(item: Value) -> Value {
    match item {
        Value::String(name) if name == "any" => json!({}),
        Value::String(name) if JsonType::from_str(&name).is_ok() => json!({ "type": name }),
        // An unknown name matches nothing.
        Value::String(_) => json!({"disallow": [{}]}),
        schema => schema,
    }
}

/// Moves the forms that [`normalize`] left in the [`extensions`](JsonSchema::extensions) of each
/// typed schema object read in drafts 0 to 2 or strict draft 3 into the fields that hold what they
/// mean
/// (`extends` into `all_of`, a `type` of schemas into `any_of`, `divisibleBy` into
/// `multiple_of`, the boolean `required` of the property schemas into `required`, a boolean
/// `exclusiveMinimum` or `exclusiveMaximum` with its bound into the exclusive bound) and marks the
/// object ([`JsonSchema::forms_of`]); in drafts 0 to 2, [`adopt_before_draft3`] says which. The
/// draft 4 keywords the document wrote move the other way first: those drafts do not define them,
/// so they are kept with the unknown ones, and so are draft 4's array `required` and the later
/// drafts' numeric exclusive bounds, which draft 3 refuses. An object marked already is left as it
/// is. Iterative.
pub(crate) fn adopt(root: &mut Schema, dialect: Dialect, settings: &JsonSchemaSettings) {
    let Schema::Object(root) = root else {
        return;
    };
    let mut stack: Vec<(&mut JsonSchema, Dialect, bool)> = vec![(root, dialect, true)];
    while let Some((schema, parent, is_root)) = stack.pop() {
        let dialect: Dialect = if is_root {
            parent
        } else {
            typed_dialect(schema, parent, settings).unwrap_or(parent)
        };
        if dialect.strict_draft3() && schema.forms_of.is_none() {
            if dialect.before_draft3() {
                adopt_before_draft3(schema, dialect, settings);
            } else {
                adopt_object(schema, dialect, settings);
            }
        }
        let (children, _) = schema.subschemas_mut();
        stack.extend(children.into_iter().map(|child| (child, dialect, false)));
    }
}

/// [`embedded_dialect`] of a typed schema object.
fn typed_dialect(
    schema: &JsonSchema,
    parent: Dialect,
    settings: &JsonSchemaSettings,
) -> Option<Dialect> {
    let version: SpecVersion = SpecVersion::from_schema_uri(schema.schema.as_deref()?)?;
    let opens: bool = settings.forced_spec_version.is_none()
        && opens_embedded_resource(parent, schema.ref_.is_some(), |key: &str| match key {
            "$id" => schema.id.as_deref(),
            _ => schema.extensions.get(key).and_then(Value::as_str),
        });
    opens.then(|| {
        settings
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(version))
    })
}

/// How an error names `version`, a draft from 0 to 3.
pub(crate) fn draft_name(version: SpecVersion) -> &'static str {
    match version {
        SpecVersion::Draft00 => "draft 0",
        SpecVersion::Draft01 => "draft 1",
        SpecVersion::Draft02 => "draft 2",
        _ => "draft 3",
    }
}

/// Whether the property schema read in `own`, in the `properties` of an object read in `parent`,
/// is required, as far as it says so itself: by its `optional` in drafts 0 to 2 (§5.4), by its
/// `required` in draft 3, and otherwise by what `parent` has for one that says nothing. `None`
/// when `others` say, in drafts 0 to 2: nothing counts beside a `$ref`, and a schema inherits the
/// `optional` it does not have itself (§5.24, draft-02 §5.25). `get` looks up a keyword of it.
pub(crate) fn is_required_property<'a>(
    own: Dialect,
    parent: Dialect,
    others: Others,
    get: impl Fn(&str) -> Option<&'a Value>,
) -> Option<bool> {
    let says = |keyword: &str| get(keyword) == Some(&Value::Bool(true));
    if own.before_draft3() {
        match get("optional") {
            _ if others.named => None,
            Some(Value::Bool(optional)) => Some(!optional),
            _ => (!others.extended).then_some(true),
        }
    } else if own.draft3_forms() {
        Some(says("required"))
    } else {
        Some(parent.before_draft3())
    }
}

/// The other schemas a property schema stands for in drafts 0 to 2.
#[derive(Clone, Copy)]
pub(crate) struct Others {
    /// Whether a `$ref` names one.
    pub(crate) named: bool,
    /// Whether it `extends` any.
    pub(crate) extended: bool,
}

impl Others {
    fn of(property: &JsonSchema) -> Others {
        let adopted: Option<&Vec<Schema>> = property
            .all_of
            .as_ref()
            .filter(|_| property.forms_of.is_some());
        Others {
            named: property.ref_.is_some(),
            extended: adopted.is_some_and(|bases| !bases.is_empty())
                || extends_any(property.extensions.get("extends")),
        }
    }

    /// [`Others::of`] for a property schema as written.
    pub(crate) fn of_raw(property: &Map<String, Value>) -> Others {
        Others {
            named: property.get("$ref").is_some_and(Value::is_string),
            extended: extends_any(property.get("extends")),
        }
    }
}

/// Whether `extends` holds a schema.
fn extends_any(extends: Option<&Value>) -> bool {
    match extends {
        Some(Value::Array(bases)) => !bases.is_empty(),
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

/// [`is_required_property`] of a typed property schema, as the written document says it.
pub(super) fn states_required(property: &JsonSchema, parent: SpecVersion) -> Option<bool> {
    let parent: Dialect = Dialect::for_spec_version(parent);
    let own: Dialect =
        typed_dialect(property, parent, &JsonSchemaSettings::default()).unwrap_or(parent);
    is_required_property(own, parent, Others::of(property), |keyword| {
        property.extensions.get(keyword)
    })
}

/// [`adopt`] for one schema object read in `dialect`, a draft from 0 to 2: `extends`, a `type` of
/// schemas and `divisibleBy` as in draft 3, `maxDecimal` into `multiple_of`, a bound beside a
/// false `minimumCanEqual` or `maximumCanEqual` into the exclusive bound, and into `required` the
/// properties that do not say `"optional": true`, which keep saying it: a `$ref` may name one. A
/// property that leaves it to other schemas is not listed ([`is_required_property`]). The object is marked
/// whatever it holds, since an absent `required` says that no property is known to be required.
fn adopt_before_draft3(schema: &mut JsonSchema, dialect: Dialect, settings: &JsonSchemaSettings) {
    let JsonSchema {
        properties,
        required,
        minimum,
        maximum,
        exclusive_minimum,
        exclusive_maximum,
        all_of,
        any_of,
        one_of,
        multiple_of,
        extensions,
        forms_of,
        draft3_numeric_bounds,
        ..
    } = schema;
    for (key, value) in [
        ("allOf", taken(all_of)),
        ("anyOf", taken(any_of)),
        ("oneOf", taken(one_of)),
        ("multipleOf", taken(multiple_of)),
        ("required", taken(required)),
        ("exclusiveMinimum", taken(exclusive_minimum)),
        ("exclusiveMaximum", taken(exclusive_maximum)),
    ] {
        if let Some(value) = value {
            extensions.insert(key.to_string(), value);
        }
    }
    let names: Vec<String> = properties
        .iter()
        .filter(|(_, property)| {
            property.as_object().is_none_or(|property| {
                let own: Dialect = typed_dialect(property, dialect, settings).unwrap_or(dialect);
                is_required_property(own, dialect, Others::of(property), |keyword| {
                    property.extensions.get(keyword)
                }) == Some(true)
            })
        })
        .map(|(name, _)| name.clone())
        .collect();
    *required = (!names.is_empty()).then_some(names);
    for (modifier, bound, exclusive_bound) in [
        ("minimumCanEqual", minimum, exclusive_minimum),
        ("maximumCanEqual", maximum, exclusive_maximum),
    ] {
        if bound.is_some()
            && let Some(&Value::Bool(inclusive)) = extensions.get(modifier)
        {
            extensions.remove(modifier);
            if !inclusive {
                *exclusive_bound = bound.take();
            }
        }
    }
    *all_of = moved(extensions, "extends", are_schemas);
    *any_of = moved(extensions, "type", |types| is_union(types, dialect));
    if dialect.before_draft2() {
        *multiple_of = extensions.get("maxDecimal").and_then(decimal_step);
        if multiple_of.is_some() {
            extensions.remove("maxDecimal");
        }
    } else {
        *multiple_of = moved(extensions, "divisibleBy", is_divisor);
    }
    *forms_of = Some(dialect.spec_version);
    *draft3_numeric_bounds = false;
}

/// What a number with at most `places` decimal places, the value of a `maxDecimal`, is a multiple
/// of. `None` when every number has no more, or `places` is no count.
pub(crate) fn decimal_step(places: &Value) -> Option<Number> {
    number::power_of_tenth(number::non_negative_integer(places.as_number()?)?)
}

/// [`adopt`] for one schema object, read in strict draft 3 (`dialect`).
fn adopt_object(schema: &mut JsonSchema, dialect: Dialect, settings: &JsonSchemaSettings) {
    let JsonSchema {
        properties,
        required,
        minimum,
        maximum,
        exclusive_minimum,
        exclusive_maximum,
        all_of,
        any_of,
        one_of,
        multiple_of,
        extensions,
        forms_of,
        draft3_numeric_bounds,
        ..
    } = schema;
    let numeric_bounds: bool = dialect.exclusive_bounds == ExclusiveBounds::Numeric;
    let mut put_aside = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            extensions.insert(key.to_string(), value);
        }
    };
    put_aside("allOf", taken(all_of));
    put_aside("anyOf", taken(any_of));
    put_aside("oneOf", taken(one_of));
    put_aside("multipleOf", taken(multiple_of));
    put_aside("required", taken(required));
    if !numeric_bounds {
        put_aside("exclusiveMinimum", taken(exclusive_minimum));
        put_aside("exclusiveMaximum", taken(exclusive_maximum));
    }
    // The object that holds this one as a property has read its boolean by now.
    if matches!(extensions.get("required"), Some(Value::Bool(_))) {
        extensions.remove("required");
    }
    let mut names: Vec<String> = Vec::new();
    for (name, property) in properties {
        let Some(property) = property.as_object_mut() else {
            continue;
        };
        // A property that is an embedded resource of another draft keeps its own rules.
        let own: Dialect = typed_dialect(property, dialect, settings).unwrap_or(dialect);
        let get = |keyword: &str| property.extensions.get(keyword);
        if is_required_property(own, dialect, Others::of(property), get) == Some(true) {
            names.push(name.clone());
        }
        if own.draft3_forms()
            && !own.before_draft3()
            && property
                .extensions
                .get("required")
                .is_some_and(Value::is_boolean)
        {
            property.extensions.remove("required");
        }
    }
    *required = (!names.is_empty()).then_some(names);
    for (modifier, bound, exclusive_bound) in [
        ("exclusiveMinimum", minimum, &mut *exclusive_minimum),
        ("exclusiveMaximum", maximum, &mut *exclusive_maximum),
    ] {
        if !numeric_bounds
            && bound.is_some()
            && let Some(&Value::Bool(exclusive)) = extensions.get(modifier)
        {
            extensions.remove(modifier);
            if exclusive {
                *exclusive_bound = bound.take();
            }
        }
    }
    *all_of = moved(extensions, "extends", are_schemas);
    *any_of = moved(extensions, "type", |types| is_union(types, dialect));
    *multiple_of = moved(extensions, "divisibleBy", is_divisor);
    let exclusive_bounds: bool = exclusive_minimum.is_some() || exclusive_maximum.is_some();
    let adopted: bool = all_of.is_some()
        || any_of.is_some()
        || multiple_of.is_some()
        || required.is_some()
        || (!numeric_bounds && exclusive_bounds)
        || extensions.get("disallow").is_some_and(are_distinct_schemas);
    *forms_of = adopted.then_some(dialect.spec_version);
    *draft3_numeric_bounds = numeric_bounds && exclusive_bounds;
}

/// Whether [`adopt`] would change `schema`, one read in `dialect`, a draft from 0 to 2 or strict
/// draft 3: it is not marked as read in that draft, and in draft 3 it holds a draft 4 keyword in a
/// typed field, or a draft-3 form that has one.
pub(crate) fn is_unadopted(schema: &JsonSchema, dialect: Dialect) -> bool {
    if dialect.before_draft3() {
        return schema.forms_of != Some(dialect.spec_version);
    }
    let fits = |key: &str, fits: fn(&Value) -> bool| schema.extensions.get(key).is_some_and(fits);
    // The object that holds this one as a property takes it, whatever this one's own state is.
    if fits("required", Value::is_boolean) {
        return true;
    }
    if let Some(version) = schema.forms_of {
        return version != dialect.spec_version;
    }
    schema.all_of.is_some()
        || schema.any_of.is_some()
        || schema.one_of.is_some()
        || schema.multiple_of.is_some()
        || schema.required.is_some()
        || (dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier
            && (schema.exclusive_minimum.is_some()
                || schema.exclusive_maximum.is_some()
                || (schema.minimum.is_some() && fits("exclusiveMinimum", Value::is_boolean))
                || (schema.maximum.is_some() && fits("exclusiveMaximum", Value::is_boolean))))
        || fits("extends", are_schemas)
        || fits("type", |types| is_union_of(types, true))
        || fits("divisibleBy", is_divisor)
        || fits("disallow", are_distinct_schemas)
}

/// Whether `value` is an array of schema objects.
pub(crate) fn are_schemas(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_object))
}

/// Whether `value` is a `disallow` of schemas as [`normalize`] writes one: distinct ones, maybe
/// none.
pub(crate) fn are_distinct_schemas(value: &Value) -> bool {
    are_schemas(value)
        && value
            .as_array()
            .is_some_and(|items| number::first_duplicate(items).is_none())
}

/// Whether `value` is a `type` of schemas as [`normalize`] writes one in `dialect`: drafts 0 and 1
/// do not ask for distinct ones.
pub(crate) fn is_union(value: &Value, dialect: Dialect) -> bool {
    is_union_of(value, !dialect.before_draft2())
}

/// [`is_union`] where the schemas must be `distinct`.
fn is_union_of(value: &Value, distinct: bool) -> bool {
    value.as_array().is_some_and(|items| !items.is_empty())
        && are_schemas(value)
        && (!distinct || are_distinct_schemas(value))
}

/// Whether `value` is a number `divisibleBy` may hold.
pub(crate) fn is_divisor(value: &Value) -> bool {
    value.as_number().is_some_and(number::is_positive)
}

/// Whether a typed schema object at or below `schema` is marked ([`JsonSchema::forms_of`]),
/// outside the embedded resources with a `$schema` of their own.
fn holds_marked(schema: &JsonSchema) -> bool {
    let mut stack: Vec<&JsonSchema> = vec![schema];
    while let Some(schema) = stack.pop() {
        let marked: bool = schema.forms_of.is_some()
            || schema.typed_subschemas().any(|child: &JsonSchema| {
                if child.schema.is_none() {
                    stack.push(child);
                }
                child.schema.is_none() && child.forms_of.is_some()
            });
        if marked {
            return true;
        }
    }
    false
}

/// The value of `field` as a document writes it, leaving `None` there.
fn taken<T: Serialize>(field: &mut Option<T>) -> Option<Value> {
    // Only a model nested past the limit is not written, and none reaches this.
    field.take().and_then(|value| held_value(&value).ok())
}

/// The value of `key`, taken from `extensions` when `fits` accepts it.
fn moved<T: DeserializeOwned>(
    extensions: &mut BTreeMap<String, Value>,
    key: &str,
    fits: impl Fn(&Value) -> bool,
) -> Option<T> {
    if !extensions.get(key).is_some_and(fits) {
        return None;
    }
    let read: T = T::deserialize(extensions.get(key)?).ok()?;
    extensions.remove(key);
    Some(read)
}

/// The keywords of draft 4 that draft 3 does not define and that assert something.
const UNDEFINED: [&str; 7] = [
    "allOf",
    "anyOf",
    "maxProperties",
    "minProperties",
    "multipleOf",
    "not",
    "oneOf",
];

/// Rewrites the draft-3 forms of `map`, a schema object read in strict draft 3, into draft 4's
/// keywords, for a reader that has only those. `map` holds no draft 4 keyword draft 3 lacks: the
/// caller has dropped them or reported them. The schemas in `map`, those this makes included, are
/// still draft 3's, for the caller to visit in turn.
pub(crate) fn spell_as_draft4(map: &mut Map<String, Value>) {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .lenient_draft3_keywords(true)
        .build();
    let lenient: Dialect = settings
        .dialect_settings()
        .apply_overrides(Dialect::for_spec_version(SpecVersion::Draft03));
    if let Some(Types::Union(mut branches)) = map
        .get("disallow")
        .map(|disallow| classify(disallow, Unknown::MatchesNothing, lenient))
    {
        let not: Value = if branches.len() == 1 {
            branches.remove(0)
        } else {
            json!({ "type": branches })
        };
        map.remove("disallow");
        map.insert("not".to_string(), not);
    }
    rewrite(map, lenient, &settings);
}

/// Whether the `$schema` of `schema` names draft 3.
pub(crate) fn names_draft3(schema: &JsonSchema) -> bool {
    let named: Option<SpecVersion> = schema
        .schema
        .as_deref()
        .and_then(SpecVersion::from_schema_uri);
    named == Some(SpecVersion::Draft03)
}

/// Makes `schema`, built from a draft-3 document, read the same where the model's own draft is
/// read: its draft-3 forms become draft 4's keywords, and the draft 4 keywords draft 3 ignores are
/// dropped. That is when its `$schema` names draft 3, or an object in it is marked
/// ([`JsonSchema::forms_of`]). An embedded resource with a `$schema` of its own is left as it
/// is.
///
/// Returns the locations of the schemas whose `$ref` names a place inside a keyword that this
/// respells or drops: it would name nothing, or another schema.
///
/// # Errors
///
/// The error of a schema that does not write or read back (it is nested too deep).
pub(crate) fn read_as_draft4(
    schema: &mut JsonSchema,
) -> Result<Vec<JsonPointer>, serde_json::Error> {
    if !names_draft3(schema) && !holds_marked(schema) {
        return Ok(Vec::new());
    }
    let mut value: Value = to_value_unchecked(&*schema)?;
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let dialect: Dialect = Dialect::for_spec_version(SpecVersion::Draft03);
    let lost: Vec<JsonPointer> = refs_into_respelled(&value, dialect, &settings);
    let mut stack: Vec<(&mut Value, bool)> = vec![(&mut value, true)];
    while let Some((node, is_root)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        if !is_root && embedded_dialect(map, dialect, &settings).is_some() {
            continue;
        }
        map.retain(|key, _| !UNDEFINED.contains(&key.as_str()));
        spell_as_draft4(map);
        normalize_raw_bounds(map);
        for (key, child) in map.iter_mut() {
            // A form that is still there has a value draft 3 does not allow: it stays as written.
            if matches!(key.as_str(), "disallow" | "extends" | "type") {
                continue;
            }
            match (model_subschemas_under(key, dialect), child) {
                (None, _) => {}
                (Some(SubschemaPosition::Map), Value::Object(entries)) => {
                    stack.extend(entries.values_mut().map(|entry| (entry, false)));
                }
                (Some(_), Value::Array(items)) => {
                    stack.extend(items.iter_mut().map(|item| (item, false)));
                }
                (Some(_), child) => stack.push((child, false)),
            }
        }
    }
    *schema = JsonSchema::deserialize(value)?;
    Ok(lost)
}

/// [`subschemas_under`], and where the model, which reads the keywords of newer drafts too, has
/// subschemas.
fn model_subschemas_under(key: &str, dialect: Dialect) -> Option<SubschemaPosition> {
    subschemas_under(key, dialect).or_else(|| {
        Dialect::default()
            .keyword(key)
            .and_then(|keyword| keyword.subschemas)
    })
}

/// Whether [`read_as_draft4`] respells or drops the schemas under `key`.
fn is_respelled(key: &str) -> bool {
    matches!(key, "disallow" | "extends" | "type") || UNDEFINED.contains(&key)
}

/// The locations of the schemas of `root`, read in strict draft 3 (`dialect`), whose `$ref` is a
/// JSON Pointer into a keyword [`is_respelled`] says. Iterative; reads only.
fn refs_into_respelled(
    root: &Value,
    dialect: Dialect,
    settings: &JsonSchemaSettings,
) -> Vec<JsonPointer> {
    let mut found: Vec<JsonPointer> = Vec::new();
    // Each schema, the root of the resource it is in, and its location.
    let mut stack: Vec<(&Value, &Value, JsonPointer)> = vec![(root, root, JsonPointer::root())];
    while let Some((node, resource, at)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let is_root: bool = std::ptr::eq(node, root);
        if !is_root && embedded_dialect(map, dialect, settings).is_some() {
            continue;
        }
        let opens: bool = !is_root
            && opens_embedded_resource(dialect, map.contains_key("$ref"), |key: &str| {
                map.get(key).and_then(Value::as_str)
            });
        let resource: &Value = if opens { node } else { resource };
        if map
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference: &str| fragment_to_pointer(reference.strip_prefix('#')?))
            .is_some_and(|pointer| enters_respelled(resource, &pointer, dialect))
        {
            found.push(at.clone());
        }
        for (key, child) in map {
            if UNDEFINED.contains(&key.as_str()) {
                continue;
            }
            let below: JsonPointer = at.push(key);
            match (model_subschemas_under(key, dialect), child) {
                (None, _) => {}
                (Some(SubschemaPosition::Map), Value::Object(entries)) => stack.extend(
                    entries
                        .iter()
                        .map(|(name, entry)| (entry, resource, below.push(name))),
                ),
                (Some(_), Value::Array(items)) => stack.extend(
                    items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| (item, resource, below.push(&index.to_string()))),
                ),
                (Some(_), child) => stack.push((child, resource, below)),
            }
        }
    }
    found.sort_by(|a: &JsonPointer, b: &JsonPointer| a.as_str().cmp(b.as_str()));
    found
}

/// Whether `pointer`, from the schema `resource`, goes through a keyword [`is_respelled`] says of
/// a schema object that has it.
fn enters_respelled(resource: &Value, pointer: &str, dialect: Dialect) -> bool {
    let mut node: &Value = resource;
    let mut tokens = pointer.split('/').skip(1);
    while let Some(key) = tokens.next().and_then(|token| decode_token(token).ok()) {
        let Some(value) = node.get(&key) else {
            return false;
        };
        if is_respelled(&key) {
            return true;
        }
        let entry: Option<&Value> = match (model_subschemas_under(&key, dialect), value) {
            (None, _) => None,
            (Some(SubschemaPosition::Map), Value::Object(entries)) => tokens
                .next()
                .and_then(|token| entries.get(&decode_token(token).ok()?)),
            (Some(_), Value::Array(items)) => tokens
                .next()
                .and_then(|token| items.get(token.parse::<usize>().ok()?)),
            (Some(_), value) => Some(value),
        };
        let Some(entry) = entry else {
            return false;
        };
        node = entry;
    }
    false
}

/// Rewrites the forms of one schema object that become draft 4 keywords into them.
fn rewrite_to_draft4(map: &mut Map<String, Value>, dialect: Dialect) {
    if let Some(types) = map.get("type") {
        match classify(types, Unknown::MatchesAll, dialect) {
            Types::Any => {
                map.remove("type");
            }
            Types::Union(branches) => {
                if place(map, "anyOf", Value::Array(branches)) {
                    map.remove("type");
                }
            }
            Types::Names | Types::Nothing | Types::Invalid => {}
        }
    }
    if let Some(extends) = map.get("extends") {
        let branches: Option<Vec<Value>> = match extends {
            Value::Object(_) => Some(vec![extends.clone()]),
            Value::Array(items) if items.iter().all(Value::is_object) => Some(items.clone()),
            _ => None,
        };
        if let Some(branches) = branches
            && append_all_of(map, branches)
        {
            map.remove("extends");
        }
    }
    if let Some(disallow) = map.get("disallow") {
        let not: Option<Value> = match classify(disallow, Unknown::MatchesNothing, dialect) {
            // Nothing is allowed: `not` of the empty schema.
            Types::Any => Some(json!({})),
            Types::Names => Some(json!({ "type": disallow })),
            Types::Union(branches) => Some(json!({ "anyOf": branches })),
            // Nothing is disallowed.
            Types::Nothing => {
                map.remove("disallow");
                None
            }
            Types::Invalid => None,
        };
        if let Some(not) = not
            && place(map, "not", not)
        {
            map.remove("disallow");
        }
    }
    if let Some(Value::Number(n)) = map.get("divisibleBy")
        && number::is_positive(n)
    {
        let value: Value = Value::Number(n.clone());
        if place(map, "multipleOf", value) {
            map.remove("divisibleBy");
        }
    }
}

/// Lifts the boolean `required` of each property schema of `map` (draft 3's own) into `map`'s
/// `required` array, in property order, and drops a boolean `required` of `map` itself: as a
/// property it was lifted by its parent already, and anywhere else it means nothing.
fn lift_required(map: &mut Map<String, Value>, dialect: Dialect, settings: &JsonSchemaSettings) {
    let mut lifted: Vec<String> = Vec::new();
    if let Some(Value::Object(properties)) = map.get_mut("properties") {
        for (name, property) in properties.iter_mut() {
            let Value::Object(property) = property else {
                continue;
            };
            // A property that is an embedded resource of another draft keeps its own rules.
            let own: Dialect = embedded_dialect(property, dialect, settings).unwrap_or(dialect);
            let others: Others = Others {
                named: property.get("$ref").is_some_and(Value::is_string),
                extended: extends_any(property.get("extends")),
            };
            let get = |keyword: &str| property.get(keyword);
            if is_required_property(own, dialect, others, get) == Some(true) {
                lifted.push(name.clone());
            }
            if own.draft3_forms()
                && !own.before_draft3()
                && property.get("required").is_some_and(Value::is_boolean)
            {
                property.remove("required");
            }
        }
    }
    match map.get_mut("required") {
        None if !lifted.is_empty() => {
            map.insert(
                "required".to_string(),
                Value::Array(lifted.into_iter().map(Value::String).collect()),
            );
        }
        Some(Value::Bool(_)) => {
            if lifted.is_empty() {
                map.remove("required");
            } else {
                map.insert(
                    "required".to_string(),
                    Value::Array(lifted.into_iter().map(Value::String).collect()),
                );
            }
        }
        // An array `required` (draft 4's form) gains the lifted names it lacks.
        Some(Value::Array(names)) if names.iter().all(Value::is_string) => {
            for name in lifted {
                if !names.iter().any(|n| n.as_str() == Some(name.as_str())) {
                    names.push(Value::String(name));
                }
            }
        }
        // Any other value is reported by the keyword value check.
        _ => {}
    }
}

/// What a `type` (or `disallow`) value of drafts 0 to 3 allows.
enum Types {
    /// Any value: `"any"`, alone or in the array.
    Any,
    /// Only type names, none `"any"`: draft 4's form, kept as written.
    Names,
    /// Type names and schemas, or names among unknown ones: one schema per entry
    /// (`{"type": name}` for a name), none for an unknown name.
    Union(Vec<Value>),
    /// No value: only unknown names, read as matching nothing.
    Nothing,
    /// No `type` value (a number, a schema outside an array, a repeated entry where the draft
    /// refuses one), or an empty array, which has nothing to rewrite.
    Invalid,
}

/// What a type name the draft does not define matches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unknown {
    /// Any value, as `"any"` (in `type`: §5.1 lets a validator allow any value).
    MatchesAll,
    /// No value (in `disallow`, so that an unknown name disallows nothing).
    MatchesNothing,
}

fn classify(value: &Value, unknown: Unknown, dialect: Dialect) -> Types {
    let items: &[Value] = match value {
        Value::Array(items) => items,
        single => std::slice::from_ref(single),
    };
    if value.is_object() || (!dialect.before_draft2() && number::first_duplicate(items).is_some()) {
        return Types::Invalid;
    }
    let mut any: bool = false;
    let mut schemas: bool = false;
    let mut unknown_seen: bool = false;
    let mut branches: Vec<Value> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::String(name) if name == "any" => any = true,
            Value::String(name) if JsonType::from_str(name).is_ok() => {
                branches.push(json!({ "type": name }));
            }
            Value::String(_) if unknown == Unknown::MatchesAll => any = true,
            Value::String(_) => unknown_seen = true,
            Value::Object(_) => {
                schemas = true;
                branches.push(item.clone());
            }
            _ => return Types::Invalid,
        }
    }
    if items.is_empty() {
        Types::Invalid
    } else if any {
        Types::Any
    } else if branches.is_empty() {
        Types::Nothing
    } else if schemas || unknown_seen {
        Types::Union(branches)
    } else {
        Types::Names
    }
}

/// Puts `value` under `keyword` in `map`, or, when `keyword` is there already, appends
/// `{keyword: value}` to `allOf`. `false` (nothing changed) when neither can be done: `allOf`
/// holds something other than an array.
fn place(map: &mut Map<String, Value>, keyword: &str, value: Value) -> bool {
    if map.contains_key(keyword) {
        let mut wrapper: Map<String, Value> = Map::new();
        wrapper.insert(keyword.to_string(), value);
        append_all_of(map, vec![Value::Object(wrapper)])
    } else {
        map.insert(keyword.to_string(), value);
        true
    }
}

/// Appends `schemas` to `map`'s `allOf`, creating it when absent. `false` (nothing changed)
/// when `allOf` holds something other than an array.
fn append_all_of(map: &mut Map<String, Value>, schemas: Vec<Value>) -> bool {
    match map
        .entry("allOf")
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        Value::Array(all_of) => {
            all_of.extend(schemas);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_schema::spec_version::SpecVersion;

    /// [`rewritten_places`] of `schema`, each as `written -> rewritten`, sorted.
    #[cfg(feature = "codegen")]
    fn places(schema: &Value, lenient: bool) -> Vec<String> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .lenient_draft3_keywords(lenient)
            .build();
        let dialect: Dialect = settings
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(SpecVersion::Draft03));
        let map: &Map<String, Value> = schema.as_object().expect("an object");
        let mut places: Vec<String> = rewritten_places(map, dialect)
            .into_iter()
            .map(|(written, read)| format!("{} -> {}", written.join("/"), read.join("/")))
            .collect();
        places.sort();
        places
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn strict_places_move_only_the_one_schema_of_a_form() {
        let expected: Vec<&str> = vec![
            "disallow/1 -> disallow/1",
            "extends -> extends/0",
            "type/1 -> type/1",
        ];
        let actual: Vec<String> = places(
            &json!({"extends": {}, "type": ["null", {}], "disallow": ["string", {}]}),
            false,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn lenient_places_are_in_draft4_keywords() {
        let expected: Vec<&str> = vec![
            "disallow/1 -> not/anyOf/1",
            "extends/0 -> allOf/0",
            "extends/1 -> allOf/1",
            "type/0 -> anyOf/0",
        ];
        let actual: Vec<String> = places(
            &json!({"extends": [{}, {}], "type": [{}], "disallow": ["string", {}]}),
            true,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn lenient_places_follow_the_draft4_keywords_already_there() {
        let expected: Vec<&str> = vec![
            "disallow/0 -> allOf/3/not/anyOf/0",
            "extends -> allOf/2",
            "type/0 -> allOf/1/anyOf/0",
        ];
        let actual: Vec<String> = places(
            &json!({
                "extends": {},
                "type": [{}],
                "disallow": [{}],
                "allOf": [{}],
                "anyOf": [{}],
                "not": {}
            }),
            true,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn schema_beside_any_in_type_has_no_place() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = places(&json!({"type": ["any", {}]}), false);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn type_branches_are_written_as_schemas_where_the_type_holds_one() {
        let mut actual: Value = json!({
            "type": ["null", {"type": ["string", {}]}],
            "extends": {"type": ["string", "null"]},
            "items": {"type": [{}]},
            "disallow": ["string", {}],
            "properties": {"a": {"type": ["any", {}]}}
        });
        write_type_branches(
            &mut actual,
            Dialect::for_spec_version(SpecVersion::Draft03),
            &JsonSchemaSettings::default(),
        );
        let expected: Value = json!({
            "type": [{"type": "null"}, {"type": [{"type": "string"}, {}]}],
            "extends": {"type": ["string", "null"]},
            "items": {"type": [{}]},
            "disallow": ["string", {}],
            "properties": {"a": {"type": ["any", {}]}}
        });
        assert_eq!(expected, actual);
    }

    /// `document` normalised with `lenient_draft3_keywords`: into draft 4's keywords.
    fn normalized(document: Value) -> Value {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .lenient_draft3_keywords(true)
            .build();
        normalized_with(document, &settings)
    }

    /// `document` normalised with the default settings: into draft 3's own keywords.
    fn normalized_strict(document: Value) -> Value {
        normalized_with(document, &JsonSchemaSettings::default())
    }

    fn normalized_with(mut document: Value, settings: &JsonSchemaSettings) -> Value {
        normalize(&mut document, draft3(settings), settings);
        document
    }

    fn draft3(settings: &JsonSchemaSettings) -> Dialect {
        settings
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(SpecVersion::Draft03))
    }

    #[test]
    fn strict_forms_keep_their_names_in_one_shape() {
        let expected: Value = json!([
            {"extends": [{"minimum": 1}]},
            {"extends": [{"minimum": 1}, {}]},
            {"type": [{"type": "integer"}, {"minLength": 1}]},
            {"type": ["string", "null"]},
            {},
            {"disallow": [{"type": "string"}]},
            {"disallow": [{"type": ["integer", "null"]}]},
            {"disallow": [{"type": "string"}, {"minimum": 3}, {"disallow": [{}]}]},
            {"disallow": [{"type": "string"}, {}, {"type": "null"}]},
            {"disallow": [{}]},
            {},
            {"divisibleBy": 2}
        ]);
        let actual: Value = json!([
            normalized_strict(json!({"extends": {"minimum": 1}})),
            normalized_strict(json!({"extends": [{"minimum": 1}, {}]})),
            normalized_strict(json!({"type": ["integer", {"minLength": 1}]})),
            normalized_strict(json!({"type": ["string", "null"]})),
            normalized_strict(json!({"type": ["string", "any"]})),
            normalized_strict(json!({"disallow": "string"})),
            normalized_strict(json!({"disallow": ["integer", "null"]})),
            normalized_strict(json!({"disallow": ["string", {"minimum": 3}, "custom"]})),
            normalized_strict(json!({"disallow": [{"type": "string"}, "any", "null"]})),
            normalized_strict(json!({"disallow": "any"})),
            normalized_strict(json!({"disallow": "custom"})),
            normalized_strict(json!({"divisibleBy": 2}))
        ]);
        assert_eq!(expected, actual);
    }

    /// What strict normalising writes is what it reads, so a schema read again is the same.
    #[test]
    fn strict_normalising_twice_changes_nothing() {
        let expected: Value = normalized_strict(json!({
            "extends": {"disallow": ["any"]},
            "type": ["integer", {"disallow": ["string", {}]}],
            "disallow": ["null", {"type": "string"}, "custom"],
            "divisibleBy": 3
        }));
        let actual: Value = normalized_strict(expected.clone());
        assert_eq!(expected, actual);
    }

    /// Draft 3 does not define these: nothing below them is a schema.
    #[test]
    fn strict_normalising_leaves_draft4_keywords_as_written() {
        let expected: Value = json!({
            "allOf": [{"extends": {}}],
            "anyOf": [{"disallow": "any"}],
            "oneOf": 1,
            "not": {"type": "any"},
            "multipleOf": "a",
            "minProperties": {},
            "extends": [{}]
        });
        let mut document: Value = expected.clone();
        document["extends"] = json!({});
        let actual: Value = normalized_strict(document);
        assert_eq!(expected, actual);
    }

    /// The draft 4 keywords the document wrote are unknown ones; its own forms take the fields.
    #[test]
    fn adopting_moves_draft3_forms_into_the_fields_and_draft4_keywords_out() {
        let expected: JsonSchema = JsonSchema {
            all_of: Some(vec![Schema::from(JsonSchema::default())]),
            multiple_of: Some(serde_json::Number::from(2)),
            extensions: BTreeMap::from([
                ("allOf".to_string(), json!([{"title": "a"}])),
                ("multipleOf".to_string(), json!(3)),
                ("oneOf".to_string(), json!([{}])),
            ]),
            forms_of: Some(SpecVersion::Draft03),
            ..Default::default()
        };
        let mut actual: Schema = serde_json::from_value(json!({
            "allOf": [{"title": "a"}],
            "multipleOf": 3,
            "oneOf": [{}],
            "extends": [{}],
            "divisibleBy": 2
        }))
        .expect("the model reads the document");
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        adopt(&mut actual, draft3(&settings), &settings);
        assert_eq!(Schema::from(expected), actual);
    }

    #[test]
    fn adopting_twice_changes_nothing() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let mut expected: Schema = serde_json::from_value(json!({
            "allOf": [{}], "extends": [{"divisibleBy": 2}], "type": [{}]
        }))
        .expect("the model reads the document");
        adopt(&mut expected, draft3(&settings), &settings);
        let mut actual: Schema = expected.clone();
        adopt(&mut actual, draft3(&settings), &settings);
        assert_eq!(expected, actual);
    }

    /// A draft 4 keyword the document wrote goes; draft 3's own become draft 4's.
    #[test]
    fn reading_as_draft4_spells_the_forms_and_drops_the_undefined_keywords() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "allOf": [{"not": {"type": "string"}}],
            "properties": {"a": {"multipleOf": 2}}
        });
        let mut schema: JsonSchema = serde_json::from_value(json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "allOf": [{"type": "null"}],
            "minProperties": 3,
            "extends": {"disallow": "string", "not": {}},
            "properties": {"a": {"divisibleBy": 2, "multipleOf": 7}}
        }))
        .expect("the model reads the document");
        read_as_draft4(&mut schema).expect("the schema converts");
        let actual: Value = to_value_unchecked(&schema).expect("the schema writes");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_respelled_keyword_is_found_in_its_own_resource() {
        let expected: Vec<String> = vec![
            "/definitions/a~1b".to_string(),
            "/extends/0/items".to_string(),
            "/properties/r/properties/type".to_string(),
        ];
        let document: Value = json!({
            "definitions": {"a/b": {"$ref": "#/extends/0"}, "c": {"$ref": "#/divisibleBy"}},
            "extends": [{"items": {"$ref": "#/properties/r/not"}}],
            "not": {"$ref": "#/extends/0"},
            "properties": {
                "r": {
                    "id": "http://example.com/r",
                    "not": {},
                    "properties": {
                        "extends": {"$ref": "#/extends/0"},
                        "type": {"$ref": "#/not"}
                    }
                },
                "s": {"$ref": "#/properties/r/properties/type"}
            }
        });
        let actual: Vec<String> = refs_into_respelled(
            &document,
            Dialect::for_spec_version(SpecVersion::Draft03),
            &JsonSchemaSettings::default(),
        )
        .into_iter()
        .map(|at: JsonPointer| at.as_str().to_string())
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_required_joins_the_parent_required_array() {
        let expected: Value = json!({
            "properties": {"a": {"type": "string"}, "b": {}, "c": {"properties": {"d": {}}, "required": ["d"]}},
            "required": ["a", "c"]
        });
        let actual: Value = normalized(json!({
            "properties": {
                "a": {"type": "string", "required": true},
                "b": {"required": false},
                "c": {"required": true, "properties": {"d": {"required": true}}}
            }
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_required_merges_into_an_array_required() {
        let expected: Value = json!({"properties": {"a": {}, "b": {}}, "required": ["b", "a"]});
        let actual: Value = normalized(json!({
            "properties": {"a": {"required": true}, "b": {"required": true}},
            "required": ["b"]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_required_outside_a_property_is_dropped() {
        let expected: Value = json!({"items": {}});
        let actual: Value = normalized(json!({"required": true, "items": {"required": false}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_any_is_dropped_alone_or_in_a_union() {
        let expected: Value =
            json!({"properties": {"a": {}, "b": {}, "c": {"type": ["string", "null"]}}});
        let actual: Value = normalized(json!({
            "properties": {
                "a": {"type": "any"},
                "b": {"type": ["string", "any", {"minimum": 1}]},
                "c": {"type": ["string", "null"]}
            }
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_with_schemas_becomes_any_of() {
        let expected: Value = json!({
            "anyOf": [{"type": "integer"}, {"properties": {"a": {}}, "required": ["a"]}]
        });
        let actual: Value = normalized(json!({
            "type": ["integer", {"properties": {"a": {"required": true}}}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_with_schemas_beside_any_of_joins_all_of() {
        let expected: Value = json!({
            "anyOf": [{"type": "null"}],
            "allOf": [{"anyOf": [{"type": "string"}, {"minLength": 1}]}]
        });
        let actual: Value = normalized(json!({
            "anyOf": [{"type": "null"}],
            "type": ["string", {"minLength": 1}]
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn string_dependency_becomes_a_one_name_array() {
        let expected: Value = json!({"dependencies": {"a": ["b"], "c": ["d"], "e": {"required": ["f"], "properties": {"f": {}}}}});
        let actual: Value = normalized(json!({
            "dependencies": {"a": "b", "c": ["d"], "e": {"properties": {"f": {"required": true}}}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn extends_joins_all_of() {
        let expected: Value = json!([
            {"allOf": [{"minimum": 1}]},
            {"allOf": [{"type": "string"}, {"minLength": 1}, {"maxLength": 2}]}
        ]);
        let actual: Value = json!([
            normalized(json!({"extends": {"minimum": 1}})),
            normalized(
                json!({"allOf": [{"type": "string"}], "extends": [{"minLength": 1}, {"maxLength": 2}]})
            )
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn disallow_becomes_not() {
        let expected: Value = json!([
            {"not": {"type": "string"}},
            {"not": {"type": ["integer", "boolean"]}},
            {"not": {"anyOf": [{"type": "string"}, {"minimum": 3}]}},
            {"not": {}},
            {"not": {"minimum": 1}, "allOf": [{"not": {"type": "null"}}]}
        ]);
        let actual: Value = json!([
            normalized(json!({"disallow": "string"})),
            normalized(json!({"disallow": ["integer", "boolean"]})),
            normalized(json!({"disallow": ["string", {"minimum": 3}]})),
            normalized(json!({"disallow": "any"})),
            normalized(json!({"not": {"minimum": 1}, "disallow": "null"}))
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn divisible_by_becomes_multiple_of() {
        let expected: Value = json!([
            {"multipleOf": 2},
            {"multipleOf": 3, "allOf": [{"multipleOf": 2}]}
        ]);
        let actual: Value = json!([
            normalized(json!({"divisibleBy": 2})),
            normalized(json!({"multipleOf": 3, "divisibleBy": 2}))
        ]);
        assert_eq!(expected, actual);
    }

    /// A type name draft 3 does not define matches any value in `type` (§5.1) and none in
    /// `disallow`.
    #[test]
    fn unknown_type_names_match_all_in_type_and_nothing_in_disallow() {
        let expected: Value = json!([
            {},
            {},
            {},
            {"not": {"anyOf": [{"type": "string"}]}}
        ]);
        let actual: Value = json!([
            normalized(json!({"type": "some-unknown-type"})),
            normalized(json!({"type": ["string", "custom"]})),
            normalized(json!({"disallow": "custom"})),
            normalized(json!({"disallow": ["custom", "string"]}))
        ]);
        assert_eq!(expected, actual);
    }

    /// A value without its keyword's draft-3 shape stays, for the keyword value check.
    #[test]
    fn invalid_forms_are_left_as_written() {
        let document: Value = json!({
            "type": ["string", 7],
            "disallow": 5,
            "extends": [1],
            "divisibleBy": 0,
            "required": "a",
            "dependencies": {"a": 1}
        });
        let expected: Value = document.clone();
        let actual: Value = normalized(document);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_form_is_a_value_that_is_rewritten() {
        let values: Vec<Value> = vec![
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(-1),
            json!(2),
            json!("any"),
            json!("string"),
            json!("custom"),
            json!([]),
            json!(["string"]),
            json!(["string", "string"]),
            json!(["string", "any"]),
            json!(["string", "custom"]),
            json!(["string", 7]),
            json!([{}]),
            json!([{}, "null"]),
            json!([{}, true]),
            json!({}),
            json!({"a": "b"}),
            json!({"a": ["b"], "c": {}}),
            json!({"a": 1}),
        ];
        let mut expected: Vec<(Value, bool)> = Vec::new();
        let mut actual: Vec<(Value, bool)> = Vec::new();
        for lenient in [true, false] {
            let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
                .lenient_draft3_keywords(lenient)
                .build();
            let dialect: Dialect = draft3(&settings);
            for key in dialect.keywords().iter().map(|keyword| keyword.name) {
                for value in &values {
                    let document: Value = json!({ key: value });
                    let rewritten: bool = normalized_with(document.clone(), &settings) != document;
                    expected.push((document.clone(), rewritten));
                    actual.push((document, is_form(key, value, dialect)));
                }
            }
        }
        assert_eq!(expected, actual);
    }

    /// Draft 4 and an embedded draft-4 resource keep their own forms.
    #[test]
    fn other_drafts_are_untouched() {
        let draft4: Value = json!({"properties": {"a": {"required": true, "type": "any"}}});
        let embedded: Value = json!({
            "properties": {
                "a": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "id": "https://example.com/a.json",
                    "required": true,
                    "extends": {}
                }
            }
        });
        let expected: (Value, Value) = (draft4.clone(), embedded.clone());
        let mut actual_draft4: Value = draft4;
        normalize(
            &mut actual_draft4,
            Dialect::for_spec_version(SpecVersion::Draft04),
            &JsonSchemaSettings::default(),
        );
        let actual: (Value, Value) = (actual_draft4, normalized(embedded));
        assert_eq!(expected, actual);
    }
}
