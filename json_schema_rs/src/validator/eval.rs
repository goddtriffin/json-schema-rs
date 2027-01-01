//! Evaluates a [`CompiledSchema`] against an instance.
//!
//! One evaluator serves three modes, chosen by its [`Mode`] type parameter: the verdict mode
//! (`is_valid`) stops at the first failing keyword and allocates nothing for errors; the collect
//! mode (`validate`) evaluates every keyword and records one [`ValidationError`] per problem;
//! the trace mode (annotations and the `verbose` output) evaluates everything and records every
//! subschema, error and annotation in a tree. Combinator branches (`anyOf`, `oneOf`, `not`,
//! `if`, `contains`, `propertyNames`) run in the verdict mode, since only their outcome matters,
//! except in the trace, which records them too.
//!
//! The evaluator recurses (one native frame group per nested schema), guarded by a depth limit
//! that returns [`ValidationErrorKind::DepthLimitExceeded`] before the stack can overflow. An
//! in-place loop (a `$ref` re-entered at the same instance location without consuming any of
//! the instance) fails that branch with [`ValidationErrorKind::RefCycle`].
//!
//! Every subschema entered pushes a [`Location`] frame on the native stack recording the
//! instance step (a member or an item, or none for an in-place applicator) and the schema step
//! ([`Via`]); an error's instance path and keyword locations are read from those frames only
//! when the error is built. When `anyOf` / `oneOf` fails in the collect mode, its branches are
//! evaluated again in the collect mode, only to attach their errors as the failure's causes.

use super::compiled::{
    Asked, CompiledCustomKeyword, CompiledSchema, ConstValue, Contains, CustomKeywordId,
    DynamicRef, EnumId, EnumList, Keyword, KnownProperties, Kw, Looping, Node, NodeAnnotation,
    NodeAnnotations, NodeId, Pattern, Pick, PrefixItems, RegexId, Renamed, Required, Requires,
    RequiringMember, StandsFor, Union, UserFormat, UserFormatId,
};
use super::content::{Content, ContentFailure};
use super::ecma_regex;
use super::error::{ValidationError, ValidationErrorKind, ValidationResult};
use super::instance::{
    Instance, InstanceObject, InstanceRef, display_len, push_display_value, type_name,
};
use super::name_index::{Property, PropertyTable};
use super::packed::{self, Details, PackedKind, Packer, SchemaPath};
use super::plan::{Failure, Members, Plan};
use super::recursion::{self, AddressHasher, REMEMBER_AFTER, Verdicts};
use crate::json_pointer::{self, JsonPointer};
use crate::json_schema::{Scope, TypeSet};
use crate::number;
use serde_json::{Number, Value};
use std::borrow::Cow;
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::sync::Arc;

#[cfg(test)]
thread_local! {
    /// How many evaluations started on this thread (one per [`CompiledSchema::context`]), so
    /// tests can tell how many passes a call made.
    pub(crate) static EVALUATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many member indexes (see [`MemberPositions`]) were built on this thread, so tests can
    /// tell when `properties` looks names up instead of walking.
    pub(crate) static MEMBER_INDEXES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many nodes were evaluated in full on this thread, so tests can tell that the work
    /// grows with the instance and not with the ways through a recursive schema.
    pub(crate) static NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many values the look at an instance's nesting read on this thread (see
    /// [`Plan::fits`](super::plan::Plan::fits)), so tests can tell when it is cut short.
    pub(crate) static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How deeply schemas may nest during one evaluation (each subschema entered, in place or at a
/// child instance, is one level). A crash guard, not a policy limit, sized per build profile to
/// keep a margin of more than two below the depth at which the costliest recursion shapes (an
/// `unevaluatedProperties` node re-entered through `allOf` and `$ref`, an `items` / `$ref` chain
/// collecting errors) overflow a 2 MiB thread stack, the default for spawned threads (DESIGN.md,
/// *Recursion and in-place loops*). `depth_guard_fits_two_mib_thread` checks the guard fires
/// first on such a thread.
pub(crate) const DEPTH_LIMIT: usize = if cfg!(debug_assertions) { 512 } else { 2048 };

/// How many errors one trace may drop, those of branches whose errors no output shows. They take
/// no memory, but finding them can take time exponential in the schema's size, which evaluating
/// the same branches for their verdict does not (DESIGN.md, *Error limits*).
const DROPPED_ERROR_LIMIT: usize = if cfg!(test) { 10_000 } else { 1_000_000 };

/// Where evaluation is: a linked list on the native stack, one frame per subschema entered, read
/// (into an instance path and keyword locations) only when an error is created.
#[derive(Clone, Copy)]
pub(crate) struct Location<'a> {
    parent: Option<&'a Location<'a>>,
    step: Step<'a>,
}

#[derive(Clone, Copy)]
enum Step<'a> {
    /// The root schema at the instance root.
    Root,
    /// Into the member `key`, through `Via`.
    Key(&'a str, Via<'a>),
    /// Into the item at the index, through `Via`.
    Index(usize, Via<'a>),
    /// Into a subschema at the same instance (`allOf`, `not`, `if`, ...).
    InPlace(Via<'a>),
    /// A `$ref` (or dynamic reference, `keyword` says which) followed in place to `target`:
    /// the same instance, no pointer segment. These steps are the in-place loop guard (see
    /// [`CompiledSchema::follow`]), with how many resources declaring a dynamic anchor were in
    /// the dynamic scope (see [`CompiledSchema::anchor_resources`]).
    Ref {
        target: NodeId,
        keyword: Kw,
        anchors: usize,
    },
}

/// The schema path from a node to the subschema a [`Step`] enters.
#[derive(Clone, Copy)]
pub(super) enum Via<'a> {
    /// No subschema: a member named by an error (a property `additionalProperties: false`
    /// rejects), whose keyword location is the parent's.
    None,
    /// The keyword alone (`additionalProperties`, a single `items`, `not`).
    Keyword(Kw),
    /// The keyword and the member name or item index the step enters (`properties/<name>`,
    /// `prefixItems/<index>`).
    Member(Kw),
    /// The keyword and a position in its array (`allOf/<index>`).
    Index(Kw, u32),
    /// The keyword and a name (`dependentSchemas/<name>`). A reference to the `Box` is one
    /// pointer, where `&str` would be two, so the frames stay small.
    #[expect(
        clippy::borrowed_box,
        reason = "a thin pointer keeps the location frames small"
    )]
    Name(Kw, &'a Box<str>),
    /// `patternProperties/<pattern>`.
    Pattern(RegexId),
}

impl<'a> Location<'a> {
    pub(crate) const ROOT: Location<'static> = Location {
        parent: None,
        step: Step::Root,
    };

    /// Where the plan runs a keyword: at a member or an item, so that what looks up the in-place
    /// steps stops here.
    const PLANNED: Location<'static> = Location {
        parent: None,
        step: Step::Index(0, Via::None),
    };

    pub(super) fn key(&'a self, key: &'a str, via: Via<'a>) -> Location<'a> {
        Location {
            parent: Some(self),
            step: Step::Key(key, via),
        }
    }

    pub(super) fn index(&'a self, index: usize, via: Via<'a>) -> Location<'a> {
        Location {
            parent: Some(self),
            step: Step::Index(index, via),
        }
    }

    /// The reference `keyword` to `target` followed here, where no dynamic scope is kept.
    pub(super) fn referred(&'a self, target: NodeId, keyword: Kw) -> Location<'a> {
        Location {
            parent: Some(self),
            step: Step::Ref {
                target,
                keyword,
                anchors: 0,
            },
        }
    }

    fn in_place(&'a self, via: Via<'a>) -> Location<'a> {
        Location {
            parent: Some(self),
            step: Step::InPlace(via),
        }
    }

    #[cfg(test)]
    fn pointer(&self) -> JsonPointer {
        let mut segments: Vec<Cow<'_, str>> = Vec::with_capacity(8);
        let mut cursor: Option<&Location<'_>> = Some(self);
        while let Some(location) = cursor {
            match location.step {
                Step::Root | Step::Ref { .. } | Step::InPlace(_) => {}
                Step::Key(key, _) => segments.push(Cow::Borrowed(key)),
                Step::Index(index, _) => segments.push(Cow::Owned(index.to_string())),
            }
            cursor = location.parent;
        }
        JsonPointer::from_segments(segments.iter().rev().map(|s| &**s))
    }
}

/// What is known of the schemas of `requires`, each on one object.
///
/// Each is checked once for its verdict: one being checked holds, and a verdict is kept, so members
/// that all require each other take time by their number and not by the ways round. A failure
/// stands, since it was found with everything on the way assumed to hold. That one holds may rest on
/// one of the same object that is still being checked, so when that fails it is forgotten.
#[derive(Debug, Default)]
struct RequiresChecks {
    found: HashMap<RequiresKey, RequiresCheck, BuildHasherDefault<AddressHasher>>,
    /// Those that hold, in the order that was found.
    held: Vec<RequiresKey>,
    /// Those evaluated in full, for their errors or their trace, each with the error list it went
    /// to (see [`Context::error_list`]).
    shown: HashMap<RequiresKey, u32, BuildHasherDefault<AddressHasher>>,
}

/// The schema of a `requires` on one object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RequiresKey {
    /// The object's address, which is its own as the object has a member.
    object: usize,
    node: NodeId,
    /// What the schema's verdict depends on of the dynamic scope (see
    /// [`CompiledSchema::anchor_scope`]).
    scope: Vec<Scope>,
}

#[derive(Debug, Clone, Copy)]
enum RequiresCheck {
    /// Under way.
    Checking,
    Holds,
    Fails,
}

impl RequiresChecks {
    /// Keeps the verdict of `key`, `None` when a crash guard cut it short. `held` is how many were
    /// held when its check began.
    fn finish(&mut self, key: RequiresKey, valid: Option<bool>, held: usize) {
        if valid == Some(true) {
            self.found.insert(key.clone(), RequiresCheck::Holds);
            self.held.push(key);
            return;
        }
        for other in self.held.drain(held..) {
            // What is known of an object inside this one rests on nothing under way here.
            if other.object == key.object {
                self.found.remove(&other);
            }
        }
        if valid.is_some() {
            self.found.insert(key, RequiresCheck::Fails);
        } else {
            self.found.remove(&key);
        }
    }
}

/// Which members (by position in the object) or items (by index) of the current instance some
/// keyword evaluated: the annotations `unevaluatedProperties` / `unevaluatedItems` read. A bitset
/// whose first word is inline, so instances of up to 64 members or items never allocate.
#[derive(Default)]
pub(crate) struct Evaluated {
    all: bool,
    first: u64,
    /// Words for indexes 64 and up.
    rest: Vec<u64>,
}

impl Evaluated {
    fn mark(&mut self, index: usize) {
        let bit: u64 = 1 << (index % 64);
        match (index / 64).checked_sub(1) {
            None => self.first |= bit,
            Some(word) => {
                if self.rest.len() <= word {
                    self.rest.resize(word + 1, 0);
                }
                self.rest[word] |= bit;
            }
        }
    }

    const fn mark_all(&mut self) {
        self.all = true;
    }

    fn contains(&self, index: usize) -> bool {
        let word: Option<u64> = match (index / 64).checked_sub(1) {
            None => Some(self.first),
            Some(word) => self.rest.get(word).copied(),
        };
        self.all || word.is_some_and(|word| word >> (index % 64) & 1 == 1)
    }

    fn merge(&mut self, other: &Evaluated) {
        self.all |= other.all;
        self.first |= other.first;
        if self.rest.len() < other.rest.len() {
            self.rest.resize(other.rest.len(), 0);
        }
        for (mine, theirs) in self.rest.iter_mut().zip(&other.rest) {
            *mine |= theirs;
        }
    }
}

/// The fewest members an object has before `properties` under annotations may look its names up
/// instead of walking the object: a smaller object fits [`Evaluated`]'s inline word, and walking it
/// costs less than an index.
const INDEXED_MEMBERS: usize = 64;

/// How many times `properties` walks one object under annotations before indexing its members:
/// the index costs about two walks to build, and a schema that checks an object once or twice
/// never needs it.
const WALKS_BEFORE_INDEX: u32 = 2;

/// Each member's position in an object, found by the address of its value (what
/// [`InstanceObject::get`] gives), so `properties` under annotations can look its names up in the
/// object and still mark each member's position in [`Evaluated`]. Many `properties` keywords on
/// one object (an `allOf` of single-property schemas next to `unevaluatedProperties`) then cost
/// their names, not the object's members each. The object is borrowed for the whole evaluation,
/// so its address names it and its values' addresses stay put.
struct MemberPositions {
    /// The object's address.
    object: usize,
    /// The object's member count: with the address it tells apart an object from one inside it
    /// at the same address, which an [`Instance`] laid out that way could give.
    members: usize,
    /// How many times `properties` walked the object before the index was built.
    walks: u32,
    /// Each value's address and its member's position, sorted by address; built at the walk after
    /// [`WALKS_BEFORE_INDEX`].
    entries: Option<Box<[(usize, u32)]>>,
}

impl MemberPositions {
    /// The index of `object`'s members, or `None` when two members share an address (an
    /// [`Instance`] of zero size) or a name (which [`InstanceObject::get`] gives one of, where
    /// the walk evaluates each; not checked under [`InstanceObject::UNIQUE_NAMES`]), or the
    /// object has more than `u32::MAX` members.
    fn index<I: Instance>(object: &I::Object) -> Option<Box<[(usize, u32)]>> {
        if !<I::Object as InstanceObject<I>>::UNIQUE_NAMES {
            let mut names: Vec<&str> = object.iter().map(|(name, _)| name).collect();
            names.sort_unstable();
            if names.windows(2).any(|pair| pair[0] == pair[1]) {
                return None;
            }
        }
        let mut entries: Vec<(usize, u32)> = object
            .iter()
            .enumerate()
            .map(|(i, (_, value))| {
                Some((std::ptr::from_ref(value) as usize, u32::try_from(i).ok()?))
            })
            .collect::<Option<_>>()?;
        entries.sort_unstable();
        entries
            .windows(2)
            .all(|pair| pair[0].0 != pair[1].0)
            .then(|| entries.into_boxed_slice())
    }

    /// The position of the member whose value is `value`.
    fn position<I: Instance>(entries: &[(usize, u32)], value: &I) -> Option<usize> {
        let address: usize = std::ptr::from_ref(value) as usize;
        entries
            .binary_search_by_key(&address, |(entry, _)| *entry)
            .ok()
            .map(|at| entries[at].1 as usize)
    }
}

/// The branch each `anyOf` / `oneOf` chose for an object or array, keyed by the value's address
/// and the union's: recorded under [`CompiledSchema::validate_recording_at`] so the trusted
/// deserialization of generated types reads each union's variant without evaluating it again.
/// An entry is the union's own verdict, true wherever the union was evaluated.
#[derive(Debug, Default)]
pub(crate) struct UnionChoices {
    entries: Vec<((usize, usize), UnionChoice)>,
    /// The dynamic scopes the choices were made in, when the schema tracks them.
    scopes: Option<Box<ChoiceScopes>>,
}

/// The branch a union chose, and where it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UnionChoice {
    pub(crate) branch: u32,
    /// The number of the dynamic scope ([`UnionChoices::scope`]).
    scope: u32,
}

/// Every distinct dynamic scope of a [`UnionChoices`], as its anchor-declaring resources.
#[derive(Debug, Default)]
struct ChoiceScopes {
    numbers: HashMap<Box<[Scope]>, u32>,
    /// The scope being looked up, kept for its allocation.
    current: Vec<Scope>,
}

impl UnionChoices {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The anchor-declaring resources, outermost first, of the dynamic scope `choice` was made in.
    pub(crate) fn scope(&self, choice: UnionChoice) -> Vec<Scope> {
        self.scopes
            .iter()
            .flat_map(|scopes| &scopes.numbers)
            .find(|(_, number)| **number == choice.scope)
            .map_or_else(Vec::new, |(scope, _)| scope.to_vec())
    }

    /// Sorts the entries by key for [`UnionChoices::get`], keeping one entry per key whose
    /// entries all chose the same branch: the one of the lowest scope number. A union that chose
    /// different branches at the same value was evaluated again inside itself, through an in-place
    /// loop the loop guard cut (see `generated`, *In-place loops*), or in two dynamic scopes: which
    /// branch it takes depends on where it was reached from, which the key cannot tell, so it keeps
    /// none and its generated type takes the buffered path.
    pub(crate) fn finish(&mut self) {
        self.entries.sort_unstable();
        let mut kept: usize = 0;
        let mut at: usize = 0;
        while at < self.entries.len() {
            let (key, choice): ((usize, usize), UnionChoice) = self.entries[at];
            let mut agree: bool = true;
            at += 1;
            while at < self.entries.len() && self.entries[at].0 == key {
                agree &= self.entries[at].1.branch == choice.branch;
                at += 1;
            }
            if agree {
                self.entries[kept] = (key, choice);
                kept += 1;
            }
        }
        self.entries.truncate(kept);
    }

    /// How many choices are recorded.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The choice recorded for `key`.
    pub(crate) fn get(&self, key: (usize, usize)) -> Option<UnionChoice> {
        self.entries
            .binary_search_by_key(&key, |(key, _)| *key)
            .ok()
            .map(|at| self.entries[at].1)
    }
}

/// The key of `union`'s choice for `instance` in [`UnionChoices`]: their addresses.
pub(crate) fn choice_key<I: Instance>(instance: &I, union: &Union) -> (usize, usize) {
    (std::ptr::from_ref(instance).addr(), union_address(union))
}

/// `union`'s half of a [`UnionChoices`] key.
pub(crate) fn union_address(union: &Union) -> usize {
    std::ptr::from_ref(union) as usize
}

/// Per-evaluation state.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, each read alone on the hot path"
)]
pub(super) struct Context {
    /// Where union choices are recorded, when they are.
    choices: Option<UnionChoices>,
    pub(super) errors: Vec<ValidationError>,
    /// Starts at `DEPTH_LIMIT - max_depth`, so the guard compares with the constant whatever
    /// the limit in force (see [`CompiledSchema::context`]).
    depth: usize,
    /// Schema resources entered, outermost first (only when a dynamic reference needs them).
    dynamic_scope: Vec<Scope>,
    /// The error of a crash guard, when one fired: the depth guard, or a pattern match over the
    /// memory limit ([`ValidationErrorKind::is_guard`]). Once set, every evaluation fails at
    /// once and the result is that one error: a branch cut short by the guard must not read as
    /// a branch that failed (which would make `not` pass, or `anyOf` report a mismatch).
    ///
    /// In the collect modes also [`ValidationErrorKind::ErrorLimitReached`], which ends the
    /// evaluation the same way but follows the errors found instead of replacing them.
    pub(super) guard: Option<ValidationError>,
    /// The trace mode's record, made on its first unit (`None` in the other modes, so their
    /// contexts stay a pointer larger than without the trace).
    trace: Option<Box<TraceRecord>>,
    /// How many more errors may be recorded, those nested as causes included (see
    /// [`CompiledSchemaBuilder::error_limit`](super::CompiledSchemaBuilder::error_limit)).
    room: usize,
    /// The most errors the limited mode collects (`u32` keeps the context small).
    limit: u32,
    /// Whether the limited mode holds its limit: every evaluation then fails at once and no
    /// further error is built.
    stopped: bool,
    /// The member positions of the last large object `properties` checked under annotations.
    positions: Option<Box<MemberPositions>>,
    /// The work done under a schema that remembers, in the unit of
    /// [`REMEMBER_AFTER`]: each node evaluated and each member or item of the value it was
    /// evaluated on. What a remembered verdict saves counts as done. A cell, so that the leaf
    /// checks, which only read the context, can count too.
    work: Cell<u64>,
    /// The work after which verdicts are remembered.
    remember_from: u64,
    /// The greatest depth reached since the innermost evaluation that looked for a remembered
    /// verdict began. Kept only while verdicts are remembered.
    deepest: usize,
    /// Set by [`CompiledSchema::eval_remembering`] as it calls [`CompiledSchema::eval`] back to
    /// evaluate the node. With one caller of the hot path, the compiler still inlines it.
    entering: bool,
    /// Whether a closed object undid a crash guard: from then on closed objects look for
    /// unknown members first, so no further guard needs undoing (see
    /// [`CompiledSchema::closed_properties`]).
    guard_undone: bool,
    /// The verdicts remembered (see [`recursion`](super::recursion)), once there are any.
    verdicts: Option<Box<Verdicts>>,
    /// Whether the [`plan`](super::plan) is asked for verdicts.
    asks: bool,
    /// Whether the next node evaluated was asked for already.
    asked: bool,
    /// The addresses of the last union to fail the plan and of the value it failed on, so that
    /// building its errors does not try its branches again.
    failed_union: Option<(usize, usize)>,
    /// Whether, since this was last unset, the plan found a `oneOf` to fail as two of its branches
    /// passed: the errors then count every one that does.
    pub(super) passed_twice: bool,
    /// Whether a guard fired in an object whose errors [`Plan::members`] finds in another order
    /// than the evaluator, so that those found before it may not be the first ones.
    pub(super) reordered: bool,
    /// The failed members of the objects that [`Plan::members`] is walking, the innermost last.
    pub(super) failures: Vec<Failure>,
    /// What is known of the schemas of `requires`, once one is checked.
    requires: Option<Box<RequiresChecks>>,
    /// The list that `errors` is now: 0 for the result's own, and a number of its own for the
    /// causes of each `anyOf` / `oneOf` that fails.
    error_list: u32,
    /// How many lists of causes there are.
    cause_lists: u32,
}

impl Context {
    /// Whether verdicts are remembered by now (see [`REMEMBER_AFTER`]).
    #[inline]
    pub(super) fn remembers(&self) -> bool {
        self.work.get() >= self.remember_from
    }

    /// What is known of the schemas of `requires`.
    fn requires(&mut self) -> &mut RequiresChecks {
        self.requires.get_or_insert_default()
    }

    /// The trace mode's record.
    fn trace(&mut self) -> &mut TraceRecord {
        self.trace.get_or_insert_default()
    }

    /// Whether the error list holds as many errors as the limited mode collects.
    fn at_limit(&self) -> bool {
        self.errors.len() >= self.limit as usize
    }

    /// Records `error`: in the trace under the subschema being evaluated in the verbose trace,
    /// in the error list otherwise.
    fn record<M: Mode>(&mut self, error: ValidationError) {
        if M::TRACE && self.trace().verbose {
            self.trace().push(TraceKind::Error(error));
        } else {
            self.errors.push(error);
            if M::LIMITED && self.at_limit() {
                self.stopped = true;
            }
        }
    }
}

/// How an evaluation runs. Each mode is its own monomorphization of the evaluator, so the checks
/// one mode does cost the others nothing.
pub(crate) trait Mode {
    /// Whether errors are collected into the error list ([`CompiledSchema::validate`]).
    const COLLECT: bool;
    /// Whether every subschema and annotation is recorded in the trace, the source of the
    /// annotations and of the `verbose` output (see [`TraceRecord::verbose`] for the errors).
    const TRACE: bool;
    /// Whether every keyword is evaluated (no stop at the first failure).
    const ALL: bool = Self::COLLECT || Self::TRACE;
    /// Whether evaluation ends once the error list holds [`Context::limit`] errors (the
    /// collect mode under [`CompiledSchemaBuilder::max_errors`] and the first error of
    /// [`CompiledSchema::iter_errors`]).
    ///
    /// [`CompiledSchemaBuilder::max_errors`]: super::CompiledSchemaBuilder::max_errors
    const LIMITED: bool = false;
    /// Whether the evaluator, which records every error here, leaves members and unions to the
    /// [`plan`](super::plan). The limited mode does not: the plan finds the errors of an object in
    /// another order.
    const PLANNED: bool = Self::COLLECT && !Self::LIMITED;
    /// Whether the evaluator may ask the plan for a node.
    const ASKS: bool = Self::PLANNED || !Self::ALL;
    /// The mode a combinator's branches run in, where only their outcome counts: the verdict
    /// mode, except in the trace, which records the branches too.
    type Branch: Mode;
}

/// [`CompiledSchema::is_valid`]: stops at the first failure and records nothing.
pub(crate) struct Verdict;

/// [`CompiledSchema::validate`]: collects every error.
pub(crate) struct Collect;

/// [`Collect`] for an instance that does not ask the plan. The plan's calls into the evaluator
/// would else keep the compiler from inlining it into one function, which costs an eighth more
/// instructions.
pub(crate) struct Unplanned;

/// The trace: evaluates everything and records every subschema and annotation, and every error
/// (see [`TraceRecord::verbose`]).
pub(crate) struct Trace;

/// [`CompiledSchema::validate`] with an error limit: collects errors until it holds the limit,
/// then ends the evaluation.
pub(crate) struct Limited;

impl Mode for Verdict {
    const COLLECT: bool = false;
    const TRACE: bool = false;
    type Branch = Verdict;
}

impl Mode for Collect {
    const COLLECT: bool = true;
    const TRACE: bool = false;
    type Branch = Verdict;
}

impl Mode for Unplanned {
    const COLLECT: bool = true;
    const TRACE: bool = false;
    const PLANNED: bool = false;
    type Branch = Verdict;
}

impl Mode for Limited {
    const COLLECT: bool = true;
    const TRACE: bool = false;
    const LIMITED: bool = true;
    type Branch = Verdict;
}

impl Mode for Trace {
    const COLLECT: bool = false;
    const TRACE: bool = true;
    type Branch = Trace;
}

/// What the trace mode records: every subschema evaluated and each annotation, in evaluation
/// order, each unit after its parent; in the verbose trace, also each error and each assertion
/// that passed. A unit holds only its own step (see [`UnitStep`]): its locations are read from
/// its chain of parents when it is rendered (see [`Locator`]), so units that are never rendered
/// cost no pointer or URI.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is independent state the evaluation saves and restores on its own"
)]
pub(crate) struct TraceRecord {
    pub(crate) units: Vec<TraceUnit>,
    /// The member names and schema names the units' steps hold, end to end.
    names: String,
    /// Whether errors and passing assertions are units (the `verbose` output). Otherwise errors
    /// go to the error list, exactly as the collect mode builds it, so one evaluation gives both
    /// the annotations and the errors.
    verbose: bool,
    /// The subschema unit being evaluated.
    current: Option<usize>,
    /// Whether the applicators of the schema object being entered annotate (see
    /// [`NodeAnnotations::applicators`]): set by [`CompiledSchema::eval_traced`] and read
    /// once, before any nested evaluation, by [`CompiledSchema::keywords_traced`].
    applicators: bool,
    /// Outside the verbose trace: whether the current error scope (the evaluation, or the
    /// branch [`CompiledSchema::branch`] sets aside) holds an error. Its subschema then fails,
    /// so nothing it records from there on can be kept, and nothing is recorded.
    failed: bool,
    /// Outside the verbose trace: whether a subschema above records nothing (it was entered
    /// after its scope failed, or it does not annotate), so nothing under it is recorded.
    quiet: bool,
    /// Outside the verbose trace: whether the errors of the current branch are dropped (`not`,
    /// `if`, `contains`, `propertyNames`, an `anyOf` / `oneOf` branch whose causes go unused),
    /// so they are not built.
    discard: bool,
    /// Outside the verbose trace: how many errors were dropped (see [`DROPPED_ERROR_LIMIT`]).
    dropped: usize,
    /// Whether an error was found past the error limit, or too many were dropped. From then on no
    /// error is built, and each subschema entered is evaluated for its verdict alone, so the
    /// verdict stays right.
    pub(crate) full: bool,
    /// Whether only the subschemas that pass are recorded: each is evaluated for its verdict
    /// first, so a branch that fails builds no error and takes no longer than its verdict.
    passing: bool,
}

impl TraceRecord {
    /// Whether a unit made now is recorded: always in the verbose trace, otherwise only while
    /// it can be kept.
    fn records(&self) -> bool {
        self.verbose || !(self.failed || self.quiet)
    }

    /// Records that an error of the current scope was found; whether it is built.
    fn error_found(&mut self) -> bool {
        if self.verbose {
            return true;
        }
        self.failed = true;
        if self.discard {
            self.drop_errors(1);
        }
        !self.discard
    }

    /// Counts errors that change no output, which ends the recording past
    /// [`DROPPED_ERROR_LIMIT`].
    fn drop_errors(&mut self, count: usize) {
        self.dropped = self.dropped.saturating_add(count);
        self.full |= self.dropped > DROPPED_ERROR_LIMIT;
    }

    /// Copies `name` into [`TraceRecord::names`] for a step.
    fn name(&mut self, name: &str) -> Segment {
        let start: usize = self.names.len();
        self.names.push_str(name);
        Segment::Name(start, self.names.len())
    }

    /// The step of a unit entered through `step` (see [`UnitStep`]).
    fn step(&mut self, step: Step<'_>) -> UnitStep {
        let (instance, via, target): (Option<Segment>, Option<Via<'_>>, Option<(NodeId, Kw)>) =
            match step {
                Step::Root => (None, None, None),
                Step::Key(key, via) => (Some(self.name(key)), Some(via), None),
                Step::Index(index, via) => (Some(Segment::Index(index)), Some(via), None),
                Step::InPlace(via) => (None, Some(via), None),
                Step::Ref {
                    target, keyword, ..
                } => (None, None, Some((target, keyword))),
            };
        let member: Segment = instance.unwrap_or(Segment::Name(0, 0));
        let schema: [Option<Segment>; 2] = match (via, target) {
            (_, Some((_, keyword))) | (Some(Via::Keyword(keyword)), None) => {
                [Some(Segment::Kw(keyword)), None]
            }
            (None | Some(Via::None), None) => [None, None],
            (Some(Via::Member(keyword)), None) => [Some(Segment::Kw(keyword)), Some(member)],
            (Some(Via::Index(keyword, index)), None) => [
                Some(Segment::Kw(keyword)),
                Some(Segment::Index(index as usize)),
            ],
            (Some(Via::Name(keyword, name)), None) => {
                [Some(Segment::Kw(keyword)), Some(self.name(name))]
            }
            (Some(Via::Pattern(id)), None) => [
                Some(Segment::Kw(Kw::PatternProperties)),
                Some(Segment::Pattern(id)),
            ],
        };
        UnitStep {
            instance,
            schema,
            target: target.map(|(target, _)| target),
        }
    }

    /// Pushes a unit under the current subschema.
    fn push(&mut self, kind: TraceKind) {
        let parent: Option<usize> = self.current;
        self.units.push(TraceUnit { parent, kind });
    }
}

/// The errors of an instance, found as they are taken (see [`CompiledSchema::iter_errors`]).
#[derive(Debug)]
pub struct ErrorIter<'a, I> {
    schema: &'a CompiledSchema,
    instance: &'a I,
    state: ErrorIterState,
}

/// How far an [`ErrorIter`] has gone.
#[derive(Debug)]
enum ErrorIterState {
    /// Nothing evaluated.
    Start,
    /// The first error was given; `depth` is whether it was a crash guard's, `steps` how many
    /// segments its keyword location has.
    First { depth: bool, steps: usize },
    /// The rest of the errors.
    Rest(std::vec::IntoIter<ValidationError>),
}

impl<I: Instance> Iterator for ErrorIter<'_, I> {
    type Item = ValidationError;

    fn next(&mut self) -> Option<ValidationError> {
        match &mut self.state {
            ErrorIterState::Start => {
                let first: Option<ValidationError> = self
                    .schema
                    .validate_limited(self.instance, 1)
                    .err()
                    .and_then(|errors| errors.into_iter().next());
                self.state = match &first {
                    Some(error) => ErrorIterState::First {
                        depth: error.is_guard(),
                        steps: error.paths().schema.as_slice().len(),
                    },
                    None => ErrorIterState::Rest(Vec::new().into_iter()),
                };
                first
            }
            ErrorIterState::First { depth, steps } => {
                let (depth, steps): (bool, usize) = (*depth, *steps);
                let errors: Vec<ValidationError> = self
                    .schema
                    .validate(self.instance)
                    .err()
                    .unwrap_or_default();
                let mut rest: std::vec::IntoIter<ValidationError> = errors.into_iter();
                // The full evaluation gives the first error again, with two exceptions. A crash
                // guard that fired after it leaves the guard's error alone. The error limit
                // reached among a closed object's `properties` errors leaves out the ones put
                // ahead of them, of which it was the first: their keyword locations are shorter.
                let given: bool = rest.as_slice().first().is_some_and(|error| {
                    depth || !error.is_guard() && error.paths().schema.as_slice().len() == steps
                });
                if given {
                    rest.next();
                }
                let next: Option<ValidationError> = rest.next();
                self.state = ErrorIterState::Rest(rest);
                next
            }
            ErrorIterState::Rest(rest) => rest.next(),
        }
    }
}

/// One unit of the trace, under the subschema unit `parent` (`None` for the root).
#[derive(Debug)]
pub(crate) struct TraceUnit {
    pub(crate) parent: Option<usize>,
    pub(crate) kind: TraceKind,
}

#[derive(Debug)]
pub(crate) enum TraceKind {
    /// A subschema evaluated at an instance location, and whether it passed. Annotations under a
    /// subschema that does not `annotate` (one `propertyNames` applies to a name) are dropped.
    Subschema {
        valid: bool,
        annotates: bool,
        step: UnitStep,
    },
    /// An error of a keyword of the parent subschema.
    Error(ValidationError),
    /// An assertion keyword of the parent subschema that passed.
    Pass(KeywordName),
    /// An annotation of a keyword of the parent subschema.
    Annotation(AnnotationSource),
}

/// The one frame of [`Location`] that entered a subschema unit, its parent unit's location
/// being the frame above (every subschema is entered one frame below the one that applies it):
/// the instance segment, the schema segments (root side first), and a reference's target.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnitStep {
    instance: Option<Segment>,
    schema: [Option<Segment>; 2],
    target: Option<NodeId>,
}

/// One segment of a [`UnitStep`].
#[derive(Debug, Clone, Copy)]
enum Segment {
    Kw(Kw),
    /// A range of [`TraceRecord::names`].
    Name(usize, usize),
    Index(usize),
    /// A `patternProperties` pattern.
    Pattern(RegexId),
}

/// The name of a keyword that passed.
#[derive(Debug, Clone, Copy)]
pub(crate) enum KeywordName {
    Kw(Kw),
    Custom(CustomKeywordId),
}

/// Where an annotation's keyword and value are.
#[derive(Debug)]
pub(crate) enum AnnotationSource {
    /// The annotation at this index of a node's [`NodeAnnotations::keywords`].
    Node(NodeId, usize),
    /// An applicator's annotation, computed during evaluation.
    Applicator(Kw, Value),
}

/// Where a trace's unit or an error sits: the locations of its keyword (or of its subschema).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_field_names,
    reason = "the names of the output format's fields and of `ValidationError`'s"
)]
pub(crate) struct UnitLocations {
    pub(crate) instance_location: JsonPointer,
    pub(crate) keyword_location: JsonPointer,
    pub(crate) absolute_keyword_location: Option<String>,
}

/// Renders the locations of a trace's units: those [`CompiledSchema::locations`] gave where
/// each unit was made, read from the steps of its chain of subschema units.
pub(crate) struct Locator<'a> {
    schema: &'a CompiledSchema,
    pub(crate) trace: &'a TraceRecord,
}

impl<'a> Locator<'a> {
    pub(crate) fn new(schema: &'a CompiledSchema, trace: &'a TraceRecord) -> Self {
        Self { schema, trace }
    }

    /// The keyword and value of annotation `source`.
    pub(crate) fn annotation(&self, source: &'a AnnotationSource) -> (&'a str, &'a Value) {
        self.schema.annotation(source)
    }

    /// The locations of unit `unit`. Walking the chain for each unit measured faster than
    /// rendering each subschema's once from its parent's: appending to a cloned pointer
    /// allocates more than building it whole.
    pub(crate) fn locations(&self, unit: usize) -> UnitLocations {
        let (schema, trace): (&CompiledSchema, &TraceRecord) = (self.schema, self.trace);
        let TraceUnit { parent, kind } = &trace.units[unit];
        let (keyword, subschema): (Option<&str>, Option<usize>) = match kind {
            TraceKind::Subschema { .. } => (None, Some(unit)),
            TraceKind::Pass(name) => (Some(schema.keyword_name(*name)), *parent),
            TraceKind::Annotation(source) => (Some(schema.annotation(source).0), *parent),
            TraceKind::Error(error) => {
                return error.locations().clone();
            }
        };
        let text = |segment: Segment| -> Cow<'a, str> {
            match segment {
                Segment::Kw(keyword) => Cow::Borrowed(keyword.as_str()),
                Segment::Name(start, end) => Cow::Borrowed(&trace.names[start..end]),
                Segment::Index(index) => Cow::Owned(index.to_string()),
                Segment::Pattern(id) => Cow::Borrowed(&schema.pattern(id).source),
            }
        };
        // Segments leaf first, as `locations` collects them; `after_ref` is how many were
        // collected when the nearest reference was reached, and its target.
        let mut instance: Vec<Cow<'_, str>> = Vec::with_capacity(8);
        let mut segments: Vec<Cow<'_, str>> = Vec::with_capacity(16);
        let mut after_ref: Option<(usize, NodeId)> = None;
        segments.extend(keyword.map(Cow::Borrowed));
        let mut cursor: Option<usize> = subschema;
        while let Some(index) = cursor {
            let TraceUnit { parent, kind } = &trace.units[index];
            if let TraceKind::Subschema { step, .. } = kind {
                instance.extend(step.instance.map(text));
                if let Some(target) = step.target
                    && after_ref.is_none()
                {
                    after_ref = Some((segments.len(), target));
                }
                segments.extend(step.schema.iter().rev().flatten().copied().map(text));
            }
            cursor = *parent;
        }
        let absolute: Option<String> = after_ref.and_then(|(count, target)| {
            let base: &str = schema.target_uris.get(&target)?;
            let mut uri: String = String::with_capacity(base.len() + 64);
            uri.push_str(base);
            json_pointer::push_uri_fragment(segments[..count].iter().rev().map(|s| &**s), &mut uri);
            Some(uri)
        });
        UnitLocations {
            instance_location: JsonPointer::from_segments(instance.iter().rev().map(|s| &**s)),
            keyword_location: JsonPointer::from_segments(segments.iter().rev().map(|s| &**s)),
            absolute_keyword_location: absolute,
        }
    }
}

/// The names of the members of `object` whose positions `at` accepts, in member order.
fn names_at<I: Instance>(object: &I::Object, at: impl Fn(usize) -> bool) -> Value {
    Value::Array(
        object
            .iter()
            .enumerate()
            .filter(|(i, _)| at(*i))
            .map(|(_, (key, _))| Value::String(key.to_string()))
            .collect(),
    )
}

/// Walking an object and a name list together (or looking each member up in the list) pays off
/// while neither has more than this many entries per entry of the other; past it, looking up the
/// smaller side's entries in the larger one is cheaper.
const MERGE_RATIO: usize = 4;

/// The longest string and array a member's schema may read before the walk that checks
/// `required` too has found every required name (see [`Node::bounded`]).
pub(super) const SHORT: usize = 64;

/// Whether the object (its keys in sorted order) has every one of the sorted, distinct `names`:
/// one walk over both. It only asks whether a key is the name, which the lengths mostly decide:
/// ordering them, to stop at the first key past a missing name, costs more per key.
fn contains_all_names<I: Instance>(object: &I::Object, names: &[Box<str>]) -> bool {
    let mut keys = object.iter().map(|(key, _)| key);
    names.iter().all(|name| keys.any(|key| key == &**name))
}

/// Records, in the collect and trace modes, the error `$kind` of the keyword `$keyword`
/// evaluated at `$location`, and evaluates to `false` (the keyword failed).
macro_rules! fail {
    ($mode:ident, $this:expr, $cx:expr, $location:expr, $keyword:expr, $kind:expr) => {{
        if $mode::ALL {
            $this.report::<$mode>(
                $cx,
                $location,
                Some($keyword),
                || 0,
                |_| Details::from($kind),
            );
        }
        false
    }};
}

/// [`fail!`] for a kind that is rendered when it is read: `$make` appends the text the kind
/// quotes, about `$quoted` bytes, to the packed error.
macro_rules! fail_packed {
    ($mode:ident, $this:expr, $cx:expr, $location:expr, $keyword:expr, $quoted:expr, $make:expr) => {{
        if $mode::ALL {
            $this.report::<$mode>($cx, $location, Some($keyword), || $quoted, $make);
        }
        false
    }};
}

/// Runs `$check` for each of a keyword's parts; a failure stops the loop in verdict mode and
/// is remembered in the collect and trace modes. Evaluates to whether every part passed.
macro_rules! each {
    ($mode:ident, $iter:expr, |$item:pat_param| $check:expr) => {{
        let mut valid: bool = true;
        for $item in $iter {
            if !$check {
                valid = false;
                if !$mode::ALL {
                    break;
                }
            }
        }
        valid
    }};
}

/// The keyword an error is of.
#[derive(Clone, Copy)]
enum KeywordRef<'a> {
    Kw(Kw),
    /// A custom keyword, by name.
    Custom(&'a str),
}

/// The shared inputs of a keyword check.
pub(super) struct At<'i, 'l, I> {
    pub(super) instance: &'i I,
    pub(super) location: &'l Location<'l>,
}

impl<I> Clone for At<'_, '_, I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I> Copy for At<'_, '_, I> {}

impl CompiledSchema {
    /// Whether `instance` is valid against the schema. Stops at the first failing keyword and
    /// allocates nothing for errors, so it is the fastest check; equal to
    /// `self.validate(instance).is_ok()`.
    #[must_use]
    pub fn is_valid<I: Instance>(&self, instance: &I) -> bool {
        let mut cx: Context = self.context_for(&[self.root], instance);
        self.eval::<Verdict, _>(self.root, instance, &Location::ROOT, &mut cx, None)
            && cx.guard.is_none()
    }

    /// Whether `instance` is valid against every node of `nodes` (entry points from
    /// [`CompiledSchema::with_entries`]): [`CompiledSchema::is_valid`] at each, stopping at the
    /// first that fails.
    pub(crate) fn is_valid_at<I: Instance>(&self, nodes: &[NodeId], instance: &I) -> bool {
        let mut cx: Context = self.context_for(nodes, instance);
        nodes.iter().all(|id| {
            self.eval::<Verdict, _>(*id, instance, &Location::ROOT, &mut cx, None)
                && cx.guard.is_none()
        })
    }

    /// Evaluates `instance` against node `id` in collect mode, as a whole.
    #[inline]
    fn collect<I: Instance>(&self, id: NodeId, instance: &I, cx: &mut Context) -> bool {
        if cx.asks {
            self.eval::<Collect, _>(id, instance, &Location::ROOT, cx, None)
        } else {
            self.eval::<Unplanned, _>(id, instance, &Location::ROOT, cx, None)
        }
    }

    /// The result of an evaluation in collect mode: the depth guard's error alone when it fired.
    #[inline]
    fn collected<I: Instance>(
        &self,
        nodes: &[NodeId],
        instance: &I,
        valid: bool,
        cx: Context,
    ) -> ValidationResult {
        if valid && cx.guard.is_none() && cx.errors.is_empty() {
            return Ok(());
        }
        Err(self.refused(nodes, instance, cx))
    }

    /// The errors of a value refused at `nodes`: a crash guard's alone, the error limit's after
    /// those found.
    #[cold]
    fn refused<I: Instance>(
        &self,
        nodes: &[NodeId],
        instance: &I,
        mut cx: Context,
    ) -> Vec<ValidationError> {
        if cx.reordered {
            cx = self.context();
            for id in nodes {
                self.collect(*id, instance, &mut cx);
            }
        }
        let mut errors: Vec<ValidationError> = cx.errors;
        if let Some(error) = cx.guard {
            if error.is_guard() {
                errors.clear();
            }
            errors.push(error);
        }
        errors
    }

    /// The error that ends a list cut short by the error limit.
    pub(crate) fn error_limit_reached(&self) -> ValidationError {
        self.error_at(
            &Location::ROOT,
            None,
            ValidationErrorKind::ErrorLimitReached {
                limit: self.error_limit,
            },
        )
    }

    /// Evaluates `instance` in the verbose trace: its verdict, the trace with every error and
    /// passing assertion, and the depth guard's error when it fired.
    pub(crate) fn trace_verbose<I: Instance>(
        &self,
        instance: &I,
    ) -> (bool, TraceRecord, Option<ValidationError>) {
        let (valid, mut cx): (bool, Context) = self.traced(instance, true, false);
        let trace: TraceRecord = cx
            .trace
            .take()
            .map_or_else(TraceRecord::default, |trace| *trace);
        (valid, trace, cx.guard)
    }

    /// Evaluates `instance` once in the trace mode for its annotations and its errors: the
    /// result [`CompiledSchema::validate_unlimited`] gives, and the trace of its subschemas and
    /// annotations. Past the error limit it evaluates again: an invalid instance for its errors,
    /// and a valid one, whose errors were all of failed branches, for its annotations alone.
    /// With a `requires` that asks a schema it does so at once: the schema is traced the first time
    /// it is met on an object, which has to be where the trace is kept.
    ///
    /// # Errors
    ///
    /// The depth guard's error alone, when it fired. The trace evaluates every `anyOf` / `oneOf` / `not`
    /// branch to the end, where the collect mode stops a branch at its verdict, so the guard can
    /// fire here on an instance the collect mode finds valid: the result then says nothing
    /// about the instance.
    pub(crate) fn trace_annotations<I: Instance>(
        &self,
        instance: &I,
    ) -> Result<(ValidationResult, TraceRecord), Vec<ValidationError>> {
        if self.requires_schemas {
            let result: ValidationResult = self.validate_unlimited(instance);
            if result.is_err() {
                return Ok((result, TraceRecord::default()));
            }
        }
        let (mut valid, mut cx): (bool, Context) =
            self.traced(instance, false, self.requires_schemas);
        if cx.guard.is_none() && cx.trace().full {
            if !valid {
                return Ok((self.validate_unlimited(instance), TraceRecord::default()));
            }
            (valid, cx) = self.traced(instance, false, true);
        }
        if let Some(error) = cx.guard.take() {
            return Err(vec![error]);
        }
        let trace: TraceRecord = cx
            .trace
            .take()
            .map_or_else(TraceRecord::default, |trace| *trace);
        Ok((self.collected(&[self.root], instance, valid, cx), trace))
    }

    /// One evaluation of `instance` in the trace mode, `verbose` or not, or of the subschemas
    /// that pass alone (see [`TraceRecord::passing`]).
    fn traced<I: Instance>(&self, instance: &I, verbose: bool, passing: bool) -> (bool, Context) {
        let mut cx: Context = Context {
            trace: Some(Box::new(TraceRecord {
                verbose,
                passing,
                ..TraceRecord::default()
            })),
            ..self.context()
        };
        let valid: bool =
            self.eval::<Trace, _>(self.root, instance, &Location::ROOT, &mut cx, None);
        (valid, cx)
    }

    /// Validates `instance`, collecting every error (one per problem, see [`ValidationError`]).
    /// When the instance nests deeper than the depth guard allows, the result is that one
    /// [`ValidationErrorKind::DepthLimitExceeded`]. When there are more errors than
    /// [`CompiledSchemaBuilder::error_limit`], the list is cut short and ends with
    /// [`ValidationErrorKind::ErrorLimitReached`].
    ///
    /// Under [`CompiledSchemaBuilder::max_errors`], evaluation ends at the limit's error and the
    /// result is the first errors in this order, as many as the limit. The depth guard then
    /// fires only when evaluation nests too deeply before the limit is reached, and its error
    /// follows the errors found before it.
    ///
    /// [`CompiledSchemaBuilder::error_limit`]: super::CompiledSchemaBuilder::error_limit
    /// [`CompiledSchemaBuilder::max_errors`]: super::CompiledSchemaBuilder::max_errors
    ///
    /// # Errors
    ///
    /// Returns `Err(errors)` when the instance does not conform to the schema.
    pub fn validate<I: Instance>(&self, instance: &I) -> ValidationResult {
        if let Some(limit) = self.max_errors {
            return self.validate_limited(instance, limit.get());
        }
        // `validate_unlimited`'s body, written out: calling it measured up to 10% slower on
        // valid instances (`make benchmark`).
        let mut cx: Context = self.context_for(&[self.root], instance);
        let valid: bool = self.collect(self.root, instance, &mut cx);
        if cx.guard.is_some() {
            return Err(self.refused(&[self.root], instance, cx));
        }
        if valid && cx.errors.is_empty() {
            Ok(())
        } else {
            Err(cx.errors)
        }
    }

    /// [`CompiledSchema::validate`] without [`CompiledSchemaBuilder::max_errors`]: every error up
    /// to the error limit, for the outputs `max_errors` does not cut short.
    ///
    /// [`CompiledSchemaBuilder::max_errors`]: super::CompiledSchemaBuilder::max_errors
    pub(crate) fn validate_unlimited<I: Instance>(&self, instance: &I) -> ValidationResult {
        let mut cx: Context = self.context_for(&[self.root], instance);
        let valid: bool = self.collect(self.root, instance, &mut cx);
        self.collected(&[self.root], instance, valid, cx)
    }

    /// [`CompiledSchema::validate`] ending at the `limit`-th error.
    fn validate_limited<I: Instance>(&self, instance: &I, limit: usize) -> ValidationResult {
        let mut cx: Context = Context {
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
            ..self.context_for(&[self.root], instance)
        };
        let mut valid: bool =
            self.eval::<Limited, _>(self.root, instance, &Location::ROOT, &mut cx, None);
        // As in `refused`: a union's causes may be the errors that reached the error limit.
        if cx.reordered {
            cx = Context {
                limit: cx.limit,
                ..self.context()
            };
            valid = self.eval::<Limited, _>(self.root, instance, &Location::ROOT, &mut cx, None);
        }
        // `required` and `additionalProperties` errors are put ahead of the `properties` ones
        // after the walk (see `closed_properties_failed`), so the list can run past the limit.
        cx.errors.truncate(limit);
        if let Some(error) = cx.guard
            && (cx.errors.len() < limit || !error.is_guard())
        {
            cx.errors.push(error);
        }
        if valid && cx.errors.is_empty() {
            return Ok(());
        }
        Err(cx.errors)
    }

    /// The errors of `instance`, found as they are taken: the first by an evaluation that ends
    /// at it, so `next()` on an invalid instance costs about as much as finding one error; the
    /// rest, on the next call, by [`CompiledSchema::validate`]. Taking every error so costs at
    /// most an evaluation more than `validate`, and gives `validate`'s errors in its order, with
    /// two exceptions: when the depth guard fires only after the first error, that error comes
    /// ahead of the guard's; and when the error limit leaves out the first error (a closed object's
    /// missing or unknown member), that error still comes first.
    ///
    /// ```
    /// use json_schema_rs::{CompiledSchema, JsonSchemaSettings, Registry, Schema, ValidationError};
    /// use serde_json::json;
    ///
    /// let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    /// let schema: Schema =
    ///     Schema::new_from_serde_value(&json!({"items": {"type": "string"}}), &settings).unwrap();
    /// let registry: Registry = Registry::new(&schema).unwrap();
    /// let compiled: CompiledSchema = CompiledSchema::new(&registry).unwrap();
    /// let first: Vec<String> = compiled
    ///     .iter_errors(&json!([1, 2, 3]))
    ///     .take(2)
    ///     .map(|error: ValidationError| error.to_string())
    ///     .collect();
    /// assert_eq!(vec!["/0: expected string, got number", "/1: expected string, got number"], first);
    /// ```
    #[must_use]
    pub fn iter_errors<'a, I: Instance>(&'a self, instance: &'a I) -> ErrorIter<'a, I> {
        ErrorIter {
            schema: self,
            instance,
            state: ErrorIterState::Start,
        }
    }

    /// [`CompiledSchema::validate_at`], also giving the branch each `anyOf` / `oneOf` chose for
    /// each value it was evaluated on, in the dynamic scope it was evaluated in.
    pub(crate) fn validate_recording_at<I: Instance>(
        &self,
        nodes: &[NodeId],
        instance: &I,
    ) -> (ValidationResult, UnionChoices) {
        // Only a plan made for it records the choices.
        let mut cx: Context = if self.plan.as_ref().is_some_and(|plan| plan.chooses) {
            self.context_for(nodes, instance)
        } else {
            self.context()
        };
        cx.choices = Some(UnionChoices::default());
        let mut valid: bool = true;
        for id in nodes {
            valid &= self.collect(*id, instance, &mut cx);
        }
        let mut choices: UnionChoices = cx.choices.take().unwrap_or_default();
        choices.finish();
        (self.collected(nodes, instance, valid, cx), choices)
    }

    /// Whether `instance` satisfies `node` entered from the dynamic scope `scope` (outermost
    /// first). When it does, the choices made are added to `choices`, which
    /// [`UnionChoices::finish`] then readies.
    pub(crate) fn choose_in<I: Instance>(
        &self,
        node: NodeId,
        scope: &[Scope],
        instance: &I,
        choices: &mut UnionChoices,
    ) -> bool {
        let before: usize = choices.entries.len();
        let mut cx: Context = Context {
            choices: Some(std::mem::take(choices)),
            dynamic_scope: scope.to_vec(),
            ..self.context()
        };
        let valid: bool = self.eval::<Verdict, _>(node, instance, &Location::ROOT, &mut cx, None)
            && cx.guard.is_none();
        *choices = cx.choices.take().unwrap_or_default();
        if !valid {
            choices.entries.truncate(before);
        }
        valid
    }

    /// Whether `instance` satisfies `keyword` alone, in no dynamic scope.
    pub(super) fn holds<I: Instance>(&self, keyword: &Keyword, instance: &I) -> bool {
        let at: At<'_, '_, I> = At {
            instance,
            location: &Location::ROOT,
        };
        let cx: &mut Context = &mut self.context();
        // The walk that a list marked `Required::in_walk` leaves its check to is not asked here.
        if let (Keyword::Required(required), InstanceRef::Object(object)) =
            (keyword, instance.view())
        {
            return self.required_names::<Verdict, _>(required, object, at, cx);
        }
        self.keyword::<Verdict, _>(keyword, at, cx, None)
    }

    /// A fresh evaluation state. Its depth starts `max_depth` levels below the guard, so a lower
    /// limit costs the hot path nothing: the check stays a compare with a constant.
    fn context(&self) -> Context {
        #[cfg(test)]
        EVALUATIONS.with(|count| count.set(count.get() + 1));
        Context {
            depth: DEPTH_LIMIT - self.max_depth,
            remember_from: REMEMBER_AFTER,
            room: self.error_limit,
            ..Context::default()
        }
    }

    /// [`CompiledSchema::context`] for `instance`, asking the plan where it may be.
    #[inline]
    fn context_for<I: Instance>(&self, nodes: &[NodeId], instance: &I) -> Context {
        Context {
            asks: self.asks(nodes, instance),
            ..self.context()
        }
    }

    /// Whether the validation of `instance` against `nodes` asks the [`plan`](super::plan).
    #[inline]
    fn asks<I: Instance>(&self, nodes: &[NodeId], instance: &I) -> bool {
        <I::Object as InstanceObject<I>>::UNIQUE_NAMES
            && self
                .plan
                .as_ref()
                .is_some_and(|plan| nodes.iter().all(|node| plan.fits(self, *node, instance)))
    }

    /// Validates `instance` against every node of `nodes` (entry points from
    /// [`CompiledSchema::with_entries`]): the errors of each node in order, each with keyword
    /// locations relative to its node, exactly as when it is the root. When the depth guard
    /// fires, the result is that one error.
    pub(crate) fn validate_at<I: Instance>(
        &self,
        nodes: &[NodeId],
        instance: &I,
    ) -> ValidationResult {
        let mut cx: Context = self.context();
        // The value of a generated newtype is a leaf.
        if nodes
            .iter()
            .all(|id| self.leaf_verdict::<Collect, _>(*id, instance, &cx) == Some(true))
        {
            return Ok(());
        }
        cx.asks = self.asks(nodes, instance);
        let mut valid: bool = true;
        for id in nodes {
            valid &= self.collect(*id, instance, &mut cx);
        }
        self.collected(nodes, instance, valid, cx)
    }

    /// Records the error `make` builds, of `keyword` (`None`: of the subschema itself) evaluated
    /// at `location`. Out of line and cold, so building the error (its locations, `quoted` and
    /// temporaries) takes no code or space in the evaluator's recursive frames.
    #[cold]
    #[inline(never)]
    fn report<M: Mode>(
        &self,
        cx: &mut Context,
        location: &Location<'_>,
        keyword: Option<Kw>,
        quoted: impl FnOnce() -> usize,
        make: impl FnOnce(&mut String) -> Details,
    ) {
        if !self.takes_error::<M>(cx) {
            return;
        }
        let error: ValidationError =
            self.pack(location, keyword.map(KeywordRef::Kw), quoted(), make);
        cx.record::<M>(error);
    }

    /// Whether the error just found is to be built and recorded, which counts it against the
    /// error limit. An error past the limit ends the evaluation (see [`Context::guard`]); in the
    /// trace, whose branches' errors say nothing about the verdict, it ends the recording (see
    /// [`TraceRecord::full`]).
    fn takes_error<M: Mode>(&self, cx: &mut Context) -> bool {
        if M::LIMITED && cx.stopped || M::TRACE && !cx.trace().error_found() {
            return false;
        }
        if cx.room > 0 {
            cx.room -= 1;
            return true;
        }
        if M::TRACE {
            cx.trace().full = true;
        } else if cx.guard.is_none() {
            cx.guard = Some(self.error_limit_reached());
        }
        false
    }

    /// The error `kind` of `keyword` (`None`: of the subschema itself) evaluated at `location`,
    /// with its instance path and keyword locations.
    fn error_at(
        &self,
        location: &Location<'_>,
        keyword: Option<Kw>,
        kind: ValidationErrorKind,
    ) -> ValidationError {
        self.pack(location, keyword.map(KeywordRef::Kw), 0, |_| kind.into())
    }

    /// The error of `keyword` evaluated at `location`, its steps copied into one buffer; `make`
    /// appends the text its kind quotes, about `quoted` bytes.
    fn pack(
        &self,
        location: &Location<'_>,
        keyword: Option<KeywordRef<'_>>,
        quoted: usize,
        make: impl FnOnce(&mut String) -> Details,
    ) -> ValidationError {
        // An estimate that rarely falls short: counting each step exactly slows every error.
        let mut room: usize = packed::text_room(quoted)
            + match keyword {
                Some(KeywordRef::Custom(name)) => 8 + name.len(),
                _ => 8,
            };
        let mut cursor: Option<&Location<'_>> = Some(location);
        while let Some(frame) = cursor {
            room += match frame.step {
                Step::Root => 0,
                Step::Key(key, _) => 8 + key.len(),
                _ => 8,
            };
            cursor = frame.parent;
        }
        let mut steps: Packer = Packer::with_capacity(room);
        match keyword {
            None => {}
            Some(KeywordRef::Kw(keyword)) => steps.in_place(SchemaPath::Keyword(keyword)),
            Some(KeywordRef::Custom(name)) => steps.custom(name),
        }
        let mut nearest: Option<NodeId> = None;
        let mut cursor: Option<&Location<'_>> = Some(location);
        while let Some(frame) = cursor {
            match frame.step {
                Step::Root => {}
                Step::Key(key, via) => steps.member(key, self.schema_path(via)),
                Step::Index(index, via) => steps.item(index, self.schema_path(via)),
                Step::InPlace(via) => steps.in_place(self.schema_path(via)),
                Step::Ref {
                    target, keyword, ..
                } => {
                    nearest.get_or_insert(target);
                    steps.reference(keyword);
                }
            }
            cursor = frame.parent;
        }
        let base: Option<Arc<str>> =
            nearest.and_then(|target| self.target_uris.get(&target).cloned());
        let (packed, details) = steps.finish(base, make);
        #[cfg(test)]
        assert_eq!(
            self.locations(
                location,
                keyword.map(|keyword| match keyword {
                    KeywordRef::Kw(keyword) => keyword.as_str(),
                    KeywordRef::Custom(name) => name,
                })
            ),
            packed.locations(),
            "a packed error renders other locations"
        );
        ValidationError::from_packed(packed, details)
    }

    fn schema_path<'s>(&'s self, via: Via<'s>) -> SchemaPath<'s> {
        match via {
            Via::None => SchemaPath::None,
            Via::Keyword(keyword) => SchemaPath::Keyword(keyword),
            Via::Member(keyword) => SchemaPath::Member(keyword),
            Via::Index(keyword, index) => SchemaPath::Index(keyword, index),
            Via::Name(keyword, name) => SchemaPath::Name(keyword, name),
            Via::Pattern(id) => SchemaPath::Name(Kw::PatternProperties, &self.pattern(id).source),
        }
    }

    /// The locations of `keyword` (or of the subschema itself, for `None`) evaluated at
    /// `location`.
    #[cfg(test)]
    pub(crate) fn locations(
        &self,
        location: &Location<'_>,
        keyword: Option<&str>,
    ) -> UnitLocations {
        // Segments leaf first; `after_ref` is how many were collected when the nearest
        // reference was reached, and its target.
        let mut segments: Vec<Cow<'_, str>> = Vec::with_capacity(16);
        let mut after_ref: Option<(usize, NodeId)> = None;
        if let Some(keyword) = keyword {
            segments.push(Cow::Borrowed(keyword));
        }
        let mut cursor: Option<&Location<'_>> = Some(location);
        while let Some(frame) = cursor {
            match frame.step {
                Step::Root => {}
                Step::Key(key, via) => self.push_via(via, Some(Cow::Borrowed(key)), &mut segments),
                Step::Index(index, via) => {
                    self.push_via(via, Some(Cow::Owned(index.to_string())), &mut segments);
                }
                Step::InPlace(via) => self.push_via(via, None, &mut segments),
                Step::Ref {
                    target, keyword, ..
                } => {
                    if after_ref.is_none() {
                        after_ref = Some((segments.len(), target));
                    }
                    segments.push(Cow::Borrowed(keyword.as_str()));
                }
            }
            cursor = frame.parent;
        }
        let absolute: Option<String> = after_ref.and_then(|(count, target)| {
            let base: &str = self.target_uris.get(&target)?;
            let mut uri: String = String::with_capacity(base.len() + 64);
            uri.push_str(base);
            json_pointer::push_uri_fragment(segments[..count].iter().rev().map(|s| &**s), &mut uri);
            Some(uri)
        });
        UnitLocations {
            instance_location: location.pointer(),
            keyword_location: JsonPointer::from_segments(segments.iter().rev().map(|s| &**s)),
            absolute_keyword_location: absolute,
        }
    }

    /// Pushes the schema segments of `via`, last first; `member` is the member name or item
    /// index of the step.
    #[cfg(test)]
    fn push_via<'s>(
        &'s self,
        via: Via<'s>,
        member: Option<Cow<'s, str>>,
        segments: &mut Vec<Cow<'s, str>>,
    ) {
        match via {
            Via::None => {}
            Via::Keyword(keyword) => segments.push(Cow::Borrowed(keyword.as_str())),
            Via::Member(keyword) => {
                segments.push(member.unwrap_or_default());
                segments.push(Cow::Borrowed(keyword.as_str()));
            }
            Via::Index(keyword, index) => {
                segments.push(Cow::Owned(index.to_string()));
                segments.push(Cow::Borrowed(keyword.as_str()));
            }
            Via::Name(keyword, name) => {
                segments.push(Cow::Borrowed(name));
                segments.push(Cow::Borrowed(keyword.as_str()));
            }
            Via::Pattern(id) => {
                segments.push(Cow::Borrowed(&self.pattern(id).source));
                segments.push(Cow::Borrowed(Kw::PatternProperties.as_str()));
            }
        }
    }

    /// The keyword and value of an annotation unit.
    fn annotation<'s>(&'s self, source: &'s AnnotationSource) -> (&'s str, &'s Value) {
        match source {
            AnnotationSource::Node(id, index) => {
                let annotation: &NodeAnnotation = &self.annotations[id].keywords[*index];
                (&annotation.keyword, &annotation.value)
            }
            AnnotationSource::Applicator(keyword, value) => (keyword.as_str(), value),
        }
    }

    fn keyword_name(&self, name: KeywordName) -> &str {
        match name {
            KeywordName::Kw(keyword) => keyword.as_str(),
            KeywordName::Custom(id) => &self.custom_keyword(id).name,
        }
    }

    pub(crate) fn is_false(&self, id: NodeId) -> bool {
        matches!(*self.node(id).keywords, [Keyword::False])
    }

    /// Evaluates node `id` against `instance` at `location`, adding the members / items it
    /// evaluates to `evaluated` when asked to.
    #[inline]
    pub(super) fn eval<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        if M::TRACE {
            return self.eval_traced(id, instance, location, cx, evaluated);
        }
        if M::LIMITED && cx.stopped {
            return false;
        }
        if M::ASKS && cx.asks && !std::mem::take(&mut cx.asked) && evaluated.is_none() {
            if M::ALL {
                if self.union_passes(id, instance, cx) {
                    return true;
                }
            } else if let Some(valid) = self.ask(id, instance, cx) {
                return valid;
            }
        }
        self.eval_node::<M, _>(id, instance, location, cx, evaluated)
    }

    /// The plan's verdict of node `id` on `instance`; `None` when it has none.
    #[inline(never)]
    fn ask<I: Instance>(&self, id: NodeId, instance: &I, cx: &mut Context) -> Option<bool> {
        let plan: &Plan = self.plan.as_deref()?;
        if cx.guard.is_some() {
            return None;
        }
        plan.verdict(self, id, instance, cx)
    }

    /// For the collect mode, whether node `id` is nothing but a union that passes the plan, which
    /// tries only the branches for the kind of `instance`.
    #[inline]
    fn union_passes<I: Instance>(&self, id: NodeId, instance: &I, cx: &mut Context) -> bool {
        let [Keyword::AnyOf(union) | Keyword::OneOf(union)] = &*self.node(id).keywords else {
            return false;
        };
        if Self::union_failed::<Collect, _>(union, instance, cx) {
            return false;
        }
        cx.passed_twice = false;
        let valid: Option<bool> = self.ask(id, instance, cx);
        if valid == Some(false) {
            self.note_failed_union(id, instance, cx);
        }
        valid == Some(true)
    }

    /// Notes that no branch passes of the union that node `id`, or the one it refers to, is beside
    /// a `type`. The plan has just failed it on `instance`.
    #[cold]
    #[inline(never)]
    pub(super) fn note_failed_union<I: Instance>(
        &self,
        mut id: NodeId,
        instance: &I,
        cx: &mut Context,
    ) {
        if cx.passed_twice {
            return;
        }
        // No loop of references stays at one value under a plan.
        while let [Keyword::Ref { target, .. }] = &*self.node(id).keywords {
            id = *target;
        }
        if let [Keyword::AnyOf(union) | Keyword::OneOf(union)]
        | [
            Keyword::Type { .. },
            Keyword::AnyOf(union) | Keyword::OneOf(union),
        ] = &*self.node(id).keywords
        {
            cx.failed_union = Some((union_address(union), std::ptr::from_ref(instance).addr()));
        }
    }

    /// Whether `union` is known to fail on `instance` (see [`Context::failed_union`]).
    #[inline]
    fn union_failed<M: Mode, I: Instance>(union: &Union, instance: &I, cx: &Context) -> bool {
        M::PLANNED
            && cx.failed_union == Some((union_address(union), std::ptr::from_ref(instance).addr()))
    }

    /// Records the errors of a value that failed node `id`: [`CompiledSchema::eval`], sparing a
    /// leaf the check that it fails.
    #[cold]
    #[inline(never)]
    pub(super) fn explain<I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
    ) -> bool {
        let node: &Node = self.node(id);
        if node.is_leaf() && cx.guard.is_none() {
            return self.keywords::<Collect, _>(node, At { instance, location }, cx, None);
        }
        self.eval::<Collect, _>(id, instance, location, cx, None)
    }

    /// Records the error of a member that `additionalProperties: false` rejects.
    #[cold]
    #[inline(never)]
    pub(super) fn unknown_member<M: Mode>(
        &self,
        location: &Location<'_>,
        key: &str,
        cx: &mut Context,
    ) {
        self.report::<M>(
            cx,
            &location.key(key, Via::None),
            Some(Kw::AdditionalProperties),
            || key.len(),
            |text| Details::quoting(PackedKind::AdditionalProperty, key, text),
        );
    }

    /// Whether errors follow the order of the `listed` names, not the members' (see
    /// [`CompiledSchema::listed_members`]).
    #[inline]
    pub(super) fn looks_names_up<I: Instance>(&self, listed: usize, object: &I::Object) -> bool {
        if self.sorted_maps && <I::Object as InstanceObject<I>>::SORTED_KEYS {
            object.len() > MERGE_RATIO * listed
        } else {
            listed <= object.len()
        }
    }

    /// [`CompiledSchema::keywords`] in the collect mode, the plan evaluating the members of
    /// `object` in one walk for all the keywords on them (see [`Plan::members`]).
    pub(super) fn keywords_planned<I: Instance>(
        &self,
        (plan, table): (&Plan, Members<'_>),
        node: &Node,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let (before, after): (&[Keyword], &[Keyword]) = Plan::around(table, &node.keywords);
        let mut valid: bool = true;
        for keyword in before {
            valid &= plan.passes::<I>(self, table, keyword, object)
                || self.keyword::<Collect, _>(keyword, at, cx, None);
        }
        valid &= plan.members(self, table, object, at, cx);
        for keyword in after {
            valid &= plan.passes::<I>(self, table, keyword, object)
                || self.keyword::<Collect, _>(keyword, at, cx, None);
        }
        valid
    }

    /// Whether `instance` passes the leaf keywords of node `id` that every kind of value shares
    /// one operation for, for the plan.
    pub(super) fn leaf_keywords<I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        cx: &Context,
    ) -> bool {
        self.node(id)
            .keywords
            .iter()
            .filter(|keyword| {
                keyword.is_leaf() && !matches!(keyword, Keyword::UserFormat(_) | Keyword::Custom(_))
            })
            .all(|keyword| self.leaf_valid(std::slice::from_ref(keyword), instance, cx))
    }

    /// The verdict of the keyword at `index` of node `id`, for the plan. Its location is never
    /// read: a plan leaves alone what could report one.
    #[inline(never)]
    pub(super) fn keyword_verdict<I: Instance>(
        &self,
        id: NodeId,
        index: u16,
        instance: &I,
        cx: &mut Context,
    ) -> bool {
        let at: At<'_, '_, I> = At {
            instance,
            location: &Location::PLANNED,
        };
        let keyword: &Keyword = &self.node(id).keywords[usize::from(index)];
        self.keyword::<Verdict, _>(keyword, at, cx, None)
    }

    /// The evaluator's own verdict of node `id`, for the plan. Its location is never read.
    #[inline(never)]
    pub(super) fn node_verdict<I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        cx: &mut Context,
    ) -> bool {
        cx.asked = true;
        self.eval::<Verdict, _>(id, instance, &Location::PLANNED, cx, None)
    }

    /// [`CompiledSchema::eval`] in the trace mode: records the subschema's unit and its
    /// annotations, then evaluates it with every unit it makes under its own.
    #[inline(never)]
    fn eval_traced<I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // `propertyNames` evaluates a name, not a value: it annotates nothing.
        let annotates: bool =
            !matches!(location.step, Step::Key(_, Via::Keyword(Kw::PropertyNames)));
        let trace: &mut TraceRecord = cx.trace();
        if trace.full {
            return self.eval::<Verdict, _>(id, instance, location, cx, evaluated);
        }
        if trace.passing && !self.eval::<Verdict, _>(id, instance, location, cx, None) {
            return false;
        }
        let trace: &mut TraceRecord = cx.trace();
        // Outside the verbose trace, a subschema that cannot be kept records nothing, nor does
        // anything under it.
        let records: bool = trace.records() && (annotates || trace.verbose);
        if !records {
            let quiet: bool = std::mem::replace(&mut trace.quiet, true);
            trace.applicators = false;
            let valid: bool = self.eval_node::<Trace, _>(id, instance, location, cx, evaluated);
            cx.trace().quiet = quiet;
            return valid;
        }
        let unit: usize = trace.units.len();
        let names: usize = trace.names.len();
        let step: UnitStep = trace.step(location.step);
        trace.push(TraceKind::Subschema {
            valid: false,
            annotates,
            step,
        });
        let outer: Option<usize> = trace.current.replace(unit);
        let node_annotations: Option<&NodeAnnotations> = self.annotations.get(&id);
        if let Some(annotations) = node_annotations {
            for (index, _) in annotations.keywords.iter().enumerate().filter(|(_, a)| {
                !a.strings_only || matches!(instance.view(), InstanceRef::String(_))
            }) {
                trace.push(TraceKind::Annotation(AnnotationSource::Node(id, index)));
            }
        }
        #[cfg(test)]
        self.assert_rendered_locations(trace, unit, location);
        trace.applicators = node_annotations.is_some_and(|a| a.applicators);
        let valid: bool = self.eval_node::<Trace, _>(id, instance, location, cx, evaluated);
        let trace: &mut TraceRecord = cx.trace();
        trace.current = outer;
        if valid || trace.verbose {
            if let TraceKind::Subschema { valid: passed, .. } = &mut trace.units[unit].kind {
                *passed = valid;
            }
        } else {
            // Nothing under a failing subschema is kept: its units are dropped.
            trace.units.truncate(unit);
            trace.names.truncate(names);
        }
        valid
    }

    /// Checks that [`Locator`] renders each unit from `from` on (a subschema unit and its
    /// annotations, just recorded at `location`) exactly as [`CompiledSchema::locations`] does
    /// from the live location, so every traced evaluation in the tests checks the lazy rendering.
    #[cfg(test)]
    fn assert_rendered_locations(&self, trace: &TraceRecord, from: usize, location: &Location<'_>) {
        let locator: Locator<'_> = Locator::new(self, trace);
        for (unit, TraceUnit { kind, .. }) in trace.units.iter().enumerate().skip(from) {
            let keyword: Option<&str> = match kind {
                TraceKind::Subschema { .. } => None,
                TraceKind::Annotation(source) => Some(self.annotation(source).0),
                TraceKind::Error(_) | TraceKind::Pass(_) => continue,
            };
            assert_eq!(
                locator.locations(unit),
                self.locations(location, keyword),
                "unit {unit} renders different locations"
            );
        }
    }

    /// [`CompiledSchema::eval`] outside the trace's bookkeeping.
    fn eval_node<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let node: &Node = self.node(id);
        if node.keywords.is_empty() {
            return true;
        }
        if cx.guard.is_some() {
            return false;
        }
        if cx.depth >= DEPTH_LIMIT {
            self.depth_exceeded(location, cx);
            return false;
        }
        // A leaf that passes is valid in the verdict and collect modes (it records nothing); one
        // that fails is evaluated again below in collect mode, which builds its errors. The
        // trace records every keyword that passes, so it evaluates each.
        if node.is_leaf() && !M::TRACE {
            if self.leaf_valid(&node.keywords, instance, cx) {
                return true;
            }
            if !M::ALL {
                return false;
            }
        }
        if self.remembers && !M::TRACE && !std::mem::take(&mut cx.entering) {
            if cx.remembers() {
                // Out of line and cold: in `eval_node` it cost every schema 5 to 9% more instructions.
                return self.eval_remembering::<M, _>(id, instance, location, cx, evaluated);
            }
            Self::count(1 + size(instance), cx);
        }
        #[cfg(test)]
        NODES.with(|count| count.set(count.get() + 1));
        cx.depth += 1;
        let entered: bool = self.uses_dynamic_scope && cx.dynamic_scope.last() != Some(&node.scope);
        if entered {
            cx.dynamic_scope.push(node.scope);
        }
        let at: At<'_, '_, I> = At { instance, location };
        let valid: bool = if M::PLANNED
            && cx.asks
            && evaluated.is_none()
            && let InstanceRef::Object(object) = instance.view()
            && let Some(plan) = self.plan.as_deref()
            && let Some(table) = plan.table(node)
        {
            self.keywords_planned((plan, table), node, object, at, cx)
        } else if node.has_unevaluated {
            self.keywords_with_unevaluated::<M, _>(node, at, cx, evaluated)
        } else {
            self.keywords::<M, _>(node, at, cx, evaluated)
        };
        if entered {
            cx.dynamic_scope.pop();
        }
        cx.depth -= 1;
        valid
    }

    /// The rest of [`CompiledSchema::eval_node`] once verdicts are remembered.
    #[cold]
    #[inline(never)]
    fn eval_remembering<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // Only what enters a member or an item is remembered.
        let repeatable: bool =
            self.node(id).remembers && matches!(location.step, Step::Key(..) | Step::Index(..));
        self.remembered::<M, _>(id, instance, repeatable, cx, |cx| {
            cx.entering = true;
            cx.asked = M::ASKS && cx.asks;
            self.eval::<M, _>(id, instance, location, cx, evaluated)
        })
    }

    /// The verdict of `run`, which decides `instance` for `key` (a node, or what a plan has of
    /// one): the one remembered, if any, and else remembered when `repeatable`. Counts the work.
    #[cold]
    #[inline(never)]
    pub(super) fn remembered<M: Mode, I: Instance>(
        &self,
        key: NodeId,
        instance: &I,
        mut repeatable: bool,
        cx: &mut Context,
        run: impl FnOnce(&mut Context) -> bool,
    ) -> bool {
        let before: u64 = cx.work.get();
        let size: u64 = size(instance);
        let verdicts: &mut Verdicts = cx.verdicts.get_or_insert_default();
        if repeatable {
            if let Some(resume) = verdicts.pause(before) {
                cx.remember_from = resume;
                Self::count(1 + size, cx);
                return run(cx);
            }
            // Nor what holds nothing to come back to.
            repeatable = size != 0;
        }
        if !repeatable {
            Self::count(1 + size, cx);
            cx.deepest = cx.deepest.max(cx.depth + 1);
            return run(cx);
        }
        let address: usize = std::ptr::from_ref(instance).addr();
        self.anchor_scope(&cx.dynamic_scope, &mut verdicts.scope);
        // In the modes that collect errors only a passing verdict will do: a failing evaluation
        // has errors to give.
        if let Some(found) = verdicts.recall(key, address, cx.depth, M::ALL) {
            Self::count(found.work, cx);
            cx.deepest = cx.deepest.max(cx.depth + found.levels);
            return found.valid;
        }
        let round: u32 = verdicts.round;
        Self::count(1 + size, cx);
        let deepest: usize = std::mem::replace(&mut cx.deepest, cx.depth + 1);
        let valid: bool = run(cx);
        let found: recursion::Verdict = recursion::Verdict {
            valid,
            depth: cx.depth,
            levels: cx.deepest - cx.depth,
            work: cx.work.get() - before,
        };
        cx.deepest = cx.deepest.max(deepest);
        // Not when a crash guard cut it short, nor after a pause, which kept no `deepest`. A
        // failure only from the verdict mode: the others go on past the first failure, so deeper
        // than the verdict needs, or end early at their limit.
        if found.is_worth_keeping()
            && cx.guard.is_none()
            && (valid || !M::ALL)
            && let Some(verdicts) = cx.verdicts.as_mut()
            && verdicts.round == round
        {
            self.anchor_scope(&cx.dynamic_scope, &mut verdicts.scope);
            verdicts.remember(key, address, found);
        }
        valid
    }

    /// Adds `work` to [`Context::work`].
    #[inline]
    pub(super) fn count(work: u64, cx: &Context) {
        cx.work.set(cx.work.get().saturating_add(work));
    }

    /// Puts the distinct anchor-declaring resources of `dynamic_scope` in `scope`, outermost
    /// first: all that evaluation reads of it.
    fn anchor_scope(&self, dynamic_scope: &[Scope], scope: &mut Vec<Scope>) {
        scope.clear();
        if self.uses_dynamic_scope {
            for resource in dynamic_scope {
                if self.declares_anchor(*resource) && !scope.contains(resource) {
                    scope.push(*resource);
                }
            }
        }
    }

    /// The verdict of node `id` on `instance` when it is a leaf, decided where
    /// [`CompiledSchema::eval`] would decide it: only while the depth guard has not fired and the
    /// node sits below the limit, so it is exactly `eval`'s verdict. Callers try it before
    /// building the child's location; they still call `eval` for a node that is not a leaf, and
    /// in collect mode for a leaf that fails, to record its errors.
    #[inline]
    fn leaf_verdict<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        cx: &Context,
    ) -> Option<bool> {
        if M::TRACE {
            return None;
        }
        let node: &Node = self.node(id);
        if node.leaf_levels == 0
            || cx.guard.is_some()
            || cx.depth + usize::from(node.leaf_levels) > DEPTH_LIMIT
        {
            return None;
        }
        match node.only_type {
            Some(_) if node.chooses && cx.choices.is_some() => None,
            Some((types, integer_semantics)) => Some(types.matches(instance, integer_semantics)),
            None => Some(self.leaf_valid(&node.keywords, instance, cx)),
        }
    }

    /// [`CompiledSchema::leaf_verdict`] for a branch of a union, which most instances fail: also
    /// decides a node whose leading `type` rejects `instance`.
    #[inline]
    fn branch_verdict<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        cx: &Context,
    ) -> Option<bool> {
        if M::TRACE || cx.guard.is_some() {
            return None;
        }
        let node: &Node = self.node(id);
        if node.leaf_levels != 0 {
            return self.leaf_verdict::<M, _>(id, instance, cx);
        }
        match node.keywords.first() {
            Some(Keyword::Type {
                types,
                integer_semantics,
            }) if cx.depth < DEPTH_LIMIT && !types.matches(instance, *integer_semantics) => {
                Some(false)
            }
            _ => None,
        }
    }

    /// Tries the branches of an `anyOf` or `oneOf` (`keyword`) in turn until `most` of them
    /// passed, when no annotations are wanted: how many passed, and the first that did.
    #[inline(never)]
    fn passing_branches<M: Mode, I: Instance>(
        &self,
        keyword: Kw,
        nodes: &[NodeId],
        at: At<'_, '_, I>,
        cx: &mut Context,
        most: usize,
    ) -> (usize, usize) {
        let mut passed: usize = 0;
        let mut first: usize = 0;
        for (i, node) in nodes.iter().enumerate() {
            let valid: bool = if let Some(valid) =
                self.branch_verdict::<M, _>(*node, at.instance, cx)
            {
                valid
            } else {
                let branch: Location<'_> = at.location.in_place(Via::Index(keyword, index_u32(i)));
                self.eval::<M, _>(*node, at.instance, &branch, cx, None)
            };
            if valid {
                if passed == 0 {
                    first = i;
                }
                passed += 1;
                if passed == most {
                    break;
                }
            }
        }
        (passed, first)
    }

    /// [`CompiledSchema::leaf_verdict`] on each of `instances`: whether all of them pass, when
    /// node `id` is a leaf.
    #[inline]
    fn leaf_verdict_all<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instances: &[I],
        cx: &Context,
    ) -> Option<bool> {
        if M::TRACE {
            return None;
        }
        let node: &Node = self.node(id);
        if node.leaf_levels == 0
            || cx.guard.is_some()
            || cx.depth + usize::from(node.leaf_levels) > DEPTH_LIMIT
        {
            return None;
        }
        if node.chooses && cx.choices.is_some() {
            return None;
        }
        Some(self.leaf_items(node, instances, cx))
    }

    /// Whether every one of `items` passes the leaf `node`.
    #[inline]
    fn leaf_items<I: Instance>(&self, node: &Node, items: &[I], cx: &Context) -> bool {
        match node.only_type {
            Some((types, integer_semantics)) => items
                .iter()
                .all(|item| types.matches_in_loop(item, integer_semantics)),
            None => self.leaf_valid_all(&node.keywords, items, cx),
        }
    }

    /// Whether `instance` passes every keyword of a leaf node (see [`Node::is_leaf`]): the same
    /// verdicts as [`CompiledSchema::keyword`], without its dispatch or error reporting.
    #[inline(never)]
    fn leaf_valid<I: Instance>(&self, keywords: &[Keyword], instance: &I, cx: &Context) -> bool {
        keywords.iter().all(|keyword| match keyword {
            Keyword::Type {
                types,
                integer_semantics,
            } => types.matches(instance, *integer_semantics),
            Keyword::Enum(id) => self.enum_list(*id).contains(instance),
            Keyword::MinLength(_) | Keyword::MaxLength(_) => {
                self.leaf_valid_length(keyword, instance, cx)
            }
            Keyword::Pattern(_) => self.leaf_valid_pattern(keyword, instance, cx),
            Keyword::MinItems(_) | Keyword::MaxItems(_) | Keyword::Items { .. } => {
                self.leaf_valid_all_arrays(keyword, std::slice::from_ref(instance), cx)
            }
            Keyword::Ref { .. } | Keyword::AnyOf(_) | Keyword::OneOf(_) => {
                self.leaf_valid_applied(keyword, instance, cx)
            }
            _ => self.leaf_valid_rare(keyword, instance, cx),
        })
    }

    /// [`CompiledSchema::leaf_keyword`] on one instance, for the keywords whose check is long.
    /// Out of line: inlined, the compiler converts the instance's number ahead of the loop over
    /// the keywords, for every leaf.
    #[inline(never)]
    fn leaf_valid_rare<I: Instance>(&self, keyword: &Keyword, instance: &I, cx: &Context) -> bool {
        self.leaf_keyword(keyword, std::iter::once(instance), cx)
    }

    /// [`CompiledSchema::leaf_valid_rare`] for the length keywords.
    #[inline(never)]
    fn leaf_valid_length<I: Instance>(
        &self,
        keyword: &Keyword,
        instance: &I,
        cx: &Context,
    ) -> bool {
        match keyword {
            Keyword::MinLength(_) | Keyword::MaxLength(_) => {
                self.leaf_keyword(keyword, std::iter::once(instance), cx)
            }
            _ => self.leaf_valid_rare(keyword, instance, cx),
        }
    }

    /// [`CompiledSchema::leaf_valid_rare`] for `pattern`.
    #[inline(never)]
    fn leaf_valid_pattern<I: Instance>(
        &self,
        keyword: &Keyword,
        instance: &I,
        cx: &Context,
    ) -> bool {
        match keyword {
            Keyword::Pattern(_) => self.leaf_keyword(keyword, std::iter::once(instance), cx),
            _ => self.leaf_valid_rare(keyword, instance, cx),
        }
    }

    /// [`CompiledSchema::leaf_valid_rare`] for the keywords that apply another node in place.
    #[inline(never)]
    fn leaf_valid_applied<I: Instance>(
        &self,
        keyword: &Keyword,
        instance: &I,
        cx: &Context,
    ) -> bool {
        match keyword {
            Keyword::Ref { .. } | Keyword::AnyOf(_) | Keyword::OneOf(_) => {
                self.leaf_keyword(keyword, std::iter::once(instance), cx)
            }
            _ => self.leaf_valid_rare(keyword, instance, cx),
        }
    }

    /// Whether every one of `instances` passes every keyword of a leaf node: [`leaf_valid`] on
    /// each, with the loops swapped. A leaf's keywords only assert, so the order they run in
    /// changes no verdict, and taking each keyword once keeps its dispatch out of the loop over
    /// the instances.
    ///
    /// [`leaf_valid`]: CompiledSchema::leaf_valid
    #[inline(never)]
    fn leaf_valid_all<I: Instance>(
        &self,
        keywords: &[Keyword],
        instances: &[I],
        cx: &Context,
    ) -> bool {
        keywords.iter().all(|keyword| match keyword {
            Keyword::Type {
                types,
                integer_semantics,
            } => instances
                .iter()
                .all(|instance| types.matches_in_loop(instance, *integer_semantics)),
            Keyword::MinItems(_) | Keyword::MaxItems(_) | Keyword::Items { .. } => {
                self.leaf_valid_all_arrays(keyword, instances, cx)
            }
            _ => self.leaf_valid_all_rare(keyword, instances, cx),
        })
    }

    /// [`CompiledSchema::leaf_keyword`] on `instances`, for the keywords whose check is long. Out
    /// of line as [`CompiledSchema::leaf_valid_rare`] is.
    #[inline(never)]
    fn leaf_valid_all_rare<I: Instance>(
        &self,
        keyword: &Keyword,
        instances: &[I],
        cx: &Context,
    ) -> bool {
        self.leaf_keyword(keyword, instances.iter(), cx)
    }

    /// [`CompiledSchema::leaf_valid_all_rare`] for the keywords of an array.
    #[inline(never)]
    fn leaf_valid_all_arrays<I: Instance>(
        &self,
        keyword: &Keyword,
        instances: &[I],
        cx: &Context,
    ) -> bool {
        match keyword {
            Keyword::MinItems(_) | Keyword::MaxItems(_) | Keyword::Items { .. } => {
                self.leaf_keyword(keyword, instances.iter(), cx)
            }
            _ => self.leaf_valid_all_rare(keyword, instances, cx),
        }
    }

    /// Whether each of `instances` passes `keyword`, one of a leaf node's.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "each caller has matched the keyword, so only its arm is left of the copy"
    )]
    #[expect(clippy::too_many_lines, reason = "one arm per leaf keyword")]
    fn leaf_keyword<'v, I: Instance + 'v>(
        &self,
        keyword: &Keyword,
        mut instances: impl Iterator<Item = &'v I>,
        cx: &Context,
    ) -> bool {
        match keyword {
            Keyword::False => instances.next().is_none(),
            Keyword::Type {
                types,
                integer_semantics,
            } => instances.all(|instance| types.matches_in_loop(instance, *integer_semantics)),
            Keyword::Const(expected) => {
                instances.all(|instance| number::json_equal(instance, &expected.value))
            }
            Keyword::Enum(id) => {
                let list: &EnumList = self.enum_list(*id);
                instances.all(|instance| list.contains(instance))
            }
            Keyword::Minimum(minimum) => instances.all(|instance| match instance.view() {
                InstanceRef::Number(n) => number::cmp_num(&n, minimum) != Ordering::Less,
                _ => true,
            }),
            Keyword::Maximum(maximum) => instances.all(|instance| match instance.view() {
                InstanceRef::Number(n) => number::cmp_num(&n, maximum) != Ordering::Greater,
                _ => true,
            }),
            Keyword::ExclusiveMinimum(minimum) => instances.all(|instance| match instance.view() {
                InstanceRef::Number(n) => number::cmp_num(&n, minimum) == Ordering::Greater,
                _ => true,
            }),
            Keyword::ExclusiveMaximum(maximum) => instances.all(|instance| match instance.view() {
                InstanceRef::Number(n) => number::cmp_num(&n, maximum) == Ordering::Less,
                _ => true,
            }),
            Keyword::MultipleOf(multiple_of) => instances.all(|instance| match instance.view() {
                InstanceRef::Number(n) => number::is_multiple_of(&n, multiple_of),
                _ => true,
            }),
            // Lengths count code points; a code point takes one to four bytes.
            Keyword::MinLength(min_length) => instances.all(|instance| match instance.view() {
                InstanceRef::String(s) => {
                    s.len() as u64 / 4 >= *min_length || s.chars().count() as u64 >= *min_length
                }
                _ => true,
            }),
            Keyword::MaxLength(max_length) => instances.all(|instance| match instance.view() {
                InstanceRef::String(s) => {
                    s.len() as u64 <= *max_length || s.chars().count() as u64 <= *max_length
                }
                _ => true,
            }),
            Keyword::Pattern(id) => {
                let pattern: &Pattern = self.pattern(*id);
                // A pattern that may exceed the memory limit never sits in a leaf (see
                // `Node::is_leaf`), so `None` does not occur here.
                instances.all(|instance| match instance.view() {
                    InstanceRef::String(s) => pattern.is_match(s) == Some(true),
                    _ => true,
                })
            }
            Keyword::Format(format) => instances.all(|instance| match instance.view() {
                InstanceRef::String(s) => format.is_valid(s),
                _ => true,
            }),
            Keyword::UserFormat(id) => {
                let format: &UserFormat = self.user_format(*id);
                instances.all(|instance| format.check(instance))
            }
            Keyword::Custom(id) => self.custom_leaf(*id, instances),
            // Only in a reference leaf (see `Node::leaf_levels`), whose target has no reference:
            // this nests one level at most.
            Keyword::Ref { target, .. } => {
                let target: &Node = self.node(*target);
                match target.only_type {
                    Some((types, integer_semantics)) => {
                        instances.all(|instance| types.matches(instance, integer_semantics))
                    }
                    None => {
                        instances.all(|instance| self.leaf_valid(&target.keywords, instance, cx))
                    }
                }
            }
            // Only in a union leaf, whose branches are plain leaves told apart by the string
            // itself: only the picked one can pass, and it does when the string is all it asserts.
            Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                instances.all(|instance| match Self::pick(union, instance) {
                    Pick::Branch(i) => {
                        let keywords: &[Keyword] = &self.node(union.nodes[i]).keywords;
                        keywords.len() == 1 || self.leaf_valid(keywords, instance, cx)
                    }
                    Pick::NoBranch | Pick::Undecided => false,
                })
            }
            // Only in an array leaf, whose `items` schema is a plain leaf or a reference to one:
            // this nests one level at most.
            Keyword::MinItems(min_items) => instances.all(|instance| match instance.view() {
                InstanceRef::Array(items) => items.len() as u64 >= *min_items,
                _ => true,
            }),
            Keyword::MaxItems(max_items) => instances.all(|instance| match instance.view() {
                InstanceRef::Array(items) => items.len() as u64 <= *max_items,
                _ => true,
            }),
            Keyword::Items { node, .. } => {
                let node: &Node = self.node(*node);
                instances.all(|instance| match instance.view() {
                    InstanceRef::Array(items) => {
                        Self::count(items.len() as u64, cx);
                        self.leaf_items(node, items, cx)
                    }
                    _ => true,
                })
            }
            _ => true,
        }
    }

    /// Fires the crash guard for `pattern`, which could not match a string of `length` bytes
    /// within the ECMA engine's memory limit (see [`Pattern::is_match`]).
    #[cold]
    #[inline(never)]
    fn pattern_limit_exceeded(
        &self,
        location: &Location<'_>,
        keyword: Kw,
        pattern: &Pattern,
        length: usize,
        cx: &mut Context,
    ) {
        if cx.guard.is_none() {
            cx.guard = Some(self.error_at(
                location,
                Some(keyword),
                ValidationErrorKind::PatternMemoryLimitExceeded {
                    pattern: Arc::clone(&pattern.source),
                    length,
                    limit: ecma_regex::PIKEVM_MEMORY_LIMIT,
                },
            ));
        }
    }

    #[cold]
    #[inline(never)]
    fn depth_exceeded(&self, location: &Location<'_>, cx: &mut Context) {
        cx.guard = Some(self.error_at(
            location,
            None,
            ValidationErrorKind::DepthLimitExceeded {
                limit: self.max_depth,
            },
        ));
    }

    /// The keywords of a node with `unevaluated*`, which reads every sibling's annotations, so
    /// they are collected here and passed on only when the node passes.
    #[inline(never)]
    fn keywords_with_unevaluated<M: Mode, I: Instance>(
        &self,
        node: &Node,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // Another object's member positions (an enclosing object's) are set aside while this
        // instance is evaluated and put back after, so nested objects do not rebuild each other's.
        let instance: usize = match at.instance.view() {
            InstanceRef::Object(object) => std::ptr::from_ref(object).cast::<()>() as usize,
            _ => 0,
        };
        let outer: Option<Box<MemberPositions>> = cx
            .positions
            .take_if(|positions| instance != 0 && positions.object != instance);
        let mut local: Evaluated = Evaluated::default();
        let valid: bool = self.keywords::<M, _>(node, at, cx, Some(&mut local));
        if outer.is_some() {
            cx.positions = outer;
        }
        if valid && let Some(parent) = evaluated {
            parent.merge(&local);
        }
        valid
    }

    fn keywords<M: Mode, I: Instance>(
        &self,
        node: &Node,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        if M::TRACE {
            return self.keywords_traced(node, at, cx, evaluated);
        }
        each!(M, node.keywords.iter(), |keyword| self.keyword::<M, _>(
            keyword,
            at,
            cx,
            evaluated.as_deref_mut()
        ))
    }

    /// [`CompiledSchema::keywords`] in the trace mode: every keyword, each assertion that passes
    /// recorded as a unit in the verbose trace, and, where the node's applicators annotate, each
    /// applicator's annotation (2020-12 core §10.2–§10.3, §11): the names or indexes it applied a
    /// subschema to, recorded after the subschemas' units.
    #[inline(never)]
    fn keywords_traced<I: Instance>(
        &self,
        node: &Node,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // Every `properties` here marks positions, with or without `unevaluated*` beside it, so
        // an enclosing object's member positions are set aside as in
        // [`CompiledSchema::keywords_with_unevaluated`].
        let outer: Option<Box<MemberPositions>> = Self::set_positions_aside(at.instance, cx);
        let valid: bool = self.keywords_traced_each(node, at, cx, evaluated);
        if outer.is_some() {
            cx.positions = outer;
        }
        valid
    }

    /// The member positions in `cx` when they are another object's than `instance`, taken out of
    /// it: an enclosing object's, put back once `instance` is evaluated, so nested objects do not
    /// rebuild each other's. Trace mode only; [`CompiledSchema::keywords_with_unevaluated`] does
    /// the same inline.
    fn set_positions_aside<I: Instance>(
        instance: &I,
        cx: &mut Context,
    ) -> Option<Box<MemberPositions>> {
        let instance: usize = match instance.view() {
            InstanceRef::Object(object) => std::ptr::from_ref(object).cast::<()>() as usize,
            _ => 0,
        };
        cx.positions
            .take_if(|positions| instance != 0 && positions.object != instance)
    }

    /// [`CompiledSchema::keywords_traced`] once member positions are set aside.
    fn keywords_traced_each<I: Instance>(
        &self,
        node: &Node,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let applicators: bool = cx.trace().applicators;
        let verbose: bool = cx.trace().verbose;
        let mut valid: bool = true;
        for keyword in &node.keywords {
            // Once nothing can be kept, no annotation is computed.
            let passed: bool = if applicators && cx.trace().records() {
                self.keyword_annotated(keyword, at, cx, evaluated.as_deref_mut())
            } else {
                self.keyword::<Trace, _>(keyword, at, cx, evaluated.as_deref_mut())
            };
            if passed && verbose {
                Self::record_pass(keyword, cx);
            }
            valid &= passed;
        }
        valid
    }

    /// Evaluates `keyword` in the trace mode and records its annotation when it is an applicator
    /// that annotates the instance.
    fn keyword_annotated<I: Instance>(
        &self,
        keyword: &Keyword,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        match (keyword, at.instance.view()) {
            (
                Keyword::Properties(_)
                | Keyword::ClosedProperties(_)
                | Keyword::PatternProperties(_)
                | Keyword::AdditionalProperties { .. }
                | Keyword::NoAdditionalProperties(_),
                InstanceRef::Object(object),
            ) => {
                // What this keyword alone evaluated, then added to its siblings'.
                let mut own: Evaluated = Evaluated::default();
                let passed: bool = self.keyword::<Trace, _>(keyword, at, cx, Some(&mut own));
                let names =
                    |marked: &Evaluated| -> Value { names_at::<I>(object, |i| marked.contains(i)) };
                match keyword {
                    Keyword::Properties(_) => {
                        Self::annotate(cx, Kw::Properties, || names(&own));
                    }
                    Keyword::ClosedProperties(_) => {
                        Self::annotate(cx, Kw::Properties, || names(&own));
                        Self::annotate(cx, Kw::AdditionalProperties, || {
                            names_at::<I>(object, |i| !own.contains(i))
                        });
                    }
                    Keyword::PatternProperties(_) => {
                        Self::annotate(cx, Kw::PatternProperties, || names(&own));
                    }
                    Keyword::AdditionalProperties { .. } => {
                        Self::annotate(cx, Kw::AdditionalProperties, || names(&own));
                    }
                    // `additionalProperties: false` evaluates no member it allows.
                    _ => Self::annotate(cx, Kw::AdditionalProperties, || Value::Array(Vec::new())),
                }
                if let Some(evaluated) = evaluated {
                    evaluated.merge(&own);
                }
                passed
            }
            (Keyword::Contains(contains), InstanceRef::Array(items)) if contains.annotates => {
                let mut own: Evaluated = Evaluated::default();
                let passed: bool = self.keyword::<Trace, _>(keyword, at, cx, Some(&mut own));
                Self::annotate(cx, Kw::Contains, || {
                    Value::Array(
                        (0..items.len())
                            .filter(|i| own.contains(*i))
                            .map(Value::from)
                            .collect(),
                    )
                });
                if let Some(evaluated) = evaluated {
                    evaluated.merge(&own);
                }
                passed
            }
            (Keyword::UnevaluatedProperties(_), InstanceRef::Object(object)) => {
                // Read before the keyword marks its own members; built only when it can be kept
                // (a unit not recorded before the keyword is not recorded after it).
                let seen: Option<&Evaluated> = evaluated.as_deref();
                let unevaluated: Option<Value> = cx
                    .trace()
                    .records()
                    .then(|| names_at::<I>(object, |i| !seen.is_some_and(|seen| seen.contains(i))));
                let passed: bool = self.keyword::<Trace, _>(keyword, at, cx, evaluated);
                if let Some(unevaluated) = unevaluated {
                    Self::annotate(cx, Kw::UnevaluatedProperties, || unevaluated);
                }
                passed
            }
            (Keyword::UnevaluatedItems(_), InstanceRef::Array(items)) => {
                let seen: Option<&Evaluated> = evaluated.as_deref();
                let applied: bool =
                    (0..items.len()).any(|i| !seen.is_some_and(|seen| seen.contains(i)));
                let passed: bool = self.keyword::<Trace, _>(keyword, at, cx, evaluated);
                if applied {
                    Self::annotate(cx, Kw::UnevaluatedItems, || Value::Bool(true));
                }
                passed
            }
            (Keyword::Items { keyword: name, .. }, InstanceRef::Array(items)) => {
                let passed: bool = self.keyword::<Trace, _>(keyword, at, cx, evaluated);
                if !items.is_empty() {
                    Self::annotate(cx, *name, || Value::Bool(true));
                }
                passed
            }
            (Keyword::PrefixItems(tuple), InstanceRef::Array(items)) => {
                let passed: bool = self.keyword::<Trace, _>(keyword, at, cx, evaluated);
                Self::annotate_prefix_items(tuple, items.len(), cx);
                passed
            }
            _ => self.keyword::<Trace, _>(keyword, at, cx, evaluated),
        }
    }

    /// Records the annotations of `prefixItems` (2020-12; `items` as an array before it) and of
    /// the keyword for the items after the prefix, on an array of `len` items.
    fn annotate_prefix_items(tuple: &PrefixItems, len: usize, cx: &mut Context) {
        let PrefixItems {
            prefix,
            rest,
            prefix_keyword,
            rest_keyword,
        } = tuple;
        if len > 0 && !prefix.is_empty() {
            // The largest index it applied to, or `true` when that was every index.
            Self::annotate(cx, *prefix_keyword, || {
                if len <= prefix.len() {
                    Value::Bool(true)
                } else {
                    Value::from(prefix.len() - 1)
                }
            });
        }
        if rest.is_some() && len > prefix.len() {
            Self::annotate(cx, *rest_keyword, || Value::Bool(true));
        }
    }

    /// Records the annotation `value` builds of `keyword` of the subschema being evaluated,
    /// when it can be kept.
    fn annotate(cx: &mut Context, keyword: Kw, value: impl FnOnce() -> Value) {
        let trace: &mut TraceRecord = cx.trace();
        if trace.records() {
            trace.push(TraceKind::Annotation(AnnotationSource::Applicator(
                keyword,
                value(),
            )));
        }
    }

    /// Records that `keyword`, which passed, did, when it is an assertion: an applicator's
    /// outcome is its subschemas' units.
    fn record_pass(keyword: &Keyword, cx: &mut Context) {
        let mut names: [Option<KeywordName>; 2] = [None, None];
        match keyword {
            Keyword::Type { .. } => names[0] = Some(KeywordName::Kw(Kw::Type)),
            Keyword::Const(_) => names[0] = Some(KeywordName::Kw(Kw::Const)),
            Keyword::Enum(_) => names[0] = Some(KeywordName::Kw(Kw::Enum)),
            Keyword::Minimum(_) => names[0] = Some(KeywordName::Kw(Kw::Minimum)),
            Keyword::Maximum(_) => names[0] = Some(KeywordName::Kw(Kw::Maximum)),
            Keyword::ExclusiveMinimum(_) => names[0] = Some(KeywordName::Kw(Kw::ExclusiveMinimum)),
            Keyword::ExclusiveMaximum(_) => names[0] = Some(KeywordName::Kw(Kw::ExclusiveMaximum)),
            Keyword::MultipleOf(_) => names[0] = Some(KeywordName::Kw(Kw::MultipleOf)),
            Keyword::Renamed(renamed) => names[0] = Some(KeywordName::Kw(renamed.name)),
            Keyword::MinLength(_) => names[0] = Some(KeywordName::Kw(Kw::MinLength)),
            Keyword::MaxLength(_) => names[0] = Some(KeywordName::Kw(Kw::MaxLength)),
            Keyword::Pattern(_) => names[0] = Some(KeywordName::Kw(Kw::Pattern)),
            Keyword::Format(_) | Keyword::UserFormat(_) => {
                names[0] = Some(KeywordName::Kw(Kw::Format));
            }
            Keyword::Content(content) => {
                if content.encoding.is_some() {
                    names[0] = Some(KeywordName::Kw(Kw::ContentEncoding));
                }
                if content.media_type.is_some() {
                    names[1] = Some(KeywordName::Kw(Kw::ContentMediaType));
                }
            }
            Keyword::Custom(id) => names[0] = Some(KeywordName::Custom(*id)),
            Keyword::MinItems(_) => names[0] = Some(KeywordName::Kw(Kw::MinItems)),
            Keyword::MaxItems(_) => names[0] = Some(KeywordName::Kw(Kw::MaxItems)),
            Keyword::UniqueItems => names[0] = Some(KeywordName::Kw(Kw::UniqueItems)),
            Keyword::Required(_) => names[0] = Some(KeywordName::Kw(Kw::Required)),
            Keyword::MinProperties(_) => names[0] = Some(KeywordName::Kw(Kw::MinProperties)),
            Keyword::MaxProperties(_) => names[0] = Some(KeywordName::Kw(Kw::MaxProperties)),
            Keyword::DependentRequired { keyword, .. } => {
                names[0] = Some(KeywordName::Kw(*keyword));
            }
            _ => {}
        }
        for name in names.into_iter().flatten() {
            cx.trace().push(TraceKind::Pass(name));
        }
    }

    /// Dispatches one keyword. Each keyword is its own function, so a recursive evaluation
    /// holds only the frames of the keywords it passes through.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per keyword; the closed enum is matched exhaustively"
    )]
    fn keyword<M: Mode, I: Instance>(
        &self,
        keyword: &Keyword,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // Each arm views the instance only for the type it needs (DESIGN.md, "Instances other
        // than `serde_json::Value`").
        let instance: &I = at.instance;
        match keyword {
            Keyword::False => self.false_schema::<M, _>(at, cx),
            Keyword::Type {
                types,
                integer_semantics,
            } => {
                types.matches(instance, *integer_semantics)
                    || self.type_error::<M, _>(*types, at, cx)
            }
            Keyword::Const(expected) => self.const_check::<M, _>(expected, at, cx),
            Keyword::Enum(id) => self.enum_check::<M, _>(*id, at, cx),
            Keyword::Minimum(_)
            | Keyword::Maximum(_)
            | Keyword::ExclusiveMinimum(_)
            | Keyword::ExclusiveMaximum(_)
            | Keyword::MultipleOf(_) => match instance.view() {
                InstanceRef::Number(n) => self.numeric::<M, _>(keyword, &n, at, cx),
                _ => true,
            },
            Keyword::Renamed(renamed) => self.renamed::<M, _>(renamed, at, cx),
            Keyword::MinLength(_)
            | Keyword::MaxLength(_)
            | Keyword::Pattern(_)
            | Keyword::Format(_)
            | Keyword::Content(_) => match instance.view() {
                InstanceRef::String(s) => self.string::<M, _>(keyword, s, at, cx),
                _ => true,
            },
            Keyword::UserFormat(id) => self.user_format_check::<M, _>(*id, instance, at, cx),
            Keyword::Custom(id) => self.custom_check::<M, _>(*id, instance, at, cx),
            Keyword::MinItems(_) | Keyword::MaxItems(_) | Keyword::UniqueItems => {
                match instance.view() {
                    InstanceRef::Array(items) => {
                        self.array_assertion::<M, _>(keyword, items, at, cx)
                    }
                    _ => true,
                }
            }
            Keyword::Required(_)
            | Keyword::MinProperties(_)
            | Keyword::MaxProperties(_)
            | Keyword::DependentRequired { .. }
            | Keyword::NoAdditionalProperties(_) => match instance.view() {
                InstanceRef::Object(object) => {
                    self.object_assertion::<M, _>(keyword, object, at, cx)
                }
                _ => true,
            },
            Keyword::Ref {
                target,
                keyword,
                ref_str,
            } => self.follow::<M, _>(*target, *keyword, ref_str, at, cx, evaluated),
            Keyword::DynamicRef(dynamic) => {
                let DynamicRef {
                    fallback,
                    anchor,
                    ref_str,
                } = &**dynamic;
                let target: NodeId = self.dynamic_target(*fallback, anchor, cx);
                self.follow::<M, _>(target, Kw::DynamicRef, ref_str, at, cx, evaluated)
            }
            Keyword::RecursiveRef { fallback, ref_str } => {
                let target: NodeId = cx
                    .dynamic_scope
                    .iter()
                    .find_map(|scope| self.recursive_anchors.get(scope).copied())
                    .unwrap_or(*fallback);
                self.follow::<M, _>(target, Kw::RecursiveRef, ref_str, at, cx, evaluated)
            }
            Keyword::Properties(id) => match instance.view() {
                InstanceRef::Object(object) => {
                    self.properties::<M, _>(self.property_table(*id), object, at, cx, evaluated)
                }
                _ => true,
            },
            Keyword::ClosedProperties(id) => match instance.view() {
                InstanceRef::Object(object) => self.closed_properties::<M, _>(
                    self.property_table(*id),
                    object,
                    at,
                    cx,
                    evaluated,
                ),
                _ => true,
            },
            Keyword::PatternProperties(patterns) => match instance.view() {
                InstanceRef::Object(object) => {
                    self.pattern_properties::<M, _>(patterns, object, at, cx, evaluated)
                }
                _ => true,
            },
            Keyword::AdditionalProperties { node, known } => match instance.view() {
                InstanceRef::Object(object) => {
                    self.additional_properties::<M, _>(*node, known, object, at, cx, evaluated)
                }
                _ => true,
            },
            Keyword::PropertyNames(node) => match instance.view() {
                InstanceRef::Object(object) => self.property_names::<M, _>(*node, object, at, cx),
                _ => true,
            },
            Keyword::DependentSchemas {
                dependencies,
                keyword,
            } => match instance.view() {
                InstanceRef::Object(object) => self.dependent_schemas::<M, _>(
                    dependencies,
                    *keyword,
                    object,
                    at,
                    cx,
                    evaluated,
                ),
                _ => true,
            },
            Keyword::Requires(requires) => self.requires::<M, _>(requires, at, cx),
            Keyword::UnevaluatedProperties(node) => match instance.view() {
                InstanceRef::Object(object) => {
                    self.unevaluated_properties::<M, _>(*node, object, at, cx, evaluated)
                }
                _ => true,
            },
            Keyword::Items { node, keyword } => match instance.view() {
                InstanceRef::Array(items) => self.items::<M, _>(
                    &[],
                    Some(*node),
                    (*keyword, *keyword),
                    items,
                    at,
                    cx,
                    evaluated,
                ),
                _ => true,
            },
            Keyword::PrefixItems(tuple) => match instance.view() {
                InstanceRef::Array(items) => {
                    let PrefixItems {
                        prefix,
                        rest,
                        prefix_keyword,
                        rest_keyword,
                    } = &**tuple;
                    self.items::<M, _>(
                        prefix,
                        *rest,
                        (*prefix_keyword, *rest_keyword),
                        items,
                        at,
                        cx,
                        evaluated,
                    )
                }
                _ => true,
            },
            Keyword::Contains(contains) => match instance.view() {
                InstanceRef::Array(items) => {
                    self.contains::<M, _>(contains, items, at, cx, evaluated)
                }
                _ => true,
            },
            Keyword::UnevaluatedItems(node) => match instance.view() {
                InstanceRef::Array(items) => {
                    self.unevaluated_items::<M, _>(*node, items, at, cx, evaluated)
                }
                _ => true,
            },
            Keyword::AllOf(nodes) => self.all_of::<M, _>(nodes, at, cx, evaluated),
            Keyword::AnyOf(union) => self.any_of::<M, _>(union, at, cx, evaluated),
            Keyword::OneOf(union) => self.one_of::<M, _>(union, at, cx, evaluated),
            Keyword::Not(node) => self.not::<M, _>(*node, at, cx),
            Keyword::IfThenElse {
                condition,
                then,
                otherwise,
            } => self.if_then_else::<M, _>(*condition, *then, *otherwise, at, cx, evaluated),
        }
    }

    /// Checks a user-defined format against an instance of any type. Kept out of line: the
    /// keyword is rare, and inlining it into the dispatch slows every other keyword.
    #[inline(never)]
    fn user_format_check<M: Mode, I: Instance>(
        &self,
        id: UserFormatId,
        instance: &I,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let format: &UserFormat = self.user_format(id);
        format.check(instance)
            || fail!(
                M,
                self,
                cx,
                at.location,
                Kw::Format,
                ValidationErrorKind::InvalidFormat {
                    format: format.name.to_string(),
                    value: instance.to_value().into_owned(),
                }
            )
    }

    /// Whether each of `instances` passes custom keyword `id` (see
    /// [`leaf_keyword`](Self::leaf_keyword)). Out of line, so the hot leaf check that every
    /// leaf node runs keeps its size when no custom keyword is defined.
    #[inline(never)]
    fn custom_leaf<'v, I: Instance + 'v>(
        &self,
        id: CustomKeywordId,
        mut instances: impl Iterator<Item = &'v I>,
    ) -> bool {
        let custom: &CompiledCustomKeyword = self.custom_keyword(id);
        instances.all(|instance| custom.keyword.is_valid(&instance.to_value()))
    }

    /// Checks a custom keyword: [`CustomKeyword::is_valid`](super::CustomKeyword::is_valid) in
    /// the verdict mode, [`CustomKeyword::validate`](super::CustomKeyword::validate) in the
    /// collect mode. Kept out of line like [`user_format_check`](Self::user_format_check).
    #[inline(never)]
    fn custom_check<M: Mode, I: Instance>(
        &self,
        id: CustomKeywordId,
        instance: &I,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let custom: &CompiledCustomKeyword = self.custom_keyword(id);
        if !M::ALL {
            return custom.keyword.is_valid(&instance.to_value());
        }
        match custom.keyword.validate(&instance.to_value()) {
            Ok(()) => true,
            Err(message) => {
                self.report_custom::<M>(cx, at.location, custom, message);
                false
            }
        }
    }

    /// Records the error of a failing custom keyword (see [`report`](Self::report)).
    #[cold]
    #[inline(never)]
    fn report_custom<M: Mode>(
        &self,
        cx: &mut Context,
        location: &Location<'_>,
        custom: &CompiledCustomKeyword,
        message: String,
    ) {
        if !self.takes_error::<M>(cx) {
            return;
        }
        let kind: ValidationErrorKind = ValidationErrorKind::Custom {
            keyword: custom.name.to_string(),
            message,
        };
        let error: ValidationError =
            self.pack(location, Some(KeywordRef::Custom(&custom.name)), 0, |_| {
                kind.into()
            });
        cx.record::<M>(error);
    }

    /// Evaluates a subschema at the same instance, entered through `location`; its
    /// annotations count only when it passes.
    fn in_place<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        match evaluated {
            None => self.eval::<M, _>(id, instance, location, cx, None),
            Some(parent) => self.in_place_annotated::<M, _>(id, instance, location, cx, parent),
        }
    }

    #[inline(never)]
    fn in_place_annotated<M: Mode, I: Instance>(
        &self,
        id: NodeId,
        instance: &I,
        location: &Location<'_>,
        cx: &mut Context,
        parent: &mut Evaluated,
    ) -> bool {
        let mut sub: Evaluated = Evaluated::default();
        let ok: bool = self.eval::<M, _>(id, instance, location, cx, Some(&mut sub));
        if ok {
            parent.merge(&sub);
        }
        ok
    }

    /// Follows a reference (`keyword`) to `target` in place, failing with
    /// [`ValidationErrorKind::RefCycle`] when `target` is already being evaluated at this
    /// instance location.
    fn follow<M: Mode, I: Instance>(
        &self,
        target: NodeId,
        keyword: Kw,
        ref_str: &str,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // The references followed at this instance location are the `Ref` steps above it,
        // through in-place steps: the step that entered the location (a key, an index, the
        // root) ends them, and so does a `requires`, which decides what a loop through it means
        // (see `requires_holds`).
        // Re-entering under a dynamic scope with more anchor-declaring resources is not a
        // loop: a dynamic reference inside may resolve elsewhere. That count only grows
        // along a path and is bounded by the number of resources, so the guard still ends
        // every loop.
        let anchors: usize = self.anchor_resources(cx);
        let mut looping: bool = false;
        let mut cursor: Option<&Location<'_>> = Some(at.location);
        while let Some(frame) = cursor {
            let seen: (NodeId, usize) = match frame.step {
                Step::Ref {
                    target, anchors, ..
                } => (target, anchors),
                Step::Root
                | Step::Key(..)
                | Step::Index(..)
                | Step::InPlace(Via::Keyword(Kw::Requires)) => break,
                Step::InPlace(_) => {
                    cursor = frame.parent;
                    continue;
                }
            };
            if seen == (target, anchors) {
                looping = true;
                break;
            }
            cursor = frame.parent;
        }
        let entered: Location<'_> = Location {
            parent: Some(at.location),
            step: Step::Ref {
                target,
                keyword,
                anchors,
            },
        };
        if looping {
            // The keyword location ends at the reference that closed the loop.
            return fail!(
                M,
                self,
                cx,
                at.location,
                keyword,
                ValidationErrorKind::RefCycle {
                    ref_str: ref_str.to_string(),
                }
            );
        }
        self.in_place::<M, _>(target, at.instance, &entered, cx, evaluated)
    }

    /// How many distinct resources in the dynamic scope declare a dynamic anchor a dynamic
    /// reference can resolve to (`$dynamicAnchor`, or a root `$recursiveAnchor: true`): what
    /// decides where dynamic references resolve. Zero when no schema uses one.
    fn anchor_resources(&self, cx: &Context) -> usize {
        if !self.uses_dynamic_scope {
            return 0;
        }
        cx.dynamic_scope
            .iter()
            .enumerate()
            .filter(|(i, scope)| {
                self.declares_anchor(**scope) && !cx.dynamic_scope[..*i].contains(scope)
            })
            .count()
    }

    /// Whether `resource` declares a dynamic anchor a dynamic reference can resolve to.
    pub(super) fn declares_anchor(&self, resource: Scope) -> bool {
        self.dynamic_anchors.contains_key(&resource)
            || self.recursive_anchors.contains_key(&resource)
    }

    /// The target of a dynamic `$dynamicRef`: the outermost resource in the dynamic scope that
    /// declares `anchor`, else `fallback`.
    fn dynamic_target(&self, fallback: NodeId, anchor: &str, cx: &Context) -> NodeId {
        cx.dynamic_scope
            .iter()
            .find_map(|scope| {
                self.dynamic_anchors.get(scope).and_then(|anchors| {
                    anchors
                        .iter()
                        .find(|(name, _)| **name == *anchor)
                        .map(|(_, node)| *node)
                })
            })
            .unwrap_or(fallback)
    }

    fn false_schema<M: Mode, I: Instance>(&self, at: At<'_, '_, I>, cx: &mut Context) -> bool {
        if M::ALL {
            self.report::<M>(
                cx,
                at.location,
                None,
                || 0,
                |_| PackedKind::FalseSchema.into(),
            );
        }
        false
    }

    fn type_error<M: Mode, I: Instance>(
        &self,
        types: TypeSet,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        fail_packed!(M, self, cx, at.location, Kw::Type, 0, |_| {
            Details::from(PackedKind::Type {
                expected: types,
                got: type_name(at.instance),
            })
        })
    }

    fn const_check<M: Mode, I: Instance>(
        &self,
        expected: &ConstValue,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        number::json_equal(at.instance, &expected.value)
            || fail_packed!(
                M,
                self,
                cx,
                at.location,
                Kw::Const,
                display_len(at.instance),
                |text| {
                    push_display_value(at.instance, text);
                    Details::from(PackedKind::Const(Arc::clone(expected.display())))
                }
            )
    }

    fn enum_check<M: Mode, I: Instance>(
        &self,
        id: EnumId,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        self.enum_list(id).contains(at.instance)
            || fail_packed!(
                M,
                self,
                cx,
                at.location,
                Kw::Enum,
                display_len(at.instance),
                |text| {
                    push_display_value(at.instance, text);
                    Details::from(PackedKind::Enum(Arc::clone(self.enum_display(id))))
                }
            )
    }

    fn numeric<M: Mode, I: Instance>(
        &self,
        keyword: &Keyword,
        n: &Number,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        match keyword {
            Keyword::Minimum(minimum) => {
                number::cmp_num(n, minimum) != Ordering::Less
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::Minimum,
                        ValidationErrorKind::BelowMinimum {
                            minimum: minimum.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            Keyword::Maximum(maximum) => {
                number::cmp_num(n, maximum) != Ordering::Greater
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::Maximum,
                        ValidationErrorKind::AboveMaximum {
                            maximum: maximum.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            Keyword::ExclusiveMinimum(exclusive_minimum) => {
                number::cmp_num(n, exclusive_minimum) == Ordering::Greater
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::ExclusiveMinimum,
                        ValidationErrorKind::NotAboveExclusiveMinimum {
                            exclusive_minimum: exclusive_minimum.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            Keyword::ExclusiveMaximum(exclusive_maximum) => {
                number::cmp_num(n, exclusive_maximum) == Ordering::Less
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::ExclusiveMaximum,
                        ValidationErrorKind::NotBelowExclusiveMaximum {
                            exclusive_maximum: exclusive_maximum.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            Keyword::MultipleOf(multiple_of) => {
                number::is_multiple_of(n, multiple_of)
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MultipleOf,
                        ValidationErrorKind::NotMultipleOf {
                            multiple_of: multiple_of.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            _ => true,
        }
    }

    /// A bound of drafts 0 to 2, named in an error by the keyword the schema writes. Kept out of
    /// line like [`user_format_check`](Self::user_format_check).
    #[inline(never)]
    fn renamed<M: Mode, I: Instance>(
        &self,
        renamed: &Renamed,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let InstanceRef::Number(n) = at.instance.view() else {
            return true;
        };
        let n: &Number = &n;
        match &renamed.check {
            Keyword::ExclusiveMinimum(limit) => {
                number::cmp_num(n, limit) == Ordering::Greater
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        renamed.name,
                        ValidationErrorKind::NotAboveExclusiveMinimum {
                            exclusive_minimum: limit.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            Keyword::ExclusiveMaximum(limit) => {
                number::cmp_num(n, limit) == Ordering::Less
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        renamed.name,
                        ValidationErrorKind::NotBelowExclusiveMaximum {
                            exclusive_maximum: limit.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            Keyword::MultipleOf(limit) => {
                number::is_multiple_of(n, limit)
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        renamed.name,
                        ValidationErrorKind::NotMultipleOf {
                            multiple_of: limit.clone(),
                            actual: n.clone(),
                        }
                    )
            }
            _ => true,
        }
    }

    fn string<M: Mode, I: Instance>(
        &self,
        keyword: &Keyword,
        s: &str,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        // Lengths count Unicode code points; a string has at most as many as it has bytes.
        match keyword {
            Keyword::MinLength(min_length) => {
                // A code point takes at most four bytes: enough bytes decide without counting.
                if s.len() as u64 / 4 >= *min_length {
                    return true;
                }
                let count: u64 = s.chars().count() as u64;
                count >= *min_length
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MinLength,
                        ValidationErrorKind::TooShort {
                            min_length: *min_length,
                            actual_length: count,
                        }
                    )
            }
            Keyword::MaxLength(max_length) => {
                if s.len() as u64 <= *max_length {
                    return true;
                }
                let count: u64 = s.chars().count() as u64;
                count <= *max_length
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MaxLength,
                        ValidationErrorKind::TooLong {
                            max_length: *max_length,
                            actual_length: count,
                        }
                    )
            }
            Keyword::Pattern(id) => {
                let pattern: &Pattern = self.pattern(*id);
                let Some(matched) = pattern.is_match(s) else {
                    self.pattern_limit_exceeded(at.location, Kw::Pattern, pattern, s.len(), cx);
                    return false;
                };
                matched
                    || fail_packed!(M, self, cx, at.location, Kw::Pattern, s.len(), |text| {
                        Details::quoting(PackedKind::Pattern(Arc::clone(&pattern.source)), s, text)
                    })
            }
            Keyword::Format(format) => {
                format.is_valid(s)
                    || fail_packed!(M, self, cx, at.location, Kw::Format, s.len(), |text| {
                        Details::quoting(PackedKind::Format(format.name()), s, text)
                    })
            }
            Keyword::Content(content) => self.content::<M, _>(content, s, at, cx),
            _ => true,
        }
    }

    /// `contentEncoding` / `contentMediaType` on string `s`: a string that does not decode fails
    /// its encoding; a decoded one that is not of the media type fails the media type.
    fn content<M: Mode, I: Instance>(
        &self,
        content: &Content,
        s: &str,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        match content.check(s) {
            None => true,
            Some(ContentFailure::Encoding(encoding)) => fail!(
                M,
                self,
                cx,
                at.location,
                Kw::ContentEncoding,
                ValidationErrorKind::InvalidContentEncoding {
                    encoding: encoding.to_string(),
                    value: s.to_string(),
                }
            ),
            Some(ContentFailure::MediaType(media_type)) => fail!(
                M,
                self,
                cx,
                at.location,
                Kw::ContentMediaType,
                ValidationErrorKind::InvalidContentMediaType {
                    media_type: media_type.to_string(),
                    value: s.to_string(),
                }
            ),
        }
    }

    fn array_assertion<M: Mode, I: Instance>(
        &self,
        keyword: &Keyword,
        items: &[I],
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let count: u64 = items.len() as u64;
        match keyword {
            Keyword::MinItems(min_items) => {
                count >= *min_items
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MinItems,
                        ValidationErrorKind::TooFewItems {
                            min_items: *min_items,
                            actual_count: count,
                        }
                    )
            }
            Keyword::MaxItems(max_items) => {
                count <= *max_items
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MaxItems,
                        ValidationErrorKind::TooManyItems {
                            max_items: *max_items,
                            actual_count: count,
                        }
                    )
            }
            Keyword::UniqueItems => match number::first_duplicate(items) {
                None => true,
                Some(duplicate) => {
                    fail_packed!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::UniqueItems,
                        display_len(duplicate),
                        |text| {
                            push_display_value(duplicate, text);
                            Details::from(PackedKind::DuplicateItems)
                        }
                    )
                }
            },
            _ => true,
        }
    }

    /// Whether `name` is one `properties` or `patternProperties` covers; `Err` with the first
    /// pattern that could not match it within the memory limit (see [`Pattern::is_match`]),
    /// when no name or other pattern covers it.
    pub(crate) fn is_known(&self, known: &KnownProperties, name: &str) -> Result<bool, RegexId> {
        if known
            .names
            .is_some_and(|id| self.property_table(id).contains(name))
        {
            return Ok(true);
        }
        let mut over_limit: Option<RegexId> = None;
        for id in &known.patterns {
            match self.pattern(*id).is_match(name) {
                Some(true) => return Ok(true),
                Some(false) => {}
                None => {
                    over_limit.get_or_insert(*id);
                }
            }
        }
        over_limit.map_or(Ok(false), Err)
    }

    fn object_assertion<M: Mode, I: Instance>(
        &self,
        keyword: &Keyword,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let count: u64 = object.len() as u64;
        match keyword {
            Keyword::Required(required) => self.required::<M, _>(required, object, at, cx),
            Keyword::MinProperties(min_properties) => {
                count >= *min_properties
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MinProperties,
                        ValidationErrorKind::TooFewProperties {
                            min_properties: *min_properties,
                            actual_count: count,
                        }
                    )
            }
            Keyword::MaxProperties(max_properties) => {
                count <= *max_properties
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::MaxProperties,
                        ValidationErrorKind::TooManyProperties {
                            max_properties: *max_properties,
                            actual_count: count,
                        }
                    )
            }
            Keyword::DependentRequired {
                dependencies,
                keyword,
            } => each!(
                M,
                dependencies
                    .iter()
                    .filter(|(name, _)| object.contains_key(name))
                    .flat_map(|(name, required)| required.iter().map(move |r| (name, r))),
                |(name, property)| object.contains_key(property)
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        *keyword,
                        ValidationErrorKind::MissingDependentProperty {
                            property: property.to_string(),
                            required_by: name.to_string(),
                        }
                    )
            ),
            Keyword::NoAdditionalProperties(known) => {
                each!(
                    M,
                    object.iter().map(|(key, _)| key),
                    |key| match self.is_known(known, key) {
                        Ok(known) => {
                            known
                                || fail_packed!(
                                    M,
                                    self,
                                    cx,
                                    &at.location.key(key, Via::None),
                                    Kw::AdditionalProperties,
                                    key.len(),
                                    |text| {
                                        Details::quoting(PackedKind::AdditionalProperty, key, text)
                                    }
                                )
                        }
                        Err(id) => {
                            self.pattern_limit_exceeded(
                                &at.location.key(key, Via::None),
                                Kw::PatternProperties,
                                self.pattern(id),
                                key.len(),
                                cx,
                            );
                            false
                        }
                    }
                )
            }
            _ => true,
        }
    }

    /// Whether the walk of [`Keyword::Properties`] or [`Keyword::ClosedProperties`] checks the
    /// `required` list marked [`Required::in_walk`]. It counts the required members it meets, so no
    /// name may repeat. The trace records each keyword on its own. The limited mode may be done
    /// after a missing name, so it checks the names first. So does an object so near the depth
    /// limit that a member decided before a name is found missing may not fit below it: a bounded
    /// member (see [`Node::bounded`]) is a leaf, which takes up to
    /// [`MOST_LEAF_LEVELS`](super::compiled::MOST_LEAF_LEVELS).
    #[inline]
    fn required_in_walk<M: Mode, I: Instance>(cx: &Context) -> bool {
        !M::TRACE
            && !M::LIMITED
            && <I::Object as InstanceObject<I>>::UNIQUE_NAMES
            && cx.depth + super::compiled::MOST_LEAF_LEVELS <= DEPTH_LIMIT
    }

    /// `required`: decided against the object's sorted keys in one pass when the maps are
    /// sorted and the object is not much larger than the list; errors are built in schema order,
    /// by looking each name up.
    fn required<M: Mode, I: Instance>(
        &self,
        required: &Required,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        if required.in_walk && Self::required_in_walk::<M, I>(cx) {
            return M::ALL || object.len() >= required.sorted.len();
        }
        self.required_names::<M, _>(required, object, at, cx)
    }

    /// [`CompiledSchema::required`] apart from the walk over the members.
    fn required_names<M: Mode, I: Instance>(
        &self,
        required: &Required,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let Required { names, sorted, .. } = required;
        if self.sorted_maps && <I::Object as InstanceObject<I>>::SORTED_KEYS {
            // More distinct names than members: some name is missing.
            let decided: Option<bool> = if sorted.len() > object.len() {
                Some(false)
            } else if object.len() <= MERGE_RATIO * sorted.len() {
                Some(contains_all_names::<I>(object, sorted))
            } else {
                None
            };
            match decided {
                Some(true) => return true,
                Some(false) if !M::ALL => return false,
                Some(false) | None => {}
            }
        }
        each!(M, names.iter(), |name| object.contains_key(name)
            || fail_packed!(
                M,
                self,
                cx,
                at.location,
                Kw::Required,
                name.len(),
                |text| { Details::quoting(PackedKind::MissingRequired, name, text) }
            ))
    }

    /// [`Keyword::Properties`]. When the table carries the node's `required` list, the walk
    /// checks that too, with the errors and the verdict the two keywords give in turn.
    fn properties<M: Mode, I: Instance>(
        &self,
        table: &PropertyTable,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let required: Option<&Required> = table
            .required()
            .filter(|_| Self::required_in_walk::<M, I>(cx));
        let errors: usize = cx.errors.len();
        let (valid, present): (bool, usize) =
            self.listed_members::<M, _>(table, required, object, at, cx, evaluated);
        let Some(required) = required.filter(|required| present != required.sorted.len()) else {
            return valid;
        };
        if M::ALL {
            self.missing_first::<M, _>(required, object, at, cx, errors);
        }
        false
    }

    /// Records the error of each `required` name `object` lacks ahead of the errors from the
    /// `errors`th on.
    #[cold]
    #[inline(never)]
    pub(super) fn missing_first<M: Mode, I: Instance>(
        &self,
        required: &Required,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        errors: usize,
    ) {
        let members: Vec<ValidationError> = cx.errors.split_off(errors);
        self.required_names::<M, _>(required, object, at, cx);
        cx.errors.extend(members);
    }

    /// In the verdict mode, whether a walk that checks `required` may evaluate the member
    /// `value` against `node`: when that may take longer than a bounded time, only if no
    /// required name is missing, which it then checks once and for all (`required` becomes
    /// `None`). `present` is how many of the names the walk has met. In a recursive union,
    /// evaluating nested members only to find a name missing takes exponential time.
    #[inline]
    fn may_evaluate<M: Mode, I: Instance>(
        &self,
        (required, present): (&mut Option<&Required>, usize),
        (node, value): (NodeId, &I),
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        if M::ALL || required.is_none() || self.takes_bounded_time(node, value) {
            return true;
        }
        required.take().is_none_or(|required| {
            present == required.sorted.len()
                || self.required_names::<M, _>(required, object, at, cx)
        })
    }

    /// Whether deciding `value` against `node` takes a time that only the schema bounds.
    #[inline]
    pub(crate) fn takes_bounded_time<I: Instance>(&self, node: NodeId, value: &I) -> bool {
        self.node(node).bounded
            && match value.view() {
                InstanceRef::String(s) => s.len() <= SHORT,
                InstanceRef::Array(items) => items.len() <= SHORT,
                _ => true,
            }
    }

    /// Evaluates the members of `object` that `table` lists: whether they are valid (the verdict
    /// mode stops at the first that is not), and how many of them the table marks required. In
    /// the verdict mode a name of `required` that is missing may fail the walk early (see
    /// [`CompiledSchema::may_evaluate`]), and a walk that found every one of them counts all.
    #[inline]
    fn listed_members<M: Mode, I: Instance>(
        &self,
        table: &PropertyTable,
        required: Option<&Required>,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> (bool, usize) {
        let via: Via<'_> = Via::Member(Kw::Properties);
        let mut present: usize = 0;
        let mut unchecked: Option<&Required> = required;
        // An object much larger than the list: look each name up in the object, unless
        // annotations need each member's position or a name may repeat (a lookup finds one of
        // its members). Without sorted maps the names' order is not the members', and errors
        // follow the names whenever the object has at least as many members as the list has
        // names.
        let by_name: bool = evaluated.is_none()
            && <I::Object as InstanceObject<I>>::UNIQUE_NAMES
            && self.looks_names_up::<I>(table.len(), object);
        if by_name {
            let valid: bool = each!(
                M,
                table.properties().filter_map(|(name, property)| object
                    .get(name)
                    .map(|value| (name, value, property))),
                |(key, value, Property { node, required })| {
                    present += usize::from(required);
                    if !self.may_evaluate::<M, _>(
                        (&mut unchecked, present),
                        (node, value),
                        object,
                        at,
                        cx,
                    ) {
                        return (false, present);
                    }
                    match self.leaf_verdict::<M, _>(node, value, cx) {
                        Some(true) => true,
                        Some(false) if !M::ALL => false,
                        _ => self.eval::<M, _>(node, value, &at.location.key(key, via), cx, None),
                    }
                }
            );
            return (valid, present);
        }
        if object.len() >= INDEXED_MEMBERS
            && object.len() > MERGE_RATIO * table.len()
            && let Some(marks) = evaluated.as_deref_mut()
            && let Some(result) =
                self.properties_by_position::<M, I>(table, unchecked, object, at, cx, marks)
        {
            return result;
        }
        let valid: bool = each!(
            M,
            object
                .iter()
                .enumerate()
                .filter_map(|(i, (key, value))| table
                    .property(key)
                    .map(|property| (i, key, value, property))),
            |(i, key, value, Property { node, required })| {
                present += usize::from(required);
                if !self.may_evaluate::<M, _>(
                    (&mut unchecked, present),
                    (node, value),
                    object,
                    at,
                    cx,
                ) {
                    return (false, present);
                }
                if let Some(evaluated) = evaluated.as_deref_mut() {
                    evaluated.mark(i);
                }
                match self.leaf_verdict::<M, _>(node, value, cx) {
                    Some(true) => true,
                    Some(false) if !M::ALL => false,
                    _ => self.eval::<M, _>(node, value, &at.location.key(key, via), cx, None),
                }
            }
        );
        (valid, present)
    }

    /// [`CompiledSchema::listed_members`] under annotations on a large object, through
    /// [`CompiledSchema::members_by_name`]; `None` when the caller walks the object instead. Out
    /// of line, so the common walk keeps its code size.
    #[inline(never)]
    fn properties_by_position<M: Mode, I: Instance>(
        &self,
        table: &PropertyTable,
        required: Option<&Required>,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: &mut Evaluated,
    ) -> Option<(bool, usize)> {
        let via: Via<'_> = Via::Member(Kw::Properties);
        let mut present: usize = 0;
        let members: Vec<(usize, &str, &I, Property)> =
            Self::members_by_name::<I>(table, object, cx)?;
        if !M::ALL
            && let Some(required) = required
            && !self.required_names::<M, _>(required, object, at, cx)
        {
            return Some((false, present));
        }
        let valid: bool = each!(M, members, |(
            i,
            key,
            value,
            Property { node, required },
        )| {
            present += usize::from(required);
            evaluated.mark(i);
            match self.leaf_verdict::<M, _>(node, value, cx) {
                Some(true) => true,
                Some(false) if !M::ALL => false,
                _ => self.eval::<M, _>(node, value, &at.location.key(key, via), cx, None),
            }
        });
        Some((valid, present))
    }

    /// The members of `object` that `table` lists, as position, name, value and schema, in the
    /// object's order (the walk's), found by looking the table's names up in the object; `None`
    /// while the object is not indexed yet, or when it cannot be (see [`MemberPositions`]), and
    /// the caller walks the object instead.
    #[inline(never)]
    fn members_by_name<'o, 't, I: Instance>(
        table: &'t PropertyTable,
        object: &'o I::Object,
        cx: &mut Context,
    ) -> Option<Vec<(usize, &'t str, &'o I, Property)>> {
        // Values of zero size share addresses, and objects of zero size can share one.
        if size_of::<I>() == 0 || size_of_val(object) == 0 {
            return None;
        }
        let address: usize = std::ptr::from_ref(object).cast::<()>() as usize;
        let positions: &mut MemberPositions = match &mut cx.positions {
            Some(positions) if positions.object == address && positions.members == object.len() => {
                positions
            }
            slot => slot.insert(Box::new(MemberPositions {
                object: address,
                members: object.len(),
                walks: 0,
                entries: None,
            })),
        };
        if positions.entries.is_none() {
            if positions.walks < WALKS_BEFORE_INDEX {
                positions.walks += 1;
                return None;
            }
            #[cfg(test)]
            MEMBER_INDEXES.with(|count| count.set(count.get() + 1));
            positions.entries = Some(MemberPositions::index::<I>(object).unwrap_or_default());
        }
        let entries: &[(usize, u32)] = positions.entries.as_deref().unwrap_or_default();
        if entries.is_empty() {
            return None;
        }
        let mut members: Vec<(usize, &'t str, &'o I, Property)> = Vec::new();
        for (name, property) in table.properties() {
            if let Some(value) = object.get(name) {
                members.push((
                    MemberPositions::position(entries, value)?,
                    name,
                    value,
                    property,
                ));
            }
        }
        // Sorted maps give the names in the object's order already.
        members.sort_unstable_by_key(|(i, ..)| *i);
        Some(members)
    }

    /// [`Keyword::ClosedProperties`]: `additionalProperties: false`, then `properties`, in one
    /// walk over the members that looks each up once. The result is exactly that of the two
    /// keywords in turn: in collect mode the errors of the unknown members come first; in the
    /// verdict mode, where `additionalProperties` would have failed before `properties` evaluated
    /// any member, what evaluating them left behind (the depth guard's error, recorded union
    /// choices) is undone. An unknown member is only noted, not a reason to stop (DESIGN.md,
    /// *Fast paths*).
    ///
    /// When the table carries the node's `required` list, the walk counts the required members it
    /// meets, and a short count fails as that keyword before both would. In the verdict mode a
    /// missing name fails the object before any member that may take longer than a lone `type` is
    /// evaluated, so checking `required` in the walk never costs an evaluation it would have saved.
    fn closed_properties<M: Mode, I: Instance>(
        &self,
        table: &PropertyTable,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        // More members than names, none repeated: some member is unknown.
        if !M::ALL && <I::Object as InstanceObject<I>>::UNIQUE_NAMES && object.len() > table.len() {
            return false;
        }
        // An unknown member undoes the guard its other members make fire. When every nested
        // closed object does so and the next branch then goes down again, the work doubles per
        // level, so after the first time the unknown member is found first.
        if !M::ALL && cx.guard_undone && object.iter().any(|(key, _)| !table.contains(key)) {
            return false;
        }
        let errors: usize = cx.errors.len();
        let choices: usize = cx
            .choices
            .as_ref()
            .map_or(0, |choices| choices.entries.len());
        let guarded: bool = cx.guard.is_some();
        let via: Via<'_> = Via::Member(Kw::Properties);
        let mut unknown: bool = false;
        let mut present: usize = 0;
        // The `required` list while the walk still has to check it.
        let mut required: Option<&Required> = if Self::required_in_walk::<M, I>(cx) {
            table.required()
        } else {
            None
        };
        let valid: bool = each!(
            M,
            object.iter().enumerate().filter_map(|(i, (key, value))| {
                let property: Option<Property> = table.property(key);
                unknown |= property.is_none();
                property.map(|property| (i, key, value, property))
            }),
            |(
                i,
                key,
                value,
                Property {
                    node,
                    required: listed,
                },
            )| {
                present += usize::from(listed);
                if !self.may_evaluate::<M, _>(
                    (&mut required, present),
                    (node, value),
                    object,
                    at,
                    cx,
                ) {
                    return false;
                }
                if let Some(evaluated) = evaluated.as_deref_mut() {
                    evaluated.mark(i);
                }
                match self.leaf_verdict::<M, _>(node, value, cx) {
                    Some(true) => true,
                    Some(false) if !M::ALL => false,
                    _ => self.eval::<M, _>(node, value, &at.location.key(key, via), cx, None),
                }
            }
        );
        let absent: bool = required.is_some_and(|required| present != required.sorted.len());
        let valid: bool = valid && !unknown && !absent;
        if !valid {
            self.closed_properties_failed::<M, _>(
                table,
                object,
                at,
                cx,
                (unknown, absent, errors, choices, guarded),
            );
        }
        valid
    }

    /// Puts a failed [`CompiledSchema::closed_properties`] walk in the state the two keywords
    /// (three, with `required`) would have left. `start` holds whether the walk met an unknown
    /// member and whether it met too few required ones, then the number of errors and of recorded
    /// choices before the walk, and whether the depth guard had fired.
    #[cold]
    #[inline(never)]
    fn closed_properties_failed<M: Mode, I: Instance>(
        &self,
        table: &PropertyTable,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        start: (bool, bool, usize, usize, bool),
    ) {
        let (unknown, absent, errors, choices, guarded) = start;
        let required: Option<&Required> = table.required().filter(|_| absent);
        let missing = |name: &str| -> bool { !object.contains_key(name) };
        if M::ALL {
            if unknown || absent {
                // The verbose trace keeps every unit where it was made; the error list puts the missing
                // names and the unknown members first, as `required` and `additionalProperties`
                // evaluated before `properties`.
                let properties: Vec<ValidationError> = cx.errors.split_off(errors);
                // They precede the `properties` errors, so the limited mode builds them even
                // when those reached its limit.
                cx.stopped = M::LIMITED && cx.at_limit();
                for name in required
                    .iter()
                    .flat_map(|required| &required.names)
                    .filter(|name| missing(name))
                {
                    self.report::<M>(
                        cx,
                        at.location,
                        Some(Kw::Required),
                        || name.len(),
                        |text| Details::quoting(PackedKind::MissingRequired, name, text),
                    );
                }
                for key in object
                    .iter()
                    .map(|(key, _)| key)
                    .filter(|key| !table.contains(key))
                {
                    self.unknown_member::<M>(at.location, key, cx);
                }
                cx.errors.extend(properties);
                cx.stopped = M::LIMITED && cx.at_limit();
            }
            return;
        }
        // Nothing was left behind.
        if cx.guard.is_some() == guarded
            && cx
                .choices
                .as_ref()
                .map_or(0, |choices| choices.entries.len())
                == choices
        {
            return;
        }
        // The walk stopped at its first failure; an unknown member may lie past it. No required
        // name is missing: the walk checks them before it evaluates a member.
        if unknown
            || object
                .iter()
                .map(|(key, _)| key)
                .any(|key| !table.contains(key))
        {
            if !guarded && cx.guard.take().is_some() {
                cx.guard_undone = true;
            }
            // A remembered verdict records no choice again, so those of a value it was found on
            // stay: each is its union's verdict on that value, whoever asked.
            if !self.remembers
                && let Some(recorded) = cx.choices.as_mut()
            {
                recorded.entries.truncate(choices);
            }
        }
    }

    fn pattern_properties<M: Mode, I: Instance>(
        &self,
        patterns: &[(RegexId, NodeId)],
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        each!(
            M,
            object
                .iter()
                .enumerate()
                .flat_map(
                    |(i, kv)| patterns.iter().filter_map(move |(pattern, node)| {
                        match self.pattern(*pattern).is_match(kv.0) {
                            Some(true) => Some((i, kv, *pattern, node, false)),
                            Some(false) => None,
                            None => Some((i, kv, *pattern, node, true)),
                        }
                    })
                ),
            |(i, (key, value), pattern, node, over_limit)| {
                if over_limit {
                    self.pattern_limit_exceeded(
                        &at.location.key(key, Via::None),
                        Kw::PatternProperties,
                        self.pattern(pattern),
                        key.len(),
                        cx,
                    );
                    return false;
                }
                if let Some(evaluated) = evaluated.as_deref_mut() {
                    evaluated.mark(i);
                }
                let child: Location<'_> = at.location.key(key, Via::Pattern(pattern));
                self.eval::<M, _>(*node, value, &child, cx, None)
            }
        )
    }

    fn additional_properties<M: Mode, I: Instance>(
        &self,
        node: NodeId,
        known: &KnownProperties,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let via: Via<'_> = Via::Keyword(Kw::AdditionalProperties);
        each!(
            M,
            object
                .iter()
                .enumerate()
                .filter_map(|(i, kv)| match self.is_known(known, kv.0) {
                    Ok(true) => None,
                    Ok(false) => Some((i, kv, None)),
                    Err(id) => Some((i, kv, Some(id))),
                }),
            |(i, (key, value), over_limit)| {
                if let Some(id) = over_limit {
                    self.pattern_limit_exceeded(
                        &at.location.key(key, Via::None),
                        Kw::PatternProperties,
                        self.pattern(id),
                        key.len(),
                        cx,
                    );
                    return false;
                }
                if let Some(evaluated) = evaluated.as_deref_mut() {
                    evaluated.mark(i);
                }
                match self.leaf_verdict::<M, _>(node, value, cx) {
                    Some(true) => true,
                    Some(false) if !M::ALL => false,
                    _ => self.eval::<M, _>(node, value, &at.location.key(key, via), cx, None),
                }
            }
        )
    }

    fn property_names<M: Mode, I: Instance>(
        &self,
        node: NodeId,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        // One buffer holds each name in turn, so names are not allocated one by one.
        let mut name: Value = Value::String(String::new());
        each!(M, object.iter().map(|(key, _)| key), |key| {
            if let Value::String(buffer) = &mut name {
                buffer.clear();
                buffer.push_str(key);
            }
            let child: Location<'_> = at.location.key(key, Via::Keyword(Kw::PropertyNames));
            Self::branch::<M>(cx, None, |cx| {
                self.eval::<M::Branch, _>(node, &name, &child, cx, None)
            }) || fail!(
                M,
                self,
                cx,
                &at.location.key(key, Via::None),
                Kw::PropertyNames,
                ValidationErrorKind::InvalidPropertyName {
                    property: key.to_string(),
                }
            )
        })
    }

    fn dependent_schemas<M: Mode, I: Instance>(
        &self,
        dependencies: &[(Box<str>, NodeId)],
        keyword: Kw,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        each!(
            M,
            dependencies
                .iter()
                .filter(|(name, _)| object.contains_key(name)),
            |(name, node)| {
                let branch: Location<'_> = at.location.in_place(Via::Name(keyword, name));
                self.in_place::<M, _>(*node, at.instance, &branch, cx, evaluated.as_deref_mut())
            }
        )
    }

    /// The `requires` of drafts 0 to 2. It is a condition that a member puts on the object and does
    /// not describe the object, so `unevaluated*` counts nothing its schema evaluates. Kept out of
    /// line like [`user_format_check`](Self::user_format_check).
    #[inline(never)]
    fn requires<M: Mode, I: Instance>(
        &self,
        requires: &[Requires],
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let InstanceRef::Object(object) = at.instance.view() else {
            return true;
        };
        each!(M, requires, |entry| {
            let (member, via): (Option<&str>, Via<'_>) = match &entry.member {
                RequiringMember::Named(name) => (
                    object.contains_key(name).then_some(&**name),
                    Via::Name(Kw::Properties, name),
                ),
                RequiringMember::Additional(known) => (
                    object
                        .iter()
                        .map(|(key, _)| key)
                        .find(|key| self.is_known(known, key) == Ok(false)),
                    Via::Keyword(Kw::AdditionalProperties),
                ),
            };
            member.is_none_or(|member| {
                let location: Location<'_> = at.location.in_place(via);
                // Each step on the way is a level, as it is for the member's own value, and so is
                // what a schema takes of the stack before it is entered.
                let levels: usize = entry.path.len()
                    + match entry.asks {
                        Asked::Property(_) => 0,
                        Asked::Schema { .. } => 2,
                    };
                if cx.depth + levels >= DEPTH_LIMIT {
                    self.depth_exceeded(&location, cx);
                    return false;
                }
                cx.depth += levels;
                let valid: bool = self.required_by::<M, _>(
                    (member, &entry.path, &entry.asks),
                    object,
                    At {
                        location: &location,
                        ..at
                    },
                    cx,
                );
                cx.depth -= levels;
                valid
            })
        })
    }

    /// Checks what the `requires` in the schema of `member` asks for, `path` below the
    /// location. Recursive, since each location borrows the one above it.
    fn required_by<M: Mode, I: Instance>(
        &self,
        (member, path, asks): (&str, &[StandsFor], &Asked),
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        if let Some((step, rest)) = path.split_first() {
            let location: Location<'_> = at.location.in_place(match step {
                StandsFor::Ref => Via::Keyword(Kw::Ref),
                StandsFor::Base(index) => Via::Index(Kw::AllOf, *index),
            });
            return self.required_by::<M, _>(
                (member, rest, asks),
                object,
                At {
                    location: &location,
                    ..at
                },
                cx,
            );
        }
        match asks {
            Asked::Property(property) => {
                object.contains_key(property)
                    || fail!(
                        M,
                        self,
                        cx,
                        at.location,
                        Kw::Requires,
                        ValidationErrorKind::MissingDependentProperty {
                            property: property.to_string(),
                            required_by: member.to_string(),
                        }
                    )
            }
            Asked::Schema { node, looping } => {
                let location: Location<'_> = at.location.in_place(Via::Keyword(Kw::Requires));
                let at: At<'_, '_, I> = At {
                    location: &location,
                    ..at
                };
                if *looping == Looping::No && !M::TRACE {
                    self.eval::<M, _>(*node, at.instance, at.location, cx, None)
                } else if M::ALL {
                    self.requires_shown::<M, _>((member, *node, *looping), at, cx)
                } else {
                    self.requires_holds((member, *node, *looping), at, cx)
                }
            }
        }
    }

    /// Checks the schema `node` of a `requires` of `member`, entered at `at`, in a mode that says
    /// more than the verdict: in full the first time on an object, for its errors or its trace, and
    /// for its verdict alone from then on, with one error where a failure would else go without a
    /// reason. So what is said of an object grows with the number of schemas, not with the ways
    /// that lead to them.
    #[inline(never)]
    fn requires_shown<M: Mode, I: Instance>(
        &self,
        (member, node, looping): (&str, NodeId, Looping),
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        if cx.guard.is_some() || M::LIMITED && cx.stopped {
            return false;
        }
        // The verdict first: once it is known, nothing is under way that it could still rest on.
        let valid: bool = self.requires_holds((member, node, looping), at, cx);
        let done: bool = if M::TRACE { cx.trace().full } else { valid };
        if done || cx.guard.is_some() {
            return valid;
        }
        let key: RequiresKey = self.requires_key(node, at.instance, cx);
        let list: u32 = cx.error_list;
        let Some(&shown) = cx.requires().shown.get(&key) else {
            cx.requires().shown.insert(key, list);
            return self.eval::<M, _>(node, at.instance, at.location, cx, None);
        };
        // The list that has the errors needs no other. The trace has one for each location.
        if !valid && (M::TRACE || shown != list) {
            self.report::<M>(
                cx,
                at.location,
                None,
                || 0,
                |_| {
                    Details::from(ValidationErrorKind::UnmetRequires {
                        property: member.to_string(),
                    })
                },
            );
        }
        valid
    }

    /// Whether the object matches the schema `node` of a `requires` of `member`, entered at `at`.
    /// Met again while it is checked on the same object, it does (see [`RequiresChecks`]).
    ///
    /// A verdict is given again at any depth: what it saves takes none of the stack.
    #[inline(never)]
    fn requires_holds<I: Instance>(
        &self,
        (member, node, looping): (&str, NodeId, Looping),
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        if cx.guard.is_some() {
            return false;
        }
        let key: RequiresKey = self.requires_key(node, at.instance, cx);
        let checks: &mut RequiresChecks = cx.requires();
        match checks.found.get(&key) {
            None => {}
            Some(RequiresCheck::Holds) => return true,
            Some(RequiresCheck::Fails) => return false,
            Some(RequiresCheck::Checking) if looping != Looping::Undecided => return true,
            Some(RequiresCheck::Checking) => {
                cx.guard = Some(self.error_at(
                    at.location,
                    None,
                    ValidationErrorKind::UndecidableRequires {
                        property: member.to_string(),
                    },
                ));
                return false;
            }
        }
        let held: usize = checks.held.len();
        checks.found.insert(key.clone(), RequiresCheck::Checking);
        let valid: bool = self.eval::<Verdict, _>(node, at.instance, at.location, cx, None);
        let verdict: Option<bool> = cx.guard.is_none().then_some(valid);
        cx.requires().finish(key, verdict, held);
        valid
    }

    fn requires_key<I: Instance>(&self, node: NodeId, instance: &I, cx: &Context) -> RequiresKey {
        let mut scope: Vec<Scope> = Vec::new();
        self.anchor_scope(&cx.dynamic_scope, &mut scope);
        RequiresKey {
            object: std::ptr::from_ref(instance).addr(),
            node,
            scope,
        }
    }

    fn unevaluated_properties<M: Mode, I: Instance>(
        &self,
        node: NodeId,
        object: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let reject: bool = self.is_false(node);
        let seen: Option<&Evaluated> = evaluated.as_deref();
        let valid: bool = each!(
            M,
            object
                .iter()
                .enumerate()
                .filter(|(i, _)| !seen.is_some_and(|e| e.contains(*i))),
            |(_, (key, value))| {
                if reject {
                    fail_packed!(
                        M,
                        self,
                        cx,
                        &at.location.key(key, Via::None),
                        Kw::UnevaluatedProperties,
                        key.len(),
                        |text| { Details::quoting(PackedKind::UnevaluatedProperty, key, text) }
                    )
                } else {
                    let child: Location<'_> = at
                        .location
                        .key(key, Via::Keyword(Kw::UnevaluatedProperties));
                    self.eval::<M, _>(node, value, &child, cx, None)
                }
            }
        );
        if let Some(evaluated) = evaluated {
            evaluated.mark_all();
        }
        valid
    }

    /// `prefixItems` / `items` (and their spellings in earlier drafts, `keywords` gives the
    /// prefix's and the rest's).
    #[expect(
        clippy::too_many_arguments,
        reason = "the tuple, its spellings, and the shared evaluation state"
    )]
    fn items<M: Mode, I: Instance>(
        &self,
        prefix: &[NodeId],
        rest: Option<NodeId>,
        keywords: (Kw, Kw),
        items: &[I],
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let (prefix_keyword, rest_keyword) = keywords;
        // Items past the prefix that a leaf checks are decided together, the leaf's keywords
        // each taken once; the general path below runs only when they fail in collect mode, to
        // build the errors, and for the prefix.
        let valid: bool = if let ([], Some(rest)) = (prefix, rest)
            && let Some(valid) = self.leaf_verdict_all::<M, _>(rest, items, cx)
            && (valid || !M::ALL)
        {
            valid
        } else {
            each!(
                M,
                items
                    .iter()
                    .enumerate()
                    .map_while(|(i, item)| match prefix.get(i) {
                        Some(node) => Some((i, item, *node, Via::Member(prefix_keyword))),
                        None => rest.map(|node| (i, item, node, Via::Keyword(rest_keyword))),
                    }),
                |(i, item, node, via)| match self.leaf_verdict::<M, _>(node, item, cx) {
                    Some(true) => true,
                    Some(false) if !M::ALL => false,
                    _ => self.eval::<M, _>(node, item, &at.location.index(i, via), cx, None),
                }
            )
        };
        if let Some(evaluated) = evaluated {
            if rest.is_some() {
                evaluated.mark_all();
            } else {
                for i in 0..prefix.len().min(items.len()) {
                    evaluated.mark(i);
                }
            }
        }
        valid
    }

    fn contains<M: Mode, I: Instance>(
        &self,
        contains: &Contains,
        items: &[I],
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let Contains {
            node,
            min,
            max,
            annotates,
            min_keyword,
        } = contains;
        let annotating: bool = *annotates && evaluated.is_some();
        let mut match_count: u64 = 0;
        for (i, item) in items.iter().enumerate() {
            let child: Location<'_> = at.location.index(i, Via::Keyword(Kw::Contains));
            if Self::branch::<M>(cx, None, |cx| {
                self.eval::<M::Branch, _>(*node, item, &child, cx, None)
            }) {
                match_count += 1;
                if annotating && let Some(evaluated) = evaluated.as_deref_mut() {
                    evaluated.mark(i);
                }
                if !annotating && !M::TRACE && max.is_none() && match_count >= *min {
                    break;
                }
            }
        }
        if match_count < *min {
            return fail!(
                M,
                self,
                cx,
                at.location,
                *min_keyword,
                ValidationErrorKind::TooFewContains {
                    min_contains: *min,
                    match_count,
                }
            );
        }
        match max {
            Some(max) if match_count > *max => fail!(
                M,
                self,
                cx,
                at.location,
                Kw::MaxContains,
                ValidationErrorKind::TooManyContains {
                    max_contains: *max,
                    match_count,
                }
            ),
            _ => true,
        }
    }

    fn unevaluated_items<M: Mode, I: Instance>(
        &self,
        node: NodeId,
        items: &[I],
        at: At<'_, '_, I>,
        cx: &mut Context,
        evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let seen: Option<&Evaluated> = evaluated.as_deref();
        let via: Via<'_> = Via::Keyword(Kw::UnevaluatedItems);
        let valid: bool = each!(
            M,
            items
                .iter()
                .enumerate()
                .filter(|(i, _)| !seen.is_some_and(|e| e.contains(*i))),
            |(i, item)| self.eval::<M, _>(node, item, &at.location.index(i, via), cx, None)
        );
        if let Some(evaluated) = evaluated {
            evaluated.mark_all();
        }
        valid
    }

    fn all_of<M: Mode, I: Instance>(
        &self,
        nodes: &[NodeId],
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        each!(M, nodes.iter().enumerate(), |(i, node)| {
            let branch: Location<'_> = at.location.in_place(Via::Index(Kw::AllOf, index_u32(i)));
            self.in_place::<M, _>(*node, at.instance, &branch, cx, evaluated.as_deref_mut())
        })
    }

    /// Records that `union` chose `branch` for `instance`, when choices are recorded (see
    /// [`UnionChoices::finish`] for a union evaluated at the same value more than once).
    /// Only objects and arrays: a generated union reads a recorded choice for no other value
    /// (see `ValueRef`).
    #[inline]
    pub(super) fn record_choice<I: Instance>(
        &self,
        union: &Union,
        instance: &I,
        branch: usize,
        cx: &mut Context,
    ) {
        if cx.choices.is_some()
            && matches!(
                instance.view(),
                InstanceRef::Object(_) | InstanceRef::Array(_)
            )
        {
            self.push_choice(choice_key(instance, union), index_u32(branch), cx);
        }
    }

    /// Adds a choice to those being recorded. Out of line, so that an evaluation that records none
    /// runs smaller code.
    #[inline(never)]
    fn push_choice(&self, key: (usize, usize), branch: u32, cx: &mut Context) {
        let scope: u32 = if self.uses_dynamic_scope {
            self.choice_scope(cx)
        } else {
            0
        };
        if let Some(choices) = cx.choices.as_mut() {
            choices.entries.push((key, UnionChoice { branch, scope }));
        }
    }

    /// The number of the dynamic scope in force in the choices being recorded.
    #[cold]
    #[inline(never)]
    fn choice_scope(&self, cx: &mut Context) -> u32 {
        let Some(choices) = cx.choices.as_mut() else {
            return 0;
        };
        let scopes: &mut ChoiceScopes = choices.scopes.get_or_insert_default();
        self.anchor_scope(&cx.dynamic_scope, &mut scopes.current);
        if let Some(number) = scopes.numbers.get(scopes.current.as_slice()) {
            return *number;
        }
        let number: u32 = index_u32(scopes.numbers.len());
        scopes
            .numbers
            .insert(scopes.current.as_slice().into(), number);
        number
    }

    /// The one branch of `union` that `instance` can pass, when its discriminator decides it.
    fn pick<I: Instance>(union: &Union, instance: &I) -> Pick {
        union
            .discriminator
            .as_ref()
            .map_or(Pick::Undecided, |discriminator| {
                discriminator.pick(instance)
            })
    }

    fn any_of<M: Mode, I: Instance>(
        &self,
        union: &Union,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let nodes: &[NodeId] = &union.nodes;
        if Self::union_failed::<M, _>(union, at.instance, cx) {
            self.no_match::<M, _>(Kw::AnyOf, nodes, at, cx, Vec::new());
            return false;
        }
        // Every other branch fails, so the one the discriminator picks decides. A failure is
        // evaluated again in full below when its errors are collected. The trace evaluates
        // every branch once, below.
        let pick: Pick = Self::pick(union, at.instance);
        if pick != Pick::Undecided && !M::TRACE {
            if let Pick::Branch(i) = pick {
                let branch: Location<'_> =
                    at.location.in_place(Via::Index(Kw::AnyOf, index_u32(i)));
                if self.in_place::<M::Branch, _>(
                    nodes[i],
                    at.instance,
                    &branch,
                    cx,
                    evaluated.as_deref_mut(),
                ) {
                    self.record_choice(union, at.instance, i, cx);
                    return true;
                }
            }
            if !M::ALL {
                return false;
            }
        }
        if evaluated.is_none() && !M::TRACE {
            let (passed, first): (usize, usize) =
                self.passing_branches::<M::Branch, _>(Kw::AnyOf, nodes, at, cx, 1);
            if passed != 0 {
                self.record_choice(union, at.instance, first, cx);
            } else if M::ALL {
                self.no_match::<M, _>(Kw::AnyOf, nodes, at, cx, Vec::new());
            }
            return passed != 0;
        }
        let mut matched: bool = false;
        let room: usize = cx.room;
        let mut causes: Vec<ValidationError> = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let branch: Location<'_> = at.location.in_place(Via::Index(Kw::AnyOf, index_u32(i)));
            // Once a branch matched, the causes go unused.
            let wanted: Option<&mut Vec<ValidationError>> = (!matched).then_some(&mut causes);
            if Self::branch::<M>(cx, wanted, |cx| {
                self.in_place::<M::Branch, _>(
                    *node,
                    at.instance,
                    &branch,
                    cx,
                    evaluated.as_deref_mut(),
                )
            }) {
                if !matched {
                    self.record_choice(union, at.instance, i, cx);
                }
                matched = true;
                // Every passing branch annotates, so keep going only when annotations are
                // collected (and the trace records every branch).
                if evaluated.is_none() && !M::TRACE {
                    break;
                }
            }
        }
        if matched {
            Self::drop_causes::<M>(cx, room);
        } else if M::ALL {
            self.no_match::<M, _>(Kw::AnyOf, nodes, at, cx, causes);
        }
        matched
    }

    fn one_of<M: Mode, I: Instance>(
        &self,
        union: &Union,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let nodes: &[NodeId] = &union.nodes;
        if Self::union_failed::<M, _>(union, at.instance, cx) {
            return self.one_of_failed::<M, _>(nodes, at, cx, 0, Vec::new());
        }
        // As in `any_of`: only the discriminated branch can pass, so it is the one match.
        let pick: Pick = Self::pick(union, at.instance);
        if pick != Pick::Undecided && !M::TRACE {
            if let Pick::Branch(i) = pick {
                let mut sub: Evaluated = Evaluated::default();
                let wants: Option<&mut Evaluated> = evaluated.is_some().then_some(&mut sub);
                let branch: Location<'_> =
                    at.location.in_place(Via::Index(Kw::OneOf, index_u32(i)));
                if self.eval::<M::Branch, _>(nodes[i], at.instance, &branch, cx, wants) {
                    if let Some(parent) = evaluated.as_deref_mut() {
                        parent.merge(&sub);
                    }
                    self.record_choice(union, at.instance, i, cx);
                    return true;
                }
            }
            if !M::ALL {
                return false;
            }
        }
        if evaluated.is_none() && !M::TRACE {
            let most: usize = if M::ALL { usize::MAX } else { 2 };
            let (passed, first): (usize, usize) =
                self.passing_branches::<M::Branch, _>(Kw::OneOf, nodes, at, cx, most);
            if passed == 1 {
                self.record_choice(union, at.instance, first, cx);
                return true;
            }
            return self.one_of_failed::<M, _>(nodes, at, cx, passed, Vec::new());
        }
        let mut match_count: usize = 0;
        let room: usize = cx.room;
        let mut first: Option<(usize, Evaluated)> = None;
        let mut causes: Vec<ValidationError> = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let mut sub: Evaluated = Evaluated::default();
            let wants: Option<&mut Evaluated> = evaluated.is_some().then_some(&mut sub);
            let branch: Location<'_> = at.location.in_place(Via::Index(Kw::OneOf, index_u32(i)));
            // Once a branch matched, the causes go unused.
            let wanted: Option<&mut Vec<ValidationError>> =
                (match_count == 0).then_some(&mut causes);
            if Self::branch::<M>(cx, wanted, |cx| {
                self.eval::<M::Branch, _>(*node, at.instance, &branch, cx, wants)
            }) {
                match_count += 1;
                if first.is_none() {
                    first = Some((i, sub));
                }
                // A second match decides the verdict; the error counts every match.
                if match_count > 1 && !M::ALL {
                    break;
                }
            }
        }
        if match_count != 0 {
            Self::drop_causes::<M>(cx, room);
        }
        match match_count {
            1 => {
                if let Some((i, sub)) = first {
                    if let Some(parent) = evaluated {
                        parent.merge(&sub);
                    }
                    self.record_choice(union, at.instance, i, cx);
                }
                true
            }
            _ => self.one_of_failed::<M, _>(nodes, at, cx, match_count, causes),
        }
    }

    /// Fails a `oneOf` of which `match_count` branches passed: none, with `causes` (see
    /// [`CompiledSchema::no_match`]), or several.
    #[inline]
    fn one_of_failed<M: Mode, I: Instance>(
        &self,
        nodes: &[NodeId],
        at: At<'_, '_, I>,
        cx: &mut Context,
        match_count: usize,
        causes: Vec<ValidationError>,
    ) -> bool {
        if match_count == 0 {
            if M::ALL {
                self.no_match::<M, _>(Kw::OneOf, nodes, at, cx, causes);
            }
            return false;
        }
        fail!(
            M,
            self,
            cx,
            at.location,
            Kw::OneOf,
            ValidationErrorKind::MultipleSubschemasMatched {
                subschema_count: nodes.len(),
                match_count,
            }
        )
    }

    /// Evaluates a branch whose outcome alone counts (`run` evaluates it in `M::Branch`). The
    /// collect mode runs such branches in the verdict mode, so their errors never reach the
    /// error list. The trace runs them in full, so it sets the list aside meanwhile and moves the
    /// branch's errors into `causes` (dropped when `None`), which an `anyOf` / `oneOf` none of
    /// whose branches passed reports. The branch is its own error scope (see
    /// [`TraceRecord::failed`]), and outside the verbose trace errors that would be dropped are
    /// not built (see [`TraceRecord::discard`]).
    #[inline]
    fn branch<M: Mode>(
        cx: &mut Context,
        causes: Option<&mut Vec<ValidationError>>,
        run: impl FnOnce(&mut Context) -> bool,
    ) -> bool {
        if !M::TRACE {
            return run(cx);
        }
        let outer: Vec<ValidationError> = std::mem::take(&mut cx.errors);
        let trace: &mut TraceRecord = cx.trace();
        let failed: bool = std::mem::replace(&mut trace.failed, false);
        let discard: bool = trace.discard;
        trace.discard |= causes.is_none();
        let passed: bool = run(cx);
        let trace: &mut TraceRecord = cx.trace();
        trace.failed = failed;
        trace.discard = discard;
        let mut branch: Vec<ValidationError> = std::mem::replace(&mut cx.errors, outer);
        if let Some(causes) = causes {
            causes.append(&mut branch);
        }
        passed
    }

    /// Gives back the room taken by the causes of an `anyOf` / `oneOf` a branch of which passed,
    /// `room` being what was left before them. The verbose trace keeps those errors.
    #[inline]
    fn drop_causes<M: Mode>(cx: &mut Context, room: usize) {
        if M::TRACE && !cx.trace().verbose {
            let dropped: usize = room - cx.room;
            cx.room = room;
            cx.trace().drop_errors(dropped);
        }
    }

    /// Records [`ValidationErrorKind::NoSubschemaMatched`] for an `anyOf` / `oneOf` none of
    /// whose branches passed, with its causes: every error of every branch, in branch order.
    /// The collect mode evaluates the branches again for them, only to explain the failure.
    /// The trace already evaluated them in full: `traced` holds their errors (see
    /// [`CompiledSchema::branch`]), and is empty in the verbose trace, which holds every
    /// branch's errors under the branch.
    #[cold]
    #[inline(never)]
    fn no_match<M: Mode, I: Instance>(
        &self,
        keyword: Kw,
        nodes: &[NodeId],
        at: At<'_, '_, I>,
        cx: &mut Context,
        traced: Vec<ValidationError>,
    ) {
        if M::TRACE {
            self.report::<M>(
                cx,
                at.location,
                Some(keyword),
                || 0,
                |_| {
                    Details::from(ValidationErrorKind::NoSubschemaMatched {
                        subschema_count: nodes.len(),
                        causes: traced,
                    })
                },
            );
            return;
        }
        // Counted before its causes, so that it always has room to hold those that fit.
        if !self.takes_error::<M>(cx) {
            return;
        }
        let outer: Vec<ValidationError> = std::mem::take(&mut cx.errors);
        cx.cause_lists = cx.cause_lists.wrapping_add(1);
        let outer_list: u32 = std::mem::replace(&mut cx.error_list, cx.cause_lists);
        for (i, node) in nodes.iter().enumerate() {
            let branch: Location<'_> = at.location.in_place(Via::Index(keyword, index_u32(i)));
            self.eval::<Collect, _>(*node, at.instance, &branch, cx, None);
        }
        cx.error_list = outer_list;
        let causes: Vec<ValidationError> = std::mem::replace(&mut cx.errors, outer);
        let error: ValidationError = self.error_at(
            at.location,
            Some(keyword),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: nodes.len(),
                causes,
            },
        );
        cx.record::<M>(error);
    }

    fn not<M: Mode, I: Instance>(&self, node: NodeId, at: At<'_, '_, I>, cx: &mut Context) -> bool {
        let branch: Location<'_> = at.location.in_place(Via::Keyword(Kw::Not));
        let matched: bool = Self::branch::<M>(cx, None, |cx| {
            self.eval::<M::Branch, _>(node, at.instance, &branch, cx, None)
        });
        // A branch cut short by the depth guard did not fail: it must not make `not` pass.
        if cx.guard.is_some() {
            return false;
        }
        !matched
            || fail!(
                M,
                self,
                cx,
                at.location,
                Kw::Not,
                ValidationErrorKind::NotSchemaMatched
            )
    }

    fn if_then_else<M: Mode, I: Instance>(
        &self,
        condition: NodeId,
        then: Option<NodeId>,
        otherwise: Option<NodeId>,
        at: At<'_, '_, I>,
        cx: &mut Context,
        mut evaluated: Option<&mut Evaluated>,
    ) -> bool {
        let branch: Location<'_> = at.location.in_place(Via::Keyword(Kw::If));
        let passed: bool = Self::branch::<M>(cx, None, |cx| {
            self.in_place::<M::Branch, _>(
                condition,
                at.instance,
                &branch,
                cx,
                evaluated.as_deref_mut(),
            )
        });
        let (node, keyword): (Option<NodeId>, Kw) = if passed {
            (then, Kw::Then)
        } else {
            (otherwise, Kw::Else)
        };
        match node {
            Some(node) => {
                let branch: Location<'_> = at.location.in_place(Via::Keyword(keyword));
                self.in_place::<M, _>(node, at.instance, &branch, cx, evaluated)
            }
            None => true,
        }
    }
}

/// How many members or items `instance` holds.
#[inline]
pub(super) fn size<I: Instance>(instance: &I) -> u64 {
    match instance.view() {
        InstanceRef::Array(items) => items.len() as u64,
        InstanceRef::Object(object) => object.len() as u64,
        _ => 0,
    }
}

/// A position in a keyword's array of subschemas, for its keyword location.
fn index_u32(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}
