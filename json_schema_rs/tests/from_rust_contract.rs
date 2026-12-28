//! `ReverseCodeGenSettings::contract`: under `Contract::Serialize` a schema describes the values
//! serde writes, from the compiled derive and from source text alike, in every dialect.

#[path = "from_rust_support/dialects.rs"]
mod dialects;
#[path = "from_rust_support/mod.rs"]
mod support;

use dialects::{OLD_DRAFTS, validates, without_nullable};
use json_schema_rs::{
    AdditionalProperties, Contract, JsonSchema, MetaSchema, ReverseCodeGenResult,
    ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema, validate,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use support::{as_value, assert_parity, every_setting, from_text};

compiled_and_text! {
    TYPES;

    #[derive(ToJsonSchema, Serialize)]
    #[serde(rename_all(serialize = "camelCase", deserialize = "kebab-case"))]
    pub struct Names {
        pub two_words: u8,
        #[serde(rename(serialize = "out", deserialize = "in"), alias = "other")]
        pub renamed: u8,
        #[serde(alias = "former")]
        pub kept: u8,
        #[serde(rename(deserialize = "read"))]
        pub only_read: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(rename_all(serialize = "snake_case"), rename_all_fields(serialize = "UPPERCASE"))]
    pub enum VariantNames {
        FirstOne { a_field: u8 },
        #[serde(rename(serialize = "2nd"), alias = "second")]
        Second,
        #[serde(rename_all(serialize = "camelCase"))]
        Third { a_field: u8 },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Directions {
        pub both: u8,
        #[serde(skip_serializing)]
        pub password: String,
        #[serde(skip_deserializing)]
        pub computed: u8,
        #[serde(skip)]
        pub neither: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub enum VariantDirections {
        Both,
        #[serde(skip_serializing)]
        OnlyRead,
        #[serde(skip_deserializing)]
        OnlyWritten,
        #[serde(skip)]
        Neither,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(default)]
    pub struct Presence {
        #[serde(default)]
        pub defaulted: u8,
        pub nullable: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub never_null: Option<u8>,
        #[serde(skip_serializing_if = "std::option::Option::is_some")]
        pub maybe_null: Option<u8>,
        #[serde(skip_serializing_if = "String::is_empty")]
        #[json_schema(required)]
        pub sometimes: String,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct Celsius {
        pub degrees: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(into = "Celsius")]
    #[json_schema(inline, description = "A temperature.")]
    pub struct Temperature {
        pub kelvin: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(from = "Celsius")]
    pub struct ReadFromOther {
        pub kelvin: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    #[serde(try_from = "String", into = "Celsius")]
    pub enum BothWays {
        Hot,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Holds {
        pub into: Temperature,
        pub from: ReadFromOther,
        pub both: BothWays,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(transparent)]
    pub struct Transparent {
        #[serde(skip_serializing)]
        pub read: std::marker::PhantomData<u8>,
        pub inner: Names,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct CustomSerializers {
        #[serde(serialize_with = "as_text")]
        #[json_schema(with = "String")]
        pub given: u8,
        #[serde(serialize_with = "as_itself")]
        pub own: u8,
        #[serde(serialize_with = "as_itself", skip_deserializing)]
        pub only_written: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct Denies {
        pub a: u8,
        #[serde(default)]
        pub b: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "type", rename(serialize = "circle"))]
    pub struct Tagged {
        pub radius: u8,
    }

    #[derive(ToJsonSchema, Serialize, Clone)]
    pub struct Part {
        #[serde(rename(serialize = "partOut", deserialize = "part_in"))]
        pub part: u8,
        #[serde(default)]
        pub defaulted: u8,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub enum External {
        Unit,
        Newtype(Part),
        Optional(#[serde(skip)] u8),
        Tuple(u8, #[serde(skip_serializing)] u8, Part),
        Struct { #[serde(default)] a: u8, part: Part },
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "kind")]
    pub enum Internal {
        Unit,
        Newtype(Part),
        Struct { #[serde(default)] a: u8, part: Part },
        #[serde(untagged)]
        Fallback(Tagged),
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(tag = "kind", content = "content")]
    pub enum Adjacent {
        Unit,
        Newtype(Option<Part>),
        Struct { #[serde(default)] a: u8, part: Part },
    }

    #[derive(ToJsonSchema, Serialize)]
    #[serde(untagged)]
    pub enum Untagged {
        Unit,
        Newtype(Part),
        Struct { #[serde(default)] a: u8, part: Part },
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Flattens {
        pub id: u8,
        #[serde(flatten)]
        pub part: Part,
        #[serde(flatten)]
        pub tagged: Option<Tagged>,
        #[serde(flatten)]
        pub external: External,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensMap {
        #[serde(default)]
        pub id: u8,
        #[serde(flatten)]
        pub rest: std::collections::BTreeMap<String, bool>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Omits(
        pub u8,
        #[serde(skip_serializing_if = "Option::is_none")] pub Option<u8>,
        #[serde(skip_deserializing)] pub bool,
    );

    #[derive(ToJsonSchema, Serialize)]
    pub struct Page<T> {
        #[serde(rename(serialize = "itemsOut"))]
        pub items: Vec<T>,
        #[serde(default)]
        pub next: Option<Box<Page<T>>>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Same {
        pub a: u8,
        pub b: Vec<u8>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct Numbers {
        pub wide: u128,
        pub by_id: std::collections::BTreeMap<u8, bool>,
    }

    #[derive(ToJsonSchema, Serialize)]
    pub struct FlattensNumbers {
        pub a: u8,
        #[serde(flatten)]
        pub numbers: Numbers,
        #[serde(flatten)]
        pub by_id: std::collections::BTreeMap<u16, bool>,
    }
}

impl From<Temperature> for Celsius {
    fn from(from: Temperature) -> Celsius {
        Celsius {
            degrees: from.kelvin,
        }
    }
}

impl From<BothWays> for Celsius {
    fn from(BothWays::Hot: BothWays) -> Celsius {
        Celsius { degrees: 40 }
    }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
fn as_text<S: serde::Serializer>(value: &u8, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
fn as_itself<S: serde::Serializer>(value: &u8, serializer: S) -> Result<S::Ok, S::Error> {
    value.serialize(serializer)
}

fn serialize_settings() -> ReverseCodeGenSettings {
    ReverseCodeGenSettings::builder()
        .contract(Contract::Serialize)
        .meta_schema(MetaSchema::Omit)
        .build()
}

/// The `Contract::Serialize` schema of `T` in the default dialect, without `$schema`.
fn written_schema<T: ToJsonSchema>() -> Value {
    let result = SchemaGenerator::new(serialize_settings()).into_root_schema_for::<T>();
    result.expect("schema").to_value()
}

/// Every dialect under `Contract::Serialize`, open and closed.
fn every_written_setting() -> Vec<ReverseCodeGenSettings> {
    let old_drafts = OLD_DRAFTS.map(|dialect: TargetDialect| ReverseCodeGenSettings {
        dialect: Some(dialect),
        contract: Some(Contract::Serialize),
        ..ReverseCodeGenSettings::default()
    });
    every_setting()
        .into_iter()
        .filter(|settings: &ReverseCodeGenSettings| settings.contract.is_some())
        .chain(old_drafts)
        .collect()
}

/// Asserts that the derive and `from_rust` agree on `T`, written `written`, in every setting,
/// and that every dialect's `Contract::Serialize` schema accepts what serde writes for each of
/// `values` and rejects each of `unwritten`.
fn check<T: ToJsonSchema + Serialize>(written: &str, values: &[T], unwritten: &[Value]) {
    assert_parity::<T>(TYPES, "from_rust_contract", Some(written));
    let instances: Vec<Value> = values
        .iter()
        .map(|value: &T| serde_json::to_value(value).expect("serialize"))
        .collect();
    let expected: Vec<(&Value, bool)> = instances
        .iter()
        .map(|instance: &Value| (instance, true))
        .chain(unwritten.iter().map(|instance: &Value| (instance, false)))
        .collect();
    for settings in every_written_setting() {
        let described: String = format!("{written} with {settings:?}");
        let dialect: Option<TargetDialect> = settings.dialect;
        let generated: Value =
            as_value(&SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>());
        let text: Value = from_text(TYPES, "from_rust_contract", Some(written), settings);
        assert_eq!(generated, text, "{described}");
        let document: &Value = match generated.get("schema") {
            Some(document) if validates(dialect) => document,
            Some(_) => continue,
            // It has no `prefixItems` or `patternProperties`.
            None => {
                let limited: bool =
                    dialect == Some(TargetDialect::OpenApi30) || !validates(dialect);
                assert!(limited, "{described}: {generated}");
                continue;
            }
        };
        let schema: Schema =
            Schema::try_from(without_nullable(document).to_string().as_str()).expect("parse");
        let actual: Vec<(&Value, bool)> = instances
            .iter()
            .chain(unwritten)
            .map(|instance: &Value| (instance, validate(&schema, instance).is_ok()))
            .collect();
        assert_eq!(expected, actual, "{described}: {document:#}");
    }
}

fn part() -> Part {
    Part {
        part: 1,
        defaulted: 2,
    }
}

fn names() -> Names {
    Names {
        two_words: 1,
        renamed: 2,
        kept: 3,
        only_read: 4,
    }
}

fn tagged() -> Tagged {
    Tagged { radius: 1 }
}

fn byte() -> Value {
    json!({"type": "integer", "minimum": 0, "maximum": 255})
}

#[test]
fn written_names_replace_read_names_and_aliases() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"twoWords": byte(), "out": byte(), "kept": byte(), "onlyRead": byte()},
        "required": ["twoWords", "out", "kept", "onlyRead"]
    });
    let actual: Value = written_schema::<Names>();
    assert_eq!(expected, actual);
}

#[test]
fn values_written_under_other_names_validate() {
    check(
        "Names",
        &[names()],
        &[json!({"two-words": 1, "in": 2, "kept": 3, "read": 4})],
    );
}

#[test]
fn written_variant_and_field_names_replace_read_ones() {
    check(
        "VariantNames",
        &[
            VariantNames::FirstOne { a_field: 1 },
            VariantNames::Second,
            VariantNames::Third { a_field: 1 },
        ],
        &[
            json!("Second"),
            json!("second"),
            json!({"FirstOne": {"A_FIELD": 1}}),
            json!({"first_one": {"a_field": 1}}),
            json!({"third": {"A_FIELD": 1}}),
        ],
    );
}

#[test]
fn only_written_fields_are_properties() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"both": byte(), "computed": byte()},
        "required": ["both", "computed"]
    });
    let actual: Value = written_schema::<Directions>();
    assert_eq!(expected, actual);
}

#[test]
fn values_with_one_way_fields_validate() {
    check(
        "Directions",
        &[Directions {
            both: 1,
            password: String::new(),
            computed: 2,
            neither: 3,
        }],
        &[json!({"both": 1, "password": ""})],
    );
}

#[test]
fn only_written_variants_are_listed() {
    check(
        "VariantDirections",
        &[VariantDirections::Both, VariantDirections::OnlyWritten],
        &[json!("OnlyRead"), json!("Neither")],
    );
}

#[test]
fn only_a_field_with_skip_serializing_if_is_optional() {
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "defaulted": byte(),
            "nullable": {"type": ["integer", "null"], "minimum": 0, "maximum": 255},
            "never_null": byte(),
            "maybe_null": {"type": ["integer", "null"], "minimum": 0, "maximum": 255},
            "sometimes": {"type": "string"}
        },
        "required": ["defaulted", "nullable"]
    });
    let actual: Value = written_schema::<Presence>();
    assert_eq!(expected, actual);
}

#[test]
fn values_with_omitted_fields_validate() {
    let empty: Presence = Presence {
        defaulted: 0,
        nullable: None,
        never_null: None,
        maybe_null: None,
        sometimes: String::new(),
    };
    let full: Presence = Presence {
        defaulted: 1,
        nullable: Some(1),
        never_null: Some(1),
        maybe_null: Some(1),
        sometimes: "a".to_string(),
    };
    check(
        "Presence",
        &[empty, full],
        &[
            json!({}),
            json!({"defaulted": 1}),
            json!({"defaulted": 1, "nullable": null, "never_null": null}),
        ],
    );
}

#[test]
fn into_describes_the_written_type_and_from_is_ignored() {
    check(
        "Holds",
        &[Holds {
            into: Temperature { kelvin: 1 },
            from: ReadFromOther { kelvin: 1 },
            both: BothWays::Hot,
        }],
        &[
            json!({"into": {"kelvin": 1}, "from": {"kelvin": 1}, "both": {"degrees": 1}}),
            json!({"into": {"degrees": 1}, "from": {"degrees": 1}, "both": {"degrees": 1}}),
            json!({"into": {"degrees": 1}, "from": {"kelvin": 1}, "both": "Hot"}),
        ],
    );
}

#[test]
fn an_into_root_has_the_schema_of_its_target() {
    let expected: Value = written_schema::<Celsius>();
    let actual: Value = written_schema::<Temperature>();
    assert_eq!(expected, actual);
}

#[test]
fn a_transparent_struct_is_its_written_field() {
    check(
        "Transparent",
        &[Transparent {
            read: std::marker::PhantomData,
            inner: names(),
        }],
        &[json!({"two-words": 1, "in": 2, "kept": 3, "read": 4})],
    );
}

#[test]
fn a_custom_serializer_keeps_the_schema_given_or_the_types_own() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"given": {"type": "string"}, "own": byte(), "only_written": byte()},
        "required": ["given", "own", "only_written"]
    });
    let actual: Value = written_schema::<CustomSerializers>();
    assert_eq!(expected, actual);
}

#[test]
fn values_of_custom_serializers_validate() {
    check(
        "CustomSerializers",
        &[CustomSerializers {
            given: 1,
            own: 2,
            only_written: 3,
        }],
        &[json!({"given": 1, "own": 2, "only_written": 3})],
    );
}

#[test]
fn deny_unknown_fields_closes_the_written_object() {
    check(
        "Denies",
        &[Denies { a: 1, b: 2 }],
        &[json!({"a": 1}), json!({"a": 1, "b": 2, "c": 3})],
    );
}

#[test]
fn a_tagged_struct_requires_its_written_name() {
    check(
        "Tagged",
        &[tagged()],
        &[json!({"radius": 1}), json!({"type": "Tagged", "radius": 1})],
    );
}

#[test]
fn externally_tagged_values_validate() {
    check(
        "External",
        &[
            External::Unit,
            External::Newtype(part()),
            External::Optional(1),
            External::Tuple(1, 2, part()),
            External::Struct { a: 1, part: part() },
        ],
        &[
            json!({"Newtype": {"part_in": 1, "defaulted": 1}}),
            json!({"Struct": {"part": {"partOut": 1, "defaulted": 1}}}),
            json!({"Tuple": [1, 2, {"partOut": 1, "defaulted": 1}]}),
        ],
    );
}

#[test]
fn internally_tagged_values_validate() {
    check(
        "Internal",
        &[
            Internal::Unit,
            Internal::Newtype(part()),
            Internal::Struct { a: 1, part: part() },
            Internal::Fallback(tagged()),
        ],
        &[
            json!({"kind": "Newtype", "part_in": 1, "defaulted": 1}),
            json!({"kind": "Struct", "part": {"partOut": 1, "defaulted": 1}}),
        ],
    );
}

#[test]
fn adjacently_tagged_values_validate() {
    check(
        "Adjacent",
        &[
            Adjacent::Unit,
            Adjacent::Newtype(None),
            Adjacent::Newtype(Some(part())),
            Adjacent::Struct { a: 1, part: part() },
        ],
        &[
            json!({"kind": "Newtype"}),
            json!({"kind": "Struct", "content": {"part": {"partOut": 1, "defaulted": 1}}}),
        ],
    );
}

#[test]
fn untagged_values_validate() {
    check(
        "Untagged",
        &[
            Untagged::Unit,
            Untagged::Newtype(part()),
            Untagged::Struct { a: 1, part: part() },
        ],
        &[
            json!({"part_in": 1}),
            json!({"part": {"partOut": 1, "defaulted": 1}}),
        ],
    );
}

#[test]
fn flattened_values_validate() {
    let flattens = |tagged: Option<Tagged>, external: External| -> Flattens {
        Flattens {
            id: 1,
            part: part(),
            tagged,
            external,
        }
    };
    check(
        "Flattens",
        &[
            flattens(None, External::Unit),
            flattens(Some(tagged()), External::Newtype(part())),
            flattens(None, External::Tuple(1, 2, part())),
        ],
        &[
            json!({"id": 1, "partOut": 1, "defaulted": 1}),
            json!({"id": 1, "partOut": 1, "Unit": null}),
        ],
    );
}

#[test]
fn a_flattened_map_leaves_the_object_open_to_its_values() {
    check(
        "FlattensMap",
        &[
            FlattensMap {
                id: 1,
                rest: BTreeMap::new(),
            },
            FlattensMap {
                id: 1,
                rest: BTreeMap::from([("a".to_string(), true)]),
            },
        ],
        &[json!({"a": true}), json!({"id": 1, "a": 1})],
    );
}

#[test]
fn a_tuple_that_omits_elements_validates() {
    check(
        "Omits",
        &[Omits(1, None, true), Omits(1, Some(2), true)],
        &[json!([1]), json!([1, 2, true, 3]), json!(["a", true])],
    );
}

#[test]
fn generic_and_recursive_types_validate() {
    check(
        "Page<Part>",
        &[Page {
            items: vec![part()],
            next: Some(Box::new(Page {
                items: Vec::new(),
                next: None,
            })),
        }],
        &[
            json!({"items": [], "next": null}),
            json!({"itemsOut": []}),
            json!({"itemsOut": [{"part_in": 1}], "next": null}),
        ],
    );
}

/// serde reads neither from a parent's leftover entries, but writes both there.
#[test]
fn flattened_wide_integers_and_number_keys_validate() {
    check(
        "FlattensNumbers",
        &[FlattensNumbers {
            a: 1,
            numbers: Numbers {
                wide: 5,
                by_id: BTreeMap::from([(1, true)]),
            },
            by_id: BTreeMap::from([(7, false)]),
        }],
        &[json!({"a": 1})],
    );
}

#[test]
fn every_definition_describes_the_written_value() {
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "itemsOut": {"type": "array", "items": {"$ref": "#/$defs/Part"}},
            "next": {"anyOf": [{"$ref": "#/$defs/Page_for_Part"}, {"type": "null"}]}
        },
        "required": ["itemsOut", "next"],
        "$defs": {
            "Page_for_Part": {
                "type": "object",
                "properties": {
                    "itemsOut": {"type": "array", "items": {"$ref": "#/$defs/Part"}},
                    "next": {"anyOf": [{"$ref": "#/$defs/Page_for_Part"}, {"type": "null"}]}
                },
                "required": ["itemsOut", "next"]
            },
            "Part": {
                "type": "object",
                "properties": {"partOut": byte(), "defaulted": byte()},
                "required": ["partOut", "defaulted"]
            }
        }
    });
    let actual: Value = written_schema::<Page<Part>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_type_read_and_written_alike_has_one_schema() {
    let [expected, actual]: [Value; 2] =
        [Contract::Deserialize, Contract::Serialize].map(|contract: Contract| {
            let settings: ReverseCodeGenSettings =
                ReverseCodeGenSettings::builder().contract(contract).build();
            as_value(&SchemaGenerator::new(settings).into_root_schema_for::<Same>())
        });
    assert_eq!(expected, actual);
}

#[test]
fn the_deserialize_contract_is_the_default() {
    let [expected, actual]: [Value; 2] =
        [None, Some(Contract::Deserialize)].map(|contract: Option<Contract>| {
            let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                contract,
                ..Default::default()
            };
            as_value(&SchemaGenerator::new(settings).into_root_schema_for::<Names>())
        });
    assert_eq!(expected, actual);
}

#[test]
fn a_written_object_is_closed_by_the_additional_properties_setting() {
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
        additional_properties: Some(AdditionalProperties::Deny),
        ..serialize_settings()
    };
    let expected: Value = json!({"schema": {
        "type": "object",
        "properties": {"both": byte(), "computed": byte()},
        "required": ["both", "computed"],
        "additionalProperties": false
    }});
    let actual: Value =
        as_value(&SchemaGenerator::new(settings).into_root_schema_for::<Directions>());
    assert_eq!(expected, actual);
}

/// Implements only what the trait requires.
#[derive(Serialize)]
struct HandWritten(u8);

impl ToJsonSchema for HandWritten {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema {
            minimum: Some(1.into()),
            ..JsonSchema::default()
        })
    }
}

/// Has the schema of a derived type.
#[derive(Serialize)]
struct HandWrittenAround(Part);

impl ToJsonSchema for HandWrittenAround {
    fn json_schema() -> ReverseCodeGenResult {
        Part::json_schema()
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        Part::json_schema_with(generator)
    }
}

#[derive(ToJsonSchema, Serialize)]
struct HoldsHandWritten {
    #[serde(default)]
    alone: HandWritten,
    around: HandWrittenAround,
}

#[test]
fn hand_written_schemas_are_used_in_both_contracts() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"alone": {"minimum": 1}, "around": {"$ref": "#/$defs/Part"}},
        "required": ["alone", "around"],
        "$defs": {
            "Part": {
                "type": "object",
                "properties": {"partOut": byte(), "defaulted": byte()},
                "required": ["partOut", "defaulted"]
            }
        }
    });
    let actual: Value = written_schema::<HoldsHandWritten>();
    assert_eq!(expected, actual);
}
