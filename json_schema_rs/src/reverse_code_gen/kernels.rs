//! The schemas of the std and third-party types `ToJsonSchema` covers, as functions of the
//! schemas of the types they hold.
//!
//! Each `ToJsonSchema` impl is one call here, so a type graph built at run time (a
//! [`DynType`](super::derive_support::DynType)) gets the same schemas as the compiled types, and
//! the third-party ones are here whatever features are on.

use super::derive_support::{
    EnumSpec, FlattenedKeys, SchemaRef, Tagging, VariantShape, VariantSpec, enum_schema,
    tuple_schema,
};
use super::{
    JsonSchema, JsonType, KeyNames, Schema, SchemaGenerator, TypeSet, integer_schema_with_bounds,
    type_schema,
};

/// `schema` widened to also accept `null`: the schema of an `Option` of it (see
/// [`nullable`](super::nullable)).
#[must_use]
pub fn nullable(schema: JsonSchema) -> JsonSchema {
    super::nullable(schema)
}

/// The schema `schema` of a type read from its parent's map, for an `Option` of that type. serde
/// writes nothing for `None` there, which the parent has to know.
pub fn flattened_option(generator: &mut SchemaGenerator, schema: JsonSchema) -> JsonSchema {
    generator.flattened_option = true;
    schema
}

/// The keys an `Option` of a type with the flattened keys `keys` takes: the same, optional.
#[must_use]
pub fn optional_keys(keys: FlattenedKeys) -> FlattenedKeys {
    FlattenedKeys {
        optional: true,
        ..keys
    }
}

/// The schema of a sequence (`Vec`, `VecDeque`, a slice): an array whose every item is `items`.
#[must_use]
pub fn array_of(items: JsonSchema) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Array.into()),
        items: Some(items.into()),
        ..JsonSchema::default()
    }
}

/// The schema of a set: an array of `items` with `uniqueItems`.
#[must_use]
pub fn set_of(items: JsonSchema) -> JsonSchema {
    JsonSchema {
        unique_items: Some(true),
        ..array_of(items)
    }
}

/// The schema of an array of exactly `len` items, each `item`'s (`[T; N]`). The empty array
/// builds no item schema.
pub fn fixed_array(
    generator: &mut SchemaGenerator,
    len: usize,
    item: impl FnOnce(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    let count: u64 = u64::try_from(len).unwrap_or(u64::MAX);
    let mut schema: JsonSchema = if len == 0 {
        type_schema(JsonType::Array)
    } else {
        array_of(item(generator))
    };
    schema.min_items = Some(count);
    schema.max_items = Some(count);
    schema
}

/// The schema of an array of at most `cap` items, each `items` (`arrayvec::ArrayVec`).
#[must_use]
pub fn bounded_array(items: JsonSchema, cap: usize) -> JsonSchema {
    JsonSchema {
        max_items: Some(u64::try_from(cap).unwrap_or(u64::MAX)),
        ..array_of(items)
    }
}

/// The schema of a map whose key type reads the property names `names` and whose values are
/// `value`'s: an object whose property names are those, each with a value. A restricted name set
/// is a `patternProperties` entry with `additionalProperties: false`, which every draft has
/// (`propertyNames` is new in draft 6). With no name, `value` is not built.
pub fn map_of(
    generator: &mut SchemaGenerator,
    names: KeyNames,
    value: impl FnOnce(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    let mut schema: JsonSchema = type_schema(JsonType::Object);
    match names {
        KeyNames::Any => {
            schema.additional_properties = Some(value(generator).into());
        }
        KeyNames::Matching(pattern) => {
            let value: Schema = value(generator).into();
            schema.extensions.insert(
                "patternProperties".to_string(),
                serde_json::Value::Object(serde_json::Map::from_iter([(
                    pattern,
                    crate::json_schema::to_value_unchecked(&value)
                        .unwrap_or(serde_json::Value::Bool(true)),
                )])),
            );
            schema.additional_properties = Some(Schema::Bool(false));
        }
        // `{"not": {}}` rather than `false`: under `#[serde(flatten)]`, `false` says the part
        // takes no leftover key, while this map rejects every one.
        KeyNames::Empty => {
            schema.additional_properties = Some(super::derive_support::never_schema().into());
        }
    }
    schema
}

/// An object of exactly the keys `fields`, each required, with no other key: how serde reads the
/// std types it writes as a struct of a fixed set of fields (`Duration`, `SystemTime`, the
/// ranges).
#[must_use]
pub fn closed_object(fields: Vec<(&str, JsonSchema)>) -> JsonSchema {
    super::closed_object(fields)
}

/// The variant `name` of an externally tagged enum, holding the type whose schema is `schema`,
/// flattened schema `flattened`, and [`ToJsonSchema::READS_ABSENT`](super::ToJsonSchema::READS_ABSENT)
/// `reads_absent`.
#[must_use]
pub const fn newtype_variant<'a>(
    name: &'static str,
    schema: SchemaRef<'a>,
    flattened: SchemaRef<'a>,
    reads_absent: bool,
) -> VariantSpec<'a> {
    VariantSpec {
        name,
        aliases: &[],
        doc: &[],
        shape: VariantShape::Newtype {
            schema,
            flattened,
            reads_absent,
        },
        untagged: false,
        other: false,
    }
}

/// The variants of a `Bound` of the type [`newtype_variant`]'s parts describe: `Unbounded`,
/// `Included` and `Excluded`.
#[must_use]
pub const fn bound_variants<'a>(
    schema: SchemaRef<'a>,
    flattened: SchemaRef<'a>,
    reads_absent: bool,
) -> [VariantSpec<'a>; 3] {
    [
        VariantSpec {
            name: "Unbounded",
            aliases: &[],
            doc: &[],
            shape: VariantShape::Unit,
            untagged: false,
            other: false,
        },
        newtype_variant("Included", schema, flattened, reads_absent),
        newtype_variant("Excluded", schema, flattened, reads_absent),
    ]
}

/// The variant names of a `Bound`.
pub const BOUND_NAMES: &[&str] = &["Unbounded", "Included", "Excluded"];

/// The schema of an externally tagged enum of `variants` (`Result`, `Bound`), as the derive
/// writes one but inline: the shape serde reads under `#[serde(flatten)]` when `flattened`.
pub fn external_enum_schema(
    generator: &mut SchemaGenerator,
    variants: &[VariantSpec<'_>],
    flattened: bool,
) -> JsonSchema {
    let schema: JsonSchema = enum_schema(
        generator,
        &EnumSpec {
            tagging: Tagging::External,
            variants,
            denies: false,
            flattened,
        },
    );
    if let Ok(written) = crate::json_schema::to_value_unchecked(&schema)
        && let Some(branches) = written.get("oneOf")
    {
        generator.hand_out("oneOf", branches);
        for branch in branches.as_array().into_iter().flatten() {
            if let Some(name) = branch.get("const") {
                generator.hand_out("const", name);
            }
        }
    }
    schema
}

/// The keys serde takes out of its parent's map for an externally tagged enum of the variants
/// `names` under `#[serde(flatten)]`: the first variant name it finds.
#[must_use]
pub fn external_enum_keys(names: &'static [&'static str]) -> FlattenedKeys {
    FlattenedKeys {
        keys: names,
        first_only: true,
        reads_unnamed: false,
        ..FlattenedKeys::NONE
    }
}

/// A string with `format`.
#[must_use]
pub fn formatted_string(format: &str) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::String.into()),
        format: Some(format.to_string()),
        ..JsonSchema::default()
    }
}

/// Any string: a type serde reads from a string its own parser checks (`url::Url`,
/// `chrono::NaiveTime`, the `jiff` types).
#[must_use]
pub fn string() -> JsonSchema {
    type_schema(JsonType::String)
}

/// A `uuid::Uuid`.
#[must_use]
pub fn uuid() -> JsonSchema {
    formatted_string("uuid")
}

/// A `chrono::DateTime` of any time zone: `chrono` writes every one as RFC 3339 with its
/// offset.
#[must_use]
pub fn date_time() -> JsonSchema {
    formatted_string("date-time")
}

/// A `chrono::NaiveDate`.
#[must_use]
pub fn date() -> JsonSchema {
    formatted_string("date")
}

/// A pattern matching a name `chrono` parses, ignoring ASCII case: the first three letters of
/// each name in `names`, then optionally the rest.
fn case_insensitive_names(names: &[&str]) -> String {
    let letters = |text: &str| -> String {
        let mut pattern: String = String::new();
        for letter in text.chars() {
            pattern.push('[');
            pattern.push(letter.to_ascii_uppercase());
            pattern.push(letter.to_ascii_lowercase());
            pattern.push(']');
        }
        pattern
    };
    let branches: Vec<String> = names
        .iter()
        .map(|name: &&str| {
            let (short, rest) = name.split_at(3);
            if rest.is_empty() {
                letters(short)
            } else {
                format!("{}(?:{})?", letters(short), letters(rest))
            }
        })
        .collect();
    format!("^(?:{})$", branches.join("|"))
}

/// A string `chrono` reads as one of `names`: its first three letters or the whole name, in any
/// ASCII case (`"Mon"`, `"monday"`). It writes the name (`Weekday` short, `Month` whole).
fn case_insensitive_name_schema(names: &[&str]) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::String.into()),
        pattern: Some(case_insensitive_names(names)),
        ..JsonSchema::default()
    }
}

/// A `chrono::Weekday`.
#[must_use]
pub fn weekday() -> JsonSchema {
    case_insensitive_name_schema(&[
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ])
}

/// A `chrono::Month`.
#[must_use]
pub fn month() -> JsonSchema {
    case_insensitive_name_schema(&[
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ])
}

/// The whole seconds of a `TimeDelta`: `chrono` holds `±i64::MAX` milliseconds, so from
/// `-9223372036854776` (with at least 193 ms) to `9223372036854775` (with at most 807 ms).
fn time_delta_seconds(_generator: &mut SchemaGenerator) -> JsonSchema {
    integer_schema_with_bounds(-9_223_372_036_854_776_i64, 9_223_372_036_854_775_i64)
}

/// The nanoseconds of a `TimeDelta`, under a second.
fn time_delta_nanos(_generator: &mut SchemaGenerator) -> JsonSchema {
    integer_schema_with_bounds(0, 999_999_999)
}

/// A `chrono::TimeDelta` as `chrono` writes and reads it: `[seconds, nanoseconds]`. The schema
/// does not say that the extreme seconds take only part of a second's nanoseconds.
pub fn time_delta(generator: &mut SchemaGenerator) -> JsonSchema {
    tuple_schema(
        generator,
        &[
            SchemaRef::Static(time_delta_seconds),
            SchemaRef::Static(time_delta_nanos),
        ],
        2,
    )
}

/// A decimal as `rust_decimal` and `bigdecimal` write it (a string) and read it with their
/// default features: a number or a string. The schema does not check the string's digits or the
/// range.
#[must_use]
pub fn decimal() -> JsonSchema {
    JsonSchema {
        type_: Some(TypeSet::from(JsonType::Number).with(JsonType::String)),
        ..JsonSchema::default()
    }
}

/// A `rust_decimal::Decimal` under `serde_json`'s `arbitrary_precision`: a number reaches it as
/// an integer only when it fits in an `i64` or `u64`; any other number comes as a map, which
/// `Decimal` rejects unless its own `serde-arbitrary-precision` feature is on.
#[must_use]
pub fn arbitrary_precision_decimal() -> JsonSchema {
    JsonSchema {
        type_: Some(TypeSet::from(JsonType::Integer).with(JsonType::String)),
        ..integer_schema_with_bounds(i64::MIN, u64::MAX)
    }
}

/// A byte buffer as `bytes` writes it (an array of bytes) or reads it: an array of bytes, or a
/// string, whose UTF-8 bytes it takes.
#[must_use]
pub fn byte_buffer() -> JsonSchema {
    JsonSchema {
        type_: Some(TypeSet::from(JsonType::Array).with(JsonType::String)),
        items: Some(integer_schema_with_bounds(u8::MIN, u8::MAX).into()),
        ..JsonSchema::default()
    }
}

/// An `arrayvec::ArrayString`: a string of at most `cap` UTF-8 bytes. `maxLength` counts
/// characters, each one byte or more, so the schema rejects only strings serde rejects, but
/// takes some of more than `cap` bytes.
#[must_use]
pub fn array_string(cap: usize) -> JsonSchema {
    JsonSchema {
        max_length: Some(u64::try_from(cap).unwrap_or(u64::MAX)),
        ..type_schema(JsonType::String)
    }
}

/// Any JSON value (`serde_json::value::RawValue`).
#[must_use]
pub fn any_value() -> JsonSchema {
    JsonSchema::default()
}

#[cfg(test)]
mod tests {
    use super::super::derive_support::{
        DynType, FieldSpec, FlattenSpec, FlattenedKeys, KeyWalk, KeysRef, LeafVTable, ObjectSpec,
        SchemaRef, VariantSpec, object_schema, tuple_schema,
    };
    use super::super::{JsonSchema, KeyNames, SchemaGenerator, ToJsonSchema};
    use std::collections::{BTreeMap, BTreeSet};
    use std::ops::Bound;

    /// `i32` as a run-time type.
    static I32: LeafVTable = LeafVTable::of::<i32>();
    /// `String` as a run-time type, a map key too.
    static STRING: LeafVTable = LeafVTable::of_key::<String>();
    /// `BTreeMap<String, i32>` as a run-time type.
    static MAP: LeafVTable = LeafVTable::of::<BTreeMap<String, i32>>();

    /// `T`'s schema from a fresh generator.
    fn compiled<T: ToJsonSchema + ?Sized>() -> JsonSchema {
        T::json_schema_with(&mut SchemaGenerator::default())
    }

    /// The schema `build` makes from a fresh generator.
    fn built(build: impl FnOnce(&mut SchemaGenerator) -> JsonSchema) -> JsonSchema {
        build(&mut SchemaGenerator::default())
    }

    #[test]
    fn leaf_vtable_schema_is_the_compiled_types() {
        let expected: JsonSchema = compiled::<i32>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| I32.schema(generator));
        assert_eq!(expected, actual);
    }

    #[test]
    fn leaf_vtable_flattened_keys_are_the_compiled_types() {
        let expected: FlattenedKeys =
            BTreeMap::<String, i32>::json_schema_flattened_keys(&mut KeyWalk::default());
        let actual: FlattenedKeys = MAP.flattened_keys(&mut KeyWalk::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn leaf_vtable_type_name_is_the_compiled_types() {
        let expected: &str = std::any::type_name::<i32>();
        let actual: &str = I32.type_name();
        assert_eq!(expected, actual);
    }

    #[test]
    fn leaf_vtable_of_a_non_key_type_has_no_key_names() {
        let expected: bool = true;
        let actual: bool = I32.key_names(&SchemaGenerator::default()).is_none();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_of_a_dyn_type_is_its_options_schema() {
        let expected: JsonSchema = compiled::<Option<i32>>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            super::nullable(SchemaRef::Dyn(&I32).call(generator))
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn optional_keys_of_a_dyn_type_are_its_options_keys() {
        let expected: FlattenedKeys =
            Option::<BTreeMap<String, i32>>::json_schema_flattened_keys(&mut KeyWalk::default());
        let actual: FlattenedKeys =
            super::optional_keys(KeysRef::Dyn(&MAP).call(&mut KeyWalk::default()));
        assert_eq!(expected, actual);
    }

    #[test]
    fn array_of_a_dyn_type_is_its_vecs_schema() {
        let expected: JsonSchema = compiled::<Vec<i32>>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            super::array_of(SchemaRef::Dyn(&I32).call(generator))
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn set_of_a_dyn_type_is_its_sets_schema() {
        let expected: JsonSchema = compiled::<BTreeSet<i32>>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            super::set_of(SchemaRef::Dyn(&I32).call(generator))
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn fixed_array_of_a_dyn_type_is_its_arrays_schema() {
        let expected: JsonSchema = compiled::<[i32; 3]>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            super::fixed_array(generator, 3, |generator: &mut SchemaGenerator| {
                SchemaRef::Dyn(&I32).call(generator)
            })
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn map_of_dyn_types_is_their_maps_schema() {
        let expected: JsonSchema = compiled::<BTreeMap<String, i32>>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            let keys: KeyNames = STRING.key_names(generator).expect("a map key type");
            super::map_of(generator, keys, |generator: &mut SchemaGenerator| {
                SchemaRef::Dyn(&I32).call(generator)
            })
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn external_enum_of_dyn_newtype_variants_is_the_results_schema() {
        let variants: [VariantSpec<'_>; 2] = [
            super::newtype_variant(
                "Ok",
                SchemaRef::Dyn(&I32),
                SchemaRef::DynFlattened(&I32),
                I32.reads_absent(),
            ),
            super::newtype_variant(
                "Err",
                SchemaRef::Dyn(&STRING),
                SchemaRef::DynFlattened(&STRING),
                STRING.reads_absent(),
            ),
        ];
        let expected: JsonSchema = compiled::<Result<i32, String>>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            super::external_enum_schema(generator, &variants, false)
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn bound_variants_of_a_dyn_type_are_its_bounds_schema() {
        let variants: [VariantSpec<'_>; 3] = super::bound_variants(
            SchemaRef::Dyn(&I32),
            SchemaRef::DynFlattened(&I32),
            I32.reads_absent(),
        );
        let expected: JsonSchema = compiled::<Bound<i32>>();
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            super::external_enum_schema(generator, &variants, false)
        });
        assert_eq!(expected, actual);
    }

    /// The schema of a struct of the required fields `a` and `b`, whose schemas `a` and `b` are.
    fn two_field_object(a: SchemaRef<'_>, b: SchemaRef<'_>) -> JsonSchema {
        let fields: [FieldSpec<'_>; 2] = [
            FieldSpec {
                key: "a",
                schema: a,
                required: true,
                ..FieldSpec::BLANK
            },
            FieldSpec {
                key: "b",
                schema: b,
                required: true,
                ..FieldSpec::BLANK
            },
        ];
        built(|generator: &mut SchemaGenerator| {
            object_schema(
                generator,
                &ObjectSpec {
                    name: "S",
                    fields: &fields,
                    flattens: &[],
                    denies: false,
                },
            )
        })
    }

    #[test]
    fn dyn_field_beside_a_static_one_is_two_static_fields() {
        let expected: JsonSchema = two_field_object(
            SchemaRef::Static(i32::json_schema_with),
            SchemaRef::Static(i32::json_schema_with),
        );
        let actual: JsonSchema = two_field_object(
            SchemaRef::Static(i32::json_schema_with),
            SchemaRef::Dyn(&I32),
        );
        assert_eq!(expected, actual);
    }

    /// The schema of a struct of the field `a` and one flattened map, whose flattened schema and
    /// keys `schema` and `keys` are.
    fn flattening_object(schema: SchemaRef<'_>, keys: KeysRef<'_>) -> JsonSchema {
        let fields: [FieldSpec<'_>; 1] = [FieldSpec {
            key: "a",
            schema: SchemaRef::Static(i32::json_schema_with),
            required: true,
            ..FieldSpec::BLANK
        }];
        let flattens: [FlattenSpec<'_>; 1] = [FlattenSpec {
            field: "rest",
            schema,
            keys,
        }];
        built(|generator: &mut SchemaGenerator| {
            object_schema(
                generator,
                &ObjectSpec {
                    name: "S",
                    fields: &fields,
                    flattens: &flattens,
                    denies: false,
                },
            )
        })
    }

    #[test]
    fn dyn_flattened_field_is_the_static_one() {
        let expected: JsonSchema = flattening_object(
            SchemaRef::Static(BTreeMap::<String, i32>::json_schema_flattened),
            KeysRef::Static(BTreeMap::<String, i32>::json_schema_flattened_keys),
        );
        let actual: JsonSchema =
            flattening_object(SchemaRef::DynFlattened(&MAP), KeysRef::Dyn(&MAP));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dyn_tuple_item_beside_a_static_one_is_two_static_items() {
        let expected: JsonSchema = built(|generator: &mut SchemaGenerator| {
            tuple_schema(
                generator,
                &[
                    SchemaRef::Static(i32::json_schema_with),
                    SchemaRef::Static(String::json_schema_with),
                ],
                2,
            )
        });
        let actual: JsonSchema = built(|generator: &mut SchemaGenerator| {
            tuple_schema(
                generator,
                &[
                    SchemaRef::Static(i32::json_schema_with),
                    SchemaRef::Dyn(&STRING),
                ],
                2,
            )
        });
        assert_eq!(expected, actual);
    }
}
