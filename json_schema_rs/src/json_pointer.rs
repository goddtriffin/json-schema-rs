//! JSON Pointer (RFC 6901): type and helpers for building and parsing pointer strings.
//!
//! A pointer is either the empty string (whole document) or a sequence of reference tokens, each
//! after a `/`. In each token, `~0` represents `~` and `~1` represents `/`.

use crate::shown::escaped;
use std::borrow::Cow;
use std::fmt;

/// Error when parsing a string as a JSON Pointer (RFC 6901).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPointerError {
    /// A non-empty pointer does not start with `/` (RFC 6901 §3): `a` instead of `/a`.
    MissingLeadingSlash,
    /// Invalid escape: `~` not followed by `0` or `1`.
    InvalidEscape,
    /// Input is not valid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for JsonPointerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonPointerError::MissingLeadingSlash => {
                write!(f, "a non-empty JSON Pointer must start with /")
            }
            JsonPointerError::InvalidEscape => {
                write!(
                    f,
                    "invalid JSON Pointer escape: ~ must be followed by 0 or 1"
                )
            }
            JsonPointerError::InvalidUtf8 => write!(f, "JSON Pointer is not valid UTF-8"),
        }
    }
}

impl std::error::Error for JsonPointerError {}

/// Whether `segment` holds a character RFC 6901 escapes (`~`, `/`).
fn needs_escape(segment: &str) -> bool {
    segment.bytes().any(|b| b == b'~' || b == b'/')
}

/// How many characters of `segment` RFC 6901 escapes: each takes one byte more encoded.
fn count_escaped(segment: &str) -> usize {
    segment.bytes().filter(|b| matches!(b, b'~' | b'/')).count()
}

/// Appends one segment to `out`, encoded for RFC 6901: `~` → `~0`, `/` → `~1`.
fn encode_segment(segment: &str, out: &mut String) {
    if !needs_escape(segment) {
        out.push_str(segment);
        return;
    }
    for c in segment.chars() {
        match c {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            c => out.push(c),
        }
    }
}

/// Whether `c` may stand as written in a URI fragment (RFC 3986 §3.5): an unreserved
/// character, a sub-delimiter, `:`, `@`, `/` or `?`.
fn is_uri_fragment_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '-' | '.'
                | '_'
                | '~'
                | '!'
                | '$'
                | '&'
                | '\''
                | '('
                | ')'
                | '*'
                | '+'
                | ','
                | ';'
                | '='
                | ':'
                | '@'
                | '/'
                | '?'
        )
}

/// Appends `c` to `out` as a URI fragment holds it: as written when RFC 3986 §3.5 allows it
/// there, else as its UTF-8 bytes percent-encoded (`é` → `%C3%A9`, `%` → `%25`).
pub(crate) fn push_fragment_char(c: char, out: &mut String) {
    if is_uri_fragment_char(c) {
        out.push(c);
        return;
    }
    push_percent_encoded(c, out);
}

/// Appends `c` to `out` as its UTF-8 bytes percent-encoded, upper-case hex (RFC 3986 §2.1,
/// §6.2.2.1): `é` → `%C3%A9`.
pub(crate) fn push_percent_encoded(c: char, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut utf8: [u8; 4] = [0; 4];
    for byte in c.encode_utf8(&mut utf8).bytes() {
        out.push('%');
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0xF)]));
    }
}

/// Appends `segments` as a JSON Pointer in a URI fragment (RFC 6901 §6): each segment escaped
/// for the pointer (`~0`, `~1`), then every character a fragment may not hold as written
/// (RFC 3986 §3.5), `%` and non-ASCII characters included, percent-encoded as its UTF-8 bytes.
/// The result is a strict `uri-reference` fragment, as [`pointer_to_fragment`] writes, and
/// [`fragment_to_pointer`] reads it back.
pub(crate) fn push_uri_fragment<'s>(segments: impl Iterator<Item = &'s str>, out: &mut String) {
    for segment in segments {
        out.push('/');
        // Most segments need no escape of either kind: copied whole.
        if !needs_escape(segment) && segment.chars().all(is_uri_fragment_char) {
            out.push_str(segment);
            continue;
        }
        for c in segment.chars() {
            match c {
                '~' => out.push_str("~0"),
                '/' => out.push_str("~1"),
                c => push_fragment_char(c, out),
            }
        }
    }
}

/// Writes a JSON Pointer (its RFC 6901 string, tokens escaped with `~0` / `~1`) as a URI
/// fragment (RFC 6901 §6): every character a fragment may not hold as written (RFC 3986 §3.5),
/// `%` and non-ASCII characters included, is percent-encoded as its UTF-8 bytes. A `$ref` is a
/// URI reference in every draft's metaschema, so no IRI-only character is written.
pub(crate) fn pointer_to_fragment(pointer: &str) -> Cow<'_, str> {
    if pointer.chars().all(is_uri_fragment_char) {
        return Cow::Borrowed(pointer);
    }
    let mut fragment: String = String::with_capacity(pointer.len() + 8);
    for c in pointer.chars() {
        push_fragment_char(c, &mut fragment);
    }
    Cow::Owned(fragment)
}

/// Appends `segments`, percent-encoded with each `delimiter` in them, joined by `delimiter`: the
/// `$ref` fragments of drafts 0 to 2 (draft-02 §6.2.1, §6.2.2), which [`delimited_segments`]
/// reads back.
pub(crate) fn push_delimited_fragment<'s>(
    segments: impl Iterator<Item = &'s str>,
    delimiter: char,
    out: &mut String,
) {
    for (index, segment) in segments.enumerate() {
        if index > 0 {
            out.push(delimiter);
        }
        for c in segment.chars() {
            if c == delimiter {
                push_percent_encoded(c, out);
            } else {
                push_fragment_char(c, out);
            }
        }
    }
}

/// The property names a `$ref` fragment of drafts 0 to 2 is made of, joined by `delimiter` and
/// each percent-encoded (see [`push_delimited_fragment`]); none for an empty one, the root.
/// `None` when an escape is malformed or the bytes are not UTF-8.
pub(crate) fn delimited_segments(fragment: &str, delimiter: char) -> Option<Vec<String>> {
    if fragment.is_empty() {
        return Some(Vec::new());
    }
    fragment
        .split(delimiter)
        .map(|segment| fragment_to_pointer(segment).map(Cow::into_owned))
        .collect()
}

/// Reads a URI fragment as the JSON Pointer string it holds (RFC 6901 §6): percent-decoded,
/// its `~0` / `~1` escapes kept. `None` when an escape is malformed or the bytes are not UTF-8.
pub(crate) fn fragment_to_pointer(fragment: &str) -> Option<Cow<'_, str>> {
    if !fragment.contains('%') {
        return Some(Cow::Borrowed(fragment));
    }
    let bytes: &[u8] = fragment.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at: usize = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex: &str = fragment
                .get(at + 1..at + 3)
                .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).ok().map(Cow::Owned)
}

/// Decodes one reference token in a single pass (`~0` → `~`, `~1` → `/`), so `~01` is `~1`,
/// never `/` (RFC 6901 §4).
pub(crate) fn decode_token(token: &str) -> Result<String, JsonPointerError> {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '~' {
            let next = chars.next().ok_or(JsonPointerError::InvalidEscape)?;
            match next {
                '0' => out.push('~'),
                '1' => out.push('/'),
                _ => return Err(JsonPointerError::InvalidEscape),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// A JSON Pointer (RFC 6901): identifies a value within a JSON document.
///
/// Stored as its RFC 6901 string, split at each `/` when segments are read, so a pointer is one
/// allocation whatever its depth (none for the root), and [`len`](Self::len) and
/// [`segment_at`](Self::segment_at) take time linear in its length: to visit every segment, use
/// [`segments`](Self::segments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPointer {
    /// The RFC 6901 string ("" or "/seg1/seg2/..."), then the decoded form of each segment that
    /// holds an escape, one after another.
    buffer: String,
    /// The length of the RFC 6901 string at the start of `buffer`.
    encoded_len: usize,
}

/// The decoded segments of a [`JsonPointer`].
#[derive(Clone)]
struct Segments<'a> {
    /// The RFC 6901 string from the next segment's `/` on.
    encoded: &'a str,
    /// The decoded forms of the escaped segments in `encoded`.
    decoded: &'a str,
}

impl<'a> Iterator for Segments<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let rest: &'a str = self.encoded.get(1..)?;
        let end: usize = rest.bytes().position(|b| b == b'/').unwrap_or(rest.len());
        let token: &'a str;
        (token, self.encoded) = rest.split_at(end);
        if self.decoded.is_empty() {
            return Some(token);
        }
        let escapes: usize = count_escapes(token);
        if escapes == 0 {
            return Some(token);
        }
        let segment: &'a str;
        (segment, self.decoded) = self.decoded.split_at(token.len() - escapes);
        Some(segment)
    }
}

/// How many escapes (`~0`, `~1`) `token` holds: each is one byte longer than what it stands for.
fn count_escapes(token: &str) -> usize {
    token.bytes().filter(|b| *b == b'~').count()
}

impl JsonPointer {
    /// Root pointer (whole document). Equal to the empty string.
    #[must_use]
    pub fn root() -> Self {
        Self {
            buffer: String::new(),
            encoded_len: 0,
        }
    }

    /// The decoded forms of the segments that hold an escape.
    fn decoded(&self) -> &str {
        &self.buffer[self.encoded_len..]
    }

    /// The pointer of `segments` (decoded).
    pub(crate) fn from_segments<'s, I>(segments: I) -> Self
    where
        I: IntoIterator<Item = &'s str>,
        I::IntoIter: Clone,
    {
        let segments = segments.into_iter();
        let mut bytes: usize = 0;
        let mut any_escape: bool = false;
        for segment in segments.clone() {
            bytes += 1 + segment.len();
            let escapes: usize = count_escaped(segment);
            if escapes > 0 {
                any_escape = true;
                bytes += escapes + segment.len();
            }
        }
        let mut buffer: String = String::with_capacity(bytes);
        for segment in segments.clone() {
            buffer.push('/');
            if any_escape {
                encode_segment(segment, &mut buffer);
            } else {
                buffer.push_str(segment);
            }
        }
        let encoded_len: usize = buffer.len();
        if any_escape {
            buffer.extend(segments.filter(|segment| needs_escape(segment)));
        }
        Self {
            buffer,
            encoded_len,
        }
    }

    /// Returns a new pointer with `segment` (decoded) appended.
    #[must_use]
    pub fn push(&self, segment: &str) -> Self {
        let escapes: usize = count_escaped(segment);
        let mut bytes: usize = self.buffer.len() + 1 + segment.len();
        if escapes > 0 {
            bytes += escapes + segment.len();
        }
        let mut buffer: String = String::with_capacity(bytes);
        buffer.push_str(self.as_str());
        buffer.push('/');
        encode_segment(segment, &mut buffer);
        let encoded_len: usize = buffer.len();
        buffer.push_str(self.decoded());
        if escapes > 0 {
            buffer.push_str(segment);
        }
        Self {
            buffer,
            encoded_len,
        }
    }

    /// Returns a new pointer with the last segment removed. Root unchanged.
    #[must_use]
    pub fn pop(&self) -> Self {
        self.start(self.as_str().rfind('/').unwrap_or(0))
    }

    /// Returns a new pointer with only the first `len` segments (unchanged when it has no more).
    #[must_use]
    pub fn truncate(&self, len: usize) -> Self {
        self.start(self.prefix(len).len())
    }

    /// The pointer of the segments in the first `encoded_len` bytes of the RFC 6901 string.
    fn start(&self, encoded_len: usize) -> Self {
        let (kept, removed): (&str, &str) = self.as_str().split_at(encoded_len);
        let removed: usize = Segments {
            encoded: removed,
            decoded: "",
        }
        .map(|token: &str| match count_escapes(token) {
            0 => 0,
            escapes => token.len() - escapes,
        })
        .sum();
        let decoded: &str = self.decoded();
        Self {
            buffer: [kept, &decoded[..decoded.len() - removed]].concat(),
            encoded_len,
        }
    }

    /// The RFC 6901 string of the first `len` segments (of all when it has no more).
    pub(crate) fn prefix(&self, len: usize) -> &str {
        let encoded: &str = self.as_str();
        let end: usize = encoded
            .match_indices('/')
            .nth(len)
            .map_or(encoded.len(), |(at, _)| at);
        &encoded[..end]
    }

    /// Number of segments (0 for root). Linear in the pointer's length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_str().bytes().filter(|b| *b == b'/').count()
    }

    /// Returns true if this pointer has no segments (root).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.encoded_len == 0
    }

    /// Returns an iterator over the decoded segments.
    pub fn segments(&self) -> impl Iterator<Item = &str> + Clone {
        Segments {
            encoded: self.as_str(),
            decoded: self.decoded(),
        }
    }

    /// Returns the segment at `index`, or `None` if out of bounds. Linear in the pointer's length.
    #[must_use]
    pub fn segment_at(&self, index: usize) -> Option<&str> {
        self.segments().nth(index)
    }

    /// Returns the last segment, or `None` for the root. It costs that segment's length, not the
    /// pointer's.
    #[must_use]
    pub fn last_segment(&self) -> Option<&str> {
        let (_, token): (&str, &str) = self.as_str().rsplit_once('/')?;
        let escapes: usize = count_escapes(token);
        if escapes == 0 {
            return Some(token);
        }
        // The last segment's decoded form ends the buffer.
        Some(&self.buffer[self.buffer.len() - (token.len() - escapes)..])
    }

    /// Returns a new pointer with the segment at `index` removed (unchanged when out of bounds).
    #[must_use]
    pub fn remove(&self, index: usize) -> Self {
        let segments: Vec<&str> = self
            .segments()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, segment)| segment)
            .collect();
        Self::from_segments(segments)
    }

    /// Returns the pointer as a string ("" for root, "/a/b" for children).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.buffer[..self.encoded_len]
    }

    /// The location as messages show it: "root" when empty, otherwise the pointer string, with
    /// the characters that would control a terminal or change the text's direction as JSON
    /// escapes (`/a\u001b`). To look a value up, use [`as_str`](JsonPointer::as_str).
    #[must_use]
    pub fn display_root_or_path(&self) -> Cow<'_, str> {
        if self.encoded_len == 0 {
            Cow::Borrowed("root")
        } else {
            escaped(self.as_str())
        }
    }
}

impl fmt::Display for JsonPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parses a pointer string: empty is the root; otherwise it starts with `/`, and each token after
/// a `/` is decoded.
fn try_parse(mut s: String) -> Result<JsonPointer, JsonPointerError> {
    let encoded_len: usize = s.len();
    if !s.is_empty() && !s.starts_with('/') {
        return Err(JsonPointerError::MissingLeadingSlash);
    }
    if s.contains('~') {
        let decoded: Vec<String> = s
            .split('/')
            .filter(|token| token.contains('~'))
            .map(decode_token)
            .collect::<Result<_, _>>()?;
        s.extend(decoded);
    }
    Ok(JsonPointer {
        buffer: s,
        encoded_len,
    })
}

impl TryFrom<&str> for JsonPointer {
    type Error = JsonPointerError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        try_parse(s.to_string())
    }
}

impl TryFrom<String> for JsonPointer {
    type Error = JsonPointerError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        try_parse(s)
    }
}

impl TryFrom<&[u8]> for JsonPointer {
    type Error = JsonPointerError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        let s = std::str::from_utf8(bytes).map_err(|_| JsonPointerError::InvalidUtf8)?;
        try_parse(s.to_string())
    }
}

impl TryFrom<Vec<u8>> for JsonPointer {
    type Error = JsonPointerError;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        let s = String::from_utf8(bytes).map_err(|_| JsonPointerError::InvalidUtf8)?;
        try_parse(s)
    }
}

impl From<Vec<String>> for JsonPointer {
    fn from(segments: Vec<String>) -> Self {
        Self::from_segments(segments.iter().map(String::as_str))
    }
}

impl From<JsonPointer> for String {
    fn from(mut p: JsonPointer) -> Self {
        p.buffer.truncate(p.encoded_len);
        p.buffer
    }
}

impl crate::diagnostics::HasDiagnostic for JsonPointerError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        crate::diagnostics::INVALID_JSON_POINTER
    }
}

#[cfg(test)]
mod tests {
    use super::{
        JsonPointer, JsonPointerError, fragment_to_pointer, pointer_to_fragment, push_uri_fragment,
    };
    use std::borrow::Cow;
    use std::convert::TryFrom;

    /// Segments (decoded) and the URI fragment each is written as: pointer escapes first, then
    /// percent-encoding of what RFC 3986 §3.5 does not allow in a fragment, non-ASCII as UTF-8.
    const FRAGMENT_SEGMENTS: [(&str, &str); 10] = [
        ("plain", "plain"),
        ("", ""),
        ("é", "%C3%A9"),
        ("日本", "%E6%97%A5%E6%9C%AC"),
        ("😀", "%F0%9F%98%80"),
        ("a b", "a%20b"),
        ("100%", "100%25"),
        ("a~b/c", "a~0b~1c"),
        ("~é/%", "~0%C3%A9~1%25"),
        ("-._!$&'()*+,;=:@?", "-._!$&'()*+,;=:@?"),
    ];

    #[test]
    fn push_uri_fragment_escapes_and_percent_encodes_each_segment() {
        let expected: Vec<String> = FRAGMENT_SEGMENTS
            .iter()
            .map(|(_, fragment)| format!("/{fragment}"))
            .collect();
        let actual: Vec<String> = FRAGMENT_SEGMENTS
            .iter()
            .map(|(segment, _)| {
                let mut out: String = String::new();
                push_uri_fragment(std::iter::once(*segment), &mut out);
                out
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn push_uri_fragment_writes_only_uri_characters() {
        let segments: Vec<&str> = FRAGMENT_SEGMENTS.iter().map(|(s, _)| *s).collect();
        let mut out: String = String::new();
        push_uri_fragment(segments.iter().copied(), &mut out);
        let expected: bool = true;
        let actual: bool = out.bytes().all(|b| b.is_ascii_graphic());
        assert_eq!(expected, actual);
    }

    #[test]
    fn push_uri_fragment_agrees_with_pointer_to_fragment() {
        let segments: Vec<&str> = FRAGMENT_SEGMENTS.iter().map(|(s, _)| *s).collect();
        let pointer: JsonPointer = JsonPointer::from_segments(segments.iter().copied());
        let expected: String = pointer_to_fragment(pointer.as_str()).into_owned();
        let mut actual: String = String::new();
        push_uri_fragment(segments.iter().copied(), &mut actual);
        assert_eq!(expected, actual);
    }

    #[test]
    fn push_uri_fragment_of_no_segments_writes_nothing() {
        let expected: &str = "#";
        let mut actual: String = String::from("#");
        push_uri_fragment(std::iter::empty(), &mut actual);
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_to_pointer_inverts_push_uri_fragment() {
        let expected: Vec<Option<JsonPointer>> = FRAGMENT_SEGMENTS
            .iter()
            .map(|(segment, _)| Some(JsonPointer::root().push(segment)))
            .collect();
        let actual: Vec<Option<JsonPointer>> = FRAGMENT_SEGMENTS
            .iter()
            .map(|(segment, _)| {
                let mut fragment: String = String::new();
                push_uri_fragment(std::iter::once(*segment), &mut fragment);
                let pointer: Cow<'_, str> = fragment_to_pointer(&fragment)?;
                JsonPointer::try_from(pointer.as_ref()).ok()
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn pointer_to_fragment_borrows_a_pointer_that_needs_no_encoding() {
        let expected: bool = true;
        let actual: bool = matches!(pointer_to_fragment("/$defs/a~0b~1c"), Cow::Borrowed(_));
        assert_eq!(expected, actual);
    }

    #[test]
    fn fragment_to_pointer_borrows_a_fragment_without_escapes() {
        let expected: bool = true;
        let actual: bool = matches!(
            fragment_to_pointer("/$defs/é"),
            Some(Cow::Borrowed("/$defs/é"))
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_is_empty() {
        let p: JsonPointer = JsonPointer::root();
        let expected = "";
        let actual = p.as_str();
        assert_eq!(expected, actual);
        assert_eq!(p.to_string(), "");
        assert_eq!(p.len(), 0);
    }

    #[test]
    fn push_one_segment() {
        let p: JsonPointer = JsonPointer::root().push("foo");
        let expected = "/foo";
        let actual = p.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn push_multiple_segments() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b").push("c");
        let expected = "/a/b/c";
        let actual = p.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn segment_with_slash_encoded_as_tilde1() {
        let p: JsonPointer = JsonPointer::root().push("a/b");
        let expected = "/a~1b";
        let actual = p.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn segment_with_tilde_encoded_as_tilde0() {
        let p: JsonPointer = JsonPointer::root().push("a~b");
        let expected = "/a~0b";
        let actual = p.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn segment_with_both_tilde_and_slash() {
        let p: JsonPointer = JsonPointer::root().push("~1").push("a/b");
        let expected = "/~01/a~1b";
        let actual = p.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn display_root_or_path() {
        let root: JsonPointer = JsonPointer::root();
        let expected = "root";
        let actual = root.display_root_or_path();
        assert_eq!(expected, actual);
        let child: JsonPointer = JsonPointer::root().push("x");
        let expected_path = "/x";
        let actual_path = child.display_root_or_path();
        assert_eq!(expected_path, actual_path);
    }

    #[test]
    fn pop_from_one_segment_gives_root() {
        let p: JsonPointer = JsonPointer::root().push("a");
        let expected = JsonPointer::root();
        let actual = p.pop();
        assert_eq!(expected.as_str(), actual.as_str());
        assert_eq!(actual.len(), 0);
    }

    #[test]
    fn pop_from_three_segments_gives_two() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b").push("c");
        let expected = JsonPointer::root().push("a").push("b");
        let actual = p.pop();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn pop_from_root_leaves_root() {
        let root: JsonPointer = JsonPointer::root();
        let actual = root.pop();
        assert_eq!(root.as_str(), actual.as_str());
    }

    #[test]
    fn truncate_to_zero_gives_root() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b");
        let actual = p.truncate(0);
        assert_eq!(JsonPointer::root().as_str(), actual.as_str());
    }

    #[test]
    fn truncate_to_one() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b").push("c");
        let expected = JsonPointer::root().push("a");
        let actual = p.truncate(1);
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn truncate_to_current_len_unchanged() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b");
        let actual = p.truncate(2);
        assert_eq!(p.as_str(), actual.as_str());
    }

    #[test]
    fn truncate_beyond_len_unchanged() {
        let p: JsonPointer = JsonPointer::root().push("a");
        let actual = p.truncate(10);
        assert_eq!(p.as_str(), actual.as_str());
    }

    #[test]
    fn segments_iterator() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b").push("c");
        let expected: Vec<&str> = vec!["a", "b", "c"];
        let actual: Vec<&str> = p.segments().collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn segment_at_valid() {
        let p: JsonPointer = JsonPointer::root().push("x").push("y");
        let expected_first = Some("x");
        let actual_first = p.segment_at(0);
        assert_eq!(expected_first, actual_first);
        let expected_second = Some("y");
        let actual_second = p.segment_at(1);
        assert_eq!(expected_second, actual_second);
    }

    #[test]
    fn segment_at_out_of_bounds() {
        let p: JsonPointer = JsonPointer::root().push("a");
        let expected: Option<&str> = None;
        let actual = p.segment_at(1);
        assert_eq!(expected, actual);
    }

    #[test]
    fn remove_segment() {
        let p: JsonPointer = JsonPointer::root().push("a").push("b").push("c");
        let actual = p.remove(1);
        let expected = JsonPointer::root().push("a").push("c");
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_empty_string() {
        let expected = JsonPointer::root();
        let actual = JsonPointer::try_from("").unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_slash_a() {
        let expected = JsonPointer::root().push("a");
        let actual = JsonPointer::try_from("/a").unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_slash_a_slash_b() {
        let expected = JsonPointer::root().push("a").push("b");
        let actual = JsonPointer::try_from("/a/b").unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_encoded_slash() {
        let expected = JsonPointer::root().push("a/b");
        let actual = JsonPointer::try_from("/a~1b").unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_encoded_tilde() {
        let expected = JsonPointer::root().push("a~b");
        let actual = JsonPointer::try_from("/a~0b").unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_encoded_tilde1_segment() {
        let expected = JsonPointer::root().push("~1");
        let actual = JsonPointer::try_from("/~01").unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_invalid_escape_tilde_only() {
        let expected = Err(JsonPointerError::InvalidEscape);
        let actual = JsonPointer::try_from("/~").map(|p| p.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn try_from_tilde_without_leading_slash_rejected() {
        let expected = Err(JsonPointerError::MissingLeadingSlash);
        let actual = JsonPointer::try_from("~").map(|p| p.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn try_from_invalid_escape_tilde_two() {
        let actual = JsonPointer::try_from("/a~2b");
        assert!(matches!(actual, Err(JsonPointerError::InvalidEscape)));
    }

    #[test]
    fn try_from_no_leading_slash_rejected() {
        let expected = Err(JsonPointerError::MissingLeadingSlash);
        let actual = JsonPointer::try_from("a").map(|p| p.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn try_from_no_leading_slash_rejected_for_every_input_type() {
        let expected: Vec<Result<String, JsonPointerError>> =
            vec![Err(JsonPointerError::MissingLeadingSlash); 4];
        let actual: Vec<Result<String, JsonPointerError>> = vec![
            JsonPointer::try_from("a/b").map(|p| p.to_string()),
            JsonPointer::try_from("a/b".to_string()).map(|p| p.to_string()),
            JsonPointer::try_from("a/b".as_bytes()).map(|p| p.to_string()),
            JsonPointer::try_from(b"a/b".to_vec()).map(|p| p.to_string()),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn try_from_no_leading_slash_checked_before_escapes() {
        let expected = Err(JsonPointerError::MissingLeadingSlash);
        let actual = JsonPointer::try_from("a~2").map(|p| p.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn error_display_names_the_problem() {
        let expected = [
            "a non-empty JSON Pointer must start with /",
            "invalid JSON Pointer escape: ~ must be followed by 0 or 1",
            "JSON Pointer is not valid UTF-8",
        ]
        .map(str::to_string);
        let actual = [
            JsonPointerError::MissingLeadingSlash,
            JsonPointerError::InvalidEscape,
            JsonPointerError::InvalidUtf8,
        ]
        .map(|e| e.to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_vec_string_empty() {
        let expected = JsonPointer::root();
        let actual: JsonPointer = Vec::<String>::new().into();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn from_vec_string_two() {
        let expected = JsonPointer::root().push("a").push("b");
        let actual: JsonPointer = vec!["a".to_string(), "b".to_string()].into();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_bytes_valid_utf8() {
        let expected = JsonPointer::root().push("x");
        let actual = JsonPointer::try_from("/x".as_bytes()).unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn try_from_bytes_invalid_utf8() {
        let actual = JsonPointer::try_from(vec![0xff, 0xfe].as_slice());
        assert!(matches!(actual, Err(JsonPointerError::InvalidUtf8)));
    }

    #[test]
    fn into_string() {
        let p: JsonPointer = JsonPointer::root().push("foo").push("bar");
        let expected = "/foo/bar";
        let actual: String = p.into();
        assert_eq!(expected, actual);
    }

    #[test]
    fn round_trip_build_serialize_parse() {
        let expected = JsonPointer::root().push("a").push("b").push("c");
        let s = expected.to_string();
        let actual = JsonPointer::try_from(s.as_str()).unwrap();
        assert_eq!(expected.as_str(), actual.as_str());
    }

    #[test]
    fn round_trip_parse_serialize_parse() {
        let s = "/a~1b/c~0d";
        let p = JsonPointer::try_from(s).unwrap();
        let s2 = p.to_string();
        let p2 = JsonPointer::try_from(s2.as_str()).unwrap();
        assert_eq!(p.as_str(), p2.as_str());
    }

    #[test]
    fn empty_segment() {
        let p: JsonPointer = JsonPointer::root().push("");
        let expected = "/";
        let actual = p.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn len_after_push() {
        let root = JsonPointer::root();
        assert_eq!(root.len(), 0);
        let one = root.push("a");
        assert_eq!(one.len(), 1);
        let three = one.push("b").push("c");
        assert_eq!(three.len(), 3);
    }

    /// Segments that differ in what storing them takes: plain, empty, non-ASCII, escaped.
    const STORED_SEGMENTS: [&str; 8] = ["a", "", "é", "~", "/", "~1", "a/b~é", "0"];

    /// Every list of up to three of [`STORED_SEGMENTS`].
    fn stored_lists() -> Vec<Vec<&'static str>> {
        let mut lists: Vec<Vec<&str>> = vec![Vec::new()];
        let mut start: usize = 0;
        for _ in 0..3 {
            let end: usize = lists.len();
            for list in start..end {
                for segment in STORED_SEGMENTS {
                    let mut longer: Vec<&str> = lists[list].clone();
                    longer.push(segment);
                    lists.push(longer);
                }
            }
            start = end;
        }
        lists
    }

    #[test]
    fn a_pointer_is_the_same_however_it_was_built() {
        for list in stored_lists() {
            let from_segments: JsonPointer = JsonPointer::from_segments(list.iter().copied());
            let pushed: JsonPointer = list.iter().fold(JsonPointer::root(), |pointer, segment| {
                pointer.push(segment)
            });
            let longer: JsonPointer = pushed.push("~x/").push("y");
            let expected: Vec<JsonPointer> = vec![from_segments; 6];
            let actual: Vec<JsonPointer> = vec![
                JsonPointer::try_from(pushed.as_str()).expect("valid JSON Pointer"),
                JsonPointer::try_from(pushed.to_string()).expect("valid JSON Pointer"),
                longer.pop().pop(),
                longer.truncate(list.len()),
                longer.remove(list.len() + 1).remove(list.len()),
                pushed,
            ];
            assert_eq!(expected, actual, "{list:?}");
        }
    }

    #[test]
    fn push_reserves_what_it_writes() {
        for list in stored_lists() {
            let pointer: JsonPointer = JsonPointer::from_segments(list.iter().copied());
            for segment in STORED_SEGMENTS {
                let pushed: JsonPointer = pointer.push(segment);
                let expected: usize = pushed.buffer.len();
                let actual: usize = pushed.buffer.capacity();
                assert_eq!(expected, actual, "{list:?} {segment:?}");
            }
        }
    }

    #[test]
    fn a_pointer_reads_back_its_segments() {
        for list in stored_lists() {
            let pointer: JsonPointer = JsonPointer::from_segments(list.iter().copied());
            let at: Vec<&str> = (0..=list.len())
                .filter_map(|index| pointer.segment_at(index))
                .collect();
            let expected: (Vec<&str>, Vec<&str>, usize, Option<&str>, bool) = (
                list.clone(),
                list.clone(),
                list.len(),
                list.last().copied(),
                list.is_empty(),
            );
            let actual: (Vec<&str>, Vec<&str>, usize, Option<&str>, bool) = (
                pointer.segments().collect(),
                at,
                pointer.len(),
                pointer.last_segment(),
                pointer.is_empty(),
            );
            assert_eq!(expected, actual, "{list:?}");
        }
    }

    #[test]
    fn pointers_of_different_segments_differ() {
        let mut pointers: Vec<String> = stored_lists()
            .into_iter()
            .map(|list| JsonPointer::from_segments(list).to_string())
            .collect();
        let expected: usize = pointers.len();
        pointers.sort_unstable();
        pointers.dedup();
        let actual: usize = pointers.len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn prefix_is_the_string_of_the_first_segments() {
        let pointer: JsonPointer = JsonPointer::from_segments(["a", "", "b/c", "é"]);
        let expected: Vec<&str> = vec!["", "/a", "/a/", "/a//b~1c", "/a//b~1c/é", "/a//b~1c/é"];
        let actual: Vec<&str> = (0..6).map(|len| pointer.prefix(len)).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_segments_encodes_tilde_and_slash() {
        let pointer: JsonPointer = JsonPointer::from(vec![
            "a~b".to_string(),
            "c/d".to_string(),
            "~/".to_string(),
            "é".to_string(),
        ]);
        let expected: &str = "/a~0b/c~1d/~0~1/é";
        let actual: &str = pointer.as_str();
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_no_segments_is_root() {
        let expected: JsonPointer = JsonPointer::root();
        let actual: JsonPointer = JsonPointer::from(Vec::<String>::new());
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_empty_segment_keeps_its_slash() {
        let pointer: JsonPointer = JsonPointer::from(vec![String::new(), "a".to_string()]);
        let expected: &str = "//a";
        let actual: &str = pointer.as_str();
        assert_eq!(expected, actual);
    }
}
