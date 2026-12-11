//! `OpenAPI` 3.x documents read as JSON Schema ([`InputFormat::OpenApi`]): the JSON Schema
//! document an `OpenAPI` document's `components/schemas` stand for (DESIGN.md, *`OpenAPI` input*).

use super::dialect::{Dialect, IntegerSemantics, SubschemaPosition};
use super::error::OpenApiError;
use super::registry::{Uri, parse_uri, resolve_uri};
use super::settings::{InputFormat, JsonSchemaSettings, NullableRef};
use super::spec_version::SpecVersion;
use crate::json_pointer::{decode_token, fragment_to_pointer, push_uri_fragment};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// `$schema` of a document converted from `OpenAPI` 3.0.
const DRAFT_04_URI: &str = "http://json-schema.org/draft-04/schema#";

/// `$schema` of a document converted from `OpenAPI` 3.1 or 3.2 without its own JSON Schema dialect.
const DRAFT_2020_12_URI: &str = "https://json-schema.org/draft/2020-12/schema";

/// The start of every `OpenAPI` dialect URI (`https://spec.openapis.org/oas/3.1/dialect/base`):
/// Draft 2020-12 with `OpenAPI`'s annotation keywords.
const OPENAPI_DIALECT_PREFIX: &str = "https://spec.openapis.org/oas/";

/// The fragment of a reference to the `components/schemas` object.
const COMPONENTS_SCHEMAS: &str = "#/components/schemas";

/// The fragment of a reference into the `components` object.
const COMPONENTS: &str = "#/components";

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

/// An `OpenAPI` document read as JSON Schema ([`to_json_schema`]).
#[derive(Debug)]
pub(crate) struct Converted {
    /// The JSON Schema document.
    pub(crate) document: Value,
    /// The settings to parse [`Converted::document`] with: JSON Schema input.
    pub(crate) settings: JsonSchemaSettings,
    /// The `OpenAPI` keywords strict parsing accepts in [`Converted::document`].
    pub(crate) keywords: OpenApiKeywords,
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

    /// The root keyword the components move to.
    fn container(self) -> &'static str {
        match self {
            SchemaObject::Draft04 => "definitions",
            SchemaObject::Draft202012 => "$defs",
        }
    }
}

/// The JSON Schema document `document` (an `OpenAPI` 3.x document) stands for, and the settings to
/// parse it with: `components/schemas` become the root's `definitions` (`OpenAPI` 3.0, draft 4) or
/// `$defs` (3.1 and 3.2, Draft 2020-12), with each reference to them moved along: a
/// `#/components/schemas/...` `$ref`, one that spells out the document's own URI
/// ([`JsonSchemaSettings::openapi_document_uri`]), and each `discriminator.mapping` value naming
/// a component. Under `OpenAPI` 3.0, `nullable: true` adds `"null"` to the `type` beside it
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
    let own_dialect: Option<&str> = match schema_object {
        SchemaObject::Draft04 => None,
        SchemaObject::Draft202012 => document
            .get("jsonSchemaDialect")
            .and_then(Value::as_str)
            .filter(|uri| !uri.starts_with(OPENAPI_DIALECT_PREFIX)),
    };
    let keywords: OpenApiKeywords = match (schema_object, own_dialect) {
        (SchemaObject::Draft04, _) => OpenApiKeywords::Oas30,
        (SchemaObject::Draft202012, None) => OpenApiKeywords::Oas31,
        (SchemaObject::Draft202012, Some(_)) => OpenApiKeywords::None,
    };
    let schema_uri: String = match schema_object {
        SchemaObject::Draft04 => DRAFT_04_URI.to_string(),
        SchemaObject::Draft202012 => own_dialect.unwrap_or(DRAFT_2020_12_URI).to_string(),
    };
    let document_uri: Option<Uri> = settings
        .openapi_document_uri
        .as_deref()
        .map(|uri| {
            parse_uri(uri).map_err(|reason| OpenApiError::InvalidDocumentUri {
                uri: uri.to_string(),
                reason,
            })
        })
        .transpose()?;
    let mut schemas: Map<String, Value> = match document.remove("components") {
        None => Map::new(),
        Some(Value::Object(mut components)) => match components.remove("schemas") {
            None => Map::new(),
            Some(Value::Object(schemas)) => schemas,
            Some(_) => return Err(OpenApiError::InvalidComponents),
        },
        Some(_) => return Err(OpenApiError::InvalidComponents),
    };
    let container: &'static str = schema_object.container();
    let mut rewrite: Rewrite = Rewrite {
        schema_object,
        names: schemas.keys().cloned().collect(),
        document_uri,
        nullable_ref: settings.openapi_nullable_ref,
        null_components: BTreeSet::new(),
    };
    if rewrite.nullable_ref == NullableRef::AllowsNull {
        rewrite.null_components = rewrite.null_components(&schemas);
    }
    rewrite.schemas(&mut schemas)?;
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
        // `allOf`, not a `$ref` beside `definitions`: draft 4 ignores a `$ref`'s siblings.
        root.insert(
            "allOf".to_string(),
            Value::Array(vec![Value::Object(target)]),
        );
    }
    if !schemas.is_empty() {
        root.insert(container.to_string(), Value::Object(schemas));
    }
    let mut settings: JsonSchemaSettings = settings.clone();
    settings.input_format = InputFormat::JsonSchema;
    settings.openapi_schema = None;
    settings.openapi_document_uri = None;
    settings.openapi_nullable_ref = NullableRef::default();
    if schema_object == SchemaObject::Draft04 && settings.integer_semantics.is_none() {
        // Kept numeric while goddtriffin/json-schema-rs#670 decides OpenAPI 3.0's integers.
        settings.integer_semantics = Some(IntegerSemantics::Numeric);
    }
    Ok(Converted {
        document: Value::Object(root),
        settings,
        keywords,
    })
}

/// The `$ref` to component `name` once it is under `container`: `#/definitions/a~1b`.
fn component_reference(container: &str, name: &str) -> String {
    let mut reference: String = "#".to_string();
    push_uri_fragment([container, name].into_iter(), &mut reference);
    reference
}

/// How the schemas of `components/schemas` are rewritten.
struct Rewrite {
    schema_object: SchemaObject,
    /// The keys of `components/schemas`, which a `discriminator.mapping` value can name.
    names: BTreeSet<String>,
    /// The URI the document was read from, if known.
    document_uri: Option<Uri>,
    nullable_ref: NullableRef,
    /// Under [`NullableRef::AllowsNull`], the components that already allow `null`
    /// ([`Rewrite::null_components`]), so a nullable `$ref` to one is not wrapped again.
    null_components: BTreeSet<String>,
}

impl Rewrite {
    /// Rewrites every schema object below `schemas` (walked through the subschema positions of
    /// the Schema Object's draft, with an explicit stack): each reference to `components/schemas`
    /// (a `$ref` and a `discriminator.mapping` value) to the container the components move to
    /// and, under `OpenAPI` 3.0, each `nullable`. A `$ref` into any other part of `components`
    /// (`#/components/parameters/P/schema`) is an [`OpenApiError::UnsupportedReference`]: only
    /// `components/schemas` is kept.
    fn schemas(&self, schemas: &mut Map<String, Value>) -> Result<(), OpenApiError> {
        let dialect: Dialect = Dialect::for_spec_version(self.schema_object.spec_version());
        let id_keyword: &'static str = dialect.id_keyword();
        // The base URIs met so far (each nested `$id` adds one); each node carries its index.
        let mut bases: Vec<Uri> = self.document_uri.iter().cloned().collect();
        let start: Option<usize> = self.document_uri.as_ref().map(|_| 0);
        let mut stack: Vec<(&mut Value, Option<usize>)> =
            schemas.values_mut().map(|schema| (schema, start)).collect();
        while let Some((node, mut base)) = stack.pop() {
            let Value::Object(map) = node else {
                continue;
            };
            if self.schema_object == SchemaObject::Draft04 {
                let wrap_reference: bool = self.nullable_ref == NullableRef::AllowsNull
                    && is_reference_schema(map)
                    && !self.references_null_component(map, base.map(|index| &bases[index]));
                apply_nullable(map, wrap_reference);
            }
            // Draft 4 ignores an `id` beside `$ref`, as it ignores every sibling.
            let ignores_id: bool =
                self.schema_object == SchemaObject::Draft04 && map.contains_key("$ref");
            if let (Some(index), Some(Value::String(id)), false) =
                (base, map.get(id_keyword), ignores_id)
                && let Ok(uri) = resolve_uri(&bases[index], id)
            {
                bases.push(uri);
                base = Some(bases.len() - 1);
            }
            let base_uri: Option<&Uri> = base.map(|index| &bases[index]);
            if let Some(Value::String(reference)) = map.get_mut("$ref") {
                let local: String = self.local_reference(reference, base_uri);
                if let Some(rest) = local.strip_prefix(COMPONENTS_SCHEMAS)
                    && (rest.is_empty() || rest.starts_with('/'))
                {
                    *reference = format!("#/{}{rest}", self.schema_object.container());
                } else if let Some(rest) = local.strip_prefix(COMPONENTS)
                    && (rest.is_empty() || rest.starts_with('/'))
                {
                    return Err(OpenApiError::UnsupportedReference {
                        reference: reference.clone(),
                    });
                } else if local.starts_with('#') {
                    *reference = local;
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
                let Some(position) = dialect.keyword(key).and_then(|k| k.subschemas) else {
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
        let Ok(resolved) = resolve_uri(base, reference) else {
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

    /// The components (`OpenAPI` 3.0, as written) whose schema already allows `null`: a `type`
    /// that includes `"null"`, `nullable: true` beside a `type`, `nullable: true` beside a
    /// reference ([`is_reference_schema`], which [`NullableRef::AllowsNull`] wraps), or a reference
    /// to such a component. Found by repeating a pass over the components until none is added,
    /// so a chain of references needs no recursion; each pass adds one or stops.
    fn null_components(&self, schemas: &Map<String, Value>) -> BTreeSet<String> {
        let mut found: BTreeSet<String> = BTreeSet::new();
        loop {
            let before: usize = found.len();
            for (name, schema) in schemas {
                let Value::Object(map) = schema else {
                    continue;
                };
                if found.contains(name) {
                    continue;
                }
                let nullable: bool = map.get("nullable") == Some(&Value::Bool(true));
                let allows_null: bool = type_includes_null(map)
                    || (nullable && (map.contains_key("type") || is_reference_schema(map)))
                    || (is_reference_schema(map)
                        && self.references(map, self.document_uri.as_ref(), &found));
                if allows_null {
                    found.insert(name.clone());
                }
            }
            if found.len() == before {
                return found;
            }
        }
    }

    /// Whether the reference schema `map` ([`is_reference_schema`]) points at a component in
    /// [`Rewrite::null_components`]. `base` is the base URI of `map`'s parent.
    fn references_null_component(&self, map: &Map<String, Value>, base: Option<&Uri>) -> bool {
        self.references(map, base, &self.null_components)
    }

    /// Whether the reference schema `map`, below base URI `base`, points at a component named
    /// in `names`. Its own `id` (draft 4 ignores one beside `$ref`) is resolved first.
    fn references(
        &self,
        map: &Map<String, Value>,
        base: Option<&Uri>,
        names: &BTreeSet<String>,
    ) -> bool {
        let reference: Option<&str> = match map.get("$ref") {
            Some(Value::String(reference)) => Some(reference),
            Some(_) => None,
            None => match map.get("allOf") {
                Some(Value::Array(entries)) => match entries.as_slice() {
                    [Value::Object(entry)] => entry.get("$ref").and_then(Value::as_str),
                    _ => None,
                },
                _ => None,
            },
        };
        let Some(reference) = reference else {
            return false;
        };
        let own_base: Option<Uri> = match (base, map.get("id"), map.contains_key("$ref")) {
            (Some(base), Some(Value::String(id)), false) => resolve_uri(base, id).ok(),
            _ => None,
        };
        let local: String = self.local_reference(reference, own_base.as_ref().or(base));
        let Some(token) = local
            .strip_prefix(COMPONENTS_SCHEMAS)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|token| !token.contains('/'))
        else {
            return false;
        };
        fragment_to_pointer(token)
            .and_then(|token| decode_token(&token).ok())
            .is_some_and(|name| names.contains(&name))
    }

    /// Rewrites a `discriminator.mapping` value: a component's name (`Cat`, which wins over
    /// reading it as a relative reference) becomes the `$ref` to the component, and a reference to
    /// one (`#/components/schemas/Cat`, or through the document's own URI) moves to the container.
    /// Any other value is left as written: `discriminator` is an annotation, never resolved.
    fn rewrite_mapping(&self, target: &mut String, base: Option<&Uri>) {
        let container: &'static str = self.schema_object.container();
        if self.names.contains(target.as_str()) {
            *target = component_reference(container, target);
            return;
        }
        let local: String = self.local_reference(target, base);
        if let Some(rest) = local.strip_prefix(COMPONENTS_SCHEMAS)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            *target = format!("#/{container}{rest}");
        }
    }
}

/// Reads `OpenAPI` 3.0's boolean `nullable` into `schema`'s `type`: `true` adds `"null"` to an
/// explicit `type` (`OpenAPI` 3.0.3 §4.7.24.1: without `type` it has no effect). `enum` is left as
/// written, so a nullable enum allows `null` only when it lists it. A `nullable` that is not a
/// boolean is left as an unknown keyword. With `wrap_reference` (under
/// [`NullableRef::AllowsNull`], for a reference to a component that does not already allow
/// `null`), `nullable: true` beside a `$ref` (whose siblings 3.0 ignores) or beside an `allOf`
/// holding only one `$ref` wraps the schema as `{"anyOf": [<schema>, {"type": "null"}]}` instead.
fn apply_nullable(schema: &mut Map<String, Value>, wrap_reference: bool) {
    let Some(&Value::Bool(nullable)) = schema.get("nullable") else {
        return;
    };
    schema.remove("nullable");
    if !nullable {
        return;
    }
    if wrap_reference && is_reference_schema(schema) {
        let inner: Map<String, Value> = std::mem::take(schema);
        let mut null: Map<String, Value> = Map::new();
        null.insert("type".to_string(), Value::String("null".to_string()));
        schema.insert(
            "anyOf".to_string(),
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
    use super::{OpenApiKeywords, to_json_schema};
    use crate::json_schema::dialect::IntegerSemantics;
    use crate::json_schema::error::OpenApiError;
    use crate::json_schema::settings::{InputFormat, JsonSchemaSettings, NullableRef};
    use serde_json::{Value, json};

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
        let expected: (Option<String>, NullableRef) = (None, NullableRef::Ignored);
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            openapi_nullable_ref: NullableRef::AllowsNull,
            ..petstore()
        };
        let converted: JsonSchemaSettings = to_json_schema(json!({"openapi": "3.0.3"}), &settings)
            .expect("convert")
            .settings;
        let actual: (Option<String>, NullableRef) = (
            converted.openapi_document_uri,
            converted.openapi_nullable_ref,
        );
        assert_eq!(expected, actual);
    }
}
