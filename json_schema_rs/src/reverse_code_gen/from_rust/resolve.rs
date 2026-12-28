//! Resolution and lowering: each type the file writes becomes a node of a [`Graph`], named by
//! the file's items, `use`s, aliases and generic parameters as rustc names it, or by the table
//! of std and third-party types ([`super::table`]); each derived type the root reaches is read
//! with the derive's own reader and lowered to owned specs ([`DefBody`]).
//!
//! What only compiled code can see (a hand-written impl, a `schema_with` function, a type from
//! another file) is a [`SourceDiagnostic`] at the span that names it.

use super::RootCandidate;
use super::cfg::{Dropped, Inactive};
use super::generate::{
    Def, DefBody, Graph, Kind, LClosure, LContainer, LDefault, LEnum, LField, LKeys, LNewtype,
    LObject, LReads, LReadsAbsent, LRequired, LShape, LValidation, LValue, LVariant, Node, NodeId,
};
use super::intern;
use super::names::{
    Missing, Names, Resolved, USE_LIMIT, extern_entry, is_crate, normalized, unraw,
};
use super::table::{self, Entry, Generic};
use crate::reverse_code_gen::derive_support::{
    self, AdjacentContent, Constraints, ExtraKeywords, FlattenedKeys, LeafVTable, NumberLiteral,
    Omitted, Positional, Tagging, WrittenOnly,
};
use crate::reverse_code_gen::{Contract, ReverseCodeGenSettings, ValidationAttributes};
use json_schema_rs_reverse_core::codes;
use json_schema_rs_reverse_core::model::{
    Body, Constraints as ModelConstraints, Container, DefaultValue, Description, Doc, EnumKeys,
    EnumModel, EnumValue, ExtraKeywords as ModelExtras, FieldModel, FlattenModel, NewtypeModel,
    NumericLiteral, ObjectModel, Omitted as ModelOmitted, ReadsAbsent, Required, SchemaOf,
    StructTag, Tagging as ModelTagging, TakenKeys, TypeModel, TypeRef, Validation, VariantClosure,
    VariantModel, VariantReads, VariantShape, WrittenOnly as ModelWrittenOnly,
};
use json_schema_rs_reverse_core::reader::{discriminant_value, read_source_model};
use json_schema_rs_reverse_core::source::{
    ConstItem, DiagnosticKind, ImplTrait, ScopeId, ScopeKind, SourceDiagnostic, SourceFile,
};
use proc_macro2::{Delimiter, Group, Span, TokenStream, TokenTree};
use quote::ToTokens;
use serde_json::{Map, Number, Value};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::RandomState;
use std::ops::Range;
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{
    Expr, GenericArgument, GenericParam, Ident, Lit, PathArguments, Type, TypePath, Variant,
};

/// How many generic types deep instantiation may go, as rustc's default `recursion_limit`.
const INSTANTIATION_LIMIT: usize = 128;
/// How many generic types may be instantiated (types that hold themselves with two bigger
/// arguments double at each level).
const INSTANTIATIONS_LIMIT: usize = 4096;
/// How deep one written type may nest (aliases expanded).
const NESTING_LIMIT: usize = 128;
/// How many types one written type may hold (aliases expanded, which double at each level when
/// each holds the one before twice).
const WRITTEN_LIMIT: usize = 1 << 14;
/// How long a type's name may be.
const NAME_LIMIT: usize = 1 << 14;
/// How many types the help of an unknown root lists.
const ROOTS_SHOWN: usize = 10;
/// The room a path gets for the names after its module path, so that most are allocated once.
const PATH_ROOM: usize = 64;
/// How deep a `value = ...` JSON literal may nest.
const VALUE_LIMIT: usize = 64;
/// The longest tuple with a `ToJsonSchema` impl.
const TUPLE_LIMIT: usize = 16;

/// The name in [`Env::params`] of a lifetime left out, or written `'_`.
const LEFT_OUT: &str = "'_";

/// The help of an unknown type.
const UNKNOWN_HELP: &str = "define it in this file with `#[derive(ToJsonSchema)]`, or use a type \
     json-schema-rs maps (std, chrono, uuid, url, serde_json, jiff, semver, indexmap, ...)";
/// The help of a type that depends on trait resolution.
const TRAIT_HELP: &str = "write the concrete type instead";

/// A generic argument bound to a parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arg {
    /// A type.
    Type(NodeId),
    /// A const generic.
    Const(u128),
    /// A lifetime (`'a`, or `'_` for one left out), and whether a function pointer declares it.
    Lifetime { of_function: bool },
}

/// Where names are looked up: a scope, the type `Self` names and the generic parameters.
#[derive(Debug, Clone)]
pub(super) struct Env {
    scope: ScopeId,
    self_node: Option<NodeId>,
    params: Vec<(String, Arg)>,
}

impl Env {
    /// The file's root scope, with no parameter.
    pub(super) const fn root() -> Self {
        Self {
            scope: ScopeId::ROOT,
            self_node: None,
            params: Vec::new(),
        }
    }

    /// The argument bound to the parameter `name`.
    fn param(&self, name: &str) -> Option<Arg> {
        self.params
            .iter()
            .rev()
            .find(|(param, _)| param == name)
            .map(|(_, arg)| *arg)
    }

    /// Whether `lifetime` (`None` for one left out) is one a function pointer around here
    /// declares, by itself or through the arguments of an alias.
    fn is_function_lifetime(&self, lifetime: Option<&syn::Lifetime>) -> bool {
        let name: String = lifetime.map_or_else(|| LEFT_OUT.to_owned(), lifetime_name);
        matches!(self.param(&name), Some(Arg::Lifetime { of_function: true }))
    }

    /// Whether `ty` is written with a lifetime no function pointer declares. As in Rust's rule
    /// for a lifetime left out of an output, those inside another function pointer do not count.
    /// The parser's nesting guard bounds the recursion.
    fn writes_other_lifetime(&self, ty: &Type) -> bool {
        let other = |lifetime: &syn::Lifetime| !self.is_function_lifetime(Some(lifetime));
        match ty {
            Type::Paren(inner) => self.writes_other_lifetime(&inner.elem),
            Type::Group(inner) => self.writes_other_lifetime(&inner.elem),
            Type::Slice(slice) => self.writes_other_lifetime(&slice.elem),
            Type::Array(array) => self.writes_other_lifetime(&array.elem),
            Type::Ptr(pointer) => self.writes_other_lifetime(&pointer.elem),
            Type::Reference(reference) => {
                reference.lifetime.as_ref().is_some_and(other)
                    || self.writes_other_lifetime(&reference.elem)
            }
            Type::Tuple(tuple) => tuple
                .elems
                .iter()
                .any(|elem: &Type| self.writes_other_lifetime(elem)),
            Type::Path(path) => path.path.segments.iter().any(|segment| {
                matches!(&segment.arguments, PathArguments::AngleBracketed(arguments)
                if arguments.args.iter().any(|arg: &GenericArgument| match arg {
                    GenericArgument::Lifetime(lifetime) => other(lifetime),
                    GenericArgument::Type(ty) => self.writes_other_lifetime(ty),
                    _ => false,
                }))
            }),
            _ => false,
        }
    }
}

/// A derived type waiting for its body to be lowered.
#[derive(Debug)]
struct Pending {
    def: usize,
    item: usize,
    env: Env,
    depth: usize,
}

/// The models read so far, one cell per item of the file.
pub(super) type Models<'f> = [OnceCell<Option<TypeModel<'f>>>];

/// A generic item whose parameters an argument list binds.
#[derive(Clone, Copy)]
struct Params<'a> {
    generics: &'a syn::Generics,
    /// The scope its defaults resolve in.
    scope: ScopeId,
    /// Its name, for diagnostics.
    ident: &'a syn::Ident,
}

/// Bound parameters, by name, and the arguments as `type_name` prints them (`None` for an
/// item without parameters).
type BoundParams = (Vec<(String, Arg)>, Option<String>);

/// What [`Lowerer::finish`] gives.
pub(super) struct Lowered {
    pub(super) graph: Graph,
    pub(super) diagnostics: Vec<SourceDiagnostic>,
    pub(super) warnings: Vec<SourceDiagnostic>,
}

/// `diagnostics` without repeats, sorted by position.
fn each_once(mut diagnostics: Vec<SourceDiagnostic>) -> Vec<SourceDiagnostic> {
    if diagnostics.len() > 1 {
        let mut seen: HashSet<SourceDiagnostic> = HashSet::with_capacity(diagnostics.len());
        diagnostics.retain(|diagnostic: &SourceDiagnostic| seen.insert(diagnostic.clone()));
        super::sort_by_position(&mut diagnostics);
    }
    diagnostics
}

/// What the types lowered so far gave.
#[derive(Default)]
struct Known {
    /// The nodes, by type name.
    nodes: HashMap<String, NodeId>,
    /// The nodes of the aliases without parameters that lowered without a problem.
    aliases: HashMap<usize, NodeId>,
}

/// A type that cannot be named: the place it is written (the address of its syntax, which
/// outlives the [`Lowerer`]), and the names and arguments of the parameters it may depend on.
type Unnamed = (*const Type, Vec<(String, String)>);

/// Lowers the file's types into a [`Graph`].
#[expect(clippy::struct_excessive_bools, reason = "each is a mode of its own")]
pub(super) struct Lowerer<'f, 'm> {
    /// Whether the schemas describe what serde writes ([`Contract::Serialize`](crate::Contract)).
    writes: bool,
    /// Whether `validator` and `garde` rules are constraints
    /// ([`ValidationAttributes::Read`](crate::ValidationAttributes)).
    reads_validation: bool,
    file: &'f SourceFile,
    module_path: &'f str,
    /// `module_path` without `r#`, as `type_name` prints it.
    type_path: String,
    models: &'m Models<'f>,
    /// The `cfg_attr`s a build with no cfg set leaves out.
    dropped: &'m Dropped,
    /// The types that can be the root, for the help of a root that is none of them.
    roots: &'m [RootCandidate],
    names: Names<'f>,
    graph: Graph,
    known: Known,
    /// Whether the type being lowered gives only its name (see [`Self::name_only`]).
    names_only: bool,
    /// [`Self::known`] of the types that give only a name while a type that gives a schema is
    /// lowered, and the other way around: a node of the first has no schema.
    known_apart: Known,
    /// The types only compiled code can name, numbered as they were met.
    unnamed: HashMap<Unnamed, usize>,
    /// The aliases of the chains [`Self::expand_chain`] is expanding: a cycle of them then
    /// expands as any other alias does, one level deeper each time, to the nesting limit.
    chaining: HashSet<usize>,
    /// The node that stands in for every type that failed.
    failed: Option<NodeId>,
    /// The last names of the types with a hand-written `ToJsonSchema`.
    hand_written: OnceCell<HashSet<String>>,
    /// The bytes of each field with a `schema_with`, and that attribute, in source order.
    schema_withs: OnceCell<Vec<(Range<usize>, Span)>>,
    queue: VecDeque<Pending>,
    /// Diagnostics a node keeps until it is used: a generic argument may be a type with no
    /// schema (a hasher, a `PhantomData` marker), which is wrong only where a schema is read.
    deferred: HashMap<NodeId, Vec<SourceDiagnostic>>,
    diagnostics: Vec<SourceDiagnostic>,
    /// What the schema leaves out because of `cfg`.
    warnings: Vec<SourceDiagnostic>,
    /// How many generic types deep the body being lowered is.
    depth: usize,
    /// How many generic types were instantiated.
    instantiations: usize,
    /// How many types the written type being lowered holds so far.
    written: usize,
    /// The span every diagnostic takes, for a type parsed from an attribute's string.
    at: Option<Span>,
    /// Whether the spans are not the file's (the root option): diagnostics have no place.
    foreign: bool,
    /// Whether the root option is being lowered (a generic without arguments is then a
    /// [`DiagnosticKind::GenericRoot`]).
    root: bool,
    /// Whether paths are written as [`std::any::type_name`] prints them (the file's items by
    /// their full path, a function's items under the function's name), for the
    /// source-equivalence check, whose root's arguments come from `type_name::<Self>()`.
    type_names: bool,
}

impl<'f, 'm> Lowerer<'f, 'm> {
    /// A lowerer of `file`, whose root is the module `module_path`, for the schemas `settings`
    /// ask for.
    pub(super) fn new(
        file: &'f SourceFile,
        module_path: &'f str,
        models: &'m Models<'f>,
        dropped: &'m Dropped,
        roots: &'m [RootCandidate],
        settings: &ReverseCodeGenSettings,
    ) -> Self {
        Self {
            writes: settings.contract == Some(Contract::Serialize),
            reads_validation: settings.validation_attributes == Some(ValidationAttributes::Read),
            file,
            module_path,
            type_path: module_path.replace("r#", ""),
            models,
            dropped,
            roots,
            names: Names::new(file),
            graph: Graph::default(),
            known: Known::default(),
            names_only: false,
            known_apart: Known::default(),
            unnamed: HashMap::new(),
            chaining: HashSet::new(),
            failed: None,
            hand_written: OnceCell::new(),
            schema_withs: OnceCell::new(),
            queue: VecDeque::new(),
            deferred: HashMap::new(),
            diagnostics: Vec::new(),
            warnings: Vec::new(),
            depth: 0,
            instantiations: 0,
            written: 0,
            at: None,
            foreign: false,
            root: false,
            type_names: false,
        }
    }

    /// The root type written in the file (`type Root = ...;`, or a derived item's ident).
    pub(super) fn lower_root(&mut self, ty: &Type) -> NodeId {
        self.root = true;
        let node: NodeId = self.lower_type(ty, &Env::root(), 0);
        self.root = false;
        node
    }

    /// The derived item `item` of the file as the root, with no generic argument.
    pub(super) fn lower_item(&mut self, item: usize) -> NodeId {
        let source = &self.file.items[item];
        let span: Span = source.input.ident.span();
        let env: Env = Env {
            scope: source.scope,
            self_node: None,
            params: Vec::new(),
        };
        self.root = true;
        let node: NodeId = self.instantiate(item, &PathArguments::None, &env, span, 0);
        self.root = false;
        node
    }

    /// The derived item `item` of the file as the root, with `arguments` written as
    /// [`std::any::type_name`] prints them (spans not the file's).
    #[cfg(feature = "source-equivalence")]
    pub(super) fn lower_item_as(&mut self, item: usize, arguments: &PathArguments) -> NodeId {
        let source = &self.file.items[item];
        let env: Env = Env {
            scope: source.scope,
            self_node: None,
            params: Vec::new(),
        };
        self.root = true;
        self.foreign = true;
        self.type_names = true;
        let node: NodeId = self.instantiate(item, arguments, &env, Span::call_site(), 0);
        self.type_names = false;
        self.foreign = false;
        self.root = false;
        node
    }

    /// The `type_name` of node `id`.
    #[cfg(feature = "source-equivalence")]
    pub(super) fn type_name_of(&self, id: NodeId) -> &str {
        self.name_of(id)
    }

    /// The root type given as an option, whose spans are not the file's.
    pub(super) fn lower_option(&mut self, ty: &'f Type) -> NodeId {
        self.foreign = true;
        let node: NodeId = self.lower_root(ty);
        self.foreign = false;
        node
    }

    /// A diagnostic no place in the file is at fault for (the root option, a file without a root).
    pub(super) fn report_without_place(
        &mut self,
        kind: DiagnosticKind,
        message: String,
        help: Option<String>,
    ) {
        let diagnostic: SourceDiagnostic =
            self.file.diagnostic(kind, Span::call_site(), message, help);
        self.diagnostics.push(diagnostic);
    }

    /// Lowers every derived type reached, and gives the graph, the diagnostics and the warnings
    /// (each sorted by position, each once).
    pub(super) fn finish(mut self) -> Lowered {
        while let Some(pending) = self.queue.pop_front() {
            self.lower_body(&pending);
        }
        Lowered {
            graph: self.graph,
            diagnostics: each_once(self.diagnostics),
            warnings: each_once(self.warnings),
        }
    }

    // ---------------------------------------------------------------- nodes and diagnostics

    /// The node of `type_name`, made with `kind` the first time.
    fn node(&mut self, type_name: String, kind: Kind) -> NodeId {
        if let Some(&id) = self.known.nodes.get(&type_name) {
            return id;
        }
        let id: NodeId = self.graph.nodes.len();
        self.graph.nodes.push(Node {
            type_name: type_name.clone(),
            reads_absent: false,
            kind,
        });
        self.known.nodes.insert(type_name, id);
        id
    }

    /// The node of an `Option` of node `inner`.
    fn option_of(&mut self, inner: NodeId) -> NodeId {
        let name: String = format!("core::option::Option<{}>", self.name_of(inner));
        self.node(name, Kind::Optional(inner))
    }

    /// The node of a compiled type.
    fn leaf(&mut self, table: LeafVTable) -> NodeId {
        self.node((table.type_name)().to_owned(), Kind::Leaf(table))
    }

    /// The node that stands in for a type that failed (the run reports diagnostics, so its
    /// schema is never built).
    fn placeholder(&mut self) -> NodeId {
        if let Some(failed) = self.failed {
            return failed;
        }
        // Not in the cache: a `()` in the file is a type that did not fail.
        let id: NodeId = self.graph.nodes.len();
        self.graph.nodes.push(Node {
            type_name: "()".to_owned(),
            reads_absent: false,
            kind: Kind::Leaf(LeafVTable::of::<()>()),
        });
        self.failed = Some(id);
        id
    }

    /// Reports a diagnostic at `span` and gives the placeholder node.
    fn report(
        &mut self,
        kind: DiagnosticKind,
        span: Span,
        message: String,
        help: Option<&str>,
    ) -> NodeId {
        let span: Span = if self.foreign {
            Span::call_site()
        } else {
            self.at.unwrap_or(span)
        };
        let diagnostic: SourceDiagnostic =
            self.file
                .diagnostic(kind, span, message, help.map(str::to_owned));
        self.diagnostics.push(diagnostic);
        self.placeholder()
    }

    /// The type name of node `id`.
    fn name_of(&self, id: NodeId) -> &str {
        &self.graph.nodes[id].type_name
    }

    // ------------------------------------------------------------------------------- types

    /// The node of the written type `ty` in `env`.
    fn lower_type(&mut self, ty: &Type, env: &Env, depth: usize) -> NodeId {
        let problems: usize = self.diagnostics.len();
        let node: NodeId = self.lower_within_limits(ty, env, depth);
        if self.names_only && self.diagnostics.len() > problems {
            self.diagnostics.truncate(problems);
            let name: String = self.written_name(ty, env);
            return self.node(name, Kind::Phantom);
        }
        node
    }

    /// The type name of `ty`, which no schema is read from (a marker, a hasher), so that it may
    /// be a type without one. It is lowered as any type is, except that a type of the file gives
    /// its name and not its body, and a type that cannot be lowered gives
    /// [`written_name`](Self::written_name) and no diagnostic.
    fn name_only(&mut self, ty: &Type, env: &Env, depth: usize) -> String {
        let around: bool = std::mem::replace(&mut self.names_only, true);
        if !around {
            std::mem::swap(&mut self.known, &mut self.known_apart);
        }
        let node: NodeId = self.lower_type(ty, env, depth);
        if !around {
            std::mem::swap(&mut self.known, &mut self.known_apart);
        }
        self.names_only = around;
        self.name_of(node).to_owned()
    }

    /// A name for the type `ty`, which only compiled code can name: its text, after a number of
    /// its own, which `generic_name` leaves out as it does any path. The same text elsewhere, or
    /// for other arguments, may be another type, and gets another number. A type or const it does
    /// not mention is left out: a generic type that holds itself with this type as the argument
    /// would otherwise give a new one each time, without end.
    fn written_name(&mut self, ty: &Type, env: &Env) -> String {
        let text: String = unraw_text(ty);
        if self.type_names {
            return text;
        }
        let tokens: TokenStream = ty.to_token_stream();
        let any: bool = holds_macro(tokens.clone());
        let bound: Vec<(String, String)> = env
            .params
            .iter()
            .map(|(name, arg)| (name.as_str(), *arg))
            .chain(env.self_node.map(|node: NodeId| ("Self", Arg::Type(node))))
            .filter(|(name, arg)| {
                // A `dyn` type may take a lifetime from around it without a mention.
                any || matches!(arg, Arg::Lifetime { .. }) || mentions(tokens.clone(), name)
            })
            .map(|(name, arg)| (name.to_owned(), self.arg_name(arg)))
            .collect();
        let next: usize = self.unnamed.len();
        let number: usize = *self
            .unnamed
            .entry((std::ptr::from_ref(ty), bound))
            .or_insert(next);
        format!("{number}::{text}")
    }

    /// `arg` as `type_name` prints it.
    fn arg_name(&self, arg: Arg) -> String {
        match arg {
            Arg::Type(node) => self.name_of(node).to_owned(),
            Arg::Const(value) => value.to_string(),
            Arg::Lifetime { of_function: true } => LEFT_OUT.to_owned(),
            Arg::Lifetime { of_function: false } => String::new(),
        }
    }

    /// [`lower_type`](Self::lower_type), its problems reported.
    fn lower_within_limits(&mut self, ty: &Type, env: &Env, depth: usize) -> NodeId {
        if depth > NESTING_LIMIT {
            return self.report(
                DiagnosticKind::RecursionLimit,
                ty.span(),
                format!(
                    "reached the recursion limit while reading this type ({NESTING_LIMIT} levels)"
                ),
                Some("a type alias that names itself never ends; rustc stops there too"),
            );
        }
        if depth == 0 {
            self.written = 0;
        }
        self.written += 1;
        if self.written > WRITTEN_LIMIT {
            return self.report(
                DiagnosticKind::RecursionLimit,
                ty.span(),
                format!(
                    "with its aliases expanded, this type holds more than {WRITTEN_LIMIT} types"
                ),
                Some("make a part of it a struct"),
            );
        }
        let node: NodeId = self.lower_shape(ty, env, depth);
        if self.name_of(node).len() > NAME_LIMIT {
            return self.name_too_long(ty.span());
        }
        node
    }

    /// [`lower_type`](Self::lower_type), past its limits.
    fn lower_shape(&mut self, ty: &Type, env: &Env, depth: usize) -> NodeId {
        match ty {
            Type::Paren(inner) => self.lower_type(&inner.elem, env, depth + 1),
            Type::Group(inner) => self.lower_type(&inner.elem, env, depth + 1),
            Type::Reference(reference) => {
                let inner: NodeId = self.lower_type(&reference.elem, env, depth + 1);
                // Only a function pointer's own lifetimes are printed.
                let lifetime: &str = if self.names_only
                    && self.is_function_lifetime(reference.lifetime.as_ref(), env)
                {
                    "'_ "
                } else {
                    ""
                };
                let mutability: &str = if reference.mutability.is_some() {
                    "mut "
                } else {
                    ""
                };
                let name: String = format!("&{lifetime}{mutability}{}", self.name_of(inner));
                self.node(name, Kind::Wrapper(inner))
            }
            Type::Slice(slice) => {
                let inner: NodeId = self.lower_type(&slice.elem, env, depth + 1);
                let name: String = format!("[{}]", self.name_of(inner));
                self.node(name, Kind::Seq(inner))
            }
            Type::Array(array) => {
                let inner: NodeId = self.lower_type(&array.elem, env, depth + 1);
                let Some(len) = self.eval_const(&array.len, env) else {
                    return self.placeholder();
                };
                let Ok(len) = usize::try_from(len) else {
                    return self.const_error(&array.len);
                };
                let name: String = format!("[{}; {len}]", self.name_of(inner));
                self.node(name, Kind::FixedArray(inner, len))
            }
            Type::Tuple(tuple) if tuple.elems.is_empty() => self.leaf(LeafVTable::of::<()>()),
            Type::Tuple(tuple) if tuple.elems.len() > TUPLE_LIMIT && !self.names_only => self
                .report(
                DiagnosticKind::UnknownType,
                ty.span(),
                format!(
                    "a tuple of {} elements has no `ToJsonSchema`: the library implements it up \
                     to {TUPLE_LIMIT}",
                    tuple.elems.len()
                ),
                Some("split it, or use a struct"),
            ),
            Type::Tuple(tuple) => self.lower_tuple(tuple, env, depth),
            Type::Path(path) => self.lower_path(path, env, depth),
            Type::Macro(mac) => self.report(
                DiagnosticKind::Macro,
                ty.span(),
                format!(
                    "`{}!` is a macro, and macros are not expanded here",
                    path_text(&mac.mac.path)
                ),
                Some("write the type it expands to"),
            ),
            Type::TraitObject(_) | Type::ImplTrait(_) => self.report(
                DiagnosticKind::TraitDependent,
                ty.span(),
                format!(
                    "`{}` is any type with a trait, and which one depends on trait resolution, \
                     which needs the compiler",
                    token_text(ty)
                ),
                Some(TRAIT_HELP),
            ),
            Type::Ptr(pointer) if self.names_only => {
                let inner: NodeId = self.lower_type(&pointer.elem, env, depth + 1);
                let prefix: &str = match pointer.mutability {
                    syn::PointerMutability::Mut(_) => "*mut ",
                    syn::PointerMutability::Const(_) => "*const ",
                };
                let name: String = format!("{prefix}{}", self.name_of(inner));
                self.node(name, Kind::Phantom)
            }
            Type::FnPtr(function) if self.names_only && function.variadic.is_none() => {
                self.name_function(function, env, depth)
            }
            Type::Never(_) if self.names_only => self.node("!".to_owned(), Kind::Phantom),
            Type::FnPtr(_) => self.report(
                DiagnosticKind::TraitDependent,
                ty.span(),
                "a function pointer has no `ToJsonSchema`: serde cannot read a function".to_owned(),
                None,
            ),
            _ => self.report(
                DiagnosticKind::UnknownType,
                ty.span(),
                format!("`{}` has no `ToJsonSchema`", token_text(ty)),
                None,
            ),
        }
    }

    /// The node of a tuple with elements.
    fn lower_tuple(&mut self, tuple: &syn::TypeTuple, env: &Env, depth: usize) -> NodeId {
        let items: Vec<NodeId> = tuple
            .elems
            .iter()
            .map(|elem: &Type| self.lower_type(elem, env, depth + 1))
            .collect();
        let names: Vec<&str> = items
            .iter()
            .map(|item: &NodeId| self.name_of(*item))
            .collect();
        let name: String = if names.len() == 1 {
            format!("({},)", names[0])
        } else {
            format!("({})", names.join(", "))
        };
        self.node(name, Kind::Tuple(items))
    }

    /// [`Env::is_function_lifetime`], where `type_name` prints a lifetime only when it is one.
    fn is_function_lifetime(&self, lifetime: Option<&syn::Lifetime>, env: &Env) -> bool {
        (lifetime.is_some() || !self.type_names) && env.is_function_lifetime(lifetime)
    }

    /// The node of a function pointer that gives only its name.
    fn name_function(&mut self, function: &syn::TypeFnPtr, env: &Env, depth: usize) -> NodeId {
        let mut env: Env = env.clone();
        let declared = function
            .lifetimes
            .iter()
            .flat_map(|bound| &bound.lifetimes)
            .filter_map(|param| match param {
                GenericParam::Lifetime(param) => Some(lifetime_name(&param.lifetime)),
                _ => None,
            });
        env.params.extend(
            declared
                .chain([LEFT_OUT.to_owned()])
                .map(|name: String| (name, Arg::Lifetime { of_function: true })),
        );
        let inputs: Vec<String> = function
            .inputs
            .iter()
            .map(|input| {
                let input: NodeId = self.lower_type(&input.ty, &env, depth + 1);
                self.name_of(input).to_owned()
            })
            .collect();
        let unsafety: &str = if function.unsafety.is_some() {
            "unsafe "
        } else {
            ""
        };
        let abi: Option<String> = function.abi.as_ref().map(|abi| {
            abi.name
                .as_ref()
                .map_or_else(|| "C".to_owned(), syn::LitStr::value)
        });
        let abi: String = abi
            .filter(|abi: &String| abi != "Rust")
            .map_or_else(String::new, |abi: String| format!("extern \"{abi}\" "));
        let mut name: String = format!("{unsafety}{abi}fn({})", inputs.join(", "));
        if let syn::ReturnType::Type(_, output) = &function.output {
            // One left out of the output is the one the inputs have.
            if function
                .inputs
                .iter()
                .any(|input| env.writes_other_lifetime(&input.ty))
            {
                env.params
                    .push((LEFT_OUT.to_owned(), Arg::Lifetime { of_function: false }));
            }
            let output: NodeId = self.lower_type(output, &env, depth + 1);
            let output: &str = self.name_of(output);
            if output != "()" {
                name.push_str(" -> ");
                name.push_str(output);
            }
        }
        self.node(name, Kind::Phantom)
    }

    /// Reports a type whose name is past [`NAME_LIMIT`].
    fn name_too_long(&mut self, span: Span) -> NodeId {
        self.report(
            DiagnosticKind::RecursionLimit,
            span,
            format!("with its arguments, this type's name is longer than {NAME_LIMIT} bytes"),
            Some("make a part of it a struct"),
        )
    }

    /// The node of a path type.
    fn lower_path(&mut self, ty: &TypePath, env: &Env, depth: usize) -> NodeId {
        let span: Span = ty.span();
        if ty.qself.is_some() {
            return self.report(
                DiagnosticKind::TraitDependent,
                span,
                format!(
                    "`{}` is a trait's associated type, which depends on trait resolution, \
                     which needs the compiler",
                    token_text(ty)
                ),
                Some(TRAIT_HELP),
            );
        }
        let path: &syn::Path = &ty.path;
        // Most types are one name, which needs no list.
        let one: [String; 1];
        let many: Vec<String>;
        let segments: &[String] = if path.segments.len() == 1 {
            one = [unraw(&path.segments[0].ident)];
            &one
        } else {
            many = path_segments(path);
            &many
        };
        if path.leading_colon.is_none() {
            let first: &str = &segments[0];
            let bound: Option<Arg> = env.param(first);
            if first == "Self" || bound.is_some() {
                if segments.len() > 1 {
                    return self.report(
                        DiagnosticKind::TraitDependent,
                        span,
                        format!(
                            "`{}` is an associated type, which depends on trait resolution, \
                             which needs the compiler",
                            token_text(ty)
                        ),
                        Some(TRAIT_HELP),
                    );
                }
                if first == "Self" {
                    return match env.self_node {
                        Some(node) => node,
                        None => self.report(
                            DiagnosticKind::UnknownType,
                            span,
                            "`Self` names a type only inside a type's definition".to_owned(),
                            None,
                        ),
                    };
                }
                return match bound {
                    Some(Arg::Type(node)) => self.use_node(node),
                    _ => self.report(
                        DiagnosticKind::UnknownType,
                        span,
                        format!("`{first}` is a const generic, not a type"),
                        None,
                    ),
                };
            }
        }
        let arguments: &PathArguments = &path.segments[path.segments.len() - 1].arguments;
        if let Some(item) = self.item_by_type_name(segments) {
            return self.instantiate(item, arguments, env, span, depth);
        }
        match self
            .names
            .resolve(segments, path.leading_colon.is_some(), env.scope)
        {
            Resolved::Item(item) => self.instantiate(item, arguments, env, span, depth),
            Resolved::Alias(alias) => self.expand_alias(alias, arguments, env, span, depth),
            Resolved::Extern(path) => self.lower_extern(&path, arguments, env, span, depth),
            Resolved::Primitive(name) => match table::primitive(&name) {
                Some(Entry::Type(_, Kind::Leaf(table))) => self.leaf(table),
                _ => self.missing(span, segments, Missing::Unknown),
            },
            Resolved::Module(_) => self.report(
                DiagnosticKind::UnknownType,
                span,
                format!("`{}` is a module, not a type", segments.join("::")),
                None,
            ),
            Resolved::Associated => self.report(
                DiagnosticKind::TraitDependent,
                span,
                format!(
                    "`{}` is an associated item, which depends on trait resolution, which needs \
                     the compiler",
                    segments.join("::")
                ),
                Some(TRAIT_HELP),
            ),
            Resolved::Missing(Missing::OtherFile { path, .. }) if self.names_only => {
                let name: String = [self.type_path.clone(), path.join("::")].join("::");
                self.name_with_arguments(name, arguments, env, depth)
            }
            Resolved::Missing(missing) => self.missing(span, segments, missing),
        }
    }

    /// The node of the type `name` with `arguments`, of which nothing but the name is known.
    fn name_with_arguments(
        &mut self,
        mut name: String,
        arguments: &PathArguments,
        env: &Env,
        depth: usize,
    ) -> NodeId {
        let mut names: Vec<String> = Vec::new();
        for arg in type_arguments(arguments) {
            names.push(match arg {
                GenericArgument::Type(ty) if !self.is_const(ty, env) => {
                    let node: NodeId = self.lower_type(ty, env, depth + 1);
                    self.name_of(node).to_owned()
                }
                _ => match self.const_arg(arg, env) {
                    Some(value) => value.to_string(),
                    None => return self.placeholder(),
                },
            });
        }
        if !names.is_empty() {
            name = format!("{name}<{}>", names.join(", "));
        }
        self.node(name, Kind::Phantom)
    }

    /// Whether the generic argument `ty`, which syn reads as a type, names a constant.
    fn is_const(&self, ty: &Type, env: &Env) -> bool {
        let Type::Path(TypePath {
            qself: None, path, ..
        }) = ty
        else {
            return false;
        };
        path.get_ident().is_some_and(|ident: &syn::Ident| {
            let name: String = unraw(ident);
            match env.param(&name) {
                Some(arg) => matches!(arg, Arg::Const(_)),
                None => {
                    self.names.const_item(env.scope, &name).is_some()
                        && matches!(
                            self.names.resolve(&[&name], false, env.scope),
                            Resolved::Missing(_)
                        )
                }
            }
        })
    }

    /// The node `id` where a schema is read, reporting what it kept (see `deferred`).
    fn use_node(&mut self, id: NodeId) -> NodeId {
        if !self.names_only
            && let Some(diagnostics) = self.deferred.get(&id)
        {
            self.diagnostics.extend(diagnostics.iter().cloned());
        }
        id
    }

    /// Reports a path that names nothing.
    fn missing(&mut self, span: Span, segments: &[String], missing: Missing) -> NodeId {
        let path: String = segments.join("::");
        let import: Option<String> = match segments {
            [name] => table::import_path(name),
            _ => None,
        };
        let message: String = match &missing {
            Missing::TooDeep => {
                return self.report(
                    DiagnosticKind::RecursionLimit,
                    span,
                    format!("`{path}` is imported through more than {USE_LIMIT} `use`s"),
                    Some("import it from where it is declared"),
                );
            }
            Missing::OtherFile { module, .. } => format!(
                "cannot find `{path}`: the module `{module}` is in another file, and only this \
                 file is read"
            ),
            Missing::Glob(glob) => format!(
                "cannot find `{path}`: it may come from `{glob}`, whose names are not in this \
                 file, and only this file is read"
            ),
            Missing::Unknown | Missing::Cycle if import.is_some() => {
                format!("cannot find `{path}`: nothing here declares or imports it")
            }
            Missing::Unknown | Missing::Cycle => format!(
                "cannot find `{path}`: only this file's types and the types json-schema-rs maps \
                 are known here"
            ),
        };
        let help: String = match (import, missing) {
            (Some(import), _) if self.foreign => format!("write `{import}`"),
            (Some(import), _) => format!("add `use {import};`"),
            (None, _) if self.foreign => self.unknown_help(),
            (None, Missing::OtherFile { .. }) => {
                "paste the module's types into this file".to_owned()
            }
            (None, Missing::Glob(_)) => "paste the type into this file".to_owned(),
            (None, _) => self.unknown_help(),
        };
        self.report(DiagnosticKind::UnknownType, span, message, Some(&help))
    }

    /// The help of a type that is not known: for the root option, the types it can name.
    fn unknown_help(&self) -> String {
        if !self.foreign {
            return UNKNOWN_HELP.to_owned();
        }
        if self.roots.is_empty() {
            return "add `#[derive(ToJsonSchema)]` to a struct or enum: no type can be the root"
                .to_owned();
        }
        let shown: Vec<String> = self
            .roots
            .iter()
            .take(ROOTS_SHOWN)
            .map(|root: &RootCandidate| {
                let arguments: &str = if root.generic { "<..>" } else { "" };
                format!("`{}{arguments}`", root.name)
            })
            .collect();
        let more: String = match self.roots.len() - shown.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        format!("the root can be {}{more}", shown.join(", "))
    }

    // ---------------------------------------------------------------------- table types

    /// The node of a std or third-party type.
    fn lower_extern(
        &mut self,
        path: &[String],
        arguments: &PathArguments,
        env: &Env,
        span: Span,
        depth: usize,
    ) -> NodeId {
        if path.len() == 1 {
            return self.report(
                DiagnosticKind::UnknownType,
                span,
                format!("`{}` is a crate, not a type", path[0]),
                None,
            );
        }
        if let [krate, module @ ("io" | "fmt" | "thread"), "Result"] =
            path.iter().map(String::as_str).collect::<Vec<&str>>()[..]
            && matches!(krate, "std" | "core" | "alloc")
        {
            let error: &str = match module {
                "io" => "std::io::Error",
                "fmt" => "std::fmt::Error",
                _ => "Box<dyn Any + Send>",
            };
            return self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "`{module}::Result` is a `Result` with the error `{error}`, which has no \
                     `ToJsonSchema`"
                ),
                Some("write `Result<T, E>` with an error type that derives it"),
            );
        }
        let help: String = self.unknown_help();
        match extern_entry(path) {
            Some(Entry::Type(name, kind)) => self.node(name.into_owned(), kind),
            Some(Entry::Generic(generic)) => {
                self.lower_generic(generic, &path[path.len() - 1], arguments, env, span, depth)
            }
            None if self.names_only => {
                let name: String = match table::schemaless(path) {
                    Some(name) => name.to_owned(),
                    None if self.type_names => path.join("::"),
                    None => normalized(path).join("::"),
                };
                self.name_with_arguments(name, arguments, env, depth)
            }
            None if is_crate(&path[0]) => self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "`{}` is not one of the types json-schema-rs maps",
                    path.join("::")
                ),
                Some(&help),
            ),
            None => self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "cannot find `{}`: the crate `{}` is not read here, and only this file's \
                     types and the types json-schema-rs maps are known",
                    path.join("::"),
                    path[0]
                ),
                Some(&help),
            ),
        }
    }

    /// The node of a generic type of the table.
    fn lower_generic(
        &mut self,
        generic: Generic,
        name: &str,
        arguments: &PathArguments,
        env: &Env,
        span: Span,
        depth: usize,
    ) -> NodeId {
        let args: Vec<&GenericArgument> = type_arguments(arguments);
        if let Some(wrong) = self.check_arity(generic, name, args.len(), span) {
            return wrong;
        }
        match generic {
            Generic::Optional(path) => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let name: String = format!("{path}<{}>", self.name_of(inner));
                self.node(name, Kind::Optional(inner))
            }
            Generic::Wrapper(path) => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let name: String = format!("{path}<{}>", self.name_of(inner));
                self.node(name, Kind::Wrapper(inner))
            }
            Generic::StrPointer(pointer) => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                if self.name_of(inner) == "str" {
                    return self.leaf(pointer.of_str());
                }
                let lifetime: &str = if pointer == table::StrPointer::Cow {
                    "'_, "
                } else {
                    ""
                };
                let name: String = format!("{}<{lifetime}{}>", pointer.path(), self.name_of(inner));
                self.node(name, Kind::Wrapper(inner))
            }
            Generic::Seq(path) => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let name: String = format!("{path}<{}>", self.name_of(inner));
                self.node(name, Kind::Seq(inner))
            }
            Generic::SmallVec => self.lower_small_vec(args[0], env, span, depth),
            Generic::Set(path) => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let hasher: String = args
                    .get(1)
                    .map_or_else(String::new, |hasher| self.hasher_suffix(hasher, env, depth));
                let name: String = format!("{path}<{}{hasher}>", self.name_of(inner));
                self.node(name, Kind::Set(inner))
            }
            Generic::Map(path) => self.lower_map(path, &args, env, depth),
            Generic::Pair(path, names) => {
                let first: NodeId = self.type_arg(args[0], env, depth);
                let second: NodeId = self.type_arg(args[1], env, depth);
                let name: String =
                    format!("{path}<{}, {}>", self.name_of(first), self.name_of(second));
                self.node(name, Kind::Pair(first, second, names))
            }
            Generic::Bound => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let name: String = format!("{}<{}>", table::bound_path(), self.name_of(inner));
                self.node(name, Kind::Bound(inner))
            }
            Generic::Range(path, fields) => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let name: String = format!("{path}<{}>", self.name_of(inner));
                self.node(name, Kind::Range(inner, fields))
            }
            Generic::Phantom => {
                let inner: String = self.arg_text(args[0], env, depth);
                self.node(format!("{}<{inner}>", table::phantom_path()), Kind::Phantom)
            }
            Generic::NonZero | Generic::Saturating => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                self.lower_integer_wrapper(generic, name, inner, span)
            }
            Generic::ArrayVec => {
                let inner: NodeId = self.type_arg(args[0], env, depth);
                let Some(cap) = self.const_arg(args[1], env) else {
                    return self.placeholder();
                };
                let name: String = format!("{}<{}, {cap}>", table::ARRAY_VEC, self.name_of(inner));
                self.node(name, Kind::Bounded(inner, cap))
            }
            Generic::ArrayString => {
                let Some(cap) = self.const_arg(args[0], env) else {
                    return self.placeholder();
                };
                self.node(
                    format!("{}<{cap}>", table::ARRAY_STRING),
                    Kind::ArrayString(cap),
                )
            }
            Generic::DateTime => {
                let zone: String = self.arg_text(args[0], env, depth);
                self.node(
                    format!("{}<{zone}>", table::CHRONO_DATE_TIME),
                    Kind::Kernel(crate::reverse_code_gen::kernels::date_time),
                )
            }
        }
    }

    /// A diagnostic when `count` arguments are wrong for `generic`, written `name`.
    fn check_arity(
        &mut self,
        generic: Generic,
        name: &str,
        count: usize,
        span: Span,
    ) -> Option<NodeId> {
        let (min, max): (usize, usize) = match generic {
            Generic::Set(_) => (1, 2),
            Generic::Map(_) => (2, 3),
            Generic::Pair(..) | Generic::ArrayVec => (2, 2),
            _ => (1, 1),
        };
        (count < min || count > max).then(|| {
            self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "`{name}` takes {min}{} generic argument{} here, not {count}",
                    if max > min {
                        format!(" or {max}")
                    } else {
                        String::new()
                    },
                    if max == 1 { "" } else { "s" },
                ),
                Some("rustc rejects this too"),
            )
        })
    }

    /// `NonZero<T>` or `Saturating<T>` (`generic`, written `name`) of the integer `inner`.
    fn lower_integer_wrapper(
        &mut self,
        generic: Generic,
        name: &str,
        inner: NodeId,
        span: Span,
    ) -> NodeId {
        if self.failed == Some(inner) {
            return inner;
        }
        let integer: String = self.name_of(inner).to_owned();
        let table: Option<LeafVTable> = if generic == Generic::NonZero {
            table::non_zero(&integer)
        } else {
            table::saturating(&integer)
        };
        match table {
            Some(table) => self.leaf(table),
            None => self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "`{name}<{integer}>` has no `ToJsonSchema`: its argument must be an integer \
                     type"
                ),
                None,
            ),
        }
    }

    /// `SmallVec<[T; N]>`.
    fn lower_small_vec(
        &mut self,
        arg: &GenericArgument,
        env: &Env,
        span: Span,
        depth: usize,
    ) -> NodeId {
        let GenericArgument::Type(Type::Array(array)) = arg else {
            return self.report(
                DiagnosticKind::UnknownType,
                span,
                "`SmallVec` takes an array type, as in `SmallVec<[T; 4]>`".to_owned(),
                Some("rustc rejects this too"),
            );
        };
        let inner: NodeId = self.lower_type(&array.elem, env, depth + 1);
        let Some(len) = self.eval_const(&array.len, env) else {
            return self.placeholder();
        };
        let name: String = format!("{}<[{}; {len}]>", table::SMALL_VEC, self.name_of(inner));
        self.node(name, Kind::Seq(inner))
    }

    /// A map of `args` (key, value and maybe a hasher).
    fn lower_map(
        &mut self,
        path: &str,
        args: &[&GenericArgument],
        env: &Env,
        depth: usize,
    ) -> NodeId {
        let key: NodeId = self.type_arg(args[0], env, depth);
        let value: NodeId = self.type_arg(args[1], env, depth);
        let is_key: bool = matches!(
            &self.graph.nodes[key].kind,
            Kind::Leaf(table) if table.key_names.is_some()
        );
        if !is_key
            && !self.names_only
            && !self.deferred.contains_key(&key)
            && self.failed != Some(key)
        {
            let key_name: String = self.name_of(key).to_owned();
            return self.report(
                DiagnosticKind::UnknownType,
                args[0].span(),
                format!(
                    "`{key_name}` cannot be a map key here: `ToJsonSchemaKey` covers the string \
                     types, the integers, `bool` and `char`"
                ),
                Some("use `String` keys, or a `Vec` of pairs"),
            );
        }
        let hasher: String = args
            .get(2)
            .map_or_else(String::new, |hasher| self.hasher_suffix(hasher, env, depth));
        let name: String = format!(
            "{path}<{}, {}{hasher}>",
            self.name_of(key),
            self.name_of(value)
        );
        self.node(name, Kind::Map(key, value))
    }

    /// `, Hasher` for a hasher argument, empty for std's `RandomState` (the default, which
    /// `type_name` leaves out). Any hasher works: it never needs a schema.
    fn hasher_suffix(&mut self, hasher: &GenericArgument, env: &Env, depth: usize) -> String {
        let name: String = self.arg_text(hasher, env, depth);
        if name == std::any::type_name::<RandomState>() {
            return String::new();
        }
        format!(", {name}")
    }

    /// The type name of an argument that needs no schema (a hasher, a marker, a time zone). A
    /// name alone must still be one the file declares or imports.
    fn arg_text(&mut self, arg: &GenericArgument, env: &Env, depth: usize) -> String {
        let GenericArgument::Type(ty) = arg else {
            return unraw_text(arg);
        };
        if !self.names_only
            && let Type::Path(path) = ty
            && let Some(ident) = path.path.get_ident()
        {
            let name: [String; 1] = [unraw(ident)];
            if name[0] != "Self"
                && env.param(&name[0]).is_none()
                && self.names.resolve(&name, false, env.scope)
                    == Resolved::Missing(Missing::Unknown)
            {
                self.missing(ident.span(), &name, Missing::Unknown);
            }
        }
        self.name_only(ty, env, depth + 1)
    }

    /// The node of a type argument.
    fn type_arg(&mut self, arg: &GenericArgument, env: &Env, depth: usize) -> NodeId {
        match arg {
            GenericArgument::Type(ty) => self.lower_type(ty, env, depth + 1),
            _ => self.report(
                DiagnosticKind::UnknownType,
                arg.span(),
                format!("`{}` is not a type argument", token_text(arg)),
                None,
            ),
        }
    }

    /// The value of a const argument (`3`, `{ N }`, `N`).
    fn const_arg(&mut self, arg: &GenericArgument, env: &Env) -> Option<usize> {
        let value: u128 = match arg {
            GenericArgument::Const(expr) => self.eval_const(expr, env)?,
            GenericArgument::Type(Type::Path(path))
                if path.qself.is_none() && path.path.get_ident().is_some() =>
            {
                let ident = path.path.get_ident()?;
                self.const_named(&unraw(ident), env, ident.span())?
            }
            _ => {
                self.const_error(arg);
                return None;
            }
        };
        let Ok(value) = usize::try_from(value) else {
            self.const_error(arg);
            return None;
        };
        Some(value)
    }

    // ------------------------------------------------------------------------- constants

    /// The value of a const expression: a literal, a const parameter or a literal `const` of
    /// the file.
    fn eval_const(&mut self, expr: &Expr, env: &Env) -> Option<u128> {
        let mut expr: &Expr = expr;
        // Blocks, parentheses and groups nest as deep as written; each step goes one level in.
        loop {
            match expr {
                Expr::Block(block) if block.block.stmts.len() == 1 && block.attrs.is_empty() => {
                    match &block.block.stmts[0] {
                        syn::Stmt::Expr(inner, None) => expr = inner,
                        _ => break,
                    }
                }
                Expr::Paren(inner) => expr = &inner.expr,
                Expr::Group(inner) => expr = &inner.expr,
                _ => break,
            }
        }
        match expr {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Int(int), ..
            }) => {
                if let Ok(value) = int.base10_parse::<u128>() {
                    return Some(value);
                }
            }
            Expr::Path(path) if path.qself.is_none() => {
                if let Some(ident) = path.path.get_ident() {
                    return self.const_named(&unraw(ident), env, ident.span());
                }
            }
            _ => {}
        }
        self.const_error(expr);
        None
    }

    /// The value of the const parameter or `const` item `name`.
    fn const_named(&mut self, name: &str, env: &Env, span: Span) -> Option<u128> {
        if let Some(arg) = env.param(name) {
            return match arg {
                Arg::Const(value) => Some(value),
                Arg::Type(_) | Arg::Lifetime { .. } => {
                    self.report(
                        DiagnosticKind::ConstExpr,
                        span,
                        format!("`{name}` is a type, not a constant"),
                        None,
                    );
                    None
                }
            };
        }
        if let Some(item) = self.names.const_item(env.scope, name) {
            if item.value.is_none() {
                self.report(
                    DiagnosticKind::ConstExpr,
                    span,
                    format!(
                        "`{name}` is not a literal `const`, and only compiled code can evaluate it"
                    ),
                    Some("write `const N: usize = 3;` with the number itself"),
                );
            }
            return item.value;
        }
        self.report(
            DiagnosticKind::ConstExpr,
            span,
            format!(
                "cannot find the constant `{name}`: an array length must be a literal or a \
                 literal `const` in this file"
            ),
            Some("write the number, or `const N: usize = 3;` in this file"),
        );
        None
    }

    /// Reports a const expression that cannot be evaluated.
    fn const_error<T: ToTokens + Spanned>(&mut self, expr: &T) -> NodeId {
        self.report(
            DiagnosticKind::ConstExpr,
            expr.span(),
            format!(
                "`{}` cannot be evaluated here: an array length or const argument must be a \
                 literal or a literal `const` in this file",
                token_text(expr)
            ),
            Some("write the number, or `const N: usize = 3;` in this file"),
        )
    }

    // ------------------------------------------------------------- aliases and user types

    /// The type alias `alias` with `arguments`.
    fn expand_alias(
        &mut self,
        alias: usize,
        arguments: &PathArguments,
        env: &Env,
        span: Span,
        depth: usize,
    ) -> NodeId {
        let item: &'f syn::ItemType = &self.file.aliases[alias].item;
        let scope: ScopeId = self.file.aliases[alias].scope;
        if let Some(&node) = self.known.aliases.get(&alias)
            && matches!(arguments, PathArguments::None)
        {
            return node;
        }
        if matches!(arguments, PathArguments::None) && item.generics.params.is_empty() {
            self.expand_chain(alias, env, span, depth);
        }
        let problems: usize = self.diagnostics.len();
        let Some((params, _)) = self.bind_params(
            Params {
                generics: &item.generics,
                scope,
                ident: &item.ident,
            },
            arguments,
            env,
            span,
            depth,
        ) else {
            return self.placeholder();
        };
        let alias_env: Env = Env {
            scope,
            self_node: None,
            params,
        };
        let node: NodeId = self.lower_type(&item.ty, &alias_env, depth + 1);
        if item.generics.params.is_empty() && self.diagnostics.len() == problems {
            self.known.aliases.insert(alias, node);
        }
        node
    }

    /// Expands first the aliases the alias `alias` names through, as `type A = B;` does, the
    /// innermost first: each is then known, so a chain of aliases recurses no deeper than one.
    /// What they report is left to the expansion that reaches them.
    fn expand_chain(&mut self, alias: usize, env: &Env, span: Span, depth: usize) {
        if !self.chaining.insert(alias) {
            return;
        }
        let mut chain: Vec<usize> = Vec::new();
        let mut at: usize = alias;
        while let Some(next) = self.plain_alias(at) {
            if self.known.aliases.contains_key(&next) || !self.chaining.insert(next) {
                break;
            }
            chain.push(next);
            at = next;
        }
        let problems: usize = self.diagnostics.len();
        for &inner in chain.iter().rev() {
            self.expand_alias(inner, &PathArguments::None, env, span, depth);
            if self.diagnostics.len() > problems {
                self.diagnostics.truncate(problems);
                break;
            }
        }
        self.chaining.remove(&alias);
        for inner in chain {
            self.chaining.remove(&inner);
        }
    }

    /// The alias without parameters that the alias `alias` is, when its type is a path to one.
    fn plain_alias(&self, alias: usize) -> Option<usize> {
        let Type::Path(TypePath {
            qself: None, path, ..
        }) = &*self.file.aliases[alias].item.ty
        else {
            return None;
        };
        if path
            .segments
            .iter()
            .any(|segment| !matches!(segment.arguments, PathArguments::None))
        {
            return None;
        }
        let segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment| unraw(&segment.ident))
            .collect();
        let scope: ScopeId = self.file.aliases[alias].scope;
        match self
            .names
            .resolve(&segments, path.leading_colon.is_some(), scope)
        {
            Resolved::Alias(next) if self.file.aliases[next].item.generics.params.is_empty() => {
                Some(next)
            }
            _ => None,
        }
    }

    /// The lifetime parameters of `generics` whose argument (written in `env`) is a lifetime a
    /// function pointer declares: it stays one under the parameter's name.
    fn function_lifetimes(
        &self,
        generics: &syn::Generics,
        arguments: &PathArguments,
        env: &Env,
    ) -> Vec<(String, Arg)> {
        let given: Vec<&syn::Lifetime> = lifetime_arguments(arguments);
        generics
            .lifetimes()
            .enumerate()
            .filter(|(index, _)| self.is_function_lifetime(given.get(*index).copied(), env))
            .map(|(_, param)| {
                let name: String = lifetime_name(&param.lifetime);
                (name, Arg::Lifetime { of_function: true })
            })
            .collect()
    }

    /// Binds `generics` to `arguments` (written in `env`), defaults filled in from `scope`;
    /// also gives the rendered arguments as `type_name` prints them (`None` for no
    /// parameter).
    fn bind_params(
        &mut self,
        item: Params<'_>,
        arguments: &PathArguments,
        env: &Env,
        span: Span,
        depth: usize,
    ) -> Option<BoundParams> {
        let Params {
            generics,
            scope,
            ident,
        } = item;
        let given: Vec<&GenericArgument> = type_arguments(arguments);
        let params: Vec<&GenericParam> = generics
            .params
            .iter()
            .filter(|param| !matches!(param, GenericParam::Lifetime(_)))
            .collect();
        let of_function: Vec<(String, Arg)> = self.function_lifetimes(generics, arguments, env);
        let lifetimes: usize = generics.params.len() - params.len();
        if given.len() > params.len() {
            self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "`{ident}` takes {} generic argument{}, not {}",
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    given.len()
                ),
                Some("rustc rejects this too"),
            );
            return None;
        }
        // The parameters bound so far, which a default may name.
        let first: usize = of_function.len();
        let mut bound: Env = Env {
            scope,
            self_node: None,
            params: of_function,
        };
        bound.params.reserve(params.len());
        // Whether each argument is the parameter's default (`type_name` leaves trailing ones
        // out).
        let mut defaulted: Vec<bool> = Vec::with_capacity(params.len());
        for (index, param) in params.iter().enumerate() {
            let (name, arg, is_default): (String, Arg, bool) = match param {
                GenericParam::Type(param) => {
                    let default: Option<NodeId> = param
                        .default
                        .as_ref()
                        .map(|(_, default)| self.lower_soft(default, &bound, depth));
                    let arg: NodeId = match (given.get(index), default) {
                        (Some(GenericArgument::Type(ty)), _) => self.lower_soft(ty, env, depth),
                        (Some(arg), _) => self.type_arg(arg, env, depth),
                        (None, Some(default)) => default,
                        (None, None) => {
                            self.missing_argument(ident, params.len(), given.len(), span);
                            return None;
                        }
                    };
                    // By name: a type without a schema gets a node each time it is lowered.
                    let is_default: bool = default
                        .is_some_and(|default: NodeId| self.name_of(default) == self.name_of(arg));
                    (unraw(&param.ident), Arg::Type(arg), is_default)
                }
                GenericParam::Const(param) => {
                    let default: Option<u128> = match &param.default {
                        Some((_, default)) => Some(self.eval_const(default, &bound)?),
                        None => None,
                    };
                    let value: u128 = match (given.get(index), default) {
                        (Some(arg), _) => u128::try_from(self.const_arg(arg, env)?).ok()?,
                        (None, Some(default)) => default,
                        (None, None) => {
                            self.missing_argument(ident, params.len(), given.len(), span);
                            return None;
                        }
                    };
                    (
                        unraw(&param.ident),
                        Arg::Const(value),
                        default == Some(value),
                    )
                }
                GenericParam::Lifetime(_) => continue,
            };
            bound.params.push((name, arg));
            defaulted.push(is_default);
        }
        if generics.params.is_empty() {
            return Some((bound.params, None));
        }
        let shown: usize = defaulted
            .iter()
            .rposition(|is_default| !is_default)
            .map_or(0, |last| last + 1);
        let mut parts: Vec<String> = vec!["'_".to_owned(); lifetimes];
        parts.extend(
            bound.params[first..first + shown]
                .iter()
                .map(|(_, arg)| self.arg_name(*arg)),
        );
        let rendered: Option<String> =
            (!parts.is_empty()).then(|| format!("<{}>", parts.join(", ")));
        Some((bound.params, rendered))
    }

    /// Reports a generic type written without all its arguments.
    fn missing_argument(&mut self, ident: &syn::Ident, needed: usize, given: usize, span: Span) {
        if self.root && given == 0 {
            self.report(
                DiagnosticKind::GenericRoot,
                span,
                format!("`{ident}` is generic, and its schema depends on its arguments"),
                Some(&format!(
                    "pick a root with type arguments, e.g. `{ident}<User>`, or add `type Root = \
                     {ident}<User>;`"
                )),
            );
            return;
        }
        self.report(
            DiagnosticKind::UnknownType,
            span,
            format!(
                "`{ident}` takes {needed} generic argument{}, not {given}",
                if needed == 1 { "" } else { "s" }
            ),
            Some("rustc rejects this too"),
        );
    }

    /// Lowers a generic argument, keeping its diagnostics until a schema reads it (see
    /// `deferred`).
    fn lower_soft(&mut self, ty: &Type, env: &Env, depth: usize) -> NodeId {
        // A parameter passed on as it is keeps what its argument kept.
        if let Type::Path(path) = ty
            && let Some(ident) = path.path.get_ident()
            && let Some(Arg::Type(node)) = env.param(&unraw(ident))
        {
            return node;
        }
        let mark: usize = self.diagnostics.len();
        let node: NodeId = self.lower_type(ty, env, depth + 1);
        if self.diagnostics.len() == mark {
            return node;
        }
        let kept: Vec<SourceDiagnostic> = each_once(self.diagnostics.split_off(mark));
        let type_name: String = self.name_only(ty, env, depth + 1);
        let id: NodeId = self.graph.nodes.len();
        self.graph.nodes.push(Node {
            type_name,
            reads_absent: false,
            kind: Kind::Phantom,
        });
        self.deferred.insert(id, kept);
        id
    }

    /// The node of the item `item` with `arguments`, instantiated once per argument list.
    fn instantiate(
        &mut self,
        item: usize,
        arguments: &PathArguments,
        env: &Env,
        span: Span,
        depth: usize,
    ) -> NodeId {
        let file: &'f SourceFile = self.file;
        let source = &file.items[item];
        let ident: &syn::Ident = &source.input.ident;
        if !source.derives && !self.names_only {
            return self.not_derived(item, span);
        }
        let Some((params, rendered)) = self.bind_params(
            Params {
                generics: &source.input.generics,
                scope: source.scope,
                ident,
            },
            arguments,
            env,
            span,
            depth,
        ) else {
            return self.placeholder();
        };
        let mut type_name: String = self.item_path(source.scope, ident);
        let path_length: usize = type_name.len();
        if let Some(rendered) = &rendered {
            type_name.push_str(rendered);
        }
        if let Some(&id) = self.known.nodes.get(&type_name) {
            return id;
        }
        if type_name.len() > NAME_LIMIT {
            return self.name_too_long(span);
        }
        if self.names_only {
            return self.node(type_name, Kind::Phantom);
        }
        let per_instantiation: bool = !params.is_empty();
        self.instantiations += usize::from(per_instantiation);
        if per_instantiation
            && (self.depth >= INSTANTIATION_LIMIT || self.instantiations > INSTANTIATIONS_LIMIT)
        {
            return self.report(
                DiagnosticKind::RecursionLimit,
                span,
                format!(
                    "reached the recursion limit while instantiating `{}<..>`",
                    &type_name[..path_length]
                ),
                Some(
                    "a type that holds itself with a bigger argument each time (`A<T>` holding \
                     `A<Vec<T>>`) never ends; rustc stops there too",
                ),
            );
        }
        let schema_id: &'static str = if per_instantiation {
            intern::str(&type_name)
        } else {
            let mut id: String = self.module_only_path(source.scope);
            id.push_str("::");
            id.push_str(&ident.to_string());
            intern::str(&id)
        };
        let def: usize = self.graph.defs.len();
        let node: NodeId = self.node(type_name.clone(), Kind::User(def));
        self.graph.defs.push(Def {
            schema_id,
            self_id: intern::str(&type_name),
            keys_id: intern::str(&[table::phantom_path(), "<", &type_name, ">"].concat()),
            name: if per_instantiation {
                derive_support::generic_name(&type_name)
            } else {
                unraw(ident)
            },
            resource_id: None,
            inline: false,
            body: DefBody::Pending,
        });
        self.queue.push_back(Pending {
            def,
            item,
            env: Env {
                scope: source.scope,
                self_node: Some(node),
                params,
            },
            depth: self.depth + usize::from(per_instantiation),
        });
        node
    }

    /// Reports an item of the file that has no derived `ToJsonSchema`.
    fn not_derived(&mut self, item: usize, span: Span) -> NodeId {
        let ident: &'f syn::Ident = &self.file.items[item].input.ident;
        if let Some(inactive) = self.inactive_derive(item) {
            let diagnostic: SourceDiagnostic = self.inactive_derive_diagnostic(ident, inactive);
            self.diagnostics.push(diagnostic);
            return self.placeholder();
        }
        let file: &'f SourceFile = self.file;
        let hand_written: bool = self
            .hand_written
            .get_or_init(|| {
                file.impls
                    .iter()
                    .filter(|head| head.trait_ == ImplTrait::ToJsonSchema)
                    .filter_map(|head| match &*head.item.self_ty {
                        Type::Path(path) => path.path.segments.last(),
                        _ => None,
                    })
                    .map(|last: &syn::PathSegment| unraw(&last.ident))
                    .collect()
            })
            .contains(&unraw(ident));
        if hand_written {
            return self.report(
                DiagnosticKind::HandWrittenImpl,
                span,
                format!(
                    "`{ident}` has a hand-written `ToJsonSchema`, which only compiled code can run"
                ),
                Some("derive `ToJsonSchema` instead to see its schema here"),
            );
        }
        self.report(
            DiagnosticKind::NoDerive,
            span,
            format!("`{ident}` does not derive `ToJsonSchema`"),
            Some("add `ToJsonSchema` to its `#[derive(...)]`"),
        )
    }

    /// The dropped `cfg_attr` that holds the derive of `item`.
    fn inactive_derive(&self, item: usize) -> Option<&'m Inactive> {
        let dropped: &'m Dropped = self.dropped;
        dropped
            .get(&item)?
            .iter()
            .find(|inactive: &&Inactive| inactive.derives)
    }

    /// The diagnostic of the type `ident`, whose derive is in `inactive`, at that attribute.
    fn inactive_derive_diagnostic(
        &self,
        ident: &syn::Ident,
        inactive: &Inactive,
    ) -> SourceDiagnostic {
        self.file.diagnostic(
            DiagnosticKind::InactiveCfgAttr,
            inactive.span,
            format!(
                "`{ident}` derives `ToJsonSchema` only under `{}`, and no `cfg` is set here",
                inactive.condition
            ),
            Some("write the derive without `cfg_attr` to see the schema here".to_owned()),
        )
    }

    /// Reports a file without a root: the first derive a `cfg_attr` hides, else that there is
    /// none.
    pub(super) fn report_no_root(&mut self) {
        // What could not be read may be the type that derives it.
        if !self.file.diagnostics.is_empty() {
            return;
        }
        let hidden: Option<(usize, &Inactive)> = (0..self.file.items.len())
            .find_map(|item: usize| Some((item, self.inactive_derive(item)?)));
        if let Some((item, inactive)) = hidden {
            let diagnostic: SourceDiagnostic =
                self.inactive_derive_diagnostic(&self.file.items[item].input.ident, inactive);
            self.diagnostics.push(diagnostic);
            return;
        }
        let help: &str = if self.roots.is_empty() {
            "add `#[derive(ToJsonSchema)]` to a struct or enum, or `type Root = ...;`"
        } else {
            "every type that derives it is generic: add `type Root = ...;` with type arguments"
        };
        let message: &str = if self.roots.is_empty() {
            "no type derives `ToJsonSchema`, so there is no root"
        } else {
            "no type can be the root by itself"
        };
        self.report_without_place(
            DiagnosticKind::NoDerive,
            message.to_owned(),
            Some(help.to_owned()),
        );
    }

    /// Warns of the `cfg_attr`s on and in `item` that hold attributes its schema would follow.
    fn warn_inactive(&mut self, item: usize) {
        let dropped: &'m Dropped = self.dropped;
        for inactive in dropped.get(&item).into_iter().flatten() {
            if inactive.describes || self.reads_validation && inactive.validates {
                self.warnings.push(self.file.diagnostic(
                    DiagnosticKind::InactiveCfgAttr,
                    inactive.span,
                    format!(
                        "this attribute applies only under `{}`, and no `cfg` is set here, so \
                         the schema does not follow it",
                        inactive.condition
                    ),
                    Some("write what it holds without `cfg_attr` to see its effect".to_owned()),
                ));
            }
        }
    }

    /// `module_path::scope::Name` as `type_name` prints an item of `scope`: without `r#`, which
    /// `module_path!()` keeps.
    fn item_path(&self, scope: ScopeId, ident: &syn::Ident) -> String {
        let mut path: String = String::with_capacity(self.type_path.len() + PATH_ROOM);
        path.push_str(&self.type_path);
        for name in self.file.scope_path(scope) {
            path.push_str("::");
            path.push_str(&unraw(name));
        }
        path.push_str("::");
        path.push_str(&unraw(ident));
        path
    }

    /// In the `type_name` mode (`lower_item_as`), the item of the file whose full path, as
    /// [`std::any::type_name`] prints it, is `segments`.
    fn item_by_type_name(&self, segments: &[String]) -> Option<usize> {
        if !self.type_names {
            return None;
        }
        let path: String = segments.join("::");
        self.file
            .items
            .iter()
            .position(|item| self.item_path(item.scope, &item.input.ident) == path)
    }

    /// `module_path!()` in `scope`: the modules only (a function adds no segment).
    fn module_only_path(&self, scope: ScopeId) -> String {
        let mut names: Vec<String> = Vec::new();
        let mut at: Option<ScopeId> = Some(scope);
        while let Some(id) = at {
            let current = self.file.scope(id);
            if matches!(current.kind, ScopeKind::Module { .. }) {
                names.extend(current.name.as_ref().map(ToString::to_string));
            }
            at = current.parent;
        }
        let mut path: String = String::with_capacity(self.module_path.len() + PATH_ROOM);
        path.push_str(self.module_path);
        for name in names.iter().rev() {
            path.push_str("::");
            path.push_str(name);
        }
        path
    }

    // --------------------------------------------------------------------------- bodies

    /// The model of item `item`, read the first time (its errors reported then).
    fn model(&mut self, item: usize) -> Option<&'m TypeModel<'f>> {
        let models: &'m Models<'f> = self.models;
        let cell: &'m OnceCell<Option<TypeModel<'f>>> = &models[item];
        if cell.get().is_none() {
            self.warn_inactive(item);
            let file: &'f SourceFile = self.file;
            let model: Option<TypeModel<'f>> =
                match read_source_model(&file.items[item].input, self.writes) {
                    Ok(model) => Some(model),
                    Err(errors) => {
                        for error in errors {
                            // Every error of the reader has a code; the kind carries it apart from the message.
                            let text: String = error.to_string();
                            let (code, message): (u16, &str) =
                                codes::split(&text).unwrap_or((0, &text));
                            let kind: DiagnosticKind = DiagnosticKind::Attribute { code };
                            self.report(kind, error.span(), message.to_owned(), None);
                        }
                        None
                    }
                };
            let _ = cell.set(model);
        }
        cell.get().and_then(Option::as_ref)
    }

    /// Lowers the body of a derived type.
    fn lower_body(&mut self, pending: &Pending) {
        self.depth = pending.depth;
        let Some(model) = self.model(pending.item) else {
            return;
        };
        let env: &Env = &pending.env;
        let at: Span = model.ident.span();
        let (body, resource_id): (DefBody, Option<String>) = self.def_body(&model.body, env, at);
        let def: &mut Def = &mut self.graph.defs[pending.def];
        def.body = body;
        def.resource_id = resource_id;
        if let Some(container) = model.body.container() {
            def.inline = container.inline;
            if let Some(rename) = &container.rename {
                def.name = if pending.env.params.is_empty() {
                    rename.clone()
                } else {
                    derive_support::renamed_generic_name(rename, def.self_id)
                };
            }
        }
    }

    /// A derived type's body and resource id.
    #[expect(clippy::too_many_lines, reason = "one arm per body")]
    fn def_body(&mut self, body: &Body<'_>, env: &Env, at: Span) -> (DefBody, Option<String>) {
        match body {
            Body::Forwarded(ty) => (DefBody::Forwarded(self.lower_parsed(ty, at, env)), None),
            Body::Newtype(newtype) => self.newtype(newtype, env),
            Body::Object {
                container,
                spec,
                keys,
            } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                let spec: LObject = self.object(spec, env, at);
                (
                    DefBody::Object {
                        container,
                        spec,
                        keys: keys.as_ref().map(taken_keys),
                    },
                    id,
                )
            }
            Body::Tuple {
                container,
                items,
                required,
                omitted,
            } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                let items: Vec<NodeId> = items
                    .iter()
                    .map(|item: &&Type| self.lower_type(item, env, 0))
                    .collect();
                (
                    DefBody::Tuple {
                        container,
                        items,
                        required: *required,
                        omitted: omitted.clone(),
                    },
                    id,
                )
            }
            Body::Unit { container } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                (DefBody::Unit { container }, id)
            }
            Body::Repr {
                container,
                variants,
            } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                let values: Vec<i128> = self.discriminants(variants, env);
                (DefBody::Repr { container, values }, id)
            }
            Body::ValueEnum {
                container,
                values,
                spec,
                tagged_when_buffered,
                keys,
            } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                let values: Vec<LValue> = values
                    .iter()
                    .map(|value: &EnumValue| self.value(value))
                    .collect();
                let spec: LEnum = self.enumeration(spec, env, at);
                let keys: LKeys = self.enum_keys(keys, env, at);
                (
                    DefBody::ValueEnum {
                        container,
                        values,
                        spec,
                        tagged_when_buffered: *tagged_when_buffered,
                        keys,
                    },
                    id,
                )
            }
            Body::Enum {
                container,
                spec,
                keys,
            } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                let spec: LEnum = self.enumeration(spec, env, at);
                let keys: LKeys = self.enum_keys(keys, env, at);
                (
                    DefBody::Enum {
                        container,
                        spec,
                        keys,
                    },
                    id,
                )
            }
        }
    }

    /// A newtype struct's body and resource id.
    fn newtype(&mut self, newtype: &NewtypeModel<'_>, env: &Env) -> (DefBody, Option<String>) {
        let container: LContainer = self.container(&newtype.container);
        let id: Option<String> = container.id.clone();
        let spec: LNewtype = LNewtype {
            container,
            minimum: newtype.minimum.as_ref().map(number),
            maximum: newtype.maximum.as_ref().map(number),
            exclusive_minimum: newtype.exclusive_minimum.as_ref().map(number),
            exclusive_maximum: newtype.exclusive_maximum.as_ref().map(number),
            multiple_of: newtype.multiple_of.as_ref().map(number),
            min_length: newtype.min_length,
            max_length: newtype.max_length,
            pattern: newtype.pattern.clone(),
            validation: self.validation(newtype.validation.as_ref()),
        };
        let ty: NodeId = self.lower_type(newtype.ty, env, 0);
        let body: DefBody = DefBody::Newtype {
            spec,
            ty,
            transparent: newtype.transparent,
        };
        (body, id)
    }

    /// The `#[json_schema(...)]` attribute that gives the field at `at` its `schema_with`, or
    /// `at` when no field of the file's items holds it.
    fn schema_with_attribute(&self, at: Span) -> Span {
        let file: &'f SourceFile = self.file;
        let attributes: &[(Range<usize>, Span)] = self.schema_withs.get_or_init(|| {
            let fields = file.items.iter().flat_map(|item| match &item.input.data {
                syn::Data::Struct(data) => data.fields.iter().collect::<Vec<&syn::Field>>(),
                syn::Data::Enum(data) => data
                    .variants
                    .iter()
                    .flat_map(|variant: &syn::Variant| variant.fields.iter())
                    .collect(),
                syn::Data::Union(_) => Vec::new(),
            });
            let mut found: Vec<(Range<usize>, Span)> = fields
                .filter_map(|field: &syn::Field| {
                    let attribute: &syn::Attribute =
                        field.attrs.iter().find(|attribute: &&syn::Attribute| {
                            attribute.path().is_ident("json_schema")
                                && token_text(&attribute.meta).contains("schema_with")
                        })?;
                    Some((field.span().byte_range(), attribute.span()))
                })
                .collect();
            found.sort_by_key(|(field, _)| field.start);
            found
        });
        let at_bytes: Range<usize> = at.byte_range();
        let after: usize = attributes.partition_point(|(field, _)| field.start <= at_bytes.start);
        match after.checked_sub(1).map(|index: usize| &attributes[index]) {
            Some((field, attribute)) if at_bytes.end <= field.end => *attribute,
            _ => at,
        }
    }

    /// A type parsed from an attribute's string (`from = "..."`), whose diagnostics go to `at`
    /// (the parsed tokens' spans are not the file's).
    fn lower_parsed(&mut self, ty: &Type, at: Span, env: &Env) -> NodeId {
        let outer: Option<Span> = self.at.replace(at);
        let node: NodeId = self.lower_type(ty, env, 0);
        self.at = outer;
        node
    }

    /// The node of a model's type, written or parsed (whose diagnostics go to `at`).
    fn lower_ref(&mut self, ty: &TypeRef<'_>, at: Span, env: &Env) -> NodeId {
        match ty {
            TypeRef::Written(ty) => self.lower_type(ty, env, 0),
            TypeRef::Parsed(ty) => self.lower_parsed(ty, at, env),
        }
    }

    /// A container's annotations.
    fn container(&mut self, container: &Container<'_>) -> LContainer {
        if let Some(transform) = &container.transform {
            self.transform_error(transform);
        }
        let extras: Option<ExtraKeywords> = self.extras(&container.extras);
        LContainer {
            title: container.title.clone(),
            description: match &container.description {
                Description::Attribute(lit) => vec![lit.value()],
                Description::Docs(exprs) => exprs
                    .iter()
                    .map(|expr: &&Expr| self.doc_text(expr))
                    .collect(),
            },
            comment: container.comment.clone(),
            id: container.id.clone(),
            flattened_extras: extras.as_ref().and_then(|extras: &ExtraKeywords| {
                (!extras.extend.is_empty()).then(|| ExtraKeywords {
                    extend: extras.extend.clone(),
                    ..ExtraKeywords::default()
                })
            }),
            extras,
            written_as_other: container.written_as_other,
        }
    }

    /// The keywords `example` and `extend` add, with a container's `deprecated`, if any.
    fn extras(&mut self, extras: &ModelExtras) -> Option<ExtraKeywords> {
        (!extras.is_empty()).then(|| ExtraKeywords {
            deprecated: extras.deprecated,
            examples: extras
                .examples
                .iter()
                .map(|tokens: &TokenStream| self.json(tokens, "example"))
                .collect(),
            extend: extras
                .extend
                .iter()
                .map(|(key, tokens)| (key.value(), self.json(tokens, "extend")))
                .collect(),
        })
    }

    /// The variants' discriminants: a literal, a literal `const` of the file, or one more than the
    /// variant before. Any other expression is reported, with the variants that follow from it.
    fn discriminants(&mut self, variants: &[&Variant], env: &Env) -> Vec<i128> {
        let mut found: Vec<i128> = Vec::new();
        let mut next: Option<i128> = Some(0);
        for variant in variants {
            let written: Option<&Expr> = variant.discriminant.as_ref().map(|(_, expr)| expr);
            let known: Option<i128> = written.map_or(next, |expr: &Expr| {
                discriminant_value(expr, |name: &Ident| {
                    let item: &ConstItem = self.names.const_item(env.scope, &unraw(name))?;
                    i128::try_from(item.value?).ok()
                })
            });
            next = known.and_then(|known: i128| known.checked_add(1));
            if let Some(known) = known {
                found.push(known);
                continue;
            }
            self.report(
                DiagnosticKind::Macro,
                written.map_or_else(|| variant.ident.span(), Spanned::span),
                format!(
                    "the discriminant of `{}` follows from a Rust expression, which only compiled \
                     code can evaluate",
                    variant.ident
                ),
                Some("write the discriminant as a literal, or a `const` of this file set to one that is not negative"),
            );
        }
        found
    }

    /// A struct's or struct variant's fields.
    fn object(&mut self, object: &ObjectModel<'_>, env: &Env, at: Span) -> LObject {
        LObject {
            name: object.label.clone(),
            tag: object
                .tag
                .as_ref()
                .map(|tag: &StructTag| (intern::str(&tag.key.value()), tag.name.value())),
            fields: object
                .fields
                .iter()
                .map(|field: &FieldModel<'_>| self.field(field, env))
                .collect(),
            flattens: object
                .flattens
                .iter()
                .map(|flatten: &FlattenModel<'_>| {
                    let ty: NodeId = self.lower_ref(&flatten.ty, at, env);
                    let ty: NodeId = if flatten.omitted {
                        self.option_of(ty)
                    } else {
                        ty
                    };
                    (flatten.field.clone(), ty)
                })
                .collect(),
            denies: object.denies,
            written: object
                .written
                .iter()
                .map(|written: &ModelWrittenOnly| match written {
                    ModelWrittenOnly::Key(key) => (intern::str(&key.value()), WrittenOnly::Key),
                    ModelWrittenOnly::Unknown => ("", WrittenOnly::Unknown),
                })
                .collect(),
        }
    }

    /// The `validator` and `garde` rules of a field, if the schemas follow them.
    fn validation(&self, validation: Option<&Validation>) -> Option<LValidation> {
        let validation: &Validation = validation.filter(|_: &&Validation| self.reads_validation)?;
        let levels = validation.levels.iter().map(|level: &ModelConstraints| {
            let patterns: Vec<&'static str> = level
                .patterns
                .iter()
                .map(|pattern: &String| intern::str(pattern))
                .collect();
            Constraints {
                minimum: level.minimum.as_ref().map(number),
                maximum: level.maximum.as_ref().map(number),
                exclusive_minimum: level.exclusive_minimum.as_ref().map(number),
                exclusive_maximum: level.exclusive_maximum.as_ref().map(number),
                min_length: level.min_length,
                max_length: level.max_length,
                min_items: level.min_items,
                max_items: level.max_items,
                min_properties: level.min_properties,
                max_properties: level.max_properties,
                patterns: intern::slice(&patterns),
                excluded: level
                    .excluded
                    .as_ref()
                    .map(|pattern: &String| intern::str(pattern)),
                formats: level.formats,
            }
        });
        Some(LValidation {
            required: validation.required,
            levels: levels.collect(),
        })
    }

    /// A named field.
    fn field(&mut self, field: &FieldModel<'_>, env: &Env) -> LField {
        let at: Span = field.key.span();
        if let Some(transform) = &field.transform {
            self.transform_error(transform);
        }
        let ty: NodeId = match &field.schema {
            SchemaOf::Type(ty) => self.lower_ref(ty, at, env),
            SchemaOf::Function(path) => self.report(
                DiagnosticKind::SchemaFunction,
                self.schema_with_attribute(at),
                format!(
                    "`schema_with = \"{}\"` calls a Rust function, which only compiled code can \
                     run",
                    path_text(&path.path)
                ),
                Some(
                    "remove `schema_with` to see the schema of the field's own type, or describe \
                     the field with `#[json_schema(...)]` attributes",
                ),
            ),
        };
        let required: LRequired = match &field.required {
            Required::Const(required) => LRequired::Const(*required),
            Required::UnlessReadsAbsent(ty) => {
                LRequired::UnlessReadsAbsent(self.lower_type(ty, env, 0))
            }
        };
        LField {
            key: intern::str(&field.key.value()),
            aliases: field
                .aliases
                .iter()
                .map(|alias: &syn::LitStr| intern::str(&alias.value()))
                .collect(),
            ty,
            required,
            positional: Positional {
                stripped_option: field.positional.stripped_option,
                serde_default: field.positional.serde_default,
            },
            doc: field
                .doc
                .iter()
                .map(|doc: &Doc<'_>| match doc {
                    Doc::Lit(lit) => lit.value(),
                    Doc::Expr(expr) => self.doc_text(expr),
                })
                .collect(),
            minimum: field.minimum.as_ref().map(number),
            maximum: field.maximum.as_ref().map(number),
            exclusive_minimum: field.exclusive_minimum.as_ref().map(number),
            exclusive_maximum: field.exclusive_maximum.as_ref().map(number),
            multiple_of: field.multiple_of.as_ref().map(number),
            min_items: field.min_items,
            max_items: field.max_items,
            unique_items: field.unique_items,
            min_length: field.min_length,
            max_length: field.max_length,
            pattern: field.pattern.as_ref().map(syn::LitStr::value),
            deprecated: field.deprecated,
            default: field
                .default
                .as_ref()
                .map(|default: &DefaultValue| match default {
                    DefaultValue::String(lit) => LDefault::String(lit.value()),
                    DefaultValue::Bool(lit) => LDefault::Bool(lit.value),
                    DefaultValue::Number(literal) => LDefault::Number(number(literal)),
                }),
            extras: self.extras(&field.extras),
            omitted: match field.omitted {
                ModelOmitted::Never => Omitted::Never,
                ModelOmitted::Sometimes => Omitted::Sometimes,
                ModelOmitted::WhenNone => Omitted::WhenNone,
            },
            explicit_option: field.explicit_option,
            validation: self.validation(field.validation.as_ref()),
        }
    }

    /// An enum's variants.
    fn enumeration(&mut self, spec: &EnumModel<'_>, env: &Env, at: Span) -> LEnum {
        LEnum {
            tagging: match &spec.tagging {
                ModelTagging::External => Tagging::External,
                ModelTagging::Internal { tag } => Tagging::Internal {
                    tag: intern::str(tag),
                },
                ModelTagging::Adjacent { tag, content } => Tagging::Adjacent {
                    tag: intern::str(tag),
                    content: intern::str(content),
                },
                ModelTagging::Untagged {
                    one_of,
                    flatten_single_entry,
                } => Tagging::Untagged {
                    one_of: *one_of,
                    flatten_single_entry: *flatten_single_entry,
                },
            },
            variants: spec
                .variants
                .iter()
                .map(|variant: &VariantModel<'_>| self.variant(variant, env, at))
                .collect(),
            denies: spec.denies,
        }
    }

    /// A variant.
    fn variant(&mut self, variant: &VariantModel<'_>, env: &Env, at: Span) -> LVariant {
        let name_span: Span = variant.name.span();
        let _ = at;
        let shape: LShape = match &variant.shape {
            VariantShape::Unit => LShape::Unit,
            VariantShape::SkippedNewtype { reads_absent } => LShape::SkippedNewtype {
                reads_absent: self.reads_absent(reads_absent, env),
            },
            VariantShape::Newtype { ty, reads_absent } => LShape::Newtype {
                ty: self.lower_ref(ty, name_span, env),
                reads_absent: self.reads_absent(reads_absent, env),
            },
            VariantShape::Tuple {
                items,
                required,
                omitted,
            } => LShape::Tuple {
                items: items
                    .iter()
                    .map(|item: &TypeRef<'_>| self.lower_ref(item, name_span, env))
                    .collect(),
                required: *required,
                omitted: omitted.clone(),
            },
            VariantShape::Struct(object) => LShape::Struct(self.object(object, env, name_span)),
        };
        LVariant {
            name: intern::str(&variant.name.value()),
            aliases: variant
                .aliases
                .iter()
                .map(|alias: &syn::LitStr| intern::str(&alias.value()))
                .collect(),
            doc: variant
                .doc
                .iter()
                .map(|expr: &&Expr| self.doc_text(expr))
                .collect(),
            shape,
            untagged: variant.untagged,
            other: variant.other,
        }
    }

    /// A newtype variant's `reads_absent`.
    fn reads_absent(&mut self, reads_absent: &ReadsAbsent<'_>, env: &Env) -> LReadsAbsent {
        match reads_absent {
            ReadsAbsent::Const(value) => LReadsAbsent::Const(*value),
            ReadsAbsent::OfType(ty) => LReadsAbsent::Of(self.lower_type(ty, env, 0)),
        }
    }

    /// The keys an enum takes from its parent's map.
    fn enum_keys(&mut self, keys: &EnumKeys<'_>, env: &Env, at: Span) -> LKeys {
        match keys {
            EnumKeys::Taken(taken) => LKeys::Taken(taken_keys(taken)),
            EnumKeys::Buffered { variants, closures } => LKeys::Buffered {
                variants: variants
                    .iter()
                    .map(|variant| {
                        let reads: LReads = match &variant.reads {
                            VariantReads::Struct(object) => {
                                LReads::Struct(self.object(object, env, at))
                            }
                            VariantReads::Newtype(ty) => {
                                LReads::Newtype(self.lower_ref(ty, at, env))
                            }
                        };
                        (
                            variant.variant.clone(),
                            variant.tag.as_deref().map(intern::str),
                            reads,
                        )
                    })
                    .collect(),
                closures: closures
                    .iter()
                    .map(|closure: &VariantClosure<'_>| match closure {
                        VariantClosure::Fixed(denies) => LClosure::Fixed(*denies),
                        VariantClosure::Newtype(ty) => {
                            LClosure::Newtype(self.lower_ref(ty, at, env))
                        }
                    })
                    .collect(),
            },
        }
    }

    // ------------------------------------------------------------------ docs and values

    /// The text of a doc attribute's value: a string, or `concat!` of literals.
    fn doc_text(&mut self, expr: &Expr) -> String {
        match expr {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(lit), ..
            }) => return lit.value(),
            Expr::Group(group) => return self.doc_text(&group.expr),
            Expr::Macro(mac) if mac.mac.path.is_ident("concat") => {
                if let Ok(parts) = mac.mac.parse_body_with(
                    syn::punctuated::Punctuated::<Lit, syn::Token![,]>::parse_terminated,
                ) {
                    let text: Option<String> = parts.iter().map(literal_text).collect();
                    if let Some(text) = text {
                        return text;
                    }
                }
            }
            _ => {}
        }
        let name: String = match expr {
            Expr::Macro(mac) => format!("`{}!`", path_text(&mac.mac.path)),
            _ => "this expression".to_owned(),
        };
        self.report(
            DiagnosticKind::Macro,
            expr.span(),
            format!(
                "{name} in a doc attribute is not expanded here: only string literals and \
                 `concat!` of literals are read"
            ),
            Some("write the doc text itself"),
        );
        String::new()
    }

    /// A unit variant's value.
    fn value(&mut self, value: &EnumValue) -> LValue {
        match value {
            EnumValue::Name(lit) => LValue::Name(lit.value()),
            EnumValue::Json(tokens) => LValue::Json(self.json(tokens, "value")),
        }
    }

    /// The JSON literal `tokens` of the attribute `key`; `null`, reported, for anything else.
    fn json(&mut self, tokens: &TokenStream, key: &str) -> Value {
        let trees: Vec<TokenTree> = tokens.clone().into_iter().collect();
        let mut at: usize = 0;
        match json_value(&trees, &mut at, 0) {
            Ok(value) if at == trees.len() => return value,
            Ok(_) => self.value_error(trees[at].span(), key),
            Err(span) => self.value_error(span.unwrap_or_else(|| tokens.span()), key),
        }
        Value::Null
    }

    /// Reports a `#[json_schema(transform = expr)]`, whose Rust code rewrites the schema.
    fn transform_error(&mut self, transform: &Expr) {
        self.report(
            DiagnosticKind::Transform,
            transform.span(),
            format!(
                "`transform = {}` runs Rust code on the schema, which only compiled code can run",
                token_text(transform)
            ),
            Some("remove `transform` to see the schema without it"),
        );
    }

    /// Reports a value of the attribute `key` that is not a JSON literal.
    fn value_error(&mut self, span: Span, key: &str) {
        self.report(
            DiagnosticKind::Macro,
            span,
            format!("this `{key}` holds a Rust expression, which only compiled code can evaluate"),
            Some("write the value as a JSON literal (`\"text\"`, `1`, `true`, `null`, `[..]`, `{..}`)"),
        );
    }
}

/// The names of a path's segments, without `r#`.
fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment: &syn::PathSegment| unraw(&segment.ident))
        .collect()
}

/// The type and const arguments of a path segment (lifetimes left out).
fn type_arguments(arguments: &PathArguments) -> Vec<&GenericArgument> {
    match arguments {
        PathArguments::AngleBracketed(arguments) => arguments
            .args
            .iter()
            .filter(|arg: &&GenericArgument| !matches!(arg, GenericArgument::Lifetime(_)))
            .collect(),
        PathArguments::None | PathArguments::Parenthesized(_) => Vec::new(),
    }
}

/// The lifetime arguments of a path segment.
fn lifetime_arguments(arguments: &PathArguments) -> Vec<&syn::Lifetime> {
    match arguments {
        PathArguments::AngleBracketed(arguments) => arguments
            .args
            .iter()
            .filter_map(|arg: &GenericArgument| match arg {
                GenericArgument::Lifetime(lifetime) => Some(lifetime),
                _ => None,
            })
            .collect(),
        PathArguments::None | PathArguments::Parenthesized(_) => Vec::new(),
    }
}

/// The name of `lifetime` in [`Env::params`].
fn lifetime_name(lifetime: &syn::Lifetime) -> String {
    format!("'{}", unraw(&lifetime.ident))
}

/// A path as written, without spaces (`a::b`).
fn path_text(path: &syn::Path) -> String {
    token_text(path)
}

/// Tokens as written, with the spaces `to_string` puts between them taken out where Rust
/// prints none (`Vec<u8>`, `a::b`).
pub(super) fn token_text<T: ToTokens>(tokens: &T) -> String {
    let text: String = tokens.to_token_stream().to_string();
    let mut out: String = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    for (index, &c) in chars.iter().enumerate() {
        if c == ' ' {
            let before: char = out.chars().last().unwrap_or(' ');
            let after: char = chars.get(index + 1).copied().unwrap_or(' ');
            if matches!(before, '<' | ':' | '&' | '(' | '[')
                || matches!(after, '<' | '>' | ':' | ',' | ')' | ']' | ';')
            {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// [`token_text`] with every identifier without `r#`, as `type_name` prints it.
fn unraw_text<T: ToTokens>(tokens: &T) -> String {
    /// The parser's nesting guard bounds the recursion.
    fn unraw_all(tokens: TokenStream) -> TokenStream {
        tokens
            .into_iter()
            .map(|token: TokenTree| match token {
                TokenTree::Ident(ident) => TokenTree::Ident(ident.unraw()),
                TokenTree::Group(group) => {
                    TokenTree::Group(Group::new(group.delimiter(), unraw_all(group.stream())))
                }
                other => other,
            })
            .collect()
    }
    token_text(&unraw_all(tokens.to_token_stream()))
}

/// Whether `tokens` hold the identifier `name`. The parser's nesting guard bounds the recursion.
fn mentions(tokens: TokenStream, name: &str) -> bool {
    tokens.into_iter().any(|token: TokenTree| match token {
        TokenTree::Ident(ident) => unraw(&ident) == name,
        TokenTree::Group(group) => mentions(group.stream(), name),
        _ => false,
    })
}

/// Whether `tokens` hold a macro call, which may expand to any name. The parser's nesting guard
/// bounds the recursion.
fn holds_macro(tokens: TokenStream) -> bool {
    let mut after_bang: bool = false;
    tokens.into_iter().any(|token: TokenTree| {
        let called: bool = after_bang;
        after_bang = matches!(&token, TokenTree::Punct(punct) if punct.as_char() == '!');
        matches!(token, TokenTree::Group(group) if called || holds_macro(group.stream()))
    })
}

/// A literal's text as `concat!` writes it.
fn literal_text(lit: &Lit) -> Option<String> {
    Some(match lit {
        Lit::Str(lit) => lit.value(),
        Lit::Char(lit) => lit.value().to_string(),
        Lit::Int(lit) => lit.base10_digits().to_owned(),
        Lit::Float(lit) => lit.base10_digits().to_owned(),
        Lit::Bool(lit) => lit.value.to_string(),
        _ => return None,
    })
}

/// A model number as the library's.
const fn number(literal: &NumericLiteral) -> NumberLiteral {
    match *literal {
        NumericLiteral::Unsigned(value) => NumberLiteral::Unsigned(value),
        NumericLiteral::Signed(value) => NumberLiteral::Signed(value),
        NumericLiteral::Float(value) => NumberLiteral::Float(value),
    }
}

/// The fixed keys a type takes from its parent's map, as the derive's literal.
fn taken_keys(taken: &TakenKeys) -> FlattenedKeys {
    let keys: Vec<&'static str> = taken
        .keys
        .iter()
        .map(|key: &syn::LitStr| intern::str(&key.value()))
        .collect();
    let groups: Vec<&'static [&'static str]> = taken
        .alias_groups
        .iter()
        .map(|group: &Vec<syn::LitStr>| {
            let names: Vec<&'static str> = group
                .iter()
                .map(|name: &syn::LitStr| intern::str(&name.value()))
                .collect();
            intern::slice(&names)
        })
        .collect();
    FlattenedKeys {
        keys: intern::slice(&keys),
        alias_groups: intern::groups(&groups),
        first_only: taken.first_only,
        content: taken.adjacent.as_ref().map(|adjacent| {
            let tags: Vec<&'static str> = adjacent
                .tags
                .iter()
                .map(|tag: &syn::LitStr| intern::str(&tag.value()))
                .collect();
            AdjacentContent {
                key: intern::str(&adjacent.content),
                tag: intern::str(&adjacent.tag),
                tags: intern::slice(&tags),
                any_tag: adjacent.any_tag,
            }
        }),
        denies: taken.denies,
        reads_unnamed: false,
        ..FlattenedKeys::NONE
    }
}

/// The JSON value `serde_json::json!` makes of the tokens at `at` (a literal, `null`, `true`,
/// `false`, a negative number, an array or an object with string keys); `Err` at the first
/// token that is a Rust expression instead (`None`: the whole value).
fn json_value(trees: &[TokenTree], at: &mut usize, depth: usize) -> Result<Value, Option<Span>> {
    let Some(tree) = trees.get(*at) else {
        return Err(None);
    };
    if depth > VALUE_LIMIT {
        return Err(Some(tree.span()));
    }
    *at += 1;
    match tree {
        TokenTree::Ident(ident) if ident == "null" => Ok(Value::Null),
        TokenTree::Ident(ident) if ident == "true" => Ok(Value::Bool(true)),
        TokenTree::Ident(ident) if ident == "false" => Ok(Value::Bool(false)),
        TokenTree::Punct(punct) if punct.as_char() == '-' => match trees.get(*at) {
            Some(TokenTree::Literal(literal)) => {
                *at += 1;
                literal_number(&Lit::new(literal.clone()), true).ok_or(Some(literal.span()))
            }
            _ => Err(Some(punct.span())),
        },
        TokenTree::Literal(literal) => {
            let lit: Lit = Lit::new(literal.clone());
            match &lit {
                Lit::Str(lit) => Ok(Value::String(lit.value())),
                Lit::Char(lit) => Ok(Value::String(lit.value().to_string())),
                Lit::Bool(lit) => Ok(Value::Bool(lit.value)),
                _ => literal_number(&lit, false).ok_or(Some(literal.span())),
            }
        }
        TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket => {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            let mut items: Vec<Value> = Vec::new();
            let mut position: usize = 0;
            while position < inner.len() {
                items.push(json_value(&inner, &mut position, depth + 1)?);
                expect_comma(&inner, &mut position)?;
            }
            Ok(Value::Array(items))
        }
        TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            let mut object: Map<String, Value> = Map::new();
            let mut position: usize = 0;
            while position < inner.len() {
                let key: String = match &inner[position] {
                    TokenTree::Literal(literal) => match Lit::new(literal.clone()) {
                        Lit::Str(lit) => lit.value(),
                        _ => return Err(Some(literal.span())),
                    },
                    other => return Err(Some(other.span())),
                };
                position += 1;
                match inner.get(position) {
                    Some(TokenTree::Punct(punct)) if punct.as_char() == ':' => position += 1,
                    Some(other) => return Err(Some(other.span())),
                    None => return Err(Some(group.span())),
                }
                let value: Value = json_value(&inner, &mut position, depth + 1)?;
                object.insert(key, value);
                expect_comma(&inner, &mut position)?;
            }
            Ok(Value::Object(object))
        }
        other => Err(Some(other.span())),
    }
}

/// Steps over the `,` after an element, if the group goes on.
fn expect_comma(trees: &[TokenTree], at: &mut usize) -> Result<(), Option<Span>> {
    match trees.get(*at) {
        None => Ok(()),
        Some(TokenTree::Punct(punct)) if punct.as_char() == ',' => {
            *at += 1;
            Ok(())
        }
        Some(other) => Err(Some(other.span())),
    }
}

/// The JSON number of an integer or float literal (negated when `negative`), as `json!` makes
/// it from the literal's Rust type (an `f32` widened to `f64`).
fn literal_number(lit: &Lit, negative: bool) -> Option<Value> {
    let sign: &str = if negative { "-" } else { "" };
    match lit {
        Lit::Int(int) => {
            let digits: String = format!("{sign}{}", int.base10_digits());
            if matches!(int.suffix(), "f32" | "f64") {
                return float_value(&digits, int.suffix());
            }
            if let Ok(value) = digits.parse::<i64>() {
                return Some(Value::Number(Number::from(value)));
            }
            digits
                .parse::<u64>()
                .ok()
                .map(|value| Value::Number(Number::from(value)))
        }
        Lit::Float(float) => {
            float_value(&format!("{sign}{}", float.base10_digits()), float.suffix())
        }
        _ => None,
    }
}

/// A float literal's JSON number, as `serde_json` writes one of its type (`arbitrary-precision`
/// keeps the digits of an `f32`).
fn float_value(digits: &str, suffix: &str) -> Option<Value> {
    if suffix == "f32" {
        let value: f32 = digits.parse().ok()?;
        return value.is_finite().then(|| Value::from(value));
    }
    Number::from_f64(digits.parse().ok()?).map(Value::Number)
}
