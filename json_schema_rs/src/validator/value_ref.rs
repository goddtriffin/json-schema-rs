//! A deserializer over a borrowed [`Value`] that tells a generated union which value it is
//! reading, so the union can look up the branch the validation that just accepted the instance
//! chose for it (see [`generated`](super::generated), *Union choices*), and notice when it reads
//! the same value again inside itself (*In-place loops* there).
//!
//! `serde_json`'s own `&Value` deserializer hands children out as plain `&Value`s, and a moved
//! (`from_value`) instance has no stable addresses at all. [`ValueRef`] wraps every value it
//! hands out, and answers a union's `deserialize_newtype_struct(`[`UNION_TOKEN`]`)` by noting the
//! value's address and visiting a sequence that repeats the value, so the union can read it as
//! another variant when the first cannot hold it. Any other deserializer visits the union's
//! newtype as usual, so the union takes its buffered path.
//!
//! A type that cannot hold the JSON type of the value it is given (a struct given an array) is a
//! *misfit*: [`ValueRef`] notes the value's address, which tells the union reading that value that
//! its variant failed there and not somewhere below, without reading anything twice to find out.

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

    /// The address of the value whose type could not hold its JSON type, until a union takes it
    /// (see the module docs).
    static MISFIT: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Notes that the type reading the value at `address` cannot hold its JSON type.
pub(crate) fn note_misfit(address: usize) {
    MISFIT.with(|cell: &Cell<Option<usize>>| cell.set(Some(address)));
}

/// Whether the last misfit is the value at `address`; no misfit is left noted.
pub(crate) fn take_misfit(address: usize) -> bool {
    MISFIT.with(|cell: &Cell<Option<usize>>| cell.replace(None)) == Some(address)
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

/// The value the union being deserialized reads, of any JSON type, when [`ValueRef`] gave it;
/// taken, so a later union never sees it. A union on an in-place loop needs scalars' addresses
/// too (see [`generated`](super::generated), *In-place loops*).
pub(crate) fn take_union_value() -> Option<UnionValue> {
    UNION_VALUE.with(|cell: &Cell<Option<UnionValue>>| cell.replace(None))
}

/// A deserializer over a borrowed [`Value`] that keeps every value's address (see the module
/// docs).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ValueRef<'de>(pub(crate) &'de Value);

impl ValueRef<'_> {
    /// The value's address.
    fn address(self) -> usize {
        std::ptr::from_ref(self.0).addr()
    }
}

impl<'de> Deserializer<'de> for ValueRef<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Array(items) => {
                let mut access: SeqRef<'de> = SeqRef(items.iter());
                let read: Result<V::Value, Error> = visitor.visit_seq(&mut access);
                if read.is_err() && access.0.len() == items.len() {
                    note_misfit(self.address());
                }
                read
            }
            Value::Object(map) => {
                let mut access: MapRef<'de> = MapRef {
                    entries: map.iter(),
                    value: None,
                };
                let read: Result<V::Value, Error> = visitor.visit_map(&mut access);
                if read.is_err() && access.entries.len() == map.len() {
                    note_misfit(self.address());
                }
                read
            }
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
                address: self.address(),
                container: matches!(self.0, Value::Object(_) | Value::Array(_)),
            };
            UNION_VALUE.with(|cell: &Cell<Option<UnionValue>>| cell.set(Some(value)));
            return visitor.visit_seq(Repeated(self));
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

/// The value a union reads, over and over (see the module docs).
struct Repeated<'de>(ValueRef<'de>);

impl<'de> SeqAccess<'de> for Repeated<'de> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        seed.deserialize(self.0).map(Some)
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
