//! The `deserialize_union!`, `deserialize_validated!`, `deserialize_tagged!`, `constrained_newtype!`,
//! `self_validating_types!` and `constrained_newtypes!` macros expanded outside this crate, as
//! generated code expands them. They live here because clippy's `allow_attributes` (forbidden in
//! this crate) fires on an in-crate expansion's `#[allow(deprecated)]` but skips external macros;
//! that `#[allow]` is covered by the generated-code gate's `deprecated_types` scenario.

use json_schema_rs::{
    EmbeddedDocument, EmbeddedDocumentKind, Schema, TypeValidationError, TypeValidators,
    ValidateError, ValidationError, validate,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A `oneOf` of two object shapes (type 0), each branch also a type (1, 2).
const SHAPES: &str = r#"{"oneOf":[{"type":"object","properties":{"r":{"type":"number"}},"required":["r"]},{"type":"object","properties":{"side":{"type":"number"}},"required":["side"]}]}"#;

static SHAPE_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    None,
    &[EmbeddedDocument {
        uri: "json-schema:///",
        json: SHAPES,
        kind: EmbeddedDocumentKind::Parsed(None),
    }],
    &[
        &["json-schema:///#"],
        &["json-schema:///#/oneOf/0"],
        &["json-schema:///#/oneOf/1"],
    ],
);

#[derive(Debug, PartialEq, Deserialize)]
struct Circle {
    r: f64,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Square {
    side: f64,
}

#[derive(Debug, PartialEq)]
enum Shape {
    Circle(Circle),
    Square(Square),
}

json_schema_rs::deserialize_union!(Shape, SHAPE_VALIDATORS, OneOf, Some(0), [1, 2], |value| {
    0 => Circle::deserialize(value).map(Self::Circle),
    _ => Square::deserialize(value).map(Self::Square),
});

#[test]
fn try_from_reads_the_recorded_variant() {
    let expected: Result<Shape, String> = Ok(Shape::Square(Square { side: 2.0 }));
    let actual: Result<Shape, String> = SHAPE_VALIDATORS
        .deserialize(0, json!({"side": 2}))
        .map_err(|error: TypeValidationError| error.to_string());
    assert_eq!(expected, actual);
}

#[test]
fn plain_deserialization_of_a_union_takes_the_buffered_path() {
    let expected: Result<Shape, String> = Ok(Shape::Circle(Circle { r: 1.0 }));
    let actual: Result<Shape, String> = serde_json::from_str::<Shape>(r#"{"r": 1}"#)
        .map_err(|error: serde_json::Error| error.to_string());
    assert_eq!(expected, actual);
}

/// An `anyOf` of a nullable list (type 1), an integer (type 2) and two strings (types 3 and 4).
const MIXED: &str = r#"{"anyOf":[{"anyOf":[{"type":"array","items":{"type":"integer"}},{"type":"null"}]},{"type":"integer"},{"type":"string"},{"type":"string","minLength":3}]}"#;

static MIXED_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    None,
    &[EmbeddedDocument {
        uri: "json-schema:///",
        json: MIXED,
        kind: EmbeddedDocumentKind::Parsed(None),
    }],
    &[
        &["json-schema:///#"],
        &["json-schema:///#/anyOf/0"],
        &["json-schema:///#/anyOf/1"],
        &["json-schema:///#/anyOf/2"],
        &["json-schema:///#/anyOf/3"],
    ],
);

#[derive(Debug, PartialEq)]
enum Mixed {
    List(Option<Vec<i64>>),
    Integer(i64),
    String(String),
}

json_schema_rs::deserialize_validated!(Mixed, MIXED_VALIDATORS, AnyOf, Some(0), [1, 2, 3, 4], nullable [0], {
    0 => List(Option<Vec<i64>> = with(json_schema_rs::integer::deserialize)),
    1 => Integer(i64 = with(json_schema_rs::integer::deserialize)),
    _ => String(String),
});

/// [`Mixed`] read as a union on an in-place loop, without its nullable branch listed.
#[derive(Debug, PartialEq)]
enum InPlace {
    List(Option<Vec<i64>>),
    Integer(i64),
    String(String),
}

json_schema_rs::deserialize_validated!(InPlace, MIXED_VALIDATORS, AnyOf, Some(0), [1, 2, 3, 4], {
    0 => List(Option<Vec<i64>> = with(json_schema_rs::integer::deserialize)),
    1 => Integer(i64 = with(json_schema_rs::integer::deserialize)),
    2 | 3 => String(String),
    _ => String(String),
}, in_place_loop);

#[test]
fn deserialize_validated_reads_each_arm() {
    let expected: Vec<Mixed> = vec![
        Mixed::List(Some(vec![1, 2])),
        Mixed::List(None),
        Mixed::Integer(7),
        Mixed::String("abcd".to_string()),
    ];
    let actual: Vec<Mixed> = ["[1.0, 2]", "null", "7.0", r#""abcd""#]
        .into_iter()
        .map(|json: &str| serde_json::from_str(json).unwrap())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn deserialize_validated_reads_each_arm_of_an_in_place_loop() {
    let expected: Vec<InPlace> = vec![
        InPlace::List(Some(vec![1, 2])),
        InPlace::List(None),
        InPlace::Integer(7),
        InPlace::String("abcd".to_string()),
    ];
    let actual: Vec<InPlace> = ["[1.0, 2]", "null", "7.0", r#""abcd""#]
        .into_iter()
        .map(|json: &str| serde_json::from_str(json).unwrap())
        .collect();
    assert_eq!(expected, actual);
}

/// A parent whose schema allows any string name, and a `Name` newtype that needs five
/// characters: narrower than its position, which codegen never generates, so trusting the
/// parent's validation is observable.
const TRUST: &str = r#"{"type":"object","properties":{"name":{"type":"string"}},"$defs":{"Name":{"type":"string","minLength":5}}}"#;

static TRUST_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    None,
    &[EmbeddedDocument {
        uri: "json-schema:///",
        json: TRUST,
        kind: EmbeddedDocumentKind::Parsed(None),
    }],
    &[&["json-schema:///#"], &["json-schema:///#/$defs/Name"]],
);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Name(String);

json_schema_rs::constrained_newtype!(string, Name, TRUST_VALIDATORS, 1);

#[derive(Debug, PartialEq, Deserialize)]
struct Named {
    name: Name,
}

#[test]
fn deserialize_reads_newtypes_trusted_after_validating_the_instance() {
    let expected: Result<String, String> = Ok("ab".to_string());
    let actual: Result<String, String> = TRUST_VALIDATORS
        .deserialize::<Named>(0, json!({"name": "ab"}))
        .map(|named: Named| named.name.into_inner())
        .map_err(|error: TypeValidationError| error.to_string());
    assert_eq!(expected, actual);
}

#[test]
fn plain_deserialize_checks_each_newtype() {
    let schema: Schema = Schema::try_from(r#"{"type":"string","minLength":5}"#).unwrap();
    let name_errors: Vec<ValidationError> = match validate(&schema, &Value::from("ab")) {
        Err(ValidateError::Instance(errors)) => errors,
        other => panic!("expected instance errors, got {other:?}"),
    };
    let expected: Result<Named, String> =
        Err(TypeValidationError::Invalid(name_errors).to_string());
    let actual: Result<Named, String> = serde_json::from_value::<Named>(json!({"name": "ab"}))
        .map_err(|error: serde_json::Error| error.to_string());
    assert_eq!(expected, actual);
}

/// Two objects, then one newtype of each form.
const LISTED: &str = r#"{"$defs":{"A":{"type":"object","required":["a"]},"B":{"type":"object","required":["b"]},"Text":{"type":"string","minLength":2},"Ratio":{"type":"number","maximum":1},"Count":{"type":"integer","minimum":1},"Addr":{"type":"string","pattern":"^10\\."}}}"#;

static LISTED_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    None,
    &[EmbeddedDocument {
        uri: "json-schema:///",
        json: LISTED,
        kind: EmbeddedDocumentKind::Parsed(None),
    }],
    &[
        &["json-schema:///#/$defs/A"],
        &["json-schema:///#/$defs/B"],
        &["json-schema:///#/$defs/Text"],
        &["json-schema:///#/$defs/Ratio"],
        &["json-schema:///#/$defs/Count"],
        &["json-schema:///#/$defs/Addr"],
    ],
);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct ListedA {
    a: Option<u8>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct ListedB {
    b: Option<u8>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Text(String);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Ratio(f64);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Count(i64);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Addr(std::net::Ipv4Addr);

json_schema_rs::self_validating_types!(LISTED_VALIDATORS {
    0 => ListedA,
    1 => ListedB,
});

json_schema_rs::constrained_newtypes!(LISTED_VALIDATORS {
    2 => string Text(String),
    3 => scalar Ratio(f64),
    4 => integer Count(i64),
    5 => parsed Addr(std::net::Ipv4Addr),
});

#[test]
fn self_validating_types_gives_each_row_its_own_entry() {
    let expected: (bool, bool, bool, bool) = (true, false, false, true);
    let actual: (bool, bool, bool, bool) = (
        ListedA::try_from(json!({"a": 1})).is_ok(),
        ListedA::try_from(json!({"b": 1})).is_ok(),
        ListedB::try_from(json!({"a": 1})).is_ok(),
        ListedB { b: Some(1) }.validate().is_ok(),
    );
    assert_eq!(expected, actual);
}

/// Whether `json` reads as `T`.
fn reads<T: serde::de::DeserializeOwned>(json: &str) -> bool {
    serde_json::from_str::<T>(json).is_ok()
}

#[test]
fn constrained_newtypes_checks_each_form_against_its_own_entry() {
    let expected: [(bool, bool); 4] = [(true, false); 4];
    let actual: [(bool, bool); 4] = [
        (reads::<Text>(r#""ab""#), reads::<Text>(r#""a""#)),
        (reads::<Ratio>("0.5"), reads::<Ratio>("1.5")),
        (reads::<Count>("1.0"), reads::<Count>("0")),
        (
            reads::<Addr>(r#""10.0.0.1""#),
            reads::<Addr>(r#""11.0.0.1""#),
        ),
    ];
    assert_eq!(expected, actual);
}

/// Types with the names the macros' impls use, as a schema may name them.
mod named_like_macro_internals {
    use super::LISTED_VALIDATORS;
    use serde::Serialize;

    #[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
    pub struct TryFrom {
        pub a: i64,
    }

    #[derive(Debug, PartialEq, Serialize)]
    #[serde(transparent)]
    pub struct From(String);

    #[derive(Debug, PartialEq, Serialize)]
    #[serde(transparent)]
    pub struct AsRef(i64);

    #[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
    pub struct D {
        pub b: i64,
    }

    #[derive(Debug, PartialEq, Serialize)]
    #[serde(untagged)]
    pub enum Either {
        TryFrom(TryFrom),
        D(D),
    }

    json_schema_rs::self_validating_types!(LISTED_VALIDATORS {
        0 => TryFrom,
        1 => D,
    });

    json_schema_rs::constrained_newtypes!(LISTED_VALIDATORS {
        2 => string From(String),
        4 => integer AsRef(i64),
    });

    json_schema_rs::deserialize_untagged!(Either { TryFrom(TryFrom), D(D) });
}

#[test]
fn types_named_like_the_traits_and_generics_the_macros_use_expand() {
    use named_like_macro_internals::{AsRef, D, Either, From, TryFrom};
    let expected: (bool, bool, bool, bool, Option<Either>) =
        (true, false, true, false, Some(Either::D(D { b: 1 })));
    let actual: (bool, bool, bool, bool, Option<Either>) = (
        TryFrom::try_from(json!({"a": 1})).is_ok(),
        TryFrom::try_from(json!({"b": 1})).is_ok(),
        From::try_from("ab").is_ok(),
        reads::<AsRef>("0"),
        serde_json::from_str(r#"{"b":1}"#).ok(),
    );
    assert_eq!(expected, actual);
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Cat {
    #[serde(rename = "petType")]
    pet_type: String,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Dog {
    #[serde(rename = "petType")]
    pet_type: String,
    bark: Option<bool>,
}

#[derive(Debug, PartialEq, serde::Serialize)]
#[serde(untagged)]
enum Pet {
    Cat(Cat),
    Dog(Dog),
}

json_schema_rs::deserialize_tagged!(Pet, "petType", { "cat" => Cat(Cat), "dog" | "hound" => Dog(Dog) });

#[derive(Debug, PartialEq, serde::Serialize)]
#[serde(untagged)]
enum DefaultPet {
    Cat(Cat),
    Dog(Dog),
}

json_schema_rs::deserialize_tagged!(DefaultPet, "petType", { "dog" => Dog(Dog) }, default = Cat(Cat));

/// The error message of reading `json` as a [`Pet`].
fn tagged_error(json: &str) -> String {
    serde_json::from_str::<Pet>(json).unwrap_err().to_string()
}

#[test]
fn tagged_reads_the_variant_its_tag_names() {
    let expected: Pet = Pet::Dog(Dog {
        pet_type: "hound".to_string(),
        bark: Some(true),
    });
    let actual: Pet = serde_json::from_str(r#"{"petType":"hound","bark":true}"#).unwrap();
    assert_eq!(expected, actual);
}

#[test]
fn tagged_rejects_an_array_as_not_an_object() {
    let expected: &str = "invalid type: sequence, expected an object";
    let actual: String = tagged_error("[1]");
    assert_eq!(expected, actual);
}

#[test]
fn tagged_rejects_each_non_object_value_as_not_an_object() {
    let expected: Vec<&str> = vec![
        "invalid type: null, expected an object",
        "invalid type: boolean `true`, expected an object",
        "invalid type: integer `7`, expected an object",
        "invalid type: integer `-7`, expected an object",
        "invalid type: floating point `1.5`, expected an object",
        "invalid type: string \"cat\", expected an object",
    ];
    let actual: Vec<String> = ["null", "true", "7", "-7", "1.5", r#""cat""#]
        .into_iter()
        .map(tagged_error)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn tagged_with_a_default_rejects_a_non_object() {
    let expected: &str = "invalid type: sequence, expected an object";
    let actual: String = serde_json::from_str::<DefaultPet>("[1]")
        .unwrap_err()
        .to_string();
    assert_eq!(expected, actual);
}

#[test]
fn tagged_unknown_tag_names_the_tag_property() {
    let expected: &str =
        "unknown variant `cow` of the tag `petType`, expected one of `cat`, `dog`, `hound`";
    let actual: String = tagged_error(r#"{"petType":"cow"}"#);
    assert_eq!(expected, actual);
}

#[test]
fn tagged_missing_tag_is_a_missing_field() {
    let expected: &str = "missing field `petType`";
    let actual: String = tagged_error("{}");
    assert_eq!(expected, actual);
}

#[test]
fn tagged_non_string_tag_names_the_tag_property() {
    let expected: &str = "invalid type: the tag `petType` is not a string";
    let actual: String = tagged_error(r#"{"petType":1}"#);
    assert_eq!(expected, actual);
}

#[test]
fn tagged_default_reads_an_unknown_tag() {
    let expected: DefaultPet = DefaultPet::Cat(Cat {
        pet_type: "cow".to_string(),
    });
    let actual: DefaultPet = serde_json::from_str(r#"{"petType":"cow"}"#).unwrap();
    assert_eq!(expected, actual);
}
