//! JSON Schema ingestion settings.

use super::dialect::{
    ContentMode, Dialect, DialectWarning, ExclusiveBounds, FormatMode, IntegerSemantics,
    RefSiblings, ResolvedDialect, UnknownFormats,
};
use super::error::JsonSchemaParseError;
use super::json_schema::JsonSchema;
use super::spec_version::SpecVersion;

/// What to do when `$schema` names a metaschema this library does not recognise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnknownSchemaUri {
    /// Use the fallback draft ([`JsonSchemaSettings::default_spec_version`], Draft 2020-12 when
    /// unset) and report a [`DialectWarning::UnknownSchemaUri`].
    #[default]
    Fallback,
    /// Refuse the schema with [`JsonSchemaParseError::UnknownSchemaUri`].
    Reject,
}

/// Whether parsing checks a schema document against its draft's metaschema.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MetaschemaCheck {
    /// Parse without the check: a document the model can hold is accepted, even where its draft's
    /// metaschema forbids it (`"required": ["a", "a"]`, `"enum": []`).
    #[default]
    Skip,
    /// Validate the document against the metaschema of the draft it is parsed in before building
    /// the model, and refuse it with one [`JsonSchemaParseError::Metaschema`] per failure. An
    /// embedded schema resource whose own `$schema` names another draft is validated against that
    /// draft's metaschema instead. A document whose `$schema` this library does not recognise is
    /// not checked, except for the embedded resources of other drafts it holds.
    Validate,
}

/// What kind of document a schema input is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InputFormat {
    /// A JSON Schema document.
    #[default]
    JsonSchema,
    /// An `OpenAPI` 3.x document (an object with an `openapi` version string). Its
    /// `components/schemas` are read as the definitions of a JSON Schema document in the draft
    /// the `OpenAPI` version uses: `OpenAPI` 3.0's Schema Object as draft 4, with `nullable`, and
    /// `OpenAPI` 3.1 and 3.2 as Draft 2020-12 (DESIGN.md, *`OpenAPI` input*).
    OpenApi,
}

/// Whether `OpenAPI` 3.0's `nullable: true` allows `null` beside a `$ref`, which the
/// specification does not define (DESIGN.md, *`OpenAPI` input*).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NullableRef {
    /// As `OpenAPI` 3.0.3 defines it: `nullable` adds `null` to an explicit `type` only. A `$ref`'s
    /// siblings are ignored, so `{"$ref": ..., "nullable": true}` does not allow `null`, and
    /// neither does `{"allOf": [{"$ref": ...}], "nullable": true}`, which has no `type`.
    #[default]
    Ignored,
    /// `nullable: true` beside a `$ref`, or beside an `allOf` that holds only one `$ref`, also
    /// allows `null`: the schema becomes `{"anyOf": [<schema>, {"type": "null"}]}` (a union
    /// in `type` when draft 3 is forced). A common pattern in `OpenAPI` 3.0 documents, outside the
    /// specification.
    AllowsNull,
}

/// Whether the schemas inside an `OpenAPI` document's operations (request bodies, responses,
/// response headers and parameters under `paths`, their callbacks and 3.1+'s `webhooks`) become
/// definitions of the converted document, and so types (DESIGN.md, *`OpenAPI` input*).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OperationSchemas {
    /// Only `components/schemas` is read; operations are ignored.
    #[default]
    Ignored,
    /// Each inline schema of an operation's request body, responses, response headers and
    /// parameters also becomes a definition, named after the operation's `operationId`
    /// (`CreatePetRequest`, `GetPetResponse200`, `GetPetResponse200HeaderXRateLimit`,
    /// `ListPetsQueryLimit`), or its path (a webhook's name) and method when it has none
    /// (`PetsPostRequest`). A Reference Object (`{"$ref": "#/components/parameters/Limit"}`) reads
    /// as the object it names. A schema that is only a `$ref` is skipped: it already has a type.
    Included,
}

/// Settings that affect how JSON Schema definitions are ingested (parsed).
///
/// [`Default`] follows each document's `$schema` (Draft 2020-12 when absent) with no overrides.
/// The draft decides behaviour that differs between drafts (see [`Dialect`]); the `Option`
/// settings below override one piece of it and are `None` (follow the draft) by default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent on/off setting, mirrored by a CLI flag and a macro argument"
)]
pub struct JsonSchemaSettings {
    /// When `true` (strict), schema ingestion fails with
    /// [`JsonSchemaParseError::UnknownField`] if any schema object has a key that the document's
    /// draft does not define as a keyword (its keyword table, [`Dialect::keywords`]): `$defs` is
    /// unknown in draft 7, `id` is known only in draft 4. Keywords the draft defines are accepted
    /// even when this library does not act on them. Strict parsing also rejects, with
    /// [`JsonSchemaParseError::InvalidKeywordValue`], a draft-4 boolean `exclusiveMinimum` or
    /// `exclusiveMaximum` without the `minimum` or `maximum` it modifies. When `false` (the
    /// default), unknown keys are ignored and a lone boolean modifier is dropped.
    pub disallow_unknown_fields: bool,

    /// The draft every schema resource of the document is processed with, whatever its
    /// `$schema` says (the root's and every embedded resource's). Documents a `$ref` loads are not
    /// affected: they follow their own `$schema`. `None` (default): no override.
    pub forced_spec_version: Option<SpecVersion>,

    /// The draft for a document whose root has no `$schema`, or whose `$schema` is not a
    /// standard metaschema URI and names no custom metaschema that can be loaded (see
    /// [`JsonSchemaSettings::unknown_schema_uri`]). Also the base draft of a custom metaschema
    /// whose own `$schema` chain never reaches a standard metaschema (its `$vocabulary` still
    /// applies). `None` (default): **Draft 2020-12**. An explicit recognised `$schema` always
    /// wins, and an embedded resource without `$schema` takes its enclosing resource's draft, as
    /// the specification requires.
    pub default_spec_version: Option<SpecVersion>,

    /// Whether `format` is checked. `None` follows the draft: drafts 0 to 7 check it,
    /// 2019-09 and 2020-12 treat it as an annotation.
    pub format_mode: Option<FormatMode>,

    /// Whether `contentEncoding` and `contentMediaType` are checked. `None` follows the draft:
    /// draft 7 checks them, 2019-09 and 2020-12 treat them as annotations (drafts 3 to 6 have
    /// no content keywords, and drafts 0 to 2 a `contentEncoding` that is never checked). Asserting them under 2019-09 or 2020-12 goes beyond those drafts'
    /// default, which must not decode content; their failures are then ordinary validation
    /// errors.
    pub content_mode: Option<ContentMode>,

    /// What an asserted `format` naming a format the draft does not define (and no user
    /// format) does. `None` follows the draft: it is ignored, except under the 2020-12
    /// `format-assertion` vocabulary, which rejects it. [`UnknownFormats::Reject`] makes the
    /// schema fail to compile wherever such a format would be asserted.
    pub unknown_formats: Option<UnknownFormats>,

    /// Which numbers `"type": "integer"` accepts. `None` follows the draft: drafts 0 to 4 are lexical
    /// (`1.0` is not an integer), draft 6 and later numeric (`1.0` is an integer).
    pub integer_semantics: Option<IntegerSemantics>,

    /// How `exclusiveMinimum` / `exclusiveMaximum` are read. `None` follows the draft: draft 3
    /// and 4's boolean modifier of `minimum` / `maximum`, or draft 6+'s numeric bound. Drafts 0 to 2
    /// have neither keyword, so there it does nothing.
    pub exclusive_bounds: Option<ExclusiveBounds>,

    /// How `$ref` treats the other keywords in its schema object. `None` follows the draft:
    /// drafts 0 to 7 ignore them, 2019-09 and 2020-12 evaluate them alongside `$ref`.
    pub ref_siblings: Option<RefSiblings>,

    /// What to do when `$schema` is not a recognised metaschema URI.
    pub unknown_schema_uri: UnknownSchemaUri,

    /// Whether a document is checked against its draft's metaschema.
    pub metaschema_check: MetaschemaCheck,

    /// What kind of document the input is. [`InputFormat::JsonSchema`] (default) reads it as
    /// JSON Schema; [`InputFormat::OpenApi`] reads an `OpenAPI` 3.x document's
    /// `components/schemas`. A document a `$ref` loads is read as JSON Schema, unless the root
    /// was read from `OpenAPI` and the document is an `OpenAPI` document (a string `openapi`
    /// field), which is read as `OpenAPI` in place (DESIGN.md, *`OpenAPI` input*).
    pub input_format: InputFormat,

    /// Under [`InputFormat::OpenApi`], the name of the `components/schemas` entry the document's
    /// root validates against (`Some("Pet")`). `None` (default): the root accepts any value, and
    /// only the components are types. Parsing fails with
    /// [`OpenApiError::UnknownSchema`](super::error::OpenApiError::UnknownSchema) when no entry
    /// has the name, and with
    /// [`OpenApiError::SchemaWithoutOpenApi`](super::error::OpenApiError::SchemaWithoutOpenApi)
    /// under [`InputFormat::JsonSchema`].
    pub openapi_schema: Option<String>,

    /// Under [`InputFormat::OpenApi`], the absolute URI the document was read from
    /// (`file:///api/petstore.yaml`), so a `$ref` or `discriminator.mapping` value that spells out
    /// the document's own name (`petstore.yaml#/components/schemas/Pet`) is read like the
    /// fragment it holds (`#/components/schemas/Pet`). The CLI, the macro and
    /// [`Schema::new_from_path`](super::Schema::new_from_path) set it from the file's path.
    /// `None` (default): only fragment-only references name the document itself. Parsing fails
    /// with [`OpenApiError::InvalidDocumentUri`](super::error::OpenApiError::InvalidDocumentUri)
    /// when it is not an absolute URI. Not read under [`InputFormat::JsonSchema`].
    pub openapi_document_uri: Option<String>,

    /// Under [`InputFormat::OpenApi`] 3.0, whether `nullable: true` beside a `$ref` (or an
    /// `allOf` of one `$ref`) allows `null`. [`NullableRef::Ignored`] (default) follows the
    /// specification. Parsing fails with
    /// [`OpenApiError::NullableRefWithoutOpenApi`](super::error::OpenApiError::NullableRefWithoutOpenApi)
    /// when it is [`NullableRef::AllowsNull`] under [`InputFormat::JsonSchema`], and with
    /// [`OpenApiError::NullableRefOutsideOpenApi30`](super::error::OpenApiError::NullableRefOutsideOpenApi30)
    /// for an `OpenAPI` 3.1 or 3.2 document, which has no `nullable`. A `$ref` to a component
    /// known to allow `null` already is left as written. Where that is not sure (say, the
    /// component's `allOf` holds a `$ref` to another file), the `$ref` gets the null branch too,
    /// which changes nothing for a component that allows `null`.
    /// Known limit: a forced draft 3 has no `anyOf`, so without
    /// [`lenient_draft3_keywords`](Self::lenient_draft3_keywords) a wrapped `$ref` accepts any value.
    pub openapi_nullable_ref: NullableRef,

    /// Under [`InputFormat::OpenApi`], whether the inline schemas of each operation's request
    /// body, responses, response headers and parameters (callbacks and webhooks included) become
    /// definitions (and types) beside
    /// `components/schemas`. [`OperationSchemas::Ignored`] (default) reads `components/schemas`
    /// only. [`openapi_schema`](Self::openapi_schema) can name such a definition. Parsing fails
    /// with
    /// [`OpenApiError::OperationSchemasWithoutOpenApi`](super::error::OpenApiError::OperationSchemasWithoutOpenApi)
    /// when it is [`OperationSchemas::Included`] under [`InputFormat::JsonSchema`].
    pub openapi_operation_schemas: OperationSchemas,

    /// Whether a `$ref` holding characters a URI may not hold there (`<`, `>`, a space, `[`, ...) is read as
    /// if they were percent-encoded, as browsers do: `#/definitions/Conditional<FieldDef>` as
    /// `#/definitions/Conditional%3CFieldDef%3E`. Applies only when the `$ref` is not a valid URI
    /// reference as written, so a standard `$ref` resolves the same either way. When `false`
    /// (the default) such a `$ref` fails with
    /// [`RegistryError::RefNeedsEncoding`](super::RegistryError::RefNeedsEncoding), which names
    /// this setting. Other non-standard spellings (a fragment without its leading `/`, `#/` for
    /// the root, an unescaped `/` inside a key) are never accepted; their errors suggest the
    /// standard spelling (DESIGN.md, *Lenient `$ref` spelling*). Documents a `$ref` loads inherit
    /// it.
    pub lenient_refs: bool,

    /// Whether draft 4 reads a boolean subschema (`"properties": {"a": true}`), which draft 4
    /// does not define, as later drafts do: `true` as `{}` and `false` as `{"not": {}}`. When
    /// `false` (the default) such a value fails with
    /// [`JsonSchemaParseError::BooleanSubschema`], which names this setting. Drafts 6 and
    /// later take boolean schemas anyway, and `additionalProperties` and `additionalItems` take
    /// booleans in draft 4. Draft 3 is not affected: a boolean schema in its `type`, `properties`
    /// or any other keyword that takes only objects is always an error
    /// ([`JsonSchemaParseError::InvalidKeywordValue`]). Documents a `$ref` loads inherit it. With
    /// [`MetaschemaCheck::Validate`] a document is checked as written, so the boolean still fails:
    /// the draft 4 metaschema takes only objects there.
    pub lenient_booleans: bool,

    /// Whether draft 3 applies the draft 4 keywords it does not define: `allOf`, `anyOf`,
    /// `oneOf`, `not`, `minProperties`, `maxProperties`, `multipleOf` and `definitions`. When
    /// `false` (the default) draft 3 ignores them, as every draft ignores a keyword it does not
    /// define; a `$ref` into `#/definitions/...` resolves either way. It also accepts two later
    /// forms, which are errors without it: `required` as an array of names (draft 4) and
    /// `exclusiveMinimum` / `exclusiveMaximum` as numbers (draft 6). The other drafts are not
    /// affected. Documents a `$ref` loads inherit it. With [`MetaschemaCheck::Validate`] a document
    /// is checked as written, so the two later forms still fail: the draft 3 metaschema takes only
    /// booleans there. It does not look at keywords draft 3 does not define.
    pub lenient_draft3_keywords: bool,
}

/// Builder for [`JsonSchemaSettings`].
#[derive(Debug, Clone, Default)]
pub struct JsonSchemaSettingsBuilder {
    disallow_unknown_fields: Option<bool>,
    forced_spec_version: Option<SpecVersion>,
    default_spec_version: Option<SpecVersion>,
    format_mode: Option<FormatMode>,
    content_mode: Option<ContentMode>,
    unknown_formats: Option<UnknownFormats>,
    integer_semantics: Option<IntegerSemantics>,
    exclusive_bounds: Option<ExclusiveBounds>,
    ref_siblings: Option<RefSiblings>,
    unknown_schema_uri: Option<UnknownSchemaUri>,
    metaschema_check: Option<MetaschemaCheck>,
    input_format: Option<InputFormat>,
    openapi_schema: Option<String>,
    openapi_document_uri: Option<String>,
    openapi_nullable_ref: Option<NullableRef>,
    openapi_operation_schemas: Option<OperationSchemas>,
    lenient_refs: Option<bool>,
    lenient_booleans: Option<bool>,
    lenient_draft3_keywords: Option<bool>,
}

impl JsonSchemaSettingsBuilder {
    /// Set whether keys the document's draft does not define as keywords are rejected
    /// (see [`JsonSchemaSettings::disallow_unknown_fields`]).
    #[must_use]
    pub fn disallow_unknown_fields(mut self, value: bool) -> Self {
        self.disallow_unknown_fields = Some(value);
        self
    }

    /// Process every schema resource of the document with `value`'s rules, whatever its
    /// `$schema` says (see [`JsonSchemaSettings::forced_spec_version`]).
    #[must_use]
    pub fn forced_spec_version(mut self, value: SpecVersion) -> Self {
        self.forced_spec_version = Some(value);
        self
    }

    /// Use `value`'s rules instead of Draft 2020-12 when the root has no `$schema`, or one that is
    /// neither a standard metaschema nor a loadable custom one (see
    /// [`JsonSchemaSettings::default_spec_version`]).
    #[must_use]
    pub fn default_spec_version(mut self, value: SpecVersion) -> Self {
        self.default_spec_version = Some(value);
        self
    }

    /// Check `format` ([`FormatMode::Assertion`]) or only record it ([`FormatMode::Annotation`]),
    /// whatever the draft's default.
    #[must_use]
    pub fn format_mode(mut self, value: FormatMode) -> Self {
        self.format_mode = Some(value);
        self
    }

    /// Check `contentEncoding` and `contentMediaType` ([`ContentMode::Assertion`]) or only
    /// record them ([`ContentMode::Annotation`]), whatever the draft's default (see
    /// [`JsonSchemaSettings::content_mode`]).
    #[must_use]
    pub fn content_mode(mut self, value: ContentMode) -> Self {
        self.content_mode = Some(value);
        self
    }

    /// Ignore or reject an asserted `format` that names an unknown format (see
    /// [`JsonSchemaSettings::unknown_formats`]).
    #[must_use]
    pub fn unknown_formats(mut self, value: UnknownFormats) -> Self {
        self.unknown_formats = Some(value);
        self
    }

    /// Accept only lexical integers ([`IntegerSemantics::Lexical`]) or any number with a zero
    /// fractional part ([`IntegerSemantics::Numeric`]) for `"type": "integer"`, whatever the
    /// draft's default.
    #[must_use]
    pub fn integer_semantics(mut self, value: IntegerSemantics) -> Self {
        self.integer_semantics = Some(value);
        self
    }

    /// Read `exclusiveMinimum` / `exclusiveMaximum` as draft 4's boolean modifier
    /// ([`ExclusiveBounds::BooleanModifier`]) or as numeric bounds ([`ExclusiveBounds::Numeric`]),
    /// whatever the draft's default.
    #[must_use]
    pub fn exclusive_bounds(mut self, value: ExclusiveBounds) -> Self {
        self.exclusive_bounds = Some(value);
        self
    }

    /// Ignore the keywords next to `$ref` ([`RefSiblings::Ignored`]) or evaluate them alongside
    /// it ([`RefSiblings::Evaluated`]), whatever the draft's default.
    #[must_use]
    pub fn ref_siblings(mut self, value: RefSiblings) -> Self {
        self.ref_siblings = Some(value);
        self
    }

    /// Set what happens when `$schema` is not a recognised metaschema URI (default:
    /// [`UnknownSchemaUri::Fallback`]).
    #[must_use]
    pub fn unknown_schema_uri(mut self, value: UnknownSchemaUri) -> Self {
        self.unknown_schema_uri = Some(value);
        self
    }

    /// Set whether a document is checked against its draft's metaschema (default:
    /// [`MetaschemaCheck::Skip`]).
    #[must_use]
    pub fn metaschema_check(mut self, value: MetaschemaCheck) -> Self {
        self.metaschema_check = Some(value);
        self
    }

    /// Read the input as JSON Schema or as an `OpenAPI` 3.x document (default:
    /// [`InputFormat::JsonSchema`]; see [`JsonSchemaSettings::input_format`]).
    #[must_use]
    pub fn input_format(mut self, value: InputFormat) -> Self {
        self.input_format = Some(value);
        self
    }

    /// Validate an `OpenAPI` document's root against its `components/schemas` entry `name` (see
    /// [`JsonSchemaSettings::openapi_schema`]).
    #[must_use]
    pub fn openapi_schema(mut self, name: impl Into<String>) -> Self {
        self.openapi_schema = Some(name.into());
        self
    }

    /// The absolute URI an `OpenAPI` document was read from (see
    /// [`JsonSchemaSettings::openapi_document_uri`]).
    #[must_use]
    pub fn openapi_document_uri(mut self, uri: impl Into<String>) -> Self {
        self.openapi_document_uri = Some(uri.into());
        self
    }

    /// Whether `OpenAPI` 3.0's `nullable: true` beside a `$ref` allows `null` (default:
    /// [`NullableRef::Ignored`]; see [`JsonSchemaSettings::openapi_nullable_ref`]).
    #[must_use]
    pub fn openapi_nullable_ref(mut self, value: NullableRef) -> Self {
        self.openapi_nullable_ref = Some(value);
        self
    }

    /// Whether the inline schemas of an `OpenAPI` document's operations become definitions
    /// (default: [`OperationSchemas::Ignored`]; see
    /// [`JsonSchemaSettings::openapi_operation_schemas`]).
    #[must_use]
    pub fn openapi_operation_schemas(mut self, value: OperationSchemas) -> Self {
        self.openapi_operation_schemas = Some(value);
        self
    }

    /// Read a `$ref` holding characters a URI may not hold as if they were percent-encoded (see
    /// [`JsonSchemaSettings::lenient_refs`]).
    #[must_use]
    pub fn lenient_refs(mut self, value: bool) -> Self {
        self.lenient_refs = Some(value);
        self
    }

    /// Read draft 4's boolean subschemas as `{}` and `{"not": {}}` (see
    /// [`JsonSchemaSettings::lenient_booleans`]).
    #[must_use]
    pub fn lenient_booleans(mut self, value: bool) -> Self {
        self.lenient_booleans = Some(value);
        self
    }

    /// In draft 3, apply the draft 4 keywords it does not define and accept an array `required` and
    /// numeric exclusive bounds (see [`JsonSchemaSettings::lenient_draft3_keywords`]).
    #[must_use]
    pub fn lenient_draft3_keywords(mut self, value: bool) -> Self {
        self.lenient_draft3_keywords = Some(value);
        self
    }

    /// Build the settings. Any option not set uses its per-option default.
    #[must_use]
    pub fn build(self) -> JsonSchemaSettings {
        JsonSchemaSettings {
            disallow_unknown_fields: self.disallow_unknown_fields.unwrap_or(false),
            forced_spec_version: self.forced_spec_version,
            default_spec_version: self.default_spec_version,
            format_mode: self.format_mode,
            content_mode: self.content_mode,
            unknown_formats: self.unknown_formats,
            integer_semantics: self.integer_semantics,
            exclusive_bounds: self.exclusive_bounds,
            ref_siblings: self.ref_siblings,
            unknown_schema_uri: self.unknown_schema_uri.unwrap_or_default(),
            metaschema_check: self.metaschema_check.unwrap_or_default(),
            input_format: self.input_format.unwrap_or_default(),
            openapi_schema: self.openapi_schema,
            openapi_document_uri: self.openapi_document_uri,
            openapi_nullable_ref: self.openapi_nullable_ref.unwrap_or_default(),
            openapi_operation_schemas: self.openapi_operation_schemas.unwrap_or_default(),
            lenient_refs: self.lenient_refs.unwrap_or(false),
            lenient_booleans: self.lenient_booleans.unwrap_or(false),
            lenient_draft3_keywords: self.lenient_draft3_keywords.unwrap_or(false),
        }
    }
}

/// The settings that decide how a document's schema resources are read: the draft overrides and
/// the per-flag overrides of [`JsonSchemaSettings`], and its leniencies
/// ([`lenient_refs`](JsonSchemaSettings::lenient_refs),
/// [`lenient_booleans`](JsonSchemaSettings::lenient_booleans),
/// [`lenient_draft3_keywords`](JsonSchemaSettings::lenient_draft3_keywords)). Parsing records them on the root
/// ([`JsonSchema::dialect_settings`](super::JsonSchema::dialect_settings)) so the registry can
/// apply them to every schema resource of the document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DialectSettings {
    /// See [`JsonSchemaSettings::forced_spec_version`].
    pub forced_spec_version: Option<SpecVersion>,
    /// See [`JsonSchemaSettings::default_spec_version`].
    pub default_spec_version: Option<SpecVersion>,
    /// See [`JsonSchemaSettings::format_mode`].
    pub format_mode: Option<FormatMode>,
    /// See [`JsonSchemaSettings::content_mode`].
    pub content_mode: Option<ContentMode>,
    /// See [`JsonSchemaSettings::unknown_formats`].
    pub unknown_formats: Option<UnknownFormats>,
    /// See [`JsonSchemaSettings::integer_semantics`].
    pub integer_semantics: Option<IntegerSemantics>,
    /// See [`JsonSchemaSettings::exclusive_bounds`].
    pub exclusive_bounds: Option<ExclusiveBounds>,
    /// See [`JsonSchemaSettings::ref_siblings`].
    pub ref_siblings: Option<RefSiblings>,
    /// See [`JsonSchemaSettings::lenient_refs`].
    pub lenient_refs: bool,
    /// See [`JsonSchemaSettings::lenient_booleans`].
    pub lenient_booleans: bool,
    /// See [`JsonSchemaSettings::lenient_draft3_keywords`].
    pub lenient_draft3_keywords: bool,
}

impl DialectSettings {
    /// `dialect` with the per-flag overrides applied.
    #[must_use]
    pub fn apply_overrides(&self, mut dialect: Dialect) -> Dialect {
        if let Some(format_mode) = self.format_mode {
            dialect.format_mode = format_mode;
        }
        if let Some(content_mode) = self.content_mode {
            dialect.content_mode = content_mode;
        }
        if let Some(unknown_formats) = self.unknown_formats {
            dialect.unknown_formats = unknown_formats;
        }
        if let Some(integer_semantics) = self.integer_semantics {
            dialect.integer_semantics = integer_semantics;
        }
        // Drafts 0 to 2 have neither keyword the setting is about.
        if let Some(exclusive_bounds) = self.exclusive_bounds
            && !dialect.before_draft3()
        {
            dialect.exclusive_bounds = exclusive_bounds;
        }
        if let Some(ref_siblings) = self.ref_siblings {
            dialect.ref_siblings = ref_siblings;
        }
        dialect.lenient_draft3_keywords =
            self.lenient_draft3_keywords && dialect.draft3_forms() && !dialect.before_draft3();
        dialect
    }
}

impl JsonSchemaSettings {
    /// The settings among these that decide dialects.
    #[must_use]
    pub fn dialect_settings(&self) -> DialectSettings {
        DialectSettings {
            forced_spec_version: self.forced_spec_version,
            default_spec_version: self.default_spec_version,
            format_mode: self.format_mode,
            content_mode: self.content_mode,
            unknown_formats: self.unknown_formats,
            integer_semantics: self.integer_semantics,
            exclusive_bounds: self.exclusive_bounds,
            ref_siblings: self.ref_siblings,
            lenient_refs: self.lenient_refs,
            lenient_booleans: self.lenient_booleans,
            lenient_draft3_keywords: self.lenient_draft3_keywords,
        }
    }

    /// Lenient settings (unknown keys ignored, an unrecognised `$schema` falls back) with the
    /// draft and per-flag overrides of `dialect`.
    pub(crate) fn from_dialect_settings(dialect: DialectSettings) -> JsonSchemaSettings {
        JsonSchemaSettings {
            disallow_unknown_fields: false,
            forced_spec_version: dialect.forced_spec_version,
            default_spec_version: dialect.default_spec_version,
            format_mode: dialect.format_mode,
            content_mode: dialect.content_mode,
            unknown_formats: dialect.unknown_formats,
            integer_semantics: dialect.integer_semantics,
            exclusive_bounds: dialect.exclusive_bounds,
            ref_siblings: dialect.ref_siblings,
            unknown_schema_uri: UnknownSchemaUri::Fallback,
            metaschema_check: MetaschemaCheck::Skip,
            input_format: InputFormat::JsonSchema,
            openapi_schema: None,
            openapi_document_uri: None,
            openapi_nullable_ref: NullableRef::Ignored,
            openapi_operation_schemas: OperationSchemas::Ignored,
            lenient_refs: dialect.lenient_refs,
            lenient_booleans: dialect.lenient_booleans,
            lenient_draft3_keywords: dialect.lenient_draft3_keywords,
        }
    }

    /// Start a builder with all options unset (each option's default applies on
    /// [`build`](JsonSchemaSettingsBuilder::build)).
    #[must_use]
    pub fn builder() -> JsonSchemaSettingsBuilder {
        JsonSchemaSettingsBuilder::default()
    }
}

/// Returns the effective [`Dialect`] for a root schema under `settings`, with any warnings.
///
/// The draft is chosen in this order: [`JsonSchemaSettings::forced_spec_version`] when set;
/// otherwise the schema's `$schema` when it is a recognised metaschema URI; otherwise
/// [`JsonSchemaSettings::default_spec_version`], or **Draft 2020-12** when that is unset. An
/// unrecognised `$schema` falls back that way with a [`DialectWarning::UnknownSchemaUri`], or is
/// an error under [`UnknownSchemaUri::Reject`]. The settings' overrides are then applied to the
/// draft's defaults.
///
/// # Errors
///
/// Returns [`JsonSchemaParseError::UnknownSchemaUri`] when `$schema` is unrecognised, no draft
/// is forced, and [`JsonSchemaSettings::unknown_schema_uri`] is [`UnknownSchemaUri::Reject`].
pub fn resolve_dialect(
    schema: &JsonSchema,
    settings: &JsonSchemaSettings,
) -> Result<ResolvedDialect, JsonSchemaParseError> {
    resolve_dialect_for_uri(schema.schema.as_deref(), settings)
}

/// [`resolve_dialect`] for a root schema whose `$schema` value is `schema_uri`.
pub(crate) fn resolve_dialect_for_uri(
    schema_uri: Option<&str>,
    settings: &JsonSchemaSettings,
) -> Result<ResolvedDialect, JsonSchemaParseError> {
    let mut warnings: Vec<DialectWarning> = Vec::new();
    let fallback: SpecVersion = settings
        .default_spec_version
        .unwrap_or(SpecVersion::Draft202012);
    let spec_version: SpecVersion = match (settings.forced_spec_version, schema_uri) {
        (Some(v), _) => v,
        (None, None) => fallback,
        (None, Some(uri)) => match SpecVersion::from_schema_uri(uri) {
            Some(v) => v,
            None => match settings.unknown_schema_uri {
                UnknownSchemaUri::Reject => {
                    return Err(JsonSchemaParseError::UnknownSchemaUri {
                        uri: uri.to_string(),
                    });
                }
                UnknownSchemaUri::Fallback => {
                    warnings.push(DialectWarning::UnknownSchemaUri {
                        uri: uri.to_string(),
                        fallback,
                    });
                    fallback
                }
            },
        },
    };
    let dialect: Dialect = settings
        .dialect_settings()
        .apply_overrides(Dialect::for_spec_version(spec_version));
    Ok(ResolvedDialect { dialect, warnings })
}

#[cfg(test)]
mod tests {
    use super::{
        InputFormat, JsonSchemaSettings, MetaschemaCheck, NullableRef, OperationSchemas,
        UnknownSchemaUri, resolve_dialect,
    };
    use crate::json_schema::SpecVersion;
    use crate::json_schema::dialect::{
        ContentMode, Dialect, DialectWarning, ExclusiveBounds, FormatMode, IntegerSemantics,
        RefSiblings, ResolvedDialect, UnknownFormats,
    };
    use crate::json_schema::error::JsonSchemaParseError;
    use crate::json_schema::json_schema::JsonSchema;

    fn schema_with_uri(uri: &str) -> JsonSchema {
        JsonSchema {
            schema: Some(uri.to_string()),
            ..JsonSchema::default()
        }
    }

    #[test]
    fn builder_default_disallow_is_false() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        assert!(!settings.disallow_unknown_fields);
    }

    #[test]
    fn builder_disallow_unknown_fields() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        assert!(settings.disallow_unknown_fields);
    }

    #[test]
    fn builder_forced_spec_version() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .build();
        assert_eq!(settings.forced_spec_version, Some(SpecVersion::Draft07));
    }

    #[test]
    fn builder_default_spec_version() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft07)
            .build();
        assert_eq!(settings.default_spec_version, Some(SpecVersion::Draft07));
    }

    #[test]
    fn builder_default_matches_default() {
        let expected: JsonSchemaSettings = JsonSchemaSettings::default();
        let actual: JsonSchemaSettings = JsonSchemaSettings::builder().build();
        assert_eq!(expected, actual);
    }

    #[test]
    fn builder_sets_every_option() {
        let expected: JsonSchemaSettings = JsonSchemaSettings {
            disallow_unknown_fields: true,
            forced_spec_version: Some(SpecVersion::Draft06),
            default_spec_version: Some(SpecVersion::Draft04),
            format_mode: Some(FormatMode::Annotation),
            content_mode: Some(ContentMode::Annotation),
            unknown_formats: Some(UnknownFormats::Reject),
            integer_semantics: Some(IntegerSemantics::Lexical),
            exclusive_bounds: Some(ExclusiveBounds::BooleanModifier),
            ref_siblings: Some(RefSiblings::Ignored),
            unknown_schema_uri: UnknownSchemaUri::Reject,
            metaschema_check: MetaschemaCheck::Validate,
            input_format: InputFormat::OpenApi,
            openapi_schema: Some("Pet".to_string()),
            openapi_document_uri: Some("file:///api/petstore.yaml".to_string()),
            openapi_nullable_ref: NullableRef::AllowsNull,
            openapi_operation_schemas: OperationSchemas::Included,
            lenient_refs: true,
            lenient_booleans: true,
            lenient_draft3_keywords: true,
        };
        let actual: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .forced_spec_version(SpecVersion::Draft06)
            .default_spec_version(SpecVersion::Draft04)
            .format_mode(FormatMode::Annotation)
            .content_mode(ContentMode::Annotation)
            .unknown_formats(UnknownFormats::Reject)
            .integer_semantics(IntegerSemantics::Lexical)
            .exclusive_bounds(ExclusiveBounds::BooleanModifier)
            .ref_siblings(RefSiblings::Ignored)
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .metaschema_check(MetaschemaCheck::Validate)
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Pet")
            .openapi_document_uri("file:///api/petstore.yaml")
            .openapi_nullable_ref(NullableRef::AllowsNull)
            .openapi_operation_schemas(OperationSchemas::Included)
            .lenient_refs(true)
            .lenient_booleans(true)
            .lenient_draft3_keywords(true)
            .build();
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_default_spec_version_applies_without_schema_uri() {
        let schema: JsonSchema = JsonSchema::default();
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft04)
            .build();
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft04),
            warnings: vec![],
        };
        let actual: ResolvedDialect = resolve_dialect(&schema, &settings).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_schema_uri_overrides_default_spec_version() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft04)
            .build();
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft07),
            warnings: vec![],
        };
        let actual: ResolvedDialect = resolve_dialect(&schema, &settings).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_unknown_schema_uri_falls_back_to_default_spec_version() {
        let schema: JsonSchema = schema_with_uri("https://example.com/custom-meta");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(SpecVersion::Draft06)
            .build();
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft06),
            warnings: vec![DialectWarning::UnknownSchemaUri {
                uri: "https://example.com/custom-meta".to_string(),
                fallback: SpecVersion::Draft06,
            }],
        };
        let actual: ResolvedDialect = resolve_dialect(&schema, &settings).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_forced_spec_version_wins_over_default_spec_version() {
        let schema: JsonSchema = JsonSchema::default();
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .default_spec_version(SpecVersion::Draft04)
            .build();
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft07),
            warnings: vec![],
        };
        let actual: ResolvedDialect = resolve_dialect(&schema, &settings).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_forced_spec_version_overrides_schema_uri() {
        let schema: JsonSchema = schema_with_uri("https://json-schema.org/draft/2020-12/schema");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft04)
            .build();
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft04),
            warnings: vec![],
        };
        let actual: ResolvedDialect = resolve_dialect(&schema, &settings).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_follows_schema_uri() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft07),
            warnings: vec![],
        };
        let actual: ResolvedDialect =
            resolve_dialect(&schema, &JsonSchemaSettings::default()).expect("resolve");
        assert_eq!(expected, actual);
    }

    /// Every draft's meta-schema URI is read with and without its empty fragment, even where
    /// unknown URIs are rejected.
    #[test]
    fn resolve_dialect_reads_each_schema_uri_with_or_without_its_empty_fragment() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .build();
        let cases: [(&str, SpecVersion); 10] = [
            (
                "http://json-schema.org/draft-04/schema",
                SpecVersion::Draft04,
            ),
            (
                "http://json-schema.org/draft-04/schema#",
                SpecVersion::Draft04,
            ),
            (
                "http://json-schema.org/draft-06/schema",
                SpecVersion::Draft06,
            ),
            (
                "http://json-schema.org/draft-06/schema#",
                SpecVersion::Draft06,
            ),
            (
                "http://json-schema.org/draft-07/schema",
                SpecVersion::Draft07,
            ),
            (
                "http://json-schema.org/draft-07/schema#",
                SpecVersion::Draft07,
            ),
            (
                "https://json-schema.org/draft/2019-09/schema",
                SpecVersion::Draft201909,
            ),
            (
                "https://json-schema.org/draft/2019-09/schema#",
                SpecVersion::Draft201909,
            ),
            (
                "https://json-schema.org/draft/2020-12/schema",
                SpecVersion::Draft202012,
            ),
            (
                "https://json-schema.org/draft/2020-12/schema#",
                SpecVersion::Draft202012,
            ),
        ];
        let expected: Vec<ResolvedDialect> = cases
            .iter()
            .map(|(_, version)| ResolvedDialect {
                dialect: Dialect::for_spec_version(*version),
                warnings: vec![],
            })
            .collect();
        let actual: Vec<ResolvedDialect> = cases
            .iter()
            .map(|(uri, _)| resolve_dialect(&schema_with_uri(uri), &settings).expect("resolve"))
            .collect();
        assert_eq!(expected, actual);
    }

    /// A trailing slash makes another URI, so it names no standard meta-schema.
    #[test]
    fn resolve_dialect_rejects_a_schema_uri_with_a_trailing_slash() {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .build();
        let actual: Result<ResolvedDialect, JsonSchemaParseError> = resolve_dialect(
            &schema_with_uri("http://json-schema.org/draft-07/schema/"),
            &settings,
        );
        assert!(matches!(
            actual,
            Err(JsonSchemaParseError::UnknownSchemaUri { ref uri }) if uri == "http://json-schema.org/draft-07/schema/"
        ));
    }

    #[test]
    fn resolve_dialect_defaults_to_2020_12_without_schema_uri() {
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft202012),
            warnings: vec![],
        };
        let actual: ResolvedDialect =
            resolve_dialect(&JsonSchema::default(), &JsonSchemaSettings::default())
                .expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_unknown_schema_uri_falls_back_with_warning() {
        let schema: JsonSchema = schema_with_uri("https://example.com/custom-meta");
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft202012),
            warnings: vec![DialectWarning::UnknownSchemaUri {
                uri: "https://example.com/custom-meta".to_string(),
                fallback: SpecVersion::Draft202012,
            }],
        };
        let actual: ResolvedDialect =
            resolve_dialect(&schema, &JsonSchemaSettings::default()).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_unknown_schema_uri_rejected_when_strict() {
        let schema: JsonSchema = schema_with_uri("https://example.com/custom-meta");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .build();
        let actual: Result<ResolvedDialect, JsonSchemaParseError> =
            resolve_dialect(&schema, &settings);
        assert!(matches!(
            actual,
            Err(JsonSchemaParseError::UnknownSchemaUri { ref uri }) if uri == "https://example.com/custom-meta"
        ));
    }

    #[test]
    fn resolve_dialect_unknown_schema_uri_ignored_when_spec_version_set() {
        let schema: JsonSchema = schema_with_uri("https://example.com/custom-meta");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft07)
            .unknown_schema_uri(UnknownSchemaUri::Reject)
            .build();
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft07),
            warnings: vec![],
        };
        let actual: ResolvedDialect = resolve_dialect(&schema, &settings).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_draft2_has_rules_of_its_own() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-02/schema#");
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft02),
            warnings: vec![],
        };
        let actual: ResolvedDialect =
            resolve_dialect(&schema, &JsonSchemaSettings::default()).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_draft3_has_rules_of_its_own() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-03/schema#");
        let expected: ResolvedDialect = ResolvedDialect {
            dialect: Dialect::for_spec_version(SpecVersion::Draft03),
            warnings: vec![],
        };
        let actual: ResolvedDialect =
            resolve_dialect(&schema, &JsonSchemaSettings::default()).expect("resolve");
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_format_mode_override_beats_draft_default() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .format_mode(FormatMode::Annotation)
            .build();
        let expected: FormatMode = FormatMode::Annotation;
        let actual: FormatMode = resolve_dialect(&schema, &settings)
            .expect("resolve")
            .dialect
            .format_mode;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_without_override_uses_draft_format_mode() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let expected: FormatMode = FormatMode::Assertion;
        let actual: FormatMode = resolve_dialect(&schema, &JsonSchemaSettings::default())
            .expect("resolve")
            .dialect
            .format_mode;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_content_mode_override_beats_draft_default() {
        let schema: JsonSchema = schema_with_uri("https://json-schema.org/draft/2020-12/schema");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .content_mode(ContentMode::Assertion)
            .build();
        let expected: ContentMode = ContentMode::Assertion;
        let actual: ContentMode = resolve_dialect(&schema, &settings)
            .expect("resolve")
            .dialect
            .content_mode;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_without_override_uses_draft_content_mode() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let expected: ContentMode = ContentMode::Assertion;
        let actual: ContentMode = resolve_dialect(&schema, &JsonSchemaSettings::default())
            .expect("resolve")
            .dialect
            .content_mode;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_integer_semantics_override_beats_draft_default() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-04/schema#");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .integer_semantics(IntegerSemantics::Numeric)
            .build();
        let expected: IntegerSemantics = IntegerSemantics::Numeric;
        let actual: IntegerSemantics = resolve_dialect(&schema, &settings)
            .expect("resolve")
            .dialect
            .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_without_override_uses_draft_integer_semantics() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-04/schema#");
        let expected: IntegerSemantics = IntegerSemantics::Lexical;
        let actual: IntegerSemantics = resolve_dialect(&schema, &JsonSchemaSettings::default())
            .expect("resolve")
            .dialect
            .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_exclusive_bounds_override_beats_draft_default() {
        let schema: JsonSchema = schema_with_uri("https://json-schema.org/draft/2020-12/schema");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .exclusive_bounds(ExclusiveBounds::BooleanModifier)
            .build();
        let expected: ExclusiveBounds = ExclusiveBounds::BooleanModifier;
        let actual: ExclusiveBounds = resolve_dialect(&schema, &settings)
            .expect("resolve")
            .dialect
            .exclusive_bounds;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_without_override_uses_draft_exclusive_bounds() {
        let schema: JsonSchema = schema_with_uri("https://json-schema.org/draft/2020-12/schema");
        let expected: ExclusiveBounds = ExclusiveBounds::Numeric;
        let actual: ExclusiveBounds = resolve_dialect(&schema, &JsonSchemaSettings::default())
            .expect("resolve")
            .dialect
            .exclusive_bounds;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_ref_siblings_override_beats_draft_default() {
        let schema: JsonSchema = schema_with_uri("https://json-schema.org/draft/2020-12/schema");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .ref_siblings(RefSiblings::Ignored)
            .build();
        let expected: RefSiblings = RefSiblings::Ignored;
        let actual: RefSiblings = resolve_dialect(&schema, &settings)
            .expect("resolve")
            .dialect
            .ref_siblings;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_ref_siblings_override_evaluates_in_draft_7() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .ref_siblings(RefSiblings::Evaluated)
            .build();
        let expected: RefSiblings = RefSiblings::Evaluated;
        let actual: RefSiblings = resolve_dialect(&schema, &settings)
            .expect("resolve")
            .dialect
            .ref_siblings;
        assert_eq!(expected, actual);
    }

    #[test]
    fn resolve_dialect_without_override_uses_draft_ref_siblings() {
        let schema: JsonSchema = schema_with_uri("http://json-schema.org/draft-07/schema#");
        let expected: RefSiblings = RefSiblings::Ignored;
        let actual: RefSiblings = resolve_dialect(&schema, &JsonSchemaSettings::default())
            .expect("resolve")
            .dialect
            .ref_siblings;
        assert_eq!(expected, actual);
    }
}
