//! What a name means where it is written: the file's items, aliases and modules, its `use`s and
//! globs, the std prelude and the crates a path starts with.
//!
//! Each scope's names are indexed once. A glob is an edge to another module, walked without
//! recursion and once per module, so globs that import each other end; what a `use` or a glob
//! gives is kept, so a chain of them is followed once.

use super::table::{self, Entry};
use json_schema_rs_reverse_core::source::{
    ConstItem, ScopeId, ScopeKind, SourceFile, UseEntry, UseTarget,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};

/// How many `use`s one name may pass through.
pub(super) const USE_LIMIT: usize = 128;
/// How many names and globs may be looked at for one file: far more than a file whose modules
/// import each other needs, and few enough to end at once.
const WORK_LIMIT: usize = 1 << 24;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Missing {
    /// No declaration or import gives it.
    Unknown,
    /// It is in this module, whose items are in another file.
    OtherFile(String),
    /// This glob (`use other::*`) may give it, but what it imports is not in the file.
    Glob(String),
    /// It passes through more than [`USE_LIMIT`] `use`s.
    TooDeep,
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

/// The names of a file.
pub(super) struct Names<'f> {
    file: &'f SourceFile,
    scopes: Vec<ScopeNames<'f>>,
    globs: Vec<Glob<'f>>,
    /// What a `use` or a glob gives a scope's name (`None`: nothing, or still being looked up).
    imported: RefCell<HashMap<(ScopeId, String), Option<Resolved>>>,
    /// The names and globs looked at so far (see [`WORK_LIMIT`]).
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
        let mut names: Self = Self {
            file,
            scopes,
            globs,
            imported: RefCell::new(HashMap::new()),
            work: Cell::new(0),
        };
        names.find_glob_targets();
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
            self.imported.get_mut().clear();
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
        self.imported.get_mut().clear();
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

    /// How many names and globs were looked at.
    #[cfg(test)]
    fn work(&self) -> usize {
        self.work.get()
    }

    /// Counts one name or glob looked at; false when there were too many.
    fn step(&self) -> bool {
        let work: usize = self.work.get() + 1;
        self.work.set(work);
        work <= WORK_LIMIT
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
        self.resolve_at(segments, leading_colon, scope, 0)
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
        if depth > USE_LIMIT || !self.step() {
            return Resolved::Missing(Missing::TooDeep);
        }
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
                        None => {
                            return Resolved::Missing(match self.other_file(module) {
                                Some(module) => Missing::OtherFile(module),
                                None => self.blind_glob(std::iter::once(module)),
                            });
                        }
                    },
                },
                Resolved::Extern(mut path) => {
                    path.push(segment.to_owned());
                    Resolved::Extern(path)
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
        self.lookup_named(scope, name, depth).or_else(|| {
            if self.scopes[scope.index()].globs.is_empty() {
                return None;
            }
            self.once(scope, name, || self.lookup_globs(scope, name, depth))
        })
    }

    /// What `find` gives `name` in `scope`, found once. `None` when it is being looked up
    /// already: it comes from itself.
    fn once(
        &self,
        scope: ScopeId,
        name: &str,
        find: impl FnOnce() -> Option<Resolved>,
    ) -> Option<Resolved> {
        let key: (ScopeId, String) = (scope, name.to_owned());
        if let Some(known) = self.imported.borrow().get(&key) {
            return known.clone();
        }
        self.imported.borrow_mut().insert(key.clone(), None);
        let found: Option<Resolved> = find();
        // How deep a name is depends on where it was looked up from.
        if found == Some(Resolved::Missing(Missing::TooDeep)) {
            self.imported.borrow_mut().remove(&key);
        } else {
            self.imported.borrow_mut().insert(key, found.clone());
        }
        found
    }

    /// `name` among the names declared, or imported by name, in `scope` itself.
    fn lookup_named(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Resolved> {
        Some(match *self.scopes[scope.index()].declared.get(name)? {
            Declared::Item(item) => Resolved::Item(item),
            Declared::Alias(alias) => Resolved::Alias(alias),
            Declared::Module(module) => Resolved::Module(module),
            Declared::Use(entry) => {
                let UseTarget::Name { name: imported, .. } = &entry.target else {
                    return None;
                };
                return self.once(scope, name, || {
                    let mut segments: Vec<String> = entry.prefix.iter().map(unraw).collect();
                    segments.push(unraw(imported));
                    Some(self.resolve_at(&segments, entry.leading_colon, scope, depth + 1))
                });
            }
        })
    }

    /// `name` through the globs of `scope`, and those of the modules they import.
    fn lookup_globs(&self, scope: ScopeId, name: &str, depth: usize) -> Option<Resolved> {
        let mut fallback: Option<Resolved> = None;
        for glob in self.reachable_globs(scope) {
            if !self.step() {
                return Some(Resolved::Missing(Missing::TooDeep));
            }
            let found: Option<Resolved> = match &glob.target {
                Some(GlobTarget::Module(module)) => self.lookup_named(*module, name, depth + 1),
                Some(GlobTarget::Extern(path)) => glob_gives(path, name).then(|| {
                    let mut path: Vec<String> = path.clone();
                    path.push(name.to_owned());
                    Resolved::Extern(path)
                }),
                None => None,
            };
            match found {
                Some(Resolved::Missing(_)) => fallback = fallback.or(found),
                Some(_) => return found,
                None => {}
            }
        }
        fallback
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
        let mut globs = scopes.flat_map(|scope: ScopeId| self.reachable_globs(scope));
        let blind: Option<&Glob<'f>> = globs.find(|glob: &&Glob<'f>| match &glob.target {
            Some(GlobTarget::Module(module)) => self.other_file(*module).is_some(),
            Some(GlobTarget::Extern(path)) => !is_crate(&path[0]),
            None => true,
        });
        blind.map_or(Missing::Unknown, |glob: &Glob<'f>| {
            let mut text: String = "use ".to_owned();
            for (index, segment) in glob.entry.prefix.iter().enumerate() {
                if index > 0 || glob.entry.leading_colon {
                    text.push_str("::");
                }
                text.push_str(&segment.to_string());
            }
            text.push_str("::*");
            Missing::Glob(text)
        })
    }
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

/// Whether the glob `path::*` of a crate the table knows gives the type `name`.
fn glob_gives(path: &[String], name: &str) -> bool {
    let Some((krate, module)) = path.split_first() else {
        return false;
    };
    if !matches!(krate.as_str(), "std" | "core" | "alloc") {
        return table::CRATES.contains(&krate.as_str()) && table::crate_type(krate, name).is_some();
    }
    let module: Vec<&str> = module.iter().map(String::as_str).collect();
    match module.as_slice() {
        ["primitive"] => table::primitive(name).is_some(),
        ["prelude", ..] => table::in_prelude(name),
        ["io" | "fmt" | "thread"] => name == "Result",
        // `collections::hash_map` holds `HashMap` too.
        ["collections", _] => {
            table::std_module(name) == Some("collections") && table::std_type(&[], name).is_some()
        }
        module => {
            let module: String = module.join("::");
            (table::std_module(name) == Some(&module) || (name == "Weak" && module == "sync"))
                && table::std_type(&[], name).is_some()
        }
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
}
