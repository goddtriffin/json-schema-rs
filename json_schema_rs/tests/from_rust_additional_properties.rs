//! `ReverseCodeGenSettings::additional_properties`: under `AdditionalProperties::Deny` a schema
//! rejects an unknown key and accepts every value serde writes, whatever the shape of the type,
//! in every dialect, from the compiled derive and from source text alike.

#[path = "from_rust_support/mod.rs"]
mod support;

use json_schema_rs::{
    AdditionalProperties, JsonSchema, MetaSchema, ReverseCodeGenResult, ReverseCodeGenSettings,
    Schema, SchemaGenerator, TargetDialect, ToJsonSchema, validate,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use support::{as_value, assert_parity, every_setting, from_text};

compiled_and_text! {
    SHAPES;

    #[derive(ToJsonSchema, Serialize, Clone, Default)]
    pub struct Point {
        pub x: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub y: Option<u8>,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct Color {
        pub red: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Nested {
        pub point: Point,
        pub points: Vec<Point>,
        pub by_name: std::collections::HashMap<String, Point>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Unit;

    #[derive(ToJsonSchema, Serialize)]
    pub struct Empty {}

    #[derive(ToJsonSchema, Serialize)]
    pub struct Wrapped(pub Point);

    #[derive(ToJsonSchema, Serialize)]
    #[serde(transparent)]
    pub struct Transparent {
        pub point: Point,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Flattens {
        pub id: u8,
        #[serde(flatten)]
        pub point: Point,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensTwice {
        pub name: String,
        #[serde(flatten)]
        pub flattens: Flattens,
        #[serde(flatten)]
        pub color: Color,
    }

    /// Uses `Point` both as a value and as a part.
    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensAndHolds {
        pub held: Point,
        #[serde(flatten)]
        pub part: Point,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensOption {
        pub id: u8,
        #[serde(flatten)]
        pub color: Option<Color>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensMap {
        pub id: u8,
        #[serde(flatten)]
        pub point: Point,
        #[serde(flatten)]
        pub rest: std::collections::BTreeMap<String, serde_json::Value>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensValue {
        pub id: u8,
        #[serde(flatten)]
        pub rest: serde_json::Value,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(rename_all = "snake_case")]
    pub enum External {
        Unit,
        Newtype(Point),
        Struct { a: u8, point: Point },
        Flattens {
            a: u8,
            #[serde(flatten)]
            point: Point,
        },
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(tag = "kind")]
    pub enum Internal {
        Unit,
        Newtype(Point),
        Flattening(Box<FlattensOne>),
        Struct { a: u8, point: Point },
        Flattens {
            a: u8,
            #[serde(flatten)]
            point: Point,
        },
        Nested(External),
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct FlattensOne {
        #[serde(flatten)]
        pub color: Color,
        pub one: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(tag = "t", content = "c")]
    pub enum Adjacent {
        Unit,
        Newtype(Point),
        Struct { a: u8 },
    }

    /// No tuple can be written in `OpenAPI` 3.0.
    #[derive(ToJsonSchema, Serialize, Clone)]
    pub enum Tuple {
        Pair(u8, Point),
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "t", content = "c")]
    pub enum AdjacentTuple {
        Pair(u8, Point),
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensTuple {
        pub id: u8,
        #[serde(flatten)]
        pub tuple: Tuple,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(untagged)]
    pub enum Untagged {
        Struct { a: u8, point: Point },
        Newtype(Point),
        Color(Color),
        Text(String),
        List(Vec<Point>),
        Flattens {
            b: u8,
            #[serde(flatten)]
            color: Color,
        },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensExternal {
        pub id: u8,
        #[serde(flatten)]
        pub external: External,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensInternal {
        pub id: u8,
        #[serde(flatten)]
        pub internal: Internal,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensAdjacent {
        pub id: u8,
        #[serde(flatten)]
        pub adjacent: Adjacent,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(untagged)]
    pub enum UntaggedObjects {
        Point(Point),
        Color(Color),
        Struct { z: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensUntagged {
        pub id: u8,
        #[serde(flatten)]
        pub untagged: UntaggedObjects,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensOptionalEnum {
        pub id: u8,
        #[serde(flatten)]
        pub untagged: Option<UntaggedObjects>,
        #[serde(flatten)]
        pub external: Option<External>,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(tag = "op")]
    pub enum Tree {
        Leaf(Point),
        Not { inner: Box<Tree> },
        All { of: Vec<Tree> },
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct Node {
        pub value: u8,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub children: Vec<Branch>,
    }

    /// Flattens the type that holds it.
    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct Branch {
        pub label: String,
        #[serde(flatten)]
        pub node: Node,
    }

    #[derive(ToJsonSchema, Serialize, Default)]
    #[serde(rename_all(serialize = "camelCase"))]
    pub struct WritesMore {
        #[serde(skip_deserializing)]
        pub computed: u8,
        #[serde(rename(serialize = "out", deserialize = "in"), default)]
        pub renamed: u8,
        #[serde(default)]
        pub two_words: u8,
        #[serde(default, skip_serializing)]
        pub read_only: u8,
        #[serde(skip)]
        pub skipped: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesMore {
        pub id: u8,
        #[serde(flatten)]
        pub more: WritesMore,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "type")]
    pub struct Tagged {
        pub a: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(rename_all_fields(serialize = "camelCase"))]
    pub enum WritesMoreVariant {
        Struct {
            #[serde(default)]
            two_words: u8,
            #[serde(skip_deserializing)]
            more: u8,
        },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensUnread {
        pub id: u8,
        #[serde(flatten, skip_deserializing)]
        pub point: Point,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "WrittenAs")]
    pub struct Converted {
        #[serde(default)]
        pub a: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "WrittenAs")]
    pub struct ConvertedNewtype(pub Point);

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[json_schema(extend("additionalProperties" = true))]
    pub struct OpenItself {
        pub a: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[json_schema(extend("additionalProperties" = {"type": "string"}))]
    pub struct StringsItself {
        pub a: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "kind")]
    #[json_schema(extend("unevaluatedProperties" = true))]
    pub enum OpenEnum {
        Struct { a: u8, point: Point },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensOpenItself {
        pub id: u8,
        #[serde(flatten)]
        pub open: OpenItself,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[json_schema(extend("x-note" = "kept"))]
    pub struct Noted {
        pub a: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(tag = "kind")]
    #[json_schema(extend("x-note" = "kept"))]
    pub enum NotedEnum {
        Struct { b: u8 },
        Newtype(Noted),
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct UsesNoted {
        pub held: Noted,
        pub held_enum: NotedEnum,
        #[serde(flatten)]
        pub part: Noted,
        #[serde(flatten)]
        pub part_enum: NotedEnum,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "kind")]
    pub enum InternalPayloads {
        Map(std::collections::BTreeMap<String, u8>),
        Unit(Unit),
        Empty(Empty),
        Untagged(UntaggedObjects),
        Adjacent(Adjacent),
        Boxed(Box<FlattensUntagged>),
        FlattensMap(FlattensMap),
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub enum PartlyUntagged {
        Struct { a: u8 },
        #[serde(untagged)]
        Point(Point),
        #[serde(untagged)]
        Bare { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(untagged)]
    pub enum UntaggedOrMap {
        Struct { a: u8 },
        Map(std::collections::BTreeMap<String, u8>),
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensPartlyUntagged {
        pub id: u8,
        #[serde(flatten)]
        pub part: PartlyUntagged,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensUntaggedOrMap {
        pub id: u8,
        #[serde(flatten)]
        pub part: UntaggedOrMap,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensPointers {
        #[serde(flatten)]
        pub point: Box<Point>,
        #[serde(flatten)]
        pub tree: Option<Box<Tree>>,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(from = "Point", into = "Point")]
    pub struct ReadsAndWritesPoint(pub Point);

    #[derive(ToJsonSchema, Serialize)]
    pub struct UsesReadsAndWritesPoint {
        pub held: ReadsAndWritesPoint,
        pub id: u8,
        #[serde(flatten)]
        pub part: ReadsAndWritesPoint,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[json_schema(extend("properties" = {"a": {"type": "integer"}}))]
    pub struct NamesItsKeys {
        pub a: u8,
        pub b: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[json_schema(extend("allOf" = [{"required": ["id"]}]))]
    pub struct NamesItsParts {
        pub id: u8,
        #[serde(flatten)]
        pub untagged: UntaggedObjects,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(untagged)]
    pub enum WritesUnreadUntagged {
        A { a: u8 },
        Point(Point),
        #[serde(skip_deserializing)]
        B { a: u8, b: u8 },
        #[serde(skip_deserializing)]
        C { x: u8, c: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesUnreadUntagged {
        pub id: u8,
        #[serde(flatten)]
        pub part: WritesUnreadUntagged,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(untagged)]
    #[json_schema(flatten_single_entry)]
    pub enum ReadsNumber {
        Number(u8),
        #[serde(skip_deserializing)]
        Object { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensReadsNumber {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<ReadsNumber>,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "kind")]
    pub enum WritesUnreadInternal {
        A { a: u8 },
        #[serde(skip_deserializing)]
        B { b: u8 },
        #[serde(other)]
        Other,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesUnreadInternal {
        pub id: u8,
        #[serde(flatten)]
        pub part: WritesUnreadInternal,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub enum WritesUnreadExternal {
        A { a: u8 },
        C { c: u8 },
        #[serde(skip_deserializing)]
        B { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesUnreadExternal {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<WritesUnreadExternal>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub enum WritesOtherName {
        #[serde(rename(serialize = "Out", deserialize = "In"))]
        A { a: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesOtherName {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<WritesOtherName>,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(rename_all(serialize = "snake_case"))]
    pub enum WritesOtherNames {
        UnitOnly,
        BothWords,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesOtherNames {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<WritesOtherNames>,
    }

    /// Writes each variant under the name it reads the other by.
    #[derive(ToJsonSchema, Serialize)]
    pub enum SwapsNames {
        #[serde(rename(serialize = "B"))]
        A { #[serde(default)] a: u8 },
        #[serde(rename(serialize = "A"))]
        B { #[serde(default)] b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(rename_all(serialize = "snake_case"))]
    pub enum WritesAnAlias {
        #[serde(alias = "both_words")]
        BothWords { a: u8 },
        #[serde(skip)]
        Skipped,
        #[serde(skip_serializing)]
        ReadOnly,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesAnAlias {
        pub id: u8,
        #[serde(flatten)]
        pub part: WritesAnAlias,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "WrittenEnum")]
    pub enum ConvertedEnum {
        A { a: u8 },
        #[serde(alias = "Z")]
        B { b: u8 },
        C(u8, u8),
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "WrittenAdjacent", tag = "t", content = "c")]
    pub enum ConvertedAdjacent {
        A { a: u8 },
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "WrittenAs")]
    pub struct ConvertedNumber(pub u8);

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensConvertedNumber {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<ConvertedNumber>,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub enum Letters {
        A { a: u8 },
        B { b: u8 },
        C,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensOptionalExternal {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<Letters>,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub enum Payloads {
        Q { q: u8 },
        R(Color),
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct FlattensPayloads {
        pub id: u8,
        #[serde(flatten)]
        pub part: Payloads,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensPayloadsTwoDeep {
        pub name: String,
        #[serde(flatten)]
        pub part: FlattensPayloads,
        #[serde(flatten)]
        pub point: Point,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(untagged, rename_all(serialize = "snake_case"))]
    pub enum RenamesUntagged {
        OneTwo { a: u8 },
        #[serde(rename(serialize = "th"))]
        Three { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub enum RenamesUntaggedVariant {
        Tagged { a: u8 },
        #[serde(untagged, rename(serialize = "other"))]
        Untagged { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub enum WritesUnreadUntaggedVariant {
        Tagged { a: u8 },
        #[serde(untagged, skip_deserializing)]
        Untagged { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesUnreadUntaggedVariant {
        pub id: u8,
        #[serde(flatten)]
        pub part: Option<WritesUnreadUntaggedVariant>,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(untagged, rename_all(serialize = "snake_case"))]
    pub enum RenamesUnreadUntagged {
        A { a: u8 },
        #[serde(skip_deserializing)]
        Both { a: u8, b: u8 },
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "WrittenLetters")]
    pub struct ConvertedLetters {
        #[serde(flatten)]
        pub letters: Letters,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[json_schema(id = "https://example.com/resource")]
    pub struct Resource {
        pub id: u8,
        #[serde(flatten)]
        pub untagged: UntaggedObjects,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct HoldsResource {
        pub resource: Resource,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[json_schema(id = "https://example.com/plain")]
    pub struct PlainResource {
        pub a: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct HoldsPlainResource {
        pub resource: PlainResource,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(untagged)]
    pub enum UntaggedHolder {
        Holds(HoldsPlainResource),
        B { b: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct OwnsAndFlattensHolder {
        pub own: HoldsPlainResource,
        #[serde(flatten)]
        pub part: Option<UntaggedHolder>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct LeavesResourceOut {
        #[serde(flatten)]
        pub part: Option<OwnsAndFlattensHolder>,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub enum WritesOtherField {
        A {
            #[serde(rename(serialize = "out"))]
            a: u8,
        },
        B {
            b: u8,
        },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensWritesOtherField {
        #[serde(flatten)]
        pub part: Option<WritesOtherField>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensTwoDeep {
        pub id: u8,
        #[serde(flatten)]
        pub part: FlattensWritesOtherField,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Page<T> {
        pub items: Vec<T>,
        #[serde(flatten)]
        pub first: T,
    }
}

#[derive(Serialize)]
pub struct WrittenAs {
    x: u8,
    more: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub struct WrittenLetters {
    a: BTreeMap<String, u8>,
    b: BTreeMap<String, u8>,
}

impl From<ConvertedLetters> for WrittenLetters {
    fn from(_: ConvertedLetters) -> WrittenLetters {
        WrittenLetters {
            a: BTreeMap::from([("a".to_string(), 1)]),
            b: BTreeMap::from([("b".to_string(), 1)]),
        }
    }
}

#[derive(Serialize)]
pub enum WrittenEnum {
    A { a: u8, more: u8 },
    Z { b: u8, more: u8 },
}

impl From<ConvertedEnum> for WrittenEnum {
    fn from(from: ConvertedEnum) -> WrittenEnum {
        match from {
            ConvertedEnum::A { a } => WrittenEnum::A { a, more: 1 },
            ConvertedEnum::B { b } | ConvertedEnum::C(b, _) => WrittenEnum::Z { b, more: 1 },
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "t", content = "c")]
pub enum WrittenAdjacent {
    A { a: u8, more: u8 },
}

impl From<ConvertedAdjacent> for WrittenAdjacent {
    fn from(from: ConvertedAdjacent) -> WrittenAdjacent {
        let ConvertedAdjacent::A { a } = from;
        WrittenAdjacent::A { a, more: 1 }
    }
}

impl From<ConvertedNumber> for WrittenAs {
    fn from(from: ConvertedNumber) -> WrittenAs {
        WrittenAs { x: from.0, more: 1 }
    }
}

impl From<Converted> for WrittenAs {
    fn from(from: Converted) -> WrittenAs {
        WrittenAs { x: from.a, more: 1 }
    }
}

impl From<ConvertedNewtype> for WrittenAs {
    fn from(from: ConvertedNewtype) -> WrittenAs {
        WrittenAs {
            x: from.0.x,
            more: 1,
        }
    }
}

#[test]
fn tuple_payloads_reject_an_unknown_key_inside() {
    let pair = || Tuple::Pair(1, point());
    check(
        "Tuple",
        &[pair()],
        &[json!({"Pair": [1, {"x": 1, "z": 1}]})],
    );
    check(
        "AdjacentTuple",
        &[AdjacentTuple::Pair(1, point())],
        &[
            json!({"t": "Pair", "c": [1, {"x": 1, "z": 1}]}),
            json!({"t": "Pair", "c": [1, {"x": 1}], "z": 1}),
        ],
    );
    check(
        "FlattensTuple",
        &[FlattensTuple {
            id: 1,
            tuple: pair(),
        }],
        &[json!({"id": 1, "Pair": [1, {"x": 1}], "z": 1})],
    );
}

/// The dialects [`every_setting`] leaves out.
const OLD_DRAFTS: [TargetDialect; 5] = [
    TargetDialect::Draft00,
    TargetDialect::Draft01,
    TargetDialect::Draft02,
    TargetDialect::Draft03,
    TargetDialect::Draft05,
];

/// Every dialect, closed, with and without `inline_subschemas`.
fn every_closed_setting() -> Vec<ReverseCodeGenSettings> {
    let old_drafts = OLD_DRAFTS.map(|dialect: TargetDialect| ReverseCodeGenSettings {
        dialect: Some(dialect),
        ..ReverseCodeGenSettings::default()
    });
    every_setting()
        .into_iter()
        .chain(old_drafts)
        .filter(|settings: &ReverseCodeGenSettings| settings.additional_properties.is_none())
        .map(|settings: ReverseCodeGenSettings| ReverseCodeGenSettings {
            additional_properties: Some(AdditionalProperties::Deny),
            ..settings
        })
        .collect()
}

/// `schema` with the `nullable` of `OpenAPI` 3.0 as a `type`, which the validator reads.
fn without_nullable(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => {
            let mut object: serde_json::Map<String, Value> = object
                .iter()
                .map(|(key, value): (&String, &Value)| (key.clone(), without_nullable(value)))
                .collect();
            if object.get("nullable") == Some(&json!(true))
                && let Some(of) = object.remove("type")
            {
                object.insert("type".to_string(), json!([of, "null"]));
            }
            Value::Object(object)
        }
        Value::Array(items) => Value::Array(items.iter().map(without_nullable).collect()),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => schema.clone(),
    }
}

/// Whether the validator applies the rules of `dialect`: it reads drafts 00 to 02 as draft 03,
/// which lacks their `optional` and `requires`.
fn validates(dialect: Option<TargetDialect>) -> bool {
    !matches!(
        dialect,
        Some(TargetDialect::Draft00 | TargetDialect::Draft01 | TargetDialect::Draft02)
    )
}

/// Asserts that in every dialect the closed schema of `T`, written `written`, is the same from
/// the derive and from text, accepts what serde writes for each of `values`, and rejects each of
/// `unknown`.
fn check<T: ToJsonSchema + Serialize>(written: &str, values: &[T], unknown: &[Value]) {
    assert_parity::<T>(SHAPES, "from_rust_additional_properties", Some(written));
    for settings in every_closed_setting() {
        let expected: Value =
            as_value(&SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>());
        let actual: Value = from_text(
            SHAPES,
            "from_rust_additional_properties",
            Some(written),
            settings.clone(),
        );
        assert_eq!(expected, actual, "{written} with {settings:?}");
    }
    check_compiled(values, unknown);
}

/// [`check`] of the derive alone, for a type that needs more than its text.
fn check_compiled<T: ToJsonSchema + Serialize>(values: &[T], unknown: &[Value]) {
    let instances: Vec<Value> = values
        .iter()
        .map(|value: &T| serde_json::to_value(value).expect("serialize"))
        .collect();
    let expected: [Vec<(&Value, bool)>; 2] = [
        instances
            .iter()
            .map(|instance: &Value| (instance, true))
            .collect(),
        unknown
            .iter()
            .map(|instance: &Value| (instance, false))
            .collect(),
    ];
    let validated = every_closed_setting()
        .into_iter()
        .filter(|settings: &ReverseCodeGenSettings| validates(settings.dialect));
    for settings in validated {
        let described: String = format!("{} with {settings:?}", std::any::type_name::<T>());
        let generated: Value =
            as_value(&SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>());
        let Some(document) = generated.get("schema") else {
            let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                additional_properties: None,
                ..settings
            };
            let open: Value = as_value(&SchemaGenerator::new(settings).into_root_schema_for::<T>());
            assert_eq!(open, generated, "{described}: only closing it fails");
            continue;
        };
        let schema: Schema =
            Schema::try_from(without_nullable(document).to_string().as_str()).expect("parse");
        let actual: [Vec<(&Value, bool)>; 2] =
            [instances.as_slice(), unknown].map(|instances: &[Value]| {
                instances
                    .iter()
                    .map(|instance: &Value| (instance, validate(&schema, instance).is_ok()))
                    .collect()
            });
        assert_eq!(expected, actual, "{described}: {document:#}");
    }
}

fn point() -> Point {
    Point { x: 1, y: Some(2) }
}

fn color() -> Color {
    Color { red: 3 }
}

fn externals() -> Vec<External> {
    vec![
        External::Unit,
        External::Newtype(point()),
        External::Struct {
            a: 1,
            point: point(),
        },
        External::Flattens {
            a: 1,
            point: point(),
        },
    ]
}

#[test]
fn a_struct_rejects_an_unknown_key() {
    check(
        "Point",
        &[point(), Point::default()],
        &[json!({"x": 1, "z": 1})],
    );
}

#[test]
fn nested_values_reject_an_unknown_key_and_a_map_accepts_any() {
    let nested: Nested = Nested {
        point: point(),
        points: vec![point()],
        by_name: HashMap::from([("any".to_string(), point())]),
    };
    let written: Value = serde_json::to_value(&nested).expect("serialize");
    let mut unknown: Vec<Value> = vec![written; 4];
    unknown[0]["z"] = json!(1);
    unknown[1]["point"]["z"] = json!(1);
    unknown[2]["points"][0]["z"] = json!(1);
    unknown[3]["by_name"]["any"]["z"] = json!(1);
    check("Nested", &[nested], &unknown);
}

#[test]
fn unit_empty_and_wrapping_structs_keep_their_values() {
    check("Unit", &[Unit], &[]);
    check("Empty", &[Empty {}], &[json!({"z": 1})]);
    check("Wrapped", &[Wrapped(point())], &[json!({"x": 1, "z": 1})]);
    check(
        "Transparent",
        &[Transparent { point: point() }],
        &[json!({"x": 1, "z": 1})],
    );
}

#[test]
fn a_flattening_struct_is_closed_once_over_all_its_keys() {
    let flattens = || Flattens {
        id: 1,
        point: point(),
    };
    check(
        "Flattens",
        &[flattens()],
        &[json!({"id": 1, "x": 1, "z": 1})],
    );
    check(
        "FlattensTwice",
        &[FlattensTwice {
            name: "n".to_string(),
            flattens: flattens(),
            color: color(),
        }],
        &[json!({"name": "n", "id": 1, "x": 1, "red": 3, "z": 1})],
    );
    check(
        "FlattensAndHolds",
        &[FlattensAndHolds {
            held: point(),
            part: point(),
        }],
        &[
            json!({"held": {"x": 1}, "x": 1, "z": 1}),
            json!({"held": {"x": 1, "z": 1}, "x": 1}),
        ],
    );
    check(
        "Page<Point>",
        &[Page {
            items: vec![point()],
            first: point(),
        }],
        &[
            json!({"items": [], "x": 1, "z": 1}),
            json!({"items": [{"x": 1, "z": 1}], "x": 1}),
        ],
    );
}

#[test]
fn a_flattened_option_keeps_its_keys() {
    check(
        "FlattensOption",
        &[
            FlattensOption {
                id: 1,
                color: Some(color()),
            },
            FlattensOption { id: 1, color: None },
        ],
        &[json!({"id": 1, "red": 3, "z": 1}), json!({"id": 1, "z": 1})],
    );
}

#[test]
fn a_flattened_map_keeps_the_object_open() {
    let rest: BTreeMap<String, Value> = BTreeMap::from([("any".to_string(), json!([1]))]);
    check(
        "FlattensMap",
        &[FlattensMap {
            id: 1,
            point: point(),
            rest,
        }],
        &[],
    );
    check(
        "FlattensValue",
        &[FlattensValue {
            id: 1,
            rest: json!({"any": 1}),
        }],
        &[],
    );
}

#[test]
fn externally_tagged_payloads_reject_an_unknown_key() {
    check(
        "External",
        &externals(),
        &[
            json!({"newtype": {"x": 1, "z": 1}}),
            json!({"struct": {"a": 1, "point": {"x": 1}, "z": 1}}),
            json!({"flattens": {"a": 1, "x": 1, "z": 1}}),
        ],
    );
}

fn internals() -> Vec<Internal> {
    vec![
        Internal::Unit,
        Internal::Newtype(point()),
        Internal::Flattening(Box::new(FlattensOne {
            color: color(),
            one: 1,
        })),
        Internal::Struct {
            a: 1,
            point: point(),
        },
        Internal::Flattens {
            a: 1,
            point: point(),
        },
        Internal::Nested(External::Newtype(point())),
        Internal::Nested(External::Struct {
            a: 1,
            point: point(),
        }),
    ]
}

#[test]
fn internally_tagged_payloads_are_closed_with_the_tag() {
    check(
        "Internal",
        &internals(),
        &[
            json!({"kind": "Newtype", "x": 1, "z": 1}),
            json!({"kind": "Flattening", "red": 3, "one": 1, "z": 1}),
            json!({"kind": "Struct", "a": 1, "point": {"x": 1}, "z": 1}),
            json!({"kind": "Flattens", "a": 1, "x": 1, "z": 1}),
            json!({"kind": "Nested", "newtype": {"x": 1, "z": 1}}),
        ],
    );
}

fn adjacents() -> Vec<Adjacent> {
    vec![
        Adjacent::Unit,
        Adjacent::Newtype(point()),
        Adjacent::Struct { a: 1 },
    ]
}

#[test]
fn adjacently_tagged_objects_and_payloads_reject_an_unknown_key() {
    check(
        "Adjacent",
        &adjacents(),
        &[
            json!({"t": "Unit", "z": 1}),
            json!({"t": "Newtype", "c": {"x": 1}, "z": 1}),
            json!({"t": "Newtype", "c": {"x": 1, "z": 1}}),
            json!({"t": "Struct", "c": {"a": 1, "z": 1}}),
        ],
    );
}

#[test]
fn untagged_payloads_reject_an_unknown_key() {
    check(
        "Untagged",
        &[
            Untagged::Struct {
                a: 1,
                point: point(),
            },
            Untagged::Newtype(point()),
            Untagged::Color(color()),
            Untagged::Text("t".to_string()),
            Untagged::List(vec![point()]),
            Untagged::Flattens {
                b: 1,
                color: color(),
            },
        ],
        &[
            json!({"a": 1, "point": {"x": 1}, "z": 1}),
            json!({"x": 1, "z": 1}),
            json!({"b": 1, "red": 3, "z": 1}),
            json!([{"x": 1, "z": 1}]),
        ],
    );
}

#[test]
fn a_flattened_enum_joins_the_closed_object() {
    let externals: Vec<FlattensExternal> = externals()
        .into_iter()
        .map(|external: External| FlattensExternal { id: 1, external })
        .collect();
    check(
        "FlattensExternal",
        &externals,
        &[
            json!({"id": 1, "newtype": {"x": 1}, "z": 1}),
            json!({"id": 1, "newtype": {"x": 1, "z": 1}}),
        ],
    );
    let internals: Vec<FlattensInternal> = internals()
        .into_iter()
        .map(|internal: Internal| FlattensInternal { id: 1, internal })
        .collect();
    check(
        "FlattensInternal",
        &internals,
        &[
            json!({"id": 1, "kind": "Unit", "z": 1}),
            json!({"id": 1, "kind": "Newtype", "x": 1, "z": 1}),
        ],
    );
    let adjacents: Vec<FlattensAdjacent> = adjacents()
        .into_iter()
        .map(|adjacent: Adjacent| FlattensAdjacent { id: 1, adjacent })
        .collect();
    check(
        "FlattensAdjacent",
        &adjacents,
        &[json!({"id": 1, "t": "Newtype", "c": {"x": 1}, "z": 1})],
    );
    let untagged = || {
        [
            UntaggedObjects::Point(point()),
            UntaggedObjects::Color(color()),
            UntaggedObjects::Struct { z: 1 },
        ]
    };
    check(
        "FlattensUntagged",
        &untagged().map(|untagged: UntaggedObjects| FlattensUntagged { id: 1, untagged }),
        &[json!({"id": 1, "x": 1, "other": 1})],
    );
    let mut optional: Vec<FlattensOptionalEnum> = untagged()
        .map(|untagged: UntaggedObjects| FlattensOptionalEnum {
            id: 1,
            untagged: Some(untagged),
            external: Some(External::Newtype(point())),
        })
        .into_iter()
        .collect();
    optional.push(FlattensOptionalEnum {
        id: 1,
        untagged: None,
        external: None,
    });
    check(
        "FlattensOptionalEnum",
        &optional,
        &[json!({"id": 1, "other": 1})],
    );
}

#[test]
fn recursive_types_are_closed_at_every_level() {
    let tree: Tree = Tree::All {
        of: vec![
            Tree::Leaf(point()),
            Tree::Not {
                inner: Box::new(Tree::Leaf(point())),
            },
        ],
    };
    check(
        "Tree",
        &[tree],
        &[
            json!({"op": "Leaf", "x": 1, "z": 1}),
            json!({"op": "Not", "inner": {"op": "Leaf", "x": 1, "z": 1}}),
        ],
    );
    let node: Node = Node {
        value: 1,
        children: vec![Branch {
            label: "l".to_string(),
            node: Node {
                value: 2,
                children: vec![Branch {
                    label: "m".to_string(),
                    node: Node {
                        value: 3,
                        children: Vec::new(),
                    },
                }],
            },
        }],
    };
    let unknown: Vec<Value> = vec![
        json!({"value": 1, "children": [], "z": 1}),
        json!({"value": 1, "children": [{"label": "l", "value": 1, "children": [], "z": 1}]}),
    ];
    check("Branch", &node.children.clone(), &[]);
    check("Node", &[node], &unknown);
}

#[test]
fn keys_that_are_only_written_are_accepted() {
    let more = || WritesMore {
        computed: 1,
        renamed: 2,
        two_words: 3,
        read_only: 4,
        skipped: 5,
    };
    check(
        "WritesMore",
        &[more()],
        &[json!({"z": 1}), json!({"skipped": 1})],
    );
    check(
        "FlattensWritesMore",
        &[FlattensWritesMore {
            id: 1,
            more: more(),
        }],
        &[json!({"id": 1, "z": 1})],
    );
    check("Tagged", &[Tagged { a: 1 }], &[json!({"a": 1, "z": 1})]);
    check(
        "WritesMoreVariant",
        &[WritesMoreVariant::Struct {
            two_words: 1,
            more: 1,
        }],
        &[json!({"Struct": {"z": 1}})],
    );
}

#[test]
fn a_type_that_writes_keys_its_attributes_do_not_name_stays_open() {
    check(
        "FlattensUnread",
        &[FlattensUnread {
            id: 1,
            point: point(),
        }],
        &[],
    );
    check("Converted", &[Converted { a: 1 }], &[]);
    check("ConvertedNewtype", &[ConvertedNewtype(point())], &[]);
}

#[test]
fn a_type_that_names_its_keys_itself_is_left_open() {
    check("NamesItsKeys", &[NamesItsKeys { a: 1, b: 1 }], &[]);
    check(
        "NamesItsParts",
        &[NamesItsParts {
            id: 1,
            untagged: UntaggedObjects::Point(point()),
        }],
        &[],
    );
}

#[test]
fn an_untagged_enum_that_writes_a_variant_it_does_not_read_stays_open() {
    let written = || {
        [
            WritesUnreadUntagged::A { a: 1 },
            WritesUnreadUntagged::Point(point()),
            WritesUnreadUntagged::B { a: 1, b: 1 },
            WritesUnreadUntagged::C { x: 1, c: 1 },
        ]
    };
    check("WritesUnreadUntagged", &written(), &[]);
    check(
        "FlattensWritesUnreadUntagged",
        &written().map(|part: WritesUnreadUntagged| FlattensWritesUnreadUntagged { id: 1, part }),
        &[],
    );
    check(
        "FlattensReadsNumber",
        &[FlattensReadsNumber {
            id: 1,
            part: Some(ReadsNumber::Object { b: 1 }),
        }],
        &[],
    );
}

#[test]
fn an_object_flattening_an_enum_that_writes_a_variant_it_does_not_read_stays_open() {
    check(
        "FlattensWritesUnreadInternal",
        &[
            WritesUnreadInternal::A { a: 1 },
            WritesUnreadInternal::B { b: 1 },
            WritesUnreadInternal::Other,
        ]
        .map(|part: WritesUnreadInternal| FlattensWritesUnreadInternal { id: 1, part }),
        &[],
    );
    check(
        "FlattensWritesUnreadExternal",
        &[
            WritesUnreadExternal::A { a: 1 },
            WritesUnreadExternal::B { b: 1 },
            WritesUnreadExternal::C { c: 1 },
        ]
        .map(|part: WritesUnreadExternal| FlattensWritesUnreadExternal {
            id: 1,
            part: Some(part),
        }),
        &[],
    );
}

#[test]
fn an_enum_that_writes_a_variant_under_another_name_stays_open() {
    check(
        "FlattensWritesOtherName",
        &[FlattensWritesOtherName {
            id: 1,
            part: Some(WritesOtherName::A { a: 1 }),
        }],
        &[],
    );
    check(
        "FlattensWritesOtherNames",
        &[WritesOtherNames::UnitOnly, WritesOtherNames::BothWords].map(|part: WritesOtherNames| {
            FlattensWritesOtherNames {
                id: 1,
                part: Some(part),
            }
        }),
        &[],
    );
    check(
        "SwapsNames",
        &[SwapsNames::A { a: 1 }, SwapsNames::B { b: 1 }],
        &[],
    );
}

#[test]
fn an_enum_that_writes_a_variant_under_an_alias_is_closed() {
    check(
        "FlattensWritesAnAlias",
        &[FlattensWritesAnAlias {
            id: 1,
            part: WritesAnAlias::BothWords { a: 1 },
        }],
        &[
            json!({"id": 1, "both_words": {"a": 1}, "z": 1}),
            json!({"id": 1, "both_words": {"a": 1, "z": 1}}),
        ],
    );
}

#[test]
fn the_payloads_of_a_type_written_as_another_stay_open() {
    check(
        "ConvertedEnum",
        &[ConvertedEnum::A { a: 1 }, ConvertedEnum::B { b: 1 }],
        &[],
    );
    check("ConvertedAdjacent", &[ConvertedAdjacent::A { a: 1 }], &[]);
}

#[test]
fn an_object_flattening_a_number_written_as_an_object_stays_open() {
    check(
        "FlattensConvertedNumber",
        &[FlattensConvertedNumber {
            id: 1,
            part: Some(ConvertedNumber(1)),
        }],
        &[],
    );
}

#[test]
fn a_flattened_optional_external_enum_is_closed_in_every_dialect() {
    let flattens = |part: Option<Letters>| FlattensOptionalExternal { id: 1, part };
    check(
        "FlattensOptionalExternal",
        &[
            flattens(None),
            flattens(Some(Letters::A { a: 1 })),
            flattens(Some(Letters::B { b: 1 })),
            flattens(Some(Letters::C)),
        ],
        &[
            json!({"id": 1, "z": 1}),
            json!({"id": 1, "A": {"a": 1}, "z": 1}),
        ],
    );
}

#[test]
fn a_flattened_external_enum_takes_one_variant_key_in_every_dialect() {
    let written = || {
        [Payloads::Q { q: 1 }, Payloads::R(color())]
            .map(|part: Payloads| FlattensPayloads { id: 1, part })
    };
    check(
        "FlattensPayloads",
        &written(),
        &[
            json!({"id": 1, "Q": {"q": 1}, "R": {"red": 1}}),
            json!({"id": 1, "Q": {"q": 1}, "z": 1}),
            json!({"id": 1}),
        ],
    );
    check(
        "FlattensPayloadsTwoDeep",
        &written().map(|part: FlattensPayloads| FlattensPayloadsTwoDeep {
            name: "n".to_string(),
            part,
            point: point(),
        }),
        &[json!({"name": "n", "id": 1, "Q": {"q": 1}, "R": {"red": 1}, "x": 1})],
    );
}

#[test]
fn a_name_an_untagged_variant_does_not_write_leaves_the_enum_closed() {
    check(
        "RenamesUntagged",
        &[
            RenamesUntagged::OneTwo { a: 1 },
            RenamesUntagged::Three { b: 1 },
        ],
        &[json!({"a": 1, "zz": 1}), json!({"b": 1, "zz": 1})],
    );
    check(
        "RenamesUntaggedVariant",
        &[
            RenamesUntaggedVariant::Tagged { a: 1 },
            RenamesUntaggedVariant::Untagged { b: 1 },
        ],
        &[
            json!({"Tagged": {"a": 1, "zz": 1}}),
            json!({"b": 1, "zz": 1}),
        ],
    );
}

#[test]
fn an_untagged_variant_that_is_only_written_leaves_the_enum_open() {
    check(
        "FlattensWritesUnreadUntaggedVariant",
        &[
            WritesUnreadUntaggedVariant::Tagged { a: 1 },
            WritesUnreadUntaggedVariant::Untagged { b: 1 },
        ]
        .map(
            |part: WritesUnreadUntaggedVariant| FlattensWritesUnreadUntaggedVariant {
                id: 1,
                part: Some(part),
            },
        ),
        &[],
    );
    check(
        "RenamesUnreadUntagged",
        &[
            RenamesUnreadUntagged::A { a: 1 },
            RenamesUnreadUntagged::Both { a: 1, b: 1 },
        ],
        &[],
    );
}

#[test]
fn a_type_written_as_another_may_write_the_keys_of_several_variants() {
    check(
        "ConvertedLetters",
        &[ConvertedLetters {
            letters: Letters::A { a: 1 },
        }],
        &[],
    );
}

#[test]
fn a_resource_that_flattens_an_enum_generates_in_every_dialect() {
    check(
        "HoldsResource",
        &[HoldsResource {
            resource: Resource {
                id: 1,
                untagged: UntaggedObjects::Point(point()),
            },
        }],
        &[],
    );
    check(
        "HoldsPlainResource",
        &[HoldsPlainResource {
            resource: PlainResource { a: 1 },
        }],
        &[json!({"resource": {"a": 1, "z": 1}})],
    );
}

#[test]
fn a_definition_the_schema_leaves_unused_does_not_fail_the_closed_one() {
    check(
        "LeavesResourceOut",
        &[
            LeavesResourceOut { part: None },
            LeavesResourceOut {
                part: Some(OwnsAndFlattensHolder {
                    own: HoldsPlainResource {
                        resource: PlainResource { a: 1 },
                    },
                    part: Some(UntaggedHolder::B { b: 1 }),
                }),
            },
        ],
        &[json!({"z": 1})],
    );
}

#[test]
fn an_option_two_levels_down_keeps_the_key_of_a_payload_serde_rejects() {
    check(
        "FlattensTwoDeep",
        &[WritesOtherField::A { a: 1 }, WritesOtherField::B { b: 1 }].map(
            |part: WritesOtherField| FlattensTwoDeep {
                id: 1,
                part: FlattensWritesOtherField { part: Some(part) },
            },
        ),
        &[json!({"id": 1, "A": {"out": 1}, "z": 1})],
    );
}

#[test]
fn the_default_leaves_every_object_open() {
    let open: Value = from_text(
        SHAPES,
        "from_rust_additional_properties",
        Some("FlattensTwice"),
        ReverseCodeGenSettings::default(),
    );
    let expected: [bool; 2] = [false, false];
    let actual: [bool; 2] = ["additionalProperties", "unevaluatedProperties"]
        .map(|keyword: &str| open.to_string().contains(keyword));
    assert_eq!(expected, actual);
}

#[test]
fn internally_tagged_payloads_of_every_kind_keep_their_values() {
    let untagged = || UntaggedObjects::Color(color());
    check(
        "InternalPayloads",
        &[
            InternalPayloads::Map(BTreeMap::from([("any".to_string(), 1)])),
            InternalPayloads::Unit(Unit),
            InternalPayloads::Empty(Empty {}),
            InternalPayloads::Untagged(untagged()),
            InternalPayloads::Adjacent(Adjacent::Newtype(point())),
            InternalPayloads::Boxed(Box::new(FlattensUntagged {
                id: 1,
                untagged: untagged(),
            })),
            InternalPayloads::FlattensMap(FlattensMap {
                id: 1,
                point: point(),
                rest: BTreeMap::from([("any".to_string(), json!(1))]),
            }),
        ],
        &[
            json!({"kind": "Empty", "z": 1}),
            json!({"kind": "Untagged", "red": 1, "other": 1}),
            json!({"kind": "Adjacent", "t": "Unit", "z": 1}),
            json!({"kind": "Boxed", "id": 1, "red": 1, "other": 1}),
        ],
    );
}

#[test]
fn an_untagged_variant_beside_tagged_ones_is_closed_on_its_own() {
    let parts = || {
        [
            PartlyUntagged::Struct { a: 1 },
            PartlyUntagged::Point(point()),
            PartlyUntagged::Bare { b: 1 },
        ]
    };
    check(
        "PartlyUntagged",
        &parts(),
        &[
            json!({"Struct": {"a": 1, "z": 1}}),
            json!({"x": 1, "z": 1}),
            json!({"b": 1, "z": 1}),
        ],
    );
    check(
        "FlattensPartlyUntagged",
        &parts().map(|part: PartlyUntagged| FlattensPartlyUntagged { id: 1, part }),
        &[
            json!({"id": 1, "Struct": {"a": 1}, "z": 1}),
            json!({"id": 1, "x": 1, "z": 1}),
        ],
    );
}

#[test]
fn a_map_variant_keeps_the_objects_it_is_part_of_open() {
    let parts = || {
        [
            UntaggedOrMap::Struct { a: 1 },
            UntaggedOrMap::Map(BTreeMap::from([("any".to_string(), 1)])),
        ]
    };
    check(
        "UntaggedOrMap",
        &parts(),
        &[json!({"a": 1, "z": "not a map of numbers"})],
    );
    check(
        "FlattensUntaggedOrMap",
        &parts().map(|part: UntaggedOrMap| FlattensUntaggedOrMap { id: 1, part }),
        &[],
    );
}

#[test]
fn pointers_and_stand_in_types_are_read_through() {
    check(
        "FlattensPointers",
        &[
            FlattensPointers {
                point: Box::new(point()),
                tree: None,
            },
            FlattensPointers {
                point: Box::new(point()),
                tree: Some(Box::new(Tree::Not {
                    inner: Box::new(Tree::Leaf(point())),
                })),
            },
        ],
        &[json!({"x": 1, "z": 1})],
    );
    let stand_in = || ReadsAndWritesPoint(point());
    check(
        "ReadsAndWritesPoint",
        &[stand_in()],
        &[json!({"x": 1, "z": 1})],
    );
    check(
        "UsesReadsAndWritesPoint",
        &[UsesReadsAndWritesPoint {
            held: stand_in(),
            id: 1,
            part: stand_in(),
        }],
        &[
            json!({"held": {"x": 1}, "id": 1, "x": 1, "z": 1}),
            json!({"held": {"x": 1, "z": 1}, "id": 1, "x": 1}),
        ],
    );
}

/// The document text gives for `root` in `dialect`, closed.
fn closed(root: &str, dialect: TargetDialect) -> Value {
    from_text(
        SHAPES,
        "from_rust_additional_properties",
        Some(root),
        ReverseCodeGenSettings {
            dialect: Some(dialect),
            meta_schema: MetaSchema::Omit,
            additional_properties: Some(AdditionalProperties::Deny),
            ..ReverseCodeGenSettings::default()
        },
    )["schema"]
        .take()
}

#[test]
fn an_object_that_names_its_keys_is_closed_the_same_in_every_dialect() {
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let expected: Value = json!({
        "type": "object",
        "properties": {"id": byte, "x": byte, "y": byte},
        "required": ["id", "x"],
        "additionalProperties": false
    });
    for dialect in [
        TargetDialect::Draft202012,
        TargetDialect::Draft07,
        TargetDialect::OpenApi30,
    ] {
        let actual: Value = closed("Flattens", dialect);
        assert_eq!(expected, actual, "{dialect:?}");
    }
}

#[test]
fn an_object_whose_parts_name_keys_is_closed_in_the_words_of_the_dialect() {
    let byte: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let part = |key: &str| -> Value {
        json!({"type": "object", "properties": {key: byte}, "required": [key]})
    };
    let of_three: Value = json!({"anyOf": [
        {"type": "object", "properties": {"x": byte, "y": byte}, "required": ["x"]},
        part("red"),
        part("z")
    ]});
    let expected: [Value; 3] = [
        json!({
            "type": "object",
            "properties": {"id": byte},
            "required": ["id"],
            "allOf": [of_three],
            "unevaluatedProperties": false
        }),
        json!({
            "type": "object",
            "properties": {"id": byte, "x": true, "y": true, "red": true, "z": true},
            "required": ["id"],
            "allOf": [
                of_three,
                {"anyOf": [
                    {"$ref": "#/allOf/0/anyOf/0"},
                    {"properties": {"x": false, "y": false}}
                ]},
                {"anyOf": [{"$ref": "#/allOf/0/anyOf/1"}, {"properties": {"red": false}}]},
                {"anyOf": [{"$ref": "#/allOf/0/anyOf/2"}, {"properties": {"z": false}}]}
            ],
            "additionalProperties": false
        }),
        json!({
            "type": "object",
            "properties": {"id": byte, "x": {}, "y": {}, "red": {}, "z": {}},
            "required": ["id"],
            "allOf": [of_three],
            "additionalProperties": false
        }),
    ];
    let actual: [Value; 3] = [
        TargetDialect::Draft202012,
        TargetDialect::Draft07,
        TargetDialect::OpenApi30,
    ]
    .map(|dialect: TargetDialect| closed("FlattensUntagged", dialect));
    assert_eq!(expected, actual);
}

#[test]
fn a_types_own_additional_properties_win() {
    check("OpenItself", &[OpenItself { a: 1 }], &[]);
    check(
        "StringsItself",
        &[StringsItself { a: 1 }],
        &[json!({"a": 1, "z": 1})],
    );
    check(
        "FlattensOpenItself",
        &[FlattensOpenItself {
            id: 1,
            open: OpenItself { a: 1 },
        }],
        &[],
    );
    check(
        "OpenEnum",
        &[OpenEnum::Struct {
            a: 1,
            point: point(),
        }],
        &[json!({"kind": "Struct", "a": 1, "point": {"x": 1, "z": 1}})],
    );
    let expected: [Value; 3] = [json!(true), json!({"type": "string"}), json!(null)];
    let actual: [Value; 3] = ["OpenItself", "StringsItself", "FlattensOpenItself"]
        .map(|root: &str| closed(root, TargetDialect::Draft202012)["additionalProperties"].take());
    assert_eq!(expected, actual);
    let written: Value = closed("OpenEnum", TargetDialect::Draft202012);
    let expected: [Value; 2] = [json!(true), json!(null)];
    let actual: [Value; 2] = [
        written["unevaluatedProperties"].clone(),
        written["oneOf"][0]["additionalProperties"].clone(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_extended_type_is_closed_as_a_value_and_open_as_a_part() {
    let noted = || Noted { a: 1 };
    check("Noted", &[noted()], &[json!({"a": 1, "z": 1})]);
    let uses = |held_enum: NotedEnum, part_enum: NotedEnum| UsesNoted {
        held: noted(),
        held_enum,
        part: noted(),
        part_enum,
    };
    check(
        "UsesNoted",
        &[
            uses(NotedEnum::Struct { b: 1 }, NotedEnum::Struct { b: 1 }),
            uses(NotedEnum::Newtype(noted()), NotedEnum::Struct { b: 1 }),
        ],
        &[
            json!({
                "held": {"a": 1}, "held_enum": {"kind": "Struct", "b": 1},
                "a": 1, "kind": "Struct", "b": 1, "z": 1
            }),
            json!({
                "held": {"a": 1, "z": 1}, "held_enum": {"kind": "Struct", "b": 1},
                "a": 1, "kind": "Struct", "b": 1
            }),
            json!({
                "held": {"a": 1}, "held_enum": {"kind": "Newtype", "a": 1, "z": 1},
                "a": 1, "kind": "Struct", "b": 1
            }),
        ],
    );
}

#[test]
fn a_types_own_deny_unknown_fields_writes_the_same_beside_the_setting() {
    #[derive(ToJsonSchema, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code)]
    struct Denied {
        id: u8,
        #[serde(flatten)]
        point: Part,
        #[serde(flatten)]
        untagged: Parts,
    }
    #[derive(ToJsonSchema, serde::Deserialize)]
    #[expect(dead_code)]
    struct Part {
        x: u8,
    }
    #[derive(ToJsonSchema, serde::Deserialize)]
    #[serde(tag = "t", content = "c")]
    #[expect(dead_code)]
    enum Parts {
        A(u8),
        B(String),
    }

    let [expected, actual]: [Value; 2] =
        [None, Some(AdditionalProperties::Deny)].map(|additional_properties| {
            as_value(
                &SchemaGenerator::new(ReverseCodeGenSettings {
                    additional_properties,
                    ..ReverseCodeGenSettings::default()
                })
                .into_root_schema_for::<Denied>(),
            )
        });
    assert_eq!(expected, actual);
}

/// Written by hand, saying nothing of other keys.
#[derive(Serialize)]
struct ByHand {
    a: u8,
    b: u8,
}

impl ToJsonSchema for ByHand {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema {
            properties: BTreeMap::from([("a".to_string(), Schema::from(JsonSchema::default()))]),
            ..JsonSchema::default()
        })
    }
}

/// Written by hand, as the schema of a derived type.
#[derive(Serialize)]
struct StandsForPoint(Point);

impl ToJsonSchema for StandsForPoint {
    fn json_schema() -> ReverseCodeGenResult {
        Point::json_schema()
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        Point::json_schema_with(generator)
    }
}

#[derive(ToJsonSchema, Serialize)]
struct UsesByHand {
    held: ByHand,
    #[serde(flatten)]
    part: ByHand,
}

#[derive(ToJsonSchema, Serialize)]
struct UsesStandIn {
    held: StandsForPoint,
    id: u8,
    #[serde(flatten)]
    part: StandsForPoint,
}

#[derive(ToJsonSchema, Serialize)]
#[serde(tag = "kind")]
enum TagsStandIn {
    Point(StandsForPoint),
}

#[test]
fn a_hand_written_type_is_left_as_written() {
    let by_hand = || ByHand { a: 1, b: 2 };
    check_compiled(&[by_hand()], &[]);
    check_compiled(
        &[UsesByHand {
            held: by_hand(),
            part: by_hand(),
        }],
        &[],
    );
}

#[test]
fn a_hand_written_type_that_stands_for_a_derived_one_is_read_as_that_one() {
    let stand_in = || StandsForPoint(point());
    check_compiled(&[stand_in()], &[json!({"x": 1, "z": 1})]);
    check_compiled(
        &[UsesStandIn {
            held: stand_in(),
            id: 1,
            part: stand_in(),
        }],
        &[
            json!({"held": {"x": 1}, "id": 1, "x": 1, "z": 1}),
            json!({"held": {"x": 1, "z": 1}, "id": 1, "x": 1}),
        ],
    );
    check_compiled(
        &[TagsStandIn::Point(stand_in())],
        &[json!({"kind": "Point", "x": 1, "z": 1})],
    );
}

impl From<Point> for ReadsAndWritesPoint {
    fn from(from: Point) -> ReadsAndWritesPoint {
        ReadsAndWritesPoint(from)
    }
}

impl From<ReadsAndWritesPoint> for Point {
    fn from(from: ReadsAndWritesPoint) -> Point {
        from.0
    }
}

#[derive(ToJsonSchema, Serialize)]
#[json_schema(transform = |schema: &mut Value| schema["x-note"] = json!(1))]
struct Rewritten {
    a: u8,
}

#[derive(ToJsonSchema, Serialize)]
struct FlattensRewritten {
    id: u8,
    #[serde(flatten)]
    part: Rewritten,
}

#[test]
fn a_transform_sees_the_closed_type_and_leaves_a_parent_open() {
    check_compiled(&[Rewritten { a: 1 }], &[json!({"a": 1, "z": 1})]);
    check_compiled(
        &[FlattensRewritten {
            id: 1,
            part: Rewritten { a: 1 },
        }],
        &[],
    );
}

/// The types of `mod open`, each with `deny_unknown_fields` in `mod denied`.
macro_rules! open_and_denied {
    ($($name:ident $(#[$attribute:meta])?: $item:tt $body:tt;)*) => {
        #[expect(dead_code)]
        mod open {
            use json_schema_rs_macro::ToJsonSchema;
            $(#[derive(ToJsonSchema, serde::Deserialize)] $(#[$attribute])? pub $item $name $body)*
        }
        #[expect(dead_code)]
        mod denied {
            use json_schema_rs_macro::ToJsonSchema;
            $(#[derive(ToJsonSchema, serde::Deserialize)] $(#[$attribute])? #[serde(deny_unknown_fields)] pub $item $name $body)*
        }

        #[test]
        fn a_closed_type_is_written_as_with_deny_unknown_fields() {
            for dialect in OLD_DRAFTS.into_iter().chain([
                TargetDialect::Draft202012, TargetDialect::Draft07, TargetDialect::OpenApi30,
            ]) {
                let written = |additional_properties: Option<AdditionalProperties>| {
                    SchemaGenerator::new(ReverseCodeGenSettings {
                        dialect: Some(dialect),
                        additional_properties,
                        ..ReverseCodeGenSettings::default()
                    })
                };
                $(
                    let expected: Value = as_value(&written(None).into_root_schema_for::<denied::$name>());
                    let actual: [Value; 2] = [
                        as_value(&written(Some(AdditionalProperties::Deny)).into_root_schema_for::<open::$name>()),
                        as_value(&written(Some(AdditionalProperties::Deny)).into_root_schema_for::<denied::$name>()),
                    ];
                    assert_eq!([expected.clone(), expected], actual, "{} in {dialect:?}", stringify!($name));
                )*
            }
        }
    };
}

open_and_denied! {
    Struct: struct { a: u8, #[serde(alias = "c")] b: Option<u8> };
    NoField: struct {};
    External: enum { Unit, Newtype(u8), Tuple(u8, u8), Struct { a: u8 } };
    Internal #[serde(tag = "t")]: enum { Unit, Struct { a: u8 } };
    Adjacent #[serde(tag = "t", content = "c")]: enum { Unit, Newtype(u8), Struct { a: u8 } };
    Untagged #[serde(untagged)]: enum { Unit, Newtype(u8), Struct { a: u8 } };
}
