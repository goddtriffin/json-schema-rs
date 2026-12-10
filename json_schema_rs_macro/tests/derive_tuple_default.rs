//! Integration test: a tuple struct or tuple variant may leave out its trailing elements whose
//! fields serde fills in from a default (`#[serde(default)]` on the field, or on the tuple
//! struct). serde reads each element in order and, once the array runs out, takes each
//! remaining field's default or rejects the array, so the schema's `minItems` is one past the
//! last field serde reads that has no default; `maxItems` stays the number of fields serde
//! reads. A newtype struct or variant reads its field's value itself, never an array, so a
//! default there changes nothing. The agreement tests run the same instances through serde and
//! through the derived schema, on every target (`prefixItems` in 2020-12, an `items` array
//! before it), for the model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

/// The model and the parsed document of `T`'s schema on `target`, and the document's text.
fn schemas<T: ToJsonSchema>(target: TargetDialect) -> (Schema, Schema, String) {
    let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema");
    let model: Schema = Schema::from(generated.schema().clone());
    let text: String = generated.to_value().to_string();
    let document: Schema = Schema::try_from(text.as_str()).expect("parse");
    (model, document, text)
}

/// The target document of `T`'s schema on `target`, as JSON.
fn document<T: ToJsonSchema>(target: TargetDialect) -> Value {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
    .to_value()
}

/// Asserts that serde reads `T` from the text of `instances` as `expected` says, and that, on
/// every target, the model and the document of `T` accept the same ones. serde reads the text,
/// not the `Value`: `serde_json::Value` hands an empty array to a tuple variant as a unit.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| serde_json::from_str::<T>(&instance.to_string()).is_ok())
        .collect();
    assert_eq!(expected, serde.as_slice(), "serde's verdicts");
    for target in EVERY_TARGET {
        let (model, document, text) = schemas::<T>(target);
        assert_eq!(
            serde,
            accepts(&model, instances),
            "{target:?} model: {text}"
        );
        assert_eq!(
            serde,
            accepts(&document, instances),
            "{target:?} document: {text}"
        );
    }
}

/// Asserts that what serde writes for `value` validates against `T`'s schema on every target.
fn assert_output_validates<T: ToJsonSchema + Serialize>(value: &T) {
    let output: Value = serde_json::to_value(value).expect("serialize");
    for target in EVERY_TARGET {
        let (model, document, text) = schemas::<T>(target);
        let expected: Vec<bool> = vec![true, true];
        let actual: Vec<bool> = vec![
            json_schema_rs::validate(&model, &output).is_ok(),
            json_schema_rs::validate(&document, &output).is_ok(),
        ];
        assert_eq!(expected, actual, "{target:?} {output}: {text}");
    }
}

fn seven() -> u8 {
    7
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct TrailingDefaults(u8, #[serde(default)] u8, #[serde(default)] String);

#[derive(Default, Deserialize, Serialize, ToJsonSchema)]
#[serde(default)]
struct ContainerDefault(u8, String);

fn container_default_path() -> ContainerDefaultPath {
    ContainerDefaultPath(1, true)
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(default = "container_default_path")]
struct ContainerDefaultPath(u8, bool);

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct DefaultPath(u8, #[serde(default = "seven")] u8);

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct EveryFieldDefault(#[serde(default)] u8, #[serde(default)] bool);

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct NoDefault(u8, bool);

/// A skipped field takes no element, so the default after it is still trailing.
#[derive(Deserialize, Serialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultAfterSkip(u8, #[serde(skip)] u8, #[serde(default)] bool);

/// A skipped field after the default takes no element either.
#[derive(Deserialize, Serialize, ToJsonSchema)]
#[expect(dead_code)]
struct SkipAfterDefault(u8, #[serde(default)] bool, #[serde(skip)] u8);

/// Two fields, one skipped: serde still reads an array, of one element that has a default.
#[derive(Deserialize, Serialize, ToJsonSchema)]
#[expect(dead_code)]
struct OnlyReadFieldDefault(#[serde(skip)] u8, #[serde(default)] u8);

/// A newtype struct reads its field's value, never an array, default or not.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct NewtypeDefault(#[serde(default)] u8);

#[derive(Deserialize, Serialize, ToJsonSchema)]
enum External {
    Trailing(u8, #[serde(default)] u8),
    Every(#[serde(default)] u8, #[serde(default)] bool),
    /// `serde_derive` allows a default before a field without one in a variant (it checks only
    /// tuple structs); that field then needs its element, so nothing may be left out.
    Leading(#[serde(default)] u8, bool),
    Path(u8, #[serde(default = "seven")] u8),
    AfterSkip(u8, #[serde(skip)] u8, #[serde(default)] bool),
    Newtype(#[serde(default)] u8),
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    Trailing(u8, #[serde(default)] u8),
    Every(#[serde(default)] u8, #[serde(default)] bool),
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(untagged)]
enum Untagged {
    Trailing(u8, #[serde(default)] bool),
    Name(String),
}

#[test]
fn trailing_default_fields_may_be_left_out() {
    assert_agrees::<TrailingDefaults>(
        &[
            json!([]),
            json!([1]),
            json!([1, 2]),
            json!([1, 2, "s"]),
            json!([1, 2, "s", 3]),
            json!([1, "s"]),
        ],
        &[false, true, true, true, false, false],
    );
}

#[test]
fn container_default_lets_every_element_be_left_out() {
    assert_agrees::<ContainerDefault>(
        &[json!([]), json!([1]), json!([1, "s"]), json!([1, "s", 2])],
        &[true, true, true, false],
    );
}

#[test]
fn container_default_path_lets_every_element_be_left_out() {
    assert_agrees::<ContainerDefaultPath>(
        &[json!([]), json!([1]), json!([1, true]), json!([1, true, 2])],
        &[true, true, true, false],
    );
}

#[test]
fn field_default_path_may_be_left_out() {
    assert_agrees::<DefaultPath>(
        &[json!([]), json!([1]), json!([1, 2]), json!([1, 2, 3])],
        &[false, true, true, false],
    );
}

#[test]
fn every_field_default_accepts_an_empty_array() {
    assert_agrees::<EveryFieldDefault>(
        &[json!([]), json!([1]), json!([1, true]), json!([1, true, 2])],
        &[true, true, true, false],
    );
}

#[test]
fn no_default_requires_every_element() {
    assert_agrees::<NoDefault>(
        &[json!([]), json!([1]), json!([1, true]), json!([1, true, 2])],
        &[false, false, true, false],
    );
}

#[test]
fn default_after_a_skipped_field_may_be_left_out() {
    assert_agrees::<DefaultAfterSkip>(
        &[json!([]), json!([1]), json!([1, true]), json!([1, 2, true])],
        &[false, true, true, false],
    );
}

#[test]
fn default_before_a_skipped_field_may_be_left_out() {
    assert_agrees::<SkipAfterDefault>(
        &[json!([]), json!([1]), json!([1, true]), json!([1, true, 2])],
        &[false, true, true, false],
    );
}

#[test]
fn only_read_field_with_a_default_may_be_left_out() {
    assert_agrees::<OnlyReadFieldDefault>(
        &[json!([]), json!([1]), json!([1, 2])],
        &[true, true, false],
    );
}

#[test]
fn newtype_struct_with_a_default_reads_its_value() {
    assert_agrees::<NewtypeDefault>(&[json!(1), json!([]), json!([1])], &[true, false, false]);
}

#[test]
fn external_tuple_variant_may_leave_out_trailing_defaults() {
    assert_agrees::<External>(
        &[
            json!({"Trailing": []}),
            json!({"Trailing": [1]}),
            json!({"Trailing": [1, 2]}),
            json!({"Trailing": [1, 2, 3]}),
            json!({"Every": []}),
            json!({"Every": [1]}),
            json!({"Every": [1, true]}),
            json!({"Every": [1, true, 2]}),
            json!({"Path": [1]}),
            json!({"Path": []}),
            json!({"AfterSkip": [1]}),
            json!({"AfterSkip": [1, true]}),
            json!({"AfterSkip": [1, 2, true]}),
        ],
        &[
            false, true, true, false, true, true, true, false, true, false, true, true, false,
        ],
    );
}

#[test]
fn external_tuple_variant_with_a_leading_default_requires_every_element() {
    assert_agrees::<External>(
        &[
            json!({"Leading": []}),
            json!({"Leading": [1]}),
            json!({"Leading": [true]}),
            json!({"Leading": [1, true]}),
        ],
        &[false, false, false, true],
    );
}

#[test]
fn external_newtype_variant_with_a_default_reads_its_value() {
    assert_agrees::<External>(
        &[json!({"Newtype": 1}), json!({"Newtype": []})],
        &[true, false],
    );
}

#[test]
fn adjacent_tuple_variant_may_leave_out_trailing_defaults() {
    assert_agrees::<Adjacent>(
        &[
            json!({"t": "Trailing", "c": []}),
            json!({"t": "Trailing", "c": [1]}),
            json!({"t": "Trailing", "c": [1, 2]}),
            json!({"t": "Trailing", "c": [1, 2, 3]}),
            json!({"t": "Every", "c": []}),
            json!({"t": "Every", "c": [1, true]}),
        ],
        &[false, true, true, false, true, true],
    );
}

#[test]
fn untagged_tuple_variant_may_leave_out_trailing_defaults() {
    assert_agrees::<Untagged>(
        &[
            json!([]),
            json!([1]),
            json!([1, true]),
            json!([1, true, 2]),
            json!("s"),
        ],
        &[false, true, true, false, true],
    );
}

#[test]
fn tuple_struct_min_items_counts_up_to_the_last_field_without_a_default() {
    let expected: Vec<(Value, Value)> = vec![(json!(1), json!(3)); EVERY_TARGET.len()];
    let actual: Vec<(Value, Value)> = EVERY_TARGET
        .iter()
        .map(|target: &TargetDialect| {
            let document: Value = document::<TrailingDefaults>(*target);
            (document["minItems"].clone(), document["maxItems"].clone())
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn trailing_defaults_output_validates() {
    assert_output_validates(&TrailingDefaults(1, 2, "s".to_string()));
}

#[test]
fn container_default_output_validates() {
    assert_output_validates(&ContainerDefault(1, "s".to_string()));
}

#[test]
fn external_tuple_variant_output_validates() {
    assert_output_validates(&External::Trailing(1, 2));
    assert_output_validates(&External::Leading(1, true));
}
