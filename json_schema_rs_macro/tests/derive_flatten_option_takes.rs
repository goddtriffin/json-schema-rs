//! Integration test: what a flattened `Option` takes out of its parent's map when its type rejects
//! the object. serde gives the field `None`, but the keys its type read before it failed are gone
//! from the map: a `#[serde(deny_unknown_fields)]` parent never sees them, and a later flattened
//! map never reads them. An adjacently tagged enum takes its tag, and its content unless serde
//! rejects the tag before it; an externally tagged enum takes the one variant key there. A type
//! serde reads with `deserialize_map` (a map, an untagged or internally tagged enum, a struct that
//! flattens) takes nothing.
//!
//! The agreement tests run each instance through serde (from its text, in every order of its keys,
//! accepted when every order reads) and through the derived schema, on every target with
//! `unevaluatedProperties`, for the model (`schema()`) and the document (`to_value()`), with
//! `inline_subschemas` off and on.

use json_schema_rs::{
    GeneratedSchema, Nullable, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect,
    ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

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

/// For `inline_subschemas` off and on, each target's model and document: whether each instance
/// is accepted.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    let mut verdicts: Vec<[Vec<bool>; 2]> = Vec::new();
    for inline_subschemas in [false, true] {
        for target in EVERY_TARGET {
            let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                inline_subschemas,
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<T>()
            .expect("schema");
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            verdicts.push([&model, &document].map(|schema: &Schema| {
                instances
                    .iter()
                    .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
                    .collect()
            }));
        }
    }
    verdicts
}

/// Asserts that serde reads `T` from each instance (in every key order) as `serde` says, so the
/// instances cover the verdicts the test names, and that the schema of `T` agrees everywhere
/// [`schema_verdicts`] runs it.
fn assert_agrees<T: for<'de> Deserialize<'de> + ToJsonSchema>(instances: &[Value], serde: &[bool]) {
    assert_eq!(serde, serde_verdicts::<T>(instances).as_slice(), "serde");
    let expected: Vec<[Vec<bool>; 2]> =
        vec![[serde.to_vec(), serde.to_vec()]; 2 * EVERY_TARGET.len()];
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<T>(instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum Adjacent {
    #[serde(alias = "a")]
    A(u8),
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalAdjacent {
    #[serde(flatten)]
    e: Option<Adjacent>,
}

// The tag and the content are taken when the tag is missing, or one serde reads before the
// content: a variant's name or alias, or a one-key object of one holding `null` or `{}`. With
// any other tag, the order where it comes first leaves the content, and the parent rejects it.
#[test]
fn a_deny_unknown_fields_parent_allows_the_tag_and_content_a_rejected_adjacent_option_takes() {
    assert_agrees::<DeniesBesideOptionalAdjacent>(
        &[
            json!({}),
            json!({"t": "A", "z": 1}),
            json!({"t": "A", "z": "s"}),
            json!({"t": "a", "z": "s"}),
            json!({"t": "C"}),
            json!({"z": 1}),
            json!({"t": {"A": null}, "z": "s"}),
            json!({"t": {"B": {}}, "z": 1}),
            json!({"t": "C", "z": 1}),
            json!({"t": 0, "z": 1}),
            json!({"t": null, "z": 1}),
            json!({"t": {"A": 1}, "z": 1}),
            json!({"t": {"A": null, "B": null}, "z": 1}),
            json!({"t": "A", "z": 1, "q": 1}),
        ],
        &[
            true, true, true, true, true, true, true, true, false, false, false, false, false,
            false,
        ],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum AdjacentWithOther {
    A(u8),
    #[serde(other)]
    O,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalAdjacentWithOther {
    #[serde(flatten)]
    e: Option<AdjacentWithOther>,
}

// A `#[serde(other)]` variant reads every string tag, so only a tag of another type leaves the
// content.
#[test]
fn a_deny_unknown_fields_parent_allows_the_content_after_any_string_tag_of_an_other_variant() {
    assert_agrees::<DeniesBesideOptionalAdjacentWithOther>(
        &[
            json!({"t": "Q", "z": 1}),
            json!({"t": "A", "z": "s"}),
            json!({"t": {"Q": null}, "z": 1}),
            json!({"t": 1, "z": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideNullableAdjacent {
    #[serde(flatten)]
    e: Nullable<Adjacent>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideBoxedOptionalAdjacent {
    x: Option<u8>,
    #[serde(flatten)]
    e: Box<Option<Adjacent>>,
}

#[test]
fn a_deny_unknown_fields_parent_allows_what_a_rejected_nullable_or_boxed_option_takes() {
    let instances: [Value; 4] = [
        json!({"t": "A", "z": "s"}),
        json!({"z": 1}),
        json!({"t": "C", "z": 1}),
        json!({"t": "A", "q": 1}),
    ];
    let serde: [bool; 4] = [true, true, false, false];
    assert_agrees::<DeniesBesideNullableAdjacent>(&instances, &serde);
    assert_agrees::<DeniesBesideBoxedOptionalAdjacent>(&instances, &serde);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesWithTBesideOptionalAdjacent {
    t: Option<u8>,
    #[serde(flatten)]
    e: Option<Adjacent>,
}

// The parent takes `t` first, so the enum never sees a tag and always takes the content.
#[test]
fn a_deny_unknown_fields_parent_allows_the_content_when_it_takes_the_tag_itself() {
    assert_agrees::<DeniesWithTBesideOptionalAdjacent>(
        &[
            json!({"t": 1, "z": "s"}),
            json!({"z": 1}),
            json!({"t": "A", "z": 1}),
        ],
        &[true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalAdjacentThenMap {
    #[serde(flatten)]
    e: Option<Adjacent>,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

// The map reads only what the enum leaves: the content after a tag serde rejects first.
#[test]
fn a_later_map_judges_only_the_content_a_rejected_adjacent_option_leaves() {
    assert_agrees::<OptionalAdjacentThenMap>(
        &[
            json!({"t": "A", "z": "s"}),
            json!({"t": "C", "z": 1}),
            json!({"t": 0, "z": 1}),
            json!({"z": "s"}),
            json!({"t": "A", "z": 1, "q": 1}),
            json!({"t": "C", "z": "s"}),
            json!({"t": "A", "z": 1, "q": "s"}),
        ],
        &[true, true, true, true, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum External {
    A(u8),
    #[serde(alias = "b")]
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalExternal {
    #[serde(flatten)]
    e: Option<External>,
}

// The enum takes the one variant key there; of two, the order decides which, so the parent
// rejects the other in some order.
#[test]
fn a_deny_unknown_fields_parent_allows_the_variant_key_a_rejected_external_option_takes() {
    assert_agrees::<DeniesBesideOptionalExternal>(
        &[
            json!({}),
            json!({"A": "s"}),
            json!({"b": 1}),
            json!({"A": 1}),
            json!({"A": 1, "B": "s"}),
            json!({"B": "s", "b": "s"}),
            json!({"A": "s", "q": 1}),
        ],
        &[true, true, true, true, false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum Untagged {
    A { a: u8 },
    B { b: String },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "k")]
#[expect(dead_code)]
enum Internal {
    A { a: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAdjacent {
    #[serde(flatten)]
    e: Adjacent,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalMap {
    #[serde(flatten)]
    e: Option<BTreeMap<String, u8>>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalUntagged {
    #[serde(flatten)]
    e: Option<Untagged>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalInternal {
    #[serde(flatten)]
    e: Option<Internal>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalFlattening {
    #[serde(flatten)]
    e: Option<FlattensAdjacent>,
}

// Each of these reads the map whole and takes nothing, so the parent rejects every key.
#[test]
fn a_deny_unknown_fields_parent_rejects_every_key_of_an_option_that_reads_the_map_whole() {
    let serde: [bool; 3] = [true, false, false];
    assert_agrees::<DeniesBesideOptionalMap>(
        &[json!({}), json!({"a": 1}), json!({"a": "s"})],
        &serde,
    );
    assert_agrees::<DeniesBesideOptionalUntagged>(
        &[json!({}), json!({"a": 1}), json!({"b": 1})],
        &serde,
    );
    assert_agrees::<DeniesBesideOptionalInternal>(
        &[json!({}), json!({"k": "A", "a": 1}), json!({"k": "B"})],
        &serde,
    );
    assert_agrees::<DeniesBesideOptionalFlattening>(
        &[
            json!({}),
            json!({"t": "A", "z": 1}),
            json!({"t": "C", "z": 1}),
        ],
        &serde,
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "k", content = "v")]
#[expect(dead_code)]
enum AdjacentOfOne {
    P(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalAdjacentOfOne {
    #[serde(flatten)]
    b: Option<AdjacentOfOne>,
}

// An enum of one variant is a plain object, but serde reads it as any adjacently tagged enum: it
// takes the content after a tag it reads, whatever the content holds.
#[test]
fn a_deny_unknown_fields_parent_allows_what_a_rejected_adjacent_option_of_one_variant_takes() {
    assert_agrees::<DeniesBesideOptionalAdjacentOfOne>(
        &[
            json!({}),
            json!({"k": "P", "v": 1}),
            json!({"k": "P", "v": "x"}),
            json!({"k": {"P": null}, "v": "x"}),
            json!({"k": "P"}),
            json!({"v": "x"}),
            json!({"k": "Q", "v": 1}),
            json!({"k": 0, "v": 1}),
            json!({"k": "P", "v": 1, "q": 1}),
        ],
        &[true, true, true, true, true, true, false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalAdjacentAndAdjacentOfOne {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    b: Option<AdjacentOfOne>,
}

#[test]
fn a_deny_unknown_fields_parent_allows_what_rejected_adjacent_options_with_separate_keys_take() {
    assert_agrees::<DeniesBesideOptionalAdjacentAndAdjacentOfOne>(
        &[
            json!({"t": "A", "z": 1, "k": "P", "v": 1}),
            json!({"t": "A", "z": "s", "k": "P", "v": "x"}),
            json!({"k": "P", "v": "x"}),
            json!({"t": "A", "z": "s", "v": "x"}),
            json!({"t": "C", "z": 1, "k": "P", "v": 1}),
            json!({"t": "A", "z": 1, "k": "Q", "v": 1}),
        ],
        &[true, true, true, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideTwoOptionalAdjacent {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    b: Option<Adjacent>,
}

// The first takes the tag; when it rejects the tag before the content, it leaves the content,
// and the second, which sees no tag, takes it.
#[test]
fn a_later_adjacent_option_takes_the_content_an_earlier_one_leaves() {
    assert_agrees::<DeniesBesideTwoOptionalAdjacent>(
        &[
            json!({"t": "X", "z": 1}),
            json!({"t": "A", "z": 1}),
            json!({"t": "A", "z": "s"}),
            json!({"z": 1}),
            json!({"t": 0, "z": 1}),
            json!({"t": "X", "z": 1, "q": 1}),
        ],
        &[true, true, true, true, true, false],
    );
}
