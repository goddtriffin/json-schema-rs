//! Run-time support for `#[derive(ToJsonSchema)]` (`json_schema_rs_macro`).
//!
//! The derive emits static data (one [`FieldSpec`] per struct field, one [`EnumValue`] per
//! value-enum variant, one [`SchemaFn`] per union variant) and a call to one of the
//! non-generic builders here, so the code it generates for a type is the same size whatever
//! the type's width: a struct with 800 fields compiles one call, not 800 inlined blocks.

#[cfg(feature = "source-equivalence")]
pub mod equivalence;

use super::anchors::Tables;
use super::{
    Closure, HiddenKeys, KeyNames, Reader, ReverseCodeGenError, ReverseCodeGenResult,
    SchemaGenerator, TargetDialect, ToJsonSchema, ToJsonSchemaKey, TwinKey, declares_identifier,
    escape_pointer_token, kernels, null_schema, parse_provisional_ref, pointer_to_fragment,
    provisional_ref, raw_declares_identifier, resource_uri,
};
use crate::json_schema::{JsonSchema, JsonType, Schema, SpecVersion, SubschemaPosition, TypeSet};
use crate::validator::ecma_regex;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::marker::PhantomData;

/// A preferred `$defs` key, given as a string or built only when a definition is first added,
/// so a type whose key takes work to build (a generic type's) pays for it once, not at every use.
pub trait DefinitionName {
    /// The key.
    fn definition_name(&self) -> Cow<'_, str>;
}

impl<T: AsRef<str> + ?Sized> DefinitionName for &T {
    fn definition_name(&self) -> Cow<'_, str> {
        Cow::Borrowed((**self).as_ref())
    }
}

/// A borrowed [`DefinitionName`], to pass one on without moving it.
pub(super) struct ByRef<'a, N: ?Sized>(pub(super) &'a N);

impl<N: DefinitionName + ?Sized> DefinitionName for ByRef<'_, N> {
    fn definition_name(&self) -> Cow<'_, str> {
        self.0.definition_name()
    }
}

/// A [`DefinitionName`] built by `F` when a definition is first added.
pub struct LazyName<F>(pub F);

impl<F: Fn() -> String> DefinitionName for LazyName<F> {
    fn definition_name(&self) -> Cow<'_, str> {
        Cow::Owned((self.0)())
    }
}

/// A type's `ToJsonSchema::json_schema_with`, as a fn pointer.
pub type SchemaFn = fn(&mut SchemaGenerator) -> JsonSchema;

/// A type's `ToJsonSchema::json_schema_flattened_keys`, as a fn pointer.
pub type KeysFn = fn(&mut KeyWalk) -> FlattenedKeys;

/// A type known only at run time, as the generator sees it: the object-safe mirror of
/// [`ToJsonSchema`], so the same specs describe a compiled type (through its fn pointers) and a
/// type read from source text (through this). `Sync`, so a spec that holds one can be a `static`.
pub trait DynType: Sync {
    /// [`ToJsonSchema::READS_ABSENT`].
    fn reads_absent(&self) -> bool;

    /// [`ToJsonSchema::json_schema_with`].
    fn schema(&self, generator: &mut SchemaGenerator) -> JsonSchema;

    /// [`ToJsonSchema::json_schema_flattened`].
    fn flattened(&self, generator: &mut SchemaGenerator) -> JsonSchema;

    /// [`ToJsonSchema::json_schema_flattened_keys`].
    fn flattened_keys(&self, visiting: &mut KeyWalk) -> FlattenedKeys;

    /// [`ToJsonSchemaKey::key_names`], `None` for a type serde does not read as a map key.
    fn key_names(&self, generator: &SchemaGenerator) -> Option<KeyNames>;

    /// The type's name as [`std::any::type_name`] prints it (`app::Page<app::User>`), which
    /// [`generic_name`] turns into a `$defs` key.
    fn type_name(&self) -> &str;
}

/// Where a spec gets a schema from: a compiled type's fn pointer, or a [`DynType`].
#[derive(Clone, Copy)]
pub enum SchemaRef<'a> {
    /// A compiled function (`ToJsonSchema::json_schema_with` or `json_schema_flattened`, or a
    /// field's `#[json_schema(schema_with = ...)]`).
    Static(SchemaFn),
    /// [`DynType::schema`] of the type.
    Dyn(&'a dyn DynType),
    /// [`DynType::flattened`] of the type.
    DynFlattened(&'a dyn DynType),
}

impl SchemaRef<'_> {
    /// The schema.
    #[inline]
    pub fn call(self, generator: &mut SchemaGenerator) -> JsonSchema {
        generator.handing_out(|generator: &mut SchemaGenerator| match self {
            SchemaRef::Static(schema) => schema(generator),
            SchemaRef::Dyn(ty) => ty.schema(generator),
            SchemaRef::DynFlattened(ty) => ty.flattened(generator),
        })
    }
}

impl std::fmt::Debug for SchemaRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchemaRef::Static(schema) => f.debug_tuple("Static").field(schema).finish(),
            SchemaRef::Dyn(ty) => f.debug_tuple("Dyn").field(&ty.type_name()).finish(),
            SchemaRef::DynFlattened(ty) => f
                .debug_tuple("DynFlattened")
                .field(&ty.type_name())
                .finish(),
        }
    }
}

/// Where a spec gets a type's flattened keys from: a compiled type's fn pointer, or a
/// [`DynType`].
#[derive(Clone, Copy)]
pub enum KeysRef<'a> {
    /// `ToJsonSchema::json_schema_flattened_keys`.
    Static(KeysFn),
    /// [`DynType::flattened_keys`].
    Dyn(&'a dyn DynType),
}

impl KeysRef<'_> {
    /// The keys.
    #[inline]
    pub fn call(self, visiting: &mut KeyWalk) -> FlattenedKeys {
        match self {
            KeysRef::Static(keys) => keys(visiting),
            KeysRef::Dyn(ty) => ty.flattened_keys(visiting),
        }
    }
}

impl std::fmt::Debug for KeysRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeysRef::Static(keys) => f.debug_tuple("Static").field(keys).finish(),
            KeysRef::Dyn(ty) => f.debug_tuple("Dyn").field(&ty.type_name()).finish(),
        }
    }
}

/// A compiled type's [`ToJsonSchema`] items as fn pointers, a [`DynType`] for a run-time type
/// graph that holds a compiled type (`u8`, `String`, `uuid::Uuid`).
#[derive(Clone, Copy)]
pub struct LeafVTable {
    /// [`std::any::type_name`] of the type.
    pub type_name: fn() -> &'static str,
    /// [`ToJsonSchema::READS_ABSENT`].
    pub reads_absent: bool,
    /// [`ToJsonSchema::json_schema_with`].
    pub schema: SchemaFn,
    /// [`ToJsonSchema::json_schema_flattened`].
    pub flattened: SchemaFn,
    /// [`ToJsonSchema::json_schema_flattened_keys`].
    pub flattened_keys: KeysFn,
    /// [`ToJsonSchemaKey::key_names`], when the type is a map key.
    pub key_names: Option<fn(&SchemaGenerator) -> KeyNames>,
}

impl LeafVTable {
    /// The table of `T`.
    #[must_use]
    pub const fn of<T: ToJsonSchema + ?Sized>() -> LeafVTable {
        LeafVTable {
            type_name: std::any::type_name::<T>,
            reads_absent: T::READS_ABSENT,
            schema: T::json_schema_with,
            flattened: T::json_schema_flattened,
            flattened_keys: T::json_schema_flattened_keys,
            key_names: None,
        }
    }

    /// The table of `T`, a map key type too.
    #[must_use]
    pub const fn of_key<T: ToJsonSchema + ToJsonSchemaKey + ?Sized>() -> LeafVTable {
        LeafVTable {
            key_names: Some(T::key_names),
            ..LeafVTable::of::<T>()
        }
    }
}

impl std::fmt::Debug for LeafVTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeafVTable")
            .field("type_name", &(self.type_name)())
            .finish_non_exhaustive()
    }
}

impl DynType for LeafVTable {
    fn reads_absent(&self) -> bool {
        self.reads_absent
    }

    fn schema(&self, generator: &mut SchemaGenerator) -> JsonSchema {
        (self.schema)(generator)
    }

    fn flattened(&self, generator: &mut SchemaGenerator) -> JsonSchema {
        (self.flattened)(generator)
    }

    fn flattened_keys(&self, visiting: &mut KeyWalk) -> FlattenedKeys {
        (self.flattened_keys)(visiting)
    }

    fn key_names(&self, generator: &SchemaGenerator) -> Option<KeyNames> {
        self.key_names.map(|names| names(generator))
    }

    fn type_name(&self) -> &str {
        (self.type_name)()
    }
}

thread_local! {
    /// The `json_schema` functions [`standalone_schema`] is inside of, outermost first.
    static RUNNING: RefCell<Vec<fn() -> ReverseCodeGenResult>> = const { RefCell::new(Vec::new()) };
}

/// Removes the innermost function from [`RUNNING`] when dropped, also when it panicked.
struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.with_borrow_mut(Vec::pop);
    }
}

/// `T::json_schema()`, which takes no generator that could tell that `T` is already being built.
///
/// # Errors
///
/// [`ReverseCodeGenError::RecursiveJsonSchema`] inside a call of the same function, which would
/// never end; else see [`ToJsonSchema::json_schema`].
pub fn standalone_schema<T: ToJsonSchema + ?Sized>() -> ReverseCodeGenResult {
    let function: fn() -> ReverseCodeGenResult = T::json_schema;
    // A function may have several addresses (one per codegen unit): the recursion then ends when
    // one comes up again.
    let recursive: bool = RUNNING.with_borrow(|running| {
        running
            .iter()
            .any(|outer| std::ptr::fn_addr_eq(*outer, function))
    });
    if recursive {
        return Err(vec![ReverseCodeGenError::RecursiveJsonSchema {
            type_name: std::any::type_name::<T>().to_string(),
        }]);
    }
    RUNNING.with_borrow_mut(|running| running.push(function));
    let _running: Running = Running;
    function()
}

/// [`generic_name`] of a type with `#[json_schema(rename = "...")]`: `rename` in place of the
/// type's own name (`Page<User>` renamed `Paged` is `Paged_for_User`).
#[must_use]
pub fn renamed_generic_name(rename: &str, type_name: &str) -> String {
    let arguments: usize = type_name.find('<').unwrap_or(type_name.len());
    let own: String = generic_name(&type_name[..arguments]);
    let name: String = generic_name(type_name);
    format!("{rename}{}", name.strip_prefix(&own).unwrap_or(&name))
}

/// The preferred `$defs` key of one instantiation of a derived generic type, from its
/// [`std::any::type_name`]: each path is cut to its last segment, and the arguments are spelled
/// out as schemars spells them (`Page<User>` is `Page_for_User`, `Pair<A, B>` is
/// `Pair_for_A_and_B`); a tuple is `Tuple_of_...`, `()` is `unit`, an array or slice is
/// `Array_of_...`, and lifetimes (`'_`) are left out. Two instantiations whose keys collide
/// still get separate definitions, suffixed as any shared name is.
#[must_use]
pub fn generic_name(type_name: &str) -> String {
    let mut name: String = String::new();
    let mut word: String = String::new();
    let mut chars = type_name.chars().peekable();
    // Appends `word` (an identifier or a number) to `name`, apart from a word just before it.
    let flush = |name: &mut String, word: &mut String| {
        if word.is_empty() {
            return;
        }
        if name.ends_with(|c: char| c.is_alphanumeric()) {
            name.push('_');
        }
        name.push_str(word);
        word.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            _ if c.is_alphanumeric() || c == '_' => word.push(c),
            // A path separator: only the last segment is kept.
            ':' => word.clear(),
            // A lifetime, and the comma after it.
            '\'' if chars.peek() == Some(&'_') => {
                chars.next();
                if chars.peek() == Some(&',') {
                    chars.next();
                }
            }
            _ => {
                flush(&mut name, &mut word);
                match c {
                    '<' => name.push_str("_for_"),
                    ',' | ';' => name.push_str("_and_"),
                    '(' if chars.peek() == Some(&')') => {
                        chars.next();
                        word.push_str("unit");
                        flush(&mut name, &mut word);
                    }
                    '(' => name.push_str("Tuple_of_"),
                    '[' => name.push_str("Array_of_"),
                    _ => {}
                }
            }
        }
    }
    flush(&mut name, &mut word);
    name
}

/// The `json_schema_with` of the type `T`, derived with the name `name`, that serde reads as `S`
/// (`#[serde(from = "S")]`, `try_from`): `S`'s schema, unless `T` holds itself with no named type
/// on the way, which gives it a definition of its own.
pub fn forwarded_schema<T: ?Sized, S: ToJsonSchema>(
    generator: &mut SchemaGenerator,
    name: impl DefinitionName,
) -> JsonSchema {
    forwarded_schema_by_id(
        generator,
        std::any::type_name::<T>(),
        name,
        SchemaRef::Static(S::json_schema_with),
    )
}

/// [`forwarded_schema`] of the type whose [`std::any::type_name`] is `id`, read as `schema`.
pub fn forwarded_schema_by_id(
    generator: &mut SchemaGenerator,
    id: &'static str,
    name: impl DefinitionName,
    schema: SchemaRef<'_>,
) -> JsonSchema {
    generator.forwarded_subschema(id, name, schema)
}

/// The `json_schema_flattened` of a `#[serde(flatten)]` field of the type `T` that serde may write
/// nothing for (`#[serde(skip_serializing_if = "...")]`).
pub fn omitted_flattened<T: ToJsonSchema + ?Sized>(generator: &mut SchemaGenerator) -> JsonSchema {
    let schema: JsonSchema = T::json_schema_flattened(generator);
    kernels::flattened_option(generator, schema)
}

/// The `json_schema_flattened` of the type `T` that serde reads as `S`.
pub fn forwarded_flattened<T: ?Sized, S: ToJsonSchema>(
    generator: &mut SchemaGenerator,
) -> JsonSchema {
    forwarded_flattened_by_id(
        generator,
        std::any::type_name::<T>(),
        SchemaRef::Static(S::json_schema_flattened),
    )
}

/// [`forwarded_flattened`] of the type whose [`std::any::type_name`] is `id`, read as
/// `flattened` (the flattened schema of the type serde reads it as).
pub fn forwarded_flattened_by_id(
    generator: &mut SchemaGenerator,
    id: &'static str,
    flattened: SchemaRef<'_>,
) -> JsonSchema {
    generator.forwarded_flattened(id, flattened)
}

/// The keys of named types that are the same wherever a [`KeyWalk`] meets them, by
/// [`ToJsonSchema::schema_id`], kept from one walk to the next.
pub(super) type SettledKeys = BTreeMap<&'static str, FlattenedKeys>;

/// One walk of `ToJsonSchema::json_schema_flattened_keys` over the types a type reads from the same
/// map.
#[derive(Debug, Default)]
pub struct KeyWalk {
    /// The types on the way, outermost first.
    path: Vec<&'static str>,
    /// The keys of each named type the walk has read, by [`ToJsonSchema::schema_id`], so a type
    /// many others hold is read once, and whether they depend on the way to it (a type below it
    /// holds one on the way again). Types that hold each other are read once a walk this way,
    /// rather than once for each way through them, which grows with the factorial of their
    /// number.
    known: BTreeMap<&'static str, (FlattenedKeys, bool)>,
    /// The outermost type of `path` that a type below the current one holds again, by index.
    reentered: Option<usize>,
}

impl KeyWalk {
    /// A walk that knows the keys earlier walks settled.
    pub(super) fn from_settled(settled: SettledKeys) -> KeyWalk {
        KeyWalk {
            known: settled
                .into_iter()
                .map(|(id, keys)| (id, (keys, false)))
                .collect(),
            ..KeyWalk::default()
        }
    }

    /// The keys this walk found the same wherever it met them, for the next walk.
    pub(super) fn into_settled(self) -> SettledKeys {
        self.known
            .into_iter()
            .filter(|(_, (_, by_way))| !by_way)
            .map(|(id, (keys, _))| (id, keys))
            .collect()
    }

    /// The keys of the named type `id`, which `read` finds, or `again` when `id` is on the way
    /// already (a type that holds itself), which ends the walk.
    pub fn named(
        &mut self,
        id: &'static str,
        again: FlattenedKeys,
        read: impl FnOnce(&mut KeyWalk) -> FlattenedKeys,
    ) -> FlattenedKeys {
        if let Some((keys, by_way)) = self.known.get(id) {
            if *by_way {
                // They depend on a way the walk took before, so everything on this one does. The
                // keys, and what the type says of itself (`first_only`, `content`, `denies`,
                // `closed`, `optional`, `endless`), are the same either way. `reads_unnamed` is
                // too: a type on a cycle meets a type on the way below it on every way, which
                // reads unnamed keys. `lenient` and `strict` lack only what the type on the way
                // adds: when that is lenient, so is the field that held it the first way, which
                // takes no key, so the parent that holds both ways is lenient and takes no strict
                // key after it.
                // `nested` may lack the enums met the second way: that leaves out only a
                // `FlattenKeyOrder` report of an outer type, as each type on the way judges its
                // own fields with keys read afresh (see `derive_flatten_each_other.rs`).
                self.reentered = Some(0);
            }
            return keys.clone();
        }
        if let Some(index) = self.path.iter().position(|visited| *visited == id) {
            self.reentered = Some(self.reentered.map_or(index, |outer| outer.min(index)));
            return again;
        }
        let depth: usize = self.path.len();
        let outside: Option<usize> = self.reentered.take();
        self.path.push(id);
        let keys: FlattenedKeys = read(self);
        self.path.truncate(depth);
        // A type that ended the walk outside this one makes the keys depend on the way here.
        self.reentered = self.reentered.filter(|&index| index < depth);
        let by_way: bool = self.reentered.is_some();
        self.known.insert(id, (keys.clone(), by_way));
        self.reentered = self.reentered.into_iter().chain(outside).min();
        keys
    }
}

/// Comes before each type [`forwarded_flattened_keys`] adds to `visiting`; no
/// [`ToJsonSchema::schema_id`] is equal to it.
const FORWARDED: &str = "from";

/// The `json_schema_flattened_keys` of the type `T` that serde reads as `S`. `visiting` holds the
/// types on the way, so one that holds itself with no named type between ends the walk; a named
/// type ends its own.
pub fn forwarded_flattened_keys<T, S: ToJsonSchema>(visiting: &mut KeyWalk) -> FlattenedKeys {
    // `PhantomData` keeps the name apart from the `schema_id` of a named type.
    forwarded_flattened_keys_by_id(
        visiting,
        std::any::type_name::<PhantomData<T>>(),
        KeysRef::Static(S::json_schema_flattened_keys),
    )
}

/// [`forwarded_flattened_keys`] of the type `id` (the [`std::any::type_name`] of
/// `PhantomData<T>`, which no `schema_id` equals), whose read type's keys are `keys`.
pub fn forwarded_flattened_keys_by_id(
    visiting: &mut KeyWalk,
    id: &'static str,
    keys: KeysRef<'_>,
) -> FlattenedKeys {
    let entry: [&'static str; 2] = [FORWARDED, id];
    let holds_itself: bool = visiting
        .path
        .rchunks_exact(entry.len())
        .take_while(|visited: &&[&'static str]| visited[0] == FORWARDED)
        .any(|visited: &[&'static str]| visited == entry);
    if holds_itself {
        return FlattenedKeys::ENDLESS;
    }
    let depth: usize = visiting.path.len();
    visiting.path.extend(entry);
    let keys: FlattenedKeys = keys.call(visiting);
    visiting.path.truncate(depth);
    keys
}

/// A numeric attribute literal, kept exactly as written: integers stay integers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NumberLiteral {
    /// A non-negative integer literal.
    Unsigned(u64),
    /// A negative integer literal.
    Signed(i64),
    /// A float literal.
    Float(f64),
}

impl NumberLiteral {
    /// The literal as a JSON number; `None` for a float that is not finite.
    #[must_use]
    pub fn to_number(self) -> Option<serde_json::Number> {
        match self {
            NumberLiteral::Unsigned(n) => Some(serde_json::Number::from(n)),
            NumberLiteral::Signed(n) => Some(serde_json::Number::from(n)),
            NumberLiteral::Float(f) => serde_json::Number::from_f64(f),
        }
    }
}

/// The literal of a field's `#[json_schema(default = ...)]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DefaultLiteral<'a> {
    /// A string literal.
    String(&'a str),
    /// A boolean literal.
    Bool(bool),
    /// An integer or float literal.
    Number(NumberLiteral),
}

impl DefaultLiteral<'_> {
    /// The literal as a JSON value; `None` for a float that is not finite.
    #[must_use]
    pub fn to_value(self) -> Option<serde_json::Value> {
        match self {
            DefaultLiteral::String(s) => Some(serde_json::Value::String(s.to_string())),
            DefaultLiteral::Bool(b) => Some(serde_json::Value::Bool(b)),
            DefaultLiteral::Number(n) => n.to_number().map(serde_json::Value::Number),
        }
    }
}

/// The keywords `deprecated`, `example` and `extend` set on a type or a field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtraKeywords {
    /// Sets `deprecated: true`.
    pub deprecated: bool,
    /// Each `#[json_schema(example = ...)]`, in order: `examples`.
    pub examples: Vec<serde_json::Value>,
    /// Each keyword of `#[json_schema(extend(...))]` and its value.
    pub extend: Vec<(String, serde_json::Value)>,
}

/// Where the [`ExtraKeywords`] of a type or a field come from.
#[derive(Debug, Clone, Copy)]
pub enum Extras<'a> {
    /// Built by a function (the derive's).
    Built(fn() -> ExtraKeywords),
    /// Built already.
    Held(&'a ExtraKeywords),
}

/// `schema` with `extras` on top. `deprecated` and `examples` replace what the schema has, then
/// each keyword of `extend` replaces the one of its name, whatever wrote it. A result that does
/// not read as a schema is a [`ReverseCodeGenError::InvalidSchema`] reported to `generator`, and
/// the schema is kept without `extend`.
pub fn annotated(
    generator: &mut SchemaGenerator,
    mut schema: JsonSchema,
    extras: Extras<'_>,
) -> JsonSchema {
    let ExtraKeywords {
        deprecated,
        examples,
        extend,
    } = match extras {
        Extras::Built(build) => build(),
        Extras::Held(held) => held.clone(),
    };
    if deprecated {
        schema.deprecated = Some(true);
    }
    if !examples.is_empty() {
        schema.examples = Some(examples);
    }
    if extend.is_empty() {
        return schema;
    }
    let mut closure: Option<Closure> = generator.take_closure(&schema);
    if extend
        .iter()
        .any(|(keyword, _): &(String, serde_json::Value)| names_keys(keyword))
        && let Some(Closure::Closed { open, .. }) = closure.take()
    {
        // The type says itself which keys it accepts, or replaces those the schema names.
        schema = *open;
    }
    let mut extend_with = |value: &mut serde_json::Value| {
        if let Some(object) = value.as_object_mut() {
            object.extend(extend.clone());
        }
    };
    let extended: JsonSchema = transformed(generator, schema, &mut extend_with);
    closure = closure.filter(|_| {
        !extend
            .iter()
            .any(|(keyword, _): &(String, serde_json::Value)| names_keys(keyword))
    });
    if let Some(Closure::Closed { open, .. }) = &mut closure {
        **open = transformed(generator, std::mem::take(&mut **open), &mut extend_with);
    }
    generator.set_closure(&extended, closure);
    extended
}

/// `build`'s schema, not closed under
/// [`AdditionalProperties::Deny`](super::AdditionalProperties::Deny), nor its own payloads: serde
/// may write the type in a shape the schema does not know (as another type, or as a variant it
/// does not read).
pub fn left_open(
    generator: &mut SchemaGenerator,
    build: impl Fn(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    if !generator.denies_unknown() || generator.writes() {
        return build(generator);
    }
    let reader: Reader = generator.reader;
    let schema: JsonSchema = generator
        .open_throughout(|generator: &mut SchemaGenerator| {
            generator.named_reading_of(reader, &build)
        })
        .0;
    generator.set_closure(&schema, Some(Closure::Unknown));
    schema
}

/// Whether `keyword` names the keys an object may hold, or refers to a schema that does: an
/// `extend` of it replaces keys the schema names.
fn names_keys(keyword: &str) -> bool {
    matches!(
        keyword,
        "$ref"
            | "$dynamicRef"
            | "$recursiveRef"
            | "extends"
            | "properties"
            | "patternProperties"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "allOf"
            | "anyOf"
            | "oneOf"
            | "if"
            | "then"
            | "else"
            | "dependentSchemas"
            | "dependencies"
    )
}

/// Every key the object of a derived type may hold: what an object closed by
/// [`AdditionalProperties::Deny`](super::AdditionalProperties::Deny) is closed over.
#[derive(Debug, Clone, Default)]
pub(crate) struct ObjectKeys {
    /// All of them, those of flattened fields included.
    names: BTreeSet<String>,
    /// Those the object's schema may not name: a key that is only written, and the keys of an
    /// `Option` whose part is left out of the schema.
    unnamed: BTreeSet<String>,
}

impl ObjectKeys {
    /// The keys `names`, which the schema names.
    fn of<'k>(names: impl IntoIterator<Item = &'k str>) -> ObjectKeys {
        ObjectKeys {
            names: names.into_iter().map(str::to_string).collect(),
            unnamed: BTreeSet::new(),
        }
    }

    /// These keys and `other`'s.
    fn and(mut self, other: ObjectKeys) -> ObjectKeys {
        self.names.extend(other.names);
        self.unnamed.extend(other.unnamed);
        self
    }
}

/// The keys the object of `schema`, which was just built, may hold; `None` when it may hold any
/// (a map) or does not say (a hand-written type). A schema of no object holds none.
fn object_keys(generator: &mut SchemaGenerator, schema: &JsonSchema) -> Option<ObjectKeys> {
    match generator.take_closure(schema) {
        Some(Closure::Outer(keys)) => Some(keys),
        Some(Closure::Closed { keys, .. }) => keys,
        Some(Closure::Unknown) => None,
        None => (is_unit(schema)
            || schema
                .type_
                .is_some_and(|types: TypeSet| !types.contains(JsonType::Object)))
        .then(ObjectKeys::default),
    }
}

/// `object`, which holds no other key than `keys` (`None`: unknown), closed over them under
/// [`AdditionalProperties::Deny`](super::AdditionalProperties::Deny). An object that is part of
/// another one stays open, as does one that serde reads with any key (`closes` is false) and one
/// whose keys only its parts name where no keyword can close over those.
fn closed_object(
    generator: &mut SchemaGenerator,
    open: JsonSchema,
    keys: Option<ObjectKeys>,
    closes: bool,
) -> JsonSchema {
    let (Some(keys), true) = (keys, generator.tracks_keys()) else {
        generator.set_closure(&open, None);
        return open;
    };
    if generator.merged()
        || !closes
        || !names_all(&open, &keys) && closing_over_parts(generator) == ClosingOverParts::Impossible
    {
        generator.set_closure(&open, Some(Closure::Outer(keys)));
        return open;
    }
    let mut object: JsonSchema = open.clone();
    close_over(&mut object, &keys, closing_over_parts(generator));
    generator.set_closure(
        &object,
        Some(Closure::Closed {
            open: Box::new(open),
            keys: Some(keys),
        }),
    );
    object
}

/// How an object is closed over the keys its `allOf` parts name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClosingOverParts {
    /// With `unevaluatedProperties`, which sees those keys. Drafts 04 to 07 have it rewritten.
    Unevaluated,
    /// With `additionalProperties`, the object naming every key itself.
    ListingKeys,
    /// It is not: the rewrite does not enter a nested resource.
    Impossible,
}

/// Whether every dialect that [`ClosingOverParts::ListingKeys`] closes can write the one-key
/// branches of the flattened externally tagged enum `inner`. A variant with aliases has a `oneOf` of
/// its names as its branch, and drafts 0 to 3 cannot write a `oneOf` inside a `oneOf` exactly.
fn has_plain_branches(inner: &JsonSchema) -> bool {
    !inner
        .one_of
        .iter()
        .flatten()
        .any(|branch: &Schema| matches!(branch, Schema::Object(names) if names.one_of.is_some()))
}

/// How the object being built is closed over the keys its parts name.
fn closing_over_parts(generator: &SchemaGenerator) -> ClosingOverParts {
    match generator.settings.written() {
        TargetDialect::OpenApi30
        | TargetDialect::Draft00
        | TargetDialect::Draft01
        | TargetDialect::Draft02
        | TargetDialect::Draft03 => ClosingOverParts::ListingKeys,
        TargetDialect::Draft04
        | TargetDialect::Draft05
        | TargetDialect::Draft06
        | TargetDialect::Draft07
            if generator.in_nested_resource() =>
        {
            ClosingOverParts::Impossible
        }
        _ => ClosingOverParts::Unevaluated,
    }
}

/// Whether `object` names each of `keys` itself, or can.
fn names_all(object: &JsonSchema, keys: &ObjectKeys) -> bool {
    keys.names
        .iter()
        .all(|key: &String| object.properties.contains_key(key) || keys.unnamed.contains(key))
}

/// Closes `object` over `keys`: with `additionalProperties` when it names them all, else as
/// [`closing_over_parts`] says.
fn close_over(object: &mut JsonSchema, keys: &ObjectKeys, over_parts: ClosingOverParts) {
    let names_all: bool = names_all(object, keys);
    let lists_keys: bool = over_parts == ClosingOverParts::ListingKeys;
    let added: &BTreeSet<String> = if lists_keys {
        &keys.names
    } else {
        &keys.unnamed
    };
    for key in added {
        object
            .properties
            .entry(key.clone())
            .or_insert(Schema::Bool(true));
    }
    if names_all || lists_keys {
        object.additional_properties = Some(Schema::Bool(false));
    } else {
        object.extensions.insert(
            "unevaluatedProperties".to_string(),
            serde_json::Value::Bool(false),
        );
    }
}

/// How serde reads a field as an element of a positional sequence, where it cannot be absent
/// except at the end.
#[derive(Debug, Clone, Copy)]
pub struct Positional {
    /// Whether the field is written `Option` and has its inner type's schema (see
    /// [`FieldSpec::schema`]): serde reads `null` as `None`.
    pub stripped_option: bool,
    /// `#[serde(default)]` on the field or its container: serde fills the field in when the
    /// sequence ends before it.
    pub serde_default: bool,
}

/// One property of a derived struct: its key, its type's schema and the field's attributes.
///
/// Each attribute that is present replaces the corresponding keyword of the type's schema;
/// an absent one keeps it.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is an attribute of its own"
)]
pub struct FieldSpec<'a> {
    /// The JSON property key (`#[serde(rename)]` or the field name).
    pub key: &'static str,
    /// The field's `#[serde(alias = "...")]` keys, which serde reads as `key`.
    pub aliases: &'a [&'static str],
    /// The schema of the field's type (one `Option` stripped for an optional field).
    pub schema: SchemaRef<'a>,
    /// Whether the field is required: its key is in `required`, or, for an aliased field,
    /// exactly one of its names is present.
    pub required: bool,
    /// How serde reads the field as an element of the sequence a struct variant is also read
    /// from (see [`positional_schema`]).
    pub positional: Positional,
    /// The field's `///` doc lines, as written (see [`doc_description`]).
    pub doc: &'a [&'a str],
    /// `#[json_schema(minimum = N)]`.
    pub minimum: Option<NumberLiteral>,
    /// `#[json_schema(maximum = N)]`.
    pub maximum: Option<NumberLiteral>,
    /// `#[json_schema(exclusive_minimum = N)]`.
    pub exclusive_minimum: Option<NumberLiteral>,
    /// `#[json_schema(exclusive_maximum = N)]`.
    pub exclusive_maximum: Option<NumberLiteral>,
    /// `#[json_schema(multiple_of = N)]`.
    pub multiple_of: Option<NumberLiteral>,
    /// `#[json_schema(min_items = N)]`.
    pub min_items: Option<u64>,
    /// `#[json_schema(max_items = N)]`.
    pub max_items: Option<u64>,
    /// `#[json_schema(unique_items)]`: sets `uniqueItems: true`.
    pub unique_items: bool,
    /// `#[json_schema(min_length = N)]`.
    pub min_length: Option<u64>,
    /// `#[json_schema(max_length = N)]`.
    pub max_length: Option<u64>,
    /// `#[json_schema(pattern = "...")]`.
    pub pattern: Option<&'a str>,
    /// `#[json_schema(deprecated)]` (or `deprecated = true`): sets `deprecated: true`.
    pub deprecated: bool,
    /// `#[json_schema(default = ...)]`: replaces the type's `default` (a non-finite float
    /// literal removes it).
    pub default: Option<DefaultLiteral<'a>>,
    /// `#[json_schema(example = ..., extend(...))]` (see [`annotated`]).
    pub extras: Option<Extras<'a>>,
    /// `#[json_schema(transform = expr)]`: runs `expr` on the field's schema (see
    /// [`transformed`]) after every other attribute.
    pub transform: Option<TransformFn>,
    /// Set when this is no field serde reads but what else the type writes.
    pub written_only: Option<WrittenOnly>,
    /// When serde writes the object without the field.
    pub omitted: Omitted,
    /// Whether the field is an `Option` whose schema `#[json_schema(with = ..)]` or
    /// `#[json_schema(schema_with = ..)]` gives: serde still writes `null` for `None`.
    pub explicit_option: bool,
    /// The one string the property holds instead of a value of `schema`: the name a struct with
    /// `#[serde(tag = "...")]` writes under its tag.
    pub constant: Option<&'a str>,
    /// The rules of the `validator` and `garde` crates on the field.
    pub validation: Option<Validation<'a>>,
}

/// What the `#[validate(...)]` and `#[garde(...)]` rules of a field say of its JSON, which
/// [`ReverseCodeGenSettings::validation_attributes`](super::ReverseCodeGenSettings::validation_attributes)
/// asks for.
#[derive(Debug, Clone, Copy)]
pub struct Validation<'a> {
    /// The field's `Option` must be `Some`.
    pub required: bool,
    /// The constraints on the value, then on its items, then on theirs, as deep as there are any.
    pub levels: &'a [Constraints],
}

/// The constraints `validator` and `garde` rules put on one value.
#[derive(Debug, Clone, Copy)]
pub struct Constraints {
    /// `minimum`.
    pub minimum: Option<NumberLiteral>,
    /// `maximum`.
    pub maximum: Option<NumberLiteral>,
    /// `exclusiveMinimum`.
    pub exclusive_minimum: Option<NumberLiteral>,
    /// `exclusiveMaximum`.
    pub exclusive_maximum: Option<NumberLiteral>,
    /// `minLength`.
    pub min_length: Option<u64>,
    /// `maxLength`.
    pub max_length: Option<u64>,
    /// `minItems`.
    pub min_items: Option<u64>,
    /// `maxItems`.
    pub max_items: Option<u64>,
    /// `minProperties`.
    pub min_properties: Option<u64>,
    /// `maxProperties`.
    pub max_properties: Option<u64>,
    /// The patterns the string matches, all of them.
    pub patterns: &'static [&'static str],
    /// The pattern no string matches.
    pub excluded: Option<&'static str>,
    /// The formats the string has one of.
    pub formats: &'static [&'static str],
}

impl Constraints {
    /// No constraint: the base one takes what it does not set from.
    pub const NONE: Constraints = Constraints {
        minimum: None,
        maximum: None,
        exclusive_minimum: None,
        exclusive_maximum: None,
        min_length: None,
        max_length: None,
        min_items: None,
        max_items: None,
        min_properties: None,
        max_properties: None,
        patterns: &[],
        excluded: None,
        formats: &[],
    };

    /// Puts the constraints that `dialect` can say on `schema`.
    fn apply(&self, schema: &mut JsonSchema, dialect: TargetDialect) {
        // Drafts 0 to 3 have no keyword for the number of keys, and no other way to say it. The
        // `disallow` of drafts 0 to 2 names only types.
        let (counts_keys, excludes): (bool, bool) = match dialect {
            TargetDialect::Draft00 | TargetDialect::Draft01 | TargetDialect::Draft02 => {
                (false, false)
            }
            TargetDialect::Draft03 => (false, true),
            _ => (true, true),
        };
        let number = |literal: Option<NumberLiteral>| literal.and_then(NumberLiteral::to_number);
        set(&mut schema.minimum, number(self.minimum));
        set(&mut schema.maximum, number(self.maximum));
        set(
            &mut schema.exclusive_minimum,
            number(self.exclusive_minimum),
        );
        set(
            &mut schema.exclusive_maximum,
            number(self.exclusive_maximum),
        );
        set(&mut schema.min_length, self.min_length);
        set(&mut schema.max_length, self.max_length);
        set(&mut schema.min_items, self.min_items);
        set(&mut schema.max_items, self.max_items);
        if counts_keys {
            for (keyword, count) in [
                ("minProperties", self.min_properties),
                ("maxProperties", self.max_properties),
            ] {
                if let Some(count) = count {
                    schema.extensions.insert(keyword.to_string(), count.into());
                }
            }
        }
        if let Some((first, rest)) = self.patterns.split_first() {
            schema.pattern = Some((*first).to_string());
            if !rest.is_empty() {
                let rest = rest.iter().map(|pattern: &&str| JsonSchema {
                    pattern: Some((*pattern).to_string()),
                    ..JsonSchema::default()
                });
                schema.all_of = Some(rest.map(Schema::from).collect());
            }
        }
        if let Some(pattern) = self.excluded.filter(|_: &&str| excludes) {
            // Without the type, `null` and every other value but a string would match too.
            schema.extensions.insert(
                "not".to_string(),
                serde_json::json!({"type": "string", "pattern": pattern}),
            );
        }
        match self.formats {
            [] => {}
            [format] => schema.format = Some((*format).to_string()),
            formats => {
                let formats = formats.iter().map(|format: &&str| JsonSchema {
                    format: Some((*format).to_string()),
                    ..JsonSchema::default()
                });
                schema.any_of = Some(formats.map(Schema::from).collect());
            }
        }
    }
}

/// Sets `keyword` to `value`, if there is one.
fn set<T>(keyword: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *keyword = value;
    }
}

/// `schema`, a field's type's, with the constraints of the field's `validation` that the generator's
/// settings ask for.
fn validated(
    generator: &SchemaGenerator,
    mut schema: JsonSchema,
    validation: Option<Validation<'_>>,
) -> JsonSchema {
    let Some(validation) = validation.filter(|_: &Validation<'_>| generator.reads_validation())
    else {
        return schema;
    };
    let dialect: TargetDialect = generator.settings.written();
    let mut value: Option<&mut JsonSchema> = Some(&mut schema);
    for constraints in validation.levels {
        let Some(constrained) = value else {
            break;
        };
        constraints.apply(constrained, dialect);
        value = match &mut constrained.items {
            Some(Schema::Object(items)) => Some(items),
            Some(Schema::Bool(_)) | None => None,
        };
    }
    schema
}

/// Whether the rules of `field` that the generator's settings ask for make its `Option` be `Some`.
fn must_be_some(generator: &SchemaGenerator, field: &FieldSpec<'_>) -> bool {
    generator.reads_validation()
        && field
            .validation
            .is_some_and(|validation: Validation<'_>| validation.required)
}

/// Whether an object serde reads must have `field`.
fn reads_required(generator: &SchemaGenerator, field: &FieldSpec<'_>) -> bool {
    // A default is a value, so the rule passes without the key.
    field.required || !field.positional.serde_default && must_be_some(generator, field)
}

/// When serde writes an object without one of its fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Omitted {
    /// Never: the field is always written.
    Never,
    /// Whenever its `#[serde(skip_serializing_if = "...")]` says so.
    Sometimes,
    /// When it is `None` (`skip_serializing_if = "Option::is_none"`), so `null` is never written
    /// for it.
    WhenNone,
}

/// What a derived type writes beside the fields serde reads, which an object closed by
/// [`AdditionalProperties::Deny`](super::AdditionalProperties::Deny) accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrittenOnly {
    /// The key [`FieldSpec::key`]: a `skip_deserializing` field, or the
    /// `rename(serialize = ..)` name of one that is read.
    Key,
    /// Keys the type does not say (a flattened field with `skip_deserializing`): the object
    /// stays open.
    Unknown,
}

impl FieldSpec<'_> {
    /// A field with no attribute: the base a spec takes the attributes it does not set from
    /// (its `key`, `schema`, `required` and `positional` are placeholders each spec sets).
    pub const BLANK: FieldSpec<'static> = FieldSpec {
        key: "",
        aliases: &[],
        schema: SchemaRef::Static(empty_schema),
        required: false,
        positional: Positional {
            stripped_option: false,
            serde_default: false,
        },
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
        extras: None,
        transform: None,
        written_only: None,
        omitted: Omitted::Never,
        explicit_option: false,
        constant: None,
        validation: None,
    };
}

/// The schema `{}`: [`FieldSpec::BLANK`]'s placeholder.
fn empty_schema(_generator: &mut SchemaGenerator) -> JsonSchema {
    JsonSchema::default()
}

/// A field's `#[json_schema(transform = expr)]`, as a function of the generator and the schema.
pub type TransformFn = fn(&mut SchemaGenerator, JsonSchema) -> JsonSchema;

/// `schema` rewritten by `transform` (a `#[json_schema(transform = expr)]`): written as JSON,
/// transformed, and read back. A result that is not a schema object (a boolean, or JSON that
/// does not read as a schema) is a [`ReverseCodeGenError::InvalidSchema`] reported to
/// `generator`, and `schema` is kept as it was.
pub fn transformed<T: super::transform::Transform + ?Sized>(
    generator: &mut SchemaGenerator,
    schema: JsonSchema,
    transform: &mut T,
) -> JsonSchema {
    let closure: Option<Closure> = generator.take_closure(&schema);
    let before: Option<JsonSchema> = closure.is_some().then(|| schema.clone());
    let mut value: serde_json::Value = super::to_json(&schema);
    transform.transform(&mut value);
    let mut errors: Vec<ReverseCodeGenError> = Vec::new();
    let read: Option<JsonSchema> = if value.is_object() {
        super::read_back::<JsonSchema>(value, &schema, &mut errors)
    } else {
        errors.push(ReverseCodeGenError::InvalidSchema {
            json: value.to_string(),
            reason: "a transform must leave a schema object".to_string(),
        });
        None
    };
    generator.report_errors(errors);
    let rewritten: JsonSchema = read.unwrap_or(schema);
    if before.is_some_and(|before: JsonSchema| before == rewritten) {
        generator.set_closure(&rewritten, closure);
    }
    rewritten
}

/// The schema of the value serde writes for `field`, before the field's own attributes.
fn written_value(generator: &mut SchemaGenerator, field: &FieldSpec<'_>) -> JsonSchema {
    if let Some(constant) = field.constant {
        return string_values(vec![serde_json::Value::String(constant.to_string())]);
    }
    let schema: JsonSchema = field.schema.call(generator);
    let writes_null: bool = (field.positional.stripped_option || field.explicit_option)
        && field.omitted != Omitted::WhenNone;
    if writes_null && !accepts_null(&schema) {
        kernels::nullable(schema)
    } else {
        schema
    }
}

/// Whether `schema` is one [`kernels::nullable`] widened already.
fn accepts_null(schema: &JsonSchema) -> bool {
    let null: JsonSchema = null_schema();
    let nullable_types: bool = schema
        .type_
        .is_some_and(|types: TypeSet| types.contains(JsonType::Null));
    let nullable_branches: Option<JsonSchema> = schema.any_of.as_ref().and_then(|branches| {
        branches.contains(&Schema::from(null)).then(|| JsonSchema {
            any_of: schema.any_of.clone(),
            ..JsonSchema::default()
        })
    });
    nullable_branches.as_ref() == Some(schema)
        || nullable_types && kernels::nullable(schema.clone()) == *schema
}

/// The specs of `fields` that serde reads.
fn read_fields<'s, 'a>(
    fields: &'s [FieldSpec<'a>],
) -> impl DoubleEndedIterator<Item = &'s FieldSpec<'a>> + Clone {
    fields
        .iter()
        .filter(|field: &&FieldSpec<'a>| field.written_only.is_none())
}

/// The `properties` and `required` of a derived struct, from its fields in declaration order.
///
/// Each field's schema is `field.schema`'s with the field's attributes applied on
/// top, under its key and each of its aliases. `required` lists the keys of the required fields
/// without aliases in field order, and is `None` when there are none; what an aliased field's
/// names require is a separate constraint.
///
/// Of a written object, `required` lists every field that is always written, and no field has an
/// alias.
pub fn object_properties(
    generator: &mut SchemaGenerator,
    fields: &[FieldSpec<'_>],
) -> (BTreeMap<String, Schema>, Option<Vec<String>>) {
    let mut properties: BTreeMap<String, Schema> = BTreeMap::new();
    let mut required: Vec<String> = Vec::new();
    let writes: bool = generator.writes();
    for field in read_fields(fields) {
        let must_be_some: bool = must_be_some(generator, field);
        let schema: JsonSchema = if writes && !must_be_some {
            written_value(generator, field)
        } else {
            field.schema.call(generator)
        };
        let mut schema: JsonSchema = validated(generator, schema, field.validation);
        schema.description = doc_description(field.doc).or(schema.description);
        schema.minimum = field
            .minimum
            .and_then(NumberLiteral::to_number)
            .or(schema.minimum);
        schema.maximum = field
            .maximum
            .and_then(NumberLiteral::to_number)
            .or(schema.maximum);
        schema.exclusive_minimum = field
            .exclusive_minimum
            .and_then(NumberLiteral::to_number)
            .or(schema.exclusive_minimum);
        schema.exclusive_maximum = field
            .exclusive_maximum
            .and_then(NumberLiteral::to_number)
            .or(schema.exclusive_maximum);
        schema.multiple_of = field
            .multiple_of
            .and_then(NumberLiteral::to_number)
            .or(schema.multiple_of);
        schema.min_items = field.min_items.or(schema.min_items);
        schema.max_items = field.max_items.or(schema.max_items);
        schema.unique_items = field.unique_items.then_some(true).or(schema.unique_items);
        schema.min_length = field.min_length.or(schema.min_length);
        schema.max_length = field.max_length.or(schema.max_length);
        schema.pattern = field.pattern.map(str::to_string).or(schema.pattern);
        schema.deprecated = field.deprecated.then_some(true).or(schema.deprecated);
        if let Some(default) = field.default {
            schema.default_value = default.to_value();
        }
        if let Some(extras) = field.extras {
            schema = annotated(generator, schema, extras);
        }
        if let Some(transform) = field.transform {
            schema = transform(generator, schema);
        }
        let always_there: bool = if writes {
            field.omitted == Omitted::Never || must_be_some && field.omitted == Omitted::WhenNone
        } else {
            reads_required(generator, field) && field.aliases.is_empty()
        };
        if always_there {
            required.push(field.key.to_string());
        }
        if !writes {
            for alias in field.aliases {
                properties.insert((*alias).to_string(), Schema::from(schema.clone()));
            }
        }
        properties.insert(field.key.to_string(), Schema::from(schema));
    }
    let required: Option<Vec<String>> = (!required.is_empty()).then_some(required);
    (properties, required)
}

/// What an aliased field's names require of the object: serde reads the field from any one of
/// them and rejects a second as a duplicate, so a required field's names are a `oneOf` of
/// single-key `required` sets, and an optional field's are `not` any two together.
fn alias_constraints(generator: &SchemaGenerator, fields: &[FieldSpec<'_>]) -> Vec<Schema> {
    let required_one = |key: &str| -> Schema {
        Schema::from(JsonSchema {
            required: Some(vec![key.to_string()]),
            ..JsonSchema::default()
        })
    };
    let mut constraints: Vec<Schema> = Vec::new();
    for field in read_fields(fields).filter(|field| !field.aliases.is_empty()) {
        let names: Vec<&str> = std::iter::once(field.key)
            .chain(field.aliases.iter().copied())
            .collect();
        if reads_required(generator, field) {
            constraints.push(Schema::from(JsonSchema {
                one_of: Some(names.iter().map(|name| required_one(name)).collect()),
                ..JsonSchema::default()
            }));
            continue;
        }
        let mut pairs: Vec<serde_json::Value> = Vec::new();
        for (index, first) in names.iter().enumerate() {
            for second in &names[index + 1..] {
                pairs.push(serde_json::json!({ "required": [first, second] }));
            }
        }
        let forbidden: serde_json::Value = if pairs.len() == 1 {
            pairs.pop().unwrap_or(serde_json::Value::Bool(true))
        } else {
            serde_json::json!({ "anyOf": pairs })
        };
        let mut constraint: JsonSchema = JsonSchema::default();
        constraint.extensions.insert("not".to_string(), forbidden);
        constraints.push(Schema::from(constraint));
    }
    constraints
}

/// The description from doc lines: each line trimmed, joined with `\n`, leading and trailing
/// blank lines removed; `None` when no text remains.
#[must_use]
pub fn doc_description(lines: &[&str]) -> Option<String> {
    let trimmed: Vec<&str> = lines.iter().map(|line: &&str| line.trim()).collect();
    let joined: String = trimmed.join("\n").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// The value of one variant of a derived value enum.
#[derive(Debug, Clone, Copy)]
pub enum EnumValue<'a> {
    /// The variant's serde name, as a string.
    Name(&'a str),
    /// The variant's `#[json_schema(value = <JSON literal>)]`, built by a function.
    Json(fn() -> serde_json::Value),
    /// The variant's `#[json_schema(value = <JSON literal>)]`, built already.
    Value(&'a serde_json::Value),
}

impl EnumValue<'_> {
    /// The variant's JSON value.
    #[must_use]
    pub fn to_value(self) -> serde_json::Value {
        match self {
            EnumValue::Name(name) => serde_json::Value::String(name.to_string()),
            EnumValue::Json(value) => value(),
            EnumValue::Value(value) => value.clone(),
        }
    }
}

/// The `enum` and `const` of a derived value enum: `const` for one variant, else `enum` of
/// every variant's value in order (`[]` for no variants).
#[must_use]
pub fn value_enum_keywords(
    values: &[EnumValue<'_>],
) -> (Option<Vec<serde_json::Value>>, Option<serde_json::Value>) {
    if let [value] = values {
        (None, Some(value.to_value()))
    } else {
        (
            Some(values.iter().map(|value| value.to_value()).collect()),
            None,
        )
    }
}

/// The keys serde takes out of its parent's map when it reads a type under `#[serde(flatten)]`
/// (`ToJsonSchema::json_schema_flattened_keys`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact of how serde reads the type"
)]
pub struct FlattenedKeys {
    /// Every key serde may take.
    pub keys: &'static [&'static str],
    /// The names (key and aliases) of each field of `keys` with two or more of them that serde
    /// sees. serde takes the second one it finds out of the map, then rejects the type as a
    /// duplicate field, leaving the keys after it (see `leftover_check`).
    pub alias_groups: &'static [&'static [&'static str]],
    /// Whether serde takes only the first of `keys` it finds in map order, as an externally
    /// tagged enum's `deserialize_enum` takes one variant's entry, rather than each one present,
    /// as `deserialize_struct` does.
    pub first_only: bool,
    /// An adjacently tagged enum's content key, one of `keys`, and the tags serde reads. serde
    /// reads the tag and the content in map order, so when the tag comes first and serde rejects
    /// it, the content stays in the map: an `Option` of the enum may leave it to later readers.
    /// It takes each other key whenever it is there, as it reads it before it can fail.
    pub content: Option<AdjacentContent>,
    /// The externally tagged enums flattened inside the type (a struct that flattens, or a
    /// variant of an internally tagged or untagged enum), at any depth, that may see two or more
    /// of their keys. The type takes none of them from the parent's map (it reads a copy), so
    /// the parent's other readers see every one of them.
    pub nested: Vec<FirstOnlyKeys>,
    /// Whether the type is `#[serde(deny_unknown_fields)]`, so it rejects every key of a map it
    /// is handed whole and does not read, as the payload of an internally tagged or untagged
    /// newtype variant is (serde reads it from a buffered copy of the map).
    pub denies: bool,
    /// Whether serde, reading the type under `#[serde(flatten)]`, rejects every key it sees and
    /// does not read: a `deny_unknown_fields` type that reads the map whole (a struct that
    /// flattens, an internally tagged or untagged enum whose every variant denies). It sees
    /// every key no earlier reader took, a later flattened field's included.
    pub closed: bool,
    /// Whether the type may read keys that are neither among [`FlattenedKeys::keys`] nor its
    /// schema's properties: a map (or any type that reads the map whole, the default), or a
    /// derived struct or enum with such a type flattened inside it.
    pub reads_unnamed: bool,
    /// Whether a field flattened inside the type, at any depth, is [`FlattenedKeys::optional`], so
    /// serde may read the type without reading every key its schema names.
    pub lenient: bool,
    /// The keys a [`FlattenedKeys::lenient`] type always reads when they are there: it is an error
    /// when one does not match the schema that the type's own schema has for it.
    pub strict: BTreeSet<&'static str>,
    /// Whether serde reads the type as an `Option`, itself or inside a `Box`, a newtype, a
    /// transparent struct or a `from` type: it gives `None` when the inner type rejects the map.
    /// The payload of an internally tagged or untagged newtype variant is never `None`, as serde
    /// reads it from a value that is there.
    pub optional: bool,
    /// Whether the type holds itself with no struct or enum between, so that serde, reading it
    /// from a map, never ends: not even an `Option` gives `None`. Meaningful only in the keys of
    /// a type read on its own, as a type on the way may also end the walk of one that holds it.
    pub endless: bool,
}

impl FlattenedKeys {
    /// No key: the type reads the map whole, or is not read from it.
    pub const NONE: FlattenedKeys = FlattenedKeys {
        keys: &[],
        alias_groups: &[],
        first_only: false,
        content: None,
        nested: Vec::new(),
        denies: false,
        closed: false,
        reads_unnamed: true,
        lenient: false,
        strict: BTreeSet::new(),
        optional: false,
        endless: false,
    };

    /// A type that holds itself, where the walk ends.
    pub const ENDLESS: FlattenedKeys = {
        let mut keys: FlattenedKeys = FlattenedKeys::NONE;
        keys.endless = true;
        keys
    };
}

/// The content key of a flattened adjacently tagged enum ([`FlattenedKeys::content`]), and the
/// tags serde reads when the tag comes before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjacentContent {
    /// The content key.
    pub key: &'static str,
    /// The tag key.
    pub tag: &'static str,
    /// The names and aliases of the variants serde reads: a tag before the content is read as a
    /// string naming one of them, or any string when [`AdjacentContent::any_tag`].
    pub tags: &'static [&'static str],
    /// Whether a `#[serde(other)]` variant reads every string tag.
    pub any_tag: bool,
}

/// A flattened externally tagged enum, taking the first of its keys serde finds, inside a
/// flattened struct or enum variant ([`FlattenedKeys::nested`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstOnlyKeys {
    /// The flattened fields from the struct down to the enum, joined with `.` (`p.e`), with the
    /// Rust name of each enum variant on the way (`t.V.e`).
    pub field: String,
    /// The two or more keys of the enum it may see: its names and aliases less the keys the
    /// structs on the way take first.
    pub keys: BTreeSet<&'static str>,
}

/// The [`FirstOnlyKeys`] of the flattened field `field`, whose type takes `keys`, beside the
/// keys `taken` before it: the field itself when it is an externally tagged enum, and the enums
/// nested inside it unless the field is [`FlattenedKeys::optional`], each left with the keys not `taken`, and
/// dropped when fewer than two remain (one key leaves no choice to the order).
///
/// A nested enum takes its key from the type's own copy of the map, so the order decides only
/// whether the type reads; serde gives an `Option` field `None` when it does not, and the
/// parent reads either order. The field's own enum takes its key from this map, which changes
/// what the other readers see, `Option` or not.
fn first_only_within(
    field: &str,
    keys: &FlattenedKeys,
    taken: impl Fn(&str) -> bool,
) -> Vec<FirstOnlyKeys> {
    let left = |candidates: &mut dyn Iterator<Item = &'static str>| -> BTreeSet<&'static str> {
        candidates.filter(|key: &&str| !taken(key)).collect()
    };
    let mut found: Vec<FirstOnlyKeys> = Vec::new();
    if keys.first_only {
        found.push(FirstOnlyKeys {
            field: field.to_string(),
            keys: left(&mut keys.keys.iter().copied()),
        });
    }
    for inner in keys.nested.iter().filter(|_| !keys.optional) {
        found.push(FirstOnlyKeys {
            field: format!("{field}.{}", inner.field),
            keys: left(&mut inner.keys.iter().copied()),
        });
    }
    found.retain(|seen: &FirstOnlyKeys| seen.keys.len() > 1);
    found
}

/// The keys serde takes out of its parent's map when it reads, under `#[serde(flatten)]`, the
/// derived struct `spec` (with [`ToJsonSchema::schema_id`](super::ToJsonSchema::schema_id)
/// `id`) that flattens a field itself: none, as it reads the map whole, but the
/// [`FlattenedKeys::nested`] enums of its flattened fields (less the keys its own fields and
/// its earlier flattened fields take), and whether one of them is [`FlattenedKeys::lenient`].
/// `visiting` holds the types on the way, so a struct that
/// flattens itself ends the walk.
pub fn object_flattened_keys(
    visiting: &mut KeyWalk,
    id: &'static str,
    spec: &ObjectSpec<'_>,
) -> FlattenedKeys {
    visiting.named(id, FlattenedKeys::NONE, |visiting: &mut KeyWalk| {
        FlattenedKeys {
            denies: spec.denies,
            closed: spec.denies,
            ..object_nested(visiting, spec)
        }
    })
}

/// The [`FlattenedKeys::nested`], [`FlattenedKeys::lenient`] and [`FlattenedKeys::strict`] of the
/// object `spec`.
///
/// `nested` is the enums of its flattened fields, less the keys its own fields and its earlier
/// flattened fields take. An `Option` field passes up none: each of its enums, its own included,
/// takes its key from the object's copy of the map, where the order decides only whether the field
/// reads, and serde gives it `None` when it does not.
///
/// `strict` is the keys of its own fields and of each flattened field that is not an `Option`,
/// less those an earlier `Option` may name too: the object's schema for such a key is the
/// `Option`'s. What an `Option` that takes no key of its own names is unknown, so no key after it
/// is strict.
fn object_nested(visiting: &mut KeyWalk, spec: &ObjectSpec<'_>) -> FlattenedKeys {
    let mut taken: BTreeSet<&'static str> = read_fields(spec.fields)
        .flat_map(|field: &FieldSpec<'_>| {
            std::iter::once(field.key).chain(field.aliases.iter().copied())
        })
        .collect();
    let mut within: FlattenedKeys = FlattenedKeys {
        strict: taken.clone(),
        reads_unnamed: false,
        ..FlattenedKeys::NONE
    };
    // The keys an `Option` so far may name, `None` when they are unknown.
    let mut skipped: Option<BTreeSet<&'static str>> = Some(BTreeSet::new());
    for flatten in spec.flattens {
        let keys: FlattenedKeys = flatten.keys.call(visiting);
        within.reads_unnamed |= keys.reads_unnamed;
        if !keys.optional {
            within
                .nested
                .extend(first_only_within(flatten.field, &keys, |key: &str| {
                    taken.contains(key)
                }));
            if let Some(skipped) = &skipped {
                let read = keys.keys.iter().chain(&keys.strict);
                within
                    .strict
                    .extend(read.filter(|key: &&&str| !skipped.contains(**key)));
            }
        }
        if keys.optional || keys.lenient {
            within.lenient = true;
            skipped = skipped.filter(|_| !keys.keys.is_empty());
            if let Some(skipped) = &mut skipped {
                skipped.extend(keys.keys);
            }
        }
        taken.extend(keys.keys.iter().copied());
    }
    within
}

/// A variant of a derived enum that serde reads from a buffered copy of the map (an internally
/// tagged variant, or an untagged one), and may hold [`FlattenedKeys::nested`] enums.
#[derive(Debug, Clone, Copy)]
pub struct VariantKeys<'a> {
    /// The variant's Rust name, the first step of the path to each enum (`V.e`).
    pub variant: &'a str,
    /// The internal tag, which serde takes out of the copy before the variant reads it, or
    /// `None` for an untagged variant, which reads the copy whole.
    pub tag: Option<&'static str>,
    /// What the variant reads.
    pub reads: VariantReads<'a>,
}

/// What a [`VariantKeys`] variant reads from the buffered map.
#[derive(Debug, Clone, Copy)]
pub enum VariantReads<'a> {
    /// A struct variant with flattened fields: the object it reads.
    Struct(ObjectSpec<'a>),
    /// A newtype variant: its type's `ToJsonSchema::json_schema_flattened_keys`. Only the
    /// type's nested enums count: serde reads the payload from the copy as a value, where an
    /// externally tagged enum needs a map of exactly one key, so order never matters to it.
    Newtype(KeysRef<'a>),
}

/// Whether a variant of a derived enum that serde reads from a buffered copy of the map rejects
/// the keys it does not read (see [`enum_flattened_keys`]).
#[derive(Debug, Clone, Copy)]
pub enum VariantClosure<'a> {
    /// Known from the enum: a struct variant of a `#[serde(deny_unknown_fields)]` enum rejects
    /// them, a unit or tuple variant never does.
    Fixed(bool),
    /// A newtype variant: whether its payload type denies them
    /// ([`FlattenedKeys::denies`] of its `ToJsonSchema::json_schema_flattened_keys`).
    Newtype(KeysRef<'a>),
}

/// The keys serde takes out of its parent's map when it reads, under `#[serde(flatten)]`, the
/// derived enum with [`ToJsonSchema::schema_id`](super::ToJsonSchema::schema_id) `id` whose
/// variants `variants` read a buffered copy of the map: none, but the [`FlattenedKeys::nested`]
/// enums of each variant, by the path from the variant (`V.e`), less the internal tag (serde
/// hides it from the variant) and the keys the variant's own fields and earlier flattened fields
/// take. Each variant reads the whole copy, so the parent's other readers see every key such an
/// enum may take. The enum is [`FlattenedKeys::closed`] when every variant of `closures` (one
/// per variant serde reads) rejects the keys it does not read, and [`FlattenedKeys::lenient`] when
/// a variant is. `visiting` holds the types on the
/// way, so an enum that holds itself ends the walk.
pub fn enum_flattened_keys(
    visiting: &mut KeyWalk,
    id: &'static str,
    variants: &[VariantKeys<'_>],
    closures: &[VariantClosure<'_>],
) -> FlattenedKeys {
    visiting.named(id, FlattenedKeys::NONE, |visiting: &mut KeyWalk| {
        enum_nested(visiting, variants, closures)
    })
}

/// The keys [`enum_flattened_keys`] gives the enum with `variants` and `closures`.
fn enum_nested(
    visiting: &mut KeyWalk,
    variants: &[VariantKeys<'_>],
    closures: &[VariantClosure<'_>],
) -> FlattenedKeys {
    let mut nested: Vec<FirstOnlyKeys> = Vec::new();
    let mut lenient: bool = false;
    let mut reads_unnamed: bool = false;
    let mut strict: BTreeSet<&'static str> = BTreeSet::new();
    // `variants` holds the payload of every `VariantClosure::Newtype`, so this one walk answers for
    // `closures` too: a second would double the work at each enum on the way down.
    let mut payloads_deny: bool = true;
    for variant in variants {
        let inner: FlattenedKeys = match variant.reads {
            VariantReads::Struct(spec) => object_nested(visiting, &spec),
            VariantReads::Newtype(keys) => {
                let keys: FlattenedKeys = keys.call(visiting);
                payloads_deny &= keys.denies;
                keys
            }
        };
        lenient |= inner.lenient;
        reads_unnamed |= inner.reads_unnamed;
        // Only an enum of one variant is a plain object, whose keys merge into the parent's.
        if closures.len() == 1 {
            strict.extend(inner.keys.iter().chain(&inner.strict).chain(&variant.tag));
        }
        for mut seen in inner.nested {
            if let Some(tag) = variant.tag {
                seen.keys.remove(tag);
            }
            if seen.keys.len() > 1 {
                nested.push(FirstOnlyKeys {
                    field: format!("{}.{}", variant.variant, seen.field),
                    keys: seen.keys,
                });
            }
        }
    }
    let closed: bool = !closures.is_empty()
        && payloads_deny
        && closures
            .iter()
            .all(|closure: &VariantClosure<'_>| !matches!(closure, VariantClosure::Fixed(false)));
    FlattenedKeys {
        nested,
        denies: closed,
        closed,
        reads_unnamed,
        lenient,
        strict,
        ..FlattenedKeys::NONE
    }
}

/// One `#[serde(flatten)]` field of a derived struct or struct variant.
#[derive(Debug, Clone, Copy)]
pub struct FlattenSpec<'a> {
    /// The field's Rust name, for errors.
    pub field: &'a str,
    /// The field type's `ToJsonSchema::json_schema_flattened`.
    pub schema: SchemaRef<'a>,
    /// The field type's `ToJsonSchema::json_schema_flattened_keys`: the keys serde takes out
    /// of the parent's map when it reads the field, and whether it is an `Option`.
    pub keys: KeysRef<'a>,
}

/// The object a derived struct (or struct variant) deserializes from.
#[derive(Debug, Clone, Copy)]
pub struct ObjectSpec<'a> {
    /// The Rust name of the struct (`Name`) or struct variant (`Enum::Variant`), for errors.
    pub name: &'a str,
    /// The named fields, in declaration order.
    pub fields: &'a [FieldSpec<'a>],
    /// The `#[serde(flatten)]` fields, in declaration order.
    pub flattens: &'a [FlattenSpec<'a>],
    /// `#[serde(deny_unknown_fields)]`: serde rejects the keys no field reads, as it ignores them
    /// otherwise. Beside a flattened field it rejects every key left once the flattened fields
    /// have read, and a map or a type that reads the map whole takes none, so only the object's
    /// own keys and those its flattened fields take are allowed.
    pub denies: bool,
}

/// What a derived object says about the keys its fields do not name.
enum Unnamed {
    /// Rejected.
    Closed,
    /// Accepted, whatever their values.
    Open,
    /// Read by an `Option` of a map, whatever their values: an `unevaluatedProperties` around the
    /// object must see them as evaluated.
    Read,
    /// Accepted when their values match the schema (a flattened map's value schema).
    Schema(Schema),
}

impl Unnamed {
    /// The parent's `additionalProperties` (or `unevaluatedProperties`), `None` when open.
    fn into_schema(self) -> Option<Schema> {
        match self {
            Unnamed::Closed => Some(Schema::Bool(false)),
            Unnamed::Open => None,
            Unnamed::Read => Some(Schema::Bool(true)),
            Unnamed::Schema(schema) => Some(schema),
        }
    }
}

/// What the `allOf` part of a flattened field reading `keys` sees: the keys `taken` before it
/// are hidden, and when it reads keys of its own it sees only those it can still find (it
/// reads those keys only, so every other key is the parent's or a later flattened field's
/// business).
fn part_hidden_keys(
    required: &[String],
    taken: &BTreeSet<String>,
    exactly_one: &[BTreeSet<String>],
    keys: &[&str],
) -> HiddenKeys {
    HiddenKeys {
        present: required
            .iter()
            .filter(|key: &&String| taken.contains(*key))
            .cloned()
            .collect(),
        keys: taken.clone(),
        exactly_one: exactly_one.to_vec(),
        visible: (!keys.is_empty()).then(|| {
            keys.iter()
                .filter(|key: &&&str| !taken.contains(**key))
                .map(|key: &&str| (*key).to_string())
                .collect()
        }),
    }
}

/// The schema of the object `spec` describes.
///
/// A flattened field whose schema is a plain object (a derived struct's body, a map) is merged in:
/// its properties join the parent's (the parent's own field wins a shared key, as serde gives the
/// key to it), its required keys too unless the field is an `Option`, and a map's value schema
/// types the keys no field names. Any other flattened schema (an enum, a `$ref`) is an `allOf`
/// part, and a `deny_unknown_fields` parent then closes itself with `unevaluatedProperties`
/// (which sees the keys the parts evaluate) instead of `additionalProperties`.
///
/// Such a part sees the whole object, but serde hands the flattened field only the keys no
/// field and no earlier flattened struct took (see [`FlattenSpec::keys`]: a struct that
/// flattens takes none, whatever its schema), so the part judges the object as if those keys
/// were not there; the required ones are always there, and so is exactly one name of each
/// required aliased field.
///
/// A merged struct that is not an `Option` and requires a key the parent or an earlier
/// flattened struct takes can never be read, since serde never hands it that key: the object
/// then rejects everything (`{"not": {}}` joins its `allOf`).
///
/// serde reads the fields of a struct it reads under `#[serde(flatten)]` ([`Reader::FlatMap`])
/// from an owned copy when it flattens nothing (`deserialize_struct`), and from a borrowed one
/// when it does (`deserialize_map`); it reads each flattened field from the buffered entries
/// ([`Reader::FlatMap`]).
pub fn object_schema(generator: &mut SchemaGenerator, spec: &ObjectSpec<'_>) -> JsonSchema {
    if generator.writes() {
        return written_object(generator, spec);
    }
    let own: Reader = match generator.reader() {
        Reader::FlatMap if spec.flattens.is_empty() => Reader::Buffered,
        Reader::FlatMap => Reader::Strict,
        reader => reader,
    };
    generator.reading(own, |generator: &mut SchemaGenerator| {
        object_schema_read(generator, spec)
    })
}

/// The keys serde takes out of the map as it reads each of `flattens`, so later flattened fields
/// never see them; a merged schema's properties alone do not say which they are (a struct that
/// flattens takes none of its own).
fn taken_by_each(
    generator: &mut SchemaGenerator,
    flattens: &[FlattenSpec<'_>],
) -> Vec<FlattenedKeys> {
    flattens
        .iter()
        .map(|flatten: &FlattenSpec<'_>| generator.flattened_keys(flatten.keys))
        .collect()
}

/// A flattened field's schema as its parent reads it.
#[derive(Clone)]
struct FlattenedRead {
    /// The flattened view of the schema.
    schema: JsonSchema,
    /// The name of the named type it describes, if any.
    name: Option<String>,
    /// The keys it may hold (see [`object_keys`]).
    keys: Option<ObjectKeys>,
    /// Whether it is an `Option`, or another field serde may write nothing for.
    optional: bool,
}

/// `flatten`'s schema as its parent reads it.
fn flattened_read(generator: &mut SchemaGenerator, flatten: &FlattenSpec<'_>) -> FlattenedRead {
    let (inner, name): (JsonSchema, Option<String>) =
        generator.named_reading(Reader::FlatMap, flatten.schema);
    let optional: bool = std::mem::take(&mut generator.flattened_option);
    let keys: Option<ObjectKeys> = object_keys(generator, &inner);
    FlattenedRead {
        optional,
        schema: flattened_view(generator, inner),
        name,
        keys,
    }
}

/// The keys the object `spec` may hold, whose own fields give it `properties` and whose flattened
/// fields, each taking the keys of `takes`, are read as `flattens`: `None` when one of them may
/// hold any key.
fn keys_of_object(
    spec: &ObjectSpec<'_>,
    properties: &BTreeMap<String, Schema>,
    flattens: &[FlattenedRead],
    takes: &[FlattenedKeys],
) -> Option<ObjectKeys> {
    let mut keys: ObjectKeys = ObjectKeys::of(properties.keys().map(String::as_str));
    for field in spec.fields {
        match field.written_only {
            None => {}
            Some(WrittenOnly::Key) => {
                keys.names.insert(field.key.to_string());
                keys.unnamed.insert(field.key.to_string());
            }
            Some(WrittenOnly::Unknown) => return None,
        }
    }
    for (flatten, takes) in flattens.iter().zip(takes) {
        let mut inner: ObjectKeys = flatten.keys.clone()?;
        if takes.optional && takes.keys.is_empty() {
            // The part of such an `Option` is left out of the schema.
            inner.unnamed.clone_from(&inner.names);
        }
        keys = keys.and(inner);
    }
    Some(keys)
}

/// The object serde writes for `spec`: its own fields, and beside them what each flattened field
/// writes.
///
/// A flattened plain object (a struct, a map) is merged in: its properties join the parent's, its
/// required keys too unless the field is an `Option`, and a map's value schema types the keys
/// nothing names. Any other flattened schema is an `allOf` part that judges its own keys alone,
/// or, for an `Option`, accepts that none of them is there. `None` and a unit write nothing.
///
/// A key two of them write is there twice, and which value counts is up to whoever reads the
/// object: any is accepted.
fn written_object(generator: &mut SchemaGenerator, spec: &ObjectSpec<'_>) -> JsonSchema {
    let closes: bool = generator.denies_unknown() || spec.denies;
    let (mut properties, required) = generator
        .reading(Reader::Strict, |generator: &mut SchemaGenerator| {
            object_properties(generator, spec.fields)
        });
    let mut required: Vec<String> = required.unwrap_or_default();
    let mut keys: Option<ObjectKeys> = Some(ObjectKeys::of(properties.keys().map(String::as_str)));
    let flattens: Vec<WrittenPart> = spec
        .flattens
        .iter()
        .map(|flatten: &FlattenSpec<'_>| written_part(generator, flatten))
        .filter(|part: &WrittenPart| !is_unit(&part.read.schema))
        .collect();
    let writers: BTreeMap<String, usize> = key_writers(&properties, &flattens);
    let written_twice = |key: &String| writers.get(key).is_some_and(|count: &usize| *count > 1);
    let any_key: usize = flattens
        .iter()
        .filter(|part: &&WrittenPart| part.read.keys.is_none())
        .count();
    // The value schemas of the flattened maps, and whether a key may hold anything.
    let mut values: Vec<Schema> = Vec::new();
    let mut open: bool = false;
    let mut applied: Vec<WrittenPart> = Vec::new();
    for mut part in flattens {
        let schema: &mut JsonSchema = &mut part.read.schema;
        if is_plain_object(schema) {
            properties.append(&mut schema.properties);
            if !part.read.optional {
                for key in schema.required.take().unwrap_or_default() {
                    if !required.contains(&key) {
                        required.push(key);
                    }
                }
            }
            if part.read.keys.is_none() {
                match schema.additional_properties.take() {
                    Some(value)
                        if value != Schema::Bool(true)
                            && value != Schema::from(JsonSchema::default()) =>
                    {
                        if !values.contains(&value) {
                            values.push(value);
                        }
                    }
                    _ => open = true,
                }
            }
        } else if part.names.iter().any(written_twice) {
            // Its schema would judge the other one's value.
            if let Some(keys) = &mut part.read.keys {
                keys.unnamed.clone_from(&keys.names);
            } else {
                open = true;
            }
        } else if part.read.keys.is_some() || any_key == 1 {
            applied.push(part);
            continue;
        } else {
            // It cannot tell its keys from those of the other field that may write any.
            open = true;
        }
        keys = joined_keys(keys, part.read.keys);
    }
    let mut parts: Vec<Schema> = Vec::new();
    for part in applied {
        let others: BTreeSet<String> = writers
            .keys()
            .filter(|key: &&String| !part.names.contains(*key))
            .cloned()
            .collect();
        parts.push(applied_part(
            generator,
            part.read.clone(),
            others,
            &required,
        ));
        keys = joined_keys(keys, part.read.keys);
    }
    for (key, property) in &mut properties {
        if written_twice(key) {
            *property = Schema::Bool(true);
        }
    }
    let unnamed: Option<Schema> = if open { None } else { any_value_of(values) };
    let mut checks: Vec<Schema> = Vec::new();
    let unnamed: Option<Schema> = match unnamed {
        Some(value)
            if !parts.is_empty()
                && closing_over_parts(generator) != ClosingOverParts::Unevaluated =>
        {
            checks.push(
                MapReader {
                    value,
                    hidden: writers.into_keys().collect(),
                }
                .check(),
            );
            None
        }
        unnamed => unnamed,
    };
    let object: JsonSchema = object_of(properties, required, parts, checks, unnamed);
    closed_object(generator, object, keys, closes)
}

/// How many of the fields of a written object write each key: its own `properties` and the parts
/// it flattens.
fn key_writers(
    properties: &BTreeMap<String, Schema>,
    flattens: &[WrittenPart],
) -> BTreeMap<String, usize> {
    let mut writers: BTreeMap<String, usize> = BTreeMap::new();
    let flattened = flattens.iter().flat_map(|part: &WrittenPart| &part.names);
    for key in properties.keys().chain(flattened) {
        *writers.entry(key.clone()).or_default() += 1;
    }
    writers
}

/// The schema that accepts what any of `values` accepts, if there is one.
fn any_value_of(mut values: Vec<Schema>) -> Option<Schema> {
    if values.len() > 1 {
        return Some(Schema::from(JsonSchema {
            any_of: Some(values),
            ..JsonSchema::default()
        }));
    }
    values.pop()
}

/// A flattened field of a written object.
struct WrittenPart {
    read: FlattenedRead,
    /// The keys it is known to write.
    names: BTreeSet<String>,
}

/// What `flatten` writes into its parent.
fn written_part(generator: &mut SchemaGenerator, flatten: &FlattenSpec<'_>) -> WrittenPart {
    let mut read: FlattenedRead = flattened_read(generator, flatten);
    let schema: &JsonSchema = &read.schema;
    if read.keys.is_none()
        && is_plain_object(schema)
        && schema.additional_properties == Some(Schema::Bool(false))
    {
        read.keys = Some(ObjectKeys::of(schema.properties.keys().map(String::as_str)));
    }
    let names: BTreeSet<String> = match &read.keys {
        Some(keys) => keys.names.clone(),
        None => read.schema.properties.keys().cloned().collect(),
    };
    WrittenPart { read, names }
}

/// `first` and `second` together, `None` when either may be any key.
fn joined_keys(first: Option<ObjectKeys>, second: Option<ObjectKeys>) -> Option<ObjectKeys> {
    Some(first?.and(second?))
}

/// The `allOf` part of a flattened field serde writes `read` for, in an object where the other
/// fields write the keys `others`, `required` among them.
fn applied_part(
    generator: &mut SchemaGenerator,
    read: FlattenedRead,
    others: BTreeSet<String>,
    required: &[String],
) -> Schema {
    let FlattenedRead {
        mut schema,
        name,
        keys,
        optional,
    } = read;
    let hidden: HiddenKeys = HiddenKeys {
        present: required
            .iter()
            .filter(|key: &&String| others.contains(*key))
            .cloned()
            .collect(),
        keys: others,
        exactly_one: Vec::new(),
        visible: keys.as_ref().map(|keys: &ObjectKeys| keys.names.clone()),
    };
    allow_parent_keys(generator, &mut schema, &hidden);
    let schema: JsonSchema = shared_part(generator, name, schema);
    if !optional {
        return Schema::from(schema);
    }
    let absent: Schema = match keys {
        Some(keys) if !keys.names.is_empty() => Schema::from(JsonSchema {
            properties: keys
                .names
                .into_iter()
                .map(|key: String| (key, Schema::Bool(false)))
                .collect(),
            ..JsonSchema::default()
        }),
        _ => Schema::Bool(true),
    };
    Schema::from(JsonSchema {
        any_of: Some(vec![Schema::from(schema), absent]),
        ..JsonSchema::default()
    })
}

/// The part `inner` of a flattened named type `name`, shared with the other places that hold it
/// (see [`SchemaGenerator::shared_payload`]): types that flatten each other hold each other's
/// parts, which then grow the document by one definition a type rather than by a copy for each
/// way there.
fn shared_part(
    generator: &mut SchemaGenerator,
    name: Option<String>,
    inner: JsonSchema,
) -> JsonSchema {
    match name {
        Some(name) => generator.shared_payload(&name, inner),
        None => inner,
    }
}

/// [`object_schema`] with the own fields read as the generator's reader says.
#[expect(
    clippy::too_many_lines,
    reason = "one pass over the flattened fields, whose state each later field reads"
)]
fn object_schema_read(generator: &mut SchemaGenerator, spec: &ObjectSpec<'_>) -> JsonSchema {
    let (mut properties, required) = object_properties(generator, spec.fields);
    let mut taken: BTreeSet<String> = properties.keys().cloned().collect();
    let mut required: Vec<String> = required.unwrap_or_default();
    let exactly_one: Vec<BTreeSet<String>> = required_alias_groups(generator, spec.fields);
    let mut never: bool = false;
    let mut unnamed: Unnamed = if spec.denies {
        Unnamed::Closed
    } else {
        Unnamed::Open
    };
    let mut parts: Vec<Schema> = Vec::new();
    let aliases: Vec<Schema> = alias_constraints(generator, spec.fields);
    // What each flattened field may read, and the keys each one taking only the first of its
    // keys may take (see `report_key_order`).
    let mut reads: Vec<Reads> = Vec::new();
    let mut first_only: Vec<(usize, bool, FirstOnlyKeys)> = Vec::new();
    // Each flattened map, and whether a part may evaluate a key one of them reads (see
    // `MapReader`).
    let mut maps: Vec<MapReader> = Vec::new();
    let mut part_hides_map_keys: bool = false;
    // The map checks of merged structs, moved up here (see `take_map_checks`).
    let mut moved_checks: Vec<Schema> = Vec::new();
    // The presence checks of merged structs (their aliased fields'), moved up here.
    let mut presence: Vec<Schema> = Vec::new();
    // The closures of merged types serde reads whole and that deny unknown keys (see
    // `FlattenedKeys::closed`), as checks (see `closure_check`).
    let mut closures: Vec<Schema> = Vec::new();
    // The keys a `deny_unknown_fields` object allows: its own and those its flattened fields
    // take (see `ObjectSpec::denies`), and whether every part takes keys of its own (one that
    // takes none evaluates keys serde leaves in the buffer).
    let mut allowed: BTreeSet<String> = taken.clone();
    let mut parts_take_keys: bool = true;
    // The keys parts take whenever they are there (see `always_taken`).
    let mut unseen: BTreeSet<String> = BTreeSet::new();
    // Each part's `rejected_takes`, in the order of `parts`.
    let mut rejected: Vec<Option<Vec<Schema>>> = Vec::new();
    // The adjacently tagged content keys earlier `Option` parts may leave in the map (see
    // `rejected_takes`).
    let mut may_leave: BTreeSet<String> = BTreeSet::new();
    // The same content keys, each with the check that rejects it when the tag before it is one
    // serde rejects (see `left_content_check`), while no later reader takes it: a closure that
    // allows the key by name adds the check.
    let mut left: BTreeMap<String, Schema> = BTreeMap::new();
    let each_takes: Vec<FlattenedKeys> = taken_by_each(generator, spec.flattens);
    let flattens: Vec<FlattenedRead> = spec
        .flattens
        .iter()
        .map(|flatten: &FlattenSpec<'_>| flattened_read(generator, flatten))
        .collect();
    // Under `AdditionalProperties::Deny`, the keys the object is closed over, unless one of its
    // flattened fields may hold any key.
    let closes_over: Option<ObjectKeys> = generator
        .denies_unknown()
        .then(|| keys_of_object(spec, &properties, &flattens, &each_takes))
        .flatten();
    // How this object, or the one it is part of, may be closed over the keys its parts name.
    let over_parts: Option<ClosingOverParts> =
        (closes_over.is_some() && !spec.denies && !generator.open_throughout)
            .then(|| closing_over_parts(generator));
    let evaluates_parts: bool = over_parts == Some(ClosingOverParts::Unevaluated);
    for ((flatten, taken_keys), read) in spec.flattens.iter().zip(&each_takes).zip(flattens) {
        let (mut inner, name): (JsonSchema, Option<String>) = (read.schema, read.name);
        // A parent that ignores unknown keys ignores the variant keys after the first, too; a
        // `deny_unknown_fields` one rejects them, as the enum's one-key branches do, and so does
        // one closed under `AdditionalProperties::Deny`, where its dialect can write them.
        let one_key: bool = spec.denies
            || evaluates_parts
            || over_parts == Some(ClosingOverParts::ListingKeys) && has_plain_branches(&inner);
        if taken_keys.first_only && taken_keys.keys.len() > 1 && !one_key {
            inner = any_variant_key(inner);
        }
        let keys: &[&str] = taken_keys.keys;
        let optional: bool = taken_keys.optional && !taken_keys.endless;
        let index: usize = reads.len();
        first_only.extend(
            first_only_within(flatten.field, taken_keys, |key: &str| taken.contains(key))
                .into_iter()
                .map(|seen: FirstOnlyKeys| (index, seen.field == flatten.field, seen)),
        );
        let hidden: HiddenKeys = part_hidden_keys(&required, &taken, &exactly_one, &[]);
        let (inner_presence, inner_map_checks): (Vec<Schema>, Vec<Schema>) =
            take_map_checks(generator, &mut inner, &hidden)
                .into_iter()
                .partition(|check: &Schema| is_presence_check(check, &inner.properties));
        let (inner_closures, inner_checks): (Vec<Schema>, Vec<Schema>) =
            inner_map_checks.into_iter().partition(is_closure_check);
        allowed.extend(keys.iter().map(|key: &&str| (*key).to_string()));
        // An adjacently tagged enum of one variant is a plain object, but an `Option` of it takes
        // keys as any adjacently tagged enum does, not as a struct (see `rejected_takes`).
        if !is_plain_object(&inner) || optional && taken_keys.content.is_some() {
            // An `Option` part that takes no key is `anyOf: [inner, true]`, which holds whatever
            // `inner` says, and nothing reads what it evaluates: a parent with such a part closes
            // itself with a closure check, and judges its maps with map checks, never with
            // `unevaluatedProperties`. Left out, it evaluates nothing, and serde leaves every key
            // it reads to the parent and the later fields, as the parent's schema then says.
            // Structs that flatten each other as `Option`s would otherwise hold a copy of each
            // other for every set of keys their ancestors take. A definition only the part
            // referred to (a struct's own, met again while it is built) is left unused.
            if optional && keys.is_empty() {
                let target: Option<SpecVersion> = generator.settings.target().spec_version();
                for index in super::provisional_targets(&mut inner, target) {
                    generator.mark_flattened_copy(index);
                }
                reads.push(Reads::of_part(keys));
                continue;
            }
            parts_take_keys &= !keys.is_empty();
            // A part after a map evaluates keys the map read too; a part that takes no key
            // leaves every key it evaluates to the maps, wherever they are.
            part_hides_map_keys |= !maps.is_empty() || keys.is_empty();
            reads.push(Reads::of_part(keys));
            inner = shared_part(generator, name, inner);
            let hidden: HiddenKeys = part_hidden_keys(&required, &taken, &exactly_one, keys);
            allow_parent_keys(generator, &mut inner, &hidden);
            rejected.push(rejected_takes(taken_keys, &taken, &may_leave, optional));
            parts.push(flattened_part(inner, optional));
            for key in always_taken(taken_keys, optional) {
                may_leave.remove(&key);
                left.remove(&key);
                unseen.insert(key);
            }
            if let Some(content) = taken_keys.content.as_ref().filter(|_| optional)
                && (!taken.contains(content.key) || may_leave.contains(content.key))
            {
                may_leave.insert(content.key.to_string());
                left.entry(content.key.to_string())
                    .or_insert_with(|| left_content_check(content));
            }
            taken.extend(keys.iter().map(|key: &&str| (*key).to_string()));
            continue;
        }
        reads.push(Reads::of_merged(&inner, taken_keys));
        // An `Option` rejects nothing itself (serde gives it `None`), but the keys it leaves in
        // the buffer when it fails may meet a later reader (see `leftover_check`).
        if optional {
            let judged: Vec<&str> = judged_leftovers(spec, &each_takes[index + 1..], keys, &taken);
            presence.extend(leftover_check(&inner, taken_keys, &judged, &taken));
            left.retain(|key: &String, _| !inner.properties.contains_key(key));
            unnamed = merge_optional(&mut properties, inner, unnamed);
            taken.extend(keys.iter().map(|key: &&str| (*key).to_string()));
            continue;
        }
        maps.extend(MapReader::of(&taken, &inner));
        if !maps.is_empty() {
            // A map reads every key left in the buffer.
            left.clear();
        }
        moved_checks.extend(inner_checks);
        let closures_before: usize = closures.len();
        // serde gives an `Option` field `None` when its keys are missing or its type rejects
        // them: none is required, and its checks and closures reject nothing.
        if !optional {
            settle_key_order(&mut first_only, index, inner.required.as_deref());
            never |= merge_required(&mut required, inner.required.take(), &taken);
            presence.extend(inner_presence);
            closures.extend(inner_closures);
            if taken_keys.closed && inner.additional_properties == Some(Schema::Bool(false)) {
                closures.push(closure_check(taken.iter().chain(inner.properties.keys())));
            }
        }
        left.retain(|key: &String, _| !inner.properties.contains_key(key));
        if closures.len() > closures_before {
            // The closed reader sees the content an earlier `Option` leaves after a tag it
            // rejects, though its closure allows the key by name.
            closures.extend(left.values().cloned());
        }
        merge_properties(&mut properties, inner.properties, &unseen, |key: &str| {
            taken.contains(key) || taken_keys.lenient && !taken_keys.strict.contains(key)
        });
        taken.extend(keys.iter().map(|key: &&str| (*key).to_string()));
        unnamed = merge_unnamed(unnamed, inner.additional_properties);
    }
    report_key_order(generator, spec.name, &first_only, &reads);
    // Presence checks evaluate only properties the object names, so they never call for
    // `unevaluatedProperties`.
    let mut checks: Vec<Schema> = aliases;
    checks.extend(presence);
    let map_checks: Option<Vec<Schema>> =
        map_checks(maps, moved_checks, part_hides_map_keys, &properties);
    let exact_denial: bool = properties.keys().all(|key: &String| allowed.contains(key))
        && (parts.is_empty() || parts_take_keys && map_checks.is_none());
    if let Some(map_checks) = map_checks {
        // With a map no key is left unknown: each map judges the keys it reads.
        checks.extend(map_checks);
        unnamed = Unnamed::Open;
    }
    if spec.denies && !spec.flattens.is_empty() {
        unnamed = deny_unknown(exact_denial, &allowed, &mut closures);
        if !exact_denial {
            // The closure allows by name the content an `Option` leaves after a tag it rejects.
            closures.extend(left.into_values());
        }
    }
    checks.extend(closures);
    if never {
        checks.push(never_schema().into());
    }
    let judged: &Unnamed = if evaluates_parts {
        &Unnamed::Closed
    } else {
        &unnamed
    };
    evaluate_rejected_takes(&mut parts, rejected, judged);
    let object: JsonSchema = object_of(properties, required, parts, checks, unnamed.into_schema());
    closed_object(generator, object, closes_over, !spec.denies)
}

/// The tags serde reads before the adjacently tagged `content` of a flattened enum: a string
/// naming a variant (any string for a `#[serde(other)]` variant), or a one-key object of such a
/// key holding `null` or an empty object (serde reads the tag as a unit variant from a buffered
/// copy, see [`map_form_tag`]). An `enum` of strings needs no `type`.
fn adjacent_tag_schema(content: &AdjacentContent) -> JsonSchema {
    let names: JsonSchema = if content.any_tag {
        JsonSchema {
            type_: Some(JsonType::String.into()),
            ..JsonSchema::default()
        }
    } else {
        JsonSchema {
            type_: None,
            ..string_values(
                content
                    .tags
                    .iter()
                    .map(|tag: &&str| serde_json::Value::String((*tag).to_string()))
                    .collect(),
            )
        }
    };
    let keys: Option<&[&str]> = (!content.any_tag).then_some(content.tags);
    JsonSchema {
        any_of: Some(vec![
            Schema::from(names),
            Schema::from(map_form_tag(keys, &[])),
        ]),
        ..JsonSchema::default()
    }
}

/// A tag in map form, as serde's `deserialize_enum` reads it from an owned buffered copy: a
/// one-key object whose key is one of `keys` (any key but `excluded` when `None`) and whose value
/// is a unit, `null` or an empty object. Written with `properties` and `additionalProperties`, as
/// draft 4 has no `propertyNames`.
fn map_form_tag(keys: Option<&[&str]>, excluded: &[&str]) -> JsonSchema {
    let mut unit: JsonSchema = JsonSchema {
        type_: Some(TypeSet::from(JsonType::Null).with(JsonType::Object)),
        ..JsonSchema::default()
    };
    unit.extensions
        .insert("maxProperties".to_string(), serde_json::Value::from(0));
    let unit: Schema = Schema::from(unit);
    let mut one_key: JsonSchema = match keys {
        Some(keys) => JsonSchema {
            properties: keys
                .iter()
                .map(|key: &&str| ((*key).to_string(), unit.clone()))
                .collect(),
            additional_properties: Some(Schema::Bool(false)),
            ..JsonSchema::default()
        },
        None => JsonSchema {
            properties: excluded
                .iter()
                .map(|key: &&str| ((*key).to_string(), Schema::Bool(false)))
                .collect(),
            additional_properties: Some(unit),
            ..JsonSchema::default()
        },
    };
    one_key.type_ = Some(JsonType::Object.into());
    for count in ["minProperties", "maxProperties"] {
        one_key
            .extensions
            .insert(count.to_string(), serde_json::Value::from(1));
    }
    one_key
}

/// Replaces the `true` of each `Option` part of `parts` (see [`flattened_part`]) by its
/// [`rejected_takes`] (`rejected`, one per part) when the parent's `unnamed` judges the keys no
/// part evaluates: the keys the part takes are then evaluated whatever its type does with them,
/// and the parent's `unevaluatedProperties` judges only those serde leaves.
fn evaluate_rejected_takes(
    parts: &mut [Schema],
    rejected: Vec<Option<Vec<Schema>>>,
    unnamed: &Unnamed,
) {
    if !matches!(unnamed, Unnamed::Closed | Unnamed::Schema(_)) {
        return;
    }
    for (part, takes) in parts.iter_mut().zip(rejected) {
        if let Schema::Object(part) = part
            && let Some(branches) = part.any_of.as_mut()
            && let Some(takes) = takes
        {
            branches.pop();
            branches.extend(takes);
        }
    }
}

/// The check that a flattened `Option` of the adjacently tagged enum `content` left no content:
/// the tag is absent or one serde reads, or the content is absent. serde takes the content
/// unless the tag comes first and it rejects that tag; a schema cannot see key order, so the
/// content after a rejected tag counts as left whatever the order.
fn left_content_check(content: &AdjacentContent) -> Schema {
    let tag_read: JsonSchema = JsonSchema {
        properties: BTreeMap::from([(
            content.tag.to_string(),
            Schema::from(adjacent_tag_schema(content)),
        )]),
        ..JsonSchema::default()
    };
    let no_content: JsonSchema = JsonSchema {
        required: Some(vec![content.key.to_string()]),
        ..JsonSchema::default()
    };
    let mut no_content_schema: JsonSchema = JsonSchema::default();
    no_content_schema.extensions.insert(
        "not".to_string(),
        crate::json_schema::to_value_unchecked(&no_content)
            .unwrap_or(serde_json::Value::Bool(true)),
    );
    Schema::from(JsonSchema {
        any_of: Some(vec![
            Schema::from(tag_read),
            Schema::from(no_content_schema),
        ]),
        ..JsonSchema::default()
    })
}

/// What serde takes out of the map when it reads a flattened `Option` of a type with the keys
/// `taken_keys`, after the keys `taken` (which the type never sees, but for those of
/// `may_leave`: an earlier `Option` part's content, which it leaves when it rejects the tag
/// before it), and the type rejects the object: `anyOf` branches, each passing when it may and
/// naming the keys it takes, that replace the `true` of [`flattened_part`]. `None` keeps the
/// `true`, which evaluates nothing, and is all a field that is not `optional` gets.
///
/// An adjacently tagged enum of one variant is a plain object, but serde reads it the same way:
/// it is a part, not merged as a struct.
///
/// An adjacently tagged enum takes the tag whenever it is there, and the content unless the tag
/// comes first and serde rejects it: whatever the order, when the tag is missing or one serde
/// reads (a string naming a variant, or any string for a `#[serde(other)]` variant). An
/// externally tagged enum takes the one variant key there; with two or more, the order decides
/// which, so each may be left. Any other type takes nothing it is sure to (a struct stops at the
/// first key it rejects), or nothing at all (it reads the map whole).
fn rejected_takes(
    taken_keys: &FlattenedKeys,
    taken: &BTreeSet<String>,
    may_leave: &BTreeSet<String>,
    optional: bool,
) -> Option<Vec<Schema>> {
    if !optional {
        return None;
    }
    let seen = |key: &&str| !taken.contains(*key) || may_leave.contains(*key);
    let names = |keys: &[(&str, Schema)]| -> Schema {
        Schema::from(JsonSchema {
            properties: keys
                .iter()
                .map(|(key, schema): &(&str, Schema)| ((*key).to_string(), schema.clone()))
                .collect(),
            ..JsonSchema::default()
        })
    };
    if let Some(content) = &taken_keys.content {
        let tags: Schema = Schema::from(adjacent_tag_schema(content));
        return match (seen(&content.tag), seen(&content.key)) {
            (true, true) => Some(vec![
                names(&[(content.tag, Schema::Bool(true))]),
                names(&[(content.tag, tags), (content.key, Schema::Bool(true))]),
            ]),
            (true, false) => Some(vec![names(&[(content.tag, Schema::Bool(true))])]),
            (false, true) => Some(vec![names(&[(content.key, Schema::Bool(true))])]),
            (false, false) => None,
        };
    }
    if !taken_keys.first_only {
        return None;
    }
    let keys: Vec<&str> = taken_keys.keys.iter().copied().filter(seen).collect();
    let each: Vec<(&str, Schema)> = keys
        .iter()
        .map(|key: &&str| (*key, Schema::Bool(true)))
        .collect();
    match keys.as_slice() {
        [] => None,
        [_] => Some(vec![names(&each)]),
        _ => {
            let one_of: Vec<Schema> = keys
                .iter()
                .map(|key: &&str| {
                    Schema::from(JsonSchema {
                        required: Some(vec![(*key).to_string()]),
                        ..JsonSchema::default()
                    })
                })
                .collect();
            let mut exactly_one: JsonSchema = JsonSchema {
                one_of: Some(one_of),
                ..JsonSchema::default()
            };
            let mut not_one: JsonSchema = JsonSchema::default();
            not_one.extensions.insert(
                "not".to_string(),
                crate::json_schema::to_value_unchecked(&exactly_one)
                    .unwrap_or(serde_json::Value::Bool(true)),
            );
            if let Some(each) = names(&each).into_object() {
                exactly_one.properties = each.properties;
            }
            Some(vec![Schema::from(exactly_one), Schema::from(not_one)])
        }
    }
}

/// The `allOf` part of a flattened field with schema `inner`: `anyOf: [inner, true]` when the
/// field is an `Option` (serde gives `None` when `inner` rejects the object).
fn flattened_part(inner: JsonSchema, optional: bool) -> Schema {
    if optional {
        Schema::from(JsonSchema {
            any_of: Some(vec![Schema::from(inner), Schema::Bool(true)]),
            ..JsonSchema::default()
        })
    } else {
        Schema::from(inner)
    }
}

/// The flattened view `strict` of an externally tagged enum (a `oneOf` of single-key objects, one
/// per variant name and alias) as a parent that ignores unknown keys reads it: at least one of
/// the keys, and each one present holding its variant's payload.
///
/// serde's `deserialize_enum` takes the first variant key in map order and leaves the others to
/// the parent, which ignores them. Which key is first depends on the order of the keys (the
/// text's, or the map's), which a schema cannot see, so the schema accepts exactly the objects
/// serde accepts in every order: one whose first key holds an invalid payload is rejected
/// whatever the order, and one with two valid keys is read whatever the order. An object where
/// only some present keys hold a valid payload is read in some orders only, and is rejected.
/// A schema of any other shape (a `$ref` to a resource or to a type being built) stays as it is.
fn any_variant_key(strict: JsonSchema) -> JsonSchema {
    let Some(branches) = strict.one_of.as_deref() else {
        return strict;
    };
    if !strict.properties.is_empty() || strict.any_of.is_some() || strict.ref_.is_some() {
        return strict;
    }
    let mut properties: BTreeMap<String, Schema> = BTreeMap::new();
    let mut present: Vec<Schema> = Vec::new();
    let mut stack: Vec<(&Schema, Option<&String>)> =
        branches.iter().rev().map(|branch| (branch, None)).collect();
    while let Some((branch, inherited)) = stack.pop() {
        let Schema::Object(branch) = branch else {
            return strict;
        };
        let description: Option<&String> = branch.description.as_ref().or(inherited);
        if let Some(names) = &branch.one_of {
            let alone: JsonSchema = JsonSchema {
                one_of: Some(names.clone()),
                description: branch.description.clone(),
                ..JsonSchema::default()
            };
            if **branch != alone {
                return strict;
            }
            stack.extend(names.iter().rev().map(|name| (name, description)));
            continue;
        }
        let Some((key, payload)) = branch.properties.first_key_value() else {
            return strict;
        };
        let one_key: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::from([(key.clone(), payload.clone())]),
            required: Some(vec![key.clone()]),
            additional_properties: Some(Schema::Bool(false)),
            description: branch.description.clone(),
            ..JsonSchema::default()
        };
        if **branch != one_key || properties.contains_key(key) {
            return strict;
        }
        properties.insert(key.clone(), payload.clone());
        present.push(Schema::from(JsonSchema {
            required: Some(vec![key.clone()]),
            description: description.cloned(),
            ..JsonSchema::default()
        }));
    }
    JsonSchema {
        type_: Some(JsonType::Object.into()),
        properties,
        one_of: None,
        any_of: Some(present),
        ..strict
    }
}

/// The keys of `keys` (those an `Option` flattened field may take, less the keys `taken` before it,
/// which it never sees) that a reader judges when the field leaves them in the buffer (see
/// [`leftover_check`]) in `spec`, given the keys of the flattened fields `later` after it: all of
/// them in a `deny_unknown_fields` parent, which rejects every key left, or before a later
/// flattened field that reads the map whole (one taking no key of its own); otherwise those a later
/// flattened field takes too. A later field taking only other keys never sees them, and the parent
/// ignores them.
fn judged_leftovers<'k>(
    spec: &ObjectSpec,
    later: &[FlattenedKeys],
    keys: &[&'k str],
    taken: &BTreeSet<String>,
) -> Vec<&'k str> {
    let mut later_keys: BTreeSet<&str> = BTreeSet::new();
    let mut whole: bool = spec.denies;
    for later in later {
        let later: &[&str] = later.keys;
        whole |= later.is_empty();
        later_keys.extend(later);
    }
    let mut judged: Vec<&str> = Vec::new();
    for key in keys {
        if !taken.contains(*key) && (whole || later_keys.contains(key)) && !judged.contains(key) {
            judged.push(key);
        }
    }
    judged
}

/// The check that an `Option` flattened field with plain object `inner`, which may take the keys
/// of `taken_keys`, leaves no key of `judged` (see [`judged_leftovers`]) in the buffer, or `None`
/// when it never does.
///
/// serde reads the parent's own fields first and buffers the other keys; each flattened field
/// then reads the buffer in turn, and a struct takes each of its keys out of it as it reads it,
/// stopping at the first error, whatever the outcome: a value its field rejects, or a second name
/// of an aliased field (a duplicate field). The `Option` is then `None`, and the keys after the
/// failing one stay in the buffer. Which those are depends on the order of the keys, which a
/// schema cannot see, so the check holds when no order leaves a judged key: when none of `judged`
/// is present, or when every present key holds a valid value save at most the only one of
/// `judged` present (the failing key itself is taken), and no two names of an aliased field are
/// present with a judged key besides them (any order with that key after both leaves it):
///
/// `{"anyOf": [{"not": <any of judged>}, {"properties": <the others typed>, "anyOf":
/// [{"properties": <judged typed>}, {"oneOf": <each of judged>}], "not": {"anyOf": <two names
/// and a judged key, see duplicate_leftovers>}}]}`
///
/// It rejects what a judging reader would accept as a leftover in some order (a later map whose
/// values match it), which serde reads. A field of one key never leaves it, so it needs no check.
fn leftover_check(
    inner: &JsonSchema,
    taken_keys: &FlattenedKeys,
    judged: &[&str],
    taken: &BTreeSet<String>,
) -> Option<Schema> {
    if judged.is_empty() {
        return None;
    }
    let keys: &[&str] = taken_keys.keys;
    let typed = |key: &&str| -> Option<(String, serde_json::Value)> {
        let schema: &Schema = inner.properties.get(*key)?;
        let value: serde_json::Value = crate::json_schema::to_value_unchecked(schema).ok()?;
        (!accepts_all(&value)).then(|| ((*key).to_string(), value))
    };
    let mut others: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for key in keys {
        if !taken.contains(*key) && !judged.contains(key) && seen.insert(key) {
            others.extend(typed(key));
        }
    }
    let judged_typed: serde_json::Map<String, serde_json::Value> =
        judged.iter().filter_map(typed).collect();
    let each: Vec<serde_json::Value> = judged
        .iter()
        .map(|key: &&str| serde_json::json!({ "required": [key] }))
        .collect();
    let mut valid: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    if !others.is_empty() {
        valid.insert("properties".to_string(), serde_json::Value::Object(others));
    }
    if judged.len() > 1 && !judged_typed.is_empty() {
        valid.insert(
            "anyOf".to_string(),
            serde_json::json!([{ "properties": judged_typed }, { "oneOf": each }]),
        );
    }
    let duplicates: Vec<serde_json::Value> = duplicate_leftovers(taken_keys, judged, taken);
    if !duplicates.is_empty() {
        let duplicates: serde_json::Value = match <[_; 1]>::try_from(duplicates) {
            Ok([one]) => one,
            Err(all) => serde_json::json!({ "anyOf": all }),
        };
        // Each set names a judged key, so it never holds when none is present.
        if valid.is_empty() {
            return serde_json::from_value::<Schema>(serde_json::json!({ "not": duplicates })).ok();
        }
        valid.insert("not".to_string(), duplicates);
    }
    if valid.is_empty() {
        return None;
    }
    let absent: serde_json::Value = match each.as_slice() {
        [one] => serde_json::json!({ "not": one }),
        _ => serde_json::json!({ "not": { "anyOf": each } }),
    };
    serde_json::from_value::<Schema>(serde_json::json!({ "anyOf": [absent, valid] })).ok()
}

/// The checks of present keys that leave a key of `judged` in the buffer whatever their values
/// (see [`leftover_check`]): two names of an aliased field of `taken_keys` that serde sees (none
/// of `taken`), and a judged key besides them. An order with both names before that key makes
/// serde reject the second name as a duplicate field and leave the key; without a third key the
/// failing name is the last one, whichever order.
///
/// For each field's names `names`, that is two of `names` and a judged key outside them, or three
/// of `names` one of which is judged: `{"allOf": [{"anyOf": <each two of names>}, {"anyOf": <each
/// judged key outside names>}]}` and a `required` set of each such three, so the check grows with
/// the pairs plus the judged keys rather than with their product. When either side is one set,
/// the sets of the product are no more, and are each one `required`.
fn duplicate_leftovers(
    taken_keys: &FlattenedKeys,
    judged: &[&str],
    taken: &BTreeSet<String>,
) -> Vec<serde_json::Value> {
    let mut sets: Vec<serde_json::Value> = Vec::new();
    for group in taken_keys.alias_groups {
        let names: Vec<&str> = group
            .iter()
            .copied()
            .filter(|name: &&str| !taken.contains(*name))
            .collect();
        let mut pairs: Vec<[&str; 2]> = Vec::new();
        for (index, first) in names.iter().enumerate() {
            for second in &names[index + 1..] {
                pairs.push([first, second]);
            }
        }
        let outside: Vec<&str> = judged
            .iter()
            .copied()
            .filter(|key: &&str| !names.contains(key))
            .collect();
        if pairs.len() == 1 || outside.len() == 1 {
            for [first, second] in &pairs {
                for key in &outside {
                    sets.push(serde_json::json!({ "required": [first, second, key] }));
                }
            }
        } else if !pairs.is_empty() && !outside.is_empty() {
            let pairs: Vec<serde_json::Value> = pairs
                .iter()
                .map(|pair: &[&str; 2]| serde_json::json!({ "required": pair }))
                .collect();
            let outside: Vec<serde_json::Value> = outside
                .iter()
                .map(|key: &&str| serde_json::json!({ "required": [key] }))
                .collect();
            sets.push(serde_json::json!({ "allOf": [{ "anyOf": pairs }, { "anyOf": outside }] }));
        }
        for (index, first) in names.iter().enumerate() {
            for (offset, second) in names[index + 1..].iter().enumerate() {
                for third in &names[index + offset + 2..] {
                    if [first, second, third]
                        .iter()
                        .any(|name| judged.contains(name))
                    {
                        sets.push(serde_json::json!({ "required": [first, second, third] }));
                    }
                }
            }
        }
    }
    sets
}

/// Merges the properties of `inner`, the plain object of an `Option` flattened field, into
/// `properties`, and returns what the parent does with the keys no field names (`unnamed` so far).
/// serde gives the field `None` when its type rejects the object, so the field's keys may hold any
/// value, and it rejects nothing: no check of its own (a map's, a closure, a presence check) moves
/// up, and a map types no key. A closed object still names every key it allows. What the keys it
/// leaves in the buffer must hold is [`leftover_check`]'s.
fn merge_optional(
    properties: &mut BTreeMap<String, Schema>,
    inner: JsonSchema,
    unnamed: Unnamed,
) -> Unnamed {
    for key in inner.properties.into_keys() {
        properties.entry(key).or_insert(Schema::Bool(true));
    }
    match (inner.additional_properties, unnamed) {
        (Some(Schema::Bool(false)), unnamed) => unnamed,
        (Some(_), Unnamed::Closed | Unnamed::Open) => Unnamed::Read,
        (_, unnamed) => open_unless_typed(unnamed),
    }
}

/// The keys a flattened part with the keys `taken_keys` takes whenever they are there: all of
/// them, but for an `Option`'s adjacently tagged content (see `FlattenedKeys::content`), which
/// serde leaves in the map when it rejects the tag before it.
fn always_taken(taken_keys: &FlattenedKeys, optional: bool) -> impl Iterator<Item = String> {
    taken_keys
        .keys
        .iter()
        .filter(move |key: &&&str| {
            !optional
                || taken_keys
                    .content
                    .as_ref()
                    .is_none_or(|content: &AdjacentContent| content.key != **key)
        })
        .map(|key: &&str| (*key).to_string())
}

/// Merges the properties `inner` of a flattened field into `properties`. Two fields read a key
/// that is there when the first one left it in the buffer, so both schemas judge it, unless the
/// second may read without the key (`skips`: an earlier field took it, or the second reads it
/// through an `Option`). The schema that is there then stays. A key no earlier schema names
/// takes the field's schema, unless an earlier part takes it whenever it is there (`unseen`): the
/// field never sees it then, and serde reads the field without it (its default), so the key may
/// hold whatever the part accepts.
fn merge_properties(
    properties: &mut BTreeMap<String, Schema>,
    inner: BTreeMap<String, Schema>,
    unseen: &BTreeSet<String>,
    skips: impl Fn(&str) -> bool,
) {
    for (key, schema) in inner {
        match properties.entry(key) {
            Entry::Vacant(entry) if unseen.contains(entry.key()) => {
                entry.insert(Schema::Bool(true));
            }
            Entry::Vacant(entry) => {
                entry.insert(schema);
            }
            Entry::Occupied(mut entry) if !skips(entry.key()) => {
                let first: Schema = entry.insert(Schema::Bool(true));
                entry.insert(both(first, schema));
            }
            Entry::Occupied(_) => {}
        }
    }
}

/// The schema of a value that `first` and `second` both accept.
fn both(first: Schema, second: Schema) -> Schema {
    if first == second || second == Schema::Bool(true) {
        first
    } else if first == Schema::Bool(true) {
        second
    } else {
        Schema::from(JsonSchema {
            all_of: Some(vec![first, second]),
            ..JsonSchema::default()
        })
    }
}

/// Adds the keys `inner` requires to `required`, and returns whether one of them is in `taken`
/// (serde never hands that key over, so the object matches nothing).
fn merge_required(
    required: &mut Vec<String>,
    inner: Option<Vec<String>>,
    taken: &BTreeSet<String>,
) -> bool {
    let mut never: bool = false;
    for key in inner.unwrap_or_default() {
        if taken.contains(&key) {
            never = true;
        } else if !required.contains(&key) {
            required.push(key);
        }
    }
    never
}

/// The keys a `deny_unknown_fields` object with flattened fields does not name, where serde
/// rejects every key left in the buffer, whoever read it: closed when `exact` (every key it
/// names, and every key a part evaluates, is one of `allowed`), otherwise open, with a closure
/// check of `allowed` joining `closures`. A merged type that reads the map whole names keys serde
/// still rejects, and a part or a map check evaluates keys `unevaluatedProperties` would then
/// let through.
fn deny_unknown(exact: bool, allowed: &BTreeSet<String>, closures: &mut Vec<Schema>) -> Unnamed {
    if exact {
        Unnamed::Closed
    } else {
        closures.push(closure_check(allowed.iter()));
        Unnamed::Open
    }
}

/// The object of `properties` and `required`, with the `allOf` of `parts` and `checks`, and
/// `unnamed` the schema of the keys it does not name: `additionalProperties` without parts,
/// `unevaluatedProperties` (which sees what the parts evaluate) with them.
fn object_of(
    properties: BTreeMap<String, Schema>,
    required: Vec<String>,
    mut parts: Vec<Schema>,
    checks: Vec<Schema>,
    unnamed: Option<Schema>,
) -> JsonSchema {
    let without_parts: bool = parts.is_empty();
    let mut schema: JsonSchema = JsonSchema {
        type_: Some(JsonType::Object.into()),
        properties,
        required: (!required.is_empty()).then_some(required),
        ..JsonSchema::default()
    };
    parts.extend(checks);
    if without_parts || unnamed == Some(Schema::Bool(true)) {
        schema.additional_properties = unnamed;
    } else if let Some(unnamed) = unnamed {
        schema.extensions.insert(
            "unevaluatedProperties".to_string(),
            crate::json_schema::to_value_unchecked(&unnamed)
                .unwrap_or(serde_json::Value::Bool(false)),
        );
    }
    schema.all_of = (!parts.is_empty()).then_some(parts);
    schema
}

/// A flattened map (or a struct flattening one) of a derived object: serde hands it every key
/// that no field and no earlier flattened field took, whichever later flattened field reads
/// the key too, so its value schema must hold for each of them.
///
/// The parent's `additionalProperties` (or `unevaluatedProperties`) carries the value schema
/// when that is exact: every key the parent names, and every key a part may evaluate, is one
/// the map never sees. Otherwise (a flattened struct or enum after the map, or one that takes
/// no key, as an internally tagged or untagged enum) the map is an `allOf` check of its own.
struct MapReader {
    /// The map's value schema.
    value: Schema,
    /// The keys serde takes before the map reads (the parent's fields and aliases, the keys
    /// earlier flattened fields take), and the properties of the flattened type itself (a
    /// struct with a flattened map reads its own fields first).
    hidden: BTreeSet<String>,
}

impl MapReader {
    /// The map the merged plain object `inner` is, read after serde took the keys `taken`, or
    /// `None` when its `additionalProperties` constrains no key.
    fn of(taken: &BTreeSet<String>, inner: &JsonSchema) -> Option<MapReader> {
        let value: Schema = match inner.additional_properties.as_ref()? {
            Schema::Bool(_) => return None,
            Schema::Object(value) if **value == JsonSchema::default() => return None,
            value @ Schema::Object(_) => value.clone(),
        };
        Some(MapReader {
            value,
            hidden: taken
                .iter()
                .chain(inner.properties.keys())
                .cloned()
                .collect(),
        })
    }

    /// The `allOf` check: every key outside [`MapReader::hidden`] holds a value of the map's.
    fn check(self) -> Schema {
        Schema::from(JsonSchema {
            properties: self
                .hidden
                .into_iter()
                .map(|key: String| (key, Schema::Bool(true)))
                .collect(),
            additional_properties: Some(self.value),
            ..JsonSchema::default()
        })
    }
}

/// The `allOf` check of each map in `maps` (see [`MapReader::check`]) when the parent's
/// `additionalProperties` (or `unevaluatedProperties`) would let a key one of them reads escape
/// its value schema: the parent names the key (`properties`), or a part may evaluate it
/// (`part_hides_map_keys`). `None` when the parent's keyword is exact and no merged struct's
/// check moved up (`moved`, see [`take_map_checks`]).
///
/// A moved check evaluates every key it sees, so no `additionalProperties` (or
/// `unevaluatedProperties`) of the parent could judge them too: the parent's own maps then
/// become checks as well, after the moved ones.
fn map_checks(
    maps: Vec<MapReader>,
    moved: Vec<Schema>,
    part_hides_map_keys: bool,
    properties: &BTreeMap<String, Schema>,
) -> Option<Vec<Schema>> {
    let exact: bool = moved.is_empty()
        && (maps.is_empty()
            || !part_hides_map_keys
                && maps.iter().all(|map: &MapReader| {
                    properties
                        .keys()
                        .all(|key: &String| map.hidden.contains(key))
                }));
    (!exact).then(|| {
        moved
            .into_iter()
            .chain(maps.into_iter().map(MapReader::check))
            .collect()
    })
}

/// Takes the `allOf` out of `inner`, a flattened field's schema, when every branch is a map's
/// check (see [`MapReader::check`]) or a presence check (see [`is_presence_check`]) and the rest
/// is a plain object (see [`is_plain_object`]), and returns the branches as checks of the
/// parent, where serde hands the field the object without the keys of `hidden` (see
/// [`hide_from_map_check`], [`allow_parent_keys`]); returns none and leaves `inner` as is
/// otherwise.
///
/// A struct whose map judges keys a later flattened field reads too carries its map as such a
/// check, and a struct with an aliased field its names' presence check; each holds of the same
/// object wherever it stands. Moved up into the parent, they let the struct merge as a plain
/// object instead of becoming an `allOf` part, which would call for `unevaluatedProperties`
/// (absent before draft 2019-09).
fn take_map_checks(
    generator: &mut SchemaGenerator,
    inner: &mut JsonSchema,
    hidden: &HiddenKeys,
) -> Vec<Schema> {
    let Some(branches) = inner.all_of.take() else {
        return Vec::new();
    };
    if !branches.is_empty()
        && branches.iter().all(|branch: &Schema| {
            is_map_check(branch) || is_presence_check(branch, &inner.properties)
        })
        && is_plain_object(inner)
    {
        return branches
            .into_iter()
            .map(|check: Schema| {
                if is_map_check(&check) {
                    return hide_from_map_check(check, &hidden.keys);
                }
                let mut check: Box<JsonSchema> = match check.into_box() {
                    Ok(check) => check,
                    Err(value) => return Schema::Bool(value),
                };
                allow_parent_keys(generator, &mut check, hidden);
                Schema::Object(check)
            })
            .collect();
    }
    inner.all_of = Some(branches);
    Vec::new()
}

/// Whether `schema` only checks which keys are present, as an aliased field's check does (see
/// `alias_constraints`), and what keys the object names (`named`) hold, as an `Option` flattened
/// field's [`leftover_check`] does: at any depth, nothing but `required`, `properties` of named
/// keys, `allOf`, `anyOf`, `oneOf`, `not` and boolean schemas. It evaluates no property the object
/// does not name, so it holds of the same object wherever it stands.
fn is_presence_check(schema: &Schema, named: &BTreeMap<String, Schema>) -> bool {
    let Ok(value) = crate::json_schema::to_value_unchecked(schema) else {
        return false;
    };
    let mut stack: Vec<&serde_json::Value> = vec![&value];
    while let Some(node) = stack.pop() {
        let node: &serde_json::Map<String, serde_json::Value> = match node {
            serde_json::Value::Object(node) => node,
            serde_json::Value::Bool(_) => continue,
            _ => return false,
        };
        for (keyword, value) in node {
            match (keyword.as_str(), value) {
                ("required", serde_json::Value::Array(keys))
                    if keys.iter().all(serde_json::Value::is_string) => {}
                ("allOf" | "anyOf" | "oneOf", serde_json::Value::Array(branches)) => {
                    stack.extend(branches);
                }
                ("not", not) => stack.push(not),
                ("properties", serde_json::Value::Object(properties))
                    if properties
                        .keys()
                        .all(|key: &String| named.contains_key(key)) => {}
                _ => return false,
            }
        }
    }
    true
}

/// Whether `schema` has the shape of [`MapReader::check`]: `properties` of `true` only, and an
/// `additionalProperties` schema (or `false`, see [`closure_check`]), nothing else.
fn is_map_check(schema: &Schema) -> bool {
    let Schema::Object(check) = schema else {
        return false;
    };
    let rest: JsonSchema = JsonSchema {
        properties: BTreeMap::new(),
        additional_properties: None,
        ..(**check).clone()
    };
    rest == JsonSchema::default()
        && matches!(
            check.additional_properties,
            Some(Schema::Object(_) | Schema::Bool(false))
        )
        && check
            .properties
            .values()
            .all(|value: &Schema| *value == Schema::Bool(true))
}

/// Whether `check`, a map check (see [`is_map_check`]), is a closure (see [`closure_check`]).
fn is_closure_check(check: &Schema) -> bool {
    matches!(check, Schema::Object(check) if check.additional_properties == Some(Schema::Bool(false)))
}

/// The check that rejects every key but `allowed`: a map check (see [`MapReader::check`]) whose
/// values match nothing. It evaluates no key outside `allowed`, so it holds of the same object
/// wherever it stands, and it moves up through merged parents like a map's check.
fn closure_check<'a>(allowed: impl Iterator<Item = &'a String>) -> Schema {
    MapReader {
        value: Schema::Bool(false),
        hidden: allowed.cloned().collect(),
    }
    .check()
}

/// `check`, a map check (see [`is_map_check`]) of a struct merged into a parent after serde
/// took the keys `taken`, as a check of the parent: the map never sees those keys either.
fn hide_from_map_check(check: Schema, taken: &BTreeSet<String>) -> Schema {
    let mut check: Box<JsonSchema> = match check.into_box() {
        Ok(check) => check,
        Err(value) => return Schema::Bool(value),
    };
    for key in taken {
        check.properties.insert(key.clone(), Schema::Bool(true));
    }
    Schema::Object(check)
}

/// The keys a flattened field of a derived object may read from the map serde hands it.
enum Reads {
    /// These keys only.
    Keys(BTreeSet<String>),
    /// Any key: a map, an open object, or a part that reads the map whole.
    Any,
}

impl Reads {
    /// What a part that does not merge reads: the keys it takes, or the map whole when it takes
    /// none.
    fn of_part(keys: &[&str]) -> Reads {
        if keys.is_empty() {
            Reads::Any
        } else {
            Reads::Keys(keys.iter().map(|key: &&str| (*key).to_string()).collect())
        }
    }

    /// What a merged plain object of a type with `keys` reads: its properties when it reads no
    /// other key or is closed, else any key.
    fn of_merged(inner: &JsonSchema, keys: &FlattenedKeys) -> Reads {
        if !keys.reads_unnamed || matches!(inner.additional_properties, Some(Schema::Bool(false))) {
            Reads::Keys(inner.properties.keys().cloned().collect())
        } else {
            Reads::Any
        }
    }
}

/// Drops from `first_only` (see [`report_key_order`]) each enum of the parent's own before the
/// flattened field at `index` that requires (`required`) every key the enum may see: the enum
/// takes one of them whenever one is there, so the field misses one in every order, and the
/// object is `never` (see [`merge_required`]) whatever the order.
fn settle_key_order(
    first_only: &mut Vec<(usize, bool, FirstOnlyKeys)>,
    index: usize,
    required: Option<&[String]>,
) {
    let Some(required) = required else {
        return;
    };
    let required: BTreeSet<&str> = required.iter().map(String::as_str).collect();
    first_only.retain(|(at, own, seen): &(usize, bool, FirstOnlyKeys)| {
        !(*own && *at < index && seen.keys.iter().all(|key: &&str| required.contains(key)))
    });
}

/// Reports each flattened externally tagged enum of the object `parent` that takes only the
/// first of its keys serde finds in map order (`first_only`: the index in `reads` of the
/// flattened field it is, or is nested in, whether it is that field, and the keys it may see)
/// whose keys another flattened field may read too: for the field itself, a later one only, as
/// serde reads the flattened fields in order and an earlier one has read its keys before the
/// enum takes one.
///
/// With two of those keys in the object, serde gives the enum whichever comes first and leaves the
/// other to the other reader, so whether serde accepts the object depends on the order of its keys
/// (the text's, or the map's: sorted in `serde_json::Value`, as inserted with `preserve_order`). A
/// schema cannot see that order, so the keys are a [`ReverseCodeGenError::FlattenKeyOrder`]. This
/// is conservative: when the other reader accepts whatever value each variant does (a map of the
/// variants' payload type), serde accepts either order, but the derive does not compare schemas.
/// Without another reader the parent decides: one that ignores unknown keys ignores the keys after
/// the first, so the enum's part requires any of its keys and types each one present
/// ([`any_variant_key`]), and a `deny_unknown_fields` one rejects them, as the enum's one-key
/// branches do. An enum nested in a struct that flattens is the struct's field: the struct's own
/// readers are checked where it is built, and every reader of this parent sees the enum's keys,
/// since the struct takes none of them.
fn report_key_order(
    generator: &mut SchemaGenerator,
    parent: &str,
    first_only: &[(usize, bool, FirstOnlyKeys)],
    reads: &[Reads],
) {
    for (index, own, seen) in first_only {
        let mut shared: BTreeSet<String> = BTreeSet::new();
        for (other, read) in reads.iter().enumerate() {
            if other == *index || *own && other < *index {
                continue;
            }
            for key in &seen.keys {
                if match read {
                    Reads::Any => true,
                    Reads::Keys(keys) => keys.contains(*key),
                } {
                    shared.insert((*key).to_string());
                }
            }
        }
        if !shared.is_empty() {
            report_once(
                generator,
                ReverseCodeGenError::FlattenKeyOrder {
                    parent: parent.to_string(),
                    field: seen.field.clone(),
                    keys: shared.into_iter().collect(),
                },
            );
        }
    }
}

/// The name and aliases of each required aliased field in `fields`: an object serde reads holds
/// exactly one name of each.
fn required_alias_groups(
    generator: &SchemaGenerator,
    fields: &[FieldSpec<'_>],
) -> Vec<BTreeSet<String>> {
    fields
        .iter()
        .filter(|field: &&FieldSpec| !field.aliases.is_empty() && reads_required(generator, field))
        .map(|field: &FieldSpec| {
            std::iter::once(field.key)
                .chain(field.aliases.iter().copied())
                .map(str::to_string)
                .collect()
        })
        .collect()
}

/// What the parent does with the keys no field names, `unnamed` so far, once a merged plain
/// object whose `additionalProperties` is `additional` joins it.
fn merge_unnamed(unnamed: Unnamed, additional: Option<Schema>) -> Unnamed {
    match additional {
        // A closed inner object claims only its own properties.
        Some(Schema::Bool(false)) => unnamed,
        None | Some(Schema::Bool(true)) => open_unless_typed(unnamed),
        Some(Schema::Object(ref value)) if **value == JsonSchema::default() => {
            open_unless_typed(unnamed)
        }
        // Every flattened map sees every key no field claims: the values match all.
        Some(value) => match unnamed {
            Unnamed::Closed | Unnamed::Open | Unnamed::Read => Unnamed::Schema(value),
            Unnamed::Schema(previous) => Unnamed::Schema(Schema::from(JsonSchema {
                all_of: Some(vec![previous, value]),
                ..JsonSchema::default()
            })),
        },
    }
}

/// `unnamed`, opened when it was closed.
fn open_unless_typed(unnamed: Unnamed) -> Unnamed {
    match unnamed {
        Unnamed::Closed => Unnamed::Open,
        other => other,
    }
}

/// The `keys` of a [`FlattenSpec`] whose type serde takes no key for (a map).
#[cfg(test)]
pub(super) fn no_keys(_: &mut KeyWalk) -> FlattenedKeys {
    FlattenedKeys::NONE
}

/// [`no_keys`] of an `Option`.
#[cfg(test)]
pub(super) fn no_keys_of_an_option(_: &mut KeyWalk) -> FlattenedKeys {
    FlattenedKeys {
        optional: true,
        ..FlattenedKeys::NONE
    }
}

/// The schema a flattened position (a `#[serde(flatten)]` field, an internally tagged newtype's
/// payload) merges: `schema` itself, except for a `$ref` alone to a schema of a definition (see
/// [`SchemaGenerator::ref_target`]: a standalone schema's body that
/// [`SchemaGenerator::inline_subschema`] made a definition, an entry it hoisted, a named type, a
/// schema inside one by pointer or anchor), which is read as a copy of that schema so it merges as
/// it would in place (a `$ref` to a closed body would reject the parent's keys). A copy that is
/// itself such a `$ref` is read the same way, until a schema repeats. The copy's refs already point
/// into the definitions, which stay. A `$ref` to a standalone resource
/// ([`SchemaGenerator::names_inlined_resource`]) is kept, as the resource is applied whole.
///
/// A body that is a plain object (see [`is_plain_object`]) or declares an identifier (see
/// [`declares_identifier`]) is copied by [`refer_to_body`], so that no `$id` or anchor in it is
/// declared a second time; any other body is copied as is.
fn flattened_view(generator: &mut SchemaGenerator, mut schema: JsonSchema) -> JsonSchema {
    let target: Option<SpecVersion> = generator.settings.target().spec_version();
    let mut followed: BTreeSet<(usize, String)> = BTreeSet::new();
    while let Some(reference) = schema.ref_.as_deref() {
        if schema
            != (JsonSchema {
                ref_: Some(reference.to_string()),
                ..JsonSchema::default()
            })
        {
            break;
        }
        // A standalone resource stays whole, as it would in place: the parent applies it.
        if generator.names_inlined_resource(reference) {
            break;
        }
        let Some((index, pointer)) = generator.ref_target(reference, false) else {
            break;
        };
        let Some(mut copy) = generator
            .definition_subschema(index, &pointer)
            .and_then(|value| serde_json::from_value::<JsonSchema>(value).ok())
        else {
            break;
        };
        if !followed.insert((index, pointer.clone())) {
            break;
        }
        if pointer.is_empty() {
            generator.mark_flattened_copy(index);
        }
        if is_plain_object(&copy) || declares_identifier(&mut copy, target) {
            let reference: String = format!(
                "{}{}",
                provisional_ref(index),
                pointer_to_fragment(&pointer)
            );
            refer_to_body(&mut copy, &reference, target);
        }
        schema = copy;
    }
    schema
}

/// Rewrites `copy`, a copy of the body definition `reference` names, into the schema a
/// flattened position merges, declaring no identifier the definition declares:
///
/// - its property schemas and its `additionalProperties` schema become `$ref`s to the body's
///   own, so a plain object still merges property by property;
/// - each branch of its `allOf`, `anyOf` and `oneOf` is rewritten the same way, since the
///   parent opens those too (a branch that is a resource or has its own `$schema` becomes a
///   `$ref` instead);
/// - any other subschema that declares an identifier becomes a `$ref` to the body's own, so
///   the anchor still resolves to the one schema that declares it;
/// - its own `$id`, `$anchor`, `$dynamicAnchor` and `$recursiveAnchor` (draft-04 `id` too) are
///   dropped, since the definition still declares them in the same resource;
/// - every other keyword stays as written, `additionalProperties: false` included, which the
///   parent then removes or keeps as it would in place.
fn refer_to_body(copy: &mut JsonSchema, reference: &str, target: Option<SpecVersion>) {
    let tables: Tables = Tables::for_model(target);
    let into_body = |pointer: &str| -> JsonSchema {
        JsonSchema {
            ref_: Some(format!("{reference}{}", pointer_to_fragment(pointer))),
            ..JsonSchema::default()
        }
    };
    let raw_into_body = |pointer: &str| -> serde_json::Value {
        serde_json::json!({"$ref": format!("{reference}{}", pointer_to_fragment(pointer))})
    };
    let mut stack: Vec<(&mut JsonSchema, String)> = vec![(copy, String::new())];
    while let Some((node, pointer)) = stack.pop() {
        node.id = None;
        for keyword in ["$anchor", "$dynamicAnchor", "$recursiveAnchor"] {
            node.extensions.remove(keyword);
        }
        if target == Some(SpecVersion::Draft04) {
            node.extensions.remove("id");
        }
        for (key, property) in &mut node.properties {
            if let Schema::Object(_) = property {
                let at: String = format!("{pointer}/properties/{}", escape_pointer_token(key));
                *property = Schema::from(into_body(&at));
            }
        }
        if let Some(Schema::Object(value)) = &node.additional_properties
            && **value != JsonSchema::default()
        {
            let at: String = format!("{pointer}/additionalProperties");
            node.additional_properties = Some(Schema::from(into_body(&at)));
        }
        if let Some(Schema::Object(items)) = &mut node.items
            && declares_identifier(items, target)
        {
            node.items = Some(Schema::from(into_body(&format!("{pointer}/items"))));
        }
        for (keyword, entries) in [
            ("$defs", node.defs.as_mut()),
            ("definitions", node.definitions.as_mut()),
        ] {
            for (key, entry) in entries.into_iter().flatten() {
                if let Schema::Object(object) = entry
                    && declares_identifier(object, target)
                {
                    let at: String = format!("{pointer}/{keyword}/{}", escape_pointer_token(key));
                    *entry = Schema::from(into_body(&at));
                }
            }
        }
        refer_raw_subschemas_to_body(node, &pointer, tables, target, &raw_into_body);
        let JsonSchema {
            all_of,
            any_of,
            one_of,
            ..
        } = node;
        for (keyword, branches) in [("allOf", all_of), ("anyOf", any_of), ("oneOf", one_of)] {
            for (index, branch) in branches.iter_mut().flatten().enumerate() {
                let at: String = format!("{pointer}/{keyword}/{index}");
                let own_resource: bool = matches!(
                    branch,
                    Schema::Object(object)
                        if object.schema.is_some() || resource_uri::is_resource(object)
                );
                if own_resource {
                    *branch = Schema::from(into_body(&at));
                } else if let Schema::Object(object) = branch {
                    stack.push((object.as_mut(), at));
                }
            }
        }
    }
}

/// The part of [`refer_to_body`] for the subschemas `node` holds as raw extensions (found by
/// `tables`): each one that declares an identifier becomes the `$ref` `into_body` makes for its
/// pointer below `pointer`.
fn refer_raw_subschemas_to_body(
    node: &mut JsonSchema,
    pointer: &str,
    tables: Tables,
    target: Option<SpecVersion>,
    into_body: &dyn Fn(&str) -> serde_json::Value,
) {
    for (keyword, value) in &mut node.extensions {
        let Some(position) = tables.position(keyword) else {
            continue;
        };
        let at: String = format!("{pointer}/{}", escape_pointer_token(keyword));
        match (position, value) {
            (
                SubschemaPosition::Array | SubschemaPosition::SingleOrArray,
                serde_json::Value::Array(items),
            ) => {
                for (index, item) in items.iter_mut().enumerate() {
                    if raw_declares_identifier(item, target) {
                        *item = into_body(&format!("{at}/{index}"));
                    }
                }
            }
            (SubschemaPosition::Map, serde_json::Value::Object(entries)) => {
                for (key, entry) in entries.iter_mut() {
                    if raw_declares_identifier(entry, target) {
                        *entry = into_body(&format!("{at}/{}", escape_pointer_token(key)));
                    }
                }
            }
            (SubschemaPosition::Single | SubschemaPosition::SingleOrArray, value) => {
                if raw_declares_identifier(value, target) {
                    *value = into_body(&at);
                }
            }
            (SubschemaPosition::Array | SubschemaPosition::Map, _) => {}
        }
    }
}

/// Whether `schema` only lists properties of an object, so a parent can merge them into its
/// own: no combinator, `$ref`, `$id`, `enum`, `const` or other keyword that would be lost.
fn is_plain_object(schema: &JsonSchema) -> bool {
    let plain: JsonSchema = JsonSchema {
        type_: None,
        properties: BTreeMap::new(),
        additional_properties: None,
        required: None,
        title: None,
        description: None,
        comment: None,
        ..schema.clone()
    };
    plain == JsonSchema::default()
        && schema
            .type_
            .is_none_or(|types| types == JsonType::Object.into())
}

/// `reference` as an error shows it: a provisional ref (see [`provisional_ref`]) names its
/// definition by its preferred `$defs` key, since the final key is not chosen yet.
fn readable_reference(generator: &SchemaGenerator, reference: &str) -> String {
    parse_provisional_ref(reference)
        .and_then(|(index, pointer)| {
            generator
                .definition_name(index)
                .map(|name| format!("#/$defs/{name}{pointer}"))
        })
        .unwrap_or_else(|| reference.to_string())
}
/// Makes `schema`, at a flattened position, judge an object as it would judge the object
/// without the keys in `hidden` (the parent's own fields' and aliases', those of the flattened
/// structs before it, or an internal tag), which serde never hands the flattened field but the
/// schema sees beside its own. Each schema that applies to the object itself, at any depth
/// through the keywords that apply to the same object, is rewritten keyword by keyword (see
/// [`hide_keys_in_object`]); nothing changes when `hidden` is empty. The rewrite is exact for
/// every object the enclosing schema accepts (the only ones whose verdict it decides), where
/// the keys of `hidden.present` are always there.
///
/// - a `$ref` to a schema of a definition (see [`SchemaGenerator::ref_target`]) that any of
///   this touches (see [`sees_keys`]) points at that schema's twin
///   ([`SchemaGenerator::flattened_twin`]) instead: a copy rewritten the same way, made once per
///   schema and key set, so the definition stays as it is where it is used as a value. A twin
///   copies its schema like [`flattened_view`] does, through [`refer_to_body`] when it declares
///   an identifier;
/// - a `$dynamicRef` or `$recursiveRef` whose target may be touched is a
///   [`ReverseCodeGenError::UnflattenableReference`]: the schema it resolves to depends on where
///   evaluation starts, so no copy can stand in for it.
///
/// The walk descends `allOf`, `anyOf`, `oneOf`, `not`, `if`, `then`, `else`, and the schemas of
/// `dependentSchemas` and `dependencies`; refs inside a resource of its own stay as written.
fn allow_parent_keys(
    generator: &mut SchemaGenerator,
    schema: &mut JsonSchema,
    hidden: &HiddenKeys,
) {
    if hidden.keys.is_empty() && hidden.visible.is_none() {
        return;
    }
    let target: Option<SpecVersion> = generator.settings.target().spec_version();
    let mut twins: Vec<(usize, TwinKey)> = Vec::new();
    let Ok(mut value) = crate::json_schema::to_value_unchecked(&*schema) else {
        return;
    };
    allow_keys_in_place(generator, &mut value, hidden, &mut twins);
    if let Ok(allowed) = serde_json::from_value::<JsonSchema>(value) {
        *schema = allowed;
    }
    while let Some((twin, (index, pointer, keys))) = twins.pop() {
        let mut copy: JsonSchema = generator
            .definition_subschema(index, &pointer)
            .and_then(|value| serde_json::from_value::<JsonSchema>(value).ok())
            .unwrap_or_default();
        if declares_identifier(&mut copy, target) {
            let reference: String = format!(
                "{}{}",
                provisional_ref(index),
                pointer_to_fragment(&pointer)
            );
            refer_to_body(&mut copy, &reference, target);
        }
        if let Ok(mut value) = crate::json_schema::to_value_unchecked(&copy) {
            allow_keys_in_place(generator, &mut value, &keys, &mut twins);
            if let Ok(allowed) = serde_json::from_value::<JsonSchema>(value) {
                copy = allowed;
            }
        }
        generator.set_definition_body(twin, copy);
    }
}

/// The keywords whose subschemas apply to the same object as the schema holding them, by
/// position, for [`allow_keys_in_place`] and [`sees_keys`].
const SAME_OBJECT_ARRAYS: [&str; 3] = ["allOf", "anyOf", "oneOf"];
const SAME_OBJECT_SINGLES: [&str; 4] = ["not", "if", "then", "else"];
const SAME_OBJECT_MAPS: [&str; 2] = ["dependentSchemas", "dependencies"];

/// The dynamic reference keywords, which [`allow_parent_keys`] cannot point at a twin.
const DYNAMIC_REFERENCES: [&str; 2] = ["$dynamicRef", "$recursiveRef"];

/// Whether `value` is `true` or `{}`, which reject nothing.
fn accepts_all(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Bool(accepts) => *accepts,
        serde_json::Value::Object(object) => object.is_empty(),
        _ => false,
    }
}

/// `{"not": {}}`, which rejects everything, in every draft (draft 4 has no `false` schema).
fn rejects_all() -> serde_json::Value {
    serde_json::json!({"not": {}})
}

/// [`rejects_all`] as a schema.
pub(super) fn never_schema() -> JsonSchema {
    let mut never: JsonSchema = JsonSchema::default();
    never.extensions.insert(
        "not".to_string(),
        serde_json::Value::Object(serde_json::Map::new()),
    );
    never
}

/// Whether `object` closes itself to keys it does not name: an `additionalProperties` or
/// `unevaluatedProperties` other than `true` or `{}`.
fn closes(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    ["additionalProperties", "unevaluatedProperties"]
        .iter()
        .any(|keyword: &&str| {
            object
                .get(*keyword)
                .is_some_and(|value| !accepts_all(value))
        })
}

/// The keys of `hidden` the `patternProperties` pattern `pattern` matches (ECMA-262 with
/// Unicode semantics, as the validator reads it); none for a pattern that does not compile,
/// which no validator can apply.
fn matched_keys<'a>(pattern: &str, hidden: &'a HiddenKeys) -> Vec<&'a str> {
    keys_matching(pattern, &hidden.keys)
}

/// The keys of `keys` the `patternProperties` pattern `pattern` matches, as [`matched_keys`]
/// reads it.
fn keys_matching<'a>(pattern: &str, keys: &'a BTreeSet<String>) -> Vec<&'a str> {
    let Ok(regex) = ecma_regex::compile(pattern) else {
        return Vec::new();
    };
    keys.iter()
        .map(String::as_str)
        // A key too long to match within the memory limit counts as unmatched.
        .filter(|key: &&str| regex.is_match(key) == Some(true))
        .collect()
}

/// `key` as an ECMA-262 pattern matching it literally under the `u` flag: each syntax
/// character and `/` escaped (the only escapes of punctuation the `u` grammar allows).
fn literal_pattern(key: &str) -> String {
    let mut pattern: String = String::with_capacity(key.len());
    for character in key.chars() {
        if "^$\\.*+?()[]{}|/".contains(character) {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern
}

/// `pattern` made to match no key in `keys` and every other key it matches: a lookahead at the
/// start of the key refuses each of `keys` whole, then the pattern is searched as before.
fn pattern_without(pattern: &str, keys: &[&str]) -> String {
    let refused: Vec<String> = keys.iter().map(|key: &&str| literal_pattern(key)).collect();
    format!("^(?!(?:{})$)[\\s\\S]*?(?:{pattern})", refused.join("|"))
}

/// Whether the trigger list `required` (a `dependentRequired` entry, an array `dependencies`
/// entry) names a hidden key.
fn names_hidden(required: &serde_json::Value, hidden: &HiddenKeys) -> bool {
    required.as_array().is_some_and(|keys| {
        keys.iter()
            .any(|key| key.as_str().is_some_and(|key| hidden.hides(key)))
    })
}

/// Whether `value` (a `const` or one `enum` value) is an object, which the keyword compares
/// with the whole instance, hidden keys included.
fn holds_object(keyword: &str, value: &serde_json::Value) -> bool {
    match (keyword, value) {
        ("const", value) => value.is_object(),
        ("enum", serde_json::Value::Array(values)) => {
            values.iter().any(serde_json::Value::is_object)
        }
        _ => false,
    }
}

/// Whether the verdict of `object` itself (not its subschemas) depends on the keys of `hidden`,
/// so that [`hide_keys_in_object`] changes it.
fn sees_keys_itself(
    object: &serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
) -> bool {
    let named = |keyword: &str| -> bool {
        object
            .get(keyword)
            .and_then(serde_json::Value::as_object)
            .is_some_and(|map| map.keys().any(|key: &String| hidden.hides(key)))
    };
    // With only some keys visible, every other key is hidden: any closure, open or not (an
    // open one evaluates them), and any pattern may see one.
    let shows_only: bool = hidden.visible.is_some()
        && (object.contains_key("additionalProperties")
            || object.contains_key("unevaluatedProperties")
            || object
                .get("patternProperties")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|patterns| !patterns.is_empty()));
    shows_only
        || closes(object)
        || object
            .get("propertyNames")
            .is_some_and(|names| !accepts_all(names))
        || named("properties")
        || named("dependentRequired")
        || named("dependentSchemas")
        || named("dependencies")
        || object
            .get("required")
            .is_some_and(|required| names_hidden(required, hidden))
        || object
            .get("patternProperties")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|patterns| {
                patterns
                    .keys()
                    .any(|pattern| !matched_keys(pattern, hidden).is_empty())
            })
        || ["dependentRequired", "dependencies"]
            .iter()
            .any(|keyword: &&str| {
                object
                    .get(*keyword)
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|entries| {
                        entries.values().any(|entry| names_hidden(entry, hidden))
                    })
            })
        || object.get("maxProperties").is_some()
        || object
            .get("minProperties")
            .is_some_and(|minimum| count_value(minimum) != Some(0))
        || ["const", "enum"].iter().any(|keyword: &&str| {
            object
                .get(*keyword)
                .is_some_and(|value| holds_object(keyword, value))
        })
}

/// Records `error` once.
fn report_once(generator: &mut SchemaGenerator, error: ReverseCodeGenError) {
    if !generator.errors.contains(&error) {
        generator.errors.push(error);
    }
}

/// Rewrites the keywords of `object` itself (not its subschemas) so that it judges an object as
/// it judged the object without the keys of `hidden`, for every object the enclosing schema
/// accepts:
///
/// - `additionalProperties` and `unevaluatedProperties` (other than `true` or `{}`) keep their
///   closure, and `properties` names each hidden key as `true`; a `properties` entry for a
///   hidden key becomes `true` in any case, since the key's value is the parent's;
/// - `propertyNames` `X` becomes `{"anyOf": [{"enum": [hidden...]}, X]}`;
/// - a `patternProperties` pattern matching hidden keys refuses them (see [`pattern_without`]);
/// - a `required` naming a hidden key can never hold, so `{"not": {}}` joins `allOf`;
/// - a `dependentRequired` or `dependencies` entry triggered by a hidden key never applies and
///   goes, as does a `dependentSchemas` or schema `dependencies` one; an entry requiring a
///   hidden key can only hold without its trigger, and becomes `{"not": {}}` in
///   `dependentSchemas` (or `dependencies`, for an array entry);
/// - `minProperties` and `maxProperties` count the hidden keys when all of them are always
///   present; otherwise their count is unknown, a [`ReverseCodeGenError::UnflattenableKeyword`],
///   as is a `const` or `enum` with an object value.
fn hide_keys_in_object(
    generator: &mut SchemaGenerator,
    object: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
) {
    let never: bool = object
        .get("required")
        .is_some_and(|required| names_hidden(required, hidden));
    if let Some(visible) = &hidden.visible {
        show_only_visible_keys(generator, object, hidden, visible);
    } else {
        hide_keys_in_properties(object, hidden);
        hide_keys_in_patterns(object, hidden);
    }
    hide_keys_in_dependencies(object, hidden);
    hide_keys_in_counts(generator, object, hidden);
    if never {
        let all_of: &mut serde_json::Value = object
            .entry("allOf")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if let serde_json::Value::Array(parts) = all_of {
            parts.push(rejects_all());
        }
    }
}

/// Lets the hidden keys through `properties` (when the object is closed or names them) and
/// `propertyNames`.
fn hide_keys_in_properties(
    object: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
) {
    let closed: bool = closes(object);
    if closed || object.contains_key("properties") {
        let properties: &mut serde_json::Value = object
            .entry("properties")
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let serde_json::Value::Object(properties) = properties {
            for key in &hidden.keys {
                if closed || properties.contains_key(key) {
                    properties.insert(key.clone(), serde_json::Value::Bool(true));
                }
            }
        }
    }
    if let Some(names) = object.get_mut("propertyNames")
        && !accepts_all(names)
    {
        let keys: Vec<serde_json::Value> = hidden
            .keys
            .iter()
            .map(|key: &String| serde_json::Value::String(key.clone()))
            .collect();
        *names = serde_json::json!({"anyOf": [{"enum": keys}, names.take()]});
    }
}

/// Rewrites each `patternProperties` pattern that matches a hidden key to skip it.
fn hide_keys_in_patterns(
    object: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
) {
    if let Some(serde_json::Value::Object(patterns)) = object.get_mut("patternProperties")
        && patterns
            .keys()
            .any(|pattern| !matched_keys(pattern, hidden).is_empty())
    {
        let mut rewritten: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for (pattern, schema) in std::mem::take(patterns) {
            let matched: Vec<&str> = matched_keys(&pattern, hidden);
            let pattern: String = if matched.is_empty() {
                pattern
            } else {
                pattern_without(&pattern, &matched)
            };
            match rewritten.remove(&pattern) {
                Some(previous) => {
                    rewritten.insert(pattern, serde_json::json!({"allOf": [previous, schema]}));
                }
                None => {
                    rewritten.insert(pattern, schema);
                }
            }
        }
        *patterns = rewritten;
    }
}

/// The keywords whose subschemas, or the schemas they refer to, may evaluate properties of the
/// same object, which `unevaluatedProperties` then skips.
const EVALUATING_APPLICATORS: [&str; 12] = [
    "allOf",
    "anyOf",
    "oneOf",
    "not",
    "if",
    "then",
    "else",
    "dependentSchemas",
    "dependencies",
    "$ref",
    "$dynamicRef",
    "$recursiveRef",
];

/// [`hide_keys_in_properties`] and [`hide_keys_in_patterns`] for a field that reads only the
/// keys `visible` (see [`HiddenKeys::visible`]): the object is judged on those keys alone, and
/// every other key is left unevaluated, for the parent's `unevaluatedProperties` (a later
/// flattened map's value schema, or its closure) to judge.
///
/// - `properties` keeps only the visible keys' entries;
/// - each `patternProperties` pattern goes, and each visible key it matches gets its schema in
///   `properties` (under `allOf` with one already there);
/// - `additionalProperties` `A` goes, and each visible key no entry or pattern named gets `A`
///   in `properties`; `unevaluatedProperties` goes with it (every key was evaluated here), or,
///   without `additionalProperties`, is rewritten the same way when nothing else at the object
///   evaluates properties, and is a [`ReverseCodeGenError::UnflattenableKeyword`] otherwise;
/// - `propertyNames` `X` becomes `{"anyOf": [{"not": {"enum": [visible...]}}, X]}` (and goes
///   when no key is visible).
fn show_only_visible_keys(
    generator: &mut SchemaGenerator,
    object: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
    visible: &BTreeSet<String>,
) {
    let mut properties: serde_json::Map<String, serde_json::Value> =
        match object.remove("properties") {
            Some(serde_json::Value::Object(properties)) => properties,
            Some(other) => {
                object.insert("properties".to_string(), other);
                serde_json::Map::new()
            }
            None => serde_json::Map::new(),
        };
    properties.retain(|key: &String, _| visible.contains(key));
    let mut named: BTreeSet<String> = properties.keys().cloned().collect();
    if let Some(serde_json::Value::Object(patterns)) = object.remove("patternProperties") {
        for (pattern, schema) in patterns {
            for key in keys_matching(&pattern, visible) {
                named.insert(key.to_string());
                let combined: serde_json::Value = match properties.remove(key) {
                    Some(previous) => serde_json::json!({"allOf": [previous, schema.clone()]}),
                    None => schema.clone(),
                };
                properties.insert(key.to_string(), combined);
            }
        }
    }
    let additional: Option<serde_json::Value> = object.remove("additionalProperties");
    let rest: Option<serde_json::Value> = if additional.is_some() {
        object.remove("unevaluatedProperties");
        additional
    } else if object.contains_key("unevaluatedProperties")
        && EVALUATING_APPLICATORS
            .iter()
            .any(|keyword: &&str| object.contains_key(*keyword))
    {
        report_once(
            generator,
            ReverseCodeGenError::UnflattenableKeyword {
                keyword: "unevaluatedProperties".to_string(),
                keys: hidden.keys.iter().cloned().collect(),
            },
        );
        None
    } else {
        object.remove("unevaluatedProperties")
    };
    if let Some(rest) = rest {
        for key in visible.difference(&named) {
            properties.insert(key.clone(), rest.clone());
        }
    }
    if !properties.is_empty() {
        object.insert(
            "properties".to_string(),
            serde_json::Value::Object(properties),
        );
    }
    if let Some(names) = object.remove("propertyNames") {
        if accepts_all(&names) {
            object.insert("propertyNames".to_string(), names);
        } else if !visible.is_empty() {
            let keys: Vec<serde_json::Value> = visible
                .iter()
                .map(|key: &String| serde_json::Value::String(key.clone()))
                .collect();
            object.insert(
                "propertyNames".to_string(),
                serde_json::json!({"anyOf": [{"not": {"enum": keys}}, names]}),
            );
        }
    }
}

/// Drops dependency entries triggered by hidden keys, turns entries requiring one into
/// `{"not": {}}`, and removes a dependency map the rewrite emptied.
fn hide_keys_in_dependencies(
    object: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
) {
    let dependency_keywords: [&str; 3] = ["dependentRequired", "dependentSchemas", "dependencies"];
    let filled: Vec<&str> = dependency_keywords
        .into_iter()
        .filter(|keyword: &&str| {
            object
                .get(*keyword)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|entries| !entries.is_empty())
        })
        .collect();
    let mut forbidden: Vec<(&str, String)> = Vec::new();
    for keyword in ["dependentRequired", "dependencies"] {
        let Some(serde_json::Value::Object(entries)) = object.get_mut(keyword) else {
            continue;
        };
        entries.retain(|trigger, _| !hidden.hides(trigger));
        for (trigger, entry) in entries.iter_mut() {
            if names_hidden(entry, hidden) {
                if keyword == "dependencies" {
                    *entry = rejects_all();
                } else {
                    forbidden.push(("dependentSchemas", trigger.clone()));
                }
            }
        }
    }
    if let Some(serde_json::Value::Object(entries)) = object.get_mut("dependentRequired") {
        entries.retain(|trigger, _| {
            !forbidden
                .iter()
                .any(|(_, forbidden): &(&str, String)| forbidden == trigger)
        });
    }
    if let Some(serde_json::Value::Object(entries)) = object.get_mut("dependentSchemas") {
        entries.retain(|trigger, _| !hidden.hides(trigger));
    }
    for (keyword, trigger) in forbidden {
        let entries: &mut serde_json::Value = object
            .entry(keyword)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let serde_json::Value::Object(entries) = entries {
            let schema: serde_json::Value = match entries.remove(&trigger) {
                Some(previous) => serde_json::json!({"allOf": [previous, rejects_all()]}),
                None => rejects_all(),
            };
            entries.insert(trigger, schema);
        }
    }
    // A dependency keyword the rewrite emptied goes too.
    for keyword in filled {
        if object
            .get(keyword)
            .and_then(serde_json::Value::as_object)
            .is_some_and(serde_json::Map::is_empty)
        {
            object.remove(keyword);
        }
    }
}

/// Adds the number of hidden keys every object holds to `minProperties` and `maxProperties`
/// when that number is fixed, and reports a count or an object `const`/`enum` that cannot be
/// written without them.
fn hide_keys_in_counts(
    generator: &mut SchemaGenerator,
    object: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &HiddenKeys,
) {
    let (hidden_count, absent): (Option<u64>, Vec<String>) = hidden_key_count(hidden);
    for keyword in ["minProperties", "maxProperties"] {
        let Some(count) = object.get_mut(keyword) else {
            continue;
        };
        let limit: Option<u64> = count_value(count);
        if keyword == "minProperties" && limit == Some(0) {
            continue;
        }
        match (limit, hidden_count) {
            (Some(limit), Some(hidden_count)) => {
                *count = serde_json::Value::from(limit.saturating_add(hidden_count));
            }
            _ => report_once(
                generator,
                ReverseCodeGenError::UnflattenableKeyword {
                    keyword: keyword.to_string(),
                    keys: absent.clone(),
                },
            ),
        }
    }
    for keyword in ["const", "enum"] {
        if object
            .get(keyword)
            .is_some_and(|value| holds_object(keyword, value))
        {
            report_once(
                generator,
                ReverseCodeGenError::UnflattenableKeyword {
                    keyword: keyword.to_string(),
                    keys: hidden.keys.iter().cloned().collect(),
                },
            );
        }
    }
}

/// The value of a `minProperties` or `maxProperties` count, an integer written as an integer
/// or as a float with no fraction (`1.0`).
fn count_value(count: &serde_json::Value) -> Option<u64> {
    count
        .as_number()
        .and_then(crate::number::non_negative_integer)
}

/// How many of the hidden keys every object holds, when that number is fixed, and the hidden
/// keys an object may lack otherwise. The number is fixed when every hidden key is always
/// present or is a name of one required aliased field, of which exactly one is present, and the
/// names of different fields do not overlap.
fn hidden_key_count(hidden: &HiddenKeys) -> (Option<u64>, Vec<String>) {
    if hidden.visible.is_some() {
        return (None, hidden.keys.iter().cloned().collect());
    }
    let mut grouped: BTreeSet<&String> = BTreeSet::new();
    let mut disjoint: bool = true;
    for group in &hidden.exactly_one {
        for key in group {
            disjoint &= !hidden.present.contains(key) && grouped.insert(key);
        }
    }
    let absent: Vec<String> = hidden
        .keys
        .iter()
        .filter(|key: &&String| {
            !(hidden.present.contains(*key) || disjoint && grouped.contains(key))
        })
        .cloned()
        .collect();
    let exact: bool =
        disjoint && absent.is_empty() && grouped.iter().all(|key| hidden.keys.contains(*key));
    let count: usize = hidden.present.len() + hidden.exactly_one.len();
    (
        exact.then(|| u64::try_from(count).unwrap_or(u64::MAX)),
        absent,
    )
}

/// Whether `object` requires a hidden key, so it never holds, refers to another schema and declares
/// nothing another schema may name: [`allow_keys_in_place`] then writes it `{"not": {}}`, whatever
/// else it holds. A schema that fails gives no annotations, so nothing else in it counts, and the
/// twins its refs would call for are never made: types that flatten each other would otherwise
/// make one for each set of keys their parents hide. One that refers to nothing gains
/// `{"not": {}}` in its `allOf` instead (see [`hide_keys_in_object`]), so no pointer moves.
fn never_seen(object: &serde_json::Map<String, serde_json::Value>, hidden: &HiddenKeys) -> bool {
    object
        .get("required")
        .is_some_and(|required| names_hidden(required, hidden))
        && refers_and_declares_nothing(object)
}

/// Whether `object` or any schema in it refers to another schema, and none declares a name
/// another schema may refer to (an identifier, an anchor, or a definitions container).
fn refers_and_declares_nothing(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    const DECLARING: [&str; 7] = [
        "$id",
        "id",
        "$anchor",
        "$dynamicAnchor",
        "$recursiveAnchor",
        "$defs",
        "definitions",
    ];
    let mut refers: bool = false;
    let mut stack: Vec<&serde_json::Map<String, serde_json::Value>> = vec![object];
    while let Some(object) = stack.pop() {
        if DECLARING
            .iter()
            .any(|keyword| object.contains_key(*keyword))
        {
            return false;
        }
        refers |= std::iter::once("$ref")
            .chain(DYNAMIC_REFERENCES)
            .any(|keyword| object.contains_key(keyword));
        let mut values: Vec<&serde_json::Value> = object.values().collect();
        while let Some(value) = values.pop() {
            match value {
                serde_json::Value::Object(child) => stack.push(child),
                serde_json::Value::Array(items) => values.extend(items),
                _ => {}
            }
        }
    }
    refers
}

/// Whether `object` is the root of a schema resource of its own.
fn starts_own_resource(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    object
        .get("$id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(resource_uri::starts_resource)
}

/// The walk of [`allow_parent_keys`] over one schema, as JSON: each twin it makes is pushed to
/// `twins` (with what it copies) for the caller to fill.
fn allow_keys_in_place(
    generator: &mut SchemaGenerator,
    value: &mut serde_json::Value,
    hidden: &HiddenKeys,
    twins: &mut Vec<(usize, TwinKey)>,
) {
    let mut stack: Vec<(&mut serde_json::Value, bool)> = vec![(value, false)];
    while let Some((node, in_resource)) = stack.pop() {
        if !in_resource
            && let serde_json::Value::Object(object) = &*node
            && !starts_own_resource(object)
            && never_seen(object, hidden)
        {
            *node = rejects_all();
            continue;
        }
        let serde_json::Value::Object(object) = node else {
            continue;
        };
        let in_resource: bool = in_resource || starts_own_resource(object);
        hide_keys_in_object(generator, object, hidden);
        if !in_resource {
            if let Some(serde_json::Value::String(reference)) = object.get_mut("$ref")
                && let Some((index, pointer)) = flattened_ref_target(generator, reference)
                && sees_keys(generator, index, &pointer, hidden)
            {
                // The twin stands in for the whole definition here, which is left unused if
                // nothing else refers to it.
                if pointer.is_empty() {
                    generator.mark_flattened_copy(index);
                }
                let (twin, new): (usize, Option<TwinKey>) =
                    generator.flattened_twin((index, pointer, hidden.clone()));
                if let Some(key) = new {
                    twins.push((twin, key));
                }
                *reference = provisional_ref(twin);
            }
            for keyword in DYNAMIC_REFERENCES {
                let Some(reference) = object.get(keyword).and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                let safe: bool = generator
                    .ref_target(reference, true)
                    .is_some_and(|(index, pointer)| !sees_keys(generator, index, &pointer, hidden));
                if !safe {
                    let error: ReverseCodeGenError = ReverseCodeGenError::UnflattenableReference {
                        keyword: keyword.to_string(),
                        reference: readable_reference(generator, reference),
                    };
                    report_once(generator, error);
                }
            }
        }
        for (keyword, child) in object.iter_mut() {
            let keyword: &str = keyword.as_str();
            if SAME_OBJECT_SINGLES.contains(&keyword) {
                stack.push((child, in_resource));
            } else if SAME_OBJECT_ARRAYS.contains(&keyword) {
                if let serde_json::Value::Array(items) = child {
                    stack.extend(items.iter_mut().map(|item| (item, in_resource)));
                }
            } else if SAME_OBJECT_MAPS.contains(&keyword)
                && let serde_json::Value::Object(entries) = child
            {
                stack.extend(
                    entries
                        .values_mut()
                        .filter(|entry| !entry.is_array())
                        .map(|entry| (entry, in_resource)),
                );
            }
        }
    }
}

/// The subschemas of `object` that apply to the same object, for [`sees_keys`].
fn same_object_subschemas(
    object: &serde_json::Map<String, serde_json::Value>,
) -> impl Iterator<Item = &serde_json::Value> {
    object.iter().flat_map(|(keyword, value)| {
        let children: Vec<&serde_json::Value> = match value {
            serde_json::Value::Array(items) if SAME_OBJECT_ARRAYS.contains(&keyword.as_str()) => {
                items.iter().collect()
            }
            serde_json::Value::Object(entries) if SAME_OBJECT_MAPS.contains(&keyword.as_str()) => {
                entries.values().filter(|entry| !entry.is_array()).collect()
            }
            _ if SAME_OBJECT_SINGLES.contains(&keyword.as_str()) => vec![value],
            _ => Vec::new(),
        };
        children
    })
}

/// The schema the `$ref` `reference` at a flattened position names, for [`allow_keys_in_place`]:
/// a schema of a definition ([`SchemaGenerator::ref_target`]), or the body of a copy of the
/// schema resource it names ([`SchemaGenerator::resource_view`]). A resource that cannot be
/// copied is a [`ReverseCodeGenError::UnflattenableReference`], since its body may see the keys.
fn flattened_ref_target(
    generator: &mut SchemaGenerator,
    reference: &str,
) -> Option<(usize, String)> {
    match generator.resource_view(reference) {
        Some(Ok(copy)) => Some((copy, String::new())),
        Some(Err(error)) => {
            report_once(generator, error);
            None
        }
        None => generator.ref_target(reference, false),
    }
}

/// Whether the verdict of the schema at `pointer` in the definition at `index` depends on the
/// keys of `hidden` (see [`sees_keys_itself`]), on it or on a schema that applies to the same
/// object, at any depth, through refs (each schema read once). A reference whose target cannot
/// be read counts as depending on them, since it may resolve to one that does.
fn sees_keys(
    generator: &mut SchemaGenerator,
    index: usize,
    pointer: &str,
    hidden: &HiddenKeys,
) -> bool {
    let Some(start) = generator.definition_subschema(index, pointer) else {
        return false;
    };
    let mut read: BTreeSet<(usize, String)> = BTreeSet::from([(index, pointer.to_string())]);
    let mut stack: Vec<(serde_json::Value, bool)> = vec![(start, false)];
    while let Some((node, in_resource)) = stack.pop() {
        let serde_json::Value::Object(object) = &node else {
            continue;
        };
        if sees_keys_itself(object, hidden) {
            return true;
        }
        let in_resource: bool = in_resource || starts_own_resource(object);
        if !in_resource {
            let mut targets: Vec<(usize, String)> = Vec::new();
            if let Some(reference) = object.get("$ref").and_then(serde_json::Value::as_str) {
                match generator.resource_view(reference) {
                    Some(Ok(copy)) => targets.push((copy, String::new())),
                    Some(Err(_)) => return true,
                    None => targets.extend(generator.ref_target(reference, false)),
                }
            }
            for keyword in DYNAMIC_REFERENCES {
                if let Some(reference) = object.get(keyword).and_then(serde_json::Value::as_str) {
                    match generator.ref_target(reference, true) {
                        Some(target) => targets.push(target),
                        None => return true,
                    }
                }
            }
            for (index, pointer) in targets {
                if let Some(target) = generator.definition_subschema(index, &pointer)
                    && read.insert((index, pointer))
                {
                    stack.push((target, false));
                }
            }
        }
        stack.extend(same_object_subschemas(object).map(|child| (child.clone(), in_resource)));
    }
    false
}

/// How a derived enum's variants are tagged: serde's enum representations.
#[derive(Debug, Clone, Copy)]
pub enum Tagging {
    /// `{"Variant": payload}`, a unit variant as the string `"Variant"`.
    External,
    /// `#[serde(tag = "t")]`: the tag inside the payload's own object.
    Internal {
        /// The tag key.
        tag: &'static str,
    },
    /// `#[serde(tag = "t", content = "c")]`: `{"t": "Variant", "c": payload}`.
    Adjacent {
        /// The tag key.
        tag: &'static str,
        /// The content key.
        content: &'static str,
    },
    /// `#[serde(untagged)]`: the bare payload.
    Untagged {
        /// `#[json_schema(one_of)]`: the branches under `oneOf`, not `anyOf`.
        one_of: bool,
        /// `#[json_schema(flatten_single_entry)]`: an enum of one branch is that branch.
        flatten_single_entry: bool,
    },
}

/// The fields of one derived enum variant.
#[derive(Debug, Clone, Copy)]
pub enum VariantShape<'a> {
    /// No fields.
    Unit,
    /// One unnamed field.
    Newtype {
        /// Its type's `json_schema_with`.
        schema: SchemaRef<'a>,
        /// Its type's `json_schema_flattened`: the object an internal tag merges into.
        flattened: SchemaRef<'a>,
        /// Whether serde reads the variant adjacently tagged without its content key: it reads
        /// an absent content as the field's type through its own deserializer
        /// ([`ToJsonSchema::READS_ABSENT`](super::ToJsonSchema::READS_ABSENT): an `Option`, a
        /// `Box` of one), unless the variant has `deserialize_with`.
        reads_absent: bool,
    },
    /// A newtype variant whose field serde skips: read as a unit variant, except that
    /// adjacently tagged an absent content is read as the field's type, so the content is
    /// required unless that type reads an absent value.
    SkippedNewtype {
        /// Whether the field's type reads an absent value (an `Option`, a `Box` of one), so
        /// serde reads the variant adjacently tagged without its content key.
        reads_absent: bool,
    },
    /// A tuple variant: an array of the schemas of the fields serde reads, which may be one or
    /// none, of at least `required` elements (see [`tuple_schema`]).
    Tuple {
        /// The schema of each field serde reads, in order.
        items: &'a [SchemaRef<'a>],
        /// One past the last field serde reads that has no `#[serde(default)]`.
        required: usize,
    },
    /// [`VariantShape::Tuple`] of a written enum, some of whose elements serde may leave out (see
    /// [`omitting_tuple_schema`]).
    OmittingTuple {
        /// The schema of each field, in order.
        items: &'a [SchemaRef<'a>],
        /// Whether serde may leave out the field, for each of `items`.
        omitted: &'a [bool],
    },
    /// Named fields.
    Struct(ObjectSpec<'a>),
}

/// One variant of a derived enum.
#[derive(Debug, Clone, Copy)]
pub struct VariantSpec<'a> {
    /// The serde name (the tag value).
    pub name: &'static str,
    /// The variant's `#[serde(alias = "...")]` names, which serde reads as `name`.
    pub aliases: &'a [&'static str],
    /// The variant's `///` doc lines (see [`doc_description`]).
    pub doc: &'a [&'a str],
    /// The variant's fields.
    pub shape: VariantShape<'a>,
    /// `#[serde(untagged)]` on the variant: tried after the tagged ones, as its bare payload.
    pub untagged: bool,
    /// `#[serde(other)]`: the unit variant every unknown tag deserializes to.
    pub other: bool,
}

/// A derived enum (other than an externally tagged one of unit variants, a value enum).
#[derive(Debug, Clone, Copy)]
pub struct EnumSpec<'a> {
    /// The tagging of every variant without `#[serde(untagged)]`.
    pub tagging: Tagging,
    /// The variants serde deserializes, in declaration order.
    pub variants: &'a [VariantSpec<'a>],
    /// `#[serde(deny_unknown_fields)]`: a struct variant, and an adjacently tagged object, rejects
    /// the keys it does not read, as serde ignores them otherwise.
    pub denies: bool,
    /// Whether this is the schema serde reads under `#[serde(flatten)]`, where an externally
    /// tagged unit variant is the key with a `null` value.
    pub flattened: bool,
}

/// The schema of a derived enum: one branch per variant.
///
/// The tagged variants' branches sit under one `oneOf` (a single branch stands alone), and
/// externally tagged unit variants share one `{"type": "string", "enum": [...]}` branch
/// (`const` when there is only one), first.
/// The `#[serde(untagged)]` variants, which serde tries after the tagged ones, follow that group
/// under an `anyOf`. An untagged enum's branches sit under `anyOf`, or `oneOf` with
/// `#[json_schema(one_of)]`; with `#[json_schema(flatten_single_entry)]`, a single branch that
/// is no schema resource (nor a `$ref` to one, [`SchemaGenerator::names_inlined_resource`]) is
/// the schema itself.
///
/// serde reads the variants of an enum it reads under `#[serde(flatten)]` from an owned copy,
/// an internally tagged variant's fields always (it buffers the map to find the tag), and an
/// untagged variant from a borrowed copy, whatever reads the enum.
pub fn enum_schema(generator: &mut SchemaGenerator, spec: &EnumSpec<'_>) -> JsonSchema {
    if generator.writes() {
        let variants: Vec<VariantSpec<'_>> = spec.variants.iter().map(written_variant).collect();
        let written: EnumSpec<'_> = EnumSpec {
            variants: &variants,
            ..*spec
        };
        return enum_branches(generator, &written);
    }
    enum_branches(generator, spec)
}

/// `variant` as serde writes it: under its own name alone, an `other` one too.
fn written_variant<'a>(variant: &VariantSpec<'a>) -> VariantSpec<'a> {
    VariantSpec {
        aliases: &[],
        other: false,
        ..*variant
    }
}

/// [`enum_schema`] with the variants as the generator's contract has them.
fn enum_branches(generator: &mut SchemaGenerator, spec: &EnumSpec<'_>) -> JsonSchema {
    let outer: Reader = generator.reader();
    let writes: bool = generator.writes();
    let reader: Reader = match outer {
        Reader::FlatMap => Reader::Buffered,
        reader => reader,
    };
    let buffered: bool = reader == Reader::Buffered && !writes;
    // Whether an untagged variant of a written enum adds nothing to the object the enum is
    // written into.
    let mut writes_nothing: bool = false;
    let mut unit_names: Vec<serde_json::Value> = Vec::new();
    let mut tagged: Vec<Schema> = Vec::new();
    let mut untagged: Vec<Schema> = Vec::new();
    // The keys of every branch, and the branches left open, when one is closed over its keys.
    let mut keys: Option<ObjectKeys> = Some(ObjectKeys::default());
    let mut open: [Vec<Schema>; 2] = [Vec::new(), Vec::new()];
    let mut closes: bool = false;
    let other_names: Vec<serde_json::Value> = spec
        .variants
        .iter()
        .filter(|variant| !variant.untagged && !variant.other)
        .flat_map(variant_names)
        .collect();
    for variant in spec.variants {
        let tagging: Option<Tagging> = (!variant.untagged).then_some(spec.tagging);
        let reader: Reader = match tagging {
            Some(Tagging::Untagged { .. }) | None if writes => outer,
            _ if writes => Reader::Strict,
            Some(Tagging::Untagged { .. }) | None => Reader::Strict,
            Some(Tagging::Internal { .. }) => Reader::Buffered,
            Some(Tagging::External | Tagging::Adjacent { .. }) => reader,
        };
        let branch: Option<JsonSchema> =
            generator.reading(reader, |generator: &mut SchemaGenerator| {
                variant_branch(
                    generator,
                    spec,
                    variant,
                    (tagging, buffered),
                    &other_names,
                    &mut unit_names,
                )
            });
        let Some(mut branch) = branch else {
            continue;
        };
        let bare: bool = variant.untagged || matches!(spec.tagging, Tagging::Untagged { .. });
        let title: Option<String> = (bare && generator.settings.untagged_enum_variant_titles)
            .then(|| variant.name.to_string());
        if writes && bare && outer != Reader::Strict {
            writes_nothing |= std::mem::take(&mut generator.flattened_option);
            if is_unit(&branch) {
                writes_nothing = true;
                continue;
            }
        }
        if generator.tracks_keys() {
            let mut open_branch: JsonSchema = branch.clone();
            let held: Option<ObjectKeys> = match generator.take_closure(&branch) {
                Some(Closure::Closed { open, keys }) => {
                    closes = true;
                    open_branch = *open;
                    keys
                }
                Some(Closure::Outer(keys)) => Some(keys),
                Some(Closure::Unknown) => None,
                None => object_keys(generator, &branch),
            };
            keys = keys
                .zip(held)
                .map(|(keys, held): (ObjectKeys, ObjectKeys)| keys.and(held));
            annotate_branch(&mut open_branch, variant.doc, title.as_deref());
            open[usize::from(bare)].push(Schema::from(open_branch));
        }
        annotate_branch(&mut branch, variant.doc, title.as_deref());
        if bare {
            untagged.push(Schema::from(branch));
        } else {
            tagged.push(Schema::from(branch));
        }
    }
    if writes_nothing && tagged.is_empty() && untagged.is_empty() && unit_names.is_empty() {
        generator.set_closure(&null_unit(), None);
        return null_unit();
    }
    let open: Option<JsonSchema> = closes.then(|| {
        let [tagged, untagged] = open;
        joined_branches(generator, spec, unit_names.clone(), tagged, untagged)
    });
    let schema: JsonSchema = joined_branches(generator, spec, unit_names, tagged, untagged);
    let closure: Option<Closure> = match open {
        Some(open) => Some(Closure::Closed {
            open: Box::new(open),
            keys,
        }),
        None => keys.filter(|_| generator.tracks_keys()).map(Closure::Outer),
    };
    generator.set_closure(&schema, closure);
    if writes {
        generator.flattened_option = writes_nothing;
    }
    schema
}

/// `branch` with the doc lines `doc` as its `description`, and `title` unless it has one.
fn annotate_branch(branch: &mut JsonSchema, doc: &[&str], title: Option<&str>) {
    branch.description = doc_description(doc).or(branch.description.take());
    if branch.title.is_none() {
        branch.title = title.map(str::to_string);
    }
}

/// The branches of the enum `spec` as one schema (see [`enum_schema`]): the externally tagged
/// unit variants' `unit_names`, the other `tagged` ones, then the `untagged` ones.
fn joined_branches(
    generator: &SchemaGenerator,
    spec: &EnumSpec<'_>,
    unit_names: Vec<serde_json::Value>,
    tagged: Vec<Schema>,
    untagged: Vec<Schema>,
) -> JsonSchema {
    let tagged: Option<Schema> = tagged_branches(tagged, unit_names);
    let mut branches: Vec<Schema> = tagged.into_iter().chain(untagged).collect();
    let (untagged_enum, one_of, flatten_single_entry): (bool, bool, bool) = match spec.tagging {
        Tagging::Untagged {
            one_of,
            flatten_single_entry,
        } => (true, one_of, flatten_single_entry),
        _ => (false, false, false),
    };
    if flatten_single_entry
        && let [Schema::Object(branch)] = branches.as_slice()
        && !super::resource_uri::is_resource(branch)
        && !branch
            .ref_
            .as_deref()
            .is_some_and(|reference: &str| generator.names_inlined_resource(reference))
    {
        let Some(branch) = branches.pop().and_then(Schema::into_object) else {
            unreachable!("matched one object branch");
        };
        return branch;
    }
    if let [Schema::Object(branch)] = branches.as_slice()
        && !untagged_enum
        && branch.one_of.is_some()
    {
        // Every variant is tagged: the branches' own `oneOf` is the enum's.
        let Some(branch) = branches.pop().and_then(Schema::into_object) else {
            unreachable!("matched one object branch");
        };
        return branch;
    }
    if one_of {
        JsonSchema {
            one_of: Some(branches),
            ..JsonSchema::default()
        }
    } else if branches.len() == 1 && !untagged_enum {
        branches
            .pop()
            .and_then(Schema::into_object)
            .unwrap_or_default()
    } else {
        JsonSchema {
            any_of: Some(branches),
            ..JsonSchema::default()
        }
    }
}

/// The tagged variants' branches as one schema, if there are any: `unit_names`' shared branch, then
/// `tagged`, under a `oneOf` when there is more than one.
fn tagged_branches(mut tagged: Vec<Schema>, unit_names: Vec<serde_json::Value>) -> Option<Schema> {
    if !unit_names.is_empty() {
        tagged.insert(0, Schema::from(string_values(unit_names)));
    }
    match tagged.len() {
        0 => None,
        1 => tagged.pop(),
        _ => Some(Schema::from(JsonSchema {
            one_of: Some(tagged),
            ..JsonSchema::default()
        })),
    }
}

/// The branch of `variant` in the schema of `spec` (none for an externally tagged unit
/// variant, whose name joins `unit_names`), read with `tagging` (none for an untagged variant),
/// with serde reading the enum from a buffered copy when `buffered`.
fn variant_branch(
    generator: &mut SchemaGenerator,
    spec: &EnumSpec,
    variant: &VariantSpec,
    (tagging, buffered): (Option<Tagging>, bool),
    other_names: &[serde_json::Value],
    unit_names: &mut Vec<serde_json::Value>,
) -> Option<JsonSchema> {
    match tagging {
        Some(Tagging::External) => {
            external_branch(generator, spec, variant, other_names, unit_names)
        }
        Some(Tagging::Internal { tag }) if generator.writes() => {
            Some(written_internal_branch(generator, spec, variant, tag))
        }
        Some(Tagging::Adjacent { tag, content }) if generator.writes() => Some(
            written_adjacent_branch(generator, spec, variant, tag, content),
        ),
        Some(Tagging::Internal { tag }) => Some(internal_branch(
            generator,
            spec,
            variant,
            tag,
            other_names,
            buffered,
        )),
        Some(Tagging::Adjacent { tag, content }) => Some(adjacent_branch(
            generator,
            spec,
            variant,
            tag,
            content,
            other_names,
        )),
        Some(Tagging::Untagged { .. }) | None => Some(match variant.shape {
            VariantShape::Newtype { flattened, .. } if generator.merged() => {
                merged_payload(generator, flattened)
            }
            shape => payload_schema(generator, shape),
        }),
    }
}

/// The payload `flattened` of an untagged newtype variant whose enum is part of another object:
/// the type's own definition is closed over its keys, so the payload has a definition that is not.
fn merged_payload(generator: &mut SchemaGenerator, flattened: SchemaRef<'_>) -> JsonSchema {
    let reader: Reader = generator.reader();
    let (payload, name): (JsonSchema, Option<String>) = generator.named_reading(reader, flattened);
    let keys: Option<ObjectKeys> = object_keys(generator, &payload);
    let payload: JsonSchema = shared_part(generator, name, payload);
    closed_object(generator, payload, keys, false)
}

/// `{"type": "string", "const": v}` for one value, `{"type": "string", "enum": [...]}` for
/// several.
fn string_values(mut values: Vec<serde_json::Value>) -> JsonSchema {
    let (enum_values, const_value) = if values.len() == 1 {
        (None, values.pop())
    } else {
        (Some(values), None)
    };
    JsonSchema {
        type_: Some(JsonType::String.into()),
        enum_values,
        const_value,
        ..JsonSchema::default()
    }
}

/// The schema of a variant's fields on their own (an untagged variant, an external or
/// adjacent payload): `null` for a unit variant (or a newtype whose field serde skips), the
/// field's schema for a newtype, an array of the fields' schemas for a tuple, an object
/// for named fields.
fn payload_schema(generator: &mut SchemaGenerator, shape: VariantShape) -> JsonSchema {
    match shape {
        VariantShape::Unit | VariantShape::SkippedNewtype { .. } => JsonSchema {
            type_: Some(JsonType::Null.into()),
            ..JsonSchema::default()
        },
        VariantShape::Newtype { schema, .. } => schema.call(generator),
        VariantShape::Tuple { items, required } => tuple_schema(generator, items, required),
        VariantShape::OmittingTuple { items, omitted } => {
            omitting_tuple_schema(generator, items, omitted)
        }
        VariantShape::Struct(object) => object_schema(generator, &object),
    }
}

/// An array of at least `required` and at most `items.len()` values, each matching the schema at
/// its position. serde reads a tuple's elements in order and, once the array runs out, fills in
/// each remaining field from its `#[serde(default)]` or rejects the array, so `required` is one
/// past the last field without a default. It writes every element.
pub fn tuple_schema(
    generator: &mut SchemaGenerator,
    items: &[SchemaRef<'_>],
    required: usize,
) -> JsonSchema {
    let items: Vec<JsonSchema> = items
        .iter()
        .map(|item: &SchemaRef<'_>| item.call(generator))
        .collect();
    let required: usize = if generator.writes() {
        items.len()
    } else {
        required
    };
    let schema: JsonSchema = sequence_schema(items, required);
    if let Some(items) = schema.extensions.get("prefixItems") {
        generator.hand_out("prefixItems", items);
    }
    schema
}

/// The array serde writes for a tuple whose fields it may leave out where `omitted` says so
/// (`#[serde(skip_serializing_if = "...")]`). An element left out moves the ones after it
/// forward, so each position holds its own field or a later one that enough fields before it can
/// make way for.
pub fn omitting_tuple_schema(
    generator: &mut SchemaGenerator,
    items: &[SchemaRef<'_>],
    omitted: &[bool],
) -> JsonSchema {
    let schemas: Vec<JsonSchema> = items
        .iter()
        .map(|item: &SchemaRef<'_>| item.call(generator))
        .collect();
    let positions: Vec<JsonSchema> = (0..schemas.len())
        .map(|position: usize| {
            let mut held: Vec<Schema> = Vec::new();
            let mut omissible: usize = omitted.iter().take(position).filter(|may| **may).count();
            for (index, schema) in schemas.iter().enumerate().skip(position) {
                let schema: Schema = Schema::from(schema.clone());
                if index - position <= omissible && !held.contains(&schema) {
                    held.push(schema);
                }
                omissible += usize::from(omitted.get(index) == Some(&true));
            }
            match held.as_slice() {
                [Schema::Object(only)] => (**only).clone(),
                _ => JsonSchema {
                    any_of: Some(held),
                    ..JsonSchema::default()
                },
            }
        })
        .collect();
    let always: usize = schemas.len() - omitted.iter().filter(|may| **may).count();
    sequence_schema(positions, always)
}

/// An object with exactly the one key `key`, whose value matches `value`.
fn single_key_object(key: &str, value: JsonSchema) -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Object.into()),
        properties: BTreeMap::from([(key.to_string(), Schema::from(value))]),
        required: Some(vec![key.to_string()]),
        additional_properties: Some(Schema::Bool(false)),
        ..JsonSchema::default()
    }
}

/// An externally tagged variant's branch, or `None` for a unit variant, whose name joins
/// `unit_names` (outside `#[serde(flatten)]`, where the `#[serde(other)]` variant also reads any
/// string that names no other variant).
///
/// Read from a buffered copy ([`Reader::Buffered`]), a unit variant is also its name as the key
/// of a single-key object whose value is a unit ([`unit_schema`]).
fn external_branch(
    generator: &mut SchemaGenerator,
    spec: &EnumSpec,
    variant: &VariantSpec,
    other_names: &[serde_json::Value],
    unit_names: &mut Vec<serde_json::Value>,
) -> Option<JsonSchema> {
    let unit: bool = matches!(
        variant.shape,
        VariantShape::Unit | VariantShape::SkippedNewtype { .. }
    );
    if unit && !spec.flattened {
        if variant.other {
            return Some(tag_schema(variant, other_names));
        }
        unit_names.extend(variant_names(variant));
        if !generator.buffered() {
            return None;
        }
    }
    let mut payload: JsonSchema = if unit {
        unit_schema(generator)
    } else {
        generator
            .as_value(|generator: &mut SchemaGenerator| payload_schema(generator, variant.shape))
    };
    if spec.flattened && !generator.writes() {
        payload = buffered_external_payload(payload, variant.shape, generator.settings.target());
    }
    let keys: ObjectKeys =
        ObjectKeys::of(std::iter::once(variant.name).chain(variant.aliases.iter().copied()));
    if variant.aliases.is_empty() {
        let object: JsonSchema = single_key_object(variant.name, payload);
        return Some(closed_object(generator, object, Some(keys), false));
    }
    // One single-key object per name: the names are distinct keys, so exactly one matches.
    let branches: Vec<Schema> = std::iter::once(variant.name)
        .chain(variant.aliases.iter().copied())
        .map(|name| Schema::from(single_key_object(name, payload.clone())))
        .collect();
    let object: JsonSchema = JsonSchema {
        one_of: Some(branches),
        ..JsonSchema::default()
    };
    Some(closed_object(generator, object, Some(keys), false))
}

/// The payload `payload` of an externally tagged variant of shape `shape`, as serde reads it from
/// a buffered copy (under `#[serde(flatten)]`, or as an internally tagged newtype's payload).
///
/// serde's `ContentDeserializer` reads a struct variant without flattened fields from the
/// sequence of its fields in order as well as from a map ([`positional_schema`]). Any other
/// payload is as the generator builds it there ([`Reader::Buffered`]).
///
/// `target` (`OpenAPI` 3.0) that cannot describe the positional array keeps a struct variant's
/// object only, stricter than serde, rather than failing on `prefixItems`.
fn buffered_external_payload(
    payload: JsonSchema,
    shape: VariantShape,
    target: TargetDialect,
) -> JsonSchema {
    match shape {
        VariantShape::Struct(object)
            if object.flattens.is_empty() && target != TargetDialect::OpenApi30 =>
        {
            let positional: JsonSchema = positional_schema(&object, &payload);
            JsonSchema {
                any_of: Some(vec![Schema::from(payload), Schema::from(positional)]),
                ..JsonSchema::default()
            }
        }
        _ => payload,
    }
}

/// The sequence serde reads the struct (or struct variant) `object` from, positionally: one
/// element per field in declaration order, matching the schema of its property in `body` (the
/// object's schema), `null` too for a field written `Option` (`None`, as the element cannot be
/// absent). Trailing fields with `#[serde(default)]` may be left out; serde rejects extra
/// elements. A struct with flattened fields reads only a map.
fn positional_schema(object: &ObjectSpec, body: &JsonSchema) -> JsonSchema {
    let elements: Vec<JsonSchema> = read_fields(object.fields)
        .map(|field: &FieldSpec| {
            let element: JsonSchema = match body.properties.get(field.key) {
                Some(Schema::Object(element)) => (**element).clone(),
                Some(Schema::Bool(true)) | None => JsonSchema::default(),
                Some(Schema::Bool(false)) => never_schema(),
            };
            if field.positional.stripped_option {
                super::nullable(element)
            } else {
                element
            }
        })
        .collect();
    let min_items: usize = read_fields(object.fields)
        .enumerate()
        .filter(|(_, field): &(usize, &FieldSpec)| !field.positional.serde_default)
        .last()
        .map_or(0, |(last, _): (usize, &FieldSpec)| last + 1);
    sequence_schema(elements, min_items)
}

/// An array of `items` in order, of at least `min_items` and at most `items.len()` elements.
fn sequence_schema(items: Vec<JsonSchema>, min_items: usize) -> JsonSchema {
    let prefix: Vec<serde_json::Value> = items
        .into_iter()
        .map(|item: JsonSchema| {
            crate::json_schema::to_value_unchecked(&Schema::from(item))
                .unwrap_or(serde_json::Value::Bool(true))
        })
        .collect();
    let len: u64 = u64::try_from(prefix.len()).unwrap_or(u64::MAX);
    let mut schema: JsonSchema = JsonSchema {
        type_: Some(JsonType::Array.into()),
        min_items: Some(u64::try_from(min_items).unwrap_or(u64::MAX)),
        max_items: Some(len),
        ..JsonSchema::default()
    };
    if !prefix.is_empty() {
        schema
            .extensions
            .insert("prefixItems".to_string(), serde_json::Value::Array(prefix));
    }
    schema
}

/// A variant's serde name and its aliases, as JSON strings.
fn variant_names(variant: &VariantSpec) -> impl Iterator<Item = serde_json::Value> {
    std::iter::once(variant.name)
        .chain(variant.aliases.iter().copied())
        .map(|name| serde_json::Value::String(name.to_string()))
}

/// The schema of a tag key's value: the variant's name, or for `#[serde(other)]` any string
/// that names no other variant (`other_names`).
fn tag_schema(variant: &VariantSpec, other_names: &[serde_json::Value]) -> JsonSchema {
    if variant.other {
        let mut schema: JsonSchema = JsonSchema {
            type_: Some(JsonType::String.into()),
            ..JsonSchema::default()
        };
        if !other_names.is_empty() {
            schema.extensions.insert(
                "not".to_string(),
                serde_json::json!({ "enum": other_names }),
            );
        }
        schema
    } else {
        string_values(variant_names(variant).collect())
    }
}

/// The adjacent tag of `variant`: the variant's name ([`tag_schema`]). serde reads it with
/// `deserialize_enum`, so read from an owned buffered copy (`buffered`, under `#[serde(flatten)]`
/// or inside an internally tagged enum) it is also a one-key object of that name holding a unit
/// ([`map_form_tag`]). Elsewhere the map form is left out, stricter than `serde_json`, as for an
/// externally tagged unit variant (DESIGN.md).
fn adjacent_variant_tag_schema(
    variant: &VariantSpec,
    other_names: &[serde_json::Value],
    buffered: bool,
) -> JsonSchema {
    if !buffered {
        return tag_schema(variant, other_names);
    }
    let map_form: JsonSchema = if variant.other {
        let excluded: Vec<&str> = other_names
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        map_form_tag(None, &excluded)
    } else {
        let names: Vec<&str> = std::iter::once(variant.name)
            .chain(variant.aliases.iter().copied())
            .collect();
        map_form_tag(Some(&names), &[])
    };
    JsonSchema {
        any_of: Some(vec![
            Schema::from(tag_schema(variant, other_names)),
            Schema::from(map_form),
        ]),
        ..JsonSchema::default()
    }
}

/// [`tag_schema`] for an internal tag. serde reads the tag of an enum it reads from a buffered
/// copy (`by_index`: [`Reader::Buffered`], or under `#[serde(flatten)]`) with
/// `deserialize_identifier`, which also takes an unsigned integer as the index of a variant among
/// those it reads with a tag (skipped and untagged ones have none); a `#[serde(other)]` variant,
/// the last of them, also reads every index past its own. Read from the text, the tag is a string.
fn internal_tag_schema(
    spec: &EnumSpec,
    variant: &VariantSpec,
    other_names: &[serde_json::Value],
    by_index: bool,
) -> JsonSchema {
    let mut schema: JsonSchema = tag_schema(variant, other_names);
    let Some(index) = spec
        .variants
        .iter()
        .filter(|tagged: &&VariantSpec| !tagged.untagged)
        .position(|tagged: &VariantSpec| std::ptr::eq(tagged, variant))
        .filter(|_| by_index)
    else {
        return schema;
    };
    let types: TypeSet = TypeSet::from(JsonType::String).with(JsonType::Integer);
    if variant.other {
        schema.type_ = Some(types);
        schema.minimum = Some(serde_json::Number::from(index));
        schema.maximum = Some(serde_json::Number::from(u64::MAX));
        return schema;
    }
    let mut values: Vec<serde_json::Value> = variant_names(variant).collect();
    values.push(serde_json::Value::from(index));
    JsonSchema {
        type_: Some(types),
        enum_values: Some(values),
        ..JsonSchema::default()
    }
}

/// What serde writes for an internally tagged variant: the tag, and beside it the variant's
/// fields, or what a newtype's payload writes into the same object.
fn written_internal_branch(
    generator: &mut SchemaGenerator,
    spec: &EnumSpec<'_>,
    variant: &VariantSpec<'_>,
    tag: &'static str,
) -> JsonSchema {
    let mut fields: Vec<FieldSpec<'_>> = vec![written_tag(tag, variant)];
    let payload: Vec<FlattenSpec<'_>>;
    let (flattens, denies): (&[FlattenSpec<'_>], bool) = match variant.shape {
        VariantShape::Struct(object) => {
            fields.extend(object.fields);
            (object.flattens, object.denies)
        }
        VariantShape::Newtype { flattened, .. } => {
            payload = vec![FlattenSpec {
                field: variant.name,
                schema: flattened,
                keys: KeysRef::Static(|_: &mut KeyWalk| FlattenedKeys::NONE),
            }];
            (&payload, false)
        }
        VariantShape::Unit
        | VariantShape::SkippedNewtype { .. }
        | VariantShape::Tuple { .. }
        | VariantShape::OmittingTuple { .. } => (&[], false),
    };
    let object: ObjectSpec<'_> = ObjectSpec {
        name: variant.name,
        fields: &fields,
        flattens,
        denies: denies || spec.denies,
    };
    written_object(generator, &object)
}

/// The key `tag`, which holds the name of `variant`.
fn written_tag<'a>(tag: &'static str, variant: &VariantSpec<'a>) -> FieldSpec<'a> {
    FieldSpec {
        key: tag,
        constant: Some(variant.name),
        ..FieldSpec::BLANK
    }
}

/// What serde writes for an adjacently tagged variant: the tag, and the payload under the content
/// key unless the variant has none.
fn written_adjacent_branch(
    generator: &mut SchemaGenerator,
    spec: &EnumSpec<'_>,
    variant: &VariantSpec<'_>,
    tag: &'static str,
    content: &'static str,
) -> JsonSchema {
    let (mut properties, required) = object_properties(generator, &[written_tag(tag, variant)]);
    let mut required: Vec<String> = required.unwrap_or_default();
    if !matches!(
        variant.shape,
        VariantShape::Unit | VariantShape::SkippedNewtype { .. }
    ) {
        let payload: JsonSchema = generator
            .as_value(|generator: &mut SchemaGenerator| payload_schema(generator, variant.shape));
        properties.insert(content.to_string(), Schema::from(payload));
        required.push(content.to_string());
    }
    let keys: ObjectKeys = ObjectKeys::of(properties.keys().map(String::as_str));
    let closes: bool = generator.denies_unknown() || spec.denies;
    let object: JsonSchema = object_of(properties, required, Vec::new(), Vec::new(), None);
    closed_object(generator, object, Some(keys), closes)
}

/// An internally tagged variant's branch: its fields' object with the tag key added.
///
/// A newtype's payload is read from the same object, so its flattened schema takes the tag
/// when it is a plain object, and is an `allOf` part beside the tag otherwise; a unit payload
/// reads an object with no key but the tag. serde takes the tag out before it reads the fields,
/// so a plain payload or a merged flattened struct that requires the tag key can never be read,
/// and the branch rejects everything (`{"not": {}}` joins its `allOf`).
fn internal_branch(
    generator: &mut SchemaGenerator,
    spec: &EnumSpec,
    variant: &VariantSpec,
    tag: &str,
    other_names: &[serde_json::Value],
    by_index: bool,
) -> JsonSchema {
    let tag_value: Schema = Schema::from(internal_tag_schema(spec, variant, other_names, by_index));
    let mut keys: Option<ObjectKeys> = Some(ObjectKeys::default());
    let closes: bool = match variant.shape {
        VariantShape::Struct(object) => !object.denies,
        VariantShape::Newtype { .. } => true,
        VariantShape::Unit
        | VariantShape::SkippedNewtype { .. }
        | VariantShape::Tuple { .. }
        | VariantShape::OmittingTuple { .. } => false,
    };
    let mut object: JsonSchema = match variant.shape {
        // serde ignores every key but the tag, `deny_unknown_fields` or not.
        VariantShape::Unit
        | VariantShape::SkippedNewtype { .. }
        | VariantShape::Tuple { .. }
        | VariantShape::OmittingTuple { .. } => JsonSchema {
            type_: Some(JsonType::Object.into()),
            ..JsonSchema::default()
        },
        VariantShape::Struct(object) => {
            let mut object: JsonSchema = generator
                .as_part(|generator: &mut SchemaGenerator| object_schema(generator, &object));
            keys = object_keys(generator, &object);
            // serde takes the tag out before it reads the fields, flattened ones included.
            allow_parent_keys(generator, &mut object, &HiddenKeys::tag(tag));
            object
        }
        VariantShape::Newtype { flattened, .. } => {
            let (payload, name): (JsonSchema, Option<String>) = generator.payload(flattened);
            keys = object_keys(generator, &payload);
            let mut payload: JsonSchema = flattened_view(generator, payload);
            if is_unit(&payload) {
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    additional_properties: Some(Schema::Bool(false)),
                    title: payload.title,
                    description: payload.description,
                    comment: payload.comment,
                    extensions: payload.extensions,
                    ..JsonSchema::default()
                }
            } else if is_plain_object(&payload) {
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    ..payload
                }
            } else {
                if let Some(name) = name {
                    payload = generator.shared_payload(&name, payload);
                }
                allow_parent_keys(generator, &mut payload, &HiddenKeys::tag(tag));
                JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    all_of: Some(vec![Schema::from(payload)]),
                    ..JsonSchema::default()
                }
            }
        }
    };
    // Own fields cannot be named like the tag (serde refuses that), so a required tag key comes
    // from a merged flattened struct or a plain payload, which never sees it.
    if object
        .required
        .as_ref()
        .is_some_and(|required: &Vec<String>| required.iter().any(|key| key == tag))
    {
        object
            .all_of
            .get_or_insert_with(Vec::new)
            .push(never_schema().into());
    }
    object.properties.insert(tag.to_string(), tag_value);
    let mut required: Vec<String> = vec![tag.to_string()];
    required.extend(
        object
            .required
            .take()
            .unwrap_or_default()
            .into_iter()
            .filter(|key| key != tag),
    );
    object.required = Some(required);
    let keys: Option<ObjectKeys> = keys.map(|keys: ObjectKeys| keys.and(ObjectKeys::of([tag])));
    closed_object(generator, object, keys, closes)
}

/// Whether `schema` is the schema of a unit type ([`unit_schema`], [`unit_struct_schema`]) and
/// nothing else but annotations and keywords the model does not read.
fn is_unit(schema: &JsonSchema) -> bool {
    let bare: JsonSchema = JsonSchema {
        title: None,
        description: None,
        comment: None,
        extensions: BTreeMap::default(),
        ..schema.clone()
    };
    [null_unit(), buffered_unit(), buffered_unit_struct()].contains(&bare)
}

/// `{"type": "null"}`.
fn null_unit() -> JsonSchema {
    JsonSchema {
        type_: Some(JsonType::Null.into()),
        ..JsonSchema::default()
    }
}

/// `null` or an empty object.
fn buffered_unit() -> JsonSchema {
    JsonSchema {
        type_: Some(TypeSet::from(JsonType::Null).with(JsonType::Object)),
        additional_properties: Some(Schema::Bool(false)),
        ..JsonSchema::default()
    }
}

/// `null`, an empty object or an empty array.
fn buffered_unit_struct() -> JsonSchema {
    JsonSchema {
        type_: Some(
            TypeSet::from(JsonType::Null)
                .with(JsonType::Object)
                .with(JsonType::Array),
        ),
        additional_properties: Some(Schema::Bool(false)),
        max_items: Some(0),
        ..JsonSchema::default()
    }
}

/// The schema of `()` (and of a unit variant's value): `null`, and an empty object too where
/// serde reads it from an owned buffered copy ([`Reader::Buffered`]), whose
/// `deserialize_unit` takes an empty map.
#[must_use]
pub fn unit_schema(generator: &SchemaGenerator) -> JsonSchema {
    if generator.buffered() {
        buffered_unit()
    } else {
        null_unit()
    }
}

/// The schema of a unit struct: `null`, and an empty object or an empty array too where serde
/// reads it from an owned buffered copy ([`Reader::Buffered`]), whose `deserialize_unit_struct`
/// takes an empty map or sequence.
#[must_use]
pub fn unit_struct_schema(generator: &SchemaGenerator) -> JsonSchema {
    if generator.buffered() {
        buffered_unit_struct()
    } else {
        null_unit()
    }
}

/// Whether the schemas describe what serde writes
/// ([`Contract::Serialize`](super::Contract::Serialize)).
#[must_use]
pub fn writes(generator: &SchemaGenerator) -> bool {
    generator.writes()
}

/// The schema of what serde writes for the type `T`, whose attributes have `errors` (each a
/// diagnostic code and a message) only as it is written: reports each as a
/// [`ReverseCodeGenError::InvalidWrittenType`].
pub fn invalid_written<T: ?Sized>(
    generator: &mut SchemaGenerator,
    errors: &[(&'static str, &str)],
) -> JsonSchema {
    generator.report_new_errors(
        errors
            .iter()
            .map(
                |(code, message): &(&'static str, &str)| ReverseCodeGenError::InvalidWrittenType {
                    type_name: std::any::type_name::<T>().to_string(),
                    code,
                    message: (*message).to_string(),
                },
            )
            .collect(),
    );
    JsonSchema::default()
}

/// [`invalid_written`] for the root type `T`.
///
/// # Errors
///
/// Always, with each of `errors`.
pub fn invalid_written_root<T: ?Sized>(
    mut generator: SchemaGenerator,
    errors: &[(&'static str, &str)],
) -> super::GeneratedSchemaResult {
    let schema: JsonSchema = invalid_written::<T>(&mut generator, errors);
    generator.into_root_schema(schema)
}

/// Whether serde reads the value being built from an owned buffered copy
/// ([`Reader::Buffered`]), where an externally tagged unit variant is also read from a
/// single-key object.
#[must_use]
pub fn reads_buffered(generator: &SchemaGenerator) -> bool {
    generator.buffered()
}

/// A named type's annotations: `#[json_schema(title, description, comment, id)]` and its `///`
/// doc lines.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContainerSpec<'a> {
    /// `#[json_schema(title = "...")]`.
    pub title: Option<&'a str>,
    /// The `description` lines (see [`doc_description`]): the `#[json_schema(description)]`
    /// attribute as one line, else the doc lines.
    pub description: &'a [&'a str],
    /// `#[json_schema(comment = "...")]` (`$comment`).
    pub comment: Option<&'a str>,
    /// `#[json_schema(id = "...")]` (`$id`).
    pub id: Option<&'a str>,
}

impl ContainerSpec<'_> {
    /// No annotation.
    pub const NONE: ContainerSpec<'static> = ContainerSpec {
        title: None,
        description: &[],
        comment: None,
        id: None,
    };

    /// `schema` with these annotations on top: each one set replaces what the schema has.
    #[must_use]
    pub fn apply(&self, schema: JsonSchema) -> JsonSchema {
        JsonSchema {
            id: self.id.map(str::to_string).or(schema.id),
            title: self.title.map(str::to_string).or(schema.title),
            description: doc_description(self.description).or(schema.description),
            comment: self.comment.map(str::to_string).or(schema.comment),
            ..schema
        }
    }
}

/// A newtype (`struct Name(T);`) or `#[serde(transparent)]` struct: its annotations and the
/// constraint keywords it puts on its field's schema.
#[derive(Debug, Clone, Copy, Default)]
pub struct NewtypeSpec<'a> {
    /// The annotations.
    pub container: ContainerSpec<'a>,
    /// `#[json_schema(minimum = ...)]`.
    pub minimum: Option<NumberLiteral>,
    /// `#[json_schema(maximum = ...)]`.
    pub maximum: Option<NumberLiteral>,
    /// `#[json_schema(exclusive_minimum = ...)]`.
    pub exclusive_minimum: Option<NumberLiteral>,
    /// `#[json_schema(exclusive_maximum = ...)]`.
    pub exclusive_maximum: Option<NumberLiteral>,
    /// `#[json_schema(multiple_of = ...)]`.
    pub multiple_of: Option<NumberLiteral>,
    /// `#[json_schema(min_length = ...)]`.
    pub min_length: Option<u64>,
    /// `#[json_schema(max_length = ...)]`.
    pub max_length: Option<u64>,
    /// `#[json_schema(pattern = "...")]`.
    pub pattern: Option<&'a str>,
    /// The rules of the `validator` and `garde` crates on its field.
    pub validation: Option<Validation<'a>>,
}

impl NewtypeSpec<'_> {
    /// No annotation and no constraint: the base a spec takes what it does not set from.
    pub const NONE: NewtypeSpec<'static> = NewtypeSpec {
        container: ContainerSpec::NONE,
        minimum: None,
        maximum: None,
        exclusive_minimum: None,
        exclusive_maximum: None,
        multiple_of: None,
        min_length: None,
        max_length: None,
        pattern: None,
        validation: None,
    };
}

/// The schema of a newtype: its field's schema `field` with the newtype's constraint keywords
/// and annotations on top, each one set replacing what the field's schema has.
pub fn newtype_schema(
    generator: &mut SchemaGenerator,
    spec: &NewtypeSpec<'_>,
    field: SchemaRef<'_>,
) -> JsonSchema {
    let schema: JsonSchema = field.call(generator);
    let schema: JsonSchema = validated(generator, schema, spec.validation);
    let schema: JsonSchema = spec.container.apply(schema);
    let number = |literal: Option<NumberLiteral>| literal.and_then(NumberLiteral::to_number);
    JsonSchema {
        minimum: number(spec.minimum).or(schema.minimum),
        maximum: number(spec.maximum).or(schema.maximum),
        exclusive_minimum: number(spec.exclusive_minimum).or(schema.exclusive_minimum),
        exclusive_maximum: number(spec.exclusive_maximum).or(schema.exclusive_maximum),
        multiple_of: number(spec.multiple_of).or(schema.multiple_of),
        min_length: spec.min_length.or(schema.min_length),
        max_length: spec.max_length.or(schema.max_length),
        pattern: spec.pattern.map(str::to_string).or(schema.pattern),
        ..schema
    }
}

/// The schema serde reads a newtype as under `#[serde(flatten)]`: its field's flattened schema
/// `flattened` with the newtype's `title`, `description` and `comment`. The constraints are
/// left out: what serde reads there is an object, and they judge only strings and numbers.
pub fn newtype_flattened(
    generator: &mut SchemaGenerator,
    spec: &NewtypeSpec<'_>,
    flattened: SchemaRef<'_>,
) -> JsonSchema {
    ContainerSpec {
        id: None,
        ..spec.container
    }
    .apply(flattened.call(generator))
}

/// The keys serde takes out of its parent's map for the newtype `id` whose field's flattened
/// keys are `keys`: the field's, and a newtype that holds itself ends the walk there.
pub fn newtype_flattened_keys(
    visiting: &mut KeyWalk,
    id: &'static str,
    keys: KeysRef<'_>,
) -> FlattenedKeys {
    visiting.named(id, FlattenedKeys::ENDLESS, |visiting: &mut KeyWalk| {
        keys.call(visiting)
    })
}

/// The schema of a value enum (all unit, externally tagged) with the annotations `container`:
/// its variants' `values` as `enum` (`const` for one), with `"type": "string"` when every value
/// is a serde name and there is one at least. `buffered`, when given, is the enum as
/// [`enum_schema`] describes it, which it is where serde reads it from a buffered copy
/// ([`reads_buffered`]): there serde also reads a unit variant from a single-key object.
pub fn value_enum_schema(
    generator: &mut SchemaGenerator,
    container: &ContainerSpec<'_>,
    values: &[EnumValue<'_>],
    buffered: Option<&EnumSpec<'_>>,
) -> JsonSchema {
    if let Some(spec) = buffered
        && reads_buffered(generator)
    {
        return container.apply(enum_schema(generator, spec));
    }
    let (enum_values, const_value): (Option<Vec<serde_json::Value>>, Option<serde_json::Value>) =
        value_enum_keywords(values);
    let names_only: bool = !values.is_empty()
        && values
            .iter()
            .all(|value: &EnumValue<'_>| matches!(value, EnumValue::Name(_)));
    JsonSchema {
        id: container.id.map(str::to_string),
        type_: names_only.then(|| TypeSet::from(JsonType::String)),
        title: container.title.map(str::to_string),
        description: doc_description(container.description),
        comment: container.comment.map(str::to_string),
        enum_values,
        const_value,
        ..JsonSchema::default()
    }
}

/// The schema of an enum with `#[json_schema(repr)]`: the integers `values`, its variants'
/// discriminants, as `enum` (`const` for one), with the annotations `container`.
#[must_use]
pub fn repr_enum_schema(container: &ContainerSpec<'_>, values: &[i128]) -> JsonSchema {
    let mut numbers: Vec<serde_json::Value> = values
        .iter()
        .filter_map(|&value: &i128| {
            // The reader takes a `repr` of at most 64 bits.
            u64::try_from(value)
                .map(serde_json::Value::from)
                .or_else(|_| i64::try_from(value).map(serde_json::Value::from))
                .ok()
        })
        .collect();
    let (enum_values, const_value) = if numbers.len() == 1 {
        (None, numbers.pop())
    } else {
        (Some(numbers), None)
    };
    container.apply(JsonSchema {
        type_: Some(JsonType::Integer.into()),
        enum_values,
        const_value,
        ..JsonSchema::default()
    })
}

/// The root document of a type: its `json_schema_root` from a default generator.
///
/// # Errors
///
/// The type's errors (see [`ToJsonSchema::json_schema`]).
#[inline]
pub fn root_json_schema<T: ToJsonSchema + ?Sized>() -> ReverseCodeGenResult {
    super::root_schema_for::<T>().map(super::GeneratedSchema::into_schema)
}

/// The root document of the named type `schema_id` (preferred `$defs` key `name`, `$id`
/// `resource_id` when it is a schema resource), whose body `body` builds.
///
/// # Errors
///
/// The errors `generator` finds (see [`SchemaGenerator::into_named_root_schema`]).
#[inline]
pub fn named_root(
    generator: SchemaGenerator,
    schema_id: &str,
    name: impl DefinitionName,
    resource_id: Option<&str>,
    body: impl Fn(&mut SchemaGenerator) -> JsonSchema,
) -> super::GeneratedSchemaResult {
    match resource_id {
        Some(id) => generator.into_resource_root_schema(schema_id, name, id, body),
        None => generator.into_named_root_schema(schema_id, name, body),
    }
}

/// The schema of the named type [`named_root`] describes as part of another: a `$ref` to its
/// definition.
#[inline]
pub fn named_schema(
    generator: &mut SchemaGenerator,
    schema_id: &str,
    name: impl DefinitionName,
    resource_id: Option<&str>,
    body: impl Fn(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    match resource_id {
        Some(id) => generator.derived_resource_subschema(schema_id, name, id, body),
        None => generator.named_subschema(schema_id, name, body),
    }
}

/// [`named_schema`] of a type with `#[json_schema(inline)]`: its body, written where it is used.
/// Only a type that refers back to itself has a definition, as under
/// [`ReverseCodeGenSettings::inline_subschemas`](super::ReverseCodeGenSettings::inline_subschemas).
pub fn inlined_schema(
    generator: &mut SchemaGenerator,
    schema_id: &str,
    name: impl DefinitionName,
    body: impl Fn(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    generator.named_subschema_inlined(schema_id, name, true, body)
}

/// [`named_flattened`] of a type with `#[json_schema(inline)]`: an internally tagged variant
/// that holds it does not share its payload through a definition either.
pub fn inlined_flattened(
    generator: &mut SchemaGenerator,
    schema_id: &str,
    name: impl DefinitionName,
    flattened: impl FnOnce(&mut SchemaGenerator) -> JsonSchema,
    with: impl FnOnce(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    let schema: JsonSchema = named_flattened(generator, schema_id, name, flattened, with);
    generator.inlined_name = None;
    schema
}

/// The schema serde reads the named type `schema_id` as under `#[serde(flatten)]`: `flattened`
/// written in place, without `$id` (see [`SchemaGenerator::inline_named`]; `with` is the type's
/// `json_schema_with`).
#[inline]
pub fn named_flattened(
    generator: &mut SchemaGenerator,
    schema_id: &str,
    name: impl DefinitionName,
    flattened: impl FnOnce(&mut SchemaGenerator) -> JsonSchema,
    with: impl FnOnce(&mut SchemaGenerator) -> JsonSchema,
) -> JsonSchema {
    let schema: JsonSchema = generator.inline_named(schema_id, name, flattened, with);
    JsonSchema { id: None, ..schema }
}

/// An adjacently tagged variant's branch: `{tag: name, content: payload}`, the content
/// absent or `null` for a unit variant, absent or the payload for a newtype variant whose field
/// reads an absent value, and no other key when the enum denies unknown keys.
fn adjacent_branch(
    generator: &mut SchemaGenerator,
    spec: &EnumSpec,
    variant: &VariantSpec,
    tag: &str,
    content: &str,
    other_names: &[serde_json::Value],
) -> JsonSchema {
    let mut properties: BTreeMap<String, Schema> = BTreeMap::new();
    let buffered: bool = generator.buffered();
    properties.insert(
        tag.to_string(),
        Schema::from(adjacent_variant_tag_schema(variant, other_names, buffered)),
    );
    let mut required: Vec<String> = vec![tag.to_string()];
    let payload: JsonSchema = generator
        .as_value(|generator: &mut SchemaGenerator| payload_schema(generator, variant.shape));
    // serde reads an absent content as a unit, or as a newtype's field through serde's
    // missing-field deserializer, which only an `Option` (`deserialize_option`) reads.
    let reads_absent: bool = match variant.shape {
        VariantShape::Unit => true,
        VariantShape::Newtype { reads_absent, .. }
        | VariantShape::SkippedNewtype { reads_absent } => reads_absent,
        VariantShape::Tuple { .. }
        | VariantShape::OmittingTuple { .. }
        | VariantShape::Struct(_) => false,
    };
    if !reads_absent {
        required.push(content.to_string());
    }
    properties.insert(content.to_string(), Schema::from(payload));
    let object: JsonSchema = JsonSchema {
        type_: Some(JsonType::Object.into()),
        properties,
        required: Some(required),
        additional_properties: spec.denies.then_some(Schema::Bool(false)),
        ..JsonSchema::default()
    };
    let keys: ObjectKeys = ObjectKeys::of([tag, content]);
    closed_object(generator, object, Some(keys), !spec.denies)
}

#[cfg(test)]
mod tests {
    use super::{
        DefaultLiteral, EnumValue, FieldSpec, FirstOnlyKeys, FlattenSpec, FlattenedKeys, KeyWalk,
        KeysRef, NumberLiteral, ObjectSpec, Positional, SchemaRef, VariantClosure, VariantKeys,
        VariantReads, VariantShape, any_variant_key, buffered_external_payload, doc_description,
        enum_flattened_keys, generic_name, is_presence_check, keys_matching, no_keys,
        no_keys_of_an_option, object_flattened_keys, object_properties, object_schema,
        positional_schema, unit_schema, unit_struct_schema, value_enum_keywords,
    };
    use crate::json_schema::{JsonSchema, JsonType, Schema};
    use crate::reverse_code_gen::Reader;
    use crate::reverse_code_gen::{SchemaGenerator, TargetDialect};
    use std::collections::{BTreeMap, BTreeSet};

    /// `generic_name` of each `type_name`.
    fn generic_names(type_names: &[&str]) -> Vec<String> {
        type_names
            .iter()
            .map(|type_name: &&str| generic_name(type_name))
            .collect()
    }

    #[test]
    fn generic_name_keeps_the_last_segment_of_each_path() {
        let expected: Vec<String> = vec![
            "Page_for_User".to_string(),
            "Page_for_Page_for_u8".to_string(),
        ];
        let actual: Vec<String> = generic_names(&[
            "my_crate::Page<my_crate::models::User>",
            "my_crate::Page<my_crate::Page<u8>>",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn generic_name_joins_arguments_with_and() {
        let expected: Vec<String> = vec![
            "Pair_for_u8_and_String".to_string(),
            "Fixed_for_u8_and_3".to_string(),
        ];
        let actual: Vec<String> =
            generic_names(&["a::Pair<u8, alloc::string::String>", "a::Fixed<u8, 3>"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn generic_name_leaves_out_lifetimes() {
        let expected: Vec<String> = vec![
            "Labelled_for_u8".to_string(),
            "Labelled_for_u8_and_bool".to_string(),
            "Labelled_for_str".to_string(),
        ];
        let actual: Vec<String> = generic_names(&[
            "a::Labelled<'_, u8>",
            "a::Labelled<'_, '_, u8, bool>",
            "a::Labelled<'_, &str>",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn generic_name_spells_out_tuples_units_and_arrays() {
        let expected: Vec<String> = vec![
            "T_for_Tuple_of_u8_and_bool".to_string(),
            "T_for_unit".to_string(),
            "T_for_Array_of_u8_and_4".to_string(),
            "T_for_Array_of_u8".to_string(),
            "T_for_dyn_Tr".to_string(),
        ];
        let actual: Vec<String> = generic_names(&[
            "a::T<(u8, bool)>",
            "a::T<()>",
            "a::T<[u8; 4]>",
            "a::T<&[u8]>",
            "a::T<dyn a::Tr>",
        ]);
        assert_eq!(expected, actual);
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_key_walk_reads_each_type_once_even_one_that_holds_one_on_the_way() {
        fn read(walk: &mut KeyWalk, reads: &mut Vec<&'static str>, id: &'static str) {
            let held: &[&'static str] = match id {
                "root" => &["shared", "cycle", "shared", "cycle"],
                "cycle" => &["root", "shared"],
                _ => &[],
            };
            walk.named(id, FlattenedKeys::NONE, |walk: &mut KeyWalk| {
                reads.push(id);
                for held in held {
                    read(walk, reads, held);
                }
                FlattenedKeys::NONE
            });
        }
        let mut walk: KeyWalk = KeyWalk::default();
        let mut reads: Vec<&'static str> = Vec::new();
        read(&mut walk, &mut reads, "root");
        read(&mut walk, &mut reads, "root");
        let expected: Vec<&'static str> = vec!["root", "shared", "cycle"];
        assert_eq!(expected, reads);
    }

    /// A check that types only keys the object names moves up like a presence check; one that
    /// types a key the object does not name would evaluate it, so it does not.
    #[test]
    fn a_presence_check_may_type_only_the_keys_the_object_names() {
        let check = |properties: serde_json::Value| -> Schema {
            serde_json::from_value(serde_json::json!({
                "anyOf": [{"not": {"required": ["a"]}}, {"properties": properties}],
            }))
            .expect("schema")
        };
        let named: BTreeMap<String, Schema> = BTreeMap::from([
            ("a".to_string(), Schema::Bool(true)),
            ("c".to_string(), Schema::Bool(true)),
        ]);
        let expected: [bool; 3] = [true, true, false];
        let actual: [bool; 3] = [
            is_presence_check(
                &check(serde_json::json!({"c": {"type": "integer"}})),
                &named,
            ),
            is_presence_check(&check(serde_json::json!({})), &named),
            is_presence_check(
                &check(serde_json::json!({"d": {"type": "integer"}})),
                &named,
            ),
        ];
        assert_eq!(expected, actual);
    }

    type Properties = (BTreeMap<String, Schema>, Option<Vec<String>>);

    /// A schema with every keyword a field attribute can replace set: the base every override
    /// test applies its field attributes to.
    fn base_schema(_generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Integer.into()),
            description: Some("base".to_string()),
            minimum: Some(serde_json::Number::from(3_u64)),
            maximum: Some(serde_json::Number::from(4_u64)),
            exclusive_minimum: Some(serde_json::Number::from(1_u64)),
            exclusive_maximum: Some(serde_json::Number::from(9_u64)),
            multiple_of: Some(serde_json::Number::from(2_u64)),
            min_items: Some(1),
            max_items: Some(2),
            unique_items: Some(false),
            min_length: Some(3),
            max_length: Some(4),
            pattern: Some("base".to_string()),
            deprecated: Some(false),
            default_value: Some(serde_json::Value::Bool(false)),
            ..JsonSchema::default()
        }
    }

    /// A field with no attributes over [`base_schema`].
    const PLAIN: FieldSpec = FieldSpec {
        key: "k",
        schema: SchemaRef::Static(base_schema),
        ..FieldSpec::BLANK
    };

    /// The properties of one field `k` with the given schema and nothing required.
    fn one_property(schema: JsonSchema) -> Properties {
        (
            BTreeMap::from([("k".to_string(), Schema::from(schema))]),
            None,
        )
    }

    fn build(fields: &[FieldSpec]) -> Properties {
        object_properties(&mut SchemaGenerator::default(), fields)
    }

    #[test]
    fn field_without_attributes_keeps_type_schema() {
        let expected: Properties = one_property(base_schema(&mut SchemaGenerator::default()));
        let actual: Properties = build(&[PLAIN]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn field_with_every_attribute_replaces_type_keywords() {
        let expected: Properties = one_property(JsonSchema {
            type_: Some(JsonType::Integer.into()),
            description: Some("Doc".to_string()),
            minimum: Some(serde_json::Number::from(-5_i64)),
            maximum: Some(serde_json::Number::from(18_446_744_073_709_551_615_u64)),
            exclusive_minimum: serde_json::Number::from_f64(0.5),
            exclusive_maximum: serde_json::Number::from_f64(-2.5),
            multiple_of: Some(serde_json::Number::from(7_u64)),
            min_items: Some(10),
            max_items: Some(20),
            unique_items: Some(true),
            min_length: Some(30),
            max_length: Some(40),
            pattern: Some("^a$".to_string()),
            deprecated: Some(true),
            default_value: Some(serde_json::Value::String("d".to_string())),
            ..JsonSchema::default()
        });
        let actual: Properties = build(&[FieldSpec {
            doc: &[" Doc "],
            minimum: Some(NumberLiteral::Signed(-5)),
            maximum: Some(NumberLiteral::Unsigned(u64::MAX)),
            exclusive_minimum: Some(NumberLiteral::Float(0.5)),
            exclusive_maximum: Some(NumberLiteral::Float(-2.5)),
            multiple_of: Some(NumberLiteral::Unsigned(7)),
            min_items: Some(10),
            max_items: Some(20),
            unique_items: true,
            min_length: Some(30),
            max_length: Some(40),
            pattern: Some("^a$"),
            deprecated: true,
            default: Some(DefaultLiteral::String("d")),
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_finite_float_attribute_keeps_type_keyword() {
        let expected: Properties = one_property(base_schema(&mut SchemaGenerator::default()));
        let actual: Properties = build(&[FieldSpec {
            minimum: Some(NumberLiteral::Float(f64::INFINITY)),
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn blank_doc_keeps_type_description() {
        let expected: Properties = one_property(base_schema(&mut SchemaGenerator::default()));
        let actual: Properties = build(&[FieldSpec {
            doc: &["  ", ""],
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn bool_default_replaces_type_default() {
        let expected: Properties = one_property(JsonSchema {
            default_value: Some(serde_json::Value::Bool(true)),
            ..base_schema(&mut SchemaGenerator::default())
        });
        let actual: Properties = build(&[FieldSpec {
            default: Some(DefaultLiteral::Bool(true)),
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_default_replaces_type_default() {
        let expected: Properties = one_property(JsonSchema {
            default_value: Some(serde_json::Value::Number(serde_json::Number::from(-3_i64))),
            ..base_schema(&mut SchemaGenerator::default())
        });
        let actual: Properties = build(&[FieldSpec {
            default: Some(DefaultLiteral::Number(NumberLiteral::Signed(-3))),
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn float_default_replaces_type_default() {
        let expected: Properties = one_property(JsonSchema {
            default_value: serde_json::Number::from_f64(2.5).map(serde_json::Value::Number),
            ..base_schema(&mut SchemaGenerator::default())
        });
        let actual: Properties = build(&[FieldSpec {
            default: Some(DefaultLiteral::Number(NumberLiteral::Float(2.5))),
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_finite_float_default_removes_type_default() {
        let expected: Properties = one_property(JsonSchema {
            default_value: None,
            ..base_schema(&mut SchemaGenerator::default())
        });
        let actual: Properties = build(&[FieldSpec {
            default: Some(DefaultLiteral::Number(NumberLiteral::Float(f64::NAN))),
            ..PLAIN
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_fields_listed_in_field_order() {
        let expected: Option<Vec<String>> = Some(vec!["z".to_string(), "a".to_string()]);
        let actual: Option<Vec<String>> = build(&[
            FieldSpec {
                key: "z",
                required: true,
                ..PLAIN
            },
            FieldSpec { key: "m", ..PLAIN },
            FieldSpec {
                key: "a",
                required: true,
                ..PLAIN
            },
        ])
        .1;
        assert_eq!(expected, actual);
    }

    #[test]
    fn required_aliased_field_is_left_out_of_required() {
        let expected: Option<Vec<String>> = Some(vec!["b".to_string()]);
        let actual: Option<Vec<String>> = build(&[
            FieldSpec {
                key: "a",
                aliases: &["x"],
                required: true,
                ..PLAIN
            },
            FieldSpec {
                key: "b",
                required: true,
                ..PLAIN
            },
        ])
        .1;
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_fields_build_empty_properties_and_no_required() {
        let expected: Properties = (BTreeMap::new(), None);
        let actual: Properties = build(&[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn doc_description_trims_lines_and_drops_outer_blank_lines() {
        let expected: Option<String> = Some("First\n\nx\nLast".to_string());
        let actual: Option<String> = doc_description(&["", " First", "", "   x  ", " Last ", " "]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn doc_description_of_no_lines_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = doc_description(&[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn doc_description_of_blank_lines_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = doc_description(&[" ", "\t"]);
        assert_eq!(expected, actual);
    }

    type EnumKeywords = (Option<Vec<serde_json::Value>>, Option<serde_json::Value>);

    #[test]
    fn single_value_enum_is_const() {
        let expected: EnumKeywords = (None, Some(serde_json::Value::String("a".to_string())));
        let actual: EnumKeywords = value_enum_keywords(&[EnumValue::Name("a")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_enum_lists_names_and_json_values_in_order() {
        let expected: EnumKeywords = (
            Some(vec![
                serde_json::Value::String("a".to_string()),
                serde_json::json!({"k": [1, null]}),
            ]),
            None,
        );
        let actual: EnumKeywords = value_enum_keywords(&[
            EnumValue::Name("a"),
            EnumValue::Json(|| serde_json::json!({"k": [1, null]})),
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_enum_without_variants_is_empty_enum() {
        let expected: EnumKeywords = (Some(Vec::new()), None);
        let actual: EnumKeywords = value_enum_keywords(&[]);
        assert_eq!(expected, actual);
    }

    fn string_schema(_generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::String.into()),
            ..JsonSchema::default()
        }
    }

    fn integer_schema(_generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Integer.into()),
            ..JsonSchema::default()
        }
    }

    fn open_object(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::from([("a".to_string(), Schema::from(string_schema(generator)))]),
            required: Some(vec!["a".to_string()]),
            ..JsonSchema::default()
        }
    }

    fn closed_object(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            additional_properties: Some(Schema::Bool(false)),
            ..open_object(generator)
        }
    }

    fn string_map(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            additional_properties: Some(Schema::from(string_schema(generator))),
            ..JsonSchema::default()
        }
    }

    fn integer_map(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            additional_properties: Some(Schema::from(integer_schema(generator))),
            ..JsonSchema::default()
        }
    }

    fn flattened(flattens: &'static [FlattenSpec]) -> JsonSchema {
        let spec: ObjectSpec = ObjectSpec {
            name: "T",
            fields: &[],
            flattens,
            denies: false,
        };
        object_schema(&mut SchemaGenerator::default(), &spec)
    }

    #[test]
    fn object_schema_flattening_a_closed_object_into_a_parent_ignoring_unknown_keys_is_open() {
        let expected: JsonSchema = open_object(&mut SchemaGenerator::default());
        let actual: JsonSchema = flattened(&[FlattenSpec {
            field: "f",
            schema: SchemaRef::Static(closed_object),
            keys: KeysRef::Static(no_keys),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_flattening_an_open_object_opens_the_parent() {
        let expected: JsonSchema = open_object(&mut SchemaGenerator::default());
        let actual: JsonSchema = flattened(&[FlattenSpec {
            field: "f",
            schema: SchemaRef::Static(open_object),
            keys: KeysRef::Static(no_keys),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_optional_flatten_requires_none_of_its_keys_and_types_none() {
        let open: JsonSchema = open_object(&mut SchemaGenerator::default());
        let expected: JsonSchema = JsonSchema {
            required: None,
            properties: open
                .properties
                .keys()
                .map(|key: &String| (key.clone(), Schema::Bool(true)))
                .collect(),
            ..open
        };
        let actual: JsonSchema = flattened(&[FlattenSpec {
            field: "f",
            schema: SchemaRef::Static(closed_object),
            keys: KeysRef::Static(no_keys_of_an_option),
        }]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_two_flattened_maps_require_both_value_schemas() {
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            additional_properties: Some(Schema::from(JsonSchema {
                all_of: Some(vec![
                    Schema::from(string_schema(&mut SchemaGenerator::default())),
                    Schema::from(integer_schema(&mut SchemaGenerator::default())),
                ]),
                ..JsonSchema::default()
            })),
            ..JsonSchema::default()
        };
        let actual: JsonSchema = flattened(&[
            FlattenSpec {
                field: "f",
                schema: SchemaRef::Static(string_map),
                keys: KeysRef::Static(no_keys),
            },
            FlattenSpec {
                field: "f",
                schema: SchemaRef::Static(integer_map),
                keys: KeysRef::Static(no_keys),
            },
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_without_deny_unknown_fields_has_no_additional_properties() {
        let spec: ObjectSpec = ObjectSpec {
            name: "T",
            fields: &[],
            flattens: &[],
            denies: false,
        };
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Object.into()),
            ..JsonSchema::default()
        };
        let actual: JsonSchema = object_schema(&mut SchemaGenerator::default(), &spec);
        assert_eq!(expected, actual);
    }

    /// An externally tagged enum's flattened view of the variants `a` and `b`: one closed
    /// single-key object each.
    fn a_or_b(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            one_of: Some(vec![
                Schema::from(closed_object(generator)),
                Schema::from(JsonSchema {
                    type_: Some(JsonType::Object.into()),
                    properties: BTreeMap::from([(
                        "b".to_string(),
                        Schema::from(string_schema(generator)),
                    )]),
                    required: Some(vec!["b".to_string()]),
                    additional_properties: Some(Schema::Bool(false)),
                    ..JsonSchema::default()
                }),
            ]),
            ..JsonSchema::default()
        }
    }

    /// The keys of [`a_or_b`], of which serde takes the first it finds.
    fn first_of_a_or_b(_: &mut KeyWalk) -> FlattenedKeys {
        FlattenedKeys {
            keys: &["a", "b"],
            first_only: true,
            ..FlattenedKeys::NONE
        }
    }

    /// The errors [`object_schema`] reports for `flattens` beside no field, in an object that
    /// `denies` unknown keys or not.
    fn key_order_errors(
        flattens: &'static [FlattenSpec],
        denies: bool,
    ) -> Vec<crate::reverse_code_gen::ReverseCodeGenError> {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let spec: ObjectSpec = ObjectSpec {
            name: "T",
            fields: &[],
            flattens,
            denies,
        };
        let _ = object_schema(&mut generator, &spec);
        std::mem::take(&mut generator.errors)
    }

    const FIRST_OF_A_OR_B: &[FlattenSpec] = &[FlattenSpec {
        field: "f",
        schema: SchemaRef::Static(a_or_b),
        keys: KeysRef::Static(first_of_a_or_b),
    }];

    /// A closed object holding only `key`, of type string, described by `description`.
    fn one_key(key: &str, description: Option<&str>) -> Schema {
        Schema::from(JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: BTreeMap::from([(
                key.to_string(),
                Schema::from(string_schema(&mut SchemaGenerator::default())),
            )]),
            required: Some(vec![key.to_string()]),
            additional_properties: Some(Schema::Bool(false)),
            description: description.map(str::to_string),
            ..JsonSchema::default()
        })
    }

    /// An object requiring `key`, described by `description`.
    fn requiring(key: &str, description: Option<&str>) -> Schema {
        Schema::from(JsonSchema {
            required: Some(vec![key.to_string()]),
            description: description.map(str::to_string),
            ..JsonSchema::default()
        })
    }

    /// The relaxed view of string-typed `keys`, each required alone in `present`.
    fn relaxed(keys: &[&str], present: Vec<Schema>) -> JsonSchema {
        JsonSchema {
            type_: Some(JsonType::Object.into()),
            properties: keys
                .iter()
                .map(|key: &&str| {
                    (
                        key.to_string(),
                        Schema::from(string_schema(&mut SchemaGenerator::default())),
                    )
                })
                .collect(),
            any_of: Some(present),
            ..JsonSchema::default()
        }
    }

    #[test]
    fn any_variant_key_of_one_key_branches_requires_any_key_and_types_each() {
        let expected: JsonSchema = relaxed(
            &["a", "b"],
            vec![requiring("a", Some("A.")), requiring("b", None)],
        );
        let actual: JsonSchema = any_variant_key(JsonSchema {
            one_of: Some(vec![one_key("a", Some("A.")), one_key("b", None)]),
            ..JsonSchema::default()
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_variant_key_of_an_alias_group_requires_each_alias_with_the_variants_description() {
        let expected: JsonSchema = relaxed(
            &["a", "b", "c"],
            vec![
                requiring("a", None),
                requiring("b", Some("B.")),
                requiring("c", Some("B.")),
            ],
        );
        let actual: JsonSchema = any_variant_key(JsonSchema {
            one_of: Some(vec![
                one_key("a", None),
                Schema::from(JsonSchema {
                    one_of: Some(vec![one_key("b", None), one_key("c", None)]),
                    description: Some("B.".to_string()),
                    ..JsonSchema::default()
                }),
            ]),
            ..JsonSchema::default()
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_variant_key_keeps_the_enums_description() {
        let expected: Option<String> = Some("E.".to_string());
        let actual: Option<String> = any_variant_key(JsonSchema {
            one_of: Some(vec![one_key("a", None), one_key("b", None)]),
            description: Some("E.".to_string()),
            ..JsonSchema::default()
        })
        .description;
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_variant_key_of_a_repeated_key_is_unchanged() {
        let strict: JsonSchema = JsonSchema {
            one_of: Some(vec![one_key("a", None), one_key("a", None)]),
            ..JsonSchema::default()
        };
        let expected: JsonSchema = strict.clone();
        let actual: JsonSchema = any_variant_key(strict);
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_variant_key_of_a_ref_branch_is_unchanged() {
        let strict: JsonSchema = JsonSchema {
            one_of: Some(vec![
                one_key("a", None),
                Schema::from(JsonSchema {
                    ref_: Some("#/$defs/B".to_string()),
                    ..JsonSchema::default()
                }),
            ]),
            ..JsonSchema::default()
        };
        let expected: JsonSchema = strict.clone();
        let actual: JsonSchema = any_variant_key(strict);
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_variant_key_of_an_open_branch_is_unchanged() {
        let strict: JsonSchema = JsonSchema {
            one_of: Some(vec![
                one_key("a", None),
                Schema::from(open_object(&mut SchemaGenerator::default())),
            ]),
            ..JsonSchema::default()
        };
        let expected: JsonSchema = strict.clone();
        let actual: JsonSchema = any_variant_key(strict);
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_variant_key_without_one_of_is_unchanged() {
        let strict: JsonSchema = JsonSchema {
            ref_: Some("#/$defs/E".to_string()),
            ..JsonSchema::default()
        };
        let expected: JsonSchema = strict.clone();
        let actual: JsonSchema = any_variant_key(strict);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_ignoring_unknown_keys_requires_any_key_of_a_flattened_enum() {
        let mut generator: SchemaGenerator = SchemaGenerator::default();
        let expected: Option<Vec<Schema>> =
            Some(vec![Schema::from(any_variant_key(a_or_b(&mut generator)))]);
        let actual: Option<Vec<Schema>> = flattened(FIRST_OF_A_OR_B).all_of;
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_denying_unknown_keys_keeps_one_key_of_a_flattened_enum() {
        let spec: ObjectSpec = ObjectSpec {
            name: "T",
            fields: &[],
            flattens: FIRST_OF_A_OR_B,
            denies: true,
        };
        let part: Option<Schema> = object_schema(&mut SchemaGenerator::default(), &spec)
            .all_of
            .and_then(|parts: Vec<Schema>| parts.into_iter().next());
        // One branch per key, each closed to the other by `allow_parent_keys`.
        let expected: (Option<usize>, bool) = (Some(2), false);
        let actual: (Option<usize>, bool) = match &part {
            Some(Schema::Object(part)) => {
                (part.one_of.as_ref().map(Vec::len), part.any_of.is_some())
            }
            _ => (None, false),
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_ignoring_unknown_keys_beside_an_enum_taking_the_first_key_reports_nothing() {
        let expected: Vec<crate::reverse_code_gen::ReverseCodeGenError> = Vec::new();
        let actual: Vec<crate::reverse_code_gen::ReverseCodeGenError> =
            key_order_errors(FIRST_OF_A_OR_B, false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_denying_unknown_keys_beside_an_enum_taking_the_first_key_reports_nothing() {
        let expected: Vec<crate::reverse_code_gen::ReverseCodeGenError> = Vec::new();
        let actual: Vec<crate::reverse_code_gen::ReverseCodeGenError> =
            key_order_errors(FIRST_OF_A_OR_B, true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_schema_denying_unknown_keys_with_a_reader_of_one_key_of_an_enum_reports_that_key() {
        const FLATTENS: &[FlattenSpec] = &[
            FlattenSpec {
                field: "f",
                schema: SchemaRef::Static(a_or_b),
                keys: KeysRef::Static(first_of_a_or_b),
            },
            FlattenSpec {
                field: "f",
                schema: SchemaRef::Static(closed_object),
                keys: KeysRef::Static(no_keys),
            },
        ];
        let expected: Vec<crate::reverse_code_gen::ReverseCodeGenError> = vec![
            crate::reverse_code_gen::ReverseCodeGenError::FlattenKeyOrder {
                parent: "T".to_string(),
                field: "f".to_string(),
                keys: vec!["a".to_string()],
            },
        ];
        let actual: Vec<crate::reverse_code_gen::ReverseCodeGenError> =
            key_order_errors(FLATTENS, true);
        assert_eq!(expected, actual);
    }

    /// A struct `P` flattening [`a_or_b`] as `e`.
    const P_SPEC: ObjectSpec = ObjectSpec {
        name: "P",
        fields: &[],
        flattens: FIRST_OF_A_OR_B_AS_E,
        denies: false,
    };

    const FIRST_OF_A_OR_B_AS_E: &[FlattenSpec] = &[FlattenSpec {
        field: "e",
        schema: SchemaRef::Static(a_or_b),
        keys: KeysRef::Static(first_of_a_or_b),
    }];

    /// The keys of [`P_SPEC`].
    fn p_keys(visiting: &mut KeyWalk) -> FlattenedKeys {
        object_flattened_keys(visiting, "P", &P_SPEC)
    }

    /// A struct `Q` flattening `P` as `p`.
    const Q_SPEC: ObjectSpec = ObjectSpec {
        name: "Q",
        fields: &[],
        flattens: &[FlattenSpec {
            field: "p",
            schema: SchemaRef::Static(a_or_b),
            keys: KeysRef::Static(p_keys),
        }],
        denies: false,
    };

    /// A struct `C` flattening itself as `next`, then [`a_or_b`] as `e`.
    const C_SPEC: ObjectSpec = ObjectSpec {
        name: "C",
        fields: &[],
        flattens: &[
            FlattenSpec {
                field: "next",
                schema: SchemaRef::Static(a_or_b),
                keys: KeysRef::Static(optional_c_keys),
            },
            FlattenSpec {
                field: "e",
                schema: SchemaRef::Static(a_or_b),
                keys: KeysRef::Static(first_of_a_or_b),
            },
        ],
        denies: false,
    };

    /// The keys of [`C_SPEC`].
    fn c_keys(visiting: &mut KeyWalk) -> FlattenedKeys {
        object_flattened_keys(visiting, "C", &C_SPEC)
    }

    /// The keys of an `Option` of [`C_SPEC`].
    fn optional_c_keys(visiting: &mut KeyWalk) -> FlattenedKeys {
        FlattenedKeys {
            optional: true,
            ..c_keys(visiting)
        }
    }

    /// The nested enum `field`, seeing `a` and `b`.
    fn a_and_b_at(field: &str) -> FirstOnlyKeys {
        FirstOnlyKeys {
            field: field.to_string(),
            keys: BTreeSet::from(["a", "b"]),
        }
    }

    #[test]
    fn object_flattened_keys_takes_nothing_and_passes_up_each_nested_enum_by_path() {
        let expected: [FlattenedKeys; 2] = [
            FlattenedKeys {
                nested: vec![a_and_b_at("e")],
                strict: BTreeSet::from(["a", "b"]),
                ..FlattenedKeys::NONE
            },
            FlattenedKeys {
                nested: vec![a_and_b_at("p.e")],
                strict: BTreeSet::from(["a", "b"]),
                ..FlattenedKeys::NONE
            },
        ];
        let actual: [FlattenedKeys; 2] = [
            object_flattened_keys(&mut KeyWalk::default(), "P", &P_SPEC),
            object_flattened_keys(&mut KeyWalk::default(), "Q", &Q_SPEC),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn object_flattened_keys_of_a_struct_flattening_itself_ends_and_restores_visiting() {
        let mut visiting: KeyWalk = KeyWalk {
            path: vec!["outer"],
            ..KeyWalk::default()
        };
        let expected: (FlattenedKeys, Vec<&'static str>) = (
            FlattenedKeys {
                nested: vec![a_and_b_at("e")],
                lenient: true,
                ..FlattenedKeys::NONE
            },
            vec!["outer"],
        );
        let actual: FlattenedKeys = object_flattened_keys(&mut visiting, "C", &C_SPEC);
        assert_eq!(expected, (actual, visiting.path));
    }

    #[test]
    fn object_schema_reports_a_nested_enum_by_path_beside_a_reader_of_its_key() {
        const FLATTENS: &[FlattenSpec] = &[
            FlattenSpec {
                field: "q",
                schema: SchemaRef::Static(a_or_b),
                keys: KeysRef::Static(q_keys),
            },
            FlattenSpec {
                field: "f",
                schema: SchemaRef::Static(closed_object),
                keys: KeysRef::Static(no_keys),
            },
        ];
        fn q_keys(visiting: &mut KeyWalk) -> FlattenedKeys {
            object_flattened_keys(visiting, "Q", &Q_SPEC)
        }
        let expected: Vec<crate::reverse_code_gen::ReverseCodeGenError> = vec![
            crate::reverse_code_gen::ReverseCodeGenError::FlattenKeyOrder {
                parent: "T".to_string(),
                field: "q.p.e".to_string(),
                keys: vec!["a".to_string()],
            },
        ];
        let actual: Vec<crate::reverse_code_gen::ReverseCodeGenError> =
            key_order_errors(FLATTENS, true);
        assert_eq!(expected, actual);
    }

    /// An enum `E` read from a buffered copy: an untagged struct variant `V` and newtype variant
    /// `N` holding `P`, an internally tagged struct variant `W` (tag `a`) holding `P`, and a
    /// newtype variant `R` holding `E` itself.
    const E_VARIANTS: &[VariantKeys] = &[
        VariantKeys {
            variant: "V",
            tag: None,
            reads: VariantReads::Struct(P_SPEC),
        },
        VariantKeys {
            variant: "N",
            tag: None,
            reads: VariantReads::Newtype(KeysRef::Static(p_keys)),
        },
        VariantKeys {
            variant: "W",
            tag: Some("a"),
            reads: VariantReads::Struct(P_SPEC),
        },
        VariantKeys {
            variant: "R",
            tag: None,
            reads: VariantReads::Newtype(KeysRef::Static(e_keys)),
        },
    ];

    /// The keys of the enum of [`E_VARIANTS`].
    fn e_keys(visiting: &mut KeyWalk) -> FlattenedKeys {
        enum_flattened_keys(visiting, "E", E_VARIANTS, &[])
    }

    // `W` never sees its tag `a`, so its enum sees only `b`; `R` ends the walk at `E`.
    #[test]
    fn enum_flattened_keys_passes_up_each_variants_nested_enum_without_the_tag() {
        let mut visiting: KeyWalk = KeyWalk {
            path: vec!["outer"],
            ..KeyWalk::default()
        };
        let expected: (FlattenedKeys, Vec<&'static str>) = (
            FlattenedKeys {
                nested: vec![a_and_b_at("V.e"), a_and_b_at("N.e")],
                ..FlattenedKeys::NONE
            },
            vec!["outer"],
        );
        let actual: FlattenedKeys = e_keys(&mut visiting);
        assert_eq!(expected, (actual, visiting.path));
    }

    #[test]
    fn enum_flattened_keys_asks_each_payload_once() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn counted(_: &mut KeyWalk) -> FlattenedKeys {
            CALLS.fetch_add(1, Ordering::Relaxed);
            FlattenedKeys {
                denies: true,
                ..FlattenedKeys::NONE
            }
        }
        const VARIANTS: &[VariantKeys] = &[VariantKeys {
            variant: "A",
            tag: None,
            reads: VariantReads::Newtype(KeysRef::Static(counted)),
        }];
        let closures: [VariantClosure; 1] = [VariantClosure::Newtype(KeysRef::Static(counted))];
        let keys: FlattenedKeys =
            enum_flattened_keys(&mut KeyWalk::default(), "E", VARIANTS, &closures);
        let expected: (bool, usize) = (true, 1);
        let actual: (bool, usize) = (keys.closed, CALLS.load(Ordering::Relaxed));
        assert_eq!(expected, actual);
    }

    // A newtype payload that is itself the enum: only its nested enums count, never its own
    // first-only keys.
    #[test]
    fn enum_flattened_keys_of_a_newtype_payload_ignores_its_own_first_only_keys() {
        const VARIANTS: &[VariantKeys] = &[VariantKeys {
            variant: "N",
            tag: None,
            reads: VariantReads::Newtype(KeysRef::Static(first_of_a_or_b)),
        }];
        let expected: FlattenedKeys = FlattenedKeys::NONE;
        let actual: FlattenedKeys =
            enum_flattened_keys(&mut KeyWalk::default(), "E", VARIANTS, &[]);
        assert_eq!(expected, actual);
    }

    /// A field with `#[serde(default)]`.
    const DEFAULTED: Positional = Positional {
        stripped_option: false,
        serde_default: true,
    };

    /// An integer field `key`, with no attributes.
    const fn integer_field(key: &'static str) -> FieldSpec<'static> {
        FieldSpec {
            key,
            schema: SchemaRef::Static(integer_schema),
            ..PLAIN
        }
    }

    /// The positional schema of a struct variant `D` of `fields`, against its object schema.
    fn positional(fields: &'static [FieldSpec]) -> JsonSchema {
        let object: ObjectSpec = ObjectSpec {
            name: "E::D",
            fields,
            flattens: &[],
            denies: false,
        };
        let body: JsonSchema = object_schema(&mut SchemaGenerator::default(), &object);
        positional_schema(&object, &body)
    }

    fn integer() -> serde_json::Value {
        serde_json::json!({"type": "integer"})
    }

    #[test]
    fn positional_schema_requires_every_field_in_order_and_no_more() {
        static FIELDS: [FieldSpec; 2] = [integer_field("x"), integer_field("y")];
        let expected: serde_json::Value = serde_json::json!({
            "type": "array",
            "prefixItems": [integer(), integer()],
            "minItems": 2,
            "maxItems": 2
        });
        let actual: serde_json::Value =
            serde_json::to_value(Schema::from(positional(&FIELDS))).expect("value");
        assert_eq!(expected, actual);
    }

    #[test]
    fn positional_schema_of_an_option_field_accepts_null() {
        static FIELDS: [FieldSpec; 1] = [FieldSpec {
            positional: Positional {
                stripped_option: true,
                serde_default: false,
            },
            ..integer_field("y")
        }];
        let expected: serde_json::Value = serde_json::json!([{"type": ["integer", "null"]}]);
        let actual: serde_json::Value = positional(&FIELDS).extensions["prefixItems"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn positional_schema_of_a_field_not_written_option_rejects_null() {
        static FIELDS: [FieldSpec; 1] = [integer_field("y")];
        let expected: serde_json::Value = serde_json::json!([{"type": "integer"}]);
        let actual: serde_json::Value = positional(&FIELDS).extensions["prefixItems"].clone();
        assert_eq!(expected, actual);
    }

    #[test]
    fn positional_schema_may_leave_out_trailing_defaulted_fields() {
        static FIELDS: [FieldSpec; 3] = [
            FieldSpec {
                positional: DEFAULTED,
                ..integer_field("x")
            },
            integer_field("y"),
            FieldSpec {
                positional: DEFAULTED,
                ..integer_field("z")
            },
        ];
        let expected: (Option<u64>, Option<u64>) = (Some(2), Some(3));
        let schema: JsonSchema = positional(&FIELDS);
        let actual: (Option<u64>, Option<u64>) = (schema.min_items, schema.max_items);
        assert_eq!(expected, actual);
    }

    #[test]
    fn positional_schema_of_only_defaulted_fields_accepts_an_empty_array() {
        static FIELDS: [FieldSpec; 1] = [FieldSpec {
            positional: DEFAULTED,
            ..integer_field("x")
        }];
        let expected: (Option<u64>, Option<u64>) = (Some(0), Some(1));
        let schema: JsonSchema = positional(&FIELDS);
        let actual: (Option<u64>, Option<u64>) = (schema.min_items, schema.max_items);
        assert_eq!(expected, actual);
    }

    #[test]
    fn positional_schema_of_no_fields_is_an_empty_array() {
        let expected: serde_json::Value =
            serde_json::json!({"type": "array", "minItems": 0, "maxItems": 0});
        let actual: serde_json::Value =
            serde_json::to_value(Schema::from(positional(&[]))).expect("value");
        assert_eq!(expected, actual);
    }

    /// What `build` returns read as `reader` says, as JSON.
    fn read_as(reader: Reader, build: fn(&SchemaGenerator) -> JsonSchema) -> serde_json::Value {
        let schema: JsonSchema = SchemaGenerator::default()
            .reading(reader, |generator: &mut SchemaGenerator| build(generator));
        serde_json::to_value(Schema::from(schema)).expect("value")
    }

    #[test]
    fn a_unit_read_buffered_is_null_or_an_empty_object() {
        let expected: serde_json::Value =
            serde_json::json!({"type": ["null", "object"], "additionalProperties": false});
        let actual: serde_json::Value = read_as(Reader::Buffered, unit_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_unit_struct_read_buffered_is_null_an_empty_object_or_an_empty_array() {
        let expected: serde_json::Value = serde_json::json!({
            "type": ["array", "null", "object"],
            "additionalProperties": false,
            "maxItems": 0
        });
        let actual: serde_json::Value = read_as(Reader::Buffered, unit_struct_schema);
        assert_eq!(expected, actual);
    }

    #[test]
    fn units_read_strictly_or_as_a_flattened_field_are_null() {
        let expected: [serde_json::Value; 4] =
            std::array::from_fn(|_| serde_json::json!({"type": "null"}));
        let actual: [serde_json::Value; 4] = [
            read_as(Reader::Strict, unit_schema),
            read_as(Reader::FlatMap, unit_schema),
            read_as(Reader::Strict, unit_struct_schema),
            read_as(Reader::FlatMap, unit_struct_schema),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn buffered_newtype_payload_of_another_type_is_unchanged() {
        let expected: JsonSchema = JsonSchema {
            type_: Some(JsonType::Integer.into()),
            ..JsonSchema::default()
        };
        let actual: JsonSchema = buffered_external_payload(
            expected.clone(),
            VariantShape::Newtype {
                schema: SchemaRef::Static(integer_schema),
                flattened: SchemaRef::Static(integer_schema),
                reads_absent: false,
            },
            TargetDialect::Draft202012,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn buffered_struct_payload_is_the_object_or_its_fields_in_order() {
        static FIELDS: [FieldSpec; 1] = [integer_field("x")];
        let object: ObjectSpec = ObjectSpec {
            name: "E::D",
            fields: &FIELDS,
            flattens: &[],
            denies: false,
        };
        let body: JsonSchema = object_schema(&mut SchemaGenerator::default(), &object);
        let expected: JsonSchema = JsonSchema {
            any_of: Some(vec![
                Schema::from(body.clone()),
                Schema::from(positional_schema(&object, &body)),
            ]),
            ..JsonSchema::default()
        };
        let actual: JsonSchema = buffered_external_payload(
            body,
            VariantShape::Struct(object),
            TargetDialect::Draft202012,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn buffered_struct_payload_with_a_flattened_field_is_unchanged() {
        static FIELDS: [FieldSpec; 1] = [integer_field("x")];
        let object: ObjectSpec = ObjectSpec {
            name: "E::D",
            fields: &FIELDS,
            flattens: FIRST_OF_A_OR_B,
            denies: false,
        };
        let body: JsonSchema = object_schema(&mut SchemaGenerator::default(), &object);
        let expected: JsonSchema = body.clone();
        let actual: JsonSchema = buffered_external_payload(
            body,
            VariantShape::Struct(object),
            TargetDialect::Draft202012,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn buffered_struct_payload_on_openapi_3_0_is_the_object_only() {
        static FIELDS: [FieldSpec; 1] = [integer_field("x")];
        let object: ObjectSpec = ObjectSpec {
            name: "E::D",
            fields: &FIELDS,
            flattens: &[],
            denies: false,
        };
        let body: JsonSchema = object_schema(&mut SchemaGenerator::default(), &object);
        let expected: JsonSchema = body.clone();
        let actual: JsonSchema =
            buffered_external_payload(body, VariantShape::Struct(object), TargetDialect::OpenApi30);
        assert_eq!(expected, actual);
    }

    /// The keys `pattern` matches among `a`, `ab` and `b`.
    fn keys_matched_by(pattern: &str) -> Vec<String> {
        let keys: BTreeSet<String> = ["a", "ab", "b"].map(String::from).into();
        keys_matching(pattern, &keys)
            .into_iter()
            .map(String::from)
            .collect()
    }

    /// A quantified word boundary is not ECMA-262, so no validator applies the pattern and it
    /// matches no key.
    #[test]
    fn keys_matching_skips_quantified_word_boundary() {
        let actual: Vec<Vec<String>> = vec![keys_matched_by(r"a\b+"), keys_matched_by(r"\B{2}")];
        let expected: Vec<Vec<String>> = vec![Vec::new(), Vec::new()];
        assert_eq!(expected, actual);
    }

    #[test]
    fn keys_matching_applies_unquantified_word_boundary() {
        let actual: Vec<String> = keys_matched_by(r"a\b");
        let expected: Vec<String> = vec!["a".to_string()];
        assert_eq!(expected, actual);
    }
}
