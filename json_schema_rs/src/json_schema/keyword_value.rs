//! The value each keyword takes in each draft: the type its draft's metaschema gives it. Parsing
//! and the validator check keyword values by this one table, at every position (DESIGN.md,
//! *Keyword values*).

use super::dialect::{
    Dialect, ExclusiveBounds, IntegerSemantics, Keyword, SubschemaPosition, VocabularyKind,
    VocabularySet,
};
use super::type_set::TypeSet;
use crate::number;
use serde::Deserialize;
use serde_json::Value;

/// What strict draft 3 says `required` must be.
const DRAFT3_REQUIRED: &str = "a boolean: put \"required\": true in the property's own schema (an \
    array of names is draft 4's form, which `lenient_draft3_keywords` accepts)";

/// What strict draft 3 says `exclusiveMinimum` must be.
const DRAFT3_EXCLUSIVE_MINIMUM: &str = "a boolean beside \"minimum\" (a number is draft 6's form, \
    which `lenient_draft3_keywords` accepts)";

/// What strict draft 3 says `exclusiveMaximum` must be.
const DRAFT3_EXCLUSIVE_MAXIMUM: &str = "a boolean beside \"maximum\" (a number is draft 6's form, \
    which `lenient_draft3_keywords` accepts)";

/// The JSON a keyword's value must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueShape {
    /// Any JSON value (`const`, `default`).
    Any,
    /// A string.
    String,
    /// A boolean.
    Boolean,
    /// A boolean in strict draft 3 where a later draft has another form; this is what an error
    /// says it must be, which names that form.
    Draft3Boolean(&'static str),
    /// A number.
    Number,
    /// A number strictly greater than 0 (`multipleOf`).
    PositiveNumber,
    /// A non-negative integer by value (`minLength`, `maxItems`, ...).
    Count,
    /// `maxLength` in drafts 0 to 3: any integer, since their metaschemas set no minimum.
    Integer,
    /// Draft 4's `exclusiveMinimum` / `exclusiveMaximum`: a boolean. A number is accepted too
    /// and kept as the bound it states (DESIGN.md, *minimum / exclusive bounds*).
    BooleanBound,
    /// A type name or an array of type names (`type`).
    Types,
    /// `type` in drafts 0 to 3 and draft 3's `disallow`: a type name (`"any"` too), or an array
    /// of type names and schemas, which may be empty and must be `distinct` from draft 2.
    TypesOrSchemas { distinct: bool },
    /// `disallow` in drafts 0 to 2: a type name or an array of type names, `distinct` in draft 2.
    Names { distinct: bool },
    /// An array (`enum`, `examples`).
    Array,
    /// `enum` in drafts 0 to 3: an array of at least one value, `distinct` from draft 2.
    Values { distinct: bool },
    /// An array of strings (`required`).
    Strings,
    /// `required` where draft 4's keywords are read in draft 3 too: a boolean (draft 3's form) or
    /// an array of strings (draft 4's).
    BooleanOrStrings,
    /// A schema: an object or a boolean.
    Schema,
    /// `requires` in drafts 0 to 2: a property name or a schema.
    NameOrSchema,
    /// An array of schemas (`allOf`, `prefixItems`).
    Schemas,
    /// A schema or an array of schemas (`items` before 2020-12).
    SchemaOrSchemas,
    /// An object whose values are schemas (`properties`, `$defs`).
    SchemaMap,
    /// An object whose values are booleans (`$vocabulary`).
    BooleanMap,
    /// An object whose values are arrays of strings (`dependentRequired`).
    StringsMap,
    /// An object whose values are schemas or arrays of strings (`dependencies`).
    Dependencies,
    /// Draft 3's `dependencies`: also a string, for an array of that one name.
    DependenciesOrNames,
}

impl ValueShape {
    /// Whether `value` has this shape, where a schema may be a boolean.
    pub(crate) fn fits(self, value: &Value) -> bool {
        self.fits_in(value, true)
    }

    /// Whether `value` has this shape, where a schema is an object and, when `boolean_schemas`,
    /// also a boolean (see [`takes_boolean_schemas`]).
    pub(crate) fn fits_in(self, value: &Value, boolean_schemas: bool) -> bool {
        let schema = |v: &Value| v.is_object() || (boolean_schemas && v.is_boolean());
        let strings =
            |v: &Value| matches!(v, Value::Array(items) if items.iter().all(Value::is_string));
        match (self, value) {
            (ValueShape::Any, _)
            | (ValueShape::String, Value::String(_))
            | (
                ValueShape::Boolean | ValueShape::Draft3Boolean(_) | ValueShape::BooleanBound,
                Value::Bool(_),
            )
            | (ValueShape::Number | ValueShape::BooleanBound, Value::Number(_))
            | (ValueShape::Array, Value::Array(_)) => true,
            (ValueShape::PositiveNumber, Value::Number(n)) => number::is_positive(n),
            (ValueShape::Count, Value::Number(n)) => number::non_negative_integer(n).is_some(),
            (ValueShape::Integer, Value::Number(n)) => {
                number::non_negative_integer(n).is_some()
                    || number::is_negative_integer(n, IntegerSemantics::Numeric)
            }
            (ValueShape::Types, v) => TypeSet::deserialize(v).is_ok(),
            (ValueShape::Strings, v) => strings(v),
            (ValueShape::BooleanOrStrings, v) => v.is_boolean() || strings(v),
            (ValueShape::TypesOrSchemas { distinct }, Value::Array(items)) => {
                // Drafts 0 to 3 allow names they do not define (§5.1).
                items
                    .iter()
                    .all(|item| item.is_string() || item.is_object())
                    && (!distinct || number::first_duplicate(items).is_none())
            }
            (ValueShape::Names { distinct }, Value::Array(items)) => {
                items.iter().all(Value::is_string)
                    && (!distinct || number::first_duplicate(items).is_none())
            }
            (ValueShape::TypesOrSchemas { .. } | ValueShape::Names { .. }, v) => v.is_string(),
            (ValueShape::Values { distinct }, Value::Array(items)) => {
                !items.is_empty() && (!distinct || number::first_duplicate(items).is_none())
            }
            (ValueShape::NameOrSchema, v) => v.is_string() || schema(v),
            (ValueShape::Schemas | ValueShape::SchemaOrSchemas, Value::Array(items)) => {
                items.iter().all(schema)
            }
            (ValueShape::Schema | ValueShape::SchemaOrSchemas, v) => schema(v),
            (ValueShape::SchemaMap, Value::Object(map)) => map.values().all(schema),
            (ValueShape::BooleanMap, Value::Object(map)) => map.values().all(Value::is_boolean),
            (ValueShape::StringsMap, Value::Object(map)) => map.values().all(strings),
            (ValueShape::Dependencies, Value::Object(map)) => {
                map.values().all(|v| schema(v) || strings(v))
            }
            (ValueShape::DependenciesOrNames, Value::Object(map)) => map
                .values()
                .all(|v| schema(v) || strings(v) || v.is_string()),
            _ => false,
        }
    }

    /// What the value must be, for an error message, where a schema may be a boolean.
    pub(crate) fn expected(self) -> &'static str {
        self.expected_in(true)
    }

    /// What the value must be, for an error message, where a schema is an object and, when
    /// `boolean_schemas`, also a boolean.
    pub(crate) fn expected_in(self, boolean_schemas: bool) -> &'static str {
        match (self, boolean_schemas) {
            (ValueShape::Any, _) => "any JSON value",
            (ValueShape::String, _) => "a string",
            (ValueShape::Boolean | ValueShape::BooleanBound, _) => "a boolean",
            (ValueShape::Draft3Boolean(expected), _) => expected,
            (ValueShape::Number, _) => "a number",
            (ValueShape::PositiveNumber, _) => "a number strictly greater than 0",
            (ValueShape::Count, _) => "a non-negative integer",
            (ValueShape::Types | ValueShape::Names { distinct: false }, _) => {
                "a type name or an array of type names"
            }
            (ValueShape::Integer, _) => "an integer",
            (ValueShape::TypesOrSchemas { distinct: true }, _) => {
                "a type name, or an array of distinct type names and schemas (put a schema in an \
                 array)"
            }
            (ValueShape::TypesOrSchemas { distinct: false }, _) => {
                "a type name, or an array of type names and schemas (put a schema in an array)"
            }
            (ValueShape::Names { distinct: true }, _) => {
                "a type name or an array of distinct type names"
            }
            (ValueShape::Values { distinct: true }, _) => {
                "an array of distinct values, at least one"
            }
            (ValueShape::Values { distinct: false }, _) => "an array of at least one value",
            (ValueShape::NameOrSchema, _) => "a property name or a schema (an object)",
            (ValueShape::BooleanOrStrings, _) => "a boolean or an array of strings",
            (ValueShape::Array, _) => "an array",
            (ValueShape::Strings, _) => "an array of strings",
            (ValueShape::Schema, true) => "a schema (an object or a boolean)",
            (ValueShape::Schema, false) => "a schema (an object)",
            (ValueShape::Schemas, true) => "an array of schemas",
            (ValueShape::Schemas, false) => "an array of schemas (objects)",
            (ValueShape::SchemaOrSchemas, true) => {
                "a schema (an object or a boolean) or an array of schemas"
            }
            (ValueShape::SchemaOrSchemas, false) => {
                "a schema (an object) or an array of schemas (objects)"
            }
            (ValueShape::SchemaMap, true) => "an object whose values are schemas",
            (ValueShape::SchemaMap, false) => "an object whose values are schemas (objects)",
            (ValueShape::BooleanMap, _) => "an object whose values are booleans",
            (ValueShape::StringsMap, _) => "an object whose values are arrays of strings",
            (ValueShape::Dependencies, true) => {
                "an object whose values are schemas or arrays of strings"
            }
            (ValueShape::Dependencies, false) => {
                "an object whose values are schemas (objects) or arrays of strings"
            }
            (ValueShape::DependenciesOrNames, _) => {
                "an object whose values are schemas (objects), strings or arrays of strings"
            }
        }
    }
}

/// Whether a schema in the value of `keyword` (one of `dialect`'s) may be a boolean: from
/// draft 6 everywhere; in draft 4 only as the whole value of `additionalProperties` or
/// `additionalItems`, the two keywords its metaschema lets take a boolean.
pub(crate) fn takes_boolean_schemas(keyword: &str, dialect: Dialect) -> bool {
    dialect.boolean_schemas() || matches!(keyword, "additionalProperties" | "additionalItems")
}

/// What defines a keyword, which decides when its value is checked (see [`checked_shape`]).
#[derive(Clone, Copy)]
enum Owner {
    /// The core vocabulary (every draft's identifiers and references).
    Core,
    /// A vocabulary other than core.
    Vocabulary(VocabularyKind),
    /// `format`: the format vocabularies (2019-09's `format`, 2020-12's `format-annotation` and
    /// `format-assertion`).
    Format,
    /// The standard metaschema itself, outside every vocabulary: `definitions` and
    /// `dependencies`, which the 2019-09 and 2020-12 metaschemas keep for compatibility.
    /// Before 2019-09, the draft's metaschema.
    Metaschema,
}

/// The shape of the value of `keyword` (one of `dialect`'s) and what defines the keyword, or
/// `None` when it takes any value.
fn keyword_value(keyword: &Keyword, dialect: Dialect) -> Option<(ValueShape, Owner)> {
    use ValueShape as S;
    use VocabularyKind as V;
    let core = |shape: ValueShape| Some((shape, Owner::Core));
    let applicator = |shape: ValueShape| Some((shape, Owner::Vocabulary(V::Applicator)));
    let validation = |shape: ValueShape| Some((shape, Owner::Vocabulary(V::Validation)));
    let meta_data = |shape: ValueShape| Some((shape, Owner::Vocabulary(V::MetaData)));
    let content = |shape: ValueShape| Some((shape, Owner::Vocabulary(V::Content)));
    let distinct: bool = !dialect.before_draft2();
    match keyword.name {
        // The metaschemas of drafts 0 to 2 set no type for these: a value that is no string
        // names nothing.
        "$schema" | "id" | "$ref" if dialect.before_draft3() => core(S::Any),
        "$schema" | "$id" | "id" | "$ref" | "$anchor" | "$dynamicAnchor" | "$dynamicRef"
        | "$recursiveRef" | "$comment" => core(S::String),
        "$recursiveAnchor" => core(S::Boolean),
        "$vocabulary" => core(S::BooleanMap),
        "$defs" => core(S::SchemaMap),
        "definitions" => Some((S::SchemaMap, Owner::Metaschema)),
        "properties" | "patternProperties" | "dependentSchemas" => applicator(S::SchemaMap),
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => applicator(S::Schemas),
        "items" => applicator(match keyword.subschemas {
            Some(SubschemaPosition::SingleOrArray) => S::SchemaOrSchemas,
            _ => S::Schema,
        }),
        "dependencies" if dialect.draft3_forms() => {
            Some((S::DependenciesOrNames, Owner::Metaschema))
        }
        "dependencies" => Some((S::Dependencies, Owner::Metaschema)),
        "additionalProperties"
        | "additionalItems"
        | "propertyNames"
        | "contains"
        | "not"
        | "if"
        | "then"
        | "else" => applicator(S::Schema),
        "unevaluatedItems" | "unevaluatedProperties" => {
            Some((S::Schema, Owner::Vocabulary(V::Unevaluated)))
        }
        "disallow" if dialect.before_draft3() => validation(S::Names { distinct }),
        "type" | "disallow" if dialect.draft3_forms() => validation(S::TypesOrSchemas { distinct }),
        "type" => validation(S::Types),
        "extends" => applicator(S::SchemaOrSchemas),
        "enum" if dialect.draft3_forms() => validation(S::Values { distinct }),
        "enum" => validation(S::Array),
        "const" => validation(S::Any),
        "multipleOf" | "divisibleBy" => validation(S::PositiveNumber),
        "minimum" | "maximum" => validation(S::Number),
        "exclusiveMinimum" | "exclusiveMaximum" => validation(match dialect.exclusive_bounds {
            ExclusiveBounds::BooleanModifier if dialect.strict_draft3() => {
                S::Draft3Boolean(if keyword.name == "exclusiveMinimum" {
                    DRAFT3_EXCLUSIVE_MINIMUM
                } else {
                    DRAFT3_EXCLUSIVE_MAXIMUM
                })
            }
            ExclusiveBounds::BooleanModifier => S::BooleanBound,
            ExclusiveBounds::Numeric => S::Number,
        }),
        "maxLength" if dialect.draft3_forms() => validation(S::Integer),
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minContains" | "maxContains"
        | "minProperties" | "maxProperties" | "maxDecimal" => validation(S::Count),
        "pattern" => validation(S::String),
        "uniqueItems" | "minimumCanEqual" | "maximumCanEqual" | "optional" => {
            validation(S::Boolean)
        }
        "requires" => applicator(S::NameOrSchema),
        "required" if dialect.strict_draft3() => validation(S::Draft3Boolean(DRAFT3_REQUIRED)),
        "required" if dialect.draft3_forms() => validation(S::BooleanOrStrings),
        "required" => validation(S::Strings),
        "dependentRequired" => validation(S::StringsMap),
        "title" | "description" => meta_data(S::String),
        "default" => meta_data(S::Any),
        "deprecated" | "readOnly" | "writeOnly" => meta_data(S::Boolean),
        "examples" => meta_data(S::Array),
        "contentEncoding" | "contentMediaType" => content(S::String),
        "contentSchema" => content(S::Schema),
        "format" => Some((S::String, Owner::Format)),
        _ => None,
    }
}

/// Whether `dialect` reads the keywords of `vocabulary`: it is in force, or, for
/// [`VocabularyKind::Unevaluated`] in a draft that declares no vocabulary of that name
/// (2019-09 keeps `unevaluated*` in its applicator vocabulary), the applicators are.
pub(crate) fn vocabulary_read(dialect: Dialect, vocabulary: VocabularyKind) -> bool {
    dialect.vocabulary_active(vocabulary)
        || (vocabulary == VocabularyKind::Unevaluated
            && dialect.vocabulary_active(VocabularyKind::Applicator)
            && !dialect
                .vocabularies()
                .iter()
                .any(|v| VocabularyKind::from_uri(v.uri) == Some(VocabularyKind::Unevaluated)))
}

/// Whether the vocabulary that defines `keyword` (one of `dialect`'s) lets validation read it.
/// Annotations, `format` and the content keywords count whatever vocabularies are in force: the
/// validator's own settings say whether they assert. `dependencies` and `definitions` hold
/// schemas, so they go with the applicators.
#[cfg(feature = "codegen")]
pub(crate) fn evaluated(keyword: &Keyword, dialect: Dialect) -> bool {
    use VocabularyKind as V;
    let Some((_, owner)) = keyword_value(keyword, dialect) else {
        return false;
    };
    match owner {
        Owner::Metaschema => vocabulary_read(dialect, V::Applicator),
        Owner::Vocabulary(vocabulary @ (V::Applicator | V::Unevaluated | V::Validation)) => {
            vocabulary_read(dialect, vocabulary)
        }
        Owner::Core
        | Owner::Format
        | Owner::Vocabulary(
            V::Core | V::MetaData | V::FormatAnnotation | V::FormatAssertion | V::Content,
        ) => true,
    }
}

/// The shape the value of `keyword` (one of `dialect`'s) must have, or `None` when nothing checks
/// it: `dialect` gives it no shape, or what defines it is not in force. With
/// `vocabularies_known` false (a document whose metaschema is not known yet), only the core
/// vocabulary is checked; the validator checks the rest once the registry has read the
/// metaschema's `$vocabulary`. `format` is checked when a format vocabulary is in force;
/// `definitions` and `dependencies` only under a standard metaschema (its vocabularies are
/// [`VocabularySet::standard`]), the only place they are defined from 2019-09.
pub(crate) fn checked_shape(
    keyword: &Keyword,
    dialect: Dialect,
    vocabularies_known: bool,
) -> Option<ValueShape> {
    let (shape, owner) = keyword_value(keyword, dialect)?;
    let checked: bool = match owner {
        Owner::Core => true,
        _ if !vocabularies_known => false,
        Owner::Vocabulary(vocabulary) => vocabulary_read(dialect, vocabulary),
        Owner::Format => {
            dialect.vocabulary_active(VocabularyKind::FormatAnnotation)
                || dialect.vocabulary_active(VocabularyKind::FormatAssertion)
        }
        Owner::Metaschema => dialect.active_vocabularies == VocabularySet::standard(),
    };
    checked.then_some(shape)
}

#[cfg(all(test, feature = "codegen"))]
mod tests {
    use super::*;
    use crate::json_schema::SpecVersion;

    const DRAFTS: [SpecVersion; 10] = [
        SpecVersion::Draft00,
        SpecVersion::Draft01,
        SpecVersion::Draft02,
        SpecVersion::Draft03,
        SpecVersion::Draft04,
        SpecVersion::Draft05,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];

    /// The keywords of `dialect` that `chosen` picks.
    fn names(dialect: Dialect, chosen: impl Fn(&Keyword) -> bool) -> Vec<&'static str> {
        dialect
            .keywords()
            .iter()
            .filter(|keyword| chosen(keyword))
            .map(|keyword| keyword.name)
            .collect()
    }

    #[test]
    fn every_keyword_of_every_draft_has_an_owner() {
        let expected: Vec<&str> = Vec::new();
        let actual: Vec<&str> = DRAFTS
            .into_iter()
            .map(Dialect::for_spec_version)
            .flat_map(|dialect| names(dialect, |k| keyword_value(k, dialect).is_none()))
            .collect();
        assert_eq!(expected, actual);
    }

    /// The keywords of 2020-12 that validation does not read with only `kinds` in force.
    fn not_evaluated_with(kinds: &[VocabularyKind]) -> Vec<&'static str> {
        let mut dialect: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        dialect.active_vocabularies = kinds.iter().copied().collect();
        names(dialect, |k| !evaluated(k, dialect))
    }

    #[test]
    fn applicators_are_not_evaluated_without_their_vocabulary() {
        let expected: Vec<&str> = vec![
            "additionalProperties",
            "allOf",
            "anyOf",
            "contains",
            "definitions",
            "dependencies",
            "dependentSchemas",
            "else",
            "if",
            "items",
            "not",
            "oneOf",
            "patternProperties",
            "prefixItems",
            "properties",
            "propertyNames",
            "then",
        ];
        let actual: Vec<&str> = not_evaluated_with(&[
            VocabularyKind::Core,
            VocabularyKind::Validation,
            VocabularyKind::Unevaluated,
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn assertions_are_not_evaluated_without_their_vocabulary() {
        let expected: Vec<&str> = vec![
            "const",
            "dependentRequired",
            "enum",
            "exclusiveMaximum",
            "exclusiveMinimum",
            "maxContains",
            "maxItems",
            "maxLength",
            "maxProperties",
            "maximum",
            "minContains",
            "minItems",
            "minLength",
            "minProperties",
            "minimum",
            "multipleOf",
            "pattern",
            "required",
            "type",
            "unevaluatedItems",
            "unevaluatedProperties",
            "uniqueItems",
        ];
        let actual: Vec<&str> =
            not_evaluated_with(&[VocabularyKind::Core, VocabularyKind::Applicator]);
        assert_eq!(expected, actual);
    }
}
