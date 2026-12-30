//! Passes over a built [`TypeGraph`], run in this order by the backend:
//!
//! 0. [`collapse_wrapper_cycles`]: an `Option` / `Box` cycle (no type information) becomes any
//!    value.
//! 1. [`order_variants`]: integers before numbers in every union (serde tries untagged variants
//!    in order, and a number variant would capture integers).
//! 2. [`record_variant_targets`]: what each union validates its variants against, as built.
//! 3. [`flatten_options`]: an `Option` of an `Option` becomes one `Option`.
//! 4. [`dedup`]: structurally identical nodes become one (partition refinement, so it is exact
//!    on recursive types too).
//! 5. [`name_container_cycles`]: a name for one node of each cycle that has no named node (an
//!    array of itself), so its Rust type does not contain itself.
//! 6. [`break_cycles`]: a `Box` on each back-edge that would make a type contain itself by value.
//! 7. [`in_place_loops`]: marks the unions that reach themselves through their variants, whose
//!    reading guards against reading the same value again.
//! 8. [`box_large_values`]: a `Box` on each field or union variant holding a large struct or
//!    union by value.
//! 9. [`reachable`]: which nodes each schema uses, for placement in shared or per-schema output.
//!
//! Every pass is iterative (explicit stacks and work lists).

use super::{
    Annotations, NameProposal, NameTier, TypeGraph, TypeId, TypeNode, UnionKind, ValidationTarget,
    VariantTarget, scalar_json_type,
};
use crate::code_gen::settings::DedupeMode;
use crate::json_schema::JsonType;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

/// Puts integer variants before number variants in every union, keeping the rest in order.
pub(crate) fn order_variants(graph: &mut TypeGraph) {
    for index in 0..graph.nodes.len() {
        let TypeNode::Union(ref union) = graph.nodes[index] else {
            continue;
        };
        let kinds: Vec<Option<JsonType>> = union
            .variants
            .iter()
            .map(|v| scalar_json_type(graph.node(graph.peel(v.ty))))
            .collect();
        let Some(first_number) = kinds.iter().position(|k| *k == Some(JsonType::Number)) else {
            continue;
        };
        let TypeNode::Union(ref mut union) = graph.nodes[index] else {
            continue;
        };
        let mut variants = std::mem::take(&mut union.variants).into_iter().zip(kinds);
        let mut ordered = Vec::new();
        let mut integers = Vec::new();
        let mut rest = Vec::new();
        for (i, (variant, kind)) in variants.by_ref().enumerate() {
            if i < first_number {
                ordered.push(variant);
            } else if kind == Some(JsonType::Integer) {
                integers.push(variant);
            } else {
                rest.push(variant);
            }
        }
        ordered.extend(integers);
        ordered.extend(rest);
        union.variants = ordered;
    }
}

/// Replaces every cycle made only of `Option` / `Box` nodes (a value that is optional of
/// itself, e.g. `{"anyOf": [{"$ref": "#"}, {"type": "null"}]}`) with [`TypeNode::Any`]: it holds
/// no type information, like a pure `$ref` loop. Runs first, so later passes can peel wrappers
/// without a visited set.
pub(crate) fn collapse_wrapper_cycles(graph: &mut TypeGraph) {
    // 0: unvisited, 1: on the current chain, 2: done.
    let mut state: Vec<u8> = vec![0; graph.nodes.len()];
    for start in 0..graph.nodes.len() {
        if state[start] != 0 {
            continue;
        }
        let mut chain: Vec<usize> = Vec::new();
        let mut current: usize = start;
        loop {
            match state[current] {
                0 => {
                    state[current] = 1;
                    chain.push(current);
                    match graph.nodes[current] {
                        TypeNode::Option(inner) | TypeNode::Box(inner) => current = inner.index(),
                        _ => break,
                    }
                }
                1 => {
                    // `current` is on this chain: everything from it on is a wrapper cycle.
                    let from: usize = chain.iter().position(|&i| i == current).unwrap_or(0);
                    for &i in &chain[from..] {
                        graph.nodes[i] = TypeNode::Any;
                    }
                    break;
                }
                _ => break,
            }
        }
        for i in chain {
            state[i] = 2;
        }
    }
}

/// Makes every `Option` of an `Option` one `Option` of the innermost value: "`X` or null" for an
/// `X` that allows null itself (`{"anyOf": [{"$ref": "#/$defs/Name"}, {"type": "null"}]}` with a
/// nullable `Name`). Both levels hold only JSON `null`, and reading never gives `Some(None)`.
/// Runs after [`record_variant_targets`], since a union validates such a branch at the outer
/// `Option`'s own schemas, and relies on [`collapse_wrapper_cycles`], which left every `Option`
/// chain an end. Linear: a flattened `Option` holds the innermost value directly, so a later walk
/// that meets it takes one more step.
pub(crate) fn flatten_options(graph: &mut TypeGraph) {
    let mut chain: Vec<usize> = Vec::new();
    for start in 0..graph.nodes.len() {
        let mut current: usize = start;
        while let TypeNode::Option(inner) = graph.nodes[current] {
            chain.push(current);
            current = inner.index();
        }
        let value: TypeId = TypeId(u32::try_from(current).expect("fewer than 2^32 nodes"));
        for i in chain.drain(..) {
            graph.nodes[i] = TypeNode::Option(value);
        }
    }
}

/// The parts of a node's identity that are not its children, as text (deterministic and
/// cheap to hash). `mode` decides whether documentation takes part; a schema `default` always
/// does (it is recorded only when it becomes an `impl Default`).
fn local_signature(node: &TypeNode, mode: DedupeMode) -> String {
    let annotations = |a: &Annotations| -> String {
        let default: String = a
            .default
            .as_ref()
            .map_or_else(String::new, |d: &serde_json::Value| format!("|default={d}"));
        let docs: String = match mode {
            DedupeMode::Full => format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                a.title,
                a.description,
                a.comment,
                a.examples.as_ref().map(|e| serde_json::to_string(e).ok()),
                a.deprecated,
                a.id
            ),
            DedupeMode::Functional | DedupeMode::Disabled => format!("{:?}", a.title),
        };
        docs + &default
    };
    match node {
        TypeNode::Object(o) => {
            let fields: Vec<String> = o
                .fields
                .iter()
                .map(|f| {
                    let docs: String = match mode {
                        DedupeMode::Full => format!("{:?}|{:?}", f.description, f.deprecated),
                        DedupeMode::Functional | DedupeMode::Disabled => String::new(),
                    };
                    format!(
                        "{:?}|{}|{:?}|{docs}",
                        f.json_key,
                        f.required,
                        f.default.as_ref().map(ToString::to_string)
                    )
                })
                .collect();
            format!(
                "object|{fields:?}|{}|{}|{}|{}",
                o.deny_unknown,
                o.additional.is_some(),
                o.rest.is_some(),
                annotations(&o.annotations)
            )
        }
        TypeNode::Enum(e) => {
            let values: Vec<String> = e.values.iter().map(ToString::to_string).collect();
            format!("enum|{values:?}|{}", annotations(&e.annotations))
        }
        TypeNode::Union(u) => {
            let titles: Vec<(&Option<String>, &Option<String>)> =
                u.variants.iter().map(|v| (&v.title, &v.label)).collect();
            let mut signature: String = format!(
                "union|{:?}|{titles:?}|{}",
                u.kind,
                annotations(&u.annotations)
            );
            // Only a tagged union (`Discriminators::Tagged`) has a tag; others keep their
            // signature.
            if let Some(tag) = &u.tag {
                let values: Vec<(&Vec<String>, bool)> = u
                    .variants
                    .iter()
                    .map(|v| (&v.tag_values, v.tag_default))
                    .collect();
                let _ = write!(signature, "|tag|{tag:?}|{values:?}");
            }
            signature
        }
        TypeNode::Pending
        | TypeNode::Any
        | TypeNode::Null
        | TypeNode::Boolean
        | TypeNode::Integer(..)
        | TypeNode::Number
        | TypeNode::String { .. }
        | TypeNode::Array { .. }
        | TypeNode::Map { .. }
        | TypeNode::Option(_)
        | TypeNode::Box(_)
        | TypeNode::External { .. } => {
            // Children are compared by class; drop them from the local text.
            let mut copy: TypeNode = node.clone();
            for child in copy.children_mut() {
                *child = TypeId(0);
            }
            format!("{copy:?}")
        }
    }
}

/// Each node's own content ([`local_signature`]) as a number: equal numbers, equal content.
/// Computed once for [`merge_candidates`] and [`dedup`]; empty with [`DedupeMode::Disabled`].
pub(crate) fn local_classes(graph: &TypeGraph, mode: DedupeMode) -> Vec<u32> {
    if mode == DedupeMode::Disabled {
        return Vec::new();
    }
    let mut ids: HashMap<String, u32> = HashMap::new();
    graph
        .nodes
        .iter()
        .map(|node| {
            let next: u32 = u32::try_from(ids.len()).expect("fewer than 2^32 classes");
            *ids.entry(local_signature(node, mode)).or_insert(next)
        })
        .collect()
}

/// The nodes whose validation must be compared for [`dedup`]: a node with a target whose own
/// content (`local`, from [`local_classes`]) equals another node's with a different target. Every
/// other node either merges with no one, or only with nodes of the same target, so its location
/// identity ([`ValidationTarget::key`]) decides as well, without compiling its schema.
pub(crate) fn merge_candidates(graph: &TypeGraph, local: &[u32]) -> Vec<bool> {
    // Per local class: the first target key seen, and whether a second one differs.
    let mut groups: HashMap<u32, (String, bool)> = HashMap::new();
    for (target, &class) in graph.targets.iter().zip(local) {
        if let Some(target) = target {
            let key: String = target.key();
            groups
                .entry(class)
                .and_modify(|(first, differs)| *differs |= *first != key)
                .or_insert((key, false));
        }
    }
    graph
        .targets
        .iter()
        .zip(local)
        .map(|(target, class)| target.is_some() && groups[class].1)
        .collect()
}

/// Merges structurally identical nodes. Nodes start in classes by [`local_signature`] and, for a
/// node with a validation target, its validation key (`validation_keys`, one per node or empty:
/// two self-validating types merge only when they validate the same); `local` holds the
/// signatures as [`local_classes`] numbers it, and is empty with [`DedupeMode::Disabled`].
/// Classes are split by their children's classes until stable (partition refinement), so two
/// recursive types are equal exactly when their unfoldings are. Every id in the graph is then
/// rewritten to its class's lowest id, and name proposals are pooled there. Returns, per node, the
/// node it was merged into (its own id when it was not; empty with [`DedupeMode::Disabled`], where
/// nothing is merged).
pub(crate) fn dedup(
    graph: &mut TypeGraph,
    local: &[u32],
    validation_keys: &[Option<String>],
) -> Vec<TypeId> {
    if local.is_empty() {
        return Vec::new();
    }
    let mut class: Vec<u32> = {
        let mut ids: HashMap<(u32, Option<&str>), u32> = HashMap::new();
        local
            .iter()
            .enumerate()
            .map(|(i, &own)| {
                let next: u32 = u32::try_from(ids.len()).expect("fewer than 2^32 classes");
                let key: Option<&str> = validation_keys.get(i).and_then(Option::as_deref);
                *ids.entry((own, key)).or_insert(next)
            })
            .collect()
    };
    let mut count: usize = class.iter().collect::<BTreeSet<_>>().len();
    loop {
        let mut ids: HashMap<(u32, Vec<u32>), u32> = HashMap::new();
        let next_class: Vec<u32> = graph
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                let key: (u32, Vec<u32>) = (
                    class[i],
                    node.children().iter().map(|c| class[c.index()]).collect(),
                );
                let next: u32 = u32::try_from(ids.len()).expect("fewer than 2^32 classes");
                *ids.entry(key).or_insert(next)
            })
            .collect();
        let next_count: usize = ids.len();
        class = next_class;
        if next_count == count {
            break;
        }
        count = next_count;
    }
    // Representative: the lowest id of each class.
    let mut representative: HashMap<u32, TypeId> = HashMap::new();
    for (i, c) in class.iter().enumerate() {
        representative
            .entry(*c)
            .or_insert(TypeId(u32::try_from(i).expect("fewer than 2^32 nodes")));
    }
    let canon: Vec<TypeId> = class.iter().map(|c| representative[c]).collect();
    for (i, &target) in canon.iter().enumerate() {
        if target.index() != i {
            let moved = std::mem::take(&mut graph.proposals[i]);
            graph.proposals[target.index()].extend(moved);
        }
    }
    for node in &mut graph.nodes {
        for child in node.children_mut() {
            *child = canon[child.index()];
        }
    }
    for roots in &mut graph.schemas {
        roots.root = canon[roots.root.index()];
        for (_, id) in &mut roots.definitions {
            *id = canon[id.index()];
        }
    }
    canon
}

/// Records, per `anyOf` / `oneOf` union, its branches' validation targets as built, each with
/// the position of the variant that reads it: the union's walk built them, so the union's
/// registry resolves them and its compiled branches are their entries. Merging may give a
/// variant's type the target of an equivalent schema elsewhere, even in another document; the
/// union keeps validating its variants at its own branches.
pub(crate) fn record_variant_targets(graph: &mut TypeGraph) {
    let mut recorded: HashMap<TypeId, Vec<VariantTarget>> = HashMap::new();
    for (i, node) in graph.nodes.iter().enumerate() {
        if let TypeNode::Union(union) = node
            && union.kind != UnionKind::TypeArray
        {
            let mut targets: Vec<VariantTarget> = Vec::new();
            for (position, v) in union.variants.iter().enumerate() {
                if v.branches.is_empty() {
                    targets.push(branch_target(graph, position, v.ty));
                } else {
                    targets.extend(v.branches.iter().map(|t| VariantTarget {
                        position,
                        target: t.clone(),
                        nullable: false,
                    }));
                }
            }
            if targets.iter().any(|t| t.target.is_some()) {
                let id: TypeId = TypeId(u32::try_from(i).expect("fewer than 2^32 nodes"));
                recorded.insert(id, targets);
            }
        }
    }
    graph.variant_targets = recorded;
}

/// The target of a one-branch variant at `position`: the first one down its `Option` / `Box`
/// chain. The branch's own node is outermost, so a nullable branch (`Option<X>`) validates at
/// the branch, which accepts `null`, not at `X`, which rejects it; except a plain nullable union
/// (see [`TypeGraph::plain_nullables`]), which validates at `X` and takes `null` directly, so a
/// value is not checked against the union around `X` as well.
fn branch_target(graph: &TypeGraph, position: usize, mut id: TypeId) -> VariantTarget {
    if graph.plain_nullables.contains(&id)
        && let TypeNode::Option(inner) = graph.node(id)
        && let Some(target) = &graph.targets[inner.index()]
    {
        return VariantTarget {
            position,
            target: Some(target.clone()),
            nullable: true,
        };
    }
    let target: Option<ValidationTarget> = loop {
        if let Some(target) = &graph.targets[id.index()] {
            break Some(target.clone());
        }
        match graph.node(id) {
            TypeNode::Option(inner) | TypeNode::Box(inner) => id = *inner,
            _ => break None,
        }
    };
    VariantTarget {
        position,
        target,
        nullable: false,
    }
}

/// Gives the node inside each `Option` (a nullable `anyOf` / `oneOf`: `[X, {"type": "null"}]`)
/// the `Option`'s name proposals when it has none of its own. The definition key and title of a
/// nullable definition sit on the `Option` node, since the union's schema is the definition; the
/// branch `X` is requested from its own location, which proposes no name, so without this the
/// type it names would be `Unnamed`. A node that proposes a name keeps only its own, so a `$ref`
/// branch keeps its target's name.
pub(crate) fn name_option_inners(graph: &mut TypeGraph) {
    let usable = |proposals: &[NameProposal]| {
        proposals
            .iter()
            .filter(|p| p.tier < NameTier::SpareDefinition)
            .any(|p| p.text.chars().any(char::is_alphanumeric))
    };
    let unnamed: Vec<bool> = graph.proposals.iter().map(|p| !usable(p)).collect();
    for i in 0..graph.nodes.len() {
        let TypeNode::Option(inner) = graph.nodes[i] else {
            continue;
        };
        let target: TypeId = graph.peel(inner);
        if target.index() == i || !unnamed[target.index()] {
            continue;
        }
        let proposals: Vec<NameProposal> = graph.proposals[i].clone();
        graph.proposals[target.index()].extend(proposals);
    }
}

/// Makes one node of every cycle without a named node a recursive newtype
/// ([`TypeGraph::recursive_newtypes`]): an array or map of itself (`{"items": {"$ref": "#"}}`)
/// has no Rust type of its own (`type A = Vec<A>` is not valid Rust), and every later step stops
/// at named nodes. A depth-first walk over unnamed nodes, from each schema's root, then its
/// definitions, then the children of every named node it meets, names the node at each back-edge
/// (its first node that is not an `Option` / `Box`, since a field's type is read through those and
/// [`collapse_wrapper_cycles`] left every cycle one). Every cycle holds a back-edge, so none is
/// left unnamed; each node and edge is visited once. The named node takes the proposals of the
/// wrappers above it, so a nullable definition keeps its key.
pub(crate) fn name_container_cycles(graph: &mut TypeGraph) {
    // 0: unvisited, 1: on the current chain, 2: done.
    let mut state: Vec<u8> = vec![0; graph.nodes.len()];
    let mut pending: Vec<TypeId> = graph
        .schemas
        .iter()
        .flat_map(|s| std::iter::once(s.root).chain(s.definitions.iter().map(|(_, id)| *id)))
        .rev()
        .collect();
    // Frames: (node, its children, next one to examine).
    let mut stack: Vec<(TypeId, Vec<TypeId>, usize)> = Vec::new();
    while let Some(start) = pending.pop() {
        if state[start.index()] != 0 {
            continue;
        }
        if graph.is_named(start) {
            // A named node ends every chain through it: its children start their own.
            state[start.index()] = 2;
            pending.extend(graph.node(start).children().into_iter().rev());
            continue;
        }
        state[start.index()] = 1;
        stack.push((start, graph.node(start).children(), 0));
        while let Some((node, children, next)) = stack.last_mut() {
            let Some(&child) = children.get(*next) else {
                state[node.index()] = 2;
                stack.pop();
                continue;
            };
            *next += 1;
            match state[child.index()] {
                0 if graph.is_named(child) => pending.push(child),
                0 => {
                    state[child.index()] = 1;
                    stack.push((child, graph.node(child).children(), 0));
                }
                1 => {
                    let named: TypeId = graph.peel(child);
                    if !graph.recursive_newtypes[named.index()] {
                        graph.recursive_newtypes[named.index()] = true;
                        let mut wrapper: TypeId = child;
                        while wrapper != named {
                            let proposals = graph.proposals[wrapper.index()].clone();
                            graph.proposals[named.index()].extend(proposals);
                            wrapper = graph.node(wrapper).children()[0];
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// A by-value slot: (index in [`TypeNode::children`], the named node it holds).
type Slot = (usize, TypeId);

/// The ids a node holds by value (not behind `Vec`, map or `Box`), with `Option`s peeled: each
/// entry is (slot index in [`TypeNode::children`], target named node).
fn inline_slots(graph: &TypeGraph, node: &TypeNode) -> Vec<Slot> {
    let slots: Vec<TypeId> = match node {
        // `rest` comes right after the fields in `children()`: an object with `rest` has no
        // `additional`, so the slot numbers match.
        TypeNode::Object(o) => o.fields.iter().map(|f| f.ty).chain(o.rest).collect(),
        TypeNode::Union(u) => u.variants.iter().map(|v| v.ty).collect(),
        _ => Vec::new(),
    };
    slots
        .into_iter()
        .enumerate()
        .filter_map(|(slot, id)| {
            let id: TypeId = graph.peel(id);
            graph.is_named(id).then_some((slot, id))
        })
        .collect()
}

/// `id` with the named node at the bottom of its `Option` chain wrapped in `Box` (iterative:
/// the chain is rebuilt from the bottom up).
fn boxed(graph: &mut TypeGraph, id: TypeId) -> TypeId {
    let mut options: usize = 0;
    let mut bottom: TypeId = id;
    while let TypeNode::Option(inner) = graph.node(bottom) {
        bottom = *inner;
        options += 1;
    }
    let mut out: TypeId = graph.push(TypeNode::Box(bottom));
    for _ in 0..options {
        out = graph.push(TypeNode::Option(out));
    }
    out
}

/// Places a `Box` on every back-edge of a depth-first walk over by-value containment (struct
/// fields and union variants, through `Option`), so no type contains itself by value. `Vec`,
/// maps and `Box` already give indirection and are not followed. The walk starts at each
/// schema's root, then its definitions, and visits slots in order, so the boxed edges are the
/// same on every run.
pub(crate) fn break_cycles(graph: &mut TypeGraph) {
    let starts: Vec<TypeId> = graph
        .schemas
        .iter()
        .flat_map(|s| std::iter::once(s.root).chain(s.definitions.iter().map(|(_, id)| *id)))
        .collect();
    let mut visited: BTreeSet<TypeId> = BTreeSet::new();
    let mut active: BTreeSet<TypeId> = BTreeSet::new();
    // Frames: (node, its inline slots as found on entry, next one to examine). The slots are
    // fixed per frame: boxing a slot must not shift the ones after it.
    let mut stack: Vec<(TypeId, Vec<Slot>, usize)> = Vec::new();
    // Every node reachable by any edge is a potential start too (types behind `Vec` / maps).
    let mut pending: Vec<TypeId> = starts.into_iter().rev().collect();
    while let Some(start) = pending.pop() {
        if visited.contains(&start) {
            continue;
        }
        stack.push((start, inline_slots(graph, graph.node(start)), 0));
        visited.insert(start);
        active.insert(start);
        while let Some((node, slots, next)) = stack.last_mut() {
            let node: TypeId = *node;
            if *next >= slots.len() {
                // Done with this node: its non-inline children start their own walks.
                for child in graph.node(node).children().into_iter().rev() {
                    let target: TypeId = graph.peel(child);
                    if !visited.contains(&target) {
                        pending.push(target);
                    }
                }
                active.remove(&node);
                stack.pop();
                continue;
            }
            let (slot, target) = slots[*next];
            *next += 1;
            if active.contains(&target) {
                let original: TypeId = graph.node(node).children()[slot];
                let replacement: TypeId = boxed(graph, original);
                let mut node_value: TypeNode = graph.nodes[node.index()].clone();
                *node_value.children_mut()[slot] = replacement;
                graph.nodes[node.index()] = node_value;
            } else if visited.insert(target) {
                active.insert(target);
                let target_slots: Vec<Slot> = inline_slots(graph, graph.node(target));
                stack.push((target, target_slots, 0));
            }
        }
    }
}

/// The unions a union's variants are, through `Option` and `Box`: what reading the union reads
/// at the same value (a struct's fields and an array's items are other values).
fn in_place_successors(graph: &TypeGraph, id: TypeId) -> Vec<TypeId> {
    let TypeNode::Union(union) = graph.node(id) else {
        return Vec::new();
    };
    union
        .variants
        .iter()
        .map(|variant| graph.peel(variant.ty))
        .filter(|target: &TypeId| matches!(graph.node(*target), TypeNode::Union(_)))
        .collect()
}

/// Marks the unions on an in-place loop ([`TypeGraph::in_place_loops`]): the members of each
/// strongly connected component with a cycle, over the edges from each union to the unions its
/// variants are (through `Option` and `Box`, see [`in_place_successors`]). Only those edges read
/// the same value, so only a union in such a component can be read again inside itself at the
/// same value. Any union reached in place between two members of a component is itself a member.
/// Tarjan's algorithm with an explicit stack; runs after [`break_cycles`].
pub(crate) fn in_place_loops(graph: &mut TypeGraph) {
    /// Tarjan's state: per node, its discovery order (once discovered), the lowest order it
    /// reaches, and whether it is on the component stack.
    struct Tarjan {
        order: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<TypeId>,
        discovered: usize,
        /// Frames: (node, its successors, next one to examine).
        frames: Vec<(TypeId, Vec<TypeId>, usize)>,
    }

    impl Tarjan {
        fn visit(&mut self, graph: &TypeGraph, node: TypeId) {
            self.order[node.index()] = Some(self.discovered);
            self.low[node.index()] = self.discovered;
            self.discovered += 1;
            self.stack.push(node);
            self.on_stack[node.index()] = true;
            self.frames
                .push((node, in_place_successors(graph, node), 0));
        }
    }

    let count: usize = graph.nodes.len();
    let mut tarjan: Tarjan = Tarjan {
        order: vec![None; count],
        low: vec![0; count],
        on_stack: vec![false; count],
        stack: Vec::new(),
        discovered: 0,
        frames: Vec::new(),
    };
    let mut marked: BTreeSet<TypeId> = BTreeSet::new();
    for start in 0..count {
        let start: TypeId = TypeId(u32::try_from(start).expect("fewer than 2^32 nodes"));
        if tarjan.order[start.index()].is_some() || !matches!(graph.node(start), TypeNode::Union(_))
        {
            continue;
        }
        tarjan.visit(graph, start);
        while let Some((node, successors, next)) = tarjan.frames.last_mut() {
            let node: TypeId = *node;
            if let Some(&target) = successors.get(*next) {
                *next += 1;
                match tarjan.order[target.index()] {
                    None => tarjan.visit(graph, target),
                    Some(target_order) if tarjan.on_stack[target.index()] => {
                        tarjan.low[node.index()] = tarjan.low[node.index()].min(target_order);
                    }
                    Some(_) => {}
                }
                continue;
            }
            let self_loop: bool = successors.contains(&node);
            tarjan.frames.pop();
            let node_low: usize = tarjan.low[node.index()];
            if let Some((parent, _, _)) = tarjan.frames.last() {
                tarjan.low[parent.index()] = tarjan.low[parent.index()].min(node_low);
            }
            if Some(node_low) != tarjan.order[node.index()] {
                continue;
            }
            // `node` roots a component: it and everything above it on the stack.
            let mut component: Vec<TypeId> = Vec::new();
            while let Some(member) = tarjan.stack.pop() {
                tarjan.on_stack[member.index()] = false;
                component.push(member);
                if member == node {
                    break;
                }
            }
            if component.len() > 1 || self_loop {
                marked.extend(component);
            }
        }
    }
    graph.in_place_loops = marked;
}

/// The estimated size in bytes above which a struct or union held by value in a field or
/// union variant is boxed instead (see [`box_large_values`]). DESIGN.md, *Passes*, gives the
/// measurement behind the value.
const BOX_ABOVE_BYTES: u64 = 256;

/// Whether `Option<T>` is no larger than `T` for the node (Rust stores `None` in a niche of `T`).
fn has_niche(node: &TypeNode) -> bool {
    matches!(
        node,
        TypeNode::Boolean
            | TypeNode::String { .. }
            | TypeNode::Array { .. }
            | TypeNode::Map { .. }
            | TypeNode::Box(_)
            | TypeNode::Enum(_)
    )
}

/// The estimated size of `id` held by value, from the sizes of the named nodes it reaches by
/// value (`sizes`, filled for every one of them). Follows `Option` chains only.
fn value_size(graph: &TypeGraph, id: TypeId, sizes: &[Option<u64>]) -> u64 {
    let mut extra: u64 = 0;
    let mut id: TypeId = id;
    while let TypeNode::Option(inner) = graph.node(id) {
        if !has_niche(graph.node(*inner)) {
            extra += 8;
        }
        id = *inner;
    }
    let own: u64 = match graph.node(id) {
        TypeNode::Pending | TypeNode::Any => 32,
        TypeNode::Null => 0,
        TypeNode::Boolean | TypeNode::Enum(_) => 1,
        TypeNode::Integer(..) | TypeNode::Number | TypeNode::Box(_) => 8,
        // The user's type: sized like the `String` it most often stands for.
        TypeNode::String { .. } | TypeNode::Map { .. } | TypeNode::External { .. } => 24,
        TypeNode::Array { unique, .. } => {
            if *unique {
                56
            } else {
                24
            }
        }
        TypeNode::Option(_) => unreachable!("Option chains are followed above"),
        TypeNode::Object(_) | TypeNode::Union(_) => {
            sizes[id.index()].expect("a node's by-value children are sized before it")
        }
    };
    own + extra
}

/// The struct or union at the bottom of `id`'s `Option` chain, if any (not behind a `Box`).
fn by_value_target(graph: &TypeGraph, mut id: TypeId) -> Option<TypeId> {
    while let TypeNode::Option(inner) = graph.node(id) {
        id = *inner;
    }
    matches!(graph.node(id), TypeNode::Object(_) | TypeNode::Union(_)).then_some(id)
}

/// Boxes every struct or union held by value in a field or union variant whose estimated size
/// is above [`BOX_ABOVE_BYTES`], so no generated value is large enough to overflow a small
/// thread stack when deserialized (DESIGN.md, *Passes*). Sizes are estimated for a 64-bit target
/// from the node kinds alone (machine-independent output), children first (after
/// [`break_cycles`], by-value containment has no cycles), so a parent's size counts its boxed
/// children as pointers.
pub(crate) fn box_large_values(graph: &mut TypeGraph) {
    let mut sizes: Vec<Option<u64>> = vec![None; graph.nodes.len()];
    let mut entered: Vec<bool> = vec![false; graph.nodes.len()];
    let mut stack: Vec<TypeId> = (0..graph.nodes.len())
        .rev()
        .filter_map(|index| {
            let id: TypeId = TypeId(u32::try_from(index).expect("fewer than 2^32 nodes"));
            matches!(graph.node(id), TypeNode::Object(_) | TypeNode::Union(_)).then_some(id)
        })
        .collect();
    while let Some(&id) = stack.last() {
        if sizes[id.index()].is_some() {
            stack.pop();
            continue;
        }
        let slots: Vec<TypeId> = match graph.node(id) {
            TypeNode::Object(o) => o.fields.iter().map(|f| f.ty).chain(o.rest).collect(),
            TypeNode::Union(u) => u.variants.iter().map(|v| v.ty).collect(),
            _ => unreachable!("only structs and unions are stacked"),
        };
        if !entered[id.index()] {
            // First visit: size every struct or union this one holds by value first.
            entered[id.index()] = true;
            for slot in slots.iter().rev() {
                if let Some(target) = by_value_target(graph, *slot)
                    && sizes[target.index()].is_none()
                {
                    stack.push(target);
                }
            }
            continue;
        }
        stack.pop();
        let mut node_value: TypeNode = graph.nodes[id.index()].clone();
        let held: Vec<&mut TypeId> = match &mut node_value {
            TypeNode::Object(o) => o
                .fields
                .iter_mut()
                .map(|f| &mut f.ty)
                .chain(o.rest.as_mut())
                .collect(),
            TypeNode::Union(u) => u.variants.iter_mut().map(|v| &mut v.ty).collect(),
            _ => unreachable!("only structs and unions are stacked"),
        };
        for slot in held {
            if let Some(target) = by_value_target(graph, *slot)
                && sizes[target.index()].is_some_and(|size| size > BOX_ABOVE_BYTES)
            {
                *slot = boxed(graph, *slot);
            }
        }
        let size: u64 = match &node_value {
            TypeNode::Object(o) => {
                let fields: u64 = o
                    .fields
                    .iter()
                    .map(|f| value_size(graph, f.ty, &sizes))
                    .sum();
                fields
                    + if o.additional.is_some() { 24 } else { 0 }
                    + o.rest.map_or(0, |rest| value_size(graph, rest, &sizes))
            }
            TypeNode::Union(u) => {
                8 + u
                    .variants
                    .iter()
                    .map(|v| value_size(graph, v.ty, &sizes))
                    .max()
                    .unwrap_or(0)
            }
            _ => unreachable!("only structs and unions are stacked"),
        };
        graph.nodes[id.index()] = node_value;
        sizes.resize(graph.nodes.len(), None);
        entered.resize(graph.nodes.len(), false);
        sizes[id.index()] = Some(size);
    }
}

/// Every node reachable from each schema's root and definitions, per schema.
pub(crate) fn reachable(graph: &TypeGraph) -> Vec<BTreeSet<TypeId>> {
    graph
        .schemas
        .iter()
        .map(|roots| {
            let mut seen: BTreeSet<TypeId> = BTreeSet::new();
            let mut stack: Vec<TypeId> = std::iter::once(roots.root)
                .chain(roots.definitions.iter().map(|(_, id)| *id))
                .collect();
            while let Some(id) = stack.pop() {
                if seen.insert(id) {
                    stack.extend(graph.node(id).children());
                }
            }
            seen
        })
        .collect()
}
