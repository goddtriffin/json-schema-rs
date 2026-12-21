//! Integration test: schema transforms. `ReverseCodeGenSettings::transforms` rewrite the finished
//! document in the target dialect (the root, then each definition), and
//! `#[json_schema(transform = expr)]` rewrites the schema of one derived type or field.

use json_schema_rs::transform::{
    RecursiveTransform, RemoveRefSiblings, ReplaceBoolSchemas, ReplaceConstValue, RestrictFormats,
};
use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator, SpecVersion,
    TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

fn add_x(schema: &mut Value) {
    if let Some(object) = schema.as_object_mut() {
        object.insert("x".to_string(), json!(true));
    }
}

fn to_boolean(schema: &mut Value) {
    *schema = json!(true);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Address {
    city: String,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Order {
    #[json_schema(deprecated)]
    billing: Address,
    shipping: Address,
}

/// The document `T` generates with `settings`, as written.
fn written<T: ToJsonSchema>(settings: ReverseCodeGenSettings) -> Value {
    SchemaGenerator::new(settings)
        .into_root_schema_for::<T>()
        .map(|generated: GeneratedSchema| generated.to_value())
        .expect("generates")
}

#[test]
fn migration_example_remove_ref_siblings_from_settings() {
    let mut settings = ReverseCodeGenSettings::default();
    settings.transforms.push(Box::new(RemoveRefSiblings));
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "Address": {
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"]
            }
        },
        "type": "object",
        "properties": {
            "billing": {"allOf": [{"$ref": "#/$defs/Address"}], "deprecated": true},
            "shipping": {"$ref": "#/$defs/Address"}
        },
        "required": ["billing", "shipping"]
    });
    let actual: Value = written::<Order>(settings);
    assert_eq!(expected, actual);
}

#[test]
fn no_transforms_by_default() {
    let expected: Value = written::<Order>(ReverseCodeGenSettings::default());
    let actual: Value = serde_json::to_value(
        SchemaGenerator::new(ReverseCodeGenSettings::default())
            .into_root_schema_for::<Order>()
            .expect("generates")
            .schema(),
    )
    .expect("serializes");
    assert_eq!(expected, actual);
}

#[test]
fn settings_transforms_leave_the_model_untouched() {
    let settings: ReverseCodeGenSettings =
        ReverseCodeGenSettings::builder().transform(add_x).build();
    let generated: GeneratedSchema = SchemaGenerator::new(settings)
        .into_root_schema_for::<Order>()
        .expect("generates");
    let expected: (Option<&Value>, Value) = (None, json!(true));
    let actual: (Option<&Value>, Value) = (
        generated.schema().extensions.get("x"),
        generated.to_value()["x"].clone(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn settings_transforms_run_on_the_root_and_each_definition_once_in_order() {
    let mut settings = ReverseCodeGenSettings::default();
    settings.transforms.push(Box::new(|schema: &mut Value| {
        schema["order"] = json!(["first"]);
    }));
    settings.transforms.push(Box::new(|schema: &mut Value| {
        if let Some(Value::Array(order)) = schema.get_mut("order") {
            order.push(json!("second"));
        }
    }));
    let document: Value = written::<Order>(settings);
    let expected: (Value, Value, Option<&Value>) =
        (json!(["first", "second"]), json!(["first", "second"]), None);
    let actual: (Value, Value, Option<&Value>) = (
        document["order"].clone(),
        document["$defs"]["Address"]["order"].clone(),
        document["$defs"].get("order"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn settings_transforms_run_after_the_draft_07_conversion() {
    let mut settings = ReverseCodeGenSettings {
        dialect: Some(TargetDialect::Draft07),
        ..ReverseCodeGenSettings::default()
    };
    settings
        .transforms
        .push(Box::new(RecursiveTransform(|schema: &mut Value| {
            if schema.get("allOf").is_some() {
                schema["x-wrapped"] = json!(true);
            }
        })));
    let expected: Value = json!({
        "allOf": [{"$ref": "#/definitions/Address"}],
        "deprecated": true,
        "x-wrapped": true
    });
    let actual: Value = written::<Order>(settings)["properties"]["billing"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn settings_transforms_reach_openapi_component_schemas() {
    let mut settings = ReverseCodeGenSettings {
        dialect: Some(TargetDialect::OpenApi30),
        ..ReverseCodeGenSettings::default()
    };
    settings.transforms.push(Box::new(add_x));
    let document: Value = written::<Order>(settings);
    let expected: (Value, Value, Option<&Value>) = (json!(true), json!(true), None);
    let actual: (Value, Value, Option<&Value>) = (
        document["x"].clone(),
        document["components"]["schemas"]["Address"]["x"].clone(),
        document["components"].get("x"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn settings_transforms_reach_a_custom_definitions_path() {
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
        .definitions_path("/x-types/all")
        .transform(add_x)
        .build();
    let document: Value = written::<Order>(settings);
    let expected: (Value, Value, Option<&Value>) = (json!(true), json!(true), None);
    let actual: (Value, Value, Option<&Value>) = (
        document["x"].clone(),
        document["x-types"]["all"]["Address"]["x"].clone(),
        document["x-types"].get("x"),
    );
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Formats {
    id: u8,
    when: String,
}

#[test]
fn built_ins_from_settings() {
    let mut settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
        .number_formats(json_schema_rs::NumberFormats::OpenApi)
        .build();
    settings
        .transforms
        .push(Box::new(RestrictFormats::defined_by(SpecVersion::Draft07)));
    settings.transforms.push(Box::new(ReplaceConstValue));
    settings
        .transforms
        .push(Box::new(ReplaceBoolSchemas::default()));
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "id": {"type": "integer", "minimum": 0, "maximum": 255},
            "when": {"type": "string"}
        },
        "required": ["id", "when"]
    });
    let actual: Value = written::<Formats>(settings);
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[json_schema(title = "Tagged", transform = add_x)]
#[expect(dead_code)]
struct Tagged {
    #[json_schema(description = "d", transform = add_x)]
    a: u8,
    #[json_schema(transform = |schema: &mut serde_json::Value| schema["y"] = serde_json::json!(1))]
    b: Address,
}

#[test]
fn migration_example_transform_attribute_on_a_struct_and_its_fields() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "Address": {
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"]
            }
        },
        "title": "Tagged",
        "type": "object",
        "properties": {
            "a": {
                "description": "d",
                "type": "integer",
                "minimum": 0,
                "maximum": 255,
                "x": true
            },
            "b": {"$ref": "#/$defs/Address", "y": 1}
        },
        "required": ["a", "b"],
        "x": true
    });
    let actual: Value = written::<Tagged>(ReverseCodeGenSettings::default());
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[json_schema(transform = add_x)]
struct Meters(#[expect(dead_code)] f64);

fn add_const(schema: &mut Value) {
    schema["const"] = json!("m");
}

#[derive(ToJsonSchema)]
#[json_schema(transform = add_const)]
struct Unit(#[expect(dead_code)] String);

#[derive(ToJsonSchema)]
#[json_schema(transform = RemoveRefSiblings)]
#[expect(dead_code)]
enum Choice {
    A,
    B,
}

#[derive(ToJsonSchema, Deserialize)]
#[serde(untagged)]
#[json_schema(transform = add_x)]
#[expect(dead_code)]
enum Either {
    Number(u8),
    Text(String),
}

#[test]
fn transform_attribute_on_a_newtype_and_enums() {
    let expected: (Value, Value, Value) = (json!(true), json!(["A", "B"]), json!(true));
    let actual: (Value, Value, Value) = (
        written::<Meters>(ReverseCodeGenSettings::default())["x"].clone(),
        written::<Choice>(ReverseCodeGenSettings::default())["enum"].clone(),
        written::<Either>(ReverseCodeGenSettings::default())["x"].clone(),
    );
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Holder {
    unit: Unit,
}

#[test]
fn transform_attribute_runs_before_the_target_conversion() {
    let settings = ReverseCodeGenSettings {
        dialect: Some(TargetDialect::Draft04),
        ..ReverseCodeGenSettings::default()
    };
    // Draft 4 has no `const`: the conversion writes the one the transform added as an `enum`.
    let expected: Value = json!({"enum": ["m"], "type": "string"});
    let actual: Value = written::<Holder>(settings)["definitions"]["Unit"].clone();
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[json_schema(transform = to_boolean)]
#[expect(dead_code)]
struct Broken {
    a: u8,
}

#[test]
fn transform_attribute_that_leaves_no_schema_object_is_an_error() {
    let expected: Vec<ReverseCodeGenError> = vec![ReverseCodeGenError::InvalidSchema {
        json: "true".to_string(),
        reason: "a transform must leave a schema object".to_string(),
    }];
    let actual: Vec<ReverseCodeGenError> = SchemaGenerator::new(ReverseCodeGenSettings::default())
        .into_root_schema_for::<Broken>()
        .expect_err("fails");
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema, Deserialize)]
#[serde(untagged)]
#[expect(dead_code)]
enum NumberOrText {
    Number(u8),
    Text(String),
}

#[test]
fn settings_transforms_reach_draft_03_type_schemas() {
    let mut settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
        .number_formats(json_schema_rs::NumberFormats::Schemars)
        .build();
    settings.dialect = Some(TargetDialect::Draft03);
    // Draft 3 writes the branches as schemas inside `type`.
    let untransformed: Value = written::<NumberOrText>(settings.clone());
    settings
        .transforms
        .push(Box::new(RestrictFormats::defined_by(SpecVersion::Draft04)));
    let document: Value = written::<NumberOrText>(settings);
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        untransformed["type"].is_array() && untransformed.to_string().contains("uint8"),
        document.to_string().contains("uint8"),
    );
    assert_eq!(expected, actual, "{untransformed} {document}");
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/resource.json")]
#[expect(dead_code)]
struct Resource {
    home: Address,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsResource {
    resource: Resource,
}

#[test]
fn settings_transforms_run_once_on_definitions_nested_in_a_resource() {
    let mut settings = ReverseCodeGenSettings::default();
    settings.transforms.push(Box::new(|schema: &mut Value| {
        let count: u64 = schema.get("n").and_then(Value::as_u64).unwrap_or(0);
        schema["n"] = json!(count + 1);
    }));
    let document: Value = written::<HoldsResource>(settings);
    let expected: (Value, Value, Value) = (json!(1), json!(1), json!(1));
    let actual: (Value, Value, Value) = (
        document["n"].clone(),
        document["$defs"]["Resource"]["n"].clone(),
        document["$defs"]["Resource"]["$defs"]["Address"]["n"].clone(),
    );
    assert_eq!(expected, actual, "{document}");
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
enum Shape {
    Circle {
        #[json_schema(transform = add_x)]
        radius: String,
        label: String,
    },
}

#[test]
fn transform_attribute_on_a_field_of_a_struct_variant() {
    let document: Value = written::<Shape>(ReverseCodeGenSettings::default());
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "Circle": {
                "type": "object",
                "properties": {
                    "radius": {"type": "string", "x": true},
                    "label": {"type": "string"}
                },
                "required": ["radius", "label"]
            }
        },
        "required": ["Circle"],
        "additionalProperties": false,
        "$schema": "https://json-schema.org/draft/2020-12/schema"
    });
    let actual: Value = document;
    assert_eq!(expected, actual);
}
