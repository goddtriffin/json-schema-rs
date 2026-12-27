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
//! Only refs the registry can follow count: those of schemas outside unknown keywords, and of every
//! schema inside an entered one. A ref that enters a keyword reaches its whole value, as the
//! registry classifies it whole once any pointer passes through it: the keyword's other entries and
//! the unknown keywords nested in it are read too, so their refs enter more keywords whether or not
//! anything evaluates them. A `$ref` in data (a `default`, or an `x-` value outside every entered
//! keyword) is no ref, so it enters nothing. Entering a keyword can bring more refs, which can
//! enter more keywords: [`RefPointers`] matches each ref and each keyword once, whichever comes
//! first, so the whole fixpoint is linear in the refs' tokens and the keywords' locations.
//!
//! One keyword is a schema to the target and unknown to the model: an `additionalItems` beside no
//! array `items` ([`is_opaque`]). The conversion walks it as the schema it is, but a ref whose
//! pointer passes through it makes the model read its whole value, so it enters every unknown
//! keyword anywhere below ([`RefPointers::add_opaque`]).
//!
//! [`is_schema_content`]: crate::json_schema::registry::is_schema_content

use crate::json_pointer::{decode_token, fragment_to_pointer};
use crate::json_schema::Dialect;
use crate::json_schema::registry::INSTANCE_KEYWORDS;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};

/// The multiplier of the rolling hash of a token sequence: `H(s + [t]) = H(s) * B + h(t)`.
const BASE: u64 = 0x9E37_79B9_7F4A_7C15;

/// Whether `key`, a subschema keyword of the target's draft in a schema written in `source`, is
/// unknown to `source` (2020-12, the model): the registry reads its value there as an unknown
/// keyword's, whole once a ref's pointer passes through it. Only `additionalItems` is such a
/// keyword.
pub(super) fn is_opaque(key: &str, source: Dialect) -> bool {
    key == "additionalItems" && source.keyword(key).is_none()
}

/// An unknown keyword waiting for a ref to enter it.
struct Keyword {
    /// The JSON Pointer tokens of the schema that holds it.
    location: Vec<String>,
    name: String,
    entered: bool,
    /// Its number, none for an opaque keyword ([`RefPointers::add_opaque`]).
    number: Option<usize>,
    /// The keywords below an opaque one, which enter with it.
    below: Vec<usize>,
}

/// The decoded JSON Pointer fragments of the refs of a document, matched against its unknown
/// keywords as either arrives. Lookups go through rolling hashes of token sequences and are
/// confirmed by comparing the tokens, so a hash collision costs time, never a wrong answer.
pub(super) struct RefPointers {
    state: RandomState,
    /// Each ref's tokens.
    pointers: Vec<Vec<String>>,
    /// `(ref, index)` for each token, by the hash of the tokens before it and of itself.
    prefixes: HashMap<u64, Vec<(usize, usize)>>,
    /// Each ref, by the hash of all its tokens.
    wholes: HashMap<u64, Vec<usize>>,
    keywords: Vec<Keyword>,
    /// The index in `keywords` of each numbered keyword.
    numbered: Vec<usize>,
    /// The index in `keywords` of each opaque keyword, by the location of its value.
    opaque: HashMap<Vec<String>, usize>,
    /// Each keyword not yet entered, by the hash of each suffix of its location and of its
    /// name: the key a ref's token naming it looks up.
    waiting: HashMap<u64, Vec<usize>>,
    /// Keywords entered and not yet handed out by [`RefPointers::next_entered`].
    entered: VecDeque<usize>,
    /// The data keywords, each as its location and name.
    data: Vec<(Vec<String>, String)>,
    /// Each data keyword, by the same keys as `waiting`: unlike an unknown keyword, it keeps
    /// waiting once a ref names it, since each ref names a value of its own there.
    data_waiting: HashMap<u64, Vec<usize>>,
    /// The values refs name inside data keywords, not yet read by
    /// [`RefPointers::next_data_target`]: the keyword's number and the tokens past it.
    data_targets: VecDeque<(usize, Vec<String>)>,
    /// Every value [`RefPointers::next_data_target`] handed out, so each is handed out once.
    data_seen: HashSet<(usize, Vec<String>)>,
}

impl RefPointers {
    pub(super) fn new() -> Self {
        RefPointers {
            state: RandomState::new(),
            pointers: Vec::new(),
            prefixes: HashMap::new(),
            wholes: HashMap::new(),
            keywords: Vec::new(),
            numbered: Vec::new(),
            opaque: HashMap::new(),
            waiting: HashMap::new(),
            entered: VecDeque::new(),
            data: Vec::new(),
            data_waiting: HashMap::new(),
            data_targets: VecDeque::new(),
            data_seen: HashSet::new(),
        }
    }

    fn token_hash(&self, token: &str) -> u64 {
        self.state.hash_one(token)
    }

    /// The key of a token named `keyword` after tokens hashing to `before`.
    fn key(&self, before: u64, keyword: u64) -> u64 {
        self.state.hash_one((before, keyword))
    }

    /// Adds the JSON Pointer fragment of `reference`, the value of a ref the registry can
    /// follow (none when it has no such fragment). Each keyword it enters is queued for
    /// [`RefPointers::next_entered`].
    pub(super) fn add(&mut self, reference: &str) {
        let Some(tokens) = pointer_tokens(reference) else {
            return;
        };
        let pointer: usize = self.pointers.len();
        let mut before: u64 = 0;
        for (index, token) in tokens.iter().enumerate() {
            let hash: u64 = self.token_hash(token);
            let key: u64 = self.key(before, hash);
            self.prefixes.entry(key).or_default().push((pointer, index));
            if let Some(waiting) = self.waiting.get_mut(&key) {
                let keywords: &[Keyword] = &self.keywords;
                let mut matched: Vec<usize> = Vec::new();
                waiting.retain(|&id: &usize| {
                    let keyword: &Keyword = &keywords[id];
                    if keyword.entered {
                        return false;
                    }
                    if keyword.name == *token && keyword.location.ends_with(&tokens[..index]) {
                        matched.push(id);
                        return false;
                    }
                    true
                });
                for id in matched {
                    self.enter(id);
                }
            }
            if let Some(waiting) = self.data_waiting.get(&key) {
                for &id in waiting {
                    let (location, name) = &self.data[id];
                    if name == token && location.ends_with(&tokens[..index]) {
                        self.data_targets
                            .push_back((id, tokens[index + 1..].to_vec()));
                    }
                }
            }
            before = before.wrapping_mul(BASE).wrapping_add(hash);
        }
        self.wholes.entry(before).or_default().push(pointer);
        self.pointers.push(tokens);
    }

    /// Marks the keyword at `index` entered, and with an opaque one every keyword below it (the
    /// opaque ones there included, so nothing below those is left), and queues the numbered ones.
    fn enter(&mut self, index: usize) {
        let below: Vec<usize> = std::mem::take(&mut self.keywords[index].below);
        for index in std::iter::once(index).chain(below) {
            let keyword: &mut Keyword = &mut self.keywords[index];
            if !std::mem::replace(&mut keyword.entered, true) {
                self.entered.extend(keyword.number);
            }
        }
    }

    /// Adds the opaque keyword `keyword` ([`is_opaque`]) of the schema at `location`: a ref that
    /// would enter it, were it added by [`RefPointers::add_keyword`], enters every unknown keyword
    /// below it instead, and it is neither numbered nor handed out. Every opaque keyword is added
    /// before the unknown and opaque keywords below it.
    pub(super) fn add_opaque(&mut self, location: Vec<String>, keyword: String) {
        let index: usize = self.keywords.len();
        let mut value: Vec<String> = location.clone();
        value.push(keyword.clone());
        self.register(location, keyword, None);
        self.opaque.insert(value, index);
    }

    /// Adds the unknown keyword `keyword` of the schema at `location` (its JSON Pointer tokens
    /// in the document), numbered by the order of these calls. It is entered once some ref's
    /// pointer names `keyword` right after tokens that end `location`, then queued for
    /// [`RefPointers::next_entered`].
    pub(super) fn add_keyword(&mut self, location: Vec<String>, keyword: String) {
        let number: usize = self.numbered.len();
        self.numbered.push(self.keywords.len());
        self.register(location, keyword, Some(number));
    }

    /// [`RefPointers::add_keyword`], or [`RefPointers::add_opaque`] when `number` is none.
    fn register(&mut self, location: Vec<String>, keyword: String, number: Option<usize>) {
        let index: usize = self.keywords.len();
        let name: u64 = self.token_hash(&keyword);
        let mut keys: Vec<u64> = Vec::with_capacity(location.len() + 1);
        let mut entered: bool = false;
        // The hash of `location[start..]`, from the empty suffix up.
        let mut suffix: u64 = 0;
        let mut power: u64 = 1;
        for start in (0..=location.len()).rev() {
            if start < location.len() {
                suffix = suffix.wrapping_add(self.token_hash(&location[start]).wrapping_mul(power));
                power = power.wrapping_mul(BASE);
            }
            let key: u64 = self.key(suffix, name);
            entered = self.prefixes.get(&key).is_some_and(|places| {
                places.iter().any(|&(pointer, index): &(usize, usize)| {
                    let tokens: &[String] = &self.pointers[pointer];
                    tokens[index] == keyword && location.ends_with(&tokens[..index])
                })
            });
            if entered {
                break;
            }
            keys.push(key);
        }
        if !self.opaque.is_empty() {
            for end in 1..=location.len() {
                if let Some(&above) = self.opaque.get(&location[..end]) {
                    entered |= self.keywords[above].entered;
                    self.keywords[above].below.push(index);
                }
            }
        }
        if !entered {
            for key in keys {
                self.waiting.entry(key).or_default().push(index);
            }
        }
        self.keywords.push(Keyword {
            location,
            name: keyword,
            entered: false,
            number,
            below: Vec::new(),
        });
        if entered {
            self.enter(index);
        }
    }

    /// Adds the data keyword `keyword` (one whose value the registry reads as data, such as
    /// `examples` or `enum`) of the schema at `location`, numbered by the order of these calls
    /// apart from the unknown keywords. Unlike an unknown keyword's, its value is no schema as a
    /// whole: only what a ref leads to inside it is one ([`data_schema_depth`]). Each value named
    /// by a ref matched as [`RefPointers::add_keyword`] matches (its pointer names `keyword` right
    /// after tokens that end `location`) is queued for [`RefPointers::next_data_target`].
    pub(super) fn add_data_keyword(&mut self, location: Vec<String>, keyword: String) {
        let id: usize = self.data.len();
        let name: u64 = self.token_hash(&keyword);
        let mut suffix: u64 = 0;
        let mut power: u64 = 1;
        for start in (0..=location.len()).rev() {
            if start < location.len() {
                suffix = suffix.wrapping_add(self.token_hash(&location[start]).wrapping_mul(power));
                power = power.wrapping_mul(BASE);
            }
            let key: u64 = self.key(suffix, name);
            for &(pointer, index) in self.prefixes.get(&key).into_iter().flatten() {
                let tokens: &[String] = &self.pointers[pointer];
                if tokens[index] == keyword && location.ends_with(&tokens[..index]) {
                    self.data_targets
                        .push_back((id, tokens[index + 1..].to_vec()));
                }
            }
            self.data_waiting.entry(key).or_default().push(id);
        }
        self.data.push((location, keyword));
    }

    /// The next value a ref makes a schema inside a data keyword: the keyword's number and the
    /// JSON Pointer tokens of the value within the keyword's value. `depth` tells, of the keyword
    /// with a number, how many of the tokens of the value a ref names lead to that schema
    /// ([`data_schema_depth`]). Each is handed out once.
    pub(super) fn next_data_target(
        &mut self,
        depth: impl Fn(usize, &[String]) -> usize,
    ) -> Option<(usize, Vec<String>)> {
        while let Some((id, mut tokens)) = self.data_targets.pop_front() {
            tokens.truncate(depth(id, &tokens));
            let target: (usize, Vec<String>) = (id, tokens);
            if self.data_seen.insert(target.clone()) {
                return Some(target);
            }
        }
        None
    }

    /// The next keyword entered (by its number), each once.
    pub(super) fn next_entered(&mut self) -> Option<usize> {
        self.entered.pop_front()
    }

    /// Whether the keyword numbered `id` is entered.
    pub(super) fn is_entered(&self, id: usize) -> bool {
        self.numbered
            .get(id)
            .is_some_and(|&index: &usize| self.keywords[index].entered)
    }

    /// Whether some ref's pointer ends at `location` (JSON Pointer tokens in the document): a
    /// value it names inside an entered keyword is a schema whatever it holds.
    pub(super) fn names(&self, location: &[String]) -> bool {
        let mut suffix: u64 = 0;
        let mut power: u64 = 1;
        for start in (0..location.len()).rev() {
            suffix = suffix.wrapping_add(self.token_hash(&location[start]).wrapping_mul(power));
            power = power.wrapping_mul(BASE);
            let tail: &[String] = &location[start..];
            if self
                .wholes
                .get(&suffix)
                .is_some_and(|pointers: &Vec<usize>| {
                    pointers
                        .iter()
                        .any(|&pointer: &usize| self.pointers[pointer] == tail)
                })
            {
                return true;
            }
        }
        false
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

/// How many of `tokens`, the JSON Pointer tokens a ref names in `value`, the value of the data
/// keyword `keyword`, lead to what the ref makes a schema. The registry reads as one the outermost
/// object on the way whose id takes effect (`has_id`), as the refs below it resolve against that
/// id, else the value the ref names. Below a keyword that holds instances ([`INSTANCE_KEYWORDS`])
/// it is always the latter.
pub(super) fn data_schema_depth(
    keyword: &str,
    value: &Value,
    tokens: &[String],
    has_id: impl Fn(&Map<String, Value>) -> bool,
) -> usize {
    let mut value: Option<&Value> = Some(value);
    let mut keyword: &str = keyword;
    for (depth, token) in tokens.iter().enumerate() {
        if INSTANCE_KEYWORDS.contains(&keyword) {
            break;
        }
        if value.and_then(Value::as_object).is_some_and(&has_id) {
            return depth;
        }
        value = value.and_then(|value: &Value| value_at(value, token));
        keyword = token;
    }
    tokens.len()
}

/// The value at the JSON Pointer tokens `tokens` in `value`, if any.
pub(super) fn value_in<'v>(value: &'v Value, tokens: &[String]) -> Option<&'v Value> {
    tokens
        .iter()
        .try_fold(value, |value: &Value, token: &String| {
            value_at(value, token)
        })
}

/// The value at the JSON Pointer token `token` in `value`, if any.
fn value_at<'v>(value: &'v Value, token: &str) -> Option<&'v Value> {
    match value {
        Value::Object(map) => map.get(token),
        Value::Array(items) => items.get(token.parse::<usize>().ok()?),
        _ => None,
    }
}

/// [`value_at`], to change it.
pub(super) fn value_at_mut<'v>(value: &'v mut Value, token: &str) -> Option<&'v mut Value> {
    match value {
        Value::Object(map) => map.get_mut(token),
        Value::Array(items) => items.get_mut(token.parse::<usize>().ok()?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{RefPointers, data_schema_depth};
    use serde_json::{Map, Value};

    fn tokens(pointer: &[&str]) -> Vec<String> {
        pointer
            .iter()
            .map(|token: &&str| (*token).to_string())
            .collect()
    }

    /// Every keyword entered, in the order they were.
    fn drain(refs: &mut RefPointers) -> Vec<usize> {
        std::iter::from_fn(|| refs.next_entered()).collect()
    }

    #[test]
    fn a_keyword_is_entered_whether_its_ref_comes_before_or_after_it() {
        let expected: [Vec<usize>; 2] = [vec![0], vec![0]];
        let mut before: RefPointers = RefPointers::new();
        before.add("#/properties/p/x-k/S");
        before.add_keyword(tokens(&["properties", "p"]), "x-k".to_string());
        let mut after: RefPointers = RefPointers::new();
        after.add_keyword(tokens(&["properties", "p"]), "x-k".to_string());
        after.add("#/properties/p/x-k/S");
        let actual: [Vec<usize>; 2] = [drain(&mut before), drain(&mut after)];
        assert_eq!(expected, actual);
    }

    /// The tokens before the keyword must end its location: `q` is not `p`, and a location
    /// with more tokens before them still ends with them.
    #[test]
    fn a_keyword_is_entered_only_where_the_tokens_before_it_end_its_location() {
        let expected: (Vec<usize>, [bool; 3]) = (vec![1, 2], [false, true, true]);
        let mut refs: RefPointers = RefPointers::new();
        refs.add("#/properties/p/x-k/S");
        refs.add_keyword(tokens(&["properties", "q"]), "x-k".to_string());
        refs.add_keyword(tokens(&["properties", "p"]), "x-k".to_string());
        refs.add_keyword(
            tokens(&["$defs", "D", "properties", "p"]),
            "x-k".to_string(),
        );
        let actual: (Vec<usize>, [bool; 3]) = (
            drain(&mut refs),
            [0, 1, 2].map(|id: usize| refs.is_entered(id)),
        );
        assert_eq!(expected, actual);
    }

    /// A root-relative pointer may start in any resource, so its first token enters a keyword
    /// of that name anywhere; a keyword of another name is not entered.
    #[test]
    fn a_pointers_first_token_enters_a_keyword_of_that_name_anywhere() {
        let expected: Vec<usize> = vec![0, 1];
        let mut refs: RefPointers = RefPointers::new();
        refs.add_keyword(Vec::new(), "x-k".to_string());
        refs.add_keyword(tokens(&["properties", "p"]), "x-k".to_string());
        refs.add_keyword(Vec::new(), "x-other".to_string());
        refs.add("https://example.com/r#/x-k/S");
        let actual: Vec<usize> = drain(&mut refs);
        assert_eq!(expected, actual);
    }

    /// A ref through an opaque keyword enters every keyword below it, whether the ref comes before
    /// or after them, and no other; one that names a keyword below it enters only that one.
    #[test]
    fn a_ref_through_an_opaque_keyword_enters_the_keywords_below_it() {
        let expected: [Vec<usize>; 3] = [vec![0, 1], vec![0, 1], Vec::new()];
        let entered = |before: Option<&str>, after: &str| -> Vec<usize> {
            let mut refs: RefPointers = RefPointers::new();
            if let Some(reference) = before {
                refs.add(reference);
            }
            refs.add_opaque(tokens(&["properties", "p"]), "additionalItems".to_string());
            let below: &[&str] = &["properties", "p", "additionalItems"];
            refs.add_opaque(tokens(below), "additionalItems".to_string());
            refs.add_keyword(tokens(below), "x-k".to_string());
            refs.add_keyword(
                tokens(&[below, &["additionalItems"]].concat()),
                "x-k".to_string(),
            );
            refs.add_keyword(tokens(&["properties", "p"]), "x-other".to_string());
            refs.add(after);
            drain(&mut refs)
        };
        let through: &str = "#/properties/p/additionalItems/properties/q";
        let actual: [Vec<usize>; 3] = [
            entered(None, through),
            entered(Some(through), "#/properties/q"),
            entered(None, "#/properties/p"),
        ];
        assert_eq!(expected, actual);
    }

    /// Every value named inside a data keyword, in the order they were.
    fn drain_targets(refs: &mut RefPointers) -> Vec<(usize, Vec<String>)> {
        std::iter::from_fn(|| refs.next_data_target(|_, tokens: &[String]| tokens.len())).collect()
    }

    /// Each value a ref names inside a data keyword is handed out once, with the tokens past
    /// the keyword, whether the ref comes before or after the keyword; refs that name the same
    /// value hand it out once, and the keyword keeps waiting for refs to other values.
    #[test]
    fn each_value_a_ref_names_in_a_data_keyword_is_handed_out_once() {
        let expected: Vec<(usize, Vec<String>)> = vec![
            (0, tokens(&["0"])),
            (0, tokens(&["1", "x"])),
            (1, Vec::new()),
        ];
        let mut refs: RefPointers = RefPointers::new();
        refs.add("#/properties/p/examples/0");
        refs.add_data_keyword(tokens(&["properties", "p"]), "examples".to_string());
        refs.add("#/properties/p/examples/0");
        refs.add("#/properties/p/examples/1/x");
        refs.add_data_keyword(tokens(&["properties", "p"]), "default".to_string());
        refs.add("#/properties/q/default");
        refs.add("#/properties/p/default");
        let actual: Vec<(usize, Vec<String>)> = drain_targets(&mut refs);
        assert_eq!(expected, actual);
    }

    /// A data keyword is never entered as a whole: [`RefPointers::next_data_target`] hands out
    /// the values refs name in it, the whole value too (its caller reads only an object).
    #[test]
    fn a_data_keyword_is_never_entered() {
        let expected: (Vec<usize>, Vec<(usize, Vec<String>)>) =
            (Vec::new(), vec![(0, tokens(&["0"])), (0, Vec::new())]);
        let mut refs: RefPointers = RefPointers::new();
        refs.add_data_keyword(Vec::new(), "examples".to_string());
        refs.add("#/examples/0");
        refs.add("#/examples");
        let actual: (Vec<usize>, Vec<(usize, Vec<String>)>) =
            (drain(&mut refs), drain_targets(&mut refs));
        assert_eq!(expected, actual);
    }

    /// A ref through an object with an id makes that object the schema, handed out once however many
    /// refs lead through it; below a keyword that holds instances, only the value a ref names is one.
    #[test]
    fn a_ref_through_an_object_with_an_id_in_data_names_that_object() {
        let value: Value = serde_json::json!({
            "a": {"$id": "x", "b": {"$id": "y", "c": {}}},
            "default": {"$id": "z", "d": {}}
        });
        let mut refs: RefPointers = RefPointers::new();
        refs.add_data_keyword(Vec::new(), "type".to_string());
        refs.add_data_keyword(Vec::new(), "examples".to_string());
        for keyword in ["type", "examples"] {
            for rest in ["a/b/c", "a/b", "default/d", "default"] {
                refs.add(&format!("#/{keyword}/{rest}"));
            }
        }
        let expected: Vec<(usize, Vec<String>)> = vec![
            (0, tokens(&["a"])),
            (0, tokens(&["default", "d"])),
            (0, tokens(&["default"])),
            (1, tokens(&["a", "b", "c"])),
            (1, tokens(&["a", "b"])),
            (1, tokens(&["default", "d"])),
            (1, tokens(&["default"])),
        ];
        let actual: Vec<(usize, Vec<String>)> = std::iter::from_fn(|| {
            refs.next_data_target(|id: usize, tokens: &[String]| {
                data_schema_depth(
                    ["type", "examples"][id],
                    &value,
                    tokens,
                    |object: &Map<String, Value>| object.contains_key("$id"),
                )
            })
        })
        .collect();
        assert_eq!(expected, actual);
    }

    /// Each keyword is handed out once, however many refs enter it.
    #[test]
    fn a_keyword_many_refs_enter_is_entered_once() {
        let expected: Vec<usize> = vec![0];
        let mut refs: RefPointers = RefPointers::new();
        refs.add("#/x-k/A");
        refs.add_keyword(Vec::new(), "x-k".to_string());
        refs.add("#/x-k/B");
        refs.add("#/x-k");
        let actual: Vec<usize> = drain(&mut refs);
        assert_eq!(expected, actual);
    }

    /// A fragment that is no JSON Pointer (an anchor, or none) enters nothing.
    #[test]
    fn a_ref_without_a_pointer_fragment_enters_nothing() {
        let expected: Vec<usize> = Vec::new();
        let mut refs: RefPointers = RefPointers::new();
        refs.add_keyword(Vec::new(), "x-k".to_string());
        refs.add("#x-k");
        refs.add("https://example.com/x-k");
        refs.add("#");
        let actual: Vec<usize> = drain(&mut refs);
        assert_eq!(expected, actual);
    }

    #[test]
    fn names_matches_a_location_a_whole_pointer_ends() {
        let expected: [bool; 4] = [true, true, false, false];
        let mut refs: RefPointers = RefPointers::new();
        refs.add("#/x-k/F");
        let actual: [bool; 4] = [
            refs.names(&tokens(&["x-k", "F"])),
            refs.names(&tokens(&["properties", "p", "x-k", "F"])),
            refs.names(&tokens(&["x-k"])),
            refs.names(&tokens(&["x-k", "F", "G"])),
        ];
        assert_eq!(expected, actual);
    }
}
