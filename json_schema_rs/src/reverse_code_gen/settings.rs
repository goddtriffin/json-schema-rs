//! Settings for [`SchemaGenerator`](super::SchemaGenerator): which dialect the schema is written
//! in and how the document is laid out.

use super::transform::GenTransform;
use crate::json_schema::SpecVersion;
use std::fmt;

/// The JSON Schema dialect a generated schema is written in.
///
/// Each variant is a target the generator converts to exactly or refuses with a
/// [`ReverseCodeGenError::UnrepresentableKeyword`](super::ReverseCodeGenError) naming the keyword
/// the target cannot express; it never approximates. The one exception is `integer` in
/// [`OpenApi30`](Self::OpenApi30).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetDialect {
    /// JSON Schema draft-00: the draft-03 rewrite in draft-00's keywords (`optional` on each
    /// property not required, `requires`, `minimumCanEqual`, `maxDecimal`) and dot-delimited
    /// fragments (`#definitions.A`).
    Draft00,
    /// JSON Schema draft-01, whose keywords are draft-00's.
    Draft01,
    /// JSON Schema draft-02: draft-01 with `uniqueItems`, `divisibleBy` in place of
    /// `maxDecimal`, and slash-delimited fragments (`#definitions/A`).
    Draft02,
    /// JSON Schema draft-03: the draft-04 document, rewritten in draft-03's keywords (`extends`,
    /// `disallow`, `divisibleBy`, a schema in `type`, a boolean `required` on each property).
    Draft03,
    /// JSON Schema draft-04.
    Draft04,
    /// JSON Schema draft-05, which only edited draft-04's text and published no metaschema of
    /// its own: the draft-04 document, `$schema` included.
    Draft05,
    /// JSON Schema draft-06.
    Draft06,
    /// JSON Schema draft-07.
    Draft07,
    /// JSON Schema 2019-09.
    Draft201909,
    /// JSON Schema 2020-12, the default.
    Draft202012,
    /// The Schema Object of `OpenAPI` 3.0: a draft-04 based subset with `nullable`.
    ///
    /// `"type": "integer"` is kept, so client generators emit integer types. Before `OpenAPI`
    /// 3.0.4, `integer` excludes a number written with a fraction or exponent, so a validator that
    /// follows 3.0.0 to 3.0.3 rejects `1.0`, which 3.0.4 and every later dialect accept.
    OpenApi30,
    /// The Schema Object of `OpenAPI` 3.1: JSON Schema 2020-12 in an `OpenAPI` document layout.
    OpenApi31,
}

impl TargetDialect {
    /// The draft whose keyword table and rules the target follows, or `None` for `OpenAPI` 3.0,
    /// which has its own table.
    pub(super) fn spec_version(self) -> Option<SpecVersion> {
        match self {
            TargetDialect::Draft00
            | TargetDialect::Draft01
            | TargetDialect::Draft02
            | TargetDialect::Draft03
            | TargetDialect::Draft04
            | TargetDialect::Draft05 => Some(SpecVersion::Draft04),
            TargetDialect::Draft06 => Some(SpecVersion::Draft06),
            TargetDialect::Draft07 => Some(SpecVersion::Draft07),
            TargetDialect::Draft201909 => Some(SpecVersion::Draft201909),
            TargetDialect::Draft202012 | TargetDialect::OpenApi31 => Some(SpecVersion::Draft202012),
            TargetDialect::OpenApi30 => None,
        }
    }

    /// The `$schema` URI a document in this dialect carries; none for `OpenAPI` documents, whose
    /// dialect the document itself declares.
    pub(super) fn schema_uri(self) -> Option<&'static str> {
        match self {
            TargetDialect::OpenApi30 | TargetDialect::OpenApi31 => None,
            TargetDialect::Draft00 => Some(SpecVersion::Draft00.schema_uri()),
            TargetDialect::Draft01 => Some(SpecVersion::Draft01.schema_uri()),
            TargetDialect::Draft02 => Some(SpecVersion::Draft02.schema_uri()),
            TargetDialect::Draft03 => Some(SpecVersion::Draft03.schema_uri()),
            _ => self.spec_version().map(SpecVersion::schema_uri),
        }
    }

    /// The JSON Pointer of the container the dialect keeps definitions in.
    pub(super) fn default_definitions_path(self) -> &'static str {
        match self {
            TargetDialect::Draft00
            | TargetDialect::Draft01
            | TargetDialect::Draft02
            | TargetDialect::Draft03
            | TargetDialect::Draft04
            | TargetDialect::Draft05
            | TargetDialect::Draft06
            | TargetDialect::Draft07 => "/definitions",
            TargetDialect::Draft201909 | TargetDialect::Draft202012 => "/$defs",
            TargetDialect::OpenApi30 | TargetDialect::OpenApi31 => "/components/schemas",
        }
    }

    /// Whether building as 2020-12 needs a conversion pass for this target.
    pub(super) fn needs_conversion(self) -> bool {
        !matches!(self, TargetDialect::Draft202012 | TargetDialect::OpenApi31)
    }

    /// The target whose conversion writes this one's document: draft-04 for drafts 00 to 03
    /// (which then rewrite it, see [`super::draft_03`]) and draft-05; else the target itself.
    pub(super) fn converted_as(self) -> TargetDialect {
        match self {
            TargetDialect::Draft00
            | TargetDialect::Draft01
            | TargetDialect::Draft02
            | TargetDialect::Draft03
            | TargetDialect::Draft05 => TargetDialect::Draft04,
            _ => self,
        }
    }
}

impl fmt::Display for TargetDialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TargetDialect::Draft00 => "draft-00",
            TargetDialect::Draft01 => "draft-01",
            TargetDialect::Draft02 => "draft-02",
            TargetDialect::Draft03 => "draft-03",
            TargetDialect::Draft04 => "draft-04",
            TargetDialect::Draft05 => "draft-05",
            TargetDialect::Draft06 => "draft-06",
            TargetDialect::Draft07 => "draft-07",
            TargetDialect::Draft201909 => "2019-09",
            TargetDialect::Draft202012 => "2020-12",
            TargetDialect::OpenApi30 => "OpenAPI 3.0",
            TargetDialect::OpenApi31 => "OpenAPI 3.1",
        })
    }
}

/// What a generated document's root `$schema` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum MetaSchema {
    /// The target dialect's own metaschema URI; none for `OpenAPI` targets.
    #[default]
    FollowDialect,
    /// This URI, which must be absolute.
    Uri(String),
    /// No `$schema`.
    Omit,
}

/// The `format` a number type carries.
///
/// JSON Schema defines no `format` for numbers; these are the vocabularies other tools read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumberFormats {
    /// `OpenAPI`'s: `i8`, `i16`, `i32`, `u8` and `u16` are `int32`; `i64` and `u32` are `int64`;
    /// `f32` is `float`; `f64` is `double`. `u64` has none.
    OpenApi,
    /// schemars': `int8`, `int16`, `int32`, `int64`, `uint8`, `uint16`, `uint32`, `uint64`,
    /// `float` and `double`.
    Schemars,
}

/// Whether the objects generated from structs and struct variants accept keys their type does not
/// have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdditionalProperties {
    /// They reject them, as if each type had `#[serde(deny_unknown_fields)]`.
    ///
    /// A struct with `#[serde(flatten)]` fields is closed once, over its own keys and the
    /// flattened ones. Maps stay open, and so does an object a map or a hand-written
    /// [`ToJsonSchema`](super::ToJsonSchema) type is flattened into. A type's own
    /// `extend("additionalProperties" = ..)` wins.
    Deny,
}

/// Which side of serde the schema of a Rust type describes, where the type's attributes make them
/// differ.
///
/// # Example
///
/// ```
/// use json_schema_rs::{
///     Contract, GeneratedSchemaResult, ReverseCodeGenSettings, SchemaGenerator,
/// };
/// use json_schema_rs_macro::ToJsonSchema;
///
/// #[derive(serde::Serialize, ToJsonSchema)]
/// struct User {
///     #[serde(rename(serialize = "userName", deserialize = "user_name"))]
///     name: String,
///     nickname: Option<String>,
/// }
///
/// let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
///     contract: Some(Contract::Serialize),
///     ..Default::default()
/// };
/// let schema: GeneratedSchemaResult = SchemaGenerator::new(settings).into_root_schema_for::<User>();
/// let expected: serde_json::Value = serde_json::json!({
///     "$schema": "https://json-schema.org/draft/2020-12/schema",
///     "type": "object",
///     "properties": {
///         "nickname": {"type": ["null", "string"]},
///         "userName": {"type": "string"}
///     },
///     "required": ["userName", "nickname"]
/// });
/// let actual: serde_json::Value = serde_json::to_value(&schema.unwrap()).unwrap();
/// assert_eq!(expected, actual);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Contract {
    /// What `Deserialize` accepts.
    Deserialize,
    /// What `Serialize` writes.
    Serialize,
}

/// Whether the rules that the `validator` and `garde` crates check are part of the schema.
///
/// # Example
///
/// ```
/// use json_schema_rs::{
///     GeneratedSchemaResult, ReverseCodeGenSettings, SchemaGenerator, ValidationAttributes,
/// };
/// use json_schema_rs_macro::ToJsonSchema;
///
/// // `validator::Validate` would be derived too.
/// #[derive(ToJsonSchema)]
/// struct Signup {
///     #[validate(length(min = 1), email)]
///     email: String,
/// }
///
/// let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
///     validation_attributes: Some(ValidationAttributes::Read),
///     ..Default::default()
/// };
/// let schema: GeneratedSchemaResult = SchemaGenerator::new(settings).into_root_schema_for::<Signup>();
/// let expected: serde_json::Value = serde_json::json!({
///     "$schema": "https://json-schema.org/draft/2020-12/schema",
///     "type": "object",
///     "properties": {
///         "email": {"type": "string", "minLength": 1, "format": "email"}
///     },
///     "required": ["email"]
/// });
/// let actual: serde_json::Value = serde_json::to_value(&schema.unwrap()).unwrap();
/// assert_eq!(expected, actual);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValidationAttributes {
    /// The `#[validate(...)]` and `#[garde(...)]` rules on the fields of derived types become the
    /// constraints that say the same, or the nearest looser ones.
    ///
    /// A value those crates accept is not rejected, with two exceptions: `format: "email"` is narrower
    /// than their rule where a JSON Schema validator asserts it, and a type's own rules also apply
    /// in a field without `nested` or `dive`. A rule without a constraint is left out, and a
    /// `#[json_schema(...)]` key replaces the rules' value of the same keyword.
    Read,
}

/// How a [`SchemaGenerator`](super::SchemaGenerator) writes its document.
///
/// [`Default`] is the spec-exact output: JSON Schema 2020-12 with the definitions in `$defs`.
///
/// # Example
///
/// Writing a schema as draft-07 (the schemars `draft07()` generator):
///
/// ```
/// use json_schema_rs::reverse_code_gen::{ReverseCodeGenSettings, TargetDialect};
/// use json_schema_rs::{GeneratedSchemaResult, SchemaGenerator};
///
/// let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
///     dialect: Some(TargetDialect::Draft07),
///     ..Default::default()
/// };
/// let schema: GeneratedSchemaResult = SchemaGenerator::new(settings).into_root_schema_for::<Vec<String>>();
/// let expected: String = r#"{"$schema":"http://json-schema.org/draft-07/schema#","items":{"type":"string"},"type":"array"}"#.to_string();
/// let actual: String = serde_json::to_string(&schema.unwrap()).unwrap();
/// assert_eq!(expected, actual);
/// ```
#[derive(Debug, Clone, Default)]
pub struct ReverseCodeGenSettings {
    /// The dialect to write. `None` is JSON Schema 2020-12.
    pub dialect: Option<TargetDialect>,

    /// A JSON Pointer to the document root's definitions: `/$defs` (2019-09 and later),
    /// `/definitions` (drafts 00 to 07) or `/components/schemas` (`OpenAPI`) when `None`. One
    /// leading `#` and one trailing `/` are ignored, so `#/components/schemas/` is
    /// `/components/schemas`. Every `$ref` to a definition is written to match, as a URI fragment:
    /// `/x y` is `#/x%20y/..`.
    pub definitions_path: Option<String>,

    /// Write each named type's schema where it is used instead of in the definitions, keeping a
    /// `$ref` and a definition only for a type that refers back to itself. Types with `$id` are
    /// schema resources and are never inlined.
    pub inline_subschemas: bool,

    /// What the root `$schema` says.
    pub meta_schema: MetaSchema,

    /// The `format` number types carry. `None` writes none.
    pub number_formats: Option<NumberFormats>,

    /// Give each branch of an untagged enum, and of a `#[serde(untagged)]` variant, the variant's
    /// serde name as its `title`. A branch that has a title keeps it.
    pub untagged_enum_variant_titles: bool,

    /// Whether objects accept unknown keys. `None` follows serde: they do, unless the type has
    /// `#[serde(deny_unknown_fields)]`.
    pub additional_properties: Option<AdditionalProperties>,

    /// Whether the schemas describe what serde reads or what it writes. `None` is
    /// [`Contract::Deserialize`].
    pub contract: Option<Contract>,

    /// Whether `#[validate(...)]` and `#[garde(...)]` rules constrain the schema. `None` leaves them
    /// out: serde does not run them, so it reads and writes values that break them.
    pub validation_attributes: Option<ValidationAttributes>,

    /// Rewrites of the finished document, in order (see [`super::transform`]): each runs on the
    /// document in the target dialect, once on the root (its definitions taken out) and once
    /// on each definition (those nested in a schema resource too). They change what
    /// [`GeneratedSchema::to_value`] and the [`Serialize`](serde::Serialize) impl write, not the
    /// 2020-12 model of [`GeneratedSchema::schema`]. None by default.
    ///
    /// [`GeneratedSchema::to_value`]: super::GeneratedSchema::to_value
    /// [`GeneratedSchema::schema`]: super::GeneratedSchema::schema
    pub transforms: Vec<Box<dyn GenTransform>>,
}

impl ReverseCodeGenSettings {
    /// Starts a builder with every setting at its default.
    #[must_use]
    pub fn builder() -> ReverseCodeGenSettingsBuilder {
        ReverseCodeGenSettingsBuilder::default()
    }

    /// The dialect the generator builds and converts for: [`ReverseCodeGenSettings::written`],
    /// or draft-04 for the targets converted through it ([`TargetDialect::converted_as`]).
    pub(super) fn target(&self) -> TargetDialect {
        self.written().converted_as()
    }

    /// The dialect written: [`ReverseCodeGenSettings::dialect`], or 2020-12.
    pub(super) fn written(&self) -> TargetDialect {
        self.dialect.unwrap_or(TargetDialect::Draft202012)
    }
}

/// Builder for [`ReverseCodeGenSettings`].
#[derive(Debug, Clone, Default)]
pub struct ReverseCodeGenSettingsBuilder {
    settings: ReverseCodeGenSettings,
}

impl ReverseCodeGenSettingsBuilder {
    /// Sets [`ReverseCodeGenSettings::dialect`].
    #[must_use]
    pub fn dialect(mut self, value: TargetDialect) -> Self {
        self.settings.dialect = Some(value);
        self
    }

    /// Sets [`ReverseCodeGenSettings::definitions_path`].
    #[must_use]
    pub fn definitions_path(mut self, value: impl Into<String>) -> Self {
        self.settings.definitions_path = Some(value.into());
        self
    }

    /// Sets [`ReverseCodeGenSettings::inline_subschemas`].
    #[must_use]
    pub fn inline_subschemas(mut self, value: bool) -> Self {
        self.settings.inline_subschemas = value;
        self
    }

    /// Sets [`ReverseCodeGenSettings::meta_schema`].
    #[must_use]
    pub fn meta_schema(mut self, value: MetaSchema) -> Self {
        self.settings.meta_schema = value;
        self
    }

    /// Sets [`ReverseCodeGenSettings::number_formats`].
    #[must_use]
    pub fn number_formats(mut self, value: NumberFormats) -> Self {
        self.settings.number_formats = Some(value);
        self
    }

    /// Sets [`ReverseCodeGenSettings::untagged_enum_variant_titles`].
    #[must_use]
    pub fn untagged_enum_variant_titles(mut self, value: bool) -> Self {
        self.settings.untagged_enum_variant_titles = value;
        self
    }

    /// Sets [`ReverseCodeGenSettings::additional_properties`].
    #[must_use]
    pub fn additional_properties(mut self, value: AdditionalProperties) -> Self {
        self.settings.additional_properties = Some(value);
        self
    }

    /// Sets [`ReverseCodeGenSettings::contract`].
    #[must_use]
    pub fn contract(mut self, value: Contract) -> Self {
        self.settings.contract = Some(value);
        self
    }

    /// Sets [`ReverseCodeGenSettings::validation_attributes`].
    #[must_use]
    pub fn validation_attributes(mut self, value: ValidationAttributes) -> Self {
        self.settings.validation_attributes = Some(value);
        self
    }

    /// Appends `transform` to [`ReverseCodeGenSettings::transforms`].
    #[must_use]
    pub fn transform(mut self, transform: impl GenTransform) -> Self {
        self.settings.transforms.push(Box::new(transform));
        self
    }

    /// Builds the settings. Any setting not set keeps its default.
    #[must_use]
    pub fn build(self) -> ReverseCodeGenSettings {
        self.settings
    }
}

#[cfg(test)]
mod tests {
    use super::super::transform::RemoveRefSiblings;
    use super::*;

    #[test]
    fn default_settings_write_2020_12() {
        let expected: TargetDialect = TargetDialect::Draft202012;
        let actual: TargetDialect = ReverseCodeGenSettings::default().target();
        assert_eq!(expected, actual);
    }

    #[test]
    fn builder_sets_every_setting() {
        // The settings hold boxed transforms, which have no equality: compared as written.
        let expected: String = format!(
            "{:?}",
            ReverseCodeGenSettings {
                dialect: Some(TargetDialect::Draft07),
                definitions_path: Some("/x/y".to_string()),
                inline_subschemas: true,
                meta_schema: MetaSchema::Omit,
                number_formats: Some(NumberFormats::OpenApi),
                untagged_enum_variant_titles: true,
                additional_properties: Some(AdditionalProperties::Deny),
                contract: Some(Contract::Serialize),
                validation_attributes: Some(ValidationAttributes::Read),
                transforms: vec![Box::new(RemoveRefSiblings)],
            }
        );
        let actual: String = format!(
            "{:?}",
            ReverseCodeGenSettings::builder()
                .dialect(TargetDialect::Draft07)
                .definitions_path("/x/y")
                .inline_subschemas(true)
                .meta_schema(MetaSchema::Omit)
                .number_formats(NumberFormats::OpenApi)
                .untagged_enum_variant_titles(true)
                .additional_properties(AdditionalProperties::Deny)
                .contract(Contract::Serialize)
                .validation_attributes(ValidationAttributes::Read)
                .transform(RemoveRefSiblings)
                .build()
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn builder_without_calls_builds_the_default() {
        let expected: String = format!("{:?}", ReverseCodeGenSettings::default());
        let actual: String = format!("{:?}", ReverseCodeGenSettings::builder().build());
        assert_eq!(expected, actual);
    }

    #[test]
    fn settings_clone_their_transforms() {
        let settings: ReverseCodeGenSettings = ReverseCodeGenSettings::builder()
            .transform(RemoveRefSiblings)
            .build();
        let expected: String =
            "[json_schema_rs::reverse_code_gen::transform::RemoveRefSiblings]".to_string();
        let actual: String = format!("{:?}", settings.clone().transforms);
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_definitions_paths_follow_the_dialect() {
        let expected: Vec<&str> = vec![
            "/definitions",
            "/definitions",
            "/definitions",
            "/definitions",
            "/definitions",
            "/definitions",
            "/definitions",
            "/definitions",
            "/$defs",
            "/$defs",
            "/components/schemas",
            "/components/schemas",
        ];
        let actual: Vec<&str> = [
            TargetDialect::Draft00,
            TargetDialect::Draft01,
            TargetDialect::Draft02,
            TargetDialect::Draft03,
            TargetDialect::Draft04,
            TargetDialect::Draft05,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
            TargetDialect::OpenApi30,
            TargetDialect::OpenApi31,
        ]
        .into_iter()
        .map(TargetDialect::default_definitions_path)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_uris_follow_the_dialect_and_openapi_has_none() {
        let expected: Vec<Option<&str>> = vec![
            Some("http://json-schema.org/draft-00/hyper-schema#"),
            Some("http://json-schema.org/draft-01/hyper-schema#"),
            Some("http://json-schema.org/draft-02/hyper-schema#"),
            Some("http://json-schema.org/draft-03/schema#"),
            Some("http://json-schema.org/draft-04/schema#"),
            Some("http://json-schema.org/draft-04/schema#"),
            Some("http://json-schema.org/draft-06/schema#"),
            Some("http://json-schema.org/draft-07/schema#"),
            Some("https://json-schema.org/draft/2019-09/schema"),
            Some("https://json-schema.org/draft/2020-12/schema"),
            None,
            None,
        ];
        let actual: Vec<Option<&str>> = [
            TargetDialect::Draft00,
            TargetDialect::Draft01,
            TargetDialect::Draft02,
            TargetDialect::Draft03,
            TargetDialect::Draft04,
            TargetDialect::Draft05,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
            TargetDialect::OpenApi30,
            TargetDialect::OpenApi31,
        ]
        .into_iter()
        .map(TargetDialect::schema_uri)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn dialect_display_names_the_dialect() {
        let expected: Vec<String> = vec![
            "draft-00".to_string(),
            "draft-01".to_string(),
            "draft-02".to_string(),
            "draft-03".to_string(),
            "draft-04".to_string(),
            "draft-05".to_string(),
            "draft-06".to_string(),
            "draft-07".to_string(),
            "2019-09".to_string(),
            "2020-12".to_string(),
            "OpenAPI 3.0".to_string(),
            "OpenAPI 3.1".to_string(),
        ];
        let actual: Vec<String> = [
            TargetDialect::Draft00,
            TargetDialect::Draft01,
            TargetDialect::Draft02,
            TargetDialect::Draft03,
            TargetDialect::Draft04,
            TargetDialect::Draft05,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
            TargetDialect::OpenApi30,
            TargetDialect::OpenApi31,
        ]
        .into_iter()
        .map(|dialect: TargetDialect| dialect.to_string())
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn drafts_00_to_03_and_draft_05_are_converted_as_draft_04() {
        let expected: Vec<TargetDialect> = vec![
            TargetDialect::Draft04,
            TargetDialect::Draft04,
            TargetDialect::Draft04,
            TargetDialect::Draft04,
            TargetDialect::Draft04,
            TargetDialect::Draft04,
            TargetDialect::Draft07,
        ];
        let actual: Vec<TargetDialect> = [
            TargetDialect::Draft00,
            TargetDialect::Draft01,
            TargetDialect::Draft02,
            TargetDialect::Draft03,
            TargetDialect::Draft04,
            TargetDialect::Draft05,
            TargetDialect::Draft07,
        ]
        .into_iter()
        .map(TargetDialect::converted_as)
        .collect();
        assert_eq!(expected, actual);
    }
}
