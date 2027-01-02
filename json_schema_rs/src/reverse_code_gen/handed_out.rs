//! Which newer keywords a hand-written body holds because of a schema this generator made: a body
//! that names an older draft in `$schema` is read wholly in that draft, which would ignore them.

use super::dialect::ANNOTATIONS;
use super::{SchemaGenerator, Scope, SpecVersion, is_provisional_ref, upgrade};
use crate::json_schema::{Dialect, JsonSchema, embedded_spec_version, to_value_unchecked};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

/// The schemas the generator handed out in place, rather than as a `$ref` to a definition.
#[derive(Debug, Default)]
pub(super) struct HandedOut {
    pieces: Vec<Piece>,
    /// Where those made for the type now being built start.
    start: usize,
}

#[derive(Debug)]
enum Piece {
    /// The [`hash_of`] a keyword and its value.
    Keyword(u64),
    /// The named type of this [`super::ToJsonSchema::schema_id`], whose body the scope keeps.
    Named(String),
}

/// Where a hand-written body goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BodyOf {
    Root,
    Inlined,
}

fn hash_of(keyword: &str, value: &Value) -> u64 {
    let mut hasher: DefaultHasher = DefaultHasher::new();
    (keyword, value).hash(&mut hasher);
    hasher.finish()
}

/// Whether `key` is a keyword of another draft that `dialect` ignores, losing more than a note.
fn is_ignored(key: &str, dialect: Dialect) -> bool {
    Dialect::is_standard_keyword(key)
        && dialect.keyword(key).is_none()
        && !ANNOTATIONS.contains(&key)
        && !["$defs", "definitions"].contains(&key)
}

/// A value of the body still to be read.
struct Place<'v> {
    value: &'v Value,
    dialect: Dialect,
    /// The outermost ignored keyword around it.
    ignored: Option<&'v str>,
    /// Whether its keys are names, as those of `properties`.
    names: bool,
}

/// Calls `visit` with each schema object in `root`, read as `dialect`, and the outermost ignored
/// keyword around it, until it returns something.
fn find_in<'v, T>(
    root: &'v Value,
    dialect: Dialect,
    mut visit: impl FnMut(&'v Map<String, Value>, Dialect, Option<&'v str>) -> Option<T>,
) -> Option<T> {
    let mut stack: Vec<Place<'v>> = vec![Place {
        value: root,
        dialect,
        ignored: None,
        names: false,
    }];
    while let Some(place) = stack.pop() {
        match place.value {
            Value::Array(items) => {
                stack.extend(items.iter().map(|value: &Value| Place { value, ..place }));
            }
            Value::Object(names) if place.names => {
                stack.extend(names.values().map(|value: &Value| Place {
                    value,
                    names: false,
                    ..place
                }));
            }
            Value::Object(object) => {
                let dialect: Dialect = embedded_spec_version(object, place.dialect)
                    .map_or(place.dialect, Dialect::for_spec_version);
                if let Some(found) = visit(object, dialect, place.ignored) {
                    return Some(found);
                }
                for (key, value) in object {
                    let key: &str = key.as_str();
                    if ["const", "default", "enum", "examples"].contains(&key) {
                        continue;
                    }
                    stack.push(Place {
                        value,
                        dialect,
                        ignored: place
                            .ignored
                            .or_else(|| is_ignored(key, dialect).then_some(key)),
                        names: [
                            "$defs",
                            "definitions",
                            "dependencies",
                            "dependentSchemas",
                            "patternProperties",
                            "properties",
                        ]
                        .contains(&key),
                    });
                }
            }
            _ => {}
        }
    }
    None
}

impl SchemaGenerator {
    /// What `build` returns for a field's type: the schemas handed out before are not its own.
    #[inline]
    pub(super) fn handing_out<T>(&mut self, build: impl FnOnce(&mut Self) -> T) -> T {
        let outer: usize = self.handed_out.start;
        self.handed_out.start = self.handed_out.pieces.len();
        let result: T = build(self);
        self.handed_out.start = outer;
        result
    }

    /// [`SchemaGenerator::handing_out`] for the body of a named type, which keeps what it holds.
    pub(super) fn handing_out_named<T>(&mut self, build: impl FnOnce(&mut Self) -> T) -> T {
        let before: usize = self.handed_out.pieces.len();
        let result: T = self.handing_out(build);
        self.handed_out.pieces.truncate(before);
        result
    }

    /// Records that a schema handed out in place holds `keyword` with `value`.
    pub(super) fn hand_out(&mut self, keyword: &str, value: &Value) {
        let piece: Piece = Piece::Keyword(hash_of(keyword, value));
        self.handed_out.pieces.push(piece);
    }

    /// Records that the body of the named type `schema_id` is handed out in place.
    pub(super) fn hand_out_named(&mut self, schema_id: &str) {
        let piece: Piece = Piece::Named(schema_id.to_string());
        self.handed_out.pieces.push(piece);
    }

    /// Reports an [`super::ReverseCodeGenError::InvalidSchema`] when the draft that `body` names in
    /// `$schema` ignores a keyword of a schema this generator made: a `$ref` it still has to place,
    /// or a keyword and value it handed out. An ignored keyword written by hand is no error.
    pub(super) fn report_lost_pieces(&mut self, body: &JsonSchema, of: BodyOf) {
        let version: SpecVersion = match body
            .schema
            .as_deref()
            .and_then(SpecVersion::from_schema_uri)
        {
            // 2020-12 is the model's own draft.
            None | Some(SpecVersion::Draft202012) => return,
            Some(version) => version,
        };
        let dialect: Dialect = Dialect::for_spec_version(version);
        // A body that is no JSON is reported where it is converted.
        let Ok(value) = to_value_unchecked(body) else {
            return;
        };
        let handed_out: HashSet<u64> = self.ignored_pieces(dialect, of);
        let lost: Option<&str> = find_in(&value, dialect, |object, dialect, ignored| {
            let refers: bool = object
                .get("$ref")
                .and_then(Value::as_str)
                .is_some_and(is_provisional_ref);
            if ignored.is_some() && refers {
                return ignored;
            }
            object
                .iter()
                .find(|(key, value)| {
                    is_ignored(key, dialect) && handed_out.contains(&hash_of(key, value))
                })
                .map(|(key, _)| ignored.unwrap_or(key))
        });
        let Some(keyword) = lost else {
            return;
        };
        let fix: &str = match of {
            BodyOf::Root => "leave `$schema` off the body",
            BodyOf::Inlined => {
                "leave `$schema` off the body and return it without `inline_subschema`"
            }
        };
        let reason: String = format!(
            "`{keyword}` holds a schema this generator made, and {version}, which the body names in `$schema`, ignores that keyword; {fix}, because the settings choose the draft"
        );
        self.report_new_errors(vec![upgrade::invalid_schema(body, reason)]);
    }

    /// The [`hash_of`] each keyword `dialect` ignores in what was handed out for the body: on this
    /// generator for a root, while its type was being built for an inlined one.
    fn ignored_pieces(&self, dialect: Dialect, of: BodyOf) -> HashSet<u64> {
        let start: usize = match of {
            BodyOf::Root => 0,
            BodyOf::Inlined => self.handed_out.start,
        };
        let scope: &Scope = self.resource_scopes.last().unwrap_or(&self.document);
        let mut found: HashSet<u64> = HashSet::new();
        for piece in self.handed_out.pieces.iter().skip(start) {
            match piece {
                Piece::Keyword(hash) => {
                    found.insert(*hash);
                }
                Piece::Named(schema_id) => {
                    for body in scope
                        .inline_bodies
                        .iter()
                        .chain(&scope.flattened_bodies)
                        .filter_map(|bodies| bodies.get(schema_id))
                    {
                        let value: Value = to_value_unchecked(&body.schema).unwrap_or_default();
                        let _: Option<()> = find_in(&value, dialect, |object, dialect, _| {
                            found.extend(
                                object
                                    .iter()
                                    .filter(|(key, _)| is_ignored(key, dialect))
                                    .map(|(key, value)| hash_of(key, value)),
                            );
                            None
                        });
                    }
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::super::derive_support::SchemaRef;
    use super::super::{
        GeneratedSchemaResult, ReverseCodeGenError, ReverseCodeGenSettings, TargetDialect,
        ToJsonSchema,
    };
    use super::{BodyOf, JsonSchema, SchemaGenerator, Value};
    use crate::json_schema::Schema;
    use serde_json::json;
    use std::num::NonZeroI32;

    type Piece = fn(&mut SchemaGenerator) -> JsonSchema;

    const TUPLE: Piece = <(String, i32)>::json_schema_with;
    const NON_ZERO: Piece = NonZeroI32::json_schema_with;

    fn generator(target: TargetDialect) -> SchemaGenerator {
        SchemaGenerator::new(ReverseCodeGenSettings::builder().dialect(target).build())
    }

    fn schema(json: Value) -> JsonSchema {
        serde_json::from_value(json).expect("a schema")
    }

    /// A body in `draft` whose property `p` has the schema `p`.
    fn body_with(draft: TargetDialect, p: JsonSchema) -> JsonSchema {
        let mut body: JsonSchema = schema(json!({"$schema": draft.schema_uri()}));
        body.properties.insert("p".to_string(), Schema::from(p));
        body
    }

    /// The reason of each [`ReverseCodeGenError::InvalidSchema`] of `result`.
    fn reasons(result: GeneratedSchemaResult) -> Vec<String> {
        result
            .err()
            .into_iter()
            .flatten()
            .filter_map(|error: ReverseCodeGenError| match error {
                ReverseCodeGenError::InvalidSchema { reason, .. } => Some(reason),
                _ => None,
            })
            .collect()
    }

    /// Asserts that a body in each of `drafts`, written for that draft and for 2020-12, is refused
    /// for the `keyword` of `piece` in it.
    #[track_caller]
    fn assert_refused(of: BodyOf, piece: Piece, keyword: &str, drafts: &[(TargetDialect, &str)]) {
        let fix: &str = match of {
            BodyOf::Root => "leave `$schema` off the body",
            BodyOf::Inlined => {
                "leave `$schema` off the body and return it without `inline_subschema`"
            }
        };
        let mut expected: Vec<Vec<String>> = Vec::new();
        let mut actual: Vec<Vec<String>> = Vec::new();
        for (draft, name) in drafts {
            for target in [*draft, TargetDialect::Draft202012] {
                let mut generator: SchemaGenerator = generator(target);
                let p: JsonSchema = piece(&mut generator);
                let mut body: JsonSchema = body_with(*draft, p);
                if of == BodyOf::Inlined {
                    body = generator.inline_subschema(body);
                }
                expected.push(vec![format!(
                    "`{keyword}` holds a schema this generator made, and JSON Schema Draft {name}, which the body names in `$schema`, ignores that keyword; {fix}, because the settings choose the draft"
                )]);
                actual.push(reasons(generator.into_root_schema(body)));
            }
        }
        assert_eq!(expected, actual);
    }

    const BEFORE_2020_12: [(TargetDialect, &str); 8] = [
        (TargetDialect::Draft00, "0"),
        (TargetDialect::Draft01, "1"),
        (TargetDialect::Draft02, "2"),
        (TargetDialect::Draft03, "3"),
        (TargetDialect::Draft04, "4"),
        (TargetDialect::Draft06, "6"),
        (TargetDialect::Draft07, "7"),
        (TargetDialect::Draft201909, "2019-09"),
    ];

    #[test]
    fn a_root_body_in_an_older_draft_with_a_tuple_is_refused() {
        assert_refused(BodyOf::Root, TUPLE, "prefixItems", &BEFORE_2020_12);
    }

    #[test]
    fn an_inlined_body_in_an_older_draft_with_a_tuple_is_refused() {
        assert_refused(BodyOf::Inlined, TUPLE, "prefixItems", &BEFORE_2020_12);
    }

    #[test]
    fn a_root_body_with_a_non_zero_integer_is_refused() {
        assert_refused(BodyOf::Root, NON_ZERO, "not", &BEFORE_2020_12[..4]);
        assert_refused(BodyOf::Root, NON_ZERO, "const", &BEFORE_2020_12[4..5]);
    }

    #[test]
    fn an_inlined_body_with_a_non_zero_integer_is_refused() {
        assert_refused(BodyOf::Inlined, NON_ZERO, "not", &BEFORE_2020_12[..4]);
        assert_refused(BodyOf::Inlined, NON_ZERO, "const", &BEFORE_2020_12[4..5]);
    }

    /// A named type whose schema holds the keywords of [`ignored_by_hand`].
    fn other_type(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.named_subschema("Other", "Other", |generator: &mut SchemaGenerator| {
            let mut other: JsonSchema = JsonSchema::default();
            for (name, piece) in [("t", TUPLE), ("n", NON_ZERO)] {
                let piece: JsonSchema = piece(generator);
                other.properties.insert(name.to_string(), piece.into());
            }
            other
        })
    }

    /// A draft-4 body, all JSON, with keywords draft 4 ignores.
    fn ignored_by_hand() -> JsonSchema {
        let tuple: JsonSchema = TUPLE(&mut generator(TargetDialect::Draft202012));
        schema(json!({
            "$schema": TargetDialect::Draft04.schema_uri(),
            "type": "integer",
            "const": 0,
            "prefixItems": tuple.extensions["prefixItems"],
        }))
    }

    #[test]
    fn a_root_body_keeps_ignored_keywords_beside_types_with_the_same_ones() {
        let mut generator: SchemaGenerator = generator(TargetDialect::Draft202012);
        other_type(&mut generator);
        let mut actual: Value = generator
            .into_root_schema(ignored_by_hand())
            .expect("generated")
            .to_value();
        let definitions: Value = actual["$defs"].take();
        let expected: Value = json!({
            "$schema": TargetDialect::Draft202012.schema_uri(),
            "$defs": null,
            "type": "integer",
        });
        assert!(definitions["Other"]["properties"]["t"]["prefixItems"].is_array());
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_body_keeps_ignored_keywords_beside_fields_with_the_same_ones() {
        let mut generator: SchemaGenerator = generator(TargetDialect::Draft202012);
        let fields: [(&str, Piece); 4] = [
            ("a", TUPLE),
            ("b", NON_ZERO),
            ("c", other_type),
            ("d", |generator: &mut SchemaGenerator| {
                generator.inline_subschema(ignored_by_hand())
            }),
        ];
        let mut root: JsonSchema = JsonSchema::default();
        for (name, field) in fields {
            let field: JsonSchema = SchemaRef::Static(field).call(&mut generator);
            root.properties.insert(name.to_string(), field.into());
        }
        let expected: Value = json!({"type": "integer"});
        let actual: Value = generator
            .into_root_schema(root)
            .expect("generated")
            .to_value()["properties"]["d"]
            .take();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_named_type_written_in_place_is_refused() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(
            ReverseCodeGenSettings::builder()
                .inline_subschemas(true)
                .build(),
        );
        let other: JsonSchema = other_type(&mut generator);
        let body: JsonSchema = body_with(TargetDialect::Draft07, other);
        let expected: usize = 1;
        let actual: usize = reasons(generator.into_root_schema(body)).len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_body_with_a_result_or_a_bound_is_refused() {
        assert_refused(
            BodyOf::Root,
            <Result<i32, String>>::json_schema_with,
            "oneOf",
            &BEFORE_2020_12[..4],
        );
        assert_refused(
            BodyOf::Root,
            <std::ops::Bound<i32>>::json_schema_with,
            "const",
            &BEFORE_2020_12[4..5],
        );
    }

    /// Draft 7 has no `deprecated`, but ignoring it loses no check.
    #[test]
    fn a_named_type_written_in_place_may_lose_an_annotation() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(
            ReverseCodeGenSettings::builder()
                .inline_subschemas(true)
                .build(),
        );
        let old: JsonSchema = generator.named_subschema("Old", "Old", |_| {
            schema(json!({"type": "string", "deprecated": true}))
        });
        let body: JsonSchema = body_with(TargetDialect::Draft07, old);
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = reasons(generator.into_root_schema(body));
        assert_eq!(expected, actual);
    }

    /// Draft 3 has no `not`, but a property may have that name.
    #[test]
    fn a_reference_to_a_type_is_refused_only_in_an_ignored_keyword() {
        let refused = |body: fn(Value) -> Value| -> usize {
            let mut generator: SchemaGenerator = generator(TargetDialect::Draft202012);
            let other: JsonSchema = other_type(&mut generator);
            let mut body: Value = body(json!({"$ref": other.ref_}));
            body["$schema"] = json!(TargetDialect::Draft03.schema_uri());
            reasons(generator.into_root_schema(schema(body))).len()
        };
        let expected: [usize; 2] = [1, 0];
        let actual: [usize; 2] = [
            refused(|other: Value| json!({"not": other})),
            refused(|other: Value| json!({"properties": {"not": other}})),
        ];
        assert_eq!(expected, actual);
    }
}
