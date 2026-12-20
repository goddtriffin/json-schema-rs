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
    LObject, LReads, LReadsAbsent, LRequired, LShape, LValue, LVariant, Node, NodeId,
};
use super::intern;
use super::table::{self, Entry, Generic};
use crate::reverse_code_gen::derive_support::{
    self, AdjacentContent, FlattenedKeys, LeafVTable, NumberLiteral, Positional, Tagging,
};
use json_schema_rs_reverse_core::model::{
    Body, Container, DefaultValue, Description, Doc, EnumKeys, EnumModel, EnumValue, FieldModel,
    NewtypeModel, NumericLiteral, ObjectModel, ReadsAbsent, Required, SchemaOf,
    Tagging as ModelTagging, TakenKeys, TypeModel, TypeRef, VariantClosure, VariantModel,
    VariantReads, VariantShape,
};
use json_schema_rs_reverse_core::reader::read_model;
use json_schema_rs_reverse_core::source::{
    DiagnosticKind, ImplTrait, ScopeId, ScopeKind, SourceDiagnostic, SourceFile, UseEntry,
    UseTarget,
};
use proc_macro2::{Delimiter, Span, TokenTree};
use quote::ToTokens;
use serde_json::{Map, Number, Value};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet, VecDeque};
use syn::spanned::Spanned;
use syn::{Expr, GenericArgument, GenericParam, Lit, PathArguments, Type, TypePath};

/// How many derived types deep instantiation may go, as rustc's default `recursion_limit`.
const INSTANTIATION_LIMIT: usize = 128;
/// How deep one written type may nest (aliases expanded).
const NESTING_LIMIT: usize = 128;
/// How many `use`s and globs one name may pass through.
const USE_LIMIT: usize = 32;
/// How deep a `value = ...` JSON literal may nest.
const VALUE_LIMIT: usize = 64;
/// The longest tuple with a `ToJsonSchema` impl.
const TUPLE_LIMIT: usize = 16;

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
}

/// What a path names.
#[derive(Debug, Clone)]
enum Resolved {
    /// An item of the file (`SourceFile::items`).
    Item(usize),
    /// A type alias of the file.
    Alias(usize),
    /// A module.
    Module(ScopeId),
    /// A path into a crate: the crate, then the segments.
    Extern(Vec<String>),
    /// A primitive type.
    Primitive(String),
    /// An item of an item or a type (`Type::Assoc`).
    Associated,
    /// Nothing: `other_file` is a module whose items are in another file.
    Missing { other_file: Option<String> },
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

/// Lowers the file's types into a [`Graph`].
pub(super) struct Lowerer<'f, 'm> {
    file: &'f SourceFile,
    module_path: &'f str,
    models: &'m Models<'f>,
    /// The `cfg_attr`s a build with no cfg set leaves out.
    dropped: &'m Dropped,
    /// The types that can be the root, for the help of a root that is none of them.
    roots: &'m [RootCandidate],
    graph: Graph,
    cache: HashMap<String, NodeId>,
    queue: VecDeque<Pending>,
    /// Diagnostics a node keeps until it is used: a generic argument may be a type with no
    /// schema (a hasher, a `PhantomData` marker), which is wrong only where a schema is read.
    deferred: HashMap<NodeId, Vec<SourceDiagnostic>>,
    diagnostics: Vec<SourceDiagnostic>,
    /// What the schema leaves out because of `cfg`.
    warnings: Vec<SourceDiagnostic>,
    /// The instantiation depth of the body being lowered.
    depth: usize,
    /// The span every diagnostic takes, for a type parsed from an attribute's string.
    at: Option<Span>,
    /// Whether the spans are not the file's (the root option): diagnostics go to 1:1.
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
    /// A lowerer of `file`, whose root is the module `module_path`.
    pub(super) fn new(
        file: &'f SourceFile,
        module_path: &'f str,
        models: &'m Models<'f>,
        dropped: &'m Dropped,
        roots: &'m [RootCandidate],
    ) -> Self {
        Self {
            file,
            module_path,
            models,
            dropped,
            roots,
            graph: Graph::default(),
            cache: HashMap::new(),
            queue: VecDeque::new(),
            deferred: HashMap::new(),
            diagnostics: Vec::new(),
            warnings: Vec::new(),
            depth: 0,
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
    pub(super) fn lower_option(&mut self, ty: &Type) -> NodeId {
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
        if let Some(&id) = self.cache.get(&type_name) {
            return id;
        }
        let id: NodeId = self.graph.nodes.len();
        self.graph.nodes.push(Node {
            type_name: type_name.clone(),
            reads_absent: false,
            kind,
        });
        self.cache.insert(type_name, id);
        id
    }

    /// The node of a compiled type.
    fn leaf(&mut self, table: LeafVTable) -> NodeId {
        self.node((table.type_name)().to_owned(), Kind::Leaf(table))
    }

    /// The node that stands in for a type that failed (the run reports diagnostics, so its
    /// schema is never built).
    fn placeholder(&mut self) -> NodeId {
        self.leaf(LeafVTable::of::<()>())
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
        match ty {
            Type::Paren(inner) => self.lower_type(&inner.elem, env, depth + 1),
            Type::Group(inner) => self.lower_type(&inner.elem, env, depth + 1),
            Type::Reference(reference) => {
                let inner: NodeId = self.lower_type(&reference.elem, env, depth + 1);
                let prefix: &str = if reference.mutability.is_some() {
                    "&mut "
                } else {
                    "&"
                };
                let name: String = format!("{prefix}{}", self.name_of(inner));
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
            Type::Tuple(tuple) if tuple.elems.len() > TUPLE_LIMIT => self.report(
                DiagnosticKind::UnknownType,
                ty.span(),
                format!(
                    "a tuple of {} elements has no `ToJsonSchema`: the library implements it up \
                     to {TUPLE_LIMIT}",
                    tuple.elems.len()
                ),
                Some("split it, or use a struct"),
            ),
            Type::Tuple(tuple) => {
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
        let segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment: &syn::PathSegment| segment.ident.to_string())
            .collect();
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
        if let Some(item) = self.item_by_type_name(&segments) {
            return self.instantiate(item, arguments, env, span, depth);
        }
        let names: Vec<&str> = segments.iter().map(String::as_str).collect();
        match self.resolve(&names, path.leading_colon.is_some(), env.scope, 0) {
            Resolved::Item(item) => self.instantiate(item, arguments, env, span, depth),
            Resolved::Alias(alias) => self.expand_alias(alias, arguments, env, span, depth),
            Resolved::Extern(path) => self.lower_extern(&path, arguments, env, span, depth),
            Resolved::Primitive(name) => match table::primitive(&name) {
                Some(Entry::Type(_, Kind::Leaf(table))) => self.leaf(table),
                _ => self.unknown(span, &segments),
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
            Resolved::Missing {
                other_file: Some(module),
            } => self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "cannot find `{}`: the module `{module}` is in another file, and only this \
                     file is read",
                    segments.join("::")
                ),
                Some("paste the module's types into this file"),
            ),
            Resolved::Missing { other_file: None } => self.unknown(span, &segments),
        }
    }

    /// The node `id` where a schema is read, reporting what it kept (see `deferred`).
    fn use_node(&mut self, id: NodeId) -> NodeId {
        if let Some(diagnostics) = self.deferred.get(&id) {
            self.diagnostics.extend(diagnostics.iter().cloned());
        }
        id
    }

    /// Reports an unknown type.
    fn unknown(&mut self, span: Span, segments: &[String]) -> NodeId {
        self.report(
            DiagnosticKind::UnknownType,
            span,
            format!(
                "cannot find `{}`: only this file's types and the types json-schema-rs maps are \
                 known here",
                segments.join("::")
            ),
            Some(UNKNOWN_HELP),
        )
    }

    // ------------------------------------------------------------------------- resolution

    /// What the path `segments` names from `scope`.
    fn resolve(
        &self,
        segments: &[&str],
        leading_colon: bool,
        scope: ScopeId,
        depth: usize,
    ) -> Resolved {
        let Some((first, rest)) = segments.split_first() else {
            return Resolved::Missing { other_file: None };
        };
        if depth > USE_LIMIT {
            return Resolved::Missing { other_file: None };
        }
        let mut at: Resolved = if leading_colon {
            Resolved::Extern(vec![(*first).to_owned()])
        } else {
            match *first {
                "crate" => Resolved::Module(ScopeId::ROOT),
                "self" => Resolved::Module(self.module_of(scope)),
                "super" => match self.parent_module(self.module_of(scope)) {
                    Some(module) => Resolved::Module(module),
                    None => return Resolved::Missing { other_file: None },
                },
                name => self.lookup_lexical(scope, name, depth).unwrap_or_else(|| {
                    if is_crate(name) || !rest.is_empty() {
                        Resolved::Extern(vec![name.to_owned()])
                    } else if table::primitive(name).is_some() {
                        Resolved::Primitive(name.to_owned())
                    } else if table::std_type(&[], name).is_some() {
                        Resolved::Extern(vec!["std".to_owned(), name.to_owned()])
                    } else {
                        Resolved::Missing { other_file: None }
                    }
                }),
            }
        };
        for segment in rest {
            at = match at {
                Resolved::Module(module) => match *segment {
                    "self" => Resolved::Module(module),
                    "super" => match self.parent_module(module) {
                        Some(parent) => Resolved::Module(parent),
                        None => return Resolved::Missing { other_file: None },
                    },
                    name => match self.lookup_in(module, name, depth) {
                        Some(found) => found,
                        None => {
                            return Resolved::Missing {
                                other_file: self.other_file(module),
                            };
                        }
                    },
                },
                Resolved::Extern(mut path) => {
                    path.push((*segment).to_owned());
                    Resolved::Extern(path)
                }
                Resolved::Missing { .. } => return at,
                Resolved::Item(_)
                | Resolved::Alias(_)
                | Resolved::Primitive(_)
                | Resolved::Associated => Resolved::Associated,
            };
        }
        at
    }

    /// The module `module`'s name when its items are in another file.
    fn other_file(&self, module: ScopeId) -> Option<String> {
        let scope = self.file.scope(module);
        match scope.kind {
            ScopeKind::Module { inline: false } => scope.name.as_ref().map(ToString::to_string),
            _ => None,
        }
    }

    /// The module or root `scope` is in (itself for one).
    fn module_of(&self, scope: ScopeId) -> ScopeId {
        let mut at: ScopeId = scope;
        loop {
            let current = self.file.scope(at);
            match (current.kind, current.parent) {
                (ScopeKind::Function | ScopeKind::Block, Some(parent)) => at = parent,
                _ => return at,
            }
        }
    }

    /// The module around `module`.
    fn parent_module(&self, module: ScopeId) -> Option<ScopeId> {
        self.file
            .scope(module)
            .parent
            .map(|parent: ScopeId| self.module_of(parent))
    }

    /// `name` as seen from `scope`: its own names, then those of the function bodies and
    /// blocks around it, up to its module.
    fn lookup_lexical(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Resolved> {
        let mut at: ScopeId = scope;
        loop {
            if let Some(found) = self.lookup_in(at, name, depth) {
                return Some(found);
            }
            let current = self.file.scope(at);
            match (current.kind, current.parent) {
                (ScopeKind::Function | ScopeKind::Block, Some(parent)) => at = parent,
                _ => return None,
            }
        }
    }

    /// `name` among the names declared or imported in `scope` itself.
    fn lookup_in(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Resolved> {
        let file: &SourceFile = self.file;
        if let Some(item) = file
            .items
            .iter()
            .position(|item| item.scope == scope && item.input.ident == name)
        {
            return Some(Resolved::Item(item));
        }
        if let Some(alias) = file
            .aliases
            .iter()
            .position(|alias| alias.scope == scope && alias.item.ident == name)
        {
            return Some(Resolved::Alias(alias));
        }
        if let Some(module) = file.scopes.iter().position(|child| {
            child.parent == Some(scope)
                && !child.removed
                && matches!(child.kind, ScopeKind::Module { .. })
                && child.name.as_ref().is_some_and(|child| child == name)
        }) {
            return file.scope_id(module).map(Resolved::Module);
        }
        for entry in file.uses.iter().filter(|entry| entry.scope == scope) {
            if let UseTarget::Name {
                name: imported,
                rename,
            } = &entry.target
            {
                let bound = rename.as_ref().unwrap_or(imported);
                if bound == name && bound != "_" {
                    let mut segments: Vec<String> =
                        entry.prefix.iter().map(ToString::to_string).collect();
                    segments.push(imported.to_string());
                    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
                    return Some(self.resolve(
                        &segments,
                        entry.leading_colon,
                        entry.scope,
                        depth + 1,
                    ));
                }
            }
        }
        file.uses
            .iter()
            .filter(|entry: &&UseEntry| {
                entry.scope == scope && matches!(entry.target, UseTarget::Glob { .. })
            })
            .find_map(|entry: &UseEntry| self.lookup_glob(entry, name, depth))
    }

    /// `name` through the glob import `entry`.
    fn lookup_glob(&self, entry: &UseEntry, name: &str, depth: usize) -> Option<Resolved> {
        let prefix: Vec<String> = entry.prefix.iter().map(ToString::to_string).collect();
        let prefix: Vec<&str> = prefix.iter().map(String::as_str).collect();
        match self.resolve(&prefix, entry.leading_colon, entry.scope, depth + 1) {
            Resolved::Module(module) => self.lookup_in(module, name, depth + 1),
            Resolved::Extern(mut path) => {
                path.push(name.to_owned());
                extern_entry(&path)
                    .is_some()
                    .then_some(Resolved::Extern(path))
            }
            _ => None,
        }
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
        match extern_entry(path) {
            Some(Entry::Type(name, kind)) => self.node(name.into_owned(), kind),
            Some(Entry::Generic(generic)) => {
                self.lower_generic(generic, &path[path.len() - 1], arguments, env, span, depth)
            }
            None if is_crate(&path[0]) => self.report(
                DiagnosticKind::UnknownType,
                span,
                format!(
                    "`{}` is not one of the types json-schema-rs maps",
                    path.join("::")
                ),
                Some(UNKNOWN_HELP),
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
                Some(UNKNOWN_HELP),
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
                    .map_or_else(String::new, |hasher| self.hasher_suffix(hasher, env));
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
                let inner: String = self.arg_text(args[0], env);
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
                let zone: String = self.time_zone(args[0], env);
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
        if !is_key && !self.deferred.contains_key(&key) && self.name_of(key) != "()" {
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
            .map_or_else(String::new, |hasher| self.hasher_suffix(hasher, env));
        let name: String = format!(
            "{path}<{}, {}{hasher}>",
            self.name_of(key),
            self.name_of(value)
        );
        self.node(name, Kind::Map(key, value))
    }

    /// `, Hasher` for a hasher argument, empty for std's `RandomState` (the default, which
    /// `type_name` leaves out). Any hasher works: it never needs a schema.
    fn hasher_suffix(&self, hasher: &GenericArgument, env: &Env) -> String {
        if let GenericArgument::Type(Type::Path(path)) = hasher {
            let last: Option<&syn::PathSegment> = path.path.segments.last();
            if path.qself.is_none() && last.is_some_and(|last| last.ident == "RandomState") {
                return String::new();
            }
        }
        format!(", {}", self.arg_text(hasher, env))
    }

    /// The type name of a `chrono::DateTime` time zone (any `TimeZone` works).
    fn time_zone(&self, arg: &GenericArgument, env: &Env) -> String {
        if let GenericArgument::Type(Type::Path(path)) = arg {
            let segments: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|segment: &syn::PathSegment| segment.ident.to_string())
                .collect();
            let names: Vec<&str> = segments.iter().map(String::as_str).collect();
            if let Resolved::Extern(path) =
                self.resolve(&names, path.path.leading_colon.is_some(), env.scope, 0)
                && path[0] == "chrono"
                && let Some(zone) = table::chrono_time_zone(&path[path.len() - 1])
            {
                return zone.to_owned();
            }
        }
        self.arg_text(arg, env)
    }

    /// The type name of an argument that needs no schema (a hasher, a marker): a bound
    /// parameter's own name, else the argument as written.
    fn arg_text(&self, arg: &GenericArgument, env: &Env) -> String {
        if let GenericArgument::Type(Type::Path(path)) = arg
            && path.qself.is_none()
            && path.path.segments.len() == 1
            && let Some(Arg::Type(node)) = env.param(&path.path.segments[0].ident.to_string())
        {
            return self.name_of(node).to_owned();
        }
        token_text(arg)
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
                self.const_named(&ident.to_string(), env, ident.span())?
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
                    return self.const_named(&ident.to_string(), env, ident.span());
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
                Arg::Type(_) => {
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
        let mut at: ScopeId = env.scope;
        loop {
            if let Some(item) = self
                .file
                .consts
                .iter()
                .find(|item| item.scope == at && item.ident == name)
            {
                if item.value.is_none() {
                    self.report(
                        DiagnosticKind::ConstExpr,
                        span,
                        format!(
                            "`{name}` is not a literal `const`, and only compiled code can \
                             evaluate it"
                        ),
                        Some("write `const N: usize = 3;` with the number itself"),
                    );
                }
                return item.value;
            }
            let current = self.file.scope(at);
            match (current.kind, current.parent) {
                (ScopeKind::Function | ScopeKind::Block, Some(parent)) => at = parent,
                _ => break,
            }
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
        self.lower_type(&item.ty, &alias_env, depth + 1)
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
        let mut bound: Vec<(String, Arg)> = Vec::with_capacity(params.len());
        // Whether each argument is the parameter's default (`type_name` leaves trailing ones
        // out).
        let mut defaulted: Vec<bool> = Vec::with_capacity(params.len());
        for (index, param) in params.iter().enumerate() {
            let defaults_env: Env = Env {
                scope,
                self_node: None,
                params: bound.clone(),
            };
            let (name, arg, is_default): (String, Arg, bool) = match param {
                GenericParam::Type(param) => {
                    let default: Option<NodeId> =
                        param
                            .default
                            .as_ref()
                            .map(|(_, default): &(syn::Token![=], Type)| {
                                self.lower_soft(default, &defaults_env, depth)
                            });
                    let arg: NodeId = match (given.get(index), default) {
                        (Some(GenericArgument::Type(ty)), _) => self.lower_soft(ty, env, depth),
                        (Some(arg), _) => self.type_arg(arg, env, depth),
                        (None, Some(default)) => default,
                        (None, None) => {
                            self.missing_argument(ident, params.len(), given.len(), span);
                            return None;
                        }
                    };
                    (
                        param.ident.to_string(),
                        Arg::Type(arg),
                        default == Some(arg),
                    )
                }
                GenericParam::Const(param) => {
                    let default: Option<u128> = match &param.default {
                        Some((_, default)) => Some(self.eval_const(default, &defaults_env)?),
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
                        param.ident.to_string(),
                        Arg::Const(value),
                        default == Some(value),
                    )
                }
                GenericParam::Lifetime(_) => continue,
            };
            bound.push((name, arg));
            defaulted.push(is_default);
        }
        if generics.params.is_empty() {
            return Some((bound, None));
        }
        let shown: usize = defaulted
            .iter()
            .rposition(|is_default| !is_default)
            .map_or(0, |last| last + 1);
        let mut parts: Vec<String> = vec!["'_".to_owned(); lifetimes];
        parts.extend(bound[..shown].iter().map(|(_, arg)| match arg {
            Arg::Type(node) => self.name_of(*node).to_owned(),
            Arg::Const(value) => value.to_string(),
        }));
        let rendered: Option<String> =
            (!parts.is_empty()).then(|| format!("<{}>", parts.join(", ")));
        Some((bound, rendered))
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
        let mark: usize = self.diagnostics.len();
        let node: NodeId = self.lower_type(ty, env, depth + 1);
        if self.diagnostics.len() == mark {
            return node;
        }
        let kept: Vec<SourceDiagnostic> = self.diagnostics.split_off(mark);
        let id: NodeId = self.graph.nodes.len();
        self.graph.nodes.push(Node {
            type_name: token_text(ty),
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
        if !source.derives {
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
        let path: String = self.item_path(source.scope, ident);
        let type_name: String = format!("{path}{}", rendered.as_deref().unwrap_or(""));
        if let Some(&id) = self.cache.get(&type_name) {
            return id;
        }
        if self.depth >= INSTANTIATION_LIMIT {
            return self.report(
                DiagnosticKind::RecursionLimit,
                span,
                format!("reached the recursion limit while instantiating `{type_name}`"),
                Some(
                    "a type that holds itself with a bigger argument each time (`A<T>` holding \
                     `A<Vec<T>>`) never ends; rustc stops there too",
                ),
            );
        }
        let per_instantiation: bool = !params.is_empty();
        let schema_id: &'static str = if per_instantiation {
            intern::str(&type_name)
        } else {
            intern::str(&format!("{}::{ident}", self.module_only_path(source.scope)))
        };
        let def: usize = self.graph.defs.len();
        let node: NodeId = self.node(type_name.clone(), Kind::User(def));
        self.graph.defs.push(Def {
            schema_id,
            self_id: intern::str(&type_name),
            keys_id: intern::str(&format!("{}<{type_name}>", table::phantom_path())),
            name: if per_instantiation {
                derive_support::generic_name(&type_name)
            } else {
                ident.to_string()
            },
            resource_id: None,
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
            depth: self.depth + 1,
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
        let hand_written: bool = self.file.impls.iter().any(|head| {
            head.trait_ == ImplTrait::ToJsonSchema
                && matches!(
                    &*head.item.self_ty,
                    Type::Path(path) if path.path.segments.last().is_some_and(|last| last.ident == *ident)
                )
        });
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
            if inactive.describes {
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

    /// `module_path::scope::Name` as `type_name` prints an item of `scope`.
    fn item_path(&self, scope: ScopeId, ident: &syn::Ident) -> String {
        let mut path: String = self.module_path.to_owned();
        for name in self.file.scope_path(scope) {
            path.push_str("::");
            path.push_str(&name.to_string());
        }
        path.push_str("::");
        path.push_str(&ident.to_string());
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
        let mut path: String = self.module_path.to_owned();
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
            let model: Option<TypeModel<'f>> = match read_model(&file.items[item].input) {
                Ok(model) => Some(model),
                Err(errors) => {
                    for error in errors {
                        let message: String = error.to_string();
                        self.report(DiagnosticKind::Attribute, error.span(), message, None);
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
        let (body, resource_id): (DefBody, Option<String>) = match &model.body {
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
                    },
                    id,
                )
            }
            Body::Unit { container } => {
                let container: LContainer = self.container(container);
                let id: Option<String> = container.id.clone();
                (DefBody::Unit { container }, id)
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
        };
        let def: &mut Def = &mut self.graph.defs[pending.def];
        def.body = body;
        def.resource_id = resource_id;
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
        let within = |outer: Span| {
            let (outer, inner) = (outer.byte_range(), at.byte_range());
            outer.start <= inner.start && inner.end <= outer.end
        };
        let fields = self
            .file
            .items
            .iter()
            .flat_map(|item| match &item.input.data {
                syn::Data::Struct(data) => data.fields.iter().collect::<Vec<&syn::Field>>(),
                syn::Data::Enum(data) => data
                    .variants
                    .iter()
                    .flat_map(|variant: &syn::Variant| variant.fields.iter())
                    .collect(),
                syn::Data::Union(_) => Vec::new(),
            });
        fields
            .filter(|field: &&syn::Field| within(field.span()))
            .flat_map(|field: &syn::Field| field.attrs.iter())
            .find(|attribute: &&syn::Attribute| {
                attribute.path().is_ident("json_schema")
                    && token_text(&attribute.meta).contains("schema_with")
            })
            .map_or(at, |attribute: &syn::Attribute| attribute.span())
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
        }
    }

    /// A struct's or struct variant's fields.
    fn object(&mut self, object: &ObjectModel<'_>, env: &Env, at: Span) -> LObject {
        LObject {
            name: object.label.clone(),
            fields: object
                .fields
                .iter()
                .map(|field: &FieldModel<'_>| self.field(field, env))
                .collect(),
            flattens: object
                .flattens
                .iter()
                .map(|flatten| (flatten.field.clone(), self.lower_ref(&flatten.ty, at, env)))
                .collect(),
            denies: object.denies,
        }
    }

    /// A named field.
    fn field(&mut self, field: &FieldModel<'_>, env: &Env) -> LField {
        let at: Span = field.key.span();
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
            VariantShape::Tuple { items, required } => LShape::Tuple {
                items: items
                    .iter()
                    .map(|item: &TypeRef<'_>| self.lower_ref(item, name_span, env))
                    .collect(),
                required: *required,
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
            EnumValue::Json(tokens) => {
                let trees: Vec<TokenTree> = tokens.clone().into_iter().collect();
                let mut at: usize = 0;
                match json_value(&trees, &mut at, 0) {
                    Ok(value) if at == trees.len() => LValue::Json(value),
                    Ok(_) => {
                        self.value_error(trees[at].span());
                        LValue::Json(Value::Null)
                    }
                    Err(span) => {
                        self.value_error(span.unwrap_or_else(|| tokens.span()));
                        LValue::Json(Value::Null)
                    }
                }
            }
        }
    }

    /// Reports a `value = ...` that is not a JSON literal.
    fn value_error(&mut self, span: Span) {
        self.report(
            DiagnosticKind::Macro,
            span,
            "this `value` holds a Rust expression, which only compiled code can evaluate"
                .to_owned(),
            Some("write the value as a JSON literal (`\"text\"`, `1`, `true`, `null`, `[..]`, `{..}`)"),
        );
    }
}

/// The table entry of a std or third-party path (`["std", "vec", "Vec"]`).
fn extern_entry(path: &[String]) -> Option<Entry> {
    let (krate, rest) = path.split_first()?;
    let (name, middle) = rest.split_last()?;
    let middle: Vec<&str> = middle.iter().map(String::as_str).collect();
    match krate.as_str() {
        "std" | "core" | "alloc" => {
            if middle == ["primitive"] {
                return table::primitive(name);
            }
            table::std_type(&middle, name)
        }
        krate if table::CRATES.contains(&krate) => table::crate_type(krate, name),
        _ => None,
    }
}

/// Whether `name` is a crate the table knows.
fn is_crate(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc") || table::CRATES.contains(&name)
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

/// A float literal's JSON number.
fn float_value(digits: &str, suffix: &str) -> Option<Value> {
    let value: f64 = if suffix == "f32" {
        f64::from(digits.parse::<f32>().ok()?)
    } else {
        digits.parse::<f64>().ok()?
    };
    Number::from_f64(value).map(Value::Number)
}
