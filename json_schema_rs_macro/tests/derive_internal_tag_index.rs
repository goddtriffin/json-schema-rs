//! Integration test: the tag of an internally tagged enum. serde reads it from a buffered copy
//! (under `#[serde(flatten)]`, as an internally tagged newtype payload, inside the fields of an
//! internally tagged variant) with `deserialize_identifier`, which takes a variant's index as
//! well as its name; read from the text it takes the name only. The agreement tests run each
//! instance through serde (from its text, in every order of its keys, accepted when every order
//! reads) and through the derived schema, on every target the validator reads, for the model
//! (`schema()`) and the document (`to_value()`), with `inline_subschemas` off and on, and in the
//! `OpenAPI` 3.0 model.

use json_schema_rs::{
    GeneratedSchema, Registry, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect,
    ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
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

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect, inline_subschemas: bool) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        inline_subschemas,
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Every order of `instance`'s keys, as JSON text (its values as `serde_json` writes them).
fn every_key_order(instance: &Value) -> Vec<String> {
    let Some(object) = instance.as_object() else {
        return vec![instance.to_string()];
    };
    let entries: Vec<(&String, &Value)> = object.iter().collect();
    let mut order: Vec<usize> = (0..entries.len()).collect();
    let mut texts: Vec<String> = Vec::new();
    loop {
        let members: Vec<String> = order
            .iter()
            .map(|&index: &usize| {
                let (key, value): (&String, &Value) = entries[index];
                format!("{}:{value}", Value::String(key.clone()))
            })
            .collect();
        texts.push(format!("{{{}}}", members.join(",")));
        // The next permutation in lexicographic order, until the last.
        let Some(pivot) = (1..order.len())
            .rev()
            .find(|&at: &usize| order[at - 1] < order[at])
        else {
            return texts;
        };
        let swap: usize = (pivot..order.len())
            .rev()
            .find(|&at: &usize| order[at] > order[pivot - 1])
            .expect("a larger index after the pivot");
        order.swap(pivot - 1, swap);
        order[pivot..].reverse();
    }
}

/// Whether serde reads each instance into `T` in every order of its keys.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .all(|text: &String| serde_json::from_str::<T>(text).is_ok())
        })
        .collect()
}

/// For `inline_subschemas` off and on, each of `targets`' model and document: whether the
/// registry resolves every ref, then whether each instance is accepted.
fn schema_verdicts<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Result<Vec<bool>, String>; 2]> {
    let mut verdicts: Vec<[Result<Vec<bool>, String>; 2]> = Vec::new();
    for inline_subschemas in [false, true] {
        for &target in targets {
            let generated: GeneratedSchema = generated::<T>(target, inline_subschemas);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            verdicts.push([&model, &document].map(|schema: &Schema| {
                Registry::new(schema).map_err(|errors| format!("{:?}", errors.into_vec()))?;
                Ok(instances
                    .iter()
                    .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
                    .collect())
            }));
        }
    }
    verdicts
}

/// Whether the schema of `T` accepts exactly the instances serde reads in every key order, with
/// every ref resolved, on every target, model and document, `inline_subschemas` off and on, and
/// in the `OpenAPI` 3.0 model.
fn assert_agrees<T: for<'de> Deserialize<'de> + ToJsonSchema>(instances: &[Value]) {
    assert_schema_accepts::<T>(&serde_verdicts::<T>(instances), instances);
}

/// Whether the schema of `T` (as [`assert_agrees`] runs it) gives `verdicts` on `instances`.
fn assert_schema_accepts<T: ToJsonSchema>(verdicts: &[bool], instances: &[Value]) {
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(verdicts.to_vec()), Ok(verdicts.to_vec())]; 2 * EVERY_TARGET.len()];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> =
        schema_verdicts::<T>(&EVERY_TARGET, instances);
    assert_eq!(expected, actual);
    let openapi_30: Schema = Schema::from(
        generated::<T>(TargetDialect::OpenApi30, false)
            .schema()
            .clone(),
    );
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(&openapi_30, instance).is_ok())
        .collect();
    assert_eq!(verdicts.to_vec(), actual);
}

/// An internally tagged enum of two struct variants.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum Inner {
    A { x: u8 },
    B { y: u8 },
}

/// [`Inner`] inside the fields of an internally tagged variant.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "k")]
#[expect(dead_code)]
enum Outer {
    V { inner: Inner },
}

/// [`Inner`] as an internally tagged newtype payload.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "k")]
#[expect(dead_code)]
enum Wrapper {
    V(Inner),
}

/// [`Inner`] flattened.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Flattening {
    #[serde(flatten)]
    inner: Inner,
}

/// [`Inner`] read from the text.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Direct {
    inner: Inner,
}

/// An internally tagged enum with a skipped variant between the others and a `#[serde(other)]`
/// one: serde numbers the variants it reads, `other` included, and reads any index past them as
/// `other`.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum WithOther {
    A {
        x: u8,
    },
    #[serde(skip_deserializing)]
    S {
        s: u8,
    },
    B {
        y: u8,
    },
    #[serde(other)]
    Z,
}

/// [`WithOther`] flattened.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningOther {
    #[serde(flatten)]
    inner: WithOther,
}

/// The tags serde may read: names, indexes in and out of range, a negative number and others.
fn tags() -> Vec<Value> {
    vec![
        json!("A"),
        json!("B"),
        json!("Z"),
        json!("S"),
        json!("C"),
        json!(0),
        json!(1),
        json!(2),
        json!(3),
        json!(u64::MAX),
        json!(-1),
        json!(true),
        json!(null),
    ]
}

/// Each tag of [`tags`] under `t` beside each payload, wrapped by `wrap`.
fn instances(wrap: impl Fn(Value) -> Value) -> Vec<Value> {
    let mut instances: Vec<Value> = Vec::new();
    for tag in tags() {
        for payload in [
            json!({"x": 1}),
            json!({"y": 1}),
            json!({"x": 1, "y": 1}),
            json!({}),
        ] {
            let mut object: Value = payload;
            object["t"] = tag.clone();
            instances.push(wrap(object));
        }
    }
    instances
}

#[test]
fn an_internal_tag_inside_an_internally_tagged_variant_reads_a_variant_index() {
    assert_agrees::<Outer>(&instances(|inner: Value| json!({"k": "V", "inner": inner})));
}

#[test]
fn an_internal_tag_of_an_internally_tagged_newtype_payload_reads_a_variant_index() {
    assert_agrees::<Wrapper>(&instances(|mut inner: Value| {
        inner["k"] = json!("V");
        inner
    }));
}

#[test]
fn a_flattened_internal_tag_reads_a_variant_index() {
    assert_agrees::<Flattening>(&instances(|inner: Value| inner));
}

#[test]
fn an_internal_tag_read_from_the_text_reads_names_only() {
    assert_agrees::<Direct>(&instances(|inner: Value| json!({"inner": inner})));
}

#[test]
fn a_flattened_internal_tag_numbers_the_variants_serde_reads_and_sends_the_rest_to_other() {
    assert_agrees::<FlatteningOther>(&instances(|inner: Value| inner));
}

#[test]
fn an_internal_tag_read_from_the_text_with_other_reads_strings_only() {
    assert_agrees::<WithOther>(&instances(|inner: Value| inner));
}

#[test]
fn a_buffered_internal_tag_lists_the_variant_index_beside_its_name() {
    let expected: Value = json!({"enum": ["A", 0], "type": ["integer", "string"]});
    let actual: Value =
        generated::<Outer>(TargetDialect::Draft202012, false).to_value()["$defs"]["Inner"]["oneOf"]
            [0]["properties"]["t"]
            .clone();
    assert_eq!(expected, actual);
}
