//! Integration test: `#[serde(flatten)]` beside keys serde hands the flattened field never (the
//! parent's own fields and aliases, the flattened structs before it, an internal tag). A
//! flattened struct merged into its parent that requires such a key can never be read, and a
//! count of keys (`minProperties`, `maxProperties`) beside them leaves them out. The agreement
//! tests run the same instances through serde and through the derived schema, on every target,
//! for the 2020-12 model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, ReverseCodeGenError, ReverseCodeGenResult, ReverseCodeGenSettings,
    Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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
fn generated<T: ToJsonSchema>(target: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

/// For every target, whether the model and then the document of `T` accept each instance.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| {
            let generated: GeneratedSchema = generated::<T>(target);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [accepts(&model, instances), accepts(&document, instances)]
        })
        .collect()
}

/// For every target, whether serde deserializes `T` from each instance, once for the model and
/// once for the document.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    let verdicts: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    vec![[verdicts.clone(), verdicts]; EVERY_TARGET.len()]
}

fn schema_from_json(value: Value) -> JsonSchema {
    serde_json::from_value::<JsonSchema>(value).expect("valid schema")
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Named {
    name: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NameBesideNamed {
    name: String,
    #[serde(flatten)]
    named: Named,
}

#[test]
fn a_flattened_struct_requiring_a_parent_key_agrees_with_serde() {
    let instances: [Value; 3] = [json!({"name": "s"}), json!({}), json!({"name": 1})];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<NameBesideNamed>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<NameBesideNamed>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_struct_requiring_a_parent_key_rejects_every_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "allOf": [{"not": {}}]
    })));
    let actual: ReverseCodeGenResult = NameBesideNamed::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalNameBesideNamed {
    name: Option<String>,
    #[serde(flatten)]
    named: Named,
}

#[test]
fn a_flattened_struct_requiring_an_optional_parent_key_agrees_with_serde() {
    let instances: [Value; 3] = [json!({"name": "s"}), json!({}), json!({"name": null})];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<OptionalNameBesideNamed>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<OptionalNameBesideNamed>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NameBesideOptionalNamed {
    name: String,
    #[serde(flatten)]
    named: Option<Named>,
}

#[test]
fn an_optional_flattened_struct_requiring_a_parent_key_agrees_with_serde() {
    let instances: [Value; 3] = [json!({"name": "s"}), json!({}), json!({"name": 1})];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<NameBesideOptionalNamed>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<NameBesideOptionalNamed>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MaybeNamed {
    name: Option<u8>,
    k: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NameBesideMaybeNamed {
    name: String,
    #[serde(flatten)]
    named: MaybeNamed,
}

#[test]
fn a_flattened_struct_with_an_optional_parent_key_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"name": "s", "k": 1}),
        json!({"name": "s"}),
        json!({"k": 1}),
        json!({"name": 1, "k": 1}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<NameBesideMaybeNamed>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<NameBesideMaybeNamed>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FirstK {
    k: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SecondK {
    k: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TwoFlattenedK {
    #[serde(flatten)]
    first: FirstK,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_second_flattened_struct_requiring_the_first_ones_key_agrees_with_serde() {
    let instances: [Value; 2] = [json!({"k": 1}), json!({})];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TwoFlattenedK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TwoFlattenedK>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenedKBesideOptionalK {
    #[serde(flatten)]
    first: Option<FirstK>,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_an_optional_flattened_structs_key_agrees_with_serde() {
    let instances: [Value; 2] = [json!({"k": 1}), json!({})];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlattenedKBesideOptionalK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlattenedKBesideOptionalK>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Nickname {
    nm: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasBesideNickname {
    #[serde(alias = "nm")]
    name: String,
    #[serde(flatten)]
    nickname: Nickname,
}

#[test]
fn a_flattened_struct_requiring_a_parent_alias_agrees_with_serde() {
    let instances: [Value; 3] = [
        json!({"name": "s", "nm": "t"}),
        json!({"nm": "t"}),
        json!({"name": "s"}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<AliasBesideNickname>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<AliasBesideNickname>(&instances);
    assert_eq!(expected, actual);
}

/// serde reads a `name`; the hand-written schema only requires it.
#[derive(Deserialize)]
#[expect(dead_code)]
struct HandWrittenName {
    name: String,
}

impl ToJsonSchema for HandWrittenName {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(schema_from_json(json!({"required": ["name"]})))
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NameBesideHandWritten {
    name: String,
    #[serde(flatten)]
    part: HandWrittenName,
}

#[test]
fn a_flattened_hand_written_part_requiring_a_parent_key_agrees_with_serde() {
    let instances: [Value; 2] = [json!({"name": "s"}), json!({})];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<NameBesideHandWritten>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<NameBesideHandWritten>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagNamed {
    t: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MaybeTagNamed {
    t: Option<String>,
    k: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedPayloads {
    Requires(TagNamed),
    Allows(MaybeTagNamed),
}

#[test]
fn an_internally_tagged_payload_requiring_the_tag_agrees_with_serde() {
    let instances: [Value; 5] = [
        json!({"t": "Requires"}),
        json!({"t": "Allows", "k": 1}),
        json!({"t": "Allows"}),
        json!({"t": "Requires", "k": 1}),
        json!({}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TaggedPayloads>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TaggedPayloads>(&instances);
    assert_eq!(expected, actual);
}

/// The keys serde hands a flattened field, read as a map and refused when they are fewer than
/// `MIN` or more than `MAX`; its schema says so with `minProperties` and `maxProperties`, written
/// as integers or, with `FLOAT`, as floats with a zero fraction.
#[derive(Deserialize)]
#[serde(try_from = "BTreeMap<String, Value>")]
struct Counted<const MIN: usize, const MAX: usize, const FLOAT: bool>;

impl<const MIN: usize, const MAX: usize, const FLOAT: bool> TryFrom<BTreeMap<String, Value>>
    for Counted<MIN, MAX, FLOAT>
{
    type Error = String;

    fn try_from(keys: BTreeMap<String, Value>) -> Result<Self, String> {
        if (MIN..=MAX).contains(&keys.len()) {
            Ok(Counted)
        } else {
            Err(format!("{} keys", keys.len()))
        }
    }
}

impl<const MIN: usize, const MAX: usize, const FLOAT: bool> ToJsonSchema
    for Counted<MIN, MAX, FLOAT>
{
    fn json_schema() -> ReverseCodeGenResult {
        let count = |count: usize| -> Value {
            let count: u32 = u32::try_from(count).expect("small count");
            if FLOAT {
                json!(f64::from(count))
            } else {
                json!(count)
            }
        };
        Ok(schema_from_json(json!({
            "minProperties": count(MIN),
            "maxProperties": count(MAX)
        })))
    }

    fn schema_id() -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// A parent with a required aliased `name` (`$alias`), open to other keys, flattening `$counted`.
macro_rules! alias_beside {
    ($parent:ident, $counted:ty) => {
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct $parent {
            #[serde(alias = "nm")]
            name: String,
            #[serde(flatten)]
            counted: $counted,
            #[serde(flatten)]
            rest: BTreeMap<String, Value>,
        }
    };
}

/// A parent with a required `name`, open to other keys, flattening `$counted`.
macro_rules! name_beside {
    ($parent:ident, $counted:ty) => {
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct $parent {
            name: String,
            #[serde(flatten)]
            counted: $counted,
            #[serde(flatten)]
            rest: BTreeMap<String, Value>,
        }
    };
}

alias_beside!(AliasBesideOneKey, Counted<1, 1, false>);
alias_beside!(AliasBesideOneKeyAsFloat, Counted<1, 1, true>);
name_beside!(NameBesideOneOrTwoKeysAsFloat, Counted<1, 2, true>);

/// A parent with an optional `name`, open to other keys, flattening a float count. Written out,
/// since a macro's `$name:ty` hides the `Option` from the derive.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalNameBesideAnyKeysAsFloat {
    name: Option<String>,
    #[serde(flatten)]
    counted: Counted<0, 5, true>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

/// Instances of a parent with a required aliased `name` with no, one and two keys beside the
/// name or the alias, and with both names.
fn alias_beside_counted_instances() -> [Value; 7] {
    [
        json!({"name": "s"}),
        json!({"nm": "s"}),
        json!({"name": "s", "a": 1}),
        json!({"nm": "s", "a": 1}),
        json!({"name": "s", "a": 1, "b": 2}),
        json!({"nm": "s", "a": 1, "b": 2}),
        json!({"name": "s", "nm": "t"}),
    ]
}

#[test]
fn a_flattened_count_beside_a_required_alias_agrees_with_serde() {
    let instances: [Value; 7] = alias_beside_counted_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<AliasBesideOneKey>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<AliasBesideOneKey>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_float_count_beside_a_required_alias_agrees_with_serde() {
    let instances: [Value; 7] = alias_beside_counted_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<AliasBesideOneKeyAsFloat>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<AliasBesideOneKeyAsFloat>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_float_count_beside_a_required_alias_counts_one_key_for_it() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"name": {"type": "string"}, "nm": {"type": "string"}},
        "allOf": [
            {"minProperties": 2, "maxProperties": 2},
            {"oneOf": [{"required": ["name"]}, {"required": ["nm"]}]}
        ]
    })));
    let actual: ReverseCodeGenResult = AliasBesideOneKeyAsFloat::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_float_count_beside_a_required_key_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"name": "s"}),
        json!({"name": "s", "a": 1}),
        json!({"name": "s", "a": 1, "b": 2}),
        json!({"name": "s", "a": 1, "b": 2, "c": 3}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<NameBesideOneOrTwoKeysAsFloat>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<NameBesideOneOrTwoKeysAsFloat>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_float_maximum_beside_an_optional_key_is_an_unflattenable_keyword() {
    let expected: ReverseCodeGenResult = Err(vec![ReverseCodeGenError::UnflattenableKeyword {
        keyword: "maxProperties".to_string(),
        keys: vec!["name".to_string()],
    }]);
    let actual: ReverseCodeGenResult = OptionalNameBesideAnyKeysAsFloat::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedFlattens {
    Requires {
        #[serde(flatten)]
        named: TagNamed,
    },
    Allows {
        #[serde(flatten)]
        named: MaybeTagNamed,
    },
    OptionallyRequires {
        #[serde(flatten)]
        named: Option<TagNamed>,
    },
}

#[test]
fn an_internally_tagged_struct_variant_flattening_the_tag_agrees_with_serde() {
    let instances: [Value; 6] = [
        json!({"t": "Requires"}),
        json!({"t": "Allows", "k": 1}),
        json!({"t": "Allows"}),
        json!({"t": "OptionallyRequires"}),
        json!({"t": "Requires", "k": 1}),
        json!({}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TaggedFlattens>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TaggedFlattens>(&instances);
    assert_eq!(expected, actual);
}

/// The targets with `unevaluatedProperties`, which a closed parent of an `allOf` part needs.
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// [`schema_verdicts`] on `targets` only.
fn schema_verdicts_on<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<bool>; 2]> {
    targets
        .iter()
        .map(|target: &TargetDialect| {
            let generated: GeneratedSchema = generated::<T>(*target);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [accepts(&model, instances), accepts(&document, instances)]
        })
        .collect()
}

/// [`serde_verdicts`] once per target in `targets`.
fn serde_verdicts_on<T: for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<bool>; 2]> {
    let verdicts: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    vec![[verdicts.clone(), verdicts]; targets.len()]
}

/// Instances with a `k`, without one and with a `k` of the wrong type.
fn k_instances() -> [Value; 3] {
    [json!({"k": 1}), json!({}), json!({"k": "s"})]
}

/// A struct that flattens [`FirstK`]: serde reads it with `deserialize_map`, which takes no key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningK {
    #[serde(flatten)]
    first: FirstK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKBesideSecondK {
    #[serde(flatten)]
    flattening: FlatteningK,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_a_key_a_flattening_struct_reads_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlatteningKBesideSecondK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlatteningKBesideSecondK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_struct_requiring_a_key_a_flattening_struct_reads_accepts_it() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"k": {"type": "integer", "minimum": 0, "maximum": 255}},
        "required": ["k"]
    })));
    let actual: ReverseCodeGenResult = FlatteningKBesideSecondK::json_schema();
    assert_eq!(expected, actual);
}

/// A `k` beside a flattened map: serde reads it with `deserialize_map`, which takes no key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KBesideMap {
    k: u8,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KBesideMapBesideSecondK {
    #[serde(flatten)]
    flattening: KBesideMap,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_a_key_a_struct_beside_a_map_reads_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<KBesideMapBesideSecondK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<KBesideMapBesideSecondK>(&instances);
    assert_eq!(expected, actual);
}

// The parent's own `k` is never handed to the flattened fields, however deep.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KBesideFlatteningK {
    k: u8,
    #[serde(flatten)]
    flattening: FlatteningK,
}

#[test]
fn a_flattening_struct_requiring_a_parent_key_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<KBesideFlatteningK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<KBesideFlatteningK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattening_struct_requiring_a_parent_key_rejects_every_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"k": {"type": "integer", "minimum": 0, "maximum": 255}},
        "required": ["k"],
        "allOf": [{"not": {}}]
    })));
    let actual: ReverseCodeGenResult = KBesideFlatteningK::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedFlatteningPayload {
    Requires {
        #[serde(flatten)]
        flattening: FlatteningTag,
    },
}

/// A struct that flattens [`TagNamed`].
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningTag {
    #[serde(flatten)]
    named: TagNamed,
}

#[test]
fn an_internally_tagged_variant_flattening_a_struct_requiring_the_tag_agrees_with_serde() {
    let instances: [Value; 3] = [
        json!({"t": "Requires"}),
        json!({"t": "Requires", "k": 1}),
        json!({}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TaggedFlatteningPayload>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TaggedFlatteningPayload>(&instances);
    assert_eq!(expected, actual);
}

/// A struct with an aliased `k`, so its schema is not a plain object and is not merged.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasedK {
    #[serde(alias = "z")]
    k: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasedKBesideSecondK {
    #[serde(flatten)]
    aliased: AliasedK,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasedKBesideSecondKAndMap {
    #[serde(flatten)]
    aliased: AliasedK,
    #[serde(flatten)]
    second: SecondK,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

/// Instances with a `k`, a `z`, both and neither.
fn aliased_k_instances() -> [Value; 5] {
    [
        json!({"k": 1}),
        json!({"z": 1}),
        json!({"z": 1, "k": 2}),
        json!({}),
        json!({"k": 1, "x": 2}),
    ]
}

#[test]
fn a_flattened_struct_requiring_a_key_an_aliased_struct_takes_agrees_with_serde() {
    let instances: [Value; 5] = aliased_k_instances();
    let expected: Vec<[Vec<bool>; 2]> =
        serde_verdicts_on::<AliasedKBesideSecondK>(&UNEVALUATED_TARGETS, &instances);
    let actual: Vec<[Vec<bool>; 2]> =
        schema_verdicts_on::<AliasedKBesideSecondK>(&UNEVALUATED_TARGETS, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_struct_requiring_a_key_an_aliased_struct_takes_beside_a_map_agrees_with_serde() {
    let instances: [Value; 5] = aliased_k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<AliasedKBesideSecondKAndMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<AliasedKBesideSecondKAndMap>(&instances);
    assert_eq!(expected, actual);
}

/// A struct whose alias `k` is the key a later flattened struct requires.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasK {
    #[serde(alias = "k")]
    z: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasKBesideSecondKAndMap {
    #[serde(flatten)]
    aliased: AliasK,
    #[serde(flatten)]
    second: SecondK,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn a_flattened_struct_requiring_an_alias_an_earlier_struct_takes_agrees_with_serde() {
    let instances: [Value; 5] = aliased_k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<AliasKBesideSecondKAndMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<AliasKBesideSecondKAndMap>(&instances);
    assert_eq!(expected, actual);
}

/// A newtype of [`FirstK`]: serde reads it under `#[serde(flatten)]` as `FirstK`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewFirstK(FirstK);

/// A transparent wrapper of [`FirstK`].
#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentFirstK {
    first: FirstK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct WrappedKBesideSecondK {
    #[serde(flatten)]
    newtype: NewFirstK,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TransparentKBesideSecondK {
    #[serde(flatten)]
    transparent: TransparentFirstK,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BoxedKBesideSecondK {
    #[serde(flatten)]
    boxed: Box<FirstK>,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_a_key_a_wrapper_takes_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    // A newtype's flattened schema is a `$ref` part, which a closed parent closes with
    // `unevaluatedProperties`.
    assert_eq!(
        serde_verdicts_on::<WrappedKBesideSecondK>(&UNEVALUATED_TARGETS, &instances),
        schema_verdicts_on::<WrappedKBesideSecondK>(&UNEVALUATED_TARGETS, &instances)
    );
    assert_eq!(
        serde_verdicts_on::<TransparentKBesideSecondK>(&UNEVALUATED_TARGETS, &instances),
        schema_verdicts_on::<TransparentKBesideSecondK>(&UNEVALUATED_TARGETS, &instances)
    );
    assert_eq!(
        serde_verdicts::<BoxedKBesideSecondK>(&instances),
        schema_verdicts::<BoxedKBesideSecondK>(&instances)
    );
}

// A count after a flattening struct sees the keys that struct reads, as serde hands them on.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKBesideOneKey {
    #[serde(flatten)]
    flattening: FlatteningK,
    #[serde(flatten)]
    counted: Counted<1, 1, false>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn a_flattened_count_after_a_flattening_struct_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlatteningKBesideOneKey>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlatteningKBesideOneKey>(&instances);
    assert_eq!(expected, actual);
}

// A count after a struct that takes `k`, so the count never sees it.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FirstKBesideOneKey {
    #[serde(flatten)]
    first: FirstK,
    #[serde(flatten)]
    counted: Counted<1, 1, false>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn a_flattened_count_after_a_struct_taking_a_key_agrees_with_serde() {
    let instances: [Value; 5] = [
        json!({"k": 1}),
        json!({"k": 1, "a": 2}),
        json!({"k": 1, "a": 2, "b": 3}),
        json!({"a": 2}),
        json!({}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FirstKBesideOneKey>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FirstKBesideOneKey>(&instances);
    assert_eq!(expected, actual);
}

/// Two required fields, each the other's alias, beside a count. serde's derive reads each name
/// as the first field only, so its match has arms it never reaches.
#[expect(unreachable_patterns)]
mod cross_aliases {
    use super::Counted;
    use json_schema_rs_macro::ToJsonSchema;
    use serde::Deserialize;
    use serde_json::Value;
    use std::collections::BTreeMap;

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub(super) struct CrossAliasesBesideOneKey {
        #[serde(alias = "b")]
        a: String,
        #[serde(alias = "a")]
        b: String,
        #[serde(flatten)]
        counted: Counted<1, 1, false>,
        #[serde(flatten)]
        rest: BTreeMap<String, Value>,
    }
}

#[test]
fn a_flattened_count_beside_overlapping_required_aliases_is_an_unflattenable_keyword() {
    let actual: ReverseCodeGenResult = cross_aliases::CrossAliasesBesideOneKey::json_schema();
    let errors: Vec<ReverseCodeGenError> = actual.expect_err("unflattenable count");
    assert!(
        errors
            .iter()
            .all(|error| matches!(error, ReverseCodeGenError::UnflattenableKeyword { .. })),
        "{errors:?}"
    );
}

// An externally tagged enum takes the key of the variant it reads (any name or alias of a
// variant serde reads), an adjacently tagged one its tag and content.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalK {
    #[serde(rename = "k")]
    K(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKBesideSecondK {
    #[serde(flatten)]
    external: ExternalK,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_an_external_variant_key_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<ExternalKBesideSecondK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<ExternalKBesideSecondK>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalKOrJ {
    #[serde(rename = "k")]
    K(u8),
    J(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideSecondK {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    second: SecondK,
}

/// For every target, the [`ReverseCodeGenError::FlattenKeyOrder`] errors generating `T`
/// reports. Drafts 4-7 also report the parent's `unevaluatedProperties`, which they lack.
fn errors_on_every_target<T: ToJsonSchema>() -> Vec<Vec<ReverseCodeGenError>> {
    EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| {
            SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<T>()
            .err()
            .unwrap_or_default()
            .into_iter()
            .filter(|error: &ReverseCodeGenError| {
                matches!(error, ReverseCodeGenError::FlattenKeyOrder { .. })
            })
            .collect()
        })
        .collect()
}

/// [`ReverseCodeGenError::FlattenKeyOrder`] for the enum `field` of `parent` and `keys`.
fn key_order(parent: &str, field: &str, keys: &[&str]) -> ReverseCodeGenError {
    ReverseCodeGenError::FlattenKeyOrder {
        parent: parent.to_string(),
        field: field.to_string(),
        keys: keys.iter().map(|key: &&str| (*key).to_string()).collect(),
    }
}

/// [`key_order`] for `parent`, `field` and `keys`, once per target.
fn key_order_on_every_target(
    parent: &str,
    field: &str,
    keys: &[&str],
) -> Vec<Vec<ReverseCodeGenError>> {
    vec![vec![key_order(parent, field, keys)]; EVERY_TARGET.len()]
}

// serde reads `{"J": 1, "k": 1}` into `ExternalKOrJBesideSecondK` when `J` comes first (as in a
// sorted `serde_json::Value`) and rejects it when `k` does, as the enum then takes `k`: no
// schema agrees with serde, so the derive reports the keys.
#[test]
fn serde_reads_a_multi_variant_external_enum_beside_a_struct_by_key_order() {
    let expected: [bool; 3] = [true, false, true];
    let actual: [bool; 3] = [
        serde_json::from_str::<ExternalKOrJBesideSecondK>(r#"{"J": 1, "k": 1}"#).is_ok(),
        serde_json::from_str::<ExternalKOrJBesideSecondK>(r#"{"k": 1, "J": 1}"#).is_ok(),
        ExternalKOrJBesideSecondK::deserialize(&json!({"k": 1, "J": 1})).is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_struct_requiring_a_key_of_a_multi_variant_external_enum_is_a_key_order_error() {
    let expected: Vec<Vec<ReverseCodeGenError>> =
        key_order_on_every_target("ExternalKOrJBesideSecondK", "external", &["k"]);
    let actual: Vec<Vec<ReverseCodeGenError>> =
        errors_on_every_target::<ExternalKOrJBesideSecondK>();
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_struct_requiring_a_key_of_a_multi_variant_external_enum_reports_it_in_the_model() {
    let expected: ReverseCodeGenResult = Err(vec![key_order(
        "ExternalKOrJBesideSecondK",
        "external",
        &["k"],
    )]);
    let actual: ReverseCodeGenResult = ExternalKOrJBesideSecondK::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalExternalKOrJBesideSecondK {
    #[serde(flatten)]
    external: Option<ExternalKOrJ>,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideOptionalSecondK {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    second: Option<SecondK>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MaybeK {
    k: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideMaybeK {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    second: MaybeK,
}

// Whether either field is an `Option`, or the key optional, the enum takes the key it finds
// first, so the order still decides.
#[test]
fn an_optional_or_optionally_keyed_reader_of_a_multi_variant_external_enums_key_is_a_key_order_error()
 {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target("OptionalExternalKOrJBesideSecondK", "external", &["k"]),
        key_order_on_every_target("ExternalKOrJBesideOptionalSecondK", "external", &["k"]),
        key_order_on_every_target("ExternalKOrJBesideMaybeK", "external", &["k"]),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<OptionalExternalKOrJBesideSecondK>(),
        errors_on_every_target::<ExternalKOrJBesideOptionalSecondK>(),
        errors_on_every_target::<ExternalKOrJBesideMaybeK>(),
    ];
    assert_eq!(expected, actual);
}

// A reader before the enum that takes nothing (a struct that flattens) reads every key before
// the enum takes one, in either order.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKBesideExternalKOrJ {
    #[serde(flatten)]
    first: FlatteningK,
    #[serde(flatten)]
    external: ExternalKOrJ,
}

// A map before the enum likewise reads every key first.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBesideExternalKOrJ {
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
    #[serde(flatten)]
    external: ExternalKOrJ,
}

#[test]
fn an_earlier_reader_of_a_multi_variant_external_enums_key_is_no_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![vec![]; EVERY_TARGET.len()]; 2];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<FlatteningKBesideExternalKOrJ>(),
        errors_on_every_target::<MapBesideExternalKOrJ>(),
    ];
    assert_eq!(expected, actual);
}

/// Whether serde reads `T` from each text, and from the text with its two keys swapped.
fn serde_in_either_order<T: for<'de> Deserialize<'de>>(texts: &[[&str; 2]]) -> Vec<[bool; 2]> {
    texts
        .iter()
        .map(|pair: &[&str; 2]| pair.map(|text: &str| serde_json::from_str::<T>(text).is_ok()))
        .collect()
}

// serde gives an earlier reader every key, so only the enum's own choice of key decides; the
// parent ignores the key after the first, and the schema types each one present (see
// `any_variant_key`), stricter than serde where the key after the first holds a value its
// variant rejects.
#[test]
fn serde_reads_a_multi_variant_external_enum_after_an_earlier_reader_in_either_order() {
    let texts: [[&str; 2]; 3] = [
        [r#"{"k": 1, "J": 1}"#, r#"{"J": 1, "k": 1}"#],
        [r#"{"k": "s", "J": 1}"#, r#"{"J": 1, "k": "s"}"#],
        [r#"{"J": "s"}"#, r#"{"J": "s"}"#],
    ];
    let expected: Vec<Vec<[bool; 2]>> = vec![
        vec![[true, true], [false, false], [false, false]],
        vec![[true, true], [false, false], [false, false]],
    ];
    let actual: Vec<Vec<[bool; 2]>> = vec![
        serde_in_either_order::<FlatteningKBesideExternalKOrJ>(&texts),
        serde_in_either_order::<MapBesideExternalKOrJ>(&texts),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_earlier_reader_of_a_multi_variant_external_enums_key_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"k": 1, "J": 1}),
        json!({"k": "s", "J": 1}),
        json!({"J": "s"}),
        json!({}),
    ];
    let expected: Vec<Vec<[Vec<bool>; 2]>> = vec![
        serde_verdicts::<FlatteningKBesideExternalKOrJ>(&instances),
        serde_verdicts::<MapBesideExternalKOrJ>(&instances),
    ];
    let actual: Vec<Vec<[Vec<bool>; 2]>> = vec![
        schema_verdicts::<FlatteningKBesideExternalKOrJ>(&instances),
        schema_verdicts::<MapBesideExternalKOrJ>(&instances),
    ];
    assert_eq!(expected, actual);
}

/// For every target, serde's verdict on each instance when it is the same in every order of
/// the instance's keys (read from text), or `None` when the order decides, once for the model
/// and once for the document.
fn serde_verdicts_in_every_order<T: for<'de> Deserialize<'de>>(
    instances: &[Value],
) -> Vec<[Vec<Option<bool>>; 2]> {
    let verdicts: Vec<Option<bool>> = instances
        .iter()
        .map(|instance: &Value| {
            let reads: BTreeSet<bool> = key_orders(instance)
                .iter()
                .map(|text: &String| serde_json::from_str::<T>(text).is_ok())
                .collect();
            (reads.len() == 1).then(|| reads.contains(&true))
        })
        .collect();
    vec![[verdicts.clone(), verdicts]; EVERY_TARGET.len()]
}

/// Every order of `instance`'s keys, as JSON text.
fn key_orders(instance: &Value) -> Vec<String> {
    let members: Vec<String> = instance
        .as_object()
        .expect("an object")
        .iter()
        .map(|(key, value): (&String, &Value)| format!("{}:{value}", Value::String(key.clone())))
        .collect();
    let mut orders: Vec<Vec<String>> = vec![Vec::new()];
    for member in &members {
        orders = orders
            .into_iter()
            .flat_map(|order: Vec<String>| {
                (0..=order.len()).map(move |at: usize| {
                    let mut next: Vec<String> = order.clone();
                    next.insert(at, member.clone());
                    next
                })
            })
            .collect();
    }
    orders
        .into_iter()
        .map(|order: Vec<String>| format!("{{{}}}", order.join(",")))
        .collect()
}

/// [`schema_verdicts`] as [`serde_verdicts_in_every_order`] gives them.
fn schema_verdicts_in_every_order<T: ToJsonSchema>(
    instances: &[Value],
) -> Vec<[Vec<Option<bool>>; 2]> {
    schema_verdicts::<T>(instances)
        .into_iter()
        .map(|verdicts: [Vec<bool>; 2]| {
            verdicts.map(|each: Vec<bool>| each.into_iter().map(Some).collect())
        })
        .collect()
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KAndJ {
    k: u8,
    #[serde(rename = "J")]
    j: u8,
}

// A later struct requiring every key the enum may see: the enum takes one whenever one is there,
// so serde rejects every object in every order, and the order decides nothing.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideKAndJ {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    second: KAndJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedK {
    A { k: u8 },
}

// An `Option` of an internally tagged enum before the enum reads a buffered copy of every key
// first.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalTaggedKBesideExternalKOrJ {
    #[serde(flatten)]
    tagged: Option<TaggedK>,
    #[serde(flatten)]
    external: ExternalKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningOptionalK {
    #[serde(flatten)]
    first: Option<FirstK>,
}

// A struct that flattens an `Option` before the enum likewise reads every key first.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningOptionalKBesideExternalKOrJ {
    #[serde(flatten)]
    flattening: FlatteningOptionalK,
    #[serde(flatten)]
    external: ExternalKOrJ,
}

#[test]
fn a_multi_variant_external_enum_whose_key_order_decides_nothing_is_no_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![vec![]; EVERY_TARGET.len()]; 3];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<ExternalKOrJBesideKAndJ>(),
        errors_on_every_target::<OptionalTaggedKBesideExternalKOrJ>(),
        errors_on_every_target::<FlatteningOptionalKBesideExternalKOrJ>(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_external_enum_before_a_struct_requiring_all_its_keys_agrees_with_serde() {
    let instances: [Value; 5] = [
        json!({"k": 1, "J": 1}),
        json!({"k": 1}),
        json!({"J": 1}),
        json!({"k": "s", "J": 1}),
        json!({}),
    ];
    let expected: Vec<[Vec<Option<bool>>; 2]> =
        serde_verdicts_in_every_order::<ExternalKOrJBesideKAndJ>(&instances);
    let actual: Vec<[Vec<Option<bool>>; 2]> =
        schema_verdicts_in_every_order::<ExternalKOrJBesideKAndJ>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_internally_tagged_enum_before_a_multi_variant_external_enum_agrees_with_serde() {
    let instances: [Value; 7] = [
        json!({"t": "A", "k": 1, "J": 1}),
        json!({"k": 1, "J": 1}),
        json!({"t": "A", "k": 1}),
        json!({"t": "B", "J": 1}),
        json!({"t": "A", "J": "s"}),
        json!({"t": "A"}),
        json!({}),
    ];
    let expected: Vec<[Vec<Option<bool>>; 2]> =
        serde_verdicts_in_every_order::<OptionalTaggedKBesideExternalKOrJ>(&instances);
    let actual: Vec<[Vec<Option<bool>>; 2]> =
        schema_verdicts_in_every_order::<OptionalTaggedKBesideExternalKOrJ>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_flattening_an_option_before_a_multi_variant_external_enum_agrees_with_serde() {
    let instances: [Value; 6] = [
        json!({"k": 1, "J": 1}),
        json!({"k": 1}),
        json!({"J": 1}),
        json!({"J": "s"}),
        json!({"z": 1}),
        json!({}),
    ];
    let expected: Vec<[Vec<Option<bool>>; 2]> =
        serde_verdicts_in_every_order::<FlatteningOptionalKBesideExternalKOrJ>(&instances);
    let actual: Vec<[Vec<Option<bool>>; 2]> =
        schema_verdicts_in_every_order::<FlatteningOptionalKBesideExternalKOrJ>(&instances);
    assert_eq!(expected, actual);
}

// A map, or a part that reads the map whole (an untagged enum), may read any key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideMap {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedX {
    X { x: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideUntagged {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    untagged: UntaggedX,
}

#[test]
fn a_map_or_whole_map_reader_beside_a_multi_variant_external_enum_is_a_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target("ExternalKOrJBesideMap", "external", &["J", "k"]),
        key_order_on_every_target("ExternalKOrJBesideUntagged", "external", &["J", "k"]),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<ExternalKOrJBesideMap>(),
        errors_on_every_target::<ExternalKOrJBesideUntagged>(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn serde_reads_a_multi_variant_external_enum_beside_a_map_by_key_order() {
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [
        serde_json::from_str::<ExternalKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<ExternalKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

// Two such enums sharing a key each leave it to the other; the first is reported (the later one
// counts the first one's keys as taken).
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalKOrI {
    #[serde(rename = "k")]
    K(u8),
    I(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideExternalKOrI {
    #[serde(flatten)]
    first: ExternalKOrJ,
    #[serde(flatten)]
    second: ExternalKOrI,
}

#[test]
fn two_multi_variant_external_enums_sharing_a_key_are_a_key_order_error() {
    let expected: Vec<Vec<ReverseCodeGenError>> =
        key_order_on_every_target("ExternalKOrJBesideExternalKOrI", "first", &["k"]);
    let actual: Vec<Vec<ReverseCodeGenError>> =
        errors_on_every_target::<ExternalKOrJBesideExternalKOrI>();
    assert_eq!(expected, actual);
}

// The error reaches every parent: through a wrapper the enum is read as, and from a struct
// variant or a flattened struct that holds the order-dependent pair.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewExternalKOrJ(ExternalKOrJ);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct WrappedExternalKOrJBesideSecondK {
    #[serde(flatten)]
    external: NewExternalKOrJ,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BoxedExternalKOrJBesideSecondK {
    #[serde(flatten)]
    external: Box<ExternalKOrJ>,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedExternalKOrJBesideSecondK {
    V {
        #[serde(flatten)]
        external: ExternalKOrJ,
        #[serde(flatten)]
        second: SecondK,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningExternalKOrJBesideSecondK {
    name: String,
    #[serde(flatten)]
    inner: ExternalKOrJBesideSecondK,
}

#[test]
fn a_wrapped_or_nested_multi_variant_external_enum_beside_its_keys_reader_is_a_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target("WrappedExternalKOrJBesideSecondK", "external", &["k"]),
        key_order_on_every_target("BoxedExternalKOrJBesideSecondK", "external", &["k"]),
        key_order_on_every_target("TaggedExternalKOrJBesideSecondK::V", "external", &["k"]),
        // The pair is inside the flattened struct, which reports it; `name` reads neither key.
        key_order_on_every_target("ExternalKOrJBesideSecondK", "external", &["k"]),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<WrappedExternalKOrJBesideSecondK>(),
        errors_on_every_target::<BoxedExternalKOrJBesideSecondK>(),
        errors_on_every_target::<TaggedExternalKOrJBesideSecondK>(),
        errors_on_every_target::<FlatteningExternalKOrJBesideSecondK>(),
    ];
    assert_eq!(expected, actual);
}

// No other field reads the enum's keys: a second key is an unknown key, rejected in any order.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SecondX {
    x: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideSecondX {
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    second: SecondX,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalIOrH {
    I(u8),
    H(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrJBesideExternalIOrH {
    #[serde(flatten)]
    first: ExternalKOrJ,
    #[serde(flatten)]
    second: ExternalIOrH,
}

#[test]
fn a_multi_variant_external_enum_whose_keys_nothing_else_reads_has_no_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![Vec::new(); 6]; 2];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<ExternalKOrJBesideSecondX>(),
        errors_on_every_target::<ExternalKOrJBesideExternalIOrH>(),
    ];
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct LoneExternalKOrJ {
    #[serde(flatten)]
    external: ExternalKOrJ,
}

#[test]
fn a_lone_multi_variant_external_enum_agrees_with_serde() {
    let instances: [Value; 5] = [
        json!({"k": 1}),
        json!({"J": 1}),
        json!({}),
        json!({"k": "s"}),
        json!({"J": "s"}),
    ];
    let expected: Vec<[Vec<bool>; 2]> =
        serde_verdicts_on::<LoneExternalKOrJ>(&UNEVALUATED_TARGETS, &instances);
    let actual: Vec<[Vec<bool>; 2]> =
        schema_verdicts_on::<LoneExternalKOrJ>(&UNEVALUATED_TARGETS, &instances);
    assert_eq!(expected, actual);
}

// The parent's own field takes `k` before the enum sees it, so the enum can only read `J`, and
// a map beside it changes nothing.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KBesideExternalKOrJBesideMap {
    k: u8,
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

// An earlier struct takes `k` the same way.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FirstKBesideExternalKOrJBesideMap {
    #[serde(flatten)]
    first: FirstK,
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

fn one_seen_key_instances() -> [Value; 5] {
    [
        json!({"k": 1, "J": 1}),
        json!({"k": 1}),
        json!({"J": 1}),
        json!({"k": 1, "J": "s"}),
        json!({}),
    ]
}

#[test]
fn a_multi_variant_external_enum_seeing_one_key_beside_a_map_agrees_with_serde() {
    let instances: [Value; 5] = one_seen_key_instances();
    assert_eq!(
        serde_verdicts_on::<KBesideExternalKOrJBesideMap>(&UNEVALUATED_TARGETS, &instances),
        schema_verdicts_on::<KBesideExternalKOrJBesideMap>(&UNEVALUATED_TARGETS, &instances)
    );
    assert_eq!(
        serde_verdicts_on::<FirstKBesideExternalKOrJBesideMap>(&UNEVALUATED_TARGETS, &instances),
        schema_verdicts_on::<FirstKBesideExternalKOrJBesideMap>(&UNEVALUATED_TARGETS, &instances)
    );
}

#[test]
fn a_multi_variant_external_enum_seeing_one_key_beside_a_map_has_no_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![Vec::new(); 6]; 2];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<KBesideExternalKOrJBesideMap>(),
        errors_on_every_target::<FirstKBesideExternalKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

/// A struct that flattens [`ExternalKOrJ`]. It reads its parent's map whole and takes no key,
/// while the enum takes the first of `k` and `J` from the struct's own copy, so every other
/// reader of the parent still sees both keys.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKOrJ {
    #[serde(flatten)]
    external: ExternalKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKOrJBesideMap {
    #[serde(flatten)]
    inner: FlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKOrJBesideSecondK {
    #[serde(flatten)]
    inner: FlatteningKOrJ,
    #[serde(flatten)]
    second: SecondK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKBesideFlatteningKOrJ {
    #[serde(flatten)]
    first: FlatteningK,
    #[serde(flatten)]
    inner: FlatteningKOrJ,
}

/// [`FlatteningKOrJ`] one level deeper.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningFlatteningKOrJ {
    #[serde(flatten)]
    inner: FlatteningKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningFlatteningKOrJBesideMap {
    #[serde(flatten)]
    outer: FlatteningFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_a_multi_variant_external_enum_nested_in_a_flattened_struct_by_key_order() {
    let expected: [bool; 6] = [true, false, false, true, true, false];
    let actual: [bool; 6] = [
        serde_json::from_str::<FlatteningKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<FlatteningKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
        serde_json::from_str::<FlatteningKOrJBesideSecondK>(r#"{"J": "s", "k": 1}"#).is_ok(),
        serde_json::from_str::<FlatteningKOrJBesideSecondK>(r#"{"k": 1, "J": "s"}"#).is_ok(),
        serde_json::from_str::<FlatteningFlatteningKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<FlatteningFlatteningKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

// The outer parent reports the nested enum by the path of flattened fields down to it, beside a
// later map, a later struct, an earlier struct-that-flattens reading `k`, and two levels deep.
#[test]
fn a_multi_variant_external_enum_nested_in_a_flattened_struct_beside_its_keys_reader_is_a_key_order_error()
 {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target("FlatteningKOrJBesideMap", "inner.external", &["J", "k"]),
        key_order_on_every_target("FlatteningKOrJBesideSecondK", "inner.external", &["k"]),
        key_order_on_every_target("FlatteningKBesideFlatteningKOrJ", "inner.external", &["k"]),
        key_order_on_every_target(
            "FlatteningFlatteningKOrJBesideMap",
            "outer.inner.external",
            &["J", "k"],
        ),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<FlatteningKOrJBesideMap>(),
        errors_on_every_target::<FlatteningKOrJBesideSecondK>(),
        errors_on_every_target::<FlatteningKBesideFlatteningKOrJ>(),
        errors_on_every_target::<FlatteningFlatteningKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// The outer parent's own field, or an earlier struct, takes `k` before the nested enum can see
// it; or the flattened struct's own field does. The enum then sees only `J`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KBesideFlatteningKOrJBesideMap {
    k: u8,
    #[serde(flatten)]
    inner: FlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FirstKBesideFlatteningKOrJBesideMap {
    #[serde(flatten)]
    first: FirstK,
    #[serde(flatten)]
    inner: FlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct KBesideExternalKOrJ {
    k: u8,
    #[serde(flatten)]
    external: ExternalKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKBesideKOrJBesideMap {
    #[serde(flatten)]
    inner: KBesideExternalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

#[test]
fn a_multi_variant_external_enum_nested_in_a_flattened_struct_seeing_one_key_has_no_key_order_error()
 {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![Vec::new(); 6]; 3];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<KBesideFlatteningKOrJBesideMap>(),
        errors_on_every_target::<FirstKBesideFlatteningKOrJBesideMap>(),
        errors_on_every_target::<FlatteningKBesideKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "lowercase")]
#[expect(dead_code)]
enum ExternalAliasedK {
    #[serde(alias = "k")]
    J(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalAliasedKBesideSecondK {
    #[serde(flatten)]
    external: ExternalAliasedK,
    #[serde(flatten)]
    second: SecondK,
}

// One variant with an alias has two keys, and serde takes whichever it finds first.
#[test]
fn a_flattened_struct_requiring_an_external_variant_alias_is_a_key_order_error() {
    let expected: Vec<Vec<ReverseCodeGenError>> =
        key_order_on_every_target("ExternalAliasedKBesideSecondK", "external", &["k"]);
    let actual: Vec<Vec<ReverseCodeGenError>> =
        errors_on_every_target::<ExternalAliasedKBesideSecondK>();
    assert_eq!(expected, actual);
}

#[test]
fn serde_reads_an_aliased_external_variant_beside_a_struct_by_key_order() {
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [
        serde_json::from_str::<ExternalAliasedKBesideSecondK>(r#"{"j": 1, "k": 1}"#).is_ok(),
        serde_json::from_str::<ExternalAliasedKBesideSecondK>(r#"{"k": 1, "j": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

// A variant serde never reads takes no key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalSkippedK {
    #[serde(rename = "k", skip_deserializing)]
    K(u8),
    J(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalSkippedKBesideSecondK {
    #[serde(flatten)]
    external: ExternalSkippedK,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_a_skipped_variant_key_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"J": 1, "k": 1}),
        json!({"k": 1}),
        json!({"J": 1}),
        json!({}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<ExternalSkippedKBesideSecondK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<ExternalSkippedKBesideSecondK>(&instances);
    assert_eq!(expected, actual);
}

// An enum with an untagged variant reads a buffered copy of the map and takes no key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalKOrUntagged {
    #[serde(rename = "k")]
    K(u8),
    #[serde(untagged)]
    U(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalKOrUntaggedBesideSecondK {
    #[serde(flatten)]
    external: ExternalKOrUntagged,
    #[serde(flatten)]
    second: SecondK,
}

#[test]
fn a_flattened_struct_requiring_a_key_an_enum_with_an_untagged_variant_reads_agrees_with_serde() {
    let instances: [Value; 3] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> =
        serde_verdicts_on::<ExternalKOrUntaggedBesideSecondK>(&UNEVALUATED_TARGETS, &instances);
    let actual: Vec<[Vec<bool>; 2]> =
        schema_verdicts_on::<ExternalKOrUntaggedBesideSecondK>(&UNEVALUATED_TARGETS, &instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum Adjacent {
    A(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SecondT {
    t: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SecondC {
    c: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AdjacentBesideSecondT {
    #[serde(flatten)]
    adjacent: Adjacent,
    #[serde(flatten)]
    second: SecondT,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AdjacentBesideSecondC {
    #[serde(flatten)]
    adjacent: Adjacent,
    #[serde(flatten)]
    second: SecondC,
}

#[test]
fn a_flattened_struct_requiring_an_adjacent_tag_or_content_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"t": "A", "c": 1}),
        json!({"t": "A"}),
        json!({"c": 1}),
        json!({}),
    ];
    assert_eq!(
        serde_verdicts_on::<AdjacentBesideSecondT>(&UNEVALUATED_TARGETS, &instances),
        schema_verdicts_on::<AdjacentBesideSecondT>(&UNEVALUATED_TARGETS, &instances)
    );
    assert_eq!(
        serde_verdicts_on::<AdjacentBesideSecondC>(&UNEVALUATED_TARGETS, &instances),
        schema_verdicts_on::<AdjacentBesideSecondC>(&UNEVALUATED_TARGETS, &instances)
    );
}

// An internally tagged or untagged enum reads a buffered copy of the map, so an externally
// tagged enum flattened in one of its variants takes its key from that copy, and every other
// reader of the parent still sees both keys: serde reads the parent by key order, as when the
// enum is nested in a flattened struct. The internal tag is taken out of the copy first.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalFlatteningKOrJ {
    V {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalFlatteningKOrJBesideMap {
    #[serde(flatten)]
    t: InternalFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedFlatteningKOrJ {
    V {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedFlatteningKOrJBesideMap {
    #[serde(flatten)]
    u: UntaggedFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_a_multi_variant_external_enum_in_an_internal_or_untagged_variant_by_key_order() {
    let expected: [bool; 4] = [true, false, true, false];
    let actual: [bool; 4] = [
        serde_json::from_str::<InternalFlatteningKOrJBesideMap>(r#"{"t": "V", "J": 1, "k": "s"}"#)
            .is_ok(),
        serde_json::from_str::<InternalFlatteningKOrJBesideMap>(r#"{"t": "V", "k": "s", "J": 1}"#)
            .is_ok(),
        serde_json::from_str::<UntaggedFlatteningKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<UntaggedFlatteningKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_external_enum_in_an_internal_or_untagged_variant_beside_a_map_is_a_key_order_error()
 {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target("InternalFlatteningKOrJBesideMap", "t.V.e", &["J", "k"]),
        key_order_on_every_target("UntaggedFlatteningKOrJBesideMap", "u.V.e", &["J", "k"]),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<InternalFlatteningKOrJBesideMap>(),
        errors_on_every_target::<UntaggedFlatteningKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_external_enum_in_an_internal_variant_beside_a_map_reports_it_in_the_model() {
    let expected: ReverseCodeGenResult = Err(vec![key_order(
        "InternalFlatteningKOrJBesideMap",
        "t.V.e",
        &["J", "k"],
    )]);
    let actual: ReverseCodeGenResult = InternalFlatteningKOrJBesideMap::json_schema();
    assert_eq!(expected, actual);
}

// Without another reader of the parent, the enum's keys left over are unknown keys.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct LoneInternalFlatteningKOrJ {
    #[serde(flatten)]
    t: InternalFlatteningKOrJ,
}

#[test]
fn a_multi_variant_external_enum_in_an_internal_variant_with_no_other_reader_has_no_key_order_error()
 {
    let expected: Vec<Vec<ReverseCodeGenError>> = vec![Vec::new(); EVERY_TARGET.len()];
    let actual: Vec<Vec<ReverseCodeGenError>> =
        errors_on_every_target::<LoneInternalFlatteningKOrJ>();
    assert_eq!(expected, actual);
}

// Several variants, of every shape, of which one holds the enum: only that one is reported. A
// newtype variant holding a struct that flattens the enum is reported by its variant too, and a
// variant holding the enum itself ends the walk.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalManyVariants {
    A,
    B {
        b: u8,
    },
    C(Named),
    V {
        b: u8,
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
    W(Box<InternalManyVariants>),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalManyVariantsBesideMap {
    #[serde(flatten)]
    t: InternalManyVariants,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedManyVariants {
    A(u8),
    B {
        b: u8,
    },
    C(Named),
    D(u8, u8),
    V {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
    N(FlatteningKOrJ),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedManyVariantsBesideMap {
    #[serde(flatten)]
    u: UntaggedManyVariants,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalNewtypeFlatteningKOrJ {
    N(FlatteningKOrJ),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalNewtypeFlatteningKOrJBesideMap {
    #[serde(flatten)]
    t: InternalNewtypeFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_a_multi_variant_external_enum_in_one_of_many_variants_by_key_order() {
    let expected: [bool; 6] = [true, false, true, false, true, false];
    let actual: [bool; 6] = [
        serde_json::from_str::<InternalManyVariantsBesideMap>(
            r#"{"t": "V", "b": 1, "J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<InternalManyVariantsBesideMap>(
            r#"{"t": "V", "b": 1, "k": "s", "J": 1}"#,
        )
        .is_ok(),
        serde_json::from_str::<UntaggedManyVariantsBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<UntaggedManyVariantsBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
        serde_json::from_str::<InternalNewtypeFlatteningKOrJBesideMap>(
            r#"{"t": "N", "J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<InternalNewtypeFlatteningKOrJBesideMap>(
            r#"{"t": "N", "k": "s", "J": 1}"#,
        )
        .is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_external_enum_in_one_of_many_variants_beside_a_map_is_a_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target("InternalManyVariantsBesideMap", "t.V.e", &["J", "k"]),
        EVERY_TARGET
            .iter()
            .map(|_| {
                vec![
                    key_order("UntaggedManyVariantsBesideMap", "u.V.e", &["J", "k"]),
                    key_order("UntaggedManyVariantsBesideMap", "u.N.external", &["J", "k"]),
                ]
            })
            .collect(),
        key_order_on_every_target(
            "InternalNewtypeFlatteningKOrJBesideMap",
            "t.N.external",
            &["J", "k"],
        ),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<InternalManyVariantsBesideMap>(),
        errors_on_every_target::<UntaggedManyVariantsBesideMap>(),
        errors_on_every_target::<InternalNewtypeFlatteningKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// The variant's own field takes `k`, or the internal tag is the enum's other key: the enum then
// sees only `J`, and serde reads either order. An untagged variant reads the tag too, so there
// the enum sees both.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalKBesideKOrJ {
    V {
        k: String,
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalKBesideKOrJBesideMap {
    #[serde(flatten)]
    t: InternalKBesideKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalTOrJ {
    #[serde(rename = "t")]
    T(u8),
    J(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalFlatteningTOrJ {
    V {
        #[serde(flatten)]
        e: ExternalTOrJ,
    },
    #[serde(untagged)]
    W {
        #[serde(flatten)]
        f: ExternalTOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalFlatteningTOrJBesideMap {
    #[serde(flatten)]
    t: InternalFlatteningTOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_an_internal_variant_whose_enum_sees_one_key_in_any_order() {
    let expected: [bool; 6] = [true, true, true, true, true, false];
    let actual: [bool; 6] = [
        serde_json::from_str::<InternalKBesideKOrJBesideMap>(r#"{"t": "V", "J": 1, "k": "s"}"#)
            .is_ok(),
        serde_json::from_str::<InternalKBesideKOrJBesideMap>(r#"{"t": "V", "k": "s", "J": 1}"#)
            .is_ok(),
        serde_json::from_str::<InternalFlatteningTOrJBesideMap>(r#"{"t": "V", "J": 1}"#).is_ok(),
        serde_json::from_str::<InternalFlatteningTOrJBesideMap>(r#"{"J": 1, "t": "V"}"#).is_ok(),
        serde_json::from_str::<InternalFlatteningTOrJBesideMap>(r#"{"J": 1, "t": "s"}"#).is_ok(),
        serde_json::from_str::<InternalFlatteningTOrJBesideMap>(r#"{"t": "s", "J": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_internal_variant_whose_enum_sees_one_key_has_no_key_order_error_but_an_untagged_one_does() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        vec![Vec::new(); EVERY_TARGET.len()],
        key_order_on_every_target("InternalFlatteningTOrJBesideMap", "t.W.f", &["J", "t"]),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<InternalKBesideKOrJBesideMap>(),
        errors_on_every_target::<InternalFlatteningTOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// An externally tagged enum with an untagged variant buffers the map too, and its untagged
// variant reads the copy whole; its tagged variants read their payload under their own key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalWithUntaggedFlatteningKOrJ {
    A {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
    #[serde(untagged)]
    W {
        #[serde(flatten)]
        f: ExternalKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalWithUntaggedFlatteningKOrJBesideMap {
    #[serde(flatten)]
    x: ExternalWithUntaggedFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_an_untagged_variant_of_an_external_enum_by_key_order() {
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [
        serde_json::from_str::<ExternalWithUntaggedFlatteningKOrJBesideMap>(
            r#"{"J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<ExternalWithUntaggedFlatteningKOrJBesideMap>(
            r#"{"k": "s", "J": 1}"#,
        )
        .is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_untagged_variant_of_an_external_enum_beside_a_map_is_a_key_order_error() {
    let expected: Vec<Vec<ReverseCodeGenError>> = key_order_on_every_target(
        "ExternalWithUntaggedFlatteningKOrJBesideMap",
        "x.W.f",
        &["J", "k"],
    );
    let actual: Vec<Vec<ReverseCodeGenError>> =
        errors_on_every_target::<ExternalWithUntaggedFlatteningKOrJBesideMap>();
    assert_eq!(expected, actual);
}

// Two levels deep: the internally tagged enum inside a flattened struct, and inside another
// internally tagged enum's variant.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningInternalKOrJ {
    #[serde(flatten)]
    t: InternalFlatteningKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningInternalKOrJBesideMap {
    #[serde(flatten)]
    inner: FlatteningInternalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "s")]
#[expect(dead_code)]
enum InternalFlatteningInternalKOrJ {
    W {
        #[serde(flatten)]
        t: InternalFlatteningKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalFlatteningInternalKOrJBesideMap {
    #[serde(flatten)]
    s: InternalFlatteningInternalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_a_multi_variant_external_enum_two_levels_into_internal_variants_by_key_order() {
    let expected: [bool; 4] = [true, false, true, false];
    let actual: [bool; 4] = [
        serde_json::from_str::<FlatteningInternalKOrJBesideMap>(r#"{"t": "V", "J": 1, "k": "s"}"#)
            .is_ok(),
        serde_json::from_str::<FlatteningInternalKOrJBesideMap>(r#"{"t": "V", "k": "s", "J": 1}"#)
            .is_ok(),
        serde_json::from_str::<InternalFlatteningInternalKOrJBesideMap>(
            r#"{"s": "W", "t": "V", "J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<InternalFlatteningInternalKOrJBesideMap>(
            r#"{"s": "W", "t": "V", "k": "s", "J": 1}"#,
        )
        .is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_external_enum_two_levels_into_internal_variants_is_a_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target(
            "FlatteningInternalKOrJBesideMap",
            "inner.t.V.e",
            &["J", "k"],
        ),
        key_order_on_every_target(
            "InternalFlatteningInternalKOrJBesideMap",
            "s.W.t.V.e",
            &["J", "k"],
        ),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<FlatteningInternalKOrJBesideMap>(),
        errors_on_every_target::<InternalFlatteningInternalKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// An adjacently or externally tagged enum reads its variant from under its own key, so the
// enum flattened in the variant never sees the parent's keys: serde reads either order.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum AdjacentFlatteningKOrJ {
    V {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AdjacentFlatteningKOrJBesideMap {
    #[serde(flatten)]
    a: AdjacentFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalFlatteningKOrJ {
    V {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalFlatteningKOrJBesideMap {
    #[serde(flatten)]
    x: ExternalFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

// An untagged newtype variant reads an externally tagged payload as a value, from a map of
// exactly one key: serde rejects both orders alike.
#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedNewtypeKOrJ {
    N(ExternalKOrJ),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedNewtypeKOrJBesideMap {
    #[serde(flatten)]
    u: UntaggedNewtypeKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_an_adjacent_or_external_variant_or_an_untagged_newtype_in_any_order() {
    let expected: [bool; 6] = [true, true, true, true, false, false];
    let actual: [bool; 6] = [
        serde_json::from_str::<AdjacentFlatteningKOrJBesideMap>(
            r#"{"t": "V", "c": {"J": 1}, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<AdjacentFlatteningKOrJBesideMap>(
            r#"{"k": "s", "t": "V", "c": {"J": 1}}"#,
        )
        .is_ok(),
        serde_json::from_str::<ExternalFlatteningKOrJBesideMap>(r#"{"V": {"J": 1}, "k": "s"}"#)
            .is_ok(),
        serde_json::from_str::<ExternalFlatteningKOrJBesideMap>(r#"{"k": "s", "V": {"J": 1}}"#)
            .is_ok(),
        serde_json::from_str::<UntaggedNewtypeKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<UntaggedNewtypeKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_adjacent_or_external_variant_or_an_untagged_newtype_beside_a_map_has_no_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![Vec::new(); 6]; 3];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<AdjacentFlatteningKOrJBesideMap>(),
        errors_on_every_target::<ExternalFlatteningKOrJBesideMap>(),
        errors_on_every_target::<UntaggedNewtypeKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// A newtype variant's `Option` payload: serde reads it from the copy with `deserialize_option`,
// which reads a map as `Some` of the inner type, so the inner type's nested enum decides the
// variant by key order, as without the `Option`.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalOptionalNewtypeFlatteningKOrJ {
    N(Option<FlatteningKOrJ>),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalOptionalNewtypeFlatteningKOrJBesideMap {
    #[serde(flatten)]
    t: InternalOptionalNewtypeFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
#[expect(
    clippy::option_option,
    reason = "every level of Option is stripped, as serde reads each as Some"
)]
enum UntaggedOptionalNewtypeFlatteningKOrJ {
    N(Option<Option<FlatteningKOrJ>>),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedOptionalNewtypeFlatteningKOrJBesideMap {
    #[serde(flatten)]
    u: UntaggedOptionalNewtypeFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_an_optional_newtype_payload_flattening_an_external_enum_by_key_order() {
    let expected: [bool; 4] = [true, false, true, false];
    let actual: [bool; 4] = [
        serde_json::from_str::<InternalOptionalNewtypeFlatteningKOrJBesideMap>(
            r#"{"t": "N", "J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<InternalOptionalNewtypeFlatteningKOrJBesideMap>(
            r#"{"t": "N", "k": "s", "J": 1}"#,
        )
        .is_ok(),
        serde_json::from_str::<UntaggedOptionalNewtypeFlatteningKOrJBesideMap>(
            r#"{"J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<UntaggedOptionalNewtypeFlatteningKOrJBesideMap>(
            r#"{"k": "s", "J": 1}"#,
        )
        .is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_newtype_payload_flattening_an_external_enum_beside_a_map_is_a_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        key_order_on_every_target(
            "InternalOptionalNewtypeFlatteningKOrJBesideMap",
            "t.N.external",
            &["J", "k"],
        ),
        key_order_on_every_target(
            "UntaggedOptionalNewtypeFlatteningKOrJBesideMap",
            "u.N.external",
            &["J", "k"],
        ),
    ];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<InternalOptionalNewtypeFlatteningKOrJBesideMap>(),
        errors_on_every_target::<UntaggedOptionalNewtypeFlatteningKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// An `Option` flattened field whose enum is nested (in a struct that flattens, in a buffering
// enum's variant, or flattened straight into a struct that is itself flattened): the enum takes
// its key from the field's own copy, so the order decides only whether the field reads, and
// serde gives a flattened `Option` `None` when it does not. The parent reads either order.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalFlatteningKOrJBesideMap {
    #[serde(flatten)]
    inner: Option<FlatteningKOrJ>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalInternalFlatteningKOrJBesideMap {
    #[serde(flatten)]
    t: Option<InternalFlatteningKOrJ>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalUntaggedFlatteningKOrJBesideMap {
    #[serde(flatten)]
    u: Option<UntaggedFlatteningKOrJ>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalOptionalFlatteningKOrJ {
    V {
        #[serde(flatten)]
        p: Option<FlatteningKOrJ>,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalOptionalFlatteningKOrJBesideMap {
    #[serde(flatten)]
    t: InternalOptionalFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalKOrJ {
    #[serde(flatten)]
    external: Option<ExternalKOrJ>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalKOrJBesideMap {
    #[serde(flatten)]
    inner: OptionalKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn serde_reads_an_enum_nested_in_an_optional_flattened_field_in_any_order() {
    let expected: [bool; 10] = [true; 10];
    let actual: [bool; 10] = [
        serde_json::from_str::<OptionalFlatteningKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<OptionalFlatteningKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
        serde_json::from_str::<OptionalInternalFlatteningKOrJBesideMap>(
            r#"{"t": "V", "J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<OptionalInternalFlatteningKOrJBesideMap>(
            r#"{"t": "V", "k": "s", "J": 1}"#,
        )
        .is_ok(),
        serde_json::from_str::<OptionalUntaggedFlatteningKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#)
            .is_ok(),
        serde_json::from_str::<OptionalUntaggedFlatteningKOrJBesideMap>(r#"{"k": "s", "J": 1}"#)
            .is_ok(),
        serde_json::from_str::<InternalOptionalFlatteningKOrJBesideMap>(
            r#"{"t": "V", "J": 1, "k": "s"}"#,
        )
        .is_ok(),
        serde_json::from_str::<InternalOptionalFlatteningKOrJBesideMap>(
            r#"{"t": "V", "k": "s", "J": 1}"#,
        )
        .is_ok(),
        serde_json::from_str::<OptionalKOrJBesideMap>(r#"{"J": 1, "k": "s"}"#).is_ok(),
        serde_json::from_str::<OptionalKOrJBesideMap>(r#"{"k": "s", "J": 1}"#).is_ok(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_enum_nested_in_an_optional_flattened_field_beside_a_map_has_no_key_order_error() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![vec![Vec::new(); 6]; 5];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<OptionalFlatteningKOrJBesideMap>(),
        errors_on_every_target::<OptionalInternalFlatteningKOrJBesideMap>(),
        errors_on_every_target::<OptionalUntaggedFlatteningKOrJBesideMap>(),
        errors_on_every_target::<InternalOptionalFlatteningKOrJBesideMap>(),
        errors_on_every_target::<OptionalKOrJBesideMap>(),
    ];
    assert_eq!(expected, actual);
}

// The opposite: the same enum flattened straight into the parent, as an `Option`, still takes
// its key from the parent's map, so the order still decides what the map reads (pinned beside a
// reader of `k` above); beside a map of `Value` serde reads either order, and the derive reports
// it all the same (conservative, as for any first-only enum beside a map).
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalExternalKOrJBesideMap {
    #[serde(flatten)]
    external: Option<ExternalKOrJ>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn an_optional_external_enum_flattened_straight_beside_a_map_is_still_a_key_order_error() {
    let expected: Vec<Vec<ReverseCodeGenError>> =
        key_order_on_every_target("OptionalExternalKOrJBesideMap", "external", &["J", "k"]);
    let actual: Vec<Vec<ReverseCodeGenError>> =
        errors_on_every_target::<OptionalExternalKOrJBesideMap>();
    assert_eq!(expected, actual);
}

// Conservative: an untagged enum whose later variant reads any map falls back to it when the
// nested enum's variant fails, so serde reads either order, but the derive reports the nested
// enum all the same.
#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedFlatteningKOrJOrAny {
    V {
        #[serde(flatten)]
        e: ExternalKOrJ,
    },
    W {},
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedFlatteningKOrJOrAnyBesideMap {
    #[serde(flatten)]
    u: UntaggedFlatteningKOrJOrAny,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[test]
fn an_untagged_fallback_reading_any_map_is_conservatively_a_key_order_error() {
    let expected: ([bool; 2], Vec<Vec<ReverseCodeGenError>>) = (
        [true, true],
        key_order_on_every_target("UntaggedFlatteningKOrJOrAnyBesideMap", "u.V.e", &["J", "k"]),
    );
    let actual: ([bool; 2], Vec<Vec<ReverseCodeGenError>>) = (
        [
            serde_json::from_str::<UntaggedFlatteningKOrJOrAnyBesideMap>(r#"{"J": 1, "k": "s"}"#)
                .is_ok(),
            serde_json::from_str::<UntaggedFlatteningKOrJOrAnyBesideMap>(r#"{"k": "s", "J": 1}"#)
                .is_ok(),
        ],
        errors_on_every_target::<UntaggedFlatteningKOrJOrAnyBesideMap>(),
    );
    assert_eq!(expected, actual);
}

// A newtype variant's `Option` payload keeps `null` in the variant's schema, in every tagging
// mode: serde reads a `null` payload as `None`. Only the key-order walk strips the `Option`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExtOpt {
    N(Option<u8>),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntOpt {
    N(Option<u8>),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum AdjOpt {
    N(Option<u8>),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsExtOpt {
    x: ExtOpt,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptPayload {
    a: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum IntOpt {
    N(Option<OptPayload>),
}

/// Whether `T::json_schema()` and then `T`'s generated document on every target accept each
/// instance, beside serde's verdicts.
fn optional_newtype_verdicts<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
) -> [Vec<Vec<bool>>; 2] {
    let model: Schema = Schema::from(T::json_schema().expect("schema"));
    let mut actual: Vec<Vec<bool>> = vec![accepts(&model, instances)];
    actual.extend(schema_verdicts::<T>(instances).into_iter().flatten());
    let verdicts: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    [vec![verdicts; actual.len()], actual]
}

#[test]
fn serde_reads_a_null_optional_newtype_payload_in_every_tagging_mode() {
    let expected: [bool; 6] = [true; 6];
    let actual: [bool; 6] = [
        ExtOpt::deserialize(&json!({"N": null})).is_ok(),
        UntOpt::deserialize(&json!(null)).is_ok(),
        AdjOpt::deserialize(&json!({"t": "N", "c": null})).is_ok(),
        HoldsExtOpt::deserialize(&json!({"x": {"N": null}})).is_ok(),
        IntOpt::deserialize(&json!({"t": "N", "a": 1})).is_ok(),
        IntOpt::deserialize(&json!({"t": "N"})).is_err(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_newtype_payload_keeps_null_in_the_variant_schema() {
    let rows: Vec<[Vec<Vec<bool>>; 2]> = vec![
        optional_newtype_verdicts::<ExtOpt>(&[
            json!({"N": null}),
            json!({"N": 1}),
            json!({"N": "s"}),
        ]),
        optional_newtype_verdicts::<UntOpt>(&[json!(null), json!(1), json!("s")]),
        optional_newtype_verdicts::<AdjOpt>(&[
            json!({"t": "N", "c": null}),
            json!({"t": "N", "c": 1}),
            json!({"t": "N", "c": "s"}),
        ]),
        optional_newtype_verdicts::<HoldsExtOpt>(&[
            json!({"x": {"N": null}}),
            json!({"x": {"N": 1}}),
            json!({"x": {"N": "s"}}),
        ]),
        optional_newtype_verdicts::<IntOpt>(&[
            json!({"t": "N"}),
            json!({"t": "N", "a": 1}),
            json!({"t": "N", "a": "s"}),
        ]),
    ];
    let expected: Vec<[Vec<Vec<bool>>; 2]> = rows
        .iter()
        .map(|[serde, _]: &[Vec<Vec<bool>>; 2]| [serde.clone(), serde.clone()])
        .collect();
    assert_eq!(expected, rows);
    let null_accepted: Vec<bool> = rows[..4].iter().map(|[serde, _]| serde[0][0]).collect();
    assert_eq!(vec![true; 4], null_accepted);
}

// A flattened externally or adjacently tagged enum reads only its own keys, so it allows
// every key a later flattened field reads (and the parent's `unevaluatedProperties` judges them).

/// Whether serde reads `T` from the text of each instance, with its keys in sorted order and
/// then in reverse order.
fn serde_text_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> [Vec<bool>; 2] {
    let text = |instance: &Value, reverse: bool| -> String {
        let object: &serde_json::Map<String, Value> = instance.as_object().expect("an object");
        let mut entries: Vec<String> = object
            .iter()
            .map(|(key, value): (&String, &Value)| format!("{}:{value}", Value::from(key.as_str())))
            .collect();
        if reverse {
            entries.reverse();
        }
        format!("{{{}}}", entries.join(","))
    };
    [false, true].map(|reverse: bool| {
        instances
            .iter()
            .map(|instance: &Value| serde_json::from_str::<T>(&text(instance, reverse)).is_ok())
            .collect()
    })
}

/// Asserts that serde reads `T` from each instance in both key orders exactly when the
/// schema of `T` accepts it, on every target with `unevaluatedProperties`, and that the model
/// of `json_schema()` is the one `into_root_schema_for` writes.
fn assert_agrees_in_both_orders<T: ToJsonSchema + for<'de> Deserialize<'de>>(instances: &[Value]) {
    let [sorted, reversed]: [Vec<bool>; 2] = serde_text_verdicts::<T>(instances);
    assert_eq!(sorted, reversed, "serde depends on the key order");
    assert_eq!(
        serde_verdicts_on::<T>(&UNEVALUATED_TARGETS, instances),
        schema_verdicts_on::<T>(&UNEVALUATED_TARGETS, instances)
    );
    assert_eq!(
        vec![sorted.clone(), sorted.clone()],
        schema_verdicts_on::<T>(&[TargetDialect::Draft202012], instances)[0].to_vec()
    );
    let model: JsonSchema = T::json_schema().expect("a model");
    assert_eq!(&model, generated::<T>(TargetDialect::Draft202012).schema());
}

#[test]
fn a_multi_variant_external_enum_allows_a_later_flattened_structs_key() {
    assert_agrees_in_both_orders::<ExternalKOrJBesideSecondX>(&[
        json!({"J": 1, "x": 1}),
        json!({"k": 1, "x": 1}),
        json!({"J": 1}),
        json!({"x": 1}),
        json!({"J": 1, "x": "s"}),
        json!({"J": "s", "x": 1}),
    ]);
}

#[test]
fn a_multi_variant_external_enum_beside_a_later_flattened_struct_requires_any_of_its_own_keys() {
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "allOf": [{
            "type": "object",
            "properties": {"J": byte, "k": byte},
            "anyOf": [{"required": ["k"]}, {"required": ["J"]}]
        }],
        "properties": {"x": byte},
        "required": ["x"]
    });
    let actual: Value =
        generated::<ExternalKOrJBesideSecondX>(TargetDialect::Draft202012).to_value();
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_external_enum_allows_a_later_flattened_enums_key() {
    assert_agrees_in_both_orders::<ExternalKOrJBesideExternalIOrH>(&[
        json!({"J": 1, "I": 1}),
        json!({"k": 1, "H": 1}),
        json!({"J": 1}),
        json!({"I": 1}),
        json!({"J": 1, "I": "s"}),
    ]);
}

#[test]
fn a_multi_variant_external_enum_allows_a_later_flattened_maps_keys() {
    let instances: [Value; 6] = [
        json!({"k": 1, "J": 1, "y": 2}),
        json!({"k": 1, "J": 1, "y": 2, "z": 3}),
        json!({"k": 1, "J": 1, "y": "s"}),
        json!({"k": 1, "y": 2}),
        json!({"k": 1, "J": "s", "y": 2}),
        json!({"J": 1, "y": 2}),
    ];
    assert_agrees_in_both_orders::<KBesideExternalKOrJBesideMap>(&instances);
    assert_agrees_in_both_orders::<FirstKBesideExternalKOrJBesideMap>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AdjacentBesideSecondX {
    #[serde(flatten)]
    adjacent: Adjacent,
    #[serde(flatten)]
    second: SecondX,
}

#[test]
fn an_adjacent_enum_allows_a_later_flattened_structs_key() {
    assert_agrees_in_both_orders::<AdjacentBesideSecondX>(&[
        json!({"t": "A", "c": 1, "x": 1}),
        json!({"t": "A", "c": 1}),
        json!({"x": 1}),
        json!({"t": "A", "c": "s", "x": 1}),
        json!({"t": "A", "c": 1, "x": "s"}),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalExternalKOrJBesideSecondX {
    #[serde(flatten)]
    external: Option<ExternalKOrJ>,
    #[serde(flatten)]
    second: SecondX,
}

#[test]
fn an_optional_multi_variant_external_enum_allows_a_later_flattened_structs_key() {
    assert_agrees_in_both_orders::<OptionalExternalKOrJBesideSecondX>(&[
        json!({"J": 1, "x": 1}),
        json!({"k": 1, "x": 1}),
        json!({"x": 1}),
        json!({"J": 1}),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct YBesideExternalKOrJBesideSecondX {
    y: u8,
    #[serde(flatten)]
    external: ExternalKOrJ,
    #[serde(flatten)]
    second: SecondX,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct YBesideFlattenedExternalKOrJBesideSecondX {
    y: u8,
    #[serde(flatten)]
    inner: ExternalKOrJBesideSecondX,
}

#[test]
fn a_multi_variant_external_enum_allows_the_parents_own_key_and_a_later_key() {
    let instances: [Value; 5] = [
        json!({"y": 1, "J": 1, "x": 1}),
        json!({"y": 1, "k": 1, "x": 1}),
        json!({"J": 1, "x": 1}),
        json!({"y": 1, "J": 1}),
        json!({"y": "s", "J": 1, "x": 1}),
    ];
    assert_agrees_in_both_orders::<YBesideExternalKOrJBesideSecondX>(&instances);
    assert_agrees_in_both_orders::<YBesideFlattenedExternalKOrJBesideSecondX>(&instances);
}
