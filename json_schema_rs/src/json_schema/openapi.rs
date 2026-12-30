//! `OpenAPI` 3.x documents read as JSON Schema ([`InputFormat::OpenApi`]): the JSON Schema
//! document an `OpenAPI` document's `components/schemas` stand for (DESIGN.md, *`OpenAPI` input*).

use super::dialect::{Dialect, IntegerSemantics, RefSiblings, ResolvedDialect, SubschemaPosition};
use super::error::{JsonSchemaParseError, JsonSchemaParseErrors, OpenApiError};
use super::json_schema::{JsonSchema, Schema};
use super::registry::{Uri, parse_uri, resolve_ref, resolve_uri};
use super::settings::{
    InputFormat, JsonSchemaSettings, NullableRef, OperationSchemas, resolve_dialect_for_uri,
};
use super::spec_version::SpecVersion;
use crate::json_pointer::{JsonPointer, decode_token, fragment_to_pointer, push_uri_fragment};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

/// `$schema` of a document converted from `OpenAPI` 3.0.
const DRAFT_04_URI: &str = "http://json-schema.org/draft-04/schema#";

/// `$schema` of a document converted from `OpenAPI` 3.1 or 3.2 without its own JSON Schema dialect.
const DRAFT_2020_12_URI: &str = "https://json-schema.org/draft/2020-12/schema";

/// The start of every `OpenAPI` URI (`https://spec.openapis.org/oas/3.1/dialect/base`).
const OPENAPI_URI_PREFIX: &str = "https://spec.openapis.org/oas/";

/// Whether `uri` names an `OpenAPI` dialect (`https://spec.openapis.org/oas/<version>/dialect/<id>`,
/// e.g. `.../oas/3.1/dialect/base`): Draft 2020-12 with `OpenAPI`'s annotation keywords. The
/// other `OpenAPI` URIs (the base vocabulary `.../oas/3.1/vocab/base`, its meta-schema
/// `.../oas/3.1/meta/base`, the document schemas `.../oas/3.1/schema/...`) are not dialects.
fn is_openapi_dialect(uri: &str) -> bool {
    uri.strip_prefix(OPENAPI_URI_PREFIX)
        .and_then(|rest| rest.split('/').nth(1))
        .is_some_and(|segment| segment == "dialect")
}

/// The fragment of a reference to the `components/schemas` object.
const COMPONENTS_SCHEMAS: &str = "#/components/schemas";

/// The fragment of a reference into the `components` object.
const COMPONENTS: &str = "#/components";

/// The fields of a Path Item Object that hold an Operation Object (OAS 3.0.3 §4.7.9; OAS 3.2
/// §4.10.1 adds `query`), in the order their schemas are read.
const METHODS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

/// The `OpenAPI` 3.0 Schema Object's fields that draft 4 does not define (OAS 3.0.3 §4.7.24,
/// *Fixed Fields*).
const OPENAPI_30_KEYWORDS: [&str; 8] = [
    "nullable",
    "discriminator",
    "readOnly",
    "writeOnly",
    "xml",
    "externalDocs",
    "example",
    "deprecated",
];

/// The keywords of the `OpenAPI` 3.1 and 3.2 base vocabulary (OAS 3.1.0 §4.8.24.2 *Fixed Fields*,
/// `https://spec.openapis.org/oas/3.1/vocab/base`), which Draft 2020-12 does not define.
const OPENAPI_31_KEYWORDS: [&str; 4] = ["discriminator", "xml", "externalDocs", "example"];

/// The keys an `OpenAPI` Schema Object holds beside its JSON Schema keywords, which strict parsing
/// ([`JsonSchemaSettings::disallow_unknown_fields`]) accepts in a converted document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenApiKeywords {
    /// `OpenAPI` 3.0: [`OPENAPI_30_KEYWORDS`] and `x-` extensions.
    Oas30,
    /// `OpenAPI` 3.1 and 3.2 in the `OpenAPI` dialect: [`OPENAPI_31_KEYWORDS`] and `x-`
    /// extensions.
    Oas31,
    /// `OpenAPI` 3.1 and 3.2 whose `jsonSchemaDialect` is another dialect: none, as that dialect
    /// does not include the `OpenAPI` base vocabulary.
    None,
}

impl OpenApiKeywords {
    /// Whether `key` is an `OpenAPI` keyword or extension here.
    pub(crate) fn allows(self, key: &str) -> bool {
        match self {
            OpenApiKeywords::Oas30 => key.starts_with("x-") || OPENAPI_30_KEYWORDS.contains(&key),
            OpenApiKeywords::Oas31 => key.starts_with("x-") || OPENAPI_31_KEYWORDS.contains(&key),
            OpenApiKeywords::None => false,
        }
    }
}

/// The definitions that hold the same schema as another, a response's that several operations
/// share.
#[derive(Debug, Default)]
pub(crate) struct Copies {
    /// Each one's name, and the name of the definition that holds the schema.
    first: BTreeMap<String, String>,
    /// Each definition that has copies, and the index of its last one among all definitions.
    last_use: HashMap<String, usize>,
}

impl Copies {
    pub(crate) fn is_empty(&self) -> bool {
        self.first.is_empty()
    }

    /// The definition that holds the schema of definition `name`: another one if it is a copy.
    fn holder<'a>(&'a self, name: &'a String) -> &'a String {
        self.first.get(name).unwrap_or(name)
    }

    /// Adds each copy to `definitions`, which hold every schema to copy
    /// ([`Converted::definitions_to_copy`]).
    pub(crate) fn add_to(&self, definitions: &mut BTreeMap<String, Schema>) {
        for (name, first) in &self.first {
            if let Some(copy) = definitions.get(first).cloned() {
                definitions.insert(name.clone(), copy);
            }
        }
    }
}

/// An `OpenAPI` document read as JSON Schema ([`to_json_schema`]).
#[derive(Debug)]
pub(crate) struct Converted {
    /// The JSON Schema document, without [`Converted::copies`].
    pub(crate) document: Value,
    /// The definitions [`Converted::document`] lacks, which add as much as the document's size
    /// for each operation. They are added to the parsed model
    /// ([`Converted::definitions_to_copy`]), or, when that is not possible or the document has
    /// errors (each is reported at each use), before it is parsed again
    /// ([`Converted::add_copies_to_document`]).
    pub(crate) copies: Copies,
    /// The names of all definitions in their order, when there are copies.
    names: Vec<String>,
    /// The settings to parse [`Converted::document`] with: JSON Schema input.
    pub(crate) settings: JsonSchemaSettings,
    /// The `OpenAPI` keywords strict parsing accepts in [`Converted::document`].
    pub(crate) keywords: OpenApiKeywords,
    /// Where each definition of [`Converted::document`] was in the `OpenAPI` document.
    pub(crate) locations: Locations,
    /// The root's [`JsonSchemaSettings::openapi_nullable_ref`].
    pub(crate) nullable_ref: NullableRef,
}

impl Converted {
    /// The definitions of `schema`, parsed from [`Converted::document`], when
    /// [`Copies::add_to`] can add each copy to them. `None` when one of the schemas to copy is
    /// not there: under a `$schema` whose keywords only its metaschema tells, a definition that is
    /// no schema (`null`) leaves the whole container unparsed.
    pub(crate) fn definitions_to_copy<'a>(
        &self,
        schema: &'a mut Schema,
    ) -> Option<&'a mut BTreeMap<String, Schema>> {
        let object: &mut JsonSchema = schema.as_object_mut()?;
        let definitions: &mut BTreeMap<String, Schema> = if self.locations.container == DEFINITIONS
        {
            object.definitions.as_mut()?
        } else {
            object.defs.as_mut()?
        };
        self.copies
            .last_use
            .keys()
            .all(|first| definitions.contains_key(first))
            .then_some(definitions)
    }

    /// Adds the definitions of [`Converted::copies`] to [`Converted::document`].
    pub(crate) fn add_copies_to_document(&mut self) {
        if self.copies.is_empty() {
            return;
        }
        let Some(Value::Object(definitions)) = self.document.get_mut(self.locations.container)
        else {
            debug_assert!(
                false,
                "the definition each copy is made from is in the document"
            );
            return;
        };
        let mut all: Map<String, Value> = Map::new();
        for name in std::mem::take(&mut self.names) {
            let definition: Option<Value> = match self.copies.first.get(&name) {
                Some(first) => all.get(first).cloned(),
                None => definitions.remove(&name),
            };
            debug_assert!(definition.is_some(), "no definition named {name:?}");
            if let Some(definition) = definition {
                all.insert(name, definition);
            }
        }
        *definitions = all;
        self.copies = Copies::default();
    }
}

/// Where each definition of a converted document was in the `OpenAPI` document
/// (`/definitions/Pet` was `/components/schemas/Pet`), so a parse error names the location the
/// user wrote.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Locations {
    /// The root keyword the definitions are under (`definitions` or `$defs`).
    container: &'static str,
    /// Each definition's key, and the segments of its pointer in the `OpenAPI` document.
    origins: BTreeMap<String, Vec<String>>,
    /// [`Locations::origins`] the other way: each origin's segments, and the definition's key.
    keys: BTreeMap<Vec<String>, String>,
}

impl Locations {
    /// Each component in `schemas` at `/components/schemas/<name>`.
    fn of_components(container: &'static str, schemas: &Map<String, Value>) -> Self {
        let origins: BTreeMap<String, Vec<String>> = schemas
            .keys()
            .map(|name| {
                let origin: Vec<String> = vec![
                    "components".to_string(),
                    "schemas".to_string(),
                    name.clone(),
                ];
                (name.clone(), origin)
            })
            .collect();
        let keys: BTreeMap<Vec<String>, String> = origins
            .iter()
            .map(|(name, origin)| (origin.clone(), name.clone()))
            .collect();
        Self {
            container,
            origins,
            keys,
        }
    }

    /// Records that definition `name` was at `origin` in the `OpenAPI` document.
    fn insert(&mut self, name: String, origin: Vec<String>) {
        self.keys.insert(origin.clone(), name.clone());
        self.origins.insert(name, origin);
    }

    /// `pointer` (segments into the `OpenAPI` document as written) as segments into the
    /// converted document: one at or below a definition's origin starts at the definition
    /// instead (`/components/schemas/Pet/properties` is `/definitions/Pet/properties`), the
    /// inverse of [`Locations::restore`]. `None` when no definition holds it (the converted
    /// document dropped that part).
    fn convert(&self, pointer: &[String]) -> Option<Vec<String>> {
        // Origins never nest (no definition is hoisted from inside another), so at most one
        // prefix of `pointer` is an origin.
        (1..=pointer.len()).rev().find_map(|length| {
            let (origin, rest) = pointer.split_at(length);
            let key: &String = self.keys.get(origin)?;
            Some(
                [self.container.to_string(), key.clone()]
                    .into_iter()
                    .chain(rest.iter().cloned())
                    .collect(),
            )
        })
    }

    /// `reference`, written in a document a `$ref` loaded and resolved to `resolved`, with its
    /// fragment moved to where the converted root (at `root_uri`) holds the schema, when it is a
    /// pointer into the root that the conversion moved (`api.json#/components/schemas/Pet` is
    /// `api.json#/definitions/Pet`, and an operation schema's `#/paths/...` the definition it was
    /// hoisted to). The part before `#` stays as written. `None` for any other reference.
    fn convert_reference(&self, root_uri: &Uri, reference: &str, resolved: &Uri) -> Option<String> {
        let (written, fragment) = reference.split_once('#')?;
        if resolved.strip_fragment().normalize() != root_uri.strip_fragment().normalize() {
            return None;
        }
        let pointer: JsonPointer =
            JsonPointer::try_from(fragment_to_pointer(fragment)?.as_ref()).ok()?;
        let segments: Vec<String> = pointer.segments().map(str::to_string).collect();
        let converted: Vec<String> = self.convert(&segments)?;
        let mut moved: String = format!("{written}#");
        push_uri_fragment(converted.iter().map(String::as_str), &mut moved);
        Some(moved)
    }

    /// `pointer` (into the converted document) as a pointer into the `OpenAPI` document: one
    /// below a definition starts at the definition's origin instead, any other is unchanged.
    pub(crate) fn restore(&self, pointer: &JsonPointer) -> JsonPointer {
        let mut segments = pointer.segments();
        if segments.next() != Some(self.container) {
            return pointer.clone();
        }
        let Some(origin) = segments.next().and_then(|key| self.origins.get(key)) else {
            return pointer.clone();
        };
        JsonPointer::from_segments(origin.iter().map(String::as_str).chain(segments))
    }

    /// `errors` with each location pointing into the `OpenAPI` document ([`Locations::restore`]).
    pub(crate) fn restore_errors(&self, errors: JsonSchemaParseErrors) -> JsonSchemaParseErrors {
        errors.map(|error| match error {
            JsonSchemaParseError::UnknownField { key, path } => {
                JsonSchemaParseError::UnknownField {
                    key,
                    path: self.restore(&path),
                }
            }
            JsonSchemaParseError::InvalidKeywordValue {
                keyword,
                path,
                value,
                expected,
            } => JsonSchemaParseError::InvalidKeywordValue {
                keyword,
                path: self.restore(&path),
                value,
                expected,
            },
            JsonSchemaParseError::BooleanSubschema {
                keyword,
                path,
                value,
                expected,
            } => JsonSchemaParseError::BooleanSubschema {
                keyword,
                path: self.restore(&path),
                value,
                expected,
            },
            JsonSchemaParseError::DepthLimitExceeded { limit, path } => {
                JsonSchemaParseError::DepthLimitExceeded {
                    limit,
                    path: self.restore(&path),
                }
            }
            JsonSchemaParseError::Metaschema(failure) => {
                let restored: JsonPointer = self.restore(failure.instance_location());
                JsonSchemaParseError::Metaschema(Box::new(failure.with_instance_location(restored)))
            }
            other => other,
        })
    }
}

/// What a root parsed from an `OpenAPI` document ([`InputFormat::OpenApi`]) keeps of it, held in
/// [`JsonSchema::openapi`](super::JsonSchema::openapi): where each of the root's definitions was
/// in the `OpenAPI` document, so a validation error's `absoluteKeywordLocation` names the
/// location the user wrote (`#/components/schemas/Pet/...`, not `#/definitions/Pet/...`), and
/// how a document a `$ref` loads from it is read. Opaque; set only by parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiSource {
    pub(crate) locations: Arc<Locations>,
    /// The root's [`JsonSchemaSettings::openapi_nullable_ref`], applied to the `OpenAPI` 3.0
    /// documents a `$ref` loads too.
    pub(crate) nullable_ref: NullableRef,
}

impl OpenApiSource {
    /// `segments` (a pointer into the converted root document) as segments of a pointer into the
    /// `OpenAPI` document ([`Locations::restore`]).
    pub(crate) fn restore(&self, segments: &[String]) -> Vec<String> {
        let pointer: JsonPointer = JsonPointer::from(segments.to_vec());
        self.locations
            .restore(&pointer)
            .segments()
            .map(str::to_string)
            .collect()
    }

    /// `reference`, back into the root from a document a `$ref` loaded, moved to where the
    /// converted root holds what it names ([`Locations::convert_reference`]).
    pub(crate) fn convert_reference(
        &self,
        root_uri: &Uri,
        reference: &str,
        resolved: &Uri,
    ) -> Option<String> {
        self.locations
            .convert_reference(root_uri, reference, resolved)
    }
}

/// The Schema Object an `OpenAPI` version uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaObject {
    /// `OpenAPI` 3.0: a subset of draft 4 (draft-wright-00) with `nullable`.
    Draft04,
    /// `OpenAPI` 3.1 and 3.2: Draft 2020-12.
    Draft202012,
}

impl SchemaObject {
    /// The Schema Object `document`'s `openapi` version uses.
    fn of(document: &Map<String, Value>) -> Result<SchemaObject, OpenApiError> {
        let version: &str = document
            .get("openapi")
            .and_then(Value::as_str)
            .ok_or(OpenApiError::MissingVersion)?;
        let mut parts = version.split('.');
        match (parts.next(), parts.next()) {
            (Some("3"), Some("0")) => Ok(SchemaObject::Draft04),
            (Some("3"), Some("1" | "2")) => Ok(SchemaObject::Draft202012),
            _ => Err(OpenApiError::UnsupportedVersion {
                version: version.to_string(),
            }),
        }
    }

    fn spec_version(self) -> SpecVersion {
        match self {
            SchemaObject::Draft04 => SpecVersion::Draft04,
            SchemaObject::Draft202012 => SpecVersion::Draft202012,
        }
    }

    /// The dialect of its draft.
    fn dialect(self) -> Dialect {
        Dialect::for_spec_version(self.spec_version())
    }

    /// The root keyword the components move to when they are read in `dialect`: `$defs`, or
    /// `definitions` in `OpenAPI` 3.0 and in a dialect without `$defs`, whose schemas under
    /// `$defs` would be the value of an unknown keyword, neither checked nor normalised.
    fn container(self, dialect: Dialect) -> &'static str {
        match self {
            SchemaObject::Draft202012 if dialect.keyword("$defs").is_some() => "$defs",
            SchemaObject::Draft04 | SchemaObject::Draft202012 => DEFINITIONS,
        }
    }
}

/// The dialect a converted document whose `$schema` is `schema_uri` is parsed in under `settings`.
/// A `$schema` they refuse gives the Schema Object's: parsing the document reports it.
fn converted_dialect(
    schema_object: SchemaObject,
    schema_uri: &str,
    settings: &JsonSchemaSettings,
) -> Dialect {
    resolve_dialect_for_uri(Some(schema_uri), settings).map_or_else(
        |_| schema_object.dialect(),
        |resolved: ResolvedDialect| resolved.dialect,
    )
}

/// The JSON Schema document `document` (an `OpenAPI` 3.x document) stands for, and the settings to
/// parse it with: `components/schemas` become the root's `definitions` (`OpenAPI` 3.0, draft 4,
/// and a `jsonSchemaDialect` without `$defs`) or `$defs` (3.1 and 3.2, Draft 2020-12), with each
/// reference to them moved along: a
/// `#/components/schemas/...` `$ref`, one that spells out the document's own URI
/// ([`JsonSchemaSettings::openapi_document_uri`]), and each `discriminator.mapping` value naming
/// a component. Under [`OperationSchemas::Included`], each inline schema of an operation (in
/// `paths`, their callbacks and 3.1+'s `webhooks`) joins them ([`operation_schemas`]). Under `OpenAPI` 3.0, `nullable: true` adds `"null"` to the `type` beside it
/// (and, under [`NullableRef::AllowsNull`], to a `$ref` or a lone `allOf` `$ref`), and
/// `"type": "integer"` stays numeric (`1.0` is an integer) unless
/// [`JsonSchemaSettings::integer_semantics`] says otherwise. The root validates against
/// [`JsonSchemaSettings::openapi_schema`] when set, else accepts any value.
pub(crate) fn to_json_schema(
    document: Value,
    settings: &JsonSchemaSettings,
) -> Result<Converted, OpenApiError> {
    let Value::Object(mut document) = document else {
        return Err(OpenApiError::MissingVersion);
    };
    let schema_object: SchemaObject = SchemaObject::of(&document)?;
    if schema_object != SchemaObject::Draft04
        && settings.openapi_nullable_ref != NullableRef::Ignored
    {
        let version: String = document
            .get("openapi")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        return Err(OpenApiError::NullableRefOutsideOpenApi30 { version });
    }
    let (keywords, schema_uri): (OpenApiKeywords, String) =
        schema_dialect(schema_object, &document);
    let document_uri: Option<Uri> = document_uri(settings)?;
    // Reference Objects in `paths` resolve against the document as written.
    let written: Option<Value> = (settings.openapi_operation_schemas == OperationSchemas::Included)
        .then(|| Value::Object(document.clone()));
    let mut schemas: Map<String, Value> = take_schemas(&mut document)?;
    let dialect: Dialect = converted_dialect(schema_object, &schema_uri, settings);
    let container: &'static str = schema_object.container(dialect);
    let mut locations: Locations = Locations::of_components(container, &schemas);
    let mut rewrite: Rewrite = Rewrite {
        schema_object,
        read_in: (dialect.strict_draft3()
            || schema_object == SchemaObject::Draft202012
                && dialect.spec_version != schema_object.spec_version())
        .then_some(dialect),
        container,
        names: schemas.keys().cloned().collect(),
        document_uri,
        root: None,
        nullable_ref: settings.openapi_nullable_ref,
        lenient_refs: settings.lenient_refs,
        dialect,
        null_components: NullComponents::default(),
    };
    if rewrite.nullable_ref == NullableRef::AllowsNull {
        rewrite.null_components = rewrite.null_components(&schemas);
    }
    let mut copies: Copies = Copies::default();
    if let Some(written) = &written {
        let references: References<'_> = References {
            document: written,
            rewrite: &rewrite,
        };
        copies = hoist_operation_schemas(&references, &mut schemas, &mut locations)?;
    }
    rewrite.schemas(&mut schemas, &copies)?;
    let mut root: Map<String, Value> = Map::new();
    root.insert("$schema".to_string(), Value::String(schema_uri));
    if let Some(name) = &settings.openapi_schema {
        if !schemas.contains_key(name) {
            return Err(OpenApiError::UnknownSchema { name: name.clone() });
        }
        let mut target: Map<String, Value> = Map::new();
        target.insert(
            "$ref".to_string(),
            Value::String(component_reference(container, name)),
        );
        // `allOf` (`extends` in draft 3), not a `$ref` beside `definitions`: draft 4 ignores a
        // `$ref`'s siblings.
        root.insert(
            dialect.all_of_keyword().to_string(),
            Value::Array(vec![Value::Object(target)]),
        );
    }
    let mut names: Vec<String> = Vec::new();
    if !copies.is_empty() {
        names = schemas.keys().cloned().collect();
        schemas.retain(|name, _| !copies.first.contains_key(name));
    }
    if !schemas.is_empty() {
        root.insert(container.to_string(), Value::Object(schemas));
    }
    let mut settings: JsonSchemaSettings = settings.clone();
    settings.input_format = InputFormat::JsonSchema;
    settings.openapi_schema = None;
    settings.openapi_document_uri = None;
    settings.openapi_nullable_ref = NullableRef::default();
    settings.openapi_operation_schemas = OperationSchemas::default();
    if schema_object == SchemaObject::Draft04 && settings.integer_semantics.is_none() {
        // `OpenAPI` 3.0's integers read numerically: DESIGN.md, *OpenAPI input*, "3.0 integers".
        settings.integer_semantics = Some(IntegerSemantics::Numeric);
    }
    Ok(Converted {
        document: Value::Object(root),
        copies,
        names,
        settings,
        keywords,
        locations,
        nullable_ref: rewrite.nullable_ref,
    })
}

/// The `OpenAPI` keywords strict parsing accepts in `document`'s schemas and the `$schema` its
/// converted form declares: draft 4 for `OpenAPI` 3.0; for 3.1 and 3.2, the document's
/// `jsonSchemaDialect` when it is not an `OpenAPI` dialect, else Draft 2020-12.
fn schema_dialect(
    schema_object: SchemaObject,
    document: &Map<String, Value>,
) -> (OpenApiKeywords, String) {
    let own_dialect: Option<&str> = match schema_object {
        SchemaObject::Draft04 => None,
        SchemaObject::Draft202012 => document
            .get("jsonSchemaDialect")
            .and_then(Value::as_str)
            .filter(|uri| !is_openapi_dialect(uri)),
    };
    match (schema_object, own_dialect) {
        (SchemaObject::Draft04, _) => (OpenApiKeywords::Oas30, DRAFT_04_URI.to_string()),
        (SchemaObject::Draft202012, None) => {
            (OpenApiKeywords::Oas31, DRAFT_2020_12_URI.to_string())
        }
        (SchemaObject::Draft202012, Some(uri)) => (OpenApiKeywords::None, uri.to_string()),
    }
}

/// The Schema Objects of an `OpenAPI` document as written ([`schema_objects`]).
pub(crate) struct SchemaObjects {
    /// The `OpenAPI` keywords they may hold ([`schema_dialect`]).
    pub(crate) keywords: OpenApiKeywords,
    /// The `$schema` of the draft they are read in ([`schema_dialect`]).
    pub(crate) schema_uri: String,
    /// Where each one is in the document, each once: the `components/schemas` entries, then the
    /// schemas of its operations, those that are only a `$ref` included.
    pub(crate) locations: Vec<JsonPointer>,
}

/// Where the schemas are that [`to_json_schema`] reads from `document` under
/// [`OperationSchemas::Included`], whatever [`JsonSchemaSettings::openapi_operation_schemas`]
/// says, with the same errors for a document it cannot read.
pub(crate) fn schema_objects(
    document: &Value,
    settings: &JsonSchemaSettings,
) -> Result<SchemaObjects, OpenApiError> {
    let Value::Object(map) = document else {
        return Err(OpenApiError::MissingVersion);
    };
    let schema_object: SchemaObject = SchemaObject::of(map)?;
    let (keywords, schema_uri): (OpenApiKeywords, String) = schema_dialect(schema_object, map);
    let rewrite: Rewrite = Rewrite {
        schema_object,
        read_in: None,
        container: schema_object.container(schema_object.dialect()),
        names: BTreeSet::new(),
        document_uri: document_uri(settings)?,
        root: None,
        nullable_ref: NullableRef::Ignored,
        lenient_refs: settings.lenient_refs,
        dialect: converted_dialect(schema_object, &schema_uri, settings),
        null_components: NullComponents::default(),
    };
    let references: References<'_> = References {
        document,
        rewrite: &rewrite,
    };
    let components: JsonPointer = JsonPointer::root().push("components").push("schemas");
    let mut locations: Vec<JsonPointer> = take_schemas(&mut map.clone())?
        .keys()
        .map(|name: &String| components.push(name))
        .collect();
    let mut found: Found<'_> = Found {
        schemas: Vec::new(),
        uses: Uses::Once(Once::default()),
    };
    document_operation_schemas(&references, &mut found)?;
    locations.extend(
        found
            .schemas
            .into_iter()
            .map(|schema: OperationSchema<'_>| JsonPointer::from(schema.origin)),
    );
    Ok(SchemaObjects {
        keywords,
        schema_uri,
        locations,
    })
}

/// [`JsonSchemaSettings::openapi_document_uri`], parsed.
fn document_uri(settings: &JsonSchemaSettings) -> Result<Option<Uri>, OpenApiError> {
    settings
        .openapi_document_uri
        .as_deref()
        .map(|uri| {
            parse_uri(uri).map_err(|reason| OpenApiError::InvalidDocumentUri {
                uri: uri.to_string(),
                reason,
            })
        })
        .transpose()
}

/// Whether `document` (a document a `$ref` loaded) is an `OpenAPI` document: an object whose
/// `openapi` field is a string (OAS 3.0.3 §4.7.1, OAS 3.1.0 §4.8.1).
pub(crate) fn is_openapi_document(document: &Value) -> bool {
    document.get("openapi").is_some_and(Value::is_string)
}

/// The root keyword the components move to in a draft without `$defs`.
const DEFINITIONS: &str = "definitions";

/// Where the components of an `OpenAPI` document a `$ref` loaded stay: it keeps its layout.
const LOADED_CONTAINER: &str = "components/schemas";

/// An `OpenAPI` document a `$ref` loaded, read as JSON Schema in place ([`convert_loaded`]).
#[derive(Debug)]
pub(crate) struct LoadedOpenApi {
    /// The `OpenAPI` keywords strict parsing accepts in the document's schemas.
    pub(crate) keywords: OpenApiKeywords,
    /// Whether the document is `OpenAPI` 3.0, whose `"type": "integer"` stays numeric.
    pub(crate) oas30: bool,
}

/// Reads `document`, an `OpenAPI` document ([`is_openapi_document`]) that a `$ref` loaded from
/// `uri` while the root was read from `OpenAPI`, as the JSON Schema document it stands for,
/// keeping its layout so every pointer into it still names what it named: its
/// `components/schemas` are rewritten as the root's are ([`Rewrite::schemas`]: `OpenAPI` 3.0's
/// `nullable`, under `nullable_ref` too; a reference to the document's own URI becomes a
/// fragment; a reference back into the root, `root_uri`, as written moves to where the converted
/// root holds it; a `$schema` naming the `OpenAPI` dialect reads as Draft 2020-12) but stay where
/// they are, and the root gets the `$schema` of its Schema Object's draft ([`schema_dialect`]).
/// Everything else in the document (parameters, responses, headers, paths) stays as written: only
/// the registry knows which of it is a schema, so it moves a reference back into the root where it
/// reads one ([`OpenApiSource::convert_reference`]). `settings` are those the document is parsed
/// with.
pub(crate) fn convert_loaded(
    document: &mut Map<String, Value>,
    uri: &Uri,
    root_uri: &Uri,
    source: &OpenApiSource,
    settings: &JsonSchemaSettings,
) -> Result<LoadedOpenApi, OpenApiError> {
    let nullable_ref: NullableRef = source.nullable_ref;
    let schema_object: SchemaObject = SchemaObject::of(document)?;
    let (keywords, schema_uri): (OpenApiKeywords, String) = schema_dialect(schema_object, document);
    let mut rewrite: Rewrite = Rewrite {
        schema_object,
        read_in: None,
        container: LOADED_CONTAINER,
        names: BTreeSet::new(),
        document_uri: Some(uri.clone()),
        root: Some((root_uri.clone(), Arc::clone(&source.locations))),
        // `nullable` exists only in `OpenAPI` 3.0's Schema Object.
        nullable_ref: match schema_object {
            SchemaObject::Draft04 => nullable_ref,
            SchemaObject::Draft202012 => NullableRef::Ignored,
        },
        lenient_refs: settings.lenient_refs,
        dialect: converted_dialect(schema_object, &schema_uri, settings),
        null_components: NullComponents::default(),
    };
    match document.get_mut("components") {
        None => {}
        Some(Value::Object(components)) => match components.get_mut("schemas") {
            None => {}
            Some(Value::Object(schemas)) => {
                rewrite.names = schemas.keys().cloned().collect();
                if rewrite.nullable_ref == NullableRef::AllowsNull {
                    rewrite.null_components = rewrite.null_components(schemas);
                }
                rewrite.schemas(schemas, &Copies::default())?;
            }
            Some(_) => return Err(OpenApiError::InvalidComponents),
        },
        Some(_) => return Err(OpenApiError::InvalidComponents),
    }
    document.insert("$schema".to_string(), Value::String(schema_uri));
    Ok(LoadedOpenApi {
        keywords,
        oas30: schema_object == SchemaObject::Draft04,
    })
}

/// The fixed fields of the `OpenAPI` Object (OAS 3.0.3 §4.7.1; OAS 3.1.0 §4.8.1 adds
/// `jsonSchemaDialect` and `webhooks`; OAS 3.2 §4.1 adds `$self`), which strict parsing accepts
/// at the root of an `OpenAPI` document a `$ref` loaded, beside `x-` extensions.
const OPENAPI_OBJECT_FIELDS: [&str; 11] = [
    "openapi",
    "$self",
    "info",
    "jsonSchemaDialect",
    "servers",
    "paths",
    "webhooks",
    "components",
    "security",
    "tags",
    "externalDocs",
];

/// Whether `key` is a field of the `OpenAPI` Object ([`OPENAPI_OBJECT_FIELDS`]) or an extension.
pub(crate) fn is_openapi_object_field(key: &str) -> bool {
    key.starts_with("x-") || OPENAPI_OBJECT_FIELDS.contains(&key)
}

/// `document`'s `components/schemas`, its `components` removed. A `components` or `schemas`
/// that is not an object is an error.
fn take_schemas(document: &mut Map<String, Value>) -> Result<Map<String, Value>, OpenApiError> {
    match document.remove("components") {
        None => Ok(Map::new()),
        Some(Value::Object(mut components)) => match components.remove("schemas") {
            None => Ok(Map::new()),
            Some(Value::Object(schemas)) => Ok(schemas),
            Some(_) => Err(OpenApiError::InvalidComponents),
        },
        Some(_) => Err(OpenApiError::InvalidComponents),
    }
}

/// Copies every inline schema of an operation (under the document's `paths` and, `OpenAPI` 3.1
/// and 3.2, `webhooks`) into `schemas` under a unique name, recording where each came from;
/// components keep their names. A schema that is only a `$ref` already has a type, so it is
/// skipped. A schema that several operations share is copied under the first of its names in
/// `schemas`; the others hold `null` there and are the [`Copies`] returned.
fn hoist_operation_schemas(
    references: &References<'_>,
    schemas: &mut Map<String, Value>,
    locations: &mut Locations,
) -> Result<Copies, OpenApiError> {
    let mut found: Found<'_> = Found {
        schemas: Vec::new(),
        uses: Uses::Each(HashMap::new()),
    };
    document_operation_schemas(references, &mut found)?;
    let mut names: Names = Names::of(schemas);
    // Each found schema's place holds its index until the loop below.
    let mut hoisted: Vec<&Value> = Vec::with_capacity(found.schemas.len());
    for found in found.schemas {
        let name: String = names.unique(&found.words);
        locations.insert(name.clone(), found.origin);
        schemas.insert(name, Value::from(hoisted.len()));
        hoisted.push(found.schema);
    }
    // In the order of `schemas`, so that a rewrite that names what it finds in this order
    // ([`Rewrite::schemas`]) gives the same names as with every schema in place.
    let mut first: HashMap<*const Value, &String> = HashMap::new();
    let mut copies: Copies = Copies::default();
    for (index, (name, place)) in schemas.iter_mut().enumerate() {
        if references.rewrite.names.contains(name) {
            continue;
        }
        let Some(&schema) = place
            .as_u64()
            .and_then(|found| usize::try_from(found).ok())
            .and_then(|found| hoisted.get(found))
        else {
            continue;
        };
        if let Some(&first) = first.get(&std::ptr::from_ref(schema)) {
            *place = Value::Null;
            copies.first.insert(name.clone(), first.clone());
            if let Some(last_use) = copies.last_use.get_mut(first) {
                *last_use = index;
            } else {
                copies.last_use.insert(first.clone(), index);
            }
        } else {
            first.insert(schema, name);
            *place = schema.clone();
        }
    }
    Ok(copies)
}

/// Adds the schemas of the operations under the document's `paths` and, `OpenAPI` 3.1 and 3.2,
/// `webhooks` to `found` ([`operation_schemas`]). A `paths` or `webhooks` that is not an object
/// is an error.
fn document_operation_schemas<'a>(
    references: &References<'a>,
    found: &mut Found<'a>,
) -> Result<(), OpenApiError> {
    let paths: Option<&'a Map<String, Value>> = match references.document.get("paths") {
        None => None,
        Some(Value::Object(paths)) => Some(paths),
        Some(_) => return Err(OpenApiError::InvalidPaths),
    };
    // OAS 3.1 §4.8.1 added `webhooks`; 3.0 has none.
    let webhooks: Option<&'a Value> = match references.rewrite.schema_object {
        SchemaObject::Draft04 => None,
        SchemaObject::Draft202012 => references.document.get("webhooks"),
    };
    let webhooks: Option<&'a Map<String, Value>> = match webhooks {
        None => None,
        Some(Value::Object(webhooks)) => Some(webhooks),
        Some(_) => return Err(OpenApiError::InvalidWebhooks),
    };
    operation_schemas(paths, webhooks, references, found)
}

/// A schema of an operation ([`operation_schemas`]).
#[derive(Debug, PartialEq)]
struct OperationSchema<'a> {
    /// The words its definition's name is made of (`createPet Response 200`).
    words: String,
    /// The segments of its pointer in the `OpenAPI` document.
    origin: Vec<String>,
    schema: &'a Value,
}

/// What [`operation_schemas`] found.
struct Found<'a> {
    schemas: Vec<OperationSchema<'a>>,
    uses: Uses<'a>,
}

/// What a part of the document that several operations share adds to [`Found::schemas`].
enum Uses<'a> {
    /// Each schema once, however many operations share it.
    Once(Once),
    /// The schemas of each use again, under that use's words, but not one that is only a `$ref`.
    /// Holds what each shared part adds, its words without the use's, by how the part is read and
    /// the segments of its pointer.
    Each(HashMap<(Part, Vec<String>), Vec<OperationSchema<'a>>>),
}

/// How a shared part of the document is read ([`Uses::Each`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Operation,
    /// The `parameters` of a path item, by the pointers of its operations and its own.
    PathParameters,
    Response,
    /// A request body ([`content_schemas`]).
    Content,
    /// A parameter or header ([`schema_or_content`]).
    SchemaOrContent,
}

/// The parts of the document already read, by address.
#[derive(Default)]
struct Once {
    /// Path items, each as the fields that hold schemas: many paths may lead to the same ones,
    /// each with a `summary` or `servers` of its own.
    path_items: HashSet<Vec<*const Value>>,
    /// Schemas, and the `content` and `headers` that hold them.
    values: HashSet<*const Value>,
}

impl<'a> Found<'a> {
    /// Whether to read the path item of `fields`.
    fn enters_path_item(&mut self, fields: &BTreeMap<&str, Located<'_>>) -> bool {
        let Uses::Once(once) = &mut self.uses else {
            return true;
        };
        once.path_items.insert(
            fields
                .iter()
                .filter(|(field, _)| {
                    METHODS.contains(field)
                        || ["additionalOperations", "parameters"].contains(field)
                })
                .map(|(_, (value, _))| std::ptr::from_ref::<Value>(value))
                .collect(),
        )
    }

    /// Whether to read `value`, a `content` or `headers` object.
    fn enters(&mut self, value: &Value) -> bool {
        match &mut self.uses {
            Uses::Once(once) => once.values.insert(std::ptr::from_ref(value)),
            Uses::Each(_) => true,
        }
    }

    /// Whether to add `schema`.
    fn adds(&mut self, schema: &Value) -> bool {
        match &mut self.uses {
            Uses::Once(once) => once.values.insert(std::ptr::from_ref(schema)),
            Uses::Each(_) => !is_only_a_reference(schema),
        }
    }

    /// Adds what `read` adds for the `part` at `origin`, each schema's words starting with
    /// `words`. Under [`Uses::Each`], a `shared` part (one a reference leads to) is read once and
    /// its schemas are added again for each further use.
    fn read_shared(
        &mut self,
        part: Part,
        words: &str,
        origin: &[String],
        shared: bool,
        read: impl FnOnce(&mut Self) -> Result<(), OpenApiError>,
    ) -> Result<(), OpenApiError> {
        let Uses::Each(parts) = &self.uses else {
            return read(self);
        };
        if !shared {
            return read(self);
        }
        let key: (Part, Vec<String>) = (part, origin.to_vec());
        if let Some(schemas) = parts.get(&key) {
            self.schemas
                .extend(schemas.iter().map(|schema| OperationSchema {
                    words: format!("{words}{}", schema.words),
                    origin: schema.origin.clone(),
                    schema: schema.schema,
                }));
            return Ok(());
        }
        let first: usize = self.schemas.len();
        read(self)?;
        let schemas: Vec<OperationSchema<'a>> = self.schemas[first..]
            .iter()
            .map(|schema| OperationSchema {
                words: schema.words[words.len()..].to_string(),
                origin: schema.origin.clone(),
                schema: schema.schema,
            })
            .collect();
        if let Uses::Each(parts) = &mut self.uses {
            parts.insert(key, schemas);
        }
        Ok(())
    }
}

/// Whether `schema` holds a `$ref` and nothing else.
fn is_only_a_reference(schema: &Value) -> bool {
    matches!(schema, Value::Object(map) if map.len() == 1 && map.contains_key("$ref"))
}

/// A Path Item Object to read ([`operation_schemas`]), its `$ref` followed.
struct PathItem<'a> {
    /// The words its operations' names start with when they have no `operationId`: the path,
    /// the webhook's name, or a callback's `<operation> <callback> <expression>`.
    words: String,
    /// Each field, with the pointer segments of the Path Item Object it was read from: the item's
    /// own fields, then those of the item its `$ref` names that it lacks.
    fields: BTreeMap<&'a str, Located<'a>>,
    /// The local references (path items and callbacks) followed to reach it, so a callback that
    /// leads back to one of them adds nothing.
    ancestors: Vec<String>,
}

/// Adds the schemas of every operation in `paths` (a Paths Object) and then `webhooks` (OAS 3.1+)
/// to `found`, each callback's operations right after the path item that holds them. Object keys are
/// read in sorted order (paths, webhooks, `additionalOperations` methods, response statuses,
/// media types, headers, callbacks and their expressions), so the names are the same whether or
/// not `serde_json`'s `preserve_order` feature is on; arrays (`parameters`) in their own order.
/// Per path item: its `parameters`, then each operation's ([`METHODS`], then OAS 3.2's
/// `additionalOperations`) parameters, request body, responses (each one's content, then its
/// headers) and callbacks. Its words start with the operation's `operationId`, or else the path
/// item's words ([`PathItem::words`]) and the method: a request body's are `<operation> Request`,
/// a response's `<operation> Response <status>`, a response header's `<operation> Response
/// <status> header <name>`, an operation parameter's `<operation> <in> <name>`, and a path
/// parameter's `<path> <in> <name>`. A path parameter that every operation of its path overrides
/// (a parameter with the same `name` and `in`, OAS 3.0.3 §4.7.10) is skipped, and so is a
/// `Content-Type` response header (OAS 3.0.3 §4.7.17). When a request body, response, parameter
/// or header has a schema under more than one media type, each one's words end with its media
/// type. A Reference Object (a path item, parameter, request body, response, header, callback or
/// media type that is a `$ref`) reads as the object it names ([`References`]).
///
/// Each callback is read at most once, by where it is written in the document: a callback inside
/// a path item, callback or operation that is reached again through another reference adds
/// nothing the second time. So a document whose callbacks lead to the same component from two
/// places is read in time polynomial in its size, not exponential in its depth.
fn operation_schemas<'a>(
    paths: Option<&'a Map<String, Value>>,
    webhooks: Option<&'a Map<String, Value>>,
    references: &References<'a>,
    found: &mut Found<'a>,
) -> Result<(), OpenApiError> {
    // Read last first: webhooks go under the paths, each callback's items above its path item's.
    let mut stack: Vec<PathItem<'a>> = Vec::new();
    let mut read_callbacks: BTreeSet<Vec<String>> = BTreeSet::new();
    for (container, items) in [("webhooks", webhooks), ("paths", paths)] {
        let mut read: Vec<PathItem<'a>> = Vec::new();
        for (key, item) in items.map_or_default(sorted) {
            let origin: Vec<String> = vec![container.to_string(), key.clone()];
            read.push(references.path_item(key.clone(), item, origin, &[])?);
        }
        stack.extend(read.into_iter().rev());
    }
    while let Some(item) = stack.pop() {
        let callbacks: Vec<PathItem<'a>> =
            path_item_schemas(item, references, &mut read_callbacks, found)?;
        stack.extend(callbacks.into_iter().rev());
    }
    Ok(())
}

/// Adds the schemas of `item`'s operations to `found` ([`operation_schemas`]) and returns
/// the path items of their callbacks not yet in `read_callbacks` (the pointer segments of each
/// callback read so far, which it adds to).
fn path_item_schemas<'a>(
    item: PathItem<'a>,
    references: &References<'a>,
    read_callbacks: &mut BTreeSet<Vec<String>>,
    found: &mut Found<'a>,
) -> Result<Vec<PathItem<'a>>, OpenApiError> {
    let PathItem {
        words: path,
        fields,
        ancestors,
    } = item;
    if !found.enters_path_item(&fields) {
        return Ok(Vec::new());
    }
    let mut operations: Vec<(&str, &'a Map<String, Value>, Vec<String>)> = Vec::new();
    for method in METHODS {
        if let Some((Value::Object(operation), at)) = fields.get(method) {
            let origin: Vec<String> = [at.as_slice(), &[method.to_string()]].concat();
            operations.push((method, operation, origin));
        }
    }
    if let Some((Value::Object(additional), at)) = fields.get("additionalOperations") {
        for (method, operation) in sorted(additional) {
            let Value::Object(operation) = operation else {
                continue;
            };
            let origin: Vec<String> = [
                at.as_slice(),
                &["additionalOperations".to_string(), method.clone()],
            ]
            .concat();
            operations.push((method, operation, origin));
        }
    }
    let shared: bool = !ancestors.is_empty();
    if let Some((Value::Array(parameters), at)) = fields.get("parameters") {
        // Which parameters count depends on the operations beside them.
        let mut read_from: Vec<String> = Vec::new();
        for origin in operations.iter().map(|(_, _, origin)| origin).chain([at]) {
            read_from.push(origin.len().to_string());
            read_from.extend_from_slice(origin);
        }
        found.read_shared(Part::PathParameters, &path, &read_from, shared, |found| {
            let overridden: Vec<BTreeSet<(String, String)>> = operations
                .iter()
                .map(|(_, operation, _)| references.parameter_keys(operation.get("parameters")))
                .collect();
            // Each with its index, so the others' origins stay right when one is skipped.
            let used = parameters.iter().enumerate().filter(|(_, parameter)| {
                references.parameter_key(parameter).is_none_or(|key| {
                    overridden.is_empty() || overridden.iter().any(|keys| !keys.contains(&key))
                })
            });
            parameter_schemas(&path, used, at, references, found)
        })?;
    }
    let mut callbacks: Vec<PathItem<'a>> = Vec::new();
    for (method, operation, origin) in operations {
        let name: String = match operation.get("operationId") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => format!("{path} {method}"),
        };
        // A callback of an operation read before adds nothing: `read_callbacks` has it.
        found.read_shared(Part::Operation, &name, &origin, shared, |found| {
            let read: Vec<PathItem<'a>> = one_operation_schemas(
                &name,
                operation,
                &origin,
                &ancestors,
                references,
                read_callbacks,
                found,
            )?;
            callbacks.extend(read);
            Ok(())
        })?;
    }
    Ok(callbacks)
}

/// Adds the schemas of `operation` (at `origin`), whose words start with `name`, to `found` and
/// returns the path items of its callbacks, as [`path_item_schemas`] does for each operation.
/// `ancestors` are its path item's ([`PathItem::ancestors`]).
fn one_operation_schemas<'a>(
    name: &str,
    operation: &'a Map<String, Value>,
    origin: &[String],
    ancestors: &[String],
    references: &References<'a>,
    read_callbacks: &mut BTreeSet<Vec<String>>,
    found: &mut Found<'a>,
) -> Result<Vec<PathItem<'a>>, OpenApiError> {
    let mut callbacks: Vec<PathItem<'a>> = Vec::new();
    if let Some(Value::Array(parameters)) = operation.get("parameters") {
        parameter_schemas(
            name,
            parameters.iter().enumerate(),
            origin,
            references,
            found,
        )?;
    }
    if let Some(body) = operation.get("requestBody") {
        let at: Vec<String> = [origin, &["requestBody".to_string()]].concat();
        let shared: bool = is_reference(body);
        if let Some((Value::Object(body), at)) = references.resolve(body, at)? {
            let words: String = format!("{name} Request");
            found.read_shared(Part::Content, &words, &at, shared, |found| {
                content_schemas(&words, body.get("content"), &at, references, found)
            })?;
        }
    }
    if let Some(Value::Object(responses)) = operation.get("responses") {
        for (status, response) in sorted(responses) {
            let at: Vec<String> = [origin, &["responses".to_string(), status.clone()]].concat();
            let shared: bool = is_reference(response);
            if let Some((Value::Object(response), at)) = references.resolve(response, at)? {
                let words: String = format!("{name} Response {status}");
                found.read_shared(Part::Response, &words, &at, shared, |found| {
                    response_schemas(&words, response, &at, references, found)
                })?;
            }
        }
    }
    if let Some(Value::Object(operation_callbacks)) = operation.get("callbacks") {
        for (callback, value) in sorted(operation_callbacks) {
            let at: Vec<String> = [origin, &["callbacks".to_string(), callback.clone()]].concat();
            if !read_callbacks.insert(at.clone()) {
                continue;
            }
            let mut chain: Vec<String> = ancestors.to_vec();
            let Some((expressions, at)) = references.callback(value, at, &mut chain)? else {
                continue;
            };
            for (expression, item) in sorted(expressions) {
                let words: String = format!("{name} {callback} {expression}");
                let origin: Vec<String> =
                    [at.as_slice(), std::slice::from_ref(expression)].concat();
                callbacks.push(references.path_item(words, item, origin, &chain)?);
            }
        }
    }
    Ok(callbacks)
}

/// `map`'s entries in sorted key order, whatever order `map` keeps them in.
fn sorted(map: &Map<String, Value>) -> BTreeMap<&String, &Value> {
    map.iter().collect()
}

/// Whether `value` is a Reference Object, so other places may share what it names.
fn is_reference(value: &Value) -> bool {
    value.get("$ref").is_some_and(Value::is_string)
}

/// The `(name, in)` pair that identifies a Parameter Object, if it has both.
fn parameter_key(parameter: &Value) -> Option<(String, String)> {
    match (parameter.get("name"), parameter.get("in")) {
        (Some(Value::String(name)), Some(Value::String(location))) => {
            Some((name.clone(), location.clone()))
        }
        _ => None,
    }
}

/// The schema of each Parameter Object in `parameters`, given with its index
/// ([`schema_or_content`]), named `<owner> <in> <name>`. `origin` is the pointer of the object holding `parameters`.
fn parameter_schemas<'a>(
    owner: &str,
    parameters: impl Iterator<Item = (usize, &'a Value)>,
    origin: &[String],
    references: &References<'a>,
    found: &mut Found<'a>,
) -> Result<(), OpenApiError> {
    for (index, parameter) in parameters {
        let at: Vec<String> = [origin, &["parameters".to_string(), index.to_string()]].concat();
        let shared: bool = is_reference(parameter);
        let Some((Value::Object(parameter), at)) = references.resolve(parameter, at)? else {
            continue;
        };
        let (Some(Value::String(name)), Some(Value::String(location))) =
            (parameter.get("name"), parameter.get("in"))
        else {
            continue;
        };
        let words: String = format!("{owner} {location} {name}");
        found.read_shared(Part::SchemaOrContent, &words, &at, shared, |found| {
            schema_or_content(&words, parameter, &at, references, found)
        })?;
    }
    Ok(())
}

/// The schemas of a Response Object at `origin`: its `content`'s, then each header's (named
/// `<words> header <name>`, [`schema_or_content`]) but `Content-Type`'s, which OAS 3.0.3
/// §4.7.17 says is ignored.
fn response_schemas<'a>(
    words: &str,
    response: &'a Map<String, Value>,
    origin: &[String],
    references: &References<'a>,
    found: &mut Found<'a>,
) -> Result<(), OpenApiError> {
    content_schemas(words, response.get("content"), origin, references, found)?;
    let Some(value @ Value::Object(headers)) = response.get("headers") else {
        return Ok(());
    };
    if !found.enters(value) {
        return Ok(());
    }
    for (header, value) in sorted(headers) {
        if header.eq_ignore_ascii_case("content-type") {
            continue;
        }
        let at: Vec<String> = [origin, &["headers".to_string(), header.clone()]].concat();
        let shared: bool = is_reference(value);
        if let Some((Value::Object(object), at)) = references.resolve(value, at)? {
            let words: String = format!("{words} header {header}");
            found.read_shared(Part::SchemaOrContent, &words, &at, shared, |found| {
                schema_or_content(&words, object, &at, references, found)
            })?;
        }
    }
    Ok(())
}

/// The schema of a Parameter or Header Object at `origin`: its `schema`, or the one in its
/// `content` ([`content_schemas`]).
fn schema_or_content<'a>(
    words: &str,
    object: &'a Map<String, Value>,
    origin: &[String],
    references: &References<'a>,
    found: &mut Found<'a>,
) -> Result<(), OpenApiError> {
    if let Some(schema) = object.get("schema") {
        push_schema(
            words.to_string(),
            [origin, &["schema".to_string()]].concat(),
            schema,
            found,
        );
        return Ok(());
    }
    content_schemas(words, object.get("content"), origin, references, found)
}

/// The schema of each media type in `content` (of the Request Body, Response, Parameter or
/// Header Object at `origin`), named `words`, followed by the media type when more than one has
/// a schema. A media type may be a Reference Object (OAS 3.2's `components/mediaTypes`).
fn content_schemas<'a>(
    words: &str,
    content: Option<&'a Value>,
    origin: &[String],
    references: &References<'a>,
    found: &mut Found<'a>,
) -> Result<(), OpenApiError> {
    let Some(value @ Value::Object(content)) = content else {
        return Ok(());
    };
    if !found.enters(value) {
        return Ok(());
    }
    let mut with_schema: Vec<(&String, &'a Value, Vec<String>)> = Vec::new();
    for (media_type, media) in sorted(content) {
        let at: Vec<String> = [origin, &["content".to_string(), media_type.clone()]].concat();
        if let Some((Value::Object(media), at)) = references.resolve(media, at)?
            && let Some(schema) = media.get("schema")
        {
            let at: Vec<String> = [at.as_slice(), &["schema".to_string()]].concat();
            with_schema.push((media_type, schema, at));
        }
    }
    let several: bool = with_schema.len() > 1;
    for (media_type, schema, at) in with_schema {
        let words: String = if several {
            format!("{words} {media_type}")
        } else {
            words.to_string()
        };
        push_schema(words, at, schema, found);
    }
    Ok(())
}

/// Adds `schema` to `found`.
fn push_schema<'a>(words: String, origin: Vec<String>, schema: &'a Value, found: &mut Found<'a>) {
    if found.adds(schema) {
        found.schemas.push(OperationSchema {
            words,
            origin,
            schema,
        });
    }
}

/// A value and the segments of its pointer in the `OpenAPI` document.
type Located<'a, T = Value> = (&'a T, Vec<String>);

/// Follows the Reference Objects of an `OpenAPI` document (a parameter, request body, response,
/// header, path item, callback or media type that is a `{"$ref": ...}`), so one reads as the
/// object it names. A `$ref` naming the document itself (a fragment, or a URI that resolves to
/// [`JsonSchemaSettings::openapi_document_uri`]) is a JSON Pointer into the document as written;
/// one naming another document is skipped.
struct References<'a> {
    /// The `OpenAPI` document as written.
    document: &'a Value,
    rewrite: &'a Rewrite,
}

impl<'a> References<'a> {
    /// What `reference` (a `$ref` value) names: `None` for another document, else its local form
    /// (`#/components/parameters/Limit`) and the value and pointer segments it names. A pointer
    /// that names nothing in the document is an [`OpenApiError::UnresolvedReference`].
    fn target(&self, reference: &str) -> Result<Option<(String, Located<'a>)>, OpenApiError> {
        let local: String = self
            .rewrite
            .local_reference(reference, self.rewrite.document_uri.as_ref());
        let Some(fragment) = local.strip_prefix('#') else {
            return Ok(None);
        };
        let unresolved = || OpenApiError::UnresolvedReference {
            reference: reference.to_string(),
        };
        let pointer = fragment_to_pointer(fragment).ok_or_else(unresolved)?;
        let segments: Vec<String> = if pointer.is_empty() {
            Vec::new()
        } else {
            pointer
                .strip_prefix('/')
                .ok_or_else(unresolved)?
                .split('/')
                .map(|token| decode_token(token).map_err(|_| unresolved()))
                .collect::<Result<Vec<String>, OpenApiError>>()?
        };
        let mut node: &'a Value = self.document;
        for segment in &segments {
            node = match node {
                Value::Object(map) => map.get(segment),
                Value::Array(items) => segment.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => None,
            }
            .ok_or_else(unresolved)?;
        }
        Ok(Some((local, (node, segments))))
    }

    /// `value` (at `origin`) with its Reference Objects followed, and the pointer segments of what
    /// it ends at; `None` when one names another document. A chain that leads back to a reference
    /// it already followed is an [`OpenApiError::ReferenceCycle`].
    fn resolve(
        &self,
        value: &'a Value,
        origin: Vec<String>,
    ) -> Result<Option<Located<'a>>, OpenApiError> {
        let (mut value, mut origin): Located<'a> = (value, origin);
        let mut followed: BTreeSet<String> = BTreeSet::new();
        while let Some(reference) = value.get("$ref").and_then(Value::as_str) {
            let reference: String = reference.to_string();
            let Some((local, (target, at))) = self.target(&reference)? else {
                return Ok(None);
            };
            if !followed.insert(local) {
                return Err(OpenApiError::ReferenceCycle { reference });
            }
            (value, origin) = (target, at);
        }
        Ok(Some((value, origin)))
    }

    /// The Callback Object `value` (at `origin`) with its Reference Objects followed, each added
    /// to `ancestors`; `None` when one names another document or is already in `ancestors` (a
    /// callback reached again through its own operations), or it is not an object.
    fn callback(
        &self,
        value: &'a Value,
        origin: Vec<String>,
        ancestors: &mut Vec<String>,
    ) -> Result<Option<Located<'a, Map<String, Value>>>, OpenApiError> {
        let (mut value, mut origin): Located<'a> = (value, origin);
        let mut followed: BTreeSet<String> = BTreeSet::new();
        while let Some(reference) = value.get("$ref").and_then(Value::as_str) {
            let reference: String = reference.to_string();
            let Some((local, (target, at))) = self.target(&reference)? else {
                return Ok(None);
            };
            if !followed.insert(local.clone()) {
                return Err(OpenApiError::ReferenceCycle { reference });
            }
            if ancestors.contains(&local) {
                return Ok(None);
            }
            ancestors.push(local);
            (value, origin) = (target, at);
        }
        match value {
            Value::Object(map) => Ok(Some((map, origin))),
            _ => Ok(None),
        }
    }

    /// The Path Item Object `item` (at `origin`) as a [`PathItem`] named `words`: its fields,
    /// then (OAS leaves a field in both undefined; the item's own is read) those of the item its
    /// `$ref` names. A `$ref` to another document, or to an item in `ancestors`, adds nothing.
    fn path_item(
        &self,
        words: String,
        item: &'a Value,
        origin: Vec<String>,
        ancestors: &[String],
    ) -> Result<PathItem<'a>, OpenApiError> {
        let mut fields: BTreeMap<&'a str, Located<'a>> = BTreeMap::new();
        let mut ancestors: Vec<String> = ancestors.to_vec();
        let mut followed: BTreeSet<String> = BTreeSet::new();
        let (mut item, mut origin): Located<'a> = (item, origin);
        while let Value::Object(map) = item {
            let reference: Option<String> =
                map.get("$ref").and_then(Value::as_str).map(str::to_string);
            for (key, value) in map {
                if key != "$ref" {
                    fields.entry(key).or_insert_with(|| (value, origin.clone()));
                }
            }
            let Some(reference) = reference else {
                break;
            };
            let Some((local, (target, at))) = self.target(&reference)? else {
                break;
            };
            if !followed.insert(local.clone()) {
                return Err(OpenApiError::ReferenceCycle { reference });
            }
            if ancestors.contains(&local) {
                break;
            }
            ancestors.push(local);
            (item, origin) = (target, at);
        }
        Ok(PathItem {
            words,
            fields,
            ancestors,
        })
    }

    /// The `(name, in)` pair of a Parameter Object or a Reference Object to one
    /// ([`parameter_key`]).
    fn parameter_key(&self, parameter: &'a Value) -> Option<(String, String)> {
        match self.resolve(parameter, Vec::new()) {
            Ok(Some((parameter, _))) => parameter_key(parameter),
            _ => None,
        }
    }

    /// The `(name, in)` pairs of an operation's `parameters`.
    fn parameter_keys(&self, parameters: Option<&'a Value>) -> BTreeSet<(String, String)> {
        match parameters {
            Some(Value::Array(parameters)) => parameters
                .iter()
                .filter_map(|parameter| self.parameter_key(parameter))
                .collect(),
            _ => BTreeSet::new(),
        }
    }
}

/// `words` in `PascalCase`: split at every character that is not an ASCII letter or digit, before
/// an upper-case letter whose previous letter (digits between them are skipped) is lower-case, and
/// before the last upper-case
/// letter of an acronym followed by a lower-case one (`XMLHttp` is `Xml Http`); each word then
/// starts upper-case and the rest is lower-case (`/pets/{petId} get` is `PetsPetIdGet`, `4XX` is
/// `4xx`). Codegen's type names split words the same way, without needing the codegen feature.
fn pascal_case(words: &str) -> String {
    let characters: Vec<char> = words.chars().collect();
    let mut name: String = String::new();
    let mut word_start: bool = true;
    // The case of the word's previous letter, if any (`None` at a word's start).
    let mut previous_lowercase: Option<bool> = None;
    for (index, &character) in characters.iter().enumerate() {
        if !character.is_ascii_alphanumeric() {
            word_start = true;
            previous_lowercase = None;
            continue;
        }
        let next: Option<char> = characters.get(index + 1).copied();
        if character.is_ascii_uppercase()
            && let Some(lowercase) = previous_lowercase
            && (lowercase || next.is_some_and(|c| c.is_ascii_lowercase()))
        {
            word_start = true;
        }
        if character.is_ascii_alphabetic() {
            previous_lowercase = Some(character.is_ascii_lowercase());
        }
        if word_start {
            name.push(character.to_ascii_uppercase());
            word_start = false;
        } else {
            name.push(character.to_ascii_lowercase());
        }
    }
    name
}

/// The definition names given so far ([`Names::unique`]).
struct Names {
    /// Component keys, their `PascalCase` forms and the names given so far.
    taken: BTreeSet<String>,
    /// Per [`pascal_case`] base name, the number to try next. `taken` only grows, so every number
    /// below it is taken and the search resumes there: each name is probed once per base.
    next: BTreeMap<String, usize>,
}

impl Names {
    fn new(taken: BTreeSet<String>) -> Self {
        Self {
            taken,
            next: BTreeMap::new(),
        }
    }

    /// With the names of `schemas` and their [`pascal_case`] forms taken.
    fn of(schemas: &Map<String, Value>) -> Self {
        Self::new(
            schemas
                .keys()
                .flat_map(|name| [name.clone(), pascal_case(name)])
                .collect(),
        )
    }

    /// The definition name for `words`: its [`pascal_case`] form, or the first of `<name>2`,
    /// `<name>3`, ... not taken, which it is added to. A component keeps its own name.
    fn unique(&mut self, words: &str) -> String {
        let base: String = pascal_case(words);
        let mut name: String = base.clone();
        if self.taken.contains(&name) {
            let number: &mut usize = self.next.entry(base.clone()).or_insert(2);
            loop {
                name = format!("{base}{number}");
                *number += 1;
                if !self.taken.contains(&name) {
                    break;
                }
            }
        }
        self.taken.insert(name.clone());
        name
    }
}

/// The `$ref` to component `name` once it is under `container`: `#/definitions/a~1b`.
fn component_reference(container: &str, name: &str) -> String {
    let mut reference: String = "#".to_string();
    // A container of several segments (`components/schemas`) is a pointer of its own.
    push_uri_fragment(container.split('/').chain([name]), &mut reference);
    reference
}

/// How the schemas of `components/schemas` are rewritten.
struct Rewrite {
    schema_object: SchemaObject,
    /// The dialect the schemas are read in when the document's `jsonSchemaDialect` or the settings
    /// make it another draft than the Schema Object's (for `OpenAPI` 3.0 only strict draft 3,
    /// whose `type`, `extends` and `disallow` hold schemas): the positions it reads schemas at are
    /// rewritten too, and it decides which id is a base.
    read_in: Option<Dialect>,
    /// Where the components are after the rewrite (`definitions`, `$defs`, or
    /// `components/schemas` in a document a `$ref` loaded, which keeps its layout), which each
    /// reference to one is moved to.
    container: &'static str,
    /// The keys of `components/schemas`, which a `discriminator.mapping` value can name.
    names: BTreeSet<String>,
    /// The URI the document was read from, if known.
    document_uri: Option<Uri>,
    /// In a document a `$ref` loaded under a root read from `OpenAPI`: the root's URI and where
    /// its definitions were, so a reference back into the root as written
    /// (`api.json#/components/schemas/Pet`) moves to where the converted root holds it
    /// ([`Rewrite::root_reference`]).
    root: Option<(Uri, Arc<Locations>)>,
    nullable_ref: NullableRef,
    /// [`JsonSchemaSettings::lenient_refs`]: how a reference is read ([`resolve_ref`]).
    lenient_refs: bool,
    /// The dialect the rewritten schemas are validated in.
    dialect: Dialect,
    /// Under [`NullableRef::AllowsNull`], what each component says of `null`.
    null_components: NullComponents,
}

/// Whether a schema accepts `null`, ordered so that `allOf` is the least of its branches and
/// `anyOf` the greatest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NullVerdict {
    Rejects,
    /// Not known: a reference out of `components/schemas`, a circle of references, or a keyword
    /// that is not looked into.
    Unsure,
    Accepts,
}

/// What the components (`OpenAPI` 3.0, as written) say of `null` ([`Rewrite::null_components`]).
#[derive(Debug, Default)]
struct NullComponents {
    verdicts: BTreeMap<String, NullVerdict>,
    /// The components that accept `null` and whose type shows it, so a nullable `$ref` to one is
    /// not wrapped again.
    typed: BTreeSet<String>,
}

/// A schema that applies to the same value as the one it is found in ([`Rewrite::in_place`]).
struct InPlace<'a> {
    /// `None` when it is no schema object.
    map: Option<&'a Map<String, Value>>,
    base: Option<usize>,
    /// The component its `$ref` names; `None` without a `$ref`, or when it names something else.
    component: Option<String>,
    /// The branches of its `allOf`, `anyOf`, `oneOf` and `not`, as positions in the list.
    branches: [Range<usize>; 4],
}

/// The keywords whose schemas [`Rewrite::in_place`] follows, in the order of
/// [`InPlace::branches`].
const IN_PLACE_KEYWORDS: [&str; 4] = ["allOf", "anyOf", "oneOf", "not"];

impl Rewrite {
    /// Rewrites every schema object below `schemas` (walked through the subschema positions of
    /// the Schema Object's draft, with an explicit stack): each reference to `components/schemas`
    /// (a `$ref` and a `discriminator.mapping` value) to the container the components move to
    /// and, under `OpenAPI` 3.0, each `nullable`. A `$ref` into any other part of `components`
    /// (`#/components/parameters/P/schema`) is an [`OpenApiError::UnsupportedReference`]: only
    /// `components/schemas` is kept. A document a `$ref` loaded keeps its layout
    /// ([`LOADED_CONTAINER`]), so there such a `$ref` stays as written and resolves in place.
    ///
    /// A value a `$ref` names where no subschema position holds it (an `enum` member, a
    /// `default`, a value under an unknown keyword) is a schema too: the registry reads a ref's
    /// target as one. The value stays as written, since it is data too (an `enum` compares
    /// against it). When the rewrite would change it, a rewritten copy becomes a component of
    /// its own (`E/enum/0` becomes `EEnum0`) and each `$ref` to the value names that component
    /// instead. Under a nested `$id` the copy would resolve its refs against another base, so
    /// the value and its refs stay as written there.
    ///
    /// Each name of `copies` holds `null` in `schemas`: what applies to the schema it copies
    /// applies to it.
    fn schemas(
        &self,
        schemas: &mut Map<String, Value>,
        copies: &Copies,
    ) -> Result<(), OpenApiError> {
        // The base URIs met so far (each nested `$id` adds one); each node carries its index.
        let mut bases: Vec<Uri> = self.document_uri.iter().cloned().collect();
        let start: Option<usize> = self.document_uri.as_ref().map(|_| 0);
        // The fragments the `$ref`s name in `components/schemas`, as written.
        let mut named: Vec<String> = Vec::new();
        // Last use first, so the first error is the one every use written out would give, and then
        // the fragments by first use, last first, for the same names below.
        let mut uses: Vec<(usize, usize, &mut Value)> = schemas
            .iter_mut()
            .enumerate()
            // A `null` (a copy's place) has nothing to rewrite.
            .filter(|(_, (_, schema))| !schema.is_null())
            .map(|(index, (name, schema))| {
                let last: usize = copies.last_use.get(name).copied().unwrap_or(index);
                (last, index, schema)
            })
            .collect();
        uses.sort_unstable_by_key(|(last, _, _)| std::cmp::Reverse(*last));
        let mut named_by: Vec<(usize, Vec<String>)> = Vec::new();
        for (_, first, schema) in uses {
            let mut fragments: Vec<String> = Vec::new();
            self.rewrite_schemas(vec![(schema, start)], &mut bases, &mut fragments)?;
            named_by.push((first, fragments));
        }
        named_by.sort_unstable_by_key(|(first, _)| std::cmp::Reverse(*first));
        named.extend(named_by.into_iter().flat_map(|(_, fragments)| fragments));
        // Built for the first copy: most documents have none.
        let mut taken: Option<Names> = None;
        // Each `$ref` to a value with a rewritten copy (as rewritten above), and the copy's.
        let mut hoisted: BTreeMap<String, String> = BTreeMap::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while let Some(fragment) = named.pop() {
            if !seen.insert(fragment.clone()) {
                continue;
            }
            let Some((name, pointer, base)) =
                self.named_value(schemas, copies, &fragment, &mut bases, start)
            else {
                continue;
            };
            let Some(value) = schemas
                .get(copies.holder(&name))
                .and_then(|schema: &Value| schema.pointer(pointer.as_str()))
            else {
                continue;
            };
            if base != start {
                continue;
            }
            let mut copy: Value = value.clone();
            self.rewrite_schemas(vec![(&mut copy, base)], &mut bases, &mut named)?;
            if copy == *value {
                continue;
            }
            let taken: &mut Names = taken.get_or_insert_with(|| Names::of(schemas));
            let component: String = taken.unique(&format!(
                "{name} {}",
                pointer.segments().collect::<Vec<&str>>().join(" ")
            ));
            let rest: &str = fragment
                .strip_prefix(COMPONENTS_SCHEMAS)
                .unwrap_or_default();
            hoisted.insert(
                format!("#/{}{rest}", self.container),
                component_reference(self.container, &component),
            );
            schemas.insert(component, copy);
        }
        if !hoisted.is_empty() {
            self.repoint_references(schemas, &hoisted);
        }
        Ok(())
    }

    /// Where the keyword `key` holds schemas: in the dialect they are read in, or in the Schema
    /// Object's draft.
    fn subschemas(&self, key: &str) -> Option<SubschemaPosition> {
        let position = |dialect: Dialect| dialect.keyword(key).and_then(|k| k.subschemas);
        self.read_in
            .and_then(position)
            .or_else(|| position(self.schema_object.dialect()))
    }

    /// Points each `$ref` below `schemas` (walked through the subschema positions)
    /// that `hoisted` maps at the component it maps to: the rewritten copy of the data value it
    /// named ([`Rewrite::schemas`]).
    fn repoint_references(
        &self,
        schemas: &mut Map<String, Value>,
        hoisted: &BTreeMap<String, String>,
    ) {
        let mut stack: Vec<&mut Value> = schemas.values_mut().collect();
        while let Some(node) = stack.pop() {
            let Value::Object(map) = node else {
                continue;
            };
            if let Some(Value::String(reference)) = map.get_mut("$ref")
                && let Some(component) = hoisted.get(reference.as_str())
            {
                reference.clone_from(component);
            }
            for (key, child) in map.iter_mut() {
                let Some(position) = self.subschemas(key) else {
                    continue;
                };
                match (position, child) {
                    (
                        SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                        Value::Array(items),
                    ) => stack.extend(items.iter_mut()),
                    (SubschemaPosition::Map, Value::Object(entries)) => {
                        stack.extend(entries.values_mut());
                    }
                    (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                        stack.push(child);
                    }
                    (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
                }
            }
        }
    }

    /// The base below `map` (a schema at `base`): its `$id`'s (draft 4: `id`; up to draft 7
    /// ignored beside `$ref`, as every sibling is), added to `bases`, else `base`.
    fn base_of(
        &self,
        map: &Map<String, Value>,
        base: Option<usize>,
        bases: &mut Vec<Uri>,
    ) -> Option<usize> {
        let dialect: Dialect = self.read_in.unwrap_or_else(|| self.schema_object.dialect());
        let ignores_id: bool =
            dialect.ref_siblings == RefSiblings::Ignored && map.contains_key("$ref");
        if let (Some(index), Some(Value::String(id)), false) =
            (base, map.get(dialect.id_keyword()), ignores_id)
            && let Ok(uri) = resolve_uri(&bases[index], id)
        {
            bases.push(uri);
            return Some(bases.len() - 1);
        }
        base
    }

    /// Where the `#/components/schemas` fragment `fragment` names a value no subschema position
    /// holds, as the component's name, the JSON Pointer of the value in it and the base of the
    /// schema holding it: the pointer is followed through the subschema positions of the
    /// draft until a token is no subschema keyword. `None` when it stays at subschema positions
    /// (walked already), names no object (no schema to rewrite) or does not resolve.
    fn named_value(
        &self,
        schemas: &Map<String, Value>,
        copies: &Copies,
        fragment: &str,
        bases: &mut Vec<Uri>,
        start: Option<usize>,
    ) -> Option<(String, JsonPointer, Option<usize>)> {
        let pointer: std::borrow::Cow<'_, str> = fragment_to_pointer(
            fragment
                .strip_prefix(COMPONENTS_SCHEMAS)?
                .strip_prefix('/')?,
        )?;
        let tokens: Vec<String> = pointer
            .split('/')
            .map(decode_token)
            .collect::<Result<Vec<String>, _>>()
            .ok()?;
        let (name, rest) = tokens.split_first()?;
        let mut node: &Value = schemas.get(copies.holder(name))?;
        let mut base: Option<usize> = start;
        let mut at: usize = 0;
        while at < rest.len() {
            let map: &Map<String, Value> = node.as_object()?;
            base = self.base_of(map, base, bases);
            let token: &str = rest[at].as_str();
            let child: &Value = map.get(token)?;
            let key: Option<&str> = rest.get(at + 1).map(String::as_str);
            // As [`Rewrite::rewrite_schemas`] walks them.
            let next: Option<&Value> = match (self.subschemas(token), child) {
                (
                    Some(SubschemaPosition::Array | SubschemaPosition::SingleOrArray),
                    Value::Array(items),
                ) => {
                    at += 1;
                    Some(items.get(key?.parse::<usize>().ok()?)?)
                }
                (Some(SubschemaPosition::Map), Value::Object(entries)) => {
                    at += 1;
                    Some(entries.get(key?)?)
                }
                (Some(SubschemaPosition::Single | SubschemaPosition::SingleOrArray), child) => {
                    Some(child)
                }
                _ => None,
            };
            let Some(next) = next else {
                let pointer: JsonPointer =
                    JsonPointer::from_segments(rest.iter().map(String::as_str));
                let named: &Value = node.pointer(
                    JsonPointer::from_segments(rest[at..].iter().map(String::as_str)).as_str(),
                )?;
                return named.is_object().then(|| (name.clone(), pointer, base));
            };
            node = next;
            at += 1;
        }
        None
    }

    /// Rewrites each schema of `stack` and the schemas below it (see [`Rewrite::schemas`]),
    /// adding to `named` each `#/components/schemas` fragment a `$ref` there names.
    fn rewrite_schemas(
        &self,
        mut stack: Vec<(&mut Value, Option<usize>)>,
        bases: &mut Vec<Uri>,
        named: &mut Vec<String>,
    ) -> Result<(), OpenApiError> {
        while let Some((node, base)) = stack.pop() {
            let Value::Object(map) = node else {
                continue;
            };
            if self.schema_object == SchemaObject::Draft04 {
                // Strict draft 3 has other keywords that reject `null` than 3.0's
                // (`extends`, `disallow`), so there every nullable reference is wrapped: a spare
                // `null` branch changes nothing.
                let wrap_reference: bool = self.nullable_ref == NullableRef::AllowsNull
                    && map.get("nullable") == Some(&Value::Bool(true))
                    && is_reference_schema(map)
                    && (self.dialect.strict_draft3()
                        || !self.reference_allows_null(map, base.map(|index| &bases[index])));
                apply_nullable(map, wrap_reference.then(|| self.dialect.any_of_keyword()));
            }
            // OAS 3.1 §4.8.24.5: a Schema Object may name the OAS dialect in `$schema`; it is
            // Draft 2020-12 with the OAS vocabulary's annotations, which strict parsing accepts.
            if self.schema_object == SchemaObject::Draft202012
                && let Some(Value::String(uri)) = map.get_mut("$schema")
                && is_openapi_dialect(uri)
            {
                *uri = DRAFT_2020_12_URI.to_string();
            }
            let base: Option<usize> = self.base_of(map, base, bases);
            let base_uri: Option<&Uri> = base.map(|index| &bases[index]);
            if let Some(Value::String(reference)) = map.get_mut("$ref") {
                let local: String = self.local_reference(reference, base_uri);
                if let Some(rest) = local.strip_prefix(COMPONENTS_SCHEMAS)
                    && (rest.is_empty() || rest.starts_with('/'))
                {
                    named.push(local.clone());
                    *reference = format!("#/{}{rest}", self.container);
                } else if let Some(rest) = local.strip_prefix(COMPONENTS)
                    && (rest.is_empty() || rest.starts_with('/'))
                    && self.container != LOADED_CONTAINER
                {
                    return Err(OpenApiError::UnsupportedReference {
                        reference: reference.clone(),
                    });
                } else if local.starts_with('#') {
                    *reference = local;
                } else if let Some(moved) = self.root_reference(reference, base_uri) {
                    *reference = moved;
                }
            }
            if let Some(Value::Object(discriminator)) = map.get_mut("discriminator")
                && let Some(Value::Object(mapping)) = discriminator.get_mut("mapping")
            {
                for value in mapping.values_mut() {
                    if let Value::String(target) = value {
                        self.rewrite_mapping(target, base_uri);
                    }
                }
            }
            // OAS 3.2 §4.24.1: `defaultMapping` names a schema the way a `mapping` value does.
            if let Some(Value::Object(discriminator)) = map.get_mut("discriminator")
                && let Some(Value::String(target)) = discriminator.get_mut("defaultMapping")
            {
                self.rewrite_mapping(target, base_uri);
            }
            for (key, child) in map.iter_mut() {
                let Some(position) = self.subschemas(key) else {
                    continue;
                };
                match (position, child) {
                    (
                        SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                        Value::Array(items),
                    ) => stack.extend(items.iter_mut().map(|item| (item, base))),
                    (SubschemaPosition::Map, Value::Object(entries)) => {
                        stack.extend(entries.values_mut().map(|entry| (entry, base)));
                    }
                    (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
                        stack.push((child, base));
                    }
                    (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
                }
            }
        }
        Ok(())
    }

    /// `reference` as a fragment-only reference when it names the document itself: as written
    /// when it already is one, its fragment (`#` when it has none) when it resolves against
    /// `base` to the document's own URI (`petstore.yaml#/components/schemas/Pet` read from
    /// `file:///api/petstore.yaml`), else as written.
    fn local_reference(&self, reference: &str, base: Option<&Uri>) -> String {
        if reference.starts_with('#') {
            return reference.to_string();
        }
        let (Some(document), Some(base)) = (&self.document_uri, base) else {
            return reference.to_string();
        };
        let Ok(resolved) = resolve_ref(base, reference, self.lenient_refs) else {
            return reference.to_string();
        };
        if resolved.strip_fragment().normalize() != document.strip_fragment().normalize() {
            return reference.to_string();
        }
        match reference.split_once('#') {
            Some((_, fragment)) => format!("#{fragment}"),
            None => "#".to_string(),
        }
    }

    /// What each component says of `null` once every nullable reference to a schema that may
    /// reject it is wrapped. A component is judged after those it applies in place (with an
    /// explicit stack), so each is judged once, and a reference is judged only by verdicts that do
    /// not rest on it: a component that a circle of references leads back to is never
    /// [`NullVerdict::Accepts`], which would leave every reference of the circle unwrapped.
    fn null_components(&self, schemas: &Map<String, Value>) -> NullComponents {
        let mut found: NullComponents = NullComponents::default();
        let mut begun: BTreeSet<&str> = BTreeSet::new();
        let mut in_circle: BTreeSet<&str> = BTreeSet::new();
        let mut stack: Vec<&str> = schemas.keys().map(String::as_str).collect();
        while let Some(&name) = stack.last() {
            let Some(Value::Object(map)) = schemas.get(name) else {
                stack.pop();
                continue;
            };
            if found.verdicts.contains_key(name) {
                stack.pop();
                continue;
            }
            let base: Option<&Uri> = self.document_uri.as_ref();
            let parts: Vec<InPlace<'_>> = self.in_place(map, base);
            if begun.insert(name) {
                for component in parts.iter().filter_map(|part| part.component.as_deref()) {
                    let Some((component, _)) = schemas.get_key_value(component) else {
                        continue;
                    };
                    if found.verdicts.contains_key(component) {
                        continue;
                    }
                    if begun.contains(component.as_str()) {
                        in_circle.insert(component);
                    } else {
                        stack.push(component);
                    }
                }
                continue;
            }
            stack.pop();
            let is_nullable_reference: bool =
                map.get("nullable") == Some(&Value::Bool(true)) && is_reference_schema(map);
            let mut verdict: NullVerdict = if is_nullable_reference {
                NullVerdict::Accepts
            } else {
                self.null_verdict(&parts, &found.verdicts)
            };
            if in_circle.contains(name) {
                verdict = verdict.min(NullVerdict::Unsure);
            }
            if verdict == NullVerdict::Accepts
                && (is_nullable_reference
                    || type_and_enum_allow_null(map)
                    || (is_reference_schema(map) && references(&parts, &found.typed)))
            {
                found.typed.insert(name.to_string());
            }
            found.verdicts.insert(name.to_string(), verdict);
        }
        found
    }

    /// Whether the reference schema `map` ([`is_reference_schema`]), below base URI `base`,
    /// allows `null` without a wrap: what it names does, and so does every keyword beside it.
    fn reference_allows_null(&self, map: &Map<String, Value>, base: Option<&Uri>) -> bool {
        let parts: Vec<InPlace<'_>> = self.in_place(map, base);
        references(&parts, &self.null_components.typed)
            && self.null_verdict(&parts, &self.null_components.verdicts) == NullVerdict::Accepts
    }

    /// `map`, below base URI `base`, then every schema below it that applies to the same value.
    /// Each one's branches come after it.
    fn in_place<'a>(&self, map: &'a Map<String, Value>, base: Option<&Uri>) -> Vec<InPlace<'a>> {
        let part = |map: Option<&'a Map<String, Value>>, base: Option<usize>| InPlace {
            map,
            base,
            component: None,
            branches: std::array::from_fn(|_| 0..0),
        };
        let mut bases: Vec<Uri> = base.into_iter().cloned().collect();
        let mut parts: Vec<InPlace<'a>> = vec![part(Some(map), base.map(|_| 0))];
        let mut at: usize = 0;
        while at < parts.len() {
            if let Some(map) = parts[at].map {
                let base: Option<usize> = self.base_of(map, parts[at].base, &mut bases);
                parts[at].component = map
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|r| self.component_named(r, base.map(|index| &bases[index])));
                if !self.ignores_siblings(map) {
                    for (index, key) in IN_PLACE_KEYWORDS.into_iter().enumerate() {
                        let branches: &[Value] = match map.get(key) {
                            Some(Value::Array(branches)) => branches,
                            Some(branch) => std::slice::from_ref(branch),
                            None => &[],
                        };
                        let start: usize = parts.len();
                        parts.extend(branches.iter().map(|b| part(b.as_object(), base)));
                        parts[at].branches[index] = start..parts.len();
                    }
                }
            }
            at += 1;
        }
        parts
    }

    /// What the first of `parts` ([`Rewrite::in_place`]) says of `null`, by the `verdicts` of the
    /// components. A nullable reference among its branches accepts it: it is wrapped if need be.
    fn null_verdict(
        &self,
        parts: &[InPlace<'_>],
        verdicts: &BTreeMap<String, NullVerdict>,
    ) -> NullVerdict {
        let mut judged: Vec<NullVerdict> = vec![NullVerdict::Unsure; parts.len()];
        for (at, part) in parts.iter().enumerate().rev() {
            let Some(map) = part.map else {
                continue;
            };
            let nullable: bool = map.get("nullable") == Some(&Value::Bool(true));
            if nullable && at > 0 && is_reference_schema(map) {
                judged[at] = NullVerdict::Accepts;
                continue;
            }
            let mut verdict: NullVerdict = NullVerdict::Accepts;
            if map.contains_key("$ref") {
                let named: Option<&NullVerdict> =
                    part.component.as_ref().and_then(|name| verdicts.get(name));
                verdict = named.copied().unwrap_or(NullVerdict::Unsure);
            }
            if !self.ignores_siblings(map) {
                if map.contains_key("type") && !nullable && !type_includes_null(map)
                    || !enum_allows_null(map)
                {
                    verdict = NullVerdict::Rejects;
                }
                // Keywords draft 4 lacks, in case the settings read the document in another.
                if ["const", "if", "$dynamicRef", "$recursiveRef"]
                    .iter()
                    .any(|key| map.contains_key(*key) && self.dialect.keyword(key).is_some())
                {
                    verdict = verdict.min(NullVerdict::Unsure);
                }
                let [all_of, any_of, one_of, not] =
                    part.branches.each_ref().map(|range| &judged[range.clone()]);
                verdict = all_of
                    .iter()
                    .copied()
                    .chain(any_of.iter().copied().max())
                    .chain((!one_of.is_empty()).then(|| one_of_verdict(one_of)))
                    .chain(not.iter().map(|branch| match branch {
                        NullVerdict::Accepts => NullVerdict::Rejects,
                        NullVerdict::Unsure => NullVerdict::Unsure,
                        NullVerdict::Rejects => NullVerdict::Accepts,
                    }))
                    .fold(verdict, NullVerdict::min);
            }
            judged[at] = verdict;
        }
        judged[0]
    }

    /// Whether the keywords beside `map`'s `$ref`, if it has one, are ignored.
    fn ignores_siblings(&self, map: &Map<String, Value>) -> bool {
        self.dialect.ref_siblings == RefSiblings::Ignored && map.contains_key("$ref")
    }

    /// The name of the component that `reference`, read against `base`, points at.
    fn component_named(&self, reference: &str, base: Option<&Uri>) -> Option<String> {
        let local: String = self.local_reference(reference, base);
        let token: &str = local
            .strip_prefix(COMPONENTS_SCHEMAS)?
            .strip_prefix('/')
            .filter(|token| !token.contains('/'))?;
        decode_token(&fragment_to_pointer(token)?).ok()
    }

    /// Rewrites a `discriminator.mapping` value: a component's name (`Cat`, which wins over
    /// reading it as a relative reference) becomes the `$ref` to the component, and a reference to
    /// one (`#/components/schemas/Cat`, or through the document's own URI) moves to the container.
    /// Any other value is left as written: `discriminator` is an annotation, never resolved.
    fn rewrite_mapping(&self, target: &mut String, base: Option<&Uri>) {
        let container: &'static str = self.container;
        if self.names.contains(target.as_str()) {
            *target = component_reference(container, target);
            return;
        }
        let local: String = self.local_reference(target, base);
        if let Some(rest) = local.strip_prefix(COMPONENTS_SCHEMAS)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            *target = format!("#/{container}{rest}");
        } else if !local.starts_with('#')
            && let Some(moved) = self.root_reference(target, base)
        {
            *target = moved;
        }
    }

    /// In a document a `$ref` loaded ([`Rewrite::root`]): `reference`, read against `base`, moved
    /// to where the converted root holds the schema ([`Locations::convert_reference`]).
    fn root_reference(&self, reference: &str, base: Option<&Uri>) -> Option<String> {
        let ((root_uri, locations), base) = (self.root.as_ref()?, base?);
        let resolved: Uri = resolve_ref(base, reference, self.lenient_refs).ok()?;
        locations.convert_reference(root_uri, reference, &resolved)
    }
}

/// What a `oneOf` of `branches` says of `null`: exactly one must accept it.
fn one_of_verdict(branches: &[NullVerdict]) -> NullVerdict {
    let count = |verdict: NullVerdict| branches.iter().filter(|v| **v == verdict).count();
    match (count(NullVerdict::Accepts), count(NullVerdict::Unsure)) {
        (1, 0) => NullVerdict::Accepts,
        (0 | 1, 1..) => NullVerdict::Unsure,
        _ => NullVerdict::Rejects,
    }
}

/// Whether the reference schema `parts` starts with ([`is_reference_schema`]) names a component
/// in `names`, with its `$ref` or that of its one `allOf` branch.
fn references(parts: &[InPlace<'_>], names: &BTreeSet<String>) -> bool {
    let [all_of, ..] = &parts[0].branches;
    let has_reference: bool = parts[0].map.is_some_and(|map| map.contains_key("$ref"));
    let at: usize = if has_reference { 0 } else { all_of.start };
    parts[at]
        .component
        .as_ref()
        .is_some_and(|name| names.contains(name))
}

/// Reads `OpenAPI` 3.0's boolean `nullable` into `schema`'s `type`: `true` adds `"null"` to an
/// explicit `type` (`OpenAPI` 3.0.3 §4.7.24.1: without `type` it has no effect). `enum` is left as
/// written, so a nullable enum allows `null` only when it lists it. A `nullable` that is not a
/// boolean is left as an unknown keyword. With `wrap_reference`, a keyword whose schemas are
/// alternatives (under [`NullableRef::AllowsNull`], for a reference that may not already allow
/// `null`: [`Rewrite::reference_allows_null`]), `nullable: true` beside a `$ref` (whose siblings
/// 3.0 ignores) or beside an `allOf` holding only one `$ref` wraps the schema as
/// `{"anyOf": [<schema>, {"type": "null"}]}` instead.
fn apply_nullable(schema: &mut Map<String, Value>, wrap_reference: Option<&str>) {
    let Some(&Value::Bool(nullable)) = schema.get("nullable") else {
        return;
    };
    schema.remove("nullable");
    if !nullable {
        return;
    }
    if let Some(any_of) = wrap_reference
        && is_reference_schema(schema)
    {
        let inner: Map<String, Value> = std::mem::take(schema);
        let mut null: Map<String, Value> = Map::new();
        null.insert("type".to_string(), Value::String("null".to_string()));
        schema.insert(
            any_of.to_string(),
            Value::Array(vec![Value::Object(inner), Value::Object(null)]),
        );
        return;
    }
    let Some(types) = schema.get_mut("type") else {
        return;
    };
    match types {
        Value::String(name) if name != "null" => {
            let name: String = std::mem::take(name);
            *types = Value::Array(vec![Value::String(name), Value::String("null".to_string())]);
        }
        Value::Array(names) if !names.iter().any(|name| name == "null") => {
            names.push(Value::String("null".to_string()));
        }
        _ => {}
    }
}

/// Whether the `OpenAPI` 3.0 `schema` has a `type` that includes `"null"` or has `nullable: true`
/// beside it, and no `enum` that lacks `null`.
fn type_and_enum_allow_null(schema: &Map<String, Value>) -> bool {
    let nullable: bool = schema.get("nullable") == Some(&Value::Bool(true));
    (type_includes_null(schema) || (nullable && schema.contains_key("type")))
        && enum_allows_null(schema)
}

/// Whether `schema`'s `enum`, if it has one, lists `null` (`nullable` leaves `enum` as written).
pub(crate) fn enum_allows_null(schema: &Map<String, Value>) -> bool {
    match schema.get("enum") {
        Some(Value::Array(values)) => values.contains(&Value::Null),
        _ => true,
    }
}

/// Whether `schema`'s `type` is or lists `"null"`.
fn type_includes_null(schema: &Map<String, Value>) -> bool {
    match schema.get("type") {
        Some(Value::String(name)) => name == "null",
        Some(Value::Array(names)) => names.iter().any(|name| name == "null"),
        _ => false,
    }
}

/// Whether `schema` stands for a referenced schema: it has a `$ref`, or an `allOf` of exactly
/// one schema object whose only keyword is `$ref` (`allOf: [{$ref: ...}]`).
fn is_reference_schema(schema: &Map<String, Value>) -> bool {
    if schema.contains_key("$ref") {
        return true;
    }
    matches!(
        schema.get("allOf"),
        Some(Value::Array(entries))
            if matches!(entries.as_slice(), [Value::Object(entry)]
                if entry.len() == 1 && entry.contains_key("$ref"))
    )
}

#[cfg(test)]
mod tests {
    use super::{
        Converted, Found, LoadedOpenApi, Located, Locations, Names, NullComponents, Once,
        OpenApiKeywords, OpenApiSource, Part, References, Rewrite, SchemaObject, Uses,
        convert_loaded, document_operation_schemas, is_openapi_dialect, is_openapi_document,
        is_openapi_object_field, pascal_case, push_schema, schema_objects, to_json_schema,
    };
    use crate::RefSiblings;
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::SpecVersion;
    use crate::json_schema::dialect::IntegerSemantics;
    use crate::json_schema::error::OpenApiError;
    use crate::json_schema::json_schema::Schema;
    use crate::json_schema::registry::{Registry, Uri, parse_uri};
    use crate::json_schema::settings::{
        InputFormat, JsonSchemaSettings, NullableRef, OperationSchemas,
    };
    use crate::validator::CompiledSchema;
    use serde_json::{Map, Value, json};
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::Arc;

    fn openapi() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .build()
    }

    fn convert(document: Value) -> Value {
        to_json_schema(document, &openapi())
            .expect("convert")
            .document
    }

    /// `openapi()` read from `file:///api/petstore.yaml`.
    fn petstore() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_document_uri("file:///api/petstore.yaml")
            .build()
    }

    fn allows_null() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_nullable_ref(NullableRef::AllowsNull)
            .build()
    }

    /// The `components/schemas` entry `Pet` of `document` (3.0.3) once converted with `settings`.
    fn pet_30(pet: &Value, settings: &JsonSchemaSettings) -> Value {
        to_json_schema(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Pet": pet, "Cat": {"type": "object"}}},
            }),
            settings,
        )
        .expect("convert")
        .document["definitions"]["Pet"]
            .clone()
    }

    fn convert_error(document: Value, settings: &JsonSchemaSettings) -> OpenApiError {
        to_json_schema(document, settings).expect_err("not convertible")
    }

    /// [`allows_null`] with draft 3 forced on the document.
    fn allows_null_draft_03() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_nullable_ref(NullableRef::AllowsNull)
            .forced_spec_version(SpecVersion::Draft03)
            .build()
    }

    #[test]
    fn schema_objects_shared_by_operations_are_listed_once() {
        let operation = json!({"responses": {"200": {"$ref": "#/components/responses/R"}}});
        let document = json!({
            "openapi": "3.0.3",
            "paths": {
                "/a": {"$ref": "#/components/x-paths/p"},
                "/b": {"$ref": "#/components/x-paths/p"},
                "/c": {"get": operation, "put": operation}
            },
            "components": {
                "x-paths": {"p": {"get": operation}},
                "responses": {"R": {
                    "content": {"a/b": {"schema": {"$ref": "#/components/schemas/S"}}},
                    "headers": {"H": {"schema": {"type": "string"}}}
                }},
                "schemas": {"S": {}}
            }
        });
        let expected: Vec<String> = [
            "/components/schemas/S",
            "/components/responses/R/content/a~1b/schema",
            "/components/responses/R/headers/H/schema",
        ]
        .map(str::to_string)
        .to_vec();
        let actual: Vec<String> = schema_objects(&document, &openapi())
            .expect("a document it can read")
            .locations
            .iter()
            .map(|at: &JsonPointer| at.as_str().to_string())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_path_item_is_read_again_only_for_fields_that_hold_schemas() {
        let documents: [Value; 3] = [
            json!({"get": {}, "summary": "a", "servers": []}),
            json!({"summary": "b"}),
            json!({"parameters": []}),
        ];
        let get: &Value = &documents[0]["get"];
        let mut found: Found<'_> = Found {
            schemas: Vec::new(),
            uses: Uses::Once(Once::default()),
        };
        let expected: [bool; 3] = [true, false, true];
        let actual: [bool; 3] = documents.each_ref().map(|item: &Value| {
            let mut fields: BTreeMap<&str, Located<'_>> = item
                .as_object()
                .expect("an object")
                .iter()
                .map(|(field, value)| (field.as_str(), (value, Vec::new())))
                .collect();
            fields.insert("get", (get, Vec::new()));
            found.enters_path_item(&fields)
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_components_become_draft4_definitions() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"Pet": {"type": "string"}},
        });
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"type": "string"}}},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_components_become_2020_12_defs() {
        let expected: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"Pet": {"type": "string"}},
        });
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Pet": {"type": "string"}}},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_32_components_become_2020_12_defs() {
        let expected: Value = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"Pet": {"type": "string"}},
        });
        let actual: Value = convert(json!({
            "openapi": "3.2.0",
            "components": {"schemas": {"Pet": {"type": "string"}}},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_json_schema_dialect_becomes_schema() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-07/schema#"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "http://json-schema.org/draft-07/schema#",
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_openapi_dialect_reads_as_2020_12() {
        let expected: Value = json!({"$schema": "https://json-schema.org/draft/2020-12/schema"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "https://spec.openapis.org/oas/3.1/dialect/base",
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_openapi_dialect_reads_as_2020_12() {
        let expected: Value = json!({
            "$id": "https://example.com/pet",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
        });
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Pet": {
                "$id": "https://example.com/pet",
                "$schema": "https://spec.openapis.org/oas/3.1/dialect/base",
                "type": "object",
            }}},
        }))["$defs"]["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nested_openapi_dialect_reads_as_2020_12() {
        let expected: Value = json!("https://json-schema.org/draft/2020-12/schema");
        let actual: Value = convert(json!({
            "openapi": "3.2.0",
            "components": {"schemas": {"Pet": {"properties": {"tag": {
                "$id": "https://example.com/tag",
                "$schema": "https://spec.openapis.org/oas/3.2/dialect/2025-09-17",
            }}}}},
        }))["$defs"]["Pet"]["properties"]["tag"]["$schema"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_non_dialect_openapi_uri_is_kept_as_the_dialect() {
        let expected: Value = json!({"$schema": "https://spec.openapis.org/oas/3.1/meta/base"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "https://spec.openapis.org/oas/3.1/meta/base",
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_non_dialect_openapi_uris_are_kept() {
        let expected: Vec<Value> = vec![
            json!("https://spec.openapis.org/oas/3.1/meta/base"),
            json!("https://spec.openapis.org/oas/3.1/schema/2022-10-07"),
            json!("https://spec.openapis.org/oas/3.1/vocab/base"),
            json!("https://spec.openapis.org/oas/dialect"),
        ];
        let actual: Vec<Value> = expected
            .iter()
            .map(|uri| {
                convert(json!({
                    "openapi": "3.1.0",
                    "components": {"schemas": {"Pet": {
                        "$id": "https://example.com/pet",
                        "$schema": uri,
                    }}},
                }))["$defs"]["Pet"]["$schema"]
                    .clone()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_dialect_uris_are_recognised_by_their_dialect_segment() {
        let expected: Vec<bool> = vec![true, true, true, false, false, false, false];
        let actual: Vec<bool> = [
            "https://spec.openapis.org/oas/3.1/dialect/base",
            "https://spec.openapis.org/oas/3.1/dialect/2024-11-10",
            "https://spec.openapis.org/oas/3.2/dialect/2025-09-17",
            "https://spec.openapis.org/oas/3.1/meta/base",
            "https://spec.openapis.org/oas/3.1/schema/2022-10-07",
            "https://spec.openapis.org/oas/dialect/base",
            "https://example.com/oas/3.1/dialect/base",
        ]
        .into_iter()
        .map(is_openapi_dialect)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_json_schema_dialect_is_kept() {
        let expected: Value = json!("http://json-schema.org/draft-07/schema#");
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Pet": {
                "$id": "https://example.com/pet",
                "$schema": "http://json-schema.org/draft-07/schema#",
            }}},
        }))["$defs"]["Pet"]["$schema"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_without_components_has_no_definitions() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-04/schema#"});
        let actual: Value = convert(json!({"openapi": "3.0.0", "paths": {}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn components_without_schemas_have_no_definitions() {
        let expected: Value = json!({"$schema": "http://json-schema.org/draft-04/schema#"});
        let actual: Value = convert(json!({"openapi": "3.0.0", "components": {}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn components_schemas_reference_moves_to_definitions() {
        let expected: Value = json!({"$ref": "#/definitions/Owner"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Pet": {"properties": {"owner": {"$ref": "#/components/schemas/Owner"}}},
                "Owner": {},
            }},
        }))["definitions"]["Pet"]["properties"]["owner"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn components_schemas_reference_moves_to_defs() {
        let expected: Value = json!({"$ref": "#/$defs/Owner/properties/name"});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {
                "Pet": {"prefixItems": [{"$ref": "#/components/schemas/Owner/properties/name"}]},
                "Owner": {},
            }},
        }))["$defs"]["Pet"]["prefixItems"][0]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_another_document_is_unchanged() {
        let expected: Value = json!({"$ref": "common.json#/components/schemas/Owner"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Pet": {"items": {"$ref": "common.json#/components/schemas/Owner"}},
            }},
        }))["definitions"]["Pet"]["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_sharing_only_the_schemas_prefix_is_an_unsupported_component() {
        // `schemasX` is another `components` entry, not `schemas`, so it is not moved.
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/schemasX/Owner".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Pet": {"$ref": "#/components/schemasX/Owner"}}},
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_string_inside_a_value_keyword_is_unchanged() {
        let expected: Value = json!([{"$ref": "#/components/schemas/Owner"}]);
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"enum": [{"$ref": "#/components/schemas/Owner"}]}}},
        }))["definitions"]["Pet"]["enum"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// A value a ref names inside a data keyword is a schema (the registry reads a ref's target
    /// as one) and data: it stays as written, and a rewritten copy (its refs following the
    /// components, its `nullable` applied) becomes a component the refs name.
    #[test]
    fn a_value_a_ref_names_inside_a_value_keyword_is_hoisted_as_a_rewritten_copy() {
        let pet: Value = json!({
            "enum": [
                {"$ref": "#/components/schemas/Owner", "x": {"$ref": "#/components/schemas/Owner"}},
                {"$ref": "#/components/schemas/Owner"}
            ],
            "const": {"type": "string", "nullable": true},
            "default": {"type": "string"},
            "properties": {
                "a": {"$ref": "#/components/schemas/Pet/enum/0"},
                "b": {"$ref": "#/components/schemas/Pet/const"},
                "c": {"$ref": "#/components/schemas/Pet/default"}
            }
        });
        let expected: Value = json!({
            "Owner": {"type": "string"},
            "Pet": {
                "enum": pet["enum"].clone(),
                "const": pet["const"].clone(),
                "default": {"type": "string"},
                "properties": {
                    "a": {"$ref": "#/definitions/PetEnum0"},
                    "b": {"$ref": "#/definitions/PetConst"},
                    "c": {"$ref": "#/definitions/Pet/default"}
                }
            },
            "PetEnum0": {
                "$ref": "#/definitions/Owner",
                "x": {"$ref": "#/components/schemas/Owner"}
            },
            "PetConst": {"type": ["string", "null"]}
        });
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Owner": {"type": "string"}, "Pet": pet}},
        }))["definitions"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// Whether each of `instances` is valid against the 3.0.3 document with components
    /// `schemas`, rooted at `Root`.
    fn openapi_30_root_verdicts(schemas: &Value, instances: &[Value]) -> Vec<bool> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Root")
            .build();
        let schema: crate::Schema = crate::Schema::new_from_serde_value(
            &json!({
                "openapi": "3.0.3",
                "info": {"title": "t", "version": "1"},
                "paths": {},
                "components": {"schemas": schemas}
            }),
            &settings,
        )
        .expect("an OpenAPI 3.0 document");
        instances
            .iter()
            .map(|instance: &Value| crate::validate(&schema, instance).is_ok())
            .collect()
    }

    /// The `enum` keeps comparing against its member as written, while a ref to the member reads
    /// it as a Schema Object (`nullable` applies).
    #[test]
    fn an_enum_member_a_ref_names_keeps_its_data_and_reads_as_a_schema_through_the_ref() {
        let expected: Vec<bool> = vec![true, false, true, true, false];
        let actual: Vec<bool> = openapi_30_root_verdicts(
            &json!({
                "E": {"enum": [{"type": "string", "nullable": true}]},
                "Root": {"properties": {
                    "p": {"$ref": "#/components/schemas/E/enum/0"},
                    "q": {"$ref": "#/components/schemas/E"}
                }}
            }),
            &[
                json!({"q": {"type": "string", "nullable": true}}),
                json!({"q": {"type": ["string", "null"]}}),
                json!({"p": "s"}),
                json!({"p": null}),
                json!({"p": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// A ref into an `enum` member that refs a component resolves through it, and the `enum`
    /// still compares against the member as written.
    #[test]
    fn a_ref_into_an_enum_member_that_refs_a_component_validates_through_it() {
        let expected: Vec<bool> = vec![true, false, true, false];
        let actual: Vec<bool> = openapi_30_root_verdicts(
            &json!({
                "A": {"type": "string"},
                "E": {"enum": [{"$ref": "#/components/schemas/A"}]},
                "Root": {"properties": {
                    "p": {"$ref": "#/components/schemas/E/enum/0"},
                    "q": {"$ref": "#/components/schemas/E"}
                }}
            }),
            &[
                json!({"p": "s"}),
                json!({"p": 1}),
                json!({"q": {"$ref": "#/components/schemas/A"}}),
                json!({"q": {"$ref": "#/definitions/A"}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_true_adds_null_to_type() {
        let expected: Value = json!({"type": ["string", "null"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": "string", "nullable": true}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_false_is_dropped() {
        let expected: Value = json!({"type": "string"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": "string", "nullable": false}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_without_type_has_no_effect() {
        let expected: Value = json!({"allOf": [{"$ref": "#/definitions/Name"}]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "Nick": {"allOf": [{"$ref": "#/components/schemas/Name"}], "nullable": true},
                "Name": {},
            }},
        }))["definitions"]["Nick"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_type_array_gains_null_once() {
        let expected: Value = json!({"type": ["string", "null"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": ["string", "null"], "nullable": true}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_leaves_enum_as_written() {
        let expected: Value = json!({"type": ["string", "null"], "enum": ["a"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Kind": {"type": "string", "enum": ["a"], "nullable": true}}},
        }))["definitions"]["Kind"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_in_a_nested_property_adds_null() {
        let expected: Value = json!({"type": ["integer", "null"]});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"properties": {"age": {"type": "integer", "nullable": true}}}}},
        }))["definitions"]["Pet"]["properties"]["age"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_boolean_nullable_is_kept() {
        let expected: Value = json!({"type": "string", "nullable": "yes"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Name": {"type": "string", "nullable": "yes"}}},
        }))["definitions"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_nullable_is_an_unknown_keyword() {
        let expected: Value = json!({"type": "string", "nullable": true});
        let actual: Value = convert(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Name": {"type": "string", "nullable": true}}},
        }))["$defs"]["Name"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_becomes_the_root() {
        let expected: Value = json!([{"$ref": "#/definitions/Pet"}]);
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Pet")
            .build();
        let actual: Value = to_json_schema(
            json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {}}}}),
            &settings,
        )
        .expect("convert")
        .document["allOf"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_name_is_escaped_in_the_reference() {
        let expected: Value = json!([{"$ref": "#/$defs/a~1b%20c"}]);
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("a/b c")
            .build();
        let actual: Value = to_json_schema(
            json!({"openapi": "3.1.0", "components": {"schemas": {"a/b c": {}}}}),
            &settings,
        )
        .expect("convert")
        .document["allOf"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_openapi_schema_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnknownSchema {
            name: "Cat".to_string(),
        };
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_schema("Cat")
            .build();
        let actual: OpenApiError = convert_error(
            json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {}}}}),
            &settings,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn document_without_openapi_field_is_an_error() {
        let expected: OpenApiError = OpenApiError::MissingVersion;
        let actual: OpenApiError = convert_error(json!({"swagger": "2.0"}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_object_document_is_an_error() {
        let expected: OpenApiError = OpenApiError::MissingVersion;
        let actual: OpenApiError = convert_error(json!(true), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_string_openapi_field_is_an_error() {
        let expected: OpenApiError = OpenApiError::MissingVersion;
        let actual: OpenApiError = convert_error(json!({"openapi": 3}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_2_is_an_unsupported_version() {
        let expected: OpenApiError = OpenApiError::UnsupportedVersion {
            version: "2.0".to_string(),
        };
        let actual: OpenApiError = convert_error(json!({"openapi": "2.0"}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_33_is_an_unsupported_version() {
        let expected: OpenApiError = OpenApiError::UnsupportedVersion {
            version: "3.3.0".to_string(),
        };
        let actual: OpenApiError = convert_error(json!({"openapi": "3.3.0"}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_object_components_is_an_error() {
        let expected: OpenApiError = OpenApiError::InvalidComponents;
        let actual: OpenApiError =
            convert_error(json!({"openapi": "3.0.3", "components": []}), &openapi());
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_object_components_schemas_is_an_error() {
        let expected: OpenApiError = OpenApiError::InvalidComponents;
        let actual: OpenApiError = convert_error(
            json!({"openapi": "3.0.3", "components": {"schemas": []}}),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_integers_stay_numeric() {
        let expected: Option<IntegerSemantics> = Some(IntegerSemantics::Numeric);
        let actual: Option<IntegerSemantics> =
            to_json_schema(json!({"openapi": "3.0.3"}), &openapi())
                .expect("convert")
                .settings
                .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_integer_semantics_setting_wins() {
        let expected: Option<IntegerSemantics> = Some(IntegerSemantics::Lexical);
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .integer_semantics(IntegerSemantics::Lexical)
            .build();
        let actual: Option<IntegerSemantics> =
            to_json_schema(json!({"openapi": "3.0.3"}), &settings)
                .expect("convert")
                .settings
                .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_integer_semantics_follow_the_draft() {
        let expected: Option<IntegerSemantics> = None;
        let actual: Option<IntegerSemantics> =
            to_json_schema(json!({"openapi": "3.1.0"}), &openapi())
                .expect("convert")
                .settings
                .integer_semantics;
        assert_eq!(expected, actual);
    }

    #[test]
    fn converted_document_is_read_as_json_schema() {
        let expected: InputFormat = InputFormat::JsonSchema;
        let actual: InputFormat = to_json_schema(json!({"openapi": "3.1.0"}), &openapi())
            .expect("convert")
            .settings
            .input_format;
        assert_eq!(expected, actual);
    }
    #[test]
    fn reference_into_components_parameters_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/parameters/P/schema".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {
                    "parameters": {"P": {"name": "p", "in": "query", "schema": {"type": "string"}}},
                    "schemas": {"Pet": {"properties": {
                        "p": {"$ref": "#/components/parameters/P/schema"},
                    }}},
                },
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_into_components_responses_is_an_error_under_31() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/responses/R".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.1.0",
                "components": {"schemas": {"Pet": {"items": {"$ref": "#/components/responses/R"}}}},
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_components_itself_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Pet": {"not": {"$ref": "#/components"}}}},
            }),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_sharing_only_the_components_prefix_is_unchanged() {
        let expected: Value = json!({"$ref": "#/componentsX/a"});
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"not": {"$ref": "#/componentsX/a"}}}},
        }))["definitions"]["Pet"]["not"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unsupported_reference_error_names_the_reference() {
        let expected: &str = "unsupported \"$ref\" \"#/components/parameters/P/schema\": only refs into #/components/schemas are supported";
        let actual: String = OpenApiError::UnsupportedReference {
            reference: "#/components/parameters/P/schema".to_string(),
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn escaped_component_references_keep_their_escapes() {
        let expected: Value = json!({
            "slash": {"$ref": "#/definitions/a~1b"},
            "tilde": {"$ref": "#/definitions/c~0d"},
            "both": {"$ref": "#/definitions/~0~1"},
        });
        let actual: Value = convert(json!({
            "openapi": "3.0.3",
            "components": {"schemas": {
                "a/b": {"type": "string"},
                "c~d": {"type": "integer"},
                "~/": {"type": "boolean"},
                "Pet": {"properties": {
                    "slash": {"$ref": "#/components/schemas/a~1b"},
                    "tilde": {"$ref": "#/components/schemas/c~0d"},
                    "both": {"$ref": "#/components/schemas/~0~1"},
                }},
            }},
        }))["definitions"]["Pet"]["properties"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_reference_moves_to_definitions() {
        let expected: Value = json!({"$ref": "#/definitions/Cat"});
        let actual: Value = pet_30(
            &json!({"items": {"$ref": "petstore.yaml#/components/schemas/Cat"}}),
            &petstore(),
        )["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_reference_with_dot_segment_moves_to_definitions() {
        let expected: Value = json!({"$ref": "#/definitions/Cat"});
        let actual: Value = pet_30(
            &json!({"items": {"$ref": "./petstore.yaml#/components/schemas/Cat"}}),
            &petstore(),
        )["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_absolute_reference_moves_to_defs() {
        let expected: Value = json!({"$ref": "#/$defs/Cat"});
        let actual: Value = to_json_schema(
            json!({
                "openapi": "3.1.0",
                "components": {"schemas": {
                    "Cat": {"type": "object"},
                    "Pet": {"items": {"$ref": "file:///api/petstore.yaml#/components/schemas/Cat"}},
                }},
            }),
            &petstore(),
        )
        .expect("convert")
        .document["$defs"]["Pet"]["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_reference_to_another_part_becomes_a_fragment() {
        let expected: Value = json!({"$ref": "#/x-shared/name"});
        let actual: Value = pet_30(
            &json!({"items": {"$ref": "petstore.yaml#/x-shared/name"}}),
            &petstore(),
        )["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_reference_without_fragment_becomes_the_root() {
        let expected: Value = json!({"$ref": "#"});
        let actual: Value =
            pet_30(&json!({"items": {"$ref": "petstore.yaml"}}), &petstore())["items"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_another_file_is_unchanged_with_a_document_uri() {
        let expected: Value = json!({"$ref": "common.yaml#/components/schemas/Cat"});
        let actual: Value = pet_30(
            &json!({"items": {"$ref": "common.yaml#/components/schemas/Cat"}}),
            &petstore(),
        )["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_reference_without_a_document_uri_is_unchanged() {
        let expected: Value = json!({"$ref": "petstore.yaml#/components/schemas/Cat"});
        let actual: Value = pet_30(
            &json!({"items": {"$ref": "petstore.yaml#/components/schemas/Cat"}}),
            &openapi(),
        )["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn own_file_reference_resolves_against_a_nested_id() {
        let expected: Value = json!({
            "$id": "nested/pet.json",
            "properties": {
                "own": {"$ref": "../petstore.yaml#/components/schemas/Cat"},
                "same": {"$ref": "petstore.yaml#/components/schemas/Cat"},
            },
        });
        let mut converted: Value = to_json_schema(
            json!({
                "openapi": "3.1.0",
                "components": {"schemas": {
                    "Cat": {"type": "object"},
                    "Pet": expected.clone(),
                }},
            }),
            &petstore(),
        )
        .expect("convert")
        .document["$defs"]["Pet"]
            .take();
        // `../petstore.yaml` from `file:///api/nested/pet.json` is the document; `petstore.yaml`
        // there is `file:///api/nested/petstore.yaml`, another file.
        let actual: (Value, Value) = (
            converted["properties"]["own"].take(),
            converted["properties"]["same"].take(),
        );
        assert_eq!(
            (
                json!({"$ref": "#/$defs/Cat"}),
                expected["properties"]["same"].clone()
            ),
            actual
        );
    }

    #[test]
    fn own_file_reference_into_components_parameters_is_an_error() {
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "petstore.yaml#/components/parameters/P".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"Pet": {"not": {"$ref": "petstore.yaml#/components/parameters/P"}}}},
            }),
            &petstore(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_document_uri_is_an_error() {
        let actual: OpenApiError = convert_error(
            json!({"openapi": "3.0.3"}),
            &JsonSchemaSettings::builder()
                .input_format(InputFormat::OpenApi)
                .openapi_document_uri("petstore.yaml")
                .build(),
        );
        assert!(
            matches!(&actual, OpenApiError::InvalidDocumentUri { uri, .. } if uri == "petstore.yaml"),
            "{actual:?}"
        );
    }

    #[test]
    fn discriminator_mapping_values_follow_the_components() {
        let expected: Value = json!({
            "propertyName": "kind",
            "mapping": {
                "name": "#/definitions/Cat",
                "ref": "#/definitions/Cat",
                "own": "#/definitions/Cat",
                "unknown": "Dog",
                "other": "#/components/responses/R",
                "remote": "https://example.com/pets.json#/Cat",
            },
        });
        let actual: Value = pet_30(
            &json!({"discriminator": {
                "propertyName": "kind",
                "mapping": {
                    "name": "Cat",
                    "ref": "#/components/schemas/Cat",
                    "own": "petstore.yaml#/components/schemas/Cat",
                    "unknown": "Dog",
                    "other": "#/components/responses/R",
                    "remote": "https://example.com/pets.json#/Cat",
                },
            }}),
            &petstore(),
        )["discriminator"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn discriminator_mapping_name_is_escaped_under_31() {
        let expected: Value = json!({"a/b": "#/$defs/a~1b"});
        let actual: Value = to_json_schema(
            json!({
                "openapi": "3.1.0",
                "components": {"schemas": {
                    "a/b": {"type": "object"},
                    "Pet": {"discriminator": {"propertyName": "kind", "mapping": {"a/b": "a/b"}}},
                }},
            }),
            &openapi(),
        )
        .expect("convert")
        .document["$defs"]["Pet"]["discriminator"]["mapping"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_keywords_allow_each_version_list_and_extensions() {
        let expected: Vec<bool> = vec![true, true, true, false, true, false, true, false, false];
        let actual: Vec<bool> = vec![
            OpenApiKeywords::Oas30.allows("nullable"),
            OpenApiKeywords::Oas30.allows("discriminator"),
            OpenApiKeywords::Oas30.allows("x-internal"),
            OpenApiKeywords::Oas30.allows("bogus"),
            OpenApiKeywords::Oas31.allows("example"),
            OpenApiKeywords::Oas31.allows("nullable"),
            OpenApiKeywords::Oas31.allows("x-internal"),
            OpenApiKeywords::None.allows("discriminator"),
            OpenApiKeywords::None.allows("x-internal"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_dialect_allows_no_openapi_keywords() {
        let expected: OpenApiKeywords = OpenApiKeywords::None;
        let actual: OpenApiKeywords = to_json_schema(
            json!({"openapi": "3.1.0", "jsonSchemaDialect": "https://json-schema.org/draft/2019-09/schema"}),
            &openapi(),
        )
        .expect("convert")
        .keywords;
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_is_ignored_by_default() {
        let expected: Value = json!({"$ref": "#/definitions/Cat"});
        let actual: Value = pet_30(
            &json!({"$ref": "#/components/schemas/Cat", "nullable": true}),
            &openapi(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_allows_null_when_set() {
        let expected: Value = json!({"anyOf": [{"$ref": "#/definitions/Cat"}, {"type": "null"}]});
        let actual: Value = pet_30(
            &json!({"$ref": "#/components/schemas/Cat", "nullable": true}),
            &allows_null(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_all_of_one_reference_allows_null_when_set() {
        let expected: Value = json!({"anyOf": [
            {"allOf": [{"$ref": "#/definitions/Cat"}], "description": "a pet"},
            {"type": "null"},
        ]});
        let actual: Value = pet_30(
            &json!({"allOf": [{"$ref": "#/components/schemas/Cat"}], "description": "a pet", "nullable": true}),
            &allows_null(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_all_of_two_entries_is_not_wrapped() {
        let expected: Value =
            json!({"allOf": [{"$ref": "#/definitions/Cat"}, {"required": ["id"]}]});
        let actual: Value = pet_30(
            &json!({"allOf": [{"$ref": "#/components/schemas/Cat"}, {"required": ["id"]}], "nullable": true}),
            &allows_null(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_type_is_unchanged_when_allowing_null_references() {
        let expected: Value = json!({"type": ["string", "null"]});
        let actual: Value = pet_30(&json!({"type": "string", "nullable": true}), &allows_null());
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_setting_is_an_error_under_31_and_32() {
        let expected: Vec<String> = vec!["3.1.0".to_string(), "3.2.0".to_string()];
        let actual: Vec<String> = ["3.1.0", "3.2.0"]
            .into_iter()
            .map(
                |version| match convert_error(json!({"openapi": version}), &allows_null()) {
                    OpenApiError::NullableRefOutsideOpenApi30 { version } => version,
                    other => panic!("{other:?}"),
                },
            )
            .collect();
        assert_eq!(expected, actual);
    }

    /// The `components/schemas` of an `OpenAPI` 3.0.3 document holding `schemas`, converted
    /// with [`allows_null`].
    fn definitions_allowing_null(schemas: &Value) -> Value {
        to_json_schema(
            json!({"openapi": "3.0.3", "components": {"schemas": schemas}}),
            &allows_null(),
        )
        .expect("convert")
        .document["definitions"]
            .clone()
    }

    #[test]
    fn nullable_reference_to_a_nullable_component_is_not_wrapped() {
        let expected: Value = json!({"$ref": "#/definitions/NullOwner"});
        let actual: Value = definitions_allowing_null(&json!({
            "NullOwner": {"type": "object", "nullable": true},
            "Pet": {"$ref": "#/components/schemas/NullOwner", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_all_of_reference_to_a_nullable_component_is_not_wrapped() {
        let expected: Value = json!({"allOf": [{"$ref": "#/definitions/NullOwner"}]});
        let actual: Value = definitions_allowing_null(&json!({
            "NullOwner": {"type": "object", "nullable": true},
            "Pet": {"allOf": [{"$ref": "#/components/schemas/NullOwner"}], "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_through_a_chain_of_nullable_components_is_not_wrapped() {
        // `Alias` allows null through its own wrapped reference; `Link` through `Alias`.
        let expected: Value = json!({
            "Alias": {"anyOf": [{"$ref": "#/definitions/Owner"}, {"type": "null"}]},
            "Link": {"$ref": "#/definitions/Alias"},
            "Pet": {"$ref": "#/definitions/Link"},
        });
        let mut actual: Value = definitions_allowing_null(&json!({
            "Owner": {"type": "object"},
            "Alias": {"$ref": "#/components/schemas/Owner", "nullable": true},
            "Link": {"$ref": "#/components/schemas/Alias"},
            "Pet": {"$ref": "#/components/schemas/Link", "nullable": true},
        }));
        actual.as_object_mut().expect("definitions").remove("Owner");
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_type_null_component_is_not_wrapped() {
        let expected: Value = json!({"$ref": "#/definitions/Nothing"});
        let actual: Value = definitions_allowing_null(&json!({
            "Nothing": {"type": "null"},
            "Pet": {"$ref": "#/components/schemas/Nothing", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_own_file_reference_to_a_nullable_component_is_not_wrapped() {
        let expected: Value = json!({"$ref": "#/definitions/NullOwner"});
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            openapi_nullable_ref: NullableRef::AllowsNull,
            ..petstore()
        };
        let actual: Value = to_json_schema(
            json!({"openapi": "3.0.3", "components": {"schemas": {
                "NullOwner": {"type": "object", "nullable": true},
                "Pet": {"$ref": "petstore.yaml#/components/schemas/NullOwner", "nullable": true},
            }}}),
            &settings,
        )
        .expect("convert")
        .document["definitions"]["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_an_escaped_nullable_component_is_not_wrapped() {
        let expected: Value = json!({"$ref": "#/definitions/a~1b%20c"});
        let actual: Value = definitions_allowing_null(&json!({
            "a/b c": {"type": "object", "nullable": true},
            "Pet": {"$ref": "#/components/schemas/a~1b%20c", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_component_with_nullable_false_is_wrapped() {
        let expected: Value = json!({"anyOf": [{"$ref": "#/definitions/Owner"}, {"type": "null"}]});
        let actual: Value = definitions_allowing_null(&json!({
            "Owner": {"type": "object", "nullable": false},
            "Pet": {"$ref": "#/components/schemas/Owner", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// Which of `targets` a nullable `$ref` under [`allows_null`] is left as written for, in a
    /// document that also holds `Text`, `NullText` (allows `null`) and `Any` (has no `type`).
    fn targets_not_wrapped(targets: Vec<Value>) -> Vec<Value> {
        targets
            .into_iter()
            .filter(|target: &Value| {
                let definitions: Value = definitions_allowing_null(&json!({
                    "Any": {},
                    "NullText": {"type": "string", "nullable": true},
                    "Pet": {"$ref": "#/components/schemas/Target", "nullable": true},
                    "Target": target,
                    "Text": {"type": "string"},
                }));
                definitions["Pet"] == json!({"$ref": "#/definitions/Target"})
            })
            .collect()
    }

    #[test]
    fn nullable_reference_to_a_component_that_may_still_reject_null_is_wrapped() {
        let text: Value = json!({"$ref": "#/components/schemas/Text"});
        let null_text: Value = json!({"$ref": "#/components/schemas/NullText"});
        let expected: Vec<Value> = Vec::new();
        let actual: Vec<Value> = targets_not_wrapped(vec![
            json!({"type": "string", "nullable": true, "allOf": [{"type": "string"}]}),
            json!({"type": "string", "nullable": true, "allOf": [null_text, text]}),
            json!({"type": "string", "nullable": true, "anyOf": [{"$ref": "other.json"}]}),
            json!({"type": "string", "nullable": true, "anyOf": [text, {"enum": ["a"]}]}),
            json!({"type": "string", "nullable": true, "oneOf": [text, {"type": "integer"}]}),
            json!({"type": "object", "nullable": true, "oneOf": [{"required": ["a"]}, {"required": ["b"]}]}),
            json!({"type": "string", "nullable": true, "not": {"enum": [null]}}),
            json!({"type": "string", "nullable": true, "not": null_text}),
            json!({"type": "string", "nullable": true, "allOf": [{"anyOf": [{"oneOf": [text]}]}]}),
            json!({"type": "string", "allOf": [null_text]}),
            json!({"enum": ["a"], "allOf": [null_text]}),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_component_whose_every_part_allows_null_is_not_wrapped() {
        let text: Value = json!({"$ref": "#/components/schemas/Text"});
        let null_text: Value = json!({"$ref": "#/components/schemas/NullText"});
        let targets: Vec<Value> = vec![
            json!({"type": "string", "nullable": true, "allOf": [null_text, {"minLength": 1}]}),
            json!({"type": "string", "nullable": true, "allOf": [{"$ref": "#/components/schemas/Any"}]}),
            json!({"type": "string", "nullable": true, "allOf": [{"$ref": "#/components/schemas/Text", "nullable": true}]}),
            json!({"type": "string", "nullable": true, "anyOf": [text, null_text]}),
            json!({"type": "string", "nullable": true, "anyOf": [null_text, {"$ref": "other.json"}]}),
            json!({"type": "string", "nullable": true, "oneOf": [text, null_text]}),
            json!({"type": "string", "nullable": true, "not": text}),
            json!({"type": "object", "nullable": true, "properties": {"a": text}, "required": ["a"]}),
        ];
        let expected: Vec<Value> = targets.clone();
        let actual: Vec<Value> = targets_not_wrapped(targets);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_component_without_a_type_is_wrapped() {
        let expected: Vec<Value> = Vec::new();
        let actual: Vec<Value> = targets_not_wrapped(vec![
            json!({}),
            json!({"enum": ["a", null]}),
            json!({"anyOf": [{"type": "string", "nullable": true}, {"type": "integer"}]}),
            json!({"$ref": "#/components/schemas/Any"}),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_all_of_reference_beside_a_keyword_that_rejects_null_is_wrapped() {
        let expected: Value = json!({"anyOf": [
            {"allOf": [{"$ref": "#/definitions/NullText"}], "enum": ["a"]},
            {"type": "null"},
        ]});
        let actual: Value = definitions_allowing_null(&json!({
            "NullText": {"type": "string", "nullable": true},
            "Pet": {"allOf": [{"$ref": "#/components/schemas/NullText"}], "enum": ["a"], "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_circle_of_nullable_references_is_wrapped_once() {
        let expected: Value = json!({
            "A": {"anyOf": [{"$ref": "#/definitions/B"}, {"type": "null"}]},
            "B": {"$ref": "#/definitions/A"},
        });
        let actual: Value = definitions_allowing_null(&json!({
            "A": {"$ref": "#/components/schemas/B", "nullable": true},
            "B": {"$ref": "#/components/schemas/A", "nullable": true},
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_reference_below_a_property_makes_no_circle() {
        let node: Value = json!({"$ref": "#/definitions/Node"});
        let expected: Value = json!({"Node": {
            "type": ["object", "null"],
            "allOf": [{"properties": {"next": node}}],
        }});
        let actual: Value = definitions_allowing_null(&json!({"Node": {
            "type": "object",
            "nullable": true,
            "allOf": [{"properties": {"next": {"$ref": "#/components/schemas/Node", "nullable": true}}}],
        }}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_long_chain_of_references_is_followed_to_its_end() {
        let depth: usize = 20_000;
        let mut schemas: Map<String, Value> = Map::new();
        for i in 0..depth {
            let next: String = format!("#/components/schemas/S{}", i + 1);
            schemas.insert(
                format!("S{i}"),
                json!({"type": "string", "nullable": true, "anyOf": [{"$ref": next}]}),
            );
        }
        schemas.insert(format!("S{depth}"), json!({"type": "string"}));
        schemas.insert(
            "Pet".to_string(),
            json!({"$ref": "#/components/schemas/S0", "nullable": true}),
        );
        let expected: Value = json!({"anyOf": [{"$ref": "#/definitions/S0"}, {"type": "null"}]});
        let actual: Value = definitions_allowing_null(&Value::Object(schemas))["Pet"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_beside_a_reference_counts_only_where_it_applies() {
        let pet = |ref_siblings: RefSiblings| {
            let settings: JsonSchemaSettings = JsonSchemaSettings {
                ref_siblings: Some(ref_siblings),
                ..allows_null()
            };
            let document: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
                "Link": {"$ref": "#/components/schemas/NullText", "enum": ["a"]},
                "NullText": {"type": "string", "nullable": true},
                "Pet": {"$ref": "#/components/schemas/Link", "nullable": true},
            }}});
            to_json_schema(document, &settings)
                .expect("convert")
                .document["definitions"]["Pet"]
                .clone()
        };
        let link: Value = json!({"$ref": "#/definitions/Link"});
        let expected: [Value; 2] = [link.clone(), json!({"anyOf": [link, {"type": "null"}]})];
        let actual: [Value; 2] = [RefSiblings::Ignored, RefSiblings::Evaluated].map(pet);
        assert_eq!(expected, actual);
    }

    #[test]
    fn discriminator_default_mapping_follows_the_components() {
        let expected: Vec<Value> = vec![
            json!("#/$defs/Cat"),
            json!("#/$defs/Cat"),
            json!("#/$defs/Cat"),
            json!("Dog"),
        ];
        let actual: Vec<Value> = [
            "Cat",
            "#/components/schemas/Cat",
            "petstore.yaml#/components/schemas/Cat",
            "Dog",
        ]
        .into_iter()
        .map(|default| {
            to_json_schema(
                json!({
                    "openapi": "3.2.0",
                    "components": {"schemas": {
                        "Cat": {"type": "object"},
                        "Pet": {"discriminator": {"propertyName": "kind", "defaultMapping": default}},
                    }},
                }),
                &petstore(),
            )
            .expect("convert")
            .document["$defs"]["Pet"]["discriminator"]["defaultMapping"]
                .clone()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_file_name_in_another_directory_is_unchanged() {
        let expected: Vec<Value> = vec![
            json!({"$ref": "other/petstore.yaml#/components/schemas/Cat"}),
            json!({"$ref": "../v2/petstore.yaml#/components/schemas/Cat"}),
            json!({"$ref": "file:///petstore.yaml#/components/schemas/Cat"}),
        ];
        let actual: Vec<Value> = [
            "other/petstore.yaml#/components/schemas/Cat",
            "../v2/petstore.yaml#/components/schemas/Cat",
            "file:///petstore.yaml#/components/schemas/Cat",
        ]
        .into_iter()
        .map(|reference| {
            pet_30(&json!({"items": {"$ref": reference}}), &petstore())["items"].clone()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn percent_encoded_own_file_reference_moves_to_definitions() {
        let expected: Value = json!({"$ref": "#/definitions/Cat"});
        let actual: Value = pet_30(
            &json!({"items": {"$ref": "pet%73tore.yaml#/components/schemas/Cat"}}),
            &petstore(),
        )["items"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn converted_settings_drop_the_openapi_settings() {
        let expected: (Option<String>, NullableRef, OperationSchemas) =
            (None, NullableRef::Ignored, OperationSchemas::Ignored);
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            openapi_nullable_ref: NullableRef::AllowsNull,
            openapi_operation_schemas: OperationSchemas::Included,
            ..petstore()
        };
        let converted: JsonSchemaSettings = to_json_schema(json!({"openapi": "3.0.3"}), &settings)
            .expect("convert")
            .settings;
        let actual: (Option<String>, NullableRef, OperationSchemas) = (
            converted.openapi_document_uri,
            converted.openapi_nullable_ref,
            converted.openapi_operation_schemas,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_nullable_enum_without_null_is_wrapped() {
        // The enum rejects null whatever `nullable` says, so the component does not allow it.
        let expected: Value = json!({"anyOf": [{"$ref": "#/definitions/Color"}, {"type": "null"}]});
        let actual: Value = definitions_allowing_null(&json!({
            "Color": {"type": "string", "nullable": true, "enum": ["red"]},
            "Pet": {"$ref": "#/components/schemas/Color", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_nullable_enum_listing_null_is_not_wrapped() {
        let expected: Value = json!({"$ref": "#/definitions/Color"});
        let actual: Value = definitions_allowing_null(&json!({
            "Color": {"type": "string", "nullable": true, "enum": ["red", null]},
            "Pet": {"$ref": "#/components/schemas/Color", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn nullable_reference_to_a_type_null_enum_without_null_is_wrapped() {
        let expected: Value = json!({"anyOf": [{"$ref": "#/definitions/Color"}, {"type": "null"}]});
        let actual: Value = definitions_allowing_null(&json!({
            "Color": {"type": ["string", "null"], "enum": ["red"]},
            "Pet": {"$ref": "#/components/schemas/Color", "nullable": true},
        }))["Pet"]
            .clone();
        assert_eq!(expected, actual);
    }

    fn included() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .build()
    }

    /// The definitions (or `$defs`) of `document` converted under [`included`].
    fn operation_definitions(document: Value, container: &str) -> Value {
        definitions_and_origins(document, container, &included()).0
    }

    /// A 3.0 document whose `paths` hold the `/pets` operations below.
    fn pets_30(paths: &Value) -> Value {
        json!({
            "openapi": "3.0.3",
            "components": {"schemas": {"Pet": {"type": "object"}}},
            "paths": paths.clone(),
        })
    }

    /// [`pets_30`] with `components` (an object of component maps) beside its schemas.
    fn pets_30_with(components: &Value, paths: &Value) -> Value {
        let mut document: Value = pets_30(paths);
        for (key, value) in components.as_object().into_iter().flatten() {
            document["components"][key] = value.clone();
        }
        document
    }

    /// A `components` with the query parameter `Limit`.
    fn limit_parameter() -> Value {
        json!({"parameters": {"Limit": {"name": "limit", "in": "query", "schema": {"type": "integer"}}}})
    }

    /// The definitions (or `$defs`) of `document` converted under `settings`, and the pointer
    /// each one's origin restores to.
    fn definitions_and_origins(
        document: Value,
        container: &str,
        settings: &JsonSchemaSettings,
    ) -> (Value, BTreeMap<String, String>) {
        let mut converted: Converted = to_json_schema(document, settings).expect("convert");
        converted.add_copies_to_document();
        let origins: BTreeMap<String, String> = converted
            .locations
            .origins
            .iter()
            .map(|(name, origin)| {
                let pointer: JsonPointer =
                    JsonPointer::from_segments(origin.iter().map(String::as_str));
                (name.clone(), pointer.as_str().to_string())
            })
            .collect();
        (converted.document[container].clone(), origins)
    }

    /// The definition `name` of `document` converted under [`included`], and its origin.
    fn definition_and_origin(document: Value, container: &str, name: &str) -> (Value, String) {
        let (definitions, origins) = definitions_and_origins(document, container, &included());
        let origin: String = origins.get(name).cloned().unwrap_or_default();
        (definitions[name].clone(), origin)
    }

    #[test]
    fn operation_schemas_are_ignored_by_default() {
        let expected: Value = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"Pet": {"type": "object"}},
        });
        let actual: Vec<Value> = vec![
            convert(pets_30(&json!({"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
            }}}))),
            convert(pets_30(&json!({"/pets": {"get": {
                "operationId": "listPets",
                "parameters": [{"$ref": "#/components/parameters/X"}],
            }}}))),
            convert(json!({
                "openapi": "3.1.0",
                "components": {"schemas": {"Pet": {"type": "object"}}},
                "webhooks": 5,
            })),
        ];
        let expected: Vec<Value> = vec![
            expected.clone(),
            expected,
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$defs": {"Pet": {"type": "object"}},
            }),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_schemas_are_named_after_the_operation_id() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "PetsPetIdPathPetId": {"type": "string"},
            "GetPetQueryVerbose": {"type": "boolean"},
            "GetPetResponse200": {
                "type": "object",
                "properties": {"pet": {"$ref": "#/definitions/Pet"}},
            },
            "GetPetResponseDefault": {"type": "object", "properties": {"code": {"type": "integer"}}},
            "CreatePetRequest": {"type": "object", "properties": {"name": {"type": "string"}}},
            "CreatePetResponse201": {"type": "string"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({
                "/pets/{petId}": {
                    "parameters": [
                        {"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}},
                    ],
                    "get": {
                        "operationId": "getPet",
                        "parameters": [{"name": "verbose", "in": "query", "schema": {"type": "boolean"}}],
                        "responses": {
                            "200": {"description": "ok", "content": {"application/json": {"schema": {
                                "type": "object",
                                "properties": {"pet": {"$ref": "#/components/schemas/Pet"}},
                            }}}},
                            "default": {"description": "error", "content": {"application/json": {"schema": {
                                "type": "object",
                                "properties": {"code": {"type": "integer"}},
                            }}}},
                        },
                    },
                },
                "/pets": {"post": {
                    "operationId": "createPet",
                    "requestBody": {"content": {"application/json": {"schema": {
                        "type": "object",
                        "properties": {"name": {"type": "string"}},
                    }}}},
                    "responses": {"201": {"description": "created", "content": {
                        "text/plain": {"schema": {"type": "string"}},
                    }}},
                }},
            })),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_without_an_operation_id_is_named_after_its_path_and_method() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "PetsPetIdPutRequest": {"type": "string"},
            "PetsPetIdPutResponse4xx": {"type": "integer"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets/{petId}": {"put": {
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                "responses": {"4XX": {"description": "bad", "content": {
                    "application/json": {"schema": {"type": "integer"}},
                }}},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn several_media_types_each_add_their_media_type() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "CreatePetRequestApplicationJson": {"type": "object"},
            "CreatePetRequestApplicationXml": {"type": "string"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {
                    "application/json": {"schema": {"type": "object"}},
                    "application/xml": {"schema": {"type": "string"}},
                    "text/plain": {},
                }},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_reference_adds_no_operation_schema() {
        // A schema that is only a `$ref` already has a type.
        let expected: Value = json!({"Pet": {"type": "object"}});
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {
                    "schema": {"$ref": "#/components/schemas/Pet"},
                }}},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn parameter_content_schema_becomes_a_definition() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "ListPetsQueryFilter": {"type": "object"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {"get": {
                "operationId": "listPets",
                "parameters": [
                    {"name": "filter", "in": "query", "content": {
                        "application/json": {"schema": {"type": "object"}},
                    }},
                    {"in": "query", "schema": {"type": "string"}},
                ],
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_schema_name_taken_by_a_component_is_numbered() {
        let expected: Value = json!({
            "CreatePetRequest": {"type": "object"},
            "CreatePetRequest2": {"type": "string"},
            "CreatePetRequest3": {"type": "integer"},
        });
        let actual: Value = operation_definitions(
            json!({
                "openapi": "3.0.3",
                "components": {"schemas": {"CreatePetRequest": {"type": "object"}}},
                "paths": {
                    "/a": {"post": {
                        "operationId": "createPet",
                        "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                    }},
                    "/b": {"post": {
                        "operationId": "createPet",
                        "requestBody": {"content": {"application/json": {"schema": {"type": "integer"}}}},
                    }},
                },
            }),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_name_avoids_taken_names_and_their_type_names() {
        let expected: (Vec<String>, BTreeSet<String>) = (
            vec![
                "CreatePetRequest2".to_string(),
                "CreatePetRequest3".to_string(),
                "PetGet".to_string(),
                "GetPetResponse200".to_string(),
                "GetPetResponse2002".to_string(),
                "GetPetResponse2003".to_string(),
            ],
            [
                "CreatePetRequest",
                "CreatePetRequest2",
                "CreatePetRequest3",
                "GetPetResponse200",
                "GetPetResponse2002",
                "GetPetResponse2003",
                "PetGet",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        );
        let mut names: Names = Names::new(BTreeSet::from(["CreatePetRequest".to_string()]));
        let given: Vec<String> = [
            "createPet Request",
            "createPet Request",
            "/pet get",
            "getPet Response 200",
            "getPet Response 200",
            "getPet Response 200",
        ]
        .into_iter()
        .map(|words| names.unique(words))
        .collect();
        let actual: (Vec<String>, BTreeSet<String>) = (given, names.taken);
        assert_eq!(expected, actual);
    }

    #[test]
    fn pascal_case_splits_words() {
        let expected: Vec<&str> = vec![
            "CreatePetRequest",
            "PetsPetIdGetResponse4xx",
            "XmlHttpRequest",
            "Pet2Name",
            "ListPetsQueryLimit",
            "",
        ];
        let actual: Vec<String> = [
            "createPet Request",
            "/pets/{petId} get Response 4XX",
            "XMLHttpRequest",
            "pet2Name",
            "list_pets query limit",
            "/",
        ]
        .into_iter()
        .map(pascal_case)
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_operation_schemas_become_defs() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "ListPetsResponse200": {"type": "array", "items": {"$ref": "#/$defs/Pet"}},
        });
        let actual: Value = operation_definitions(
            json!({
                "openapi": "3.1.0",
                "components": {"schemas": {"Pet": {"type": "object"}}},
                "paths": {"/pets": {"get": {
                    "operationId": "listPets",
                    "responses": {"200": {"description": "ok", "content": {"application/json": {
                        "schema": {"type": "array", "items": {"$ref": "#/components/schemas/Pet"}},
                    }}}},
                }}},
            }),
            "$defs",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn operation_schemas_are_numbered_in_sorted_path_order() {
        // `/b` is inserted first; the numbers follow the sorted keys, so they are the same with
        // or without `serde_json/preserve_order`.
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "CreatePetRequest": {"type": "integer"},
            "CreatePetRequest2": {"type": "string"},
            "CreatePetResponse200": {"type": "boolean"},
            "CreatePetResponse500": {"type": "null"},
        });
        let operation = |schema: Value| -> Value {
            json!({"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {"schema": schema}}},
            }})
        };
        let mut paths: Map<String, Value> = Map::new();
        paths.insert("/b".to_string(), operation(json!({"type": "string"})));
        let mut responses: Map<String, Value> = Map::new();
        responses.insert(
            "500".to_string(),
            json!({"content": {"application/json": {"schema": {"type": "null"}}}}),
        );
        responses.insert(
            "200".to_string(),
            json!({"content": {"application/json": {"schema": {"type": "boolean"}}}}),
        );
        let mut a: Value = operation(json!({"type": "integer"}));
        a["post"]["responses"] = Value::Object(responses);
        paths.insert("/a".to_string(), a);
        let actual: Value = operation_definitions(pets_30(&Value::Object(paths)), "definitions");
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_after_a_digit_follows_it_directly() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "GetPetResponse200": {"type": "string"},
            "GetPetResponse2002": {"type": "integer"},
            "GetPetRequest": {"type": "boolean"},
            "GetPetRequest2": {"type": "null"},
        });
        let get = |response: Value, body: Value| -> Value {
            json!({"get": {
                "operationId": "getPet",
                "requestBody": {"content": {"application/json": {"schema": body}}},
                "responses": {"200": {"content": {"application/json": {"schema": response}}}},
            }})
        };
        let actual: Value = operation_definitions(
            pets_30(&json!({
                "/a": get(json!({"type": "string"}), json!({"type": "boolean"})),
                "/b": get(json!({"type": "integer"}), json!({"type": "null"})),
            })),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn overridden_path_parameter_adds_no_type_for_its_operations() {
        // The path `petId` is overridden by every operation of `/pets/{petId}`, so only theirs
        // remain; the query `petId` (another `in`) is not; `trace` is overridden by `get` only
        // (`put`'s Reference Object names the query `limit`), so `put` still uses it.
        let expected: (Value, Vec<String>) = (
            json!({
                "Pet": {"type": "object"},
                "PetsPetIdHeaderTrace": {"type": "string"},
                "PetsPetIdQueryPetId": {"type": "array"},
                "GetPetPathPetId": {"type": "integer"},
                "GetPetHeaderTrace": {"type": "boolean"},
                "UpdatePetPathPetId": {"type": "number"},
                "UpdatePetQueryLimit": {"type": "integer"},
            }),
            ["paths", "/pets/{petId}", "parameters", "1", "schema"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        );
        let converted = to_json_schema(
            pets_30_with(&limit_parameter(), &json!({"/pets/{petId}": {
                "parameters": [
                    {"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}},
                    {"name": "trace", "in": "header", "schema": {"type": "string"}},
                    {"name": "petId", "in": "query", "schema": {"type": "array"}},
                ],
                "get": {
                    "operationId": "getPet",
                    "parameters": [
                        {"name": "petId", "in": "path", "required": true, "schema": {"type": "integer"}},
                        {"name": "trace", "in": "header", "schema": {"type": "boolean"}},
                    ],
                },
                "put": {
                    "operationId": "updatePet",
                    "parameters": [
                        {"name": "petId", "in": "path", "required": true, "schema": {"type": "number"}},
                        {"$ref": "#/components/parameters/Limit"},
                    ],
                },
            }})),
            &included(),
        )
        .expect("convert");
        let actual: (Value, Vec<String>) = (
            converted.document["definitions"].clone(),
            converted.locations.origins["PetsPetIdHeaderTrace"].clone(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_parameter_of_a_path_without_operations_is_kept() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "PetsPetIdPathPetId": {"type": "string"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets/{petId}": {"parameters": [
                {"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}},
            ]}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_32_query_and_additional_operations_are_read() {
        let expected: Value = json!({
            "SearchPetsRequest": {"type": "object"},
            "PetsCopyRequest": {"type": "string"},
        });
        let actual: Value = operation_definitions(
            json!({
                "openapi": "3.2.0",
                "paths": {"/pets": {
                    "query": {
                        "operationId": "searchPets",
                        "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
                    },
                    "additionalOperations": {"COPY": {
                        "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                    }},
                }},
            }),
            "$defs",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_operation_schema_reads_nullable() {
        let expected: Value = json!({"type": ["string", "null"]});
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {
                    "schema": {"type": "string", "nullable": true},
                }}},
            }}})),
            "definitions",
        )["CreatePetRequest"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_schema_can_name_an_operation_schema() {
        let expected: Value = json!([{"$ref": "#/definitions/CreatePetRequest"}]);
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            openapi_schema: Some("CreatePetRequest".to_string()),
            ..included()
        };
        let actual: Value = to_json_schema(
            pets_30(&json!({"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
            }}})),
            &settings,
        )
        .expect("convert")
        .document["allOf"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn paths_that_are_not_an_object_are_an_error() {
        let expected: OpenApiError = OpenApiError::InvalidPaths;
        let actual: OpenApiError = convert_error(pets_30(&json!([])), &included());
        assert_eq!(expected, actual);
    }

    #[test]
    fn paths_that_are_not_an_object_are_ignored_by_default() {
        let expected: Value = json!({"Pet": {"type": "object"}});
        let actual: Value = convert(pets_30(&json!([])))["definitions"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn locations_restore_definition_pointers() {
        let expected: Vec<String> = vec![
            "/components/schemas/Pet/properties/name".to_string(),
            "/paths/~1pets/post/requestBody/content/application~1json/schema/type".to_string(),
            "/definitions/Unknown".to_string(),
            "/allOf/0".to_string(),
            "/definitions".to_string(),
            String::new(),
        ];
        let locations = to_json_schema(
            pets_30(&json!({"/pets": {"post": {
                "operationId": "createPet",
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
            }}})),
            &included(),
        )
        .expect("convert")
        .locations;
        let actual: Vec<String> = [
            vec!["definitions", "Pet", "properties", "name"],
            vec!["definitions", "CreatePetRequest", "type"],
            vec!["definitions", "Unknown"],
            vec!["allOf", "0"],
            vec!["definitions"],
            vec![],
        ]
        .into_iter()
        .map(|segments| {
            locations
                .restore(&JsonPointer::from_segments(segments))
                .as_str()
                .to_string()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn parameter_reference_reads_the_component_parameter() {
        let expected: (Value, String) = (
            json!({"type": "integer"}),
            "/components/parameters/Limit/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30_with(
                &limit_parameter(),
                &json!({"/pets": {"get": {
                    "operationId": "listPets",
                    "parameters": [{"$ref": "#/components/parameters/Limit"}],
                }}}),
            ),
            "definitions",
            "ListPetsQueryLimit",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn request_body_reference_reads_the_component_request_body() {
        let expected: (Value, String) = (
            json!({"type": "object"}),
            "/components/requestBodies/NewPet/content/application~1json/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30_with(
                &json!({"requestBodies": {"NewPet": {"content": {"application/json": {
                    "schema": {"type": "object"},
                }}}}}),
                &json!({"/pets": {"post": {
                    "operationId": "createPet",
                    "requestBody": {"$ref": "#/components/requestBodies/NewPet"},
                }}}),
            ),
            "definitions",
            "CreatePetRequest",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn response_reference_reads_the_component_response() {
        let expected: (Value, String) = (
            json!({"type": "string"}),
            "/components/responses/Error/content/application~1json/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30_with(
                &json!({"responses": {"Error": {"description": "error", "content": {
                    "application/json": {"schema": {"type": "string"}},
                }}}}),
                &json!({"/pets": {"get": {
                    "operationId": "listPets",
                    "responses": {"default": {"$ref": "#/components/responses/Error"}},
                }}}),
            ),
            "definitions",
            "ListPetsResponseDefault",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn response_headers_become_definitions_after_the_content() {
        let expected: (Value, String) = (
            json!({
                "Pet": {"type": "object"},
                "ListPetsResponse200": {"type": "array"},
                "ListPetsResponse200HeaderXRateLimit": {"type": "integer"},
                "ListPetsResponse200HeaderXTrace": {"type": "string"},
            }),
            "/paths/~1pets/get/responses/200/headers/X-Trace/content/text~1plain/schema"
                .to_string(),
        );
        let (definitions, origins) = definitions_and_origins(
            pets_30(&json!({"/pets": {"get": {
                "operationId": "listPets",
                "responses": {"200": {
                    "description": "ok",
                    "headers": {
                        "X-Trace": {"content": {"text/plain": {"schema": {"type": "string"}}}},
                        "X-Rate-Limit": {"schema": {"type": "integer"}},
                    },
                    "content": {"application/json": {"schema": {"type": "array"}}},
                }},
            }}})),
            "definitions",
            &included(),
        );
        let actual: (Value, String) = (
            definitions,
            origins["ListPetsResponse200HeaderXTrace"].clone(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_type_response_header_adds_no_operation_schema() {
        // OAS 3.0.3 §4.7.17: a `Content-Type` header (in any case) is ignored.
        let expected: Value = json!({"Pet": {"type": "object"}});
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {"get": {
                "operationId": "listPets",
                "responses": {"200": {
                    "description": "ok",
                    "headers": {"content-type": {"schema": {"type": "string"}}},
                }},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn header_reference_reads_the_component_header() {
        let expected: (Value, String) = (
            json!({"type": "integer"}),
            "/components/headers/RateLimit/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30_with(
                &json!({"headers": {"RateLimit": {"schema": {"type": "integer"}}}}),
                &json!({"/pets": {"get": {
                    "operationId": "listPets",
                    "responses": {"200": {
                        "description": "ok",
                        "headers": {"X-Rate-Limit": {"$ref": "#/components/headers/RateLimit"}},
                    }},
                }}}),
            ),
            "definitions",
            "ListPetsResponse200HeaderXRateLimit",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_item_reference_reads_the_component_path_item_and_its_own_fields() {
        let expected: (Value, BTreeMap<String, String>) = (
            json!({"ListPetsResponse200": {"type": "array"}, "PetsHeaderTrace": {"type": "string"}}),
            [
                (
                    "ListPetsResponse200",
                    "/components/pathItems/Pets/get/responses/200/content/application~1json/schema",
                ),
                ("PetsHeaderTrace", "/paths/~1pets/parameters/0/schema"),
            ]
            .into_iter()
            .map(|(name, origin)| (name.to_string(), origin.to_string()))
            .collect(),
        );
        let actual: (Value, BTreeMap<String, String>) = definitions_and_origins(
            json!({
                "openapi": "3.1.0",
                "components": {"pathItems": {"Pets": {"get": {
                    "operationId": "listPets",
                    "responses": {"200": {"description": "ok", "content": {
                        "application/json": {"schema": {"type": "array"}},
                    }}},
                }}}},
                "paths": {"/pets": {
                    "$ref": "#/components/pathItems/Pets",
                    "parameters": [{"name": "trace", "in": "header", "schema": {"type": "string"}}],
                }},
            }),
            "$defs",
            &included(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_item_field_beside_a_reference_is_read_instead_of_the_referenced_one() {
        // OAS leaves a field in both undefined; the path item's own is read.
        let expected: Value = json!({"LocalListResponse200": {"type": "string"}});
        let actual: Value = operation_definitions(
            json!({
                "openapi": "3.1.0",
                "components": {"pathItems": {"Pets": {"get": {
                    "operationId": "listPets",
                    "responses": {"200": {"description": "ok", "content": {
                        "application/json": {"schema": {"type": "array"}},
                    }}},
                }}}},
                "paths": {"/pets": {
                    "$ref": "#/components/pathItems/Pets",
                    "get": {
                        "operationId": "localList",
                        "responses": {"200": {"description": "ok", "content": {
                            "application/json": {"schema": {"type": "string"}},
                        }}},
                    },
                }},
            }),
            "$defs",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_item_reference_to_another_document_reads_only_its_own_fields() {
        let expected: Value =
            json!({"Pet": {"type": "object"}, "ListPetsResponse200": {"type": "string"}});
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {
                "$ref": "common.yaml#/paths/~1pets",
                "get": {
                    "operationId": "listPets",
                    "responses": {"200": {"description": "ok", "content": {
                        "application/json": {"schema": {"type": "string"}},
                    }}},
                },
            }})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn chained_references_are_followed_to_the_last() {
        let expected: (Value, String) = (
            json!({"type": "integer"}),
            "/components/parameters/PageLimit/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30_with(
                &json!({"parameters": {
                    "Limit": {"$ref": "#/components/parameters/PageLimit"},
                    "PageLimit": {"name": "limit", "in": "query", "schema": {"type": "integer"}},
                }}),
                &json!({"/pets": {"get": {
                    "operationId": "listPets",
                    "parameters": [{"$ref": "#/components/parameters/Limit"}],
                }}}),
            ),
            "definitions",
            "ListPetsQueryLimit",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_into_paths_reads_the_named_object() {
        let expected: (Value, String) = (
            json!({"type": "integer"}),
            "/paths/~1pets/get/parameters/0/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30(&json!({"/pets": {
                "get": {
                    "operationId": "listPets",
                    "parameters": [{"name": "limit", "in": "query", "schema": {"type": "integer"}}],
                },
                "post": {
                    "operationId": "createPet",
                    "parameters": [{"$ref": "#/paths/~1pets/get/parameters/0"}],
                },
            }})),
            "definitions",
            "CreatePetQueryLimit",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_naming_the_document_uri_reads_the_component() {
        let expected: Value = json!({"type": "integer"});
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            openapi_document_uri: Some("file:///api/petstore.json".to_string()),
            ..included()
        };
        let (definitions, _) = definitions_and_origins(
            pets_30_with(
                &limit_parameter(),
                &json!({"/pets": {"get": {
                    "operationId": "listPets",
                    "parameters": [{"$ref": "petstore.json#/components/parameters/Limit"}],
                }}}),
            ),
            "definitions",
            &settings,
        );
        let actual: Value = definitions["ListPetsQueryLimit"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_to_another_document_adds_no_operation_schema() {
        let expected: Value = json!({"Pet": {"type": "object"}});
        let actual: Value = operation_definitions(
            pets_30(&json!({"/pets": {"get": {
                "operationId": "listPets",
                "parameters": [{"$ref": "common.yaml#/components/parameters/Limit"}],
                "responses": {"200": {"$ref": "common.yaml#/components/responses/Ok"}},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_naming_nothing_is_an_error() {
        // A missing key, a fragment that is not a pointer, an index past the end, a bad `~`
        // escape, a bad percent escape, and a step into a string.
        let references: [&str; 6] = [
            "#/components/parameters/Missing",
            "#components",
            "#/paths/~1pets/get/parameters/9",
            "#/components/~2",
            "#/components/%zz",
            "#/openapi/x",
        ];
        let expected: Vec<OpenApiError> = references
            .iter()
            .map(|reference| OpenApiError::UnresolvedReference {
                reference: (*reference).to_string(),
            })
            .collect();
        let actual: Vec<OpenApiError> = references
            .iter()
            .map(|reference| {
                convert_error(
                    pets_30(&json!({"/pets": {"get": {
                        "operationId": "listPets",
                        "parameters": [{"$ref": reference}],
                    }}})),
                    &included(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn reference_cycle_is_an_error() {
        let expected: OpenApiError = OpenApiError::ReferenceCycle {
            reference: "#/components/parameters/A".to_string(),
        };
        let actual: OpenApiError = convert_error(
            pets_30_with(
                &json!({"parameters": {
                    "A": {"$ref": "#/components/parameters/B"},
                    "B": {"$ref": "#/components/parameters/A"},
                }}),
                &json!({"/pets": {"get": {
                    "operationId": "listPets",
                    "parameters": [{"$ref": "#/components/parameters/A"}],
                }}}),
            ),
            &included(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_item_reference_cycle_is_an_error() {
        let expected: OpenApiError = OpenApiError::ReferenceCycle {
            reference: "#/components/pathItems/P".to_string(),
        };
        let actual: OpenApiError = convert_error(
            json!({
                "openapi": "3.1.0",
                "components": {"pathItems": {
                    "P": {"$ref": "#/components/pathItems/Q"},
                    "Q": {"$ref": "#/components/pathItems/P"},
                }},
                "paths": {"/pets": {"$ref": "#/components/pathItems/P"}},
            }),
            &included(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_parameter_overridden_through_a_reference_adds_no_type() {
        // `/a`'s path parameter is a Reference Object its operation overrides inline; `/b`'s is
        // inline and its operation overrides it with a Reference Object.
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "GetAHeaderTrace": {"type": "integer"},
            "GetBHeaderTrace": {"type": "boolean"},
        });
        let actual: Value = operation_definitions(
            pets_30_with(
                &json!({"parameters": {
                    "Trace": {"name": "trace", "in": "header", "schema": {"type": "boolean"}},
                }}),
                &json!({
                    "/a": {
                        "parameters": [{"$ref": "#/components/parameters/Trace"}],
                        "get": {
                            "operationId": "getA",
                            "parameters": [{"name": "trace", "in": "header", "schema": {"type": "integer"}}],
                        },
                    },
                    "/b": {
                        "parameters": [{"name": "trace", "in": "header", "schema": {"type": "string"}}],
                        "get": {
                            "operationId": "getB",
                            "parameters": [{"$ref": "#/components/parameters/Trace"}],
                        },
                    },
                }),
            ),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_operations_become_definitions() {
        let expected: (Value, String) = (
            json!({
                "Pet": {"type": "object"},
                "SubscribeOnEventRequestBodyCallbackUrlPostRequest": {"type": "object"},
                "SubscribeOnEventRequestBodyCallbackUrlPostResponse200": {"type": "string"},
                "EventUpdatedRequest": {"type": "integer"},
            }),
            "/paths/~1subscriptions/post/callbacks/onEvent/{$request.body#~1callbackUrl}/post/requestBody/content/application~1json/schema"
                .to_string(),
        );
        let (definitions, origins) = definitions_and_origins(
            pets_30(&json!({"/subscriptions": {"post": {
                "operationId": "subscribe",
                "callbacks": {"onEvent": {"{$request.body#/callbackUrl}": {
                    "post": {
                        "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
                        "responses": {"200": {"description": "ok", "content": {
                            "text/plain": {"schema": {"type": "string"}},
                        }}},
                    },
                    "put": {
                        "operationId": "eventUpdated",
                        "requestBody": {"content": {"application/json": {"schema": {"type": "integer"}}}},
                    },
                }}},
            }}})),
            "definitions",
            &included(),
        );
        let actual: (Value, String) = (
            definitions,
            origins["SubscribeOnEventRequestBodyCallbackUrlPostRequest"].clone(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_operations_are_read_right_after_their_path_item() {
        // `/a`'s callback is read before `/b`, so its `notify` takes the first name.
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "NotifyRequest": {"type": "string"},
            "NotifyRequest2": {"type": "integer"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({
                "/a": {"post": {
                    "operationId": "subscribe",
                    "callbacks": {"onEvent": {"{$url}": {"post": {
                        "operationId": "notify",
                        "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                    }}}},
                }},
                "/b": {"post": {
                    "operationId": "notify",
                    "requestBody": {"content": {"application/json": {"schema": {"type": "integer"}}}},
                }},
            })),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_reference_reads_the_component_callback() {
        let expected: (Value, String) = (
            json!({"type": "object"}),
            "/components/callbacks/OnEvent/{$url}/post/requestBody/content/application~1json/schema"
                .to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            pets_30_with(
                &json!({"callbacks": {"OnEvent": {"{$url}": {"post": {
                    "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
                }}}}}),
                &json!({"/subscriptions": {"post": {
                    "operationId": "subscribe",
                    "callbacks": {"onEvent": {"$ref": "#/components/callbacks/OnEvent"}},
                }}}),
            ),
            "definitions",
            "SubscribeOnEventUrlPostRequest",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_reference_to_another_document_adds_no_operation_schema() {
        let expected: Value = json!({"Pet": {"type": "object"}});
        let actual: Value = operation_definitions(
            pets_30(&json!({"/subscriptions": {"post": {
                "operationId": "subscribe",
                "callbacks": {"onEvent": {"$ref": "common.yaml#/components/callbacks/OnEvent"}},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_reached_again_through_its_own_operations_adds_nothing_more() {
        let expected: Value = json!({"Pet": {"type": "object"}, "PingRequest": {"type": "string"}});
        let actual: Value = operation_definitions(
            pets_30_with(
                &json!({"callbacks": {"Loop": {"{$url}": {"post": {
                    "operationId": "ping",
                    "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                    "callbacks": {"again": {"$ref": "#/components/callbacks/Loop"}},
                }}}}}),
                &json!({"/subscriptions": {"post": {
                    "operationId": "subscribe",
                    "callbacks": {"loop": {"$ref": "#/components/callbacks/Loop"}},
                }}}),
            ),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_path_item_leading_back_to_its_path_reads_it_once_more() {
        // The callback's path item names `/subscriptions`, read once more under the callback;
        // there, the same callback leads back to an item already followed and adds nothing.
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "SubscribeRequest": {"type": "string"},
            "SubscribeRequest2": {"type": "string"},
        });
        let actual: Value = operation_definitions(
            pets_30(&json!({"/subscriptions": {"post": {
                "operationId": "subscribe",
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                "callbacks": {"back": {"{$url}": {"$ref": "#/paths/~1subscriptions"}}},
            }}})),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_reference_cycle_is_an_error() {
        let expected: OpenApiError = OpenApiError::ReferenceCycle {
            reference: "#/components/callbacks/A".to_string(),
        };
        let actual: OpenApiError = convert_error(
            pets_30_with(
                &json!({"callbacks": {
                    "A": {"$ref": "#/components/callbacks/B"},
                    "B": {"$ref": "#/components/callbacks/A"},
                }}),
                &json!({"/subscriptions": {"post": {
                    "operationId": "subscribe",
                    "callbacks": {"onEvent": {"$ref": "#/components/callbacks/A"}},
                }}}),
            ),
            &included(),
        );
        assert_eq!(expected, actual);
    }

    /// A 3.1 document whose `/start` names `P0` of `depth + 1` component path items: each `Pi`
    /// posts a request body, and its callbacks `a` and `b` both name `P(i+1)`.
    fn fan_out_31(depth: usize, operation_id: bool) -> Value {
        let mut items: Map<String, Value> = Map::new();
        for level in 0..=depth {
            let mut operation: Value = json!({
                "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
            });
            if operation_id {
                operation["operationId"] = json!("leaf");
            }
            if level < depth {
                let next: Value =
                    json!({"{$url}": {"$ref": format!("#/components/pathItems/P{}", level + 1)}});
                operation["callbacks"] = json!({"a": next.clone(), "b": next});
            }
            items.insert(format!("P{level}"), json!({"post": operation}));
        }
        json!({
            "openapi": "3.1.0",
            "components": {"pathItems": items},
            "paths": {"/start": {"$ref": "#/components/pathItems/P0"}},
        })
    }

    #[test]
    fn callbacks_fanning_out_to_one_path_item_read_each_callback_once() {
        // `P0` is read once and each deeper item twice (through `a` and `b` of the first read of
        // the item above); the second read's callbacks were already read and add nothing.
        let depth: usize = 30;
        let expected: Value = (1..=2 * depth + 1)
            .map(|number| {
                let name: String = if number == 1 {
                    "LeafRequest".to_string()
                } else {
                    format!("LeafRequest{number}")
                };
                (name, json!({"type": "object"}))
            })
            .collect::<Map<String, Value>>()
            .into();
        let actual: Value = operation_definitions(fan_out_31(depth, true), "$defs");
        assert_eq!(expected, actual);
    }

    #[test]
    fn callbacks_fanning_out_without_operation_ids_read_each_callback_once() {
        let expected: usize = 2 * 30 + 1;
        let actual: usize = operation_definitions(fan_out_31(30, false), "$defs")
            .as_object()
            .map_or(0, Map::len);
        assert_eq!(expected, actual);
    }

    #[test]
    fn component_callback_named_by_two_operations_is_read_for_each() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "AOnEventUrlPostRequest": {"type": "object"},
            "BOnEventUrlPostRequest": {"type": "object"},
        });
        let actual: Value = operation_definitions(
            pets_30_with(
                &json!({"callbacks": {"OnEvent": {"{$url}": {"post": {
                    "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
                }}}}}),
                &json!({
                    "/a": {"post": {
                        "operationId": "a",
                        "callbacks": {"onEvent": {"$ref": "#/components/callbacks/OnEvent"}},
                    }},
                    "/b": {"post": {
                        "operationId": "b",
                        "callbacks": {"onEvent": {"$ref": "#/components/callbacks/OnEvent"}},
                    }},
                }),
            ),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn callback_of_a_path_item_named_twice_is_read_once() {
        // `/a` and `/b` both read `Shared`; its callback, written once, is read only under `/a`.
        let expected: Value = json!({
            "APostRequest": {"type": "string"},
            "APostNotifyUrlPostRequest": {"type": "object"},
            "BPostRequest": {"type": "string"},
        });
        let actual: Value = operation_definitions(
            json!({
                "openapi": "3.1.0",
                "components": {"pathItems": {"Shared": {"post": {
                    "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                    "callbacks": {"notify": {"{$url}": {"post": {
                        "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
                    }}}},
                }}}},
                "paths": {
                    "/a": {"$ref": "#/components/pathItems/Shared"},
                    "/b": {"$ref": "#/components/pathItems/Shared"},
                },
            }),
            "$defs",
        );
        assert_eq!(expected, actual);
    }

    /// Three operations whose `200` is `R`, a response whose schema is `schema`, around an
    /// operation `getB2` whose request body is `body`.
    fn shared_response(schema: &Value, body: &Value) -> Value {
        let get = |id: &str| {
            json!({"get": {
                "operationId": id,
                "responses": {"200": {"$ref": "#/components/responses/R"}},
            }})
        };
        pets_30_with(
            &json!({"responses": {"R": {"content": {"application/json": {"schema": schema}}}}}),
            &json!({
                "/a": get("getA"),
                "/b": get("getB"),
                "/b2": {"get": {
                    "operationId": "getB2",
                    "requestBody": {"content": {"application/json": {"schema": body}}},
                }},
                "/c": get("getC"),
            }),
        )
    }

    #[test]
    fn a_schema_operations_share_is_converted_once() {
        let expected: (Value, BTreeMap<String, String>) = (
            json!({
                "Pet": {"type": "object"},
                "GetAResponse200": {"type": ["string", "null"]},
                "GetB2Request": {"type": "integer"},
            }),
            ["GetBResponse200", "GetCResponse200"]
                .map(|name| (name.to_string(), "GetAResponse200".to_string()))
                .into(),
        );
        let converted: Converted = to_json_schema(
            shared_response(
                &json!({"type": "string", "nullable": true}),
                &json!({"type": "integer"}),
            ),
            &included(),
        )
        .expect("convert");
        let actual: (Value, BTreeMap<String, String>) = (
            converted.document["definitions"].clone(),
            converted.copies.first,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_component_that_is_a_number_stays_as_written() {
        let mut document: Value =
            shared_response(&json!({"type": "string"}), &json!({"type": "integer"}));
        document["components"]["schemas"]["Pet"] = json!(0);
        let expected: Value = json!(0);
        let (definitions, _): (Value, BTreeMap<String, String>) =
            definitions_and_origins(document, "definitions", &included());
        let actual: Value = definitions["Pet"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_shared_part_is_read_once_and_added_for_each_use() {
        let schema: Value = json!({"type": "string"});
        let origin: Vec<String> = vec!["components".to_string(), "R".to_string()];
        let mut found: Found<'_> = Found {
            schemas: Vec::new(),
            uses: Uses::Each(HashMap::new()),
        };
        let mut reads: usize = 0;
        for words in ["a", "b", "c"] {
            found
                .read_shared(Part::Response, words, &origin, true, |found| {
                    reads += 1;
                    push_schema(format!("{words} x"), origin.clone(), &schema, found);
                    Ok(())
                })
                .expect("read");
        }
        let expected: (usize, Vec<String>) = (1, ["a x", "b x", "c x"].map(str::to_string).into());
        let actual: (usize, Vec<String>) = (
            reads,
            found
                .schemas
                .into_iter()
                .map(|schema| schema.words)
                .collect(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_kind_of_shared_part_is_read_once() {
        let content = json!({"a/b": {"schema": {"type": "string"}}});
        let operation = json!({
            "parameters": [{"$ref": "#/components/parameters/P"}],
            "requestBody": {"$ref": "#/components/requestBodies/B"},
            "responses": {"200": {"$ref": "#/components/responses/R"}},
        });
        let document: Value = json!({
            "openapi": "3.1.0",
            "paths": {
                "/a": {"$ref": "#/components/pathItems/I"},
                "/b": {"$ref": "#/components/pathItems/I"},
            },
            "components": {
                "pathItems": {"I": {"parameters": [], "get": operation, "put": operation}},
                "parameters": {"P": {"name": "p", "in": "query", "schema": {"type": "string"}}},
                "requestBodies": {"B": {"content": content}},
                "responses": {"R": {"headers": {"H": {"$ref": "#/components/headers/H"}}}},
                "headers": {"H": {"schema": {"type": "string"}}},
            }
        });
        let Value::Object(map) = &document else {
            unreachable!("an object");
        };
        let rewrite: Rewrite = Rewrite {
            schema_object: SchemaObject::of(map).expect("3.1"),
            read_in: None,
            container: "$defs",
            names: BTreeSet::new(),
            document_uri: None,
            root: None,
            nullable_ref: NullableRef::Ignored,
            lenient_refs: false,
            dialect: SchemaObject::Draft202012.dialect(),
            null_components: NullComponents::default(),
        };
        let references: References<'_> = References {
            document: &document,
            rewrite: &rewrite,
        };
        let mut found: Found<'_> = Found {
            schemas: Vec::new(),
            uses: Uses::Each(HashMap::new()),
        };
        document_operation_schemas(&references, &mut found).expect("read");
        let Uses::Each(parts) = &found.uses else {
            unreachable!("made as `Each`");
        };
        let mut actual: Vec<String> = parts
            .iter()
            .map(|((part, at), schemas)| {
                format!(
                    "{part:?} {} {}",
                    at.last().expect("a pointer"),
                    schemas.len()
                )
            })
            .collect();
        actual.sort();
        let expected: Vec<String> = [
            "Content B 1",
            "Operation get 3",
            "Operation put 3",
            "PathParameters I 0",
            "Response R 1",
            "SchemaOrContent H 1",
            "SchemaOrContent P 1",
        ]
        .map(str::to_string)
        .into();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_first_unsupported_reference_is_the_one_of_the_last_use() {
        // `getC`'s copy of the shared schema comes after `getB2`'s, so its reference is reported.
        let expected: OpenApiError = OpenApiError::UnsupportedReference {
            reference: "#/components/headers/Shared".to_string(),
        };
        let actual: OpenApiError = convert_error(
            shared_response(
                &json!({"$ref": "#/components/headers/Shared", "description": "d"}),
                &json!({"$ref": "#/components/headers/Own", "description": "d"}),
            ),
            &included(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_copy_names_the_value_in_the_shared_schema() {
        let expected: Value = json!({
            "Pet": {"type": "object"},
            "GetAResponse200": {"enum": [{"type": "string", "nullable": true}]},
            "GetBResponse200": {"enum": [{"type": "string", "nullable": true}]},
            "GetCResponse200": {"enum": [{"type": "string", "nullable": true}]},
            "GetB2Request": {"items": {"$ref": "#/definitions/GetCResponse200Enum0"}},
            "GetCResponse200Enum0": {"type": ["string", "null"]},
        });
        let actual: Value = operation_definitions(
            shared_response(
                &json!({"enum": [{"type": "string", "nullable": true}]}),
                &json!({"items": {"$ref": "#/components/schemas/GetCResponse200/enum/0"}}),
            ),
            "definitions",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_webhooks_become_defs_after_the_paths() {
        // A webhook's operation without an `operationId` is named after the webhook; webhooks are
        // read after every path, so the path's `addPet` takes the first name.
        let expected: (Value, String) = (
            json!({
                "NewPetPostRequest": {"type": "object"},
                "AddPetRequest": {"type": "string"},
                "AddPetRequest2": {"type": "integer"},
            }),
            "/webhooks/newPet/post/requestBody/content/application~1json/schema".to_string(),
        );
        let (definitions, origins) = definitions_and_origins(
            json!({
                "openapi": "3.1.0",
                "webhooks": {
                    "newPet": {"post": {
                        "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
                    }},
                    "petAdded": {"post": {
                        "operationId": "addPet",
                        "requestBody": {"content": {"application/json": {"schema": {"type": "integer"}}}},
                    }},
                },
                "paths": {"/pets": {"post": {
                    "operationId": "addPet",
                    "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}},
                }}},
            }),
            "$defs",
            &included(),
        );
        let actual: (Value, String) = (definitions, origins["NewPetPostRequest"].clone());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_webhooks_are_not_read() {
        let expected: Value = json!({"Pet": {"type": "object"}});
        let mut document: Value = pets_30(&json!({}));
        document["webhooks"] = json!({"newPet": {"post": {
            "requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}},
        }}});
        let actual: Value = operation_definitions(document, "definitions");
        assert_eq!(expected, actual);
    }

    #[test]
    fn webhooks_that_are_not_an_object_are_an_error() {
        let expected: OpenApiError = OpenApiError::InvalidWebhooks;
        let actual: OpenApiError =
            convert_error(json!({"openapi": "3.1.0", "webhooks": []}), &included());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_32_media_type_reference_reads_the_component_media_type() {
        let expected: (Value, String) = (
            json!({"type": "object"}),
            "/components/mediaTypes/Json/schema".to_string(),
        );
        let actual: (Value, String) = definition_and_origin(
            json!({
                "openapi": "3.2.0",
                "components": {"mediaTypes": {"Json": {"schema": {"type": "object"}}}},
                "paths": {"/pets": {"post": {
                    "operationId": "createPet",
                    "requestBody": {"content": {
                        "application/json": {"$ref": "#/components/mediaTypes/Json"},
                    }},
                }}},
            }),
            "$defs",
            "CreatePetRequest",
        );
        assert_eq!(expected, actual);
    }

    /// `document` read in place as a document loaded from `https://example.com/common.json`.
    fn convert_loaded_value(
        document: Value,
        nullable_ref: NullableRef,
    ) -> Result<(Value, OpenApiKeywords), OpenApiError> {
        let Value::Object(map) = document else {
            panic!("an object");
        };
        convert_loaded_under(map, &empty_root_source(nullable_ref))
    }

    /// The source of an `OpenAPI` root at `https://example.com/api.json` with no definitions.
    fn empty_root_source(nullable_ref: NullableRef) -> OpenApiSource {
        OpenApiSource {
            locations: Arc::new(Locations::of_components("definitions", &Map::new())),
            nullable_ref,
        }
    }

    /// `document` read in place as a document loaded from `https://example.com/common.json`
    /// under the root `https://example.com/api.json`, which `source` describes.
    fn convert_loaded_under(
        mut map: Map<String, Value>,
        source: &OpenApiSource,
    ) -> Result<(Value, OpenApiKeywords), OpenApiError> {
        let uri: Uri = parse_uri("https://example.com/common.json").expect("uri");
        let root_uri: Uri = parse_uri("https://example.com/api.json").expect("uri");
        let loaded: LoadedOpenApi = convert_loaded(
            &mut map,
            &uri,
            &root_uri,
            source,
            &JsonSchemaSettings::default(),
        )?;
        Ok((Value::Object(map), loaded.keywords))
    }

    #[test]
    fn loaded_openapi_30_document_keeps_its_layout_and_applies_nullable() {
        let document: Value = json!({
            "openapi": "3.0.3",
            "info": {"title": "Common", "version": "1"},
            "components": {"schemas": {
                "Code": {"type": "integer", "nullable": true},
                "Item": {"$ref": "common.json#/components/schemas/Code"}
            }}
        });
        let expected: Result<(Value, OpenApiKeywords), OpenApiError> = Ok((
            json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "openapi": "3.0.3",
                "info": {"title": "Common", "version": "1"},
                "components": {"schemas": {
                    "Code": {"type": ["integer", "null"]},
                    "Item": {"$ref": "#/components/schemas/Code"}
                }}
            }),
            OpenApiKeywords::Oas30,
        ));
        let actual: Result<(Value, OpenApiKeywords), OpenApiError> =
            convert_loaded_value(document, NullableRef::Ignored);
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_30_document_wraps_nullable_ref_under_allows_null() {
        let document: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Code": {"$ref": "#/components/schemas/Number", "nullable": true},
            "Number": {"type": "integer"}
        }}});
        let expected: Result<Value, OpenApiError> = Ok(json!({
            "$ref": "#/components/schemas/Number"
        }));
        let actual: Result<Value, OpenApiError> =
            convert_loaded_value(document, NullableRef::AllowsNull)
                .map(|(value, _)| value["components"]["schemas"]["Code"]["anyOf"][0].clone());
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_31_document_ignores_nullable_ref_setting() {
        let document: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Code": {"type": "integer"}
        }}});
        let expected: Result<(Value, OpenApiKeywords), OpenApiError> = Ok((
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "openapi": "3.1.0",
                "components": {"schemas": {"Code": {"type": "integer"}}}
            }),
            OpenApiKeywords::Oas31,
        ));
        let actual: Result<(Value, OpenApiKeywords), OpenApiError> =
            convert_loaded_value(document, NullableRef::AllowsNull);
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_31_json_schema_dialect_becomes_schema() {
        let document: Value = json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "https://json-schema.org/draft/2019-09/schema"
        });
        let expected: Result<(Option<Value>, OpenApiKeywords), OpenApiError> = Ok((
            Some(json!("https://json-schema.org/draft/2019-09/schema")),
            OpenApiKeywords::None,
        ));
        let actual: Result<(Option<Value>, OpenApiKeywords), OpenApiError> =
            convert_loaded_value(document, NullableRef::Ignored)
                .map(|(value, keywords)| (value.get("$schema").cloned(), keywords));
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_discriminator_mapping_name_names_its_component() {
        let document: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"discriminator": {"propertyName": "kind", "mapping": {"cat": "Cat"}}},
            "Cat": {"type": "object"}
        }}});
        let expected: Result<Value, OpenApiError> = Ok(json!("#/components/schemas/Cat"));
        let actual: Result<Value, OpenApiError> =
            convert_loaded_value(document, NullableRef::Ignored).map(|(value, _)| {
                value["components"]["schemas"]["Pet"]["discriminator"]["mapping"]["cat"].clone()
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_reference_into_components_parameters_stays_as_written() {
        let document: Value = json!({"openapi": "3.0.3", "components": {
            "parameters": {"Limit": {"name": "limit", "in": "query", "schema": {"type": "integer"}}},
            "schemas": {"Limit": {"$ref": "common.json#/components/parameters/Limit/schema"}}
        }});
        let expected: Result<Value, OpenApiError> =
            Ok(json!({"$ref": "#/components/parameters/Limit/schema"}));
        let actual: Result<Value, OpenApiError> =
            convert_loaded_value(document, NullableRef::Ignored)
                .map(|(value, _)| value["components"]["schemas"]["Limit"].clone());
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_document_with_invalid_components_is_an_error() {
        let document: Value = json!({"openapi": "3.0.3", "components": []});
        let expected: Result<(Value, OpenApiKeywords), OpenApiError> =
            Err(OpenApiError::InvalidComponents);
        let actual: Result<(Value, OpenApiKeywords), OpenApiError> =
            convert_loaded_value(document, NullableRef::Ignored);
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_openapi_document_with_unsupported_version_is_an_error() {
        let document: Value = json!({"openapi": "2.0"});
        let expected: Result<(Value, OpenApiKeywords), OpenApiError> =
            Err(OpenApiError::UnsupportedVersion {
                version: "2.0".to_string(),
            });
        let actual: Result<(Value, OpenApiKeywords), OpenApiError> =
            convert_loaded_value(document, NullableRef::Ignored);
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_document_is_an_object_with_a_string_openapi_field() {
        let expected: [bool; 3] = [true, false, false];
        let actual: [bool; 3] = [
            is_openapi_document(&json!({"openapi": "3.1.0"})),
            is_openapi_document(&json!({"openapi": 3.1})),
            is_openapi_document(&json!({"type": "string"})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_object_fields_and_extensions_are_accepted_at_a_loaded_root() {
        let expected: [bool; 4] = [true, true, true, false];
        let actual: [bool; 4] = [
            is_openapi_object_field("paths"),
            is_openapi_object_field("jsonSchemaDialect"),
            is_openapi_object_field("x-owner"),
            is_openapi_object_field("colour"),
        ];
        assert_eq!(expected, actual);
    }

    /// The source of the `OpenAPI` root `document` (`https://example.com/api.json`) as `settings`
    /// convert it.
    fn root_source(document: Value, settings: &JsonSchemaSettings) -> OpenApiSource {
        let converted: Converted = to_json_schema(document, settings).expect("convert");
        OpenApiSource {
            locations: Arc::new(converted.locations),
            nullable_ref: converted.nullable_ref,
        }
    }

    /// The `$ref` of `Back` in a loaded `OpenAPI` 3.0 document whose `Back` is `{"$ref":
    /// reference}`, under the `OpenAPI` root `root` read with `settings`.
    fn loaded_back_reference(root: Value, settings: &JsonSchemaSettings, reference: &str) -> Value {
        let source: OpenApiSource = root_source(root, settings);
        let Value::Object(map) = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Back": {"$ref": reference}
        }}}) else {
            panic!("an object");
        };
        let (document, _) = convert_loaded_under(map, &source).expect("convert");
        document["components"]["schemas"]["Back"]["$ref"].clone()
    }

    fn openapi_input() -> JsonSchemaSettings {
        JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .build()
    }

    #[test]
    fn loaded_reference_to_a_root_component_moves_to_its_definition() {
        let root: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"properties": {"tag": {"type": "string"}}}
        }}});
        let expected: Vec<Value> = vec![
            json!("api.json#/definitions/Pet"),
            json!("api.json#/definitions/Pet/properties/tag"),
            json!("https://example.com/api.json#/definitions/Pet"),
            json!("./api.json#/definitions/Pet"),
        ];
        let actual: Vec<Value> = [
            "api.json#/components/schemas/Pet",
            "api.json#/components/schemas/Pet/properties/tag",
            "https://example.com/api.json#/components/schemas/Pet",
            "./api.json#/components/schemas/Pet",
        ]
        .into_iter()
        .map(|reference| loaded_back_reference(root.clone(), &openapi_input(), reference))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_reference_to_a_root_31_component_moves_to_its_defs_entry() {
        let root: Value = json!({"openapi": "3.1.0", "components": {"schemas": {
            "a/b": {"type": "string"}
        }}});
        let expected: Value = json!("api.json#/$defs/a~1b");
        let actual: Value =
            loaded_back_reference(root, &openapi_input(), "api.json#/components/schemas/a~1b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_reference_to_a_root_operation_schema_moves_to_its_hoisted_definition() {
        let root: Value = json!({"openapi": "3.0.3", "paths": {"/pets": {"post": {
            "operationId": "createPet",
            "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}}
        }}}});
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .input_format(InputFormat::OpenApi)
            .openapi_operation_schemas(OperationSchemas::Included)
            .build();
        let expected: Value = json!("api.json#/definitions/CreatePetRequest");
        let actual: Value = loaded_back_reference(
            root,
            &settings,
            "api.json#/paths/~1pets/post/requestBody/content/application~1json/schema",
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_reference_to_what_the_root_conversion_dropped_stays_as_written() {
        // Neither is in the converted root: `components/parameters` is dropped, and operation
        // schemas are not hoisted by default. An unknown component and another file are left too.
        let root: Value = json!({"openapi": "3.0.3",
            "paths": {"/pets": {"post": {
                "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}}
            }}},
            "components": {"schemas": {"Pet": {}}, "parameters": {"P": {"schema": {}}}}
        });
        let references: [&str; 5] = [
            "api.json#/components/parameters/P/schema",
            "api.json#/paths/~1pets/post/requestBody/content/application~1json/schema",
            "api.json#/components/schemas/Missing",
            "other.json#/components/schemas/Pet",
            "api.json",
        ];
        let expected: Vec<Value> = references
            .iter()
            .map(|reference| json!(reference))
            .collect();
        let actual: Vec<Value> = references
            .into_iter()
            .map(|reference| loaded_back_reference(root.clone(), &openapi_input(), reference))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_discriminator_mapping_to_a_root_component_moves_to_its_definition() {
        let source: OpenApiSource = root_source(
            json!({"openapi": "3.0.3", "components": {"schemas": {"Cat": {}}}}),
            &openapi_input(),
        );
        let Value::Object(map) = json!({"openapi": "3.0.3", "components": {"schemas": {
            "Pet": {"discriminator": {"propertyName": "kind", "mapping": {
                "cat": "api.json#/components/schemas/Cat"
            }}}
        }}}) else {
            panic!("an object");
        };
        let expected: Value = json!("api.json#/definitions/Cat");
        let actual: Value =
            convert_loaded_under(map, &source).expect("convert").0["components"]["schemas"]["Pet"]
                ["discriminator"]["mapping"]["cat"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn locations_convert_is_the_inverse_of_restore() {
        let converted: Converted = to_json_schema(
            json!({"openapi": "3.0.3", "components": {"schemas": {"Pet": {}}}}),
            &openapi_input(),
        )
        .expect("convert");
        let written: Vec<String> = ["components", "schemas", "Pet", "properties", "x"]
            .map(str::to_string)
            .to_vec();
        let moved: Option<Vec<String>> = converted.locations.convert(&written);
        let expected: (Option<Vec<String>>, Vec<String>) = (
            Some(
                ["definitions", "Pet", "properties", "x"]
                    .map(str::to_string)
                    .to_vec(),
            ),
            written.clone(),
        );
        let actual: (Option<Vec<String>>, Vec<String>) = (
            moved.clone(),
            converted
                .locations
                .restore(&JsonPointer::from(moved.unwrap_or_default()))
                .segments()
                .map(str::to_string)
                .collect(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_reference_to_the_documents_own_uri_reads_the_component() {
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            openapi_document_uri: Some("file:///api/my%20api.json".to_string()),
            lenient_refs: true,
            ..included()
        };
        let (definitions, _) = definitions_and_origins(
            json!({
                "openapi": "3.0.3",
                "components": {
                    "schemas": {
                        "Own": {"type": "string"},
                        "Pet": {"properties": {"own": {"$ref": "my api.json#/components/schemas/Own"}}},
                    },
                    "parameters": {"Limit": {"name": "limit", "in": "query", "schema": {"type": "integer"}}},
                },
                "paths": {"/pets": {"get": {
                    "operationId": "listPets",
                    "parameters": [{"$ref": "my api.json#/components/parameters/Limit"}],
                }}},
            }),
            "definitions",
            &settings,
        );
        let expected: [Value; 2] = [
            json!({"properties": {"own": {"$ref": "#/definitions/Own"}}}),
            json!({"type": "integer"}),
        ];
        let actual: [Value; 2] = [
            definitions["Pet"].clone(),
            definitions["ListPetsQueryLimit"].clone(),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn lenient_reference_from_a_loaded_document_into_the_root_moves() {
        let reference: Value = json!({"$ref": "my api.json#/components/schemas/A<B>"});
        let mut document: Map<String, Value> = Map::new();
        document.insert("openapi".to_string(), json!("3.1.0"));
        document.insert(
            "components".to_string(),
            json!({"schemas": {"P": reference}}),
        );
        let mut schemas: Map<String, Value> = Map::new();
        schemas.insert("A<B>".to_string(), json!({}));
        let source: OpenApiSource = OpenApiSource {
            locations: Arc::new(Locations::of_components("$defs", &schemas)),
            nullable_ref: NullableRef::Ignored,
        };
        convert_loaded(
            &mut document,
            &parse_uri("https://example.com/common.json").expect("uri"),
            &parse_uri("https://example.com/my%20api.json").expect("uri"),
            &source,
            &JsonSchemaSettings {
                lenient_refs: true,
                ..JsonSchemaSettings::default()
            },
        )
        .expect("converts");
        let expected: Value = json!({"$ref": "my api.json#/$defs/A%3CB%3E"});
        let actual: Value = document["components"]["schemas"]["P"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn forced_draft3_wraps_a_nullable_ref_in_its_type() {
        let pet: Value = json!({"$ref": "#/components/schemas/Cat", "nullable": true});
        let expected: Value = json!({"type": [{"$ref": "#/definitions/Cat"}, {"type": "null"}]});
        let actual: Value = pet_30(&pet, &allows_null_draft_03());
        assert_eq!(expected, actual);
    }

    /// Whether `null`, `5` and `"s"` are valid against a nullable `$ref` to `target` with draft 3
    /// forced on the document, then against its bundle.
    fn nullable_ref_verdicts_in_draft3(target: &Value) -> [Vec<bool>; 2] {
        let verdicts = |document: &Value, settings: &JsonSchemaSettings| {
            let schema: Schema = Schema::new_from_serde_value(document, settings).expect("parse");
            let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile");
            let verdicts: Vec<bool> = [json!(null), json!(5), json!("s")]
                .iter()
                .map(|instance: &Value| compiled.is_valid(instance))
                .collect();
            (verdicts, registry.bundle().expect("bundle"))
        };
        let document: Value = json!({"openapi": "3.0.3", "components": {"schemas": {
            "N": {"$ref": "#/components/schemas/T", "nullable": true},
            "S": {"type": "string"},
            "T": target
        }}});
        let mut settings: JsonSchemaSettings = allows_null_draft_03();
        settings.openapi_schema = Some("N".to_string());
        let (original, bundle): (Vec<bool>, Value) = verdicts(&document, &settings);
        let plain: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(SpecVersion::Draft03)
            .build();
        [original, verdicts(&bundle, &plain).0]
    }

    #[test]
    fn forced_draft3_nullable_ref_keeps_the_rules_of_its_target_and_allows_null() {
        let string: Value = json!({"$ref": "#/components/schemas/S"});
        // Every one accepts a string and not 5, and only some accept null.
        let targets: [Value; 9] = [
            json!({"type": "string"}),
            json!({"type": "string", "nullable": true}),
            json!({"type": ["string", "null"]}),
            json!({"type": ["null", string]}),
            json!({"enum": ["s"]}),
            json!({"extends": [string]}),
            json!({"type": "string", "nullable": true, "extends": string}),
            json!({"disallow": ["integer", "null"]}),
            json!({"$ref": "#/components/schemas/S", "nullable": true}),
        ];
        let expected: Vec<(&Value, [Vec<bool>; 2])> = targets
            .iter()
            .map(|target: &Value| (target, [(); 2].map(|()| vec![true, false, true])))
            .collect();
        let actual: Vec<(&Value, [Vec<bool>; 2])> = targets
            .iter()
            .map(|target: &Value| (target, nullable_ref_verdicts_in_draft3(target)))
            .collect();
        assert_eq!(expected, actual);
    }
}
