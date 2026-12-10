//! Integration test: a flattened struct merged into its parent beside an earlier flattened
//! adjacently tagged enum that takes the struct's keys. serde hands the enum its tag and content
//! keys whenever they are there, so the struct never sees them and reads its defaults: the keys
//! may hold whatever the enum accepts. An `Option` of the enum takes its tag the same way, but
//! leaves its content when serde rejects the tag before it, so the struct still judges that key.
//! The agreement tests run each instance through serde (from its text, in every order of its
//! keys, accepted when every order reads) and through the derived schema, on every target the
//! validator reads, for the model (`schema()`) and the document (`to_value()`), with
//! `inline_subschemas` off and on, and check that every `$ref` resolves.

use json_schema_rs::{
    GeneratedSchema, Registry, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect,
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

/// The targets with `unevaluatedProperties`, which a map or a closed parent beside a flattened
/// enum needs.
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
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

/// Whether the schema of `T` accepts exactly the instances serde reads in every key order, as
/// [`assert_agrees`] checks it, on the targets with `unevaluatedProperties`.
fn assert_agrees_unevaluated<T: for<'de> Deserialize<'de> + ToJsonSchema>(instances: &[Value]) {
    let verdicts: Vec<bool> = serde_verdicts::<T>(instances);
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(verdicts.clone()), Ok(verdicts)]; 2 * UNEVALUATED_TARGETS.len()];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> =
        schema_verdicts::<T>(&UNEVALUATED_TARGETS, instances);
    assert_eq!(expected, actual);
}

/// The 2020-12 document of `T`, without `$schema` and the description its doc comment gives.
fn document<T: ToJsonSchema>() -> Value {
    let mut document: Value = generated::<T>(TargetDialect::Draft202012, false).to_value();
    let object: &mut serde_json::Map<String, Value> = document.as_object_mut().expect("an object");
    object.remove("$schema");
    object.remove("description");
    document
}

/// The 2020-12 schema of [`Tagged`]: a variant per tag, each requiring its tag and content.
/// A flattened tag: the variant's name, or a map from it to a null or empty object.
fn tag(name: &str) -> Value {
    json!({"anyOf": [
        {"type": "string", "const": name},
        {
            "type": "object",
            "properties": {name: {"type": ["null", "object"], "maxProperties": 0}},
            "additionalProperties": false,
            "minProperties": 1,
            "maxProperties": 1,
        },
    ]})
}

fn tagged() -> Value {
    json!({"oneOf": [
        {
            "type": "object",
            "properties": {
                "t": tag("A"),
                "c": {"type": "integer", "minimum": 0, "maximum": 255},
            },
            "required": ["t", "c"],
        },
        {
            "type": "object",
            "properties": {"t": tag("B"), "c": {"type": "string"}},
            "required": ["t", "c"],
        },
    ]})
}

/// Instances around [`Tagged`]'s keys: each tag with content of each type, an unknown tag, a
/// tag or content alone, and another key `x` of either type.
fn instances() -> Vec<Value> {
    vec![
        json!({"t": "A", "c": 1}),
        json!({"t": "A", "c": "s"}),
        json!({"t": "B", "c": "s"}),
        json!({"t": "B", "c": 1}),
        json!({"t": "X", "c": 1}),
        json!({"t": 1, "c": 1}),
        json!({"t": "A"}),
        json!({"t": 1}),
        json!({"c": 1}),
        json!({"c": "s"}),
        json!({"t": "A", "c": 1, "x": 1}),
        json!({"t": "A", "c": 1, "x": "s"}),
        json!({"t": "X", "c": 1, "x": 1}),
        json!({"x": 1}),
        json!({}),
    ]
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum Tagged {
    A(u8),
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultT {
    #[serde(default)]
    t: u8,
}

/// A struct reading the enum's tag after the enum.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagThenDefaultT {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: DefaultT,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct RequiredT {
    t: u8,
}

/// A struct requiring the enum's tag after the enum: it never sees it, so serde reads nothing.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagThenRequiredT {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: RequiredT,
}

#[test]
fn a_struct_after_an_adjacently_tagged_enum_never_sees_its_tag() {
    let instances: Vec<Value> = instances();
    let expected: Vec<bool> = vec![
        true, false, true, false, false, false, false, false, false, false, true, true, false,
        false, false,
    ];
    assert_eq!(expected, serde_verdicts::<TagThenDefaultT>(&instances));
    assert_agrees::<TagThenDefaultT>(&instances);
    assert_eq!(
        vec![false; instances.len()],
        serde_verdicts::<TagThenRequiredT>(&instances)
    );
    assert_agrees::<TagThenRequiredT>(&instances);
}

#[test]
fn a_tag_the_enum_takes_is_open_beside_it() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"t": true},
        "allOf": [tagged()],
    });
    assert_eq!(expected, document::<TagThenDefaultT>());
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultC {
    #[serde(default)]
    c: u8,
}

/// A struct reading the enum's content after the enum.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagThenDefaultC {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: DefaultC,
}

#[test]
fn a_struct_after_an_adjacently_tagged_enum_never_judges_its_content() {
    let instances: Vec<Value> = instances();
    let expected: Vec<bool> = vec![
        true, false, true, false, false, false, false, false, false, false, true, true, false,
        false, false,
    ];
    assert_eq!(expected, serde_verdicts::<TagThenDefaultC>(&instances));
    assert_agrees::<TagThenDefaultC>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasT {
    #[serde(default, alias = "t")]
    u: u8,
}

/// A struct reading the enum's tag under an alias after the enum.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagThenAliasT {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: AliasT,
}

#[test]
fn an_alias_naming_the_tag_never_judges_it() {
    let mut instances: Vec<Value> = instances();
    instances.extend([
        json!({"t": "A", "c": 1, "u": 2}),
        json!({"t": "A", "c": 1, "u": "s"}),
    ]);
    let expected: Vec<bool> = vec![
        true, false, true, false, false, false, false, false, false, false, true, true, false,
        false, false, true, false,
    ];
    assert_eq!(expected, serde_verdicts::<TagThenAliasT>(&instances));
    assert_agrees::<TagThenAliasT>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsDefaultT {
    #[serde(flatten)]
    s: DefaultT,
    #[serde(default)]
    x: u8,
}

/// A struct holding a reader of the enum's tag, after the enum.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagThenNested {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: HoldsDefaultT,
}

#[test]
fn a_nested_reader_of_the_tag_never_judges_it() {
    let instances: Vec<Value> = instances();
    let expected: Vec<bool> = vec![
        true, false, true, false, false, false, false, false, false, false, true, false, false,
        false, false,
    ];
    assert_eq!(expected, serde_verdicts::<TagThenNested>(&instances));
    assert_agrees::<TagThenNested>(&instances);
}

/// A map after the enum and a struct reading its tag.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagThenDefaultTThenMap {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: DefaultT,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[test]
fn a_map_after_a_reader_of_the_tag_never_judges_it() {
    let instances: Vec<Value> = instances();
    let expected: Vec<bool> = vec![
        true, false, true, false, false, false, false, false, false, false, true, false, false,
        false, false,
    ];
    assert_eq!(
        expected,
        serde_verdicts::<TagThenDefaultTThenMap>(&instances)
    );
    assert_agrees_unevaluated::<TagThenDefaultTThenMap>(&instances);
}

/// A closed parent of the enum and a struct reading its tag.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedTagThenDefaultT {
    #[serde(flatten)]
    e: Tagged,
    #[serde(flatten)]
    s: DefaultT,
}

#[test]
fn a_closed_parent_accepts_the_tag_a_later_struct_names() {
    let instances: Vec<Value> = instances();
    let expected: Vec<bool> = vec![
        true, false, true, false, false, false, false, false, false, false, false, false, false,
        false, false,
    ];
    assert_eq!(
        expected,
        serde_verdicts::<ClosedTagThenDefaultT>(&instances)
    );
    assert_agrees_unevaluated::<ClosedTagThenDefaultT>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultTX {
    #[serde(default)]
    t: u8,
    #[serde(default)]
    x: u8,
}

/// An `Option` of the enum before a struct reading its tag.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionTagThenDefaultT {
    #[serde(flatten)]
    e: Option<Tagged>,
    #[serde(flatten)]
    s: DefaultTX,
}

#[test]
fn a_struct_after_an_option_of_the_enum_never_judges_its_tag() {
    let instances: Vec<Value> = instances();
    let expected: Vec<bool> = vec![
        true, true, true, true, true, true, true, true, true, true, true, false, true, true, true,
    ];
    assert_eq!(
        expected,
        serde_verdicts::<OptionTagThenDefaultT>(&instances)
    );
    assert_agrees::<OptionTagThenDefaultT>(&instances);
}

#[test]
fn a_tag_an_option_of_the_enum_takes_is_open_beside_it() {
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "t": true,
            "x": {"type": "integer", "minimum": 0, "maximum": 255},
        },
        "allOf": [{"anyOf": [tagged(), true]}],
    });
    assert_eq!(expected, document::<OptionTagThenDefaultT>());
}

/// An `Option` of the enum and a struct reading its tag, before a map.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionTagThenDefaultTThenMap {
    #[serde(flatten)]
    e: Option<Tagged>,
    #[serde(flatten)]
    s: DefaultT,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[test]
fn a_map_after_an_option_of_the_enum_and_a_reader_of_its_tag_never_judges_the_tag() {
    let instances: Vec<Value> = vec![
        json!({"t": "A", "c": 1}),
        json!({"t": "B", "c": "s"}),
        json!({"t": "A", "c": 1, "x": 1}),
        json!({"t": "A", "c": 1, "x": "s"}),
        json!({"t": "s"}),
        json!({"x": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, true, true];
    assert_eq!(
        expected,
        serde_verdicts::<OptionTagThenDefaultTThenMap>(&instances)
    );
    assert_agrees_unevaluated::<OptionTagThenDefaultTThenMap>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultTC {
    #[serde(default)]
    t: u8,
    #[serde(default)]
    c: u8,
}

/// An `Option` of the enum before a struct reading its tag and content.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionTagThenDefaultTC {
    #[serde(flatten)]
    e: Option<Tagged>,
    #[serde(flatten)]
    s: DefaultTC,
}

#[test]
fn a_struct_after_an_option_of_the_enum_judges_only_its_content() {
    let instances: Vec<Value> = vec![
        json!({"t": "A", "c": 1}),
        json!({"t": "B", "c": 1}),
        json!({"t": "X", "c": 1}),
        json!({"t": "X", "c": 300}),
        json!({"t": 1, "c": "s"}),
        json!({"t": "s"}),
        json!({"c": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false, true, true];
    assert_eq!(
        expected,
        serde_verdicts::<OptionTagThenDefaultTC>(&instances)
    );
    assert_agrees::<OptionTagThenDefaultTC>(&instances);
    // serde takes the content whenever it comes before the tag, or follows a tag it accepts, so
    // it reads each of these in every order; but in the order tag then content, a tag it
    // rejects leaves the content for the struct, and the schema judges it whatever the tag.
    let instances: Vec<Value> = vec![
        json!({"t": "A", "c": "s"}),
        json!({"t": "B", "c": "s"}),
        json!({"c": "s"}),
    ];
    assert_eq!(
        vec![true, true, true],
        serde_verdicts::<OptionTagThenDefaultTC>(&instances)
    );
    assert_schema_accepts::<OptionTagThenDefaultTC>(&[false, false, false], &instances);
}
