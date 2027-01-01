//! Keeps recursive schemas from taking exponential time.
//!
//! When several subschemas of one schema object lead back to the schema (the branches of a
//! recursive `anyOf`, two `allOf` branches that each look at the same member), each evaluates the
//! nested value again, so the evaluations double at every level of the instance. The evaluator
//! therefore remembers the verdict of a (node, instance location) pair and gives it again. Only
//! the nodes [`mark_remembered`] marks at compile time do so, so a schema that cannot repeat
//! itself this way only tests a flag per node.
//!
//! Why a remembered verdict is the one an evaluation would give:
//! - Only evaluations that enter a member or an item are remembered. The in-place loop guard looks
//!   no further up than that step, and annotations stop there, so neither reaches the verdict.
//! - The dynamic scope is part of the key, as the resources that decide where dynamic references
//!   resolve.
//! - The depth guard must still fire where it would have: an entry holds how deep its evaluation
//!   went, and is used only where that still fits below the limit (see [`Verdicts::recall`]).
//! - An evaluation a crash guard cut short is not remembered.
//! - Two values never share an address in a way that matters: an instance is borrowed throughout,
//!   and values of a type without a size, which may share one, have nothing to differ by.

use super::compiled::{
    Asked, CompiledSchema, IntHasher, Keyword, Looping, MOST_LEAF_LEVELS, Node, NodeId,
};
use super::eval::DEPTH_LIMIT;
use crate::json_schema::Scope;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// How much work one validation does (see [`Verdict::work`]) before it remembers verdicts. Real
/// recursive documents are mostly smaller and never repeat an evaluation, so they only count; a
/// validation that repeats itself passes the threshold in microseconds.
pub(crate) const REMEMBER_AFTER: u64 = 1024;

/// The least work worth remembering. Repeating less costs little more than looking it up, and most
/// values of a document are that small, so the table stays much smaller than the document. It
/// hides no repeats: what a recalled verdict saved counts as work, so where the evaluations double
/// per level, the next level up is soon worth it.
const WORTH_KEEPING: u64 = 16;

/// The lookups after which remembering first has to have paid (see [`Verdicts::pause`]).
const FIRST_TRIAL: u64 = 256;

/// The work done between two trials, as a multiple of the work done in the one that failed.
const PAUSE: u64 = 16;

/// The most work one remembered verdict stands for. Where the evaluations double per level it
/// exceeds any integer; this much more than pays for its lookups, and no validation recalls
/// enough verdicts to overflow a sum of it.
const MOST_WORK: u64 = 1 << 32;

/// The most levels below the deepest node entered in full that a leaf check may still read (see
/// [`Node::leaf_levels`]): those are not in [`Verdict::levels`].
const LEAF_LEVELS: usize = MOST_LEAF_LEVELS;

/// Mixes the high bits, where a multiplicative hash is strongest, into the low ones that pick a
/// bucket: addresses are multiples of a power of two, which leaves the low bits of their product
/// nearly constant.
#[derive(Debug, Default)]
pub(crate) struct AddressHasher(IntHasher);

impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0.finish().rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.write(bytes);
    }

    fn write_u32(&mut self, n: u32) {
        self.0.write_u64(u64::from(n));
    }

    fn write_usize(&mut self, n: usize) {
        self.0.write_usize(n);
    }
}

/// What a verdict is remembered by: the instance's address (the instance is borrowed for the whole
/// validation), the node, and the dynamic scope by its number in [`Verdicts::scopes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    instance: usize,
    node: NodeId,
    scope: u32,
}

/// A remembered verdict.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Verdict {
    pub(crate) valid: bool,
    /// The depth it was found at.
    pub(crate) depth: usize,
    /// How many levels deeper its evaluation entered a node.
    pub(crate) levels: usize,
    /// How much work its evaluation takes when nothing is remembered: the nodes evaluated and
    /// the members and items of the values they were evaluated on.
    pub(crate) work: u64,
}

impl Verdict {
    pub(crate) fn is_worth_keeping(&self) -> bool {
        self.work >= WORTH_KEEPING
    }
}

/// The verdicts one validation remembers.
#[derive(Debug)]
pub(crate) struct Verdicts {
    found: HashMap<Key, Verdict, BuildHasherDefault<AddressHasher>>,
    /// A number for each distinct sequence of anchor-declaring resources a verdict was found
    /// under, outermost first: what decides where a dynamic reference resolves.
    scopes: HashMap<Box<[Scope]>, u32>,
    /// The sequence in force, set by the caller before it looks up or remembers.
    pub(crate) scope: Vec<Scope>,
    /// How many times everything was forgotten.
    pub(crate) round: u32,
    /// The values marked nodes were entered at since the last trial ended, and the work they saved.
    lookups: u64,
    saved: u64,
    /// The lookups with which the trial under way ends.
    trial: u64,
    /// The work done when it began.
    began: u64,
}

impl Default for Verdicts {
    fn default() -> Self {
        Verdicts {
            found: HashMap::default(),
            scopes: HashMap::new(),
            scope: Vec::new(),
            round: 0,
            lookups: 0,
            saved: 0,
            trial: FIRST_TRIAL,
            began: REMEMBER_AFTER,
        }
    }
}

impl Verdicts {
    /// Counts a value that a marked node is entered at, with `work` done so far. When that ends a
    /// trial that saved less work than it made lookups: forgets everything and gives the work
    /// after which to remember again.
    ///
    /// A document that repeats nothing so spends a fixed small share of its time on trials. One
    /// that repeats itself late, or only after a long way down, is still caught: each trial is
    /// twice as long as the one before, so one soon spans the repeats, and the pauses before it
    /// add up to a fixed multiple of the work the trials did.
    pub(crate) fn pause(&mut self, work: u64) -> Option<u64> {
        self.lookups += 1;
        if self.lookups <= self.trial {
            return None;
        }
        let paid: bool = self.saved >= self.lookups;
        let done: u64 = work.saturating_sub(self.began);
        self.lookups = 0;
        self.saved = 0;
        self.began = work;
        if paid {
            return None;
        }
        self.found = HashMap::default();
        self.scopes = HashMap::new();
        self.round += 1;
        self.trial *= 2;
        self.began = work.saturating_add(done.saturating_mul(PAUSE));
        Some(self.began)
    }

    /// The verdict remembered for `node` at the instance of address `instance`, when evaluating
    /// it at `depth` could not reach the depth guard: at no greater depth than it was found at,
    /// or with every level it reads below the limit. Otherwise it is evaluated again and
    /// remembered at the greater depth, so at most once per level of the limit. With
    /// `passing`, only a passing verdict.
    pub(crate) fn recall(
        &mut self,
        node: NodeId,
        instance: usize,
        depth: usize,
        passing: bool,
    ) -> Option<Verdict> {
        let key: Key = Key {
            instance,
            node,
            scope: self.scope_number()?,
        };
        let verdict: Verdict = *self.found.get(&key)?;
        let fits: bool =
            depth <= verdict.depth || depth + verdict.levels + LEAF_LEVELS <= DEPTH_LIMIT;
        if !fits || passing && !verdict.valid {
            return None;
        }
        self.saved = self.saved.saturating_add(verdict.work);
        Some(verdict)
    }

    /// Remembers `verdict` for `node` at the instance of address `instance`.
    pub(crate) fn remember(&mut self, node: NodeId, instance: usize, verdict: Verdict) {
        let scope: u32 = self.scope_number().unwrap_or_else(|| {
            let number: u32 = u32::try_from(self.scopes.len() + 1).unwrap_or(u32::MAX);
            self.scopes.insert(self.scope.as_slice().into(), number);
            number
        });
        let verdict: Verdict = Verdict {
            work: verdict.work.min(MOST_WORK),
            ..verdict
        };
        self.found.insert(
            Key {
                instance,
                node,
                scope,
            },
            verdict,
        );
    }

    /// The number of the sequence in force: 0 when it is empty, `None` when nothing is remembered
    /// under it.
    fn scope_number(&self) -> Option<u32> {
        if self.scope.is_empty() {
            return Some(0);
        }
        self.scopes.get(self.scope.as_slice()).copied()
    }
}

/// A subschema a node applies.
#[derive(Debug, Clone, Copy)]
struct Edge {
    /// A node's index, or a hub's.
    target: usize,
    /// Edges of one node in one group never apply to the same value twice: the names of a
    /// `properties` list, `items` and `additionalProperties`, `then` and `else`.
    group: u32,
    /// How many levels deeper than the node the target is entered: more than one for a `requires`.
    levels: u16,
    /// Whether it applies to a member or an item, not in place.
    child: bool,
}

/// The group of `properties`, `additionalProperties`, `items` and `prefixItems`: a value is an
/// object or an array, and each of its members or items goes to one of their subschemas.
const CHILDREN: u32 = 0;

/// Pushes every subschema `node` applies to `edges`. `propertyNames` is left out: it applies to
/// strings, where no recursion can go further into the instance. Without `hubs`, so are the targets
/// of dynamic references.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per keyword, so a new applicator cannot be forgotten"
)]
fn push_edges(
    schema: &CompiledSchema,
    node: &Node,
    hubs: Option<&Hubs<'_>>,
    edges: &mut Vec<Edge>,
) {
    let mut group: u32 = CHILDREN;
    for keyword in &node.keywords {
        let mut push = |target: usize, group: u32, child: bool| {
            edges.push(Edge {
                target,
                group,
                levels: 1,
                child,
            });
        };
        group += 1;
        match keyword {
            Keyword::Ref { target, .. } => push(target.index(), group, false),
            Keyword::DynamicRef(reference) => {
                if let Some(hubs) = hubs {
                    push(reference.fallback.index(), group, false);
                    if let Some(hub) = hubs.dynamic.get(&*reference.anchor) {
                        push(*hub, group, false);
                    }
                }
            }
            Keyword::RecursiveRef { fallback, .. } => {
                if let Some(hubs) = hubs {
                    push(fallback.index(), group, false);
                    push(hubs.recursive, group, false);
                }
            }
            Keyword::Properties(id) | Keyword::ClosedProperties(id) => {
                for (_, target) in schema.property_table(*id).iter() {
                    push(target.index(), CHILDREN, true);
                }
            }
            Keyword::AdditionalProperties { node, .. } | Keyword::Items { node, .. } => {
                push(node.index(), CHILDREN, true);
            }
            Keyword::PatternProperties(patterns) => {
                for (_, target) in patterns {
                    group += 1;
                    push(target.index(), group, true);
                }
            }
            Keyword::PrefixItems(items) => {
                for target in items.prefix.iter().chain(&items.rest) {
                    push(target.index(), CHILDREN, true);
                }
            }
            Keyword::Contains(contains) => push(contains.node.index(), group, true),
            Keyword::UnevaluatedProperties(node) | Keyword::UnevaluatedItems(node) => {
                push(node.index(), group, true);
            }
            Keyword::DependentSchemas { dependencies, .. } => {
                for (_, target) in dependencies {
                    group += 1;
                    push(target.index(), group, false);
                }
            }
            Keyword::Requires(requires) => {
                for entry in requires {
                    if let Asked::Schema { node: target, .. } = &entry.asks {
                        group += 1;
                        edges.push(Edge {
                            target: target.index(),
                            group,
                            // More than any limit allows when it does not fit.
                            levels: u16::try_from(entry.levels() + 1).unwrap_or(u16::MAX),
                            child: false,
                        });
                    }
                }
            }
            Keyword::AllOf(nodes) => {
                for target in nodes {
                    group += 1;
                    push(target.index(), group, false);
                }
            }
            Keyword::AnyOf(union) | Keyword::OneOf(union) => {
                for target in &union.nodes {
                    group += 1;
                    push(target.index(), group, false);
                }
            }
            Keyword::Not(node) => push(node.index(), group, false),
            Keyword::IfThenElse {
                condition,
                then,
                otherwise,
            } => {
                push(condition.index(), group, false);
                group += 1;
                for target in then.iter().chain(otherwise) {
                    push(target.index(), group, false);
                }
            }
            Keyword::PropertyNames(_)
            | Keyword::False
            | Keyword::Type { .. }
            | Keyword::Const(_)
            | Keyword::Enum(_)
            | Keyword::Minimum(_)
            | Keyword::Maximum(_)
            | Keyword::ExclusiveMinimum(_)
            | Keyword::ExclusiveMaximum(_)
            | Keyword::MultipleOf(_)
            | Keyword::Renamed(_)
            | Keyword::MinLength(_)
            | Keyword::MaxLength(_)
            | Keyword::Pattern(_)
            | Keyword::Format(_)
            | Keyword::UserFormat(_)
            | Keyword::Content(_)
            | Keyword::MinItems(_)
            | Keyword::MaxItems(_)
            | Keyword::UniqueItems
            | Keyword::Required(_)
            | Keyword::MinProperties(_)
            | Keyword::MaxProperties(_)
            | Keyword::DependentRequired { .. }
            | Keyword::NoAdditionalProperties(_)
            | Keyword::Custom(_) => {}
        }
    }
}

/// Stand-ins for the targets a dynamic reference can resolve to, numbered after the schema's nodes:
/// one per `$dynamicAnchor` name and one for every `$recursiveAnchor`. Each reference has one
/// edge to its hub, which has one to each target, so the graph grows with their sum and not their
/// product.
struct Hubs<'a> {
    dynamic: HashMap<&'a str, usize>,
    recursive: usize,
    /// The targets of each, by its index past the nodes.
    targets: Vec<Vec<usize>>,
}

impl<'a> Hubs<'a> {
    fn new(schema: &'a CompiledSchema) -> Hubs<'a> {
        let recursive: usize = schema.nodes.len();
        let mut dynamic: HashMap<&str, usize> = HashMap::new();
        let mut targets: Vec<Vec<usize>> = vec![
            schema
                .recursive_anchors
                .values()
                .map(|target| target.index())
                .collect(),
        ];
        for (name, target) in schema.dynamic_anchors.values().flatten() {
            let hub: usize = *dynamic.entry(name).or_insert_with(|| {
                targets.push(Vec::new());
                recursive + targets.len() - 1
            });
            targets[hub - recursive].push(target.index());
        }
        Hubs {
            dynamic,
            recursive,
            targets,
        }
    }
}

/// The edges of every node and then of every hub, end to end: `i`'s are
/// `edges[starts[i]..starts[i + 1]]`.
struct Graph {
    edges: Vec<Edge>,
    starts: Vec<usize>,
}

impl Graph {
    fn new(schema: &CompiledSchema) -> Graph {
        let hubs: Hubs<'_> = Hubs::new(schema);
        let mut edges: Vec<Edge> = Vec::with_capacity(schema.nodes.len());
        let mut starts: Vec<usize> =
            Vec::with_capacity(schema.nodes.len() + hubs.targets.len() + 1);
        for node in &schema.nodes {
            starts.push(edges.len());
            push_edges(schema, node, Some(&hubs), &mut edges);
        }
        for targets in &hubs.targets {
            starts.push(edges.len());
            // One group: a reference resolves to one of them.
            edges.extend(targets.iter().map(|target| Edge {
                target: *target,
                group: 0,
                levels: 1,
                child: false,
            }));
        }
        starts.push(edges.len());
        Graph { edges, starts }
    }

    /// The graph of the edges that stay at the same value.
    fn in_place(&self) -> Graph {
        let mut edges: Vec<Edge> = Vec::new();
        let mut starts: Vec<usize> = Vec::with_capacity(self.starts.len());
        for node in 0..self.starts.len() - 1 {
            starts.push(edges.len());
            edges.extend(self.of(node).iter().filter(|edge| !edge.child));
        }
        starts.push(edges.len());
        Graph { edges, starts }
    }

    /// Whether some node may lead back to itself: every cycle has an edge to a node numbered no
    /// later than its source.
    fn may_have_cycles(&self) -> bool {
        (0..self.starts.len() - 1).any(|node| self.of(node).iter().any(|edge| edge.target <= node))
    }

    fn of(&self, node: usize) -> &[Edge] {
        &self.edges[self.starts[node]..self.starts[node + 1]]
    }

    /// The strongly connected component of each node (two nodes share one when each leads to the
    /// other): Tarjan's algorithm with an explicit stack.
    fn components(&self) -> Vec<usize> {
        const UNSEEN: usize = usize::MAX;
        let count: usize = self.starts.len() - 1;
        let mut order: Vec<usize> = vec![UNSEEN; count];
        let mut lowest: Vec<usize> = vec![0; count];
        let mut component: Vec<usize> = vec![UNSEEN; count];
        let mut open: Vec<usize> = Vec::new();
        // Each node being visited and its next edge.
        let mut path: Vec<(usize, usize)> = Vec::new();
        let mut visited: usize = 0;
        for root in 0..count {
            if order[root] != UNSEEN {
                continue;
            }
            path.push((root, self.starts[root]));
            while let Some((node, next)) = path.last_mut() {
                let node: usize = *node;
                if order[node] == UNSEEN {
                    order[node] = visited;
                    lowest[node] = visited;
                    visited += 1;
                    open.push(node);
                }
                if *next < self.starts[node + 1] {
                    let target: usize = self.edges[*next].target;
                    *next += 1;
                    if order[target] == UNSEEN {
                        path.push((target, self.starts[target]));
                    } else if component[target] == UNSEEN {
                        lowest[node] = lowest[node].min(order[target]);
                    }
                    continue;
                }
                path.pop();
                if let Some((parent, _)) = path.last() {
                    lowest[*parent] = lowest[*parent].min(lowest[node]);
                }
                if lowest[node] == order[node] {
                    while let Some(member) = open.pop() {
                        component[member] = node;
                        if member == node {
                            break;
                        }
                    }
                }
            }
        }
        component
    }
}

/// How deep an evaluation can go for each level the instance nests, for the plan (see
/// [`plan`](super::plan)).
pub(super) struct Shape {
    /// The nodes that lead back to themselves.
    pub(super) cyclic: Vec<bool>,
    /// The most levels a path that enters no cyclic node through a member or an item takes: what
    /// one level of the instance adds to the depth at most, and the whole depth without a cyclic
    /// node. A name that `propertyNames` applies to adds one more.
    pub(super) segment: usize,
}

/// Marks the nodes that remember their verdicts (see [`Node::remembers`]) and gives the [`Shape`]
/// of `schema`; `None` when a cycle can stay at one value.
pub(super) fn analyse(schema: &mut CompiledSchema) -> Option<Shape> {
    let graph: Graph = Graph::new(schema);
    let component: Option<Vec<usize>> = graph.may_have_cycles().then(|| graph.components());
    if let Some(component) = &component {
        schema.remembers = mark_remembered(schema, &graph, component);
    }
    shape(&graph, component.as_deref())
}

/// The [`Shape`] of `graph`, given the components of one that may have cycles; `None` when a
/// cycle can stay at one value.
fn shape(graph: &Graph, component: Option<&[usize]>) -> Option<Shape> {
    let count: usize = graph.starts.len() - 1;
    let mut cyclic: Vec<bool> = vec![false; count];
    let mut longest: Vec<usize> = vec![1; count];
    let Some(component) = component else {
        // Every edge goes to a later node.
        for node in 0..count {
            for edge in graph.of(node) {
                longest[edge.target] =
                    longest[edge.target].max(longest[node] + usize::from(edge.levels));
            }
        }
        return Some(Shape {
            segment: longest.into_iter().max().unwrap_or(1),
            cyclic,
        });
    };
    let mut turns: Vec<bool> = vec![false; count];
    for node in 0..count {
        let inside: bool = graph
            .of(node)
            .iter()
            .any(|edge| component[edge.target] == component[node]);
        turns[component[node]] |= inside;
    }
    for node in 0..count {
        cyclic[node] = turns[component[node]];
    }
    let kept = |edge: &&Edge| !(edge.child && cyclic[edge.target]);
    let mut incoming: Vec<usize> = vec![0; count];
    for edge in graph.edges.iter().filter(kept) {
        incoming[edge.target] += 1;
    }
    let mut ready: Vec<usize> = (0..count).filter(|node| incoming[*node] == 0).collect();
    let mut done: usize = 0;
    while let Some(node) = ready.pop() {
        done += 1;
        for edge in graph.of(node).iter().filter(kept) {
            longest[edge.target] =
                longest[edge.target].max(longest[node] + usize::from(edge.levels));
            incoming[edge.target] -= 1;
            if incoming[edge.target] == 0 {
                ready.push(edge.target);
            }
        }
    }
    (done == count).then(|| Shape {
        segment: longest.into_iter().max().unwrap_or(1),
        cyclic,
    })
}

/// Per node, the subschemas it applies by itself, each with whether that is to members or items:
/// `propertyNames` included, and no target of a dynamic reference.
#[derive(Default)]
pub(super) struct Targets {
    /// Those of every node end to end: `i`'s are `all[starts[i]..starts[i + 1]]`.
    all: Vec<(usize, bool)>,
    starts: Vec<usize>,
}

impl Targets {
    pub(super) fn of(&self, node: usize) -> &[(usize, bool)] {
        &self.all[self.starts[node]..self.starts[node + 1]]
    }
}

pub(super) fn static_targets(schema: &CompiledSchema) -> Targets {
    let count: usize = schema.nodes.len();
    let mut edges: Vec<Edge> = Vec::new();
    let mut all: Vec<(usize, bool)> = Vec::with_capacity(count);
    let mut starts: Vec<usize> = Vec::with_capacity(count + 1);
    for node in &schema.nodes {
        starts.push(all.len());
        push_edges(schema, node, None, &mut edges);
        all.extend(edges.drain(..).map(|edge: Edge| (edge.target, edge.child)));
        all.extend(node.keywords.iter().filter_map(|keyword| match keyword {
            Keyword::PropertyNames(names) => Some((names.index(), false)),
            _ => None,
        }));
    }
    starts.push(all.len());
    Targets { all, starts }
}

/// The nodes from which one of the `found` can be reached through
/// `targets` (see [`static_targets`]), those included.
pub(super) fn leading_to(targets: &Targets, mut found: Vec<bool>) -> Vec<bool> {
    let mut open: Vec<usize> = (0..found.len()).filter(|node| found[*node]).collect();
    if open.is_empty() {
        return found;
    }
    // The nodes that apply each one, end to end: `i`'s are `parents[starts[i]..starts[i + 1]]`
    // once each start has moved back over them.
    let mut starts: Vec<usize> = vec![0; found.len() + 1];
    for (target, _) in &targets.all {
        starts[*target] += 1;
    }
    let mut end: usize = 0;
    for start in &mut starts {
        end += *start;
        *start = end;
    }
    let mut parents: Vec<usize> = vec![0; targets.all.len()];
    for node in 0..found.len() {
        for (target, _) in targets.of(node) {
            starts[*target] -= 1;
            parents[starts[*target]] = node;
        }
    }
    while let Some(node) = open.pop() {
        for parent in &parents[starts[node]..starts[node + 1]] {
            if !std::mem::replace(&mut found[*parent], true) {
                open.push(*parent);
            }
        }
    }
    found
}

/// Marks each `requires` whose schema is in a loop through a `requires` on the same object (see
/// [`Looping`]) and returns whether any `requires` asks a schema.
///
/// The reading is that a `requires` being checked holds, so what a loop says is the most that is
/// consistent with itself. That is well defined as long as nothing on the way turns the assumption
/// round: `not`, the condition of an `if`, and `oneOf`. Only a schema that mixes drafts can have one
/// of those in such a loop. `unevaluated*` does not: the more holds, the more is evaluated.
pub(super) fn mark_requires_loops(schema: &mut CompiledSchema) -> bool {
    let asks = |keyword: &Keyword| {
        matches!(keyword, Keyword::Requires(requires)
            if requires.iter().any(|entry| matches!(entry.asks, Asked::Schema { .. })))
    };
    if !schema
        .nodes
        .iter()
        .any(|node: &Node| node.keywords.iter().any(asks))
    {
        return false;
    }
    let component: Vec<usize> = Graph::new(schema).in_place().components();
    let mut loops: Vec<bool> = vec![false; component.len()];
    let mut undecided: Vec<bool> = vec![false; component.len()];
    for (index, node) in schema.nodes.iter().enumerate() {
        let here: usize = component[index];
        let inside = |target: &NodeId| component[target.index()] == here;
        loops[here] |= node.keywords.iter().any(|keyword: &Keyword| {
            matches!(keyword, Keyword::Requires(requires)
            if requires.iter().any(|entry| {
                matches!(&entry.asks, Asked::Schema { node, .. } if inside(node))
            }))
        });
        undecided[here] |= node.keywords.iter().any(|keyword: &Keyword| match keyword {
            Keyword::Not(target) => inside(target),
            Keyword::IfThenElse { condition, .. } => inside(condition),
            Keyword::OneOf(union) => union.nodes.iter().any(inside),
            _ => false,
        });
    }
    for node in &mut schema.nodes {
        for keyword in &mut node.keywords {
            let Keyword::Requires(requires) = keyword else {
                continue;
            };
            for entry in requires {
                if let Asked::Schema { node, looping } = &mut entry.asks
                    && loops[component[node.index()]]
                {
                    *looping = if undecided[component[node.index()]] {
                        Looping::Undecided
                    } else {
                        Looping::Holds
                    };
                }
            }
        }
    }
    true
}

/// Marks the nodes that remember their verdicts (see [`Node::remembers`]) and returns whether
/// there is any.
///
/// Two shapes of cycle evaluate a location more often the deeper it is:
/// - Some node of the cycle has two edges that stay in it and can apply to the same value. Then
///   there are two ways round for each level, and the evaluations double.
/// - A cycle leads to another one, by an edge that can apply to a value the first cycle goes
///   round on too. Each level then starts the second cycle again, so a location is evaluated once
///   per level above it, and once more per level for each further cycle.
///
/// Such a cycle enters a member or an item at every turn that goes deeper, so remembering the
/// nodes entered there bounds the evaluations by nodes times locations. A cycle with one way
/// round (a linked list, a tree's `children`, a nullable reference) evaluates each location once
/// and is left alone. So is a schema without a cycle, though one that gives two ways through each
/// of many levels it spells out doubles its evaluations too: at most as often as it has levels,
/// and telling it from the many that reach a definition by different members takes more than it
/// is worth.
fn mark_remembered(schema: &mut CompiledSchema, graph: &Graph, component: &[usize]) -> bool {
    let count: usize = component.len();
    let inside = |node: usize, edge: &Edge| component[edge.target] == component[node];
    let mut cyclic: Vec<bool> = vec![false; count];
    let mut repeats: Vec<bool> = vec![false; count];
    for node in 0..count {
        let mut within = graph.of(node).iter().filter(|edge| inside(node, edge));
        if let Some(first) = within.next() {
            cyclic[component[node]] = true;
            repeats[component[node]] |= within.any(|edge| edge.group != first.group);
        }
    }
    // The nodes a cycle leads to from a value it goes round on. Where there are two ways round, any
    // edge out may be one: while a dynamic reference or an `else` leaves the cycle, another
    // subschema of a node above goes round.
    let mut beyond: Vec<usize> = Vec::new();
    for node in 0..count {
        let edges: &[Edge] = graph.of(node);
        let Some(first) = edges.iter().find(|edge| inside(node, edge)) else {
            continue;
        };
        let two_ways: bool = repeats[component[node]];
        beyond.extend(
            edges
                .iter()
                .filter(|edge| !inside(node, edge) && (two_ways || edge.group != first.group))
                .map(|edge| edge.target),
        );
    }
    let mut reached: Vec<bool> = vec![false; count];
    while let Some(node) = beyond.pop() {
        if std::mem::replace(&mut reached[node], true) {
            continue;
        }
        repeats[component[node]] |= cyclic[component[node]];
        beyond.extend(graph.of(node).iter().map(|edge| edge.target));
    }
    let mut any: bool = false;
    for edge in graph.edges.iter().filter(|edge| edge.child) {
        if repeats[component[edge.target]] {
            schema.nodes[edge.target].remembers = true;
            any = true;
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::super::ValidationError;
    use super::super::compiled::{CompiledSchema, Keyword};
    use super::super::eval::{NODES, choice_key};
    use super::{Graph, REMEMBER_AFTER, Verdict, Verdicts};
    use crate::json_schema::{Registry, Schema, Scope};
    use serde_json::{Value, json};

    /// Levels no exponential evaluation ever finishes, below the debug depth limit.
    const DEEP: usize = 100;
    /// More full evaluations than any schema here needs at [`DEEP`] levels when each location is
    /// evaluated once, the ones before remembering starts included.
    const LINEAR: usize = 20_000;

    fn compile(schema: &Value) -> CompiledSchema {
        let schema: Schema =
            Schema::new_from_serde_value(schema, &crate::JsonSchemaSettings::default())
                .expect("a valid schema");
        let registry: Registry = Registry::new(&schema).expect("a registry");
        CompiledSchema::new(&registry).expect("compiles")
    }

    /// `levels` copies of the object `base`, each the `child` of the next.
    fn chain(base: &Value, levels: usize) -> Value {
        let mut value: Value = base.clone();
        for _ in 0..levels {
            let mut parent: Value = base.clone();
            parent["child"] = value;
            value = parent;
        }
        value
    }

    /// `schema` with `properties: {"child": {"$ref": "#"}}` added.
    fn with_child(schema: &Value) -> Value {
        let mut schema: Value = schema.clone();
        schema["properties"]["child"] = json!({"$ref": "#"});
        schema
    }

    /// Whether `check` stays within [`LINEAR`] full evaluations.
    fn is_linear(check: impl FnOnce()) -> bool {
        let before: usize = NODES.with(std::cell::Cell::get);
        check();
        NODES.with(std::cell::Cell::get) - before <= LINEAR
    }

    /// Asserts that `schema` finds [`DEEP`] levels of `base` valid in linear work, in the verdict,
    /// collect and limited modes.
    fn assert_linear(schema: &Value, base: &Value) {
        let compiled: CompiledSchema = compile(schema);
        let instance: Value = chain(base, DEEP);
        let expected: [(bool, bool); 3] = [(true, true); 3];
        let mut valid: [bool; 3] = [false; 3];
        let linear: [bool; 3] = [
            is_linear(|| valid[0] = compiled.is_valid(&instance)),
            is_linear(|| valid[1] = compiled.validate(&instance).is_ok()),
            is_linear(|| valid[2] = compiled.iter_errors(&instance).next().is_none()),
        ];
        let actual: [(bool, bool); 3] = std::array::from_fn(|i| (valid[i], linear[i]));
        assert_eq!(expected, actual, "(valid, linear) of {schema}");
    }

    /// `union` of two closed objects that differ in a second member's name.
    fn closed_objects(union: &str) -> Value {
        let branch = |name: &str| {
            let mut branch: Value = with_child(&json!({"additionalProperties": false}));
            branch["properties"][name] = json!({"type": "integer"});
            branch
        };
        json!({union: [branch("and"), branch("or")]})
    }

    /// An `anyOf` whose first branch adds `cheap`, which fails, to the recursive member.
    fn first_branch_fails(cheap: &Value) -> Value {
        json!({"anyOf": [with_child(cheap), with_child(&json!({}))]})
    }

    /// The plan keeps no depth, so what the shape counts must be what the evaluator takes.
    #[test]
    fn a_segment_is_the_least_depth_limit_that_suffices_for_a_requires() {
        let asked: Value = json!({"properties": {"b": {"type": "string", "optional": true}}});
        let members: [Value; 4] = [
            json!({"requires": asked}),
            json!({"extends": {"requires": asked}}),
            json!({"$ref": "#definitions/base"}),
            json!({"extends": {"$ref": "#definitions/base"}}),
        ];
        let expected: [(usize, usize); 4] = [(5, 5), (6, 6), (6, 6), (7, 7)];
        let actual: [(usize, usize); 4] = members.map(|member| {
            let mut compiled: CompiledSchema = compile(&json!({
                "$schema": "http://json-schema.org/draft-02/schema#",
                "properties": {"a": member},
                "definitions": {"base": {"requires": asked}}
            }));
            compiled.plan = None;
            let segment: usize = super::analyse(&mut compiled).expect("no loop").segment;
            let least: Option<usize> = (1..20).find(|limit| {
                compiled.max_depth = *limit;
                compiled.is_valid(&json!({"a": 1, "b": "x"}))
            });
            (segment, least.expect("a limit that suffices"))
        });
        assert_eq!(expected, actual, "(segment, least limit)");
    }

    #[test]
    fn any_of_closed_objects_is_linear() {
        assert_linear(&closed_objects("anyOf"), &json!({"or": 1}));
    }

    #[test]
    fn one_of_closed_objects_is_linear() {
        assert_linear(&closed_objects("oneOf"), &json!({"or": 1}));
    }

    #[test]
    fn unions_failing_on_a_later_member_are_linear() {
        for later in [
            json!({"const": 1}),
            json!({"enum": [1, 3]}),
            json!({"type": "string"}),
        ] {
            assert_linear(
                &first_branch_fails(&json!({"properties": {"later": later}})),
                &json!({"later": 2}),
            );
        }
    }

    #[test]
    fn unions_failing_on_another_keyword_are_linear() {
        for cheap in [
            json!({"minProperties": 5}),
            json!({"maxProperties": 0}),
            json!({"dependentRequired": {"later": ["missing"]}}),
            json!({"propertyNames": {"maxLength": 1}}),
            json!({"not": {"required": ["later"]}}),
            json!({"unevaluatedProperties": false}),
        ] {
            assert_linear(&first_branch_fails(&cheap), &json!({"later": 2}));
        }
    }

    #[test]
    fn one_of_with_several_passing_branches_is_linear() {
        // The innermost object passes only the second branch; every other passes only the first.
        let schema: Value = json!({"oneOf": [
            {"properties": {"child": {"$ref": "#"}}, "required": ["child"]},
            {"properties": {"child": {"not": {"$ref": "#"}}}}
        ]});
        assert_linear(&schema, &json!({}));
    }

    #[test]
    fn all_of_and_not_are_linear() {
        let branch: Value = with_child(&json!({}));
        let negated: Value = json!({"not": {"properties": {"child": {"not": {"$ref": "#"}}}, "required": ["child"]}});
        assert_linear(&json!({"allOf": [branch, branch]}), &json!({}));
        assert_linear(
            &json!({"anyOf": [negated, with_child(&json!({}))]}),
            &json!({}),
        );
    }

    #[test]
    fn all_of_unions_is_linear() {
        let union: Value = first_branch_fails(&json!({"minProperties": 5}));
        assert_linear(&json!({"allOf": [union, union]}), &json!({"later": 2}));
    }

    #[test]
    fn if_then_else_is_linear() {
        let schema: Value = json!({
            "if": with_child(&json!({"required": ["missing"]})),
            "then": with_child(&json!({})),
            "else": with_child(&json!({}))
        });
        let holds: Value = json!({
            "if": with_child(&json!({})),
            "then": with_child(&json!({}))
        });
        assert_linear(&schema, &json!({}));
        assert_linear(&holds, &json!({}));
    }

    #[test]
    fn dependent_schemas_is_linear() {
        let branch: Value = with_child(&json!({}));
        assert_linear(
            &json!({"dependentSchemas": {"child": branch, "later": branch}}),
            &json!({"later": 2}),
        );
    }

    #[test]
    fn pattern_properties_beside_properties_is_linear() {
        assert_linear(
            &with_child(&json!({"patternProperties": {"^c": {"$ref": "#"}}})),
            &json!({}),
        );
    }

    #[test]
    fn dynamic_references_are_linear() {
        for (dialect, anchor, value, reference, target) in [
            (
                "https://json-schema.org/draft/2020-12/schema",
                "$dynamicAnchor",
                json!("node"),
                "$dynamicRef",
                "#node",
            ),
            (
                "https://json-schema.org/draft/2019-09/schema",
                "$recursiveAnchor",
                json!(true),
                "$recursiveRef",
                "#",
            ),
        ] {
            let schema: Value = json!({
                "$schema": dialect,
                "$id": "https://example.com/tree",
                anchor: value,
                "anyOf": [
                    {"properties": {"child": {reference: target}, "later": {"const": 1}}},
                    {"properties": {"child": {reference: target}, "later": {"const": 2}}}
                ]
            });
            assert_linear(&schema, &json!({"later": 2}));
        }
    }

    #[test]
    fn arrays_are_linear() {
        let compiled: CompiledSchema = compile(&json!({"anyOf": [
            {"prefixItems": [{"$ref": "#"}, {"const": 1}]},
            {"prefixItems": [{"$ref": "#"}, {"const": 2}]}
        ]}));
        let instance: Value = (0..DEEP).fold(json!([]), |inner, _| json!([inner, 2]));
        let expected: (bool, bool) = (true, true);
        let mut valid: bool = false;
        let linear: bool = is_linear(|| valid = compiled.validate(&instance).is_ok());
        let actual: (bool, bool) = (valid, linear);
        assert_eq!(expected, actual);
    }

    #[test]
    fn verdict_of_a_deep_invalid_instance_is_linear() {
        let compiled: CompiledSchema = compile(&closed_objects("anyOf"));
        let mut instance: Value = json!({"neither": 1});
        for _ in 0..DEEP {
            instance = json!({"or": 1, "child": instance});
        }
        let expected: (bool, bool) = (false, true);
        let mut valid: bool = true;
        let linear: bool = is_linear(|| valid = compiled.is_valid(&instance));
        let actual: (bool, bool) = (valid, linear);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_cycle_through_a_member_compiled_before_its_parent_is_found() {
        // `#/$defs/A/properties/child` is reached by reference first, so the cycle's only step
        // back to an earlier node is a `properties` one.
        let compiled: CompiledSchema = compile(&json!({
            "$ref": "#/$defs/A/properties/child",
            "$defs": {"A": {"properties": {"child": {"allOf": [
                {"$ref": "#/$defs/A"},
                {"$ref": "#/$defs/A"}
            ]}}}}
        }));
        assert!(compiled.remembers);
    }

    #[test]
    fn schemas_with_one_way_round_remember_nothing() {
        for schema in [
            json!({"properties": {"next": {"$ref": "#"}}}),
            json!({"properties": {"next": {"anyOf": [{"type": "null"}, {"$ref": "#"}]}}}),
            json!({"properties": {"left": {"$ref": "#"}, "right": {"$ref": "#"}}}),
            json!({"items": {"$ref": "#"}, "additionalProperties": {"$ref": "#"}}),
            json!({"properties": {"a": {"anyOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/A"}]}},
                "$defs": {"A": {"properties": {"b": {"type": "object"}}}}}),
        ] {
            assert!(!compile(&schema).remembers, "{schema}");
        }
    }

    /// Everything the evaluator says about `instance`, with the first error and the errors up to
    /// a few limits.
    fn results(compiled: &mut CompiledSchema, instance: &Value) -> Vec<Vec<ValidationError>> {
        let mut results: Vec<Vec<ValidationError>> = vec![
            compiled.validate(instance).err().unwrap_or_default(),
            compiled.iter_errors(instance).take(1).collect(),
        ];
        assert_eq!(results[0].is_empty(), compiled.is_valid(instance));
        for limit in [1, 2, 5] {
            compiled.max_errors = std::num::NonZeroUsize::new(limit);
            results.push(compiled.validate(instance).err().unwrap_or_default());
        }
        compiled.max_errors = None;
        results
    }

    /// Asserts that `compiled` says the same about `instance` when it remembers nothing, and
    /// that remembering saved some evaluations.
    fn assert_same_without_remembering(compiled: CompiledSchema, instance: &Value) {
        assert!(same_without_remembering(compiled, instance) > 0);
    }

    /// Asserts that `compiled` says the same about `instance` when it remembers nothing, and
    /// gives how many evaluations remembering saved.
    fn same_without_remembering(mut compiled: CompiledSchema, instance: &Value) -> usize {
        let count = || NODES.with(std::cell::Cell::get);
        let start: usize = count();
        let actual: Vec<Vec<ValidationError>> = results(&mut compiled, instance);
        let remembering: usize = count() - start;
        for node in &mut compiled.nodes {
            node.remembers = false;
        }
        compiled.remembers = false;
        let expected: Vec<Vec<ValidationError>> = results(&mut compiled, instance);
        assert_eq!(expected, actual);
        count() - start - 2 * remembering
    }

    #[test]
    fn depth_guard_fires_at_the_same_limits() {
        // The branch that evaluates `child` second needs more levels, then fewer: a verdict found
        // where it fits must not be used where it does not, nor a failure of the guard where it
        // does. The closed object undoes the guard its unknown member makes irrelevant.
        let deeper = |branch: Value| json!({"allOf": [{"allOf": [branch]}]});
        let unions: [Value; 2] = [
            json!({"anyOf": [
                with_child(&json!({"properties": {"later": {"const": 1}}})),
                deeper(with_child(&json!({})))
            ]}),
            json!({"anyOf": [
                deeper(with_child(&json!({
                    "properties": {"and": true},
                    "additionalProperties": false
                }))),
                with_child(&json!({}))
            ]}),
        ];
        let instance: Value = chain(&json!({"later": 2}), 11);
        for schema in unions {
            let saved: usize = (20..70)
                .map(|max_depth| {
                    let mut compiled: CompiledSchema = compile(&schema);
                    compiled.max_depth = max_depth;
                    same_without_remembering(compiled, &instance)
                })
                .sum();
            assert!(saved > 0);
        }
    }

    #[test]
    fn a_failure_of_the_depth_guard_is_not_remembered() {
        // The first branch reaches the limit below `child`, then its unknown member undoes that.
        // The second enters the same `child` less deep, where it fits.
        let schema: Value = json!({
            "allOf": [
                {"properties": {"start": {"items": {"type": "integer"}}}},
                {"properties": {"value": {"$ref": "#/$defs/value"}}}
            ],
            "$defs": {"value": {"anyOf": [
                {"allOf": [{"allOf": [{"allOf": [{
                    "properties": {"child": {"$ref": "#/$defs/value"}, "and": true},
                    "additionalProperties": false
                }]}]}]},
                {"properties": {"child": {"$ref": "#/$defs/value"}}}
            ]}}
        });
        let instance: Value = json!({
            "start": vec![1; 2000],
            "value": chain(&json!({"or": 1}), 12)
        });
        for max_depth in 10..80 {
            let mut compiled: CompiledSchema = compile(&schema);
            compiled.max_depth = max_depth;
            same_without_remembering(compiled, &instance);
        }
    }

    #[test]
    fn failures_after_remembering_starts_give_the_same_errors() {
        // The valid chain takes the evaluation past the threshold before the invalid one.
        let bad: Value = json!({"or": 1, "child": {"or": 1.5, "child": {"or": 0.5}}});
        for union in ["anyOf", "oneOf"] {
            let schema: Value = json!({
                "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {union: [
                    {"properties": {"child": {"$ref": "#/$defs/A"}, "or": {"minimum": 5}}},
                    {"properties": {"child": {"$ref": "#/$defs/A"}, "or": {"type": "integer"}}}
                ]}}
            });
            let instance: Value = json!({"a": chain(&json!({"or": 1}), 11), "b": bad});
            assert_same_without_remembering(compile(&schema), &instance);
        }
    }

    #[test]
    fn a_verdict_is_not_shared_between_dynamic_scopes() {
        // Both references evaluate the same items by the same nodes; only `strict` limits them.
        let entry = |name: &str, extra: Value| {
            json!({
                "$id": format!("https://example.com/{name}"),
                "$dynamicAnchor": "node",
                "$ref": "tree",
                "properties": extra
            })
        };
        let compiled: CompiledSchema = compile(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "allOf": [{"$ref": "loose"}, {"$ref": "strict"}],
            "$defs": {
                "tree": {
                    "$id": "https://example.com/tree",
                    "$dynamicAnchor": "node",
                    "allOf": [
                        {"properties": {"children": {"$ref": "#/$defs/list"}}},
                        {"properties": {"children": {"$ref": "#/$defs/list"}}}
                    ],
                    "$defs": {"list": {"items": {"properties": {
                        "node": {"$dynamicRef": "#node"}
                    }}}}
                },
                "loose": entry("loose", json!({})),
                "strict": entry("strict", json!({"value": {"type": "integer"}}))
            }
        }));
        // Large enough to be worth remembering.
        let child = |value: Value| {
            let mut node: Value = json!({"value": value});
            for index in 0..20 {
                node[format!("other{index}")] = json!(index);
            }
            json!({"node": node})
        };
        let mut children: Vec<Value> = vec![child(json!(1)); 100];
        children.push(child(json!("text")));
        assert_same_without_remembering(compiled, &json!({"children": children}));
    }

    #[test]
    fn a_remembered_member_still_counts_as_evaluated() {
        let compiled: CompiledSchema = compile(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "anyOf": [
                with_child(&json!({"properties": {"or": {"const": 2}}})),
                with_child(&json!({"properties": {"or": true}}))
            ],
            "unevaluatedProperties": false
        }));
        assert_same_without_remembering(compiled, &chain(&json!({"or": 1}), 11));
    }

    #[test]
    fn an_in_place_verdict_is_not_taken_for_an_item_verdict() {
        // `item` refuses what it accepts itself. In place the loop guard cuts the inner reference,
        // so that evaluation passes where the item's own fails, and only the latter counts.
        let compiled: CompiledSchema = compile(&json!({
            "allOf": [{"$ref": "#/$defs/list"}, {"$ref": "#/$defs/list"}],
            "$defs": {"list": {"items": {
                "not": {"$ref": "#/$defs/list/items"},
                "properties": {"child": {"allOf": [
                    {"$ref": "#/$defs/list/items"},
                    {"$ref": "#/$defs/list/items"}
                ]}}
            }}}
        }));
        let instance: Value = Value::Array(vec![json!({}); 1500]);
        assert!(compiled.remembers);
        same_without_remembering(compiled, &instance);
    }

    #[test]
    fn a_remembered_value_keeps_its_union_choice() {
        let compiled: CompiledSchema = compile(&closed_objects("anyOf"));
        let instance: Value = chain(&json!({"or": 1}), DEEP);
        let Some(Keyword::AnyOf(union)) = compiled.node(compiled.root).keywords.first() else {
            panic!("the root is a union");
        };
        let (_, choices) = compiled.validate_recording_at(&[compiled.root], &instance);
        let mut value: Option<&Value> = Some(&instance);
        let expected: Vec<Option<u32>> = vec![Some(1); DEEP + 1];
        let mut actual: Vec<Option<u32>> = Vec::new();
        while let Some(at) = value {
            actual.push(
                choices
                    .get(choice_key(at, union))
                    .map(|choice| choice.branch),
            );
            value = at.get("child");
        }
        assert_eq!(expected, actual);
    }

    /// How many nodes `check` evaluates in full.
    fn evaluations(check: impl FnOnce()) -> usize {
        let before: usize = NODES.with(std::cell::Cell::get);
        check();
        NODES.with(std::cell::Cell::get) - before
    }

    #[test]
    fn a_verdict_is_not_shared_when_only_an_inner_resource_differs() {
        // `outer` is outermost both times and declares only `other`. `node` is up to the resource
        // entered second, `loose` or `strict`.
        let entry = |name: &str, extra: Value| {
            json!({
                "$id": format!("https://example.com/{name}"),
                "$dynamicAnchor": "node",
                "$ref": "tree",
                "properties": extra
            })
        };
        let compiled: CompiledSchema = compile(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/outer",
            "allOf": [{"$ref": "loose"}, {"$ref": "strict"}],
            "properties": {"unused": {"$dynamicRef": "#other"}},
            "$defs": {
                "other": {"$dynamicAnchor": "other"},
                "tree": {
                    "$id": "https://example.com/tree",
                    "$dynamicAnchor": "node",
                    "allOf": [
                        {"properties": {"child": {"$ref": "#/$defs/link"}}},
                        {"properties": {"child": {"$ref": "#/$defs/link"}}}
                    ],
                    "$defs": {"link": {"$dynamicRef": "#node"}}
                },
                "loose": entry("loose", json!({})),
                "strict": entry("strict", json!({"value": {"type": "integer"}}))
            }
        }));
        let mut instance: Value = chain(&json!({"value": 1}), 12);
        instance["child"]["child"]["child"]["value"] = json!("text");
        assert_same_without_remembering(compiled, &instance);
    }

    #[test]
    fn many_dynamic_scopes_are_told_apart() {
        // Comparing each scope with every other would take hours.
        let resources: Vec<Value> = (0..36)
            .map(|index| json!({"$id": index.to_string(), "$dynamicAnchor": "node", "items": {"$dynamicRef": "#node"}}))
            .collect();
        let compiled: CompiledSchema = compile(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "allOf": resources
        }));
        let mut resources: Vec<Scope> = compiled.dynamic_anchors.keys().copied().collect();
        resources.sort_unstable();
        assert_eq!(36, resources.len());
        let count: usize = 200_000;
        let mut verdicts: Verdicts = Verdicts::default();
        let verdict = |index: usize| Verdict {
            valid: index.is_multiple_of(2),
            depth: 1,
            levels: 1,
            work: 100,
        };
        let scope = |index: usize| -> Vec<Scope> {
            (0..18)
                .map(|bit| resources[2 * bit + ((index >> bit) & 1)])
                .collect()
        };
        for index in 0..count {
            verdicts.scope = scope(index);
            verdicts.remember(compiled.root, 8, verdict(index));
        }
        let expected: Vec<Option<bool>> = (0..count)
            .map(|index| Some(index.is_multiple_of(2)))
            .collect();
        let actual: Vec<Option<bool>> = (0..count)
            .map(|index| {
                verdicts.scope = scope(index);
                verdicts
                    .recall(compiled.root, 8, 1, false)
                    .map(|found| found.valid)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn unions_deeper_than_the_depth_limit_are_not_exponential() {
        for union in ["anyOf", "oneOf"] {
            let mut compiled: CompiledSchema = compile(&closed_objects(union));
            compiled.max_depth = 60;
            let instance: Value = chain(&json!({"or": 1}), 127);
            assert!(is_linear(|| assert!(!compiled.is_valid(&instance))));
            assert!(is_linear(|| assert!(compiled.validate(&instance).is_err())));
        }
    }

    /// `count` values that repeat nothing, each worth a few lookups.
    fn siblings(count: usize) -> Value {
        Value::Array(vec![json!({"or": 1, "child": {"or": 1}}); count])
    }

    /// A union with two ways round whose values can hold `siblings`.
    fn union_with_siblings() -> Value {
        let branch = |or: Value| {
            json!({"properties": {
                "before": {"items": {"$ref": "#/$defs/plain"}},
                "child": {"$ref": "#"},
                "later": {"items": {"$ref": "#/$defs/plain"}},
                "or": or
            }})
        };
        json!({
            "anyOf": [branch(json!({"const": 2})), branch(json!(true))],
            // In a cycle with two ways round of its own, but always done by the first.
            "$defs": {"plain": {"anyOf": [
                {"properties": {"child": {"$ref": "#/$defs/plain"}}},
                {"properties": {"child": {"$ref": "#/$defs/plain"}}}
            ]}}
        })
    }

    #[test]
    fn repeats_that_start_after_remembering_was_given_up_are_linear() {
        let compiled: CompiledSchema = compile(&union_with_siblings());
        let mut instance: Value = chain(&json!({"or": 1}), 40);
        instance["before"] = siblings(5000);
        let actual: usize = evaluations(|| assert!(compiled.is_valid(&instance)));
        assert!(actual < 200_000, "{actual}");
    }

    #[test]
    fn repeats_among_many_values_that_do_not_repeat_are_linear() {
        // More of them per level than the first trial has lookups.
        for member in ["before", "later"] {
            let compiled: CompiledSchema = compile(&union_with_siblings());
            let instance: Value = chain(&json!({"or": 1, member: siblings(200)}), 12);
            let actual: usize = evaluations(|| assert!(compiled.is_valid(&instance)));
            assert!(actual < 1_000_000, "{member}: {actual}");
        }
    }

    #[test]
    fn a_document_that_repeats_nothing_is_not_remembered() {
        let mut verdicts: Verdicts = Verdicts::default();
        let node = compile(&json!({})).root;
        let mut work: u64 = REMEMBER_AFTER;
        for (lookups, address) in (0_u64..).zip(0..1_000_000) {
            work += 1;
            if let Some(resume) = verdicts.pause(work) {
                work = resume;
                assert!(lookups <= work / 16, "{lookups} lookups for {work} work");
            }
            assert!(verdicts.recall(node, address, 1, false).is_none());
        }
        assert!(verdicts.round > 8);
    }

    #[test]
    fn an_evaluation_that_spans_a_pause_is_not_remembered() {
        // Remembering is given up in `before`, so nothing notes how deep `deep` goes, and `later`
        // is work enough for it to start again. The second reference to `value` is entered deeper,
        // where some depth limits still fit all but `deep`.
        let schema: Value = json!({
            "allOf": [
                {"properties": {"start": {"items": {"type": "integer"}}}},
                {"$ref": "#/$defs/holder"},
                {"allOf": [{"allOf": [{"allOf": [{"$ref": "#/$defs/holder"}]}]}]}
            ],
            "$defs": {
                "holder": {"properties": {"value": {"$ref": "#/$defs/value"}}},
                "value": {"allOf": [
                    {"properties": {"before": {"items": {"$ref": "#/$defs/plain"}}}},
                    {"properties": {"deep": {"$ref": "#/$defs/list"}}},
                    {"properties": {"later": {"items": {"type": "integer"}}}},
                    {"$ref": "#/$defs/holder"},
                    {"$ref": "#/$defs/holder"}
                ]},
                "list": {"properties": {"child": {"$ref": "#/$defs/list"}}},
                "plain": {"anyOf": [
                    {"properties": {"child": {"$ref": "#/$defs/plain"}}},
                    {"properties": {"child": {"$ref": "#/$defs/plain"}}}
                ]}
            }
        });
        let instance: Value = json!({"start": vec![1; 2000], "value": {
            "before": siblings(400),
            "deep": chain(&json!({}), 40),
            "later": vec![1; 200_000]
        }});
        // The first reference fits from 87 levels on and the second from 91.
        for max_depth in 84..94 {
            let mut compiled: CompiledSchema = compile(&schema);
            compiled.max_depth = max_depth;
            same_without_remembering(compiled, &instance);
        }
    }

    #[test]
    fn a_leaf_below_a_remembered_value_counts_towards_the_depth_limit() {
        // The items are checked without entering a node: two levels below `list`, or four with a
        // reference at each, or five when the last is to a union.
        let schema = |items: Value| -> Value {
            let branch = |or: Value| {
                json!({"properties": {
                    "child": {"$ref": "#"},
                    "list": {"items": items},
                    "or": or
                }})
            };
            json!({
                "$defs": {
                    "integer": {"type": "integer"},
                    "integers": {"items": {"$ref": "#/$defs/integer"}},
                    "mode": {"oneOf": [{"enum": ["on"]}, {"enum": ["off"]}]},
                    "modes": {"items": {"$ref": "#/$defs/mode"}}
                },
                "anyOf": [
                    branch(json!({"const": 2})),
                    {"allOf": [{"allOf": [branch(json!(true))]}]}
                ]
            })
        };
        let integers: Value = json!([[1, 2, 3], [4, 5, 6]]);
        for (items, list) in [
            (json!({"items": {"type": "integer"}}), &integers),
            (json!({"$ref": "#/$defs/integers"}), &integers),
            (
                json!({"$ref": "#/$defs/modes"}),
                &json!([["on", "off"], ["on"]]),
            ),
        ] {
            let mut instance: Value = json!({"or": 1, "list": list});
            for _ in 0..11 {
                instance = json!({"or": 1, "child": instance});
            }
            let schema: Value = schema(items);
            let saved: usize = (20..70)
                .map(|max_depth| {
                    let mut compiled: CompiledSchema = compile(&schema);
                    compiled.max_depth = max_depth;
                    same_without_remembering(compiled, &instance)
                })
                .sum();
            assert!(saved > 0, "{schema}");
        }
    }

    #[test]
    fn a_large_array_below_a_few_levels_is_checked_once() {
        let branch = |name: &str| {
            json!({
                "properties": {
                    "child": {"$ref": "#"},
                    "list": {"type": "array", "items": {"type": "integer"}},
                    name: true
                },
                "additionalProperties": false
            })
        };
        let compiled: CompiledSchema = compile(&json!({"anyOf": [branch("and"), branch("or")]}));
        let mut instance: Value = json!({"or": 1, "list": vec![1; 5000]});
        for _ in 0..8 {
            instance = json!({"or": 1, "child": instance});
        }
        let actual: usize = evaluations(|| assert!(compiled.is_valid(&instance)));
        assert!(actual < 100, "{actual}");
    }

    #[test]
    fn cycles_that_lead_to_one_another_are_linear() {
        let mut definitions: Value = json!({"A4": {}});
        for index in 0..4 {
            definitions[format!("A{index}")] = json!({
                "properties": {"child": {"$ref": format!("#/$defs/A{index}")}},
                "allOf": [{"$ref": format!("#/$defs/A{}", index + 1)}]
            });
        }
        let compiled: CompiledSchema =
            compile(&json!({"$ref": "#/$defs/A0", "$defs": definitions}));
        let instance: Value = chain(&json!({"value": 1}), DEEP);
        assert!(is_linear(|| assert!(compiled.is_valid(&instance))));
    }

    /// How many nodes `schema` evaluates in full to find [`DEEP`] levels of `{}` valid.
    fn evaluations_of_a_chain(schema: &Value) -> usize {
        let compiled: CompiledSchema = compile(schema);
        let instance: Value = chain(&json!({}), DEEP);
        evaluations(|| assert!(compiled.is_valid(&instance)))
    }

    #[test]
    fn a_cycle_only_a_dynamic_reference_leads_to_is_linear() {
        // `n` goes round by its member and by `t1`, and its reference resolves to `t2`, which
        // does not lead back.
        let actual: usize = evaluations_of_a_chain(&json!({
            "$id": "https://example.com/root",
            "$ref": "n",
            "$defs": {
                "t2": {"$dynamicAnchor": "a", "properties": {"child": {"$ref": "#/$defs/t2"}}},
                "n": {
                    "$id": "n",
                    "$dynamicRef": "#a",
                    "properties": {"child": {"$ref": "n"}},
                    "$defs": {"t1": {"$dynamicAnchor": "a", "$ref": "n"}}
                }
            }
        }));
        assert!(actual < 2000, "{actual}");
    }

    #[test]
    fn a_cycle_only_a_recursive_reference_leads_to_is_linear() {
        // `n` is entered from within `t2`, so its reference resolves to `t2`, which does not lead
        // back.
        let actual: usize = evaluations_of_a_chain(&json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/root",
            "$ref": "t2#/$defs/entry",
            "$defs": {
                "t2": {
                    "$id": "t2",
                    "$recursiveAnchor": true,
                    "properties": {"child": {"$ref": "#"}},
                    "$defs": {"entry": {"$ref": "n"}}
                },
                "n": {
                    "$id": "n",
                    "$recursiveAnchor": true,
                    "$recursiveRef": "#",
                    "properties": {"child": {"$ref": "n"}}
                }
            }
        }));
        assert!(actual < 2000, "{actual}");
    }

    #[test]
    fn a_cycle_only_an_else_or_a_member_leads_to_is_linear() {
        let other: Value = json!({"properties": {"child": {"$ref": "#/$defs/other"}}});
        for branch in [
            json!({
                "if": {"required": ["missing"]},
                "then": {"$ref": "#"},
                "else": {"$ref": "#/$defs/other"}
            }),
            json!({"properties": {
                "missing": {"$ref": "#"},
                "child": {"$ref": "#/$defs/other"}
            }}),
        ] {
            let actual: usize = evaluations_of_a_chain(&json!({
                "allOf": [branch, with_child(&json!({}))],
                "$defs": {"other": other}
            }));
            assert!(actual < 2000, "{branch}: {actual}");
        }
    }

    #[test]
    fn edges_grow_with_dynamic_anchors_plus_references() {
        let edges = |count: usize, dialect: &str, reference: &Value| -> usize {
            let mut definitions: Value = json!({});
            for index in 0..count {
                let mut resource: Value = reference.clone();
                resource["$id"] = json!(format!("https://example.com/{index}"));
                definitions[format!("d{index}")] = resource;
            }
            let compiled: CompiledSchema = compile(&json!({
                "$schema": dialect,
                "$id": "https://example.com/root",
                "properties": (0..count)
                    .map(|index| (index.to_string(), json!({"$ref": index.to_string()})))
                    .collect::<serde_json::Map<String, Value>>(),
                "$defs": definitions
            }));
            Graph::new(&compiled).edges.len()
        };
        let dialects: [(&str, Value); 2] = [
            (
                "https://json-schema.org/draft/2020-12/schema",
                json!({"$dynamicAnchor": "node", "properties": {"child": {"$dynamicRef": "#node"}}}),
            ),
            (
                "https://json-schema.org/draft/2019-09/schema",
                json!({"$recursiveAnchor": true, "properties": {"child": {"$recursiveRef": "#"}}}),
            ),
        ];
        for (dialect, reference) in dialects {
            let few: usize = edges(50, dialect, &reference);
            let many: usize = edges(100, dialect, &reference);
            assert!(few >= 150, "{dialect}: {few}");
            assert!(many <= 2 * few, "{dialect}: {few} edges, then {many}");
        }
    }
}
