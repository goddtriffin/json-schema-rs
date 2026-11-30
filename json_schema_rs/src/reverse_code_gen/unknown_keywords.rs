//! Which unknown keywords of a generated document hold schemas the conversion must reach.
//!
//! The registry reads the value of a keyword its dialect does not define only when a `$ref`'s
//! JSON Pointer passes through it; inside, every object with a keyword of the dialect is a
//! schema ([`is_schema_content`]), and the values of its own unknown keywords are read the same
//! way. The conversion (see [`super::dialect`] and [`super::ref_tails`]) enters an unknown
//! keyword by a rule that does not resolve URIs: some ref's pointer fragment names the keyword
//! right after tokens that end the keyword's location. Every pointer the registry follows
//! through the keyword meets it, since the resource it is read from holds the keyword's schema;
//! a keyword that only looks reached is extension data no ref evaluates, so converting it
//! changes no verdict.
//!
//! [`is_schema_content`]: crate::json_schema::registry::is_schema_content

use super::REFERENCE_KEYWORDS;
use crate::json_pointer::{decode_token, fragment_to_pointer};
use serde_json::Value;
use std::collections::HashMap;

/// The decoded JSON Pointer fragments of the refs of a document.
pub(super) struct RefPointers {
    /// Each fragment's tokens.
    pointers: Vec<Vec<String>>,
    /// For each token, where it appears: `(pointer, index)`.
    by_token: HashMap<String, Vec<(usize, usize)>>,
}

impl RefPointers {
    /// The pointer fragments of every ref (any of [`REFERENCE_KEYWORDS`] with a string value)
    /// in `values`, wherever it sits: in a schema, in an unknown keyword or in data. A ref in
    /// data adds pointers no ref follows, which only widens what is entered.
    pub(super) fn scan<'v>(values: impl IntoIterator<Item = &'v Value>) -> Self {
        let mut pointers: Vec<Vec<String>> = Vec::new();
        let mut stack: Vec<&'v Value> = values.into_iter().collect();
        while let Some(value) = stack.pop() {
            match value {
                Value::Object(map) => {
                    for keyword in REFERENCE_KEYWORDS {
                        if let Some(tokens) = map
                            .get(keyword)
                            .and_then(Value::as_str)
                            .and_then(pointer_tokens)
                        {
                            pointers.push(tokens);
                        }
                    }
                    stack.extend(map.values());
                }
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        let mut by_token: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for (pointer, tokens) in pointers.iter().enumerate() {
            for (index, token) in tokens.iter().enumerate() {
                by_token
                    .entry(token.clone())
                    .or_default()
                    .push((pointer, index));
            }
        }
        RefPointers { pointers, by_token }
    }

    /// Whether the unknown keyword `keyword` of the schema at `location` (its JSON Pointer
    /// tokens in the document) is entered: some ref's pointer names `keyword` right after
    /// tokens that end `location`.
    pub(super) fn enters(&self, location: &[String], keyword: &str) -> bool {
        self.by_token
            .get(keyword)
            .is_some_and(|places: &Vec<(usize, usize)>| {
                places
                    .iter()
                    .any(|&(pointer, index)| location.ends_with(&self.pointers[pointer][..index]))
            })
    }

    /// Whether some ref's pointer ends at `location` (JSON Pointer tokens in the document): a
    /// value it names inside an entered keyword is a schema whatever it holds.
    pub(super) fn names(&self, location: &[String]) -> bool {
        location.last().is_some_and(|last: &String| {
            self.by_token.get(last).is_some_and(|places| {
                places.iter().any(|&(pointer, index)| {
                    let tokens: &[String] = &self.pointers[pointer];
                    index + 1 == tokens.len() && location.ends_with(tokens)
                })
            })
        })
    }
}

/// The decoded tokens of the JSON Pointer fragment of `reference`; none when it has no
/// fragment, or one that is not a JSON Pointer.
fn pointer_tokens(reference: &str) -> Option<Vec<String>> {
    let (_, fragment) = reference.split_once('#')?;
    let pointer = fragment_to_pointer(fragment)?;
    let raw: &str = pointer.strip_prefix('/')?;
    raw.split('/')
        .map(decode_token)
        .collect::<Result<Vec<String>, _>>()
        .ok()
}

/// The decoded tokens of the JSON Pointer `pointer` (as the conversion writes it, each token
/// escaped).
pub(super) fn tokens_of(pointer: &str) -> Vec<String> {
    pointer
        .split('/')
        .skip(1)
        .map(|token: &str| decode_token(token).unwrap_or_else(|_| token.to_string()))
        .collect()
}
