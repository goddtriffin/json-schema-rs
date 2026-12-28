//! Integration test: the `#[json_schema(...)]` attributes that set keywords by hand (`example`,
//! `extend`), choose the type's definition (`rename`, `inline`) and describe an enum by its
//! integers (`repr`), Rust's own `#[deprecated]`, and `untagged_enum_variant_titles`.

use json_schema_rs::transform::RemoveRefSiblings;
use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_repr::{Deserialize_repr, Serialize_repr};

/// The document `T` generates with `settings`, without `$schema`.
fn written<T: ToJsonSchema>(settings: ReverseCodeGenSettings) -> Value {
    let mut document: Value = SchemaGenerator::new(settings)
        .into_root_schema_for::<T>()
        .map(|generated: GeneratedSchema| generated.to_value())
        .expect("generates");
    if let Some(object) = document.as_object_mut() {
        object.remove("$schema");
    }
    document
}

/// The document `T` generates by default, without `$schema`.
fn schema<T: ToJsonSchema>() -> Value {
    written::<T>(ReverseCodeGenSettings::default())
}

// --- example and extend ---

#[derive(ToJsonSchema)]
#[json_schema(example = 3, extend("x-unit" = "cm"))]
#[expect(dead_code)]
struct Length(u8);

#[test]
fn example_and_extend_on_a_newtype() {
    let expected: Value = json!({
        "type": "integer", "minimum": 0, "maximum": 255, "examples": [3], "x-unit": "cm"
    });
    let actual: Value = schema::<Length>();
    assert_eq!(expected, actual);
}

#[test]
fn examples_repeat_in_order_and_take_any_json() {
    #[derive(ToJsonSchema)]
    #[json_schema(example = {"a": null, "b": [1, -2.5]}, example = null)]
    #[json_schema(example = "x")]
    #[expect(dead_code)]
    struct Any(Value);

    let expected: Value = json!({"examples": [{"a": null, "b": [1, -2.5]}, null, "x"]});
    let actual: Value = schema::<Any>();
    assert_eq!(expected, actual);
}

#[test]
fn a_field_s_keywords_are_written_next_to_its_ref() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        #[json_schema(example = 5, extend("x-axis" = "width"))]
        width: Length,
    }

    let expected: Value = json!({
        "$defs": {
            "Length": {
                "type": "integer", "minimum": 0, "maximum": 255, "examples": [3], "x-unit": "cm"
            }
        },
        "type": "object",
        "properties": {
            "width": {"$ref": "#/$defs/Length", "examples": [5], "x-axis": "width"}
        },
        "required": ["width"]
    });
    let actual: Value = schema::<Holder>();
    assert_eq!(expected, actual);
}

#[test]
fn extend_replaces_a_keyword_the_type_or_another_attribute_sets() {
    #[derive(ToJsonSchema)]
    #[json_schema(title = "attribute", maximum = 10, example = 1)]
    #[json_schema(extend("title" = "extend", "maximum" = 9, "examples" = [2], "type" = "number"))]
    #[expect(dead_code)]
    struct Replaced(u8);

    let expected: Value =
        json!({"title": "extend", "type": "number", "minimum": 0, "maximum": 9, "examples": [2]});
    let actual: Value = schema::<Replaced>();
    assert_eq!(expected, actual);
}

#[test]
fn a_transform_sees_the_extended_schema() {
    fn rename_unit(schema: &mut Value) {
        if let Some(object) = schema.as_object_mut()
            && let Some(unit) = object.remove("x-unit")
        {
            object.insert("unit".to_owned(), unit);
        }
    }
    #[derive(ToJsonSchema)]
    #[json_schema(extend("x-unit" = "cm"), transform = rename_unit)]
    #[expect(dead_code)]
    struct Transformed(bool);

    let expected: Value = json!({"type": "boolean", "unit": "cm"});
    let actual: Value = schema::<Transformed>();
    assert_eq!(expected, actual);
}

#[test]
fn extend_writes_a_value_as_given_even_one_the_keyword_does_not_take() {
    #[derive(ToJsonSchema)]
    #[json_schema(extend("minimum" = "one", "default" = null))]
    #[expect(dead_code)]
    struct Unchecked(u8);

    let expected: Value =
        json!({"type": "integer", "minimum": "one", "maximum": 255, "default": null});
    let actual: Value = schema::<Unchecked>();
    assert_eq!(expected, actual);
}

#[test]
fn enums_objects_tuples_and_units_take_example_and_extend() {
    #[derive(ToJsonSchema, Deserialize)]
    #[json_schema(example = "a", extend("x-k" = 1))]
    enum Values {
        #[serde(rename = "a")]
        A,
        #[serde(rename = "b")]
        B,
    }
    #[derive(ToJsonSchema)]
    #[json_schema(example = {"A": 1}, extend("x-k" = 2))]
    #[expect(dead_code)]
    enum Tagged {
        A(bool),
    }
    #[derive(ToJsonSchema)]
    #[json_schema(example = {}, extend("x-k" = 3))]
    struct Object {}
    #[derive(ToJsonSchema)]
    #[json_schema(example = null, extend("x-k" = 4))]
    struct Unit;
    #[derive(ToJsonSchema)]
    #[json_schema(example = [true, false], extend("x-k" = 5))]
    #[expect(dead_code)]
    struct Tuple(bool, bool);

    let expected: Vec<Value> = vec![
        json!({"type": "string", "enum": ["a", "b"], "examples": ["a"], "x-k": 1}),
        json!([[{"A": 1}], 2]),
        json!({"type": "object", "examples": [{}], "x-k": 3}),
        json!({"type": "null", "examples": [null], "x-k": 4}),
        json!([[[true, false]], 5]),
    ];
    let pick = |schema: Value| json!([schema["examples"], schema["x-k"]]);
    let actual: Vec<Value> = vec![
        schema::<Values>(),
        pick(schema::<Tagged>()),
        schema::<Object>(),
        schema::<Unit>(),
        pick(schema::<Tuple>()),
    ];
    assert_eq!(expected, actual);
}

// --- deprecated ---

mod deprecated_items {
    use json_schema_rs_macro::ToJsonSchema;

    #[deprecated(note = "use another")]
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Old {
        #[deprecated]
        pub a: bool,
        #[deprecated]
        #[json_schema(deprecated = false)]
        pub b: bool,
    }

    #[deprecated]
    #[derive(ToJsonSchema)]
    #[json_schema(deprecated = false)]
    #[expect(dead_code)]
    pub struct Kept(bool);

    #[deprecated]
    #[derive(ToJsonSchema)]
    #[json_schema(repr)]
    #[repr(u8)]
    pub enum OldLevel {
        #[deprecated]
        Low = 1,
        High = 2,
    }
}

#[test]
fn rust_s_deprecated_is_written_unless_the_attribute_says_no() {
    #[expect(deprecated)]
    let actual: [Value; 3] = [
        schema::<deprecated_items::Old>(),
        schema::<deprecated_items::Kept>(),
        schema::<deprecated_items::OldLevel>(),
    ];
    let expected: [Value; 3] = [
        json!({
            "type": "object",
            "deprecated": true,
            "properties": {
                "a": {"type": "boolean", "deprecated": true},
                "b": {"type": "boolean"}
            },
            "required": ["a", "b"]
        }),
        json!({"type": "boolean"}),
        json!({"type": "integer", "enum": [1, 2], "deprecated": true}),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_type_is_deprecated_by_the_attribute_alone() {
    #[derive(ToJsonSchema)]
    #[json_schema(deprecated)]
    #[expect(dead_code)]
    struct Old(bool);

    let expected: Value = json!({"type": "boolean", "deprecated": true});
    let actual: Value = schema::<Old>();
    assert_eq!(expected, actual);
}

// --- as a part of an object ---

#[derive(ToJsonSchema, Deserialize)]
#[json_schema(deprecated, example = {"a": true}, extend("x-part" = 1))]
#[expect(dead_code)]
struct Part {
    a: bool,
}

#[test]
fn a_flattened_type_keeps_extend_and_leaves_out_what_describes_the_whole() {
    #[derive(ToJsonSchema, Deserialize)]
    #[expect(dead_code)]
    struct Whole {
        #[serde(flatten)]
        part: Part,
        b: bool,
    }

    let text: String = schema::<Whole>().to_string();
    let expected: (bool, bool, bool) = (true, false, false);
    let actual: (bool, bool, bool) = (
        text.contains("x-part"),
        text.contains("deprecated"),
        text.contains("examples"),
    );
    assert_eq!(expected, actual, "{text}");
}

#[derive(ToJsonSchema, Deserialize)]
#[json_schema(deprecated, example = null, extend("x-unit" = 1))]
struct Marker;

#[derive(ToJsonSchema, Deserialize)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum Internal {
    Unit(Marker),
    Part(Part),
}

/// Each instance, whether serde reads it as an [`Internal`], and whether the schema accepts it.
#[test]
fn internally_tagged_payloads_with_keywords_accept_what_serde_reads() {
    let document: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings::default())
        .into_root_schema_for::<Internal>()
        .expect("generates");
    let instances: [Value; 5] = [
        json!({"t": "Unit"}),
        json!({"t": "Part", "a": true}),
        json!({"t": "Part"}),
        json!({"t": "Other"}),
        json!(null),
    ];
    let expected: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| serde_json::from_value::<Internal>(instance.clone()).is_ok())
        .collect();
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(document.schema(), instance).is_ok())
        .collect();
    assert_eq!(expected, actual, "{}", document.to_value());
}

// --- rename ---

#[derive(ToJsonSchema)]
#[json_schema(rename = "a/b c~")]
#[expect(dead_code)]
struct Renamed {
    a: bool,
}

#[derive(ToJsonSchema)]
#[json_schema(rename = "Paged")]
#[expect(dead_code)]
struct Page<T> {
    items: Vec<T>,
}

#[test]
fn rename_names_the_definition_and_its_escaped_refs() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        renamed: Renamed,
    }

    let expected: Value = json!({
        "$defs": {
            "a/b c~": {
                "type": "object",
                "properties": {"a": {"type": "boolean"}},
                "required": ["a"]
            }
        },
        "type": "object",
        "properties": {"renamed": {"$ref": "#/$defs/a~1b%20c~0"}},
        "required": ["renamed"]
    });
    let actual: Value = schema::<Holder>();
    assert_eq!(expected, actual);
}

#[test]
fn a_renamed_generic_type_keeps_its_arguments() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        a: Page<bool>,
        b: Page<Length>,
    }

    let expected: Vec<String> = vec![
        "Length".to_owned(),
        "Paged_for_Length".to_owned(),
        "Paged_for_bool".to_owned(),
    ];
    let actual: Vec<String> = schema::<Holder>()["$defs"]
        .as_object()
        .expect("definitions")
        .keys()
        .cloned()
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn two_types_with_one_name_keep_two_definitions() {
    #[derive(ToJsonSchema)]
    #[json_schema(rename = "Same")]
    struct First {}
    #[derive(ToJsonSchema)]
    #[json_schema(rename = "Same")]
    #[expect(dead_code)]
    struct Second(bool);
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        a: First,
        b: Second,
    }

    let expected: Value = json!({"Same0": {"type": "object"}, "Same1": {"type": "boolean"}});
    let actual: Value = schema::<Holder>()["$defs"].take();
    assert_eq!(expected, actual);
}

// --- inline ---

#[derive(ToJsonSchema, Deserialize)]
#[json_schema(inline)]
#[expect(dead_code)]
struct Point {
    x: bool,
}

#[test]
fn an_inline_type_is_written_where_it_is_used() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        a: Point,
        b: Length,
        c: Point,
    }

    let point: Value =
        json!({"type": "object", "properties": {"x": {"type": "boolean"}}, "required": ["x"]});
    let expected: Value = json!({
        "$defs": {
            "Length": {
                "type": "integer", "minimum": 0, "maximum": 255, "examples": [3], "x-unit": "cm"
            }
        },
        "type": "object",
        "properties": {"a": point, "b": {"$ref": "#/$defs/Length"}, "c": point},
        "required": ["a", "b", "c"]
    });
    let actual: Value = schema::<Holder>();
    assert_eq!(expected, actual);
}

#[test]
fn an_inline_type_that_holds_itself_keeps_a_definition() {
    #[derive(ToJsonSchema)]
    #[json_schema(inline)]
    #[expect(dead_code)]
    struct Node {
        next: Vec<Node>,
    }
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        node: Node,
    }

    let expected: Value = json!({
        "Node": {
            "type": "object",
            "properties": {"next": {"type": "array", "items": {"$ref": "#/$defs/Node"}}},
            "required": ["next"]
        }
    });
    let actual: Value = schema::<Holder>()["$defs"].take();
    assert_eq!(expected, actual);
}

#[test]
fn an_inline_payload_has_no_definition_in_an_internally_tagged_enum() {
    #[derive(ToJsonSchema, Deserialize)]
    #[serde(tag = "t")]
    #[expect(dead_code)]
    enum Shape {
        A(Point),
        B(Point),
    }

    let expected: Value = Value::Null;
    let actual: Value = schema::<Shape>()["$defs"].take();
    assert_eq!(expected, actual);
}

// --- untagged_enum_variant_titles ---

#[derive(ToJsonSchema, Deserialize)]
#[serde(untagged, rename_all = "snake_case")]
#[expect(dead_code)]
enum Untagged {
    AnInteger(u8),
    #[serde(rename = "text")]
    B(String),
    Titled(Titled),
    None,
}

#[derive(ToJsonSchema, Deserialize)]
#[json_schema(inline, title = "Its own")]
struct Titled {}

#[test]
fn untagged_variant_titles_are_the_serde_names() {
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
        .untagged_enum_variant_titles(true)
        .build();
    let expected: Value = json!({"anyOf": [
        {"title": "an_integer", "type": "integer", "minimum": 0, "maximum": 255},
        {"title": "text", "type": "string"},
        {"title": "Its own", "type": "object"},
        {"title": "none", "type": "null"}
    ]});
    let actual: Value = written::<Untagged>(settings);
    assert_eq!(expected, actual);
}

#[test]
fn untagged_variants_have_no_titles_by_default() {
    let expected: Value = json!({"anyOf": [
        {"type": "integer", "minimum": 0, "maximum": 255},
        {"type": "string"},
        {"title": "Its own", "type": "object"},
        {"type": "null"}
    ]});
    let actual: Value = schema::<Untagged>();
    assert_eq!(expected, actual);
}

// --- repr ---

#[derive(ToJsonSchema, Serialize_repr, Deserialize_repr, Debug, Clone, Copy, PartialEq)]
#[json_schema(repr)]
#[repr(i16)]
enum Level {
    Low = -2,
    Next,
    High = 0x10,
}

#[test]
fn repr_lists_the_discriminants() {
    let expected: Value = json!({"type": "integer", "enum": [-2, -1, 16]});
    let actual: Value = schema::<Level>();
    assert_eq!(expected, actual);
}

/// Every integer around the discriminants, and what is no integer: the schema accepts exactly
/// what `serde_repr` reads.
#[test]
fn repr_accepts_exactly_what_serde_repr_reads() {
    let document: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings::default())
        .into_root_schema_for::<Level>()
        .expect("generates");
    let instances: Vec<Value> = (-4..=20)
        .map(|integer: i32| json!(integer))
        .chain([json!("Low"), json!(null), json!([-2]), json!(100_000)])
        .collect();
    let expected: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| serde_json::from_value::<Level>(instance.clone()).is_ok())
        .collect();
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(document.schema(), instance).is_ok())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn repr_lists_exactly_what_serde_repr_writes() {
    let expected: Value =
        serde_json::to_value([Level::Low, Level::Next, Level::High]).expect("serializes");
    let actual: Value = schema::<Level>()["enum"].take();
    assert_eq!(expected, actual);
}

#[test]
fn repr_of_one_variant_is_a_const_and_reaches_the_64_bit_limits() {
    #[derive(ToJsonSchema)]
    #[json_schema(repr)]
    #[repr(u64)]
    enum One {
        Max = 18_446_744_073_709_551_615,
    }
    #[derive(ToJsonSchema)]
    #[json_schema(repr, title = "T", example = 0, extend("x-names" = ["Min", "Zero"]))]
    #[repr(i64)]
    enum Two {
        Min = -9_223_372_036_854_775_808,
        Zero = (0),
    }

    let expected: [Value; 2] = [
        json!({"type": "integer", "const": u64::MAX}),
        json!({
            "type": "integer", "enum": [i64::MIN, 0], "title": "T", "examples": [0],
            "x-names": ["Min", "Zero"]
        }),
    ];
    let actual: [Value; 2] = [schema::<One>(), schema::<Two>()];
    assert_eq!(expected, actual);
}

/// `examples` and `deprecated` are about the integer, not the object it is merged into.
#[test]
fn a_merged_repr_enum_keeps_extend_and_drops_examples_and_deprecated() {
    #[derive(ToJsonSchema, Deserialize_repr)]
    #[json_schema(repr, example = 1, deprecated, extend("x-a" = 1))]
    #[repr(u8)]
    enum L {
        A = 1,
        B,
    }
    #[derive(ToJsonSchema, Deserialize)]
    #[serde(tag = "t")]
    #[expect(dead_code, reason = "only the schema is read")]
    enum Root {
        A(L),
    }

    let expected: Value = json!([{"enum": [1, 2], "type": "integer", "x-a": 1}]);
    let actual: Value = schema::<Root>()["allOf"].take();
    assert_eq!(expected, actual);
}

const BASE: u8 = 4;

#[derive(ToJsonSchema)]
#[json_schema(repr)]
#[repr(u8)]
enum Computed {
    A = BASE * 2,
    B,
}

#[test]
fn repr_evaluates_a_discriminant_expression() {
    let expected: Value = json!({"type": "integer", "enum": [8, 9]});
    let actual: Value = schema::<Computed>();
    assert_eq!(expected, actual);
}

// --- serde stays as it is ---

/// The new keys change the schema only: serde reads and writes the type as before.
#[test]
fn the_keys_do_not_change_what_serde_does() {
    #[derive(ToJsonSchema, Serialize)]
    #[json_schema(rename = "Other", inline, example = 1, extend("x" = 1))]
    struct Plain {
        a: bool,
    }

    let expected: Value = json!({"a": true});
    let actual: Value = serde_json::to_value(Plain { a: true }).expect("serializes");
    assert_eq!(expected, actual);
}

// --- dialects and transforms of the document ---

#[test]
fn keywords_follow_the_dialect() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Holder {
        #[json_schema(example = 5)]
        width: Length,
    }

    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
        .dialect(TargetDialect::Draft07)
        .transform(RemoveRefSiblings)
        .build();

    let expected: Value = json!({"allOf": [{"$ref": "#/definitions/Length"}], "examples": [5]});
    let actual: Value = written::<Holder>(settings)["properties"]["width"].take();
    assert_eq!(expected, actual);
}
