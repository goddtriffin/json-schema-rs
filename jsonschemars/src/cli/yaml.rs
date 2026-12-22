//! Reads `.yaml` / `.yml` files into a [`Value`] by the YAML 1.2 core schema
//! (DESIGN.md, *CLI*, YAML).

use json_schema_rs::shown_key;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use serde_saphyr::options::MergeKeyPolicy;
use serde_saphyr::{Options, Spanned};
use std::collections::HashSet;
use std::fmt;

/// Parses a YAML document into a [`Value`], resolving plain scalars by the
/// [YAML 1.2 core schema](https://yaml.org/spec/1.2.2/#103-core-schema): only `true` / `false`
/// (and their capitalised forms) are booleans, an integer is decimal (`012` is 12), `0o` octal or
/// `0x` hexadecimal, and any other spelling `serde-saphyr` reads as a number (`1_000`, `0b11`,
/// `-0x10`) stays a string. `<<` is an ordinary key, as YAML 1.2 has no merge keys.
pub(crate) fn from_slice(bytes: &[u8]) -> Result<Value, String> {
    let options: Options = serde_saphyr::options! {
        strict_booleans: true,
        merge_keys: MergeKeyPolicy::AsOrdinary,
    };
    let root: Spanned<Node> =
        serde_saphyr::from_slice_with_options(bytes, options).map_err(|e| e.to_string())?;
    Ok(into_value(root, bytes))
}

/// A YAML node as `serde-saphyr` types it, each child with where it is defined, so a number can be
/// re-read from its source text.
enum Node {
    Null,
    Bool(bool),
    U64(u64),
    I64(i64),
    F64(f64),
    String(String),
    Seq(Vec<Spanned<Node>>),
    Map(Vec<(String, Spanned<Node>)>),
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a YAML value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Node, D::Error> {
        Node::deserialize(deserializer)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Node, E> {
        Ok(Node::Bool(value))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Node, E> {
        Ok(Node::U64(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Node, E> {
        Ok(Node::I64(value))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Node, E> {
        Ok(Node::F64(value))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Node, E> {
        Ok(Node::String(value.to_string()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Node, E> {
        Ok(Node::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items: Vec<Spanned<Node>> = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(item) = seq.next_element::<Spanned<Node>>()? {
            items.push(item);
        }
        Ok(Node::Seq(items))
    }

    /// Refuses keys that are equal as strings: `serde-saphyr` refuses equal YAML keys, but `1` and
    /// `"1"` are two of those and one JSON key.
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut entries: Vec<(String, Spanned<Node>)> = Vec::new();
        let mut keys: HashSet<String> = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) {
                return Err(de::Error::custom(format_args!(
                    "duplicate mapping key: {}",
                    shown_key(&key)
                )));
            }
            entries.push((key, map.next_value()?));
        }
        Ok(Node::Map(entries))
    }
}

/// Converts `node` into a [`Value`], re-reading each number from its text in `source`. Recursion
/// is bounded by `serde-saphyr`'s nesting budget, which the parse already enforced.
fn into_value(node: Spanned<Node>, source: &[u8]) -> Value {
    let text: Option<&str> = node.defined.span().byte_offset().and_then(|offset: u64| {
        let start: usize = usize::try_from(offset).ok()?;
        let len: usize = usize::try_from(node.defined.span().byte_len()?).ok()?;
        std::str::from_utf8(source.get(start..start.checked_add(len)?)?).ok()
    });
    let tag: Tag = explicit_tag(source, node.defined.span().byte_offset());
    match node.value {
        Node::Null => Value::Null,
        Node::Bool(value) => Value::Bool(value),
        Node::U64(value) => core_number(text, tag, Value::from(value)),
        Node::I64(value) => core_number(text, tag, Value::from(value)),
        Node::F64(value) => core_number(text, tag, Value::from(value)),
        Node::String(value) => Value::String(value),
        Node::Seq(items) => Value::Array(
            items
                .into_iter()
                .map(|item: Spanned<Node>| into_value(item, source))
                .collect(),
        ),
        Node::Map(entries) => {
            let mut map: Map<String, Value> = Map::new();
            for (key, value) in entries {
                map.insert(key, into_value(value, source));
            }
            Value::Object(map)
        }
    }
}

/// The number `serde-saphyr` read (`parsed`), re-resolved from its source `text` by the YAML 1.2
/// core schema: a decimal integer is read in base 10 (so `012` is the integer 12, not a float),
/// `0o` / `0x` integers and floats keep `parsed`, and a spelling the core schema does not type as
/// a number is the string it is written as. Without `text` (a source with no byte offsets),
/// `parsed` stands.
fn core_number(text: Option<&str>, tag: Tag, parsed: Value) -> Value {
    let Some(text) = text else {
        return parsed;
    };
    // A quoted scalar under `!!int` / `!!float` is read by `serde-saphyr` from its content.
    if text.starts_with(['"', '\'']) {
        return as_tagged(tag, parsed);
    }
    match tag {
        // An explicit tag is the author's choice: `!!int` and `!!float` read the scalar as that
        // type, in whichever spelling `serde-saphyr` accepts (`0b11`, `1_000`, `012`).
        Tag::Int | Tag::Float => {
            let value: Value = if is_core_decimal_int(text) {
                decimal_int(text).unwrap_or(parsed)
            } else {
                parsed
            };
            return as_tagged(tag, value);
        }
        Tag::None => {}
    }
    if is_core_decimal_int(text) {
        return decimal_int(text).unwrap_or(parsed);
    }
    if is_core_prefixed_int(text) || is_core_float(text) {
        return parsed;
    }
    Value::String(text.to_string())
}

/// `value` as the type its explicit tag names: `!!float` makes a float of an integer.
fn as_tagged(tag: Tag, value: Value) -> Value {
    match (tag, &value) {
        (Tag::Float, Value::Number(number)) if !number.is_f64() => number
            .as_f64()
            .and_then(Number::from_f64)
            .map_or(value, Value::Number),
        _ => value,
    }
}

/// The explicit tag in front of the scalar starting at `offset`, if it is `!!int` or `!!float`
/// (or their verbatim `!<tag:yaml.org,2002:int>` form). An anchor may sit between the tag and the
/// scalar. The tag must be on the scalar's own line: a comment runs to the end of its line, so it
/// can never come between a same-line tag and the scalar, and a tag on an earlier line is ignored.
/// `serde-saphyr` does not report tags to a visitor, so they are read from the source, scanning
/// back over bytes (ASCII whitespace never occurs inside a multi-byte UTF-8 sequence), at a cost
/// of the length of the tokens read.
fn explicit_tag(source: &[u8], offset: Option<u64>) -> Tag {
    let Some(start) = offset.and_then(|offset: u64| usize::try_from(offset).ok()) else {
        return Tag::None;
    };
    let Some(mut rest) = source.get(..start) else {
        return Tag::None;
    };
    // At most a tag and an anchor precede a scalar.
    for _ in 0..2 {
        while let [head @ .., b' ' | b'\t'] = rest {
            rest = head;
        }
        let token_start: usize = rest
            .iter()
            .rposition(|b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
            .map_or(0, |index: usize| index + 1);
        let token: &[u8] = &rest[token_start..];
        match token {
            b"!!int" | b"!<tag:yaml.org,2002:int>" => return Tag::Int,
            b"!!float" | b"!<tag:yaml.org,2002:float>" => return Tag::Float,
            [b'&', ..] => rest = &rest[..token_start],
            _ => return Tag::None,
        }
    }
    Tag::None
}

/// The explicit YAML tag that changes how a number is read.
#[derive(Clone, Copy)]
enum Tag {
    None,
    Int,
    Float,
}

/// The integer a core decimal `text` (`012`, `-0`, a value past 64 bits) is, as JSON reads it.
fn decimal_int(text: &str) -> Option<Value> {
    // `012` and an integer past 64 bits are read as a float by `serde-saphyr`; JSON's own
    // number reading gives the integer, or the float JSON itself would give.
    let unsigned: &str = text.strip_prefix(['-', '+']).unwrap_or(text);
    let digits: &str = match unsigned.trim_start_matches('0') {
        "" => "0",
        digits => digits,
    };
    // `-0` is the integer 0; JSON's number reading would give the float -0.0.
    let json: String = if text.starts_with('-') && digits != "0" {
        format!("-{digits}")
    } else {
        digits.to_string()
    };
    serde_json::from_str::<Number>(&json)
        .ok()
        .map(Value::Number)
}

/// `[-+]?[0-9]+`: the core schema's decimal integer.
fn is_core_decimal_int(text: &str) -> bool {
    let digits: &str = text.strip_prefix(['-', '+']).unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b: u8| b.is_ascii_digit())
}

/// `0o[0-7]+` or `0x[0-9a-fA-F]+`: the core schema's octal and hexadecimal integers, unsigned.
fn is_core_prefixed_int(text: &str) -> bool {
    if let Some(digits) = text.strip_prefix("0o") {
        !digits.is_empty() && digits.bytes().all(|b: u8| matches!(b, b'0'..=b'7'))
    } else if let Some(digits) = text.strip_prefix("0x") {
        !digits.is_empty() && digits.bytes().all(|b: u8| b.is_ascii_hexdigit())
    } else {
        false
    }
}

/// `[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`: the core schema's finite float.
fn is_core_float(text: &str) -> bool {
    let unsigned: &str = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (mantissa, exponent): (&str, Option<&str>) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (unsigned, None),
    };
    let all_digits = |s: &str| s.bytes().all(|b: u8| b.is_ascii_digit());
    let mantissa_ok: bool = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            all_digits(whole) && all_digits(fraction) && !(whole.is_empty() && fraction.is_empty())
        }
        None => !mantissa.is_empty() && all_digits(mantissa),
    };
    let exponent_ok: bool = exponent.is_none_or(|exponent: &str| {
        let digits: &str = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        !digits.is_empty() && all_digits(digits)
    });
    mantissa_ok && exponent_ok
}

#[cfg(test)]
mod tests {
    use super::from_slice;
    use serde_json::{Value, json};

    /// The `Value` each plain scalar in `yaml` (one per line, as `- <scalar>`) becomes.
    fn scalars(lines: &[&str]) -> Result<Value, String> {
        let yaml: String = lines
            .iter()
            .flat_map(|line: &&str| ["- ", line, "\n"])
            .collect();
        from_slice(yaml.as_bytes())
    }

    #[test]
    fn only_core_spellings_are_booleans() {
        let expected: Result<Value, String> = Ok(json!([
            true, true, true, false, false, false, "yes", "Yes", "no", "NO", "on", "OFF", "y", "N"
        ]));
        let actual: Result<Value, String> = scalars(&[
            "true", "True", "TRUE", "false", "False", "FALSE", "yes", "Yes", "no", "NO", "on",
            "OFF", "y", "N",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn decimal_integers_with_leading_zeros_are_integers() {
        let expected: Result<Value, String> = Ok(json!([12, 8, -12, 12, 0, 0, 0, 7]));
        let actual: Result<Value, String> =
            scalars(&["012", "08", "-012", "+012", "00", "-00", "-0", "0007"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn core_integers_keep_their_value() {
        let expected: Result<Value, String> = Ok(json!([0, 12, -12, 12, 15, 16, 255]));
        let actual: Result<Value, String> =
            scalars(&["0", "12", "-12", "+12", "0o17", "0x10", "0xfF"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn non_core_number_spellings_are_strings() {
        let expected: Result<Value, String> = Ok(json!([
            "1_000", "0b11", "-0x10", "+0o17", "0X10", "0O17", "0x_10", "1_000.5"
        ]));
        let actual: Result<Value, String> = scalars(&[
            "1_000", "0b11", "-0x10", "+0o17", "0X10", "0O17", "0x_10", "1_000.5",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn core_floats_keep_their_value() {
        let expected: Result<Value, String> =
            Ok(json!([0.5, 0.5, -0.5, 1000.0, 1.0, 12.5, 0.012, 1.0e-3]));
        let actual: Result<Value, String> =
            scalars(&[".5", "0.5", "-.5", "1e3", "1.", "012.5", "0.012", "1E-3"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn integer_past_64_bits_is_read_like_json() {
        let expected: Result<Value, String> = Ok(Value::Array(vec![
            serde_json::from_str("123456789012345678901234").expect("json"),
            serde_json::from_str("123456789012345678901234").expect("json"),
        ]));
        let actual: Result<Value, String> =
            scalars(&["123456789012345678901234", "0123456789012345678901234"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn quoted_and_tagged_scalars_stay_strings() {
        let expected: Result<Value, String> =
            Ok(json!(["012", "012", "yes", "012", "0b11", "true"]));
        let actual: Result<Value, String> = scalars(&[
            "'012'",
            "\"012\"",
            "'yes'",
            "!!str 012",
            "!!str 0b11",
            "!!str true",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn nulls_and_other_strings_are_unchanged() {
        let expected: Result<Value, String> = Ok(json!([
            null,
            null,
            null,
            null,
            "1:30",
            "2001-12-14",
            "text",
            ".nan_"
        ]));
        let actual: Result<Value, String> = scalars(&[
            "~",
            "null",
            "Null",
            "NULL",
            "1:30",
            "2001-12-14",
            "text",
            ".nan_",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn mapping_values_and_aliases_are_resolved_by_the_core_schema() {
        let expected: Result<Value, String> = Ok(json!({
            "country": "NO",
            "zip": 12,
            "a": {"n": 7},
            "copy": {"n": 7},
            "list": [12, "on"]
        }));
        let actual: Result<Value, String> =
            from_slice(b"country: NO\nzip: 012\na: &a\n  n: 07\ncopy: *a\nlist: [012, on]\n");
        assert_eq!(expected, actual);
    }

    #[test]
    fn merge_key_is_an_ordinary_key() {
        let expected: Result<Value, String> =
            Ok(json!({"base": {"x": 1}, "derived": {"<<": {"x": 1}, "y": 2}}));
        let actual: Result<Value, String> =
            from_slice(b"base: &b\n  x: 1\nderived:\n  <<: *b\n  y: 2\n");
        assert_eq!(expected, actual);
    }

    #[test]
    fn keys_equal_as_strings_are_refused() {
        for yaml in [
            "1: x\n\"1\": y\n",
            "\"1\": x\n1: y\n",
            "true: x\n'true': y\n",
            "a: [{1: x, \"1\": y}]\n",
            "\"a\": x\na: y\n",
        ] {
            let expected: bool = true;
            let actual: Result<Value, String> = from_slice(yaml.as_bytes());
            let refused: bool = actual
                .as_ref()
                .is_err_and(|e: &String| e.contains("duplicate mapping key"));
            assert_eq!(expected, refused, "{yaml:?}: {actual:?}");
        }
    }

    #[test]
    fn repeated_key_is_shown_escaped() {
        let expected: (bool, bool) = (true, false);
        let message: String =
            from_slice(b"\"\\e[2J\": 1\n\"\\e[2J\": 2\n").expect_err("a repeated key");
        let actual: (bool, bool) = (
            message.contains("duplicate mapping key"),
            message.contains('\u{1b}'),
        );
        assert_eq!(expected, actual, "{message:?}");
    }

    /// Spans count from the start of the bytes, byte order mark included.
    #[test]
    fn numbers_after_a_byte_order_mark_are_resolved_from_their_text() {
        let expected: Result<Value, String> = Ok(json!({"a": 12, "b": "0b11", "c": 7, "d": "é"}));
        let actual: Result<Value, String> =
            from_slice("\u{FEFF}d: é\na: 012\nb: 0b11\nc: 7\n".as_bytes());
        assert_eq!(expected, actual);
    }

    #[test]
    fn root_scalar_is_resolved_by_the_core_schema() {
        let expected: Vec<Result<Value, String>> =
            vec![Ok(json!(12)), Ok(json!("yes")), Ok(json!("0b11"))];
        let actual: Vec<Result<Value, String>> = [&b"012\n"[..], b"yes\n", b"0b11\n"]
            .into_iter()
            .map(from_slice)
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn quoted_scalars_under_a_number_tag_keep_their_content() {
        let expected: Result<Value, String> = Ok(json!([12, 1.5, 12.0, -3]));
        let actual: Result<Value, String> = scalars(&[
            "!!int \"12\"",
            "!!float '1.5'",
            "!!float \"12\"",
            "!!int '-3'",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn tags_on_other_lines_or_in_comments_are_ignored() {
        let cases: [(&str, Value); 8] = [
            ("a: # !!float\n  2\n", json!({"a": 2})),
            ("[1, # !!float\n 2]\n", json!([1, 2])),
            ("# !!int\n012\n", json!(12)),
            ("a: !!float # c\n  1\n", json!({"a": 1})),
            ("a: !!float\n  1\n", json!({"a": 1})),
            ("a: !!float 1\n", json!({"a": 1.0})),
            ("é: !!int 1\n", json!({"é": 1})),
            ("\"ü\": !!float 1\n", json!({"ü": 1.0})),
        ];
        for (yaml, expected) in cases {
            let actual: Result<Value, String> = from_slice(yaml.as_bytes());
            assert_eq!(Ok(expected), actual, "{yaml:?}");
        }
    }

    #[test]
    fn int_tag_reads_an_integer() {
        let expected: Result<Value, String> = Ok(json!([3, 15, 255, 1000, 0, 5, 7, 2]));
        let actual: Result<Value, String> = scalars(&[
            "!!int 0b11",
            "!!int 0o17",
            "!!int 0xff",
            "!!int 1_000",
            "!!int -0",
            "!!int &a 5",
            "&b !!int 7",
            "!<tag:yaml.org,2002:int> 2",
        ]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn float_tag_reads_a_float() {
        let expected: Result<Value, String> = Ok(json!([1.0, 12.0, -3.0, 1.5, 1000.0, 2.0, 4.0]));
        let actual: Result<Value, String> = scalars(&[
            "!!float 1",
            "!!float 012",
            "!!float -3",
            "!!float 1.5",
            "!!float 1e3",
            "!!float &a 2",
            "!<tag:yaml.org,2002:float> 4",
        ]);
        assert_eq!(expected, actual);
        let value: Value = scalars(&["!!float 1"]).expect("parses");
        assert!(value[0].is_f64());
    }

    #[test]
    fn str_tag_stays_a_string_and_bool_tag_keeps_the_core_spellings() {
        let expected: Vec<Result<Value, String>> =
            vec![Ok(json!(["1", "0b11", "yes"])), Ok(json!([true, false]))];
        let actual: Vec<Result<Value, String>> = vec![
            scalars(&["!!str 1", "!!str 0b11", "!!str yes"]),
            scalars(&["!!bool true", "!!bool False"]),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn int_tag_on_a_leading_zero_is_an_error_as_before() {
        let actual: Result<Value, String> = scalars(&["!!int 012"]);
        assert!(actual.is_err(), "{actual:?}");
    }

    #[test]
    fn bool_tag_on_a_non_core_spelling_is_an_error() {
        let actual: Result<Value, String> = scalars(&["!!bool yes"]);
        assert!(actual.is_err(), "{actual:?}");
    }
}
