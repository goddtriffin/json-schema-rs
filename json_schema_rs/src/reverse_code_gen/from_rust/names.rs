//! What a name means where it is written: the file's items, aliases and modules, its `use`s and
//! globs, the std prelude and the crates a path starts with.
//!
//! Each scope's names are indexed once. Globs are edges between modules; modules whose globs
//! import each other are one group (a strongly connected component), and what a group's globs
//! give a name is found once, from an index of the names each module declares, so a lookup takes
//! work in proportion to the modules that declare the name, not to the globs. A lookup that
//! comes back to itself through `use`s gives nothing on that path, and nothing found while it
//! runs is kept beyond it, so the order names are looked up in changes no answer.

use super::table::{self, Entry};
use json_schema_rs_reverse_core::source::{
    ConstItem, ScopeId, ScopeKind, SourceFile, UseEntry, UseTarget, Visibility,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};

/// How many `use`s one name may pass through: each is a level of recursion.
pub(super) const USE_LIMIT: usize = 128;

/// What a path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Resolved {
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
    /// Nothing.
    Missing(Missing),
}

/// Why a path names nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Missing {
    /// No declaration or import gives it.
    #[default]
    Unknown,
    /// It is in a module whose items are in another file.
    OtherFile {
        /// The module's name.
        module: String,
        /// Its own path, from the root of this file.
        path: Vec<String>,
    },
    /// This glob (`use other::*`) may give it, but what it imports is not in the file.
    Glob(String),
    /// It passes through more than [`USE_LIMIT`] `use`s.
    TooDeep,
    /// It is being looked up already, further out: this path comes back to it and gives nothing
    /// of its own. Never the answer of [`Names::resolve`].
    Cycle,
}

/// What declares a name in a scope.
#[derive(Clone, Copy)]
enum Declared<'f> {
    Item(usize),
    Alias(usize),
    Module(ScopeId),
    Use(&'f UseEntry),
}

/// Where a glob looks.
#[derive(Debug, Clone)]
enum GlobTarget {
    Module(ScopeId),
    Extern(Vec<String>),
}

/// A glob of a scope.
struct Glob<'f> {
    entry: &'f UseEntry,
    /// `None` while it is not known, and for good when its path names no module.
    target: Option<GlobTarget>,
}

/// The names of one scope.
#[derive(Default)]
struct ScopeNames<'f> {
    declared: HashMap<String, Declared<'f>>,
    consts: HashMap<String, &'f ConstItem>,
    /// Indexes into [`Names::globs`].
    globs: Vec<usize>,
}

/// What a name is bound to in a module, and where it may be named from: the module it is
/// visible in, with the modules inside it ([`ScopeId::ROOT`] for the whole crate).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    resolved: Resolved,
    visible_in: ScopeId,
}

/// A lookup that is found once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    /// A name a `use` of the scope imports by name.
    Named(ScopeId, String),
    /// A name through the globs of the scope, before the groups are known.
    Globs(ScopeId, String),
    /// A name through the globs of the group.
    Group(usize, String),
}

/// What lookups have found, and which are running.
#[derive(Default)]
struct Memo {
    /// Answers that hold wherever they are asked for.
    done: HashMap<Key, Option<Binding>>,
    /// Answers that came back to a lookup still running, at the level kept with them: they hold
    /// only until that lookup ends.
    tentative: HashMap<Key, (Option<Binding>, usize)>,
    /// The lookups running, by their level (how many run around them).
    running: HashMap<Key, usize>,
    /// For each running level, the tentative answers that end with it.
    ends: Vec<Vec<Key>>,
    /// The lowest running level the lookup running now came back to.
    low: usize,
}

/// Modules whose globs import each other: each reaches all the others through them.
#[derive(Default)]
struct Group {
    /// The group's scopes, in file order.
    members: Vec<ScopeId>,
    /// Whether a glob of a member imports a member: the members' names are the group's.
    cyclic: bool,
    /// The globs into a crate, one per path, with the module the names they give are visible
    /// in: the innermost module around every member whose glob it is.
    externs: Vec<(usize, ScopeId)>,
    /// The globs into other groups' modules, by the module.
    out: HashMap<ScopeId, Vec<usize>>,
    /// The groups those globs reach, each once, in file order, with the globs into each.
    next: Vec<(usize, Vec<usize>)>,
    /// For each member, the members whose globs import it.
    into: HashMap<ScopeId, Vec<ScopeId>>,
    /// Why a name the group's globs lack is missing.
    blind: Missing,
}

/// The names of a file.
pub(super) struct Names<'f> {
    file: &'f SourceFile,
    scopes: Vec<ScopeNames<'f>>,
    globs: Vec<Glob<'f>>,
    /// The scopes that declare or import each name by name.
    declarers: HashMap<String, Vec<ScopeId>>,
    /// The group of each scope (empty until the glob targets are known).
    group_of: Vec<usize>,
    groups: Vec<Group>,
    memo: RefCell<Memo>,
    /// The paths of the globs into crates, each once.
    extern_paths: Vec<Vec<String>>,
    /// The names, bindings and globs looked at so far, which tests count.
    work: Cell<usize>,
}

/// `ident` without `r#`.
pub(super) fn unraw(ident: &syn::Ident) -> String {
    let mut text: String = ident.to_string();
    if text.starts_with("r#") {
        text.drain(..2);
    }
    text
}

impl<'f> Names<'f> {
    /// The names of `file`.
    pub(super) fn new(file: &'f SourceFile) -> Self {
        let mut scopes: Vec<ScopeNames<'f>> = Vec::new();
        scopes.resize_with(file.scopes.len(), ScopeNames::default);
        // The first declaration of a name wins, and a declaration wins over an import.
        let mut declare = |scope: ScopeId, name: String, declared: Declared<'f>| {
            scopes[scope.index()]
                .declared
                .entry(name)
                .or_insert(declared);
        };
        for (index, item) in file.items.iter().enumerate() {
            declare(item.scope, unraw(&item.input.ident), Declared::Item(index));
        }
        for (index, alias) in file.aliases.iter().enumerate() {
            declare(
                alias.scope,
                unraw(&alias.item.ident),
                Declared::Alias(index),
            );
        }
        for (index, scope) in file.scopes.iter().enumerate() {
            if let (Some(parent), Some(name), ScopeKind::Module { .. }, false, Some(id)) = (
                scope.parent,
                &scope.name,
                scope.kind,
                scope.removed,
                file.scope_id(index),
            ) {
                declare(parent, unraw(name), Declared::Module(id));
            }
        }
        for entry in &file.uses {
            if let UseTarget::Name { name, rename } = &entry.target {
                let bound: &syn::Ident = rename.as_ref().unwrap_or(name);
                if bound != "_" {
                    declare(entry.scope, unraw(bound), Declared::Use(entry));
                }
            }
        }
        let mut globs: Vec<Glob<'f>> = Vec::new();
        for entry in &file.uses {
            if matches!(entry.target, UseTarget::Glob { .. }) {
                scopes[entry.scope.index()].globs.push(globs.len());
                globs.push(Glob {
                    entry,
                    target: None,
                });
            }
        }
        for item in &file.consts {
            scopes[item.scope.index()]
                .consts
                .entry(unraw(&item.ident))
                .or_insert(item);
        }
        let mut declarers: HashMap<String, Vec<ScopeId>> = HashMap::new();
        for (index, names) in scopes.iter().enumerate() {
            let Some(id) = file.scope_id(index) else {
                continue;
            };
            for name in names.declared.keys() {
                declarers.entry(name.clone()).or_default().push(id);
            }
        }
        let mut names: Self = Self {
            file,
            scopes,
            globs,
            declarers,
            group_of: Vec::new(),
            groups: Vec::new(),
            memo: RefCell::new(Memo::default()),
            extern_paths: Vec::new(),
            work: Cell::new(0),
        };
        names.find_glob_targets();
        names.group();
        names
    }

    /// Finds where each glob looks. A glob's path may start with a name another glob gives, so
    /// this goes over those left until none is found.
    fn find_glob_targets(&mut self) {
        let mut left: Vec<usize> = (0..self.globs.len()).collect();
        for _ in 0..USE_LIMIT {
            let before: usize = left.len();
            left.retain(|&index: &usize| {
                let target: Option<GlobTarget> = self.glob_target(self.globs[index].entry);
                let found: bool = target.is_some();
                self.globs[index].target = target;
                !found
            });
            if left.is_empty() || left.len() == before {
                break;
            }
            // What was not found may be now.
            self.forget();
        }
        for index in left {
            let entry: &UseEntry = self.globs[index].entry;
            let crate_path: bool = entry
                .prefix
                .first()
                .is_some_and(|first| !is_path_keyword(&unraw(first)))
                && self.first_segment(entry).is_none();
            if crate_path {
                self.globs[index].target =
                    Some(GlobTarget::Extern(entry.prefix.iter().map(unraw).collect()));
            }
        }
        self.forget();
    }

    /// Forgets what was found, when the globs change.
    fn forget(&mut self) {
        let memo: &mut Memo = self.memo.get_mut();
        memo.done.clear();
        memo.tentative.clear();
    }

    /// Splits the scopes into groups whose globs import each other (Tarjan's algorithm, without
    /// recursion), and indexes each group's globs.
    fn group(&mut self) {
        const UNSEEN: usize = usize::MAX;
        let count: usize = self.scopes.len();
        let targets = |scope: usize| -> Vec<usize> {
            self.scopes[scope]
                .globs
                .iter()
                .filter_map(|&glob: &usize| match self.globs[glob].target {
                    Some(GlobTarget::Module(module)) => Some(module.index()),
                    _ => None,
                })
                .collect()
        };
        let mut order: Vec<usize> = vec![UNSEEN; count];
        let mut low: Vec<usize> = vec![0; count];
        let mut on_stack: Vec<bool> = vec![false; count];
        let mut stack: Vec<usize> = Vec::new();
        let mut group_of: Vec<usize> = vec![UNSEEN; count];
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut next_order: usize = 0;
        for start in 0..count {
            if order[start] != UNSEEN {
                continue;
            }
            // (scope, its targets, how many of them are done)
            let mut walk: Vec<(usize, Vec<usize>, usize)> = vec![(start, targets(start), 0)];
            order[start] = next_order;
            low[start] = next_order;
            next_order += 1;
            stack.push(start);
            on_stack[start] = true;
            while let Some((scope, edges, done)) = walk.last_mut() {
                let scope: usize = *scope;
                if let Some(&target) = edges.get(*done) {
                    *done += 1;
                    if order[target] == UNSEEN {
                        order[target] = next_order;
                        low[target] = next_order;
                        next_order += 1;
                        stack.push(target);
                        on_stack[target] = true;
                        walk.push((target, targets(target), 0));
                    } else if on_stack[target] {
                        low[scope] = low[scope].min(order[target]);
                    }
                    continue;
                }
                walk.pop();
                if let Some((parent, _, _)) = walk.last() {
                    low[*parent] = low[*parent].min(low[scope]);
                }
                if low[scope] == order[scope] {
                    let mut members: Vec<usize> = Vec::new();
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        group_of[member] = groups.len();
                        members.push(member);
                        if member == scope {
                            break;
                        }
                    }
                    members.sort_unstable();
                    groups.push(members);
                }
            }
        }
        // Tarjan's algorithm finds a group after every group its globs reach, so each group's
        // successors are built before it.
        let mut built: Vec<Group> = Vec::with_capacity(groups.len());
        for (index, members) in groups.iter().enumerate() {
            let mut group: Group = self.group_globs(index, members, &group_of);
            if group.blind == Missing::Unknown {
                group.blind = group
                    .next
                    .iter()
                    .map(|(next, _): &(usize, Vec<usize>)| &built[*next].blind)
                    .find(|blind: &&Missing| **blind != Missing::Unknown)
                    .cloned()
                    .unwrap_or(Missing::Unknown);
            }
            built.push(group);
        }
        let mut extern_paths: Vec<Vec<String>> = Vec::new();
        for glob in &self.globs {
            if let Some(GlobTarget::Extern(path)) = &glob.target {
                let path: Vec<String> = normalized(path);
                if !extern_paths.contains(&path) {
                    extern_paths.push(path);
                }
            }
        }
        self.extern_paths = extern_paths;
        self.group_of = group_of;
        self.groups = built;
    }

    /// The group `index` of `members`, its globs indexed.
    fn group_globs(&self, index: usize, members: &[usize], group_of: &[usize]) -> Group {
        let mut group: Group = Group {
            members: members
                .iter()
                .filter_map(|&m| self.file.scope_id(m))
                .collect(),
            ..Group::default()
        };
        let mut extern_at: HashMap<Vec<String>, usize> = HashMap::new();
        let mut next: HashMap<usize, usize> = HashMap::new();
        for &member in &group.members {
            for &glob in &self.scopes[member.index()].globs {
                let visible_in: ScopeId = self.use_visible_in(self.globs[glob].entry);
                if group.blind == Missing::Unknown && self.is_blind(&self.globs[glob]) {
                    group.blind = Self::blind_text(&self.globs[glob]);
                }
                match &self.globs[glob].target {
                    Some(GlobTarget::Module(target)) if group_of[target.index()] == index => {
                        group.cyclic = true;
                        group.into.entry(*target).or_default().push(member);
                    }
                    Some(GlobTarget::Module(target)) => {
                        group.out.entry(*target).or_default().push(glob);
                        let other: usize = group_of[target.index()];
                        let at: usize = *next.entry(other).or_insert_with(|| {
                            group.next.push((other, Vec::new()));
                            group.next.len() - 1
                        });
                        group.next[at].1.push(glob);
                    }
                    Some(GlobTarget::Extern(path)) => {
                        if let Some(&at) = extern_at.get(&normalized(path)) {
                            let (first, seen): (usize, ScopeId) = group.externs[at];
                            group.externs[at] = (first, self.around(seen, visible_in));
                        } else {
                            extern_at.insert(normalized(path), group.externs.len());
                            group.externs.push((glob, visible_in));
                        }
                    }
                    None => {}
                }
            }
        }
        group
    }

    /// What the first segment of the glob `entry` names in the file.
    fn first_segment(&self, entry: &UseEntry) -> Option<Resolved> {
        self.lookup_lexical(entry.scope, &unraw(entry.prefix.first()?), 0)
    }

    /// Where the glob `entry` looks, if that is known yet.
    fn glob_target(&self, entry: &UseEntry) -> Option<GlobTarget> {
        let prefix: Vec<String> = entry.prefix.iter().map(unraw).collect();
        let Some(first) = prefix.first() else {
            // `use *` is the crate root's names.
            return Some(GlobTarget::Module(ScopeId::ROOT));
        };
        if !entry.leading_colon && !is_path_keyword(first) {
            let declared: bool = self.is_declared(entry.scope, first);
            if !declared && is_crate(first) {
                return Some(GlobTarget::Extern(prefix));
            }
            if !declared {
                self.lookup_lexical(entry.scope, first, 0)?;
            }
        }
        match self.resolve(&prefix, entry.leading_colon, entry.scope) {
            Resolved::Module(module) => Some(GlobTarget::Module(module)),
            Resolved::Extern(path) => Some(GlobTarget::Extern(path)),
            _ => None,
        }
    }

    /// Whether `name` is declared or imported by name in `scope` or the bodies around it.
    fn is_declared(&self, scope: ScopeId, name: &str) -> bool {
        self.lexical(scope)
            .any(|at: ScopeId| self.scopes[at.index()].declared.contains_key(name))
    }

    /// How many names, bindings and globs were looked at.
    #[cfg(test)]
    fn work(&self) -> usize {
        self.work.get()
    }

    /// Counts one name, binding or glob looked at.
    fn step(&self) {
        self.work.set(self.work.get() + 1);
    }

    // ------------------------------------------------------------------------- scopes

    /// `scope`, then the function bodies and blocks around it, up to its module.
    fn lexical(&self, scope: ScopeId) -> impl Iterator<Item = ScopeId> + use<'f> {
        let file: &'f SourceFile = self.file;
        std::iter::successors(Some(scope), move |at: &ScopeId| {
            let current = file.scope(*at);
            match current.kind {
                ScopeKind::Function | ScopeKind::Block => current.parent,
                ScopeKind::Root | ScopeKind::Module { .. } => None,
            }
        })
    }

    /// The module or root `scope` is in (itself for one).
    fn module_of(&self, scope: ScopeId) -> ScopeId {
        self.lexical(scope).last().unwrap_or(scope)
    }

    /// The module around `module`.
    fn parent_module(&self, module: ScopeId) -> Option<ScopeId> {
        self.file
            .scope(module)
            .parent
            .map(|parent: ScopeId| self.module_of(parent))
    }

    /// The module `module`'s name when its items are in another file.
    fn other_file(&self, module: ScopeId) -> Option<String> {
        let scope = self.file.scope(module);
        match scope.kind {
            ScopeKind::Module { inline: false } => scope.name.as_ref().map(ToString::to_string),
            _ => None,
        }
    }

    // ------------------------------------------------------------------------- visibility

    /// The module something declared in `scope` with `vis` is visible in.
    fn visible_in(&self, scope: ScopeId, vis: Visibility) -> ScopeId {
        let module: ScopeId = self.module_of(scope);
        match vis {
            Visibility::Private => module,
            Visibility::Super => self.parent_module(module).unwrap_or(ScopeId::ROOT),
            Visibility::Public => ScopeId::ROOT,
        }
    }

    /// The module what the `use` `entry` imports is visible in, through its module.
    fn use_visible_in(&self, entry: &UseEntry) -> ScopeId {
        self.visible_in(entry.scope, entry.vis)
    }

    /// Whether what is visible in `module` may be named in `scope`: `scope` is in `module`.
    fn sees(&self, scope: ScopeId, module: ScopeId) -> bool {
        let mut at: Option<ScopeId> = Some(self.module_of(scope));
        while let Some(current) = at {
            if current == module {
                return true;
            }
            at = self.parent_module(current);
        }
        false
    }

    /// The narrower of two modules a binding is visible in, when one is inside the other.
    fn narrower(&self, a: ScopeId, b: ScopeId) -> ScopeId {
        if self.sees(b, a) { b } else { a }
    }

    /// The innermost module around both `a` and `b`.
    fn around(&self, a: ScopeId, b: ScopeId) -> ScopeId {
        let mut at: Option<ScopeId> = Some(a);
        while let Some(module) = at {
            if self.sees(b, module) {
                return module;
            }
            at = self.parent_module(module);
        }
        ScopeId::ROOT
    }

    // ------------------------------------------------------------------------- lookup

    /// The `const` item `name` as seen from `scope`.
    pub(super) fn const_item(&self, scope: ScopeId, name: &str) -> Option<&'f ConstItem> {
        self.lexical(scope)
            .find_map(|at: ScopeId| self.scopes[at.index()].consts.get(name).copied())
    }

    /// What the path `segments` names from `scope`.
    pub(super) fn resolve<S: AsRef<str>>(
        &self,
        segments: &[S],
        leading_colon: bool,
        scope: ScopeId,
    ) -> Resolved {
        match self.resolve_at(segments, leading_colon, scope, 0) {
            // Nothing runs around this lookup, so nothing it came back to gives a name.
            Resolved::Missing(Missing::Cycle) => Resolved::Missing(Missing::Unknown),
            resolved => resolved,
        }
    }

    /// [`resolve`](Self::resolve), `depth` `use`s in.
    fn resolve_at<S: AsRef<str>>(
        &self,
        segments: &[S],
        leading_colon: bool,
        scope: ScopeId,
        depth: usize,
    ) -> Resolved {
        let Some((first, rest)) = segments.split_first() else {
            return Resolved::Missing(Missing::Unknown);
        };
        if depth > USE_LIMIT {
            return Resolved::Missing(Missing::TooDeep);
        }
        self.step();
        let first: &str = first.as_ref();
        let mut at: Resolved = if leading_colon {
            Resolved::Extern(vec![first.to_owned()])
        } else {
            match first {
                "crate" => Resolved::Module(ScopeId::ROOT),
                "self" => Resolved::Module(self.module_of(scope)),
                "super" => match self.parent_module(self.module_of(scope)) {
                    Some(module) => Resolved::Module(module),
                    None => return Resolved::Missing(Missing::Unknown),
                },
                name => self
                    .lookup_lexical(scope, name, depth)
                    .unwrap_or_else(|| self.undeclared(scope, name, rest.is_empty())),
            }
        };
        for segment in rest {
            let segment: &str = segment.as_ref();
            at = match at {
                Resolved::Module(module) => match segment {
                    "self" => Resolved::Module(module),
                    "super" => match self.parent_module(module) {
                        Some(parent) => Resolved::Module(parent),
                        None => return Resolved::Missing(Missing::Unknown),
                    },
                    name => match self.lookup_in(module, name, depth) {
                        Some(found) => found,
                        None => Resolved::Missing(match self.other_file(module) {
                            Some(module_name) => Missing::OtherFile {
                                module: module_name,
                                path: self
                                    .file
                                    .scope_path(module)
                                    .into_iter()
                                    .map(unraw)
                                    .chain([name.to_owned()])
                                    .collect(),
                            },
                            None => self.blind_glob(std::iter::once(module)),
                        }),
                    },
                },
                Resolved::Extern(mut path) => {
                    path.push(segment.to_owned());
                    Resolved::Extern(path)
                }
                Resolved::Missing(Missing::OtherFile { module, mut path }) => {
                    path.push(segment.to_owned());
                    Resolved::Missing(Missing::OtherFile { module, path })
                }
                Resolved::Missing(_) => return at,
                Resolved::Item(_)
                | Resolved::Alias(_)
                | Resolved::Primitive(_)
                | Resolved::Associated => Resolved::Associated,
            };
        }
        at
    }

    /// What `name` is when nothing in the file gives it: a crate, a primitive type or a type of
    /// the std prelude. `alone` is whether it is the whole path.
    fn undeclared(&self, scope: ScopeId, name: &str, alone: bool) -> Resolved {
        if !alone || is_crate(name) {
            Resolved::Extern(vec![name.to_owned()])
        } else if table::primitive(name).is_some() {
            Resolved::Primitive(name.to_owned())
        } else if table::in_prelude(name) {
            Resolved::Extern(vec!["std".to_owned(), name.to_owned()])
        } else {
            Resolved::Missing(self.blind_glob(self.lexical(scope)))
        }
    }

    /// `name` as seen from `scope`: its own names, then those of the function bodies and
    /// blocks around it, up to its module.
    fn lookup_lexical(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Resolved> {
        self.lexical(scope)
            .find_map(|at: ScopeId| self.lookup_in(at, name, depth))
    }

    /// `name` among the names declared or imported in `scope` itself.
    fn lookup_in(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Resolved> {
        if let Some(binding) = self.named(scope, name, depth) {
            return Some(binding.resolved);
        }
        if self.scopes[scope.index()].globs.is_empty() || !self.may_glob_give(name) {
            return None;
        }
        let binding: Binding = if self.groups.is_empty() {
            self.once(Key::Globs(scope, name.to_owned()), || {
                self.walk_globs(scope, name, depth)
            })?
        } else {
            let group: usize = self.group_of[scope.index()];
            let binding: Binding = self.through_group(group, name, depth)?;
            if !self.sees(scope, binding.visible_in) {
                return None;
            }
            binding
        };
        Some(binding.resolved)
    }

    /// Whether a glob of the file may give `name`: a scope declares it, or a crate's glob gives
    /// it. Before the groups are known, any may.
    fn may_glob_give(&self, name: &str) -> bool {
        self.groups.is_empty()
            || self.declarers.contains_key(name)
            || self
                .extern_paths
                .iter()
                .any(|path: &Vec<String>| table::glob_gives(path, name))
    }

    /// What `find` gives for `key`, found once.
    ///
    /// While it runs, `key` gives [`Missing::Cycle`]: the path that came back to it adds
    /// nothing. What came back to a lookup still running further out is kept only until that
    /// one ends, since it may then give more.
    fn once(&self, key: Key, find: impl FnOnce() -> Option<Binding>) -> Option<Binding> {
        let level: usize;
        let around: usize;
        {
            let mut memo = self.memo.borrow_mut();
            if let Some(known) = memo.done.get(&key) {
                return known.clone();
            }
            if let Some((known, low)) = memo.tentative.get(&key) {
                let (known, low): (Option<Binding>, usize) = (known.clone(), *low);
                memo.low = memo.low.min(low);
                return known;
            }
            if let Some(&running) = memo.running.get(&key) {
                memo.low = memo.low.min(running);
                return Some(Binding {
                    resolved: Resolved::Missing(Missing::Cycle),
                    visible_in: ScopeId::ROOT,
                });
            }
            level = memo.ends.len();
            memo.running.insert(key.clone(), level);
            memo.ends.push(Vec::new());
            around = std::mem::replace(&mut memo.low, usize::MAX);
        }
        let mut found: Option<Binding> = find();
        let mut memo = self.memo.borrow_mut();
        let low: usize = memo.low;
        memo.running.remove(&key);
        for ended in memo.ends.pop().unwrap_or_default() {
            memo.tentative.remove(&ended);
        }
        let alone: bool = low >= level;
        if alone
            && let Some(binding) = &mut found
            && binding.resolved == Resolved::Missing(Missing::Cycle)
        {
            // It only comes back to itself.
            binding.resolved = Resolved::Missing(Missing::Unknown);
        }
        let too_deep: bool = found
            .as_ref()
            .is_some_and(|binding| binding.resolved == Resolved::Missing(Missing::TooDeep));
        // How deep a name is depends on where it was looked up from.
        if !too_deep {
            if alone {
                memo.done.insert(key, found.clone());
            } else {
                memo.tentative.insert(key.clone(), (found.clone(), low));
                memo.ends[low].push(key);
            }
        }
        memo.low = if alone { around } else { around.min(low) };
        found
    }

    /// `name` among the names declared, or imported by name, in `scope` itself, with where it
    /// is visible.
    fn named(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Binding> {
        let (resolved, visible_in): (Resolved, ScopeId) = match *self.scopes[scope.index()]
            .declared
            .get(name)?
        {
            Declared::Item(item) => (
                Resolved::Item(item),
                self.visible_in(scope, Visibility::of(&self.file.items[item].input.vis)),
            ),
            Declared::Alias(alias) => (
                Resolved::Alias(alias),
                self.visible_in(scope, Visibility::of(&self.file.aliases[alias].item.vis)),
            ),
            Declared::Module(module) => (
                Resolved::Module(module),
                self.visible_in(scope, self.file.scope(module).vis),
            ),
            Declared::Use(entry) => {
                let UseTarget::Name { name: imported, .. } = &entry.target else {
                    return None;
                };
                let visible_in: ScopeId = self.use_visible_in(entry);
                return self.once(Key::Named(scope, name.to_owned()), || {
                    let mut segments: Vec<String> = entry.prefix.iter().map(unraw).collect();
                    segments.push(unraw(imported));
                    Some(Binding {
                        resolved: self.resolve_at(&segments, entry.leading_colon, scope, depth + 1),
                        visible_in,
                    })
                });
            }
        };
        Some(Binding {
            resolved,
            visible_in,
        })
    }

    /// The first answer of `candidates` that names something, else the first that names
    /// nothing for a reason (a path that comes back to a running lookup adds nothing).
    fn first_found(candidates: impl Iterator<Item = Binding>) -> Option<Binding> {
        let mut fallback: Option<Binding> = None;
        for binding in candidates {
            match binding.resolved {
                Resolved::Missing(Missing::Cycle) => {}
                Resolved::Missing(_) => fallback = fallback.or(Some(binding)),
                _ => return Some(binding),
            }
        }
        fallback
    }

    /// `name` through the globs of `scope` and those of the modules they import, before the
    /// groups are known (only a glob's own path is looked up then).
    fn walk_globs(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Binding> {
        let candidates = self.reachable_globs(scope).filter_map(|glob: &Glob<'f>| {
            self.step();
            match &glob.target {
                Some(GlobTarget::Module(module)) => self.named(*module, name, depth + 1),
                Some(GlobTarget::Extern(path)) => {
                    Self::extern_glob(path, self.use_visible_in(glob.entry), name)
                }
                None => None,
            }
        });
        Self::first_found(candidates)
    }

    /// What a glob into the crate path `path`, visible in `visible_in`, gives `name`.
    fn extern_glob(path: &[String], visible_in: ScopeId, name: &str) -> Option<Binding> {
        table::glob_gives(path, name).then(|| {
            let mut path: Vec<String> = path.to_vec();
            path.push(name.to_owned());
            Binding {
                resolved: Resolved::Extern(path),
                visible_in,
            }
        })
    }

    /// `name` through the globs of the group `group`: what a member gets from them, visible
    /// where the globs it passed say.
    fn through_group(&self, group: usize, name: &str, depth: usize) -> Option<Binding> {
        if depth > USE_LIMIT {
            return Some(Binding {
                resolved: Resolved::Missing(Missing::TooDeep),
                visible_in: ScopeId::ROOT,
            });
        }
        self.once(Key::Group(group, name.to_owned()), || {
            self.group_candidates(group, name, depth)
        })
    }

    /// [`through_group`](Self::through_group), looked up.
    fn group_candidates(&self, group: usize, name: &str, depth: usize) -> Option<Binding> {
        let info: &Group = &self.groups[group];
        let declarers: &[ScopeId] = self.declarers.get(name).map_or(&[], Vec::as_slice);
        // The modules that declare `name` and that a member's glob imports.
        let direct = declarers.iter().filter_map(|&declarer: &ScopeId| {
            self.step();
            if info.cyclic && self.group_of[declarer.index()] == group {
                let importers: &[ScopeId] = info.into.get(&declarer).map_or(&[], Vec::as_slice);
                let binding: Binding = self.named(declarer, name, depth + 1)?;
                importers
                    .iter()
                    .any(|&importer: &ScopeId| self.sees(importer, binding.visible_in))
                    .then_some(binding)
            } else {
                let globs: &[usize] = info.out.get(&declarer)?;
                let binding: Binding = self.named(declarer, name, depth + 1)?;
                self.through_glob(globs, binding)
            }
        });
        let externs = info
            .externs
            .iter()
            .filter_map(|&(glob, visible_in): &(usize, ScopeId)| {
                self.step();
                match &self.globs[glob].target {
                    Some(GlobTarget::Extern(path)) => Self::extern_glob(path, visible_in, name),
                    _ => None,
                }
            });
        let found: Option<Binding> = Self::first_found(direct.chain(externs));
        if found
            .as_ref()
            .is_some_and(|binding| !matches!(binding.resolved, Resolved::Missing(_)))
        {
            return found;
        }
        // What the groups the globs reach get through their own globs.
        let further = info
            .next
            .iter()
            .filter_map(|(next, globs): &(usize, Vec<usize>)| {
                self.step();
                let binding: Binding = self.through_group(*next, name, depth + 1)?;
                self.through_glob(globs, binding)
            });
        Self::first_found(found.into_iter().chain(further))
    }

    /// `binding` of a module, as one of `globs` (into that module) imports it: a glob whose
    /// module sees it, which re-exports it only as far as both are visible.
    fn through_glob(&self, globs: &[usize], binding: Binding) -> Option<Binding> {
        if matches!(binding.resolved, Resolved::Missing(Missing::Cycle)) {
            return Some(binding);
        }
        globs.iter().find_map(|&glob: &usize| {
            let entry: &UseEntry = self.globs[glob].entry;
            self.sees(entry.scope, binding.visible_in).then(|| Binding {
                visible_in: self.narrower(binding.visible_in, self.use_visible_in(entry)),
                resolved: binding.resolved.clone(),
            })
        })
    }

    /// The globs of `scope`, then those of the modules they import, each module once.
    fn reachable_globs(&self, scope: ScopeId) -> impl Iterator<Item = &Glob<'f>> {
        let mut seen: HashSet<ScopeId> = HashSet::from([scope]);
        let mut queue: VecDeque<usize> = self.scopes[scope.index()].globs.iter().copied().collect();
        std::iter::from_fn(move || {
            let glob: &Glob<'f> = &self.globs[queue.pop_front()?];
            if let Some(GlobTarget::Module(module)) = glob.target
                && seen.insert(module)
            {
                queue.extend(&self.scopes[module.index()].globs);
            }
            Some(glob)
        })
    }

    /// Why a name that `scopes` lack is missing: the first glob they reach whose names are not
    /// in the file, if there is one.
    fn blind_glob(&self, scopes: impl Iterator<Item = ScopeId>) -> Missing {
        for scope in scopes {
            if let Missing::Glob(glob) = self.blind_glob_of(scope) {
                return Missing::Glob(glob);
            }
        }
        Missing::Unknown
    }

    /// [`blind_glob`](Self::blind_glob) of one scope.
    fn blind_glob_of(&self, scope: ScopeId) -> Missing {
        if !self.groups.is_empty() {
            return self.groups[self.group_of[scope.index()]].blind.clone();
        }
        let mut globs = self.reachable_globs(scope);
        globs
            .find(|glob: &&Glob<'f>| self.is_blind(glob))
            .map_or(Missing::Unknown, |glob: &Glob<'f>| Self::blind_text(glob))
    }

    /// Whether the names `glob` imports are not in the file (and not a crate's we know).
    fn is_blind(&self, glob: &Glob<'f>) -> bool {
        self.step();
        match &glob.target {
            Some(GlobTarget::Module(module)) => self.other_file(*module).is_some(),
            Some(GlobTarget::Extern(path)) => !is_crate(&path[0]),
            None => true,
        }
    }

    /// [`Missing::Glob`] of `glob`.
    fn blind_text(glob: &Glob<'f>) -> Missing {
        let mut text: String = "use ".to_owned();
        for (index, segment) in glob.entry.prefix.iter().enumerate() {
            if index > 0 || glob.entry.leading_colon {
                text.push_str("::");
            }
            text.push_str(&segment.to_string());
        }
        text.push_str("::*");
        Missing::Glob(text)
    }
}

/// A crate path with `core` and `alloc` read as `std`.
pub(super) fn normalized(path: &[String]) -> Vec<String> {
    let mut path: Vec<String> = path.to_vec();
    if let Some(first) = path.first_mut()
        && matches!(first.as_str(), "core" | "alloc")
    {
        "std".clone_into(first);
    }
    path
}

/// Whether `segment` is a path keyword, which no declaration gives.
fn is_path_keyword(segment: &str) -> bool {
    matches!(segment, "crate" | "self" | "super")
}

/// Whether `name` is a crate the table knows.
pub(super) fn is_crate(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc") || table::CRATES.contains(&name)
}

/// The table entry of a std or third-party path (`["std", "vec", "Vec"]`).
pub(super) fn extern_entry(path: &[String]) -> Option<Entry> {
    let (krate, rest) = path.split_first()?;
    let (name, middle) = rest.split_last()?;
    match krate.as_str() {
        "std" | "core" | "alloc" => {
            // std has other types of these names (`std::os::unix::net::SocketAddr`). A prelude
            // name resolves to `std::String`.
            let is_known: bool = if middle.is_empty() {
                table::in_prelude(name)
            } else {
                table::glob_gives(&path[..path.len() - 1], name)
            };
            if !is_known {
                return None;
            }
            let middle: Vec<&str> = middle.iter().map(String::as_str).collect();
            if middle == ["primitive"] {
                return table::primitive(name);
            }
            table::std_type(&middle, name)
        }
        krate if table::CRATES.contains(&krate) => table::crate_type(krate, name),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Names, Resolved};
    use json_schema_rs_reverse_core::source::{ScopeId, SourceFile, scan};

    /// What `name` is at the top level of `text`, and how much was looked at to find out.
    fn looked_up(text: &str, name: &str) -> (Resolved, usize) {
        let file: SourceFile = scan(text);
        let names: Names<'_> = Names::new(&file);
        let resolved: Resolved = names.resolve(&[name], false, ScopeId::ROOT);
        (resolved, names.work())
    }

    /// `count` modules that each import all of the root, and a root that imports all of each.
    fn glob_cycle(count: usize) -> String {
        (0..count)
            .map(|n: usize| {
                format!("pub use m{n}::*; mod m{n} {{ use super::*; pub struct S{n}; }}\n")
            })
            .collect::<Vec<String>>()
            .concat()
    }

    #[test]
    fn looking_up_a_name_through_globs_takes_work_in_proportion_to_them() {
        let primitive: Resolved = Resolved::Primitive("u32".to_owned());
        for (text, limit) in [
            (
                "use std::collections::*; use chrono::*;".to_owned(),
                20_usize,
            ),
            ("use crate::models::*; use crate::types::*;".to_owned(), 20),
            (
                "use super::*; use crate::types::*; use other_crate::prelude::*;".to_owned(),
                20,
            ),
            (glob_cycle(3), 40),
            (glob_cycle(100), 1_000),
            (glob_cycle(400), 4_000),
        ] {
            let (resolved, work): (Resolved, usize) = looked_up(&text, "u32");
            assert_eq!(primitive, resolved, "{text}");
            assert!(work <= limit, "{work} steps, more than {limit}: {text}");
        }
    }

    #[test]
    fn a_glob_cycle_gives_the_names_behind_it() {
        let (actual, _): (Resolved, usize) = looked_up(&glob_cycle(50), "S49");
        let expected: Resolved = Resolved::Item(49);
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_chain_of_imports_is_followed_once() {
        let chain = |length: usize| -> String {
            let imports: String = (0..length)
                .map(|n: usize| format!("mod m{n} {{ pub use super::m{}::T; }}\n", n + 1))
                .collect::<Vec<String>>()
                .concat();
            format!("use m0::T; {imports} mod m{length} {{ pub struct T; }}")
        };
        let (short, short_work): (Resolved, usize) = looked_up(&chain(10), "T");
        let (long, long_work): (Resolved, usize) = looked_up(&chain(40), "T");
        assert_eq!((Resolved::Item(0), Resolved::Item(0)), (short, long));
        assert!(
            long_work <= short_work * 5,
            "{short_work} steps for 10, {long_work} for 40"
        );
    }

    /// What each path of `paths`, looked up in turn at the top level of `text`, is.
    fn each_looked_up(text: &str, paths: &[&[&str]]) -> Vec<Resolved> {
        let file: SourceFile = scan(text);
        let names: Names<'_> = Names::new(&file);
        paths
            .iter()
            .map(|path: &&[&str]| names.resolve(path, false, ScopeId::ROOT))
            .collect()
    }

    /// A root that imports everything of two modules, the first of which imports a name back
    /// from the root, which only the second declares (`use_back` is its `use`).
    fn imported_back(use_back: &str) -> String {
        format!(
            "pub use a::*; pub use b::*; mod a {{ {use_back} pub struct User; }} \
             mod b {{ pub struct Id; }}"
        )
    }

    #[test]
    fn a_name_a_glob_imports_back_is_found_in_either_order() {
        let id: Resolved = Resolved::Item(1);
        for use_back in ["use super::Id;", "pub use super::Id;"] {
            let text: String = imported_back(use_back);
            let expected: Vec<Resolved> = vec![id.clone(), id.clone()];
            let root_first: Vec<Resolved> = each_looked_up(&text, &[&["Id"], &["a", "Id"]]);
            let module_first: Vec<Resolved> = each_looked_up(&text, &[&["a", "Id"], &["Id"]]);
            assert_eq!(
                (expected.clone(), expected),
                (root_first, module_first.into_iter().rev().collect()),
                "{use_back}"
            );
        }
    }

    #[test]
    fn a_glob_gives_only_what_its_module_lets_others_see() {
        let item: Resolved = Resolved::Item(0);
        let unknown: Resolved = Resolved::Missing(super::Missing::Unknown);
        let cases: Vec<(&str, Resolved)> = vec![
            // A private `use` is not re-exported by a glob of its module.
            (
                "pub use a::*; mod a { use super::b::Id; } mod b { pub struct Id; }",
                unknown.clone(),
            ),
            (
                "pub use a::*; mod a { pub use super::b::Id; } mod b { pub struct Id; }",
                item.clone(),
            ),
            (
                "pub use a::*; mod a { pub(crate) use super::b::Id; } mod b { pub struct Id; }",
                item.clone(),
            ),
            // A private item is not imported by a glob of another module.
            ("use a::*; mod a { struct Id; }", unknown.clone()),
            ("use a::*; mod a { pub(super) struct Id; }", item.clone()),
            (
                "use a::b::*; mod a { pub mod b { pub(super) struct Id; } }",
                unknown.clone(),
            ),
            // A private glob is not re-exported by a glob of its module.
            (
                "use outer::*; mod outer { use inner::*; pub mod inner { pub struct Id; } }",
                unknown.clone(),
            ),
            (
                "use outer::*; mod outer { pub use inner::*; pub mod inner { pub struct Id; } }",
                item.clone(),
            ),
            // A private glob gives names in its own module.
            (
                "mod outer { use inner::*; mod inner { pub struct Id; } } use outer::Id;",
                item.clone(),
            ),
        ];
        let expected: Vec<(&str, Resolved)> = cases.clone();
        let actual: Vec<(&str, Resolved)> = cases
            .iter()
            .map(|(text, _): &(&str, Resolved)| (*text, looked_up(text, "Id").0))
            .collect();
        assert_eq!(expected, actual);
    }

    /// `count` modules that each import all of the root and of `std::collections`, each with a
    /// struct, a root that imports all of each, and a struct of the root naming each struct and
    /// `Option`.
    fn glob_web(count: usize) -> String {
        let modules: String = (0..count)
            .map(|n: usize| {
                format!(
                    "pub use m{n}::*; mod m{n} {{ use super::*; use std::collections::*; \
                     pub struct S{n}; }}\n"
                )
            })
            .collect::<Vec<String>>()
            .concat();
        format!("{modules} pub struct Root;")
    }

    #[test]
    fn looking_up_every_name_of_a_glob_web_takes_work_in_proportion_to_it() {
        let work = |count: usize| -> (bool, usize) {
            let text: String = glob_web(count);
            let file: SourceFile = scan(&text);
            let names: Names<'_> = Names::new(&file);
            let mut found: bool = true;
            for n in 0..count {
                found &=
                    names.resolve(&[format!("S{n}")], false, ScopeId::ROOT) == Resolved::Item(n);
                found &= names.resolve(&["Option"], false, ScopeId::ROOT)
                    == Resolved::Extern(vec!["std".to_owned(), "Option".to_owned()]);
                found &= names.resolve(&["HashMap"], false, ScopeId::ROOT)
                    == Resolved::Extern(vec![
                        "std".to_owned(),
                        "collections".to_owned(),
                        "HashMap".to_owned(),
                    ]);
            }
            (found, names.work())
        };
        let (small_found, small): (bool, usize) = work(250);
        let (large_found, large): (bool, usize) = work(2_000);
        assert!(small_found && large_found, "a name was not found");
        assert!(
            large <= small * 8 * 2,
            "{small} steps for 250, {large} for 2000"
        );
    }
}
