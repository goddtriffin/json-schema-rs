//! Integration test: the std types serde reads have schemas that match what serde reads and
//! writes. `usize`, `isize`, the 128-bit integers and the `NonZero` integers keep their range;
//! `char` is a one-character string; a tuple is an array of one item per element; `[T; N]` is
//! an array of exactly `N` items; the other sequences are arrays; maps keep their key type's
//! property names; the wrappers have the schema of what they hold; `Duration` is its two
//! fields. The agreement tests run the same instances through serde and through the schema, on
//! every target, for the model (`schema()`) and the target document (`to_value()`) alike; the
//! round-trip tests check that what serde writes validates.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::num::NonZeroU8;
use std::time::Duration;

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

/// Every std type the derive's fields commonly hold.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct StdFields {
    index: usize,
    offset: isize,
    letter: char,
    pair: (u8, String),
    rgb: [u8; 3],
    queue: VecDeque<u8>,
    by_id: BTreeMap<u32, String>,
    shared: Box<str>,
    timeout: Duration,
    count: NonZeroU8,
    wide: u128,
}

#[test]
fn derive_with_std_fields_reads_what_serde_reads() {
    let instance: Value = json!({
        "index": 7,
        "offset": -1,
        "letter": "x",
        "pair": [1, "a"],
        "rgb": [1, 2, 3],
        "queue": [4],
        "by_id": {"10": "ten"},
        "shared": "s",
        "timeout": {"secs": 1, "nanos": 5},
        "count": 1,
        "wide": 1,
    });
    let mut bad_key: Value = instance.clone();
    bad_key["by_id"] = json!({"x": "ten"});
    let mut short_rgb: Value = instance.clone();
    short_rgb["rgb"] = json!([1, 2]);
    let mut zero_count: Value = instance.clone();
    zero_count["count"] = json!(0);
    assert_agrees::<StdFields>(
        &[instance, bad_key, short_rgb, zero_count],
        &[true, false, false, false],
    );
}

#[test]
fn derive_with_std_fields_output_validates() {
    let value: StdFields = StdFields {
        index: usize::MAX,
        offset: isize::MIN,
        letter: 'é',
        pair: (255, "b".to_string()),
        rgb: [0, 128, 255],
        queue: VecDeque::from([1, 2]),
        by_id: BTreeMap::from([(0, "zero".to_string()), (u32::MAX, "max".to_string())]),
        shared: "shared".into(),
        timeout: Duration::new(u64::MAX, 999_999_999),
        count: NonZeroU8::MAX,
        wide: u128::from(u64::MAX),
    };
    assert_output_validates(&value);
}

#[test]
fn usize_reads_non_negative_integers() {
    assert_agrees::<usize>(
        &[json!(0), json!(u64::MAX), json!(-1), json!(1.5), json!("1")],
        &[true, true, false, false, false],
    );
}

#[test]
fn isize_reads_its_range() {
    assert_agrees::<isize>(
        &[
            json!(i64::MIN),
            json!(i64::MAX),
            json!(u64::MAX),
            json!("1"),
        ],
        &[true, true, false, false],
    );
}

#[test]
fn i128_reads_beyond_i64() {
    assert_agrees::<i128>(
        &[json!(i64::MIN), json!(u64::MAX), json!(1.5), json!("1")],
        &[true, true, false, false],
    );
}

#[test]
fn u128_reads_non_negative_integers() {
    assert_agrees::<u128>(
        &[json!(0), json!(u64::MAX), json!(-1), json!("1")],
        &[true, true, false, false],
    );
}

#[test]
fn non_zero_unsigned_rejects_zero() {
    assert_agrees::<NonZeroU8>(
        &[json!(1), json!(255), json!(0), json!(256)],
        &[true, true, false, false],
    );
}

#[test]
fn non_zero_signed_rejects_only_zero() {
    assert_agrees::<std::num::NonZeroI8>(
        &[json!(-128), json!(-1), json!(1), json!(0), json!(128)],
        &[true, true, true, false, false],
    );
}

#[test]
fn char_reads_one_character() {
    assert_agrees::<char>(
        &[json!("a"), json!("é"), json!(""), json!("ab"), json!(1)],
        &[true, true, false, false, false],
    );
}

#[test]
fn tuple_reads_one_item_per_element() {
    assert_agrees::<(u8, String)>(
        &[
            json!([1, "a"]),
            json!([1]),
            json!([1, "a", 2]),
            json!(["a", 1]),
            json!({"0": 1, "1": "a"}),
        ],
        &[true, false, false, false, false],
    );
}

#[test]
fn single_tuple_reads_one_item() {
    assert_agrees::<(bool,)>(
        &[json!([true]), json!([]), json!(true)],
        &[true, false, false],
    );
}

#[test]
fn array_reads_exactly_its_length() {
    assert_agrees::<[u8; 3]>(
        &[
            json!([1, 2, 3]),
            json!([1, 2]),
            json!([1, 2, 3, 4]),
            json!([1, 2, 256]),
        ],
        &[true, false, false, false],
    );
}

#[test]
fn empty_array_reads_only_the_empty_array() {
    assert_agrees::<[String; 0]>(&[json!([]), json!(["a"]), json!({})], &[true, false, false]);
}

/// An array of `u8`s, one with an item out of range, and an object.
fn sequences_read_arrays_of_their_items_instances() -> (Vec<Value>, Vec<bool>) {
    (
        vec![json!([1, 2]), json!([1, -1]), json!({})],
        vec![true, false, false],
    )
}

#[test]
fn vec_deque_reads_an_array_of_its_items() {
    let (instances, expected) = sequences_read_arrays_of_their_items_instances();
    assert_agrees::<VecDeque<u8>>(&instances, &expected);
}

#[test]
fn linked_list_reads_an_array_of_its_items() {
    let (instances, expected) = sequences_read_arrays_of_their_items_instances();
    assert_agrees::<std::collections::LinkedList<u8>>(&instances, &expected);
}

#[test]
fn binary_heap_reads_an_array_of_its_items() {
    let (instances, expected) = sequences_read_arrays_of_their_items_instances();
    assert_agrees::<std::collections::BinaryHeap<u8>>(&instances, &expected);
}

#[test]
fn boxed_slice_reads_an_array_of_its_items() {
    let (instances, expected) = sequences_read_arrays_of_their_items_instances();
    assert_agrees::<Box<[u8]>>(&instances, &expected);
}

#[test]
fn integer_keyed_map_reads_integer_names() {
    assert_agrees::<HashMap<u8, bool>>(
        &[
            json!({"0": true, "9": true, "255": true}),
            json!({"256": true}),
            json!({"01": true}),
            json!({"-1": true}),
            json!({"1.0": true}),
            json!({"x": true}),
            json!({"1": 1}),
        ],
        &[true, false, false, false, false, false, false],
    );
}

#[test]
fn signed_keyed_map_reads_its_range() {
    assert_agrees::<BTreeMap<i8, bool>>(
        &[
            json!({"-128": true, "127": true, "-9": true}),
            json!({"-129": true}),
            json!({"128": true}),
            json!({"-0": true}),
            json!({"+1": true}),
        ],
        &[true, false, false, false, false],
    );
}

#[test]
fn wide_keyed_map_reads_its_range() {
    assert_agrees::<BTreeMap<i64, bool>>(
        &[
            json!({"-9223372036854775808": true, "9223372036854775807": true}),
            json!({"9223372036854775808": true}),
            json!({"-9223372036854775809": true}),
            json!({"19999999999999999999": true}),
        ],
        &[true, false, false, false],
    );
}

#[test]
fn bool_keyed_map_reads_true_and_false() {
    assert_agrees::<BTreeMap<bool, u8>>(
        &[
            json!({"true": 1, "false": 0}),
            json!({"True": 1}),
            json!({"1": 1}),
        ],
        &[true, false, false],
    );
}

#[test]
fn char_keyed_map_reads_one_character_names() {
    assert_agrees::<BTreeMap<char, u8>>(
        &[
            json!({"a": 1, "é": 2, "\u{1f600}": 3}),
            json!({"ab": 1}),
            json!({"": 1}),
            json!({"\n": 1}),
        ],
        &[true, false, false, true],
    );
}

#[test]
fn string_keyed_map_reads_any_name() {
    assert_agrees::<BTreeMap<Box<str>, u8>>(
        &[json!({"": 1, "any name": 2}), json!({"a": "x"})],
        &[true, false],
    );
}

#[test]
fn integer_keyed_map_output_validates() {
    let value: BTreeMap<i128, u8> = BTreeMap::from([(i128::MIN, 1), (0, 2), (i128::MAX, 3)]);
    assert_output_validates(&value);
}

/// serde reads an internally tagged enum from a copy of the input, where an integer map key
/// fails (`serde-rs/serde#1183`).
#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(tag = "type")]
enum Tagged {
    Counts { by_id: BTreeMap<u32, bool> },
}

#[test]
fn integer_keyed_map_in_buffered_enum_reads_no_entry() {
    assert_agrees::<Tagged>(
        &[
            json!({"type": "Counts", "by_id": {}}),
            json!({"type": "Counts", "by_id": {"1": true}}),
        ],
        &[true, false],
    );
}

/// serde reads the leftover entries of a flattened map from a copy of the input.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct FlattenedIntegerKeys {
    name: String,
    #[serde(flatten)]
    rest: BTreeMap<u32, bool>,
}

#[test]
fn flattened_integer_keyed_map_reads_no_entry() {
    assert_agrees::<FlattenedIntegerKeys>(
        &[json!({"name": "a"}), json!({"name": "a", "1": true})],
        &[true, false],
    );
}

/// serde reads the leftover entries of a flattened map from a copy of the input, which holds no
/// 128-bit integer.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct FlattenedWideValues {
    name: String,
    #[serde(flatten)]
    rest: BTreeMap<String, i128>,
}

#[test]
fn flattened_map_of_i128_reads_no_entry() {
    assert_agrees::<FlattenedWideValues>(
        &[json!({"name": "a"}), json!({"name": "a", "x": 1})],
        &[true, false],
    );
}

/// A `u8` and a string.
fn wrappers_read_what_they_hold_instances() -> (Vec<Value>, Vec<bool>) {
    (vec![json!(1), json!("a")], vec![true, false])
}

#[test]
fn cell_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::cell::Cell<u8>>(&instances, &expected);
}

#[test]
fn ref_cell_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::cell::RefCell<u8>>(&instances, &expected);
}

#[test]
fn mutex_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::sync::Mutex<u8>>(&instances, &expected);
}

#[test]
fn rw_lock_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::sync::RwLock<u8>>(&instances, &expected);
}

#[test]
fn wrapping_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::num::Wrapping<u8>>(&instances, &expected);
}

#[test]
fn reverse_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::cmp::Reverse<u8>>(&instances, &expected);
}

#[test]
fn cow_reads_what_it_holds() {
    let (instances, expected) = wrappers_read_what_they_hold_instances();
    assert_agrees::<std::borrow::Cow<'static, u8>>(&instances, &expected);
}

/// A wrapped `Option` may be absent, as the `Option` alone may.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct WrappedOptional {
    value: std::sync::Mutex<Option<u8>>,
}

#[test]
fn wrapped_option_may_be_absent() {
    assert_agrees::<WrappedOptional>(
        &[json!({}), json!({"value": null}), json!({"value": "a"})],
        &[true, true, false],
    );
}

/// A string and a number.
fn strings_read_any_string_instances() -> (Vec<Value>, Vec<bool>) {
    (vec![json!("a/b"), json!(1)], vec![true, false])
}

#[test]
fn boxed_str_reads_any_string() {
    let (instances, expected) = strings_read_any_string_instances();
    assert_agrees::<Box<str>>(&instances, &expected);
}

#[test]
fn path_buf_reads_any_string() {
    let (instances, expected) = strings_read_any_string_instances();
    assert_agrees::<std::path::PathBuf>(&instances, &expected);
}

#[test]
fn cow_str_reads_any_string() {
    let (instances, expected) = strings_read_any_string_instances();
    assert_agrees::<std::borrow::Cow<'static, str>>(&instances, &expected);
}

#[test]
fn socket_address_reads_a_string() {
    assert_agrees::<std::net::SocketAddr>(&[json!("127.0.0.1:80"), json!(80)], &[true, false]);
}

#[test]
fn ip_address_reads_either_form() {
    assert_agrees::<std::net::IpAddr>(
        &[json!("127.0.0.1"), json!("::1"), json!(1)],
        &[true, true, false],
    );
}

#[test]
fn duration_reads_seconds_and_nanoseconds() {
    assert_agrees::<Duration>(
        &[
            json!({"secs": 1, "nanos": 0}),
            json!({"secs": 1}),
            json!({"secs": 1, "nanos": 0, "extra": 1}),
            json!({"secs": -1, "nanos": 0}),
            json!({"secs": 1, "nanos": 4_294_967_296_u64}),
        ],
        &[true, false, false, false, false],
    );
}

#[test]
fn duration_output_validates() {
    assert_output_validates(&Duration::from_millis(1500));
}

/// serde reads a `char` key from a copy of the input as it does from the text.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct FlattenedCharKeys {
    name: String,
    #[serde(flatten)]
    rest: BTreeMap<char, bool>,
}

#[test]
fn flattened_char_keyed_map_reads_one_character_names() {
    assert_agrees::<FlattenedCharKeys>(
        &[
            json!({"name": "a", "b": true}),
            json!({"name": "a", "bc": true}),
            json!({"name": "a", "b": 1}),
        ],
        &[true, false, false],
    );
}

/// serde reads an internally tagged enum from a copy of the input, which holds no 128-bit
/// integer.
#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(tag = "type")]
enum TaggedWide {
    Value { value: i128 },
}

#[test]
fn wide_integer_in_buffered_enum_reads_nothing() {
    assert_agrees::<TaggedWide>(
        &[
            json!({"type": "Value"}),
            json!({"type": "Value", "value": 1}),
        ],
        &[false, false],
    );
}

#[test]
fn reference_has_the_schema_of_what_it_points_to() {
    let (_, _, expected) = schemas::<u8>(TargetDialect::Draft202012);
    let (_, _, actual) = schemas::<&u8>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

#[test]
fn mutable_reference_output_validates() {
    let mut value: u8 = 7;
    assert_output_validates(&&mut value);
}

#[test]
fn weak_reads_what_option_reads() {
    assert_agrees::<std::rc::Weak<u8>>(
        &[json!(null), json!(5), json!(256), json!("x")],
        &[true, true, false, false],
    );
}

/// serde reads an absent `Weak` field as a dropped one.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct WeakField {
    parent: std::sync::Weak<u8>,
}

#[test]
fn weak_field_may_be_absent() {
    assert_agrees::<WeakField>(
        &[json!({}), json!({"parent": 1}), json!({"parent": "x"})],
        &[true, true, false],
    );
}

#[test]
fn atomic_integer_reads_its_range() {
    assert_agrees::<std::sync::atomic::AtomicU8>(
        &[json!(0), json!(255), json!(256), json!(-1)],
        &[true, true, false, false],
    );
}

#[test]
fn atomic_bool_reads_a_boolean() {
    assert_agrees::<std::sync::atomic::AtomicBool>(&[json!(true), json!(1)], &[true, false]);
}

#[test]
fn atomic_output_validates() {
    assert_output_validates(&std::sync::atomic::AtomicI64::new(i64::MIN));
}

#[test]
fn phantom_data_reads_null() {
    assert_agrees::<std::marker::PhantomData<u8>>(
        &[json!(null), json!(0), json!({}), json!([])],
        &[true, false, false, false],
    );
}

#[test]
fn result_reads_an_externally_tagged_variant() {
    assert_agrees::<Result<u8, String>>(
        &[
            json!({"Ok": 1}),
            json!({"Err": "e"}),
            json!({"Ok": "x"}),
            json!({"Ok": 1, "Err": "e"}),
            json!("Ok"),
            json!({}),
        ],
        &[true, true, false, false, false, false],
    );
}

#[test]
fn result_output_validates() {
    let value: Result<u8, String> = Err("failed".to_string());
    assert_output_validates(&value);
}

/// serde reads a flattened `Result` from its parent's own keys.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct FlattenedResult {
    name: String,
    #[serde(flatten)]
    outcome: Result<u8, String>,
}

#[test]
fn flattened_result_reads_its_variant_from_the_parent() {
    assert_agrees::<FlattenedResult>(
        &[
            json!({"name": "a", "Ok": 1}),
            json!({"name": "a", "Err": "e"}),
            json!({"name": "a"}),
            json!({"name": "a", "Ok": "x"}),
        ],
        &[true, true, false, false],
    );
}

#[test]
fn bound_reads_an_externally_tagged_variant() {
    assert_agrees::<std::ops::Bound<u8>>(
        &[
            json!("Unbounded"),
            json!({"Included": 1}),
            json!({"Excluded": 2}),
            json!({"Included": "x"}),
            json!("Included"),
        ],
        &[true, true, true, false, false],
    );
}

#[test]
fn bound_output_validates() {
    assert_output_validates(&std::ops::Bound::Excluded(3_u8));
}

#[test]
fn range_reads_start_and_end() {
    assert_agrees::<std::ops::Range<u8>>(
        &[
            json!({"start": 1, "end": 2}),
            json!({"start": 1}),
            json!({"start": 1, "end": 2, "step": 1}),
            json!({"start": -1, "end": 2}),
        ],
        &[true, false, false, false],
    );
}

#[test]
fn range_inclusive_output_validates() {
    assert_output_validates(&(1_u8..=4));
}

#[test]
fn range_from_reads_start() {
    assert_agrees::<std::ops::RangeFrom<u8>>(
        &[
            json!({"start": 1}),
            json!({"start": 1, "end": 2}),
            json!({}),
        ],
        &[true, false, false],
    );
}

#[test]
fn range_to_reads_end() {
    assert_agrees::<std::ops::RangeTo<u8>>(
        &[json!({"end": 1}), json!({"start": 1, "end": 2}), json!({})],
        &[true, false, false],
    );
}

#[test]
fn system_time_reads_its_offset_from_the_epoch() {
    assert_agrees::<std::time::SystemTime>(
        &[
            json!({"secs_since_epoch": 1, "nanos_since_epoch": 0}),
            json!({"secs_since_epoch": 1}),
            json!({"secs_since_epoch": 1, "nanos_since_epoch": 0, "extra": 1}),
        ],
        &[true, false, false],
    );
}

#[test]
fn system_time_output_validates() {
    assert_output_validates(&std::time::SystemTime::now());
}

#[cfg(unix)]
#[test]
fn os_string_reads_the_unix_variant() {
    assert_agrees::<std::ffi::OsString>(
        &[
            json!({"Unix": [104, 105]}),
            json!({"Windows": [104]}),
            json!({"Unix": [256]}),
            json!("hi"),
        ],
        &[true, false, false, false],
    );
}

#[cfg(windows)]
#[test]
fn os_string_reads_the_windows_variant() {
    assert_agrees::<std::ffi::OsString>(
        &[
            json!({"Windows": [104, 256]}),
            json!({"Unix": [104]}),
            json!("hi"),
        ],
        &[true, false, false],
    );
}

#[cfg(any(unix, windows))]
#[test]
fn os_string_output_validates() {
    assert_output_validates(&std::ffi::OsString::from("hi"));
}

#[test]
fn c_string_reads_bytes_without_nul() {
    assert_agrees::<std::ffi::CString>(
        &[
            json!("hi"),
            json!([104, 105]),
            json!([104, 0]),
            json!("a\u{0}b"),
            json!([256]),
            json!(5),
        ],
        &[true, true, false, false, false, false],
    );
}

#[test]
fn c_string_output_validates() {
    assert_output_validates(&std::ffi::CString::new("hi").expect("no NUL"));
}

#[test]
fn saturating_reads_any_integer() {
    assert_agrees::<std::num::Saturating<u8>>(
        &[
            json!(300),
            json!(-5),
            json!(u64::MAX),
            json!(1.5),
            json!("1"),
        ],
        &[true, true, true, false, false],
    );
}

#[test]
fn wide_saturating_reads_its_range() {
    assert_agrees::<std::num::Saturating<i128>>(
        &[json!(-1), json!(u64::MAX), json!(1.5)],
        &[true, true, false],
    );
}

#[test]
fn saturating_output_validates() {
    assert_output_validates(&std::num::Saturating(u8::MAX));
}
