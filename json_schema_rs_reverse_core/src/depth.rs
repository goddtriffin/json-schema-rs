//! How deep Rust tokens nest, measured before syn parses them: its parsers, and the drops of what
//! they build, recurse once per level with no limit of their own, so a short text could overflow
//! the stack.

use proc_macro2::token_stream::IntoIter;
use proc_macro2::{Punct, Spacing, Span, TokenStream, TokenTree};
use syn::parse::Parse;

/// The most levels of nesting parsed: brackets, generic arguments, and operators in a row.
pub const SYNTAX_NESTING_LIMIT: usize = 128;

/// The token before the one looked at, as far as it decides what the next one means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Previous {
    /// Nothing yet, or a token of no interest.
    Other,
    /// An identifier, a keyword or a lifetime.
    Ident,
    /// A literal or a bracketed group: a `<` after it compares.
    Value,
    /// A `'`, so the next identifier is a lifetime's.
    Quote,
    /// A `-` or `=` joined to the next token, so a `>` ends an arrow.
    Arrow,
    /// One `:`.
    Colon,
    /// Two `:`.
    Path,
}

/// The tokens of one group, and the levels open in it.
struct Level<I> {
    /// Its tokens still to read.
    tokens: I,
    /// The levels open where the current run of operators starts.
    floor: usize,
    /// The operators since the last `,` or `;`: each can be one level of an expression or type.
    run: usize,
    /// The `floor` and `run` outside each generic argument list open in this group.
    angles: Vec<(usize, usize)>,
    /// The token before.
    previous: Previous,
}

impl<I> Level<I> {
    /// The group of `tokens`, inside `floor` levels.
    const fn new(tokens: I, floor: usize) -> Self {
        Self {
            tokens,
            floor,
            run: 0,
            angles: Vec::new(),
            previous: Previous::Other,
        }
    }

    /// Reads one token. Returns the levels open at it.
    fn read(&mut self, token: &TokenTree, path_segments: bool) -> usize {
        let previous: Previous = std::mem::replace(&mut self.previous, Previous::Other);
        match token {
            TokenTree::Punct(punct) => {
                self.punct(punct, previous);
                self.run += usize::from(path_segments && self.previous == Previous::Path);
            }
            TokenTree::Ident(ident) => {
                // Keywords take an expression (`return return x`), and casts follow each other.
                self.run += usize::from(previous == Previous::Ident || ident == "as");
                self.previous = Previous::Ident;
            }
            TokenTree::Literal(_) => self.previous = Previous::Value,
            TokenTree::Group(_) => {
                // Calls and indexes follow each other: `f()()[0]`.
                self.run += usize::from(previous == Previous::Value);
                self.previous = Previous::Value;
                return self.floor + self.run + 1;
            }
        }
        self.floor + self.run
    }

    /// Reads a punctuation token.
    fn punct(&mut self, punct: &Punct, previous: Previous) {
        let joint: bool = punct.spacing() == Spacing::Joint;
        match punct.as_char() {
            ',' | ';' => self.run = 0,
            '<' if previous == Previous::Value => {
                self.run += 1;
                // The second `<` of a shift is an operator too.
                if joint {
                    self.previous = Previous::Value;
                }
            }
            '<' => {
                self.angles.push((self.floor, self.run));
                self.floor += self.run + 1;
                self.run = 0;
            }
            '>' if previous == Previous::Arrow => {}
            '>' => match self.angles.pop() {
                // The `<` may have been a comparison, whose operators stay in the same run.
                Some((floor, run)) => {
                    self.floor = floor;
                    self.run += run;
                }
                None => self.run += 1,
            },
            ':' if previous == Previous::Colon => self.previous = Previous::Path,
            ':' => self.previous = Previous::Colon,
            '\'' => self.previous = Previous::Quote,
            '#' | '$' | '@' => {}
            ch => {
                self.run += 1;
                if joint && matches!(ch, '-' | '=') {
                    self.previous = Previous::Arrow;
                }
            }
        }
    }
}

/// The first of `tokens` more than [`SYNTAX_NESTING_LIMIT`] levels deep. `path_segments` also
/// counts each `::`, for a `use` tree, which nests at every segment.
///
/// Each token counts the levels it could open, so the result is never too low, and a file that a
/// person writes stays far below the limit.
#[must_use]
pub fn too_deep(tokens: &[TokenTree], path_segments: bool) -> Option<Span> {
    let mut outer: Level<std::slice::Iter<'_, TokenTree>> = Level::new(tokens.iter(), 0);
    let mut inner: Vec<Level<IntoIter>> = Vec::new();
    while let Some(token) = outer.tokens.next() {
        let depth: usize = outer.read(token, path_segments);
        if depth > SYNTAX_NESTING_LIMIT {
            return Some(token.span());
        }
        if let TokenTree::Group(group) = token {
            inner.push(Level::new(group.stream().into_iter(), depth));
        }
        while let Some(level) = inner.last_mut() {
            let Some(token) = level.tokens.next() else {
                inner.pop();
                continue;
            };
            let depth: usize = level.read(&token, path_segments);
            if depth > SYNTAX_NESTING_LIMIT {
                return Some(token.span());
            }
            if let TokenTree::Group(group) = token {
                inner.push(Level::new(group.stream().into_iter(), depth));
            }
        }
    }
    None
}

/// Checks that `text` (a type or path in a string) is safe to parse.
///
/// # Errors
///
/// That `text` nests too deep.
pub fn check_text(text: &str) -> syn::Result<()> {
    // Each level takes at least one byte, so a short text needs no check.
    if text.len() > SYNTAX_NESTING_LIMIT
        && let Ok(tokens) = text.parse::<TokenStream>()
        && too_deep(&tokens.into_iter().collect::<Vec<TokenTree>>(), false).is_some()
    {
        return Err(syn::Error::new(
            Span::call_site(),
            format!("it nests more than {SYNTAX_NESTING_LIMIT} levels deep"),
        ));
    }
    Ok(())
}

/// Parses `text` (a type or path in a string), after [`check_text`].
///
/// # Errors
///
/// The parser's, or [`check_text`]'s.
pub fn parse_text<T: Parse>(text: &str) -> syn::Result<T> {
    check_text(text)?;
    syn::parse_str(text)
}
