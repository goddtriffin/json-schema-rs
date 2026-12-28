//! The lowered types of a Rust file and the schema each one describes: every type is a node of a
//! [`Graph`], and [`Ty`] makes a node a [`DynType`], so the derive's specs
//! ([`super::super::derive_support`]) describe it exactly as the compiled derive would.

use super::guard::{Guard, Place};
use crate::json_schema::JsonSchema;
use crate::reverse_code_gen::derive_support::{
    Constraints, ContainerSpec, DefaultLiteral, DynType, EnumSpec, EnumValue, ExtraKeywords,
    Extras, FieldSpec, FlattenSpec, FlattenedKeys, KeyWalk, KeysRef, LeafVTable, NewtypeSpec,
    NumberLiteral, ObjectSpec, Omitted, Positional, SchemaRef, Tagging, Validation, VariantClosure,
    VariantKeys, VariantReads, VariantShape, VariantSpec, WrittenOnly, annotated,
    enum_flattened_keys, enum_schema, forwarded_flattened_by_id, forwarded_flattened_keys_by_id,
    forwarded_schema_by_id, inlined_flattened, inlined_schema, left_open, named_flattened,
    named_root, named_schema, newtype_flattened, newtype_flattened_keys, newtype_schema,
    object_flattened_keys, object_schema, omitting_tuple_schema, repr_enum_schema, tuple_schema,
    unit_struct_schema, value_enum_schema,
};
use crate::reverse_code_gen::{
    GeneratedSchemaResult, KeyNames, ReverseCodeGenError, SchemaGenerator, kernels,
};

/// A node's index in [`Graph::nodes`].
pub(super) type NodeId = usize;

/// Every type the root reaches, and the file's types among them.
#[derive(Debug, Default)]
pub(super) struct Graph {
    /// The types, each once by its [`std::any::type_name`].
    pub(super) nodes: Vec<Node>,
    /// The instantiations of the file's own types, which [`Kind::User`] points at.
    pub(super) defs: Vec<Def>,
    /// How far the schema being built has come.
    pub(super) guard: Guard,
}

/// One type.
#[derive(Debug)]
pub(super) struct Node {
    /// [`std::any::type_name`] of the type.
    pub(super) type_name: String,
    /// `ToJsonSchema::READS_ABSENT`.
    pub(super) reads_absent: bool,
    /// What it is.
    pub(super) kind: Kind,
}

/// What a type is, and so how the library describes it.
#[derive(Debug)]
pub(super) enum Kind {
    /// A compiled type of the library's.
    Leaf(LeafVTable),
    /// A type whose `json_schema_with` is the schema itself (a string type).
    Direct(fn() -> JsonSchema),
    /// A type with only `json_schema`, described through the trait's default `json_schema_with`.
    Kernel(fn() -> JsonSchema),
    /// `chrono::TimeDelta`.
    TimeDelta,
    /// `arrayvec::ArrayString<CAP>`.
    ArrayString(usize),
    /// `Option<T>`, `Nullable<T>` and the `Weak` pointers.
    Optional(NodeId),
    /// A type serde reads as the one it holds (`Box`, `Rc`, `Cell`, `&T`, ...).
    Wrapper(NodeId),
    /// A sequence (`Vec`, `VecDeque`, a slice, `SmallVec`).
    Seq(NodeId),
    /// A set.
    Set(NodeId),
    /// A map of its key type and value type.
    Map(NodeId, NodeId),
    /// `[T; N]`.
    FixedArray(NodeId, usize),
    /// `ArrayVec<T, CAP>`.
    Bounded(NodeId, usize),
    /// A tuple.
    Tuple(Vec<NodeId>),
    /// `Result` and `Either`: an externally tagged enum of two newtype variants.
    Pair(NodeId, NodeId, &'static [&'static str]),
    /// `Bound<T>`.
    Bound(NodeId),
    /// A range: a closed object of its bounds.
    Range(NodeId, &'static [&'static str]),
    /// `PhantomData<T>`.
    Phantom,
    /// An instantiation of a type of the file, by its index in [`Graph::defs`].
    User(usize),
}

/// One instantiation of a type the file derives `ToJsonSchema` for.
#[derive(Debug)]
pub(super) struct Def {
    /// `ToJsonSchema::schema_id`.
    pub(super) schema_id: &'static str,
    /// [`std::any::type_name`] of the type, which a forwarding impl names it by.
    pub(super) self_id: &'static str,
    /// [`std::any::type_name`] of `PhantomData<Self>`, which a forwarding impl walks keys by.
    pub(super) keys_id: &'static str,
    /// The preferred `$defs` key.
    pub(super) name: String,
    /// `#[json_schema(id = "...")]`.
    pub(super) resource_id: Option<String>,
    /// `#[json_schema(inline)]`.
    pub(super) inline: bool,
    /// What the derive emits for it.
    pub(super) body: DefBody,
}

/// The lowered body of a derived type: [`json_schema_rs_reverse_core::model::Body`] with every
/// type a node.
#[derive(Debug)]
pub(super) enum DefBody {
    /// Not lowered yet (the type is being instantiated).
    Pending,
    /// serde reads it as the node (`from`, `try_from`, a `transparent` struct of a generic).
    Forwarded(NodeId),
    /// A newtype or `transparent` struct.
    Newtype {
        /// The constraints and annotations.
        spec: LNewtype,
        /// The field's type.
        ty: NodeId,
        /// Whether it is `transparent`, which reads an absent key as its field does.
        transparent: bool,
    },
    /// A struct of named fields.
    Object {
        /// Its annotations.
        container: LContainer,
        /// Its fields.
        spec: LObject,
        /// The keys it takes from a parent's map, when they are fixed.
        keys: Option<FlattenedKeys>,
    },
    /// A tuple struct.
    Tuple {
        /// Its annotations.
        container: LContainer,
        /// Its fields' types.
        items: Vec<NodeId>,
        /// How many of them the array must have.
        required: usize,
        /// Which of them serde may leave out when it writes, if any.
        omitted: Vec<bool>,
    },
    /// A unit struct.
    Unit {
        /// Its annotations.
        container: LContainer,
    },
    /// An enum with `#[json_schema(repr)]`.
    Repr {
        /// Its annotations.
        container: LContainer,
        /// Its variants' discriminants.
        values: Vec<i128>,
    },
    /// An enum of unit variants only, externally tagged.
    ValueEnum {
        /// Its annotations.
        container: LContainer,
        /// Each variant's value.
        values: Vec<LValue>,
        /// The enum as `enum_schema` reads it.
        spec: LEnum,
        /// Whether the enum read from a buffered copy is `spec`.
        tagged_when_buffered: bool,
        /// The keys it takes from a parent's map.
        keys: LKeys,
    },
    /// Any other enum.
    Enum {
        /// Its annotations.
        container: LContainer,
        /// Its variants.
        spec: LEnum,
        /// The keys it takes from a parent's map.
        keys: LKeys,
    },
}

impl DefBody {
    /// The type's annotations.
    fn container(&self) -> Option<&LContainer> {
        match self {
            DefBody::Pending | DefBody::Forwarded(_) => None,
            DefBody::Newtype { spec, .. } => Some(&spec.container),
            DefBody::Object { container, .. }
            | DefBody::Tuple { container, .. }
            | DefBody::Unit { container }
            | DefBody::Repr { container, .. }
            | DefBody::ValueEnum { container, .. }
            | DefBody::Enum { container, .. } => Some(container),
        }
    }
}

/// A container's annotations ([`ContainerSpec`], owned).
#[derive(Debug, Default)]
pub(super) struct LContainer {
    pub(super) title: Option<String>,
    pub(super) description: Vec<String>,
    pub(super) comment: Option<String>,
    pub(super) id: Option<String>,
    /// `deprecated`, `example` and `extend` for the type as a value of its own.
    pub(super) extras: Option<ExtraKeywords>,
    /// The same for the type under `#[serde(flatten)]`.
    pub(super) flattened_extras: Option<ExtraKeywords>,
    /// Whether serde writes the type as another.
    pub(super) written_as_other: bool,
}

/// A newtype's constraints ([`NewtypeSpec`], owned).
#[derive(Debug, Default)]
pub(super) struct LNewtype {
    pub(super) container: LContainer,
    pub(super) minimum: Option<NumberLiteral>,
    pub(super) maximum: Option<NumberLiteral>,
    pub(super) exclusive_minimum: Option<NumberLiteral>,
    pub(super) exclusive_maximum: Option<NumberLiteral>,
    pub(super) multiple_of: Option<NumberLiteral>,
    pub(super) min_length: Option<u64>,
    pub(super) max_length: Option<u64>,
    pub(super) pattern: Option<String>,
    pub(super) validation: Option<LValidation>,
}

/// What `validator` and `garde` rules say of a field ([`Validation`], owned).
#[derive(Debug)]
pub(super) struct LValidation {
    pub(super) required: bool,
    pub(super) levels: Vec<Constraints>,
}

impl LValidation {
    /// As the specs hold it.
    fn spec(&self) -> Validation<'_> {
        Validation {
            required: self.required,
            levels: &self.levels,
        }
    }
}

/// Whether a field is required ([`FieldSpec::required`]).
#[derive(Debug, Clone, Copy)]
pub(super) enum LRequired {
    /// Fixed by its attributes.
    Const(bool),
    /// Unless its type reads an absent key.
    UnlessReadsAbsent(NodeId),
}

/// A field's `#[json_schema(default = ...)]`.
#[derive(Debug)]
pub(super) enum LDefault {
    String(String),
    Bool(bool),
    Number(NumberLiteral),
}

/// A named field ([`FieldSpec`], owned).
#[derive(Debug)]
pub(super) struct LField {
    pub(super) key: &'static str,
    pub(super) aliases: Vec<&'static str>,
    pub(super) ty: NodeId,
    pub(super) required: LRequired,
    pub(super) positional: Positional,
    pub(super) doc: Vec<String>,
    pub(super) minimum: Option<NumberLiteral>,
    pub(super) maximum: Option<NumberLiteral>,
    pub(super) exclusive_minimum: Option<NumberLiteral>,
    pub(super) exclusive_maximum: Option<NumberLiteral>,
    pub(super) multiple_of: Option<NumberLiteral>,
    pub(super) min_items: Option<u64>,
    pub(super) max_items: Option<u64>,
    pub(super) unique_items: bool,
    pub(super) min_length: Option<u64>,
    pub(super) max_length: Option<u64>,
    pub(super) pattern: Option<String>,
    pub(super) deprecated: bool,
    pub(super) default: Option<LDefault>,
    pub(super) extras: Option<ExtraKeywords>,
    pub(super) omitted: Omitted,
    pub(super) explicit_option: bool,
    pub(super) validation: Option<LValidation>,
}

/// The named fields of a struct or struct variant ([`ObjectSpec`], owned).
#[derive(Debug, Default)]
pub(super) struct LObject {
    pub(super) name: String,
    /// The key and value of the container's `#[serde(tag = "...")]`, when serde writes the object.
    pub(super) tag: Option<(&'static str, String)>,
    pub(super) fields: Vec<LField>,
    pub(super) flattens: Vec<(String, NodeId)>,
    pub(super) denies: bool,
    /// What serde writes and does not read, by key.
    pub(super) written: Vec<(&'static str, WrittenOnly)>,
}

/// A variant's shape ([`VariantShape`], owned).
#[derive(Debug)]
pub(super) enum LShape {
    Unit,
    Newtype {
        ty: NodeId,
        reads_absent: LReadsAbsent,
    },
    SkippedNewtype {
        reads_absent: LReadsAbsent,
    },
    Tuple {
        items: Vec<NodeId>,
        required: usize,
        /// Which of them serde may leave out when it writes, if any.
        omitted: Vec<bool>,
    },
    Struct(LObject),
}

/// A newtype variant's `reads_absent`.
#[derive(Debug, Clone, Copy)]
pub(super) enum LReadsAbsent {
    Const(bool),
    Of(NodeId),
}

/// A variant ([`VariantSpec`], owned).
#[derive(Debug)]
pub(super) struct LVariant {
    pub(super) name: &'static str,
    pub(super) aliases: Vec<&'static str>,
    pub(super) doc: Vec<String>,
    pub(super) shape: LShape,
    pub(super) untagged: bool,
    pub(super) other: bool,
}

/// An enum ([`EnumSpec`], owned).
#[derive(Debug)]
pub(super) struct LEnum {
    pub(super) tagging: Tagging,
    pub(super) variants: Vec<LVariant>,
    pub(super) denies: bool,
}

/// A value enum's variant value ([`EnumValue`], owned).
#[derive(Debug)]
pub(super) enum LValue {
    Name(String),
    Json(serde_json::Value),
}

/// What a variant read from a buffered copy of the map reads ([`VariantReads`], owned).
#[derive(Debug)]
pub(super) enum LReads {
    Struct(LObject),
    Newtype(NodeId),
}

/// Whether a variant rejects the keys it does not read ([`VariantClosure`], owned).
#[derive(Debug)]
pub(super) enum LClosure {
    Fixed(bool),
    Newtype(NodeId),
}

/// The keys an enum takes from its parent's map.
#[derive(Debug)]
pub(super) enum LKeys {
    /// Fixed keys.
    Taken(FlattenedKeys),
    /// Read through `enum_flattened_keys`.
    Buffered {
        variants: Vec<(String, Option<&'static str>, LReads)>,
        closures: Vec<LClosure>,
    },
}

/// A node of a graph as a [`DynType`].
#[derive(Debug, Clone, Copy)]
pub(super) struct Ty<'g> {
    graph: &'g Graph,
    id: NodeId,
}

impl DynType for Ty<'_> {
    fn reads_absent(&self) -> bool {
        self.graph.nodes[self.id].reads_absent
    }

    fn schema(&self, generator: &mut SchemaGenerator) -> JsonSchema {
        self.graph.schema(self.id, generator)
    }

    fn flattened(&self, generator: &mut SchemaGenerator) -> JsonSchema {
        self.graph.flattened(self.id, generator)
    }

    fn flattened_keys(&self, visiting: &mut KeyWalk) -> FlattenedKeys {
        self.graph.keys(self.id, visiting)
    }

    fn key_names(&self, generator: &SchemaGenerator) -> Option<KeyNames> {
        self.graph.key_names(self.id, generator)
    }

    fn type_name(&self) -> &str {
        &self.graph.nodes[self.id].type_name
    }
}

/// The schema of a type with only `json_schema` (the trait's default `json_schema_with`).
fn default_path(generator: &mut SchemaGenerator, schema: JsonSchema) -> JsonSchema {
    if generator.errors.iter().any(|error: &ReverseCodeGenError| {
        matches!(error, ReverseCodeGenError::RecursiveJsonSchema { .. })
    }) {
        return JsonSchema::default();
    }
    generator.inline_subschema(schema)
}

/// The `Ty`s of an object's types, which its specs borrow.
struct ObjectTys<'g> {
    fields: Vec<Ty<'g>>,
    docs: Vec<Vec<&'g str>>,
    flattens: Vec<Ty<'g>>,
}

/// The field and flatten specs of an object, which its `ObjectSpec` borrows.
struct ObjectRefs<'a> {
    fields: Vec<FieldSpec<'a>>,
    flattens: Vec<FlattenSpec<'a>>,
}

/// The `Ty`s of a variant's types and its doc lines.
struct VariantTys<'g> {
    object: Option<ObjectTys<'g>>,
    items: Vec<Ty<'g>>,
    newtype: Option<Ty<'g>>,
    doc: Vec<&'g str>,
}

impl Graph {
    /// Node `id` as a [`DynType`].
    pub(super) const fn ty(&self, id: NodeId) -> Ty<'_> {
        Ty { graph: self, id }
    }

    /// `json_schema_root` of node `id` from `generator`.
    pub(super) fn root(&self, id: NodeId, mut generator: SchemaGenerator) -> GeneratedSchemaResult {
        let mut id: NodeId = id;
        // A forwarding impl's root is its target's; a chain of them ends, as the graph has no
        // type that forwards to itself without a named type between.
        for _ in 0..=self.nodes.len() {
            if let Kind::User(def) = self.nodes[id].kind {
                let def: &Def = &self.defs[def];
                if let DefBody::Forwarded(target) = def.body {
                    id = target;
                    continue;
                }
                return named_root(
                    generator,
                    def.schema_id,
                    &def.name,
                    def.resource_id.as_deref(),
                    |generator: &mut SchemaGenerator| self.body(def, generator),
                );
            }
            break;
        }
        let body: JsonSchema = self.schema(id, &mut generator);
        generator.into_root_schema(body)
    }

    /// Whether node `id` is a type of the file.
    fn of_file(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].kind, Kind::User(_))
    }

    /// `json_schema_with` of node `id`.
    fn schema(&self, id: NodeId, generator: &mut SchemaGenerator) -> JsonSchema {
        let Some(entered) = self.guard.enter(id, self.of_file(id)) else {
            return JsonSchema::default();
        };
        let schema: JsonSchema = self.schema_within(id, generator);
        if self.of_file(id) {
            self.guard
                .built(id, Place::Used, entered, &schema, generator);
        }
        if self.guard.leave() {
            schema
        } else {
            JsonSchema::default()
        }
    }

    /// [`Graph::schema`], a level further in.
    fn schema_within(&self, id: NodeId, generator: &mut SchemaGenerator) -> JsonSchema {
        match &self.nodes[id].kind {
            Kind::Leaf(table) => (table.schema)(generator),
            Kind::Direct(schema) => schema(),
            Kind::Kernel(schema) => default_path(generator, schema()),
            Kind::TimeDelta => kernels::time_delta(generator),
            Kind::ArrayString(cap) => default_path(generator, kernels::array_string(*cap)),
            Kind::Optional(inner) => kernels::nullable(self.schema(*inner, generator)),
            Kind::Wrapper(inner) => self.schema(*inner, generator),
            Kind::Seq(inner) => kernels::array_of(self.schema(*inner, generator)),
            Kind::Set(inner) => kernels::set_of(self.schema(*inner, generator)),
            Kind::Map(key, value) => {
                let names: KeyNames = self.key_names(*key, generator).unwrap_or(KeyNames::Any);
                kernels::map_of(generator, names, |generator: &mut SchemaGenerator| {
                    self.schema(*value, generator)
                })
            }
            Kind::FixedArray(inner, len) => {
                kernels::fixed_array(generator, *len, |generator: &mut SchemaGenerator| {
                    self.schema(*inner, generator)
                })
            }
            Kind::Bounded(inner, cap) => {
                kernels::bounded_array(self.schema(*inner, generator), *cap)
            }
            Kind::Tuple(items) => {
                let tys: Vec<Ty<'_>> = items.iter().map(|item: &NodeId| self.ty(*item)).collect();
                let refs: Vec<SchemaRef<'_>> = tys
                    .iter()
                    .map(|ty: &Ty<'_>| SchemaRef::Dyn(ty as &dyn DynType))
                    .collect();
                tuple_schema(generator, &refs, refs.len())
            }
            Kind::Pair(first, second, names) => self.pair(*first, *second, names, false, generator),
            Kind::Bound(inner) => self.bound(*inner, false, generator),
            Kind::Range(inner, fields) => {
                let fields: Vec<(&str, JsonSchema)> = fields
                    .iter()
                    .map(|field: &&str| (*field, self.schema(*inner, generator)))
                    .collect();
                kernels::closed_object(fields)
            }
            Kind::Phantom => unit_struct_schema(generator),
            Kind::User(def) => self.user_schema(&self.defs[*def], generator),
        }
    }

    /// `json_schema_flattened` of node `id`.
    fn flattened(&self, id: NodeId, generator: &mut SchemaGenerator) -> JsonSchema {
        let Some(entered) = self.guard.enter(id, self.of_file(id)) else {
            return JsonSchema::default();
        };
        let schema: JsonSchema = self.flattened_within(id, generator);
        if self.of_file(id) {
            self.guard
                .built(id, Place::Flattened, entered, &schema, generator);
        }
        if self.guard.leave() {
            schema
        } else {
            JsonSchema::default()
        }
    }

    /// [`Graph::flattened`], a level further in.
    fn flattened_within(&self, id: NodeId, generator: &mut SchemaGenerator) -> JsonSchema {
        match &self.nodes[id].kind {
            Kind::Leaf(table) => (table.flattened)(generator),
            Kind::Optional(inner) => {
                let schema: JsonSchema = self.flattened(*inner, generator);
                kernels::flattened_option(generator, schema)
            }
            Kind::Wrapper(inner) => self.flattened(*inner, generator),
            Kind::Pair(first, second, names) => self.pair(*first, *second, names, true, generator),
            Kind::Bound(inner) => self.bound(*inner, true, generator),
            Kind::User(def) => {
                let def: &Def = &self.defs[*def];
                if let DefBody::Forwarded(target) = def.body {
                    let target: Ty<'_> = self.ty(target);
                    return forwarded_flattened_by_id(
                        generator,
                        def.self_id,
                        SchemaRef::DynFlattened(&target),
                    );
                }
                let flattened =
                    |generator: &mut SchemaGenerator| self.flattened_body(def, generator);
                let with = |generator: &mut SchemaGenerator| self.schema(id, generator);
                if def.inline {
                    inlined_flattened(generator, def.schema_id, &def.name, flattened, with)
                } else {
                    named_flattened(generator, def.schema_id, &def.name, flattened, with)
                }
            }
            _ => self.schema(id, generator),
        }
    }

    /// `json_schema_flattened_keys` of node `id`.
    fn keys(&self, id: NodeId, visiting: &mut KeyWalk) -> FlattenedKeys {
        if self.guard.enter(id, self.of_file(id)).is_none() {
            return FlattenedKeys::NONE;
        }
        self.guard.walked(id);
        let keys: FlattenedKeys = self.keys_within(id, visiting);
        if self.guard.leave() {
            keys
        } else {
            FlattenedKeys::NONE
        }
    }

    /// [`Graph::keys`], a level further in.
    fn keys_within(&self, id: NodeId, visiting: &mut KeyWalk) -> FlattenedKeys {
        match &self.nodes[id].kind {
            Kind::Leaf(table) => (table.flattened_keys)(visiting),
            Kind::Optional(inner) => kernels::optional_keys(self.keys(*inner, visiting)),
            Kind::Wrapper(inner) => self.keys(*inner, visiting),
            Kind::Pair(_, _, names) => kernels::external_enum_keys(names),
            Kind::Bound(_) => kernels::external_enum_keys(kernels::BOUND_NAMES),
            Kind::User(def) => self.user_keys(&self.defs[*def], visiting),
            _ => FlattenedKeys::NONE,
        }
    }

    /// `ToJsonSchemaKey::key_names` of node `id`, `None` for a type that is no map key.
    fn key_names(&self, id: NodeId, generator: &SchemaGenerator) -> Option<KeyNames> {
        match &self.nodes[id].kind {
            Kind::Leaf(table) => table.key_names.map(|names| names(generator)),
            _ => None,
        }
    }

    /// `Result` or `Either` of `first` and `second`, with the variant names `names`.
    fn pair(
        &self,
        first: NodeId,
        second: NodeId,
        names: &'static [&'static str],
        flattened: bool,
        generator: &mut SchemaGenerator,
    ) -> JsonSchema {
        let (first, second): (Ty<'_>, Ty<'_>) = (self.ty(first), self.ty(second));
        let variants: [VariantSpec<'_>; 2] = [
            kernels::newtype_variant(
                names[0],
                SchemaRef::Dyn(&first),
                SchemaRef::DynFlattened(&first),
                first.reads_absent(),
            ),
            kernels::newtype_variant(
                names[1],
                SchemaRef::Dyn(&second),
                SchemaRef::DynFlattened(&second),
                second.reads_absent(),
            ),
        ];
        kernels::external_enum_schema(generator, &variants, flattened)
    }

    /// `Bound` of `inner`.
    fn bound(&self, inner: NodeId, flattened: bool, generator: &mut SchemaGenerator) -> JsonSchema {
        let inner: Ty<'_> = self.ty(inner);
        let variants: [VariantSpec<'_>; 3] = kernels::bound_variants(
            SchemaRef::Dyn(&inner),
            SchemaRef::DynFlattened(&inner),
            inner.reads_absent(),
        );
        kernels::external_enum_schema(generator, &variants, flattened)
    }

    /// `json_schema_with` of a derived type.
    fn user_schema(&self, def: &Def, generator: &mut SchemaGenerator) -> JsonSchema {
        if let DefBody::Forwarded(target) = def.body {
            let target: Ty<'_> = self.ty(target);
            return forwarded_schema_by_id(
                generator,
                def.self_id,
                &def.name,
                SchemaRef::Dyn(&target),
            );
        }
        if def.inline {
            return inlined_schema(
                generator,
                def.schema_id,
                &def.name,
                |generator: &mut SchemaGenerator| self.body(def, generator),
            );
        }
        named_schema(
            generator,
            def.schema_id,
            &def.name,
            def.resource_id.as_deref(),
            |generator: &mut SchemaGenerator| self.body(def, generator),
        )
    }

    /// `json_schema_flattened_keys` of a derived type.
    fn user_keys(&self, def: &Def, visiting: &mut KeyWalk) -> FlattenedKeys {
        match &def.body {
            DefBody::Forwarded(target) => {
                let target: Ty<'_> = self.ty(*target);
                forwarded_flattened_keys_by_id(visiting, def.keys_id, KeysRef::Dyn(&target))
            }
            DefBody::Newtype { ty, .. } => {
                let ty: Ty<'_> = self.ty(*ty);
                newtype_flattened_keys(visiting, def.schema_id, KeysRef::Dyn(&ty))
            }
            DefBody::Object {
                keys: Some(keys), ..
            }
            | DefBody::ValueEnum {
                keys: LKeys::Taken(keys),
                ..
            }
            | DefBody::Enum {
                keys: LKeys::Taken(keys),
                ..
            } => keys.clone(),
            DefBody::Object {
                spec, keys: None, ..
            } => self.with_object(spec, |spec: &ObjectSpec<'_>| {
                object_flattened_keys(visiting, def.schema_id, spec)
            }),
            DefBody::ValueEnum {
                keys: LKeys::Buffered { variants, closures },
                ..
            }
            | DefBody::Enum {
                keys: LKeys::Buffered { variants, closures },
                ..
            } => self.buffered_keys(def.schema_id, variants, closures, visiting),
            DefBody::Tuple { .. }
            | DefBody::Unit { .. }
            | DefBody::Repr { .. }
            | DefBody::Pending => FlattenedKeys::NONE,
        }
    }

    /// `enum_flattened_keys` of an enum whose variants read a buffered copy of the map.
    fn buffered_keys(
        &self,
        schema_id: &'static str,
        variants: &[(String, Option<&'static str>, LReads)],
        closures: &[LClosure],
        visiting: &mut KeyWalk,
    ) -> FlattenedKeys {
        let objects: Vec<Option<ObjectTys<'_>>> = variants
            .iter()
            .map(|(_, _, reads)| match reads {
                LReads::Struct(object) => Some(self.object_tys(object)),
                LReads::Newtype(_) => None,
            })
            .collect();
        let newtypes: Vec<Option<Ty<'_>>> = variants
            .iter()
            .map(|(_, _, reads)| match reads {
                LReads::Struct(_) => None,
                LReads::Newtype(ty) => Some(self.ty(*ty)),
            })
            .collect();
        let refs: Vec<Option<ObjectRefs<'_>>> = variants
            .iter()
            .zip(&objects)
            .map(|((_, _, reads), tys)| match (reads, tys) {
                (LReads::Struct(object), Some(tys)) => Some(self.object_refs(object, tys)),
                _ => None,
            })
            .collect();
        let read: Vec<VariantKeys<'_>> = variants
            .iter()
            .zip(refs.iter().zip(&newtypes))
            .map(|((variant, tag, reads), (refs, newtype))| VariantKeys {
                variant,
                tag: *tag,
                reads: match (reads, refs, newtype) {
                    (LReads::Struct(object), Some(refs), _) => {
                        VariantReads::Struct(object_spec(object, refs))
                    }
                    (_, _, Some(newtype)) => VariantReads::Newtype(KeysRef::Dyn(newtype)),
                    _ => unreachable!("each variant reads a struct or a newtype"),
                },
            })
            .collect();
        let closure_tys: Vec<Option<Ty<'_>>> = closures
            .iter()
            .map(|closure: &LClosure| match closure {
                LClosure::Fixed(_) => None,
                LClosure::Newtype(ty) => Some(self.ty(*ty)),
            })
            .collect();
        let closures: Vec<VariantClosure<'_>> = closures
            .iter()
            .zip(&closure_tys)
            .map(|(closure, ty)| match (closure, ty) {
                (LClosure::Fixed(denies), _) => VariantClosure::Fixed(*denies),
                (LClosure::Newtype(_), Some(ty)) => VariantClosure::Newtype(KeysRef::Dyn(ty)),
                (LClosure::Newtype(_), None) => unreachable!("a newtype closure has its type"),
            })
            .collect();
        enum_flattened_keys(visiting, schema_id, &read, &closures)
    }

    /// The body a derived type's definition holds (`__json_schema_rs_body`).
    fn body(&self, def: &Def, generator: &mut SchemaGenerator) -> JsonSchema {
        written_body(def, generator, |generator: &mut SchemaGenerator| {
            self.read_body(def, generator)
        })
    }

    /// [`Graph::body`] of the type as serde reads it.
    fn read_body(&self, def: &Def, generator: &mut SchemaGenerator) -> JsonSchema {
        let schema: JsonSchema = self.bare_body(def, generator);
        let extras: Option<&ExtraKeywords> = def
            .body
            .container()
            .and_then(|container: &LContainer| container.extras.as_ref());
        with_extras(generator, schema, extras)
    }

    /// [`Graph::body`] without `deprecated`, `example` and `extend`.
    fn bare_body(&self, def: &Def, generator: &mut SchemaGenerator) -> JsonSchema {
        match &def.body {
            DefBody::Newtype { spec, ty, .. } => {
                let ty: Ty<'_> = self.ty(*ty);
                with_newtype(spec, |spec: &NewtypeSpec<'_>| {
                    newtype_schema(generator, spec, SchemaRef::Dyn(&ty))
                })
            }
            DefBody::Object {
                container, spec, ..
            } => {
                let schema: JsonSchema =
                    self.with_object(spec, |spec: &ObjectSpec<'_>| object_schema(generator, spec));
                apply_container(container, schema)
            }
            DefBody::Tuple {
                container,
                items,
                required,
                omitted,
            } => {
                let tys: Vec<Ty<'_>> = items.iter().map(|item: &NodeId| self.ty(*item)).collect();
                let refs: Vec<SchemaRef<'_>> = tys
                    .iter()
                    .map(|ty: &Ty<'_>| SchemaRef::Dyn(ty as &dyn DynType))
                    .collect();
                let schema: JsonSchema = if omitted.is_empty() {
                    tuple_schema(generator, &refs, *required)
                } else {
                    omitting_tuple_schema(generator, &refs, omitted)
                };
                apply_container(container, schema)
            }
            DefBody::Unit { container } => {
                apply_container(container, unit_struct_schema(generator))
            }
            DefBody::Repr { container, values } => {
                with_container(container, |container: &ContainerSpec<'_>| {
                    repr_enum_schema(container, values)
                })
            }
            DefBody::ValueEnum {
                container,
                values,
                spec,
                tagged_when_buffered,
                ..
            } => {
                let values: Vec<EnumValue<'_>> = values
                    .iter()
                    .map(|value: &LValue| match value {
                        LValue::Name(name) => EnumValue::Name(name),
                        LValue::Json(value) => EnumValue::Value(value),
                    })
                    .collect();
                with_container(container, |container: &ContainerSpec<'_>| {
                    if *tagged_when_buffered {
                        self.with_enum(spec, false, |spec: &EnumSpec<'_>| {
                            value_enum_schema(generator, container, &values, Some(spec))
                        })
                    } else {
                        value_enum_schema(generator, container, &values, None)
                    }
                })
            }
            DefBody::Enum {
                container, spec, ..
            } => {
                let schema: JsonSchema = self.with_enum(spec, false, |spec: &EnumSpec<'_>| {
                    enum_schema(generator, spec)
                });
                apply_container(container, schema)
            }
            DefBody::Forwarded(_) | DefBody::Pending => JsonSchema::default(),
        }
    }

    /// The body a derived type has under `#[serde(flatten)]` (`__json_schema_rs_flattened_body`).
    fn flattened_body(&self, def: &Def, generator: &mut SchemaGenerator) -> JsonSchema {
        written_body(def, generator, |generator: &mut SchemaGenerator| {
            let schema: JsonSchema = self.bare_flattened_body(def, generator);
            let extras: Option<&ExtraKeywords> = def
                .body
                .container()
                .and_then(|container: &LContainer| container.flattened_extras.as_ref());
            with_extras(generator, schema, extras)
        })
    }

    /// [`Graph::flattened_body`] without `extend`.
    fn bare_flattened_body(&self, def: &Def, generator: &mut SchemaGenerator) -> JsonSchema {
        match &def.body {
            DefBody::Newtype { spec, ty, .. } => {
                let ty: Ty<'_> = self.ty(*ty);
                with_newtype(spec, |spec: &NewtypeSpec<'_>| {
                    newtype_flattened(generator, spec, SchemaRef::DynFlattened(&ty))
                })
            }
            DefBody::ValueEnum {
                container, spec, ..
            }
            | DefBody::Enum {
                container, spec, ..
            } => {
                let schema: JsonSchema = self.with_enum(spec, true, |spec: &EnumSpec<'_>| {
                    enum_schema(generator, spec)
                });
                apply_container(container, schema)
            }
            _ => self.bare_body(def, generator),
        }
    }

    /// The `Ty`s and doc lines of an object's fields.
    fn object_tys<'g>(&'g self, object: &'g LObject) -> ObjectTys<'g> {
        ObjectTys {
            fields: object
                .fields
                .iter()
                .map(|field: &LField| self.ty(field.ty))
                .collect(),
            docs: object
                .fields
                .iter()
                .map(|field: &LField| field.doc.iter().map(String::as_str).collect())
                .collect(),
            flattens: object
                .flattens
                .iter()
                .map(|(_, ty): &(String, NodeId)| self.ty(*ty))
                .collect(),
        }
    }

    /// The field and flatten specs of an object.
    fn object_refs<'a>(&self, object: &'a LObject, tys: &'a ObjectTys<'a>) -> ObjectRefs<'a> {
        ObjectRefs {
            fields: object
                .tag
                .iter()
                .map(|(key, name): &(&'static str, String)| FieldSpec {
                    key,
                    constant: Some(name),
                    ..FieldSpec::BLANK
                })
                .chain(
                    object
                        .fields
                        .iter()
                        .zip(tys.fields.iter().zip(&tys.docs))
                        .map(|(field, (ty, doc))| field_spec(self, field, ty, doc)),
                )
                .chain(
                    object
                        .written
                        .iter()
                        .map(|(key, written): &(&'static str, WrittenOnly)| FieldSpec {
                            key,
                            written_only: Some(*written),
                            ..FieldSpec::BLANK
                        }),
                )
                .collect(),
            flattens: object
                .flattens
                .iter()
                .zip(&tys.flattens)
                .map(|((field, _), ty)| FlattenSpec {
                    field,
                    schema: SchemaRef::DynFlattened(ty),
                    keys: KeysRef::Dyn(ty),
                })
                .collect(),
        }
    }

    /// `f` of an object's `ObjectSpec`.
    fn with_object<R>(&self, object: &LObject, f: impl FnOnce(&ObjectSpec<'_>) -> R) -> R {
        let tys: ObjectTys<'_> = self.object_tys(object);
        let refs: ObjectRefs<'_> = self.object_refs(object, &tys);
        f(&object_spec(object, &refs))
    }

    /// `f` of an enum's `EnumSpec`, the one serde reads under `#[serde(flatten)]` when
    /// `flattened`.
    fn with_enum<R>(&self, spec: &LEnum, flattened: bool, f: impl FnOnce(&EnumSpec<'_>) -> R) -> R {
        let tys: Vec<VariantTys<'_>> = spec
            .variants
            .iter()
            .map(|variant: &LVariant| VariantTys {
                object: match &variant.shape {
                    LShape::Struct(object) => Some(self.object_tys(object)),
                    _ => None,
                },
                items: match &variant.shape {
                    LShape::Tuple { items, .. } => {
                        items.iter().map(|item: &NodeId| self.ty(*item)).collect()
                    }
                    _ => Vec::new(),
                },
                newtype: match &variant.shape {
                    LShape::Newtype { ty, .. } => Some(self.ty(*ty)),
                    _ => None,
                },
                doc: variant.doc.iter().map(String::as_str).collect(),
            })
            .collect();
        let objects: Vec<Option<ObjectRefs<'_>>> = spec
            .variants
            .iter()
            .zip(&tys)
            .map(|(variant, tys)| match (&variant.shape, &tys.object) {
                (LShape::Struct(object), Some(object_tys)) => {
                    Some(self.object_refs(object, object_tys))
                }
                _ => None,
            })
            .collect();
        let items: Vec<Vec<SchemaRef<'_>>> = tys
            .iter()
            .map(|tys: &VariantTys<'_>| {
                tys.items
                    .iter()
                    .map(|ty: &Ty<'_>| SchemaRef::Dyn(ty as &dyn DynType))
                    .collect()
            })
            .collect();
        let variants: Vec<VariantSpec<'_>> = spec
            .variants
            .iter()
            .zip(tys.iter().zip(objects.iter().zip(&items)))
            .map(|(variant, (tys, (object, items)))| VariantSpec {
                name: variant.name,
                aliases: &variant.aliases,
                doc: &tys.doc,
                shape: self.variant_shape(&variant.shape, tys, object.as_ref(), items),
                untagged: variant.untagged,
                other: variant.other,
            })
            .collect();
        f(&EnumSpec {
            tagging: spec.tagging,
            variants: &variants,
            denies: spec.denies,
            flattened,
        })
    }

    /// A variant's `VariantShape`.
    fn variant_shape<'a>(
        &self,
        shape: &'a LShape,
        tys: &'a VariantTys<'a>,
        object: Option<&'a ObjectRefs<'a>>,
        items: &'a [SchemaRef<'a>],
    ) -> VariantShape<'a> {
        match (shape, &tys.newtype, object) {
            (LShape::Newtype { reads_absent, .. }, Some(ty), _) => VariantShape::Newtype {
                schema: SchemaRef::Dyn(ty),
                flattened: SchemaRef::DynFlattened(ty),
                reads_absent: self.reads_absent_of(*reads_absent),
            },
            (LShape::SkippedNewtype { reads_absent }, _, _) => VariantShape::SkippedNewtype {
                reads_absent: self.reads_absent_of(*reads_absent),
            },
            (
                LShape::Tuple {
                    required, omitted, ..
                },
                _,
                _,
            ) => {
                if omitted.is_empty() {
                    VariantShape::Tuple {
                        items,
                        required: *required,
                    }
                } else {
                    VariantShape::OmittingTuple { items, omitted }
                }
            }
            (LShape::Struct(lowered), _, Some(refs)) => {
                VariantShape::Struct(object_spec(lowered, refs))
            }
            _ => VariantShape::Unit,
        }
    }

    /// A variant's `reads_absent`.
    fn reads_absent_of(&self, reads_absent: LReadsAbsent) -> bool {
        match reads_absent {
            LReadsAbsent::Const(reads_absent) => reads_absent,
            LReadsAbsent::Of(ty) => self.nodes[ty].reads_absent,
        }
    }

    /// Sets every node's `reads_absent`: what the type it forwards to reads, followed through
    /// wrappers, forwarding types and `transparent` structs; a chain that comes back to itself
    /// reads none.
    pub(super) fn settle_reads_absent(&mut self) {
        let mut settled: Vec<Option<bool>> = vec![None; self.nodes.len()];
        let mut chain: Vec<NodeId> = Vec::new();
        for start in 0..self.nodes.len() {
            let mut id: NodeId = start;
            let reads_absent: bool = loop {
                if let Some(known) = settled[id] {
                    break known;
                }
                // What a chain that comes back to itself reads.
                settled[id] = Some(false);
                chain.push(id);
                match self.next_in_chain(id) {
                    Ok(next) => id = next,
                    Err(own) => break own,
                }
            };
            for id in chain.drain(..) {
                settled[id] = Some(reads_absent);
            }
        }
        for (node, reads_absent) in self.nodes.iter_mut().zip(settled) {
            node.reads_absent = reads_absent.unwrap_or(false);
        }
    }

    /// The node whose `READS_ABSENT` node `id` has, or its own.
    fn next_in_chain(&self, id: NodeId) -> Result<NodeId, bool> {
        match &self.nodes[id].kind {
            Kind::Leaf(table) => Err(table.reads_absent),
            Kind::Optional(_) => Err(true),
            Kind::Wrapper(inner) => Ok(*inner),
            Kind::User(def) => match &self.defs[*def].body {
                DefBody::Forwarded(target) => Ok(*target),
                DefBody::Newtype {
                    ty,
                    transparent: true,
                    ..
                } => Ok(*ty),
                _ => Err(false),
            },
            _ => Err(false),
        }
    }
}

/// `build`, the body of `def`, left open when serde writes the type as another.
fn written_body(
    def: &Def,
    generator: &mut SchemaGenerator,
    build: impl Fn(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    if def
        .body
        .container()
        .is_some_and(|container: &LContainer| container.written_as_other)
    {
        left_open(generator, build)
    } else {
        build(generator)
    }
}

/// An object's `ObjectSpec` from its specs.
fn object_spec<'a>(object: &'a LObject, refs: &'a ObjectRefs<'a>) -> ObjectSpec<'a> {
    ObjectSpec {
        name: &object.name,
        fields: &refs.fields,
        flattens: &refs.flattens,
        denies: object.denies,
    }
}

/// A field's `FieldSpec`.
fn field_spec<'a>(
    graph: &Graph,
    field: &'a LField,
    ty: &'a Ty<'a>,
    doc: &'a [&'a str],
) -> FieldSpec<'a> {
    let required: bool = match field.required {
        LRequired::Const(required) => required,
        LRequired::UnlessReadsAbsent(of) => !graph.nodes[of].reads_absent,
    };
    FieldSpec {
        key: field.key,
        aliases: &field.aliases,
        schema: SchemaRef::Dyn(ty),
        required,
        positional: field.positional,
        doc,
        minimum: field.minimum,
        maximum: field.maximum,
        exclusive_minimum: field.exclusive_minimum,
        exclusive_maximum: field.exclusive_maximum,
        multiple_of: field.multiple_of,
        min_items: field.min_items,
        max_items: field.max_items,
        unique_items: field.unique_items,
        min_length: field.min_length,
        max_length: field.max_length,
        pattern: field.pattern.as_deref(),
        deprecated: field.deprecated,
        default: field
            .default
            .as_ref()
            .map(|default: &LDefault| match default {
                LDefault::String(value) => DefaultLiteral::String(value),
                LDefault::Bool(value) => DefaultLiteral::Bool(*value),
                LDefault::Number(value) => DefaultLiteral::Number(*value),
            }),
        extras: field.extras.as_ref().map(Extras::Held),
        // The run-time path reports a `transform` instead of running it.
        transform: None,
        written_only: None,
        omitted: field.omitted,
        explicit_option: field.explicit_option,
        constant: None,
        validation: field.validation.as_ref().map(LValidation::spec),
    }
}

/// `schema` with `extras`, if any, on top.
fn with_extras(
    generator: &mut SchemaGenerator,
    schema: JsonSchema,
    extras: Option<&ExtraKeywords>,
) -> JsonSchema {
    match extras {
        None => schema,
        Some(extras) => annotated(generator, schema, Extras::Held(extras)),
    }
}

/// `f` of a container's `ContainerSpec`.
fn with_container<R>(container: &LContainer, f: impl FnOnce(&ContainerSpec<'_>) -> R) -> R {
    let description: Vec<&str> = container.description.iter().map(String::as_str).collect();
    f(&ContainerSpec {
        title: container.title.as_deref(),
        description: &description,
        comment: container.comment.as_deref(),
        id: container.id.as_deref(),
    })
}

/// `schema` with a container's annotations on top.
fn apply_container(container: &LContainer, schema: JsonSchema) -> JsonSchema {
    with_container(container, |spec: &ContainerSpec<'_>| spec.apply(schema))
}

/// `f` of a newtype's `NewtypeSpec`.
fn with_newtype<R>(spec: &LNewtype, f: impl FnOnce(&NewtypeSpec<'_>) -> R) -> R {
    with_container(&spec.container, |container: &ContainerSpec<'_>| {
        f(&NewtypeSpec {
            container: *container,
            minimum: spec.minimum,
            maximum: spec.maximum,
            exclusive_minimum: spec.exclusive_minimum,
            exclusive_maximum: spec.exclusive_maximum,
            multiple_of: spec.multiple_of,
            min_length: spec.min_length,
            max_length: spec.max_length,
            pattern: spec.pattern.as_deref(),
            validation: spec.validation.as_ref().map(LValidation::spec),
        })
    })
}
