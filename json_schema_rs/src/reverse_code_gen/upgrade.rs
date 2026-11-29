//! Reads a hand-written standalone schema in the draft its own `$schema` names.
//!
//! The model is 2020-12, and a standalone schema loses its `$schema` when it is inlined (see
//! [`super::SchemaGenerator::inline_subschema`]). Left in its own draft's shape, its keywords
//! would be read again in 2020-12 (or, through the converter, in the target's draft): an array
//! `items` of draft 7 would become a 2020-12 `items` that holds one schema, and a 2019-09
//! `$dynamicAnchor` (not a keyword there) would become a live anchor. So before it is inlined,
//! such a schema is rewritten into the 2020-12 schema that accepts the same instances:
//!
//! - a keyword its own draft does not define, but another draft does, is dropped: it is an
//!   unknown keyword there, so it never changes a verdict (`$defs` is kept, since refs may
//!   point into it as into `definitions`);
//! - in a draft that ignores the siblings of `$ref` (4, 6 and 7), every sibling of a `$ref`
//!   that 2020-12 defines is dropped, except `definitions` and `$defs`;
//! - an array `items` becomes `prefixItems` and its `additionalItems` becomes `items`; an
//!   `additionalItems` beside a single `items` (or none) has no effect and is dropped;
//! - in draft 4, a string `id` becomes `$id` (a `$id` beside it is not a keyword there).
//!
//! Every same-document ref (fragment-only or empty) to a moved location is rewritten to its
//! new place, against its own schema resource (a nested `$id` starts one). A ref into a
//! dropped location has nowhere to point, so it is a
//! [`ReverseCodeGenError::UnrepresentableKeyword`]. A ref with a URI part is left as written.
//!
//! A subschema with a `$schema` of its own is left as written, and nothing inside it is read
//! here: it follows the rules of embedded resources. The draft-level
//! rules that are not keywords (draft-4 integers, asserted `format` and content keywords) are
//! not converted, as the converter does not convert them either.

use super::error::ReverseCodeGenError;
use super::settings::TargetDialect;
use super::{REFERENCE_KEYWORDS, escape_pointer_token, resource_uri, same_document_pointer};
use crate::json_pointer::pointer_to_fragment;
use crate::json_schema::{Dialect, JsonSchema, RefSiblings, SpecVersion, SubschemaPosition};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Where a location of the standalone schema went.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Moved {
    /// To this JSON Pointer, relative to the same schema resource.
    To(String),
    /// Nowhere: its keyword was dropped.
    Dropped,
}

/// The old and new place of every location in one schema resource of the standalone.
type Unit = BTreeMap<String, Moved>;

/// One schema object still to read: the object, its JSON Pointer before and after (relative to
/// its schema resource), its JSON Pointer after (relative to the standalone), and the index of
/// its schema resource.
type Pending<'a> = (&'a mut Value, String, String, String, usize);

/// Rewrites `schema` into the 2020-12 shape that reads as its own `$schema` says, and drops that
/// `$schema`, when it names a draft this crate knows and `schema` is not a schema resource (a
/// resource keeps its `$schema` and is embedded whole). Otherwise `schema` is left as it is.
///
/// Returns an [`ReverseCodeGenError::UnrepresentableKeyword`] for each ref into a dropped
/// location, its pointer relative to `schema`, written for `target`.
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
    if dialect.id_keyword() == "id"
        && let Some(Value::String(id)) = schema.extensions.remove("id")
    {
        schema.id = Some(id);
    }
    if resource_uri::is_resource(schema) {
        return Vec::new();
    }
    let mut value: Value = match serde_json::to_value(&*schema) {
        Ok(value) => value,
        Err(error) => return vec![invalid_schema(schema, &error)],
    };
    if let Value::Object(object) = &mut value {
        object.remove("$schema");
    }
    let units: BTreeMap<String, Unit> = convert(&mut value, dialect);
    let mut errors: Vec<ReverseCodeGenError> = rewrite_refs(&mut value, &units, target);
    match serde_json::from_value::<JsonSchema>(value) {
        Ok(converted) => {
            *schema = JsonSchema {
                dialect_settings: schema.dialect_settings,
                ..converted
            };
        }
        Err(error) => errors.push(invalid_schema(schema, &error)),
    }
    errors
}

/// The error for a standalone `schema` that does not convert into the model.
fn invalid_schema(schema: &JsonSchema, error: &serde_json::Error) -> ReverseCodeGenError {
    ReverseCodeGenError::InvalidSchema {
        json: serde_json::to_string(schema).unwrap_or_default(),
        reason: error.to_string(),
    }
}

/// Converts every schema object of `root` read as `dialect`, and returns each schema resource
/// (by its JSON Pointer from `root`, after) with where its locations went.
fn convert(root: &mut Value, dialect: Dialect) -> BTreeMap<String, Unit> {
    let model: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    let mut units: Vec<(String, Unit)> = vec![(String::new(), Unit::new())];
    let mut stack: Vec<Pending<'_>> = vec![(root, String::new(), String::new(), String::new(), 0)];
    let mut is_root: bool = true;
    while let Some((node, old, new, absolute, unit)) = stack.pop() {
        let root_node: bool = std::mem::take(&mut is_root);
        let Value::Object(object) = node else {
            units[unit].1.insert(old, Moved::To(new));
            continue;
        };
        // A subschema with its own `$schema` is read by the rules of embedded resources, not
        // converted here.
        if !root_node && object.contains_key("$schema") {
            units[unit].1.insert(old, Moved::To(new));
            continue;
        }
        let (unit, old, new): (usize, String, String) =
            if !root_node && starts_resource(object, dialect) {
                units[unit].1.insert(old, Moved::To(new));
                units.push((absolute.clone(), Unit::new()));
                (units.len() - 1, String::new(), String::new())
            } else {
                (unit, old, new)
            };
        let renamed: BTreeMap<String, Option<String>> = convert_object(object, dialect, model);
        let moves: &mut Unit = &mut units[unit].1;
        moves.insert(old.clone(), Moved::To(new.clone()));
        for (key, renamed_to) in &renamed {
            let location: Moved = renamed_to.as_ref().map_or(Moved::Dropped, |to: &String| {
                Moved::To(format!("{new}/{}", escape_pointer_token(to)))
            });
            moves.insert(format!("{old}/{}", escape_pointer_token(key)), location);
        }
        let original: BTreeMap<&str, &str> = renamed
            .iter()
            .filter_map(|(from, to)| Some((to.as_deref()?, from.as_str())))
            .collect();
        for (key, child) in object.iter_mut() {
            let Some(position) = model.keyword(key).and_then(|k| k.subschemas) else {
                continue;
            };
            let old_key: &str = original.get(key.as_str()).copied().unwrap_or(key);
            let token: String = escape_pointer_token(key);
            let old: String = format!("{old}/{}", escape_pointer_token(old_key));
            let new: String = format!("{new}/{token}");
            let absolute: String = format!("{absolute}/{token}");
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    for (index, item) in items.iter_mut().enumerate() {
                        stack.push((
                            item,
                            format!("{old}/{index}"),
                            format!("{new}/{index}"),
                            format!("{absolute}/{index}"),
                            unit,
                        ));
                    }
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    for (name, entry) in entries.iter_mut() {
                        let name: String = escape_pointer_token(name);
                        stack.push((
                            entry,
                            format!("{old}/{name}"),
                            format!("{new}/{name}"),
                            format!("{absolute}/{name}"),
                            unit,
                        ));
                    }
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push((child, old, new, absolute, unit));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
    units.into_iter().collect()
}

/// Whether `object`, read as `dialect`, starts a schema resource of its own. In draft 4 that is
/// its `id`, or the `$id` parsing normalised it to.
fn starts_resource(object: &Map<String, Value>, dialect: Dialect) -> bool {
    let keywords: &[&str] = if dialect.id_keyword() == "id" {
        &["id", "$id"]
    } else {
        &["$id"]
    };
    keywords.iter().any(|keyword: &&str| {
        object
            .get(*keyword)
            .and_then(Value::as_str)
            .is_some_and(resource_uri::starts_resource)
    })
}

/// Rewrites the keywords of the schema object `object`, read as `dialect`, into the 2020-12
/// (`model`) keywords that read the same, and returns each keyword it renamed (to its new name)
/// or dropped (to `None`).
fn convert_object(
    object: &mut Map<String, Value>,
    dialect: Dialect,
    model: Dialect,
) -> BTreeMap<String, Option<String>> {
    let mut renamed: BTreeMap<String, Option<String>> = BTreeMap::new();
    let legacy_id: bool = dialect.id_keyword() == "id";
    if legacy_id && object.get("id").is_some_and(Value::is_string) {
        // `$id` is not a keyword in draft 4: the `id` beside it is the identifier.
        if object.remove("$id").is_some() {
            renamed.insert("$id".to_string(), None);
        }
        if let Some(id) = object.remove("id") {
            object.insert("$id".to_string(), id);
            renamed.insert("id".to_string(), Some("$id".to_string()));
        }
    }
    let ignores_ref_siblings: bool =
        dialect.ref_siblings == RefSiblings::Ignored && object.contains_key("$ref");
    let dropped: Vec<String> = object
        .keys()
        .filter(|key: &&String| {
            let key: &str = key.as_str();
            let unknown_here: bool = Dialect::is_standard_keyword(key)
                && dialect.keyword(key).is_none()
                && key != "$defs"
                && !(legacy_id && key == "$id");
            let ignored_beside_ref: bool = ignores_ref_siblings
                && model.keyword(key).is_some()
                && !["$ref", "definitions", "$defs"].contains(&key);
            unknown_here || ignored_beside_ref
        })
        .cloned()
        .collect();
    for key in dropped {
        object.remove(&key);
        let original: String = if legacy_id && key == "$id" && renamed.contains_key("id") {
            "id".to_string()
        } else {
            key
        };
        renamed.insert(original, None);
    }
    if object.get("items").is_some_and(Value::is_array) {
        if let Some(items) = object.remove("items") {
            object.insert("prefixItems".to_string(), items);
            renamed.insert("items".to_string(), Some("prefixItems".to_string()));
        }
        if let Some(additional) = object.remove("additionalItems") {
            object.insert("items".to_string(), additional);
            renamed.insert("additionalItems".to_string(), Some("items".to_string()));
        }
    } else if object.remove("additionalItems").is_some() {
        renamed.insert("additionalItems".to_string(), None);
    }
    renamed
}

/// Rewrites every same-document ref in `root` (converted by [`convert`] into `units`) that
/// points to a moved location, and returns an error for each that points to a dropped one.
fn rewrite_refs(
    root: &mut Value,
    units: &BTreeMap<String, Unit>,
    target: TargetDialect,
) -> Vec<ReverseCodeGenError> {
    let model: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    let mut errors: Vec<ReverseCodeGenError> = Vec::new();
    let mut stack: Vec<(&mut Value, String, &Unit)> = vec![(root, String::new(), &units[""])];
    let mut is_root: bool = true;
    while let Some((node, absolute, unit)) = stack.pop() {
        let root_node: bool = std::mem::take(&mut is_root);
        let Value::Object(object) = node else {
            continue;
        };
        if !root_node && object.contains_key("$schema") {
            continue;
        }
        let unit: &Unit = match units.get(&absolute) {
            Some(own) if !root_node => own,
            _ => unit,
        };
        for keyword in REFERENCE_KEYWORDS {
            let Some(Value::String(reference)) = object.get_mut(keyword) else {
                continue;
            };
            let Some(pointer) = same_document_pointer(reference) else {
                continue;
            };
            match moved_to(unit, &pointer) {
                Some(Moved::Dropped) => errors.push(ReverseCodeGenError::UnrepresentableKeyword {
                    dialect: target,
                    keyword: keyword.to_string(),
                    pointer: absolute.clone(),
                }),
                Some(Moved::To(moved)) if moved != pointer => {
                    *reference = format!("#{}", pointer_to_fragment(&moved));
                }
                Some(Moved::To(_)) | None => {}
            }
        }
        for (key, child) in object.iter_mut() {
            let Some(position) = model.keyword(key).and_then(|k| k.subschemas) else {
                continue;
            };
            let absolute: String = format!("{absolute}/{}", escape_pointer_token(key));
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    stack.extend(
                        items
                            .iter_mut()
                            .enumerate()
                            .map(|(index, item)| (item, format!("{absolute}/{index}"), unit)),
                    );
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    stack.extend(entries.iter_mut().map(|(name, entry)| {
                        (
                            entry,
                            format!("{absolute}/{}", escape_pointer_token(name)),
                            unit,
                        )
                    }));
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push((child, absolute, unit));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
    errors
}

/// Where the JSON Pointer `pointer` (old, relative to `unit`'s resource) went: the deepest
/// recorded location that holds it decides. `None` when nothing holds it (never for a unit
/// [`convert`] built, which records its root).
fn moved_to(unit: &Unit, pointer: &str) -> Option<Moved> {
    let mut holder: &str = pointer;
    loop {
        if let Some(location) = unit.get(holder) {
            let rest: &str = &pointer[holder.len()..];
            return Some(match location {
                Moved::To(new) => Moved::To(format!("{new}{rest}")),
                Moved::Dropped => Moved::Dropped,
            });
        }
        holder = &holder[..holder.rfind('/')?];
    }
}

#[cfg(test)]
mod tests {
    use crate::json_schema::{JsonSchema, JsonType, Schema};
    use crate::reverse_code_gen::{
        GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator,
        TargetDialect,
    };
    use serde_json::{Value, json};

    const DRAFT_04: &str = "http://json-schema.org/draft-04/schema#";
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

    /// `standalone` (parsed as a document) inlined as the root property `s` of an object
    /// schema written for `target`.
    fn generated(
        target: TargetDialect,
        standalone: &Value,
    ) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
        let parsed: Schema = Schema::try_from(standalone.to_string().as_str()).expect("a schema");
        let Some(parsed) = parsed.as_object() else {
            unreachable!("an object schema");
        };
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(target),
            ..ReverseCodeGenSettings::default()
        });
        let inlined: JsonSchema = generator.inline_subschema(parsed.clone());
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
                "properties": {"s": {"items": [{"type": "integer"}], "additionalItems": false}}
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
        let expected: Vec<Option<Value>> = vec![Some(json!({"type": "integer"})); 5];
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
    fn a_ref_into_a_dropped_keyword_is_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft202012,
                keyword: "$ref".to_string(),
                pointer: "/properties/x".to_string(),
            }]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft202012,
            &json!({
                "$schema": DRAFT_07,
                "prefixItems": [{"type": "integer"}],
                "properties": {"x": {"$ref": "#/prefixItems/0"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_an_additional_items_without_a_tuple_is_unrepresentable() {
        let expected: Result<Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: "$ref".to_string(),
                pointer: "/properties/x".to_string(),
            }]);
        let actual: Result<Value, Vec<ReverseCodeGenError>> = document(
            TargetDialect::Draft07,
            &json!({
                "$schema": DRAFT_07,
                "additionalItems": {"type": "string"},
                "properties": {"x": {"$ref": "#/additionalItems"}}
            }),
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
    fn a_draft_04_id_read_by_serde_makes_the_standalone_a_resource() {
        let standalone: JsonSchema = serde_json::from_value(json!({
            "$schema": DRAFT_04,
            "id": "https://example.com/s.json",
            "type": "integer"
        }))
        .expect("a schema");
        let expected: JsonSchema = JsonSchema {
            schema: Some(DRAFT_04.to_string()),
            id: Some("https://example.com/s.json".to_string()),
            type_: Some(JsonType::Integer.into()),
            ..JsonSchema::default()
        };
        let actual: JsonSchema = SchemaGenerator::default().inline_subschema(standalone);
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
}
