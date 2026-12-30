//! Prototype (issue 143): a compiled plan of checks specialised per schema node and per JSON type.
//!
//! Every node becomes six operations, one per JSON type, with everything the type decides settled
//! at compile time: references and `allOf` are spliced in, union branches that cannot accept the
//! type are dropped, and a check that needs no subschema visit sits inside the member table of its
//! parent. Keywords the plan does not know fall back to the evaluator, node by node.
//!
//! A plan only says valid or not. It gives up (and the evaluator decides) when a recursive schema
//! nests too deeply or repeats too much work.

use super::compiled::{CompiledSchema, Discriminator, Keyword, NodeId, Pick, RegexId};
use super::eval::first_duplicate;
use super::instance::{Instance, InstanceObject, InstanceRef};
use super::name_index::NameIndex;
use super::format::Format;
use crate::json_schema::{IntegerSemantics, JsonType};
use crate::number;
use serde_json::Value;

const NUMBER: usize = 2;
const STRING: usize = 3;
const ARRAY: usize = 4;
const OBJECT: usize = 5;
/// [`Check::kind`]: only `others` decides.
const NO_KIND: u8 = 7;
/// [`Check::kind`]: the operation of each type is in [`Plan::splits`].
const SPLIT: u8 = 8;

/// The work after which a plan of a schema that can repeat itself gives up.
const MOST_WORK: u64 = 4096;

/// What decides a value whose type is known.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Any,
    Never,
    Integer(IntegerSemantics),
    Range(u32),
    Text(u32),
    Words(u32),
    /// The leaf keywords of a node, as the evaluator checks them.
    Own(NodeId),
    Array(u32),
    Object(u32),
    All(u32),
    AnyOf(u32),
    OneOf(u32),
    Not(u32),
    Chain(u32),
    Tagged(u32),
    /// The whole node, by the evaluator.
    Eval(NodeId),
}

type Kinds = [Op; 6];

/// A node seen from its parent: one operation at most, for the values of one type.
#[derive(Debug, Clone, Copy)]
struct Check {
    op: Op,
    kind: u8,
    /// The other types that pass outright, a bit each.
    others: u8,
}

#[derive(Debug)]
struct Text {
    min: u64,
    max: u64,
    patterns: Box<[RegexId]>,
    formats: Box<[Format]>,
}

#[derive(Debug)]
struct Words {
    names: Box<[Box<str>]>,
    index: NameIndex,
}

#[derive(Debug)]
struct Range {
    low: i64,
    high: i64,
    semantics: IntegerSemantics,
    node: NodeId,
}

#[derive(Debug)]
struct Array {
    min: usize,
    max: usize,
    unique: bool,
    counted: bool,
    item: Check,
    item_node: Option<NodeId>,
}

#[derive(Debug)]
struct Member {
    check: Check,
    required: bool,
}

#[derive(Debug)]
struct Object {
    index: NameIndex,
    members: Box<[Member]>,
    names: Box<[Box<str>]>,
    required: usize,
    /// The required names' positions, looked up before the walk; only of a counted object.
    first: Box<[u32]>,
    min: usize,
    max: usize,
    /// Members the table does not list.
    extra: Check,
    patterns: Box<[(RegexId, Check)]>,
    name: Op,
    /// Whether an unlisted member passes whatever it is.
    open: bool,
    counted: bool,
}

/// The nodes an [`Object`]'s checks come from, until every node has its operations.
struct Unlinked {
    object: usize,
    members: Vec<Vec<NodeId>>,
    extra: Option<NodeId>,
    patterns: Vec<NodeId>,
    name: Option<NodeId>,
}

#[derive(Debug)]
struct Chain {
    arms: Box<[(Op, Op)]>,
    otherwise: Op,
}

#[derive(Debug)]
struct Tagged {
    tag: Discriminator,
    branches: Box<[Op]>,
    undecided: Op,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    texts: Vec<Text>,
    words: Vec<Words>,
    ranges: Vec<Range>,
    arrays: Vec<Array>,
    objects: Vec<Object>,
    lists: Vec<Box<[Op]>>,
    chains: Vec<Chain>,
    tagged: Vec<Tagged>,
    splits: Vec<Kinds>,
    root: Option<Check>,
    /// The most evaluator levels between two counted objects or arrays.
    segment: usize,
    /// Whether the schema can repeat work, so that it is counted.
    counts: bool,
    off: u32,
}

struct State {
    depth: usize,
    work: u64,
    gave_up: bool,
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

fn id(length: usize) -> u32 {
    u32::try_from(length).unwrap_or(u32::MAX)
}

/// Marks the nodes on a cycle (and between two), or `None` when a cycle stays at one value.
/// Also gives the longest path that enters no such node through a member or an item.
fn shape(edges: &[Vec<(usize, bool)>]) -> Option<(Vec<bool>, usize)> {
    fn strip(edges: &[Vec<(usize, bool)>], keep: impl Fn(usize, usize, bool) -> bool) -> (Vec<bool>, Vec<usize>) {
        // Kahn: what is left has a cycle above it.
        let mut incoming: Vec<usize> = vec![0; edges.len()];
        for (from, targets) in edges.iter().enumerate() {
            for (to, child) in targets {
                if keep(from, *to, *child) {
                    incoming[*to] += 1;
                }
            }
        }
        let mut longest: Vec<usize> = vec![1; edges.len()];
        let mut ready: Vec<usize> = (0..edges.len()).filter(|i| incoming[*i] == 0).collect();
        let mut left: Vec<bool> = vec![true; edges.len()];
        while let Some(from) = ready.pop() {
            left[from] = false;
            for (to, child) in &edges[from] {
                if keep(from, *to, *child) {
                    longest[*to] = longest[*to].max(longest[from] + 1);
                    incoming[*to] -= 1;
                    if incoming[*to] == 0 {
                        ready.push(*to);
                    }
                }
            }
        }
        (left, longest)
    }
    let (left, _) = strip(edges, |_, _, child| !child);
    if left.contains(&true) {
        return None;
    }
    let (below, _) = strip(edges, |_, _, _| true);
    let mut reversed: Vec<Vec<(usize, bool)>> = vec![Vec::new(); edges.len()];
    for (from, targets) in edges.iter().enumerate() {
        for (to, child) in targets {
            reversed[*to].push((from, *child));
        }
    }
    let (above, _) = strip(&reversed, |_, _, _| true);
    let cyclic: Vec<bool> = below.iter().zip(&above).map(|(a, b)| *a && *b).collect();
    let (_, longest) = strip(edges, |_, to, child| !(child && cyclic[to]));
    Some((cyclic, longest.into_iter().max().unwrap_or(1)))
}

struct Builder<'a> {
    schema: &'a CompiledSchema,
    plan: Plan,
    kinds: Vec<Option<Kinds>>,
    cyclic: Vec<bool>,
    unlinked: Vec<Unlinked>,
    failed: bool,
}

impl Plan {
    pub(crate) fn build(schema: &CompiledSchema) -> Option<Box<Plan>> {
        let off: u32 = std::env::var("PLAN_OFF")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if off == u32::MAX || schema.uses_dynamic_scope {
            return None;
        }
        let edges: Vec<Vec<(usize, bool)>> = super::recursion::plan_edges(schema);
        let (cyclic, segment): (Vec<bool>, usize) = shape(&edges)?;
        if segment + 1 > schema.max_depth {
            return None;
        }
        let mut builder: Builder<'_> = Builder {
            schema,
            plan: Plan {
                segment,
                counts: schema.remembers,
                off,
                ..Plan::default()
            },
            kinds: vec![None; schema.nodes.len()],
            cyclic,
            unlinked: Vec::new(),
            failed: false,
        };
        for index in 0..schema.nodes.len() {
            builder.kinds(NodeId::from_index(index));
        }
        builder.link();
        if builder.failed {
            return None;
        }
        builder.plan.root = Some(builder.check(schema.root));
        Some(Box::new(builder.plan))
    }
}

impl Builder<'_> {
    /// The operations of `node`. In-place loops were ruled out, so this ends.
    fn kinds(&mut self, node: NodeId) -> Kinds {
        if let Some(kinds) = self.kinds[node.index()] {
            return kinds;
        }
        let kinds: Kinds = self.node(node).unwrap_or_else(|| {
            self.failed |= self.cyclic[node.index()];
            [Op::Eval(node); 6]
        });
        self.kinds[node.index()] = Some(kinds);
        kinds
    }

    fn list(&mut self, ops: Vec<Op>) -> u32 {
        self.plan.lists.push(ops.into_boxed_slice());
        id(self.plan.lists.len() - 1)
    }

    fn all(&mut self, mut ops: Vec<Op>) -> Op {
        if ops.contains(&Op::Never) {
            return Op::Never;
        }
        ops.retain(|op| *op != Op::Any);
        let mut seen: Vec<Op> = Vec::new();
        ops.retain(|op| {
            let new: bool = !seen.contains(op);
            seen.push(*op);
            new
        });
        match *ops {
            [] => Op::Any,
            [op] => op,
            _ => Op::All(self.list(ops)),
        }
    }

    fn words(&mut self, names: Vec<Box<str>>) -> Op {
        if names.is_empty() {
            return Op::Never;
        }
        self.plan.words.push(Words {
            index: NameIndex::new(names.iter().map(|name| Some(&**name))),
            names: names.into_boxed_slice(),
        });
        Op::Words(id(self.plan.words.len() - 1))
    }

    /// One list of the strings of `ops`, when each is a list of strings and, for `disjoint`, no
    /// two share one.
    fn merged(&mut self, ops: &[Op], disjoint: bool) -> Option<Op> {
        let mut names: Vec<Box<str>> = Vec::new();
        for op in ops {
            let Op::Words(words) = op else { return None };
            names.extend(self.plan.words[*words as usize].names.iter().cloned());
        }
        let count: usize = names.len();
        names.sort_unstable();
        names.dedup();
        if disjoint && names.len() != count {
            return None;
        }
        Some(self.words(names))
    }

    fn union(&mut self, one: bool, branches: Vec<Op>, tag: Option<&Discriminator>) -> Op {
        let tagged: Option<&Discriminator> = tag.filter(|_| self.plan.off & 4 == 0);
        let mut ops: Vec<Op> = branches.clone();
        if self.plan.off & 4 == 0 {
            ops.retain(|op| *op != Op::Never);
            if !one && ops.contains(&Op::Any) {
                return Op::Any;
            }
            match *ops {
                [] => return Op::Never,
                [op] => return op,
                _ => {}
            }
            if let Some(words) = self.merged(&ops, one) {
                return words;
            }
        }
        let list: u32 = self.list(ops);
        let undecided: Op = if one { Op::OneOf(list) } else { Op::AnyOf(list) };
        if let Some(tag) = tagged {
            self.plan.tagged.push(Tagged {
                tag: Discriminator {
                    property: tag.property.clone(),
                    values: tag.values.clone(),
                },
                branches: branches.into_boxed_slice(),
                undecided,
            });
            return Op::Tagged(id(self.plan.tagged.len() - 1));
        }
        undecided
    }

    fn strings_of(&self, value: &[Value]) -> Vec<Box<str>> {
        let mut names: Vec<Box<str>> = value.iter().filter_map(Value::as_str).map(Box::from).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// `None` when the evaluator must decide the node.
    #[expect(clippy::too_many_lines, reason = "prototype")]
    fn node(&mut self, id_: NodeId) -> Option<Kinds> {
        let schema: &CompiledSchema = self.schema;
        let node = &schema.nodes[id_.index()];
        if node.has_unevaluated {
            return None;
        }
        let mut own: [Vec<Op>; 6] = Default::default();
        let mut applied: [Vec<Op>; 6] = Default::default();
        let mut text: Text = Text {
            min: 0,
            max: u64::MAX,
            patterns: Box::new([]),
            formats: Box::new([]),
        };
        let mut patterns: Vec<RegexId> = Vec::new();
        let mut formats: Vec<Format> = Vec::new();
        let (mut low, mut high): (i64, i64) = (i64::MIN, i64::MAX);
        let (mut numbers, mut exact): (bool, bool) = (false, true);
        let mut integer: Option<IntegerSemantics> = None;
        let mut array: Array = Array {
            min: 0,
            max: usize::MAX,
            unique: false,
            counted: self.cyclic[id_.index()],
            item: ANY,
            item_node: None,
        };
        let mut arrays: bool = false;
        let mut objects: bool = false;
        let mut table: Option<u32> = None;
        let mut required: &[Box<str>] = &[];
        let mut closed: bool = false;
        let mut extra: Option<NodeId> = None;
        let mut by_pattern: &[(RegexId, NodeId)] = &[];
        let mut name: Option<NodeId> = None;
        let (mut fewest, mut most): (usize, usize) = (0, usize::MAX);
        let size = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        for keyword in &node.keywords {
            match keyword {
                Keyword::False => own.iter_mut().for_each(|ops| ops.push(Op::Never)),
                Keyword::Type {
                    types,
                    integer_semantics,
                } => {
                    for (kind, ty) in [
                        JsonType::Null,
                        JsonType::Boolean,
                        JsonType::Number,
                        JsonType::String,
                        JsonType::Array,
                        JsonType::Object,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if types.contains(ty) {
                        } else if kind == NUMBER && types.contains(JsonType::Integer) {
                            integer = Some(*integer_semantics);
                        } else {
                            own[kind].push(Op::Never);
                        }
                    }
                }
                Keyword::Const(_) | Keyword::Enum(_) => {
                    let values: &[Value] = match keyword {
                        Keyword::Const(value) => std::slice::from_ref(&value.value),
                        Keyword::Enum(list) => &schema.enum_list(*list).values,
                        _ => &[],
                    };
                    for (kind, ops) in own.iter_mut().enumerate() {
                        let any: bool = values.iter().any(|value| kind_of(value) == kind);
                        match kind {
                            STRING => {
                                let names = self.strings_of(values);
                                ops.push(self.words(names));
                            }
                            0 if any => {}
                            1 if values.contains(&Value::Bool(true))
                                && values.contains(&Value::Bool(false)) => {}
                            _ if any => ops.push(Op::Own(id_)),
                            _ => ops.push(Op::Never),
                        }
                    }
                }
                Keyword::Minimum(n) => match n.as_i64() {
                    Some(n) => (numbers, low) = (true, low.max(n)),
                    None => (numbers, exact) = (true, false),
                },
                Keyword::Maximum(n) => match n.as_i64() {
                    Some(n) => (numbers, high) = (true, high.min(n)),
                    None => (numbers, exact) = (true, false),
                },
                Keyword::ExclusiveMinimum(_)
                | Keyword::ExclusiveMaximum(_)
                | Keyword::MultipleOf(_) => (numbers, exact) = (true, false),
                Keyword::MinLength(n) => text.min = text.min.max(*n),
                Keyword::MaxLength(n) => text.max = text.max.min(*n),
                Keyword::Pattern(pattern) => {
                    if schema.pattern(*pattern).may_exceed_limit() {
                        return None;
                    }
                    patterns.push(*pattern);
                }
                Keyword::Format(format) => formats.push(*format),
                Keyword::UserFormat(_) | Keyword::Custom(_) => {
                    own.iter_mut().for_each(|ops| ops.push(Op::Own(id_)));
                }
                Keyword::MinItems(n) => (arrays, array.min) = (true, size(*n)),
                Keyword::MaxItems(n) => (arrays, array.max) = (true, size(*n)),
                Keyword::UniqueItems => (arrays, array.unique) = (true, true),
                Keyword::Items { node, .. } => (arrays, array.item_node) = (true, Some(*node)),
                Keyword::Required(names) => (objects, required) = (true, &names.sorted),
                Keyword::MinProperties(n) => (objects, fewest) = (true, size(*n)),
                Keyword::MaxProperties(n) => (objects, most) = (true, size(*n)),
                Keyword::Properties(list) => (objects, table) = (true, Some(list.index() as u32)),
                Keyword::ClosedProperties(list) => {
                    (objects, table, closed) = (true, Some(list.index() as u32), true);
                }
                Keyword::NoAdditionalProperties(_) => (objects, closed) = (true, true),
                Keyword::AdditionalProperties { node, .. } => {
                    (objects, extra) = (true, Some(*node));
                }
                Keyword::PatternProperties(list) => {
                    if list.iter().any(|(p, _)| schema.pattern(*p).may_exceed_limit()) {
                        return None;
                    }
                    (objects, by_pattern) = (true, list);
                }
                Keyword::PropertyNames(node) => (objects, name) = (true, Some(*node)),
                Keyword::Ref { target, .. } => {
                    for (kind, op) in self.kinds(*target).into_iter().enumerate() {
                        applied[kind].push(op);
                    }
                }
                Keyword::AllOf(nodes) => {
                    for target in nodes {
                        for (kind, op) in self.kinds(*target).into_iter().enumerate() {
                            applied[kind].push(op);
                        }
                    }
                }
                Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                    let branches: Vec<Kinds> = union.nodes.iter().map(|n| self.kinds(*n)).collect();
                    for (kind, ops) in applied.iter_mut().enumerate() {
                        let tag: Option<&Discriminator> = union.discriminator.as_ref().filter(|tag| {
                            if tag.property.is_some() { kind == OBJECT } else { kind == STRING }
                        });
                        let of_kind: Vec<Op> = branches.iter().map(|b| b[kind]).collect();
                        ops.push(self.union(matches!(keyword, Keyword::OneOf(_)), of_kind, tag));
                    }
                }
                Keyword::Not(node) => {
                    for (kind, op) in self.kinds(*node).into_iter().enumerate() {
                        applied[kind].push(match op {
                            Op::Any => Op::Never,
                            Op::Never => Op::Any,
                            _ => Op::Not(self.list(vec![op])),
                        });
                    }
                }
                Keyword::IfThenElse {
                    condition,
                    then,
                    otherwise,
                } => {
                    let condition: Kinds = self.kinds(*condition);
                    let then: Kinds = then.map_or([Op::Any; 6], |n| self.kinds(n));
                    let otherwise: Kinds = otherwise.map_or([Op::Any; 6], |n| self.kinds(n));
                    for (kind, ops) in applied.iter_mut().enumerate() {
                        ops.push(self.chain(condition[kind], then[kind], otherwise[kind]));
                    }
                }
                _ => return None,
            }
        }
        if text.min > 0 || text.max < u64::MAX || !patterns.is_empty() || !formats.is_empty() {
            text.patterns = patterns.into_boxed_slice();
            text.formats = formats.into_boxed_slice();
            self.plan.texts.push(text);
            own[STRING].push(Op::Text(id(self.plan.texts.len() - 1)));
        }
        match integer {
            Some(semantics) if numbers && exact => {
                self.plan.ranges.push(Range {
                    low,
                    high,
                    semantics,
                    node: id_,
                });
                own[NUMBER].push(Op::Range(id(self.plan.ranges.len() - 1)));
            }
            _ => {
                own[NUMBER].extend(integer.map(Op::Integer));
                if numbers {
                    own[NUMBER].push(Op::Own(id_));
                }
            }
        }
        if arrays && !own[ARRAY].contains(&Op::Never) {
            self.plan.arrays.push(array);
            own[ARRAY].push(Op::Array(id(self.plan.arrays.len() - 1)));
        }
        if objects && !own[OBJECT].contains(&Op::Never) {
            let mut listed: Vec<(Box<str>, Option<NodeId>, bool)> = Vec::new();
            if let Some(table) = table {
                for (name, node) in schema.properties[table as usize].iter() {
                    listed.push((name.into(), Some(node), false));
                }
            }
            for name in required {
                match listed.iter_mut().find(|(listed, ..)| listed == name) {
                    Some(entry) => entry.2 = true,
                    None => listed.push((name.clone(), None, true)),
                }
            }
            listed.sort_by(|a, b| a.0.cmp(&b.0));
            let mut members: Vec<Vec<NodeId>> = Vec::new();
            let mut checks: Vec<Member> = Vec::new();
            for (name, node, required) in &listed {
                let mut nodes: Vec<NodeId> = node.iter().copied().collect();
                for (pattern, target) in by_pattern {
                    if schema.pattern(*pattern).is_match(name)? {
                        nodes.push(*target);
                    }
                }
                let mut check: Check = ANY;
                if nodes.is_empty() {
                    if closed {
                        check = NEVER;
                    }
                    nodes.extend(extra);
                }
                members.push(nodes);
                checks.push(Member {
                    check,
                    required: *required,
                });
            }
            let names: Box<[Box<str>]> = listed.iter().map(|(name, ..)| name.clone()).collect();
            self.unlinked.push(Unlinked {
                object: self.plan.objects.len(),
                members,
                extra,
                patterns: by_pattern.iter().map(|(_, node)| *node).collect(),
                name,
            });
            let counted: bool = self.cyclic[id_.index()];
            let first: Box<[u32]> = checks
                .iter()
                .enumerate()
                .filter(|(_, member)| counted && member.required)
                .map(|(position, _)| id(position))
                .collect();
            self.plan.objects.push(Object {
                first,
                index: NameIndex::new(names.iter().map(|name| Some(&**name))),
                names,
                required: required.len(),
                members: checks.into_boxed_slice(),
                min: fewest,
                max: most,
                extra: if closed { NEVER } else { ANY },
                patterns: by_pattern.iter().map(|(pattern, _)| (*pattern, ANY)).collect(),
                name: Op::Any,
                open: !closed && extra.is_none() && by_pattern.is_empty(),
                counted,
            });
            own[OBJECT].push(Op::Object(id(self.plan.objects.len() - 1)));
        }
        let mut kinds: Kinds = [Op::Any; 6];
        for (kind, (mut own, applied)) in own.into_iter().zip(applied).enumerate() {
            own.extend(applied);
            kinds[kind] = self.all(own);
        }
        Some(kinds)
    }

    fn chain(&mut self, condition: Op, then: Op, otherwise: Op) -> Op {
        match condition {
            Op::Any => return then,
            Op::Never => return otherwise,
            _ if then == Op::Any && otherwise == Op::Any => return Op::Any,
            _ => {}
        }
        let mut arms: Vec<(Op, Op)> = vec![(condition, then)];
        let mut last: Op = otherwise;
        if self.plan.off & 2 == 0
            && let Op::Chain(next) = otherwise
        {
            let next: &Chain = &self.plan.chains[next as usize];
            if next.arms.len() < 64 {
                arms.extend_from_slice(&next.arms);
                last = next.otherwise;
            }
        }
        self.plan.chains.push(Chain {
            arms: arms.into_boxed_slice(),
            otherwise: last,
        });
        Op::Chain(id(self.plan.chains.len() - 1))
    }

    fn check(&mut self, node: NodeId) -> Check {
        let kinds: Kinds = self.kinds(node);
        self.summary(kinds)
    }

    fn summary(&mut self, kinds: Kinds) -> Check {
        let mut check: Check = NEVER;
        for (kind, op) in kinds.into_iter().enumerate() {
            match op {
                Op::Never => {}
                Op::Any => check.others |= 1 << kind,
                _ if check.kind == NO_KIND => (check.kind, check.op) = (kind as u8, op),
                _ => check.kind = SPLIT,
            }
        }
        if check.kind == SPLIT || self.plan.off & 1 != 0 {
            self.plan.splits.push(kinds);
            check.kind = SPLIT;
            check.op = Op::All(id(self.plan.splits.len() - 1));
        }
        check
    }

    /// Fills the checks of members and items, now that every node has its operations.
    fn link(&mut self) {
        let mut known: Vec<Option<Check>> = vec![None; self.kinds.len()];
        let mut check = |builder: &mut Self, node: NodeId| match known[node.index()] {
            Some(check) => check,
            None => {
                let check: Check = builder.check(node);
                known[node.index()] = Some(check);
                check
            }
        };
        for i in 0..self.plan.arrays.len() {
            if let Some(node) = self.plan.arrays[i].item_node {
                self.plan.arrays[i].item = check(self, node);
            }
        }
        for unlinked in std::mem::take(&mut self.unlinked) {
            for (i, nodes) in unlinked.members.iter().enumerate() {
                let found: Check = match **nodes {
                    [] => continue,
                    [node] => check(self, node),
                    _ => {
                        let mut kinds: Kinds = [Op::Any; 6];
                        for (kind, op) in kinds.iter_mut().enumerate() {
                            let ops: Vec<Op> = nodes.iter().map(|n| self.kinds(*n)[kind]).collect();
                            *op = self.all(ops);
                        }
                        self.summary(kinds)
                    }
                };
                self.plan.objects[unlinked.object].members[i].check = found;
            }
            if let Some(node) = unlinked.extra {
                self.plan.objects[unlinked.object].extra = check(self, node);
            }
            for (i, node) in unlinked.patterns.iter().enumerate() {
                self.plan.objects[unlinked.object].patterns[i].1 = check(self, *node);
            }
            if let Some(node) = unlinked.name {
                let op: Op = self.kinds(node)[STRING];
                self.failed |= !self.is_text(op);
                self.plan.objects[unlinked.object].name = op;
            }
        }
    }

    /// Whether [`Plan::name`] knows `op`.
    fn is_text(&self, op: Op) -> bool {
        match op {
            Op::Any | Op::Never | Op::Text(_) | Op::Words(_) => true,
            Op::All(list) | Op::AnyOf(list) | Op::OneOf(list) | Op::Not(list) => {
                self.plan.lists[list as usize].iter().all(|op| self.is_text(*op))
            }
            _ => false,
        }
    }
}

fn kind_of(value: &Value) -> usize {
    kind(&value.view())
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "prototype")]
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

impl CompiledSchema {
    /// Whether the prototype made a plan (probe only).
    #[doc(hidden)]
    pub fn has_plan(&self) -> bool {
        self.plan.is_some()
    }

    /// The plan's verdict (probe only).
    #[doc(hidden)]
    pub fn plan_probe(&self, instance: &Value) -> Option<bool> {
        self.plan_verdict(instance)
    }

    /// The plan's verdict on `instance`; `None` when there is no plan or it gave up.
    #[inline]
    pub(crate) fn plan_verdict<I: Instance>(&self, instance: &I) -> Option<bool> {
        let plan: &Plan = self.plan.as_deref()?;
        if !I::Object::UNIQUE_NAMES {
            return None;
        }
        let mut state: State = State {
            depth: 0,
            work: 0,
            gave_up: false,
        };
        let valid: bool = plan.check(self, plan.root.as_ref()?, instance, &mut state);
        let verdict: Option<bool> = (!state.gave_up).then_some(valid);
        #[cfg(debug_assertions)]
        if let Some(valid) = verdict {
            // Every debug test run compares the plan with the evaluator.
            let evaluated: Option<bool> = self.verdict_below(self.root, instance, 0, &mut 0);
            assert_eq!(valid, evaluated.unwrap_or(false), "the plan and the evaluator differ");
        }
        verdict
    }
}

impl Plan {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "prototype")]
    fn check<I: Instance>(
        &self,
        schema: &CompiledSchema,
        check: &Check,
        instance: &I,
        state: &mut State,
    ) -> bool {
        let view: InstanceRef<'_, I> = instance.view();
        let kind: usize = kind(&view);
        if kind as u8 == check.kind {
            return self.run(schema, check.op, instance, state);
        }
        if check.kind == SPLIT
            && let Op::All(split) = check.op
        {
            return self.run(schema, self.splits[split as usize][kind], instance, state);
        }
        check.others >> kind & 1 != 0
    }

    fn run<I: Instance>(
        &self,
        schema: &CompiledSchema,
        op: Op,
        instance: &I,
        state: &mut State,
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
                                && schema.own_keywords(range.node, instance)
                        }
                    },
                    _ => false,
                }
            }
            Op::Text(_) | Op::Words(_) => match instance.view() {
                InstanceRef::String(text) => self.name(schema, op, text),
                _ => false,
            },
            Op::Own(node) => schema.own_keywords(node, instance),
            Op::Array(array) => match instance.view() {
                InstanceRef::Array(items) => {
                    self.array(schema, &self.arrays[array as usize], items, state)
                }
                _ => false,
            },
            Op::Object(object) => match instance.view() {
                InstanceRef::Object(members) => {
                    self.object::<I>(schema, &self.objects[object as usize], members, state)
                }
                _ => false,
            },
            Op::All(list) => self.lists[list as usize]
                .iter()
                .all(|op| self.run(schema, *op, instance, state)),
            Op::AnyOf(list) => self.lists[list as usize]
                .iter()
                .any(|op| self.run(schema, *op, instance, state)),
            Op::OneOf(list) => {
                let mut passed: bool = false;
                for op in &self.lists[list as usize] {
                    if self.run(schema, *op, instance, state) {
                        if passed {
                            return false;
                        }
                        passed = true;
                    }
                }
                passed
            }
            Op::Not(list) => !self.run(schema, self.lists[list as usize][0], instance, state),
            Op::Chain(chain) => {
                let chain: &Chain = &self.chains[chain as usize];
                for (condition, then) in &chain.arms {
                    if self.run(schema, *condition, instance, state) {
                        return self.run(schema, *then, instance, state);
                    }
                }
                self.run(schema, chain.otherwise, instance, state)
            }
            Op::Tagged(tagged) => {
                let tagged: &Tagged = &self.tagged[tagged as usize];
                match tagged.tag.pick(instance) {
                    Pick::Branch(branch) => {
                        self.run(schema, tagged.branches[branch], instance, state)
                    }
                    Pick::NoBranch => false,
                    Pick::Undecided => self.run(schema, tagged.undecided, instance, state),
                }
            }
            Op::Eval(node) => {
                let levels: usize = (state.depth + 1) * self.segment;
                match schema.verdict_below(node, instance, levels, &mut state.work) {
                    Some(valid) => valid,
                    None => {
                        state.gave_up = true;
                        false
                    }
                }
            }
        }
    }

    /// `op` on a string, or on a member's name.
    fn name(&self, schema: &CompiledSchema, op: Op, name: &str) -> bool {
        match op {
            Op::Any => true,
            Op::Words(words) => {
                let words: &Words = &self.words[words as usize];
                words.index.find(name, |i| &words.names[i]).is_some()
            }
            Op::Text(text) => {
                let text: &Text = &self.texts[text as usize];
                let bytes: u64 = name.len() as u64;
                if bytes < text.min {
                    return false;
                }
                // A code point takes one to four bytes.
                if (bytes > text.max || bytes / 4 < text.min && !(text.min <= 1))
                    && !(text.min..=text.max).contains(&(name.chars().count() as u64))
                {
                    return false;
                }
                text.patterns
                    .iter()
                    .all(|pattern| schema.pattern(*pattern).is_match(name) == Some(true))
                    && text.formats.iter().all(|format| format.is_valid(name))
            }
            Op::All(list) => self.lists[list as usize]
                .iter()
                .all(|op| self.name(schema, *op, name)),
            Op::AnyOf(list) => self.lists[list as usize]
                .iter()
                .any(|op| self.name(schema, *op, name)),
            Op::OneOf(list) => {
                1 == self.lists[list as usize]
                    .iter()
                    .filter(|op| self.name(schema, **op, name))
                    .count()
            }
            Op::Not(list) => !self.name(schema, self.lists[list as usize][0], name),
            _ => false,
        }
    }

    /// Enters a counted object or array of `size` members or items.
    #[inline(never)]
    fn enter(&self, schema: &CompiledSchema, size: usize, state: &mut State) -> bool {
        state.depth += 1;
        if self.counts {
            state.work += 1 + size as u64;
        }
        state.gave_up |=
            state.work > MOST_WORK || (state.depth + 2) * self.segment > schema.max_depth;
        !state.gave_up
    }

    #[inline(never)]
    fn array<I: Instance>(
        &self,
        schema: &CompiledSchema,
        array: &Array,
        items: &[I],
        state: &mut State,
    ) -> bool {
        if items.len() < array.min || items.len() > array.max {
            return false;
        }
        let depth: usize = state.depth;
        if array.counted && !self.enter(schema, items.len(), state) {
            return false;
        }
        let valid: bool = (array.item_node.is_none()
            || items
                .iter()
                .all(|item| self.check(schema, &array.item, item, state)))
            && (!array.unique || first_duplicate(items).is_none());
        state.depth = depth;
        valid
    }

    #[inline(never)]
    fn object<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        members: &I::Object,
        state: &mut State,
    ) -> bool {
        let count: usize = members.len();
        if count < object.min || count > object.max || count < object.required {
            return false;
        }
        let depth: usize = state.depth;
        if object.counted {
            // Before any member: a union told apart by a required name would else walk the
            // members of every branch at every level.
            let named: bool = object
                .first
                .iter()
                .all(|position| members.contains_key(&object.names[*position as usize]));
            if !named || !self.enter(schema, count, state) {
                return false;
            }
        }
        let valid: bool = if self.off & 8 != 0 {
            self.separately::<I>(schema, object, members, state)
        } else if object.open && object.name == Op::Any && 2 * object.members.len() <= count + 1 {
            object
                .names
                .iter()
                .zip(&object.members)
                .all(|(name, member)| match members.get(name) {
                    Some(value) => self.check(schema, &member.check, value, state),
                    None => !member.required,
                })
        } else {
            self.walk::<I>(schema, object, members, state)
        };
        state.depth = depth;
        valid
    }

    #[inline]
    fn walk<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        members: &I::Object,
        state: &mut State,
    ) -> bool {
        let mut missing: usize = object.required;
        let mut next: usize = if self.off & 16 == 0 { 0 } else { usize::MAX >> 1 };
        for (name, value) in members.iter() {
            if object.name != Op::Any && !self.name(schema, object.name, name) {
                return false;
            }
            let found: Option<usize> =
                object
                    .index
                    .find_near(name, next, |position| &object.names[position]);
            let valid: bool = if let Some(position) = found {
                if self.off & 16 == 0 {
                    next = position + 1;
                }
                let member: &Member = &object.members[position];
                missing -= usize::from(member.required);
                self.check(schema, &member.check, value, state)
            } else {
                self.unlisted(schema, object, name, value, state)
            };
            if !valid {
                return false;
            }
        }
        missing == 0
    }

    #[inline]
    fn unlisted<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        name: &str,
        value: &I,
        state: &mut State,
    ) -> bool {
        let mut matched: bool = false;
        for (pattern, check) in &object.patterns {
            if schema.pattern(*pattern).is_match(name) == Some(true) {
                matched = true;
                if !self.check(schema, check, value, state) {
                    return false;
                }
            }
        }
        matched || self.check(schema, &object.extra, value, state)
    }

    /// The keywords of an object one after another, each with its own walk or lookups: what
    /// [`Plan::walk`] saves is measured against it.
    #[inline(never)]
    fn separately<I: Instance>(
        &self,
        schema: &CompiledSchema,
        object: &Object,
        members: &I::Object,
        state: &mut State,
    ) -> bool {
        let find = |name: &str| object.index.find(name, |position| &object.names[position]);
        object
            .names
            .iter()
            .zip(&object.members)
            .all(|(name, member)| !member.required || members.contains_key(name))
            && (object.name == Op::Any
                || members
                    .iter()
                    .all(|(name, _)| self.name(schema, object.name, name)))
            && members.iter().all(|(name, value)| {
                find(name).is_none_or(|position| {
                    self.check(schema, &object.members[position].check, value, state)
                })
            })
            && (object.open
                || members.iter().all(|(name, value)| {
                    find(name).is_some() || self.unlisted(schema, object, name, value, state)
                }))
    }
}
