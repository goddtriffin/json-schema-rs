//! `#[derive(ToJsonSchema)]` on types with `#[validate(...)]` and `#[garde(...)]` attributes,
//! without the derives of the `validator` and `garde` crates. The rules themselves are tested in
//! `json_schema_rs/tests/from_rust_validation_attributes.rs`.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, SchemaGenerator, ToJsonSchema, ValidationAttributes,
};
use json_schema_rs_macro::ToJsonSchema;
use serde_json::{Value, json};

#[derive(ToJsonSchema)]
#[expect(dead_code, reason = "only its schema is used")]
struct Plain {
    email: String,
    age: u8,
}

#[derive(ToJsonSchema)]
#[json_schema(rename = "Plain")]
#[expect(dead_code, reason = "only its schema is used")]
struct Validated {
    #[validate(length(min = 1), email)]
    email: String,
    #[garde(range(max = 150))]
    age: u8,
}

/// The schema of `T` with `settings`.
fn schema_of<T: ToJsonSchema>(settings: ReverseCodeGenSettings) -> Value {
    let schema: GeneratedSchema = SchemaGenerator::new(settings)
        .into_root_schema_for::<T>()
        .expect("generates");
    schema.to_value()
}

#[test]
fn the_default_schema_does_not_read_the_attributes() {
    let expected: Value = schema_of::<Plain>(ReverseCodeGenSettings::default());
    let actual: Value = schema_of::<Validated>(ReverseCodeGenSettings::default());
    assert_eq!(expected, actual);
}

#[test]
fn the_setting_adds_the_constraints() {
    let expected: Value = json!({
        "email": {"type": "string", "minLength": 1, "format": "email"},
        "age": {"type": "integer", "minimum": 0, "maximum": 150}
    });
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
        .validation_attributes(ValidationAttributes::Read)
        .build();
    let actual: Value = schema_of::<Validated>(settings)["properties"].clone();
    assert_eq!(expected, actual);
}
