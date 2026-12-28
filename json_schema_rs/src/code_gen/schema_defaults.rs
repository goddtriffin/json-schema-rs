//! The schema `default`s generated types implement `Default` from
//! ([`CodeGenSettings::schema_defaults`](super::CodeGenSettings::schema_defaults)).
//!
//! A type's default is its own schema's `default`, else, for a struct, the object of its
//! properties' `default`s when at least one has one. Codegen writes an `impl Default` only for a
//! value it has checked twice: against the type's schema, as the type's own validation would,
//! and against the Rust type itself (every value fits where it goes, every required field is
//! there, a typed `format` string is valid for its format, which a draft that only annotates
//! formats does not check). A value either check rejects, or a type whose shape codegen cannot
//! see (an external type), gets no impl, so the generated `default()` never panics. A `null`
//! default the Rust type cannot hold is skipped as if absent, before either check.

use super::rust_validators::{self, EmbeddedSet};
use super::type_graph::{
    Annotations, ObjectNode, StringFormat, TypeGraph, TypeId, TypeNode, ValidationTarget,
};
use crate::json_schema::IntegerSemantics;
use crate::validator::format::Format;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

/// How deep [`fits`] follows the values nested in a value before giving up (no impl).
const MAX_DEPTH: usize = 64;

/// How many types [`fits`] tries for one value before giving up (no impl). Without held types
/// ([`ObjectNode::rest`]) it tries each type once; structs that hold each other in every order
/// could each leave a different set of keys to the next.
const MAX_VISITS: usize = 1 << 14;

/// Per item that gets an `impl Default`, its default as compact JSON. `items` are the named items
/// and newtypes the plan emits.
pub(crate) fn schema_defaults(
    graph: &TypeGraph,
    sets: &[EmbeddedSet],
    items: impl IntoIterator<Item = TypeId>,
) -> HashMap<TypeId, String> {
    let mut candidates: Vec<(TypeId, Value)> = Vec::new();
    for id in items {
        let Some(value) = candidate(graph, id) else {
            continue;
        };
        if graph.default_targets[id.index()].is_some() && fits(graph, id, &value) {
            candidates.push((id, value));
        }
    }
    let checks: Vec<(&ValidationTarget, &Value)> = candidates
        .iter()
        .map(|(id, value)| {
            let target: &ValidationTarget = graph.default_targets[id.index()]
                .as_ref()
                .expect("a candidate has a target");
            (target, value)
        })
        .collect();
    let valid: Vec<bool> = rust_validators::defaults_satisfy(sets, &checks);
    candidates
        .into_iter()
        .zip(valid)
        .filter(|(_, valid)| *valid)
        .map(|((id, value), _)| (id, value.to_string()))
        .collect()
}

/// The annotations of item `id`: a named item's own, or its newtype's. (A recursive newtype's
/// array or map node holds its `default` itself.)
fn annotations(graph: &TypeGraph, id: TypeId) -> Option<&Annotations> {
    match graph.node(id) {
        TypeNode::Object(o) => Some(&o.annotations),
        TypeNode::Enum(e) => Some(&e.annotations),
        TypeNode::Union(u) => Some(&u.annotations),
        _ => graph.newtypes[id.index()]
            .as_deref()
            .map(|n| &n.annotations),
    }
}

/// The default of item `id`, before any check. A `null` default the Rust type cannot hold
/// counts as absent (schemas often write `"type": "string", "default": null` to mean "no
/// default"), so the other defaults still make one.
fn candidate(graph: &TypeGraph, id: TypeId) -> Option<Value> {
    let usable = |ty: TypeId, value: &Value| !value.is_null() || fits(graph, ty, value);
    let own: Option<&Value> = match graph.node(id) {
        TypeNode::Array { default, .. } | TypeNode::Map { default, .. } => default.as_ref(),
        _ => annotations(graph, id).and_then(|a| a.default.as_ref()),
    };
    if let Some(value) = own.filter(|value| usable(id, value)) {
        return Some(value.clone());
    }
    let TypeNode::Object(object) = graph.node(id) else {
        return None;
    };
    let fields: Map<String, Value> = object
        .fields
        .iter()
        .filter_map(|f| {
            f.default
                .as_ref()
                .filter(|d| usable(f.ty, d))
                .map(|d| (f.json_key.clone(), d.clone()))
        })
        .collect();
    (!fields.is_empty()).then_some(Value::Object(fields))
}

/// Whether `value` deserializes into the Rust type of node `id`, as far as its shape decides
/// (the schema check covers the rest).
fn fits(graph: &TypeGraph, id: TypeId, value: &Value) -> bool {
    Fitting {
        graph,
        known: HashMap::new(),
    }
    .fits(id, value, 0)
}

/// The keys of an object that structs around the type at hand have read already: a held type
/// ([`ObjectNode::rest`]) reads the others, as one object.
type TakenKeys<'v> = BTreeSet<&'v str>;

/// One [`fits`] question: a value and the types already asked about each value nested in it.
struct Fitting<'g> {
    graph: &'g TypeGraph,
    /// The answer for each type and value (by address: every value sits in the one asked about).
    known: HashMap<(TypeId, *const Value), bool>,
}

impl Fitting<'_> {
    /// Whether `value`, `depth` values deep, fits the type `id`.
    ///
    /// An `Option`, a `Box`, a union and a held type read the same value as the type they lead
    /// to, and the value fits when one of the types they lead to takes it. So those types are
    /// searched as a graph, each visited once however many ways (or cycles) lead to it. Only
    /// the types of the values nested in `value` are asked recursively, and each answer is kept.
    fn fits(&mut self, id: TypeId, value: &Value, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let key: (TypeId, *const Value) = (id, std::ptr::from_ref(value));
        if let Some(&known) = self.known.get(&key) {
            return known;
        }
        let graph: &TypeGraph = self.graph;
        let mut seen: HashSet<(TypeId, TakenKeys<'_>)> = HashSet::new();
        let mut stack: Vec<(TypeId, TakenKeys<'_>)> = vec![(id, TakenKeys::new())];
        let mut found: bool = false;
        while let Some(visit) = stack.pop() {
            if seen.len() >= MAX_VISITS {
                break;
            }
            if !seen.insert(visit.clone()) {
                continue;
            }
            let (id, taken): (TypeId, TakenKeys<'_>) = visit;
            match graph.node(id) {
                TypeNode::Option(_) if value.is_null() => found = true,
                TypeNode::Option(inner) | TypeNode::Box(inner) => stack.push((*inner, taken)),
                // The first variant is on top of the stack.
                TypeNode::Union(union) => stack.extend(
                    union
                        .variants
                        .iter()
                        .rev()
                        .map(|variant| (variant.ty, taken.clone())),
                ),
                TypeNode::Object(object) => {
                    let Some(map) = value.as_object() else {
                        continue;
                    };
                    if !self.members_fit(object, map, &taken, depth) {
                        continue;
                    }
                    let Some(rest) = object.rest else {
                        found = true;
                        break;
                    };
                    let mut taken: TakenKeys<'_> = taken;
                    taken.extend(
                        map.keys()
                            .map(String::as_str)
                            .filter(|key| object.fields.iter().any(|f| f.json_key == **key)),
                    );
                    stack.push((rest, taken));
                }
                TypeNode::Map { values, .. } => {
                    found = value.as_object().is_some_and(|map| {
                        map.iter()
                            .filter(|(key, _)| !taken.contains(key.as_str()))
                            .all(|(_, v)| self.fits(*values, v, depth + 1))
                    });
                }
                TypeNode::Array { items, .. } => {
                    found = value.as_array().is_some_and(|values| {
                        values.iter().all(|v| self.fits(*items, v, depth + 1))
                    });
                }
                TypeNode::Enum(e) => {
                    found = match value {
                        Value::Object(map) if !taken.is_empty() => {
                            let left: Map<String, Value> = map
                                .iter()
                                .filter(|(key, _)| !taken.contains(key.as_str()))
                                .map(|(key, v)| (key.clone(), v.clone()))
                                .collect();
                            e.values.contains(&Value::Object(left))
                        }
                        whole => e.values.contains(whole),
                    };
                }
                leaf => found = leaf_fits(leaf, value),
            }
            if found {
                break;
            }
        }
        self.known.insert(key, found);
        found
    }

    /// Whether the members of `map` that are not `taken` fit the struct `object`, leaving those
    /// it does not name to its held type when it has one.
    fn members_fit(
        &mut self,
        object: &ObjectNode,
        map: &Map<String, Value>,
        taken: &TakenKeys<'_>,
        depth: usize,
    ) -> bool {
        let required_present: bool = object.fields.iter().all(|f| {
            !f.required || (map.contains_key(&f.json_key) && !taken.contains(f.json_key.as_str()))
        });
        required_present
            && map
                .iter()
                .filter(|(key, _)| !taken.contains(key.as_str()))
                .all(
                    |(key, v)| match object.fields.iter().find(|f| f.json_key == *key) {
                        Some(field) => self.fits(field.ty, v, depth + 1),
                        None => match object.additional {
                            _ if object.rest.is_some() => true,
                            Some(additional) => self.fits(additional, v, depth + 1),
                            None => !object.deny_unknown,
                        },
                    },
                )
    }
}

/// Whether `value` is one of the values of `node`, a type that holds no other.
fn leaf_fits(node: &TypeNode, value: &Value) -> bool {
    match node {
        TypeNode::Any => true,
        TypeNode::Null => value.is_null(),
        TypeNode::Boolean => value.is_boolean(),
        TypeNode::Integer(width, semantics) => integer_fits(value, width.range(), *semantics),
        TypeNode::Number => value.is_number(),
        TypeNode::String { format, .. } => value.as_str().is_some_and(|text| match format {
            StringFormat::Plain => true,
            StringFormat::Uuid => Format::Uuid.is_valid(text),
            StringFormat::DateTime => Format::DateTime.is_valid(text),
            StringFormat::Date => Format::Date.is_valid(text),
            StringFormat::Ipv4 => {
                Format::Ipv4.is_valid(text) && text.parse::<std::net::Ipv4Addr>().is_ok()
            }
            StringFormat::Ipv6 => {
                Format::Ipv6.is_valid(text) && text.parse::<std::net::Ipv6Addr>().is_ok()
            }
        }),
        // Codegen cannot see an external type's shape; `Fitting::fits` handles the others.
        TypeNode::Pending
        | TypeNode::External { .. }
        | TypeNode::Enum(_)
        | TypeNode::Array { .. }
        | TypeNode::Map { .. }
        | TypeNode::Option(_)
        | TypeNode::Box(_)
        | TypeNode::Union(_)
        | TypeNode::Object(_) => false,
    }
}

/// Whether `value` is an integer in `range`: written without a fraction, or (with numeric
/// semantics) a float with a zero fraction.
fn integer_fits(value: &Value, (min, max): (i128, i128), semantics: IntegerSemantics) -> bool {
    let Value::Number(number) = value else {
        return false;
    };
    let exact: Option<i128> = number
        .as_i64()
        .map(i128::from)
        .or_else(|| number.as_u64().map(i128::from));
    let integer: Option<i128> = exact.or_else(|| match semantics {
        IntegerSemantics::Lexical => None,
        IntegerSemantics::Numeric => number.as_f64().filter(|f| f.fract() == 0.0).and_then(|f| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a zero-fraction float in the i128 range converts exactly; out-of-range saturates and fails the range check"
            )]
            let i: i128 = f as i128;
            #[expect(
                clippy::cast_precision_loss,
                clippy::float_cmp,
                reason = "compares the saturated conversion back to the float, exactly"
            )]
            let same: bool = i as f64 == f;
            same.then_some(i)
        }),
    });
    integer.is_some_and(|i| (min..=max).contains(&i))
}
