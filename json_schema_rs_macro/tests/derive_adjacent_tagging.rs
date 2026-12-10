//! Integration test: the derived schema of an adjacently tagged enum reads what serde reads.
//!
//! - The content key: a variant requires it exactly when serde rejects its absence.
//!   `serde_derive` reads an absent content as a unit for a unit variant, and for a newtype
//!   variant (without `deserialize_with` on the variant) as the field's type through its
//!   missing-field deserializer, which only a type that reads an absent value (an `Option`, a
//!   `Box` of one, `ToJsonSchema::READS_ABSENT`) accepts. A tuple or struct variant always needs
//!   its content.
//! - The tag: serde reads it with `deserialize_enum`, so a one-key object naming the variant and
//!   holding a unit is a tag too. The schema takes that map form only where serde reads the tag
//!   from an owned buffered copy (flattened, inside an internally tagged enum), holding `null` or
//!   `{}`; elsewhere it takes the string only, stricter than serde on purpose (DESIGN.md).
//! - The content a flattened `Option` of the enum leaves after a tag serde rejects reaches the
//!   closed readers after it.
//!
//! The agreement tests run the same instances through `serde_json` and through the derived
//! schema, on every target.

use json_schema_rs::{
    GeneratedSchema, Nullable, ReverseCodeGenResult, ReverseCodeGenSettings, Schema,
    SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Deserializer};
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
fn generated<T: ToJsonSchema>(target: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Asserts that `serde_json` reads `T` from `instances` (as text) as `expected` says, and that
/// the model (`schema()`) and the document (`to_value()`) of `T` accept the same ones on every
/// target.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    assert_verdicts::<T>(instances, expected, expected);
}

/// Asserts that `serde_json` reads `T` from `instances` (as text) as `serde` says, and that the
/// model (`schema()`) and the document (`to_value()`) of `T` accept the ones `schema` says on
/// every target.
fn assert_verdicts<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    serde: &[bool],
    schema: &[bool],
) {
    let read: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| serde_json::from_str::<T>(&instance.to_string()).is_ok())
        .collect();
    assert_eq!(serde, read.as_slice(), "serde's verdicts");
    for target in EVERY_TARGET {
        let generated: GeneratedSchema = generated::<T>(target);
        let model: Schema = Schema::from(generated.schema().clone());
        let text: String = generated.to_value().to_string();
        let document: Schema = Schema::try_from(text.as_str()).expect("parse");
        for (kind, candidate) in [("model", &model), ("document", &document)] {
            let actual: Vec<bool> = instances
                .iter()
                .map(|instance: &Value| json_schema_rs::validate(candidate, instance).is_ok())
                .collect();
            assert_eq!(schema, actual.as_slice(), "{target:?} {kind}: {text}");
        }
    }
}

/// The instances most cases check: the content absent, `null`, a number and a string.
fn instances() -> [Value; 4] {
    [
        json!({"t": "A"}),
        json!({"t": "A", "c": null}),
        json!({"t": "A", "c": 1}),
        json!({"t": "A", "c": "x"}),
    ]
}

/// A test that the adjacently tagged enum whose only variant `A` is the newtype over `$ty` (with
/// the variant's attributes `$variant` and the field's `$field`) agrees with serde on
/// [`instances`], with serde's verdicts `$expected`.
macro_rules! agrees {
    (
        $test:ident,
        $(#[$variant:meta])*
        ($(#[$field:meta])* $ty:ty),
        $expected:expr
    ) => {
        #[test]
        fn $test() {
            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = "t", content = "c")]
            enum Adjacent {
                $(#[$variant])*
                A($(#[$field])* $ty),
            }
            // Reads the field, whose type may or may not be one `dead_code` reports.
            let _ = |Adjacent::A(field): Adjacent| -> $ty { field };
            assert_agrees::<Adjacent>(&instances(), &$expected);
        }
    };
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentOption(Option<u8>);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOption(Option<u8>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Option<u8>")]
struct FromOption;

impl From<Option<u8>> for FromOption {
    fn from(_: Option<u8>) -> Self {
        FromOption
    }
}

/// A type with hand-written impls that reads an `Option`.
struct HandWritten;

impl<'de> Deserialize<'de> for HandWritten {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<u8>::deserialize(deserializer).map(|_: Option<u8>| HandWritten)
    }
}

impl ToJsonSchema for HandWritten {
    const READS_ABSENT: bool = true;

    fn json_schema() -> ReverseCodeGenResult {
        Option::<u8>::json_schema()
    }
}

/// A type with no `ToJsonSchema`, for fields that take their schema from `json_schema(with)`.
#[derive(Deserialize)]
#[expect(dead_code)]
struct Opaque(u8);

fn read_plain_option<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u8>, D::Error> {
    Option::deserialize(deserializer)
}

type Maybe = Option<u8>;

// --- Types that read an absent value: the content key is optional ---

agrees!(option, (Option<u8>), [true, true, true, false]);
agrees!(boxed_option, (Box<Option<u8>>), [true, true, true, false]);
agrees!(nullable, (Nullable<u8>), [true, true, true, false]);
agrees!(
    option_of_option,
    (Option<Option<u8>>),
    [true, true, true, false]
);
agrees!(option_alias, (Maybe), [true, true, true, false]);
agrees!(
    transparent_option,
    (TransparentOption),
    [true, true, true, false]
);
agrees!(from_option, (FromOption), [true, true, true, false]);
agrees!(hand_written, (HandWritten), [true, true, true, false]);
agrees!(
    with_schema_of_an_option,
    (#[json_schema(with = "Option<u8>")] Option<Opaque>),
    [true, true, true, false]
);

// serde reads an absent content through the field's type whatever the field's own attributes.
agrees!(
    field_deserialize_with,
    (#[serde(deserialize_with = "read_plain_option")] Option<u8>),
    [true, true, true, false]
);

// A skipped field still reads an absent content as its type; a present one must be `null`.
agrees!(
    skipped_option,
    (#[serde(skip)] Option<u8>),
    [true, true, false, false]
);

// --- Types that reject an absent value: the content key is required ---

agrees!(number, (u8), [false, false, true, false]);
agrees!(unit_type, (()), [false, true, false, false]);
agrees!(
    newtype_struct_of_option,
    (NewtypeOption),
    [false, true, true, false]
);
agrees!(
    skipped_number,
    (#[serde(skip)]
    u8),
    [false, true, false, false]
);
agrees!(
    field_default,
    (#[serde(default)]
    u8),
    [false, false, true, false]
);
agrees!(
    with_schema_of_a_number,
    (#[json_schema(with = "u8")]
    Opaque),
    [false, false, true, false]
);

// `deserialize_with` on the variant: serde reports the content missing.
agrees!(
    variant_deserialize_with,
    #[serde(deserialize_with = "read_plain_option")]
    (Option<u8>),
    [false, true, true, false]
);

// --- Other variant shapes ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum Shapes {
    Unit,
    Tuple(Option<u8>, Option<u8>),
    Struct {
        a: Option<u8>,
    },
    #[serde(rename = "Defaulted")]
    Defaulted {
        #[serde(default)]
        a: u8,
    },
    Option(Option<u8>),
}

#[test]
fn only_unit_and_option_newtype_variants_read_an_absent_content() {
    assert_agrees::<Shapes>(
        &[
            json!({"t": "Unit"}),
            json!({"t": "Unit", "c": null}),
            json!({"t": "Tuple"}),
            json!({"t": "Tuple", "c": [null, 1]}),
            json!({"t": "Struct"}),
            json!({"t": "Struct", "c": {}}),
            json!({"t": "Defaulted"}),
            json!({"t": "Defaulted", "c": {}}),
            json!({"t": "Option"}),
            json!({"t": "Option", "c": 1}),
        ],
        &[
            true, true, false, true, false, true, false, true, true, true,
        ],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c", deny_unknown_fields)]
#[expect(dead_code)]
enum Denying {
    A(Option<u8>),
}

#[test]
fn denying_enum_reads_an_absent_option_content_and_no_other_key() {
    assert_agrees::<Denying>(
        &[
            json!({"t": "A"}),
            json!({"t": "A", "c": 1}),
            json!({"t": "A", "x": 1}),
        ],
        &[true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
enum Generic<T> {
    A(T),
}

#[test]
fn generic_variant_asks_the_type_argument() {
    assert_agrees::<Generic<Option<u8>>>(&instances(), &[true, true, true, false]);
    assert_agrees::<Generic<u8>>(&instances(), &[false, false, true, false]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Flattening {
    #[serde(flatten)]
    e: Generic<Option<u8>>,
    n: u8,
}

#[test]
fn flattened_enum_reads_an_absent_option_content() {
    assert_agrees::<Flattening>(
        &[
            json!({"t": "A", "n": 1}),
            json!({"t": "A", "c": 2, "n": 1}),
            json!({"n": 1}),
        ],
        &[true, true, false],
    );
}

// --- The other representations read no absent payload this way ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum External {
    A(Option<u8>),
}

#[test]
fn externally_tagged_option_needs_its_payload() {
    assert_agrees::<External>(
        &[json!("A"), json!({"A": null}), json!({"A": 1}), json!({})],
        &[false, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Inner {
    x: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum Internal {
    A(Option<Inner>),
}

#[test]
fn internally_tagged_option_reads_the_tagged_object() {
    assert_agrees::<Internal>(
        &[
            json!({"t": "A"}),
            json!({"t": "A", "x": 1}),
            json!({"t": "A", "x": "y"}),
        ],
        &[true, true, false],
    );
}

// --- The tag in map form ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum AdjacentWithUnit {
    A,
    #[serde(alias = "Bee")]
    B(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum AdjacentWithOther {
    A,
    B(u8),
    #[serde(other)]
    O,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAdjacentWithUnit {
    #[serde(flatten)]
    a: AdjacentWithUnit,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAdjacentWithOther {
    #[serde(flatten)]
    a: AdjacentWithOther,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedAdjacent {
    X(AdjacentWithUnit),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "k")]
#[expect(dead_code)]
enum InternalAdjacent {
    X(AdjacentWithUnit),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "k")]
#[expect(dead_code)]
enum InternalAdjacentWithOther {
    X(AdjacentWithOther),
}

/// Map-form tags, and the strings and malformed objects around them.
fn map_tags() -> [Value; 14] {
    [
        json!({"t": "B", "z": 1}),
        json!({"t": {"B": null}, "z": 1}),
        json!({"z": 1, "t": {"B": null}}),
        json!({"t": {"Bee": null}, "z": 1}),
        json!({"t": {"B": {}}, "z": 1}),
        json!({"t": {"A": null}}),
        json!({"t": {"A": {}}}),
        json!({"t": {"C": null}}),
        json!({"t": {"B": null, "A": null}, "z": 1}),
        json!({"t": {}}),
        json!({"t": {"B": 1}, "z": 1}),
        json!({"t": {"B": []}, "z": 1}),
        json!({"t": {"A": {"x": 1}}}),
        json!({"t": 1, "z": 1}),
    ]
}

/// [`map_tags`], each with the internal tag `"k": "X"` added.
fn internally_tagged_map_tags() -> [Value; 14] {
    map_tags().map(|mut instance: Value| {
        instance
            .as_object_mut()
            .expect("an object")
            .insert("k".to_string(), json!("X"));
        instance
    })
}

/// Only the string tag: the first of [`map_tags`].
const STRING_TAG_ONLY: [bool; 14] = [
    true, false, false, false, false, false, false, false, false, false, false, false, false, false,
];

#[test]
fn a_plain_tag_is_only_the_string_though_serde_also_reads_a_one_key_object_holding_null() {
    let serde: [bool; 14] = [
        true, true, true, true, false, true, false, false, false, false, false, false, false, false,
    ];
    assert_verdicts::<AdjacentWithUnit>(&map_tags(), &serde, &STRING_TAG_ONLY);
    assert_verdicts::<UntaggedAdjacent>(&map_tags(), &serde, &STRING_TAG_ONLY);
}

#[test]
fn a_buffered_tag_is_also_a_one_key_object_holding_null_or_an_empty_object() {
    let expected: [bool; 14] = [
        true, true, true, true, true, true, true, false, false, false, false, false, false, false,
    ];
    assert_agrees::<FlattensAdjacentWithUnit>(&map_tags(), &expected);
    assert_agrees::<InternalAdjacent>(&internally_tagged_map_tags(), &expected);
}

#[test]
fn an_other_variant_reads_any_other_key_of_a_buffered_map_form_tag() {
    let serde: [bool; 14] = [
        true, true, true, false, false, true, false, true, false, false, false, false, false, false,
    ];
    assert_verdicts::<AdjacentWithOther>(&map_tags(), &serde, &STRING_TAG_ONLY);
    let buffered: [bool; 14] = [
        true, true, true, false, true, true, true, true, false, false, false, false, false, false,
    ];
    assert_agrees::<FlattensAdjacentWithOther>(&map_tags(), &buffered);
    assert_agrees::<InternalAdjacentWithOther>(&internally_tagged_map_tags(), &buffered);
}

// --- The content a flattened `Option` leaves after a rejected tag ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum Adjacent {
    A(u8),
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedStruct {
    A { a: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalAdjacentAndUntagged {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    u: Option<UntaggedStruct>,
}

/// Instances whose tag, when there, comes before the content: the order the schema assumes.
fn left_contents() -> [Value; 7] {
    [
        json!({"t": "C", "z": 1}),
        json!({"t": {"C": null}, "z": 1}),
        json!({"t": "A", "z": 1}),
        json!({"t": {"A": null}, "z": 1}),
        json!({"t": "C"}),
        json!({"z": 1}),
        json!({}),
    ]
}

// Read in this order, the enum rejects the tag and leaves the content, which the parent rejects.
#[test]
fn a_deny_unknown_fields_parent_rejects_the_content_left_after_a_rejected_tag() {
    assert_agrees::<DeniesBesideOptionalAdjacentAndUntagged>(
        &left_contents(),
        &[false, false, true, true, true, true, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalOne {
    A(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesFlatteningOptionalExternal {
    #[serde(flatten)]
    e: Option<ExternalOne>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalAdjacentThenClosedReader {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    w: DeniesFlatteningOptionalExternal,
}

// Read in this order, the enum leaves the content to the closed reader after it, which rejects it.
#[test]
fn a_closed_reader_after_an_optional_adjacent_rejects_the_content_left_after_a_rejected_tag() {
    assert_agrees::<OptionalAdjacentThenClosedReader>(
        &left_contents(),
        &[false, false, true, true, true, true, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Content {
    z: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesWithALaterReaderOfTheContent {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    u: Option<UntaggedStruct>,
    #[serde(flatten)]
    c: Content,
}

// A later field reads the content the enum leaves, so the parent sees no unknown key.
#[test]
fn a_later_reader_of_the_content_takes_what_a_rejected_tag_leaves() {
    assert_agrees::<DeniesWithALaterReaderOfTheContent>(
        &left_contents(),
        &[true, true, true, true, true, true, true],
    );
}
