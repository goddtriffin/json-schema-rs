//! Positions in a document's text: where the value a JSON Pointer names starts, and where a
//! parse error points. The editors place the caret by line and UTF-16 column, so that is what
//! every position here is.
//!
//! The text is scanned, never parsed into a tree: the scan skips the values the pointer does not
//! enter, with a depth counter rather than recursion, so a deeply nested document cannot
//! overflow the stack.

use serde::{Deserialize, Serialize};

/// A place in a document's text, as the editor counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// 1-based line.
    pub line: u32,
    /// 1-based column, in UTF-16 code units (what a browser's string index counts).
    pub column: u32,
}

/// The position of the byte at `offset` (clamped to `text`, and down to a character boundary).
#[must_use]
pub fn position_of_offset(text: &str, offset: usize) -> Position {
    let mut offset: usize = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before: &str = &text[..offset];
    let line_start: usize = before.rfind('\n').map_or(0, |newline: usize| newline + 1);
    let line: usize = before.bytes().filter(|byte: &u8| *byte == b'\n').count() + 1;
    let column: usize = before[line_start..].encode_utf16().count() + 1;
    Position {
        line: saturate(line),
        column: saturate(column),
    }
}

/// The positions of the bytes at `offsets` (each as [`position_of_offset`] gives it), in one walk
/// over `text` however many there are.
#[must_use]
pub fn positions_of_offsets(text: &str, offsets: &[usize]) -> Vec<Position> {
    let mut order: Vec<usize> = (0..offsets.len()).collect();
    order.sort_by_key(|&index: &usize| offsets[index]);
    let mut positions: Vec<Position> = vec![Position { line: 1, column: 1 }; offsets.len()];
    let mut order: std::iter::Peekable<std::vec::IntoIter<usize>> = order.into_iter().peekable();
    let (mut line, mut column): (usize, usize) = (1, 1);
    for (start, character) in text.char_indices() {
        // Those before the next character are at this one.
        let next: usize = start + character.len_utf8();
        while let Some(index) = order.next_if(|&index: &usize| offsets[index] < next) {
            positions[index] = Position {
                line: saturate(line),
                column: saturate(column),
            };
        }
        if order.peek().is_none() {
            break;
        }
        if character == '\n' {
            (line, column) = (line + 1, 1);
        } else {
            column += character.len_utf16();
        }
    }
    for index in order {
        positions[index] = Position {
            line: saturate(line),
            column: saturate(column),
        };
    }
    positions
}

/// The position `serde_json` reports for a parse error (`line`, 1-based; `column`, 1-based in
/// bytes), converted to a UTF-16 column. Line 0 (an error with no position) becomes 1:1. `text`
/// is the editor's text: when it starts with a byte order mark, `serde_json` read the text after
/// it, so the first line's columns move past it.
#[must_use]
pub fn position_of_parse_error(text: &str, line: usize, column: usize) -> Position {
    if line == 0 {
        return Position { line: 1, column: 1 };
    }
    let line_start: usize = if line == 1 {
        bom_len(text)
    } else {
        text.match_indices('\n')
            .nth(line - 2)
            .map_or(text.len(), |(index, _): (usize, &str)| index + 1)
    };
    // Column 0: nothing on the line was read, so the error is at the end of the line before
    // (a token cut short by a newline).
    if column == 0 && line > 1 {
        return position_of_offset(text, line_start - 1);
    }
    let line_end: usize = text[line_start..]
        .find('\n')
        .map_or(text.len(), |end: usize| line_start + end);
    // serde_json's column is the count of bytes read on the line, so the error is at the last
    // byte read: one before it.
    let offset: usize = (line_start + column.saturating_sub(1)).min(line_end);
    position_of_offset(text, offset)
}

/// Where the value `pointer` names starts in `text`, or `None` when the text has no such value
/// (or is not JSON). An object member is located at its key, so the line shows the property's
/// name; the root and array items at the value itself.
#[must_use]
pub fn locate(text: &str, pointer: &str) -> Option<Position> {
    locate_offset(text, pointer).map(|offset: usize| position_of_offset(text, offset))
}

/// [`locate`] as a byte offset.
#[must_use]
pub fn locate_offset(text: &str, pointer: &str) -> Option<usize> {
    let segments: Vec<String> = decode_pointer(pointer)?;
    let bytes: &[u8] = text.as_bytes();
    let mut at: usize = skip_whitespace(bytes, bom_len(text));
    let mut located: usize = at;
    for segment in &segments {
        match bytes.get(at)? {
            b'{' => {
                let (key_at, value_at): (usize, usize) = find_member(text, at, segment)?;
                located = key_at;
                at = value_at;
            }
            b'[' => {
                let index: usize = parse_index(segment)?;
                at = find_item(bytes, at, index)?;
                located = at;
            }
            _ => return None,
        }
    }
    Some(located)
}

/// A JSON Pointer's reference tokens, unescaped (`~1` is `/`, `~0` is `~`); `None` when it is
/// neither empty nor starts with `/`.
fn decode_pointer(pointer: &str) -> Option<Vec<String>> {
    if pointer.is_empty() {
        return Some(Vec::new());
    }
    let rest: &str = pointer.strip_prefix('/')?;
    Some(
        rest.split('/')
            .map(|token: &str| token.replace("~1", "/").replace("~0", "~"))
            .collect(),
    )
}

/// An array index token: digits only, no leading zero (RFC 6901 §4).
fn parse_index(segment: &str) -> Option<usize> {
    if segment.is_empty()
        || !segment.bytes().all(|byte: u8| byte.is_ascii_digit())
        || (segment.len() > 1 && segment.starts_with('0'))
    {
        return None;
    }
    segment.parse().ok()
}

/// The length of the one leading byte order mark the parse skips (`json_schema_rs::skip_bom`), or 0.
fn bom_len(text: &str) -> usize {
    text.len() - json_schema_rs::skip_bom(text).len()
}

fn skip_whitespace(bytes: &[u8], mut at: usize) -> usize {
    while let Some(byte) = bytes.get(at) {
        if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
            break;
        }
        at += 1;
    }
    at
}

/// The offset just past the string that starts (with its quote) at `at`.
fn skip_string(bytes: &[u8], at: usize) -> Option<usize> {
    let mut index: usize = at + 1;
    loop {
        match bytes.get(index)? {
            b'"' => return Some(index + 1),
            b'\\' => index += 2,
            _ => index += 1,
        }
    }
}

/// The offset just past the value that starts at `at`: a string, a container (by depth count,
/// skipping the strings inside it), or a scalar (up to its delimiter).
fn skip_value(bytes: &[u8], at: usize) -> Option<usize> {
    match bytes.get(at)? {
        b'"' => skip_string(bytes, at),
        b'{' | b'[' => {
            let mut depth: usize = 0;
            let mut index: usize = at;
            loop {
                match bytes.get(index)? {
                    b'"' => {
                        index = skip_string(bytes, index)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            return Some(index + 1);
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
        }
        _ => {
            let mut index: usize = at;
            while let Some(byte) = bytes.get(index) {
                if matches!(byte, b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                index += 1;
            }
            (index > at).then_some(index)
        }
    }
}

/// In the object at `at`, the member named `name`: its key's offset and its value's. The last
/// one wins when a name repeats, as it does when `serde_json` reads the object.
fn find_member(text: &str, at: usize, name: &str) -> Option<(usize, usize)> {
    let bytes: &[u8] = text.as_bytes();
    let mut found: Option<(usize, usize)> = None;
    let mut index: usize = skip_whitespace(bytes, at + 1);
    if bytes.get(index)? == &b'}' {
        return None;
    }
    loop {
        if bytes.get(index)? != &b'"' {
            return None;
        }
        let key_end: usize = skip_string(bytes, index)?;
        let key: String = serde_json::from_str(&text[index..key_end]).ok()?;
        let colon: usize = skip_whitespace(bytes, key_end);
        if bytes.get(colon)? != &b':' {
            return None;
        }
        let value_at: usize = skip_whitespace(bytes, colon + 1);
        if key == name {
            found = Some((index, value_at));
        }
        let value_end: usize = skip_value(bytes, value_at)?;
        index = skip_whitespace(bytes, value_end);
        match bytes.get(index)? {
            b',' => index = skip_whitespace(bytes, index + 1),
            b'}' => return found,
            _ => return None,
        }
    }
}

/// In the array at `at`, the offset of item `wanted`.
fn find_item(bytes: &[u8], at: usize, wanted: usize) -> Option<usize> {
    let mut index: usize = skip_whitespace(bytes, at + 1);
    if bytes.get(index)? == &b']' {
        return None;
    }
    let mut item: usize = 0;
    loop {
        if item == wanted {
            return Some(index);
        }
        let end: usize = skip_value(bytes, index)?;
        index = skip_whitespace(bytes, end);
        match bytes.get(index)? {
            b',' => index = skip_whitespace(bytes, index + 1),
            _ => return None,
        }
        item += 1;
    }
}

fn saturate(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::{
        Position, locate, position_of_offset, position_of_parse_error, positions_of_offsets,
    };

    const DOCUMENT: &str =
        "{\n  \"a\": {\n    \"b/c\": [10, {\"d\": \"}]\"}, 30]\n  },\n  \"é\": 1\n}";

    #[test]
    fn many_offsets_are_located_as_each_is_alone() {
        let text: &str = "a\r\n\u{e9}\u{1f600}b\n\nend";
        let offsets: Vec<usize> = (0..=text.len() + 2).rev().chain([3, 3, 0]).collect();
        let expected: Vec<Position> = offsets
            .iter()
            .map(|&offset: &usize| position_of_offset(text, offset))
            .collect();
        let actual: Vec<Position> = positions_of_offsets(text, &offsets);
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_is_located_at_its_first_character() {
        let expected: Option<Position> = Some(Position { line: 1, column: 3 });
        let actual: Option<Position> = locate("  {}", "");
        assert_eq!(expected, actual);
    }

    #[test]
    fn member_is_located_at_its_key() {
        let expected: Option<Position> = Some(Position { line: 2, column: 3 });
        let actual: Option<Position> = locate(DOCUMENT, "/a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn escaped_pointer_token_names_a_key_with_a_slash() {
        let expected: Option<Position> = Some(Position { line: 3, column: 5 });
        let actual: Option<Position> = locate(DOCUMENT, "/a/b~1c");
        assert_eq!(expected, actual);
    }

    #[test]
    fn array_item_is_located_past_strings_holding_brackets() {
        let expected: Option<Position> = Some(Position {
            line: 3,
            column: 30,
        });
        let actual: Option<Position> = locate(DOCUMENT, "/a/b~1c/2");
        assert_eq!(expected, actual);
    }

    #[test]
    fn key_after_a_non_ascii_key_counts_utf16_columns() {
        let expected: Option<Position> = Some(Position { line: 5, column: 3 });
        let actual: Option<Position> = locate(DOCUMENT, "/é");
        assert_eq!(expected, actual);
    }

    #[test]
    fn missing_member_is_not_located() {
        let expected: Option<Position> = None;
        let actual: Option<Position> = locate(DOCUMENT, "/a/missing");
        assert_eq!(expected, actual);
    }

    #[test]
    fn index_past_the_end_is_not_located() {
        let expected: Option<Position> = None;
        let actual: Option<Position> = locate(DOCUMENT, "/a/b~1c/3");
        assert_eq!(expected, actual);
    }

    #[test]
    fn repeated_key_is_located_at_its_last_occurrence() {
        let expected: Option<Position> = Some(Position {
            line: 1,
            column: 10,
        });
        let actual: Option<Position> = locate("{\"k\": 1, \"k\": 2}", "/k");
        assert_eq!(expected, actual);
    }

    #[test]
    fn deeply_nested_value_is_skipped_without_recursion() {
        let depth: usize = 100_000;
        let text: String = format!("[{}{}, 7]", "[".repeat(depth), "]".repeat(depth));
        let expected: Option<Position> = Some(Position {
            line: 1,
            column: u32::try_from(2 * depth + 4).expect("small"),
        });
        let actual: Option<Position> = locate(&text, "/1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn offset_counts_astral_characters_as_two_columns() {
        let expected: Position = Position { line: 1, column: 4 };
        let actual: Position = position_of_offset("\"😀\"", 5);
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_error_on_a_later_line_is_converted() {
        let text: &str = "{\n  \"a\": tru\n}";
        let error: serde_json::Error =
            serde_json::from_str::<serde_json::Value>(text).expect_err("malformed");
        let expected: Position = Position {
            line: 2,
            column: 11,
        };
        let actual: Position = position_of_parse_error(text, error.line(), error.column());
        assert_eq!(expected, actual);
    }

    #[test]
    fn value_after_a_leading_bom_counts_the_bom_as_one_column() {
        let expected: Vec<Option<Position>> = vec![
            Some(Position { line: 1, column: 2 }),
            Some(Position { line: 1, column: 3 }),
            Some(Position { line: 2, column: 3 }),
            Some(Position { line: 1, column: 7 }),
        ];
        let actual: Vec<Option<Position>> = vec![
            locate("\u{FEFF}{\"a\": 1}", ""),
            locate("\u{FEFF}{\"a\": 1}", "/a"),
            locate("\u{FEFF}{\n  \"a\": 1}", "/a"),
            locate("\u{FEFF} [1, 2]", "/1"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn only_one_leading_bom_is_skipped_when_locating() {
        let expected: Vec<Option<Position>> = vec![None, None];
        let actual: Vec<Option<Position>> = vec![
            locate("\u{FEFF}\u{FEFF}{\"a\": 1}", "/a"),
            locate(" \u{FEFF}{\"a\": 1}", "/a"),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn parse_error_after_a_leading_bom_counts_the_bom_as_one_column_on_the_first_line() {
        for body in [
            "{\"a\": tru}",
            "{\n  \"a\": tru\n}",
            "\n",
            "",
            "[1,\n",
            "\"é😀",
        ] {
            let error: serde_json::Error =
                serde_json::from_str::<serde_json::Value>(body).expect_err("malformed");
            let plain: Position = position_of_parse_error(body, error.line(), error.column());
            let expected: Position = Position {
                line: plain.line,
                column: if plain.line == 1 {
                    plain.column + 1
                } else {
                    plain.column
                },
            };
            let text: String = format!("\u{FEFF}{body}");
            let actual: Position = position_of_parse_error(&text, error.line(), error.column());
            assert_eq!(expected, actual, "{body:?}");
        }
    }
}
