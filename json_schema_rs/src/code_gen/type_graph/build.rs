//! Builds a [`TypeGraph`] from parsed schemas and their `$ref` registries.
//!
//! **Conjunctions.** A node is built from a *conjunction*: the set of schema objects an instance
//! must satisfy at once. A property schema, its `$ref` target (with its siblings in 2019-09 and
//! later) and every `allOf` branch are one conjunction, so `allOf` merging, `$ref` siblings and
//! `allOf` of a `$ref` are the same operation. Flattening follows `$ref` and `allOf` with a visited
//! set, so a circular `allOf` or `$ref` chain simply contributes each schema once, and a loop that
//! carries no keywords at all (`{"$ref": "#"}`) is an empty conjunction: any value.
//!
//! **Identity.** A conjunction's key is the sorted set of its schema objects (by address, with
//! the keywords already consumed), plus a type mask used to split nullable and multi-type
//! schemas. Each key gets one [`TypeId`], reserved before its node is built, so recursion
//! through `$ref` reaches an id that already exists and the walk terminates. The walk is an
//! explicit work queue: no recursion, whatever the schema depth.

use super::keywords::{Keywords, empty_schema};
use super::loops::{Loops, address};
use super::{
    Annotations, ArrayConstraints, Field, IntWidth, NameProposal, NameTier, Newtype,
    NumberConstraints, ObjectNode, SchemaRoots, StringConstraints, StringFormat, TypeGraph, TypeId,
    TypeNode, UnionKind, UnionNode, ValidationTarget, Variant,
};
use crate::code_gen::settings::{
    CodeGenSettings, CrateVersion, Discriminators, FormatTypes, ModelNameSource, ReadWriteOnly,
    UnknownCrates, UnknownProperties,
};
use crate::code_gen::{CodeGenError, CodeGenResult, CustomizationError};
use crate::error_list::ErrorList;
use crate::json_pointer::JsonPointer;
use crate::json_schema::{
    ContentMode, Dialect, FormatMode, IntegerSemantics, JsonSchema, JsonSchemaSettings, JsonType,
    Registry, Schema, SchemaRef, Scope, TypeSet,
};
use crate::number;
use crate::validator::content::{Content, ContentCodecs};
use crate::validator::format::Format;
use crate::validator::{CompiledSchema, MemberSummaries};
use serde_json::Value;
use std::cell::{OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::rc::Rc;

/// Keywords of a schema object a conjunct does not contribute (already expanded, or not
/// carried into a union's variants).
mod skip {
    pub(super) const REF: u8 = 1;
    pub(super) const ALL_OF: u8 = 1 << 1;
    pub(super) const ANNOTATIONS: u8 = 1 << 2;
    pub(super) const ANY_OF: u8 = 1 << 3;
    pub(super) const ONE_OF: u8 = 1 << 4;
    /// Set on a root that only wraps other schemas and is kept for its place in the dynamic
    /// scope ([`super::Builder::scope_keeper`]): it shapes nothing, and its node validates there
    /// alone.
    pub(super) const KEEPS_SCOPE: u8 = 1 << 5;
    /// Set on a schema whose union is consumed and leads back to it ([`super::Loops`]): it stays
    /// in the conjunction even when nothing else of it shapes the type, so that a union further
    /// on sees which schemas the value has passed ([`super::Builder::loop_union`]).
    pub(super) const ON_LOOP: u8 = 1 << 6;
}

/// One schema object of a conjunction.
#[derive(Debug, Clone)]
struct Conjunct<'r> {
    schema: &'r JsonSchema,
    /// The resource the schema is evaluated in.
    scope: Scope,
    /// JSON Pointer of the schema within its document.
    pointer: String,
    /// Keywords already consumed ([`skip`]).
    skip: u8,
}

impl Conjunct<'_> {
    fn key(&self) -> (usize, u8) {
        (std::ptr::from_ref(self.schema) as usize, self.skip)
    }

    fn skips(&self, bit: u8) -> bool {
        self.skip & bit != 0
    }
}

impl<'r> Conjunct<'r> {
    /// The keywords of the schema its dialect evaluates.
    fn keywords(&self, registry: &Registry<'_>) -> Keywords<'r> {
        Keywords::of(self.schema, registry.dialect(self.scope))
    }
}

/// A node to build: the seed conjuncts and the JSON types it may hold.
#[derive(Debug, Clone)]
struct Request<'r> {
    conjuncts: Vec<Conjunct<'r>>,
    mask: TypeSet,
}

/// The flattened conjunction of a request.
#[derive(Debug, Clone)]
struct Flat<'r> {
    /// Contributing conjuncts in discovery order (seed first).
    conjuncts: Vec<Conjunct<'r>>,
    /// Applied subschemas with nothing but annotations (an `allOf` branch such as
    /// `{"examples": [...]}`), which shape nothing but whose annotations apply: each with the
    /// number of conjuncts in `conjuncts` whose annotations apply that precede it in discovery
    /// order. Not part of the node's identity (see [`Builder::flatten`]).
    annotation_only: Vec<(usize, Conjunct<'r>)>,
    /// A `false` schema is part of the conjunction: nothing is valid.
    never: bool,
    /// The `$ref` target of each expanded `$ref`, as it joined the conjunction (whether or not
    /// it contributes). Not part of the node's identity: a target's own conjuncts are.
    refs: Rc<Refs<'r>>,
    /// The request's conjunct, when a request of one conjunct made a conjunction that answers a
    /// union on its loop ([`Builder::loop_union`]). Not part of the node's identity.
    seed: Option<Box<Conjunct<'r>>>,
    /// The conjunction answers a union on its loop.
    answers: bool,
}

impl Flat<'_> {
    /// The conjuncts' identities, whatever order they were found in.
    fn keys(&self) -> Vec<(usize, u8)> {
        conjunct_keys(&self.conjuncts)
    }
}

/// The identities of `conjuncts`, whatever order they were found in.
fn conjunct_keys(conjuncts: &[Conjunct<'_>]) -> Vec<(usize, u8)> {
    let mut keys: Vec<(usize, u8)> = conjuncts.iter().map(Conjunct::key).collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// The `$ref` targets of a conjunction in discovery order: its own, then those of `rest`. The
/// definitions of a `$ref` chain share their tails, so n of them hold n targets, not n²/2.
struct Refs<'r> {
    own: Vec<Conjunct<'r>>,
    rest: Option<Rc<Refs<'r>>>,
}

impl<'r> Refs<'r> {
    fn list(own: Vec<Conjunct<'r>>) -> Rc<Self> {
        Rc::new(Self { own, rest: None })
    }

    fn iter(&self) -> impl Iterator<Item = &Conjunct<'r>> {
        let mut next: Option<&Self> = Some(self);
        let mut own = [].iter();
        std::iter::from_fn(move || {
            loop {
                if let Some(c) = own.next() {
                    return Some(c);
                }
                let refs: &Self = next.take()?;
                own = refs.own.iter();
                next = refs.rest.as_deref();
            }
        })
    }
}

impl std::fmt::Debug for Refs<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Unlinks the tail one link at a time: dropping a long chain recursively would overflow the
/// stack.
impl Drop for Refs<'_> {
    fn drop(&mut self) {
        let mut rest: Option<Rc<Refs<'_>>> = self.rest.take();
        while let Some(link) = rest {
            rest = Rc::try_unwrap(link)
                .ok()
                .and_then(|mut refs| refs.rest.take());
        }
    }
}

/// A union on a loop as it is distributed ([`Builder::loop_union`]).
struct LoopUnion<'r> {
    /// The conjunction already answers the union: a variant without it comes last.
    answered: bool,
    /// See [`UnionLeaves::flattened`].
    flattened: bool,
    branches: Vec<LoopBranch<'r>>,
    /// How many branches `branches` was chosen from: the first index free for another.
    count: usize,
}

impl LoopUnion<'_> {
    /// Whether every branch the types allow is a variant, and nothing else is.
    fn is_as_written(&self) -> bool {
        !self.answered && !self.flattened
    }
}

/// A branch of a [`LoopUnion`] that is a variant.
struct LoopBranch<'r> {
    index: usize,
    conjunct: Conjunct<'r>,
    /// The types of the unions the branch was written in, when they rule out a type the
    /// conjunction admits.
    types: Option<TypeSet>,
    /// [`UnionLeaf::around`].
    around: Vec<Conjunct<'r>>,
}

/// The branches of a union ([`Builder::union_leaves`]).
struct UnionLeaves<'r> {
    /// A branch leads back to the union's owner. Without one, `list` stays empty.
    on_loop: bool,
    /// A branch was replaced by the branches of the union it was.
    flattened: bool,
    list: Vec<UnionLeaf<'r>>,
    count: usize,
}

/// The branches that leave a loop, each with the address of the loop's schema it is written in.
type LoopExits<'r> = Vec<(usize, UnionLeaf<'r>)>;

/// The variant that is the conjunction without an answered union: its index and the targets it
/// validates at.
type WithoutUnion = (usize, Vec<Option<ValidationTarget>>);

/// What the unions a variant's branch was read through add to it, by the branch's index.
#[derive(Default)]
struct Around<'r> {
    /// [`LoopBranch::types`].
    types: HashMap<usize, TypeSet>,
    /// [`LoopBranch::around`].
    conjuncts: HashMap<usize, Vec<Conjunct<'r>>>,
}

impl<'r> Around<'r> {
    /// The conjunct of the branch at `index`, after those around it.
    fn with(&self, index: usize, branch: &Conjunct<'r>) -> Vec<Conjunct<'r>> {
        let mut out: Vec<Conjunct<'r>> = self.conjuncts.get(&index).cloned().unwrap_or_default();
        out.push(branch.clone());
        out
    }
}

/// A branch that is only a union ([`Builder::only_a_union`]).
struct InnerUnion<'r> {
    owner: Conjunct<'r>,
    kind: UnionKind,
    /// The `type` written around the union.
    types: Option<TypeSet>,
    /// The schemas whose validation keywords stand beside the union, as the conjuncts they are
    /// once it is distributed.
    around: Vec<Conjunct<'r>>,
}

/// A branch of a union still to be read, with what the unions it was written in say beside it.
struct OpenBranch<'r> {
    index: usize,
    conjunct: Conjunct<'r>,
    types: TypeSet,
    around: Vec<Conjunct<'r>>,
}

struct UnionLeaf<'r> {
    /// Its position in the union: as written, or in the list when that is flattened.
    index: usize,
    conjunct: Conjunct<'r>,
    /// It leads back to the union's owner.
    on_loop: bool,
    /// [`Builder::shaping_schemas`] of the branch.
    shaping: Rc<HashSet<usize>>,
    /// The identity of its own conjunction.
    keys: Vec<(usize, u8)>,
    /// The types of the unions the branch was written in, and those it admits itself in them.
    outer: TypeSet,
    types: TypeSet,
    /// What the branch and `around` say about the types a value is read as.
    reads: ReadTypes,
    /// The validation keywords of the unions the branch was written in: conjuncts that hold
    /// beside it.
    around: Vec<Conjunct<'r>>,
}

impl<'r> UnionLeaf<'r> {
    /// The branch as a variant of a conjunction that admits `types`; `None` when it admits none
    /// of them.
    fn variant(&self, types: TypeSet) -> Option<LoopBranch<'r>> {
        if intersect_types(types, self.types).is_empty() {
            return None;
        }
        Some(LoopBranch {
            index: self.index,
            conjunct: self.conjunct.clone(),
            types: (!types.iter().all(|t| covers(self.outer, t))).then_some(self.outer),
            around: self.around.clone(),
        })
    }

    /// Whether the branch added to a conjunction that reads values as `beside` says is read as a
    /// type the conjunction alone is not.
    fn widens(&self, beside: ReadTypes) -> bool {
        let alone: TypeSet = beside.types();
        let mut both: ReadTypes = beside.join(self.reads);
        if self.outer != all_types() {
            both.declare(self.outer);
        }
        both.types().iter().any(|t| !covers(alone, t))
    }

    /// Whether every value `other` takes in a conjunction of `types` and the schemas `held` meets
    /// what the unions around this branch say.
    fn holds_for(&self, other: &UnionLeaf<'r>, types: TypeSet, held: &HashSet<usize>) -> bool {
        intersect_types(types, other.outer)
            .iter()
            .all(|t| covers(self.outer, t))
            && self.around.iter().all(|c| {
                held.contains(&address(c.schema))
                    || other
                        .around
                        .iter()
                        .any(|o| std::ptr::eq(o.schema, c.schema))
            })
    }
}

/// The types a conjunction is read as: those its `type`s admit; without one, those its other
/// keywords are about.
#[derive(Debug, Clone, Copy, Default)]
struct ReadTypes {
    declared: Option<TypeSet>,
    inferred: TypeSet,
    /// Some `format` stands in it, which says string when nothing else says a type.
    format: bool,
}

impl ReadTypes {
    fn of(conjuncts: &[Conjunct<'_>], registry: &Registry<'_>) -> ReadTypes {
        let mut out: ReadTypes = ReadTypes::default();
        for c in conjuncts {
            out.add(&c.keywords(registry));
        }
        out
    }

    fn declare(&mut self, types: TypeSet) {
        self.declared = Some(self.declared.map_or(types, |t| intersect_types(t, types)));
    }

    fn add(&mut self, s: &Keywords<'_>) {
        if let Some(types) = s.type_() {
            self.declare(types);
        }
        self.format |= s.format().is_some();
        if s.minimum().is_some()
            || s.maximum().is_some()
            || s.exclusive_minimum().is_some()
            || s.exclusive_maximum().is_some()
            || s.multiple_of().is_some()
        {
            self.inferred.insert(JsonType::Number);
        }
        if s.min_length().is_some() || s.max_length().is_some() || s.pattern().is_some() {
            self.inferred.insert(JsonType::String);
        }
        // Before draft 3, `additionalProperties` is also the schema of the items after an
        // `items` array.
        if s.items().is_some()
            || s.min_items().is_some()
            || s.max_items().is_some()
            || s.unique_items().is_some()
            || (s.dialect().before_draft3()
                && s.additional_properties().is_some()
                && s.raw("items").is_some_and(Value::is_array))
        {
            self.inferred.insert(JsonType::Array);
        }
        if s.has_entries("patternProperties")
            || !s.properties().is_empty()
            || s.required().is_some()
            || s.additional_properties().is_some()
        {
            self.inferred.insert(JsonType::Object);
        }
    }

    fn join(mut self, other: ReadTypes) -> ReadTypes {
        if let Some(types) = other.declared {
            self.declare(types);
        }
        self.inferred = other.inferred.iter().fold(self.inferred, TypeSet::with);
        self.format |= other.format;
        self
    }

    /// Whether no keyword says a type.
    fn is_silent(self) -> bool {
        self.declared.is_none() && self.inferred.is_empty() && !self.format
    }

    fn types(self) -> TypeSet {
        match self.declared {
            Some(types) => types,
            None if !self.inferred.is_empty() => self.inferred,
            None if self.format => TypeSet::from(JsonType::String),
            None => all_types(),
        }
    }
}

/// A conjunct as a memo key: its schema's address, its consumed keywords, its scope and its
/// pointer.
type ConjunctKey = (usize, u8, Scope, String);

fn conjunct_key(c: &Conjunct<'_>) -> ConjunctKey {
    let (address, skip): (usize, u8) = c.key();
    (address, skip, c.scope, c.pointer.clone())
}

/// The flattened conjunction of a conjunct that is not a seed (the end of a `$ref` chain), and
/// the conjuncts the walk visited.
#[derive(Debug)]
struct ChainEnd<'r> {
    flat: Flat<'r>,
    visited: HashSet<(usize, u8)>,
}

/// The flattened conjunction of a seed that is only a `$ref` ([`Builder::pure_ref_target`]):
/// its chain's end, with the chain's targets before the end's own.
#[derive(Debug)]
struct Chain<'r> {
    end: Rc<ChainEnd<'r>>,
    refs: Rc<Refs<'r>>,
}

impl<'r> Flat<'r> {
    /// The conjuncts whose annotations apply, in discovery order.
    fn annotation_sources(&self) -> Vec<&Conjunct<'r>> {
        let mut out: Vec<&Conjunct<'r>> =
            Vec::with_capacity(self.conjuncts.len() + self.annotation_only.len());
        let mut extra = self.annotation_only.iter().peekable();
        for (index, c) in self
            .conjuncts
            .iter()
            .filter(|c| !c.skips(skip::ANNOTATIONS))
            .enumerate()
        {
            while let Some((_, a)) = extra.next_if(|(before, _)| *before <= index) {
                out.push(a);
            }
            out.push(c);
        }
        out.extend(extra.map(|(_, a)| a));
        out
    }
}

/// Identity of a node: sorted conjunct keys plus the type mask.
type NodeKey = (Vec<(usize, u8)>, TypeSet, bool);

/// A name proposal a request carries to the node it creates: tier and text. The origin is the
/// request's pointer.
#[derive(Debug, Clone)]
struct Context {
    schema_index: usize,
    /// Where the request was made (for name ordering).
    origin: String,
    /// The property key (or derived text) the node is reached under, if any.
    key_name: Option<String>,
    /// The provisional name of the nearest named type the node is reached from (see
    /// [`NameProposal::qualifier`]).
    parent: Option<String>,
    /// Whether this is the root of a schema (proposes `Root`).
    is_root: bool,
    /// The `$defs` / `definitions` key of the node's conjunction when it is that definition's
    /// own (see [`Builder::own_definition`]); set by [`Builder::request`] for the node it builds.
    definition: Option<String>,
    /// What names the node when nothing else does: the `$defs` / `definitions` key it is
    /// requested as, or for the items of such a definition, the key's singular.
    spare: Option<Spare>,
}

/// A name taken only by a node with no other (see [`Context::spare`]).
#[derive(Debug, Clone)]
struct Spare {
    /// [`NameTier::SpareDefinition`] or [`NameTier::SpareItem`].
    tier: NameTier,
    text: String,
}

impl Context {
    /// The `$defs` / `definitions` key the node is named by, or is when nothing else names it.
    fn definition_key(&self) -> Option<Spare> {
        self.definition
            .clone()
            .map(|text| Spare {
                tier: NameTier::SpareDefinition,
                text,
            })
            .or_else(|| self.spare.clone())
    }

    /// The text of [`Context::spare`].
    fn spare_text(&self) -> Option<String> {
        self.spare.as_ref().map(|spare| spare.text.clone())
    }
}

/// Subschemas the typed model keeps raw that codegen types (`then`, `else` and the values of
/// `patternProperties`), parsed before the walk so they live as long as the registries, plus the
/// schemas codegen builds from them: for each schema with both `then` and `else`, the properties
/// both define merged as `{"anyOf": [then's, else's]}`, and for each schema whose keys it does
/// not name have two or more possible schemas, their `anyOf` (`unnamed_any_of`).
#[derive(Debug, Default)]
pub(crate) struct RawSubschemas {
    /// Parsed schemas, boxed so their addresses stay fixed while the list grows: nested raw
    /// values are found by address inside them.
    #[expect(clippy::vec_box, reason = "addresses of parsed schemas must not move")]
    parsed: Vec<Box<JsonSchema>>,
    /// Raw value address → index in `parsed`.
    index: HashMap<usize, usize>,
    /// (`then` index, `else` index, property key) → index in `parsed` of the merged property.
    merged: HashMap<(usize, usize, String), usize>,
    /// Schema address → index in `parsed` of the `anyOf` of the schemas its unnamed keys may
    /// take.
    unnamed_any_of: HashMap<usize, usize>,
}

/// A raw subschema object found in the walk: its address, a copy, the registry and the scope
/// (inside its own `$id`) it is evaluated in, and the keyword that holds it.
type Found<'a> = (usize, Value, &'a Registry<'a>, Scope, &'static str);

/// What a key a schema object does not name in `properties` must be valid against.
pub(crate) enum UnnamedKeys<'r> {
    /// Any value: a pattern or `additionalProperties` allows it unconstrained.
    Any,
    /// One of these schemas, each with the keyword path to it (`patternProperties` and the
    /// pattern, or `additionalProperties`); none means no such key is valid.
    OneOf(Vec<(&'r JsonSchema, [&'r str; 2])>),
}

impl RawSubschemas {
    /// Parses every `then` / `else` and `patternProperties` value reachable from `schemas` and
    /// the `$ref` targets of `registries` (`registries[i]` is `schemas[i]`'s), including those
    /// nested in other raw values, each in the dialect of the resource it sits in.
    pub(crate) fn collect<'a>(
        schemas: &[&'a Schema],
        registries: &'a [Registry<'a>],
        rust_types: bool,
    ) -> CodeGenResult<RawSubschemas> {
        let mut out: RawSubschemas = RawSubschemas::default();
        let mut found: Vec<Found<'a>> = Vec::new();
        for (schema, registry) in schemas.iter().zip(registries) {
            let mut stack: Vec<(&JsonSchema, Scope)> = Vec::new();
            if let Some(s) = schema.as_object() {
                stack.push((s, registry.enter(registry.root_scope(), s)));
            }
            for target in registry.ref_targets() {
                if let SchemaRef::Object(s) = target.schema {
                    stack.push((s, registry.enter(target.scope, s)));
                }
            }
            walk_raw(stack, registry, rust_types, &mut found);
        }
        // Parse each value, then find the raw values nested in it (their addresses are inside the
        // boxes).
        let mut parsed_in: Vec<(&'a Registry<'a>, Scope)> = Vec::new();
        let mut next: usize = 0;
        while next < found.len() {
            let (address, ref value, registry, scope, keyword) = found[next];
            next += 1;
            if out.index.contains_key(&address) {
                continue;
            }
            let parsed: Box<JsonSchema> = parse_raw(value, registry, scope, keyword)?;
            let index: usize = out.parsed.len();
            out.index.insert(address, index);
            out.parsed.push(parsed);
            parsed_in.push((registry, scope));
            let mut nested: Vec<Found<'a>> = Vec::new();
            walk_raw(
                vec![(out.parsed[index].as_ref(), scope)],
                registry,
                rust_types,
                &mut nested,
            );
            found.extend(nested);
        }
        // Build the merged schemas: every schema object the walk reaches, parsed ones included.
        let mut stack: Vec<(&JsonSchema, &'a Registry<'a>, Scope)> = Vec::new();
        for (schema, registry) in schemas.iter().zip(registries) {
            if let Some(s) = schema.as_object() {
                stack.push((s, registry, registry.enter(registry.root_scope(), s)));
            }
            for target in registry.ref_targets() {
                if let SchemaRef::Object(s) = target.schema {
                    stack.push((s, registry, registry.enter(target.scope, s)));
                }
            }
        }
        for (s, &(registry, scope)) in out.parsed.iter().zip(&parsed_in) {
            stack.push((s.as_ref(), registry, scope));
        }
        let mut children: Vec<&JsonSchema> = Vec::new();
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        let mut unnamed: Vec<(usize, JsonSchema)> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        while let Some((s, registry, scope)) = stack.pop() {
            if !seen.insert(std::ptr::from_ref(s) as usize) {
                continue;
            }
            push_typed_children(s, &mut children);
            for child in children.drain(..) {
                stack.push((child, registry, registry.enter(scope, child)));
            }
            if let (Some(t), Some(e)) = (out.position(s, "then"), out.position(s, "else")) {
                pairs.push((t, e));
            }
            if let Some(UnnamedKeys::OneOf(alternatives)) = out.unnamed_keys(s)
                && alternatives.len() >= 2
            {
                let any_of: JsonSchema = JsonSchema {
                    any_of: Some(
                        alternatives
                            .into_iter()
                            .map(|(a, _)| Schema::Object(Box::new(a.clone())))
                            .collect(),
                    ),
                    // In the draft's own form where the holder is read in a draft before 4,
                    // which has no `anyOf`.
                    forms_of: Some(registry.dialect(scope))
                        .filter(|dialect| dialect.strict_draft3())
                        .map(|dialect| dialect.spec_version),
                    ..Default::default()
                };
                unnamed.push((std::ptr::from_ref(s) as usize, any_of));
            }
        }
        for (address, any_of) in unnamed {
            out.unnamed_any_of.insert(address, out.parsed.len());
            out.parsed.push(Box::new(any_of));
        }
        out.merge_shared_properties(pairs);
        Ok(out)
    }

    /// Builds the `anyOf` of every property both schemas of a (`then` index, `else` index) pair
    /// define.
    fn merge_shared_properties(&mut self, mut pairs: Vec<(usize, usize)>) {
        pairs.sort_unstable();
        pairs.dedup();
        for (then_index, else_index) in pairs {
            let keys: Vec<String> = self.parsed[then_index]
                .properties
                .keys()
                .filter(|k| self.parsed[else_index].properties.contains_key(*k))
                .cloned()
                .collect();
            for key in keys {
                let merged: JsonSchema = JsonSchema {
                    any_of: Some(vec![
                        self.parsed[then_index].properties[&key].clone(),
                        self.parsed[else_index].properties[&key].clone(),
                    ]),
                    ..Default::default()
                };
                self.merged
                    .insert((then_index, else_index, key), self.parsed.len());
                self.parsed.push(Box::new(merged));
            }
        }
    }

    /// Index in `parsed` of `s`'s raw `keyword` (`then` / `else`) value.
    fn position(&self, s: &JsonSchema, keyword: &str) -> Option<usize> {
        let value: &Value = s.extensions.get(keyword)?;
        self.of_value(value)
    }

    /// Index in `parsed` of the raw schema object `value`.
    fn of_value(&self, value: &Value) -> Option<usize> {
        self.index
            .get(&(std::ptr::from_ref(value) as usize))
            .copied()
    }

    /// `s`'s parsed `keyword` (`then` / `else`) schema.
    fn get(&self, s: &JsonSchema, keyword: &str) -> Option<&JsonSchema> {
        self.position(s, keyword).map(|i| self.parsed[i].as_ref())
    }

    /// The merged schema for `key` defined in both `s`'s `then` and `else`.
    fn merged(&self, s: &JsonSchema, key: &str) -> Option<&JsonSchema> {
        let t: usize = self.position(s, "then")?;
        let e: usize = self.position(s, "else")?;
        self.merged
            .get(&(t, e, key.to_string()))
            .map(|&i| self.parsed[i].as_ref())
    }

    /// What the keys `s` does not name must be valid against, when `s` has `patternProperties`
    /// whose values were parsed (its dialect evaluates the keyword): a key a pattern matches
    /// against that pattern's schema (a `false` pattern allows no such key), any other key
    /// against `additionalProperties` (absent allows any value). `None` without patterns.
    pub(crate) fn unnamed_keys<'s>(&'s self, s: &'s JsonSchema) -> Option<UnnamedKeys<'s>> {
        let Some(Value::Object(patterns)) = s.extensions.get("patternProperties") else {
            return None;
        };
        if patterns.is_empty() {
            return None;
        }
        let mut alternatives: Vec<(&'s JsonSchema, [&'s str; 2])> = Vec::new();
        for (pattern, value) in patterns {
            match value {
                Value::Bool(false) => {}
                Value::Object(_) => {
                    let parsed: &JsonSchema = self.parsed[self.of_value(value)?].as_ref();
                    if accepts_any_value(parsed) {
                        return Some(UnnamedKeys::Any);
                    }
                    alternatives.push((parsed, ["patternProperties", pattern.as_str()]));
                }
                _ => return Some(UnnamedKeys::Any),
            }
        }
        match &s.additional_properties {
            None | Some(Schema::Bool(true)) => return Some(UnnamedKeys::Any),
            Some(Schema::Bool(false)) => {}
            Some(Schema::Object(a)) if accepts_any_value(a) => return Some(UnnamedKeys::Any),
            Some(Schema::Object(a)) => alternatives.push((a, ["additionalProperties", ""])),
        }
        Some(UnnamedKeys::OneOf(alternatives))
    }

    /// The `anyOf` of the schemas `s`'s unnamed keys may take, when there are two or more.
    fn unnamed_any_of(&self, s: &JsonSchema) -> Option<&JsonSchema> {
        self.unnamed_any_of
            .get(&(std::ptr::from_ref(s) as usize))
            .map(|&i| self.parsed[i].as_ref())
    }
}

/// Whether `s` holds nothing but annotations, so every value is valid against it (`{}`). Any other
/// keyword counts as a constraint, whether or not the dialect defines it: a schema taken as
/// constrained still gets a faithful type, only a wider one than needed.
fn accepts_any_value(s: &JsonSchema) -> bool {
    let keywords: Keywords<'_> = Keywords::of(s, Dialect::default());
    keywords.multiple_of().is_none()
        && !contributes(&keywords, 0)
        && s.extensions
            .keys()
            .all(|key| ANNOTATION_KEYWORDS.contains(&key.as_str()))
}

/// Walks the typed subschema objects from `stack` (each with its scope), queueing the raw
/// subschema objects codegen types where the dialect evaluates their keyword, and with
/// `rust_types` the schema objects of each `x-rust-type`'s `parameters`.
fn walk_raw<'a>(
    mut stack: Vec<(&JsonSchema, Scope)>,
    registry: &'a Registry<'a>,
    rust_types: bool,
    found: &mut Vec<Found<'a>>,
) {
    let mut children: Vec<&JsonSchema> = Vec::new();
    while let Some((s, scope)) = stack.pop() {
        push_typed_children(s, &mut children);
        stack.extend(children.drain(..).map(|c| (c, registry.enter(scope, c))));
        let keywords: Keywords<'_> = Keywords::of(s, registry.dialect(scope));
        let mut queue = |keyword: &'static str, value: &Value| {
            if let Value::Object(map) = value {
                found.push((
                    std::ptr::from_ref(value) as usize,
                    value.clone(),
                    registry,
                    registry.enter_raw(scope, map),
                    keyword,
                ));
            }
        };
        for keyword in ["then", "else"] {
            if has_if(&keywords)
                && let Some(value) = keywords.raw(keyword)
            {
                queue(keyword, value);
            }
        }
        if let Some(Value::Object(patterns)) = keywords.raw("patternProperties") {
            patterns
                .values()
                .for_each(|value| queue("patternProperties", value));
        }
        if rust_types
            && let Some(Value::Array(parameters)) = s
                .extensions
                .get(RUST_TYPE)
                .and_then(|extension| extension.get("parameters"))
        {
            for value in parameters {
                queue(RUST_TYPE, value);
            }
        }
    }
}

/// Whether `s` has `if`. Without it, `then` and `else` are ignored ([2020-12 core
/// §10.2.2.2](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-01.html#section-10.2.2.2)),
/// as in the validator, so they neither shape the type nor are parsed.
fn has_if(s: &Keywords<'_>) -> bool {
    s.raw("if").is_some()
}

/// The extension naming a subschema's type in an existing crate (see
/// [`CodeGenSettings::crates`]).
const RUST_TYPE: &str = "x-rust-type";

/// An `x-rust-type` value, without its `parameters` (read in place: their raw values are found
/// by address).
#[derive(serde::Deserialize)]
struct RustTypeExtension {
    #[serde(rename = "crate")]
    crate_name: String,
    version: String,
    path: String,
}

/// Parses a raw subschema object ([`walk_raw`] queues only objects) that `keyword` holds: in the
/// dialect of `scope`, the resource it is in or opens, and each resource embedded in it in its
/// own, with the dialect settings its document was parsed with.
fn parse_raw(
    value: &Value,
    registry: &Registry<'_>,
    scope: Scope,
    keyword: &str,
) -> CodeGenResult<Box<JsonSchema>> {
    let invalid = |reason: String| CodeGenError::InvalidSubschema {
        reason: format!("in \"{keyword}\": {reason}"),
    };
    let settings: JsonSchemaSettings =
        JsonSchemaSettings::from_dialect_settings(registry.dialect_settings(scope));
    let parsed: Schema =
        Schema::new_from_serde_value_in_dialect(value, registry.dialect(scope), &settings)
            .map_err(|errors| invalid(errors.to_string()))?;
    parsed
        .into_box()
        .map_err(|value| invalid(format!("expected a schema object, found `{value}`")))
}

/// Pushes the typed subschema objects of `s` (every position the model types).
fn push_typed_children<'a>(s: &'a JsonSchema, stack: &mut Vec<&'a JsonSchema>) {
    let maps = [s.defs.as_ref(), s.definitions.as_ref()];
    for map in maps.into_iter().flatten() {
        stack.extend(map.values().filter_map(Schema::as_object));
    }
    stack.extend(s.properties.values().filter_map(Schema::as_object));
    stack.extend(s.additional_properties.iter().filter_map(Schema::as_object));
    stack.extend(s.items.iter().filter_map(Schema::as_object));
    for list in [&s.all_of, &s.any_of, &s.one_of].into_iter().flatten() {
        stack.extend(list.iter().filter_map(Schema::as_object));
    }
}

/// Prefix of the pointer of a conjunct whose schema codegen built (the `anyOf` of a property
/// both `then` and `else` define, or of the schemas a key the schema does not name may take),
/// which sits at no location in any document. It is not a JSON Pointer, nor is any pointer built
/// from it, so neither the node nor its children get a validation target: the parent's own
/// validation checks the value.
const BUILT: &str = "#built";

/// Appends a JSON Pointer token (RFC 6901 escaped) to `pointer`.
fn pointer_push(pointer: &str, token: &str) -> String {
    let escaped: String = token.replace('~', "~0").replace('/', "~1");
    format!("{pointer}/{escaped}")
}

/// Builds the type graph for `schemas`; `registries[i]` is `schemas[i]`'s registry.
pub(crate) fn build<'r>(
    schemas: &[&'r Schema],
    registries: &'r [Registry<'r>],
    raw: &'r RawSubschemas,
    settings: &CodeGenSettings,
) -> CodeGenResult<(TypeGraph, TargetSources<'r>)> {
    let mut graph: TypeGraph = TypeGraph::default();
    let mut sources: TargetSources<'r> = HashMap::new();
    let mut memo: HashMap<(usize, NodeKey), TypeId> = HashMap::new();
    let conversions: Vec<(Value, &str)> = conversion_keys(settings)?;
    let mut problems: Vec<CustomizationError> = Vec::new();
    let classes: Vec<usize> = if settings.validates() && registries.len() > 1 {
        registry_classes(registries)
    } else {
        (0..registries.len()).collect()
    };
    for (index, (schema, registry)) in schemas.iter().zip(registries).enumerate() {
        let mut builder: Builder<'_, '_> = Builder {
            graph: &mut graph,
            sources: &mut sources,
            memo: &mut memo,
            registry,
            document_root: root_object(schema),
            raw,
            settings,
            conversions: &conversions,
            rust_types: settings.honours_rust_types(),
            problems: &mut problems,
            schema_index: index,
            class: classes[index],
            queue: Vec::new(),
            chains: RefCell::new(HashMap::new()),
            chain_ends: RefCell::new(HashMap::new()),
            members: MemberSummaries::default(),
            dynamic_anchors: OnceCell::new(),
            loops: RefCell::new(Loops::default()),
            shaping: RefCell::new(HashMap::new()),
            union_leaves: RefCell::new(HashMap::new()),
            loop_exits: RefCell::new(HashMap::new()),
            plain_nullable: None,
        };
        let roots: SchemaRoots = builder.build_schema().map_err(|e| CodeGenError::Batch {
            index,
            source: Box::new(e),
        })?;
        graph.schemas.push(roots);
    }
    let mut seen: HashSet<CustomizationError> = HashSet::new();
    problems.retain(|p| seen.insert(p.clone()));
    if let Some(problems) = ErrorList::from_vec(problems) {
        return Err(CodeGenError::Customization(problems));
    }
    sources.retain(|id, _| graph.targets[id.index()].is_some());
    Ok((graph, sources))
}

/// The top-level keywords a [`TypeConversion`](crate::TypeConversion) match ignores.
const CONVERSION_IGNORED: [&str; 8] = [
    "title",
    "description",
    "$comment",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
];

/// `schema` serialized as the parser models it, without its top-level annotations: what a
/// [`TypeConversion`](crate::TypeConversion) compares.
fn conversion_key(schema: &JsonSchema) -> Value {
    // Unchecked: a conversion schema was parsed, and an input schema went through its
    // registry, so both nest within the limit.
    let mut value: Value = crate::json_schema::to_value_as_modelled(schema).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        for key in CONVERSION_IGNORED {
            map.remove(key);
        }
    }
    value
}

/// `key` with `"null"` taken out of its `type` array (a single remaining type as a string), or
/// `None` when its `type` is not an array of `"null"` and at least one other type.
fn without_null_type(mut key: Value) -> Option<Value> {
    let ty: &mut Value = key.get_mut("type")?;
    let Value::Array(types) = ty else {
        return None;
    };
    let before: usize = types.len();
    types.retain(|t: &Value| t != "null");
    if types.len() == before || types.is_empty() {
        return None;
    }
    if let [single] = types.as_slice() {
        *ty = single.clone();
    }
    Some(key)
}

/// Each of [`CodeGenSettings::conversions`] as its [`conversion_key`] and Rust type; a schema that
/// does not parse, or a type that is not a Rust path, is an error.
fn conversion_keys(settings: &CodeGenSettings) -> CodeGenResult<Vec<(Value, &str)>> {
    let mut problems: Vec<CustomizationError> = Vec::new();
    let mut out: Vec<(Value, &str)> = Vec::new();
    for conversion in &settings.conversions {
        if !crate::code_gen::rust_backend::is_rust_type(&conversion.rust_type) {
            problems.push(CustomizationError::InvalidConversionType {
                rust_type: conversion.rust_type.clone(),
            });
        }
        match Schema::new_from_serde_value(&conversion.schema, &JsonSchemaSettings::default()) {
            Ok(Schema::Object(ref schema)) => {
                out.push((conversion_key(schema), conversion.rust_type.as_str()));
            }
            Ok(Schema::Bool(_)) => problems.push(CustomizationError::BooleanConversionSchema {
                schema: conversion.schema.to_string(),
            }),
            Err(e) => problems.push(CustomizationError::InvalidConversionSchema {
                schema: conversion.schema.to_string(),
                reason: e.to_string(),
            }),
        }
    }
    match ErrorList::from_vec(problems) {
        None => Ok(out),
        Some(problems) => Err(CodeGenError::Customization(problems)),
    }
}

/// Per node with a validation target, the schema objects of its target (each with the scope it
/// is evaluated in), in the order of its URIs: what codegen compiles to compare validation
/// without resolving the URIs again.
pub(crate) type TargetSources<'r> = HashMap<TypeId, Vec<(&'r JsonSchema, Scope)>>;

/// Per input, the first input whose registry holds the same documents (see
/// [`ValidationTarget::class`]): what lets identical inputs without a URI share their types.
fn registry_classes(registries: &[Registry<'_>]) -> Vec<usize> {
    let mut first: HashMap<String, usize> = HashMap::new();
    registries
        .iter()
        .enumerate()
        .map(|(index, registry)| {
            let mut content: String = String::new();
            for document in registry.embeddable_documents() {
                let json: String = match document.schema {
                    SchemaRef::Bool(b) => b.to_string(),
                    SchemaRef::Object(o) => serde_json::to_string(o).unwrap_or_default(),
                };
                let settings = document.schema.as_object().map(|o| o.dialect_settings);
                let _ = write!(
                    content,
                    "{:?} {settings:?} {}:{} {}:{json}",
                    document.kind,
                    document.uri.len(),
                    document.uri,
                    json.len(),
                );
            }
            *first.entry(content).or_insert(index)
        })
        .collect()
}

struct Builder<'g, 'r> {
    graph: &'g mut TypeGraph,
    /// See [`TargetSources`].
    sources: &'g mut TargetSources<'r>,
    memo: &'g mut HashMap<(usize, NodeKey), TypeId>,
    registry: &'r Registry<'r>,
    /// The document's root schema.
    document_root: &'r JsonSchema,
    raw: &'r RawSubschemas,
    settings: &'g CodeGenSettings,
    /// [`CodeGenSettings::conversions`] as [`conversion_keys`] gives them.
    conversions: &'g [(Value, &'g str)],
    /// See [`CodeGenSettings::honours_rust_types`].
    rust_types: bool,
    /// Problems with the schemas' `x-rust-type`s, reported together once every input is built.
    problems: &'g mut Vec<CustomizationError>,
    schema_index: usize,
    /// See [`ValidationTarget::class`].
    class: usize,
    /// Reserved ids still to build.
    queue: Vec<(TypeId, Flat<'r>, TypeSet, Context)>,
    /// [`Builder::ref_chain`] of each seed that is only a `$ref`; `None` where the chain loops
    /// back through it.
    chains: RefCell<HashMap<ConjunctKey, Option<Rc<Chain<'r>>>>>,
    /// The end of each `$ref` chain, flattened once.
    chain_ends: RefCell<HashMap<ConjunctKey, Rc<ChainEnd<'r>>>>,
    /// What the member schemas of drafts 0 to 2 say of their object.
    members: MemberSummaries,
    /// [`Registry::any_resource_may_redirect_dynamic_references`], asked once.
    dynamic_anchors: OnceCell<bool>,
    /// The loops of schemas at one value.
    loops: RefCell<Loops>,
    /// Schema address → [`Builder::shaping_schemas`].
    shaping: RefCell<HashMap<usize, Rc<HashSet<usize>>>>,
    /// Schema address, scope and [`skip`] bit of a union → [`Builder::union_leaves`].
    union_leaves: RefCell<HashMap<(usize, Scope, u8), Rc<UnionLeaves<'r>>>>,
    /// Loop → [`Builder::loop_exits`].
    loop_exits: RefCell<HashMap<usize, Rc<LoopExits<'r>>>>,
    /// The inner node of the node being built when it is a plain nullable union's `Option`
    /// (see [`TypeGraph::plain_nullables`]).
    plain_nullable: Option<TypeId>,
}

impl<'r> Builder<'_, 'r> {
    fn build_schema(&mut self) -> CodeGenResult<SchemaRoots> {
        let schema: &'r JsonSchema = self.document_root;
        let root_scope: Scope = self.registry.enter(self.registry.root_scope(), schema);
        let root_conjunct: Conjunct<'r> = Conjunct {
            schema,
            scope: root_scope,
            pointer: String::new(),
            skip: 0,
        };
        let root: TypeId = self.request(
            Request {
                conjuncts: vec![root_conjunct],
                mask: all_types(),
            },
            &Context {
                schema_index: self.schema_index,
                origin: String::new(),
                key_name: None,
                parent: None,
                is_root: true,
                definition: None,
                spare: None,
            },
        )?;
        let mut definitions: Vec<(String, TypeId)> = Vec::new();
        for (container, map) in [
            ("$defs", &schema.defs),
            ("definitions", &schema.definitions),
        ] {
            let Some(map) = map else { continue };
            for (key, def) in map {
                let Schema::Object(def) = def else { continue };
                let pointer: String = pointer_push(&pointer_push("", container), key);
                let conjunct: Conjunct<'r> = Conjunct {
                    schema: def,
                    scope: self.registry.enter(root_scope, def),
                    pointer: pointer.clone(),
                    skip: 0,
                };
                let id: TypeId = self.request(
                    Request {
                        conjuncts: vec![conjunct],
                        mask: all_types(),
                    },
                    &Context {
                        schema_index: self.schema_index,
                        origin: pointer,
                        key_name: None,
                        parent: None,
                        is_root: false,
                        definition: None,
                        spare: Some(Spare {
                            tier: NameTier::SpareDefinition,
                            text: key.clone(),
                        }),
                    },
                )?;
                definitions.push((key.clone(), id));
            }
        }
        while let Some((id, flat, mask, context)) = self.queue.pop() {
            self.plain_nullable = None;
            let node: TypeNode = self.build_node(&flat, mask, &context)?;
            if let TypeNode::Option(inner) = node
                && self.plain_nullable == Some(inner)
            {
                self.graph.plain_nullables.insert(id);
            }
            if self.settings.constrained_newtypes && self.graph.targets[id.index()].is_some() {
                self.graph.newtypes[id.index()] = self.newtype(&flat, mask, &node).map(Box::new);
            }
            // Without self-validating types only newtypes validate: other nodes keep the
            // identity they have without a target.
            if !self.settings.self_validating && self.graph.newtypes[id.index()].is_none() {
                self.graph.targets[id.index()] = None;
            }
            self.graph.nodes[id.index()] = node;
        }
        Ok(SchemaRoots { root, definitions })
    }

    /// The id for `request`: an existing node with the same conjunction, or a reserved one queued
    /// for building. Records `context`'s name proposals on it.
    fn request(&mut self, request: Request<'r>, context: &Context) -> CodeGenResult<TypeId> {
        let seed: Option<Conjunct<'r>> = match request.conjuncts.as_slice() {
            [seed] if context.is_root && self.settings.validates() => Some(seed.clone()),
            _ => None,
        };
        let mut flat: Flat<'r> = self.flatten(request.conjuncts)?;
        if let Some(keeper) = seed.and_then(|seed| self.scope_keeper(&seed, &flat)) {
            for (before, _) in &mut flat.annotation_only {
                *before += usize::from(!keeper.skips(skip::ANNOTATIONS));
            }
            flat.conjuncts.insert(0, keeper);
        }
        let key: NodeKey = (flat.keys(), request.mask, flat.never);
        let id: TypeId = if let Some(&id) = self.memo.get(&(self.schema_index, key.clone())) {
            id
        } else {
            let id: TypeId = self.graph.push(TypeNode::Pending);
            self.memo.insert((self.schema_index, key), id);
            if self.settings.validates()
                && let Some((target, sources)) = self.validation_target(&flat)
            {
                self.graph.targets[id.index()] = Some(target);
                self.sources.insert(id, sources);
            }
            if self.settings.schema_defaults {
                self.graph.default_targets[id.index()] =
                    self.validation_target(&flat).map(|(target, _)| target);
            }
            let context: Context = Context {
                definition: self.own_definition(&flat, context)?,
                ..context.clone()
            };
            self.add_intrinsic_proposals(id, &flat, &context);
            self.queue.push((id, flat, request.mask, context));
            id
        };
        self.add_context_proposals(id, context);
        Ok(id)
    }

    /// Where `flat` writes the `enum` / `const` number whose text is `number`, as a URI with the
    /// JSON Pointer to the number itself (`json-schema:///#/properties/p/enum/1`): the first
    /// conjunct that holds it. `None` when only a conjunct without a location ([`BUILT`]) does.
    fn number_location(&self, flat: &Flat<'r>, number: &str) -> Option<String> {
        for c in &flat.conjuncts {
            let s: Keywords<'r> = c.keywords(self.registry);
            let keywords = [
                ("enum", s.enum_values().cloned().map(Value::Array)),
                ("const", s.const_value().cloned()),
            ];
            for (keyword, value) in keywords {
                let Some(value) = value else { continue };
                let Some(path) = number_path(&value, number) else {
                    continue;
                };
                let Ok(pointer) = JsonPointer::try_from(c.pointer.as_str()) else {
                    continue;
                };
                let segments: Vec<String> = pointer
                    .segments()
                    .map(str::to_string)
                    .chain(std::iter::once(keyword.to_string()))
                    .chain(path)
                    .collect();
                if let Some(uri) = self.registry.written_location_uri(c.scope, &segments) {
                    return Some(uri);
                }
            }
        }
        None
    }

    /// The schema locations an instance of `flat`'s node must satisfy (see
    /// [`ValidationTarget`]). A conjunct reached directly through `$ref`, `allOf` (or a one-entry
    /// `anyOf` / `oneOf` flattened into the conjunction) from an earlier conjunct is left out:
    /// validating the earlier one validates it. Conjuncts come in discovery order, so in a
    /// cycle the first one stays. `None` for an empty conjunction (any value) or when a conjunct
    /// has no location (its pointer starts with [`BUILT`]).
    ///
    /// When a resource of the registry can redirect a dynamic reference, a conjunct reached from
    /// an earlier one through schemas that are not conjuncts is left out too: read on its own it
    /// would lose the resources those schemas are in, and could reject what the earlier one
    /// accepts. That is asked once per document, not per conjunction: where no dynamic reference
    /// is below, the second check is only redundant, and finding out walks everything below.
    fn validation_target(
        &self,
        flat: &Flat<'r>,
    ) -> Option<(ValidationTarget, Vec<(&'r JsonSchema, Scope)>)> {
        if let Some(keeper) = flat
            .conjuncts
            .first()
            .filter(|c| c.skips(skip::KEEPS_SCOPE))
        {
            let uri: String = self.registry.resource_uri(keeper.scope)?;
            let target: ValidationTarget = ValidationTarget {
                schema: self.schema_index,
                local: uri.starts_with("json-schema:"),
                uris: vec![uri],
                class: self.class,
            };
            return Some((target, vec![(self.document_root, keeper.scope)]));
        }
        if let Some(definition) = self.answering_definition(flat) {
            return self.conjunct_targets(std::slice::from_ref(definition), false);
        }
        self.targets_of(&flat.conjuncts)
    }

    /// The schema whose conjunction `flat` is, when `flat` answers a union on its loop: the
    /// child of a base that names it. The loop has to be entered there, as a `$ref` to the
    /// child does: entered at the base, the child would still be a branch of the base's union,
    /// and a `oneOf` could count it as well as the branch the value satisfies.
    fn answering_definition<'f>(&self, flat: &'f Flat<'r>) -> Option<&'f Conjunct<'r>> {
        if !flat.answers {
            return None;
        }
        let keys: Vec<(usize, u8)> = flat.keys();
        flat.seed
            .iter()
            .map(|seed| &**seed)
            .chain(flat.refs.iter())
            .find(|candidate| {
                let alone: Conjunct<'r> = Conjunct {
                    skip: 0,
                    ..(*candidate).clone()
                };
                self.flatten(vec![alone])
                    .is_ok_and(|own| own.answers && own.keys() == keys)
            })
    }

    /// [`Builder::validation_target`] of the conjunction of `conjuncts`.
    fn targets_of(
        &self,
        conjuncts: &[Conjunct<'r>],
    ) -> Option<(ValidationTarget, Vec<(&'r JsonSchema, Scope)>)> {
        let through: bool = conjuncts.len() > 1
            && *self
                .dynamic_anchors
                .get_or_init(|| self.registry.any_resource_may_redirect_dynamic_references());
        self.conjunct_targets(conjuncts, through)
    }

    /// [`Builder::validation_target`] of a conjunction without a scope keeper. A conjunct counts
    /// as reached from an earlier one directly, or with `through` also through schemas that are
    /// not conjuncts.
    fn conjunct_targets(
        &self,
        conjuncts: &[Conjunct<'r>],
        through: bool,
    ) -> Option<(ValidationTarget, Vec<(&'r JsonSchema, Scope)>)> {
        if conjuncts.is_empty() {
            return None;
        }
        let mut reached: HashSet<usize> = HashSet::new();
        let mut uris: Vec<String> = Vec::new();
        let mut sources: Vec<(&'r JsonSchema, Scope)> = Vec::new();
        let mut local: bool = false;
        let kept: HashSet<usize> = conjuncts
            .iter()
            .filter(|_| through)
            .map(|c| address(c.schema))
            .collect();
        for c in conjuncts {
            if !reached.contains(&address(c.schema)) {
                let pointer: JsonPointer = JsonPointer::try_from(c.pointer.as_str()).ok()?;
                let segments: Vec<String> = pointer.segments().map(str::to_string).collect();
                let uri: String = self.registry.written_location_uri(c.scope, &segments)?;
                local |= uri.starts_with("json-schema:");
                uris.push(uri);
                sources.push((c.schema, c.scope));
            }
            let mut from: Vec<(&'r JsonSchema, Scope)> = vec![(c.schema, c.scope)];
            while let Some((s, scope)) = from.pop() {
                for (applied, scope) in self.applied_in_place(s, scope) {
                    let first: bool = reached.insert(address(applied));
                    if through && first && !kept.contains(&address(applied)) {
                        from.push((applied, scope));
                    }
                }
            }
        }
        Some((
            ValidationTarget {
                schema: self.schema_index,
                uris,
                local,
                class: self.class,
            },
            sources,
        ))
    }

    /// The schema objects `s` (evaluated in `scope`) applies to the same instance through `$ref`,
    /// `allOf` and the one-entry `anyOf` / `oneOf` flattened into the conjunction, each with its
    /// scope: those [`Builder::walk`] follows.
    fn applied_in_place(&self, s: &'r JsonSchema, scope: Scope) -> Vec<(&'r JsonSchema, Scope)> {
        let keywords: Keywords<'r> = Keywords::of(s, self.registry.dialect(scope));
        let mut out: Vec<(&'r JsonSchema, Scope)> = Vec::new();
        if let Some(ref_str) = keywords.ref_()
            && let Ok(resolved) = self.registry.resolve(scope, ref_str)
            && let SchemaRef::Object(target) = resolved.schema
        {
            out.push((target, self.registry.enter(resolved.scope, target)));
        }
        let single_entries = [keywords.any_of(), keywords.one_of()]
            .into_iter()
            .filter(|_| self.settings.flatten_single_entry_combinators)
            .filter_map(|list| match list {
                Some(entry @ [_]) => Some(entry),
                _ => None,
            })
            .flatten();
        for branch in keywords
            .all_of()
            .into_iter()
            .flatten()
            .chain(single_entries)
        {
            if let Schema::Object(b) = branch {
                out.push((b, self.registry.enter(scope, b)));
            }
        }
        out
    }

    /// The conjunct to put before those of `flat`, the conjunction of the root `seed`, so that
    /// its node validates at the root, or `None` when validating at the conjuncts gives the same
    /// verdict.
    ///
    /// A root that only wraps `$ref` or `allOf` is no conjunct, so its node validates at the
    /// schemas it names, and shares their node. But the dynamic scope holds every resource
    /// evaluation went through: validating there leaves out the resources of the root and of the
    /// wrappers between, and a `$dynamicRef` or `$recursiveRef` below that one of them redirects
    /// goes elsewhere. Then the root gets a node of its own that validates where it is.
    fn scope_keeper(&self, seed: &Conjunct<'r>, flat: &Flat<'r>) -> Option<Conjunct<'r>> {
        let kept: HashSet<usize> = flat.conjuncts.iter().map(|c| address(c.schema)).collect();
        if flat.never
            || kept.is_empty()
            || kept.contains(&address(seed.schema))
            || self.converts(flat)
        {
            return None;
        }
        // The resources of the wrappers evaluation goes through before it reaches a conjunct,
        // and those of the conjuncts it reaches from them.
        let mut wrappers: BTreeSet<Scope> = BTreeSet::new();
        let mut entered: BTreeSet<Scope> = BTreeSet::new();
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<(&'r JsonSchema, Scope)> = vec![(seed.schema, seed.scope)];
        while let Some((s, scope)) = stack.pop() {
            if !visited.insert(address(s)) {
                continue;
            }
            if kept.contains(&address(s)) {
                entered.insert(scope);
                continue;
            }
            wrappers.insert(scope);
            stack.extend(self.applied_in_place(s, scope));
        }
        wrappers.retain(|wrapper| {
            entered.iter().any(|scope| scope != wrapper)
                && self.registry.may_redirect_dynamic_references(*wrapper)
        });
        if wrappers.is_empty() {
            return None;
        }
        // A schema that does not compile is reported where it is embedded.
        let Ok((compiled, _)) =
            CompiledSchema::with_schema_entries(self.registry, &[vec![(seed.schema, seed.scope)]])
        else {
            return None;
        };
        let redirects = |scope: &Scope| {
            compiled.dynamic_anchors.contains_key(scope)
                || compiled.recursive_anchors.contains_key(scope)
        };
        if !wrappers.iter().any(redirects) {
            return None;
        }
        let consumed: u8 = skip::REF | skip::ALL_OF | skip::ANY_OF | skip::ONE_OF;
        // Siblings its draft ignores beside a `$ref` neither shape nor describe the type.
        Some(if seed.keywords(self.registry).siblings() {
            Conjunct {
                skip: consumed | skip::KEEPS_SCOPE,
                ..seed.clone()
            }
        } else {
            Conjunct {
                schema: empty_schema(),
                skip: consumed | skip::KEEPS_SCOPE | skip::ANNOTATIONS,
                ..seed.clone()
            }
        })
    }

    /// The `$defs` / `definitions` key of `flat`'s first schema when `flat` is that definition's
    /// own conjunction: requested at the definition, or the same conjuncts as flattening the
    /// definition alone (a pure `$ref`, an `allOf` of it and annotations). A conjunction that
    /// adds to it (`{"allOf": [{"$ref": "#/$defs/Person"}, {"required": ["id"]}]}`, a branch of
    /// a union definition carrying its properties) is another type, named by what holds it.
    fn own_definition(&self, flat: &Flat<'r>, context: &Context) -> CodeGenResult<Option<String>> {
        let Some(first) = flat.conjuncts.first() else {
            return Ok(None);
        };
        let Some(name) = definition_name(&first.pointer) else {
            return Ok(None);
        };
        if first.skip == 0
            && (flat.conjuncts.len() == 1
                || (context.schema_index == self.schema_index && context.origin == first.pointer))
        {
            return Ok(Some(name));
        }
        let own: Flat<'r> = self.flatten(vec![Conjunct {
            skip: 0,
            ..first.clone()
        }])?;
        Ok((own.keys() == flat.keys()).then_some(name))
    }

    /// Proposals from the conjunction itself: its own `$defs` key ([`Self::own_definition`]),
    /// its title.
    fn add_intrinsic_proposals(&mut self, id: TypeId, flat: &Flat<'r>, context: &Context) {
        let Some(first) = flat.conjuncts.first() else {
            return;
        };
        let qualifier: Option<&str> = context.parent.as_deref();
        let origin: (usize, String) = (self.schema_index, first.pointer.clone());
        if let Some(ref name) = context.definition {
            self.graph.proposals[id.index()].push(NameProposal {
                tier: NameTier::Definition,
                origin: origin.clone(),
                text: name.clone(),
                qualifier: qualifier.map(str::to_string),
            });
        }
        let title: Option<String> = flat
            .annotation_sources()
            .into_iter()
            .find_map(|c| non_empty(c.schema.title.as_deref()));
        if let Some(title) = title {
            let tier: NameTier = match self.settings.model_name_source {
                ModelNameSource::TitleFirst => NameTier::Preferred,
                ModelNameSource::PropertyKeyFirst => NameTier::Secondary,
            };
            self.graph.proposals[id.index()].push(NameProposal {
                tier,
                origin,
                text: title,
                qualifier: qualifier.map(str::to_string),
            });
        }
    }

    fn add_context_proposals(&mut self, id: TypeId, context: &Context) {
        let origin: (usize, String) = (context.schema_index, context.origin.clone());
        if let Some(ref key) = context.key_name {
            let tier: NameTier = match self.settings.model_name_source {
                ModelNameSource::TitleFirst => NameTier::Secondary,
                ModelNameSource::PropertyKeyFirst => NameTier::Preferred,
            };
            self.graph.proposals[id.index()].push(NameProposal {
                tier,
                origin: origin.clone(),
                text: key.clone(),
                qualifier: context.parent.clone(),
            });
        }
        if let Some(ref spare) = context.spare {
            self.graph.proposals[id.index()].push(NameProposal {
                tier: spare.tier,
                origin: origin.clone(),
                text: spare.text.clone(),
                qualifier: context.parent.clone(),
            });
        }
        if context.is_root {
            let (tier, text): (NameTier, String) = match self.settings.root_name {
                Some(ref name) => (NameTier::Given, name.clone()),
                None => (NameTier::Root, "Root".to_string()),
            };
            self.graph.proposals[id.index()].push(NameProposal {
                tier,
                origin,
                text,
                qualifier: None,
            });
        }
    }

    /// Expands `$ref` and `allOf` of the seed conjuncts into the full conjunction.
    ///
    /// A subschema reached with nothing but annotations (an `allOf` branch such as
    /// `{"description": ...}`) shapes nothing, so it stays out of the node's identity: the
    /// conjunction `{"allOf": [{"$ref": "#/$defs/Base"}, {"description": ...}]}` is `Base`'s
    /// node, as `{"$ref": "#/$defs/Base", "description": ...}` is. Its annotations apply only
    /// when a kept conjunct shares its *group* (the seed or `$ref` target it is reached from
    /// through `allOf` and one-entry unions alone), the rule `$ref` siblings follow: annotations
    /// beside a reference to another type do not change that type, while annotations among the
    /// branches that shape this one describe it. The group's kept conjunct is in the node's
    /// identity, and the branch is reached from it, so equal identities carry equal annotations.
    ///
    /// A seed that is only a `$ref` flattens to its target's conjunction, so the n definitions
    /// of a chain (`D0` → `D1` → ... → `Dn`) share one walk ([`Builder::ref_chain`]) instead of
    /// each walking the rest of the chain.
    fn flatten(&self, seeds: Vec<Conjunct<'r>>) -> CodeGenResult<Flat<'r>> {
        if let [seed] = seeds.as_slice()
            && let Some(chain) = self.ref_chain(seed)?
        {
            let end: &Flat<'r> = &chain.end.flat;
            let mut conjuncts: Vec<Conjunct<'r>> = end.conjuncts.clone();
            let answers: bool = self.settle_unions(&mut conjuncts)?;
            return Ok(Flat {
                conjuncts,
                annotation_only: end.annotation_only.clone(),
                never: end.never,
                refs: Rc::clone(&chain.refs),
                seed: answers.then(|| Box::new(seed.clone())),
                answers,
            });
        }
        let only: Option<Conjunct<'r>> = match seeds.as_slice() {
            [seed] => Some(seed.clone()),
            _ => None,
        };
        let seeds: Vec<(Conjunct<'r>, bool)> = seeds.into_iter().map(|c| (c, true)).collect();
        let mut flat: Flat<'r> = self.walk(seeds)?.0;
        flat.answers = self.settle_unions(&mut flat.conjuncts)?;
        flat.seed = only.filter(|_| flat.answers).map(Box::new);
        Ok(flat)
    }

    /// Marks consumed every union of the conjunction that is answered and has no branch to add
    /// ([`Builder::loop_union`]). All are decided on the same conjunction, so their order does
    /// not matter; each round consumes at least one. Returns whether any union is answered.
    fn settle_unions(&self, conjuncts: &mut [Conjunct<'r>]) -> CodeGenResult<bool> {
        let mut answers: bool = false;
        loop {
            let mut settled: Vec<(usize, u8)> = Vec::new();
            for (i, c) in conjuncts.iter().enumerate() {
                for (kind, _) in unions_of(c, self.registry) {
                    if let Some(union) = self.loop_union(conjuncts, i, kind)?
                        && union.answered
                    {
                        answers = true;
                        if union.branches.is_empty() {
                            settled.push((i, consumed_bit(kind)));
                        }
                    }
                }
            }
            if settled.is_empty() {
                return Ok(answers);
            }
            for (i, bit) in settled {
                conjuncts[i].skip |= bit | skip::ON_LOOP;
            }
        }
    }

    /// How the union `kind` of `conjuncts[owner]` is distributed when it leads back to its owner at
    /// the same value and something beside it shapes the type (alone, the union is the whole
    /// type). `None`: any other union, whose variants are its branches as written.
    ///
    /// A union written inside one of its branches is part of it ([`Builder::union_leaves`]), so
    /// `{"anyOf": [{"$ref": X}, {"type": "null"}]}` is decided as `{"$ref": X}` is.
    ///
    /// The union is answered when one of its branches is in the conjunction (`Base` names `Dog`,
    /// whose `allOf` names `Base`: in the type of `Dog`, `Base`'s union is answered by `Dog`), or
    /// when the same union was distributed before. The conjunction without the union is then a
    /// type for the value, so every other branch only adds properties to it, and distributing
    /// them all would build a type for each set of schemas the loop can gather. A branch is kept
    /// when it adds something:
    /// - it leaves the loop, and adds a property or a type the rest would refuse, or
    /// - it stays on it, a value can be valid through it without returning to a schema of the
    ///   conjunction ([`Loops::ways_out`]), and no union distributed before offered it. One that
    ///   offered it under keywords that do not hold here counts too: the values they refuse read
    ///   through the last variant, as unknown keys. Telling the offers apart would build a type
    ///   for each set of keywords a path gathers.
    ///
    /// The last variant, the conjunction without the union, takes the values that leave the loop
    /// at another schema than those of the conjunction, before any variant of a union further out
    /// is tried. So the branches the loop's other schemas leave it by are variants here too,
    /// unless the conjunction holds one already ([`Builder::loop_exits`]). When a branch was left
    /// out that was offered only under other keywords, those the last variant would refuse for
    /// their type are variants in any case.
    fn loop_union(
        &self,
        conjuncts: &[Conjunct<'r>],
        owner: usize,
        kind: UnionKind,
    ) -> CodeGenResult<Option<LoopUnion<'r>>> {
        let c: &Conjunct<'r> = &conjuncts[owner];
        let bit: u8 = consumed_bit(kind);
        if !self.is_shaped_beside(conjuncts, owner, bit) {
            return Ok(None);
        }
        let leaves: Rc<UnionLeaves<'r>> = self.union_leaves(c, kind)?;
        if !leaves.on_loop {
            return Ok(None);
        }
        let types: TypeSet = conjuncts
            .iter()
            .filter_map(|c| c.keywords(self.registry).type_())
            .fold(all_types(), intersect_types);
        let held: HashSet<usize> = conjuncts.iter().map(|c| address(c.schema)).collect();
        let own: Rc<HashSet<usize>> = self.shaping_schemas(c)?;
        // The same union of the same schema, distributed before; else a branch in the conjunction
        // (one that is the owner alone says nothing about the other branches).
        let answered: bool = conjuncts.iter().enumerate().any(|(i, other)| {
            i != owner && other.skips(bit) && std::ptr::eq(other.schema, c.schema)
        }) || leaves
            .list
            .iter()
            .any(|leaf| leaf.shaping.is_subset(&held) && !leaf.shaping.is_subset(&own));
        let mut out: LoopUnion<'r> = LoopUnion {
            answered,
            flattened: leaves.flattened,
            branches: Vec::new(),
            count: leaves.count,
        };
        if !answered {
            // A branch that is the owner again takes what the others would type further.
            let (again, others): (Vec<_>, Vec<_>) = leaves
                .list
                .iter()
                .partition(|leaf| leaf.on_loop && leaf.shaping.is_subset(&own));
            out.branches.extend(
                others
                    .into_iter()
                    .chain(again)
                    .filter_map(|leaf| leaf.variant(types)),
            );
            return Ok(Some(out));
        }
        let ways_out: Rc<HashSet<usize>> =
            self.loops
                .borrow_mut()
                .ways_out((c.schema, c.scope), &held, self.registry);
        let offers: Vec<Rc<UnionLeaves<'r>>> = self.offered_before(conjuncts)?;
        let offers = || offers.iter().flat_map(|union| &union.list);
        let reads: ReadTypes = ReadTypes::of(conjuncts, self.registry);
        // The conjunction without the union reads no value of a type it says nothing about, so a
        // branch for such a type is a variant, unless a union distributed before has it.
        let is_missing = |leaf: &UnionLeaf<'r>| {
            leaf.widens(reads)
                && !offers()
                    .any(|offer| offer.keys == leaf.keys && offer.holds_for(leaf, types, &held))
        };
        // A branch is left out because one like it was offered, but only to some of its values.
        let mut partly_offered: bool = false;
        for leaf in &leaves.list {
            if leaf.shaping.is_subset(&held) && (leaf.on_loop || !is_missing(leaf)) {
                continue;
            }
            if leaf.on_loop {
                if !ways_out.contains(&address(leaf.conjunct.schema)) {
                    continue;
                }
                let mut alike = offers()
                    .filter(|offer| offer.shaping == leaf.shaping)
                    .peekable();
                if alike.peek().is_some() {
                    partly_offered |= !alike.any(|offer| offer.holds_for(leaf, types, &held));
                    continue;
                }
            }
            out.branches.extend(leaf.variant(types));
        }
        let exits: Rc<LoopExits<'r>> = self.loop_exits(c)?;
        let is_held =
            |leaf: &UnionLeaf<'r>| !leaf.shaping.is_empty() && leaf.shaping.is_subset(&held);
        let holds_exit: bool = exits.iter().any(|(_, leaf)| is_held(leaf));
        if holds_exit && !partly_offered {
            return Ok(Some(out));
        }
        let mut seen: HashSet<&[(usize, u8)]> = leaves
            .list
            .iter()
            .map(|leaf| leaf.keys.as_slice())
            .collect();
        for (member, leaf) in exits.iter() {
            if (held.contains(member) || ways_out.contains(member))
                && ((!holds_exit && !leaf.shaping.is_empty())
                    || (partly_offered && is_missing(leaf)))
                && let Some(mut branch) = leaf.variant(types)
                && seen.insert(leaf.keys.as_slice())
            {
                branch.index = out.count;
                out.count += 1;
                out.branches.push(branch);
            }
        }
        Ok(Some(out))
    }

    /// The branches of the unions on a loop consumed in the conjunction.
    fn offered_before(
        &self,
        conjuncts: &[Conjunct<'r>],
    ) -> CodeGenResult<Vec<Rc<UnionLeaves<'r>>>> {
        let mut out: Vec<Rc<UnionLeaves<'r>>> = Vec::new();
        for c in conjuncts.iter().filter(|c| c.skips(skip::ON_LOOP)) {
            let s: Keywords<'r> = c.keywords(self.registry);
            for (kind, list) in [
                (UnionKind::AnyOf, s.any_of()),
                (UnionKind::OneOf, s.one_of()),
            ] {
                if list.is_some() && c.skips(consumed_bit(kind)) {
                    out.push(self.union_leaves(c, kind)?);
                }
            }
        }
        Ok(out)
    }

    /// Whether anything but the union that the [`skip`] bit `union` consumes in
    /// `conjuncts[owner]` shapes the type.
    fn is_shaped_beside(&self, conjuncts: &[Conjunct<'r>], owner: usize, union: u8) -> bool {
        conjuncts.iter().enumerate().any(|(i, c)| {
            let consumed: u8 = if i == owner { union } else { 0 };
            contributes(&c.keywords(self.registry), c.skip | consumed)
        })
    }

    /// The branches of the union `kind` of `owner`. On a loop, a branch that is only a union
    /// leading back to `owner` stands for that union's branches, and so on; the same branch
    /// written twice counts once then, for the types of both places.
    fn union_leaves(
        &self,
        owner: &Conjunct<'r>,
        kind: UnionKind,
    ) -> CodeGenResult<Rc<UnionLeaves<'r>>> {
        let key: (usize, Scope, u8) = (address(owner.schema), owner.scope, consumed_bit(kind));
        if let Some(known) = self.union_leaves.borrow().get(&key) {
            return Ok(Rc::clone(known));
        }
        let place: (&'r JsonSchema, Scope) = (owner.schema, owner.scope);
        let written: Vec<(usize, Conjunct<'r>)> = self.union_branches(owner, kind);
        let count: usize = self.union_list(owner, kind).len();
        let on_loop = |c: &Conjunct<'r>| {
            self.loops
                .borrow_mut()
                .leads_back(place, (c.schema, c.scope), self.registry)
        };
        let mut out: UnionLeaves<'r> = UnionLeaves {
            on_loop: written.iter().any(|(_, branch)| on_loop(branch)),
            flattened: false,
            list: Vec::new(),
            count,
        };
        if out.on_loop {
            // The unions opened, each with the keywords around its branches and the types they
            // were read with.
            let mut opened: HashMap<usize, (Vec<(usize, u8)>, TypeSet)> = HashMap::new();
            let mut stack: Vec<OpenBranch<'r>> = written
                .into_iter()
                .rev()
                .map(|(index, conjunct)| OpenBranch {
                    index,
                    conjunct,
                    types: all_types(),
                    around: Vec::new(),
                })
                .collect();
            while let Some(branch) = stack.pop() {
                let on_loop: bool = on_loop(&branch.conjunct);
                if on_loop && let Some(inner) = self.only_a_union(&branch.conjunct)? {
                    let mut around: Vec<Conjunct<'r>> = branch.around.clone();
                    around.extend(inner.around);
                    let keys: Vec<(usize, u8)> = conjunct_keys(&around);
                    let (known, read): &mut (Vec<(usize, u8)>, TypeSet) = opened
                        .entry(address(inner.owner.schema))
                        .or_insert_with(|| (keys.clone(), TypeSet::empty()));
                    if *known == keys {
                        out.flattened = true;
                        // Reached again with other types, it is read for those alone: once per
                        // type at most.
                        let types: TypeSet = inner
                            .types
                            .map_or(branch.types, |own| intersect_types(branch.types, own))
                            .iter()
                            .filter(|&t| !covers(*read, t))
                            .fold(TypeSet::empty(), TypeSet::with);
                        if !types.is_empty() {
                            *read = types.iter().fold(*read, TypeSet::with);
                            stack.extend(
                                self.union_branches(&inner.owner, inner.kind)
                                    .into_iter()
                                    .rev()
                                    .map(|(index, conjunct)| OpenBranch {
                                        index,
                                        conjunct,
                                        types,
                                        around: around.clone(),
                                    }),
                            );
                        }
                        continue;
                    }
                    // Reached again under other keywords, it stays a branch: opening it once per
                    // path would give a branch for each of exponentially many.
                }
                out.list.push(self.union_leaf(branch, on_loop)?);
            }
            if out.flattened {
                let mut merged: Vec<UnionLeaf<'r>> = Vec::new();
                let mut seen: HashMap<[Vec<(usize, u8)>; 2], usize> = HashMap::new();
                for mut leaf in std::mem::take(&mut out.list) {
                    let next: usize = merged.len();
                    let at: usize = *seen
                        .entry([leaf.keys.clone(), conjunct_keys(&leaf.around)])
                        .or_insert(next);
                    if let Some(first) = merged.get_mut(at) {
                        first.outer = leaf.outer.iter().fold(first.outer, TypeSet::with);
                        first.types = leaf.types.iter().fold(first.types, TypeSet::with);
                    } else {
                        leaf.index = next;
                        merged.push(leaf);
                    }
                }
                out.list = merged;
                out.count = out.list.len();
            }
        }
        let out: Rc<UnionLeaves<'r>> = Rc::new(out);
        self.union_leaves.borrow_mut().insert(key, Rc::clone(&out));
        Ok(out)
    }

    fn union_leaf(&self, branch: OpenBranch<'r>, on_loop: bool) -> CodeGenResult<UnionLeaf<'r>> {
        let OpenBranch {
            index,
            conjunct,
            types: outer,
            around,
        } = branch;
        let flat: Flat<'r> = self.walk(vec![(conjunct.clone(), false)])?.0;
        let types: TypeSet = flat
            .conjuncts
            .iter()
            .filter_map(|c| c.keywords(self.registry).type_())
            .fold(outer, intersect_types);
        let reads: ReadTypes = ReadTypes::of(&flat.conjuncts, self.registry)
            .join(ReadTypes::of(&around, self.registry));
        Ok(UnionLeaf {
            index,
            on_loop,
            shaping: self.shaping_schemas(&conjunct)?,
            keys: flat.keys(),
            outer,
            types,
            reads,
            around,
            conjunct,
        })
    }

    /// The union that `c` is, or that its `$ref`s and `allOf`s lead to, when `c` is only that
    /// union: nothing but a `type` and keywords that validate the value ([`only_validates`])
    /// beside it. `None` when anything else of `c` shapes a type.
    fn only_a_union(&self, c: &Conjunct<'r>) -> CodeGenResult<Option<InnerUnion<'r>>> {
        let flat: Flat<'r> = self.walk(vec![(c.clone(), false)])?.0;
        let Some((owner, kind, _)) = first_union(&flat, self.registry) else {
            return Ok(None);
        };
        if flat.never {
            return Ok(None);
        }
        let mut around: Vec<Conjunct<'r>> = Vec::new();
        for (i, c) in flat.conjuncts.iter().enumerate() {
            if self.rust_types && c.schema.extensions.contains_key(RUST_TYPE) {
                return Ok(None);
            }
            let consumed: u8 = if i == owner { consumed_bit(kind) } else { 0 };
            let keywords: Keywords<'r> = c.keywords(self.registry);
            if contributes_besides_type(&keywords, c.skip | consumed) {
                if !only_validates(&keywords, c.skip | consumed) {
                    return Ok(None);
                }
                let mut c: Conjunct<'r> = c.clone();
                if i == owner {
                    c.skip |= consumed | skip::ON_LOOP;
                }
                c.skip |= skip::ANNOTATIONS | skip::REF | skip::ALL_OF;
                around.push(c);
            }
        }
        let types: Option<TypeSet> = flat
            .conjuncts
            .iter()
            .filter_map(|c| c.keywords(self.registry).type_())
            .reduce(intersect_types);
        Ok(Some(InnerUnion {
            owner: flat.conjuncts[owner].clone(),
            kind,
            types,
            around,
        }))
    }

    /// The branches that leave `owner`'s loop, each with the schema of the loop whose union it is
    /// a branch of. A union without a branch on the loop is not one that leaves it.
    fn loop_exits(&self, owner: &Conjunct<'r>) -> CodeGenResult<Rc<LoopExits<'r>>> {
        let Some(index) = self
            .loops
            .borrow_mut()
            .of((owner.schema, owner.scope), self.registry)
        else {
            return Ok(Rc::default());
        };
        if let Some(known) = self.loop_exits.borrow().get(&index) {
            return Ok(Rc::clone(known));
        }
        let mut out: LoopExits<'r> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::from([address(owner.schema)]);
        let mut queue: VecDeque<Conjunct<'r>> = VecDeque::from([owner.clone()]);
        while let Some(mut c) = queue.pop_front() {
            let member: usize = address(c.schema);
            c.skip = 0;
            let mut onward: Vec<Conjunct<'r>> = Vec::new();
            for kind in [UnionKind::AnyOf, UnionKind::OneOf] {
                let (inside, outside): (Vec<_>, Vec<_>) = self
                    .union_branches(&c, kind)
                    .into_iter()
                    .partition(|(_, b)| self.is_on_loop(index, b));
                if inside.is_empty() {
                    continue;
                }
                onward.extend(inside.into_iter().map(|(_, branch)| branch));
                for (index, conjunct) in outside {
                    let branch: OpenBranch<'r> = OpenBranch {
                        index,
                        conjunct,
                        types: all_types(),
                        around: Vec::new(),
                    };
                    out.push((member, self.union_leaf(branch, false)?));
                }
            }
            let mut never: bool = false;
            let keywords: Keywords<'r> = c.keywords(self.registry);
            let (_, drop_self): (bool, bool) = self.expand_ref(&mut c, &mut onward, &mut never)?;
            if !drop_self {
                self.expand_all_of(&mut c, &keywords, &mut onward, &mut never);
            }
            onward.retain(|c| self.is_on_loop(index, c) && seen.insert(address(c.schema)));
            queue.extend(onward);
        }
        let out: Rc<LoopExits<'r>> = Rc::new(out);
        self.loop_exits.borrow_mut().insert(index, Rc::clone(&out));
        Ok(out)
    }

    fn is_on_loop(&self, index: usize, c: &Conjunct<'r>) -> bool {
        self.loops
            .borrow_mut()
            .of((c.schema, c.scope), self.registry)
            == Some(index)
    }

    fn union_list(&self, owner: &Conjunct<'r>, kind: UnionKind) -> &'r [Schema] {
        let s: Keywords<'r> = owner.keywords(self.registry);
        match kind {
            UnionKind::AnyOf => s.any_of(),
            UnionKind::OneOf | UnionKind::TypeArray => s.one_of(),
        }
        .unwrap_or_default()
    }

    /// The branches of the union `kind` of `owner` as written, with their positions, without
    /// the `false` ones.
    fn union_branches(&self, owner: &Conjunct<'r>, kind: UnionKind) -> Vec<(usize, Conjunct<'r>)> {
        let base_pointer: String = union_pointer(owner, kind);
        self.union_list(owner, kind)
            .iter()
            .enumerate()
            .filter_map(|(i, branch)| {
                self.branch_conjunct(owner, &base_pointer, i, branch)
                    .map(|c| (i, c))
            })
            .collect()
    }

    /// The schemas of the conjunction of `c` alone that shape a type by more than a `type`: what
    /// a conjunction holding `c` still has after its unions are distributed, whichever they are.
    fn shaping_schemas(&self, c: &Conjunct<'r>) -> CodeGenResult<Rc<HashSet<usize>>> {
        let key: usize = address(c.schema);
        if let Some(known) = self.shaping.borrow().get(&key) {
            return Ok(Rc::clone(known));
        }
        let whole: Conjunct<'r> = Conjunct {
            skip: 0,
            ..c.clone()
        };
        let (flat, _) = self.walk(vec![(whole, false)])?;
        let shaping: Rc<HashSet<usize>> = Rc::new(
            flat.conjuncts
                .iter()
                .filter(|c| contributes_besides_type(&c.keywords(self.registry), c.skip))
                .map(|c| address(c.schema))
                .collect(),
        );
        self.shaping.borrow_mut().insert(key, Rc::clone(&shaping));
        Ok(shaping)
    }

    /// The conjunct `c`'s `$ref` reaches when `c` is only that `$ref` to a schema object: its
    /// flattening keeps nothing of `c` and expands nothing else, so it is its target's (unless
    /// the walk from the target comes back to `c`). `None` otherwise, or when the `$ref` does
    /// not resolve (the walk reports it).
    fn pure_ref_target(&self, c: &Conjunct<'r>) -> Option<Conjunct<'r>> {
        let s: Keywords<'r> = c.keywords(self.registry);
        let ref_str: &str = s.ref_()?;
        if c.skips(skip::REF) {
            return None;
        }
        if s.siblings() {
            let skip_bits: u8 = c.skip | skip::REF;
            let single_entry = |list: Option<&[Schema]>, bit: u8| {
                matches!(list, Some([_])) && skip_bits & bit == 0
            };
            if (s.all_of().is_some() && skip_bits & skip::ALL_OF == 0)
                || (self.settings.flatten_single_entry_combinators
                    && (single_entry(s.any_of(), skip::ANY_OF)
                        || single_entry(s.one_of(), skip::ONE_OF)))
                || contributes(&s, skip_bits)
                || (self.settings.validates() && asserts_beyond_shape(&s))
                || (self.rust_types && c.schema.extensions.contains_key(RUST_TYPE))
            {
                return None;
            }
        }
        let resolved = self.registry.resolve(c.scope, ref_str).ok()?;
        let SchemaRef::Object(target) = resolved.schema else {
            return None;
        };
        Some(Conjunct {
            schema: target,
            scope: self.registry.enter(resolved.scope, target),
            pointer: resolved
                .pointer
                .iter()
                .fold(String::new(), |p, t| pointer_push(&p, t)),
            skip: c.skip & skip::ANNOTATIONS,
        })
    }

    /// The flattened conjunction of `seed` when it is only a `$ref`
    /// ([`Builder::pure_ref_target`]) to another such `$ref`, from the memo when known.
    /// Following `seed`'s chain of such `$ref`s to its end `X`, the walk from `seed` is the walk
    /// from `X` with the chain's targets in front, unless the walk from `X` visits a link of the
    /// chain (a loop): then `None`, and the seed is walked as usual. Every link is remembered, so
    /// the n links of a chain take linear time together. A single `$ref` to `X` is walked as
    /// usual too: that walk is no longer than the walk from `X`, and the memo would only add to it.
    fn ref_chain(&self, seed: &Conjunct<'r>) -> CodeGenResult<Option<Rc<Chain<'r>>>> {
        let Some(first) = self.pure_ref_target(seed) else {
            return Ok(None);
        };
        let Some(second) = self.pure_ref_target(&first) else {
            return Ok(None);
        };
        // The links not yet known, each with the conjunct its `$ref` reaches.
        let mut links: Vec<(ConjunctKey, (usize, u8), Conjunct<'r>)> = Vec::new();
        let mut on_path: HashSet<(usize, u8)> = HashSet::new();
        // The link at hand, its target, and what that target's `$ref` reaches (if only a `$ref`).
        let mut key: ConjunctKey = conjunct_key(seed);
        let mut link: (usize, u8) = seed.key();
        let mut target: Conjunct<'r> = first;
        let mut next: Option<Conjunct<'r>> = Some(second);
        let known: Option<Option<Rc<Chain<'r>>>> = loop {
            if let Some(chain) = self.chains.borrow().get(&key) {
                break Some(chain.clone());
            }
            if !on_path.insert(link) {
                // A loop of `$ref`s alone.
                return Ok(None);
            }
            let target_key: ConjunctKey = conjunct_key(&target);
            let target_link: (usize, u8) = target.key();
            let Some(after) = next else {
                links.push((key, link, target));
                // The last target is the chain's end.
                key = target_key;
                break None;
            };
            next = self.pure_ref_target(&after);
            links.push((key, link, std::mem::replace(&mut target, after)));
            key = target_key;
            link = target_link;
        };
        let mut chain: Option<Rc<Chain<'r>>> = None;
        let (end, mut refs): (Rc<ChainEnd<'r>>, Rc<Refs<'r>>) = match known {
            Some(Some(known)) => {
                let parts: (Rc<ChainEnd<'r>>, Rc<Refs<'r>>) =
                    (Rc::clone(&known.end), Rc::clone(&known.refs));
                chain = Some(known);
                parts
            }
            Some(None) => {
                for (key, _, _) in links {
                    self.chains.borrow_mut().insert(key, None);
                }
                return Ok(None);
            }
            None => {
                let known_end: Option<Rc<ChainEnd<'r>>> =
                    self.chain_ends.borrow().get(&key).cloned();
                let end: Rc<ChainEnd<'r>> = if let Some(end) = known_end {
                    end
                } else {
                    // The last link's target, the chain's end.
                    let Some((_, _, start)) = links.last() else {
                        return Ok(None);
                    };
                    let (flat, visited) = self.walk(vec![(start.clone(), false)])?;
                    let end: Rc<ChainEnd<'r>> = Rc::new(ChainEnd { flat, visited });
                    self.chain_ends.borrow_mut().insert(key, Rc::clone(&end));
                    end
                };
                let refs: Rc<Refs<'r>> = Rc::clone(&end.flat.refs);
                (end, refs)
            }
        };
        let mut looped: bool = false;
        for (key, link, target) in links.into_iter().rev() {
            looped |= end.visited.contains(&link);
            if looped {
                self.chains.borrow_mut().insert(key, None);
                chain = None;
                continue;
            }
            refs = Rc::new(Refs {
                own: vec![target],
                rest: Some(refs),
            });
            let link_chain: Rc<Chain<'r>> = Rc::new(Chain {
                end: Rc::clone(&end),
                refs: Rc::clone(&refs),
            });
            self.chains
                .borrow_mut()
                .insert(key, Some(Rc::clone(&link_chain)));
            chain = Some(link_chain);
        }
        Ok(chain)
    }

    /// The walk [`Builder::flatten`] does, from `start` (each conjunct with whether it is a
    /// seed), also returning the conjuncts it visited.
    fn walk(
        &self,
        start: Vec<(Conjunct<'r>, bool)>,
    ) -> CodeGenResult<(Flat<'r>, HashSet<(usize, u8)>)> {
        let mut out: Vec<Conjunct<'r>> = Vec::new();
        let mut never: bool = false;
        let mut seen: HashSet<(usize, u8)> = HashSet::new();
        // Annotation-only subschemas: the conjuncts kept before each whose annotations apply,
        // the subschema, and its group.
        let mut annotation_only: Vec<(usize, Conjunct<'r>, usize)> = Vec::new();
        // Conjuncts kept so far whose annotations apply.
        let mut annotated: usize = 0;
        // Groups with a kept conjunct.
        let mut shaped_groups: HashSet<usize> = HashSet::new();
        let mut next_group: usize = start.len();
        let mut refs: Vec<Conjunct<'r>> = Vec::new();
        let mut stack: Vec<(Conjunct<'r>, bool, usize)> = start
            .into_iter()
            .enumerate()
            .rev()
            .map(|(group, (c, is_seed))| (c, is_seed, group))
            .collect();
        while let Some((mut c, is_seed, group)) = stack.pop() {
            if !seen.insert(c.key()) {
                continue;
            }
            let s: &'r JsonSchema = c.schema;
            // A `false` root: no dialect decides what it means.
            if std::ptr::eq(s, unsatisfiable_schema()) {
                never = true;
                continue;
            }
            let keywords: Keywords<'r> = c.keywords(self.registry);
            let mut children: Vec<Conjunct<'r>> = Vec::new();
            let (had_ref, drop_self): (bool, bool) =
                self.expand_ref(&mut c, &mut children, &mut never)?;
            // Leading entries of `children` that are `$ref` targets (each starts a group).
            let ref_children: usize = children.len();
            refs.extend(children.iter().cloned());
            self.expand_all_of(&mut c, &keywords, &mut children, &mut never);
            let mut keeps_changes: bool = false;
            if self.settings.flatten_single_entry_combinators && !drop_self {
                let skipped: u8 = c.skip;
                never |= self.expand_single_entry_unions(&mut c, &mut children);
                // The type validates (and changes values) as the schema holding the entry: nothing
                // inside an `anyOf` / `oneOf` changes a value.
                keeps_changes = c.skip != skipped && self.settings.mutations().any();
            }
            let keep: bool = c.skips(skip::KEEPS_SCOPE | skip::ON_LOOP)
                || !drop_self
                    && (contributes(&keywords, c.skip)
                        || (is_seed
                            && !had_ref
                            && !c.skips(skip::ANNOTATIONS)
                            && has_annotations(s, id_annotation(&c, self.registry)))
                        || (self.settings.validates() && asserts_beyond_shape(&keywords))
                        || (self.rust_types && s.extensions.contains_key(RUST_TYPE))
                        || keeps_changes);
            if keep {
                if !c.skips(skip::ANNOTATIONS) {
                    annotated += 1;
                }
                shaped_groups.insert(group);
                out.push(c);
            } else if !drop_self
                && !had_ref
                && !c.skips(skip::ANNOTATIONS)
                && has_annotations(s, id_annotation(&c, self.registry))
            {
                annotation_only.push((annotated, c, group));
            }
            for (i, child) in children.into_iter().enumerate().rev() {
                let child_group: usize = if i < ref_children {
                    next_group += 1;
                    next_group
                } else {
                    group
                };
                stack.push((child, false, child_group));
            }
        }
        // Only conjuncts whose annotations are skipped are dropped, so `annotation_only`'s
        // positions stay right.
        drop_redundant_conjuncts(&mut out, self.registry);
        let flat: Flat<'r> = Flat {
            conjuncts: out,
            annotation_only: annotation_only
                .into_iter()
                .filter(|(_, _, group)| shaped_groups.contains(group))
                .map(|(before, c, _)| (before, c))
                .collect(),
            never,
            refs: Refs::list(refs),
            seed: None,
            answers: false,
        };
        Ok((flat, seen))
    }

    /// Pushes the branches of `c`'s `allOf` (unless consumed) onto `children` and marks the
    /// keyword consumed; sets `never` for a `false` branch.
    fn expand_all_of(
        &self,
        c: &mut Conjunct<'r>,
        keywords: &Keywords<'r>,
        children: &mut Vec<Conjunct<'r>>,
        never: &mut bool,
    ) {
        let Some(all_of) = keywords.all_of() else {
            return;
        };
        if c.skips(skip::ALL_OF) {
            return;
        }
        for (i, branch) in all_of.iter().enumerate() {
            match branch {
                Schema::Bool(true) => {}
                Schema::Bool(false) => *never = true,
                Schema::Object(b) => children.push(Conjunct {
                    schema: b,
                    scope: self.registry.enter(c.scope, b),
                    pointer: pointer_push(
                        &pointer_push(&c.pointer, c.schema.all_of_keyword()),
                        &i.to_string(),
                    ),
                    skip: c.skip & skip::ANNOTATIONS,
                }),
            }
        }
        c.skip |= skip::ALL_OF;
    }

    /// Pushes the target of `c`'s `$ref` (unless consumed) onto `children` and marks the keyword
    /// consumed; sets `never` for a `false` target. Returns whether `c` has a `$ref` and whether
    /// its dialect then ignores `c`'s other keywords.
    fn expand_ref(
        &self,
        c: &mut Conjunct<'r>,
        children: &mut Vec<Conjunct<'r>>,
        never: &mut bool,
    ) -> CodeGenResult<(bool, bool)> {
        let s: &'r JsonSchema = c.schema;
        let Some(ref_str) = s.ref_.as_deref() else {
            return Ok((false, false));
        };
        if c.skips(skip::REF) {
            return Ok((false, false));
        }
        let resolved =
            self.registry
                .resolve(c.scope, ref_str)
                .map_err(|e| CodeGenError::RefResolution {
                    ref_str: ref_str.to_string(),
                    reason: e.to_string(),
                })?;
        match resolved.schema {
            SchemaRef::Bool(true) => {}
            SchemaRef::Bool(false) => *never = true,
            SchemaRef::Object(target) => children.push(Conjunct {
                schema: target,
                scope: self.registry.enter(resolved.scope, target),
                pointer: resolved
                    .pointer
                    .iter()
                    .fold(String::new(), |p, t| pointer_push(&p, t)),
                skip: c.skip & skip::ANNOTATIONS,
            }),
        }
        let drop_self: bool = !c.keywords(self.registry).siblings();
        c.skip |= skip::REF;
        Ok((true, drop_self))
    }

    /// Pushes the entry of each one-entry `anyOf` / `oneOf` of `c` onto `children` and marks the
    /// keyword consumed: `{"anyOf": [X]}` accepts exactly what `X` does, so with
    /// `flatten_single_entry_combinators` the entry joins the conjunction like an `allOf`
    /// branch, before unions are recognised and names proposed. Returns whether an entry is
    /// `false` (nothing is valid).
    fn expand_single_entry_unions(
        &self,
        c: &mut Conjunct<'r>,
        children: &mut Vec<Conjunct<'r>>,
    ) -> bool {
        let s: Keywords<'r> = c.keywords(self.registry);
        let mut never: bool = false;
        for (keyword, list, bit) in [
            (c.schema.any_of_keyword(), s.any_of(), skip::ANY_OF),
            ("oneOf", s.one_of(), skip::ONE_OF),
        ] {
            let Some([branch]) = list else {
                continue;
            };
            if c.skips(bit) {
                continue;
            }
            match branch {
                Schema::Bool(true) => {}
                Schema::Bool(false) => never = true,
                Schema::Object(b) => children.push(Conjunct {
                    schema: b,
                    scope: self.registry.enter(c.scope, b),
                    pointer: pointer_push(&pointer_push(&c.pointer, keyword), "0"),
                    skip: c.skip & skip::ANNOTATIONS,
                }),
            }
            c.skip |= bit;
        }
        never
    }

    /// The newtype for `node` when it is a scalar whose conjunction asserts more than its Rust
    /// type holds: a string length or `pattern`, a `format` the dialect checks (other than
    /// `uuid` with a UUID type), integer bounds narrower than the integer type's range, any
    /// bound on a float, or an assertion the type graph does not model (`multipleOf`, `not`,
    /// ...).
    fn newtype(&self, flat: &Flat<'r>, mask: TypeSet, node: &TypeNode) -> Option<Newtype> {
        let beyond_shape = || {
            flat.conjuncts
                .iter()
                .any(|c| asserts_beyond_shape(&c.keywords(self.registry)))
        };
        let facts = || Facts::of(flat, mask, self.registry, self.raw, &self.members);
        let constrained: bool = match node {
            TypeNode::Boolean => beyond_shape(),
            TypeNode::String { constraints, .. } => {
                constraints.min_length.is_some_and(|n| n > 0)
                    || constraints.max_length.is_some()
                    || constraints.pattern.is_some()
                    || self.checks_format(flat)
                    || beyond_shape()
            }
            TypeNode::Integer(width, _) => {
                let (lo, hi): (Option<i128>, Option<i128>) = facts().integer_range();
                let (width_lo, width_hi): (i128, i128) = width.range();
                lo.is_some_and(|lo| lo > width_lo)
                    || hi.is_some_and(|hi| hi < width_hi)
                    || beyond_shape()
            }
            TypeNode::Number => {
                let f: Facts<'r> = facts();
                f.lower.is_some()
                    || f.upper.is_some()
                    || f.exclusive_lower.is_some()
                    || f.exclusive_upper.is_some()
                    || beyond_shape()
            }
            _ => false,
        };
        if !constrained {
            return None;
        }
        let numbers: NumberConstraints = match node {
            TypeNode::Integer(..) | TypeNode::Number => {
                let f: Facts<'r> = facts();
                let multiples: Vec<&serde_json::Number> = flat
                    .conjuncts
                    .iter()
                    .filter_map(|c| c.keywords(self.registry).multiple_of())
                    .collect();
                NumberConstraints {
                    minimum: f.lower,
                    maximum: f.upper,
                    exclusive_minimum: f.exclusive_lower,
                    exclusive_maximum: f.exclusive_upper,
                    multiple_of: number::least_common_multiple(&multiples),
                }
            }
            _ => NumberConstraints::default(),
        };
        Some(Newtype {
            numbers,
            annotations: self.annotations(flat),
        })
    }

    /// The string format whose Rust type the node gets: with [`FormatTypes::Typed`] wherever a
    /// conjunct names it, with [`FormatTypes::FollowDialect`] only where a conjunct's dialect
    /// asserts it.
    fn string_format(&self, flat: &Flat<'r>, facts: &Facts<'r>) -> StringFormat {
        let format: StringFormat = facts.string_format();
        if format == StringFormat::Plain || self.settings.format_types == FormatTypes::Typed {
            return format;
        }
        let asserted: bool = flat.conjuncts.iter().any(|c| {
            let keywords: Keywords<'r> = c.keywords(self.registry);
            keywords.format().is_some_and(|name| {
                StringFormat::of(name) == format && {
                    let dialect: Dialect = keywords.dialect();
                    dialect.format_mode == FormatMode::Assertion
                        && Format::in_dialect(name, dialect).is_some()
                }
            })
        });
        if asserted {
            format
        } else {
            StringFormat::Plain
        }
    }

    /// How the node's integers are read: `Lexical` (only numbers written as integers) when a
    /// conjunct that says `"type": "integer"` follows draft 4's rule, else `Numeric` (any number
    /// with a zero fraction, `1.0` included).
    fn integer_semantics(&self, flat: &Flat<'r>) -> IntegerSemantics {
        let lexical: bool = flat.conjuncts.iter().any(|c| {
            let keywords: Keywords<'r> = c.keywords(self.registry);
            keywords
                .type_()
                .is_some_and(|t| t.contains(JsonType::Integer))
                && keywords.dialect().integer_semantics == IntegerSemantics::Lexical
        });
        if lexical {
            IntegerSemantics::Lexical
        } else {
            IntegerSemantics::Numeric
        }
    }

    /// Whether validating a string checks a `format` keyword of the conjunction: its dialect
    /// asserts formats and has a check for the named one. A typed format is checked too: its type's
    /// parser accepts strings the format does not (`uuid::Uuid` reads `{...}` and `urn:uuid:`
    /// forms, `chrono` an unpadded `1963-6-19`).
    fn checks_format(&self, flat: &Flat<'r>) -> bool {
        flat.conjuncts.iter().any(|c| {
            let keywords: Keywords<'r> = c.keywords(self.registry);
            keywords.format().is_some_and(|name| {
                let dialect: Dialect = keywords.dialect();
                dialect.format_mode == FormatMode::Assertion
                    && Format::in_dialect(name, dialect).is_some()
            })
        })
    }

    /// Whether [`Builder::converted`] gives `flat` a user's type.
    fn converts(&self, flat: &Flat<'r>) -> bool {
        let [conjunct] = flat.conjuncts.as_slice() else {
            return false;
        };
        if self.conversions.is_empty() {
            return false;
        }
        let key: Value = conversion_key(conjunct.schema);
        let matches = |key: &Value| self.conversions.iter().any(|(k, _)| k == key);
        matches(&key) || without_null_type(key).is_some_and(|key| matches(&key))
    }

    /// The node of a subschema one of [`CodeGenSettings::conversions`] matches: the user's type
    /// stands for the whole subschema, in an `Option` when only a `"null"` in its `type` array
    /// keeps it from matching.
    fn converted(&mut self, flat: &Flat<'r>) -> Option<TypeNode> {
        let [conjunct] = flat.conjuncts.as_slice() else {
            return None;
        };
        if self.conversions.is_empty() {
            return None;
        }
        let key: Value = conversion_key(conjunct.schema);
        if let Some(index) = self.conversions.iter().position(|(k, _)| *k == key) {
            return Some(TypeNode::External {
                path: self.conversions[index].1.to_string(),
                conversion: Some(index),
                parameters: Vec::new(),
            });
        }
        let key: Value = without_null_type(key)?;
        let index: usize = self.conversions.iter().position(|(k, _)| *k == key)?;
        let inner: TypeId = self.graph.push(TypeNode::External {
            path: self.conversions[index].1.to_string(),
            conversion: Some(index),
            parameters: Vec::new(),
        });
        Some(TypeNode::Option(inner))
    }

    /// The Rust path of the `x-rust-type` `value` (at `location`) when the settings let the
    /// output use it (see [`CodeGenSettings::crates`]). A malformed extension, or one naming an
    /// unknown crate under [`UnknownCrates::Deny`], records a problem.
    fn rust_type_path(&mut self, value: &Value, location: &str) -> Option<String> {
        let extension: RustTypeExtension =
            match <RustTypeExtension as serde::Deserialize>::deserialize(value) {
                Ok(extension) => extension,
                Err(e) => {
                    self.problems
                        .push(CustomizationError::MalformedRustTypeExtension {
                            location: location.to_owned(),
                            reason: e.to_string(),
                        });
                    return None;
                }
            };
        let requirement: semver::VersionReq = match semver::VersionReq::parse(&extension.version) {
            Ok(requirement) => requirement,
            Err(e) => {
                self.problems
                    .push(CustomizationError::InvalidRustTypeVersion {
                        location: location.to_owned(),
                        version: extension.version.clone(),
                        reason: e.to_string(),
                    });
                return None;
            }
        };
        let crate_ident: String = extension.crate_name.replace('-', "_");
        let rest: Option<&str> = extension
            .path
            .strip_prefix(crate_ident.as_str())
            .and_then(|rest| rest.strip_prefix("::"))
            .filter(|_| crate::code_gen::rust_backend::is_rust_type(&extension.path));
        let Some(rest) = rest else {
            self.problems.push(CustomizationError::InvalidRustTypePath {
                location: location.to_owned(),
                path: extension.path.clone(),
                crate_name: extension.crate_name.clone(),
            });
            return None;
        };
        let prefix: String = match self.settings.crates.get(&extension.crate_name) {
            Some(spec) => {
                let usable: bool = match &spec.version {
                    CrateVersion::Version(version) => requirement.matches(version),
                    CrateVersion::Any => true,
                    CrateVersion::Never => false,
                };
                if !usable {
                    return None;
                }
                spec.rename
                    .as_deref()
                    .map_or_else(|| crate_ident.clone(), |name| name.replace('-', "_"))
            }
            None => match self.settings.unknown_crates {
                UnknownCrates::Generate => return None,
                UnknownCrates::Allow => crate_ident.clone(),
                UnknownCrates::Deny => {
                    self.problems
                        .push(CustomizationError::UnknownRustTypeCrate {
                            location: location.to_owned(),
                            crate_name: extension.crate_name.clone(),
                            version: extension.version.clone(),
                        });
                    return None;
                }
            },
        };
        Some(format!("::{prefix}::{rest}"))
    }

    /// The node of a subschema a conversion matches, else of one whose `x-rust-type` (on any of
    /// its conjuncts, the first wins) names a type the settings let the output use, with its
    /// `parameters` as generic arguments; `None` generates the subschema as usual.
    fn user_type(&mut self, flat: &Flat<'r>, context: &Context) -> CodeGenResult<Option<TypeNode>> {
        if let Some(node) = self.converted(flat) {
            return Ok(Some(node));
        }
        if !self.rust_types {
            return Ok(None);
        }
        let Some(c) = flat
            .conjuncts
            .iter()
            .find(|c| c.schema.extensions.contains_key(RUST_TYPE))
        else {
            return Ok(None);
        };
        let (pointer, scope): (String, Scope) = (c.pointer.clone(), c.scope);
        let value: &'r Value = &c.schema.extensions[RUST_TYPE];
        let location: String = format!("`{RUST_TYPE}` at `#{pointer}`");
        let Some(path) = self.rust_type_path(value, &location) else {
            return Ok(None);
        };
        let list: &'r [Value] = match value.get("parameters") {
            None => &[],
            Some(Value::Array(list)) => list,
            Some(_) => {
                self.problems
                    .push(CustomizationError::InvalidRustTypeParameters { location });
                return Ok(None);
            }
        };
        let base: String = base_name(flat, context, self.settings.root_name.as_deref());
        let mut parameters: Vec<TypeId> = Vec::with_capacity(list.len());
        for (i, parameter) in list.iter().enumerate() {
            let id: TypeId = match parameter {
                Value::Bool(true) => self.any(),
                Value::Object(_) => {
                    let Some(index) = self.raw.of_value(parameter) else {
                        unreachable!("every parameter object of a counted extension is parsed")
                    };
                    let parameter: &'r JsonSchema = self.raw.parsed[index].as_ref();
                    // The parameter sits at no schema location the validator evaluates: the
                    // extension's own subschema validates the value.
                    let at: String = format!(
                        "{BUILT}{}",
                        pointer_push(
                            &pointer_push(&pointer_push(&pointer, RUST_TYPE), "parameters"),
                            &i.to_string()
                        )
                    );
                    self.request(
                        Request {
                            conjuncts: vec![Conjunct {
                                schema: parameter,
                                scope: self.registry.enter(scope, parameter),
                                pointer: at.clone(),
                                skip: 0,
                            }],
                            mask: all_types(),
                        },
                        &Context {
                            schema_index: self.schema_index,
                            origin: at,
                            key_name: Some(format!("{base}_Parameter")),
                            parent: context.parent.clone(),
                            is_root: false,
                            definition: None,
                            spare: None,
                        },
                    )?
                }
                _ => {
                    self.problems
                        .push(CustomizationError::InvalidRustTypeParameter {
                            location: location.clone(),
                            index: i,
                        });
                    return Ok(None);
                }
            };
            parameters.push(id);
        }
        Ok(Some(TypeNode::External {
            path,
            conversion: None,
            parameters,
        }))
    }

    /// The annotations of `flat`, with `default` only under the `schema_defaults` setting.
    fn annotations(&self, flat: &Flat<'_>) -> Annotations {
        annotations_of(flat, self.registry, self.settings.schema_defaults)
    }

    /// Builds the node for a reserved id.
    fn build_node(
        &mut self,
        flat: &Flat<'r>,
        mask: TypeSet,
        context: &Context,
    ) -> CodeGenResult<TypeNode> {
        let annotations: Annotations = self.annotations(flat);
        if flat.never {
            return Ok(uninhabited(annotations));
        }
        if let Some(node) = self.user_type(flat, context)? {
            return Ok(node);
        }
        // A union keyword: one variant per branch, with the other conjuncts distributed in.
        if let Some((owner, kind, branches)) = first_union(flat, self.registry) {
            let on_loop: Option<LoopUnion<'r>> = self.loop_union(&flat.conjuncts, owner, kind)?;
            if on_loop.as_ref().is_none_or(LoopUnion::is_as_written)
                && let Some(node) = self.compose_ref_union(flat, mask, context, &annotations)?
            {
                return Ok(node);
            }
            return self.build_union(
                flat,
                mask,
                context,
                (owner, kind, branches),
                on_loop,
                annotations,
            );
        }
        let facts: Facts = Facts::of(flat, mask, self.registry, self.raw, &self.members);
        if let Some(values) = facts.enum_values {
            let (nullable, values): (bool, Vec<Value>) = split_null(values);
            if nullable && !values.is_empty() {
                let inner: TypeId =
                    self.request_masked(flat, mask.without(JsonType::Null), context)?;
                return Ok(TypeNode::Option(inner));
            }
            if nullable {
                return Ok(TypeNode::Null);
            }
            return value_enum(values, annotations).map_err(|number: String| {
                let location: Option<String> = self.number_location(flat, &number);
                CodeGenError::InexactNumber { number, location }
            });
        }
        let types: TypeSet = facts.types;
        if types.is_empty() {
            return Ok(uninhabited(annotations));
        }
        if facts.unconstrained {
            return Ok(TypeNode::Any);
        }
        let non_null: TypeSet = types.without(JsonType::Null);
        if types.contains(JsonType::Null) && !non_null.is_empty() {
            let inner: TypeId = self.request_masked(flat, non_null, context)?;
            return Ok(TypeNode::Option(inner));
        }
        if non_null.len() > 1 {
            let mut variants: Vec<Variant> = Vec::new();
            for ty in non_null.iter() {
                let inner: TypeId = self.request_masked(flat, TypeSet::from(ty), context)?;
                variants.push(Variant {
                    ty: inner,
                    title: None,
                    label: None,
                    is_ref: false,
                    branches: Vec::new(),
                    tag_values: Vec::new(),
                    tag_default: false,
                });
            }
            return Ok(TypeNode::Union(UnionNode {
                kind: UnionKind::TypeArray,
                variants,
                tag: None,
                annotations,
            }));
        }
        let Some(ty) = types.single() else {
            return Ok(TypeNode::Any);
        };
        let node: TypeNode = match ty {
            JsonType::Null => TypeNode::Null,
            JsonType::Boolean => TypeNode::Boolean,
            JsonType::Integer => match facts.integer_range() {
                (Some(lo), Some(hi)) if lo > hi => uninhabited(annotations),
                _ => TypeNode::Integer(facts.integer_width(), self.integer_semantics(flat)),
            },
            JsonType::Number if facts.number_range_is_empty() => uninhabited(annotations),
            JsonType::Number => TypeNode::Number,
            JsonType::String => TypeNode::String {
                format: self.string_format(flat, &facts),
                constraints: facts.string_constraints.clone(),
            },
            JsonType::Array => self.build_array(&facts, context, &annotations)?,
            JsonType::Object => self.build_object(flat, &facts, context, annotations)?,
        };
        Ok(node)
    }

    /// The array node of `facts`: its items' node (any value when nothing constrains them),
    /// `uniqueItems`, its other constraints, and its `default`.
    fn build_array(
        &mut self,
        facts: &Facts<'r>,
        context: &Context,
        annotations: &Annotations,
    ) -> CodeGenResult<TypeNode> {
        let items: TypeId = if facts.items.is_empty() {
            self.any()
        } else {
            let conjuncts: Vec<Conjunct<'r>> = facts.items.clone();
            let pointer: String = conjuncts[0].pointer.clone();
            let key: Option<Spare> = context.definition_key();
            self.request(
                Request {
                    conjuncts,
                    mask: all_types(),
                },
                &Context {
                    schema_index: self.schema_index,
                    origin: pointer,
                    key_name: context.key_name.as_deref().map(singular),
                    parent: context
                        .parent
                        .clone()
                        .or_else(|| key.as_ref().map(|key| key.text.clone())),
                    is_root: false,
                    definition: None,
                    spare: key.map(|key| Spare {
                        tier: NameTier::SpareItem,
                        text: singular(&key.text),
                    }),
                },
            )?
        };
        Ok(TypeNode::Array {
            items,
            unique: facts.unique_items,
            constraints: facts.array_constraints.clone(),
            default: annotations.default.clone(),
        })
    }

    /// The conjunction `S ∧ R`, where `R` is a `$ref` target holding a union, as a struct of
    /// `S`'s properties with `R`'s own node flattened in ([`ObjectNode::rest`]), instead of `R`'s
    /// union distributed over `S` (DESIGN.md, *allOf*). Distributing copies `S` into every
    /// variant and builds a new merged node for each, so definitions that each reach the
    /// previous one through `allOf` and a union multiply: n of them gave 2^n structs (#552).
    /// Composing reuses `R`'s node, built once for its definition.
    ///
    /// `None` (distribute as before) unless the split keeps every type and every validation
    /// result: exactly one such `R`; `S` is an object-only struct with properties and no union
    /// of its own; and both sides are *key-local* ([`Builder::instance_keys`]) with disjoint
    /// keys, `required` included, so `R` read from the keys `S` leaves (a new value) accepts
    /// what it would accept from the whole instance.
    fn compose_ref_union(
        &mut self,
        flat: &Flat<'r>,
        mask: TypeSet,
        context: &Context,
        annotations: &Annotations,
    ) -> CodeGenResult<Option<TypeNode>> {
        if flat.never || !mask.contains(JsonType::Object) {
            return Ok(None);
        }
        // The `$ref` targets whose own conjunction holds a union, each with that conjunction.
        let mut unions: Vec<(Conjunct<'r>, Flat<'r>)> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        for target in flat.refs.iter() {
            if !seen.insert(address(target.schema)) {
                continue;
            }
            let own: Flat<'r> = self.flatten(vec![target.clone()])?;
            if first_union(&own, self.registry).is_some_and(|(_, _, branches)| branches.len() > 1) {
                unions.push((target.clone(), own));
            }
        }
        let [(target, own)] = unions.as_slice() else {
            return Ok(None);
        };
        let reached: HashSet<usize> = own.conjuncts.iter().map(|c| address(c.schema)).collect();
        let rest: Flat<'r> = Flat {
            conjuncts: flat
                .conjuncts
                .iter()
                .filter(|c| !reached.contains(&address(c.schema)))
                .cloned()
                .collect(),
            annotation_only: Vec::new(),
            never: false,
            refs: Refs::list(Vec::new()),
            seed: None,
            answers: false,
        };
        if rest.conjuncts.is_empty() || first_union(&rest, self.registry).is_some() {
            return Ok(None);
        }
        let facts: Facts<'r> = Facts::of(&rest, mask, self.registry, self.raw, &self.members);
        if facts.types != TypeSet::from(JsonType::Object)
            || facts.unconstrained
            || facts.enum_values.is_some()
            || facts.deny_unknown
            || !facts.additional.is_empty()
            || facts.properties.values().all(|p| p.forbidden)
        {
            return Ok(None);
        }
        let (Some(own_keys), Some(rest_keys)) = (
            self.instance_keys(std::slice::from_ref(target), true)?,
            self.instance_keys(&rest.conjuncts, false)?,
        ) else {
            return Ok(None);
        };
        // Every key `S` names, `required` included: a key `S` requires but only `R` declares
        // gets no field of `S`, so splitting would drop the requirement.
        if !rest_keys.is_disjoint(&own_keys) {
            return Ok(None);
        }
        // `R` is one type beside `null`, and not one a struct can read its other keys into (an
        // array, a string, any value): that one branch joins `S`, which reads only objects.
        if let Some(only) = self.only_unheld_branch(own)? {
            let merged: Flat<'r> = Flat {
                conjuncts: rest.conjuncts.into_iter().chain(only.conjuncts).collect(),
                never: only.never,
                ..rest
            };
            return self
                .build_node(&merged, TypeSet::from(JsonType::Object), context)
                .map(Some);
        }
        let TypeNode::Object(mut object) =
            self.build_object(flat, &facts, context, annotations.clone())?
        else {
            return Ok(None);
        };
        let held: TypeId = self.request(
            Request {
                conjuncts: vec![target.clone()],
                mask: all_types(),
            },
            &Context {
                schema_index: self.schema_index,
                origin: target.pointer.clone(),
                key_name: None,
                parent: None,
                is_root: false,
                definition: None,
                spare: None,
            },
        )?;
        object.deny_unknown = false;
        object.additional = None;
        object.rest = Some(held);
        Ok(Some(TypeNode::Object(object)))
    }

    /// The conjunction `flat`, which holds a union, with that union's only branch besides `null`
    /// in place of the union (and so on while that branch is such a union too), when its type
    /// reads no object keys: a struct cannot hold it as its `#[serde(flatten)]` field. `None`
    /// when it can: a struct, a map, or an enum (a union of several other branches, or of `null`
    /// alone).
    fn only_unheld_branch(&self, flat: &Flat<'r>) -> CodeGenResult<Option<Flat<'r>>> {
        let mut flat: Flat<'r> = flat.clone();
        let mut seen: HashSet<Vec<(usize, u8)>> = HashSet::new();
        while let Some((owner, kind, _)) = first_union(&flat, self.registry) {
            // A union that leads back to itself has no branch to end at.
            if !seen.insert(flat.keys()) {
                return Ok(None);
            }
            let mut live: Vec<Conjunct<'r>> = Vec::new();
            let mut nullable: bool = false;
            for (_, branch) in self.union_branches(&flat.conjuncts[owner], kind) {
                if self.is_null_only(&branch)? {
                    nullable = true;
                } else {
                    live.push(branch);
                }
            }
            if !nullable || live.len() != 1 {
                return Ok(None);
            }
            let mut conjuncts: Vec<Conjunct<'r>> = flat.conjuncts;
            conjuncts[owner].skip |= consumed_bit(kind);
            conjuncts.append(&mut live);
            flat = self.flatten(conjuncts)?;
        }
        let facts: Facts<'r> =
            Facts::of(&flat, all_types(), self.registry, self.raw, &self.members);
        let value: Option<JsonType> = facts.types.without(JsonType::Null).single();
        let unheld: bool = !flat.never
            && (facts.unconstrained || value.is_some_and(|value| value != JsonType::Object));
        Ok(unheld.then_some(flat))
    }

    /// Whether a schema of the conjunction `seeds` start (`$ref` and `allOf` followed) has
    /// `readOnly: true` or `writeOnly: true` ([`ReadWriteOnly::Optional`]). Every such schema
    /// applies at the property's location, so its annotation describes the property; a `$ref`'s
    /// siblings count only where the dialect evaluates them.
    fn read_or_write_only(&self, seeds: &[Conjunct<'r>]) -> CodeGenResult<bool> {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut stack: Vec<(&'r JsonSchema, Scope)> =
            seeds.iter().map(|c| (c.schema, c.scope)).collect();
        while let Some((s, scope)) = stack.pop() {
            if !seen.insert(std::ptr::from_ref(s) as usize) {
                continue;
            }
            let keywords: Keywords<'r> = Keywords::of(s, self.registry.dialect(scope));
            if keywords.siblings()
                && ["readOnly", "writeOnly"]
                    .iter()
                    .any(|k| s.extensions.get(*k) == Some(&Value::Bool(true)))
            {
                return Ok(true);
            }
            if let Some(ref_str) = s.ref_.as_deref() {
                let resolved = self.registry.resolve(scope, ref_str).map_err(|e| {
                    CodeGenError::RefResolution {
                        ref_str: ref_str.to_string(),
                        reason: e.to_string(),
                    }
                })?;
                if let SchemaRef::Object(t) = resolved.schema {
                    stack.push((t, self.registry.enter(resolved.scope, t)));
                }
            }
            for branch in keywords.all_of().into_iter().flatten() {
                if let Schema::Object(b) = branch {
                    stack.push((b, self.registry.enter(scope, b)));
                }
            }
        }
        Ok(false)
    }

    /// The keys that `seeds` (with `$ref`, `allOf`, `anyOf` and `oneOf` followed when `follow`)
    /// name in `properties` or `required`, or `None` unless they are *key-local*: whether an
    /// instance is valid depends only on the values of those keys (and that it is an object).
    /// Keywords that look at other keys, the key set or the whole value
    /// (`additionalProperties`, `patternProperties`, `minProperties`, `not`, `if`, `const`,
    /// `enum`, ...) or a user type rule it out.
    fn instance_keys(
        &self,
        seeds: &[Conjunct<'r>],
        follow: bool,
    ) -> CodeGenResult<Option<BTreeSet<&'r str>>> {
        const WHOLE_VALUE: [&str; 16] = [
            "patternProperties",
            "propertyNames",
            "minProperties",
            "maxProperties",
            "dependentRequired",
            "dependentSchemas",
            "dependencies",
            "unevaluatedProperties",
            "not",
            "disallow",
            "if",
            "then",
            "else",
            "$dynamicRef",
            "$recursiveRef",
            "unevaluatedItems",
        ];
        let mut keys: BTreeSet<&'r str> = BTreeSet::new();
        let mut seen: HashSet<usize> = HashSet::new();
        let mut stack: Vec<(&'r JsonSchema, Scope)> =
            seeds.iter().map(|c| (c.schema, c.scope)).collect();
        while let Some((s, scope)) = stack.pop() {
            if !seen.insert(std::ptr::from_ref(s) as usize) {
                continue;
            }
            let keywords: Keywords<'r> = Keywords::of(s, self.registry.dialect(scope));
            if !matches!(
                keywords.additional_properties(),
                None | Some(Schema::Bool(true))
            ) || keywords.enum_values().is_some()
                || keywords.const_value().is_some()
                || (self.rust_types && s.extensions.contains_key(RUST_TYPE))
                || WHOLE_VALUE.iter().any(|k| keywords.raw(k).is_some())
                || keywords.properties().values().any(|property| {
                    property.as_object().is_some_and(|p| {
                        self.members
                            .asks_for_others(self.registry, keywords.dialect(), p, scope)
                    })
                })
            {
                return Ok(None);
            }
            keys.extend(keywords.properties().keys().map(String::as_str));
            keys.extend(
                keywords
                    .required()
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
            if !follow {
                continue;
            }
            if let Some(ref_str) = s.ref_.as_deref() {
                let resolved = self.registry.resolve(scope, ref_str).map_err(|e| {
                    CodeGenError::RefResolution {
                        ref_str: ref_str.to_string(),
                        reason: e.to_string(),
                    }
                })?;
                if let SchemaRef::Object(t) = resolved.schema {
                    stack.push((t, self.registry.enter(resolved.scope, t)));
                }
            }
            for list in [keywords.all_of(), keywords.any_of(), keywords.one_of()]
                .into_iter()
                .flatten()
            {
                for branch in list {
                    if let Schema::Object(b) = branch {
                        stack.push((b, self.registry.enter(scope, b)));
                    }
                }
            }
        }
        Ok(Some(keys))
    }

    /// A node for an object: a struct when it has properties or forbids others, else a map.
    fn build_object(
        &mut self,
        flat: &Flat<'r>,
        facts: &Facts<'r>,
        context: &Context,
        annotations: Annotations,
    ) -> CodeGenResult<TypeNode> {
        let mut fields: Vec<Field> = Vec::new();
        // Once per object, not per property: it scans every conjunct (n `allOf` branches).
        let parent: String = parent_name(flat, context, self.settings);
        for (key, property) in &facts.properties {
            if property.forbidden {
                continue;
            }
            let ty: TypeId = if property.conjuncts.is_empty() {
                self.any()
            } else {
                let pointer: String = property.conjuncts[0].pointer.clone();
                self.request(
                    Request {
                        conjuncts: property.conjuncts.clone(),
                        mask: all_types(),
                    },
                    &Context {
                        schema_index: self.schema_index,
                        origin: pointer,
                        key_name: Some(key.clone()),
                        parent: Some(parent.clone()),
                        is_root: false,
                        definition: None,
                        spare: None,
                    },
                )?
            };
            let required: bool = property.required
                && !(self.settings.read_write_only == ReadWriteOnly::Optional
                    && self.read_or_write_only(&property.conjuncts)?);
            fields.push(Field {
                json_key: key.clone(),
                ty,
                required,
                default: property.default.clone(),
                description: property.description.clone(),
                deprecated: property.deprecated,
            });
        }
        // Keys the schema does not name: kept in a map field unless `additionalProperties` is
        // `false` (or a setting overrides the schema).
        let override_mode: Option<UnknownProperties> = self.settings.unknown_properties;
        let deny_unknown: bool =
            facts.deny_unknown && override_mode != Some(UnknownProperties::Capture);
        // A conjunct that denies them wins over the types others give them: no such key is valid.
        let additional: Option<TypeId> =
            if override_mode == Some(UnknownProperties::Drop) || deny_unknown {
                None
            } else if !facts.additional.is_empty() {
                let pointer: String = facts.additional[0].pointer.clone();
                let base: String = base_name(flat, context, self.settings.root_name.as_deref());
                Some(self.request(
                    Request {
                        conjuncts: facts.additional.clone(),
                        mask: all_types(),
                    },
                    &Context {
                        schema_index: self.schema_index,
                        origin: pointer,
                        key_name: Some(format!("{base}_Value")),
                        parent: context.parent.clone(),
                        is_root: false,
                        definition: None,
                        spare: None,
                    },
                )?)
            } else {
                Some(self.any())
            };
        if fields.is_empty() && !deny_unknown {
            let values: TypeId = match additional {
                Some(values) => values,
                None => self.any(),
            };
            return Ok(TypeNode::Map {
                values,
                default: annotations.default,
            });
        }
        Ok(TypeNode::Object(ObjectNode {
            fields,
            deny_unknown,
            additional,
            rest: None,
            annotations,
        }))
    }

    /// The union of `flat`'s conjunct `owner` with every other conjunct distributed into its
    /// `branches`, or those `on_loop` gives. When the conjunction answers the union
    /// ([`Builder::loop_union`]), a last variant is the conjunction without the union, which takes
    /// every value the others do not. It also accepts what they accept, and two branches that
    /// stand for the branches of one inside them can both hold, so the variants of such a union
    /// are an `anyOf`'s whatever the keyword; validation still applies the keyword itself.
    #[expect(clippy::too_many_lines)]
    fn build_union(
        &mut self,
        flat: &Flat<'r>,
        mask: TypeSet,
        context: &Context,
        (owner, keyword_kind, branches): (usize, UnionKind, &'r [Schema]),
        on_loop: Option<LoopUnion<'r>>,
        annotations: Annotations,
    ) -> CodeGenResult<TypeNode> {
        let mut consumed: u8 = consumed_bit(keyword_kind);
        if on_loop.is_some() {
            consumed |= skip::ON_LOOP;
        }
        let as_written: bool = on_loop.as_ref().is_none_or(LoopUnion::is_as_written);
        let kind: UnionKind = if as_written {
            keyword_kind
        } else {
            UnionKind::AnyOf
        };
        // Every other conjunct (and the owner without this keyword) applies to each variant;
        // annotations stay on the union.
        let mut carried: Vec<Conjunct<'r>> = flat
            .conjuncts
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut c: Conjunct<'r> = c.clone();
                if i == owner {
                    c.skip |= consumed;
                }
                c.skip |= skip::ANNOTATIONS | skip::REF | skip::ALL_OF;
                c
            })
            .filter(|c| c.skips(skip::ON_LOOP) || contributes(&c.keywords(self.registry), c.skip))
            .collect();
        // With no shape to carry, a variant is its branch's own type.
        if !carried
            .iter()
            .any(|c| contributes(&c.keywords(self.registry), c.skip))
        {
            carried.clear();
        }
        let owner_conjunct: &Conjunct<'r> = &flat.conjuncts[owner];
        let tags: Option<DiscriminatorTags> = if as_written {
            self.union_tags(owner_conjunct, branches)
        } else {
            None
        };
        let answered: bool = on_loop.as_ref().is_some_and(|union| union.answered);
        let mut around: Around<'r> = Around::default();
        let (mut live, count): (Vec<(usize, Conjunct<'r>)>, usize) = match on_loop {
            None => (
                self.union_branches(owner_conjunct, keyword_kind),
                branches.len(),
            ),
            Some(union) => {
                let mut live: Vec<(usize, Conjunct<'r>)> = Vec::new();
                for branch in union.branches {
                    if let Some(types) = branch.types {
                        around.types.insert(branch.index, types);
                    }
                    if !branch.around.is_empty() {
                        around.conjuncts.insert(branch.index, branch.around);
                    }
                    live.push((branch.index, branch.conjunct));
                }
                (live, union.count)
            }
        };
        // Its index and target: it validates as the union, which it answers.
        let without_union: Option<WithoutUnion> = answered.then(|| {
            let target: Vec<Option<ValidationTarget>> = if self.settings.self_validating {
                vec![self.validation_target(flat).map(|(target, _)| target)]
            } else {
                Vec::new()
            };
            (count, target)
        });
        if answered {
            // `true` adds nothing to the carried conjuncts.
            live.push((
                count,
                Conjunct {
                    schema: empty_schema(),
                    scope: owner_conjunct.scope,
                    pointer: pointer_push(
                        &union_pointer(owner_conjunct, keyword_kind),
                        &count.to_string(),
                    ),
                    skip: 0,
                },
            ));
        }
        // `anyOf` / `oneOf` with `null` branches and others: an optional value of the others. An
        // `Option` reads `null` unchecked, so when self-validating, a `null` branch with validation
        // keywords around it stays a variant.
        let nulls: Vec<bool> = live
            .iter()
            .map(|(i, c)| {
                let checked: bool =
                    self.settings.self_validating && around.conjuncts.contains_key(i);
                Ok(!checked && self.is_null_only(c)?)
            })
            .collect::<CodeGenResult<Vec<bool>>>()?;
        let others: usize = nulls.iter().filter(|null| !**null).count();
        if others == 0 || others == live.len() {
            return self.union_of(
                flat,
                mask,
                context,
                kind,
                &carried,
                live,
                tags.as_ref(),
                (without_union.as_ref(), &around),
                annotations,
            );
        }
        let rest: Vec<(usize, Conjunct<'r>)> = live
            .into_iter()
            .zip(nulls)
            .filter(|(_, null)| !null)
            .map(|(branch, _)| branch)
            .collect();
        if let [(index, value)] = rest.as_slice() {
            // The root stays with the value's type: `null` aside, it is the root's type.
            let mut conjuncts: Vec<Conjunct<'r>> = flat
                .conjuncts
                .iter()
                .filter(|c| c.skips(skip::KEEPS_SCOPE))
                .chain(&carried)
                .cloned()
                .collect();
            conjuncts.extend(around.with(*index, value));
            // The `Option` holds `null`, so its value's type need not.
            let mask: TypeSet = around.types.get(index).map_or(mask, |types| {
                mask_within(mask, *types).without(JsonType::Null)
            });
            let inner: TypeId = self.request(
                Request { conjuncts, mask },
                &Context {
                    schema_index: self.schema_index,
                    origin: value.pointer.clone(),
                    key_name: context.key_name.clone(),
                    parent: context.parent.clone(),
                    is_root: context.is_root,
                    definition: None,
                    spare: context.definition_key(),
                },
            )?;
            if self.settings.self_validating
                && carried.is_empty()
                && self.is_plain_nullable(flat, owner, kind, branches, *index, value)?
            {
                self.plain_nullable = Some(inner);
            }
            return Ok(TypeNode::Option(inner));
        }
        // Several others: their union, validated as the whole union (`null` never reaches it).
        let inner: TypeNode = self.union_of(
            flat,
            mask.without(JsonType::Null),
            context,
            kind,
            &carried,
            rest,
            tags.as_ref(),
            (without_union.as_ref(), &around),
            annotations,
        )?;
        let id: TypeId = self.graph.push(inner);
        if self.settings.self_validating
            && let Some((target, sources)) = self.validation_target(flat)
        {
            self.graph.targets[id.index()] = Some(target);
            self.sources.insert(id, sources);
        }
        if self.settings.schema_defaults {
            self.graph.default_targets[id.index()] =
                self.validation_target(flat).map(|(target, _)| target);
        }
        self.add_intrinsic_proposals(id, flat, context);
        self.add_context_proposals(id, context);
        Ok(TypeNode::Option(id))
    }

    /// The conjunct of a union's branch `i` (at `base_pointer`/`i`); `None` for a `false` branch.
    fn branch_conjunct(
        &self,
        owner: &Conjunct<'r>,
        base_pointer: &str,
        i: usize,
        branch: &'r Schema,
    ) -> Option<Conjunct<'r>> {
        let pointer: String = pointer_push(base_pointer, &i.to_string());
        match branch {
            Schema::Bool(false) => None,
            Schema::Bool(true) => Some(Conjunct {
                schema: empty_schema(),
                scope: owner.scope,
                pointer,
                skip: 0,
            }),
            Schema::Object(b) => Some(Conjunct {
                schema: b,
                scope: self.registry.enter(owner.scope, b),
                pointer,
                skip: 0,
            }),
        }
    }

    /// The union's discriminator tags, read only under `Discriminators::Tagged` without
    /// self-validation (a self-validating union already picks the branch the spec accepts).
    fn union_tags(
        &self,
        owner: &Conjunct<'r>,
        branches: &'r [Schema],
    ) -> Option<DiscriminatorTags> {
        if self.settings.discriminators == Discriminators::Tagged && !self.settings.self_validating
        {
            self.discriminator_tags(owner, branches)
        } else {
            None
        }
    }

    /// The key name of union branch `i` of `base_name`: `{base}_{label}` for a labelled branch,
    /// else `{base}_Variant{i}`. Under `PropertyKeyFirst` the key outranks the title, and a
    /// position is no property key, so an unlabelled titled branch takes its title
    /// (`GeoJsonPoint`), as it does under `TitleFirst`, instead of `GeometryVariant1`.
    fn branch_key_name(
        &self,
        base_name: &str,
        i: usize,
        label: Option<&str>,
        title: Option<&str>,
    ) -> String {
        match (label, title) {
            (Some(label), _) => format!("{base_name}_{label}"),
            (None, Some(title))
                if self.settings.model_name_source == ModelNameSource::PropertyKeyFirst =>
            {
                title.to_string()
            }
            (None, _) => format!("{base_name}_Variant{i}"),
        }
    }

    /// The union of `live` (branch index, conjunct), each with the `carried` conjuncts. The branch
    /// at the index of `without_union` stands for the carried conjuncts alone, and validates at the
    /// targets there. `around` holds what the unions a branch was read through add to it.
    #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
    fn union_of(
        &mut self,
        flat: &Flat<'r>,
        mask: TypeSet,
        context: &Context,
        kind: UnionKind,
        carried: &[Conjunct<'r>],
        live: Vec<(usize, Conjunct<'r>)>,
        tags: Option<&DiscriminatorTags>,
        (without_union, around): (Option<&WithoutUnion>, &Around<'r>),
        annotations: Annotations,
    ) -> CodeGenResult<TypeNode> {
        // Branches that are sets of strings (`enum` / `const`) become one string enum with all
        // their values: the whole union when every branch is one, else one variant in place of
        // the first. Distinct strings never overlap, so this is exact for `oneOf` and `anyOf`.
        let string_values: Vec<Option<Vec<Value>>> =
            self.branch_string_values(carried, &live, around)?;
        if !live.is_empty() && string_values.iter().all(Option::is_some) {
            return Ok(TypeNode::Enum(super::EnumNode {
                values: sort_values(dedup_values(
                    string_values.into_iter().flatten().flatten().collect(),
                )),
                annotations,
            }));
        }
        let string_branches: usize = string_values.iter().filter(|v| v.is_some()).count();
        let all_strings: Vec<Value> = string_values.iter().flatten().flatten().cloned().collect();
        // A self-validating union still validates each merged branch at its own location; the
        // branches share the enum's variant.
        let mut merged: Vec<Option<ValidationTarget>> = Vec::new();
        if string_branches >= 2 && self.settings.self_validating {
            for ((i, branch), strings) in live.iter().zip(&string_values) {
                if strings.is_some() {
                    let mut conjuncts: Vec<Conjunct<'r>> = carried.to_vec();
                    conjuncts.extend(around.with(*i, branch));
                    let flat: Flat<'r> = self.flatten(conjuncts)?;
                    merged.push(self.validation_target(&flat).map(|(target, _)| target));
                }
            }
        }
        let base_name: String = base_name(flat, context, self.settings.root_name.as_deref());
        let mut variants: Vec<Variant> = Vec::new();
        let mut combined_done: bool = false;
        let labels: Vec<Option<String>> = variant_labels(
            &base_name,
            &live,
            &string_values,
            self.registry,
            &self.members,
        );
        let parent: String = parent_name(flat, context, self.settings);
        for (((i, branch), strings), label) in live.into_iter().zip(string_values).zip(labels) {
            if string_branches >= 2 && strings.is_some() {
                if combined_done {
                    continue;
                }
                combined_done = true;
                let ty: TypeId = self.graph.push(TypeNode::Enum(super::EnumNode {
                    values: sort_values(dedup_values(all_strings.clone())),
                    annotations: Annotations::default(),
                }));
                self.add_context_proposals(
                    ty,
                    &Context {
                        schema_index: self.schema_index,
                        origin: branch.pointer.clone(),
                        key_name: Some(format!("{base_name}_Variant{i}")),
                        parent: Some(parent.clone()),
                        is_root: false,
                        definition: None,
                        spare: None,
                    },
                );
                variants.push(Variant {
                    ty,
                    title: None,
                    label: None,
                    is_ref: false,
                    branches: std::mem::take(&mut merged),
                    tag_values: Vec::new(),
                    tag_default: false,
                });
                continue;
            }
            let title: Option<String> = if branch.schema.ref_.is_none() {
                non_empty(branch.schema.title.as_deref())
            } else {
                None
            };
            let origin: String = branch.pointer.clone();
            let is_ref: bool = branch.schema.ref_.is_some();
            let key_name: String =
                self.branch_key_name(&base_name, i, label.as_deref(), title.as_deref());
            // A union that answers itself has validated the value as a whole, so a variant only has
            // to tell whether its branch holds too.
            let targets: Option<Vec<Option<ValidationTarget>>> = match without_union {
                Some((index, target)) if *index == i => Some(target.clone()),
                Some(_) if self.settings.self_validating => {
                    let alone: Flat<'r> = self.flatten(around.with(i, &branch))?;
                    Some(vec![
                        self.validation_target(&alone).map(|(target, _)| target),
                    ])
                }
                _ => None,
            };
            let mut conjuncts: Vec<Conjunct<'r>> = carried.to_vec();
            conjuncts.extend(around.with(i, &branch));
            let mask: TypeSet = around
                .types
                .get(&i)
                .map_or(mask, |types| mask_within(mask, *types));
            let ty: TypeId = self.request(
                Request { conjuncts, mask },
                &Context {
                    schema_index: self.schema_index,
                    origin,
                    key_name: Some(key_name),
                    parent: Some(parent.clone()),
                    is_root: false,
                    definition: None,
                    spare: None,
                },
            )?;
            let (tag_values, tag_default): (Vec<String>, bool) = DiscriminatorTags::of(tags, i);
            variants.push(Variant {
                ty,
                title,
                label,
                is_ref,
                branches: targets.unwrap_or_default(),
                tag_values,
                tag_default,
            });
        }
        Ok(TypeNode::Union(UnionNode {
            kind,
            variants,
            tag: tags.map(|tags| tags.property.clone()),
            annotations,
        }))
    }

    /// The tag values of `branches` (the owner's `oneOf` / `anyOf`) from the owner's
    /// `discriminator`, when it gives every branch at least one: a string `propertyName`, every
    /// branch a `$ref`, each `mapping` value (a reference) naming one of the branches' targets,
    /// a branch no `mapping` value names taking its target's `$defs` / `definitions` /
    /// `components/schemas` key (the implicit mapping), no value naming two branches, and a
    /// `defaultMapping`, when present, naming one of the branches. `None` otherwise: the union
    /// stays untagged.
    fn discriminator_tags(
        &self,
        owner: &Conjunct<'r>,
        branches: &'r [Schema],
    ) -> Option<DiscriminatorTags> {
        let Some(Value::Object(discriminator)) = owner.schema.extensions.get("discriminator")
        else {
            return None;
        };
        let Some(Value::String(property)) = discriminator.get("propertyName") else {
            return None;
        };
        // Each branch's `$ref` string and target (its address and location).
        let mut targets: Vec<(&'r str, *const JsonSchema, &'r [String])> = Vec::new();
        for branch in branches {
            let Schema::Object(branch) = branch else {
                return None;
            };
            let reference: &'r str = branch.ref_.as_deref()?;
            let scope: Scope = self.registry.enter(owner.scope, branch);
            let (target, pointer) = self.reference_target(scope, reference)?;
            targets.push((reference, target, pointer));
        }
        // The branch a mapping value (a reference) names: one whose `$ref` is written the same,
        // else one whose target the value resolves to.
        let branch_of = |value: &str| -> Option<usize> {
            if let Some(index) = targets
                .iter()
                .position(|(reference, _, _)| *reference == value)
            {
                return Some(index);
            }
            let (target, _) = self.reference_target(owner.scope, value)?;
            targets
                .iter()
                .position(|(_, other, _)| std::ptr::eq(*other, target))
        };
        let mut values: Vec<Vec<String>> = vec![Vec::new(); targets.len()];
        match discriminator.get("mapping") {
            None => {}
            Some(Value::Object(mapping)) => {
                for (value, reference) in mapping {
                    let Value::String(reference) = reference else {
                        return None;
                    };
                    values[branch_of(reference)?].push(value.clone());
                }
            }
            Some(_) => return None,
        }
        for (branch_values, (_, _, pointer)) in values.iter_mut().zip(&targets) {
            if branch_values.is_empty() {
                let name: &String = match *pointer {
                    [container, name] if container == "$defs" || container == "definitions" => name,
                    [components, schemas, name]
                        if components == "components" && schemas == "schemas" =>
                    {
                        name
                    }
                    _ => return None,
                };
                branch_values.push(name.clone());
            }
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        if !values.iter().flatten().all(|value| seen.insert(value)) {
            return None;
        }
        let default: Option<usize> = match discriminator.get("defaultMapping") {
            None => None,
            Some(Value::String(reference)) => Some(branch_of(reference)?),
            Some(_) => return None,
        };
        Some(DiscriminatorTags {
            property: property.clone(),
            branches: values
                .into_iter()
                .enumerate()
                .map(|(i, values)| (values, default == Some(i)))
                .collect(),
        })
    }

    /// The address and location of the object schema `reference` resolves to from `scope`;
    /// `None` when it does not resolve or is a boolean schema.
    fn reference_target(
        &self,
        scope: Scope,
        reference: &str,
    ) -> Option<(*const JsonSchema, &'r [String])> {
        let resolved = self.registry.resolve(scope, reference).ok()?;
        match resolved.schema {
            SchemaRef::Object(target) => Some((std::ptr::from_ref(target), resolved.pointer)),
            SchemaRef::Bool(_) => None,
        }
    }

    /// Per branch, its values when the branch (with the carried conjuncts) is a string `enum` /
    /// `const` and nothing else constrains it.
    fn branch_string_values(
        &self,
        carried: &[Conjunct<'r>],
        live: &[(usize, Conjunct<'r>)],
        around: &Around<'r>,
    ) -> CodeGenResult<Vec<Option<Vec<Value>>>> {
        let mut out: Vec<Option<Vec<Value>>> = Vec::with_capacity(live.len());
        for (i, branch) in live {
            let mut conjuncts: Vec<Conjunct<'r>> = carried.to_vec();
            conjuncts.extend(around.with(*i, branch));
            let flat: Flat<'r> = self.flatten(conjuncts)?;
            if flat.never || first_union(&flat, self.registry).is_some() {
                out.push(None);
                continue;
            }
            let facts: Facts<'r> =
                Facts::of(&flat, all_types(), self.registry, self.raw, &self.members);
            out.push(
                facts
                    .enum_values
                    .filter(|v| !v.is_empty() && v.iter().all(Value::is_string)),
            );
        }
        Ok(out)
    }

    /// Whether `flat`'s union (at conjunct `owner`) is a plain nullable union, given its one
    /// non-null branch `value` (at `index`) and nothing carried beside it: exactly that branch
    /// and `{"type": "null"}`, no conjunct asserting what the type graph does not model, and for
    /// `oneOf` a `value` that rejects `null` (else `null` matches both branches, and the union
    /// rejects it). Such a union holds `null` and exactly the values `value` holds, so as a
    /// variant it validates at `value`'s target and takes `null` directly (see
    /// [`TypeGraph::plain_nullables`]).
    fn is_plain_nullable(
        &self,
        flat: &Flat<'r>,
        owner: usize,
        kind: UnionKind,
        branches: &'r [Schema],
        index: usize,
        value: &Conjunct<'r>,
    ) -> CodeGenResult<bool> {
        let [first, second] = branches else {
            return Ok(false);
        };
        let null: &Schema = if index == 0 { second } else { first };
        let Schema::Object(null) = null else {
            return Ok(false);
        };
        let owner_conjunct: &Conjunct<'r> = &flat.conjuncts[owner];
        let null_scope: Scope = self.registry.enter(owner_conjunct.scope, null);
        let null: Keywords<'r> = Keywords::of(null, self.registry.dialect(null_scope));
        let only_null: bool = null.ref_().is_none()
            && null.type_().and_then(TypeSet::single) == Some(JsonType::Null)
            && !contributes_besides_type(&null, 0)
            && !asserts_beyond_shape(&null);
        if !only_null
            || owner_conjunct.schema.ref_.is_some()
            || flat
                .conjuncts
                .iter()
                .any(|c| asserts_beyond_shape(&c.keywords(self.registry)))
        {
            return Ok(false);
        }
        match kind {
            UnionKind::AnyOf => Ok(true),
            UnionKind::OneOf => self.rejects_null(value),
            UnionKind::TypeArray => Ok(false),
        }
    }

    /// Whether the conjunction of `c` alone rejects `null`: a conjunct (not holding a `$ref`,
    /// whose siblings an older draft ignores) whose `type`, `const` or `enum` leaves it out.
    fn rejects_null(&self, c: &Conjunct<'r>) -> CodeGenResult<bool> {
        let flat: Flat<'r> = self.flatten(vec![c.clone()])?;
        Ok(flat.conjuncts.iter().any(|c| {
            let s: Keywords<'r> = c.keywords(self.registry);
            s.ref_().is_none()
                && (s.type_().is_some_and(|t| !t.contains(JsonType::Null))
                    || s.const_value().is_some_and(|v| !v.is_null())
                    || s.enum_values()
                        .is_some_and(|values| values.iter().all(|v| !v.is_null())))
        }))
    }

    /// Whether the conjunction of `c` alone holds only `null`.
    fn is_null_only(&self, c: &Conjunct<'r>) -> CodeGenResult<bool> {
        // A branch's own `type` or `const` without `null` rules it out without flattening (a
        // conjunction only narrows; before 2019-09 a `$ref` makes its siblings ignored).
        let s: Keywords<'r> = c.keywords(self.registry);
        if s.ref_().is_none()
            && (s.type_().is_some_and(|t| !t.contains(JsonType::Null))
                || s.const_value().is_some_and(|v| !v.is_null()))
        {
            return Ok(false);
        }
        let flat: Flat<'r> = self.flatten(vec![c.clone()])?;
        if first_union(&flat, self.registry).is_some() {
            return Ok(false);
        }
        let facts: Facts<'r> =
            Facts::of(&flat, all_types(), self.registry, self.raw, &self.members);
        if let Some(ref values) = facts.enum_values {
            return Ok(!values.is_empty() && values.iter().all(Value::is_null));
        }
        Ok(!facts.unconstrained && facts.types == TypeSet::from(JsonType::Null))
    }

    /// The same conjunction restricted to `mask`.
    fn request_masked(
        &mut self,
        flat: &Flat<'r>,
        mask: TypeSet,
        context: &Context,
    ) -> CodeGenResult<TypeId> {
        let origin: String = flat.conjuncts.first().map_or_default(|c| c.pointer.clone());
        let id: TypeId = self.request(
            Request {
                conjuncts: flat.conjuncts.clone(),
                mask,
            },
            &Context {
                schema_index: self.schema_index,
                origin,
                key_name: context.key_name.clone(),
                parent: context.parent.clone(),
                is_root: context.is_root,
                definition: None,
                spare: context.definition_key(),
            },
        )?;
        Ok(id)
    }

    /// The `Any` node.
    fn any(&mut self) -> TypeId {
        let key: NodeKey = (Vec::new(), all_types(), false);
        if let Some(&id) = self.memo.get(&(usize::MAX, key.clone())) {
            return id;
        }
        let id: TypeId = self.graph.push(TypeNode::Any);
        self.memo.insert((usize::MAX, key), id);
        id
    }
}

/// The schema object of a document's root. A boolean root seeds the conjunction the way a
/// boolean `allOf` branch does: `true` contributes nothing (any value), `false` makes it
/// unsatisfiable.
fn root_object(document: &Schema) -> &JsonSchema {
    match document {
        Schema::Object(schema) => schema,
        Schema::Bool(true) => empty_schema(),
        Schema::Bool(false) => unsatisfiable_schema(),
    }
}

/// `{"allOf": [false]}`: the schema object no value satisfies, standing in for a `false` root.
fn unsatisfiable_schema() -> &'static JsonSchema {
    static UNSATISFIABLE: std::sync::OnceLock<JsonSchema> = std::sync::OnceLock::new();
    UNSATISFIABLE.get_or_init(|| JsonSchema {
        all_of: Some(vec![Schema::Bool(false)]),
        ..JsonSchema::default()
    })
}

/// An enum with no values: no instance is valid.
fn uninhabited(annotations: Annotations) -> TypeNode {
    TypeNode::Enum(super::EnumNode {
        values: Vec::new(),
        annotations,
    })
}

fn all_types() -> TypeSet {
    JsonType::ALL
        .into_iter()
        .fold(TypeSet::empty(), TypeSet::with)
}

/// The `$defs` / `definitions` key `pointer` names, when it is `/$defs/<key>` or
/// `/definitions/<key>` at any depth.
fn definition_name(pointer: &str) -> Option<String> {
    let mut tokens = pointer.rsplitn(3, '/');
    let key: &str = tokens.next()?;
    let container: &str = tokens.next()?;
    tokens.next()?;
    (container == "$defs" || container == "definitions")
        .then(|| key.replace("~1", "/").replace("~0", "~"))
}

/// A union's `discriminator` read as a tag ([`Discriminators::Tagged`]).
struct DiscriminatorTags {
    /// The `propertyName`.
    property: String,
    /// Per branch (by index in `oneOf` / `anyOf`), its tag values and whether it is the
    /// `defaultMapping`.
    branches: Vec<(Vec<String>, bool)>,
}

impl DiscriminatorTags {
    /// Branch `i`'s tag values and whether it is the `defaultMapping` (none without tags).
    fn of(tags: Option<&Self>, i: usize) -> (Vec<String>, bool) {
        tags.and_then(|tags| tags.branches.get(i))
            .cloned()
            .unwrap_or_default()
    }
}

/// A pattern matching where both `a` and `b` match (`pattern` is a search, not anchored, so
/// each is a lookahead over the whole string).
fn both_patterns(a: &str, b: &str) -> String {
    format!("^(?=[\\s\\S]*?(?:{a}))(?=[\\s\\S]*?(?:{b}))")
}

/// The text a node's derived names (union variants, map values) start from: the key it is
/// reached under, else its `$defs` key, else its title, else its spare name ([`Context::spare`]),
/// else `Root`. A root named by `root_name` takes that name first.
fn base_name(flat: &Flat<'_>, context: &Context, root_name: Option<&str>) -> String {
    root_name
        .filter(|_| context.is_root)
        .map(str::to_string)
        .or_else(|| context.key_name.clone())
        .or_else(|| context.definition.clone())
        .or_else(|| {
            flat.annotation_sources()
                .into_iter()
                .find_map(|c| non_empty(c.schema.title.as_deref()))
        })
        .or_else(|| context.spare_text())
        .unwrap_or_else(|| "Root".to_string())
}

/// What each union variant is named after (appended to the union's base name), in order of
/// preference: the branch's one string (`const`, or a one-value `enum`: `ParserFlow`) unless it
/// repeats the union's name; a property it requires that no other branch requires
/// (`AwsAuthOidcRoleArn`); a JSON type no other branch has (`AddSshKeysObject`); the one
/// property it declares in `properties` (`StepRun`), unless it has a title, and only when every
/// branch declares exactly one property (not as `false`) that no other branch declares or
/// requires; else `None`, and the variant takes its position (`StepVariant1`). A name is never
/// built from several property names, so a branch with more than one keeps its position.
fn variant_labels<'r>(
    base: &str,
    live: &[(usize, Conjunct<'r>)],
    strings: &[Option<Vec<Value>>],
    registry: &Registry<'_>,
    members: &MemberSummaries,
) -> Vec<Option<String>> {
    let letters = |text: &str| -> String {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let keywords: Vec<Keywords<'r>> = live.iter().map(|(_, c)| c.keywords(registry)).collect();
    let required: Vec<Vec<&String>> = live
        .iter()
        .zip(&keywords)
        .map(|((_, c), s)| {
            let listed = s.required().unwrap_or_default().iter();
            let left_to_others = s.properties().iter().filter_map(|(key, property)| {
                property
                    .as_object()
                    .filter(|p| members.requires_property(registry, s.dialect(), p, c.scope))
                    .map(|_| key)
            });
            listed.chain(left_to_others).collect()
        })
        .collect();
    let single_type: Vec<Option<JsonType>> = keywords
        .iter()
        .map(|s| s.type_().and_then(TypeSet::single))
        .collect();
    // How many branches require each key, and have each single type: counted once, so naming
    // n branches takes linear time, not a scan of every other branch per branch.
    let mut requiring: HashMap<&str, (usize, usize)> = HashMap::new();
    for (at, keys) in required.iter().enumerate() {
        for key in keys {
            let (count, last) = requiring.entry(key.as_str()).or_insert((0, usize::MAX));
            if *last != at {
                *count += 1;
                *last = at;
            }
        }
    }
    let mut typed: HashMap<JsonType, usize> = HashMap::new();
    for ty in single_type.iter().flatten() {
        *typed.entry(*ty).or_insert(0) += 1;
    }
    // How many branches name each key, declared or required: a declared key labels a branch
    // only when no other branch names it at all.
    let mut naming: HashMap<&str, (usize, usize)> = HashMap::new();
    for (at, s) in keywords.iter().enumerate() {
        for key in s.properties().keys().chain(required[at].iter().copied()) {
            let (count, last) = naming.entry(key.as_str()).or_insert((0, usize::MAX));
            if *last != at {
                *count += 1;
                *last = at;
            }
        }
    }
    // The declared-property label names a union's branches only when each declares exactly one
    // property and no other branch names it: one branch with several leaves every position.
    let own_property: Option<Vec<&str>> = keywords
        .iter()
        .map(|s| {
            let mut properties = s.properties().iter();
            match (properties.next(), properties.next()) {
                (Some((key, schema)), None)
                    // A property declared `false` is one the branch forbids.
                    if !matches!(schema, Schema::Bool(false))
                        && key.chars().any(char::is_alphanumeric)
                        && naming[key.as_str()].0 == 1 =>
                {
                    Some(key.as_str())
                }
                _ => None,
            }
        })
        .collect();
    live.iter()
        .enumerate()
        .map(|(at, _)| {
            // A string that repeats the union's name (`"checkout"` in `checkout`) says nothing.
            if let Some([Value::String(value)]) = strings[at].as_deref()
                && value.chars().any(char::is_alphanumeric)
                && letters(value) != letters(base)
            {
                return Some(value.clone());
            }
            let own_required = required[at].iter().find(|key| {
                key.chars().any(char::is_alphanumeric) && requiring[key.as_str()].0 == 1
            });
            if let Some(key) = own_required {
                return Some((*key).clone());
            }
            if let Some(ty) = single_type[at].filter(|ty| typed[ty] == 1) {
                return Some(ty.as_str().to_string());
            }
            // A declared property says less than a title, which names the branch instead.
            let schema: &JsonSchema = live[at].1.schema;
            if schema.ref_.is_none() && non_empty(schema.title.as_deref()).is_some() {
                return None;
            }
            own_property.as_ref().map(|keys| keys[at].to_string())
        })
        .collect()
}

/// The singular of an English plural property key, for the type of its array's items (`roles`
/// → `role`, `policies` → `policy`, `addresses` → `address`, `aliases` → `alias`); a key that
/// does not look plural is kept.
fn singular(key: &str) -> String {
    let lower: String = key.to_ascii_lowercase();
    let strip = |n: usize, add: &str| -> String { format!("{}{add}", &key[..key.len() - n]) };
    if lower.ends_with("iases") || lower.ends_with("statuses") {
        strip(2, "")
    } else if lower.len() > 3 && lower.ends_with("ies") {
        strip(3, "y")
    } else if lower.ends_with("sses")
        || lower.ends_with("shes")
        || lower.ends_with("ches")
        || lower.ends_with("xes")
        || lower.ends_with("zes")
    {
        strip(2, "")
    } else if lower.len() > 1
        && lower.ends_with('s')
        && !lower.ends_with("ss")
        && !lower.ends_with("us")
        && !lower.ends_with("is")
    {
        strip(1, "")
    } else {
        key.to_string()
    }
}

/// The provisional name of the type `flat` builds, as its children's qualifier (see
/// [`NameProposal::qualifier`]): its own name's proposals in [`NameTier`] order. That is the
/// `$defs` key, then the title, then the key it is reached under; with
/// [`ModelNameSource::PropertyKeyFirst`], the `$defs` key, then the key, then `Root` for a root,
/// then the title. A type with none of them takes its spare name ([`Context::spare`]).
fn parent_name(flat: &Flat<'_>, context: &Context, settings: &CodeGenSettings) -> String {
    let definition = || context.definition.clone();
    let title = || {
        flat.annotation_sources()
            .into_iter()
            .find_map(|c| non_empty(c.schema.title.as_deref()))
    };
    let key = || context.key_name.clone();
    let given: Option<String> = settings.root_name.clone().filter(|_| context.is_root);
    match settings.model_name_source {
        ModelNameSource::TitleFirst => given.or_else(definition).or_else(title).or_else(key),
        ModelNameSource::PropertyKeyFirst => given
            .or_else(definition)
            .or_else(key)
            .or_else(|| context.is_root.then(|| "Root".to_string()))
            .or_else(title),
    }
    .or_else(|| context.spare_text())
    .unwrap_or_else(|| "Root".to_string())
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// Whether `s` has a keyword that shapes the type, ignoring the `skip`ped ones.
fn contributes(s: &Keywords<'_>, skip_bits: u8) -> bool {
    s.type_().is_some() || contributes_besides_type(s, skip_bits)
}

/// [`contributes`], not counting `type`.
fn contributes_besides_type(s: &Keywords<'_>, skip_bits: u8) -> bool {
    let skipped = |bit: u8| skip_bits & bit != 0;
    s.const_value().is_some()
        || !s.properties().is_empty()
        || s.required().is_some_and(|r| !r.is_empty())
        || s.additional_properties().is_some()
        || s.items().is_some()
        || s.enum_values().is_some()
        || s.minimum().is_some()
        || s.maximum().is_some()
        || s.exclusive_minimum().is_some()
        || s.exclusive_maximum().is_some()
        || s.min_length().is_some()
        || s.max_length().is_some()
        || s.pattern().is_some()
        || s.format().is_some()
        || s.unique_items().is_some()
        || s.min_items().is_some()
        || s.max_items().is_some()
        || (s.any_of().is_some() && !skipped(skip::ANY_OF))
        || (s.one_of().is_some() && !skipped(skip::ONE_OF))
        || (s.ref_().is_some() && !skipped(skip::REF))
        || (s.all_of().is_some() && !skipped(skip::ALL_OF))
        || (has_if(s) && (s.raw("then").is_some() || s.raw("else").is_some()))
        || s.raw("patternProperties").is_some()
}

/// Whether the keywords of `s` that shape a type, `type` and the `skip`ped ones aside, only say
/// which values are valid: none names a property or reads the keys no schema names, and none is a
/// schema applied to the value itself.
fn only_validates(s: &Keywords<'_>, skip_bits: u8) -> bool {
    let skipped = |bit: u8| skip_bits & bit != 0;
    s.properties().is_empty()
        && s.additional_properties().is_none()
        && s.raw("patternProperties").is_none()
        && (s.any_of().is_none() || skipped(skip::ANY_OF))
        && (s.one_of().is_none() || skipped(skip::ONE_OF))
        && (s.ref_().is_none() || skipped(skip::REF))
        && (s.all_of().is_none() || skipped(skip::ALL_OF))
        && !(has_if(s) && (s.raw("then").is_some() || s.raw("else").is_some()))
}

/// Whether `s` has an assertion or applicator the type graph does not model (`multipleOf`,
/// `not`, `if`, `patternProperties`, ...): with self-validating types such a schema stays in
/// its conjunction, so it is part of the node's identity and of its validation target, and two
/// schemas that validate differently never share a node.
fn asserts_beyond_shape(s: &Keywords<'_>) -> bool {
    s.multiple_of().is_some()
        || s.raw_names()
            .any(|key| !ANNOTATION_KEYWORDS.contains(&key) && !CONTENT_KEYWORDS.contains(&key))
        || asserts_content(s)
}

/// Keywords kept in `extensions` that never decide whether an instance is valid.
/// `optional` (drafts 0 to 2) speaks of the object that holds the property, which the object's
/// own `required` says.
const ANNOTATION_KEYWORDS: [&str; 7] = [
    "$anchor",
    "id",
    "optional",
    "$vocabulary",
    "readOnly",
    "writeOnly",
    "contentSchema",
];

/// The content keywords that decide validity where the dialect asserts them
/// ([`asserts_content`]).
const CONTENT_KEYWORDS: [&str; 2] = ["contentEncoding", "contentMediaType"];

/// Whether `s`'s `contentEncoding` / `contentMediaType` check its strings: the dialect asserts
/// and defines them, and they name an encoding or media type the validator checks.
fn asserts_content(s: &Keywords<'_>) -> bool {
    if s.dialect().content_mode != ContentMode::Assertion {
        return false;
    }
    let read = |name: &str| -> Option<&str> { s.raw(name).and_then(Value::as_str) };
    Content::lower(
        read("contentEncoding"),
        read("contentMediaType"),
        &ContentCodecs::default(),
    )
    .is_some()
}

/// Whether `s` carries an annotation, `id` being its [`id_annotation`].
fn has_annotations(s: &JsonSchema, id: Option<&str>) -> bool {
    s.title.is_some()
        || s.description.is_some()
        || s.comment.is_some()
        || s.examples.is_some()
        || s.deprecated.is_some()
        || id.is_some()
}

/// The identifier `c`'s schema writes: the one that names the resource it is the root of, in
/// the enclosing resource's id keyword (2020-12 core §9.3), so a draft-4 resource embedded in a
/// 2020-12 document is named by its `$id`; otherwise (a fragment-only id, or an id a `$ref`
/// beside it makes ignored) the one in its own dialect's id keyword.
fn id_annotation<'a>(c: &'a Conjunct<'_>, registry: &'a Registry<'_>) -> Option<&'a str> {
    registry
        .resource_id(c.scope, &c.pointer)
        .or_else(|| c.schema.id_in(registry.dialect(c.scope)))
}

/// Whether `s` contributes only `type` (given `skip_bits`).
fn contributes_only_type(s: &Keywords<'_>, skip_bits: u8) -> bool {
    s.type_().is_some() && !contributes_besides_type(s, skip_bits)
}

/// Drops carried conjuncts (annotations skipped) that only restate `type` already implied by
/// the others, so `{"type": "object", "oneOf": [{"$ref": "#/$defs/A"}]}`'s variant is `A` itself.
///
/// A carried conjunct that shapes nothing and is there only for its loop ([`skip::ON_LOOP`])
/// stays while another carried conjunct does shape the type: without one the conjunction is a
/// branch's own, and is that branch's node.
fn drop_redundant_conjuncts(conjuncts: &mut Vec<Conjunct<'_>>, registry: &Registry<'_>) {
    let candidates: Vec<usize> = conjuncts
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c.skips(skip::ANNOTATIONS) && contributes_only_type(&c.keywords(registry), c.skip)
        })
        .map(|(i, _)| i)
        .collect();
    if candidates.is_empty() && !conjuncts.iter().any(|c| c.skips(skip::ON_LOOP)) {
        return;
    }
    let mut removed: BTreeSet<usize> = BTreeSet::new();
    for i in candidates {
        let Some(own) = conjuncts[i].keywords(registry).type_() else {
            continue;
        };
        let others: Option<TypeSet> = conjuncts
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i && !removed.contains(j))
            .filter_map(|(_, c)| c.keywords(registry).type_())
            .reduce(intersect_types);
        if let Some(others) = others
            && others.iter().all(|t| covers(own, t))
        {
            removed.insert(i);
        }
    }
    let shapes = |i: usize, c: &Conjunct<'_>| {
        !removed.contains(&i) && contributes(&c.keywords(registry), c.skip)
    };
    let carries_shape: bool = conjuncts
        .iter()
        .enumerate()
        .any(|(i, c)| c.skips(skip::ANNOTATIONS) && shapes(i, c));
    let kept: Vec<bool> = conjuncts
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if c.skips(skip::ON_LOOP) && c.skips(skip::ANNOTATIONS) {
                carries_shape || shapes(i, c)
            } else {
                !removed.contains(&i)
            }
        })
        .collect();
    let mut kept = kept.into_iter();
    conjuncts.retain(|_| kept.next().unwrap_or(true));
}

/// Whether the type set `set` admits every instance of type `t` (`number` covers `integer`).
fn covers(set: TypeSet, t: JsonType) -> bool {
    set.contains(t) || (t == JsonType::Integer && set.contains(JsonType::Number))
}

/// The types both sets admit: `number` ∩ `integer` is `integer`.
fn intersect_types(a: TypeSet, b: TypeSet) -> TypeSet {
    JsonType::ALL
        .into_iter()
        .filter(|&t| covers(a, t) && covers(b, t))
        .filter(|&t| {
            // `integer` survives only when one side names it (not when both only say `number`).
            t != JsonType::Integer || a.contains(JsonType::Integer) || b.contains(JsonType::Integer)
        })
        .fold(TypeSet::empty(), TypeSet::with)
}

/// The types of `mask` that `types` admits.
fn mask_within(mask: TypeSet, types: TypeSet) -> TypeSet {
    JsonType::ALL
        .into_iter()
        .filter(|&t| mask.contains(t) && covers(types, t))
        .fold(TypeSet::empty(), TypeSet::with)
}

/// JSON Pointer of the union `kind` of `owner`.
fn union_pointer(owner: &Conjunct<'_>, kind: UnionKind) -> String {
    let keyword: &str = match kind {
        UnionKind::AnyOf => owner.schema.any_of_keyword(),
        UnionKind::OneOf | UnionKind::TypeArray => "oneOf",
    };
    pointer_push(&owner.pointer, keyword)
}

/// `types` restricted to `mask`: each masked type the set admits (`number` admits
/// `integer`). The full mask leaves `types` as written.
fn apply_mask(types: TypeSet, mask: TypeSet) -> TypeSet {
    if mask == all_types() {
        return types;
    }
    mask.iter()
        .filter(|&t| covers(types, t))
        .fold(TypeSet::empty(), TypeSet::with)
}

/// The first `anyOf` / `oneOf` keyword in the conjunction: (conjunct index, kind, branches).
fn first_union<'r>(
    flat: &Flat<'r>,
    registry: &Registry<'_>,
) -> Option<(usize, UnionKind, &'r [Schema])> {
    flat.conjuncts.iter().enumerate().find_map(|(i, c)| {
        unions_of(c, registry)
            .next()
            .map(|(kind, branches)| (i, kind, branches))
    })
}

/// The unions of `c` not consumed yet, `anyOf` first.
fn unions_of<'r>(
    c: &Conjunct<'r>,
    registry: &Registry<'_>,
) -> impl Iterator<Item = (UnionKind, &'r [Schema])> {
    let s: Keywords<'r> = c.keywords(registry);
    [
        (UnionKind::AnyOf, s.any_of()),
        (UnionKind::OneOf, s.one_of()),
    ]
    .into_iter()
    .filter(|(kind, _)| !c.skips(consumed_bit(*kind)))
    .filter_map(|(kind, branches)| Some((kind, branches?)))
}

/// The [`skip`] bit of a union's keyword.
fn consumed_bit(kind: UnionKind) -> u8 {
    match kind {
        UnionKind::AnyOf => skip::ANY_OF,
        UnionKind::OneOf | UnionKind::TypeArray => skip::ONE_OF,
    }
}

/// Each annotation across the conjunction: every conjunct's `examples`, in conjunction order;
/// `deprecated` per [`merge_deprecated`]; the first non-empty value of the others (the id as each
/// conjunct's dialect spells it); `default` only with `defaults`.
fn annotations_of(flat: &Flat<'_>, registry: &Registry<'_>, defaults: bool) -> Annotations {
    let mut a: Annotations = Annotations::default();
    // A root with a node of its own is not the resource it names, whose type has that `$id`.
    let own_id_only: bool = flat.conjuncts.iter().any(|c| c.skips(skip::KEEPS_SCOPE));
    for c in flat.annotation_sources() {
        let s: &JsonSchema = c.schema;
        if a.title.is_none() {
            a.title = non_empty(s.title.as_deref());
        }
        if a.description.is_none() {
            a.description = non_empty(s.description.as_deref());
        }
        if a.comment.is_none() {
            a.comment.clone_from(&s.comment);
        }
        if let Some(examples) = &s.examples {
            a.examples
                .get_or_insert_with(Vec::new)
                .extend(examples.iter().cloned());
        }
        a.deprecated = merge_deprecated(a.deprecated, s.deprecated);
        if a.id.is_none() && (!own_id_only || c.skips(skip::KEEPS_SCOPE)) {
            a.id = id_annotation(c, registry).map(str::to_string);
        }
        if defaults && a.default.is_none() {
            a.default.clone_from(&s.default_value);
        }
    }
    a
}

/// `deprecated` across a conjunction: `true` when any conjunct says `true` ([2020-12 validation
/// §9.3](https://json-schema.org/draft/2020-12/draft-bhutton-json-schema-validation-01.html#section-9.3)),
/// else the first value given.
fn merge_deprecated(so_far: Option<bool>, next: Option<bool>) -> Option<bool> {
    match (so_far, next) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(a), _) => Some(a),
        (None, b) => b,
    }
}

/// One property of an object node, merged across the conjunction.
#[derive(Debug, Clone, Default)]
struct PropertyFacts<'r> {
    conjuncts: Vec<Conjunct<'r>>,
    /// A `false` property schema: the property may not appear.
    forbidden: bool,
    required: bool,
    default: Option<Value>,
    description: Option<String>,
    deprecated: Option<bool>,
}

/// What a conjunction says, keyword by keyword.
#[derive(Debug, Clone)]
struct Facts<'r> {
    types: TypeSet,
    /// No keyword constrains the instance at all: any value.
    unconstrained: bool,
    enum_values: Option<Vec<Value>>,
    lower: Option<serde_json::Number>,
    exclusive_lower: Option<serde_json::Number>,
    upper: Option<serde_json::Number>,
    exclusive_upper: Option<serde_json::Number>,
    format: Option<String>,
    string_constraints: StringConstraints,
    items: Vec<Conjunct<'r>>,
    unique_items: bool,
    array_constraints: ArrayConstraints,
    properties: BTreeMap<String, PropertyFacts<'r>>,
    additional: Vec<Conjunct<'r>>,
    deny_unknown: bool,
}

impl<'r> Facts<'r> {
    #[expect(clippy::too_many_lines)]
    fn of(
        flat: &Flat<'r>,
        mask: TypeSet,
        registry: &Registry<'_>,
        raw: &'r RawSubschemas,
        members: &MemberSummaries,
    ) -> Facts<'r> {
        let reads: ReadTypes = ReadTypes::of(&flat.conjuncts, registry);
        let mut enum_values: Option<Vec<Value>> = None;
        let mut facts: Facts<'r> = Facts {
            types: all_types(),
            unconstrained: false,
            enum_values: None,
            lower: None,
            exclusive_lower: None,
            upper: None,
            exclusive_upper: None,
            format: None,
            string_constraints: StringConstraints::default(),
            items: Vec::new(),
            unique_items: false,
            array_constraints: ArrayConstraints::default(),
            properties: BTreeMap::new(),
            additional: Vec::new(),
            deny_unknown: false,
        };
        for c in &flat.conjuncts {
            let s: Keywords<'r> = c.keywords(registry);
            for values in [
                s.enum_values().cloned(),
                s.const_value().map(|v| vec![v.clone()]),
            ] {
                let Some(values) = values else { continue };
                enum_values = Some(match enum_values {
                    None => dedup_values(values),
                    Some(existing) => {
                        let allowed: HashSet<number::JsonEqKey<'_, Value>> =
                            values.iter().map(number::JsonEqKey).collect();
                        existing
                            .into_iter()
                            .filter(|v| allowed.contains(&number::JsonEqKey(v)))
                            .collect()
                    }
                });
            }
            facts.lower = tighter(facts.lower.take(), s.minimum().cloned(), Ordering::Greater);
            facts.exclusive_lower = tighter(
                facts.exclusive_lower.take(),
                s.exclusive_minimum().cloned(),
                Ordering::Greater,
            );
            facts.upper = tighter(facts.upper.take(), s.maximum().cloned(), Ordering::Less);
            facts.exclusive_upper = tighter(
                facts.exclusive_upper.take(),
                s.exclusive_maximum().cloned(),
                Ordering::Less,
            );
            if facts.format.is_none() {
                facts.format = s.format().cloned();
            }
            let sc: &mut StringConstraints = &mut facts.string_constraints;
            sc.min_length = max_opt(sc.min_length, s.min_length());
            sc.max_length = min_opt(sc.max_length, s.max_length());
            sc.pattern = match (sc.pattern.take(), s.pattern()) {
                (None, p) => p.cloned(),
                (Some(a), Some(b)) if a != *b => Some(both_patterns(&a, b)),
                (a, _) => a,
            };
            // With a prefix (`prefixItems`), `items` applies only to the elements after it, so
            // it does not type every element.
            if let Some(Schema::Object(items)) = s.items()
                && !s.has_entries("prefixItems")
            {
                facts.items.push(Conjunct {
                    schema: items,
                    scope: registry.enter(c.scope, items),
                    pointer: pointer_push(&c.pointer, "items"),
                    skip: 0,
                });
            }
            facts.unique_items |= s.unique_items() == Some(true);
            let ac: &mut ArrayConstraints = &mut facts.array_constraints;
            ac.min_items = max_opt(ac.min_items, s.min_items());
            ac.max_items = min_opt(ac.max_items, s.max_items());
            let required: &[String] = s.required().unwrap_or(&[]);
            for (key, property) in s.properties() {
                let entry: &mut PropertyFacts<'r> =
                    facts.properties.entry(key.clone()).or_default();
                match property {
                    Schema::Bool(true) => {}
                    Schema::Bool(false) => entry.forbidden = true,
                    Schema::Object(p) => {
                        if entry.default.is_none() {
                            entry.default.clone_from(&p.default_value);
                        }
                        if entry.description.is_none() {
                            entry.description = non_empty(p.description.as_deref());
                        }
                        entry.deprecated = merge_deprecated(entry.deprecated, p.deprecated);
                        entry.required |=
                            members.requires_property(registry, s.dialect(), p, c.scope);
                        entry.conjuncts.push(Conjunct {
                            schema: p,
                            scope: registry.enter(c.scope, p),
                            pointer: pointer_push(&pointer_push(&c.pointer, "properties"), key),
                            skip: 0,
                        });
                    }
                }
            }
            for key in required {
                if let Some(entry) = facts.properties.get_mut(key) {
                    entry.required = true;
                }
            }
            // A key the schema does not name is checked against each `patternProperties` pattern
            // it matches, and against `additionalProperties` only when it matches none, so with
            // patterns its value takes one of those schemas: their `anyOf` when there are several.
            let patterned: bool = s.has_entries("patternProperties");
            let unnamed: UnnamedKeys<'r> = if patterned {
                raw.unnamed_keys(c.schema).unwrap_or(UnnamedKeys::Any)
            } else {
                match s.additional_properties() {
                    None | Some(Schema::Bool(true)) => UnnamedKeys::Any,
                    Some(Schema::Bool(false)) => UnnamedKeys::OneOf(Vec::new()),
                    Some(Schema::Object(a)) => {
                        UnnamedKeys::OneOf(vec![(a, ["additionalProperties", ""])])
                    }
                }
            };
            match unnamed {
                UnnamedKeys::Any => {}
                UnnamedKeys::OneOf(alternatives) => match alternatives.as_slice() {
                    [] => facts.deny_unknown = true,
                    [(a, [keyword, pattern])] => facts.additional.push(Conjunct {
                        schema: a,
                        scope: registry.enter(c.scope, a),
                        pointer: if *keyword == "additionalProperties" {
                            pointer_push(&c.pointer, keyword)
                        } else {
                            pointer_push(&pointer_push(&c.pointer, keyword), pattern)
                        },
                        skip: 0,
                    }),
                    _ => {
                        if let Some(any_of) = raw.unnamed_any_of(c.schema) {
                            facts.additional.push(Conjunct {
                                schema: any_of,
                                scope: c.scope,
                                pointer: format!(
                                    "{BUILT}{}",
                                    pointer_push(
                                        &c.pointer,
                                        "patternProperties|additionalProperties"
                                    )
                                ),
                                skip: 0,
                            });
                        }
                    }
                },
            }
        }
        // `required` names a property declared only in another conjunct: mark it there too.
        for c in &flat.conjuncts {
            for key in c.keywords(registry).required().unwrap_or(&[]) {
                if let Some(entry) = facts.properties.get_mut(key) {
                    entry.required = true;
                }
            }
        }
        // `then` / `else` hold conditionally, so the properties they add are optional fields: the
        // type accepts every valid instance and keeps every field. A key both define takes the
        // union of the two (one of them always applies); a key the base defines keeps the base's
        // type. A key only one branch defines is unconstrained by it when the other applies, so
        // it takes what the base gives any key it does not name (`additionalProperties`, else any
        // value); when the base forbids such keys, it is no field at all.
        for c in &flat.conjuncts {
            let keywords: Keywords<'r> = c.keywords(registry);
            if !has_if(&keywords) {
                continue;
            }
            let s: &'r JsonSchema = c.schema;
            // Each branch as its own dialect reads it.
            let branches: Vec<Keywords<'r>> = ["then", "else"]
                .into_iter()
                .filter_map(|k| raw.get(s, k))
                .map(|branch| {
                    Keywords::of(branch, registry.dialect(registry.enter(c.scope, branch)))
                })
                .collect();
            for branch in &branches {
                for (key, property) in branch.properties() {
                    // Defined by the base, or already added from `then`.
                    if facts.properties.contains_key(key) {
                        continue;
                    }
                    let Schema::Object(p) = property else {
                        continue;
                    };
                    let in_both: bool = branches.len() == 2
                        && branches.iter().all(|b| b.properties().contains_key(key));
                    let conjuncts: Vec<Conjunct<'r>> =
                        if in_both && branches.iter().any(|b| b.dialect() != keywords.dialect()) {
                            // The merged schema is read in one dialect, `s`'s: the parent's
                            // validation alone checks a value two dialects describe.
                            Vec::new()
                        } else if in_both {
                            let Some(merged) = raw.merged(s, key) else {
                                continue;
                            };
                            vec![Conjunct {
                                schema: merged,
                                scope: c.scope,
                                pointer: format!(
                                    "{BUILT}{}",
                                    pointer_push(&pointer_push(&c.pointer, "then|else"), key)
                                ),
                                skip: 0,
                            }]
                        } else if facts.deny_unknown {
                            continue;
                        } else {
                            facts.additional.clone()
                        };
                    let entry: &mut PropertyFacts<'r> =
                        facts.properties.entry(key.clone()).or_default();
                    entry.description = non_empty(p.description.as_deref());
                    entry.deprecated = p.deprecated;
                    entry.conjuncts = conjuncts;
                }
            }
        }
        facts.types = apply_mask(reads.types(), mask);
        facts.unconstrained = reads.is_silent() && enum_values.is_none() && mask == all_types();
        if let Some(values) = enum_values {
            let types: TypeSet = facts.types;
            facts.enum_values = Some(
                values
                    .into_iter()
                    .filter(|v| value_matches(types, v))
                    .collect(),
            );
        }
        facts
    }

    /// The integer range the bounds allow: (lowest, highest), each `None` when unbounded.
    fn integer_range(&self) -> (Option<i128>, Option<i128>) {
        let lower: Option<i128> = tighter_i128(
            self.lower
                .as_ref()
                .and_then(|n| number::integer_lower_bound(n, false)),
            self.exclusive_lower
                .as_ref()
                .and_then(|n| number::integer_lower_bound(n, true)),
            Ordering::Greater,
        );
        let upper: Option<i128> = tighter_i128(
            self.upper
                .as_ref()
                .and_then(|n| number::integer_upper_bound(n, false)),
            self.exclusive_upper
                .as_ref()
                .and_then(|n| number::integer_upper_bound(n, true)),
            Ordering::Less,
        );
        (lower, upper)
    }

    /// Whether no number satisfies the bounds (lower above upper, or equal with either
    /// exclusive).
    fn number_range_is_empty(&self) -> bool {
        let inclusive: [(&Option<serde_json::Number>, bool); 2] =
            [(&self.lower, false), (&self.exclusive_lower, true)];
        let upper: [(&Option<serde_json::Number>, bool); 2] =
            [(&self.upper, false), (&self.exclusive_upper, true)];
        inclusive.iter().any(|(lo, lo_ex)| {
            upper.iter().any(|(hi, hi_ex)| match (lo, hi) {
                (Some(lo), Some(hi)) => match number::cmp_num(lo, hi) {
                    Ordering::Greater => true,
                    Ordering::Equal => *lo_ex || *hi_ex,
                    Ordering::Less => false,
                },
                _ => false,
            })
        })
    }

    fn integer_width(&self) -> IntWidth {
        match self.integer_range() {
            (Some(lo), Some(hi)) => integer_width_for_range(lo, hi).unwrap_or(IntWidth::I64),
            _ => IntWidth::I64,
        }
    }

    fn string_format(&self) -> StringFormat {
        self.format
            .as_deref()
            .map_or(StringFormat::Plain, StringFormat::of)
    }
}

/// Whether the JSON value `v` has a type in `types` (an integer-valued number matches
/// `integer`).
fn value_matches(types: TypeSet, v: &Value) -> bool {
    let t: JsonType = match v {
        Value::Null => JsonType::Null,
        Value::Bool(_) => JsonType::Boolean,
        Value::Number(n) => {
            if types.contains(JsonType::Number) {
                return true;
            }
            return types.contains(JsonType::Integer)
                && number::is_integer(n, crate::json_schema::IntegerSemantics::Numeric);
        }
        Value::String(_) => JsonType::String,
        Value::Array(_) => JsonType::Array,
        Value::Object(_) => JsonType::Object,
    };
    types.contains(t)
}

/// Splits `null` out of an enum's values: (had null, the rest).
fn split_null(values: Vec<Value>) -> (bool, Vec<Value>) {
    let nullable: bool = values.iter().any(Value::is_null);
    (
        nullable,
        values.into_iter().filter(|v| !v.is_null()).collect(),
    )
}

/// Removes values equal (by JSON Schema equality) to an earlier one. Hashed, so an `enum` of
/// many values dedupes in linear time.
fn dedup_values(values: Vec<Value>) -> Vec<Value> {
    let keep: Vec<bool> = {
        let mut seen: HashSet<number::JsonEqKey<'_, Value>> = HashSet::with_capacity(values.len());
        values
            .iter()
            .map(|v| seen.insert(number::JsonEqKey(v)))
            .collect()
    };
    values
        .into_iter()
        .zip(keep)
        .filter_map(|(v, keep)| keep.then_some(v))
        .collect()
}

/// The enum of `values` (an `enum` / `const`, without `null`), once every number in them
/// (however deep inside arrays and objects) has a Rust literal that holds it exactly, as the
/// generated enum writes each value as a literal.
///
/// # Errors
///
/// The text of the first number that has none.
fn value_enum(values: Vec<Value>, annotations: Annotations) -> Result<TypeNode, String> {
    let mut stack: Vec<&Value> = values.iter().collect();
    while let Some(value) = stack.pop() {
        match value {
            Value::Number(n) => {
                if crate::code_gen::rust_backend::number_literal(n).is_none() {
                    return Err(n.to_string());
                }
            }
            Value::Array(items) => stack.extend(items),
            Value::Object(map) => stack.extend(map.values()),
            Value::Null | Value::Bool(_) | Value::String(_) => {}
        }
    }
    Ok(TypeNode::Enum(super::EnumNode {
        values: sort_values(values),
        annotations,
    }))
}

/// The JSON Pointer segments, within `value`, of the first number whose text is `number`.
fn number_path(value: &Value, number: &str) -> Option<Vec<String>> {
    match value {
        Value::Number(n) => (n.to_string() == number).then(Vec::new),
        Value::Array(items) => items.iter().enumerate().find_map(|(i, item)| {
            let mut path: Vec<String> = number_path(item, number)?;
            path.insert(0, i.to_string());
            Some(path)
        }),
        Value::Object(map) => map.iter().find_map(|(key, item)| {
            let mut path: Vec<String> = number_path(item, number)?;
            path.insert(0, key.clone());
            Some(path)
        }),
        Value::Null | Value::Bool(_) | Value::String(_) => None,
    }
}

/// Enum values in their fixed order: strings alphabetically when all are strings, otherwise by
/// JSON text.
fn sort_values(mut values: Vec<Value>) -> Vec<Value> {
    if values.iter().all(Value::is_string) {
        values.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    } else {
        values.sort_by_cached_key(Value::to_string);
    }
    values
}

fn tighter(
    a: Option<serde_json::Number>,
    b: Option<serde_json::Number>,
    keep: Ordering,
) -> Option<serde_json::Number> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if number::cmp_num(&a, &b) == keep {
            a
        } else {
            b
        }),
        (a, None) | (None, a) => a,
    }
}

fn tighter_i128(a: Option<i128>, b: Option<i128>, keep: Ordering) -> Option<i128> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.cmp(&b) == keep { a } else { b }),
        (a, None) | (None, a) => a,
    }
}

fn max_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, None) | (None, a) => a,
    }
}

fn min_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, None) | (None, a) => a,
    }
}

/// The narrowest integer width holding every integer in `lo..=hi`, or `None` when the range is
/// empty or no 64-bit type holds it.
pub(crate) fn integer_width_for_range(lo: i128, hi: i128) -> Option<IntWidth> {
    if lo > hi {
        return None;
    }
    let candidates: [(IntWidth, i128, i128); 8] = [
        (IntWidth::U8, 0, i128::from(u8::MAX)),
        (IntWidth::U16, 0, i128::from(u16::MAX)),
        (IntWidth::U32, 0, i128::from(u32::MAX)),
        (IntWidth::U64, 0, i128::from(u64::MAX)),
        (IntWidth::I8, i128::from(i8::MIN), i128::from(i8::MAX)),
        (IntWidth::I16, i128::from(i16::MIN), i128::from(i16::MAX)),
        (IntWidth::I32, i128::from(i32::MIN), i128::from(i32::MAX)),
        (IntWidth::I64, i128::from(i64::MIN), i128::from(i64::MAX)),
    ];
    candidates
        .into_iter()
        .find(|&(_, min, max)| lo >= min && hi <= max)
        .map(|(width, _, _)| width)
}

#[cfg(test)]
mod tests {
    use super::singular;

    #[test]
    fn singular_turns_english_plurals_into_singulars() {
        let keys: [&str; 12] = [
            "roles",
            "policies",
            "addresses",
            "matchExpressions",
            "hostAliases",
            "statuses",
            "boxes",
            "patches",
            "status",
            "analysis",
            "data",
            "s",
        ];
        let expected: Vec<&str> = vec![
            "role",
            "policy",
            "address",
            "matchExpression",
            "hostAlias",
            "status",
            "box",
            "patch",
            "status",
            "analysis",
            "data",
            "s",
        ];
        let actual: Vec<String> = keys.iter().map(|key| singular(key)).collect();
        assert_eq!(expected, actual);
    }
}
