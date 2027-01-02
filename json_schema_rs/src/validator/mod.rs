//! JSON Schema validation: schema + instance → validation result with all errors.
//!
//! A schema is compiled once into a [`CompiledSchema`] (an arena of nodes with every `$ref`
//! resolved and every regular expression compiled), which then validates any number of
//! instances. [`validate`] builds the registry, compiles and validates in one call.

mod best_match;
mod compiled;
pub(crate) mod content;
pub(crate) mod ecma_regex;
#[cfg(feature = "codegen")]
mod equivalence;
mod error;
mod eval;
pub(crate) mod format;
mod generated;
mod instance;
mod instance_text;
#[cfg(feature = "linear-regex")]
mod linear_regex;
mod member_summary;
mod messages;
mod mutate;
mod name_index;
mod outer_scope;
mod output;
mod packed;
mod plan;
mod recursion;
mod simple_pattern;
#[cfg(test)]
mod tests_error_limit;
#[cfg(test)]
mod tests_errors;
#[cfg(test)]
mod tests_instance;
#[cfg(test)]
mod tests_keywords;
#[cfg(test)]
mod tests_mutate;
#[cfg(test)]
mod tests_plan;
mod value_ref;

pub use best_match::best_match;
#[cfg(all(test, feature = "codegen"))]
pub(crate) use compiled::COMPILED_NODES;
#[cfg(feature = "linear-regex")]
pub use compiled::RegexEngine;
pub use compiled::{
    CompileError, CompileErrors, CompiledSchema, CompiledSchemaBuilder, CustomKeyword,
};
#[cfg(feature = "codegen")]
pub(crate) use compiled::{CompiledEntries, NodeId, Reading};
#[cfg(feature = "codegen")]
pub(crate) use equivalence::validation_classes;
pub use error::{
    MaskedValidationError, MaskedValidationErrorKind, SchemaError, ValidateError, ValidationError,
    ValidationErrorKind, ValidationErrorParts, ValidationResult,
};
pub use eval::ErrorIter;
pub use generated::{
    EmbeddedDocument, EmbeddedDocumentError, EmbeddedDocumentKind, EmbeddedSchemaError,
    NewtypeValue, TypeValidationError, TypeValidators, UnionMatch, UnionVariants,
};
pub(crate) use instance::{DISPLAY_LIMIT, push_display_value};
pub use instance::{Instance, InstanceObject, InstanceRef};
pub use instance_text::{
    InstanceParseError, InstanceSettings, InstanceSettingsBuilder, instance_value_from_slice,
    instance_value_from_str,
};
pub(crate) use member_summary::{MemberSummaries, MemberSummary};
pub use messages::{ErrorMessages, ErrorMessagesError, ErrorMessagesErrors, WithMessages};
#[cfg(feature = "codegen")]
pub(crate) use mutate::Mutations;
pub use mutate::{CoerceTypes, RemoveAdditional};
pub(crate) use name_index::name_slot;
pub use output::{Annotation, BasicOutput, FlagOutput, Output, OutputFormat, OutputUnit};

use crate::json_schema::{Registry, SchemaRef};

/// Validates a JSON instance against a schema in one call. Collects **all** validation errors
/// (no fail-fast).
///
/// The schema is a schema object (`&JsonSchema`) or a whole document that may be a boolean
/// schema (`&Schema`): `true` accepts every instance and `false` none. Boolean schemas are
/// honoured at every subschema position too. Type-specific keywords (`required`, `minLength`,
/// `items`, `minimum`, ...) apply to instances of their kind whether or not `type` is present.
///
/// `$ref` is resolved through a [`Registry`] built for this call with the defaults of
/// [`Registry::new`] (in-document references, `$id` / `$anchor` resources, the embedded
/// standard metaschemas; no retrieval), and the schema is compiled for this call. To validate
/// many instances, or to let `$ref` reach other documents, build the registry and the
/// [`CompiledSchema`] once and call [`CompiledSchema::validate`].
///
/// # Errors
///
/// - [`ValidateError::Schema`] when the schema cannot be used, whatever the instance: its
///   registry could not be built ([`SchemaError::Registry`]: a `$ref` that does not resolve, a
///   duplicate `$id`, ...) or it did not compile ([`SchemaError::Compile`]: a `pattern` that is
///   not a valid regular expression, ...). Every problem is listed.
/// - [`ValidateError::Instance`] when the instance does not conform to the schema, with one
///   [`ValidationError`] per failure.
///
/// # Example
///
/// ```
/// use json_schema_rs::{Schema, SchemaError, ValidateError, validate};
/// use serde_json::json;
///
/// let schema: Schema =
///     Schema::try_from(r#"{"type":"object","properties":{"name":{"type":"string"}}}"#).unwrap();
/// assert!(validate(&schema, &json!({"name": "Alice"})).is_ok());
///
/// // The instance does not conform: one error per problem.
/// match validate(&schema, &json!({"name": 1})) {
///     Err(ValidateError::Instance(errors)) => {
///         assert_eq!("/name: expected string, got number", errors[0].to_string());
///     }
///     other => panic!("expected instance errors, got {other:?}"),
/// }
///
/// // The schema cannot be used: its `$ref` does not resolve.
/// let broken: Schema = Schema::try_from(r##"{"$ref":"#/$defs/missing"}"##).unwrap();
/// assert!(matches!(
///     validate(&broken, &json!(1)),
///     Err(ValidateError::Schema(SchemaError::Registry(_)))
/// ));
/// ```
pub fn validate<'a>(
    schema: impl Into<SchemaRef<'a>>,
    instance: &serde_json::Value,
) -> Result<(), ValidateError> {
    let registry: Registry<'a> = Registry::new(schema).map_err(SchemaError::Registry)?;
    let compiled: CompiledSchema = CompiledSchema::new(&registry).map_err(SchemaError::Compile)?;
    compiled.validate(instance).map_err(ValidateError::Instance)
}

/// [`validate`] for a schema the test knows is usable: the instance errors alone, panicking when
/// the schema cannot be used.
#[cfg(test)]
pub(crate) fn validate_usable<'a>(
    schema: impl Into<SchemaRef<'a>>,
    instance: &serde_json::Value,
) -> ValidationResult {
    match validate(schema, instance) {
        Ok(()) => Ok(()),
        Err(ValidateError::Instance(errors)) => Err(errors),
        Err(ValidateError::Schema(error)) => panic!("the schema cannot be used: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use crate::validator::ValidationErrorKind;

    /// A keyword location.
    fn kl(pointer: &str) -> crate::json_pointer::JsonPointer {
        crate::json_pointer::JsonPointer::try_from(pointer).expect("valid JSON Pointer")
    }
    use super::{
        CompileError, CompileErrors, SchemaError, ValidateError, ValidationError, ValidationResult,
        validate, validate_usable,
    };
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::JsonSchema;
    use crate::json_schema::Registry;
    use crate::json_schema::RegistryError;
    use crate::json_schema::RegistryErrors;
    use crate::json_schema::{JsonType, Schema, SchemaRef};
    use crate::validator::CompiledSchema;
    use serde_json::json;
    use std::collections::BTreeMap;

    /// A finite `f64` as a JSON number.
    fn float(v: f64) -> serde_json::Number {
        serde_json::Number::from_f64(v).expect("finite")
    }

    fn schema_object_with_required(
        required: Vec<&str>,
        properties: BTreeMap<String, JsonSchema>,
    ) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: properties
                .into_iter()
                .map(|(key, schema)| (key, Schema::from(schema)))
                .collect(),
            required: Some(required.into_iter().map(String::from).collect()),
            ..Default::default()
        }
    }

    #[test]
    fn validate_ref_to_defs_valid() {
        let schema: JsonSchema = serde_json::from_str(
            r##"{
  "$defs": {
    "Address": {
      "type": "object",
      "properties": { "city": { "type": "string" } },
      "required": ["city"]
    }
  },
  "type": "object",
  "properties": { "address": { "$ref": "#/$defs/Address" } },
  "required": ["address"]
}"##,
        )
        .expect("parse schema");
        let instance = json!({"address": {"city": "NYC"}});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_ref_to_missing_defs_is_a_registry_error() {
        let schema: JsonSchema = serde_json::from_str(
            r##"{
  "type": "object",
  "properties": { "x": { "$ref": "#/$defs/Missing" } }
}"##,
        )
        .expect("parse schema");
        let actual: Result<(), ValidateError> = validate(&schema, &json!({"x": "hi"}));
        let expected: Result<(), ValidateError> = Err(ValidateError::Schema(
            SchemaError::Registry(RegistryErrors::new(RegistryError::UnresolvableRef {
                ref_str: "#/$defs/Missing".to_string(),
                location: "/properties/x".to_string(),
                target: "json-schema:///#/$defs/Missing".to_string(),
                reason: "no such location".to_string(),
            })),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_reports_every_registry_problem() {
        let schema: JsonSchema = serde_json::from_str(
            r##"{
  "$defs": {
    "a": { "$id": "https://example.com/s.json" },
    "b": { "$id": "https://example.com/s.json" }
  },
  "properties": {
    "x": { "$ref": "#/$defs/missing" },
    "y": { "$ref": "#/$defs/gone" }
  }
}"##,
        )
        .expect("parse schema");
        let actual: Result<(), ValidateError> = validate(&schema, &json!({}));
        let expected: Result<(), ValidateError> =
            Err(ValidateError::Schema(SchemaError::Registry(
                RegistryErrors::from_vec(vec![
                    RegistryError::DuplicateId {
                        uri: "https://example.com/s.json".to_string(),
                        first: "/$defs/a".to_string(),
                        second: "/$defs/b".to_string(),
                    },
                    RegistryError::UnresolvableRef {
                        ref_str: "#/$defs/missing".to_string(),
                        location: "/properties/x".to_string(),
                        target: "json-schema:///#/$defs/missing".to_string(),
                        reason: "no such location".to_string(),
                    },
                    RegistryError::UnresolvableRef {
                        ref_str: "#/$defs/gone".to_string(),
                        location: "/properties/y".to_string(),
                        target: "json-schema:///#/$defs/gone".to_string(),
                        reason: "no such location".to_string(),
                    },
                ])
                .expect("non-empty"),
            )));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_accepts_conforming_instance() {
        let schema: JsonSchema = serde_json::from_str(r#"{"type":"string"}"#).expect("parse");
        let actual: Result<(), ValidateError> = validate(&schema, &json!("a"));
        let expected: Result<(), ValidateError> = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_reports_instance_errors() {
        let schema: JsonSchema =
            serde_json::from_str(r#"{"type":"string","minLength":2}"#).expect("parse");
        let actual: Result<(), ValidateError> = validate(&schema, &json!(1));
        let expected: Result<(), ValidateError> =
            Err(ValidateError::Instance(vec![ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/type"),
            )]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_reports_compile_errors_whatever_the_instance() {
        let schema: JsonSchema = serde_json::from_str(r#"{"minProperties":"x"}"#).expect("parse");
        let actual: Result<(), ValidateError> = validate(&schema, &json!({}));
        let expected: Result<(), ValidateError> = Err(ValidateError::Schema(SchemaError::Compile(
            CompileErrors::new(CompileError::InvalidKeywordValue {
                location: String::new(),
                keyword: "minProperties".to_string(),
                expected: "a non-negative integer",
            }),
        )));
        assert_eq!(expected, actual);
    }

    /// A keyword the validator reads raw (one the model does not hold, or any keyword of a
    /// subschema under one, such as `not`) set to `null` gets the verdict of the same keyword
    /// set to another value of the wrong type: a compile error.
    #[test]
    fn a_raw_keyword_set_to_null_is_refused_like_any_other_wrong_type() {
        let cases: [(&str, &str); 14] = [
            (r#"{"minProperties":VALUE}"#, r#""x""#),
            (r#"{"propertyNames":VALUE}"#, "5"),
            (r#"{"patternProperties":VALUE}"#, "5"),
            (r#"{"dependentRequired":VALUE}"#, "5"),
            (r#"{"not":VALUE}"#, "5"),
            (r#"{"$dynamicRef":VALUE}"#, "5"),
            (r#"{"unevaluatedProperties":VALUE}"#, "5"),
            (r#"{"prefixItems":VALUE}"#, "5"),
            (r#"{"contains":VALUE}"#, "5"),
            (r#"{"not":{"enum":VALUE}}"#, "5"),
            (r#"{"not":{"required":VALUE}}"#, r#""a""#),
            (r#"{"not":{"type":VALUE}}"#, "5"),
            (r#"{"not":{"$ref":VALUE}}"#, "5"),
            (r#"{"not":{"minLength":VALUE}}"#, r#""x""#),
        ];
        for (template, wrong) in cases {
            let verdict = |value: &str| -> Result<(), ValidateError> {
                let schema: Schema =
                    serde_json::from_str(&template.replace("VALUE", value)).expect("parse");
                validate(&schema, &json!(1))
            };
            let expected: Result<(), ValidateError> = verdict(wrong);
            let actual: Result<(), ValidateError> = verdict("null");
            assert!(
                matches!(expected, Err(ValidateError::Schema(_))),
                "{template}: {expected:?}"
            );
            assert_eq!(expected, actual, "{template}");
        }
    }

    const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT2019: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT2020: &str = "https://json-schema.org/draft/2020-12/schema";

    /// The verdict on instance `1` of `{"$schema": draft, ...keywords}`, with `keywords` written
    /// at the root and, separately, in a subschema under `not` (read raw, keyword by keyword).
    /// `None` when the model refuses the schema as it parses it.
    fn root_and_under_not(draft: &str, keywords: &str) -> [Option<Result<(), ValidateError>>; 2] {
        let verdict = |text: String| -> Option<Result<(), ValidateError>> {
            let schema: Schema = serde_json::from_str(&text).ok()?;
            Some(validate(&schema, &json!(1)))
        };
        [
            verdict(format!(r#"{{"$schema":"{draft}",{keywords}}}"#)),
            // `not` of an `anyOf` that always holds: the instance fails only for a schema error.
            verdict(format!(
                r#"{{"$schema":"{draft}","anyOf":[{{"not":{{{keywords}}}}},true]}}"#
            )),
        ]
    }

    fn invalid_keyword(location: &str, keyword: &str, expected: &'static str) -> ValidateError {
        ValidateError::Schema(SchemaError::Compile(CompileErrors::new(
            CompileError::InvalidKeywordValue {
                location: location.to_string(),
                keyword: keyword.to_string(),
                expected,
            },
        )))
    }

    /// A keyword the registry reads (an identifier, `$schema`, an anchor) of the wrong type: a
    /// registry error, raised before compiling.
    fn invalid_read_keyword(
        location: &str,
        keyword: &str,
        expected: &'static str,
    ) -> ValidateError {
        ValidateError::Schema(SchemaError::Registry(RegistryErrors::new(
            RegistryError::InvalidKeywordValue {
                location: location.to_string(),
                keyword: keyword.to_string(),
                expected,
            },
        )))
    }

    /// Every keyword the validator reads raw and no assertion or applicator uses (identifiers,
    /// anchors, annotations) is checked against the type its draft's metaschema gives it, as the
    /// keywords the model holds are when parsed: `null` and any other wrong type are an error, in
    /// every draft that defines the keyword, at the root and under `not`. The registry reports
    /// the keywords it reads, the compiler the others.
    #[test]
    fn a_raw_annotation_or_identifier_of_the_wrong_type_is_refused() {
        const STRING: &str = "a string";
        const BOOLEAN: &str = "a boolean";
        const SCHEMAS: &str = "an object whose values are schemas";
        const READ_BY_REGISTRY: [&str; 6] = [
            "id",
            "$id",
            "$schema",
            "$anchor",
            "$dynamicAnchor",
            "$recursiveAnchor",
        ];
        // (keyword, drafts defining it, a wrong value besides `null`, the shape it needs).
        let cases: [(&str, &[&str], &str, &'static str); 17] = [
            ("id", &[DRAFT4], "5", STRING),
            ("$id", &[DRAFT6, DRAFT7, DRAFT2019, DRAFT2020], "5", STRING),
            (
                "$schema",
                &[DRAFT4, DRAFT6, DRAFT7, DRAFT2019, DRAFT2020],
                "5",
                STRING,
            ),
            ("$anchor", &[DRAFT2019, DRAFT2020], "5", STRING),
            ("$dynamicAnchor", &[DRAFT2020], "5", STRING),
            ("$recursiveAnchor", &[DRAFT2019], r#""a""#, BOOLEAN),
            ("$comment", &[DRAFT7, DRAFT2019, DRAFT2020], "5", STRING),
            (
                "$vocabulary",
                &[DRAFT2019, DRAFT2020],
                r#"{"a":5}"#,
                "an object whose values are booleans",
            ),
            ("$defs", &[DRAFT2019, DRAFT2020], r#"{"a":5}"#, SCHEMAS),
            (
                "definitions",
                &[DRAFT4, DRAFT6, DRAFT7, DRAFT2019, DRAFT2020],
                r#"{"a":5}"#,
                SCHEMAS,
            ),
            (
                "title",
                &[DRAFT4, DRAFT6, DRAFT7, DRAFT2019, DRAFT2020],
                "5",
                STRING,
            ),
            (
                "description",
                &[DRAFT4, DRAFT6, DRAFT7, DRAFT2019, DRAFT2020],
                "5",
                STRING,
            ),
            ("deprecated", &[DRAFT2019, DRAFT2020], "5", BOOLEAN),
            ("readOnly", &[DRAFT7, DRAFT2019, DRAFT2020], "5", BOOLEAN),
            ("writeOnly", &[DRAFT7, DRAFT2019, DRAFT2020], "5", BOOLEAN),
            (
                "examples",
                &[DRAFT6, DRAFT7, DRAFT2019, DRAFT2020],
                "5",
                "an array",
            ),
            (
                "contentSchema",
                &[DRAFT2019, DRAFT2020],
                "5",
                "a schema (an object or a boolean)",
            ),
        ];
        for (keyword, drafts, wrong, shape) in cases {
            for draft in drafts {
                for value in ["null", wrong] {
                    let actual: [Option<Result<(), ValidateError>>; 2] =
                        root_and_under_not(draft, &format!(r#""{keyword}":{value}"#));
                    // Read straight through serde, the model keeps the value as written; a
                    // second `$schema` at the root is a repeated key, which serde refuses.
                    let error = if READ_BY_REGISTRY.contains(&keyword) {
                        invalid_read_keyword
                    } else {
                        invalid_keyword
                    };
                    let at_root: Option<Result<(), ValidateError>> =
                        (keyword != "$schema").then(|| Err(error("", keyword, shape)));
                    let expected: [Option<Result<(), ValidateError>>; 2] =
                        [at_root, Some(Err(error("/anyOf/0/not", keyword, shape)))];
                    assert_eq!(expected, actual, "{draft} {keyword}: {value}");
                }
            }
        }
    }

    /// The opposite of the test above: each keyword with a value of its type compiles, and a
    /// draft that does not define a keyword takes any value for it (an unknown keyword).
    #[test]
    fn a_raw_annotation_or_identifier_of_its_type_or_unknown_to_the_draft_is_accepted() {
        let cases: [(&str, &str); 21] = [
            (
                DRAFT4,
                r#""id":"a.json","title":"t","description":"d","definitions":{"a":{}}"#,
            ),
            (
                DRAFT6,
                r#""$id":"a.json","examples":[null],"definitions":{"a":true}"#,
            ),
            (
                DRAFT7,
                r#""$comment":"c","readOnly":true,"writeOnly":false,"contentMediaType":"text/plain","contentEncoding":"base64""#,
            ),
            (
                DRAFT2019,
                r#""$anchor":"a","$recursiveAnchor":true,"$vocabulary":{"https://example.com/v":false},"$defs":{"a":false},"deprecated":true,"contentSchema":{}"#,
            ),
            (
                DRAFT2020,
                r#""$dynamicAnchor":"a","contentSchema":true,"contentMediaType":"application/json","default":null,"examples":[]"#,
            ),
            // Keywords the draft does not define are annotations, of any type.
            (DRAFT4, r#""readOnly":5,"$anchor":5,"$vocabulary":5"#),
            (DRAFT6, r#""id":null,"readOnly":null,"writeOnly":5"#),
            (DRAFT6, r#""contentMediaType":5,"contentEncoding":null"#),
            (DRAFT7, r#""id":5,"$anchor":5,"contentSchema":5"#),
            (
                DRAFT7,
                r#""$vocabulary":5,"$recursiveAnchor":5,"$dynamicAnchor":5"#,
            ),
            (DRAFT2019, r#""id":5,"$dynamicAnchor":5"#),
            (DRAFT2020, r#""id":5,"$recursiveAnchor":"a""#),
            // `default` takes any value; `examples` any array.
            (
                DRAFT2020,
                r#""default":{"a":[null]},"examples":[1,"a",null]"#,
            ),
            (DRAFT4, r#""default":null"#),
            // An empty map, and a boolean subschema where the draft allows one.
            (DRAFT2020, r#""$defs":{},"$vocabulary":{}"#),
            (DRAFT2019, r#""$defs":{"a":true}"#),
            (DRAFT7, r#""definitions":{"a":false}"#),
            (DRAFT2020, r#""definitions":{"a":{"type":"string"}}"#),
            (DRAFT2019, r#""contentSchema":false"#),
            (DRAFT7, r#""readOnly":false"#),
            (DRAFT2020, r#""title":"","description":"","$comment":"""#),
        ];
        for (draft, keywords) in cases {
            let expected: [Option<Result<(), ValidateError>>; 2] = [Some(Ok(())), Some(Ok(()))];
            let actual: [Option<Result<(), ValidateError>>; 2] =
                root_and_under_not(draft, keywords);
            assert_eq!(expected, actual, "{draft} {keywords}");
        }
    }

    /// A keyword the model holds takes any value in a draft that does not define it, at the
    /// root as under `not` (issue 712).
    #[test]
    fn a_model_keyword_unknown_to_the_draft_takes_any_value() {
        let cases: [(&str, &str); 3] = [
            (DRAFT4, r#""$id":null,"$comment":5,"examples":5"#),
            (DRAFT6, r#""$comment":5,"$defs":null"#),
            (DRAFT7, r#""$defs":5,"deprecated":5"#),
        ];
        for (draft, keywords) in cases {
            let expected: [Option<Result<(), ValidateError>>; 2] = [Some(Ok(())), Some(Ok(()))];
            let actual: [Option<Result<(), ValidateError>>; 2] =
                root_and_under_not(draft, keywords);
            assert_eq!(expected, actual, "{draft} {keywords}");
        }
    }

    /// A metaschema that leaves out the meta-data and content vocabularies makes their keywords
    /// unknown, so they take any value; the core keywords are still checked.
    #[test]
    fn a_raw_annotation_outside_the_vocabularies_in_force_takes_any_value() {
        let metaschema: serde_json::Value = json!({
            "$schema": DRAFT2020,
            "$id": "https://example.com/meta",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true
            }
        });
        let verdict = |keywords: &str| -> Result<(), SchemaError> {
            let schema: Schema = serde_json::from_str(&format!(
                r#"{{"$schema":"https://example.com/meta",{keywords}}}"#
            ))
            .expect("parse");
            let registry: Registry<'_> = Registry::builder()
                .document("https://example.com/meta", metaschema.clone())
                .build(&schema)
                .map_err(SchemaError::Registry)?;
            CompiledSchema::new(&registry)
                .map(|_| ())
                .map_err(SchemaError::Compile)
        };
        // `$anchor` is core, so the registry reads it and refuses the wrong type.
        let expected: [Result<(), SchemaError>; 2] = [
            Ok(()),
            Err(SchemaError::Registry(RegistryErrors::new(
                RegistryError::InvalidKeywordValue {
                    location: String::new(),
                    keyword: "$anchor".to_string(),
                    expected: "a string",
                },
            ))),
        ];
        let actual: [Result<(), SchemaError>; 2] = [
            verdict(r#""readOnly":5,"writeOnly":null,"contentSchema":5,"contentMediaType":5"#),
            verdict(r#""readOnly":5,"$anchor":5"#),
        ];
        assert_eq!(expected, actual);
    }

    /// Draft 7 asserts `contentMediaType` and `contentEncoding` (`ContentMode::Assertion`):
    /// a wrong type is reported once, as before.
    #[test]
    fn an_asserted_content_keyword_of_the_wrong_type_is_reported_once() {
        let expected: [Option<Result<(), ValidateError>>; 2] = [
            Some(Err(invalid_keyword("", "contentMediaType", "a string"))),
            Some(Err(invalid_keyword(
                "/anyOf/0/not",
                "contentMediaType",
                "a string",
            ))),
        ];
        let actual: [Option<Result<(), ValidateError>>; 2] =
            root_and_under_not(DRAFT7, r#""contentMediaType":null"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn display_validate_error_instance_is_one_error_per_line() {
        let error: ValidateError = ValidateError::Instance(vec![
            ValidationError::new(
                ValidationErrorKind::FalseSchema,
                JsonPointer::root(),
                JsonPointer::root(),
            ),
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "a".to_string(),
                },
                kl("/b"),
                kl("/required"),
            ),
        ]);
        let expected: &str =
            "root: no value is allowed here (schema is false)\n/b: missing required property \"a\"";
        let actual: String = error.to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn display_validate_error_registry_is_one_problem_per_line() {
        let error: ValidateError = ValidateError::Schema(SchemaError::Registry(
            RegistryErrors::from_vec(vec![
                RegistryError::UnresolvableRef {
                    ref_str: "#/$defs/missing".to_string(),
                    location: "/properties/x".to_string(),
                    target: "json-schema:///#/$defs/missing".to_string(),
                    reason: "no such location".to_string(),
                },
                RegistryError::UnsupportedVocabulary {
                    metaschema: "https://example.com/meta".to_string(),
                    vocabulary: "https://example.com/vocab".to_string(),
                },
            ])
            .expect("non-empty"),
        ));
        let expected: &str = "$ref \"#/$defs/missing\" at /properties/x (\"json-schema:///#/$defs/missing\") does not resolve: no such location\nmetaschema \"https://example.com/meta\" requires the unsupported vocabulary \"https://example.com/vocab\"";
        let actual: String = error.to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn display_validate_error_compile_is_one_problem_per_line() {
        let error: ValidateError = ValidateError::Schema(SchemaError::Compile(
            CompileErrors::from_vec(vec![
                CompileError::InvalidPattern {
                    location: "/pattern".to_string(),
                    pattern: "(".to_string(),
                    reason: "unbalanced".to_string(),
                },
                CompileError::UnknownFormat {
                    location: String::new(),
                    format: "custom".to_string(),
                },
            ])
            .expect("non-empty"),
        ));
        let expected: &str = "/pattern: invalid regular expression \"(\": unbalanced\nroot: unknown format \"custom\"";
        let actual: String = error.to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_error_schema_source_is_the_schema_error() {
        let error: ValidateError = ValidateError::Schema(SchemaError::Compile(CompileErrors::new(
            CompileError::UnknownFormat {
                location: String::new(),
                format: "custom".to_string(),
            },
        )));
        let expected: Option<String> = Some("root: unknown format \"custom\"".to_string());
        let actual: Option<String> = std::error::Error::source(&error).map(ToString::to_string);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_error_instance_has_no_source() {
        let error: ValidateError = ValidateError::Instance(vec![ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root(),
            JsonPointer::root(),
        )]);
        let expected: bool = true;
        let actual: bool = std::error::Error::source(&error).is_none();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_ref_cycle_in_defs_emits_ref_cycle() {
        let schema: JsonSchema = serde_json::from_str(
            r##"{
  "$defs": {
    "A": { "$ref": "#/$defs/B" },
    "B": { "$ref": "#/$defs/A" }
  },
  "type": "object",
  "properties": { "x": { "$ref": "#/$defs/A" } }
}"##,
        )
        .expect("parse schema");
        let instance = json!({"x": 42});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::RefCycle {
                ref_str: "#/$defs/A".to_string(),
            },
            JsonPointer::root().push("x"),
            kl("/properties/x/$ref/$ref/$ref"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn valid_object_with_required_and_properties() {
        let schema = schema_object_with_required(vec!["a"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m.insert(
                "b".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"a": "x", "b": "y"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn missing_required_property() {
        let schema = schema_object_with_required(vec!["name"], {
            let mut m = BTreeMap::new();
            m.insert(
                "name".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "name".to_string(),
            },
            JsonPointer::root(),
            kl("/required"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_absent_allows_extra_key() {
        let schema = schema_object_with_required(vec!["a"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"a": "x", "extra": 1});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_false_rejects_one_extra_key() {
        let mut schema = schema_object_with_required(vec!["a"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        schema.additional_properties = Some(Schema::Bool(false));
        let instance = json!({"a": "x", "extra": 1});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::DisallowedAdditionalProperty {
                property: "extra".to_string(),
            },
            JsonPointer::root().push("extra"),
            kl("/additionalProperties"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_false_rejects_multiple_extra_keys() {
        let mut schema = schema_object_with_required(vec!["a"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        schema.additional_properties = Some(Schema::Bool(false));
        let instance = json!({"a": "x", "extra1": 1, "extra2": 2});
        let actual_result: ValidationResult = validate_usable(&schema, &instance);
        let expected_errors: Vec<ValidationError> = vec![
            ValidationError::new(
                ValidationErrorKind::DisallowedAdditionalProperty {
                    property: "extra1".to_string(),
                },
                JsonPointer::root().push("extra1"),
                kl("/additionalProperties"),
            ),
            ValidationError::new(
                ValidationErrorKind::DisallowedAdditionalProperty {
                    property: "extra2".to_string(),
                },
                JsonPointer::root().push("extra2"),
                kl("/additionalProperties"),
            ),
        ];
        let mut expected_sorted = expected_errors;
        expected_sorted.sort_by(|a, b| {
            a.instance_location()
                .to_string()
                .cmp(&b.instance_location().to_string())
        });
        let mut actual_errors = actual_result.expect_err("expected validation errors");
        actual_errors.sort_by(|a, b| {
            a.instance_location()
                .to_string()
                .cmp(&b.instance_location().to_string())
        });
        let expected: ValidationResult = Err(expected_sorted);
        let actual: ValidationResult = Err(actual_errors);
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_false_empty_object_valid() {
        let mut schema = schema_object_with_required(vec![], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        schema.additional_properties = Some(Schema::Bool(false));
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_false_only_known_keys_valid() {
        let mut schema = schema_object_with_required(vec!["a"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        schema.additional_properties = Some(Schema::Bool(false));
        let instance = json!({"a": "x"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_schema_valid_when_value_passes() {
        let sub = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        let schema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "a".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }
                    .into(),
                );
                m
            },
            additional_properties: Some(Schema::from(sub)),
            ..Default::default()
        };
        let instance = json!({"a": "x", "extra": "allowed"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_schema_invalid_when_value_fails() {
        let sub = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            ..Default::default()
        };
        let schema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "a".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }
                    .into(),
                );
                m
            },
            additional_properties: Some(Schema::from(sub)),
            ..Default::default()
        };
        let instance = json!({"a": "x", "extra": "not_an_integer"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "string".to_string(),
            },
            JsonPointer::root().push("extra"),
            kl("/additionalProperties/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn all_of_all_subschemas_pass() {
        let schema = JsonSchema {
            all_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "a".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::String.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        m
                    },
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "b".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::Integer.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        m
                    },
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!({"a": "ok", "b": 1});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn all_of_one_subschema_fails_required() {
        let schema = JsonSchema {
            all_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: BTreeMap::new(),
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    required: Some(vec!["b".to_string()]),
                    properties: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "b".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::Integer.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        m
                    },
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!({"a": "x"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert!(matches!(
            actual,
            Err(ref e) if e.iter().any(|err| matches!(err.kind(), ValidationErrorKind::MissingRequired { property, .. } if property == "b"))
        ));
    }

    #[test]
    fn all_of_multiple_subschemas_fail() {
        let schema = JsonSchema {
            all_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    required: Some(vec!["a".to_string()]),
                    properties: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "a".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::String.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        m
                    },
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    required: Some(vec!["b".to_string()]),
                    properties: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "b".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::Integer.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        m
                    },
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!({"a": 1, "b": "x"});
        let result: ValidationResult = validate_usable(&schema, &instance);
        let errs = result.unwrap_err();
        let expected: usize = 2;
        let actual: usize = errs.len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn all_of_empty_valid() {
        let schema = JsonSchema {
            all_of: Some(vec![]),
            ..Default::default()
        };
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn all_of_enum_in_one_subschema_fails_when_not_in_enum() {
        let schema = JsonSchema {
            all_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: BTreeMap::new(),
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: {
                        let mut m = BTreeMap::new();
                        m.insert(
                            "s".to_string(),
                            JsonSchema {
                                enum_values: Some(vec![
                                    serde_json::Value::String("a".to_string()),
                                    serde_json::Value::String("b".to_string()),
                                ]),
                                ..Default::default()
                            }
                            .into(),
                        );
                        m
                    },
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!({"s": "c"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert!(matches!(actual, Err(ref e) if !e.is_empty()));
        let errs = actual.unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e.kind(), ValidationErrorKind::NotInEnum { .. }))
        );
    }

    #[test]
    fn any_of_at_least_one_subschema_passes() {
        let schema = JsonSchema {
            any_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance_str = json!("hello");
        let actual_str: ValidationResult = validate_usable(&schema, &instance_str);
        let expected_str: ValidationResult = Ok(());
        assert_eq!(expected_str, actual_str);
        let instance_int = json!(42);
        let actual_int: ValidationResult = validate_usable(&schema, &instance_int);
        let expected_int: ValidationResult = Ok(());
        assert_eq!(expected_int, actual_int);
    }

    #[test]
    fn any_of_no_subschema_passes() {
        let schema = JsonSchema {
            any_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!(true);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        let expected: usize = 1;
        let actual_count: usize = errs.len();
        assert_eq!(expected, actual_count);
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 2,
                ..
            }
        )));
    }

    #[test]
    fn any_of_empty_no_subschema_matches() {
        let schema = JsonSchema {
            any_of: Some(vec![]),
            ..Default::default()
        };
        let instance = json!(1);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        let expected: usize = 1;
        let actual_count: usize = errs.len();
        assert_eq!(expected, actual_count);
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 0,
                ..
            }
        )));
    }

    #[test]
    fn any_of_single_subschema_passes() {
        let schema = JsonSchema {
            any_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::Number.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!(std::f64::consts::PI);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_single_subschema_fails() {
        let schema = JsonSchema {
            any_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        assert_eq!(1, errs.len());
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 1,
                ..
            }
        )));
    }

    #[test]
    fn one_of_exactly_one_subschema_passes() {
        let schema = JsonSchema {
            one_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!("hello");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_no_subschema_passes() {
        let schema = JsonSchema {
            one_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!(1.5);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        assert_eq!(1, errs.len());
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 2,
                ..
            }
        )));
    }

    #[test]
    fn one_of_multiple_subschemas_pass() {
        let schema = JsonSchema {
            one_of: Some(vec![
                JsonSchema::default().into(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!("x");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        assert_eq!(1, errs.len());
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::MultipleSubschemasMatched {
                subschema_count: 2,
                match_count: 2,
                ..
            }
        )));
    }

    #[test]
    fn one_of_empty_no_subschema_matches() {
        let schema = JsonSchema {
            one_of: Some(vec![]),
            ..Default::default()
        };
        let instance = json!(1);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        assert_eq!(1, errs.len());
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 0,
                ..
            }
        )));
    }

    #[test]
    fn one_of_single_subschema_passes() {
        let schema = JsonSchema {
            one_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::Number.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!(std::f64::consts::PI);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_single_subschema_fails() {
        let schema = JsonSchema {
            one_of: Some(vec![
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                }
                .into(),
            ]),
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.unwrap_err();
        assert_eq!(1, errs.len());
        assert!(errs.iter().any(|e| matches!(
            e.kind(),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 1,
                ..
            }
        )));
    }

    #[test]
    fn wrong_type_string_instead_of_object() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            ..Default::default()
        };
        let instance = json!("not an object");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedObject {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_with_description_validates_as_before() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "name".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::String.into()),
                        properties: BTreeMap::new(),
                        additional_properties: None,
                        required: None,
                        title: None,
                        description: Some("User name".to_string()),
                        comment: None,
                        enum_values: None,
                        const_value: None,
                        items: None,
                        unique_items: None,
                        min_items: None,
                        max_items: None,
                        minimum: None,
                        maximum: None,
                        min_length: None,
                        max_length: None,
                        pattern: None,
                        format: None,
                        default_value: None,
                        all_of: None,
                        any_of: None,
                        one_of: None,
                        ..Default::default()
                    }
                    .into(),
                );
                m
            },
            additional_properties: None,
            required: None,
            title: None,
            description: Some("Root type".to_string()),
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let valid_instance = json!({"name": "Alice"});
        let actual_valid: ValidationResult = validate_usable(&schema, &valid_instance);
        assert_eq!(Ok(()), actual_valid);
        let invalid_instance = json!({"name": 42});
        let actual_invalid: ValidationResult = validate_usable(&schema, &invalid_instance);
        assert!(actual_invalid.is_err());
    }

    #[test]
    fn schema_with_examples_valid_instance_passes() {
        let schema: JsonSchema = serde_json::from_str(
            r#"{"type":"object","properties":{"x":{"type":"string"}},"required":["x"],"examples":[{"x":"foo"}]}"#,
        )
        .expect("parse schema");
        let instance = json!({"x": "valid"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_with_deprecated_property_valid_instance_passes() {
        let schema: JsonSchema = serde_json::from_str(
            r#"{"type":"object","properties":{"legacy":{"type":"string","deprecated":true}}}"#,
        )
        .expect("parse schema");
        let instance = json!({"legacy": "still-valid"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_with_examples_invalid_instance_same_errors_as_without() {
        let schema: JsonSchema = serde_json::from_str(
            r#"{"type":"object","properties":{"x":{"type":"string"}},"required":["x"],"examples":[{"x":"foo"}]}"#,
        )
        .expect("parse schema");
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "x".to_string(),
            },
            JsonPointer::root(),
            kl("/required"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_with_comment_validates_same_as_without() {
        let schema_without: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema_with_comment: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: Some("Editor note".to_string()),
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let valid_instance = json!("hello");
        let invalid_instance = json!(42);
        let expected_valid: ValidationResult = validate_usable(&schema_without, &valid_instance);
        let actual_valid: ValidationResult = validate_usable(&schema_with_comment, &valid_instance);
        assert_eq!(expected_valid, actual_valid);
        let expected_invalid: ValidationResult =
            validate_usable(&schema_without, &invalid_instance);
        let actual_invalid: ValidationResult =
            validate_usable(&schema_with_comment, &invalid_instance);
        assert_eq!(expected_invalid, actual_invalid);
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn schema_with_default_validates_same_as_without() {
        let mut properties_without: BTreeMap<String, Schema> = BTreeMap::new();
        properties_without.insert(
            "opt".to_string(),
            JsonSchema {
                type_: Some(JsonType::String.into()),
                properties: BTreeMap::new(),
                additional_properties: None,
                required: None,
                title: None,
                description: None,
                comment: None,
                enum_values: None,
                const_value: None,
                items: None,
                unique_items: None,
                min_items: None,
                max_items: None,
                minimum: None,
                maximum: None,
                min_length: None,
                max_length: None,
                pattern: None,
                format: None,
                default_value: None,
                all_of: None,
                any_of: None,
                one_of: None,
                ..Default::default()
            }
            .into(),
        );
        let mut properties_with_default: BTreeMap<String, Schema> = BTreeMap::new();
        properties_with_default.insert(
            "opt".to_string(),
            JsonSchema {
                type_: Some(JsonType::String.into()),
                properties: BTreeMap::new(),
                additional_properties: None,
                required: None,
                title: None,
                description: None,
                comment: None,
                enum_values: None,
                const_value: None,
                items: None,
                unique_items: None,
                min_items: None,
                max_items: None,
                minimum: None,
                maximum: None,
                min_length: None,
                max_length: None,
                pattern: None,
                format: None,
                default_value: Some(serde_json::Value::String("defaulted".to_string())),
                all_of: None,
                any_of: None,
                one_of: None,
                ..Default::default()
            }
            .into(),
        );
        let schema_without: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: properties_without,
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema_with_default: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: properties_with_default,
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let empty_instance = json!({});
        let expected: ValidationResult = validate_usable(&schema_without, &empty_instance);
        let actual: ValidationResult = validate_usable(&schema_with_default, &empty_instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_string_valid_nonempty() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("ok");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_string_valid_empty() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_object_instead_of_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!({"x": 1});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "object".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_number_instead_of_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_null_instead_of_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(null);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "null".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_boolean_instead_of_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(true);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "boolean".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_boolean_valid_true() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Boolean.into()),
            ..Default::default()
        };
        let instance = json!(true);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_boolean_valid_false() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Boolean.into()),
            ..Default::default()
        };
        let instance = json!(false);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_string_instead_of_boolean() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Boolean.into()),
            ..Default::default()
        };
        let instance = json!("hello");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedBoolean {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_array_instead_of_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "array".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_valid_instance_in_allowed() {
        let schema: JsonSchema = JsonSchema {
            enum_values: Some(vec![
                serde_json::Value::String("open".to_string()),
                serde_json::Value::String("closed".to_string()),
            ]),
            ..Default::default()
        };
        let instance = json!("open");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_invalid_instance_not_in_allowed() {
        let schema: JsonSchema = JsonSchema {
            enum_values: Some(vec![
                serde_json::Value::String("open".to_string()),
                serde_json::Value::String("closed".to_string()),
            ]),
            ..Default::default()
        };
        let instance = json!("pending");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotInEnum {
                invalid_value: "\"pending\"".to_string(),
                allowed: ["\"open\"".to_string(), "\"closed\"".to_string()].into(),
            },
            JsonPointer::root(),
            kl("/enum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_with_type_string_valid() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            enum_values: Some(vec![
                serde_json::Value::String("a".to_string()),
                serde_json::Value::String("b".to_string()),
            ]),
            ..Default::default()
        };
        let instance = json!("a");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_with_type_string_invalid_not_in_enum() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            enum_values: Some(vec![
                serde_json::Value::String("a".to_string()),
                serde_json::Value::String("b".to_string()),
            ]),
            ..Default::default()
        };
        let instance = json!("c");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotInEnum {
                invalid_value: "\"c\"".to_string(),
                allowed: ["\"a\"".to_string(), "\"b\"".to_string()].into(),
            },
            JsonPointer::root(),
            kl("/enum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_valid_string() {
        let schema: JsonSchema = JsonSchema {
            const_value: Some(serde_json::Value::String("ok".to_string())),
            ..Default::default()
        };
        let instance = json!("ok");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_invalid_string() {
        let schema: JsonSchema = JsonSchema {
            const_value: Some(serde_json::Value::String("expected".to_string())),
            ..Default::default()
        };
        let instance = json!("actual");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.as_ref().expect_err("expected NotConst error");
        assert_eq!(errs.len(), 1);
        assert!(matches!(errs[0].kind(), ValidationErrorKind::NotConst {
                expected: e,
                actual: a,
                ..
            } if &**e == "\"expected\"" && a == "\"actual\""
        ));
    }

    #[test]
    fn const_valid_number() {
        let schema: JsonSchema = JsonSchema {
            const_value: Some(serde_json::Value::Number(42_i64.into())),
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_with_enum_instance_equals_const_valid() {
        let schema: JsonSchema = JsonSchema {
            type_: None,
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: Some(vec![
                serde_json::Value::String("a".to_string()),
                serde_json::Value::String("b".to_string()),
            ]),
            const_value: Some(serde_json::Value::String("a".to_string())),
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("a");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_with_enum_instance_not_const_not_const_error() {
        let schema: JsonSchema = JsonSchema {
            type_: None,
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: Some(vec![
                serde_json::Value::String("a".to_string()),
                serde_json::Value::String("b".to_string()),
            ]),
            const_value: Some(serde_json::Value::String("a".to_string())),
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("b");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let errs = actual.as_ref().expect_err("expected NotConst");
        assert_eq!(errs.len(), 1);
        assert!(matches!(
            errs[0].kind(),
            ValidationErrorKind::NotConst { .. }
        ));
    }

    #[test]
    fn validation_error_not_const_display() {
        let err: ValidationError = ValidationError::new(
            ValidationErrorKind::NotConst {
                expected: "\"foo\"".into(),
                actual: "\"bar\"".to_string(),
            },
            JsonPointer::root(),
            kl("/const"),
        );
        let expected: String =
            "root: value \"bar\" does not match const (expected: \"foo\")".to_string();
        let actual: String = err.to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_valid_42() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_valid_0() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(0);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_valid_negative() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(-1);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_invalid_float() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(2.5);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_invalid_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("42");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_invalid_null() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(null);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "null".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_invalid_object() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!({"x": 1});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "object".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_invalid_array() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "array".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_integer_invalid_bool() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(true);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "boolean".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_property_type_integer_valid() {
        let schema = schema_object_with_required(vec!["count"], {
            let mut m = BTreeMap::new();
            m.insert(
                "count".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"count": 10});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_property_type_integer_invalid_float() {
        let schema = schema_object_with_required(vec!["count"], {
            let mut m = BTreeMap::new();
            m.insert(
                "count".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"count": 2.5});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "number".to_string(),
            },
            JsonPointer::root().push("count"),
            kl("/properties/count/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_required_integer_missing() {
        let schema = schema_object_with_required(vec!["count"], {
            let mut m = BTreeMap::new();
            m.insert(
                "count".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Integer.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "count".to_string(),
            },
            JsonPointer::root(),
            kl("/required"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_valid_float() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(2.5);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_valid_integer() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_invalid_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("3.14");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNumber {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_invalid_null() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(null);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNumber {
                got: "null".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_invalid_object() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNumber {
                got: "object".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_invalid_array() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1.0]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNumber {
                got: "array".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_number_invalid_bool() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(true);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNumber {
                got: "boolean".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_with_minimum_maximum_valid_in_range() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: Some(0_u64.into()),
            maximum: Some(255_u64.into()),
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(100);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_below_minimum() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: Some(10_u64.into()),
            maximum: Some(100_u64.into()),
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(5);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::BelowMinimum {
                minimum: 10_u64.into(),
                actual: 5_u64.into(),
            },
            JsonPointer::root(),
            kl("/minimum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_above_maximum() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: Some(0_u64.into()),
            maximum: Some(10_u64.into()),
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(20);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::AboveMaximum {
                maximum: 10_u64.into(),
                actual: 20_u64.into(),
            },
            JsonPointer::root(),
            kl("/maximum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_no_minimum_maximum_no_extra_errors() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_with_minimum_maximum_valid_in_range() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: Some(float(0.5)),
            maximum: Some(float(99.5)),
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(50.0);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_below_minimum() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: Some(1_u64.into()),
            maximum: Some(10_u64.into()),
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(0.5);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::BelowMinimum {
                minimum: 1_u64.into(),
                actual: float(0.5),
            },
            JsonPointer::root(),
            kl("/minimum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_above_maximum() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: Some(0_u64.into()),
            maximum: Some(1_u64.into()),
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(2.5);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::AboveMaximum {
                maximum: 1_u64.into(),
                actual: float(2.5),
            },
            JsonPointer::root(),
            kl("/maximum"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn integer_and_number_min_max_violations_collected_from_multiple_properties() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "low".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::Integer.into()),
                        properties: BTreeMap::new(),
                        additional_properties: None,
                        required: None,
                        title: None,
                        description: None,
                        comment: None,
                        enum_values: None,
                        const_value: None,
                        items: None,
                        unique_items: None,
                        min_items: None,
                        max_items: None,
                        minimum: Some(10_u64.into()),
                        maximum: Some(100_u64.into()),
                        min_length: None,
                        max_length: None,
                        pattern: None,
                        format: None,
                        default_value: None,
                        all_of: None,
                        any_of: None,
                        one_of: None,
                        ..Default::default()
                    }
                    .into(),
                );
                m.insert(
                    "high".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::Integer.into()),
                        properties: BTreeMap::new(),
                        additional_properties: None,
                        required: None,
                        title: None,
                        description: None,
                        comment: None,
                        enum_values: None,
                        const_value: None,
                        items: None,
                        unique_items: None,
                        min_items: None,
                        max_items: None,
                        minimum: Some(10_u64.into()),
                        maximum: Some(100_u64.into()),
                        min_length: None,
                        max_length: None,
                        pattern: None,
                        format: None,
                        default_value: None,
                        all_of: None,
                        any_of: None,
                        one_of: None,
                        ..Default::default()
                    }
                    .into(),
                );
                m
            },
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!({"low": 5, "high": 200});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::AboveMaximum {
                    maximum: 100_u64.into(),
                    actual: 200_u64.into(),
                },
                JsonPointer::root().push("high"),
                kl("/properties/high/maximum"),
            ),
            ValidationError::new(
                ValidationErrorKind::BelowMinimum {
                    minimum: 10_u64.into(),
                    actual: 5_u64.into(),
                },
                JsonPointer::root().push("low"),
                kl("/properties/low/minimum"),
            ),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_array_valid_empty() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_array_valid_non_empty() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2, 3]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_array_invalid_not_array() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("not an array");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedArray {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_array_with_items_valid() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: Some(Schema::from(item_schema)),
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(["a", "b", "c"]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_array_with_items_invalid_element() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: Some(Schema::from(item_schema)),
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(["a", 42, "c"]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root().push("1"),
            kl("/items/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_true_no_duplicates_valid() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: Some(Schema::from(item_schema)),
            unique_items: Some(true),
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(["a", "b", "c"]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_true_duplicates_invalid() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: Some(Schema::from(item_schema)),
            unique_items: Some(true),
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(["a", "b", "a"]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected_has_duplicate_error: bool = actual.as_ref().err().is_some_and(|e| {
            e.iter()
                .any(|err| matches!(err.kind(), ValidationErrorKind::DuplicateArrayItems { .. }))
        });
        assert!(
            expected_has_duplicate_error,
            "expected DuplicateArrayItems: {actual:?}"
        );
    }

    #[test]
    fn unique_items_false_duplicates_valid() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: Some(Schema::from(item_schema)),
            unique_items: Some(false),
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(["a", "a"]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_absent_duplicates_valid() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: Some(Schema::from(item_schema)),
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(["a", "a"]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_true_empty_array_valid() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: Some(true),
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_only_pass() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(2),
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2, 3]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_only_fail() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(3),
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooFewItems {
                min_items: 3,
                actual_count: 2,
            },
            JsonPointer::root(),
            kl("/minItems"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_only_edge_len_equals_min() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(2),
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_items_only_pass() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: Some(5),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_items_only_fail() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: Some(2),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2, 3]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooManyItems {
                max_items: 2,
                actual_count: 3,
            },
            JsonPointer::root(),
            kl("/maxItems"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_items_only_edge_len_equals_max() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: Some(2),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_max_items_both_pass() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(2),
            max_items: Some(5),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2, 3]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_max_items_fail_too_few() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(2),
            max_items: Some(5),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooFewItems {
                min_items: 2,
                actual_count: 1,
            },
            JsonPointer::root(),
            kl("/minItems"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_max_items_fail_too_many() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(2),
            max_items: Some(5),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2, 3, 4, 5, 6]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooManyItems {
                max_items: 5,
                actual_count: 6,
            },
            JsonPointer::root(),
            kl("/maxItems"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_max_items_absent_unchanged() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2, 3]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_max_items_not_array_expected_array_only() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: Some(2),
            max_items: Some(5),
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!("not an array");
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedArray {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_property_type_number_valid() {
        let schema = schema_object_with_required(vec!["value"], {
            let mut m = BTreeMap::new();
            m.insert(
                "value".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Number.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"value": 2.5});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_property_type_number_invalid_string() {
        let schema = schema_object_with_required(vec!["value"], {
            let mut m = BTreeMap::new();
            m.insert(
                "value".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Number.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"value": "3.14"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNumber {
                got: "string".to_string(),
            },
            JsonPointer::root().push("value"),
            kl("/properties/value/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_required_number_missing() {
        let schema = schema_object_with_required(vec!["value"], {
            let mut m = BTreeMap::new();
            m.insert(
                "value".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Number.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "value".to_string(),
            },
            JsonPointer::root(),
            kl("/required"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_object_with_number() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(42);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedObject {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_object_with_null() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!(null);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedObject {
                got: "null".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn wrong_type_object_with_array() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::new(),
            additional_properties: None,
            required: None,
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!([1, 2]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedObject {
                got: "array".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_type_but_properties_object_instance_valid() {
        let schema: JsonSchema = JsonSchema {
            type_: None,
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "name".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }
                    .into(),
                );
                m
            },
            additional_properties: None,
            required: Some(vec!["name".to_string()]),
            title: None,
            description: None,
            comment: None,
            enum_values: None,
            const_value: None,
            items: None,
            unique_items: None,
            min_items: None,
            max_items: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            default_value: None,
            all_of: None,
            any_of: None,
            one_of: None,
            ..Default::default()
        };
        let instance = json!({"name": "Alice"});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_object_validation() {
        let schema = schema_object_with_required(vec!["address"], {
            let mut m = BTreeMap::new();
            m.insert(
                "address".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: {
                        let mut inner = BTreeMap::new();
                        inner.insert(
                            "city".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::String.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        inner
                    },
                    additional_properties: None,
                    required: Some(vec!["city".to_string()]),
                    title: None,
                    description: None,
                    comment: None,
                    enum_values: None,
                    const_value: None,
                    items: None,
                    unique_items: None,
                    min_items: None,
                    max_items: None,
                    minimum: None,
                    maximum: None,
                    min_length: None,
                    max_length: None,
                    pattern: None,
                    format: None,
                    default_value: None,
                    all_of: None,
                    any_of: None,
                    one_of: None,
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"address": {}});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "city".to_string(),
            },
            JsonPointer::root().push("address"),
            kl("/properties/address/required"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn optional_property_absent_valid() {
        let schema = schema_object_with_required(vec![], {
            let mut m = BTreeMap::new();
            m.insert(
                "opt".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_failures_all_errors_returned() {
        let schema = schema_object_with_required(vec!["a", "b", "c"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m.insert(
                "b".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m.insert(
                "c".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "a".to_string(),
                },
                JsonPointer::root(),
                kl("/required"),
            ),
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "b".to_string(),
                },
                JsonPointer::root(),
                kl("/required"),
            ),
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "c".to_string(),
                },
                JsonPointer::root(),
                kl("/required"),
            ),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_failures_type_and_required_and_nested() {
        let schema = schema_object_with_required(vec!["x", "nested"], {
            let mut m = BTreeMap::new();
            m.insert(
                "x".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m.insert(
                "nested".to_string(),
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: {
                        let mut inner = BTreeMap::new();
                        inner.insert(
                            "y".to_string(),
                            JsonSchema {
                                type_: Some(JsonType::String.into()),
                                ..Default::default()
                            }
                            .into(),
                        );
                        inner
                    },
                    additional_properties: None,
                    required: Some(vec!["y".to_string()]),
                    title: None,
                    description: None,
                    comment: None,
                    enum_values: None,
                    const_value: None,
                    items: None,
                    unique_items: None,
                    min_items: None,
                    max_items: None,
                    minimum: None,
                    maximum: None,
                    min_length: None,
                    max_length: None,
                    pattern: None,
                    format: None,
                    default_value: None,
                    all_of: None,
                    any_of: None,
                    one_of: None,
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"nested": {}});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "x".to_string(),
                },
                JsonPointer::root(),
                kl("/required"),
            ),
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "y".to_string(),
                },
                JsonPointer::root().push("nested"),
                kl("/properties/nested/required"),
            ),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn deeply_nested_instance_does_not_stack_overflow() {
        // As deep as a model may nest: each level adds a schema and its `properties`, and the
        // leaf adds three (itself, its `properties` and their `value`). Deeper models are
        // rejected (tests/deep_nesting.rs).
        const DEPTH: usize = (crate::SCHEMA_NESTING_LIMIT - 3) / 2;
        let mut inner: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "value".to_string(),
                    JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }
                    .into(),
                );
                m
            },
            required: Some(vec!["value".to_string()]),
            ..Default::default()
        };
        for _ in 0..DEPTH {
            let mut wrap: JsonSchema = JsonSchema {
                type_: Some(JsonType::Object.into()),
                properties: BTreeMap::new(),
                required: Some(vec!["child".to_string()]),
                ..Default::default()
            };
            wrap.properties.insert("child".to_string(), inner.into());
            inner = wrap;
        }
        let mut instance_value: serde_json::Value = {
            let mut leaf = serde_json::Map::new();
            leaf.insert(
                "value".to_string(),
                serde_json::Value::String("ok".to_string()),
            );
            serde_json::Value::Object(leaf)
        };
        for _ in 0..DEPTH {
            let mut obj = serde_json::Map::new();
            obj.insert("child".to_string(), instance_value);
            instance_value = serde_json::Value::Object(obj);
        }
        let actual: ValidationResult = validate_usable(&inner, &instance_value);
        let expected: ValidationResult = Ok(());
        assert_eq!(expected, actual);
    }

    #[test]
    fn pointer_escaping() {
        let schema = schema_object_with_required(vec!["a/b"], {
            let mut m = BTreeMap::new();
            m.insert(
                "a/b".to_string(),
                JsonSchema {
                    type_: Some(JsonType::String.into()),
                    ..Default::default()
                },
            );
            m
        });
        let instance = json!({"a/b": 123});
        let actual: ValidationResult = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::try_from("/a~1b").unwrap(),
            kl("/properties/a~1b/type"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_min_length_exact_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(3),
            ..Default::default()
        };
        let instance = json!("abc");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_min_length_below_fails() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(5),
            ..Default::default()
        };
        let instance = json!("hi");
        let actual = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooShort {
                min_length: 5,
                actual_length: 2,
            },
            JsonPointer::root(),
            kl("/minLength"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_min_length_above_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(2),
            ..Default::default()
        };
        let instance = json!("hello");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_min_length_absent_any_length_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        let instance = json!("");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_max_length_exact_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            max_length: Some(5),
            ..Default::default()
        };
        let instance = json!("hello");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_max_length_above_fails() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            max_length: Some(3),
            ..Default::default()
        };
        let instance = json!("hello");
        let actual = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooLong {
                max_length: 3,
                actual_length: 5,
            },
            JsonPointer::root(),
            kl("/maxLength"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_max_length_below_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            max_length: Some(10),
            ..Default::default()
        };
        let instance = json!("hi");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_max_length_absent_any_length_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        let instance = json!("this is a very long string with no max length constraint");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_min_length_zero_allows_empty() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(0),
            ..Default::default()
        };
        let instance = json!("");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_max_length_zero_requires_empty() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            max_length: Some(0),
            ..Default::default()
        };
        let instance = json!("x");
        let actual = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooLong {
                max_length: 0,
                actual_length: 1,
            },
            JsonPointer::root(),
            kl("/maxLength"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_max_length_zero_empty_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            max_length: Some(0),
            ..Default::default()
        };
        let instance = json!("");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_both_constraints_within_range_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(2),
            max_length: Some(10),
            ..Default::default()
        };
        let instance = json!("hello");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_below_min_length_with_max_also_set() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(5),
            max_length: Some(10),
            ..Default::default()
        };
        let instance = json!("hi");
        let actual = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooShort {
                min_length: 5,
                actual_length: 2,
            },
            JsonPointer::root(),
            kl("/minLength"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_above_max_length_with_min_also_set() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(2),
            max_length: Some(4),
            ..Default::default()
        };
        let instance = json!("hello world");
        let actual = validate_usable(&schema, &instance);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooLong {
                max_length: 4,
                actual_length: 11,
            },
            JsonPointer::root(),
            kl("/maxLength"),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_min_length_unicode_code_points() {
        // "日本語" has 3 Unicode code points but 9 UTF-8 bytes.
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            min_length: Some(3),
            max_length: Some(3),
            ..Default::default()
        };
        let instance = json!("日本語");
        assert_eq!(Ok(()), validate_usable(&schema, &instance));
    }

    #[test]
    fn validate_string_pattern_partial_match_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            pattern: Some("a".to_string()),
            ..Default::default()
        };
        let instance = json!("cat");
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_uses_unicode_property_escapes() {
        let schema = JsonSchema {
            pattern: Some(r"\p{Letter}cole".to_string()),
            ..Default::default()
        };
        let instance = json!("l'école");
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_unicode_property_escape_rejects_non_letter() {
        let schema = JsonSchema {
            pattern: Some(r"^\p{Letter}$".to_string()),
            ..Default::default()
        };
        let instance = json!("1");
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::PatternMismatch {
                pattern: r"^\p{Letter}$".into(),
                value: "1".to_string(),
            },
            JsonPointer::root(),
            kl("/pattern"),
        )]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_full_match_passes() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            pattern: Some("^[0-9]+$".to_string()),
            ..Default::default()
        };
        let instance = json!("123");
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_mismatch_fails() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            pattern: Some("^[0-9]+$".to_string()),
            ..Default::default()
        };
        let instance = json!("12a3");
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::PatternMismatch {
                pattern: "^[0-9]+$".into(),
                value: "12a3".to_string(),
            },
            JsonPointer::root(),
            kl("/pattern"),
        )]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_non_string_instance_only_expected_string() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            pattern: Some("^[0-9]+$".to_string()),
            ..Default::default()
        };
        let instance = json!(42);
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_invalid_regex_in_schema() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            pattern: Some("[".to_string()),
            ..Default::default()
        };
        let actual: Result<(), ValidateError> = validate(&schema, &json!("x"));
        let expected: Result<(), ValidateError> = Err(ValidateError::Schema(SchemaError::Compile(
            CompileErrors::new(CompileError::InvalidPattern {
                location: "/pattern".to_string(),
                pattern: "[".to_string(),
                reason: regress::Regex::with_flags("[", "u")
                    .expect_err("invalid pattern")
                    .to_string(),
            }),
        )));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_string_pattern_and_max_length_multiple_errors() {
        let schema = JsonSchema {
            type_: Some(JsonType::String.into()),
            pattern: Some("^[0-9]+$".to_string()),
            max_length: Some(2),
            ..Default::default()
        };
        let instance = json!("12a");
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::TooLong {
                    max_length: 2,
                    actual_length: 3,
                },
                JsonPointer::root(),
                kl("/maxLength"),
            ),
            ValidationError::new(
                ValidationErrorKind::PatternMismatch {
                    pattern: "^[0-9]+$".into(),
                    value: "12a".to_string(),
                },
                JsonPointer::root(),
                kl("/pattern"),
            ),
        ]);
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uuid_format_valid_uuid() {
        let schema: JsonSchema =
            serde_json::from_str(r#"{"type":"string","format":"uuid"}"#).unwrap();
        let instance = json!("550e8400-e29b-41d4-a716-446655440000");
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_usable(&schema, &instance);
        assert_eq!(expected, actual);
    }

    // --- `format` follows the dialect: asserted in drafts 4/6/7, annotation in 2019-09/2020-12 ---

    /// Validates the string `"not-valid"`, which no format accepts, against `schema_json`.
    fn validate_not_valid(
        schema_json: &str,
        settings: &crate::JsonSchemaSettings,
    ) -> ValidationResult {
        let schema: JsonSchema = Schema::new_from_str(schema_json, settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        validate_usable(&schema, &json!("not-valid"))
    }

    fn invalid_format_errors(format: &str) -> ValidationResult {
        Err(vec![ValidationError::new(
            ValidationErrorKind::InvalidFormat {
                format: format.to_string(),
                value: serde_json::Value::String("not-valid".to_string()),
            },
            JsonPointer::root(),
            kl("/format"),
        )])
    }

    #[test]
    fn validate_uuid_format_is_annotation_by_default_in_2020_12() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_not_valid(
            r#"{"type":"string","format":"uuid"}"#,
            &crate::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uuid_format_is_annotation_by_default_in_2019_09() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"https://json-schema.org/draft/2019-09/schema","type":"string","format":"uuid"}"#,
            &crate::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_format_asserted_by_default_in_draft7() {
        let expected: ValidationResult = invalid_format_errors("ipv4");
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"string","format":"ipv4"}"#,
            &crate::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_format_asserted_by_default_in_draft4() {
        let expected: ValidationResult = invalid_format_errors("ipv4");
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"string","format":"ipv4"}"#,
            &crate::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uuid_format_asserted_in_2020_12_with_assertion_override() {
        let settings: crate::JsonSchemaSettings = crate::JsonSchemaSettings::builder()
            .format_mode(crate::FormatMode::Assertion)
            .build();
        let expected: ValidationResult = invalid_format_errors("uuid");
        let actual: ValidationResult =
            validate_not_valid(r#"{"type":"string","format":"uuid"}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uuid_format_is_annotation_in_draft7_with_annotation_override() {
        let settings: crate::JsonSchemaSettings = crate::JsonSchemaSettings::builder()
            .format_mode(crate::FormatMode::Annotation)
            .build();
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"string","format":"uuid"}"#,
            &settings,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_format_asserted_when_spec_version_pinned_to_draft7() {
        let expected: ValidationResult = invalid_format_errors("ipv4");
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"string","format":"ipv4"}"#,
            &crate::JsonSchemaSettings::builder()
                .forced_spec_version(crate::SpecVersion::Draft07)
                .build(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_format_asserted_inside_any_of_in_draft7() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 1,
                causes: vec![ValidationError::new(
                    ValidationErrorKind::InvalidFormat {
                        format: "ipv4".to_string(),
                        value: serde_json::Value::String("not-valid".to_string()),
                    },
                    JsonPointer::root(),
                    kl("/anyOf/0/format"),
                )],
            },
            JsonPointer::root(),
            kl("/anyOf"),
        )]);
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","anyOf":[{"type":"string","format":"ipv4"}]}"#,
            &crate::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_format_ignored_in_a_draft_that_does_not_define_it() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_not_valid(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"string","format":"uuid"}"#,
            &crate::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    // --- Exact numbers: integer rule, bounds, multipleOf, mathematical equality ---

    /// Parses `schema_json` with `settings` and validates `instance_json` against it.
    fn validate_text(
        schema_json: &str,
        instance_json: &str,
        settings: &crate::json_schema::JsonSchemaSettings,
    ) -> ValidationResult {
        let schema: JsonSchema = Schema::new_from_str(schema_json, settings)
            .expect("schema")
            .into_object()
            .expect("schema object");
        let instance: serde_json::Value = serde_json::from_str(instance_json).expect("instance");
        validate_usable(&schema, &instance)
    }

    /// Whether `instance_json` is valid against `schema_json` under default settings.
    fn is_valid(schema_json: &str, instance_json: &str) -> bool {
        validate_text(
            schema_json,
            instance_json,
            &crate::json_schema::JsonSchemaSettings::default(),
        )
        .is_ok()
    }

    /// A JSON number parsed from `text`, exactly as `serde_json` reads it.
    fn num(text: &str) -> serde_json::Number {
        serde_json::from_str(text).expect("number")
    }

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";

    #[test]
    fn min_length_integer_valued_decimal_rejects_shorter_string() {
        let expected: bool = false;
        let actual: bool = is_valid(r#"{"type":"string","minLength":2.0}"#, r#""a""#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_length_integer_valued_decimal_accepts_long_enough_string() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"type":"string","minLength":2.0}"#, r#""ab""#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_items_integer_valued_decimal_rejects_longer_array() {
        let expected: bool = false;
        let actual: bool = is_valid(r#"{"type":"array","maxItems":2.0}"#, "[1,2,3]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_accepts_zero_fraction_float() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"type":"integer"}"#, "1.0");
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_accepts_u64_above_i64_max() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"type":"integer"}"#, "18446744073709551615");
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_accepts_bignum() {
        let expected: bool = true;
        let actual: bool = is_valid(
            r#"{"type":"integer"}"#,
            "12345678910111213141516171819202122232425",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_rejects_fraction() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"type":"integer"}"#,
            "1.5",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_integer_rejects_zero_fraction_float() {
        let expected: bool = false;
        let actual: bool = is_valid(
            &format!(r#"{{"$schema":"{DRAFT4}","type":"integer"}}"#),
            "1.0",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_integer_accepts_u64_above_i64_max() {
        let expected: bool = true;
        let actual: bool = is_valid(
            &format!(r#"{{"$schema":"{DRAFT4}","type":"integer"}}"#),
            "18446744073709551615",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_semantics_setting_overrides_draft() {
        let settings: crate::json_schema::JsonSchemaSettings =
            crate::json_schema::JsonSchemaSettings::builder()
                .integer_semantics(crate::json_schema::IntegerSemantics::Numeric)
                .build();
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_text(
            &format!(r#"{{"$schema":"{DRAFT4}","type":"integer"}}"#),
            "1.0",
            &settings,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_type_error_and_bound_error_are_both_reported() {
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/type"),
            ),
            ValidationError::new(
                ValidationErrorKind::BelowMinimum {
                    minimum: num("2"),
                    actual: num("1.5"),
                },
                JsonPointer::root(),
                kl("/minimum"),
            ),
        ]);
        let actual: ValidationResult = validate_text(
            r#"{"type":"integer","minimum":2}"#,
            "1.5",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn minimum_beyond_f64_precision_rejects_smaller_integer() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::BelowMinimum {
                minimum: num("9007199254740993"),
                actual: num("9007199254740992"),
            },
            JsonPointer::root(),
            kl("/minimum"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"type":"integer","minimum":9007199254740993}"#,
            "9007199254740992",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn maximum_u64_max_accepts_u64_max() {
        let expected: bool = true;
        let actual: bool = is_valid(
            r#"{"type":"integer","maximum":18446744073709551615}"#,
            "18446744073709551615",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn maximum_integer_rejects_float_just_above() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::AboveMaximum {
                maximum: num("300"),
                actual: num("300.5"),
            },
            JsonPointer::root(),
            kl("/maximum"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"maximum":300}"#,
            "300.5",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn minimum_applies_without_type() {
        let expected: bool = false;
        let actual: bool = is_valid(r#"{"minimum":1.1}"#, "0.6");
        assert_eq!(expected, actual);
    }

    #[test]
    fn numeric_keywords_ignore_non_numbers() {
        let expected: bool = true;
        let actual: bool = is_valid(
            r#"{"minimum":1,"maximum":0,"exclusiveMinimum":1,"exclusiveMaximum":0,"multipleOf":7}"#,
            r#""x""#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_minimum_rejects_boundary() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotAboveExclusiveMinimum {
                exclusive_minimum: num("1.1"),
                actual: num("1.1"),
            },
            JsonPointer::root(),
            kl("/exclusiveMinimum"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"exclusiveMinimum":1.1}"#,
            "1.1",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_minimum_accepts_above() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"exclusiveMinimum":1.1}"#, "1.2");
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_maximum_rejects_boundary() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotBelowExclusiveMaximum {
                exclusive_maximum: num("3"),
                actual: num("3.0"),
            },
            JsonPointer::root(),
            kl("/exclusiveMaximum"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"exclusiveMaximum":3}"#,
            "3.0",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_maximum_accepts_below() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"exclusiveMaximum":3}"#, "2.9");
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_maximum_equal_large_float_is_invalid() {
        let expected: bool = false;
        let actual: bool = is_valid(
            r#"{"exclusiveMaximum":9.727837981879871e+26}"#,
            "9.727837981879871e+26",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_boolean_exclusive_minimum_rejects_boundary() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotAboveExclusiveMinimum {
                exclusive_minimum: num("1.1"),
                actual: num("1.1"),
            },
            JsonPointer::root(),
            kl("/exclusiveMinimum"),
        )]);
        let actual: ValidationResult = validate_text(
            &format!(r#"{{"$schema":"{DRAFT4}","minimum":1.1,"exclusiveMinimum":true}}"#),
            "1.1",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-4 boolean bound under `not` is normalised like one at the root: `not` of
    /// "above 100" accepts 99 and 100 and rejects 101.
    #[test]
    fn draft4_boolean_exclusive_minimum_under_not() {
        let schema: String =
            format!(r#"{{"$schema":"{DRAFT4}","not":{{"minimum":100,"exclusiveMinimum":true}}}}"#);
        let expected: Vec<bool> = vec![true, true, false];
        let actual: Vec<bool> = ["99", "100", "101"]
            .iter()
            .map(|instance: &&str| is_valid(&schema, instance))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Draft-4 boolean bounds in `additionalItems`, `patternProperties` and `dependencies`
    /// are read as bounds, inclusive or exclusive as written.
    #[test]
    fn draft4_boolean_exclusive_bounds_in_raw_subschemas() {
        let schema: String = format!(
            r#"{{"$schema":"{DRAFT4}","items":[{{}}],"additionalItems":{{"maximum":5,"exclusiveMaximum":true}},"patternProperties":{{"^a":{{"minimum":1,"exclusiveMinimum":false}}}},"dependencies":{{"b":{{"properties":{{"b":{{"maximum":2,"exclusiveMaximum":true}}}}}}}}}}"#
        );
        let instances: [&str; 6] = [
            "[0, 4]",
            "[0, 5]",
            r#"{"a": 1}"#,
            r#"{"a": 0}"#,
            r#"{"b": 1}"#,
            r#"{"b": 2}"#,
        ];
        let expected: Vec<bool> = vec![true, false, true, false, true, false];
        let actual: Vec<bool> = instances
            .iter()
            .map(|instance: &&str| is_valid(&schema, instance))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_false_exclusive_maximum_keeps_inclusive_boundary() {
        let expected: bool = true;
        let actual: bool = is_valid(
            &format!(r#"{{"$schema":"{DRAFT4}","maximum":3.0,"exclusiveMaximum":false}}"#),
            "3.0",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_rejects_non_multiple() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotMultipleOf {
                multiple_of: num("1.5"),
                actual: num("35"),
            },
            JsonPointer::root(),
            kl("/multipleOf"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"multipleOf":1.5}"#,
            "35",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_accepts_small_decimal_multiple() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"multipleOf":0.0001}"#, "0.0075");
        assert_eq!(expected, actual);
    }

    // --- Numbers beyond 64 bits: rounded to `f64` by default, exact with
    // `arbitrary-precision` ---

    const TWO_POW_64: &str = "18446744073709551616";
    const TWO_POW_64_PLUS_ONE: &str = "18446744073709551617";

    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn const_two_pow_64_accepts_its_successor_rounded_to_one_f64() {
        let expected: bool = true;
        let actual: bool = is_valid(&format!(r#"{{"const":{TWO_POW_64}}}"#), TWO_POW_64_PLUS_ONE);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn const_two_pow_64_rejects_its_successor() {
        let expected: bool = false;
        let actual: bool = is_valid(&format!(r#"{{"const":{TWO_POW_64}}}"#), TWO_POW_64_PLUS_ONE);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn const_bignum_accepts_it_written_with_an_exponent() {
        let expected: bool = true;
        let actual: bool = is_valid(
            &format!(r#"{{"const":{TWO_POW_64}}}"#),
            "1.8446744073709551616e19",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn enum_two_pow_64_rejects_its_successor() {
        let expected: bool = false;
        let actual: bool = is_valid(
            &format!(r#"{{"enum":[{TWO_POW_64}, "a"]}}"#),
            TWO_POW_64_PLUS_ONE,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn enum_matches_its_bignum_exactly() {
        let expected: bool = true;
        let actual: bool = is_valid(
            &format!(r#"{{"enum":[{TWO_POW_64}, {TWO_POW_64_PLUS_ONE}]}}"#),
            TWO_POW_64_PLUS_ONE,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn unique_items_two_pow_64_and_its_successor_are_duplicates_rounded_to_one_f64() {
        let expected: bool = false;
        let actual: bool = is_valid(
            r#"{"uniqueItems":true}"#,
            &format!("[{TWO_POW_64}, {TWO_POW_64_PLUS_ONE}]"),
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn unique_items_two_pow_64_and_its_successor_are_unique() {
        let expected: bool = true;
        let actual: bool = is_valid(
            r#"{"uniqueItems":true}"#,
            &format!("[{TWO_POW_64}, {TWO_POW_64_PLUS_ONE}]"),
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn unique_items_bignum_written_two_ways_is_a_duplicate() {
        let expected: bool = false;
        let actual: bool = is_valid(
            r#"{"uniqueItems":true}"#,
            &format!("[{TWO_POW_64}, 1.8446744073709551616e19]"),
        );
        assert_eq!(expected, actual);
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn maximum_two_pow_64_accepts_its_successor_rounded_to_one_f64() {
        let expected: bool = true;
        let actual: bool = is_valid(
            &format!(r#"{{"maximum":{TWO_POW_64}}}"#),
            TWO_POW_64_PLUS_ONE,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn maximum_two_pow_64_rejects_its_successor_with_exact_numbers() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::AboveMaximum {
                maximum: num(TWO_POW_64),
                actual: num(TWO_POW_64_PLUS_ONE),
            },
            JsonPointer::root(),
            kl("/maximum"),
        )]);
        let actual: ValidationResult = validate_text(
            &format!(r#"{{"maximum":{TWO_POW_64}}}"#),
            TWO_POW_64_PLUS_ONE,
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn maximum_error_displays_numbers_as_written() {
        let schema: JsonSchema = Schema::new_from_str(
            &format!(r#"{{"maximum":{TWO_POW_64}}}"#),
            &crate::json_schema::JsonSchemaSettings::default(),
        )
        .expect("schema")
        .into_object()
        .expect("schema object");
        let instance: serde_json::Value =
            serde_json::from_str(TWO_POW_64_PLUS_ONE).expect("instance");
        let expected: Vec<String> = vec![
            "root: value 18446744073709551617 is above maximum 18446744073709551616".to_string(),
        ];
        let actual: Vec<String> = validate_usable(&schema, &instance)
            .expect_err("above maximum")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn minimum_two_pow_64_plus_one_rejects_two_pow_64() {
        let expected: bool = false;
        let actual: bool = is_valid(
            &format!(r#"{{"minimum":{TWO_POW_64_PLUS_ONE}}}"#),
            TWO_POW_64,
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn exclusive_maximum_decimal_beyond_f64_precision() {
        // The official suite's `optional/bignum.json` case.
        let expected: bool = false;
        let actual: bool = is_valid(
            r#"{"exclusiveMaximum":972783798187987123879878123.18878137}"#,
            "972783798187987123879878123.188781371",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn minimum_number_beyond_f64_range() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_valid(r#"{"type":"number","minimum":1e400}"#, "1e401"),
            is_valid(r#"{"type":"number","minimum":1e400}"#, "1e308"),
        );
        assert_eq!(expected, actual);
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn multiple_of_two_accepts_two_pow_64_successor_rounded_to_one_f64() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"multipleOf":2}"#, TWO_POW_64_PLUS_ONE);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn multiple_of_two_distinguishes_two_pow_64_and_its_successor() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_valid(r#"{"multipleOf":2}"#, TWO_POW_64),
            is_valid(r#"{"multipleOf":2}"#, TWO_POW_64_PLUS_ONE),
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn multiple_of_accepts_tiny_positive_divisor() {
        // `1e-400` underflows to `0.0` as an `f64`; exactly, it is positive.
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"multipleOf":1e-400}"#, "3");
        assert_eq!(expected, actual);
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn draft4_integer_rejects_bignum_read_as_f64() {
        let expected: bool = false;
        let actual: bool = is_valid(
            &format!(r#"{{"$schema":"{DRAFT4}","type":"integer"}}"#),
            "12345678910111213141516171819202122232425262728293031",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn draft4_integer_accepts_bignum_written_without_fraction() {
        let expected: bool = true;
        let actual: bool = is_valid(
            &format!(r#"{{"$schema":"{DRAFT4}","type":"integer"}}"#),
            "12345678910111213141516171819202122232425262728293031",
        );
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn integer_rejects_fraction_beyond_f64_precision() {
        let expected: bool = false;
        let actual: bool = is_valid(r#"{"type":"integer"}"#, "10000000000000000000.5");
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_integer_accepts_huge_whole_float() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"type":"integer","multipleOf":0.5}"#, "1e308");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_matches_mathematically_equal_number() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"enum":[0]}"#, "0.0");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_matches_mathematically_equal_nested_number() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"enum":[[1]]}"#, "[1.0]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_number_does_not_match_boolean() {
        let expected: bool = false;
        let actual: bool = is_valid(r#"{"enum":[0]}"#, "false");
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_matches_mathematically_equal_number() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"const":-2.0}"#, "-2");
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_null_rejects_zero() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::NotConst {
                expected: "null".into(),
                actual: "0".to_string(),
            },
            JsonPointer::root(),
            kl("/const"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"const":null}"#,
            "0",
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_null_accepts_null() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"const":null}"#, "null");
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_rejects_mathematically_equal_numbers() {
        let expected: bool = false;
        let actual: bool = is_valid(r#"{"type":"array","uniqueItems":true}"#, "[1, 1.0]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_applies_without_type() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::DuplicateArrayItems {
                duplicate_value: r#"{"a":1,"b":2}"#.to_string(),
            },
            JsonPointer::root(),
            kl("/uniqueItems"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"uniqueItems":true}"#,
            r#"[{"a": 1, "b": 2}, {"b": 2, "a": 1}]"#,
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_accepts_distinct_values() {
        let expected: bool = true;
        let actual: bool = is_valid(
            r#"{"uniqueItems":true}"#,
            r#"[0, false, null, "0", [0], {"a": 0}, 1.5]"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_rejects_duplicate_in_long_array() {
        let mut items: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        items.push("17.0".to_string());
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::DuplicateArrayItems {
                duplicate_value: "17.0".to_string(),
            },
            JsonPointer::root(),
            kl("/uniqueItems"),
        )]);
        let actual: ValidationResult = validate_text(
            r#"{"uniqueItems":true}"#,
            &format!("[{}]", items.join(",")),
            &crate::json_schema::JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_accepts_distinct_long_array() {
        let items: Vec<String> = (0..40).map(|i| format!("{i}.5")).collect();
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"uniqueItems":true}"#, &format!("[{}]", items.join(",")));
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_items_false_allows_duplicates() {
        let expected: bool = true;
        let actual: bool = is_valid(r#"{"uniqueItems":false}"#, "[1, 1]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn numeric_error_messages_show_exact_values() {
        let errors: Vec<ValidationError> = validate_text(
            r#"{"minimum":9007199254740993,"exclusiveMaximum":0,"multipleOf":2}"#,
            "9007199254740991",
            &crate::json_schema::JsonSchemaSettings::default(),
        )
        .expect_err("invalid");
        let expected: Vec<String> = vec![
            "root: value 9007199254740991 is below minimum 9007199254740993".to_string(),
            "root: value 9007199254740991 is not below exclusiveMaximum 0".to_string(),
            "root: value 9007199254740991 is not a multiple of 2".to_string(),
        ];
        let actual: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(expected, actual);
    }

    /// Validates `instance_json` against the schema document `schema_json` (which may be a
    /// boolean schema) under default settings.
    fn validate_document(schema_json: &str, instance_json: &str) -> ValidationResult {
        let schema: Schema = Schema::try_from(schema_json).expect("schema");
        let instance: serde_json::Value = serde_json::from_str(instance_json).expect("instance");
        validate_usable(&schema, &instance)
    }

    /// `type: ["integer", "string"]`.
    fn integer_or_string() -> crate::json_schema::TypeSet {
        [JsonType::Integer, JsonType::String].into_iter().collect()
    }

    #[test]
    fn type_array_accepts_listed_integer() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(r#"{"type":["integer","string"]}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_array_accepts_listed_string() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult =
            validate_document(r#"{"type":["integer","string"]}"#, r#""x""#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_array_rejects_unlisted_type() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedType {
                expected: integer_or_string(),
                got: "boolean".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult =
            validate_document(r#"{"type":["integer","string"]}"#, "true");
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_null_accepts_null() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(r#"{"type":"null"}"#, "null");
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_null_rejects_string() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNull {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"type":"null"}"#, r#""x""#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_null_rejects_number() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedNull {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"type":"null"}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_type_set_rejects_null() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedType {
                expected: crate::json_schema::TypeSet::empty(),
                got: "null".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"type":[]}"#, "null");
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_type_set_rejects_object() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedType {
                expected: crate::json_schema::TypeSet::empty(),
                got: "object".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"type":[]}"#, "{}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_array_with_integer_rejects_zero_fraction_float_under_draft4() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::ExpectedType {
                expected: integer_or_string(),
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]);
        let actual: ValidationResult = validate_document(
            &format!(r#"{{"$schema":"{DRAFT4}","type":["integer","string"]}}"#),
            "1.0",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_array_with_integer_accepts_zero_fraction_float_under_2020_12() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":["integer","string"]}"#,
            "1.0",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_true_schema_accepts_anything() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document("true", r#"{"a":[1,null]}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_false_schema_rejects_at_root() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root(),
            kl(""),
        )]);
        let actual: ValidationResult = validate_document("false", "null");
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_true_schema_ref_accepts_anything() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_usable(SchemaRef::Bool(true), &json!("x"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_false_schema_ref_rejects_at_root() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root(),
            kl(""),
        )]);
        let actual: ValidationResult = validate_usable(SchemaRef::Bool(false), &json!("x"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn false_property_schema_rejects_present_property() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root().push("a"),
            kl("/properties/a"),
        )]);
        let actual: ValidationResult =
            validate_document(r#"{"properties":{"a":false}}"#, r#"{"a":1}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn false_property_schema_accepts_absent_property() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult =
            validate_document(r#"{"properties":{"a":false}}"#, r#"{"b":1}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn false_items_rejects_each_element() {
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::FalseSchema,
                JsonPointer::root().push("0"),
                kl("/items"),
            ),
            ValidationError::new(
                ValidationErrorKind::FalseSchema,
                JsonPointer::root().push("1"),
                kl("/items"),
            ),
        ]);
        let actual: ValidationResult = validate_document(r#"{"items":false}"#, "[1,2]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn false_items_accepts_empty_array() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(r#"{"items":false}"#, "[]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn true_items_accepts_any_elements() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(r#"{"items":true}"#, r#"[1,"a",null]"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_true_allows_extra_key() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(
            r#"{"properties":{"a":{"type":"string"}},"additionalProperties":true}"#,
            r#"{"a":"x","b":1}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_false_def_rejects() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root().push("a"),
            kl("/properties/a/$ref"),
        )]);
        let actual: ValidationResult = validate_document(
            r##"{"$defs":{"never":false},"properties":{"a":{"$ref":"#/$defs/never"}}}"##,
            r#"{"a":1}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_to_true_def_accepts() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(
            r##"{"$defs":{"any":true},"properties":{"a":{"$ref":"#/$defs/any"}}}"##,
            r#"{"a":1}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_false_then_true_passes() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(r#"{"anyOf":[false,true]}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn all_of_true_and_false_fails() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root(),
            kl("/allOf/1"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"allOf":[true,false]}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_two_true_schemas_fails() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MultipleSubschemasMatched {
                subschema_count: 2,
                match_count: 2,
            },
            JsonPointer::root(),
            kl("/oneOf"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"oneOf":[true,true]}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_length_applies_without_type() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooShort {
                min_length: 2,
                actual_length: 1,
            },
            JsonPointer::root(),
            kl("/minLength"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"minLength":2}"#, r#""a""#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_length_ignores_non_string_without_type() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult = validate_document(r#"{"minLength":2}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_applies_without_type() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::TooFewItems {
                min_items: 2,
                actual_count: 1,
            },
            JsonPointer::root(),
            kl("/minItems"),
        )]);
        let actual: ValidationResult = validate_document(r#"{"minItems":2}"#, "[1]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_applies_with_object_or_null_type() {
        let expected: ValidationResult = Err(vec![ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "a".to_string(),
            },
            JsonPointer::root(),
            kl("/required"),
        )]);
        let actual: ValidationResult =
            validate_document(r#"{"type":["object","null"],"required":["a"]}"#, "{}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_ignores_null_with_object_or_null_type() {
        let expected: ValidationResult = Ok(());
        let actual: ValidationResult =
            validate_document(r#"{"type":["object","null"],"required":["a"]}"#, "null");
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_mismatch_reports_other_keywords_too() {
        let expected: ValidationResult = Err(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/type"),
            ),
            ValidationError::new(
                ValidationErrorKind::BelowMinimum {
                    minimum: num("5"),
                    actual: num("1"),
                },
                JsonPointer::root(),
                kl("/minimum"),
            ),
        ]);
        let actual: ValidationResult = validate_document(r#"{"type":"string","minimum":5}"#, "1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn validation_error_false_schema_display() {
        let err: ValidationError = ValidationError::new(
            ValidationErrorKind::FalseSchema,
            JsonPointer::root().push("a"),
            kl("/properties/a"),
        );
        let expected: String = "/a: no value is allowed here (schema is false)".to_string();
        let actual: String = err.to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validation_error_expected_null_display() {
        let err: ValidationError = ValidationError::new(
            ValidationErrorKind::ExpectedNull {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        );
        let expected: String = "root: expected null, got string".to_string();
        let actual: String = err.to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validation_error_expected_type_display() {
        let err: ValidationError = ValidationError::new(
            ValidationErrorKind::ExpectedType {
                expected: integer_or_string(),
                got: "boolean".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        );
        let expected: String = "root: expected one of [integer, string], got boolean".to_string();
        let actual: String = err.to_string();
        assert_eq!(expected, actual);
    }
}
