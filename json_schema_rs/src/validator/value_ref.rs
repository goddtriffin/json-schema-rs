//! A deserializer over a borrowed [`Value`] that tells a generated union which value it is
//! reading, so the union can look up the branch the validation that just accepted the instance
//! chose for it (see [`generated`](super::generated), *Union choices*), and notice when it reads
//! the same value again inside itself (*In-place loops* there).
//!
//! `serde_json`'s own `&Value` deserializer hands children out as plain `&Value`s, and a moved
//! (`from_value`) instance has no stable addresses at all. [`ValueRef`] wraps every value it
//! hands out, and answers a union's `deserialize_newtype_struct(`[`UNION_TOKEN`]`)` by noting the
//! value's address before visiting it. Any other deserializer visits the union's newtype as
//! usual, so the union takes its buffered path.

use serde::de::value::BorrowedStrDeserializer;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserializer, forward_to_deserialize_any};
use serde_json::{Error, Value};
use std::cell::Cell;

/// The newtype-struct name a generated union deserializes through.
pub(crate) const UNION_TOKEN: &str = "$json_schema_rs::private::Union";

thread_local! {
    /// The value [`ValueRef`] is handing to a union, until the union takes it.
    static UNION_VALUE: Cell<Option<UnionValue>> = const { Cell::new(None) };
}

/// The value a union reads, as [`ValueRef`] gave it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnionValue {
    /// Its address.
    pub(crate) address: usize,
    /// Whether it is an object or an array: only those have recorded choices, since a union of
    /// scalars is decided by the value's JSON type, and its variant order (integers before
    /// numbers) is not its branch order.
    pub(crate) container: bool,
}

/// The address of the value the union being deserialized reads, when [`ValueRef`] gave it and
/// it is an object or an array; taken, so a later union never sees it.
pub(crate) fn take_union_value() -> Option<usize> {
    take_any_union_value()
        .filter(|value: &UnionValue| value.container)
        .map(|value: UnionValue| value.address)
}

/// The value the union being deserialized reads, of any JSON type, when [`ValueRef`] gave it;
/// taken, so a later union never sees it. A union on an in-place loop needs scalars' addresses
/// too (see [`generated`](super::generated), *In-place loops*).
pub(crate) fn take_any_union_value() -> Option<UnionValue> {
    UNION_VALUE.with(|cell: &Cell<Option<UnionValue>>| cell.replace(None))
}

/// A deserializer over a borrowed [`Value`] that keeps every value's address (see the module
/// docs).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ValueRef<'de>(pub(crate) &'de Value);

impl<'de> Deserializer<'de> for ValueRef<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Array(items) => visitor.visit_seq(SeqRef(items.iter())),
            Value::Object(map) => visitor.visit_map(MapRef {
                entries: map.iter(),
                value: None,
            }),
            other => other.deserialize_any(visitor),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        if name == UNION_TOKEN {
            let value: UnionValue = UnionValue {
                address: std::ptr::from_ref(self.0).addr(),
                container: matches!(self.0, Value::Object(_) | Value::Array(_)),
            };
            UNION_VALUE.with(|cell: &Cell<Option<UnionValue>>| cell.set(Some(value)));
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.0.deserialize_enum(name, variants, visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit
        unit_struct seq tuple tuple_struct map struct identifier
    }
}

struct SeqRef<'de>(std::slice::Iter<'de, Value>);

impl<'de> SeqAccess<'de> for SeqRef<'de> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        self.0
            .next()
            .map(|item: &'de Value| seed.deserialize(ValueRef(item)))
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct MapRef<'de> {
    entries: serde_json::map::Iter<'de>,
    value: Option<&'de Value>,
}

impl<'de> MapAccess<'de> for MapRef<'de> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        match self.entries.next() {
            Some((key, value)) => {
                self.value = Some(value);
                seed.deserialize(BorrowedStrDeserializer::new(key))
                    .map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        match self.value.take() {
            Some(value) => seed.deserialize(ValueRef(value)),
            None => Err(de::Error::custom("value is missing")),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}
