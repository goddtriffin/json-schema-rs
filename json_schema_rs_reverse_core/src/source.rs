//! The source scanner (feature `source`): Rust source text, split into the items the run-time
//! reverse path needs, without a compiler.
//!
//! [`scan`] lexes the text once into token trees and walks them. Every `struct`, `enum` and
//! `union` is parsed on its own as a [`DeriveInput`], the same input the derive gets, so a syntax
//! error in one item leaves the others readable. The walk descends into inline `mod name { .. }`
//! blocks (a module scope) and `fn` bodies (a function scope, as `std::any::type_name` prints
//! it), and records `use` trees, `type` aliases, `impl ToJsonSchema for ..` heads and `const`s
//! with their scopes. Function bodies, `impl` blocks and expressions are never parsed; items
//! inside `impl` blocks, closures and macro calls are not seen. `cfg` and `cfg_attr` are recorded,
//! not read.
//!
//! Positions come from `proc-macro2`'s fallback lexer with `span-locations` (this feature turns
//! it on; the derive's own dependency edge never does). That lexer keeps every lexed text in a
//! thread-local map, so [`scan`] first calls `proc_macro2::extra::invalidate_current_thread_spans`:
//! the map holds one text however often the page re-scans. The cost is that every span lexed
//! earlier on the thread is dead after a scan, so read positions ([`SourceFile::diagnostic`])
//! before the next scan on the same thread.

use crate::depth::{SYNTAX_NESTING_LIMIT, surely_shallow, too_deep};
use proc_macro2::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};
use std::cell::Cell;
use std::fmt::Display;
use std::ops::Range;
use std::str::Utf8Error;
use syn::parse::Parser as _;
use syn::punctuated::Punctuated;
use syn::{
    Attribute, DeriveInput, ItemImpl, ItemType, ItemUse, Lit, Meta, Path, PathSegment, Token,
    UseTree,
};

/// The byte order mark a text may start with; positions are reported as if it were absent,
/// as editors count them, but byte ranges index the text as given.
const BYTE_ORDER_MARK: &str = "\u{feff}";

thread_local! {
    /// How many scans ran on this thread: a [`SourceFile`] whose spans a later scan killed
    /// refuses to turn them into positions.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// A place in the scanned text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineColumn {
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in characters (Unicode scalar values), as rustc prints it. A byte order
    /// mark is not counted.
    pub column: usize,
}

/// What a [`SourceDiagnostic`] is about. The scanner reports [`Syntax`](Self::Syntax) and
/// [`Encoding`](Self::Encoding); the other kinds are what the run-time path cannot do with a
/// readable file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticKind {
    /// The text is not valid Rust syntax (the lexer's or syn's error).
    Syntax,
    /// The bytes are not UTF-8.
    Encoding,
    /// A type that is neither in the file nor in the built-in table.
    UnknownType,
    /// A type in the file that does not derive `ToJsonSchema`.
    NoDerive,
    /// A type with a hand-written `impl ToJsonSchema`.
    HandWrittenImpl,
    /// `#[json_schema(schema_with = "path")]`: a Rust function computes the schema.
    SchemaFunction,
    /// `#[json_schema(transform = expr)]`: Rust code rewrites the schema.
    Transform,
    /// A macro that would have to be expanded.
    Macro,
    /// A type that depends on trait resolution (`T::Item`, `dyn Trait`, ...).
    TraitDependent,
    /// An array length or const argument that is not a literal.
    ConstExpr,
    /// A generic root type without type arguments.
    GenericRoot,
    /// Text, types or generic instantiation nested too deep to read.
    RecursionLimit,
    /// A `serde` or `json_schema` attribute, or a type under one, that is valid Rust but not one the derive
    /// accepts (an unknown key, a value of the wrong type, two keys that contradict): the derive's own compile
    /// error. A number that names no code of the derive reads as `JSRS05029` `invalid-attribute`.
    Attribute {
        /// The compile error's diagnostic code as a number, as in [`Generator`](DiagnosticKind::Generator).
        code: u16,
    },
    /// A `cfg_attr` whose condition does not hold with nothing set, so what it holds is not read.
    InactiveCfgAttr,
    /// The generator could not write the schema of a readable type (a keyword the target dialect
    /// does not have, two types with one `$id`): `code` is the generator error's diagnostic code
    /// as a number, its area times 1000 plus its number in the area (`5005` is `JSRS05005`), so
    /// the kind stays small. A number that names no generator code reads as
    /// `JSRS05004` `invalid-generated-schema`.
    Generator {
        /// The generator error's diagnostic code as a number (`5005` is `JSRS05005`).
        code: u16,
    },
}

/// A range of the scanned text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceSpan {
    /// Where it starts.
    pub start: LineColumn,
    /// Where it ends (exclusive).
    pub end: LineColumn,
    /// The same range as byte offsets into the scanned text (a byte order mark included).
    pub bytes: Range<usize>,
}

/// A problem with the scanned text, or with what was asked of it: WHAT and WHY in `message`, how
/// to fix it in `help`, and exactly WHERE in `span`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceDiagnostic {
    /// What kind of problem this is.
    pub kind: DiagnosticKind,
    /// What is wrong and why, in plain words.
    pub message: String,
    /// How to fix it, when there is something to say.
    pub help: Option<String>,
    /// Where the problem is. `None` when no place in the text is at fault: the requested root, or
    /// something the text lacks.
    pub span: Option<SourceSpan>,
}

/// `line:column: message (help)`, without the position when there is none.
impl std::fmt::Display for SourceDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(SourceSpan { start, .. }) = &self.span {
            write!(f, "{}:{}: ", start.line, start.column)?;
        }
        f.write_str(&self.message)?;
        if let Some(help) = &self.help {
            write!(f, " ({help})")?;
        }
        Ok(())
    }
}

/// The index of a [`Scope`] in [`SourceFile::scopes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScopeId(usize);

impl ScopeId {
    /// The file itself (the crate root, or the module the text is said to be).
    pub const ROOT: Self = Self(0);

    /// The index into [`SourceFile::scopes`].
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// What opens a [`Scope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    /// The file itself.
    Root,
    /// `mod name { .. }`, or `mod name;` (whose items are in another file: `inline` is false).
    Module {
        /// Whether the module's items are in this text.
        inline: bool,
    },
    /// The body of `fn name`: items in it are named `path::name::Item` by `type_name`, and see
    /// the items of the scopes around it.
    Function,
    /// A `{ .. }` block inside a function body (`let x = { .. };`, an `if` branch): it adds no
    /// segment to `type_name`, but its items shadow the function's and are seen only inside it.
    /// Closure and `async` blocks are not walked (`type_name` adds `{{closure}}` for them).
    Block,
}

/// A module, a function body or the file itself.
#[derive(Clone)]
pub struct Scope {
    /// The scope this one is in (`None` for the root).
    pub parent: Option<ScopeId>,
    /// What opens it.
    pub kind: ScopeKind,
    /// The module's or function's name (`None` for the root and blocks).
    pub name: Option<Ident>,
    /// Its `cfg` and `cfg_attr` attributes.
    pub cfgs: Vec<Attribute>,
    /// Whether a `cfg` leaves it out, with everything in it. The scanner reads no `cfg`, so it is
    /// false until the caller sets it.
    pub removed: bool,
    /// A module's `pub` ([`Visibility::Private`] for the root, function bodies and blocks).
    pub vis: Visibility,
}

/// Who may name an item, a module or a `use` from outside the module it is in, as its `pub`
/// says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Visibility {
    /// No `pub`, `pub(self)` or `pub(in self)`: its module and the modules inside it.
    #[default]
    Private,
    /// `pub(super)` or `pub(in super)`: the module around its module, and the modules inside that.
    Super,
    /// `pub`, `pub(crate)` or any other `pub(in path)`, which is read as the whole crate.
    Public,
}

impl Visibility {
    /// The visibility `vis` says.
    #[must_use]
    pub fn of(vis: &syn::Visibility) -> Self {
        match vis {
            syn::Visibility::Public(_) => Self::Public,
            syn::Visibility::Inherited => Self::Private,
            syn::Visibility::Restricted(restricted) => {
                if restricted.path.is_ident("self") {
                    Self::Private
                } else if restricted.path.is_ident("super") {
                    Self::Super
                } else {
                    Self::Public
                }
            }
        }
    }

    /// The visibility the tokens before the keyword at `keyword` say (`pub`, `pub(..)`).
    fn before(tokens: &[TokenTree], keyword: usize) -> Self {
        let restriction: Option<&Group> = match keyword.checked_sub(1).map(|at| &tokens[at]) {
            Some(TokenTree::Group(group))
                if group.delimiter() == Delimiter::Parenthesis
                    && keyword >= 2
                    && is_ident(tokens.get(keyword - 2), "pub") =>
            {
                Some(group)
            }
            Some(token) if is_ident(Some(token), "pub") => return Self::Public,
            _ => return Self::Private,
        };
        let words: Vec<String> = restriction.map_or_default(|group: &Group| {
            group
                .stream()
                .into_iter()
                .map(|token| token.to_string())
                .collect()
        });
        match words
            .iter()
            .map(String::as_str)
            .collect::<Vec<&str>>()
            .as_slice()
        {
            ["self"] | ["in", "self"] => Self::Private,
            ["super"] | ["in", "super"] => Self::Super,
            _ => Self::Public,
        }
    }
}

/// A `struct`, `enum` or `union`.
#[derive(Clone)]
pub struct SourceItem {
    /// Where it is declared.
    pub scope: ScopeId,
    /// The item, as the derive would get it.
    pub input: DeriveInput,
    /// Whether it derives `ToJsonSchema` (any path ending in `ToJsonSchema`).
    pub derives: bool,
}

/// `type Name<..> = Type;`.
#[derive(Clone)]
pub struct TypeAlias {
    /// Where it is declared.
    pub scope: ScopeId,
    /// The alias.
    pub item: ItemType,
}

/// What one `use` path brings into scope.
#[derive(Debug, Clone)]
pub enum UseTarget {
    /// `prefix::name` or `prefix::name as rename` (`prefix::{self}` names the prefix's last
    /// segment).
    Name {
        /// The imported name.
        name: Ident,
        /// The name it is used by in the scope, when renamed (`_` included).
        rename: Option<Ident>,
    },
    /// `prefix::*`.
    Glob {
        /// The `*`.
        span: Span,
    },
}

/// One path of a `use` item (a `use` with braces yields one per leaf).
#[derive(Clone)]
pub struct UseEntry {
    /// Where the `use` is.
    pub scope: ScopeId,
    /// Whether the path starts with `::`.
    pub leading_colon: bool,
    /// The segments before the imported name or glob, as written (`crate`, `self`, `super`
    /// included).
    pub prefix: Vec<Ident>,
    /// What it imports.
    pub target: UseTarget,
    /// The `cfg` and `cfg_attr` attributes of the `use`.
    pub cfgs: Vec<Attribute>,
    /// The `use`'s `pub`, which says who may name what it imports through this module.
    pub vis: Visibility,
}

/// Which of the library's traits an `impl` head implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImplTrait {
    /// `ToJsonSchema`.
    ToJsonSchema,
    /// `ToJsonSchemaKey`.
    ToJsonSchemaKey,
}

/// `impl<..> ToJsonSchema for Type { .. }` (or `ToJsonSchemaKey`): a hand-written impl, which
/// only compiled code can run.
#[derive(Clone)]
pub struct ImplHead {
    /// Where it is.
    pub scope: ScopeId,
    /// The trait.
    pub trait_: ImplTrait,
    /// The head, parsed with an empty body (the body is never read) and no attributes but `cfg`
    /// and `cfg_attr`.
    pub item: ItemImpl,
}

/// `const NAME: Type = value;`.
#[derive(Clone)]
pub struct ConstItem {
    /// Where it is declared.
    pub scope: ScopeId,
    /// Its name.
    pub ident: Ident,
    /// The value, when it is an integer or byte literal (`3`, `3usize`, `0x10`, `b'a'`).
    pub value: Option<u128>,
    /// Its `cfg` and `cfg_attr` attributes.
    pub cfgs: Vec<Attribute>,
}

/// A scanned text: its items, scopes and imports, in source order, and the problems found.
pub struct SourceFile {
    /// Every scope; [`ScopeId::ROOT`] first.
    pub scopes: Vec<Scope>,
    /// Every `struct`, `enum` and `union` that parsed, derived or not.
    pub items: Vec<SourceItem>,
    /// Every `type` alias.
    pub aliases: Vec<TypeAlias>,
    /// Every `use` path.
    pub uses: Vec<UseEntry>,
    /// Every `impl ToJsonSchema` / `impl ToJsonSchemaKey` head.
    pub impls: Vec<ImplHead>,
    /// Every `const` item.
    pub consts: Vec<ConstItem>,
    /// Syntax and encoding problems. An item with a syntax error is left out of `items`.
    pub diagnostics: Vec<SourceDiagnostic>,
    /// Length of the byte order mark the text started with (0 or 3).
    bom: usize,
    /// The scan that made this file (see [`GENERATION`]).
    generation: u64,
}

impl SourceFile {
    /// An empty scan result for a text starting with `bom` bytes of byte order mark.
    fn new(bom: usize, generation: u64) -> Self {
        Self {
            scopes: vec![Scope {
                parent: None,
                kind: ScopeKind::Root,
                name: None,
                cfgs: Vec::new(),
                removed: false,
                vis: Visibility::Private,
            }],
            items: Vec::new(),
            aliases: Vec::new(),
            uses: Vec::new(),
            impls: Vec::new(),
            consts: Vec::new(),
            diagnostics: Vec::new(),
            bom,
            generation,
        }
    }

    /// The scope `id`.
    ///
    /// # Panics
    ///
    /// When `id` is not one of this file's scopes.
    #[must_use]
    pub fn scope(&self, id: ScopeId) -> &Scope {
        &self.scopes[id.0]
    }

    /// The id of the scope at `index` in [`scopes`](Self::scopes), if there is one.
    #[must_use]
    pub fn scope_id(&self, index: usize) -> Option<ScopeId> {
        (index < self.scopes.len()).then_some(ScopeId(index))
    }

    /// The names of `id` and the scopes around it, outermost first (empty for the root):
    /// `a::f` for a function `f` in module `a`.
    #[must_use]
    pub fn scope_path(&self, id: ScopeId) -> Vec<&Ident> {
        let mut path: Vec<&Ident> = Vec::new();
        let mut at: Option<ScopeId> = Some(id);
        while let Some(scope) = at.map(|id: ScopeId| &self.scopes[id.0]) {
            path.extend(scope.name.as_ref());
            at = scope.parent;
        }
        path.reverse();
        path
    }

    /// Whether an item declared in `item_scope` can be named without a path from `scope`:
    /// it is `scope`, or a scope a function body in it sees (a function sees the items of the
    /// scopes around it, up to the first module).
    #[must_use]
    pub fn is_visible_from(&self, item_scope: ScopeId, scope: ScopeId) -> bool {
        let mut at: Option<ScopeId> = Some(scope);
        while let Some(id) = at {
            if id == item_scope {
                return true;
            }
            let current: &Scope = &self.scopes[id.0];
            at = match current.kind {
                ScopeKind::Function | ScopeKind::Block => current.parent,
                ScopeKind::Root | ScopeKind::Module { .. } => None,
            };
        }
        false
    }

    /// Where `span` (a span of this scan's tokens or of syn values parsed from them) starts and
    /// ends. `None` for a call-site span, which is no place in the text.
    ///
    /// # Panics
    ///
    /// When another scan ran on this thread since this file's: its spans are dead then.
    #[must_use]
    pub fn position(&self, span: Span) -> Option<SourceSpan> {
        assert_eq!(
            GENERATION.get(),
            self.generation,
            "a SourceFile's positions are read after a later scan on the same thread"
        );
        (!is_call_site(span)).then(|| locate(span, self.bom))
    }

    /// A diagnostic at `span` (a span of this scan's tokens or of syn values parsed from them).
    /// A call-site span gives a diagnostic without a position.
    ///
    /// # Panics
    ///
    /// When another scan ran on this thread since this file's: its spans are dead then.
    #[must_use]
    pub fn diagnostic(
        &self,
        kind: DiagnosticKind,
        span: Span,
        message: String,
        help: Option<String>,
    ) -> SourceDiagnostic {
        SourceDiagnostic {
            kind,
            message,
            help,
            span: self.position(span),
        }
    }
}

/// The place of `span`, in a text that started with `bom` bytes of byte
/// order mark (stripped before lexing).
fn locate(span: Span, bom: usize) -> SourceSpan {
    let bytes: Range<usize> = span.byte_range();
    let start: proc_macro2::LineColumn = span.start();
    let end: proc_macro2::LineColumn = span.end();
    SourceSpan {
        start: LineColumn {
            line: start.line.max(1),
            column: start.column + 1,
        },
        end: LineColumn {
            line: end.line.max(1),
            column: end.column + 1,
        },
        bytes: bytes.start + bom..bytes.end + bom,
    }
}

/// Whether `span` is the call site (syn's span for "unexpected end of input"), not a token.
fn is_call_site(span: Span) -> bool {
    span.byte_range() == (0..0)
}

/// `bytes` as the text to [`scan`].
///
/// # Errors
///
/// The [`DiagnosticKind::Encoding`] diagnostic at the first byte that is not UTF-8.
pub fn decode(bytes: &[u8]) -> Result<&str, SourceDiagnostic> {
    std::str::from_utf8(bytes).map_err(|error: Utf8Error| {
        let at: usize = error.valid_up_to();
        let len: usize = error.error_len().unwrap_or(bytes.len() - at);
        // The prefix is valid UTF-8 by the error's own word.
        let before: &str = std::str::from_utf8(&bytes[..at]).unwrap_or_default();
        let before: &str = before.strip_prefix(BYTE_ORDER_MARK).unwrap_or(before);
        let start: LineColumn = position_at(before, before.len());
        SourceDiagnostic {
            kind: DiagnosticKind::Encoding,
            message: format!(
                "the text is not UTF-8: byte 0x{:02x} here is not part of a UTF-8 character, and \
                 Rust source must be UTF-8",
                bytes[at]
            ),
            help: Some("save the file as UTF-8".to_owned()),
            span: Some(SourceSpan {
                start,
                end: LineColumn {
                    line: start.line,
                    column: start.column + 1,
                },
                bytes: at..at + len,
            }),
        }
    })
}

/// Starts a new scan on this thread: kills the spans of the earlier ones (see the module doc).
fn next_generation() -> u64 {
    proc_macro2::extra::invalidate_current_thread_spans();
    let generation: u64 = GENERATION.get() + 1;
    GENERATION.set(generation);
    generation
}

/// Scans Rust source text (a leading byte order mark is skipped) into its items, scopes,
/// imports and problems. Never fails: an unreadable item is a diagnostic, and text that does
/// not lex (an unclosed `{`, an unterminated string) is one diagnostic and no items.
///
/// Every span lexed earlier on this thread is dead afterwards (see the module doc).
#[must_use]
pub fn scan(text: &str) -> SourceFile {
    let bom: usize = if text.starts_with(BYTE_ORDER_MARK) {
        BYTE_ORDER_MARK.len()
    } else {
        0
    };
    let body: &str = &text[bom..];
    let mut file: SourceFile = SourceFile::new(bom, next_generation());
    match body.parse::<TokenStream>() {
        Ok(stream) => Scanner {
            file: &mut file,
            surely_shallow: surely_shallow(body),
            carriage_returns: body.contains("\r\n"),
        }
        .run(stream),
        Err(error) => {
            let diagnostic: SourceDiagnostic = lex_diagnostic(body, bom, error.span());
            file.diagnostics.push(diagnostic);
        }
    }
    file
}

/// One level of token trees being walked.
struct Frame {
    /// The scope the tokens are in.
    scope: ScopeId,
    /// The tokens; consumed items are replaced by [`placeholder`]s.
    tokens: Vec<TokenTree>,
    /// The next token to look at.
    at: usize,
}

/// A token left where an item was taken out: a `;`, which no lookback walks past.
fn placeholder() -> TokenTree {
    TokenTree::Punct(Punct::new(';', Spacing::Alone))
}

/// How the walk ends the tokens of an item.
#[derive(Clone, Copy)]
enum Stop {
    /// Also at `fn`, `impl`, `use`, `type` and `const`: the item is a `struct`, `enum` or
    /// `union` head, which none of them can appear in outside brackets.
    Header,
    /// Only at a token that can start no part of a type, signature or expression (an `fn` head
    /// can return `impl Trait + use<'a>` or `*const T`, a `const` can hold an `fn` type).
    Loose,
}

/// Where an item's tokens end.
#[derive(Clone, Copy)]
enum End {
    /// At this `;` (inclusive).
    Semicolon(usize),
    /// At this `{ .. }` group (inclusive).
    Brace(usize),
    /// Before this token: another item starts there, or the tokens ran out.
    Cut(usize),
}

impl End {
    /// The exclusive end index.
    const fn after(self) -> usize {
        match self {
            Self::Semicolon(at) | Self::Brace(at) => at + 1,
            Self::Cut(at) => at,
        }
    }
}

/// Whether `token` is the identifier `word`.
fn is_ident(token: Option<&TokenTree>, word: &str) -> bool {
    matches!(token, Some(TokenTree::Ident(ident)) if ident == word)
}

/// Whether `token` is the punctuation `ch`.
fn is_punct(token: Option<&TokenTree>, ch: char) -> bool {
    matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == ch)
}

/// Whether `token` is a `{ .. }` group.
fn is_brace(token: Option<&TokenTree>) -> bool {
    matches!(token, Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace)
}

/// Whether `token` starts another item, so the item before it is cut short there (a lifetime's
/// name, as in `'static`, is checked by the caller).
fn starts_item(token: &TokenTree, stop: Stop) -> bool {
    match token {
        TokenTree::Ident(ident) => {
            ["struct", "enum", "mod", "trait", "pub", "static", "let"]
                .iter()
                .any(|word: &&str| ident == word)
                || matches!(stop, Stop::Header)
                    && ["fn", "impl", "use", "type", "const"]
                        .iter()
                        .any(|word: &&str| ident == word)
        }
        TokenTree::Punct(punct) => punct.as_char() == '#',
        TokenTree::Group(_) | TokenTree::Literal(_) => false,
    }
}

/// The end of the item whose tokens continue at `from`: the first `;`, or `{ .. }` when it is the
/// item's body (`body`; a `use` group or a `const` value's struct literal is not), outside angle
/// brackets, or the start of another item. Angle brackets are tracked for heads only: in a
/// `const` value `<` compares, and a `use` or `type` has no `;` inside them.
fn item_end(tokens: &[TokenTree], from: usize, stop: Stop, body: bool) -> End {
    let track_angles: bool = body;
    let mut depth: usize = 0;
    let mut previous_joint: Option<char> = None;
    for (index, token) in tokens.iter().enumerate().skip(from) {
        let mut joint: Option<char> = None;
        match token {
            TokenTree::Punct(punct) => {
                let ch: char = punct.as_char();
                match ch {
                    ';' if depth == 0 => return End::Semicolon(index),
                    '<' if track_angles => depth += 1,
                    // `->` and `=>` are not closing brackets.
                    '>' if track_angles && !matches!(previous_joint, Some('-' | '=')) => {
                        depth = depth.saturating_sub(1);
                    }
                    _ => {}
                }
                if punct.spacing() == Spacing::Joint {
                    joint = Some(ch);
                }
            }
            TokenTree::Group(group)
                if body && depth == 0 && group.delimiter() == Delimiter::Brace =>
            {
                return End::Brace(index);
            }
            _ => {}
        }
        let lifetime: bool = previous_joint == Some('\'');
        if depth == 0 && !lifetime && starts_item(token, stop) {
            return End::Cut(index);
        }
        previous_joint = joint;
    }
    End::Cut(tokens.len())
}

/// Where the outer attributes and visibility before the keyword at `keyword` start.
fn attributes_start(tokens: &[TokenTree], keyword: usize) -> usize {
    let mut start: usize = keyword;
    // `pub`, `pub(crate)`, `pub(in path)`.
    if start >= 2
        && matches!(&tokens[start - 1], TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis)
        && is_ident(tokens.get(start - 2), "pub")
    {
        start -= 2;
    } else if start >= 1 && is_ident(tokens.get(start - 1), "pub") {
        start -= 1;
    }
    // `#[..]`, doc comments included (inner `#![..]` has a `!` between and stops the walk).
    while start >= 2
        && matches!(&tokens[start - 1], TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket)
        && is_punct(tokens.get(start - 2), '#')
    {
        start -= 2;
    }
    start
}

/// Whether the `{ .. }` group at `at` is the body of a macro call (`name! { .. }`) or definition
/// (`macro_rules! name { .. }`): its tokens are the macro's, not items of the file.
fn is_macro_body(tokens: &[TokenTree], at: usize) -> bool {
    let before = |count: usize| {
        at.checked_sub(count)
            .and_then(|index: usize| tokens.get(index))
    };
    is_punct(before(1), '!') || is_punct(before(2), '!') && is_ident(before(3), "macro_rules")
}

/// Whether `tokens`, groups included, hold the identifier `word`. Walks without recursion.
fn mentions(tokens: &[TokenTree], word: &str) -> bool {
    let mut groups: Vec<TokenStream> = Vec::new();
    let found = |token: &TokenTree, groups: &mut Vec<TokenStream>| -> bool {
        match token {
            TokenTree::Ident(ident) => ident == word,
            TokenTree::Group(group) => {
                groups.push(group.stream());
                false
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => false,
        }
    };
    if tokens
        .iter()
        .any(|token: &TokenTree| found(token, &mut groups))
    {
        return true;
    }
    while let Some(stream) = groups.pop() {
        for token in stream {
            if found(&token, &mut groups) {
                return true;
            }
        }
    }
    false
}

/// The tokens of `text`, which is valid Rust.
fn quote_free(text: &str) -> TokenStream {
    text.parse().unwrap_or_default()
}

/// Whether `token` is the `[..]` of a `#[cfg(..)]` or `#[cfg_attr(..)]`.
fn is_cfg(token: &TokenTree) -> bool {
    let TokenTree::Group(group) = token else {
        return false;
    };
    let first: Option<TokenTree> = group.stream().into_iter().next();
    is_ident(first.as_ref(), "cfg") || is_ident(first.as_ref(), "cfg_attr")
}

/// Whether `attrs` derive `ToJsonSchema` (any path ending in it, as the derive's golden counts).
#[must_use]
pub fn derives_to_json_schema(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|attr: &Attribute| derive_lists_to_json_schema(&attr.meta))
}

/// Whether `meta` is a `derive` that lists `ToJsonSchema`.
#[must_use]
pub fn derive_lists_to_json_schema(meta: &Meta) -> bool {
    meta.path().is_ident("derive")
        && matches!(meta, Meta::List(list) if list
        .parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)
        .is_ok_and(|paths: Punctuated<Path, Token![,]>| {
            paths.iter().any(|path: &Path| {
                path.segments
                    .last()
                    .is_some_and(|segment: &PathSegment| segment.ident == "ToJsonSchema")
            })
        }))
}

/// An item in an error message: "struct `Name`".
struct Named {
    /// What it is.
    keyword: &'static str,
    /// Its name, when it has one.
    name: Option<Ident>,
}

impl Display for Named {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.keyword)?;
        match &self.name {
            Some(name) => write!(f, " `{name}`"),
            None => Ok(()),
        }
    }
}

/// The walk over one file's token trees.
struct Scanner<'f> {
    /// The result being filled.
    file: &'f mut SourceFile,
    /// Whether no item of the text needs its nesting measured.
    surely_shallow: bool,
    /// Whether a line of the text ends with `\r\n`.
    carriage_returns: bool,
}

impl Scanner<'_> {
    /// Walks `stream` (the whole file) depth first, in source order, with an explicit stack so
    /// deeply nested modules and functions cannot overflow the call stack.
    fn run(&mut self, stream: TokenStream) {
        let mut stack: Vec<Frame> = vec![Frame {
            scope: ScopeId::ROOT,
            tokens: stream.into_iter().collect(),
            at: 0,
        }];
        while let Some(frame) = stack.last_mut() {
            if frame.at >= frame.tokens.len() {
                stack.pop();
                continue;
            }
            if let Some(child) = self.step(frame) {
                stack.push(child);
            }
        }
    }

    /// Looks at the token at `frame.at`: records the item it starts, if any, and moves past it.
    /// Returns the frame of a module or function body to walk next.
    fn step(&mut self, frame: &mut Frame) -> Option<Frame> {
        let at: usize = frame.at;
        let keyword: &Ident = match &frame.tokens[at] {
            TokenTree::Ident(keyword) => keyword,
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                return self.block(frame);
            }
            _ => {
                frame.at += 1;
                return None;
            }
        };
        let next: Option<&TokenTree> = frame.tokens.get(at + 1);
        let named: bool = matches!(next, Some(TokenTree::Ident(_)));
        if (keyword == "struct" || keyword == "enum") && named
            || keyword == "union"
                && named
                && matches!(
                    frame.tokens.get(at + 2),
                    Some(TokenTree::Punct(punct)) if punct.as_char() == '<'
                )
            || keyword == "union" && named && is_brace(frame.tokens.get(at + 2))
            || keyword == "union" && named && is_ident(frame.tokens.get(at + 2), "where")
        {
            self.data_item(frame);
            None
        } else if keyword == "mod" && named {
            self.module(frame)
        } else if keyword == "fn" && named {
            self.function(frame)
        } else if keyword == "use" {
            self.use_item(frame);
            None
        } else if keyword == "type" && named {
            self.alias(frame);
            None
        } else if keyword == "impl" {
            self.impl_head(frame);
            None
        } else if keyword == "const"
            && named
            && !["fn", "unsafe", "async", "extern"]
                .iter()
                .any(|word: &&str| is_ident(next, word))
            // `*const T` and `&raw const place` are types and expressions, not items.
            && !(at > 0 && (is_punct(frame.tokens.get(at - 1), '*') || is_ident(frame.tokens.get(at - 1), "raw")))
        {
            self.const_item(frame);
            None
        } else {
            frame.at += 1;
            None
        }
    }

    /// Takes the tokens `range` out of `frame` (leaving placeholders) as a stream, with the line
    /// ends of its literals as rustc reads them.
    fn take(&self, frame: &mut Frame, range: Range<usize>) -> TokenStream {
        let tokens = frame.tokens[range]
            .iter_mut()
            .map(|token: &mut TokenTree| std::mem::replace(token, placeholder()));
        if self.carriage_returns {
            tokens.map(without_carriage_returns).collect()
        } else {
            tokens.collect()
        }
    }

    /// The span to report a syn error at: its own, or (for "unexpected end of input", which has
    /// none) the item's last token.
    fn error_span(error: &syn::Error, last: Span) -> Span {
        let span: Span = error.span();
        if is_call_site(span) { last } else { span }
    }

    /// Records each error of `error` (a syntax error in `what`) as a diagnostic.
    fn syntax_errors(&mut self, error: syn::Error, what: impl Display, last: Span) {
        for error in error {
            let span: Span = Self::error_span(&error, last);
            let diagnostic: SourceDiagnostic = self.file.diagnostic(
                DiagnosticKind::Syntax,
                span,
                format!("{what} is not valid Rust syntax: {error}"),
                Some("fix the syntax here; the file's other items are still read".to_owned()),
            );
            self.file.diagnostics.push(diagnostic);
        }
    }

    /// Whether the tokens `range` of `frame` (`what`) nest few enough levels to be parsed. Reports
    /// the first one too deep.
    fn shallow(
        &mut self,
        frame: &Frame,
        range: Range<usize>,
        what: impl Display,
        path: bool,
    ) -> bool {
        if self.surely_shallow {
            return true;
        }
        let Some(span) = too_deep(&frame.tokens[range], path) else {
            return true;
        };
        let diagnostic: SourceDiagnostic = self.file.diagnostic(
            DiagnosticKind::RecursionLimit,
            span,
            format!(
                "{what} is not read: it nests more than {SYNTAX_NESTING_LIMIT} levels deep here \
                 (brackets, generic arguments and operators in a row each count)"
            ),
            Some("give the inner part its own name, as a struct or a `type`".to_owned()),
        );
        self.file.diagnostics.push(diagnostic);
        false
    }

    /// The `cfg` and `cfg_attr` attributes of the item or block at `at` of `frame`.
    fn cfgs(&mut self, frame: &Frame, at: usize) -> Vec<Attribute> {
        // `async`, `unsafe`, `extern "C"` and the like stand between the attributes and `fn`.
        let mut keyword: usize = at;
        while let Some(before) = keyword.checked_sub(1) {
            let qualifies: bool = match &frame.tokens[before] {
                TokenTree::Ident(ident) => {
                    ["async", "const", "default", "extern", "safe", "unsafe"]
                        .iter()
                        .any(|word: &&str| ident == word)
                }
                TokenTree::Literal(_) => {
                    before > 0 && is_ident(frame.tokens.get(before - 1), "extern")
                }
                _ => false,
            };
            if !qualifies {
                break;
            }
            keyword = before;
        }
        let mut cfgs: Vec<Attribute> = Vec::new();
        let start: usize = attributes_start(&frame.tokens, keyword);
        for pound in (start..keyword).step_by(2) {
            if !is_punct(frame.tokens.get(pound), '#') {
                break;
            }
            if !is_cfg(&frame.tokens[pound + 1])
                || !self.shallow(frame, pound..pound + 2, "this attribute", false)
            {
                continue;
            }
            let tokens: TokenStream = frame.tokens[pound..pound + 2].iter().cloned().collect();
            match Attribute::parse_outer.parse2(tokens) {
                Ok(attributes) => cfgs.extend(attributes),
                Err(error) => {
                    let last: Span = frame.tokens[pound + 1].span();
                    self.syntax_errors(error, "this attribute", last);
                }
            }
        }
        cfgs
    }

    /// The identifier at `index` of `frame`, kept for an error message about its `keyword`.
    fn named(keyword: &'static str, frame: &Frame, index: usize) -> Named {
        let name: Option<Ident> = match frame.tokens.get(index) {
            Some(TokenTree::Ident(ident)) => Some(ident.clone()),
            _ => None,
        };
        Named { keyword, name }
    }

    /// The span of the last token before `end`.
    fn last_span(frame: &Frame, end: usize) -> Span {
        frame.tokens[end.saturating_sub(1).max(frame.at)].span()
    }

    /// A `struct`, `enum` or `union` at `frame.at`.
    fn data_item(&mut self, frame: &mut Frame) {
        let at: usize = frame.at;
        let start: usize = attributes_start(&frame.tokens, at);
        let end: usize = item_end(&frame.tokens, at + 2, Stop::Header, true).after();
        let keyword: &'static str = match &frame.tokens[at] {
            TokenTree::Ident(ident) if ident == "enum" => "enum",
            TokenTree::Ident(ident) if ident == "union" => "union",
            _ => "struct",
        };
        let what: Named = Self::named(keyword, frame, at + 1);
        let last: Span = Self::last_span(frame, end);
        frame.at = end;
        if !mentions(&frame.tokens[start..at], "ToJsonSchema")
            && !self.surely_shallow
            && too_deep(&frame.tokens[start..end], false).is_some()
            && let Some(stream) = Self::outline(frame, start, at, keyword)
        {
            // A type that does not derive is read only for its name: what a derived type says
            // about using it needs no more, and a root that never reaches it is fine.
            if let Ok(input) = syn::parse2::<DeriveInput>(stream) {
                self.file.items.push(SourceItem {
                    scope: frame.scope,
                    input,
                    derives: false,
                });
            }
            return;
        }
        if !self.shallow(frame, start..end, &what, false) {
            return;
        }
        let stream: TokenStream = self.take(frame, start..end);
        match syn::parse2::<DeriveInput>(stream) {
            Ok(input) => {
                let derives: bool = derives_to_json_schema(&input.attrs);
                self.file.items.push(SourceItem {
                    scope: frame.scope,
                    input,
                    derives,
                });
            }
            Err(error) => self.syntax_errors(error, &what, last),
        }
    }

    /// The `struct`, `enum` or `union` at `at` of `frame` (its attributes from `start`) with only
    /// its `cfg` attributes, visibility and name. `None` when a `cfg` nests too deep to read.
    fn outline(frame: &Frame, start: usize, at: usize, keyword: &str) -> Option<TokenStream> {
        let mut tokens: Vec<TokenTree> = Vec::new();
        let mut pound: usize = start;
        while pound + 1 < at && is_punct(frame.tokens.get(pound), '#') {
            if is_cfg(&frame.tokens[pound + 1]) {
                if too_deep(&frame.tokens[pound..pound + 2], false).is_some() {
                    return None;
                }
                tokens.extend(frame.tokens[pound..pound + 2].iter().cloned());
            }
            pound += 2;
        }
        tokens.extend(frame.tokens[pound..at].iter().cloned());
        let name: &TokenTree = frame.tokens.get(at + 1)?;
        let rest: TokenStream = match keyword {
            "struct" => quote_free(";"),
            _ => quote_free("{}"),
        };
        let mut stream: TokenStream = tokens.into_iter().collect();
        stream.extend([
            TokenTree::Ident(Ident::new(keyword, name.span())),
            name.clone(),
        ]);
        stream.extend(rest);
        Some(stream)
    }

    /// Adds a scope named `name` inside `parent`.
    fn new_scope(
        &mut self,
        parent: ScopeId,
        kind: ScopeKind,
        name: &TokenTree,
        cfgs: Vec<Attribute>,
        vis: Visibility,
    ) -> ScopeId {
        let id: ScopeId = ScopeId(self.file.scopes.len());
        let TokenTree::Ident(name) = name else {
            unreachable!("scopes are named by identifiers")
        };
        self.file.scopes.push(Scope {
            parent: Some(parent),
            kind,
            name: Some(name.clone()),
            cfgs,
            removed: false,
            vis,
        });
        id
    }

    /// A frame walking the `{ .. }` group at `index` of `frame` (taken out of it), in `scope`.
    fn body_frame(frame: &mut Frame, index: usize, scope: ScopeId) -> Frame {
        let TokenTree::Group(group) = std::mem::replace(&mut frame.tokens[index], placeholder())
        else {
            unreachable!("a body is a group")
        };
        let stream: TokenStream = take_stream(group);
        Frame {
            scope,
            tokens: stream.into_iter().collect(),
            at: 0,
        }
    }

    /// The `{ .. }` group at `frame.at`: walked as a block scope when `frame` is a function
    /// body or a block in one and the group is not a closure's, `async` block's or macro's body.
    fn block(&mut self, frame: &mut Frame) -> Option<Frame> {
        let at: usize = frame.at;
        frame.at += 1;
        let in_function: bool = matches!(
            self.file.scopes[frame.scope.0].kind,
            ScopeKind::Function | ScopeKind::Block
        );
        let previous: Option<&TokenTree> =
            at.checked_sub(1).and_then(|index| frame.tokens.get(index));
        if !in_function
            || is_punct(previous, '|')
            || is_ident(previous, "move")
            || is_ident(previous, "async")
            || is_macro_body(&frame.tokens, at)
        {
            return None;
        }
        let cfgs: Vec<Attribute> = self.cfgs(frame, at);
        let id: ScopeId = ScopeId(self.file.scopes.len());
        self.file.scopes.push(Scope {
            parent: Some(frame.scope),
            kind: ScopeKind::Block,
            name: None,
            cfgs,
            removed: false,
            vis: Visibility::Private,
        });
        Some(Self::body_frame(frame, at, id))
    }

    /// `mod name { .. }` or `mod name;` at `frame.at`.
    fn module(&mut self, frame: &mut Frame) -> Option<Frame> {
        let at: usize = frame.at;
        let inline: bool = is_brace(frame.tokens.get(at + 2));
        let cfgs: Vec<Attribute> = self.cfgs(frame, at);
        let vis: Visibility = Visibility::before(&frame.tokens, at);
        let scope: ScopeId = self.new_scope(
            frame.scope,
            ScopeKind::Module { inline },
            &frame.tokens[at + 1],
            cfgs,
            vis,
        );
        if inline {
            frame.at = at + 3;
            Some(Self::body_frame(frame, at + 2, scope))
        } else {
            frame.at = at + 2;
            None
        }
    }

    /// `fn name ..` at `frame.at`: its body, if it has one, is walked as a function scope.
    fn function(&mut self, frame: &mut Frame) -> Option<Frame> {
        let at: usize = frame.at;
        match item_end(&frame.tokens, at + 2, Stop::Loose, true) {
            End::Brace(body) => {
                let cfgs: Vec<Attribute> = self.cfgs(frame, at);
                let scope: ScopeId = self.new_scope(
                    frame.scope,
                    ScopeKind::Function,
                    &frame.tokens[at + 1],
                    cfgs,
                    Visibility::Private,
                );
                frame.at = body + 1;
                Some(Self::body_frame(frame, body, scope))
            }
            end @ (End::Semicolon(_) | End::Cut(_)) => {
                frame.at = end.after();
                None
            }
        }
    }

    /// `use ..;` at `frame.at`.
    fn use_item(&mut self, frame: &mut Frame) {
        let at: usize = frame.at;
        let end: usize = item_end(&frame.tokens, at + 1, Stop::Loose, false).after();
        let last: Span = Self::last_span(frame, end);
        frame.at = end;
        if !self.shallow(frame, at..end, "this `use`", true) {
            return;
        }
        let cfgs: Vec<Attribute> = self.cfgs(frame, at);
        let vis: Visibility = Visibility::before(&frame.tokens, at);
        let stream: TokenStream = self.take(frame, at..end);
        match syn::parse2::<ItemUse>(stream) {
            Ok(item) => {
                let first: usize = self.file.uses.len();
                let mut prefix: Vec<Ident> = Vec::new();
                self.use_tree(
                    &item.tree,
                    &mut prefix,
                    frame.scope,
                    item.leading_colon.is_some(),
                );
                for entry in &mut self.file.uses[first..] {
                    entry.cfgs.clone_from(&cfgs);
                    entry.vis = vis;
                }
            }
            Err(error) => self.syntax_errors(error, "this `use`", last),
        }
    }

    /// Records the leaves of `tree` under `prefix`.
    fn use_tree(
        &mut self,
        tree: &UseTree,
        prefix: &mut Vec<Ident>,
        scope: ScopeId,
        leading_colon: bool,
    ) {
        let (name, rename): (&Ident, Option<&Ident>) = match tree {
            UseTree::Path(path) => {
                prefix.push(path.ident.clone());
                self.use_tree(&path.tree, prefix, scope, leading_colon);
                prefix.pop();
                return;
            }
            UseTree::Group(group) => {
                for tree in &group.items {
                    self.use_tree(tree, prefix, scope, leading_colon);
                }
                return;
            }
            UseTree::Glob(glob) => {
                self.file.uses.push(UseEntry {
                    scope,
                    leading_colon,
                    prefix: prefix.clone(),
                    target: UseTarget::Glob {
                        span: glob.star_token.span,
                    },
                    cfgs: Vec::new(),
                    vis: Visibility::Private,
                });
                return;
            }
            UseTree::Name(name) => (&name.ident, None),
            UseTree::Rename(rename) => (&rename.ident, Some(&rename.rename)),
        };
        // `prefix::{self}` imports the prefix's last segment.
        let (name, prefix): (Ident, &[Ident]) = match prefix.split_last() {
            Some((last, before)) if name == "self" => (last.clone(), before),
            _ => (name.clone(), prefix.as_slice()),
        };
        self.file.uses.push(UseEntry {
            scope,
            leading_colon,
            prefix: prefix.to_vec(),
            target: UseTarget::Name {
                name,
                rename: rename.cloned(),
            },
            cfgs: Vec::new(),
            vis: Visibility::Private,
        });
    }

    /// `type Name = ..;` at `frame.at`.
    fn alias(&mut self, frame: &mut Frame) {
        let at: usize = frame.at;
        let start: usize = attributes_start(&frame.tokens, at);
        let end: usize = item_end(&frame.tokens, at + 2, Stop::Loose, false).after();
        let what: Named = Self::named("type alias", frame, at + 1);
        let last: Span = Self::last_span(frame, end);
        frame.at = end;
        if !self.shallow(frame, start..end, &what, false) {
            return;
        }
        let stream: TokenStream = self.take(frame, start..end);
        match syn::parse2::<ItemType>(stream) {
            Ok(item) => self.file.aliases.push(TypeAlias {
                scope: frame.scope,
                item,
            }),
            Err(error) => self.syntax_errors(error, &what, last),
        }
    }

    /// `impl ..` at `frame.at`: the head is parsed (with an empty body) when it implements
    /// `ToJsonSchema` or `ToJsonSchemaKey`; the body is skipped.
    fn impl_head(&mut self, frame: &mut Frame) {
        let at: usize = frame.at;
        let end: End = item_end(&frame.tokens, at + 1, Stop::Loose, true);
        frame.at = end.after();
        let End::Brace(body) = end else {
            return;
        };
        let Some(trait_) = impl_trait(&frame.tokens[at + 1..body]) else {
            return;
        };
        let last: Span = frame.tokens[body].span();
        if !self.shallow(frame, at..body, "this `impl` header", false) {
            return;
        }
        let cfgs: Vec<Attribute> = self.cfgs(frame, at);
        let mut stream: TokenStream = self.take(frame, at..body);
        stream.extend([TokenTree::Group(Group::new(
            Delimiter::Brace,
            TokenStream::new(),
        ))]);
        match syn::parse2::<ItemImpl>(stream) {
            Ok(mut item) => {
                item.attrs = cfgs;
                self.file.impls.push(ImplHead {
                    scope: frame.scope,
                    trait_,
                    item,
                });
            }
            Err(error) => self.syntax_errors(error, "this `impl` header", last),
        }
    }

    /// `const NAME: Type = value;` at `frame.at`.
    fn const_item(&mut self, frame: &mut Frame) {
        let at: usize = frame.at;
        let end: End = item_end(&frame.tokens, at + 2, Stop::Loose, false);
        frame.at = end.after();
        let End::Semicolon(semicolon) = end else {
            return;
        };
        let TokenTree::Ident(ident) = &frame.tokens[at + 1] else {
            return;
        };
        let value: Option<u128> = match &frame.tokens[at + 2..semicolon] {
            [.., TokenTree::Punct(equals), TokenTree::Literal(literal)]
                if equals.as_char() == '=' =>
            {
                match Lit::new(literal.clone()) {
                    Lit::Int(int) => int.base10_parse::<u128>().ok(),
                    Lit::Byte(byte) => Some(u128::from(byte.value())),
                    _ => None,
                }
            }
            _ => None,
        };
        let ident: Ident = ident.clone();
        let cfgs: Vec<Attribute> = self.cfgs(frame, at);
        self.file.consts.push(ConstItem {
            scope: frame.scope,
            ident,
            value,
            cfgs,
        });
    }
}

/// `token` with `\n` for the `\r\n` line ends of its raw strings and block doc comments, which
/// rustc replaces before it lexes (`proc-macro2` keeps them, and `syn` reads the other literals
/// as rustc does). The text is not replaced first, as every position would move. Called on
/// tokens [`Scanner::shallow`] let through, so the recursion is bounded.
fn without_carriage_returns(token: TokenTree) -> TokenTree {
    match token {
        TokenTree::Group(group) => {
            let delimiter: Delimiter = group.delimiter();
            let span: Span = group.span();
            let stream: TokenStream = take_stream(group)
                .into_iter()
                .map(without_carriage_returns)
                .collect();
            let mut group: Group = Group::new(delimiter, stream);
            group.set_span(span);
            TokenTree::Group(group)
        }
        TokenTree::Literal(literal) => {
            let text: String = literal.to_string();
            let replaced: Option<Literal> = if text.contains("\r\n") {
                // Only a raw string holds one as it is.
                text.replace("\r\n", "\n").parse().ok()
            } else if text.contains("\\r\\n")
                && literal
                    .span()
                    .source_text()
                    .is_some_and(|source: String| source.starts_with('/'))
            {
                // A doc comment, which the lexer wrote as an escaped string.
                syn::parse_str::<syn::LitStr>(&text)
                    .ok()
                    .map(|doc: syn::LitStr| Literal::string(&doc.value().replace("\r\n", "\n")))
            } else {
                None
            };
            TokenTree::Literal(match replaced {
                Some(mut replaced) => {
                    replaced.set_span(literal.span());
                    replaced
                }
                None => literal,
            })
        }
        token => token,
    }
}

/// The stream of `group`, owned: the group is dropped first so iterating the stream moves its
/// tokens instead of cloning them.
fn take_stream(group: Group) -> TokenStream {
    let stream: TokenStream = group.stream();
    drop(group);
    stream
}

/// Which library trait the `impl` head `tokens` (between `impl` and its body) implements: the
/// identifier before the first `for` outside angle brackets.
fn impl_trait(tokens: &[TokenTree]) -> Option<ImplTrait> {
    let mut depth: usize = 0;
    let mut previous: Option<&TokenTree> = None;
    for token in tokens {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '<' => depth += 1,
            TokenTree::Punct(punct) if punct.as_char() == '>' => {
                if !matches!(previous, Some(TokenTree::Punct(p)) if p.as_char() == '-' && p.spacing() == Spacing::Joint)
                {
                    depth = depth.saturating_sub(1);
                }
            }
            TokenTree::Ident(ident) if depth == 0 && ident == "for" => {
                return match previous {
                    Some(TokenTree::Ident(name)) if name == "ToJsonSchema" => {
                        Some(ImplTrait::ToJsonSchema)
                    }
                    Some(TokenTree::Ident(name)) if name == "ToJsonSchemaKey" => {
                        Some(ImplTrait::ToJsonSchemaKey)
                    }
                    _ => None,
                };
            }
            _ => {}
        }
        previous = Some(token);
    }
    None
}

/// The position of byte `offset` of `text`.
fn position_at(text: &str, offset: usize) -> LineColumn {
    let before: &str = &text[..offset.min(text.len())];
    let line_start: usize = before.rfind('\n').map_or(0, |newline: usize| newline + 1);
    LineColumn {
        line: before.bytes().filter(|byte: &u8| *byte == b'\n').count() + 1,
        column: before[line_start..].chars().count() + 1,
    }
}

/// Why a text does not lex, found by a second, simple pass that only runs on the error path.
enum LexProblem {
    /// The opening delimiter at this byte is never closed.
    Unclosed(usize),
    /// The closing delimiter at this byte closes nothing.
    Unopened(usize),
    /// The closing delimiter at `close` does not match the opening one at `open`.
    Mismatched {
        /// The opening delimiter's byte.
        open: usize,
        /// The closing delimiter's byte.
        close: usize,
    },
    /// The string literal starting at this byte is never closed.
    UnterminatedString(usize),
    /// The block comment starting at this byte is never closed.
    UnterminatedComment(usize),
}

/// The end of the block comment opening at `start` (`/*`, nested ones counted), or `None`.
fn block_comment_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth: usize = 0;
    let mut at: usize = start;
    while at + 1 < bytes.len() {
        match (bytes[at], bytes[at + 1]) {
            (b'/', b'*') => {
                depth += 1;
                at += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => at += 1,
        }
    }
    None
}

/// The end of the quoted string whose opening `"` is at `quote`, with `hashes` `#`s after the
/// closing quote for a raw string (`None` hashes: escapes apply), or `None`.
fn string_end(bytes: &[u8], quote: usize, raw: Option<usize>) -> Option<usize> {
    let mut at: usize = quote + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if raw.is_none() => at += 2,
            b'"' => {
                let hashes: usize = raw.unwrap_or(0);
                if bytes[at + 1..]
                    .iter()
                    .take(hashes)
                    .filter(|byte: &&u8| **byte == b'#')
                    .count()
                    == hashes
                {
                    return Some(at + 1 + hashes);
                }
                at += 1;
            }
            _ => at += 1,
        }
    }
    None
}

/// Finds why `text` does not lex: an unbalanced delimiter, an unterminated string or comment.
fn lex_problem(text: &str) -> Option<LexProblem> {
    let bytes: &[u8] = text.as_bytes();
    let mut open: Vec<usize> = Vec::new();
    let mut at: usize = 0;
    while at < bytes.len() {
        let byte: u8 = bytes[at];
        match byte {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                at = bytes[at..]
                    .iter()
                    .position(|byte: &u8| *byte == b'\n')
                    .map_or(bytes.len(), |newline: usize| at + newline);
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => match block_comment_end(bytes, at) {
                Some(end) => at = end,
                None => return Some(LexProblem::UnterminatedComment(at)),
            },
            b'"' => match string_end(bytes, at, None) {
                Some(end) => at = end,
                None => return Some(LexProblem::UnterminatedString(at)),
            },
            b'\'' => {
                // A char literal (`'a'`, `'\n'`, `'é'`) or a lifetime (`'a`).
                let rest: &str = &text[at + 1..];
                let mut chars = rest.char_indices();
                at += match chars.next() {
                    // `'\''`, `'\n'`, `'\u{41}'`: the escaped character is skipped.
                    Some((_, '\\')) => rest
                        .get(2..)
                        .and_then(|escaped: &str| escaped.find('\''))
                        .map_or(1, |close: usize| close + 4),
                    Some((_, ch)) if rest[ch.len_utf8()..].starts_with('\'') => ch.len_utf8() + 2,
                    _ => 1,
                };
            }
            b'(' | b'[' | b'{' => {
                open.push(at);
                at += 1;
            }
            b')' | b']' | b'}' => {
                let Some(opened) = open.pop() else {
                    return Some(LexProblem::Unopened(at));
                };
                let expected: u8 = match bytes[opened] {
                    b'(' => b')',
                    b'[' => b']',
                    _ => b'}',
                };
                if byte != expected {
                    return Some(LexProblem::Mismatched {
                        open: opened,
                        close: at,
                    });
                }
                at += 1;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let word_end: usize = bytes[at..]
                    .iter()
                    .position(|byte: &u8| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
                    .map_or(bytes.len(), |end: usize| at + end);
                let word: &[u8] = &bytes[at..word_end];
                let hashes: usize = bytes[word_end..]
                    .iter()
                    .take_while(|byte: &&u8| **byte == b'#')
                    .count();
                at = if matches!(word, b"r" | b"br" | b"cr")
                    && bytes.get(word_end + hashes) == Some(&b'"')
                {
                    match string_end(bytes, word_end + hashes, Some(hashes)) {
                        Some(end) => end,
                        None => return Some(LexProblem::UnterminatedString(at)),
                    }
                } else {
                    word_end
                };
            }
            _ => at += 1,
        }
    }
    open.pop().map(LexProblem::Unclosed)
}

/// The diagnostic for a text that does not lex, `fallback` being where the lexer stopped.
fn lex_diagnostic(text: &str, bom: usize, fallback: Span) -> SourceDiagnostic {
    let closing = |open: u8| -> char {
        match open {
            b'(' => ')',
            b'[' => ']',
            _ => '}',
        }
    };
    let (range, message, help): (Range<usize>, String, String) = match lex_problem(text) {
        Some(LexProblem::Unclosed(at)) => {
            let open: char = char::from(text.as_bytes()[at]);
            (
                at..at + 1,
                format!(
                    "`{open}` is never closed: every `{open}` needs a matching `{}`, so no item \
                     in the text can be read",
                    closing(text.as_bytes()[at])
                ),
                format!(
                    "add the missing `{}`, or delete this `{open}`",
                    closing(text.as_bytes()[at])
                ),
            )
        }
        Some(LexProblem::Unopened(at)) => {
            let close: char = char::from(text.as_bytes()[at]);
            (
                at..at + 1,
                format!(
                    "`{close}` closes nothing: there is no open bracket for it, so no item in \
                     the text can be read"
                ),
                format!("delete this `{close}`, or add the bracket it should close"),
            )
        }
        Some(LexProblem::Mismatched { open, close }) => {
            let opener: char = char::from(text.as_bytes()[open]);
            let closer: char = char::from(text.as_bytes()[close]);
            let open_at: LineColumn = position_at(text, open);
            (
                close..close + 1,
                format!(
                    "`{closer}` closes the `{opener}` at line {}, column {}: brackets must close \
                     in the order they open, so no item in the text can be read",
                    open_at.line, open_at.column
                ),
                format!(
                    "close the `{opener}` with `{}` first",
                    closing(text.as_bytes()[open])
                ),
            )
        }
        Some(LexProblem::UnterminatedString(at)) => (
            at..at + 1,
            "this string literal is never closed, so the rest of the text is read as part of it \
             and no item can be read"
                .to_owned(),
            "add the closing `\"`".to_owned(),
        ),
        Some(LexProblem::UnterminatedComment(at)) => (
            at..at + 2,
            "this block comment is never closed, so the rest of the text is read as part of it \
             and no item can be read"
                .to_owned(),
            "add the closing `*/`".to_owned(),
        ),
        None => {
            // The whole character the lexer stopped at: an editor selects it, and a position is
            // read only between characters.
            let start: usize = text.floor_char_boundary(fallback.byte_range().start);
            let end: usize = text.ceil_char_boundary(start + 1);
            (
                start..end,
                "this is not a Rust token, so the text cannot be split into items".to_owned(),
                "fix or delete it".to_owned(),
            )
        }
    };
    SourceDiagnostic {
        kind: DiagnosticKind::Syntax,
        message,
        help: Some(help),
        span: Some(SourceSpan {
            start: position_at(text, range.start),
            end: position_at(text, range.end),
            bytes: range.start + bom..range.end + bom,
        }),
    }
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
