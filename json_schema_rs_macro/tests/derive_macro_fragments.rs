//! Integration test: the derives on types that a `macro_rules!` macro writes. A `$t:literal`,
//! `$e:expr` or `$t:ty` fragment reaches a derive inside an invisible group. Every attribute value
//! and type must read as it does when written in place, through one macro and through nested ones.
//!
//! [`define`] holds the types once. `written` passes it plain tokens, `fragments` passes it
//! fragments, and `nested` passes it fragments of fragments.

use json_schema_rs::{JsonSchema, ReverseCodeGenResult, Schema, ToJsonSchema};
use serde_json::{Value, json};

macro_rules! define {
    (
        $module:ident $key:tt $name:tt $rule:tt $count:tt $flag:tt
        [$($expr:tt)+] [$($optional:tt)+]
    ) => {
        mod $module {
            use json_schema_rs_macro::ToJsonSchema;
            use serde::Deserialize;

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = $key)]
            #[expect(dead_code)]
            pub enum Internal {
                A { v: u8 },
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(tag = $key, content = $name)]
            #[expect(dead_code)]
            pub enum Adjacent {
                A { v: u8 },
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(rename_all = $rule, deny_unknown_fields)]
            #[expect(dead_code)]
            pub struct Renamed {
                by_rule: u8,
                #[serde(rename = $key, alias = $name)]
                by_name: u8,
                #[serde(rename(deserialize = $rule, serialize = "s"))]
                listed: u8,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[expect(dead_code)]
            #[doc = $name]
            pub struct Documented {
                #[doc = $($expr)+]
                a: u8,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[json_schema(title = $name, comment = $($expr)+, id = "urn:t")]
            #[expect(dead_code)]
            pub struct Annotated {
                #[json_schema(minimum = -$count, maximum = $count, deprecated = $flag)]
                number: i64,
                #[json_schema(default = $count, multiple_of = 1)]
                default: i64,
                #[json_schema(min_length = $count, max_length = 9)]
                text: String,
            }

            #[derive(Deserialize, ToJsonSchema)]
            pub enum Values {
                #[json_schema(value = $count)]
                A,
                #[json_schema(value = [$name, $($expr)+])]
                B,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[expect(dead_code)]
            pub struct Optional {
                a: $($optional)+,
            }

            #[derive(json_schema_rs_macro::Deserialize)]
            #[serde(rename_all = $rule)]
            pub struct Read {
                pub by_rule: u8,
                #[serde(rename = $key)]
                pub by_name: u8,
            }
        }
    };
}

macro_rules! define_from_fragments {
    (
        $module:ident $key:literal $name:literal $rule:literal $count:literal $flag:literal
        $expr:expr, $optional:ty
    ) => {
        define!($module $key $name $rule $count $flag [$expr] [$optional]);
    };
}

macro_rules! define_from_nested_fragments {
    (
        $module:ident $key:literal $name:literal $rule:literal $count:literal $flag:literal
        $expr:expr, $optional:ty
    ) => {
        define_from_fragments!($module $key $name $rule $count $flag $expr, $optional);
    };
}

define!(written "kind" "name" "camelCase" 3 true ["text"] [Option<u8>]);
define_from_fragments!(fragments "kind" "name" "camelCase" 3 true "text", Option<u8>);
define_from_nested_fragments!(nested "kind" "name" "camelCase" 3 true "text", Option<u8>);

/// One test per type: its schema from fragments, direct and nested, is the written one's.
macro_rules! same_schema_tests {
    ($($test:ident: $type:ident,)+) => {
        $(
            #[test]
            fn $test() {
                let written: ReverseCodeGenResult = written::$type::json_schema();
                let expected: [ReverseCodeGenResult; 2] = [written.clone(), written];
                let actual: [ReverseCodeGenResult; 2] =
                    [fragments::$type::json_schema(), nested::$type::json_schema()];
                assert_eq!(expected, actual);
            }
        )+
    };
}

same_schema_tests! {
    serde_tag_reads_from_a_fragment: Internal,
    serde_tag_and_content_read_from_fragments: Adjacent,
    serde_names_aliases_and_rename_rules_read_from_fragments: Renamed,
    doc_attributes_read_from_fragments: Documented,
    json_schema_values_before_another_key_read_from_fragments: Annotated,
    variant_values_read_from_fragments: Values,
    an_option_type_fragment_is_an_optional_field: Optional,
}

#[test]
fn an_enum_tagged_by_a_fragment_agrees_with_serde() {
    let instances: [Value; 2] = [json!({"kind": "A", "v": 1}), json!({"A": {"v": 1}})];
    let schema: JsonSchema = fragments::Internal::json_schema().expect("schema");
    let schema: Schema = Schema::from(schema);
    let expected: [bool; 2] = instances.each_ref().map(|instance: &Value| {
        serde_json::from_value::<fragments::Internal>(instance.clone()).is_ok()
    });
    let actual: [bool; 2] = instances
        .each_ref()
        .map(|instance: &Value| json_schema_rs::validate(&schema, instance).is_ok());
    assert_eq!(expected, actual);
}

/// The fields of `$module::Read` read from an object with the keys its attributes name.
macro_rules! read {
    ($module:ident) => {{
        let read: $module::Read =
            serde_json::from_value(json!({"byRule": 1, "kind": 2})).expect("read");
        [read.by_rule, read.by_name]
    }};
}

#[test]
fn the_deserialize_derive_reads_fragments() {
    let expected: [[u8; 2]; 3] = [[1, 2]; 3];
    let actual: [[u8; 2]; 3] = [read!(written), read!(fragments), read!(nested)];
    assert_eq!(expected, actual);
}

macro_rules! tagged_by_meta {
    ($container:meta, $field:meta) => {
        #[derive(serde::Deserialize, json_schema_rs_macro::ToJsonSchema)]
        #[serde($container)]
        #[expect(dead_code)]
        enum Meta {
            A {
                #[serde($field)]
                v: u8,
            },
        }
    };
}

tagged_by_meta!(tag = "kind", rename = "w");

#[test]
fn a_whole_serde_argument_reads_from_a_meta_fragment() {
    let expected: bool = true;
    let schema: Schema = Schema::from(Meta::json_schema().expect("schema"));
    let actual: bool = json_schema_rs::validate(&schema, &json!({"kind": "A", "w": 1})).is_ok();
    assert_eq!(expected, actual);
}
