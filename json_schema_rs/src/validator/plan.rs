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
//! The evaluator alone decides, without a plan:
//! - a node from which a dynamic reference can be reached, as its target depends on the way there,
//!   or a pattern that may exceed the memory limit, whose error names its location;
//! - a node with `unevaluatedProperties` or `unevaluatedItems`, which need annotations. Its
//!   members and items have their plans ([`Op::Node`]);
//! - any value that may reach the depth limit, whose error names its location too (see
//!   [`Plan::fits`]);
//! - a schema with a loop that stays at one value, and an instance whose names may repeat.

use super::compiled::{
    CompiledSchema, Discriminator, FormatCheck, Keyword, Kw, Node, NodeId, Pick, PropertiesId,
    RegexId,
};
use super::error::ValidationError;
#[cfg(test)]
use super::eval::NODES;
use super::eval::{At, Collect, Context, Location, SHORT, Verdict, Via, first_duplicate, size};
use super::format::Format;
use super::instance::{Instance, InstanceObject, InstanceRef};
use super::name_index::{NameIndex, PropertyTable};
use super::recursion::{self, Shape};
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
/// [`Plan::tables`]: the node has no [`Object`].
const NO_OBJECT: u32 = u32::MAX;

/// The most strings a union copies from the list of one branch, so that many unions of one long
/// `enum` take memory in proportion to the schema.
const MOST_COPIED: usize = 64;

/// How many members of an object can wait until its required names are found (see
/// [`Plan::has_required`]).
const MOST_LATE: usize = 4;

/// With how many operations of an `allOf` each further one is compared, to drop a repeated one:
/// comparing with all of them would take quadratic time.
const MOST_COMPARED: usize = 32;

/// What decides a value whose kind is known. The numbers are positions in the lists of [`Plan`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Any,
    Never,
    Integer(IntegerSemantics),
    Range(u32),
    Text(u32),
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
}

const ANY: Check = Check {
    op: Op::Any,
    kind: NO_KIND,
    others: 0x3F,
};
const NEVER: Check = Check {
    op: Op::Never,
    kind: NO_KIND,
    others: 0,
};

/// The string keywords of a node.
#[derive(Debug)]
struct Text {
    min: u64,
    max: u64,
    patterns: Box<[RegexId]>,
    formats: Box<[Format]>,
}

/// The strings of an `enum` or a `const`.
#[derive(Debug)]
struct Words {
    names: Box<[Box<str>]>,
    index: NameIndex,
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
    min: usize,
    max: usize,
    unique: bool,
    /// Whether verdicts are remembered here, if the schema does that (see [`recursion`]).
    remembers: bool,
    items: Option<Check>,
    /// The node of `items`, when the evaluator has nothing to do for an array of an allowed
    /// length but to evaluate the items against it.
    plain: Option<NodeId>,
    more: Box<[Op]>,
}

/// A member that an [`Object`] lists.
#[derive(Debug)]
struct Member {
    check: Check,
    required: bool,
    /// Its node in `properties`, unless only `required` lists it.
    node: Option<NodeId>,
    /// Whether its check takes a time that only the schema bounds, on a short value.
    bounded: bool,
    /// Whether its nodes lead to a cyclic one (see [`Plan::fits`]).
    deep: bool,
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
struct Object {
    node: NodeId,
    index: NameIndex,
    names: Box<[Box<str>]>,
    /// By the position of the name.
    members: Box<[Member]>,
    /// The positions of the required names.
    required: Box<[u32]>,
    min: usize,
    max: usize,
    /// For a member that neither the table nor a pattern lists.
    extra: Check,
    patterns: Box<[(RegexId, Check)]>,
    /// For each name, from `propertyNames`, unless it rejects none.
    name: Option<Op>,
    /// Which values besides the listed members may be deep.
    deep: Deep,
    /// Whether an unlisted member passes whatever it is.
    open: bool,
    /// Whether verdicts are remembered here, if the schema does that (see [`recursion`]).
    remembers: bool,
    /// What the evaluator needs to have this table evaluate the members with their errors.
    collects: Option<Collects>,
    more: Box<[Op]>,
}

/// What [`Plan::members`] needs beside an [`Object`]'s checks.
#[derive(Debug)]
struct Collects {
    /// Where the keywords on members start and end among those of the node.
    keywords: (usize, usize),
    /// Whether the node's first keyword is a `type` that objects have.
    typed: bool,
    table: Option<PropertiesId>,
    /// How many names `table` has.
    listed: usize,
    /// How many names `required` has, when the walk over `properties` checks it.
    required: Option<usize>,
    closed: bool,
    /// The node for a member that neither the table nor a pattern lists.
    extra: Option<NodeId>,
    /// By the position of the pattern.
    patterns: Box<[NodeId]>,
}

/// The table of a node whose members the plan evaluates for the collect mode.
#[derive(Clone, Copy)]
pub(super) struct Members<'a> {
    object: &'a Object,
    collects: &'a Collects,
}

impl<'a> Members<'a> {
    #[inline]
    fn of(object: &'a Object) -> Option<Self> {
        let collects: &Collects = object.collects.as_ref()?;
        Some(Members { object, collects })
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
enum Rank {
    Unknown,
    Properties,
    Patterns,
    Additional,
}

/// The place of a failed member's errors among those of its object: that of the keyword, then
/// that of the member under it.
type Place = (Rank, usize);

/// The failed members of an object, each with its place and where its errors end.
#[derive(Default)]
struct Failures {
    first: Option<(Place, usize)>,
    more: Vec<(Place, usize)>,
}

impl Failures {
    #[cold]
    fn note(&mut self, place: Place, cx: &Context) {
        let failure: (Place, usize) = (place, cx.errors.len());
        if self.first.is_none() {
            self.first = Some(failure);
        } else {
            self.more.push(failure);
        }
    }

    /// Puts the errors from the `start`th on, those of the failures, in the order of their places.
    #[cold]
    #[inline(never)]
    fn sort(self, start: usize, errors: &mut Vec<ValidationError>) {
        let ends: Vec<(Place, usize)> = self.first.into_iter().chain(self.more).collect();
        if ends.is_sorted_by(|a, b| a.0 <= b.0) {
            return;
        }
        let mut rest: std::vec::IntoIter<ValidationError> = errors.split_off(start).into_iter();
        let mut from: usize = start;
        let mut parts: Vec<(Place, Vec<ValidationError>)> = Vec::with_capacity(ends.len());
        for (place, end) in ends {
            parts.push((place, rest.by_ref().take(end - from).collect()));
            from = end;
        }
        parts.sort_by_key(|(place, _)| *place);
        errors.extend(parts.into_iter().flat_map(|(_, errors)| errors));
    }
}

/// A union whose discriminator (that of the keyword at a position of a node) picks the branch.
#[derive(Debug)]
struct Tagged {
    node: NodeId,
    keyword: u16,
    branches: Box<[Op]>,
    undecided: Op,
}

/// The plan of a [`CompiledSchema`].
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// By node.
    checks: Vec<Check>,
    splits: Vec<Kinds>,
    lists: Vec<Box<[Op]>>,
    texts: Vec<Text>,
    words: Vec<Words>,
    ranges: Vec<Range>,
    arrays: Vec<Array>,
    objects: Vec<Object>,
    tagged: Vec<Tagged>,
    /// By node, the position of its own [`Object`], or [`NO_OBJECT`].
    tables: Vec<u32>,
    /// Whether the collect mode may go from node to node here: not when a dynamic scope is kept,
    /// which [`CompiledSchema::eval`] does.
    direct: bool,
    /// [`Shape::segment`].
    segment: usize,
    /// Whether the schema has a cycle, so that the depth grows with the instance's.
    recursive: bool,
}

/// The nodes the checks of an [`Object`] come from, until every node has its operations.
struct Unlinked {
    object: usize,
    members: Vec<Vec<NodeId>>,
    extra: Option<NodeId>,
    patterns: Vec<NodeId>,
    /// The `propertyNames` node, and the keyword.
    name: Option<(NodeId, Op)>,
}

struct Builder<'a> {
    schema: &'a CompiledSchema,
    plan: Plan,
    kinds: Vec<Option<Kinds>>,
    cyclic: Vec<bool>,
    /// The nodes that may lead to a cyclic one.
    deep: Vec<bool>,
    /// What [`recursion::static_targets`] gives.
    targets: Vec<Vec<(usize, bool)>>,
    /// The node of each [`Array::items`].
    items: Vec<Option<NodeId>>,
    unlinked: Vec<Unlinked>,
}

/// What the keywords of a node ask of each kind of value, while they are read.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts, each found by another keyword"
)]
struct Draft<'a> {
    own: [Vec<Op>; KINDS],
    applied: [Vec<Op>; KINDS],
    text: (u64, u64, Vec<RegexId>, Vec<Format>),
    integer: Option<IntegerSemantics>,
    /// The bounds that fit an `i64`, and whether every numeric keyword is one of them.
    range: (i64, i64),
    numbers: bool,
    exact: bool,
    arrays: bool,
    items: Option<NodeId>,
    item_count: (usize, usize),
    unique: bool,
    objects: bool,
    table: Option<PropertiesId>,
    required: &'a [Box<str>],
    closed: bool,
    extra: Option<NodeId>,
    patterns: &'a [(RegexId, NodeId)],
    name: Option<(NodeId, Op)>,
    member_count: (usize, usize),
    /// The keywords left to the evaluator on arrays and on objects.
    more: [Vec<Op>; 2],
}

impl Draft<'_> {
    fn new() -> Self {
        Draft {
            own: Default::default(),
            applied: Default::default(),
            text: (0, u64::MAX, Vec::new(), Vec::new()),
            integer: None,
            range: (i64::MIN, i64::MAX),
            numbers: false,
            exact: true,
            arrays: false,
            items: None,
            item_count: (0, usize::MAX),
            unique: false,
            objects: false,
            table: None,
            required: &[],
            closed: false,
            extra: None,
            patterns: &[],
            name: None,
            member_count: (0, usize::MAX),
            more: Default::default(),
        }
    }

    /// Adds the operations of a node applied in place.
    fn apply(&mut self, kinds: Kinds) {
        for (ops, op) in self.applied.iter_mut().zip(kinds) {
            ops.push(op);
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

fn count(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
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
    pub(crate) fn build(schema: &CompiledSchema) -> Option<Box<Plan>> {
        let Shape { cyclic, segment }: Shape = recursion::shape(schema)?;
        // A path this long can reach the limit on any instance.
        if 2 * segment > schema.max_depth {
            return None;
        }
        let recursive: bool = cyclic.contains(&true);
        let unplanned: Vec<bool> = unplanned(schema);
        // Most schemas need no look at what leads where.
        let targets: Vec<Vec<(usize, bool)>> = if recursive || unplanned.contains(&true) {
            recursion::static_targets(schema)
        } else {
            vec![Vec::new(); schema.nodes.len()]
        };
        let unplanned: Vec<bool> = recursion::leading_to(&targets, unplanned);
        if unplanned.iter().all(|unplanned| *unplanned) {
            return None;
        }
        // A dynamic reference may lead anywhere.
        let deep: Vec<bool> = recursion::leading_to(
            &targets,
            cyclic
                .iter()
                .zip(&unplanned)
                .map(|(a, b)| *a || *b)
                .collect(),
        );
        let mut builder: Builder<'_> = Builder {
            schema,
            plan: Plan {
                segment,
                direct: !schema.uses_dynamic_scope,
                recursive,
                tables: vec![NO_OBJECT; schema.nodes.len()],
                ..Plan::default()
            },
            kinds: vec![None; schema.nodes.len()],
            deep,
            targets,
            cyclic,
            items: Vec::new(),
            unlinked: Vec::new(),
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
        Some(Box::new(builder.plan))
    }

    /// Whether no evaluation of `instance` against `node` can reach the depth limit, so that the
    /// plan, which keeps no depth, gives the evaluator's verdicts. Only a value for a node that
    /// leads to a cyclic one adds more than the schema's own depth.
    #[inline]
    pub(super) fn fits<I: Instance>(
        &self,
        schema: &CompiledSchema,
        node: NodeId,
        instance: &I,
    ) -> bool {
        // One segment is for the outermost value, and one for a name.
        let segments: usize = schema.max_depth / self.segment;
        segments >= 2 && (!self.recursive || self.nests_within(node, instance, segments - 2))
    }

    /// Whether the values in `instance` for nodes that lead to a cyclic one nest at most `most`
    /// arrays and objects. Looks past the others among the members of `instance` alone.
    #[inline(never)]
    fn nests_within<I: Instance>(&self, node: NodeId, instance: &I, most: usize) -> bool {
        let InstanceRef::Object(members) = instance.view() else {
            return nests_within(instance, most);
        };
        let Some(object) = self
            .objects
            .get(self.tables[node.index()] as usize)
            .filter(|object| object.deep != Deep::Beside)
        else {
            return nests_within(instance, most);
        };
        let is_deep = |name: &str| {
            object
                .index
                .find(name, |position| &object.names[position])
                .map_or(object.deep == Deep::Unlisted, |position| {
                    object.members[position].deep
                })
        };
        most > 0
            && members.iter().all(|(name, value)| {
                is_scalar(value) || !is_deep(name) || nests_within(value, most - 1)
            })
    }
}

/// Whether `value` holds no others.
#[inline(always)]
#[expect(clippy::inline_always, reason = "spares most values a call")]
fn is_scalar<I: Instance>(value: &I) -> bool {
    !matches!(value.view(), InstanceRef::Array(_) | InstanceRef::Object(_))
}

/// Whether `instance` nests at most `most` arrays and objects.
fn nests_within<I: Instance>(instance: &I, most: usize) -> bool {
    match instance.view() {
        InstanceRef::Array(items) => {
            most > 0
                && items
                    .iter()
                    .all(|item| is_scalar(item) || nests_within(item, most - 1))
        }
        InstanceRef::Object(object) => {
            most > 0
                && object
                    .iter()
                    .all(|(_, value)| is_scalar(value) || nests_within(value, most - 1))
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

    fn list(&mut self, ops: Vec<Op>) -> u32 {
        push(&mut self.plan.lists, ops.into_boxed_slice())
    }

    /// The operation that passes when all of `ops` do.
    fn all(&mut self, ops: Vec<Op>) -> Op {
        let mut kept: Vec<Op> = Vec::with_capacity(ops.len());
        for op in ops {
            if op == Op::Never {
                return Op::Never;
            }
            let repeated: bool = kept.iter().take(MOST_COMPARED).any(|other| *other == op);
            if op != Op::Any && !repeated {
                kept.push(op);
            }
        }
        match *kept {
            [] => Op::Any,
            [op] => op,
            _ => Op::All(self.list(kept)),
        }
    }

    /// The operation that passes for the strings `names`.
    fn words(&mut self, mut names: Vec<Box<str>>) -> Op {
        if names.is_empty() {
            return Op::Never;
        }
        names.sort_unstable();
        names.dedup();
        let words: Words = Words {
            index: NameIndex::new(names.iter().map(|name| Some(&**name))),
            names: names.into_boxed_slice(),
        };
        Op::Words(push(&mut self.plan.words, words))
    }

    /// The one list of strings that `ops` amount to, when each is a list of strings and, for a
    /// `oneOf`, no two share one.
    fn merged_words(&mut self, one: bool, ops: &[Op]) -> Option<Op> {
        let mut names: Vec<Box<str>> = Vec::new();
        for op in ops {
            let Op::Words(words) = op else {
                return None;
            };
            let more: &[Box<str>] = &self.plan.words[*words as usize].names;
            if more.len() > MOST_COPIED {
                return None;
            }
            names.extend(more.iter().cloned());
        }
        if one {
            names.sort_unstable();
            if names.windows(2).any(|pair| pair[0] == pair[1]) {
                return None;
            }
        }
        Some(self.words(names))
    }

    /// The operation of an `anyOf`, or a `oneOf` (`one`), for the kind of value its `branches` are
    /// for. `tag` names the keyword when its discriminator picks a branch for that kind.
    fn union(&mut self, one: bool, branches: Vec<Op>, tag: Option<(NodeId, u16)>) -> Op {
        let ops: Vec<Op> = branches
            .iter()
            .copied()
            .filter(|op| *op != Op::Never)
            .collect();
        if !one && ops.contains(&Op::Any) {
            return Op::Any;
        }
        match *ops {
            [] => return Op::Never,
            [op] => return op,
            _ => {}
        }
        if let Some(words) = self.merged_words(one, &ops) {
            return words;
        }
        let list: u32 = self.list(ops);
        let undecided: Op = if one {
            Op::OneOf(list)
        } else {
            Op::AnyOf(list)
        };
        let Some((node, keyword)) = tag else {
            return undecided;
        };
        let tagged: Tagged = Tagged {
            node,
            keyword,
            branches: branches.into_boxed_slice(),
            undecided,
        };
        Op::Tagged(push(&mut self.plan.tagged, tagged))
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
        self.finish(id, draft)
    }

    /// Adds `keyword`, at `index` in the node `id`, to `draft`.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per keyword, so a new one cannot be forgotten"
    )]
    fn keyword<'a>(&mut self, draft: &mut Draft<'a>, id: NodeId, index: u16, keyword: &'a Keyword) {
        let by_evaluator: Op = Op::Keyword(id, index);
        match keyword {
            Keyword::False => draft.own.iter_mut().for_each(|ops| ops.push(Op::Never)),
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
                        draft.own[kind].push(Op::Never);
                    }
                }
            }
            Keyword::Const(value) => {
                self.constants(draft, id, std::slice::from_ref(&value.value));
            }
            Keyword::Enum(list) => {
                let schema: &CompiledSchema = self.schema;
                self.constants(draft, id, &schema.enum_list(*list).values);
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
            Keyword::MinLength(n) => draft.text.0 = draft.text.0.max(*n),
            Keyword::MaxLength(n) => draft.text.1 = draft.text.1.min(*n),
            Keyword::Pattern(pattern) => draft.text.2.push(*pattern),
            Keyword::Format(format) => draft.text.3.push(*format),
            Keyword::Content(_) => draft.own[STRING].push(by_evaluator),
            Keyword::UserFormat(format) => {
                if let FormatCheck::String(_) = self.schema.user_format(*format).check {
                    draft.own[STRING].push(by_evaluator);
                } else {
                    draft.own.iter_mut().for_each(|ops| ops.push(by_evaluator));
                }
            }
            Keyword::Custom(_) => draft.own.iter_mut().for_each(|ops| ops.push(by_evaluator)),
            Keyword::MinItems(n) => {
                draft.arrays = true;
                draft.item_count.0 = draft.item_count.0.max(count(*n));
            }
            Keyword::MaxItems(n) => {
                draft.arrays = true;
                draft.item_count.1 = draft.item_count.1.min(count(*n));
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
                draft.member_count.0 = draft.member_count.0.max(count(*n));
            }
            Keyword::MaxProperties(n) => {
                draft.objects = true;
                draft.member_count.1 = draft.member_count.1.min(count(*n));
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
                    let branches: Vec<Op> = branches.iter().map(|kinds| kinds[kind]).collect();
                    let tag: Option<(NodeId, u16)> = (tagged == Some(kind)).then_some((id, index));
                    draft.applied[kind].push(self.union(one, branches, tag));
                }
            }
            Keyword::Not(node) => {
                let kinds: Kinds = self.kinds(*node).map(|op| match op {
                    Op::Any => Op::Never,
                    Op::Never => Op::Any,
                    _ => Op::Not(self.list(vec![op])),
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
                    let op: Op = match (condition[kind], then[kind], otherwise[kind]) {
                        (Op::Any, then, _) => then,
                        (Op::Never, _, otherwise) => otherwise,
                        (_, Op::Any, Op::Any) => Op::Any,
                        (condition, then, otherwise) => {
                            Op::If(self.list(vec![condition, then, otherwise]))
                        }
                    };
                    draft.applied[kind].push(op);
                }
            }
            Keyword::DynamicRef(_)
            | Keyword::RecursiveRef { .. }
            | Keyword::UnevaluatedProperties(_)
            | Keyword::UnevaluatedItems(_) => {
                debug_assert!(false, "only the evaluator decides a node with {keyword:?}");
                draft.own = std::array::from_fn(|_| vec![Op::Node(id)]);
            }
        }
    }

    /// Adds an `enum` (or a `const`) of `values`.
    fn constants(&mut self, draft: &mut Draft<'_>, id: NodeId, values: &[Value]) {
        for (kind, ops) in draft.own.iter_mut().enumerate() {
            let mut listed = values
                .iter()
                .filter(|value| kind_of(*value) == kind)
                .peekable();
            if listed.peek().is_none() {
                ops.push(Op::Never);
            } else if kind == STRING {
                let names: Vec<Box<str>> =
                    listed.filter_map(Value::as_str).map(Box::from).collect();
                ops.push(self.words(names));
            } else {
                ops.push(Op::Leaf(id));
            }
        }
    }

    /// Makes the operations of the node `id` from what its keywords ask.
    fn finish(&mut self, id: NodeId, mut draft: Draft<'_>) -> Kinds {
        let (min, max, patterns, formats) = std::mem::take(&mut draft.text);
        if min > 0 || max < u64::MAX || !patterns.is_empty() || !formats.is_empty() {
            let text: Text = Text {
                min,
                max,
                patterns: patterns.into_boxed_slice(),
                formats: formats.into_boxed_slice(),
            };
            draft.own[STRING].push(Op::Text(push(&mut self.plan.texts, text)));
        }
        match draft.integer {
            Some(semantics) if draft.numbers && draft.exact => {
                let range: Range = Range {
                    low: draft.range.0,
                    high: draft.range.1,
                    semantics,
                    node: id,
                };
                draft.own[NUMBER].push(Op::Range(push(&mut self.plan.ranges, range)));
            }
            _ if draft.numbers => draft.own[NUMBER].push(Op::Leaf(id)),
            Some(semantics) => draft.own[NUMBER].push(Op::Integer(semantics)),
            None => {}
        }
        let remembers: bool = self.cyclic[id.index()];
        if draft.arrays && !draft.own[ARRAY].contains(&Op::Never) {
            let array: Array = Array {
                node: id,
                min: draft.item_count.0,
                max: draft.item_count.1,
                unique: draft.unique,
                remembers,
                items: None,
                plain: draft.items.filter(|_| {
                    self.schema
                        .node(id)
                        .keywords
                        .iter()
                        .all(|keyword| match keyword {
                            Keyword::Type { types, .. } => types.contains(JsonType::Array),
                            Keyword::MinItems(_) | Keyword::MaxItems(_) => true,
                            Keyword::Items { keyword, .. } => *keyword == Kw::Items,
                            _ => false,
                        })
                }),
                more: std::mem::take(&mut draft.more[0]).into_boxed_slice(),
            };
            self.items.push(draft.items);
            draft.own[ARRAY].push(Op::Array(push(&mut self.plan.arrays, array)));
        }
        if draft.objects && !draft.own[OBJECT].contains(&Op::Never) {
            let object: Op = self.object(id, &mut draft, remembers);
            draft.own[OBJECT].push(object);
        }
        let mut kinds: Kinds = [Op::Any; KINDS];
        for (kind, (mut own, applied)) in draft.own.into_iter().zip(draft.applied).enumerate() {
            own.extend(applied);
            kinds[kind] = self.all(own);
        }
        kinds
    }

    /// The operation of the node `id` on an object.
    fn object(&mut self, id: NodeId, draft: &mut Draft<'_>, remembers: bool) -> Op {
        let schema: &CompiledSchema = self.schema;
        // Each name with its node and whether it is required.
        let mut listed: Vec<(&str, Option<NodeId>, bool)> = Vec::new();
        if let Some(table) = draft.table {
            listed.extend(
                schema.properties[table.index()]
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
        let mut members: Vec<Member> = Vec::with_capacity(listed.len());
        let mut nodes: Vec<Vec<NodeId>> = Vec::with_capacity(listed.len());
        for (name, node, required) in &listed {
            let mut applied: Vec<NodeId> = node.iter().copied().collect();
            for (pattern, target) in draft.patterns {
                if schema.pattern(*pattern).is_match(name) == Some(true) {
                    applied.push(*target);
                }
            }
            let mut check: Check = ANY;
            if applied.is_empty() {
                if draft.closed {
                    check = NEVER;
                }
                applied.extend(draft.extra);
            }
            members.push(Member {
                check,
                required: *required,
                node: *node,
                bounded: applied
                    .iter()
                    .all(|node| schema.nodes[node.index()].bounded),
                deep: applied.iter().any(|node| self.deep[node.index()]),
            });
            nodes.push(applied);
        }
        let nodes_are_single: bool = listed
            .iter()
            .zip(&nodes)
            .all(|((_, node, _), nodes)| node.is_none() || nodes.len() == 1);
        // A member under both `properties` and a pattern has two nodes and one check: only the
        // evaluator tells their errors apart.
        let collects: Option<Collects> = if nodes_are_single {
            self.collects(id, draft)
        } else {
            None
        };
        self.unlinked.push(Unlinked {
            object: self.plan.objects.len(),
            members: nodes,
            extra: draft.extra,
            patterns: draft.patterns.iter().map(|(_, node)| *node).collect(),
            name: draft.name,
        });
        let names: Box<[Box<str>]> = listed.iter().map(|(name, ..)| Box::from(*name)).collect();
        // No name repeats, so a closed object has no more members than names.
        let most: usize = if draft.closed && draft.patterns.is_empty() {
            names.len()
        } else {
            usize::MAX
        };
        let object: Object = Object {
            node: id,
            index: NameIndex::new(names.iter().map(|name| Some(&**name))),
            names,
            required: members
                .iter()
                .enumerate()
                .filter(|(_, member)| member.required)
                .map(|(index, _)| position(index))
                .collect(),
            min: draft.member_count.0.max(draft.required.len()),
            max: draft.member_count.1.min(most),
            members: members.into_boxed_slice(),
            extra: if draft.closed { NEVER } else { ANY },
            patterns: draft
                .patterns
                .iter()
                .map(|(pattern, _)| (*pattern, ANY))
                .collect(),
            name: None,
            deep: self.deep(id, draft),
            open: !draft.closed && draft.extra.is_none() && draft.patterns.is_empty(),
            remembers,
            collects,
            more: std::mem::take(&mut draft.more[1]).into_boxed_slice(),
        };
        let position: u32 = push(&mut self.plan.objects, object);
        self.plan.tables[id.index()] = position;
        Op::Object(position)
    }

    /// [`Object::deep`] of the node `id`.
    fn deep(&self, id: NodeId, draft: &Draft<'_>) -> Deep {
        let mut unlisted = draft
            .patterns
            .iter()
            .map(|(_, node)| *node)
            .chain(draft.extra);
        if self.targets[id.index()]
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

    /// What the collect mode needs of the node `id`; `None` when no keyword is about its members.
    fn collects(&self, id: NodeId, draft: &Draft<'_>) -> Option<Collects> {
        let keywords: &[Keyword] = &self.schema.node(id).keywords;
        // They are compiled one after the other.
        let first: usize = keywords.iter().position(Keyword::checks_members)?;
        let last: usize = keywords.iter().rposition(Keyword::checks_members)?;
        // What the walk checks of `required` needs no keyword before it.
        let first: usize = match keywords[..first].last() {
            Some(Keyword::Required(required)) if required.in_walk => first - 1,
            _ => first,
        };
        let table: Option<&PropertyTable> = draft.table.map(|id| self.schema.property_table(id));
        Some(Collects {
            keywords: (first, last + 1),
            typed: matches!(
                keywords.first(),
                Some(Keyword::Type { types, .. }) if types.contains(JsonType::Object)
            ),
            table: draft.table,
            listed: table.map_or(0, PropertyTable::len),
            required: table
                .and_then(PropertyTable::required)
                .map(|required| required.sorted.len()),
            closed: draft.closed,
            extra: draft.extra,
            patterns: draft.patterns.iter().map(|(_, node)| *node).collect(),
        })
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
        for (array, node) in std::mem::take(&mut self.items).into_iter().enumerate() {
            self.plan.arrays[array].items = node.map(|node| self.plan.checks[node.index()]);
        }
        for unlinked in std::mem::take(&mut self.unlinked) {
            for (index, nodes) in unlinked.members.iter().enumerate() {
                let check: Check = match **nodes {
                    [] => continue,
                    [node] => self.plan.checks[node.index()],
                    _ => {
                        let applied: Vec<Kinds> =
                            nodes.iter().map(|node| self.kinds(*node)).collect();
                        let kinds: Kinds = std::array::from_fn(|kind| {
                            self.all(applied.iter().map(|kinds| kinds[kind]).collect())
                        });
                        self.check(kinds)
                    }
                };
                self.plan.objects[unlinked.object].members[index].check = check;
            }
            let object: &mut Object = &mut self.plan.objects[unlinked.object];
            if let Some(node) = unlinked.extra {
                object.extra = self.plan.checks[node.index()];
            }
            for ((_, check), node) in object.patterns.iter_mut().zip(&unlinked.patterns) {
                *check = self.plan.checks[node.index()];
            }
            if let Some((node, by_evaluator)) = unlinked.name {
                let op: Op = self.kinds(node)[STRING];
                if self.is_text(op) {
                    self.plan.objects[unlinked.object].name = Some(op).filter(|op| *op != Op::Any);
                } else {
                    let object: &mut Object = &mut self.plan.objects[unlinked.object];
                    let mut more: Vec<Op> = std::mem::take(&mut object.more).into_vec();
                    more.push(by_evaluator);
                    object.more = more.into_boxed_slice();
                }
            }
        }
    }

    /// Whether [`Plan::text`] knows `op`.
    fn is_text(&self, op: Op) -> bool {
        match op {
            Op::Any | Op::Never | Op::Text(_) | Op::Words(_) => true,
            Op::All(list) | Op::AnyOf(list) | Op::OneOf(list) | Op::Not(list) => self.plan.lists
                [list as usize]
                .iter()
                .all(|op| self.is_text(*op)),
            _ => false,
        }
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
            Op::Text(_) | Op::Words(_) => match instance.view() {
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
            Op::All(list) => self.lists[list as usize]
                .iter()
                .all(|op| self.run(schema, *op, instance, cx)),
            Op::AnyOf(list) => self.lists[list as usize]
                .iter()
                .any(|op| self.run(schema, *op, instance, cx)),
            Op::OneOf(list) => {
                let mut passed: bool = false;
                for op in &self.lists[list as usize] {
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
            Op::Not(list) => !self.run(schema, self.lists[list as usize][0], instance, cx),
            Op::If(list) => {
                let ops: &[Op] = &self.lists[list as usize];
                let passed: bool = self.run(schema, ops[0], instance, cx);
                self.run(schema, ops[if passed { 1 } else { 2 }], instance, cx)
            }
            Op::Tagged(tagged) => {
                let tagged: &Tagged = &self.tagged[tagged as usize];
                match Self::pick(schema, tagged, instance) {
                    Pick::Branch(branch) => self.run(schema, tagged.branches[branch], instance, cx),
                    Pick::NoBranch => false,
                    Pick::Undecided => self.run(schema, tagged.undecided, instance, cx),
                }
            }
        }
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
            Op::Words(words) => {
                let words: &Words = &self.words[words as usize];
                words.index.find(text, |i| &words.names[i]).is_some()
            }
            Op::Text(checks) => {
                let checks: &Text = &self.texts[checks as usize];
                let bytes: u64 = text.len() as u64;
                // A code point takes one to four bytes.
                let decided: bool = bytes <= checks.max && bytes.div_ceil(4) >= checks.min;
                (decided
                    || bytes >= checks.min
                        && (checks.min..=checks.max).contains(&(text.chars().count() as u64)))
                    && checks
                        .patterns
                        .iter()
                        .all(|pattern| schema.pattern(*pattern).is_match(text) == Some(true))
                    && checks.formats.iter().all(|format| format.is_valid(text))
            }
            Op::All(list) => self.lists[list as usize]
                .iter()
                .all(|op| self.text(schema, *op, text)),
            Op::AnyOf(list) => self.lists[list as usize]
                .iter()
                .any(|op| self.text(schema, *op, text)),
            Op::OneOf(list) => {
                let passed: usize = self.lists[list as usize]
                    .iter()
                    .filter(|op| self.text(schema, **op, text))
                    .count();
                passed == 1
            }
            Op::Not(list) => !self.text(schema, self.lists[list as usize][0], text),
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
        (array.min..=array.max).contains(&items.len())
            && array
                .items
                .as_ref()
                .is_none_or(|check| items.iter().all(|item| self.check(schema, check, item, cx)))
            && (!array.unique || first_duplicate(items).is_none())
            && array
                .more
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
        if !(object.min..=object.max).contains(&count) {
            return false;
        }
        // Looking each name up in a sorted map takes longer than a step of the walk.
        let by_name: bool = object.open
            && object.name.is_none()
            && if <I::Object as InstanceObject<I>>::SORTED_KEYS {
                2 * object.names.len() <= count + 1
            } else {
                object.names.len() <= count
            };
        let valid: bool = if by_name {
            self.by_name::<I>(schema, object, members, cx)
        } else {
            self.walk::<I>(schema, object, members, cx)
        };
        valid
            && object
                .more
                .iter()
                .all(|op| self.run(schema, *op, instance, cx))
    }

    /// Whether `members` has every required name. While one may be missing, no member is checked
    /// that may take long: a union whose branches require different names would else walk the
    /// members of every branch at every level. Such members wait, and this is asked when too many
    /// do.
    #[inline(never)]
    fn has_required<I: Instance>(object: &Object, members: &I::Object) -> bool {
        object
            .required
            .iter()
            .all(|position| members.contains_key(&object.names[*position as usize]))
    }

    /// Checks the members that `object` lists, each looked up by its name.
    #[inline]
    fn by_name<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        members: &I::Object,
        cx: &mut Context,
    ) -> bool {
        let mut missing: usize = object.required.len();
        let mut late: Late<'_, I> = Late::new();
        for (name, member) in object.names.iter().zip(&object.members) {
            let Some(value) = members.get(name) else {
                if member.required {
                    return false;
                }
                continue;
            };
            missing -= usize::from(member.required);
            if missing != 0 && !(member.bounded && is_short(value)) {
                if late.hold(&member.check, value) {
                    continue;
                }
                if !late.found && !Self::has_required::<I>(object, members) {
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
        object: &Object,
        members: &I::Object,
        cx: &mut Context,
    ) -> bool {
        let mut missing: usize = object.required.len();
        let mut late: Late<'_, I> = Late::new();
        // Members mostly come in the order of the names.
        let mut next: usize = 0;
        for (name, value) in members.iter() {
            if let Some(op) = object.name
                && !self.text(schema, op, name)
            {
                return false;
            }
            let found: Option<usize> = object
                .index
                .find_near(name, next, |position| &object.names[position]);
            let Some(position) = found else {
                if object.open {
                    continue;
                }
                let bounded: bool = object.patterns.is_empty() && object.extra.kind == NO_KIND;
                if missing != 0 && !bounded && !late.found {
                    if !Self::has_required::<I>(object, members) {
                        return false;
                    }
                    late.found = true;
                }
                if !self.unlisted(schema, object, name, value, cx) {
                    return false;
                }
                continue;
            };
            let member: &Member = &object.members[position];
            next = position + 1;
            missing -= usize::from(member.required);
            if missing != 0 && !(member.bounded && is_short(value)) {
                if late.hold(&member.check, value) {
                    continue;
                }
                if !late.found && !Self::has_required::<I>(object, members) {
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

    /// Checks a member that the table does not list.
    #[inline]
    fn unlisted<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        name: &str,
        value: &I,
        cx: &mut Context,
    ) -> bool {
        let mut matched: bool = false;
        for (pattern, check) in &object.patterns {
            if schema.pattern(*pattern).is_match(name) == Some(true) {
                matched = true;
                if !self.check(schema, check, value, cx) {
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
        Members { collects, .. }: Members<'_>,
        keywords: &'k [Keyword],
    ) -> (&'k [Keyword], &'k [Keyword]) {
        let (first, last): (usize, usize) = collects.keywords;
        (
            &keywords[usize::from(collects.typed)..first],
            &keywords[last..],
        )
    }

    /// Whether `keyword`, one of [`Plan::around`], is known to pass: a `propertyNames` that every
    /// name passes.
    #[inline]
    pub(super) fn passes<I: Instance>(
        &self,
        schema: &CompiledSchema,
        Members { object, .. }: Members<'_>,
        keyword: &Keyword,
        members: &I::Object,
    ) -> bool {
        matches!(keyword, Keyword::PropertyNames(_))
            && object
                .name
                .is_some_and(|op| members.iter().all(|(name, _)| self.text(schema, op, name)))
    }

    /// The table of node `id`, when it has one that [`Plan::members`] can take.
    #[inline]
    pub(super) fn table(&self, id: NodeId) -> Option<Members<'_>> {
        Members::of(self.objects.get(self.tables[id.index()] as usize)?)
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
        Members { object, collects }: Members<'_>,
        members: &I::Object,
        at: At<'_, '_, I>,
        cx: &mut Context,
    ) -> bool {
        let start: usize = cx.errors.len();
        let mut failures: Failures = Failures::default();
        let mut present: usize = 0;
        let via: Via<'_> = Via::Member(Kw::Properties);
        if object.open && schema.looks_names_up::<I>(collects.listed, members) {
            for (position, (name, member)) in object.names.iter().zip(&object.members).enumerate() {
                let Some(node) = member.node else { continue };
                let Some(value) = members.get(name) else {
                    continue;
                };
                present += usize::from(member.required);
                if !self.member(
                    schema,
                    (&member.check, node),
                    value,
                    (at.location, name, via),
                    cx,
                ) {
                    failures.note((Rank::Properties, position), cx);
                }
            }
        } else {
            let mut next: usize = 0;
            for (index, (name, value)) in members.iter().enumerate() {
                let found: Option<usize> = object
                    .index
                    .find_near(name, next, |position| &object.names[position]);
                if let Some(position) = found {
                    let member: &Member = &object.members[position];
                    next = position + 1;
                    present += usize::from(member.required);
                    if let Some(node) = member.node {
                        let step: (&Location<'_>, &str, Via<'_>) = (at.location, name, via);
                        if !self.member(schema, (&member.check, node), value, step, cx) {
                            let by_name: bool =
                                schema.looks_names_up::<I>(collects.listed, members);
                            let order: usize = if by_name { position } else { index };
                            failures.note((Rank::Properties, order), cx);
                        }
                        continue;
                    }
                }
                if object.open {
                    continue;
                }
                let mut matched: bool = false;
                for ((pattern, check), node) in object.patterns.iter().zip(&collects.patterns) {
                    if schema.pattern(*pattern).is_match(name) == Some(true) {
                        matched = true;
                        let step: (&Location<'_>, &str, Via<'_>) =
                            (at.location, name, Via::Pattern(*pattern));
                        if !self.member(schema, (check, *node), value, step, cx) {
                            failures.note((Rank::Patterns, index), cx);
                        }
                    }
                }
                if matched {
                } else if collects.closed {
                    schema.unknown_member::<Collect>(at.location, name, cx);
                    failures.note((Rank::Unknown, index), cx);
                } else if let Some(node) = collects.extra {
                    let step: (&Location<'_>, &str, Via<'_>) =
                        (at.location, name, Via::Keyword(Kw::AdditionalProperties));
                    if !self.member(schema, (&object.extra, node), value, step, cx) {
                        failures.note((Rank::Additional, index), cx);
                    }
                }
            }
        }
        let valid: bool = failures.first.is_none();
        if !failures.more.is_empty() {
            failures.sort(start, &mut cx.errors);
        }
        if collects
            .required
            .is_some_and(|required| present != required)
            && let Some(table) = collects.table
            && let Some(required) = schema.property_table(table).required()
        {
            schema.missing_first::<Collect, _>(required, members, at, cx, start);
            return false;
        }
        valid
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
            Op::Integer(_) | Op::Range(_) | Op::Text(_) | Op::Words(_) | Op::Leaf(_) => {
                Ok(self.run(schema, op, value, cx))
            }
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
        if schema.remembers {
            if cx.remembers() && schema.node(node).remembers {
                return schema.eval::<Collect, _>(node, value, location, cx, None);
            }
            CompiledSchema::count(1 + size(value), cx);
        }
        let target: Option<NodeId> = match op {
            Op::Object(object) if self.direct => Some(self.objects[object as usize].node),
            Op::Array(array) if self.direct => Some(self.arrays[array as usize].node),
            Op::AnyOf(_) | Op::OneOf(_) | Op::Tagged(_) if cx.guard.is_none() => {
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
                if let Some(valid) = self.own(schema, (op, node), value, location, cx) {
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
                    value,
                    &location.referred(to, keyword),
                    cx,
                )
            {
                return valid;
            }
        }
        schema.eval::<Collect, _>(node, value, location, cx, None)
    }

    /// [`Plan::container`] for the node that `op` was compiled from; `None` leaves it to the
    /// evaluator.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "one frame per level of the instance")]
    fn own<I: Instance>(
        &self,
        schema: &CompiledSchema,
        (op, node): (Op, NodeId),
        value: &I,
        location: &Location<'_>,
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
                Some(schema.keywords_planned((self, table), schema.node(node), members, at, cx))
            }
            (Op::Array(array), InstanceRef::Array(items)) => {
                let array: &Array = &self.arrays[array as usize];
                let (check, node): (&Check, NodeId) = (array.items.as_ref()?, array.plain?);
                if !(array.min..=array.max).contains(&items.len()) {
                    return None;
                }
                #[cfg(test)]
                NODES.with(|count| count.set(count.get() + 1));
                let mut valid: bool = true;
                for (index, item) in items.iter().enumerate() {
                    valid &= self.item(schema, (check, node), item, (location, index), cx);
                }
                Some(valid)
            }
            _ => None,
        }
    }
}
