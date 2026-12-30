//! A deserializer over a borrowed [`Value`] that tells a generated union which value it is
//! reading, so the union can look up the branch the validation that just accepted the instance
//! chose for it (see [`generated`](super::generated), *Union choices*), and notice when it reads
//! the same value again inside itself (*In-place loops* there).
//!
//! `serde_json`'s own `&Value` deserializer hands children out as plain `&Value`s, and a moved
//! (`from_value`) instance has no stable addresses at all. [`ValueRef`] wraps every value it
//! hands out, and notes the value's address when a union asks for it with
//! `deserialize_newtype_struct(`[`UNION_TOKEN`]`)`. Any other deserializer visits the union's
//! newtype without a note, so the union takes its buffered path.
//!
//! A type that cannot hold the JSON type of the value it is given (a struct given an array) is a
//! *misfit*: [`ValueRef`] notes the value's address, which tells the union reading that value that
//! its variant failed there and not somewhere below, without reading anything twice to find out. The
//! union then gets a copy of the value ([`take_unheld`]) to read as another variant. A read that
//! succeeds notes and copies nothing.

use serde::de::value::BorrowedStrDeserializer;
use serde::de::{self, DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserializer, forward_to_deserialize_any};
use serde_json::{Error, Map, Value};
use std::cell::Cell;

/// The newtype-struct name a generated union deserializes through.
pub(crate) const UNION_TOKEN: &str = "$json_schema_rs::private::Union";

thread_local! {
    /// The value [`ValueRef`] is handing to a union, until the union takes it.
    static UNION_VALUE: Cell<Option<UnionValue>> = const { Cell::new(None) };

    /// The address of the value whose type could not hold its JSON type, until a union takes it
    /// (see the module docs).
    static MISFIT: Cell<Option<usize>> = const { Cell::new(None) };

    /// The value a union has just failed to read as a misfit, with its address, until the union
    /// takes it.
    static UNHELD: Cell<Option<(usize, Value)>> = const { Cell::new(None) };
}

/// Notes that the type reading the value at `address` cannot hold its JSON type.
pub(crate) fn note_misfit(address: usize) {
    MISFIT.with(|cell: &Cell<Option<usize>>| cell.set(Some(address)));
}

/// Whether the last misfit is the value at `address`; no misfit is left noted. Whoever goes on
/// after a failed read takes it, so none is left for a later value at the same address.
pub(crate) fn take_misfit(address: usize) -> bool {
    MISFIT.with(|cell: &Cell<Option<usize>>| cell.replace(None)) == Some(address)
}

/// Forgets the misfit of a failed read that something else is tried after.
pub(crate) fn forget_misfit() {
    MISFIT.with(|cell: &Cell<Option<usize>>| cell.set(None));
}

/// The address and a copy of the value the union that has just failed was given, when the type it
/// read cannot hold the value.
#[cold]
pub(crate) fn take_unheld() -> Option<(usize, Value)> {
    UNHELD.with(|cell: &Cell<Option<(usize, Value)>>| cell.replace(None))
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

impl UnionValue {
    /// `value`, given for the value at `address`.
    pub(crate) fn new(address: usize, value: &Value) -> Self {
        UnionValue {
            address,
            container: value.is_object() || value.is_array(),
        }
    }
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

// Each read has one place for its result, which the compiler can then build where the caller wants
// it: a struct is large, and is not copied on the way out.
impl<'de> ValueRef<'de> {
    /// Reads the value, the array `items`, noting a misfit.
    fn read_array<V: Visitor<'de>>(
        self,
        items: &'de [Value],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let mut access: SeqRef<'de> = SeqRef(items.iter());
        let mut read: Result<V::Value, Error> = visitor.visit_seq(&mut access);
        if read.is_err() {
            if access.0.len() == items.len() {
                note_misfit(self.address());
            }
        } else if access.0.len() != 0 {
            read = Err(Error::invalid_length(
                items.len(),
                &"fewer elements in array",
            ));
        }
        read
    }

    /// Reads the value, the object `map`, noting a misfit.
    fn read_object<V: Visitor<'de>>(
        self,
        map: &'de Map<String, Value>,
        visitor: V,
    ) -> Result<V::Value, Error> {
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

    /// Reads the value as a union, keeping it when the union's type cannot hold it.
    fn read_union<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let read: Result<V::Value, Error> = visitor.visit_newtype_struct(self);
        if read.is_err() {
            self.keep_unheld();
        }
        read
    }

    /// The value's address.
    fn address(self) -> usize {
        std::ptr::from_ref(self.0).addr()
    }

    /// Keeps the value for [`take_unheld`] when the read of it that has just failed did so at the
    /// value itself.
    #[cold]
    fn keep_unheld(self) {
        if take_misfit(self.address()) {
            let unheld: (usize, Value) = (self.address(), self.0.clone());
            UNHELD.with(|cell: &Cell<Option<(usize, Value)>>| cell.set(Some(unheld)));
        }
    }
}

impl<'de> Deserializer<'de> for ValueRef<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Array(items) => self.read_array(items, visitor),
            Value::Object(map) => self.read_object(map, visitor),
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
            let value: UnionValue = UnionValue::new(self.address(), self.0);
            UNION_VALUE.with(|cell: &Cell<Option<UnionValue>>| cell.set(Some(value)));
            return self.read_union(visitor);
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
