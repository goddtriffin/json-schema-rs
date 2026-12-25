//! Draft 3's own keyword forms, rewritten once at parse time into the forms the model holds
//! (DESIGN.md, *Draft 3*). A schema object read in draft 3 ([`Dialect::draft3_forms`]) has:
//!
//! - `"required": true` on a property schema (draft-03 §5.7): the property's name joins the
//!   `required` array of the object that holds `properties`; `"required": false`, or a
//!   boolean anywhere else, is dropped;
//! - `"any"` in `type` (§5.1): `type` is dropped, since any value matches; a `type` array that
//!   holds schemas becomes an `anyOf` of one branch per entry (`{"type": name}` or the schema);
//! - a type name draft 3 does not define (§5.1 lets a validator allow any value for one): as
//!   `type`, any value matches; in `disallow`, no value does;
//! - a string `dependencies` value (§5.8): the one-name array it stands for;
//! - `extends` (§5.26): its schema, or each of its schemas, joins `allOf`;
//! - `disallow` (§5.25): `not` of what the same value would allow as `type`;
//! - `divisibleBy` (§5.24): `multipleOf`.
//!
//! A value that does not have its keyword's draft-3 shape is left as written, for the keyword
//! value check to report. When the keyword a form becomes is already in the object, the form
//! joins `allOf` as a schema of its own instead, so both apply.

use super::dialect::{Dialect, SubschemaPosition};
use super::json_schema::embedded_dialect;
use super::settings::JsonSchemaSettings;
use super::type_set::JsonType;
use crate::number;
use serde_json::{Map, Value, json};
use std::str::FromStr;

/// Whether some schema object of `root`, a document of `dialect`, is read in draft 3: the root,
/// or an embedded resource whose own `$schema` names draft 3. Iterative; reads only.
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
            let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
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

/// Rewrites the draft-3 forms of every schema object of `root` read in draft 3 (see the module
/// documentation). Each object is rewritten before its subschemas are visited, so a property
/// schema's boolean `required` is lifted into its parent before the property is reached, and
/// the schemas moved into `anyOf`, `allOf` or `not` are visited at their new place. Iterative.
pub(crate) fn normalize(root: &mut Value, dialect: Dialect, settings: &JsonSchemaSettings) {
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
            rewrite(map, dialect, settings);
        }
        for (key, child) in map.iter_mut() {
            let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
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

/// Whether [`normalize`] rewrites `value` under `key` in a schema object read in draft 3: a form
/// only draft 3 has, with that form's shape.
pub(crate) fn is_form(key: &str, value: &Value) -> bool {
    match key {
        "type" => matches!(
            classify(value, Unknown::MatchesAll),
            Types::Any | Types::Union(_)
        ),
        "required" => value.is_boolean(),
        "dependencies" => value
            .as_object()
            .is_some_and(|dependencies| dependencies.values().any(Value::is_string)),
        "extends" => match value {
            Value::Array(items) => items.iter().all(Value::is_object),
            value => value.is_object(),
        },
        "disallow" => !matches!(classify(value, Unknown::MatchesNothing), Types::Invalid),
        "divisibleBy" => value.as_number().is_some_and(number::is_positive),
        _ => false,
    }
}

/// Rewrites the draft-3 forms of one schema object.
fn rewrite(map: &mut Map<String, Value>, dialect: Dialect, settings: &JsonSchemaSettings) {
    lift_required(map, dialect, settings);
    if let Some(types) = map.get("type") {
        match classify(types, Unknown::MatchesAll) {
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
    if let Some(Value::Object(dependencies)) = map.get_mut("dependencies") {
        for value in dependencies.values_mut() {
            if let Value::String(name) = value {
                *value = Value::Array(vec![Value::String(std::mem::take(name))]);
            }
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
        let not: Option<Value> = match classify(disallow, Unknown::MatchesNothing) {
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
            if !own.draft3_forms() {
                continue;
            }
            if let Some(Value::Bool(required)) = property.get("required") {
                if *required {
                    lifted.push(name.clone());
                }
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

/// What a draft-3 `type` (or `disallow`) value allows.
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
    /// Not a draft-3 `type` value (a number, an empty array, ...).
    Invalid,
}

/// What a type name draft 3 does not define matches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unknown {
    /// Any value, as `"any"` (in `type`: §5.1 lets a validator allow any value).
    MatchesAll,
    /// No value (in `disallow`, so that an unknown name disallows nothing).
    MatchesNothing,
}

fn classify(value: &Value, unknown: Unknown) -> Types {
    let items: &[Value] = match value {
        Value::Array(items) => items,
        single => std::slice::from_ref(single),
    };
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

    fn normalized(document: Value) -> Value {
        let mut document: Value = document;
        normalize(
            &mut document,
            Dialect::for_spec_version(SpecVersion::Draft03),
            &JsonSchemaSettings::default(),
        );
        document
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
        for key in Dialect::for_spec_version(SpecVersion::Draft03)
            .keywords()
            .iter()
            .map(|keyword| keyword.name)
        {
            for value in &values {
                let document: Value = json!({ key: value });
                let rewritten: bool = normalized(document.clone()) != document;
                expected.push((document.clone(), rewritten));
                actual.push((document, is_form(key, value)));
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
