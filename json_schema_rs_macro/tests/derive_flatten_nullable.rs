//! Integration test: a flattened `Nullable` is read as the `Option` it deserializes as. serde's
//! `Deserialize` for `Nullable<T>` is `Option<T>`'s, which under `#[serde(flatten)]` gives `None`
//! when `T` rejects the keys, so the derive gives it the `Option`'s flattened schema and keys. The
//! agreement tests run each instance through serde (from its text, in every order of its keys,
//! accepted when every order reads) and through the derived schema, on every target the validator
//! reads, for the model (`schema()`) and the document (`to_value()`), with `inline_subschemas` off
//! and on, and check that every `$ref` resolves.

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

/// For `inline_subschemas` off and on, each target's model and document: whether the registry
/// resolves every ref, then whether each instance is accepted.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Result<Vec<bool>, String>; 2]> {
    let mut verdicts: Vec<[Result<Vec<bool>, String>; 2]> = Vec::new();
    for inline_subschemas in [false, true] {
        for target in EVERY_TARGET {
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
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = schema_verdicts::<T>(instances);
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

/// Each target's document of `T`, with `inline_subschemas` off and on, or the errors.
fn documents<T: ToJsonSchema>() -> Vec<Result<Value, String>> {
    let mut documents: Vec<Result<Value, String>> = Vec::new();
    for inline_subschemas in [false, true] {
        for target in EVERY_TARGET.into_iter().chain([TargetDialect::OpenApi30]) {
            documents.push(
                SchemaGenerator::new(ReverseCodeGenSettings {
                    dialect: Some(target),
                    inline_subschemas,
                    ..ReverseCodeGenSettings::default()
                })
                .into_root_schema_for::<T>()
                .map(|generated: GeneratedSchema| generated.to_value())
                .map_err(|errors| format!("{errors:?}")),
            );
        }
    }
    documents
}

/// The same types twice, flattening `Option` in one module and `Nullable` in the other.
macro_rules! flattening {
    ($module:ident, $($wrapper:ident)::+) => {
        #[expect(dead_code, non_camel_case_types)]
        mod $module {
            use super::{Deserialize, ToJsonSchema};

            #[derive(Deserialize, ToJsonSchema)]
            pub struct Z {
                z: u8,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlattensZ {
                #[serde(flatten)]
                n: $($wrapper)::+<Z>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct K {
                k: u8,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct KAndJ {
                k: u8,
                j: u8,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlattensKThenK {
                #[serde(flatten)]
                a: $($wrapper)::+<K>,
                #[serde(flatten)]
                b: K,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub enum KOrJ {
                k(u8),
                j(u8),
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlattensKOrJThenKAndJ {
                #[serde(flatten)]
                a: $($wrapper)::+<KOrJ>,
                #[serde(flatten)]
                b: KAndJ,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(deny_unknown_fields)]
            pub struct ClosedK {
                k: u8,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct MaybeKAndJ(Option<KAndJ>);

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlattensClosedKThenKThenMaybeKAndJ {
                #[serde(flatten)]
                a: $($wrapper)::+<ClosedK>,
                #[serde(flatten)]
                b: K,
                #[serde(flatten)]
                c: MaybeKAndJ,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(deny_unknown_fields)]
            pub struct ClosedFlattensZ {
                x: u8,
                #[serde(flatten)]
                n: $($wrapper)::+<Z>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = "t")]
            pub enum TaggedFlattensZ {
                A {
                    #[serde(flatten)]
                    n: $($wrapper)::+<Z>,
                },
                B {
                    j: u8,
                },
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlatteningK {
                #[serde(flatten)]
                k: K,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlattensFlatteningKThenKOrJ {
                #[serde(flatten)]
                a: $($wrapper)::+<FlatteningK>,
                #[serde(flatten)]
                b: $($wrapper)::+<KOrJ>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct Wrapped($($wrapper)::+<Z>);

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(transparent)]
            pub struct Transparent {
                inner: $($wrapper)::+<Z>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub struct FlattensWrappers {
                x: u8,
                #[serde(flatten)]
                boxed: Box<$($wrapper)::+<Z>>,
                #[serde(flatten)]
                newtype: Wrapped,
                #[serde(flatten)]
                transparent: Transparent,
            }
        }
    };
}

flattening!(option, Option);
flattening!(nullable, json_schema_rs::Nullable);

#[test]
fn a_flattened_nullable_has_the_schema_of_a_flattened_option() {
    let expected: Vec<Vec<Result<Value, String>>> = vec![
        documents::<option::FlattensZ>(),
        documents::<option::FlattensKThenK>(),
        documents::<option::FlattensKOrJThenKAndJ>(),
        documents::<option::FlattensClosedKThenKThenMaybeKAndJ>(),
        documents::<option::ClosedFlattensZ>(),
        documents::<option::TaggedFlattensZ>(),
        documents::<option::FlattensFlatteningKThenKOrJ>(),
        documents::<option::FlattensWrappers>(),
    ];
    let actual: Vec<Vec<Result<Value, String>>> = vec![
        documents::<nullable::FlattensZ>(),
        documents::<nullable::FlattensKThenK>(),
        documents::<nullable::FlattensKOrJThenKAndJ>(),
        documents::<nullable::FlattensClosedKThenKThenMaybeKAndJ>(),
        documents::<nullable::ClosedFlattensZ>(),
        documents::<nullable::TaggedFlattensZ>(),
        documents::<nullable::FlattensFlatteningKThenKOrJ>(),
        documents::<nullable::FlattensWrappers>(),
    ];
    assert_eq!(expected, actual);
}

// serde gives the field `None` when `z` is missing or rejected.
#[test]
fn a_flattened_nullable_requires_none_of_its_keys() {
    assert_agrees::<nullable::FlattensZ>(&[json!({}), json!({"z": 1}), json!({"z": "s"})]);
}

// The `Nullable` takes `k`, so the later struct never sees it.
#[test]
fn a_flattened_nullable_hides_its_keys_from_a_later_field() {
    assert_agrees::<nullable::FlattensKThenK>(&[json!({"k": 1}), json!({}), json!({"k": "s"})]);
}

// The enum takes `k` or `j` whenever one is there, so the later struct always misses one: no order
// reads, and no key order error is reported, for the `Option` and the `Nullable` alike.
#[test]
fn a_flattened_optional_enum_before_a_struct_requiring_all_its_keys_reads_nothing() {
    let instances: [Value; 4] = [
        json!({"k": 1, "j": 1}),
        json!({"k": 1}),
        json!({"j": 1}),
        json!({}),
    ];
    assert_agrees::<option::FlattensKOrJThenKAndJ>(&instances);
    assert_agrees::<nullable::FlattensKOrJThenKAndJ>(&instances);
}

// The closed `Nullable` takes `k` even when it rejects the object, so the later struct misses it.
#[test]
fn a_flattened_closed_nullable_hides_its_keys_from_later_fields() {
    assert_agrees::<nullable::FlattensClosedKThenKThenMaybeKAndJ>(&[
        json!({"k": 1}),
        json!({"k": 1, "j": 1}),
        json!({}),
    ]);
}

#[test]
fn a_flattened_nullable_in_a_deny_unknown_fields_parent_agrees_with_serde() {
    assert_agrees::<nullable::ClosedFlattensZ>(&[
        json!({"x": 1}),
        json!({"x": 1, "z": 1}),
        json!({"x": 1, "z": "s"}),
        json!({"x": 1, "y": 1}),
    ]);
}

#[test]
fn a_flattened_nullable_in_an_internally_tagged_variant_agrees_with_serde() {
    assert_agrees::<nullable::TaggedFlattensZ>(&[
        json!({"t": "A"}),
        json!({"t": "A", "z": 1}),
        json!({"t": "A", "z": "s"}),
        json!({"t": "B", "j": 1}),
        json!({"t": "B"}),
    ]);
}

// The struct that flattens reads every key before the enum takes one, so the order decides
// nothing.
#[test]
fn a_flattened_nullable_enum_after_an_earlier_reader_agrees_with_serde() {
    assert_agrees::<nullable::FlattensFlatteningKThenKOrJ>(&[
        json!({"k": 1, "j": 1}),
        json!({"k": 1}),
        json!({"j": 1}),
        json!({"k": "s", "j": 1}),
        json!({}),
    ]);
}

#[test]
fn a_boxed_newtype_or_transparent_nullable_agrees_with_serde() {
    assert_agrees::<nullable::FlattensWrappers>(&[
        json!({"x": 1}),
        json!({"x": 1, "z": 1}),
        json!({"x": 1, "z": "s"}),
        json!({}),
    ]);
}
