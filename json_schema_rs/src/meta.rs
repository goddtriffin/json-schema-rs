//! Checking a schema document against its draft's metaschema.
//!
//! The metaschema of each draft is embedded and compiled once, on first use.
//! [`JsonSchemaSettings::metaschema_check`](crate::JsonSchemaSettings::metaschema_check) runs the
//! same check while parsing.
//!
//! # Example
//!
//! ```
//! use json_schema_rs::meta;
//! use serde_json::json;
//!
//! assert!(meta::is_valid(&json!({"type": "string", "minLength": 1})));
//! // The 2020-12 metaschema requires the items of `required` to be unique.
//! let errors = meta::validate(&json!({"required": ["a", "a"]})).unwrap_err();
//! assert_eq!("/required: array has duplicate items (value: \"a\")", errors[0].to_string());
//! ```

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::json_pointer::JsonPointer;
use crate::json_schema::dialect::{Dialect, SubschemaPosition};
use crate::json_schema::json_schema::embedded_dialect;
use crate::json_schema::registry::METASCHEMAS;
use crate::json_schema::{JsonSchemaSettings, Registry, Schema, SpecVersion};
use crate::number::first_duplicate;
use crate::validator::{
    CompiledSchema, ValidationError, ValidationErrorKind, ValidationErrorParts, ValidationResult,
    push_display_value,
};

/// Validates `schema` against the metaschema of the draft its `$schema` names, or of Draft
/// 2020-12 when `$schema` is absent or names none of them. An embedded schema resource whose own
/// `$schema` names another draft (2020-12 core §8.1.1) is validated against that draft's metaschema
/// instead. Every failure is listed; its instance location points into `schema`.
///
/// # Errors
///
/// One [`ValidationError`](crate::ValidationError) per way `schema` does not conform.
pub fn validate(schema: &Value) -> ValidationResult {
    validate_resources(
        schema,
        Dialect::for_spec_version(draft_of(schema)),
        true,
        &JsonSchemaSettings::default(),
    )
}

/// Whether `schema` conforms to its draft's metaschema (see [`validate`]), stopping at the first
/// failure.
#[must_use]
pub fn is_valid(schema: &Value) -> bool {
    resources(
        schema,
        Dialect::for_spec_version(draft_of(schema)),
        true,
        &JsonSchemaSettings::default(),
    )
    .iter()
    .all(|resource| metaschema(resource.version).is_valid(resource.value.as_ref()))
}

/// Validates `document`, read in `dialect` with `settings`, against the metaschema of each of
/// its schema resources' own draft (see [`resources`]); `check_root` `false` leaves the root
/// resource unchecked, but not the resources of other drafts it embeds. Every failure is
/// listed, its instance location pointing into `document`.
pub(crate) fn validate_resources(
    document: &Value,
    dialect: Dialect,
    check_root: bool,
    settings: &JsonSchemaSettings,
) -> ValidationResult {
    let mut errors: Vec<ValidationError> = Vec::new();
    for resource in resources(document, dialect, check_root, settings) {
        if let Err(found) = metaschema(resource.version).validate(resource.value.as_ref()) {
            errors.extend(found.into_iter().map(|error: ValidationError| {
                let error: ValidationError = resource.quoting_the_document(error);
                if resource.at.is_empty() {
                    return error;
                }
                let location: JsonPointer = JsonPointer::from_segments(
                    resource
                        .at
                        .segments()
                        .chain(error.instance_location().segments()),
                );
                error.with_instance_location(location)
            }));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// One part of a document checked against one metaschema.
struct CheckedResource<'a> {
    /// Where the part is in the document.
    at: JsonPointer,
    /// The part as the document has it.
    written: &'a Value,
    /// The part as checked: `written` itself, or a copy with a placeholder for each embedded
    /// resource of another metaschema (see [`with_placeholders`]).
    value: Cow<'a, Value>,
    /// The draft whose metaschema checks it.
    version: SpecVersion,
}

impl CheckedResource<'_> {
    /// `error`, found in `value`, with the document's own text where it quotes a placeholder. Only
    /// `uniqueItems` quotes a value that may hold schemas, and it finds the same duplicates in
    /// `written`, as placeholders are equal exactly when their resources are.
    fn quoting_the_document(&self, error: ValidationError) -> ValidationError {
        if matches!(self.value, Cow::Borrowed(_))
            || !matches!(
                error.kind(),
                ValidationErrorKind::DuplicateArrayItems { .. }
            )
        {
            return error;
        }
        let Some(duplicate) = self
            .written
            .pointer(error.instance_location().as_str())
            .and_then(Value::as_array)
            .and_then(|items| first_duplicate(items))
        else {
            return error;
        };
        let mut duplicate_value: String = String::new();
        push_display_value(duplicate, &mut duplicate_value);
        let parts: ValidationErrorParts = error.into_parts();
        let error: ValidationError = ValidationError::new(
            ValidationErrorKind::DuplicateArrayItems { duplicate_value },
            parts.instance_location,
            parts.keyword_location,
        );
        match parts.absolute_keyword_location {
            Some(uri) => error.with_absolute_keyword_location(uri),
            None => error,
        }
    }
}

/// The parts of `document`, read in `dialect` with `settings`, to check, each against its own
/// draft's metaschema, in walk order: the root resource (when `check_root`), then each embedded
/// schema resource whose `$schema` names a draft with another metaschema ([`embedded_dialect`]),
/// breadth first. Each part holds placeholders for the resources of other metaschemas it embeds
/// ([`with_placeholders`]), so each resource is checked once, by its own draft's rules; the
/// resource of the same metaschema stays part of the enclosing one. A document with no `$schema`
/// below its root is one part, not copied. Iterative.
fn resources<'a>(
    document: &'a Value,
    dialect: Dialect,
    check_root: bool,
    settings: &JsonSchemaSettings,
) -> Vec<CheckedResource<'a>> {
    if !has_nested_schema_key(document) {
        return if check_root {
            vec![CheckedResource {
                at: JsonPointer::root(),
                written: document,
                value: Cow::Borrowed(document),
                version: dialect.spec_version,
            }]
        } else {
            Vec::new()
        };
    }
    let mut checked: Vec<CheckedResource<'a>> = Vec::new();
    let mut pending: Vec<(JsonPointer, &'a Value, Dialect, bool)> =
        vec![(JsonPointer::root(), document, dialect, check_root)];
    let mut next: usize = 0;
    while let Some((at, value, dialect, check)) = pending.get(next).cloned() {
        next += 1;
        let others: Vec<(JsonPointer, &'a Value, Dialect)> =
            other_metaschema_resources(value, dialect, settings);
        if check {
            checked.push(CheckedResource {
                at: at.clone(),
                written: value,
                value: if others.is_empty() {
                    Cow::Borrowed(value)
                } else {
                    Cow::Owned(with_placeholders(value, &others))
                },
                version: dialect.spec_version,
            });
        }
        pending.extend(others.into_iter().map(|(inner, value, dialect)| {
            let at: JsonPointer = JsonPointer::from_segments(at.segments().chain(inner.segments()));
            (at, value, dialect, true)
        }));
    }
    checked
}

/// A copy of `resource` with each of `others`, the resources of other metaschemas it embeds, under
/// a key that no metaschema knows, in an object of its own. Every metaschema accepts such an object
/// wherever a schema may stand, and looks no further into it. Drafts 2 and 3 want the schemas of a
/// `type` or `disallow` distinct: as `resource` has the key nowhere, a placeholder equals no schema
/// written there, and another placeholder only when their resources are equal.
fn with_placeholders(resource: &Value, others: &[(JsonPointer, &Value, Dialect)]) -> Value {
    let key: String = unused_key(resource);
    let mut copy: Value = resource.clone();
    for (at, _, _) in others {
        if let Some(slot) = copy.pointer_mut(at.as_str()) {
            let other: Value = slot.take();
            *slot = Value::Object(Map::from_iter([(key.clone(), other)]));
        }
    }
    copy
}

/// The lowest number that, as text, is the key of no object in `root`. Iterative.
fn unused_key(root: &Value) -> String {
    let mut keys: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&Value> = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                keys.extend(map.keys().map(String::as_str));
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    (0..=keys.len())
        .map(|number: usize| number.to_string())
        .find(|key: &String| !keys.contains(key.as_str()))
        .expect("one more number is tried than there are keys")
}

/// The embedded schema resources directly in `resource` (a resource of `dialect`, not inside
/// another one of them) whose draft has another metaschema than `dialect`'s, each with its
/// pointer within `resource` and its dialect. Resources of the same metaschema are walked
/// through, in their own dialect. Iterative.
fn other_metaschema_resources<'a>(
    resource: &'a Value,
    dialect: Dialect,
    settings: &JsonSchemaSettings,
) -> Vec<(JsonPointer, &'a Value, Dialect)> {
    let own: usize = metaschema_slot(dialect.spec_version);
    let mut found: Vec<(JsonPointer, &'a Value, Dialect)> = Vec::new();
    let mut stack: Vec<(JsonPointer, &'a Value, Dialect)> =
        vec![(JsonPointer::root(), resource, dialect)];
    while let Some((at, node, parent)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let dialect: Dialect = if at.is_empty() {
            parent
        } else {
            match embedded_dialect(map, parent, settings) {
                Some(embedded) if metaschema_slot(embedded.spec_version) != own => {
                    found.push((at, node, embedded));
                    continue;
                }
                Some(embedded) => embedded,
                None => parent,
            }
        };
        let mut children: Vec<(JsonPointer, &'a Value)> = Vec::new();
        for (key, child) in map {
            let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
                continue;
            };
            let keyword_at: JsonPointer = at.push(key);
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    for (index, item) in items.iter().enumerate() {
                        children.push((keyword_at.push(&index.to_string()), item));
                    }
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    for (name, entry) in entries {
                        children.push((keyword_at.push(name), entry));
                    }
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    children.push((keyword_at, child));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
        // Reversed so the stack visits subschemas in map order.
        stack.extend(
            children
                .into_iter()
                .rev()
                .map(|(at, child)| (at, child, dialect)),
        );
    }
    found
}

/// Whether any object below `root`, at any position, has a `$schema` key: the cheap screen
/// before [`other_metaschema_resources`]' keyword-guided walk, so a document of one draft pays
/// one lookup per object. Iterative.
fn has_nested_schema_key(root: &Value) -> bool {
    let mut stack: Vec<&Value> = match root {
        Value::Object(map) => map.values().collect(),
        Value::Array(items) => items.iter().collect(),
        _ => return false,
    };
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                if map.contains_key("$schema") {
                    return true;
                }
                stack.extend(map.values().filter(|v| v.is_object() || v.is_array()));
            }
            Value::Array(items) => {
                stack.extend(items.iter().filter(|v| v.is_object() || v.is_array()));
            }
            _ => {}
        }
    }
    false
}

/// The draft whose metaschema checks `schema`.
fn draft_of(schema: &Value) -> SpecVersion {
    schema
        .get("$schema")
        .and_then(Value::as_str)
        .and_then(SpecVersion::from_schema_uri)
        .unwrap_or(SpecVersion::Draft202012)
}

/// How many metaschemas [`metaschema`] compiles.
const METASCHEMA_COUNT: usize = 10;

/// Which compiled metaschema checks a schema of `version`. Draft 5, a revision without a metaschema,
/// reads draft 4's document by its own rule for integers, so it has its own.
fn metaschema_slot(version: SpecVersion) -> usize {
    match version {
        SpecVersion::Draft00 => 0,
        SpecVersion::Draft01 => 1,
        SpecVersion::Draft02 => 2,
        SpecVersion::Draft03 => 3,
        SpecVersion::Draft04 => 4,
        SpecVersion::Draft05 => 5,
        SpecVersion::Draft06 => 6,
        SpecVersion::Draft07 => 7,
        SpecVersion::Draft201909 => 8,
        SpecVersion::Draft202012 => 9,
    }
}

/// The compiled metaschema of `version`.
pub(crate) fn metaschema(version: SpecVersion) -> &'static CompiledSchema {
    static COMPILED: [OnceLock<CompiledSchema>; METASCHEMA_COUNT] =
        [const { OnceLock::new() }; METASCHEMA_COUNT];
    COMPILED[metaschema_slot(version)].get_or_init(|| compile(version))
}

/// The URI of the embedded metaschema [`metaschema`] gives for `version` (draft 4's for draft
/// 5). Drafts 0 to 2 have a `hyper-schema` too, which only adds keywords that are not for
/// validation, `$ref` among them: `schema` lets them be.
fn metaschema_uri(version: SpecVersion) -> &'static str {
    match version {
        SpecVersion::Draft00 => "http://json-schema.org/draft-00/schema",
        SpecVersion::Draft01 => "http://json-schema.org/draft-01/schema",
        SpecVersion::Draft02 => "http://json-schema.org/draft-02/schema",
        SpecVersion::Draft03 => "http://json-schema.org/draft-03/schema",
        SpecVersion::Draft04 | SpecVersion::Draft05 => "http://json-schema.org/draft-04/schema",
        SpecVersion::Draft06 => "http://json-schema.org/draft-06/schema",
        SpecVersion::Draft07 => "http://json-schema.org/draft-07/schema",
        SpecVersion::Draft201909 => "https://json-schema.org/draft/2019-09/schema",
        SpecVersion::Draft202012 => "https://json-schema.org/draft/2020-12/schema",
    }
}

/// Compiles the embedded metaschema for `version`, with the integers of `version`: draft 4's
/// document asks for integers, and `2.0` is one in draft 5. The embedded documents are fixed, so a
/// failure is a bug in this library.
///
/// Draft 3's gives `id` and `$ref` the format `uri`, which a relative reference is not, though the
/// draft lets both be relative (§5.27, §5.28) and the metaschema itself writes `{"$ref": "#"}`. So
/// that format is not asked of them; every other draft's document compiles as published.
fn compile(version: SpecVersion) -> CompiledSchema {
    let uri: &str = metaschema_uri(version);
    let text: &str = METASCHEMAS
        .iter()
        .find(|(known, _)| *known == uri)
        .map(|(_, text)| *text)
        .expect("every draft's metaschema is embedded");
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .integer_semantics(Dialect::for_spec_version(version).integer_semantics)
        .build();
    let mut document: Value = serde_json::from_str(text).expect("the embedded metaschema is JSON");
    if version == SpecVersion::Draft03 {
        for keyword in ["id", "$ref"] {
            if let Some(rules) = document["properties"][keyword].as_object_mut() {
                rules.remove("format");
            }
        }
    }
    let schema: Schema =
        Schema::new_from_serde_value(&document, &settings).expect("the embedded metaschema parses");
    let registry: Registry<'_> = Registry::new(&schema).expect("the embedded metaschema resolves");
    CompiledSchema::new(&registry).expect("the embedded metaschema compiles")
}

#[cfg(test)]
mod tests {
    use super::{is_valid, validate};
    use crate::json_schema::registry::METASCHEMAS;
    use crate::validator::{ValidationError, ValidationResult};
    use serde_json::{Value, json};

    #[test]
    fn every_embedded_metaschema_conforms_to_its_own_draft() {
        let expected: Vec<(&str, bool)> = METASCHEMAS.iter().map(|(uri, _)| (*uri, true)).collect();
        let actual: Vec<(&str, bool)> = METASCHEMAS
            .iter()
            .map(|(uri, text)| {
                let document: Value = serde_json::from_str(text).expect("embedded JSON");
                (*uri, validate(&document).is_ok())
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_gives_every_error_with_its_metaschema_location() {
        let expected: Result<(), Vec<(String, String, Option<String>)>> = Err(vec![(
            "/minLength".to_string(),
            "/allOf/3/$ref/properties/minLength/$ref/$ref/minimum".to_string(),
            Some(
                "https://json-schema.org/draft/2020-12/meta/validation#/$defs/nonNegativeInteger/minimum"
                    .to_string(),
            ),
        )]);
        let actual: Result<(), Vec<(String, String, Option<String>)>> =
            validate(&json!({"minLength": -1})).map_err(|errors| {
                errors
                    .iter()
                    .map(|e: &ValidationError| {
                        (
                            e.instance_location().to_string(),
                            e.keyword_location().to_string(),
                            e.absolute_keyword_location().map(str::to_string),
                        )
                    })
                    .collect()
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uses_the_draft_schema_names() {
        let expected: bool = false;
        let actual: bool = validate(&json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "required": []
        }))
        .is_ok();
        assert_eq!(expected, actual);
    }

    /// A `$schema` with or without its empty fragment picks the same metaschema; any other
    /// spelling falls back to 2020-12's. Draft 4 allows a boolean `exclusiveMinimum` and needs a
    /// non-empty `required`; drafts 6 to 2019-09 allow an array `items`, which 2020-12 does not.
    #[test]
    fn validate_reads_the_schema_uri_with_or_without_its_empty_fragment() {
        let cases: [(&str, Value); 9] = [
            (
                "http://json-schema.org/draft-04/schema",
                json!({"required": []}),
            ),
            (
                "http://json-schema.org/draft-04/schema",
                json!({"minimum": 1, "exclusiveMinimum": true}),
            ),
            (
                "http://json-schema.org/draft-06/schema",
                json!({"items": [{}]}),
            ),
            (
                "http://json-schema.org/draft-07/schema",
                json!({"items": [{}]}),
            ),
            (
                "http://json-schema.org/draft-07/schema#",
                json!({"items": [{}]}),
            ),
            (
                "https://json-schema.org/draft/2019-09/schema#",
                json!({"items": [{}]}),
            ),
            (
                "https://json-schema.org/draft/2020-12/schema#",
                json!({"items": [{}]}),
            ),
            (
                "https://json-schema.org/draft-07/schema#",
                json!({"items": [{}]}),
            ),
            (
                "http://json-schema.org/draft-07/schema/",
                json!({"items": [{}]}),
            ),
        ];
        let expected: Vec<bool> = vec![false, true, true, true, true, true, false, false, false];
        let actual: Vec<bool> = cases
            .iter()
            .map(|(uri, body)| {
                let mut schema: Value = body.clone();
                schema["$schema"] = json!(uri);
                is_valid(&schema)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Draft 5 has draft 4's metaschema and integers by value. Each embedded resource follows its
    /// own draft.
    #[test]
    fn validate_takes_a_whole_number_as_a_count_in_draft_5_only() {
        let schema = |draft: &str, inner: &str| -> Value {
            let uri = |draft: &str| format!("http://json-schema.org/{draft}/schema#");
            json!({
                "$schema": uri(draft),
                "minLength": if draft == "draft-05" { json!(2.0) } else { json!(2) },
                "properties": {"a": {
                    "$schema": uri(inner),
                    "id": "http://example.com/a",
                    "maxLength": 3.0
                }}
            })
        };
        let integer: &str = "/properties/a/maxLength: expected integer, got number";
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Ok(()),
            Err(vec![integer.to_string()]),
            Ok(()),
            Err(vec![integer.to_string()]),
        ];
        let actual: Vec<Result<(), Vec<String>>> = [
            schema("draft-05", "draft-05"),
            schema("draft-05", "draft-04"),
            schema("draft-04", "draft-05"),
            schema("draft-04", "draft-04"),
        ]
        .iter()
        .map(|schema: &Value| {
            validate(schema)
                .map_err(|errors| errors.iter().map(ValidationError::to_string).collect())
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uses_2020_12_without_schema() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate(&json!({"required": []}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uses_2020_12_for_an_unrecognised_schema() {
        let expected: bool = false;
        let actual: bool = validate(&json!({
            "$schema": "https://example.com/custom",
            "required": ["a", "a"]
        }))
        .is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_lets_a_draft3_id_and_ref_be_relative() {
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Ok(()),
            Ok(()),
            Ok(()),
            Err(vec!["/$ref: expected string, got number".to_string()]),
        ];
        let actual: Vec<Result<(), Vec<String>>> = [
            json!({"$ref": "#/properties/a"}),
            json!({"id": "a.json", "items": {"$ref": "b.json#/items"}}),
            json!({"id": "http://example.com/a", "extends": {"$ref": "#"}}),
            json!({"$ref": 1}),
        ]
        .into_iter()
        .map(|mut schema: Value| {
            schema["$schema"] = json!("http://json-schema.org/draft-03/schema#");
            validate(&schema).map_err(|errors| errors.iter().map(ToString::to_string).collect())
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_a_draft3_schema_against_its_own_metaschema() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "/properties/a/required: expected boolean, got array".to_string(),
        ]);
        let actual: Result<(), Vec<String>> = validate(&json!({
            "$schema": "http://json-schema.org/draft-03/schema#",
            "properties": {"a": {"required": []}, "b": {"required": true}}
        }))
        .map_err(|errors| errors.iter().map(ToString::to_string).collect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_rejects_a_schema_that_is_not_an_object_or_boolean() {
        let expected: bool = false;
        let actual: bool = validate(&json!(5)).is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_valid_accepts_a_conforming_schema() {
        let expected: bool = true;
        let actual: bool = is_valid(&json!({"type": "string"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_valid_rejects_a_nonconforming_schema() {
        let expected: bool = false;
        let actual: bool = is_valid(&json!({"type": "strng"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_and_is_valid_agree_for_a_draft_7_schema() {
        let schema: Value = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "items": [{"type": "string"}],
            "definitions": {"a": {}}
        });
        let expected: (bool, bool) = (true, true);
        let actual: (bool, bool) = (validate(&schema).is_ok(), is_valid(&schema));
        assert_eq!(expected, actual);
    }

    /// A 2020-12 document embedding a draft-4 resource, valid by draft 4's metaschema only, beside
    /// another draft-4 resource with `required: []`, which draft 4's metaschema rejects.
    fn embedding_draft4_resources() -> Value {
        json!({
            "$defs": {
                "a": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "$id": "https://e.com/a.json",
                    "minimum": 5,
                    "exclusiveMinimum": true
                },
                "b": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "$id": "https://e.com/b.json",
                    "required": []
                }
            }
        })
    }

    #[test]
    fn validate_checks_each_embedded_resource_against_its_own_draft() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "/$defs/b/required: array has 0 item(s), minimum is 1".to_string(),
        ]);
        let actual: Result<(), Vec<String>> = validate(&embedding_draft4_resources())
            .map_err(|errors| errors.iter().map(ValidationError::to_string).collect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_valid_checks_each_embedded_resource_against_its_own_draft() {
        let mut schema: Value = embedding_draft4_resources();
        schema["$defs"]["b"]["required"] = json!(["x"]);
        let expected: (bool, bool) = (true, true);
        let actual: (bool, bool) = (validate(&schema).is_ok(), is_valid(&schema));
        assert_eq!(expected, actual);
    }

    /// The errors of `schema`, as text, with `is_valid`'s verdict.
    fn checked(schema: &Value) -> (Vec<String>, bool) {
        let errors: Vec<String> = validate(schema)
            .err()
            .unwrap_or_default()
            .iter()
            .map(ValidationError::to_string)
            .collect();
        (errors, is_valid(schema))
    }

    /// A draft-4 resource with the `id` `http://e.com/{name}`.
    fn draft4_resource(name: &str) -> Value {
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "id": format!("http://e.com/{name}"),
            "type": "string"
        })
    }

    /// The keywords whose schemas a metaschema wants distinct, each with the draft.
    const DISTINCT_SCHEMAS: [(&str, &str); 3] =
        [("02", "type"), ("03", "type"), ("03", "disallow")];

    /// A document of `draft` with `schemas` under `keyword`.
    fn listing(draft: &str, keyword: &str, schemas: &Value) -> Value {
        let uri: String = format!("http://json-schema.org/draft-{draft}/schema#");
        json!({"$schema": uri, keyword: schemas})
    }

    /// Each list holds schemas that differ: two resources, one beside `{}`, one beside schemas
    /// that hold it or are written like its placeholder, and schemas that differ in a resource
    /// inside them.
    #[test]
    fn validate_tells_embedded_resources_of_another_draft_apart() {
        let (a, b): (Value, Value) = (draft4_resource("a"), draft4_resource("b"));
        let lists: [Value; 4] = [
            json!([a, b]),
            json!([a, {}]),
            json!([a, {"default": a}, {"0": a}, {"1": a}, {"0": 0}]),
            json!([{"items": a}, {"items": b}, {"items": {}}]),
        ];
        let expected: Vec<(Vec<String>, bool)> =
            vec![(Vec::new(), true); DISTINCT_SCHEMAS.len() * lists.len()];
        let actual: Vec<(Vec<String>, bool)> = DISTINCT_SCHEMAS
            .iter()
            .flat_map(|(draft, keyword)| {
                lists
                    .iter()
                    .map(move |list: &Value| checked(&listing(draft, keyword, list)))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The error quotes the resource as written, at any depth of the document.
    #[test]
    fn validate_finds_an_embedded_resource_of_another_draft_listed_twice() {
        let a: Value = draft4_resource("a");
        let inside: Value = json!({"items": {"id": "http://e.com/a"}});
        let mut nested: Value = inside.clone();
        nested["items"]["$schema"] = json!("http://json-schema.org/draft-04/schema#");
        let duplicate = |at: &str, value: &Value| {
            let message: String = format!("{at}: array has duplicate items (value: {value})");
            (vec![message], false)
        };
        let expected: Vec<(Vec<String>, bool)> = DISTINCT_SCHEMAS
            .iter()
            .flat_map(|(_, keyword)| {
                [
                    duplicate(&format!("/{keyword}"), &a),
                    duplicate(&format!("/properties/p/{keyword}"), &nested),
                ]
            })
            .collect();
        let actual: Vec<(Vec<String>, bool)> = DISTINCT_SCHEMAS
            .iter()
            .flat_map(|(draft, keyword)| {
                let mut deep: Value = listing(draft, "properties", &json!({"p": {}}));
                deep["properties"]["p"][*keyword] = json!([inside, nested, nested]);
                [
                    checked(&listing(draft, keyword, &json!([a, {}, a]))),
                    checked(&deep),
                ]
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A schema of each draft with a resource of each other draft as its `items`, a property's
    /// schema and its `additionalProperties`.
    #[test]
    fn validate_accepts_a_resource_of_any_other_draft_where_a_schema_may_stand() {
        let drafts: Vec<&str> = METASCHEMAS
            .iter()
            .map(|(uri, _)| *uri)
            .filter(|uri| uri.ends_with("/schema"))
            .collect();
        let pairs: Vec<(&str, &str)> = drafts
            .iter()
            .flat_map(|outer| drafts.iter().map(move |inner| (*outer, *inner)))
            .collect();
        let expected: Vec<(&str, &str, Vec<String>)> = pairs
            .iter()
            .map(|(outer, inner)| (*outer, *inner, Vec::new()))
            .collect();
        let actual: Vec<(&str, &str, Vec<String>)> = pairs
            .iter()
            .map(|(outer, inner)| {
                let resource = |name: &str| {
                    let id: String = format!("http://e.com/{name}");
                    json!({"$schema": inner, "$id": id, "id": id})
                };
                let (errors, _) = checked(&json!({
                    "$schema": outer,
                    "items": resource("items"),
                    "properties": {"p": resource("property")},
                    "additionalProperties": resource("others")
                }));
                (*outer, *inner, errors)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Each breaks a rule of one metaschema of its own: `requires` beside `minimumCanEqual`, the
    /// names `disallow` takes, and the distinct values draft 2 alone asks for. Drafts 0 and 1
    /// have no `uniqueItems`.
    #[test]
    fn validate_checks_drafts_0_to_2_against_their_own_metaschema() {
        let bodies: [Value; 6] = [
            json!({"properties": {"a": {"type": "string", "optional": true, "requires": "b"}}}),
            json!({"items": {"$ref": "#definitions.a"}, "required": "any value"}),
            json!({"minimumCanEqual": false}),
            json!({"disallow": [{"type": "string"}]}),
            json!({"enum": [1, 1]}),
            json!({"properties": {"a": {"optional": "yes"}}}),
        ];
        let expected: Vec<(&str, Vec<bool>)> = vec![
            ("00", vec![true, true, false, false, true, false]),
            ("01", vec![true, true, false, false, true, false]),
            ("02", vec![true, true, false, false, false, false]),
        ];
        let actual: Vec<(&str, Vec<bool>)> = ["00", "01", "02"]
            .into_iter()
            .map(|draft| {
                let verdicts: Vec<bool> = bodies
                    .iter()
                    .map(|body| {
                        let mut schema: Value = body.clone();
                        schema["$schema"] =
                            json!(format!("http://json-schema.org/draft-{draft}/schema#"));
                        is_valid(&schema)
                    })
                    .collect();
                (draft, verdicts)
            })
            .collect();
        assert_eq!(expected, actual);
    }
}
