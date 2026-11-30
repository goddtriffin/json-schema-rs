//! Reverse codegen: Rust types to JSON Schema.
//!
//! Types implement [`ToJsonSchema`] to produce a [`JsonSchema`] value that can be
//! serialized via [`TryFrom`] to String or `Vec<u8>`.

mod anchors;
#[doc(hidden)]
pub mod derive_support;
mod dialect;
mod dynamic_anchors;
mod error;
mod generated;
mod recursive_refs;
mod ref_tails;
mod resource_uri;
mod settings;
mod unknown_keywords;
mod upgrade;

pub use error::{ReverseCodeGenError, ReverseCodeGenResult};
pub use generated::{GeneratedSchema, GeneratedSchemaResult};
pub use settings::{
    MetaSchema, NumberFormats, ReverseCodeGenSettings, ReverseCodeGenSettingsBuilder, TargetDialect,
};

use crate::json_pointer::{fragment_to_pointer, pointer_to_fragment};
use crate::json_schema::registry::{is_schema_content, parse_uri};
use crate::json_schema::{
    Dialect, JsonSchema, JsonType, RefSiblings, Schema, SpecVersion, SubschemaPosition,
    opens_embedded_resource,
};
use resource_uri::Placed;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Trait for types that can produce a JSON Schema.
///
/// Implemented for primitive/standard types (e.g. `String`, `Option<T>`) and for
/// structs via `#[derive(ToJsonSchema)]` with optional container/field attributes.
pub trait ToJsonSchema {
    /// Returns the JSON Schema for this type as a standalone root schema.
    ///
    /// # Errors
    ///
    /// Every problem that keeps the types from forming a valid document, one per instance (see
    /// [`SchemaGenerator::into_root_schema`]).
    fn json_schema() -> ReverseCodeGenResult;

    /// Returns the schema for this type as a subschema of the document `generator` is
    /// building.
    ///
    /// Named types (derived structs and enums) return a `$ref` and register their body in the
    /// generator's `$defs`; containers pass the generator through to their element types. The
    /// default inlines [`ToJsonSchema::json_schema`], hoisting any `$defs` it carries into the
    /// generator, so a hand-written impl only needs `json_schema`; its errors are reported to
    /// the generator.
    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        match Self::json_schema() {
            Ok(schema) => generator.inline_subschema(schema),
            Err(errors) => {
                generator.report_errors(errors);
                JsonSchema::default()
            }
        }
    }

    /// Identity of this type in a [`SchemaGenerator`]: two types with the same `schema_id`
    /// share one `$defs` entry.
    ///
    /// The derive returns the type's full path (`module_path!()` plus the type name), so
    /// same-name types from different modules stay distinct.
    #[doc(hidden)]
    #[must_use]
    fn schema_id() -> &'static str {
        std::any::type_name::<Self>()
    }

    /// Builds this type's schema as the root of a document written by `generator`: the
    /// generator's [`ReverseCodeGenSettings`] decide the dialect and the layout.
    ///
    /// The default builds [`ToJsonSchema::json_schema_with`] into the generator and finishes
    /// it; the derive overrides it to return a named type's body inline as the root.
    ///
    /// # Errors
    ///
    /// See [`SchemaGenerator::into_root_schema`].
    #[doc(hidden)]
    fn json_schema_root(mut generator: SchemaGenerator) -> GeneratedSchemaResult {
        let body: JsonSchema = Self::json_schema_with(&mut generator);
        generator.into_root_schema(body)
    }

    /// The schema of this type where serde reads it from its parent's own map, under
    /// `#[serde(flatten)]`: the type's body itself rather than a `$ref` to it, so its
    /// properties can merge into the parent's.
    ///
    /// The derive returns a struct's or enum's body (an externally tagged enum's unit variants
    /// as `{"Name": null}` objects, the shape serde reads them in there); the default is
    /// [`ToJsonSchema::json_schema_with`].
    #[doc(hidden)]
    fn json_schema_flattened(generator: &mut SchemaGenerator) -> JsonSchema {
        Self::json_schema_with(generator)
    }

    /// The keys serde takes out of the parent's map when it reads this type under
    /// `#[serde(flatten)]`, so that a later flattened field never sees them.
    ///
    /// A derived struct with no flattened field of its own takes every name and alias of the
    /// fields it reads (serde reads it with `deserialize_struct`); a newtype, a transparent
    /// struct, a `from` type and a `Box` take what the type they read as takes (`visiting` holds
    /// the newtypes on the way, so one that holds itself ends the walk). A derived externally
    /// tagged enum may take any name or alias of the variants it reads, but only one of them:
    /// `deserialize_enum` takes the entry of the first variant key it finds in map order
    /// ([`FlattenedKeys::first_only`](derive_support::FlattenedKeys::first_only)). An adjacently
    /// tagged one takes its tag and content (`deserialize_struct`). Everything else takes none,
    /// the default: a map, a struct that flattens, an internally tagged or untagged enum and an
    /// enum with an untagged variant read the map whole (`deserialize_map`, or a buffered copy),
    /// which takes nothing. A derived struct that flattens, and a derived enum whose variants
    /// read a buffered copy, still pass up the externally tagged enums flattened inside them
    /// ([`FlattenedKeys::nested`](derive_support::FlattenedKeys::nested)).
    #[doc(hidden)]
    fn json_schema_flattened_keys(
        visiting: &mut Vec<&'static str>,
    ) -> derive_support::FlattenedKeys {
        let _ = visiting;
        derive_support::FlattenedKeys::NONE
    }
}

/// Prefix of the provisional `$ref` the generator returns for a definition until
/// [`SchemaGenerator::into_root_schema`] assigns final `$defs` names. A second `#` is not a
/// valid URI character, so no `$ref` written by hand can start with it.
const PROVISIONAL_REF_PREFIX: &str = "#/$defs/#";

/// Prefix of the provisional `$ref` to a schema resource (a derived type with `$id`), followed
/// by the resource's index. [`SchemaGenerator::into_root_schema`] replaces it with the reference
/// that resolves to the resource from the base URI of the schema it appears in.
const RESOURCE_REF_PREFIX: &str = "#/$id/#";

/// Provisional `$ref` from inside a resource to the resource itself (and from the document
/// root that is a resource to the root). [`SchemaGenerator::into_root_schema`] writes it as
/// `#`; until then it is told apart from a `#` written by hand, which
/// [`SchemaGenerator::inline_subschema`] reads as a ref into the standalone schema's own body.
const SELF_RESOURCE_REF: &str = "#/$id/#self";

/// Identity of one `$defs` entry. Entries that share a name are suffixed in this order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DefinitionIdentity {
    /// A named type, by [`ToJsonSchema::schema_id`].
    Type(String),
    /// A `$defs` entry hoisted from a standalone schema, in the order it was first seen.
    Hoisted(usize),
    /// A copy a `#[serde(flatten)]` position refers to instead of a definition (see
    /// [`SchemaGenerator::flattened_twin`]), in the order it was made. Named after every other
    /// entry, so it never takes a name a type or a hoisted entry has.
    Twin(usize),
}

/// One `$defs` entry of the document being built.
#[derive(Debug, Clone)]
struct Definition {
    identity: DefinitionIdentity,
    /// Preferred `$defs` key: the bare type name, or the hoisted key.
    name: String,
    /// `None` while the body is being built, and for a root that nothing refers back to. A
    /// hoisted entry may be a boolean schema.
    body: Option<Schema>,
    /// Whether the body of a hoisted definition declares an identifier (see
    /// [`declares_identifier`]), so an equal body merges into it whatever its name. Always
    /// `false` for a named type, which is never merged away.
    declares_identifier: bool,
}

/// A standalone schema already passed to [`SchemaGenerator::inline_subschema`] and the
/// subschema it produced, so inlining the same schema again reuses its definitions.
#[derive(Debug, Clone)]
struct InlinedSchema {
    standalone: JsonSchema,
    inlined: JsonSchema,
}

/// The `$defs` of one schema resource: the document root, or a derived type with `$id` whose
/// body is being built. A `#/$defs/...` `$ref` inside a resource resolves against that
/// resource (2020-12 core §9.2.1), so each resource carries the definitions its refs name.
#[derive(Debug, Default, Clone)]
struct Scope {
    definitions: Vec<Definition>,
    type_definitions: BTreeMap<String, usize>,
    pending: BTreeSet<usize>,
    referenced_while_pending: BTreeSet<usize>,
    inlined: Vec<InlinedSchema>,
    /// The twin of each schema a flattened position refers to (see
    /// [`SchemaGenerator::flattened_twin`]), by what it copies.
    flattened_twins: BTreeMap<TwinKey, usize>,
    /// What each twin copies, by the twin's index.
    twin_origins: BTreeMap<usize, TwinKey>,
    /// The named types a flattened position copied in place of its ref (see
    /// [`SchemaGenerator::mark_flattened_copy`]).
    flattened_copies: BTreeSet<usize>,
    /// The copy of each resource body and resource definition a flattened position reads (see
    /// [`SchemaGenerator::resource_view`]), by what it copies; `None` when it cannot be copied.
    transplanted: BTreeMap<Transplanted, Option<usize>>,
    /// The body of each named type written where it is used
    /// ([`ReverseCodeGenSettings::inline_subschemas`]), by [`ToJsonSchema::schema_id`].
    inline_bodies: BTreeMap<String, JsonSchema>,
    /// [`ToJsonSchema::schema_id`] of the `$id` type this scope is the root of, if any.
    resource: Option<String>,
    /// The inlined regions ([`dynamic_anchors::KeptDynamicAnchor`]) each definition belongs
    /// to, by index: the body and the `$defs` entries of a standalone schema whose
    /// `$dynamicAnchor` is kept here, which [`Scope::finish`] marks for
    /// [`dynamic_anchors::settle`].
    regions: BTreeMap<usize, BTreeSet<usize>>,
}

/// What a twin ([`SchemaGenerator::flattened_twin`]) copies: the index of a definition, the
/// JSON Pointer of the copied schema in its body (`""` for the whole body), and the keys the
/// copy sees beside the ones serde hands it.
pub(super) type TwinKey = (usize, String, HiddenKeys);

/// The keys a schema at a flattened position sees beside the ones serde hands the flattened
/// field (the parent's own fields' and aliases', those of the flattened structs before it, an
/// internal tag), and how many of them every object the enclosing schema accepts holds (a
/// required field without an alias and a tag always, exactly one name of a required aliased
/// field), so that a count of keys can leave them out exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct HiddenKeys {
    /// Every hidden key.
    pub(super) keys: BTreeSet<String>,
    /// The hidden keys always present, a subset of `keys`.
    pub(super) present: BTreeSet<String>,
    /// Groups of hidden keys of which the object holds exactly one (a required aliased field's
    /// name and aliases), each a subset of `keys`. A list, so that two fields sharing names stay
    /// two groups and the count sees the overlap.
    pub(super) exactly_one: Vec<BTreeSet<String>>,
}

impl HiddenKeys {
    /// An internal tag, which every object of the enum holds.
    pub(super) fn tag(tag: &str) -> HiddenKeys {
        HiddenKeys {
            keys: BTreeSet::from([tag.to_string()]),
            present: BTreeSet::from([tag.to_string()]),
            exactly_one: Vec::new(),
        }
    }

    /// Adds the keys of `other`, which are hidden too (an enclosing flatten's).
    fn extend(&mut self, other: &HiddenKeys) {
        self.keys.extend(other.keys.iter().cloned());
        self.present.extend(other.present.iter().cloned());
        self.exactly_one.extend(other.exactly_one.iter().cloned());
    }
}

/// What a copy [`SchemaGenerator::resource_view`] makes in the current resource copies: the
/// body of a built resource, or a definition of its scope (by index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Transplanted {
    Resource(usize),
    Definition(usize, usize),
}

/// A derived type with `$id`.
#[derive(Debug)]
struct Resource {
    schema_id: String,
    /// Preferred `$defs` key.
    name: String,
    id: String,
    /// The body and its scope as built, with refs to other resources still provisional. `None`
    /// while the body is being built, and for the document root (whose scope is the document's).
    built: Option<(JsonSchema, Scope)>,
}

/// One embedded copy of a resource in the finished document, or the document root itself.
#[derive(Debug)]
struct Node {
    /// Index into [`SchemaGenerator::resources`]; `None` for a document root without `$id`.
    resource: Option<usize>,
    /// The node whose `$defs` hold this copy; `None` for the document root.
    parent: Option<usize>,
    /// Its URI under each placeholder document base; `None` when its `$id` is not a URI
    /// reference, so refs to and from it are written as is.
    uri: Option<Placed>,
}

/// How one node refers to another.
#[derive(Debug, Clone)]
enum NodeRef {
    /// From the document root (or a `$defs` entry sharing its base) to a resource embedded in
    /// the root `$defs`: `#/$defs/<Name>`.
    RootDefinition(usize),
    /// A URI reference that resolves to the target from the referrer's base.
    Uri(String),
}

/// Generator context for one root schema: owns the `$defs` entries and the set of named types
/// whose body is being built.
///
/// Entries are keyed by identity ([`ToJsonSchema::schema_id`] for named types), not by name.
/// A named type found in the pending set returns its `$ref` immediately, so a cycle of any
/// length between derived types terminates. Descent depth is bounded by the number of
/// distinct named types (each is built at most once per scope) times the number of distinct
/// `$id` types (each is built at most once per generator), plus the nesting of container types
/// written in the source.
///
/// A derived type with `$id` is its own schema resource ([`SchemaGenerator::resource_subschema`]):
/// its body is built in a child scope whose `$defs` it carries, and it is embedded once, in the
/// document root `$defs`. Inside a resource, a reference to the resource itself is `#` and a
/// reference to another resource is that resource's `$id`.
///
/// `$ref`s returned while building are provisional: [`SchemaGenerator::into_root_schema`]
/// assigns the final `$defs` keys (the bare name when unique, otherwise a numeric suffix on
/// every entry sharing it, ordered by identity) and rewrites them.
#[derive(Debug, Default)]
pub struct SchemaGenerator {
    settings: ReverseCodeGenSettings,
    document: Scope,
    /// Scopes of the `$id` types being built, innermost last.
    resource_scopes: Vec<Scope>,
    /// Every `$id` type seen so far, in the order first seen.
    resources: Vec<Resource>,
    /// Index into `resources` by [`ToJsonSchema::schema_id`].
    resource_indices: BTreeMap<String, usize>,
    /// The resource the document root is, if it has `$id`.
    root_resource: Option<usize>,
    /// Problems reported while building, returned by [`SchemaGenerator::into_root_schema`].
    errors: Vec<ReverseCodeGenError>,
    /// The named types whose bodies are being inlined ([`SchemaGenerator::inline_named`]), so a
    /// type that flattens itself falls back to a `$ref` instead of recursing forever.
    inlining: BTreeSet<String>,
    /// The `$dynamicAnchor`s inlined schemas move into a resource, settled once the document is
    /// finished.
    kept_dynamic_anchors: Vec<dynamic_anchors::KeptDynamicAnchor>,
    /// How many inlined regions (standalone schemas whose `$dynamicAnchor` is kept) there are.
    inlined_regions: usize,
}

impl SchemaGenerator {
    /// Creates a generator with no definitions that writes its document as `settings` say.
    /// `SchemaGenerator::default()` writes the spec-exact 2020-12 document.
    #[must_use]
    pub fn new(settings: ReverseCodeGenSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    /// The settings this generator writes its document with, for a hand-written
    /// [`ToJsonSchema::json_schema_with`] whose schema depends on them.
    #[must_use]
    pub fn settings(&self) -> &ReverseCodeGenSettings {
        &self.settings
    }

    /// Builds the root schema of `T` as a document written as this generator's settings say.
    ///
    /// # Errors
    ///
    /// See [`SchemaGenerator::into_root_schema`].
    pub fn into_root_schema_for<T: ToJsonSchema + ?Sized>(self) -> GeneratedSchemaResult {
        T::json_schema_root(self)
    }

    /// Returns a `$ref` to the named type `schema_id` (preferred `$defs` key `name`), building
    /// its body with `build` the first time `schema_id` is requested in the current resource.
    ///
    /// When `schema_id` is already being built (a recursive reference), the `$ref` is returned
    /// without calling `build`.
    pub fn named_subschema(
        &mut self,
        schema_id: &str,
        name: &str,
        build: impl FnOnce(&mut Self) -> JsonSchema,
    ) -> JsonSchema {
        let inline: bool = self.settings.inline_subschemas;
        self.named_subschema_inlined(schema_id, name, inline, build)
    }

    /// [`SchemaGenerator::named_subschema`], writing the body where it is used only when
    /// `inline`.
    fn named_subschema_inlined(
        &mut self,
        schema_id: &str,
        name: &str,
        inline: bool,
        build: impl FnOnce(&mut Self) -> JsonSchema,
    ) -> JsonSchema {
        let scope: &mut Scope = self.current_scope();
        if inline && let Some(body) = scope.inline_bodies.get(schema_id) {
            return body.clone();
        }
        let index: usize = if let Some(&index) = scope.type_definitions.get(schema_id) {
            if scope.pending.contains(&index) {
                scope.referenced_while_pending.insert(index);
            }
            index
        } else {
            let index: usize = scope.push_type_definition(schema_id, name);
            scope.pending.insert(index);
            let body: JsonSchema = build(self);
            let scope: &mut Scope = self.current_scope();
            scope.pending.remove(&index);
            if inline && !scope.referenced_while_pending.contains(&index) {
                // Nothing refers back to it: it is written where it is used, and the
                // definition is dropped.
                scope
                    .inline_bodies
                    .insert(schema_id.to_string(), body.clone());
                return body;
            }
            scope.definitions[index].body = Some(body.into());
            index
        };
        ref_schema(provisional_ref(index))
    }

    /// Returns the body of the named type `schema_id` itself, built by `inline`, for a position
    /// that needs the schema rather than a `$ref` to it (a `#[serde(flatten)]` field merges the
    /// body's properties into its parent).
    ///
    /// When the type is already being built or inlined (a type that flattens itself), this is
    /// `fallback` (the type's `$ref`) instead, so building always ends.
    pub fn inline_named(
        &mut self,
        schema_id: &str,
        inline: impl FnOnce(&mut Self) -> JsonSchema,
        fallback: impl FnOnce(&mut Self) -> JsonSchema,
    ) -> JsonSchema {
        let scope: &Scope = self.resource_scopes.last().unwrap_or(&self.document);
        let pending_definition: bool = scope
            .type_definitions
            .get(schema_id)
            .is_some_and(|index| scope.pending.contains(index));
        let pending_resource: bool = self
            .resource_indices
            .get(schema_id)
            .is_some_and(|&index| self.resources[index].built.is_none());
        if pending_definition || pending_resource || self.inlining.contains(schema_id) {
            return fallback(self);
        }
        self.inlining.insert(schema_id.to_string());
        let body: JsonSchema = inline(self);
        self.inlining.remove(schema_id);
        body
    }

    /// Returns a `$ref` to the named type `schema_id` with `$id` `id` (preferred `$defs` key
    /// `name`), building its body with `build` in its own scope the first time `schema_id` is
    /// requested.
    ///
    /// The body carries the `$defs` of the named types it refers to. The `$ref` is provisional
    /// until [`SchemaGenerator::into_root_schema`] writes it: `#` from inside the resource
    /// itself, else the reference that resolves to the placed resource from the referrer's base
    /// URI.
    ///
    /// A fragment-only or empty `id` (`#a`, `#`, `""`) starts no resource: it does not change
    /// the base URI, so `$ref`s inside the body resolve against the enclosing resource (see
    /// [`resource_uri::starts_resource`]). Such a type is a named type
    /// ([`SchemaGenerator::named_subschema`]) whose body keeps the `$id`, a plain-name anchor of
    /// the enclosing resource (`$anchor` from 2019-09). It is never written in place, even with
    /// [`ReverseCodeGenSettings::inline_subschemas`]: an anchor names one schema, and a second
    /// copy would declare it twice.
    pub fn resource_subschema(
        &mut self,
        schema_id: &str,
        name: &str,
        id: &str,
        build: impl FnOnce(&mut Self) -> JsonSchema,
    ) -> JsonSchema {
        if self.current_scope().resource.as_deref() == Some(schema_id) {
            return ref_schema(SELF_RESOURCE_REF.to_string());
        }
        if let Some(&index) = self.resource_indices.get(schema_id) {
            return ref_schema(resource_ref(index));
        }
        if !resource_uri::starts_resource(id) {
            return self.named_subschema_inlined(schema_id, name, false, build);
        }

        let index: usize = self.push_resource(schema_id, name, id);
        self.resource_scopes.push(Scope {
            resource: Some(schema_id.to_string()),
            ..Scope::default()
        });
        let body: JsonSchema = build(self);
        let Some(scope) = self.resource_scopes.pop() else {
            unreachable!("`build` returns with the scope stack it was given");
        };
        self.resources[index].built = Some((body, scope));
        ref_schema(resource_ref(index))
    }

    /// Builds the root schema for the named type `schema_id` (preferred `$defs` key `name`)
    /// from `build`.
    ///
    /// The root body is returned inline. It is also placed in `$defs` when a nested type
    /// refers back to it, so that `$ref` resolves.
    ///
    /// # Errors
    ///
    /// See [`SchemaGenerator::into_root_schema`].
    pub fn into_named_root_schema(
        mut self,
        schema_id: &str,
        name: &str,
        build: impl FnOnce(&mut Self) -> JsonSchema,
    ) -> GeneratedSchemaResult {
        let index: usize = match self.document.type_definitions.get(schema_id) {
            Some(&index) => index,
            None => self.document.push_type_definition(schema_id, name),
        };
        self.document.pending.insert(index);
        let body: JsonSchema = build(&mut self);
        self.document.pending.remove(&index);
        if self.document.referenced_while_pending.contains(&index) {
            self.document.definitions[index].body = Some(body.clone().into());
        }
        self.into_root_schema(body)
    }

    /// Builds the root schema for the named type `schema_id` with `$id` `id` (preferred `$defs`
    /// key `name`, used if another resource needs its own copy of it) from `build`.
    ///
    /// The document root is the resource, so a nested reference back to it is `#` and it never
    /// appears in its own `$defs`. A fragment-only or empty `id` starts no resource (see
    /// [`SchemaGenerator::resource_subschema`]), but a nested reference back to the root is `#`
    /// all the same.
    ///
    /// # Errors
    ///
    /// See [`SchemaGenerator::into_root_schema`].
    pub fn into_resource_root_schema(
        mut self,
        schema_id: &str,
        name: &str,
        id: &str,
        build: impl FnOnce(&mut Self) -> JsonSchema,
    ) -> GeneratedSchemaResult {
        self.document.resource = Some(schema_id.to_string());
        if resource_uri::starts_resource(id) {
            self.root_resource = Some(self.push_resource(schema_id, name, id));
        }
        let body: JsonSchema = build(&mut self);
        self.into_root_schema(body)
    }

    /// Records problems found while building the document (for example by a hand-written
    /// [`ToJsonSchema::json_schema_with`] whose element type failed);
    /// [`SchemaGenerator::into_root_schema`] returns them.
    pub fn report_errors(&mut self, errors: impl IntoIterator<Item = ReverseCodeGenError>) {
        self.errors.extend(errors);
    }

    /// Assigns the final `$defs` keys, rewrites every provisional `$ref` in `body` and the
    /// definitions, attaches the `$defs` (if any) to `body` and returns it as the root schema:
    /// the 2020-12 model, plus its form in the target dialect when that differs (see
    /// [`GeneratedSchema`]).
    ///
    /// Each name used by one entry stays bare. When several entries share a name, every one
    /// of them gets a numeric suffix (`Name0`, `Name1`, ...) in identity order, skipping
    /// suffixed names that are already taken. A hoisted entry whose name and body equal
    /// another entry's is merged into it first.
    ///
    /// Each resource (derived type with `$id`) is embedded in the document root `$defs`, and
    /// every `$ref` to it is written so that it resolves to it from the referring schema's base
    /// URI (RFC 3986 §5.2): its `$id` as written when that works, else the relative or absolute
    /// reference that does. A resource whose URI depends on the document's own base cannot be
    /// reached from a resource with an absolute `$id` (the document base is unknown), so that
    /// resource carries its own copy in its `$defs`, where the copy resolves against it. Two
    /// types whose `$id`s resolve to the same URI with identical schemas are embedded once.
    ///
    /// # Errors
    ///
    /// Every problem found, one per instance: each error reported with
    /// [`SchemaGenerator::report_errors`], a [`ReverseCodeGenError::InvalidResourceId`] per type
    /// whose `$id` is not a URI reference, and a [`ReverseCodeGenError::DuplicateResourceId`]
    /// per type whose `$id` resolves to the URI of an earlier one with a different schema.
    pub fn into_root_schema(mut self, mut body: JsonSchema) -> GeneratedSchemaResult {
        self.resolve_self_refs(&mut body);
        let mut errors: Vec<ReverseCodeGenError> = std::mem::take(&mut self.errors);
        let kept_dynamic_anchors: Vec<dynamic_anchors::KeptDynamicAnchor> =
            std::mem::take(&mut self.kept_dynamic_anchors);
        let settings: ReverseCodeGenSettings = std::mem::take(&mut self.settings);
        let target: TargetDialect = settings.target();
        let path: String = match definitions_path(&settings) {
            Ok(path) => path,
            Err(error) => {
                errors.push(error);
                target.default_definitions_path().to_string()
            }
        };
        if path != target.default_definitions_path() {
            errors.extend(self.resources.iter().map(|resource| {
                ReverseCodeGenError::ResourceOutsideDefinitions {
                    path: path.clone(),
                    schema_id: resource.schema_id.clone(),
                }
            }));
        }
        let model_path: &str = model_definitions_path(target, &path);
        let aliases: ModelAliases = if model_path != path {
            ModelAliases::HandWrittenAndGenerated
        } else if is_draft_4_to_7(target) {
            ModelAliases::HandWritten
        } else {
            ModelAliases::None
        };
        let (mut schema, mut definitions): (JsonSchema, BTreeMap<String, Schema>) =
            if self.resources.is_empty() {
                let existing: ExistingDefinitions = existing_definitions(&settings, &path, &body);
                std::mem::take(&mut self.document).finish(
                    body,
                    model_path,
                    aliases,
                    &existing,
                    &mut errors,
                )
            } else {
                let existing: ExistingDefinitions = existing_definitions(&settings, &path, &body);
                self.into_root_schema_with_resources(
                    body,
                    model_path,
                    aliases,
                    &existing,
                    target,
                    &mut errors,
                )
            };
        if target.spec_version() == Some(SpecVersion::Draft202012) {
            dynamic_anchors::settle(
                &kept_dynamic_anchors,
                model_path,
                &mut schema,
                &mut definitions,
                &mut errors,
            );
        }
        if target.spec_version() == Some(SpecVersion::Draft201909) {
            recursive_refs::settle(model_path, &mut schema, &mut definitions);
        }
        let generated: GeneratedSchema = finish_document(
            &settings,
            &path,
            model_path,
            schema,
            definitions,
            &mut errors,
        );
        if errors.is_empty() {
            Ok(generated)
        } else {
            Err(errors)
        }
    }

    /// Writes every [`SELF_RESOURCE_REF`] as `#`, before anything reads the refs: each one sits in
    /// the body or a definition of the resource it names, which `#` resolves to.
    fn resolve_self_refs(&mut self, body: &mut JsonSchema) {
        let resolve = |reference: &str| -> Option<String> {
            (reference == SELF_RESOURCE_REF).then(|| "#".to_string())
        };
        self.document.rewrite_refs(body, &resolve);
        for (resource_body, scope) in self
            .resources
            .iter_mut()
            .filter_map(|resource| resource.built.as_mut())
        {
            scope.rewrite_refs(resource_body, &resolve);
        }
    }

    /// [`SchemaGenerator::into_root_schema`] for a document that embeds resources.
    fn into_root_schema_with_resources(
        mut self,
        body: JsonSchema,
        path: &str,
        aliases: ModelAliases,
        existing: &ExistingDefinitions,
        target: TargetDialect,
        errors: &mut Vec<ReverseCodeGenError>,
    ) -> (JsonSchema, BTreeMap<String, Schema>) {
        let converts: bool = target.needs_conversion();
        let draft_4_to_7: bool = is_draft_4_to_7(target);
        let mut body: JsonSchema = body;
        let mut built: Vec<Option<(JsonSchema, Scope)>> = self
            .resources
            .iter_mut()
            .map(|resource| resource.built.take())
            .collect();
        if let Some(root) = self.root_resource {
            built[root] = Some((body.clone(), self.document.clone()));
        }

        let depth: usize = resource_uri::placeholder_depth(
            self.resources.iter().map(|resource| resource.id.as_str()),
            self.resources.len() * 5,
        );
        let bases: Placed = resource_uri::placeholder_bases(depth);
        let root_uri: Option<Placed> = match self.root_resource {
            Some(root) => resource_uri::place(&bases, &self.resources[root].id).ok(),
            None => Some(bases.clone()),
        };
        let mut document: Scope = std::mem::take(&mut self.document);
        self.merge_identical_resources(&mut built, &mut body, &mut document, root_uri.as_ref());

        let mut targets: Vec<BTreeSet<usize>> = built
            .iter_mut()
            .map(|entry| match entry {
                Some((body, scope)) => resource_refs(body, scope),
                None => BTreeSet::new(),
            })
            .collect();
        let document_targets: BTreeSet<usize> = resource_refs(&mut body, &mut document);
        if let Some(root) = self.root_resource {
            targets[root].clone_from(&document_targets);
        }

        let (nodes, references): (Vec<Node>, BTreeMap<(usize, usize), NodeRef>) =
            self.layout(&targets, &document_targets, root_uri);
        errors.extend(self.resource_errors(&nodes, &bases));

        let mut finished: Vec<Option<JsonSchema>> = vec![None; nodes.len()];
        for node_index in (1..nodes.len()).rev() {
            let Some(resource) = nodes[node_index].resource else {
                unreachable!("only the document root has no resource");
            };
            let is_last_copy: bool = !nodes[1..node_index]
                .iter()
                .any(|node| node.resource == Some(resource));
            let (mut node_body, mut scope): (JsonSchema, Scope) = if is_last_copy {
                built[resource].take()
            } else {
                built[resource].clone()
            }
            .unwrap_or_else(|| unreachable!("every embedded resource was built"));
            let resolve = |reference: &str| -> Option<String> {
                let target: usize = parse_resource_ref(reference)?;
                match references.get(&(node_index, target))? {
                    NodeRef::Uri(uri) => Some(uri.clone()),
                    NodeRef::RootDefinition(_) => {
                        unreachable!("only the document root refers by `$defs` entry")
                    }
                }
            };
            scope.rewrite_refs(&mut node_body, &resolve);
            for (child_index, child) in nodes.iter().enumerate() {
                if child.parent == Some(node_index) {
                    let finished_child: Option<JsonSchema> = finished[child_index].take();
                    self.push_resource_definition(&mut scope, child, finished_child);
                }
            }
            finished[node_index] =
                Some(scope.into_root_schema(node_body, converts, draft_4_to_7, errors));
        }

        let mut root_definitions: BTreeMap<usize, usize> = BTreeMap::new();
        for (child_index, child) in nodes.iter().enumerate() {
            if child.parent == Some(0) {
                root_definitions.insert(child_index, document.definitions.len());
                let finished_child: Option<JsonSchema> = finished[child_index].take();
                self.push_resource_definition(&mut document, child, finished_child);
            }
        }
        let resolve = |reference: &str| -> Option<String> {
            let target: usize = parse_resource_ref(reference)?;
            match references.get(&(0, target))? {
                NodeRef::Uri(uri) => Some(uri.clone()),
                NodeRef::RootDefinition(node) => Some(provisional_ref(root_definitions[node])),
            }
        };
        document.rewrite_refs(&mut body, &resolve);
        document.finish(body, path, aliases, existing, errors)
    }

    /// Merges each resource into an earlier one (the document root first) whose `$id` resolves
    /// to the same URI and whose schema is identical, rewriting the refs to it. Repeats until
    /// nothing merges, since a merge can make two referring resources identical.
    fn merge_identical_resources(
        &self,
        built: &mut [Option<(JsonSchema, Scope)>],
        body: &mut JsonSchema,
        document: &mut Scope,
        root_uri: Option<&Placed>,
    ) {
        let Some(root_uri) = root_uri else {
            return;
        };
        let uris: Vec<Option<Placed>> = self
            .resources
            .iter()
            .map(|resource| resource_uri::place(root_uri, &resource.id).ok())
            .collect();
        let identical = |a: &(JsonSchema, Scope), b: &(JsonSchema, Scope)| -> bool {
            let entries = |scope: &Scope| -> Vec<(String, Option<Schema>)> {
                scope
                    .definitions
                    .iter()
                    .map(|definition| (definition.name.clone(), definition.body.clone()))
                    .collect()
            };
            a.0 == b.0 && entries(&a.1) == entries(&b.1)
        };
        loop {
            let mut order: Vec<usize> = (0..self.resources.len()).collect();
            if let Some(root) = self.root_resource {
                order.retain(|&index| index != root);
                order.insert(0, root);
            }
            let merge: Option<(usize, usize)> = order.iter().enumerate().find_map(|(i, &kept)| {
                order[i + 1..].iter().find_map(|&duplicate| {
                    let same_uri: bool = uris[kept].is_some() && uris[kept] == uris[duplicate];
                    let is_identical: bool = match (&built[kept], &built[duplicate]) {
                        (Some(a), Some(b)) => identical(a, b),
                        _ => false,
                    };
                    (same_uri && is_identical).then_some((duplicate, kept))
                })
            });
            let Some((duplicate, kept)) = merge else {
                return;
            };
            built[duplicate] = None;
            let resolve = |reference: &str| -> Option<String> {
                (parse_resource_ref(reference)? == duplicate).then(|| resource_ref(kept))
            };
            for (entry_body, scope) in built.iter_mut().flatten() {
                scope.rewrite_refs(entry_body, &resolve);
            }
            document.rewrite_refs(body, &resolve);
        }
    }

    /// An [`ReverseCodeGenError::InvalidResourceId`] per resource whose `$id` is not a URI
    /// reference, then a [`ReverseCodeGenError::DuplicateResourceId`] per resource with a copy
    /// at the URI of an earlier resource's copy (identical ones were merged).
    fn resource_errors(&self, nodes: &[Node], bases: &Placed) -> Vec<ReverseCodeGenError> {
        let mut errors: Vec<ReverseCodeGenError> = Vec::new();
        for resource in &self.resources {
            if let Err(reason) = resource_uri::place(bases, &resource.id) {
                errors.push(ReverseCodeGenError::InvalidResourceId {
                    schema_id: resource.schema_id.clone(),
                    id: resource.id.clone(),
                    reason,
                });
            }
        }
        let mut reported: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (index, node) in nodes.iter().enumerate() {
            let (Some(resource), Some(uri)) = (node.resource, node.uri.as_ref()) else {
                continue;
            };
            let first: Option<usize> = nodes[..index].iter().find_map(|earlier| {
                let earlier_resource: usize = earlier.resource?;
                (earlier_resource != resource && earlier.uri.as_ref() == Some(uri))
                    .then_some(earlier_resource)
            });
            if let Some(first) = first
                && reported.insert((first, resource))
            {
                errors.push(ReverseCodeGenError::DuplicateResourceId {
                    first: self.resources[first].schema_id.clone(),
                    first_id: self.resources[first].id.clone(),
                    second: self.resources[resource].schema_id.clone(),
                    second_id: self.resources[resource].id.clone(),
                });
            }
        }
        errors
    }

    /// Places every resource the document reaches, and decides each `$ref` from a node to a
    /// resource. Node 0 is the document root.
    ///
    /// Nodes are visited breadth-first from the root. A `$ref` from node `n` to resource `t`
    /// goes to the first existing copy of `t` that some reference reaches from `n`'s base;
    /// else to a new copy in the root `$defs` if one is reachable from `n`; else to a new copy
    /// in `n`'s own `$defs` (its `$id` as written then resolves against `n`).
    ///
    /// This terminates: a new copy is made only when every existing copy of `t` depends on more
    /// of the document base than `n` does, and the new copy depends on no more than `n`, so each
    /// resource gets at most one copy per way of depending on the base (none, scheme, scheme
    /// and authority, directory, file).
    fn layout(
        &self,
        targets: &[BTreeSet<usize>],
        document_targets: &BTreeSet<usize>,
        root_uri: Option<Placed>,
    ) -> (Vec<Node>, BTreeMap<(usize, usize), NodeRef>) {
        let mut nodes: Vec<Node> = vec![Node {
            resource: self.root_resource,
            parent: None,
            uri: root_uri,
        }];
        let mut references: BTreeMap<(usize, usize), NodeRef> = BTreeMap::new();
        let mut queue: VecDeque<usize> = VecDeque::from([0]);
        while let Some(from) = queue.pop_front() {
            let from_targets: &BTreeSet<usize> = match nodes[from].resource {
                Some(resource) if from != 0 => &targets[resource],
                _ => document_targets,
            };
            for &target in from_targets {
                if nodes[from].resource == Some(target) {
                    continue;
                }
                let existing: Option<NodeRef> = nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, node)| node.resource == Some(target))
                    .find_map(|(to, _)| self.node_ref(&nodes, from, to));
                let node_ref: NodeRef = if let Some(node_ref) = existing {
                    node_ref
                } else {
                    let has_root_copy: bool = nodes
                        .iter()
                        .any(|node| node.resource == Some(target) && node.parent == Some(0));
                    let mut node_ref: Option<NodeRef> = None;
                    for parent in [0, from] {
                        if parent == 0 && has_root_copy {
                            continue;
                        }
                        nodes.push(Node {
                            resource: Some(target),
                            parent: Some(parent),
                            uri: nodes[parent].uri.as_ref().and_then(|uri| {
                                resource_uri::place(uri, &self.resources[target].id).ok()
                            }),
                        });
                        let to: usize = nodes.len() - 1;
                        node_ref = self.node_ref(&nodes, from, to);
                        if node_ref.is_some() {
                            queue.push_back(to);
                            break;
                        }
                        nodes.pop();
                    }
                    node_ref.unwrap_or_else(|| {
                        unreachable!("a copy in the referrer's own `$defs` resolves from it")
                    })
                };
                references.insert((from, target), node_ref);
            }
        }
        (nodes, references)
    }

    /// The reference from node `from` to node `to`, if one resolves from `from`'s base.
    fn node_ref(&self, nodes: &[Node], from: usize, to: usize) -> Option<NodeRef> {
        if from == 0 && nodes[to].parent == Some(0) {
            return Some(NodeRef::RootDefinition(to));
        }
        let id: &str = match nodes[to].resource {
            Some(resource) => &self.resources[resource].id,
            None => {
                unreachable!("only the document root has no resource, and nothing refers to it")
            }
        };
        match (&nodes[from].uri, &nodes[to].uri) {
            (Some(from_uri), Some(to_uri)) => {
                resource_uri::reference(from_uri, to_uri, id).map(NodeRef::Uri)
            }
            _ => Some(NodeRef::Uri(id.to_string())),
        }
    }

    /// Adds the finished copy `body` of `node`'s resource to `scope`'s `$defs`.
    fn push_resource_definition(&self, scope: &mut Scope, node: &Node, body: Option<JsonSchema>) {
        let Some(resource) = node.resource.map(|index| &self.resources[index]) else {
            unreachable!("only the document root has no resource");
        };
        let index: usize = scope.push_type_definition(&resource.schema_id, &resource.name);
        scope.definitions[index].body = body.map(Schema::from);
    }

    fn push_resource(&mut self, schema_id: &str, name: &str, id: &str) -> usize {
        let index: usize = self.resources.len();
        self.resources.push(Resource {
            schema_id: schema_id.to_string(),
            name: name.to_string(),
            id: id.to_string(),
            built: None,
        });
        self.resource_indices.insert(schema_id.to_string(), index);
        index
    }

    /// Embeds a standalone schema as a subschema: the entries of its `$defs` and of its
    /// draft-04–07 `definitions` (at any depth) become entries of the current resource's
    /// definitions, its `$ref`s to them are rewritten, and its `$schema` is dropped (`$schema`
    /// must not appear in a subschema that is not a resource root).
    ///
    /// A `$ref` is matched to a hoisted entry by its JSON Pointer (`#/$defs/Outer/$defs/Inner`,
    /// `#/definitions/Inner`). A `#/$defs/Inner` with no top-level `Inner` in `$defs` resolves
    /// to the one nested `Inner` when exactly one exists (a top-level `definitions` entry is not
    /// nested). Inlining an equal standalone schema again reuses its entries.
    ///
    /// `$dynamicRef` (2020-12) and `$recursiveRef` (2019-09) are rewritten exactly like `$ref`,
    /// since they first resolve like it: here "`$ref`" means all three. `$recursiveRef` is a
    /// reference only on a 2019-09 target; elsewhere it is an unknown keyword, kept as written.
    /// Their anchors (`$dynamicAnchor`, `$recursiveAnchor`) are keywords of the schema that
    /// declares them and move with it, and a plain-name `$dynamicRef` (`#node`) stays as written,
    /// resolving to the anchor in the same resource. A `$recursiveRef: "#"` to the body becomes a
    /// pointer to its definition (`#/$defs/Inlined`), the one way to name it there. 2019-09
    /// defines `$recursiveRef` only for `"#"`, and the body is no resource root, so a rewritten
    /// one is written as the `$ref` it acts as in the standalone schema: when its initial target
    /// lacks `"$recursiveAnchor": true`, when the root lacks it, and when it names the root
    /// (`"#"`); beside a `$ref` already there, as an `{"$ref": ..}` appended to its schema's
    /// `allOf`. A target that depends on the root's `$recursiveAnchor` otherwise (a ref to
    /// another schema with the anchor, a nested resource's dynamic `$recursiveRef`, a ref out of
    /// the document) is a [`ReverseCodeGenError::UnrepresentableKeyword`] when the document is
    /// finished.
    ///
    /// A moved schema (the body or a hoisted entry, outside nested resources) lands inside
    /// another resource, where its `$dynamicAnchor` stays dynamic, so a schema that `$ref`s it
    /// can still extend it. When the document is finished (2020-12 and `OpenAPI` 3.1), a moved
    /// `$dynamicAnchor` that would **capture** a reference is written as an `$anchor` of its name
    /// (dropped beside an `$anchor` or fragment `$id` of that name, and kept on an `allOf`
    /// wrapper beside an anchor of another name): a `$dynamicRef` of another resource whose
    /// initial target is a `$dynamicAnchor` of that name and whose dynamic scope the landing
    /// resource can be in, or, conservatively, a reference outside the document. Only a
    /// captured anchor loses outward extension. When the standalone needs it dynamic itself
    /// (one of its nested resources resolves a `$dynamicRef` through it, or it refers outside
    /// the document), that is a [`ReverseCodeGenError::DynamicAnchorClash`].
    ///
    /// Any other same-document JSON Pointer `$ref` (`#`, `""`, `#/properties/a`, also inside a
    /// hoisted entry) points into the standalone schema's own body, which has no fixed place in
    /// the document once inlined. Then the body itself becomes a definition too (preferred key
    /// `Inlined`), those refs are rewritten to point into it, and the subschema returned is a
    /// `$ref` to it. A ref into `$defs` or `definitions` that names no hoisted entry is left as
    /// written. A `#[serde(flatten)]` field or an internally tagged newtype reads that `$ref` as
    /// the body, so the body merges as it would in place. A `$ref` the generator wrote (to a named
    /// type, to a resource, or from a resource to itself) passes through unchanged.
    ///
    /// A schema with `$id` is its own resource and is embedded whole, `$schema`, `$defs` and
    /// `definitions` included. So is an entry with `$id`, and no `$ref` inside a resource is
    /// rewritten, since it resolves against that resource. A fragment-only `$id` (`#a`) is an
    /// anchor, not a resource: the schema or entry holding it is treated like one without `$id`.
    ///
    /// An identifier names exactly one schema, so a body that declares one outside its
    /// definitions (an `$id`, `$anchor`, `$dynamicAnchor` or `$recursiveAnchor`, at any depth,
    /// nested resources included) is never written in place either: it becomes a definition
    /// and the subschema is a `$ref` to it, so every use of an equal schema shares the one
    /// declaration. A hoisted entry or body that declares an identifier and equals another
    /// definition is merged into it whatever their names. Two different schemas that declare
    /// the same anchor in one resource are a [`ReverseCodeGenError::DuplicateAnchor`] when the
    /// document is finished; an anchor is never renamed, since a `$ref` from outside the
    /// document may name it.
    ///
    /// In a dialect that ignores the siblings of `$ref` (draft 4, 6 and 7), an `$id` (draft-04
    /// `id`) beside a `$ref` is ignored too: it starts no resource and declares no anchor. It is
    /// dropped before inlining, at any depth, so that schema is inlined like one without `$id`
    /// and its `$ref` keeps resolving where it did. The dialect is the one around the `$id`:
    /// the standalone root's own `$schema`, or that of the nearest enclosing embedded resource
    /// (a `$schema` beside an identifier that opens one), else the target's; under a `$schema`
    /// this crate does not know, nothing is dropped.
    ///
    /// A schema that is not a resource and whose `$schema` names a draft this crate knows is
    /// read in that draft, not the target's: it is rewritten into the 2020-12 schema that
    /// reads as its draft does (an array `items` becomes `prefixItems`, a keyword its draft
    /// does not define is dropped, a dropped subschema a ref names moves into `$defs`), and its
    /// refs follow what moved. A ref to a dropped location that holds no schema is a
    /// [`ReverseCodeGenError::UnrepresentableKeyword`] when the document is finished. Without
    /// `$schema`, or under one this crate does not know, the schema is read in the target's
    /// draft.
    pub fn inline_subschema(&mut self, mut schema: JsonSchema) -> JsonSchema {
        drop_ids_beside_refs(&mut schema, self.settings.target().spec_version());
        let errors: Vec<ReverseCodeGenError> =
            upgrade::read_in_own_draft(&mut schema, self.settings.target());
        self.report_errors(errors);
        let target: Option<SpecVersion> = self.settings.target().spec_version();
        if target == Some(SpecVersion::Draft201909)
            && schema.extensions.get("$recursiveAnchor") == Some(&serde_json::Value::Bool(true))
            && !resource_uri::is_resource(&schema)
            && !self
                .current_scope()
                .inlined
                .iter()
                .any(|previous: &InlinedSchema| previous.standalone == schema)
        {
            let errors: Vec<ReverseCodeGenError> = recursive_anchor_errors(&schema);
            self.report_errors(errors);
        }
        let (inlined, kept, moved): (JsonSchema, Vec<String>, Vec<usize>) =
            self.current_scope().inline_subschema(schema, target);
        if !kept.is_empty() && target == Some(SpecVersion::Draft202012) {
            let region: usize = self.inlined_regions;
            self.inlined_regions += 1;
            let scope: &mut Scope = self.current_scope();
            for index in moved {
                scope.regions.entry(index).or_default().insert(region);
            }
            let (in_document, resource): (bool, Option<usize>) = match self.resource_scopes.last() {
                None => (true, self.root_resource),
                Some(scope) => (
                    false,
                    scope
                        .resource
                        .as_ref()
                        .and_then(|schema_id| self.resource_indices.get(schema_id).copied()),
                ),
            };
            let id: Option<String> = resource.map(|index| self.resources[index].id.clone());
            self.kept_dynamic_anchors.extend(dynamic_anchors::claims(
                &kept,
                in_document,
                id.as_deref(),
                region,
            ));
        }
        inlined
    }

    /// The schema a `$ref` (a `$dynamicRef` or `$recursiveRef` when `dynamic`) of the generator's
    /// model names in a definition of the current resource whose body is built: the definition's
    /// index and the JSON Pointer of the schema in its body (`""` for the whole body).
    ///
    /// It reads a provisional ref to a definition, with or without a pointer after it, and a
    /// plain-name fragment (`#a`) that a schema of a definition declares, outside any resource of
    /// its own: as `$anchor`, as the fragment of a `$id` on draft 4-7 (draft-04 `id`), and, when
    /// `dynamic`, as `$dynamicAnchor`. `None` for any other ref.
    pub(super) fn ref_target(&self, reference: &str, dynamic: bool) -> Option<(usize, String)> {
        let scope: &Scope = self.resource_scopes.last().unwrap_or(&self.document);
        if let Some((index, rest)) = parse_provisional_ref(reference) {
            let pointer: String = fragment_to_pointer(rest)?.into_owned();
            let body: &Schema = scope.definitions.get(index)?.body.as_ref()?;
            let value: serde_json::Value = serde_json::to_value(body).ok()?;
            value.pointer(&pointer)?;
            return Some((index, pointer));
        }
        let name: std::borrow::Cow<'_, str> = reference
            .strip_prefix('#')
            .and_then(fragment_to_pointer)
            .filter(|name| !name.is_empty() && !name.starts_with('/'))?;
        let target: Option<SpecVersion> = self.settings.target().spec_version();
        scope
            .definitions
            .iter()
            .enumerate()
            .find_map(|(index, definition)| {
                let value: serde_json::Value =
                    serde_json::to_value(definition.body.as_ref()?).ok()?;
                anchored_pointer(&value, &name, dynamic, target).map(|pointer| (index, pointer))
            })
    }

    /// A copy of the schema at `pointer` in the body of the definition at `index` in the current
    /// resource.
    pub(super) fn definition_subschema(
        &self,
        index: usize,
        pointer: &str,
    ) -> Option<serde_json::Value> {
        let scope: &Scope = self.resource_scopes.last().unwrap_or(&self.document);
        let body: &Schema = scope.definitions.get(index)?.body.as_ref()?;
        serde_json::to_value(body).ok()?.pointer(pointer).cloned()
    }

    /// The preferred `$defs` key of definition `index` in the current resource.
    pub(super) fn definition_name(&self, index: usize) -> Option<&str> {
        let scope: &Scope = self.resource_scopes.last().unwrap_or(&self.document);
        scope
            .definitions
            .get(index)
            .map(|definition| definition.name.as_str())
    }

    /// The index of the twin of what `key` names in the current resource: the definition a
    /// `#[serde(flatten)]` position refers to instead, since the schema there sees keys the
    /// flattened field never does (the parent's own). Its preferred key is the definition's with
    /// `Flattened` appended. One twin is made per definition, pointer and key set, so equal
    /// positions share it and a cycle of refs terminates. A `key` that names a twin names that
    /// twin's origin instead, leaving out the keys of both. A new twin has no body yet, and is
    /// returned with what it copies; the caller sets it with
    /// [`SchemaGenerator::set_definition_body`].
    pub(super) fn flattened_twin(&mut self, key: TwinKey) -> (usize, Option<TwinKey>) {
        let scope: &mut Scope = self.current_scope();
        let (index, pointer, mut keys): TwinKey = key;
        let key: TwinKey = match scope.twin_origins.get(&index) {
            Some((origin, origin_pointer, origin_keys)) => {
                keys.extend(origin_keys);
                (*origin, format!("{origin_pointer}{pointer}"), keys)
            }
            None => (index, pointer, keys),
        };
        if let Some(&twin) = scope.flattened_twins.get(&key) {
            return (twin, None);
        }
        let twin: usize = scope.definitions.len();
        let name: String = format!("{}{FLATTENED_TWIN_SUFFIX}", scope.definitions[key.0].name);
        scope.definitions.push(Definition {
            identity: DefinitionIdentity::Twin(twin),
            name,
            body: None,
            declares_identifier: false,
        });
        scope.twin_origins.insert(twin, key.clone());
        scope.flattened_twins.insert(key.clone(), twin);
        (twin, Some(key))
    }

    /// For a provisional ref to a schema resource (a derived type with `$id`), the index of a
    /// definition of the current resource that copies the resource's body, so a flattened
    /// position can read it and point at its twin ([`SchemaGenerator::flattened_twin`]) like any
    /// other definition; `None` for any other ref.
    ///
    /// The copy drops the `$id` (and `$schema`), so it is no resource and declares nothing a
    /// second time; it is named after the resource and made once per resource and scope. Its
    /// refs are rewritten to resolve from the current resource as they did inside the resource:
    /// a ref to the resource itself names the resource, a ref to another resource stays (or
    /// becomes `#` for the current one), and a ref to a definition of the resource's scope names
    /// a copy of that definition made the same way (a copy of a twin is a twin of the copy of its
    /// origin, so a later twin of it unions their keys). A copy nothing refers to in the end is
    /// dropped ([`drop_unreferenced_definitions`]).
    ///
    /// # Errors
    ///
    /// [`ReverseCodeGenError::UnflattenableReference`] when no copy resolves the same: the
    /// resource is still being built (a ref back to a type whose body is under way), or a copied
    /// schema declares an identifier, holds a dynamic reference, or holds a ref that resolves
    /// against the resource's base URI (an anchor, a JSON Pointer or URI written by hand).
    pub(super) fn resource_view(
        &mut self,
        reference: &str,
    ) -> Option<Result<usize, ReverseCodeGenError>> {
        let resource: Option<usize> = if reference == SELF_RESOURCE_REF {
            self.current_resource().or(self.root_resource)
        } else {
            Some(parse_resource_ref(reference)?)
        };
        let error = |generator: &Self| ReverseCodeGenError::UnflattenableReference {
            keyword: "$ref".to_string(),
            reference: resource
                .and_then(|index| generator.resources.get(index))
                .map_or_else(|| reference.to_string(), |resource| resource.id.clone()),
        };
        let Some(resource) = resource else {
            return Some(Err(error(self)));
        };
        Some(
            self.transplant(Transplanted::Resource(resource))
                .ok_or_else(|| error(self)),
        )
    }

    /// The index into [`SchemaGenerator::resources`] of the resource being built, if any.
    fn current_resource(&self) -> Option<usize> {
        let schema_id: &str = self.resource_scopes.last()?.resource.as_deref()?;
        self.resource_indices.get(schema_id).copied()
    }

    /// See [`SchemaGenerator::resource_view`]: the copy of `origin` in the current resource,
    /// `None` when it cannot be copied.
    fn transplant(&mut self, origin: Transplanted) -> Option<usize> {
        if let Some(&copy) = self.current_scope().transplanted.get(&origin) {
            return copy;
        }
        let resource: usize = match origin {
            Transplanted::Resource(resource) | Transplanted::Definition(resource, _) => resource,
        };
        let (_, scope): &(JsonSchema, Scope) = self.resources.get(resource)?.built.as_ref()?;
        let (name, body, twin_of): (String, Schema, Option<TwinKey>) = match origin {
            Transplanted::Resource(_) => {
                let (body, _) = self.resources[resource].built.as_ref()?;
                let mut body: JsonSchema = body.clone();
                body.id = None;
                body.schema = None;
                (
                    self.resources[resource].name.clone(),
                    Schema::from(body),
                    None,
                )
            }
            Transplanted::Definition(_, index) => {
                let definition: &Definition = scope.definitions.get(index)?;
                (
                    definition.name.clone(),
                    definition.body.clone()?,
                    scope.twin_origins.get(&index).cloned(),
                )
            }
        };
        let current: Option<usize> = self.current_resource();
        let target: Option<SpecVersion> = self.settings.target().spec_version();
        let copy: usize = self.current_scope().definitions.len();
        self.current_scope().definitions.push(Definition {
            identity: DefinitionIdentity::Twin(copy),
            name,
            body: None,
            declares_identifier: false,
        });
        self.current_scope().transplanted.insert(origin, Some(copy));
        let rewritten: Option<Schema> = self.transplanted_body(body, resource, current, target);
        let twin_of: Option<Option<TwinKey>> = twin_of.map(|(index, pointer, keys)| {
            self.transplant(Transplanted::Definition(resource, index))
                .map(|origin| (origin, pointer, keys))
        });
        let (Some(rewritten), None | Some(Some(_))) = (rewritten, &twin_of) else {
            self.current_scope().transplanted.insert(origin, None);
            return None;
        };
        let scope: &mut Scope = self.current_scope();
        if let Some(Some(key)) = twin_of {
            scope.twin_origins.insert(copy, key.clone());
            scope.flattened_twins.entry(key).or_insert(copy);
        }
        scope.definitions[copy].body = Some(rewritten);
        Some(copy)
    }

    /// `body`, copied out of resource `resource` (or its scope), with its refs rewritten to
    /// resolve from the current resource (`current`); see [`SchemaGenerator::resource_view`].
    fn transplanted_body(
        &mut self,
        mut body: Schema,
        resource: usize,
        current: Option<usize>,
        target: Option<SpecVersion>,
    ) -> Option<Schema> {
        let Some(object) = body.as_object_mut() else {
            return Some(body);
        };
        if declares_identifier(object, target) {
            return None;
        }
        let mut all: usize = 0;
        for_each_ref(object, false, &mut |_: &mut String| all += 1);
        let mut references: BTreeSet<String> = BTreeSet::new();
        let mut plain: usize = 0;
        for_each_ref_of(object, false, &["$ref"], &mut |reference: &mut String| {
            plain += 1;
            references.insert(reference.clone());
        });
        if plain != all {
            return None;
        }
        let mut rewritten: BTreeMap<String, String> = BTreeMap::new();
        for reference in references {
            let to: usize = if reference == SELF_RESOURCE_REF {
                resource
            } else if let Some(to) = parse_resource_ref(&reference) {
                to
            } else {
                let (index, rest): (usize, &str) = parse_provisional_ref(&reference)?;
                let copy: usize = self.transplant(Transplanted::Definition(resource, index))?;
                rewritten.insert(
                    reference.clone(),
                    format!("{}{rest}", provisional_ref(copy)),
                );
                continue;
            };
            let written: String = if Some(to) == current {
                SELF_RESOURCE_REF.to_string()
            } else {
                resource_ref(to)
            };
            rewritten.insert(reference, written);
        }
        for_each_ref_of(object, false, &["$ref"], &mut |reference: &mut String| {
            if let Some(written) = rewritten.get(reference.as_str()) {
                reference.clone_from(written);
            }
        });
        Some(body)
    }

    /// Records that a flattened position copied the body of the definition at `index` in the
    /// current resource in place of its ref, so the definition is not emitted when nothing else
    /// refers to it (see [`drop_unreferenced_definitions`]).
    pub(super) fn mark_flattened_copy(&mut self, index: usize) {
        self.current_scope().flattened_copies.insert(index);
    }

    /// Sets the body of the definition at `index` in the current resource.
    pub(super) fn set_definition_body(&mut self, index: usize, body: JsonSchema) {
        self.current_scope().definitions[index].body = Some(Schema::from(body));
    }

    fn current_scope(&mut self) -> &mut Scope {
        self.resource_scopes
            .last_mut()
            .unwrap_or(&mut self.document)
    }
}

impl Scope {
    /// Rewrites the provisional resource refs in `body` and in this scope's definitions.
    fn rewrite_refs(&mut self, body: &mut JsonSchema, resolve: &impl Fn(&str) -> Option<String>) {
        rewrite_refs(body, resolve);
        for definition in &mut self.definitions {
            if let Some(object) = definition.body.as_mut().and_then(Schema::as_object_mut) {
                rewrite_refs(object, resolve);
            }
        }
    }

    fn push_type_definition(&mut self, schema_id: &str, name: &str) -> usize {
        let index: usize = self.definitions.len();
        self.definitions.push(Definition {
            identity: DefinitionIdentity::Type(schema_id.to_string()),
            name: name.to_string(),
            body: None,
            declares_identifier: false,
        });
        self.type_definitions.insert(schema_id.to_string(), index);
        index
    }

    /// A resource scope's body with its definitions in its own `$defs`. For a target that needs
    /// conversion a hand-written `definitions` entry is reserved too, since conversion moves
    /// the `$defs` into `definitions`.
    fn into_root_schema(
        self,
        body: JsonSchema,
        converts: bool,
        draft_4_to_7: bool,
        errors: &mut Vec<ReverseCodeGenError>,
    ) -> JsonSchema {
        let mut existing: ExistingDefinitions = BTreeMap::new();
        collect_existing(&mut existing, body.defs.as_ref(), true, DEFS_PATH);
        if converts {
            collect_existing(
                &mut existing,
                body.definitions.as_ref(),
                false,
                "/definitions",
            );
        }
        let (mut body, definitions): (JsonSchema, BTreeMap<String, Schema>) = self.finish(
            body,
            DEFS_PATH,
            if draft_4_to_7 {
                ModelAliases::HandWrittenAndGenerated
            } else {
                ModelAliases::None
            },
            &existing,
            errors,
        );
        if !definitions.is_empty() {
            let defs: &mut BTreeMap<String, Schema> = body.defs.get_or_insert_with(BTreeMap::new);
            debug_assert!(
                definitions.keys().all(|name| !defs.contains_key(name)),
                "a generated definition must not replace a hand-written one"
            );
            defs.extend(definitions);
        }
        body
    }

    /// See [`SchemaGenerator::into_root_schema`]. Returns `body` and the definitions, whose
    /// `$ref`s are written to resolve under the JSON Pointer `path`.
    ///
    /// `existing` holds the entries the hand-written `body` already puts where the definitions
    /// go. A definition whose name is taken by a mergeable entry and whose body equals it is
    /// that entry (it is not returned, and its refs resolve to the entry, wherever it lives);
    /// any other definition of a taken name gets a numeric suffix that no existing entry uses.
    /// Existing entries are never renamed. Which definitions merge is the greatest fixpoint:
    /// every candidate is assumed merged, the bodies are compared under that assumption, and the
    /// candidates that differ are dropped until none changes, so recursive and mutually
    /// recursive definitions merge too. A definition that is not merged and whose `$id` is the
    /// `$id` of a hand-written entry is a [`ReverseCodeGenError::DuplicateResourceId`], or on a
    /// draft 4-7 target, for a fragment-only `$id` (`#a`), a
    /// [`ReverseCodeGenError::DuplicateAnchor`].
    ///
    /// On a draft 4-7 target, whose conversion moves `$defs` into `definitions`, `aliases`
    /// rewrites the refs that the document resolves in the joined container so that the model
    /// resolves them too (see [`ModelAliases`]): in the body (outside nested resources) and in
    /// every emitted generated body (outside resources, so a body that is itself a resource
    /// keeps its own refs), and both sides of the merge comparison are read in that form. A
    /// final name never equals a hand-written entry's name in either container, so a ref that
    /// names a generated definition never targets a hand-written entry.
    ///
    /// A hand-written entry that holds one of the generator's provisional `$ref`s (it was built
    /// from [`SchemaGenerator::inline_subschema`] output) never equals a resolved body, so it
    /// never merges: the definition is suffixed.
    fn finish(
        self,
        mut body: JsonSchema,
        path: &str,
        aliases: ModelAliases,
        existing: &ExistingDefinitions,
        errors: &mut Vec<ReverseCodeGenError>,
    ) -> (JsonSchema, BTreeMap<String, Schema>) {
        let hand_written: HandWrittenContainers = HandWrittenContainers::of(&body, aliases);
        let mut definitions: Vec<Definition> = self.definitions;
        drop_unreferenced_definitions(&mut definitions, &self.flattened_copies, &mut body);
        let mut canonical: Vec<usize> = (0..definitions.len()).collect();
        merge_equal_hoisted_definitions(&mut definitions, &mut canonical, &mut body);
        let marks: BTreeMap<usize, BTreeSet<usize>> =
            dynamic_anchors::region_marks(&self.regions, &canonical);

        let mut merged: BTreeSet<usize> = (0..definitions.len())
            .filter(|&index| {
                canonical[index] == index
                    && definitions[index].body.is_some()
                    && existing
                        .get(&definitions[index].name)
                        .is_some_and(|entry| entry.mergeable)
            })
            .collect();
        let mut final_names: Vec<Option<String>>;
        let mut targets: Vec<Option<String>>;
        loop {
            final_names = assign_final_names(&definitions, &canonical, existing, &merged);
            targets = ref_targets(&definitions, &final_names, &merged, existing, path);
            let resolve = |reference: &str| -> Option<String> {
                let (index, rest): (usize, &str) = parse_provisional_ref(reference)?;
                Some(format!("{}{rest}", targets[index].as_deref()?))
            };
            let alias = alias_resolver(aliases, &final_names, &merged, &hand_written);
            let dropped: Vec<usize> = merged
                .iter()
                .copied()
                .filter(|&index| {
                    let Some(entry) = existing.get(&definitions[index].name) else {
                        return true;
                    };
                    let Some(mut resolved) = definitions[index].body.clone() else {
                        return true;
                    };
                    if let Some(object) = resolved.as_object_mut() {
                        rewrite_refs(object, &resolve);
                        if aliases != ModelAliases::None {
                            rewrite_refs_outside_resources(object, &alias);
                        }
                    }
                    let entry_value: std::borrow::Cow<'_, serde_json::Value> =
                        if aliases == ModelAliases::None {
                            std::borrow::Cow::Borrowed(&entry.value)
                        } else {
                            entry.normalized_value(&alias)
                        };
                    serde_json::to_value(&resolved).ok().as_ref() != Some(entry_value.as_ref())
                })
                .collect();
            if dropped.is_empty() {
                break;
            }
            for index in dropped {
                merged.remove(&index);
            }
        }
        report_duplicate_ids(&definitions, &canonical, &merged, existing, errors);
        let alias = alias_resolver(aliases, &final_names, &merged, &hand_written);
        let resolve = |reference: &str| -> Option<String> {
            let (index, rest): (usize, &str) = parse_provisional_ref(reference)?;
            Some(format!("{}{rest}", targets[index].as_deref()?))
        };

        rewrite_refs(&mut body, &resolve);
        if aliases != ModelAliases::None {
            rewrite_refs_outside_nested_resources(&mut body, &alias);
        }
        let mut defs: BTreeMap<String, Schema> = BTreeMap::new();
        for (index, definition) in definitions.into_iter().enumerate() {
            if merged.contains(&index) {
                continue;
            }
            if let (Some(name), Some(mut definition_body)) =
                (final_names[index].clone(), definition.body)
            {
                if let Some(object) = definition_body.as_object_mut() {
                    rewrite_refs(object, &resolve);
                    // A body that is itself a resource keeps its refs: they resolve against it.
                    if aliases != ModelAliases::None {
                        rewrite_refs_outside_resources(object, &alias);
                    }
                    if let Some(regions) = marks.get(&index) {
                        dynamic_anchors::mark(object, regions);
                    }
                }
                defs.insert(name, definition_body);
            }
        }
        (body, defs)
    }

    /// Registers the entries `inline_subschema` hoisted as definitions, and returns where refs
    /// to each go (keyed by `#` and its JSON Pointer) and each one's index.
    fn register_hoisted(
        &mut self,
        hoisted: &[HoistedDefinition],
    ) -> (BTreeMap<String, String>, Vec<usize>) {
        let mut by_pointer: BTreeMap<String, String> = BTreeMap::new();
        let mut nested_by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut indices: Vec<usize> = Vec::with_capacity(hoisted.len());
        for definition in hoisted {
            let index: usize = self.definitions.len();
            self.definitions.push(Definition {
                identity: DefinitionIdentity::Hoisted(index),
                name: definition.key.clone(),
                body: None,
                declares_identifier: false,
            });
            indices.push(index);
            by_pointer.insert(definition.pointer.clone(), provisional_ref(index));
            let top_level: bool = ["#/$defs/", "#/definitions/"].iter().any(|prefix: &&str| {
                definition
                    .pointer
                    .strip_prefix(prefix)
                    .is_some_and(|token| !token.contains('/'))
            });
            if !top_level {
                nested_by_key
                    .entry(definition.key.clone())
                    .or_default()
                    .push(definition.pointer.clone());
            }
        }
        for (key, pointers) in nested_by_key {
            let top_level: String = format!("#/$defs/{}", escape_pointer_token(&key));
            if let [pointer] = pointers.as_slice()
                && !by_pointer.contains_key(&top_level)
            {
                let target: String = by_pointer[pointer].clone();
                by_pointer.insert(top_level, target);
            }
        }
        (by_pointer, indices)
    }

    /// See [`SchemaGenerator::inline_subschema`].
    ///
    /// Also returns the name of each `$dynamicAnchor` it moves into the resource and, when there
    /// is one, the definitions it moves there (see [`dynamic_anchors`]). Then the body is always
    /// a definition, so [`dynamic_anchors::settle`] can tell where the standalone is entered.
    fn inline_subschema(
        &mut self,
        mut schema: JsonSchema,
        target: Option<SpecVersion>,
    ) -> (JsonSchema, Vec<String>, Vec<usize>) {
        if resource_uri::is_resource(&schema) {
            return (schema, Vec::new(), Vec::new());
        }
        let has_definitions: bool = [schema.defs.as_ref(), schema.definitions.as_ref()]
            .into_iter()
            .flatten()
            .any(|entries: &BTreeMap<String, Schema>| !entries.is_empty());
        // Without definitions, read-only walks decide whether the schema is written in place as
        // is; with them, the rewrite below finds the refs into the body itself.
        let keywords: &[&str] = inlined_reference_keywords(target);
        if !has_definitions
            && !refers_to_own_body(&mut schema, keywords)
            && !declares_identifier(&mut schema, target)
        {
            schema.schema = None;
            return (schema, Vec::new(), Vec::new());
        }
        if let Some(previous) = self
            .inlined
            .iter()
            .find(|previous| previous.standalone == schema)
        {
            return (previous.inlined.clone(), Vec::new(), Vec::new());
        }

        let standalone: JsonSchema = schema.clone();
        let mut kept: Vec<String> = Vec::new();
        let (mut flat, hoisted): (JsonSchema, Vec<HoistedDefinition>) = flatten_defs(schema);
        // An identifier names exactly one schema, so a body that declares one (an anchor, or a
        // nested resource) is never written in place: a second use would declare it twice.
        let body_declares_identifier: bool = declares_identifier(&mut flat, target);
        let (by_pointer, indices): (BTreeMap<String, String>, Vec<usize>) =
            self.register_hoisted(&hoisted);

        // A ref into the standalone schema's own body has no place to point to where the body
        // is written (it may be written at several places, or merged into another schema), so
        // the body becomes a definition of its own and the subschema is a ref to it. That
        // definition takes the next index, and is added once the rewrite has found such a ref.
        let body_index: usize = self.definitions.len();
        let body_ref: String = provisional_ref(body_index);
        let refers_to_body: std::cell::Cell<bool> = std::cell::Cell::new(false);

        // A ref is matched by the JSON Pointer its fragment holds (percent-decoded), and the
        // rest of it after the entry (or the body) is written back as a URI fragment.
        let resolve = |reference: &str| -> Option<String> {
            let pointer: std::borrow::Cow<'_, str> = same_document_pointer(reference)?;
            if let Some((target, rest)) = hoisted_entry(&by_pointer, &pointer) {
                return Some(format!("{target}{}", pointer_to_fragment(rest)));
            }
            if names_definition_container(&pointer) {
                return None;
            }
            refers_to_body.set(true);
            Some(format!("{body_ref}{}", pointer_to_fragment(&pointer)))
        };
        let document: std::cell::OnceCell<serde_json::Value> = std::cell::OnceCell::new();
        let rewrite = |schema: &mut JsonSchema| {
            rewrite_inlined_refs(schema, keywords, &standalone, &document, &resolve);
        };
        rewrite(&mut flat);
        for (definition, index) in hoisted.into_iter().zip(indices.iter().copied()) {
            let mut body: Schema = definition.body;
            if let Some(object) = body.as_object_mut() {
                rewrite(object);
                dynamic_anchors::moved_anchors(RefNode::Typed(object), target, &mut kept);
                self.definitions[index].declares_identifier = declares_identifier(object, target);
            }
            self.definitions[index].body = Some(body);
        }

        flat.schema = None;
        dynamic_anchors::moved_anchors(RefNode::Typed(&mut flat), target, &mut kept);
        let mut moved: Vec<usize> = Vec::new();
        if !kept.is_empty() {
            moved = indices;
            moved.push(body_index);
        }
        let inlined: JsonSchema =
            if refers_to_body.get() || body_declares_identifier || !kept.is_empty() {
                self.definitions.push(Definition {
                    identity: DefinitionIdentity::Hoisted(body_index),
                    name: INLINED_BODY_NAME.to_string(),
                    body: Some(flat.into()),
                    declares_identifier: body_declares_identifier,
                });
                ref_schema(body_ref)
            } else {
                flat
            };
        self.inlined.push(InlinedSchema {
            standalone,
            inlined: inlined.clone(),
        });
        kept.sort();
        kept.dedup();
        (inlined, kept, moved)
    }
}

/// Preferred `$defs` key of the body of a standalone schema that
/// [`SchemaGenerator::inline_subschema`] makes a definition, because refs inside it point into
/// the body itself.
const INLINED_BODY_NAME: &str = "Inlined";

/// Suffix of the preferred `$defs` key of a definition's opened twin (see
/// [`SchemaGenerator::flattened_twin`]).
const FLATTENED_TWIN_SUFFIX: &str = "Flattened";

/// The JSON Pointer a same-document `$ref` names (`""` and `#` the document root, `#/a/b` a
/// location in it), read from its percent-decoded fragment. `None` for a plain-name fragment
/// (`#a`), a ref with any other part, a fragment that does not decode, and the generator's own
/// refs (provisional definition and resource refs, and [`SELF_RESOURCE_REF`]).
fn same_document_pointer(reference: &str) -> Option<std::borrow::Cow<'_, str>> {
    if reference.starts_with(PROVISIONAL_REF_PREFIX) || reference.starts_with(RESOURCE_REF_PREFIX) {
        return None;
    }
    if reference.is_empty() {
        return Some(std::borrow::Cow::Borrowed(""));
    }
    let pointer: std::borrow::Cow<'_, str> = fragment_to_pointer(reference.strip_prefix('#')?)?;
    (pointer.is_empty() || pointer.starts_with('/')).then_some(pointer)
}

/// The provisional ref of the hoisted entry (`by_pointer`, keyed by `#` and the entry's JSON
/// Pointer) that holds `pointer`, the deepest one, and the rest of `pointer` below it.
fn hoisted_entry<'a, 'p>(
    by_pointer: &'a BTreeMap<String, String>,
    pointer: &'p str,
) -> Option<(&'a str, &'p str)> {
    by_pointer
        .iter()
        .filter_map(|(entry, target)| {
            let rest: &str = pointer.strip_prefix(entry.strip_prefix('#')?)?;
            (rest.is_empty() || rest.starts_with('/')).then_some((entry, target.as_str(), rest))
        })
        .max_by_key(|(entry, _, _)| entry.len())
        .map(|(_, target, rest)| (target, rest))
}

/// Whether `pointer` starts in the root's `$defs` or `definitions`: a ref there that names no
/// hoisted entry is left as written.
fn names_definition_container(pointer: &str) -> bool {
    pointer
        .split('/')
        .nth(1)
        .is_some_and(|token: &str| token == "$defs" || token == "definitions")
}

/// Whether `schema`, a standalone schema without definitions, holds (outside nested resources) a
/// same-document ref (one of `keywords`) into its own body: one that does not start in a
/// definitions container.
fn refers_to_own_body(schema: &mut JsonSchema, keywords: &[&str]) -> bool {
    let mut found: bool = false;
    for_each_ref_of(schema, true, keywords, &mut |reference: &mut String| {
        found = found
            || same_document_pointer(reference)
                .is_some_and(|pointer| !names_definition_container(&pointer));
    });
    found
}

/// Rewrites the refs (those of `keywords`) in `schema`, part of the inlined `standalone` (as
/// JSON in `document`, once read), outside nested resources, for which `resolve` returns a new
/// value.
///
/// A rewritten `$recursiveRef` no longer reads `#`, the one value 2019-09 defines it for, and
/// the inlined body is no resource root, so it is written as the `$ref` it acts as in the
/// standalone schema (see [`static_recursive_refs_as_refs`]) whenever the standalone fixes its
/// target: when its initial target lacks `"$recursiveAnchor": true` (it is static), when the
/// standalone's root lacks it (the dynamic scope holds no other resource of the standalone, so
/// the initial target is final), and when it names the root (`#`: the standalone is the
/// outermost resource with the anchor, so the root is final). The one other case, a ref to
/// another schema with the anchor under a root with it, is an error of
/// [`recursive_anchor_errors`] and is left as written.
fn rewrite_inlined_refs(
    schema: &mut JsonSchema,
    keywords: &[&str],
    standalone: &JsonSchema,
    document: &std::cell::OnceCell<serde_json::Value>,
    resolve: &impl Fn(&str) -> Option<String>,
) {
    if keywords.contains(&"$recursiveRef") {
        let is_static = |reference: &str| -> bool {
            if resolve(reference).is_none() {
                return false;
            }
            let Some(pointer) = same_document_pointer(reference) else {
                return false;
            };
            let document: &serde_json::Value = document.get_or_init(|| to_json(standalone));
            document
                .pointer(&pointer)
                .is_some_and(|target: &serde_json::Value| {
                    pointer.is_empty()
                        || !has_recursive_anchor(document)
                        || !has_recursive_anchor(target)
                })
        };
        static_recursive_refs_as_refs(schema, &is_static);
    }
    for_each_ref_of(schema, true, keywords, &mut |reference: &mut String| {
        if let Some(resolved) = resolve(reference) {
            *reference = resolved;
        }
    });
}

/// Writes each `$recursiveRef` in `schema` (outside nested resources) whose value `is_static`
/// holds for as a `$ref`. A schema holds one `$ref`, so beside an existing one it becomes an
/// `{"$ref": ..}` appended to the schema's `allOf` (created when absent; appended, so pointers
/// to the entries already there still hold). Both apply in place, so the schema checks the same
/// instances (2019-09 §8.2.4.2.1). A raw `allOf` that is not an array is no subschema list, so
/// a `$recursiveRef` beside it stays as written. Raw (extension) subschemas are found as
/// [`for_each_ref`] finds them.
fn static_recursive_refs_as_refs(schema: &mut JsonSchema, is_static: &impl Fn(&str) -> bool) {
    let dialect: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    let static_ref = |value: Option<&serde_json::Value>| -> bool {
        value
            .and_then(serde_json::Value::as_str)
            .is_some_and(is_static)
    };
    let mut stack: Vec<RefNode<'_>> = vec![RefNode::Typed(schema)];
    while let Some(node) = stack.pop() {
        match node {
            RefNode::Typed(current) => {
                if resource_uri::is_resource(current) {
                    continue;
                }
                if static_ref(current.extensions.get("$recursiveRef"))
                    && let Some(serde_json::Value::String(reference)) =
                        current.extensions.remove("$recursiveRef")
                {
                    if current.ref_.is_none() {
                        current.ref_ = Some(reference);
                    } else {
                        current
                            .all_of
                            .get_or_insert_with(Vec::new)
                            .push(Schema::Object(Box::new(JsonSchema {
                                ref_: Some(reference),
                                ..JsonSchema::default()
                            })));
                    }
                }
                let (subschemas, extensions) = current.subschemas_mut();
                for (keyword, value) in extensions {
                    push_raw_subschemas(dialect, keyword, value, &mut stack);
                }
                stack.extend(subschemas.into_iter().map(RefNode::Typed));
            }
            RefNode::Raw(value) => {
                let serde_json::Value::Object(object) = value else {
                    continue;
                };
                if object
                    .get("$id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(resource_uri::starts_resource)
                {
                    continue;
                }
                if static_ref(object.get("$recursiveRef")) {
                    recursive_ref_as_ref(object);
                }
                for (keyword, value) in object.iter_mut() {
                    push_raw_subschemas(dialect, keyword, value, &mut stack);
                }
            }
        }
    }
}

/// Writes the `$recursiveRef` of the raw schema `object` as a `$ref`, or beside an existing
/// `$ref` as an `{"$ref": ..}` appended to its `allOf` (created when absent), as
/// [`static_recursive_refs_as_refs`] does. An `allOf` that is not an array is no subschema
/// list, so the `$recursiveRef` beside it and a `$ref` stays as written.
fn recursive_ref_as_ref(object: &mut serde_json::Map<String, serde_json::Value>) {
    let all_of_is_list: bool = object.get("allOf").is_none_or(serde_json::Value::is_array);
    if object.contains_key("$ref") && !all_of_is_list {
        return;
    }
    let Some(reference) = object.remove("$recursiveRef") else {
        return;
    };
    if object.contains_key("$ref") {
        let all_of: &mut serde_json::Value = object
            .entry("allOf")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if let serde_json::Value::Array(entries) = all_of {
            entries.push(serde_json::json!({"$ref": reference}));
        }
    } else {
        object.insert("$ref".to_string(), reference);
    }
}

/// Whether `schema` (as JSON) has `"$recursiveAnchor": true`.
fn has_recursive_anchor(schema: &serde_json::Value) -> bool {
    schema.get("$recursiveAnchor") == Some(&serde_json::Value::Bool(true))
}

/// The errors for a standalone schema (`schema`, read in the 2020-12 model on a 2019-09 target)
/// whose `$recursiveRef` final targets depend on `"$recursiveAnchor": true` on its root, which
/// [`SchemaGenerator::inline_subschema`] cannot keep: the inlined body is no resource root, so
/// the anchor no longer ends the dynamic scope there (2019-09 §8.2.4.2.2). Without that anchor
/// there are none.
///
/// - A `$recursiveRef` outside nested resources whose initial target is another schema with
///   the anchor (or is not a schema of the standalone) is an
///   [`ReverseCodeGenError::UnrepresentableKeyword`] for `$recursiveRef` at its location: 2019-09
///   defines the keyword for `#` only, and implementations disagree on such a value. One that
///   names the root (`#`) or a schema without the anchor acts as a `$ref`, so the rewrite writes
///   it as one (see [`rewrite_inlined_refs`]).
/// - The root's anchor itself is an `UnrepresentableKeyword` for `$recursiveAnchor` at `""`
///   when something can reach the root through the dynamic scope from outside the standalone's
///   own resource: a `$recursiveRef` in a nested resource that is not static (its initial
///   target in that resource has the anchor, or is not one of its schemas), or a ref that leaves
///   the standalone: a generator resource ref, or one that, resolved against its resource's
///   base URI, names none of the standalone's own resources (its root or an embedded `$id`).
///
/// Schemas under unknown keywords count as the registry finds them
/// ([`push_unknown_json_schemas`]).
fn recursive_anchor_errors(schema: &JsonSchema) -> Vec<ReverseCodeGenError> {
    let document: serde_json::Value = to_json(schema);
    if !has_recursive_anchor(&document) {
        return Vec::new();
    }
    let unrepresentable = |keyword: &str, pointer: String| -> ReverseCodeGenError {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft201909,
            keyword: keyword.to_string(),
            pointer,
        }
    };
    let mut errors: Vec<ReverseCodeGenError> = Vec::new();
    let mut root_needed: bool = false;
    let model: Reading = Reading {
        dialect: Some(Dialect::for_spec_version(SpecVersion::Draft201909)),
        tables: anchors::Tables::for_model(Some(SpecVersion::Draft201909)),
    };
    let depth: usize = 1 + document.to_string().matches("..").count();
    let mut resources: Vec<Placed> = vec![resource_uri::placeholder_bases(depth)];
    let mut outgoing: Vec<Placed> = Vec::new();
    let root: JsonEntry<'_> = (&document, String::new(), model, None, resources[0].clone());
    let mut stack: Vec<JsonEntry<'_>> = vec![root];
    while let Some((value, pointer, parent, resource, base)) = stack.pop() {
        let serde_json::Value::Object(object) = value else {
            continue;
        };
        let top: bool = pointer.is_empty();
        let reading: Reading = if top {
            parent
        } else {
            Reading::of_raw(object, parent)
        };
        let id_keyword: &str = reading
            .dialect
            .map_or("$id", |dialect: Dialect| dialect.id_keyword());
        let id: Option<&str> = object
            .get(id_keyword)
            .and_then(serde_json::Value::as_str)
            .filter(|id: &&str| !top && resource_uri::starts_resource(id));
        let (resource, base): (Option<&serde_json::Value>, Placed) = match id {
            Some(id) => {
                if let Ok(placed) = resource_uri::place(&base, id) {
                    resources.push(placed.clone());
                    (Some(value), placed)
                } else {
                    root_needed = true;
                    (Some(value), base)
                }
            }
            None => (resource, base),
        };
        for keyword in REFERENCE_KEYWORDS {
            let Some(reference) = object.get(keyword).and_then(serde_json::Value::as_str) else {
                continue;
            };
            if reference.starts_with(RESOURCE_REF_PREFIX) {
                root_needed = true;
            } else if !(reference.is_empty() || reference.starts_with('#')) {
                match resource_uri::place(&base, reference) {
                    Ok(placed) => outgoing.push(placed),
                    Err(_) => root_needed = true,
                }
            }
        }
        if reading
            .dialect
            .is_some_and(|dialect: Dialect| dialect.keyword("$recursiveRef").is_some())
            && let Some(reference) = object
                .get("$recursiveRef")
                .and_then(serde_json::Value::as_str)
        {
            let named: Option<std::borrow::Cow<'_, str>> = same_document_pointer(reference);
            let bookended: bool = named
                .as_deref()
                .and_then(|named: &str| resource.unwrap_or(&document).pointer(named))
                .is_none_or(has_recursive_anchor);
            if resource.is_some() {
                root_needed = root_needed || bookended;
            } else if bookended && named.as_deref() != Some("") {
                errors.push(unrepresentable("$recursiveRef", pointer.clone()));
            }
        }
        for (keyword, child) in object {
            let at: (&str, Option<&serde_json::Value>, &Placed) = (&pointer, resource, &base);
            push_json_subschemas(reading, keyword, child, at, &mut stack);
        }
    }
    root_needed = root_needed
        || outgoing
            .iter()
            .any(|placed: &Placed| !resources.contains(placed));
    if root_needed {
        errors.insert(0, unrepresentable("$recursiveAnchor", String::new()));
    }
    errors
}

/// A schema [`recursive_anchor_errors`] visits: its JSON, its JSON Pointer, how it is read, the
/// nested resource it is in, and that resource's base URI under the placeholder bases.
type JsonEntry<'v> = (
    &'v serde_json::Value,
    String,
    Reading,
    Option<&'v serde_json::Value>,
    Placed,
);

/// Pushes the subschemas `keyword: child` holds in the schema at `pointer` (read as `reading`,
/// in `resource` with base URI `base`), per `reading`'s keyword tables, with their pointers.
/// The value of a keyword `reading`'s dialect does not define is walked as
/// [`push_unknown_json_schemas`] walks it.
fn push_json_subschemas<'v>(
    reading: Reading,
    keyword: &str,
    child: &'v serde_json::Value,
    (pointer, resource, base): (&str, Option<&'v serde_json::Value>, &Placed),
    stack: &mut Vec<JsonEntry<'v>>,
) {
    let at: String = format!("{pointer}/{}", escape_pointer_token(keyword));
    let Some(position) = reading.tables.position(keyword) else {
        if let Some(dialect) = reading
            .dialect
            .filter(|dialect: &Dialect| dialect.keyword(keyword).is_none())
        {
            push_unknown_json_schemas(dialect, reading, child, (at, resource, base), stack);
        }
        return;
    };
    match (position, child) {
        (
            SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
            serde_json::Value::Array(items),
        ) => {
            stack.extend(items.iter().enumerate().map(
                |(index, item): (usize, &serde_json::Value)| {
                    (
                        item,
                        format!("{at}/{index}"),
                        reading,
                        resource,
                        base.clone(),
                    )
                },
            ));
        }
        (SubschemaPosition::Map, serde_json::Value::Object(map)) => {
            stack.extend(
                map.iter()
                    .map(|(key, item): (&String, &serde_json::Value)| {
                        let at: String = format!("{at}/{}", escape_pointer_token(key));
                        (item, at, reading, resource, base.clone())
                    }),
            );
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, child) => {
            stack.push((child, at, reading, resource, base.clone()));
        }
        _ => {}
    }
}

/// Pushes the schemas in `child`, the value at `at` of a keyword `dialect` does not define, as
/// the registry finds them once a `$ref` walks into it: an object with a keyword of `dialect`
/// ([`is_schema_content`]) is a schema, read as `reading`; any other object, and any array, is
/// a container whose values are classified in turn. A `$ref` or `$id` there can then decide
/// the verdicts. Whether a `$ref` reaches the keyword is not checked: one that none reaches is
/// never evaluated, so its refs can only make the result an error, never a wrong document.
fn push_unknown_json_schemas<'v>(
    dialect: Dialect,
    reading: Reading,
    child: &'v serde_json::Value,
    (at, resource, base): (String, Option<&'v serde_json::Value>, &Placed),
    stack: &mut Vec<JsonEntry<'v>>,
) {
    let mut containers: Vec<(&serde_json::Value, String)> = vec![(child, at)];
    while let Some((value, at)) = containers.pop() {
        match value {
            serde_json::Value::Object(object) if is_schema_content(object, dialect) => {
                stack.push((value, at, reading, resource, base.clone()));
            }
            serde_json::Value::Object(object) => {
                containers.extend(object.iter().map(
                    |(key, item): (&String, &serde_json::Value)| {
                        (item, format!("{at}/{}", escape_pointer_token(key)))
                    },
                ));
            }
            serde_json::Value::Array(items) => {
                containers.extend(items.iter().enumerate().map(
                    |(index, item): (usize, &serde_json::Value)| (item, format!("{at}/{index}")),
                ));
            }
            _ => {}
        }
    }
}

/// Returns `T`'s schema as a standalone root schema built with a fresh [`SchemaGenerator`]:
/// the subschema from [`ToJsonSchema::json_schema_with`] plus any `$defs` it registered.
///
/// # Errors
///
/// See [`SchemaGenerator::into_root_schema`].
pub fn root_schema_for<T: ToJsonSchema + ?Sized>() -> GeneratedSchemaResult {
    SchemaGenerator::default().into_root_schema_for::<T>()
}

/// One entry a hand-written root already holds where the definitions of the target go.
#[derive(Debug, Clone)]
struct ExistingEntry {
    /// The entry as JSON.
    value: serde_json::Value,
    /// Whether a definition with an equal body may merge into it. Not when the target's
    /// conversion never walks the entry (a root extension under a custom path: refs to it
    /// would point at JSON the dialect converter leaves as written), or when the target's
    /// container takes the name from elsewhere.
    mergeable: bool,
    /// The JSON Pointer of the container the entry lives in, which refs that merge into it use
    /// (`/$defs` for an entry that conversion later moves into `definitions`).
    path: String,
    /// The entry as the model holds it, when it is a typed field (not a root extension).
    schema: Option<Schema>,
}

impl ExistingEntry {
    /// The entry's JSON with its `#/definitions/G` refs rewritten by `alias`.
    fn normalized_value(
        &self,
        alias: &impl Fn(&str) -> Option<String>,
    ) -> std::borrow::Cow<'_, serde_json::Value> {
        let Some(Schema::Object(object)) = &self.schema else {
            return std::borrow::Cow::Borrowed(&self.value);
        };
        let mut rewritten: JsonSchema = (**object).clone();
        rewrite_refs_outside_resources(&mut rewritten, alias);
        serde_json::to_value(&rewritten).map_or(
            std::borrow::Cow::Borrowed(&self.value),
            std::borrow::Cow::Owned,
        )
    }
}

/// Which refs a scope's 2020-12 model rewrites so that they resolve where the converted
/// document resolves them (see [`Scope::finish`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelAliases {
    /// The target keeps `$defs` (or is the model itself): nothing is rewritten.
    None,
    /// A draft 4-7 target, whose conversion moves `$defs` into `definitions` and rewrites
    /// `#/$defs/..` refs: a ref to a hand-written entry names it in the container where the
    /// model holds it (`#/definitions/H` to a `$defs`-only `H` is `#/$defs/H`, and
    /// `#/$defs/D` to a `definitions`-only `D` is `#/definitions/D`).
    HandWritten,
    /// Also the generated definitions, which the model keeps in `$defs` while the document
    /// places them in `definitions`: `#/definitions/G` is `#/$defs/G`.
    HandWrittenAndGenerated,
}

/// The hand-written entry names of a scope's root, in the two containers a draft 4-7
/// conversion joins.
#[derive(Debug, Default)]
struct HandWrittenContainers {
    /// Names under `$defs` that `definitions` does not hold.
    defs_only: BTreeSet<String>,
    /// Names under `definitions` that `$defs` does not hold.
    definitions_only: BTreeSet<String>,
}

impl HandWrittenContainers {
    fn of(body: &JsonSchema, aliases: ModelAliases) -> Self {
        if aliases == ModelAliases::None {
            return HandWrittenContainers::default();
        }
        let keys = |map: Option<&BTreeMap<String, Schema>>| -> BTreeSet<String> {
            map.into_iter().flatten().map(|(k, _)| k.clone()).collect()
        };
        let defs: BTreeSet<String> = keys(body.defs.as_ref());
        let definitions: BTreeSet<String> = keys(body.definitions.as_ref());
        HandWrittenContainers {
            defs_only: defs.difference(&definitions).cloned().collect(),
            definitions_only: definitions.difference(&defs).cloned().collect(),
        }
    }
}

/// The ref rewrite of a draft 4-7 target's model (see [`Scope::finish`] and [`ModelAliases`]):
/// `#/definitions/N` becomes `#/$defs/N` for every definition `N` that stays generated (its
/// final name is not that of a hand-written entry, which is merged into instead) and every
/// hand-written `$defs`-only entry, and `#/$defs/N` becomes `#/definitions/N` for every
/// hand-written `definitions`-only entry. The ref is matched decoded (URI percent-encoding,
/// then JSON Pointer `~1` / `~0`; see [`split_definitions_ref`]) and keeps its token and any
/// tail after it as written.
fn alias_resolver<'a>(
    aliases: ModelAliases,
    final_names: &[Option<String>],
    merged: &BTreeSet<usize>,
    hand_written: &'a HandWrittenContainers,
) -> impl Fn(&str) -> Option<String> + use<'a> {
    let generated: BTreeSet<String> = if aliases == ModelAliases::HandWrittenAndGenerated {
        final_names
            .iter()
            .enumerate()
            .filter(|(index, _)| !merged.contains(index))
            .filter_map(|(_, name)| name.clone())
            .collect()
    } else {
        BTreeSet::new()
    };
    move |reference: &str| -> Option<String> {
        if parse_provisional_ref(reference).is_some() {
            return None;
        }
        let (in_defs, rest): (bool, std::borrow::Cow<'_, str>) = split_definitions_ref(reference)?;
        let pointer: std::borrow::Cow<'_, str> = fragment_to_pointer(&rest)?;
        let token: &str = pointer.split('/').next().unwrap_or_default();
        let name: String = crate::json_pointer::decode_token(token).ok()?;
        let container: &str = if in_defs {
            hand_written
                .definitions_only
                .contains(&name)
                .then_some("/definitions")?
        } else {
            (generated.contains(&name) || hand_written.defs_only.contains(&name))
                .then_some(DEFS_PATH)?
        };
        Some(format!("#{container}/{rest}"))
    }
}

/// Splits a ref to an entry of the root `$defs` or `definitions` into whether the container is
/// `$defs` and the fragment after the container's slash: as written, or re-encoded with
/// [`pointer_to_fragment`] when the ref spells the container with percent-encoding
/// (`#/%24defs/A`). `None` for any other ref, or one whose fragment does not decode.
pub(super) fn split_definitions_ref(reference: &str) -> Option<(bool, std::borrow::Cow<'_, str>)> {
    const CONTAINERS: [(&str, bool); 2] = [("/$defs/", true), ("/definitions/", false)];
    let fragment: &str = reference.strip_prefix('#')?;
    for (container, in_defs) in CONTAINERS {
        if let Some(rest) = fragment.strip_prefix(container) {
            return Some((in_defs, std::borrow::Cow::Borrowed(rest)));
        }
    }
    let pointer: std::borrow::Cow<'_, str> = fragment_to_pointer(fragment)?;
    CONTAINERS.iter().find_map(|&(container, in_defs)| {
        let rest: &str = pointer.strip_prefix(container)?;
        Some((
            in_defs,
            std::borrow::Cow::Owned(pointer_to_fragment(rest).into_owned()),
        ))
    })
}

/// The `$ref` to the definition `name` under the JSON Pointer `container`, written as a URI
/// fragment ([`pointer_to_fragment`]).
fn definition_ref(container: &str, name: &str) -> String {
    let pointer: String = format!("{container}/{}", escape_pointer_token(name));
    format!("#{}", pointer_to_fragment(&pointer))
}

/// Whether `target` is draft 4, 6 or 7: the targets whose definitions go to `definitions`.
fn is_draft_4_to_7(target: TargetDialect) -> bool {
    matches!(
        target,
        TargetDialect::Draft04 | TargetDialect::Draft06 | TargetDialect::Draft07
    )
}

/// The entries a hand-written root body already holds where the definitions of the target go,
/// by name.
type ExistingDefinitions = BTreeMap<String, ExistingEntry>;

fn collect_existing(
    existing: &mut ExistingDefinitions,
    entries: Option<&BTreeMap<String, Schema>>,
    mergeable: bool,
    container: &str,
) {
    for (name, schema) in entries.into_iter().flatten() {
        existing
            .entry(name.clone())
            .or_insert_with(|| match serde_json::to_value(schema) {
                Ok(value) => ExistingEntry {
                    value,
                    mergeable,
                    path: container.to_string(),
                    schema: Some(schema.clone()),
                },
                Err(_) => ExistingEntry {
                    value: serde_json::Value::Null,
                    mergeable: false,
                    path: container.to_string(),
                    schema: None,
                },
            });
    }
}

/// The names `body` already uses in the container of the target at the JSON Pointer `path`.
fn existing_definitions(
    settings: &ReverseCodeGenSettings,
    path: &str,
    body: &JsonSchema,
) -> ExistingDefinitions {
    let converts: bool = settings.target().needs_conversion();
    let mut existing: ExistingDefinitions = BTreeMap::new();
    if path == DEFS_PATH {
        collect_existing(&mut existing, body.defs.as_ref(), true, DEFS_PATH);
    } else if path == "/definitions" {
        collect_existing(
            &mut existing,
            body.definitions.as_ref(),
            true,
            "/definitions",
        );
        if converts {
            // Conversion moves `$defs` into `definitions`, where a ref still reads `#/$defs/..`
            // until the converter rewrites it, so an equal entry is merged into where it is.
            collect_existing(&mut existing, body.defs.as_ref(), true, DEFS_PATH);
        }
    } else {
        let tokens: Vec<String> = path
            .split('/')
            .skip(1)
            .map(|token| token.replace("~1", "/").replace("~0", "~"))
            .collect();
        // A path through the `$defs` / `definitions` fields lives in the model's maps.
        let owned: Option<serde_json::Value> = match tokens[0].as_str() {
            "$defs" => body
                .defs
                .as_ref()
                .and_then(|d| serde_json::to_value(d).ok()),
            "definitions" => body
                .definitions
                .as_ref()
                .and_then(|d| serde_json::to_value(d).ok()),
            _ => None,
        };
        let is_field: bool = matches!(tokens[0].as_str(), "$defs" | "definitions");
        let mut current: Option<&serde_json::Value> = if is_field {
            owned.as_ref()
        } else {
            body.extensions.get(&tokens[0])
        };
        for token in &tokens[1..] {
            current = current.and_then(|value| value.get(token));
        }
        if let Some(serde_json::Value::Object(entries)) = current {
            for (name, value) in entries {
                existing.insert(
                    name.clone(),
                    ExistingEntry {
                        value: value.clone(),
                        // Conversion walks the model's fields, not a root extension.
                        mergeable: !converts,
                        path: path.to_string(),
                        schema: None,
                    },
                );
            }
        }
    }
    existing
}

/// The ref prefix (`#<container>/<escaped name>`) of each live definition: a merged one points
/// at the hand-written entry's own container, any other at `path`.
fn ref_targets(
    definitions: &[Definition],
    final_names: &[Option<String>],
    merged: &BTreeSet<usize>,
    existing: &ExistingDefinitions,
    path: &str,
) -> Vec<Option<String>> {
    final_names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let name: &str = name.as_deref()?;
            let container: &str = if merged.contains(&index) {
                existing
                    .get(&definitions[index].name)
                    .map_or(path, |entry| entry.path.as_str())
            } else {
                path
            };
            Some(definition_ref(container, name))
        })
        .collect()
}

/// Reports a [`ReverseCodeGenError::DuplicateResourceId`] for each definition that is not
/// merged into a hand-written entry yet carries the same resolved `$id` as one, since the
/// document would hold two resources with one URI (2020-12 core §8.2.1).
///
/// A fragment-only `$id` (`#a`) declares an anchor, not a resource, so it is skipped here:
/// [`anchors::ids_to_anchors`] walks the finished document and reports an anchor that one
/// resource declares twice, at any depth and on every target.
fn report_duplicate_ids(
    definitions: &[Definition],
    canonical: &[usize],
    merged: &BTreeSet<usize>,
    existing: &ExistingDefinitions,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    let hand_written_ids: Vec<(&String, &str)> = existing
        .iter()
        .filter_map(|(name, entry)| Some((name, entry.value.get("$id")?.as_str()?)))
        .collect();
    let generated_ids: Vec<(usize, &str)> = definitions
        .iter()
        .enumerate()
        .filter(|(index, _)| canonical[*index] == *index && !merged.contains(index))
        .filter_map(|(index, definition)| {
            let object: &JsonSchema = definition.body.as_ref()?.as_object()?;
            Some((index, object.id.as_deref()?))
        })
        .collect();
    let first = |name: &str| -> String {
        format!("#{}/{}", existing[name].path, escape_pointer_token(name))
    };
    let second = |index: usize| -> String {
        match &definitions[index].identity {
            DefinitionIdentity::Type(schema_id) => schema_id.clone(),
            DefinitionIdentity::Hoisted(_) | DefinitionIdentity::Twin(_) => {
                format!("a hoisted definition `{}`", definitions[index].name)
            }
        }
    };
    let hand_written: Vec<(&String, &str)> = hand_written_ids
        .into_iter()
        .filter(|(_, id)| resource_uri::starts_resource(id))
        .collect();
    let generated: Vec<(usize, &str)> = generated_ids
        .into_iter()
        .filter(|(_, id)| resource_uri::starts_resource(id))
        .collect();
    if hand_written.is_empty() || generated.is_empty() {
        return;
    }
    let depth: usize = resource_uri::placeholder_depth(
        hand_written
            .iter()
            .map(|(_, id)| *id)
            .chain(generated.iter().map(|(_, id)| *id)),
        1,
    );
    let bases: Placed = resource_uri::placeholder_bases(depth);
    for (index, id) in generated {
        let Ok(placed) = resource_uri::place(&bases, id) else {
            continue;
        };
        for (name, existing_id) in &hand_written {
            if resource_uri::place(&bases, existing_id).is_ok_and(|other| other == placed) {
                errors.push(ReverseCodeGenError::DuplicateResourceId {
                    first: first(name),
                    first_id: (*existing_id).to_string(),
                    second: second(index),
                    second_id: id.to_string(),
                });
            }
        }
    }
}

/// The JSON Pointer of a resource scope's definitions, and of the document's in the default
/// (2020-12) layout.
const DEFS_PATH: &str = "/$defs";

/// The JSON Pointer the 2020-12 model places the definitions under, and writes their refs
/// against. Conversion to draft 4-7 moves `$defs` into `definitions` and rewrites `#/$defs/..`
/// refs, so for `/definitions` the model keeps them in `$defs`: its refs resolve, and read like
/// the hand-written `#/$defs/..` refs the root may hold to the same definitions. Any other path
/// is the same in the model and the target document.
fn model_definitions_path(target: TargetDialect, path: &str) -> &str {
    if path == "/definitions" && is_draft_4_to_7(target) {
        DEFS_PATH
    } else {
        path
    }
}

/// The normalized JSON Pointer the document root's definitions go under: the setting with one
/// leading `#` and one trailing `/` removed, or the dialect's own container.
fn definitions_path(settings: &ReverseCodeGenSettings) -> Result<String, ReverseCodeGenError> {
    let target: TargetDialect = settings.target();
    let Some(raw) = settings.definitions_path.as_deref() else {
        return Ok(target.default_definitions_path().to_string());
    };
    let invalid = |reason: String| ReverseCodeGenError::InvalidDefinitionsPath {
        path: raw.to_string(),
        reason,
    };
    let path: &str = raw.strip_prefix('#').unwrap_or(raw);
    let path: &str = path.strip_suffix('/').unwrap_or(path);
    if path.is_empty() {
        return Err(invalid("it is empty".to_string()));
    }
    let Some(tokens) = path.strip_prefix('/') else {
        return Err(invalid("a JSON Pointer starts with `/`".to_string()));
    };
    let mut first: String = String::new();
    for (index, token) in tokens.split('/').enumerate() {
        if token.is_empty() {
            return Err(invalid("it has an empty token".to_string()));
        }
        let mut unescaped: String = String::with_capacity(token.len());
        let mut chars = token.chars();
        while let Some(c) = chars.next() {
            if c != '~' {
                unescaped.push(c);
                continue;
            }
            match chars.next() {
                Some('0') => unescaped.push('~'),
                Some('1') => unescaped.push('/'),
                _ => return Err(invalid("`~` must be followed by `0` or `1`".to_string())),
            }
        }
        if index == 0 {
            first = unescaped;
        }
    }
    let is_container: bool = first == "$defs" || first == "definitions";
    if is_container && !dialect::defines(target, &first) {
        return Err(invalid(format!("`{first}` is not a keyword of {target}")));
    }
    if !is_container
        && (dialect::defines(target, &first) || Dialect::default().keyword(&first).is_some())
    {
        return Err(invalid(format!(
            "`{first}` is a keyword of {target}, not a place for definitions"
        )));
    }
    Ok(path.to_string())
}

/// Sets the finished document's `$schema` and places the definitions under `path`. For a target
/// that is not 2020-12 the document is also converted to it, once, here: the 2020-12 model
/// stays exact (its `$schema` is 2020-12's, so it validates as the types define) and the
/// converted JSON is kept beside it.
fn finish_document(
    settings: &ReverseCodeGenSettings,
    path: &str,
    model_path: &str,
    mut body: JsonSchema,
    mut definitions: BTreeMap<String, Schema>,
    errors: &mut Vec<ReverseCodeGenError>,
) -> GeneratedSchema {
    let target: TargetDialect = settings.target();
    let schema_uri: Option<String> = match &settings.meta_schema {
        MetaSchema::FollowDialect => target.schema_uri().map(str::to_string),
        MetaSchema::Omit => None,
        MetaSchema::Uri(uri) => match parse_uri(uri) {
            Ok(_) => Some(uri.clone()),
            Err(reason) => {
                errors.push(ReverseCodeGenError::InvalidMetaSchemaUri {
                    uri: uri.clone(),
                    reason,
                });
                None
            }
        },
    };
    if !target.needs_conversion() {
        anchors::ids_to_anchors(target, &mut body, &mut definitions, path, errors);
        body.schema = schema_uri;
        return GeneratedSchema::native(place_definitions(body, model_path, definitions, errors));
    }
    // The model's fragment ids become anchors here, but what the walk reports is reported from
    // the converted document below, by the positions it has there (`items/0`, not
    // `prefixItems/0`).
    anchors::ids_to_anchors(target, &mut body, &mut definitions, path, &mut Vec::new());
    let anchor_errors_at: usize = errors.len();
    let root_siblings: bool = schema_uri.is_some() || !definitions.is_empty();
    let mut body_json: serde_json::Value = to_json(&body);
    let mut definitions_json: Vec<(String, serde_json::Value)> = definitions
        .iter()
        .map(|(name, schema)| (name.clone(), to_json(schema)))
        .collect();
    ref_tails::convert_ref_tails(target, path, &mut body_json, &mut definitions_json);
    let mut pass: dialect::Converter<'_> =
        dialect::Converter::new(target, errors).with_root_siblings(root_siblings);
    let mut target_json: serde_json::Value = pass.convert(body_json, None, "", true);
    let mut target_definitions: serde_json::Map<String, serde_json::Value> = definitions_json
        .into_iter()
        .map(|(name, schema)| {
            let pointer: String = format!("{path}/{}", escape_pointer_token(&name));
            let converted: serde_json::Value = pass.convert(schema, Some(&name), &pointer, false);
            (name, converted)
        })
        .collect();
    pass.enter_unknown_keywords(&mut target_json, &mut target_definitions);
    let mut anchor_errors: Vec<ReverseCodeGenError> = Vec::new();
    anchors::report_converted_anchors(
        target,
        &mut target_json,
        &mut target_definitions,
        path,
        &mut anchor_errors,
    );
    errors.splice(anchor_errors_at..anchor_errors_at, anchor_errors);
    if let (serde_json::Value::Object(root), Some(uri)) = (&mut target_json, schema_uri) {
        root.insert("$schema".to_string(), serde_json::Value::String(uri));
    }
    if let serde_json::Value::Object(root) = &mut target_json {
        place_in_value(root, path, target_definitions, errors);
    }
    body.schema = match settings.meta_schema {
        MetaSchema::Omit => None,
        _ => Some(SpecVersion::Draft202012.schema_uri().to_string()),
    };
    GeneratedSchema::converted(
        place_definitions(body, model_path, definitions, errors),
        target_json,
    )
}

/// `schema` as JSON.
fn to_json(schema: &impl serde::Serialize) -> serde_json::Value {
    let Ok(value) = serde_json::to_value(schema) else {
        unreachable!("a schema serializes to JSON");
    };
    value
}

/// Writes `definitions` into `body` under the JSON Pointer `path`.
fn place_definitions(
    mut body: JsonSchema,
    path: &str,
    definitions: BTreeMap<String, Schema>,
    errors: &mut Vec<ReverseCodeGenError>,
) -> JsonSchema {
    if definitions.is_empty() {
        return body;
    }
    if path == DEFS_PATH {
        let defs: &mut BTreeMap<String, Schema> = body.defs.get_or_insert_with(BTreeMap::new);
        debug_assert!(
            definitions.keys().all(|name| !defs.contains_key(name)),
            "a generated definition must not replace a hand-written one"
        );
        defs.extend(definitions);
        return body;
    }
    if path == "/definitions" {
        let map: &mut BTreeMap<String, Schema> = body.definitions.get_or_insert_with(BTreeMap::new);
        debug_assert!(
            definitions.keys().all(|name| !map.contains_key(name)),
            "a generated definition must not replace a hand-written one"
        );
        map.extend(definitions);
        return body;
    }
    let Ok(serde_json::Value::Object(entries)) = serde_json::to_value(&definitions) else {
        unreachable!("a schema map serializes to a JSON object");
    };
    let first: String = path
        .split('/')
        .nth(1)
        .unwrap_or_default()
        .replace("~1", "/")
        .replace("~0", "~");
    if first == "$defs" || first == "definitions" {
        // A path through a field the model holds: place into its JSON and read it back.
        let field: &mut Option<BTreeMap<String, Schema>> = if first == "$defs" {
            &mut body.defs
        } else {
            &mut body.definitions
        };
        let mut root: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        if let Some(map) = field
            .as_ref()
            .and_then(|map| serde_json::to_value(map).ok())
        {
            root.insert(first.clone(), map);
        }
        let before: usize = errors.len();
        place_in_value(&mut root, path, entries, errors);
        if errors.len() == before {
            let placed: Option<BTreeMap<String, Schema>> = root
                .remove(&first)
                .and_then(|value| serde_json::from_value(value).ok());
            if placed.is_some() {
                *field = placed;
            } else {
                // A definition named like a keyword the model types differently.
                errors.push(ReverseCodeGenError::DefinitionsPathOccupied {
                    path: path.to_string(),
                });
            }
        }
        return body;
    }
    // The first token is no keyword the model holds as a field, so it is an extension; the rest
    // of the path is JSON.
    let mut extensions: serde_json::Map<String, serde_json::Value> =
        std::mem::take(&mut body.extensions).into_iter().collect();
    place_in_value(&mut extensions, path, entries, errors);
    body.extensions = extensions.into_iter().collect();
    body
}

/// Writes `entries` into `root` under the JSON Pointer `path`, creating the objects on the way.
/// A non-object already at `path` is occupied ([`ReverseCodeGenError::DefinitionsPathOccupied`],
/// once per path). An object there takes the entries beside the ones it holds; the generator
/// renames its definitions around the names the hand-written root holds, so a name that is still
/// taken is occupied too.
fn place_in_value(
    root: &mut serde_json::Map<String, serde_json::Value>,
    path: &str,
    entries: serde_json::Map<String, serde_json::Value>,
    errors: &mut Vec<ReverseCodeGenError>,
) {
    if entries.is_empty() {
        return;
    }
    let mut occupied = || {
        let error = ReverseCodeGenError::DefinitionsPathOccupied {
            path: path.to_string(),
        };
        if !errors.contains(&error) {
            errors.push(error);
        }
    };
    let tokens: Vec<String> = path
        .split('/')
        .skip(1)
        .map(|token| token.replace("~1", "/").replace("~0", "~"))
        .collect();
    let Some((last, parents)) = tokens.split_last() else {
        unreachable!("a definitions path has a token");
    };
    let mut current: &mut serde_json::Map<String, serde_json::Value> = root;
    for token in parents {
        let next: &mut serde_json::Value = current
            .entry(token.clone())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        let serde_json::Value::Object(map) = next else {
            occupied();
            return;
        };
        current = map;
    }
    match current.get_mut(last) {
        None => {
            current.insert(last.clone(), serde_json::Value::Object(entries));
        }
        Some(serde_json::Value::Object(existing)) => {
            for (name, entry) in entries {
                if existing.contains_key(&name) {
                    occupied();
                } else {
                    existing.insert(name, entry);
                }
            }
        }
        Some(_) => occupied(),
    }
}

fn resource_ref(index: usize) -> String {
    format!("{RESOURCE_REF_PREFIX}{index}")
}

fn parse_resource_ref(reference: &str) -> Option<usize> {
    reference.strip_prefix(RESOURCE_REF_PREFIX)?.parse().ok()
}

/// The resources that the provisional refs in `body` and `scope`'s definitions name.
fn resource_refs(body: &mut JsonSchema, scope: &mut Scope) -> BTreeSet<usize> {
    let mut found: BTreeSet<usize> = BTreeSet::new();
    let mut roots: Vec<&mut JsonSchema> = vec![body];
    roots.extend(
        scope
            .definitions
            .iter_mut()
            .filter_map(|definition| definition.body.as_mut().and_then(Schema::as_object_mut)),
    );
    for root in roots {
        for_each_ref(root, false, &mut |reference: &mut String| {
            if let Some(index) = parse_resource_ref(reference) {
                found.insert(index);
            }
        });
    }
    found
}

fn provisional_ref(index: usize) -> String {
    format!("{PROVISIONAL_REF_PREFIX}{index}")
}

/// Splits a provisional `$ref` into its definition index and the pointer after it.
fn parse_provisional_ref(reference: &str) -> Option<(usize, &str)> {
    let rest: &str = reference.strip_prefix(PROVISIONAL_REF_PREFIX)?;
    let digits: usize = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let index: usize = rest[..digits].parse().ok()?;
    Some((index, &rest[digits..]))
}

/// The JSON Pointer of the schema in `body` (a definition's body, as JSON) that declares the
/// plain-name anchor `name` the way [`SchemaGenerator::ref_target`] reads one, outside any
/// resource of its own: through the subschema keywords of the model's tables for `target`.
fn anchored_pointer(
    body: &serde_json::Value,
    name: &str,
    dynamic: bool,
    target: Option<SpecVersion>,
) -> Option<String> {
    let tables: anchors::Tables = anchors::Tables::for_model(target);
    let id_keywords: &[&str] = if target == Some(SpecVersion::Draft04) {
        &["$id", "id"]
    } else {
        &["$id"]
    };
    let fragment_ids: bool = matches!(
        target,
        Some(SpecVersion::Draft04 | SpecVersion::Draft06 | SpecVersion::Draft07)
    );
    let mut stack: Vec<(&serde_json::Value, String)> = vec![(body, String::new())];
    while let Some((value, pointer)) = stack.pop() {
        let serde_json::Value::Object(object) = value else {
            continue;
        };
        let ids: Vec<&str> = id_keywords
            .iter()
            .filter_map(|keyword: &&str| object.get(*keyword)?.as_str())
            .collect();
        if ids
            .iter()
            .any(|id: &&str| resource_uri::starts_resource(id))
        {
            continue;
        }
        let names = |keyword: &str| object.get(keyword).and_then(serde_json::Value::as_str);
        let declares: bool = names("$anchor") == Some(name)
            || (dynamic && names("$dynamicAnchor") == Some(name))
            || (fragment_ids
                && ids.iter().any(|id: &&str| {
                    id.strip_prefix('#')
                        .and_then(fragment_to_pointer)
                        .as_deref()
                        == Some(name)
                }));
        if declares {
            return Some(pointer);
        }
        for (keyword, child) in object {
            let position: Option<SubschemaPosition> = match keyword.as_str() {
                "$defs" | "definitions" | "properties" => Some(SubschemaPosition::Map),
                _ => tables.position(keyword),
            };
            let at: String = format!("{pointer}/{}", escape_pointer_token(keyword));
            match (position, child) {
                (
                    Some(SubschemaPosition::Array | SubschemaPosition::SingleOrArray),
                    serde_json::Value::Array(items),
                ) => {
                    stack.extend(
                        items
                            .iter()
                            .enumerate()
                            .map(|(index, item)| (item, format!("{at}/{index}"))),
                    );
                }
                (Some(SubschemaPosition::Map), serde_json::Value::Object(entries)) => {
                    stack.extend(entries.iter().map(|(key, entry)| {
                        (entry, format!("{at}/{}", escape_pointer_token(key)))
                    }));
                }
                (Some(SubschemaPosition::Single | SubschemaPosition::SingleOrArray), child) => {
                    stack.push((child, at));
                }
                _ => {}
            }
        }
    }
    None
}

/// Escapes a `$defs` key as a JSON Pointer reference token (RFC 6901 §3).
pub(super) fn escape_pointer_token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn ref_schema(reference: String) -> JsonSchema {
    JsonSchema {
        ref_: Some(reference),
        ..Default::default()
    }
}

/// Drops the body of every definition left behind by a flattened position that `body` does not
/// reach, at any depth through provisional refs, so it is not emitted and takes no name: a
/// flattened twin ([`DefinitionIdentity::Twin`]), and a named type in `flattened_copies` whose
/// body declares no identifier. A twin made for one flattened position is replaced there by the
/// twin that unions its keys with a later position's ([`SchemaGenerator::flattened_twin`]), and a
/// named type a flattened position copies in place of its ref
/// ([`SchemaGenerator::mark_flattened_copy`]) may be referred to by nothing else; either is then
/// left unused. Every other definition is kept, and what it reaches with it.
fn drop_unreferenced_definitions(
    definitions: &mut [Definition],
    flattened_copies: &BTreeSet<usize>,
    body: &mut JsonSchema,
) {
    let mut kept: Vec<bool> = definitions
        .iter_mut()
        .enumerate()
        .map(
            |(index, definition): (usize, &mut Definition)| match definition.identity {
                DefinitionIdentity::Hoisted(_) => true,
                DefinitionIdentity::Twin(_) => false,
                DefinitionIdentity::Type(_) => {
                    !flattened_copies.contains(&index)
                        || definition
                            .body
                            .as_mut()
                            .and_then(Schema::as_object_mut)
                            .is_some_and(|schema: &mut JsonSchema| {
                                [
                                    None,
                                    Some(SpecVersion::Draft04),
                                    Some(SpecVersion::Draft201909),
                                    Some(SpecVersion::Draft202012),
                                ]
                                .into_iter()
                                .any(|target| declares_identifier(schema, target))
                            })
                }
            },
        )
        .collect();
    if kept.iter().all(|&kept| kept) {
        return;
    }
    let mut pending: Vec<usize> = provisional_targets(body);
    for (definition, &kept) in definitions.iter_mut().zip(&kept) {
        if kept && let Some(schema) = definition.body.as_mut().and_then(Schema::as_object_mut) {
            pending.extend(provisional_targets(schema));
        }
    }
    while let Some(index) = pending.pop() {
        if kept.get(index).copied() != Some(false) {
            continue;
        }
        kept[index] = true;
        if let Some(schema) = definitions[index]
            .body
            .as_mut()
            .and_then(Schema::as_object_mut)
        {
            pending.extend(provisional_targets(schema));
        }
    }
    for (definition, kept) in definitions.iter_mut().zip(kept) {
        if !kept {
            definition.body = None;
        }
    }
}

/// The definitions the provisional refs ([`provisional_ref`]) in `schema` name, at any depth.
fn provisional_targets(schema: &mut JsonSchema) -> Vec<usize> {
    let mut found: Vec<usize> = Vec::new();
    for_each_ref(schema, false, &mut |reference: &mut String| {
        if let Some((index, _)) = parse_provisional_ref(reference) {
            found.push(index);
        }
    });
    found
}

/// Replaces every reference ([`REFERENCE_KEYWORDS`]) in `schema` (at any depth) for which
/// `resolve` returns a new value.
fn rewrite_refs(schema: &mut JsonSchema, resolve: &impl Fn(&str) -> Option<String>) {
    for_each_ref(schema, false, &mut |reference: &mut String| {
        if let Some(resolved) = resolve(reference) {
            *reference = resolved;
        }
    });
}

/// Like [`rewrite_refs`], but leaves every subschema that is a resource (its `$id` is not
/// fragment-only, see [`resource_uri::starts_resource`]) and everything inside it untouched:
/// its `$ref`s resolve against that resource, not the schema being rewritten.
fn rewrite_refs_outside_resources(
    schema: &mut JsonSchema,
    resolve: &impl Fn(&str) -> Option<String>,
) {
    for_each_ref(schema, true, &mut |reference: &mut String| {
        if let Some(resolved) = resolve(reference) {
            *reference = resolved;
        }
    });
}

/// Like [`rewrite_refs_outside_resources`] for a schema that is itself the root of its resource:
/// its own `$id` does not hide it, only the `$id` of a subschema does.
fn rewrite_refs_outside_nested_resources(
    schema: &mut JsonSchema,
    resolve: &impl Fn(&str) -> Option<String>,
) {
    let id: Option<String> = schema.id.take();
    rewrite_refs_outside_resources(schema, resolve);
    schema.id = id;
}

/// Pushes the subschemas a raw `keyword: value` holds, per `dialect`'s keyword table.
fn push_raw_subschemas<'a>(
    dialect: Dialect,
    keyword: &str,
    value: &'a mut serde_json::Value,
    stack: &mut Vec<RefNode<'a>>,
) {
    let Some(position) = dialect.keyword(keyword).and_then(|k| k.subschemas) else {
        return;
    };
    match (position, value) {
        (
            SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
            serde_json::Value::Array(items),
        ) => {
            stack.extend(items.iter_mut().map(RefNode::Raw));
        }
        (SubschemaPosition::Map, serde_json::Value::Object(map)) => {
            stack.extend(map.values_mut().map(RefNode::Raw));
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => {
            stack.push(RefNode::Raw(value));
        }
        _ => {}
    }
}

/// The dialect a schema is read in while [`drop_ids_beside_refs`] walks it (none under an
/// unknown `$schema`, or on `OpenAPI` 3.0 without one), and the keyword tables of its raw
/// subschemas.
#[derive(Clone, Copy)]
struct Reading {
    dialect: Option<Dialect>,
    tables: anchors::Tables,
}

impl Reading {
    /// How the typed schema `schema` is read inside `parent` (see [`Reading::of`]).
    fn of_typed(schema: &JsonSchema, parent: Reading) -> Reading {
        Reading::of(
            schema.schema.as_deref(),
            schema.ref_.is_some(),
            |key: &str| anchors::typed_id(schema, key),
            parent,
        )
    }

    /// How the raw schema `object` is read inside `parent` (see [`Reading::of`]).
    fn of_raw(object: &serde_json::Map<String, serde_json::Value>, parent: Reading) -> Reading {
        Reading::of(
            object.get("$schema").and_then(serde_json::Value::as_str),
            object.contains_key("$ref"),
            |key: &str| object.get(key).and_then(serde_json::Value::as_str),
            parent,
        )
    }

    /// How a schema whose own `$schema` is `own_schema` is read inside `parent`: by that
    /// `$schema`'s draft (`dialect` none when the draft is unknown) when the schema is the root
    /// of an embedded resource, as the parser and the registry read it
    /// ([`opens_embedded_resource`] in the draft of `parent`'s own table, the one the converter
    /// reads: `has_ref` says whether the schema has a `$ref`, `id_of` gives the string a key
    /// holds), else as `parent`.
    fn of<'a>(
        own_schema: Option<&str>,
        has_ref: bool,
        id_of: impl FnOnce(&'static str) -> Option<&'a str>,
        parent: Reading,
    ) -> Reading {
        let Some(uri) = own_schema else {
            return parent;
        };
        if opens_embedded_resource(parent.tables.own, has_ref, id_of) {
            Reading::named(uri, parent)
        } else {
            parent
        }
    }

    /// How a document root whose own `$schema` is `own_schema` is read when `parent` reads a
    /// document without one: by that `$schema`'s draft whenever it has one, as the parser
    /// reads a document's root.
    fn of_document_root(own_schema: Option<&str>, parent: Reading) -> Reading {
        own_schema.map_or(parent, |uri: &str| Reading::named(uri, parent))
    }

    /// How a schema whose `$schema` `uri` names its dialect is read inside `parent`: by that
    /// draft, or with `dialect` none when the draft is unknown.
    fn named(uri: &str, parent: Reading) -> Reading {
        match SpecVersion::from_schema_uri(uri) {
            Some(version) => Reading {
                dialect: Some(Dialect::for_spec_version(version)),
                tables: anchors::Tables::for_resource(version),
            },
            None => Reading {
                dialect: None,
                tables: parent.tables,
            },
        }
    }

    /// The `$id`-like keyword this reading drops beside a `$ref` besides `$id` (draft-04 `id`),
    /// or none when the dialect evaluates the siblings of `$ref` (or is unknown).
    fn dropped_id_keyword(self) -> Option<&'static str> {
        self.dialect
            .filter(|dialect: &Dialect| dialect.ref_siblings == RefSiblings::Ignored)
            .map(|dialect: Dialect| dialect.id_keyword())
    }
}

/// Removes every `$id`, and every draft-04 `id`, that sits beside a `$ref` in `schema` at any
/// depth where the identifier is read in a dialect that ignores the siblings of `$ref`, so those
/// ids mean nothing. The identifier is read in the dialect of the schema around it: the draft
/// the `$schema` of the nearest enclosing embedded resource names ([`Reading::of`]), else that
/// of the root's own `$schema`, else `target`'s; under an unknown `$schema` nothing is dropped.
/// A subschema whose identifier opens a resource of its own `$schema` keeps it, since the
/// dialect around it reads it. Raw (extension) subschemas are found by [`anchors::Tables`]: the
/// 2020-12 table the model is written in, then the target's (`dependencies`, the array form of
/// `items`), or an embedded `$schema`'s own table alone.
fn drop_ids_beside_refs(schema: &mut JsonSchema, target: Option<SpecVersion>) {
    let around: Reading = Reading {
        dialect: target.map(Dialect::for_spec_version),
        tables: anchors::Tables::for_model(target),
    };
    // The root's own identifier is read in the root's own draft.
    let top: Reading = Reading::of_document_root(schema.schema.as_deref(), around);
    let mut stack: Vec<(RefNode<'_>, Reading)> = vec![(RefNode::Typed(schema), top)];
    let mut is_root: bool = true;
    while let Some((node, parent)) = stack.pop() {
        match node {
            RefNode::Typed(current) => {
                if current.ref_.is_some()
                    && let Some(id_keyword) = parent.dropped_id_keyword()
                {
                    current.id = None;
                    current.extensions.remove(id_keyword);
                }
                let reading: Reading = if std::mem::take(&mut is_root) {
                    parent
                } else {
                    Reading::of_typed(current, parent)
                };
                let (subschemas, extensions) = current.subschemas_mut();
                for (keyword, value) in extensions {
                    push_raw_by_tables(reading, keyword, value, &mut stack);
                }
                stack.extend(
                    subschemas
                        .into_iter()
                        .map(|child: &mut JsonSchema| (RefNode::Typed(child), reading)),
                );
            }
            RefNode::Raw(value) => {
                let serde_json::Value::Object(object) = value else {
                    continue;
                };
                if object.contains_key("$ref")
                    && let Some(id_keyword) = parent.dropped_id_keyword()
                {
                    object.remove("$id");
                    object.remove(id_keyword);
                }
                let reading: Reading = Reading::of_raw(object, parent);
                for (keyword, value) in object.iter_mut() {
                    push_raw_by_tables(reading, keyword, value, &mut stack);
                }
            }
        }
    }
}

/// Pushes the subschemas a raw `keyword: value` holds, where `reading`'s tables say, each read
/// as `reading`.
fn push_raw_by_tables<'a>(
    reading: Reading,
    keyword: &str,
    value: &'a mut serde_json::Value,
    stack: &mut Vec<(RefNode<'a>, Reading)>,
) {
    let Some(position) = reading.tables.position(keyword) else {
        return;
    };
    match (position, value) {
        (
            SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
            serde_json::Value::Array(items),
        ) => {
            stack.extend(items.iter_mut().map(|item| (RefNode::Raw(item), reading)));
        }
        (SubschemaPosition::Map, serde_json::Value::Object(map)) => {
            stack.extend(map.values_mut().map(|entry| (RefNode::Raw(entry), reading)));
        }
        (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => {
            stack.push((RefNode::Raw(value), reading));
        }
        (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
    }
}

/// A schema [`for_each_ref`] still has to visit: a typed one, or one held as raw JSON in an
/// `extensions` keyword (`prefixItems`, `unevaluatedProperties`).
enum RefNode<'a> {
    Typed(&'a mut JsonSchema),
    Raw(&'a mut serde_json::Value),
}

/// The keywords whose value is a URI reference to a schema: `$ref`, and the dynamic references
/// `$dynamicRef` (2020-12) and `$recursiveRef` (2019-09), which first resolve exactly like
/// `$ref` (their initial target) and so move with the schemas they name.
pub(super) const REFERENCE_KEYWORDS: [&str; 3] = ["$ref", "$dynamicRef", "$recursiveRef"];

/// The [`REFERENCE_KEYWORDS`] `inline_subschema` rewrites for a `target` document:
/// `$recursiveRef` only on 2019-09, the one draft that defines it (elsewhere it is an unknown
/// keyword, kept as written), and `$ref` and `$dynamicRef` always, since the model is 2020-12.
fn inlined_reference_keywords(target: Option<SpecVersion>) -> &'static [&'static str] {
    if target == Some(SpecVersion::Draft201909) {
        &REFERENCE_KEYWORDS
    } else {
        &REFERENCE_KEYWORDS[..2]
    }
}

/// Calls `visit` on every reference ([`REFERENCE_KEYWORDS`]: `$ref`, `$dynamicRef`,
/// `$recursiveRef`) in `schema` at any depth, through typed subschemas and through the subschema
/// keywords (per the 2020-12 keyword table) of its raw `extensions` values. With
/// `skip_resources`, a subschema that is a resource ([`resource_uri::starts_resource`]) and
/// everything inside it is not visited.
fn for_each_ref(
    schema: &mut JsonSchema,
    skip_resources: bool,
    visit: &mut impl FnMut(&mut String),
) {
    for_each_ref_of(schema, skip_resources, &REFERENCE_KEYWORDS, visit);
}

/// Like [`for_each_ref`], for the reference keywords in `keywords` (`$ref` among them).
fn for_each_ref_of(
    schema: &mut JsonSchema,
    skip_resources: bool,
    keywords: &[&str],
    visit: &mut impl FnMut(&mut String),
) {
    let dialect: Dialect = Dialect::for_spec_version(SpecVersion::Draft202012);
    let mut stack: Vec<RefNode<'_>> = vec![RefNode::Typed(schema)];
    while let Some(node) = stack.pop() {
        match node {
            RefNode::Typed(current) => {
                if skip_resources && resource_uri::is_resource(current) {
                    continue;
                }
                if let Some(reference) = current.ref_.as_mut() {
                    visit(reference);
                }
                let (subschemas, extensions) = current.subschemas_mut();
                for (keyword, value) in extensions {
                    if keywords.contains(&keyword.as_str()) {
                        if let serde_json::Value::String(reference) = value {
                            visit(reference);
                        }
                    } else {
                        push_raw_subschemas(dialect, keyword, value, &mut stack);
                    }
                }
                stack.extend(subschemas.into_iter().map(RefNode::Typed));
            }
            RefNode::Raw(value) => {
                let serde_json::Value::Object(object) = value else {
                    continue;
                };
                if skip_resources
                    && object
                        .get("$id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(resource_uri::starts_resource)
                {
                    continue;
                }
                for (keyword, value) in object.iter_mut() {
                    if keywords.contains(&keyword.as_str()) {
                        if let serde_json::Value::String(reference) = value {
                            visit(reference);
                        }
                    } else {
                        push_raw_subschemas(dialect, keyword, value, &mut stack);
                    }
                }
            }
        }
    }
}

/// Whether `schema` declares an identifier at any depth (nested resources included): an `$id`
/// (draft-04 `id` where draft 4 reads the schema) that starts a resource or names an anchor, an
/// `$anchor`, a `$dynamicAnchor`, or `"$recursiveAnchor": true` where the schema is read as
/// 2019-09 (or an unknown draft). A copy of such a schema written beside it would declare it
/// twice. An empty `$id` (`""`, `"#"`) and `"$recursiveAnchor": false` name nothing, and so does
/// `$recursiveAnchor` in any other draft, where it is an unknown keyword.
///
/// Subschemas are found as [`drop_ids_beside_refs`] finds them: raw (extension) ones by
/// [`anchors::Tables`] for `target` (the 2020-12 model's table, then the target's:
/// `additionalItems`, the array form of `items`, `dependencies`), or by an embedded `$schema`'s
/// own table.
pub(super) fn declares_identifier(schema: &mut JsonSchema, target: Option<SpecVersion>) -> bool {
    node_declares_identifier(RefNode::Typed(schema), target)
}

/// [`declares_identifier`] for a subschema held as raw JSON.
pub(super) fn raw_declares_identifier(
    value: &mut serde_json::Value,
    target: Option<SpecVersion>,
) -> bool {
    node_declares_identifier(RefNode::Raw(value), target)
}

fn node_declares_identifier(node: RefNode<'_>, target: Option<SpecVersion>) -> bool {
    let top: Reading = Reading {
        dialect: target.map(Dialect::for_spec_version),
        tables: anchors::Tables::for_model(target),
    };
    let mut stack: Vec<(RefNode<'_>, Reading)> = vec![(node, top)];
    while let Some((node, parent)) = stack.pop() {
        match node {
            RefNode::Typed(current) => {
                let reading: Reading = Reading::of_typed(current, parent);
                if names_identifier(reading, current.id.as_deref(), |keyword: &str| {
                    current.extensions.get(keyword)
                }) {
                    return true;
                }
                let (subschemas, extensions) = current.subschemas_mut();
                for (keyword, value) in extensions {
                    push_raw_by_tables(reading, keyword, value, &mut stack);
                }
                stack.extend(
                    subschemas
                        .into_iter()
                        .map(|child: &mut JsonSchema| (RefNode::Typed(child), reading)),
                );
            }
            RefNode::Raw(value) => {
                let serde_json::Value::Object(object) = value else {
                    continue;
                };
                let reading: Reading = Reading::of_raw(object, parent);
                let id: Option<&str> = object.get("$id").and_then(serde_json::Value::as_str);
                if names_identifier(reading, id, |keyword: &str| object.get(keyword)) {
                    return true;
                }
                for (keyword, value) in object.iter_mut() {
                    push_raw_by_tables(reading, keyword, value, &mut stack);
                }
            }
        }
    }
    false
}

/// Whether a schema read as `reading`, whose `$id` is `id` and whose other keyword values `get`
/// gives, declares an identifier (see [`declares_identifier`]).
fn names_identifier<'v>(
    reading: Reading,
    id: Option<&str>,
    get: impl Fn(&str) -> Option<&'v serde_json::Value>,
) -> bool {
    let names = |id: &str| -> bool { !id.is_empty() && id != "#" };
    let draft_04_id: Option<&str> = reading
        .dialect
        .map(|dialect: Dialect| dialect.id_keyword())
        .filter(|keyword: &&str| *keyword != "$id")
        .and_then(|keyword: &str| get(keyword))
        .and_then(serde_json::Value::as_str);
    id.is_some_and(names)
        || draft_04_id.is_some_and(names)
        || ["$anchor", "$dynamicAnchor"]
            .iter()
            .any(|keyword: &&str| get(keyword).is_some_and(serde_json::Value::is_string))
        || (get("$recursiveAnchor") == Some(&serde_json::Value::Bool(true))
            && reading
                .dialect
                .is_none_or(|dialect: Dialect| dialect.keyword("$recursiveAnchor").is_some()))
}

/// A `$defs` or `definitions` entry taken out of a standalone schema by [`flatten_defs`].
#[derive(Debug)]
struct HoistedDefinition {
    /// JSON Pointer of the entry in the standalone schema (`#/$defs/Outer/definitions/Inner`).
    pointer: String,
    key: String,
    body: Schema,
}

/// Removes the `$defs` and `definitions` of `schema` and, transitively, of every entry of
/// either that is not a resource (has no `$id`, or a fragment-only one; a resource keeps its own
/// containers). Returns the schema without them and the entries ordered by pointer.
fn flatten_defs(schema: JsonSchema) -> (JsonSchema, Vec<HoistedDefinition>) {
    let mut root: JsonSchema = schema;
    let mut hoisted: Vec<HoistedDefinition> = Vec::new();
    let mut stack: Vec<(String, &'static str, BTreeMap<String, Schema>)> = Vec::new();
    push_definition_containers(&mut stack, "#", &mut root);
    while let Some((parent, container, entries)) = stack.pop() {
        for (key, mut body) in entries {
            let pointer: String = format!("{parent}/{container}/{}", escape_pointer_token(&key));
            if let Some(object) = body.as_object_mut()
                && !resource_uri::is_resource(object)
            {
                push_definition_containers(&mut stack, &pointer, object);
            }
            hoisted.push(HoistedDefinition { pointer, key, body });
        }
    }
    hoisted.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    (root, hoisted)
}

/// Takes the `$defs` and `definitions` out of `schema` (at JSON Pointer `pointer`) onto `stack`.
fn push_definition_containers(
    stack: &mut Vec<(String, &'static str, BTreeMap<String, Schema>)>,
    pointer: &str,
    schema: &mut JsonSchema,
) {
    if let Some(defs) = schema.defs.take() {
        stack.push((pointer.to_string(), "$defs", defs));
    }
    if let Some(definitions) = schema.definitions.take() {
        stack.push((pointer.to_string(), "definitions", definitions));
    }
}

/// Merges each hoisted definition into another live definition with the same name and an
/// equal body (preferring a named type, then the earliest entry), rewriting its `$ref`s. An
/// equal body that declares an identifier merges whatever the names, since the document can
/// hold only one schema that declares it. Repeats until nothing merges, since a merge can make
/// two referring bodies equal.
fn merge_equal_hoisted_definitions(
    definitions: &mut [Definition],
    canonical: &mut [usize],
    body: &mut JsonSchema,
) {
    let has_hoisted: bool = definitions
        .iter()
        .any(|definition| !matches!(definition.identity, DefinitionIdentity::Type(_)));
    if !has_hoisted {
        return;
    }
    loop {
        let mut merge: Option<(usize, usize)> = None;
        'search: for duplicate in 0..definitions.len() {
            let is_hoisted: bool =
                !matches!(definitions[duplicate].identity, DefinitionIdentity::Type(_));
            if !is_hoisted || canonical[duplicate] != duplicate {
                continue;
            }
            let Some(duplicate_body) = definitions[duplicate].body.as_ref() else {
                continue;
            };
            for target in 0..definitions.len() {
                let is_preferred: bool = match definitions[target].identity {
                    DefinitionIdentity::Type(_) => true,
                    DefinitionIdentity::Hoisted(_) | DefinitionIdentity::Twin(_) => {
                        target < duplicate
                    }
                };
                if target != duplicate
                    && is_preferred
                    && canonical[target] == target
                    && definitions[target].body.as_ref() == Some(duplicate_body)
                    && (definitions[target].name == definitions[duplicate].name
                        || definitions[duplicate].declares_identifier)
                {
                    merge = Some((duplicate, target));
                    break 'search;
                }
            }
        }
        let Some((duplicate, target)) = merge else {
            return;
        };
        canonical[duplicate] = target;
        definitions[duplicate].body = None;
        let resolve = |reference: &str| -> Option<String> {
            let (index, rest): (usize, &str) = parse_provisional_ref(reference)?;
            (index == duplicate).then(|| format!("{}{rest}", provisional_ref(target)))
        };
        rewrite_refs(body, &resolve);
        for definition in definitions.iter_mut() {
            if let Some(definition_body) = definition.body.as_mut().and_then(Schema::as_object_mut)
            {
                rewrite_refs(definition_body, &resolve);
            }
        }
    }
}

/// Final `$defs` key of each live definition (one with a body that was not merged away).
///
/// Names in `existing` are taken by the hand-written body: a definition in `is_existing` is
/// that entry and keeps the name, and any other definition of such a name is suffixed. Twins
/// ([`DefinitionIdentity::Twin`]) are named last, the same way, among the names still free: a
/// twin never takes a name another definition has.
fn assign_final_names(
    definitions: &[Definition],
    canonical: &[usize],
    existing: &ExistingDefinitions,
    is_existing: &BTreeSet<usize>,
) -> Vec<Option<String>> {
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut twin_groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut final_names: Vec<Option<String>> = vec![None; definitions.len()];
    for (index, definition) in definitions.iter().enumerate() {
        if canonical[index] == index && definition.body.is_some() {
            if is_existing.contains(&index) {
                final_names[index] = Some(definition.name.clone());
            } else if matches!(definition.identity, DefinitionIdentity::Twin(_)) {
                twin_groups.entry(&definition.name).or_default().push(index);
            } else {
                groups.entry(&definition.name).or_default().push(index);
            }
        }
    }
    let mut taken: BTreeSet<String> = existing.keys().cloned().collect();
    for groups in [groups, twin_groups] {
        name_groups(definitions, groups, &mut taken, &mut final_names);
    }
    final_names
}

/// The part of [`assign_final_names`] for one round of `groups` (definitions by preferred
/// name): a name only one member wants and nothing has taken stays bare, and the members of
/// any other name are suffixed in identity order, skipping taken names.
fn name_groups(
    definitions: &[Definition],
    mut groups: BTreeMap<&str, Vec<usize>>,
    taken: &mut BTreeSet<String>,
    final_names: &mut [Option<String>],
) {
    let bare: Vec<&str> = groups
        .iter()
        .filter(|(name, members)| members.len() == 1 && !taken.contains(**name))
        .map(|(name, _)| *name)
        .collect();
    for name in bare {
        if let Some(members) = groups.remove(name) {
            taken.insert(name.to_string());
            for index in members {
                final_names[index] = Some(name.to_string());
            }
        }
    }
    for (name, members) in &mut groups {
        members.sort_by(|a, b| definitions[*a].identity.cmp(&definitions[*b].identity));
        let mut suffix: usize = 0;
        for index in members.iter() {
            let mut candidate: String = format!("{name}{suffix}");
            while taken.contains(&candidate) {
                suffix += 1;
                candidate = format!("{name}{suffix}");
            }
            suffix += 1;
            taken.insert(candidate.clone());
            final_names[*index] = Some(candidate);
        }
    }
}

impl ToJsonSchema for String {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        })
    }
}

/// Any JSON value: the empty schema `{}`, which accepts every instance. Codegen emits
/// `serde_json::Value` for a schema with no single Rust type (e.g. `"items": true`).
impl ToJsonSchema for serde_json::Value {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema::default())
    }
}

impl ToJsonSchema for bool {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema {
            type_: Some(JsonType::Boolean.into()),
            ..Default::default()
        })
    }
}

/// An integer schema bounded by the Rust type's range, written exactly (`u64::MAX` is
/// `18446744073709551615`, not a rounded float).
fn integer_schema_with_bounds(
    min: impl Into<serde_json::Number>,
    max: impl Into<serde_json::Number>,
) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Integer.into()),
        minimum: Some(min.into()),
        maximum: Some(max.into()),
        ..Default::default()
    }
}

/// `schema` with the `format` the generator's [`NumberFormats`] give the number type: `openapi`
/// (none when the vocabulary has none for it) or `schemars`.
fn with_number_format(
    mut schema: JsonSchema,
    generator: &SchemaGenerator,
    openapi: Option<&str>,
    schemars: &str,
) -> JsonSchema {
    schema.format = match generator.settings.number_formats {
        None => None,
        Some(NumberFormats::OpenApi) => openapi.map(str::to_string),
        Some(NumberFormats::Schemars) => Some(schemars.to_string()),
    };
    schema
}

/// [`ToJsonSchema`] for an integer type: its exact range, and its `format` under
/// [`ReverseCodeGenSettings::number_formats`].
macro_rules! integer_schema {
    ($type:ty, $openapi:expr, $schemars:literal) => {
        impl ToJsonSchema for $type {
            fn json_schema() -> ReverseCodeGenResult {
                Ok(integer_schema_with_bounds(<$type>::MIN, <$type>::MAX))
            }

            fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
                with_number_format(
                    integer_schema_with_bounds(<$type>::MIN, <$type>::MAX),
                    generator,
                    $openapi,
                    $schemars,
                )
            }
        }
    };
}

integer_schema!(i8, Some("int32"), "int8");
integer_schema!(u8, Some("int32"), "uint8");
integer_schema!(i16, Some("int32"), "int16");
integer_schema!(u16, Some("int32"), "uint16");
integer_schema!(i32, Some("int32"), "int32");
integer_schema!(u32, Some("int64"), "uint32");
integer_schema!(i64, Some("int64"), "int64");
integer_schema!(u64, None, "uint64");

/// A number schema bounded by the Rust type's finite range.
fn number_schema_with_bounds(min: f64, max: f64) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Number.into()),
        minimum: serde_json::Number::from_f64(min),
        maximum: serde_json::Number::from_f64(max),
        ..Default::default()
    }
}

impl ToJsonSchema for f32 {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(number_schema_with_bounds(
            f64::from(f32::MIN),
            f64::from(f32::MAX),
        ))
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        with_number_format(
            number_schema_with_bounds(f64::from(f32::MIN), f64::from(f32::MAX)),
            generator,
            Some("float"),
            "float",
        )
    }
}

impl ToJsonSchema for f64 {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(number_schema_with_bounds(f64::MIN, f64::MAX))
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        with_number_format(
            number_schema_with_bounds(f64::MIN, f64::MAX),
            generator,
            Some("double"),
            "double",
        )
    }
}

/// `null`: the JSON form of `()`, which forward codegen emits for a `null` branch of a union.
impl ToJsonSchema for () {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(null_schema())
    }
}

/// The schema `{"type": "null"}`.
fn null_schema() -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Null.into()),
        ..Default::default()
    }
}

/// `schema` widened to also accept `null`.
///
/// A schema that only constrains by `type` (no `$ref`, `enum`, `const`, `allOf`, `anyOf` or
/// `oneOf`, any of which would still reject `null`) gets `null` added to its type set. The empty
/// schema already accepts `null` and is returned unchanged. Any other schema becomes
/// `{"anyOf": [schema, {"type": "null"}]}`.
fn nullable(schema: JsonSchema) -> JsonSchema {
    if schema == JsonSchema::default() {
        return schema;
    }
    let only_typed: bool = schema.ref_.is_none()
        && schema.enum_values.is_none()
        && schema.const_value.is_none()
        && schema.all_of.is_none()
        && schema.any_of.is_none()
        && schema.one_of.is_none();
    match schema.type_ {
        Some(types) if only_typed => JsonSchema {
            type_: Some(types.with(JsonType::Null)),
            ..schema
        },
        _ => JsonSchema {
            any_of: Some(vec![schema.into(), null_schema().into()]),
            ..Default::default()
        },
    }
}

/// A nullable `T`: `T`'s schema widened to accept `null` (see [`nullable`]).
///
/// The derive strips one `Option` from a struct field to mean "not required", so this impl is
/// reached where `Option` means `null` is allowed: nested (`Vec<Option<T>>`, an
/// `Option<Option<T>>` field) or on a field marked `#[json_schema(required)]`. Generated code
/// uses [`Nullable`](crate::Nullable) for optional nullable fields instead.
impl<T: ToJsonSchema> ToJsonSchema for Option<T> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        nullable(T::json_schema_with(generator))
    }
}

impl<T: ToJsonSchema> ToJsonSchema for crate::Nullable<T> {
    /// `T`'s schema with `null` allowed, as for `Option<T>`; a `Nullable` field is optional.
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        nullable(T::json_schema_with(generator))
    }
}

impl<T: ToJsonSchema> ToJsonSchema for Vec<T> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Array.into()),
            items: Some(T::json_schema_with(generator).into()),
            ..Default::default()
        }
    }
}

/// The schema of a set of `T`: an array of `T` with `uniqueItems`.
fn set_schema<T: ToJsonSchema>(generator: &mut SchemaGenerator) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Array.into()),
        items: Some(T::json_schema_with(generator).into()),
        unique_items: Some(true),
        ..Default::default()
    }
}

impl<T: ToJsonSchema, S> ToJsonSchema for std::collections::HashSet<T, S> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        set_schema::<T>(generator)
    }
}

impl<T: ToJsonSchema> ToJsonSchema for BTreeSet<T> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        set_schema::<T>(generator)
    }
}

#[cfg(feature = "indexmap")]
impl<T: ToJsonSchema, S> ToJsonSchema for indexmap::IndexSet<T, S> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        set_schema::<T>(generator)
    }
}

/// The schema of a map from strings to `V`: an object whose every value is a `V`.
fn map_schema<V: ToJsonSchema>(generator: &mut SchemaGenerator) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Object.into()),
        additional_properties: Some(V::json_schema_with(generator).into()),
        ..Default::default()
    }
}

impl<V: ToJsonSchema> ToJsonSchema for BTreeMap<String, V> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        map_schema::<V>(generator)
    }
}

impl<V: ToJsonSchema, S> ToJsonSchema for std::collections::HashMap<String, V, S> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        map_schema::<V>(generator)
    }
}

#[cfg(feature = "indexmap")]
impl<V: ToJsonSchema, S> ToJsonSchema for indexmap::IndexMap<String, V, S> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        map_schema::<V>(generator)
    }
}

impl<T: ToJsonSchema> ToJsonSchema for Box<T> {
    fn json_schema() -> ReverseCodeGenResult {
        root_schema_for::<Self>().map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        T::json_schema_with(generator)
    }

    fn json_schema_flattened(generator: &mut SchemaGenerator) -> JsonSchema {
        T::json_schema_flattened(generator)
    }

    fn json_schema_flattened_keys(
        visiting: &mut Vec<&'static str>,
    ) -> derive_support::FlattenedKeys {
        T::json_schema_flattened_keys(visiting)
    }
}

/// Minimal hand-written struct implementing [`ToJsonSchema`] (used to validate trait shape).
#[derive(Debug, Clone)]
pub struct HandWrittenExample;

impl ToJsonSchema for HandWrittenExample {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema {
            type_: Some(JsonType::Object.into()),
            title: Some("HandWrittenExample".to_string()),
            ..Default::default()
        })
    }
}

/// The schema object `json` holds, for a type whose schema is written out as JSON (see
/// [`schema_marker!`](crate::schema_marker)).
///
/// # Errors
///
/// [`ReverseCodeGenError::InvalidSchema`] when `json` is not a JSON Schema object.
pub fn schema_from_json(json: &str) -> ReverseCodeGenResult {
    serde_json::from_str::<JsonSchema>(json).map_err(|error: serde_json::Error| {
        vec![ReverseCodeGenError::InvalidSchema {
            json: json.to_string(),
            reason: error.to_string(),
        }]
    })
}

/// A unit type whose [`ToJsonSchema`] is the schema written out as JSON: generated code names
/// it in `#[json_schema(with = "...")]` for a field of a type converted from that schema
/// (`CodeGenSettings::convert`), which has no impl of the crate's trait of its own.
///
/// ```
/// use json_schema_rs::ToJsonSchema;
///
/// json_schema_rs::schema_marker!(Decimal, r#"{"type":"string","format":"decimal"}"#);
///
/// let expected: serde_json::Value = serde_json::json!({"type": "string", "format": "decimal"});
/// let actual: serde_json::Value =
///     serde_json::to_value(Decimal::json_schema().unwrap()).unwrap();
/// assert_eq!(expected, actual);
/// ```
#[macro_export]
macro_rules! schema_marker {
    ($name:ident, $json:literal) => {
        /// The JSON Schema of a converted type, for `ToJsonSchema`.
        pub struct $name;

        impl $crate::ToJsonSchema for $name {
            fn json_schema() -> $crate::ReverseCodeGenResult {
                $crate::reverse_code_gen::schema_from_json($json)
            }
        }
    };
}

/// A string with `format`.
fn formatted_string(format: &str) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::String.into()),
        format: Some(format.to_string()),
        ..Default::default()
    }
}

#[cfg(feature = "uuid")]
impl ToJsonSchema for uuid::Uuid {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(formatted_string("uuid"))
    }
}

/// Any time zone: `chrono` serializes every `DateTime` as RFC 3339 with its offset.
#[cfg(feature = "chrono")]
impl<Tz: chrono::TimeZone> ToJsonSchema for chrono::DateTime<Tz> {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(formatted_string("date-time"))
    }
}

#[cfg(feature = "chrono")]
impl ToJsonSchema for chrono::NaiveDate {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(formatted_string("date"))
    }
}

impl ToJsonSchema for std::net::Ipv4Addr {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(formatted_string("ipv4"))
    }
}

impl ToJsonSchema for std::net::Ipv6Addr {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(formatted_string("ipv6"))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GeneratedSchema, GeneratedSchemaResult, HandWrittenContainers, MetaSchema, ModelAliases,
        NumberFormats, ReverseCodeGenError, ReverseCodeGenResult, ReverseCodeGenSettings,
        SchemaGenerator, TargetDialect, ToJsonSchema, alias_resolver, declares_identifier,
        derive_support, escape_pointer_token, fragment_to_pointer, is_draft_4_to_7,
        pointer_to_fragment, root_schema_for,
    };
    use crate::json_schema::{JsonSchema, JsonType, Schema, SpecVersion, TypeSet};
    use std::collections::{BTreeMap, BTreeSet};

    /// The `$schema` of a root document written with the default settings.
    const SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

    /// `result` with the schema serialized to JSON text.
    fn serialized<S: serde::Serialize>(
        result: Result<S, Vec<ReverseCodeGenError>>,
    ) -> Result<String, Vec<ReverseCodeGenError>> {
        result.map(|schema: S| serde_json::to_string(&schema).expect("serialize"))
    }

    #[test]
    fn string_json_schema() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = String::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn bool_json_schema() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            type_: Some(JsonType::Boolean.into()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = bool::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn serde_json_value_json_schema_is_empty_schema() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema::default());
        let actual: ReverseCodeGenResult = serde_json::Value::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn vec_of_serde_json_value_serializes_items_as_empty_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"array","items":{}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Vec::<serde_json::Value>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_string_json_schema_adds_null_to_type() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":["null","string"]}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Option::<String>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_option_string_json_schema_adds_null_once() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":["null","string"]}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Option::<Option<String>>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_serde_json_value_json_schema_stays_empty_schema() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            ..JsonSchema::default()
        });
        let actual: ReverseCodeGenResult = Option::<serde_json::Value>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unit_json_schema_is_null_type() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"null"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(<()>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn vec_option_string_json_schema_has_nullable_items() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"array","items":{"type":["null","string"]}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Vec::<Option<String>>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_of_ref_json_schema_is_any_of_with_null() {
        let expected: JsonSchema = JsonSchema {
            any_of: Some(vec![ref_to("Named").into(), null_type_schema().into()]),
            ..Default::default()
        };
        let actual: JsonSchema = super::nullable(ref_to("Named"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_of_enum_json_schema_is_any_of_with_null() {
        let enum_schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            enum_values: Some(vec![serde_json::json!("a"), serde_json::json!("b")]),
            ..Default::default()
        };
        let expected: JsonSchema = JsonSchema {
            any_of: Some(vec![enum_schema.clone().into(), null_type_schema().into()]),
            ..Default::default()
        };
        let actual: JsonSchema = super::nullable(enum_schema);
        assert_eq!(expected, actual);
    }

    fn null_type_schema() -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Null.into()),
            ..Default::default()
        }
    }

    #[test]
    fn i64_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(
            r#"{"type":"integer","minimum":-9223372036854775808,"maximum":9223372036854775807}"#
                .to_string(),
        );
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(i64::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_i64_json_schema_adds_null_to_type() {
        let expected: ReverseCodeGenResult =
            i64::json_schema().map(|schema: JsonSchema| JsonSchema {
                schema: Some(SCHEMA_2020_12.to_string()),
                type_: Some(TypeSet::from(JsonType::Integer).with(JsonType::Null)),
                ..schema
            });
        let actual: ReverseCodeGenResult = Option::<i64>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn i32_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":-2147483648,"maximum":2147483647}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(i32::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn u32_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":0,"maximum":4294967295}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(u32::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn u64_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":0,"maximum":18446744073709551615}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(u64::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn i8_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":-128,"maximum":127}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(i8::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn u8_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":0,"maximum":255}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(u8::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn i16_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":-32768,"maximum":32767}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(i16::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn u16_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":0,"maximum":65535}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(u16::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn f64_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(
            r#"{"type":"number","minimum":-1.7976931348623157e+308,"maximum":1.7976931348623157e+308}"#
                .to_string(),
        );
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(f64::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_f64_json_schema_adds_null_to_type() {
        let expected: ReverseCodeGenResult =
            f64::json_schema().map(|schema: JsonSchema| JsonSchema {
                schema: Some(SCHEMA_2020_12.to_string()),
                type_: Some(TypeSet::from(JsonType::Number).with(JsonType::Null)),
                ..schema
            });
        let actual: ReverseCodeGenResult = Option::<f64>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn f32_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(
            r#"{"type":"number","minimum":-3.4028234663852886e+38,"maximum":3.4028234663852886e+38}"#
                .to_string(),
        );
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(f32::json_schema());
        assert_eq!(expected, actual);
    }

    fn hand_written_example_schema() -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            title: Some("HandWrittenExample".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn hand_written_example_json_schema() {
        let expected: ReverseCodeGenResult = Ok(hand_written_example_schema());
        let actual: ReverseCodeGenResult = super::HandWrittenExample::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn vec_string_json_schema() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(string_schema().into()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = Vec::<String>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn vec_i64_json_schema() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(super::integer_schema_with_bounds(i64::MIN, i64::MAX).into()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = Vec::<i64>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn option_vec_string_json_schema_adds_null_to_type() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":["array","null"],"items":{"type":"string"}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Option::<Vec<String>>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn hash_set_string_json_schema_has_unique_items_true() {
        use std::collections::HashSet;
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(string_schema().into()),
            unique_items: Some(true),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = HashSet::<String>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn btree_set_string_json_schema_has_unique_items_true() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(string_schema().into()),
            unique_items: Some(true),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = BTreeSet::<String>::json_schema();
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "indexmap")]
    #[test]
    fn index_set_string_json_schema_has_unique_items_true() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(string_schema().into()),
            unique_items: Some(true),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = indexmap::IndexSet::<String>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn btree_map_json_schema_serializes_value_schema_as_additional_properties() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","additionalProperties":{"type":"string"}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(BTreeMap::<String, String>::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn vec_string_json_schema_has_unique_items_none() {
        let expected: Result<Option<bool>, Vec<ReverseCodeGenError>> = Ok(None);
        let actual: Result<Option<bool>, Vec<ReverseCodeGenError>> =
            Vec::<String>::json_schema().map(|schema: JsonSchema| schema.unique_items);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "uuid")]
    #[test]
    fn uuid_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string","format":"uuid"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(uuid::Uuid::json_schema());
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "chrono")]
    #[test]
    fn fixed_offset_date_time_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string","format":"date-time"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(chrono::DateTime::<chrono::FixedOffset>::json_schema());
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "chrono")]
    #[test]
    fn utc_date_time_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string","format":"date-time"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(chrono::DateTime::<chrono::Utc>::json_schema());
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "chrono")]
    #[test]
    fn naive_date_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string","format":"date"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(chrono::NaiveDate::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_addr_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string","format":"ipv4"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(std::net::Ipv4Addr::json_schema());
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_addr_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string","format":"ipv6"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(std::net::Ipv6Addr::json_schema());
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "uuid")]
    #[test]
    fn option_uuid_json_schema_adds_null_to_type() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":["null","string"],"format":"uuid"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Option::<uuid::Uuid>::json_schema());
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "uuid")]
    #[test]
    fn vec_uuid_json_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"array","items":{"type":"string","format":"uuid"}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(Vec::<uuid::Uuid>::json_schema());
        assert_eq!(expected, actual);
    }

    fn ref_to(name: &str) -> JsonSchema {
        JsonSchema {
            ref_: Some(format!("#/$defs/{name}")),
            ..Default::default()
        }
    }

    fn string_schema() -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::String.into()),
            ..Default::default()
        }
    }

    fn integer_schema() -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Integer.into()),
            ..Default::default()
        }
    }

    fn object_schema(properties: &[(&str, JsonSchema)]) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: properties
                .iter()
                .map(|(key, schema)| ((*key).to_string(), schema.clone().into()))
                .collect(),
            ..Default::default()
        }
    }

    fn defs(entries: &[(&str, JsonSchema)]) -> BTreeMap<String, Schema> {
        entries
            .iter()
            .map(|(key, schema)| ((*key).to_string(), schema.clone().into()))
            .collect()
    }

    /// A standalone schema `{"$ref": "#/$defs/<name>", "$defs": {"<name>": body}}`, as a
    /// hand-written `json_schema()` might return.
    fn standalone_with_def(name: &str, body: JsonSchema) -> JsonSchema {
        JsonSchema {
            defs: Some(defs(&[(name, body)])),
            ..ref_to(name)
        }
    }

    #[test]
    fn named_subschema_returns_ref_and_registers_body() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema =
            generator.named_subschema("a::Name", "Name", |_| string_schema());
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Name", string_schema())])),
            ..ref_to("Name")
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn named_subschema_builds_each_schema_id_once() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let mut builds: u32 = 0;
        let _: JsonSchema = generator.named_subschema("a::Name", "Name", |_| {
            builds += 1;
            string_schema()
        });
        let _: JsonSchema = generator.named_subschema("a::Name", "Name", |_| {
            builds += 1;
            string_schema()
        });
        let expected: u32 = 1;
        let actual: u32 = builds;
        assert_eq!(expected, actual);
    }

    #[test]
    fn named_subschema_builds_same_name_with_different_schema_ids_separately() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let mut builds: u32 = 0;
        let _: JsonSchema = generator.named_subschema("a::Name", "Name", |_| {
            builds += 1;
            string_schema()
        });
        let _: JsonSchema = generator.named_subschema("b::Name", "Name", |_| {
            builds += 1;
            integer_schema()
        });
        let expected: u32 = 2;
        let actual: u32 = builds;
        assert_eq!(expected, actual);
    }

    #[test]
    fn named_subschema_returns_ref_for_pending_schema_id_without_building() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema =
            generator.named_subschema("a::Node", "Node", |generator: &mut SchemaGenerator| {
                JsonSchema {
                    items: Some(
                        generator
                            .named_subschema("a::Node", "Node", |_| {
                                panic!("a pending schema id must not be rebuilt")
                            })
                            .into(),
                    ),
                    ..Default::default()
                }
            });
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[(
                "Node",
                JsonSchema {
                    items: Some(ref_to("Node").into()),
                    ..Default::default()
                },
            )])),
            ..ref_to("Node")
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn same_name_different_schema_ids_are_all_suffixed_in_schema_id_order() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let second: JsonSchema = generator.named_subschema("b::Name", "Name", |_| integer_schema());
        let first: JsonSchema = generator.named_subschema("a::Name", "Name", |_| string_schema());
        let body: JsonSchema = object_schema(&[("first", first), ("second", second)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("Name0", string_schema()),
                ("Name1", integer_schema()),
            ])),
            ..object_schema(&[("first", ref_to("Name0")), ("second", ref_to("Name1"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn suffixed_names_skip_a_name_already_taken() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let taken: JsonSchema = generator.named_subschema("c::Name0", "Name0", |_| JsonSchema {
            type_: Some(JsonType::Boolean.into()),
            ..Default::default()
        });
        let first: JsonSchema = generator.named_subschema("a::Name", "Name", |_| string_schema());
        let second: JsonSchema = generator.named_subschema("b::Name", "Name", |_| integer_schema());
        let body: JsonSchema =
            object_schema(&[("taken", taken), ("first", first), ("second", second)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Name0",
                    JsonSchema {
                        type_: Some(JsonType::Boolean.into()),
                        ..Default::default()
                    },
                ),
                ("Name1", string_schema()),
                ("Name2", integer_schema()),
            ])),
            ..object_schema(&[
                ("taken", ref_to("Name0")),
                ("first", ref_to("Name1")),
                ("second", ref_to("Name2")),
            ])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_named_root_schema_without_back_reference_has_no_defs() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            ..string_schema()
        });
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_named_root_schema("a::Name", "Name", |_| string_schema())
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_named_root_schema_with_back_reference_also_defines_root() {
        let body: JsonSchema = JsonSchema {
            items: Some(ref_to("Node").into()),
            ..Default::default()
        };
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Node", body.clone())])),
            ..body
        });
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_named_root_schema("a::Node", "Node", |generator: &mut SchemaGenerator| {
                JsonSchema {
                    items: Some(
                        generator
                            .named_subschema("a::Node", "Node", |_| {
                                panic!("a pending schema id must not be rebuilt")
                            })
                            .into(),
                    ),
                    ..Default::default()
                }
            })
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_named_root_schema_root_name_shared_with_nested_type_keeps_nested_unsuffixed() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Name", integer_schema())])),
            ..object_schema(&[("nested", ref_to("Name"))])
        });
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_named_root_schema("a::Name", "Name", |generator: &mut SchemaGenerator| {
                object_schema(&[(
                    "nested",
                    generator.named_subschema("b::Name", "Name", |_| integer_schema()),
                )])
            })
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_named_root_schema_back_referenced_root_shares_name_with_nested_type() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Name0",
                    object_schema(&[("nested", ref_to("Name1")), ("this", ref_to("Name0"))]),
                ),
                ("Name1", integer_schema()),
            ])),
            ..object_schema(&[("nested", ref_to("Name1")), ("this", ref_to("Name0"))])
        });
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_named_root_schema("a::Name", "Name", |generator: &mut SchemaGenerator| {
                let nested: JsonSchema =
                    generator.named_subschema("b::Name", "Name", |_| integer_schema());
                let this: JsonSchema = generator.named_subschema("a::Name", "Name", |_| {
                    panic!("a pending schema id must not be rebuilt")
                });
                object_schema(&[("nested", nested), ("this", this)])
            })
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_defs_and_drops_schema_keyword() {
        let standalone: JsonSchema = JsonSchema {
            schema: Some("https://json-schema.org/draft/2020-12/schema".to_string()),
            ..standalone_with_def("Inner", string_schema())
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            ..standalone_with_def("Inner", string_schema())
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(inlined)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_boolean_def() {
        let standalone: JsonSchema = JsonSchema {
            defs: Some(BTreeMap::from([("Never".to_string(), Schema::Bool(false))])),
            ..ref_to("Never")
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/Never","$defs":{"Never":false}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(inlined));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_schema_keyword_on_resource_root() {
        let standalone: JsonSchema = JsonSchema {
            schema: Some("https://json-schema.org/draft/2020-12/schema".to_string()),
            id: Some("http://example.com/inner".to_string()),
            ..string_schema()
        };
        let expected: JsonSchema = standalone.clone();
        let actual: JsonSchema = SchemaGenerator::default().inline_subschema(standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_embeds_a_resource_with_defs_whole() {
        let standalone: JsonSchema = JsonSchema {
            schema: Some("https://json-schema.org/draft/2020-12/schema".to_string()),
            id: Some("https://example.com/hand".to_string()),
            defs: Some(defs(&[("Str", string_schema())])),
            ..object_schema(&[("x", ref_to("Str"))])
        };
        let expected: ReverseCodeGenResult = Ok(standalone.clone());
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(inlined)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_a_resource_inside_the_standalone_schema_untouched() {
        let resource: JsonSchema = JsonSchema {
            id: Some("https://example.com/resource".to_string()),
            defs: Some(defs(&[("S", string_schema())])),
            ..ref_to("S")
        };
        let resource_def: JsonSchema = JsonSchema {
            id: Some("https://example.com/resource-def".to_string()),
            defs: Some(defs(&[("S", string_schema())])),
            ..ref_to("S")
        };
        let standalone: JsonSchema = JsonSchema {
            defs: Some(defs(&[
                ("S", integer_schema()),
                ("R", resource_def.clone()),
            ])),
            ..object_schema(&[
                ("n", ref_to("S")),
                ("def", ref_to("R")),
                ("resource", resource.clone()),
            ])
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let named: JsonSchema = generator.named_subschema("a::S", "S", |_| string_schema());
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(object_schema(&[("named", named), ("inlined", inlined)]))
            .map(GeneratedSchema::into_schema);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("S0", string_schema()),
                ("S1", integer_schema()),
                ("R", resource_def),
                (
                    "Inlined",
                    object_schema(&[
                        ("n", ref_to("S1")),
                        ("def", ref_to("R")),
                        ("resource", resource),
                    ]),
                ),
            ])),
            ..object_schema(&[("named", ref_to("S0")), ("inlined", ref_to("Inlined"))])
        });
        assert_eq!(expected, actual);
    }

    fn resource_ref(id: &str) -> JsonSchema {
        JsonSchema {
            ref_: Some(id.to_string()),
            ..Default::default()
        }
    }

    fn array_of(items: JsonSchema) -> JsonSchema {
        JsonSchema {
            items: Some(items.into()),
            ..Default::default()
        }
    }

    #[test]
    fn resource_subschema_refers_to_itself_as_hash() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.resource_subschema(
            "a::Node",
            "Node",
            "https://example.com/node",
            |generator: &mut SchemaGenerator| {
                array_of(generator.resource_subschema(
                    "a::Node",
                    "Node",
                    "https://example.com/node",
                    |_| panic!("a pending resource must not be rebuilt"),
                ))
            },
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Node", array_of(resource_ref("#")))])),
            ..ref_to("Node")
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_keeps_named_dependencies_in_its_own_defs() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.resource_subschema(
            "a::Resource",
            "Resource",
            "https://example.com/resource",
            |generator: &mut SchemaGenerator| {
                array_of(generator.named_subschema("a::Leaf", "Leaf", |_| string_schema()))
            },
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[(
                "Resource",
                JsonSchema {
                    defs: Some(defs(&[("Leaf", string_schema())])),
                    ..array_of(ref_to("Leaf"))
                },
            )])),
            ..ref_to("Resource")
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_inside_a_resource_is_embedded_at_the_root_and_referred_to_by_id() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.resource_subschema(
            "a::A",
            "A",
            "https://example.com/a",
            |generator: &mut SchemaGenerator| {
                array_of(
                    generator.resource_subschema("a::B", "B", "https://example.com/b", |_| {
                        string_schema()
                    }),
                )
            },
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("A", array_of(resource_ref("https://example.com/b"))),
                ("B", string_schema()),
            ])),
            ..ref_to("A")
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_refers_to_a_pending_outer_resource_by_its_id() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.resource_subschema(
            "a::A",
            "A",
            "https://example.com/a",
            |generator: &mut SchemaGenerator| {
                array_of(generator.resource_subschema(
                    "a::B",
                    "B",
                    "https://example.com/b",
                    |generator: &mut SchemaGenerator| {
                        array_of(generator.resource_subschema(
                            "a::A",
                            "A",
                            "https://example.com/a",
                            |_| panic!("a pending resource must not be rebuilt"),
                        ))
                    },
                ))
            },
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("A", array_of(resource_ref("https://example.com/b"))),
                ("B", array_of(resource_ref("https://example.com/a"))),
            ])),
            ..ref_to("A")
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_built_inside_a_resource_is_referred_to_from_the_document_by_its_defs_entry()
     {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let via: JsonSchema = generator.resource_subschema(
            "a::A",
            "A",
            "https://example.com/a",
            |generator: &mut SchemaGenerator| {
                array_of(
                    generator.resource_subschema("a::B", "B", "https://example.com/b", |_| {
                        string_schema()
                    }),
                )
            },
        );
        let direct: JsonSchema =
            generator.resource_subschema("a::B", "B", "https://example.com/b", |_| {
                panic!("a built resource must not be rebuilt")
            });
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("A", array_of(resource_ref("https://example.com/b"))),
                ("B", string_schema()),
            ])),
            ..object_schema(&[("via", ref_to("A")), ("direct", ref_to("B"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(object_schema(&[("via", via), ("direct", direct)]))
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_resource_root_schema_refers_to_itself_as_hash_and_stays_out_of_defs() {
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_resource_root_schema(
                "a::Root",
                "Root",
                "https://example.com/root",
                |generator: &mut SchemaGenerator| {
                    array_of(generator.named_subschema(
                        "a::Child",
                        "Child",
                        |generator: &mut SchemaGenerator| {
                            array_of(generator.resource_subschema(
                                "a::Root",
                                "Root",
                                "https://example.com/root",
                                |_| panic!("the pending root must not be rebuilt"),
                            ))
                        },
                    ))
                },
            )
            .map(GeneratedSchema::into_schema);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Child", array_of(resource_ref("#")))])),
            ..array_of(ref_to("Child"))
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_flattens_nested_defs_and_resolves_bare_ref_to_unique_nested_def() {
        let outer: JsonSchema = JsonSchema {
            defs: Some(defs(&[("Inner", string_schema())])),
            ..object_schema(&[("b", ref_to("Inner"))])
        };
        let standalone: JsonSchema = JsonSchema {
            defs: Some(defs(&[("Outer", outer)])),
            ..object_schema(&[("a", ref_to("Outer"))])
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("Inner", string_schema()),
                ("Outer", object_schema(&[("b", ref_to("Inner"))])),
            ])),
            ..object_schema(&[("a", ref_to("Outer"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(inlined)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_resolves_nested_pointer_ref_when_names_conflict() {
        let outer: JsonSchema = JsonSchema {
            defs: Some(defs(&[("Inner", integer_schema())])),
            ..object_schema(&[(
                "b",
                JsonSchema {
                    ref_: Some("#/$defs/Outer/$defs/Inner".to_string()),
                    ..Default::default()
                },
            )])
        };
        let standalone: JsonSchema = JsonSchema {
            defs: Some(defs(&[("Inner", string_schema()), ("Outer", outer)])),
            ..object_schema(&[("a", ref_to("Outer")), ("c", ref_to("Inner"))])
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("Inner0", string_schema()),
                ("Inner1", integer_schema()),
                ("Outer", object_schema(&[("b", ref_to("Inner1"))])),
            ])),
            ..object_schema(&[("a", ref_to("Outer")), ("c", ref_to("Inner0"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(inlined)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_ref_into_a_def_by_pointer_prefix() {
        let standalone: JsonSchema = JsonSchema {
            defs: Some(defs(&[("Inner", object_schema(&[("x", string_schema())]))])),
            ref_: Some("#/$defs/Inner/properties/x".to_string()),
            ..Default::default()
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let _: JsonSchema = generator.named_subschema("a::Inner", "Inner", |_| integer_schema());
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("Inner0", integer_schema()),
                ("Inner1", object_schema(&[("x", string_schema())])),
            ])),
            ref_: Some("#/$defs/Inner1/properties/x".to_string()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(inlined)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_escapes_pointer_tokens_in_def_keys() {
        let standalone: JsonSchema = JsonSchema {
            defs: Some(defs(&[("a/b~c", string_schema())])),
            ref_: Some("#/$defs/a~1b~0c".to_string()),
            ..Default::default()
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("a/b~c", string_schema())])),
            ref_: Some("#/$defs/a~1b~0c".to_string()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(inlined)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_defs_with_conflicting_bodies_are_all_suffixed() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema =
            generator.inline_subschema(standalone_with_def("Inner", string_schema()));
        let second: JsonSchema =
            generator.inline_subschema(standalone_with_def("Inner", integer_schema()));
        let body: JsonSchema = object_schema(&[("first", first), ("second", second)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                ("Inner0", string_schema()),
                ("Inner1", integer_schema()),
            ])),
            ..object_schema(&[("first", ref_to("Inner0")), ("second", ref_to("Inner1"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_defs_with_equal_bodies_from_different_schemas_merge() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema =
            generator.inline_subschema(standalone_with_def("Inner", string_schema()));
        let second: JsonSchema = generator.inline_subschema(JsonSchema {
            type_: Some(JsonType::Array.into()),
            items: Some(ref_to("Inner").into()),
            defs: Some(defs(&[("Inner", string_schema())])),
            ..Default::default()
        });
        let body: JsonSchema = object_schema(&[("first", first), ("second", second)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Inner", string_schema())])),
            ..object_schema(&[
                ("first", ref_to("Inner")),
                (
                    "second",
                    JsonSchema {
                        type_: Some(JsonType::Array.into()),
                        items: Some(ref_to("Inner").into()),
                        ..Default::default()
                    },
                ),
            ])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_def_equal_to_named_type_merges_into_it() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let named: JsonSchema = generator.named_subschema("a::Inner", "Inner", |_| string_schema());
        let hoisted: JsonSchema =
            generator.inline_subschema(standalone_with_def("Inner", string_schema()));
        let body: JsonSchema = object_schema(&[("hoisted", hoisted), ("named", named)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Inner", string_schema())])),
            ..object_schema(&[("hoisted", ref_to("Inner")), ("named", ref_to("Inner"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_defs_merge_transitively_once_their_references_merge() {
        let outer: JsonSchema = object_schema(&[("inner", ref_to("Inner"))]);
        let standalone: JsonSchema = JsonSchema {
            defs: Some(defs(&[
                ("Inner", string_schema()),
                ("Outer", outer.clone()),
            ])),
            ..ref_to("Outer")
        };
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema = generator.inline_subschema(standalone.clone());
        let second: JsonSchema = generator.inline_subschema(JsonSchema {
            title: Some("Second".to_string()),
            ..standalone
        });
        let body: JsonSchema = object_schema(&[("first", first), ("second", second)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Inner", string_schema()), ("Outer", outer)])),
            ..object_schema(&[
                ("first", ref_to("Outer")),
                (
                    "second",
                    JsonSchema {
                        title: Some("Second".to_string()),
                        ..ref_to("Outer")
                    },
                ),
            ])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inlining_an_equal_recursive_schema_twice_reuses_its_definitions() {
        let standalone: JsonSchema =
            standalone_with_def("List", object_schema(&[("next", ref_to("List"))]));
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema = generator.inline_subschema(standalone.clone());
        let second: JsonSchema = generator.inline_subschema(standalone);
        let body: JsonSchema = object_schema(&[("first", first), ("second", second)]);
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[(
                "List",
                object_schema(&[("next", ref_to("List"))]),
            )])),
            ..object_schema(&[("first", ref_to("List")), ("second", ref_to("List"))])
        });
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(body)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_root_schema_without_defs_leaves_defs_none() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            ..string_schema()
        });
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_root_schema(string_schema())
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_schema_id_is_the_type_name() {
        let expected: &str = std::any::type_name::<String>();
        let actual: &str = String::schema_id();
        assert_eq!(expected, actual);
    }

    #[test]
    fn vec_of_named_type_root_schema_has_defs() {
        struct Named;
        impl ToJsonSchema for Named {
            fn json_schema() -> ReverseCodeGenResult {
                root_schema_for::<Self>().map(GeneratedSchema::into_schema)
            }

            fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
                generator.named_subschema("a::Named", "Named", |_| string_schema())
            }
        }
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(ref_to("Named").into()),
            defs: Some(defs(&[("Named", string_schema())])),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = Vec::<Named>::json_schema();
        assert_eq!(expected, actual);
    }

    #[test]
    fn hand_written_impl_inlines_through_default_json_schema_with() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            type_: Some(JsonType::Array.into()),
            items: Some(hand_written_example_schema().into()),
            ..Default::default()
        });
        let actual: ReverseCodeGenResult = Vec::<super::HandWrittenExample>::json_schema();
        assert_eq!(expected, actual);
    }

    /// The body of a derived type with `$id`: `schema` carrying that `$id`.
    fn with_id(id: &str, schema: JsonSchema) -> JsonSchema {
        JsonSchema {
            id: Some(id.to_string()),
            ..schema
        }
    }

    /// One derived type with `$id` in a cycle: `(schema_id, name, id, property)`.
    type CycleMember<'a> = (&'a str, &'a str, &'a str, &'a str);

    /// Returns the ref to `members[index]`, building it (once) as an object whose `property`
    /// refers to the next member, so the last member refers back to the first.
    fn cycle_member(
        generator: &mut SchemaGenerator,
        members: &[CycleMember<'_>],
        index: usize,
    ) -> JsonSchema {
        let (schema_id, name, id, property): CycleMember<'_> = members[index];
        generator.resource_subschema(schema_id, name, id, |generator: &mut SchemaGenerator| {
            let next: JsonSchema = cycle_member(generator, members, (index + 1) % members.len());
            with_id(id, object_schema(&[(property, next)]))
        })
    }

    /// The root schema of a document without `$id` whose property `property` refers to the
    /// first of `members`.
    fn cycle_document(property: &str, members: &[CycleMember<'_>]) -> ReverseCodeGenResult {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema = cycle_member(&mut generator, members, 0);
        generator
            .into_root_schema(object_schema(&[(property, first)]))
            .map(GeneratedSchema::into_schema)
    }

    /// Why `id` is not a URI reference, as the generator reports it.
    fn invalid_id_reason(id: &str) -> String {
        super::resource_uri::place(&super::resource_uri::placeholder_bases(1), id)
            .expect_err("not a URI reference")
    }

    #[test]
    fn ref_between_absolute_ids_is_the_id_as_written() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Ping",
                    with_id(
                        "https://example.com/schemas/ping.json",
                        object_schema(&[(
                            "pong",
                            resource_ref("https://example.com/schemas/pong.json"),
                        )]),
                    ),
                ),
                (
                    "Pong",
                    with_id(
                        "https://example.com/schemas/pong.json",
                        object_schema(&[(
                            "ping",
                            resource_ref("https://example.com/schemas/ping.json"),
                        )]),
                    ),
                ),
            ])),
            ..object_schema(&[("ping", ref_to("Ping"))])
        });
        let actual: ReverseCodeGenResult = cycle_document(
            "ping",
            &[
                (
                    "a::Ping",
                    "Ping",
                    "https://example.com/schemas/ping.json",
                    "pong",
                ),
                (
                    "a::Pong",
                    "Pong",
                    "https://example.com/schemas/pong.json",
                    "ping",
                ),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_from_a_relative_id_to_an_absolute_id_is_the_id_as_written() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Ping",
                    with_id(
                        "a/ping.json",
                        object_schema(&[("pong", resource_ref("https://example.com/pong"))]),
                    ),
                ),
                ("Pong", with_id("https://example.com/pong", string_schema())),
            ])),
            ..object_schema(&[("ping", ref_to("Ping"))])
        });
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let ping: JsonSchema = generator.resource_subschema(
            "a::Ping",
            "Ping",
            "a/ping.json",
            |generator: &mut SchemaGenerator| {
                let pong: JsonSchema = generator.resource_subschema(
                    "a::Pong",
                    "Pong",
                    "https://example.com/pong",
                    |_| with_id("https://example.com/pong", string_schema()),
                );
                with_id("a/ping.json", object_schema(&[("pong", pong)]))
            },
        );
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(object_schema(&[("ping", ping)]))
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_between_relative_ids_in_the_same_directory_is_the_id_as_written() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "A",
                    with_id("a.json", object_schema(&[("b", resource_ref("b.json"))])),
                ),
                (
                    "B",
                    with_id("b.json", object_schema(&[("a", resource_ref("a.json"))])),
                ),
            ])),
            ..object_schema(&[("a", ref_to("A"))])
        });
        let actual: ReverseCodeGenResult = cycle_document(
            "a",
            &[("a::A", "A", "a.json", "b"), ("a::B", "B", "b.json", "a")],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn ref_between_relative_ids_in_different_directories_is_the_relative_path() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Ping",
                    with_id(
                        "a/ping.json",
                        object_schema(&[("pong", resource_ref("../pong.json"))]),
                    ),
                ),
                (
                    "Pong",
                    with_id(
                        "pong.json",
                        object_schema(&[("ping", resource_ref("a/ping.json"))]),
                    ),
                ),
            ])),
            ..object_schema(&[("ping", ref_to("Ping"))])
        });
        let actual: ReverseCodeGenResult = cycle_document(
            "ping",
            &[
                ("a::Ping", "Ping", "a/ping.json", "pong"),
                ("a::Pong", "Pong", "pong.json", "ping"),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_id_referred_to_from_an_absolute_id_is_copied_into_the_referrers_defs() {
        let pong: JsonSchema = with_id(
            "pong.json",
            object_schema(&[("ping", resource_ref("https://example.com/ping"))]),
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[(
                "Ping",
                JsonSchema {
                    defs: Some(defs(&[("Pong", pong)])),
                    ..with_id(
                        "https://example.com/ping",
                        object_schema(&[("pong", resource_ref("pong.json"))]),
                    )
                },
            )])),
            ..object_schema(&[("ping", ref_to("Ping"))])
        });
        let actual: ReverseCodeGenResult = cycle_document(
            "ping",
            &[
                ("a::Ping", "Ping", "https://example.com/ping", "pong"),
                ("a::Pong", "Pong", "pong.json", "ping"),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_id_referred_to_from_the_root_and_an_absolute_id_gets_a_copy_in_each() {
        let pong_copy: JsonSchema = with_id(
            "pong.json",
            object_schema(&[("ping", resource_ref("https://example.com/ping"))]),
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Ping",
                    JsonSchema {
                        defs: Some(defs(&[("Pong", pong_copy.clone())])),
                        ..with_id(
                            "https://example.com/ping",
                            object_schema(&[("pong", resource_ref("pong.json"))]),
                        )
                    },
                ),
                ("Pong", pong_copy),
            ])),
            ..object_schema(&[("ping", ref_to("Ping")), ("pong", ref_to("Pong"))])
        });
        let members: [CycleMember<'_>; 2] = [
            ("a::Ping", "Ping", "https://example.com/ping", "pong"),
            ("a::Pong", "Pong", "pong.json", "ping"),
        ];
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema = cycle_member(&mut generator, &members, 0);
        let second: JsonSchema = cycle_member(&mut generator, &members, 1);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(object_schema(&[("ping", first), ("pong", second)]))
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn absolute_id_root_embeds_relative_ids_once_and_they_refer_back_to_it() {
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[
                (
                    "Ping",
                    with_id(
                        "a/ping.json",
                        object_schema(&[("pong", resource_ref("../pong.json"))]),
                    ),
                ),
                (
                    "Pong",
                    with_id(
                        "pong.json",
                        object_schema(&[
                            ("ping", resource_ref("a/ping.json")),
                            (
                                "root",
                                resource_ref("https://example.com/schemas/root.json"),
                            ),
                        ]),
                    ),
                ),
            ])),
            ..with_id(
                "https://example.com/schemas/root.json",
                object_schema(&[("ping", ref_to("Ping"))]),
            )
        });
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_resource_root_schema(
                "a::Root",
                "Root",
                "https://example.com/schemas/root.json",
                |generator: &mut SchemaGenerator| {
                    let ping: JsonSchema = generator.resource_subschema(
                        "a::Ping",
                        "Ping",
                        "a/ping.json",
                        |generator: &mut SchemaGenerator| {
                            let pong: JsonSchema = generator.resource_subschema(
                                "a::Pong",
                                "Pong",
                                "pong.json",
                                |generator: &mut SchemaGenerator| {
                                    let ping: JsonSchema = generator.resource_subschema(
                                        "a::Ping",
                                        "Ping",
                                        "a/ping.json",
                                        |_| panic!("a pending resource must not be rebuilt"),
                                    );
                                    let root: JsonSchema = generator.resource_subschema(
                                        "a::Root",
                                        "Root",
                                        "https://example.com/schemas/root.json",
                                        |_| panic!("the pending root must not be rebuilt"),
                                    );
                                    with_id(
                                        "pong.json",
                                        object_schema(&[("ping", ping), ("root", root)]),
                                    )
                                },
                            );
                            with_id("a/ping.json", object_schema(&[("pong", pong)]))
                        },
                    );
                    with_id(
                        "https://example.com/schemas/root.json",
                        object_schema(&[("ping", ping)]),
                    )
                },
            )
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    /// The root schema of a document whose properties refer to the derived types `nodes`
    /// (`(schema_id, id, body)`, all named `Node`), by schema id.
    fn nodes_document(nodes: &[(&str, &str, JsonSchema)]) -> ReverseCodeGenResult {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let properties: Vec<(&str, JsonSchema)> = nodes
            .iter()
            .map(|(schema_id, id, body)| {
                let reference: JsonSchema =
                    generator.resource_subschema(schema_id, "Node", id, |_| body.clone());
                (*schema_id, reference)
            })
            .collect();
        generator
            .into_root_schema(object_schema(&properties))
            .map(GeneratedSchema::into_schema)
    }

    #[test]
    fn identical_resources_whose_ids_resolve_to_one_uri_merge() {
        let node: JsonSchema = with_id(
            "node.json",
            JsonSchema {
                type_: Some(JsonType::Array.into()),
                ..array_of(resource_ref("#"))
            },
        );
        let expected: ReverseCodeGenResult = Ok(JsonSchema {
            schema: Some(SCHEMA_2020_12.to_string()),
            defs: Some(defs(&[("Node", node.clone())])),
            ..object_schema(&[("a::Node", ref_to("Node")), ("b::Node", ref_to("Node"))])
        });
        let actual: ReverseCodeGenResult = nodes_document(&[
            ("a::Node", "node.json", node.clone()),
            ("b::Node", "node.json", node),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn differing_resources_whose_ids_resolve_to_one_uri_are_each_an_error() {
        let expected: ReverseCodeGenResult = Err(vec![
            ReverseCodeGenError::DuplicateResourceId {
                first: "a::Node".to_string(),
                first_id: "node.json".to_string(),
                second: "b::Node".to_string(),
                second_id: "./node.json".to_string(),
            },
            ReverseCodeGenError::DuplicateResourceId {
                first: "a::Node".to_string(),
                first_id: "node.json".to_string(),
                second: "c::Node".to_string(),
                second_id: "x/../node.json".to_string(),
            },
        ]);
        let actual: ReverseCodeGenResult = nodes_document(&[
            (
                "a::Node",
                "node.json",
                with_id("node.json", string_schema()),
            ),
            (
                "b::Node",
                "./node.json",
                with_id("./node.json", integer_schema()),
            ),
            (
                "c::Node",
                "x/../node.json",
                with_id("x/../node.json", array_of(string_schema())),
            ),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_id_that_is_not_a_uri_reference_is_an_error() {
        let expected: ReverseCodeGenResult = Err(vec![ReverseCodeGenError::InvalidResourceId {
            schema_id: "a::Node".to_string(),
            id: "not a uri".to_string(),
            reason: invalid_id_reason("not a uri"),
        }]);
        let actual: ReverseCodeGenResult = nodes_document(&[(
            "a::Node",
            "not a uri",
            with_id("not a uri", string_schema()),
        )]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_id_that_is_not_a_uri_reference_is_an_error() {
        let expected: ReverseCodeGenResult = Err(vec![ReverseCodeGenError::InvalidResourceId {
            schema_id: "a::Root".to_string(),
            id: "not a uri".to_string(),
            reason: invalid_id_reason("not a uri"),
        }]);
        let actual: ReverseCodeGenResult = SchemaGenerator::default()
            .into_resource_root_schema("a::Root", "Root", "not a uri", |_| {
                with_id("not a uri", string_schema())
            })
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    fn reported_error() -> ReverseCodeGenError {
        ReverseCodeGenError::InvalidResourceId {
            schema_id: "a::Reported".to_string(),
            id: "reported".to_string(),
            reason: "reported by hand".to_string(),
        }
    }

    #[test]
    fn into_root_schema_returns_reported_errors() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        generator.report_errors(vec![reported_error()]);
        let expected: ReverseCodeGenResult = Err(vec![reported_error()]);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(string_schema())
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_root_schema_returns_reported_errors_before_resource_errors() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        generator.report_errors(vec![reported_error()]);
        let reference: JsonSchema =
            generator.resource_subschema("a::Node", "Node", "not a uri", |_| {
                with_id("not a uri", string_schema())
            });
        let expected: ReverseCodeGenResult = Err(vec![
            reported_error(),
            ReverseCodeGenError::InvalidResourceId {
                schema_id: "a::Node".to_string(),
                id: "not a uri".to_string(),
                reason: invalid_id_reason("not a uri"),
            },
        ]);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn hand_written_impl_errors_are_returned_through_a_container() {
        struct Failing;
        impl ToJsonSchema for Failing {
            fn json_schema() -> ReverseCodeGenResult {
                Err(vec![reported_error()])
            }
        }
        let expected: ReverseCodeGenResult = Err(vec![reported_error()]);
        let actual: ReverseCodeGenResult = Vec::<Failing>::json_schema();
        assert_eq!(expected, actual);
    }

    // --- ReverseCodeGenSettings: dialect, layout, meta schema, number formats ---

    /// `settings` applied to `{"properties": {"a": <ref to A>}}` plus `extensions`, with `A` a
    /// string type, serialized.
    fn written(
        settings: ReverseCodeGenSettings,
        extensions: BTreeMap<String, serde_json::Value>,
    ) -> Result<String, Vec<ReverseCodeGenError>> {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| string_schema());
        let body: JsonSchema = JsonSchema {
            extensions,
            ..object_schema(&[("a", reference)])
        };
        serialized(generator.into_root_schema(body))
    }

    /// `settings` applied to a bare string schema, serialized.
    fn written_string(
        settings: ReverseCodeGenSettings,
    ) -> Result<String, Vec<ReverseCodeGenError>> {
        serialized(SchemaGenerator::new(settings).into_root_schema(string_schema()))
    }

    fn settings_for(dialect: TargetDialect) -> ReverseCodeGenSettings {
        ReverseCodeGenSettings {
            dialect: Some(dialect),
            ..ReverseCodeGenSettings::default()
        }
    }

    #[test]
    fn default_settings_write_2020_12_with_defs() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","$defs":{"A":{"type":"string"}},"properties":{"a":{"$ref":"#/$defs/A"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written(ReverseCodeGenSettings::default(), BTreeMap::new());
        assert_eq!(expected, actual);
    }

    #[test]
    fn draft_07_writes_definitions_and_its_schema_uri() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"A":{"type":"string"}},"properties":{"a":{"$ref":"#/definitions/A"}},"type":"object"}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written(settings_for(TargetDialect::Draft07), BTreeMap::new());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_writes_components_schemas_and_no_schema_uri() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"type":"object","properties":{"a":{"$ref":"#/components/schemas/A"}},"components":{"schemas":{"A":{"type":"string"}}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written(settings_for(TargetDialect::OpenApi31), BTreeMap::new());
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_without_definitions_still_has_no_schema_uri() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written_string(settings_for(TargetDialect::OpenApi30));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_custom_definitions_path_places_the_definitions_and_their_refs() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"a":{"$ref":"#/x/y/A"}},"x":{"y":{"A":{"type":"string"}}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("/x/y".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            BTreeMap::new(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_ignores_one_leading_hash_and_one_trailing_slash() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"a":{"$ref":"#/x/A"}},"x":{"A":{"type":"string"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("#/x/".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            BTreeMap::new(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_token_is_unescaped_for_the_key_and_kept_escaped_in_refs() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"a":{"$ref":"#/a~1b/A"}},"a/b":{"A":{"type":"string"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("/a~1b".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            BTreeMap::new(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_definitions_key_is_a_valid_path_in_2020_12() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","definitions":{"A":{"type":"string"}},"properties":{"a":{"$ref":"#/definitions/A"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("/definitions".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            BTreeMap::new(),
        );
        assert_eq!(expected, actual);
    }

    /// The error of the one invalid `path` for `dialect`.
    fn invalid_path(dialect: Option<TargetDialect>, path: &str) -> Vec<ReverseCodeGenError> {
        written(
            ReverseCodeGenSettings {
                dialect,
                definitions_path: Some(path.to_string()),
                ..ReverseCodeGenSettings::default()
            },
            BTreeMap::new(),
        )
        .expect_err("the path is invalid")
    }

    fn invalid_path_error(path: &str, reason: &str) -> Vec<ReverseCodeGenError> {
        vec![ReverseCodeGenError::InvalidDefinitionsPath {
            path: path.to_string(),
            reason: reason.to_string(),
        }]
    }

    #[test]
    fn an_empty_definitions_path_is_invalid() {
        let expected: Vec<Vec<ReverseCodeGenError>> = vec![
            invalid_path_error("", "it is empty"),
            invalid_path_error("#", "it is empty"),
            invalid_path_error("/", "it is empty"),
            invalid_path_error("#/", "it is empty"),
        ];
        let actual: Vec<Vec<ReverseCodeGenError>> = ["", "#", "/", "#/"]
            .into_iter()
            .map(|path: &str| invalid_path(None, path))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_must_start_with_a_slash() {
        let expected: Vec<ReverseCodeGenError> =
            invalid_path_error("x/y", "a JSON Pointer starts with `/`");
        let actual: Vec<ReverseCodeGenError> = invalid_path(None, "x/y");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_cannot_have_an_empty_token() {
        let expected: Vec<ReverseCodeGenError> =
            invalid_path_error("/x//y", "it has an empty token");
        let actual: Vec<ReverseCodeGenError> = invalid_path(None, "/x//y");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_cannot_have_a_bad_tilde_escape() {
        let expected: Vec<Vec<ReverseCodeGenError>> = vec![
            invalid_path_error("/a~2", "`~` must be followed by `0` or `1`"),
            invalid_path_error("/a~", "`~` must be followed by `0` or `1`"),
        ];
        let actual: Vec<Vec<ReverseCodeGenError>> = ["/a~2", "/a~"]
            .into_iter()
            .map(|path: &str| invalid_path(None, path))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_cannot_start_with_a_keyword_of_the_target() {
        let expected: Vec<ReverseCodeGenError> = invalid_path_error(
            "/properties/x",
            "`properties` is a keyword of draft-07, not a place for definitions",
        );
        let actual: Vec<ReverseCodeGenError> =
            invalid_path(Some(TargetDialect::Draft07), "/properties/x");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_cannot_start_with_a_keyword_the_target_lacks_but_2020_12_has() {
        let expected: Vec<ReverseCodeGenError> = invalid_path_error(
            "/const",
            "`const` is a keyword of OpenAPI 3.0, not a place for definitions",
        );
        let actual: Vec<ReverseCodeGenError> =
            invalid_path(Some(TargetDialect::OpenApi30), "/const");
        assert_eq!(expected, actual);
    }

    #[test]
    fn defs_is_not_a_definitions_path_where_the_target_has_no_defs() {
        let expected: Vec<ReverseCodeGenError> =
            invalid_path_error("/$defs", "`$defs` is not a keyword of draft-07");
        let actual: Vec<ReverseCodeGenError> = invalid_path(Some(TargetDialect::Draft07), "/$defs");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_through_an_existing_non_object_is_occupied() {
        let extensions: BTreeMap<String, serde_json::Value> =
            BTreeMap::from([("x".to_string(), serde_json::json!(1))]);
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::DefinitionsPathOccupied {
                path: "/x/y".to_string(),
            }]);
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("/x/y".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            extensions,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_that_already_holds_a_non_object_is_occupied() {
        let extensions: BTreeMap<String, serde_json::Value> =
            BTreeMap::from([("x".to_string(), serde_json::json!([]))]);
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::DefinitionsPathOccupied {
                path: "/x".to_string(),
            }]);
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("/x".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            extensions,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_through_an_existing_object_merges_into_it() {
        let extensions: BTreeMap<String, serde_json::Value> =
            BTreeMap::from([("x".to_string(), serde_json::json!({"note": 1}))]);
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"a":{"$ref":"#/x/y/A"}},"x":{"note":1,"y":{"A":{"type":"string"}}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = written(
            ReverseCodeGenSettings {
                definitions_path: Some("/x/y".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            extensions,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_resource_cannot_sit_under_a_custom_definitions_path() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            definitions_path: Some("/x".to_string()),
            ..ReverseCodeGenSettings::default()
        });
        let reference: JsonSchema =
            generator.resource_subschema("a::A", "A", "https://example.com/a", |_| {
                with_id("https://example.com/a", string_schema())
            });
        let expected: ReverseCodeGenResult =
            Err(vec![ReverseCodeGenError::ResourceOutsideDefinitions {
                path: "/x".to_string(),
                schema_id: "a::A".to_string(),
            }]);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_resource_sits_in_the_defs_of_2020_12_and_the_definitions_of_draft_07() {
        let resource = |dialect: TargetDialect| -> Result<String, Vec<ReverseCodeGenError>> {
            let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
            let reference: JsonSchema =
                generator.resource_subschema("a::A", "A", "https://example.com/a", |_| {
                    with_id("https://example.com/a", string_schema())
                });
            serialized(generator.into_root_schema(reference))
        };
        let expected: Vec<Result<String, Vec<ReverseCodeGenError>>> = vec![
            Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/A","$defs":{"A":{"$id":"https://example.com/a","type":"string"}}}"##.to_string()),
            Ok(r##"{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/A"}],"definitions":{"A":{"$id":"https://example.com/a","type":"string"}}}"##.to_string()),
            Ok(r##"{"$schema":"http://json-schema.org/draft-04/schema#","allOf":[{"$ref":"#/definitions/A"}],"definitions":{"A":{"id":"https://example.com/a","type":"string"}}}"##.to_string()),
        ];
        let actual: Vec<Result<String, Vec<ReverseCodeGenError>>> = vec![
            resource(TargetDialect::Draft202012),
            resource(TargetDialect::Draft07),
            resource(TargetDialect::Draft04),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_meta_schema_can_be_omitted() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"string"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written_string(ReverseCodeGenSettings {
                meta_schema: MetaSchema::Omit,
                ..ReverseCodeGenSettings::default()
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_meta_schema_can_be_an_absolute_uri() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"$schema":"https://example.com/meta","type":"string"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written_string(ReverseCodeGenSettings {
                meta_schema: MetaSchema::Uri("https://example.com/meta".to_string()),
                ..ReverseCodeGenSettings::default()
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_relative_meta_schema_uri_is_an_error() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::InvalidMetaSchemaUri {
                uri: "meta.json".to_string(),
                reason: "it has no scheme (it is a relative reference)".to_string(),
            }]);
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            written_string(ReverseCodeGenSettings {
                meta_schema: MetaSchema::Uri("meta.json".to_string()),
                ..ReverseCodeGenSettings::default()
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_meta_schema_is_the_roots_only() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.inline_subschema(JsonSchema {
            schema: Some("http://json-schema.org/draft-07/schema#".to_string()),
            ..standalone_with_def("A", string_schema())
        });
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/A","$defs":{"A":{"type":"string"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(reference));
        assert_eq!(expected, actual);
    }

    /// The `format` of each number type under `formats`, in the order i8, i16, i32, i64, u8,
    /// u16, u32, u64, f32, f64.
    fn number_formats(formats: Option<NumberFormats>) -> Vec<Option<String>> {
        let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
            number_formats: formats,
            ..ReverseCodeGenSettings::default()
        };
        let format = |result: GeneratedSchemaResult| -> Option<String> {
            result
                .expect("a number type has a schema")
                .into_schema()
                .format
        };
        let generate = |generator: SchemaGenerator| generator;
        vec![
            format(generate(SchemaGenerator::new(settings.clone())).into_root_schema_for::<i8>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<i16>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<i32>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<i64>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<u8>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<u16>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<u32>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<u64>()),
            format(SchemaGenerator::new(settings.clone()).into_root_schema_for::<f32>()),
            format(SchemaGenerator::new(settings).into_root_schema_for::<f64>()),
        ]
    }

    #[test]
    fn number_types_have_no_format_by_default() {
        let expected: Vec<Option<&str>> = vec![None; 10];
        let formats: Vec<Option<String>> = number_formats(None);
        let actual: Vec<Option<&str>> = formats.iter().map(Option::as_deref).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_types_have_openapi_formats() {
        let expected: Vec<Option<&str>> = vec![
            Some("int32"),
            Some("int32"),
            Some("int32"),
            Some("int64"),
            Some("int32"),
            Some("int32"),
            Some("int64"),
            None,
            Some("float"),
            Some("double"),
        ];
        let formats: Vec<Option<String>> = number_formats(Some(NumberFormats::OpenApi));
        let actual: Vec<Option<&str>> = formats.iter().map(Option::as_deref).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_types_have_schemars_formats() {
        let expected: Vec<Option<&str>> = vec![
            Some("int8"),
            Some("int16"),
            Some("int32"),
            Some("int64"),
            Some("uint8"),
            Some("uint16"),
            Some("uint32"),
            Some("uint64"),
            Some("float"),
            Some("double"),
        ];
        let formats: Vec<Option<String>> = number_formats(Some(NumberFormats::Schemars));
        let actual: Vec<Option<&str>> = formats.iter().map(Option::as_deref).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_number_format_is_part_of_the_whole_schema() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"integer","minimum":0,"maximum":255,"format":"uint8"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(
            SchemaGenerator::new(ReverseCodeGenSettings {
                number_formats: Some(NumberFormats::Schemars),
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<u8>(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn number_types_reached_through_a_container_have_formats() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"array","items":{"type":"integer","minimum":-2147483648,"maximum":2147483647,"format":"int32"}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(
            SchemaGenerator::new(ReverseCodeGenSettings {
                number_formats: Some(NumberFormats::OpenApi),
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<Vec<i32>>(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_standalone_number_schema_has_no_format() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r#"{"type":"integer","minimum":-2147483648,"maximum":2147483647}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(i32::json_schema());
        assert_eq!(expected, actual);
    }

    // --- inline_subschemas ---

    fn inlining() -> ReverseCodeGenSettings {
        ReverseCodeGenSettings {
            inline_subschemas: true,
            ..ReverseCodeGenSettings::default()
        }
    }

    #[test]
    fn inline_subschemas_writes_a_named_type_where_it_is_used() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(inlining());
        let first: JsonSchema = generator.named_subschema("a::A", "A", |_| string_schema());
        let second: JsonSchema =
            generator.named_subschema("a::A", "A", |_| panic!("an inlined type is built once"));
        let body: JsonSchema = object_schema(&[("first", first), ("second", second)]);
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"first":{"type":"string"},"second":{"type":"string"}}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(body));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschemas_keeps_a_ref_and_a_definition_for_a_recursive_type() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(inlining());
        let reference: JsonSchema =
            generator.named_subschema("a::Node", "Node", |generator: &mut SchemaGenerator| {
                JsonSchema {
                    items: Some(
                        generator
                            .named_subschema("a::Node", "Node", |_| {
                                panic!("a pending type is not rebuilt")
                            })
                            .into(),
                    ),
                    ..Default::default()
                }
            });
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/Node","$defs":{"Node":{"items":{"$ref":"#/$defs/Node"}}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(reference));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschemas_inlines_a_type_nested_in_an_inlined_type() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(inlining());
        let outer: JsonSchema =
            generator.named_subschema("a::Outer", "Outer", |generator: &mut SchemaGenerator| {
                object_schema(&[(
                    "inner",
                    generator.named_subschema("a::Inner", "Inner", |_| string_schema()),
                )])
            });
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"inner":{"type":"string"}}}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(outer));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschemas_keeps_hand_written_definitions() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(inlining());
        let inlined: JsonSchema =
            generator.inline_subschema(standalone_with_def("Inner", string_schema()));
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/Inner","$defs":{"Inner":{"type":"string"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(inlined));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschemas_never_inlines_a_resource() {
        let mut generator: SchemaGenerator = SchemaGenerator::new(inlining());
        let reference: JsonSchema =
            generator.resource_subschema("a::A", "A", "https://example.com/a", |_| {
                with_id("https://example.com/a", string_schema())
            });
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/A","$defs":{"A":{"$id":"https://example.com/a","type":"string"}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(reference));
        assert_eq!(expected, actual);
    }

    // --- dialect conversion of a whole document ---

    /// `body` (written as 2020-12) as `dialect`.
    fn converted_document(
        dialect: TargetDialect,
        body: serde_json::Value,
    ) -> Result<String, Vec<ReverseCodeGenError>> {
        let body: JsonSchema = serde_json::from_value(body).expect("a schema object");
        serialized(SchemaGenerator::new(settings_for(dialect)).into_root_schema(body))
    }

    #[test]
    fn a_hand_written_root_is_converted_to_the_target() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r#"{"$schema":"http://json-schema.org/draft-04/schema#","exclusiveMinimum":true,"minimum":0,"type":"integer"}"#.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = converted_document(
            TargetDialect::Draft04,
            serde_json::json!({"type": "integer", "exclusiveMinimum": 0}),
        );
        assert_eq!(expected, actual);
    }

    /// The 2020-12 model of `body` (written as 2020-12) generated for `dialect`.
    fn model_document(dialect: TargetDialect, body: serde_json::Value) -> JsonSchema {
        let body: JsonSchema = serde_json::from_value(body).expect("a schema object");
        SchemaGenerator::new(settings_for(dialect))
            .into_root_schema(body)
            .expect("a representable schema")
            .into_schema()
    }

    #[test]
    fn the_model_of_a_converted_document_stays_2020_12() {
        let expected: JsonSchema = serde_json::from_value(serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "integer",
            "exclusiveMinimum": 0
        }))
        .expect("a schema object");
        let actual: JsonSchema = model_document(
            TargetDialect::Draft04,
            serde_json::json!({"type": "integer", "exclusiveMinimum": 0}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_of_a_draft_07_document_keeps_its_definitions_in_defs_where_its_refs_resolve() {
        let expected: Option<BTreeMap<String, Schema>> = Some(BTreeMap::from([(
            "A".to_string(),
            Schema::from(string_schema()),
        )]));
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft07));
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| string_schema());
        let actual: Option<BTreeMap<String, Schema>> = generator
            .into_root_schema(object_schema(&[("a", reference)]))
            .expect("a representable schema")
            .into_schema()
            .defs;
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_of_a_document_without_a_meta_schema_has_none() {
        let expected: Option<String> = None;
        let body: JsonSchema = string_schema();
        let actual: Option<String> = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft04),
            meta_schema: MetaSchema::Omit,
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema(body)
        .expect("a representable schema")
        .into_schema()
        .schema;
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_native_document_is_its_own_target_form() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string"
        });
        let actual: serde_json::Value = SchemaGenerator::default()
            .into_root_schema(string_schema())
            .expect("a schema")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_converted_document_writes_the_target_form_as_a_value() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "exclusiveMinimum": true,
            "minimum": 0,
            "type": "integer"
        });
        let body: JsonSchema =
            serde_json::from_value(serde_json::json!({"type": "integer", "exclusiveMinimum": 0}))
                .expect("a schema object");
        let actual: serde_json::Value = SchemaGenerator::new(settings_for(TargetDialect::Draft04))
            .into_root_schema(body)
            .expect("a representable schema")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_ref_is_wrapped_in_all_of_when_definitions_come_beside_it() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/A"}],"definitions":{"A":{"type":"string"}}}"##.to_string());
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft07));
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| string_schema());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(reference));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_root_ref_is_wrapped_in_all_of_when_only_the_meta_schema_comes_beside_it() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/Missing"}]}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> = converted_document(
            TargetDialect::Draft07,
            serde_json::json!({"$ref": "#/$defs/Missing"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_lone_root_ref_stays_without_siblings_when_nothing_comes_beside_it() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Ok(r##"{"$ref":"#/definitions/Missing"}"##.to_string());
        let body: JsonSchema =
            serde_json::from_value(serde_json::json!({"$ref": "#/$defs/Missing"}))
                .expect("a schema object");
        let actual: Result<String, Vec<ReverseCodeGenError>> = serialized(
            SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(TargetDialect::Draft07),
                meta_schema: MetaSchema::Omit,
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema(body),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_path_cannot_start_with_an_openapi_30_keyword() {
        let expected: Vec<ReverseCodeGenError> = invalid_path_error(
            "/discriminator/x",
            "`discriminator` is a keyword of OpenAPI 3.0, not a place for definitions",
        );
        let actual: Vec<ReverseCodeGenError> =
            invalid_path(Some(TargetDialect::OpenApi30), "/discriminator/x");
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_unrepresentable_keyword_is_reported_together() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Err(vec![
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: "unevaluatedProperties".to_string(),
                pointer: String::new(),
            },
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: "minContains".to_string(),
                pointer: "/properties/a".to_string(),
            },
        ]);
        let actual: Result<String, Vec<ReverseCodeGenError>> = converted_document(
            TargetDialect::Draft07,
            serde_json::json!({
                "unevaluatedProperties": false,
                "properties": {"a": {"minContains": 1}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn definitions_are_converted_with_their_pointer_under_the_definitions_path() {
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft07));
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| JsonSchema {
            unique_items: Some(true),
            extensions: BTreeMap::from([("if".to_string(), serde_json::json!(true))]),
            ..Default::default()
        });
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/A"}],"definitions":{"A":{"if":true,"uniqueItems":true}}}"##.to_string());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(reference));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_missing_from_the_target_inside_a_definition_names_its_pointer() {
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft04));
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| JsonSchema {
            extensions: BTreeMap::from([("if".to_string(), serde_json::json!(true))]),
            ..Default::default()
        });
        let expected: ReverseCodeGenResult =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft04,
                keyword: "if".to_string(),
                pointer: "/definitions/A".to_string(),
            }]);
        let actual: ReverseCodeGenResult = generator
            .into_root_schema(reference)
            .map(GeneratedSchema::into_schema);
        assert_eq!(expected, actual);
    }

    // --- A hand-written root that already holds an entry the generator also hoists ---

    /// The document of `settings` for a hand-written root `body_json` (a schema in the JSON of
    /// the 2020-12 model, with `a` unset) plus `a`, a reference to a hoisted string type named
    /// `A`.
    fn with_hand_written_entry(
        settings: ReverseCodeGenSettings,
        body_json: serde_json::Value,
    ) -> serde_json::Value {
        generated_with_hand_written_entry(settings, body_json)
            .expect("generated")
            .to_value()
    }

    fn generated_with_hand_written_entry(
        settings: ReverseCodeGenSettings,
        body_json: serde_json::Value,
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| string_schema());
        let mut body: JsonSchema = serde_json::from_value(body_json).expect("a schema");
        body.properties
            .insert("a".to_string(), Schema::from(reference));
        generator.into_root_schema(body)
    }

    fn instance_is_valid(document: &serde_json::Value, instance: &serde_json::Value) -> bool {
        let schema: Schema = Schema::try_from(document.to_string().as_str()).expect("schema");
        crate::validate(&schema, instance).is_ok()
    }

    #[test]
    fn hoisted_definition_equal_to_a_hand_written_defs_entry_merges_into_it() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/$defs/A"}, "user": {"$ref": "#/$defs/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "type": "object",
                "$defs": {"A": {"type": "string"}},
                "properties": {"user": {"$ref": "#/$defs/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_definition_differing_from_a_hand_written_defs_entry_gets_a_suffix() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"A": {"type": "integer"}, "A0": {"type": "string"}},
            "properties": {"a": {"$ref": "#/$defs/A0"}, "user": {"$ref": "#/$defs/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "type": "object",
                "$defs": {"A": {"type": "integer"}},
                "properties": {"user": {"$ref": "#/$defs/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn suffix_avoids_every_hand_written_defs_name() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "A": {"type": "integer"},
                "A0": {"type": "boolean"},
                "A1": {"type": "string"}
            },
            "properties": {"a": {"$ref": "#/$defs/A1"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "type": "object",
                "$defs": {"A": {"type": "integer"}, "A0": {"type": "boolean"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_resolve_to_the_right_schema_after_a_defs_collision() {
        let document: serde_json::Value = with_hand_written_entry(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "type": "object",
                "$defs": {"A": {"type": "integer"}},
                "properties": {"user": {"$ref": "#/$defs/A"}}
            }),
        );
        let expected: Vec<bool> = vec![true, false, false];
        let actual: Vec<bool> = [
            serde_json::json!({"a": "x", "user": 5}),
            serde_json::json!({"a": 5, "user": 5}),
            serde_json::json!({"a": "x", "user": "x"}),
        ]
        .iter()
        .map(|instance: &serde_json::Value| instance_is_valid(&document, instance))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_definition_equal_to_a_hand_written_definitions_entry_merges_into_it() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/definitions/A"}, "user": {"$ref": "#/definitions/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "type": "object",
                "definitions": {"A": {"type": "string"}},
                "properties": {"user": {"$ref": "#/definitions/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_definition_differing_from_a_hand_written_definitions_entry_gets_a_suffix() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"A": {"type": "integer"}, "A0": {"type": "string"}},
            "properties": {"a": {"$ref": "#/definitions/A0"}, "user": {"$ref": "#/definitions/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "type": "object",
                "definitions": {"A": {"type": "integer"}},
                "properties": {"user": {"$ref": "#/definitions/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_definition_differing_from_a_hand_written_defs_entry_gets_a_suffix_in_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"A": {"type": "integer"}, "A0": {"type": "string"}},
            "properties": {"a": {"$ref": "#/definitions/A0"}, "user": {"$ref": "#/definitions/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "type": "object",
                "$defs": {"A": {"type": "integer"}},
                "properties": {"user": {"$ref": "#/$defs/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_resolve_to_the_right_schema_after_a_draft_07_collision() {
        let document: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "type": "object",
                "definitions": {"A": {"type": "integer"}},
                "properties": {"user": {"$ref": "#/definitions/A"}}
            }),
        );
        let expected: Vec<bool> = vec![true, false, false];
        let actual: Vec<bool> = [
            serde_json::json!({"a": "x", "user": 5}),
            serde_json::json!({"a": 5, "user": 5}),
            serde_json::json!({"a": "x", "user": "x"}),
        ]
        .iter()
        .map(|instance: &serde_json::Value| instance_is_valid(&document, instance))
        .collect();
        assert_eq!(expected, actual);
    }

    fn custom_path_settings() -> ReverseCodeGenSettings {
        ReverseCodeGenSettings {
            definitions_path: Some("/x/y".to_string()),
            ..ReverseCodeGenSettings::default()
        }
    }

    #[test]
    fn hoisted_definition_equal_to_a_hand_written_custom_path_entry_merges_into_it() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "x": {"y": {"A": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/x/y/A"}, "user": {"$ref": "#/x/y/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            custom_path_settings(),
            serde_json::json!({
                "type": "object",
                "x": {"y": {"A": {"type": "string"}}},
                "properties": {"user": {"$ref": "#/x/y/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_definition_differing_from_a_hand_written_custom_path_entry_gets_a_suffix() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "x": {"y": {"A": {"type": "integer"}, "A0": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/x/y/A0"}, "user": {"$ref": "#/x/y/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            custom_path_settings(),
            serde_json::json!({
                "type": "object",
                "x": {"y": {"A": {"type": "integer"}}},
                "properties": {"user": {"$ref": "#/x/y/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn hoisted_definition_equal_to_a_hand_written_entry_with_a_ref_merges_into_it() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inner: JsonSchema = generator.named_subschema("a::Inner", "Inner", |_| string_schema());
        let outer: JsonSchema = generator.named_subschema("a::Outer", "Outer", |_| inner);
        let body: JsonSchema = JsonSchema {
            defs: Some(defs(&[
                (
                    "Outer",
                    JsonSchema {
                        ref_: Some("#/$defs/Inner".to_string()),
                        ..JsonSchema::default()
                    },
                ),
                ("Inner", string_schema()),
            ])),
            ..outer
        };
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/Outer",
            "$defs": {"Inner": {"type": "string"}, "Outer": {"$ref": "#/$defs/Inner"}}
        });
        let actual: serde_json::Value = serde_json::to_value(
            generator
                .into_root_schema(body)
                .expect("generated")
                .into_schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    // --- Review round: converted targets, recursion, container paths, resources, ids ---

    fn path_settings(dialect: Option<TargetDialect>, path: &str) -> ReverseCodeGenSettings {
        ReverseCodeGenSettings {
            dialect,
            definitions_path: Some(path.to_string()),
            ..ReverseCodeGenSettings::default()
        }
    }

    #[test]
    fn a_converted_target_with_a_custom_path_never_merges_into_an_unconverted_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "x": {"A": {"type": "string"}, "A0": {"type": "string"}},
            "properties": {"a": {"$ref": "#/x/A0"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            path_settings(Some(TargetDialect::Draft07), "/x"),
            serde_json::json!({"type": "object", "x": {"A": {"type": "string"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_native_target_with_a_custom_path_still_merges() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "x": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/x/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            path_settings(None, "/x"),
            serde_json::json!({"type": "object", "x": {"A": {"type": "string"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_converted_definitions_target_merges_into_an_equal_defs_entry_in_the_model() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/$defs/A"}}
        });
        let generated: GeneratedSchema = generated_with_hand_written_entry(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({"type": "object", "$defs": {"A": {"type": "string"}}}),
        )
        .expect("generated");
        let actual: serde_json::Value = serde_json::to_value(generated.schema()).expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_converted_definitions_target_merges_into_an_equal_defs_entry_in_the_document() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/definitions/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({"type": "object", "$defs": {"A": {"type": "string"}}}),
        );
        assert_eq!(expected, actual);
    }

    // --- A hand-written `$defs` entry that refs a hoisted definition, on a draft-07 target ---

    /// A root whose `$defs` entry `C` refs the hoisted definition `B`, which the root's own
    /// `$defs` does not hold.
    fn generated_with_ref_to_hoisted_definition(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"B": {"type": "string"}},
            "$ref": "#/$defs/B"
        }))
        .expect("a schema");
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"C": {"$ref": "#/$defs/B"}}
        }))
        .expect("a schema");
        body.properties
            .insert("b".to_string(), Schema::from(inlined));
        generator.into_root_schema(body).expect("generated")
    }

    #[test]
    fn a_defs_entry_ref_to_a_hoisted_definition_resolves_in_the_model_on_a_converted_target() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}, "C": {"$ref": "#/$defs/B"}},
            "properties": {"b": {"$ref": "#/$defs/B"}}
        });
        let generated: GeneratedSchema =
            generated_with_ref_to_hoisted_definition(settings_for(TargetDialect::Draft07));
        let actual: serde_json::Value = serde_json::to_value(generated.schema()).expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_defs_entry_ref_to_a_hoisted_definition_resolves_in_the_document_on_a_converted_target() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"B": {"type": "string"}, "C": {"$ref": "#/definitions/B"}},
            "properties": {"b": {"$ref": "#/definitions/B"}}
        });
        let actual: serde_json::Value =
            generated_with_ref_to_hoisted_definition(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_model_and_the_document_agree_on_instances_through_a_ref_to_a_hoisted_definition() {
        let generated: GeneratedSchema =
            generated_with_ref_to_hoisted_definition(settings_for(TargetDialect::Draft07));
        let model: serde_json::Value = serde_json::to_value(generated.schema()).expect("json");
        let document: serde_json::Value = generated.to_value();
        let instances: Vec<serde_json::Value> =
            vec![serde_json::json!({"b": "x"}), serde_json::json!({"b": 5})];
        let expected: Vec<bool> = vec![true, false];
        let through_model: Vec<bool> = instances
            .iter()
            .map(|instance: &serde_json::Value| instance_is_valid(&model, instance))
            .collect();
        let through_document: Vec<bool> = instances
            .iter()
            .map(|instance: &serde_json::Value| instance_is_valid(&document, instance))
            .collect();
        assert_eq!(
            (expected.clone(), expected),
            (through_model, through_document)
        );
    }

    #[test]
    fn a_generated_definition_ref_to_a_hoisted_definition_merges_into_an_equal_hand_written_entry()
    {
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft07));
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"B": {"type": "string"}},
            "$ref": "#/$defs/B"
        }))
        .expect("a schema");
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| JsonSchema {
            properties: BTreeMap::from([("x".to_string(), Schema::from(inlined.clone()))]),
            ..object_schema(&[])
        });
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"A": {"type": "object", "properties": {"x": {"$ref": "#/$defs/B"}}}}
        }))
        .expect("a schema");
        body.properties
            .insert("a".to_string(), Schema::from(reference));
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "A": {"type": "object", "properties": {"x": {"$ref": "#/definitions/B"}}},
                "B": {"type": "string"}
            },
            "properties": {"a": {"$ref": "#/definitions/A"}}
        });
        let actual: serde_json::Value = generator
            .into_root_schema(body)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    fn array_type(schema: JsonSchema) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Array.into()),
            ..schema
        }
    }

    fn node_body(reference: &str) -> serde_json::Value {
        serde_json::json!({"type": "array", "items": {"$ref": reference}})
    }

    #[test]
    fn a_self_recursive_definition_equal_to_a_hand_written_entry_merges_into_it() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.named_subschema("a::Node", "Node", |generator| {
            let inner: JsonSchema = generator.named_subschema("a::Node", "Node", |_| {
                panic!("a pending type must not be rebuilt")
            });
            array_type(array_of(inner))
        });
        let body: JsonSchema = JsonSchema {
            defs: Some(
                serde_json::from_value(serde_json::json!({"Node": node_body("#/$defs/Node")}))
                    .expect("defs"),
            ),
            ..reference
        };
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/Node",
            "$defs": {"Node": node_body("#/$defs/Node")}
        });
        let actual: serde_json::Value = generator
            .into_root_schema(body)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_mutually_recursive_pair_equal_to_hand_written_entries_merges_into_them() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |generator| {
            let b: JsonSchema = generator.named_subschema("a::B", "B", |generator| {
                let a: JsonSchema = generator.named_subschema("a::A", "A", |_| {
                    panic!("a pending type must not be rebuilt")
                });
                array_type(array_of(a))
            });
            array_type(array_of(b))
        });
        let body: JsonSchema = JsonSchema {
            defs: Some(
                serde_json::from_value(serde_json::json!({
                    "A": node_body("#/$defs/B"),
                    "B": node_body("#/$defs/A")
                }))
                .expect("defs"),
            ),
            ..reference
        };
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/A",
            "$defs": {"A": node_body("#/$defs/B"), "B": node_body("#/$defs/A")}
        });
        let actual: serde_json::Value = generator
            .into_root_schema(body)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_recursive_definition_differing_from_a_hand_written_entry_gets_a_suffix() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.named_subschema("a::Node", "Node", |generator| {
            let inner: JsonSchema = generator.named_subschema("a::Node", "Node", |_| {
                panic!("a pending type must not be rebuilt")
            });
            array_type(array_of(inner))
        });
        let body: JsonSchema = JsonSchema {
            defs: Some(
                serde_json::from_value(serde_json::json!({"Node": {"type": "string"}}))
                    .expect("defs"),
            ),
            ..reference
        };
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/Node0",
            "$defs": {"Node": {"type": "string"}, "Node0": node_body("#/$defs/Node0")}
        });
        let actual: serde_json::Value = generator
            .into_root_schema(body)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_container_prefixed_custom_path_merges_into_the_model_field() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"sub": {"A": {"type": "string"}}, "other": {"type": "integer"}},
            "properties": {"a": {"$ref": "#/$defs/sub/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            path_settings(None, "/$defs/sub"),
            serde_json::json!({
                "type": "object",
                "$defs": {"sub": {"A": {"type": "string"}}, "other": {"type": "integer"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_container_prefixed_custom_path_suffixes_a_different_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"sub": {"A": {"type": "integer"}, "A0": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/$defs/sub/A0"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            path_settings(None, "/$defs/sub"),
            serde_json::json!({
                "type": "object",
                "$defs": {"sub": {"A": {"type": "integer"}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_container_prefixed_custom_path_creates_the_container_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"sub": {"A": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/$defs/sub/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            path_settings(None, "/$defs/sub"),
            serde_json::json!({"type": "object"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_container_prefixed_custom_path_through_a_non_object_is_occupied() {
        let expected: GeneratedSchemaResult =
            Err(vec![ReverseCodeGenError::DefinitionsPathOccupied {
                path: "/$defs/sub".to_string(),
            }]);
        let actual: GeneratedSchemaResult = generated_with_hand_written_entry(
            path_settings(None, "/$defs/sub"),
            serde_json::json!({"type": "object", "$defs": {"sub": true}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definitions_prefixed_custom_path_on_a_draft_merges_into_the_model_field() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"sub": {"A": {"type": "integer"}, "A0": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/definitions/sub/A0"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            path_settings(Some(TargetDialect::Draft07), "/definitions/sub"),
            serde_json::json!({
                "type": "object",
                "definitions": {"sub": {"A": {"type": "integer"}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_hand_written_definitions_entry_in_a_resource_scope_is_avoided_on_a_converted_target() {
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft07));
        let reference: JsonSchema = generator.resource_subschema(
            "a::R",
            "R",
            "https://example.com/r",
            |generator: &mut SchemaGenerator| {
                let a: JsonSchema = generator.named_subschema("a::A", "A", |_| string_schema());
                let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
                    "$id": "https://example.com/r",
                    "type": "object",
                    "definitions": {"A": {"type": "integer"}}
                }))
                .expect("a schema");
                body.properties.insert("a".to_string(), Schema::from(a));
                body
            },
        );
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "allOf": [{"$ref": "#/definitions/R"}],
            "definitions": {
                "R": {
                    "$id": "https://example.com/r",
                    "type": "object",
                    "definitions": {"A": {"type": "integer"}, "A0": {"type": "string"}},
                    "properties": {"a": {"$ref": "#/definitions/A0"}}
                }
            }
        });
        let actual: serde_json::Value = generator
            .into_root_schema(reference)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_suffixed_definition_with_a_hand_written_entrys_id_is_a_duplicate_resource_id() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| JsonSchema {
            id: Some("https://x/a".to_string()),
            ..string_schema()
        });
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"A": {"$id": "https://x/a", "type": "integer"}}
        }))
        .expect("a schema");
        body.properties
            .insert("a".to_string(), Schema::from(reference));
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateResourceId {
            first: "#/$defs/A".to_string(),
            first_id: "https://x/a".to_string(),
            second: "a::A".to_string(),
            second_id: "https://x/a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generator.into_root_schema(body);
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_components_schemas_merges_an_equal_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "type": "object",
            "components": {"schemas": {"A": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/components/schemas/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::OpenApi31),
            serde_json::json!({
                "type": "object",
                "components": {"schemas": {"A": {"type": "string"}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_31_components_schemas_suffixes_a_different_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "type": "object",
            "components": {"schemas": {"A": {"type": "integer"}, "A0": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/components/schemas/A0"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::OpenApi31),
            serde_json::json!({
                "type": "object",
                "components": {"schemas": {"A": {"type": "integer"}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_reports_a_hand_written_components_root_key() {
        // OpenAPI 3.0's Schema Object has no `components`, so a collision there is an error.
        let expected: GeneratedSchemaResult =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::OpenApi30,
                keyword: "components".to_string(),
                pointer: String::new(),
            }]);
        let actual: GeneratedSchemaResult = generated_with_hand_written_entry(
            settings_for(TargetDialect::OpenApi30),
            serde_json::json!({
                "type": "object",
                "components": {"schemas": {"A": {"type": "string"}}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn openapi_30_components_schemas_holds_the_definitions_without_a_collision() {
        let expected: serde_json::Value = serde_json::json!({
            "type": "object",
            "components": {"schemas": {"A": {"type": "string"}}},
            "properties": {"a": {"$ref": "#/components/schemas/A"}}
        });
        let actual: serde_json::Value = with_hand_written_entry(
            settings_for(TargetDialect::OpenApi30),
            serde_json::json!({"type": "object"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_colliding_name_that_needs_escaping_keeps_its_refs_escaped() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema =
            generator.named_subschema("a::Slash", "a/b", |_| string_schema());
        let tilde: JsonSchema = generator.named_subschema("a::Tilde", "a~b", |_| string_schema());
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"a/b": {"type": "integer"}, "a~b": {"type": "string"}}
        }))
        .expect("a schema");
        body.properties
            .insert("s".to_string(), Schema::from(reference));
        body.properties.insert("t".to_string(), Schema::from(tilde));
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "a/b": {"type": "integer"},
                "a/b0": {"type": "string"},
                "a~b": {"type": "string"}
            },
            "properties": {"s": {"$ref": "#/$defs/a~1b0"}, "t": {"$ref": "#/$defs/a~0b"}}
        });
        let actual: serde_json::Value = generator
            .into_root_schema(body)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    // --- Hand-written refs to generated definitions on a draft 4-7 target: `#/$defs/G` and
    // `#/definitions/G` both resolve, in the model and in the document ---

    /// The 2020-12 model of a root whose hand-written `container` holds `hand_written` and
    /// whose generated definitions are `generated` (kept in `$defs`).
    fn expected_model(
        container: &str,
        hand_written: serde_json::Value,
        generated: serde_json::Value,
        properties: serde_json::Value,
    ) -> serde_json::Value {
        let (serde_json::Value::Object(hand_written), serde_json::Value::Object(generated)) =
            (hand_written, generated)
        else {
            unreachable!("definition maps are objects");
        };
        let mut model: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object"
        });
        model["properties"] = properties;
        let mut defs: serde_json::Map<String, serde_json::Value> = generated;
        if container == "$defs" {
            defs.extend(hand_written);
        } else {
            model["definitions"] = serde_json::Value::Object(hand_written);
        }
        model["$defs"] = serde_json::Value::Object(defs);
        model
    }

    /// A root whose hand-written `container` entry `C` and property `p` ref the hoisted
    /// definition `B` in the `#/<form>/B` form.
    fn generated_with_hand_written_ref_to_hoisted(
        dialect: TargetDialect,
        container: &str,
        form: &str,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"B": {"type": "string"}},
            "$ref": "#/$defs/B"
        }))
        .expect("a schema");
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let reference: String = format!("#/{form}/B");
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            container: {"C": {"$ref": reference}},
            "properties": {"p": {"$ref": reference}}
        }))
        .expect("a schema");
        body.properties
            .insert("b".to_string(), Schema::from(inlined));
        generator.into_root_schema(body).expect("generated")
    }

    /// A generated type `A` whose `x` is the hoisted definition `B`, beside a hand-written
    /// `container` entry `A` equal to it that refs `B` in the `#/<form>/B` form.
    fn generated_with_equal_hand_written_entry(
        dialect: TargetDialect,
        container: &str,
        form: &str,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"B": {"type": "string"}},
            "$ref": "#/$defs/B"
        }))
        .expect("a schema");
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| JsonSchema {
            properties: BTreeMap::from([("x".to_string(), Schema::from(inlined.clone()))]),
            ..object_schema(&[])
        });
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            container: {"A": {"type": "object", "properties": {"x": {"$ref": format!("#/{form}/B")}}}}
        }))
        .expect("a schema");
        body.properties
            .insert("a".to_string(), Schema::from(reference));
        generator.into_root_schema(body).expect("generated")
    }

    /// The tests of one draft, one hand-written container and one ref form.
    macro_rules! hand_written_ref_tests {
        ($dialect:expr, $schema_uri:literal, $container:literal, $form:literal) => {
            use super::*;

            #[test]
            fn a_ref_to_a_hoisted_definition_resolves_in_the_model() {
                let expected: serde_json::Value = expected_model(
                    $container,
                    serde_json::json!({"C": {"$ref": "#/$defs/B"}}),
                    serde_json::json!({"B": {"type": "string"}}),
                    serde_json::json!({"b": {"$ref": "#/$defs/B"}, "p": {"$ref": "#/$defs/B"}}),
                );
                let actual: serde_json::Value = serde_json::to_value(
                    generated_with_hand_written_ref_to_hoisted($dialect, $container, $form)
                        .schema(),
                )
                .expect("json");
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_ref_to_a_hoisted_definition_resolves_in_the_document() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": $schema_uri,
                    "type": "object",
                    "definitions": {
                        "B": {"type": "string"},
                        "C": {"$ref": "#/definitions/B"}
                    },
                    "properties": {
                        "b": {"$ref": "#/definitions/B"},
                        "p": {"$ref": "#/definitions/B"}
                    }
                });
                let actual: serde_json::Value =
                    generated_with_hand_written_ref_to_hoisted($dialect, $container, $form)
                        .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_on_instances_through_the_ref() {
                let generated: GeneratedSchema =
                    generated_with_hand_written_ref_to_hoisted($dialect, $container, $form);
                let model: serde_json::Value =
                    serde_json::to_value(generated.schema()).expect("json");
                let document: serde_json::Value = generated.to_value();
                let instances: Vec<serde_json::Value> =
                    vec![serde_json::json!({"p": "x"}), serde_json::json!({"p": 5})];
                let expected: Vec<Vec<bool>> = vec![vec![true, false], vec![true, false]];
                let actual: Vec<Vec<bool>> = [&model, &document]
                    .iter()
                    .map(|schema: &&serde_json::Value| {
                        instances
                            .iter()
                            .map(|instance: &serde_json::Value| instance_is_valid(schema, instance))
                            .collect()
                    })
                    .collect();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_generated_definition_merges_into_an_equal_hand_written_entry_in_the_document() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": $schema_uri,
                    "type": "object",
                    "definitions": {
                        "A": {"type": "object", "properties": {"x": {"$ref": "#/definitions/B"}}},
                        "B": {"type": "string"}
                    },
                    "properties": {"a": {"$ref": "#/definitions/A"}}
                });
                let actual: serde_json::Value =
                    generated_with_equal_hand_written_entry($dialect, $container, $form)
                        .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_generated_definition_merges_into_an_equal_hand_written_entry_in_the_model() {
                let expected: serde_json::Value = expected_model(
                    $container,
                    serde_json::json!({
                        "A": {"type": "object", "properties": {"x": {"$ref": "#/$defs/B"}}}
                    }),
                    serde_json::json!({"B": {"type": "string"}}),
                    serde_json::json!({"a": {"$ref": concat!("#/", $container, "/A")}}),
                );
                let actual: serde_json::Value = serde_json::to_value(
                    generated_with_equal_hand_written_entry($dialect, $container, $form).schema(),
                )
                .expect("json");
                assert_eq!(expected, actual);
            }
        };
    }

    macro_rules! hand_written_ref_tests_per_draft {
        ($container:literal, $form:literal) => {
            mod draft_04 {
                hand_written_ref_tests!(
                    TargetDialect::Draft04,
                    "http://json-schema.org/draft-04/schema#",
                    $container,
                    $form
                );
            }
            mod draft_06 {
                hand_written_ref_tests!(
                    TargetDialect::Draft06,
                    "http://json-schema.org/draft-06/schema#",
                    $container,
                    $form
                );
            }
            mod draft_07 {
                hand_written_ref_tests!(
                    TargetDialect::Draft07,
                    "http://json-schema.org/draft-07/schema#",
                    $container,
                    $form
                );
            }
        };
    }

    mod defs_entries_with_defs_refs {
        use super::*;
        hand_written_ref_tests_per_draft!("$defs", "$defs");
    }

    mod defs_entries_with_definitions_refs {
        use super::*;
        hand_written_ref_tests_per_draft!("$defs", "definitions");
    }

    mod definitions_entries_with_defs_refs {
        use super::*;
        hand_written_ref_tests_per_draft!("definitions", "$defs");
    }

    mod definitions_entries_with_definitions_refs {
        use super::*;
        hand_written_ref_tests_per_draft!("definitions", "definitions");
    }

    // --- A nested `$id` resource's own `#/definitions/G` refs resolve against the resource, so
    // the alias to the generated `G` leaves them alone ---

    /// A root that hoists a generated string `G` and holds a property `r`, an embedded resource
    /// with its own integer `G` that its property `a` refs as `#/definitions/G`.
    fn generated_with_resource_defining_its_own_definition(
        dialect: TargetDialect,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"G": {"type": "string"}},
            "$ref": "#/$defs/G"
        }))
        .expect("a schema");
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let resource: JsonSchema = serde_json::from_value(serde_json::json!({
            "$id": "http://x.test/r",
            "definitions": {"G": {"type": "integer"}},
            "properties": {"a": {"$ref": "#/definitions/G"}}
        }))
        .expect("a schema");
        let mut body: JsonSchema = object_schema(&[]);
        body.properties
            .insert("g".to_string(), Schema::from(inlined));
        body.properties
            .insert("r".to_string(), Schema::from(resource));
        generator.into_root_schema(body).expect("generated")
    }

    /// A generated type `A` holding the resource of
    /// [`generated_with_resource_defining_its_own_definition`], beside a hand-written `$defs`
    /// entry `A` equal to it, with a hoisted `G` that the resource's ref must not alias.
    fn generated_with_equal_hand_written_entry_holding_a_resource(
        dialect: TargetDialect,
    ) -> GeneratedSchema {
        let resource: serde_json::Value = serde_json::json!({
            "$id": "http://x.test/r",
            "definitions": {"G": {"type": "integer"}},
            "properties": {"a": {"$ref": "#/definitions/G"}}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"G": {"type": "string"}},
            "$ref": "#/$defs/G"
        }))
        .expect("a schema");
        let inlined: JsonSchema = generator.inline_subschema(standalone);
        let held: JsonSchema = serde_json::from_value(resource.clone()).expect("a schema");
        let reference: JsonSchema = generator.named_subschema("a::A", "A", |_| JsonSchema {
            properties: BTreeMap::from([("r".to_string(), Schema::from(held))]),
            ..object_schema(&[])
        });
        let mut body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"A": {"type": "object", "properties": {"r": resource}}}
        }))
        .expect("a schema");
        body.properties
            .insert("g".to_string(), Schema::from(inlined));
        body.properties
            .insert("a".to_string(), Schema::from(reference));
        generator.into_root_schema(body).expect("generated")
    }

    #[test]
    fn a_generated_definition_holding_a_nested_resource_merges_into_its_equal_hand_written_entry() {
        let expected: serde_json::Value = serde_json::json!({"g": "#/$defs/G", "a": "#/$defs/A"});
        let model: serde_json::Value = serde_json::to_value(
            generated_with_equal_hand_written_entry_holding_a_resource(TargetDialect::Draft07)
                .schema(),
        )
        .expect("json");
        let actual: serde_json::Value = serde_json::json!({
            "g": model["properties"]["g"]["$ref"],
            "a": model["properties"]["a"]["$ref"]
        });
        assert_eq!(expected, actual);
    }

    macro_rules! resource_alias_tests {
        ($dialect:expr) => {
            use super::*;

            #[test]
            fn a_ref_inside_a_nested_resource_keeps_resolving_against_the_resource_in_the_model() {
                let expected: serde_json::Value = serde_json::json!({"a": {"$ref": "#/definitions/G"}});
                let model: serde_json::Value = serde_json::to_value(
                    generated_with_resource_defining_its_own_definition($dialect).schema(),
                )
                .expect("json");
                let actual: serde_json::Value = model["properties"]["r"]["properties"].clone();
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_on_instances_through_a_nested_resource_ref() {
                let generated: GeneratedSchema =
                    generated_with_resource_defining_its_own_definition($dialect);
                let model: serde_json::Value =
                    serde_json::to_value(generated.schema()).expect("json");
                let document: serde_json::Value = generated.to_value();
                let instances: Vec<serde_json::Value> = vec![
                    serde_json::json!({"r": {"a": 5}}),
                    serde_json::json!({"r": {"a": "x"}}),
                    serde_json::json!({"g": "x"}),
                    serde_json::json!({"g": 5}),
                ];
                let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
                let actual: Vec<Vec<bool>> = [&model, &document]
                    .iter()
                    .map(|schema: &&serde_json::Value| {
                        instances
                            .iter()
                            .map(|instance: &serde_json::Value| instance_is_valid(schema, instance))
                            .collect()
                    })
                    .collect();
                assert_eq!(expected, actual);
            }
        };
    }

    mod nested_resource_ref_draft_04 {
        resource_alias_tests!(TargetDialect::Draft04);
    }

    mod nested_resource_ref_draft_07 {
        resource_alias_tests!(TargetDialect::Draft07);
    }

    // --- Every ref the model of a draft 4-7 target holds resolves where the converted document
    // resolves it: refs in generated bodies, percent-encoded names, and hand-written entries
    // of the container conversion joins ---

    /// The refs `alias_resolver` gives for a root with a hand-written `$defs`-only `H`, a
    /// `definitions`-only `D`, an `S` in both, and the generated definitions `G`, `A B`, `a/b`
    /// and `A%20B`. A fragment is percent-decoded before it is split into tokens (RFC 6901 §6),
    /// so `a%2Fb` names `a` then `b`.
    #[test]
    fn the_model_alias_rewrites_each_ref_to_the_container_the_model_holds_it_in() {
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"H": {}, "S": {}},
            "definitions": {"D": {}, "S": {}}
        }))
        .expect("a schema");
        let hand_written: HandWrittenContainers =
            HandWrittenContainers::of(&body, ModelAliases::HandWrittenAndGenerated);
        let final_names: Vec<Option<String>> = vec![
            Some("G".to_string()),
            Some("A B".to_string()),
            Some("a/b".to_string()),
            Some("A%20B".to_string()),
        ];
        let alias = alias_resolver(
            ModelAliases::HandWrittenAndGenerated,
            &final_names,
            &BTreeSet::new(),
            &hand_written,
        );
        let references: [&str; 17] = [
            "#/definitions/G",
            "#/definitions/G/properties/x",
            "#/definitions/A%20B",
            "#/definitions/a~1b",
            "#/definitions/a%7E1b",
            "#/definitions/H",
            "#/definitions/S",
            "#/definitions/D",
            "#/$defs/D",
            "#/$defs/H",
            "#/$defs/G",
            "#/definitions/A%2",
            "#/definitions/Missing",
            "#/definitions/A%2520B",
            "#/definitions/a%2Fb",
            "#/%24defs/D",
            "#/%64efinitions/A B",
        ];
        let expected: Vec<Option<String>> = vec![
            Some("#/$defs/G".to_string()),
            Some("#/$defs/G/properties/x".to_string()),
            Some("#/$defs/A%20B".to_string()),
            Some("#/$defs/a~1b".to_string()),
            Some("#/$defs/a%7E1b".to_string()),
            Some("#/$defs/H".to_string()),
            None,
            None,
            Some("#/definitions/D".to_string()),
            None,
            None,
            None,
            None,
            Some("#/$defs/A%2520B".to_string()),
            None,
            Some("#/definitions/D".to_string()),
            Some("#/$defs/A%20B".to_string()),
        ];
        let actual: Vec<Option<String>> = references
            .iter()
            .map(|reference: &&str| alias(reference))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn the_hand_written_model_alias_leaves_generated_definitions_alone() {
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"H": {}}
        }))
        .expect("a schema");
        let hand_written: HandWrittenContainers =
            HandWrittenContainers::of(&body, ModelAliases::HandWritten);
        let final_names: Vec<Option<String>> = vec![Some("G".to_string())];
        let alias = alias_resolver(
            ModelAliases::HandWritten,
            &final_names,
            &BTreeSet::new(),
            &hand_written,
        );
        let expected: Vec<Option<String>> = vec![None, Some("#/$defs/H".to_string())];
        let actual: Vec<Option<String>> = vec![alias("#/definitions/G"), alias("#/definitions/H")];
        assert_eq!(expected, actual);
    }

    /// A generated `A` whose body refs the generated `B` as `#/definitions/B`, beside a root
    /// property `b` of `B`, and (with `twin`) a hand-written `definitions` entry `A` equal to it.
    fn generated_with_definitions_ref_in_a_generated_body(
        dialect: TargetDialect,
        twin: bool,
    ) -> GeneratedSchema {
        let a_body: serde_json::Value = serde_json::json!({
            "type": "object",
            "properties": {"x": {"$ref": "#/definitions/B"}}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let a_schema: JsonSchema = serde_json::from_value(a_body.clone()).expect("a schema");
        let a: JsonSchema = generator.named_subschema("x::A", "A", |_| a_schema);
        let b: JsonSchema = generator.named_subschema("x::B", "B", |_| string_schema());
        let mut body: JsonSchema = object_schema(&[("a", a), ("b", b)]);
        if twin {
            body.definitions = Some(BTreeMap::from([(
                "A".to_string(),
                serde_json::from_value(a_body).expect("a schema"),
            )]));
        }
        generator.into_root_schema(body).expect("generated")
    }

    /// A generated `A B` that only the hand-written root property `p` refs, as
    /// `#/definitions/A%20B`.
    fn generated_with_percent_encoded_definitions_ref(dialect: TargetDialect) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        // Registers the definition; the generator's own ref to it is not used.
        let _: JsonSchema = generator.named_subschema("x::AB", "A B", |_| string_schema());
        let p: JsonSchema = serde_json::from_value(serde_json::json!({
            "$ref": "#/definitions/A%20B"
        }))
        .expect("a schema");
        let body: JsonSchema = object_schema(&[("p", p)]);
        generator.into_root_schema(body).expect("generated")
    }

    /// A hand-written root with the `$defs`-only string `H` and the `definitions`-only integer
    /// `D`, which its properties `h` and `d` ref through the other container's form.
    fn generated_with_cross_container_refs(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"H": {"type": "string"}},
            "definitions": {"D": {"type": "integer"}},
            "properties": {
                "h": {"$ref": "#/definitions/H"},
                "d": {"$ref": "#/$defs/D"}
            }
        }))
        .expect("a schema");
        SchemaGenerator::new(settings)
            .into_root_schema(body)
            .expect("generated")
    }

    /// A generated string `G` (root property `g`) beside a generated resource `R` (root
    /// property `r`) whose own hand-written `definitions` entry `G` is an integer that its
    /// property `a` refs as `#/definitions/G`.
    fn generated_with_generated_resource_defining_its_own_definition(
        dialect: TargetDialect,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let g: JsonSchema = generator.named_subschema("x::G", "G", |_| string_schema());
        let r: JsonSchema = generator.resource_subschema("x::R", "R", "http://x.test/r", |_| {
            serde_json::from_value(serde_json::json!({
                "$id": "http://x.test/r",
                "definitions": {"G": {"type": "integer"}},
                "properties": {"a": {"$ref": "#/definitions/G"}}
            }))
            .expect("a schema")
        });
        generator
            .into_root_schema(object_schema(&[("g", g), ("r", r)]))
            .expect("generated")
    }

    /// Whether each of `instances` is valid against the model and against the document of
    /// `generated`, in that order.
    fn model_and_document_verdicts(
        generated: &GeneratedSchema,
        instances: &[serde_json::Value],
    ) -> Vec<Vec<bool>> {
        let model: serde_json::Value = serde_json::to_value(generated.schema()).expect("json");
        let document: serde_json::Value = generated.to_value();
        [&model, &document]
            .iter()
            .map(|schema: &&serde_json::Value| {
                instances
                    .iter()
                    .map(|instance: &serde_json::Value| instance_is_valid(schema, instance))
                    .collect()
            })
            .collect()
    }

    /// The tests of one draft 4-7 target.
    macro_rules! model_alias_tests {
        ($dialect:expr, $schema_uri:literal) => {
            use super::*;

            #[test]
            fn a_definitions_ref_in_a_generated_body_resolves_in_the_model() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "$defs": {
                        "A": {"type": "object", "properties": {"x": {"$ref": "#/$defs/B"}}},
                        "B": {"type": "string"}
                    },
                    "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/B"}}
                });
                let actual: serde_json::Value = serde_json::to_value(
                    generated_with_definitions_ref_in_a_generated_body($dialect, false).schema(),
                )
                .expect("json");
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_through_a_definitions_ref_in_a_generated_body() {
                let instances: [serde_json::Value; 2] = [
                    serde_json::json!({"a": {"x": "s"}}),
                    serde_json::json!({"a": {"x": 5}}),
                ];
                let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &generated_with_definitions_ref_in_a_generated_body($dialect, false),
                    &instances,
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_generated_body_with_a_definitions_ref_merges_into_its_equal_hand_written_twin_in_the_model(
            ) {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "definitions": {
                        "A": {"type": "object", "properties": {"x": {"$ref": "#/$defs/B"}}}
                    },
                    "$defs": {"B": {"type": "string"}},
                    "properties": {
                        "a": {"$ref": "#/definitions/A"},
                        "b": {"$ref": "#/$defs/B"}
                    }
                });
                let actual: serde_json::Value = serde_json::to_value(
                    generated_with_definitions_ref_in_a_generated_body($dialect, true).schema(),
                )
                .expect("json");
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_generated_body_with_a_definitions_ref_merges_into_its_equal_hand_written_twin_in_the_document(
            ) {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": $schema_uri,
                    "type": "object",
                    "definitions": {
                        "A": {"type": "object", "properties": {"x": {"$ref": "#/definitions/B"}}},
                        "B": {"type": "string"}
                    },
                    "properties": {
                        "a": {"$ref": "#/definitions/A"},
                        "b": {"$ref": "#/definitions/B"}
                    }
                });
                let actual: serde_json::Value =
                    generated_with_definitions_ref_in_a_generated_body($dialect, true).to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_percent_encoded_definitions_ref_to_a_generated_definition_resolves_in_the_model() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "$defs": {"A B": {"type": "string"}},
                    "properties": {"p": {"$ref": "#/$defs/A%20B"}}
                });
                let actual: serde_json::Value = serde_json::to_value(
                    generated_with_percent_encoded_definitions_ref($dialect).schema(),
                )
                .expect("json");
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_through_a_percent_encoded_definitions_ref() {
                let instances: [serde_json::Value; 2] =
                    [serde_json::json!({"p": "s"}), serde_json::json!({"p": 5})];
                let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &generated_with_percent_encoded_definitions_ref($dialect),
                    &instances,
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_ref_to_a_hand_written_entry_through_the_other_container_resolves_in_the_model() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "$defs": {"H": {"type": "string"}},
                    "definitions": {"D": {"type": "integer"}},
                    "properties": {
                        "h": {"$ref": "#/$defs/H"},
                        "d": {"$ref": "#/definitions/D"}
                    }
                });
                let actual: serde_json::Value = serde_json::to_value(
                    generated_with_cross_container_refs(settings_for($dialect)).schema(),
                )
                .expect("json");
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_through_a_ref_to_the_other_container() {
                let instances: [serde_json::Value; 4] = [
                    serde_json::json!({"h": "s"}),
                    serde_json::json!({"h": 5}),
                    serde_json::json!({"d": 5}),
                    serde_json::json!({"d": "s"}),
                ];
                let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &generated_with_cross_container_refs(settings_for($dialect)),
                    &instances,
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_through_a_generated_resource_ref_to_its_own_entry(
            ) {
                let instances: [serde_json::Value; 4] = [
                    serde_json::json!({"r": {"a": 5}}),
                    serde_json::json!({"r": {"a": "s"}}),
                    serde_json::json!({"g": "s"}),
                    serde_json::json!({"g": 5}),
                ];
                let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &generated_with_generated_resource_defining_its_own_definition($dialect),
                    &instances,
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn the_model_and_the_document_agree_through_a_ref_to_the_other_container_under_a_custom_path(
            ) {
                let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                    definitions_path: Some("/custom".to_string()),
                    ..settings_for($dialect)
                };
                let instances: [serde_json::Value; 4] = [
                    serde_json::json!({"h": "s"}),
                    serde_json::json!({"h": 5}),
                    serde_json::json!({"d": 5}),
                    serde_json::json!({"d": "s"}),
                ];
                let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &generated_with_cross_container_refs(settings),
                    &instances,
                );
                assert_eq!(expected, actual);
            }
        };
    }

    mod model_alias_draft_04 {
        model_alias_tests!(
            TargetDialect::Draft04,
            "http://json-schema.org/draft-04/schema#"
        );
    }

    mod model_alias_draft_06 {
        model_alias_tests!(
            TargetDialect::Draft06,
            "http://json-schema.org/draft-06/schema#"
        );
    }

    mod model_alias_draft_07 {
        model_alias_tests!(
            TargetDialect::Draft07,
            "http://json-schema.org/draft-07/schema#"
        );
    }

    // --- inline_subschema hoists `definitions` entries as well as `$defs` entries, and every
    // `$ref` of the output resolves, in the model and in the document ---

    /// The references in `document` that resolve to nothing or to no schema, as the registry
    /// reads them when it builds (`RegistryError::UnresolvableRef`,
    /// `RegistryError::RefTargetNotSchema`): each resource's draft (an embedded `$schema`
    /// included) decides which keywords hold subschemas, which declare identifiers and anchors
    /// (`id` or `$id`, fragment ids, `$anchor`, `$dynamicAnchor`) and which identifiers it
    /// ignores (an `$id` beside `$ref` before 2019-09). A ref to a document it cannot retrieve
    /// is reported too. Any other registry error panics, so it cannot pass as no dangling ref.
    pub(super) fn dangling_refs(document: &serde_json::Value) -> Vec<String> {
        let schema: Schema = Schema::try_from(document).expect("schema");
        let Err(errors) = crate::json_schema::registry::Registry::new(&schema) else {
            return Vec::new();
        };
        errors
            .into_vec()
            .into_iter()
            .map(
                |error: crate::json_schema::registry::RegistryError| match error {
                    crate::json_schema::registry::RegistryError::UnresolvableRef {
                        ref_str,
                        ..
                    }
                    | crate::json_schema::registry::RegistryError::RefTargetNotSchema {
                        ref_str,
                        ..
                    } => ref_str,
                    other => panic!("registry error: {other}"),
                },
            )
            .collect()
    }

    #[test]
    fn dangling_refs_finds_a_ref_that_resolves_to_nothing() {
        let expected: Vec<String> = vec!["#/definitions/B".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "$defs": {"A": {"type": "string"}},
            "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/definitions/B"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_resolves_a_ref_against_its_resource() {
        let expected: Vec<String> = vec!["#/$defs/A".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "$defs": {"A": {"type": "string"}},
            "properties": {
                "r": {"$id": "https://example.com/r", "properties": {"a": {"$ref": "#/$defs/A"}}},
                "s": {"$ref": "#/properties/r/properties/a"}
            }
        }));
        assert_eq!(expected, actual);
    }

    /// The root `{"type":"object"}` merged with `root`, whose property `s` is the standalone
    /// schema `standalone` inlined.
    fn generated_with_inlined(
        settings: ReverseCodeGenSettings,
        standalone: serde_json::Value,
        root: serde_json::Value,
    ) -> GeneratedSchema {
        generated_result_with_inlined(settings, standalone, root).expect("generated")
    }

    /// The root `root` (an object) with the standalone schema `standalone` inlined as its
    /// property `s`.
    fn generated_result_with_inlined(
        settings: ReverseCodeGenSettings,
        standalone: serde_json::Value,
        root: serde_json::Value,
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let inlined: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        let mut body: JsonSchema = serde_json::from_value(root).expect("a schema");
        body.type_ = Some(JsonType::Object.into());
        body.properties
            .insert("s".to_string(), Schema::from(inlined));
        generator.into_root_schema(body)
    }

    fn inlined_definitions_ref(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_defs_ref(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "$defs": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/$defs/B"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_both_containers(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "$defs": {"A": {"type": "integer"}},
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/$defs/A"}, "y": {"$ref": "#/definitions/B"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_same_name_equal_in_both_containers(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "$defs": {"B": {"type": "string"}},
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/$defs/B"}, "y": {"$ref": "#/definitions/B"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_same_name_different_in_both_containers(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "$defs": {"B": {"type": "integer"}},
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/$defs/B"}, "y": {"$ref": "#/definitions/B"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_with_nested_resource(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "properties": {
                    "x": {"$ref": "#/definitions/B"},
                    "r": {
                        "$id": "https://example.com/r.json",
                        "definitions": {"B": {"type": "integer"}},
                        "properties": {"y": {"$ref": "#/definitions/B"}}
                    }
                }
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_with_resource_entry(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "B": {"type": "string"},
                    "R": {
                        "$id": "https://example.com/r.json",
                        "definitions": {"B": {"type": "integer"}},
                        "properties": {"y": {"$ref": "#/definitions/B"}}
                    }
                },
                "properties": {"x": {"$ref": "#/definitions/B"}, "r": {"$ref": "#/definitions/R"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_ref_into_a_definition(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "object", "properties": {"y": {"type": "string"}}}},
                "properties": {"x": {"$ref": "#/definitions/B/properties/y"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_definition_ref_to_another(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"A": {"$ref": "#/definitions/B"}, "B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_recursive_definition(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "Node": {
                        "type": "object",
                        "properties": {
                            "value": {"type": "string"},
                            "next": {"$ref": "#/definitions/Node"}
                        }
                    }
                },
                "properties": {"x": {"$ref": "#/definitions/Node"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_only_a_ref(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "$ref": "#/definitions/B"
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_nested_containers(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "Outer": {
                        "definitions": {"Inner": {"type": "string"}},
                        "properties": {"i": {"$ref": "#/definitions/Outer/definitions/Inner"}}
                    }
                },
                "$defs": {
                    "Mixed": {
                        "definitions": {"Deep": {"type": "integer"}},
                        "properties": {"d": {"$ref": "#/$defs/Mixed/definitions/Deep"}}
                    }
                },
                "properties": {"x": {"$ref": "#/definitions/Outer"}, "y": {"$ref": "#/$defs/Mixed"}}
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_with_property_named_definitions(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "B": {"type": "object", "properties": {"definitions": {"type": "string"}}}
                },
                "properties": {"definitions": {"$ref": "#/definitions/B"}}
            }),
            serde_json::json!({}),
        )
    }

    /// A hand-written root whose `container` holds `B` (`hand_written`, referred to by its
    /// property `h`) beside an inlined `definitions` entry `B` that is a string.
    fn inlined_beside_hand_written(
        settings: ReverseCodeGenSettings,
        container: &str,
        hand_written: &serde_json::Value,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }),
            serde_json::json!({
                container: {"B": hand_written},
                "properties": {"h": {"$ref": format!("#/{container}/B")}}
            }),
        )
    }

    fn inlined_beside_equal_hand_written_defs(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        inlined_beside_hand_written(settings, "$defs", &serde_json::json!({"type": "string"}))
    }

    fn inlined_beside_different_hand_written_defs(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        inlined_beside_hand_written(settings, "$defs", &serde_json::json!({"type": "integer"}))
    }

    fn inlined_beside_equal_hand_written_definitions(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        inlined_beside_hand_written(
            settings,
            "definitions",
            &serde_json::json!({"type": "string"}),
        )
    }

    fn inlined_beside_different_hand_written_definitions(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        inlined_beside_hand_written(
            settings,
            "definitions",
            &serde_json::json!({"type": "integer"}),
        )
    }

    /// A generated type named `B` (`body`, the root's property `g`) beside an inlined
    /// `definitions` entry `B` that is a string.
    fn inlined_beside_generated(
        settings: ReverseCodeGenSettings,
        body: fn() -> JsonSchema,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let reference: JsonSchema = generator.named_subschema("a::B", "B", |_| body());
        let inlined: JsonSchema = generator.inline_subschema(
            serde_json::from_value(serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }))
            .expect("a schema"),
        );
        let root: JsonSchema = object_schema(&[("g", reference), ("s", inlined)]);
        generator.into_root_schema(root).expect("generated")
    }

    fn inlined_beside_equal_generated(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        inlined_beside_generated(settings, string_schema)
    }

    fn inlined_beside_different_generated(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        inlined_beside_generated(settings, integer_schema)
    }

    #[test]
    fn inline_subschema_hoists_definitions_entries() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/B"}}}}
        });
        let actual: serde_json::Value =
            inlined_definitions_ref(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_definitions_entries_into_draft_07_definitions() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"B": {"type": "string"}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/definitions/B"}}}}
        });
        let actual: serde_json::Value =
            inlined_definitions_ref(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_definitions_entries_into_draft_07_model_defs() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/B"}}}}
        });
        let actual: serde_json::Value = serde_json::to_value(
            inlined_definitions_ref(settings_for(TargetDialect::Draft07)).schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_suffixes_different_entries_of_one_name_in_both_containers() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B0": {"type": "integer"}, "B1": {"type": "string"}},
            "properties": {
                "s": {"properties": {"x": {"$ref": "#/$defs/B0"}, "y": {"$ref": "#/$defs/B1"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_same_name_different_in_both_containers(ReverseCodeGenSettings::default())
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_suffixes_different_entries_of_one_name_in_both_containers_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"B0": {"type": "integer"}, "B1": {"type": "string"}},
            "properties": {
                "s": {
                    "properties": {
                        "x": {"$ref": "#/definitions/B0"},
                        "y": {"$ref": "#/definitions/B1"}
                    }
                }
            }
        });
        let actual: serde_json::Value =
            inlined_same_name_different_in_both_containers(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_merges_equal_entries_of_one_name_in_both_containers() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {
                "s": {"properties": {"x": {"$ref": "#/$defs/B"}, "y": {"$ref": "#/$defs/B"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_same_name_equal_in_both_containers(ReverseCodeGenSettings::default())
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_a_nested_resource_definitions_ref_as_written_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "B": {"type": "string"},
                "Inlined": {
                    "properties": {
                        "x": {"$ref": "#/definitions/B"},
                        "r": {
                            "$id": "https://example.com/r.json",
                            "definitions": {"B": {"type": "integer"}},
                            "properties": {"y": {"$ref": "#/definitions/B"}}
                        }
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_with_nested_resource(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_a_definitions_resource_entry_with_its_own_definitions() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "B": {"type": "string"},
                "R": {
                    "$id": "https://example.com/r.json",
                    "definitions": {"B": {"type": "integer"}},
                    "properties": {"y": {"$ref": "#/definitions/B"}}
                }
            },
            "properties": {
                "s": {"properties": {"x": {"$ref": "#/$defs/B"}, "r": {"$ref": "#/$defs/R"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_with_resource_entry(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_into_a_definitions_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "object", "properties": {"y": {"type": "string"}}}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/B/properties/y"}}}}
        });
        let actual: serde_json::Value =
            inlined_ref_into_a_definition(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_refs_between_and_within_definitions_entries() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "Node": {
                    "type": "object",
                    "properties": {
                        "value": {"type": "string"},
                        "next": {"$ref": "#/definitions/Node"}
                    }
                }
            },
            "properties": {"s": {"properties": {"x": {"$ref": "#/definitions/Node"}}}}
        });
        let actual: serde_json::Value =
            inlined_recursive_definition(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_definitions_entry_ref_to_another() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"A": {"$ref": "#/$defs/B"}, "B": {"type": "string"}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A"}}}}
        });
        let actual: serde_json::Value =
            inlined_definition_ref_to_another(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_of_only_a_ref_to_a_definitions_entry_is_the_rewritten_ref() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {"s": {"$ref": "#/$defs/B"}}
        });
        let actual: serde_json::Value =
            inlined_only_a_ref(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_definitions_nested_in_either_container() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "Deep": {"type": "integer"},
                "Inner": {"type": "string"},
                "Mixed": {"properties": {"d": {"$ref": "#/$defs/Deep"}}},
                "Outer": {"properties": {"i": {"$ref": "#/$defs/Inner"}}}
            },
            "properties": {
                "s": {
                    "properties": {"x": {"$ref": "#/$defs/Outer"}, "y": {"$ref": "#/$defs/Mixed"}}
                }
            }
        });
        let actual: serde_json::Value =
            inlined_nested_containers(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_property_named_definitions() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "object", "properties": {"definitions": {"type": "string"}}}},
            "properties": {"s": {"properties": {"definitions": {"$ref": "#/$defs/B"}}}}
        });
        let actual: serde_json::Value =
            inlined_with_property_named_definitions(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_merges_a_definitions_entry_into_an_equal_hand_written_one_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "definitions": {"B": {"type": "string"}},
            "properties": {
                "h": {"$ref": "#/definitions/B"},
                "s": {"properties": {"x": {"$ref": "#/definitions/B"}}}
            }
        });
        let actual: serde_json::Value = serde_json::to_value(
            inlined_beside_equal_hand_written_definitions(settings_for(TargetDialect::Draft07))
                .schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_suffixes_a_definitions_entry_beside_a_different_hand_written_one_on_draft_07()
     {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"B": {"type": "integer"}, "B0": {"type": "string"}},
            "properties": {
                "h": {"$ref": "#/definitions/B"},
                "s": {"properties": {"x": {"$ref": "#/definitions/B0"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_beside_different_hand_written_definitions(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_suffixes_a_definitions_entry_beside_a_different_hand_written_defs_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "integer"}, "B0": {"type": "string"}},
            "properties": {
                "h": {"$ref": "#/$defs/B"},
                "s": {"properties": {"x": {"$ref": "#/$defs/B0"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_beside_different_hand_written_defs(ReverseCodeGenSettings::default())
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_merges_a_definitions_entry_into_an_equal_generated_type() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {
                "g": {"$ref": "#/$defs/B"},
                "s": {"properties": {"x": {"$ref": "#/$defs/B"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_beside_equal_generated(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_suffixes_a_definitions_entry_and_a_different_generated_type() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"B0": {"type": "integer"}, "B1": {"type": "string"}},
            "properties": {
                "g": {"$ref": "#/definitions/B0"},
                "s": {"properties": {"x": {"$ref": "#/definitions/B1"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_beside_different_generated(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_resolves_bare_defs_ref_to_the_unique_nested_definitions_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inner": {"type": "string"}, "Outer": {"type": "object"}},
            "properties": {"s": {"$ref": "#/$defs/Inner"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "$defs": {
                    "Outer": {"type": "object", "definitions": {"Inner": {"type": "string"}}}
                },
                "$ref": "#/$defs/Inner"
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_never_resolves_bare_defs_ref_to_a_top_level_definitions_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inner0": {"type": "string"}, "Inner1": {"type": "integer"}, "Outer": {"type": "object"}},
            "properties": {"s": {"$ref": "#/$defs/Inner0"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "$defs": {"Outer": {"type": "object", "$defs": {"Inner": {"type": "string"}}}},
                "definitions": {"Inner": {"type": "integer"}},
                "$ref": "#/$defs/Inner"
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_reuses_the_entries_of_an_equal_standalone_schema_with_definitions() {
        let standalone: serde_json::Value = serde_json::json!({
            "definitions": {"B": {"type": "string"}},
            "properties": {"x": {"$ref": "#/definitions/B"}}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema = generator
            .inline_subschema(serde_json::from_value(standalone.clone()).expect("a schema"));
        let second: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {
                "a": {"properties": {"x": {"$ref": "#/$defs/B"}}},
                "b": {"properties": {"x": {"$ref": "#/$defs/B"}}}
            }
        });
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[("a", first), ("b", second)]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    // --- a fragment-only `$id` (`#a`) is an anchor, not a resource: the refs inside it are
    // rewritten like any other ---

    /// The standalone schema `B` (a string) in `container`, with `A` (`$id` `#a`) whose `y`
    /// refers to `B`, and `x` referring to `A`.
    fn fragment_id_definition(container: &str) -> serde_json::Value {
        serde_json::json!({
            container: {
                "B": {"type": "string"},
                "A": {"$id": "#a", "properties": {"y": {"$ref": format!("#/{container}/B")}}}
            },
            "properties": {"x": {"$ref": format!("#/{container}/A")}}
        })
    }

    /// The standalone schema `B` (a string) in `container`, with a plain property `x`
    /// (`$id` `#x`) whose `y` refers to `B`.
    fn fragment_id_property(container: &str) -> serde_json::Value {
        serde_json::json!({
            container: {"B": {"type": "string"}},
            "properties": {
                "x": {"$id": "#x", "properties": {"y": {"$ref": format!("#/{container}/B")}}}
            }
        })
    }

    fn inlined_fragment_id_definition(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            fragment_id_definition("definitions"),
            serde_json::json!({}),
        )
    }

    fn inlined_fragment_id_defs_entry(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            fragment_id_definition("$defs"),
            serde_json::json!({}),
        )
    }

    fn inlined_fragment_id_property(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            fragment_id_property("definitions"),
            serde_json::json!({}),
        )
    }

    fn inlined_fragment_id_property_defs_ref(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            fragment_id_property("$defs"),
            serde_json::json!({}),
        )
    }

    /// A draft-04 standalone schema whose definition `A` has the fragment-only `id` `#a`,
    /// parsed as a draft-04 document (so `id` is read as `$id`).
    fn inlined_draft_04_fragment_id(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        let mut standalone: serde_json::Value = fragment_id_definition("definitions");
        standalone["$schema"] = serde_json::json!("http://json-schema.org/draft-04/schema#");
        let a: &mut serde_json::Map<String, serde_json::Value> = standalone["definitions"]["A"]
            .as_object_mut()
            .expect("an object");
        let id: serde_json::Value = a.remove("$id").expect("an id");
        a.insert("id".to_string(), id);
        let parsed: Schema = Schema::try_from(standalone.to_string().as_str()).expect("a schema");
        let Some(parsed) = parsed.as_object() else {
            unreachable!("an object schema");
        };
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let inlined: JsonSchema = generator.inline_subschema(parsed.clone());
        generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .expect("generated")
    }

    /// The fragment-id definition beside a hand-written root `definitions` entry `B` that is an
    /// integer, referred to by the root's property `h`.
    fn inlined_fragment_id_beside_different_hand_written_definitions(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            fragment_id_definition("definitions"),
            serde_json::json!({
                "definitions": {"B": {"type": "integer"}},
                "properties": {"h": {"$ref": "#/definitions/B"}}
            }),
        )
    }

    /// A real resource entry `R` (its own `B` is an integer) beside a fragment-id entry `A`.
    fn inlined_resource_beside_fragment_id(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "B": {"type": "string"},
                    "A": {"$id": "#a", "properties": {"y": {"$ref": "#/definitions/B"}}},
                    "R": {
                        "$id": "https://example.com/r.json",
                        "definitions": {"B": {"type": "integer"}},
                        "properties": {"y": {"$ref": "#/definitions/B"}}
                    }
                },
                "properties": {"a": {"$ref": "#/definitions/A"}, "r": {"$ref": "#/definitions/R"}}
            }),
            serde_json::json!({}),
        )
    }

    /// A plain property `r` whose `$id` has an empty fragment (`https://example.com/r.json#`):
    /// still a resource, so its ref to its own integer `B` stays as written.
    fn inlined_empty_fragment_resource(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "properties": {
                    "x": {"$ref": "#/definitions/B"},
                    "r": {
                        "$id": "https://example.com/r.json#",
                        "definitions": {"B": {"type": "integer"}},
                        "properties": {"y": {"$ref": "#/definitions/B"}}
                    }
                }
            }),
            serde_json::json!({}),
        )
    }

    /// A fragment-id subschema `f` inside a real resource `r`: its ref resolves against `r`.
    fn inlined_fragment_id_inside_resource(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "properties": {
                    "x": {"$ref": "#/definitions/B"},
                    "r": {
                        "$id": "https://example.com/r.json",
                        "definitions": {"B": {"type": "integer"}},
                        "properties": {
                            "f": {"$id": "#f", "properties": {"y": {"$ref": "#/definitions/B"}}}
                        }
                    }
                }
            }),
            serde_json::json!({}),
        )
    }

    #[test]
    fn starts_resource_only_when_the_id_is_not_fragment_only() {
        let ids: [&str; 7] = [
            "#a",
            "#",
            "",
            "#/definitions/a",
            "https://example.com/r.json#",
            "https://example.com/r.json#a",
            "r.json",
        ];
        let expected: Vec<bool> = vec![false, false, false, false, true, true, true];
        let actual: Vec<bool> = ids
            .iter()
            .map(|id| super::resource_uri::starts_resource(id))
            .collect();
        assert_eq!(expected, actual);
    }

    // --- a type whose `$id` is fragment-only or empty starts no resource: it is a definition
    // of the enclosing resource, and its refs resolve there ---

    /// The root `{"properties":{"a": <A>, "b": <B>}}` built with `generator`, where `A` (`a::A`)
    /// has the `$id` `a_id` and `B` (`a::B`) has `b_id` (no `B` when it is `None`), each with a
    /// property referring to the named type `a::Leaf`.
    fn fragment_id_types(
        settings: ReverseCodeGenSettings,
        a_id: &str,
        b_id: Option<&str>,
    ) -> GeneratedSchemaResult {
        fn typed(
            generator: &mut SchemaGenerator,
            schema_id: &str,
            name: &str,
            id: &str,
        ) -> JsonSchema {
            let owned: String = id.to_string();
            generator.resource_subschema(schema_id, name, id, |generator: &mut SchemaGenerator| {
                let leaf: JsonSchema =
                    generator.named_subschema("a::Leaf", "Leaf", |_| string_schema());
                JsonSchema {
                    id: Some(owned),
                    properties: BTreeMap::from([("leaf".to_string(), leaf.into())]),
                    ..JsonSchema::default()
                }
            })
        }
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let mut properties: BTreeMap<String, Schema> = BTreeMap::new();
        properties.insert(
            "a".to_string(),
            typed(&mut generator, "a::A", "A", a_id).into(),
        );
        if let Some(b_id) = b_id {
            properties.insert(
                "b".to_string(),
                typed(&mut generator, "a::B", "B", b_id).into(),
            );
        }
        generator.into_root_schema(JsonSchema {
            properties,
            ..JsonSchema::default()
        })
    }

    #[test]
    fn resource_subschema_with_a_fragment_only_id_is_a_definition_of_the_enclosing_resource() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "A": {"$anchor": "a", "properties": {"leaf": {"$ref": "#/$defs/Leaf"}}},
                "Leaf": {"type": "string"}
            },
            "properties": {"a": {"$ref": "#/$defs/A"}}
        });
        let actual: serde_json::Value =
            fragment_id_types(ReverseCodeGenSettings::default(), "#a", None)
                .expect("generated")
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_with_a_fragment_only_id_is_a_draft_07_definition_keeping_the_id() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "A": {"$id": "#a", "properties": {"leaf": {"$ref": "#/definitions/Leaf"}}},
                "Leaf": {"type": "string"}
            },
            "properties": {"a": {"$ref": "#/definitions/A"}}
        });
        let actual: serde_json::Value =
            fragment_id_types(settings_for(TargetDialect::Draft07), "#a", None)
                .expect("generated")
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_with_a_fragment_only_or_empty_id_leaves_no_dangling_ref_on_any_target() {
        type DanglingByTarget = Vec<(
            TargetDialect,
            &'static str,
            Result<Vec<String>, Vec<ReverseCodeGenError>>,
        )>;
        let targets: [TargetDialect; 6] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
            TargetDialect::OpenApi31,
        ];
        let ids: [&str; 3] = ["#a", "#", ""];
        let expected: DanglingByTarget = targets
            .iter()
            .flat_map(|target| ids.iter().map(move |id| (*target, *id, Ok(Vec::new()))))
            .collect();
        let actual: DanglingByTarget = targets
            .iter()
            .flat_map(|target| {
                ids.iter().map(move |id| {
                    let generated: GeneratedSchemaResult =
                        fragment_id_types(settings_for(*target), id, None);
                    let dangling: Result<Vec<String>, Vec<ReverseCodeGenError>> =
                        generated.map(|generated| {
                            let mut found: Vec<String> = dangling_refs(&generated.to_value());
                            found.extend(dangling_refs(
                                &serde_json::to_value(generated.schema()).expect("model"),
                            ));
                            found
                        });
                    (*target, *id, dangling)
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschema_with_a_fragment_only_id_is_never_written_in_place() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "A": {"$anchor": "a", "properties": {"leaf": {"type": "string"}}}
            },
            "properties": {"a": {"$ref": "#/$defs/A"}}
        });
        let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
            inline_subschemas: true,
            ..ReverseCodeGenSettings::default()
        };
        let actual: serde_json::Value = fragment_id_types(settings, "#a", None)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschemas_with_one_fragment_only_id_are_a_duplicate_anchor_in_draft_07() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::DuplicateAnchor {
                first: "#/definitions/A".to_string(),
                second: "#/definitions/B".to_string(),
                anchor: "a".to_string(),
            }]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_types(settings_for(TargetDialect::Draft07), "#a", Some("#a"))
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschemas_with_one_fragment_only_id_are_a_duplicate_anchor_in_2020_12() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::DuplicateAnchor {
                first: "#/$defs/A".to_string(),
                second: "#/$defs/B".to_string(),
                anchor: "a".to_string(),
            }]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_types(ReverseCodeGenSettings::default(), "#a", Some("#a"))
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschemas_with_different_fragment_only_ids_are_both_definitions_in_draft_07() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> = Ok(serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "A": {"$id": "#a", "properties": {"leaf": {"$ref": "#/definitions/Leaf"}}},
                "B": {"$id": "#b", "properties": {"leaf": {"$ref": "#/definitions/Leaf"}}},
                "Leaf": {"type": "string"}
            },
            "properties": {"a": {"$ref": "#/definitions/A"}, "b": {"$ref": "#/definitions/B"}}
        }));
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_types(settings_for(TargetDialect::Draft07), "#a", Some("#b"))
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn resource_subschemas_with_a_fragment_only_and_an_empty_id_do_not_collide() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> = Ok(serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "A": {"$anchor": "a", "properties": {"leaf": {"$ref": "#/$defs/Leaf"}}},
                "B": {"$id": "", "properties": {"leaf": {"$ref": "#/$defs/Leaf"}}},
                "Leaf": {"type": "string"}
            },
            "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/B"}}
        }));
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_types(ReverseCodeGenSettings::default(), "#a", Some(""))
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    /// The root `a::Root` with the `$id` `root_id`, whose property `self` refers back to it and
    /// whose property `b` is `a::B` with the `$id` `b_id`.
    fn fragment_id_root(
        settings: ReverseCodeGenSettings,
        root_id: &str,
        b_id: &str,
    ) -> GeneratedSchemaResult {
        let root_id_owned: String = root_id.to_string();
        let b_id_owned: String = b_id.to_string();
        SchemaGenerator::new(settings).into_resource_root_schema(
            "a::Root",
            "Root",
            root_id,
            |generator: &mut SchemaGenerator| {
                let back: JsonSchema =
                    generator.resource_subschema("a::Root", "Root", &root_id_owned, |_| {
                        panic!("a pending root must not be rebuilt")
                    });
                let b: JsonSchema =
                    generator.resource_subschema("a::B", "B", &b_id_owned, |_| JsonSchema {
                        id: Some(b_id_owned.clone()),
                        ..integer_schema()
                    });
                JsonSchema {
                    id: Some(root_id_owned.clone()),
                    properties: BTreeMap::from([
                        ("self".to_string(), back.into()),
                        ("b".to_string(), b.into()),
                    ]),
                    ..JsonSchema::default()
                }
            },
        )
    }

    #[test]
    fn into_resource_root_schema_with_a_fragment_only_id_refers_to_itself_as_hash() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> = Ok(serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "#root",
            "definitions": {"B": {"$id": "#b", "type": "integer"}},
            "properties": {"self": {"$ref": "#"}, "b": {"$ref": "#/definitions/B"}}
        }));
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_root(settings_for(TargetDialect::Draft07), "#root", "#b")
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_resource_root_schema_with_a_fragment_only_id_is_a_duplicate_anchor_of_a_definition_in_draft_07()
     {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::DuplicateAnchor {
                first: "#".to_string(),
                second: "#/definitions/B".to_string(),
                anchor: "root".to_string(),
            }]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_root(settings_for(TargetDialect::Draft07), "#root", "#root")
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn into_resource_root_schema_with_a_fragment_only_id_is_a_duplicate_anchor_of_a_definition_in_2020_12()
     {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::DuplicateAnchor {
                first: "#".to_string(),
                second: "#/$defs/B".to_string(),
                anchor: "root".to_string(),
            }]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            fragment_id_root(ReverseCodeGenSettings::default(), "#root", "#root")
                .map(|generated| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_resolves_a_ref_in_a_fragment_id_against_the_enclosing_resource() {
        let expected: Vec<String> = vec!["#/definitions/C".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "definitions": {"B": {"type": "string"}},
            "properties": {
                "a": {"$id": "#a", "properties": {"y": {"$ref": "#/definitions/B"}}},
                "c": {"id": "#c", "properties": {"y": {"$ref": "#/definitions/C"}}}
            }
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_inside_a_fragment_id_definition() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "A": {"$anchor": "a", "properties": {"y": {"$ref": "#/$defs/B"}}},
                "B": {"type": "string"}
            },
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A"}}}}
        });
        let actual: serde_json::Value =
            inlined_fragment_id_definition(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_inside_a_fragment_id_property_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "B": {"type": "string"},
                "Inlined": {
                    "properties": {
                        "x": {"$id": "#x", "properties": {"y": {"$ref": "#/definitions/B"}}}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_fragment_id_property_defs_ref(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_inside_a_draft_04_fragment_id() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "definitions": {
                "A": {"id": "#a", "properties": {"y": {"$ref": "#/definitions/B"}}},
                "B": {"type": "string"}
            },
            "properties": {"s": {"properties": {"x": {"$ref": "#/definitions/A"}}}}
        });
        let actual: serde_json::Value =
            inlined_draft_04_fragment_id(settings_for(TargetDialect::Draft04)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_points_a_fragment_id_ref_at_the_suffixed_entry_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "A": {"$id": "#a", "properties": {"y": {"$ref": "#/definitions/B0"}}},
                "B": {"type": "integer"},
                "B0": {"type": "string"}
            },
            "properties": {
                "h": {"$ref": "#/definitions/B"},
                "s": {"properties": {"x": {"$ref": "#/definitions/A"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_fragment_id_beside_different_hand_written_definitions(settings_for(
                TargetDialect::Draft07,
            ))
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_points_a_fragment_id_ref_at_the_suffixed_entry_in_the_draft_07_model() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "definitions": {"B": {"type": "integer"}},
            "$defs": {
                "A": {"$anchor": "a", "properties": {"y": {"$ref": "#/$defs/B0"}}},
                "B0": {"type": "string"}
            },
            "properties": {
                "h": {"$ref": "#/definitions/B"},
                "s": {"properties": {"x": {"$ref": "#/$defs/A"}}}
            }
        });
        let actual: serde_json::Value = serde_json::to_value(
            inlined_fragment_id_beside_different_hand_written_definitions(settings_for(
                TargetDialect::Draft07,
            ))
            .schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_a_resource_beside_a_fragment_id_untouched() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "A": {"$id": "#a", "properties": {"y": {"$ref": "#/definitions/B"}}},
                "B": {"type": "string"},
                "R": {
                    "$id": "https://example.com/r.json",
                    "definitions": {"B": {"type": "integer"}},
                    "properties": {"y": {"$ref": "#/definitions/B"}}
                }
            },
            "properties": {
                "s": {
                    "properties": {
                        "a": {"$ref": "#/definitions/A"},
                        "r": {"$ref": "#/definitions/R"}
                    }
                }
            }
        });
        let actual: serde_json::Value =
            inlined_resource_beside_fragment_id(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_an_empty_fragment_resource_untouched() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "B": {"type": "string"},
                "Inlined": {
                    "properties": {
                        "x": {"$ref": "#/$defs/B"},
                        "r": {
                            "$id": "https://example.com/r.json#",
                            "definitions": {"B": {"type": "integer"}},
                            "properties": {"y": {"$ref": "#/definitions/B"}}
                        }
                    }
                }
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_empty_fragment_resource(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_refs_below_a_fragment_id_inside_a_resource_untouched() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "B": {"type": "string"},
                "Inlined": {
                    "properties": {
                        "x": {"$ref": "#/$defs/B"},
                        "r": {
                            "$id": "https://example.com/r.json",
                            "definitions": {"B": {"type": "integer"}},
                            "properties": {
                                "f": {
                                    "$anchor": "f",
                                    "properties": {"y": {"$ref": "#/definitions/B"}}
                                }
                            }
                        }
                    }
                }
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_fragment_id_inside_resource(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    // --- a fragment-only `$id` is an anchor of the enclosing resource: the same anchor on a
    // hand-written entry and an inlined definition clashes, a different one does not ---

    /// A hand-written root `definitions` entry `H` with `$id` `hand_written_id`, beside an
    /// inlined standalone schema whose definition `A` has `$id` `inlined_id`.
    fn inlined_id_beside_hand_written_id(
        settings: ReverseCodeGenSettings,
        hand_written_id: &str,
        inlined_id: &str,
    ) -> GeneratedSchemaResult {
        generated_result_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"A": {"$id": inlined_id, "type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            }),
            serde_json::json!({
                "definitions": {"H": {"$id": hand_written_id, "type": "integer"}},
                "properties": {"h": {"$ref": "#/definitions/H"}}
            }),
        )
    }

    /// The anchor `#a` on a hand-written entry `H` and `#b` on an inlined definition `A`.
    fn inlined_different_anchor_beside_hand_written(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        inlined_id_beside_hand_written_id(settings, "#a", "#b").expect("generated")
    }

    /// The anchor `#a` on a hand-written entry `H`, and on `C` inside the inlined resource `A`
    /// (`https://example.com/a.json`), a different resource.
    fn inlined_same_anchor_in_a_nested_resource(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "A": {
                        "$id": "https://example.com/a.json",
                        "definitions": {"C": {"$id": "#a", "type": "string"}},
                        "properties": {"c": {"$ref": "#/definitions/C"}}
                    }
                },
                "properties": {"x": {"$ref": "#/definitions/A"}}
            }),
            serde_json::json!({
                "definitions": {"H": {"$id": "#a", "type": "integer"}},
                "properties": {"h": {"$ref": "#/definitions/H"}}
            }),
        )
    }

    #[test]
    fn an_inlined_definition_with_a_hand_written_entrys_anchor_is_a_duplicate_anchor_on_draft_07() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/H".to_string(),
            second: "#/definitions/A".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult =
            inlined_id_beside_hand_written_id(settings_for(TargetDialect::Draft07), "#a", "#a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_definition_with_a_hand_written_defs_entrys_anchor_is_a_duplicate_anchor_on_draft_04()
     {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/H".to_string(),
            second: "#/definitions/A".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_result_with_inlined(
            settings_for(TargetDialect::Draft04),
            serde_json::json!({
                "$defs": {"A": {"$id": "#a", "type": "string"}},
                "properties": {"x": {"$ref": "#/$defs/A"}}
            }),
            serde_json::json!({
                "$defs": {"H": {"$id": "#a", "type": "integer"}},
                "properties": {"h": {"$ref": "#/$defs/H"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_definition_equal_to_a_hand_written_anchor_entry_merges_into_it_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"A": {"$id": "#a", "type": "string"}},
            "properties": {
                "h": {"$ref": "#/definitions/A"},
                "s": {"properties": {"x": {"$ref": "#/definitions/A"}}}
            }
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "definitions": {"A": {"$id": "#a", "type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            }),
            serde_json::json!({
                "definitions": {"A": {"$id": "#a", "type": "string"}},
                "properties": {"h": {"$ref": "#/definitions/A"}}
            }),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_definition_with_a_different_anchor_than_a_hand_written_entry_is_kept_on_draft_07()
    {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "A": {"$id": "#b", "type": "string"},
                "H": {"$id": "#a", "type": "integer"}
            },
            "properties": {
                "h": {"$ref": "#/definitions/H"},
                "s": {"properties": {"x": {"$ref": "#/definitions/A"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_different_anchor_beside_hand_written(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_in_a_nested_resource_does_not_clash_with_a_root_anchor_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "A": {
                    "$id": "https://example.com/a.json",
                    "definitions": {"C": {"$id": "#a", "type": "string"}},
                    "properties": {"c": {"$ref": "#/definitions/C"}}
                },
                "H": {"$id": "#a", "type": "integer"}
            },
            "properties": {
                "h": {"$ref": "#/definitions/H"},
                "s": {"properties": {"x": {"$ref": "#/definitions/A"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_same_anchor_in_a_nested_resource(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_definition_with_a_hand_written_entrys_anchor_is_a_duplicate_anchor_on_2020_12() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/H".to_string(),
            second: "#/$defs/A".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult =
            inlined_id_beside_hand_written_id(ReverseCodeGenSettings::default(), "#a", "#a");
        assert_eq!(expected, actual);
    }

    // --- a raw (extension) subschema with a fragment-only `$id` has its refs rewritten ---

    /// The standalone schema `B` (a string) in `definitions`, with a `prefixItems` entry
    /// (`$id` `#a`, a raw extension subschema) whose `y` refers to `B`.
    fn inlined_fragment_id_prefix_item(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "prefixItems": [
                    {"$id": "#a", "properties": {"y": {"$ref": "#/definitions/B"}}}
                ]
            }),
            serde_json::json!({}),
        )
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_inside_a_fragment_id_prefix_item() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "B": {"type": "string"},
                "Inlined": {
                    "prefixItems": [
                        {"$anchor": "a", "properties": {"y": {"$ref": "#/$defs/B"}}}
                    ]
                }
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_fragment_id_prefix_item(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_inside_a_fragment_id_prefix_item_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "B": {"type": "string"},
                "Inlined": {
                    "items": [
                        {"$id": "#a", "properties": {"y": {"$ref": "#/definitions/B"}}}
                    ]
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_fragment_id_prefix_item(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    // --- a fragment-only `$id` is written as `$anchor` on a target with `$anchor` ---

    /// The standalone schema whose definition `A` is `definition`, referred to by its pointer
    /// (`x`) and, when its `$id` is a plain-name fragment, by that anchor (`y`), inlined.
    fn inlined_definition_with_id(
        settings: ReverseCodeGenSettings,
        definition: &serde_json::Value,
    ) -> GeneratedSchemaResult {
        let mut properties: serde_json::Value =
            serde_json::json!({"x": {"$ref": "#/definitions/A"}});
        if let Some(anchor) = definition
            .get("$id")
            .and_then(serde_json::Value::as_str)
            .and_then(|id: &str| id.strip_prefix('#'))
            .filter(|name: &&str| !name.is_empty() && !name.starts_with('/'))
        {
            properties["y"] = serde_json::json!({"$ref": format!("#{anchor}")});
        }
        generated_result_with_inlined(
            settings,
            serde_json::json!({"definitions": {"A": definition}, "properties": properties}),
            serde_json::json!({}),
        )
    }

    /// [`inlined_definition_with_id`] with `A` = `{"$id": id, "type": "string"}`.
    fn inlined_fragment_id(settings: ReverseCodeGenSettings, id: &str) -> GeneratedSchemaResult {
        inlined_definition_with_id(settings, &serde_json::json!({"$id": id, "type": "string"}))
    }

    /// The document of a successful [`inlined_fragment_id`] with `#a`.
    fn inlined_anchor_a_document(settings: ReverseCodeGenSettings) -> serde_json::Value {
        inlined_fragment_id(settings, "#a")
            .expect("generated")
            .to_value()
    }

    /// The document of [`inlined_definition_with_id`] with `A` = `definition` in `container`
    /// (`$defs`, `definitions` or `components`, for `components/schemas`), with `y` the `#a` ref.
    fn anchor_document(
        schema_uri: Option<&str>,
        container: &str,
        definition: &serde_json::Value,
    ) -> serde_json::Value {
        let (key, definitions, pointer): (&str, serde_json::Value, &str) = match container {
            "components" => (
                "components",
                serde_json::json!({"schemas": {"A": definition}}),
                "#/components/schemas/A",
            ),
            "definitions" => (
                "definitions",
                serde_json::json!({"A": definition}),
                "#/definitions/A",
            ),
            _ => ("$defs", serde_json::json!({"A": definition}), "#/$defs/A"),
        };
        let mut document: serde_json::Value = serde_json::json!({
            "type": "object",
            key: definitions,
            "properties": {
                "s": {
                    "properties": {
                        "x": {"$ref": pointer},
                        "y": {"$ref": "#a"}
                    }
                }
            }
        });
        if let Some(uri) = schema_uri {
            document["$schema"] = serde_json::json!(uri);
        }
        document
    }

    #[test]
    fn a_fragment_id_is_written_as_an_anchor_on_2020_12() {
        let expected: serde_json::Value = anchor_document(
            Some("https://json-schema.org/draft/2020-12/schema"),
            "$defs",
            &serde_json::json!({"$anchor": "a", "type": "string"}),
        );
        let actual: serde_json::Value =
            inlined_anchor_a_document(ReverseCodeGenSettings::default());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_is_written_as_an_anchor_in_the_2020_12_model_of_2019_09() {
        let expected: serde_json::Value = anchor_document(
            Some("https://json-schema.org/draft/2020-12/schema"),
            "$defs",
            &serde_json::json!({"$anchor": "a", "type": "string"}),
        );
        let actual: serde_json::Value = serde_json::to_value(
            inlined_fragment_id(settings_for(TargetDialect::Draft201909), "#a")
                .expect("generated")
                .schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_is_written_as_an_anchor_on_2019_09() {
        let expected: serde_json::Value = anchor_document(
            Some("https://json-schema.org/draft/2019-09/schema"),
            "$defs",
            &serde_json::json!({"$anchor": "a", "type": "string"}),
        );
        let actual: serde_json::Value =
            inlined_anchor_a_document(settings_for(TargetDialect::Draft201909));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_is_written_as_an_anchor_on_openapi_3_1() {
        let expected: serde_json::Value = anchor_document(
            None,
            "components",
            &serde_json::json!({"$anchor": "a", "type": "string"}),
        );
        let actual: serde_json::Value =
            inlined_anchor_a_document(settings_for(TargetDialect::OpenApi31));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_stays_an_id_on_draft_07() {
        let expected: serde_json::Value = anchor_document(
            Some("http://json-schema.org/draft-07/schema#"),
            "definitions",
            &serde_json::json!({"$id": "#a", "type": "string"}),
        );
        let actual: serde_json::Value =
            inlined_anchor_a_document(settings_for(TargetDialect::Draft07));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_stays_an_id_on_draft_06() {
        let expected: serde_json::Value = anchor_document(
            Some("http://json-schema.org/draft-06/schema#"),
            "definitions",
            &serde_json::json!({"$id": "#a", "type": "string"}),
        );
        let actual: serde_json::Value =
            inlined_anchor_a_document(settings_for(TargetDialect::Draft06));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_stays_an_id_on_draft_04() {
        let expected: serde_json::Value = anchor_document(
            Some("http://json-schema.org/draft-04/schema#"),
            "definitions",
            &serde_json::json!({"id": "#a", "type": "string"}),
        );
        let actual: serde_json::Value =
            inlined_anchor_a_document(settings_for(TargetDialect::Draft04));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_is_unrepresentable_on_openapi_3_0() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::OpenApi30,
                keyword: "$id".to_string(),
                pointer: "/components/schemas/A".to_string(),
            }]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_fragment_id(settings_for(TargetDialect::OpenApi30), "#a")
                .map(|generated: GeneratedSchema| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_written_as_an_anchor_conforms_to_the_2020_12_metaschema() {
        let expected: bool = true;
        let actual: bool =
            crate::meta::is_valid(&inlined_anchor_a_document(ReverseCodeGenSettings::default()));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_written_as_an_anchor_conforms_to_the_2019_09_metaschema() {
        let expected: bool = true;
        let actual: bool = crate::meta::is_valid(&inlined_anchor_a_document(settings_for(
            TargetDialect::Draft201909,
        )));
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_ref_resolves_in_the_model_and_the_document_on_2020_12() {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"y": "s"}}),
            serde_json::json!({"s": {"y": 5}}),
        ];
        let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_fragment_id(ReverseCodeGenSettings::default(), "#a").expect("generated"),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_ref_resolves_in_the_model_and_the_document_on_2019_09() {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"y": "s"}}),
            serde_json::json!({"s": {"y": 5}}),
        ];
        let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_fragment_id(settings_for(TargetDialect::Draft201909), "#a")
                .expect("generated"),
            &instances,
        );
        assert_eq!(expected, actual);
    }

    // --- on a draft 4-7 target the 2020-12 model declares a fragment id's anchor with
    // `$anchor`, and the document writes it back as the fragment the draft reads ---

    /// A definition `A` with `$id` `id`, referred to by `#/definitions/A` (`x`) and by `anchor`
    /// (`y`), inlined.
    fn inlined_fragment_id_ref(
        settings: ReverseCodeGenSettings,
        definition: &serde_json::Value,
        anchor: &str,
    ) -> GeneratedSchemaResult {
        generated_result_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {"A": definition},
                "properties": {"x": {"$ref": "#/definitions/A"}, "y": {"$ref": anchor}}
            }),
            serde_json::json!({}),
        )
    }

    /// The root body with the fragment id `#r`, whose property `p` refers to it.
    fn root_fragment_id(settings: ReverseCodeGenSettings) -> GeneratedSchemaResult {
        generated_result_with_inlined(
            settings,
            serde_json::json!({"type": "string"}),
            serde_json::json!({"$id": "#r", "properties": {"p": {"$ref": "#r"}}}),
        )
    }

    /// The resource `abs.json`, holding the fragment id `#n` and the resource `x.json#a`, and
    /// referring to both, inlined.
    fn nested_fragment_ids(settings: ReverseCodeGenSettings) -> GeneratedSchemaResult {
        generated_result_with_inlined(
            settings,
            serde_json::json!({
                "definitions": {
                    "Abs": {
                        "$id": "https://example.com/abs.json",
                        "definitions": {
                            "N": {"$id": "#n", "type": "integer"},
                            "XA": {"$id": "x.json#a", "type": "string"}
                        },
                        "properties": {"n": {"$ref": "#n"}, "x": {"$ref": "x.json#a"}}
                    }
                },
                "properties": {"y": {"$ref": "#/definitions/Abs"}}
            }),
            serde_json::json!({}),
        )
    }

    /// The model of `generated`, as JSON.
    fn model_value(generated: &GeneratedSchema) -> serde_json::Value {
        serde_json::to_value(generated.schema()).expect("json")
    }

    /// The [`dangling_refs`] of the model and of the document of `generated`, in that order.
    fn model_and_document_dangling_refs(generated: &GeneratedSchema) -> [Vec<String>; 2] {
        [
            dangling_refs(&model_value(generated)),
            dangling_refs(&generated.to_value()),
        ]
    }

    /// Instances of [`inlined_fragment_id_ref`] with a string `A`: valid, then invalid
    /// through the anchor ref.
    fn fragment_id_ref_instances() -> [serde_json::Value; 2] {
        [
            serde_json::json!({"s": {"x": "a", "y": "b"}}),
            serde_json::json!({"s": {"x": "a", "y": 5}}),
        ]
    }

    /// Instances of [`root_fragment_id`]: valid, then invalid through the anchor ref.
    fn root_anchor_instances() -> [serde_json::Value; 2] {
        [
            serde_json::json!({"s": "a", "p": {"s": "b"}}),
            serde_json::json!({"s": "a", "p": {"s": 5}}),
        ]
    }

    /// Instances of [`nested_fragment_ids`]: valid, then invalid through each ref.
    fn nested_anchor_instances() -> [serde_json::Value; 3] {
        [
            serde_json::json!({"s": {"y": {"n": 1, "x": "a"}}}),
            serde_json::json!({"s": {"y": {"n": "a"}}}),
            serde_json::json!({"s": {"y": {"x": 1}}}),
        ]
    }

    /// The model of every target: 2020-12, with `$anchor`.
    fn nested_fragment_ids_model() -> serde_json::Value {
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "Abs": {
                    "$id": "https://example.com/abs.json",
                    "definitions": {
                        "N": {"$anchor": "n", "type": "integer"},
                        "XA": {"$id": "x.json", "$anchor": "a", "type": "string"}
                    },
                    "properties": {"n": {"$ref": "#n"}, "x": {"$ref": "x.json#a"}}
                }
            },
            "properties": {"s": {"properties": {"y": {"$ref": "#/$defs/Abs"}}}}
        })
    }

    /// The model of [`inlined_fragment_id_ref`] with `A` = `definition`.
    fn fragment_id_ref_model(definition: &serde_json::Value, anchor: &str) -> serde_json::Value {
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"A": definition},
            "properties": {
                "s": {"properties": {"x": {"$ref": "#/$defs/A"}, "y": {"$ref": anchor}}}
            }
        })
    }

    /// The tests of one draft 4-7 target, whose identifier keyword is `$id_keyword`.
    macro_rules! fragment_id_model_tests {
        ($dialect:expr, $schema_uri:literal, $id_keyword:literal) => {
            use super::*;

            const DIALECT: TargetDialect = $dialect;

            /// The document of [`inlined_fragment_id_ref`] with `A` = `definition`.
            fn fragment_id_ref_document(
                definition: &serde_json::Value,
                anchor: &str,
            ) -> serde_json::Value {
                serde_json::json!({
                    "$schema": $schema_uri,
                    "type": "object",
                    "definitions": {"A": definition},
                    "properties": {
                        "s": {
                            "properties": {
                                "x": {"$ref": "#/definitions/A"},
                                "y": {"$ref": anchor}
                            }
                        }
                    }
                })
            }

            fn fragment_id(id: &str) -> GeneratedSchemaResult {
                inlined_fragment_id_ref(
                    settings_for(DIALECT),
                    &serde_json::json!({"$id": id, "type": "string"}),
                    id,
                )
            }

            #[test]
            fn a_fragment_id_in_a_definition_is_an_anchor_in_the_model() {
                let expected: serde_json::Value = fragment_id_ref_model(
                    &serde_json::json!({"$anchor": "a", "type": "string"}),
                    "#a",
                );
                let actual: serde_json::Value =
                    model_value(&fragment_id("#a").expect("generated"));
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_in_a_definition_stays_an_id_in_the_document() {
                let expected: serde_json::Value = fragment_id_ref_document(
                    &serde_json::json!({$id_keyword: "#a", "type": "string"}),
                    "#a",
                );
                let actual: serde_json::Value = fragment_id("#a").expect("generated").to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_in_a_definition_leaves_no_dangling_ref() {
                let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
                let actual: [Vec<String>; 2] =
                    model_and_document_dangling_refs(&fragment_id("#a").expect("generated"));
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_in_a_definition_gives_the_model_and_the_document_one_verdict() {
                let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &fragment_id("#a").expect("generated"),
                    &fragment_id_ref_instances(),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_on_the_root_is_an_anchor_in_the_model() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$anchor": "r",
                    "type": "object",
                    "properties": {"p": {"$ref": "#r"}, "s": {"type": "string"}}
                });
                let actual: serde_json::Value =
                    model_value(&root_fragment_id(settings_for(DIALECT)).expect("generated"));
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_on_the_root_stays_an_id_in_the_document() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": $schema_uri,
                    $id_keyword: "#r",
                    "type": "object",
                    "properties": {"p": {"$ref": "#r"}, "s": {"type": "string"}}
                });
                let actual: serde_json::Value = root_fragment_id(settings_for(DIALECT))
                    .expect("generated")
                    .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_on_the_root_leaves_no_dangling_ref() {
                let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
                let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                    &root_fragment_id(settings_for(DIALECT)).expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_on_the_root_gives_the_model_and_the_document_one_verdict() {
                let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &root_fragment_id(settings_for(DIALECT)).expect("generated"),
                    &root_anchor_instances(),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_are_anchors_in_the_model() {
                let expected: serde_json::Value = nested_fragment_ids_model();
                let actual: serde_json::Value =
                    model_value(&nested_fragment_ids(settings_for(DIALECT)).expect("generated"));
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_stay_ids_in_the_document() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": $schema_uri,
                    "type": "object",
                    "definitions": {
                        "Abs": {
                            $id_keyword: "https://example.com/abs.json",
                            "definitions": {
                                "N": {$id_keyword: "#n", "type": "integer"},
                                "XA": {$id_keyword: "x.json#a", "type": "string"}
                            },
                            "properties": {"n": {"$ref": "#n"}, "x": {"$ref": "x.json#a"}}
                        }
                    },
                    "properties": {"s": {"properties": {"y": {"$ref": "#/definitions/Abs"}}}}
                });
                let actual: serde_json::Value = nested_fragment_ids(settings_for(DIALECT))
                    .expect("generated")
                    .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_leave_no_dangling_ref() {
                let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
                let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                    &nested_fragment_ids(settings_for(DIALECT)).expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_give_the_model_and_the_document_one_verdict() {
                let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &nested_fragment_ids(settings_for(DIALECT)).expect("generated"),
                    &nested_anchor_instances(),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_that_is_no_2020_12_anchor_name_is_an_anchor_in_the_model() {
                let expected: [serde_json::Value; 2] = [
                    fragment_id_ref_model(
                        &serde_json::json!({"$anchor": "a:b", "type": "string"}),
                        "#a:b",
                    ),
                    fragment_id_ref_model(
                        &serde_json::json!({"$anchor": "ä", "type": "string"}),
                        "#%C3%A4",
                    ),
                ];
                let actual: [serde_json::Value; 2] = ["#a:b", "#%C3%A4"]
                    .map(|id: &str| model_value(&fragment_id(id).expect("generated")));
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_that_is_no_2020_12_anchor_name_stays_an_id_in_the_document() {
                let expected: [serde_json::Value; 2] = [
                    fragment_id_ref_document(
                        &serde_json::json!({$id_keyword: "#a:b", "type": "string"}),
                        "#a:b",
                    ),
                    fragment_id_ref_document(
                        &serde_json::json!({$id_keyword: "#%C3%A4", "type": "string"}),
                        "#%C3%A4",
                    ),
                ];
                let actual: [serde_json::Value; 2] = ["#a:b", "#%C3%A4"]
                    .map(|id: &str| fragment_id(id).expect("generated").to_value());
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_that_is_no_2020_12_anchor_name_gives_one_verdict() {
                let expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![true, false]; 2]; 2];
                let actual: Vec<Vec<Vec<bool>>> = ["#a:b", "#%C3%A4"]
                    .iter()
                    .map(|id: &&str| {
                        model_and_document_verdicts(
                            &fragment_id(id).expect("generated"),
                            &fragment_id_ref_instances(),
                        )
                    })
                    .collect();
                assert_eq!(expected, actual);
            }

            #[test]
            fn an_empty_fragment_id_is_kept_in_the_model() {
                let expected: serde_json::Value = serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "$defs": {"A": {"$id": "#", "type": "string"}},
                    "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A"}}}}
                });
                let actual: serde_json::Value = model_value(
                    &generated_result_with_inlined(
                        settings_for(DIALECT),
                        serde_json::json!({
                            "definitions": {"A": {"$id": "#", "type": "string"}},
                            "properties": {"x": {"$ref": "#/definitions/A"}}
                        }),
                        serde_json::json!({}),
                    )
                    .expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_beside_an_anchor_of_its_name_is_one_anchor_in_the_model() {
                let expected: serde_json::Value = fragment_id_ref_model(
                    &serde_json::json!({"$anchor": "a", "type": "string"}),
                    "#a",
                );
                let actual: serde_json::Value = model_value(
                    &inlined_fragment_id_ref(
                        settings_for(DIALECT),
                        &serde_json::json!({"$id": "#a", "$anchor": "a", "type": "string"}),
                        "#a",
                    )
                    .expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_beside_an_anchor_of_its_name_is_one_id_in_the_document() {
                let expected: serde_json::Value = fragment_id_ref_document(
                    &serde_json::json!({$id_keyword: "#a", "type": "string"}),
                    "#a",
                );
                let actual: serde_json::Value = inlined_fragment_id_ref(
                    settings_for(DIALECT),
                    &serde_json::json!({"$id": "#a", "$anchor": "a", "type": "string"}),
                    "#a",
                )
                .expect("generated")
                .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_beside_an_anchor_of_another_name_is_unrepresentable() {
                let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                        dialect: DIALECT,
                        keyword: "$anchor".to_string(),
                        pointer: "/definitions/A".to_string(),
                    }]);
                let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    inlined_fragment_id_ref(
                        settings_for(DIALECT),
                        &serde_json::json!({"$id": "#a", "$anchor": "b", "type": "string"}),
                        "#a",
                    )
                    .map(|generated: GeneratedSchema| generated.to_value());
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_hand_written_anchor_is_written_as_a_fragment_id() {
                let expected: serde_json::Value = fragment_id_ref_document(
                    &serde_json::json!({$id_keyword: "#a", "type": "string"}),
                    "#a",
                );
                let actual: serde_json::Value = inlined_fragment_id_ref(
                    settings_for(DIALECT),
                    &serde_json::json!({"$anchor": "a", "type": "string"}),
                    "#a",
                )
                .expect("generated")
                .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_hand_written_anchor_gives_the_model_and_the_document_one_verdict() {
                let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &inlined_fragment_id_ref(
                        settings_for(DIALECT),
                        &serde_json::json!({"$anchor": "a", "type": "string"}),
                        "#a",
                    )
                    .expect("generated"),
                    &fragment_id_ref_instances(),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_hand_written_anchor_beside_a_resource_id_joins_it_as_its_fragment() {
                let expected: serde_json::Value = fragment_id_ref_document(
                    &serde_json::json!({
                        $id_keyword: "https://example.com/r.json#a",
                        "type": "string"
                    }),
                    "https://example.com/r.json#a",
                );
                let actual: serde_json::Value = inlined_fragment_id_ref(
                    settings_for(DIALECT),
                    &serde_json::json!({
                        "$id": "https://example.com/r.json",
                        "$anchor": "a",
                        "type": "string"
                    }),
                    "https://example.com/r.json#a",
                )
                .expect("generated")
                .to_value();
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_hand_written_anchor_and_a_fragment_id_of_one_name_are_a_duplicate_anchor() {
                let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    Err(vec![ReverseCodeGenError::DuplicateAnchor {
                        first: "#/definitions/A".to_string(),
                        second: "#/definitions/B".to_string(),
                        anchor: "a".to_string(),
                    }]);
                let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    generated_result_with_inlined(
                        settings_for(DIALECT),
                        serde_json::json!({
                            "definitions": {
                                "A": {"$id": "#a", "type": "string"},
                                "B": {"$anchor": "a", "type": "integer"}
                            },
                            "properties": {
                                "y": {"$ref": "#a"},
                                "z": {"$ref": "#/definitions/B"}
                            }
                        }),
                        serde_json::json!({}),
                    )
                    .map(|generated: GeneratedSchema| generated.to_value());
                assert_eq!(expected, actual);
            }
        };
    }

    mod fragment_id_model_draft_04 {
        fragment_id_model_tests!(
            TargetDialect::Draft04,
            "http://json-schema.org/draft-04/schema#",
            "id"
        );

        /// A definition with the hand-written draft-04 identifier `"id": "#a"`.
        fn draft_04_fragment_id() -> GeneratedSchemaResult {
            inlined_fragment_id_ref(
                settings_for(DIALECT),
                &serde_json::json!({"id": "#a", "type": "string"}),
                "#a",
            )
        }

        /// The resource `abs.json` holding the raw definition `N` with `"id": "#n"`, which it
        /// refers to, inlined.
        fn draft_04_fragment_id_in_a_resource() -> GeneratedSchemaResult {
            generated_result_with_inlined(
                settings_for(DIALECT),
                serde_json::json!({
                    "definitions": {
                        "Abs": {
                            "$id": "https://example.com/abs.json",
                            "definitions": {"N": {"id": "#n", "type": "integer"}},
                            "properties": {"n": {"$ref": "#n"}}
                        }
                    },
                    "properties": {"y": {"$ref": "#/definitions/Abs"}}
                }),
                serde_json::json!({}),
            )
        }

        #[test]
        fn a_draft_04_fragment_id_in_a_definition_is_an_anchor_in_the_model() {
            let expected: serde_json::Value =
                fragment_id_ref_model(&serde_json::json!({"$anchor": "a", "type": "string"}), "#a");
            let actual: serde_json::Value =
                model_value(&draft_04_fragment_id().expect("generated"));
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_draft_04_fragment_id_in_a_definition_gives_the_model_and_the_document_one_verdict() {
            let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
            let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                &draft_04_fragment_id().expect("generated"),
                &fragment_id_ref_instances(),
            );
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_draft_04_fragment_id_in_a_raw_definition_is_an_anchor_in_the_model() {
            let expected: serde_json::Value = serde_json::json!({
                "$id": "https://example.com/abs.json",
                "definitions": {"N": {"$anchor": "n", "type": "integer"}},
                "properties": {"n": {"$ref": "#n"}}
            });
            let actual: serde_json::Value = model_value(
                &draft_04_fragment_id_in_a_resource().expect("generated"),
            )["$defs"]["Abs"]
                .clone();
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_draft_04_fragment_id_in_a_raw_definition_stays_an_id_in_the_document() {
            let expected: serde_json::Value = serde_json::json!({
                "id": "https://example.com/abs.json",
                "definitions": {"N": {"id": "#n", "type": "integer"}},
                "properties": {"n": {"$ref": "#n"}}
            });
            let actual: serde_json::Value = draft_04_fragment_id_in_a_resource()
                .expect("generated")
                .to_value()["definitions"]["Abs"]
                .clone();
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_draft_04_fragment_id_in_a_raw_definition_leaves_no_dangling_ref() {
            let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
            let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                &draft_04_fragment_id_in_a_resource().expect("generated"),
            );
            assert_eq!(expected, actual);
        }

        /// The standalone `standalone` inlined, on the draft-04 target.
        fn draft_04_inlined(standalone: serde_json::Value) -> GeneratedSchemaResult {
            generated_result_with_inlined(settings_for(DIALECT), standalone, serde_json::json!({}))
        }

        /// A raw `"id": "#a"` two `not`s deep, which `n` refers to.
        fn draft_04_fragment_id_under_not() -> GeneratedSchemaResult {
            draft_04_inlined(serde_json::json!({
                "properties": {
                    "y": {"not": {"not": {"id": "#a", "type": "string"}}},
                    "n": {"$ref": "#a"}
                }
            }))
        }

        /// A raw `"id": "#a"` in a schema dependency, which `n` refers to.
        fn draft_04_fragment_id_in_a_dependency() -> GeneratedSchemaResult {
            draft_04_inlined(serde_json::json!({
                "dependencies": {"d": {"id": "#a", "type": "string"}},
                "properties": {"n": {"$ref": "#a"}}
            }))
        }

        /// Instances of a schema whose `n` must be a string: valid, then invalid.
        fn string_n_instances() -> [serde_json::Value; 2] {
            [
                serde_json::json!({"s": {"n": "x"}}),
                serde_json::json!({"s": {"n": 5}}),
            ]
        }

        #[test]
        fn a_raw_draft_04_fragment_id_under_not_leaves_no_dangling_ref() {
            let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
            let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                &draft_04_fragment_id_under_not().expect("generated"),
            );
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_raw_draft_04_fragment_id_under_not_gives_the_model_and_the_document_one_verdict() {
            let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
            let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                &draft_04_fragment_id_under_not().expect("generated"),
                &string_n_instances(),
            );
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_raw_draft_04_fragment_id_in_a_dependency_leaves_no_dangling_ref() {
            let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
            let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                &draft_04_fragment_id_in_a_dependency().expect("generated"),
            );
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_raw_draft_04_fragment_id_in_a_dependency_gives_the_model_and_the_document_one_verdict()
        {
            let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
            let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                &draft_04_fragment_id_in_a_dependency().expect("generated"),
                &string_n_instances(),
            );
            assert_eq!(expected, actual);
        }

        /// A definition with the draft-04 id `r.json#a`, and a ref `#a` in the root resource.
        fn draft_04_resource_id_with_a_fragment() -> GeneratedSchemaResult {
            draft_04_inlined(serde_json::json!({
                "definitions": {"A": {"id": "https://example.com/r.json#a", "type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/A"}, "n": {"$ref": "#a"}}
            }))
        }

        #[test]
        fn a_draft_04_resource_id_with_a_fragment_is_an_id_and_an_anchor_in_the_model() {
            let expected: serde_json::Value = serde_json::json!({
                "$id": "https://example.com/r.json",
                "$anchor": "a",
                "type": "string"
            });
            let actual: serde_json::Value = model_value(
                &draft_04_resource_id_with_a_fragment().expect("generated"),
            )["$defs"]["A"]
                .clone();
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_root_ref_to_the_anchor_of_a_draft_04_resource_id_dangles_in_the_model_and_the_document()
         {
            let expected: [Vec<String>; 2] = [vec!["#a".to_string()], vec!["#a".to_string()]];
            let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                &draft_04_resource_id_with_a_fragment().expect("generated"),
            );
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_draft_04_id_beside_an_id_is_unrepresentable() {
            let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                    dialect: DIALECT,
                    keyword: "$id".to_string(),
                    pointer: "/definitions/Inlined/properties/y/not".to_string(),
                }]);
            let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                draft_04_inlined(serde_json::json!({
                    "properties": {
                        "y": {"not": {"id": "#a", "$id": "https://example.com/b.json", "type": "string"}}
                    }
                }))
                .map(|generated: GeneratedSchema| generated.to_value());
            assert_eq!(expected, actual);
        }

        #[test]
        fn a_draft_04_fragment_id_beside_an_anchor_of_another_name_is_unrepresentable() {
            let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                    dialect: DIALECT,
                    keyword: "$id".to_string(),
                    pointer: "/definitions/Inlined/properties/y/not".to_string(),
                }]);
            let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                draft_04_inlined(serde_json::json!({
                    "properties": {
                        "y": {"not": {"id": "#a", "$anchor": "b", "type": "string"}}
                    }
                }))
                .map(|generated: GeneratedSchema| generated.to_value());
            assert_eq!(expected, actual);
        }
    }

    mod fragment_id_model_draft_06 {
        fragment_id_model_tests!(
            TargetDialect::Draft06,
            "http://json-schema.org/draft-06/schema#",
            "$id"
        );
    }

    mod fragment_id_model_draft_07 {
        fragment_id_model_tests!(
            TargetDialect::Draft07,
            "http://json-schema.org/draft-07/schema#",
            "$id"
        );

        /// Draft 7 has no `$anchor`: the resource reads it as an unknown keyword, in the model
        /// and in the document alike, so it is kept as written.
        #[test]
        fn an_anchor_in_an_embedded_draft_07_resource_is_kept_as_an_unknown_keyword() {
            let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                Ok(serde_json::json!({
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "definitions": {
                        "E": {
                            "$schema": "http://json-schema.org/draft-07/schema#",
                            "$id": "https://example.com/e.json",
                            "properties": {
                                "f": {"$id": "#f", "$anchor": "g", "type": "string"}
                            }
                        }
                    },
                    "properties": {
                        "s": {"properties": {"y": {"$ref": "#/definitions/E"}}}
                    }
                }));
            let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                generated_result_with_inlined(
                    settings_for(DIALECT),
                    serde_json::json!({
                        "definitions": {
                            "E": {
                                "$schema": "http://json-schema.org/draft-07/schema#",
                                "$id": "https://example.com/e.json",
                                "properties": {
                                    "f": {"$id": "#f", "$anchor": "g", "type": "string"}
                                }
                            }
                        },
                        "properties": {"y": {"$ref": "#/definitions/E"}}
                    }),
                    serde_json::json!({}),
                )
                .map(|generated: GeneratedSchema| generated.to_value());
            assert_eq!(expected, actual);
        }
    }

    /// The tests of a target with `$anchor`, where the model is the document's own form.
    macro_rules! fragment_id_anchor_target_tests {
        ($dialect:expr) => {
            use super::*;

            const DIALECT: TargetDialect = $dialect;

            #[test]
            fn a_fragment_id_in_a_definition_leaves_no_dangling_ref() {
                let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
                let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                    &inlined_fragment_id_ref(
                        settings_for(DIALECT),
                        &serde_json::json!({"$id": "#a", "type": "string"}),
                        "#a",
                    )
                    .expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_on_the_root_leaves_no_dangling_ref() {
                let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
                let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                    &root_fragment_id(settings_for(DIALECT)).expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_on_the_root_gives_the_model_and_the_document_one_verdict() {
                let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &root_fragment_id(settings_for(DIALECT)).expect("generated"),
                    &root_anchor_instances(),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_are_anchors_in_the_model() {
                let expected: serde_json::Value = nested_fragment_ids_model();
                let actual: serde_json::Value =
                    model_value(&nested_fragment_ids(settings_for(DIALECT)).expect("generated"));
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_leave_no_dangling_ref() {
                let expected: [Vec<String>; 2] = [Vec::new(), Vec::new()];
                let actual: [Vec<String>; 2] = model_and_document_dangling_refs(
                    &nested_fragment_ids(settings_for(DIALECT)).expect("generated"),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn fragment_ids_in_a_nested_resource_give_the_model_and_the_document_one_verdict() {
                let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 2];
                let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                    &nested_fragment_ids(settings_for(DIALECT)).expect("generated"),
                    &nested_anchor_instances(),
                );
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_fragment_id_that_is_no_anchor_name_is_unrepresentable() {
                let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                        dialect: DIALECT,
                        keyword: "$id".to_string(),
                        pointer: "/$defs/A".to_string(),
                    }]);
                let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    inlined_fragment_id_ref(
                        settings_for(DIALECT),
                        &serde_json::json!({"$id": "#%C3%A4", "type": "string"}),
                        "#%C3%A4",
                    )
                    .map(|generated: GeneratedSchema| generated.to_value());
                assert_eq!(expected, actual);
            }

            #[test]
            fn a_hand_written_anchor_and_a_fragment_id_of_one_name_are_a_duplicate_anchor() {
                let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    Err(vec![ReverseCodeGenError::DuplicateAnchor {
                        first: "#/$defs/A".to_string(),
                        second: "#/$defs/B".to_string(),
                        anchor: "a".to_string(),
                    }]);
                let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
                    generated_result_with_inlined(
                        settings_for(DIALECT),
                        serde_json::json!({
                            "definitions": {
                                "A": {"$id": "#a", "type": "string"},
                                "B": {"$anchor": "a", "type": "integer"}
                            },
                            "properties": {
                                "y": {"$ref": "#a"},
                                "z": {"$ref": "#/definitions/B"}
                            }
                        }),
                        serde_json::json!({}),
                    )
                    .map(|generated: GeneratedSchema| generated.to_value());
                assert_eq!(expected, actual);
            }
        };
    }

    mod fragment_id_anchor_target_2019_09 {
        fragment_id_anchor_target_tests!(TargetDialect::Draft201909);
    }

    mod fragment_id_anchor_target_2020_12 {
        fragment_id_anchor_target_tests!(TargetDialect::Draft202012);
    }

    #[test]
    fn dangling_refs_reads_anchors_the_way_the_documents_draft_declares_them() {
        let expected: Vec<Vec<String>> = vec![vec!["#b".to_string()], vec!["#a".to_string()]];
        let document = |schema: &str| {
            serde_json::json!({
                "$schema": schema,
                "definitions": {"A": {"$id": "#a"}, "B": {"$anchor": "b"}},
                "properties": {"a": {"$ref": "#a"}, "b": {"$ref": "#b"}}
            })
        };
        let actual: Vec<Vec<String>> = [
            "http://json-schema.org/draft-07/schema#",
            "https://json-schema.org/draft/2020-12/schema",
        ]
        .map(|schema: &str| dangling_refs(&document(schema)))
        .into_iter()
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_reads_an_anchor_only_in_its_own_resource() {
        let expected: Vec<String> = vec!["#n".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "definitions": {
                "R": {"$id": "https://example.com/r.json", "definitions": {"N": {"$anchor": "n"}}}
            },
            "properties": {"n": {"$ref": "#n"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_reads_no_draft_04_id_in_a_draft_07_document() {
        let expected: Vec<String> = vec!["#a".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"A": {"id": "#a"}},
            "properties": {"a": {"$ref": "#a"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_reads_no_anchor_in_a_value_that_is_no_subschema() {
        let expected: [Vec<String>; 2] = [vec!["#a".to_string()], vec!["#a".to_string()]];
        let actual: [Vec<String>; 2] = [
            dangling_refs(&serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "enum": [{"$id": "#a"}],
                "properties": {"a": {"$ref": "#a"}}
            })),
            dangling_refs(&serde_json::json!({
                "examples": [{"$anchor": "a"}],
                "properties": {"a": {"$ref": "#a"}}
            })),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_reads_no_dynamic_anchor_in_a_2019_09_document() {
        let expected: Vec<String> = vec!["#a".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {"A": {"$dynamicAnchor": "a"}},
            "properties": {"a": {"$ref": "#a"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_reads_an_embedded_resource_by_its_own_draft() {
        let embedded = |definition: serde_json::Value| {
            serde_json::json!({
                "$defs": {
                    "E": {
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "https://example.com/e.json",
                        "definitions": {"A": definition},
                        "properties": {"a": {"$ref": "#a"}}
                    }
                },
                "properties": {"e": {"$ref": "#/$defs/E"}}
            })
        };
        let expected: [Vec<String>; 2] = [vec!["#a".to_string()], Vec::new()];
        let actual: [Vec<String>; 2] = [
            dangling_refs(&embedded(serde_json::json!({"$anchor": "a"}))),
            dangling_refs(&embedded(serde_json::json!({"$id": "#a"}))),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn dangling_refs_reads_no_fragment_id_beside_a_ref_in_draft_07() {
        let expected: Vec<String> = vec!["#a".to_string()];
        let actual: Vec<String> = dangling_refs(&serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"A": {"$id": "#a", "$ref": "#/definitions/B"}, "B": {}},
            "properties": {"a": {"$ref": "#a"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_beside_an_anchor_of_its_name_leaves_only_the_anchor() {
        let expected: serde_json::Value = anchor_document(
            Some("https://json-schema.org/draft/2020-12/schema"),
            "$defs",
            &serde_json::json!({"$anchor": "a", "type": "string"}),
        );
        let actual: serde_json::Value = inlined_definition_with_id(
            ReverseCodeGenSettings::default(),
            &serde_json::json!({"$id": "#a", "$anchor": "a", "type": "string"}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    /// The single error that `A`'s `$id` is unrepresentable on `dialect`.
    fn unrepresentable_id_at_a(dialect: TargetDialect) -> GeneratedSchemaResult {
        Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect,
            keyword: "$id".to_string(),
            pointer: "/$defs/A".to_string(),
        }])
    }

    #[test]
    fn a_fragment_id_beside_an_anchor_of_another_name_is_unrepresentable() {
        let expected: GeneratedSchemaResult = unrepresentable_id_at_a(TargetDialect::Draft202012);
        let actual: GeneratedSchemaResult = inlined_definition_with_id(
            ReverseCodeGenSettings::default(),
            &serde_json::json!({"$id": "#a", "$anchor": "b", "type": "string"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_empty_fragment_id_is_kept_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"A": {"$id": "#", "type": "string"}},
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A"}}}}
        });
        let actual: serde_json::Value = inlined_fragment_id(ReverseCodeGenSettings::default(), "#")
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_json_pointer_fragment_id_is_unrepresentable_on_2020_12() {
        let expected: GeneratedSchemaResult = unrepresentable_id_at_a(TargetDialect::Draft202012);
        let actual: GeneratedSchemaResult =
            inlined_fragment_id(ReverseCodeGenSettings::default(), "#/a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_starting_with_a_digit_is_unrepresentable_on_2020_12() {
        let expected: GeneratedSchemaResult = unrepresentable_id_at_a(TargetDialect::Draft202012);
        let actual: GeneratedSchemaResult =
            inlined_fragment_id(ReverseCodeGenSettings::default(), "#1a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_with_a_colon_is_unrepresentable_on_2020_12() {
        let expected: GeneratedSchemaResult = unrepresentable_id_at_a(TargetDialect::Draft202012);
        let actual: GeneratedSchemaResult =
            inlined_fragment_id(ReverseCodeGenSettings::default(), "#a:b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_with_a_colon_is_an_anchor_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "a:b", "type": "string"});
        let actual: serde_json::Value =
            inlined_fragment_id(settings_for(TargetDialect::Draft201909), "#a:b")
                .expect("generated")
                .to_value()["$defs"]["A"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_starting_with_an_underscore_is_an_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "_a", "type": "string"});
        let actual: serde_json::Value =
            inlined_fragment_id(ReverseCodeGenSettings::default(), "#_a")
                .expect("generated")
                .to_value()["$defs"]["A"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_starting_with_an_underscore_is_unrepresentable_on_2019_09() {
        let expected: GeneratedSchemaResult = unrepresentable_id_at_a(TargetDialect::Draft201909);
        let actual: GeneratedSchemaResult =
            inlined_fragment_id(settings_for(TargetDialect::Draft201909), "#_a");
        assert_eq!(expected, actual);
    }

    // --- a percent-encoded fragment id is decoded before it becomes an `$anchor` ---

    #[test]
    fn a_percent_encoded_fragment_id_is_decoded_into_an_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "a", "type": "string"});
        let actual: serde_json::Value =
            inlined_fragment_id(ReverseCodeGenSettings::default(), "#%61")
                .expect("generated")
                .to_value()["$defs"]["A"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_fragment_id_is_decoded_into_an_anchor_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "a", "type": "string"});
        let actual: serde_json::Value =
            inlined_fragment_id(settings_for(TargetDialect::Draft201909), "#%61")
                .expect("generated")
                .to_value()["$defs"]["A"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_resource_id_fragment_is_decoded_into_an_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/a.json",
            "$anchor": "ab",
            "type": "string"
        });
        let actual: serde_json::Value = inlined_fragment_id(
            ReverseCodeGenSettings::default(),
            "https://example.com/a.json#a%62",
        )
        .expect("generated")
        .to_value()["$defs"]["A"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_anchor_ref_resolves_in_the_model_and_the_document_on_2020_12_and_2019_09()
    {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"y": "s"}}),
            serde_json::json!({"s": {"y": 5}}),
        ];
        let expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![true, false]; 2]; 2];
        let actual: Vec<Vec<Vec<bool>>> = [
            ReverseCodeGenSettings::default(),
            settings_for(TargetDialect::Draft201909),
        ]
        .into_iter()
        .map(|settings: ReverseCodeGenSettings| {
            model_and_document_verdicts(
                &inlined_fragment_id(settings, "#%61").expect("generated"),
                &instances,
            )
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_fragment_id_and_its_decoded_anchor_are_one_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "a", "type": "string"});
        let actual: serde_json::Value = inlined_definition_with_id(
            ReverseCodeGenSettings::default(),
            &serde_json::json!({"$id": "#%61", "$anchor": "a", "type": "string"}),
        )
        .expect("generated")
        .to_value()["$defs"]["A"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn percent_encoded_fragment_ids_that_decode_to_no_anchor_name_are_unrepresentable() {
        let cases: [(TargetDialect, &str); 6] = [
            (TargetDialect::Draft202012, "#%2Fa"),
            (TargetDialect::Draft202012, "#%zz"),
            (TargetDialect::Draft202012, "#%6"),
            (TargetDialect::Draft202012, "#%C3%A9"),
            (TargetDialect::Draft202012, "#a%3Ab"),
            (TargetDialect::Draft201909, "#%5Fa"),
        ];
        let expected: Vec<GeneratedSchemaResult> = cases
            .iter()
            .map(|(target, _)| unrepresentable_id_at_a(*target))
            .collect();
        let actual: Vec<GeneratedSchemaResult> = cases
            .iter()
            .map(|(target, id)| inlined_fragment_id(settings_for(*target), id))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_colon_is_an_anchor_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "a:b", "type": "string"});
        let actual: serde_json::Value =
            inlined_fragment_id(settings_for(TargetDialect::Draft201909), "#a%3Ab")
                .expect("generated")
                .to_value()["$defs"]["A"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_percent_encoded_fragment_id_is_written_decoded_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({"$id": "#a", "type": "string"});
        let actual: serde_json::Value =
            inlined_fragment_id(settings_for(TargetDialect::Draft07), "#%61")
                .expect("generated")
                .to_value()["definitions"]["A"]
                .clone();
        assert_eq!(expected, actual);
    }

    // --- subschemas are found by the 2020-12 model's keyword table, whatever the target ---

    /// The root whose property `s` is the standalone schema `standalone`, inlined.
    fn inlined_raw(target: TargetDialect, standalone: serde_json::Value) -> GeneratedSchemaResult {
        generated_result_with_inlined(settings_for(target), standalone, serde_json::json!({}))
    }

    /// The document of a successful [`inlined_raw`].
    fn inlined_raw_document(
        target: TargetDialect,
        standalone: serde_json::Value,
    ) -> serde_json::Value {
        inlined_raw(target, standalone)
            .expect("generated")
            .to_value()
    }

    #[test]
    fn a_fragment_id_in_a_prefix_item_is_an_anchor_in_items_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "$defs": {
                "B": {"type": "string"},
                "Inlined": {
                    "items": [
                        {"$anchor": "a", "properties": {"y": {"$ref": "#/$defs/B"}}}
                    ]
                }
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_fragment_id_prefix_item(settings_for(TargetDialect::Draft201909)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_in_a_prefix_item_conforms_to_the_2019_09_metaschema() {
        let expected: bool = true;
        let actual: bool = crate::meta::is_valid(
            &inlined_fragment_id_prefix_item(settings_for(TargetDialect::Draft201909)).to_value(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_in_a_prefix_item_is_an_anchor_in_the_2020_12_model_of_2019_09() {
        let expected: serde_json::Value = serde_json::json!([
            {"$anchor": "a", "properties": {"y": {"$ref": "#/$defs/B"}}}
        ]);
        let actual: serde_json::Value = serde_json::to_value(
            inlined_fragment_id_prefix_item(settings_for(TargetDialect::Draft201909)).schema(),
        )
        .expect("serialized")["$defs"]["Inlined"]["prefixItems"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_in_a_prefix_item_is_an_anchor_on_openapi_3_1() {
        let expected: serde_json::Value = serde_json::json!({"prefixItems": [{"$anchor": "a"}]});
        let actual: serde_json::Value = inlined_raw_document(
            TargetDialect::OpenApi31,
            serde_json::json!({"prefixItems": [{"$id": "#a"}]}),
        )["components"]["schemas"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// A standalone schema with a fragment id under each keyword whose subschemas both the
    /// 2019-09 and the 2020-12 table walk, behind a raw `not`: `$defs`, `definitions`,
    /// `dependentSchemas`, `dependencies`, a single `items`, `contentSchema` and
    /// `unevaluatedItems`.
    fn fragment_ids_under_shared_keywords() -> serde_json::Value {
        serde_json::json!({
            "not": {
                "$defs": {"D": {"$id": "#d"}},
                "definitions": {"E": {"$id": "#e"}},
                "dependentSchemas": {"p": {"$id": "#f"}},
                "dependencies": {"q": {"$id": "#g"}},
                "items": {"$id": "#h"},
                "contentSchema": {"$id": "#i"},
                "unevaluatedItems": {"$id": "#j"}
            }
        })
    }

    #[test]
    fn fragment_ids_under_keywords_both_tables_share_are_anchors_on_2019_09_and_openapi_3_1() {
        let expected_not: serde_json::Value = serde_json::json!({
            "$defs": {"D": {"$anchor": "d"}},
            "definitions": {"E": {"$anchor": "e"}},
            "dependentSchemas": {"p": {"$anchor": "f"}},
            "dependencies": {"q": {"$anchor": "g"}},
            "items": {"$anchor": "h"},
            "contentSchema": {"$anchor": "i"},
            "unevaluatedItems": {"$anchor": "j"}
        });
        let expected: Vec<serde_json::Value> = vec![expected_not; 2];
        let actual: Vec<serde_json::Value> = [TargetDialect::Draft201909, TargetDialect::OpenApi31]
            .into_iter()
            .map(|target: TargetDialect| {
                let document: serde_json::Value =
                    inlined_raw_document(target, fragment_ids_under_shared_keywords());
                let inlined: &serde_json::Value = match target {
                    TargetDialect::OpenApi31 => &document["components"]["schemas"]["Inlined"],
                    _ => &document["$defs"]["Inlined"],
                };
                inlined["not"].clone()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_ids_under_keywords_both_tables_share_conform_to_the_2019_09_metaschema() {
        let expected: bool = true;
        let actual: bool = crate::meta::is_valid(&inlined_raw_document(
            TargetDialect::Draft201909,
            fragment_ids_under_shared_keywords(),
        ));
        assert_eq!(expected, actual);
    }

    /// A standalone schema with a fragment id under the keywords only the 2019-09 table walks
    /// (`additionalItems`, the array form of `items`), behind a raw `not`.
    fn fragment_ids_under_2019_09_only_keywords() -> serde_json::Value {
        serde_json::json!({
            "not": {
                "items": [{"$id": "#a"}],
                "additionalItems": {"$id": "#b"}
            }
        })
    }

    #[test]
    fn fragment_ids_under_2019_09_only_keywords_are_anchors_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "items": [{"$anchor": "a"}],
            "additionalItems": {"$anchor": "b"}
        });
        let actual: serde_json::Value = inlined_raw_document(
            TargetDialect::Draft201909,
            fragment_ids_under_2019_09_only_keywords(),
        )["$defs"]["Inlined"]["not"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_ids_under_2019_09_only_keywords_conform_to_the_2019_09_metaschema() {
        let expected: bool = true;
        let actual: bool = crate::meta::is_valid(&inlined_raw_document(
            TargetDialect::Draft201909,
            fragment_ids_under_2019_09_only_keywords(),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_ids_under_2019_09_only_keywords_are_no_schemas_on_openapi_3_1() {
        let expected: serde_json::Value = fragment_ids_under_2019_09_only_keywords()["not"].clone();
        let actual: serde_json::Value = inlined_raw_document(
            TargetDialect::OpenApi31,
            fragment_ids_under_2019_09_only_keywords(),
        )["properties"]["s"]["not"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_beside_a_dynamic_anchor_of_its_name_is_one_anchor_on_openapi_3_1() {
        let expected: serde_json::Value = serde_json::json!({
            "prefixItems": [
                {"$anchor": "a", "$dynamicAnchor": "a"},
                {"$dynamicRef": "#a"}
            ]
        });
        let actual: serde_json::Value = inlined_raw_document(
            TargetDialect::OpenApi31,
            serde_json::json!({
                "prefixItems": [
                    {"$id": "#a", "$dynamicAnchor": "a"},
                    {"$dynamicRef": "#a"}
                ]
            }),
        )["components"]["schemas"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_equal_to_another_schemas_dynamic_anchor_is_a_duplicate_anchor_on_openapi_3_1()
    {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/components/schemas/Inlined/prefixItems/1".to_string(),
            second: "#/components/schemas/Inlined/prefixItems/0".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = inlined_raw(
            TargetDialect::OpenApi31,
            serde_json::json!({
                "prefixItems": [{"$id": "#a"}, {"$dynamicAnchor": "a"}]
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_equal_to_another_schemas_dynamic_anchor_is_no_duplicate_on_2019_09() {
        let expected: GeneratedSchemaResult =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft201909,
                keyword: "$dynamicAnchor".to_string(),
                pointer: "/$defs/Inlined/items/1".to_string(),
            }]);
        let actual: GeneratedSchemaResult = inlined_raw(
            TargetDialect::Draft201909,
            serde_json::json!({
                "prefixItems": [{"$id": "#a"}, {"$dynamicAnchor": "a"}]
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_in_a_prefix_item_of_an_embedded_2019_09_resource_stays_an_id_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/a.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "prefixItems": [{"$id": "#a"}],
            "items": [{"$anchor": "b"}]
        });
        let actual: serde_json::Value = inlined_definition_with_id(
            ReverseCodeGenSettings::default(),
            &serde_json::json!({
                "$id": "https://example.com/a.json",
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "prefixItems": [{"$id": "#a"}],
                "items": [{"$id": "#b"}]
            }),
        )
        .expect("generated")
        .to_value()["$defs"]["A"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_resource_id_with_a_fragment_is_split_into_id_and_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "A": {"$id": "https://example.com/a.json", "$anchor": "a", "type": "string"}
            },
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A"}}}}
        });
        let actual: serde_json::Value = inlined_fragment_id(
            ReverseCodeGenSettings::default(),
            "https://example.com/a.json#a",
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_inside_an_embedded_draft_07_resource_stays_an_id_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "A": {
                    "$id": "https://example.com/a.json",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "definitions": {"C": {"$id": "#c", "type": "string"}},
                    "properties": {"c": {"$ref": "#/definitions/C"}}
                }
            },
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/A"}}}}
        });
        let actual: serde_json::Value = inlined_definition_with_id(
            ReverseCodeGenSettings::default(),
            &serde_json::json!({
                "$id": "https://example.com/a.json",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "definitions": {"C": {"$id": "#c", "type": "string"}},
                "properties": {"c": {"$ref": "#/definitions/C"}}
            }),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_definition_with_a_hand_written_entrys_anchor_is_a_duplicate_anchor_on_2019_09() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/H".to_string(),
            second: "#/$defs/A".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult =
            inlined_id_beside_hand_written_id(settings_for(TargetDialect::Draft201909), "#a", "#a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_fragment_id_with_a_hand_written_anchors_name_is_a_duplicate_anchor_on_2020_12() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/$defs/H".to_string(),
            second: "#/$defs/A".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_result_with_inlined(
            ReverseCodeGenSettings::default(),
            serde_json::json!({
                "definitions": {"A": {"$id": "#a", "type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/A"}}
            }),
            serde_json::json!({
                "$defs": {"H": {"$anchor": "a", "type": "integer"}},
                "properties": {"h": {"$ref": "#/$defs/H"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_anchors_beside_each_other_are_kept_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "definitions": {"H": {"$anchor": "a", "type": "integer"}},
            "$defs": {"A": {"$anchor": "b", "type": "string"}},
            "properties": {
                "h": {"$ref": "#/definitions/H"},
                "s": {"properties": {"x": {"$ref": "#/$defs/A"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_different_anchor_beside_hand_written(ReverseCodeGenSettings::default())
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_in_a_nested_resource_does_not_clash_with_a_root_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "definitions": {"H": {"$anchor": "a", "type": "integer"}},
            "$defs": {
                "A": {
                    "$id": "https://example.com/a.json",
                    "definitions": {"C": {"$anchor": "a", "type": "string"}},
                    "properties": {"c": {"$ref": "#/definitions/C"}}
                }
            },
            "properties": {
                "h": {"$ref": "#/definitions/H"},
                "s": {"properties": {"x": {"$ref": "#/$defs/A"}}}
            }
        });
        let actual: serde_json::Value =
            inlined_same_anchor_in_a_nested_resource(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    // --- an untagged `flatten_single_entry` enum flattens a fragment-only-`$id` branch, and
    // keeps a resource branch under `anyOf` ---

    /// A branch with the anchor `#a` whose `b` refers to the named type `B` (a string).
    fn fragment_id_branch(generator: &mut SchemaGenerator) -> JsonSchema {
        let b: JsonSchema = generator.named_subschema("b::B", "B", |_| string_schema());
        JsonSchema {
            id: Some("#a".to_string()),
            ..object_schema(&[("b", b)])
        }
    }

    /// A branch that is the resource `https://example.com/a.json` (a string).
    fn resource_branch(_generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            id: Some("https://example.com/a.json".to_string()),
            ..string_schema()
        }
    }

    const FRAGMENT_ID_VARIANT: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
        name: "A",
        aliases: &[],
        doc: &[],
        shape: derive_support::VariantShape::Newtype {
            schema: fragment_id_branch,
            flattened: fragment_id_branch,
        },
        untagged: false,
        other: false,
    }];

    const RESOURCE_VARIANT: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
        name: "A",
        aliases: &[],
        doc: &[],
        shape: derive_support::VariantShape::Newtype {
            schema: resource_branch,
            flattened: resource_branch,
        },
        untagged: false,
        other: false,
    }];

    /// The root's property `e`: the named untagged `flatten_single_entry` enum `E` of one
    /// variant.
    fn single_entry_enum(
        settings: ReverseCodeGenSettings,
        variants: &'static [derive_support::VariantSpec],
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let spec: derive_support::EnumSpec = derive_support::EnumSpec {
            tagging: derive_support::Tagging::Untagged {
                one_of: false,
                flatten_single_entry: true,
            },
            variants,
            closed: false,
            flattened: false,
        };
        let reference: JsonSchema = generator.named_subschema("e::E", "E", |generator| {
            derive_support::enum_schema(generator, &spec)
        });
        generator
            .into_root_schema(object_schema(&[("e", reference)]))
            .expect("generated")
    }

    fn single_fragment_id_entry_enum(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        single_entry_enum(settings, FRAGMENT_ID_VARIANT)
    }

    #[test]
    fn flatten_single_entry_flattens_a_fragment_id_branch() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "B": {"type": "string"},
                "E": {
                    "$anchor": "a",
                    "type": "object",
                    "properties": {"b": {"$ref": "#/$defs/B"}}
                }
            },
            "properties": {"e": {"$ref": "#/$defs/E"}}
        });
        let actual: serde_json::Value =
            single_fragment_id_entry_enum(ReverseCodeGenSettings::default()).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn flatten_single_entry_flattens_a_fragment_id_branch_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "B": {"type": "string"},
                "E": {
                    "$id": "#a",
                    "type": "object",
                    "properties": {"b": {"$ref": "#/definitions/B"}}
                }
            },
            "properties": {"e": {"$ref": "#/definitions/E"}}
        });
        let actual: serde_json::Value =
            single_fragment_id_entry_enum(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn flatten_single_entry_keeps_a_resource_branch_under_any_of() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "E": {"anyOf": [{"$id": "https://example.com/a.json", "type": "string"}]}
            },
            "properties": {"e": {"$ref": "#/$defs/E"}}
        });
        let actual: serde_json::Value =
            single_entry_enum(ReverseCodeGenSettings::default(), RESOURCE_VARIANT).to_value();
        assert_eq!(expected, actual);
    }

    // --- A ref whose pointer passes through a keyword the conversion renames (a nested `$defs`,
    // `prefixItems`, `items` beside it, `dependentSchemas`) names the schema where it lands ---

    fn inlined_ref_into_nested_defs(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "properties": {
                    "x": {"$defs": {"Y": {"type": "string"}}},
                    "y": {"$ref": "#/properties/x/$defs/Y"}
                }
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_ref_into_prefix_items(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "properties": {
                    "t": {"prefixItems": [{"type": "string"}], "items": {"type": "integer"}},
                    "u": {"$ref": "#/properties/t/prefixItems/0"},
                    "v": {"$ref": "#/properties/t/items"}
                }
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_ref_into_dependent_schemas(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "properties": {
                    "t": {
                        "dependentRequired": {"p": ["q"]},
                        "dependentSchemas": {"p": {"properties": {"r": {"type": "string"}}}}
                    },
                    "u": {"$ref": "#/properties/t/dependentSchemas/p"}
                }
            }),
            serde_json::json!({}),
        )
    }

    fn inlined_ref_through_a_property_named_defs(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "properties": {
                    "$defs": {"prefixItems": [{"type": "string"}]},
                    "u": {"$ref": "#/properties/$defs/prefixItems/0"}
                }
            }),
            serde_json::json!({}),
        )
    }

    /// A nested resource whose ref reads its own `t` (with `prefixItems`), beside a ref from
    /// the body that reads the body's `t` (without).
    fn inlined_ref_into_items_of_a_nested_resource(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "properties": {
                    "t": {"items": {"type": "string"}},
                    "r": {
                        "$id": "https://example.com/r.json",
                        "properties": {
                            "t": {"prefixItems": [true], "items": {"type": "integer"}},
                            "u": {"$ref": "#/properties/t/items"}
                        }
                    },
                    "v": {"$ref": "#/properties/t/items"}
                }
            }),
            serde_json::json!({}),
        )
    }

    /// A hand-written root whose `container` holds `X`, with a nested `$defs` entry `Y` that its
    /// property `a` refers to through `X`.
    fn hand_written_ref_into_nested_defs(
        settings: ReverseCodeGenSettings,
        container: &str,
    ) -> GeneratedSchema {
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            container: {"X": {"properties": {"x": {"$defs": {"Y": {"type": "string"}}}}}},
            "properties": {"a": {"$ref": format!("#/{container}/X/properties/x/$defs/Y")}}
        }))
        .expect("a schema");
        SchemaGenerator::new(settings)
            .into_root_schema(body)
            .expect("generated")
    }

    fn hand_written_defs_ref_into_nested_defs(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        hand_written_ref_into_nested_defs(settings, "$defs")
    }

    fn hand_written_definitions_ref_into_nested_defs(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        hand_written_ref_into_nested_defs(settings, "definitions")
    }

    /// The repro of a ref through a hoisted `$defs` entry, inlined into a root with `$id`.
    fn inlined_ref_into_nested_defs_beside_a_root_id(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        generated_with_inlined(
            settings,
            serde_json::json!({
                "$defs": {"X": {"properties": {"x": {"$defs": {"Y": {"type": "string"}}}}}},
                "properties": {"a": {"$ref": "#/$defs/X/properties/x/$defs/Y"}}
            }),
            serde_json::json!({"$id": "https://example.com/root.json"}),
        )
    }

    /// The same, inlined into the root of [`SchemaGenerator::into_resource_root_schema`], with a
    /// ref into a hoisted entry's `prefixItems`.
    fn resource_root_with_inlined_ref_into_prefix_items(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        let standalone: JsonSchema = serde_json::from_value(serde_json::json!({
            "$defs": {"G": {"prefixItems": [{"type": "string"}]}},
            "properties": {"a": {"$ref": "#/$defs/G/prefixItems/0"}}
        }))
        .expect("a schema");
        SchemaGenerator::new(settings)
            .into_resource_root_schema(
                "a::Root",
                "Root",
                "https://example.com/root.json",
                |generator: &mut SchemaGenerator| {
                    let inlined: JsonSchema = generator.inline_subschema(standalone);
                    JsonSchema {
                        id: Some("https://example.com/root.json".to_string()),
                        ..object_schema(&[("s", inlined)])
                    }
                },
            )
            .expect("generated")
    }

    /// A hand-written root with `$id` whose property refers into a `$defs` entry's
    /// `prefixItems`.
    fn hand_written_root_id_ref_into_prefix_items(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            "$id": "https://example.com/root.json",
            "$defs": {"G": {"prefixItems": [{"type": "string"}]}},
            "properties": {"a": {"$ref": "#/$defs/G/prefixItems/0"}}
        }))
        .expect("a schema");
        SchemaGenerator::new(settings)
            .into_root_schema(body)
            .expect("generated")
    }

    /// A hand-written root with `$id` whose nested resource refers back into it by a relative
    /// and an absolute URI, and to a sibling resource by a relative one.
    fn hand_written_base_uri_refs_within_the_document(
        settings: ReverseCodeGenSettings,
    ) -> GeneratedSchema {
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            "$id": "https://example.com/dir/root.json",
            "$defs": {"H": {"prefixItems": [{"type": "string"}], "items": {"type": "integer"}}},
            "properties": {
                "m": {"$id": "m.json", "$defs": {"Y": {"type": "boolean"}}},
                "n": {
                    "$id": "n.json",
                    "properties": {
                        "a": {"$ref": "root.json#/$defs/H/prefixItems/0"},
                        "b": {"$ref": "https://example.com/dir/root.json#/$defs/H/items"},
                        "c": {"$ref": "m.json#/$defs/Y"}
                    }
                }
            }
        }))
        .expect("a schema");
        SchemaGenerator::new(settings)
            .into_root_schema(body)
            .expect("generated")
    }

    #[test]
    fn a_ref_into_a_nested_defs_of_the_inlined_body_follows_it_into_definitions_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "Inlined": {
                    "properties": {
                        "x": {"definitions": {"Y": {"type": "string"}}},
                        "y": {"$ref": "#/definitions/Inlined/properties/x/definitions/Y"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_ref_into_nested_defs(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_nested_defs_keeps_it_in_the_draft_07_model() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "Inlined": {
                    "properties": {
                        "x": {"$defs": {"Y": {"type": "string"}}},
                        "y": {"$ref": "#/$defs/Inlined/properties/x/$defs/Y"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = serde_json::to_value(
            inlined_ref_into_nested_defs(settings_for(TargetDialect::Draft07)).schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_follows_them_into_items_and_additional_items_on_draft_04() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "definitions": {
                "Inlined": {
                    "properties": {
                        "t": {"items": [{"type": "string"}], "additionalItems": {"type": "integer"}},
                        "u": {"$ref": "#/definitions/Inlined/properties/t/items/0"},
                        "v": {"$ref": "#/definitions/Inlined/properties/t/additionalItems"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_ref_into_prefix_items(settings_for(TargetDialect::Draft04)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_follows_them_into_items_and_additional_items_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "$defs": {
                "Inlined": {
                    "properties": {
                        "t": {"items": [{"type": "string"}], "additionalItems": {"type": "integer"}},
                        "u": {"$ref": "#/$defs/Inlined/properties/t/items/0"},
                        "v": {"$ref": "#/$defs/Inlined/properties/t/additionalItems"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_ref_into_prefix_items(settings_for(TargetDialect::Draft201909)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_dependent_schemas_follows_the_entry_into_dependencies_on_draft_06() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "type": "object",
            "definitions": {
                "Inlined": {
                    "properties": {
                        "t": {
                            "dependencies": {
                                "p": {
                                    "allOf": [
                                        {"required": ["q"]},
                                        {"properties": {"r": {"type": "string"}}}
                                    ]
                                }
                            }
                        },
                        "u": {"$ref": "#/definitions/Inlined/properties/t/dependencies/p/allOf/1"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_ref_into_dependent_schemas(settings_for(TargetDialect::Draft06)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_a_property_named_defs_renames_only_the_keyword_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {
                "Inlined": {
                    "properties": {
                        "$defs": {"items": [{"type": "string"}]},
                        "u": {"$ref": "#/definitions/Inlined/properties/$defs/items/0"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_ref_through_a_property_named_defs(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_inside_a_nested_resource_reads_its_pointer_in_that_resource_on_draft_04() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "definitions": {
                "Inlined": {
                    "properties": {
                        "t": {"items": {"type": "string"}},
                        "r": {
                            "id": "https://example.com/r.json",
                            "properties": {
                                "t": {"items": [{}], "additionalItems": {"type": "integer"}},
                                "u": {"$ref": "#/properties/t/additionalItems"}
                            }
                        },
                        "v": {"$ref": "#/definitions/Inlined/properties/t/items"}
                    }
                }
            },
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_ref_into_items_of_a_nested_resource(settings_for(TargetDialect::Draft04))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_hand_written_ref_into_a_nested_defs_follows_both_into_definitions_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "X": {"properties": {"x": {"definitions": {"Y": {"type": "string"}}}}}
            },
            "properties": {"a": {"$ref": "#/definitions/X/properties/x/definitions/Y"}}
        });
        let actual: serde_json::Value =
            hand_written_defs_ref_into_nested_defs(settings_for(TargetDialect::Draft07)).to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_a_hoisted_defs_beside_a_root_id_follows_it_into_definitions_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/root.json",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "X": {
                    "properties": {
                        "x": {
                            "definitions": {
                                "Y": {
                                    "type": "string"
                                }
                            }
                        }
                    }
                }
            },
            "properties": {
                "s": {
                    "properties": {
                        "a": {
                            "$ref": "#/definitions/X/properties/x/definitions/Y"
                        }
                    }
                }
            },
            "type": "object"
        });
        let actual: serde_json::Value =
            inlined_ref_into_nested_defs_beside_a_root_id(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_of_a_resource_root_reaches_its_definitions_on_draft_04() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "id": "https://example.com/root.json",
            "properties": {
                "s": {
                    "properties": {
                        "a": {
                            "$ref": "#/definitions/G/items/0"
                        }
                    }
                }
            },
            "type": "object"
        });
        let actual: serde_json::Value =
            resource_root_with_inlined_ref_into_prefix_items(settings_for(TargetDialect::Draft04))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_of_a_resource_root_reaches_its_definitions_on_draft_06() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/root.json",
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "properties": {
                "s": {
                    "properties": {
                        "a": {
                            "$ref": "#/definitions/G/items/0"
                        }
                    }
                }
            },
            "type": "object"
        });
        let actual: serde_json::Value =
            resource_root_with_inlined_ref_into_prefix_items(settings_for(TargetDialect::Draft06))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_of_a_resource_root_reaches_its_definitions_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/root.json",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "properties": {
                "s": {
                    "properties": {
                        "a": {
                            "$ref": "#/definitions/G/items/0"
                        }
                    }
                }
            },
            "type": "object"
        });
        let actual: serde_json::Value =
            resource_root_with_inlined_ref_into_prefix_items(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_of_a_resource_root_reaches_its_definitions_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$defs": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "$id": "https://example.com/root.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "s": {
                    "properties": {
                        "a": {
                            "$ref": "#/$defs/G/items/0"
                        }
                    }
                }
            },
            "type": "object"
        });
        let actual: serde_json::Value = resource_root_with_inlined_ref_into_prefix_items(
            settings_for(TargetDialect::Draft201909),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_beside_a_hand_written_root_id_names_items_on_draft_04() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "id": "https://example.com/root.json",
            "properties": {
                "a": {
                    "$ref": "#/definitions/G/items/0"
                }
            }
        });
        let actual: serde_json::Value =
            hand_written_root_id_ref_into_prefix_items(settings_for(TargetDialect::Draft04))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_beside_a_hand_written_root_id_names_items_on_draft_06() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/root.json",
            "$schema": "http://json-schema.org/draft-06/schema#",
            "definitions": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "properties": {
                "a": {
                    "$ref": "#/definitions/G/items/0"
                }
            }
        });
        let actual: serde_json::Value =
            hand_written_root_id_ref_into_prefix_items(settings_for(TargetDialect::Draft06))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_beside_a_hand_written_root_id_names_items_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/root.json",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "properties": {
                "a": {
                    "$ref": "#/definitions/G/items/0"
                }
            }
        });
        let actual: serde_json::Value =
            hand_written_root_id_ref_into_prefix_items(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_prefix_items_beside_a_hand_written_root_id_names_items_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$defs": {
                "G": {
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "$id": "https://example.com/root.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "a": {
                    "$ref": "#/$defs/G/items/0"
                }
            }
        });
        let actual: serde_json::Value =
            hand_written_root_id_ref_into_prefix_items(settings_for(TargetDialect::Draft201909))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_with_a_base_uri_into_this_document_map_their_fragment_and_keep_the_uri_on_draft_04() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {
                "H": {
                    "additionalItems": {
                        "type": "integer"
                    },
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "id": "https://example.com/dir/root.json",
            "properties": {
                "m": {
                    "definitions": {
                        "Y": {
                            "type": "boolean"
                        }
                    },
                    "id": "m.json"
                },
                "n": {
                    "id": "n.json",
                    "properties": {
                        "a": {
                            "$ref": "root.json#/definitions/H/items/0"
                        },
                        "b": {
                            "$ref": "https://example.com/dir/root.json#/definitions/H/additionalItems"
                        },
                        "c": {
                            "$ref": "m.json#/definitions/Y"
                        }
                    }
                }
            }
        });
        let actual: serde_json::Value =
            hand_written_base_uri_refs_within_the_document(settings_for(TargetDialect::Draft04))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_with_a_base_uri_into_this_document_map_their_fragment_and_keep_the_uri_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/dir/root.json",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {
                "H": {
                    "additionalItems": {
                        "type": "integer"
                    },
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "properties": {
                "m": {
                    "$id": "m.json",
                    "definitions": {
                        "Y": {
                            "type": "boolean"
                        }
                    }
                },
                "n": {
                    "$id": "n.json",
                    "properties": {
                        "a": {
                            "$ref": "root.json#/definitions/H/items/0"
                        },
                        "b": {
                            "$ref": "https://example.com/dir/root.json#/definitions/H/additionalItems"
                        },
                        "c": {
                            "$ref": "m.json#/definitions/Y"
                        }
                    }
                }
            }
        });
        let actual: serde_json::Value =
            hand_written_base_uri_refs_within_the_document(settings_for(TargetDialect::Draft07))
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_with_a_base_uri_into_this_document_map_their_fragment_and_keep_the_uri_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$defs": {
                "H": {
                    "additionalItems": {
                        "type": "integer"
                    },
                    "items": [
                        {
                            "type": "string"
                        }
                    ]
                }
            },
            "$id": "https://example.com/dir/root.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "properties": {
                "m": {
                    "$defs": {
                        "Y": {
                            "type": "boolean"
                        }
                    },
                    "$id": "m.json"
                },
                "n": {
                    "$id": "n.json",
                    "properties": {
                        "a": {
                            "$ref": "root.json#/$defs/H/items/0"
                        },
                        "b": {
                            "$ref": "https://example.com/dir/root.json#/$defs/H/additionalItems"
                        },
                        "c": {
                            "$ref": "m.json#/$defs/Y"
                        }
                    }
                }
            }
        });
        let actual: serde_json::Value = hand_written_base_uri_refs_within_the_document(
            settings_for(TargetDialect::Draft201909),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_through_a_keyword_the_target_lacks_is_unrepresentable_on_draft_07() {
        let expected: Result<String, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: "unevaluatedProperties".to_string(),
                pointer: "/properties/a".to_string(),
            }]);
        let actual: Result<String, Vec<ReverseCodeGenError>> = converted_document(
            TargetDialect::Draft07,
            serde_json::json!({
                "properties": {
                    "a": {"unevaluatedProperties": {"$defs": {"C": {"type": "string"}}}},
                    "b": {"$ref": "#/properties/a/unevaluatedProperties/$defs/C"}
                }
            }),
        );
        assert_eq!(expected, actual);
    }

    /// Tests that every `$ref` of each scenario, built for the enclosing module's `DIALECT`,
    /// resolves in the model and in the document.
    macro_rules! no_dangling_refs {
        ($($scenario:ident => $model:ident, $document:ident;)*) => {
            $(
                #[test]
                fn $model() {
                    let expected: Vec<String> = Vec::new();
                    let model: serde_json::Value =
                        serde_json::to_value($scenario(settings_for(DIALECT)).schema())
                            .expect("json");
                    let actual: Vec<String> = dangling_refs(&model);
                    assert_eq!(expected, actual);
                }

                #[test]
                fn $document() {
                    let expected: Vec<String> = Vec::new();
                    let actual: Vec<String> =
                        dangling_refs(&$scenario(settings_for(DIALECT)).to_value());
                    assert_eq!(expected, actual);
                }
            )*
        };
    }

    /// Tests that the model and the document of each scenario, built for the enclosing
    /// module's `DIALECT`, accept the valid instance and reject the invalid one.
    macro_rules! model_and_document_agree {
        ($($scenario:ident => $name:ident, [$valid:tt, $invalid:tt];)*) => {
            $(
                #[test]
                fn $name() {
                    let instances: [serde_json::Value; 2] =
                        [serde_json::json!($valid), serde_json::json!($invalid)];
                    let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
                    let actual: Vec<Vec<bool>> = model_and_document_verdicts(
                        &$scenario(settings_for(DIALECT)),
                        &instances,
                    );
                    assert_eq!(expected, actual);
                }
            )*
        };
    }

    /// The inlined-definitions tests of the enclosing module's `DIALECT`.
    macro_rules! inlined_definitions_tests {
        () => {
            no_dangling_refs! {
                inlined_definitions_ref => definitions_ref_resolves_in_the_model, definitions_ref_resolves_in_the_document;
                inlined_defs_ref => defs_ref_resolves_in_the_model, defs_ref_resolves_in_the_document;
                inlined_both_containers => both_containers_resolves_in_the_model, both_containers_resolves_in_the_document;
                inlined_same_name_equal_in_both_containers => same_name_equal_in_both_containers_resolves_in_the_model, same_name_equal_in_both_containers_resolves_in_the_document;
                inlined_same_name_different_in_both_containers => same_name_different_in_both_containers_resolves_in_the_model, same_name_different_in_both_containers_resolves_in_the_document;
                inlined_with_nested_resource => with_nested_resource_resolves_in_the_model, with_nested_resource_resolves_in_the_document;
                inlined_with_resource_entry => with_resource_entry_resolves_in_the_model, with_resource_entry_resolves_in_the_document;
                inlined_ref_into_a_definition => ref_into_a_definition_resolves_in_the_model, ref_into_a_definition_resolves_in_the_document;
                inlined_definition_ref_to_another => definition_ref_to_another_resolves_in_the_model, definition_ref_to_another_resolves_in_the_document;
                inlined_recursive_definition => recursive_definition_resolves_in_the_model, recursive_definition_resolves_in_the_document;
                inlined_only_a_ref => only_a_ref_resolves_in_the_model, only_a_ref_resolves_in_the_document;
                inlined_nested_containers => nested_containers_resolves_in_the_model, nested_containers_resolves_in_the_document;
                inlined_with_property_named_definitions => with_property_named_definitions_resolves_in_the_model, with_property_named_definitions_resolves_in_the_document;
                inlined_beside_equal_hand_written_defs => beside_equal_hand_written_defs_resolves_in_the_model, beside_equal_hand_written_defs_resolves_in_the_document;
                inlined_beside_different_hand_written_defs => beside_different_hand_written_defs_resolves_in_the_model, beside_different_hand_written_defs_resolves_in_the_document;
                inlined_beside_equal_hand_written_definitions => beside_equal_hand_written_definitions_resolves_in_the_model, beside_equal_hand_written_definitions_resolves_in_the_document;
                inlined_beside_different_hand_written_definitions => beside_different_hand_written_definitions_resolves_in_the_model, beside_different_hand_written_definitions_resolves_in_the_document;
                inlined_beside_equal_generated => beside_equal_generated_resolves_in_the_model, beside_equal_generated_resolves_in_the_document;
                inlined_beside_different_generated => beside_different_generated_resolves_in_the_model, beside_different_generated_resolves_in_the_document;
                inlined_fragment_id_definition => fragment_id_definition_resolves_in_the_model, fragment_id_definition_resolves_in_the_document;
                inlined_fragment_id_defs_entry => fragment_id_defs_entry_resolves_in_the_model, fragment_id_defs_entry_resolves_in_the_document;
                inlined_fragment_id_property => fragment_id_property_resolves_in_the_model, fragment_id_property_resolves_in_the_document;
                inlined_fragment_id_property_defs_ref => fragment_id_property_defs_ref_resolves_in_the_model, fragment_id_property_defs_ref_resolves_in_the_document;
                inlined_draft_04_fragment_id => draft_04_fragment_id_resolves_in_the_model, draft_04_fragment_id_resolves_in_the_document;
                inlined_fragment_id_beside_different_hand_written_definitions => fragment_id_beside_different_hand_written_definitions_resolves_in_the_model, fragment_id_beside_different_hand_written_definitions_resolves_in_the_document;
                inlined_resource_beside_fragment_id => resource_beside_fragment_id_resolves_in_the_model, resource_beside_fragment_id_resolves_in_the_document;
                inlined_empty_fragment_resource => empty_fragment_resource_resolves_in_the_model, empty_fragment_resource_resolves_in_the_document;
                inlined_fragment_id_inside_resource => fragment_id_inside_resource_resolves_in_the_model, fragment_id_inside_resource_resolves_in_the_document;
                inlined_different_anchor_beside_hand_written => different_anchor_beside_hand_written_resolves_in_the_model, different_anchor_beside_hand_written_resolves_in_the_document;
                inlined_same_anchor_in_a_nested_resource => same_anchor_in_a_nested_resource_resolves_in_the_model, same_anchor_in_a_nested_resource_resolves_in_the_document;
                inlined_fragment_id_prefix_item => fragment_id_prefix_item_resolves_in_the_model, fragment_id_prefix_item_resolves_in_the_document;
                single_fragment_id_entry_enum => single_fragment_id_entry_enum_resolves_in_the_model, single_fragment_id_entry_enum_resolves_in_the_document;
                inlined_ref_into_nested_defs => ref_into_nested_defs_resolves_in_the_model, ref_into_nested_defs_resolves_in_the_document;
                inlined_ref_into_prefix_items => ref_into_prefix_items_resolves_in_the_model, ref_into_prefix_items_resolves_in_the_document;
                inlined_ref_into_dependent_schemas => ref_into_dependent_schemas_resolves_in_the_model, ref_into_dependent_schemas_resolves_in_the_document;
                inlined_ref_through_a_property_named_defs => ref_through_a_property_named_defs_resolves_in_the_model, ref_through_a_property_named_defs_resolves_in_the_document;
                inlined_ref_into_items_of_a_nested_resource => ref_into_items_of_a_nested_resource_resolves_in_the_model, ref_into_items_of_a_nested_resource_resolves_in_the_document;
                hand_written_defs_ref_into_nested_defs => hand_written_defs_ref_into_nested_defs_resolves_in_the_model, hand_written_defs_ref_into_nested_defs_resolves_in_the_document;
                hand_written_definitions_ref_into_nested_defs => hand_written_definitions_ref_into_nested_defs_resolves_in_the_model, hand_written_definitions_ref_into_nested_defs_resolves_in_the_document;
                inlined_ref_into_nested_defs_beside_a_root_id => ref_into_nested_defs_beside_a_root_id_resolves_in_the_model, ref_into_nested_defs_beside_a_root_id_resolves_in_the_document;
                resource_root_with_inlined_ref_into_prefix_items => resource_root_with_inlined_ref_into_prefix_items_resolves_in_the_model, resource_root_with_inlined_ref_into_prefix_items_resolves_in_the_document;
                hand_written_root_id_ref_into_prefix_items => hand_written_root_id_ref_into_prefix_items_resolves_in_the_model, hand_written_root_id_ref_into_prefix_items_resolves_in_the_document;
            }

            model_and_document_agree! {
                inlined_definitions_ref => the_model_and_the_document_agree_through_definitions_ref, [{"s": {"x": "a"}}, {"s": {"x": 5}}];
                inlined_same_name_different_in_both_containers => the_model_and_the_document_agree_through_same_name_different_in_both_containers, [{"s": {"x": 5, "y": "a"}}, {"s": {"x": "a", "y": 5}}];
                inlined_with_nested_resource => the_model_and_the_document_agree_through_with_nested_resource, [{"s": {"x": "a", "r": {"y": 5}}}, {"s": {"x": "a", "r": {"y": "a"}}}];
                inlined_with_resource_entry => the_model_and_the_document_agree_through_with_resource_entry, [{"s": {"x": "a", "r": {"y": 5}}}, {"s": {"x": "a", "r": {"y": "a"}}}];
                inlined_ref_into_a_definition => the_model_and_the_document_agree_through_ref_into_a_definition, [{"s": {"x": "a"}}, {"s": {"x": 5}}];
                inlined_recursive_definition => the_model_and_the_document_agree_through_recursive_definition, [{"s": {"x": {"next": {"value": "a"}}}}, {"s": {"x": {"next": {"value": 5}}}}];
                inlined_nested_containers => the_model_and_the_document_agree_through_nested_containers, [{"s": {"x": {"i": "a"}, "y": {"d": 5}}}, {"s": {"x": {"i": 5}, "y": {"d": "a"}}}];
                inlined_beside_different_hand_written_defs => the_model_and_the_document_agree_through_beside_different_hand_written_defs, [{"h": 5, "s": {"x": "a"}}, {"h": "a", "s": {"x": 5}}];
                inlined_beside_different_hand_written_definitions => the_model_and_the_document_agree_through_beside_different_hand_written_definitions, [{"h": 5, "s": {"x": "a"}}, {"h": "a", "s": {"x": 5}}];
                inlined_beside_different_generated => the_model_and_the_document_agree_through_beside_different_generated, [{"g": 5, "s": {"x": "a"}}, {"g": "a", "s": {"x": 5}}];
                inlined_fragment_id_definition => the_model_and_the_document_agree_through_fragment_id_definition, [{"s": {"x": {"y": "a"}}}, {"s": {"x": {"y": 5}}}];
                inlined_fragment_id_property => the_model_and_the_document_agree_through_fragment_id_property, [{"s": {"x": {"y": "a"}}}, {"s": {"x": {"y": 5}}}];
                inlined_fragment_id_beside_different_hand_written_definitions => the_model_and_the_document_agree_through_fragment_id_beside_different_hand_written_definitions, [{"h": 5, "s": {"x": {"y": "a"}}}, {"h": 5, "s": {"x": {"y": 5}}}];
                inlined_resource_beside_fragment_id => the_model_and_the_document_agree_through_resource_beside_fragment_id, [{"s": {"a": {"y": "a"}, "r": {"y": 5}}}, {"s": {"a": {"y": "a"}, "r": {"y": "a"}}}];
                inlined_empty_fragment_resource => the_model_and_the_document_agree_through_empty_fragment_resource, [{"s": {"x": "a", "r": {"y": 5}}}, {"s": {"x": "a", "r": {"y": "a"}}}];
                inlined_fragment_id_inside_resource => the_model_and_the_document_agree_through_fragment_id_inside_resource, [{"s": {"x": "a", "r": {"f": {"y": 5}}}}, {"s": {"x": "a", "r": {"f": {"y": "a"}}}}];
                inlined_different_anchor_beside_hand_written => the_model_and_the_document_agree_through_different_anchor_beside_hand_written, [{"h": 5, "s": {"x": "a"}}, {"h": 5, "s": {"x": 5}}];
                inlined_same_anchor_in_a_nested_resource => the_model_and_the_document_agree_through_same_anchor_in_a_nested_resource, [{"h": 5, "s": {"x": {"c": "a"}}}, {"h": 5, "s": {"x": {"c": 5}}}];
                inlined_fragment_id_prefix_item => the_model_and_the_document_agree_through_fragment_id_prefix_item, [{"s": [{"y": "a"}]}, {"s": [{"y": 5}]}];
                single_fragment_id_entry_enum => the_model_and_the_document_agree_through_single_fragment_id_entry_enum, [{"e": {"b": "a"}}, {"e": {"b": 5}}];
                inlined_ref_into_nested_defs => the_model_and_the_document_agree_through_ref_into_nested_defs, [{"s": {"y": "a"}}, {"s": {"y": 5}}];
                inlined_ref_into_prefix_items => the_model_and_the_document_agree_through_ref_into_prefix_items, [{"s": {"u": "a", "v": 5}}, {"s": {"u": 5, "v": "a"}}];
                inlined_ref_into_dependent_schemas => the_model_and_the_document_agree_through_ref_into_dependent_schemas, [{"s": {"u": {"r": "a"}}}, {"s": {"u": {"r": 5}}}];
                inlined_ref_through_a_property_named_defs => the_model_and_the_document_agree_through_ref_through_a_property_named_defs, [{"s": {"u": "a"}}, {"s": {"u": 5}}];
                inlined_ref_into_items_of_a_nested_resource => the_model_and_the_document_agree_through_ref_into_items_of_a_nested_resource, [{"s": {"v": "a", "r": {"u": 5}}}, {"s": {"v": 5, "r": {"u": "a"}}}];
                hand_written_defs_ref_into_nested_defs => the_model_and_the_document_agree_through_hand_written_defs_ref_into_nested_defs, [{"a": "z"}, {"a": 5}];
                hand_written_definitions_ref_into_nested_defs => the_model_and_the_document_agree_through_hand_written_definitions_ref_into_nested_defs, [{"a": "z"}, {"a": 5}];
                inlined_ref_into_nested_defs_beside_a_root_id => the_model_and_the_document_agree_through_ref_into_nested_defs_beside_a_root_id, [{"s": {"a": "z"}}, {"s": {"a": 5}}];
                resource_root_with_inlined_ref_into_prefix_items => the_model_and_the_document_agree_through_resource_root_with_inlined_ref_into_prefix_items, [{"s": {"a": "z"}}, {"s": {"a": 5}}];
                hand_written_root_id_ref_into_prefix_items => the_model_and_the_document_agree_through_hand_written_root_id_ref_into_prefix_items, [{"a": "z"}, {"a": 5}];
                hand_written_base_uri_refs_within_the_document => the_model_and_the_document_agree_through_hand_written_base_uri_refs_within_the_document, [{"n": {"a": "z", "b": 5, "c": true}}, {"n": {"a": "z", "b": "z", "c": true}}];
            }
        };
    }

    mod inlined_definitions_draft_04 {
        use super::*;

        const DIALECT: TargetDialect = TargetDialect::Draft04;

        inlined_definitions_tests!();
    }

    mod inlined_definitions_draft_06 {
        use super::*;

        const DIALECT: TargetDialect = TargetDialect::Draft06;

        inlined_definitions_tests!();
    }

    mod inlined_definitions_draft_07 {
        use super::*;

        const DIALECT: TargetDialect = TargetDialect::Draft07;

        inlined_definitions_tests!();
    }

    mod inlined_definitions_draft_2019_09 {
        use super::*;

        const DIALECT: TargetDialect = TargetDialect::Draft201909;

        inlined_definitions_tests!();
    }

    mod inlined_definitions_draft_2020_12 {
        use super::*;

        const DIALECT: TargetDialect = TargetDialect::Draft202012;

        inlined_definitions_tests!();
    }

    // --- Every ref the generator writes to its own definitions is a URI reference: the name
    // is escaped as a JSON Pointer token, then percent-encoded where a URI fragment needs it ---

    /// Definition names that need each kind of escape, with the token their refs carry.
    const ESCAPED_NAMES: [(&str, &str); 12] = [
        ("A B", "A%20B"),
        ("100%", "100%25"),
        ("a#b", "a%23b"),
        ("a\"b", "a%22b"),
        ("<a>", "%3Ca%3E"),
        ("a^b", "a%5Eb"),
        ("{a}", "%7Ba%7D"),
        ("a/b", "a~1b"),
        ("a~b", "a~0b"),
        ("é", "%C3%A9"),
        ("A%20B", "A%2520B"),
        ("-._!$&'()*+,;=:@?", "-._!$&'()*+,;=:@?"),
    ];

    const JSON_SCHEMA_TARGETS: [TargetDialect; 6] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi31,
    ];

    #[test]
    fn pointer_to_fragment_percent_encodes_what_a_fragment_does_not_allow() {
        let expected: Vec<String> = ESCAPED_NAMES
            .iter()
            .map(|(_, token)| format!("/$defs/{token}"))
            .collect();
        let actual: Vec<String> = ESCAPED_NAMES
            .iter()
            .map(|(name, _)| {
                pointer_to_fragment(&format!("/$defs/{}", escape_pointer_token(name))).into_owned()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_to_pointer_inverts_pointer_to_fragment() {
        let expected: Vec<Option<String>> = ESCAPED_NAMES
            .iter()
            .map(|(name, _)| Some(format!("/$defs/{}", escape_pointer_token(name))))
            .collect();
        let actual: Vec<Option<String>> = ESCAPED_NAMES
            .iter()
            .map(|(name, _)| {
                let pointer: String = format!("/$defs/{}", escape_pointer_token(name));
                fragment_to_pointer(&pointer_to_fragment(&pointer))
                    .map(std::borrow::Cow::into_owned)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_to_pointer_rejects_a_malformed_escape_or_bytes_that_are_not_utf_8() {
        let expected: Vec<Option<String>> = vec![None, None, None, Some("/a%".to_string())];
        let actual: Vec<Option<String>> = ["/a%2", "/a%zz", "/a%FF", "/a%25"]
            .iter()
            .map(|fragment: &&str| fragment_to_pointer(fragment).map(std::borrow::Cow::into_owned))
            .collect();
        assert_eq!(expected, actual);
    }

    /// A root object whose property `p<i>` refs the generated string definition named
    /// `ESCAPED_NAMES[i]`.
    fn generated_with_escaped_names(settings: ReverseCodeGenSettings) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let properties: Vec<(String, JsonSchema)> = ESCAPED_NAMES
            .iter()
            .enumerate()
            .map(|(index, (name, _))| {
                let schema_id: String = format!("x::T{index}");
                let reference: JsonSchema =
                    generator.named_subschema(&schema_id, name, |_| string_schema());
                (format!("p{index}"), reference)
            })
            .collect();
        let properties: Vec<(&str, JsonSchema)> = properties
            .iter()
            .map(|(name, schema)| (name.as_str(), schema.clone()))
            .collect();
        generator
            .into_root_schema(object_schema(&properties))
            .expect("generated")
    }

    /// The `$ref` of each root property `p<i>` of `document`, in index order.
    fn property_refs(document: &serde_json::Value) -> Vec<String> {
        (0..ESCAPED_NAMES.len())
            .map(|index| {
                document["properties"][format!("p{index}")]["$ref"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    /// Every reference in `document` that is not a URI reference (RFC 3986) or does not resolve.
    fn bad_refs(document: &serde_json::Value) -> Vec<String> {
        let mut bad: Vec<String> = dangling_refs(document);
        let mut stack: Vec<&serde_json::Value> = vec![document];
        while let Some(value) = stack.pop() {
            match value {
                serde_json::Value::Object(object) => {
                    for keyword in super::REFERENCE_KEYWORDS {
                        if let Some(serde_json::Value::String(reference)) = object.get(keyword)
                            && fluent_uri::UriRef::parse(reference.as_str()).is_err()
                        {
                            bad.push(reference.clone());
                        }
                    }
                    stack.extend(object.values());
                }
                serde_json::Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        bad
    }

    /// The model and the document of `generated` as JSON, in that order.
    fn model_and_document(generated: &GeneratedSchema) -> [serde_json::Value; 2] {
        [
            serde_json::to_value(generated.schema()).expect("json"),
            generated.to_value(),
        ]
    }

    #[test]
    fn refs_to_escaped_names_are_percent_encoded_in_the_2020_12_model() {
        let expected: Vec<String> = ESCAPED_NAMES
            .iter()
            .map(|(_, token)| format!("#/$defs/{token}"))
            .collect();
        let generated: GeneratedSchema =
            generated_with_escaped_names(settings_for(TargetDialect::Draft202012));
        let actual: Vec<String> =
            property_refs(&serde_json::to_value(generated.schema()).expect("json"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_to_escaped_names_are_percent_encoded_in_the_draft_07_model_and_document() {
        let expected: [Vec<String>; 2] = [
            ESCAPED_NAMES
                .iter()
                .map(|(_, token)| format!("#/$defs/{token}"))
                .collect(),
            ESCAPED_NAMES
                .iter()
                .map(|(_, token)| format!("#/definitions/{token}"))
                .collect(),
        ];
        let generated: GeneratedSchema =
            generated_with_escaped_names(settings_for(TargetDialect::Draft07));
        let actual: [Vec<String>; 2] = model_and_document(&generated).map(|v| property_refs(&v));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_to_escaped_names_are_uri_references_that_resolve_on_every_target() {
        let expected: Vec<[Vec<String>; 2]> =
            vec![[Vec::new(), Vec::new()]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<[Vec<String>; 2]> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let generated: GeneratedSchema =
                    generated_with_escaped_names(settings_for(*target));
                model_and_document(&generated).map(|v| bad_refs(&v))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_instance_validates_against_refs_to_escaped_names_on_every_target() {
        let valid: serde_json::Value = (0..ESCAPED_NAMES.len())
            .map(|index| (format!("p{index}"), serde_json::json!("x")))
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into();
        let invalid: serde_json::Value = (0..ESCAPED_NAMES.len())
            .map(|index| (format!("p{index}"), serde_json::json!(1)))
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into();
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![vec![true, false], vec![true, false]]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let generated: GeneratedSchema =
                    generated_with_escaped_names(settings_for(*target));
                model_and_document_verdicts(&generated, &[valid.clone(), invalid.clone()])
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn each_ref_to_an_escaped_name_rejects_an_instance_on_its_own() {
        let expected: Vec<Vec<bool>> =
            vec![vec![false; ESCAPED_NAMES.len()]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<Vec<bool>> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let document: serde_json::Value =
                    generated_with_escaped_names(settings_for(*target)).to_value();
                (0..ESCAPED_NAMES.len())
                    .map(|bad| {
                        let instance: serde_json::Value = (0..ESCAPED_NAMES.len())
                            .map(|index| {
                                let value: serde_json::Value = if index == bad {
                                    serde_json::json!(1)
                                } else {
                                    serde_json::json!("x")
                                };
                                (format!("p{index}"), value)
                            })
                            .collect::<serde_json::Map<String, serde_json::Value>>()
                            .into();
                        instance_is_valid(&document, &instance)
                    })
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_name_with_a_space_is_percent_encoded_in_the_2020_12_document() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","$defs":{"A B":{"type":"string"}},"properties":{"a":{"$ref":"#/$defs/A%20B"}}}"##.to_string());
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema = generator.named_subschema("x::A", "A B", |_| string_schema());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(object_schema(&[("a", reference)])));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_a_name_with_a_space_is_percent_encoded_in_the_draft_07_document() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"A B":{"type":"string"}},"properties":{"a":{"$ref":"#/definitions/A%20B"}},"type":"object"}"##.to_string());
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft07));
        let reference: JsonSchema = generator.named_subschema("x::A", "A B", |_| string_schema());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(object_schema(&[("a", reference)])));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_custom_definitions_path_is_percent_encoded_in_refs() {
        let expected: Result<String, Vec<ReverseCodeGenError>> = Ok(r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"a":{"$ref":"#/x%20y/a~1b%25/A%20B"}},"x y":{"a/b%":{"A B":{"type":"string"}}}}"##.to_string());
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            definitions_path: Some("/x y/a~1b%".to_string()),
            ..ReverseCodeGenSettings::default()
        });
        let reference: JsonSchema = generator.named_subschema("x::A", "A B", |_| string_schema());
        let actual: Result<String, Vec<ReverseCodeGenError>> =
            serialized(generator.into_root_schema(object_schema(&[("a", reference)])));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refs_under_a_custom_definitions_path_resolve_on_every_target() {
        let expected: Vec<[Vec<String>; 2]> =
            vec![[Vec::new(), Vec::new()]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<[Vec<String>; 2]> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                let generated: GeneratedSchema =
                    generated_with_escaped_names(ReverseCodeGenSettings {
                        dialect: Some(*target),
                        definitions_path: Some("/x y/a~1b%".to_string()),
                        ..ReverseCodeGenSettings::default()
                    });
                model_and_document(&generated).map(|v| bad_refs(&v))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A generated string `A B` beside a hand-written entry `A B` of the same body in the
    /// target's container.
    fn generated_beside_an_equal_hand_written_escaped_entry(
        dialect: TargetDialect,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let reference: JsonSchema = generator.named_subschema("x::A", "A B", |_| string_schema());
        let mut body: JsonSchema = object_schema(&[("a", reference)]);
        let entry: BTreeMap<String, Schema> = defs(&[("A B", string_schema())]);
        if is_draft_4_to_7(dialect) {
            body.definitions = Some(entry);
        } else {
            body.defs = Some(entry);
        }
        generator.into_root_schema(body).expect("generated")
    }

    #[test]
    fn a_definition_merged_into_a_hand_written_escaped_entry_refs_it_percent_encoded() {
        let expected: [serde_json::Value; 2] = [
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "$defs": {"A B": {"type": "string"}},
                "properties": {"a": {"$ref": "#/$defs/A%20B"}}
            }),
            serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "definitions": {"A B": {"type": "string"}},
                "properties": {"a": {"$ref": "#/definitions/A%20B"}}
            }),
        ];
        let actual: [serde_json::Value; 2] = [TargetDialect::Draft202012, TargetDialect::Draft07]
            .map(|dialect| {
                generated_beside_an_equal_hand_written_escaped_entry(dialect).to_value()
            });
        assert_eq!(expected, actual);
    }

    /// A standalone schema whose `$defs` and `definitions` hold names that need URI escaping,
    /// with refs to them written percent-encoded, as plain JSON Pointers (not URI references),
    /// and into a definition with a tail.
    fn standalone_with_escaped_definitions() -> JsonSchema {
        serde_json::from_value(serde_json::json!({
            "$defs": {
                "A B": {"type": "string"},
                "100%": {"type": "integer"},
                "O P": {"properties": {"x y": {"type": "boolean"}}}
            },
            "definitions": {"é": {"type": "null"}},
            "type": "object",
            "properties": {
                "encoded": {"$ref": "#/$defs/A%20B"},
                "plain": {"$ref": "#/$defs/A B"},
                "percent": {"$ref": "#/$defs/100%25"},
                "tail": {"$ref": "#/$defs/O%20P/properties/x%20y"},
                "plain_tail": {"$ref": "#/$defs/O P/properties/x y"},
                "definitions": {"$ref": "#/definitions/%C3%A9"}
            }
        }))
        .expect("a schema")
    }

    /// The standalone schema inlined as root property `s` and written for `dialect`.
    fn inlined_with_escaped_definitions(dialect: TargetDialect) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let inlined: JsonSchema = generator.inline_subschema(standalone_with_escaped_definitions());
        generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .expect("generated")
    }

    #[test]
    fn inline_subschema_rewrites_refs_to_hoisted_escaped_names_percent_encoded() {
        let expected: [serde_json::Value; 2] = [
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "$defs": {
                    "A B": {"type": "string"},
                    "100%": {"type": "integer"},
                    "O P": {"properties": {"x y": {"type": "boolean"}}},
                    "é": {"type": "null"}
                },
                "properties": {"s": {
                    "type": "object",
                    "properties": {
                        "encoded": {"$ref": "#/$defs/A%20B"},
                        "plain": {"$ref": "#/$defs/A%20B"},
                        "percent": {"$ref": "#/$defs/100%25"},
                        "tail": {"$ref": "#/$defs/O%20P/properties/x%20y"},
                        "plain_tail": {"$ref": "#/$defs/O%20P/properties/x%20y"},
                        "definitions": {"$ref": "#/$defs/%C3%A9"}
                    }
                }}
            }),
            serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "definitions": {
                    "A B": {"type": "string"},
                    "100%": {"type": "integer"},
                    "O P": {"properties": {"x y": {"type": "boolean"}}},
                    "é": {"type": "null"}
                },
                "properties": {"s": {
                    "type": "object",
                    "properties": {
                        "encoded": {"$ref": "#/definitions/A%20B"},
                        "plain": {"$ref": "#/definitions/A%20B"},
                        "percent": {"$ref": "#/definitions/100%25"},
                        "tail": {"$ref": "#/definitions/O%20P/properties/x%20y"},
                        "plain_tail": {"$ref": "#/definitions/O%20P/properties/x%20y"},
                        "definitions": {"$ref": "#/definitions/%C3%A9"}
                    }
                }}
            }),
        ];
        let actual: [serde_json::Value; 2] = [TargetDialect::Draft202012, TargetDialect::Draft07]
            .map(|dialect| inlined_with_escaped_definitions(dialect).to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_refs_to_hoisted_escaped_names_resolve_on_every_target() {
        let expected: Vec<[Vec<String>; 2]> =
            vec![[Vec::new(), Vec::new()]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<[Vec<String>; 2]> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                model_and_document(&inlined_with_escaped_definitions(*target)).map(|v| bad_refs(&v))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_instance_validates_against_hoisted_escaped_names_on_every_target() {
        let valid: serde_json::Value = serde_json::json!({"s": {
            "encoded": "x", "plain": "x", "percent": 1, "tail": true, "plain_tail": true,
            "definitions": null
        }});
        let invalid: serde_json::Value = serde_json::json!({"s": {"percent": "x"}});
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![vec![true, false], vec![true, false]]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                model_and_document_verdicts(
                    &inlined_with_escaped_definitions(*target),
                    &[valid.clone(), invalid.clone()],
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- inline_subschema makes the body of a standalone schema a definition when a ref inside
    // it points into the body, so the ref keeps its target ---

    /// A standalone schema whose refs point into its own body: a property (also one whose name
    /// needs `~` and percent escaping), `items` and the root.
    fn standalone_with_body_refs() -> serde_json::Value {
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "items": {"type": "integer"},
            "properties": {
                "a": {"type": "string"},
                "a/b c": {"type": "boolean"},
                "b": {"$ref": "#/properties/a"},
                "escaped": {"$ref": "#/properties/a~1b%20c"},
                "child": {"$ref": "#"},
                "first": {"$ref": "#/items"}
            }
        })
    }

    /// `standalone` inlined as root property `s` beside a root property `a` of another type (the
    /// one a ref left pointing at the generated root would hit), written for `dialect`.
    fn inlined_beside_root_property(
        dialect: TargetDialect,
        standalone: serde_json::Value,
    ) -> GeneratedSchema {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let inlined: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        generator
            .into_root_schema(object_schema(&[("a", integer_schema()), ("s", inlined)]))
            .expect("generated")
    }

    /// The body of [`standalone_with_body_refs`] as a definition whose refs start with `prefix`.
    fn inlined_body_with_refs(prefix: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "items": {"type": "integer"},
            "properties": {
                "a": {"type": "string"},
                "a/b c": {"type": "boolean"},
                "b": {"$ref": format!("{prefix}/properties/a")},
                "escaped": {"$ref": format!("{prefix}/properties/a~1b%20c")},
                "child": {"$ref": prefix},
                "first": {"$ref": format!("{prefix}/items")}
            }
        })
    }

    #[test]
    fn inline_subschema_makes_a_body_with_pointer_refs_into_it_a_definition() {
        let expected: [serde_json::Value; 3] = [
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "$defs": {"Inlined": inlined_body_with_refs("#/$defs/Inlined")},
                "properties": {"a": {"type": "integer"}, "s": {"$ref": "#/$defs/Inlined"}}
            }),
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "$defs": {"Inlined": inlined_body_with_refs("#/$defs/Inlined")},
                "properties": {"a": {"type": "integer"}, "s": {"$ref": "#/$defs/Inlined"}}
            }),
            serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "definitions": {"Inlined": inlined_body_with_refs("#/definitions/Inlined")},
                "properties": {"a": {"type": "integer"}, "s": {"$ref": "#/definitions/Inlined"}}
            }),
        ];
        let draft_07: GeneratedSchema =
            inlined_beside_root_property(TargetDialect::Draft07, standalone_with_body_refs());
        let [draft_07_model, draft_07_document] = model_and_document(&draft_07);
        let actual: [serde_json::Value; 3] = [
            inlined_beside_root_property(TargetDialect::Draft202012, standalone_with_body_refs())
                .to_value(),
            draft_07_model,
            draft_07_document,
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_body_pointer_refs_resolve_on_every_target() {
        let expected: Vec<[Vec<String>; 2]> =
            vec![[Vec::new(), Vec::new()]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<[Vec<String>; 2]> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                model_and_document(&inlined_beside_root_property(
                    *target,
                    standalone_with_body_refs(),
                ))
                .map(|v| bad_refs(&v))
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_body_pointer_refs_keep_their_targets_on_every_target() {
        let instances: [serde_json::Value; 6] = [
            serde_json::json!({"a": 1, "s": {
                "a": "x", "a/b c": true, "b": "y", "escaped": false, "child": {"b": "z"}, "first": 1
            }}),
            serde_json::json!({"s": {"b": 5}}),
            serde_json::json!({"s": {"escaped": "x"}}),
            serde_json::json!({"s": {"child": {"b": 5}}}),
            serde_json::json!({"s": {"child": {"first": "x"}}}),
            serde_json::json!({"s": {"first": "x"}}),
        ];
        let verdicts: Vec<bool> = vec![true, false, false, false, false, false];
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![verdicts.clone(), verdicts]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                model_and_document_verdicts(
                    &inlined_beside_root_property(*target, standalone_with_body_refs()),
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// `standalone` inlined as root property `s` on 2020-12, written out.
    fn inlined_document(standalone: serde_json::Value) -> serde_json::Value {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let inlined: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .expect("generated")
            .to_value()
    }

    #[test]
    fn inline_subschema_reads_an_empty_ref_as_a_ref_to_the_body() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"next": {"$ref": "#/$defs/Inlined"}}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value =
            inlined_document(serde_json::json!({"properties": {"next": {"$ref": ""}}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_body_ref_in_a_hoisted_entry_and_keeps_refs_to_entries() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "Inlined": {"$ref": "#/$defs/N", "properties": {"m": {"$ref": "#/$defs/N/properties/up"}}},
                "N": {"properties": {"up": {"$ref": "#/$defs/Inlined"}}}
            },
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = inlined_document(serde_json::json!({
            "$defs": {"N": {"properties": {"up": {"$ref": "#"}}}},
            "$ref": "#/$defs/N",
            "properties": {"m": {"$ref": "#/$defs/N/properties/up"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_body_without_body_refs_in_place() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"N": {"type": "string"}},
            "properties": {"s": {
                "properties": {
                    "n": {"$ref": "#/$defs/N"},
                    "missing": {"$ref": "#/$defs/Missing"},
                    "malformed": {"$ref": "#/properties/%zz"},
                    "other": {"$ref": "other.json#/properties/a"}
                }
            }}
        });
        let actual: serde_json::Value = inlined_document(serde_json::json!({
            "$defs": {"N": {"type": "string"}},
            "properties": {
                "n": {"$ref": "#/$defs/N"},
                "missing": {"$ref": "#/$defs/Missing"},
                "malformed": {"$ref": "#/properties/%zz"},
                "other": {"$ref": "other.json#/properties/a"}
            }
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_body_without_definitions_or_body_refs_in_place() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"properties": {"missing": {"$ref": "#/definitions/Missing"}}}}
        });
        let actual: serde_json::Value = inlined_document(serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {"missing": {"$ref": "#/definitions/Missing"}}
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_an_unmatched_definitions_ref_beside_a_body_ref_as_written() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "missing": {"$ref": "#/$defs/Missing"},
                "self": {"$ref": "#/$defs/Inlined"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = inlined_document(serde_json::json!({"properties": {
            "missing": {"$ref": "#/$defs/Missing"},
            "self": {"$ref": "#"}
        }}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_the_refs_of_a_nested_resource_alone() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$id": "https://example.com/r",
                "properties": {"x": {"type": "string"}, "y": {"$ref": "#/properties/x"}, "z": {"$ref": "#"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = inlined_document(serde_json::json!({"properties": {"r": {
            "$id": "https://example.com/r",
            "properties": {"x": {"type": "string"}, "y": {"$ref": "#/properties/x"}, "z": {"$ref": "#"}}
        }}}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_body_refs_around_a_nested_resource_but_not_inside_it() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "r": {"$id": "https://example.com/r", "properties": {"z": {"$ref": "#"}}},
                "to_r": {"$ref": "#/$defs/Inlined/properties/r"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = inlined_document(serde_json::json!({"properties": {
            "r": {"$id": "https://example.com/r", "properties": {"z": {"$ref": "#"}}},
            "to_r": {"$ref": "#/properties/r"}
        }}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_body_refs_inside_a_fragment_only_id_anchor_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"Inlined": {"properties": {"p": {
                "$id": "#p",
                "properties": {"a": {"type": "string"}, "b": {"$ref": "#/definitions/Inlined/properties/p/properties/a"}}
            }}}},
            "properties": {"a": {"type": "integer"}, "s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value = inlined_beside_root_property(
            TargetDialect::Draft07,
            serde_json::json!({"properties": {"p": {
                "$id": "#p",
                "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/p/properties/a"}}
            }}}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// A standalone schema whose refs point into a `definitions` container that is not the
    /// root's (so it is not hoisted) and beside it into the root itself.
    fn standalone_with_nested_definitions_ref() -> serde_json::Value {
        serde_json::json!({"properties": {
            "x": {"definitions": {"Z": {"type": "integer"}}},
            "z": {"$ref": "#/properties/x/definitions/Z"}
        }})
    }

    #[test]
    fn inline_subschema_rewrites_a_ref_into_a_nested_definitions_container_in_place() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {
                "x": {"definitions": {"Z": {"type": "integer"}}},
                "z": {"$ref": "#/$defs/Inlined/properties/x/definitions/Z"}
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = inlined_document(standalone_with_nested_definitions_ref());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_into_a_nested_definitions_container_keeps_its_target_on_every_target() {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"z": 1}}),
            serde_json::json!({"s": {"z": "x"}}),
        ];
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![vec![true, false], vec![true, false]]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                model_and_document_verdicts(
                    &inlined_beside_root_property(
                        *target,
                        standalone_with_nested_definitions_ref(),
                    ),
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_reuses_one_body_definition_for_a_schema_used_twice() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"next": {"$ref": "#/$defs/Inlined"}}}},
            "properties": {
                "first": {"$ref": "#/$defs/Inlined"},
                "second": {"items": {"$ref": "#/$defs/Inlined"}}
            }
        });
        let standalone: JsonSchema =
            serde_json::from_value(serde_json::json!({"properties": {"next": {"$ref": "#"}}}))
                .expect("a schema");
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let first: JsonSchema = generator.inline_subschema(standalone.clone());
        let second: JsonSchema = generator.inline_subschema(standalone);
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[
                ("first", first),
                ("second", array_of(second)),
            ]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_suffixes_the_body_definitions_of_two_different_schemas() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {
                "Inlined0": {"properties": {"next": {"$ref": "#/$defs/Inlined0"}}},
                "Inlined1": {"items": {"$ref": "#/$defs/Inlined1"}}
            },
            "properties": {"a": {"$ref": "#/$defs/Inlined0"}, "b": {"$ref": "#/$defs/Inlined1"}}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let a: JsonSchema = generator.inline_subschema(
            serde_json::from_value(serde_json::json!({"properties": {"next": {"$ref": "#"}}}))
                .expect("a schema"),
        );
        let b: JsonSchema = generator.inline_subschema(
            serde_json::from_value(serde_json::json!({"items": {"$ref": "#"}})).expect("a schema"),
        );
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[("a", a), ("b", b)]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_inside_a_resource_puts_the_body_definition_in_the_resource() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/R",
            "$defs": {"R": {
                "$id": "https://example.com/r",
                "type": "object",
                "$defs": {"Inlined": {"properties": {"next": {"$ref": "#/$defs/Inlined"}}}},
                "properties": {"s": {"$ref": "#/$defs/Inlined"}}
            }}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let reference: JsonSchema =
            generator.resource_subschema("a::R", "R", "https://example.com/r", |generator| {
                let inlined: JsonSchema = generator.inline_subschema(
                    serde_json::from_value(
                        serde_json::json!({"properties": {"next": {"$ref": "#"}}}),
                    )
                    .expect("a schema"),
                );
                JsonSchema {
                    id: Some("https://example.com/r".to_string()),
                    ..object_schema(&[("s", inlined)])
                }
            });
        let actual: serde_json::Value = generator
            .into_root_schema(reference)
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    // --- a flattened position reads an inlined body definition as that body, so it merges as it
    // would in place ---

    /// A closed standalone object whose property `b` refs its property `a`.
    fn closed_body_with_a_property_ref() -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
            "additionalProperties": false
        })
    }

    /// [`closed_body_with_a_property_ref`] through `inline_subschema`, as a hand-written
    /// `json_schema_with` returns it.
    fn inlined_closed_body(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.inline_subschema(
            serde_json::from_value(closed_body_with_a_property_ref()).expect("a schema"),
        )
    }

    /// The body of [`closed_body_with_a_property_ref`] as a definition under `prefix`.
    fn closed_body_definition(prefix: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "a": {"type": "string"},
                "b": {"$ref": format!("{prefix}/properties/a")}
            },
            "additionalProperties": false
        })
    }

    const FLATTEN_CLOSED_BODY: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
        field: "f",
        schema: inlined_closed_body,
        keys: derive_support::no_keys,
        optional: false,
    }];

    /// Where a derived object under test sits in the document.
    #[derive(Debug, Clone, Copy)]
    enum Placement {
        /// The document root.
        Root,
        /// A named type at root property `n`.
        Nested,
        /// A resource (`$id` `https://example.com/r`) at root property `n`.
        Resource,
    }

    const PLACEMENTS: [Placement; 3] = [Placement::Root, Placement::Nested, Placement::Resource];

    /// A document whose object built by `build` sits at `placement`, written for `target`.
    fn placed_document(
        target: TargetDialect,
        placement: Placement,
        build: fn(&mut SchemaGenerator) -> JsonSchema,
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(target));
        let body: JsonSchema = match placement {
            Placement::Root => build(&mut generator),
            Placement::Nested => {
                let reference: JsonSchema = generator.named_subschema("a::P", "P", build);
                object_schema(&[("n", reference)])
            }
            Placement::Resource => {
                let reference: JsonSchema = generator.resource_subschema(
                    "a::R",
                    "R",
                    "https://example.com/r",
                    |generator: &mut SchemaGenerator| JsonSchema {
                        id: Some("https://example.com/r".to_string()),
                        ..build(generator)
                    },
                );
                object_schema(&[("n", reference)])
            }
        };
        generator.into_root_schema(body)
    }

    /// `instance` where `placement` puts the object under test.
    fn placed_instance(placement: Placement, instance: &serde_json::Value) -> serde_json::Value {
        match placement {
            Placement::Root => instance.clone(),
            Placement::Nested | Placement::Resource => serde_json::json!({"n": instance}),
        }
    }

    fn open_parent_flattening_the_closed_body(generator: &mut SchemaGenerator) -> JsonSchema {
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: FLATTEN_CLOSED_BODY,
                closed: false,
            },
        )
    }

    fn closed_parent_flattening_the_closed_body(generator: &mut SchemaGenerator) -> JsonSchema {
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: FLATTEN_CLOSED_BODY,
                closed: true,
            },
        )
    }

    /// The open and the closed parent, each flattening [`inlined_closed_body`].
    const FLATTENING_PARENTS: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
        open_parent_flattening_the_closed_body,
        closed_parent_flattening_the_closed_body,
    ];

    #[test]
    fn a_flattened_inlined_body_merges_its_properties_as_refs_into_the_body_definition() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "x": {"type": "integer"},
                "a": {"$ref": "#/$defs/Inlined/properties/a"},
                "b": {"$ref": "#/$defs/Inlined/properties/b"}
            },
            "$defs": {"Inlined": closed_body_definition("#/$defs/Inlined")}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_the_closed_body,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_closed_parent_flattening_an_inlined_body_stays_closed_with_additional_properties_on_draft_07()
     {
        let expected: [serde_json::Value; 2] = [
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "x": {"type": "integer"},
                    "a": {"$ref": "#/$defs/Inlined/properties/a"},
                    "b": {"$ref": "#/$defs/Inlined/properties/b"}
                },
                "additionalProperties": false,
                "$defs": {"Inlined": closed_body_definition("#/$defs/Inlined")}
            }),
            serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "x": {"type": "integer"},
                    "a": {"$ref": "#/definitions/Inlined/properties/a"},
                    "b": {"$ref": "#/definitions/Inlined/properties/b"}
                },
                "additionalProperties": false,
                "definitions": {"Inlined": closed_body_definition("#/definitions/Inlined")}
            }),
        ];
        let actual: [serde_json::Value; 2] = model_and_document(
            &placed_document(
                TargetDialect::Draft07,
                Placement::Root,
                closed_parent_flattening_the_closed_body,
            )
            .expect("generated"),
        );
        assert_eq!(expected, actual);
    }

    /// Instances of a parent with `x` flattening [`closed_body_with_a_property_ref`]: `x` beside
    /// the body's keys, the body's keys, a `b` that breaks the ref to `a`, and nothing.
    fn flattened_body_instances() -> [serde_json::Value; 4] {
        [
            serde_json::json!({"x": 1, "a": "s", "b": "t"}),
            serde_json::json!({"a": "s", "b": "t"}),
            serde_json::json!({"a": "s", "b": 5}),
            serde_json::json!({}),
        ]
    }

    #[test]
    fn a_flattened_inlined_body_keeps_its_in_place_verdicts_on_every_target_parent_and_placement() {
        let verdicts: Vec<bool> = vec![true, true, false, true];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![
                Ok(vec![verdicts.clone(), verdicts]);
                JSON_SCHEMA_TARGETS.len() * FLATTENING_PARENTS.len() * PLACEMENTS.len()
            ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = JSON_SCHEMA_TARGETS
            .iter()
            .flat_map(|target: &TargetDialect| {
                FLATTENING_PARENTS.into_iter().flat_map(move |parent| {
                    PLACEMENTS.map(|placement: Placement| {
                        let instances: Vec<serde_json::Value> = flattened_body_instances()
                            .iter()
                            .map(|instance| placed_instance(placement, instance))
                            .collect();
                        placed_document(*target, placement, parent).map(
                            |generated: GeneratedSchema| {
                                model_and_document_verdicts(&generated, &instances)
                            },
                        )
                    })
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_inlined_body_leaves_no_bad_ref_on_every_target_parent_and_placement() {
        let expected: Vec<Result<[Vec<String>; 2], Vec<ReverseCodeGenError>>> =
            vec![Ok([Vec::new(), Vec::new()]); JSON_SCHEMA_TARGETS.len() * 2 * PLACEMENTS.len()];
        let actual: Vec<Result<[Vec<String>; 2], Vec<ReverseCodeGenError>>> = JSON_SCHEMA_TARGETS
            .iter()
            .flat_map(|target: &TargetDialect| {
                FLATTENING_PARENTS.into_iter().flat_map(move |parent| {
                    PLACEMENTS.map(|placement: Placement| {
                        placed_document(*target, placement, parent).map(
                            |generated: GeneratedSchema| {
                                model_and_document(&generated).map(|v| bad_refs(&v))
                            },
                        )
                    })
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// An open parent flattening [`inlined_closed_body`] twice, with the same body at its own
    /// property `s` too.
    fn parent_flattening_the_body_twice_and_using_it_at_a_field(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const TWICE: &[derive_support::FlattenSpec] = &[
            derive_support::FlattenSpec {
                field: "f",
                schema: inlined_closed_body,
                keys: derive_support::no_keys,
                optional: false,
            },
            derive_support::FlattenSpec {
                field: "f",
                schema: inlined_closed_body,
                keys: derive_support::no_keys,
                optional: true,
            },
        ];
        let mut parent: JsonSchema = derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: TWICE,
                closed: false,
            },
        );
        let field: JsonSchema = inlined_closed_body(generator);
        parent.properties.insert("s".to_string(), field.into());
        parent
    }

    #[test]
    fn a_body_flattened_twice_and_used_at_a_field_has_one_body_definition() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "x": {"type": "integer"},
                "a": {"$ref": "#/$defs/Inlined/properties/a"},
                "b": {"$ref": "#/$defs/Inlined/properties/b"},
                "s": {"$ref": "#/$defs/Inlined"}
            },
            "$defs": {"Inlined": closed_body_definition("#/$defs/Inlined")}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            parent_flattening_the_body_twice_and_using_it_at_a_field,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_body_flattened_twice_and_used_at_a_field_keeps_its_verdicts_on_every_target_and_placement()
    {
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"x": 1, "a": "s", "b": "t", "s": {"a": "u", "b": "v"}}),
            serde_json::json!({"s": {"a": "u", "b": 5}}),
            serde_json::json!({"s": {"a": "u", "x": 1}}),
            serde_json::json!({"b": 5}),
        ];
        let verdicts: Vec<bool> = vec![true, false, false, false];
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![verdicts.clone(), verdicts]; JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .flat_map(|target: &TargetDialect| {
                PLACEMENTS.map(|placement: Placement| {
                    let instances: Vec<serde_json::Value> = instances
                        .iter()
                        .map(|instance| placed_instance(placement, instance))
                        .collect();
                    model_and_document_verdicts(
                        &placed_document(
                            *target,
                            placement,
                            parent_flattening_the_body_twice_and_using_it_at_a_field,
                        )
                        .expect("generated"),
                        &instances,
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// An internally tagged (`t`) enum, closed or open, whose one variant `V` is a newtype of the
    /// type returning [`inlined_closed_body`].
    fn internally_tagged_newtype_of_the_body(
        generator: &mut SchemaGenerator,
        closed: bool,
    ) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "V",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Newtype {
                schema: inlined_closed_body,
                flattened: inlined_closed_body,
            },
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Internal { tag: "t" },
                variants: VARIANTS,
                closed,
                flattened: false,
            },
        )
    }

    fn closed_internally_tagged_newtype_of_the_body(generator: &mut SchemaGenerator) -> JsonSchema {
        internally_tagged_newtype_of_the_body(generator, true)
    }

    fn open_internally_tagged_newtype_of_the_body(generator: &mut SchemaGenerator) -> JsonSchema {
        internally_tagged_newtype_of_the_body(generator, false)
    }

    #[test]
    fn an_internally_tagged_newtype_of_an_inlined_body_merges_the_tag_into_the_body() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "t": {"type": "string", "const": "V"},
                "a": {"$ref": "#/$defs/Inlined/properties/a"},
                "b": {"$ref": "#/$defs/Inlined/properties/b"}
            },
            "required": ["t"],
            "additionalProperties": false,
            "$defs": {"Inlined": closed_body_definition("#/$defs/Inlined")}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            closed_internally_tagged_newtype_of_the_body,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_internally_tagged_newtype_of_an_inlined_body_keeps_its_verdicts_on_every_target() {
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"t": "V", "a": "s", "b": "t"}),
            serde_json::json!({"t": "V", "a": "s", "b": 5}),
            serde_json::json!({"t": "V", "a": "s", "x": 1}),
            serde_json::json!({"a": "s"}),
        ];
        let verdicts: Vec<bool> = vec![true, false, false, false];
        let enums: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            closed_internally_tagged_newtype_of_the_body,
            open_internally_tagged_newtype_of_the_body,
        ];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![
                Ok(vec![verdicts.clone(), verdicts]);
                JSON_SCHEMA_TARGETS.len() * enums.len() * PLACEMENTS.len()
            ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = JSON_SCHEMA_TARGETS
            .iter()
            .flat_map(|target: &TargetDialect| {
                enums.into_iter().flat_map(|build| {
                    PLACEMENTS.map(|placement: Placement| {
                        let instances: Vec<serde_json::Value> = instances
                            .iter()
                            .map(|instance| placed_instance(placement, instance))
                            .collect();
                        placed_document(*target, placement, build).map(
                            |generated: GeneratedSchema| {
                                model_and_document_verdicts(&generated, &instances)
                            },
                        )
                    })
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// `standalone` through `inline_subschema`.
    fn inline_json(generator: &mut SchemaGenerator, standalone: serde_json::Value) -> JsonSchema {
        generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"))
    }

    /// A closed body that is not a plain object (`minProperties`), with a property ref.
    fn inlined_non_plain_body(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "minProperties": 0,
                "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
                "additionalProperties": false
            }),
        )
    }

    /// [`inlined_non_plain_body`] with an `$anchor` on property `a`.
    fn inlined_non_plain_body_with_an_anchor(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "minProperties": 0,
                "properties": {
                    "a": {"$anchor": "A", "type": "string"},
                    "b": {"$ref": "#/properties/a"}
                },
                "additionalProperties": false
            }),
        )
    }

    /// A closed plain body with an `$anchor` on property `a`.
    fn inlined_plain_body_with_an_anchor(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "a": {"$anchor": "A", "type": "string"},
                    "b": {"$ref": "#/properties/a"}
                },
                "additionalProperties": false
            }),
        )
    }

    fn open_parent_flattening_the_non_plain_body(generator: &mut SchemaGenerator) -> JsonSchema {
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: &[derive_support::FlattenSpec {
                    field: "f",
                    schema: inlined_non_plain_body,
                    keys: derive_support::no_keys,
                    optional: false,
                }],
                closed: false,
            },
        )
    }

    fn open_parent_flattening_the_non_plain_body_with_an_anchor(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: &[derive_support::FlattenSpec {
                    field: "f",
                    schema: inlined_non_plain_body_with_an_anchor,
                    keys: derive_support::no_keys,
                    optional: false,
                }],
                closed: false,
            },
        )
    }

    fn open_parent_flattening_the_plain_body_with_an_anchor(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: &[derive_support::FlattenSpec {
                    field: "f",
                    schema: inlined_plain_body_with_an_anchor,
                    keys: derive_support::no_keys,
                    optional: false,
                }],
                closed: false,
            },
        )
    }

    #[test]
    fn a_flattened_non_plain_inlined_body_without_identifiers_accepts_the_parent_keys_on_every_target()
     {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"x": 1, "a": "s", "b": "t"}),
            serde_json::json!({"a": "s", "b": 5}),
            serde_json::json!({}),
        ];
        let verdicts: Vec<bool> = vec![true, false, true];
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![verdicts.clone(), verdicts]; JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .flat_map(|target: &TargetDialect| {
                PLACEMENTS.map(|placement: Placement| {
                    let instances: Vec<serde_json::Value> = instances
                        .iter()
                        .map(|instance| placed_instance(placement, instance))
                        .collect();
                    model_and_document_verdicts(
                        &placed_document(
                            *target,
                            placement,
                            open_parent_flattening_the_non_plain_body,
                        )
                        .expect("generated"),
                        &instances,
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_non_plain_inlined_body_declaring_an_anchor_merges_its_properties_as_refs() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"x": {"type": "integer"}},
            "allOf": [{
                "type": "object",
                "minProperties": 0,
                "properties": {
                    "a": {"$ref": "#/$defs/Inlined/properties/a"},
                    "b": {"$ref": "#/$defs/Inlined/properties/b"},
                    "x": true
                },
                "additionalProperties": false
            }],
            "$defs": {"Inlined": {
                "type": "object",
                "minProperties": 0,
                "properties": {
                    "a": {"$anchor": "A", "type": "string"},
                    "b": {"$ref": "#/$defs/Inlined/properties/a"}
                },
                "additionalProperties": false
            }}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_the_non_plain_body_with_an_anchor,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_plain_inlined_body_declares_its_anchor_once() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "x": {"type": "integer"},
                "a": {"$ref": "#/$defs/Inlined/properties/a"},
                "b": {"$ref": "#/$defs/Inlined/properties/b"}
            },
            "$defs": {"Inlined": {
                "type": "object",
                "properties": {
                    "a": {"$anchor": "A", "type": "string"},
                    "b": {"$ref": "#/$defs/Inlined/properties/a"}
                },
                "additionalProperties": false
            }}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_the_plain_body_with_an_anchor,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    // --- a flattened position reads a ref to a closed definition as that definition's body, and
    // points a ref in an opened branch at the definition's opened twin ---

    /// A standalone schema that is a `$ref` to its closed `container` entry `Closed`
    /// ([`closed_body_definition`]).
    fn ref_to_a_closed_entry(container: &str) -> serde_json::Value {
        let prefix: String = format!("#/{container}/Closed");
        serde_json::json!({
            container: {"Closed": closed_body_definition(&prefix)},
            "$ref": prefix
        })
    }

    fn inlined_ref_to_a_closed_defs_entry(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(generator, ref_to_a_closed_entry("$defs"))
    }

    fn inlined_ref_to_a_closed_definitions_entry(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(generator, ref_to_a_closed_entry("definitions"))
    }

    /// A `$ref` to an entry `Alias` that is only a `$ref` to the closed entry `Closed`.
    fn inlined_ref_through_an_alias(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {
                    "Alias": {"$ref": "#/$defs/Closed"},
                    "Closed": closed_body_definition("#/$defs/Closed")
                },
                "$ref": "#/$defs/Alias"
            }),
        )
    }

    /// An `anyOf` of a `$ref` to the closed entry `Closed` and an object that requires `z`.
    fn inlined_any_of_a_ref_to_a_closed_entry(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"Closed": closed_body_definition("#/$defs/Closed")},
                "anyOf": [{"$ref": "#/$defs/Closed"}, {"type": "object", "required": ["z"]}]
            }),
        )
    }

    /// A `$ref` to the closed entry `Closed` beside `required`.
    fn inlined_ref_with_a_sibling_to_a_closed_entry(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"Closed": closed_body_definition("#/$defs/Closed")},
                "$ref": "#/$defs/Closed",
                "required": ["a"]
            }),
        )
    }

    /// An `allOf` of a `$ref` to the closed entry `Closed`, which declares an `$anchor` on its
    /// property `a`.
    fn inlined_all_of_a_ref_to_a_closed_entry_with_an_anchor(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"Closed": {
                    "type": "object",
                    "properties": {"a": {"$anchor": "A", "type": "string"}},
                    "additionalProperties": false
                }},
                "allOf": [{"$ref": "#/$defs/Closed"}]
            }),
        )
    }

    /// An `anyOf` of a `$ref` to the closed entry `Node`, whose own `anyOf` refs `Node` again.
    fn inlined_any_of_a_ref_to_a_closed_self_referring_entry(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"Node": {
                    "type": "object",
                    "additionalProperties": false,
                    "anyOf": [{"required": ["a"]}, {"$ref": "#/$defs/Node"}]
                }},
                "anyOf": [{"$ref": "#/$defs/Node"}]
            }),
        )
    }

    /// A `$ref` to an entry `A` that is a `$ref` to `B`, which is a `$ref` to `A`.
    fn inlined_ref_cycle(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"A": {"$ref": "#/$defs/B"}, "B": {"$ref": "#/$defs/A"}},
                "$ref": "#/$defs/A"
            }),
        )
    }

    /// The named type `C`: a closed object with a string property `a`.
    fn named_closed_object(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.named_subschema("a::C", "C", |_| JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::from([("a".to_string(), Schema::from(string_schema()))]),
            additional_properties: Some(Schema::Bool(false)),
            ..JsonSchema::default()
        })
    }

    /// An untagged enum, as flattened, whose variants are a newtype of [`named_closed_object`]
    /// and a unit.
    fn untagged_enum_of_a_named_closed_object(generator: &mut SchemaGenerator) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "C",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Newtype {
                schema: named_closed_object,
                flattened: named_closed_object,
            },
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Untagged {
                    one_of: false,
                    flatten_single_entry: false,
                },
                variants: VARIANTS,
                closed: false,
                flattened: true,
            },
        )
    }

    /// An internally tagged (`t`) closed enum whose one variant `V` is a newtype of the type
    /// returning [`inlined_ref_to_a_closed_defs_entry`].
    fn internally_tagged_newtype_of_a_ref_to_a_closed_entry(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "V",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Newtype {
                schema: inlined_ref_to_a_closed_defs_entry,
                flattened: inlined_ref_to_a_closed_defs_entry,
            },
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Internal { tag: "t" },
                variants: VARIANTS,
                closed: true,
                flattened: false,
            },
        )
    }

    fn string_field_schema(_: &mut SchemaGenerator) -> JsonSchema {
        string_schema()
    }

    fn integer_field_schema(_: &mut SchemaGenerator) -> JsonSchema {
        integer_schema()
    }

    /// An optional string field `key`.
    const fn optional_string_field(key: &'static str) -> derive_support::FieldSpec {
        optional_field(key, string_field_schema)
    }

    /// An optional field `key` of the type `schema` builds.
    const fn optional_field(
        key: &'static str,
        schema: derive_support::SchemaFn,
    ) -> derive_support::FieldSpec {
        derive_support::FieldSpec {
            key,
            aliases: &[],
            schema,
            required: false,
            doc: &[],
            minimum: None,
            maximum: None,
            exclusive_minimum: None,
            exclusive_maximum: None,
            multiple_of: None,
            min_items: None,
            max_items: None,
            unique_items: false,
            min_length: None,
            max_length: None,
            pattern: None,
            deprecated: false,
            default: None,
        }
    }

    /// The parent's own field in the tests of a flattened inlined body: an optional integer `x`.
    const X_FIELD: &[derive_support::FieldSpec] = &[optional_field("x", integer_field_schema)];

    /// The parent's own field: an optional string `name`.
    const NAME_FIELD: &[derive_support::FieldSpec] = &[optional_string_field("name")];

    /// An object of an optional string field `name` and `flattens`, closed or open.
    fn parent_flattening(
        generator: &mut SchemaGenerator,
        flattens: &'static [derive_support::FlattenSpec],
        closed: bool,
    ) -> JsonSchema {
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: NAME_FIELD,
                flattens,
                closed,
            },
        )
    }

    /// An open and a closed parent (see [`parent_flattening`]) flattening `$schema`
    /// once, as a field that is not an `Option`.
    macro_rules! flattening_parents {
        ($open:ident, $closed:ident, $schema:path) => {
            fn $open(generator: &mut SchemaGenerator) -> JsonSchema {
                const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
                    field: "f",
                    schema: $schema,
                    keys: derive_support::no_keys,
                    optional: false,
                }];
                parent_flattening(generator, FLATTENS, false)
            }

            fn $closed(generator: &mut SchemaGenerator) -> JsonSchema {
                const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
                    field: "f",
                    schema: $schema,
                    keys: derive_support::no_keys,
                    optional: false,
                }];
                parent_flattening(generator, FLATTENS, true)
            }
        };
    }

    /// An open parent (see [`parent_flattening`]) flattening `$schema` once, as a field that is
    /// not an `Option`.
    macro_rules! open_flattening_parent {
        ($open:ident, $schema:path) => {
            fn $open(generator: &mut SchemaGenerator) -> JsonSchema {
                const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
                    field: "f",
                    schema: $schema,
                    keys: derive_support::no_keys,
                    optional: false,
                }];
                parent_flattening(generator, FLATTENS, false)
            }
        };
    }

    flattening_parents!(
        open_parent_flattening_a_ref_to_a_closed_defs_entry,
        closed_parent_flattening_a_ref_to_a_closed_defs_entry,
        inlined_ref_to_a_closed_defs_entry
    );
    flattening_parents!(
        open_parent_flattening_a_ref_to_a_closed_definitions_entry,
        closed_parent_flattening_a_ref_to_a_closed_definitions_entry,
        inlined_ref_to_a_closed_definitions_entry
    );
    flattening_parents!(
        open_parent_flattening_a_ref_through_an_alias,
        closed_parent_flattening_a_ref_through_an_alias,
        inlined_ref_through_an_alias
    );
    flattening_parents!(
        open_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
        closed_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
        inlined_any_of_a_ref_to_a_closed_entry
    );
    flattening_parents!(
        open_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
        closed_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
        inlined_ref_with_a_sibling_to_a_closed_entry
    );
    flattening_parents!(
        open_parent_flattening_an_all_of_a_ref_to_a_closed_entry_with_an_anchor,
        closed_parent_flattening_an_all_of_a_ref_to_a_closed_entry_with_an_anchor,
        inlined_all_of_a_ref_to_a_closed_entry_with_an_anchor
    );
    flattening_parents!(
        open_parent_flattening_an_any_of_a_ref_to_a_closed_self_referring_entry,
        closed_parent_flattening_an_any_of_a_ref_to_a_closed_self_referring_entry,
        inlined_any_of_a_ref_to_a_closed_self_referring_entry
    );
    flattening_parents!(
        open_parent_flattening_a_ref_cycle,
        closed_parent_flattening_a_ref_cycle,
        inlined_ref_cycle
    );
    flattening_parents!(
        open_parent_flattening_an_untagged_enum_of_a_named_closed_object,
        closed_parent_flattening_an_untagged_enum_of_a_named_closed_object,
        untagged_enum_of_a_named_closed_object
    );

    /// The verdicts of one target and placement (see [`model_and_document_verdicts`]).
    type PlacedVerdicts = Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>;

    /// The bad refs of one target and placement (see [`bad_refs`]).
    type PlacedBadRefs = Result<[Vec<String>; 2], Vec<ReverseCodeGenError>>;

    /// The verdicts on `instances` (placed) of the model and document `build` writes, for every
    /// target in `targets` and every placement, in that order.
    fn placed_verdicts(
        targets: &[TargetDialect],
        build: fn(&mut SchemaGenerator) -> JsonSchema,
        instances: &[serde_json::Value],
    ) -> Vec<PlacedVerdicts> {
        targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                PLACEMENTS.map(|placement: Placement| {
                    let instances: Vec<serde_json::Value> = instances
                        .iter()
                        .map(|instance| placed_instance(placement, instance))
                        .collect();
                    placed_document(*target, placement, build).map(|generated: GeneratedSchema| {
                        model_and_document_verdicts(&generated, &instances)
                    })
                })
            })
            .collect()
    }

    /// `verdicts` (for the model and the document alike) for every target in `targets` and
    /// every placement.
    fn expected_placed_verdicts(
        targets: &[TargetDialect],
        verdicts: &[bool],
    ) -> Vec<PlacedVerdicts> {
        vec![Ok(vec![verdicts.to_vec(), verdicts.to_vec()]); targets.len() * PLACEMENTS.len()]
    }

    /// The bad refs ([`bad_refs`]) of the model and document `build` writes, for every target in
    /// `targets` and every placement.
    fn placed_bad_refs(
        targets: &[TargetDialect],
        build: fn(&mut SchemaGenerator) -> JsonSchema,
    ) -> Vec<PlacedBadRefs> {
        targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                PLACEMENTS.map(|placement: Placement| {
                    placed_document(*target, placement, build).map(|generated: GeneratedSchema| {
                        model_and_document(&generated).map(|v| bad_refs(&v))
                    })
                })
            })
            .collect()
    }

    /// The targets where `unevaluatedProperties` exists, so a closed parent can close over an
    /// `allOf` part.
    const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi31,
    ];

    /// Instances of a parent flattening a closed object of a string `a` and a `b` that refs
    /// `a`: every key, an unknown key, a `b` that breaks the ref to `a`, and nothing.
    fn parent_and_closed_entry_instances() -> [serde_json::Value; 4] {
        [
            serde_json::json!({"a": "s", "b": "t"}),
            serde_json::json!({"a": "s", "y": true}),
            serde_json::json!({"a": "s", "b": 5}),
            serde_json::json!({}),
        ]
    }

    const OPEN_PARENT_VERDICTS: [bool; 4] = [true, true, false, true];
    const CLOSED_PARENT_VERDICTS: [bool; 4] = [true, false, false, true];

    #[test]
    fn a_flattened_ref_to_a_closed_defs_entry_merges_its_properties_as_refs_into_the_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "a": {"$ref": "#/$defs/Closed/properties/a"},
                "b": {"$ref": "#/$defs/Closed/properties/b"}
            },
            "$defs": {"Closed": closed_body_definition("#/$defs/Closed")}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_a_ref_to_a_closed_defs_entry,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_closed_parent_flattening_a_ref_to_a_closed_definitions_entry_stays_closed_on_draft_07() {
        let expected: [serde_json::Value; 2] = [
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "a": {"$ref": "#/$defs/Closed/properties/a"},
                    "b": {"$ref": "#/$defs/Closed/properties/b"}
                },
                "additionalProperties": false,
                "$defs": {"Closed": closed_body_definition("#/$defs/Closed")}
            }),
            serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "a": {"$ref": "#/definitions/Closed/properties/a"},
                    "b": {"$ref": "#/definitions/Closed/properties/b"}
                },
                "additionalProperties": false,
                "definitions": {"Closed": closed_body_definition("#/definitions/Closed")}
            }),
        ];
        let actual: [serde_json::Value; 2] = model_and_document(
            &placed_document(
                TargetDialect::Draft07,
                Placement::Root,
                closed_parent_flattening_a_ref_to_a_closed_definitions_entry,
            )
            .expect("generated"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_open_parent_flattening_a_ref_to_a_closed_entry_accepts_its_keys_on_every_target() {
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 3] = [
            open_parent_flattening_a_ref_to_a_closed_defs_entry,
            open_parent_flattening_a_ref_to_a_closed_definitions_entry,
            open_parent_flattening_a_ref_through_an_alias,
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = parents
            .map(|_| expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &OPEN_PARENT_VERDICTS))
            .to_vec();
        let actual: Vec<Vec<PlacedVerdicts>> = parents
            .map(|parent| {
                placed_verdicts(
                    &JSON_SCHEMA_TARGETS,
                    parent,
                    &parent_and_closed_entry_instances(),
                )
            })
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_closed_parent_flattening_a_ref_to_a_closed_entry_rejects_only_unknown_keys_on_every_target()
     {
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 3] = [
            closed_parent_flattening_a_ref_to_a_closed_defs_entry,
            closed_parent_flattening_a_ref_to_a_closed_definitions_entry,
            closed_parent_flattening_a_ref_through_an_alias,
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = parents
            .map(|_| expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &CLOSED_PARENT_VERDICTS))
            .to_vec();
        let actual: Vec<Vec<PlacedVerdicts>> = parents
            .map(|parent| {
                placed_verdicts(
                    &JSON_SCHEMA_TARGETS,
                    parent,
                    &parent_and_closed_entry_instances(),
                )
            })
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_closed_entry_leaves_no_bad_ref_on_every_target_parent_and_placement() {
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 6] = [
            open_parent_flattening_a_ref_to_a_closed_defs_entry,
            closed_parent_flattening_a_ref_to_a_closed_defs_entry,
            open_parent_flattening_a_ref_to_a_closed_definitions_entry,
            closed_parent_flattening_a_ref_to_a_closed_definitions_entry,
            open_parent_flattening_a_ref_through_an_alias,
            closed_parent_flattening_a_ref_through_an_alias,
        ];
        let expected: Vec<Vec<PlacedBadRefs>> = parents
            .map(|_| {
                vec![Ok([Vec::new(), Vec::new()]); JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()]
            })
            .to_vec();
        let actual: Vec<Vec<PlacedBadRefs>> = parents
            .map(|parent| placed_bad_refs(&JSON_SCHEMA_TARGETS, parent))
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_through_an_alias_merges_the_aliased_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "a": {"$ref": "#/$defs/Closed/properties/a"},
                "b": {"$ref": "#/$defs/Closed/properties/b"}
            },
            "$defs": {
                "Alias": {"$ref": "#/$defs/Closed"},
                "Closed": closed_body_definition("#/$defs/Closed")
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_a_ref_through_an_alias,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_cycle_stays_a_ref() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"$ref": "#/$defs/A"}],
            "$defs": {"A": {"$ref": "#/$defs/B"}, "B": {"$ref": "#/$defs/A"}}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_a_ref_cycle,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    /// The flattened twin of [`closed_body_definition`] under `prefix` for a parent with `name`:
    /// still closed, naming `name` too, its refs still pointing into the closed entry.
    fn opened_closed_body_definition(prefix: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "a": {"type": "string"},
                "b": {"$ref": format!("{prefix}/properties/a")},
                "name": true
            },
            "additionalProperties": false
        })
    }

    #[test]
    fn a_ref_to_a_closed_entry_in_a_flattened_any_of_points_at_its_opened_twin() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"anyOf": [
                {"$ref": "#/$defs/ClosedFlattened"},
                {"type": "object", "required": ["z"]}
            ]}],
            "$defs": {
                "Closed": closed_body_definition("#/$defs/Closed"),
                "ClosedFlattened": opened_closed_body_definition("#/$defs/Closed")
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_with_a_sibling_to_a_closed_entry_points_at_its_opened_twin() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"$ref": "#/$defs/ClosedFlattened", "required": ["a"]}],
            "unevaluatedProperties": false,
            "$defs": {
                "Closed": closed_body_definition("#/$defs/Closed"),
                "ClosedFlattened": opened_closed_body_definition("#/$defs/Closed")
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            closed_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    /// Instances of a parent flattening [`inlined_any_of_a_ref_to_a_closed_entry`]: every key, an
    /// unknown key beside the entry's, the other branch (whose keys no branch evaluates), a `b`
    /// that breaks the ref to `a` (so only the other branch could match, and it does not), and
    /// nothing.
    fn parent_and_any_of_instances() -> [serde_json::Value; 5] {
        [
            serde_json::json!({"a": "s", "b": "t"}),
            serde_json::json!({"a": "s", "y": true}),
            serde_json::json!({"a": 5, "z": true}),
            serde_json::json!({"a": "s", "b": 5}),
            serde_json::json!({}),
        ]
    }

    #[test]
    fn an_open_parent_flattening_an_any_of_a_ref_to_a_closed_entry_accepts_only_its_keys_on_every_target()
     {
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            open_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
            &parent_and_any_of_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_closed_parent_flattening_an_any_of_a_ref_to_a_closed_entry_rejects_unevaluated_keys() {
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&UNEVALUATED_TARGETS, &[true, false, false, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &UNEVALUATED_TARGETS,
            closed_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
            &parent_and_any_of_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry_accepts_only_its_keys() {
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            open_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
            closed_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = vec![
            // `required: ["a"]` rejects an object without `a`.
            expected_placed_verdicts(&UNEVALUATED_TARGETS, &[true, false, false, false]),
            expected_placed_verdicts(&UNEVALUATED_TARGETS, &[true, false, false, false]),
        ];
        let actual: Vec<Vec<PlacedVerdicts>> = parents
            .map(|parent| {
                placed_verdicts(
                    &UNEVALUATED_TARGETS,
                    parent,
                    &parent_and_closed_entry_instances(),
                )
            })
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_opened_twin_and_its_entry_leave_no_bad_ref_on_every_target_parent_and_placement() {
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 12] = [
            open_parent_flattening_a_ref_cycle,
            closed_parent_flattening_a_ref_cycle,
            open_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
            closed_parent_flattening_an_any_of_a_ref_to_a_closed_entry,
            open_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
            closed_parent_flattening_a_ref_with_a_sibling_to_a_closed_entry,
            open_parent_flattening_an_all_of_a_ref_to_a_closed_entry_with_an_anchor,
            closed_parent_flattening_an_all_of_a_ref_to_a_closed_entry_with_an_anchor,
            open_parent_flattening_an_any_of_a_ref_to_a_closed_self_referring_entry,
            closed_parent_flattening_an_any_of_a_ref_to_a_closed_self_referring_entry,
            open_parent_flattening_an_untagged_enum_of_a_named_closed_object,
            closed_parent_flattening_an_untagged_enum_of_a_named_closed_object,
        ];
        let expected: Vec<Vec<PlacedBadRefs>> = parents
            .map(|_| {
                vec![Ok([Vec::new(), Vec::new()]); UNEVALUATED_TARGETS.len() * PLACEMENTS.len()]
            })
            .to_vec();
        let actual: Vec<Vec<PlacedBadRefs>> = parents
            .map(|parent| placed_bad_refs(&UNEVALUATED_TARGETS, parent))
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_opened_twin_of_an_entry_with_an_anchor_refers_to_the_anchored_schema() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"allOf": [{"$ref": "#/$defs/ClosedFlattened"}]}],
            "$defs": {
                "Closed": {
                    "type": "object",
                    "properties": {"a": {"$anchor": "A", "type": "string"}},
                    "additionalProperties": false
                },
                "ClosedFlattened": {
                    "type": "object",
                    "properties": {"a": {"$ref": "#/$defs/Closed/properties/a"}, "name": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_all_of_a_ref_to_a_closed_entry_with_an_anchor,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_opened_twin_of_a_self_referring_entry_refers_to_itself() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"anyOf": [{"$ref": "#/$defs/NodeFlattened"}]}],
            "$defs": {
                "Node": {
                    "type": "object",
                    "additionalProperties": false,
                    "anyOf": [{"required": ["a"]}, {"$ref": "#/$defs/Node"}]
                },
                "NodeFlattened": {
                    "type": "object",
                    "properties": {"name": true},
                    "additionalProperties": false,
                    "anyOf": [{"required": ["a"]}, {"$ref": "#/$defs/NodeFlattened"}]
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_any_of_a_ref_to_a_closed_self_referring_entry,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_untagged_enum_points_a_closed_named_variant_at_its_opened_twin() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"anyOf": [{"$ref": "#/$defs/CFlattened"}]}],
            "unevaluatedProperties": false,
            "$defs": {
                "C": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                },
                "CFlattened": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "name": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            closed_parent_flattening_an_untagged_enum_of_a_named_closed_object,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_untagged_enum_of_a_named_closed_object_accepts_only_the_parent_keys() {
        let instances: [serde_json::Value; 6] = [
            serde_json::json!({"a": "s"}),
            serde_json::json!({"a": 5}),
            serde_json::json!({"a": "s", "y": true}),
            serde_json::json!({}),
            serde_json::json!({"name": "n", "a": "s"}),
            serde_json::json!({"name": "n", "a": "s", "y": 1}),
        ];
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            open_parent_flattening_an_untagged_enum_of_a_named_closed_object,
            closed_parent_flattening_an_untagged_enum_of_a_named_closed_object,
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = vec![
            expected_placed_verdicts(
                &UNEVALUATED_TARGETS,
                &[true, false, false, true, true, false],
            ),
            expected_placed_verdicts(
                &UNEVALUATED_TARGETS,
                &[true, false, false, true, true, false],
            ),
        ];
        let actual: Vec<Vec<PlacedVerdicts>> = parents
            .map(|parent| placed_verdicts(&UNEVALUATED_TARGETS, parent, &instances))
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_open_parent_flattening_an_untagged_enum_of_a_named_closed_object_accepts_only_its_keys_on_draft_4_to_7()
     {
        let targets: [TargetDialect; 3] = [
            TargetDialect::Draft04,
            TargetDialect::Draft06,
            TargetDialect::Draft07,
        ];
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"name": "n", "a": "s"}),
            serde_json::json!({"a": 5}),
            serde_json::json!({"a": "s", "y": true}),
            serde_json::json!({"name": "n", "a": "s", "y": 1}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&targets, &[true, false, false, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &targets,
            open_parent_flattening_an_untagged_enum_of_a_named_closed_object,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    /// An open parent with `name` and [`named_closed_object`] at its field `c`, flattening
    /// [`untagged_enum_of_a_named_closed_object`] twice.
    fn parent_flattening_the_enum_twice_and_using_its_variant_at_a_field(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const TWICE: &[derive_support::FlattenSpec] = &[
            derive_support::FlattenSpec {
                field: "f",
                schema: untagged_enum_of_a_named_closed_object,
                keys: derive_support::no_keys,
                optional: false,
            },
            derive_support::FlattenSpec {
                field: "f",
                schema: untagged_enum_of_a_named_closed_object,
                keys: derive_support::no_keys,
                optional: true,
            },
        ];
        const FIELDS: &[derive_support::FieldSpec] = &[
            optional_string_field("name"),
            optional_field("c", named_closed_object),
        ];
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: FIELDS,
                flattens: TWICE,
                closed: false,
            },
        )
    }

    #[test]
    fn a_definition_flattened_twice_has_one_opened_twin_and_stays_closed_at_a_field() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}, "c": {"$ref": "#/$defs/C"}},
            "allOf": [
                {"anyOf": [{"$ref": "#/$defs/CFlattened"}]},
                {"anyOf": [{"anyOf": [{"$ref": "#/$defs/CFlattened"}]}, true]}
            ],
            "$defs": {
                "C": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                },
                "CFlattened": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "name": true, "c": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            parent_flattening_the_enum_twice_and_using_its_variant_at_a_field,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_definition_flattened_twice_keeps_its_closed_verdicts_at_a_field_on_every_target() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"a": "s", "c": {"a": "t"}}),
            serde_json::json!({"a": "s", "c": {"a": "t", "y": true}}),
            serde_json::json!({"a": 5, "c": {"a": "t"}}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            parent_flattening_the_enum_twice_and_using_its_variant_at_a_field,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_internally_tagged_newtype_of_a_ref_to_a_closed_entry_merges_the_tag_into_the_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "t": {"type": "string", "const": "V"},
                "a": {"$ref": "#/$defs/Closed/properties/a"},
                "b": {"$ref": "#/$defs/Closed/properties/b"}
            },
            "required": ["t"],
            "additionalProperties": false,
            "$defs": {"Closed": closed_body_definition("#/$defs/Closed")}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            internally_tagged_newtype_of_a_ref_to_a_closed_entry,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_internally_tagged_newtype_of_a_ref_to_a_closed_entry_accepts_the_tag_on_every_target() {
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"t": "V", "a": "s", "b": "t"}),
            serde_json::json!({"t": "V", "a": "s", "b": 5}),
            serde_json::json!({"t": "V", "a": "s", "x": 1}),
            serde_json::json!({"a": "s"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, false, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            internally_tagged_newtype_of_a_ref_to_a_closed_entry,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    // --- a flattened part accepts exactly the keys serde hands it beside its own: the parent's
    // fields, and no unknown key ---

    /// The keyword that names a plain-name fragment on the generator's target: `$anchor` from
    /// 2019-09, a fragment `$id` on draft 6 and 7, and `id` on draft 4.
    fn anchor_keyword(generator: &SchemaGenerator) -> &'static str {
        match generator.settings.target().spec_version() {
            Some(SpecVersion::Draft04) => "id",
            Some(SpecVersion::Draft06 | SpecVersion::Draft07) => "$id",
            _ => "$anchor",
        }
    }

    /// An `anyOf` of a `$ref` `#C` to the closed entry `Closed` by its plain-name fragment (see
    /// [`anchor_keyword`]) and an object that requires `z`.
    fn inlined_any_of_an_anchor_ref_to_a_closed_entry(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        let anchor: serde_json::Value = serde_json::Value::String(
            if anchor_keyword(generator) == "$anchor" {
                "C"
            } else {
                "#C"
            }
            .to_string(),
        );
        let container: &str = if anchor_keyword(generator) == "$anchor" {
            "$defs"
        } else {
            "definitions"
        };
        inline_json(
            generator,
            serde_json::json!({
                container: {"Closed": {
                    anchor_keyword(generator): anchor,
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                }},
                "anyOf": [{"$ref": "#C"}, {"type": "object", "required": ["z"]}]
            }),
        )
    }

    /// An `anyOf` of a `$ref` to the closed schema at the pointer `/$defs/W/properties/inner`.
    fn inlined_any_of_a_pointer_tail_ref_to_a_closed_schema(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"W": {
                    "type": "object",
                    "properties": {"inner": {
                        "type": "object",
                        "properties": {"a": {"type": "string"}},
                        "additionalProperties": false
                    }}
                }},
                "anyOf": [{"$ref": "#/$defs/W/properties/inner"}]
            }),
        )
    }

    /// A map of integers: `additionalProperties` a schema, beside `minProperties`.
    fn inlined_map_of_integers(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "minProperties": 0,
                "additionalProperties": {"type": "integer"}
            }),
        )
    }

    /// An object whose only key may be `a` (`propertyNames`).
    fn inlined_property_names_of_a(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"type": "object", "propertyNames": {"enum": ["a"]}}),
        )
    }

    /// An object closed through `if: true` and `then`.
    fn inlined_if_then_closed(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "if": true,
                "then": {"properties": {"a": {"type": "string"}}, "additionalProperties": false}
            }),
        )
    }

    /// An `anyOf` of a `$dynamicRef` to the closed entry `C`, which declares the
    /// `$dynamicAnchor` `C`.
    fn inlined_any_of_a_dynamic_ref_to_a_closed_entry(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"C": {
                    "$dynamicAnchor": "C",
                    "type": "object",
                    "additionalProperties": false
                }},
                "anyOf": [{"$dynamicRef": "#C"}]
            }),
        )
    }

    /// A closed object with a `$recursiveAnchor`, whose `anyOf` holds a `$recursiveRef` to it.
    fn inlined_recursive_ref_to_a_closed_root(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$recursiveAnchor": true,
                "type": "object",
                "minProperties": 0,
                "additionalProperties": false,
                "anyOf": [{"required": ["a"]}, {"not": {"$recursiveRef": "#"}}]
            }),
        )
    }

    /// [`inlined_recursive_ref_to_a_closed_root`] with a `$ref` in place of the `$recursiveRef`.
    fn inlined_ref_to_a_closed_anchored_root(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$recursiveAnchor": true,
                "type": "object",
                "minProperties": 0,
                "additionalProperties": false,
                "anyOf": [{"required": ["a"]}, {"not": {"$ref": "#"}}]
            }),
        )
    }

    flattening_parents!(
        open_parent_flattening_an_any_of_an_anchor_ref_to_a_closed_entry,
        closed_parent_flattening_an_any_of_an_anchor_ref_to_a_closed_entry,
        inlined_any_of_an_anchor_ref_to_a_closed_entry
    );
    flattening_parents!(
        open_parent_flattening_an_any_of_a_pointer_tail_ref_to_a_closed_schema,
        closed_parent_flattening_an_any_of_a_pointer_tail_ref_to_a_closed_schema,
        inlined_any_of_a_pointer_tail_ref_to_a_closed_schema
    );
    open_flattening_parent!(
        open_parent_flattening_a_map_of_integers,
        inlined_map_of_integers
    );
    open_flattening_parent!(
        open_parent_flattening_property_names_of_a,
        inlined_property_names_of_a
    );
    open_flattening_parent!(
        open_parent_flattening_an_if_then_closed_object,
        inlined_if_then_closed
    );
    open_flattening_parent!(
        open_parent_flattening_an_any_of_a_dynamic_ref_to_a_closed_entry,
        inlined_any_of_a_dynamic_ref_to_a_closed_entry
    );
    open_flattening_parent!(
        open_parent_flattening_a_recursive_ref_to_a_closed_root,
        inlined_recursive_ref_to_a_closed_root
    );
    open_flattening_parent!(
        open_parent_flattening_a_ref_to_a_closed_anchored_root,
        inlined_ref_to_a_closed_anchored_root
    );

    /// Instances of a parent with `name` flattening a closed object of a string `a` (alone or
    /// in a branch): the parent's key beside the part's, an unknown key beside them, a broken
    /// `a`, and the parent's key alone.
    fn parent_key_beside_closed_instances() -> [serde_json::Value; 4] {
        [
            serde_json::json!({"name": "n", "a": "s"}),
            serde_json::json!({"name": "n", "a": "s", "y": 1}),
            serde_json::json!({"name": "n", "a": 5}),
            serde_json::json!({"name": "n"}),
        ]
    }

    #[test]
    fn a_flattened_any_of_an_anchor_ref_to_a_closed_entry_accepts_only_the_parent_keys_on_every_target()
     {
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            open_parent_flattening_an_any_of_an_anchor_ref_to_a_closed_entry,
            &parent_key_beside_closed_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_any_of_an_anchor_ref_to_a_closed_entry_points_at_a_twin_naming_the_parent_keys()
    {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"anyOf": [
                {"$ref": "#/$defs/ClosedFlattened"},
                {"type": "object", "required": ["z"]}
            ]}],
            "$defs": {
                "Closed": {
                    "$anchor": "C",
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                },
                "ClosedFlattened": {
                    "type": "object",
                    "properties": {"a": {"$ref": "#/$defs/Closed/properties/a"}, "name": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_any_of_an_anchor_ref_to_a_closed_entry,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_any_of_an_anchor_ref_to_a_closed_entry_leaves_no_bad_ref_on_every_target_and_parent()
     {
        let open: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            open_parent_flattening_an_any_of_an_anchor_ref_to_a_closed_entry,
            open_parent_flattening_an_any_of_a_pointer_tail_ref_to_a_closed_schema,
        ];
        let closed: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            closed_parent_flattening_an_any_of_an_anchor_ref_to_a_closed_entry,
            closed_parent_flattening_an_any_of_a_pointer_tail_ref_to_a_closed_schema,
        ];
        let expected: Vec<Vec<PlacedBadRefs>> = [
            JSON_SCHEMA_TARGETS.len(),
            JSON_SCHEMA_TARGETS.len(),
            UNEVALUATED_TARGETS.len(),
            UNEVALUATED_TARGETS.len(),
        ]
        .map(|targets: usize| vec![Ok([Vec::new(), Vec::new()]); targets * PLACEMENTS.len()])
        .to_vec();
        let actual: Vec<Vec<PlacedBadRefs>> = open
            .map(|parent| placed_bad_refs(&JSON_SCHEMA_TARGETS, parent))
            .into_iter()
            .chain(closed.map(|parent| placed_bad_refs(&UNEVALUATED_TARGETS, parent)))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_pointer_tail_ref_to_a_closed_schema_accepts_only_the_parent_keys_on_every_target()
     {
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            open_parent_flattening_an_any_of_a_pointer_tail_ref_to_a_closed_schema,
            &parent_key_beside_closed_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_map_accepts_the_parent_keys_and_types_the_rest() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "k": 1}),
            serde_json::json!({"name": "n", "k": "s"}),
            serde_json::json!({"name": "n"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&[TargetDialect::Draft202012], &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &[TargetDialect::Draft202012],
            open_parent_flattening_a_map_of_integers,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_property_names_accepts_the_parent_keys_beside_its_own() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "b": 1}),
            serde_json::json!({"name": "n"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&[TargetDialect::Draft202012], &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &[TargetDialect::Draft202012],
            open_parent_flattening_property_names_of_a,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_if_then_closure_accepts_the_parent_keys() {
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&[TargetDialect::Draft202012], &[true, false, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &[TargetDialect::Draft202012],
            open_parent_flattening_an_if_then_closed_object,
            &parent_key_beside_closed_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_dynamic_ref_to_a_closed_entry_is_an_unflattenable_reference() {
        let expected: Vec<ReverseCodeGenError> =
            vec![ReverseCodeGenError::UnflattenableReference {
                keyword: "$dynamicRef".to_string(),
                reference: "#C".to_string(),
            }];
        let actual: Vec<ReverseCodeGenError> = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_any_of_a_dynamic_ref_to_a_closed_entry,
        )
        .expect_err("unflattenable");
        assert_eq!(expected, actual);
    }

    /// A `$recursiveRef: "#"` to the standalone's anchored root is written as the `$ref` it acts
    /// as (#362), so under `#[serde(flatten)]` it is flattened exactly as that `$ref` is.
    #[test]
    fn a_flattened_recursive_ref_to_a_closed_root_is_flattened_as_a_ref() {
        let placed = |build: fn(&mut SchemaGenerator) -> JsonSchema| -> Vec<GeneratedSchemaResult> {
            PLACEMENTS
                .map(|placement: Placement| {
                    placed_document(TargetDialect::Draft201909, placement, build)
                })
                .to_vec()
        };
        let expected: Vec<GeneratedSchemaResult> =
            placed(open_parent_flattening_a_ref_to_a_closed_anchored_root);
        let actual: Vec<GeneratedSchemaResult> =
            placed(open_parent_flattening_a_recursive_ref_to_a_closed_root);
        assert_eq!(expected, actual);
    }

    /// The struct `Inner`: `name` and a flattened [`untagged_enum_of_a_named_closed_object`].
    fn named_parent_flattening_the_enum(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.named_subschema(
            "a::Inner",
            "Inner",
            open_parent_flattening_an_untagged_enum_of_a_named_closed_object,
        )
    }

    /// An open object of an optional string `q` and a flattened [`named_parent_flattening_the_enum`].
    fn outer_parent_flattening_a_parent(generator: &mut SchemaGenerator) -> JsonSchema {
        const Q_FIELD: &[derive_support::FieldSpec] = &[optional_string_field("q")];
        const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
            field: "f",
            schema: named_parent_flattening_the_enum,
            keys: derive_support::no_keys,
            optional: false,
        }];
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: Q_FIELD,
                flattens: FLATTENS,
                closed: false,
            },
        )
    }

    #[test]
    fn a_nested_flatten_accepts_the_keys_of_every_enclosing_struct_on_every_target() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"q": "x", "name": "n", "a": "s"}),
            serde_json::json!({"q": "x", "name": "n", "a": "s", "y": 1}),
            serde_json::json!({"q": "x", "a": 5}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            outer_parent_flattening_a_parent,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    /// An open parent with `name` flattening [`untagged_enum_of_a_named_closed_object`] and
    /// holding a user type named `CFlattened` at its field `d`.
    fn parent_flattening_the_enum_beside_a_type_named_like_its_twin(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const FIELDS: &[derive_support::FieldSpec] = &[
            optional_string_field("name"),
            optional_field("d", string_type_named_c_flattened),
        ];
        const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
            field: "f",
            schema: untagged_enum_of_a_named_closed_object,
            keys: derive_support::no_keys,
            optional: false,
        }];
        derive_support::object_schema(
            generator,
            &derive_support::ObjectSpec {
                name: "T",
                fields: FIELDS,
                flattens: FLATTENS,
                closed: false,
            },
        )
    }

    /// A user string type named `CFlattened`.
    fn string_type_named_c_flattened(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.named_subschema("a::CFlattened", "CFlattened", |_| string_schema())
    }

    #[test]
    fn a_user_type_named_like_an_opened_twin_keeps_its_name() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}, "d": {"$ref": "#/$defs/CFlattened"}},
            "allOf": [{"anyOf": [{"$ref": "#/$defs/CFlattened0"}]}],
            "$defs": {
                "C": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                },
                "CFlattened": {"type": "string"},
                "CFlattened0": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "name": true, "d": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            parent_flattening_the_enum_beside_a_type_named_like_its_twin,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_flatten_emits_only_the_twin_of_the_widest_key_set() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"q": {"type": "string"}},
            "allOf": [{
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "allOf": [{"anyOf": [{"$ref": "#/$defs/CFlattened"}]}]
            }],
            "$defs": {
                "C": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "additionalProperties": false
                },
                "CFlattened": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "name": true, "q": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            outer_parent_flattening_a_parent,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    /// An internally tagged (`t`) enum whose one variant `V` has an optional integer `x` and a
    /// flattened [`untagged_enum_of_a_named_closed_object`].
    fn internally_tagged_struct_variant_flattening_the_enum(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "V",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Struct(derive_support::ObjectSpec {
                name: "T",
                fields: X_FIELD,
                flattens: &[derive_support::FlattenSpec {
                    field: "f",
                    schema: untagged_enum_of_a_named_closed_object,
                    keys: derive_support::no_keys,
                    optional: false,
                }],
                closed: false,
            }),
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Internal { tag: "t" },
                variants: VARIANTS,
                closed: false,
                flattened: false,
            },
        )
    }

    #[test]
    fn an_internally_tagged_struct_variant_flatten_emits_only_the_twin_that_accepts_the_tag() {
        let expected: Vec<String> = vec!["C".to_string(), "CFlattened".to_string()];
        let actual: Vec<String> = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            internally_tagged_struct_variant_flattening_the_enum,
        )
        .expect("generated")
        .to_value()["$defs"]
            .as_object()
            .map_or_else(Vec::new, |definitions| {
                definitions.keys().cloned().collect()
            });
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_internally_tagged_struct_variant_flatten_twin_accepts_the_tag_and_the_fields() {
        let expected: serde_json::Value = serde_json::json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "t": true, "x": true},
            "additionalProperties": false
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            internally_tagged_struct_variant_flattening_the_enum,
        )
        .expect("generated")
        .to_value()["$defs"]["CFlattened"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// The `$defs` keys of the twins (named `...Flattened`) in `document`, at any depth, that no
    /// `$ref` in it names by its pointer from the root of its resource.
    fn unreferenced_twins(document: &serde_json::Value) -> Vec<String> {
        let text: String = document.to_string();
        let mut found: Vec<String> = Vec::new();
        let mut stack: Vec<&serde_json::Value> = vec![document];
        while let Some(node) = stack.pop() {
            match node {
                serde_json::Value::Object(object) => {
                    for container in ["$defs", "definitions"] {
                        if let Some(serde_json::Value::Object(entries)) = object.get(container) {
                            found.extend(
                                entries
                                    .keys()
                                    .filter(|name| name.contains("Flattened"))
                                    .filter(|name| {
                                        !text.contains(&format!("#/{container}/{name}\""))
                                    })
                                    .cloned(),
                            );
                        }
                    }
                    stack.extend(object.values());
                }
                serde_json::Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        found
    }

    #[test]
    fn no_flatten_emits_a_twin_nothing_refers_to() {
        let builds: [fn(&mut SchemaGenerator) -> JsonSchema; 6] = [
            outer_parent_flattening_a_parent,
            internally_tagged_struct_variant_flattening_the_enum,
            parent_flattening_the_enum_twice_and_using_its_variant_at_a_field,
            open_parent_flattening_an_untagged_enum_of_a_resource,
            open_parent_flattening_an_untagged_enum_of_an_alias_of_a_resource,
            open_parent_flattening_an_untagged_enum_of_a_resource_flattening_a_closed_object,
        ];
        let expected: Vec<Vec<Vec<String>>> = builds
            .map(|_| vec![Vec::new(); JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()])
            .to_vec();
        let actual: Vec<Vec<Vec<String>>> = builds
            .map(|build| {
                JSON_SCHEMA_TARGETS
                    .iter()
                    .flat_map(|target: &TargetDialect| {
                        PLACEMENTS.map(|placement: Placement| {
                            placed_document(*target, placement, build).map_or_else(
                                |errors| vec![format!("{errors:?}")],
                                |generated| unreferenced_twins(&generated.to_value()),
                            )
                        })
                    })
                    .collect()
            })
            .to_vec();
        assert_eq!(expected, actual);
    }

    /// The `$id` type `RC` (`https://example.com/rc`): a closed object with a string property
    /// `a`.
    fn closed_resource(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.resource_subschema("a::RC", "RC", "https://example.com/rc", |_| JsonSchema {
            id: Some("https://example.com/rc".to_string()),
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::from([("a".to_string(), Schema::from(string_schema()))]),
            additional_properties: Some(Schema::Bool(false)),
            ..JsonSchema::default()
        })
    }

    /// The named type `Alias`, whose body is [`closed_resource`] (a ref to it).
    fn alias_of_a_closed_resource(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.named_subschema("a::Alias", "Alias", closed_resource)
    }

    /// The `$id` type `RS` (`https://example.com/rs`): a closed object with a string property
    /// `a` and a property `next` that refers to `RS` itself.
    fn closed_self_referring_resource(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.resource_subschema(
            "a::RS",
            "RS",
            "https://example.com/rs",
            |generator: &mut SchemaGenerator| JsonSchema {
                id: Some("https://example.com/rs".to_string()),
                type_: Some(JsonType::Object.into()),
                properties: BTreeMap::from([
                    ("a".to_string(), Schema::from(string_schema())),
                    (
                        "next".to_string(),
                        Schema::from(closed_self_referring_resource(generator)),
                    ),
                ]),
                additional_properties: Some(Schema::Bool(false)),
                ..JsonSchema::default()
            },
        )
    }

    /// The `$id` type `RN` (`https://example.com/rn`): an open object of an optional integer `r`
    /// and a flattened [`untagged_enum_of_a_named_closed_object`], so its own `$defs` hold the
    /// closed `C` and a twin of it.
    fn resource_flattening_a_closed_object(generator: &mut SchemaGenerator) -> JsonSchema {
        const R_FIELD: &[derive_support::FieldSpec] = &[optional_field("r", integer_field_schema)];
        const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
            field: "f",
            schema: untagged_enum_of_a_named_closed_object,
            keys: derive_support::no_keys,
            optional: false,
        }];
        generator.resource_subschema(
            "a::RN",
            "RN",
            "https://example.com/rn",
            |generator: &mut SchemaGenerator| JsonSchema {
                id: Some("https://example.com/rn".to_string()),
                ..derive_support::object_schema(
                    generator,
                    &derive_support::ObjectSpec {
                        name: "T",
                        fields: R_FIELD,
                        flattens: FLATTENS,
                        closed: false,
                    },
                )
            },
        )
    }

    /// The `$id` type `RA` (`https://example.com/ra`): a closed object whose string property `a`
    /// declares the anchor `A`.
    fn closed_resource_with_an_anchor(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.resource_subschema("a::RA", "RA", "https://example.com/ra", |_| {
            serde_json::from_value::<JsonSchema>(serde_json::json!({
                "$id": "https://example.com/ra",
                "type": "object",
                "properties": {"a": {"$anchor": "A", "type": "string"}},
                "additionalProperties": false
            }))
            .expect("schema")
        })
    }

    /// An untagged enum, as flattened, whose one variant `V` is a newtype of the type `schema`
    /// builds.
    macro_rules! untagged_enum_of {
        ($name:ident, $schema:path) => {
            fn $name(generator: &mut SchemaGenerator) -> JsonSchema {
                const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
                    name: "V",
                    aliases: &[],
                    doc: &[],
                    shape: derive_support::VariantShape::Newtype {
                        schema: $schema,
                        flattened: $schema,
                    },
                    untagged: false,
                    other: false,
                }];
                derive_support::enum_schema(
                    generator,
                    &derive_support::EnumSpec {
                        tagging: derive_support::Tagging::Untagged {
                            one_of: false,
                            flatten_single_entry: false,
                        },
                        variants: VARIANTS,
                        closed: false,
                        flattened: true,
                    },
                )
            }
        };
    }

    untagged_enum_of!(untagged_enum_of_a_resource, closed_resource);
    untagged_enum_of!(
        untagged_enum_of_an_alias_of_a_resource,
        alias_of_a_closed_resource
    );
    untagged_enum_of!(
        untagged_enum_of_a_self_referring_resource,
        closed_self_referring_resource
    );
    untagged_enum_of!(
        untagged_enum_of_a_resource_flattening_a_closed_object,
        resource_flattening_a_closed_object
    );
    untagged_enum_of!(
        untagged_enum_of_a_resource_with_an_anchor,
        closed_resource_with_an_anchor
    );

    flattening_parents!(
        open_parent_flattening_an_untagged_enum_of_a_resource,
        closed_parent_flattening_an_untagged_enum_of_a_resource,
        untagged_enum_of_a_resource
    );
    flattening_parents!(
        open_parent_flattening_an_untagged_enum_of_an_alias_of_a_resource,
        closed_parent_flattening_an_untagged_enum_of_an_alias_of_a_resource,
        untagged_enum_of_an_alias_of_a_resource
    );
    flattening_parents!(
        open_parent_flattening_an_untagged_enum_of_a_self_referring_resource,
        closed_parent_flattening_an_untagged_enum_of_a_self_referring_resource,
        untagged_enum_of_a_self_referring_resource
    );
    flattening_parents!(
        open_parent_flattening_an_untagged_enum_of_a_resource_flattening_a_closed_object,
        closed_parent_flattening_an_untagged_enum_of_a_resource_flattening_a_closed_object,
        untagged_enum_of_a_resource_flattening_a_closed_object
    );
    open_flattening_parent!(
        open_parent_flattening_an_untagged_enum_of_a_resource_with_an_anchor,
        untagged_enum_of_a_resource_with_an_anchor
    );

    /// Instances of a parent with `name` flattening a closed resource of a string `a` (through
    /// one shape or another): its keys, a wrong `a`, an unknown key, nothing, and the parent's
    /// key beside its own with and without an unknown key.
    fn parent_and_closed_resource_instances() -> [serde_json::Value; 6] {
        [
            serde_json::json!({"a": "s"}),
            serde_json::json!({"a": 5}),
            serde_json::json!({"a": "s", "y": true}),
            serde_json::json!({}),
            serde_json::json!({"name": "n", "a": "s"}),
            serde_json::json!({"name": "n", "a": "s", "y": 1}),
        ]
    }

    const PARENT_AND_CLOSED_RESOURCE_VERDICTS: [bool; 6] = [true, false, false, true, true, false];

    #[test]
    fn a_flattened_closed_resource_accepts_only_the_parent_keys_on_every_target() {
        let instances: [serde_json::Value; 6] = parent_and_closed_resource_instances();
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            open_parent_flattening_an_untagged_enum_of_a_resource,
            open_parent_flattening_an_untagged_enum_of_an_alias_of_a_resource,
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = parents
            .map(|_| {
                expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &PARENT_AND_CLOSED_RESOURCE_VERDICTS)
            })
            .to_vec();
        let actual: Vec<Vec<PlacedVerdicts>> = parents
            .map(|parent| placed_verdicts(&JSON_SCHEMA_TARGETS, parent, &instances))
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_closed_parent_flattening_a_closed_resource_accepts_only_the_parent_keys() {
        let instances: [serde_json::Value; 6] = parent_and_closed_resource_instances();
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            closed_parent_flattening_an_untagged_enum_of_a_resource,
            closed_parent_flattening_an_untagged_enum_of_an_alias_of_a_resource,
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = parents
            .map(|_| {
                expected_placed_verdicts(&UNEVALUATED_TARGETS, &PARENT_AND_CLOSED_RESOURCE_VERDICTS)
            })
            .to_vec();
        let actual: Vec<Vec<PlacedVerdicts>> = parents
            .map(|parent| placed_verdicts(&UNEVALUATED_TARGETS, parent, &instances))
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_self_referring_resource_keeps_its_ref_to_the_closed_resource() {
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"name": "n", "a": "s", "next": {"a": "t"}}),
            serde_json::json!({"name": "n", "a": "s", "next": {"a": "t", "next": {}}}),
            serde_json::json!({"name": "n", "a": "s", "next": {"a": "t", "name": "x"}}),
            serde_json::json!({"name": "n", "a": "s", "next": {"a": 5}}),
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = vec![
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, true, false, false]),
            expected_placed_verdicts(&UNEVALUATED_TARGETS, &[true, true, false, false]),
        ];
        let actual: Vec<Vec<PlacedVerdicts>> = vec![
            placed_verdicts(
                &JSON_SCHEMA_TARGETS,
                open_parent_flattening_an_untagged_enum_of_a_self_referring_resource,
                &instances,
            ),
            placed_verdicts(
                &UNEVALUATED_TARGETS,
                closed_parent_flattening_an_untagged_enum_of_a_self_referring_resource,
                &instances,
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_resource_that_flattens_a_closed_object_accepts_every_enclosing_key() {
        let instances: [serde_json::Value; 5] = [
            serde_json::json!({"name": "n", "r": 1, "a": "s"}),
            serde_json::json!({"name": "n", "r": 1, "a": "s", "y": 1}),
            serde_json::json!({"r": "x"}),
            serde_json::json!({"name": "n", "a": 5}),
            serde_json::json!({}),
        ];
        let expected: Vec<Vec<PlacedVerdicts>> = vec![
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, false, false, true]),
            expected_placed_verdicts(&UNEVALUATED_TARGETS, &[true, false, false, false, true]),
        ];
        let actual: Vec<Vec<PlacedVerdicts>> = vec![
            placed_verdicts(
                &JSON_SCHEMA_TARGETS,
                open_parent_flattening_an_untagged_enum_of_a_resource_flattening_a_closed_object,
                &instances,
            ),
            placed_verdicts(
                &UNEVALUATED_TARGETS,
                closed_parent_flattening_an_untagged_enum_of_a_resource_flattening_a_closed_object,
                &instances,
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_resource_twin_writes_no_bad_ref() {
        let parents: [fn(&mut SchemaGenerator) -> JsonSchema; 4] = [
            open_parent_flattening_an_untagged_enum_of_a_resource,
            open_parent_flattening_an_untagged_enum_of_an_alias_of_a_resource,
            open_parent_flattening_an_untagged_enum_of_a_self_referring_resource,
            open_parent_flattening_an_untagged_enum_of_a_resource_flattening_a_closed_object,
        ];
        let expected: Vec<Vec<PlacedBadRefs>> = parents
            .map(|_| {
                vec![Ok([Vec::new(), Vec::new()]); JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()]
            })
            .to_vec();
        let actual: Vec<Vec<PlacedBadRefs>> = parents
            .map(|parent| placed_bad_refs(&JSON_SCHEMA_TARGETS, parent))
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_closed_resource_points_at_a_twin_of_its_body() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"anyOf": [{"$ref": "#/$defs/RCFlattened"}]}],
            "$defs": {
                "RCFlattened": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "name": true},
                    "additionalProperties": false
                }
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_untagged_enum_of_a_resource,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_closed_resource_with_an_anchor_is_unflattenable() {
        let expected: GeneratedSchemaResult =
            Err(vec![ReverseCodeGenError::UnflattenableReference {
                keyword: "$ref".to_string(),
                reference: "https://example.com/ra".to_string(),
            }]);
        let actual: GeneratedSchemaResult = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_an_untagged_enum_of_a_resource_with_an_anchor,
        );
        assert_eq!(expected, actual);
    }

    /// An open internally tagged (`t`) enum whose one variant `V` is a newtype of
    /// [`inlined_any_of_a_ref_to_a_closed_entry`].
    fn internally_tagged_newtype_of_an_any_of_a_ref_to_a_closed_entry(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "V",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Newtype {
                schema: inlined_any_of_a_ref_to_a_closed_entry,
                flattened: inlined_any_of_a_ref_to_a_closed_entry,
            },
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Internal { tag: "t" },
                variants: VARIANTS,
                closed: false,
                flattened: false,
            },
        )
    }

    #[test]
    fn an_internally_tagged_newtype_of_an_any_of_a_ref_to_a_closed_entry_accepts_only_the_tag_on_every_target()
     {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"t": "V", "a": "s"}),
            serde_json::json!({"t": "V", "a": "s", "y": 1}),
            serde_json::json!({"t": "V", "z": 1}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            internally_tagged_newtype_of_an_any_of_a_ref_to_a_closed_entry,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    // --- refs the generator wrote pass through inline_subschema unchanged ---

    #[test]
    fn inline_subschema_keeps_a_ref_to_a_named_type() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"items": {"$ref": "#/$defs/N"}}},
            "$defs": {"N": {"type": "string"}}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let named: JsonSchema = generator.named_subschema("a::N", "N", |_| string_schema());
        let inlined: JsonSchema = inline_json(
            &mut generator,
            serde_json::json!({"items": serde_json::to_value(&named).expect("json")}),
        );
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_ref_to_a_resource() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"items": {"$ref": "#/$defs/R"}}},
            "$defs": {"R": {"$id": "https://example.com/r", "type": "string"}}
        });
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let resource: JsonSchema =
            generator.resource_subschema("a::R", "R", "https://example.com/r", |_| {
                with_id("https://example.com/r", string_schema())
            });
        let inlined: JsonSchema = inline_json(
            &mut generator,
            serde_json::json!({"items": serde_json::to_value(&resource).expect("json")}),
        );
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    /// The resource `R` (`https://example.com/r`): `name` a string and `children` an array of
    /// `R`, written through `inline_subschema` with the generator's ref from `R` to itself.
    fn resource_with_inlined_children(generator: &mut SchemaGenerator) -> JsonSchema {
        let itself: JsonSchema =
            generator.resource_subschema("a::R", "R", "https://example.com/r", |_| {
                unreachable!("R is being built")
            });
        let children: JsonSchema = inline_json(
            generator,
            serde_json::json!({
                "type": "array",
                "items": serde_json::to_value(&itself).expect("json")
            }),
        );
        with_id(
            "https://example.com/r",
            object_schema(&[("name", string_schema()), ("children", children)]),
        )
    }

    /// A document whose root property `n` is [`resource_with_inlined_children`], for `target`.
    fn document_with_a_resource_with_inlined_children(
        target: TargetDialect,
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(target));
        let reference: JsonSchema = generator.resource_subschema(
            "a::R",
            "R",
            "https://example.com/r",
            resource_with_inlined_children,
        );
        generator.into_root_schema(object_schema(&[("n", reference)]))
    }

    #[test]
    fn inline_subschema_keeps_the_ref_from_a_resource_to_itself() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"n": {"$ref": "#/$defs/R"}},
            "$defs": {"R": {
                "$id": "https://example.com/r",
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "children": {"type": "array", "items": {"$ref": "#"}}
                }
            }}
        });
        let actual: serde_json::Value =
            document_with_a_resource_with_inlined_children(TargetDialect::Draft202012)
                .expect("generated")
                .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_the_ref_from_a_resource_to_itself_valid_on_every_target() {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"n": {"name": "x", "children": [{"name": "y", "children": []}]}}),
            serde_json::json!({"n": {"children": [{"name": 5}]}}),
        ];
        let verdicts: Vec<bool> = vec![true, false];
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![verdicts.clone(), verdicts]; JSON_SCHEMA_TARGETS.len()];
        let actual: Vec<Vec<Vec<bool>>> = JSON_SCHEMA_TARGETS
            .iter()
            .map(|target: &TargetDialect| {
                model_and_document_verdicts(
                    &document_with_a_resource_with_inlined_children(*target).expect("generated"),
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_the_ref_from_the_root_resource_to_itself() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/r",
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "children": {"type": "array", "items": {"$ref": "#"}}
            }
        });
        let actual: serde_json::Value = SchemaGenerator::default()
            .into_resource_root_schema(
                "a::R",
                "R",
                "https://example.com/r",
                resource_with_inlined_children,
            )
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    // --- on draft 4-7 an `$id` beside `$ref` is ignored, so inlining drops it: that schema
    // starts no resource and its `$ref` resolves where it did. On 2019-09 and 2020-12 the `$id`
    // starts a resource and the schema is embedded whole ---

    /// A standalone schema whose property `x` is a `$ref` to its definition `B` (a string) with
    /// the `$id` `id` beside it.
    fn id_beside_ref(id: &str) -> serde_json::Value {
        serde_json::json!({
            "definitions": {"B": {"type": "string"}},
            "properties": {"x": {"$id": id, "$ref": "#/definitions/B"}}
        })
    }

    /// The `id_beside_ref(id)` standalone schema inlined as property `s`, on `target`.
    fn inlined_id_beside_ref(target: TargetDialect, id: &str) -> GeneratedSchema {
        generated_with_inlined(
            settings_for(target),
            id_beside_ref(id),
            serde_json::json!({}),
        )
    }

    /// The document `id_beside_ref` inlines to on a draft 4-7 `target` (`$schema` `uri`): `x`
    /// is a plain `$ref` to the hoisted `B`.
    fn id_beside_ref_dropped(uri: &str) -> serde_json::Value {
        serde_json::json!({
            "$schema": uri,
            "type": "object",
            "properties": {"s": {"properties": {"x": {"$ref": "#/definitions/B"}}}},
            "definitions": {"B": {"type": "string"}}
        })
    }

    const DRAFT_04_URI: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT_06_URI: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT_07_URI: &str = "http://json-schema.org/draft-07/schema#";

    #[test]
    fn an_absolute_id_beside_a_ref_is_dropped_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_07_URI);
        let actual: serde_json::Value =
            inlined_id_beside_ref(TargetDialect::Draft07, "https://example.com/x.json").to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_absolute_id_beside_a_ref_is_dropped_from_the_model_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"properties": {"x": {"$ref": "#/$defs/B"}}}},
            "$defs": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = serde_json::to_value(
            inlined_id_beside_ref(TargetDialect::Draft07, "https://example.com/x.json").schema(),
        )
        .expect("json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_relative_id_beside_a_ref_is_dropped_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_07_URI);
        let actual: serde_json::Value =
            inlined_id_beside_ref(TargetDialect::Draft07, "x.json").to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_only_id_beside_a_ref_is_dropped_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_07_URI);
        let actual: serde_json::Value =
            inlined_id_beside_ref(TargetDialect::Draft07, "#a").to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_with_a_fragment_beside_a_ref_is_dropped_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_07_URI);
        let actual: serde_json::Value =
            inlined_id_beside_ref(TargetDialect::Draft07, "x.json#a").to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_is_dropped_on_draft_06() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_06_URI);
        let actual: serde_json::Value =
            inlined_id_beside_ref(TargetDialect::Draft06, "https://example.com/x.json").to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_id_beside_a_ref_is_dropped_on_draft_04() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_04_URI);
        let standalone: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_04_URI,
            "definitions": {"B": {"type": "string"}},
            "properties": {"x": {"id": "https://example.com/x.json", "$ref": "#/definitions/B"}}
        });
        let parsed: Schema = Schema::try_from(standalone.to_string().as_str()).expect("a schema");
        let Some(parsed) = parsed.as_object() else {
            unreachable!("an object schema");
        };
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft04));
        let inlined: JsonSchema = generator.inline_subschema(parsed.clone());
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_is_dropped_on_draft_07_with_inline_subschemas() {
        let expected: serde_json::Value = id_beside_ref_dropped(DRAFT_07_URI);
        let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
            inline_subschemas: true,
            ..settings_for(TargetDialect::Draft07)
        };
        let actual: serde_json::Value = generated_with_inlined(
            settings,
            id_beside_ref("https://example.com/x.json"),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_at_the_standalone_root_is_dropped_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"$ref": "#/definitions/B"}},
            "definitions": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "$id": "https://example.com/x.json",
                "$ref": "#/definitions/B",
                "definitions": {"B": {"type": "string"}}
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_to_the_document_root_beside_an_id_points_at_the_inlined_body_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"$ref": "#/definitions/Inlined"}},
            "definitions": {"Inlined": {"properties": {
                "x": {"$ref": "#/definitions/Inlined"},
                "y": {"type": "string"}
            }}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({"properties": {
                "x": {"$id": "https://example.com/x.json", "$ref": "#"},
                "y": {"type": "string"}
            }}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// A standalone schema whose entry `R` is a resource with its own `B` (an integer) and whose
    /// property `x` is a `$ref` to `R` with an `$id` beside it.
    fn id_beside_ref_to_a_resource() -> serde_json::Value {
        serde_json::json!({
            "definitions": {"R": {
                "$id": "https://example.com/r.json",
                "definitions": {"B": {"type": "integer"}},
                "properties": {"b": {"$ref": "#/definitions/B"}}
            }},
            "properties": {"x": {"$id": "https://example.com/x.json", "$ref": "https://example.com/r.json"}}
        })
    }

    #[test]
    fn an_id_beside_a_ref_to_a_nested_resource_is_dropped_and_the_resource_kept_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"properties": {"x": {"$ref": "https://example.com/r.json"}}}},
            "definitions": {"R": {
                "$id": "https://example.com/r.json",
                "definitions": {"B": {"type": "integer"}},
                "properties": {"b": {"$ref": "#/definitions/B"}}
            }}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            id_beside_ref_to_a_resource(),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_definition_is_dropped_and_a_ref_to_that_id_dangles_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"properties": {
                "x": {"$ref": "#/definitions/X"},
                "y": {"$ref": "https://example.com/x.json"}
            }}},
            "definitions": {"B": {"type": "string"}, "X": {"$ref": "#/definitions/B"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "definitions": {
                    "B": {"type": "string"},
                    "X": {"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}
                },
                "properties": {
                    "x": {"$ref": "#/definitions/X"},
                    "y": {"$ref": "https://example.com/x.json"}
                }
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_raw_subschema_is_dropped_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"items": [{"$ref": "#/definitions/B"}]}},
            "definitions": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "prefixItems": [{"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}]
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_raw_items_array_is_dropped_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"items": [{"items": [{"$ref": "#/definitions/B"}]}]}},
            "definitions": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "prefixItems": [{"items": [{"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}]}]
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_raw_items_array_is_kept_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"prefixItems": [{"items": [
                {"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}
            ]}]}},
            "$defs": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "prefixItems": [{"items": [{"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}]}]
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_keyword_only_the_target_defines_is_dropped_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"dependencies": {"a": {"$ref": "#/definitions/B"}}}},
            "definitions": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "definitions": {"B": {"type": "string"}},
                "dependencies": {"a": {"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}}
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// A standalone schema whose property `x` is a `$ref` to `#/definitions/B` beside an `$id`
    /// and its own `B` (an integer); the standalone schema's `B` is a string.
    fn id_beside_ref_with_own_definitions() -> serde_json::Value {
        serde_json::json!({
            "definitions": {"B": {"type": "string"}},
            "properties": {"x": {
                "$id": "https://example.com/x.json",
                "$ref": "#/definitions/B",
                "definitions": {"B": {"type": "integer"}}
            }}
        })
    }

    #[test]
    fn a_ref_beside_an_id_resolves_against_the_outer_base_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "properties": {"s": {"properties": {"x": {
                "allOf": [{"$ref": "#/definitions/B"}],
                "definitions": {"B": {"type": "integer"}}
            }}}},
            "definitions": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            id_beside_ref_with_own_definitions(),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// The document `id_beside_ref_with_own_definitions` inlines to on 2019-09 or 2020-12
    /// (`$schema` `uri`, outer definitions under `defs`): `x` is a resource, embedded whole.
    fn id_beside_ref_kept_as_resource(uri: &str, defs: &str) -> serde_json::Value {
        let mut expected: serde_json::Value = serde_json::json!({
            "$schema": uri,
            "type": "object",
            "properties": {"s": {"$ref": format!("#/{defs}/Inlined")}}
        });
        expected[defs] = serde_json::json!({
            "B": {"type": "string"},
            "Inlined": {"properties": {"x": {
                "$id": "https://example.com/x.json",
                "$ref": "#/definitions/B",
                "definitions": {"B": {"type": "integer"}}
            }}}
        });
        expected
    }

    #[test]
    fn an_id_beside_a_ref_starts_a_resource_on_2020_12() {
        let expected: serde_json::Value =
            id_beside_ref_kept_as_resource("https://json-schema.org/draft/2020-12/schema", "$defs");
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            id_beside_ref_with_own_definitions(),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_starts_a_resource_on_2019_09() {
        let expected: serde_json::Value =
            id_beside_ref_kept_as_resource("https://json-schema.org/draft/2019-09/schema", "$defs");
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft201909),
            id_beside_ref_with_own_definitions(),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// `id_beside_ref_with_own_definitions` with the `$schema` `uri`, outer definitions under
    /// `defs`.
    fn id_beside_ref_with_own_definitions_in(uri: &str, defs: &str) -> serde_json::Value {
        let mut standalone: serde_json::Value = serde_json::json!({
            "$schema": uri,
            "properties": {"x": {
                "$id": "https://example.com/x.json",
                "$ref": format!("#/{defs}/B"),
                defs: {"B": {"type": "integer"}}
            }}
        });
        standalone[defs] = serde_json::json!({"B": {"type": "string"}});
        standalone
    }

    /// The `id_beside_ref_with_own_definitions_in` standalone of 2020-12 inlined on `target`.
    fn inlined_2020_12_id_beside_ref(target: TargetDialect) -> serde_json::Value {
        generated_with_inlined(
            settings_for(target),
            id_beside_ref_with_own_definitions_in(
                "https://json-schema.org/draft/2020-12/schema",
                "$defs",
            ),
            serde_json::json!({}),
        )
        .to_value()
    }

    /// The document a 2020-12 standalone `id_beside_ref_with_own_definitions_in` inlines to on
    /// a draft 4-7 target (`$schema` `uri`, `$id` keyword `id_keyword`): `x` is a resource
    /// embedded whole, and its wrapped `$ref` resolves against its `$id`, so it still names its
    /// own integer `B`.
    fn id_beside_ref_kept_from_2020_12(uri: &str, id_keyword: &str) -> serde_json::Value {
        let mut expected: serde_json::Value = serde_json::json!({
            "$schema": uri,
            "type": "object",
            "properties": {"s": {"$ref": "#/definitions/Inlined"}},
            "definitions": {
                "B": {"type": "string"},
                "Inlined": {"properties": {"x": {
                    "allOf": [{"$ref": "#/definitions/B"}],
                    "definitions": {"B": {"type": "integer"}}
                }}}
            }
        });
        expected["definitions"]["Inlined"]["properties"]["x"][id_keyword] =
            serde_json::json!("https://example.com/x.json");
        expected
    }

    #[test]
    fn an_id_beside_a_ref_in_a_2020_12_standalone_is_kept_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_kept_from_2020_12(DRAFT_07_URI, "$id");
        let actual: serde_json::Value = inlined_2020_12_id_beside_ref(TargetDialect::Draft07);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_2020_12_standalone_is_kept_on_draft_04() {
        let expected: serde_json::Value = id_beside_ref_kept_from_2020_12(DRAFT_04_URI, "id");
        let actual: serde_json::Value = inlined_2020_12_id_beside_ref(TargetDialect::Draft04);
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_draft_07_standalone_is_dropped_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "properties": {"s": {"properties": {"x": {
                "$ref": "#/$defs/B",
                "definitions": {"B": {"type": "integer"}}
            }}}},
            "$defs": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft201909),
            id_beside_ref_with_own_definitions_in(DRAFT_07_URI, "definitions"),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_draft_07_standalone_is_dropped_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"properties": {"x": {
                "$ref": "#/$defs/B",
                "definitions": {"B": {"type": "integer"}}
            }}}},
            "$defs": {"B": {"type": "string"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            id_beside_ref_with_own_definitions_in(DRAFT_07_URI, "definitions"),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_under_an_unknown_schema_is_kept_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_kept_from_2020_12(DRAFT_07_URI, "$id");
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            id_beside_ref_with_own_definitions_in("https://example.com/my-meta", "definitions"),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_under_a_nested_draft_07_schema_is_dropped_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$id": "https://example.com/r.json",
                "$schema": DRAFT_07_URI,
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            serde_json::json!({"properties": {"r": {
                "$id": "https://example.com/r.json",
                "$schema": DRAFT_07_URI,
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}}
            }}}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// The draft-07 standalone `id_beside_ref_with_own_definitions_in` (`$schema` `uri`)
    /// inlined on 2020-12.
    fn inlined_draft_07_id_beside_ref_on_2020_12(uri: &str) -> serde_json::Value {
        generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            id_beside_ref_with_own_definitions_in(uri, "definitions"),
            serde_json::json!({}),
        )
        .to_value()
    }

    #[test]
    fn an_id_beside_a_ref_in_a_draft_07_standalone_without_empty_fragment_is_dropped_on_2020_12() {
        let expected: serde_json::Value = inlined_draft_07_id_beside_ref_on_2020_12(DRAFT_07_URI);
        let actual: serde_json::Value =
            inlined_draft_07_id_beside_ref_on_2020_12("http://json-schema.org/draft-07/schema");
        assert_eq!(expected, actual);
    }

    /// `https` is not the draft-07 meta-schema's scheme: the dialect is unknown, so the `$id` is
    /// kept, as under any unknown `$schema`.
    #[test]
    fn an_id_beside_a_ref_under_an_https_draft_07_schema_is_kept_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_kept_from_2020_12(DRAFT_07_URI, "$id");
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            id_beside_ref_with_own_definitions_in(
                "https://json-schema.org/draft-07/schema#",
                "definitions",
            ),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_id_beside_a_ref_in_a_2020_12_standalone_with_empty_fragment_is_kept_on_draft_07() {
        let expected: serde_json::Value = id_beside_ref_kept_from_2020_12(DRAFT_07_URI, "$id");
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            id_beside_ref_with_own_definitions_in(
                "https://json-schema.org/draft/2020-12/schema#",
                "$defs",
            ),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// A nested resource's `$schema` is read without its empty fragment and written back as the
    /// input spells it.
    #[test]
    fn an_id_beside_a_ref_under_a_nested_draft_07_schema_without_empty_fragment_is_dropped_on_2020_12()
     {
        let uri: &str = "http://json-schema.org/draft-07/schema";
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"r": {
                "$id": "https://example.com/r.json",
                "$schema": uri,
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$ref": "#/definitions/B"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            serde_json::json!({"properties": {"r": {
                "$id": "https://example.com/r.json",
                "$schema": uri,
                "definitions": {"B": {"type": "string"}},
                "properties": {"x": {"$id": "https://example.com/x.json", "$ref": "#/definitions/B"}}
            }}}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// The fragment refs that dangle in the model or the document when each `id_beside_ref`
    /// variant, and the nested-resource one, is inlined on `target` with and without
    /// `inline_subschemas`.
    fn dangling_refs_with_ids_beside_refs(target: TargetDialect) -> Vec<String> {
        let ids: [&str; 4] = ["https://example.com/x.json", "x.json", "#a", "x.json#a"];
        let standalones: Vec<serde_json::Value> = ids
            .iter()
            .map(|id: &&str| id_beside_ref(id))
            .chain([
                id_beside_ref_to_a_resource(),
                id_beside_ref_with_own_definitions(),
                id_beside_ref_with_own_definitions_in(
                    "https://json-schema.org/draft/2020-12/schema",
                    "$defs",
                ),
                id_beside_ref_with_own_definitions_in(DRAFT_07_URI, "definitions"),
            ])
            .collect();
        let mut dangling: Vec<String> = Vec::new();
        for inline_subschemas in [false, true] {
            for standalone in &standalones {
                let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                    inline_subschemas,
                    ..settings_for(target)
                };
                let generated: GeneratedSchema =
                    generated_with_inlined(settings, standalone.clone(), serde_json::json!({}));
                let model: serde_json::Value =
                    serde_json::to_value(generated.schema()).expect("json");
                dangling.extend(dangling_refs(&model));
                dangling.extend(dangling_refs(&generated.to_value()));
            }
        }
        dangling
    }

    #[test]
    fn no_ref_dangles_with_ids_beside_refs_on_draft_04() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = dangling_refs_with_ids_beside_refs(TargetDialect::Draft04);
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_ref_dangles_with_ids_beside_refs_on_draft_06() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = dangling_refs_with_ids_beside_refs(TargetDialect::Draft06);
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_ref_dangles_with_ids_beside_refs_on_draft_07() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = dangling_refs_with_ids_beside_refs(TargetDialect::Draft07);
        assert_eq!(expected, actual);
    }

    // --- anchors in inlined schemas: a reused schema declares each anchor once ---

    /// Every target a generated document can be written in.
    const ALL_TARGETS: [TargetDialect; 6] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi31,
    ];

    /// The root `root` (an object) with each of `standalones` inlined, in order, as its
    /// properties `p0`, `p1`, ...
    fn generated_with_each_inlined(
        settings: ReverseCodeGenSettings,
        standalones: &[serde_json::Value],
        root: serde_json::Value,
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
        let mut body: JsonSchema = serde_json::from_value(root).expect("a schema");
        body.type_ = Some(JsonType::Object.into());
        for (index, standalone) in standalones.iter().enumerate() {
            let inlined: JsonSchema = generator
                .inline_subschema(serde_json::from_value(standalone.clone()).expect("a schema"));
            body.properties
                .insert(format!("p{index}"), Schema::from(inlined));
        }
        generator.into_root_schema(body)
    }

    /// [`generated_with_each_inlined`] on every target, with `inline_subschemas` off and on.
    fn generated_on_every_target(
        standalones: &[serde_json::Value],
        root: &serde_json::Value,
    ) -> Vec<(String, GeneratedSchemaResult)> {
        let mut generated: Vec<(String, GeneratedSchemaResult)> = Vec::new();
        for inline_subschemas in [false, true] {
            for target in ALL_TARGETS {
                let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                    inline_subschemas,
                    ..settings_for(target)
                };
                generated.push((
                    format!("{target} inline_subschemas={inline_subschemas}"),
                    generated_with_each_inlined(settings, standalones, root.clone()),
                ));
            }
        }
        generated
    }

    /// Why the registry rejects `document`, if it does.
    fn registry_rejection(document: &serde_json::Value) -> Option<String> {
        let schema: Schema = match Schema::try_from(document) {
            Ok(schema) => schema,
            Err(errors) => return Some(format!("{errors:?}")),
        };
        crate::json_schema::Registry::new(&schema)
            .err()
            .map(|errors| format!("{:?}", errors.into_vec()))
    }

    /// What fails for `standalones` inlined into `root` on every target, with
    /// `inline_subschemas` off and on: a generation error, a document (`to_value()`) or 2020-12
    /// model (`schema()`) the registry rejects, or a fragment `$ref` of the document that
    /// dangles.
    fn failures_on_every_target(
        standalones: &[serde_json::Value],
        root: &serde_json::Value,
    ) -> Vec<String> {
        let mut failures: Vec<String> = Vec::new();
        for (case, result) in generated_on_every_target(standalones, root) {
            let generated: GeneratedSchema = match result {
                Ok(generated) => generated,
                Err(errors) => {
                    failures.push(format!("{case}: {errors:?}"));
                    continue;
                }
            };
            let document: serde_json::Value = generated.to_value();
            let model: serde_json::Value = serde_json::to_value(generated.schema()).expect("json");
            for (output, value) in [("document", &document), ("model", &model)] {
                if let Some(rejection) = registry_rejection(value) {
                    failures.push(format!("{case} {output}: {rejection}"));
                }
            }
            for reference in dangling_refs(&document) {
                failures.push(format!("{case} document: `{reference}` dangles"));
            }
        }
        failures
    }

    /// Whether each target, with `inline_subschemas` off and on, reports a
    /// [`ReverseCodeGenError::DuplicateAnchor`] for `standalones`.
    fn duplicate_anchor_on_every_target(standalones: &[serde_json::Value]) -> Vec<bool> {
        generated_on_every_target(standalones, &serde_json::json!({}))
            .into_iter()
            .map(|(_, result)| {
                result.is_err_and(|errors: Vec<ReverseCodeGenError>| {
                    errors.iter().all(|error: &ReverseCodeGenError| {
                        matches!(error, ReverseCodeGenError::DuplicateAnchor { .. })
                    })
                })
            })
            .collect()
    }

    fn nested_fragment_id() -> serde_json::Value {
        serde_json::json!({"properties": {"x": {"$id": "#x"}}})
    }

    fn nested_fragment_id_of_type(type_: &str) -> serde_json::Value {
        serde_json::json!({"properties": {"x": {"$id": "#x", "type": type_}}})
    }

    fn hoisted_fragment_id(name: &str, type_: &str) -> serde_json::Value {
        serde_json::json!({
            "definitions": {name: {"$id": "#a", "type": type_}},
            "properties": {"y": {"$ref": format!("#/definitions/{name}")}}
        })
    }

    fn fragment_id_in_nested_definitions() -> serde_json::Value {
        serde_json::json!({
            "definitions": {"O": {
                "definitions": {"I": {"$id": "#i", "type": "string"}},
                "properties": {"q": {"$ref": "#/definitions/O/definitions/I"}}
            }},
            "properties": {"y": {"$ref": "#/definitions/O"}}
        })
    }

    #[test]
    fn a_nested_fragment_id_inlined_twice_is_one_shared_definition_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "definitions": {"Inlined": {"properties": {"x": {"$id": "#x"}}}},
            "properties": {
                "p0": {"$ref": "#/definitions/Inlined"},
                "p1": {"$ref": "#/definitions/Inlined"}
            }
        });
        let actual: serde_json::Value = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[nested_fragment_id(), nested_fragment_id()],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_fragment_id_inlined_twice_is_one_shared_definition_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"properties": {"x": {"$anchor": "x"}}}},
            "properties": {
                "p0": {"$ref": "#/$defs/Inlined"},
                "p1": {"$ref": "#/$defs/Inlined"}
            }
        });
        let actual: serde_json::Value = generated_with_each_inlined(
            ReverseCodeGenSettings::default(),
            &[nested_fragment_id(), nested_fragment_id()],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_fragment_id_inlined_twice_is_accepted_on_every_target() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = failures_on_every_target(
            &[nested_fragment_id(), nested_fragment_id()],
            &serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_fragment_id_with_a_resource_inlined_twice_is_accepted_on_every_target() {
        let standalone: serde_json::Value =
            serde_json::json!({"properties": {"x": {"$id": "https://example.com/x.json#a"}}});
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> =
            failures_on_every_target(&[standalone.clone(), standalone], &serde_json::json!({}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_resource_inlined_twice_is_accepted_on_every_target() {
        let standalone: serde_json::Value = serde_json::json!({"properties": {"r": {
            "$id": "https://example.com/r.json",
            "properties": {"x": {"$id": "#a"}}
        }}});
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> =
            failures_on_every_target(&[standalone.clone(), standalone], &serde_json::json!({}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_in_nested_definitions_inlined_twice_is_accepted_on_every_target() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = failures_on_every_target(
            &[
                fragment_id_in_nested_definitions(),
                fragment_id_in_nested_definitions(),
            ],
            &serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_in_nested_definitions_inlined_twice_is_one_definition_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "definitions": {
                "I": {"$id": "#i", "type": "string"},
                "O": {"properties": {"q": {"$ref": "#/definitions/I"}}}
            },
            "properties": {
                "p0": {"properties": {"y": {"$ref": "#/definitions/O"}}},
                "p1": {"properties": {"y": {"$ref": "#/definitions/O"}}}
            }
        });
        let actual: serde_json::Value = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[
                fragment_id_in_nested_definitions(),
                fragment_id_in_nested_definitions(),
            ],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn equal_hoisted_definitions_with_one_fragment_id_under_two_names_merge_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "definitions": {"A": {"$id": "#a", "type": "string"}},
            "properties": {
                "p0": {"properties": {"y": {"$ref": "#/definitions/A"}}},
                "p1": {"properties": {"y": {"$ref": "#/definitions/A"}}}
            }
        });
        let actual: serde_json::Value = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[
                hoisted_fragment_id("A", "string"),
                hoisted_fragment_id("B", "string"),
            ],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn equal_hoisted_definitions_with_one_fragment_id_under_two_names_are_accepted_on_every_target()
    {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = failures_on_every_target(
            &[
                hoisted_fragment_id("A", "string"),
                hoisted_fragment_id("B", "string"),
            ],
            &serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchored_body_equal_to_a_hoisted_entry_merges_with_it_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "$defs": {"Inlined": {"$anchor": "a", "type": "string"}},
            "properties": {
                "p0": {"$ref": "#/$defs/Inlined"},
                "p1": {"properties": {"y": {"$ref": "#/$defs/Inlined"}}}
            }
        });
        let actual: serde_json::Value = generated_with_each_inlined(
            ReverseCodeGenSettings::default(),
            &[
                serde_json::json!({"$id": "#a", "type": "string"}),
                hoisted_fragment_id("B", "string"),
            ],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchored_body_equal_to_a_hoisted_entry_is_accepted_on_every_target() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = failures_on_every_target(
            &[
                serde_json::json!({"$id": "#a", "type": "string"}),
                hoisted_fragment_id("B", "string"),
            ],
            &serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    /// `dangling_refs` counts a ref to an anchor as dangling, and the draft 4-7 model keeps a
    /// fragment `$id` that 2020-12 reads as no anchor, so only the registry's verdict on each
    /// document is checked.
    #[test]
    fn a_ref_by_name_to_a_reused_nested_anchor_resolves_on_every_target() {
        let standalone: serde_json::Value = serde_json::json!({"properties": {
            "x": {"$id": "#x", "type": "string"},
            "y": {"$ref": "#x"}
        }});
        let expected: Vec<(String, Option<String>)> = Vec::new();
        let actual: Vec<(String, Option<String>)> = generated_on_every_target(
            &[standalone.clone(), standalone],
            &serde_json::json!({"properties": {"r": {"$ref": "#x"}}}),
        )
        .into_iter()
        .map(|(case, result)| match result {
            Ok(generated) => (case, registry_rejection(&generated.to_value())),
            Err(errors) => (case, Some(format!("{errors:?}"))),
        })
        .filter(|(_, rejection)| rejection.is_some())
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_anchor_name_in_different_resources_is_accepted_on_every_target() {
        let standalone: serde_json::Value = serde_json::json!({"properties": {
            "p": {"$id": "https://example.com/p.json", "properties": {"x": {"$id": "#a"}}},
            "q": {"$id": "https://example.com/q.json", "properties": {"x": {"$id": "#a"}}}
        }});
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = failures_on_every_target(
            &[standalone],
            &serde_json::json!({"properties": {"x": {"$id": "#a"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_schemas_with_different_nested_fragment_ids_are_accepted_on_every_target() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = failures_on_every_target(
            &[
                serde_json::json!({"properties": {"x": {"$id": "#x", "type": "string"}}}),
                serde_json::json!({"properties": {"x": {"$id": "#y", "type": "integer"}}}),
            ],
            &serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_schemas_with_one_nested_fragment_id_are_a_duplicate_anchor_on_draft_07() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/Inlined0/properties/x".to_string(),
            second: "#/definitions/Inlined1/properties/x".to_string(),
            anchor: "x".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[
                nested_fragment_id_of_type("string"),
                nested_fragment_id_of_type("integer"),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_schemas_with_one_nested_fragment_id_are_a_duplicate_anchor_on_2020_12() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/$defs/Inlined0/properties/x".to_string(),
            second: "#/$defs/Inlined1/properties/x".to_string(),
            anchor: "x".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            ReverseCodeGenSettings::default(),
            &[
                nested_fragment_id_of_type("string"),
                nested_fragment_id_of_type("integer"),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_schemas_with_one_nested_fragment_id_are_a_duplicate_anchor_on_every_target() {
        let expected: Vec<bool> = vec![true; 2 * ALL_TARGETS.len()];
        let actual: Vec<bool> = duplicate_anchor_on_every_target(&[
            nested_fragment_id_of_type("string"),
            nested_fragment_id_of_type("integer"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_hoisted_definitions_with_one_fragment_id_are_a_duplicate_anchor_on_draft_07() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/A0".to_string(),
            second: "#/definitions/A1".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[
                hoisted_fragment_id("A", "string"),
                hoisted_fragment_id("A", "integer"),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn different_hoisted_definitions_with_one_fragment_id_are_a_duplicate_anchor_on_every_target() {
        let expected: Vec<bool> = vec![true; 2 * ALL_TARGETS.len()];
        let actual: Vec<bool> = duplicate_anchor_on_every_target(&[
            hoisted_fragment_id("A", "string"),
            hoisted_fragment_id("A", "integer"),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_nested_fragment_id_equal_to_the_roots_is_a_duplicate_anchor_on_draft_07() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/properties/r".to_string(),
            second: "#/definitions/Inlined/properties/x".to_string(),
            anchor: "x".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[nested_fragment_id()],
            serde_json::json!({"properties": {"r": {"$id": "#x"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn duplicate_fragment_ids_in_an_embedded_draft_07_resource_are_a_duplicate_anchor_on_2020_12() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/properties/r/properties/b".to_string(),
            second: "#/properties/r/properties/a".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            ReverseCodeGenSettings::default(),
            &[],
            serde_json::json!({"properties": {"r": {
                "$schema": DRAFT_07_URI,
                "$id": "https://example.com/r.json",
                "properties": {"a": {"$id": "#a"}, "b": {"$id": "#a"}}
            }}}),
        );
        assert_eq!(expected, actual);
    }

    // --- a flattened body that declares an identifier merges as it would in place: its anchored
    // subschemas stay reachable through refs, the rest is opened ---

    /// A closed, non-plain body whose property `a` declares the `$anchor` `A`, with no ref into
    /// itself.
    fn inlined_anchored_body(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "minProperties": 0,
                "properties": {"a": {"$anchor": "A", "type": "string"}},
                "additionalProperties": false
            }),
        )
    }

    /// [`inlined_anchored_body`] with the anchor written as a fragment id, which every target
    /// can express.
    fn inlined_fragment_id_body(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "minProperties": 0,
                "properties": {"a": {"$id": "#A", "type": "string"}},
                "additionalProperties": false
            }),
        )
    }

    /// [`inlined_fragment_id_body`] whose property `b` refers to the anchor by name.
    fn inlined_fragment_id_body_with_an_anchor_ref(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "minProperties": 0,
                "properties": {"a": {"$id": "#A", "type": "string"}, "b": {"$ref": "#A"}},
                "additionalProperties": false
            }),
        )
    }

    /// A body whose closed `allOf` branch itself declares the anchor, and whose prefix item does.
    fn inlined_anchored_branch_body(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "allOf": [{
                    "$id": "#A",
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "b": {"$ref": "#B"}},
                    "additionalProperties": false
                }],
                "prefixItems": [{"$id": "#B", "type": "string"}]
            }),
        )
    }

    /// Defines `$name`, an open parent object that flattens the schema `$body` returns.
    macro_rules! open_parent_flattening {
        ($name:ident, $body:ident) => {
            fn $name(generator: &mut SchemaGenerator) -> JsonSchema {
                const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
                    field: "f",
                    schema: $body,
                    keys: derive_support::no_keys,
                    optional: false,
                }];
                derive_support::object_schema(
                    generator,
                    &derive_support::ObjectSpec {
                        name: "T",
                        fields: X_FIELD,
                        flattens: FLATTENS,
                        closed: false,
                    },
                )
            }
        };
    }

    open_parent_flattening!(
        open_parent_flattening_the_anchored_body,
        inlined_anchored_body
    );
    open_parent_flattening!(
        open_parent_flattening_the_fragment_id_body,
        inlined_fragment_id_body
    );
    open_parent_flattening!(
        open_parent_flattening_the_body_with_an_anchor_ref,
        inlined_fragment_id_body_with_an_anchor_ref
    );
    open_parent_flattening!(
        open_parent_flattening_the_anchored_branch_body,
        inlined_anchored_branch_body
    );

    /// Defines `$name`, an internally tagged (`t`) enum, closed or open as `$closed`, whose one
    /// variant `V` is a newtype of the type returning `$body`.
    macro_rules! internally_tagged_newtype {
        ($name:ident, $body:ident, $closed:expr) => {
            fn $name(generator: &mut SchemaGenerator) -> JsonSchema {
                const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
                    name: "V",
                    aliases: &[],
                    doc: &[],
                    shape: derive_support::VariantShape::Newtype {
                        schema: $body,
                        flattened: $body,
                    },
                    untagged: false,
                    other: false,
                }];
                derive_support::enum_schema(
                    generator,
                    &derive_support::EnumSpec {
                        tagging: derive_support::Tagging::Internal { tag: "t" },
                        variants: VARIANTS,
                        closed: $closed,
                        flattened: false,
                    },
                )
            }
        };
    }

    internally_tagged_newtype!(
        closed_internally_tagged_newtype_of_the_fragment_id_body,
        inlined_fragment_id_body,
        true
    );
    internally_tagged_newtype!(
        open_internally_tagged_newtype_of_the_fragment_id_body,
        inlined_fragment_id_body,
        false
    );

    /// The verdicts on `instances` of the model and the document `build` makes, at every
    /// placement on each of `targets`.
    fn verdicts_on_every_placement(
        targets: &[TargetDialect],
        build: fn(&mut SchemaGenerator) -> JsonSchema,
        instances: &[serde_json::Value],
    ) -> Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> {
        targets
            .iter()
            .flat_map(|target: &TargetDialect| {
                PLACEMENTS.map(|placement: Placement| {
                    let instances: Vec<serde_json::Value> = instances
                        .iter()
                        .map(|instance| placed_instance(placement, instance))
                        .collect();
                    placed_document(*target, placement, build).map(|generated: GeneratedSchema| {
                        model_and_document_verdicts(&generated, &instances)
                    })
                })
            })
            .collect()
    }

    /// What is wrong with the `outputs` (`"model"`, `"document"`) `build` makes, at every
    /// placement on each of `targets`: a generation error, a registry rejection, or a bad ref.
    fn flattened_failures_on_every_placement(
        targets: &[TargetDialect],
        build: fn(&mut SchemaGenerator) -> JsonSchema,
        outputs: &[&str],
    ) -> Vec<String> {
        let mut failures: Vec<String> = Vec::new();
        for target in targets.iter().copied() {
            for placement in PLACEMENTS {
                let case: String = format!("{target} {placement:?}");
                let generated: GeneratedSchema = match placed_document(target, placement, build) {
                    Ok(generated) => generated,
                    Err(errors) => {
                        failures.push(format!("{case}: {errors:?}"));
                        continue;
                    }
                };
                for (output, value) in ["model", "document"]
                    .into_iter()
                    .zip(model_and_document(&generated))
                    .filter(|(output, _)| outputs.contains(output))
                {
                    if let Some(rejection) = registry_rejection(&value) {
                        failures.push(format!("{case} {output}: {rejection}"));
                    }
                    // `bad_refs` follows JSON Pointers only; the registry above resolved any
                    // ref to an anchor by name.
                    for reference in bad_refs(&value).into_iter().filter(|reference: &String| {
                        !reference.starts_with('#') || reference.starts_with("#/")
                    }) {
                        failures.push(format!("{case} {output}: bad ref `{reference}`"));
                    }
                }
            }
        }
        failures
    }

    #[test]
    fn a_flattened_anchored_body_without_a_self_ref_merges_opened_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "properties": {"x": {"type": "integer"}},
            "allOf": [{
                "type": "object",
                "minProperties": 0,
                "properties": {"a": {"$ref": "#/$defs/Inlined/properties/a"}, "x": true},
                "additionalProperties": false
            }],
            "$defs": {"Inlined": {
                "type": "object",
                "minProperties": 0,
                "properties": {"a": {"$anchor": "A", "type": "string"}},
                "additionalProperties": false
            }}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_the_anchored_body,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_anchored_body_without_a_self_ref_accepts_the_parent_keys_on_2020_12() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"x": 1, "a": "s"}),
            serde_json::json!({"a": 5}),
            serde_json::json!({}),
        ];
        let verdicts: Vec<bool> = vec![true, false, true];
        let expected: Vec<Vec<Vec<bool>>> =
            vec![vec![verdicts.clone(), verdicts]; PLACEMENTS.len()];
        let actual: Vec<Vec<Vec<bool>>> = PLACEMENTS
            .iter()
            .map(|placement: &Placement| {
                let instances: Vec<serde_json::Value> = instances
                    .iter()
                    .map(|instance| placed_instance(*placement, instance))
                    .collect();
                model_and_document_verdicts(
                    &placed_document(
                        TargetDialect::Draft202012,
                        *placement,
                        open_parent_flattening_the_anchored_body,
                    )
                    .expect("generated"),
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_fragment_id_body_accepts_the_parent_keys_on_every_target_and_placement() {
        let verdicts: Vec<bool> = vec![true, false, true];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![
                Ok(vec![verdicts.clone(), verdicts]);
                JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()
            ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            verdicts_on_every_placement(
                &JSON_SCHEMA_TARGETS,
                open_parent_flattening_the_fragment_id_body,
                &[
                    serde_json::json!({"x": 1, "a": "s"}),
                    serde_json::json!({"a": 5}),
                    serde_json::json!({}),
                ],
            );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_fragment_id_body_is_accepted_on_every_target_and_placement() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = flattened_failures_on_every_placement(
            &JSON_SCHEMA_TARGETS,
            open_parent_flattening_the_fragment_id_body,
            &["model", "document"],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_internally_tagged_newtype_of_an_anchored_body_accepts_the_tag_on_every_target() {
        let verdicts: Vec<bool> = vec![true, false, false];
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"t": "V", "a": "s"}),
            serde_json::json!({"t": "V", "a": 5}),
            serde_json::json!({"a": "s"}),
        ];
        let enums: [fn(&mut SchemaGenerator) -> JsonSchema; 2] = [
            closed_internally_tagged_newtype_of_the_fragment_id_body,
            open_internally_tagged_newtype_of_the_fragment_id_body,
        ];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![
                Ok(vec![verdicts.clone(), verdicts]);
                enums.len() * JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()
            ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = enums
            .into_iter()
            .flat_map(|build| verdicts_on_every_placement(&JSON_SCHEMA_TARGETS, build, &instances))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_internally_tagged_newtype_of_an_anchored_body_is_accepted_on_every_target() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = [
            closed_internally_tagged_newtype_of_the_fragment_id_body,
            open_internally_tagged_newtype_of_the_fragment_id_body,
        ]
        .into_iter()
        .flat_map(|build| {
            flattened_failures_on_every_placement(
                &JSON_SCHEMA_TARGETS,
                build,
                &["model", "document"],
            )
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// The targets whose model resolves a ref to a fragment id. On draft 4-7 the model keeps
    /// the fragment-only `$id` (#315), so there only the document is checked.
    const ANCHOR_TARGETS: [TargetDialect; 2] =
        [TargetDialect::Draft201909, TargetDialect::Draft202012];
    const DRAFT_4_TO_7_TARGETS: [TargetDialect; 3] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
    ];

    fn anchor_ref_instances() -> [serde_json::Value; 3] {
        [
            serde_json::json!({"x": 1, "a": "s", "b": "t"}),
            serde_json::json!({"x": 1, "a": "s", "b": 5}),
            serde_json::json!({"b": 5}),
        ]
    }

    fn anchored_branch_instances() -> [serde_json::Value; 3] {
        [
            serde_json::json!({"x": 1, "a": "s", "b": "t"}),
            serde_json::json!({"x": 1, "a": 5}),
            serde_json::json!({"b": 5}),
        ]
    }

    /// The document verdicts alone, out of [`verdicts_on_every_placement`].
    fn document_verdicts_on_every_placement(
        targets: &[TargetDialect],
        build: fn(&mut SchemaGenerator) -> JsonSchema,
        instances: &[serde_json::Value],
    ) -> Vec<Result<Vec<bool>, Vec<ReverseCodeGenError>>> {
        verdicts_on_every_placement(targets, build, instances)
            .into_iter()
            .map(|verdicts| verdicts.map(|mut outputs: Vec<Vec<bool>>| outputs.remove(1)))
            .collect()
    }

    /// The model and document failures on 2019-09 and 2020-12, and the document failures on
    /// draft 4-7, of what `build` makes.
    fn anchor_ref_failures(build: fn(&mut SchemaGenerator) -> JsonSchema) -> Vec<String> {
        let mut failures: Vec<String> =
            flattened_failures_on_every_placement(&ANCHOR_TARGETS, build, &["model", "document"]);
        failures.extend(flattened_failures_on_every_placement(
            &DRAFT_4_TO_7_TARGETS,
            build,
            &["document"],
        ));
        failures
    }

    #[test]
    fn a_flattened_body_with_an_anchor_ref_keeps_resolving_it_on_2019_09_and_2020_12() {
        let verdicts: Vec<bool> = vec![true, false, false];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![Ok(vec![verdicts.clone(), verdicts]); ANCHOR_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            verdicts_on_every_placement(
                &ANCHOR_TARGETS,
                open_parent_flattening_the_body_with_an_anchor_ref,
                &anchor_ref_instances(),
            );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_body_with_an_anchor_ref_keeps_resolving_it_in_the_draft_4_to_7_document() {
        let expected: Vec<Result<Vec<bool>, Vec<ReverseCodeGenError>>> =
            vec![Ok(vec![true, false, false]); DRAFT_4_TO_7_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<Result<Vec<bool>, Vec<ReverseCodeGenError>>> =
            document_verdicts_on_every_placement(
                &DRAFT_4_TO_7_TARGETS,
                open_parent_flattening_the_body_with_an_anchor_ref,
                &anchor_ref_instances(),
            );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_body_with_an_anchor_ref_is_accepted_on_every_target_and_placement() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> =
            anchor_ref_failures(open_parent_flattening_the_body_with_an_anchor_ref);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_anchored_branch_is_opened_and_its_anchors_stay_in_the_body_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "properties": {"x": {"type": "integer"}},
            "allOf": [{
                "allOf": [{
                    "type": "object",
                    "properties": {
                        "a": {"$ref": "#/$defs/Inlined/allOf/0/properties/a"},
                        "b": {"$ref": "#/$defs/Inlined/allOf/0/properties/b"},
                        "x": true
                    },
                    "additionalProperties": false
                }],
                "prefixItems": [{"$ref": "#/$defs/Inlined/prefixItems/0"}]
            }],
            "$defs": {"Inlined": {
                "allOf": [{
                    "$anchor": "A",
                    "type": "object",
                    "properties": {"a": {"type": "string"}, "b": {"$ref": "#B"}},
                    "additionalProperties": false
                }],
                "prefixItems": [{"$anchor": "B", "type": "string"}]
            }}
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            open_parent_flattening_the_anchored_branch_body,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_anchored_branch_accepts_the_parent_keys_on_2019_09_and_2020_12() {
        let verdicts: Vec<bool> = vec![true, false, false];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![Ok(vec![verdicts.clone(), verdicts]); ANCHOR_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            verdicts_on_every_placement(
                &ANCHOR_TARGETS,
                open_parent_flattening_the_anchored_branch_body,
                &anchored_branch_instances(),
            );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_anchored_branch_accepts_the_parent_keys_in_the_draft_4_to_7_document() {
        let expected: Vec<Result<Vec<bool>, Vec<ReverseCodeGenError>>> =
            vec![Ok(vec![true, false, false]); DRAFT_4_TO_7_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<Result<Vec<bool>, Vec<ReverseCodeGenError>>> =
            document_verdicts_on_every_placement(
                &DRAFT_4_TO_7_TARGETS,
                open_parent_flattening_the_anchored_branch_body,
                &anchored_branch_instances(),
            );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_anchored_branch_is_accepted_on_every_target_and_placement() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> =
            anchor_ref_failures(open_parent_flattening_the_anchored_branch_body);
        assert_eq!(expected, actual);
    }

    // --- declares_identifier walks the target's keyword table, and an empty `$id` or a false
    // `$recursiveAnchor` names nothing ---

    #[test]
    fn declares_identifier_follows_each_targets_keyword_table() {
        let schemas: [serde_json::Value; 4] = [
            serde_json::json!({"additionalItems": {"$id": "#a"}}),
            serde_json::json!({"not": {"items": [{"$id": "#a"}]}}),
            serde_json::json!({"dependencies": {"d": {"$id": "#a"}}}),
            serde_json::json!({"prefixItems": [{"$id": "#a"}]}),
        ];
        let targets: [Option<SpecVersion>; 5] = [
            Some(SpecVersion::Draft04),
            Some(SpecVersion::Draft07),
            Some(SpecVersion::Draft201909),
            Some(SpecVersion::Draft202012),
            None,
        ];
        let expected: Vec<[bool; 5]> = vec![
            [true, true, true, false, false],
            [true, true, true, false, false],
            [true, true, true, true, true],
            [true, true, true, true, true],
        ];
        let actual: Vec<[bool; 5]> = schemas
            .iter()
            .map(|schema: &serde_json::Value| {
                targets.map(|target: Option<SpecVersion>| {
                    let mut schema: JsonSchema =
                        serde_json::from_value(schema.clone()).expect("a schema");
                    declares_identifier(&mut schema, target)
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A `$schema` without an identifier opens no resource, so its subschema keeps the
    /// target's table: `additionalItems` is a subschema position in 2019-09 under either.
    #[test]
    fn declares_identifier_keeps_the_targets_table_under_a_schema_without_an_identifier() {
        let expected: [bool; 2] = [true, true];
        let actual: [bool; 2] = [
            serde_json::json!({"not": {
                "$schema": DRAFT_07_URI,
                "additionalItems": {"$id": "#a"}
            }}),
            serde_json::json!({"not": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "additionalItems": {"$id": "#a"}
            }}),
        ]
        .map(|schema: serde_json::Value| {
            let mut schema: JsonSchema = serde_json::from_value(schema).expect("a schema");
            declares_identifier(&mut schema, Some(SpecVersion::Draft201909))
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn declares_identifier_skips_what_names_nothing() {
        let schemas: [serde_json::Value; 10] = [
            serde_json::json!({"properties": {"x": {"$id": "#"}}}),
            serde_json::json!({"properties": {"x": {"$id": ""}}}),
            serde_json::json!({"properties": {"x": {"$recursiveAnchor": false}}}),
            serde_json::json!({"not": {"$recursiveAnchor": false, "$id": "#"}}),
            serde_json::json!({"properties": {"x": {"$recursiveAnchor": true}}}),
            serde_json::json!({"properties": {"x": {"$id": "#a"}}}),
            serde_json::json!({"properties": {"x": {"$id": "https://example.com/x#"}}}),
            serde_json::json!({"properties": {"x": {"$anchor": "a"}}}),
            serde_json::json!({"properties": {"x": {"$dynamicAnchor": "a"}}}),
            serde_json::json!({"not": {"id": "#a"}}),
        ];
        let expected: Vec<[bool; 2]> = vec![
            [false, false],
            [false, false],
            [false, false],
            [false, false],
            [false, false],
            [true, true],
            [true, true],
            [true, true],
            [true, true],
            [true, false],
        ];
        let actual: Vec<[bool; 2]> = schemas
            .iter()
            .map(|schema: &serde_json::Value| {
                [SpecVersion::Draft04, SpecVersion::Draft07].map(|target: SpecVersion| {
                    let mut schema: JsonSchema =
                        serde_json::from_value(schema.clone()).expect("a schema");
                    declares_identifier(&mut schema, Some(target))
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// `"$recursiveAnchor": true` declares an identifier only where the schema is read as
    /// 2019-09, or in an unknown draft (`OpenAPI` 3.0, no target).
    #[test]
    fn declares_identifier_counts_a_true_recursive_anchor_only_in_2019_09() {
        let expected: [bool; 6] = [false, false, false, true, false, true];
        let actual: [bool; 6] = [
            Some(SpecVersion::Draft04),
            Some(SpecVersion::Draft06),
            Some(SpecVersion::Draft07),
            Some(SpecVersion::Draft201909),
            Some(SpecVersion::Draft202012),
            None,
        ]
        .map(|target: Option<SpecVersion>| {
            let mut schema: JsonSchema =
                serde_json::from_value(serde_json::json!({"$recursiveAnchor": true}))
                    .expect("a schema");
            declares_identifier(&mut schema, target)
        });
        assert_eq!(expected, actual);
    }

    /// A `$schema` without an identifier opens no resource, typed or raw: its
    /// `$recursiveAnchor` is read in the target's draft, so it declares one on 2019-09 and
    /// nothing on 2020-12.
    #[test]
    fn declares_identifier_reads_a_recursive_anchor_beside_a_bare_schema_in_the_targets_draft() {
        let expected: [bool; 4] = [false, false, true, true];
        let embedded = |schema: &str, keyword: &str| -> serde_json::Value {
            let inner: serde_json::Value =
                serde_json::json!({"$schema": schema, "$recursiveAnchor": true});
            if keyword == "properties" {
                serde_json::json!({"properties": {"x": inner}})
            } else {
                serde_json::json!({keyword: inner})
            }
        };
        let actual: [bool; 4] = [
            (
                embedded(SCHEMA_2019_09, "properties"),
                SpecVersion::Draft202012,
            ),
            (embedded(SCHEMA_2019_09, "not"), SpecVersion::Draft202012),
            (
                embedded(SCHEMA_2020_12, "properties"),
                SpecVersion::Draft201909,
            ),
            (embedded(SCHEMA_2020_12, "not"), SpecVersion::Draft201909),
        ]
        .map(|(schema, target): (serde_json::Value, SpecVersion)| {
            let mut schema: JsonSchema = serde_json::from_value(schema).expect("a schema");
            declares_identifier(&mut schema, Some(target))
        });
        assert_eq!(expected, actual);
    }

    /// Whether `standalone`, inlined twice, is written in place at both sites on `target`.
    fn written_in_place_twice(target: TargetDialect, standalone: &serde_json::Value) -> bool {
        let document: serde_json::Value = generated_with_each_inlined(
            settings_for(target),
            &[standalone.clone(), standalone.clone()],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        ["p0", "p1"]
            .iter()
            .all(|key: &&str| document["properties"][*key].get("$ref").is_none())
    }

    #[test]
    fn an_empty_fragment_id_is_written_in_place_on_every_target() {
        let expected: Vec<bool> = vec![true; ALL_TARGETS.len()];
        let standalone: serde_json::Value =
            serde_json::json!({"properties": {"x": {"$id": "#", "type": "string"}}});
        let actual: Vec<bool> = ALL_TARGETS
            .iter()
            .map(|target: &TargetDialect| written_in_place_twice(*target, &standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Outside 2019-09 `$recursiveAnchor` is an unknown keyword: a copy declares nothing twice.
    #[test]
    fn a_true_recursive_anchor_is_written_in_place_outside_2019_09() {
        let expected: Vec<bool> = vec![true, true, true, false, true, true];
        let standalone: serde_json::Value =
            serde_json::json!({"$recursiveAnchor": true, "type": "string"});
        let actual: Vec<bool> = ALL_TARGETS
            .iter()
            .map(|target: &TargetDialect| written_in_place_twice(*target, &standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_false_recursive_anchor_is_written_in_place_on_2019_09() {
        let expected: bool = true;
        let actual: bool = written_in_place_twice(
            TargetDialect::Draft201909,
            &serde_json::json!({"properties": {"x": {"$recursiveAnchor": false, "type": "string"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_true_recursive_anchor_inlined_twice_is_one_shared_definition_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"x": {"$recursiveAnchor": true}}}},
            "properties": {
                "p0": {"$ref": "#/$defs/Inlined"},
                "p1": {"$ref": "#/$defs/Inlined"}
            }
        });
        let standalone: serde_json::Value =
            serde_json::json!({"properties": {"x": {"$recursiveAnchor": true}}});
        let actual: serde_json::Value = generated_with_each_inlined(
            settings_for(TargetDialect::Draft201909),
            &[standalone.clone(), standalone],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_fragment_id_under_additional_items_inlined_twice_is_one_shared_definition_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": DRAFT_07_URI,
            "type": "object",
            "definitions": {"Inlined": {"additionalItems": {"$id": "#a"}}},
            "properties": {
                "p0": {"$ref": "#/definitions/Inlined"},
                "p1": {"$ref": "#/definitions/Inlined"}
            }
        });
        let standalone: serde_json::Value = serde_json::json!({"additionalItems": {"$id": "#a"}});
        let actual: serde_json::Value = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[standalone.clone(), standalone],
            serde_json::json!({}),
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_ids_under_target_only_keywords_inlined_twice_are_accepted_on_every_target() {
        let standalones: [serde_json::Value; 4] = [
            serde_json::json!({"additionalItems": {"$id": "#a"}}),
            serde_json::json!({"not": {"items": [{"$id": "#a"}]}}),
            serde_json::json!({"not": {"items": [{"$id": "#a"}], "additionalItems": {"$id": "#b"}}}),
            serde_json::json!({"dependencies": {"d": {"$id": "#a"}}}),
        ];
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = standalones
            .iter()
            .flat_map(|standalone: &serde_json::Value| {
                failures_on_every_target(
                    &[standalone.clone(), standalone.clone()],
                    &serde_json::json!({}),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- a duplicate anchor in a converted document is reported by its position there ---

    #[test]
    fn a_duplicate_anchor_in_prefix_items_is_reported_at_items_on_draft_07() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/Inlined0/items/0".to_string(),
            second: "#/definitions/Inlined1/items/0".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft07),
            &[
                serde_json::json!({"prefixItems": [{"$id": "#a", "type": "string"}]}),
                serde_json::json!({"prefixItems": [{"$id": "#a", "type": "integer"}]}),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_duplicate_anchor_in_dependent_schemas_is_reported_at_dependencies_on_draft_04() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/definitions/Inlined0/dependencies/d".to_string(),
            second: "#/definitions/Inlined1/dependencies/d".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft04),
            &[
                serde_json::json!({"dependentSchemas": {"d": {"$id": "#a", "type": "string"}}}),
                serde_json::json!({"dependentSchemas": {"d": {"$id": "#a", "type": "integer"}}}),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_duplicate_anchor_in_prefix_items_is_reported_at_items_on_2019_09() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/$defs/Inlined0/items/0".to_string(),
            second: "#/$defs/Inlined1/items/0".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft201909),
            &[
                serde_json::json!({"prefixItems": [{"$id": "#a", "type": "string"}]}),
                serde_json::json!({"prefixItems": [{"$id": "#a", "type": "integer"}]}),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_unrepresentable_fragment_id_in_prefix_items_is_reported_at_items_on_2019_09() {
        let expected: GeneratedSchemaResult =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft201909,
                keyword: "$id".to_string(),
                pointer: "/$defs/Inlined/items/0".to_string(),
            }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            settings_for(TargetDialect::Draft201909),
            &[serde_json::json!({"prefixItems": [{"$id": "#1a"}]})],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_duplicate_anchor_in_prefix_items_is_reported_at_prefix_items_on_2020_12() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/$defs/Inlined0/prefixItems/0".to_string(),
            second: "#/$defs/Inlined1/prefixItems/0".to_string(),
            anchor: "a".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_with_each_inlined(
            ReverseCodeGenSettings::default(),
            &[
                serde_json::json!({"prefixItems": [{"$id": "#a", "type": "string"}]}),
                serde_json::json!({"prefixItems": [{"$id": "#a", "type": "integer"}]}),
            ],
            serde_json::json!({}),
        );
        assert_eq!(expected, actual);
    }

    // --- inline_subschema rewrites `$dynamicRef` and `$recursiveRef` exactly like `$ref`, and
    // their anchors move with the schema that declares them ---

    /// `standalone` inlined as root property `s` beside a root property `a` integer, for
    /// `dialect`: the model and the document as JSON, in that order.
    fn inlined_dynamic(
        dialect: TargetDialect,
        standalone: serde_json::Value,
    ) -> [serde_json::Value; 2] {
        model_and_document(&inlined_beside_root_property(dialect, standalone))
    }

    /// A generated root with `$schema` `schema_uri`, `$defs` `defs`, an integer property `a` and
    /// a property `s` that is `s`.
    fn beside_root_property(
        schema_uri: &str,
        defs: &serde_json::Value,
        s: &serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({
            "$schema": schema_uri,
            "type": "object",
            "$defs": defs,
            "properties": {"a": {"type": "integer"}, "s": s}
        })
    }

    const SCHEMA_2019_09: &str = "https://json-schema.org/draft/2019-09/schema";

    /// The model (always 2020-12) and the document for `schema_uri` of one generated schema.
    fn model_and_document_for(
        schema_uri: &str,
        defs: &serde_json::Value,
        s: &serde_json::Value,
    ) -> [serde_json::Value; 2] {
        [
            beside_root_property(SCHEMA_2020_12, defs, s),
            beside_root_property(schema_uri, defs, s),
        ]
    }

    #[test]
    fn dangling_refs_finds_a_dynamic_or_recursive_ref_that_resolves_to_nothing() {
        let expected: [Vec<String>; 2] =
            [vec!["#/$defs/B".to_string()], vec!["#/$defs/C".to_string()]];
        let actual: [Vec<String>; 2] = [
            dangling_refs(&serde_json::json!({
                "$defs": {"A": {}},
                "properties": {
                    "a": {"$dynamicRef": "#/$defs/A"},
                    "b": {"$dynamicRef": "#/$defs/B"}
                }
            })),
            dangling_refs(&serde_json::json!({
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$defs": {"A": {}},
                "properties": {
                    "c": {"$recursiveRef": "#/$defs/C"},
                    "d": {"$recursiveRef": "#"}
                }
            })),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_dynamic_ref_to_a_hoisted_defs_entry() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({"A": {"type": "string"}}),
            &serde_json::json!({"properties": {"x": {"$dynamicRef": "#/$defs/A"}}}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "$defs": {"A": {"type": "string"}},
                "properties": {"x": {"$dynamicRef": "#/$defs/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_dynamic_ref_to_a_hoisted_definitions_entry() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({"A": {"type": "string"}}),
            &serde_json::json!({"properties": {"x": {"$dynamicRef": "#/$defs/A"}}}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "definitions": {"A": {"type": "string"}},
                "properties": {"x": {"$dynamicRef": "#/definitions/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_dynamic_refs_to_entries_renamed_on_a_collision() {
        let document: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "$defs": {
                "A0": {"type": "string"},
                "A1": {"type": "integer"},
                "Inlined0": {"properties": {"n": {"$dynamicRef": "#/$defs/Inlined0"}}},
                "Inlined1": {"properties": {"n": {"$ref": "#/$defs/Inlined1"}}}
            },
            "properties": {
                "one": {"properties": {"x": {"$dynamicRef": "#/$defs/A0"}}},
                "two": {"properties": {"x": {"$dynamicRef": "#/$defs/A1"}}},
                "three": {"$ref": "#/$defs/Inlined0"},
                "four": {"$ref": "#/$defs/Inlined1"}
            }
        });
        let expected: [serde_json::Value; 2] = [document.clone(), document];
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let mut inline = |standalone: serde_json::Value| -> JsonSchema {
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"))
        };
        let one: JsonSchema = inline(serde_json::json!({
            "$defs": {"A": {"type": "string"}},
            "properties": {"x": {"$dynamicRef": "#/$defs/A"}}
        }));
        let two: JsonSchema = inline(serde_json::json!({
            "$defs": {"A": {"type": "integer"}},
            "properties": {"x": {"$dynamicRef": "#/$defs/A"}}
        }));
        let three: JsonSchema =
            inline(serde_json::json!({"properties": {"n": {"$dynamicRef": "#"}}}));
        let four: JsonSchema = inline(serde_json::json!({"properties": {"n": {"$ref": "#"}}}));
        let actual: [serde_json::Value; 2] = model_and_document(
            &generator
                .into_root_schema(object_schema(&[
                    ("one", one),
                    ("two", two),
                    ("three", three),
                    ("four", four),
                ]))
                .expect("generated"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_reads_an_empty_fragment_dynamic_ref_as_a_ref_to_the_body() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({
                "Inlined": {"properties": {"next": {"$dynamicRef": "#/$defs/Inlined"}}}
            }),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({"properties": {"next": {"$dynamicRef": "#"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_plain_name_dynamic_ref_and_its_dynamic_anchor_on_the_body() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({"Inlined": {
                "$dynamicAnchor": "node",
                "properties": {"next": {"$dynamicRef": "#node"}}
            }}),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "$dynamicAnchor": "node",
                "properties": {"next": {"$dynamicRef": "#node"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_dynamic_refs_in_prefix_items_if_and_then() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({
                "A": {"type": "string"},
                "Inlined": {
                    "if": {"$dynamicRef": "#/$defs/A"},
                    "prefixItems": [{"$dynamicRef": "#/$defs/A"}],
                    "then": {"$dynamicRef": "#/$defs/Inlined/prefixItems/0"}
                }
            }),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "$defs": {"A": {"type": "string"}},
                "if": {"$dynamicRef": "#/$defs/A"},
                "prefixItems": [{"$dynamicRef": "#/$defs/A"}],
                "then": {"$dynamicRef": "#/prefixItems/0"}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_a_dynamic_ref_inside_a_nested_resource_as_written() {
        let resource: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/a",
            "$defs": {"B": {"type": "string"}},
            "$dynamicRef": "#/$defs/B"
        });
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({"A": resource}),
            &serde_json::json!({"properties": {"x": {"$ref": "#/$defs/A"}}}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "$defs": {"A": resource},
                "properties": {"x": {"$ref": "#/$defs/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_rewrites_a_dynamic_ref_beside_a_fragment_only_id() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({
                "A": {"type": "string"},
                "Inlined": {
                    "$anchor": "frag",
                    "properties": {"x": {"$dynamicRef": "#/$defs/A"}}
                }
            }),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "$id": "#frag",
                "$defs": {"A": {"type": "string"}},
                "properties": {"x": {"$dynamicRef": "#/$defs/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// The model and 2019-09 document of a body with `anchor` beside a `$recursiveRef: "#"`
    /// rewritten to its definition, as the `$ref` it acts as: the standalone schema fixes its
    /// target to its root whatever `anchor` is.
    fn recursive_body(anchor: Option<bool>) -> [serde_json::Value; 2] {
        let mut body: serde_json::Value = serde_json::json!({
            "properties": {"next": {"$ref": "#/$defs/Inlined"}}
        });
        if let Some(anchor) = anchor {
            body["$recursiveAnchor"] = serde_json::Value::Bool(anchor);
        }
        model_and_document_for(
            SCHEMA_2019_09,
            &serde_json::json!({"Inlined": body}),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        )
    }

    /// A standalone schema with `anchor` beside a `$recursiveRef: "#"`.
    fn recursive_standalone(anchor: Option<bool>) -> serde_json::Value {
        let mut standalone: serde_json::Value =
            serde_json::json!({"properties": {"next": {"$recursiveRef": "#"}}});
        if let Some(anchor) = anchor {
            standalone["$recursiveAnchor"] = serde_json::Value::Bool(anchor);
        }
        standalone
    }

    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_a_body_with_a_true_recursive_anchor_as_a_ref() {
        let expected: [serde_json::Value; 2] = recursive_body(Some(true));
        let actual: [serde_json::Value; 2] =
            inlined_dynamic(TargetDialect::Draft201909, recursive_standalone(Some(true)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_a_body_with_a_false_recursive_anchor_as_a_ref() {
        let expected: [serde_json::Value; 2] = recursive_body(Some(false));
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft201909,
            recursive_standalone(Some(false)),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_a_body_without_a_recursive_anchor_as_a_ref() {
        let expected: [serde_json::Value; 2] = recursive_body(None);
        let actual: [serde_json::Value; 2] =
            inlined_dynamic(TargetDialect::Draft201909, recursive_standalone(None));
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_static_recursive_ref_through_prefix_items_points_at_items_in_the_2019_09_document() {
        let expected: [serde_json::Value; 2] = [
            beside_root_property(
                SCHEMA_2020_12,
                &serde_json::json!({"Inlined": {
                    "prefixItems": [{"type": "string"}],
                    "properties": {"next": {"$ref": "#/$defs/Inlined/prefixItems/0"}}
                }}),
                &serde_json::json!({"$ref": "#/$defs/Inlined"}),
            ),
            beside_root_property(
                SCHEMA_2019_09,
                &serde_json::json!({"Inlined": {
                    "items": [{"type": "string"}],
                    "properties": {"next": {"$ref": "#/$defs/Inlined/items/0"}}
                }}),
                &serde_json::json!({"$ref": "#/$defs/Inlined"}),
            ),
        ];
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft201909,
            serde_json::json!({
                "prefixItems": [{"type": "string"}],
                "properties": {"next": {"$recursiveRef": "#/prefixItems/0"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inlined_dynamic_and_recursive_refs_resolve_in_the_model_and_document() {
        let cases: [(TargetDialect, serde_json::Value); 6] = [
            (
                TargetDialect::Draft202012,
                serde_json::json!({"properties": {"next": {"$dynamicRef": "#"}}}),
            ),
            (
                TargetDialect::Draft202012,
                serde_json::json!({
                    "$defs": {"A": {"$defs": {"B": {}}}},
                    "prefixItems": [{"$dynamicRef": "#/$defs/A/$defs/B"}],
                    "if": {"$dynamicRef": "#/prefixItems/0"}
                }),
            ),
            (TargetDialect::Draft201909, recursive_standalone(Some(true))),
            (
                TargetDialect::Draft201909,
                recursive_standalone(Some(false)),
            ),
            (TargetDialect::Draft201909, recursive_standalone(None)),
            (
                TargetDialect::Draft201909,
                serde_json::json!({
                    "definitions": {"A": {}},
                    "prefixItems": [{"$recursiveRef": "#/definitions/A"}],
                    "then": {"$recursiveRef": "#/prefixItems/0"}
                }),
            ),
        ];
        let expected: Vec<[Vec<String>; 2]> = vec![[Vec::new(), Vec::new()]; cases.len()];
        let actual: Vec<[Vec<String>; 2]> = cases
            .into_iter()
            .map(|(dialect, standalone)| inlined_dynamic(dialect, standalone).map(|v| bad_refs(&v)))
            .collect();
        assert_eq!(expected, actual);
    }

    /// Instances of root property `s` whose `next` holds `{"v": ..}` or `{"a": ..}`: a
    /// `next` that resolves to the body checks `v` as a string and does not check `a`, which
    /// the generated root types as an integer.
    fn recursive_instances() -> [serde_json::Value; 3] {
        [
            serde_json::json!({"s": {"next": {"v": "x", "a": "not an integer"}}}),
            serde_json::json!({"s": {"next": {"v": 1}}}),
            serde_json::json!({"s": {"next": {"next": {"v": 1}}}}),
        ]
    }

    #[test]
    fn an_inlined_empty_fragment_dynamic_ref_keeps_its_target() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_beside_root_property(
                TargetDialect::Draft202012,
                serde_json::json!({
                    "properties": {"v": {"type": "string"}, "next": {"$dynamicRef": "#"}}
                }),
            ),
            &recursive_instances(),
        );
        assert_eq!(expected, actual);
    }

    /// A `$recursiveRef: "#"` resolves to the standalone's root whether the root has
    /// `"$recursiveAnchor": true` (the standalone is the outermost resource with it) or not
    /// (it is static), so the 2020-12 model and the 2019-09 document both apply the body (#362).
    #[test]
    fn an_inlined_recursive_ref_to_the_root_keeps_its_target() {
        let expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![true, false, false]; 2]; 3];
        let actual: Vec<Vec<Vec<bool>>> = [Some(true), Some(false), None]
            .into_iter()
            .map(|anchor: Option<bool>| {
                let mut standalone: serde_json::Value = recursive_standalone(anchor);
                standalone["properties"]["v"] = serde_json::json!({"type": "string"});
                model_and_document_verdicts(
                    &inlined_beside_root_property(TargetDialect::Draft201909, standalone),
                    &recursive_instances(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Without the anchor on the standalone's root, the dynamic scope holds no other resource of
    /// the standalone that has it, so the initial target (an entry with the anchor) is final.
    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_an_anchored_entry_under_an_unanchored_root_as_a_ref()
     {
        let entry: serde_json::Value =
            serde_json::json!({"$recursiveAnchor": true, "type": "string"});
        let expected: Vec<[serde_json::Value; 2]> = vec![
            model_and_document_for(
                SCHEMA_2019_09,
                &serde_json::json!({"A": entry}),
                &serde_json::json!({"properties": {"x": {"$ref": "#/$defs/A"}}}),
            );
            2
        ];
        let actual: Vec<[serde_json::Value; 2]> = ["$defs", "definitions"]
            .into_iter()
            .map(|container: &str| {
                inlined_dynamic(
                    TargetDialect::Draft201909,
                    serde_json::json!({
                        container: {"A": entry},
                        "properties": {"x": {"$recursiveRef": format!("#/{container}/A")}}
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_a_hoisted_entry_without_a_recursive_anchor_as_a_ref()
     {
        let expected: Vec<[serde_json::Value; 2]> = vec![
            model_and_document_for(
                SCHEMA_2019_09,
                &serde_json::json!({"A": {"type": "string"}}),
                &serde_json::json!({"properties": {"x": {"$ref": "#/$defs/A"}}}),
            );
            2
        ];
        let actual: Vec<[serde_json::Value; 2]> = ["$defs", "definitions"]
            .into_iter()
            .map(|container: &str| {
                inlined_dynamic(
                    TargetDialect::Draft201909,
                    serde_json::json!({
                        container: {"A": {"type": "string"}},
                        "properties": {"x": {"$recursiveRef": format!("#/{container}/A")}}
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The standalone `{"$defs": {"A": a}, <body>}` inlined for 2019-09: the model and the
    /// document whose `$defs` are `A` and the body as `Inlined`, the subschema a `$ref` to it.
    fn inlined_body_beside_entry_a(
        a: &serde_json::Value,
        body: &serde_json::Value,
    ) -> [serde_json::Value; 2] {
        model_and_document_for(
            SCHEMA_2019_09,
            &serde_json::json!({"A": a, "Inlined": body}),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        )
    }

    /// `body` inlined for 2019-09 with `$defs` `{"A": a}`.
    fn inlined_with_entry_a(
        a: &serde_json::Value,
        body: &serde_json::Value,
    ) -> [serde_json::Value; 2] {
        let mut standalone: serde_json::Value = body.clone();
        standalone["$defs"] = serde_json::json!({"A": a});
        inlined_dynamic(TargetDialect::Draft201909, standalone)
    }

    #[test]
    fn inline_subschema_writes_a_static_recursive_ref_beside_a_ref_as_an_all_of_ref() {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({"properties": {"next": {
                "$ref": "#/$defs/A",
                "allOf": [{"$ref": "#/$defs/Inlined"}]
            }}}),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({
                "properties": {"next": {"$ref": "#/$defs/A", "$recursiveRef": "#"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_appends_a_static_recursive_ref_beside_a_ref_to_its_all_of() {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({
                "properties": {"next": {
                    "$ref": "#/$defs/A",
                    "allOf": [{"minLength": 1}, {"$ref": "#/$defs/Inlined"}]
                }},
                "then": {"$ref": "#/$defs/Inlined/properties/next/allOf/0"}
            }),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({
                "properties": {"next": {
                    "$ref": "#/$defs/A",
                    "allOf": [{"minLength": 1}],
                    "$recursiveRef": "#"
                }},
                "then": {"$ref": "#/properties/next/allOf/0"}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_static_recursive_ref_to_a_hoisted_entry_beside_a_ref_as_an_all_of_ref()
     {
        let expected: Vec<[serde_json::Value; 2]> = vec![
            model_and_document_for(
                SCHEMA_2019_09,
                &serde_json::json!({"A": {"type": "string"}, "B": {"minLength": 1}}),
                &serde_json::json!({"properties": {"x": {
                    "$ref": "#/$defs/A",
                    "allOf": [{"$ref": "#/$defs/B"}]
                }}}),
            );
            2
        ];
        let actual: Vec<[serde_json::Value; 2]> = ["$defs", "definitions"]
            .into_iter()
            .map(|container: &str| {
                inlined_dynamic(
                    TargetDialect::Draft201909,
                    serde_json::json!({
                        container: {"A": {"type": "string"}, "B": {"minLength": 1}},
                        "properties": {"x": {
                            "$ref": format!("#/{container}/A"),
                            "$recursiveRef": format!("#/{container}/B")
                        }}
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_an_anchored_root_beside_a_ref_as_an_all_of_ref() {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({
                "$recursiveAnchor": true,
                "properties": {"next": {
                    "$ref": "#/$defs/A",
                    "allOf": [{"$ref": "#/$defs/Inlined"}]
                }}
            }),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({
                "$recursiveAnchor": true,
                "properties": {"next": {"$ref": "#/$defs/A", "$recursiveRef": "#"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_static_recursive_ref_in_a_raw_subschema_as_a_ref() {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({"then": {"properties": {"next": {"$ref": "#/$defs/Inlined"}}}}),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({"then": {"properties": {"next": {"$recursiveRef": "#"}}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_static_recursive_ref_beside_a_ref_in_a_raw_subschema_as_an_all_of_ref()
     {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({"then": {
                "$ref": "#/$defs/A",
                "allOf": [{"$ref": "#/$defs/Inlined"}]
            }}),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({"then": {"$ref": "#/$defs/A", "$recursiveRef": "#"}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_appends_a_static_recursive_ref_beside_a_ref_to_a_raw_all_of() {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({"then": {
                "$ref": "#/$defs/A",
                "allOf": [{"minLength": 1}, {"$ref": "#/$defs/Inlined"}]
            }}),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({"then": {
                "$ref": "#/$defs/A",
                "allOf": [{"minLength": 1}],
                "$recursiveRef": "#"
            }}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_static_recursive_ref_beside_a_ref_and_a_raw_all_of_that_is_no_list()
    {
        let a: serde_json::Value = serde_json::json!({"type": "string"});
        let expected: [serde_json::Value; 2] = inlined_body_beside_entry_a(
            &a,
            &serde_json::json!({"then": {
                "$ref": "#/$defs/A",
                "allOf": "not a list",
                "$recursiveRef": "#/$defs/Inlined"
            }}),
        );
        let actual: [serde_json::Value; 2] = inlined_with_entry_a(
            &a,
            &serde_json::json!({"then": {
                "$ref": "#/$defs/A",
                "allOf": "not a list",
                "$recursiveRef": "#"
            }}),
        );
        assert_eq!(expected, actual);
    }

    /// Standalones with a static `$recursiveRef: "#"` beside a `$ref` to `A` (an object that
    /// requires `w`) at `next`, whose body types `v` as an integer: in a typed subschema, beside
    /// an `allOf`, and in a raw subschema (`not` inside `not`, a keyword of every draft), without and with an `allOf`.
    fn static_recursive_refs_beside_refs() -> [serde_json::Value; 4] {
        let a: serde_json::Value = serde_json::json!({"type": "object", "required": ["w"]});
        let next: serde_json::Value =
            serde_json::json!({"$ref": "#/$defs/A", "$recursiveRef": "#"});
        let mut next_with_all_of: serde_json::Value = next.clone();
        next_with_all_of["allOf"] = serde_json::json!([{"type": "object"}]);
        let standalone = |next: &serde_json::Value, raw: bool| -> serde_json::Value {
            let properties: serde_json::Value =
                serde_json::json!({"v": {"type": "integer"}, "next": next});
            if raw {
                serde_json::json!({
                    "$defs": {"A": a},
                    "type": "object",
                    "not": {"not": {"properties": properties}}
                })
            } else {
                serde_json::json!({"$defs": {"A": a}, "type": "object", "properties": properties})
            }
        };
        [
            standalone(&next, false),
            standalone(&next_with_all_of, false),
            standalone(&next, true),
            standalone(&next_with_all_of, true),
        ]
    }

    /// Instances of a [`static_recursive_refs_beside_refs`] standalone: `next` matches the body
    /// and `A`; matches `A` only (`v` is no integer); matches the body only (no `w`).
    fn static_recursive_ref_instances() -> [serde_json::Value; 3] {
        [
            serde_json::json!({"next": {"v": 1, "w": 0}}),
            serde_json::json!({"next": {"v": "x", "w": 0}}),
            serde_json::json!({"next": {"v": 1}}),
        ]
    }

    /// Each of `instances` checked against `standalone` read in `schema_uri`, then, as root
    /// property `s`, against the model and the document of `standalone` inlined for `dialect`.
    fn standalone_model_and_document_verdicts(
        dialect: TargetDialect,
        schema_uri: &str,
        standalone: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<Vec<bool>> {
        let mut own: serde_json::Value = standalone.clone();
        own["$schema"] = serde_json::Value::String(schema_uri.to_string());
        let wrapped: Vec<serde_json::Value> = instances
            .iter()
            .map(|instance: &serde_json::Value| serde_json::json!({"s": instance}))
            .collect();
        let mut verdicts: Vec<Vec<bool>> = vec![
            instances
                .iter()
                .map(|instance: &serde_json::Value| instance_is_valid(&own, instance))
                .collect(),
        ];
        verdicts.extend(model_and_document_verdicts(
            &inlined_beside_root_property(dialect, standalone.clone()),
            &wrapped,
        ));
        verdicts
    }

    /// On 2019-09 the static `$recursiveRef` applies the body; elsewhere it is no keyword, so
    /// only `A` applies. The standalone, the model and the document agree on every target.
    #[test]
    fn an_inlined_static_recursive_ref_beside_a_ref_keeps_the_standalones_verdicts() {
        let targets: [(TargetDialect, &str, [bool; 3]); 6] = [
            (
                TargetDialect::Draft201909,
                SCHEMA_2019_09,
                [true, false, false],
            ),
            (
                TargetDialect::Draft202012,
                SCHEMA_2020_12,
                [true, true, false],
            ),
            (
                TargetDialect::OpenApi31,
                SCHEMA_2020_12,
                [true, true, false],
            ),
            (
                TargetDialect::Draft07,
                "http://json-schema.org/draft-07/schema#",
                [true, true, false],
            ),
            (
                TargetDialect::Draft06,
                "http://json-schema.org/draft-06/schema#",
                [true, true, false],
            ),
            (
                TargetDialect::Draft04,
                "http://json-schema.org/draft-04/schema#",
                [true, true, false],
            ),
        ];
        let expected: Vec<Vec<Vec<bool>>> = targets
            .iter()
            .flat_map(|(_, _, verdicts)| vec![vec![verdicts.to_vec(); 3]; 4])
            .collect();
        let actual: Vec<Vec<Vec<bool>>> = targets
            .iter()
            .flat_map(|(dialect, schema_uri, _)| {
                static_recursive_refs_beside_refs().map(|standalone: serde_json::Value| {
                    standalone_model_and_document_verdicts(
                        *dialect,
                        schema_uri,
                        &standalone,
                        &static_recursive_ref_instances(),
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_static_recursive_ref_beside_a_ref_resolves_in_the_model_and_document() {
        let dialects: [TargetDialect; 6] = [
            TargetDialect::Draft201909,
            TargetDialect::Draft202012,
            TargetDialect::OpenApi31,
            TargetDialect::Draft07,
            TargetDialect::Draft06,
            TargetDialect::Draft04,
        ];
        let expected: Vec<[Vec<String>; 2]> = vec![[Vec::new(), Vec::new()]; dialects.len() * 4];
        let actual: Vec<[Vec<String>; 2]> = dialects
            .into_iter()
            .flat_map(|dialect: TargetDialect| {
                static_recursive_refs_beside_refs().map(|standalone: serde_json::Value| {
                    inlined_dynamic(dialect, standalone).map(|v| bad_refs(&v))
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The [`static_recursive_refs_beside_refs`] standalones with `"$recursiveAnchor": true` on
    /// their root, which makes each `$recursiveRef: "#"` dynamic on 2019-09.
    fn dynamic_recursive_refs_beside_refs() -> [serde_json::Value; 4] {
        static_recursive_refs_beside_refs().map(|mut standalone: serde_json::Value| {
            standalone["$recursiveAnchor"] = serde_json::Value::Bool(true);
            standalone
        })
    }

    /// The targets of a verdict test: each target, the `$schema` its standalone is read in, and
    /// whether `$recursiveRef` is a keyword there.
    const VERDICT_TARGETS: [(TargetDialect, &str, bool); 6] = [
        (TargetDialect::Draft201909, SCHEMA_2019_09, true),
        (TargetDialect::Draft202012, SCHEMA_2020_12, false),
        (TargetDialect::OpenApi31, SCHEMA_2020_12, false),
        (
            TargetDialect::Draft07,
            "http://json-schema.org/draft-07/schema#",
            false,
        ),
        (
            TargetDialect::Draft06,
            "http://json-schema.org/draft-06/schema#",
            false,
        ),
        (
            TargetDialect::Draft04,
            "http://json-schema.org/draft-04/schema#",
            false,
        ),
    ];

    /// On 2019-09 the dynamic `$recursiveRef: "#"` resolves to the standalone's root (the
    /// outermost resource with the anchor), so it applies the body; elsewhere it is no keyword,
    /// so only `A` applies. The standalone, the model and the document agree on every target,
    /// in typed and raw subschemas, with and without an `allOf` beside it (#362).
    #[test]
    fn an_inlined_dynamic_recursive_ref_beside_a_ref_keeps_the_standalones_verdicts() {
        let expected: Vec<Vec<Vec<bool>>> = VERDICT_TARGETS
            .iter()
            .flat_map(|(_, _, recursive)| {
                let verdicts: Vec<bool> = if *recursive {
                    vec![true, false, false]
                } else {
                    vec![true, true, false]
                };
                vec![vec![verdicts; 3]; 4]
            })
            .collect();
        let actual: Vec<Vec<Vec<bool>>> = VERDICT_TARGETS
            .iter()
            .flat_map(|(dialect, schema_uri, _)| {
                dynamic_recursive_refs_beside_refs().map(|standalone: serde_json::Value| {
                    standalone_model_and_document_verdicts(
                        *dialect,
                        schema_uri,
                        &standalone,
                        &static_recursive_ref_instances(),
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_recursive_ref_beside_a_ref_resolves_in_the_model_and_document() {
        let expected: Vec<[Vec<String>; 2]> =
            vec![[Vec::new(), Vec::new()]; VERDICT_TARGETS.len() * 4];
        let actual: Vec<[Vec<String>; 2]> = VERDICT_TARGETS
            .iter()
            .flat_map(|(dialect, _, _)| {
                dynamic_recursive_refs_beside_refs().map(|standalone: serde_json::Value| {
                    inlined_dynamic(*dialect, standalone)
                        .map(|document: serde_json::Value| bad_refs(&document))
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A standalone whose `$recursiveRef: "#"` is dynamic, with a string `v` and a recursive
    /// `next`, as the issue (#362) gives it.
    fn dynamic_recursive_standalone() -> serde_json::Value {
        serde_json::json!({
            "$recursiveAnchor": true,
            "properties": {"v": {"type": "string"}, "next": {"$recursiveRef": "#"}}
        })
    }

    /// The model's and the document's verdicts on [`recursive_instances`] for `standalone`
    /// inlined for 2019-09 as property `s` of a root with `"$recursiveAnchor": true`.
    fn verdicts_under_an_anchored_root(standalone: serde_json::Value) -> Vec<Vec<bool>> {
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909));
        let inlined: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        let mut root: JsonSchema = object_schema(&[("a", integer_schema()), ("s", inlined)]);
        root.extensions.insert(
            "$recursiveAnchor".to_string(),
            serde_json::Value::Bool(true),
        );
        model_and_document_verdicts(
            &generator.into_root_schema(root).expect("generated"),
            &recursive_instances(),
        )
    }

    /// The written `$ref` keeps the root as the target even where the enclosing document's root
    /// has the anchor, which would otherwise capture a dynamic `$recursiveRef` left in the body.
    #[test]
    fn an_inlined_dynamic_recursive_ref_ignores_an_anchored_enclosing_root() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 2];
        let actual: Vec<Vec<bool>> =
            verdicts_under_an_anchored_root(dynamic_recursive_standalone());
        assert_eq!(expected, actual);
    }

    /// A root with an empty fragment `$id` (`#`) starts no resource, so its dynamic
    /// `$recursiveRef: "#"` is written as a `$ref` too.
    #[test]
    fn an_inlined_dynamic_recursive_ref_under_an_empty_fragment_id_keeps_its_target() {
        let mut standalone: serde_json::Value = dynamic_recursive_standalone();
        standalone["$id"] = serde_json::json!("#");
        let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_beside_root_property(TargetDialect::Draft201909, standalone),
            &recursive_instances(),
        );
        assert_eq!(expected, actual);
    }

    /// A dynamic `$recursiveRef: "#"` in a hoisted entry (through `$defs` or `definitions`)
    /// names the standalone's root too, which is the inlined body.
    #[test]
    fn inline_subschema_writes_a_dynamic_recursive_ref_to_the_root_in_an_entry_as_a_ref() {
        let expected: Vec<[serde_json::Value; 2]> = vec![
            model_and_document_for(
                SCHEMA_2019_09,
                &serde_json::json!({
                    "A": {"properties": {"next": {"$ref": "#/$defs/Inlined"}}},
                    "Inlined": {"$recursiveAnchor": true, "$ref": "#/$defs/A"}
                }),
                &serde_json::json!({"$ref": "#/$defs/Inlined"}),
            );
            2
        ];
        let actual: Vec<[serde_json::Value; 2]> = ["$defs", "definitions"]
            .into_iter()
            .map(|container: &str| {
                inlined_dynamic(
                    TargetDialect::Draft201909,
                    serde_json::json!({
                        "$recursiveAnchor": true,
                        container: {"A": {"properties": {"next": {"$recursiveRef": "#"}}}},
                        "$ref": format!("#/{container}/A")
                    }),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The document `standalone` gives when inlined for 2019-09 as root property `s`, or the
    /// errors.
    fn inlined_for_2019_09(
        standalone: serde_json::Value,
    ) -> Result<serde_json::Value, Vec<ReverseCodeGenError>> {
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909));
        let inlined: JsonSchema =
            generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
        generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .map(|generated: GeneratedSchema| generated.to_value())
    }

    /// An `UnrepresentableKeyword` on 2019-09 for `keyword` at `pointer`.
    fn unrepresentable_on_2019_09(keyword: &str, pointer: &str) -> ReverseCodeGenError {
        ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft201909,
            keyword: keyword.to_string(),
            pointer: pointer.to_string(),
        }
    }

    /// Under a root with the anchor, a `$recursiveRef` to another schema with it has no defined
    /// target (2019-09 defines the keyword for `#` only), through `$defs` or `definitions`.
    #[test]
    fn a_recursive_ref_to_an_anchored_entry_under_an_anchored_root_is_unrepresentable() {
        let expected: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> = vec![
            Err(vec![
                unrepresentable_on_2019_09("$recursiveRef", "/properties/next")
            ]);
            2
        ];
        let actual: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> =
            ["$defs", "definitions"]
                .into_iter()
                .map(|container: &str| {
                    inlined_for_2019_09(serde_json::json!({
                        "$recursiveAnchor": true,
                        container: {"A": {"$recursiveAnchor": true, "type": "string"}},
                        "properties": {"next": {"$recursiveRef": format!("#/{container}/A")}}
                    }))
                })
                .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_recursive_ref_to_an_anchored_entry_in_a_raw_subschema_is_unrepresentable() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable_on_2019_09(
                "$recursiveRef",
                "/not/not/properties/next",
            )]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_for_2019_09(serde_json::json!({
                "$recursiveAnchor": true,
                "$defs": {"A": {"$recursiveAnchor": true, "type": "string"}},
                "not": {"not": {"properties": {"next": {"$recursiveRef": "#/$defs/A"}}}}
            }));
        assert_eq!(expected, actual);
    }

    /// A `$schema` beside a fragment-only `$id` opens no resource, so it does not switch the
    /// dialect: the `$recursiveRef` beside it is still read as 2019-09's.
    #[test]
    fn a_recursive_ref_beside_a_schema_and_a_fragment_only_id_is_unrepresentable() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable_on_2019_09(
                "$recursiveRef",
                "/properties/next",
            )]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_for_2019_09(serde_json::json!({
                "$recursiveAnchor": true,
                "$defs": {"A": {"$recursiveAnchor": true, "type": "string"}},
                "properties": {"next": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "#n",
                    "$recursiveRef": "#/$defs/A"
                }}
            }));
        assert_eq!(expected, actual);
    }

    /// Beside an `$id` that opens a resource, the same `$schema` reads it as draft 7, where
    /// `$recursiveRef` is no keyword, so it is left as written.
    #[test]
    fn a_recursive_ref_in_an_embedded_draft_07_resource_is_left_as_written() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> = Ok(serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {
                "A": {"$recursiveAnchor": true, "type": "string"},
                "Inlined": {
                    "$recursiveAnchor": true,
                    "properties": {"next": {
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "https://example.com/n",
                        "$recursiveRef": "#/$defs/A"
                    }}
                }
            },
            "type": "object",
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        }));
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_for_2019_09(serde_json::json!({
                "$recursiveAnchor": true,
                "$defs": {"A": {"$recursiveAnchor": true, "type": "string"}},
                "properties": {"next": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "https://example.com/n",
                    "$recursiveRef": "#/$defs/A"
                }}
            }));
        assert_eq!(expected, actual);
    }

    /// A plain-name `$recursiveRef` under a root with the anchor is not `#` either.
    #[test]
    fn a_plain_name_recursive_ref_under_an_anchored_root_is_unrepresentable() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable_on_2019_09(
                "$recursiveRef",
                "/properties/next",
            )]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_for_2019_09(serde_json::json!({
                "$recursiveAnchor": true,
                "$defs": {"A": {"$anchor": "node", "type": "string"}},
                "properties": {"next": {"$recursiveRef": "#node"}}
            }));
        assert_eq!(expected, actual);
    }

    /// A nested resource's dynamic `$recursiveRef` ends at the outermost resource with the
    /// anchor, the standalone's root, which the inlined body no longer is.
    #[test]
    fn an_anchored_root_a_nested_resource_recurses_to_is_unrepresentable() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable_on_2019_09("$recursiveAnchor", "")]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_for_2019_09(serde_json::json!({
                "$recursiveAnchor": true,
                "$defs": {"R": {
                    "$id": "https://example.com/r",
                    "$recursiveAnchor": true,
                    "properties": {"next": {"$recursiveRef": "#"}}
                }},
                "$ref": "#/$defs/R"
            }));
        assert_eq!(expected, actual);
    }

    /// A static `$recursiveRef` in a nested resource (its root lacks the anchor) never reaches
    /// the standalone's root, so the root's anchor is no error.
    #[test]
    fn an_anchored_root_beside_a_static_recursive_ref_in_a_nested_resource_is_representable() {
        let expected: Option<Vec<ReverseCodeGenError>> = None;
        let actual: Option<Vec<ReverseCodeGenError>> = inlined_for_2019_09(serde_json::json!({
            "$recursiveAnchor": true,
            "properties": {"v": {"type": "string"}, "next": {"$recursiveRef": "#"}},
            "$defs": {"R": {
                "$id": "https://example.com/r",
                "properties": {"next": {"$recursiveRef": "#"}}
            }}
        }))
        .err();
        assert_eq!(expected, actual);
    }

    /// A ref that leaves the document may reach a schema whose dynamic `$recursiveRef` ends at
    /// the standalone's root: an absolute URI, a relative one, or a generator resource ref.
    #[test]
    fn an_anchored_root_beside_a_ref_out_of_the_document_is_unrepresentable() {
        let expected: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> =
            vec![Err(vec![unrepresentable_on_2019_09("$recursiveAnchor", "")]); 2];
        let actual: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> =
            ["https://example.com/x", "other.json#/a"]
                .into_iter()
                .map(|reference: &str| {
                    inlined_for_2019_09(serde_json::json!({
                        "$recursiveAnchor": true,
                        "properties": {"next": {"$recursiveRef": "#"}, "x": {"$ref": reference}}
                    }))
                })
                .collect();
        assert_eq!(expected, actual);
    }

    /// A standalone with an anchored root, a dynamic `next` and an `x` that refs `reference`
    /// beside embedded resources `https://example.com/r` (which refs `r_ref` when given) and
    /// `https://example.com/s`, both strings.
    fn anchored_root_beside_embedded_resources(
        reference: &str,
        r_ref: Option<&str>,
    ) -> serde_json::Value {
        let mut r: serde_json::Value =
            serde_json::json!({"$id": "https://example.com/r", "type": "string"});
        if let Some(r_ref) = r_ref {
            r["$ref"] = serde_json::Value::String(r_ref.to_string());
        }
        serde_json::json!({
            "$recursiveAnchor": true,
            "$defs": {
                "R": r,
                "S": {"$id": "https://example.com/s", "type": "string"}
            },
            "properties": {"x": {"$ref": reference}, "next": {"$recursiveRef": "#"}}
        })
    }

    /// Instances of [`anchored_root_beside_embedded_resources`]: valid, a non-string `x`, and a
    /// non-string `x` one level down.
    fn embedded_resource_instances() -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"x": "a", "next": {"x": "b"}}),
            serde_json::json!({"x": 1}),
            serde_json::json!({"next": {"x": 1}}),
        ]
    }

    /// A ref naming one of the standalone's own embedded resources (absolute, or relative to
    /// its resource's base) stays inside it, so the root's anchor is kept; a ref naming none
    /// (the classic meta-schema extension, or a relative ref to no embedded `$id`) may reach a
    /// schema that recurses to the root, so it is unrepresentable.
    #[test]
    fn an_anchored_root_beside_a_ref_to_its_own_resource_is_representable() {
        let expected: Vec<Option<Vec<ReverseCodeGenError>>> = vec![
            None,
            None,
            Some(vec![unrepresentable_on_2019_09("$recursiveAnchor", "")]),
            Some(vec![unrepresentable_on_2019_09("$recursiveAnchor", "")]),
        ];
        let actual: Vec<Option<Vec<ReverseCodeGenError>>> = [
            anchored_root_beside_embedded_resources("https://example.com/r", None),
            anchored_root_beside_embedded_resources("https://example.com/r", Some("s")),
            serde_json::json!({
                "$recursiveAnchor": true,
                "allOf": [{"$ref": "https://json-schema.org/draft/2019-09/meta/core"}]
            }),
            anchored_root_beside_embedded_resources("https://example.com/r", Some("t")),
        ]
        .into_iter()
        .map(|standalone: serde_json::Value| inlined_for_2019_09(standalone).err())
        .collect();
        assert_eq!(expected, actual);
    }

    /// The standalone, the model and the document agree on a ref to an embedded resource.
    #[test]
    fn an_anchored_root_beside_an_absolute_ref_to_its_own_resource_keeps_its_verdicts() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 3];
        let actual: Vec<Vec<bool>> = standalone_model_and_document_verdicts(
            TargetDialect::Draft201909,
            SCHEMA_2019_09,
            &anchored_root_beside_embedded_resources("https://example.com/r", None),
            &embedded_resource_instances(),
        );
        assert_eq!(expected, actual);
    }

    /// The standalone, the model and the document agree on a relative ref between embedded
    /// resources, resolved against the base of the resource holding it.
    #[test]
    fn an_anchored_root_beside_a_relative_ref_between_its_own_resources_keeps_its_verdicts() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, false]; 3];
        let actual: Vec<Vec<bool>> = standalone_model_and_document_verdicts(
            TargetDialect::Draft201909,
            SCHEMA_2019_09,
            &anchored_root_beside_embedded_resources("https://example.com/r", Some("s")),
            &embedded_resource_instances(),
        );
        assert_eq!(expected, actual);
    }

    /// Every target but 2019-09, with the `$schema` its standalone is read in.
    const TARGETS_OFF_2019_09: [(TargetDialect, &str); 5] = [
        (TargetDialect::Draft202012, SCHEMA_2020_12),
        (TargetDialect::OpenApi31, SCHEMA_2020_12),
        (
            TargetDialect::Draft07,
            "http://json-schema.org/draft-07/schema#",
        ),
        (
            TargetDialect::Draft06,
            "http://json-schema.org/draft-06/schema#",
        ),
        (
            TargetDialect::Draft04,
            "http://json-schema.org/draft-04/schema#",
        ),
    ];

    /// A standalone with an anchored root, a dynamic `next` and an `x` that refs `x_ref`,
    /// beside the unknown keyword `x-defs` holding `defs`.
    fn anchored_root_beside_unknown_keyword(
        defs: &serde_json::Value,
        x_ref: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "$recursiveAnchor": true,
            "x-defs": defs,
            "properties": {"x": {"$ref": x_ref}, "next": {"$recursiveRef": "#"}}
        })
    }

    /// Standalones whose `x` refs a schema under an unknown keyword (in an object or an array)
    /// that refs the classic meta-schema, which recurses to the root.
    fn refs_out_of_the_document_under_an_unknown_keyword() -> [serde_json::Value; 2] {
        let core: serde_json::Value =
            serde_json::json!({"$ref": "https://json-schema.org/draft/2019-09/meta/core"});
        [
            anchored_root_beside_unknown_keyword(
                &serde_json::json!({"R": core.clone()}),
                "#/x-defs/R",
            ),
            anchored_root_beside_unknown_keyword(
                &serde_json::json!({"list": [core]}),
                "#/x-defs/list/0",
            ),
        ]
    }

    /// Instances of [`refs_out_of_the_document_under_an_unknown_keyword`]: an `x` whose `$defs`
    /// entry has a string `x`, and one with an integer `x`. On 2019-09 the meta-schema's
    /// `$recursiveRef` ends at the standalone's root, so both fail there.
    fn meta_schema_instances() -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"x": {"$defs": {"a": {"x": "s"}}}}),
            serde_json::json!({"x": {"$defs": {"a": {"x": 1}}}}),
        ]
    }

    /// The registry finds the schemas under an unknown keyword a `$ref` walks into, so a ref out
    /// of the document there, or a `$recursiveRef` to an anchored schema there, is seen as one
    /// under a known keyword is.
    #[test]
    fn a_dynamic_ref_under_an_unknown_keyword_is_unrepresentable() {
        let expected: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> = vec![
            Err(vec![unrepresentable_on_2019_09("$recursiveAnchor", "")]),
            Err(vec![unrepresentable_on_2019_09("$recursiveAnchor", "")]),
            Err(vec![unrepresentable_on_2019_09(
                "$recursiveRef",
                "/x-defs/R",
            )]),
        ];
        let [object, array] = refs_out_of_the_document_under_an_unknown_keyword();
        let recursive: serde_json::Value = anchored_root_beside_unknown_keyword(
            &serde_json::json!({
                "R": {"$recursiveRef": "#/x-defs/A"},
                "A": {"$recursiveAnchor": true, "type": "string"}
            }),
            "#/x-defs/R",
        );
        let actual: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> =
            [object, array, recursive]
                .into_iter()
                .map(inlined_for_2019_09)
                .collect();
        assert_eq!(expected, actual);
    }

    /// The standalone fails both [`meta_schema_instances`] on 2019-09 (why the inlining is an
    /// error there); elsewhere `$recursiveAnchor` is no keyword, and the standalone, the model
    /// and the document accept both.
    #[test]
    fn a_ref_out_of_the_document_under_an_unknown_keyword_keeps_the_standalones_verdicts() {
        let mut expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![false, false]]; 2];
        expected.extend(vec![
            vec![vec![true, true]; 3];
            2 * TARGETS_OFF_2019_09.len()
        ]);
        let mut actual: Vec<Vec<Vec<bool>>> = refs_out_of_the_document_under_an_unknown_keyword()
            .map(|mut standalone: serde_json::Value| {
                standalone["$schema"] = serde_json::json!(SCHEMA_2019_09);
                vec![
                    meta_schema_instances()
                        .iter()
                        .map(|instance: &serde_json::Value| {
                            instance_is_valid(&standalone, instance)
                        })
                        .collect(),
                ]
            })
            .to_vec();
        actual.extend(TARGETS_OFF_2019_09.iter().flat_map(
            |(dialect, schema_uri): &(TargetDialect, &str)| {
                refs_out_of_the_document_under_an_unknown_keyword().map(
                    |standalone: serde_json::Value| {
                        standalone_model_and_document_verdicts(
                            *dialect,
                            schema_uri,
                            &standalone,
                            &meta_schema_instances(),
                        )
                    },
                )
            },
        ));
        assert_eq!(expected, actual);
    }

    /// An `$id` under an unknown keyword a `$ref` walks into (here `a`'s) is one of the
    /// standalone's own resources, so a ref to it keeps the root's anchor, and the standalone,
    /// the model and the document agree on every target (off 2019-09 `$recursiveRef` is no
    /// keyword, so `next` accepts anything). On draft 4 the standalone is read as the model
    /// reads it (2020-12), since a draft-04 `$id` names nothing; the document names the
    /// resource by `id`.
    #[test]
    fn an_anchored_root_beside_a_ref_to_its_resource_under_an_unknown_keyword_keeps_its_verdicts() {
        let mut standalone: serde_json::Value = anchored_root_beside_unknown_keyword(
            &serde_json::json!({"R": {"$id": "https://example.com/r", "type": "string"}}),
            "https://example.com/r",
        );
        standalone["properties"]["a"] = serde_json::json!({"$ref": "#/x-defs/R"});
        let targets: Vec<(TargetDialect, &str)> =
            std::iter::once((TargetDialect::Draft201909, SCHEMA_2019_09))
                .chain(TARGETS_OFF_2019_09.into_iter().map(
                    |(dialect, schema_uri): (TargetDialect, &str)| match dialect {
                        TargetDialect::Draft04 => (dialect, SCHEMA_2020_12),
                        _ => (dialect, schema_uri),
                    },
                ))
                .collect();
        let mut expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![true, false, false]; 3]];
        expected.extend(vec![vec![vec![true, false, true]; 3]; targets.len() - 1]);
        let actual: Vec<Vec<Vec<bool>>> = targets
            .iter()
            .map(|(dialect, schema_uri): &(TargetDialect, &str)| {
                standalone_model_and_document_verdicts(
                    *dialect,
                    schema_uri,
                    &standalone,
                    &embedded_resource_instances(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- A schema under an unknown keyword a ref walks into is converted with the document,
    // as the registry reads it there ---

    /// Every target `OpenAPI` 3.0 aside, which reports the keywords these standalones use.
    const UNKNOWN_KEYWORD_TARGETS: [TargetDialect; 6] = [
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi31,
        TargetDialect::Draft07,
        TargetDialect::Draft06,
        TargetDialect::Draft04,
    ];

    /// The verdicts of a model and its document on each instance, then the refs of each that
    /// dangle.
    type UnknownKeywordOutcome = (Vec<Vec<bool>>, [Vec<String>; 2]);

    /// For each of [`UNKNOWN_KEYWORD_TARGETS`]: the verdicts of the model and the document of
    /// `standalone` inlined as the root property `s` on each of `instances` (as `s`), then the
    /// refs of each that dangle.
    fn unknown_keyword_outcomes(
        standalone: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<UnknownKeywordOutcome> {
        let wrapped: Vec<serde_json::Value> = instances
            .iter()
            .map(|instance: &serde_json::Value| serde_json::json!({"s": instance}))
            .collect();
        UNKNOWN_KEYWORD_TARGETS
            .iter()
            .map(|dialect: &TargetDialect| {
                let generated: GeneratedSchema =
                    inlined_beside_root_property(*dialect, standalone.clone());
                let model: serde_json::Value =
                    serde_json::to_value(generated.schema()).expect("json");
                (
                    model_and_document_verdicts(&generated, &wrapped),
                    [dangling_refs(&model), dangling_refs(&generated.to_value())],
                )
            })
            .collect()
    }

    /// The outcome on every one of [`UNKNOWN_KEYWORD_TARGETS`] when the model and the document
    /// both give `verdicts` and no ref dangles.
    fn agreeing_outcomes(verdicts: &[bool]) -> Vec<UnknownKeywordOutcome> {
        vec![(vec![verdicts.to_vec(); 2], [Vec::new(), Vec::new()]); UNKNOWN_KEYWORD_TARGETS.len()]
    }

    /// A string schema under `x-defs` named `https://example.com/r`, which `a` refs by pointer
    /// and `b` by its `$id` (after `a`, so the pointer has entered `x-defs` first).
    fn resource_under_unknown_keyword() -> serde_json::Value {
        serde_json::json!({
            "x-defs": {"R": {"$id": "https://example.com/r", "type": "string"}},
            "properties": {
                "a": {"$ref": "#/x-defs/R"},
                "b": {"$ref": "https://example.com/r"}
            }
        })
    }

    /// Instances of standalones whose `a` and `b` each name a string schema.
    fn string_instances_of_a_and_b() -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"a": "s"}),
            serde_json::json!({"a": 1}),
            serde_json::json!({"b": "s"}),
            serde_json::json!({"b": 1}),
        ]
    }

    #[test]
    fn a_ref_to_a_resource_under_an_unknown_keyword_resolves_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[true, false, true, false]);
        let actual: Vec<UnknownKeywordOutcome> = unknown_keyword_outcomes(
            &resource_under_unknown_keyword(),
            &string_instances_of_a_and_b(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_document_names_a_resource_under_an_unknown_keyword_by_id() {
        let expected: serde_json::Value =
            serde_json::json!({"R": {"id": "https://example.com/r", "type": "string"}});
        let actual: serde_json::Value =
            inlined_beside_root_property(TargetDialect::Draft04, resource_under_unknown_keyword())
                .to_value()["definitions"]["Inlined"]["x-defs"]
                .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_anchor_under_an_unknown_keyword_resolves_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[true, false, true, false]);
        let actual: Vec<UnknownKeywordOutcome> = unknown_keyword_outcomes(
            &serde_json::json!({
                "x-defs": {"R": {"$anchor": "r", "type": "string"}},
                "properties": {"a": {"$ref": "#/x-defs/R"}, "b": {"$ref": "#r"}}
            }),
            &string_instances_of_a_and_b(),
        );
        assert_eq!(expected, actual);
    }

    /// A tuple of one string and nothing more, under `x-defs` at `at` (`R`, or nested in a
    /// container and a further unknown keyword), which `a` refs.
    fn tuple_under_unknown_keyword(nested: bool) -> serde_json::Value {
        let tuple: serde_json::Value =
            serde_json::json!({"prefixItems": [{"type": "string"}], "items": false});
        if nested {
            serde_json::json!({
                "x-defs": {"list": [{"x-more": {"S": tuple}}]},
                "properties": {"a": {"$ref": "#/x-defs/list/0/x-more/S"}}
            })
        } else {
            serde_json::json!({
                "x-defs": {"R": tuple},
                "properties": {"a": {"$ref": "#/x-defs/R"}}
            })
        }
    }

    /// Instances of [`tuple_under_unknown_keyword`]: one string, a string and more, a number.
    fn tuple_instances() -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"a": ["s"]}),
            serde_json::json!({"a": ["s", 1]}),
            serde_json::json!({"a": [1]}),
        ]
    }

    #[test]
    fn a_tuple_under_an_unknown_keyword_keeps_its_verdicts_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[true, false, false]);
        let actual: Vec<UnknownKeywordOutcome> =
            unknown_keyword_outcomes(&tuple_under_unknown_keyword(false), &tuple_instances());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_tuple_nested_under_unknown_keywords_keeps_its_verdicts_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[true, false, false]);
        let actual: Vec<UnknownKeywordOutcome> =
            unknown_keyword_outcomes(&tuple_under_unknown_keyword(true), &tuple_instances());
        assert_eq!(expected, actual);
    }

    /// A ref from a resource under an unknown keyword into that resource's own `$defs` names
    /// the container the target reads (`definitions` on draft 4-7).
    #[test]
    fn a_ref_into_defs_under_an_unknown_keyword_resolves_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[true, false]);
        let actual: Vec<UnknownKeywordOutcome> = unknown_keyword_outcomes(
            &serde_json::json!({
                "x-defs": {"R": {
                    "$id": "https://example.com/r",
                    "$defs": {"S": {"type": "string"}},
                    "properties": {"v": {"$ref": "#/$defs/S"}}
                }},
                "properties": {"a": {"$ref": "#/x-defs/R"}}
            }),
            &[
                serde_json::json!({"a": {"v": "s"}}),
                serde_json::json!({"a": {"v": 1}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_false_schema_under_an_unknown_keyword_keeps_its_verdicts_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[false, true]);
        let actual: Vec<UnknownKeywordOutcome> = unknown_keyword_outcomes(
            &serde_json::json!({
                "x-defs": {"F": false},
                "properties": {"a": {"$ref": "#/x-defs/F"}}
            }),
            &[serde_json::json!({"a": 1}), serde_json::json!({"b": 1})],
        );
        assert_eq!(expected, actual);
    }

    /// No ref walks into `x-other`, so the registry reads none of it as a schema, and the
    /// document keeps it as written.
    #[test]
    fn an_unknown_keyword_no_ref_walks_into_is_kept_on_draft_04() {
        let other: serde_json::Value = serde_json::json!({
            "R": {"$id": "https://example.com/r", "prefixItems": [{"type": "string"}]}
        });
        let expected: serde_json::Value = other.clone();
        let actual: serde_json::Value = inlined_beside_root_property(
            TargetDialect::Draft04,
            serde_json::json!({"type": "object", "x-other": other}),
        )
        .to_value()["properties"]["s"]["x-other"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// `OpenAPI` 3.0 has no `$id`, `$anchor` or `prefixItems`, under an unknown keyword a ref
    /// walks into as anywhere else.
    #[test]
    fn a_schema_under_an_unknown_keyword_a_ref_walks_into_is_unrepresentable_in_openapi_30() {
        let unrepresentable =
            |keyword: &str, pointer: &str| ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::OpenApi30,
                keyword: keyword.to_string(),
                pointer: pointer.to_string(),
            };
        let expected: Vec<Vec<ReverseCodeGenError>> = vec![
            vec![unrepresentable(
                "$id",
                "/components/schemas/Inlined/x-defs/R",
            )],
            vec![unrepresentable(
                "$anchor",
                "/components/schemas/Inlined/x-defs/R",
            )],
            vec![unrepresentable(
                "prefixItems",
                "/components/schemas/Inlined/x-defs/list/0/x-more/S",
            )],
        ];
        let standalones: [serde_json::Value; 3] = [
            resource_under_unknown_keyword(),
            serde_json::json!({
                "x-defs": {"R": {"$anchor": "r", "type": "string"}},
                "properties": {"a": {"$ref": "#/x-defs/R"}, "b": {"$ref": "#r"}}
            }),
            tuple_under_unknown_keyword(true),
        ];
        let actual: Vec<Vec<ReverseCodeGenError>> = standalones
            .into_iter()
            .map(|standalone: serde_json::Value| {
                let mut generator: SchemaGenerator =
                    SchemaGenerator::new(settings_for(TargetDialect::OpenApi30));
                let inlined: JsonSchema = generator
                    .inline_subschema(serde_json::from_value(standalone).expect("a schema"));
                generator
                    .into_root_schema(object_schema(&[("s", inlined)]))
                    .err()
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- Only a ref the registry follows enters an unknown keyword: a `$ref` in data is none ---

    /// Every target: [`UNKNOWN_KEYWORD_TARGETS`] and `OpenAPI` 3.0.
    const EVERY_UNKNOWN_KEYWORD_TARGET: [TargetDialect; 7] = [
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi31,
        TargetDialect::Draft07,
        TargetDialect::Draft06,
        TargetDialect::Draft04,
        TargetDialect::OpenApi30,
    ];

    /// The document's results for one target: the values it names, or the errors.
    type KeptValues = Result<Vec<serde_json::Value>, Vec<ReverseCodeGenError>>;

    /// For each of [`EVERY_UNKNOWN_KEYWORD_TARGET`]: the values at `pointers` in the document
    /// of `standalone` inlined as the root property `s`, or the errors.
    fn values_in_document(standalone: &serde_json::Value, pointers: &[&str]) -> Vec<KeptValues> {
        EVERY_UNKNOWN_KEYWORD_TARGET
            .iter()
            .map(|dialect: &TargetDialect| {
                let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(*dialect));
                let inlined: JsonSchema = generator.inline_subschema(
                    serde_json::from_value(standalone.clone()).expect("a schema"),
                );
                generator
                    .into_root_schema(object_schema(&[("a", integer_schema()), ("s", inlined)]))
                    .map(|generated: GeneratedSchema| {
                        let document: serde_json::Value = generated.to_value();
                        pointers
                            .iter()
                            .map(|pointer: &&str| {
                                document.pointer(pointer).cloned().unwrap_or_default()
                            })
                            .collect()
                    })
            })
            .collect()
    }

    /// An extension holding a resource with `$id` and `prefixItems`, which no ref enters.
    fn note_extension() -> serde_json::Value {
        serde_json::json!({"note": {
            "$id": "urn:x:note",
            "type": "array",
            "prefixItems": [{"type": "string"}]
        }})
    }

    /// `x-m` holds [`note_extension`]; a `$ref` to it sits in `default` (`in_default`) or in
    /// the extension `x-links`, data either way.
    fn data_ref_into_an_extension(in_default: bool) -> serde_json::Value {
        let mut standalone: serde_json::Value =
            serde_json::json!({"type": "object", "x-m": note_extension()});
        if in_default {
            standalone["default"] = serde_json::json!({"$ref": "#/x-m/note"});
        } else {
            standalone["x-links"] = serde_json::json!({"self": {"$ref": "#/x-m/note"}});
        }
        standalone
    }

    #[test]
    fn a_ref_in_default_enters_no_unknown_keyword_on_any_target() {
        let expected: Vec<KeptValues> = vec![
            Ok(vec![
                note_extension(),
                serde_json::json!({"$ref": "#/x-m/note"})
            ]);
            EVERY_UNKNOWN_KEYWORD_TARGET.len()
        ];
        let actual: Vec<KeptValues> = values_in_document(
            &data_ref_into_an_extension(true),
            &["/properties/s/x-m", "/properties/s/default"],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_an_extension_no_ref_enters_enters_no_unknown_keyword_on_any_target() {
        let expected: Vec<KeptValues> = vec![
            Ok(vec![
                note_extension(),
                serde_json::json!({"self": {"$ref": "#/x-m/note"}})
            ]);
            EVERY_UNKNOWN_KEYWORD_TARGET.len()
        ];
        let actual: Vec<KeptValues> = values_in_document(
            &data_ref_into_an_extension(false),
            &["/properties/s/x-m", "/properties/s/x-links"],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_ref_in_data_keeps_the_verdicts_on_every_target() {
        let instances: [serde_json::Value; 2] = [serde_json::json!({}), serde_json::json!(1)];
        let expected: [Vec<UnknownKeywordOutcome>; 2] = [
            agreeing_outcomes(&[true, false]),
            agreeing_outcomes(&[true, false]),
        ];
        let actual: [Vec<UnknownKeywordOutcome>; 2] = [
            unknown_keyword_outcomes(&data_ref_into_an_extension(true), &instances),
            unknown_keyword_outcomes(&data_ref_into_an_extension(false), &instances),
        ];
        assert_eq!(expected, actual);
    }

    /// `a` refs `x-a/A`, whose `default` holds a `$ref` to [`note_extension`]: data inside an
    /// entered keyword enters nothing either.
    fn data_ref_inside_an_entered_keyword() -> serde_json::Value {
        serde_json::json!({
            "x-a": {"A": {"type": "string", "default": {"$ref": "#/x-m/note"}}},
            "x-m": note_extension(),
            "properties": {"a": {"$ref": "#/x-a/A"}}
        })
    }

    #[test]
    fn a_ref_in_data_inside_an_entered_keyword_enters_nothing_on_any_target() {
        let expected: Vec<KeptValues> =
            vec![Ok(vec![note_extension()]); EVERY_UNKNOWN_KEYWORD_TARGET.len()];
        let actual: Vec<KeptValues> = EVERY_UNKNOWN_KEYWORD_TARGET
            .iter()
            .map(|dialect: &TargetDialect| {
                let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(*dialect));
                let inlined: JsonSchema = generator.inline_subschema(
                    serde_json::from_value(data_ref_inside_an_entered_keyword()).expect("a schema"),
                );
                generator
                    .into_root_schema(object_schema(&[("s", inlined)]))
                    .map(|generated: GeneratedSchema| {
                        vec![find_key(&generated.to_value(), "x-m").unwrap_or_default()]
                    })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// The first value under the key `key` anywhere in `value`, depth first.
    fn find_key(value: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
        let mut stack: Vec<&serde_json::Value> = vec![value];
        while let Some(value) = stack.pop() {
            match value {
                serde_json::Value::Object(map) => {
                    if let Some(found) = map.get(key) {
                        return Some(found.clone());
                    }
                    stack.extend(map.values());
                }
                serde_json::Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        None
    }

    #[test]
    fn a_ref_in_data_inside_an_entered_keyword_keeps_the_verdicts_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[true, false]);
        let actual: Vec<UnknownKeywordOutcome> = unknown_keyword_outcomes(
            &data_ref_inside_an_entered_keyword(),
            &[serde_json::json!({"a": "s"}), serde_json::json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    /// The document of `standalone` as the root on `dialect`, or the errors. A ref inside an
    /// unknown keyword is no schema position `inline_subschema` rewrites, so a standalone whose
    /// refs chain through unknown keywords is generated as the root, where they read the same.
    fn root_document(
        dialect: TargetDialect,
        standalone: &serde_json::Value,
    ) -> Result<serde_json::Value, Vec<ReverseCodeGenError>> {
        SchemaGenerator::new(settings_for(dialect))
            .into_root_schema(serde_json::from_value(standalone.clone()).expect("a schema"))
            .map(|generated: GeneratedSchema| generated.to_value())
    }

    /// [`unknown_keyword_outcomes`] for `standalone` generated as the root.
    fn root_outcomes(
        standalone: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<UnknownKeywordOutcome> {
        UNKNOWN_KEYWORD_TARGETS
            .iter()
            .map(|dialect: &TargetDialect| {
                let generated: GeneratedSchema = SchemaGenerator::new(settings_for(*dialect))
                    .into_root_schema(serde_json::from_value(standalone.clone()).expect("a schema"))
                    .expect("generated");
                let model: serde_json::Value =
                    serde_json::to_value(generated.schema()).expect("json");
                (
                    model_and_document_verdicts(&generated, instances),
                    [dangling_refs(&model), dangling_refs(&generated.to_value())],
                )
            })
            .collect()
    }

    /// `a` refs `x-a/A`, which refs the tuple `x-b/B`: a ref inside an entered keyword enters
    /// another, whichever comes first.
    fn ref_chain_through_unknown_keywords(x_b_first: bool) -> serde_json::Value {
        let x_a: serde_json::Value = serde_json::json!({"A": {"$ref": "#/x-b/B"}});
        let x_b: serde_json::Value = serde_json::json!({"B": {
            "$id": "https://example.com/b",
            "prefixItems": [{"type": "string"}],
            "items": false
        }});
        root_with_unknown_keywords(
            x_b_first,
            [x_a, x_b],
            serde_json::json!({"a": {"$ref": "#/x-a/A"}}),
        )
    }

    /// A root object with `x-a` and `x-b` (in that order, or `x-b` first) and `properties`.
    fn root_with_unknown_keywords(
        x_b_first: bool,
        [x_a, x_b]: [serde_json::Value; 2],
        properties: serde_json::Value,
    ) -> serde_json::Value {
        let mut root: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        if x_b_first {
            root.insert("x-b".to_string(), x_b);
            root.insert("x-a".to_string(), x_a);
        } else {
            root.insert("x-a".to_string(), x_a);
            root.insert("x-b".to_string(), x_b);
        }
        root.insert("properties".to_string(), properties);
        serde_json::Value::Object(root)
    }

    #[test]
    fn a_ref_inside_an_entered_keyword_enters_another_on_every_target() {
        let expected: [Vec<UnknownKeywordOutcome>; 2] = [
            agreeing_outcomes(&[true, false, false]),
            agreeing_outcomes(&[true, false, false]),
        ];
        let actual: [Vec<UnknownKeywordOutcome>; 2] = [true, false].map(|x_b_first: bool| {
            root_outcomes(
                &ref_chain_through_unknown_keywords(x_b_first),
                &tuple_instances(),
            )
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_document_converts_a_keyword_a_ref_inside_an_entered_one_enters() {
        let converted: Option<serde_json::Value> = Some(serde_json::json!({"B": {
            "id": "https://example.com/b",
            "items": [{"type": "string"}],
            "additionalItems": false
        }}));
        let expected: [Option<serde_json::Value>; 2] = [converted.clone(), converted];
        let actual: [Option<serde_json::Value>; 2] = [true, false].map(|x_b_first: bool| {
            root_document(
                TargetDialect::Draft04,
                &ref_chain_through_unknown_keywords(x_b_first),
            )
            .ok()
            .and_then(|document: serde_json::Value| document.get("x-b").cloned())
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_keyword_a_ref_inside_an_entered_one_enters_is_unrepresentable_in_openapi_30() {
        let unrepresentable = |keyword: &str| ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::OpenApi30,
            keyword: keyword.to_string(),
            pointer: "/x-b/B".to_string(),
        };
        let errors: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable("prefixItems"), unrepresentable("$id")]);
        let expected: [Result<serde_json::Value, Vec<ReverseCodeGenError>>; 2] =
            [errors.clone(), errors];
        let actual: [Result<serde_json::Value, Vec<ReverseCodeGenError>>; 2] =
            [true, false].map(|x_b_first: bool| {
                root_document(
                    TargetDialect::OpenApi30,
                    &ref_chain_through_unknown_keywords(x_b_first),
                )
            });
        assert_eq!(expected, actual);
    }

    /// `g` enters `x-b`; the ref naming `x-b/F` sits in `x-a`, entered by `a`, so it is known
    /// only once `x-a` is read, whichever keyword comes first.
    fn boolean_named_from_an_entered_keyword(x_b_first: bool) -> serde_json::Value {
        root_with_unknown_keywords(
            x_b_first,
            [
                serde_json::json!({"A": {"$ref": "#/x-b/F"}}),
                serde_json::json!({"F": false, "G": {"type": "string"}}),
            ],
            serde_json::json!({"a": {"$ref": "#/x-a/A"}, "g": {"$ref": "#/x-b/G"}}),
        )
    }

    #[test]
    fn a_boolean_named_from_an_entered_keyword_keeps_its_verdicts_on_every_target() {
        let expected: [Vec<UnknownKeywordOutcome>; 2] = [
            agreeing_outcomes(&[false, true, false]),
            agreeing_outcomes(&[false, true, false]),
        ];
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"a": 1}),
            serde_json::json!({"g": "s"}),
            serde_json::json!({"g": 1}),
        ];
        let actual: [Vec<UnknownKeywordOutcome>; 2] = [true, false].map(|x_b_first: bool| {
            root_outcomes(
                &boolean_named_from_an_entered_keyword(x_b_first),
                &instances,
            )
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_draft_04_document_converts_a_boolean_named_from_an_entered_keyword() {
        let converted: Option<serde_json::Value> =
            Some(serde_json::json!({"F": {"not": {}}, "G": {"type": "string"}}));
        let expected: [Option<serde_json::Value>; 2] = [converted.clone(), converted];
        let actual: [Option<serde_json::Value>; 2] = [true, false].map(|x_b_first: bool| {
            root_document(
                TargetDialect::Draft04,
                &boolean_named_from_an_entered_keyword(x_b_first),
            )
            .ok()
            .and_then(|document: serde_json::Value| document.get("x-b").cloned())
        });
        assert_eq!(expected, actual);
    }

    /// `a` names the boolean value of `x-f` and `b` that of `x-t`; no ref names `x-u`.
    fn booleans_as_unknown_keywords() -> serde_json::Value {
        serde_json::json!({
            "x-f": false,
            "x-t": true,
            "x-u": false,
            "properties": {"a": {"$ref": "#/x-f"}, "b": {"$ref": "#/x-t"}}
        })
    }

    #[test]
    fn a_boolean_an_unknown_keyword_holds_keeps_its_verdicts_on_every_target() {
        let expected: Vec<UnknownKeywordOutcome> = agreeing_outcomes(&[false, true, true]);
        let actual: Vec<UnknownKeywordOutcome> = unknown_keyword_outcomes(
            &booleans_as_unknown_keywords(),
            &[
                serde_json::json!({"a": 1}),
                serde_json::json!({"b": 1}),
                serde_json::json!({}),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// Draft 4 and `OpenAPI` 3.0 write a boolean a ref names as a schema object, and keep one
    /// no ref names; every other target keeps both.
    #[test]
    fn a_boolean_an_unknown_keyword_holds_becomes_a_schema_object_where_a_ref_names_it() {
        let converted: Vec<serde_json::Value> = vec![
            serde_json::json!({"not": {}}),
            serde_json::json!({}),
            serde_json::json!(false),
        ];
        let kept: Vec<serde_json::Value> = vec![
            serde_json::json!(false),
            serde_json::json!(true),
            serde_json::json!(false),
        ];
        let expected: Vec<Vec<serde_json::Value>> = EVERY_UNKNOWN_KEYWORD_TARGET
            .iter()
            .map(|dialect: &TargetDialect| match dialect {
                TargetDialect::Draft04 | TargetDialect::OpenApi30 => converted.clone(),
                _ => kept.clone(),
            })
            .collect();
        let actual: Vec<Vec<serde_json::Value>> = EVERY_UNKNOWN_KEYWORD_TARGET
            .iter()
            .map(|dialect: &TargetDialect| {
                let document: serde_json::Value =
                    inlined_beside_root_property(*dialect, booleans_as_unknown_keywords())
                        .to_value();
                ["x-f", "x-t", "x-u"]
                    .iter()
                    .map(|key: &&str| find_key(&document, key).unwrap_or_default())
                    .collect()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// An error's pointer names the upgraded 2020-12 form: under its own `$schema`, a 2019-09
    /// `items: [..]` entry is reported under `/prefixItems`.
    #[test]
    fn an_unrepresentable_recursive_ref_in_an_items_array_is_reported_under_prefix_items() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable_on_2019_09(
                "$recursiveRef",
                "/prefixItems/0",
            )]);
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            inlined_for_2019_09(serde_json::json!({
                "$schema": SCHEMA_2019_09,
                "$recursiveAnchor": true,
                "$defs": {"A": {"$recursiveAnchor": true, "type": "string"}},
                "items": [{"$recursiveRef": "#/$defs/A"}]
            }));
        assert_eq!(expected, actual);
    }

    /// Without the anchor on the root, a ref out of the document never ends at the root.
    #[test]
    fn an_unanchored_root_beside_a_ref_out_of_the_document_is_representable() {
        let expected: Option<Vec<ReverseCodeGenError>> = None;
        let actual: Option<Vec<ReverseCodeGenError>> = inlined_for_2019_09(serde_json::json!({
            "properties": {"next": {"$recursiveRef": "#"}, "x": {"$ref": "https://example.com/x"}}
        }))
        .err();
        assert_eq!(expected, actual);
    }

    /// Inlining an equal standalone again reuses the first inlining and reports nothing new.
    #[test]
    fn inlining_an_unrepresentable_recursive_ref_twice_reports_it_once() {
        let standalone: serde_json::Value = serde_json::json!({
            "$recursiveAnchor": true,
            "$defs": {"A": {"$recursiveAnchor": true, "type": "string"}},
            "properties": {"next": {"$recursiveRef": "#/$defs/A"}}
        });
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![unrepresentable_on_2019_09(
                "$recursiveRef",
                "/properties/next",
            )]);
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909));
        let [first, second]: [JsonSchema; 2] = [(), ()].map(|()| {
            generator
                .inline_subschema(serde_json::from_value(standalone.clone()).expect("a schema"))
        });
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> = generator
            .into_root_schema(object_schema(&[("s", first), ("t", second)]))
            .map(|generated: GeneratedSchema| generated.to_value());
        assert_eq!(expected, actual);
    }

    /// Two equal dynamic standalones become one `Inlined` definition both use.
    #[test]
    fn inlining_a_dynamic_recursive_ref_twice_shares_one_definition() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2019_09,
            "type": "object",
            "$defs": {"Inlined": {
                "$recursiveAnchor": true,
                "properties": {"v": {"type": "string"}, "next": {"$ref": "#/$defs/Inlined"}}
            }},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}, "t": {"$ref": "#/$defs/Inlined"}}
        });
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909));
        let [first, second]: [JsonSchema; 2] = [(), ()].map(|()| {
            generator.inline_subschema(
                serde_json::from_value(dynamic_recursive_standalone()).expect("a schema"),
            )
        });
        let actual: serde_json::Value = generator
            .into_root_schema(object_schema(&[("s", first), ("t", second)]))
            .expect("generated")
            .to_value();
        assert_eq!(expected, actual);
    }

    /// Off 2019-09, `$recursiveRef` and `$recursiveAnchor` are no keywords, so a ref with no
    /// defined target there is no error and the standalone, the model and the document agree.
    #[test]
    fn a_recursive_ref_to_an_anchored_entry_off_2019_09_keeps_the_standalones_verdicts() {
        let standalone: serde_json::Value = serde_json::json!({
            "$recursiveAnchor": true,
            "$defs": {"A": {"$recursiveAnchor": true, "type": "string"}},
            "properties": {"next": {"$recursiveRef": "#/$defs/A"}}
        });
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"next": 1}),
            serde_json::json!({"next": "x"}),
        ];
        let expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![true, true]; 3]; 5];
        let actual: Vec<Vec<Vec<bool>>> = VERDICT_TARGETS[1..]
            .iter()
            .map(|(dialect, schema_uri, _)| {
                standalone_model_and_document_verdicts(
                    *dialect,
                    schema_uri,
                    &standalone,
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// A `$recursiveRef` the inlining does not rewrite (a plain name, a pointer it does not
    /// follow) that points at nothing in the document dangles exactly as the `$ref` does, so
    /// the model holds it as one.
    #[test]
    fn inline_subschema_writes_a_recursive_ref_to_nothing_in_the_document_as_a_ref() {
        let standalones: [serde_json::Value; 2] = [
            serde_json::json!({"properties": {"x": {"$recursiveRef": "#node"}}}),
            serde_json::json!({"properties": {"x": {"$recursiveRef": "#/$defs"}}}),
        ];
        let expected: Vec<[serde_json::Value; 2]> = ["#node", "#/$defs"]
            .iter()
            .map(|reference: &&str| {
                [SCHEMA_2020_12, SCHEMA_2019_09].map(|uri: &str| {
                    serde_json::json!({
                        "$schema": uri,
                        "type": "object",
                        "properties": {
                            "a": {"type": "integer"},
                            "s": {"properties": {"x": {"$ref": reference}}}
                        }
                    })
                })
            })
            .collect();
        let actual: Vec<[serde_json::Value; 2]> = standalones
            .into_iter()
            .map(|standalone: serde_json::Value| {
                inlined_dynamic(TargetDialect::Draft201909, standalone)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_rewritten_recursive_ref_to_nothing_as_a_ref() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2019_09,
            &serde_json::json!({"Inlined": {
                "properties": {"x": {"$ref": "#/$defs/Inlined/properties/missing"}}
            }}),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft201909,
            serde_json::json!({"properties": {"x": {"$recursiveRef": "#/properties/missing"}}}),
        );
        assert_eq!(expected, actual);
    }

    /// A nested resource is kept whole, and its unanchored root is a `$recursiveRef`'s target
    /// wherever the document is entered, so the model holds the ref as a `$ref`.
    #[test]
    fn inline_subschema_writes_a_static_recursive_ref_inside_a_nested_resource_as_a_ref() {
        let resource: serde_json::Value = serde_json::json!({
            "$id": "https://example.com/r",
            "properties": {"next": {"$recursiveRef": "#"}}
        });
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2019_09,
            &serde_json::json!({"R": {
                "$id": "https://example.com/r",
                "properties": {"next": {"$ref": "#"}}
            }}),
            &serde_json::json!({"properties": {"x": {"$ref": "#/$defs/R"}}}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft201909,
            serde_json::json!({
                "$defs": {"R": resource},
                "properties": {"x": {"$ref": "#/$defs/R"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    /// The verdicts of `root` (with `$schema` `schema_uri`) on `instances`, then those of the
    /// model and the document generated from it as a hand-written root for `dialect`.
    fn hand_written_root_verdicts(
        dialect: TargetDialect,
        schema_uri: &str,
        root: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<Vec<bool>> {
        let mut own: serde_json::Value = root.clone();
        own["$schema"] = serde_json::Value::String(schema_uri.to_string());
        let generated: GeneratedSchema = SchemaGenerator::new(settings_for(dialect))
            .into_root_schema(serde_json::from_value(root.clone()).expect("a schema"))
            .expect("generated");
        let mut verdicts: Vec<Vec<bool>> = vec![
            instances
                .iter()
                .map(|instance: &serde_json::Value| instance_is_valid(&own, instance))
                .collect(),
        ];
        verdicts.extend(model_and_document_verdicts(&generated, instances));
        verdicts
    }

    /// The verdicts on every target of `standalone` inlined beside a root property, of the
    /// model and of the document: `on_2019_09` on 2019-09, where `$recursiveRef` is a keyword,
    /// `elsewhere` on the other targets.
    fn standalone_verdicts_on_every_target(
        standalone: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<Vec<Vec<bool>>> {
        VERDICT_TARGETS
            .iter()
            .map(|(dialect, schema_uri, _)| {
                standalone_model_and_document_verdicts(*dialect, schema_uri, standalone, instances)
            })
            .collect()
    }

    /// The verdicts [`standalone_verdicts_on_every_target`] and
    /// [`hand_written_root_verdicts_on_every_target`] expect when all three agree: `on_2019_09`
    /// on 2019-09 and `elsewhere` on the other targets.
    fn agreeing_verdicts(on_2019_09: &[bool], elsewhere: &[bool]) -> Vec<Vec<Vec<bool>>> {
        VERDICT_TARGETS
            .iter()
            .map(|(_, _, is_2019_09)| {
                let row: &[bool] = if *is_2019_09 { on_2019_09 } else { elsewhere };
                vec![row.to_vec(); 3]
            })
            .collect()
    }

    /// [`hand_written_root_verdicts`] on every target.
    fn hand_written_root_verdicts_on_every_target(
        root: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<Vec<Vec<bool>>> {
        VERDICT_TARGETS
            .iter()
            .map(|(dialect, schema_uri, _)| {
                hand_written_root_verdicts(*dialect, schema_uri, root, instances)
            })
            .collect()
    }

    /// Instances of a node whose `v` is a string and whose `next` is a node: a bad `next`, a
    /// good one, and no `next`.
    fn node_instances() -> [serde_json::Value; 3] {
        [
            serde_json::json!({"next": {"v": 1}}),
            serde_json::json!({"next": {"v": "x"}}),
            serde_json::json!({"v": "x"}),
        ]
    }

    /// A node schema (`v` a string, `next` the `$recursiveRef` `reference`) with `extra`
    /// keywords.
    fn recursive_node(reference: &str, extra: &serde_json::Value) -> serde_json::Value {
        let mut node: serde_json::Value = serde_json::json!({
            "properties": {"v": {"type": "string"}, "next": {"$recursiveRef": reference}}
        });
        if let (serde_json::Value::Object(node), serde_json::Value::Object(extra)) =
            (&mut node, extra)
        {
            node.extend(extra.clone());
        }
        node
    }

    #[test]
    fn an_inlined_nested_resource_with_a_recursive_ref_to_its_root_keeps_the_standalones_verdicts()
    {
        let standalone: serde_json::Value = serde_json::json!({
            "$defs": {"R": recursive_node("#", &serde_json::json!({"$id": "https://example.com/r"}))},
            "$ref": "#/$defs/R"
        });
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            standalone_verdicts_on_every_target(&standalone, &node_instances());
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_nested_resource_under_definitions_with_a_recursive_ref_to_its_root_keeps_the_standalones_verdicts()
     {
        let standalone: serde_json::Value = serde_json::json!({
            "definitions": {
                "R": recursive_node("#", &serde_json::json!({"$id": "https://example.com/r"}))
            },
            "$ref": "#/definitions/R"
        });
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            standalone_verdicts_on_every_target(&standalone, &node_instances());
        assert_eq!(expected, actual);
    }

    /// The nested resource has `"$recursiveAnchor": true`, but no other resource root in the
    /// document does, so the dynamic scope still ends at it.
    #[test]
    fn an_inlined_anchored_nested_resource_with_a_recursive_ref_to_its_root_keeps_the_standalones_verdicts()
     {
        let standalone: serde_json::Value = serde_json::json!({
            "$defs": {"R": recursive_node(
                "#",
                &serde_json::json!({"$id": "https://example.com/r", "$recursiveAnchor": true})
            )},
            "$ref": "#/$defs/R"
        });
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            standalone_verdicts_on_every_target(&standalone, &node_instances());
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_recursive_ref_to_a_plain_name_keeps_the_standalones_verdicts() {
        let standalone: serde_json::Value = serde_json::json!({
            "$defs": {"N": recursive_node("#node", &serde_json::json!({"$anchor": "node"}))},
            "$ref": "#/$defs/N"
        });
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            standalone_verdicts_on_every_target(&standalone, &node_instances());
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_recursive_ref_to_an_anchored_plain_name_keeps_the_standalones_verdicts() {
        let standalone: serde_json::Value = serde_json::json!({
            "$defs": {"N": recursive_node(
                "#node",
                &serde_json::json!({"$anchor": "node", "$recursiveAnchor": true})
            )},
            "$ref": "#/$defs/N"
        });
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            standalone_verdicts_on_every_target(&standalone, &node_instances());
        assert_eq!(expected, actual);
    }

    /// The verdicts on every target of `standalone` inlined as the property `s` of `root`: the
    /// standalone's own, then the model's and the document's, as
    /// [`standalone_model_and_document_verdicts`] gives them.
    fn standalone_under_root_verdicts_on_every_target(
        root: &serde_json::Value,
        standalone: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<Vec<Vec<bool>>> {
        let wrapped: Vec<serde_json::Value> = instances
            .iter()
            .map(|instance: &serde_json::Value| serde_json::json!({"s": instance}))
            .collect();
        VERDICT_TARGETS
            .iter()
            .map(|(dialect, schema_uri, _)| {
                let mut own: serde_json::Value = standalone.clone();
                own["$schema"] = serde_json::Value::String((*schema_uri).to_string());
                let generated: GeneratedSchema = generated_result_with_inlined(
                    settings_for(*dialect),
                    standalone.clone(),
                    root.clone(),
                )
                .expect("generated");
                let mut verdicts: Vec<Vec<bool>> = vec![
                    instances
                        .iter()
                        .map(|instance: &serde_json::Value| instance_is_valid(&own, instance))
                        .collect(),
                ];
                verdicts.extend(model_and_document_verdicts(&generated, &wrapped));
                verdicts
            })
            .collect()
    }

    /// Review of #379: a root `$id` is the base URI of the definitions too, so a definition
    /// without `$id` is in the root's resource and its `$recursiveRef` is still settled, under
    /// an absolute and a relative root `$id`, to a plain name and to a pointer.
    #[test]
    fn an_inlined_recursive_ref_under_a_root_with_an_id_keeps_the_standalones_verdicts() {
        let roots: [serde_json::Value; 2] = [
            serde_json::json!({"$id": "https://example.com/root"}),
            serde_json::json!({"$id": "root.json"}),
        ];
        let standalones: [serde_json::Value; 2] = [
            serde_json::json!({
                "$defs": {"N": recursive_node("#node", &serde_json::json!({"$anchor": "node"}))},
                "$ref": "#/$defs/N"
            }),
            serde_json::json!({
                "$defs": {"N": recursive_node("#/$defs/N", &serde_json::json!({}))},
                "$ref": "#/$defs/N"
            }),
        ];
        let cases: Vec<(&serde_json::Value, &serde_json::Value)> = roots
            .iter()
            .flat_map(|root: &serde_json::Value| {
                standalones
                    .iter()
                    .map(move |standalone: &serde_json::Value| (root, standalone))
            })
            .collect();
        let expected: Vec<Vec<Vec<Vec<bool>>>> =
            vec![agreeing_verdicts(&[false, true, true], &[true, true, true]); cases.len()];
        let actual: Vec<Vec<Vec<Vec<bool>>>> = cases
            .into_iter()
            .map(|(root, standalone)| {
                standalone_under_root_verdicts_on_every_target(root, standalone, &node_instances())
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Review of #379: a hand-written root with an absolute or a relative `$id` and a
    /// `$recursiveRef` in a definition without `$id`.
    #[test]
    fn a_hand_written_root_with_an_id_and_a_recursive_ref_in_a_definition_keeps_its_verdicts() {
        let roots: Vec<serde_json::Value> = ["https://example.com/root", "root.json"]
            .iter()
            .map(|id: &&str| {
                serde_json::json!({
                    "$id": id,
                    "$defs": {"N": recursive_node("#/$defs/N", &serde_json::json!({}))},
                    "properties": {"n": {"$ref": "#/$defs/N"}}
                })
            })
            .collect();
        let instances: Vec<serde_json::Value> = node_instances()
            .into_iter()
            .map(|node: serde_json::Value| serde_json::json!({"n": node}))
            .collect();
        let expected: Vec<Vec<Vec<Vec<bool>>>> =
            vec![agreeing_verdicts(&[false, true, true], &[true, true, true]); roots.len()];
        let actual: Vec<Vec<Vec<Vec<bool>>>> = roots
            .iter()
            .map(|root: &serde_json::Value| {
                hand_written_root_verdicts_on_every_target(root, &instances)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Review of #379: `$recursiveAnchor` is no keyword in an embedded draft-07 resource, so a
    /// `$recursiveRef` to it is static, whether the root has the anchor or not, and the model
    /// writes it as a `$ref`.
    #[test]
    fn a_recursive_ref_to_an_embedded_draft_07_resource_with_the_anchor_keeps_its_verdicts() {
        let resource: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/r",
            "$recursiveAnchor": true,
            "properties": {"v": {"type": "string"}}
        });
        let roots: Vec<serde_json::Value> = [true, false]
            .iter()
            .map(|anchored: &bool| {
                serde_json::json!({
                    "$recursiveAnchor": anchored,
                    "properties": {"n": {"$recursiveRef": "https://example.com/r"}},
                    "$defs": {"R": resource}
                })
            })
            .collect();
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"n": {"v": 1}}),
            serde_json::json!({"n": {"v": "x"}}),
        ];
        let expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![false, true]; 3]; roots.len()];
        let actual: Vec<Vec<Vec<bool>>> = roots
            .iter()
            .map(|root: &serde_json::Value| {
                hand_written_root_verdicts(
                    TargetDialect::Draft201909,
                    SCHEMA_2019_09,
                    root,
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Review of #379: an embedded draft-07 resource root with `"$recursiveAnchor": true` is
    /// no anchored resource root, so it leaves the anchored nested resource the only one that
    /// can end the dynamic scope, and the `$recursiveRef` to it is still settled.
    #[test]
    fn an_embedded_draft_07_resource_with_the_anchor_leaves_a_recursive_ref_settled() {
        let root: serde_json::Value = serde_json::json!({
            "$defs": {
                "R": recursive_node(
                    "#",
                    &serde_json::json!({"$id": "https://example.com/r", "$recursiveAnchor": true})
                ),
                "S": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "https://example.com/s",
                    "$recursiveAnchor": true
                }
            },
            "properties": {"r": {"$ref": "#/$defs/R"}}
        });
        let instances: Vec<serde_json::Value> = node_instances()
            .into_iter()
            .map(|node: serde_json::Value| serde_json::json!({"r": node}))
            .collect();
        let expected: Vec<Vec<bool>> = vec![vec![false, true, true]; 3];
        let actual: Vec<Vec<bool>> = hand_written_root_verdicts(
            TargetDialect::Draft201909,
            SCHEMA_2019_09,
            &root,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    /// Beside a `$ref`, the `$recursiveRef` the model holds as a `$ref` goes into `allOf`, so
    /// both still apply.
    #[test]
    fn an_inlined_recursive_ref_beside_a_ref_in_a_nested_resource_keeps_the_standalones_verdicts() {
        let standalone: serde_json::Value = serde_json::json!({
            "$defs": {"R": {
                "$id": "https://example.com/r",
                "$defs": {"object": {"type": "object"}},
                "properties": {
                    "v": {"type": "string"},
                    "next": {"$ref": "#/$defs/object", "$recursiveRef": "#"}
                }
            }},
            "$ref": "#/$defs/R"
        });
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"next": {"v": 1}}),
            serde_json::json!({"next": {"v": "x"}}),
            serde_json::json!({"next": 1}),
        ];
        let expected: Vec<Vec<bool>> = vec![vec![false, true, false]; 3];
        let actual: Vec<Vec<bool>> = standalone_model_and_document_verdicts(
            TargetDialect::Draft201909,
            SCHEMA_2019_09,
            &standalone,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_hand_written_root_with_a_recursive_ref_to_itself_keeps_its_verdicts() {
        let root: serde_json::Value = recursive_node("#", &serde_json::json!({}));
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            hand_written_root_verdicts_on_every_target(&root, &node_instances());
        assert_eq!(expected, actual);
    }

    /// The anchored document root is the outermost resource, so the dynamic scope ends at it.
    #[test]
    fn an_anchored_hand_written_root_with_a_recursive_ref_to_itself_keeps_its_verdicts() {
        let root: serde_json::Value =
            recursive_node("#", &serde_json::json!({"$recursiveAnchor": true}));
        let expected: Vec<Vec<Vec<bool>>> =
            agreeing_verdicts(&[false, true, true], &[true, true, true]);
        let actual: Vec<Vec<Vec<bool>>> =
            hand_written_root_verdicts_on_every_target(&root, &node_instances());
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_hand_written_root_writes_its_static_recursive_refs_as_refs() {
        let root: serde_json::Value = serde_json::json!({
            "$recursiveAnchor": true,
            "properties": {
                "self": {"$recursiveRef": "#"},
                "both": {"$ref": "#/properties/self", "$recursiveRef": "#"},
                "list": {"$ref": "#/properties/self", "allOf": [{}], "$recursiveRef": "#"}
            }
        });
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2019_09,
            "$recursiveAnchor": true,
            "properties": {
                "self": {"$ref": "#"},
                "both": {"$ref": "#/properties/self", "allOf": [{"$ref": "#"}]},
                "list": {"$ref": "#/properties/self", "allOf": [{}, {"$ref": "#"}]}
            }
        });
        let actual: serde_json::Value =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909))
                .into_root_schema(serde_json::from_value(root).expect("a schema"))
                .expect("generated")
                .to_value();
        assert_eq!(expected, actual);
    }

    /// The anchored document root is in every dynamic scope, so a `$recursiveRef` to an
    /// anchored nested resource can end at either: the model keeps it as written.
    #[test]
    fn a_recursive_ref_to_an_anchored_resource_under_an_anchored_root_stays_as_written() {
        let resource: serde_json::Value = recursive_node(
            "#",
            &serde_json::json!({"$id": "https://example.com/r", "$recursiveAnchor": true}),
        );
        let root: serde_json::Value = serde_json::json!({
            "$recursiveAnchor": true,
            "$defs": {"R": resource},
            "properties": {"r": {"$ref": "#/$defs/R"}}
        });
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2019_09,
            "$recursiveAnchor": true,
            "$defs": {"R": resource},
            "properties": {"r": {"$ref": "#/$defs/R"}}
        });
        let actual: serde_json::Value =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909))
                .into_root_schema(serde_json::from_value(root).expect("a schema"))
                .expect("generated")
                .to_value();
        assert_eq!(expected, actual);
    }

    /// Another anchored resource root can be in the dynamic scope (when entered through it),
    /// so the `$recursiveRef` depends on the path and the model keeps it as written.
    #[test]
    fn a_recursive_ref_to_an_anchored_resource_beside_another_anchored_resource_stays_as_written() {
        let defs: serde_json::Value = serde_json::json!({
            "R": recursive_node(
                "#",
                &serde_json::json!({"$id": "https://example.com/r", "$recursiveAnchor": true})
            ),
            "S": {
                "$id": "https://example.com/s",
                "$recursiveAnchor": true,
                "properties": {"r": {"$ref": "r"}}
            }
        });
        let standalone: serde_json::Value = serde_json::json!({
            "$defs": defs,
            "anyOf": [{"$ref": "#/$defs/R"}, {"$ref": "#/$defs/S"}]
        });
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2019_09,
            &defs,
            &serde_json::json!({"anyOf": [{"$ref": "#/$defs/R"}, {"$ref": "#/$defs/S"}]}),
        );
        let actual: [serde_json::Value; 2] =
            inlined_dynamic(TargetDialect::Draft201909, standalone);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_static_recursive_ref_beside_a_fragment_only_id_as_a_ref() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2019_09,
            &serde_json::json!({"Inlined": {
                "$anchor": "frag",
                "properties": {"next": {"$ref": "#/$defs/Inlined"}}
            }}),
            &serde_json::json!({"$ref": "#/$defs/Inlined"}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft201909,
            serde_json::json!({"$id": "#frag", "properties": {"next": {"$recursiveRef": "#"}}}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_leaves_a_recursive_ref_as_an_unknown_keyword_on_2020_12() {
        let s: serde_json::Value = serde_json::json!({"properties": {"y": {"$recursiveRef": "#"}}});
        let document: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "properties": {"a": {"type": "integer"}, "s": s}
        });
        let expected: [serde_json::Value; 2] = [document.clone(), document];
        let actual: [serde_json::Value; 2] = inlined_dynamic(TargetDialect::Draft202012, s);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_a_recursive_ref_in_place_on_2020_12_and_openapi_3_1() {
        let dialects: [TargetDialect; 2] = [TargetDialect::Draft202012, TargetDialect::OpenApi31];
        let standalones: [serde_json::Value; 2] = [
            serde_json::json!({"properties": {"y": {"$recursiveRef": "#"}}}),
            serde_json::json!({"properties": {"y": {"$recursiveRef": "#/properties/z"}}}),
        ];
        let cases: Vec<(TargetDialect, serde_json::Value)> = dialects
            .iter()
            .flat_map(|dialect: &TargetDialect| {
                standalones
                    .iter()
                    .map(|standalone: &serde_json::Value| (*dialect, standalone.clone()))
            })
            .collect();
        let expected: Vec<[serde_json::Value; 2]> = cases
            .iter()
            .map(|(dialect, standalone)| {
                let in_place: JsonSchema =
                    serde_json::from_value(standalone.clone()).expect("a schema");
                model_and_document(
                    &SchemaGenerator::new(settings_for(*dialect))
                        .into_root_schema(object_schema(&[
                            ("a", integer_schema()),
                            ("s", in_place),
                        ]))
                        .expect("generated"),
                )
            })
            .collect();
        let actual: Vec<[serde_json::Value; 2]> = cases
            .into_iter()
            .map(|(dialect, standalone)| inlined_dynamic(dialect, standalone))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_recursive_ref_beside_hoisted_definitions_keeps_its_value_on_2020_12() {
        let expected: [serde_json::Value; 2] = model_and_document_for(
            SCHEMA_2020_12,
            &serde_json::json!({"A": {"type": "string"}}),
            &serde_json::json!({"properties": {"x": {"$recursiveRef": "#/definitions/A"}}}),
        );
        let actual: [serde_json::Value; 2] = inlined_dynamic(
            TargetDialect::Draft202012,
            serde_json::json!({
                "definitions": {"A": {"type": "string"}},
                "properties": {"x": {"$recursiveRef": "#/definitions/A"}}
            }),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_ref_is_unrepresentable_in_2019_09() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft201909,
                keyword: "$dynamicRef".to_string(),
                pointer: "/$defs/Inlined/properties/next".to_string(),
            }]);
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft201909));
        let inlined: JsonSchema = generator.inline_subschema(
            serde_json::from_value(serde_json::json!({
                "properties": {"next": {"$dynamicRef": "#"}}
            }))
            .expect("a schema"),
        );
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> = generator
            .into_root_schema(object_schema(&[("s", inlined)]))
            .map(|generated: GeneratedSchema| generated.to_value());
        assert_eq!(expected, actual);
    }

    #[test]
    fn inlined_dynamic_ref_is_unrepresentable_on_draft_4_7() {
        let expected: Result<serde_json::Value, Vec<ReverseCodeGenError>> =
            Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft04,
                keyword: "$dynamicRef".to_string(),
                pointer: "/properties/s/properties/next".to_string(),
            }]);
        let mut generator: SchemaGenerator =
            SchemaGenerator::new(settings_for(TargetDialect::Draft04));
        let inlined: JsonSchema = generator.inline_subschema(
            serde_json::from_value(serde_json::json!({
                "$defs": {"A": {}},
                "properties": {"next": {"$dynamicRef": "#/$defs/A"}}
            }))
            .expect("a schema"),
        );
        let actual: Result<serde_json::Value, Vec<ReverseCodeGenError>> = generator
            .into_root_schema(object_schema(&[("a", integer_schema()), ("s", inlined)]))
            .map(|generated: GeneratedSchema| generated.to_value());
        assert_eq!(expected, actual);
    }

    /// `$recursiveRef` and `$recursiveAnchor` are unknown keywords in the 2020-12 model and in
    /// drafts 6 and 7 alike, so they pass through as written.
    #[test]
    fn inlined_recursive_ref_and_anchor_pass_through_on_draft_6_7() {
        let expected: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> = vec![
            Ok(serde_json::json!({
                "$schema": "http://json-schema.org/draft-06/schema#",
                "properties": {
                    "a": {"type": "integer"},
                    "s": {
                        "$recursiveAnchor": true,
                        "properties": {"next": {"$recursiveRef": "#"}}
                    }
                },
                "type": "object"
            })),
            Ok(serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {
                    "a": {"type": "integer"},
                    "s": {"properties": {"next": {"$recursiveRef": "#"}}}
                },
                "type": "object"
            })),
        ];
        let cases: [(TargetDialect, serde_json::Value); 2] = [
            (TargetDialect::Draft06, recursive_standalone(Some(true))),
            (TargetDialect::Draft07, recursive_standalone(None)),
        ];
        let actual: Vec<Result<serde_json::Value, Vec<ReverseCodeGenError>>> = cases
            .into_iter()
            .map(|(dialect, standalone)| {
                let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
                let inlined: JsonSchema = generator
                    .inline_subschema(serde_json::from_value(standalone).expect("a schema"));
                generator
                    .into_root_schema(object_schema(&[("a", integer_schema()), ("s", inlined)]))
                    .map(|generated: GeneratedSchema| generated.to_value())
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- Inlined `$dynamicAnchor`s and other resources' `$dynamicRef`s ---

    /// A standalone resource whose `next` is a `$dynamicRef` to its own `$dynamicAnchor`
    /// `node`, an object: valid standalone for `{"next": {}}`, invalid for `{"next": 1}`.
    fn dynamic_resource(id: &str) -> serde_json::Value {
        serde_json::json!({
            "$id": id,
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {"next": {"$dynamicRef": "#node"}}
        })
    }

    /// A standalone schema without `$id` that declares the `$dynamicAnchor` `node` on an integer.
    fn integer_with_dynamic_anchor() -> serde_json::Value {
        serde_json::json!({"$dynamicAnchor": "node", "type": "integer"})
    }

    /// A standalone schema without `$id` whose nested resource `c` resolves its `$dynamicRef`
    /// `#node` through the standalone root's `$dynamicAnchor` (the outermost one): standalone,
    /// `{"c": {"next": {}}}` is valid and `{"c": {"next": 1}}` is not.
    fn extended_by_a_nested_resource() -> serde_json::Value {
        serde_json::json!({
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {"c": {
                "$id": "https://c.example/c",
                "$dynamicAnchor": "node",
                "properties": {"next": {"$dynamicRef": "#node"}}
            }}
        })
    }

    /// A schema that refers outside the document, to a resource whose `$dynamicRef` may resolve
    /// to any `$dynamicAnchor` of the document root.
    fn remote_ref() -> serde_json::Value {
        serde_json::json!({"$ref": "https://r.example/r"})
    }

    /// The document generated on `dialect` whose root object has one property per standalone
    /// schema, each inlined in order.
    fn inlined_as_properties(
        dialect: TargetDialect,
        standalones: &[(&str, serde_json::Value)],
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::new(settings_for(dialect));
        let properties: Vec<(&str, JsonSchema)> = standalones
            .iter()
            .map(|(name, standalone)| {
                let schema: JsonSchema =
                    serde_json::from_value(standalone.clone()).expect("a schema");
                (*name, generator.inline_subschema(schema))
            })
            .collect();
        generator.into_root_schema(object_schema(&properties))
    }

    /// The document generated on 2020-12 whose root has property `t`, a resource
    /// `https://t.example/t` whose property `s` is the standalone `s`, and, given `e`, property
    /// `e`, the standalone `e`.
    fn inlined_into_a_resource(
        e: Option<serde_json::Value>,
        s: serde_json::Value,
    ) -> GeneratedSchemaResult {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let e: Option<JsonSchema> = e.map(|e: serde_json::Value| {
            generator.inline_subschema(serde_json::from_value(e).expect("a schema"))
        });
        let t: JsonSchema =
            generator.resource_subschema("t::T", "T", "https://t.example/t", |generator| {
                let s: JsonSchema =
                    generator.inline_subschema(serde_json::from_value(s).expect("a schema"));
                JsonSchema {
                    id: Some("https://t.example/t".to_string()),
                    ..object_schema(&[("s", s)])
                }
            });
        let mut properties: Vec<(&str, JsonSchema)> = vec![("t", t)];
        properties.extend(e.map(|e: JsonSchema| ("e", e)));
        generator.into_root_schema(object_schema(&properties))
    }

    fn issue_instances() -> [serde_json::Value; 4] {
        [
            serde_json::json!({"e": {"next": {}}}),
            serde_json::json!({"e": {"next": 1}}),
            serde_json::json!({"s": 1}),
            serde_json::json!({"s": "x"}),
        ]
    }

    #[test]
    fn an_inlined_dynamic_anchor_leaves_another_resources_dynamic_ref_alone() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    ("e", dynamic_resource("https://e.example/e")),
                    ("s", integer_with_dynamic_anchor()),
                ],
            )
            .expect("generated"),
            &issue_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_anchor_leaves_another_resources_dynamic_ref_alone_on_openapi_3_1() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::OpenApi31,
                &[
                    ("e", dynamic_resource("https://e.example/e")),
                    ("s", integer_with_dynamic_anchor()),
                ],
            )
            .expect("generated"),
            &issue_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_anchor_another_resources_dynamic_ref_would_resolve_to_is_an_anchor() {
        let e: serde_json::Value = dynamic_resource("https://e.example/e");
        let expected: [serde_json::Value; 2] = [SCHEMA_2020_12; 2].map(|uri: &str| {
            serde_json::json!({
                "$schema": uri,
                "type": "object",
                "$defs": {"Inlined": {"$anchor": "node", "type": "integer"}},
                "properties": {"e": e, "s": {"$ref": "#/$defs/Inlined"}}
            })
        });
        let actual: [serde_json::Value; 2] = model_and_document(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[("e", e.clone()), ("s", integer_with_dynamic_anchor())],
            )
            .expect("generated"),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inlined_dynamic_anchors_leave_several_resources_sharing_the_name_alone() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    ("e", dynamic_resource("https://e.example/e")),
                    ("f", dynamic_resource("https://f.example/f")),
                    ("s", integer_with_dynamic_anchor()),
                ],
            )
            .expect("generated"),
            &[
                serde_json::json!({"e": {"next": {}}}),
                serde_json::json!({"e": {"next": 1}}),
                serde_json::json!({"f": {"next": {"next": {}}}}),
                serde_json::json!({"f": {"next": "x"}}),
                serde_json::json!({"s": 1}),
                serde_json::json!({"s": "x"}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inlined_dynamic_anchors_two_standalones_share_are_one_duplicate_anchor() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#/$defs/Inlined0".to_string(),
            second: "#/$defs/Inlined1".to_string(),
            anchor: "node".to_string(),
        }]);
        let actual: GeneratedSchemaResult = inlined_as_properties(
            TargetDialect::Draft202012,
            &[
                ("s", integer_with_dynamic_anchor()),
                (
                    "u",
                    serde_json::json!({"$dynamicAnchor": "node", "type": "string"}),
                ),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_writes_captured_dynamic_anchors_in_hoisted_entries_and_subschemas_as_anchors()
     {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "type": "object",
            "$defs": {
                "A": {"$anchor": "a", "type": "string"},
                "B": {"$anchor": "b", "type": "integer"},
                "Inlined": {
                    "properties": {
                        "x": {"$ref": "#/$defs/A"},
                        "y": {"$ref": "#/$defs/B"},
                        "z": {"$anchor": "c"}
                    },
                    "prefixItems": [{"$anchor": "d"}]
                }
            },
            "properties": {"r": remote_ref(), "s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = inlined_as_properties(
            TargetDialect::Draft202012,
            &[
                ("r", remote_ref()),
                (
                    "s",
                    serde_json::json!({
                        "$defs": {"A": {"$dynamicAnchor": "a", "type": "string"}},
                        "definitions": {"B": {"$dynamicAnchor": "b", "type": "integer"}},
                        "properties": {
                            "x": {"$ref": "#/$defs/A"},
                            "y": {"$ref": "#/definitions/B"},
                            "z": {"$dynamicAnchor": "c"}
                        },
                        "prefixItems": [{"$dynamicAnchor": "d"}]
                    }),
                ),
            ],
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_drops_a_captured_dynamic_anchor_beside_an_anchor_of_its_name() {
        let expected: serde_json::Value = serde_json::json!({"$anchor": "a", "type": "string"});
        let actual: serde_json::Value = inlined_as_properties(
            TargetDialect::Draft202012,
            &[
                ("r", remote_ref()),
                (
                    "s",
                    serde_json::json!({"$anchor": "a", "$dynamicAnchor": "a", "type": "string"}),
                ),
            ],
        )
        .expect("generated")
        .to_value()["$defs"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_dynamic_anchor_beside_an_anchor_or_fragment_id_of_another_name() {
        let expected: Vec<serde_json::Value> = vec![
            serde_json::json!({"$anchor": "b", "$dynamicAnchor": "a", "type": "string"}),
            serde_json::json!({"$anchor": "b", "$dynamicAnchor": "a", "type": "string"}),
        ];
        let actual: Vec<serde_json::Value> = [
            serde_json::json!({"$anchor": "b", "$dynamicAnchor": "a", "type": "string"}),
            serde_json::json!({"$id": "#b", "$dynamicAnchor": "a", "type": "string"}),
        ]
        .into_iter()
        .map(|standalone: serde_json::Value| {
            inlined_as_properties(TargetDialect::Draft202012, &[("s", standalone)])
                .expect("generated")
                .to_value()["$defs"]["Inlined"]
                .clone()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_another_resource_declares_without_a_dynamic_ref_is_kept() {
        let expected: serde_json::Value =
            serde_json::json!({"$anchor": "b", "$dynamicAnchor": "a", "type": "string"});
        let actual: serde_json::Value = inlined_as_properties(
            TargetDialect::Draft202012,
            &[
                (
                    "e",
                    serde_json::json!({
                        "$id": "https://e.example/e",
                        "$dynamicAnchor": "a",
                        "type": "integer"
                    }),
                ),
                (
                    "s",
                    serde_json::json!({"$anchor": "b", "$dynamicAnchor": "a", "type": "string"}),
                ),
            ],
        )
        .expect("generated")
        .to_value()["$defs"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_another_resource_declares_without_a_dynamic_ref_keeps_the_verdicts() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    (
                        "e",
                        serde_json::json!({
                            "$id": "https://e.example/e",
                            "$dynamicAnchor": "a",
                            "type": "integer"
                        }),
                    ),
                    (
                        "s",
                        serde_json::json!({
                            "$anchor": "b",
                            "$dynamicAnchor": "a",
                            "type": "string"
                        }),
                    ),
                ],
            )
            .expect("generated"),
            &[
                serde_json::json!({"e": 1}),
                serde_json::json!({"e": "x"}),
                serde_json::json!({"s": "x"}),
                serde_json::json!({"s": 1}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_captured_dynamic_anchor_beside_an_anchor_or_fragment_id_of_another_name_is_wrapped() {
        let expected: Vec<serde_json::Value> = vec![
            serde_json::json!({"$anchor": "a", "allOf": [{"$anchor": "b", "type": "string"}]}),
            serde_json::json!({"$anchor": "a", "allOf": [{"$anchor": "b", "type": "string"}]}),
        ];
        let actual: Vec<serde_json::Value> = [
            serde_json::json!({"$anchor": "b", "$dynamicAnchor": "a", "type": "string"}),
            serde_json::json!({"$id": "#b", "$dynamicAnchor": "a", "type": "string"}),
        ]
        .into_iter()
        .map(|standalone: serde_json::Value| {
            inlined_as_properties(
                TargetDialect::Draft202012,
                &[("r", remote_ref()), ("s", standalone)],
            )
            .expect("generated")
            .to_value()["$defs"]["Inlined"]
                .clone()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_wrapped_dynamic_anchor_moves_the_pointer_refs_into_its_schema() {
        let expected: serde_json::Value = serde_json::json!({
            "$anchor": "a",
            "allOf": [{
                "$anchor": "b",
                "properties": {
                    "x": {"type": "string"},
                    "y": {"$ref": "#/$defs/Inlined/allOf/0/properties/x"}
                }
            }]
        });
        let actual: serde_json::Value = inlined_as_properties(
            TargetDialect::Draft202012,
            &[
                ("r", remote_ref()),
                (
                    "s",
                    serde_json::json!({
                        "$anchor": "b",
                        "$dynamicAnchor": "a",
                        "properties": {
                            "x": {"type": "string"},
                            "y": {"$ref": "#/properties/x"}
                        }
                    }),
                ),
            ],
        )
        .expect("generated")
        .to_value()["$defs"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_wrapped_dynamic_anchor_keeps_the_verdicts() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    ("e", dynamic_resource("https://e.example/e")),
                    (
                        "s",
                        serde_json::json!({
                            "$anchor": "b",
                            "$dynamicAnchor": "node",
                            "properties": {
                                "x": {"type": "string"},
                                "y": {"$ref": "#/properties/x"}
                            }
                        }),
                    ),
                ],
            )
            .expect("generated"),
            &[
                serde_json::json!({"e": {"next": {}}}),
                serde_json::json!({"e": {"next": 1}}),
                serde_json::json!({"s": {"y": "x"}}),
                serde_json::json!({"s": {"y": 1}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_dynamic_anchor_a_nested_resource_resolves_through() {
        let expected: serde_json::Value = serde_json::json!({
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {"c": extended_by_a_nested_resource()["properties"]["c"].clone()}
        });
        let actual: serde_json::Value = inlined_as_properties(
            TargetDialect::Draft202012,
            &[("s", extended_by_a_nested_resource())],
        )
        .expect("generated")
        .to_value()["$defs"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_kept_dynamic_anchor_keeps_the_verdicts_of_its_nested_resource() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[("s", extended_by_a_nested_resource())],
            )
            .expect("generated"),
            &[
                serde_json::json!({"s": {"c": {"next": {}}}}),
                serde_json::json!({"s": {"c": {"next": 1}}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_a_dynamic_anchor_of_a_standalone_that_refers_outside_the_document() {
        let expected: serde_json::Value = serde_json::json!({
            "$dynamicAnchor": "node",
            "$ref": "https://tree.example/tree"
        });
        let actual: serde_json::Value = inlined_as_properties(
            TargetDialect::Draft202012,
            &[(
                "s",
                serde_json::json!({
                    "$dynamicAnchor": "node",
                    "$ref": "https://tree.example/tree"
                }),
            )],
        )
        .expect("generated")
        .to_value()["$defs"]["Inlined"]
            .clone();
        assert_eq!(expected, actual);
    }

    /// A standalone schema without `$id` that declares the `$dynamicAnchor` `node` on an integer
    /// and holds the resource [`dynamic_resource`] `https://e.example/e` in its `$defs`.
    fn integer_with_dynamic_anchor_holding_a_resource() -> serde_json::Value {
        serde_json::json!({
            "$dynamicAnchor": "node",
            "type": "integer",
            "$defs": {"e": dynamic_resource("https://e.example/e")}
        })
    }

    #[test]
    fn an_inlined_dynamic_anchor_leaves_its_nested_resource_alone_where_the_document_refers_to_it()
    {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    ("e", serde_json::json!({"$ref": "https://e.example/e"})),
                    ("s", integer_with_dynamic_anchor_holding_a_resource()),
                ],
            )
            .expect("generated"),
            &issue_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_anchor_leaves_a_hand_written_resource_equal_to_its_nested_one_alone() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let s: JsonSchema = generator.inline_subschema(
            serde_json::from_value(integer_with_dynamic_anchor_holding_a_resource())
                .expect("a schema"),
        );
        let body: JsonSchema = serde_json::from_value(serde_json::json!({
            "type": "object",
            "$defs": {"e": dynamic_resource("https://e.example/e")},
            "properties": {"e": {"$ref": "#/$defs/e"}, "s": s}
        }))
        .expect("a schema");
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &generator.into_root_schema(body).expect("generated"),
            &issue_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_uri_ref_to_an_inlined_schemas_own_resource_is_no_dynamic_anchor_clash() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    ("e", dynamic_resource("https://e.example/e")),
                    (
                        "s",
                        serde_json::json!({
                            "$dynamicAnchor": "node",
                            "type": "integer",
                            "$defs": {"c": {"$id": "https://c.example/c", "minimum": 0}},
                            "allOf": [{"$ref": "https://c.example/c"}]
                        }),
                    ),
                ],
            )
            .expect("generated"),
            &issue_instances(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_anchor_its_own_resource_in_defs_resolves_through_stays_dynamic() {
        // Standalone, `c`'s `$dynamicRef` resolves to the root, which requires `k`.
        let expected: Vec<Vec<bool>> = vec![vec![false, true]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[(
                    "s",
                    serde_json::json!({
                        "$dynamicAnchor": "node",
                        "type": "object",
                        "required": ["k"],
                        "properties": {"c": {"$ref": "https://c.example/c"}},
                        "$defs": {"c": {
                            "$id": "https://c.example/c",
                            "$dynamicAnchor": "node",
                            "type": "object",
                            "properties": {"next": {"$dynamicRef": "#node"}}
                        }}
                    }),
                )],
            )
            .expect("generated"),
            &[
                serde_json::json!({"s": {"k": 1, "c": {"next": {}}}}),
                serde_json::json!({"s": {"k": 1, "c": {"next": {"k": 1}}}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_kept_dynamic_anchor_and_a_foreign_resource_declaring_it_are_a_dynamic_anchor_clash() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DynamicAnchorClash {
            anchor: "node".to_string(),
            kept: "/$defs/Inlined".to_string(),
            other: "/properties/e/properties/next".to_string(),
        }]);
        let actual: GeneratedSchemaResult = inlined_as_properties(
            TargetDialect::Draft202012,
            &[
                ("e", dynamic_resource("https://e.example/e")),
                ("s", extended_by_a_nested_resource()),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_its_nested_resource_needs_beside_a_remote_ref_is_a_dynamic_anchor_clash() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DynamicAnchorClash {
            anchor: "node".to_string(),
            kept: "/$defs/Inlined".to_string(),
            other: "/properties/r".to_string(),
        }]);
        let actual: GeneratedSchemaResult = inlined_as_properties(
            TargetDialect::Draft202012,
            &[("r", remote_ref()), ("s", extended_by_a_nested_resource())],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_kept_dynamic_anchor_is_no_clash_with_its_own_nested_resource_inlined_twice() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_as_properties(
                TargetDialect::Draft202012,
                &[
                    ("s", extended_by_a_nested_resource()),
                    ("u", extended_by_a_nested_resource()),
                ],
            )
            .expect("generated"),
            &[
                serde_json::json!({"s": {"c": {"next": {}}}}),
                serde_json::json!({"s": {"c": {"next": 1}}}),
                serde_json::json!({"u": {"c": {"next": {}}}}),
                serde_json::json!({"u": {"c": {"next": 1}}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_kept_in_a_resource_keeps_its_verdicts() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_into_a_resource(None, extended_by_a_nested_resource()).expect("generated"),
            &[
                serde_json::json!({"t": {"s": {"c": {"next": {}}}}}),
                serde_json::json!({"t": {"s": {"c": {"next": 1}}}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_kept_in_a_resource_another_resource_cannot_reach_keeps_both_verdicts() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_into_a_resource(
                Some(dynamic_resource("https://e.example/e")),
                extended_by_a_nested_resource(),
            )
            .expect("generated"),
            &[
                serde_json::json!({"e": {"next": {}}}),
                serde_json::json!({"e": {"next": 1}}),
                serde_json::json!({"t": {"s": {"c": {"next": {}}}}}),
                serde_json::json!({"t": {"s": {"c": {"next": 1}}}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    /// The verdicts on `instances` of a schema `https://x.example/x` that requires `tag` and
    /// extends, through its own `$dynamicAnchor` `node`, the schema at `reference` in the
    /// resource `embedded` (whose `$id` it is given as `id`).
    fn extension_verdicts(
        embedded: &serde_json::Value,
        id: &str,
        reference: &str,
        instances: &[serde_json::Value],
    ) -> Vec<bool> {
        let mut embedded: serde_json::Value = embedded.clone();
        embedded["$id"] = serde_json::Value::String(id.to_string());
        let extension: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2020_12,
            "$id": "https://x.example/x",
            "$dynamicAnchor": "node",
            "required": ["tag"],
            "$ref": reference,
            "$defs": {"Embedded": embedded}
        });
        instances
            .iter()
            .map(|instance: &serde_json::Value| instance_is_valid(&extension, instance))
            .collect()
    }

    #[test]
    fn a_dynamic_anchor_nothing_captures_extends_as_the_standalone_schema_does() {
        let standalone: serde_json::Value = serde_json::json!({
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {"next": {"$dynamicRef": "#node"}}
        });
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"tag": 1, "next": {}}),
            serde_json::json!({"tag": 1, "next": {"tag": 2}}),
        ];
        let generated: GeneratedSchema =
            inlined_as_properties(TargetDialect::Draft202012, &[("s", standalone.clone())])
                .expect("generated");
        let model: serde_json::Value = serde_json::to_value(generated.schema()).expect("json");
        let expected: Vec<Vec<bool>> = vec![vec![false, true]; 3];
        let actual: Vec<Vec<bool>> = vec![
            extension_verdicts(
                &standalone,
                "https://s.example/s",
                "https://s.example/s",
                &instances,
            ),
            extension_verdicts(
                &model,
                "https://d.example/d",
                "https://d.example/d#/$defs/Inlined",
                &instances,
            ),
            extension_verdicts(
                &generated.to_value(),
                "https://d.example/d",
                "https://d.example/d#/$defs/Inlined",
                &instances,
            ),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_dynamic_anchor_inlined_into_a_resource_leaves_another_resources_dynamic_ref_alone() {
        let expected: Vec<Vec<bool>> = vec![vec![true, false, true, false]; 2];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(
            &inlined_into_a_resource(
                Some(dynamic_resource("https://e.example/e")),
                integer_with_dynamic_anchor(),
            )
            .expect("generated"),
            &[
                serde_json::json!({"e": {"next": {}}}),
                serde_json::json!({"e": {"next": 1}}),
                serde_json::json!({"t": {"s": 1}}),
                serde_json::json!({"t": {"s": "x"}}),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_anchor_a_hand_written_root_already_declares_is_a_duplicate_anchor() {
        let expected: GeneratedSchemaResult = Err(vec![ReverseCodeGenError::DuplicateAnchor {
            first: "#".to_string(),
            second: "#/$defs/Inlined".to_string(),
            anchor: "node".to_string(),
        }]);
        let actual: GeneratedSchemaResult = generated_result_with_inlined(
            settings_for(TargetDialect::Draft202012),
            integer_with_dynamic_anchor(),
            serde_json::json!({"$dynamicAnchor": "node"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_dynamic_anchor_is_unrepresentable_on_2019_09() {
        let expected: GeneratedSchemaResult = Err(vec![
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft201909,
                keyword: "$dynamicAnchor".to_string(),
                pointer: "/properties/e".to_string(),
            },
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft201909,
                keyword: "$dynamicRef".to_string(),
                pointer: "/properties/e/properties/next".to_string(),
            },
            ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft201909,
                keyword: "$dynamicAnchor".to_string(),
                pointer: "/$defs/Inlined".to_string(),
            },
        ]);
        let actual: GeneratedSchemaResult = inlined_as_properties(
            TargetDialect::Draft201909,
            &[
                ("e", dynamic_resource("https://e.example/e")),
                ("s", integer_with_dynamic_anchor()),
            ],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn an_inlined_recursive_anchor_leaves_another_resources_recursive_ref_alone() {
        let e: serde_json::Value = serde_json::json!({
            "$schema": SCHEMA_2019_09,
            "$id": "https://e.example/e",
            "$recursiveAnchor": true,
            "type": "object",
            "properties": {"next": {"$recursiveRef": "#"}}
        });
        let s: serde_json::Value = serde_json::json!({"$recursiveAnchor": true, "type": "integer"});
        let expected: Vec<Vec<Vec<bool>>> = vec![vec![vec![true, false, true, false]; 2]; 2];
        let actual: Vec<Vec<Vec<bool>>> = [TargetDialect::Draft201909, TargetDialect::Draft202012]
            .into_iter()
            .map(|dialect: TargetDialect| {
                model_and_document_verdicts(
                    &inlined_as_properties(dialect, &[("e", e.clone()), ("s", s.clone())])
                        .expect("generated"),
                    &issue_instances(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    // --- What a flattened part sees of the parent's keys: counts, `required`, patterns,
    // dependencies ---

    /// The parent's own field: a required string `name`.
    const REQUIRED_NAME_FIELD: &[derive_support::FieldSpec] = &[derive_support::FieldSpec {
        required: true,
        ..optional_string_field("name")
    }];

    /// The parent's own field: an optional string `a.b`, whose key holds a regex metacharacter.
    const DOTTED_FIELD: &[derive_support::FieldSpec] = &[optional_string_field("a.b")];

    /// The inner parent's own field in [`required_name_parent_flattening_a_parent_of_one_property`]:
    /// a required string `b`.
    const REQUIRED_B_FIELD: &[derive_support::FieldSpec] = &[derive_support::FieldSpec {
        required: true,
        ..optional_string_field("b")
    }];

    /// The draft 4-7 targets, where `dependencies` is a keyword.
    const DEPENDENCIES_TARGETS: [TargetDialect; 3] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
    ];

    /// An open parent of `$fields` flattening `$schema` once, as a field that is not an `Option`.
    macro_rules! parent_of_fields_flattening {
        ($name:ident, $fields:expr, $schema:path) => {
            fn $name(generator: &mut SchemaGenerator) -> JsonSchema {
                const FLATTENS: &[derive_support::FlattenSpec] = &[derive_support::FlattenSpec {
                    field: "f",
                    schema: $schema,
                    keys: derive_support::no_keys,
                    optional: false,
                }];
                derive_support::object_schema(
                    generator,
                    &derive_support::ObjectSpec {
                        name: "T",
                        fields: $fields,
                        flattens: FLATTENS,
                        closed: false,
                    },
                )
            }
        };
    }

    /// A `$ref` alone to the entry `N` in `$defs`, a plain object requiring a string `name`.
    fn inlined_ref_to_a_required_name_entry_in_defs(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"N": {"properties": {"name": {"type": "string"}}, "required": ["name"]}},
                "$ref": "#/$defs/N"
            }),
        )
    }

    /// [`inlined_ref_to_a_required_name_entry_in_defs`] in `definitions`.
    fn inlined_ref_to_a_required_name_entry_in_definitions(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "definitions": {
                    "N": {"properties": {"name": {"type": "string"}}, "required": ["name"]}
                },
                "$ref": "#/definitions/N"
            }),
        )
    }

    /// An object of at most one property.
    fn inlined_object_of_at_most_one_property(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"type": "object", "maxProperties": 1}),
        )
    }

    /// An object of at most one property, which may be `a` (the issue's schema).
    fn inlined_at_most_one_property_beside_a(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"maxProperties": 1, "properties": {"a": {}}}),
        )
    }

    /// An object of at least one property.
    fn inlined_object_of_at_least_one_property(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"type": "object", "minProperties": 1}),
        )
    }

    /// An object whose `name` is an integer.
    fn inlined_integer_name(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"properties": {"name": {"type": "integer"}}}),
        )
    }

    /// An `allOf` of an object whose `name` and `a` are integers.
    fn inlined_all_of_integer_name_and_a(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"allOf": [{"properties": {
                "name": {"type": "integer"},
                "a": {"type": "integer"}
            }}]}),
        )
    }

    /// An optional integer field `name`.
    const OPTIONAL_INTEGER_NAME: &[derive_support::FieldSpec] =
        &[optional_field("name", integer_field_schema)];

    /// An untagged enum whose one variant is a closed struct of an optional integer `name`.
    fn untagged_enum_of_a_closed_integer_name(generator: &mut SchemaGenerator) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "V",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Struct(derive_support::ObjectSpec {
                name: "T",
                fields: OPTIONAL_INTEGER_NAME,
                flattens: &[],
                closed: true,
            }),
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Untagged {
                    one_of: false,
                    flatten_single_entry: false,
                },
                variants: VARIANTS,
                closed: true,
                flattened: true,
            },
        )
    }

    /// An `allOf` of an object requiring `name`.
    fn inlined_all_of_required_name(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"allOf": [{"required": ["name"]}]}),
        )
    }

    /// An object whose keys starting with `n` are integers.
    fn inlined_integer_n_keys(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "patternProperties": {"^n": {"type": "integer"}}
            }),
        )
    }

    /// A closed object whose keys starting with `n` are integers.
    fn inlined_closed_integer_n_keys(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "patternProperties": {"^n": {"type": "integer"}},
                "additionalProperties": false
            }),
        )
    }

    /// An object whose keys starting with `a` are integers.
    fn inlined_integer_a_keys(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "patternProperties": {"^a": {"type": "integer"}}
            }),
        )
    }

    /// `dependencies` triggered by `name` (a list and a schema) and requiring `name`.
    fn inlined_dependencies_on_name(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "dependencies": {
                    "name": ["z"],
                    "a": ["name"],
                    "b": {"required": ["c"]}
                },
                "allOf": [{"dependencies": {"name": {"required": ["z"]}}}]
            }),
        )
    }

    /// `dependentRequired` triggered by `name` and requiring `name` beside a `dependentSchemas`
    /// of its own for the same trigger, and `dependentSchemas` triggered by `name`.
    fn inlined_dependent_keywords_on_name(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "type": "object",
                "dependentRequired": {"name": ["z"], "a": ["name"]},
                "dependentSchemas": {"name": {"required": ["z"]}, "a": {"required": ["c"]}}
            }),
        )
    }

    /// A `$ref` beside `allOf` to the entry `M` (in `$defs` or `definitions`), an object of at most
    /// one property.
    fn inlined_ref_to_an_entry_of_at_most_one_property_in_defs(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "$defs": {"M": {"type": "object", "maxProperties": 1}},
                "allOf": [{"$ref": "#/$defs/M"}]
            }),
        )
    }

    /// [`inlined_ref_to_an_entry_of_at_most_one_property_in_defs`] in `definitions`.
    fn inlined_ref_to_an_entry_of_at_most_one_property_in_definitions(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({
                "definitions": {"M": {"type": "object", "maxProperties": 1}},
                "allOf": [{"$ref": "#/definitions/M"}]
            }),
        )
    }

    /// An `anyOf` of an object `const`.
    fn inlined_any_of_an_object_const(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(
            generator,
            serde_json::json!({"anyOf": [{"const": {"a": 1}}]}),
        )
    }

    /// An `enum` of an object.
    fn inlined_object_enum(generator: &mut SchemaGenerator) -> JsonSchema {
        inline_json(generator, serde_json::json!({"enum": [{"a": 1}]}))
    }

    /// An internally tagged (`t`) enum whose one variant `V` is a newtype of an object of at
    /// most one property.
    fn internally_tagged_newtype_of_at_most_one_property(
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        const VARIANTS: &[derive_support::VariantSpec] = &[derive_support::VariantSpec {
            name: "V",
            aliases: &[],
            doc: &[],
            shape: derive_support::VariantShape::Newtype {
                schema: inlined_object_of_at_most_one_property,
                flattened: inlined_object_of_at_most_one_property,
            },
            untagged: false,
            other: false,
        }];
        derive_support::enum_schema(
            generator,
            &derive_support::EnumSpec {
                tagging: derive_support::Tagging::Internal { tag: "t" },
                variants: VARIANTS,
                closed: false,
                flattened: false,
            },
        )
    }

    parent_of_fields_flattening!(
        required_name_parent_flattening_a_ref_to_a_required_name_in_defs,
        REQUIRED_NAME_FIELD,
        inlined_ref_to_a_required_name_entry_in_defs
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_a_ref_to_a_required_name_in_definitions,
        REQUIRED_NAME_FIELD,
        inlined_ref_to_a_required_name_entry_in_definitions
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_at_most_one_property,
        REQUIRED_NAME_FIELD,
        inlined_object_of_at_most_one_property
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_at_most_one_property_beside_a,
        REQUIRED_NAME_FIELD,
        inlined_at_most_one_property_beside_a
    );
    parent_of_fields_flattening!(
        optional_name_parent_flattening_at_most_one_property_beside_a,
        NAME_FIELD,
        inlined_at_most_one_property_beside_a
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_at_least_one_property,
        REQUIRED_NAME_FIELD,
        inlined_object_of_at_least_one_property
    );
    parent_of_fields_flattening!(
        optional_name_parent_flattening_at_least_one_property,
        NAME_FIELD,
        inlined_object_of_at_least_one_property
    );
    parent_of_fields_flattening!(
        name_parent_flattening_an_integer_name,
        NAME_FIELD,
        inlined_integer_name
    );
    parent_of_fields_flattening!(
        name_parent_flattening_an_all_of_integer_name_and_a,
        NAME_FIELD,
        inlined_all_of_integer_name_and_a
    );
    parent_of_fields_flattening!(
        name_parent_flattening_an_untagged_enum_of_a_closed_integer_name,
        NAME_FIELD,
        untagged_enum_of_a_closed_integer_name
    );
    parent_of_fields_flattening!(
        name_parent_flattening_an_all_of_required_name,
        NAME_FIELD,
        inlined_all_of_required_name
    );
    parent_of_fields_flattening!(
        name_parent_flattening_integer_n_keys,
        NAME_FIELD,
        inlined_integer_n_keys
    );
    parent_of_fields_flattening!(
        name_parent_flattening_closed_integer_n_keys,
        NAME_FIELD,
        inlined_closed_integer_n_keys
    );
    parent_of_fields_flattening!(
        dotted_parent_flattening_integer_a_keys,
        DOTTED_FIELD,
        inlined_integer_a_keys
    );
    parent_of_fields_flattening!(
        name_parent_flattening_dependencies_on_name,
        NAME_FIELD,
        inlined_dependencies_on_name
    );
    parent_of_fields_flattening!(
        name_parent_flattening_dependent_keywords_on_name,
        NAME_FIELD,
        inlined_dependent_keywords_on_name
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_a_ref_to_at_most_one_property_in_defs,
        REQUIRED_NAME_FIELD,
        inlined_ref_to_an_entry_of_at_most_one_property_in_defs
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_a_ref_to_at_most_one_property_in_definitions,
        REQUIRED_NAME_FIELD,
        inlined_ref_to_an_entry_of_at_most_one_property_in_definitions
    );
    parent_of_fields_flattening!(
        optional_name_parent_flattening_a_ref_to_at_most_one_property_in_defs,
        NAME_FIELD,
        inlined_ref_to_an_entry_of_at_most_one_property_in_defs
    );
    parent_of_fields_flattening!(
        name_parent_flattening_an_any_of_an_object_const,
        NAME_FIELD,
        inlined_any_of_an_object_const
    );
    parent_of_fields_flattening!(
        name_parent_flattening_an_object_enum,
        NAME_FIELD,
        inlined_object_enum
    );
    parent_of_fields_flattening!(
        required_b_parent_flattening_at_most_one_property,
        REQUIRED_B_FIELD,
        inlined_object_of_at_most_one_property
    );
    parent_of_fields_flattening!(
        required_name_parent_flattening_a_parent_of_one_property,
        REQUIRED_NAME_FIELD,
        required_b_parent_flattening_at_most_one_property
    );

    /// The error of a count beside the optional hidden key `name`, for every target and
    /// placement in `targets`.
    fn expected_count_errors(targets: &[TargetDialect], keyword: &str) -> Vec<PlacedVerdicts> {
        vec![
            Err(vec![ReverseCodeGenError::UnflattenableKeyword {
                keyword: keyword.to_string(),
                keys: vec!["name".to_string()],
            }]);
            targets.len() * PLACEMENTS.len()
        ]
    }

    #[test]
    fn a_flattened_max_properties_leaves_out_an_always_present_parent_key() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "a": 1, "b": 2}),
            serde_json::json!({"name": "n"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_at_most_one_property,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_max_properties_beside_properties_accepts_the_parent_key_and_one_more() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "a": 1, "b": 2}),
            serde_json::json!({"name": "n", "b": 2}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_at_most_one_property_beside_a,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_max_properties_beside_an_optional_parent_key_is_an_unflattenable_keyword() {
        let expected: Vec<PlacedVerdicts> =
            expected_count_errors(&JSON_SCHEMA_TARGETS, "maxProperties");
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            optional_name_parent_flattening_at_most_one_property_beside_a,
            &[serde_json::json!({"name": "n", "a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_min_properties_leaves_out_an_always_present_parent_key() {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "a": 1}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_at_least_one_property,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_min_properties_beside_an_optional_parent_key_is_an_unflattenable_keyword() {
        let expected: Vec<PlacedVerdicts> =
            expected_count_errors(&JSON_SCHEMA_TARGETS, "minProperties");
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            optional_name_parent_flattening_at_least_one_property,
            &[serde_json::json!({"name": "n", "a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_max_properties_entry_in_defs_leaves_out_the_parent_key() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "a": 1, "b": 2}),
            serde_json::json!({"name": "n"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_a_ref_to_at_most_one_property_in_defs,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_max_properties_entry_in_definitions_leaves_out_the_parent_key() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "a": 1, "b": 2}),
            serde_json::json!({"name": "n"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_a_ref_to_at_most_one_property_in_definitions,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_max_properties_entry_leaves_no_bad_ref_on_every_target_and_placement() {
        let expected: Vec<PlacedBadRefs> =
            vec![Ok([Vec::new(), Vec::new()]); JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()];
        let actual: Vec<PlacedBadRefs> = placed_bad_refs(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_a_ref_to_at_most_one_property_in_defs,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_max_properties_entry_twins_it_and_keeps_the_entry() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"],
            "allOf": [{"allOf": [{"$ref": "#/$defs/MFlattened"}]}],
            "$defs": {
                "M": {"type": "object", "maxProperties": 1},
                "MFlattened": {"type": "object", "maxProperties": 2}
            }
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            required_name_parent_flattening_a_ref_to_at_most_one_property_in_defs,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_max_properties_entry_beside_an_optional_parent_key_is_an_unflattenable_keyword()
     {
        let expected: Vec<PlacedVerdicts> =
            expected_count_errors(&JSON_SCHEMA_TARGETS, "maxProperties");
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            optional_name_parent_flattening_a_ref_to_at_most_one_property_in_defs,
            &[serde_json::json!({"name": "n", "a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_max_properties_under_an_internal_tag_leaves_out_the_tag() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"t": "V", "a": 1}),
            serde_json::json!({"t": "V", "a": 1, "b": 2}),
            serde_json::json!({"t": "V"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            internally_tagged_newtype_of_at_most_one_property,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_max_properties_flattened_twice_leaves_out_the_keys_of_both_parents() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "b": "s", "a": 1}),
            serde_json::json!({"name": "n", "b": "s", "a": 1, "c": 2}),
            serde_json::json!({"name": "n", "b": "s"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            required_name_parent_flattening_a_parent_of_one_property,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_property_schema_for_a_parent_key_leaves_its_value_to_the_parent() {
        let instances: [serde_json::Value; 2] =
            [serde_json::json!({"name": "n"}), serde_json::json!({})];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_an_integer_name,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_all_of_property_schema_for_a_parent_key_types_only_its_own_keys() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "a": "s"}),
            serde_json::json!({"name": "n"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_an_all_of_integer_name_and_a,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_closed_variant_typing_a_parent_key_accepts_the_parent_value() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({}),
            serde_json::json!({"name": "n", "y": 1}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&UNEVALUATED_TARGETS, &[true, true, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &UNEVALUATED_TARGETS,
            name_parent_flattening_an_untagged_enum_of_a_closed_integer_name,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_ref_to_a_plain_entry_requiring_a_parent_key_rejects_every_object() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[false, false, false]);
        for build in [
            required_name_parent_flattening_a_ref_to_a_required_name_in_defs,
            required_name_parent_flattening_a_ref_to_a_required_name_in_definitions,
        ] {
            let actual: Vec<PlacedVerdicts> =
                placed_verdicts(&JSON_SCHEMA_TARGETS, build, &instances);
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn a_flattened_ref_to_a_plain_entry_requiring_a_parent_key_leaves_no_bad_ref() {
        let expected: Vec<PlacedBadRefs> =
            vec![Ok([Vec::new(), Vec::new()]); JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()];
        for build in [
            required_name_parent_flattening_a_ref_to_a_required_name_in_defs,
            required_name_parent_flattening_a_ref_to_a_required_name_in_definitions,
        ] {
            let actual: Vec<PlacedBadRefs> = placed_bad_refs(&JSON_SCHEMA_TARGETS, build);
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn a_flattened_required_parent_key_rejects_every_object() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[false, false, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_an_all_of_required_name,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_pattern_matching_a_parent_key_applies_only_to_the_other_keys() {
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "nx": 1}),
            serde_json::json!({"name": "n", "nx": "s"}),
            serde_json::json!({"nx": 1}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, true, false, true]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_integer_n_keys,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_pattern_matching_a_parent_key_refuses_it_by_lookahead() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{
                "type": "object",
                "patternProperties": {
                    "^(?!(?:name)$)[\\s\\S]*?(?:^n)": {"type": "integer"}
                }
            }]
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            name_parent_flattening_integer_n_keys,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_closed_pattern_matching_a_parent_key_accepts_it_and_closes_the_rest() {
        let instances: [serde_json::Value; 4] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "nx": 1}),
            serde_json::json!({"name": "n", "nx": "s"}),
            serde_json::json!({"name": "n", "a": 1}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, true, false, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_closed_integer_n_keys,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_pattern_refuses_a_parent_key_with_a_metacharacter_literally() {
        let instances: [serde_json::Value; 3] = [
            serde_json::json!({"a.b": "s"}),
            serde_json::json!({"a.b": "s", "aXb": 1}),
            serde_json::json!({"a.b": "s", "aXb": "s"}),
        ];
        let expected: Vec<PlacedVerdicts> =
            expected_placed_verdicts(&JSON_SCHEMA_TARGETS, &[true, true, false]);
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            dotted_parent_flattening_integer_a_keys,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn flattened_dependencies_on_a_parent_key_judge_only_the_other_keys_on_drafts_4_to_7() {
        let instances: [serde_json::Value; 6] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"a": 1}),
            serde_json::json!({"name": "n", "b": 1}),
            serde_json::json!({"name": "n", "b": 1, "c": 1}),
            serde_json::json!({}),
        ];
        let expected: Vec<PlacedVerdicts> = expected_placed_verdicts(
            &DEPENDENCIES_TARGETS,
            &[true, false, false, false, true, true],
        );
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &DEPENDENCIES_TARGETS,
            name_parent_flattening_dependencies_on_name,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn flattened_dependent_keywords_on_a_parent_key_judge_only_the_other_keys() {
        let instances: [serde_json::Value; 6] = [
            serde_json::json!({"name": "n"}),
            serde_json::json!({"name": "n", "a": 1}),
            serde_json::json!({"name": "n", "a": 1, "c": 1}),
            serde_json::json!({"a": 1}),
            serde_json::json!({"name": "n", "c": 1}),
            serde_json::json!({}),
        ];
        let expected: Vec<PlacedVerdicts> = expected_placed_verdicts(
            &UNEVALUATED_TARGETS,
            &[true, false, false, false, true, true],
        );
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &UNEVALUATED_TARGETS,
            name_parent_flattening_dependent_keywords_on_name,
            &instances,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn flattened_dependent_keywords_on_a_parent_key_become_dependent_schemas() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{
                "type": "object",
                "dependentSchemas": {"a": {"allOf": [{"required": ["c"]}, {"not": {}}]}}
            }]
        });
        let actual: serde_json::Value = placed_document(
            TargetDialect::Draft202012,
            Placement::Root,
            name_parent_flattening_dependent_keywords_on_name,
        )
        .expect("generated")
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_object_const_is_an_unflattenable_keyword() {
        let expected: Vec<PlacedVerdicts> =
            vec![
                Err(vec![ReverseCodeGenError::UnflattenableKeyword {
                    keyword: "const".to_string(),
                    keys: vec!["name".to_string()],
                }]);
                JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()
            ];
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_an_any_of_an_object_const,
            &[serde_json::json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_flattened_object_enum_is_an_unflattenable_keyword() {
        let expected: Vec<PlacedVerdicts> =
            vec![
                Err(vec![ReverseCodeGenError::UnflattenableKeyword {
                    keyword: "enum".to_string(),
                    keys: vec!["name".to_string()],
                }]);
                JSON_SCHEMA_TARGETS.len() * PLACEMENTS.len()
            ];
        let actual: Vec<PlacedVerdicts> = placed_verdicts(
            &JSON_SCHEMA_TARGETS,
            name_parent_flattening_an_object_enum,
            &[serde_json::json!({"a": 1})],
        );
        assert_eq!(expected, actual);
    }

    // A `$schema` names a subschema's dialect only at the root of an embedded resource, where
    // the parser and the registry switch; inlining reads every other subschema as the schema
    // around it.

    #[test]
    fn inline_subschema_writes_a_schema_only_2019_09_recursive_anchor_in_place_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"s": {"not": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$recursiveAnchor": true
            }}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            serde_json::json!({"not": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$recursiveAnchor": true
            }}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_an_embedded_2019_09_resource_with_a_recursive_anchor_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Inlined": {"not": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/r.json",
                "$recursiveAnchor": true
            }}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            serde_json::json!({"not": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/r.json",
                "$recursiveAnchor": true
            }}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_hoists_a_schema_only_draft_07_anchor_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"Inlined": {"properties": {"x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "#a"
            }}}},
            "properties": {"s": {"$ref": "#/definitions/Inlined"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({"properties": {"x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$anchor": "a"
            }}}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// A standalone schema whose subschema `x` names draft 7 by `$schema` alone, and whose
    /// `x/properties/y` has an `$id` beside a `$ref` into its own `$defs`.
    fn id_beside_ref_under_schema_only_draft_07() -> serde_json::Value {
        serde_json::json!({"properties": {"x": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {"y": {
                "$id": "https://example.com/y.json",
                "$ref": "#/$defs/C",
                "$defs": {"C": {"type": "integer"}}
            }}
        }}})
    }

    #[test]
    fn inline_subschema_keeps_an_id_beside_a_ref_under_a_schema_only_draft_07_subschema_on_2019_09()
    {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {"y": {
                    "$id": "https://example.com/y.json",
                    "$ref": "#/$defs/C",
                    "$defs": {"C": {"type": "integer"}}
                }}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft201909),
            id_beside_ref_under_schema_only_draft_07(),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_verdicts_of_an_id_beside_a_ref_under_a_schema_only_subschema_on_2019_09()
     {
        let generated: GeneratedSchema = generated_with_inlined(
            settings_for(TargetDialect::Draft201909),
            id_beside_ref_under_schema_only_draft_07(),
            serde_json::json!({}),
        );
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"x": {"y": 1}}}),
            serde_json::json!({"s": {"x": {"y": "s"}}}),
        ];
        let expected: Vec<Vec<bool>> = vec![vec![true, false], vec![true, false]];
        let actual: Vec<Vec<bool>> = model_and_document_verdicts(&generated, &instances);
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_keeps_an_id_beside_a_ref_opening_a_draft_07_resource_on_2019_09() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "$defs": {"Inlined": {"properties": {"x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/x.json",
                "$ref": "#/definitions/C",
                "definitions": {"C": {"type": "integer"}}
            }}}},
            "properties": {"s": {"$ref": "#/$defs/Inlined"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft201909),
            serde_json::json!({"properties": {"x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/x.json",
                "$ref": "#/definitions/C",
                "definitions": {"C": {"type": "integer"}}
            }}}),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_drops_an_id_beside_a_ref_naming_a_draft_07_schema_on_draft_07() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"C": {"type": "integer"}},
            "properties": {"s": {"properties": {"x": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "allOf": [{"$ref": "#/definitions/C"}]
            }}}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft07),
            serde_json::json!({
                "definitions": {"C": {"type": "integer"}},
                "properties": {"x": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "https://example.com/x.json",
                    "$ref": "#/definitions/C"
                }}
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    #[test]
    fn inline_subschema_drops_an_id_beside_a_ref_at_a_standalone_root_naming_draft_07_on_2020_12() {
        let expected: serde_json::Value = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"B": {"type": "string"}},
            "properties": {"s": {"$ref": "#/$defs/B"}}
        });
        let actual: serde_json::Value = generated_with_inlined(
            settings_for(TargetDialect::Draft202012),
            serde_json::json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/x.json",
                "$ref": "#/definitions/B",
                "definitions": {"B": {"type": "string"}}
            }),
            serde_json::json!({}),
        )
        .to_value();
        assert_eq!(expected, actual);
    }

    /// Every target, in the order the end-to-end tests of #375 list their outcomes.
    const EVERY_TARGET: [TargetDialect; 7] = [
        TargetDialect::Draft04,
        TargetDialect::Draft06,
        TargetDialect::Draft07,
        TargetDialect::Draft201909,
        TargetDialect::Draft202012,
        TargetDialect::OpenApi30,
        TargetDialect::OpenApi31,
    ];

    /// The model's and the document's verdicts on `instances` for each of [`EVERY_TARGET`], when
    /// `standalone` is inlined as the property `s`; or the keywords the target cannot express.
    fn inlined_verdicts_on_every_target(
        standalone: &serde_json::Value,
        instances: &[serde_json::Value],
    ) -> Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> {
        EVERY_TARGET
            .iter()
            .map(|target: &TargetDialect| {
                generated_result_with_inlined(
                    settings_for(*target),
                    standalone.clone(),
                    serde_json::json!({}),
                )
                .map(|generated: GeneratedSchema| {
                    model_and_document_verdicts(&generated, instances)
                })
            })
            .collect()
    }

    /// An `UnrepresentableKeyword` error of `dialect` for each of `keywords` at `pointer`.
    fn unrepresentable(
        dialect: TargetDialect,
        keywords: &[&str],
        pointer: &str,
    ) -> Vec<ReverseCodeGenError> {
        keywords
            .iter()
            .map(
                |keyword: &&str| ReverseCodeGenError::UnrepresentableKeyword {
                    dialect,
                    keyword: (*keyword).to_string(),
                    pointer: pointer.to_string(),
                },
            )
            .collect()
    }

    /// Issue #375, repro 1: an `$anchor` under a `$schema`-only draft-07 subschema is the
    /// model's anchor, so draft 7 writes it as a fragment `$id`, and every target that can
    /// write the `$schema` keeps the ref to it resolving.
    #[test]
    fn a_schema_only_draft_07_anchor_keeps_its_verdicts_on_every_target() {
        let standalone: serde_json::Value = serde_json::json!({"properties": {
            "p": {"$ref": "#a"},
            "x": {"$schema": "http://json-schema.org/draft-07/schema#", "$anchor": "a", "type": "integer"}
        }});
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"p": 1}}),
            serde_json::json!({"s": {"p": "s"}}),
        ];
        let pointer: &str = "/definitions/Inlined/properties/x";
        let agree: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = vec![
            Err(unrepresentable(
                TargetDialect::Draft04,
                &["$schema"],
                pointer,
            )),
            Err(unrepresentable(
                TargetDialect::Draft06,
                &["$schema"],
                pointer,
            )),
            Ok(agree.clone()),
            Ok(agree.clone()),
            Ok(agree.clone()),
            Err(unrepresentable(
                TargetDialect::OpenApi30,
                &["$schema", "$anchor"],
                "/components/schemas/Inlined/properties/x",
            )),
            Ok(agree),
        ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            inlined_verdicts_on_every_target(&standalone, &instances);
        assert_eq!(expected, actual);
    }

    /// A ref to the anchor `a` that a draft-07 subschema `x` names by `$anchor`, or by its own
    /// fragment `$id` when `$anchor` is `None`, beside the `$id` `id` (none when `id` is `None`).
    fn anchor_beside_a_fragment_id(id: Option<&str>, anchor: bool) -> serde_json::Value {
        let mut x: serde_json::Value = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "integer"
        });
        if let Some(id) = id {
            x["$id"] = serde_json::json!(id);
        }
        if anchor {
            x["$anchor"] = serde_json::json!("a");
        }
        serde_json::json!({"properties": {"p": {"$ref": "#a"}, "x": x}})
    }

    /// A fragment-only `$id` (`#b`) opens no resource, as the registry reads it, so the
    /// draft-07 `$schema` beside it names nothing: `x` is read as the model's 2020-12, where
    /// `#b` is the anchor `b` beside the `$anchor` `a`. No target writes two anchors in one
    /// schema, so each reports it rather than write a document whose ref dangles.
    #[test]
    fn a_fragment_id_beside_an_anchor_under_a_draft_07_schema_is_unrepresentable_on_every_target() {
        let standalone: serde_json::Value = anchor_beside_a_fragment_id(Some("#b"), true);
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"p": 1}}),
            serde_json::json!({"s": {"p": "s"}}),
        ];
        let pointer: &str = "/definitions/Inlined/properties/x";
        let defs: &str = "/$defs/Inlined/properties/x";
        let components: &str = "/components/schemas/Inlined/properties/x";
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = vec![
            Err(unrepresentable(
                TargetDialect::Draft04,
                &["$schema", "$anchor"],
                pointer,
            )),
            Err(unrepresentable(
                TargetDialect::Draft06,
                &["$schema", "$anchor"],
                pointer,
            )),
            Err(unrepresentable(
                TargetDialect::Draft07,
                &["$anchor"],
                pointer,
            )),
            Err(unrepresentable(TargetDialect::Draft201909, &["$id"], defs)),
            Err(unrepresentable(TargetDialect::Draft202012, &["$id"], defs)),
            Err(unrepresentable(
                TargetDialect::OpenApi30,
                &["$schema", "$anchor", "$id"],
                components,
            )),
            Err(unrepresentable(
                TargetDialect::OpenApi31,
                &["$id"],
                components,
            )),
        ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            inlined_verdicts_on_every_target(&standalone, &instances);
        assert_eq!(expected, actual);
    }

    /// An empty `$id` (`""`) and a fragment `$id` that is itself the anchor (`#a`) open no
    /// resource either, so `x` is read as the model: every target that can write the
    /// `$schema` keeps the ref to `a` resolving, with the model's verdicts.
    #[test]
    fn an_empty_or_anchor_fragment_id_under_a_draft_07_schema_keeps_its_verdicts_on_every_target() {
        /// Each target's verdicts, or the keywords it cannot express.
        type Outcomes = Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>>;
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"p": 1}}),
            serde_json::json!({"s": {"p": "s"}}),
        ];
        let pointer: &str = "/definitions/Inlined/properties/x";
        let components: &str = "/components/schemas/Inlined/properties/x";
        let agree: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let expected = |anchor: bool| -> Outcomes {
            let openapi_30: &[&str] = if anchor {
                &["$schema", "$anchor", "$id"]
            } else {
                &["$schema", "$id"]
            };
            vec![
                Err(unrepresentable(
                    TargetDialect::Draft04,
                    &["$schema"],
                    pointer,
                )),
                Err(unrepresentable(
                    TargetDialect::Draft06,
                    &["$schema"],
                    pointer,
                )),
                Ok(agree.clone()),
                Ok(agree.clone()),
                Ok(agree.clone()),
                Err(unrepresentable(
                    TargetDialect::OpenApi30,
                    openapi_30,
                    components,
                )),
                Ok(agree.clone()),
            ]
        };
        let expected: [Outcomes; 2] = [expected(true), expected(false)];
        let actual: [Outcomes; 2] = [
            inlined_verdicts_on_every_target(
                &anchor_beside_a_fragment_id(Some(""), true),
                &instances,
            ),
            inlined_verdicts_on_every_target(
                &anchor_beside_a_fragment_id(Some("#a"), false),
                &instances,
            ),
        ];
        assert_eq!(expected, actual);
    }

    /// No document that a fragment-only or empty `$id` under a draft-07 `$schema` produces has
    /// a dangling ref, on any target that writes one.
    #[test]
    fn a_fragment_only_id_under_a_draft_07_schema_leaves_no_dangling_ref_on_any_target() {
        let standalones: [serde_json::Value; 2] = [
            anchor_beside_a_fragment_id(Some(""), true),
            anchor_beside_a_fragment_id(Some("#a"), false),
        ];
        let expected: Vec<Vec<String>> = vec![Vec::new(); 2 * EVERY_TARGET.len()];
        let actual: Vec<Vec<String>> = standalones
            .iter()
            .flat_map(|standalone: &serde_json::Value| {
                EVERY_TARGET.iter().map(|target: &TargetDialect| {
                    generated_result_with_inlined(
                        settings_for(*target),
                        standalone.clone(),
                        serde_json::json!({}),
                    )
                    .map_or_else(
                        |_| Vec::new(),
                        |generated: GeneratedSchema| dangling_refs(&generated.to_value()),
                    )
                })
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Issue #387: a `$schema`-only 2019-09 subschema under a draft-07 or draft-04 standalone
    /// root names nothing there, so its `dependentRequired` (unknown in those drafts) is read as
    /// an unknown keyword and no target makes it assert.
    #[test]
    fn a_schema_only_2019_09_subschema_under_an_older_standalone_root_asserts_nothing() {
        let instances: [serde_json::Value; 2] = [
            serde_json::json!({"s": {"x": {"a": 1}}}),
            serde_json::json!({"s": {"x": {"a": 1, "b": 1}}}),
        ];
        let roots: [&str; 2] = [
            "http://json-schema.org/draft-07/schema#",
            "http://json-schema.org/draft-04/schema#",
        ];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            vec![Ok(vec![vec![true, true]; 2]); roots.len() * EVERY_TARGET.len()];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = roots
            .iter()
            .flat_map(|root: &&str| {
                inlined_verdicts_on_every_target(
                    &serde_json::json!({
                        "$schema": root,
                        "properties": {"x": {
                            "$schema": "https://json-schema.org/draft/2019-09/schema",
                            "dependentRequired": {"a": ["b"]}
                        }}
                    }),
                    &instances,
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    /// Issue #375, repro 2: a `$recursiveAnchor` under a `$schema`-only 2019-09 `not` is read
    /// in the dialect around it, so 2020-12 and `OpenAPI` 3.1 write it in place (an unknown
    /// keyword there) and 2019-09 hoists it as the anchor it declares.
    #[test]
    fn a_schema_only_2019_09_recursive_anchor_keeps_its_verdicts_on_every_target() {
        let standalone: serde_json::Value = serde_json::json!({"not": {
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "type": "string"
        }});
        let instances: [serde_json::Value; 2] =
            [serde_json::json!({"s": 1}), serde_json::json!({"s": "x"})];
        let agree: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = vec![
            Err(unrepresentable(
                TargetDialect::Draft04,
                &["$schema"],
                "/properties/s/not",
            )),
            Err(unrepresentable(
                TargetDialect::Draft06,
                &["$schema"],
                "/properties/s/not",
            )),
            Err(unrepresentable(
                TargetDialect::Draft07,
                &["$schema"],
                "/properties/s/not",
            )),
            Ok(agree.clone()),
            Ok(agree.clone()),
            Err(unrepresentable(
                TargetDialect::OpenApi30,
                &["$schema", "$recursiveAnchor"],
                "/components/schemas/Inlined/not",
            )),
            Ok(agree),
        ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            inlined_verdicts_on_every_target(&standalone, &instances);
        assert_eq!(expected, actual);
    }

    /// Issue #375, repro 3: a `$dynamicAnchor` under a `$schema`-only draft-07 `not` is the
    /// model's dynamic anchor, which no target before 2020-12 can write.
    #[test]
    fn a_schema_only_draft_07_dynamic_anchor_is_unrepresentable_before_2020_12() {
        let standalone: serde_json::Value = serde_json::json!({"not": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$dynamicAnchor": "a",
            "type": "string"
        }});
        let instances: [serde_json::Value; 2] =
            [serde_json::json!({"s": 1}), serde_json::json!({"s": "x"})];
        let agree: Vec<Vec<bool>> = vec![vec![true, false]; 2];
        let pointer: &str = "/definitions/Inlined/not";
        let expected: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> = vec![
            Err(unrepresentable(
                TargetDialect::Draft04,
                &["$schema", "$dynamicAnchor"],
                pointer,
            )),
            Err(unrepresentable(
                TargetDialect::Draft06,
                &["$schema", "$dynamicAnchor"],
                pointer,
            )),
            Err(unrepresentable(
                TargetDialect::Draft07,
                &["$dynamicAnchor"],
                pointer,
            )),
            Err(unrepresentable(
                TargetDialect::Draft201909,
                &["$dynamicAnchor"],
                "/$defs/Inlined/not",
            )),
            Ok(agree.clone()),
            Err(unrepresentable(
                TargetDialect::OpenApi30,
                &["$schema", "$dynamicAnchor"],
                "/components/schemas/Inlined/not",
            )),
            Ok(agree),
        ];
        let actual: Vec<Result<Vec<Vec<bool>>, Vec<ReverseCodeGenError>>> =
            inlined_verdicts_on_every_target(&standalone, &instances);
        assert_eq!(expected, actual);
    }
}
