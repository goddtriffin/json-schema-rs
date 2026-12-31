//! The plan: the verdict of each node, compiled into one operation per JSON kind.
//!
//! What the schema and the kind of a value decide is settled when the schema is compiled:
//! references and `allOf` are spliced in, union branches that reject the kind are dropped, and
//! the keywords on an object become one table, checked in one walk over the members.
//!
//! It is used in two ways, both from the evaluator ([`eval`](super::eval)), which stays the only
//! code that builds errors:
//! - **For a verdict** ([`Plan::verdict`]), where nothing but the outcome counts: `is_valid`, and
//!   the branches of `anyOf`, `oneOf`, `not`, `if` and the like. A keyword without an operation of
//!   its own runs as [`Op::Keyword`], the evaluator's code for it, which asks the plan in turn.
//! - **For the members of an object with all their errors** ([`Plan::members`]): one walk decides
//!   the plain values, goes on into objects and arrays, and calls the evaluator for each value that
//!   fails and for whatever has no table. No value is walked by the plan first and then again.
//!
//! For generated types it also records which branch each union chose ([`Plan::chooses`]).
//!
//! The evaluator alone decides, without a plan:
//! - a node from which a dynamic reference can be reached, as its target depends on the way there,
//!   or a pattern that may exceed the memory limit, whose error names its location;
//! - a node with `unevaluatedProperties` or `unevaluatedItems`, which need annotations. Its
//!   members and items have their plans ([`Op::Node`]);
//! - any value that may reach the depth limit, whose error names its location too (see
//!   [`Plan::fits`]);
//! - a schema with a loop that stays at one value, and an instance whose names may repeat.

use super::compiled::{
    CompiledSchema, Discriminator, EnumId, FormatCheck, Keyword, Kw, Node, NodeId, Pick,
    PropertiesId, RegexId, Union,
};
use super::error::ValidationError;
use super::eval::{At, Collect, Context, Location, SHORT, Verdict, Via, first_duplicate, size};
#[cfg(test)]
use super::eval::{LOOKS, NODES};
use super::format::Format;
use super::instance::{Instance, InstanceObject, InstanceRef};
use super::name_index::{Names, PropertyTable};
use super::recursion::{self, Shape, Targets};
use crate::json_schema::{IntegerSemantics, JsonType};
use crate::number;
use serde_json::Value;

/// How many kinds of JSON value there are: null, boolean, number, string, array, object.
const KINDS: usize = 6;
const NUMBER: usize = 2;
const STRING: usize = 3;
const ARRAY: usize = 4;
const OBJECT: usize = 5;
/// [`Check::kind`]: only [`Check::others`] decides.
const NO_KIND: u8 = 7;
/// [`Check::kind`]: the operation of each kind is in [`Plan::splits`].
const SPLIT: u8 = 8;
/// [`Check::kind`]: the evaluator decides.
const UNPLANNED: u8 = 9;
/// A position in a list of [`Plan`]: there is nothing.
const NONE: u32 = u32::MAX;
/// The upper bound of a length: there is none. A greater one is left to the evaluator.
const UNBOUNDED: u32 = u32::MAX;

/// The most strings a union copies from one branch, and the most bytes they may have in all. A
/// branch can be a reference to strings that other unions copy too, so without both limits the
/// memory would grow with the number of unions times the length of what they share.
const MOST_COPIED: usize = 64;
const MOST_COPIED_BYTES: usize = 1024;

/// How many values the look at an instance's nesting reads before it asks whether the evaluator
/// refuses the instance at once. A smaller instance is read sooner than that is answered.
const QUICK_LOOK: usize = 256;

/// How many members of an object can wait until its required names are found (see
/// [`Plan::has_required`]).
const MOST_LATE: usize = 4;

/// With how many operations of an `allOf` each further one is compared, to drop a repeated one:
/// comparing with all of them would take quadratic time.
const MOST_COMPARED: usize = 32;

/// How often an object's listed names may be matched against its patterns. With more, the
/// evaluator decides the node: the time would grow with names times patterns.
const MOST_MATCHED: usize = 1024;

/// What decides a value whose kind is known. The numbers are positions in the lists of [`Plan`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Any,
    Never,
    Integer(IntegerSemantics),
    Range(u32),
    Text(u32),
    /// The strings of an `enum`.
    Enum(EnumId),
    /// The string of the `const` at a position of a node.
    Const(NodeId, u16),
    /// The strings that the branches of a union amount to.
    Words(u32),
    /// The leaf keywords of a node.
    Leaf(NodeId),
    /// The keyword at a position of a node, by the evaluator.
    Keyword(NodeId, u16),
    /// A whole node, by the evaluator.
    Node(NodeId),
    Array(u32),
    Object(u32),
    All(u32),
    AnyOf(u32),
    OneOf(u32),
    Not(u32),
    /// A list of three: `if`, `then` and `else`.
    If(u32),
    Tagged(u32),
    /// A union at a position in [`Plan::tagged`], whose choice of a branch is recorded (see
    /// [`Plan::chooses`]).
    Choose(u32),
}

/// The operation for each kind of value.
type Kinds = [Op; KINDS];

/// A node as its parent sees it: for most, one kind has an operation and the others pass or fail
/// outright, so the parent decides them without a call.
#[derive(Debug, Clone, Copy)]
struct Check {
    op: Op,
    kind: u8,
    /// The other kinds that pass, a bit each.
    others: u8,
    /// What else an [`Object`] knows of a member with this check: here, so that it takes no more
    /// memory.
    marks: u8,
}

/// [`Check::marks`]: the member is required.
const REQUIRED: u8 = 1;
/// [`Check::marks`]: the check takes a time that only the schema bounds, on a short value.
const BOUNDED: u8 = 1 << 1;
/// [`Check::marks`]: the member's nodes lead to a cyclic one (see [`Plan::fits`]).
const DEEP: u8 = 1 << 2;
/// [`Check::marks`]: `properties` lists the member.
const LISTED: u8 = 1 << 3;
/// [`Check::marks`]: the check is that of [`Member::node`].
const LINKED: u8 = 1 << 4;

impl Check {
    #[inline]
    fn has(&self, mark: u8) -> bool {
        self.marks & mark != 0
    }
}

const ANY: Check = Check {
    op: Op::Any,
    kind: NO_KIND,
    others: 0x3F,
    marks: 0,
};
const NEVER: Check = Check {
    op: Op::Never,
    kind: NO_KIND,
    others: 0,
    marks: 0,
};

/// The string keywords of a node.
#[derive(Debug)]
struct Text {
    min: u32,
    /// Or [`UNBOUNDED`].
    max: u32,
    pattern: Option<RegexId>,
    format: Option<Format>,
}

impl Text {
    /// The text of a node without any of them.
    const fn none() -> Text {
        Text {
            min: 0,
            max: UNBOUNDED,
            pattern: None,
            format: None,
        }
    }
}

/// `type: integer` between bounds.
#[derive(Debug)]
struct Range {
    low: i64,
    high: i64,
    semantics: IntegerSemantics,
    /// Whose leaf keywords decide a number that is no `i64`.
    node: NodeId,
}

/// The keywords of a node on an array.
#[derive(Debug)]
struct Array {
    node: NodeId,
    min: u32,
    /// Or [`UNBOUNDED`].
    max: u32,
    items: Option<Check>,
    /// The node of `items`, if any.
    item: NodeId,
    /// The list of the keywords left to the evaluator, or [`NONE`].
    more: u32,
    unique: bool,
    /// Whether verdicts are remembered here, if the schema does that (see [`recursion`]).
    remembers: bool,
    /// Whether the evaluator has nothing to do for an array of an allowed length but to evaluate
    /// the items against [`Array::item`].
    plain: bool,
}

/// A member that an [`Object`] lists.
#[derive(Debug)]
struct Member {
    check: Check,
    /// The one node that applies to it, if [`LINKED`].
    node: NodeId,
}

/// Where a node may apply one that leads to a cyclic one (see [`Plan::fits`]).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Deep {
    Nowhere,
    /// To members the table does not list.
    Unlisted,
    /// By a keyword that is not about single members.
    Beside,
}

/// The keywords of a node on an object.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts, each found by another keyword"
)]
struct Object {
    node: NodeId,
    /// Where the names it lists are, sorted, those of `properties` and `required`: the position of
    /// the `properties` list, when that has them all, or else, past the last of those, the one in
    /// [`Plan::names`].
    names: u32,
    /// Where its members start in [`Plan::members`], in the order of the names.
    members: u32,
    /// How many names are required.
    required: u32,
    min: u32,
    /// Or [`UNBOUNDED`].
    max: u32,
    /// For a member that neither the table nor a pattern lists.
    extra: Check,
    /// The node of `extra`, if [`LINKED`].
    extra_node: NodeId,
    /// Its [`Rare`] keywords, or [`NONE`].
    rare: u32,
    /// How many names `properties` has.
    properties: u32,
    /// Where the keywords on members start and end among those of the node.
    keywords: (u16, u16),
    /// Whether [`Plan::members`] can evaluate the members with their errors.
    collects: bool,
    /// Whether the node's first keyword is a `type` that objects have.
    typed: bool,
    /// Whether the walk over `properties` checks `required` (see [`PropertyTable::required`]).
    in_walk: bool,
    closed: bool,
    /// Which values besides the listed members may be deep.
    deep: Deep,
    /// Whether an unlisted member passes whatever it is.
    open: bool,
    /// Whether verdicts are remembered here, if the schema does that (see [`recursion`]).
    remembers: bool,
}

/// The keywords that few nodes on an object have.
#[derive(Debug)]
struct Rare {
    patterns: Box<[(RegexId, Member)]>,
    /// For each name, from `propertyNames`, unless it rejects none.
    name: Option<Op>,
    /// Those left to the evaluator.
    more: Vec<Op>,
}

/// The table of a node whose members the plan evaluates for the collect mode.
#[derive(Clone, Copy)]
pub(super) struct Members<'a> {
    object: &'a Object,
}

impl<'a> Members<'a> {
    #[inline]
    fn of(object: &'a Object) -> Option<Self> {
        object.collects.then_some(Members { object })
    }
}

/// The members of an object whose checks wait for its required names.
struct Late<'a, I> {
    members: [Option<(&'a Check, &'a I)>; MOST_LATE],
    count: usize,
    /// Whether every required name is known to be there, so that none waits any more.
    found: bool,
}

impl<'a, I> Late<'a, I> {
    #[inline]
    fn new() -> Self {
        Late {
            members: [None; MOST_LATE],
            count: 0,
            found: false,
        }
    }

    /// Whether the member waits.
    #[inline]
    fn hold(&mut self, check: &'a Check, value: &'a I) -> bool {
        if self.found {
            return false;
        }
        let Some(slot) = self.members.get_mut(self.count) else {
            return false;
        };
        *slot = Some((check, value));
        self.count += 1;
        true
    }
}

/// The keywords about members by their names, in the order of their errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Rank {
    Unknown,
    Properties,
    Patterns,
    Additional,
}

/// The place of a failed member's errors among those of its object: that of the keyword, then
/// that of the member under it.
pub(super) type Place = (Rank, usize);

/// A failed member of an object: its place, and where its errors end.
pub(super) type Failure = (Place, usize);

/// Notes that the last member evaluated failed: in `first` if none has yet, so that one failure, the
/// most common number, takes no list.
#[cold]
#[inline(never)]
fn note(first: &mut Option<Failure>, place: Place, cx: &mut Context) {
    let failure: Failure = (place, cx.errors.len());
    match first {
        None => *first = Some(failure),
        Some(_) => cx.failures.push(failure),
    }
}

/// Puts the errors from the `start`th on, those of `first` and the failures from the `noted`th on,
/// in the order of their places, and forgets the failures.
#[cold]
#[inline(never)]
fn settle(first: Failure, noted: usize, start: usize, cx: &mut Context) {
    let failures = || std::iter::once(&first).chain(&cx.failures[noted..]);
    if !failures().is_sorted_by(|a, b| a.0 <= b.0) {
        let mut rest: std::vec::IntoIter<ValidationError> = cx.errors.split_off(start).into_iter();
        let mut from: usize = start;
        let mut parts: Vec<(Place, Vec<ValidationError>)> = Vec::new();
        for (place, end) in failures() {
            parts.push((*place, rest.by_ref().take(end - from).collect()));
            from = *end;
        }
        parts.sort_by_key(|(place, _)| *place);
        cx.errors
            .extend(parts.into_iter().flat_map(|(_, errors)| errors));
    }
    cx.failures.truncate(noted);
}

/// A union (the keyword at a position of a node) whose discriminator picks the branch, or whose
/// choice is recorded.
#[derive(Debug)]
struct Tagged {
    node: NodeId,
    keyword: u16,
    /// The list of the operations of its branches.
    branches: u32,
    /// For [`Op::Tagged`], when the discriminator picks none.
    undecided: Op,
}

/// The plan of a [`CompiledSchema`].
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// Whether a union on an array or an object records which branch it chose, when that is asked
    /// for: only generated types ask, and a schema for them alone keeps what it takes. Not when a
    /// dynamic scope is kept, as the scope is part of the choice.
    pub(super) chooses: bool,
    /// By node.
    checks: Vec<Check>,
    splits: Vec<Kinds>,
    /// Where each list of operations starts and ends in `ops`.
    lists: Vec<(u32, u32)>,
    ops: Vec<Op>,
    texts: Vec<Text>,
    names: Vec<Names>,
    ranges: Vec<Range>,
    arrays: Vec<Array>,
    objects: Vec<Object>,
    members: Vec<Member>,
    rare: Vec<Rare>,
    tagged: Vec<Tagged>,
    /// Whether the collect mode may go from node to node here: not when a dynamic scope is kept,
    /// which [`CompiledSchema::eval`] does.
    direct: bool,
    /// [`Shape::segment`].
    segment: usize,
    /// Whether the schema has a cycle, so that the depth grows with the instance's.
    recursive: bool,
}

struct Builder<'a> {
    schema: &'a CompiledSchema,
    plan: Plan,
    kinds: Vec<Option<Kinds>>,
    cyclic: Vec<bool>,
    /// The nodes that may lead to a cyclic one, if there is any.
    deep: Vec<bool>,
    /// What [`recursion::static_targets`] gives, if there is a node in `deep`.
    targets: Targets,
    /// The members that several nodes apply to, by their positions in [`Plan::members`].
    shared: Vec<(usize, Vec<NodeId>)>,
    /// The position in [`Plan::rare`], the node and the keyword of each `propertyNames`.
    named: Vec<(u32, NodeId, Op)>,
    /// The position of no names in [`Plan::names`], once an object has none.
    nameless: Option<u32>,
}

/// Operations that must all pass, without repetition.
struct Every {
    /// [`Op::Any`] while there is none, and [`Op::Never`] once one never passes.
    first: Op,
    more: Vec<Op>,
}

impl Every {
    const fn new() -> Every {
        Every {
            first: Op::Any,
            more: Vec::new(),
        }
    }

    fn add(&mut self, op: Op) {
        if let Some(op) = joined(&mut self.first, op)
            && !self
                .more
                .iter()
                .take(MOST_COMPARED)
                .any(|other| *other == op)
        {
            self.more.push(op);
        }
    }
}

/// Makes `first` pass only when `op` does too, where one operation says so; gives `op` back
/// where it takes both.
#[inline]
fn joined(first: &mut Op, op: Op) -> Option<Op> {
    match (&*first, op) {
        (Op::Never, _) | (_, Op::Any) => None,
        (Op::Any, _) | (_, Op::Never) => {
            *first = op;
            None
        }
        (first, op) => (*first != op).then_some(op),
    }
}

/// Where in a [`Draft`] an operation belongs: those of the node's own keywords come before those
/// of the nodes it applies in place.
const OWN: usize = 0;
const APPLIED: usize = 1;

/// What the keywords of a node ask of each kind of value, while they are read.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts, each found by another keyword"
)]
struct Draft<'a> {
    /// The first operation for each kind of value, of [`OWN`] and of [`APPLIED`]: for most nodes
    /// the only one.
    first: [Kinds; 2],
    /// Every other one, by its place and kind.
    others: Vec<(usize, usize, Op)>,
    text: Text,
    integer: Option<IntegerSemantics>,
    /// The bounds that fit an `i64`, and whether every numeric keyword is one of them.
    range: (i64, i64),
    numbers: bool,
    exact: bool,
    arrays: bool,
    items: Option<NodeId>,
    item_count: (u32, u32),
    unique: bool,
    /// Whether `type`, `items` and the length are all there is on arrays.
    plain: bool,
    objects: bool,
    table: Option<PropertiesId>,
    required: &'a [Box<str>],
    closed: bool,
    extra: Option<NodeId>,
    patterns: &'a [(RegexId, NodeId)],
    name: Option<(NodeId, Op)>,
    member_count: (u32, u32),
    /// The first and the last keyword on members.
    member_keywords: Option<(u16, u16)>,
    /// The keywords left to the evaluator on arrays and on objects.
    more: [Vec<Op>; 2],
}

impl Draft<'_> {
    fn new() -> Self {
        Draft {
            first: [[Op::Any; KINDS]; 2],
            others: Vec::new(),
            text: Text::none(),
            integer: None,
            range: (i64::MIN, i64::MAX),
            numbers: false,
            exact: true,
            arrays: false,
            items: None,
            item_count: (0, UNBOUNDED),
            unique: false,
            plain: true,
            objects: false,
            table: None,
            required: &[],
            closed: false,
            extra: None,
            patterns: &[],
            name: None,
            member_count: (0, UNBOUNDED),
            member_keywords: None,
            more: Default::default(),
        }
    }

    /// Whether the node's own keywords already refuse every value of `kind`.
    fn never(&self, kind: usize) -> bool {
        matches!(self.first[OWN][kind], Op::Never)
    }

    fn add(&mut self, place: usize, kind: usize, op: Op) {
        if let Some(op) = joined(&mut self.first[place][kind], op) {
            let other: (usize, usize, Op) = (place, kind, op);
            if !self.others.iter().take(MOST_COMPARED).any(|o| *o == other) {
                self.others.push(other);
            }
        }
    }

    /// Adds an operation for every kind of value.
    fn add_all(&mut self, op: Op) {
        (0..KINDS).for_each(|kind| self.add(OWN, kind, op));
    }

    /// Adds the operations of a node applied in place.
    fn apply(&mut self, kinds: Kinds) {
        for (kind, op) in kinds.into_iter().enumerate() {
            self.add(APPLIED, kind, op);
        }
    }

    /// `minimum` or `maximum`: `bound` puts one that fits an `i64` in the range.
    fn bound(&mut self, bound: Option<i64>, put: impl FnOnce(&mut (i64, i64), i64)) {
        self.numbers = true;
        match bound {
            Some(bound) => put(&mut self.range, bound),
            None => self.exact = false,
        }
    }
}

fn position(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// A bound of a length, unless it is too great for the plan.
fn length(n: u64) -> Option<u32> {
    u32::try_from(n).ok().filter(|n| *n != UNBOUNDED)
}

/// Whether `length` is between `min` and `max`, which may be [`UNBOUNDED`].
#[inline]
fn within(min: u32, max: u32, length: usize) -> bool {
    length >= min as usize && (length <= max as usize || max == UNBOUNDED)
}

/// Appends `value` and gives its position.
fn push<T>(list: &mut Vec<T>, value: T) -> u32 {
    list.push(value);
    position(list.len() - 1)
}

/// Per node, whether it holds a dynamic reference or a pattern that may exceed the memory limit:
/// only the evaluator can decide it and what leads to it.
fn unplanned(schema: &CompiledSchema) -> Vec<bool> {
    let over_limit = |id: &RegexId| schema.pattern(*id).may_exceed_limit();
    schema
        .nodes
        .iter()
        .map(|node| {
            node.keywords.iter().any(|keyword| match keyword {
                Keyword::DynamicRef(_) | Keyword::RecursiveRef { .. } => true,
                Keyword::Pattern(pattern) => over_limit(pattern),
                Keyword::PatternProperties(list) => list.iter().any(|(id, _)| over_limit(id)),
                Keyword::NoAdditionalProperties(known)
                | Keyword::AdditionalProperties { known, .. } => {
                    known.patterns.iter().any(over_limit)
                }
                _ => false,
            })
        })
        .collect()
}

impl Plan {
    /// The plan of `schema`, or `None` when the evaluator must decide everything.
    ///
    /// `chooses` is for [`Plan::chooses`].
    pub(super) fn build(schema: &CompiledSchema, shape: Shape, chooses: bool) -> Option<Box<Plan>> {
        let Shape { cyclic, segment }: Shape = shape;
        // A path this long can reach the limit on any instance.
        if 2 * segment > schema.max_depth {
            return None;
        }
        let recursive: bool = cyclic.contains(&true);
        let unplanned: Vec<bool> = unplanned(schema);
        // Most schemas need no look at what leads where.
        let looks: bool = recursive || unplanned.contains(&true);
        let targets: Targets = if looks {
            recursion::static_targets(schema)
        } else {
            Targets::default()
        };
        let unplanned: Vec<bool> = recursion::leading_to(&targets, unplanned);
        if unplanned.iter().all(|unplanned| *unplanned) {
            return None;
        }
        let deep: Vec<bool> = if looks {
            // A dynamic reference may lead anywhere.
            let found: Vec<bool> = cyclic
                .iter()
                .zip(&unplanned)
                .map(|(a, b)| *a || *b)
                .collect();
            recursion::leading_to(&targets, found)
        } else {
            Vec::new()
        };
        let mut builder: Builder<'_> = Builder {
            schema,
            plan: Plan {
                chooses: chooses && !schema.uses_dynamic_scope,
                segment,
                direct: !schema.uses_dynamic_scope,
                recursive,
                checks: Vec::with_capacity(schema.nodes.len()),
                ..Plan::default()
            },
            kinds: vec![None; schema.nodes.len()],
            deep,
            targets,
            cyclic,
            shared: Vec::new(),
            named: Vec::new(),
            nameless: None,
        };
        for (index, unplanned) in unplanned.iter().enumerate() {
            let check: Check = if *unplanned {
                Check {
                    kind: UNPLANNED,
                    ..NEVER
                }
            } else {
                let kinds: Kinds = builder.kinds(NodeId::from_index(index));
                builder.check(kinds)
            };
            builder.plan.checks.push(check);
        }
        builder.link();
        builder.plan.shrink();
        Some(Box::new(builder.plan))
    }

    /// How many bytes the names it holds have, for tests of what a schema takes.
    #[cfg(test)]
    pub(super) fn copied_bytes(&self) -> usize {
        self.names.iter().flat_map(Names::iter).map(str::len).sum()
    }

    /// Notes in each of `nodes` which table is its own.
    pub(super) fn number_tables(&self, nodes: &mut [Node]) {
        for (table, object) in (0..).zip(&self.objects) {
            nodes[object.node.index()].table = table;
        }
    }

    /// Gives back the memory the lists do not use.
    fn shrink(&mut self) {
        self.splits.shrink_to_fit();
        self.lists.shrink_to_fit();
        self.ops.shrink_to_fit();
        self.texts.shrink_to_fit();
        self.names.shrink_to_fit();
        self.ranges.shrink_to_fit();
        self.arrays.shrink_to_fit();
        self.objects.shrink_to_fit();
        self.members.shrink_to_fit();
        self.rare.shrink_to_fit();
        self.tagged.shrink_to_fit();
    }

    /// The operations of a list; none for [`NONE`].
    #[inline]
    fn list(&self, list: u32) -> &[Op] {
        self.lists.get(list as usize).map_or(&[], |(start, end)| {
            &self.ops[*start as usize..*end as usize]
        })
    }

    /// The names of `object`.
    #[inline]
    fn names<'a>(&'a self, schema: &'a CompiledSchema, object: &Object) -> &'a Names {
        let index: usize = object.names as usize;
        match schema.properties.get(index) {
            Some(table) => table.names(),
            None => &self.names[index - schema.properties.len()],
        }
    }

    /// The members of `object`, which lists `names`, and then those of others.
    #[inline]
    fn listed(&self, object: &Object, names: &Names) -> &[Member] {
        &self.members[object.members as usize..][..names.len()]
    }

    /// The rare keywords of `object`.
    #[inline]
    fn rare(&self, object: &Object) -> Option<&Rare> {
        self.rare.get(object.rare as usize)
    }

    /// What `node` has compiled its own keywords on an object to.
    #[inline]
    fn own_object(&self, node: &Node) -> Option<&Object> {
        self.objects.get(node.table as usize)
    }

    /// Whether no evaluation of `instance` against `node` can reach the depth limit, so that the
    /// plan, which keeps no depth, gives the evaluator's verdicts. Only a value for a node that
    /// leads to a cyclic one adds more than the schema's own depth.
    ///
    /// `first`: whether the evaluation ends at its first error.
    #[inline]
    pub(super) fn fits<I: Instance>(
        &self,
        schema: &CompiledSchema,
        node: NodeId,
        instance: &I,
        first: bool,
    ) -> bool {
        // One segment is for the innermost scalar or a name. The other is only caution: no test
        // finds an instance that needs it.
        let segments: usize = schema.max_depth / self.segment;
        if segments < 2 {
            return false;
        }
        if !self.recursive {
            return true;
        }
        let most: usize = segments - 2;
        let mut left: usize = QUICK_LOOK;
        self.nests_within(schema, node, instance, most, &mut left)
            || left == 0
                && !self.refuses_at_once(schema, node, instance, first)
                && self.nests_within(schema, node, instance, most, &mut { usize::MAX })
    }

    /// Whether the evaluator refuses `instance` at `node` for its kind or, when it stops at its
    /// `first` error, for its length or a name it lacks.
    #[cold]
    #[inline(never)]
    fn refuses_at_once<I: Instance>(
        &self,
        schema: &CompiledSchema,
        node: NodeId,
        instance: &I,
        first: bool,
    ) -> bool {
        let check: &Check = &self.checks[node.index()];
        let kind: usize = kind_of(instance);
        let op: Op = match check.op {
            op if kind == usize::from(check.kind) => op,
            Op::All(split) if check.kind == SPLIT => self.splits[split as usize][kind],
            _ if check.kind == UNPLANNED => Op::Node(node),
            _ => return check.others >> kind & 1 == 0,
        };
        let refuses = |op: &Op| match (*op, instance.view()) {
            (Op::Never, _) => true,
            (Op::Node(node), _) => schema.node(node).keywords.iter().any(|keyword| {
                let settles: bool = match keyword {
                    Keyword::Type { .. } => true,
                    Keyword::Required(_)
                    | Keyword::MinProperties(_)
                    | Keyword::MaxProperties(_)
                    | Keyword::MinItems(_)
                    | Keyword::MaxItems(_) => first,
                    _ => false,
                };
                settles && !schema.holds(keyword, instance)
            }),
            (Op::Object(object), InstanceRef::Object(members)) if first => {
                let object: &Object = &self.objects[object as usize];
                let names: &Names = self.names(schema, object);
                !within(object.min, object.max, members.len())
                    || object.required != 0 && !self.has_required::<I>((object, names), members)
            }
            (Op::Array(array), InstanceRef::Array(items)) if first => {
                let array: &Array = &self.arrays[array as usize];
                !within(array.min, array.max, items.len())
            }
            _ => false,
        };
        match op {
            Op::All(list) => self.list(list).iter().any(refuses),
            op => refuses(&op),
        }
    }

    /// Whether the values in `instance` for nodes that lead to a cyclic one nest at most `most`
    /// arrays and objects. Looks past the others among the members of `instance` alone. Ends with
    /// `false` and nothing `left` at a container of more values than are `left` to read.
    #[inline(never)]
    fn nests_within<I: Instance>(
        &self,
        schema: &CompiledSchema,
        node: NodeId,
        instance: &I,
        most: usize,
        left: &mut usize,
    ) -> bool {
        let InstanceRef::Object(members) = instance.view() else {
            return nests_within(instance, most, left);
        };
        let Some(object) = self
            .own_object(schema.node(node))
            .filter(|object| object.deep != Deep::Beside)
        else {
            return nests_within(instance, most, left);
        };
        let names: &Names = self.names(schema, object);
        let listed: &[Member] = self.listed(object, names);
        let is_deep = |name: &str| {
            names
                .find(name)
                .map_or(object.deep == Deep::Unlisted, |position| {
                    listed[position].check.has(DEEP)
                })
        };
        most > 0
            && take(left, members.len())
            && members.iter().all(|(name, value)| {
                is_scalar(value)
                    || most > 1 && is_flat(value)
                    || !is_deep(name)
                    || nests_within(value, most - 1, left)
            })
    }
}

/// Whether `value` holds no others.
#[inline(always)]
#[expect(clippy::inline_always, reason = "spares most values a call")]
fn is_scalar<I: Instance>(value: &I) -> bool {
    !matches!(value.view(), InstanceRef::Array(_) | InstanceRef::Object(_))
}

/// Whether `value` is a small array or object of values that hold no others: quicker to see than
/// whether its name leads to a cyclic node.
#[inline]
fn is_flat<I: Instance>(value: &I) -> bool {
    const FEW: usize = 4;
    match value.view() {
        InstanceRef::Array(items) => items.len() <= FEW && items.iter().all(is_scalar),
        InstanceRef::Object(members) => {
            members.len() <= FEW && members.iter().all(|(_, value)| is_scalar(value))
        }
        _ => true,
    }
}

/// Takes `count` values from those `left` to read, or all of them when they are too few.
#[inline]
fn take(left: &mut usize, count: usize) -> bool {
    let rest: Option<usize> = left.checked_sub(count);
    *left = rest.unwrap_or(0);
    #[cfg(test)]
    LOOKS.with(|looks| looks.set(looks.get() + rest.map_or(0, |_| count)));
    rest.is_some()
}

/// Whether `instance` nests at most `most` arrays and objects (see [`Plan::nests_within`]).
fn nests_within<I: Instance>(instance: &I, most: usize, left: &mut usize) -> bool {
    match instance.view() {
        InstanceRef::Array(items) => {
            most > 0
                && take(left, items.len())
                && items
                    .iter()
                    .all(|item| is_scalar(item) || nests_within(item, most - 1, left))
        }
        InstanceRef::Object(object) => {
            most > 0
                && take(left, object.len())
                && object
                    .iter()
                    .all(|(_, value)| is_scalar(value) || nests_within(value, most - 1, left))
        }
        _ => true,
    }
}

impl Builder<'_> {
    /// The operations of `node`. No loop stays at one value, so this ends.
    fn kinds(&mut self, node: NodeId) -> Kinds {
        if let Some(kinds) = self.kinds[node.index()] {
            return kinds;
        }
        let kinds: Kinds = if self.schema.nodes[node.index()].has_unevaluated {
            [Op::Node(node); KINDS]
        } else {
            self.node(node)
        };
        self.kinds[node.index()] = Some(kinds);
        kinds
    }

    /// Keeps a list of operations, the first apart.
    fn list(&mut self, first: Op, more: &[Op]) -> u32 {
        let ops: &mut Vec<Op> = &mut self.plan.ops;
        let start: u32 = position(ops.len());
        ops.push(first);
        ops.extend_from_slice(more);
        let end: u32 = position(ops.len());
        push(&mut self.plan.lists, (start, end))
    }

    /// The operation that passes when all of `every` do.
    fn all(&mut self, every: &Every) -> Op {
        if every.more.is_empty() {
            every.first
        } else {
            Op::All(self.list(every.first, &every.more))
        }
    }

    /// The one list of strings that `ops` amount to, when each is a list of strings and, for a
    /// `oneOf`, no two share one.
    fn merged_words(&mut self, one: bool, ops: &[Op]) -> Option<Op> {
        let schema: &CompiledSchema = self.schema;
        let mut names: Vec<&str> = Vec::new();
        for op in ops {
            let first: usize = names.len();
            match op {
                Op::Enum(list) => {
                    let values: &[Value] = &schema.enum_list(*list).values;
                    if values.len() > MOST_COPIED {
                        return None;
                    }
                    names.extend(values.iter().filter_map(Value::as_str));
                }
                Op::Const(node, keyword) => names.extend(const_string(schema, *node, *keyword)),
                Op::Words(words) => {
                    let words: &Names = &self.plan.names[*words as usize];
                    if words.len() > MOST_COPIED {
                        return None;
                    }
                    names.extend(words.iter());
                }
                _ => return None,
            }
            let bytes: usize = names[first..].iter().map(|name| name.len()).sum();
            if bytes > MOST_COPIED_BYTES {
                return None;
            }
        }
        let count: usize = names.len();
        names.sort_unstable();
        names.dedup();
        if one && names.len() != count {
            return None;
        }
        let names: Names = Names::new(names.into_iter().map(Box::from).collect());
        Some(Op::Words(push(&mut self.plan.names, names)))
    }

    /// The operation of an `anyOf`, or a `oneOf` (`one`), for the kind of value its `branches` are
    /// for. `tag` names the keyword when its discriminator picks a branch for that kind.
    fn union(
        &mut self,
        one: bool,
        branches: impl Iterator<Item = Op> + Clone,
        tag: Option<(NodeId, u16)>,
    ) -> Op {
        let some = branches.clone().filter(|op| *op != Op::Never);
        if !one && some.clone().any(|op| op == Op::Any) {
            return Op::Any;
        }
        let mut few = some.clone();
        match (few.next(), few.next()) {
            (None, _) => return Op::Never,
            (Some(op), None) => return op,
            _ => {}
        }
        let ops: Vec<Op> = some.collect();
        if let Some(words) = self.merged_words(one, &ops) {
            return words;
        }
        let list: u32 = self.list(ops[0], &ops[1..]);
        let undecided: Op = if one {
            Op::OneOf(list)
        } else {
            Op::AnyOf(list)
        };
        let Some((node, keyword)) = tag else {
            return undecided;
        };
        let all: Vec<Op> = branches.collect();
        let tagged: Tagged = Tagged {
            node,
            keyword,
            branches: if all.len() == ops.len() {
                list
            } else {
                self.list(all[0], &all[1..])
            },
            undecided,
        };
        Op::Tagged(push(&mut self.plan.tagged, tagged))
    }

    /// The operation of the union at `keyword` in `node` whose choice is recorded: all its
    /// `branches`, as they are numbered.
    fn choose(&mut self, branches: &[Op], node: NodeId, keyword: u16) -> Op {
        if branches.iter().all(|op| *op == Op::Never) {
            return Op::Never;
        }
        let tagged: Tagged = Tagged {
            node,
            keyword,
            branches: self.list(branches[0], &branches[1..]),
            undecided: Op::Never,
        };
        Op::Choose(push(&mut self.plan.tagged, tagged))
    }

    /// The operations of `id` from its keywords.
    fn node(&mut self, id: NodeId) -> Kinds {
        let schema: &CompiledSchema = self.schema;
        let node: &Node = &schema.nodes[id.index()];
        let mut draft: Draft<'_> = Draft::new();
        for (index, keyword) in node.keywords.iter().enumerate() {
            let Ok(index) = u16::try_from(index) else {
                return [Op::Node(id); KINDS];
            };
            self.keyword(&mut draft, id, index, keyword);
        }
        let names: usize = draft
            .table
            .map_or(0, |table| schema.property_table(table).len());
        if (names + draft.required.len()).saturating_mul(draft.patterns.len()) > MOST_MATCHED {
            return [Op::Node(id); KINDS];
        }
        self.finish(id, draft)
    }

    /// Adds `keyword`, at `index` in the node `id`, to `draft`.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per keyword, so a new one cannot be forgotten"
    )]
    fn keyword<'a>(&mut self, draft: &mut Draft<'a>, id: NodeId, index: u16, keyword: &'a Keyword) {
        let by_evaluator: Op = Op::Keyword(id, index);
        if keyword.checks_members() {
            let first: u16 = draft.member_keywords.map_or(index, |(first, _)| first);
            debug_assert!(
                draft
                    .member_keywords
                    .is_none_or(|(_, last)| last + 1 == index),
                "the walk over the members stands for every keyword between the first and the last"
            );
            draft.member_keywords = Some((first, index));
        }
        draft.plain &= match keyword {
            Keyword::Type { .. } | Keyword::MinItems(_) | Keyword::MaxItems(_) => true,
            Keyword::Items { keyword, .. } => *keyword == Kw::Items,
            _ => false,
        };
        match keyword {
            Keyword::False => draft.add_all(Op::Never),
            Keyword::Type {
                types,
                integer_semantics,
            } => {
                let kinds: [JsonType; KINDS] = [
                    JsonType::Null,
                    JsonType::Boolean,
                    JsonType::Number,
                    JsonType::String,
                    JsonType::Array,
                    JsonType::Object,
                ];
                for (kind, ty) in kinds.into_iter().enumerate() {
                    if types.contains(ty) {
                    } else if kind == NUMBER && types.contains(JsonType::Integer) {
                        draft.integer = Some(*integer_semantics);
                    } else {
                        draft.add(OWN, kind, Op::Never);
                    }
                }
            }
            Keyword::Const(value) => {
                let kind: usize = kind_of(&value.value);
                let op: Op = if kind == STRING {
                    Op::Const(id, index)
                } else {
                    Op::Leaf(id)
                };
                constants(draft, 1 << kind, id, op);
            }
            Keyword::Enum(list) => {
                let kinds: u8 = self.schema.enum_list(*list).kinds();
                constants(draft, kinds, id, Op::Enum(*list));
            }
            Keyword::Minimum(n) => {
                draft.bound(n.as_i64(), |range, n| range.0 = range.0.max(n));
            }
            Keyword::Maximum(n) => {
                draft.bound(n.as_i64(), |range, n| range.1 = range.1.min(n));
            }
            Keyword::ExclusiveMinimum(_)
            | Keyword::ExclusiveMaximum(_)
            | Keyword::MultipleOf(_) => (draft.numbers, draft.exact) = (true, false),
            Keyword::MinLength(n) => match length(*n) {
                Some(n) => draft.text.min = n,
                None => draft.add(OWN, STRING, by_evaluator),
            },
            Keyword::MaxLength(n) => match length(*n) {
                Some(n) => draft.text.max = n,
                None => draft.add(OWN, STRING, by_evaluator),
            },
            Keyword::Pattern(pattern) if draft.text.pattern.is_none() => {
                draft.text.pattern = Some(*pattern);
            }
            Keyword::Format(format) if draft.text.format.is_none() => {
                draft.text.format = Some(*format);
            }
            Keyword::Pattern(_) | Keyword::Format(_) | Keyword::Content(_) => {
                draft.add(OWN, STRING, by_evaluator);
            }
            Keyword::UserFormat(format) => {
                if let FormatCheck::String(_) = self.schema.user_format(*format).check {
                    draft.add(OWN, STRING, by_evaluator);
                } else {
                    draft.add_all(by_evaluator);
                }
            }
            Keyword::Custom(_) => draft.add_all(by_evaluator),
            Keyword::MinItems(n) => {
                draft.arrays = true;
                match length(*n) {
                    Some(n) => draft.item_count.0 = n,
                    None => draft.more[0].push(by_evaluator),
                }
            }
            Keyword::MaxItems(n) => {
                draft.arrays = true;
                match length(*n) {
                    Some(n) => draft.item_count.1 = n,
                    None => draft.more[0].push(by_evaluator),
                }
            }
            Keyword::UniqueItems => (draft.arrays, draft.unique) = (true, true),
            Keyword::Items { node, .. } => (draft.arrays, draft.items) = (true, Some(*node)),
            Keyword::PrefixItems(_) | Keyword::Contains(_) => {
                draft.arrays = true;
                draft.more[0].push(by_evaluator);
            }
            Keyword::Required(names) => (draft.objects, draft.required) = (true, &names.sorted),
            Keyword::MinProperties(n) => {
                draft.objects = true;
                match length(*n) {
                    Some(n) => draft.member_count.0 = n,
                    None => draft.more[1].push(by_evaluator),
                }
            }
            Keyword::MaxProperties(n) => {
                draft.objects = true;
                match length(*n) {
                    Some(n) => draft.member_count.1 = n,
                    None => draft.more[1].push(by_evaluator),
                }
            }
            Keyword::Properties(list) => (draft.objects, draft.table) = (true, Some(*list)),
            Keyword::ClosedProperties(list) => {
                (draft.objects, draft.table, draft.closed) = (true, Some(*list), true);
            }
            Keyword::NoAdditionalProperties(_) => (draft.objects, draft.closed) = (true, true),
            Keyword::AdditionalProperties { node, .. } => {
                (draft.objects, draft.extra) = (true, Some(*node));
            }
            Keyword::PatternProperties(list) => (draft.objects, draft.patterns) = (true, list),
            Keyword::PropertyNames(node) => {
                (draft.objects, draft.name) = (true, Some((*node, by_evaluator)));
            }
            Keyword::DependentRequired { .. } | Keyword::DependentSchemas { .. } => {
                draft.objects = true;
                draft.more[1].push(by_evaluator);
            }
            Keyword::Ref { target, .. } => draft.apply(self.kinds(*target)),
            Keyword::AllOf(nodes) => {
                for node in nodes {
                    draft.apply(self.kinds(*node));
                }
            }
            Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                let one: bool = matches!(keyword, Keyword::OneOf(_));
                let branches: Vec<Kinds> =
                    union.nodes.iter().map(|node| self.kinds(*node)).collect();
                // A discriminator is a member of an object, or the string itself.
                let tagged: Option<usize> = union.discriminator.as_ref().map(|tag| {
                    if tag.property.is_some() {
                        OBJECT
                    } else {
                        STRING
                    }
                });
                for kind in 0..KINDS {
                    if draft.never(kind) {
                        continue;
                    }
                    let branches = branches.iter().map(|kinds| kinds[kind]);
                    if self.plan.chooses && kind >= ARRAY {
                        let branches: Vec<Op> = branches.collect();
                        let op: Op = self.choose(&branches, id, index);
                        draft.add(APPLIED, kind, op);
                        continue;
                    }
                    let tag: Option<(NodeId, u16)> = (tagged == Some(kind)).then_some((id, index));
                    draft.add(APPLIED, kind, self.union(one, branches, tag));
                }
            }
            Keyword::Not(node) => {
                let kinds: Kinds = self.kinds(*node).map(|op| match op {
                    Op::Any => Op::Never,
                    Op::Never => Op::Any,
                    _ => Op::Not(self.list(op, &[])),
                });
                draft.apply(kinds);
            }
            Keyword::IfThenElse {
                condition,
                then,
                otherwise,
            } => {
                let condition: Kinds = self.kinds(*condition);
                let mut branch = |node: Option<NodeId>| -> Kinds {
                    node.map_or([Op::Any; KINDS], |node| self.kinds(node))
                };
                let (then, otherwise): (Kinds, Kinds) = (branch(*then), branch(*otherwise));
                for kind in 0..KINDS {
                    if draft.never(kind) {
                        continue;
                    }
                    let op: Op = match (condition[kind], then[kind], otherwise[kind]) {
                        (Op::Any, then, _) => then,
                        (Op::Never, _, otherwise) => otherwise,
                        (_, Op::Any, Op::Any) => Op::Any,
                        (condition, then, otherwise) => {
                            Op::If(self.list(condition, &[then, otherwise]))
                        }
                    };
                    draft.add(APPLIED, kind, op);
                }
            }
            Keyword::DynamicRef(_)
            | Keyword::RecursiveRef { .. }
            | Keyword::UnevaluatedProperties(_)
            | Keyword::UnevaluatedItems(_) => {
                debug_assert!(false, "only the evaluator decides a node with {keyword:?}");
                draft.add_all(Op::Node(id));
            }
        }
    }

    /// Makes the operations of the node `id` from what its keywords ask.
    fn finish(&mut self, id: NodeId, mut draft: Draft<'_>) -> Kinds {
        let text: Text = std::mem::replace(&mut draft.text, Text::none());
        if !draft.never(STRING)
            && (text.min > 0
                || text.max < UNBOUNDED
                || text.pattern.is_some()
                || text.format.is_some())
        {
            draft.add(OWN, STRING, Op::Text(push(&mut self.plan.texts, text)));
        }
        match draft.integer {
            _ if draft.never(NUMBER) => {}
            Some(semantics) if draft.numbers && draft.exact => {
                let range: Range = Range {
                    low: draft.range.0,
                    high: draft.range.1,
                    semantics,
                    node: id,
                };
                draft.add(OWN, NUMBER, Op::Range(push(&mut self.plan.ranges, range)));
            }
            _ if draft.numbers => draft.add(OWN, NUMBER, Op::Leaf(id)),
            Some(semantics) => draft.add(OWN, NUMBER, Op::Integer(semantics)),
            None => {}
        }
        let remembers: bool = self.cyclic[id.index()];
        if draft.arrays && !draft.never(ARRAY) {
            let more: &[Op] = &draft.more[0];
            let array: Array = Array {
                node: id,
                min: draft.item_count.0,
                max: draft.item_count.1,
                items: draft.items.map(|_| ANY),
                item: draft.items.unwrap_or(id),
                more: more
                    .split_first()
                    .map_or(NONE, |(first, more)| self.list(*first, more)),
                unique: draft.unique,
                remembers,
                plain: draft.plain && more.is_empty(),
            };
            draft.add(OWN, ARRAY, Op::Array(push(&mut self.plan.arrays, array)));
        }
        if draft.objects && !draft.never(OBJECT) {
            let object: Op = self.object(id, &mut draft, remembers);
            draft.add(OWN, OBJECT, object);
        }
        let [mut kinds, applied]: [Kinds; 2] = draft.first;
        for (kind, (first, applied)) in kinds.iter_mut().zip(applied).enumerate() {
            let own: Op = *first;
            let both: Option<Op> = joined(first, applied);
            let others = || draft.others.iter().filter(|(_, of, _)| *of == kind);
            if *first == Op::Never || both.is_none() && others().next().is_none() {
                continue;
            }
            let of = |place: usize| {
                let others = others().filter(move |(of, ..)| *of == place);
                others.map(|(.., op)| *op)
            };
            let mut every: Every = Every::new();
            every.add(own);
            of(OWN).for_each(|op| every.add(op));
            every.add(applied);
            of(APPLIED).for_each(|op| every.add(op));
            *first = self.all(&every);
        }
        kinds
    }

    /// Adds the members that `draft` lists to [`Plan::members`]. Gives where their names are, and
    /// whether at most one node applies to each that `properties` lists.
    fn listed(&mut self, draft: &Draft<'_>) -> (u32, bool) {
        let schema: &CompiledSchema = self.schema;
        let tables: u32 = position(schema.properties.len());
        let start: usize = self.plan.members.len();
        let mut single: bool = true;
        if let Some(id) = draft.table {
            let table: &PropertyTable = schema.property_table(id);
            for (name, property) in table.properties() {
                single &= self.member(draft, name, Some(property.node), property.required);
            }
            // Those the walk checks are marked already.
            let all_listed: bool = table.required().is_some()
                || draft.required.iter().all(|name| {
                    let found: Option<usize> = table.names().find(name);
                    if let Some(position) = found {
                        self.plan.members[start + position].check.marks |= REQUIRED;
                    }
                    found.is_some()
                });
            if all_listed {
                return (id.position(), single);
            }
            self.plan.members.truncate(start);
            self.shared.retain(|(member, _)| *member < start);
        } else if draft.required.is_empty() {
            let names: &mut Vec<Names> = &mut self.plan.names;
            let none: u32 = *self
                .nameless
                .get_or_insert_with(|| push(names, Names::new(Box::new([]))));
            return (tables + none, true);
        }
        // Each name with its node and whether it is required.
        let mut listed: Vec<(&str, Option<NodeId>, bool)> = Vec::new();
        if let Some(table) = draft.table {
            listed.extend(
                schema
                    .property_table(table)
                    .iter()
                    .map(|(name, node)| (name, Some(node), false)),
            );
        }
        listed.extend(draft.required.iter().map(|name| (&**name, None, true)));
        // A name of both lists comes with its node first.
        listed.sort_by_key(|(name, node, _)| (*name, node.is_none()));
        listed.dedup_by(|later, first| {
            let same: bool = later.0 == first.0;
            first.2 |= same && later.2;
            same
        });
        for (name, node, required) in &listed {
            single &= self.member(draft, name, *node, *required);
        }
        let names: Box<[Box<str>]> = listed.iter().map(|(name, ..)| Box::from(*name)).collect();
        let names: u32 = push(&mut self.plan.names, Names::new(names));
        (tables + names, single)
    }

    /// Adds the member `name`, whose node in `properties` is `node`, to [`Plan::members`]. Gives
    /// whether no more than one node applies to it, if it has one there.
    #[inline]
    fn member(
        &mut self,
        draft: &Draft<'_>,
        name: &str,
        node: Option<NodeId>,
        required: bool,
    ) -> bool {
        let schema: &CompiledSchema = self.schema;
        let mut applied: Option<NodeId> = node;
        let mut more: Vec<NodeId> = Vec::new();
        for (pattern, target) in draft.patterns {
            if schema.pattern(*pattern).is_match(name) == Some(true) {
                if applied.is_none() {
                    applied = Some(*target);
                } else {
                    more.push(*target);
                }
            }
        }
        // None is left to link where nothing applies.
        let unlisted: Check = if draft.closed { NEVER } else { ANY };
        let applied: Option<NodeId> = applied.or(draft.extra);
        let mut member: Member = applied.map_or(
            Member {
                check: Check {
                    marks: BOUNDED,
                    ..unlisted
                },
                node: NodeId::from_index(0),
            },
            |node| self.linked(node),
        );
        let single: bool = more.is_empty();
        if let (Some(first), false) = (applied, single) {
            for node in &more {
                let marks: u8 = self.linked(*node).check.marks;
                member.check.marks = (member.check.marks | marks & DEEP) & (marks | !BOUNDED);
            }
            member.check.marks &= !LINKED;
            more.insert(0, first);
            self.shared.push((self.plan.members.len(), more));
        }
        member.check.marks |= u8::from(required) * REQUIRED + u8::from(node.is_some()) * LISTED;
        self.plan.members.push(member);
        single || node.is_none()
    }

    /// A member that `node` alone applies to, without its check.
    #[inline]
    fn linked(&self, node: NodeId) -> Member {
        let bounded: bool = self.schema.node(node).bounded;
        Member {
            check: Check {
                marks: LINKED
                    + u8::from(bounded) * BOUNDED
                    + u8::from(self.leads_deep(node.index())) * DEEP,
                ..ANY
            },
            node,
        }
    }

    /// Whether the node may lead to a cyclic one.
    #[inline]
    fn leads_deep(&self, node: usize) -> bool {
        self.deep.get(node) == Some(&true)
    }

    /// The operation of the node `id` on an object.
    fn object(&mut self, id: NodeId, draft: &mut Draft<'_>, remembers: bool) -> Op {
        let keywords: &[Keyword] = &self.schema.node(id).keywords;
        let members: u32 = position(self.plan.members.len());
        let (names, single): (u32, bool) = self.listed(draft);
        let count: u32 = position(self.plan.members.len()) - members;
        let table: Option<&PropertyTable> = draft.table.map(|id| self.schema.property_table(id));
        let in_walk: bool = table.is_some_and(|table| table.required().is_some());
        // What the walk checks of `required` needs no keyword before it.
        let keywords_on_members: Option<(u16, u16)> = draft
            .member_keywords
            .map(|(first, last)| (first - u16::from(in_walk), last + 1));
        let rare: u32 =
            if draft.patterns.is_empty() && draft.name.is_none() && draft.more[1].is_empty() {
                NONE
            } else {
                let rare: Rare = Rare {
                    patterns: draft
                        .patterns
                        .iter()
                        .map(|(pattern, node)| (*pattern, self.linked(*node)))
                        .collect(),
                    name: None,
                    more: std::mem::take(&mut draft.more[1]),
                };
                let rare: u32 = push(&mut self.plan.rare, rare);
                self.named
                    .extend(draft.name.map(|(node, keyword)| (rare, node, keyword)));
                rare
            };
        let extra: Member = draft.extra.map_or(
            Member {
                check: if draft.closed { NEVER } else { ANY },
                node: id,
            },
            |node| self.linked(node),
        );
        // No name repeats, so a closed object has no more members than names.
        let most: u32 = if draft.closed && draft.patterns.is_empty() {
            count
        } else {
            UNBOUNDED
        };
        let object: Object = Object {
            node: id,
            names,
            members,
            required: position(draft.required.len()),
            min: draft.member_count.0.max(position(draft.required.len())),
            max: draft.member_count.1.min(most),
            extra: extra.check,
            extra_node: extra.node,
            rare,
            properties: table.map_or(0, |table| position(table.len())),
            keywords: keywords_on_members.unwrap_or_default(),
            // A member under both `properties` and a pattern has two nodes and one check: only the
            // evaluator tells their errors apart.
            collects: single && keywords_on_members.is_some(),
            typed: matches!(
                keywords.first(),
                Some(Keyword::Type { types, .. }) if types.contains(JsonType::Object)
            ),
            in_walk,
            closed: draft.closed,
            deep: self.deep(id, draft),
            open: !draft.closed && draft.extra.is_none() && draft.patterns.is_empty(),
            remembers,
        };
        Op::Object(push(&mut self.plan.objects, object))
    }

    /// [`Object::deep`] of the node `id`.
    fn deep(&self, id: NodeId, draft: &Draft<'_>) -> Deep {
        if self.deep.is_empty() {
            return Deep::Nowhere;
        }
        let mut unlisted = draft
            .patterns
            .iter()
            .map(|(_, node)| *node)
            .chain(draft.extra);
        if self
            .targets
            .of(id.index())
            .iter()
            .any(|(target, child)| !child && self.deep[*target])
        {
            Deep::Beside
        } else if unlisted.any(|node| self.deep[node.index()]) {
            Deep::Unlisted
        } else {
            Deep::Nowhere
        }
    }

    fn check(&mut self, kinds: Kinds) -> Check {
        let mut check: Check = NEVER;
        for (kind, op) in (0_u8..).zip(kinds) {
            match op {
                Op::Never => {}
                Op::Any => check.others |= 1 << kind,
                _ if check.kind == NO_KIND => (check.kind, check.op) = (kind, op),
                _ => check.kind = SPLIT,
            }
        }
        if check.kind == SPLIT {
            check.op = Op::All(push(&mut self.plan.splits, kinds));
        }
        check
    }

    /// Fills in the checks of members and items, now that every node has its own.
    fn link(&mut self) {
        for (member, nodes) in std::mem::take(&mut self.shared) {
            let applied: Vec<Kinds> = nodes.iter().map(|node| self.kinds(*node)).collect();
            let kinds: Kinds = std::array::from_fn(|kind| {
                let mut every: Every = Every::new();
                for kinds in &applied {
                    every.add(kinds[kind]);
                }
                self.all(&every)
            });
            let check: Check = self.check(kinds);
            let member: &mut Check = &mut self.plan.members[member].check;
            *member = Check {
                marks: member.marks,
                ..check
            };
        }
        for (rare, node, by_evaluator) in std::mem::take(&mut self.named) {
            let op: Op = self.kinds(node)[STRING];
            let is_text: bool = self.is_text(op);
            let rare: &mut Rare = &mut self.plan.rare[rare as usize];
            if is_text {
                rare.name = Some(op).filter(|op| *op != Op::Any);
            } else {
                rare.more.push(by_evaluator);
            }
        }
        let plan: &mut Plan = &mut self.plan;
        let checks: &[Check] = &plan.checks;
        let link = |check: &mut Check, node: NodeId| {
            if check.has(LINKED) {
                *check = Check {
                    marks: check.marks,
                    ..checks[node.index()]
                };
            }
        };
        for member in &mut plan.members {
            link(&mut member.check, member.node);
        }
        for object in &mut plan.objects {
            link(&mut object.extra, object.extra_node);
        }
        for rare in &mut plan.rare {
            for (_, member) in &mut rare.patterns {
                link(&mut member.check, member.node);
            }
            rare.more.shrink_to_fit();
        }
        for array in &mut plan.arrays {
            if let Some(items) = &mut array.items {
                *items = checks[array.item.index()];
            }
        }
    }

    /// Whether [`Plan::text`] knows `op`.
    fn is_text(&self, op: Op) -> bool {
        match op {
            Op::Any | Op::Never | Op::Text(_) | Op::Enum(_) | Op::Const(..) | Op::Words(_) => true,
            Op::All(list) | Op::AnyOf(list) | Op::OneOf(list) | Op::Not(list) => {
                self.plan.list(list).iter().all(|op| self.is_text(*op))
            }
            _ => false,
        }
    }
}

/// Adds an `enum` or a `const` at the node `id`, whose values are of `kinds` (a bit each) and which
/// `strings` decides for a string.
fn constants(draft: &mut Draft<'_>, kinds: u8, id: NodeId, strings: Op) {
    for kind in 0..KINDS {
        let op: Op = match kind {
            _ if kinds >> kind & 1 == 0 => Op::Never,
            STRING => strings,
            _ => Op::Leaf(id),
        };
        draft.add(OWN, kind, op);
    }
}

/// The string of the `const` at `keyword` of `node`.
#[inline]
fn const_string(schema: &CompiledSchema, node: NodeId, keyword: u16) -> Option<&str> {
    match &schema.node(node).keywords[usize::from(keyword)] {
        Keyword::Const(value) => value.value.as_str(),
        _ => None,
    }
}

/// The position of `value`'s kind in [`Kinds`].
fn kind_of<I: Instance>(value: &I) -> usize {
    kind(&value.view())
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "decides most members where they are met"
)]
fn kind<I: Instance>(view: &InstanceRef<'_, I>) -> usize {
    match view {
        InstanceRef::Null => 0,
        InstanceRef::Bool(_) => 1,
        InstanceRef::Number(_) => NUMBER,
        InstanceRef::String(_) => STRING,
        InstanceRef::Array(_) => ARRAY,
        InstanceRef::Object(_) => OBJECT,
    }
}

/// Whether `value` is short enough for a bounded check to take a bounded time (see
/// [`Node::bounded`]).
fn is_short<I: Instance>(value: &I) -> bool {
    match value.view() {
        InstanceRef::String(text) => text.len() <= SHORT,
        InstanceRef::Array(items) => items.len() <= SHORT,
        _ => true,
    }
}

impl Plan {
    /// The verdict of the node `id` on `instance`; `None` when only the evaluator can give it.
    #[inline]
    pub(super) fn verdict<I: Instance>(
        &self,
        schema: &CompiledSchema,
        id: NodeId,
        instance: &I,
        cx: &mut Context,
    ) -> Option<bool> {
        let check: &Check = &self.checks[id.index()];
        (check.kind != UNPLANNED).then(|| self.check(schema, check, instance, cx))
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "decides most members where they are met"
    )]
    fn check<I: Instance>(
        &self,
        schema: &CompiledSchema,
        check: &Check,
        instance: &I,
        cx: &mut Context,
    ) -> bool {
        let kind: usize = kind(&instance.view());
        if kind == usize::from(check.kind) {
            return self.run(schema, check.op, instance, cx);
        }
        if check.kind == SPLIT
            && let Op::All(split) = check.op
        {
            return self.run(schema, self.splits[split as usize][kind], instance, cx);
        }
        check.others >> kind & 1 != 0
    }

    /// Whether `instance`, of the kind `op` is for, passes it.
    fn run<I: Instance>(
        &self,
        schema: &CompiledSchema,
        op: Op,
        instance: &I,
        cx: &mut Context,
    ) -> bool {
        match op {
            Op::Any => true,
            Op::Never => false,
            Op::Integer(semantics) => match instance.view() {
                InstanceRef::Number(n) => number::is_integer(&n, semantics),
                _ => false,
            },
            Op::Range(range) => {
                let range: &Range = &self.ranges[range as usize];
                match instance.view() {
                    InstanceRef::Number(n) => match n.as_i64() {
                        Some(n) => range.low <= n && n <= range.high,
                        None => {
                            number::is_integer(&n, range.semantics)
                                && schema.leaf_keywords(range.node, instance, cx)
                        }
                    },
                    _ => false,
                }
            }
            Op::Text(_) | Op::Enum(_) | Op::Const(..) | Op::Words(_) => match instance.view() {
                InstanceRef::String(text) => self.text(schema, op, text),
                _ => false,
            },
            Op::Leaf(node) => schema.leaf_keywords(node, instance, cx),
            Op::Keyword(node, index) => schema.keyword_verdict(node, index, instance, cx),
            Op::Node(node) => Self::entered(schema, (node, true), instance, cx, |cx| {
                schema.node_verdict(node, instance, cx)
            }),
            Op::Array(array) => {
                let array: &Array = &self.arrays[array as usize];
                let InstanceRef::Array(items) = instance.view() else {
                    return false;
                };
                Self::entered(schema, (array.node, array.remembers), instance, cx, |cx| {
                    self.array(schema, array, instance, items, cx)
                })
            }
            Op::Object(object) => {
                let object: &Object = &self.objects[object as usize];
                let InstanceRef::Object(members) = instance.view() else {
                    return false;
                };
                Self::entered(
                    schema,
                    (object.node, object.remembers),
                    instance,
                    cx,
                    |cx| self.object(schema, object, instance, members, cx),
                )
            }
            Op::All(list) => self
                .list(list)
                .iter()
                .all(|op| self.run(schema, *op, instance, cx)),
            Op::AnyOf(list) => self
                .list(list)
                .iter()
                .any(|op| self.run(schema, *op, instance, cx)),
            Op::OneOf(list) => {
                let mut passed: bool = false;
                for op in self.list(list) {
                    if self.run(schema, *op, instance, cx) {
                        if passed {
                            cx.passed_twice = true;
                            return false;
                        }
                        passed = true;
                    }
                }
                passed
            }
            Op::Not(list) => !self.run(schema, self.list(list)[0], instance, cx),
            Op::If(list) => {
                let ops: &[Op] = self.list(list);
                let passed: bool = self.run(schema, ops[0], instance, cx);
                self.run(schema, ops[if passed { 1 } else { 2 }], instance, cx)
            }
            Op::Tagged(tagged) => {
                let tagged: &Tagged = &self.tagged[tagged as usize];
                match Self::pick(schema, tagged, instance) {
                    Pick::Branch(branch) => {
                        self.run(schema, self.list(tagged.branches)[branch], instance, cx)
                    }
                    Pick::NoBranch => false,
                    Pick::Undecided => self.run(schema, tagged.undecided, instance, cx),
                }
            }
            Op::Choose(union) => self.choose(schema, &self.tagged[union as usize], instance, cx),
        }
    }

    /// Whether `instance` passes the union `tagged`, recording the branch it chooses: for an
    /// `anyOf` the first that passes, for a `oneOf` the only one.
    #[inline(never)]
    fn choose<I: Instance>(
        &self,
        schema: &CompiledSchema,
        tagged: &Tagged,
        instance: &I,
        cx: &mut Context,
    ) -> bool {
        let (union, one): (&Union, bool) =
            match &schema.nodes[tagged.node.index()].keywords[usize::from(tagged.keyword)] {
                Keyword::AnyOf(union) => (union, false),
                Keyword::OneOf(union) => (union, true),
                _ => return false,
            };
        let ops: &[Op] = self.list(tagged.branches);
        let mut chosen: Option<usize> = None;
        match Self::pick(schema, tagged, instance) {
            Pick::Branch(branch) => {
                chosen = self
                    .run(schema, ops[branch], instance, cx)
                    .then_some(branch);
            }
            Pick::NoBranch => {}
            Pick::Undecided => {
                for (branch, op) in ops.iter().enumerate() {
                    if *op == Op::Never || !self.run(schema, *op, instance, cx) {
                        continue;
                    }
                    if chosen.is_some() {
                        cx.passed_twice = true;
                        return false;
                    }
                    chosen = Some(branch);
                    if !one {
                        break;
                    }
                }
            }
        }
        if let Some(branch) = chosen {
            schema.record_choice(union, instance, branch, cx);
        }
        chosen.is_some()
    }

    fn pick<I: Instance>(schema: &CompiledSchema, tagged: &Tagged, instance: &I) -> Pick {
        let tag: Option<&Discriminator> =
            match &schema.nodes[tagged.node.index()].keywords[usize::from(tagged.keyword)] {
                Keyword::AnyOf(union) | Keyword::OneOf(union) => union.discriminator.as_ref(),
                _ => None,
            };
        tag.map_or(Pick::Undecided, |tag| tag.pick(instance))
    }

    /// Decides `instance` against the node `id` by `run`: under a schema that remembers, counts
    /// the work and, when `remembers`, gives or keeps the verdict (see [`recursion`]).
    #[inline]
    fn entered<I: Instance>(
        schema: &CompiledSchema,
        (id, remembers): (NodeId, bool),
        instance: &I,
        cx: &mut Context,
        run: impl FnOnce(&mut Context) -> bool,
    ) -> bool {
        #[cfg(test)]
        NODES.with(|count| count.set(count.get() + 1));
        if schema.remembers && cx.remembers() {
            // Not the key of the node: the evaluator's verdict on it covers all its keywords.
            let key: NodeId = NodeId::from_index(schema.nodes.len() + id.index());
            schema.remembered::<Verdict, _>(key, instance, remembers, cx, run)
        } else {
            if schema.remembers {
                CompiledSchema::count(1 + size(instance), cx);
            }
            run(cx)
        }
    }

    /// Whether `text` (a string, or a member's name) passes `op`.
    fn text(&self, schema: &CompiledSchema, op: Op, text: &str) -> bool {
        match op {
            Op::Any => true,
            Op::Enum(list) => schema.enum_list(list).contains_string(text),
            Op::Const(node, keyword) => const_string(schema, node, keyword) == Some(text),
            Op::Words(words) => self.names[words as usize].find(text).is_some(),
            Op::Text(checks) => {
                let checks: &Text = &self.texts[checks as usize];
                let bytes: usize = text.len();
                // A code point takes one to four bytes.
                let decided: bool =
                    within(0, checks.max, bytes) && bytes.div_ceil(4) >= checks.min as usize;
                (decided
                    || bytes >= checks.min as usize
                        && within(checks.min, checks.max, text.chars().count()))
                    && checks
                        .pattern
                        .is_none_or(|pattern| schema.pattern(pattern).is_match(text) == Some(true))
                    && checks.format.is_none_or(|format| format.is_valid(text))
            }
            Op::All(list) => self
                .list(list)
                .iter()
                .all(|op| self.text(schema, *op, text)),
            Op::AnyOf(list) => self
                .list(list)
                .iter()
                .any(|op| self.text(schema, *op, text)),
            Op::OneOf(list) => {
                let passed: usize = self
                    .list(list)
                    .iter()
                    .filter(|op| self.text(schema, **op, text))
                    .count();
                passed == 1
            }
            Op::Not(list) => !self.text(schema, self.list(list)[0], text),
            // `Builder::is_text` lets no other through.
            _ => false,
        }
    }

    #[inline(never)]
    fn array<I: Instance>(
        &self,
        schema: &CompiledSchema,
        array: &Array,
        instance: &I,
        items: &[I],
        cx: &mut Context,
    ) -> bool {
        within(array.min, array.max, items.len())
            && array
                .items
                .as_ref()
                .is_none_or(|check| items.iter().all(|item| self.check(schema, check, item, cx)))
            && (!array.unique || first_duplicate(items).is_none())
            && self
                .list(array.more)
                .iter()
                .all(|op| self.run(schema, *op, instance, cx))
    }

    #[inline(never)]
    fn object<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        instance: &I,
        members: &I::Object,
        cx: &mut Context,
    ) -> bool {
        let count: usize = members.len();
        if !within(object.min, object.max, count) {
            return false;
        }
        // Looking each name up in a sorted map takes longer than a step of the walk.
        let names: &Names = self.names(schema, object);
        let rare: Option<&Rare> = self.rare(object);
        let name: Option<Op> = rare.and_then(|rare| rare.name);
        let by_name: bool = object.open
            && name.is_none()
            && if <I::Object as InstanceObject<I>>::SORTED_KEYS {
                2 * names.len() <= count + 1
            } else {
                names.len() <= count
            };
        let valid: bool = if by_name {
            self.by_name::<I>(schema, (object, names), members, cx)
        } else {
            self.walk::<I>(schema, (object, names, name), members, cx)
        };
        valid
            && rare.is_none_or(|rare| {
                rare.more
                    .iter()
                    .all(|op| self.run(schema, *op, instance, cx))
            })
    }

    /// Whether `members` has every required name. While one may be missing, no member is checked
    /// that may take long: a union whose branches require different names would else walk the
    /// members of every branch at every level. Such members wait, and this is asked when too many
    /// do.
    #[inline(never)]
    fn has_required<I: Instance>(
        &self,
        (object, names): (&Object, &Names),
        members: &I::Object,
    ) -> bool {
        names
            .iter()
            .zip(self.listed(object, names))
            .all(|(name, member)| !member.check.has(REQUIRED) || members.contains_key(name))
    }

    /// Checks the members that `object` lists, each looked up by its name.
    #[inline]
    fn by_name<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (object, names): (&Object, &Names),
        members: &I::Object,
        cx: &mut Context,
    ) -> bool {
        let mut missing: u32 = object.required;
        let mut late: Late<'_, I> = Late::new();
        for (name, member) in names.iter().zip(self.listed(object, names)) {
            let Some(value) = members.get(name) else {
                if member.check.has(REQUIRED) {
                    return false;
                }
                continue;
            };
            missing -= u32::from(member.check.has(REQUIRED));
            if missing != 0 && !(member.check.has(BOUNDED) && is_short(value)) {
                if late.hold(&member.check, value) {
                    continue;
                }
                if !late.found && !self.has_required::<I>((object, names), members) {
                    return false;
                }
                late.found = true;
            }
            if !self.check(schema, &member.check, value, cx) {
                return false;
            }
        }
        late.count == 0 || self.late(schema, &late, cx)
    }

    /// Checks the members in their order, each looked up in `object`.
    #[inline]
    fn walk<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (object, names, name_op): (&Object, &Names, Option<Op>),
        members: &I::Object,
        cx: &mut Context,
    ) -> bool {
        let first: usize = object.members as usize;
        let mut missing: u32 = object.required;
        let mut late: Late<'_, I> = Late::new();
        // Members mostly come in the order of the names.
        let mut next: usize = 0;
        for (name, value) in members.iter() {
            if let Some(op) = name_op
                && !self.text(schema, op, name)
            {
                return false;
            }
            let Some(position) = names.find_near(name, next) else {
                if object.open {
                    continue;
                }
                if missing != 0 && !late.found && !self.has_bounded_rest(object) {
                    if !self.has_required::<I>((object, names), members) {
                        return false;
                    }
                    late.found = true;
                }
                if !self.unlisted(schema, object, name, value, cx) {
                    return false;
                }
                continue;
            };
            let member: &Member = &self.members[first + position];
            next = position + 1;
            missing -= u32::from(member.check.has(REQUIRED));
            if missing != 0 && !(member.check.has(BOUNDED) && is_short(value)) {
                if late.hold(&member.check, value) {
                    continue;
                }
                if !late.found && !self.has_required::<I>((object, names), members) {
                    return false;
                }
                late.found = true;
            }
            if !self.check(schema, &member.check, value, cx) {
                return false;
            }
        }
        missing == 0 && (late.count == 0 || self.late(schema, &late, cx))
    }

    /// Checks the members that waited.
    #[inline(never)]
    fn late<I: Instance>(
        &self,
        schema: &CompiledSchema,
        late: &Late<'_, I>,
        cx: &mut Context,
    ) -> bool {
        late.members
            .iter()
            .flatten()
            .all(|(check, value)| self.check(schema, check, *value, cx))
    }

    /// Whether checking a member that `object` does not list takes no time to speak of.
    #[inline(never)]
    fn has_bounded_rest(&self, object: &Object) -> bool {
        object.extra.kind == NO_KIND
            && self
                .rare(object)
                .is_none_or(|rare| rare.patterns.is_empty())
    }

    /// Checks a member that the table does not list. Out of line, so that the walk keeps what it
    /// needs for the listed ones in registers.
    #[inline(never)]
    fn unlisted<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        name: &str,
        value: &I,
        cx: &mut Context,
    ) -> bool {
        let mut matched: bool = false;
        let patterns: &[(RegexId, Member)] = self.rare(object).map_or(&[], |rare| &rare.patterns);
        for (pattern, member) in patterns {
            if schema.pattern(*pattern).is_match(name) == Some(true) {
                matched = true;
                if !self.check(schema, &member.check, value, cx) {
                    return false;
                }
            }
        }
        matched || self.check(schema, &object.extra, value, cx)
    }

    /// The keywords of the node of `members` to evaluate before and after its members: those
    /// about members by their names are done by [`Plan::members`], and `type` holds for an object.
    #[inline]
    pub(super) fn around<'k>(
        Members { object }: Members<'_>,
        keywords: &'k [Keyword],
    ) -> (&'k [Keyword], &'k [Keyword]) {
        let (first, last): (u16, u16) = object.keywords;
        (
            &keywords[usize::from(object.typed)..usize::from(first)],
            &keywords[usize::from(last)..],
        )
    }

    /// Whether `keyword`, one of [`Plan::around`], is known to pass: a `propertyNames` that every
    /// name passes.
    #[inline]
    pub(super) fn passes<I: Instance>(
        &self,
        schema: &CompiledSchema,
        Members { object }: Members<'_>,
        keyword: &Keyword,
        members: &I::Object,
    ) -> bool {
        matches!(keyword, Keyword::PropertyNames(_))
            && self.names_pass::<I>(schema, object, members)
    }

    /// Whether every name in `members` is known to pass the `propertyNames` of `object`.
    #[inline(never)]
    fn names_pass<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        members: &I::Object,
    ) -> bool {
        self.rare(object)
            .and_then(|rare| rare.name)
            .is_some_and(|op| members.iter().all(|(name, _)| self.text(schema, op, name)))
    }

    /// The table of `node`, when it has one that [`Plan::members`] can take.
    #[inline]
    pub(super) fn table(&self, node: &Node) -> Option<Members<'_>> {
        Members::of(self.own_object(node)?)
    }

    /// Evaluates `members` for the collect mode against `properties`, `patternProperties` and
    /// `additionalProperties`, and `required` where the walk over `properties` checks it, in one
    /// walk: the verdict and the errors of the keywords in turn. A member that is no array and no
    /// object is decided here; the evaluator takes the others and builds every error.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "a frame for it costs a small object a tenth of its time"
    )]
    pub(super) fn members<I: Instance>(
        &self,
        schema: &CompiledSchema,
        Members { object }: Members<'_>,
        members: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let start: usize = cx.errors.len();
        let names: &Names = self.names(schema, object);
        let noted: usize = cx.failures.len();
        let mut failed: Option<Failure> = None;
        let mut present: usize = 0;
        let via: Via<'_> = Via::Member(Kw::Properties);
        if object.open && schema.looks_names_up::<I>(object.properties as usize, members) {
            for (position, (name, member)) in
                names.iter().zip(self.listed(object, names)).enumerate()
            {
                if !member.check.has(LISTED) {
                    continue;
                }
                let Some(value) = members.get(name) else {
                    continue;
                };
                present += usize::from(member.check.has(REQUIRED));
                if !self.member(
                    schema,
                    (&member.check, member.node),
                    value,
                    (at.location, name, via),
                    cx,
                ) {
                    note(&mut failed, (Rank::Properties, position), cx);
                }
            }
        } else {
            let first: usize = object.members as usize;
            let mut next: usize = 0;
            for (index, (name, value)) in members.iter().enumerate() {
                if let Some(position) = names.find_near(name, next) {
                    let member: &Member = &self.members[first + position];
                    next = position + 1;
                    present += usize::from(member.check.has(REQUIRED));
                    if member.check.has(LISTED) {
                        let step: (&Location<'_>, &str, Via<'_>) = (at.location, name, via);
                        if !self.member(schema, (&member.check, member.node), value, step, cx) {
                            let order: usize =
                                self.order::<I>(schema, object, members, (position, index));
                            note(&mut failed, (Rank::Properties, order), cx);
                        }
                        continue;
                    }
                }
                if object.open {
                    continue;
                }
                let step: (&str, &I) = (name, value);
                if let Some(rank) = self.unlisted_member(schema, object, step, at.location, cx) {
                    note(&mut failed, (rank, index), cx);
                }
            }
        }
        if let Some(first) = failed {
            if cx.failures.len() > noted {
                settle(first, noted, start, cx);
            }
            cx.reordered |= !object.open && cx.guard.is_some();
        }
        if object.in_walk
            && present != object.required as usize
            && let Some(table) = schema.properties.get(object.names as usize)
            && let Some(required) = table.required()
        {
            schema.missing_first::<Collect, _>(required, members, at, cx, start);
            // Its error may be the one past the limit.
            cx.reordered |= failed.is_some() && !object.open && cx.guard.is_some();
            return false;
        }
        failed.is_none()
    }

    /// Which of the positions of a failed member, that of its name and its own, orders its errors.
    /// The evaluator walks the members of [`Keyword::ClosedProperties`] however many there are.
    #[cold]
    #[inline(never)]
    fn order<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        members: &I::Object,
        (by_name, by_member): (usize, usize),
    ) -> usize {
        let walks: bool = object.closed
            && self
                .rare(object)
                .is_none_or(|rare| rare.patterns.is_empty());
        if !walks && schema.looks_names_up::<I>(object.properties as usize, members) {
            by_name
        } else {
            by_member
        }
    }

    /// Evaluates the member `name`, which `properties` does not list, for [`Plan::members`]: the
    /// place of its errors, if it fails. Out of line, so that the walk keeps what it needs for the
    /// listed ones in registers.
    #[inline(never)]
    fn unlisted_member<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        (name, value): (&str, &I),
        location: &Location<'_>,
        cx: &mut Context,
    ) -> Option<Rank> {
        let mut matched: bool = false;
        let mut failed: Option<Rank> = None;
        let patterns: &[(RegexId, Member)] = self.rare(object).map_or(&[], |rare| &rare.patterns);
        for (pattern, member) in patterns {
            if schema.pattern(*pattern).is_match(name) == Some(true) {
                matched = true;
                let step: (&Location<'_>, &str, Via<'_>) = (location, name, Via::Pattern(*pattern));
                if !self.member(schema, (&member.check, member.node), value, step, cx) {
                    failed = Some(Rank::Patterns);
                }
            }
        }
        if matched {
            return failed;
        }
        if object.closed {
            schema.unknown_member::<Collect>(location, name, cx);
            return Some(Rank::Unknown);
        }
        let step: (&Location<'_>, &str, Via<'_>) =
            (location, name, Via::Keyword(Kw::AdditionalProperties));
        (object.extra.has(LINKED)
            && !self.member(schema, (&object.extra, object.extra_node), value, step, cx))
        .then_some(Rank::Additional)
    }

    /// Evaluates the member `value` against the node `check` is of, with its errors.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "decides most members where they are met"
    )]
    fn member<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (check, node): (&Check, NodeId),
        value: &I,
        (location, name, via): (&Location<'_>, &str, Via<'_>),
        cx: &mut Context,
    ) -> bool {
        match self.scalar(schema, (check, node), value, cx) {
            Ok(true) => true,
            Ok(false) => schema.explain(node, value, &location.key(name, via), cx),
            Err(op) => self.container(schema, (op, node), value, &location.key(name, via), cx),
        }
    }

    /// [`Plan::member`] for an item of an array.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "decides most items where they are met"
    )]
    fn item<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (check, node): (&Check, NodeId),
        value: &I,
        (location, index): (&Location<'_>, usize),
        cx: &mut Context,
    ) -> bool {
        let via: Via<'_> = Via::Keyword(Kw::Items);
        match self.scalar(schema, (check, node), value, cx) {
            Ok(true) => true,
            Ok(false) => schema.explain(node, value, &location.index(index, via), cx),
            Err(op) => self.container(schema, (op, node), value, &location.index(index, via), cx),
        }
    }

    /// The verdict of the node `check` is of, or the operation that decides `value` when it takes
    /// more than a look at `value` alone.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "decides most members where they are met"
    )]
    fn scalar<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (check, node): (&Check, NodeId),
        value: &I,
        cx: &mut Context,
    ) -> Result<bool, Op> {
        let kind: usize = kind(&value.view());
        let op: Op = match (check.kind, check.op) {
            (planned, op) if kind == usize::from(planned) => op,
            (SPLIT, Op::All(split)) => self.splits[split as usize][kind],
            (UNPLANNED, _) => Op::Node(node),
            _ => return Ok(check.others >> kind & 1 != 0),
        };
        match op {
            Op::Any => Ok(true),
            Op::Never => Ok(false),
            Op::Integer(_)
            | Op::Range(_)
            | Op::Text(_)
            | Op::Enum(_)
            | Op::Const(..)
            | Op::Words(_)
            | Op::Leaf(_) => Ok(self.run(schema, op, value, cx)),
            _ => Err(op),
        }
    }

    /// Evaluates `value` against `node`, whose operation `op` is, with its errors: from here if
    /// it is an object with a table or a plain array, or a reference to such a node, else by the
    /// evaluator's general path.
    #[inline(never)]
    fn container<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (op, node): (Op, NodeId),
        value: &I,
        location: &Location<'_>,
        cx: &mut Context,
    ) -> bool {
        if schema.remembers && cx.remembers() && schema.node(node).remembers {
            return schema.eval::<Collect, _>(node, value, location, cx, None);
        }
        let target: Option<NodeId> = match op {
            Op::Object(object) if self.direct => Some(self.objects[object as usize].node),
            Op::Array(array) if self.direct => Some(self.arrays[array as usize].node),
            Op::AnyOf(_) | Op::OneOf(_) | Op::Tagged(_) | Op::Choose(_) if cx.guard.is_none() => {
                if schema.remembers {
                    CompiledSchema::count(1 + size(value), cx);
                }
                cx.passed_twice = false;
                if self.run(schema, op, value, cx) {
                    return true;
                }
                schema.note_failed_union(node, value, cx);
                None
            }
            _ => None,
        };
        if let Some(target) = target {
            if target == node {
                if let Some(valid) = self.own(schema, (op, node), 1, (value, location), cx) {
                    return valid;
                }
            } else if let [
                Keyword::Ref {
                    target: to,
                    keyword,
                    ..
                },
            ] = *schema.node(node).keywords
                && to == target
                && let Some(valid) = self.own(
                    schema,
                    (op, target),
                    2,
                    (value, &location.referred(to, keyword)),
                    cx,
                )
            {
                return valid;
            }
        }
        schema.eval::<Collect, _>(node, value, location, cx, None)
    }

    /// [`Plan::container`] for the node that `op` was compiled from; `None` leaves it to the
    /// evaluator. `nodes` is how many the evaluator would enter for it, which count as work.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "one frame per level of the instance")]
    fn own<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (op, node): (Op, NodeId),
        nodes: u64,
        (value, location): (&I, &Location<'_>),
        cx: &mut Context,
    ) -> Option<bool> {
        let at: At<'_, '_, I> = At {
            instance: value,
            location,
        };
        match (op, value.view()) {
            (Op::Object(object), InstanceRef::Object(members)) => {
                let table: Members<'_> = Members::of(&self.objects[object as usize])?;
                #[cfg(test)]
                NODES.with(|count| count.set(count.get() + 1));
                if schema.remembers {
                    CompiledSchema::count(nodes * (1 + members.len() as u64), cx);
                }
                Some(schema.keywords_planned((self, table), schema.node(node), members, at, cx))
            }
            (Op::Array(array), InstanceRef::Array(items)) => {
                let array: &Array = &self.arrays[array as usize];
                let check: &Check = array.items.as_ref().filter(|_| array.plain)?;
                if !within(array.min, array.max, items.len()) {
                    return None;
                }
                #[cfg(test)]
                NODES.with(|count| count.set(count.get() + 1));
                if schema.remembers {
                    CompiledSchema::count(nodes * (1 + items.len() as u64), cx);
                }
                let mut valid: bool = true;
                for (index, item) in items.iter().enumerate() {
                    valid &= self.item(schema, (check, array.item), item, (location, index), cx);
                }
                Some(valid)
            }
            _ => None,
        }
    }
}
