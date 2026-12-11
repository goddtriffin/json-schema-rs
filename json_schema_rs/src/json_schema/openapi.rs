//! `OpenAPI` 3.x documents read as JSON Schema ([`InputFormat::OpenApi`]): the JSON Schema
//! document an `OpenAPI` document's `components/schemas` stand for (DESIGN.md, *`OpenAPI` input*).

use super::dialect::{Dialect, IntegerSemantics, SubschemaPosition};
use super::error::OpenApiError;
use super::settings::{InputFormat, JsonSchemaSettings};
use super::spec_version::SpecVersion;
use crate::json_pointer::push_uri_fragment;
use serde_json::{Map, Value};

/// `$schema` of a document converted from `OpenAPI` 3.0.
const DRAFT_04_URI: &str = "http://json-schema.org/draft-04/schema#";

/// `$schema` of a document converted from `OpenAPI` 3.1 or 3.2 without its own JSON Schema dialect.
const DRAFT_2020_12_URI: &str = "https://json-schema.org/draft/2020-12/schema";

/// The start of every `OpenAPI` dialect URI (`https://spec.openapis.org/oas/3.1/dialect/base`):
/// Draft 2020-12 with `OpenAPI`'s annotation keywords.
const OPENAPI_DIALECT_PREFIX: &str = "https://spec.openapis.org/oas/";

/// The fragment of a reference to the `components/schemas` object.
const COMPONENTS_SCHEMAS: &str = "#/components/schemas";

/// The fragment of a reference into the `components` object.
const COMPONENTS: &str = "#/components";

/// The Schema Object an `OpenAPI` version uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaObject {
    /// `OpenAPI` 3.0: a subset of draft 4 (draft-wright-00) with `nullable`.
    Draft04,
    /// `OpenAPI` 3.1 and 3.2: Draft 2020-12.
    Draft202012,
}

impl SchemaObject {
    /// The Schema Object `document`'s `openapi` version uses.
    fn of(document: &Map<String, Value>) -> Result<SchemaObject, OpenApiError> {
        let version: &str = document
            .get("openapi")
            .and_then(Value::as_str)
            .ok_or(OpenApiError::MissingVersion)?;
        let mut parts = version.split('.');
        match (parts.next(), parts.next()) {
            (Some("3"), Some("0")) => Ok(SchemaObject::Draft04),
            (Some("3"), Some("1" | "2")) => Ok(SchemaObject::Draft202012),
            _ => Err(OpenApiError::UnsupportedVersion {
                version: version.to_string(),
            }),
        }
    }

    fn spec_version(self) -> SpecVersion {
        match self {
            SchemaObject::Draft04 => SpecVersion::Draft04,
            SchemaObject::Draft202012 => SpecVersion::Draft202012,
        }
    }

    /// The root keyword the components move to.
    fn container(self) -> &'static str {
        match self {
            SchemaObject::Draft04 => "definitions",
            SchemaObject::Draft202012 => "$defs",
        }
    }
}

/// The JSON Schema document `document` (an `OpenAPI` 3.x document) stands for, and the settings to
/// parse it with: `components/schemas` become the root's `definitions` (`OpenAPI` 3.0, draft 4) or
/// `$defs` (3.1 and 3.2, Draft 2020-12), with each `#/components/schemas/...` reference moved
/// along. Under `OpenAPI` 3.0, `nullable: true` adds `"null"` to the `type` beside it, and
/// `"type": "integer"` stays numeric (`1.0` is an integer) unless
/// [`JsonSchemaSettings::integer_semantics`] says otherwise. The root validates against
/// [`JsonSchemaSettings::openapi_schema`] when set, else accepts any value. The returned settings
/// read the result as JSON Schema.
pub(crate) fn to_json_schema(
    document: Value,
    settings: &JsonSchemaSettings,
) -> Result<(Value, JsonSchemaSettings), OpenApiError> {
    let Value::Object(mut document) = document else {
        return Err(OpenApiError::MissingVersion);
    };
    let schema_object: SchemaObject = SchemaObject::of(&document)?;
    let schema_uri: String = match schema_object {
        SchemaObject::Draft04 => DRAFT_04_URI.to_string(),
        SchemaObject::Draft202012 => document
            .get("jsonSchemaDialect")
            .and_then(Value::as_str)
            .filter(|uri| !uri.starts_with(OPENAPI_DIALECT_PREFIX))
            .unwrap_or(DRAFT_2020_12_URI)
            .to_string(),
    };
    let mut schemas: Map<String, Value> = match document.remove("components") {
        None => Map::new(),
        Some(Value::Object(mut components)) => match components.remove("schemas") {
            None => Map::new(),
            Some(Value::Object(schemas)) => schemas,
            Some(_) => return Err(OpenApiError::InvalidComponents),
        },
        Some(_) => return Err(OpenApiError::InvalidComponents),
    };
    let container: &'static str = schema_object.container();
    rewrite_schemas(&mut schemas, schema_object)?;
    let mut root: Map<String, Value> = Map::new();
    root.insert("$schema".to_string(), Value::String(schema_uri));
    if let Some(name) = &settings.openapi_schema {
        if !schemas.contains_key(name) {
            return Err(OpenApiError::UnknownSchema { name: name.clone() });
        }
        let mut reference: String = "#".to_string();
        push_uri_fragment([container, name.as_str()].into_iter(), &mut reference);
        let mut target: Map<String, Value> = Map::new();
        target.insert("$ref".to_string(), Value::String(reference));
        // `allOf`, not a `$ref` beside `definitions`: draft 4 ignores a `$ref`'s siblings.
        root.insert(
            "allOf".to_string(),
            Value::Array(vec![Value::Object(target)]),
        );
    }
    if !schemas.is_empty() {
        root.insert(container.to_string(), Value::Object(schemas));
    }
    let mut settings: JsonSchemaSettings = settings.clone();
    settings.input_format = InputFormat::JsonSchema;
    settings.openapi_schema = None;
    if schema_object == SchemaObject::Draft04 && settings.integer_semantics.is_none() {
        // Kept numeric while goddtriffin/json-schema-rs#670 decides OpenAPI 3.0's integers.
        settings.integer_semantics = Some(IntegerSemantics::Numeric);
    }
    Ok((Value::Object(root), settings))
}

/// Rewrites every schema object below `schemas` (walked through the subschema positions of
/// `schema_object`'s draft, with an explicit stack): each `#/components/schemas` reference to the
/// container the components move to and, under `OpenAPI` 3.0, each `nullable`. A reference into
/// any other part of `components` (`#/components/parameters/P/schema`) is an
/// [`OpenApiError::UnsupportedReference`]: only `components/schemas` is kept.
fn rewrite_schemas(
    schemas: &mut Map<String, Value>,
    schema_object: SchemaObject,
) -> Result<(), OpenApiError> {
    let dialect: Dialect = Dialect::for_spec_version(schema_object.spec_version());
    let container: &'static str = schema_object.container();
    let mut stack: Vec<&mut Value> = schemas.values_mut().collect();
    while let Some(node) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        if schema_object == SchemaObject::Draft04 {
            apply_nullable(map);
        }
        if let Some(Value::String(reference)) = map.get_mut("$ref") {
            if let Some(rest) = reference.strip_prefix(COMPONENTS_SCHEMAS)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                *reference = format!("#/{container}{rest}");
            } else if let Some(rest) = reference.strip_prefix(COMPONENTS)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return Err(OpenApiError::UnsupportedReference {
                    reference: reference.clone(),
                });
            }
        }
        for (key, child) in map.iter_mut() {
            let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
                continue;
            };
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => stack.extend(items.iter_mut()),
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    stack.extend(entries.values_mut());
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    stack.push(child);
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
    }
    Ok(())
}

/// Reads `OpenAPI` 3.0's boolean `nullable` into `schema`'s `type`: `true` adds `"null"` to an
/// explicit `type` (`OpenAPI` 3.0.3 §4.7.24.1: without `type` it has no effect). `enum` is left as
/// written, so a nullable enum allows `null` only when it lists it. A `nullable` that is not a
/// boolean is left as an unknown keyword.
fn apply_nullable(schema: &mut Map<String, Value>) {
    let Some(&Value::Bool(nullable)) = schema.get("nullable") else {
        return;
    };
    schema.remove("nullable");
    if !nullable {
        return;
    }
    let Some(types) = schema.get_mut("type") else {
        return;
    };
    match types {
        Value::String(name) if name != "null" => {
            let name: String = std::mem::take(name);
            *types = Value::Array(vec![Value::String(name), Value::String("null".to_string())]);
        }
        Value::Array(names) if !names.iter().any(|name| name == "null") => {
            names.push(Value::String("null".to_string()));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::to_json_schema;
    use crate::json_schema::dialect::IntegerSemantics;
    use crate::json_schema::error::OpenApiError;
    use crate::json_schema::settings::{InputFormat, JsonSchemaSettings};
    use serde_json::{Value, json};

    fn openapi() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .build()
    }

    fn convert(document: Value) -> Value {
        to_json_schema(document, &openapi()).expect("convert").0
    }

    fn convert_error(document: Value, settings: &JsonSchemaSettings) -> OpenApiError {
        to_json_schema(document, settings).expect_err("not convertible")
    }

    #[test]
    fn openapi_30_components_become_draft4_definitions() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"Pet": {"type": "string"}},
        });
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"type": "string"}}},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_components_become_2020_12_defs() {
        let expected: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"Pet": {"type": "string"}},
        });
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Pet": {"type": "string"}}},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_32_components_become_2020_12_defs() {
        let expected: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"Pet": {"type": "string"}},
        });
        let actual: Value = convert(json!({
            "openapi": "3.2.0",
            "components": {"schemas": {"Pet": {"type": "string"}}},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_json_schema_dialect_becomes_schema() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-07/schema#"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "http://json-schema.org/draft-07/schema#",
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_openapi_dialect_reads_as_2020_12() {
        let expected: Value = json!({"$schema": "https://json-schema.org/draft/2020-12/schema"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "https://spec.openapis.org/oas/3.1/dialect/base",
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_without_components_has_no_definitions() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-04/schema#"});
        let actual: Value = convert(json!({"openapi": "3.0.0", "paths": {}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn components_without_schemas_have_no_definitions() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-04/schema#"});
        let actual: Value = convert(json!({"openapi": "3.0.0", "components": {}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn components_schemas_reference_moves_to_definitions() {
        let expected: Value = json!({"$ref": "#/definitions/Owner"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Pet": {"properties": {"owner": {"$ref": "#/components/schemas/Owner"}}},
                "Owner": {},
            }},
        }))["definitions"]["Pet"]["properties"]["owner"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn components_schemas_reference_moves_to_defs() {
        let expected: Value = json!({"$ref": "#/$defs/Owner/properties/name"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {
                "Pet": {"prefixItems": [{"$ref": "#/components/schemas/Owner/properties/name"}]},
                "Owner": {},
            }},
        }))["$defs"]["Pet"]["prefixItems"][0]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_another_document_is_unchanged() {
        let expected: Value = json!({"$ref": "common.json#/components/schemas/Owner"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Pet": {"items": {"$ref": "common.json#/components/schemas/Owner"}},
            }},
        }))["definitions"]["Pet"]["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_sharing_only_the_schemas_prefix_is_an_unsupported_component() {
        // `schemasX` is another `components` entry, not `schemas`, so it is not moved.
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/schemasX/Owner".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Pet": {"$ref": "#/components/schemasX/Owner"}}},
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_string_inside_a_value_keyword_is_unchanged() {
        let expected: Value = json!([{"$ref": "#/components/schemas/Owner"}]);
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"enum": [{"$ref": "#/components/schemas/Owner"}]}}},
        }))["definitions"]["Pet"]["enum"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_true_adds_null_to_type() {
        let expected: Value = json!({"type": ["string", "null"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": "string", "nullable": true}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_false_is_dropped() {
        let expected: Value = json!({"type": "string"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": "string", "nullable": false}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_without_type_has_no_effect() {
        let expected: Value = json!({"allOf": [{"$ref": "#/definitions/Name"}]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Nick": {"allOf": [{"$ref": "#/components/schemas/Name"}], "nullable": true},
                "Name": {},
            }},
        }))["definitions"]["Nick"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_type_array_gains_null_once() {
        let expected: Value = json!({"type": ["string", "null"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": ["string", "null"], "nullable": true}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_leaves_enum_as_written() {
        let expected: Value = json!({"type": ["string", "null"], "enum": ["a"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Kind": {"type": "string", "enum": ["a"], "nullable": true}}},
        }))["definitions"]["Kind"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_in_a_nested_property_adds_null() {
        let expected: Value = json!({"type": ["integer", "null"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"properties": {"age": {"type": "integer", "nullable": true}}}}},
        }))["definitions"]["Pet"]["properties"]["age"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_boolean_nullable_is_kept() {
        let expected: Value = json!({"type": "string", "nullable": "yes"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": "string", "nullable": "yes"}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_nullable_is_an_unknown_keyword() {
        let expected: Value = json!({"type": "string", "nullable": true});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Name": {"type": "string", "nullable": true}}},
        }))["$defs"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_becomes_the_root() {
        let expected: Value = json!([{"$ref": "#/definitions/Pet"}]);
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Pet")
            .build();
        let actual: Value = to_json_schema(
            json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {}}}}),
            &settings,
        )
        .expect("convert")
        .0["allOf"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_name_is_escaped_in_the_reference() {
        let expected: Value = json!([{"$ref": "#/$defs/a~1b%20c"}]);
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("a/b c")
            .build();
        let actual: Value = to_json_schema(
            json!({"openapi": "3.1.0", "components": {"schemas": {"a/b c": {}}}}),
            &settings,
        )
        .expect("convert")
        .0["allOf"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_openapi_schema_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnknownSchema {
            name: "Cat".to_string(),
        };
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Cat")
            .build();
        let actual: OpenApiError = convert_error(
            json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {}}}}),
            &settings,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_without_openapi_field_is_an_error() {
        let expected: OpenApiError = OpenApiError::MissingVersion;
        let actual: OpenApiError = convert_error(json!({"swagger": "2.0"}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_object_document_is_an_error() {
        let expected: OpenApiError = OpenApiError::MissingVersion;
        let actual: OpenApiError = convert_error(json!(true), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_string_openapi_field_is_an_error() {
        let expected: OpenApiError = OpenApiError::MissingVersion;
        let actual: OpenApiError = convert_error(json!({"openapi": 3}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_2_is_an_unsupported_version() {
        let expected: OpenApiError = OpenApiError::UnsupportedVersion {
            version: "2.0".to_string(),
        };
        let actual: OpenApiError = convert_error(json!({"openapi": "2.0"}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_33_is_an_unsupported_version() {
        let expected: OpenApiError = OpenApiError::UnsupportedVersion {
            version: "3.3.0".to_string(),
        };
        let actual: OpenApiError = convert_error(json!({"openapi": "3.3.0"}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_object_components_is_an_error() {
        let expected: OpenApiError = OpenApiError::InvalidComponents;
        let actual: OpenApiError =
            convert_error(json!({"openapi": "3.0.3", "components": []}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_object_components_schemas_is_an_error() {
        let expected: OpenApiError = OpenApiError::InvalidComponents;
        let actual: OpenApiError = convert_error(
            json!({"openapi": "3.0.3", "components": {"schemas": []}}),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_integers_stay_numeric() {
        let expected: Option<IntegerSemantics> = Some(IntegerSemantics::Numeric);
        let actual: Option<IntegerSemantics> =
            to_json_schema(json!({"openapi": "3.0.3"}), &openapi())
                .expect("convert")
                .1
                .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_integer_semantics_setting_wins() {
        let expected: Option<IntegerSemantics> = Some(IntegerSemantics::Lexical);
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .integer_semantics(IntegerSemantics::Lexical)
            .build();
        let actual: Option<IntegerSemantics> =
            to_json_schema(json!({"openapi": "3.0.3"}), &settings)
                .expect("convert")
                .1
                .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_integer_semantics_follow_the_draft() {
        let expected: Option<IntegerSemantics> = None;
        let actual: Option<IntegerSemantics> =
            to_json_schema(json!({"openapi": "3.1.0"}), &openapi())
                .expect("convert")
                .1
                .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn converted_document_is_read_as_json_schema() {
        let expected: InputFormat = InputFormat::JsonSchema;
        let actual: InputFormat = to_json_schema(json!({"openapi": "3.1.0"}), &openapi())
            .expect("convert")
            .1
            .input_format;
        assert_eq!(expected, actual);
    }
    #[test]
    fn reference_into_components_parameters_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/parameters/P/schema".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {
                    "parameters": {"P": {"name": "p", "in": "query", "schema": {"type": "string"}}},
                    "schemas": {"Pet": {"properties": {
                        "p": {"$ref": "#/components/parameters/P/schema"},
                    }}},
                },
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_into_components_responses_is_an_error_under_31() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/responses/R".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.1.0",
                "components": {"schemas": {"Pet": {"items": {"$ref": "#/components/responses/R"}}}},
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_components_itself_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Pet": {"not": {"$ref": "#/components"}}}},
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_sharing_only_the_components_prefix_is_unchanged() {
        let expected: Value = json!({"$ref": "#/componentsX/a"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"not": {"$ref": "#/componentsX/a"}}}},
        }))["definitions"]["Pet"]["not"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unsupported_reference_error_names_the_reference() {
        let expected: &str = "unsupported \"$ref\" \"#/components/parameters/P/schema\": only refs into #/components/schemas are supported";
        let actual: String = OpenApiError::UnsupportedReference {
            reference: "#/components/parameters/P/schema".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn escaped_component_references_keep_their_escapes() {
        let expected: Value = json!({
            "slash": {"$ref": "#/definitions/a~1b"},
            "tilde": {"$ref": "#/definitions/c~0d"},
            "both": {"$ref": "#/definitions/~0~1"},
        });
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "a/b": {"type": "string"},
                "c~d": {"type": "integer"},
                "~/": {"type": "boolean"},
                "Pet": {"properties": {
                    "slash": {"$ref": "#/components/schemas/a~1b"},
                    "tilde": {"$ref": "#/components/schemas/c~0d"},
                    "both": {"$ref": "#/components/schemas/~0~1"},
                }},
            }},
        }))["definitions"]["Pet"]["properties"]
            .clone();
        assert_eq!(expected, actual);
    }
}
