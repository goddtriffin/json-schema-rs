//! The rules of the `validator` and `garde` crates (`#[validate(...)]`, `#[garde(...)]`), read as the
//! JSON Schema constraints that say the same or less.
//!
//! One rule decides everything here: **no value those crates accept may fail a constraint.** A rule
//! with no exact form becomes the nearest looser one, or nothing. The attributes belong to those crates, so
//! what is not understood is ignored, never an error.
//!
//! What a rule means depends on the field's type (`length` counts a string's characters and a list's
//! items), which is known by its written name only, as elsewhere in the reader.

use crate::model::{Constraints, NumericLiteral, Validation};
use crate::reader::{is_option_type, numeric_literal, optional_inner_type, ungrouped_type};
use proc_macro2::token_stream::IntoIter;
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::{Attribute, Expr, Field, LitStr, Meta, Type};

/// One argument of an attribute's list: `email`, `length(min = 1)` or `skip = false`.
struct Rule {
    /// Its name.
    name: String,
    /// What follows the name.
    value: RuleValue,
}

/// What follows a rule's name.
enum RuleValue {
    /// Nothing.
    None,
    /// `(...)`.
    List(TokenStream),
    /// `= ...`.
    Is(Vec<TokenTree>),
}

impl Rule {
    /// Whether it is written as `= false` or `= "false"`, which turns a flag of `validator` off.
    #[inline]
    fn is_off(&self) -> bool {
        let RuleValue::Is(tokens) = &self.value else {
            return false;
        };
        match tokens.as_slice() {
            [TokenTree::Ident(word)] => word == "false",
            tokens => text(tokens).is_some_and(|word: String| word == "false"),
        }
    }

    /// The rules in its parentheses.
    #[inline]
    fn list(&self) -> Vec<Rule> {
        match &self.value {
            RuleValue::List(tokens) => rules(tokens.clone()),
            RuleValue::None | RuleValue::Is(_) => Vec::new(),
        }
    }

    /// The string literal alone in its parentheses.
    #[inline]
    fn list_text(&self) -> Option<String> {
        match &self.value {
            RuleValue::List(tokens) => text(&flat(tokens.clone())),
            RuleValue::None | RuleValue::Is(_) => None,
        }
    }
}

/// The tokens of `stream`, those a macro grouped without brackets among them.
#[inline]
fn flat(stream: TokenStream) -> Vec<TokenTree> {
    let mut tokens: Vec<TokenTree> = Vec::new();
    let mut open: Vec<IntoIter> = vec![stream.into_iter()];
    while let Some(innermost) = open.last_mut() {
        match innermost.next() {
            None => {
                open.pop();
            }
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::None => {
                open.push(group.stream().into_iter());
            }
            Some(token) => tokens.push(token),
        }
    }
    tokens
}

/// The arguments of a list that read as a [`Rule`], in order.
#[inline]
fn rules(list: TokenStream) -> Vec<Rule> {
    flat(list)
        .split(|token: &TokenTree| matches!(token, TokenTree::Punct(p) if p.as_char() == ','))
        .filter_map(|argument: &[TokenTree]| {
            let (name, value): (&proc_macro2::Ident, RuleValue) = match argument {
                [TokenTree::Ident(name)] => (name, RuleValue::None),
                [TokenTree::Ident(name), TokenTree::Group(group)]
                    if group.delimiter() == Delimiter::Parenthesis =>
                {
                    (name, RuleValue::List(group.stream()))
                }
                [TokenTree::Ident(name), TokenTree::Punct(equals), value @ ..]
                    if equals.as_char() == '=' =>
                {
                    (name, RuleValue::Is(value.to_vec()))
                }
                _ => return None,
            };
            Some(Rule {
                name: name.to_string(),
                value,
            })
        })
        .collect()
}

/// The string literal `tokens` are.
#[inline]
fn text(tokens: &[TokenTree]) -> Option<String> {
    let [literal @ TokenTree::Literal(_)] = tokens else {
        return None;
    };
    let literal: LitStr = syn::parse2(literal.clone().into()).ok()?;
    Some(literal.value())
}

/// What `key = ...` holds in `list`.
#[inline]
fn value_of<'r>(list: &'r [Rule], key: &str) -> Option<&'r [TokenTree]> {
    list.iter().find_map(|rule: &Rule| match &rule.value {
        RuleValue::Is(tokens) if rule.name == key => Some(tokens.as_slice()),
        _ => None,
    })
}

/// The number `key` is in `list`, if it is a literal. A constant or an expression has no value the
/// reader knows, so its bound is left out.
#[inline]
fn number(list: &[Rule], key: &str) -> Option<NumericLiteral> {
    let tokens: &[TokenTree] = value_of(list, key)?;
    // Only a literal and its sign: a longer expression is not one, and may nest without a limit.
    let ([TokenTree::Literal(_)] | [TokenTree::Punct(_), TokenTree::Literal(_)]) = tokens else {
        return None;
    };
    let expr: Expr = syn::parse2(tokens.iter().cloned().collect()).ok()?;
    numeric_literal(&expr, key).ok()
}

/// The count `key` is in `list`, if it is a literal.
#[inline]
fn count(list: &[Rule], key: &str) -> Option<u64> {
    match number(list, key)? {
        NumericLiteral::Unsigned(count) => Some(count),
        NumericLiteral::Signed(_) | NumericLiteral::Float(_) => None,
    }
}

/// The least and the most a `length(...)` allows: `equal`, else `min` and `max`.
#[inline]
fn length(list: &[Rule]) -> (Option<u64>, Option<u64>) {
    if value_of(list, "equal").is_some() {
        let equal: Option<u64> = count(list, "equal");
        (equal, equal)
    } else {
        (count(list, "min"), count(list, "max"))
    }
}

/// What a type's written name says of its JSON.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A string.
    Text,
    /// An integer.
    Integer,
    /// An `f64`.
    Double,
    /// An `f32`.
    Single,
    /// An array of any length.
    List,
    /// An array of a fixed length.
    FixedList,
    /// A set; with `exact`, two different items are never one member.
    Set {
        /// See [`Kind::Set`].
        exact: bool,
    },
    /// A map; with `exact`, two different names are never one key.
    Map {
        /// See [`Kind::Map`].
        exact: bool,
    },
    /// Anything else, which no rule is read for.
    Other,
}

/// The formats of an email address.
const EMAIL: &[&str] = &["email"];
/// The formats of an IPv4 address.
const IPV4: &[&str] = &["ipv4"];
/// The formats of an IPv6 address.
const IPV6: &[&str] = &["ipv6"];
/// The formats of an IP address.
const IP: &[&str] = &["ipv4", "ipv6"];

/// The pointers `validator` and `garde` look through.
const POINTERS: [&str; 4] = ["Box", "Rc", "Arc", "Cow"];

/// `ty` without its parentheses, references and [`POINTERS`].
#[inline]
fn pointee(ty: &Type) -> &Type {
    let mut ty: &Type = ungrouped_type(ty);
    loop {
        let inner: &Type =
            match ty {
                Type::Reference(reference) => &reference.elem,
                Type::Path(path)
                    if path.path.segments.last().is_some_and(|last| {
                        POINTERS.iter().any(|name: &&str| last.ident == name)
                    }) =>
                {
                    optional_inner_type(ty)
                }
                _ => return ty,
            };
        let inner: &Type = ungrouped_type(inner);
        if std::ptr::eq(inner, ty) {
            return ty;
        }
        ty = inner;
    }
}

/// `ty` without its pointers and every `Option`: both crates pass `None` and check what `Some` holds.
#[inline]
fn checked_type(ty: &Type) -> &Type {
    let mut ty: &Type = pointee(ty);
    while is_option_type(ty) {
        let inner: &Type = pointee(optional_inner_type(ty));
        if std::ptr::eq(inner, ty) {
            return ty;
        }
        ty = inner;
    }
    ty
}

/// The name a path type ends in.
#[inline]
fn last_name(ty: &Type) -> Option<String> {
    match ungrouped_type(ty) {
        Type::Path(path) => Some(path.path.segments.last()?.ident.to_string()),
        _ => None,
    }
}

/// The [`Kind`] of `ty`, a [`checked_type`].
#[inline]
fn kind(ty: &Type) -> Kind {
    match ty {
        Type::Slice(_) => return Kind::List,
        Type::Array(_) => return Kind::FixedList,
        _ => {}
    }
    let Some(name) = last_name(ty) else {
        return Kind::Other;
    };
    match name.as_str() {
        "String" | "str" => Kind::Text,
        "f64" => Kind::Double,
        "f32" => Kind::Single,
        "Vec" | "VecDeque" | "LinkedList" | "BinaryHeap" => Kind::List,
        "HashSet" | "BTreeSet" | "IndexSet" => {
            let member: Option<String> = last_name(optional_inner_type(ty));
            Kind::Set {
                exact: member.is_some_and(|member: String| {
                    is_integer(&member) || matches!(member.as_str(), "String" | "bool" | "char")
                }),
            }
        }
        "HashMap" | "BTreeMap" | "IndexMap" => Kind::Map {
            exact: last_name(optional_inner_type(ty)).is_some_and(|key: String| key == "String"),
        },
        name if is_integer(name) => Kind::Integer,
        _ => Kind::Other,
    }
}

/// Whether `name` is a primitive integer type's.
#[inline]
fn is_integer(name: &str) -> bool {
    matches!(
        name,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
    )
}

/// The type `inner(...)` checks in `ty`, and whether it is `ty`'s items rather than `ty` itself: garde's
/// `inner` of an `Option` is what it holds.
#[inline]
fn inner_type(ty: &Type) -> Option<(&Type, bool)> {
    let ty: &Type = pointee(ty);
    if is_option_type(ty) {
        return Some((optional_inner_type(ty), false));
    }
    match (kind(ty), ty) {
        (_, Type::Slice(slice)) => Some((&slice.elem, true)),
        (_, Type::Array(array)) => Some((&array.elem, true)),
        (Kind::List, _) => Some((optional_inner_type(ty), true)),
        _ => None,
    }
}

/// The nearest `f64` halfway from `bound` to the next `f32` below it (above, if `up`).
///
/// An `f32` field is checked after its JSON number is rounded to an `f32`, so numbers a little past the
/// bound pass. `None` beyond the finite numbers.
#[inline]
fn rounded_from(bound: NumericLiteral, up: bool) -> Option<NumericLiteral> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the crates compare with this `f32`"
    )]
    let bound: f32 = as_f64(bound) as f32;
    let next: f32 = if up {
        bound.next_up()
    } else {
        bound.next_down()
    };
    let halfway: f64 = f64::midpoint(f64::from(bound), f64::from(next));
    halfway
        .is_finite()
        .then_some(NumericLiteral::Float(halfway))
}

/// `literal` as the nearest `f64`.
#[inline]
fn as_f64(literal: NumericLiteral) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "the nearest is what is asked")]
    match literal {
        NumericLiteral::Unsigned(n) => n as f64,
        NumericLiteral::Signed(n) => n as f64,
        NumericLiteral::Float(n) => n,
    }
}

/// Raises the lower bound `slot` to `bound`.
#[inline]
fn raise(slot: &mut Option<NumericLiteral>, bound: Option<NumericLiteral>) {
    if let Some(bound) = bound
        && slot.is_none_or(|old: NumericLiteral| as_f64(old) < as_f64(bound))
    {
        *slot = Some(bound);
    }
}

/// Lowers the upper bound `slot` to `bound`.
#[inline]
fn lower(slot: &mut Option<NumericLiteral>, bound: Option<NumericLiteral>) {
    if let Some(bound) = bound
        && slot.is_none_or(|old: NumericLiteral| as_f64(old) > as_f64(bound))
    {
        *slot = Some(bound);
    }
}

/// Narrows the counts `least` and `most` to `min` and `max`.
#[inline]
fn narrow(
    (least, most): (&mut Option<u64>, &mut Option<u64>),
    (min, max): (Option<u64>, Option<u64>),
) {
    *least = (*least).max(min);
    *most = match (*most, max) {
        (Some(old), Some(new)) => Some(old.min(new)),
        (old, new) => old.or(new),
    };
}

impl Constraints {
    /// Adds a `range(...)` of a `kind` with these bounds.
    #[inline]
    fn add_range(&mut self, kind: Kind, list: &[Rule], (min, max): (&str, &str)) {
        let (mut minimum, mut maximum): (Option<NumericLiteral>, Option<NumericLiteral>) =
            (number(list, min), number(list, max));
        match kind {
            Kind::Integer | Kind::Double => {}
            Kind::Single => {
                minimum = minimum.and_then(|bound: NumericLiteral| rounded_from(bound, false));
                maximum = maximum.and_then(|bound: NumericLiteral| rounded_from(bound, true));
            }
            _ => return,
        }
        raise(&mut self.minimum, minimum);
        lower(&mut self.maximum, maximum);
        raise(&mut self.exclusive_minimum, number(list, "exclusive_min"));
        lower(&mut self.exclusive_maximum, number(list, "exclusive_max"));
    }

    /// Adds a `length(...)` of a list, set or map with these bounds.
    #[inline]
    fn add_item_count(&mut self, kind: Kind, (min, max): (Option<u64>, Option<u64>)) {
        match kind {
            Kind::List | Kind::Set { exact: true } => {
                narrow((&mut self.min_items, &mut self.max_items), (min, max));
            }
            // Several items may be one member: there are at least as many of them.
            Kind::Set { exact: false } => {
                narrow((&mut self.min_items, &mut self.max_items), (min, None));
            }
            Kind::Map { exact } => narrow(
                (&mut self.min_properties, &mut self.max_properties),
                (min, max.filter(|_: &u64| exact)),
            ),
            // The type fixes the length already.
            Kind::FixedList
            | Kind::Text
            | Kind::Integer
            | Kind::Double
            | Kind::Single
            | Kind::Other => {}
        }
    }

    /// Adds one of `formats`. A string of two is not a thing one keyword says: the first stays.
    #[inline]
    fn add_format(&mut self, formats: &'static [&'static str]) {
        if self.formats.is_empty() {
            self.formats = formats;
        }
    }

    /// Adds a pattern, once.
    #[inline]
    fn add_pattern(&mut self, pattern: Option<String>) {
        if let Some(pattern) = pattern
            && !self.patterns.contains(&pattern)
        {
            self.patterns.push(pattern);
        }
    }

    /// Excludes the strings with `part` in them.
    #[inline]
    fn exclude(&mut self, part: &str) {
        match &mut self.excluded {
            Some(excluded) => {
                excluded.push('|');
                excluded.push_str(&escaped(part));
            }
            None => self.excluded = Some(escaped(part)),
        }
    }

    /// Adds one of `validator`'s rules, on a value of `kind`.
    #[inline]
    fn add_validator_rule(&mut self, kind: Kind, rule: &Rule) {
        let list: Vec<Rule> = rule.list();
        match (rule.name.as_str(), kind) {
            ("range", _) => self.add_range(kind, &list, ("min", "max")),
            // `validator` counts a string's `char`s, as JSON Schema does.
            ("length", Kind::Text) => {
                narrow((&mut self.min_length, &mut self.max_length), length(&list));
            }
            ("length", _) => self.add_item_count(kind, length(&list)),
            ("email", Kind::Text) => self.add_format(EMAIL),
            ("ip", Kind::Text) => {
                let asks = |key: &str| {
                    list.iter()
                        .any(|version: &Rule| version.name == key && !version.is_off())
                };
                self.add_format(match (asks("v4"), asks("v6")) {
                    (true, false) => IPV4,
                    (false, true) => IPV6,
                    _ => IP,
                });
            }
            ("contains", Kind::Text) => {
                self.add_pattern(value_of(&list, "pattern").and_then(text).map(containing));
            }
            ("does_not_contain", Kind::Text) => {
                if let Some(part) = value_of(&list, "pattern").and_then(text) {
                    self.exclude(&part);
                }
            }
            ("non_control_character", Kind::Text) => {
                self.add_pattern(Some(r"^[^\x00-\x1F\x7F-\x9F]*$".to_owned()));
            }
            _ => {}
        }
    }

    /// Adds one of `garde`'s rules, on a value of `kind`.
    #[inline]
    fn add_garde_rule(&mut self, kind: Kind, rule: &Rule) {
        match (rule.name.as_str(), kind) {
            ("range", _) => {
                let list: Vec<Rule> = rule.list();
                if value_of(&list, "equal").is_some() {
                    self.add_range(kind, &list, ("equal", "equal"));
                } else {
                    self.add_range(kind, &list, ("min", "max"));
                }
            }
            ("length", Kind::Text) => {
                let list: Vec<Rule> = rule.list();
                let mode: Option<&str> = list
                    .iter()
                    .find(|argument: &&Rule| matches!(argument.value, RuleValue::None))
                    .map(|argument: &Rule| argument.name.as_str());
                narrow(
                    (&mut self.min_length, &mut self.max_length),
                    text_length(mode, length(&list)),
                );
            }
            ("length", _) => self.add_item_count(kind, length(&rule.list())),
            ("email", Kind::Text) => self.add_format(EMAIL),
            ("ip", Kind::Text) => self.add_format(IP),
            ("ipv4", Kind::Text) => self.add_format(IPV4),
            ("ipv6", Kind::Text) => self.add_format(IPV6),
            ("ascii", Kind::Text) => self.add_pattern(Some(r"^[\x00-\x7F]*$".to_owned())),
            ("contains", Kind::Text) => self.add_pattern(rule.list_text().map(containing)),
            ("prefix", Kind::Text) => self.add_pattern(
                rule.list_text()
                    .map(|part: String| format!("^{}", escaped(&part))),
            ),
            ("suffix", Kind::Text) => self.add_pattern(
                rule.list_text()
                    .map(|part: String| format!("{}$", escaped(&part))),
            ),
            ("pattern", Kind::Text) => self.add_pattern(
                rule.list_text()
                    .and_then(|pattern: String| ecma_pattern(&pattern)),
            ),
            _ => {}
        }
    }
}

/// The least and the most code points of a string that has `min` to `max` of what garde's length `mode`
/// counts: bytes without one.
#[inline]
fn text_length(
    mode: Option<&str>,
    (min, max): (Option<u64>, Option<u64>),
) -> (Option<u64>, Option<u64>) {
    // A code point is one to four bytes, one or two UTF-16 units, and never more than one grapheme,
    // which has no limit of its own.
    match mode {
        Some("chars") => (min, max),
        Some("graphemes") => (min, None),
        Some("utf16") => (min.map(|min: u64| min.div_ceil(2)), max),
        Some("bytes" | "simple") | None => (min.map(|min: u64| min.div_ceil(4)), max),
        Some(_) => (None, None),
    }
}

/// The pattern of the strings with `part` in them.
#[expect(
    clippy::needless_pass_by_value,
    reason = "a function to map an `Option<String>` with"
)]
#[inline]
fn containing(part: String) -> String {
    escaped(&part)
}

/// `text` as a pattern that matches it alone. Only the syntax characters are escaped: a pattern with
/// the `u` flag takes no other escape.
#[inline]
fn escaped(text: &str) -> String {
    let mut pattern: String = String::with_capacity(text.len());
    for c in text.chars() {
        if is_syntax(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// Whether `c` means more than itself in a pattern, outside a class.
#[inline]
const fn is_syntax(c: char) -> bool {
    matches!(
        c,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
    )
}

/// The ECMA-262 pattern that matches what `pattern` does in the `regex` crate, if it holds only what
/// both read alike: characters, `^`, `$`, `|`, groups, repetitions and plain classes, and `.`, which
/// is rewritten.
///
/// The rest means something else there (`\d`, `\w`, `\s` and `\b` are Unicode's in `regex`) or
/// does not exist, and a class to replace it is not worth guessing.
#[inline]
fn ecma_pattern(pattern: &str) -> Option<String> {
    let mut out: String = String::with_capacity(pattern.len());
    let mut rest: &str = pattern;
    let mut groups: usize = 0;
    // Whether what came last can be repeated.
    let mut repeats: bool = false;
    while let Some(c) = rest.chars().next() {
        let after: &str = &rest[c.len_utf8()..];
        let read: usize = match c {
            '^' | '$' | '|' => {
                repeats = false;
                1
            }
            '(' => {
                groups += 1;
                repeats = false;
                match after.strip_prefix('?') {
                    None => 1,
                    Some(kind) if kind.starts_with(':') => 3,
                    Some(_) => return None,
                }
            }
            ')' => {
                groups = groups.checked_sub(1)?;
                repeats = true;
                1
            }
            '*' | '+' | '?' | '{' => {
                if !repeats {
                    return None;
                }
                repeats = false;
                let len: usize = if c == '{' { repetition(after)? + 1 } else { 1 };
                len + usize::from(rest[len..].starts_with('?'))
            }
            '[' => {
                repeats = true;
                class(after)? + 1
            }
            ']' | '}' => return None,
            '.' => {
                repeats = true;
                // Every character but `\n`; ECMA-262's `.` leaves out three more.
                out.push_str(r"[^\n]");
                rest = after;
                continue;
            }
            // ECMA-262 has no such escape outside a class.
            '\\' if after.starts_with('-') => {
                repeats = true;
                out.push('-');
                rest = &after[1..];
                continue;
            }
            '\\' => {
                repeats = true;
                escape(after)?.1 + 1
            }
            _ => {
                repeats = true;
                c.len_utf8()
            }
        };
        out.push_str(&rest[..read]);
        rest = &rest[read..];
    }
    (groups == 0).then_some(out)
}

/// The character the escape after a `\` stands for, and the escape's length, if both engines read it
/// alike.
#[inline]
fn escape(after: &str) -> Option<(char, usize)> {
    let c: char = after.chars().next()?;
    let stands_for: char = match c {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'f' => '\u{c}',
        'v' => '\u{b}',
        'x' => {
            let digits: &str = after.get(1..3)?;
            if !digits.bytes().all(|digit: u8| digit.is_ascii_hexdigit()) {
                return None;
            }
            return Some((char::from(u8::from_str_radix(digits, 16).ok()?), 3));
        }
        '/' => '/',
        c if is_syntax(c) => c,
        _ => return None,
    };
    Some((stands_for, 1))
}

/// The length of the repetition after a `{`: `n}`, `n,}` or `n,m}`.
#[inline]
fn repetition(after: &str) -> Option<usize> {
    let len: usize = after.find('}')?;
    let bounds: &str = &after[..len];
    let (min, max): (&str, Option<&str>) = match bounds.split_once(',') {
        None => (bounds, None),
        Some((min, max)) => (min, Some(max).filter(|max: &&str| !max.is_empty())),
    };
    let count = |digits: &str| -> Option<u32> {
        let plain: bool = digits.bytes().all(|digit: u8| digit.is_ascii_digit());
        digits.parse().ok().filter(|_: &u32| plain)
    };
    let min: u32 = count(min)?;
    if let Some(max) = max
        && count(max)? < min
    {
        return None;
    }
    Some(len + 1)
}

/// The length of the class after a `[`, if it lists only characters and ranges of them.
#[inline]
fn class(after: &str) -> Option<usize> {
    let mut at: usize = usize::from(after.starts_with('^'));
    let first: usize = at;
    // The character before, and whether a range starts at it.
    let mut last: Option<char> = None;
    let mut range: bool = false;
    loop {
        let rest: &str = &after[at..];
        let c: char = rest.chars().next()?;
        let (member, len): (char, usize) = match c {
            ']' if range || at == first => return None,
            ']' => return Some(at + 1),
            // `--` is an operator of `regex`.
            '-' if rest.starts_with("--") => return None,
            // A range's, or itself at an end of the class.
            '-' => match last {
                Some(_) if range => return None,
                Some(_) if !rest.starts_with("-]") => {
                    range = true;
                    at += 1;
                    continue;
                }
                _ => ('-', 1),
            },
            // `&&`, `~~` and nested classes are operators of `regex`.
            '[' | '^' | '&' | '~' => return None,
            '\\' if rest.starts_with(r"\-") => ('-', 2),
            '\\' => {
                let (member, len): (char, usize) = escape(&rest[1..])?;
                (member, len + 1)
            }
            c => (c, c.len_utf8()),
        };
        at += len;
        last = if range {
            if last? > member {
                return None;
            }
            // A range ends here: a `-` after it is no range's.
            None
        } else {
            Some(member)
        };
        range = false;
        if last.is_none() && after[at..].starts_with('-') && !after[at..].starts_with("-]") {
            return None;
        }
    }
}

/// The arguments of each `#[name(...)]` in `attrs`, in order.
#[inline]
fn attribute_rules(attrs: &[Attribute], name: &str) -> Vec<Rule> {
    attrs
        .iter()
        .filter_map(|attr: &Attribute| match &attr.meta {
            Meta::List(list) if list.path.is_ident(name) => Some(rules(list.tokens.clone())),
            _ => None,
        })
        .flatten()
        .collect()
}

/// What the `validator` and `garde` rules of `field` say of its value; `None` without such an attribute.
/// `own_pattern` is whether `#[json_schema(pattern = ...)]` replaces the rules' patterns.
#[inline]
pub(crate) fn read_validation(field: &Field, own_pattern: bool) -> Option<Validation> {
    let has = |name: &str| {
        field
            .attrs
            .iter()
            .any(|attr: &Attribute| attr.path().is_ident(name))
    };
    if !has("validate") && !has("garde") {
        return None;
    }
    let mut required: bool = false;
    let mut levels: Vec<Constraints> = vec![Constraints::default()];
    let ty: &Type = checked_type(&field.ty);

    let validator: Vec<Rule> = attribute_rules(&field.attrs, "validate");
    let skipped = |rule: &Rule| rule.name == "skip" && !rule.is_off();
    if !validator.iter().any(skipped) {
        for rule in &validator {
            required |= rule.name == "required";
            levels[0].add_validator_rule(kind(ty), rule);
        }
    }

    let garde: Vec<Rule> = attribute_rules(&field.attrs, "garde");
    // `adapt` checks with functions of the user's.
    if !garde
        .iter()
        .any(|rule: &Rule| rule.name == "skip" || rule.name == "adapt")
    {
        required |= garde.iter().any(|rule: &Rule| rule.name == "required");
        // The rules left to read: the type they check, and how many arrays it is in.
        let mut left: Vec<(Vec<Rule>, &Type, usize)> = vec![(garde, &field.ty, 0)];
        while let Some((rules, ty, depth)) = left.pop() {
            for rule in &rules {
                if rule.name == "inner" {
                    if let Some((inner, is_item)) = inner_type(ty) {
                        left.push((rule.list(), inner, depth + usize::from(is_item)));
                    }
                    continue;
                }
                if levels.len() <= depth {
                    levels.resize_with(depth + 1, Constraints::default);
                }
                levels[depth].add_garde_rule(kind(checked_type(ty)), rule);
            }
        }
    }

    if own_pattern {
        levels[0].patterns.clear();
    }
    while levels.last() == Some(&Constraints::default()) {
        levels.pop();
    }
    Some(Validation { required, levels })
}

#[cfg(test)]
mod tests {
    use super::ecma_pattern;

    #[test]
    fn a_pattern_both_engines_read_alike_is_kept() {
        for pattern in [
            "",
            "abc",
            "^a|b$",
            "(a(?:b)+)*?",
            "[a-z0-9_-]+",
            "[^-a]{2,}",
            "[.$(|{*+?]",
            r"[\]\\\[\n]",
            r"\x41\.\/\t",
            "é{1,2}[à-ü]",
            "a{3}?",
        ] {
            let expected: Option<String> = Some(pattern.to_owned());
            let actual: Option<String> = ecma_pattern(pattern);
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn a_dot_matches_every_character_but_a_line_feed() {
        let expected: Option<String> = Some(r"a[^\n]*\.[.]".to_owned());
        let actual: Option<String> = ecma_pattern(r"a.*\.[.]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn a_pattern_the_engines_may_read_apart_has_no_translation() {
        for pattern in [
            r"\d",
            r"\w",
            r"\s",
            r"\b",
            r"\p{L}",
            r"\u{41}",
            r"\x{41}",
            r"\A",
            r"\z",
            r"\",
            r"\x4",
            "(?i)a",
            "(?P<n>a)",
            "(?=a)",
            "(a",
            "a)",
            "[a",
            "[]a]",
            "[^]a]",
            "[z-a]",
            "[a-c-e]",
            "[a--b]",
            "[a&&b]",
            "[a~~b]",
            "[[:alpha:]]",
            r"[\d]",
            "]",
            "}",
            "a{",
            "a{,3}",
            "a{3,2}",
            "a{x}",
            "a{ 1}",
            "*a",
            "(*a)",
            "a**",
            "a|*",
            "^*",
            "a{99999999999}",
        ] {
            let expected: Option<String> = None;
            let actual: Option<String> = ecma_pattern(pattern);
            assert_eq!(expected, actual, "{pattern}");
        }
    }
}
