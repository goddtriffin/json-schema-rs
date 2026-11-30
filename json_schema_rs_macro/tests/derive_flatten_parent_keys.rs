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
        "additionalProperties": false,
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
