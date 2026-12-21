//! How deep Rust tokens nest, measured before syn parses them: its parsers, and the drops of what
//! they build, recurse once per level with no limit of their own, so a short text could overflow
//! the stack.

use proc_macro2::token_stream::IntoIter;
use proc_macro2::{Punct, Spacing, Span, TokenStream, TokenTree};
use syn::parse::Parse;

/// The most levels of nesting parsed: brackets, generic arguments, and operators in a row.
pub const SYNTAX_NESTING_LIMIT: usize = 128;

/// The binary operators of one character in a row that count as one level. syn reads such a row
/// in a loop; only the tree it builds is as deep, and dropping that takes little stack a level.
const BINARY_PER_LEVEL: usize = 4;

/// The keywords after which an operator is not binary (`as *const T`, `return -x`).
const BEFORE_UNARY: [&str; 18] = [
    "as", "box", "break", "const", "dyn", "else", "fn", "for", "if", "impl", "in", "let", "match",
    "move", "mut", "ref", "return", "while",
];

/// The token before the one looked at, as far as it decides what the next one means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Previous {
    /// Nothing yet, or a token of no interest.
    Other,
    /// An identifier, a keyword or a lifetime.
    Ident,
    /// An identifier that is no keyword an operand follows.
    Operand,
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
    /// The binary operators of one character since the last `,` or `;`.
    binary: usize,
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
            binary: 0,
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
                self.run += usize::from(
                    matches!(previous, Previous::Ident | Previous::Operand) || ident == "as",
                );
                self.previous = if BEFORE_UNARY.iter().any(|word: &&str| ident == word) {
                    Previous::Ident
                } else {
                    Previous::Operand
                };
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
            ',' | ';' => {
                self.run = 0;
                self.binary = 0;
            }
            '+' | '-' | '*' | '/' | '%' | '^' | '|' | '&'
                if !joint && matches!(previous, Previous::Value | Previous::Operand) =>
            {
                self.binary += 1;
                if self.binary.is_multiple_of(BINARY_PER_LEVEL) {
                    self.run += 1;
                }
            }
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

/// The brackets inside each other that [`surely_shallow`] follows.
const FOLLOWED_BRACKETS: usize = 24;

/// Whether each item of `text` surely nests at most [`SYNTAX_NESTING_LIMIT`] levels, from its
/// bytes alone: [`too_deep`] copies every token, which would show in the time an ordinary file
/// takes. `false` means "not known", as for text with a literal this does not follow.
///
/// `text` must be source the lexer took. This counts at least what [`Level::read`] does: every
/// word and operator. A `,` or `;` forgets them only outside generic arguments, and so does the
/// keyword of an item where one can start: no type or expression goes on there.
#[must_use]
pub fn surely_shallow(text: &str) -> bool {
    let bytes: &[u8] = text.as_bytes();
    // Each level takes at least one byte.
    if bytes.len() <= SYNTAX_NESTING_LIMIT {
        return true;
    }
    // The words and operators counted, and the generic argument lists open, in the group around
    // the current one and in those around it.
    let mut outer: [(usize, usize); FOLLOWED_BRACKETS] = [(0, 0); FOLLOWED_BRACKETS];
    let mut groups: usize = 0;
    let mut run: usize = 0;
    let mut angles: usize = 0;
    // The sum of `outer`'s runs, and a level for each group.
    let mut floor: usize = 0;
    let mut at: usize = 0;
    // The last byte that is not of a space or a comment.
    let mut last: u8 = b';';
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        let before: u8 = last;
        if !byte.is_ascii_whitespace() {
            last = byte;
        }
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' | b'#' => continue,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'0'..=b'9' => {
                let start: usize = at - 1;
                at += word_length(&bytes[at..]);
                // Raw strings, byte strings and C strings.
                if bytes.get(at) == Some(&b'"') {
                    return false;
                }
                if angles == 0
                    && matches!(before, b'}' | b';' | b']')
                    && starts_item(&bytes[start..at])
                {
                    run = 0;
                }
                run += 1;
            }
            b',' | b';' => {
                if angles == 0 {
                    run = 0;
                }
                continue;
            }
            b'(' | b'[' | b'{' => {
                run += 1;
                let Some(group) = outer.get_mut(groups) else {
                    return false;
                };
                *group = (run, angles);
                groups += 1;
                floor += run + 1;
                (run, angles) = (0, 0);
            }
            b')' | b']' | b'}' => {
                let Some(inner) = groups.checked_sub(1) else {
                    return false;
                };
                groups = inner;
                (run, angles) = outer[groups];
                floor -= run + 1;
                continue;
            }
            b'<' => {
                run += 1;
                angles += 1;
            }
            // The end of an arrow closes nothing.
            b'>' if at >= 2 && matches!(bytes[at - 2], b'-' | b'=') => continue,
            b'>' => {
                run += 1;
                angles = angles.saturating_sub(1);
            }
            b'"' => {
                // A raw string starts after a `#`.
                let Some(length) =
                    string_length(&bytes[at..]).filter(|_| at < 2 || bytes[at - 2] != b'#')
                else {
                    return false;
                };
                at += length;
            }
            b'\'' => match (bytes.get(at), bytes.get(at + 1)) {
                (Some(b'\\' | 0x80..) | None, _) => return false,
                (_, Some(b'\'')) => at += 2,
                // A lifetime: its name is the next word.
                _ => {}
            },
            b'/' if bytes.get(at) == Some(&b'*') => return false,
            b'/' if bytes.get(at) == Some(&b'/') => {
                at += bytes[at..]
                    .iter()
                    .position(|&byte: &u8| byte == b'\n')
                    .unwrap_or(bytes.len() - at);
                last = before;
                // A doc comment is the tokens `#[doc = ".."]`, two levels where it stands.
                if floor + run + 2 > SYNTAX_NESTING_LIMIT {
                    return false;
                }
                continue;
            }
            // Outside literals and comments, a space or a letter of some other script.
            0x80.. => return false,
            _ => run += 1,
        }
        if floor + run > SYNTAX_NESTING_LIMIT {
            return false;
        }
    }
    true
}

/// Whether `word` starts an item the scanner parses. Only reserved words: `union` is also a name,
/// which an expression can go on after.
fn starts_item(word: &[u8]) -> bool {
    matches!(
        word,
        b"pub" | b"struct" | b"enum" | b"use" | b"type" | b"impl"
    )
}

/// The bytes of the word that `bytes` goes on with.
fn word_length(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&byte: &u8| !(byte.is_ascii_alphanumeric() || byte == b'_'))
        .unwrap_or(bytes.len())
}

/// The bytes of the string literal that `bytes` goes on with, its closing quote included.
fn string_length(bytes: &[u8]) -> Option<usize> {
    let mut at: usize = 0;
    loop {
        match bytes.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::{surely_shallow, too_deep};
    use proc_macro2::{TokenStream, TokenTree};

    /// Pieces of Rust that open, close, repeat and hide levels.
    const PIECES: [&str; 44] = [
        "a",
        "b ",
        "as ",
        "return ",
        "<",
        ">",
        "<<",
        ">>",
        "->",
        "=>",
        "-",
        "= >",
        "&",
        "*",
        "!",
        "::",
        ":",
        ",",
        ";",
        "(",
        ")",
        "[",
        "]",
        "{",
        "}",
        "'a ",
        "'('",
        "'\"'",
        "'\\''",
        "\"",
        "\"(\"",
        "\"\\\"(\"",
        "r\"\\\"",
        "r#\"(\"#",
        "// ) \"\n",
        "/// ((\n",
        "/* ( */",
        "1",
        "1.0",
        "#",
        "?",
        "\u{e9}",
        "\u{2028}",
        "b'\"'",
    ];

    /// The next number of a fixed sequence (xorshift).
    fn next(state: &mut u64) -> usize {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        usize::try_from(*state % 1_000_003).expect("fits")
    }

    #[test]
    fn text_taken_for_shallow_is_shallow() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut known: usize = 0;
        for _ in 0..20_000 {
            // A few pieces, repeated, so that levels add up.
            let few: Vec<&str> = (0..=next(&mut state) % 5)
                .map(|_| PIECES[next(&mut state) % PIECES.len()])
                .collect();
            let mut text: String = String::new();
            for _ in 0..next(&mut state) % 4 {
                let from: usize = next(&mut state) % few.len();
                text.push_str(&few[from..].concat().repeat(next(&mut state) % 90));
            }
            for close in [")", "]", "}"] {
                let open: &str = match close {
                    ")" => "(",
                    "]" => "[",
                    _ => "{",
                };
                let missing: usize = text
                    .matches(open)
                    .count()
                    .saturating_sub(text.matches(close).count());
                text.push_str(&close.repeat(missing));
            }
            let text: &str = text.trim();
            let Ok(tokens) = text.parse::<TokenStream>() else {
                continue;
            };
            if surely_shallow(text) {
                known += 1;
                let tokens: Vec<TokenTree> = tokens.into_iter().collect();
                assert!(too_deep(&tokens, true).is_none(), "{text}");
            }
        }
        assert!(known > 1_000, "only {known} texts say anything");
    }

    #[test]
    fn an_item_keyword_inside_a_type_does_not_start_the_count_again() {
        let text: String = format!("type A = {}u8;", "impl Fn() -> ".repeat(200));
        assert!(!surely_shallow(&text));
    }

    #[test]
    fn a_name_that_can_be_a_keyword_does_not_start_the_count_again() {
        let text: String = format!("type A = [u8; {}1];", "#[a] union + ".repeat(200));
        assert!(!surely_shallow(&text));
    }

    #[test]
    fn an_ordinary_file_is_known_to_be_shallow() {
        let field: &str = "    /// What it holds, (as \"text\").\n    \
            #[serde(default, rename = \"a(b\")]\n    \
            pub field: Option<std::collections::HashMap<String, Vec<(u8, &'static str)>>>,\n";
        let text: String = format!(
            "#[derive(Debug, ToJsonSchema)]\npub struct A<'a, T: Into<u8>> {{\n{}}}\n\n",
            field.repeat(50)
        )
        .repeat(50);
        assert!(surely_shallow(&text));
    }
}
