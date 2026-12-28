//! Types generated with `coerce_types`, `remove_additional` and `apply_defaults`, each compared
//! with `CompiledSchema::validate_mut` on the same schema, settings and values: they take the
//! same values, hold the same result and report the same errors when read through
//! `TryFrom<serde_json::Value>` or `Validated`. Read through a plain `Deserialize`, they are
//! compared with the types generated without those settings.

use json_schema_rs::{
    CoerceTypes, CompiledSchema, Registry, RemoveAdditional, Schema, TypeValidationError,
    Validated, ValidationError,
};
use json_schema_rs_macro::json_schema_to_rust;
use serde::de::{DeserializeOwned, Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What reading a value gives: the changed value, or the validation errors. The errors of
/// `Validated` are text only, so there is none to compare.
type Outcome = Result<Value, Vec<ValidationError>>;

/// How a type reads a value.
type Reader = (&'static str, fn(&Value) -> Outcome);

/// The values every type reads: scalars of every type, and objects and arrays of them.
fn values() -> Vec<Value> {
    let scalars: Vec<Value> = vec![
        json!(null),
        json!(true),
        json!(false),
        json!(0),
        json!(1),
        json!(7),
        json!(-3),
        json!(2.5),
        json!(""),
        json!("a"),
        json!("carrot"),
        json!("7"),
        json!("0"),
        json!("2.5"),
        json!("true"),
        json!("null"),
        json!("2024-02-30"),
        json!("99999999"),
    ];
    let mut out: Vec<Value> = scalars.clone();
    for scalar in &scalars {
        out.push(json!([scalar]));
        out.push(json!([scalar, "7", scalar]));
        out.push(json!({"id": scalar}));
        out.push(json!({"id": scalar, "extra": 1}));
        out.push(json!({"id": "7", "name": scalar}));
        out.push(json!({"id": 7, "tags": scalar}));
        out.push(json!({"id": 7, "tags": [scalar, 1]}));
        out.push(json!({"id": 7, "child": {"id": scalar, "extra": null}, "other": [1]}));
        out.push(json!({"id": 7, "children": [{"id": "1"}, {"id": scalar}]}));
        out.push(json!({"kind": "a", "size": scalar}));
        out.push(json!({"kind": "b", "size": scalar, "extra": true}));
        out.push(json!({"id": 7, "choice": {"size": scalar}}));
    }
    out.push(json!({}));
    out.push(json!([]));
    out.push(json!([[], {}]));
    out
}

/// `value` with every number as the `f64` it is: an integral number reads as an integer.
fn as_floats(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64()),
        Value::Array(items) => Value::Array(items.iter().map(as_floats).collect()),
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(name, member)| (name.clone(), as_floats(member)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn written<T: Serialize>(value: &T) -> Value {
    as_floats(&serde_json::to_value(value).expect("serializes"))
}

/// Reads through `TryFrom<Value>`.
fn try_from<T: Serialize + TryFrom<Value, Error = TypeValidationError>>(value: &Value) -> Outcome {
    match T::try_from(value.clone()) {
        Ok(read) => Ok(written(&read)),
        Err(TypeValidationError::Invalid(errors)) => Err(errors.into_iter().collect()),
        Err(other) => panic!("no validation error: {other}"),
    }
}

/// Reads through `Validated<T>` from a buffered value.
fn validated<T: Serialize + TryFrom<Value, Error = TypeValidationError>>(value: &Value) -> Outcome {
    serde_json::from_value::<Validated<T>>(value.clone())
        .map(|read| written(&*read))
        .map_err(|_| Vec::new())
}

/// Reads through `Validated<T>` from JSON text.
fn validated_text<T: Serialize + TryFrom<Value, Error = TypeValidationError>>(
    value: &Value,
) -> Outcome {
    serde_json::from_str::<Validated<T>>(&value.to_string())
        .map(|read| written(&*read))
        .map_err(|_| Vec::new())
}

/// What a plain `from_value` and a plain `from_str` give for each of [`values`]: the value read, or
/// the text of the error.
fn plain_reads<T: Serialize + DeserializeOwned>() -> Vec<[Result<Value, String>; 2]> {
    values()
        .into_iter()
        .map(|value| {
            let text: String = value.to_string();
            [
                serde_json::from_value::<T>(value),
                serde_json::from_str::<T>(&text),
            ]
            .map(|read| {
                read.map(|read| written(&read))
                    .map_err(|error| error.to_string())
            })
        })
        .collect()
}

/// The ways to read a type that change the value.
fn readers<T: Serialize + TryFrom<Value, Error = TypeValidationError>>() -> Vec<Reader> {
    vec![
        ("TryFrom<Value>", try_from::<T>),
        ("Validated", validated::<T>),
        ("Validated text", validated_text::<T>),
    ]
}

/// Every difference between `readers` and `validate_mut` over [`values`], after checking that
/// some value was changed, some accepted and some rejected.
fn differences(schema: &str, readers: &[Reader], all_settings: bool) -> Vec<String> {
    let schema: Schema = Schema::try_from(schema).expect("schema");
    let registry: Registry<'_> = Registry::new(&schema).expect("registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .coerce_types(Some(if all_settings {
            CoerceTypes::Arrays
        } else {
            CoerceTypes::Scalars
        }))
        .remove_additional(all_settings.then_some(RemoveAdditional::Undeclared))
        .apply_defaults(all_settings)
        .build(&registry)
        .expect("compiles");
    let mut out: Vec<String> = Vec::new();
    let (mut changed, mut accepted, mut rejected): (usize, usize, usize) = (0, 0, 0);
    for value in values() {
        let mut result: Value = value.clone();
        let verdict = compiled.validate_mut(&mut result);
        changed += usize::from(result != value);
        accepted += usize::from(verdict.is_ok());
        rejected += usize::from(verdict.is_err());
        let expected: Outcome = verdict
            .map(|()| as_floats(&result))
            .map_err(|errors| errors.into_iter().collect());
        for (name, read) in readers {
            let mut actual: Outcome = read(&value);
            if *name != "TryFrom<Value>"
                && let (Err(all), Err(none)) = (&expected, &mut actual)
            {
                none.clone_from(all);
            }
            if expected != actual {
                out.push(format!("{name}: {value}: {expected:?}, read {actual:?}"));
            }
        }
    }
    if changed * accepted * rejected == 0 {
        out.push(format!(
            "changed {changed}, accepted {accepted}, rejected {rejected}"
        ));
    }
    out
}

/// Two tests per schema: its type generated with coercion alone and with every setting at its
/// strongest, both compared with `validate_mut`, and their plain reads compared with those of the
/// type generated without the settings.
macro_rules! compared {
    ($($(#[$doc:meta])* $name:ident: $schema:literal;)+) => {$(
        mod $name {
            use super::*;

            mod off {
                json_schema_rs_macro::json_schema_to_rust!($schema);
            }
            mod coerced {
                json_schema_rs_macro::json_schema_to_rust!($schema, coerce_types = Scalars);
            }
            mod all {
                json_schema_rs_macro::json_schema_to_rust!(
                    $schema,
                    coerce_types = Arrays,
                    remove_additional = Undeclared,
                    apply_defaults = true
                );
            }

            $(#[$doc])*
            #[test]
            fn reads_what_validate_mut_leaves() {
                let coerced: Vec<Reader> = readers::<coerced::schema_0::Root>();
                let all: Vec<Reader> = readers::<all::schema_0::Root>();
                let expected: Vec<String> = Vec::new();
                let actual: Vec<String> = [
                    differences($schema, &coerced, false),
                    differences($schema, &all, true),
                ]
                .concat();
                assert_eq!(expected, actual);
            }

            #[test]
            fn plain_reads_are_those_without_the_settings() {
                let off: Vec<[Result<Value, String>; 2]> = plain_reads::<off::schema_0::Root>();
                let expected: [Vec<[Result<Value, String>; 2]>; 2] = [off.clone(), off];
                let actual: [Vec<[Result<Value, String>; 2]>; 2] = [
                    plain_reads::<coerced::schema_0::Root>(),
                    plain_reads::<all::schema_0::Root>(),
                ];
                assert_eq!(expected, actual);
            }
        }
    )+};
}

compared! {
    structs: r#"{"type":"object","required":["id"],"additionalProperties":false,"properties":{"id":{"type":"integer","minimum":1},"name":{"type":"string","maxLength":6,"default":"carrot"},"tags":{"type":"array","items":{"type":"string"},"default":["veg"]}}}"#;
    /// The change happens at the outermost type: a `default` is not filled or coerced by the
    /// types reading it.
    nested: r##"{"type":"object","required":["id"],"properties":{"id":{"type":"integer"},"child":{"$ref":"#/$defs/Node"},"children":{"type":"array","items":{"$ref":"#/$defs/Node"},"default":[]}},"$defs":{"Node":{"type":"object","required":["id"],"additionalProperties":false,"properties":{"id":{"type":["integer","null"]},"note":{"type":"string","default":"n"}}}}}"##;
    recursive: r##"{"type":"object","required":["id"],"additionalProperties":false,"properties":{"id":{"type":"string"},"child":{"$ref":"#"},"children":{"type":"array","items":{"$ref":"#"}}}}"##;
    /// Members a branch declares stay, and nothing inside a branch changes.
    union_fields: r#"{"type":"object","properties":{"id":{"type":"integer"},"choice":{"anyOf":[{"type":"object","required":["size"],"additionalProperties":false,"properties":{"size":{"type":"integer"}}},{"type":"object","additionalProperties":false,"properties":{"size":{"type":"boolean"},"w":{"type":"string","default":"x"}}}]}}}"#;
    root_any_of: r#"{"type":["object","integer"],"anyOf":[{"type":"object","required":["kind"],"properties":{"kind":{"const":"a"},"size":{"type":"integer"}}},{"type":"object","required":["kind"],"properties":{"kind":{"const":"b"},"size":{"type":"string"}}},{"type":"integer"}]}"#;
    root_one_of: r#"{"type":["string","integer"],"oneOf":[{"type":"integer","minimum":5},{"type":"string","minLength":2}]}"#;
    root_type_array: r#"{"title":"Root","type":["integer","boolean","array"],"maxItems":2,"items":{"type":"integer"}}"#;
    /// Nothing inside a branch changes, though the property holds the branch's newtype.
    newtype_in_a_branch: r#"{"type":"object","properties":{"id":{"anyOf":[{"type":"integer","minimum":1},{"type":"null"}]},"name":{"type":"string","minLength":1}}}"#;
    integer_newtype: r#"{"title":"Root","type":"integer","minimum":1,"maximum":50}"#;
    string_newtype: r#"{"title":"Root","type":"string","minLength":1,"maxLength":3}"#;
    number_newtype: r#"{"title":"Root","type":"number","exclusiveMinimum":0}"#;
    root_array: r#"{"title":"Root","type":"array","maxItems":2,"items":{"type":"integer"}}"#;
    root_map: r#"{"title":"Root","type":"object","maxProperties":2,"additionalProperties":{"type":["string","array"],"items":{}}}"#;
    string_enum: r#"{"title":"Root","type":"string","enum":["7","a","true"]}"#;
    all_of: r#"{"allOf":[{"type":"object","required":["id"],"properties":{"id":{"type":["integer","boolean"]}}},{"type":"object","properties":{"id":{"type":["boolean","string"]},"name":{"type":"string","default":"d"}}}],"unevaluatedProperties":false}"#;
}

mod page {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r#"{"type":"object","additionalProperties":false,"properties":{"page":{"type":"integer","minimum":1,"default":1},"limit":{"type":["integer","null"],"maximum":100},"on":{"type":"boolean"},"day":{"type":"string","format":"date"}}}"#,
        coerce_types = Scalars,
        remove_additional = Disallowed,
        apply_defaults = true,
        schema_defaults = true
    );
}
use page::schema_0::Root as Page;

/// A plain read of a struct changes neither the struct nor the newtypes it holds.
#[test]
fn plain_deserialize_of_a_struct_changes_nothing() {
    let expected: [bool; 3] = [false; 3];
    let actual: [bool; 3] = [
        json!({"page": "2"}),
        json!({"on": "true"}),
        json!({"utm": 1}),
    ]
    .map(|value| serde_json::from_value::<Page>(value).is_ok());
    assert_eq!(expected, actual);
}

/// `validate` on a built value looks at it as it is: a property left out is not filled in.
#[test]
fn validate_leaves_the_value_as_it_is() {
    let page: Page = serde_json::from_value(json!({})).expect("page");
    let expected: (bool, Value) = (true, json!({}));
    let actual: (bool, Value) = (
        page.validate().is_ok(),
        serde_json::to_value(&page).expect("serializes"),
    );
    assert_eq!(expected, actual);
}

/// `Default` holds the schema's defaults, as inserting them does.
#[test]
fn default_holds_what_apply_defaults_inserts() {
    let expected: Page = Page::try_from(json!({})).expect("page");
    let actual: Page = Page::default();
    assert_eq!(expected, actual);
}

/// `""` becomes the `null` the schema allows, which the property's `Option` holds.
#[test]
fn an_optional_newtype_holds_the_null_of_coercion() {
    let expected: Value = json!({"limit": null, "page": 1});
    let actual: Value = serde_json::to_value(Page::try_from(json!({"limit": ""})).expect("page"))
        .expect("serializes");
    assert_eq!(expected, actual);
}

mod offset {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r#"{"type":"object","properties":{"page":{"type":"integer","minimum":0,"maximum":50}}}"#,
        coerce_types = Scalars
    );
}

/// Only `TryFrom` coerces the `null` of an optional integer to 0; a plain read leaves it out.
#[test]
fn a_null_is_coerced_by_try_from_and_absent_in_a_plain_read() {
    use offset::schema_0::Root;
    let value: Value = json!({"page": null});
    let expected: (Value, Value) = (json!({}), json!({"page": 0}));
    let actual: (Value, Value) = (
        serde_json::to_value(serde_json::from_value::<Root>(value.clone()).expect("plain"))
            .expect("serializes"),
        serde_json::to_value(Root::try_from(value).expect("coerced")).expect("serializes"),
    );
    assert_eq!(expected, actual);
}

mod label {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r#"{"title":"Label","type":"string","minLength":2}"#,
        apply_defaults = true
    );
}
use label::schema_0::Label;

/// A format that cannot say what comes next (as postcard's): it reads what it is asked for, and
/// here only a string can be.
struct NotSelfDescribing(&'static str);

impl<'de> Deserializer<'de> for NotSelfDescribing {
    type Error = serde::de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(serde::de::Error::custom("not self-describing"))
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_str(self.0)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str bytes byte_buf option unit
        unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

/// A newtype asks its format for the type it wraps, never for any value.
#[test]
fn a_newtype_reads_from_a_format_that_is_not_self_describing() {
    let expected: Result<String, String> = Ok("ab".to_string());
    let actual: Result<String, String> = Label::deserialize(NotSelfDescribing("ab"))
        .map(Label::into_inner)
        .map_err(|error| error.to_string());
    assert_eq!(expected, actual);
}

/// The error of a newtype read from text says where it is.
#[test]
fn a_newtype_error_in_text_keeps_its_line_and_column() {
    let error: serde_json::Error =
        serde_json::from_str::<Vec<Label>>("[\"ab\",\n \"c\"]").expect_err("too short");
    let expected: (usize, usize) = (2, 5);
    let actual: (usize, usize) = (error.line(), error.column());
    assert_eq!(expected, actual);
}

mod count {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r#"{"type":"object","properties":{"n":{"type":"integer"}}}"#,
        coerce_types = Scalars
    );
}

/// Coercion makes any integer literal a number; one past the field's Rust integer is an error,
/// as the same number written without quotes is.
#[test]
fn a_coerced_integer_past_the_rust_type_is_a_read_error() {
    use count::schema_0::Root;
    let past: &str = "99999999999999999999";
    let expected: (Option<i64>, bool, bool) = (Some(9), true, true);
    let actual: (Option<i64>, bool, bool) = (
        Root::try_from(json!({"n": "9"})).expect("fits").n,
        Root::try_from(json!({"n": past})).is_err(),
        Root::try_from(serde_json::from_str::<Value>(&format!("{{\"n\":{past}}}")).expect("JSON"))
            .is_err(),
    );
    assert_eq!(expected, actual);
}
