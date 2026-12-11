//! The value each keyword takes in each draft: the type its draft's metaschema gives it. Parsing
//! and the validator check keyword values by this one table, at every position (DESIGN.md,
//! *Keyword values*).

use super::dialect::{Dialect, ExclusiveBounds, SubschemaPosition, VocabularyKind};
use super::type_set::TypeSet;
use crate::number;
use serde::Deserialize;
use serde_json::Value;

/// The JSON a keyword's value must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueShape {
    /// Any JSON value (`const`, `default`).
    Any,
    /// A string.
    String,
    /// A boolean.
    Boolean,
    /// A number.
    Number,
    /// A number strictly greater than 0 (`multipleOf`).
    PositiveNumber,
    /// A non-negative integer by value (`minLength`, `maxItems`, ...).
    Count,
    /// Draft 4's `exclusiveMinimum` / `exclusiveMaximum`: a boolean. A number is accepted too
    /// and kept as the bound it states (DESIGN.md, *minimum / exclusive bounds*).
    BooleanBound,
    /// A type name or an array of type names (`type`).
    Types,
    /// An array (`enum`, `examples`).
    Array,
    /// An array of strings (`required`).
    Strings,
    /// A schema: an object or a boolean.
    Schema,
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
}

impl ValueShape {
    /// Whether `value` has this shape.
    pub(crate) fn fits(self, value: &Value) -> bool {
        let schema = |v: &Value| matches!(v, Value::Object(_) | Value::Bool(_));
        let strings =
            |v: &Value| matches!(v, Value::Array(items) if items.iter().all(Value::is_string));
        match (self, value) {
            (ValueShape::Any, _)
            | (ValueShape::String, Value::String(_))
            | (ValueShape::Boolean | ValueShape::BooleanBound, Value::Bool(_))
            | (ValueShape::Number | ValueShape::BooleanBound, Value::Number(_))
            | (ValueShape::Array, Value::Array(_)) => true,
            (ValueShape::PositiveNumber, Value::Number(n)) => number::is_positive(n),
            (ValueShape::Count, Value::Number(n)) => number::non_negative_integer(n).is_some(),
            (ValueShape::Types, v) => TypeSet::deserialize(v).is_ok(),
            (ValueShape::Strings, v) => strings(v),
            (ValueShape::Schema, v) => schema(v),
            (ValueShape::Schemas, Value::Array(items)) => items.iter().all(schema),
            (ValueShape::SchemaOrSchemas, Value::Array(items)) => items.iter().all(schema),
            (ValueShape::SchemaOrSchemas, v) => schema(v),
            (ValueShape::SchemaMap, Value::Object(map)) => map.values().all(schema),
            (ValueShape::BooleanMap, Value::Object(map)) => map.values().all(Value::is_boolean),
            (ValueShape::StringsMap, Value::Object(map)) => map.values().all(strings),
            (ValueShape::Dependencies, Value::Object(map)) => {
                map.values().all(|v| schema(v) || strings(v))
            }
            _ => false,
        }
    }

    /// What the value must be, for an error message.
    pub(crate) fn expected(self) -> &'static str {
        match self {
            ValueShape::Any => "any JSON value",
            ValueShape::String => "a string",
            ValueShape::Boolean | ValueShape::BooleanBound => "a boolean",
            ValueShape::Number => "a number",
            ValueShape::PositiveNumber => "a number strictly greater than 0",
            ValueShape::Count => "a non-negative integer",
            ValueShape::Types => "a type name or an array of type names",
            ValueShape::Array => "an array",
            ValueShape::Strings => "an array of strings",
            ValueShape::Schema => "a schema (an object or a boolean)",
            ValueShape::Schemas => "an array of schemas",
            ValueShape::SchemaOrSchemas => {
                "a schema (an object or a boolean) or an array of schemas"
            }
            ValueShape::SchemaMap => "an object whose values are schemas",
            ValueShape::BooleanMap => "an object whose values are booleans",
            ValueShape::StringsMap => "an object whose values are arrays of strings",
            ValueShape::Dependencies => "an object whose values are schemas or arrays of strings",
        }
    }
}

/// The shape of `name`'s value in `dialect` and the vocabulary that defines it (`None` for
/// `format`, which two vocabularies share and which is read whichever is in force), or `None`
/// when `dialect` does not define `name` as a keyword.
pub(crate) fn keyword_value(
    name: &str,
    dialect: Dialect,
) -> Option<(ValueShape, Option<VocabularyKind>)> {
    use ValueShape as S;
    use VocabularyKind as V;
    let keyword = dialect.keyword(name)?;
    let core = |shape: ValueShape| Some((shape, Some(V::Core)));
    let applicator = |shape: ValueShape| Some((shape, Some(V::Applicator)));
    let validation = |shape: ValueShape| Some((shape, Some(V::Validation)));
    let meta_data = |shape: ValueShape| Some((shape, Some(V::MetaData)));
    let content = |shape: ValueShape| Some((shape, Some(V::Content)));
    match keyword.name {
        "$schema" | "$id" | "id" | "$ref" | "$anchor" | "$dynamicAnchor" | "$dynamicRef"
        | "$recursiveRef" | "$comment" => core(S::String),
        "$recursiveAnchor" => core(S::Boolean),
        "$vocabulary" => core(S::BooleanMap),
        "$defs" | "definitions" => core(S::SchemaMap),
        "properties" | "patternProperties" | "dependentSchemas" => applicator(S::SchemaMap),
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => applicator(S::Schemas),
        "items" => applicator(match keyword.subschemas {
            Some(SubschemaPosition::SingleOrArray) => S::SchemaOrSchemas,
            _ => S::Schema,
        }),
        "dependencies" => applicator(S::Dependencies),
        "additionalProperties"
        | "additionalItems"
        | "propertyNames"
        | "contains"
        | "not"
        | "if"
        | "then"
        | "else" => applicator(S::Schema),
        "unevaluatedItems" | "unevaluatedProperties" => Some((S::Schema, Some(V::Unevaluated))),
        "type" => validation(S::Types),
        "enum" => validation(S::Array),
        "const" => validation(S::Any),
        "multipleOf" => validation(S::PositiveNumber),
        "minimum" | "maximum" => validation(S::Number),
        "exclusiveMinimum" | "exclusiveMaximum" => validation(match dialect.exclusive_bounds {
            ExclusiveBounds::BooleanModifier => S::BooleanBound,
            ExclusiveBounds::Numeric => S::Number,
        }),
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minContains" | "maxContains"
        | "minProperties" | "maxProperties" => validation(S::Count),
        "pattern" => validation(S::String),
        "uniqueItems" => validation(S::Boolean),
        "required" => validation(S::Strings),
        "dependentRequired" => validation(S::StringsMap),
        "title" | "description" => meta_data(S::String),
        "default" => meta_data(S::Any),
        "deprecated" | "readOnly" | "writeOnly" => meta_data(S::Boolean),
        "examples" => meta_data(S::Array),
        "contentEncoding" | "contentMediaType" => content(S::String),
        "contentSchema" => content(S::Schema),
        "format" => Some((S::String, None)),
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

/// The shape `name`'s value must have in `dialect`, or `None` when nothing checks it: `dialect`
/// does not define the keyword, or the vocabulary that defines it is not in force. With
/// `vocabularies_known` false (a document whose metaschema is not known yet), only the core
/// vocabulary and `format` are checked; the validator checks the rest once the registry has
/// read the metaschema's `$vocabulary`.
pub(crate) fn checked_shape(
    name: &str,
    dialect: Dialect,
    vocabularies_known: bool,
) -> Option<ValueShape> {
    let (shape, vocabulary) = keyword_value(name, dialect)?;
    match vocabulary {
        None | Some(VocabularyKind::Core) => Some(shape),
        Some(_) if !vocabularies_known => None,
        Some(vocabulary) => vocabulary_read(dialect, vocabulary).then_some(shape),
    }
}
