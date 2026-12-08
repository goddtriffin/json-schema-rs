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
//! `regress` builds `a|b|c|…` as a chain nested one level per alternative and walks it
//! recursively, in time quadratic in its length. Before `regress` sees a pattern, every
//! alternation of more than [`MAX_ALTERNATIVES`] alternatives is regrouped into a balanced tree of
//! non-capturing groups of at most that many (see [`regroup_alternatives`]).

use std::borrow::Cow;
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

/// The most alternatives one disjunction holds when `regress` compiles it. `regress` nests at
/// most 256 disjunctions, so with this many alternatives in each its recursion stays within a
/// 2 MiB thread stack, also in a debug build.
const MAX_ALTERNATIVES: usize = 8;

/// One disjunction open while regrouping: where its body starts in the output, and the output
/// offsets of its top-level `|`s.
struct Disjunction {
    body: usize,
    bars: Vec<usize>,
}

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

/// Replaces the body of `disjunction`, the end of `out`, with its alternatives regrouped into a
/// balanced tree of non-capturing groups of at most [`MAX_ALTERNATIVES`] each, when it has more.
/// Alternation is associative and tried left to right, and the groups capture nothing, so the
/// pattern matches and numbers its groups as before.
fn regroup(out: &mut String, disjunction: &Disjunction) -> bool {
    if disjunction.bars.len() < MAX_ALTERNATIVES {
        return false;
    }
    let body: String = out.split_off(disjunction.body);
    let mut items: Vec<String> = Vec::with_capacity(disjunction.bars.len() + 1);
    let mut start: usize = 0;
    for bar in &disjunction.bars {
        let end: usize = bar - disjunction.body;
        items.push(body[start..end].to_string());
        start = end + 1;
    }
    items.push(body[start..].to_string());
    while items.len() > MAX_ALTERNATIVES {
        items = items
            .chunks(MAX_ALTERNATIVES)
            .map(|chunk| format!("(?:{})", chunk.join("|")))
            .collect();
    }
    out.push_str(&items.join("|"));
    true
}

/// `pattern` with every disjunction of more than [`MAX_ALTERNATIVES`] alternatives regrouped
/// (see [`regroup`]), in time linear in the pattern. A `|` inside a class or after `\` is a
/// literal. An unclosed group is regrouped up to the end of the pattern; after a `)` that closes
/// no group the pattern is kept as written, since `regress` refuses it there without reading on.
///
/// The added groups count towards `regress`'s limit of 256 nested disjunctions, so a pattern
/// within a few levels of that limit is refused when it has a long alternation.
fn regroup_alternatives(pattern: &str) -> Cow<'_, str> {
    if bytecount_bars(pattern) < MAX_ALTERNATIVES {
        return Cow::Borrowed(pattern);
    }
    let bytes: &[u8] = pattern.as_bytes();
    let mut out: String = String::with_capacity(pattern.len() + pattern.len() / 2);
    let mut open: Vec<Disjunction> = vec![Disjunction {
        body: 0,
        bars: Vec::new(),
    }];
    let mut changed: bool = false;
    // Input before `copied` is in `out`; every structural byte is ASCII, so `at` and `copied`
    // sit on character boundaries whenever a slice is taken.
    let mut copied: usize = 0;
    let mut at: usize = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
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
                at += 1 + group_prefix_len(&bytes[at + 1..]);
                out.push_str(&pattern[copied..at]);
                copied = at;
                open.push(Disjunction {
                    body: out.len(),
                    bars: Vec::new(),
                });
            }
            b'|' => {
                out.push_str(&pattern[copied..at]);
                open.last_mut()
                    .expect("the pattern's own disjunction stays open")
                    .bars
                    .push(out.len());
                out.push('|');
                at += 1;
                copied = at;
            }
            b')' if open.len() > 1 => {
                out.push_str(&pattern[copied..at]);
                let group: Disjunction = open.pop().expect("an open group");
                changed |= regroup(&mut out, &group);
                copied = at;
                at += 1;
            }
            b')' => break,
            _ => at += 1,
        }
    }
    let end: usize = at.min(bytes.len());
    out.push_str(&pattern[copied..end]);
    while let Some(disjunction) = open.pop() {
        changed |= regroup(&mut out, &disjunction);
    }
    if !changed {
        return Cow::Borrowed(pattern);
    }
    out.push_str(&pattern[end..]);
    Cow::Owned(out)
}

/// The number of `|` bytes in `pattern`: an upper bound on any disjunction's alternatives, less
/// one.
fn bytecount_bars(pattern: &str) -> usize {
    pattern.bytes().filter(|&b| b == b'|').count()
}

/// `pattern` compiled by `regress` with the `u` flag, its long alternations regrouped (see
/// [`regroup_alternatives`]).
fn compile_u(pattern: &str) -> Result<regress::Regex, regress::Error> {
    regress::Regex::with_flags(&regroup_alternatives(pattern), "u")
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

/// `pattern` compiled with Unicode semantics. A pattern the `u` grammar refuses is rewritten
/// (see the module docs) and compiled again; when that fails too, the error is the one for the
/// pattern as written.
pub(crate) fn compile(pattern: &str) -> Result<regress::Regex, regress::Error> {
    compile_u(pattern).or_else(|error| {
        rewrite(pattern)
            .and_then(|rewritten| compile_u(&rewritten).ok())
            .ok_or(error)
    })
}

#[cfg(test)]
mod tests {
    use super::{compile, regroup_alternatives, rewrite};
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
            let regrouped: regress::Regex = compile(pattern).expect("valid pattern");
            for text in texts {
                if groups(&regrouped, text) != groups(&original, text) {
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
            .map(|regex| regex.find(text).is_some())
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
                    if groups(&rewritten, text) != groups(&original, text) {
                        mismatches.push((pattern.clone(), text.clone()));
                    }
                }
            }
        }
        let expected: Vec<(String, String)> = Vec::new();
        assert_eq!(expected, mismatches);
    }
}
