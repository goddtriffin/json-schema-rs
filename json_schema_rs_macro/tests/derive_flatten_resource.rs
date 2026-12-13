//! Integration test: `#[serde(flatten)]` of a schema that reaches a schema resource (a derived
//! type with `#[json_schema(id = ...)]`) whose body rejects keys it does not name. serde never
//! hands the flattened field the parent's own keys, so the schema accepts them there through a
//! copy of the resource body (its twin); the resource is unchanged where it is used as a value.
//! The agreement tests run the same instances through serde and through the derived schema, on
//! each dialect that can write the closed parent.

use json_schema_rs::{JsonSchema, ReverseCodeGenSettings, SchemaGenerator, TargetDialect};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// The dialects that write a closed derived parent with a flattened field
/// (`unevaluatedProperties`).
const DIALECTS: [TargetDialect; 2] = [TargetDialect::Draft202012, TargetDialect::Draft201909];

/// The schema of `T` on `dialect`, as JSON.
fn written<T: json_schema_rs::ToJsonSchema>(dialect: TargetDialect) -> Value {
    let schema = SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(dialect),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema");
    serde_json::to_value(&schema).expect("serialize")
}

/// Whether the schema of `T` on `dialect` accepts each instance.
fn schema_accepts<T: json_schema_rs::ToJsonSchema>(
    dialect: TargetDialect,
    instances: &[Value],
) -> Vec<bool> {
    let schema: JsonSchema = serde_json::from_value(written::<T>(dialect)).expect("schema");
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(&schema, instance).is_ok())
        .collect()
}

/// Whether serde deserializes `T` from each instance.
fn serde_accepts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect()
}

/// The `$defs` keys of the flattened twins (named `...Flattened`) in `schema` that no `$ref` in
/// it names.
fn unreferenced_twins(schema: &Value) -> Vec<String> {
    let text: String = schema.to_string();
    schema
        .get("$defs")
        .and_then(Value::as_object)
        .map_or_else(Vec::new, |definitions| {
            definitions
                .keys()
                .filter(|name| name.ends_with("Flattened"))
                .filter(|name| !text.contains(&format!("\"#/$defs/{name}\"")))
                .cloned()
                .collect()
        })
}

/// Asserts that serde and the schema of `T` agree on every instance, on every dialect, and that
/// the schema holds no unreferenced twin.
fn assert_agrees<T: json_schema_rs::ToJsonSchema + for<'de> Deserialize<'de>>(instances: &[Value]) {
    let expected: Vec<bool> = serde_accepts::<T>(instances);
    for dialect in DIALECTS {
        let actual: Vec<bool> = schema_accepts::<T>(dialect, instances);
        assert_eq!(expected, actual, "{dialect:?}: {}", written::<T>(dialect));
        let expected_unreferenced: Vec<String> = Vec::new();
        let actual_unreferenced: Vec<String> = unreferenced_twins(&written::<T>(dialect));
        assert_eq!(expected_unreferenced, actual_unreferenced, "{dialect:?}");
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[json_schema(id = "https://example.com/r")]
#[expect(dead_code)]
struct Resource {
    a: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedResource {
    V(Resource),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensUntaggedResource {
    name: String,
    #[serde(flatten)]
    e: UntaggedResource,
}

#[test]
fn flatten_of_an_enum_over_a_closed_resource_accepts_the_parent_keys() {
    assert_agrees::<FlattensUntaggedResource>(&[
        json!({"name": "n", "a": "s"}),
        json!({"name": "n"}),
        json!({"a": "s"}),
        json!({"name": "n", "a": "s", "z": 1}),
        json!({"name": "n", "a": 1}),
    ]);
}

#[test]
fn flatten_of_an_enum_over_a_closed_resource_points_at_its_twin() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "allOf": [{"anyOf": [{"$ref": "#/$defs/ResourceFlattened"}]}],
        "$defs": {
            "ResourceFlattened": {
                "type": "object",
                "properties": {"a": {"type": "string"}, "name": true},
                "additionalProperties": false,
                "required": ["a"]
            }
        }
    });
    let actual: Value = written::<FlattensUntaggedResource>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensResource {
    name: String,
    #[serde(flatten)]
    r: Resource,
}

#[test]
fn flatten_of_a_closed_resource_accepts_the_parent_keys() {
    assert_agrees::<FlattensResource>(&[
        json!({"name": "n", "a": "s"}),
        json!({"name": "n"}),
        json!({"name": "n", "a": 1}),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ResourceAlias(Resource);

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedAlias {
    V(ResourceAlias),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAliasChain {
    name: String,
    #[serde(flatten)]
    e: UntaggedAlias,
}

#[test]
fn flatten_through_an_alias_chain_to_a_closed_resource_accepts_the_parent_keys() {
    assert_agrees::<FlattensAliasChain>(&[
        json!({"name": "n", "a": "s"}),
        json!({"name": "n"}),
        json!({"name": "n", "a": "s", "z": 1}),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct Leaf {
    b: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedLeaf {
    V(Leaf),
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/r2")]
#[expect(dead_code)]
struct NestingResource {
    r: u8,
    #[serde(flatten)]
    x: UntaggedLeaf,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedNestingResource {
    V(NestingResource),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensNestingResource {
    name: String,
    #[serde(flatten)]
    e: UntaggedNestingResource,
}

#[test]
fn flatten_of_a_resource_flattening_a_closed_definition_accepts_the_parent_keys() {
    assert_agrees::<FlattensNestingResource>(&[
        json!({"name": "n", "r": 1, "b": "s"}),
        json!({"name": "n", "r": 1}),
        json!({"name": "n", "b": "s"}),
        json!({"name": "n", "r": 1, "b": "s", "z": 0}),
        json!({"name": "n", "r": 300, "b": "s"}),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UsesNestingResource {
    name: String,
    value: NestingResource,
    #[serde(flatten)]
    e: UntaggedNestingResource,
}

#[test]
fn a_resource_used_as_a_value_beside_its_flattened_twin_stays_closed() {
    assert_agrees::<UsesNestingResource>(&[
        json!({"name": "n", "value": {"r": 1, "b": "s"}, "r": 1, "b": "s"}),
        json!({"name": "n", "value": {"r": 1, "b": "s", "name": "n"}, "r": 1, "b": "s"}),
        json!({"name": "n", "value": {"r": 1, "b": "s", "z": 0}, "r": 1, "b": "s"}),
        json!({"name": "n", "value": {"r": 1}, "r": 1, "b": "s"}),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct LeafAlias(Leaf);

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedLeafAlias {
    V(LeafAlias),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensLeafAlias {
    name: String,
    #[serde(flatten)]
    e: UntaggedLeafAlias,
}

#[test]
fn flatten_through_an_alias_to_a_closed_definition_accepts_the_parent_keys() {
    assert_agrees::<FlattensLeafAlias>(&[
        json!({"name": "n", "b": "s"}),
        json!({"name": "n"}),
        json!({"name": "n", "b": "s", "z": 1}),
        json!({"name": "n", "b": 1}),
    ]);
}

/// The twins of the alias and of `Leaf` stand where the alias was, so nothing refers to the
/// alias or to `Leaf` itself, and neither is written.
#[test]
fn flatten_through_an_alias_to_a_closed_definition_writes_only_its_twin() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "allOf": [{"anyOf": [{"$ref": "#/$defs/LeafAliasFlattened"}]}],
        "$defs": {
            "LeafAliasFlattened": {"$ref": "#/$defs/LeafFlattened"},
            "LeafFlattened": {
                "type": "object",
                "properties": {"b": {"type": "string"}, "name": true},
                "additionalProperties": false,
                "required": ["b"]
            }
        }
    });
    let actual: Value = written::<FlattensLeafAlias>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}
