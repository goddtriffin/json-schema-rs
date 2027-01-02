//! The JSON Schema model ([`Schema`], [`JsonSchema`]) and its parsing in each document's dialect.

use super::depth::{
    DataValue, Level, check_nesting, drop_iteratively, is_repeated_key, repeated_key,
};
use super::dialect::{
    Dialect, DialectWarning, ExclusiveBounds, IntegerSemantics, Keyword, RefSiblings,
    ResolvedDialect, SubschemaPosition,
};
use super::draft3;
use super::error::{
    JsonSchemaParseError, JsonSchemaParseErrors, JsonSchemaParseResult, OpenApiError,
};
use super::keyword_value::{self, ValueShape};
use super::model_traits::to_value_as_held;
use super::openapi::{self, OpenApiKeywords, OpenApiSource};
use super::settings::{
    DialectSettings, InputFormat, JsonSchemaSettings, MetaschemaCheck, NullableRef,
    OperationSchemas, resolve_dialect_for_uri,
};
use super::spec_version::SpecVersion;
use super::type_set::{JsonType, TypeSet};
use crate::json_pointer::JsonPointer;
use crate::number;
use crate::validator::ValidationResult;
use memchr::memmem;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, btree_map};
use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::sync::LazyLock;

/// A JSON Schema at any schema position: a boolean schema or a schema object.
///
/// `true` accepts every instance (like `{}`) and `false` accepts none. Every subschema position
/// of [`JsonSchema`] (`properties` values, `items`, `additionalProperties`, `$defs`, `allOf`,
/// ...) holds a `Schema`, and so does a whole document: parse one with
/// [`Schema::new_from_str`] and friends. A boolean schema is accepted in every draft, draft 4
/// included (which only defines it for `additionalProperties`), since its meaning is the same.
#[derive(Debug, Clone, PartialEq)]
pub enum Schema {
    /// A boolean schema: `true` accepts everything, `false` nothing.
    Bool(bool),
    /// A schema object.
    Object(Box<JsonSchema>),
}

impl Default for Schema {
    /// The schema that accepts everything (`true`).
    fn default() -> Self {
        Schema::Bool(true)
    }
}

impl From<JsonSchema> for Schema {
    fn from(schema: JsonSchema) -> Self {
        Schema::Object(Box::new(schema))
    }
}

impl From<bool> for Schema {
    fn from(value: bool) -> Self {
        Schema::Bool(value)
    }
}

/// The empty schema object, which stands in for a boolean schema where a consumer needs a
/// [`JsonSchema`] (see [`Schema::object_or_empty`]).
static EMPTY_SCHEMA: LazyLock<JsonSchema> = LazyLock::new(JsonSchema::default);

impl Schema {
    /// The schema object, or `None` for a boolean schema.
    #[must_use]
    pub fn as_object(&self) -> Option<&JsonSchema> {
        match self {
            Schema::Bool(_) => None,
            Schema::Object(schema) => Some(schema),
        }
    }

    /// The owned schema object, or `None` for a boolean schema.
    #[must_use]
    pub fn into_object(mut self) -> Option<JsonSchema> {
        match &mut self {
            Schema::Bool(_) => None,
            Schema::Object(schema) => Some(std::mem::take(&mut **schema)),
        }
    }

    /// The boxed schema object, or the boolean schema's value. `Schema` implements `Drop`, so
    /// its box cannot be moved out by a pattern.
    pub(crate) fn into_box(mut self) -> Result<Box<JsonSchema>, bool> {
        match &mut self {
            Schema::Bool(value) => Err(*value),
            Schema::Object(schema) => Ok(std::mem::take(schema)),
        }
    }

    /// The schema object, or `None` for a boolean schema.
    #[must_use]
    pub fn as_object_mut(&mut self) -> Option<&mut JsonSchema> {
        match self {
            Schema::Bool(_) => None,
            Schema::Object(schema) => Some(schema),
        }
    }

    /// The schema object; for a boolean schema, the empty schema object `{}`. For consumers
    /// that describe a value's shape rather than decide validity (codegen): `true` and `{}`
    /// mean the same, and `false` (no value is valid) has no shape of its own.
    #[must_use]
    pub fn object_or_empty(&self) -> &JsonSchema {
        self.as_object().unwrap_or(&EMPTY_SCHEMA)
    }

    /// Borrows this schema as a [`SchemaRef`].
    #[must_use]
    pub fn as_schema_ref(&self) -> SchemaRef<'_> {
        match self {
            Schema::Bool(value) => SchemaRef::Bool(*value),
            Schema::Object(schema) => SchemaRef::Object(schema),
        }
    }

    /// Parses a JSON Schema document (a schema object or a boolean schema) from a string with
    /// the given settings. A leading byte order mark (U+FEFF) is skipped, as RFC 8259 §8.1
    /// allows.
    ///
    /// When [`JsonSchemaSettings::disallow_unknown_fields`] is `false`, unknown keys
    /// are ignored (lenient). When `true`, a key the document's draft does not define as a
    /// keyword, in any schema object, causes an error (strict).
    ///
    /// # Errors
    ///
    /// Returns every problem found, one [`JsonSchemaParseError`] each, in walk order (see
    /// [`JsonSchemaParseErrors`]):
    ///
    /// - [`JsonSchemaParseError::UnknownField`] for each key the draft does not define as a
    ///   keyword, when strict;
    /// - [`JsonSchemaParseError::InvalidKeywordValue`] for each count keyword written with a
    ///   fraction or exponent under [`IntegerSemantics::Lexical`] (draft 4);
    /// - [`JsonSchemaParseError::Serde`] on invalid JSON, a type mismatch, or an invalid keyword
    ///   value (e.g. `"minLength": 2.5`). The model reports only its first such error, after
    ///   any of the above; invalid JSON is the only error;
    /// - [`JsonSchemaParseError::Metaschema`] for each way the document fails its metaschema,
    ///   under [`MetaschemaCheck::Validate`]. Only the `UnknownField` errors are kept beside
    ///   them, and the model is not built (no `InvalidKeywordValue` or `Serde` error);
    /// - [`JsonSchemaParseError::UnknownSchemaUri`] alone, when `$schema` is unrecognised under
    ///   [`UnknownSchemaUri::Reject`](super::UnknownSchemaUri::Reject).
    pub fn new_from_str(json: &str, settings: &JsonSchemaSettings) -> JsonSchemaParseResult<Self> {
        parse_raw(RawSchema::Str(skip_bom(json)), settings)
    }

    /// Parses a JSON Schema document from a byte slice with the given settings. A leading UTF-8
    /// byte order mark (`EF BB BF`) is skipped, as RFC 8259 §8.1 allows.
    ///
    /// # Errors
    ///
    /// Same as [`Schema::new_from_str`].
    pub fn new_from_slice(
        slice: &[u8],
        settings: &JsonSchemaSettings,
    ) -> JsonSchemaParseResult<Self> {
        parse_raw(RawSchema::Slice(skip_bom_bytes(slice)), settings)
    }

    /// Parses a JSON Schema document from an already-parsed [`serde_json::Value`] with the given
    /// settings. The value is borrowed and never modified. A value cannot show a key its text
    /// repeated in one object: read text with [`schema_value_from_str`], which refuses one.
    ///
    /// # Errors
    ///
    /// [`JsonSchemaParseError::DepthLimitExceeded`] alone when `value` nests arrays and objects
    /// deeper than [`SCHEMA_NESTING_LIMIT`](super::SCHEMA_NESTING_LIMIT); otherwise the same as
    /// [`Schema::new_from_str`].
    pub fn new_from_serde_value(
        value: &serde_json::Value,
        settings: &JsonSchemaSettings,
    ) -> JsonSchemaParseResult<Self> {
        check_nesting(value)?;
        parse_value(Cow::Borrowed(value), settings)
    }

    /// [`Schema::new_from_serde_value`] for a schema below a document's root, read in `dialect`
    /// (the dialect of the resource it is in, or of the one it opens) whatever its own `$schema`
    /// says, and each schema resource embedded in it in its own dialect ([`embedded_dialect`]).
    pub(crate) fn new_from_serde_value_in_dialect(
        value: &serde_json::Value,
        dialect: Dialect,
        settings: &JsonSchemaSettings,
    ) -> JsonSchemaParseResult<Self> {
        check_nesting(value)?;
        let resolved: ResolvedDialect = ResolvedDialect {
            dialect,
            warnings: Vec::new(),
        };
        parse_value_in_dialect(Cow::Borrowed(value), &resolved, settings)
    }

    /// [`Schema::new_from_serde_value`] for a value the caller does not need: its strings move
    /// into the model and its maps are freed as they are read, so the two are never both whole.
    pub(crate) fn new_from_owned_serde_value(
        value: serde_json::Value,
        settings: &JsonSchemaSettings,
    ) -> JsonSchemaParseResult<Self> {
        if let Err(error) = check_nesting(&value) {
            drop_iteratively(value);
            return Err(error.into());
        }
        parse_value(Cow::Owned(value), settings)
    }

    /// Parses a JSON Schema document from a reader with the given settings.
    ///
    /// # Errors
    ///
    /// Returns [`JsonSchemaParseError::Io`] on read failure; otherwise same as
    /// [`Schema::new_from_str`].
    pub fn new_from_reader<R: Read>(
        mut reader: R,
        settings: &JsonSchemaSettings,
    ) -> JsonSchemaParseResult<Self> {
        let mut buf: Vec<u8> = Vec::new();
        reader
            .read_to_end(&mut buf)
            .map_err(JsonSchemaParseError::Io)?;
        Self::new_from_slice(&buf, settings)
    }

    /// Parses a JSON Schema document from a file path with the given settings. Under
    /// [`InputFormat::OpenApi`] without [`JsonSchemaSettings::openapi_document_uri`], the file's
    /// `file:` URI is the document's own URI.
    ///
    /// # Errors
    ///
    /// Returns [`JsonSchemaParseError::Io`] on open or read failure; otherwise same as
    /// [`Schema::new_from_str`].
    pub fn new_from_path<P: AsRef<std::path::Path>>(
        path: P,
        settings: &JsonSchemaSettings,
    ) -> JsonSchemaParseResult<Self> {
        let f: std::fs::File = std::fs::File::open(path.as_ref())?;
        if settings.input_format == InputFormat::OpenApi
            && settings.openapi_document_uri.is_none()
            && let Some(uri) = path
                .as_ref()
                .canonicalize()
                .ok()
                .as_deref()
                .and_then(super::retrievers::file_uri)
        {
            let mut settings: JsonSchemaSettings = settings.clone();
            settings.openapi_document_uri = Some(uri);
            return Self::new_from_reader(f, &settings);
        }
        Self::new_from_reader(f, settings)
    }
}

impl Serialize for Schema {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Schema::Bool(value) => serializer.serialize_bool(*value),
            Schema::Object(schema) => schema.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Schema {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(SchemaVisitor)
    }
}

/// Reads a schema position: a boolean or a schema object; anything else names that shape.
struct SchemaVisitor;

impl<'de> Visitor<'de> for SchemaVisitor {
    type Value = Schema;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a schema (an object or a boolean)")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Schema, E> {
        Ok(Schema::Bool(v))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Schema, A::Error> {
        read_boxed_schema(&mut map, None).map(Schema::Object)
    }
}

/// A borrowed [`Schema`]: a boolean schema or a reference to a schema object. What the validator
/// takes, so it accepts a `&Schema` and a `&JsonSchema` alike.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SchemaRef<'a> {
    /// A boolean schema.
    Bool(bool),
    /// A schema object.
    Object(&'a JsonSchema),
}

impl<'a> SchemaRef<'a> {
    /// The schema object, or `None` for a boolean schema.
    #[must_use]
    pub fn as_object(self) -> Option<&'a JsonSchema> {
        match self {
            SchemaRef::Bool(_) => None,
            SchemaRef::Object(schema) => Some(schema),
        }
    }

    /// The schema object; for a boolean schema, the empty schema object (see
    /// [`Schema::object_or_empty`]).
    #[must_use]
    pub fn object_or_empty(self) -> &'a JsonSchema {
        self.as_object().unwrap_or(&EMPTY_SCHEMA)
    }
}

impl<'a> From<&'a Schema> for SchemaRef<'a> {
    fn from(schema: &'a Schema) -> Self {
        schema.as_schema_ref()
    }
}

impl<'a> From<&'a JsonSchema> for SchemaRef<'a> {
    fn from(schema: &'a JsonSchema) -> Self {
        SchemaRef::Object(schema)
    }
}

/// Schema model used for code generation and validation: one schema object.
///
/// Every keyword the model holds is a field; every other key of the object (a keyword this
/// model does not hold, such as `not` or `if`, an `x-` extension, or any unknown key) is kept
/// in [`extensions`](Self::extensions), so parsing then serializing loses nothing.
#[derive(Default)]
pub struct JsonSchema {
    /// The `$schema` keyword: the metaschema URI that selects the document's draft, unless the
    /// settings force one ([`JsonSchemaSettings::forced_spec_version`]).
    pub schema: Option<String>,

    /// The `$id` keyword, as written. Draft 4 names a schema resource with `id` instead, which
    /// stays in [`extensions`](Self::extensions); a `$id` there is an unknown keyword that
    /// declares nothing. The [`Registry`](super::Registry) reads the keyword of each resource's
    /// draft.
    pub id: Option<String>,

    /// The `$ref` keyword: a URI reference to another schema, as written. The
    /// [`Registry`](super::Registry) resolves it against the base URI of its resource.
    pub ref_: Option<String>,

    /// The `type` keyword: the set of JSON types an instance may have. `None` when absent (any
    /// type). Read with [`TypeSet`] queries.
    pub type_: Option<TypeSet>,

    /// Reusable subschemas (draft 2019-09+). Stored and round-tripped.
    pub defs: Option<BTreeMap<String, Schema>>,

    /// Reusable subschemas (legacy drafts). Stored and round-tripped.
    pub definitions: Option<BTreeMap<String, Schema>>,

    /// The `properties` keyword: the schema of each named property. Empty when absent.
    pub properties: BTreeMap<String, Schema>,

    /// The `additionalProperties` keyword: the schema for the values of properties that neither
    /// `properties` nor `patternProperties` covers. `None` when absent, which allows them like
    /// `true`; `false` forbids them.
    pub additional_properties: Option<Schema>,

    /// Required property names at this object level. When absent, all properties are optional.
    pub required: Option<Vec<String>>,

    /// The `title` annotation: a short name for the schema.
    pub title: Option<String>,

    /// The `description` annotation: a human-readable explanation of the schema.
    pub description: Option<String>,

    /// The `$comment` keyword (draft 7+): a note for schema maintainers. It does not affect
    /// validation and is not an annotation.
    pub comment: Option<String>,

    /// The `enum` keyword: the instance must equal one of these values.
    pub enum_values: Option<Vec<serde_json::Value>>,

    /// The `const` keyword (draft 6+): the instance must equal this value (numbers by value: `1`
    /// equals `1.0`). `"const": null` is `Some(Value::Null)`.
    pub const_value: Option<serde_json::Value>,

    /// The `items` keyword in its single-schema form: the schema of every array element. The
    /// array form (tuple typing, drafts 4 to 2019-09) is kept in
    /// [`extensions`](Self::extensions) under `items`.
    pub items: Option<Schema>,

    /// The `uniqueItems` keyword: when `true`, the elements of an array instance must be unique
    /// (JSON equality).
    pub unique_items: Option<bool>,

    /// The `minItems` keyword: the minimum number of elements of an array instance.
    pub min_items: Option<u64>,

    /// The `maxItems` keyword: the maximum number of elements of an array instance.
    pub max_items: Option<u64>,

    /// Inclusive lower bound for numeric instances, held exactly as written (an integer stays an
    /// integer).
    pub minimum: Option<serde_json::Number>,

    /// Inclusive upper bound for numeric instances, held exactly as written.
    pub maximum: Option<serde_json::Number>,

    /// Exclusive lower bound for numeric instances (draft 6+ form). A draft-4 document's boolean
    /// `exclusiveMinimum: true` is read at parse time as this bound with `minimum`'s value (see
    /// [`ExclusiveBounds`]).
    pub exclusive_minimum: Option<serde_json::Number>,

    /// Exclusive upper bound for numeric instances; the counterpart of
    /// [`exclusive_minimum`](Self::exclusive_minimum).
    pub exclusive_maximum: Option<serde_json::Number>,

    /// A numeric instance must be an integer multiple of this value (decided exactly; see
    /// DESIGN.md, *multipleOf*). Parsing rejects zero and negative values, which every draft
    /// forbids.
    pub multiple_of: Option<serde_json::Number>,

    /// The `minLength` keyword: the minimum length of a string instance, in Unicode code points.
    pub min_length: Option<u64>,

    /// The `maxLength` keyword: the maximum length of a string instance, in Unicode code points.
    pub max_length: Option<u64>,

    /// The `pattern` keyword: an ECMA 262 regular expression; a string instance is valid when the
    /// pattern matches anywhere in it.
    pub pattern: Option<String>,

    /// The `format` keyword: the name of a semantic format (e.g. `"uuid"`). Whether it asserts
    /// or only annotates follows the dialect's [`FormatMode`](super::FormatMode).
    pub format: Option<String>,

    /// The `default` annotation: a default value for the instance. It does not affect
    /// validation. `"default": null` is `Some(Value::Null)`; `None` means no `default` key.
    pub default_value: Option<serde_json::Value>,

    /// The `deprecated` annotation (draft 2019-09+): when `true`, the instance should not be
    /// used. It does not affect validation.
    pub deprecated: Option<bool>,

    /// The `examples` annotation (draft 6+): example instances. It does not affect validation.
    pub examples: Option<Vec<serde_json::Value>>,

    /// The `allOf` keyword: the instance must be valid against every subschema.
    pub all_of: Option<Vec<Schema>>,

    /// The `anyOf` keyword: the instance must be valid against at least one subschema.
    pub any_of: Option<Vec<Schema>>,

    /// The `oneOf` keyword: the instance must be valid against exactly one subschema.
    pub one_of: Option<Vec<Schema>>,

    /// Every key of the schema object that no field above holds, with its value as written:
    /// keywords this model does not hold (`not`, `if`, `patternProperties`, ...), `x-`
    /// extensions and unknown keys. Serialized after the fields, in key order. A key that a
    /// field holds never appears here when parsed; one inserted by hand would be written twice.
    pub extensions: BTreeMap<String, Value>,

    /// The draft, 0 to 3, whose own keywords the fields of this object hold, if they do:
    /// [`all_of`](Self::all_of) and [`any_of`](Self::any_of) hold `extends` and a `type` of
    /// schemas, [`multiple_of`](Self::multiple_of) `divisibleBy` or `maxDecimal`, and
    /// [`required`](Self::required) and the exclusive bounds what those drafts say with booleans
    /// (`required` or `optional` in each property, `exclusiveMinimum` or `minimumCanEqual`). The
    /// schema object is then serialized with that draft's names. Set by parsing a schema of those
    /// drafts, except draft 3 with [`JsonSchemaSettings::lenient_draft3_keywords`]; where it is
    /// `None`, those drafts ignore the fields and [`one_of`](Self::one_of), and parsing keeps the
    /// keywords in [`extensions`](Self::extensions). Not serialized itself.
    ///
    /// Drafts 0 to 2 require each property without `"optional": true`. `required` lists them,
    /// except one that is a `$ref` to a schema, which is required unless that schema has it. Drafts
    /// 0 and 1 write only a `multiple_of` of 1, 0.1, 0.01 and so on; they ignore any other.
    pub forms_of: Option<SpecVersion>,

    /// Whether the exclusive bounds of an object whose [`forms_of`](Self::forms_of) is draft 3 are
    /// serialized as numbers, not as draft 3's booleans: it was parsed with
    /// [`ExclusiveBounds::Numeric`]. Not serialized itself.
    pub draft3_numeric_bounds: bool,

    /// The dialect settings this root was parsed with, when any is set (a forced or default
    /// draft, a per-flag override); `None` means the defaults (follow `$schema`, Draft 2020-12
    /// when absent). [`JsonSchema::dialect`] and the [`Registry`](super::Registry) read them;
    /// the registry applies them to every schema resource of the document. `None` on every
    /// subschema. Not serialized.
    pub dialect_settings: Option<DialectSettings>,

    /// What a root parsed from an `OpenAPI` document ([`InputFormat::OpenApi`]) keeps of it:
    /// where each definition was in that document, which validation error locations name, and
    /// how a document a `$ref` loads from it is read. `None` on a root parsed from JSON Schema
    /// and on every subschema. Not serialized.
    pub openapi: Option<OpenApiSource>,
}

/// Generates the [`Field`] enum of the keys [`JsonSchema`] holds, its lookup from a key, and the
/// key of each field, from one list so they cannot drift apart.
macro_rules! schema_fields {
    ($($variant:ident => $key:literal),* $(,)?) => {
        /// A key of a schema object: one of the fields of [`JsonSchema`], or an extension.
        enum Field {
            $($variant,)*
            Extension(String),
        }

        impl Field {
            /// The field holding `key`, or [`Field::Extension`].
            fn from_key(key: &str) -> Field {
                match key {
                    $($key => Field::$variant,)*
                    _ => Field::Extension(key.to_string()),
                }
            }
        }
    };
}

schema_fields! {
    Schema => "$schema",
    Id => "$id",
    Ref => "$ref",
    Type => "type",
    Defs => "$defs",
    Definitions => "definitions",
    Properties => "properties",
    AdditionalProperties => "additionalProperties",
    Required => "required",
    Title => "title",
    Description => "description",
    Comment => "$comment",
    Enum => "enum",
    Const => "const",
    Items => "items",
    UniqueItems => "uniqueItems",
    MinItems => "minItems",
    MaxItems => "maxItems",
    Minimum => "minimum",
    Maximum => "maximum",
    ExclusiveMinimum => "exclusiveMinimum",
    ExclusiveMaximum => "exclusiveMaximum",
    MultipleOf => "multipleOf",
    MinLength => "minLength",
    MaxLength => "maxLength",
    Pattern => "pattern",
    Format => "format",
    Default => "default",
    Deprecated => "deprecated",
    Examples => "examples",
    AllOf => "allOf",
    AnyOf => "anyOf",
    OneOf => "oneOf",
}

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldVisitor;
        impl Visitor<'_> for FieldVisitor {
            type Value = Field;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a keyword")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Field, E> {
                Ok(Field::from_key(v))
            }
        }
        deserializer.deserialize_identifier(FieldVisitor)
    }
}

impl<'de> Deserialize<'de> for JsonSchema {
    /// Reads a schema object. Accepts only a JSON object; anything else (a boolean schema
    /// included: use [`Schema`] for a position that may hold one) is an error naming that shape.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(JsonSchemaVisitor)
    }
}

/// A keyword value read for a field of [`JsonSchema`]: the field's type, or, when the value is
/// not of that type, the value as written, which the model keeps in
/// [`JsonSchema::extensions`]. Reading a schema object never fails on a keyword's value: whether
/// the value is right depends on the draft (draft 4 has no `deprecated`), which parsing knows
/// and checks after the model is built (DESIGN.md, *Keyword values*).
enum OrRaw<T> {
    Field(T),
    Raw(Value),
}

/// `value` as a field of type `T` when `convert` accepts it; otherwise kept raw.
fn or_raw<T>(value: Value, convert: impl FnOnce(Value) -> Result<T, Value>) -> OrRaw<T> {
    match convert(value) {
        Ok(field) => OrRaw::Field(field),
        Err(value) => OrRaw::Raw(value),
    }
}

fn as_string(value: Value) -> Result<String, Value> {
    match value {
        Value::String(s) => Ok(s),
        other => Err(other),
    }
}

fn as_bool(value: Value) -> Result<bool, Value> {
    match value {
        Value::Bool(b) => Ok(b),
        other => Err(other),
    }
}

fn as_number(value: Value) -> Result<serde_json::Number, Value> {
    match value {
        Value::Number(n) => Ok(n),
        other => Err(other),
    }
}

/// A count keyword (`minLength`, `maxItems`, ...): any number with a zero fractional part that
/// fits a `u64` (`2`, `2.0`, `2e0`). Draft 4's lexical reading is checked on the written form
/// (DESIGN.md, *minLength / maxLength*).
fn as_count(value: Value) -> Result<u64, Value> {
    match value {
        Value::Number(n) => number::non_negative_integer(&n).ok_or(Value::Number(n)),
        other => Err(other),
    }
}

/// `multipleOf`: every draft requires a number strictly greater than 0.
fn as_multiple_of(value: Value) -> Result<serde_json::Number, Value> {
    match value {
        Value::Number(n) if number::is_positive(&n) => Ok(n),
        other => Err(other),
    }
}

fn as_array(value: Value) -> Result<Vec<Value>, Value> {
    match value {
        Value::Array(items) => Ok(items),
        other => Err(other),
    }
}

/// Reads `type`: a type name, or an array of them, read without a copy; any other value as
/// written. `in_array` reads one element of the array, which is never itself an array of names.
#[derive(Clone, Copy)]
struct TypesOrRaw {
    in_array: bool,
}

impl<'de> DeserializeSeed<'de> for TypesOrRaw {
    type Value = OrRaw<TypeSet>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for TypesOrRaw {
    type Value = OrRaw<TypeSet>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(match v.parse::<JsonType>() {
            Ok(name) => OrRaw::Field(TypeSet::from(name)),
            Err(_) => OrRaw::Raw(Value::String(v.to_string())),
        })
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(OrRaw::Raw(Value::Bool(v)))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        DataValue.visit_i64(v).map(OrRaw::Raw)
    }

    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
        DataValue.visit_i128(v).map(OrRaw::Raw)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        DataValue.visit_u64(v).map(OrRaw::Raw)
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
        DataValue.visit_u128(v).map(OrRaw::Raw)
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        DataValue.visit_f64(v).map(OrRaw::Raw)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(OrRaw::Raw(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if self.in_array {
            return DataValue.visit_seq(seq).map(OrRaw::Raw);
        }
        let _level: Level = Level::enter()?;
        let mut set: TypeSet = TypeSet::empty();
        // The names read so far, in order, for an array that turns out not to be one of names:
        // the first few inline, so the usual one or two cost no allocation.
        let mut first: [JsonType; 8] = [JsonType::Null; 8];
        let mut count: usize = 0;
        let mut more: Vec<JsonType> = Vec::new();
        let element = TypesOrRaw { in_array: true };
        // Type names until the first element that is not one; then the whole array as written.
        while let Some(item) = seq.next_element_seed(element)? {
            match item {
                OrRaw::Field(one) => {
                    let name: JsonType = JsonType::ALL
                        .into_iter()
                        .find(|name| one.contains(*name))
                        .ok_or_else(|| de::Error::custom("a type name reads as one type"))?;
                    set.insert_read(name);
                    match first.get_mut(count) {
                        Some(slot) => *slot = name,
                        None => more.push(name),
                    }
                    count += 1;
                }
                OrRaw::Raw(other) => {
                    let mut raw: Vec<Value> = first
                        .into_iter()
                        .take(count)
                        .chain(more)
                        .map(|name| Value::String(name.as_str().to_string()))
                        .collect();
                    raw.push(other);
                    while let Some(item) = seq.next_element_seed(DataValue)? {
                        raw.push(item);
                    }
                    return Ok(OrRaw::Raw(Value::Array(raw)));
                }
            }
        }
        Ok(OrRaw::Field(set))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        DataValue.visit_map(map).map(OrRaw::Raw)
    }
}

/// The `Visitor` methods that keep every value but a container as written (through
/// [`DataValue`]), for the readers of a keyword that holds schemas.
macro_rules! keep_scalars_raw {
    () => {
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            DataValue.visit_i64(v).map(OrRaw::Raw)
        }

        fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
            DataValue.visit_i128(v).map(OrRaw::Raw)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            DataValue.visit_u64(v).map(OrRaw::Raw)
        }

        fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
            DataValue.visit_u128(v).map(OrRaw::Raw)
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
            DataValue.visit_f64(v).map(OrRaw::Raw)
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            DataValue.visit_str(v).map(OrRaw::Raw)
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            DataValue.visit_string(v).map(OrRaw::Raw)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(OrRaw::Raw(Value::Null))
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(OrRaw::Raw(Value::Null))
        }

        fn visit_some<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            self.deserialize(deserializer)
        }
    };
}

/// With the `arbitrary-precision` feature, `serde_json` hands a number over as a one-entry map
/// holding its text: reads the map's first key and returns the number when it is one.
/// Otherwise returns the first key, for the caller to read the rest of the object.
#[cfg(feature = "arbitrary-precision")]
fn number_or_first_key<'de, A: MapAccess<'de>>(
    map: &mut A,
) -> Result<Result<Value, Option<String>>, A::Error> {
    let first: Option<String> = map.next_key()?;
    if first.as_deref() == Some(crate::integer::NUMBER_TOKEN) {
        let text: String = map.next_value()?;
        return text
            .parse::<serde_json::Number>()
            .map(|n| Ok(Value::Number(n)))
            .map_err(de::Error::custom);
    }
    Ok(Err(first))
}

/// Reads `required`: an array of strings read straight into strings, else any value as written.
struct StringsOrRaw;

impl<'de> DeserializeSeed<'de> for StringsOrRaw {
    type Value = OrRaw<Vec<String>>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StringsOrRaw {
    type Value = OrRaw<Vec<String>>;

    keep_scalars_raw!();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(OrRaw::Raw(Value::Bool(v)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let _level: Level = Level::enter()?;
        let mut names: Vec<String> = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024));
        // Strings until the first element that is not one; then the whole array as written.
        while let Some(item) = seq.next_element_seed(DataValue)? {
            match item {
                Value::String(name) => names.push(name),
                other => {
                    let mut raw: Vec<Value> = names.into_iter().map(Value::String).collect();
                    raw.push(other);
                    while let Some(item) = seq.next_element_seed(DataValue)? {
                        raw.push(item);
                    }
                    return Ok(OrRaw::Raw(Value::Array(raw)));
                }
            }
        }
        Ok(OrRaw::Field(names))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        DataValue.visit_map(map).map(OrRaw::Raw)
    }
}

/// Reads a schema position (`additionalProperties`, `items`, each entry of `properties`): a
/// schema (an object or a boolean), or any other value kept raw. The array form of `items`
/// (drafts 4 to 2019-09) is such a raw value.
#[derive(Clone, Copy)]
struct SchemaOrRaw;

impl<'de> DeserializeSeed<'de> for SchemaOrRaw {
    type Value = OrRaw<Schema>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for SchemaOrRaw {
    type Value = OrRaw<Schema>;

    keep_scalars_raw!();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        mark(BOOLEAN_SCHEMA);
        Ok(OrRaw::Field(Schema::Bool(v)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        DataValue.visit_seq(seq).map(OrRaw::Raw)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        #[cfg(feature = "arbitrary-precision")]
        let first: Option<Field> = match number_or_first_key(&mut map)? {
            Ok(number) => return Ok(OrRaw::Raw(number)),
            // An empty object still counts as a nesting level.
            Err(None) => {
                let _level: Level = Level::enter()?;
                return Ok(OrRaw::Field(Schema::Object(Box::default())));
            }
            Err(Some(key)) => Some(Field::from_key(&key)),
        };
        #[cfg(not(feature = "arbitrary-precision"))]
        let first: Option<Field> = None;
        read_boxed_schema(&mut map, first).map(|schema| OrRaw::Field(Schema::Object(schema)))
    }
}

/// A schema read with [`SchemaOrRaw`] written back as JSON, for a container of schemas kept raw
/// because another of its entries is not a schema.
fn entry_to_raw<E: de::Error>(entry: OrRaw<Schema>) -> Result<Value, E> {
    match entry {
        OrRaw::Field(schema) => serde_json::to_value(&schema).map_err(E::custom),
        OrRaw::Raw(value) => Ok(value),
    }
}

/// Reads a `$defs`, `definitions` or `properties` value, one nesting level: an object whose
/// values are schemas, or any other value kept raw (an object with a value that is not a
/// schema is kept raw whole). A repeated key is an error.
#[derive(Clone, Copy)]
struct SchemaMapOrRaw;

impl<'de> DeserializeSeed<'de> for SchemaMapOrRaw {
    type Value = OrRaw<BTreeMap<String, Schema>>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for SchemaMapOrRaw {
    type Value = OrRaw<BTreeMap<String, Schema>>;

    keep_scalars_raw!();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(OrRaw::Raw(Value::Bool(v)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        DataValue.visit_seq(seq).map(OrRaw::Raw)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        #[cfg(feature = "arbitrary-precision")]
        let mut next: Option<String> = match number_or_first_key(&mut map)? {
            Ok(number) => return Ok(OrRaw::Raw(number)),
            Err(None) => {
                let _level: Level = Level::enter()?;
                return Ok(OrRaw::Field(BTreeMap::new()));
            }
            Err(first) => first,
        };
        #[cfg(not(feature = "arbitrary-precision"))]
        let mut next: Option<String> = None;
        let _level: Level = Level::enter()?;
        // Schemas until the first entry that is not one; then the whole map as written.
        let mut typed: BTreeMap<String, Schema> = BTreeMap::new();
        let mut raw: Option<serde_json::Map<String, Value>> = None;
        loop {
            let key: String = match next.take() {
                Some(key) => key,
                None => match map.next_key::<String>()? {
                    Some(key) => key,
                    None => break,
                },
            };
            if let Some(raw) = &mut raw {
                match raw.entry(key) {
                    serde_json::map::Entry::Vacant(entry) => {
                        entry.insert(entry_to_raw(map.next_value_seed(SchemaOrRaw)?)?);
                    }
                    serde_json::map::Entry::Occupied(entry) => {
                        return Err(repeated_key(entry.key()));
                    }
                }
                continue;
            }
            let entry: btree_map::VacantEntry<'_, String, Schema> = match typed.entry(key) {
                btree_map::Entry::Vacant(entry) => entry,
                btree_map::Entry::Occupied(entry) => return Err(repeated_key(entry.key())),
            };
            match map.next_value_seed(SchemaOrRaw)? {
                OrRaw::Field(schema) => {
                    entry.insert(schema);
                }
                OrRaw::Raw(value) => {
                    let key: String = entry.into_key();
                    let mut written: serde_json::Map<String, Value> = std::mem::take(&mut typed)
                        .into_iter()
                        .map(|(key, schema)| entry_to_raw(OrRaw::Field(schema)).map(|v| (key, v)))
                        .collect::<Result<_, A::Error>>()?;
                    written.insert(key, value);
                    raw = Some(written);
                }
            }
        }
        Ok(match raw {
            None => OrRaw::Field(typed),
            Some(raw) => OrRaw::Raw(Value::Object(raw)),
        })
    }
}

/// Reads an `allOf`, `anyOf` or `oneOf` value, one nesting level: an array of schemas, or any
/// other value kept raw (an array with an element that is not a schema is kept raw whole).
#[derive(Clone, Copy)]
struct SchemaListOrRaw;

impl<'de> DeserializeSeed<'de> for SchemaListOrRaw {
    type Value = OrRaw<Vec<Schema>>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for SchemaListOrRaw {
    type Value = OrRaw<Vec<Schema>>;

    keep_scalars_raw!();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(OrRaw::Raw(Value::Bool(v)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let _level: Level = Level::enter()?;
        let mut typed: Vec<Schema> = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024));
        // Schemas until the first element that is not one; then the whole array as written.
        while let Some(entry) = seq.next_element_seed(SchemaOrRaw)? {
            match entry {
                OrRaw::Field(schema) => typed.push(schema),
                OrRaw::Raw(value) => {
                    let mut raw: Vec<Value> = typed
                        .into_iter()
                        .map(|schema| entry_to_raw(OrRaw::Field(schema)))
                        .collect::<Result<_, A::Error>>()?;
                    raw.push(value);
                    while let Some(item) = seq.next_element_seed(DataValue)? {
                        raw.push(item);
                    }
                    return Ok(OrRaw::Raw(Value::Array(raw)));
                }
            }
        }
        Ok(OrRaw::Field(typed))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        DataValue.visit_map(map).map(OrRaw::Raw)
    }
}

/// Reads a schema object key by key into [`JsonSchema`]. Every array and object below it is
/// read through a seed that opens one nesting [`Level`] (DESIGN.md, *Nesting limit*).
struct JsonSchemaVisitor;

impl<'de> Visitor<'de> for JsonSchemaVisitor {
    type Value = JsonSchema;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a schema object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<JsonSchema, A::Error> {
        read_schema_object(&mut map, None)
    }
}

/// Reads the keys of a schema object into [`JsonSchema`], starting with `first` when the
/// caller already read the first key. A keyword whose value is not of its field's type is kept
/// as written in [`JsonSchema::extensions`]; only a repeated key or a nesting too deep fails.
fn read_schema_object<'de, A: MapAccess<'de>>(
    map: &mut A,
    first: Option<Field>,
) -> Result<JsonSchema, A::Error> {
    let _level: Level = Level::enter()?;
    let mut schema: JsonSchema = JsonSchema::default();
    // Which fields have been read, by their index in the readers below.
    let mut seen: [bool; 33] = [false; 33];
    let mut next: Option<Field> = first;
    loop {
        let field: Field = match next.take() {
            Some(field) => field,
            None => match map.next_key::<Field>()? {
                Some(field) => field,
                None => break,
            },
        };
        match field {
            Field::Extension(key) => {
                if Dialect::is_standard_keyword(&key) {
                    mark(KEPT_RAW);
                } else if Dialect::is_draft3_only_keyword(&key) {
                    mark(DRAFT3_RAW);
                }
                match schema.extensions.entry(key) {
                    btree_map::Entry::Vacant(entry) => {
                        entry.insert(map.next_value_seed(DataValue)?);
                    }
                    btree_map::Entry::Occupied(entry) => return Err(repeated_key(entry.key())),
                }
            }
            Field::Defs
            | Field::Definitions
            | Field::Properties
            | Field::AdditionalProperties
            | Field::Items
            | Field::AllOf
            | Field::AnyOf
            | Field::OneOf => read_subschema_field(map, &field, &mut schema, &mut seen)?,
            field => read_data_field(map, &field, &mut schema, &mut seen)?,
        }
    }
    Ok(schema)
}

/// Marks a field read, rejecting a key read before, as a derived `Deserialize` does.
fn mark_read<E: de::Error>(seen: &mut bool, key: &'static str) -> Result<(), E> {
    if std::mem::replace(seen, true) {
        return Err(E::duplicate_field(key));
    }
    Ok(())
}

/// Stores a value read for a field in `field`, or, when it is not of the field's type, as
/// written in `extensions` under `key`. `null` is kept raw like any other wrong type: only an
/// absent key leaves a field `None`.
fn store<T>(
    read: OrRaw<T>,
    field: &mut Option<T>,
    extensions: &mut BTreeMap<String, Value>,
    key: &'static str,
) {
    match read {
        OrRaw::Field(value) => *field = Some(value),
        OrRaw::Raw(value) => {
            mark(KEPT_RAW);
            extensions.insert(key.to_string(), value);
        }
    }
}

/// What the subtree of a schema object holds that [`check_model`] visits it for, one bit each:
/// a keyword of a draft from 4 on kept raw in [`JsonSchema::extensions`] (with [`DRAFT3_RAW`],
/// the only entries the walk checks, normalises or descends into)...
const KEPT_RAW: u8 = 1;
/// ... a boolean schema in a typed field that draft 4 does not let take one (every field but
/// `additionalProperties`)...
const BOOLEAN_SCHEMA: u8 = 2;
/// ... and a keyword only draft 3 defines ([`Dialect::is_draft3_only_keyword`]), kept raw in
/// the same place. [`draft3::normalize`] takes the well-formed ones out before a draft-3 object
/// is read, so there it is a wrong value to report; in any other draft it is an unknown key.
const DRAFT3_RAW: u8 = 4;

thread_local! {
    /// The [`KEPT_RAW`], [`BOOLEAN_SCHEMA`] and [`DRAFT3_RAW`] bits of the schema object being
    /// read on this thread: of its subtree read so far.
    static SUBTREE: Cell<u8> = const { Cell::new(0) };
    /// While a parse reads its text ([`start_marking`]): each boxed schema object read whose
    /// subtree has a bit, by address, with its bits. [`check_model`] visits only those below the
    /// root.
    static MARKED: RefCell<Option<Vec<(usize, u8)>>> = const { RefCell::new(None) };
}

/// Sets `bit` for the schema object being read.
fn mark(bit: u8) {
    SUBTREE.set(SUBTREE.get() | bit);
}

/// [`read_schema_object`], boxed, keeping its subtree's bits apart from its parent's so it is
/// recorded in [`MARKED`] when it has any. Its parent's subtree gets them too.
fn read_boxed_schema<'de, A: MapAccess<'de>>(
    map: &mut A,
    first: Option<Field>,
) -> Result<Box<JsonSchema>, A::Error> {
    let outer: u8 = SUBTREE.replace(0);
    let read: Result<Box<JsonSchema>, A::Error> = read_schema_object(map, first).map(Box::new);
    let inner: u8 = SUBTREE.get();
    SUBTREE.set(outer | inner);
    if inner != 0
        && let Ok(schema) = &read
    {
        let address: usize = std::ptr::from_ref::<JsonSchema>(schema).addr();
        MARKED.with_borrow_mut(|marked| {
            if let Some(marked) = marked {
                marked.push((address, inner));
            }
        });
    }
    read
}

/// Starts recording [`MARKED`] for a read.
fn start_marking() {
    SUBTREE.set(0);
    MARKED.set(Some(Vec::new()));
}

/// Stops recording [`MARKED`]: the bits of the whole document read and the marked objects.
fn finish_marking() -> (u8, Vec<(usize, u8)>) {
    (SUBTREE.replace(0), MARKED.take().unwrap_or_default())
}

/// The schema objects below the root [`check_model`] visits: the ones [`MARKED`] while the
/// model was read whose bits are in `mask`. An address recorded for an object freed during the
/// read (a container kept raw after its first entries were read typed) may be reused by
/// another; the walk then visits that one too, which checks nothing it should not.
struct Marks {
    marked: Vec<(usize, u8)>,
    mask: u8,
}

impl Marks {
    /// The marks of a read: [`KEPT_RAW`] always, [`BOOLEAN_SCHEMA`] when a schema object may be
    /// read in draft 4 (`dialect` is, or `embeds_draft4`), and [`DRAFT3_RAW`] when one is read
    /// in draft 3 (`holds_draft3`).
    fn new(
        mut marked: Vec<(usize, u8)>,
        dialect: Dialect,
        embeds_draft4: bool,
        holds_draft3: bool,
    ) -> Marks {
        marked.sort_unstable_by_key(|&(address, _)| address);
        marked.dedup_by(|later, kept| {
            let same: bool = later.0 == kept.0;
            if same {
                kept.1 |= later.1;
            }
            same
        });
        let mut mask: u8 = KEPT_RAW;
        if embeds_draft4 || !dialect.boolean_schemas() {
            mask |= BOOLEAN_SCHEMA;
        }
        if holds_draft3 {
            mask |= DRAFT3_RAW;
        }
        Marks { marked, mask }
    }

    /// Whether the document holds anything the walk is for: its `bits` (from
    /// [`finish_marking`]) meet the mask.
    fn any(&self, bits: u8) -> bool {
        bits & self.mask != 0
    }

    /// Whether [`check_model`] visits `schema`.
    fn visits(&self, schema: &JsonSchema) -> bool {
        let address: usize = std::ptr::from_ref(schema).addr();
        self.marked
            .binary_search_by_key(&address, |&(address, _)| address)
            .is_ok_and(|index| self.marked[index].1 & self.mask != 0)
    }
}

/// Reads the value of a field of [`JsonSchema`] that holds subschemas (the array form of
/// `items`, drafts 4 to 2019-09, is kept raw). Out of line, so the frame
/// [`read_schema_object`] recurses through stays small.
#[inline(never)]
fn read_subschema_field<'de, A: MapAccess<'de>>(
    map: &mut A,
    field: &Field,
    schema: &mut JsonSchema,
    seen: &mut [bool; 33],
) -> Result<(), A::Error> {
    match field {
        Field::Defs => {
            mark_read(&mut seen[4], "$defs")?;
            store(
                map.next_value_seed(SchemaMapOrRaw)?,
                &mut schema.defs,
                &mut schema.extensions,
                "$defs",
            );
        }
        Field::Definitions => {
            mark_read(&mut seen[5], "definitions")?;
            store(
                map.next_value_seed(SchemaMapOrRaw)?,
                &mut schema.definitions,
                &mut schema.extensions,
                "definitions",
            );
        }
        Field::Properties => {
            mark_read(&mut seen[6], "properties")?;
            match map.next_value_seed(SchemaMapOrRaw)? {
                OrRaw::Field(value) => schema.properties = value,
                OrRaw::Raw(value) => {
                    mark(KEPT_RAW);
                    schema.extensions.insert("properties".to_string(), value);
                }
            }
        }
        Field::AdditionalProperties => {
            mark_read(&mut seen[7], "additionalProperties")?;
            // Every draft lets `additionalProperties` be a boolean.
            let bits: u8 = SUBTREE.get();
            let read: OrRaw<Schema> = map.next_value_seed(SchemaOrRaw)?;
            if matches!(read, OrRaw::Field(Schema::Bool(_))) {
                SUBTREE.set(bits);
            }
            store(
                read,
                &mut schema.additional_properties,
                &mut schema.extensions,
                "additionalProperties",
            );
        }
        Field::Items => {
            mark_read(&mut seen[14], "items")?;
            store(
                map.next_value_seed(SchemaOrRaw)?,
                &mut schema.items,
                &mut schema.extensions,
                "items",
            );
        }
        Field::AllOf => {
            mark_read(&mut seen[30], "allOf")?;
            store(
                map.next_value_seed(SchemaListOrRaw)?,
                &mut schema.all_of,
                &mut schema.extensions,
                "allOf",
            );
        }
        Field::AnyOf => {
            mark_read(&mut seen[31], "anyOf")?;
            store(
                map.next_value_seed(SchemaListOrRaw)?,
                &mut schema.any_of,
                &mut schema.extensions,
                "anyOf",
            );
        }
        Field::OneOf => {
            mark_read(&mut seen[32], "oneOf")?;
            store(
                map.next_value_seed(SchemaListOrRaw)?,
                &mut schema.one_of,
                &mut schema.extensions,
                "oneOf",
            );
        }
        _ => {}
    }
    Ok(())
}

/// Reads the value of a field of [`JsonSchema`] that holds no subschema. Out of line, so its
/// temporaries stay off the frame [`read_schema_object`] recurses through.
#[inline(never)]
#[expect(
    clippy::too_many_lines,
    reason = "one arm per field of the keyword table, each a few lines"
)]
fn read_data_field<'de, A: MapAccess<'de>>(
    map: &mut A,
    field: &Field,
    schema: &mut JsonSchema,
    seen: &mut [bool; 33],
) -> Result<(), A::Error> {
    match field {
        Field::Schema => {
            mark_read(&mut seen[0], "$schema")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.schema,
                &mut schema.extensions,
                "$schema",
            );
        }
        Field::Id => {
            mark_read(&mut seen[1], "$id")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.id,
                &mut schema.extensions,
                "$id",
            );
        }
        Field::Ref => {
            mark_read(&mut seen[2], "$ref")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.ref_,
                &mut schema.extensions,
                "$ref",
            );
        }
        Field::Type => {
            mark_read(&mut seen[3], "type")?;
            store(
                map.next_value_seed(TypesOrRaw { in_array: false })?,
                &mut schema.type_,
                &mut schema.extensions,
                "type",
            );
        }
        Field::Required => {
            mark_read(&mut seen[8], "required")?;
            store(
                map.next_value_seed(StringsOrRaw)?,
                &mut schema.required,
                &mut schema.extensions,
                "required",
            );
        }
        Field::Title => {
            mark_read(&mut seen[9], "title")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.title,
                &mut schema.extensions,
                "title",
            );
        }
        Field::Description => {
            mark_read(&mut seen[10], "description")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.description,
                &mut schema.extensions,
                "description",
            );
        }
        Field::Comment => {
            mark_read(&mut seen[11], "$comment")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.comment,
                &mut schema.extensions,
                "$comment",
            );
        }
        Field::Enum => {
            mark_read(&mut seen[12], "enum")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_array),
                &mut schema.enum_values,
                &mut schema.extensions,
                "enum",
            );
        }
        Field::Const => {
            mark_read(&mut seen[13], "const")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, Ok),
                &mut schema.const_value,
                &mut schema.extensions,
                "const",
            );
        }
        Field::UniqueItems => {
            mark_read(&mut seen[15], "uniqueItems")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_bool),
                &mut schema.unique_items,
                &mut schema.extensions,
                "uniqueItems",
            );
        }
        Field::MinItems => {
            mark_read(&mut seen[16], "minItems")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_count),
                &mut schema.min_items,
                &mut schema.extensions,
                "minItems",
            );
        }
        Field::MaxItems => {
            mark_read(&mut seen[17], "maxItems")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_count),
                &mut schema.max_items,
                &mut schema.extensions,
                "maxItems",
            );
        }
        Field::Minimum => {
            mark_read(&mut seen[18], "minimum")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_number),
                &mut schema.minimum,
                &mut schema.extensions,
                "minimum",
            );
        }
        Field::Maximum => {
            mark_read(&mut seen[19], "maximum")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_number),
                &mut schema.maximum,
                &mut schema.extensions,
                "maximum",
            );
        }
        Field::ExclusiveMinimum => {
            mark_read(&mut seen[20], "exclusiveMinimum")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_number),
                &mut schema.exclusive_minimum,
                &mut schema.extensions,
                "exclusiveMinimum",
            );
        }
        Field::ExclusiveMaximum => {
            mark_read(&mut seen[21], "exclusiveMaximum")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_number),
                &mut schema.exclusive_maximum,
                &mut schema.extensions,
                "exclusiveMaximum",
            );
        }
        Field::MultipleOf => {
            mark_read(&mut seen[22], "multipleOf")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_multiple_of),
                &mut schema.multiple_of,
                &mut schema.extensions,
                "multipleOf",
            );
        }
        Field::MinLength => {
            mark_read(&mut seen[23], "minLength")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_count),
                &mut schema.min_length,
                &mut schema.extensions,
                "minLength",
            );
        }
        Field::MaxLength => {
            mark_read(&mut seen[24], "maxLength")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_count),
                &mut schema.max_length,
                &mut schema.extensions,
                "maxLength",
            );
        }
        Field::Pattern => {
            mark_read(&mut seen[25], "pattern")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.pattern,
                &mut schema.extensions,
                "pattern",
            );
        }
        Field::Format => {
            mark_read(&mut seen[26], "format")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_string),
                &mut schema.format,
                &mut schema.extensions,
                "format",
            );
        }
        Field::Default => {
            mark_read(&mut seen[27], "default")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, Ok),
                &mut schema.default_value,
                &mut schema.extensions,
                "default",
            );
        }
        Field::Deprecated => {
            mark_read(&mut seen[28], "deprecated")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_bool),
                &mut schema.deprecated,
                &mut schema.extensions,
                "deprecated",
            );
        }
        Field::Examples => {
            mark_read(&mut seen[29], "examples")?;
            store(
                or_raw(map.next_value_seed(DataValue)?, as_array),
                &mut schema.examples,
                &mut schema.extensions,
                "examples",
            );
        }
        _ => {}
    }
    Ok(())
}

/// The byte order mark U+FEFF, as UTF-8 writes it (`EF BB BF`).
const UTF8_BOM: &str = "\u{FEFF}";

/// `text` without one leading byte order mark (U+FEFF). [RFC 8259 §8.1] lets a parser ignore
/// one, and Windows tools write one by default; `serde_json` refuses it. [`Schema::new_from_str`],
/// [`Schema::new_from_slice`] and the retrievers already skip it; call this before handing other
/// JSON text to `serde_json`. Only the first character: a second BOM, or one after whitespace,
/// stays.
///
/// ```
/// use json_schema_rs::skip_bom;
///
/// assert_eq!(skip_bom("\u{FEFF}{}"), "{}");
/// assert_eq!(skip_bom("\u{FEFF}\u{FEFF}{}"), "\u{FEFF}{}");
/// assert_eq!(skip_bom(" \u{FEFF}{}"), " \u{FEFF}{}");
/// ```
///
/// [RFC 8259 §8.1]: https://www.rfc-editor.org/rfc/rfc8259#section-8.1
#[must_use]
pub fn skip_bom(text: &str) -> &str {
    text.strip_prefix(UTF8_BOM).unwrap_or(text)
}

/// [`skip_bom`] for bytes not yet decoded: one leading `EF BB BF` removed.
///
/// ```
/// use json_schema_rs::skip_bom_bytes;
///
/// assert_eq!(skip_bom_bytes(b"\xEF\xBB\xBF{}"), b"{}");
/// assert_eq!(skip_bom_bytes(b"\xEF\xBB{}"), b"\xEF\xBB{}");
/// ```
#[must_use]
pub fn skip_bom_bytes(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(UTF8_BOM.as_bytes()).unwrap_or(bytes)
}

/// Reads the JSON text of a schema document as a [`Value`]. Unlike `serde_json::from_str`, a key
/// repeated in one object is an error, at any depth and also when only its escapes differ
/// (`"a"` and `"\u0061"`): `Value` keeps the last one silently. One leading byte order mark is
/// skipped ([`skip_bom`]).
///
/// [`Schema::new_from_str`] and the retrievers read text the same way. Call this for schema text
/// you hand over as a `Value` ([`RegistryBuilder::document`], [`lint`], a [`Retrieve`] of your
/// own): in a `Value` a repeated key can no longer be seen.
///
/// ```
/// use json_schema_rs::schema_value_from_str;
///
/// let actual: String = schema_value_from_str(r#"{"properties": {"a": true, "a": false}}"#)
///     .expect_err("a is there twice")
///     .to_string();
/// assert_eq!(actual, "duplicate field `a` at line 1 column 30");
/// ```
///
/// # Errors
///
/// When the text is not JSON, repeats a key, or nests arrays and objects deeper than
/// [`SCHEMA_NESTING_LIMIT`].
///
/// [`RegistryBuilder::document`]: crate::RegistryBuilder::document
/// [`lint`]: crate::lint::lint
/// [`Retrieve`]: crate::Retrieve
/// [`SCHEMA_NESTING_LIMIT`]: crate::SCHEMA_NESTING_LIMIT
pub fn schema_value_from_str(text: &str) -> serde_json::Result<Value> {
    RawSchema::Str(skip_bom(text)).parse_value()
}

/// [`schema_value_from_str`] for bytes not yet decoded.
///
/// # Errors
///
/// As [`schema_value_from_str`], and when a string is not UTF-8.
pub fn schema_value_from_slice(bytes: &[u8]) -> serde_json::Result<Value> {
    RawSchema::Slice(skip_bom_bytes(bytes)).parse_value()
}

/// Reads one [`Value`] with [`DataValue`], then checks that nothing follows it.
fn read_value<'de, R: serde_json::de::Read<'de>>(
    mut deserializer: serde_json::Deserializer<R>,
) -> serde_json::Result<Value> {
    let value: Value = DataValue.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

/// Raw schema text, parsed with the matching `serde_json` entry point.
#[derive(Clone, Copy)]
enum RawSchema<'a> {
    Str(&'a str),
    Slice(&'a [u8]),
}

impl RawSchema<'_> {
    fn parse_model(self) -> serde_json::Result<Schema> {
        self.read_model()
            .map_err(|error| self.at_repeated_key(error, RawSchema::read_model))
    }

    /// The document as a [`Value`], a repeated key an error as in the model.
    fn parse_value(self) -> serde_json::Result<Value> {
        self.read_value()
            .map_err(|error| self.at_repeated_key(error, RawSchema::read_value))
    }

    /// `error`, from giving this text to `read`, placed where the key ends when it is
    /// [`repeated_key`](super::depth::repeated_key)'s: `serde_json` skips the whitespace after a
    /// key before it notes the position. An error's position cannot be set, so the text is read
    /// again up to the end of the key.
    #[cold]
    fn at_repeated_key<T>(
        self,
        error: serde_json::Error,
        read: fn(Self) -> serde_json::Result<T>,
    ) -> serde_json::Error {
        if !is_repeated_key(&error) {
            return error;
        }
        self.up_to_key_before(error.line(), error.column())
            .and_then(|text: Self| read(text).err())
            .filter(is_repeated_key)
            .unwrap_or(error)
    }

    /// The text without what follows the last thing before the position (as `serde_json` counts
    /// it) that is not whitespace; `None` when that is the position itself.
    fn up_to_key_before(self, line: usize, column: usize) -> Option<Self> {
        let bytes: &[u8] = match self {
            RawSchema::Str(s) => s.as_bytes(),
            RawSchema::Slice(b) => b,
        };
        let line_start: usize = match line.checked_sub(2) {
            None => 0,
            Some(newline) => {
                let (at, _): (usize, &u8) = bytes
                    .iter()
                    .enumerate()
                    .filter(|(_, byte)| **byte == b'\n')
                    .nth(newline)?;
                at + 1
            }
        };
        let before: &[u8] = bytes.get(..line_start + column)?;
        let end: usize = before
            .iter()
            .rposition(|byte: &u8| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))?
            + 1;
        if end == before.len() {
            return None;
        }
        match self {
            RawSchema::Str(s) => s.get(..end).map(RawSchema::Str),
            RawSchema::Slice(b) => b.get(..end).map(RawSchema::Slice),
        }
    }

    fn read_model(self) -> serde_json::Result<Schema> {
        match self {
            RawSchema::Str(s) => serde_json::from_str(s),
            RawSchema::Slice(b) => serde_json::from_slice(b),
        }
    }

    fn read_value(self) -> serde_json::Result<Value> {
        match self {
            RawSchema::Str(s) => read_value(serde_json::Deserializer::from_str(s)),
            RawSchema::Slice(b) => read_value(serde_json::Deserializer::from_slice(b)),
        }
    }
}

/// Parses raw schema text. Lenient parsing goes straight to the model unless the document
/// needs a draft-4 shape normalised (an `id` key, or a boolean `exclusiveMinimum` /
/// `exclusiveMaximum`, which the model cannot hold) or its count keywords checked under
/// [`IntegerSemantics::Lexical`] (the model stores `2.0` as `2`, so the written form is gone);
/// strict parsing, the metaschema check, and those cases go through a [`Value`] so the dialect
/// is known before the model is built.
fn parse_raw(raw: RawSchema<'_>, settings: &JsonSchemaSettings) -> JsonSchemaParseResult<Schema> {
    // Strict keys, the metaschema check and OpenAPI input read the document as a `Value`.
    if !settings.disallow_unknown_fields
        && settings.metaschema_check == MetaschemaCheck::Skip
        && settings.input_format == InputFormat::JsonSchema
        && settings.openapi_schema.is_none()
        && settings.openapi_nullable_ref == NullableRef::Ignored
        && settings.openapi_operation_schemas == OperationSchemas::Ignored
    {
        start_marking();
        let read: serde_json::Result<Schema> = raw.parse_model();
        let (bits, marked): (u8, Vec<(usize, u8)>) = finish_marking();
        let schema: Schema = read?;
        let schema_uri: Option<&str> = schema.as_object().and_then(|s| s.schema.as_deref());
        let resolved: ResolvedDialect = resolve_dialect_for_uri(schema_uri, settings)?;
        if !needs_value_pass(raw, resolved.dialect, settings) {
            // A draft-3 document, and without a forced draft one that may embed a draft-3 or
            // draft-4 resource, takes the `Value` pass: every resource here is read in
            // `resolved`'s draft, which is not draft 3.
            let marks: Marks = Marks::new(marked, resolved.dialect, false, false);
            if !marks.any(bits) {
                // Nothing for `check_model`: every keyword was read into its typed field.
                return Ok(finish_parse(schema, &resolved, settings));
            }
            return finish_checked(schema, &resolved, settings, &marks);
        }
    }
    let value: Value = raw.parse_value()?;
    parse_value(Cow::Owned(value), settings)
}

/// Parses a schema document held as a [`Value`], borrowed or owned. A borrowed document is
/// copied only when draft-4 shapes must be rewritten.
fn parse_value(
    value: Cow<'_, Value>,
    settings: &JsonSchemaSettings,
) -> JsonSchemaParseResult<Schema> {
    match (
        settings.input_format,
        &settings.openapi_schema,
        settings.openapi_nullable_ref,
        settings.openapi_operation_schemas,
    ) {
        (InputFormat::JsonSchema, None, NullableRef::Ignored, OperationSchemas::Ignored) => {
            let resolved: ResolvedDialect = resolve_dialect_for_value(&value, settings)?;
            parse_value_in_dialect(value, &resolved, settings)
        }
        (InputFormat::JsonSchema, Some(name), _, _) => Err(JsonSchemaParseError::OpenApi(
            OpenApiError::SchemaWithoutOpenApi { name: name.clone() },
        )
        .into()),
        (InputFormat::JsonSchema, None, NullableRef::AllowsNull, _) => {
            Err(JsonSchemaParseError::OpenApi(OpenApiError::NullableRefWithoutOpenApi).into())
        }
        (InputFormat::JsonSchema, None, NullableRef::Ignored, OperationSchemas::Included) => {
            Err(JsonSchemaParseError::OpenApi(OpenApiError::OperationSchemasWithoutOpenApi).into())
        }
        (InputFormat::OpenApi, _, _, _) => {
            let mut converted: openapi::Converted =
                openapi::to_json_schema(value.into_owned(), settings)
                    .map_err(JsonSchemaParseError::OpenApi)?;
            let resolved: ResolvedDialect =
                resolve_dialect_for_value(&converted.document, &converted.settings)?;
            if !converted.copies.is_empty() {
                let parsed: JsonSchemaParseResult<Schema> = parse_value_with_keywords(
                    Cow::Borrowed(&converted.document),
                    &resolved,
                    &converted.settings,
                    converted.keywords,
                    RootKind::Components,
                );
                if let Ok(mut schema) = parsed
                    && let Some(definitions) = converted.definitions_to_copy(&mut schema)
                {
                    converted.document = Value::Null;
                    converted.copies.add_to(definitions);
                    return Ok(from_openapi(schema, converted));
                }
                converted.add_copies_to_document();
            }
            let schema: Schema = parse_value_with_keywords(
                Cow::Owned(std::mem::take(&mut converted.document)),
                &resolved,
                &converted.settings,
                converted.keywords,
                RootKind::Components,
            )
            .map_err(|errors| converted.locations.restore_errors(errors))?;
            Ok(from_openapi(schema, converted))
        }
    }
}

/// `schema`, parsed from `converted`, with what a root read from `OpenAPI` keeps of its document.
fn from_openapi(mut schema: Schema, converted: openapi::Converted) -> Schema {
    if let Some(object) = schema.as_object_mut() {
        object.openapi = Some(OpenApiSource {
            locations: Arc::new(converted.locations),
            nullable_ref: converted.nullable_ref,
        });
    }
    schema
}

/// Resolves the dialect of a document held as a [`Value`] from its `$schema` and `settings`.
fn resolve_dialect_for_value(
    value: &Value,
    settings: &JsonSchemaSettings,
) -> Result<ResolvedDialect, JsonSchemaParseError> {
    let schema_uri: Option<&str> = value.get("$schema").and_then(Value::as_str);
    resolve_dialect_for_uri(schema_uri, settings)
}

/// Checks the document's keywords (unknown keys when strict, count keywords' written form under
/// [`IntegerSemantics::Lexical`]), normalises its draft-4 shapes for `resolved`'s dialect and
/// builds the model. Keywords are checked before normalising, so a draft-4 document is held to
/// draft 4's keywords as written (`exclusiveMinimum: true`).
fn parse_value_in_dialect(
    value: Cow<'_, Value>,
    resolved: &ResolvedDialect,
    settings: &JsonSchemaSettings,
) -> JsonSchemaParseResult<Schema> {
    parse_value_with_keywords(
        value,
        resolved,
        settings,
        OpenApiKeywords::None,
        RootKind::Schema,
    )
}

/// Parses `document`, an `OpenAPI` document a `$ref` loaded from `uri` while the root (at
/// `root_uri`) was read from `OpenAPI` (`source`), as the JSON Schema document it stands for, in place
/// ([`openapi::convert_loaded`]). Strict parsing accepts its root's `OpenAPI` Object fields and
/// its schemas' `OpenAPI` keywords; `OpenAPI` 3.0's `"type": "integer"` stays numeric unless
/// `settings` say otherwise, as in the root.
pub(crate) fn parse_loaded_openapi(
    document: Value,
    uri: &super::registry::Uri,
    root_uri: &super::registry::Uri,
    source: &OpenApiSource,
    settings: &JsonSchemaSettings,
) -> JsonSchemaParseResult<Schema> {
    if let Err(error) = check_nesting(&document) {
        drop_iteratively(document);
        return Err(error.into());
    }
    let Value::Object(mut document) = document else {
        return Err(JsonSchemaParseError::OpenApi(OpenApiError::MissingVersion).into());
    };
    let loaded: openapi::LoadedOpenApi =
        openapi::convert_loaded(&mut document, uri, root_uri, source, settings)
            .map_err(JsonSchemaParseError::OpenApi)?;
    let mut settings: JsonSchemaSettings = settings.clone();
    if loaded.oas30 && settings.integer_semantics.is_none() {
        // As in the root (`openapi::to_json_schema`).
        settings.integer_semantics = Some(IntegerSemantics::Numeric);
    }
    let document: Value = Value::Object(document);
    let resolved: ResolvedDialect = resolve_dialect_for_value(&document, &settings)?;
    parse_value_with_keywords(
        Cow::Owned(document),
        &resolved,
        &settings,
        loaded.keywords,
        RootKind::OpenApi,
    )
}

/// [`parse_value_in_dialect`] for a document converted from `OpenAPI`, whose schema objects also
/// hold `openapi_keywords` (accepted by strict parsing).
fn parse_value_with_keywords(
    value: Cow<'_, Value>,
    resolved: &ResolvedDialect,
    settings: &JsonSchemaSettings,
    openapi_keywords: OpenApiKeywords,
    root: RootKind,
) -> JsonSchemaParseResult<Schema> {
    if value.is_boolean() && resolved.dialect.draft3_forms() {
        return Err(boolean_document(resolved.dialect.spec_version).into());
    }
    // An embedded resource of draft 4 has draft-4 shapes and counts of its own.
    let embeds_draft4: bool = embeds_draft4_resource(&value, resolved.dialect, settings);
    let checks: KeywordChecks = KeywordChecks {
        reject_unknown: settings.disallow_unknown_fields,
        openapi_keywords,
        root,
        lexical_counts: embeds_draft4
            || resolved.dialect.integer_semantics == IntegerSemantics::Lexical,
    };
    let holds_draft3: bool = holds_draft3(&value, resolved.dialect, settings, embeds_draft4);
    let frame: Frame = Frame::of_root(resolved.dialect, vocabularies_known(resolved), root);
    let mut errors: Vec<JsonSchemaParseError> =
        if checks.reject_unknown || checks.lexical_counts || holds_draft3 {
            check_keywords(&value, frame, checks, settings)
        } else {
            Vec::new()
        };
    if settings.metaschema_check == MetaschemaCheck::Validate
        && let Err(failures) = check_metaschema(&value, resolved, settings)
    {
        // The metaschema covers every keyword value, so the count check's findings repeat its
        // own; unknown keys are not its concern. The model is not built: its errors would repeat
        // the metaschema's too.
        errors.retain(|error| matches!(error, JsonSchemaParseError::UnknownField { .. }));
        errors.extend(
            failures
                .into_iter()
                .map(|failure| JsonSchemaParseError::Metaschema(Box::new(failure))),
        );
        if let Some(found) = JsonSchemaParseErrors::from_vec(std::mem::take(&mut errors)) {
            return Err(found);
        }
    }
    // The forms of drafts 0 to 3 become the forms the model holds, after the checks above read them
    // as written. A borrowed document is copied only when it has some.
    let mut value: Cow<'_, Value> = value;
    if holds_draft3 {
        draft3::normalize(value.to_mut(), resolved.dialect, settings);
    }
    // The schemas it then moves into typed fields were not marked while the text was read.
    let adopts: bool = holds_draft3 && !settings.lenient_draft3_keywords;
    // Built even when the walk found problems: the keyword values the model walk finds wrong
    // are more independent problems to report alongside them.
    start_marking();
    let built: Result<Schema, serde_json::Error> = match value {
        Cow::Owned(value) => serde_json::from_value(value),
        Cow::Borrowed(value) => Schema::deserialize(value),
    };
    let (bits, marked): (u8, Vec<(usize, u8)>) = finish_marking();
    let mut schema: Schema = match built {
        Ok(mut schema) => {
            if adopts {
                draft3::adopt(&mut schema, resolved.dialect, settings);
            }
            schema
        }
        Err(error) => {
            return Err(match JsonSchemaParseErrors::from_vec(errors) {
                Some(mut found) => {
                    found.push(JsonSchemaParseError::Serde(error));
                    found
                }
                None => JsonSchemaParseError::Serde(error).into(),
            });
        }
    };
    let marks: Marks = Marks::new(marked, resolved.dialect, embeds_draft4, holds_draft3);
    if adopts || marks.any(bits) {
        errors.extend(check_model(
            &mut schema,
            frame,
            settings,
            (!adopts).then_some(&marks),
        ));
    }
    match JsonSchemaParseErrors::from_vec(errors) {
        None => Ok(finish_parse(schema, resolved, settings)),
        Some(found) => Err(found),
    }
}

/// The error of a document that is a boolean, read in `version`, a draft from 0 to 3: a schema is
/// an object there.
pub(super) fn boolean_document(version: SpecVersion) -> JsonSchemaParseError {
    JsonSchemaParseError::Serde(de::Error::custom(format_args!(
        "a {} schema is an object, not a boolean: write true as {{}} and false as {{\"disallow\": \"any\"}}",
        draft3::draft_name(version),
    )))
}

/// Whether the vocabularies of the dialect `resolved` parses a document in are known: its root
/// `$schema` was recognised (or a draft forced), so it is not a custom metaschema whose
/// `$vocabulary` only the registry reads.
fn vocabularies_known(resolved: &ResolvedDialect) -> bool {
    !resolved
        .warnings
        .iter()
        .any(|warning| matches!(warning, DialectWarning::UnknownSchemaUri { .. }))
}

/// Checks and normalises a model built straight from text ([`check_model`]), then finishes it
/// ([`finish_parse`]).
fn finish_checked(
    mut schema: Schema,
    resolved: &ResolvedDialect,
    settings: &JsonSchemaSettings,
    marks: &Marks,
) -> JsonSchemaParseResult<Schema> {
    let errors: Vec<JsonSchemaParseError> = check_model(
        &mut schema,
        Frame::of(resolved.dialect, vocabularies_known(resolved)),
        settings,
        Some(marks),
    );
    match JsonSchemaParseErrors::from_vec(errors) {
        None => Ok(finish_parse(schema, resolved, settings)),
        Some(found) => Err(found),
    }
}

/// Validates `value` against the metaschema of the draft `resolved` parses it in, and each
/// embedded resource of another draft against its own draft's (see
/// [`crate::meta::validate_resources`]). A root whose `$schema` was not recognised (parsed in a
/// fallback draft) is not checked: its own metaschema is not the one at hand.
fn check_metaschema(
    value: &Value,
    resolved: &ResolvedDialect,
    settings: &JsonSchemaSettings,
) -> ValidationResult {
    let check_root: bool = vocabularies_known(resolved);
    if !check_root {
        log::debug!("not checked against a metaschema: its `$schema` is not recognised");
    }
    crate::meta::validate_resources(value, resolved.dialect, check_root, settings)
}

/// The count keywords: their value is a non-negative integer.
const COUNT_KEYWORDS: [&str; 9] = [
    "maxContains",
    "maxDecimal",
    "maxItems",
    "maxLength",
    "maxProperties",
    "minContains",
    "minItems",
    "minLength",
    "minProperties",
];

/// What the root of a document is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RootKind {
    Schema,
    /// An `OpenAPI` Object, whose fields strict parsing accepts there
    /// ([`openapi::is_openapi_object_field`]): a loaded `OpenAPI` document read in place.
    OpenApi,
    /// The root [`openapi::to_json_schema`] writes: its `definitions` are the components, so
    /// they are checked also in draft 3, which does not define the keyword.
    Components,
}

/// Which checks [`check_keywords`] runs.
#[derive(Clone, Copy)]
struct KeywordChecks {
    /// Reject keys that are not keywords of the dialect (strict parsing).
    reject_unknown: bool,
    /// The `OpenAPI` keywords and extensions strict parsing accepts beside the dialect's own.
    openapi_keywords: OpenApiKeywords,
    root: RootKind,
    /// Reject count keywords written with a fraction or exponent (`2.0`, `2e0`), which are not
    /// integers under [`IntegerSemantics::Lexical`] (draft 4), in the schema objects whose
    /// dialect has it.
    lexical_counts: bool,
}

/// Checks the keys of every schema object and returns every problem found, one error each, in
/// walk order: depth-first, each object's keys in map order, an object's own keys before its
/// subschemas' keys. The same document always lists the same errors in the same order.
///
/// - with `reject_unknown`, each key that is not a keyword of the object's dialect (its keyword
///   table, see [`Dialect::keywords`]) is a [`JsonSchemaParseError::UnknownField`];
/// - with `lexical_counts`, each count keyword whose number was written with a fraction or
///   exponent, in an object whose dialect has [`IntegerSemantics::Lexical`], is a
///   [`JsonSchemaParseError::InvalidKeywordValue`]. `serde_json` reads such a
///   number as a float and an integer literal as an integer, so the float form is the written
///   form;
/// - in an object read in a draft from 0 to 3, each keyword value that does not have the shape the
///   draft's metaschema gives it ([`keyword_value::checked_shape`]), and each boolean bound without the
///   bound it modifies, is a [`JsonSchemaParseError::InvalidKeywordValue`]. These are read here,
///   as written, because [`draft3::normalize`] then drops or moves some. The objects of the other
///   drafts are left to [`check_model`].
///
/// Every schema object is checked: the root and each subschema the table's
/// [`SubschemaPosition`]s reach, including those under keywords the model does not hold (`not`,
/// `if`, ...). Keys in non-schema positions (property names, `enum` values, `default`) are data,
/// not keywords, and are not checked. An object's dialect is `dialect`, or an embedded
/// resource's own (see [`embedded_dialect`]), whose root may also hold the key that named it in
/// the enclosing draft. Iterative.
fn check_keywords(
    root: &Value,
    frame: Frame,
    checks: KeywordChecks,
    settings: &JsonSchemaSettings,
) -> Vec<JsonSchemaParseError> {
    let mut errors: Vec<JsonSchemaParseError> = Vec::new();
    // Each visited subschema records how it was reached (`steps`) instead of carrying its own
    // pointer, so the walk allocates no strings; the pointer is built only for an error.
    let mut steps: Vec<PathStep<'_>> = Vec::new();
    let mut stack: Vec<(&Value, Option<usize>, Frame)> = vec![(root, None, frame)];
    let mut children: Vec<(&Value, Option<usize>)> = Vec::new();
    while let Some((node, at, parent)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let frame: Frame = match at {
            None => parent,
            Some(_) => parent.raw_resource(map, settings),
        };
        let dialect: Dialect = frame.dialect;
        let draft3: bool = dialect.draft3_forms();
        let lexical_counts: bool =
            checks.lexical_counts && dialect.integer_semantics == IntegerSemantics::Lexical;
        if dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier
            && (checks.reject_unknown || (draft3 && frame.vocabularies_known))
        {
            check_boolean_bounds(map, dialect, &steps, at, &mut errors);
        }
        for (key, child) in map {
            let components: bool =
                at.is_none() && checks.root == RootKind::Components && key == "definitions";
            let subschemas: Option<SubschemaPosition> = if components {
                Some(SubschemaPosition::Map)
            } else if let Some(keyword) = dialect.keyword(key) {
                keyword.subschemas
            } else {
                // The enclosing draft's id keyword, which named this resource.
                let names_resource: bool = key == parent.dialect.id_keyword();
                let openapi_field: bool = at.is_none()
                    && checks.root == RootKind::OpenApi
                    && openapi::is_openapi_object_field(key);
                if checks.reject_unknown
                    && !names_resource
                    && !openapi_field
                    && !checks.openapi_keywords.allows(key)
                {
                    errors.push(JsonSchemaParseError::UnknownField {
                        key: key.clone(),
                        path: path_to(&steps, at),
                    });
                }
                continue;
            };
            let shapes: bool = draft3 && !components;
            if let Some(expected) = wrong_value(key, child, frame, lexical_counts, shapes) {
                errors.push(JsonSchemaParseError::InvalidKeywordValue {
                    keyword: key.clone(),
                    path: path_to(&steps, at),
                    value: child.clone(),
                    expected,
                });
            }
            let Some(position) = subschemas else {
                continue;
            };
            steps.push(PathStep {
                parent: at,
                segment: PathSegment::Key(key),
            });
            let keyword_at: usize = steps.len() - 1;
            match (position, child) {
                (
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                    Value::Array(items),
                ) => {
                    for (index, item) in items.iter().enumerate() {
                        steps.push(PathStep {
                            parent: Some(keyword_at),
                            segment: PathSegment::Index(index),
                        });
                        children.push((item, Some(steps.len() - 1)));
                    }
                }
                (SubschemaPosition::Map, Value::Object(entries)) => {
                    for (name, entry) in entries {
                        steps.push(PathStep {
                            parent: Some(keyword_at),
                            segment: PathSegment::Key(name),
                        });
                        children.push((entry, Some(steps.len() - 1)));
                    }
                }
                (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                    children.push((child, Some(keyword_at)));
                }
                (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
            }
        }
        // Reversed so the stack visits subschemas in map order.
        stack.extend(
            children
                .drain(..)
                .rev()
                .map(|(child, at)| (child, at, frame)),
        );
    }
    errors
}

/// What `value` must be when it is wrong for `key`, a keyword of an object in `frame`: with
/// `counts`, how a count is written ([`has_wrong_count`]); with `shapes`, the shape the draft
/// gives the keyword ([`wrong_shape`]).
fn wrong_value(
    key: &str,
    value: &Value,
    frame: Frame,
    counts: bool,
    shapes: bool,
) -> Option<&'static str> {
    let dialect: Dialect = frame.dialect;
    if counts && has_wrong_count(key, value, dialect) {
        return Some(if dialect.draft3_forms() && key == "maxLength" {
            "an integer written without a fraction or exponent"
        } else {
            "a non-negative integer written without a fraction or exponent"
        });
    }
    let keyword: &Keyword = dialect.keyword(key).filter(|_| shapes)?;
    let shape: ValueShape = wrong_shape(key, keyword, value, frame)?;
    Some(shape.expected_in(keyword_value::takes_boolean_schemas(key, dialect)))
}

/// Each keyword that a boolean makes a bound's modifier in drafts 0 to 4, with that bound and what
/// an error says it must be.
pub(crate) fn boolean_bounds(dialect: Dialect) -> [(&'static str, &'static str, &'static str); 2] {
    let (minimum, maximum): (&'static str, &'static str) = if dialect.before_draft3() {
        ("minimumCanEqual", "maximumCanEqual")
    } else {
        ("exclusiveMinimum", "exclusiveMaximum")
    };
    [
        (minimum, "minimum", "a boolean beside \"minimum\""),
        (maximum, "maximum", "a boolean beside \"maximum\""),
    ]
}

/// Reports each boolean modifier in `map` ([`boolean_bounds`]) without the `minimum` / `maximum` it
/// modifies: the metaschemas of drafts 0 to 3 and draft 4 (validation §5.1.2, §5.1.3) require the
/// bound beside it. In draft 4 only strict parsing reports it; lenient parsing drops such a
/// modifier instead, since alone it changes nothing.
fn check_boolean_bounds(
    map: &serde_json::Map<String, Value>,
    dialect: Dialect,
    steps: &[PathStep<'_>],
    at: Option<usize>,
    errors: &mut Vec<JsonSchemaParseError>,
) {
    for (modifier, bound, expected) in boolean_bounds(dialect) {
        if let Some(value @ Value::Bool(_)) = map.get(modifier)
            && !map.contains_key(bound)
        {
            errors.push(JsonSchemaParseError::InvalidKeywordValue {
                keyword: modifier.to_string(),
                path: path_to(steps, at),
                value: value.clone(),
                expected,
            });
        }
    }
}

/// One step of the key walk's path: a segment and the step it extends (`None` = root).
struct PathStep<'a> {
    parent: Option<usize>,
    segment: PathSegment<'a>,
}

/// An object key or array index in a [`PathStep`].
enum PathSegment<'a> {
    Key(&'a str),
    Index(usize),
}

/// The JSON Pointer of the subschema reached by step `at` (`None` = root).
fn path_to(steps: &[PathStep<'_>], at: Option<usize>) -> JsonPointer {
    let mut segments: Vec<String> = Vec::new();
    let mut current: Option<usize> = at;
    while let Some(index) = current {
        let step: &PathStep<'_> = &steps[index];
        segments.push(match step.segment {
            PathSegment::Key(key) => key.to_string(),
            PathSegment::Index(i) => i.to_string(),
        });
        current = step.parent;
    }
    segments.reverse();
    JsonPointer::from(segments)
}

/// Logs the dialect warnings and records the dialect settings on a root schema object when any
/// is set (a boolean schema means the same in every dialect).
fn finish_parse(
    mut schema: Schema,
    resolved: &ResolvedDialect,
    settings: &JsonSchemaSettings,
) -> Schema {
    for warning in &resolved.warnings {
        log::debug!("json-schema-rs: {warning}");
    }
    let dialect_settings: DialectSettings = settings.dialect_settings();
    if let Some(object) = schema.as_object_mut()
        && dialect_settings != DialectSettings::default()
    {
        object.dialect_settings = Some(dialect_settings);
    }
    schema
}

/// Whether `dialect` follows draft 4's rules (its `id`, its boolean bounds): a resource of it has
/// shapes [`normalize_draft4_shapes`] rewrites and counts checked lexically.
fn needs_draft4_normalization(dialect: Dialect) -> bool {
    dialect.id_keyword() == "id" || dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier
}

/// Whether a lenient parse that succeeded directly must be redone through a [`Value`]: the
/// dialect has [`IntegerSemantics::Lexical`] and the text can contain a count keyword (the model
/// stores `2.0` as `2`, so only the `Value` still has the written form). A `\u` escape could
/// spell one, so it always answers `true`; text that is not UTF-8 also answers `true` and is
/// left to the parser. Unless a draft is forced, a document of a later draft is also redone
/// when its text can name a draft-4 metaschema (an embedded resource of draft 4 has its counts
/// checked lexically too): a `\u` escape could spell one, so it answers `true` too. The text
/// is scanned at most three times. Draft 4's boolean bounds need no `Value`: [`check_model`]
/// rewrites them on the model.
fn needs_value_pass(raw: RawSchema<'_>, dialect: Dialect, settings: &JsonSchemaSettings) -> bool {
    // The forms of drafts 0 to 3 are rewritten on the `Value` (see `draft3::normalize`).
    if dialect.draft3_forms() {
        return true;
    }
    let lexical_counts: bool = dialect.integer_semantics == IntegerSemantics::Lexical;
    let unforced: bool = settings.forced_spec_version.is_none();
    let embedded: bool = unforced && !needs_draft4_normalization(dialect);
    // A document that follows draft 4's rules can still embed a resource of drafts 0 to 3.
    let embedded3: bool = unforced && !embedded;
    if !lexical_counts && !embedded && !embedded3 {
        return false;
    }
    let text: &str = match raw {
        RawSchema::Str(s) => s,
        RawSchema::Slice(b) => match std::str::from_utf8(b) {
            Ok(s) => s,
            Err(_) => return true,
        },
    };
    let bytes: &[u8] = text.as_bytes();
    memmem::find(bytes, b"\\u").is_some()
        || (lexical_counts && contains_count_key(text))
        || (embedded && may_name_draft4_metaschema(bytes))
        || (embedded3
            && memmem::find_iter(bytes, b"draft-0")
                .any(|at| matches!(bytes.get(at + 7), Some(b'0'..=b'3'))))
}

/// Whether raw JSON text can hold the URI of a metaschema that follows draft 4's rules
/// (drafts 0 to 5, and the legacy `http://json-schema.org/schema`, each with or without its
/// empty fragment), written literally or with escaped slashes. A string that is not a `$schema`
/// value also matches; the walk on the `Value` sorts that out.
fn may_name_draft4_metaschema(bytes: &[u8]) -> bool {
    memmem::find_iter(bytes, b"draft-0").any(|at| matches!(bytes.get(at + 7), Some(b'0'..=b'5')))
        || memmem::find(bytes, b"json-schema.org/schema").is_some()
        || memmem::find(bytes, b"json-schema.org\\/schema").is_some()
}

/// The dialect of a schema object of `parent` that is an embedded schema resource with a
/// `$schema` naming a standard metaschema (2020-12 core §8.1.1: a resource may name its own
/// dialect), with `settings`' overrides applied; `None` for any other object, and always
/// `None` when `settings` forces a draft. The resource is the one [`embedded_spec_version`]
/// says.
pub(crate) fn embedded_dialect(
    map: &serde_json::Map<String, Value>,
    parent: Dialect,
    settings: &JsonSchemaSettings,
) -> Option<Dialect> {
    if settings.forced_spec_version.is_some() {
        return None;
    }
    let version: SpecVersion = embedded_spec_version(map, parent)?;
    Some(
        settings
            .dialect_settings()
            .apply_overrides(Dialect::for_spec_version(version)),
    )
}

/// Whether a schema object of `parent`, below its document's root, is the root of an embedded
/// schema resource, the one place its own `$schema` may name its dialect (2020-12 core §8.1.1).
/// Mirrors the registry: `id_of` gives the string a key holds, and `parent`'s id keyword
/// (`$id`, or draft 4's `id`; a `$id` names nothing in draft 4) opens a resource when the part
/// of that id before `#` is not empty (a fragment-only id such as `#a`, `#` or `""` changes no
/// base URI), unless a `$ref` beside it makes `parent` ignore that identifier (drafts 4 to 7).
/// The parser, the registry's reading of `$schema` and reverse codegen switch dialects exactly
/// here.
pub(crate) fn opens_embedded_resource<'a>(
    parent: Dialect,
    has_ref: bool,
    id_of: impl FnOnce(&'static str) -> Option<&'a str>,
) -> bool {
    !(parent.ref_siblings == RefSiblings::Ignored && has_ref)
        && id_of(parent.id_keyword())
            .is_some_and(|id: &str| !id.split_once('#').map_or(id, |(uri, _)| uri).is_empty())
}

/// The draft that `map`, a schema object of `parent` below its document's root, is read in by
/// its own `$schema` (see [`embedded_dialect`], before any settings): the `$schema` names a
/// draft and `map` opens an embedded resource ([`opens_embedded_resource`]). `None` when `map`
/// is read in `parent`.
pub(crate) fn embedded_spec_version(
    map: &serde_json::Map<String, Value>,
    parent: Dialect,
) -> Option<SpecVersion> {
    let version: SpecVersion =
        SpecVersion::from_schema_uri(map.get("$schema").and_then(Value::as_str)?)?;
    let has_ref: bool = map.get("$ref").is_some_and(Value::is_string);
    opens_embedded_resource(parent, has_ref, |key: &str| {
        map.get(key).and_then(Value::as_str)
    })
    .then_some(version)
}

/// Whether `root`, a document of `dialect`, has a schema object read in a draft from 0 to 3, whose
/// forms [`draft3::normalize`] rewrites: its root is, or, unless a draft is forced, an embedded
/// resource whose `$schema` names one is (`embeds_draft4`: one naming a draft that follows
/// draft 4's rules was found already). The walk by keywords runs only after a cheap screen for
/// such a `$schema`.
fn holds_draft3(
    root: &Value,
    dialect: Dialect,
    settings: &JsonSchemaSettings,
    embeds_draft4: bool,
) -> bool {
    dialect.draft3_forms()
        || (settings.forced_spec_version.is_none()
            && (embeds_draft4 || needs_draft4_normalization(dialect))
            && has_draft3_schema_key(root)
            && draft3::has_draft3_object(root, dialect, settings))
}

/// Whether any object under `root`, at any position, has a `$schema` naming a draft from 0 to 3.
/// Iterative.
fn has_draft3_schema_key(root: &Value) -> bool {
    let mut stack: Vec<&Value> = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                if map
                    .get("$schema")
                    .and_then(Value::as_str)
                    .and_then(SpecVersion::from_schema_uri)
                    .is_some_and(|version| Dialect::for_spec_version(version).draft3_forms())
                {
                    return true;
                }
                stack.extend(map.values().filter(|v| v.is_object() || v.is_array()));
            }
            Value::Array(items) => {
                stack.extend(items.iter().filter(|v| v.is_object() || v.is_array()));
            }
            _ => {}
        }
    }
    false
}

/// Whether `root`, a document of `dialect` whose root needs no draft-4 normalisation, embeds
/// a schema resource that does (see [`embedded_dialect`]). Iterative; reads only.
fn embeds_draft4_resource(root: &Value, dialect: Dialect, settings: &JsonSchemaSettings) -> bool {
    if settings.forced_spec_version.is_some()
        || needs_draft4_normalization(dialect)
        || !has_draft4_schema_key(root)
    {
        return false;
    }
    let mut stack: Vec<(&Value, Dialect)> = vec![(root, dialect)];
    let mut is_root: bool = true;
    while let Some((node, parent)) = stack.pop() {
        let Value::Object(map) = node else {
            continue;
        };
        let dialect: Dialect = if std::mem::take(&mut is_root) {
            parent
        } else {
            embedded_dialect(map, parent, settings).unwrap_or(parent)
        };
        if needs_draft4_normalization(dialect) {
            return true;
        }
        for_each_subschema(map, dialect, |child| stack.push((child, dialect)));
    }
    false
}

/// Whether any object under `root`, at any position, has a `$schema` naming a metaschema that
/// follows draft 4's rules (see [`may_name_draft4_metaschema`]). The cheap screen before
/// [`embeds_draft4_resource`]'s keyword-guided walk: one `$schema` lookup per object and no
/// keyword-table lookups, so a document of one draft pays little. Iterative.
fn has_draft4_schema_key(root: &Value) -> bool {
    let mut stack: Vec<&Value> = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                if map
                    .get("$schema")
                    .and_then(Value::as_str)
                    .is_some_and(|uri| may_name_draft4_metaschema(uri.as_bytes()))
                {
                    return true;
                }
                stack.extend(map.values().filter(|v| v.is_object() || v.is_array()));
            }
            Value::Array(items) => {
                stack.extend(items.iter().filter(|v| v.is_object() || v.is_array()));
            }
            _ => {}
        }
    }
    false
}

/// Calls `visit` with every subschema directly under `map`, by `dialect`'s keyword table.
fn for_each_subschema<'v>(
    map: &'v serde_json::Map<String, Value>,
    dialect: Dialect,
    mut visit: impl FnMut(&'v Value),
) {
    for (key, child) in map {
        if let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) {
            for_each_subschema_in(position, child, &mut visit);
        }
    }
}

/// Calls `visit` with every subschema directly in `value`, the value of a keyword whose
/// subschemas sit at `position`.
fn for_each_subschema_in<'v>(
    position: SubschemaPosition,
    value: &'v Value,
    mut visit: impl FnMut(&'v Value),
) {
    match (position, value) {
        (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
            items.iter().for_each(visit);
        }
        (SubschemaPosition::Map, Value::Object(entries)) => {
            entries.values().for_each(visit);
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => visit(child),
        (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
    }
}

/// Whether `text` has a quoted name from [`COUNT_KEYWORDS`] written literally. One SIMD pass over
/// the `"m` positions (every count keyword starts with `min` or `max`) instead of one scan per
/// keyword. A string value that spells a keyword also matches; the check on the `Value` sorts
/// that out.
fn contains_count_key(text: &str) -> bool {
    let bytes: &[u8] = text.as_bytes();
    memmem::find_iter(bytes, b"\"m").any(|quote| {
        let name: &[u8] = &bytes[quote + 1..];
        COUNT_KEYWORDS.iter().any(|keyword| {
            name.starts_with(keyword.as_bytes()) && name.get(keyword.len()) == Some(&b'"')
        })
    })
}

/// Checks the keyword values of every schema object of a built model and rewrites draft 4's
/// boolean bounds into the numeric shape the model holds; returns every keyword value that does
/// not have the shape its draft's metaschema gives it, one
/// [`JsonSchemaParseError::InvalidKeywordValue`] each, in walk order.
///
/// A keyword's value is checked exactly when the schema object's dialect defines the keyword
/// and its vocabulary is in force ([`keyword_value::checked_shape`]), at every position: the
/// root, typed subschemas, and the raw subschemas the model keeps in
/// [`JsonSchema::extensions`] (`not`, `if`, `patternProperties`, ...). A typed field holds a
/// value of its type, so only the extensions of a typed object are read: a field's keyword
/// whose value was not of the field's type is kept there. With `vocabularies_known` false (a
/// root whose `$schema` was not recognised), only the core vocabulary and `format` are
/// checked, likewise below an embedded resource whose `$schema` is not a standard metaschema;
/// the validator checks the rest once the registry has read the metaschema's `$vocabulary`.
///
/// Under [`ExclusiveBounds::BooleanModifier`], `exclusiveMinimum: true` next to `minimum`
/// becomes `exclusiveMinimum: <minimum>` with `minimum` removed, and `exclusiveMinimum: false`
/// (or either boolean without `minimum`, which has no effect and which strict parsing rejects
/// in [`check_keywords`]) is removed; likewise for `exclusiveMaximum` / `maximum`. A numeric
/// `exclusiveMinimum` is kept as the bound it states.
///
/// Under draft 4, a boolean in a schema position other than `additionalProperties` /
/// `additionalItems` is reported too: draft 4 has no boolean schemas.
///
/// The values of a schema object read in drafts 0 to 3 are not checked here: [`check_keywords`] has
/// read them as written. In draft 3, its boolean bounds are rewritten here only with
/// [`lenient_draft3_keywords`](JsonSchemaSettings::lenient_draft3_keywords); without it
/// [`draft3::adopt`] reads them.
///
/// An embedded schema resource with its own `$schema` is read in its own draft (see
/// [`embedded_dialect`]). With `marks`, only the typed schema objects they hold are visited
/// below the root: the others keep no keyword raw and hold no boolean schema, so there is
/// nothing to check in them. Iterative.
#[expect(
    clippy::too_many_lines,
    reason = "one explicit-stack walk over typed and raw nodes; splitting it scatters the frame"
)]
fn check_model(
    root: &mut Schema,
    frame: Frame,
    settings: &JsonSchemaSettings,
    marks: Option<&Marks>,
) -> Vec<JsonSchemaParseError> {
    let mut errors: Vec<JsonSchemaParseError> = Vec::new();
    let Schema::Object(root) = root else {
        return errors;
    };
    // As in `check_keywords`: each node records how it was reached instead of its pointer.
    let mut steps: Vec<PathStep<'_>> = Vec::new();
    let mut stack: Vec<ModelNode<'_>> = vec![ModelNode {
        node: NodeRef::Typed(root),
        at: None,
        frame,
    }];
    while let Some(ModelNode {
        node,
        at,
        frame: parent,
    }) = stack.pop()
    {
        match node {
            NodeRef::Typed(schema) => {
                let frame: Frame = if at.is_none() {
                    parent
                } else {
                    parent.typed_resource(schema, settings)
                };
                if frame.rewrites_bounds() {
                    normalize_typed_bounds(schema);
                }
                if frame.rewrites()
                    && !frame.dialect.boolean_schemas()
                    && !frame.dialect.draft3_forms()
                {
                    if settings.lenient_booleans {
                        rewrite_typed_booleans(schema, frame);
                    } else if frame.checks() {
                        check_typed_booleans(schema, frame, at, &steps, &mut errors);
                    }
                }
                let visits = |child: &JsonSchema| marks.is_none_or(|marks| marks.visits(child));
                let (all_of_keyword, any_of_keyword): (&str, &str) =
                    (schema.all_of_keyword(), schema.any_of_keyword());
                let JsonSchema {
                    defs,
                    definitions,
                    properties,
                    additional_properties,
                    items,
                    all_of,
                    any_of,
                    one_of,
                    extensions,
                    forms_of,
                    ..
                } = schema;
                let own_forms: bool = forms_of.is_some();
                for (index, keyword, map) in [
                    (DEFS, "$defs", defs.as_mut()),
                    (DEFINITIONS, "definitions", definitions.as_mut()),
                    (PROPERTIES, "properties", Some(properties)),
                ] {
                    let (Some(map), Some(inner)) = (map, frame.under_map(index, marks.is_none()))
                    else {
                        continue;
                    };
                    let mut keyword_at: Option<usize> = None;
                    for (name, child) in map.iter_mut() {
                        if let Schema::Object(child) = child
                            && visits(child)
                        {
                            let parent: usize = *keyword_at.get_or_insert_with(|| {
                                push_step(&mut steps, at, PathSegment::Key(keyword))
                            });
                            let child_at: usize =
                                push_step(&mut steps, Some(parent), PathSegment::Key(name));
                            stack.push(ModelNode::typed(child, child_at, inner));
                        }
                    }
                }
                for (index, keyword, child) in [
                    (
                        ADDITIONAL_PROPERTIES,
                        "additionalProperties",
                        additional_properties.as_mut(),
                    ),
                    (ITEMS, "items", items.as_mut()),
                ] {
                    if let Some(Schema::Object(child)) = child.filter(|_| frame.defines(index))
                        && visits(child)
                    {
                        let child_at: usize = push_step(&mut steps, at, PathSegment::Key(keyword));
                        stack.push(ModelNode::typed(child, child_at, frame));
                    }
                }
                for (index, keyword, list) in [
                    (ALL_OF, all_of_keyword, all_of.as_mut()),
                    (ANY_OF, any_of_keyword, any_of.as_mut()),
                    (ONE_OF, "oneOf", one_of.as_mut()),
                ] {
                    let Some(list) = list.filter(|_| frame.applies(index, own_forms)) else {
                        continue;
                    };
                    let mut keyword_at: Option<usize> = None;
                    for (index, child) in list.iter_mut().enumerate() {
                        if let Schema::Object(child) = child
                            && visits(child)
                        {
                            let parent: usize = *keyword_at.get_or_insert_with(|| {
                                push_step(&mut steps, at, PathSegment::Key(keyword))
                            });
                            let child_at: usize =
                                push_step(&mut steps, Some(parent), PathSegment::Index(index));
                            stack.push(ModelNode::typed(child, child_at, frame));
                        }
                    }
                }
                check_entries(
                    extensions.iter_mut(),
                    frame,
                    settings.lenient_booleans,
                    at,
                    &mut steps,
                    &mut stack,
                    &mut errors,
                );
            }
            NodeRef::Raw(value) => {
                let Value::Object(map) = value else {
                    continue;
                };
                let frame: Frame = parent.raw_resource(map, settings);
                if frame.rewrites_bounds() {
                    normalize_raw_bounds(map);
                }
                check_entries(
                    map.iter_mut(),
                    frame,
                    settings.lenient_booleans,
                    at,
                    &mut steps,
                    &mut stack,
                    &mut errors,
                );
            }
        }
    }
    errors
}

/// Reads a model that may not have been parsed (read with serde's `Deserialize`, or built in
/// code) as parsing reads it: checks its keyword values, one [`JsonSchemaParseError`] per
/// problem, and rewrites draft 4's boolean bounds ([`check_model`]) and the forms of drafts 0 to 3
/// ([`draft3::normalize`]). `dialect` is the root's where the registry resolved it (a document
/// without `$schema` is read in the draft of the resource that refers to it); without it, the
/// one its `$schema` and its [`dialect_settings`](JsonSchema::dialect_settings) give.
///
/// Returns the model as rewritten, or `None` when nothing in it needs reading
/// ([`unread_values`]): `root` is then used as it is, and was not copied. Nothing in a parsed
/// model does, unless `dialect` is of another draft than the one it was parsed in.
///
/// # Errors
///
/// Every problem found; or the rewritten model nests past
/// [`SCHEMA_NESTING_LIMIT`](super::SCHEMA_NESTING_LIMIT).
pub(crate) fn read_unparsed_model(
    root: &JsonSchema,
    dialect: Option<Dialect>,
) -> JsonSchemaParseResult<Option<Schema>> {
    let settings: JsonSchemaSettings =
        JsonSchemaSettings::from_dialect_settings(root.dialect_settings.unwrap_or_default());
    let resolved: ResolvedDialect = resolve_dialect_for_uri(root.schema.as_deref(), &settings)?;
    let given: bool = dialect.is_some();
    let dialect: Dialect = dialect.unwrap_or(resolved.dialect);
    let root_kind: RootKind = if root.openapi.is_some() {
        RootKind::Components
    } else {
        RootKind::Schema
    };
    // Drafts 0 to 3 have no vocabularies: a custom metaschema the registry found based on it declares
    // none.
    let known: bool = vocabularies_known(&resolved) || (given && dialect.draft3_forms());
    let frame: Frame = Frame::of_root(dialect, known, root_kind);
    let mut errors: Vec<JsonSchemaParseError> = Vec::new();
    let mut read: Schema = match unread_values(root, frame, &settings) {
        Unread::Nothing => return Ok(None),
        Unread::Values => Schema::Object(Box::new(root.clone())),
        Unread::Draft3Forms => {
            // Only a model nested past the limit is not written; the registry reports it.
            let Ok(mut written) = to_value_as_held(root) else {
                return Ok(None);
            };
            // As parsing does, before a branch the rewrite drops takes its counts with it.
            let checks: KeywordChecks = KeywordChecks {
                reject_unknown: false,
                openapi_keywords: OpenApiKeywords::None,
                root: root_kind,
                lexical_counts: true,
            };
            errors = check_keywords(&written, frame, checks, &settings);
            draft3::normalize(&mut written, dialect, &settings);
            let mut read: Schema = match serde_json::from_value(written) {
                Ok(read) => read,
                Err(error) => {
                    errors.push(JsonSchemaParseError::Serde(error));
                    return JsonSchemaParseErrors::from_vec(errors).map_or(Ok(None), Err);
                }
            };
            if !settings.lenient_draft3_keywords {
                draft3::adopt(&mut read, dialect, &settings);
            }
            if let Some(object) = read.as_object_mut() {
                object.dialect_settings = root.dialect_settings;
                object.openapi.clone_from(&root.openapi);
            }
            read
        }
    };
    errors.extend(check_model(&mut read, frame, &settings, None));
    JsonSchemaParseErrors::from_vec(errors).map_or(Ok(Some(read)), Err)
}

/// What a model holds that parsing would not have left in it (see [`unread_values`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unread {
    Nothing,
    /// Values [`check_model`] refuses or rewrites.
    Values,
    /// Forms [`draft3::normalize`] rewrites or [`draft3::adopt`] moves, or values drafts 0 to 3 refuse
    /// ([`check_keywords`]), and maybe values as above.
    Draft3Forms,
}

/// What `root`, a document read in `frame`, holds that parsing would not have left in it.
/// Visits the schema objects [`check_model`] visits, each in the same dialect, changing and
/// copying nothing. Iterative.
fn unread_values(root: &JsonSchema, frame: Frame, settings: &JsonSchemaSettings) -> Unread {
    let mut found: Unread = Unread::Nothing;
    let mut typed: Vec<(&JsonSchema, Frame)> = Vec::new();
    let mut raw: Vec<(&serde_json::Map<String, Value>, Frame)> = Vec::new();
    // The root's own `$schema` is already in `frame`.
    let mut next: Option<(&JsonSchema, Frame)> = Some((root, frame));
    loop {
        let own: Unread = if let Some((schema, frame)) = next.take() {
            let draft3: bool = frame.dialect.draft3_forms();
            let mut refused: bool = false;
            for_each_typed_subschema(schema, frame, |keyword, child, inner| match child {
                Schema::Object(child) => typed.push((child, inner)),
                Schema::Bool(_) => {
                    refused |= (inner.checks()
                        || (settings.lenient_booleans && inner.rewrites() && !draft3))
                        && refuses_booleans(keyword, frame);
                }
            });
            if refused {
                found = Unread::Values;
            }
            if draft3
                && (refused
                    || (frame.dialect.strict_draft3()
                        && draft3::is_unadopted(schema, frame.dialect))
                    || (frame.checks() && holds_wrong_draft3_list(schema, frame)))
            {
                Unread::Draft3Forms
            } else if schema.extensions.is_empty() {
                Unread::Nothing
            } else {
                let get = |key: &str| schema.extensions.get(key);
                unread_entries(&schema.extensions, get, frame, settings, &mut raw)
            }
        } else if let Some((map, parent)) = raw.pop() {
            let frame: Frame = parent.raw_resource(map, settings);
            unread_entries(map, |key| map.get(key), frame, settings, &mut raw)
        } else if let Some((schema, parent)) = typed.pop() {
            next = Some((schema, parent.typed_resource(schema, settings)));
            continue;
        } else {
            return found;
        };
        match own {
            Unread::Nothing => {}
            Unread::Values => found = Unread::Values,
            Unread::Draft3Forms => return Unread::Draft3Forms,
        }
    }
}

/// What `entries`, the keys and values of a schema object read in `frame`, hold for
/// [`unread_values`]; `get` looks up one of them. Queues the raw subschemas under them.
fn unread_entries<'a>(
    entries: impl IntoIterator<Item = (&'a String, &'a Value)>,
    get: impl Fn(&str) -> Option<&'a Value>,
    frame: Frame,
    settings: &JsonSchemaSettings,
    raw: &mut Vec<(&'a serde_json::Map<String, Value>, Frame)>,
) -> Unread {
    let mut unread: bool = false;
    for (key, value) in entries {
        let Some(keyword) = frame.dialect.keyword(key) else {
            continue;
        };
        let draft3: bool = frame.dialect.draft3_forms();
        let wrong: bool = frame.checks()
            && (wrong_shape(key, keyword, value, frame).is_some()
                || (draft3 && has_wrong_count(key, value, frame.dialect))
                || (draft3
                    && frame.vocabularies_known
                    && value.is_boolean()
                    && modified_bound(key, frame.dialect)
                        .is_some_and(|bound| get(bound).is_none())));
        if draft3 && (wrong || draft3::is_form(key, value, frame.dialect)) {
            return Unread::Draft3Forms;
        }
        unread |= wrong
            || (frame.rewrites_bounds()
                && value.is_boolean()
                && modified_bound(key, frame.dialect)
                    .is_some_and(|bound| get(bound).is_none_or(Value::is_number)));
        let Some(position) = keyword.subschemas else {
            continue;
        };
        let rewrites_booleans: bool = settings.lenient_booleans
            && frame.rewrites()
            && !draft3
            && !keyword_value::takes_boolean_schemas(key, frame.dialect);
        for_each_subschema_in(position, value, |child| match child {
            Value::Object(child) => raw.push((child, frame)),
            Value::Bool(_) => unread |= rewrites_booleans,
            _ => {}
        });
    }
    if unread {
        Unread::Values
    } else {
        Unread::Nothing
    }
}

/// Whether `key` is a count keyword whose number is no integer as `dialect` reads integers.
fn has_wrong_count(key: &str, value: &Value, dialect: Dialect) -> bool {
    COUNT_KEYWORDS.contains(&key)
        && value
            .as_number()
            .is_some_and(|n| !number::is_integer(n, dialect.integer_semantics))
}

/// The bound that `key`, one of `dialect`'s [`boolean_bounds`], modifies as a boolean; `None` for
/// any other keyword.
fn modified_bound(key: &str, dialect: Dialect) -> Option<&'static str> {
    boolean_bounds(dialect)
        .into_iter()
        .find(|(modifier, _, _)| *modifier == key)
        .map(|(_, bound, _)| bound)
}

/// Whether the `type` or `enum` of `schema`, read in a draft from 0 to 3 in `frame`, is one that
/// draft refuses. Any other value it refuses fits no typed field.
fn holds_wrong_draft3_list(schema: &JsonSchema, frame: Frame) -> bool {
    let distinct: bool = !frame.dialect.before_draft2();
    frame.vocabularies_known
        && ((distinct && schema.type_.is_some_and(TypeSet::repeats_a_name))
            || schema.enum_values.as_ref().is_some_and(|values| {
                values.is_empty() || (distinct && number::first_duplicate(values).is_some())
            }))
}

/// Whether a boolean schema in the typed field `keyword` of a schema object read in `frame` is
/// one [`check_typed_booleans`] reports.
fn refuses_booleans(keyword: &str, frame: Frame) -> bool {
    !keyword_value::takes_boolean_schemas(keyword, frame.dialect)
        && frame.dialect.keyword(keyword).is_some_and(|defined| {
            keyword_value::checked_shape(defined, frame.dialect, frame.vocabularies_known).is_some()
        })
}

/// Calls `visit` with the keyword, the schema and the frame of every subschema in a typed field
/// of `schema` that [`check_model`] visits without marks.
fn for_each_typed_subschema<'a>(
    schema: &'a JsonSchema,
    frame: Frame,
    mut visit: impl FnMut(&'static str, &'a Schema, Frame),
) {
    for (index, keyword, map) in [
        (DEFS, "$defs", schema.defs.as_ref()),
        (DEFINITIONS, "definitions", schema.definitions.as_ref()),
        (PROPERTIES, "properties", Some(&schema.properties)),
    ] {
        if let (Some(map), Some(inner)) = (map, frame.under_map(index, true)) {
            for child in map.values() {
                visit(keyword, child, inner);
            }
        }
    }
    for (index, keyword, child) in [
        (
            ADDITIONAL_PROPERTIES,
            "additionalProperties",
            schema.additional_properties.as_ref(),
        ),
        (ITEMS, "items", schema.items.as_ref()),
    ] {
        if let Some(child) = child.filter(|_| frame.defines(index)) {
            visit(keyword, child, frame);
        }
    }
    for (index, keyword, list) in [
        (ALL_OF, "allOf", schema.all_of.as_ref()),
        (ANY_OF, "anyOf", schema.any_of.as_ref()),
        (ONE_OF, "oneOf", schema.one_of.as_ref()),
    ] {
        if let Some(list) = list.filter(|_| frame.applies(index, schema.forms_of.is_some())) {
            for child in list {
                visit(keyword, child, frame);
            }
        }
    }
}

/// The typed fields of [`JsonSchema`] that hold subschemas, by their bit in [`Frame`].
const DEFS: u8 = 0;
const DEFINITIONS: u8 = 1;
const PROPERTIES: u8 = 2;
const ADDITIONAL_PROPERTIES: u8 = 3;
const ITEMS: u8 = 4;
const ALL_OF: u8 = 5;
const ANY_OF: u8 = 6;
const ONE_OF: u8 = 7;

/// What [`check_model`] does with the schema objects it visits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Reports their wrong values and rewrites the rest: under the keywords their draft defines.
    Checked,
    /// Only rewrites: under a `definitions` or `$defs` that is unknown to draft 3, which nothing
    /// checks but a `$ref` may point into (the compiler then checks what it reaches).
    Rewritten,
    /// Neither, until a draft-3 resource: under a `$defs` unknown to another draft.
    Passed,
}

/// The dialect [`check_model`] reads a schema object in.
#[derive(Clone, Copy)]
struct Frame {
    dialect: Dialect,
    /// Whether the dialect's vocabularies are known (see [`check_model`]).
    vocabularies_known: bool,
    /// Which typed subschema fields the dialect defines as keywords, one bit each.
    typed: u8,
    reading: Reading,
    /// Whether this is a root whose `definitions` are checked ([`RootKind::Components`]).
    components: bool,
}

impl Frame {
    fn of(dialect: Dialect, vocabularies_known: bool) -> Frame {
        let mut typed: u8 = 0;
        for (index, keyword) in [
            (DEFS, "$defs"),
            (DEFINITIONS, "definitions"),
            (PROPERTIES, "properties"),
            (ADDITIONAL_PROPERTIES, "additionalProperties"),
            (ITEMS, "items"),
            (ALL_OF, "allOf"),
            (ANY_OF, "anyOf"),
            (ONE_OF, "oneOf"),
        ] {
            if dialect.keyword(keyword).is_some() {
                typed |= 1 << index;
            }
        }
        Frame {
            dialect,
            vocabularies_known,
            typed,
            reading: Reading::Checked,
            components: false,
        }
    }

    /// [`Frame::of`] for the root of a document.
    fn of_root(dialect: Dialect, vocabularies_known: bool, root: RootKind) -> Frame {
        Frame {
            components: root == RootKind::Components,
            ..Frame::of(dialect, vocabularies_known)
        }
    }

    /// Whether wrong values are reported.
    fn checks(self) -> bool {
        self.reading == Reading::Checked
    }

    /// Whether draft 4's boolean bounds, and with
    /// [`lenient_booleans`](JsonSchemaSettings::lenient_booleans) its boolean schemas, are
    /// rewritten.
    fn rewrites(self) -> bool {
        self.reading != Reading::Passed
    }

    /// Whether [`check_model`] rewrites the boolean bounds of an object read in this frame into the
    /// numeric shape: those of strict draft 3 are [`draft3::adopt`]'s.
    fn rewrites_bounds(self) -> bool {
        self.rewrites()
            && self.dialect.exclusive_bounds == ExclusiveBounds::BooleanModifier
            && !self.dialect.strict_draft3()
    }

    /// The frame the schemas of the typed map `index` are read in, or `None` when they are not
    /// visited: the dialect does not define the keyword. With `all`, those of `$defs` and
    /// `definitions` are visited anyway for the draft-3 objects in them, as
    /// [`draft3::subschemas_under`] says.
    fn under_map(self, index: u8, all: bool) -> Option<Frame> {
        if self.defines(index) || (self.components && index == DEFINITIONS) {
            return Some(Frame {
                components: false,
                ..self
            });
        }
        (all && index != PROPERTIES).then(|| Frame {
            reading: match self.reading {
                Reading::Checked | Reading::Rewritten if self.dialect.draft3_forms() => {
                    Reading::Rewritten
                }
                Reading::Rewritten => Reading::Rewritten,
                Reading::Checked | Reading::Passed => Reading::Passed,
            },
            ..self
        })
    }

    /// Whether the typed list `index` of a schema object applies: the dialect defines its keyword,
    /// or the object holds the own keywords of drafts 0 to 3 ([`JsonSchema::forms_of`]).
    fn applies(self, index: u8, own_forms: bool) -> bool {
        self.defines(index) || (own_forms && index != ONE_OF)
    }

    /// Whether the dialect defines the typed field `index` as a keyword.
    fn defines(self, index: u8) -> bool {
        self.typed & (1 << index) != 0
    }

    /// The frame of a schema object below the root with `$schema` `schema_uri`: its own draft
    /// when it is an embedded resource naming a standard metaschema (see [`embedded_dialect`]);
    /// this frame with its vocabularies unknown when it is an embedded resource naming another
    /// metaschema; this frame otherwise.
    fn resource<'v>(
        self,
        schema_uri: Option<&str>,
        has_ref: bool,
        id_of: impl FnOnce(&'static str) -> Option<&'v str>,
        settings: &JsonSchemaSettings,
    ) -> Frame {
        let Some(uri) = schema_uri else {
            return self;
        };
        if settings.forced_spec_version.is_some()
            || !opens_embedded_resource(self.dialect, has_ref, id_of)
        {
            return self;
        }
        match SpecVersion::from_schema_uri(uri) {
            Some(version) => {
                let dialect: Dialect = settings
                    .dialect_settings()
                    .apply_overrides(Dialect::for_spec_version(version));
                Frame {
                    reading: match self.reading {
                        Reading::Passed if dialect.draft3_forms() => Reading::Rewritten,
                        reading => reading,
                    },
                    ..Frame::of(dialect, true)
                }
            }
            None => Frame {
                vocabularies_known: false,
                ..self
            },
        }
    }

    /// [`Frame::resource`] of a typed schema object.
    fn typed_resource(self, schema: &JsonSchema, settings: &JsonSchemaSettings) -> Frame {
        self.resource(
            schema.schema.as_deref(),
            schema.ref_.is_some(),
            |key| match key {
                "$id" => schema.id.as_deref(),
                _ => schema.extensions.get(key).and_then(Value::as_str),
            },
            settings,
        )
    }

    /// [`Frame::resource`] of a raw schema object.
    fn raw_resource(
        self,
        map: &serde_json::Map<String, Value>,
        settings: &JsonSchemaSettings,
    ) -> Frame {
        self.resource(
            map.get("$schema").and_then(Value::as_str),
            map.get("$ref").is_some_and(Value::is_string),
            |key| map.get(key).and_then(Value::as_str),
            settings,
        )
    }
}

/// The shape `frame` gives the keyword `key`, when `value` does not have it.
fn wrong_shape(key: &str, keyword: &Keyword, value: &Value, frame: Frame) -> Option<ValueShape> {
    let shape: ValueShape =
        keyword_value::checked_shape(keyword, frame.dialect, frame.vocabularies_known)?;
    let fits: bool = shape.fits_in(
        value,
        keyword_value::takes_boolean_schemas(key, frame.dialect),
    );
    // An array `items` where the draft takes one schema (2020-12) is left to the validator, which
    // refuses it when it compiles: reverse code generation reads a standalone schema without
    // `$schema` before it knows the draft it writes. Draft 3 has no such reader.
    (!fits && (key != "items" || !value.is_array() || frame.dialect.draft3_forms()))
        .then_some(shape)
}

/// A schema object [`check_model`] visits: a typed one, or a raw one the model keeps in
/// [`JsonSchema::extensions`].
enum NodeRef<'a> {
    Typed(&'a mut JsonSchema),
    Raw(&'a mut Value),
}

/// One pending node of [`check_model`]: the node, the step that reached it (`None` = root) and
/// the frame of its parent.
struct ModelNode<'a> {
    node: NodeRef<'a>,
    at: Option<usize>,
    frame: Frame,
}

impl<'a> ModelNode<'a> {
    fn typed(schema: &'a mut JsonSchema, at: usize, frame: Frame) -> Self {
        ModelNode {
            node: NodeRef::Typed(schema),
            at: Some(at),
            frame,
        }
    }
}

/// Records the step from `parent` by `segment`, returning its index.
fn push_step<'a>(
    steps: &mut Vec<PathStep<'a>>,
    parent: Option<usize>,
    segment: PathSegment<'a>,
) -> usize {
    steps.push(PathStep { parent, segment });
    steps.len() - 1
}

/// Reports each of `entries` (a schema object's keys and values) whose value does not have the
/// shape `frame` gives its keyword, and queues the raw subschemas under them, by `frame`'s
/// keyword table. With `lenient_booleans`, a boolean subschema where the draft takes only
/// objects is rewritten first (see [`boolean_as_object`]). In draft 3 neither is done: its values
/// were read as written ([`check_keywords`]) and it takes no boolean schemas.
fn check_entries<'a>(
    entries: impl Iterator<Item = (&'a String, &'a mut Value)>,
    frame: Frame,
    lenient_booleans: bool,
    at: Option<usize>,
    steps: &mut Vec<PathStep<'a>>,
    stack: &mut Vec<ModelNode<'a>>,
    errors: &mut Vec<JsonSchemaParseError>,
) {
    for (key, child) in entries {
        let Some(keyword) = frame.dialect.keyword(key) else {
            continue;
        };
        let boolean_schemas: bool = keyword_value::takes_boolean_schemas(key, frame.dialect);
        let draft3: bool = frame.dialect.draft3_forms();
        if lenient_booleans
            && !boolean_schemas
            && !draft3
            && frame.rewrites()
            && let Some(position) = keyword.subschemas
        {
            rewrite_raw_booleans(position, child);
        }
        if frame.checks()
            && !draft3
            && let Some(shape) = wrong_shape(key, keyword, child, frame)
        {
            let (keyword, path, value): (String, JsonPointer, Value) =
                (key.clone(), path_to(steps, at), child.clone());
            let expected: &'static str = shape.expected_in(boolean_schemas);
            // Only its boolean subschemas keep it from fitting: name the setting that reads them.
            errors.push(if shape.fits_in(child, true) {
                JsonSchemaParseError::BooleanSubschema {
                    keyword,
                    path,
                    value,
                    expected,
                }
            } else {
                JsonSchemaParseError::InvalidKeywordValue {
                    keyword,
                    path,
                    value,
                    expected,
                }
            });
        }
        let Some(position) = keyword.subschemas else {
            continue;
        };
        let keyword_at: usize = push_step(steps, at, PathSegment::Key(key));
        let mut raw = |value: &'a mut Value, at: usize| {
            stack.push(ModelNode {
                node: NodeRef::Raw(value),
                at: Some(at),
                frame,
            });
        };
        match (position, child) {
            (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
                for (index, item) in items.iter_mut().enumerate() {
                    let item_at: usize =
                        push_step(steps, Some(keyword_at), PathSegment::Index(index));
                    raw(item, item_at);
                }
            }
            (SubschemaPosition::Map, Value::Object(entries)) => {
                for (name, entry) in entries.iter_mut() {
                    let entry_at: usize =
                        push_step(steps, Some(keyword_at), PathSegment::Key(name));
                    raw(entry, entry_at);
                }
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                raw(child, keyword_at);
            }
            (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
        }
    }
}

/// Reports each typed field of `schema` (read in `frame`, a draft without boolean schemas) that
/// holds a boolean schema where the draft takes only objects (see [`check_model`]).
fn check_typed_booleans(
    schema: &JsonSchema,
    frame: Frame,
    at: Option<usize>,
    steps: &[PathStep<'_>],
    errors: &mut Vec<JsonSchemaParseError>,
) {
    let is_bool = |schema: &Schema| matches!(schema, Schema::Bool(_));
    let in_map =
        |map: Option<&BTreeMap<String, Schema>>| map.is_some_and(|m| m.values().any(is_bool));
    let in_list = |list: Option<&Vec<Schema>>| list.is_some_and(|l| l.iter().any(is_bool));
    for (index, keyword, found) in [
        (DEFS, "$defs", in_map(schema.defs.as_ref())),
        (
            DEFINITIONS,
            "definitions",
            in_map(schema.definitions.as_ref()),
        ),
        (PROPERTIES, "properties", in_map(Some(&schema.properties))),
        (ITEMS, "items", schema.items.as_ref().is_some_and(is_bool)),
        (ALL_OF, "allOf", in_list(schema.all_of.as_ref())),
        (ANY_OF, "anyOf", in_list(schema.any_of.as_ref())),
        (ONE_OF, "oneOf", in_list(schema.one_of.as_ref())),
    ] {
        if !found || !frame.defines(index) {
            continue;
        }
        let Some(defined) = frame.dialect.keyword(keyword) else {
            continue;
        };
        let Some(shape) =
            keyword_value::checked_shape(defined, frame.dialect, frame.vocabularies_known)
        else {
            continue;
        };
        let value: Value = match index {
            DEFS => serde_json::to_value(&schema.defs),
            DEFINITIONS => serde_json::to_value(&schema.definitions),
            PROPERTIES => serde_json::to_value(&schema.properties),
            ITEMS => serde_json::to_value(&schema.items),
            ALL_OF => serde_json::to_value(&schema.all_of),
            ANY_OF => serde_json::to_value(&schema.any_of),
            _ => serde_json::to_value(&schema.one_of),
        }
        .unwrap_or(Value::Null);
        errors.push(JsonSchemaParseError::BooleanSubschema {
            keyword: keyword.to_string(),
            path: path_to(steps, at),
            value,
            expected: shape.expected_in(false),
        });
    }
}

/// The schema object a boolean subschema means, for a draft without boolean schemas read with
/// [`JsonSchemaSettings::lenient_booleans`]: `true` as `{}`, `false` as `{"not": {}}`.
fn boolean_as_object(value: bool) -> JsonSchema {
    let mut schema: JsonSchema = JsonSchema::default();
    if let Value::Object(map) = boolean_as_value(value) {
        schema.extensions.extend(map);
    }
    schema
}

/// [`boolean_as_object`] as a raw value.
pub(super) fn boolean_as_value(value: bool) -> Value {
    if value {
        Value::Object(serde_json::Map::new())
    } else {
        serde_json::json!({"not": {}})
    }
}

/// Rewrites each boolean subschema in a typed field of `schema` (read in `frame`, a draft
/// without boolean schemas) that [`check_typed_booleans`] would report into the schema object
/// it means ([`boolean_as_object`]).
fn rewrite_typed_booleans(schema: &mut JsonSchema, frame: Frame) {
    let defines = |index: u8, keyword: &str| {
        frame.defines(index)
            && frame.dialect.keyword(keyword).is_some_and(|defined| {
                keyword_value::checked_shape(defined, frame.dialect, frame.vocabularies_known)
                    .is_some()
            })
    };
    let rewrite = |child: &mut Schema| {
        if let Schema::Bool(value) = *child {
            *child = Schema::Object(Box::new(boolean_as_object(value)));
        }
    };
    for (index, keyword, map) in [
        (DEFS, "$defs", schema.defs.as_mut()),
        (DEFINITIONS, "definitions", schema.definitions.as_mut()),
        (PROPERTIES, "properties", Some(&mut schema.properties)),
    ] {
        if let Some(map) = map.filter(|_| defines(index, keyword)) {
            map.values_mut().for_each(rewrite);
        }
    }
    if let Some(items) = schema.items.as_mut().filter(|_| defines(ITEMS, "items")) {
        rewrite(items);
    }
    for (index, keyword, list) in [
        (ALL_OF, "allOf", schema.all_of.as_mut()),
        (ANY_OF, "anyOf", schema.any_of.as_mut()),
        (ONE_OF, "oneOf", schema.one_of.as_mut()),
    ] {
        if let Some(list) = list.filter(|_| defines(index, keyword)) {
            list.iter_mut().for_each(rewrite);
        }
    }
}

/// Rewrites each boolean subschema in `value`, the raw value of a keyword whose subschemas sit at
/// `position`, into the schema object it means ([`boolean_as_value`]).
fn rewrite_raw_booleans(position: SubschemaPosition, value: &mut Value) {
    let rewrite = |child: &mut Value| {
        if let Value::Bool(b) = *child {
            *child = boolean_as_value(b);
        }
    };
    match (position, value) {
        (SubschemaPosition::Array | SubschemaPosition::SingleOrArray, Value::Array(items)) => {
            items.iter_mut().for_each(rewrite);
        }
        (SubschemaPosition::Map, Value::Object(entries)) => {
            entries.values_mut().for_each(rewrite);
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => rewrite(child),
        (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
    }
}

/// Draft 4's boolean bounds of a typed schema object, which the model keeps in its
/// extensions, rewritten into its numeric fields (see [`check_model`]). A bound that is not a
/// number (kept raw in the extensions too) leaves its modifier as written, so the check names
/// the bound.
fn normalize_typed_bounds(schema: &mut JsonSchema) {
    for modifier in ["exclusiveMinimum", "exclusiveMaximum"] {
        let Some(&Value::Bool(exclusive)) = schema.extensions.get(modifier) else {
            continue;
        };
        let bound_name: &str = if modifier == "exclusiveMinimum" {
            "minimum"
        } else {
            "maximum"
        };
        if schema.extensions.contains_key(bound_name) {
            continue;
        }
        schema.extensions.remove(modifier);
        let (bound, field, bound_name) = if modifier == "exclusiveMinimum" {
            (
                &mut schema.minimum,
                &mut schema.exclusive_minimum,
                "minimum",
            )
        } else {
            (
                &mut schema.maximum,
                &mut schema.exclusive_maximum,
                "maximum",
            )
        };
        if bound.is_none() {
            log_lone_modifier(modifier, exclusive, bound_name);
        } else if exclusive {
            *field = bound.take();
        }
    }
}

/// Draft 4's boolean bounds of a raw schema object rewritten into the numeric shape (see
/// [`check_model`]). A bound that is not a number leaves its modifier as written, so the check
/// names the bound.
pub(crate) fn normalize_raw_bounds(map: &mut serde_json::Map<String, Value>) {
    for (modifier, bound) in [
        ("exclusiveMinimum", "minimum"),
        ("exclusiveMaximum", "maximum"),
    ] {
        let Some(&Value::Bool(exclusive)) = map.get(modifier) else {
            continue;
        };
        match map.get(bound) {
            None => {
                map.remove(modifier);
                log_lone_modifier(modifier, exclusive, bound);
            }
            Some(Value::Number(_)) => {
                map.remove(modifier);
                if exclusive && let Some(value) = map.remove(bound) {
                    map.insert(modifier.to_string(), value);
                }
            }
            Some(_) => {}
        }
    }
}

/// Draft 4 requires the bound beside its modifier (validation §5.1.2, §5.1.3); alone the
/// modifier changes nothing, so it is dropped. Strict parsing and `MetaschemaCheck::Validate`
/// reject such a document instead.
fn log_lone_modifier(modifier: &str, exclusive: bool, bound: &str) {
    log::debug!(
        "json-schema-rs: draft-4 \"{modifier}\": {exclusive} without \"{bound}\" has no effect; ignored"
    );
}

impl JsonSchema {
    /// The keyword [`all_of`](Self::all_of) is written as: `allOf`, or drafts 0 to 3's `extends`.
    pub(crate) fn all_of_keyword(&self) -> &'static str {
        if self.forms_of.is_some() {
            "extends"
        } else {
            "allOf"
        }
    }

    /// The keyword [`any_of`](Self::any_of) is written as: `anyOf`, or drafts 0 to 3's `type`.
    pub(crate) fn any_of_keyword(&self) -> &'static str {
        if self.forms_of.is_some() {
            "type"
        } else {
            "anyOf"
        }
    }

    /// The effective [`Dialect`] of this schema as a document root, from its `$schema` and the
    /// [`dialect_settings`](JsonSchema::dialect_settings) it was parsed with (Draft 2020-12, or
    /// the default draft, when `$schema` is absent or unrecognised). A custom metaschema's
    /// `$vocabulary` and embedded resources' `$schema` are the [`Registry`](super::Registry)'s.
    #[must_use]
    pub fn dialect(&self) -> Dialect {
        let settings: JsonSchemaSettings =
            JsonSchemaSettings::from_dialect_settings(self.dialect_settings.unwrap_or_default());
        resolve_dialect_for_uri(self.schema.as_deref(), &settings)
            .map_or_default(|resolved| resolved.dialect)
    }

    /// The identifier this schema writes in `dialect`'s id keyword: [`id`](Self::id) (`$id`),
    /// or draft 4's `id`, which the model keeps in [`extensions`](Self::extensions). A document
    /// root is named in its own [`dialect`](Self::dialect)'s keyword: `id_in(schema.dialect())`.
    ///
    /// ```
    /// use json_schema_rs::JsonSchema;
    ///
    /// let schema: JsonSchema = serde_json::from_str(
    ///     r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://example.com/a","$id":"https://example.com/b"}"#,
    /// )
    /// .unwrap();
    /// assert_eq!(Some("https://example.com/a"), schema.id_in(schema.dialect()));
    /// ```
    #[must_use]
    pub fn id_in(&self, dialect: Dialect) -> Option<&str> {
        match dialect.id_keyword() {
            "$id" => self.id.as_deref(),
            keyword => self.extensions.get(keyword).and_then(Value::as_str),
        }
    }

    /// Returns this schema's direct subschema objects (boolean schemas have none) and its raw
    /// `extensions`, as [`subschemas_mut`](Self::subschemas_mut) does, for reading only.
    pub(crate) fn subschemas(&self) -> (Vec<&JsonSchema>, &BTreeMap<String, Value>) {
        let mut children: Vec<&JsonSchema> = Vec::new();
        // Not `collect`, which steps through the chain of iterators one item at a time.
        self.typed_subschemas()
            .for_each(|child: &JsonSchema| children.push(child));
        (children, &self.extensions)
    }

    /// The subschema objects of [`subschemas`](Self::subschemas), in its order.
    pub(crate) fn typed_subschemas(&self) -> impl Iterator<Item = &JsonSchema> {
        let defs = self.defs.iter().flat_map(BTreeMap::values);
        let definitions = self.definitions.iter().flat_map(BTreeMap::values);
        let lists = [&self.all_of, &self.any_of, &self.one_of]
            .into_iter()
            .flatten()
            .flatten();
        defs.chain(definitions)
            .chain(self.properties.values())
            .chain(self.additional_properties.as_ref())
            .chain(self.items.as_ref())
            .chain(lists)
            .filter_map(Schema::as_object)
    }

    /// Returns mutable references to this schema's direct subschema objects (boolean schemas
    /// have none), in a fixed order: `$defs`, `definitions`, `properties`,
    /// `additionalProperties`, `items`, `allOf`, `anyOf`, `oneOf`. Walk the whole tree with an
    /// explicit stack over this.
    ///
    /// The raw `extensions` come back beside them, borrowed at once, since keywords held there
    /// (`prefixItems`, `unevaluatedProperties`) can hold subschemas too.
    pub(crate) fn subschemas_mut(
        &mut self,
    ) -> (Vec<&mut JsonSchema>, &mut BTreeMap<String, Value>) {
        let mut children: Vec<&mut Schema> = Vec::new();
        if let Some(defs) = self.defs.as_mut() {
            children.extend(defs.values_mut());
        }
        if let Some(definitions) = self.definitions.as_mut() {
            children.extend(definitions.values_mut());
        }
        children.extend(self.properties.values_mut());
        children.extend(self.additional_properties.as_mut());
        children.extend(self.items.as_mut());
        for list in [
            self.all_of.as_mut(),
            self.any_of.as_mut(),
            self.one_of.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            children.extend(list.iter_mut());
        }
        (
            children
                .into_iter()
                .filter_map(Schema::as_object_mut)
                .collect(),
            &mut self.extensions,
        )
    }
}

/// Parses a JSON Schema document from a string using default [`JsonSchemaSettings`]. For custom
/// settings, use [`Schema::new_from_str`].
impl TryFrom<&str> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Schema::new_from_str(value, &JsonSchemaSettings::default())
    }
}

/// Parses a JSON Schema document from an owned string using default settings. For custom
/// settings, use [`Schema::new_from_str`].
impl TryFrom<String> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Schema::new_from_str(&value, &JsonSchemaSettings::default())
    }
}

/// Parses a JSON Schema document from a byte slice using default settings. For custom settings,
/// use [`Schema::new_from_slice`].
impl TryFrom<&[u8]> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
        Schema::new_from_slice(value, &JsonSchemaSettings::default())
    }
}

/// Parses a JSON Schema document from an already-parsed [`serde_json::Value`] using default
/// settings. For custom settings, use [`Schema::new_from_serde_value`].
///
/// A `Value` cannot show a key its text repeated in one object: parsing the text kept the last one.
/// Read text with `Schema::try_from(&str)` or [`schema_value_from_str`], which refuse one.
impl TryFrom<&serde_json::Value> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: &serde_json::Value) -> Result<Self, Self::Error> {
        Schema::new_from_serde_value(value, &JsonSchemaSettings::default())
    }
}

/// Parses a JSON Schema document from an open file using default settings. I/O errors are
/// reported as [`JsonSchemaParseError::Io`]. For custom settings, use
/// [`Schema::new_from_reader`].
impl TryFrom<std::fs::File> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: std::fs::File) -> Result<Self, Self::Error> {
        Schema::new_from_reader(value, &JsonSchemaSettings::default())
    }
}

/// Parses a JSON Schema document from a file path using default settings. I/O errors (e.g. file
/// not found) are reported as [`JsonSchemaParseError::Io`]. For custom settings, use
/// [`Schema::new_from_path`].
impl TryFrom<&std::path::Path> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: &std::path::Path) -> Result<Self, Self::Error> {
        Schema::new_from_path(value, &JsonSchemaSettings::default())
    }
}

/// Parses a JSON Schema document from an owned path using default settings. I/O errors are
/// reported as [`JsonSchemaParseError::Io`]. For custom settings, use [`Schema::new_from_path`].
impl TryFrom<std::path::PathBuf> for Schema {
    type Error = JsonSchemaParseErrors;

    fn try_from(value: std::path::PathBuf) -> Result<Self, Self::Error> {
        Schema::new_from_path(&value, &JsonSchemaSettings::default())
    }
}

impl TryFrom<&JsonSchema> for String {
    type Error = JsonSchemaParseError;

    fn try_from(schema: &JsonSchema) -> Result<String, Self::Error> {
        serde_json::to_string(schema).map_err(Into::into)
    }
}

impl TryFrom<&JsonSchema> for Vec<u8> {
    type Error = JsonSchemaParseError;

    fn try_from(schema: &JsonSchema) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(schema).map_err(Into::into)
    }
}

impl TryFrom<JsonSchema> for String {
    type Error = JsonSchemaParseError;

    fn try_from(schema: JsonSchema) -> Result<String, Self::Error> {
        serde_json::to_string(&schema).map_err(Into::into)
    }
}

impl TryFrom<JsonSchema> for Vec<u8> {
    type Error = JsonSchemaParseError;

    fn try_from(schema: JsonSchema) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(&schema).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::{Frame, JsonSchema, Schema, Unread, unread_values};
    use crate::json_schema::{
        Dialect, DialectSettings, ExclusiveBounds, FormatMode, IntegerSemantics,
        JsonSchemaParseError, JsonSchemaParseErrors, JsonSchemaSettings, JsonType, RefSiblings,
        SpecVersion, TypeSet, UnknownSchemaUri,
    };
    use std::collections::BTreeMap;
    use std::io;

    /// Only a model with something to rewrite or refuse is copied when it is read again.
    #[test]
    fn a_parsed_model_holds_nothing_unread() {
        let unread = |schema: &Schema| -> Unread {
            let root: &JsonSchema = schema.as_object().expect("a schema object");
            let settings: JsonSchemaSettings = JsonSchemaSettings::default();
            let dialect: Dialect = root.dialect();
            unread_values(root, Frame::of(dialect, true), &settings)
        };
        let cases: [(serde_json::Value, Unread); 6] = [
            (
                serde_json::json!({"minimum": 1, "type": "integer"}),
                Unread::Nothing,
            ),
            (
                serde_json::json!({"minimum": 1, "exclusiveMinimum": true}),
                Unread::Draft3Forms,
            ),
            (
                serde_json::json!({"extends": {"minLength": -1}}),
                Unread::Draft3Forms,
            ),
            (serde_json::json!({"divisibleBy": 2}), Unread::Draft3Forms),
            (
                serde_json::json!({"type": ["string", {"required": false}]}),
                Unread::Draft3Forms,
            ),
            (
                serde_json::json!({"patternProperties": {"b": {"dependencies": {"a": "b"}}}}),
                Unread::Draft3Forms,
            ),
        ];
        let mut expected: Vec<(serde_json::Value, Unread, Option<Unread>)> = Vec::new();
        let mut actual: Vec<(serde_json::Value, Unread, Option<Unread>)> = Vec::new();
        for (schema, built) in cases {
            let document: serde_json::Value = serde_json::json!({
                "$schema": "http://json-schema.org/draft-03/schema#",
                "properties": {"a": schema},
            });
            let model: Schema = serde_json::from_value(document.clone()).expect("a schema");
            let parsed: Option<Unread> =
                Schema::new_from_serde_value(&document, &JsonSchemaSettings::default())
                    .ok()
                    .map(|schema: Schema| unread(&schema));
            let refused: bool = document.to_string().contains("-1");
            expected.push((
                document.clone(),
                built,
                (!refused).then_some(Unread::Nothing),
            ));
            actual.push((document, unread(&model), parsed));
        }
        assert_eq!(expected, actual);
    }

    #[test]
    fn try_from_schema_to_string() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            title: Some("Root".to_string()),
            ..Default::default()
        };
        let actual: String = schema.try_into().expect("serialize");
        let expected = r#"{"type":"object","title":"Root"}"#;
        assert_eq!(expected, actual);
    }

    #[test]
    fn try_from_schema_with_comment_serializes_dollar_comment() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            comment: Some("Created by John Doe".to_string()),
            ..Default::default()
        };
        let actual: String = (&schema).try_into().expect("serialize");
        let expected_contains = r#""$comment":"Created by John Doe""#;
        assert!(
            actual.contains(expected_contains),
            "serialized schema should contain $comment; got: {actual}"
        );
    }

    #[test]
    fn try_from_schema_to_vec_u8() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        let actual: Vec<u8> = schema.try_into().expect("serialize");
        let expected: &[u8] = b"{\"type\":\"string\"}";
        assert_eq!(expected, actual.as_slice());
    }

    #[test]
    fn round_trip_parse_serialize_parse_compare() {
        let json = r#"{"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"title":"Root"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn round_trip_via_vec_u8() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string"}}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let bytes: Vec<u8> = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(bytes.as_slice())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed, reparsed);
    }

    // examples keyword (meta-data, draft-06+)

    #[test]
    fn parse_examples_present() {
        let json = r#"{"type":"string","examples":[1,"a",{"b":true}]}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            examples: Some(vec![
                serde_json::json!(1),
                serde_json::json!("a"),
                serde_json::json!({"b": true}),
            ]),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_examples_absent() {
        let json = r#"{"type":"string"}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_examples_empty_array() {
        let json = r#"{"type":"string","examples":[]}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            examples: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_examples_unchanged() {
        let json = r#"{"type":"object","examples":[1,2,3]}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = parsed;
        let actual: JsonSchema = reparsed;
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_parse_schema_with_examples_succeeds() {
        let json = r#"{"type":"object","properties":{},"examples":[1]}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let actual: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse with strict")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::new(),
            examples: Some(vec![serde_json::json!(1)]),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    // deprecated keyword (meta-data, draft 2019-09+)

    #[test]
    fn parse_deprecated_true() {
        let json = r#"{"type":"string","deprecated":true}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            deprecated: Some(true),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_deprecated_false() {
        let json = r#"{"type":"string","deprecated":false}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            deprecated: Some(false),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_deprecated_absent() {
        let json = r#"{"type":"string"}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_deprecated_unchanged() {
        let json = r#"{"type":"object","properties":{"old":{"type":"string","deprecated":true}}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = parsed;
        let actual: JsonSchema = reparsed;
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_parse_schema_with_deprecated_succeeds() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string","deprecated":true}}}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let actual: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse with strict")
            .into_object()
            .expect("schema object");
        let mut properties: BTreeMap<String, Schema> = BTreeMap::new();
        properties.insert(
            "x".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                deprecated: Some(true),
                ..Default::default()
            }),
        );
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties,
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    // TryFrom: parse a document with default settings

    #[test]
    fn try_from_str_success() {
        let json: &str = r#"{"type":"object","properties":{}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Object.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_str_invalid_json() {
        let json: &str = "not json";
        let result: Result<Schema, JsonSchemaParseErrors> = Schema::try_from(json);
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Serde(_)])
        ));
    }

    #[test]
    fn try_from_string_success() {
        let json: String = r#"{"type":"string"}"#.to_string();
        let actual: JsonSchema = Schema::try_from(json)
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::String.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_slice_success() {
        let bytes: &[u8] = r#"{"type":"array","items":{"type":"string"}}"#.as_bytes();
        let actual: JsonSchema = Schema::try_from(bytes)
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Array.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_serde_value_success() {
        let value: serde_json::Value =
            serde_json::json!({"type": "object", "properties": {"a": {"type": "integer"}}});
        let actual: JsonSchema = Schema::try_from(&value)
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Object.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_serde_value_invalid_type() {
        let value: serde_json::Value = serde_json::json!("not an object");
        let result: Result<Schema, JsonSchemaParseErrors> = Schema::try_from(&value);
        assert!(result.is_err());
    }

    #[test]
    fn try_from_file_success() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path = temp_dir.path().join("schema.json");
        let schema_json = r#"{"type":"object","properties":{}}"#;
        std::fs::write(&schema_path, schema_json).expect("write temp file");
        let f: std::fs::File = std::fs::File::open(&schema_path).expect("open");
        let actual: JsonSchema = Schema::try_from(f)
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Object.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_file_invalid_json() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path = temp_dir.path().join("bad.json");
        std::fs::write(&schema_path, "not json").expect("write temp file");
        let f: std::fs::File = std::fs::File::open(&schema_path).expect("open");
        let result: Result<Schema, JsonSchemaParseErrors> = Schema::try_from(f);
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Serde(_)])
        ));
    }

    #[test]
    fn try_from_path_success() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path: std::path::PathBuf = temp_dir.path().join("schema.json");
        let schema_json = r#"{"type":"array","items":{"type":"string"}}"#;
        std::fs::write(&schema_path, schema_json).expect("write temp file");
        let actual: JsonSchema = Schema::try_from(schema_path.as_path())
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Array.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_path_file_not_found() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let missing_path: std::path::PathBuf = temp_dir.path().join("nonexistent.json");
        let result: Result<Schema, JsonSchemaParseErrors> =
            Schema::try_from(missing_path.as_path());
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Io(_)])
        ));
    }

    #[test]
    fn try_from_path_buf_success() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path: std::path::PathBuf = temp_dir.path().join("schema.json");
        let schema_json = r#"{"type":"number"}"#;
        std::fs::write(&schema_path, schema_json).expect("write temp file");
        let actual: JsonSchema = Schema::try_from(schema_path)
            .expect("try_from")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Number.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn try_from_schema_integer_to_vec_u8() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            ..Default::default()
        };
        let actual: Vec<u8> = schema.try_into().expect("serialize");
        let expected: &[u8] = b"{\"type\":\"integer\"}";
        assert_eq!(expected, actual.as_slice());
    }

    #[test]
    fn try_from_schema_number_to_vec_u8() {
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Number.into()),
            ..Default::default()
        };
        let actual: Vec<u8> = schema.try_into().expect("serialize");
        let expected: &[u8] = b"{\"type\":\"number\"}";
        assert_eq!(expected, actual.as_slice());
    }

    /// The primary type of a schema whose `type` is `type_json` (`null` = keyword absent).

    #[test]
    fn try_from_schema_array_with_items_to_string() {
        let item_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        let schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            items: Some(Schema::from(item_schema)),
            ..Default::default()
        };
        let actual: String = schema.try_into().expect("serialize");
        let expected = r#"{"type":"array","items":{"type":"string"}}"#;
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_parse_serialize_parse_compare_with_items() {
        let json = r#"{"type":"array","items":{"type":"string"}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn parse_unique_items_true() {
        let json = r#"{"type":"array","items":{"type":"string"},"uniqueItems":true}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<bool> = Some(true);
        let actual: Option<bool> = parsed.unique_items;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_unique_items_false() {
        let json = r#"{"type":"array","items":{"type":"string"},"uniqueItems":false}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<bool> = Some(false);
        let actual: Option<bool> = parsed.unique_items;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_unique_items_absent() {
        let json = r#"{"type":"array","items":{"type":"string"}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<bool> = None;
        let actual: Option<bool> = parsed.unique_items;
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_parse_serialize_parse_compare_with_unique_items() {
        let json = r#"{"type":"array","items":{"type":"string"},"uniqueItems":true}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn parse_min_length() {
        let json = r#"{"type":"string","minLength":5}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(Some(5), parsed.min_length);
    }

    #[test]
    fn parse_max_length() {
        let json = r#"{"type":"string","maxLength":20}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(Some(20), parsed.max_length);
    }

    #[test]
    fn parse_min_length_max_length_both() {
        let json = r#"{"type":"string","minLength":2,"maxLength":50}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(Some(2), parsed.min_length);
        assert_eq!(Some(50), parsed.max_length);
    }

    #[test]
    fn parse_min_length_absent() {
        let json = r#"{"type":"string"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(None, parsed.min_length);
    }

    #[test]
    fn parse_max_length_absent() {
        let json = r#"{"type":"string"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(None, parsed.max_length);
    }

    #[test]
    fn parse_pattern() {
        let json = r#"{"type":"string","pattern":"^\\d+$"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = Some(r"^\d+$".to_string());
        let actual: Option<String> = parsed.pattern.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_pattern_absent() {
        let json = r#"{"type":"string"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = None;
        let actual: Option<String> = parsed.pattern.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_parse_serialize_parse_with_pattern() {
        let json = r#"{"type":"string","pattern":"^[a-z]+$"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = parsed;
        let actual: JsonSchema = reparsed;
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_parse_serialize_parse_with_min_length_max_length() {
        let json = r#"{"type":"string","minLength":2,"maxLength":50}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn parse_format_uuid() {
        let json = r#"{"type":"string","format":"uuid"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = Some("uuid".to_string());
        let actual: Option<String> = parsed.format;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_format_absent() {
        let json = r#"{"type":"string"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = None;
        let actual: Option<String> = parsed.format;
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_parse_serialize_format_uuid() {
        let json = r#"{"type":"string","format":"uuid"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed, reparsed);
    }

    // --- tests merged from parser ---

    #[test]
    fn deserialize_simple_object_schema() {
        let json = r#"{"type":"object","properties":{"a":{"type":"string"}}}"#;
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "a".to_string(),
                    Schema::from(JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }),
                );
                m
            },
            ..Default::default()
        };
        let actual: JsonSchema = serde_json::from_str(json).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_all_of_present() {
        let json = r#"{"allOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":"object","properties":{"b":{"type":"integer"}}}]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let mut props_a = BTreeMap::new();
        props_a.insert(
            "a".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
        );
        let mut props_b = BTreeMap::new();
        props_b.insert(
            "b".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::Integer.into()),
                ..Default::default()
            }),
        );
        let expected: Option<Vec<Schema>> = Some(vec![
            Schema::from(JsonSchema {
                type_: Some(JsonType::Object.into()),
                properties: props_a,
                ..Default::default()
            }),
            Schema::from(JsonSchema {
                type_: Some(JsonType::Object.into()),
                properties: props_b,
                ..Default::default()
            }),
        ]);
        let actual = parsed.all_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_all_of_absent() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string"}}}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = None;
        let actual = parsed.all_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_all_of_empty_array() {
        let json = r#"{"allOf":[]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = Some(vec![]);
        let actual = parsed.all_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_all_of_single_subschema() {
        let json = r#"{"allOf":[{"type":"object","properties":{"x":{"type":"string"}}}]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let mut props = BTreeMap::new();
        props.insert(
            "x".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
        );
        let expected: Option<Vec<Schema>> = Some(vec![Schema::from(JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: props,
            ..Default::default()
        })]);
        let actual = parsed.all_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_any_of_present() {
        let json = r#"{"anyOf":[{"type":"string"},{"type":"integer"}]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = Some(vec![
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
            Schema::from(JsonSchema {
                type_: Some(JsonType::Integer.into()),
                ..Default::default()
            }),
        ]);
        let actual = parsed.any_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_any_of_absent() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string"}}}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = None;
        let actual = parsed.any_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_any_of_empty_array() {
        let json = r#"{"anyOf":[]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = Some(vec![]);
        let actual = parsed.any_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_any_of_single_subschema() {
        let json = r#"{"anyOf":[{"type":"object","properties":{"x":{"type":"string"}}}]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let mut props = BTreeMap::new();
        props.insert(
            "x".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
        );
        let expected: Option<Vec<Schema>> = Some(vec![Schema::from(JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: props,
            ..Default::default()
        })]);
        let actual = parsed.any_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_one_of_present() {
        let json = r#"{"oneOf":[{"type":"string"},{"type":"integer"}]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = Some(vec![
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
            Schema::from(JsonSchema {
                type_: Some(JsonType::Integer.into()),
                ..Default::default()
            }),
        ]);
        let actual = parsed.one_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_one_of_absent() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string"}}}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = None;
        let actual = parsed.one_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_one_of_empty_array() {
        let json = r#"{"oneOf":[]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<Vec<Schema>> = Some(vec![]);
        let actual = parsed.one_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_one_of_single_subschema() {
        let json = r#"{"oneOf":[{"type":"object","properties":{"x":{"type":"string"}}}]}"#;
        let parsed = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let mut props = BTreeMap::new();
        props.insert(
            "x".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
        );
        let expected: Option<Vec<Schema>> = Some(vec![Schema::from(JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: props,
            ..Default::default()
        })]);
        let actual = parsed.one_of.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_with_required() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string"},"y":{"type":"string"}},"required":["x"]}"#;
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: {
                let mut m = BTreeMap::new();
                m.insert(
                    "x".to_string(),
                    Schema::from(JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }),
                );
                m.insert(
                    "y".to_string(),
                    Schema::from(JsonSchema {
                        type_: Some(JsonType::String.into()),
                        ..Default::default()
                    }),
                );
                m
            },
            required: Some(vec!["x".to_string()]),
            ..Default::default()
        };
        let actual: JsonSchema = serde_json::from_str(json).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_keeps_unknown_keys_in_extensions() {
        let json =
            r#"{"type":"object","properties":{},"$schema":"https://example.com","unknown":42}"#;
        let expected: JsonSchema = JsonSchema {
            schema: Some("https://example.com".to_string()),
            type_: Some(JsonType::Object.into()),
            extensions: BTreeMap::from([("unknown".to_string(), serde_json::json!(42))]),
            ..Default::default()
        };
        let actual: JsonSchema = serde_json::from_str(json).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_type_array_keeps_every_entry() {
        let json = r#"{"type":["string", "null"],"properties":{}}"#;
        let expected: JsonSchema = JsonSchema {
            type_: Some([JsonType::String, JsonType::Null].into_iter().collect()),
            ..Default::default()
        };
        let actual: JsonSchema = serde_json::from_str(json).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_array_with_items() {
        let json = r#"{"type":"array","items":{"type":"string"}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Array.into()),
            items: Some(Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            })),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_lenient_accepts_unknown_keys() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let json =
            r#"{"type":"object","properties":{},"$schema":"https://example.com","unknown":42}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_strict_rejects_unknown_key_at_root() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{},"unknown":42}"#;
        let expected: StrictOutcome = unknown("unknown", "");
        let actual: StrictOutcome = strict_outcome(Schema::new_from_str(json, &settings));
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_strict_rejects_unknown_key_in_nested_properties() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{"nested":{"type":"object","properties":{},"bad":1}}}"#;
        let expected: StrictOutcome = unknown("bad", "/properties/nested");
        let actual: StrictOutcome = strict_outcome(Schema::new_from_str(json, &settings));
        assert_eq!(expected, actual);
    }

    /// A strict parse's outcome: `Ok` on success, or every error as `(key, path)` for each
    /// [`JsonSchemaParseError::UnknownField`], in the order reported. Any other error panics,
    /// failing the test.
    type StrictOutcome = Result<(), Vec<(String, String)>>;

    fn strict_outcome(result: Result<Schema, JsonSchemaParseErrors>) -> StrictOutcome {
        match result {
            Ok(_) => Ok(()),
            Err(errors) => Err(errors
                .into_iter()
                .map(|error| match error {
                    JsonSchemaParseError::UnknownField { key, path } => {
                        (key, path.as_str().to_string())
                    }
                    other => panic!("expected UnknownField, got {other:?}"),
                })
                .collect()),
        }
    }

    fn strict_parse(json: &str) -> StrictOutcome {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        strict_outcome(Schema::new_from_str(json, &settings))
    }

    fn unknown(key: &str, path: &str) -> StrictOutcome {
        unknowns(&[(key, path)])
    }

    fn unknowns(keys: &[(&str, &str)]) -> StrictOutcome {
        Err(keys
            .iter()
            .map(|(key, path)| ((*key).to_string(), (*path).to_string()))
            .collect())
    }

    #[test]
    fn strict_reports_unknown_key_with_schema_path() {
        let expected: StrictOutcome = unknown("bogus", "/properties/a");
        let actual: StrictOutcome =
            strict_parse(r#"{"type":"object","properties":{"a":{"type":"string","bogus":1}}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_key_in_defs() {
        let expected: StrictOutcome = unknown("bogus", "/$defs/a");
        let actual: StrictOutcome = strict_parse(r#"{"$defs":{"a":{"bogus":1}}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_key_in_all_of_entry() {
        let expected: StrictOutcome = unknown("bogus", "/allOf/1");
        let actual: StrictOutcome = strict_parse(r#"{"allOf":[{},{"bogus":1}]}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_key_in_items() {
        let expected: StrictOutcome = unknown("bogus", "/items");
        let actual: StrictOutcome = strict_parse(r#"{"items":{"bogus":1}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_key_in_draft7_items_array() {
        let expected: Result<(), Vec<String>> =
            Err(vec!["unknown keyword \"bogus\" at /items/1".to_string()]);
        let actual: Result<(), Vec<String>> = strict_error_messages(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","items":[{},{"bogus":1}]}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_key_in_additional_properties() {
        let expected: StrictOutcome = unknown("bogus", "/additionalProperties");
        let actual: StrictOutcome = strict_parse(r#"{"additionalProperties":{"bogus":1}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_key_under_keyword_the_model_does_not_hold() {
        let expected: StrictOutcome = unknown("bogus", "/not/properties/x");
        let actual: StrictOutcome = strict_parse(r#"{"not":{"properties":{"x":{"bogus":1}}}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_escapes_property_name_in_path() {
        let expected: StrictOutcome = unknown("bogus", "/properties/a~1b~0c");
        let actual: StrictOutcome = strict_parse(r#"{"properties":{"a/b~c":{"bogus":1}}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_root_key_before_nested_key() {
        let expected: StrictOutcome = unknowns(&[("zzz", ""), ("bogus", "/properties/a")]);
        let actual: StrictOutcome = strict_parse(r#"{"properties":{"a":{"bogus":1}},"zzz":1}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_every_unknown_key_at_root_in_map_order() {
        let expected: StrictOutcome = unknowns(&[("alpha", ""), ("mid", ""), ("zeta", "")]);
        let actual: StrictOutcome = strict_parse(r#"{"zeta":1,"type":"string","alpha":2,"mid":3}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_keys_in_sibling_subschemas_in_walk_order() {
        let expected: StrictOutcome = unknowns(&[
            ("b", "/allOf/0"),
            ("a", "/allOf/1"),
            ("c", "/properties/x"),
            ("d", "/properties/y"),
        ]);
        let actual: StrictOutcome =
            strict_parse(r#"{"properties":{"x":{"c":1},"y":{"d":1}},"allOf":[{"b":1},{"a":1}]}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_unknown_keys_in_nested_subschemas_depth_first() {
        let expected: StrictOutcome = unknowns(&[
            ("a", "/allOf/0"),
            ("b", "/allOf/0/not"),
            ("c", "/allOf/0/not/items"),
            ("d", "/allOf/1"),
        ]);
        let actual: StrictOutcome =
            strict_parse(r#"{"allOf":[{"a":1,"not":{"b":1,"items":{"c":1}}},{"d":1}]}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_parses_document_with_no_problems() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r#"{"type":"object","properties":{"a":{"type":"string","minLength":1}},"allOf":[{"required":["a"]}]}"#,
        );
        assert_eq!(expected, actual);
    }

    /// Every error a strict parse of `json` reports, rendered with `Display`, in order.
    fn strict_error_messages(json: &str) -> Result<(), Vec<String>> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        Schema::new_from_str(json, &settings)
            .map(|_| ())
            .map_err(|errors| errors.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn strict_reports_unknown_keys_mixed_with_invalid_counts_in_walk_order() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"minLength\" value 2.0 at root: expected a non-negative integer written without a fraction or exponent".to_string(),
            "unknown keyword \"zzz\" at root".to_string(),
            "unknown keyword \"bogus\" at /properties/a".to_string(),
            "invalid \"maxItems\" value 3.0 at /properties/a: expected a non-negative integer written without a fraction or exponent".to_string(),
        ]);
        let actual: Result<(), Vec<String>> = strict_error_messages(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","minLength":2.0,"zzz":1,"properties":{"a":{"maxItems":3.0,"bogus":true}}}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_model_error_after_unknown_keys() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "unknown keyword \"bogus\" at root".to_string(),
            "unknown keyword \"extra\" at /items".to_string(),
            "invalid \"minLength\" value \"x\" at root: expected a non-negative integer"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> =
            strict_error_messages(r#"{"bogus":1,"minLength":"x","items":{"extra":1}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_reports_only_model_error_when_keys_are_known() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"minLength\" value \"x\" at root: expected a non-negative integer"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = strict_error_messages(r#"{"minLength":"x"}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_errors_display_one_line_per_error() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: &str = "unknown keyword \"bogus\" at root\n\
            invalid \"minLength\" value 2.0 at root: expected a non-negative integer written without a fraction or exponent\n\
            unknown keyword \"extra\" at /properties/a";
        let actual: String = Schema::new_from_str(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","bogus":1,"minLength":2.0,"properties":{"a":{"extra":true}}}"#,
            &settings,
        )
        .expect_err("three problems")
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_accepts_spec_keywords_the_model_does_not_hold() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r#"{"not":{},"if":{},"then":{},"else":{},"patternProperties":{"^a":{}},"propertyNames":{},"contains":{},"minContains":1,"dependentRequired":{"a":["b"]},"unevaluatedProperties":false,"$anchor":"x"}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_does_not_check_property_names() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(r#"{"properties":{"bogus":{"type":"string"}}}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_does_not_check_keys_inside_keyword_values() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r#"{"enum":[{"bogus":1}],"const":{"bogus":1},"default":{"bogus":1},"examples":[{"bogus":1}]}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_skips_string_array_entries_of_dependencies() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","dependencies":{"a":["b"],"c":{"required":["d"]}}}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_rejects_defs_in_draft7() {
        let expected: StrictOutcome = unknown("$defs", "");
        let actual: StrictOutcome = strict_parse(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","$defs":{"a":{}}}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_accepts_defs_in_2019_09() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r#"{"$schema":"https://json-schema.org/draft/2019-09/schema","$defs":{"a":{}}}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_rejects_defs_when_settings_pin_draft7() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        let expected: StrictOutcome = unknown("$defs", "");
        let actual: StrictOutcome =
            strict_outcome(Schema::new_from_str(r#"{"$defs":{"a":{}}}"#, &settings));
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_rejects_dollar_id_in_draft4() {
        let expected: StrictOutcome = unknown("$id", "");
        let actual: StrictOutcome = strict_parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","$id":"http://example.com/x.json"}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_rejects_additional_items_in_2020_12() {
        let expected: StrictOutcome = unknown("additionalItems", "");
        let actual: StrictOutcome = strict_parse(r#"{"additionalItems":false}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_accepts_additional_items_in_2019_09() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r#"{"$schema":"https://json-schema.org/draft/2019-09/schema","additionalItems":false}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_rejects_recursive_keywords_in_2020_12() {
        let expected: StrictOutcome = unknowns(&[("$recursiveAnchor", ""), ("$recursiveRef", "")]);
        let actual: StrictOutcome =
            strict_parse(r##"{"$recursiveAnchor":"node","$recursiveRef":"#"}"##);
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_accepts_recursive_keywords_in_2019_09() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(
            r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"properties":{"a":{"$recursiveRef":"#"}}}"##,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_from_serde_value_reports_nested_unknown_key() {
        let value: serde_json::Value = serde_json::json!({"anyOf": [{"bogus": 1}]});
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: StrictOutcome = unknown("bogus", "/anyOf/0");
        let actual: StrictOutcome = strict_outcome(Schema::new_from_serde_value(&value, &settings));
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_keeps_unknown_keys_everywhere() {
        let expected: serde_json::Value =
            serde_json::json!({"bogus": 1, "properties": {"a": {"type": "string", "bogus": 1}}});
        let parsed: JsonSchema = Schema::try_from(&expected)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let actual: serde_json::Value = serde_json::to_value(&parsed).expect("serialize");
        assert_eq!(expected, actual);
    }

    // --- extensions: every key the model does not hold ---

    /// Parses `json` with default settings and serializes the result back to a `Value`.
    fn round_trip(json: &str) -> serde_json::Value {
        let schema: Schema = Schema::try_from(json).expect("parse");
        serde_json::to_value(&schema).expect("serialize")
    }

    #[test]
    fn extensions_hold_keywords_the_model_does_not() {
        let expected: BTreeMap<String, serde_json::Value> = BTreeMap::from([
            ("if".to_string(), serde_json::json!({"type": "string"})),
            ("not".to_string(), serde_json::json!({"type": "null"})),
            ("x-rust-type".to_string(), serde_json::json!({"crate": "a"})),
        ]);
        let actual: BTreeMap<String, serde_json::Value> = Schema::try_from(
            r#"{"type":"string","not":{"type":"null"},"if":{"type":"string"},"x-rust-type":{"crate":"a"}}"#,
        )
        .expect("parse")
        .into_object().expect("schema object").extensions;
        assert_eq!(expected, actual);
    }

    #[test]
    fn extensions_round_trip_unknown_and_x_keywords() {
        let expected: serde_json::Value = serde_json::json!({
            "type": "object",
            "properties": {"a": {"x-foo": [1, 2], "minLength": 1}},
            "patternProperties": {"^x": {"type": "string"}},
            "not": {"type": "null"},
            "x-bar": null
        });
        let actual: serde_json::Value = round_trip(&expected.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn extensions_serialize_after_fields_in_key_order() {
        let expected: &str = r#"{"type":"string","a":1,"z":2}"#;
        let schema: JsonSchema = Schema::try_from(r#"{"z":2,"type":"string","a":1}"#)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let actual: String = String::try_from(&schema).expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_parse_keeps_known_keywords_in_extensions() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: BTreeMap<String, serde_json::Value> =
            BTreeMap::from([("not".to_string(), serde_json::json!({"type": "null"}))]);
        let actual: BTreeMap<String, serde_json::Value> =
            Schema::new_from_str(r#"{"not":{"type":"null"}}"#, &settings)
                .expect("parse")
                .into_object()
                .expect("schema object")
                .extensions;
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_non_string_id_is_refused() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"id\" value 5 at root: expected a string".to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":5}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_id_stays_in_extensions() {
        let expected: BTreeMap<String, serde_json::Value> =
            BTreeMap::from([("id".to_string(), serde_json::json!("x"))]);
        let actual: BTreeMap<String, serde_json::Value> =
            Schema::try_from(r#"{"$schema":"http://json-schema.org/draft-07/schema#","id":"x"}"#)
                .expect("parse")
                .into_object()
                .expect("schema object")
                .extensions;
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_field_is_an_error() {
        let expected: String =
            "invalid JSON Schema: duplicate field `title` at line 1 column 20".to_string();
        let actual: String = Schema::try_from(r#"{"title":"a","title":"b"}"#)
            .expect_err("duplicate")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_field_after_null_is_an_error() {
        let expected: String =
            "invalid JSON Schema: duplicate field `const` at line 1 column 21".to_string();
        let actual: String = Schema::try_from(r#"{"const":null,"const":"b"}"#)
            .expect_err("duplicate")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_extension_is_an_error() {
        let expected: String =
            "invalid JSON Schema: duplicate field `x-a` at line 1 column 14".to_string();
        let actual: String = Schema::try_from(r#"{"x-a":1,"x-a":2}"#)
            .expect_err("duplicate")
            .to_string();
        assert_eq!(expected, actual);
    }

    // --- type: a set of JSON types ---

    #[test]
    fn parse_type_array_round_trips_in_name_order() {
        let expected: serde_json::Value =
            serde_json::json!({"type": ["integer", "null", "string"]});
        let actual: serde_json::Value = round_trip(r#"{"type":["string","null","integer"]}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_type_null() {
        let expected: Option<TypeSet> = Some(JsonType::Null.into());
        let actual: Option<TypeSet> = Schema::try_from(r#"{"type":"null"}"#)
            .expect("parse")
            .into_object()
            .expect("schema object")
            .type_;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_type_empty_array_is_empty_set() {
        let expected: Option<TypeSet> = Some(TypeSet::empty());
        let actual: Option<TypeSet> = Schema::try_from(r#"{"type":[]}"#)
            .expect("parse")
            .into_object()
            .expect("schema object")
            .type_;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_unknown_type_name_is_an_error() {
        let expected: String = "invalid \"type\" value \"strng\" at root: expected a type name or an array of type names".to_string();
        let actual: String = Schema::try_from(r#"{"type":"strng"}"#)
            .expect_err("unknown type")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_unknown_type_name_in_nested_schema_is_an_error() {
        let expected: String = "invalid \"type\" value [\"any\"] at /properties/a: expected a type name or an array of type names".to_string();
        let actual: String = Schema::try_from(r#"{"properties":{"a":{"type":["any"]}}}"#)
            .expect_err("unknown type")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_unknown_type_name_from_value_is_an_error() {
        let expected: String = "invalid \"type\" value \"strng\" at root: expected a type name or an array of type names".to_string();
        let actual: String = Schema::try_from(&serde_json::json!({"type": "strng"}))
            .expect_err("unknown type")
            .to_string();
        assert_eq!(expected, actual);
    }

    // --- boolean schemas ---

    #[test]
    fn schema_document_true() {
        let expected: Schema = Schema::Bool(true);
        let actual: Schema = Schema::try_from("true").expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_false_from_value() {
        let expected: Schema = Schema::Bool(false);
        let actual: Schema = Schema::try_from(&serde_json::json!(false)).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_false_strict() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: Schema = Schema::Bool(false);
        let actual: Schema = Schema::new_from_str("false", &settings).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_object() {
        let expected: Schema = Schema::from(JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        });
        let actual: Schema = Schema::try_from(r#"{"type":"string"}"#).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_records_forced_spec_version() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        let expected: Option<DialectSettings> = Some(DialectSettings {
            forced_spec_version: Some(SpecVersion::Draft07),
            ..DialectSettings::default()
        });
        let actual: Option<DialectSettings> = Schema::new_from_str("{}", &settings)
            .expect("parse")
            .as_object()
            .expect("object")
            .dialect_settings;
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_false_from_owned_string() {
        let expected: Schema = Schema::Bool(false);
        let actual: Schema = Schema::try_from("false".to_string()).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_true_from_file() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path: std::path::PathBuf = temp_dir.path().join("schema.json");
        std::fs::write(&schema_path, "true").expect("write temp file");
        let f: std::fs::File = std::fs::File::open(&schema_path).expect("open");
        let expected: Schema = Schema::Bool(true);
        let actual: Schema = Schema::try_from(f).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_false_from_path_buf() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path: std::path::PathBuf = temp_dir.path().join("schema.json");
        std::fs::write(&schema_path, "false").expect("write temp file");
        let expected: Schema = Schema::Bool(false);
        let actual: Schema = Schema::try_from(schema_path).expect("parse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_object_of_boolean_schema_is_none() {
        let expected: Option<JsonSchema> = None;
        let actual: Option<JsonSchema> = Schema::Bool(true).into_object();
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_object_of_schema_object_is_the_object() {
        let object: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        };
        let expected: Option<JsonSchema> = Some(object.clone());
        let actual: Option<JsonSchema> = Schema::from(object).into_object();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_document_number_is_an_error() {
        let expected: String = "invalid JSON Schema: invalid type: integer `1`, expected a schema \
                                (an object or a boolean) at line 1 column 1"
            .to_string();
        let actual: String = Schema::try_from("1").expect_err("number").to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_schemas_at_every_position_round_trip() {
        let expected: serde_json::Value = serde_json::json!({
            "$defs": {"t": true, "f": false},
            "definitions": {"t": true},
            "properties": {"a": true, "b": false},
            "additionalProperties": false,
            "items": true,
            "allOf": [true],
            "anyOf": [false, {"type": "string"}],
            "oneOf": [true, false]
        });
        let actual: serde_json::Value = round_trip(&expected.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_property_schema_parses_as_bool() {
        let expected: BTreeMap<String, Schema> = BTreeMap::from([
            ("a".to_string(), Schema::Bool(true)),
            ("b".to_string(), Schema::Bool(false)),
        ]);
        let actual: BTreeMap<String, Schema> =
            Schema::try_from(r#"{"properties":{"a":true,"b":false}}"#)
                .expect("parse")
                .into_object()
                .expect("schema object")
                .properties;
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_items_parses_as_bool() {
        let expected: Option<Schema> = Some(Schema::Bool(false));
        let actual: Option<Schema> = Schema::try_from(r#"{"items":false}"#)
            .expect("parse")
            .into_object()
            .expect("schema object")
            .items;
        assert_eq!(expected, actual);
    }

    #[test]
    fn additional_properties_null_is_refused() {
        let expected: String = "invalid \"additionalProperties\" value null at root: expected a schema (an object or a boolean)".to_string();
        let actual: String = Schema::try_from(r#"{"additionalProperties":null}"#)
            .expect_err("null additionalProperties")
            .to_string();
        assert_eq!(expected, actual);
    }

    /// Every keyword the model holds except `const` and `default` (whose value may be any JSON,
    /// `null` included), with a value of the wrong type other than `null`.
    const WRONG_TYPED_KEYWORDS: [(&str, &str); 31] = [
        ("$schema", "5"),
        ("$id", "5"),
        ("$ref", "5"),
        ("type", "5"),
        ("$defs", "5"),
        ("definitions", "5"),
        ("properties", "[]"),
        ("additionalProperties", "5"),
        ("required", r#""a""#),
        ("title", "5"),
        ("description", "5"),
        ("$comment", "5"),
        ("enum", "5"),
        ("items", "7"),
        ("uniqueItems", r#""yes""#),
        ("minItems", r#""x""#),
        ("maxItems", r#""x""#),
        ("minimum", r#""x""#),
        ("maximum", r#""x""#),
        ("exclusiveMinimum", r#""x""#),
        ("exclusiveMaximum", r#""x""#),
        ("multipleOf", r#""x""#),
        ("minLength", r#""x""#),
        ("maxLength", r#""x""#),
        ("pattern", "5"),
        ("format", "5"),
        ("deprecated", "5"),
        ("examples", "5"),
        ("allOf", "5"),
        ("anyOf", "5"),
        ("oneOf", "5"),
    ];

    /// What a keyword value error says the keyword expects: the text after `: expected `.
    fn expected_shape(error: &str) -> String {
        let (_, expected) = error
            .rsplit_once(": expected ")
            .expect("a keyword value error");
        expected.to_string()
    }

    /// Each document of the [`WRONG_TYPED_KEYWORDS`] tests: the keyword set to `value` at the
    /// root (no `$schema`), and in a `properties` subschema of a document of each draft that
    /// defines the keyword.
    fn documents_with(keyword: &str, value: &str) -> Vec<String> {
        let mut documents: Vec<String> = vec![format!(r#"{{"{keyword}":{value}}}"#)];
        for dialect in [
            "http://json-schema.org/draft-04/schema#",
            "http://json-schema.org/draft-06/schema#",
            "http://json-schema.org/draft-07/schema#",
            "https://json-schema.org/draft/2019-09/schema",
            "https://json-schema.org/draft/2020-12/schema",
        ] {
            let version: SpecVersion = SpecVersion::from_schema_uri(dialect).expect("a draft");
            if Dialect::for_spec_version(version)
                .keyword(keyword)
                .is_some()
            {
                documents.push(format!(
                    r#"{{"$schema":"{dialect}","properties":{{"a":{{"{keyword}":{value}}}}}}}"#
                ));
            }
        }
        documents
    }

    /// The error of each way to parse `document`: from text leniently and strictly, and from a
    /// `serde_json::Value`.
    fn parse_errors(document: &str) -> Vec<String> {
        let strict: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let value: serde_json::Value = serde_json::from_str(document).expect("JSON");
        [
            Schema::new_from_str(document, &JsonSchemaSettings::default()),
            Schema::new_from_str(document, &strict),
            Schema::new_from_serde_value(&value, &JsonSchemaSettings::default()),
        ]
        .into_iter()
        .map(|parsed| parsed.expect_err(document).to_string())
        .collect()
    }

    #[test]
    fn a_keyword_set_to_null_is_refused_like_any_other_wrong_type() {
        for (keyword, wrong) in WRONG_TYPED_KEYWORDS {
            for (null_document, wrong_document) in documents_with(keyword, "null")
                .into_iter()
                .zip(documents_with(keyword, wrong))
            {
                let expected: Vec<String> = parse_errors(&wrong_document)
                    .iter()
                    .map(|error| expected_shape(error))
                    .collect();
                let null_errors: Vec<String> = parse_errors(&null_document);
                let actual: Vec<String> = null_errors
                    .iter()
                    .map(|error| expected_shape(error))
                    .collect();
                assert_eq!(expected, actual, "{null_document}");
                assert!(
                    null_errors
                        .iter()
                        .all(|error| error.contains(" value null at ")),
                    "{null_document}: {null_errors:?}"
                );
            }
        }
    }

    #[test]
    fn a_keyword_set_to_null_is_kept_as_written_when_read_as_a_json_schema() {
        let expected: BTreeMap<String, serde_json::Value> =
            BTreeMap::from([("enum".to_string(), serde_json::Value::Null)]);
        let actual: BTreeMap<String, serde_json::Value> =
            serde_json::from_str::<JsonSchema>(r#"{"enum":null}"#)
                .expect("a model")
                .extensions;
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_4_boolean_bound_set_to_null_is_refused() {
        let document: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","minimum":1,"exclusiveMinimum":null}"#;
        let expected: Vec<String> = vec!["a boolean".to_string(); 3];
        let actual: Vec<String> = parse_errors(document)
            .iter()
            .map(|error| expected_shape(error))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn null_is_kept_where_a_keyword_takes_data() {
        let expected: JsonSchema = JsonSchema {
            const_value: Some(serde_json::Value::Null),
            default_value: Some(serde_json::Value::Null),
            enum_values: Some(vec![serde_json::Value::Null]),
            examples: Some(vec![serde_json::Value::Null]),
            extensions: BTreeMap::from([("x-note".to_string(), serde_json::Value::Null)]),
            ..Default::default()
        };
        let actual: JsonSchema = Schema::try_from(
            r#"{"const":null,"default":null,"enum":[null],"examples":[null],"x-note":null}"#,
        )
        .expect("parse")
        .into_object()
        .expect("schema object");
        assert_eq!(expected, actual);
    }

    #[test]
    fn array_where_schema_expected_names_the_shape() {
        let expected: String = "invalid \"additionalProperties\" value [{}] at root: expected a schema (an object or a boolean)".to_string();
        let actual: String = Schema::try_from(r#"{"additionalProperties":[{}]}"#)
            .expect_err("array additionalProperties")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn tuple_items_are_kept_in_extensions() {
        let expected: JsonSchema = JsonSchema {
            extensions: BTreeMap::from([("items".to_string(), serde_json::json!([{}, true]))]),
            ..Default::default()
        };
        let actual: JsonSchema = Schema::try_from(r#"{"items":[{},true]}"#)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(expected, actual);
    }

    #[test]
    fn tuple_items_round_trip() {
        let expected: String = r#"{"items":[{"type":"string"}]}"#.to_string();
        let actual: String = serde_json::to_string(
            &Schema::try_from(r#"{"items":[{"type":"string"}]}"#).expect("parse"),
        )
        .expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn string_where_schema_expected_names_the_shape() {
        let expected: String = "invalid \"properties\" value {\"a\":\"x\"} at root: expected an object whose values are schemas".to_string();
        let actual: String = Schema::try_from(r#"{"properties":{"a":"x"}}"#)
            .expect_err("string schema")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_schema_deserialize_rejects_boolean() {
        let expected: String = "invalid type: boolean `true`, expected a schema object".to_string();
        let actual: String = serde_json::from_value::<JsonSchema>(serde_json::json!(true))
            .expect_err("boolean")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn subschemas_mut_skips_boolean_schemas() {
        let mut schema: JsonSchema = Schema::try_from(
            r#"{"properties":{"a":true,"b":{"title":"B"}},"items":false,"allOf":[{"title":"C"}]}"#,
        )
        .expect("parse")
        .into_object()
        .expect("schema object");
        let expected: Vec<Option<String>> = vec![Some("B".to_string()), Some("C".to_string())];
        let actual: Vec<Option<String>> = schema
            .subschemas_mut()
            .0
            .into_iter()
            .map(|s| s.title.clone())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn subschemas_gives_every_subschema_object_in_order_with_the_extensions() {
        let schema: JsonSchema = Schema::try_from(
            r#"{"$defs":{"a":{"title":"A"},"t":true},"definitions":{"b":{"title":"B"}},"properties":{"c":{"title":"C"},"f":false},"additionalProperties":{"title":"D"},"items":{"title":"E"},"allOf":[{"title":"F"}],"anyOf":[{"title":"G"}],"oneOf":[{"title":"H"}],"x-k":1}"#,
        )
        .expect("parse")
        .into_object()
        .expect("schema object");
        let expected: (Vec<Option<String>>, Vec<String>) = (
            ["A", "B", "C", "D", "E", "F", "G", "H"]
                .map(|title: &str| Some(title.to_string()))
                .to_vec(),
            vec!["x-k".to_string()],
        );
        let (children, extensions): (Vec<&JsonSchema>, &BTreeMap<String, serde_json::Value>) =
            schema.subschemas();
        let actual: (Vec<Option<String>>, Vec<String>) = (
            children.into_iter().map(|s| s.title.clone()).collect(),
            extensions.keys().cloned().collect(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_or_empty_reads_boolean_as_empty_object() {
        let expected: &JsonSchema = &JsonSchema::default();
        let schema: Schema = Schema::Bool(false);
        let actual: &JsonSchema = schema.object_or_empty();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_field_display_names_root() {
        let expected: &str = "unknown keyword \"bogus\" at root";
        let actual: String = Schema::new_from_str(
            r#"{"bogus":1}"#,
            &JsonSchemaSettings::builder()
                .disallow_unknown_fields(true)
                .build(),
        )
        .expect_err("strict parse fails")
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_field_display_names_path() {
        let expected: &str = "unknown keyword \"bogus\" at /properties/a";
        let actual: String = Schema::new_from_str(
            r#"{"properties":{"a":{"bogus":1}}}"#,
            &JsonSchemaSettings::builder()
                .disallow_unknown_fields(true)
                .build(),
        )
        .expect_err("strict parse fails")
        .to_string();
        assert_eq!(expected, actual);
    }

    /// Parses `json` with default settings, mapping the error to its message.
    fn parse_message(json: &str) -> Result<Schema, String> {
        Schema::try_from(json).map_err(|e| e.to_string())
    }

    #[test]
    fn null_properties_are_refused() {
        let expected: Result<Schema, String> = Err("invalid \"properties\" value null at root: expected an object whose values are schemas".to_string());
        let actual: Result<Schema, String> =
            parse_message(r#"{"type":"object","properties":null}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_length_integer_valued_decimal_parses_as_integer() {
        let expected: Result<Schema, String> = parse_message(r#"{"minLength":2}"#);
        let actual: Result<Schema, String> = parse_message(r#"{"minLength":2.0}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_length_integer_valued_decimal_parses_as_integer() {
        let expected: Result<Schema, String> = parse_message(r#"{"maxLength":2}"#);
        let actual: Result<Schema, String> = parse_message(r#"{"maxLength":2.0}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn min_items_integer_valued_decimal_parses_as_integer() {
        let expected: Result<Schema, String> = parse_message(r#"{"minItems":2}"#);
        let actual: Result<Schema, String> = parse_message(r#"{"minItems":2.0}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn max_items_integer_valued_decimal_parses_as_integer() {
        let expected: Result<Schema, String> = parse_message(r#"{"maxItems":2}"#);
        let actual: Result<Schema, String> = parse_message(r#"{"maxItems":2.0}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_exponent_form_parses_as_integer() {
        let expected: Result<Schema, String> = parse_message(r#"{"minLength":100}"#);
        let actual: Result<Schema, String> = parse_message(r#"{"minLength":1e2}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_negative_zero_parses_as_zero() {
        let expected: Result<Schema, String> = parse_message(r#"{"minLength":0}"#);
        let actual: Result<Schema, String> = parse_message(r#"{"minLength":-0.0}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_accepts_u64_max() {
        let expected: Result<Option<u64>, String> = Ok(Some(u64::MAX));
        let actual: Result<Option<u64>, String> =
            parse_message(r#"{"maxLength":18446744073709551615}"#)
                .map(|s| s.into_object().expect("schema object").max_length);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_integer_valued_decimal_parses_when_strict() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: Result<Option<u64>, String> = Ok(Some(2));
        let actual: Result<Option<u64>, String> =
            Schema::new_from_str(r#"{"minItems":2.0}"#, &settings)
                .map(|s| s.into_object().expect("schema object").min_items)
                .map_err(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_integer_valued_decimal_parses_from_serde_value() {
        let value: serde_json::Value = serde_json::json!({"maxItems": 3.0});
        let expected: Result<Option<u64>, String> = Ok(Some(3));
        let actual: Result<Option<u64>, String> = Schema::try_from(&value)
            .map(|s| s.into_object().expect("schema object").max_items)
            .map_err(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_integer_valued_decimal_serializes_as_integer() {
        let expected: String = r#"{"minLength":2}"#.to_string();
        let actual: String = String::try_from(
            &Schema::try_from(r#"{"minLength":2.0}"#)
                .expect("parse")
                .into_object()
                .expect("schema object"),
        )
        .expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_rejects_fraction() {
        let expected: Result<Schema, String> = Err(
            "invalid \"minLength\" value 2.5 at root: expected a non-negative integer".to_string(),
        );
        let actual: Result<Schema, String> = parse_message(r#"{"minLength":2.5}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_rejects_negative_integer() {
        let expected: Result<Schema, String> = Err(
            "invalid \"minItems\" value -1 at root: expected a non-negative integer".to_string(),
        );
        let actual: Result<Schema, String> = parse_message(r#"{"minItems":-1}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_rejects_negative_decimal() {
        let expected: Result<Schema, String> = Err(
            "invalid \"maxItems\" value -2.0 at root: expected a non-negative integer".to_string(),
        );
        let actual: Result<Schema, String> = parse_message(r#"{"maxItems":-2.0}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_rejects_value_beyond_u64() {
        // The default build holds 2^64 as the nearest `f64`; `arbitrary-precision` as written.
        #[cfg(not(feature = "arbitrary-precision"))]
        let written: &str = "1.8446744073709552e+19";
        #[cfg(feature = "arbitrary-precision")]
        let written: &str = "18446744073709551616";
        let expected: Result<Schema, String> = Err(format!(
            "invalid \"maxLength\" value {written} at root: expected a non-negative integer"
        ));
        let actual: Result<Schema, String> = parse_message(r#"{"maxLength":18446744073709551616}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_rejects_string() {
        let expected: Result<Schema, String> = Err(
            "invalid \"minLength\" value \"2\" at root: expected a non-negative integer"
                .to_string(),
        );
        let actual: Result<Schema, String> = parse_message(r#"{"minLength":"2"}"#);
        assert_eq!(expected, actual);
    }

    const DRAFT4_SCHEMA: &str = "http://json-schema.org/draft-04/schema#";

    /// A parse's outcome: `Ok` on success, or every error as `(keyword, path, value)` for each
    /// [`JsonSchemaParseError::InvalidKeywordValue`], in the order reported. Any other error
    /// panics, failing the test.
    type KeywordValueOutcome = Result<(), Vec<(String, String, String)>>;

    fn keyword_value_outcome(result: Result<Schema, JsonSchemaParseErrors>) -> KeywordValueOutcome {
        match result {
            Ok(_) => Ok(()),
            Err(errors) => Err(errors
                .into_iter()
                .map(|error| match error {
                    JsonSchemaParseError::InvalidKeywordValue {
                        keyword,
                        path,
                        value,
                        ..
                    } => (keyword, path.as_str().to_string(), value.to_string()),
                    other => panic!("expected InvalidKeywordValue, got {other:?}"),
                })
                .collect()),
        }
    }

    fn invalid_value(keyword: &str, path: &str, value: &str) -> KeywordValueOutcome {
        Err(vec![(
            keyword.to_string(),
            path.to_string(),
            value.to_string(),
        )])
    }

    /// `body` (the keys after `$schema`) as a draft-4 document, parsed with `settings`.
    fn parse_draft4(body: &str, settings: &JsonSchemaSettings) -> KeywordValueOutcome {
        let json: String = format!(r#"{{"$schema":"{DRAFT4_SCHEMA}",{body}}}"#);
        keyword_value_outcome(Schema::new_from_str(&json, settings))
    }

    #[test]
    fn draft4_rejects_integer_valued_decimal_count() {
        let expected: KeywordValueOutcome = invalid_value("minLength", "", "2.0");
        let actual: KeywordValueOutcome =
            parse_draft4(r#""minLength":2.0"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_rejects_exponent_count() {
        // The default build holds `2e0` as the `f64` `2.0`; `arbitrary-precision` keeps the
        // text, which `serde_json` writes with a signed exponent.
        #[cfg(not(feature = "arbitrary-precision"))]
        let written: &str = "2.0";
        #[cfg(feature = "arbitrary-precision")]
        let written: &str = "2e+0";
        let expected: KeywordValueOutcome = invalid_value("maxItems", "", written);
        let actual: KeywordValueOutcome =
            parse_draft4(r#""maxItems":2e0"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_rejects_decimal_count_in_nested_schema() {
        let expected: KeywordValueOutcome = invalid_value("maxLength", "/properties/a", "3.0");
        let actual: KeywordValueOutcome = parse_draft4(
            r#""properties":{"a":{"type":"string","maxLength":3.0}}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_rejects_decimal_count_the_model_does_not_hold() {
        let expected: KeywordValueOutcome = invalid_value("minProperties", "", "1.0");
        let actual: KeywordValueOutcome =
            parse_draft4(r#""minProperties":1.0"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_accepts_integer_count() {
        let expected: KeywordValueOutcome = Ok(());
        let actual: KeywordValueOutcome = parse_draft4(
            r#""minLength":2,"maxItems":3,"minProperties":1"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_does_not_check_count_keyword_names_used_as_data() {
        let expected: KeywordValueOutcome = Ok(());
        let actual: KeywordValueOutcome = parse_draft4(
            r#""properties":{"minLength":{"type":"string"}},"enum":[{"minLength":2.0}]"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_rejects_decimal_count_when_strict() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: KeywordValueOutcome = invalid_value("minItems", "", "2.0");
        let actual: KeywordValueOutcome = parse_draft4(r#""minItems":2.0"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_rejects_decimal_count_from_serde_value() {
        let value: serde_json::Value =
            serde_json::json!({"$schema": DRAFT4_SCHEMA, "items": {"minLength": 2.0}});
        let expected: KeywordValueOutcome = invalid_value("minLength", "/items", "2.0");
        let actual: KeywordValueOutcome = keyword_value_outcome(Schema::try_from(&value));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_accepts_decimal_count_with_numeric_integer_override() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .integer_semantics(IntegerSemantics::Numeric)
            .build();
        let expected: KeywordValueOutcome = Ok(());
        let actual: KeywordValueOutcome = parse_draft4(r#""minLength":2.0"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn lexical_integer_override_rejects_decimal_count_in_2020_12() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .integer_semantics(IntegerSemantics::Lexical)
            .build();
        let expected: KeywordValueOutcome = invalid_value("minLength", "", "2.0");
        let actual: KeywordValueOutcome =
            keyword_value_outcome(Schema::new_from_str(r#"{"minLength":2.0}"#, &settings));
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_accepts_integer_valued_decimal_count() {
        let expected: KeywordValueOutcome = Ok(());
        let actual: KeywordValueOutcome = keyword_value_outcome(Schema::try_from(
            r#"{"$schema":"http://json-schema.org/draft-06/schema#","minLength":2.0}"#,
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_prefilter_finds_quoted_name() {
        let expected: bool = true;
        let actual: bool = super::contains_count_key(r#"{"minimum":1,"maxLength":2}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn count_keyword_prefilter_ignores_other_min_max_keys() {
        let expected: bool = false;
        let actual: bool =
            super::contains_count_key(r#"{"minimum":1,"maximum":2,"maxLengthy":3,"x":"min"}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_pass_assumes_escaped_key_may_match_in_draft4() {
        let expected: bool = true;
        let actual: bool = super::needs_value_pass(
            super::RawSchema::Str(r#"{"\u006dinLength":2}"#),
            Dialect::for_spec_version(SpecVersion::Draft04),
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_pass_not_needed_in_2020_12() {
        let expected: bool = false;
        let actual: bool = super::needs_value_pass(
            super::RawSchema::Str(r#"{"id":"x","minLength":2.0,"exclusiveMinimum":true}"#),
            Dialect::default(),
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_pass_not_needed_in_draft4_without_id_or_count_keys() {
        let expected: bool = false;
        let actual: bool = super::needs_value_pass(
            super::RawSchema::Str(r#"{"type":"string","minimum":1}"#),
            Dialect::for_spec_version(SpecVersion::Draft04),
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_rejects_decimal_count_spelled_with_escape() {
        let expected: KeywordValueOutcome = invalid_value("minLength", "", "2.0");
        let actual: KeywordValueOutcome =
            parse_draft4(r#""\u006dinLength":2.0"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_keyword_value_display() {
        let expected: &str = "invalid \"maxLength\" value 3.0 at /properties/a: expected a non-negative integer written without a fraction or exponent";
        let json: String =
            format!(r#"{{"$schema":"{DRAFT4_SCHEMA}","properties":{{"a":{{"maxLength":3.0}}}}}}"#);
        let actual: String = Schema::try_from(json.as_str())
            .expect_err("draft 4 rejects 3.0")
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_strict_accepts_only_known_keys() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"title":"Root"}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_with_schema_uri_preserves_schema() {
        let json = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> =
            Some("https://json-schema.org/draft/2020-12/schema".to_string());
        assert_eq!(expected, parsed.schema);
    }

    #[test]
    fn parse_without_schema_uri_is_none() {
        let json = r#"{"type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(None, parsed.schema);
    }

    #[test]
    fn parse_without_id_is_none() {
        let json = r#"{"type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = None;
        assert_eq!(expected, parsed.id);
    }

    #[test]
    fn parse_with_id_preserves_id() {
        let json = r#"{"$id":"http://example.com/schema","type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = Some("http://example.com/schema".to_string());
        assert_eq!(expected, parsed.id);
    }

    #[test]
    fn round_trip_preserves_id() {
        let json = r#"{"$id":"http://example.com/schema","type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed.id, reparsed.id);
    }

    #[test]
    fn parse_strict_accepts_id_keyword() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"$id":"http://example.com/schema","type":"object","properties":{}}"#;
        let result: Result<Schema, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(
            Some("http://example.com/schema".to_string()),
            parsed.into_object().expect("schema object").id
        );
    }

    #[test]
    fn parse_strict_accepts_schema_keyword() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{}}"#;
        let result: Result<Schema, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(
            Some("https://json-schema.org/draft/2020-12/schema".to_string()),
            parsed.into_object().expect("schema object").schema
        );
    }

    #[test]
    fn round_trip_preserves_schema_uri() {
        let json = r#"{"$schema":"https://json-schema.org/draft/2019-09/schema","type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        assert!(
            serialized.contains("\"$schema\""),
            "serialized output should contain $schema key: {serialized}"
        );
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed.schema, reparsed.schema);
    }

    #[test]
    fn parsed_dialect_follows_schema_uri() {
        let json = r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft07);
        let actual: Dialect = schema.dialect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_dialect_defaults_to_2020_12_when_schema_absent() {
        let json = r#"{"type":"object","properties":{}}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        let actual: Dialect = schema.dialect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parsed_dialect_defaults_to_2020_12_when_schema_unknown_uri() {
        let json =
            r#"{"$schema":"https://unknown.example/schema","type":"object","properties":{}}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
        let actual: Dialect = schema.dialect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_without_dialect_settings_records_none() {
        let json = r#"{"$schema":"http://json-schema.org/draft-07/schema#"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<DialectSettings> = None;
        let actual: Option<DialectSettings> = schema.dialect_settings;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_with_forced_spec_version_uses_it_over_schema_uri() {
        let json = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema"}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        let schema: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Dialect = Dialect::for_spec_version(SpecVersion::Draft07);
        let actual: Dialect = schema.dialect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_with_forced_spec_version_matching_schema_uri_still_records_it() {
        let json = r#"{"$schema":"http://json-schema.org/draft-07/schema#"}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        let schema: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<DialectSettings> = Some(DialectSettings {
            forced_spec_version: Some(SpecVersion::Draft07),
            ..DialectSettings::default()
        });
        let actual: Option<DialectSettings> = schema.dialect_settings;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_with_format_mode_override_records_it() {
        let json = r#"{"type":"string","format":"uuid"}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .format_mode(FormatMode::Assertion)
            .build();
        let schema: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: FormatMode = FormatMode::Assertion;
        let actual: FormatMode = schema.dialect().format_mode;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_with_ref_siblings_override_records_it() {
        let json =
            r##"{"$schema":"http://json-schema.org/draft-07/schema#","$ref":"#/definitions/a"}"##;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .ref_siblings(RefSiblings::Evaluated)
            .build();
        let schema: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: RefSiblings = RefSiblings::Evaluated;
        let actual: RefSiblings = schema.dialect().ref_siblings;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_unknown_schema_uri_rejected_when_strict() {
        let json = r#"{"$schema":"https://example.com/custom-meta","type":"string"}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .build();
        let actual: Result<Schema, JsonSchemaParseErrors> = Schema::new_from_str(json, &settings);
        assert!(matches!(
            actual.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::UnknownSchemaUri { uri }]) if uri == "https://example.com/custom-meta"
        ));
    }

    #[test]
    fn parse_unknown_schema_uri_rejected_when_strict_and_unknown_fields_disallowed() {
        let json = r#"{"$schema":"https://example.com/custom-meta","type":"string"}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .build();
        let actual: Result<Schema, JsonSchemaParseErrors> = Schema::new_from_str(json, &settings);
        assert!(matches!(
            actual.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::UnknownSchemaUri { uri }]) if uri == "https://example.com/custom-meta"
        ));
    }

    // --- Draft 4 names a resource with `id`; its `$id` is an unknown keyword ---

    const DRAFT4_WITH_IDS: &str = r##"{
        "$schema": "http://json-schema.org/draft-04/schema#",
        "id": "http://example.com/root.json",
        "type": "object",
        "properties": {"id": {"type": "string", "id": "#name"}},
        "definitions": {"a": {"id": "#a", "type": "integer"}}
    }"##;

    /// Draft-4 document with schema positions the model does not hold (`items` array form,
    /// `dependencies`), for checking the normalisation walk on a raw [`serde_json::Value`].
    const DRAFT4_RAW: &str = r##"{
        "id": "http://example.com/root.json",
        "properties": {"id": {"type": "string", "id": "#name"}},
        "items": [{"id": "#first", "$id": "#dollar"}],
        "dependencies": {"b": ["c"], "d": {"id": "#d"}}
    }"##;

    /// The identifiers draft 4 reads on the root, on property `id` and on definition `a`.
    fn ids(schema: &JsonSchema) -> Vec<Option<String>> {
        let draft4: Dialect = Dialect::for_spec_version(SpecVersion::Draft04);
        let id = |schema: Option<&Schema>| -> Option<String> {
            schema?.as_object()?.id_in(draft4).map(str::to_string)
        };
        let definition: Option<String> = id(schema.definitions.as_ref().and_then(|d| d.get("a")));
        let property: Option<String> = id(schema.properties.get("id"));
        let root: Option<String> = schema.id_in(draft4).map(str::to_string);
        vec![root, property, definition]
    }

    fn draft4_expected_ids() -> Vec<Option<String>> {
        vec![
            Some("http://example.com/root.json".to_string()),
            Some("#name".to_string()),
            Some("#a".to_string()),
        ]
    }

    #[test]
    fn draft4_id_read_from_str() {
        let expected: Vec<Option<String>> = draft4_expected_ids();
        let schema: JsonSchema = Schema::try_from(DRAFT4_WITH_IDS)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let actual: Vec<Option<String>> = ids(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_read_from_slice() {
        let expected: Vec<Option<String>> = draft4_expected_ids();
        let schema: JsonSchema = Schema::try_from(DRAFT4_WITH_IDS.as_bytes())
            .expect("parse")
            .into_object()
            .expect("schema object");
        let actual: Vec<Option<String>> = ids(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_read_from_serde_value() {
        let expected: Vec<Option<String>> = draft4_expected_ids();
        let value: serde_json::Value = serde_json::from_str(DRAFT4_WITH_IDS).expect("json");
        let schema: JsonSchema = Schema::try_from(&value)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let actual: Vec<Option<String>> = ids(&schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_read_when_strict() {
        let json = r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"http://example.com/s.json","type":"string"}"#;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let schema: JsonSchema = Schema::new_from_str(json, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<&str> = Some("http://example.com/s.json");
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_dollar_id_is_not_the_identifier() {
        let json = r#"{"$schema":"http://json-schema.org/draft-04/schema#","$id":"http://example.com/s.json"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<&str> = None;
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_id_is_the_identifier_beside_a_dollar_id() {
        let json = r#"{"$schema":"http://json-schema.org/draft-04/schema#","$id":"http://example.com/dollar.json","id":"http://example.com/plain.json"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<&str> = Some("http://example.com/plain.json");
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_dollar_id_is_the_identifier_beside_an_id() {
        let json = r#"{"$schema":"http://json-schema.org/draft-06/schema#","$id":"http://example.com/dollar.json","id":"http://example.com/plain.json"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<&str> = Some("http://example.com/dollar.json");
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_ids_round_trip_as_written() {
        let raw: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "$id": "http://example.com/dollar.json",
            "id": "http://example.com/plain.json",
            "definitions": {"a": {"id": "#a"}, "b": {"$id": "#b"}}
        });
        let expected: serde_json::Value = raw.clone();
        let actual: serde_json::Value = reparsed(&raw, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_normalisation_leaves_ids_as_written() {
        let raw: serde_json::Value = serde_json::from_str(DRAFT4_RAW).expect("json");
        let expected: serde_json::Value = raw.clone();
        let actual: serde_json::Value = reparsed(&raw, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    // --- Embedded resources of another draft ---

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";

    /// `value` parsed from its text with `settings`, written back as JSON.
    fn reparsed(value: &serde_json::Value, settings: &JsonSchemaSettings) -> serde_json::Value {
        let schema: Schema =
            Schema::new_from_str(&value.to_string(), settings).expect("parse schema");
        serde_json::to_value(&schema).expect("serialize schema")
    }

    #[test]
    fn embedded_draft4_resource_text_is_normalised_by_draft4_rules() {
        let raw: serde_json::Value = serde_json::json!({"$defs": {"old": {
            "$schema": DRAFT4,
            "$id": "old.json",
            "properties": {"n": {"id": "#n", "minimum": 0, "exclusiveMinimum": true}}
        }}});
        let expected: serde_json::Value = serde_json::json!({"$defs": {"old": {
            "$schema": DRAFT4,
            "$id": "old.json",
            "properties": {"n": {"id": "#n", "exclusiveMinimum": 0}}
        }}});
        let actual: serde_json::Value = reparsed(&raw, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn embedded_draft4_resource_value_is_normalised_by_draft4_rules() {
        let raw: serde_json::Value = serde_json::json!({"items": {
            "$schema": DRAFT4,
            "$id": "old.json",
            "maximum": 9,
            "exclusiveMaximum": true
        }});
        let expected: serde_json::Value = serde_json::json!({"items": {
            "$schema": DRAFT4,
            "$id": "old.json",
            "exclusiveMaximum": 9
        }});
        let schema: Schema = Schema::try_from(&raw).expect("parse schema");
        let actual: serde_json::Value = serde_json::to_value(&schema).expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_schema_with_a_fragment_only_id_is_not_a_resource_of_its_own() {
        let ids: [&str; 3] = ["#a", "#", ""];
        let expected: [bool; 3] = [true; 3];
        let actual: [bool; 3] = ids.map(|id: &str| {
            let raw: serde_json::Value = serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "items": {"$schema": DRAFT4, "$id": id, "minimum": 0, "exclusiveMinimum": true}
            });
            // A fragment-only `$id` opens no resource, so the subschema stays draft 7, where a
            // boolean `exclusiveMinimum` is invalid.
            Schema::try_from(&raw).is_err()
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_schema_without_an_id_is_not_a_resource_of_its_own() {
        let raw: serde_json::Value = serde_json::json!({"items": {
            "$schema": DRAFT4,
            "minimum": 0,
            "exclusiveMinimum": true
        }});
        let actual: bool = Schema::try_from(&raw).is_err();
        // The subschema stays 2020-12, where a boolean `exclusiveMinimum` is invalid.
        let expected: bool = true;
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft7_ref_sibling_ignores_an_embedded_draft4_id() {
        let raw: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"old": {
                "$schema": DRAFT4,
                "$id": "old.json",
                "$ref": "#/definitions/x",
                "properties": {"a": {"id": "#a"}}
            }}
        });
        let expected: serde_json::Value = raw.clone();
        let actual: serde_json::Value = reparsed(&raw, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn forced_draft_ignores_an_embedded_draft4_schema() {
        let raw: serde_json::Value = serde_json::json!({"$defs": {"old": {
            "$schema": DRAFT4,
            "$id": "old.json",
            "properties": {"a": {"id": "#a"}}
        }}});
        let expected: serde_json::Value = raw.clone();
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft202012)
            .build();
        let actual: serde_json::Value = reparsed(&raw, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn embedded_2020_12_resource_in_draft4_keeps_its_ids_as_written() {
        let raw: serde_json::Value = serde_json::json!({
            "$schema": DRAFT4,
            "id": "http://example.com/root.json",
            "definitions": {"new": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "id": "new.json",
                "properties": {"a": {"id": "#a"}}
            }}
        });
        let expected: serde_json::Value = raw.clone();
        let actual: serde_json::Value = reparsed(&raw, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_checks_embedded_draft4_resource_by_draft4_keywords() {
        let expected: StrictOutcome = unknown("$anchor", "/$defs/old/properties/a");
        let actual: StrictOutcome = strict_parse(&format!(
            r##"{{"$defs":{{"old":{{"$schema":"{DRAFT4}","$id":"old.json","properties":{{"a":{{"id":"#a","$anchor":"x"}}}}}}}}}}"##
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_accepts_the_enclosing_id_keyword_at_an_embedded_resource_root() {
        let expected: StrictOutcome = Ok(());
        let actual: StrictOutcome = strict_parse(&format!(
            r#"{{"$schema":"{DRAFT4}","id":"http://example.com/r","definitions":{{"new":{{"$schema":"https://json-schema.org/draft/2020-12/schema","id":"new.json","$anchor":"a"}}}}}}"#
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn embedded_draft4_resource_rejects_a_decimal_count() {
        let expected: KeywordValueOutcome = invalid_value("minLength", "/$defs/old", "2.0");
        let json: String = format!(
            r#"{{"$defs":{{"old":{{"$schema":"{DRAFT4}","$id":"old.json","minLength":2.0}}}}}}"#
        );
        let actual: KeywordValueOutcome =
            keyword_value_outcome(Schema::new_from_str(&json, &JsonSchemaSettings::default()));
        assert_eq!(expected, actual);
    }

    /// The embedded resource's `$schema` names draft 4 without its empty fragment, as the
    /// draft-4 URI and as the legacy one.
    #[test]
    fn embedded_draft4_resource_without_empty_fragment_rejects_a_decimal_count() {
        let uris: [&str; 2] = [
            "http://json-schema.org/draft-04/schema",
            "http://json-schema.org/schema",
        ];
        let expected: Vec<KeywordValueOutcome> =
            vec![invalid_value("minLength", "/$defs/old", "2.0"); 2];
        let actual: Vec<KeywordValueOutcome> = uris
            .iter()
            .map(|uri| {
                let json: String = format!(
                    r#"{{"$defs":{{"old":{{"$schema":"{uri}","$id":"old.json","minLength":2.0}}}}}}"#
                );
                keyword_value_outcome(Schema::new_from_str(&json, &JsonSchemaSettings::default()))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_metaschema_uri_with_escaped_slashes_is_detected() {
        let expected: bool = true;
        let actual: bool = super::may_name_draft4_metaschema(
            br#"{"$schema":"http:\/\/json-schema.org\/draft-04\/schema#"}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn legacy_draft4_metaschema_uri_is_detected() {
        let expected: bool = true;
        let actual: bool =
            super::may_name_draft4_metaschema(br#"{"$schema":"http://json-schema.org/schema#"}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn legacy_draft4_metaschema_uri_without_empty_fragment_is_detected() {
        let expected: bool = true;
        let actual: bool =
            super::may_name_draft4_metaschema(br#"{"$schema":"http://json-schema.org/schema"}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn escaped_legacy_draft4_metaschema_uri_without_empty_fragment_is_detected() {
        let expected: bool = true;
        let actual: bool =
            super::may_name_draft4_metaschema(br#"{"$schema":"http:\/\/json-schema.org\/schema"}"#);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_metaschema_uri_is_not_draft4() {
        let expected: bool = false;
        let actual: bool = super::may_name_draft4_metaschema(
            br#"{"$schema":"http://json-schema.org/draft-06/schema#"}"#,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_escaped_id_key_read() {
        let json = r#"{"$schema":"http://json-schema.org/draft-04/schema#","\u0069d":"http://example.com/e.json"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<&str> = Some("http://example.com/e.json");
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn pinned_draft4_reads_id_without_schema_uri() {
        let json = r#"{"id":"http://example.com/p.json"}"#;
        let schema: JsonSchema = Schema::new_from_str(
            json,
            &JsonSchemaSettings::builder()
                .forced_spec_version(SpecVersion::Draft04)
                .build(),
        )
        .expect("parse")
        .into_object()
        .expect("schema object");
        let expected: Option<&str> = Some("http://example.com/p.json");
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_id_is_not_the_identifier() {
        let json = r#"{"$schema":"http://json-schema.org/draft-06/schema#","id":"http://example.com/x.json"}"#;
        let schema: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<&str> = None;
        let actual: Option<&str> = schema.id_in(schema.dialect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft6_id_rejected_when_strict() {
        let json = r#"{"$schema":"http://json-schema.org/draft-06/schema#","id":"http://example.com/x.json"}"#;
        let expected: StrictOutcome = unknown("id", "");
        let actual: StrictOutcome = strict_parse(json);
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_dollar_comment_preserved() {
        let json = r#"{"type":"object","properties":{},"$comment":"Created by John Doe"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<String> = Some("Created by John Doe".to_string());
        assert_eq!(expected, parsed.comment);
    }

    #[test]
    fn parse_without_comment_is_none() {
        let json = r#"{"type":"object","properties":{}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        assert_eq!(None, parsed.comment);
    }

    #[test]
    fn round_trip_preserves_dollar_comment() {
        let json = r#"{"type":"object","properties":{"country":{"type":"string","$comment":"TODO: add enum"}},"$comment":"Root schema"}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let serialized: String = (&parsed).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(serialized.as_str())
            .expect("parse again")
            .into_object()
            .expect("schema object");
        assert_eq!(parsed.comment, reparsed.comment);
        let country_schema: &JsonSchema = reparsed
            .properties
            .get("country")
            .and_then(Schema::as_object)
            .expect("country");
        assert_eq!(Some("TODO: add enum".to_string()), country_schema.comment);
    }

    #[test]
    fn parse_strict_accepts_dollar_comment() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{"a":{"type":"string"}},"$comment":"Note"}"#;
        let result: Result<Schema, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(
            Some("Note".to_string()),
            parsed.into_object().expect("schema object").comment
        );
    }

    #[test]
    fn deserialize_schema_with_enum() {
        let json = r#"{"type":"object","properties":{"status":{"enum":["open","closed"]}}}"#;
        let parsed: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let status_schema: &JsonSchema = parsed
            .properties
            .get("status")
            .and_then(Schema::as_object)
            .expect("status property");
        let expected_enum: Vec<serde_json::Value> = vec![
            serde_json::Value::String("open".to_string()),
            serde_json::Value::String("closed".to_string()),
        ];
        let actual: Option<&Vec<serde_json::Value>> = status_schema.enum_values.as_ref();
        assert_eq!(Some(&expected_enum), actual);
    }

    #[test]
    fn parse_strict_accepts_enum_key() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{"x":{"enum":["a","b"]}}}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_const_string() {
        let json = r#"{"const":"only"}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: Option<serde_json::Value> =
            Some(serde_json::Value::String("only".to_string()));
        let actual: Option<&serde_json::Value> = schema.const_value.as_ref();
        assert_eq!(expected.as_ref(), actual);
    }

    #[test]
    fn parse_const_number() {
        let json = r#"{"const":42}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: Option<serde_json::Value> = Some(serde_json::Value::Number(42_i64.into()));
        let actual: Option<&serde_json::Value> = schema.const_value.as_ref();
        assert_eq!(expected.as_ref(), actual);
    }

    #[test]
    fn parse_const_round_trip() {
        let schema: JsonSchema = JsonSchema {
            const_value: Some(serde_json::Value::String("x".to_string())),
            ..Default::default()
        };
        let json: String = serde_json::to_string(&schema).expect("serialize");
        let parsed: JsonSchema = serde_json::from_str(&json).expect("parse");
        assert_eq!(schema.const_value, parsed.const_value);
    }

    #[test]
    fn parse_strict_accepts_const_key() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{"x":{"const":"fixed"}}}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_default_string_has_value() {
        let json = r#"{"type":"string","default":"foo"}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: Option<serde_json::Value> =
            Some(serde_json::Value::String("foo".to_string()));
        let actual: Option<serde_json::Value> = schema.default_value.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_default_string_round_trip() {
        let json = r#"{"type":"string","default":"foo"}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let serialized: String = serde_json::to_string(&schema).expect("serialize");
        let round_trip: JsonSchema = serde_json::from_str(&serialized).expect("round-trip");
        let expected: Option<serde_json::Value> = schema.default_value.clone();
        let actual: Option<serde_json::Value> = round_trip.default_value.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_default_number_has_value() {
        let json = r#"{"type":"integer","default":42}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: Option<serde_json::Value> = Some(serde_json::Value::Number(42_i64.into()));
        let actual: Option<serde_json::Value> = schema.default_value.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_default_number_round_trip() {
        let json = r#"{"type":"integer","default":42}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let serialized: String = serde_json::to_string(&schema).expect("serialize");
        let round_trip: JsonSchema = serde_json::from_str(&serialized).expect("round-trip");
        let expected: Option<serde_json::Value> = schema.default_value.clone();
        let actual: Option<serde_json::Value> = round_trip.default_value.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_default_null_is_some_null() {
        let json = r#"{"type":"string","default":null}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: Option<serde_json::Value> = Some(serde_json::Value::Null);
        let actual: Option<serde_json::Value> = schema.default_value.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_default_absent_is_none() {
        let json = r#"{"type":"string"}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: Option<serde_json::Value> = None;
        let actual: Option<serde_json::Value> = schema.default_value.clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_default_null_round_trips_through_model_and_value() {
        let json = r#"{"type":["null","string"],"default":null}"#;
        let schema: JsonSchema = serde_json::from_str(json).expect("parse");
        let expected: serde_json::Value =
            serde_json::json!({"type": ["null", "string"], "default": null});
        let actual: serde_json::Value = serde_json::to_value(&schema).expect("serialize");
        assert_eq!(expected, actual);
        let round_trip: JsonSchema = serde_json::from_value(actual).expect("round-trip");
        assert_eq!(schema, round_trip);
    }

    #[test]
    fn parse_default_null_twice_is_duplicate() {
        let json = r#"{"default":null,"default":null}"#;
        let result: Result<JsonSchema, _> = serde_json::from_str(json);
        let actual: bool = result
            .expect_err("duplicate")
            .to_string()
            .contains("duplicate field `default`");
        assert!(actual);
    }

    #[test]
    fn parse_default_null_kept_in_every_draft() {
        for dialect in [
            "http://json-schema.org/draft-04/schema#",
            "http://json-schema.org/draft-06/schema#",
            "http://json-schema.org/draft-07/schema#",
            "https://json-schema.org/draft/2019-09/schema",
            "https://json-schema.org/draft/2020-12/schema",
        ] {
            let json: String = format!(
                r#"{{"$schema":"{dialect}","properties":{{"z":{{"type":["string","null"],"default":null}}}}}}"#
            );
            let schema: JsonSchema = Schema::try_from(json.as_str())
                .expect("parse")
                .into_object()
                .expect("schema object");
            let expected: Option<&serde_json::Value> = Some(&serde_json::Value::Null);
            let actual: Option<&serde_json::Value> = schema
                .properties
                .get("z")
                .and_then(Schema::as_object)
                .and_then(|z| z.default_value.as_ref());
            assert_eq!(expected, actual, "{dialect}");
        }
    }

    #[test]
    fn parse_strict_accepts_default_key() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"object","properties":{"a":{"type":"string","default":"x"}}}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        let expected: bool = true;
        let actual: bool = result.is_ok();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_object_two_properties_with_default() {
        let one_str: JsonSchema = Schema::try_from(
            r#"{"type":"object","properties":{"name":{"type":"string","default":"foo"}}}"#,
        )
        .expect("parse one string default")
        .into_object()
        .expect("schema object");
        let expected: Option<&serde_json::Value> = Some(&serde_json::json!("foo"));
        let actual: Option<&serde_json::Value> = one_str
            .properties
            .get("name")
            .and_then(Schema::as_object)
            .unwrap()
            .default_value
            .as_ref();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_strict_accepts_items_key() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"array","items":{"type":"string"}}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_strict_accepts_unique_items_key() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"array","items":{"type":"string"},"uniqueItems":true}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_min_items_max_items() {
        let json = r#"{"type":"array","items":{"type":"string"},"minItems":2,"maxItems":5}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected_min: Option<u64> = Some(2);
        let expected_max: Option<u64> = Some(5);
        assert_eq!(expected_min, actual.min_items);
        assert_eq!(expected_max, actual.max_items);
    }

    #[test]
    fn parse_strict_accepts_min_items_max_items() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":10}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn deserialize_integer_with_minimum_and_maximum() {
        let json = r#"{"type":"integer","minimum":0,"maximum":255}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: (Option<serde_json::Number>, Option<serde_json::Number>) =
            (Some(0_u64.into()), Some(255_u64.into()));
        assert_eq!(expected, (actual.minimum, actual.maximum));
    }

    #[test]
    fn deserialize_integer_with_minimum_only() {
        let json = r#"{"type":"integer","minimum":-100}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: (Option<serde_json::Number>, Option<serde_json::Number>) =
            (Some((-100_i64).into()), None);
        assert_eq!(expected, (actual.minimum, actual.maximum));
    }

    #[test]
    fn deserialize_number_with_minimum_and_maximum_float() {
        let json = r#"{"type":"number","minimum":0.5,"maximum":100.5}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: (Option<serde_json::Number>, Option<serde_json::Number>) = (
            serde_json::Number::from_f64(0.5),
            serde_json::Number::from_f64(100.5),
        );
        assert_eq!(expected, (actual.minimum, actual.maximum));
    }

    #[test]
    fn deserialize_integer_with_maximum_only() {
        let json = r#"{"type":"integer","maximum":100}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: (Option<serde_json::Number>, Option<serde_json::Number>) =
            (None, Some(100_u64.into()));
        assert_eq!(expected, (actual.minimum, actual.maximum));
    }

    #[test]
    fn deserialize_number_with_maximum_only() {
        let json = r#"{"type":"number","maximum":99.5}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: (Option<serde_json::Number>, Option<serde_json::Number>) =
            (None, serde_json::Number::from_f64(99.5));
        assert_eq!(expected, (actual.minimum, actual.maximum));
    }

    #[test]
    fn parse_strict_accepts_minimum_and_maximum() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"integer","minimum":0,"maximum":255}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    // --- Numbers are held exactly ---

    /// Parses `json` with `settings` and serializes the model back to compact JSON.
    fn reserialize(json: &str, settings: &JsonSchemaSettings) -> String {
        let schema: JsonSchema = Schema::new_from_str(json, settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        String::try_from(&schema).expect("serialize")
    }

    #[test]
    fn numeric_keywords_round_trip_exactly() {
        let json = r#"{"type":"integer","minimum":9007199254740993,"maximum":18446744073709551615,"exclusiveMinimum":-9223372036854775808,"exclusiveMaximum":1.5,"multipleOf":0.0001}"#;
        let expected: &str = json;
        let actual: String = reserialize(json, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_strict_accepts_exclusive_bounds_and_multiple_of_keys() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json =
            r#"{"type":"number","exclusiveMinimum":0,"exclusiveMaximum":10,"multipleOf":0.5}"#;
        let expected: &str = json;
        let actual: String = reserialize(json, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn const_null_is_present() {
        let actual: JsonSchema = Schema::try_from(r#"{"const":null}"#)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: Option<serde_json::Value> = Some(serde_json::Value::Null);
        assert_eq!(expected, actual.const_value);
    }

    #[test]
    fn const_null_is_present_when_strict() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: &str = r#"{"const":null}"#;
        let actual: String = reserialize(r#"{"const":null}"#, &settings);
        assert_eq!(expected, actual);
    }

    /// The message of each error of parsing `json` with `settings`.
    fn error_messages(json: &str, settings: &JsonSchemaSettings) -> Result<(), Vec<String>> {
        Schema::new_from_str(json, settings)
            .map(|_| ())
            .map_err(|errors| errors.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn draft4_takes_any_value_for_keywords_it_does_not_define() {
        let documents: [&str; 4] = [
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","deprecated":"x"}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","examples":"x"}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","$comment":5}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","$id":5}"#,
        ];
        let actual: Vec<Result<(), Vec<String>>> = documents
            .iter()
            .map(|json| error_messages(json, &JsonSchemaSettings::default()))
            .collect();
        let expected: Vec<Result<(), Vec<String>>> = vec![Ok(()); 4];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_wrong_value_names_its_keyword_and_path() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"minLength\" value \"x\" at /properties/a/not: expected a non-negative integer"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"properties":{"a":{"not":{"minLength":"x"}}}}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_wrong_container_entry_keeps_the_whole_value_as_written() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"type\" value [\"string\",\"null\",\"string\",5,\"x\"] at root: expected a type name or an array of type names"
                .to_string(),
            "invalid \"allOf\" value [{},true,5,{\"type\":\"x\"}] at /items: expected an array of schemas"
                .to_string(),
            "invalid \"required\" value [\"a\",\"b\",5,\"c\"] at /items: expected an array of strings"
                .to_string(),
            "invalid \"type\" value \"x\" at /items/allOf/3: expected a type name or an array of type names"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"type":["string","null","string",5,"x"],"items":{"allOf":[{},true,5,{"type":"x"}],"required":["a","b",5,"c"]}}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_embedded_draft4_resource_reads_its_boolean_bound() {
        let json: &str = r#"{"$defs":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://example.com/a","minimum":1,"exclusiveMinimum":true}}}"#;
        let schema: JsonSchema = Schema::new_from_str(json, &JsonSchemaSettings::default())
            .expect("parse schema")
            .into_object()
            .expect("schema object");
        let embedded: &Schema = schema
            .defs
            .as_ref()
            .and_then(|defs| defs.get("a"))
            .expect("embedded resource");
        let actual: Option<(Option<serde_json::Number>, Option<serde_json::Number>)> = embedded
            .as_object()
            .map(|a| (a.minimum.clone(), a.exclusive_minimum.clone()));
        let expected: Option<(Option<serde_json::Number>, Option<serde_json::Number>)> =
            Some((None, Some(serde_json::Number::from(1))));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_metaschema_leaves_vocabulary_keywords_to_compile() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"$schema":"https://example.com/meta","title":5}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_is_rejected() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"multipleOf\" value 0 at root: expected a number strictly greater than 0"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> =
            error_messages(r#"{"multipleOf":0}"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_negative_is_rejected() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"multipleOf\" value -1.5 at root: expected a number strictly greater than 0"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> =
            error_messages(r#"{"multipleOf":-1.5}"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_is_rejected_when_strict() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"multipleOf\" value 0 at root: expected a number strictly greater than 0"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(r#"{"multipleOf":0}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_is_rejected_in_draft4() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"multipleOf\" value 0 at root: expected a number strictly greater than 0"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","multipleOf":0}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_small_positive_is_accepted() {
        let expected: &str = r#"{"multipleOf":1e-8}"#;
        let actual: String = reserialize(r#"{"multipleOf":1e-8}"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    // --- Draft-4 boolean exclusiveMinimum / exclusiveMaximum become numeric bounds ---

    const DRAFT4_BOUNDS: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","properties":{"a":{"minimum":1.1,"exclusiveMinimum":true,"maximum":3,"exclusiveMaximum":false},"b":{"maximum":3,"exclusiveMaximum":true},"c":{"exclusiveMinimum":true},"d":{"minimum":0,"exclusiveMinimum":5}}}"#;

    const DRAFT4_BOUNDS_NORMALIZED: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","properties":{"a":{"maximum":3,"exclusiveMinimum":1.1},"b":{"exclusiveMaximum":3},"c":{},"d":{"minimum":0,"exclusiveMinimum":5}}}"#;

    #[test]
    fn draft4_boolean_exclusive_bounds_normalized_from_str() {
        let expected: &str = DRAFT4_BOUNDS_NORMALIZED;
        let actual: String = reserialize(DRAFT4_BOUNDS, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_boolean_exclusive_bounds_normalized_from_slice() {
        let schema: JsonSchema = Schema::try_from(DRAFT4_BOUNDS.as_bytes())
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: &str = DRAFT4_BOUNDS_NORMALIZED;
        let actual: String = String::try_from(&schema).expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_boolean_exclusive_bounds_normalized_from_serde_value() {
        let value: serde_json::Value = serde_json::from_str(DRAFT4_BOUNDS).expect("json");
        let schema: JsonSchema = Schema::try_from(&value)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: &str = DRAFT4_BOUNDS_NORMALIZED;
        let actual: String = String::try_from(&schema).expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_boolean_exclusive_bounds_normalized_when_strict() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","properties":{"a":{"maximum":3,"exclusiveMinimum":1.1},"b":{"exclusiveMaximum":3},"d":{"minimum":0,"exclusiveMinimum":5}}}"#;
        let actual: String = reserialize(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","properties":{"a":{"minimum":1.1,"exclusiveMinimum":true,"maximum":3,"exclusiveMaximum":false},"b":{"maximum":3,"exclusiveMaximum":true},"d":{"minimum":0,"exclusiveMinimum":5}}}"#,
            &settings,
        );
        assert_eq!(expected, actual);
    }

    /// The error messages of strictly parsing `json`, or `Ok`.
    fn strict_errors(json: &str) -> Result<(), Vec<String>> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        Schema::new_from_str(json, &settings)
            .map(|_| ())
            .map_err(|errors| errors.into_iter().map(|e| e.to_string()).collect())
    }

    /// Draft 4 requires `minimum` beside a boolean `exclusiveMinimum` (and `maximum` beside
    /// `exclusiveMaximum`), true or false: strict parsing rejects a lone modifier, at any depth
    /// and in an embedded draft-4 resource, and accepts it beside its bound.
    #[test]
    fn strict_parse_rejects_draft4_boolean_exclusive_bound_without_its_bound() {
        let cases: [&str; 7] = [
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","exclusiveMinimum":true}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","exclusiveMaximum":false}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":{"maximum":3,"exclusiveMinimum":true,"exclusiveMaximum":true}}}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","minimum":1,"exclusiveMinimum":true,"maximum":3,"exclusiveMaximum":false}"#,
            r#"{"$schema":"http://json-schema.org/draft-06/schema#","exclusiveMinimum":1}"#,
            r#"{"$defs":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://example.com/a","exclusiveMaximum":true}}}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","definitions":{"a":{"$schema":"http://json-schema.org/draft-06/schema#","id":"https://example.com/a","exclusiveMaximum":2}}}"#,
        ];
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Err(vec![
                r#"invalid "exclusiveMinimum" value true at root: expected a boolean beside "minimum""#
                    .to_string(),
            ]),
            Err(vec![
                r#"invalid "exclusiveMaximum" value false at root: expected a boolean beside "maximum""#
                    .to_string(),
            ]),
            Err(vec![
                r#"invalid "exclusiveMinimum" value true at /properties/a: expected a boolean beside "minimum""#
                    .to_string(),
            ]),
            Ok(()),
            Ok(()),
            Err(vec![
                r#"invalid "exclusiveMaximum" value true at /$defs/a: expected a boolean beside "maximum""#
                    .to_string(),
            ]),
            Ok(()),
        ];
        let actual: Vec<Result<(), Vec<String>>> =
            cases.iter().map(|json| strict_errors(json)).collect();
        assert_eq!(expected, actual);
    }

    /// Lenient parsing drops a draft-4 boolean modifier without its bound: alone it changes
    /// nothing, and the validator and codegen both ignore it.
    #[test]
    fn lenient_parse_drops_draft4_boolean_exclusive_bound_without_its_bound() {
        let expected: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","maximum":3}"#;
        let actual: String = reserialize(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","exclusiveMinimum":true,"maximum":3,"exclusiveMaximum":false}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    /// Every draft-4 subschema position the model keeps as a raw value (`not`,
    /// `additionalItems`, `patternProperties`, `dependencies`) parses directly in lenient mode;
    /// its boolean bounds are normalised all the same, from text and from a `Value`; draft 3's are
    /// written as booleans, the only form it has.
    #[test]
    fn lenient_parse_normalizes_draft4_boolean_bounds_in_raw_subschemas() {
        let body: &str = r#""additionalProperties":{"minimum":100,"exclusiveMinimum":true},"additionalItems":{"maximum":5,"exclusiveMaximum":true},"patternProperties":{"^a":{"minimum":1,"exclusiveMinimum":false}},"dependencies":{"b":{"maximum":2,"exclusiveMaximum":true},"c":["d"]}"#;
        let expected: Vec<(String, String)> = [
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","additionalProperties":{"exclusiveMinimum":100},"additionalItems":{"exclusiveMaximum":5},"dependencies":{"b":{"exclusiveMaximum":2},"c":["d"]},"patternProperties":{"^a":{"minimum":1}}}"#,
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","additionalProperties":{"minimum":100,"exclusiveMinimum":true},"additionalItems":{"exclusiveMaximum":true,"maximum":5},"dependencies":{"b":{"exclusiveMaximum":true,"maximum":2},"c":["d"]},"patternProperties":{"^a":{"exclusiveMinimum":false,"minimum":1}}}"#,
        ]
        .map(|normalized: &str| (normalized.to_string(), normalized.to_string()))
        .to_vec();
        let actual: Vec<(String, String)> = [
            "http://json-schema.org/draft-04/schema#",
            "http://json-schema.org/draft-03/schema#",
        ]
        .iter()
        .map(|uri: &&str| {
            let json: String = format!(r#"{{"$schema":"{uri}",{body}}}"#);
            let value: serde_json::Value = serde_json::from_str(&json).expect("json");
            let from_value: JsonSchema = Schema::try_from(&value)
                .expect("parse")
                .into_object()
                .expect("schema object");
            (
                reserialize(&json, &JsonSchemaSettings::default()),
                String::try_from(&from_value).expect("serialize"),
            )
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// A raw subschema nested in a typed one (`properties` → `not`) is normalised too.
    #[test]
    fn lenient_parse_normalizes_draft4_boolean_bounds_under_typed_then_raw_subschema() {
        let expected: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":{"not":{"exclusiveMaximum":3}}}}"#;
        let actual: String = reserialize(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":{"not":{"maximum":3,"exclusiveMaximum":true}}}}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-3 document's own forms are rewritten whether it is parsed from text or from a
    /// borrowed `Value` (which is copied only then).
    #[test]
    fn draft3_forms_are_normalised_from_text_and_from_value() {
        let json: &str = r#"{"$schema":"http://json-schema.org/draft-03/schema#","properties":{"a":{"type":["any"],"required":true,"divisibleBy":2}}}"#;
        let expected: (String, String) = (
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","properties":{"a":{"required":true,"divisibleBy":2}}}"#.to_string(),
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","properties":{"a":{"required":true,"divisibleBy":2}}}"#.to_string(),
        );
        let value: serde_json::Value = serde_json::from_str(json).expect("json");
        let from_value: JsonSchema = Schema::try_from(&value)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let actual: (String, String) = (
            reserialize(json, &JsonSchemaSettings::default()),
            String::try_from(&from_value).expect("serialize"),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-3 resource embedded in a draft-7 document gets draft 3's forms; the draft-7 root
    /// keeps its own reading of `required`.
    #[test]
    fn embedded_draft3_resource_is_normalised() {
        let expected: &str = r#"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"d":{"$schema":"http://json-schema.org/draft-03/schema#","$id":"http://example.com/d","properties":{"a":{"required":true}}}},"required":["x"]}"#;
        let actual: String = reserialize(
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","required":["x"],"definitions":{"d":{"$id":"http://example.com/d","$schema":"http://json-schema.org/draft-03/schema#","properties":{"a":{"type":"any","required":true}}}}}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    /// A draft-3 keyword value of no draft-3 shape is left as written and reported.
    #[test]
    fn draft3_keyword_of_wrong_shape_is_reported() {
        let expected: Vec<String> = vec![
            r#"invalid "disallow" value 2 at root: expected a type name, or an array of distinct type names and schemas (put a schema in an array)"#.to_string(),
            r#"invalid "required" value 1 at /properties/a: expected a boolean: put "required": true in the property's own schema (an array of names is draft 4's form, which `lenient_draft3_keywords` accepts)"#.to_string(),
        ];
        let actual: Vec<String> = Schema::new_from_str(
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","disallow":2,"properties":{"a":{"required":1}}}"#,
            &JsonSchemaSettings::default(),
        )
        .expect_err("rejected")
        .into_iter()
        .map(|e| e.to_string())
        .collect();
        assert_eq!(expected, actual);
    }

    /// Draft 4's boolean bounds hang on [`ExclusiveBounds`], not on its lexical counts: with
    /// `IntegerSemantics::Numeric` set, a boolean bound under `not` is still normalised.
    #[test]
    fn lenient_parse_normalizes_draft4_boolean_bounds_under_not_with_numeric_integers() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .integer_semantics(IntegerSemantics::Numeric)
            .build();
        let expected: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","not":{"exclusiveMinimum":100}}"#;
        let actual: String = reserialize(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","not":{"minimum":100,"exclusiveMinimum":true}}"#,
            &settings,
        );
        assert_eq!(expected, actual);
    }

    /// The `ExclusiveBounds::BooleanModifier` setting normalises a 2020-12 document's raw
    /// subschemas too (`not`, `if` / `then` / `else`, `contains`, `propertyNames`,
    /// `dependentSchemas`, `prefixItems`, `unevaluatedItems`, `unevaluatedProperties`,
    /// `contentSchema`).
    #[test]
    fn exclusive_bounds_setting_normalizes_raw_subschemas_in_2020_12() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .exclusive_bounds(ExclusiveBounds::BooleanModifier)
            .build();
        let bound: &str = r#"{"minimum":1,"exclusiveMinimum":true}"#;
        let expected: &str = r#"{"contains":{"exclusiveMinimum":1},"contentSchema":{"exclusiveMinimum":1},"dependentSchemas":{"a":{"exclusiveMinimum":1}},"else":{"exclusiveMinimum":1},"if":{"exclusiveMinimum":1},"not":{"exclusiveMinimum":1},"prefixItems":[{"exclusiveMinimum":1}],"propertyNames":{"exclusiveMinimum":1},"then":{"exclusiveMinimum":1},"unevaluatedItems":{"exclusiveMinimum":1},"unevaluatedProperties":{"exclusiveMinimum":1}}"#;
        let actual: String = reserialize(
            &format!(
                r#"{{"not":{bound},"if":{bound},"then":{bound},"else":{bound},"contains":{bound},"propertyNames":{bound},"dependentSchemas":{{"a":{bound}}},"prefixItems":[{bound}],"unevaluatedItems":{bound},"unevaluatedProperties":{bound},"contentSchema":{bound}}}"#
            ),
            &settings,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn exclusive_bounds_setting_normalizes_boolean_form_in_2020_12() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .exclusive_bounds(ExclusiveBounds::BooleanModifier)
            .build();
        let expected: &str = r#"{"exclusiveMinimum":1}"#;
        let actual: String = reserialize(r#"{"minimum":1,"exclusiveMinimum":true}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn boolean_exclusive_minimum_is_rejected_in_2020_12() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"exclusiveMinimum\" value true at root: expected a number".to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"minimum":1,"exclusiveMinimum":true}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_invalid_value_beside_an_exclusive_bound_names_its_keyword() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"minLength\" value \"x\" at root: expected a non-negative integer"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            "{\"exclusiveMinimum\":1,\n\"minLength\":\"x\"}",
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft4_exclusive_flag_beside_a_wrong_bound_names_the_bound() {
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Err(vec![
                "invalid \"minimum\" value \"x\" at /not: expected a number".to_string(),
            ]),
            Err(vec![
                "invalid \"maximum\" value \"x\" at root: expected a number".to_string(),
            ]),
        ];
        let actual: Vec<Result<(), Vec<String>>> = [
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","not":{"minimum":"x","exclusiveMinimum":true}}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","maximum":"x","exclusiveMaximum":false}"#,
        ]
        .iter()
        .map(|json| error_messages(json, &JsonSchemaSettings::default()))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_refuses_boolean_schemas_outside_additional_properties() {
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Err(vec![
                "invalid \"not\" value true at root: expected a schema (an object); boolean schemas came in draft 6: set JsonSchemaSettings::lenient_booleans to read true as {} and false as {\"not\": {}}".to_string(),
            ]),
            Err(vec![
                "invalid \"properties\" value {\"a\":true} at root: expected an object whose values are schemas (objects); boolean schemas came in draft 6: set JsonSchemaSettings::lenient_booleans to read true as {} and false as {\"not\": {}}"
                    .to_string(),
            ]),
            Err(vec![
                "invalid \"allOf\" value [{},false] at /properties/a: expected an array of schemas (objects); boolean schemas came in draft 6: set JsonSchemaSettings::lenient_booleans to read true as {} and false as {\"not\": {}}"
                    .to_string(),
            ]),
            Ok(()),
            Ok(()),
        ];
        let actual: Vec<Result<(), Vec<String>>> = [
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","not":true}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":true}}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","properties":{"a":{"allOf":[{},false]}}}"#,
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","additionalProperties":false,"additionalItems":true}"#,
            r#"{"$schema":"http://json-schema.org/draft-06/schema#","not":true,"properties":{"a":true}}"#,
        ]
        .iter()
        .map(|json| error_messages(json, &JsonSchemaSettings::default()))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_booleans_reads_draft4_boolean_subschemas_as_objects() {
        let settings: JsonSchemaSettings =
            JsonSchemaSettings::builder().lenient_booleans(true).build();
        let schema: Schema = Schema::new_from_serde_value(
            &serde_json::json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "properties": {"a": true, "b": {"allOf": [{}, false]}},
                "not": false
            }),
            &settings,
        )
        .expect("lenient parse");
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "properties": {"a": {}, "b": {"allOf": [{}, {"not": {}}]}},
            "not": {"not": {}}
        });
        let actual: serde_json::Value = serde_json::to_value(&schema).expect("serialize");
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_booleans_records_the_setting_on_the_root() {
        let settings: JsonSchemaSettings =
            JsonSchemaSettings::builder().lenient_booleans(true).build();
        let schema: JsonSchema = Schema::new_from_serde_value(
            &serde_json::json!({"$schema": "http://json-schema.org/draft-04/schema#", "not": true}),
            &settings,
        )
        .expect("lenient parse")
        .into_object()
        .expect("schema object");
        let expected: Option<bool> = Some(true);
        let actual: Option<bool> = schema.dialect_settings.map(|d| d.lenient_booleans);
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft4_boolean_subschema_reports_boolean_subschema_diagnostic() {
        let errors: JsonSchemaParseErrors = Schema::new_from_serde_value(
            &serde_json::json!({"$schema": "http://json-schema.org/draft-04/schema#", "not": true}),
            &JsonSchemaSettings::default(),
        )
        .expect_err("draft 4 refuses it");
        let expected: Vec<&str> = vec!["JSRS01026"];
        let actual: Vec<&str> = errors
            .iter()
            .map(|e| crate::diagnostics::HasDiagnostic::diagnostic(e).code)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_wrong_value_deep_in_a_typed_tree_is_found() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "invalid \"minLength\" value \"x\" at /properties/b/items/allOf/1: expected a non-negative integer"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = error_messages(
            r#"{"properties":{"a":{"type":"string"},"b":{"items":{"allOf":[{"type":"string"},{"minLength":"x"}]}},"c":{}}}"#,
            &JsonSchemaSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unknown_metaschema_leaves_definitions_and_format_unchecked() {
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Ok(()),
            Ok(()),
            Err(vec![
                "invalid \"definitions\" value 5 at root: expected an object whose values are schemas"
                    .to_string(),
            ]),
            Err(vec![
                "invalid \"format\" value 5 at root: expected a string".to_string(),
            ]),
            Err(vec![
                "invalid \"format\" value 5 at root: expected a string".to_string(),
            ]),
        ];
        let actual: Vec<Result<(), Vec<String>>> = [
            r#"{"$schema":"https://x/meta","definitions":5}"#,
            r#"{"$schema":"https://x/meta","format":5}"#,
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":5}"#,
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","format":5}"#,
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","format":5}"#,
        ]
        .iter()
        .map(|json| error_messages(json, &JsonSchemaSettings::default()))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_strict_accepts_format_key() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let json = r#"{"type":"string","format":"uuid"}"#;
        let result: Result<_, _> = Schema::new_from_str(json, &settings);
        assert!(result.is_ok());
    }

    #[test]
    fn parse_schema_from_serde_value_lenient_success() {
        let value: serde_json::Value =
            serde_json::json!({"type": "object", "properties": {"a": {"type": "string"}}});
        let actual: JsonSchema = Schema::try_from(&value)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema =
            Schema::try_from(r#"{"type":"object","properties":{"a":{"type":"string"}}}"#)
                .expect("reference parse")
                .into_object()
                .expect("schema object");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_schema_from_serde_value_strict_success() {
        let value: serde_json::Value =
            serde_json::json!({"type": "object", "properties": {}, "title": "Root"});
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let actual: JsonSchema = Schema::new_from_serde_value(&value, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = Schema::new_from_str(
            r#"{"type":"object","properties":{},"title":"Root"}"#,
            &settings,
        )
        .expect("reference parse")
        .into_object()
        .expect("schema object");
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_schema_from_serde_value_strict_rejects_unknown_key() {
        let value: serde_json::Value =
            serde_json::json!({"type": "object", "properties": {}, "unknown": 42});
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: StrictOutcome = unknown("unknown", "");
        let actual: StrictOutcome = strict_outcome(Schema::new_from_serde_value(&value, &settings));
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_schema_from_serde_value_invalid_type() {
        let value: serde_json::Value = serde_json::json!("not an object");
        let result: Result<Schema, JsonSchemaParseErrors> = Schema::try_from(&value);
        let actual_is_err: bool = result.is_err();
        assert!(actual_is_err, "string value should fail to parse as schema");
    }

    #[test]
    fn parse_schema_from_serde_value_round_trip_with_new_from_str() {
        let json = r#"{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}"#;
        let from_str: JsonSchema = Schema::try_from(json)
            .expect("parse from str")
            .into_object()
            .expect("schema object");
        let serialized: String = (&from_str).try_into().expect("serialize");
        let value: serde_json::Value = serde_json::from_str(&serialized).expect("str to value");
        let from_value: JsonSchema = Schema::try_from(&value)
            .expect("parse from value")
            .into_object()
            .expect("schema object");
        assert_eq!(from_str, from_value);
    }

    #[test]
    fn parse_schema_from_reader_success() {
        let bytes: &[u8] = r#"{"type":"object","properties":{}}"#.as_bytes();
        let reader: std::io::Cursor<&[u8]> = std::io::Cursor::new(bytes);
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let actual: JsonSchema = Schema::new_from_reader(reader, &settings)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Object.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn parse_schema_from_reader_invalid_json() {
        let reader: std::io::Cursor<&[u8]> = std::io::Cursor::new(b"not json");
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let result: Result<Schema, JsonSchemaParseErrors> =
            Schema::new_from_reader(reader, &settings);
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Serde(_)])
        ));
    }

    struct FailingReader;

    impl io::Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("test"))
        }
    }

    #[test]
    fn parse_schema_from_reader_io_error() {
        let reader: FailingReader = FailingReader;
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let result: Result<Schema, JsonSchemaParseErrors> =
            Schema::new_from_reader(reader, &settings);
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Io(_)])
        ));
    }

    #[test]
    fn parse_schema_from_path_success() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path = temp_dir.path().join("schema.json");
        let schema_json = r#"{"type":"array","items":{"type":"string"}}"#;
        std::fs::write(&schema_path, schema_json).expect("write temp file");
        let actual: JsonSchema = Schema::try_from(schema_path.as_path())
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected_type: Option<TypeSet> = Some(JsonType::Array.into());
        assert_eq!(expected_type, actual.type_);
    }

    #[test]
    fn parse_schema_from_path_file_not_found() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let missing_path = temp_dir.path().join("nonexistent.json");
        let result: Result<Schema, JsonSchemaParseErrors> =
            Schema::try_from(missing_path.as_path());
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Io(_)])
        ));
    }

    #[test]
    fn parse_schema_from_path_invalid_json() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let schema_path = temp_dir.path().join("bad.json");
        std::fs::write(&schema_path, "not json").expect("write temp file");
        let result: Result<Schema, JsonSchemaParseErrors> = Schema::try_from(schema_path.as_path());
        assert!(matches!(
            result.as_ref().map_err(|errors| &errors[..]),
            Err([JsonSchemaParseError::Serde(_)])
        ));
    }

    #[test]
    fn parse_defs_present() {
        let json = r#"{"$defs":{"Foo":{"type":"string"}}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let mut expected_defs: BTreeMap<String, Schema> = BTreeMap::new();
        expected_defs.insert(
            "Foo".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
        );
        let expected: JsonSchema = JsonSchema {
            defs: Some(expected_defs),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_defs_empty_object() {
        let json = r#"{"$defs":{}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            defs: Some(BTreeMap::new()),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_defs_absent_is_none() {
        let json = r#"{"type":"object","properties":{}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::new(),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_definitions_present() {
        let json = r#"{"definitions":{"Bar":{"type":"integer"}}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let mut expected_definitions: BTreeMap<String, Schema> = BTreeMap::new();
        expected_definitions.insert(
            "Bar".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::Integer.into()),
                ..Default::default()
            }),
        );
        let expected: JsonSchema = JsonSchema {
            definitions: Some(expected_definitions),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_definitions_empty_object() {
        let json = r#"{"definitions":{}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            definitions: Some(BTreeMap::new()),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_definitions_absent_is_none() {
        let json = r#"{"type":"object","properties":{}}"#;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::new(),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_with_defs_and_definitions() {
        let mut defs: BTreeMap<String, Schema> = BTreeMap::new();
        defs.insert(
            "Foo".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::String.into()),
                ..Default::default()
            }),
        );
        let mut definitions: BTreeMap<String, Schema> = BTreeMap::new();
        definitions.insert(
            "Bar".to_string(),
            Schema::from(JsonSchema {
                type_: Some(JsonType::Integer.into()),
                ..Default::default()
            }),
        );
        let schema: JsonSchema = JsonSchema {
            defs: Some(defs),
            definitions: Some(definitions),
            ..Default::default()
        };
        let json: String = (&schema).try_into().expect("serialize");
        let reparsed: JsonSchema = Schema::try_from(json.as_str())
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = schema;
        let actual: JsonSchema = reparsed;
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_ref_only_schema_stores_ref_string() {
        let json = r##"{"$ref":"#/$defs/Foo"}"##;
        let actual: JsonSchema = Schema::try_from(json)
            .expect("parse")
            .into_object()
            .expect("schema object");
        let expected: JsonSchema = JsonSchema {
            ref_: Some("#/$defs/Foo".to_string()),
            ..Default::default()
        };
        assert_eq!(expected, actual);
    }
}

#[cfg(test)]
mod metaschema_check_tests {
    use super::Schema;
    use crate::json_schema::{JsonSchemaSettings, MetaschemaCheck, SpecVersion};

    /// Parses `json` under `settings`: `Ok`, or every error's message.
    fn parse(json: &str, settings: &JsonSchemaSettings) -> Result<(), Vec<String>> {
        Schema::new_from_str(json, settings)
            .map(|_| ())
            .map_err(|errors| errors.into_iter().map(|e| e.to_string()).collect())
    }

    fn validating() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .build()
    }

    #[test]
    fn metaschema_check_is_skipped_by_default() {
        let expected: MetaschemaCheck = MetaschemaCheck::Skip;
        let actual: MetaschemaCheck = JsonSchemaSettings::default().metaschema_check;
        assert_eq!(expected, actual);
    }

    #[test]
    fn skip_accepts_a_schema_its_metaschema_forbids() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> =
            parse(r#"{"required":["a","a"]}"#, &JsonSchemaSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_accepts_a_conforming_schema() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse(
            r#"{"type":"object","properties":{"a":{"type":"string","minLength":1}},"required":["a"]}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_accepts_a_boolean_schema() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse("true", &validating());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_rejects_duplicate_required_names() {
        let expected: Result<(), Vec<String>> = Err(vec![
            r#"does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(r#"{"required":["a","a"]}"#, &validating());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_lists_every_failure() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /properties/b/minLength: value -1 is below minimum 0"
                .to_string(),
            r#"does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"required":["a","a"],"properties":{"b":{"minLength":-1}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_a_borrowed_value() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /minLength: value -1 is below minimum 0"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> =
            Schema::new_from_serde_value(&serde_json::json!({"minLength": -1}), &validating())
                .map(|_| ())
                .map_err(|errors| errors.into_iter().map(|e| e.to_string()).collect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_draft4_boolean_bounds_as_written() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","minimum":1,"exclusiveMinimum":true}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uses_the_documents_draft() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /required: array has 0 item(s), minimum is 1"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","required":[]}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_rejects_a_draft4_boolean_exclusive_bound_without_its_bound() {
        let expected: bool = true;
        let actual: bool = parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","exclusiveMinimum":true}"#,
            &validating(),
        )
        .is_err();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uses_the_default_draft_without_schema() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .default_spec_version(SpecVersion::Draft04)
            .build();
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /required: array has 0 item(s), minimum is 1"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(r#"{"required":[]}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_uses_the_forced_draft() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .forced_spec_version(SpecVersion::Draft04)
            .build();
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /required: array has 0 item(s), minimum is 1"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","required":[]}"#,
            &settings,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_skips_an_unrecognised_schema_uri() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"https://example.com/custom","required":["a","a"]}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_a_draft3_schema_as_written_whatever_the_lenient_settings() {
        let both: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .lenient_draft3_keywords(true)
            .lenient_booleans(true)
            .build();
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Ok(()),
            Err(vec![
                "does not conform to its metaschema: /required: expected boolean, got array"
                    .to_string(),
            ]),
            Err(vec![
                r#"does not conform to its metaschema: root: missing property "minimum", required when "exclusiveMinimum" is present"#
                    .to_string(),
                "does not conform to its metaschema: /exclusiveMinimum: expected boolean, got number"
                    .to_string(),
            ]),
            Err(vec![
                "does not conform to its metaschema: /required: expected boolean, got string"
                    .to_string(),
            ]),
        ];
        let actual: Vec<Result<(), Vec<String>>> = [
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","allOf":[{"type":"string"}],"multipleOf":2}"#,
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","required":["a"]}"#,
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","exclusiveMinimum":1}"#,
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","required":"true"}"#,
        ]
        .into_iter()
        .map(|schema: &str| parse(schema, &both))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_a_draft3_schema() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /title: expected string, got number".to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"http://json-schema.org/draft-03/schema#","title":1,"properties":{"a":{"required":true}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_a_schema_of_drafts_0_to_2() {
        let expected: Vec<Result<(), Vec<String>>> = vec![
            Err(vec![
                "does not conform to its metaschema: /title: expected string, got number"
                    .to_string(),
            ]);
            3
        ];
        let actual: Vec<Result<(), Vec<String>>> = ["00", "01", "02"]
            .iter()
            .map(|draft| {
                parse(
                    &format!(
                        r#"{{"$schema":"http://json-schema.org/draft-{draft}/schema#","title":1,"properties":{{"a":{{"optional":true,"requires":"b"}}}}}}"#
                    ),
                    &validating(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_reports_unknown_keys_alongside_metaschema_failures() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .disallow_unknown_fields(true)
            .build();
        let expected: Result<(), Vec<String>> = Err(vec![
            r#"unknown keyword "colour" at root"#.to_string(),
            r#"does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> =
            parse(r#"{"colour":"blue","required":["a","a"]}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_drops_the_count_check_failure_the_metaschema_repeats() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /minLength: expected integer, got number"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","minLength":2.0}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    // --- Embedded resources of another draft ---

    #[test]
    fn validate_checks_an_embedded_draft4_resource_under_defs_against_draft4() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://e.com/d.json","minimum":5,"exclusiveMinimum":true}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_an_embedded_draft7_resource_under_properties_against_draft7() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse(
            r#"{"properties":{"p":{"$schema":"http://json-schema.org/draft-07/schema#","$id":"https://e.com/p.json","items":[{"type":"string"}]}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_an_embedded_2020_12_resource_in_a_draft4_root_against_2020_12() {
        let expected: Result<(), Vec<String>> = Ok(());
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","definitions":{"d":{"$schema":"https://json-schema.org/draft/2020-12/schema","id":"https://e.com/d.json","exclusiveMinimum":5}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_reports_an_embedded_resources_failure_at_its_place_in_the_document() {
        let expected: Result<(), Vec<String>> = Err(vec![
            r#"does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
                .to_string(),
            "does not conform to its metaschema: /$defs/d/required: array has 0 item(s), minimum is 1"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"required":["a","a"],"$defs":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://e.com/d.json","required":[]}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_nested_resources_each_against_its_own_draft() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /definitions/a/$defs/b/required: array has 0 item(s), minimum is 1"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","definitions":{"a":{"$schema":"https://json-schema.org/draft/2020-12/schema","id":"https://e.com/a.json","exclusiveMinimum":5,"$defs":{"b":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://e.com/b.json","minimum":1,"exclusiveMinimum":true,"required":[]}}}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_an_embedded_resource_of_an_unrecognised_root() {
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /$defs/d/required: array has 0 item(s), minimum is 1"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"https://example.com/custom","required":["a","a"],"$defs":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://e.com/d.json","required":[]}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_an_embedded_draft3_resource_against_draft3() {
        let expected: Result<(), Vec<String>> = Err(vec![
            r#"does not conform to its metaschema: /required: array has duplicate items (value: "a")"#
                .to_string(),
            "does not conform to its metaschema: /$defs/d/properties/b/required: expected boolean, got array"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"required":["a","a"],"$defs":{"d":{"$schema":"http://json-schema.org/draft-03/schema#","$id":"https://e.com/d.json","properties":{"a":{"required":true},"b":{"required":["c"]}}}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_schema_beside_a_draft4_id_in_2020_12_against_2020_12() {
        // 2020-12 reads `$id`, so a draft-4 `id` opens no resource in it.
        let expected: Result<(), Vec<String>> = Err(vec![
            "does not conform to its metaschema: /$defs/d/exclusiveMinimum: expected number, got boolean"
                .to_string(),
        ]);
        let actual: Result<(), Vec<String>> = parse(
            r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://e.com/d.json","minimum":5,"exclusiveMinimum":true}}}"#,
            &validating(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_schema_without_an_id_against_the_enclosing_draft() {
        let expected: bool = true;
        let actual: bool = parse(
            r#"{"$defs":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","minimum":5,"exclusiveMinimum":true}}}"#,
            &validating(),
        )
        .is_err();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_schema_beside_a_fragment_only_id_against_the_enclosing_draft() {
        let expected: bool = true;
        let actual: bool = parse(
            r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"#x","minimum":5,"exclusiveMinimum":true}}}"##,
            &validating(),
        )
        .is_err();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_an_id_ignored_beside_a_draft7_ref_against_the_enclosing_draft() {
        let expected: bool = true;
        let actual: bool = parse(
            r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"n":{},"d":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://e.com/d.json","$ref":"#/definitions/n","minimum":5,"exclusiveMinimum":true}}}"##,
            &validating(),
        )
        .is_err();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_checks_an_embedded_resource_against_the_forced_draft() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .forced_spec_version(SpecVersion::Draft202012)
            .build();
        let expected: bool = true;
        let actual: bool = parse(
            r#"{"$defs":{"d":{"$schema":"http://json-schema.org/draft-04/schema#","$id":"https://e.com/d.json","minimum":5,"exclusiveMinimum":true}}}"#,
            &settings,
        )
        .is_err();
        assert_eq!(expected, actual);
    }
}

#[cfg(test)]
mod repeated_key_tests {
    use super::{Schema, schema_value_from_slice, schema_value_from_str};
    use crate::json_schema::{InputFormat, JsonSchemaSettings, MetaschemaCheck};
    use serde_json::{Value, json};

    /// Every read a schema text can take: into the model, or through a `Value`.
    fn every_settings() -> [JsonSchemaSettings; 3] {
        [
            JsonSchemaSettings::default(),
            JsonSchemaSettings::builder()
                .disallow_unknown_fields(true)
                .build(),
            JsonSchemaSettings::builder()
                .metaschema_check(MetaschemaCheck::Validate)
                .build(),
        ]
    }

    /// The message each entry point refuses `json` with; `None` where it is read.
    fn refusals(json: &str) -> Vec<Option<String>> {
        let mut refusals: Vec<Option<String>> = Vec::new();
        for settings in every_settings() {
            refusals.push(
                Schema::new_from_str(json, &settings)
                    .err()
                    .map(|e| e.to_string()),
            );
            refusals.push(
                Schema::new_from_slice(json.as_bytes(), &settings)
                    .err()
                    .map(|e| e.to_string()),
            );
        }
        let values: [serde_json::Result<Value>; 2] = [
            schema_value_from_str(json),
            schema_value_from_slice(json.as_bytes()),
        ];
        refusals.extend(values.map(|read| read.err().map(|e| format!("invalid JSON Schema: {e}"))));
        refusals
    }

    /// Asserts every entry point refuses each document, naming `key` at the end of its second
    /// occurrence, `column` of line 1.
    fn assert_refused(cases: &[(&str, &str, usize)]) {
        for (json, key, column) in cases {
            let expected: Vec<Option<String>> = vec![
                Some(format!(
                    "invalid JSON Schema: duplicate field `{key}` at line 1 column {column}"
                ));
                8
            ];
            let actual: Vec<Option<String>> = refusals(json);
            assert_eq!(expected, actual, "{json}");
        }
    }

    #[test]
    fn keyword_given_twice_is_refused() {
        assert_refused(&[
            (r#"{"type":"string","type":"number"}"#, "type", 23),
            (r#"{"not":{},"not":{}}"#, "not", 15),
            (r#"{"x-a":1,"x-a":2}"#, "x-a", 14),
            (r#"{"items":{"title":"a","title":"b"}}"#, "title", 29),
            (
                r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"a","id":"b"}"#,
                "id",
                66,
            ),
        ]);
    }

    #[test]
    fn name_given_twice_in_a_map_is_refused() {
        assert_refused(&[
            (r#"{"properties":{"a":{},"a":{}}}"#, "a", 25),
            (r#"{"definitions":{"a":{},"a":{}}}"#, "a", 26),
            (r#"{"$defs":{"a":{},"a":{}}}"#, "a", 20),
            (r#"{"patternProperties":{"a":{},"a":{}}}"#, "a", 32),
            (r#"{"dependentSchemas":{"a":{},"a":{}}}"#, "a", 31),
            (r#"{"dependentRequired":{"a":[],"a":[]}}"#, "a", 32),
            (r#"{"allOf":[{"properties":{"a":{},"a":{}}}]}"#, "a", 35),
            (r#"{"not":{"properties":{"a":{},"a":{}}}}"#, "a", 32),
        ]);
    }

    /// `5` is no schema, so the map is kept as written from there on.
    #[test]
    fn name_given_twice_in_a_map_with_a_value_that_is_not_a_schema_is_refused() {
        assert_refused(&[
            (r#"{"properties":{"a":{},"b":5,"a":{}}}"#, "a", 31),
            (r#"{"properties":{"a":5,"a":{}}}"#, "a", 24),
            (r#"{"properties":{"a":{},"a":5}}"#, "a", 25),
            (r#"{"properties":{"a":5,"b":{},"b":5}}"#, "b", 31),
        ]);
    }

    #[test]
    fn key_given_twice_in_data_is_refused() {
        assert_refused(&[
            (r#"{"x-a":{"k":1,"k":1}}"#, "k", 17),
            (r#"{"x-a":[{"b":{"k":1,"k":2}}]}"#, "k", 23),
            (r#"{"enum":[{"k":1,"k":2}]}"#, "k", 19),
            (r#"{"const":{"k":1,"k":2}}"#, "k", 19),
            (r#"{"default":{"k":1,"k":2}}"#, "k", 21),
            (r#"{"examples":[{"k":1,"k":2}]}"#, "k", 23),
        ]);
    }

    #[test]
    fn keys_that_differ_only_in_their_escapes_are_the_same_key() {
        assert_refused(&[
            (r#"{"type":"string","\u0074ype":"number"}"#, "type", 28),
            (r#"{"properties":{"a":{},"\u0061":{}}}"#, "a", 30),
            (r#"{"x-a":{"\/":1,"/":2}}"#, "/", 18),
        ]);
    }

    #[test]
    fn repeated_key_names_its_line() {
        let expected: Vec<Option<String>> =
            vec![
                Some("invalid JSON Schema: duplicate field `a` at line 4 column 7".to_string());
                8
            ];
        let actual: Vec<Option<String>> =
            refusals("{\n  \"properties\": {\n    \"a\": {},\n    \"a\": {}\n  }\n}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn whitespace_after_the_key_does_not_move_the_position() {
        for (json, line, column) in [
            (r#"{"x-a":1,"x-a"   : 2}"#, 1, 14),
            ("{\"x-a\": 1,\n \"x-a\"\n: 2}", 2, 6),
            ("{\"x-a\": 1,\r\n\"x-a\"\t\r\n\r\n : 2}", 2, 5),
            ("{\"$defs\":{\"é\":{},\"é\" \n :{}}}", 1, 22),
            ("{\"default\":[{\"k\":1,\n\n\"k\"\n\n:1}]}", 3, 3),
        ] {
            let actual: Vec<Option<String>> = refusals(json);
            let suffix: String = format!(" at line {line} column {column}");
            let expected: Vec<bool> = vec![true; 8];
            let actual: Vec<bool> = actual
                .iter()
                .map(|refusal| refusal.as_ref().is_some_and(|text| text.ends_with(&suffix)))
                .collect();
            assert_eq!(expected, actual, "{json:?}");
        }
    }

    #[test]
    fn name_given_twice_in_an_openapi_document_is_refused() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .build();
        let expected: Option<String> =
            Some("invalid JSON Schema: duplicate field `A` at line 1 column 62".to_string());
        let actual: Option<String> = Schema::new_from_str(
            r#"{"openapi":"3.1.0","components":{"schemas":{"A":{"type":1},"A":{}}}}"#,
            &settings,
        )
        .err()
        .map(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    /// The same name in two objects, names that differ in case, and equal array items.
    #[test]
    fn document_whose_objects_have_distinct_keys_is_read() {
        let json: &str = r#"{"type":"object","properties":{"type":{"type":"string"},"Type":{"default":{"type":1}}},"enum":[{"k":1},{"k":1}]}"#;
        let expected: Vec<Option<String>> = vec![None; 8];
        let actual: Vec<Option<String>> = refusals(json);
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_value_is_the_value_serde_json_reads() {
        let json: &str =
            r#"{"a":[null,true,-1,18446744073709551615,1.5e300,"\u00e9",{}],"b":{"c":[]}}"#;
        let expected: Value = serde_json::from_str(json).expect("JSON");
        let actual: Value = schema_value_from_str(json).expect("JSON");
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_value_skips_one_byte_order_mark() {
        let expected: [Option<Value>; 3] = [Some(json!({})), Some(json!({})), None];
        let actual: [Option<Value>; 3] = [
            schema_value_from_str("\u{FEFF}{}").ok(),
            schema_value_from_slice(b"\xEF\xBB\xBF{}").ok(),
            schema_value_from_str("\u{FEFF}\u{FEFF}{}").ok(),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_value_refuses_text_after_the_document() {
        let expected: Option<String> = Some("trailing characters at line 1 column 4".to_string());
        let actual: Option<String> = schema_value_from_str("{} 1").err().map(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    /// The deepest nesting is `serde_json`'s own.
    #[test]
    fn schema_value_nests_as_deep_as_serde_json_reads() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let expected: Vec<Option<String>> = [127, 128]
            .map(|depth| {
                serde_json::from_str::<Value>(&nested(depth))
                    .err()
                    .map(|e| e.to_string())
            })
            .to_vec();
        let actual: Vec<Option<String>> = [127, 128]
            .map(|depth| {
                schema_value_from_str(&nested(depth))
                    .err()
                    .map(|e| e.to_string())
            })
            .to_vec();
        assert_eq!(expected, actual);
    }
}

#[cfg(test)]
mod byte_order_mark_tests {
    use super::Schema;
    use crate::json_schema::{JsonSchemaParseErrors, JsonSchemaSettings, MetaschemaCheck};

    const BOM: &str = "\u{FEFF}";

    /// Documents that take each parse path: the direct model parse, a boolean schema, the
    /// draft-4 retry through a `Value` (boolean `exclusiveMinimum`), the draft-4 `id` value
    /// pass, and both ref forms.
    const DOCUMENTS: [&str; 6] = [
        r#"{"type":"string","minLength":2}"#,
        "true",
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","minimum":1,"exclusiveMinimum":true}"#,
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"http://example.com/a","minItems":2}"#,
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"a":{"type":"integer"}},"$ref":"#/definitions/a"}"##,
        r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"http://example.com/b","$defs":{"a":{"$id":"c","$anchor":"x","type":"integer"}},"$ref":"#/$defs/a"}"##,
    ];

    /// Lenient (the default), strict, and the metaschema check: each reads the text its own way.
    fn every_settings() -> [JsonSchemaSettings; 3] {
        [
            JsonSchemaSettings::default(),
            JsonSchemaSettings::builder()
                .disallow_unknown_fields(true)
                .build(),
            JsonSchemaSettings::builder()
                .metaschema_check(MetaschemaCheck::Validate)
                .build(),
        ]
    }

    /// Every error's message, for comparing results.
    fn messages(result: Result<Schema, JsonSchemaParseErrors>) -> Result<Schema, Vec<String>> {
        result.map_err(|errors| errors.into_iter().map(|e| e.to_string()).collect())
    }

    /// Parses `text` with every text entry point under `settings`: `new_from_str`,
    /// `new_from_slice`, `new_from_reader` and `new_from_path`.
    fn parse_every_way(
        text: &str,
        settings: &JsonSchemaSettings,
    ) -> [Result<Schema, Vec<String>>; 4] {
        let dir: tempfile::TempDir = tempfile::tempdir().expect("temp dir");
        let path: std::path::PathBuf = dir.path().join("schema.json");
        std::fs::write(&path, text).expect("write");
        [
            messages(Schema::new_from_str(text, settings)),
            messages(Schema::new_from_slice(text.as_bytes(), settings)),
            messages(Schema::new_from_reader(text.as_bytes(), settings)),
            messages(Schema::new_from_path(&path, settings)),
        ]
    }

    #[test]
    fn leading_bom_parses_like_the_document_without_it() {
        for settings in every_settings() {
            for document in DOCUMENTS {
                let expected: Result<Schema, Vec<String>> =
                    messages(Schema::new_from_str(document, &settings));
                assert!(expected.is_ok(), "{document}: {expected:?}");
                for actual in parse_every_way(&format!("{BOM}{document}"), &settings) {
                    assert_eq!(expected, actual, "{document}");
                }
            }
        }
    }

    #[test]
    fn leading_bom_keeps_the_errors_of_the_document_without_it() {
        let strict: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let validating: JsonSchemaSettings = JsonSchemaSettings::builder()
            .metaschema_check(MetaschemaCheck::Validate)
            .build();
        let cases: [(&str, &JsonSchemaSettings); 3] = [
            ("{", &JsonSchemaSettings::default()),
            (r#"{"typo":1}"#, &strict),
            (r#"{"required":["a","a"]}"#, &validating),
        ];
        for (document, settings) in cases {
            let expected: Result<Schema, Vec<String>> =
                messages(Schema::new_from_str(document, settings));
            assert!(expected.is_err(), "{document}");
            for actual in parse_every_way(&format!("{BOM}{document}"), settings) {
                assert_eq!(expected, actual, "{document}");
            }
        }
    }

    #[test]
    fn bom_alone_is_not_a_document() {
        let expected: Result<Schema, Vec<String>> = Err(vec![
            "invalid JSON Schema: EOF while parsing a value at line 1 column 0".to_string(),
        ]);
        for actual in parse_every_way(BOM, &JsonSchemaSettings::default()) {
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn only_one_leading_bom_is_skipped() {
        let expected: Result<Schema, Vec<String>> = Err(vec![
            "invalid JSON Schema: expected value at line 1 column 1".to_string(),
        ]);
        for actual in parse_every_way(&format!("{BOM}{BOM}true"), &JsonSchemaSettings::default()) {
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn bom_after_whitespace_is_not_skipped() {
        let expected: Result<Schema, Vec<String>> = Err(vec![
            "invalid JSON Schema: expected value at line 1 column 2".to_string(),
        ]);
        for actual in parse_every_way(&format!(" {BOM}true"), &JsonSchemaSettings::default()) {
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn bom_inside_a_string_is_kept() {
        let schema: Schema = Schema::new_from_str(
            &format!(r#"{BOM}{{"const":"{BOM}a"}}"#),
            &JsonSchemaSettings::default(),
        )
        .expect("parse");
        let expected: Option<serde_json::Value> = Some(serde_json::json!("\u{FEFF}a"));
        let actual: Option<serde_json::Value> = schema
            .as_object()
            .and_then(|object| object.const_value.clone());
        assert_eq!(expected, actual);
    }

    #[test]
    fn truncated_bom_bytes_are_not_skipped() {
        let expected: bool = true;
        let actual: bool =
            Schema::new_from_slice(b"\xEF\xBBtrue", &JsonSchemaSettings::default()).is_err();
        assert_eq!(expected, actual);
    }
}

#[cfg(test)]
mod openapi_input_tests {
    use super::Schema;
    use crate::json_schema::{
        InputFormat, IntegerSemantics, JsonSchemaParseError, JsonSchemaSettings, NullableRef,
        OpenApiError, OperationSchemas, SpecVersion,
    };
    use crate::validator::validate;
    use serde_json::{Value, json};

    const PETSTORE_30: &str = r##"{"openapi":"3.0.3","components":{"schemas":{"Pet":{"type":"object","required":["id"],"properties":{"id":{"type":"integer"},"tag":{"type":"string","nullable":true},"owner":{"$ref":"#/components/schemas/Owner"}}},"Owner":{"type":"object","properties":{"name":{"type":"string"}}}}}}"##;

    fn openapi(name: Option<&str>) -> JsonSchemaSettings {
        let builder = JsonSchemaSettings::builder().input_format(InputFormat::OpenApi);
        match name {
            Some(name) => builder.openapi_schema(name).build(),
            None => builder.build(),
        }
    }

    /// Every parse error's message for `json` under `settings` (none when it parses).
    fn errors_of(json: &str, settings: &JsonSchemaSettings) -> Vec<String> {
        Schema::new_from_str(json, settings)
            .err()
            .map_or_default(|errors| errors.into_iter().map(|e| e.to_string()).collect())
    }

    /// Whether `instance` is valid against the `Pet` component of [`PETSTORE_30`].
    fn pet_accepts(instance: &Value) -> bool {
        let schema: Schema =
            Schema::new_from_str(PETSTORE_30, &openapi(Some("Pet"))).expect("parse");
        validate(&schema, instance).is_ok()
    }

    #[test]
    fn openapi_schema_under_json_schema_input_is_an_error() {
        let settings: JsonSchemaSettings =
            JsonSchemaSettings::builder().openapi_schema("Pet").build();
        let expected: Vec<String> = vec![
            JsonSchemaParseError::OpenApi(OpenApiError::SchemaWithoutOpenApi {
                name: "Pet".to_string(),
            })
            .to_string(),
        ];
        let actual: Vec<String> = errors_of(r#"{"type":"string"}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_input_rejects_a_json_schema_document() {
        let expected: Vec<String> =
            vec![JsonSchemaParseError::OpenApi(OpenApiError::MissingVersion).to_string()];
        let actual: Vec<String> = errors_of(r#"{"type":"string"}"#, &openapi(None));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_document_sets_numeric_integer_semantics() {
        let schema: Schema = Schema::new_from_str(PETSTORE_30, &openapi(None)).expect("parse");
        let expected: Option<IntegerSemantics> = Some(IntegerSemantics::Numeric);
        let actual: Option<IntegerSemantics> = schema
            .as_object()
            .and_then(|object| object.dialect_settings)
            .and_then(|settings| settings.integer_semantics);
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_accepts_a_null_nullable_property() {
        let expected: bool = true;
        let actual: bool = pet_accepts(&json!({"id": 1, "tag": null}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_rejects_another_type_for_a_nullable_property() {
        let expected: bool = false;
        let actual: bool = pet_accepts(&json!({"id": 1, "tag": 5}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_reads_a_zero_fraction_as_an_integer() {
        let expected: bool = true;
        let actual: bool = pet_accepts(&json!({"id": 1.0}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_ref_reaches_the_sibling_component() {
        let expected: bool = false;
        let actual: bool = pet_accepts(&json!({"id": 1, "owner": {"name": 5}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_without_openapi_schema_accepts_any_value() {
        let schema: Schema = Schema::new_from_str(PETSTORE_30, &openapi(None)).expect("parse");
        let expected: bool = true;
        let actual: bool = validate(&schema, &json!(5)).is_ok();
        assert_eq!(expected, actual);
    }

    /// Whether `instance` is valid against component `Pet` of an `openapi` document whose `Pet`
    /// refers to components with keys that need `~1` and `~0` escapes.
    fn escaped_pet_accepts(openapi_version: &str, instance: &Value) -> bool {
        let document: String = json!({
            "openapi": openapi_version,
            "components": {"schemas": {
                "a/b": {"type": "string"},
                "c~d": {"type": "integer"},
                "Pet": {"type": "object", "properties": {
                    "slash": {"$ref": "#/components/schemas/a~1b"},
                    "tilde": {"$ref": "#/components/schemas/c~0d"},
                }},
            }},
        })
        .to_string();
        let schema: Schema = Schema::new_from_str(&document, &openapi(Some("Pet"))).expect("parse");
        validate(&schema, instance).is_ok()
    }

    #[test]
    fn escaped_component_refs_resolve_under_30() {
        let expected: (bool, bool, bool) = (true, false, false);
        let actual: (bool, bool, bool) = (
            escaped_pet_accepts("3.0.3", &json!({"slash": "s", "tilde": 1})),
            escaped_pet_accepts("3.0.3", &json!({"slash": 1})),
            escaped_pet_accepts("3.0.3", &json!({"tilde": "t"})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn escaped_component_refs_resolve_under_31() {
        let expected: (bool, bool, bool) = (true, false, false);
        let actual: (bool, bool, bool) = (
            escaped_pet_accepts("3.1.0", &json!({"slash": "s", "tilde": 1})),
            escaped_pet_accepts("3.1.0", &json!({"slash": 1})),
            escaped_pet_accepts("3.1.0", &json!({"tilde": "t"})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_into_components_parameters_is_a_parse_error() {
        let expected: Vec<String> = vec![
            JsonSchemaParseError::OpenApi(OpenApiError::UnsupportedReference {
                reference: "#/components/parameters/P/schema".to_string(),
            })
            .to_string(),
        ];
        let actual: Vec<String> = errors_of(
            r##"{"openapi":"3.0.3","components":{"parameters":{"P":{"name":"p","in":"query","schema":{"type":"string"}}},"schemas":{"Pet":{"properties":{"p":{"$ref":"#/components/parameters/P/schema"}}}}}}"##,
            &openapi(None),
        );
        assert_eq!(expected, actual);
    }

    /// An `openapi` document whose `Pet` carries every `OpenAPI` annotation keyword of its version.
    fn annotated(openapi_version: &str, extra: &str) -> String {
        format!(
            r#"{{"openapi":"{openapi_version}","components":{{"schemas":{{"Cat":{{"type":"object"}},"Pet":{{"type":"object","discriminator":{{"propertyName":"kind","mapping":{{"cat":"Cat"}}}},"example":{{"kind":"cat"}},"xml":{{"name":"pet"}},"externalDocs":{{"url":"https://example.com"}},"x-internal":true{extra}}}}}}}}}"#
        )
    }

    fn strict_openapi() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .disallow_unknown_fields(true)
            .build()
    }

    #[test]
    fn strict_openapi_30_accepts_openapi_keywords() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = errors_of(
            &annotated(
                "3.0.3",
                r#","readOnly":true,"deprecated":false,"nullable":"yes""#,
            ),
            &strict_openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_openapi_31_accepts_openapi_keywords() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = errors_of(&annotated("3.1.0", ""), &strict_openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_openapi_31_rejects_nullable() {
        let expected: usize = 1;
        let actual: usize = errors_of(
            &annotated("3.1.0", r#","nullable":true"#),
            &strict_openapi(),
        )
        .len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_openapi_still_rejects_an_unknown_keyword() {
        let expected: usize = 1;
        let actual: usize =
            errors_of(&annotated("3.0.3", r#","bogus":1"#), &strict_openapi()).len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_openapi_with_a_custom_dialect_rejects_openapi_keywords() {
        let document: String = json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "https://json-schema.org/draft/2020-12/schema",
            "components": {"schemas": {"Pet": {"example": 1, "x-internal": true}}},
        })
        .to_string();
        let expected: usize = 2;
        let actual: usize = errors_of(&document, &strict_openapi()).len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn strict_json_schema_still_rejects_openapi_keywords() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let expected: usize = 2;
        let actual: usize = errors_of(
            r#"{"$schema":"http://json-schema.org/draft-04/schema#","example":1,"x-internal":true}"#,
            &settings,
        )
        .len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_ref_under_json_schema_input_is_an_error() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .openapi_nullable_ref(NullableRef::AllowsNull)
            .build();
        let expected: Vec<String> = vec![
            JsonSchemaParseError::OpenApi(OpenApiError::NullableRefWithoutOpenApi).to_string(),
        ];
        let actual: Vec<String> = errors_of(r#"{"type":"string"}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_ref_under_openapi_31_is_an_error() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_nullable_ref(NullableRef::AllowsNull)
            .build();
        let expected: Vec<String> = vec![
            JsonSchemaParseError::OpenApi(OpenApiError::NullableRefOutsideOpenApi30 {
                version: "3.1.0".to_string(),
            })
            .to_string(),
        ];
        let actual: Vec<String> = errors_of(r#"{"openapi":"3.1.0"}"#, &settings);
        assert_eq!(expected, actual);
    }

    /// Whether `instance` is valid against `Pet`, whose `owner` is `nullable` beside a `$ref`.
    fn nullable_owner_accepts(nullable_ref: NullableRef, instance: &Value) -> bool {
        let document: &str = r##"{"openapi":"3.0.3","components":{"schemas":{"Owner":{"type":"object"},"Pet":{"type":"object","properties":{"owner":{"$ref":"#/components/schemas/Owner","nullable":true}}}}}}"##;
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Pet")
            .openapi_nullable_ref(nullable_ref)
            .build();
        let schema: Schema = Schema::new_from_str(document, &settings).expect("parse");
        validate(&schema, instance).is_ok()
    }

    #[test]
    fn nullable_ref_rejects_null_by_default() {
        let expected: (bool, bool) = (false, true);
        let actual: (bool, bool) = (
            nullable_owner_accepts(NullableRef::Ignored, &json!({"owner": null})),
            nullable_owner_accepts(NullableRef::Ignored, &json!({"owner": {}})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_ref_allows_null_when_set() {
        let expected: (bool, bool, bool) = (true, true, false);
        let actual: (bool, bool, bool) = (
            nullable_owner_accepts(NullableRef::AllowsNull, &json!({"owner": null})),
            nullable_owner_accepts(NullableRef::AllowsNull, &json!({"owner": {}})),
            nullable_owner_accepts(NullableRef::AllowsNull, &json!({"owner": 5})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn new_from_path_reads_own_file_refs_as_local() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let path = temp_dir.path().join("petstore.json");
        std::fs::write(
            &path,
            r#"{"openapi":"3.0.3","components":{"schemas":{"Owner":{"type":"string"},"Pet":{"properties":{"owner":{"$ref":"petstore.json#/components/schemas/Owner"}}}}}}"#,
        )
        .expect("write");
        let schema: Schema = Schema::new_from_path(&path, &openapi(Some("Pet"))).expect("parse");
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate(&schema, &json!({"owner": "o"})).is_ok(),
            validate(&schema, &json!({"owner": 5})).is_ok(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_schemas_under_json_schema_input_is_an_error() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .openapi_operation_schemas(OperationSchemas::Included)
            .build();
        let expected: Vec<String> = vec![
            JsonSchemaParseError::OpenApi(OpenApiError::OperationSchemasWithoutOpenApi).to_string(),
        ];
        let actual: Vec<String> = errors_of(r#"{"type":"string"}"#, &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_reference_errors_say_which_ref_or_field_is_wrong() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .build();
        let expected: Vec<Vec<String>> = vec![
            vec![
                "\"$ref\" \"#/components/parameters/Limit\" names nothing in the OpenAPI document"
                    .to_string(),
            ],
            vec![
                "\"$ref\" \"#/components/parameters/A\" leads back to itself through other refs"
                    .to_string(),
            ],
            vec!["\"webhooks\" must be an object".to_string()],
        ];
        let actual: Vec<Vec<String>> = [
            r##"{"openapi":"3.0.3","paths":{"/pets":{"get":{"parameters":[{"$ref":"#/components/parameters/Limit"}]}}}}"##,
            r##"{"openapi":"3.0.3","components":{"parameters":{"A":{"$ref":"#/components/parameters/B"},"B":{"$ref":"#/components/parameters/A"}}},"paths":{"/pets":{"get":{"parameters":[{"$ref":"#/components/parameters/A"}]}}}}"##,
            r#"{"openapi":"3.1.0","webhooks":[]}"#,
        ]
        .into_iter()
        .map(|json| errors_of(json, &settings))
        .collect();
        assert_eq!(expected, actual);
    }

    /// A 3.0 document with a `bogus` keyword in a component and in a request body schema.
    const BOGUS_30: &str = r#"{"openapi":"3.0.3","components":{"schemas":{"Pet":{"type":"object","properties":{"name":{"bogus":1}}}}},"paths":{"/pets":{"post":{"operationId":"createPet","requestBody":{"content":{"application/json":{"schema":{"type":"string","bogus":2}}}}}}}}"#;

    #[test]
    fn strict_errors_point_into_the_openapi_document() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .disallow_unknown_fields(true)
            .build();
        let mut expected: Vec<String> = vec![
            "unknown keyword \"bogus\" at /components/schemas/Pet/properties/name".to_string(),
            "unknown keyword \"bogus\" at /paths/~1pets/post/requestBody/content/application~1json/schema"
                .to_string(),
        ];
        expected.sort();
        let mut actual: Vec<String> = errors_of(BOGUS_30, &settings);
        actual.sort();
        assert_eq!(expected, actual);
    }

    /// A 3.0 document whose two operations share a response with `schema`.
    fn shared_response_30(schema: &str) -> String {
        format!(
            r##"{{"openapi":"3.0.3","components":{{"responses":{{"R":{{"content":{{"a/b":{{"schema":{schema}}}}}}}}}}},"paths":{{"/a":{{"get":{{"operationId":"a","responses":{{"200":{{"$ref":"#/components/responses/R"}}}}}}}},"/b":{{"get":{{"operationId":"b","responses":{{"200":{{"$ref":"#/components/responses/R"}}}}}}}}}}}}"##
        )
    }

    #[test]
    fn a_strict_error_in_a_shared_response_is_reported_for_each_use() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .disallow_unknown_fields(true)
            .build();
        let expected: Vec<String> = vec![
            "unknown keyword \"bogus\" at /components/responses/R/content/a~1b/schema".to_string();
            2
        ];
        let actual: Vec<String> = errors_of(&shared_response_30(r#"{"bogus":1}"#), &settings);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_shared_response_gives_each_use_a_definition() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .build();
        let schema: Schema =
            Schema::new_from_str(&shared_response_30(r#"{"type":"string"}"#), &settings)
                .expect("parse");
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"AResponse200": {"type": "string"}, "BResponse200": {"type": "string"}},
        });
        let actual: Value = serde_json::to_value(&schema).expect("serialize");
        assert_eq!(expected, actual);
    }

    /// A document whose two operations use the same response, shared through a `$ref` or written
    /// in each, beside a component `Bad` that is `bad`.
    fn response_beside_a_non_schema(openapi: &str, bad: &Value, is_shared: bool) -> Value {
        let response: Value = json!({"content": {"a/b": {"schema": {"type": "string"}}}});
        let used: Value = if is_shared {
            json!({"$ref": "#/components/responses/R"})
        } else {
            response.clone()
        };
        json!({
            "openapi": openapi,
            "components": {
                "schemas": {
                    "Bad": bad,
                    "Use": {"properties": {"x": {"$ref": "#/components/schemas/BResponse200"}}}
                },
                "responses": {"R": response}
            },
            "paths": {
                "/a": {"get": {"operationId": "a", "responses": {"200": used.clone()}}},
                "/b": {"get": {"operationId": "b", "responses": {"200": used}}}
            }
        })
    }

    #[test]
    fn a_shared_response_beside_a_non_schema_gives_each_use_a_definition() {
        let non_schemas: [Value; 4] = [json!(null), json!(5), json!("a"), json!([])];
        // In these drafts the container of the definitions is not a keyword, so they may be
        // anything.
        let read_as: [(&str, Option<&str>, Option<SpecVersion>); 8] = [
            (
                "3.1.0",
                Some("http://json-schema.org/draft-04/schema#"),
                None,
            ),
            (
                "3.1.0",
                Some("http://json-schema.org/draft-06/schema#"),
                None,
            ),
            (
                "3.1.0",
                Some("http://json-schema.org/draft-07/schema#"),
                None,
            ),
            ("3.1.0", None, Some(SpecVersion::Draft03)),
            ("3.1.0", None, Some(SpecVersion::Draft04)),
            ("3.1.0", None, Some(SpecVersion::Draft07)),
            ("3.2.0", None, Some(SpecVersion::Draft07)),
            ("3.0.3", None, Some(SpecVersion::Draft03)),
        ];
        let results = |is_shared: bool| -> Vec<Result<Value, String>> {
            let mut results: Vec<Result<Value, String>> = Vec::new();
            for bad in &non_schemas {
                for (openapi, dialect, forced) in read_as {
                    let mut document: Value = response_beside_a_non_schema(openapi, bad, is_shared);
                    if let Some(dialect) = dialect {
                        document["jsonSchemaDialect"] = json!(dialect);
                    }
                    let mut settings: JsonSchemaSettings = JsonSchemaSettings::builder()
                        .input_format(InputFormat::OpenApi)
                        .openapi_operation_schemas(OperationSchemas::Included)
                        .build();
                    settings.forced_spec_version = forced;
                    results.push(
                        Schema::new_from_str(&document.to_string(), &settings)
                            .map(|schema: Schema| serde_json::to_value(&schema).expect("serialize"))
                            .map_err(|errors| errors.to_string()),
                    );
                }
            }
            results
        };
        let expected: Vec<Result<Value, String>> = results(false);
        let actual: Vec<Result<Value, String>> = results(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_schema_validates_when_named() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .openapi_schema("CreatePetRequest")
            .build();
        let schema: Schema = Schema::new_from_str(BOGUS_30, &settings).expect("parse");
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validate(&schema, &json!("Rex")).is_ok(),
            validate(&schema, &json!(5)).is_ok(),
        );
        assert_eq!(expected, actual);
    }
}
