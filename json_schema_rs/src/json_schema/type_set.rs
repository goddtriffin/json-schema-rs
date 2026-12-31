//! The `type` keyword: the seven JSON Schema primitive types and a set of them.

use super::depth::Level;
use super::dialect::IntegerSemantics;
use crate::number;
use crate::validator::{Instance, InstanceRef};
use serde::de::{self, SeqAccess, Visitor};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

/// One of the seven JSON Schema primitive types (the `simpleTypes` of every draft's metaschema).
/// Variants are in name order, which is the order a [`TypeSet`] lists them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JsonType {
    /// `"array"`.
    Array,
    /// `"boolean"`.
    Boolean,
    /// `"integer"`: a number that is an integer under the dialect's
    /// [`IntegerSemantics`].
    Integer,
    /// `"null"`.
    Null,
    /// `"number"`: any number, integers included.
    Number,
    /// `"object"`.
    Object,
    /// `"string"`.
    String,
}

impl JsonType {
    /// Every type, in name order.
    pub const ALL: [JsonType; 7] = [
        JsonType::Array,
        JsonType::Boolean,
        JsonType::Integer,
        JsonType::Null,
        JsonType::Number,
        JsonType::Object,
        JsonType::String,
    ];

    /// The type's name as the `type` keyword spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            JsonType::Array => "array",
            JsonType::Boolean => "boolean",
            JsonType::Integer => "integer",
            JsonType::Null => "null",
            JsonType::Number => "number",
            JsonType::Object => "object",
            JsonType::String => "string",
        }
    }

    /// This type's bit in a [`TypeSet`].
    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

impl fmt::Display for JsonType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name that is not one of the seven JSON Schema primitive types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownJsonType(pub String);

impl fmt::Display for UnknownJsonType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown type \"{}\", expected one of \"array\", \"boolean\", \"integer\", \"null\", \
             \"number\", \"object\", \"string\"",
            self.0
        )
    }
}

impl std::error::Error for UnknownJsonType {}

impl FromStr for JsonType {
    type Err = UnknownJsonType;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        JsonType::ALL
            .into_iter()
            .find(|t| t.as_str() == s)
            .ok_or_else(|| UnknownJsonType(s.to_string()))
    }
}

/// The value of the `type` keyword: a set of [`JsonType`]s, held as a bitset.
///
/// An instance matches when its type is in the set; a number with an integer value also matches
/// [`JsonType::Integer`] (see [`TypeSet::matches`]). The keyword's string form is a set of one;
/// its array form keeps every entry (duplicates collapse). The empty set (`"type": []`, which the
/// metaschemas disallow but whose meaning is clear) matches nothing.
///
/// Serializes as a string when it holds one type and as an array in name order otherwise, so a
/// round trip normalises the written order.
#[derive(Clone, Copy, Default)]
pub struct TypeSet {
    names: u8,
    /// The names the array it was read from holds more than once, which draft 3 refuses. Not part
    /// of the set: two sets of the same types are equal.
    repeated: u8,
}

impl fmt::Debug for TypeSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TypeSet").field(&self.names).finish()
    }
}

impl PartialEq for TypeSet {
    fn eq(&self, other: &Self) -> bool {
        self.names == other.names
    }
}

impl Eq for TypeSet {}

impl PartialOrd for TypeSet {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TypeSet {
    fn cmp(&self, other: &Self) -> Ordering {
        self.names.cmp(&other.names)
    }
}

impl Hash for TypeSet {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.names.hash(state);
    }
}

impl TypeSet {
    /// The set with no types.
    #[must_use]
    pub const fn empty() -> Self {
        TypeSet::of_names(0)
    }

    const fn of_names(names: u8) -> Self {
        TypeSet { names, repeated: 0 }
    }

    /// Adds `ty`, the next name of the array the set is read from.
    pub(super) fn insert_read(&mut self, ty: JsonType) {
        self.repeated |= self.names & ty.bit();
        self.insert(ty);
    }

    /// Whether the array the set was read from holds a name more than once.
    pub(crate) const fn repeats_a_name(self) -> bool {
        self.repeated != 0
    }

    /// The array the set was read from as far as it is known, its names in name order, if it holds
    /// a name more than once.
    pub(super) fn repeated_names(self) -> Option<Vec<&'static str>> {
        self.repeats_a_name().then(|| {
            self.iter()
                .chain(TypeSet::of_names(self.repeated).iter())
                .map(JsonType::as_str)
                .collect()
        })
    }

    /// Whether `ty` is in the set.
    #[must_use]
    pub const fn contains(self, ty: JsonType) -> bool {
        self.names & ty.bit() != 0
    }

    /// Adds `ty` to the set.
    pub const fn insert(&mut self, ty: JsonType) {
        self.names |= ty.bit();
    }

    /// The set with `ty` added.
    #[must_use]
    pub const fn with(mut self, ty: JsonType) -> Self {
        self.insert(ty);
        self
    }

    /// The set with `ty` removed.
    #[must_use]
    pub const fn without(self, ty: JsonType) -> Self {
        TypeSet::of_names(self.names & !ty.bit())
    }

    /// Whether the set has no types.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.names == 0
    }

    /// The number of types in the set.
    #[must_use]
    pub const fn len(self) -> usize {
        self.names.count_ones() as usize
    }

    /// The set's only type, when it holds exactly one.
    #[must_use]
    pub fn single(self) -> Option<JsonType> {
        let mut types = self.iter();
        match (types.next(), types.next()) {
            (Some(ty), None) => Some(ty),
            _ => None,
        }
    }

    /// The set's types in name order.
    pub fn iter(self) -> impl Iterator<Item = JsonType> {
        JsonType::ALL.into_iter().filter(move |t| self.contains(*t))
    }

    /// Whether `instance` matches the set: its JSON type is in the set, or it is a number that
    /// is an integer under `integer_semantics` and the set holds [`JsonType::Integer`].
    #[must_use]
    pub fn matches<I: Instance>(self, instance: &I, integer_semantics: IntegerSemantics) -> bool {
        // One bit test decides every instance but a number the set accepts only as an integer. The
        // type is read on its own, a table lookup, and the number viewed only when it decides.
        let ty: JsonType = match instance.view() {
            InstanceRef::Null => JsonType::Null,
            InstanceRef::Bool(_) => JsonType::Boolean,
            InstanceRef::Number(_) => JsonType::Number,
            InstanceRef::String(_) => JsonType::String,
            InstanceRef::Array(_) => JsonType::Array,
            InstanceRef::Object(_) => JsonType::Object,
        };
        self.contains(ty)
            || (self.contains(JsonType::Integer) && is_integer(instance, integer_semantics))
    }

    /// [`TypeSet::matches`] with the integer check compiled in place: for a loop over many
    /// instances, where a call per integer costs more than the code it saves.
    #[inline]
    pub(crate) fn matches_in_loop<I: Instance>(
        self,
        instance: &I,
        integer_semantics: IntegerSemantics,
    ) -> bool {
        // One bit test decides every instance but a number the set accepts only as an integer.
        let view: InstanceRef<'_, I> = instance.view();
        let ty: JsonType = match &view {
            InstanceRef::Null => JsonType::Null,
            InstanceRef::Bool(_) => JsonType::Boolean,
            InstanceRef::Number(_) => JsonType::Number,
            InstanceRef::String(_) => JsonType::String,
            InstanceRef::Array(_) => JsonType::Array,
            InstanceRef::Object(_) => JsonType::Object,
        };
        self.contains(ty)
            || match view {
                InstanceRef::Number(n) => {
                    self.contains(JsonType::Integer) && number::is_integer(&n, integer_semantics)
                }
                _ => false,
            }
    }
}

/// Whether `instance` is an integer under `semantics`. Out of line, so the evaluator's member
/// walks, which decide a `type` in place, keep only the bit test.
#[inline(never)]
fn is_integer<I: Instance>(instance: &I, semantics: IntegerSemantics) -> bool {
    match instance.view() {
        InstanceRef::Number(n) => number::is_integer(&n, semantics),
        _ => false,
    }
}

impl From<JsonType> for TypeSet {
    fn from(ty: JsonType) -> Self {
        TypeSet::of_names(ty.bit())
    }
}

impl FromIterator<JsonType> for TypeSet {
    fn from_iter<I: IntoIterator<Item = JsonType>>(iter: I) -> Self {
        let mut set: TypeSet = TypeSet::empty();
        for ty in iter {
            set.insert(ty);
        }
        set
    }
}

impl fmt::Display for TypeSet {
    /// One type as its name (`string`); several as a bracketed list (`[integer, string]`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ty) = self.single() {
            return f.write_str(ty.as_str());
        }
        f.write_str("[")?;
        for (index, ty) in self.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            f.write_str(ty.as_str())?;
        }
        f.write_str("]")
    }
}

impl Serialize for TypeSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(ty) = self.single() {
            return serializer.serialize_str(ty.as_str());
        }
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for ty in self.iter() {
            seq.serialize_element(ty.as_str())?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for TypeSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TypeSetVisitor)
    }
}

/// Reads `type` as a type name or an array of type names.
struct TypeSetVisitor;

impl<'de> Visitor<'de> for TypeSetVisitor {
    type Value = TypeSet;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a type name or an array of type names")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<TypeSet, E> {
        v.parse::<JsonType>().map(TypeSet::from).map_err(E::custom)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<TypeSet, A::Error> {
        let _level: Level = Level::enter()?;
        let mut set: TypeSet = TypeSet::empty();
        while let Some(name) = seq.next_element::<TypeName>()? {
            set.insert_read(name.0);
        }
        Ok(set)
    }
}

/// One entry of a `type` array.
struct TypeName(JsonType);

impl<'de> Deserialize<'de> for TypeName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TypeNameVisitor;
        impl Visitor<'_> for TypeNameVisitor {
            type Value = TypeName;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a type name")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<TypeName, E> {
                v.parse::<JsonType>().map(TypeName).map_err(E::custom)
            }
        }
        deserializer.deserialize_str(TypeNameVisitor)
    }
}

impl crate::diagnostics::HasDiagnostic for UnknownJsonType {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        crate::diagnostics::UNKNOWN_JSON_TYPE
    }
}

#[cfg(test)]
mod tests {
    use super::{JsonType, TypeSet, UnknownJsonType};
    use crate::json_schema::IntegerSemantics;
    use serde_json::json;

    fn set(types: &[JsonType]) -> TypeSet {
        types.iter().copied().collect()
    }

    #[test]
    fn deserialize_single_name() {
        let expected: TypeSet = set(&[JsonType::String]);
        let actual: TypeSet = serde_json::from_value(json!("string")).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_array_keeps_every_entry() {
        let expected: TypeSet = set(&[JsonType::Integer, JsonType::String]);
        let actual: TypeSet = serde_json::from_value(json!(["integer", "string"])).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_array_collapses_duplicates() {
        let expected: TypeSet = set(&[JsonType::Null]);
        let actual: TypeSet = serde_json::from_value(json!(["null", "null"])).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_empty_array_is_empty_set() {
        let expected: TypeSet = TypeSet::empty();
        let actual: TypeSet = serde_json::from_value(json!([])).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_unknown_name_errors() {
        let expected: String = "unknown type \"strng\", expected one of \"array\", \"boolean\", \
                                \"integer\", \"null\", \"number\", \"object\", \"string\""
            .to_string();
        let actual: String = serde_json::from_value::<TypeSet>(json!("strng"))
            .unwrap_err()
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_unknown_name_in_array_errors() {
        let expected: String = "unknown type \"any\", expected one of \"array\", \"boolean\", \
                                \"integer\", \"null\", \"number\", \"object\", \"string\""
            .to_string();
        let actual: String = serde_json::from_value::<TypeSet>(json!(["string", "any"]))
            .unwrap_err()
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_non_string_entry_errors() {
        let expected: String = "invalid type: map, expected a type name".to_string();
        let actual: String = serde_json::from_value::<TypeSet>(json!([{}]))
            .unwrap_err()
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn deserialize_number_errors() {
        let expected: String =
            "invalid type: integer `1`, expected a type name or an array of type names".to_string();
        let actual: String = serde_json::from_value::<TypeSet>(json!(1))
            .unwrap_err()
            .to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn serialize_single_as_string() {
        let expected: serde_json::Value = json!("null");
        let actual: serde_json::Value = serde_json::to_value(set(&[JsonType::Null])).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn serialize_several_as_array_in_name_order() {
        let expected: serde_json::Value = json!(["integer", "string"]);
        let actual: serde_json::Value =
            serde_json::to_value(set(&[JsonType::String, JsonType::Integer])).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn serialize_empty_as_empty_array() {
        let expected: serde_json::Value = json!([]);
        let actual: serde_json::Value = serde_json::to_value(TypeSet::empty()).unwrap();
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_type_from_str_round_trips_every_name() {
        let expected: Vec<JsonType> = JsonType::ALL.to_vec();
        let actual: Vec<JsonType> = JsonType::ALL
            .iter()
            .map(|t| t.as_str().parse::<JsonType>().unwrap())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_type_from_str_unknown_errors() {
        let expected: Result<JsonType, UnknownJsonType> =
            Err(UnknownJsonType("String".to_string()));
        let actual: Result<JsonType, UnknownJsonType> = "String".parse::<JsonType>();
        assert_eq!(expected, actual);
    }

    #[test]
    fn single_of_one_type() {
        let expected: Option<JsonType> = Some(JsonType::Object);
        let actual: Option<JsonType> = set(&[JsonType::Object]).single();
        assert_eq!(expected, actual);
    }

    #[test]
    fn single_of_two_types_is_none() {
        let expected: Option<JsonType> = None;
        let actual: Option<JsonType> = set(&[JsonType::Object, JsonType::Null]).single();
        assert_eq!(expected, actual);
    }

    #[test]
    fn single_of_empty_is_none() {
        let expected: Option<JsonType> = None;
        let actual: Option<JsonType> = TypeSet::empty().single();
        assert_eq!(expected, actual);
    }

    #[test]
    fn without_removes_type() {
        let expected: TypeSet = set(&[JsonType::String]);
        let actual: TypeSet = set(&[JsonType::String, JsonType::Null]).without(JsonType::Null);
        assert_eq!(expected, actual);
    }

    #[test]
    fn display_single() {
        let expected: String = "string".to_string();
        let actual: String = set(&[JsonType::String]).to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn display_several() {
        let expected: String = "[null, object]".to_string();
        let actual: String = set(&[JsonType::Object, JsonType::Null]).to_string();
        assert_eq!(expected, actual);
    }

    /// Which of a fixed list of instances match `types`, as their indexes.
    fn matching(types: TypeSet, semantics: IntegerSemantics) -> Vec<usize> {
        let instances: [serde_json::Value; 8] = [
            json!(null),
            json!(true),
            json!(1),
            json!(1.0),
            json!(1.5),
            json!("x"),
            json!([]),
            json!({}),
        ];
        instances
            .iter()
            .enumerate()
            .filter(|(_, v)| types.matches(*v, semantics))
            .map(|(i, _)| i)
            .collect()
    }

    #[test]
    fn matches_null_only_null() {
        let expected: Vec<usize> = vec![0];
        let actual: Vec<usize> = matching(set(&[JsonType::Null]), IntegerSemantics::Numeric);
        assert_eq!(expected, actual);
    }

    #[test]
    fn matches_number_every_number() {
        let expected: Vec<usize> = vec![2, 3, 4];
        let actual: Vec<usize> = matching(set(&[JsonType::Number]), IntegerSemantics::Numeric);
        assert_eq!(expected, actual);
    }

    #[test]
    fn matches_integer_numeric_accepts_zero_fraction() {
        let expected: Vec<usize> = vec![2, 3];
        let actual: Vec<usize> = matching(set(&[JsonType::Integer]), IntegerSemantics::Numeric);
        assert_eq!(expected, actual);
    }

    #[test]
    fn matches_integer_lexical_rejects_zero_fraction() {
        let expected: Vec<usize> = vec![2];
        let actual: Vec<usize> = matching(set(&[JsonType::Integer]), IntegerSemantics::Lexical);
        assert_eq!(expected, actual);
    }

    #[test]
    fn matches_any_member_of_several() {
        let expected: Vec<usize> = vec![1, 5, 6, 7];
        let actual: Vec<usize> = matching(
            set(&[
                JsonType::Boolean,
                JsonType::String,
                JsonType::Array,
                JsonType::Object,
            ]),
            IntegerSemantics::Numeric,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn matches_empty_set_nothing() {
        let expected: Vec<usize> = vec![];
        let actual: Vec<usize> = matching(TypeSet::empty(), IntegerSemantics::Numeric);
        assert_eq!(expected, actual);
    }
}
