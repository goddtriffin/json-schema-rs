//! The validation runtime of generated types: the schema documents embedded in generated code,
//! compiled once on first use, validating each generated type against the schemas it was
//! generated from.
//!
//! Generated code holds one [`TypeValidators`] in a `static`: the embedded documents (the root
//! first) and, per generated type, the absolute URIs of the schemas the type must satisfy. On
//! first use it parses the documents, builds one [`Registry`] with every type's URIs as entries,
//! and compiles one [`CompiledSchema`] that shares the nodes the types have in common; then each
//! type validates at its own nodes, with the errors [`CompiledSchema::validate`] gives for that
//! schema.
//!
//! # Trusted deserialization
//!
//! Each value is validated once per entry point (DESIGN.md, *Each value validated once per entry
//! point*). Deserialization that runs right after its value passed validation is *trusted*: the
//! deserialization in [`TypeValidators::deserialize`] (a type's `TryFrom<serde_json::Value>`,
//! after the whole instance is validated) and a union variant's in
//! [`TypeValidators::deserialize_union`] (after the value satisfied the variant's schema). Inside
//! it, a constrained newtype's `Deserialize` skips its check ([`TypeValidators::read_newtype`])
//! and a union takes the first variant its value satisfies: a valid parent guarantees both, since
//! codegen never gives a child type a narrower schema than a valid parent allows at its position.
//! The scope is a thread-local depth, entered and left around those deserializations only, so a
//! plain `serde_json::from_str` of a generated type checks every newtype and union it reads
//! (below a dynamic reference as far as it can tell, see *Dynamic scope*).
//!
//! # Union choices
//!
//! The validation in [`TypeValidators::deserialize`] records which branch each `anyOf` / `oneOf`
//! chose for each object or array it was evaluated on, keyed by the value's address and the
//! union's. The instance is then read from a [`ValueRef`] over it rather than moved, so
//! addresses stay valid: a union's `Deserialize` asks for its value's address
//! (`deserialize_newtype_struct` with a private name, which any other deserializer passes
//! through) and reads the recorded variant directly, without evaluating any variant again. A
//! value with no recorded choice, or any other deserializer, takes the buffered path.
//!
//! The recorded branch is the first one that accepts the value, and its Rust type may not hold it:
//! `{"required": ["a"]}` accepts an array and is a struct. An `anyOf` then reads the next variant
//! whose schema accepts the value and whose type holds it, as the buffered path does. Only a
//! variant that fails at the value itself is passed over ([`ValueRef`] tells): one that fails
//! below it is the error, so no value is read once for each variant of every union around it.
//!
//! # Dynamic scope
//!
//! Below a `$dynamicRef` / `$recursiveRef` a schema's verdict can depend on the resources it was
//! reached through. [`TypeValidators::deserialize`] validates and records in the scope of the type
//! it reads, so every union below reads the branch it chose there. A plain read
//! (`serde_json::from_str`) of a union validates it at the union, and so do the reads of its
//! variants. When the union, or a constrained newtype, refuses the value, it is asked again in each
//! dynamic scope its type can be read in below another type of the same [`TypeValidators`]
//! ([`outer_scope`](super::outer_scope)): a value that one of them accepts may be valid inside the
//! type being read, which only that type's validator knows, so it is read. One that all refuse is
//! an error. Of a type with too many such scopes to ask, only the checks that no scope can change
//! are made. The scopes that types of another [`TypeValidators`] give (a type of one input that
//! holds a type of the module several inputs share) are not known here, so a plain read can refuse
//! a value that `TryFrom` accepts there.
//!
//! The type of a variant can be narrower than what an outer resource makes of its schema. An
//! accepted value that the chosen variant cannot hold is read once more without the recorded
//! choices, as any variant that holds it. That second read tries the next variant after any failure,
//! also one below the value, so each variant of a union reads all the unions below it. They keep
//! what they found, by value: a union given an equal value again fails at once, or reads the variant
//! that held it. Without that, a value no variant holds would be read twice as often per level of
//! two-variant unions. The first read keeps nothing.
//!
//! # In-place loops
//!
//! A union whose variant leads back to the union itself at the same value (`{"anyOf": [{"anyOf":
//! [{"type": "string"}, {"$ref": "#"}]}, {"type": "integer"}]}`) would read that value forever:
//! the variant's schema accepts it, through the validator's in-place loop guard. The reading has
//! the same guard: a union that starts reading a value it is already reading fails that read, so
//! the union outside it goes on to its next variant. The unions being read are a thread-local
//! stack; [`ValueRef`] gives each union its value's address, and a buffered union's variants read
//! its buffer through a [`ValueRef`] too, standing for the value it was given. A union reads the
//! same value only inside the unions reading it, so the check walks back only over those.
//!
//! Only unions on an in-place loop pay for this: codegen marks the unions that reach themselves
//! through their variants' types (`Option` and `Box` looked through), and only those read through
//! [`TypeValidators::deserialize_union_in_place`]. A union reached in place between two marked
//! unions of one loop is on that loop too, so it is marked. An unmarked union outside the loop is
//! never on the stack: the first marked union under it starts the stack, buffering the value
//! when the unmarked union gave it no address.
//!
//! # Changing values
//!
//! With [`TypeValidators::changing`], [`TypeValidators::deserialize`] changes the value by the
//! rules of [`CompiledSchema::validate_mut`] before it validates it, once, at the entry of the type
//! being read. Nothing else changes a value: the `Deserialize` of a union or a constrained newtype
//! only validates.

#[cfg(feature = "codegen")]
use super::compiled::LocatedEntries;
use super::compiled::{CompiledEntries, Keyword, NodeId, Union};
use super::eval::{UnionChoice, UnionChoices, union_address};
use super::mutate::{CoerceTypes, Mutations, RemoveAdditional};
use super::outer_scope::OuterScopes;
use super::value_ref::{
    UNION_TOKEN, UnionValue, ValueRef, forget_misfit, note_misfit, take_misfit, take_unheld,
    take_union_value,
};
use super::{CompileErrors, CompiledSchema, SchemaError, ValidationError};
use crate::error_list::ErrorList;
use crate::json_schema::{
    DialectSettings, JsonSchemaParseError, JsonSchemaParseErrors, JsonSchemaSettings, Registry,
    RegistryBuilder, Schema, Scope,
};
use crate::shown::escaped;
use serde::de::{DeserializeOwned, Error as _, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock};

thread_local! {
    /// How many trusted scopes the current thread is in (see the module docs, *Trusted
    /// deserialization*).
    static TRUSTED: Cell<usize> = const { Cell::new(0) };

    /// The union choices of the instance [`TypeValidators::deserialize`] is reading (see the
    /// module docs, *Union choices*).
    static CHOICES: RefCell<UnionChoices> = RefCell::new(UnionChoices::default());

    /// The unions the current thread is reading, innermost last (see the module docs, *In-place
    /// loops*).
    static READING: RefCell<Vec<Reading>> = const { RefCell::new(Vec::new()) };

    /// What the unions of a second read found, while the current thread is in one (see the module
    /// docs, *Dynamic scope*).
    static FOUND: RefCell<Option<Found>> = const { RefCell::new(None) };
}

/// A union's name: its validators' address and its type's name.
type UnionName = (usize, &'static str);

/// What unions found for the values they read, by value.
type Found = HashMap<Value, Vec<FoundVariant>>;

/// The variant of a union that holds a value.
#[derive(Debug, Clone, Copy)]
enum Holder {
    /// The one at this position.
    Variant(usize),
    /// None does.
    Nothing,
}

/// What a union found for a value.
struct FoundVariant {
    union: UnionName,
    /// The unions that were reading the same value around it, sorted: it cannot read them again, so
    /// what it finds depends on them.
    around: Vec<UnionName>,
    holder: Holder,
}

impl FoundVariant {
    /// What `union` found for `value` inside the unions `around`, when it read it before.
    fn of(union: UnionName, around: &[UnionName], value: &Value) -> Option<Holder> {
        FOUND.with(|cell: &RefCell<Option<Found>>| {
            cell.borrow()
                .as_ref()?
                .get(value)?
                .iter()
                .find(|found: &&FoundVariant| found.union == union && found.around == around)
                .map(|found: &FoundVariant| found.holder)
        })
    }

    /// Keeps this for `value`.
    fn keep(self, value: &Value) {
        FOUND.with(|cell: &RefCell<Option<Found>>| {
            if let Some(found) = cell.borrow_mut().as_mut() {
                if let Some(variants) = found.get_mut(value) {
                    variants.push(self);
                } else {
                    found.insert(value.clone(), vec![self]);
                }
            }
        });
    }
}

/// Runs `read` as a second read, whose unions keep what they find, restoring what an outer one kept
/// after, also when `read` panics.
#[cold]
fn finding<R>(read: impl FnOnce() -> R) -> R {
    /// Puts back what was kept before when dropped.
    struct Restore(Option<Found>);

    impl Drop for Restore {
        fn drop(&mut self) {
            FOUND.with(|cell: &RefCell<Option<Found>>| cell.replace(self.0.take()));
        }
    }

    let _restore: Restore =
        Restore(FOUND.with(|cell: &RefCell<Option<Found>>| cell.replace(Some(Found::new()))));
    read()
}

/// A union being read (see the module docs, *In-place loops*).
#[derive(Debug, Clone, Copy)]
struct Reading {
    union: UnionName,
    /// The value it reads: the address of the first instance of it on the stack.
    value: usize,
    /// The address its variants read: the value given, or the union's buffered copy of it.
    read: usize,
}

impl Reading {
    /// Where a union starting to read the value at `address` stands: the value it reads (the
    /// innermost union's when they read the same one), and whether it is already reading it.
    fn start(union: UnionName, address: usize) -> (usize, bool) {
        READING.with(|cell: &RefCell<Vec<Reading>>| {
            let reading = cell.borrow();
            // Only the innermost union's value can be read again: any other value read inside
            // it lies within that value.
            let value: usize = match reading.last() {
                Some(innermost) if innermost.read == address || innermost.value == address => {
                    innermost.value
                }
                _ => address,
            };
            let again: bool = reading
                .iter()
                .rev()
                .take_while(|outer: &&Reading| outer.value == value)
                .any(|outer: &Reading| outer.union == union);
            (value, again)
        })
    }

    /// The unions reading the value `value`, sorted: what a union finds does not depend on the order
    /// they were entered in.
    fn around(value: usize) -> Vec<UnionName> {
        let mut around: Vec<UnionName> = READING.with(|cell: &RefCell<Vec<Reading>>| {
            cell.borrow()
                .iter()
                .rev()
                .take_while(|outer: &&Reading| outer.value == value)
                .map(|outer: &Reading| outer.union)
                .collect()
        });
        around.sort_unstable();
        around
    }

    /// While `copy` is read in place of the value at `address`: a union being read at that value
    /// is so at its copy too.
    fn standing_in(address: usize, copy: usize) -> Option<Entered> {
        let innermost: Option<Reading> =
            READING.with(|cell: &RefCell<Vec<Reading>>| cell.borrow().last().copied());
        innermost
            .filter(|reading: &Reading| reading.read == address || reading.value == address)
            .map(|reading: Reading| {
                Reading {
                    read: copy,
                    ..reading
                }
                .enter()
            })
    }

    /// Puts this union on the stack.
    fn enter(self) -> Entered {
        READING.with(|cell: &RefCell<Vec<Reading>>| cell.borrow_mut().push(self));
        Entered(())
    }
}

/// A [`Reading`] on the stack, taken off when dropped.
struct Entered(());

impl Drop for Entered {
    fn drop(&mut self) {
        READING.with(|cell: &RefCell<Vec<Reading>>| cell.borrow_mut().pop());
    }
}

/// Runs `read` with `choices` as the thread's union choices, restoring the previous ones after,
/// also when `read` panics.
fn with_choices<R>(choices: UnionChoices, read: impl FnOnce() -> R) -> R {
    /// Puts the previous choices back when dropped.
    struct Restore(Option<UnionChoices>);

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                CHOICES.with(|cell: &RefCell<UnionChoices>| *cell.borrow_mut() = previous);
            }
        }
    }

    let previous: UnionChoices = CHOICES
        .with(|cell: &RefCell<UnionChoices>| std::mem::replace(&mut *cell.borrow_mut(), choices));
    let _restore: Restore = Restore(Some(previous));
    read()
}

/// Whether the current thread deserializes inside a trusted scope.
fn trusted() -> bool {
    TRUSTED.with(Cell::get) > 0
}

/// Whether the schema of `union` accepted the value whose variants gave `error`: `Ok(true)` when
/// it was asked and did, else the error.
fn accept_mismatch(
    union: Option<usize>,
    error: TypeValidationError,
) -> Result<bool, TypeValidationError> {
    match error {
        TypeValidationError::UnionMismatch { .. } if union.is_some() => Ok(true),
        error => Err(error),
    }
}

/// The error text of a value the union `name` accepts and none of its variants holds, with
/// `error`, a variant's.
fn unheld(name: &str, error: Option<&dyn fmt::Display>) -> String {
    let mut text: String =
        format!("no variant of {name} can hold this value, which its schema accepts");
    if let Some(error) = error {
        text.push_str(": ");
        text.push_str(&error.to_string());
    }
    text
}

/// Runs `read` inside a trusted scope: the deserialization of a value that passed validation.
fn read_trusted<R>(read: impl FnOnce() -> R) -> R {
    /// Leaves the scope when dropped, also when `read` panics.
    struct Scope;

    impl Drop for Scope {
        fn drop(&mut self) {
            TRUSTED.with(|depth: &Cell<usize>| depth.set(depth.get() - 1));
        }
    }

    TRUSTED.with(|depth: &Cell<usize>| depth.set(depth.get() + 1));
    let _scope: Scope = Scope;
    read()
}

/// How an embedded document enters the registry of a [`TypeValidators`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedDocumentKind {
    /// A document the caller parsed (the root, other code generation inputs): parsed with these
    /// dialect settings (`None`: the defaults, following its `$schema`) and given to the registry
    /// as a parsed document (the first document is the registry's root).
    Parsed(Option<DialectSettings>),
    /// A document the registry loaded (retrieved or given as a raw document): given to the
    /// registry as a raw document ([`RegistryBuilder::document`]), so the registry parses it as
    /// it did when loading it (following its `$schema`, else the draft of the resource that
    /// references it).
    Loaded,
}

/// A schema document embedded in generated code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedDocument<'a> {
    /// The document's retrieval URI (absolute). The first document's is the registry's base URI.
    pub uri: &'a str,
    /// The document as JSON text.
    pub json: &'a str,
    /// How it enters the registry.
    pub kind: EmbeddedDocumentKind,
}

/// The embedded documents could not be parsed: the problems of one document.
#[derive(Debug)]
pub struct EmbeddedDocumentError {
    /// The document's URI.
    pub uri: String,
    /// Every problem parsing it (invalid JSON is the only problem when the JSON is invalid).
    pub errors: JsonSchemaParseErrors,
}

/// Prints every problem, one per line, each prefixed with the document's URI.
impl fmt::Display for EmbeddedDocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "\"{}\": {error}", self.uri)?;
        }
        Ok(())
    }
}

impl std::error::Error for EmbeddedDocumentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.errors)
    }
}

/// Why the schemas embedded in a [`TypeValidators`] cannot be used. Every problem found at the
/// step that failed is listed.
#[derive(Debug)]
pub enum EmbeddedSchemaError {
    /// Documents are not valid JSON or not valid schemas: one entry per such document, in
    /// document order.
    Documents(ErrorList<EmbeddedDocumentError>),
    /// The registry could not be built or the schemas did not compile.
    Schema(SchemaError),
}

/// Prints every problem, one per line.
impl fmt::Display for EmbeddedSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EmbeddedSchemaError::Documents(errors) => write!(f, "{errors}"),
            EmbeddedSchemaError::Schema(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for EmbeddedSchemaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EmbeddedSchemaError::Documents(errors) => Some(errors),
            EmbeddedSchemaError::Schema(error) => Some(error),
        }
    }
}

impl From<SchemaError> for EmbeddedSchemaError {
    fn from(error: SchemaError) -> Self {
        EmbeddedSchemaError::Schema(error)
    }
}

/// The variants of a generated `anyOf` / `oneOf` union, read by position in its `variants` list
/// (see [`TypeValidators::deserialize_union`]). Generated code implements it with
/// `json_schema_rs::deserialize_union!`.
pub trait UnionVariants: Sized {
    /// The positions (in the union's `variants` list) of branches that are plain nullable unions
    /// (`{"anyOf": [X, {"type": "null"}]}`, or `oneOf` with an `X` that rejects `null`): their
    /// type entry is `X`'s, and they take `null` without validating, so a value is checked
    /// against `X` alone rather than the union around it. Empty unless generated code lists
    /// them after `nullable` in `json_schema_rs::deserialize_union!`.
    const NULLABLE: &'static [usize] = &[];

    /// Deserializes the variant at `position` from `deserializer`.
    ///
    /// # Errors
    ///
    /// When the value is not that variant.
    fn read_variant<'de, D: Deserializer<'de>>(
        position: usize,
        deserializer: D,
    ) -> Result<Self, D::Error>;
}

/// Reads the variant at a position from a value and keeps it (see [`keep_variant`]).
type ReadVariant<'r> = dyn FnMut(usize, &Value) -> Result<(), serde_json::Error> + 'r;

/// Reads variants of `T` into `kept`.
fn keep_variant<T: UnionVariants>(
    kept: &mut Option<T>,
) -> impl FnMut(usize, &Value) -> Result<(), serde_json::Error> {
    |position: usize, value: &Value| {
        *kept = Some(T::read_variant(position, ValueRef(value))?);
        Ok(())
    }
}

/// A value of a union that is read with more than its variants' schemas, by code that every union
/// shares.
enum Held<'h> {
    /// A value of the union of type `union`, whose variants the dynamic scope can choose.
    Scoped { union: usize, value: &'h Value },
    /// A value read in a second read, which stands for the value `same` as in
    /// [`UnionReader::read_buffered`].
    Again {
        value: &'h Value,
        same: Option<usize>,
    },
    /// A copy of the value at `address`, which its recorded variant cannot hold: `error` is that
    /// variant's.
    Misfit {
        address: usize,
        value: Value,
        error: String,
    },
}

/// A generated union being read (see [`TypeValidators::deserialize_union`]), without its Rust
/// type: every union shares this code, and adds to the binary only the reading of its variants.
#[derive(Clone, Copy)]
struct UnionReader<'v, 'a> {
    validators: &'v TypeValidators<'a>,
    name: &'static str,
    kind: UnionMatch,
    union: Option<usize>,
    variants: &'v [usize],
    /// See [`UnionVariants::NULLABLE`].
    nullable: &'static [usize],
    /// Whether the union is on an in-place loop (see the module docs, *In-place loops*).
    in_place: bool,
}

impl UnionReader<'_, '_> {
    /// Reads the union `T`. `IN_PLACE` is [`UnionReader::in_place`], known when compiled.
    fn read<'de, D: Deserializer<'de>, T: UnionVariants, const IN_PLACE: bool>(
        self,
        deserializer: D,
    ) -> Result<T, D::Error> {
        let mut read: Result<T, D::Error> = deserializer.deserialize_newtype_struct(
            UNION_TOKEN,
            UnionVisitor::<T, IN_PLACE> {
                reader: self,
                union_type: std::marker::PhantomData,
            },
        );
        if let Err(error) = &read
            && let Some((address, value)) = take_unheld()
        {
            let held: Held<'_> = Held::Misfit {
                address,
                value,
                error: error.to_string(),
            };
            read = self.read_held(&held).map_err(D::Error::custom);
        }
        read
    }

    /// Reads `held` as the union `T`.
    #[inline(never)]
    fn read_held<T: UnionVariants>(&self, held: &Held<'_>) -> Result<T, String> {
        let mut kept: Option<T> = None;
        let read: Result<(), String> = self.read_value(held, &mut keep_variant(&mut kept));
        read.and_then(|()| kept.ok_or_else(|| unheld(self.name, None)))
    }

    /// Reads `held` with `read`.
    fn read_value(&self, held: &Held<'_>, read: &mut ReadVariant<'_>) -> Result<(), String> {
        match held {
            Held::Scoped { union, value } => self.read_in_scope(*union, value, read),
            Held::Again { value, same } => self.read_again(value, *same, read),
            Held::Misfit {
                address,
                value,
                error,
            } => {
                let same: Option<usize> = self.same_value(*address)?;
                let Some(recorded) = self.recorded(UnionValue::new(*address, value)) else {
                    return Err(error.clone());
                };
                let _entered: Option<Entered> = self.enter(same, *address);
                self.read_next(*address, value, recorded, error, read)
            }
        }
    }

    /// For a union on an in-place loop, the value it reads at `address`, as [`Reading::value`].
    ///
    /// # Errors
    ///
    /// When it is reading that value already: a misfit, so that the union outside it goes on to its
    /// next variant.
    fn same_value(&self, address: usize) -> Result<Option<usize>, String> {
        if !self.in_place {
            return Ok(None);
        }
        let (value, again): (usize, bool) = Reading::start(self.union_name(), address);
        if again {
            note_misfit(address);
            return Err(format!(
                "the {} union reads its own value again: an in-place loop",
                self.name
            ));
        }
        Ok(Some(value))
    }

    /// The union, as [`Reading`] names it.
    fn union_name(&self) -> UnionName {
        (std::ptr::from_ref(self.validators).addr(), self.name)
    }

    /// Puts a union on an in-place loop on the stack while its variants read the value `same` at
    /// `read`.
    fn enter(&self, same: Option<usize>, read: usize) -> Option<Entered> {
        same.map(|value: usize| {
            Reading {
                union: self.union_name(),
                value,
                read,
            }
            .enter()
        })
    }

    /// The position of the variant recorded for the value `given`, and the choice.
    fn recorded(&self, given: UnionValue) -> Option<(usize, UnionChoice)> {
        if !given.container {
            return None;
        }
        self.validators
            .recorded_variant(given.address, self.union?, self.variants, self.nullable)
    }

    /// Reads the first variant besides the recorded one that accepts `value`, a copy of the value
    /// at `address`, where the choice was made, and can hold it (see the module docs, *Union
    /// choices*). `error` is the recorded variant's.
    #[cold]
    fn read_next(
        &self,
        address: usize,
        value: &Value,
        (recorded, choice): (usize, UnionChoice),
        error: &str,
        read: &mut ReadVariant<'_>,
    ) -> Result<(), String> {
        let (schema, types) = self
            .validators
            .compiled()
            .map_err(|error: Arc<EmbeddedSchemaError>| error.to_string())?;
        let mut asked: Vec<bool> = vec![false; self.variants.len()];
        asked[recorded] = true;
        // The recorded branch of a `oneOf` is the only one that accepts the value there.
        if self.kind == UnionMatch::AnyOf {
            let scope: Vec<Scope> =
                CHOICES.with(|cell: &RefCell<UnionChoices>| cell.borrow().scope(choice));
            // Each branch is asked where the union applies it: the way from there to its
            // variant's schema may enter further resources. A variant that is no single branch's
            // is asked itself.
            let union: Option<&Union> = self
                .union
                .and_then(|union: usize| single_union(schema, &types[union]));
            for node in union.into_iter().flat_map(|union: &Union| &union.nodes) {
                let mut choices: UnionChoices = UnionChoices::default();
                if let Some(position) =
                    branch_variant(schema, types, *node, self.variants, self.nullable)
                    && !asked[position]
                    && schema.choose_in(*node, &scope, value, &mut choices)
                {
                    asked[position] = true;
                    if let Some(result) = read_copy(address, value, position, choices, read) {
                        return result;
                    }
                }
            }
            for (position, asked) in asked.iter_mut().enumerate() {
                let mut choices: UnionChoices = UnionChoices::default();
                if !*asked
                    && types[self.variants[position]]
                        .iter()
                        .all(|node: &NodeId| schema.choose_in(*node, &scope, value, &mut choices))
                {
                    *asked = true;
                    if let Some(result) = read_copy(address, value, position, choices, read) {
                        return result;
                    }
                }
            }
        }
        // A union around this one may have a variant that holds the value.
        note_misfit(address);
        Err(unheld(self.name, Some(&error)))
    }

    /// Reads a value without a recorded choice, which stands for the value `same` when a union
    /// around this one may read that value too.
    #[inline(never)]
    fn read_buffered<T: UnionVariants, const IN_PLACE: bool>(
        &self,
        value: &Value,
        same: Option<usize>,
    ) -> Result<T, String> {
        if let Some(held) = self.held(value, same) {
            return self.read_held(&held);
        }
        if !IN_PLACE {
            return self.read_union(value, |position: usize, value: &Value| {
                T::read_variant(position, value)
            });
        }
        let address: usize = std::ptr::from_ref(value).addr();
        let _entered: Option<Entered> = self.enter(Some(same.unwrap_or(address)), address);
        self.read_union(value, |position: usize, value: &Value| {
            T::read_variant(position, ValueRef(value))
        })
    }

    /// How to read a buffered value when its variants' schemas are not all there is to it.
    fn held<'h>(&self, value: &'h Value, same: Option<usize>) -> Option<Held<'h>> {
        if trusted() {
            // A read with choices of its own can be inside a second read.
            let again: bool = FOUND.with(|cell: &RefCell<Option<Found>>| cell.borrow().is_some())
                && CHOICES.with(|cell: &RefCell<UnionChoices>| cell.borrow().is_empty());
            return again.then_some(Held::Again { value, same });
        }
        let (schema, _) = self.validators.compiled().ok()?;
        self.union
            .filter(|_| schema.uses_dynamic_scope)
            .map(|union: usize| Held::Scoped { union, value })
    }

    /// Reads a value in a second read, as the variant found before for an equal one when there is
    /// one (see the module docs, *Dynamic scope*).
    #[cold]
    fn read_again(
        &self,
        value: &Value,
        same: Option<usize>,
        read: &mut ReadVariant<'_>,
    ) -> Result<(), String> {
        let union: UnionName = self.union_name();
        let around: Vec<UnionName> = same.map_or_else(Vec::new, Reading::around);
        let address: usize = std::ptr::from_ref(value).addr();
        let _entered: Option<Entered> =
            self.enter(self.in_place.then(|| same.unwrap_or(address)), address);
        match FoundVariant::of(union, &around, value) {
            Some(Holder::Variant(position)) => {
                return read(position, value).map_err(|error: serde_json::Error| error.to_string());
            }
            Some(Holder::Nothing) => return Err(unheld(self.name, None)),
            None => {}
        }
        let mut tried: Vec<usize> = Vec::new();
        let result: Result<(), String> =
            self.read_union(value, |position: usize, value: &Value| {
                tried.push(position);
                read(position, value)
            });
        // The first variant tried costs no more to find again.
        if result.is_err() || tried.len() > 1 {
            FoundVariant {
                union,
                around,
                holder: match tried.last() {
                    Some(position) if result.is_ok() => Holder::Variant(*position),
                    _ => Holder::Nothing,
                },
            }
            .keep(value);
        }
        result
    }

    /// Reads a value of the union of type `union` that is not known to be valid: validates it at the
    /// union, so that its variants are chosen in its scope and not each in its own, then reads it
    /// trusted. A refused value may still be valid where the union is read (see the module docs,
    /// *Dynamic scope*).
    fn read_in_scope(
        &self,
        union: usize,
        value: &Value,
        read: &mut ReadVariant<'_>,
    ) -> Result<(), String> {
        let (schema, types) = self
            .validators
            .compiled()
            .map_err(|error: Arc<EmbeddedSchemaError>| error.to_string())?;
        let refused = |errors: Vec<ValidationError>| -> String {
            TypeValidationError::Invalid(errors).to_string()
        };
        let (result, own) = schema.validate_recording_at(&types[union], value);
        let (choices, errors): (UnionChoices, Option<Vec<ValidationError>>) = match result {
            Ok(()) => (own, None),
            Err(errors) => match self.validators.choices_in_outer_scopes(union, value) {
                Some(choices) => (choices, Some(errors)),
                None => return Err(refused(errors)),
            },
        };
        let result: Result<(), String> =
            read_accepted(schema, choices, || self.read_accepted_value(value, read));
        result.map_err(|error: String| errors.map_or(error, refused))
    }

    /// Reads a value the union accepts, with the choices made for it in force.
    fn read_accepted_value(&self, value: &Value, read: &mut ReadVariant<'_>) -> Result<(), String> {
        let address: usize = std::ptr::from_ref(value).addr();
        let _entered: Option<Entered> = self.enter(self.in_place.then_some(address), address);
        let Some((position, choice)) = self.recorded(UnionValue::new(address, value)) else {
            return self.read_union(value, read);
        };
        read(position, value).or_else(|error: serde_json::Error| {
            let error: String = error.to_string();
            if take_misfit(address) {
                self.read_next(address, value, (position, choice), &error, read)
            } else {
                Err(error)
            }
        })
    }

    /// Reads a value by asking its variants' schemas (see [`TypeValidators::deserialize_union`]).
    /// Generic over what `read` gives: a variant that reads is returned as it is, never moved
    /// aside.
    fn read_union<R>(
        &self,
        value: &Value,
        mut read: impl FnMut(usize, &Value) -> Result<R, serde_json::Error>,
    ) -> Result<R, String> {
        let mut variants: AcceptingVariants<'_, '_> = AcceptingVariants::new(self, value);
        while let Some(position) = variants.next() {
            match read_trusted(|| read(position, value)) {
                Ok(variant) => return Ok(variant),
                Err(error) => variants.failed(error),
            }
        }
        Err(variants.error())
    }
}

/// The variants of a union to read a value as, in order, each at most once: a variant that failed
/// fails again, after reading all of the value again.
struct AcceptingVariants<'r, 'a> {
    reader: &'r UnionReader<'r, 'a>,
    value: &'r Value,
    turn: Turn,
    /// Whether the value is known to satisfy the union: it did where it was validated, or did here.
    accepted: bool,
    /// Whether the schema of a variant accepted the value.
    matched: bool,
    /// The variants whose schemas refused the value, when it was accepted in a scope not known
    /// here.
    refused: Vec<usize>,
    /// The error of the first variant that failed.
    unread: Option<serde_json::Error>,
    /// Why the value is not the union's.
    not_accepted: Option<TypeValidationError>,
}

/// Where [`AcceptingVariants`] is.
enum Turn {
    /// Nothing was asked.
    Start,
    /// Asking the variant at a position.
    Variant(usize),
    /// Asking whether the variants that refused the value accept it in an outer scope. `never` are
    /// those that do not.
    Outside {
        refused: std::vec::IntoIter<usize>,
        never: Vec<usize>,
    },
    /// The one variant of a `oneOf` the value conforms to is left to read.
    One(Option<usize>),
    /// These are left to read.
    Rest(std::vec::IntoIter<usize>),
}

impl<'r, 'a> AcceptingVariants<'r, 'a> {
    fn new(reader: &'r UnionReader<'r, 'a>, value: &'r Value) -> Self {
        AcceptingVariants {
            reader,
            value,
            turn: Turn::Start,
            accepted: trusted(),
            matched: false,
            refused: Vec::new(),
            unread: None,
            not_accepted: None,
        }
    }

    /// The position of the next variant to read.
    #[inline(never)]
    fn next(&mut self) -> Option<usize> {
        self.advance().unwrap_or_else(|error: TypeValidationError| {
            self.not_accepted = Some(error);
            None
        })
    }

    /// The variant given last failed with `error`.
    #[cold]
    fn failed(&mut self, error: serde_json::Error) {
        forget_misfit();
        self.unread.get_or_insert(error);
    }

    /// Why no variant was read.
    #[cold]
    fn error(self) -> String {
        match self.not_accepted {
            Some(error) => error.to_string(),
            None => unheld(
                self.reader.name,
                self.unread.as_ref().map(|error| error as _),
            ),
        }
    }

    fn advance(&mut self) -> Result<Option<usize>, TypeValidationError> {
        let UnionReader {
            validators,
            union,
            variants,
            nullable,
            ..
        } = *self.reader;
        let (schema, types) = validators.compiled()?;
        // Of a union that answers itself, a value is any that satisfies the union, and the last
        // variant reads those no other takes.
        let answers_itself: bool = union.is_some() && union == variants.last().copied();
        loop {
            match &mut self.turn {
                Turn::Start => self.turn = self.start(schema, types, answers_itself)?,
                Turn::Variant(at) if *at == variants.len() => {
                    self.turn = Turn::Outside {
                        refused: std::mem::take(&mut self.refused).into_iter(),
                        never: Vec::new(),
                    };
                }
                Turn::Variant(at) => {
                    let position: usize = *at;
                    *at += 1;
                    if answers_itself && position + 1 == variants.len()
                        || TypeValidators::variant_matches(
                            schema, types, variants, nullable, position, self.value,
                        )
                    {
                        self.matched = true;
                        return Ok(Some(position));
                    }
                    if self.accepted && schema.uses_dynamic_scope {
                        self.refused.push(position);
                    }
                }
                Turn::Outside { refused, never } => {
                    let Some(position) = refused.next() else {
                        let never: Vec<usize> = std::mem::take(never);
                        self.turn = Turn::Rest(self.rest(schema, never)?.into_iter());
                        continue;
                    };
                    // It may hold the value where it was accepted.
                    if validators
                        .choices_in_outer_scopes(variants[position], self.value)
                        .is_some()
                    {
                        return Ok(Some(position));
                    }
                    never.push(position);
                }
                Turn::One(position) => return Ok(position.take()),
                Turn::Rest(positions) => return Ok(positions.next()),
            }
        }
    }

    /// Validates a value not known to satisfy the union where its variants cannot tell in turn.
    fn start(
        &mut self,
        schema: &CompiledSchema,
        types: &[Box<[NodeId]>],
        answers_itself: bool,
    ) -> Result<Turn, TypeValidationError> {
        if self.accepted {
            return Ok(Turn::Variant(0));
        }
        if answers_itself && let Some(union) = self.reader.union {
            schema
                .validate_at(&types[union], self.value)
                .map_err(TypeValidationError::Invalid)?;
            self.accepted = true;
        } else if self.reader.kind == UnionMatch::OneOf {
            // Which variant is the one is only known once every variant is evaluated.
            match self.candidate() {
                Ok(candidate) => return Ok(Turn::One(Some(candidate))),
                Err(error) => self.accepted = accept_mismatch(self.reader.union, error)?,
            }
        }
        Ok(Turn::Variant(0))
    }

    /// What is left to read once every variant was asked; `never` are those that accept the value
    /// nowhere.
    #[cold]
    fn rest(
        &mut self,
        schema: &CompiledSchema,
        never: Vec<usize>,
    ) -> Result<Vec<usize>, TypeValidationError> {
        if self.matched {
            return Ok(Vec::new());
        }
        let elsewhere: bool = self.accepted && schema.uses_dynamic_scope;
        if !self.accepted {
            // Explain why as the union's schema does.
            let error: TypeValidationError =
                self.candidate()
                    .err()
                    .unwrap_or(TypeValidationError::UnionMismatch {
                        kind: self.reader.kind,
                        matched: 0,
                    });
            accept_mismatch(self.reader.union, error)?;
        }
        Ok(if elsewhere {
            never
        } else {
            (0..self.reader.variants.len()).collect()
        })
    }

    /// See [`TypeValidators::union_candidate`].
    fn candidate(&self) -> Result<usize, TypeValidationError> {
        self.reader.validators.union_candidate(
            self.reader.kind,
            self.reader.union,
            self.reader.variants,
            self.reader.nullable,
            self.value,
        )
    }
}

/// Reads the variant at `position` from `value`, a copy of the value at `address`, with the
/// `choices` made as its schema accepted it: `None` when it cannot hold the value.
fn read_copy(
    address: usize,
    value: &Value,
    position: usize,
    mut choices: UnionChoices,
    read: &mut ReadVariant<'_>,
) -> Option<Result<(), String>> {
    choices.finish();
    let copy: usize = std::ptr::from_ref(value).addr();
    let _entered: Option<Entered> = Reading::standing_in(address, copy);
    let result: Result<(), serde_json::Error> = with_choices(choices, || read(position, value));
    (result.is_ok() || !take_misfit(copy))
        .then(|| result.map_err(|error: serde_json::Error| error.to_string()))
}

/// Reads a union through [`UnionReader::read`]: the recorded variant when the deserializer gave
/// the value's address and a choice was recorded for it, else the buffered path.
struct UnionVisitor<'v, 'a, T, const IN_PLACE: bool> {
    reader: UnionReader<'v, 'a>,
    union_type: std::marker::PhantomData<T>,
}

impl<'de, T: UnionVariants, const IN_PLACE: bool> Visitor<'de>
    for UnionVisitor<'_, '_, T, IN_PLACE>
{
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a {} variant", self.reader.name)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        let given: Option<UnionValue> = take_union_value();
        let mut same: Option<usize> = None;
        if let Some(given) = given {
            if IN_PLACE {
                same = self
                    .reader
                    .same_value(given.address)
                    .map_err(D::Error::custom)?;
            }
            if let Some((position, _)) = self.reader.recorded(given) {
                let _entered: Option<Entered> = self.reader.enter(same, given.address);
                return T::read_variant(position, deserializer);
            }
        }
        let value: Value = Value::deserialize(deserializer)?;
        self.reader
            .read_buffered::<T, IN_PLACE>(&value, same)
            .map_err(D::Error::custom)
    }
}

/// Leaves no misfit noted when dropped, after a read that may have failed.
struct ForgetMisfit;

impl Drop for ForgetMisfit {
    fn drop(&mut self) {
        forget_misfit();
    }
}

/// Reads `instance` with the union choices in force.
// Not inlined: it is called in several places. The error is already the caller's, so that the value,
// often a large struct, is not moved into another `Result`.
#[inline(never)]
fn read_instance<T: DeserializeOwned>(instance: &Value) -> Result<T, TypeValidationError> {
    Ok(T::deserialize(ValueRef(instance))?)
}

/// Runs `read` on a value that `schema` accepted, with the union `choices` made for it.
///
/// Where the dynamic scope chose, the type of the variant it chose may not hold the value, as
/// codegen saw another target. Such a value is read a second time without the choices, as any
/// variant that holds it.
fn read_accepted<T, E>(
    schema: &CompiledSchema,
    choices: UnionChoices,
    mut read: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let chosen: bool = schema.uses_dynamic_scope && !choices.is_empty();
    let mut result: Result<T, E> = with_choices(choices, || read_trusted(&mut read));
    if result.is_err() {
        forget_misfit();
        if chosen {
            let again: Result<T, E> = with_choices(UnionChoices::default(), || {
                finding(|| read_trusted(&mut read))
            });
            forget_misfit();
            if again.is_ok() {
                result = again;
            }
        }
    }
    result
}

/// The one `anyOf` / `oneOf` of a union's `entries`.
fn single_union<'s>(schema: &'s CompiledSchema, entries: &[NodeId]) -> Option<&'s Union> {
    let mut unions = entries.iter().flat_map(|node: &NodeId| {
        schema
            .node(*node)
            .keywords
            .iter()
            .filter_map(|keyword| match keyword {
                Keyword::AnyOf(union) | Keyword::OneOf(union) => Some(&**union),
                _ => None,
            })
    });
    let union: &Union = unions.next()?;
    unions.next().is_none().then_some(union)
}

/// The position in `variants` of the variant that a union's branch `node` is: see
/// [`TypeValidators::recorded_variant`].
fn branch_variant(
    schema: &CompiledSchema,
    types: &[Box<[NodeId]>],
    mut node: NodeId,
    variants: &[usize],
    nullable: &[usize],
) -> Option<usize> {
    let holds = |node: NodeId| {
        variants
            .iter()
            .filter(|v| types[**v].contains(&node))
            .count()
    };
    // A `$ref` branch is its target's variant. A chain of `$ref`s visits each node at most
    // once unless it loops, so the node count bounds it.
    for _ in 0..schema.nodes.len() {
        match &*schema.node(node).keywords {
            [Keyword::Ref { target, .. }] if holds(node) == 0 => node = *target,
            _ => break,
        }
    }
    let mut positions = variants
        .iter()
        .enumerate()
        .filter(|(_, variant)| types[**variant].contains(&node))
        .map(|(position, _)| position);
    if let Some(position) = positions.next() {
        return positions.next().is_none().then_some(position);
    }
    // A plain nullable branch: its variant's entry is the branch's non-null branch.
    let inner: &Union = match &*schema.node(node).keywords {
        [Keyword::AnyOf(inner) | Keyword::OneOf(inner)] => inner,
        _ => return None,
    };
    let holds_branch = |variant: usize| {
        inner.nodes.iter().any(|&branch| {
            let mut branch: NodeId = branch;
            for _ in 0..schema.nodes.len() {
                if types[variant].contains(&branch) {
                    return true;
                }
                match &*schema.node(branch).keywords {
                    [Keyword::Ref { target, .. }] => branch = *target,
                    _ => return false,
                }
            }
            false
        })
    };
    let mut positions = nullable
        .iter()
        .copied()
        .filter(|position| variants.get(*position).is_some_and(|v| holds_branch(*v)));
    let position: usize = positions.next()?;
    positions.next().is_none().then_some(position)
}

/// Which variants of a union must match (see [`TypeValidators::deserialize_union`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnionMatch {
    /// `anyOf`: at least one.
    AnyOf,
    /// `oneOf`: exactly one.
    OneOf,
}

impl fmt::Display for UnionMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnionMatch::AnyOf => write!(f, "anyOf"),
            UnionMatch::OneOf => write!(f, "oneOf"),
        }
    }
}

/// Why a generated type rejected a value (its `validate`, `TryFrom` or `Deserialize`).
#[derive(Debug)]
pub enum TypeValidationError {
    /// The instance does not conform to the type's schemas: every error, as
    /// [`CompiledSchema::validate`] gives them.
    Invalid(Vec<ValidationError>),
    /// Serializing the value or deserializing the instance failed.
    Json(serde_json::Error),
    /// The embedded schemas cannot be used (generated code is checked when it is generated, so
    /// this means the embedded documents were changed).
    Schema(Arc<EmbeddedSchemaError>),
    /// A union's variants did not match as its keyword requires, and no union schema was given
    /// to explain it (see [`TypeValidators::deserialize_union`]).
    UnionMismatch {
        /// The union's keyword.
        kind: UnionMatch,
        /// How many variants matched: none, or (for `oneOf`) 2 when two or more did.
        matched: usize,
    },
    /// A constrained newtype was given a float that is not a JSON number (`NaN` or an
    /// infinity).
    NonFinite(f64),
}

/// Prints every problem, one per line. A location is a JSON Pointer within the value the type
/// read (the whole document for `TryFrom<serde_json::Value>`); a problem with the value itself
/// has none.
impl fmt::Display for TypeValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypeValidationError::Invalid(errors) => {
                for (index, error) in errors.iter().enumerate() {
                    if index > 0 {
                        writeln!(f)?;
                    }
                    let (location, kind) = error.peek();
                    if location.is_empty() {
                        write!(f, "{kind}")?;
                    } else {
                        write!(f, "{}: {kind}", escaped(location.as_str()))?;
                    }
                }
                Ok(())
            }
            TypeValidationError::Json(error) => write!(f, "{error}"),
            TypeValidationError::Schema(error) => write!(f, "{error}"),
            TypeValidationError::UnionMismatch { kind, matched: 0 } => {
                write!(f, "no variant of the {kind} union matched")
            }
            TypeValidationError::UnionMismatch { kind, .. } => {
                write!(f, "more than one variant of the {kind} union matched")
            }
            TypeValidationError::NonFinite(value) => write!(f, "{value} is not a JSON number"),
        }
    }
}

impl std::error::Error for TypeValidationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TypeValidationError::Json(error) => Some(error),
            TypeValidationError::Schema(error) => Some(&**error),
            TypeValidationError::Invalid(_)
            | TypeValidationError::UnionMismatch { .. }
            | TypeValidationError::NonFinite(_) => None,
        }
    }
}

impl From<serde_json::Error> for TypeValidationError {
    fn from(error: serde_json::Error) -> Self {
        TypeValidationError::Json(error)
    }
}

impl From<Arc<EmbeddedSchemaError>> for TypeValidationError {
    fn from(error: Arc<EmbeddedSchemaError>) -> Self {
        TypeValidationError::Schema(error)
    }
}

/// A value a generated constrained newtype wraps (see
/// [`TypeValidators::validate_newtype`]): a string, boolean, integer or float, seen by
/// validation as the JSON value it serializes to.
pub trait NewtypeValue: Sized + sealed::Sealed {
    /// The JSON instance validation sees.
    ///
    /// # Errors
    ///
    /// [`TypeValidationError::NonFinite`] for a float that is not a JSON number.
    fn into_instance(self) -> Result<Value, TypeValidationError>;

    /// The value back from the instance [`NewtypeValue::into_instance`] gave.
    ///
    /// # Errors
    ///
    /// [`TypeValidationError::Json`] when `instance` is not of this type.
    fn from_instance(instance: Value) -> Result<Self, TypeValidationError>;
}

mod sealed {
    pub trait Sealed {}
}

impl sealed::Sealed for String {}

impl NewtypeValue for String {
    fn into_instance(self) -> Result<Value, TypeValidationError> {
        Ok(Value::String(self))
    }

    fn from_instance(instance: Value) -> Result<Self, TypeValidationError> {
        match instance {
            Value::String(value) => Ok(value),
            other => Ok(serde_json::from_value(other)?),
        }
    }
}

/// [`NewtypeValue`] for types that convert into a [`Value`] without loss.
macro_rules! newtype_value {
    ($($ty:ty),*) => {$(
        impl sealed::Sealed for $ty {}

        impl NewtypeValue for $ty {
            fn into_instance(self) -> Result<Value, TypeValidationError> {
                Ok(Value::from(self))
            }

            fn from_instance(instance: Value) -> Result<Self, TypeValidationError> {
                Ok(serde_json::from_value(instance)?)
            }
        }
    )*};
}

newtype_value!(bool, u8, u16, u32, u64, i8, i16, i32, i64);

/// [`NewtypeValue`] for floats: a non-finite value is not a JSON number.
macro_rules! newtype_float {
    ($($ty:ty),*) => {$(
        impl sealed::Sealed for $ty {}

        impl NewtypeValue for $ty {
            fn into_instance(self) -> Result<Value, TypeValidationError> {
                serde_json::Number::from_f64(f64::from(self))
                    .map(Value::Number)
                    .ok_or(TypeValidationError::NonFinite(f64::from(self)))
            }

            fn from_instance(instance: Value) -> Result<Self, TypeValidationError> {
                Ok(serde_json::from_value(instance)?)
            }
        }
    )*};
}

newtype_float!(f64);

/// The compiled schemas of every type, or why they cannot be used.
type Compiled = Result<CompiledEntries, Arc<EmbeddedSchemaError>>;

/// The validators of the types generated from one set of schema documents, compiled once on
/// first use. Built in a `static` by generated code:
///
/// ```
/// use json_schema_rs::{EmbeddedDocument, EmbeddedDocumentKind, TypeValidators};
/// use serde_json::json;
///
/// static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
///     None,
///     &[EmbeddedDocument {
///         uri: "json-schema:///",
///         json: r#"{"$defs":{"Name":{"type":"string","minLength":1}}}"#,
///         kind: EmbeddedDocumentKind::Parsed(None),
///     }],
///     &[&["json-schema:///#/$defs/Name"]],
/// );
///
/// assert!(VALIDATORS.is_valid(0, &json!("Ada")));
/// assert!(!VALIDATORS.is_valid(0, &json!("")));
/// ```
pub struct TypeValidators<'a> {
    settings: Option<DialectSettings>,
    documents: &'a [EmbeddedDocument<'a>],
    types: &'a [&'a [&'a str]],
    mutations: Mutations,
    compiled: OnceLock<Compiled>,
    /// The scopes a plain read can find the types in, once one of them refuses a value.
    outer_scopes: OnceLock<OuterScopes>,
}

impl fmt::Debug for TypeValidators<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TypeValidators")
            .field("settings", &self.settings)
            .field("documents", &self.documents)
            .field("types", &self.types)
            .field("mutations", &self.mutations)
            .field("compiled", &self.compiled.get().map(Result::is_ok))
            .finish()
    }
}

impl<'a> TypeValidators<'a> {
    /// The validators of `types` over `documents`. `settings`: the dialect settings the registry
    /// parses loaded documents with (`None`: the defaults). `documents[0]` is the root (its `uri`
    /// is the registry's base URI); `types[i]` holds the absolute URIs of the schemas type `i`
    /// must satisfy, all of them. Nothing is parsed or compiled until first use.
    #[must_use]
    pub const fn new(
        settings: Option<DialectSettings>,
        documents: &'a [EmbeddedDocument<'a>],
        types: &'a [&'a [&'a str]],
    ) -> Self {
        TypeValidators {
            settings,
            documents,
            types,
            mutations: Mutations {
                coerce_types: None,
                remove_additional: None,
                apply_defaults: false,
            },
            compiled: OnceLock::new(),
            outer_scopes: OnceLock::new(),
        }
    }

    /// These validators, whose [`deserialize`](Self::deserialize) changes a value before it
    /// validates it, by the rules of [`CompiledSchema::validate_mut`] with the same settings of
    /// [`CompiledSchemaBuilder`](crate::CompiledSchemaBuilder).
    ///
    /// So a generated type changes a value in its `TryFrom<serde_json::Value>` and in
    /// [`Validated`](crate::Validated), once, by the whole schema of that type. Every other
    /// method takes the value as it is, and so does every generated `Deserialize`.
    ///
    /// ```
    /// use json_schema_rs::{CoerceTypes, EmbeddedDocument, EmbeddedDocumentKind, TypeValidators};
    /// use serde_json::json;
    ///
    /// static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    ///     None,
    ///     &[EmbeddedDocument {
    ///         uri: "json-schema:///",
    ///         json: r#"{"type":"integer","minimum":1}"#,
    ///         kind: EmbeddedDocumentKind::Parsed(None),
    ///     }],
    ///     &[&["json-schema:///#"]],
    /// )
    /// .changing(Some(CoerceTypes::Scalars), None, false);
    ///
    /// assert_eq!(VALIDATORS.deserialize::<u8>(0, json!("7")).ok(), Some(7));
    /// assert!(VALIDATORS.deserialize::<u8>(0, json!("0")).is_err());
    /// assert!(!VALIDATORS.is_valid(0, &json!("7")));
    /// ```
    #[must_use]
    pub const fn changing(
        mut self,
        coerce_types: Option<CoerceTypes>,
        remove_additional: Option<RemoveAdditional>,
        apply_defaults: bool,
    ) -> Self {
        self.mutations = Mutations {
            coerce_types,
            remove_additional,
            apply_defaults,
        };
        self
    }

    /// Parses and compiles the embedded schemas (otherwise the first validation does).
    ///
    /// # Errors
    ///
    /// Returns why the schemas cannot be used, listing every problem: documents that are not
    /// valid JSON or not valid schemas, else a registry that could not be built (a URI that does
    /// not resolve, ...), else schemas that did not compile (an invalid `pattern`, ...).
    pub fn check(&self) -> Result<(), Arc<EmbeddedSchemaError>> {
        self.compiled().map(|_| ())
    }

    /// Whether `instance` conforms to type `index`. `false` when the embedded schemas cannot be
    /// used.
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    #[must_use]
    pub fn is_valid(&self, index: usize, instance: &Value) -> bool {
        self.compiled()
            .is_ok_and(|(schema, types)| schema.is_valid_at(&types[index], instance))
    }

    /// Validates `instance` as type `index`.
    ///
    /// # Errors
    ///
    /// [`TypeValidationError::Invalid`] with every error when `instance` does not conform;
    /// [`TypeValidationError::Schema`] when the embedded schemas cannot be used.
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    pub fn validate(&self, index: usize, instance: &Value) -> Result<(), TypeValidationError> {
        let (schema, types) = self.compiled()?;
        schema
            .validate_at(&types[index], instance)
            .map_err(TypeValidationError::Invalid)
    }

    /// Serializes `value` with `serde_json` and validates the result as type `index`.
    ///
    /// # Errors
    ///
    /// [`TypeValidationError::Json`] when serializing fails; otherwise see
    /// [`TypeValidators::validate`].
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    pub fn validate_serialized<T: Serialize + ?Sized>(
        &self,
        index: usize,
        value: &T,
    ) -> Result<(), TypeValidationError> {
        let instance: Value = serde_json::to_value(value)?;
        self.validate(index, &instance)
    }

    /// Changes `instance` when these validators are [`changing`](Self::changing) values, validates
    /// it as type `index`, then deserializes it trusted: the newtypes and unions it holds are not
    /// checked again (see the module docs, *Trusted deserialization*).
    ///
    /// # Errors
    ///
    /// See [`TypeValidators::validate`]; [`TypeValidationError::Json`] when deserializing fails.
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    pub fn deserialize<T: DeserializeOwned>(
        &self,
        index: usize,
        mut instance: Value,
    ) -> Result<T, TypeValidationError> {
        let (schema, types) = self.compiled()?;
        if self.mutations.any() {
            schema.mutate_at(&types[index], &mut instance);
        }
        if !schema.has_unions {
            self.validate(index, &instance)?;
            return Ok(read_trusted(|| serde_json::from_value(instance))?);
        }
        let (result, choices) = schema.validate_recording_at(&types[index], &instance);
        result.map_err(TypeValidationError::Invalid)?;
        if choices.is_empty() {
            return Ok(read_trusted(|| serde_json::from_value(instance))?);
        }
        if schema.uses_dynamic_scope {
            return read_accepted(schema, choices, || read_instance::<T>(&instance));
        }
        let _misfit: ForgetMisfit = ForgetMisfit;
        with_choices(choices, || read_trusted(|| read_instance::<T>(&instance)))
    }

    /// For a generated constrained newtype: validates `value` as type `index` and gives it back
    /// when it conforms. The value is moved into the instance and out again, never copied.
    ///
    /// ```
    /// use json_schema_rs::{EmbeddedDocument, EmbeddedDocumentKind, TypeValidators};
    ///
    /// static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    ///     None,
    ///     &[EmbeddedDocument {
    ///         uri: "json-schema:///",
    ///         json: r#"{"type":"integer","multipleOf":5}"#,
    ///         kind: EmbeddedDocumentKind::Parsed(None),
    ///     }],
    ///     &[&["json-schema:///#"]],
    /// );
    ///
    /// assert_eq!(VALIDATORS.validate_newtype(0, 10_u8).ok(), Some(10));
    /// assert!(VALIDATORS.validate_newtype(0, 12_u8).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// See [`TypeValidators::validate`]; [`TypeValidationError::NonFinite`] for a float that is
    /// not a JSON number.
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    pub fn validate_newtype<T: NewtypeValue>(
        &self,
        index: usize,
        value: T,
    ) -> Result<T, TypeValidationError> {
        let instance: Value = value.into_instance()?;
        self.validate(index, &instance)?;
        T::from_instance(instance)
    }

    /// For a generated constrained newtype over a type parsed from a string (`uuid::Uuid`, the
    /// `chrono` and `std::net` types of a `format`): validates the string `value` serializes to.
    ///
    /// # Errors
    ///
    /// [`TypeValidationError::Json`] when `value` does not serialize; otherwise see
    /// [`TypeValidators::validate`].
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    pub fn validate_parsed<T: Serialize>(
        &self,
        index: usize,
        value: &T,
    ) -> Result<(), TypeValidationError> {
        let instance: Value = serde_json::to_value(value)?;
        self.validate(index, &instance)
    }

    /// For a generated constrained newtype's `Deserialize`: `value` when the deserialization is
    /// trusted (see the module docs, *Trusted deserialization*), else
    /// [`TypeValidators::validate_newtype`].
    ///
    /// # Errors
    ///
    /// See [`TypeValidators::validate_newtype`]. Never when trusted, nor when an outer schema
    /// resource can redirect a dynamic reference so that `value` conforms (see the module docs,
    /// *Dynamic scope*).
    ///
    /// # Panics
    ///
    /// When `index` is not a type of these validators.
    pub fn read_newtype<T: NewtypeValue>(
        &self,
        index: usize,
        value: T,
    ) -> Result<T, TypeValidationError> {
        if trusted() {
            return Ok(value);
        }
        let instance: Value = value.into_instance()?;
        match self.validate(index, &instance) {
            Err(TypeValidationError::Invalid(_))
                if self.choices_in_outer_scopes(index, &instance).is_some() => {}
            result => result?,
        }
        T::from_instance(instance)
    }

    /// The `Deserialize` of a generated `anyOf` / `oneOf` union: reads the variant the
    /// validation that accepted the value recorded for it, when there is one (see the module
    /// docs, *Union choices*). Otherwise reads the value once (buffered as a [`Value`]) and
    /// returns the first variant, in order, whose schema the value satisfies (for `oneOf`, the
    /// one) and that [`UnionVariants::read_variant`] deserializes; the variant at `position` in
    /// `variants` (type indexes) is read with that `position`. Each variant is read trusted,
    /// since its schema just accepted the value; a union read trusted takes the first variant
    /// that matches without checking that no other does (see the module docs, *Trusted
    /// deserialization*). An `anyOf` evaluates its variants in order and stops at the first that
    /// matches and reads.
    ///
    /// An `anyOf` whose last variant is `union` itself *answers itself*: the last variant reads
    /// every value of the union that the others do not take. Such a union validates the value as
    /// type `union` once, unless it is trusted, and never asks the last variant's schema again.
    ///
    /// A value the union accepts is always read. On a loop of unions, the variants, each asked
    /// alone, can disagree with the union (a `oneOf` counts a branch differently when evaluation
    /// starts inside it): when the union's schema accepts the value, or the value is trusted, the
    /// first variant that matches and reads is taken, else the first that reads.
    ///
    /// # Errors
    ///
    /// A `D::Error` made with [`de::Error::custom`](serde::de::Error::custom) from:
    /// - when the variants do not match as the keyword requires (none, or for `oneOf` more than
    ///   one) and type `union` (the union's own schema) rejects the value, its errors, or
    ///   [`TypeValidationError::UnionMismatch`] when `union` is `None`. Not when an outer schema
    ///   resource can redirect a dynamic reference so that `union` accepts the value (see the
    ///   module docs, *Dynamic scope*);
    /// - [`TypeValidationError::Schema`] when the embedded schemas cannot be used;
    /// - `no variant of <name> can hold this value, which its schema accepts: <error>` when no
    ///   variant deserializes, with the error of the first one whose schema matches. A variant
    ///   whose schema has `properties` but no `type` is a struct, so it cannot hold the string
    ///   that schema accepts.
    ///
    /// The errors of `deserializer`, and of reading a recorded variant, are returned as they
    /// are.
    ///
    /// # Panics
    ///
    /// When `union` or an entry of `variants` is not a type of these validators.
    pub fn deserialize_union<'de, D: Deserializer<'de>, T: UnionVariants>(
        &self,
        deserializer: D,
        name: &'static str,
        kind: UnionMatch,
        union: Option<usize>,
        variants: &[usize],
    ) -> Result<T, D::Error> {
        let reader: UnionReader<'_, '_> = UnionReader {
            validators: self,
            name,
            kind,
            union,
            variants,
            nullable: T::NULLABLE,
            in_place: false,
        };
        reader.read::<D, T, false>(deserializer)
    }

    /// [`TypeValidators::deserialize_union`] for a union on an in-place loop (codegen marks
    /// them): also fails, with a `D::Error`, a read of a value the union is already reading, so
    /// the union outside it tries its next variant (see the module docs, *In-place loops*).
    ///
    /// # Errors
    ///
    /// See [`TypeValidators::deserialize_union`].
    ///
    /// # Panics
    ///
    /// When `union` or an entry of `variants` is not a type of these validators.
    pub fn deserialize_union_in_place<'de, D: Deserializer<'de>, T: UnionVariants>(
        &self,
        deserializer: D,
        name: &'static str,
        kind: UnionMatch,
        union: Option<usize>,
        variants: &[usize],
    ) -> Result<T, D::Error> {
        let reader: UnionReader<'_, '_> = UnionReader {
            validators: self,
            name,
            kind,
            union,
            variants,
            nullable: T::NULLABLE,
            in_place: true,
        };
        reader.read::<D, T, true>(deserializer)
    }

    /// The position in `variants` of the variant the recorded choice for the value at
    /// `address` names, for the union of type `union`: `None` when nothing was recorded, or the
    /// branch is not exactly one variant's. A branch that is a plain nullable union (one
    /// `anyOf` / `oneOf`) names the `nullable` position whose entry is one of its own branches.
    fn recorded_variant(
        &self,
        address: usize,
        union: usize,
        variants: &[usize],
        nullable: &[usize],
    ) -> Option<(usize, UnionChoice)> {
        if CHOICES.with(|cell: &RefCell<UnionChoices>| cell.borrow().is_empty()) {
            return None;
        }
        let (schema, types) = self.compiled().ok()?;
        let union: &Union = single_union(schema, &types[union])?;
        let key: (usize, usize) = (address, union_address(union));
        let choice: UnionChoice =
            CHOICES.with(|cell: &RefCell<UnionChoices>| cell.borrow().get(key))?;
        let node: NodeId = *union.nodes.get(choice.branch as usize)?;
        branch_variant(schema, types, node, variants, nullable).map(|position| (position, choice))
    }

    /// Whether `value` satisfies the variant at `position` in `variants`: its type's schema,
    /// or for a `nullable` position (see [`UnionVariants::NULLABLE`]) `null` without validating.
    fn variant_matches(
        schema: &CompiledSchema,
        types: &[Box<[NodeId]>],
        variants: &[usize],
        nullable: &[usize],
        position: usize,
        value: &Value,
    ) -> bool {
        (value.is_null() && nullable.contains(&position))
            || schema.is_valid_at(&types[variants[position]], value)
    }

    /// The union choices made for `value`, which type `index` refuses on its own, where another
    /// type can hold it and it is valid (see the module docs, *Dynamic scope*): `None` when it is
    /// valid nowhere. When the type can be held in too many scopes to ask each, no choices, and `None`
    /// only when a check that no scope changes refuses it.
    ///
    /// Each entry of the type is asked alone, as no more is known of where a value is than that
    /// each accepts it somewhere.
    #[cold]
    fn choices_in_outer_scopes(&self, index: usize, value: &Value) -> Option<UnionChoices> {
        let (schema, types) = self.compiled().ok()?;
        if !schema.uses_dynamic_scope {
            return None;
        }
        let outer: &OuterScopes = self
            .outer_scopes
            .get_or_init(|| OuterScopes::new(schema, types));
        let mut choices: UnionChoices = UnionChoices::default();
        let mut told: bool = true;
        for entry in &types[index] {
            let Some(scopes) = outer.of(*entry) else {
                if !outer.may_accept(schema, *entry, value) {
                    return None;
                }
                told = false;
                continue;
            };
            let accepted: bool = schema.choose_in(*entry, &[], value, &mut choices)
                || scopes
                    .iter()
                    .any(|scope| schema.choose_in(*entry, scope, value, &mut choices));
            if !accepted {
                return None;
            }
        }
        if !told {
            return Some(UnionChoices::default());
        }
        choices.finish();
        Some(choices)
    }

    /// For a generated `anyOf` / `oneOf` union: the position in `variants` (type indexes) of
    /// the first variant `instance` conforms to; for `OneOf`, of the only one.
    ///
    /// # Errors
    ///
    /// When no variant matches, or more than one matches under `OneOf`: the errors of
    /// validating `instance` as type `union` (the union's own schema, which reports why, as
    /// [`CompiledSchema::validate`] does), or [`TypeValidationError::UnionMismatch`] when
    /// `union` is `None` or, unexpectedly, accepts it. [`TypeValidationError::Schema`] when the
    /// embedded schemas cannot be used.
    ///
    /// # Panics
    ///
    /// When `union` or an entry of `variants` is not a type of these validators.
    fn union_candidate(
        &self,
        kind: UnionMatch,
        union: Option<usize>,
        variants: &[usize],
        nullable: &[usize],
        instance: &Value,
    ) -> Result<usize, TypeValidationError> {
        let (schema, types) = self.compiled()?;
        let mut matching = (0..variants.len()).filter(|position: &usize| {
            Self::variant_matches(schema, types, variants, nullable, *position, instance)
        });
        let first: Option<usize> = matching.next();
        let second: bool =
            kind == UnionMatch::OneOf && first.is_some() && matching.next().is_some();
        if let Some(first) = first
            && !second
        {
            return Ok(first);
        }
        if let Some(union) = union
            && let Err(errors) = schema.validate_at(&types[union], instance)
        {
            return Err(TypeValidationError::Invalid(errors));
        }
        Err(TypeValidationError::UnionMismatch {
            kind,
            matched: usize::from(first.is_some()) + usize::from(second),
        })
    }

    /// The compiled schemas, compiling them on first use.
    fn compiled(&self) -> Result<&CompiledEntries, Arc<EmbeddedSchemaError>> {
        self.compiled
            .get_or_init(|| {
                self.compile().map_err(|error| {
                    log::debug!("json-schema-rs: the embedded schemas cannot be used: {error}");
                    Arc::new(error)
                })
            })
            .as_ref()
            .map_err(Arc::clone)
    }

    /// Parses the documents, builds the registry with every type's URIs as entries, and
    /// compiles them.
    pub(crate) fn compile(&self) -> Result<CompiledEntries, EmbeddedSchemaError> {
        let (mut schema, types): CompiledEntries =
            self.compile_with(CompiledSchema::with_entries)?;
        schema.mutations = self.mutations;
        Ok((schema, types))
    }

    /// [`TypeValidators::compile`], also returning where every compiled schema sits (see
    /// [`CompiledSchema::with_entries_located`]): what codegen prunes the documents to.
    #[cfg(feature = "codegen")]
    pub(crate) fn compile_located(&self) -> Result<LocatedEntries, EmbeddedSchemaError> {
        self.compile_with(CompiledSchema::with_entries_located)
    }

    /// Parses the documents, builds the registry with every type's URIs as entries, and
    /// compiles it with `compile`.
    fn compile_with<T>(
        &self,
        compile: impl FnOnce(&Registry<'_>, &[&[&str]]) -> Result<T, CompileErrors>,
    ) -> Result<T, EmbeddedSchemaError> {
        let registry_settings: JsonSchemaSettings =
            JsonSchemaSettings::from_dialect_settings(self.settings.unwrap_or_default());
        let mut errors: Vec<EmbeddedDocumentError> = Vec::new();
        // The root's schema, then each other document as a parsed schema or a raw value.
        let mut root: Option<Schema> = None;
        let mut parsed: Vec<(&str, Schema)> = Vec::new();
        let mut loaded: Vec<(&str, Value)> = Vec::new();
        for (index, document) in self.documents.iter().enumerate() {
            let result: Result<(), JsonSchemaParseErrors> = match document.kind {
                EmbeddedDocumentKind::Parsed(dialect) => {
                    let settings: JsonSchemaSettings =
                        JsonSchemaSettings::from_dialect_settings(dialect.unwrap_or_default());
                    Schema::new_from_str(document.json, &settings).map(|schema| {
                        if index == 0 {
                            root = Some(schema);
                        } else {
                            parsed.push((document.uri, schema));
                        }
                    })
                }
                EmbeddedDocumentKind::Loaded if index == 0 => {
                    Schema::new_from_str(document.json, &registry_settings).map(|schema| {
                        root = Some(schema);
                    })
                }
                EmbeddedDocumentKind::Loaded => serde_json::from_str::<Value>(document.json)
                    .map(|value| loaded.push((document.uri, value)))
                    .map_err(|error| ErrorList::new(JsonSchemaParseError::Serde(error))),
            };
            if let Err(parse_errors) = result {
                errors.push(EmbeddedDocumentError {
                    uri: document.uri.to_string(),
                    errors: parse_errors,
                });
            }
        }
        if let Some(errors) = ErrorList::from_vec(errors) {
            return Err(EmbeddedSchemaError::Documents(errors));
        }
        let root: Schema = root.unwrap_or(Schema::Bool(true));
        let mut builder: RegistryBuilder<'_> = Registry::builder().settings(registry_settings);
        if let Some(document) = self.documents.first() {
            builder = builder.base_uri(document.uri);
        }
        for (uri, schema) in &parsed {
            builder = builder.parsed_document(*uri, schema);
        }
        for (uri, value) in loaded {
            builder = builder.document(uri, value);
        }
        // Every embedded document is one the generating registry reached; reaching each by its
        // URI makes its `$id`s known even when the `$ref` that reached it was pruned away.
        for document in self.documents.iter().skip(1) {
            builder = builder.entry(document.uri);
        }
        for uri in self.types.iter().flat_map(|uris| uris.iter()) {
            builder = builder.entry(*uri);
        }
        let registry: Registry<'_> = builder.build(&root).map_err(SchemaError::Registry)?;
        Ok(compile(&registry, self.types).map_err(SchemaError::Compile)?)
    }
}

/// The `Deserialize` of a generated `anyOf` / `oneOf` union, through
/// [`TypeValidators::deserialize_union`]: `name`, the validators static, the [`UnionMatch`]
/// variant, the union's type index (or `None`), the variants' type indexes, and one arm per
/// variant position reading it from the deserializer bound to `value`. A trailing
/// `in_place_loop` marks a union on an in-place loop, read through
/// [`TypeValidators::deserialize_union_in_place`] instead (see the `generated` module docs,
/// *In-place loops*). An optional `nullable [..]` after the variants lists the positions of
/// plain nullable branches ([`UnionVariants::NULLABLE`]).
///
/// ```ignore
/// json_schema_rs::deserialize_union!(Shape, TYPE_VALIDATORS, OneOf, Some(4), [1, 3], |value| {
///     0 => <Circle as Deserialize>::deserialize(value).map(Self::Circle),
///     _ => <Square as Deserialize>::deserialize(value).map(Self::Square),
/// });
/// ```
#[macro_export]
macro_rules! deserialize_union {
    (
        $name:ident, $validators:expr, $kind:ident, $union:expr, [$($variant:expr),* $(,)?],
        |$value:ident| { $($position:pat => $read:expr),+ $(,)? }
    ) => {
        $crate::deserialize_union!(
            @read deserialize_union, $name, $validators, $kind, $union, [$($variant),*], [],
            |$value| { $($position => $read),+ }
        );
    };
    (
        $name:ident, $validators:expr, $kind:ident, $union:expr, [$($variant:expr),* $(,)?],
        |$value:ident| { $($position:pat => $read:expr),+ $(,)? }, in_place_loop
    ) => {
        $crate::deserialize_union!(
            @read deserialize_union_in_place, $name, $validators, $kind, $union, [$($variant),*],
            [], |$value| { $($position => $read),+ }
        );
    };
    (
        $name:ident, $validators:expr, $kind:ident, $union:expr, [$($variant:expr),* $(,)?],
        nullable [$($nullable:expr),* $(,)?],
        |$value:ident| { $($position:pat => $read:expr),+ $(,)? }
    ) => {
        $crate::deserialize_union!(
            @read deserialize_union, $name, $validators, $kind, $union, [$($variant),*],
            [$($nullable),*], |$value| { $($position => $read),+ }
        );
    };
    (
        $name:ident, $validators:expr, $kind:ident, $union:expr, [$($variant:expr),* $(,)?],
        nullable [$($nullable:expr),* $(,)?],
        |$value:ident| { $($position:pat => $read:expr),+ $(,)? }, in_place_loop
    ) => {
        $crate::deserialize_union!(
            @read deserialize_union_in_place, $name, $validators, $kind, $union, [$($variant),*],
            [$($nullable),*], |$value| { $($position => $read),+ }
        );
    };
    (
        @read $method:ident, $name:ident, $validators:expr, $kind:ident, $union:expr,
        [$($variant:expr),*], [$($nullable:expr),*],
        |$value:ident| { $($position:pat => $read:expr),+ }
    ) => {
        #[allow(deprecated)]
        impl $crate::UnionVariants for $name {
            const NULLABLE: &'static [usize] = &[$($nullable),*];

            fn read_variant<'de, __D: ::serde::Deserializer<'de>>(
                position: usize,
                $value: __D,
            ) -> ::core::result::Result<Self, __D::Error> {
                match position {
                    $($position => $read,)+
                }
            }
        }

        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> ::core::result::Result<Self, D::Error> {
                $validators.$method(
                    deserializer,
                    stringify!($name),
                    $crate::UnionMatch::$kind,
                    $union,
                    &[$($variant),*],
                )
            }
        }
    };
}

/// The self-validation of a struct, enum or union that generated code defines, through a
/// [`TypeValidators`] static: `validate(&self)` (the value as it serializes) and
/// `TryFrom<serde_json::Value>` (validates, then deserializes). Both report every error the
/// schema's validator reports. One implementation for every generated type, so the generated
/// code holds the type and one line.
///
/// `self_validating!(Point, VALIDATORS, 0)`: `VALIDATORS` is the static, `0` the type's entry.
///
/// ```
/// use json_schema_rs::{EmbeddedDocument, EmbeddedDocumentKind, TypeValidators};
///
/// static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
///     None,
///     &[EmbeddedDocument {
///         uri: "json-schema:///",
///         json: r#"{"type":"object","properties":{"x":{"minimum":0}}}"#,
///         kind: EmbeddedDocumentKind::Parsed(None),
///     }],
///     &[&["json-schema:///#"]],
/// );
///
/// #[derive(Debug, serde::Serialize, serde::Deserialize)]
/// pub struct Point {
///     x: i64,
/// }
///
/// json_schema_rs::self_validating!(Point, VALIDATORS, 0);
///
/// assert!(Point::try_from(serde_json::json!({"x": 1})).is_ok());
/// assert!(Point::try_from(serde_json::json!({"x": -1})).is_err());
/// assert!(Point { x: -1 }.validate().is_err());
/// ```
#[macro_export]
macro_rules! self_validating {
    ($name:ident, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl $name {
            /// Validates this value against its schema.
            ///
            /// The type's `Deserialize` checks only its Rust shape, its constrained newtypes and
            /// its unions' variants; deserialize `json_schema_rs::Validated<Self>` (or use
            /// `TryFrom<serde_json::Value>`) to check the whole schema.
            ///
            /// # Errors
            ///
            /// Every error the schema's validator reports, when this value does not satisfy the
            /// schema.
            pub fn validate(&self) -> Result<(), $crate::TypeValidationError> {
                $validators.validate_serialized($index, self)
            }
        }

        $crate::self_validating!(@try_from $name, $validators, $index);
    };
    (@try_from $name:ident, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<::serde_json::Value> for $name {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema, then deserializes it.
            // Not `Self::Error`: an enum with a variant named `Error` makes it ambiguous.
            fn try_from(value: ::serde_json::Value) -> Result<Self, $crate::TypeValidationError> {
                $validators.deserialize($index, value)
            }
        }
    };
}

/// The constructors and readers of a constrained newtype that generated code defines
/// (`pub struct Name(String);`), validated through a [`TypeValidators`] static: `into_inner`,
/// `TryFrom` the scalar (validates), `From<Name>` for the scalar, `Deref`, `AsRef`, `Display`
/// and a validating `Deserialize`. Strings also get `TryFrom<&str>`, `FromStr` and
/// `AsRef<str>`. One implementation for every generated newtype, so the generated code holds
/// only the type and one line.
///
/// Forms (`VALIDATORS` is the static, `0` the newtype's entry):
/// - `constrained_newtype!(string, Name, VALIDATORS, 0)`: wraps `String`.
/// - `constrained_newtype!(scalar, Age, u8, VALIDATORS, 0)`: wraps a `Copy` scalar (`bool`, an
///   integer, `f64`).
/// - `constrained_newtype!(integer, Age, u8, VALIDATORS, 0)`: wraps an integer read by JSON
///   Schema's integer rule (draft 6 on: `1.0` is the integer 1; see
///   [`json_schema_rs::integer`](crate::integer)).
/// - `constrained_newtype!(parsed, Id, Uuid, VALIDATORS, 0)`: wraps a type parsed from a string
///   (`uuid::Uuid`, `chrono::NaiveDate`, `std::net::Ipv4Addr`, ...), validated as the string read,
///   before it is parsed (and, for `TryFrom`, as the string it serializes to).
///
/// ```
/// use json_schema_rs::{EmbeddedDocument, EmbeddedDocumentKind, TypeValidators};
///
/// static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
///     None,
///     &[EmbeddedDocument {
///         uri: "json-schema:///",
///         json: r#"{"type":"string","minLength":2}"#,
///         kind: EmbeddedDocumentKind::Parsed(None),
///     }],
///     &[&["json-schema:///#"]],
/// );
///
/// #[derive(Debug, serde::Serialize)]
/// #[serde(transparent)]
/// pub struct Name(String);
///
/// json_schema_rs::constrained_newtype!(string, Name, VALIDATORS, 0);
///
/// assert_eq!(Name::try_from("Ada").map(Name::into_inner).ok(), Some("Ada".to_string()));
/// assert!("A".parse::<Name>().is_err());
/// assert!(serde_json::from_str::<Name>(r#""A""#).is_err());
/// ```
#[macro_export]
macro_rules! constrained_newtype {
    (string, $name:ident, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<String> for $name {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn try_from(value: String) -> Result<Self, Self::Error> {
                $validators.validate_newtype($index, value).map(Self)
            }
        }

        #[allow(deprecated)]
        impl TryFrom<&str> for $name {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::try_from(value.to_string())
            }
        }

        #[allow(deprecated)]
        impl ::std::str::FromStr for $name {
            type Err = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_from(value.to_string())
            }
        }

        #[allow(deprecated)]
        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        #[allow(deprecated)]
        impl $crate::generated_serde::__private::Newtype for $name {
            type Raw = String;

            fn check(raw: Self::Raw) -> Result<Self, $crate::generated_serde::__private::NewtypeError> {
                Ok(Self($validators.read_newtype($index, raw)?))
            }
        }

        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::generated_serde::__private::deserialize_newtype(deserializer)
            }
        }

        $crate::constrained_newtype!(@readers, $name, String);
    };
    (scalar, $name:ident, $inner:ty, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<$inner> for $name {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn try_from(value: $inner) -> Result<Self, Self::Error> {
                $validators.validate_newtype($index, value).map(Self)
            }
        }

        #[allow(deprecated)]
        impl $crate::generated_serde::__private::Newtype for $name {
            type Raw = $inner;

            fn check(raw: Self::Raw) -> Result<Self, $crate::generated_serde::__private::NewtypeError> {
                Ok(Self($validators.read_newtype($index, raw)?))
            }
        }

        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::generated_serde::__private::deserialize_newtype(deserializer)
            }
        }

        $crate::constrained_newtype!(@as_ref, $name, $inner);
        $crate::constrained_newtype!(@readers, $name, $inner);
    };
    (integer, $name:ident, $inner:ty, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<$inner> for $name {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn try_from(value: $inner) -> Result<Self, Self::Error> {
                $validators.validate_newtype($index, value).map(Self)
            }
        }

        #[allow(deprecated)]
        impl $crate::generated_serde::__private::Newtype for $name {
            type Raw = $crate::integer::Integer<$inner>;

            fn check(raw: Self::Raw) -> Result<Self, $crate::generated_serde::__private::NewtypeError> {
                Ok(Self($validators.read_newtype($index, raw.0)?))
            }
        }

        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::generated_serde::__private::deserialize_newtype(deserializer)
            }
        }

        $crate::constrained_newtype!(@as_ref, $name, $inner);
        $crate::constrained_newtype!(@readers, $name, $inner);
    };
    (parsed, $name:ident, $inner:ty, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<$inner> for $name {
            type Error = $crate::TypeValidationError;

            /// Validates `value` (as the string it serializes to) against the schema: every error
            /// the schema's validator reports.
            fn try_from(value: $inner) -> Result<Self, Self::Error> {
                $validators.validate_parsed($index, &value)?;
                Ok(Self(value))
            }
        }

        #[allow(deprecated)]
        impl $crate::generated_serde::__private::Newtype for $name {
            type Raw = String;

            fn check(raw: Self::Raw) -> Result<Self, $crate::generated_serde::__private::NewtypeError> {
                // The string as read, validated before it is parsed.
                let text: String = $validators.read_newtype($index, raw)?;
                <$inner as ::serde::Deserialize>::deserialize(
                    ::serde::de::IntoDeserializer::<::serde::de::value::Error>::into_deserializer(text),
                )
                .map(Self)
                .map_err($crate::generated_serde::__private::NewtypeError::Parse)
            }
        }

        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::generated_serde::__private::deserialize_newtype(deserializer)
            }
        }

        $crate::constrained_newtype!(@as_ref, $name, $inner);
        $crate::constrained_newtype!(@readers, $name, $inner);
    };
    (@as_ref, $name:ident, $inner:ty) => {
        #[allow(deprecated)]
        impl AsRef<$inner> for $name {
            fn as_ref(&self) -> &$inner {
                &self.0
            }
        }
    };
    (@readers, $name:ident, $inner:ty) => {
        #[allow(deprecated)]
        impl $name {
            /// The validated value.
            #[must_use]
            pub fn into_inner(self) -> $inner {
                self.0
            }
        }

        #[allow(deprecated)]
        impl From<$name> for $inner {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        #[allow(deprecated)]
        impl ::std::ops::Deref for $name {
            type Target = $inner;

            fn deref(&self) -> &$inner {
                &self.0
            }
        }

        #[allow(deprecated)]
        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                ::std::fmt::Display::fmt(&self.0, f)
            }
        }
    };
}

impl crate::diagnostics::HasDiagnostic for EmbeddedDocumentError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        self.errors.diagnostic()
    }

    fn problems(&self) -> Vec<(&'static crate::diagnostics::Diagnostic, String)> {
        crate::diagnostics::prefixed(&format!("\"{}\": ", self.uri), self.errors.problems())
    }
}

impl crate::diagnostics::HasDiagnostic for EmbeddedSchemaError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            EmbeddedSchemaError::Documents(errors) => errors.diagnostic(),
            EmbeddedSchemaError::Schema(error) => error.diagnostic(),
        }
    }

    fn problems(&self) -> Vec<(&'static crate::diagnostics::Diagnostic, String)> {
        match self {
            EmbeddedSchemaError::Documents(errors) => errors.problems(),
            EmbeddedSchemaError::Schema(error) => error.problems(),
        }
    }
}

impl crate::diagnostics::HasDiagnostic for TypeValidationError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            TypeValidationError::Invalid(errors) => errors.first().map_or(
                crate::diagnostics::FALSE_SCHEMA,
                ValidationError::diagnostic,
            ),
            TypeValidationError::Json(_) => crate::diagnostics::INVALID_JSON,
            TypeValidationError::Schema(error) => error.diagnostic(),
            TypeValidationError::UnionMismatch { .. } => crate::diagnostics::UNION_MISMATCH,
            TypeValidationError::NonFinite(_) => crate::diagnostics::NON_FINITE_NUMBER,
        }
    }

    fn problems(&self) -> Vec<(&'static crate::diagnostics::Diagnostic, String)> {
        match self {
            TypeValidationError::Invalid(errors) => errors
                .iter()
                .map(|error: &ValidationError| {
                    let (location, kind) = error.peek();
                    let message: String = if location.is_empty() {
                        kind.to_string()
                    } else {
                        format!("{location}: {kind}")
                    };
                    (kind.diagnostic(|| error.peek_keyword_location()), message)
                })
                .collect(),
            TypeValidationError::Schema(error) => error.problems(),
            TypeValidationError::Json(_)
            | TypeValidationError::UnionMismatch { .. }
            | TypeValidationError::NonFinite(_) => vec![(self.diagnostic(), self.to_string())],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CHOICES, EmbeddedDocument, EmbeddedDocumentKind, Entered, FOUND, Found, READING, Reading,
        TRUSTED, TypeValidationError, TypeValidators, UnionMatch, UnionVariants, finding,
        read_accepted, read_trusted, trusted, with_choices,
    };
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{
        ContentMode, DialectSettings, FormatMode, Registry, Schema, SpecVersion,
    };
    use crate::validator::eval::UnionChoices;
    use crate::validator::{
        CompiledSchema, ValidationError, ValidationErrorKind, ValidationResult,
    };
    use serde::Deserializer;
    use serde::de::Error as _;
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::panic::AssertUnwindSafe;

    /// A [`TypeValidationError`] in a comparable form.
    #[derive(Debug, PartialEq)]
    enum Outcome {
        Invalid(Vec<ValidationError>),
        Json(String),
        Schema(String),
        UnionMismatch { kind: UnionMatch, matched: usize },
        NonFinite(f64),
    }

    fn outcome<T>(result: Result<T, TypeValidationError>) -> Result<T, Outcome> {
        result.map_err(|error| match error {
            TypeValidationError::Invalid(errors) => Outcome::Invalid(errors),
            TypeValidationError::Json(error) => Outcome::Json(error.to_string()),
            TypeValidationError::Schema(error) => Outcome::Schema(error.to_string()),
            TypeValidationError::UnionMismatch { kind, matched } => {
                Outcome::UnionMismatch { kind, matched }
            }
            TypeValidationError::NonFinite(value) => Outcome::NonFinite(value),
        })
    }

    fn kl(pointer: &str) -> JsonPointer {
        JsonPointer::try_from(pointer).expect("valid JSON Pointer")
    }

    fn parsed(uri: &'static str, json: &'static str) -> EmbeddedDocument<'static> {
        EmbeddedDocument {
            uri,
            json,
            kind: EmbeddedDocumentKind::Parsed(None),
        }
    }

    /// The errors the library validator gives for `schema` (a whole document) and `instance`.
    fn library_errors(schema: &str, instance: &Value) -> ValidationResult {
        let schema: Schema = Schema::try_from(schema).expect("valid schema");
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        CompiledSchema::new(&registry)
            .expect("compiles")
            .validate(instance)
    }

    #[test]
    fn invalid_problems_give_each_error_its_own_code_and_line() {
        use crate::diagnostics::HasDiagnostic as _;
        let errors: Vec<ValidationError> =
            library_errors(OBJECT_ROOT, &json!({"a": 1.5})).expect_err("invalid");
        let error: TypeValidationError = TypeValidationError::Invalid(errors);
        let actual: Vec<(&str, String)> = error
            .problems()
            .into_iter()
            .map(|(diagnostic, message)| (diagnostic.name, message))
            .collect();
        let lines: Vec<String> = error.to_string().lines().map(str::to_string).collect();
        let TypeValidationError::Invalid(errors) = &error else {
            panic!("an instance error");
        };
        let expected: Vec<(&str, String)> = errors
            .iter()
            .map(|error: &ValidationError| error.diagnostic().name)
            .zip(lines)
            .collect();
        assert_eq!(expected, actual);
        let mut names: Vec<&str> = actual.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        assert_eq!(vec!["minimum", "required", "type"], names);
    }

    const OBJECT_ROOT: &str = r#"{"type":"object","properties":{"a":{"type":"integer","minimum":3}},"required":["a","b"]}"#;

    #[test]
    fn root_type_gives_the_library_validator_errors() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed("json-schema:///", OBJECT_ROOT)];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let instance: Value = json!({"a": 1.5});
        let expected: Result<(), Outcome> =
            library_errors(OBJECT_ROOT, &instance).map_err(Outcome::Invalid);
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &instance));
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_type_accepts_conforming_instance() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed("json-schema:///", OBJECT_ROOT)];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), Outcome> = Ok(());
        let actual: Result<(), Outcome> =
            outcome(validators.validate(0, &json!({"a": 3, "b": null})));
        assert_eq!(expected, actual);
    }

    /// The embedded document codegen emits for two newtype properties with the same `pattern`
    /// (`constrained_newtypes_with_equal_patterns_share_one_static_golden`).
    const EQUAL_PATTERNS_ROOT: &str = r#"{"properties":{"billing":{"pattern":"^[A-Z]{2}$","type":"string"},"shipping":{"pattern":"^[A-Z]{2}$","type":"string"}}}"#;

    #[test]
    fn newtypes_with_equal_patterns_share_one_compiled_regex() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed("json-schema:///", EQUAL_PATTERNS_ROOT)];
        let types: [&[&str]; 2] = [
            &["json-schema:///#/properties/billing"],
            &["json-schema:///#/properties/shipping"],
        ];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Vec<String> = vec!["^[A-Z]{2}$".to_string()];
        let actual: Vec<String> = validators
            .compiled()
            .expect("compiles")
            .0
            .patterns
            .iter()
            .map(|pattern| pattern.source.to_string())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn newtypes_with_equal_patterns_both_reject_a_non_matching_value() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed("json-schema:///", EQUAL_PATTERNS_ROOT)];
        let types: [&[&str]; 2] = [
            &["json-schema:///#/properties/billing"],
            &["json-schema:///#/properties/shipping"],
        ];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: [bool; 4] = [true, false, true, false];
        let actual: [bool; 4] = [
            validators.is_valid(0, &json!("US")),
            validators.is_valid(0, &json!("usa")),
            validators.is_valid(1, &json!("GB")),
            validators.is_valid(1, &json!("gb")),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn schemas_are_compiled_once_across_validations() {
        let validators: TypeValidators<'static> = defs_validators();
        let first: &CompiledSchema = &validators.compiled().expect("compiles").0;
        let _ = validators.is_valid(0, &json!("Ada"));
        let _ = validators.validate(1, &json!(3));
        let second: &CompiledSchema = &validators.compiled().expect("compiles").0;
        let expected: bool = true;
        let actual: bool = std::ptr::eq(first, second);
        assert_eq!(expected, actual);
    }

    const DEFS_ROOT: &str = r#"{"$defs":{"Name":{"type":"string","minLength":2},"Age":{"type":"integer"}},"type":"object"}"#;

    fn defs_validators() -> TypeValidators<'static> {
        static DOCUMENTS: [EmbeddedDocument<'static>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: DEFS_ROOT,
            kind: EmbeddedDocumentKind::Parsed(None),
        }];
        TypeValidators::new(
            None,
            &DOCUMENTS,
            &[
                &["json-schema:///#/$defs/Name"],
                &["json-schema:///#/$defs/Age"],
            ],
        )
    }

    #[test]
    fn defs_type_reports_errors_relative_to_its_schema() {
        let validators: TypeValidators<'_> = defs_validators();
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![ValidationError::new(
            ValidationErrorKind::TooShort {
                min_length: 2,
                actual_length: 1,
            },
            JsonPointer::root(),
            kl("/minLength"),
        )]));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!("a")));
        assert_eq!(expected, actual);
    }

    #[test]
    fn second_defs_type_validates_against_its_own_schema() {
        let validators: TypeValidators<'_> = defs_validators();
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validators.is_valid(1, &json!(4)),
            validators.is_valid(1, &json!("4")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_in_document_with_real_uri_has_no_absolute_keyword_location_before_a_ref() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed(
            "https://example.com/root.json",
            r#"{"$defs":{"Name":{"type":"string"}}}"#,
        )];
        let types: [&[&str]; 1] = [&["https://example.com/root.json#/$defs/Name"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!(1)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn absolute_keyword_location_follows_the_last_ref_under_a_real_uri() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed(
            "https://example.com/root.json",
            r##"{"$defs":{"Name":{"$ref":"#/$defs/Text"},"Text":{"type":"string"}}}"##,
        )];
        let types: [&[&str]; 1] = [&["https://example.com/root.json#/$defs/Name"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::root(),
                kl("/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/root.json#/$defs/Text/type"),
        ]));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!(1)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn conjunction_reports_errors_of_every_schema_in_order() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed(
            "json-schema:///",
            r#"{"$defs":{"A":{"required":["a"]},"B":{"required":["b"]}}}"#,
        )];
        let types: [&[&str]; 1] = [&["json-schema:///#/$defs/A", "json-schema:///#/$defs/B"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "a".to_string(),
                },
                JsonPointer::root(),
                kl("/required"),
            ),
            ValidationError::new(
                ValidationErrorKind::MissingRequired {
                    property: "b".to_string(),
                },
                JsonPointer::root(),
                kl("/required"),
            ),
        ]));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!({})));
        assert_eq!(expected, actual);
    }

    #[test]
    fn conjunction_is_valid_only_when_every_schema_accepts() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed(
            "json-schema:///",
            r#"{"$defs":{"A":{"required":["a"]},"B":{"required":["b"]}}}"#,
        )];
        let types: [&[&str]; 1] = [&["json-schema:///#/$defs/A", "json-schema:///#/$defs/B"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: (bool, bool) = (false, true);
        let actual: (bool, bool) = (
            validators.is_valid(0, &json!({"a": 1})),
            validators.is_valid(0, &json!({"a": 1, "b": 2})),
        );
        assert_eq!(expected, actual);
    }

    const RAW_KEYWORDS: &str = r#"{"not":{"type":"string","maxLength":1},"if":true,"then":{"properties":{"x":{"type":"integer"}}}}"#;

    fn raw_keywords_validators() -> TypeValidators<'static> {
        static DOCUMENTS: [EmbeddedDocument<'static>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: RAW_KEYWORDS,
            kind: EmbeddedDocumentKind::Parsed(None),
        }];
        TypeValidators::new(
            None,
            &DOCUMENTS,
            &[
                &["json-schema:///#/not"],
                &["json-schema:///#/then/properties/x"],
            ],
        )
    }

    #[test]
    fn type_under_not_validates_against_the_raw_schema() {
        let validators: TypeValidators<'_> = raw_keywords_validators();
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![ValidationError::new(
            ValidationErrorKind::TooLong {
                max_length: 1,
                actual_length: 2,
            },
            JsonPointer::root(),
            kl("/maxLength"),
        )]));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!("ab")));
        assert_eq!(expected, actual);
    }

    #[test]
    fn type_under_then_properties_validates_against_the_raw_schema() {
        let validators: TypeValidators<'_> = raw_keywords_validators();
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![ValidationError::new(
            ValidationErrorKind::ExpectedInteger {
                got: "string".to_string(),
            },
            JsonPointer::root(),
            kl("/type"),
        )]));
        let actual: Result<(), Outcome> = outcome(validators.validate(1, &json!("ab")));
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_document_reached_by_ref_validates() {
        let documents: [EmbeddedDocument<'_>; 2] = [
            parsed(
                "https://example.com/root.json",
                r#"{"$ref":"other.json#/$defs/Id"}"#,
            ),
            EmbeddedDocument {
                uri: "https://example.com/other.json",
                json: r#"{"$defs":{"Id":{"type":"integer"}}}"#,
                kind: EmbeddedDocumentKind::Loaded,
            },
        ];
        let types: [&[&str]; 1] = [&["https://example.com/root.json#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(vec![
            ValidationError::new(
                ValidationErrorKind::ExpectedInteger {
                    got: "string".to_string(),
                },
                JsonPointer::root(),
                kl("/$ref/type"),
            )
            .with_absolute_keyword_location("https://example.com/other.json#/$defs/Id/type"),
        ]));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!("x")));
        assert_eq!(expected, actual);
    }

    #[test]
    fn loaded_document_is_a_type_entry() {
        let documents: [EmbeddedDocument<'_>; 2] = [
            parsed("https://example.com/root.json", "{}"),
            EmbeddedDocument {
                uri: "https://example.com/other.json",
                json: r#"{"$defs":{"Id":{"type":"integer"}}}"#,
                kind: EmbeddedDocumentKind::Loaded,
            },
        ];
        let types: [&[&str]; 1] = [&["https://example.com/other.json#/$defs/Id"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            validators.is_valid(0, &json!(1)),
            validators.is_valid(0, &json!("1")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn second_parsed_document_is_a_type_entry() {
        let documents: [EmbeddedDocument<'_>; 2] = [
            parsed("https://example.com/a.json", r#"{"type":"object"}"#),
            parsed("https://example.com/b.json", r#"{"type":"boolean"}"#),
        ];
        let types: [&[&str]; 2] = [
            &["https://example.com/a.json#"],
            &["https://example.com/b.json#"],
        ];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: (bool, bool, bool) = (true, true, false);
        let actual: (bool, bool, bool) = (
            validators.is_valid(0, &json!({})),
            validators.is_valid(1, &json!(true)),
            validators.is_valid(1, &json!({})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn forced_draft_7_document_ignores_ref_siblings() {
        let dialect: DialectSettings = DialectSettings {
            forced_spec_version: Some(SpecVersion::Draft07),
            ..DialectSettings::default()
        };
        let documents: [EmbeddedDocument<'_>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: r##"{"definitions":{"S":{"type":"string"}},"$ref":"#/definitions/S","maxLength":1}"##,
            kind: EmbeddedDocumentKind::Parsed(Some(dialect)),
        }];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: bool = true;
        let actual: bool = validators.is_valid(0, &json!("long"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn default_document_evaluates_ref_siblings() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed(
            "json-schema:///",
            r##"{"$defs":{"S":{"type":"string"}},"$ref":"#/$defs/S","maxLength":1}"##,
        )];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: bool = false;
        let actual: bool = validators.is_valid(0, &json!("long"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn format_assertion_setting_asserts_format() {
        let dialect: DialectSettings = DialectSettings {
            format_mode: Some(FormatMode::Assertion),
            ..DialectSettings::default()
        };
        let documents: [EmbeddedDocument<'_>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: r#"{"format":"ipv4"}"#,
            kind: EmbeddedDocumentKind::Parsed(Some(dialect)),
        }];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: bool = false;
        let actual: bool = validators.is_valid(0, &json!("not an address"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn format_is_an_annotation_by_default() {
        let documents: [EmbeddedDocument<'_>; 1] =
            [parsed("json-schema:///", r#"{"format":"ipv4"}"#)];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: bool = true;
        let actual: bool = validators.is_valid(0, &json!("not an address"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_is_asserted_in_draft_7() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed(
            "json-schema:///",
            r#"{"$schema":"http://json-schema.org/draft-07/schema#","contentEncoding":"base64"}"#,
        )];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: bool = false;
        let actual: bool = validators.is_valid(0, &json!("not base64!"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn content_assertion_setting_asserts_content() {
        let dialect: DialectSettings = DialectSettings {
            content_mode: Some(ContentMode::Assertion),
            ..DialectSettings::default()
        };
        let documents: [EmbeddedDocument<'_>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: r#"{"contentMediaType":"application/json"}"#,
            kind: EmbeddedDocumentKind::Parsed(Some(dialect)),
        }];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: bool = false;
        let actual: bool = validators.is_valid(0, &json!("{not json"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn registry_settings_apply_to_loaded_documents() {
        let dialect: DialectSettings = DialectSettings {
            format_mode: Some(FormatMode::Assertion),
            ..DialectSettings::default()
        };
        let documents: [EmbeddedDocument<'_>; 2] = [
            parsed("https://example.com/root.json", r#"{"$ref":"other.json"}"#),
            EmbeddedDocument {
                uri: "https://example.com/other.json",
                json: r#"{"format":"ipv4"}"#,
                kind: EmbeddedDocumentKind::Loaded,
            },
        ];
        let types: [&[&str]; 1] = [&["https://example.com/root.json#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(Some(dialect), &documents, &types);
        let expected: bool = false;
        let actual: bool = validators.is_valid(0, &json!("not an address"));
        assert_eq!(expected, actual);
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Point {
        x: i64,
        y: i64,
    }

    const POINT: &str = r#"{"type":"object","properties":{"x":{"type":"integer","minimum":0},"y":{"type":"integer"}},"required":["x","y"]}"#;

    fn point_validators() -> TypeValidators<'static> {
        static DOCUMENTS: [EmbeddedDocument<'static>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: POINT,
            kind: EmbeddedDocumentKind::Parsed(None),
        }];
        TypeValidators::new(None, &DOCUMENTS, &[&["json-schema:///#"]])
    }

    #[test]
    fn deserialize_returns_the_value_of_a_conforming_instance() {
        let validators: TypeValidators<'_> = point_validators();
        let expected: Result<Point, Outcome> = Ok(Point { x: 1, y: -2 });
        let actual: Result<Point, Outcome> =
            outcome(validators.deserialize(0, json!({"x": 1, "y": -2})));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_rejects_a_nonconforming_instance_with_its_errors() {
        let validators: TypeValidators<'_> = point_validators();
        let instance: Value = json!({"x": -1, "y": -2});
        let expected: Result<Point, Outcome> = Err(Outcome::Invalid(
            library_errors(POINT, &instance).unwrap_err(),
        ));
        let actual: Result<Point, Outcome> = outcome(validators.deserialize(0, instance));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_reports_a_conforming_instance_serde_rejects() {
        let validators: TypeValidators<'_> = point_validators();
        // `serde_json` words the out-of-range error differently when it keeps numbers as text.
        #[cfg(not(feature = "arbitrary-precision"))]
        let message: &str = "invalid value: integer `10000000000000000000`, expected i64";
        #[cfg(feature = "arbitrary-precision")]
        let message: &str = "invalid number";
        let expected: Result<Point, Outcome> = Err(Outcome::Json(message.to_string()));
        let actual: Result<Point, Outcome> = outcome(
            validators.deserialize(0, json!({"x": 10_000_000_000_000_000_000_u64, "y": 0})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_serialized_rejects_a_nonconforming_value() {
        let validators: TypeValidators<'_> = point_validators();
        let expected: Result<(), Outcome> = Err(Outcome::Invalid(
            library_errors(POINT, &json!({"x": -1, "y": 0})).unwrap_err(),
        ));
        let actual: Result<(), Outcome> =
            outcome(validators.validate_serialized(0, &Point { x: -1, y: 0 }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_serialized_accepts_a_conforming_value() {
        let validators: TypeValidators<'_> = point_validators();
        let expected: Result<(), Outcome> = Ok(());
        let actual: Result<(), Outcome> =
            outcome(validators.validate_serialized(0, &Point { x: 1, y: 0 }));
        assert_eq!(expected, actual);
    }

    const UNION: &str = r#"{"$defs":{"Any":{"anyOf":[{"type":"integer"},{"type":"number"},{"type":"string"}]},"One":{"oneOf":[{"type":"integer"},{"type":"number"},{"type":"string"}]}}}"#;

    fn union_validators() -> TypeValidators<'static> {
        static DOCUMENTS: [EmbeddedDocument<'static>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: UNION,
            kind: EmbeddedDocumentKind::Parsed(None),
        }];
        TypeValidators::new(
            None,
            &DOCUMENTS,
            &[
                &["json-schema:///#/$defs/Any"],
                &["json-schema:///#/$defs/One"],
                &["json-schema:///#/$defs/Any/anyOf/0"],
                &["json-schema:///#/$defs/Any/anyOf/1"],
                &["json-schema:///#/$defs/Any/anyOf/2"],
            ],
        )
    }

    /// The errors the library validator gives for the `$defs` entry `name` of [`UNION`].
    fn union_errors(name: &str, instance: &Value) -> Vec<ValidationError> {
        let schema: Value =
            serde_json::from_str::<Value>(UNION).expect("JSON")["$defs"][name].clone();
        library_errors(&schema.to_string(), instance).unwrap_err()
    }

    #[test]
    fn any_of_candidate_is_the_first_matching_variant() {
        let validators: TypeValidators<'_> = union_validators();
        let expected: Result<usize, Outcome> = Ok(0);
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::AnyOf,
            Some(0),
            &[2, 3, 4],
            &[],
            &json!(1),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_without_match_reports_the_union_schema_errors() {
        let validators: TypeValidators<'_> = union_validators();
        let instance: Value = json!(null);
        let expected: Result<usize, Outcome> =
            Err(Outcome::Invalid(union_errors("Any", &instance)));
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::AnyOf,
            Some(0),
            &[2, 3, 4],
            &[],
            &instance,
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_candidate_is_the_single_matching_variant() {
        let validators: TypeValidators<'_> = union_validators();
        let expected: Result<usize, Outcome> = Ok(1);
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::OneOf,
            Some(1),
            &[2, 3, 4],
            &[],
            &json!(1.5),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_with_two_matches_reports_multiple_subschemas_matched() {
        let validators: TypeValidators<'_> = union_validators();
        let instance: Value = json!(1);
        let expected: Result<usize, Outcome> =
            Err(Outcome::Invalid(union_errors("One", &instance)));
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::OneOf,
            Some(1),
            &[2, 3, 4],
            &[],
            &instance,
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_without_match_reports_no_subschema_matched() {
        let validators: TypeValidators<'_> = union_validators();
        let instance: Value = json!([]);
        let expected: Result<usize, Outcome> =
            Err(Outcome::Invalid(union_errors("One", &instance)));
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::OneOf,
            Some(1),
            &[2, 3, 4],
            &[],
            &instance,
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn one_of_with_two_matches_and_no_union_schema_is_a_union_mismatch() {
        let validators: TypeValidators<'_> = union_validators();
        let expected: Result<usize, Outcome> = Err(Outcome::UnionMismatch {
            kind: UnionMatch::OneOf,
            matched: 2,
        });
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::OneOf,
            None,
            &[2, 3, 4],
            &[],
            &json!(1),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn any_of_without_match_and_no_union_schema_is_a_union_mismatch() {
        let validators: TypeValidators<'_> = union_validators();
        let expected: Result<usize, Outcome> = Err(Outcome::UnionMismatch {
            kind: UnionMatch::AnyOf,
            matched: 0,
        });
        let actual: Result<usize, Outcome> = outcome(validators.union_candidate(
            UnionMatch::AnyOf,
            None,
            &[2, 3, 4],
            &[],
            &json!(null),
        ));
        assert_eq!(expected, actual);
    }

    /// A union that reads every variant as its position.
    #[derive(Debug, PartialEq)]
    struct Position(usize);

    impl UnionVariants for Position {
        fn read_variant<'de, D: Deserializer<'de>>(
            position: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            serde::de::IgnoredAny::deserialize(deserializer)?;
            Ok(Position(position))
        }
    }

    /// A union whose first variant never reads; the others read a number.
    #[derive(Debug, PartialEq)]
    struct NotFirst(usize);

    impl UnionVariants for NotFirst {
        fn read_variant<'de, D: Deserializer<'de>>(
            position: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            if position == 0 {
                return Err(D::Error::custom("not this one"));
            }
            f64::deserialize(deserializer).map(|_| NotFirst(position))
        }
    }

    /// A union none of whose variants reads.
    #[derive(Debug, PartialEq)]
    struct NeverReads;

    impl UnionVariants for NeverReads {
        fn read_variant<'de, D: Deserializer<'de>>(_: usize, _: D) -> Result<Self, D::Error> {
            Err(D::Error::custom("no"))
        }
    }

    /// A union that reads whether its variant is read trusted.
    #[derive(Debug, PartialEq)]
    struct ReadTrusted(bool);

    impl UnionVariants for ReadTrusted {
        fn read_variant<'de, D: Deserializer<'de>>(
            _: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            serde::de::IgnoredAny::deserialize(deserializer)?;
            Ok(ReadTrusted(trusted()))
        }
    }

    /// [`TypeValidators::deserialize_union`] over the `anyOf` (`kind` `AnyOf`, union type 0) or
    /// `oneOf` (type 1) of [`UNION`], reading each variant as its position.
    fn union_position(kind: UnionMatch, instance: &Value) -> Result<usize, String> {
        let union: usize = match kind {
            UnionMatch::AnyOf => 0,
            UnionMatch::OneOf => 1,
        };
        union_validators()
            .deserialize_union::<_, Position>(instance, "Number", kind, Some(union), &[2, 3, 4])
            .map(|Position(position)| position)
            .map_err(|error: serde_json::Error| error.to_string())
    }

    #[test]
    fn deserialize_union_any_of_takes_the_first_matching_variant() {
        let expected: Result<usize, String> = Ok(0);
        let actual: Result<usize, String> = union_position(UnionMatch::AnyOf, &json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_any_of_tries_the_next_matching_variant_when_one_does_not_read() {
        let expected: Result<NotFirst, String> = Ok(NotFirst(1));
        let actual: Result<NotFirst, String> = union_validators()
            .deserialize_union(&json!(1), "Number", UnionMatch::AnyOf, Some(0), &[2, 3, 4])
            .map_err(|error: serde_json::Error| error.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_one_of_with_two_matches_gives_the_union_errors() {
        let instance: Value = json!(1);
        let expected: Result<usize, String> =
            Err(TypeValidationError::Invalid(union_errors("One", &instance)).to_string());
        let actual: Result<usize, String> = union_position(UnionMatch::OneOf, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_one_of_read_trusted_takes_the_first_matching_variant() {
        let expected: Result<usize, String> = Ok(0);
        let actual: Result<usize, String> =
            read_trusted(|| union_position(UnionMatch::OneOf, &json!(1)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_one_of_reads_a_value_its_own_schema_accepts_whatever_the_variants_say() {
        // Two variants match, and the union's schema (`Any`) accepts the value.
        let expected: Result<usize, String> = Ok(0);
        let actual: Result<usize, String> = union_validators()
            .deserialize_union::<_, Position>(
                &json!(1),
                "Number",
                UnionMatch::OneOf,
                Some(0),
                &[2, 3, 4],
            )
            .map(|Position(position)| position)
            .map_err(|error: serde_json::Error| error.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_reads_a_trusted_value_no_variant_matches_as_the_first_that_reads() {
        let expected: Result<NotFirst, String> = Ok(NotFirst(1));
        let actual: Result<NotFirst, String> = read_trusted(|| {
            union_validators()
                .deserialize_union(&json!(1), "Number", UnionMatch::AnyOf, Some(0), &[4, 4])
                .map_err(|error: serde_json::Error| error.to_string())
        });
        assert_eq!(expected, actual);
    }

    /// [`union_position`] of an `anyOf` that answers itself: the integer variant, then the union.
    fn self_answering_position(instance: &Value) -> Result<usize, String> {
        union_validators()
            .deserialize_union::<_, Position>(
                instance,
                "Number",
                UnionMatch::AnyOf,
                Some(0),
                &[2, 0],
            )
            .map(|Position(position)| position)
            .map_err(|error: serde_json::Error| error.to_string())
    }

    #[test]
    fn deserialize_union_that_answers_itself_takes_a_matching_variant_before_the_last() {
        let expected: Result<usize, String> = Ok(0);
        let actual: Result<usize, String> = self_answering_position(&json!(1));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_that_answers_itself_reads_what_no_other_variant_takes_as_the_last() {
        let expected: Result<usize, String> = Ok(1);
        let actual: Result<usize, String> = self_answering_position(&json!("s"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_that_answers_itself_gives_the_union_errors_for_an_invalid_value() {
        let instance: Value = json!(null);
        let expected: Result<usize, String> =
            Err(TypeValidationError::Invalid(union_errors("Any", &instance)).to_string());
        let actual: Result<usize, String> = self_answering_position(&instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_that_answers_itself_does_not_validate_a_trusted_value_again() {
        let expected: Result<usize, String> = Ok(1);
        let actual: Result<usize, String> = read_trusted(|| self_answering_position(&json!(null)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_without_match_gives_the_union_errors() {
        let instance: Value = json!(null);
        let expected: Result<usize, String> =
            Err(TypeValidationError::Invalid(union_errors("Any", &instance)).to_string());
        let actual: Result<usize, String> = union_position(UnionMatch::AnyOf, &instance);
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_whose_matching_variants_do_not_read_says_so() {
        let expected: Result<NeverReads, String> = Err(
            "no variant of Number can hold this value, which its schema accepts: no".to_string(),
        );
        let actual: Result<NeverReads, String> = union_validators()
            .deserialize_union(&json!(1), "Number", UnionMatch::AnyOf, Some(0), &[2, 3, 4])
            .map_err(|error: serde_json::Error| error.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_union_reads_the_variant_trusted() {
        let expected: Result<ReadTrusted, String> = Ok(ReadTrusted(true));
        let actual: Result<ReadTrusted, String> = union_validators()
            .deserialize_union(&json!(1), "Number", UnionMatch::OneOf, Some(1), &[3, 4])
            .map_err(|error: serde_json::Error| error.to_string());
        assert_eq!(expected, actual);
    }

    /// A `oneOf` of two object shapes (type 0), each branch also a type (1, 2).
    const SHAPES: &str = r#"{"oneOf":[{"type":"object","properties":{"r":{"type":"number"}},"required":["r"]},{"type":"object","properties":{"side":{"type":"number"}},"required":["side"]}]}"#;

    static SHAPE_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "json-schema:///",
            json: SHAPES,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[
            &["json-schema:///#"],
            &["json-schema:///#/oneOf/0"],
            &["json-schema:///#/oneOf/1"],
        ],
    );

    #[test]
    fn validation_records_the_branch_a_union_chose() {
        let instance: Value = json!({"side": 2});
        let (schema, types) = SHAPE_VALIDATORS.compiled().expect("compiles");
        let (_, choices) = schema.validate_recording_at(&types[0], &instance);
        let expected: Option<usize> = Some(1);
        let actual: Option<usize> = with_choices(choices, || {
            SHAPE_VALIDATORS
                .recorded_variant(std::ptr::from_ref(&instance) as usize, 0, &[1, 2], &[])
                .map(|(position, _)| position)
        });
        assert_eq!(expected, actual);
    }

    /// An `anyOf` (type 0) of object members (type 1), a list of numbers (type 2) and any list
    /// (type 3), whose first branch also accepts a list, and a `oneOf` (type 4) of the first
    /// alone.
    static MEMBERS_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "json-schema:///",
            json: r##"{"$defs":{"Any":{"anyOf":[{"required":["a"]},{"type":"array"},{"type":"array","items":true}]},"One":{"oneOf":[{"$ref":"#/$defs/Any/anyOf/0"}]}}}"##,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[
            &["json-schema:///#/$defs/Any"],
            &["json-schema:///#/$defs/Any/anyOf/0"],
            &["json-schema:///#/$defs/Any/anyOf/1"],
            &["json-schema:///#/$defs/Any/anyOf/2"],
            &["json-schema:///#/$defs/One"],
        ],
    );

    /// The union of [`MEMBERS_VALIDATORS`].
    #[derive(Debug, PartialEq)]
    enum Members {
        Object(BTreeMap<String, Value>),
        Numbers(Vec<f64>),
        List(Vec<Value>),
    }

    impl UnionVariants for Members {
        fn read_variant<'de, D: Deserializer<'de>>(
            position: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            match position {
                0 => BTreeMap::deserialize(deserializer).map(Self::Object),
                1 => Vec::deserialize(deserializer).map(Self::Numbers),
                _ => Vec::deserialize(deserializer).map(Self::List),
            }
        }
    }

    impl<'de> Deserialize<'de> for Members {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            MEMBERS_VALIDATORS.deserialize_union(
                deserializer,
                "Members",
                UnionMatch::AnyOf,
                Some(0),
                &[1, 2, 3],
            )
        }
    }

    /// The `oneOf` of [`MEMBERS_VALIDATORS`].
    #[derive(Debug, PartialEq)]
    struct OneMembers(Members);

    impl UnionVariants for OneMembers {
        fn read_variant<'de, D: Deserializer<'de>>(
            position: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            Members::read_variant(position, deserializer).map(Self)
        }
    }

    impl<'de> Deserialize<'de> for OneMembers {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            MEMBERS_VALIDATORS.deserialize_union(
                deserializer,
                "OneMembers",
                UnionMatch::OneOf,
                Some(4),
                &[1],
            )
        }
    }

    #[test]
    fn deserialize_reads_the_next_variant_when_the_recorded_one_cannot_hold_the_value() {
        let expected: [Result<Members, String>; 3] = [
            Ok(Members::Object(BTreeMap::from([(
                "a".to_string(),
                json!(1),
            )]))),
            Ok(Members::Numbers(vec![])),
            Ok(Members::Numbers(vec![1.0])),
        ];
        let actual: [Result<Members, String>; 3] =
            [json!({"a": 1}), json!([]), json!([1])].map(|instance: Value| {
                MEMBERS_VALIDATORS
                    .deserialize(0, instance)
                    .map_err(|error: TypeValidationError| error.to_string())
            });
        assert_eq!(expected, actual);
    }

    /// The document redirects `z` to strings, which neither variant can hold.
    static UNHELD_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "https://x.test/root",
            json: r##"{"$id":"https://x.test/root","properties":{"v":{"$ref":"u"}},"$defs":{"T":{"$dynamicAnchor":"T","type":"string"},"u":{"$id":"u","anyOf":[{"properties":{"k":{"$ref":"u"},"z":{"$dynamicRef":"#T"}}},{"properties":{"k":{"$ref":"u"},"z":{"$dynamicRef":"#T"}}}],"$defs":{"T":{"$dynamicAnchor":"T","type":"integer"}}}}}"##,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[
            &["https://x.test/root"],
            &["https://x.test/u"],
            &["https://x.test/u#/anyOf/0"],
            &["https://x.test/u#/anyOf/1"],
        ],
    );

    thread_local! {
        /// How often a variant of [`Unheld`] was read.
        static UNHELD_READS: Cell<usize> = const { Cell::new(0) };
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only read")]
    struct UnheldRoot {
        v: Unheld,
    }

    /// A variant of [`UNHELD_VALIDATORS`]'s union, each alike.
    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only read")]
    struct UnheldVariant {
        k: Option<Unheld>,
        z: Option<Vec<Value>>,
    }

    #[derive(Debug)]
    #[expect(dead_code, reason = "only read")]
    struct Unheld(Box<UnheldVariant>);

    impl UnionVariants for Unheld {
        fn read_variant<'de, D: Deserializer<'de>>(
            _: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            UNHELD_READS.with(|count: &Cell<usize>| count.set(count.get() + 1));
            UnheldVariant::deserialize(deserializer)
                .map(|variant: UnheldVariant| Self(Box::new(variant)))
        }
    }

    impl<'de> Deserialize<'de> for Unheld {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            UNHELD_VALIDATORS.deserialize_union(
                deserializer,
                "Unheld",
                UnionMatch::AnyOf,
                Some(1),
                &[2, 3],
            )
        }
    }

    #[test]
    fn a_union_reads_each_variant_once_per_read_of_the_value() {
        const LEVELS: usize = 6;
        let mut value: Value = json!({"z": "s"});
        for _ in 1..LEVELS {
            value = json!({"k": value});
        }
        let reads = |read: &dyn Fn() -> bool| -> (bool, usize) {
            UNHELD_READS.set(0);
            (read(), UNHELD_READS.get())
        };
        let document: Value = json!({"v": value});
        let text: String = document.to_string();
        // Each level reads its recorded variant once, and both variants in the second read,
        // without choices.
        let once: usize = LEVELS + 2 * LEVELS;
        let expected: [(bool, usize); 2] = [(false, once); 2];
        let actual: [(bool, usize); 2] = [
            reads(&|| {
                UNHELD_VALIDATORS
                    .deserialize::<UnheldRoot>(0, document.clone())
                    .is_ok()
            }),
            reads(&|| serde_json::from_str::<UnheldRoot>(&text).is_ok()),
        ];
        assert_eq!(expected, actual);
    }

    /// [`UNHELD_VALIDATORS`]'s union, whose second variant reads any `z`.
    #[derive(Debug)]
    #[expect(dead_code, reason = "only read")]
    enum LateHeld {
        Numbers(Box<LateHeldVariant<Vec<Value>>>),
        Any(Box<LateHeldVariant<Value>>),
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only read")]
    struct LateHeldVariant<Z> {
        k: Option<LateHeld>,
        z: Option<Z>,
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only read")]
    struct LateHeldRoot {
        v: LateHeld,
    }

    impl UnionVariants for LateHeld {
        fn read_variant<'de, D: Deserializer<'de>>(
            position: usize,
            deserializer: D,
        ) -> Result<Self, D::Error> {
            UNHELD_READS.with(|count: &Cell<usize>| count.set(count.get() + 1));
            if position == 0 {
                LateHeldVariant::deserialize(deserializer)
                    .map(|variant: LateHeldVariant<Vec<Value>>| Self::Numbers(Box::new(variant)))
            } else {
                LateHeldVariant::deserialize(deserializer)
                    .map(|variant: LateHeldVariant<Value>| Self::Any(Box::new(variant)))
            }
        }
    }

    impl<'de> Deserialize<'de> for LateHeld {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            UNHELD_VALIDATORS.deserialize_union(
                deserializer,
                "LateHeld",
                UnionMatch::AnyOf,
                Some(1),
                &[2, 3],
            )
        }
    }

    #[test]
    fn a_union_does_not_try_a_variant_that_failed_when_it_reads_an_equal_value_again() {
        const LEVELS: usize = 6;
        // `k` is read before `z`, which the first variant of each level cannot hold.
        let mut value: Value = json!({"z": "s"});
        for _ in 1..LEVELS {
            value = json!({"k": value, "z": "s"});
        }
        UNHELD_READS.set(0);
        let read: bool = UNHELD_VALIDATORS
            .deserialize::<LateHeldRoot>(0, json!({"v": value}))
            .is_ok();
        // The first read takes each level's recorded variant. In the second, each variant of a
        // level reads the levels below it, whose variant is known after the first of them.
        let first: usize = LEVELS;
        let second: usize = LEVELS * (LEVELS + 1) / 2 + LEVELS;
        let expected: (bool, usize) = (true, first + second);
        let actual: (bool, usize) = (read, UNHELD_READS.get());
        assert_eq!(expected, actual);
    }

    /// A [`LateHeldRoot`] read from a copy of the value, where no choice is recorded.
    #[derive(Debug)]
    struct LateHeldCopy;

    impl<'de> Deserialize<'de> for LateHeldCopy {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            let value: Value = Value::deserialize(deserializer)?;
            LateHeldRoot::deserialize(value)
                .map(|_| Self)
                .map_err(serde::de::Error::custom)
        }
    }

    #[test]
    fn a_read_with_choices_inside_a_second_read_keeps_nothing_for_it() {
        let expected: (bool, usize) = (true, 0);
        let actual: (bool, usize) = finding(|| {
            read_trusted(|| {
                let read: bool = UNHELD_VALIDATORS
                    .deserialize::<LateHeldCopy>(0, json!({"v": {"z": "s"}}))
                    .is_ok();
                let kept: usize = FOUND.with(|cell: &RefCell<Option<Found>>| {
                    cell.borrow().as_ref().map_or(0, Found::len)
                });
                (read, kept)
            })
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_gives_the_error_of_a_variant_that_fails_below_the_value() {
        let expected: Result<Members, String> =
            Err("invalid type: string \"s\", expected f64".to_string());
        let actual: Result<Members, String> = MEMBERS_VALIDATORS
            .deserialize(0, json!(["s"]))
            .map_err(|error: TypeValidationError| error.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_says_no_variant_holds_a_value_the_only_accepting_one_cannot() {
        let expected: Result<OneMembers, String> = Err(
            "no variant of OneMembers can hold this value, which its schema accepts: \
             invalid type: sequence, expected a map"
                .to_string(),
        );
        let actual: Result<OneMembers, String> = MEMBERS_VALIDATORS
            .deserialize(4, json!([1]))
            .map_err(|error: TypeValidationError| error.to_string());
        assert_eq!(expected, actual);
    }

    /// [`SHAPES`] with each branch a `$ref` to a `$defs` entry, which is the variant's type.
    static REF_SHAPE_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "json-schema:///",
            json: r##"{"oneOf":[{"$ref":"#/$defs/Circle"},{"$ref":"#/$defs/Square"}],"$defs":{"Circle":{"type":"object","properties":{"r":{"type":"number"}},"required":["r"]},"Square":{"type":"object","properties":{"side":{"type":"number"}},"required":["side"]}}}"##,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[
            &["json-schema:///#"],
            &["json-schema:///#/$defs/Circle"],
            &["json-schema:///#/$defs/Square"],
        ],
    );

    #[test]
    fn recorded_choice_of_a_ref_branch_names_its_target_variant() {
        let instance: Value = json!({"side": 2});
        let (schema, types) = REF_SHAPE_VALIDATORS.compiled().expect("compiles");
        let (_, choices) = schema.validate_recording_at(&types[0], &instance);
        let expected: Option<usize> = Some(1);
        let actual: Option<usize> = with_choices(choices, || {
            REF_SHAPE_VALIDATORS
                .recorded_variant(std::ptr::from_ref(&instance) as usize, 0, &[1, 2], &[])
                .map(|(position, _)| position)
        });
        assert_eq!(expected, actual);
    }

    /// A `oneOf` (type 0) whose first branch is a plain nullable `anyOf` of an object (type 1,
    /// the variant's entry) and `null`; the second branch is an array (type 2).
    static NULLABLE_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "json-schema:///",
            json: r#"{"oneOf":[{"anyOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},{"type":"null"}]},{"type":"array"}]}"#,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[
            &["json-schema:///#"],
            &["json-schema:///#/oneOf/0/anyOf/0"],
            &["json-schema:///#/oneOf/1"],
        ],
    );

    #[test]
    fn nullable_variant_matches_null_and_its_inner_type() {
        let candidates = |instance: Value| {
            outcome(NULLABLE_VALIDATORS.union_candidate(
                UnionMatch::OneOf,
                Some(0),
                &[1, 2],
                &[0],
                &instance,
            ))
        };
        let expected: [Result<usize, Outcome>; 3] = [Ok(0), Ok(0), Ok(1)];
        let actual: [Result<usize, Outcome>; 3] = [
            candidates(json!(null)),
            candidates(json!({"a": "x"})),
            candidates(json!([1])),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn recorded_choice_of_a_plain_nullable_branch_names_its_nullable_variant() {
        let record = |instance: &Value, nullable: &[usize]| {
            let (schema, types) = NULLABLE_VALIDATORS.compiled().expect("compiles");
            let (_, choices) = schema.validate_recording_at(&types[0], instance);
            with_choices(choices, || {
                NULLABLE_VALIDATORS.recorded_variant(
                    std::ptr::from_ref(instance) as usize,
                    0,
                    &[1, 2],
                    nullable,
                )
            })
            .map(|(position, _)| position)
        };
        let (object, array): (Value, Value) = (json!({"a": "x"}), json!([1]));
        let expected: [Option<usize>; 3] = [Some(0), Some(1), None];
        let actual: [Option<usize>; 3] = [
            record(&object, &[0]),
            record(&array, &[0]),
            record(&object, &[]),
        ];
        assert_eq!(expected, actual);
    }

    /// A union whose first branch is a union with a `$ref` back to it, in place: (type 0), its
    /// branches (1, 2). Validating `{"a": 1}` meets the outer union again inside its first branch.
    static IN_PLACE_LOOP_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "json-schema:///",
            json: r##"{"anyOf":[{"anyOf":[{"type":"string"},{"$ref":"#"}]},{"type":"object","properties":{"a":{"type":"integer"}},"required":["a"]}]}"##,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[
            &["json-schema:///#"],
            &["json-schema:///#/anyOf/0"],
            &["json-schema:///#/anyOf/1"],
        ],
    );

    #[test]
    fn union_that_chose_differently_inside_an_in_place_loop_records_no_choice() {
        let instance: Value = json!({"a": 1});
        let (schema, types) = IN_PLACE_LOOP_VALIDATORS.compiled().expect("compiles");
        let (_, choices) = schema.validate_recording_at(&types[0], &instance);
        let expected: Option<usize> = None;
        let actual: Option<usize> = with_choices(choices, || {
            IN_PLACE_LOOP_VALIDATORS
                .recorded_variant(std::ptr::from_ref(&instance) as usize, 0, &[1, 2], &[])
                .map(|(position, _)| position)
        });
        assert_eq!(expected, actual);
    }

    /// A parent whose schema allows any string name, and a `Name` newtype that needs five
    /// characters (see `tests/generated_macros.rs`): the trusted scope is observable.
    const TRUST: &str = r#"{"type":"object","properties":{"name":{"type":"string"}},"$defs":{"Name":{"type":"string","minLength":5}}}"#;

    static TRUST_VALIDATORS: TypeValidators<'static> = TypeValidators::new(
        None,
        &[EmbeddedDocument {
            uri: "json-schema:///",
            json: TRUST,
            kind: EmbeddedDocumentKind::Parsed(None),
        }],
        &[&["json-schema:///#"], &["json-schema:///#/$defs/Name"]],
    );

    #[test]
    fn trusted_scope_ends_with_its_deserialization() {
        let _ = TRUST_VALIDATORS.deserialize::<Value>(0, json!({"name": "ab"}));
        let expected: bool = false;
        let actual: bool = trusted();
        assert_eq!(expected, actual);
    }

    /// How many trusted scopes the thread is in, whether it has recorded choices, and how many
    /// unions it is reading.
    fn reading_state() -> (usize, bool, usize) {
        (
            TRUSTED.with(Cell::get),
            CHOICES.with(|cell: &RefCell<UnionChoices>| !cell.borrow().is_empty()),
            READING.with(|cell: &RefCell<Vec<Reading>>| cell.borrow().len()),
        )
    }

    /// Each inner read ends in another way: it reads, refuses the value, or panics.
    #[test]
    fn nested_read_gives_back_the_state_of_the_read_around_it() {
        let schema: Schema = Schema::try_from(
            r##"{"$dynamicAnchor":"T","anyOf":[{"$dynamicRef":"#U"},{"type":"array"}],"$defs":{"U":{"$dynamicAnchor":"U","type":"string"}}}"##,
        )
        .expect("valid schema");
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compiles");
        let instance: Value = json!([1]);
        let chosen = || -> UnionChoices {
            let mut choices: UnionChoices = UnionChoices::default();
            compiled.choose_in(compiled.root, &[], &instance, &mut choices);
            choices
        };
        let reading: Reading = Reading {
            union: (0, "Union"),
            value: 0,
            read: 0,
        };
        let inner = |read: fn() -> Result<(), serde_json::Error>| {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                read_accepted(&compiled, chosen(), || {
                    let _entered: Entered = reading.enter();
                    read()
                })
            }));
            reading_state()
        };
        let expected: Vec<(usize, bool, usize)> =
            vec![(1, true, 1), (1, true, 1), (1, true, 1), (0, false, 0)];
        let mut actual: Vec<(usize, bool, usize)> = with_choices(chosen(), || {
            read_trusted(|| {
                let _entered: Entered = reading.enter();
                vec![
                    inner(|| Ok(())),
                    inner(|| Err(serde_json::Error::custom("refused"))),
                    inner(|| panic!("a type's own `Deserialize` can panic")),
                ]
            })
        });
        actual.push(reading_state());
        assert_eq!(expected, actual);
    }

    #[test]
    fn union_mismatch_display_names_the_union() {
        let expected: String = "more than one variant of the oneOf union matched".to_string();
        let actual: String = TypeValidationError::UnionMismatch {
            kind: UnionMatch::OneOf,
            matched: 2,
        }
        .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_display_names_no_location_for_the_value_itself() {
        let expected: String =
            "expected string, got number\n/a: expected string, got number".to_string();
        let expected_string = |location: JsonPointer| {
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                location,
                JsonPointer::root(),
            )
        };
        let actual: String = TypeValidationError::Invalid(vec![
            expected_string(JsonPointer::root()),
            expected_string(JsonPointer::root().push("a")),
        ])
        .to_string();
        assert_eq!(expected, actual);
    }

    const BAD_PATTERN: &str = r#"{"pattern":"("}"#;

    fn bad_pattern_validators() -> TypeValidators<'static> {
        static DOCUMENTS: [EmbeddedDocument<'static>; 1] = [EmbeddedDocument {
            uri: "json-schema:///",
            json: BAD_PATTERN,
            kind: EmbeddedDocumentKind::Parsed(None),
        }];
        TypeValidators::new(None, &DOCUMENTS, &[&["json-schema:///#"]])
    }

    /// The compile error of [`BAD_PATTERN`], as displayed.
    fn bad_pattern_error() -> String {
        let schema: Schema = Schema::try_from(BAD_PATTERN).expect("valid schema");
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        CompiledSchema::new(&registry)
            .expect_err("invalid pattern")
            .to_string()
    }

    #[test]
    fn schema_that_does_not_compile_fails_check() {
        let validators: TypeValidators<'_> = bad_pattern_validators();
        let expected: Result<(), String> = Err(bad_pattern_error());
        let actual: Result<(), String> = validators.check().map_err(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_that_does_not_compile_makes_validate_a_schema_error() {
        let validators: TypeValidators<'_> = bad_pattern_validators();
        let expected: Result<(), Outcome> = Err(Outcome::Schema(bad_pattern_error()));
        let actual: Result<(), Outcome> = outcome(validators.validate(0, &json!("x")));
        assert_eq!(expected, actual);
    }

    #[test]
    fn schema_that_does_not_compile_makes_is_valid_false() {
        let validators: TypeValidators<'_> = bad_pattern_validators();
        let expected: bool = false;
        let actual: bool = validators.is_valid(0, &json!("x"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn unresolvable_type_uri_fails_check() {
        let documents: [EmbeddedDocument<'_>; 1] = [parsed("json-schema:///", "{}")];
        let types: [&[&str]; 1] = [&["json-schema:///#/$defs/Missing"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), String> = Err(
            "$ref \"json-schema:///#/$defs/Missing\" at root (\"json-schema:///#/$defs/Missing\") does not resolve: no such location"
                .to_string(),
        );
        let actual: Result<(), String> = validators.check().map_err(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn documents_with_invalid_json_fail_check_each() {
        let documents: [EmbeddedDocument<'_>; 3] = [
            parsed("json-schema:///", "{"),
            parsed("https://example.com/ok.json", "{}"),
            EmbeddedDocument {
                uri: "https://example.com/bad.json",
                json: "[",
                kind: EmbeddedDocumentKind::Loaded,
            },
        ];
        let types: [&[&str]; 1] = [&["json-schema:///#"]];
        let validators: TypeValidators<'_> = TypeValidators::new(None, &documents, &types);
        let expected: Result<(), String> = Err(
            "\"json-schema:///\": invalid JSON Schema: EOF while parsing an object at line 1 column 1\n\"https://example.com/bad.json\": invalid JSON Schema: EOF while parsing a list at line 1 column 1"
                .to_string(),
        );
        let actual: Result<(), String> = validators.check().map_err(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validators_are_usable_from_a_static() {
        static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
            None,
            &[EmbeddedDocument {
                uri: "json-schema:///",
                json: r#"{"type":"string"}"#,
                kind: EmbeddedDocumentKind::Parsed(None),
            }],
            &[&["json-schema:///#"]],
        );
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            VALIDATORS.is_valid(0, &json!("s")),
            VALIDATORS.is_valid(0, &json!(1)),
        );
        assert_eq!(expected, actual);
    }

    const NEWTYPES: &str = r#"{"$defs":{"name":{"type":"string","minLength":2},"even":{"type":"integer","multipleOf":2},"ratio":{"type":"number","maximum":1}}}"#;

    /// Validators over [`NEWTYPES`]: `name` (0), `even` (1), `ratio` (2).
    fn newtype_validators<'a>(documents: &'a [EmbeddedDocument<'static>]) -> TypeValidators<'a> {
        static TYPES: [&[&str]; 3] = [
            &["json-schema:///#/$defs/name"],
            &["json-schema:///#/$defs/even"],
            &["json-schema:///#/$defs/ratio"],
        ];
        TypeValidators::new(None, documents, &TYPES)
    }

    #[test]
    fn validate_newtype_gives_back_a_conforming_string() {
        let documents: [EmbeddedDocument<'static>; 1] = [parsed("json-schema:///", NEWTYPES)];
        let actual: Result<String, Outcome> =
            outcome(newtype_validators(&documents).validate_newtype(0, "Ada".to_string()));
        let expected: Result<String, Outcome> = Ok("Ada".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_newtype_gives_the_library_validator_errors_for_a_string() {
        let documents: [EmbeddedDocument<'static>; 1] = [parsed("json-schema:///", NEWTYPES)];
        let actual: Result<String, Outcome> =
            outcome(newtype_validators(&documents).validate_newtype(0, "A".to_string()));
        let expected: Result<String, Outcome> = Err(Outcome::Invalid(
            library_errors(r#"{"type":"string","minLength":2}"#, &json!("A")).expect_err("invalid"),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_newtype_gives_back_a_conforming_integer() {
        let documents: [EmbeddedDocument<'static>; 1] = [parsed("json-schema:///", NEWTYPES)];
        let actual: Result<u64, Outcome> =
            outcome(newtype_validators(&documents).validate_newtype(1, u64::MAX - 1));
        let expected: Result<u64, Outcome> = Ok(u64::MAX - 1);
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_newtype_rejects_a_non_conforming_integer() {
        let documents: [EmbeddedDocument<'static>; 1] = [parsed("json-schema:///", NEWTYPES)];
        let actual: Result<i8, Outcome> =
            outcome(newtype_validators(&documents).validate_newtype(1, -3_i8));
        let expected: Result<i8, Outcome> = Err(Outcome::Invalid(
            library_errors(r#"{"type":"integer","multipleOf":2}"#, &json!(-3))
                .expect_err("invalid"),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_newtype_rejects_a_non_conforming_float() {
        let documents: [EmbeddedDocument<'static>; 1] = [parsed("json-schema:///", NEWTYPES)];
        let actual: Result<f64, Outcome> =
            outcome(newtype_validators(&documents).validate_newtype(2, 1.5_f64));
        let expected: Result<f64, Outcome> = Err(Outcome::Invalid(
            library_errors(r#"{"type":"number","maximum":1}"#, &json!(1.5)).expect_err("invalid"),
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn validate_newtype_rejects_a_non_finite_float() {
        let documents: [EmbeddedDocument<'static>; 1] = [parsed("json-schema:///", NEWTYPES)];
        let actual: Result<f64, Outcome> =
            outcome(newtype_validators(&documents).validate_newtype(2, f64::NEG_INFINITY));
        let expected: Result<f64, Outcome> = Err(Outcome::NonFinite(f64::NEG_INFINITY));
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_finite_error_names_the_value() {
        let actual: String = TypeValidationError::NonFinite(f64::NAN).to_string();
        let expected: &str = "NaN is not a JSON number";
        assert_eq!(expected, actual);
    }
}
