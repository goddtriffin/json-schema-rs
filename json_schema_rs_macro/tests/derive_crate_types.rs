//! Integration test: the third-party types behind the library's features (`chrono`, `jiff`,
//! `url`, `rust_decimal`, `bigdecimal`, `bytes`, `smallvec`, `arrayvec`, `either`, `smol_str`,
//! `raw_value`) and `semver`'s, which needs none, have schemas that match what their serde impls
//! read and write. The agreement tests run the same instances through serde and through the
//! schema, on every target, for the model (`schema()`) and the target document (`to_value()`)
//! alike; the round-trip tests check that what serde writes validates.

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

#[test]
fn semver_version_reads_the_semantic_versioning_grammar() {
    assert_agrees::<semver::Version>(
        &[
            json!("1.2.3"),
            json!("1.2.3-alpha.1+build.05"),
            json!("01.2.3"),
            json!("1.2.3-01"),
            json!("1.2"),
            json!(1),
        ],
        &[true, true, false, false, false, false],
    );
}

#[test]
fn semver_version_output_validates() {
    assert_output_validates(&semver::Version::parse("1.0.0-rc.1+abc").expect("version"));
}

#[test]
fn semver_version_req_reads_a_string() {
    assert_agrees::<semver::VersionReq>(&[json!(">=1.2, <2"), json!(5)], &[true, false]);
}

/// The migration example: a field of `rust_decimal::Decimal` derives with the `rust_decimal`
/// feature on, as it does with schemars' `rust_decimal1`.
#[cfg(feature = "rust_decimal")]
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct Invoice {
    total: rust_decimal::Decimal,
}

#[cfg(feature = "rust_decimal")]
#[test]
fn rust_decimal_field_reads_a_number_or_a_string() {
    assert_agrees::<Invoice>(
        &[
            json!({"total": "12.50"}),
            json!({"total": 12.5}),
            json!({"total": 12}),
            json!({"total": true}),
        ],
        // Under `arbitrary_precision` a fraction reaches `Decimal` as a map, which it rejects.
        &[true, !cfg!(feature = "arbitrary-precision"), true, false],
    );
}

#[cfg(feature = "rust_decimal")]
#[test]
fn rust_decimal_output_validates() {
    assert_output_validates(&Invoice {
        total: rust_decimal::Decimal::new(1250, 2),
    });
}

#[cfg(feature = "bigdecimal")]
#[test]
fn big_decimal_reads_a_number_or_a_string() {
    assert_agrees::<bigdecimal::BigDecimal>(
        &[json!("1e400"), json!(12.5), json!(-3), json!(null)],
        &[true, true, true, false],
    );
}

#[cfg(feature = "bigdecimal")]
#[test]
fn big_decimal_output_validates() {
    let value: bigdecimal::BigDecimal = "123.456".parse().expect("decimal");
    assert_output_validates(&value);
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_naive_date_time_reads_a_string() {
    assert_agrees::<chrono::NaiveDateTime>(
        &[json!("2024-06-01T12:00:00"), json!(5)],
        &[true, false],
    );
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_naive_time_output_validates() {
    assert_output_validates(&chrono::NaiveTime::from_hms_opt(12, 30, 0).expect("time"));
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_weekday_reads_short_or_long_names_in_any_case() {
    assert_agrees::<chrono::Weekday>(
        &[
            json!("Mon"),
            json!("wednesday"),
            json!("SUNDAY"),
            json!("Mo"),
            json!("Mond"),
            json!("Monday "),
            json!(1),
        ],
        &[true, true, true, false, false, false, false],
    );
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_weekday_output_validates() {
    assert_output_validates(&chrono::Weekday::Thu);
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_month_reads_short_or_long_names_in_any_case() {
    assert_agrees::<chrono::Month>(
        &[
            json!("Jan"),
            json!("september"),
            json!("MAY"),
            json!("Sept"),
            json!("Mayy"),
            json!(5),
        ],
        &[true, true, true, false, false, false],
    );
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_month_output_validates() {
    assert_output_validates(&chrono::Month::September);
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_time_delta_reads_seconds_and_nanoseconds() {
    assert_agrees::<chrono::TimeDelta>(
        &[
            json!([1, 0]),
            json!([-5, 999_999_999]),
            json!([9_223_372_036_854_775_i64, 0]),
            json!([1, 1_000_000_000]),
            json!([1, -1]),
            json!([9_223_372_036_854_776_i64, 0]),
            json!([1]),
        ],
        &[true, true, true, false, false, false, false],
    );
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_time_delta_output_validates() {
    assert_output_validates(&chrono::TimeDelta::MIN);
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_timestamp_reads_a_string() {
    assert_agrees::<jiff::Timestamp>(&[json!("2024-06-01T12:00:00Z"), json!(5)], &[true, false]);
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_span_output_validates() {
    let value: jiff::Span = "P1DT2H".parse().expect("span");
    assert_output_validates(&value);
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_civil_date_output_validates() {
    assert_output_validates(&jiff::civil::date(2024, 6, 1));
}

#[cfg(feature = "url")]
#[test]
fn url_reads_a_string() {
    assert_agrees::<url::Url>(&[json!("https://example.com/a"), json!(5)], &[true, false]);
}

#[cfg(feature = "url")]
#[test]
fn url_output_validates() {
    assert_output_validates(&url::Url::parse("https://example.com/a b").expect("url"));
}

#[cfg(feature = "smol_str")]
#[test]
fn smol_str_reads_a_string() {
    assert_agrees::<smol_str::SmolStr>(&[json!("x"), json!(5)], &[true, false]);
}

#[cfg(feature = "bytes")]
#[test]
fn bytes_reads_an_array_of_bytes_or_a_string() {
    assert_agrees::<bytes::Bytes>(
        &[json!([1, 2]), json!("hi"), json!([256]), json!(5)],
        &[true, true, false, false],
    );
}

#[cfg(feature = "bytes")]
#[test]
fn bytes_mut_output_validates() {
    assert_output_validates(&bytes::BytesMut::from(&b"hi"[..]));
}

#[cfg(feature = "smallvec")]
#[test]
fn small_vec_reads_any_array_of_its_items() {
    assert_agrees::<smallvec::SmallVec<[u8; 2]>>(
        &[json!([1, 2, 3]), json!([]), json!(["x"])],
        &[true, true, false],
    );
}

#[cfg(feature = "arrayvec")]
#[test]
fn array_vec_reads_at_most_its_capacity() {
    assert_agrees::<arrayvec::ArrayVec<u8, 2>>(
        &[json!([1, 2]), json!([1, 2, 3]), json!(["x"])],
        &[true, false, false],
    );
}

#[cfg(feature = "arrayvec")]
#[test]
fn array_string_reads_at_most_its_capacity() {
    assert_agrees::<arrayvec::ArrayString<3>>(
        &[json!("abc"), json!("abcd"), json!(5)],
        &[true, false, false],
    );
}

/// Known gap (DESIGN.md, *Third-party types*): `maxLength` counts characters, `ArrayString` limits
/// UTF-8 bytes, so "ééé" (3 characters, 6 bytes) passes the schema and fails serde.
#[cfg(feature = "arrayvec")]
#[test]
fn array_string_counts_bytes_where_the_schema_counts_characters() {
    let instance = json!("ééé");
    assert!(serde_json::from_str::<arrayvec::ArrayString<3>>(&instance.to_string()).is_err());
    for target in EVERY_TARGET {
        let (model, document, _) = schemas::<arrayvec::ArrayString<3>>(target);
        assert_eq!(accepts(&model, std::slice::from_ref(&instance)), [true]);
        assert_eq!(accepts(&document, std::slice::from_ref(&instance)), [true]);
    }
}

#[cfg(feature = "either")]
#[test]
fn either_reads_an_externally_tagged_variant() {
    assert_agrees::<either::Either<u8, String>>(
        &[
            json!({"Left": 1}),
            json!({"Right": "x"}),
            json!({"Left": "x"}),
            json!({"Left": 1, "Right": "x"}),
        ],
        &[true, true, false, false],
    );
}

#[cfg(feature = "either")]
#[test]
fn either_output_validates() {
    let value: either::Either<u8, String> = either::Either::Right("x".to_string());
    assert_output_validates(&value);
}

#[cfg(feature = "raw_value")]
#[test]
fn raw_value_reads_any_value() {
    assert_agrees::<Box<serde_json::value::RawValue>>(
        &[json!(null), json!(1), json!("x"), json!({"a": [1]})],
        &[true, true, true, true],
    );
}

/// A derived struct holds a `semver::Version`, which needs no feature.
#[derive(Deserialize, Serialize, ToJsonSchema)]
struct Release {
    version: semver::Version,
}

#[test]
fn semver_version_field_reads_the_grammar() {
    assert_agrees::<Release>(
        &[json!({"version": "1.2.3"}), json!({"version": "v1.2.3"})],
        &[true, false],
    );
}
