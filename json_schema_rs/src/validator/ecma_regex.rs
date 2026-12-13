//! Compiling ECMA-262 regular expressions with Unicode semantics.
//!
//! Every pattern is compiled with the `u` flag, so `.` and classes match whole code points and
//! `\p{…}` / `\u{…}` keep their Unicode meaning. The `u` grammar is stricter than the one without
//! it, and patterns written without `u` in mind are valid ECMA-262 yet refused under it. When
//! `regress` refuses a pattern, it is rewritten once into an equivalent `u`-valid form and tried
//! again:
//!
//! - an identity escape of a character that is neither a syntax character, `/`, nor `ID_Continue`
//!   (`\-`, `\:`, `\"`, `\ `), valid without `u` (ECMA-262 `IdentityEscape[~U]`), becomes the
//!   code point escape `\u{…}`;
//! - a lone `]`, `{` or `}` (Annex B `ExtendedPatternCharacter`) becomes `\]`, `\{` or `\}`. A
//!   `{` that starts a braced quantifier is kept, so a quantifier with nothing to repeat stays an
//!   error, as it is in Annex B.
//!
//! Everything else is left as written, so constructs that are not valid ECMA-262 (`\a`, `\_`,
//! unbalanced groups) and the other Annex B extensions (quantified lookaheads, ranges with a class
//! escape, legacy octal escapes) remain errors, reported for the pattern as written.
//!
//! A lone surrogate escape outside a class (`\ud83d` with no low surrogate escape after it,
//! `\u{d83d}`) matches nothing, as no Rust string holds a surrogate. `regress` 0.12.0's
//! backtracker fails a whole quantified term on one, so `^a\ud83d*$` would miss `"a"`; every
//! pattern has them replaced by the empty class `[]` before `regress` sees it (see
//! [`without_lone_surrogates`]), which matches nothing and lets a quantifier match zero times.
//!
//! A quantified assertion is an error in both grammars. `regress` refuses `^*`, `$+`, `(?<=a)*`
//! and, under `u`, `(?=a)*`, but accepts a quantified `\b` or `\B`, so [`compile`] refuses those.
//!
//! `regress` builds `a|b|c|…` as a chain nested one level per alternative and walks it
//! recursively, in time quadratic in its length. Before `regress` sees a pattern, every
//! alternation of more than [`MAX_ALTERNATIVES`] alternatives is regrouped into a balanced tree of
//! non-capturing groups of at most that many (see [`regroup_alternatives`]).
//!
//! `regress` also lowers a named backreference to several groups of one name into such a chain,
//! one level per group; one to two or more groups is written out as the concatenation of numbered
//! backreferences first, which is flat (see [`expand_shared_name_backreferences`]).
//!
//! A pattern in the regular subset [`SimplePattern`] decides is matched by its automaton, in
//! time linear in the string; any other pattern with a loop inside a loop is matched by
//! `regress`'s `PikeVM` backend rather than its backtracker (see [`EcmaRegex`]).

use super::simple_pattern::SimplePattern;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::LazyLock;

/// Characters that may follow `\` under the `u` flag outside a class (ECMA-262
/// `SyntaxCharacter` and `/`).
fn is_u_identity_escape(c: char) -> bool {
    matches!(
        c,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/'
    )
}

/// Whether `c` has the Unicode property `ID_Continue`, as `regress` defines it (the Unicode
/// version it matches with). An identity escape of such a character is not valid ECMA-262.
fn is_id_continue(c: char) -> bool {
    static ID_CONTINUE: LazyLock<regress::Regex> = LazyLock::new(|| {
        regress::Regex::with_flags(r"^\p{ID_Continue}$", "u").expect("valid property escape")
    });
    let mut buffer: [u8; 4] = [0; 4];
    ID_CONTINUE.find(c.encode_utf8(&mut buffer)).is_some()
}

/// The length in bytes of the braced quantifier (`{n}`, `{n,}`, `{n,m}`) at the start of `rest`,
/// if one starts there.
fn braced_quantifier_len(rest: &str) -> Option<usize> {
    let bytes: &[u8] = rest.as_bytes();
    let digits = |from: usize| -> usize {
        bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let lo: usize = digits(1);
    if lo == 0 {
        return None;
    }
    let mut at: usize = 1 + lo;
    if bytes.get(at) == Some(&b',') {
        at += 1;
        at += digits(at);
    }
    (bytes.get(at) == Some(&b'}')).then_some(at + 1)
}

/// `pattern` rewritten into its `u`-valid equivalent (see the module docs), or `None` when no
/// construct needed rewriting.
fn rewrite(pattern: &str) -> Option<String> {
    let mut out: String = String::with_capacity(pattern.len() + 8);
    let mut changed: bool = false;
    let mut in_class: bool = false;
    let mut at: usize = 0;
    while let Some(c) = pattern[at..].chars().next() {
        at += c.len_utf8();
        match c {
            '\\' => {
                let Some(escaped) = pattern[at..].chars().next() else {
                    out.push('\\');
                    break;
                };
                at += escaped.len_utf8();
                if is_u_identity_escape(escaped) || (in_class && escaped == '-') {
                    out.push('\\');
                    out.push(escaped);
                } else if is_id_continue(escaped) {
                    // A character, property or class escape (`\d`, `\u0041`, `\p{L}`, `\k<n>`), or
                    // an invalid identity escape (`\a`): kept for `regress` to decide. The braces
                    // of `\u{…}`, `\p{…}` and `\P{…}` belong to the escape.
                    out.push('\\');
                    out.push(escaped);
                    if matches!(escaped, 'u' | 'p' | 'P') && pattern[at..].starts_with('{') {
                        let end: usize = pattern[at..]
                            .find('}')
                            .map_or(pattern.len(), |close| at + close + 1);
                        out.push_str(&pattern[at..end]);
                        at = end;
                    }
                } else {
                    write!(out, "\\u{{{:X}}}", u32::from(escaped)).expect("writing to a String");
                    changed = true;
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            ']' | '}' if !in_class => {
                out.push('\\');
                out.push(c);
                changed = true;
            }
            '{' if !in_class => {
                if let Some(len) = braced_quantifier_len(&pattern[at - 1..]) {
                    out.push_str(&pattern[at - 1..at - 1 + len]);
                    at += len - 1;
                } else {
                    out.push_str("\\{");
                    changed = true;
                }
            }
            c => out.push(c),
        }
    }
    changed.then_some(out)
}

/// The code point of the `\u` escape at the start of `rest` (`\uXXXX`, `\u{X…}`, or a
/// `\uXXXX\uXXXX` surrogate pair, which the `u` flag reads as one code point) and the escape's
/// length in bytes; `None` when `rest` does not start with a well-formed one.
fn unicode_escape(rest: &str) -> Option<(u32, usize)> {
    let hex4 = |at: usize| -> Option<u32> {
        let digits: &str = rest.get(at..at + 4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok()
    };
    let body: &str = rest.strip_prefix("\\u")?;
    if let Some(braced) = body.strip_prefix('{') {
        let close: usize = braced.find('}')?;
        let digits: &str = &braced[..close];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value: u32 = u32::from_str_radix(digits, 16).ok()?;
        return Some((value, 3 + close + 1));
    }
    let high: u32 = hex4(2)?;
    if (0xD800..=0xDBFF).contains(&high)
        && rest[6..].starts_with("\\u")
        && let Some(low) = hex4(8).filter(|low| (0xDC00..=0xDFFF).contains(low))
    {
        return Some((0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00), 12));
    }
    Some((high, 6))
}

/// `pattern` with each lone surrogate escape outside a class (`\ud83d` with no low surrogate
/// escape after it, `\ude00` on its own, `\u{d83d}`) replaced by the empty class `[]`.
///
/// A Rust string holds no surrogate, so the escape matches nothing, and `[]` matches nothing too.
/// `regress` 0.12.0's backtracker fails a whole quantified term when its atom is a surrogate,
/// even where the quantifier may match it zero times: `^a\ud83d*$` misses `"a"`. A quantified
/// `[]` matches zero times as ECMA-262 says. Inside a class a surrogate is one member among
/// others, which `regress` handles, and a range needs its endpoints, so classes are left as
/// written. A surrogate pair stays as written: it is one code point.
fn without_lone_surrogates(pattern: &str) -> Cow<'_, str> {
    let bytes: &[u8] = pattern.as_bytes();
    let mut out: String = String::new();
    let mut copied: usize = 0;
    let mut in_class: bool = false;
    let mut at: usize = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if !in_class && bytes.get(at + 1) == Some(&b'u') => {
                match unicode_escape(&pattern[at..]) {
                    Some((value, len)) => {
                        if (0xD800..=0xDFFF).contains(&value) {
                            out.push_str(&pattern[copied..at]);
                            out.push_str("[]");
                            copied = at + len;
                        }
                        at += len;
                    }
                    None => at += 2,
                }
            }
            b'\\' => at += 2,
            b'[' if !in_class => {
                in_class = true;
                at += 1;
            }
            b']' if in_class => {
                in_class = false;
                at += 1;
            }
            _ => at += 1,
        }
    }
    if copied == 0 {
        return Cow::Borrowed(pattern);
    }
    out.push_str(&pattern[copied..]);
    Cow::Owned(out)
}

/// The end of the class that starts at `at` (a `[`): the index after its `]`, or the pattern's
/// end when it is unclosed.
fn class_end(bytes: &[u8], mut at: usize) -> usize {
    at += 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b']' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// `pattern` with each named backreference to two or more groups of one name (`\k<n>` after
/// `(?<n>a)|(?<n>b)|…`) written as the non-capturing group of the numbered backreferences to
/// those groups, in group order: `(?:\1\2…)`.
///
/// Under ECMA-262 at most one of the groups of a name takes part in a match, and a backreference
/// to a group that did not takes part matches the empty string. So the concatenation of the
/// numbered backreferences matches exactly what `\k<n>` does: the participating group's capture,
/// and nothing for the others. (An alternation of them would not: an unset group's alternative
/// matches empty and wins.) `regress` lowers the backreference to a chain nested one level per
/// group, which it walks recursively: 5,000 groups overflow a 2 MiB thread stack. The
/// concatenation is flat. The group keeps a following quantifier or digit with the whole. A name
/// written with a `\u` escape is left to `regress`, which decodes it, as is a pattern with no such
/// backreference.
fn expand_shared_name_backreferences(pattern: &str) -> Cow<'_, str> {
    if !pattern.contains("\\k<") {
        return Cow::Borrowed(pattern);
    }
    let bytes: &[u8] = pattern.as_bytes();
    // The number of each capturing group, by name, counted as `regress` counts them.
    let mut numbers: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut groups: usize = 0;
    let mut at: usize = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'[' => at = class_end(bytes, at),
            b'(' => {
                match &bytes[at + 1..] {
                    [b'?', b'<', b'=' | b'!', ..] => {}
                    [b'?', b'<', name @ ..] => {
                        groups += 1;
                        if let Some(len) = name.iter().position(|&b| b == b'>') {
                            let name: &str = &pattern[at + 3..at + 3 + len];
                            if name.contains('\\') {
                                return Cow::Borrowed(pattern);
                            }
                            numbers.entry(name).or_default().push(groups);
                        }
                    }
                    [b'?', ..] => {}
                    _ => groups += 1,
                }
                at += 1;
            }
            _ => at += 1,
        }
    }
    let mut out: String = String::new();
    let mut copied: usize = 0;
    let mut at: usize = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if pattern[at..].starts_with("\\k<") => {
                let shared: Option<(usize, &Vec<usize>)> = pattern[at + 3..]
                    .find('>')
                    .and_then(|len| {
                        numbers
                            .get(&pattern[at + 3..at + 3 + len])
                            .map(|groups| (at + 3 + len + 1, groups))
                    })
                    .filter(|(_, groups)| groups.len() > 1);
                match shared {
                    Some((end, groups)) => {
                        out.push_str(&pattern[copied..at]);
                        out.push_str("(?:");
                        for group in groups {
                            write!(out, "\\{group}").expect("writing to a String");
                        }
                        out.push(')');
                        copied = end;
                        at = end;
                    }
                    None => at += 2,
                }
            }
            b'\\' => at += 2,
            b'[' => at = class_end(bytes, at),
            _ => at += 1,
        }
    }
    if copied == 0 {
        return Cow::Borrowed(pattern);
    }
    out.push_str(&pattern[copied..]);
    Cow::Owned(out)
}

/// The most alternatives one disjunction holds when `regress` compiles it. `regress` nests at
/// most 256 disjunctions, so with this many alternatives in each its recursion stays within a
/// 2 MiB thread stack, also in a debug build.
const MAX_ALTERNATIVES: usize = 8;

/// The most disjunctions `regress` nests, the pattern's own included. It refuses a pattern that
/// opens one more without reading on.
const MAX_NESTED_DISJUNCTIONS: usize = 256;

/// The length of the group prefix after a `(` (`?:`, `?=`, `?!`, `?<=`, `?<!`, `?<name>`, the
/// modifiers of `?ims-ims:`), where `rest` is what follows the `(`; 0 for a plain capturing
/// group. A prefix `regress` rejects ends early, which leaves the pattern invalid.
fn group_prefix_len(rest: &[u8]) -> usize {
    match rest {
        [b'?', b':' | b'=' | b'!', ..] => 2,
        [b'?', b'<', b'=' | b'!', ..] => 3,
        [b'?', b'<', name @ ..] => {
            2 + name
                .iter()
                .position(|b| matches!(b, b'>' | b'|' | b'(' | b')' | b'['))
                .filter(|&end| name[end] == b'>')
                .map_or(0, |end| end + 1)
        }
        [b'?', modifiers @ ..] => {
            let letters: usize = modifiers
                .iter()
                .take_while(|b| b.is_ascii_alphabetic() || **b == b'-')
                .count();
            if modifiers.get(letters) == Some(&b':') {
                2 + letters
            } else {
                1
            }
        }
        _ => 0,
    }
}

/// A byte of a pattern that structures its disjunctions.
enum Token {
    /// A `(` at `start`, whose body starts at `body`, after the group prefix.
    Open { start: usize, body: usize },
    /// A `|` at this offset.
    Bar(usize),
    /// A `)` at this offset.
    Close(usize),
}

/// The next [`Token`] in `bytes` from `*at`, which it moves past the token. A `|`, `(` or `)`
/// inside a class or after `\` is a literal.
fn next_token(bytes: &[u8], at: &mut usize) -> Option<Token> {
    while *at < bytes.len() {
        let start: usize = *at;
        match bytes[start] {
            b'\\' => *at += 2,
            b'[' => {
                *at += 1;
                while *at < bytes.len() {
                    match bytes[*at] {
                        b'\\' => *at += 2,
                        b']' => {
                            *at += 1;
                            break;
                        }
                        _ => *at += 1,
                    }
                }
            }
            b'(' => {
                *at += 1 + group_prefix_len(&bytes[start + 1..]);
                return Some(Token::Open { start, body: *at });
            }
            b'|' => {
                *at += 1;
                return Some(Token::Bar(start));
            }
            b')' => {
                *at += 1;
                return Some(Token::Close(start));
            }
            _ => *at += 1,
        }
    }
    None
}

/// One disjunction open while writing the regrouped pattern: how many alternatives it has, how
/// many levels of groups they are regrouped into (0 when at most [`MAX_ALTERNATIVES`]), and which
/// alternative is being written.
struct Disjunction {
    alternatives: usize,
    levels: usize,
    current: usize,
}

impl Disjunction {
    fn new(alternatives: usize) -> Self {
        let mut levels: usize = 0;
        let mut groups: usize = alternatives;
        while groups > MAX_ALTERNATIVES {
            groups = groups.div_ceil(MAX_ALTERNATIVES);
            levels += 1;
        }
        Self {
            alternatives,
            levels,
            current: 0,
        }
    }

    /// How many of the added groups open before the current alternative: one per level at
    /// which it starts a group.
    fn opens(&self) -> usize {
        self.levels_where(self.current)
    }

    /// How many of the added groups close after the current alternative: one per level at
    /// which it ends a group.
    fn closes(&self) -> usize {
        if self.current + 1 == self.alternatives {
            self.levels
        } else {
            self.levels_where(self.current + 1)
        }
    }

    /// The number of levels at which a group starts at alternative `index`: a group at level
    /// `l` holds `MAX_ALTERNATIVES^l` alternatives.
    fn levels_where(&self, index: usize) -> usize {
        let mut size: usize = 1;
        (0..self.levels)
            .take_while(|_| {
                size = size.saturating_mul(MAX_ALTERNATIVES);
                index.is_multiple_of(size)
            })
            .count()
    }
}

/// `pattern` with every disjunction of more than [`MAX_ALTERNATIVES`] alternatives regrouped into
/// a balanced tree of non-capturing groups of at most that many (`(?:a|…|h)|(?:i|…)`), in time
/// linear in the pattern. Alternation is associative and tried left to right, and the groups
/// capture nothing, so the pattern matches and numbers its groups as before.
///
/// One scan counts each disjunction's alternatives; a second writes the pattern once, slices of
/// it between the added `(?:` and `)`. An unclosed group is regrouped up to the end of the
/// pattern. After a `)` that closes no group, or at a `(` that `regress` refuses as nested too
/// deeply, the pattern is kept as written, since `regress` refuses it there without reading on.
///
/// The added groups count towards `regress`'s limit of 256 nested disjunctions, so a pattern
/// within a few levels of that limit is refused when it has a long alternation.
fn regroup_alternatives(pattern: &str) -> Cow<'_, str> {
    if bytecount_bars(pattern) < MAX_ALTERNATIVES {
        return Cow::Borrowed(pattern);
    }
    let bytes: &[u8] = pattern.as_bytes();
    // The alternatives of each disjunction, in the order they open, the pattern's own first; and
    // where the scan stops.
    let mut alternatives: Vec<usize> = vec![1];
    let mut open: Vec<usize> = vec![0];
    let mut end: usize = bytes.len();
    let mut at: usize = 0;
    while let Some(token) = next_token(bytes, &mut at) {
        match token {
            Token::Open { start, .. } if open.len() >= MAX_NESTED_DISJUNCTIONS => {
                end = start;
                break;
            }
            Token::Open { .. } => {
                open.push(alternatives.len());
                alternatives.push(1);
            }
            Token::Bar(_) => {
                let index: usize = *open.last().expect("the pattern's own disjunction");
                alternatives[index] += 1;
            }
            Token::Close(_) if open.len() > 1 => {
                open.pop();
            }
            Token::Close(start) => {
                end = start;
                break;
            }
        }
    }
    if alternatives.iter().all(|&count| count <= MAX_ALTERNATIVES) {
        return Cow::Borrowed(pattern);
    }

    // Every structural byte is ASCII, so each slice taken sits on character boundaries. Before
    // `end` the tokens are the ones counted above, and every `)` closes a group.
    let bytes: &[u8] = &bytes[..end];
    let mut out: String = String::with_capacity(pattern.len() + pattern.len() / 2 + 16);
    let mut counts = alternatives.into_iter();
    let mut stack: Vec<Disjunction> = vec![Disjunction::new(
        counts.next().expect("the pattern's own disjunction"),
    )];
    push_repeated(&mut out, "(?:", stack[0].opens());
    let mut copied: usize = 0;
    at = 0;
    while let Some(token) = next_token(bytes, &mut at) {
        match token {
            Token::Open { body, .. } => {
                out.push_str(&pattern[copied..body]);
                copied = body;
                let disjunction: Disjunction =
                    Disjunction::new(counts.next().expect("counted in the first scan"));
                push_repeated(&mut out, "(?:", disjunction.opens());
                stack.push(disjunction);
            }
            Token::Bar(start) => {
                out.push_str(&pattern[copied..start]);
                copied = start + 1;
                let disjunction: &mut Disjunction = stack.last_mut().expect("an open disjunction");
                push_repeated(&mut out, ")", disjunction.closes());
                out.push('|');
                disjunction.current += 1;
                push_repeated(&mut out, "(?:", disjunction.opens());
            }
            Token::Close(start) => {
                out.push_str(&pattern[copied..start]);
                copied = start;
                let disjunction: Disjunction = stack.pop().expect("an open group");
                push_repeated(&mut out, ")", disjunction.closes());
            }
        }
    }
    out.push_str(&pattern[copied..end]);
    while let Some(disjunction) = stack.pop() {
        push_repeated(&mut out, ")", disjunction.closes());
    }
    out.push_str(&pattern[end..]);
    Cow::Owned(out)
}

/// Appends `count` copies of `text` to `out`.
fn push_repeated(out: &mut String, text: &str, count: usize) {
    for _ in 0..count {
        out.push_str(text);
    }
}

/// The number of `|` bytes in `pattern`: an upper bound on any disjunction's alternatives, less
/// one.
fn bytecount_bars(pattern: &str) -> usize {
    pattern.bytes().filter(|&b| b == b'|').count()
}

/// `pattern` compiled by `regress` with the `u` flag, its lone surrogate escapes replaced (see
/// [`without_lone_surrogates`]), its backreferences to many groups of one name written out (see
/// [`expand_shared_name_backreferences`]) and its long alternations regrouped (see
/// [`regroup_alternatives`]).
fn compile_u(pattern: &str) -> Result<regress::Regex, regress::Error> {
    let pattern: Cow<'_, str> = without_lone_surrogates(pattern);
    let pattern: Cow<'_, str> = expand_shared_name_backreferences(&pattern);
    regress::Regex::with_flags(&regroup_alternatives(&pattern), "u")
}

/// `pattern` as the `u` grammar accepts it: as written, or rewritten (see the module docs) when
/// only the rewritten form is accepted.
#[cfg(feature = "linear-regex")]
pub(crate) fn u_form(pattern: &str) -> Cow<'_, str> {
    if compile_u(pattern).is_ok() {
        return Cow::Borrowed(pattern);
    }
    rewrite(pattern).map_or(Cow::Borrowed(pattern), Cow::Owned)
}

/// The most memory, in bytes, a match on `regress`'s `PikeVM` backend may be estimated to need
/// (see [`EcmaRegex::is_match`]): 64 MiB. A crash guard, not a policy limit. At the estimate's
/// cost per byte it admits a 262,144-byte (256 KiB) string for the hostname pattern
/// `^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$` (a hostname has at most 253), and refuses the
/// megabytes that would make the process abort.
pub(crate) const PIKEVM_MEMORY_LIMIT: usize = 64 << 20;

/// Bytes of `PikeVM` state per byte of the string, per unit of a pattern's
/// [`PatternShape::units`]. `regress` 0.12's `PikeVM` is a depth-first search that clones its
/// whole state (position, every capture group, every loop count) at each split and can hold
/// about one pending state per byte of the string. Measured peak memory over 1 MB strings, in
/// bytes per byte: 152 for `^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$` (estimate 256), 105 for
/// `(?:(?:ab)+.*)+(?=y)` (estimate 128), 137 for `(?:(?:ab)+(.*))+(?=y)` (estimate 160).
const PIKEVM_BYTES_PER_UNIT: usize = 32;

/// What [`EcmaRegex`] needs to know about a pattern, from one linear scan of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PatternShape {
    /// Whether the pattern repeats a group or backreference inside a repeated group, so that
    /// `regress` runs one loop inside another.
    nested_loops: bool,
    /// Capturing groups, numbered and named.
    groups: usize,
    /// Quantifiers (`*`, `+`, `?`, braced), each counted as a loop: an upper bound on the loops
    /// `regress` keeps a count for (a lazy `??` counts twice).
    quantifiers: usize,
}

impl PatternShape {
    /// Scans `pattern`. A quantifier is any `*`, `+`, `?` or braced quantifier outside a class;
    /// a loop is one after a `)` or a backreference (`\1`, `\k<name>`). The scan is linear in the
    /// pattern and may over-report nested loops (a group of one character that `regress` runs as
    /// a plain one-character loop, a quantifier on a lookahead that `regress` refuses), never
    /// under-report.
    fn of(pattern: &str) -> Self {
        let bytes: &[u8] = pattern.as_bytes();
        let is_quantifier = |at: usize| -> bool {
            match bytes.get(at) {
                Some(b'*' | b'+' | b'?') => true,
                Some(b'{') => braced_quantifier_len(&pattern[at..]).is_some(),
                _ => false,
            }
        };
        let mut shape: PatternShape = PatternShape {
            nested_loops: false,
            groups: 0,
            quantifiers: 0,
        };
        // For each open group, whether its body holds a loop so far; the pattern's own body first.
        let mut holds_loop: Vec<bool> = vec![false];
        let mut at: usize = 0;
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => {
                    let reference_end: Option<usize> = match bytes.get(at + 1) {
                        Some(b'1'..=b'9') => Some(
                            at + 1
                                + bytes[at + 1..]
                                    .iter()
                                    .take_while(|b| b.is_ascii_digit())
                                    .count(),
                        ),
                        Some(b'k') if bytes.get(at + 2) == Some(&b'<') => bytes[at + 3..]
                            .iter()
                            .position(|&b| b == b'>')
                            .map(|close| at + 3 + close + 1),
                        _ => None,
                    };
                    match reference_end {
                        Some(end) => {
                            if is_quantifier(end) {
                                *holds_loop.last_mut().expect("the pattern's own body") = true;
                            }
                            at = end;
                        }
                        None => at += 2,
                    }
                }
                b'[' => {
                    at += 1;
                    while at < bytes.len() {
                        match bytes[at] {
                            b'\\' => at += 2,
                            b']' => {
                                at += 1;
                                break;
                            }
                            _ => at += 1,
                        }
                    }
                }
                b'(' => {
                    holds_loop.push(false);
                    let prefix: usize = group_prefix_len(&bytes[at + 1..]);
                    let named: bool = bytes[at + 1..].starts_with(b"?<")
                        && !matches!(bytes.get(at + 3), Some(b'=' | b'!'));
                    if prefix == 0 || named {
                        shape.groups += 1;
                    }
                    at += 1 + prefix;
                }
                b')' if holds_loop.len() > 1 => {
                    let inner: bool = holds_loop.pop().expect("an open group");
                    at += 1;
                    let repeated: bool = is_quantifier(at);
                    shape.nested_loops |= repeated && inner;
                    *holds_loop.last_mut().expect("the pattern's own body") |= repeated || inner;
                }
                b'*' | b'+' | b'?' => {
                    shape.quantifiers += 1;
                    at += 1;
                }
                b'{' => {
                    shape.quantifiers += usize::from(is_quantifier(at));
                    at += 1;
                }
                _ => at += 1,
            }
        }
        shape
    }

    /// The units of `PikeVM` state per byte of the string: one for the position, one per
    /// capturing group and one per quantifier.
    fn units(self) -> usize {
        1 + self.groups + self.quantifiers
    }
}

/// Whether `pattern` repeats a group or backreference inside a repeated group (see
/// [`PatternShape::of`]).
#[cfg(test)]
fn has_nested_loops(pattern: &str) -> bool {
    PatternShape::of(pattern).nested_loops
}

/// A compiled pattern, matched by the engine that answers it correctly.
///
/// A pattern in the regular subset [`SimplePattern`] decides (no backreference, lookaround or
/// word boundary, and a small enough automaton) is matched by that automaton, which reads each
/// code point of the string once: a pattern a backtracker runs in exponential time
/// (`^(a+)+b$`, `^(a|aa)+b$`, `^(a*)*b$`) costs no more than any other. `regress` matches the
/// rest.
///
/// `regress` 0.12.0's backtracking backend forgets a loop's iteration count when a loop inside
/// another loop starts again and the match later backtracks into one of its earlier runs. The
/// count is then wrong: `(?:(?:a?b?)?c)*(?=x)` against `"ac"` pushes backtracking states
/// without end until the process aborts, and `(?:(?:a?a){2})+a` misses `"aaa"`. A pattern with
/// a loop inside a loop ([`PatternShape::nested_loops`]) is therefore matched by `regress`'s
/// `PikeVM` backend, which copies every loop count into each path it tries, so it answers
/// exactly as ECMA-262 does. Every other pattern keeps the backtracking backend.
///
/// The `PikeVM` is not linear: it is a depth-first search that clones its whole state (every
/// capture group and loop count) at each split, so its memory is linear in the string times the
/// pattern's groups and loops, about [`PIKEVM_BYTES_PER_UNIT`] bytes per byte of the string per
/// unit (one, plus one per capturing group and per quantifier): 152 MB for the hostname pattern
/// `^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$` on a 1 MB string, where the backtracker needs
/// 4.6 MB. A match whose estimate exceeds [`PIKEVM_MEMORY_LIMIT`] (64 MiB) is not run on any
/// engine: [`EcmaRegex::is_match`] returns `None`, and validation fails with
/// `ValidationErrorKind::PatternMemoryLimitExceeded`. Its time is several times the
/// backtracker's (10x on the hostname pattern above), and more for an unanchored pattern, whose
/// search `regress` then starts at every position without its first-character prefilter
/// (`(?:(?:ab)+c)+` over 10 MB of `"z"`: 0.28 s against 0.001 s). Outside the automaton's
/// subset, both backends can take time exponential in the string on a hostile pattern
/// (`^(\p{L}+)+$`, `^(a+)+\1$`, `(?=(a+)+b)`): `regress` has no hook to stop a match.
///
/// Both the routing and the limit go once a `regress` release holds the upstream fix (commit
/// 941e2d8 on `master`, after 0.12.0).
#[derive(Debug)]
pub(crate) struct EcmaRegex {
    regex: regress::Regex,
    /// The automaton, when the pattern is in the subset it decides.
    simple: Option<SimplePattern>,
    /// For a pattern with a loop inside a loop, its `PikeVM` state per byte of the string, in
    /// bytes; `None` for a pattern the backtracker runs.
    pikevm_bytes_per_byte: Option<usize>,
}

impl EcmaRegex {
    /// `regex`, compiled from `scanned` (`pattern` or its rewritten form).
    fn new(regex: regress::Regex, pattern: &str, scanned: &str) -> Self {
        let shape: PatternShape = PatternShape::of(scanned);
        Self {
            regex,
            simple: SimplePattern::parse(pattern),
            pikevm_bytes_per_byte: shape
                .nested_loops
                .then(|| shape.units().saturating_mul(PIKEVM_BYTES_PER_UNIT)),
        }
    }

    /// Whether the pattern matches somewhere in `text` (ECMA-262 search semantics); `None` when
    /// it has a loop inside a loop, is outside the automaton's subset, and matching `text` on
    /// the `PikeVM` backend is estimated to need more than [`PIKEVM_MEMORY_LIMIT`] bytes, so no
    /// engine runs it.
    pub(crate) fn is_match(&self, text: &str) -> Option<bool> {
        if let Some(simple) = &self.simple {
            return Some(simple.is_match(text));
        }
        match self.pikevm_bytes_per_byte {
            None => Some(self.regex.find(text).is_some()),
            Some(per_byte) => {
                (text.len().saturating_mul(per_byte) <= PIKEVM_MEMORY_LIMIT).then(|| {
                    regress::backends::find::<regress::backends::PikeVMExecutor<'_, '_>>(
                        &self.regex,
                        text,
                        0,
                    )
                    .next()
                    .is_some()
                })
            }
        }
    }

    /// Whether matching may refuse a string as over [`PIKEVM_MEMORY_LIMIT`] (the pattern has a
    /// loop inside a loop and is outside the automaton's subset).
    pub(crate) fn may_exceed_limit(&self) -> bool {
        self.simple.is_none() && self.pikevm_bytes_per_byte.is_some()
    }

    /// The automaton, when the pattern is in the subset it decides.
    #[cfg_attr(
        not(feature = "linear-regex"),
        expect(dead_code, reason = "only the linear engine takes the automaton out")
    )]
    pub(crate) fn into_simple(self) -> Option<SimplePattern> {
        self.simple
    }

    /// Whether the automaton decides the pattern (see [`SimplePattern`]).
    #[cfg(test)]
    fn is_linear(&self) -> bool {
        self.simple.is_some()
    }

    /// The pattern matched by `regress` alone, so a test reaches its backends.
    #[cfg(test)]
    fn on_regress(mut self) -> Self {
        self.simple = None;
        self
    }

    /// The compiled `regress` regex.
    #[cfg(test)]
    pub(crate) fn regex(&self) -> &regress::Regex {
        &self.regex
    }
}

/// Whether `pattern` puts a quantifier (`*`, `+`, `?` or braced) right after a word boundary
/// assertion `\b` or `\B` outside a class. ECMA-262 has no such production, with the `u` flag
/// or without it (`Term :: Assertion` takes no `Quantifier`; Annex B makes only lookaheads
/// quantifiable), but `regress` 0.12 accepts it. Inside a class `\b` is a backspace, an atom.
fn has_quantified_word_boundary(pattern: &str) -> bool {
    let bytes: &[u8] = pattern.as_bytes();
    let mut at: usize = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => {
                at += 2;
                if matches!(bytes.get(at - 1), Some(b'b' | b'B')) {
                    match bytes.get(at) {
                        Some(b'*' | b'+' | b'?') => return true,
                        Some(b'{') if braced_quantifier_len(&pattern[at..]).is_some() => {
                            return true;
                        }
                        _ => {}
                    }
                }
            }
            b'[' => {
                at += 1;
                while at < bytes.len() {
                    match bytes[at] {
                        b'\\' => at += 2,
                        b']' => {
                            at += 1;
                            break;
                        }
                        _ => at += 1,
                    }
                }
            }
            _ => at += 1,
        }
    }
    false
}

/// `pattern` compiled with Unicode semantics. A pattern the `u` grammar refuses is rewritten
/// (see the module docs) and compiled again; when that fails too, the error is the one for the
/// pattern as written. A quantified `\b` or `\B`, which `regress` accepts, is refused (see
/// [`has_quantified_word_boundary`]).
pub(crate) fn compile(pattern: &str) -> Result<EcmaRegex, regress::Error> {
    let (regex, scanned): (regress::Regex, Cow<'_, str>) = compile_regress(pattern)?;
    Ok(EcmaRegex::new(regex, pattern, &scanned))
}

/// Whether `pattern` compiles (see [`compile`]), without building what matching needs.
pub(crate) fn is_valid(pattern: &str) -> bool {
    compile_regress(pattern).is_ok()
}

/// `pattern` compiled by `regress` (see [`compile`]), with the form it was compiled from: as
/// written, or rewritten.
fn compile_regress(pattern: &str) -> Result<(regress::Regex, Cow<'_, str>), regress::Error> {
    let compiled: (regress::Regex, Cow<'_, str>) = match compile_u(pattern) {
        Ok(regex) => (regex, Cow::Borrowed(pattern)),
        Err(error) => rewrite(pattern)
            .and_then(|rewritten| {
                compile_u(&rewritten)
                    .ok()
                    .map(|regex| (regex, Cow::Owned(rewritten)))
            })
            .ok_or(error)?,
    };
    if has_quantified_word_boundary(pattern) {
        return Err(regress::Error {
            text: "Quantifier not allowed here".to_string(),
        });
    }
    Ok(compiled)
}

/// Patterns with surrogate escapes, a string, and whether the pattern finds a match in it, as
/// Node.js answers with the `u` flag. A Rust string holds no surrogate, so a lone surrogate escape
/// matches nothing, yet a quantifier with a minimum of 0 still matches it zero times.
#[cfg(test)]
pub(crate) const SURROGATE_ESCAPE_CASES: &[(&str, &str, bool)] = &[
    // Quantified outside a class: zero repetitions match.
    (r"^a\ud83d*$", "a", true),
    (r"^\ud83d?$", "", true),
    (r"^a\ud83d{0,3}$", "a", true),
    (r"^a\ud83d{0}$", "a", true),
    (r"^a\ud83d*?$", "a", true),
    (r"^a\ud83d??$", "a", true),
    (r"^a\ude00*$", "a", true),
    (r"^a\ud83d*b$", "ab", true),
    (r"^a\ud83d?\ud83d?$", "a", true),
    (r"^a(?:\ud83d)*$", "a", true),
    (r"^a(\ud83d)?$", "a", true),
    (r"\ud83d*", "x", true),
    (r"^\u{d83d}?$", "", true),
    (r"^\u{D83D}*$", "", true),
    (r"^\u{0000dfff}{0,2}$", "", true),
    // A quantifier that needs one repetition cannot match.
    (r"^a\ud83d+$", "a", false),
    (r"^a\ud83d{1,}$", "a", false),
    (r"^a\ud83d{1}$", "a", false),
    (r"^\u{d83d}+$", "", false),
    (r"\ud83d", "a", false),
    (r"\ud83d", "", false),
    (r"^a\ud83d*\ude00$", "a", false),
    (r"^a\ud83d*\ude00$", "a\u{1F600}", false),
    // A loop inside a loop (the PikeVM backend).
    (r"^(?:(?:a\ud83d*)+)+$", "aa", true),
    (r"^(?:(?:a\ud83d+)+)+$", "aa", false),
    // Alternation.
    (r"^(?:a|\ud83d)$", "a", true),
    (r"^(?:\ud83d|)a$", "a", true),
    (r"^(?:\ud83d|b)$", "a", false),
    // Classes, ranges with surrogate endpoints included.
    (r"^a[\ud83d]*$", "a", true),
    (r"^[\ud83d]?$", "", true),
    (r"^[\ud83d]$", "a", false),
    (r"^[\u{d83d}]?$", "", true),
    (r"^[^\ud83d]$", "\u{1F600}", true),
    (r"^[\ud800-\udbff]$", "\u{1F600}", false),
    (r"^[\ud800-\udfff]$", "\u{E000}", false),
    (r"^[\ud83d-\ude00]$", "\u{1F600}", false),
    (r"^[a-\ud83d]$", "\u{436}", true),
    (r"^[a-\ud83d]$", "\u{E000}", false),
    (r"^[\udfff-\uffff]$", "\u{E000}", true),
    (r"^[\udfff-\uffff]$", "\u{D7FF}", false),
    // Surrogate pairs written as two escapes are one code point; braced escapes do not pair.
    (r"^\ud83d\ude00$", "\u{1F600}", true),
    (r"^\ud83d\ude00*$", "", true),
    (r"^\ud83d\ude00*$", "\u{1F600}\u{1F600}", true),
    (r"^[\ud83d\ude00]$", "\u{1F600}", true),
    (r"^[\ud83d\ude00]*$", "\u{1F600}\u{1F600}", true),
    (r"^\u{1F600}$", "\u{1F600}", true),
    (r"^\u{d83d}\u{de00}$", "\u{1F600}", false),
    (r"^\ud83d\u{de00}$", "\u{1F600}", false),
    (r"^(?:\ud83d)\ude00$", "\u{1F600}", false),
    // An escaped backslash before `u` is no escape.
    (r"^\\ud83d*$", "\\ud83", true),
    (r"^\\\ud83d*$", "\\", true),
    // A pattern that compiles only after the identity escape rewrite.
    (r"^\-\ud83d*$", "-", true),
];

#[cfg(test)]
mod tests {
    use super::{
        EcmaRegex, PIKEVM_MEMORY_LIMIT, PatternShape, SURROGATE_ESCAPE_CASES, compile,
        expand_shared_name_backreferences, has_nested_loops, regroup_alternatives, rewrite,
        without_lone_surrogates,
    };
    use std::borrow::Cow;
    use std::ops::Range;

    /// `pattern` regrouped, and whether it was left as written.
    fn regrouped(pattern: &str) -> (bool, String) {
        let result: Cow<'_, str> = regroup_alternatives(pattern);
        (matches!(result, Cow::Borrowed(_)), result.into_owned())
    }

    #[test]
    fn regroup_keeps_eight_alternatives() {
        let actual: (bool, String) = regrouped("a|b|c|d|e|f|g|h");
        let expected: (bool, String) = (true, "a|b|c|d|e|f|g|h".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_splits_nine_alternatives() {
        let actual: (bool, String) = regrouped("a|b|c|d|e|f|g|h|i");
        let expected: (bool, String) = (false, "(?:a|b|c|d|e|f|g|h)|(?:i)".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_keeps_empty_alternatives() {
        let actual: (bool, String) = regrouped("||||||||");
        let expected: (bool, String) = (false, "(?:|||||||)|(?:)".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_nests_until_each_group_has_at_most_eight() {
        let pattern: String = (0..65).map(|i| i.to_string()).collect::<Vec<_>>().join("|");
        let actual: (bool, String) = regrouped(&pattern);
        let expected: (bool, String) = (
            false,
            "(?:(?:0|1|2|3|4|5|6|7)|(?:8|9|10|11|12|13|14|15)|(?:16|17|18|19|20|21|22|23)\
             |(?:24|25|26|27|28|29|30|31)|(?:32|33|34|35|36|37|38|39)|(?:40|41|42|43|44|45|46|47)\
             |(?:48|49|50|51|52|53|54|55)|(?:56|57|58|59|60|61|62|63))|(?:(?:64))"
                .to_string(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_splits_inside_every_kind_of_group() {
        let prefixes: [&str; 9] = [
            "(", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<n>", "(?i:", "(?-i:",
        ];
        let actual: Vec<(bool, String)> = prefixes
            .iter()
            .map(|prefix| regrouped(&format!("x{prefix}a|b|c|d|e|f|g|h|i)y")))
            .collect();
        let expected: Vec<(bool, String)> = prefixes
            .iter()
            .map(|prefix| (false, format!("x{prefix}(?:a|b|c|d|e|f|g|h)|(?:i))y")))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_splits_inner_and_outer_alternations() {
        let actual: (bool, String) = regrouped("(a|b|c|d|e|f|g|h|i)|1|2|3|4|5|6|7|8");
        let expected: (bool, String) = (
            false,
            "(?:((?:a|b|c|d|e|f|g|h)|(?:i))|1|2|3|4|5|6|7)|(?:8)".to_string(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_ignores_bars_in_class_and_after_backslash() {
        let actual: (bool, String) = regrouped(r"[|||||||||]\|\|\|\|\|\|\|\|\||[\]|]");
        let expected: (bool, String) = (true, r"[|||||||||]\|\|\|\|\|\|\|\|\||[\]|]".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_splits_unclosed_group_to_end() {
        let actual: (bool, String) = regrouped("(a|b|c|d|e|f|g|h|i");
        let expected: (bool, String) = (false, "((?:a|b|c|d|e|f|g|h)|(?:i)".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_keeps_text_after_unmatched_close() {
        let actual: (bool, String) = regrouped("a|b|c|d|e|f|g|h|i)|1|2|3|4|5|6|7|8|9");
        let expected: (bool, String) = (
            false,
            "(?:a|b|c|d|e|f|g|h)|(?:i))|1|2|3|4|5|6|7|8|9".to_string(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn regroup_keeps_non_ascii_text() {
        let actual: (bool, String) = regrouped("é|ü|\\ß|[ø|]|a|b|c|d|\u{1F600}");
        let expected: (bool, String) =
            (false, "(?:é|ü|\\ß|[ø|]|a|b|c|d)|(?:\u{1F600})".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn regrouped_patterns_match_and_capture_like_originals() {
        let groups = |regex: &regress::Regex, text: &str| -> Option<Vec<Option<Range<usize>>>> {
            regex.find(text).map(|m| {
                std::iter::once(Some(m.range()))
                    .chain(m.groups().skip(1))
                    .collect()
            })
        };
        let patterns: [&str; 7] = [
            "^(?:(a)|(b)|(c)|(d)|(e)|(f)|(g)|(h)|(i)|(j))$",
            "x|xy|xyz|xyzw|y|yz|z|zw|w|xyzwx",
            "(?<=a|b|c|d|e|f|g|h|i)z",
            "(a)|(b)|(c)|(d)|(e)|(f)|(g)|(h)|(i)\\9",
            "(?<n>a)|(?<n>b)|(?<n>c)|(?<n>d)|(?<n>e)|(?<n>f)|(?<n>g)|(?<n>h)|(?<n>i)",
            "|||||||||a",
            "^(?:a|b|c|d|e|f|g|h|i)+$",
        ];
        let texts: [&str; 9] = ["a", "i", "j", "xyzwx", "iz", "ii", "abcdefghi", "", "q"];
        let mut mismatches: Vec<(&str, &str)> = Vec::new();
        for pattern in patterns {
            let original: regress::Regex =
                regress::Regex::with_flags(pattern, "u").expect("valid pattern");
            let compiled = compile(pattern).expect("valid pattern");
            let regrouped: &regress::Regex = compiled.regex();
            for text in texts {
                if groups(regrouped, text) != groups(&original, text) {
                    mismatches.push((pattern, text));
                }
            }
        }
        let expected: Vec<(&str, &str)> = Vec::new();
        assert_eq!(expected, mismatches);
    }

    #[test]
    fn regrouped_invalid_patterns_stay_invalid() {
        let patterns: [&str; 6] = [
            "(?<a|b>x)|1|2|3|4|5|6|7|8",
            "\\k<a|b>|1|2|3|4|5|6|7|8",
            "\\u{1|2}|1|2|3|4|5|6|7|8",
            "(?x|y)|1|2|3|4|5|6|7|8",
            "(?<n>a)(?<n>b)|1|2|3|4|5|6|7|8",
            "((a|b|c|d|e|f|g|h|i)",
        ];
        let actual: Vec<bool> = patterns.iter().map(|p| compile(p).is_ok()).collect();
        let expected: Vec<bool> = vec![false; patterns.len()];
        assert_eq!(expected, actual);
    }

    #[test]
    fn regrouping_counts_towards_regress_nesting_limit() {
        // The pattern's disjunction and 255 groups fill `regress`'s 256 levels: eight
        // alternatives in the innermost group fit, nine need one more level.
        let nested = |alternatives: &str| -> String {
            format!("{}{alternatives}{}", "(?:".repeat(255), ")".repeat(255))
        };
        let actual: (bool, bool) = (
            compile(&nested("a|b|c|d|e|f|g|h")).is_ok(),
            compile(&nested("a|b|c|d|e|f|g|h|i")).is_ok(),
        );
        let expected: (bool, bool) = (true, false);
        assert_eq!(expected, actual);
    }

    /// Whether `pattern` compiles, and if so whether it finds a match in `text`.
    fn finds(pattern: &str, text: &str) -> Result<bool, String> {
        compile(pattern)
            .map(|regex| regex.is_match(text).expect("within the memory limit"))
            .map_err(|error| error.to_string())
    }

    #[test]
    fn rewrite_escapes_identity_escape_outside_class() {
        let actual: Option<String> = rewrite(r"^a\-b\:c$");
        let expected: Option<String> = Some(r"^a\u{2D}b\u{3A}c$".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_escapes_identity_escape_inside_class() {
        let actual: Option<String> = rewrite(r#"[\:\"\-]"#);
        let expected: Option<String> = Some(r"[\u{3A}\u{22}\-]".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_escapes_astral_identity_escape() {
        let actual: Option<String> = rewrite("\\\u{1F600}");
        let expected: Option<String> = Some(r"\u{1F600}".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_escapes_lone_brackets_and_braces() {
        let actual: Option<String> = rewrite("^]a{b}{,1}$");
        let expected: Option<String> = Some(r"^\]a\{b\}\{,1\}$".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_keeps_braced_quantifiers() {
        let actual: Option<String> = rewrite(r"a{2}b{1,}c{1,3}\:");
        let expected: Option<String> = Some(r"a{2}b{1,}c{1,3}\u{3A}".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_keeps_braces_of_code_point_and_property_escapes() {
        let actual: Option<String> = rewrite(r"\u{3A}\p{L}\P{Lu}[\p{N}]]");
        let expected: Option<String> = Some(r"\u{3A}\p{L}\P{Lu}[\p{N}]\]".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_keeps_brackets_and_braces_inside_class() {
        let actual: Option<String> = rewrite(r"[{}[]");
        let expected: Option<String> = None;
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_keeps_id_continue_escapes() {
        let actual: Option<String> = rewrite(r"\a\_\e\d\cA\k<n>\1");
        let expected: Option<String> = None;
        assert_eq!(expected, actual);
    }

    #[test]
    fn rewrite_keeps_trailing_backslash() {
        let actual: Option<String> = rewrite(r"]\");
        let expected: Option<String> = Some(r"\]\".to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn compile_reports_error_for_pattern_as_written() {
        let actual: Result<bool, String> = finds(r"\-(", "");
        let expected: Result<bool, String> = Err(regress::Regex::with_flags(r"\-(", "u")
            .expect_err("invalid under u")
            .to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn compile_rejects_quantifier_with_nothing_to_repeat() {
        let actual: bool = compile("{1}]").is_err();
        let expected: bool = true;
        assert_eq!(expected, actual);
    }

    /// Each surrogate escape case whose verdict differs from Node.js's, with the verdict found.
    #[test]
    fn surrogate_escapes_match_like_node_with_u_flag() {
        let expected: Vec<(&str, &str, Result<bool, String>)> = Vec::new();
        let actual: Vec<(&str, &str, Result<bool, String>)> = SURROGATE_ESCAPE_CASES
            .iter()
            .map(|&(pattern, text, verdict)| (pattern, text, verdict, finds(pattern, text)))
            .filter(|(_, _, verdict, found)| found.as_ref() != Ok(verdict))
            .map(|(pattern, text, _, found)| (pattern, text, found))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn without_lone_surrogates_replaces_lone_escapes_outside_classes() {
        let expected: Vec<&str> = vec![
            r"^a[]*$",
            r"[]?",
            r"[][]",
            r"a[]{0,2}b",
            r"[]+[]",
            r"([]|a)",
        ];
        let actual: Vec<Cow<'_, str>> = [
            r"^a\ud83d*$",
            r"\u{D83D}?",
            r"\u{d83d}\u{de00}",
            r"a\ude00{0,2}b",
            r"\ud83d+\u{0dfff}",
            r"(\udbff|a)",
        ]
        .iter()
        .map(|pattern| without_lone_surrogates(pattern))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn without_lone_surrogates_keeps_pairs_classes_and_other_escapes() {
        let patterns: [&str; 10] = [
            r"\ud83d\ude00",
            r"\ud83d\ude00*",
            r"[\ud83d]*",
            r"[\ud800-\udbff]",
            r"[a-\u{d83d}]",
            r"\u{1F600}",
            r"\u0041",
            r"\\ud83d",
            r"\u{}\u12\u{d83d",
            r"[\]\ud83d]",
        ];
        let expected: Vec<bool> = vec![true; patterns.len()];
        let actual: Vec<bool> = patterns
            .iter()
            .map(|pattern| matches!(without_lone_surrogates(pattern), Cow::Borrowed(_)))
            .collect();
        assert_eq!(expected, actual);
    }

    /// `count` alternatives `(?<n>…)`, one per letter from `a`, in a non-capturing group.
    fn shared_name_groups(count: usize) -> String {
        let alternatives: Vec<String> = (b'a'..)
            .take(count)
            .map(|letter| format!("(?<n>{})", char::from(letter)))
            .collect();
        format!("(?:{})", alternatives.join("|"))
    }

    #[test]
    fn expand_shared_name_backreferences_concatenates_the_groups() {
        let expected: String = format!(
            "(x){}(?:\\2\\3\\4\\5\\6\\7\\8\\9\\10)+[\\k<n>]\\\\k<n>",
            shared_name_groups(9)
        );
        let pattern: String = format!("(x){}\\k<n>+[\\k<n>]\\\\k<n>", shared_name_groups(9));
        let actual: Cow<'_, str> = expand_shared_name_backreferences(&pattern);
        assert_eq!(expected, actual);
    }

    #[test]
    fn expand_shared_name_backreferences_counts_groups_like_regress() {
        let expected: String = format!(
            "(?:a)(?=b)(?<=c)(?<!d)(?i:e)[(]\\)((f)){}(?:\\3\\4\\5\\6\\7\\8\\9\\10\\11)",
            shared_name_groups(9)
        );
        let pattern: String = format!(
            "(?:a)(?=b)(?<=c)(?<!d)(?i:e)[(]\\)((f)){}\\k<n>",
            shared_name_groups(9)
        );
        let actual: Cow<'_, str> = expand_shared_name_backreferences(&pattern);
        assert_eq!(expected, actual);
    }

    #[test]
    fn expand_shared_name_backreferences_keeps_other_backreferences() {
        let patterns: [String; 5] = [
            format!("{}\\k<m>", shared_name_groups(9)),
            format!("{}\\k<n", shared_name_groups(9)),
            format!("{}(?<\\u006E>z)\\k<n>", shared_name_groups(9)),
            shared_name_groups(9),
            format!("{}\\k<n>", "(?<n>a)"),
        ];
        let expected: Vec<bool> = vec![true; patterns.len()];
        let actual: Vec<bool> = patterns
            .iter()
            .map(|pattern| matches!(expand_shared_name_backreferences(pattern), Cow::Borrowed(_)))
            .collect();
        assert_eq!(expected, actual);
    }

    /// A backreference to groups of one name matches as ECMA-262 says (checked against Node): the
    /// participating group's capture, and nothing for the groups that did not take part.
    #[test]
    fn shared_name_backreferences_match_like_ecma_262() {
        let cases: [(&str, &str, bool); 13] = [
            (r"^(?:(?<n>a)|(?<n>b))\k<n>$", "aa", true),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>$", "bb", true),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>$", "a", false),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>$", "b", false),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>$", "ab", false),
            (r"^(?:(a)|(b))+\1\2$", "abb", true),
            (r"^(?:(a)|(b))+\1\2$", "ab", false),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>*$", "a", true),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>*$", "baa", false),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>*$", "bbb", true),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>5$", "aa5", true),
            (r"^(?:(?<n>a)|(?<n>b))\k<n>5$", "a5", false),
            (r"^(?:(?<n>a)|(?<n>b)|z)\k<n>$", "z", true),
        ];
        let mut mismatches: Vec<(&str, &str, bool)> = Vec::new();
        for (pattern, text, expected) in cases {
            let regex: EcmaRegex = compile(pattern).expect("compiles");
            if regex.regex().find(text).is_some() != expected {
                mismatches.push((pattern, text, expected));
            }
        }
        let expected: Vec<(&str, &str, bool)> = Vec::new();
        assert_eq!(expected, mismatches);
    }

    /// Whether each of `patterns` compiles.
    fn compiles(patterns: &[&str]) -> Vec<(String, bool)> {
        patterns
            .iter()
            .map(|pattern| (pattern.to_string(), compile(pattern).is_ok()))
            .collect()
    }

    /// Each pattern with the same verdict.
    fn all(patterns: &[&str], verdict: bool) -> Vec<(String, bool)> {
        patterns
            .iter()
            .map(|pattern| (pattern.to_string(), verdict))
            .collect()
    }

    /// ECMA-262 refuses a quantified `\b` or `\B` with the `u` flag and without it (Node: "Nothing
    /// to repeat" for every one).
    #[test]
    fn compile_rejects_quantified_word_boundary() {
        let patterns: [&str; 22] = [
            r"a\b+",
            r"\B{2}",
            r"\b*",
            r"\b?",
            r"\B+",
            r"\B*?",
            r"\b+?",
            r"\b{1,}",
            r"\b{1,2}",
            r"\B{0}",
            r"(a\b*)",
            r"x|\b?",
            r"\-\b+",
            r"]\B{2}",
            r"\\\b+",
            r"\c\b+",
            r"[\]\b]+\b+",
            r"\b{2,3}?",
            r"\b??",
            r"é\b+",
            r"😀\B*",
            r"\uD83D\uDE00\b+",
        ];
        let actual: Vec<(String, bool)> = compiles(&patterns);
        let expected: Vec<(String, bool)> = all(&patterns, false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn compile_reports_quantified_word_boundary_like_quantified_anchor() {
        let actual: Result<bool, String> = finds(r"\b+", "");
        let expected: Result<bool, String> = finds("^*", "");
        assert_eq!(expected, actual);
    }

    /// A word boundary that is not quantified, a `\b` (backspace) in a class, an escaped
    /// backslash before `b`, a quantified group holding `\b`, and a `{` after `\b` that starts no
    /// quantifier (Annex B `ExtendedPatternCharacter`) are all valid ECMA-262 without `u`.
    #[test]
    fn compile_accepts_unquantified_word_boundary() {
        let patterns: [&str; 12] = [
            r"\b",
            r"\bx+",
            r"\Ba?",
            r"[\b]+",
            r"\\b+",
            r"(?:\b)+",
            r"\b{",
            r"\b{,2}",
            r"\cb+",
            r"[\]\b]",
            r"\b{a}",
            r"(?i:\b)+",
        ];
        let actual: Vec<(String, bool)> = compiles(&patterns);
        let expected: Vec<(String, bool)> = all(&patterns, true);
        assert_eq!(expected, actual);
    }

    /// Every other quantified assertion is refused too: anchors and lookbehinds in both grammars,
    /// lookaheads under `u` (the Annex B `QuantifiableAssertion` is left out, see the module docs).
    #[test]
    fn compile_rejects_other_quantified_assertions() {
        let patterns: [&str; 10] = [
            "^*",
            "$+",
            "^{2}",
            "a$?",
            "(?=a)*",
            "(?!a)+",
            "(?=a){2}",
            r"\-(?=a)*",
            "(?<=a)*",
            "(?<!a)?",
        ];
        let actual: Vec<(String, bool)> = compiles(&patterns);
        let expected: Vec<(String, bool)> = all(&patterns, false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn compile_rejects_escape_turned_into_group_syntax() {
        // `(?\<a>b)` is invalid; the escape must not turn into the `(?<` of a named group.
        let actual: bool = compile(r"(?\<a>b)").is_err();
        let expected: bool = true;
        assert_eq!(expected, actual);
    }

    #[test]
    fn identity_escape_in_class_is_a_member_not_a_range() {
        let actual: Result<bool, String> = finds(r"^[a\:z]$", "m");
        let expected: Result<bool, String> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dot_matches_astral_code_point() {
        let actual: Result<bool, String> = finds(r"^.$", "\u{1F600}");
        let expected: Result<bool, String> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn dot_matches_astral_code_point_next_to_rewritten_escape() {
        let actual: Result<bool, String> = finds(r"^\-.$", "-\u{1F600}");
        let expected: Result<bool, String> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn property_escape_matches_letter() {
        let actual: Result<bool, String> = finds(r"^\p{L}\:$", "\u{e9}:");
        let expected: Result<bool, String> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn property_escape_rejects_digit() {
        let actual: Result<bool, String> = finds(r"^\p{L}\:$", "1:");
        let expected: Result<bool, String> = Ok(false);
        assert_eq!(expected, actual);
    }

    #[test]
    fn code_point_escape_matches_astral_code_point() {
        let actual: Result<bool, String> = finds(r"^\u{1F600}\-$", "\u{1F600}-");
        let expected: Result<bool, String> = Ok(true);
        assert_eq!(expected, actual);
    }

    #[test]
    fn case_insensitive_group_folds_non_ascii() {
        let actual: Result<bool, String> = finds(r"^(?i:\u{e9})\-$", "\u{c9}-");
        let expected: Result<bool, String> = Ok(true);
        assert_eq!(expected, actual);
    }

    /// Every pattern of up to `TOKENS_LEN` tokens that compiles only after rewriting is valid
    /// without the `u` flag and matches every test text exactly as it does there: same match,
    /// same groups. On ASCII text and these tokens the two modes have the same meaning, so this
    /// checks the rewrite is an equivalence.
    #[test]
    fn rewritten_patterns_match_like_non_unicode_mode() {
        const TOKENS: [&str; 17] = [
            "a", "-", ":", "]", "[", "{", "}", "1", ",", "^", "$", "(", ")", "|", "*", r"\-", r"\:",
        ];
        const TOKENS_LEN: usize = 4;
        const TEXT_CHARS: [char; 7] = ['a', '-', ':', ']', '{', '}', '1'];
        let mut texts: Vec<String> = vec![String::new()];
        let mut layer: Vec<String> = vec![String::new()];
        for _ in 0..3 {
            layer = layer
                .iter()
                .flat_map(|prefix| TEXT_CHARS.iter().map(move |c| format!("{prefix}{c}")))
                .collect();
            texts.extend(layer.iter().cloned());
        }
        let groups = |regex: &regress::Regex, text: &str| -> Option<Vec<Option<Range<usize>>>> {
            regex.find(text).map(|m| m.groups().collect())
        };
        let mut mismatches: Vec<(String, String)> = Vec::new();
        let mut patterns: Vec<String> = vec![String::new()];
        for _ in 0..TOKENS_LEN {
            patterns = patterns
                .iter()
                .flat_map(|prefix| TOKENS.iter().map(move |t| format!("{prefix}{t}")))
                .collect();
            for pattern in &patterns {
                if regress::Regex::with_flags(pattern, "u").is_ok() {
                    continue;
                }
                let Ok(rewritten) = compile(pattern) else {
                    continue;
                };
                let Ok(original) = regress::Regex::with_flags(pattern, "") else {
                    mismatches.push((pattern.clone(), "invalid without u".to_string()));
                    continue;
                };
                for text in &texts {
                    if groups(rewritten.regex(), text) != groups(&original, text) {
                        mismatches.push((pattern.clone(), text.clone()));
                    }
                }
            }
        }
        let expected: Vec<(String, String)> = Vec::new();
        assert_eq!(expected, mismatches);
    }

    #[test]
    fn has_nested_loops_finds_repeated_group_or_backreference_in_repeated_group() {
        let patterns: [&str; 12] = [
            "(?:(?:a?b?)?c)*",
            "((ab)+)?",
            "(?:(?:ab){2}){3}",
            "(?:(?:ab)+c){2,}",
            "(?:x(?:ab){1,3})?",
            "(?:x(?:ab)??)*",
            "(?:(?=(?:ab)+c)ab)+",
            "(?:((?:ab)*))+",
            "(a)(?:\\1+b)*",
            "(?<n>a)(?:\\k<n>*b)+",
            "(?<n>a)(?:b\\k<n>{2})?",
            "[(]((?:ab)+c)*",
        ];
        let actual: Vec<(&str, bool)> =
            patterns.iter().map(|p| (*p, has_nested_loops(p))).collect();
        let expected: Vec<(&str, bool)> = patterns.iter().map(|p| (*p, true)).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn has_nested_loops_ignores_single_loops_and_literal_parentheses() {
        let patterns: [&str; 14] = [
            "",
            "^a*b+c?$",
            "(?:a*b)*",
            "(?:ab)*(?:cd)*",
            "(?:(?:ab)c)*",
            "(?:ab){2}",
            "(a)\\1*",
            "(?:a\\1b)*(a)",
            "\\((?:ab)*\\)*",
            "[()*](?:ab)*[)]*",
            "(?:ab)*\\k<n>(?<n>c)",
            "(?:a{)*",
            "(?:ab)*)*",
            "((?:ab)c\\)*",
        ];
        let actual: Vec<(&str, bool)> =
            patterns.iter().map(|p| (*p, has_nested_loops(p))).collect();
        let expected: Vec<(&str, bool)> = patterns.iter().map(|p| (*p, false)).collect();
        assert_eq!(expected, actual);
    }

    /// Patterns with a loop inside a loop match as ECMA-262 does (verdicts from V8's
    /// `new RegExp(pattern, "u").test(text)`), including those `regress`'s backtracker answered
    /// wrongly or never finished.
    #[test]
    fn nested_loop_patterns_match_like_ecma_262() {
        let cases: [(&str, &str, bool); 27] = [
            ("(?:(?:a?b?)?c)*(?=x)", "ac", false),
            ("(?:(?:a?b?)?c)*(?=x)", "acx", true),
            ("(?:(?:a?b?)?c)*(?=x)", "abcbcx", true),
            ("^(?:(?:a?b*)?c)*$", "acé", false),
            ("^(?:(?:a?b*)?c)*$", "acbbcé", false),
            ("^(?:(?:a?b*)?c)*$", "acbbc", true),
            ("^(?:(?:a?b*)?c)*$é", "acbbcé", false),
            ("(?:(?:a?b*)?)*(?=x)", "a", false),
            ("(?:(?:a?b*)?)*(?=x)", "abx", true),
            ("(?:(?:a|)*b)*x", "ab", false),
            ("(?:(?:a|)*b)*x", "abx", true),
            ("(?:(?:a|)*b)*x", "é", false),
            ("(?:(?:a?a){2})+a", "aaa", true),
            ("(?:(?:a?a){2})+a", "éaaa", true),
            ("^(?:(?:a?a){2})+a$", "éaaa", false),
            ("^(?:(?:a?a){2})+a$", "aaaa", true),
            ("^(?:(?:ab){1,2}c)+$", "ababcabcé", false),
            ("^(?:(?:ab){1,2}c)+$", "ababc", true),
            ("^(?:(?:ab){1,2}c)+$", "abababc", false),
            (
                r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$",
                "é-x.b.com",
                true,
            ),
            (
                r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$",
                "é-.b.com",
                false,
            ),
            (r"^(?:(a)|b)+\1$", "éaba", false),
            (r"^(?:(a+)x)+\1$", "aaxaxa", true),
            (r"^(?:(a+)x)+\1$", "aaxaxaa", false),
            ("(?:(?=(?:ab)+c)ab)+c", "ababcé", true),
            ("^(?:x(?:ab)??)*$", "xabxé", false),
            ("^(?:x(?:ab)??)*$", "xabx", true),
        ];
        let actual: Vec<(&str, &str, bool)> = cases
            .iter()
            .map(|&(pattern, text, _)| {
                let regex = compile(pattern).expect("valid pattern").on_regress();
                (
                    pattern,
                    text,
                    regex.is_match(text).expect("within the memory limit"),
                )
            })
            .collect();
        let expected: Vec<(&str, &str, bool)> = cases.to_vec();
        assert_eq!(expected, actual);
    }

    /// A pattern that compiles only after the rewrite is scanned in its rewritten form: the lone
    /// `}` becomes `\}`, and the loops inside it are still found.
    #[test]
    fn rewritten_nested_loop_pattern_matches_like_ecma_262() {
        let actual: (Option<bool>, Option<bool>) = (
            compile("(?:(?:a?b?)?c})*(?=x)")
                .expect("valid pattern")
                .is_match("ac}"),
            compile("(?:(?:a?b?)?c})*(?=x)")
                .expect("valid pattern")
                .is_match("ac}x"),
        );
        let expected: (Option<bool>, Option<bool>) = (Some(false), Some(true));
        assert_eq!(expected, actual);
    }

    #[test]
    fn pattern_shape_counts_groups_and_quantifiers() {
        let patterns: [&str; 6] = [
            r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$",
            "(?:(?:ab)+.*)+(?=y)",
            r"(?<n>a)(?:\k<n>*b)+?",
            r"\(a+\)[+*?{]{2}(?<!x)",
            "(?:a{)*",
            "",
        ];
        let actual: Vec<(&str, PatternShape)> =
            patterns.iter().map(|p| (*p, PatternShape::of(p))).collect();
        let shape = |nested_loops: bool, groups: usize, quantifiers: usize| PatternShape {
            nested_loops,
            groups,
            quantifiers,
        };
        let expected: Vec<(&str, PatternShape)> = patterns
            .iter()
            .copied()
            .zip([
                shape(true, 2, 5),
                shape(true, 0, 3),
                shape(true, 1, 3),
                shape(false, 0, 2),
                shape(false, 0, 1),
                shape(false, 0, 0),
            ])
            .collect();
        assert_eq!(expected, actual);
    }

    /// The hostname pattern costs 32 bytes per byte for each of its 8 units (the position, 2
    /// groups, 5 quantifiers): the limit admits 262,144 bytes and refuses one more. A pattern
    /// without a loop inside a loop runs on the backtracker whatever the length.
    #[test]
    fn pikevm_memory_limit_refuses_only_strings_over_estimate() {
        let hostname = compile(r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$")
            .expect("valid")
            .on_regress();
        let single = compile("^(?:ab)+é$").expect("valid").on_regress();
        let longest: usize = PIKEVM_MEMORY_LIMIT / (32 * 8);
        let within: String = format!("é{}", "a".repeat(longest - 2));
        let over: String = format!("é{}", "a".repeat(longest - 1));
        let actual: (
            usize,
            Option<bool>,
            Option<bool>,
            Option<bool>,
            Option<bool>,
        ) = (
            longest,
            hostname.is_match(&within),
            hostname.is_match(&over),
            hostname.is_match("é-x.b.com"),
            single.is_match(&format!("{}é", "ab".repeat(1 << 20))),
        );
        let expected: (
            usize,
            Option<bool>,
            Option<bool>,
            Option<bool>,
            Option<bool>,
        ) = (262_144, Some(false), None, Some(true), Some(true));
        assert_eq!(expected, actual);
    }

    /// Ambiguous loops in the regular subset go to the automaton, which answers in one pass over
    /// the text; the old engine backtracked through every way to split the a's once the text held
    /// a non-ASCII character.
    #[test]
    fn ambiguous_loops_are_matched_by_the_automaton() {
        let patterns: [&str; 8] = [
            "^(a+)+b$",
            "^(a*)*b$",
            "^(a|aa)+b$",
            "^(a|a)*b$",
            "^((a+)+)+b$",
            "^(?:(?:a?b?)?c)*$",
            "^(?<n>a+)+é$",
            r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$",
        ];
        let text: String = format!("{}é", "a".repeat(1 << 20));
        let actual: Vec<(&str, bool, Option<bool>)> = patterns
            .iter()
            .map(|&pattern| {
                let regex = compile(pattern).expect("valid pattern");
                (pattern, regex.is_linear(), regex.is_match(&text))
            })
            .collect();
        let expected: Vec<(&str, bool, Option<bool>)> = patterns
            .iter()
            .map(|&pattern| (pattern, true, Some(pattern == "^(?<n>a+)+é$")))
            .collect();
        assert_eq!(expected, actual);
    }
}
