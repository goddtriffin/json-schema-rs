//! The most relevant error of a failed validation ([`best_match`]).

use super::{ValidationError, ValidationErrorKind};
use crate::json_pointer::JsonPointer;
use std::cmp::{Ordering, Reverse};

/// The one error of `errors` most likely to say what is wrong with the instance, for a CLI or an
/// API response that shows a single error; `None` when `errors` is empty.
///
/// `errors` is one validation's result: [`CompiledSchema::validate`](super::CompiledSchema::validate),
/// [`ValidateError::Instance`](super::ValidateError::Instance) or a generated type's
/// [`TypeValidationError::Invalid`](super::TypeValidationError::Invalid). Ranking a list cut
/// short by `max_errors` ranks only the errors in it. The pick depends on the errors alone, so the
/// same list always gives the same error, and it costs nothing until it is called.
///
/// 1. Among `errors`, the error nearest the instance's root wins: an error higher up means more
///    is wrong. At the same depth an `anyOf` / `oneOf` error loses to any other, and the first in
///    `errors` wins a tie.
/// 2. When that error is an `anyOf` or `oneOf` no branch matched, the pick moves into the
///    branch that came closest, ranked by, in order:
///    - the instance being the kind of value the branch describes: a branch fails that test when
///      it rejects the value's type, is the schema `false`, or has a tag failing on the value or
///      on one of its members (a `const` or a single-value `enum`, as in a discriminated union);
///    - the deepest error in the branch: the branch the instance got furthest into;
///    - the fewest errors in the branch.
///
///    The pick is then the branch's own best error, by these same rules. When two branches rank
///    equal, nothing singles one out and the `anyOf` / `oneOf` error itself is the pick.
///
/// ```
/// use json_schema_rs::{
///     CompiledSchema, JsonSchemaSettings, Registry, Schema, ValidationError, best_match,
/// };
/// use serde_json::json;
///
/// let settings: JsonSchemaSettings = JsonSchemaSettings::default();
/// let schema: Schema = Schema::new_from_serde_value(
///     &json!({"oneOf": [
///         {"properties": {"kind": {"const": "cat"}, "lives": {"maximum": 9}}},
///         {"properties": {"kind": {"const": "dog"}, "barks": {"type": "boolean"}}},
///     ]}),
///     &settings,
/// )
/// .unwrap();
/// let registry: Registry = Registry::new(&schema).unwrap();
/// let compiled: CompiledSchema = CompiledSchema::new(&registry).unwrap();
/// let errors: Vec<ValidationError> =
///     compiled.validate(&json!({"kind": "cat", "lives": 10})).unwrap_err();
/// let best: Option<String> = best_match(&errors).map(ToString::to_string);
/// assert_eq!(Some("/lives: value 10 is above maximum 9".to_string()), best);
/// ```
#[must_use]
pub fn best_match(errors: &[ValidationError]) -> Option<&ValidationError> {
    let mut best: &ValidationError = most_relevant(errors)?;
    // One step per nested `anyOf` / `oneOf`: bounded by the errors' own nesting.
    while let ValidationErrorKind::NoSubschemaMatched { causes, .. } = best.kind() {
        let Some(branch) = closest_branch(best, causes) else {
            break;
        };
        let Some(next) = most_relevant(branch) else {
            break;
        };
        best = next;
    }
    Some(best)
}

/// The error of `errors` nearest the instance's root, an `anyOf` / `oneOf` error losing a tie
/// with any other and the first winning the rest.
fn most_relevant(errors: &[ValidationError]) -> Option<&ValidationError> {
    let key = |error: &ValidationError| -> (Reverse<usize>, bool) {
        (
            Reverse(error.instance_location().len()),
            !matches!(
                error.kind(),
                ValidationErrorKind::NoSubschemaMatched { .. }
                    | ValidationErrorKind::MultipleSubschemasMatched { .. }
            ),
        )
    };
    let mut iter = errors.iter();
    let mut best: &ValidationError = iter.next()?;
    let mut best_key: (Reverse<usize>, bool) = key(best);
    for error in iter {
        let error_key: (Reverse<usize>, bool) = key(error);
        if error_key > best_key {
            best = error;
            best_key = error_key;
        }
    }
    Some(best)
}

/// The errors of the branch of the failed `anyOf` / `oneOf` `combinator` that came closest to
/// matching, from its `causes`; `None` when no branch ranks above every other.
fn closest_branch<'e>(
    combinator: &ValidationError,
    causes: &'e [ValidationError],
) -> Option<&'e [ValidationError]> {
    // A cause's keyword location continues the combinator's with its branch index, and the
    // causes come in branch order, so each branch is one run.
    let index_at: usize = combinator.keyword_location().len();
    let mut best: Option<(&'e [ValidationError], BranchRank)> = None;
    let mut tied: bool = false;
    let mut start: usize = 0;
    while start < causes.len() {
        let index: Option<&str> = causes[start].keyword_location().segment_at(index_at);
        let len: usize = causes[start..]
            .iter()
            .take_while(|cause| cause.keyword_location().segment_at(index_at) == index)
            .count();
        let branch: &'e [ValidationError] = &causes[start..start + len];
        start += len;
        let rank: BranchRank = BranchRank::of(branch, combinator.instance_location());
        match best.as_ref().map(|(_, best_rank)| rank.cmp(best_rank)) {
            None | Some(Ordering::Greater) => {
                best = Some((branch, rank));
                tied = false;
            }
            Some(Ordering::Equal) => tied = true,
            Some(Ordering::Less) => {}
        }
    }
    if tied {
        None
    } else {
        best.map(|(branch, _)| branch)
    }
}

/// How close one failed branch came to matching; greater is closer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct BranchRank {
    /// Whether the instance is the kind of value the branch describes.
    same_kind: bool,
    /// The deepest instance location among the branch's errors.
    depth: usize,
    /// The number of errors in the branch, fewer ranking higher.
    count: Reverse<usize>,
}

impl BranchRank {
    /// The rank of `branch`, the errors of one branch of a combinator evaluated at `at`.
    fn of(branch: &[ValidationError], at: &JsonPointer) -> BranchRank {
        BranchRank {
            same_kind: !branch.iter().any(|error| rejects_kind(error, at)),
            depth: branch
                .iter()
                .map(|error| error.instance_location().len())
                .max()
                .unwrap_or(0),
            count: Reverse(branch.len()),
        }
    }
}

/// Whether `error`, in a branch of a combinator evaluated at `at`, says the instance is not the
/// kind of value the branch describes: the value's type rejected, the schema `false`, or a tag
/// (a `const` or a single-value `enum`) failing on the value or on one of its members.
fn rejects_kind(error: &ValidationError, at: &JsonPointer) -> bool {
    let location: &JsonPointer = error.instance_location();
    match error.kind() {
        ValidationErrorKind::ExpectedObject { .. }
        | ValidationErrorKind::ExpectedString { .. }
        | ValidationErrorKind::ExpectedInteger { .. }
        | ValidationErrorKind::ExpectedNumber { .. }
        | ValidationErrorKind::ExpectedArray { .. }
        | ValidationErrorKind::ExpectedBoolean { .. }
        | ValidationErrorKind::ExpectedNull { .. }
        | ValidationErrorKind::ExpectedType { .. }
        | ValidationErrorKind::FalseSchema => location == at,
        ValidationErrorKind::NotInEnum { allowed, .. } if allowed.len() != 1 => false,
        ValidationErrorKind::NotConst { .. } | ValidationErrorKind::NotInEnum { .. } => {
            location == at
                || (location.len() == at.len() + 1
                    && location.segments().take(at.len()).eq(at.segments()))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::best_match;
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{JsonSchemaSettings, Schema, SpecVersion};
    use crate::validator::{
        CompiledSchema, Registry, ValidationError, ValidationErrorKind, validate_usable,
    };
    use serde_json::{Value, json};

    /// The best match of validating `instance` against `schema` (Draft 2020-12 unless it says
    /// otherwise), as its keyword location and its display.
    fn best_in(schema: &Value, instance: &Value, version: SpecVersion) -> Option<String> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(version)
            .build();
        let schema: Schema = Schema::new_from_serde_value(schema, &settings).expect("schema");
        let errors: Vec<ValidationError> =
            validate_usable(&schema, instance).err().unwrap_or_default();
        described(best_match(&errors))
    }

    fn best(schema: &Value, instance: &Value) -> Option<String> {
        best_in(schema, instance, SpecVersion::Draft202012)
    }

    fn described(error: Option<&ValidationError>) -> Option<String> {
        error.map(|error| format!("{} {}", error.keyword_location(), error))
    }

    fn ptr(pointer: &str) -> JsonPointer {
        JsonPointer::try_from(pointer).expect("valid JSON Pointer")
    }

    fn missing(path: &str, keyword_location: &str, property: &str) -> ValidationError {
        ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: property.to_string(),
            },
            ptr(path),
            ptr(keyword_location),
        )
    }

    fn not_string(path: &str, keyword_location: &str) -> ValidationError {
        ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            ptr(path),
            ptr(keyword_location),
        )
    }

    fn no_match(
        path: &str,
        keyword_location: &str,
        causes: Vec<ValidationError>,
    ) -> ValidationError {
        ValidationError::new(
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 2,
                causes,
            },
            ptr(path),
            ptr(keyword_location),
        )
    }

    // --- The list ---

    #[test]
    fn best_match_of_no_errors_is_none() {
        let errors: Vec<ValidationError> = Vec::new();
        let expected: Option<&ValidationError> = None;
        let actual: Option<&ValidationError> = best_match(&errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_of_valid_instance_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = best(&json!({"type": "string"}), &json!("a"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_of_one_error_is_that_error() {
        let expected: Option<String> = Some("/type root: expected string, got number".to_string());
        let actual: Option<String> = best(&json!({"type": "string"}), &json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_error_nearer_root() {
        let expected: Option<String> =
            Some("/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best(
            &json!({"properties": {"b": {"type": "string"}}, "required": ["a"]}),
            &json!({"b": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_error_nearer_root_when_it_comes_last() {
        let errors: Vec<ValidationError> = vec![
            not_string("/b", "/properties/b/type"),
            missing("", "/required", "a"),
        ];
        let expected: Option<&ValidationError> = Some(&errors[1]);
        let actual: Option<&ValidationError> = best_match(&errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_error_nearer_root_when_it_comes_first() {
        let errors: Vec<ValidationError> = vec![
            missing("", "/required", "a"),
            not_string("/b", "/properties/b/type"),
        ];
        let expected: Option<&ValidationError> = Some(&errors[0]);
        let actual: Option<&ValidationError> = best_match(&errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_takes_first_of_equally_relevant_errors() {
        let errors: Vec<ValidationError> =
            vec![missing("", "/required", "a"), missing("", "/required", "b")];
        let expected: Option<&ValidationError> = Some(&errors[0]);
        let actual: Option<&ValidationError> = best_match(&errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_other_keyword_over_combinator_at_same_depth() {
        let expected: Option<String> =
            Some("/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [{"type": "string"}, {"type": "number"}], "required": ["a"]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_other_keyword_over_combinator_listed_first() {
        let errors: Vec<ValidationError> = vec![
            no_match("", "/anyOf", vec![not_string("", "/anyOf/0/type")]),
            missing("", "/required", "a"),
        ];
        let expected: Option<&ValidationError> = Some(&errors[1]);
        let actual: Option<&ValidationError> = best_match(&errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_combinator_nearer_root_over_deeper_error() {
        let expected: Option<String> =
            Some("/anyOf/1/required root: missing required property \"c\"".to_string());
        let actual: Option<String> = best(
            &json!({
                "properties": {"b": {"type": "string"}},
                "anyOf": [{"type": "array"}, {"required": ["c"]}]
            }),
            &json!({"b": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_prefers_other_keyword_over_one_of_matching_twice() {
        let expected: Option<String> =
            Some("/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best(
            &json!({"oneOf": [{"type": "object"}, {"minProperties": 0}], "required": ["a"]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_keeps_one_of_matching_twice_alone() {
        let expected: Option<String> = Some(
            "/oneOf root: instance matches 2 of the 2 oneOf subschema(s), exactly one required"
                .to_string(),
        );
        let actual: Option<String> = best(
            &json!({"oneOf": [{"type": "object"}, {"minProperties": 0}]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_keeps_depth_guard_error() {
        let schema: Schema = Schema::new_from_serde_value(
            &json!({"items": {"$ref": "#"}}),
            &JsonSchemaSettings::default(),
        )
        .expect("schema");
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        let compiled: CompiledSchema = CompiledSchema::builder()
            .max_depth(Some(4))
            .build(&registry)
            .expect("compile");
        let errors: Vec<ValidationError> = compiled.validate(&json!([[[[[]]]]])).unwrap_err();
        let expected: Option<String> =
            Some("/items/$ref/items/$ref /0/0: evaluation nested deeper than 4 levels".to_string());
        let actual: Option<String> = described(best_match(&errors));
        assert_eq!(expected, actual);
    }

    // --- Branches ---

    #[test]
    fn best_match_keeps_combinator_when_every_branch_rejects_the_type() {
        let expected: Option<String> =
            Some("/anyOf root: instance does not match any of the 2 subschema(s)".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [{"type": "string"}, {"type": "number"}]}),
            &json!(true),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_of_the_instance_type() {
        let expected: Option<String> =
            Some("/oneOf/1/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best(
            &json!({"oneOf": [{"type": "string"}, {"type": "object", "required": ["a"]}]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_of_the_instance_type_from_a_type_list() {
        let expected: Option<String> =
            Some("/anyOf/0/minLength root: string has 1 code points, minLength is 3".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"type": ["string", "null"], "minLength": 3},
                {"type": ["array", "boolean"]}
            ]}),
            &json!("a"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_false_branch() {
        let expected: Option<String> =
            Some("/anyOf/1/minimum root: value 3 is below minimum 5".to_string());
        let actual: Option<String> = best(&json!({"anyOf": [false, {"minimum": 5}]}), &json!(3));
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_branch_whose_tag_differs() {
        let expected: Option<String> =
            Some("/oneOf/0/required root: missing required property \"lives\"".to_string());
        let actual: Option<String> = best(
            &json!({"oneOf": [
                {"properties": {"kind": {"const": "cat"}}, "required": ["lives"]},
                {"properties": {"kind": {"const": "dog"}}, "required": ["barks"]}
            ]}),
            &json!({"kind": "cat"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_branch_whose_const_differs() {
        let expected: Option<String> =
            Some("/anyOf/1/minimum root: value 3 is below minimum 5".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [{"const": 1}, {"type": "integer", "minimum": 5}]}),
            &json!(3),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_counts_deeper_const_as_ordinary_error() {
        // A `const` two levels below the combinator is a value constraint, not a tag: the
        // branch with the deepest error wins.
        let expected: Option<String> = Some(
            "/anyOf/0/properties/a/properties/b/const /a/b: value 2 does not match const (expected: 1)"
                .to_string(),
        );
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"properties": {"a": {"properties": {"b": {"const": 1}}}}},
                {"required": ["z"]}
            ]}),
            &json!({"a": {"b": 2}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_branch_whose_single_value_enum_tag_differs() {
        let expected: Option<String> =
            Some("/oneOf/0/required root: missing required property \"lives\"".to_string());
        let actual: Option<String> = best(
            &json!({"oneOf": [
                {"properties": {"kind": {"enum": ["cat"]}}, "required": ["lives"]},
                {"properties": {"kind": {"enum": ["dog"]}}, "required": ["barks"]}
            ]}),
            &json!({"kind": "cat"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_branch_whose_single_value_enum_differs() {
        let expected: Option<String> =
            Some("/anyOf/1/minimum root: value 3 is below minimum 5".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [{"enum": [1]}, {"type": "integer", "minimum": 5}]}),
            &json!(3),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_counts_multi_value_enum_as_ordinary_error() {
        // The opposite of a single-value `enum`: an `enum` of several values constrains the
        // member, so the branch with the deepest error wins.
        let expected: Option<String> = Some(
            "/oneOf/0/properties/kind/enum /kind: value \"dog\" not in enum (allowed: \"cat\", \"lion\")"
                .to_string(),
        );
        let actual: Option<String> = best(
            &json!({"oneOf": [
                {"properties": {"kind": {"enum": ["cat", "lion"]}}},
                {"required": ["z"]}
            ]}),
            &json!({"kind": "dog"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_single_value_enum_member_that_differs() {
        // The single-value counterpart of the case above: the `enum` is a tag, so its branch
        // is the wrong one however deep the error.
        let expected: Option<String> =
            Some("/oneOf/1/required root: missing required property \"z\"".to_string());
        let actual: Option<String> = best(
            &json!({"oneOf": [
                {"properties": {"kind": {"enum": ["cat"]}}},
                {"required": ["z"]}
            ]}),
            &json!({"kind": "dog"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_counts_deeper_single_value_enum_as_ordinary_error() {
        let expected: Option<String> = Some(
            "/anyOf/0/properties/a/properties/b/enum /a/b: value 2 not in enum (allowed: 1)"
                .to_string(),
        );
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"properties": {"a": {"properties": {"b": {"enum": [1]}}}}},
                {"required": ["z"]}
            ]}),
            &json!({"a": {"b": 2}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_with_deepest_error() {
        let expected: Option<String> =
            Some("/anyOf/0/properties/a/type /a: expected string, got number".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"type": "object", "properties": {"a": {"type": "string"}}},
                {"type": "object", "required": ["b"]}
            ]}),
            &json!({"a": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_with_deepest_error_listed_last() {
        let expected: Option<String> =
            Some("/anyOf/1/properties/a/type /a: expected string, got number".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"type": "object", "required": ["b"]},
                {"type": "object", "properties": {"a": {"type": "string"}}}
            ]}),
            &json!({"a": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_with_fewest_errors() {
        let expected: Option<String> =
            Some("/anyOf/1/required root: missing required property \"c\"".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [{"required": ["a", "b"]}, {"required": ["c"]}]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_keeps_combinator_when_branches_tie() {
        let expected: Option<String> =
            Some("/anyOf root: instance does not match any of the 2 subschema(s)".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [{"required": ["a"]}, {"required": ["b"]}]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_keeps_combinator_without_causes() {
        let errors: Vec<ValidationError> = vec![no_match("", "/anyOf", Vec::new())];
        let expected: Option<&ValidationError> = Some(&errors[0]);
        let actual: Option<&ValidationError> = best_match(&errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_takes_error_nearest_root_inside_branch() {
        let expected: Option<String> =
            Some("/oneOf/1/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best(
            &json!({"oneOf": [
                {"type": "array"},
                {"type": "object", "properties": {"b": {"type": "string"}}, "required": ["a"]}
            ]}),
            &json!({"b": 1}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_nested_combinators() {
        let expected: Option<String> =
            Some("/anyOf/1/oneOf/0/required root: missing required property \"x\"".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"type": "string"},
                {"oneOf": [
                    {"type": "object", "required": ["x"]},
                    {"type": "array"}
                ]}
            ]}),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_combinator_below_the_root() {
        let expected: Option<String> =
            Some("/properties/v/oneOf/1/required /v: missing required property \"a\"".to_string());
        let actual: Option<String> = best(
            &json!({"properties": {"v": {"oneOf": [
                {"type": "string"},
                {"type": "object", "required": ["a"]}
            ]}}}),
            &json!({"v": {}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_judges_branch_type_at_the_combinator_value() {
        // The type error at `/a` is below the combinator's value, so it is not a type mismatch of
        // its branch, which wins by depth.
        let expected: Option<String> =
            Some("/anyOf/0/properties/a/type /a: expected string, got number".to_string());
        let actual: Option<String> = best(
            &json!({"anyOf": [
                {"properties": {"a": {"type": "string"}}},
                {"required": ["b"]}
            ]}),
            &json!({"a": 1}),
        );
        assert_eq!(expected, actual);
    }

    // --- References and drafts ---

    #[test]
    fn best_match_enters_branch_through_defs_ref() {
        let expected: Option<String> =
            Some("/oneOf/1/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best(
            &json!({
                "oneOf": [{"$ref": "#/$defs/text"}, {"$ref": "#/$defs/person"}],
                "$defs": {
                    "text": {"type": "string"},
                    "person": {"type": "object", "required": ["name"]}
                }
            }),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_through_definitions_ref_in_draft_7() {
        let expected: Option<String> =
            Some("/oneOf/1/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best_in(
            &json!({
                "oneOf": [{"$ref": "#/definitions/text"}, {"$ref": "#/definitions/person"}],
                "definitions": {
                    "text": {"type": "string"},
                    "person": {"type": "object", "required": ["name"]}
                }
            }),
            &json!({}),
            SpecVersion::Draft07,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_through_definitions_ref_in_draft_4() {
        let expected: Option<String> =
            Some("/anyOf/0/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best_in(
            &json!({
                "anyOf": [{"$ref": "#/definitions/person"}, {"type": "string"}],
                "definitions": {"person": {"type": "object", "required": ["name"]}}
            }),
            &json!({}),
            SpecVersion::Draft04,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_single_value_enum_tag_through_definitions_ref_in_draft_4() {
        // OpenAPI 3.0's discriminated unions: draft 4 has no `const`, so the tag is a
        // single-value `enum`.
        let expected: Option<String> =
            Some("/oneOf/0/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best_in(
            &json!({
                "oneOf": [{"$ref": "#/definitions/cat"}, {"$ref": "#/definitions/dog"}],
                "definitions": {
                    "cat": {
                        "properties": {"kind": {"enum": ["cat"]}, "lives": {"maximum": 9}},
                        "required": ["name"]
                    },
                    "dog": {
                        "properties": {"kind": {"enum": ["dog"]}, "barks": {"type": "boolean"}},
                        "required": ["barks"]
                    }
                }
            }),
            &json!({"kind": "cat", "lives": 10}),
            SpecVersion::Draft04,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_passes_over_single_value_enum_tag_through_defs_ref() {
        let expected: Option<String> =
            Some("/oneOf/1/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best(
            &json!({
                "oneOf": [{"$ref": "#/$defs/cat"}, {"$ref": "#/$defs/dog"}],
                "$defs": {
                    "cat": {
                        "properties": {"kind": {"enum": ["cat"]}, "lives": {"maximum": 9}},
                        "required": ["lives"]
                    },
                    "dog": {
                        "properties": {"kind": {"enum": ["dog"]}, "barks": {"type": "boolean"}},
                        "required": ["name"]
                    }
                }
            }),
            &json!({"kind": "dog", "barks": "loud"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_in_nested_id_resource() {
        let expected: Option<String> =
            Some("/anyOf/1/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best(
            &json!({
                "$id": "https://example.com/root",
                "anyOf": [{"type": "string"}, {"$ref": "person"}],
                "$defs": {
                    "person": {
                        "$id": "https://example.com/person",
                        "type": "object",
                        "required": ["name"]
                    }
                }
            }),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_through_anchor_ref() {
        let expected: Option<String> =
            Some("/anyOf/1/$ref/required root: missing required property \"name\"".to_string());
        let actual: Option<String> = best(
            &json!({
                "anyOf": [{"type": "string"}, {"$ref": "#person"}],
                "$defs": {"person": {"$anchor": "person", "type": "object", "required": ["name"]}}
            }),
            &json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_in_draft_2019_09() {
        let expected: Option<String> =
            Some("/oneOf/1/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best_in(
            &json!({"oneOf": [{"type": "string"}, {"type": "object", "required": ["a"]}]}),
            &json!({}),
            SpecVersion::Draft201909,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_enters_branch_in_draft_6() {
        let expected: Option<String> =
            Some("/oneOf/1/required root: missing required property \"a\"".to_string());
        let actual: Option<String> = best_in(
            &json!({"oneOf": [{"type": "string"}, {"type": "object", "required": ["a"]}]}),
            &json!({}),
            SpecVersion::Draft06,
        );
        assert_eq!(expected, actual);
    }
}
