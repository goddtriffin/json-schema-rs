//! Types generated with `coerce_types`, `remove_additional` and `apply_defaults`, each compared
//! with `CompiledSchema::validate_mut` on the same schema, settings and values: they take the
//! same values, hold the same result and report the same errors, whichever way they are read.

use json_schema_rs::{
    CoerceTypes, CompiledSchema, Registry, RemoveAdditional, Schema, TypeValidationError,
    Validated, ValidationError,
};
use json_schema_rs_macro::json_schema_to_rust;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// What reading a value gives: the changed value, or the validation errors. The errors of a
/// `Deserialize` are text only, so there is none to compare.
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

/// Reads through the type's own `Deserialize` from a buffered value.
fn from_value<T: Serialize + DeserializeOwned>(value: &Value) -> Outcome {
    serde_json::from_value::<T>(value.clone())
        .map(|read| written(&read))
        .map_err(|_| Vec::new())
}

/// Reads through the type's own `Deserialize` from JSON text.
fn from_text<T: Serialize + DeserializeOwned>(value: &Value) -> Outcome {
    serde_json::from_str::<T>(&value.to_string())
        .map(|read| written(&read))
        .map_err(|_| Vec::new())
}

/// The ways to read a type that is validated only through `TryFrom<Value>` and `Validated`.
fn boundary<T: Serialize + TryFrom<Value, Error = TypeValidationError>>() -> Vec<Reader> {
    vec![
        ("TryFrom<Value>", try_from::<T>),
        ("Validated", validated::<T>),
        ("Validated text", validated_text::<T>),
    ]
}

/// The ways to read a type whose own `Deserialize` validates.
fn own<T: Serialize + DeserializeOwned>() -> Vec<Reader> {
    vec![
        ("Deserialize", from_value::<T>),
        ("Deserialize text", from_text::<T>),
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

/// A test per schema: its type generated with coercion alone and with every setting at its
/// strongest, both compared with `validate_mut`.
macro_rules! compared {
    ($($(#[$doc:meta])* $name:ident($type:ident, $($entries:ident),+): $schema:literal;)+) => {$(
        mod $name {
            use super::*;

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
                let coerced: Vec<Reader> =
                    [$($entries::<coerced::schema_0::$type>()),+].concat();
                let all: Vec<Reader> = [$($entries::<all::schema_0::$type>()),+].concat();
                let expected: Vec<String> = Vec::new();
                let actual: Vec<String> = [
                    differences($schema, &coerced, false),
                    differences($schema, &all, true),
                ]
                .concat();
                assert_eq!(expected, actual);
            }
        }
    )+};
}

compared! {
    structs(Root, boundary): r#"{"type":"object","required":["id"],"additionalProperties":false,"properties":{"id":{"type":"integer","minimum":1},"name":{"type":"string","maxLength":6,"default":"carrot"},"tags":{"type":"array","items":{"type":"string"},"default":["veg"]}}}"#;
    /// The change happens at the outermost type: a `default` is not filled or coerced by the
    /// types reading it.
    nested(Root, boundary): r##"{"type":"object","required":["id"],"properties":{"id":{"type":"integer"},"child":{"$ref":"#/$defs/Node"},"children":{"type":"array","items":{"$ref":"#/$defs/Node"},"default":[]}},"$defs":{"Node":{"type":"object","required":["id"],"additionalProperties":false,"properties":{"id":{"type":["integer","null"]},"note":{"type":"string","default":"n"}}}}}"##;
    recursive(Root, boundary): r##"{"type":"object","required":["id"],"additionalProperties":false,"properties":{"id":{"type":"string"},"child":{"$ref":"#"},"children":{"type":"array","items":{"$ref":"#"}}}}"##;
    /// Members a branch declares stay, and nothing inside a branch changes.
    union_fields(Root, boundary): r#"{"type":"object","properties":{"id":{"type":"integer"},"choice":{"anyOf":[{"type":"object","required":["size"],"additionalProperties":false,"properties":{"size":{"type":"integer"}}},{"type":"object","additionalProperties":false,"properties":{"size":{"type":"boolean"},"w":{"type":"string","default":"x"}}}]}}}"#;
    root_any_of(Root, boundary, own): r#"{"type":["object","integer"],"anyOf":[{"type":"object","required":["kind"],"properties":{"kind":{"const":"a"},"size":{"type":"integer"}}},{"type":"object","required":["kind"],"properties":{"kind":{"const":"b"},"size":{"type":"string"}}},{"type":"integer"}]}"#;
    root_one_of(Root, boundary, own): r#"{"type":["string","integer"],"oneOf":[{"type":"integer","minimum":5},{"type":"string","minLength":2}]}"#;
    integer_newtype(Root, own): r#"{"title":"Root","type":"integer","minimum":1,"maximum":50}"#;
    string_newtype(Root, own): r#"{"title":"Root","type":"string","minLength":1,"maxLength":3}"#;
    number_newtype(Root, own): r#"{"title":"Root","type":"number","exclusiveMinimum":0}"#;
    root_array(Root, boundary): r#"{"title":"Root","type":"array","maxItems":2,"items":{"type":"integer"}}"#;
    root_map(Root, boundary): r#"{"title":"Root","type":"object","maxProperties":2,"additionalProperties":{"type":["string","array"],"items":{}}}"#;
    string_enum(Root, boundary): r#"{"title":"Root","type":"string","enum":["7","a","true"]}"#;
    all_of(Root, boundary): r#"{"allOf":[{"type":"object","required":["id"],"properties":{"id":{"type":["integer","boolean"]}}},{"type":"object","properties":{"id":{"type":["boolean","string"]},"name":{"type":"string","default":"d"}}}],"unevaluatedProperties":false}"#;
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

/// A plain `Deserialize` validates and changes each newtype by itself, and nothing else.
#[test]
fn plain_deserialize_of_a_struct_changes_its_newtypes_alone() {
    let expected: (bool, bool, bool) = (true, false, false);
    let actual: (bool, bool, bool) = (
        serde_json::from_value::<Page>(json!({"page": "2"})).is_ok(),
        serde_json::from_value::<Page>(json!({"on": "true"})).is_ok(),
        serde_json::from_value::<Page>(json!({"utm": 1})).is_ok(),
    );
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

/// `""` becomes the `null` the schema allows. Read alone, the property's newtype is the
/// `integer` beside that `null`, which cannot hold it; the whole object can.
#[test]
fn a_null_from_coercion_needs_the_type_holding_the_option() {
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        Page::try_from(json!({"limit": ""})).is_ok(),
        serde_json::from_value::<Page>(json!({"limit": ""})).is_ok(),
    );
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
