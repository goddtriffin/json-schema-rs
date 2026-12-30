//! The runtime of the `Deserialize` impls of generated types.
//!
//! Generated structs derive `json_schema_rs_macro::Deserialize` instead of serde's derive. Its
//! expansion is a map visitor that matches each key once, to a field index, through the
//! non-generic `__field_index` it emits (read by `__private::KeySeed`), and reads each known key
//! with one call to a shared generic reader (`__private::read_field`), so the code of a struct
//! grows linearly with its fields and an optimized build stays fast. A constrained newtype field
//! (or an `Option` of one) reads its raw value through the shared `__private::read_raw` and is
//! checked after (`__private::Newtype`); the derive picks that reader through
//! `__private::Reader`. A wide struct is built from
//! values taken out of their slots one by one (see `Slot`). The visitor reads a
//! `#[serde(flatten)]` map of additional properties key by key (`__private::read_additional`),
//! where serde's derive buffers the whole object through its private `Content`. Why: DESIGN.md,
//! *Struct `Deserialize`*.
//!
//! [`deserialize_untagged!`](crate::deserialize_untagged) is the `Deserialize` of a generated
//! `type`-array union: it buffers the value once as a [`serde_json::Value`] and tries each
//! variant from it, where serde's `#[serde(untagged)]` derive buffers through `Content`.
//!
//! [`deserialize_tagged!`](crate::deserialize_tagged) is the `Deserialize` of a union a
//! `discriminator` tags: it buffers a [`serde_json::Value`] too and reads the variant its tag
//! names.
//!
//! [`deserialize_validated!`](crate::deserialize_validated) is the `Deserialize` of an `anyOf` /
//! `oneOf` union whose type validates itself, through the type's validators.
//!
//! None of these paths buffers through `Content`, where no typed number deserializes with
//! `serde_json/arbitrary_precision` on (DESIGN.md, *Arbitrary precision*). The first two accept and reject
//! what serde's derive does, with its error messages, except that a struct reads only from a JSON
//! object (serde's derive also reads one from an array, positionally, which no object schema
//! allows).

/// The `Deserialize` of a generated untagged enum (one newtype variant per JSON shape), in
/// place of serde's derive with `#[serde(untagged)]`: the value is read once into a
/// [`serde_json::Value`], and the first variant (in declaration order) whose type deserializes
/// from it is the result. When none does, the error is serde's: `data did not match any variant
/// of untagged enum Name`.
///
/// `json_schema_rs::deserialize_untagged!(Name { Variant(Type), ... })`; a variant written
/// `Variant(Type = with(path))` reads through `path` instead of `Type`'s `Deserialize`:
///
/// ```
/// #[derive(Debug, PartialEq, serde::Serialize)]
/// #[serde(untagged)]
/// pub enum Id {
///     Integer(i64),
///     String(String),
/// }
///
/// json_schema_rs::deserialize_untagged!(Id { Integer(i64), String(String) });
///
/// assert_eq!(serde_json::from_str::<Id>("7").ok(), Some(Id::Integer(7)));
/// assert_eq!(serde_json::from_str::<Id>(r#""a""#).ok(), Some(Id::String("a".to_string())));
/// assert!(serde_json::from_str::<Id>("1.5").is_err());
/// ```
#[macro_export]
macro_rules! deserialize_untagged {
    ($name:ident {}) => {
        // A deprecated type or field is still read (as serde's derive does).
        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<__D: ::serde::Deserializer<'de>>(deserializer: __D) -> ::core::result::Result<Self, __D::Error> {
                <::serde_json::Value as ::serde::Deserialize>::deserialize(deserializer)?;
                ::core::result::Result::Err(::serde::de::Error::custom(concat!(
                    "data did not match any variant of untagged enum ",
                    stringify!($name)
                )))
            }
        }
    };
    ($name:ident { $( $variant:ident ( $ty:ty $( = with ( $with:path ) )? ) ),+ $(,)? }) => {
        // A deprecated type or field is still read (as serde's derive does).
        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<__D: ::serde::Deserializer<'de>>(deserializer: __D) -> ::core::result::Result<Self, __D::Error> {
                let value: ::serde_json::Value = <::serde_json::Value as ::serde::Deserialize>::deserialize(deserializer)?;
                $(
                    if let ::core::result::Result::Ok(variant) = $crate::deserialize_untagged!(@read &value, $ty $(, $with)?) {
                        return ::core::result::Result::Ok(Self::$variant(variant));
                    }
                )+
                ::core::result::Result::Err(::serde::de::Error::custom(concat!(
                    "data did not match any variant of untagged enum ",
                    stringify!($name)
                )))
            }
        }
    };
    (@read $value:expr, $ty:ty) => {
        <$ty as ::serde::Deserialize>::deserialize($value)
    };
    (@read $value:expr, $ty:ty, $with:path) => {{
        let read: ::core::result::Result<$ty, ::serde_json::Error> = $with($value);
        read
    }};
}

/// The `Deserialize` of a generated `anyOf` / `oneOf` union whose type validates itself: one arm
/// per variant, in the form [`deserialize_untagged!`](crate::deserialize_untagged) writes them,
/// expanded to [`deserialize_union!`](crate::deserialize_union) (whose arguments the others
/// are). `position => Variant(Type)` reads the branches at `position` as `Type`, and
/// `Variant(Type = with(path))` reads them through `path` instead of `Type`'s `Deserialize`:
///
/// ```ignore
/// json_schema_rs::deserialize_validated!(Shape, TYPE_VALIDATORS, OneOf, Some(4), [1, 3, 5], {
///     0 => Circle(Circle),
///     1 => Side(i64 = with(json_schema_rs::integer::deserialize)),
///     _ => Square(Square),
/// });
/// ```
#[macro_export]
macro_rules! deserialize_validated {
    (
        $name:ident, $validators:expr, $kind:ident, $union:expr, [$($index:expr),* $(,)?],
        $(nullable [$($nullable:expr),* $(,)?],)?
        { $( $position:pat => $variant:ident ( $ty:ty $( = with ( $with:path ) )? ) ),+ $(,)? }
        $(, $in_place_loop:ident)?
    ) => {
        $crate::deserialize_union!(
            $name, $validators, $kind, $union, [$($index),*], $(nullable [$($nullable),*],)?
            |value| {
                $($position => $crate::deserialize_validated!(@read value, $variant, $ty $(, $with)?)),+
            }
            $(, $in_place_loop)?
        );
    };
    (@read $value:expr, $variant:ident, $ty:ty) => {
        <$ty as ::serde::Deserialize>::deserialize($value).map(Self::$variant)
    };
    (@read $value:expr, $variant:ident, $ty:ty, $with:path) => {
        $with($value).map(|read: $ty| Self::$variant(read))
    };
}

/// The `Deserialize` of a generated union read by its `discriminator` (codegen's
/// `Discriminators::Tagged`): the value is read once into a [`serde_json::Value`], its tag
/// property picks the variant, and only that variant's type is read (with the tag, which the
/// variant's struct declares). A value that is not an object is serde's `invalid type: ...,
/// expected an object`. A tag no variant lists (an `unknown variant` error naming the tag
/// property), or a missing one, is an error, unless a variant is the default (OAS 3.2
/// `defaultMapping`), which reads it instead.
///
/// `json_schema_rs::deserialize_tagged!(Name, "tag", { "a" | "b" => Variant(Type), ... })`,
/// optionally followed by `, default = Variant(Type)`:
///
/// ```
/// #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// pub struct Cat {
///     #[serde(rename = "petType")]
///     pub pet_type: String,
///     pub name: Option<String>,
/// }
///
/// #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// pub struct Dog {
///     #[serde(rename = "petType")]
///     pub pet_type: String,
///     pub bark: Option<bool>,
/// }
///
/// #[derive(Debug, PartialEq, serde::Serialize)]
/// #[serde(untagged)]
/// pub enum Pet {
///     Cat(Cat),
///     Dog(Dog),
/// }
///
/// json_schema_rs::deserialize_tagged!(Pet, "petType", { "cat" => Cat(Cat), "dog" => Dog(Dog) });
///
/// // `Cat` would also read this value: the tag picks `Dog`.
/// let pet: Pet = serde_json::from_str(r#"{"petType": "dog"}"#).unwrap();
/// assert_eq!(pet, Pet::Dog(Dog { pet_type: "dog".to_string(), bark: None }));
/// assert!(serde_json::from_str::<Pet>(r#"{"petType": "cow"}"#).is_err());
/// assert!(serde_json::from_str::<Pet>(r#"{"name": "Tom"}"#).is_err());
/// ```
#[macro_export]
macro_rules! deserialize_tagged {
    (
        $name:ident, $tag:literal,
        { $( $($value:literal)|+ => $variant:ident ( $ty:ty ) ),+ $(,)? } $(,)?
    ) => {
        // A deprecated type or field is still read (as serde's derive does).
        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<__D: ::serde::Deserializer<'de>>(deserializer: __D) -> ::core::result::Result<Self, __D::Error> {
                const TAGS: &[&str] = &[$($($value),+),+];
                let value: ::serde_json::Value = <::serde_json::Value as ::serde::Deserialize>::deserialize(deserializer)?;
                $crate::generated_serde::__private::tagged_object(&value).map_err(::serde::de::Error::custom)?;
                let tag: ::core::option::Option<&::serde_json::Value> = value.get($tag);
                let present: bool = tag.is_some();
                let tag: ::core::option::Option<::std::string::String> =
                    tag.and_then(::serde_json::Value::as_str).map(::std::borrow::ToOwned::to_owned);
                let read: ::core::result::Result<Self, ::serde_json::Error> = match tag.as_deref() {
                    $(
                        ::core::option::Option::Some($($value)|+) => {
                            <$ty as ::serde::Deserialize>::deserialize(value).map(Self::$variant)
                        }
                    )+
                    ::core::option::Option::Some(other) => ::core::result::Result::Err(
                        $crate::generated_serde::__private::unknown_tag($tag, other, TAGS),
                    ),
                    ::core::option::Option::None if present => ::core::result::Result::Err(
                        <::serde_json::Error as ::serde::de::Error>::custom(concat!(
                            "invalid type: the tag `", $tag, "` is not a string"
                        )),
                    ),
                    ::core::option::Option::None => ::core::result::Result::Err(
                        <::serde_json::Error as ::serde::de::Error>::missing_field($tag),
                    ),
                };
                read.map_err(::serde::de::Error::custom)
            }
        }
    };
    (
        $name:ident, $tag:literal,
        { $( $($value:literal)|+ => $variant:ident ( $ty:ty ) ),+ $(,)? },
        default = $default:ident ( $default_ty:ty ) $(,)?
    ) => {
        // A deprecated type or field is still read (as serde's derive does).
        #[allow(deprecated)]
        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<__D: ::serde::Deserializer<'de>>(deserializer: __D) -> ::core::result::Result<Self, __D::Error> {
                let value: ::serde_json::Value = <::serde_json::Value as ::serde::Deserialize>::deserialize(deserializer)?;
                $crate::generated_serde::__private::tagged_object(&value).map_err(::serde::de::Error::custom)?;
                let tag: ::core::option::Option<::std::string::String> = value
                    .get($tag)
                    .and_then(::serde_json::Value::as_str)
                    .map(::std::borrow::ToOwned::to_owned);
                let read: ::core::result::Result<Self, ::serde_json::Error> = match tag.as_deref() {
                    $(
                        ::core::option::Option::Some($($value)|+) => {
                            <$ty as ::serde::Deserialize>::deserialize(value).map(Self::$variant)
                        }
                    )+
                    _ => <$default_ty as ::serde::Deserialize>::deserialize(value).map(Self::$default),
                };
                read.map_err(::serde::de::Error::custom)
            }
        }
    };
}

/// Lets a struct deriving `json_schema_rs_macro::Deserialize` hold the generated type `Name`
/// whole as its `#[serde(flatten)]` field: the keys the struct's own fields do not name are
/// collected into a JSON object, and `Name` is read from it. Codegen holds a `$ref`'d union
/// this way where a conjunction combines it with other properties (DESIGN.md, *allOf*).
///
/// ```
/// use json_schema_rs::generated_serde::__private::AdditionalProperties;
///
/// #[derive(Debug, PartialEq, serde::Deserialize)]
/// pub struct Point {
///     pub x: i64,
/// }
///
/// json_schema_rs::flattened!(Point);
///
/// // What the derived visitor does with each key no field names, then at the object's end.
/// let mut rest = <Point as AdditionalProperties>::Builder::default();
/// <Point as AdditionalProperties>::insert(&mut rest, "x".to_string(), serde_json::json!(1));
/// let point: Point = <Point as AdditionalProperties>::finish::<serde_json::Error>(rest).unwrap();
/// assert_eq!(point, Point { x: 1 });
/// ```
#[macro_export]
macro_rules! flattened {
    ($name:ident) => {
        // A deprecated type is still read (as serde's derive does).
        #[allow(deprecated)]
        impl $crate::generated_serde::__private::AdditionalProperties for $name {
            type Value = ::serde_json::Value;
            type Builder = ::serde_json::Map<::std::string::String, ::serde_json::Value>;

            fn insert(
                builder: &mut Self::Builder,
                key: ::std::string::String,
                value: ::serde_json::Value,
            ) {
                builder.insert(key, value);
            }

            fn finish<E: ::serde::de::Error>(
                builder: Self::Builder,
            ) -> ::core::result::Result<Self, E> {
                $crate::generated_serde::__private::finish_flattened(builder)
            }
        }
    };
}

/// Helpers of generated code and its `Deserialize` derive; not public API.
#[doc(hidden)]
pub mod __private {
    use serde::de::{
        self, Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::fmt;
    use std::hash::BuildHasher;
    use std::marker::PhantomData;

    /// Checks that a [`deserialize_tagged!`](crate::deserialize_tagged) union reads from an
    /// object: any other JSON value is serde's `invalid type: ..., expected an object`.
    ///
    /// # Errors
    ///
    /// When `value` is not an object.
    pub fn tagged_object(value: &serde_json::Value) -> Result<(), serde_json::Error> {
        let unexpected: de::Unexpected<'_> = match value {
            serde_json::Value::Object(_) => return Ok(()),
            serde_json::Value::Null => de::Unexpected::Unit,
            serde_json::Value::Bool(b) => de::Unexpected::Bool(*b),
            serde_json::Value::Number(n) => n
                .as_u64()
                .map(de::Unexpected::Unsigned)
                .or_else(|| n.as_i64().map(de::Unexpected::Signed))
                .or_else(|| n.as_f64().map(de::Unexpected::Float))
                .unwrap_or(de::Unexpected::Other("number")),
            serde_json::Value::String(s) => de::Unexpected::Str(s),
            serde_json::Value::Array(_) => de::Unexpected::Seq,
        };
        Err(<serde_json::Error as de::Error>::invalid_type(
            unexpected,
            &"an object",
        ))
    }

    /// The error of a [`deserialize_tagged!`](crate::deserialize_tagged) union whose tag
    /// property `tag` holds `value`, which no variant lists: serde's `unknown variant` error,
    /// naming the tag property.
    #[must_use]
    pub fn unknown_tag(tag: &str, value: &str, expected: &[&str]) -> serde_json::Error {
        let quoted: Vec<String> = expected.iter().map(|e| format!("`{e}`")).collect();
        let expected: String = match quoted.as_slice() {
            [] => "there are no variants".to_string(),
            [one] => format!("expected {one}"),
            [a, b] => format!("expected {a} or {b}"),
            _ => format!("expected one of {}", quoted.join(", ")),
        };
        <serde_json::Error as de::Error>::custom(format_args!(
            "unknown variant `{value}` of the tag `{tag}`, {expected}"
        ))
    }

    /// The `#[serde(flatten)]` field of a struct: the keys its schema does not name, read one
    /// by one into a [`Builder`](AdditionalProperties::Builder) and then
    /// [finished](AdditionalProperties::finish) into the field. A map of additional properties
    /// is its own builder; a generated type a struct holds whole (see
    /// [`flattened!`](crate::flattened)) collects the keys into a JSON object and reads itself
    /// from that.
    pub trait AdditionalProperties: Sized {
        /// The type of each value.
        type Value;
        /// What the keys are collected in.
        type Builder: Default;

        /// Inserts `value` under `key`, replacing an earlier value.
        fn insert(builder: &mut Self::Builder, key: String, value: Self::Value);

        /// The field, from the collected keys.
        ///
        /// # Errors
        ///
        /// When the keys do not read as the field's type.
        fn finish<E: de::Error>(builder: Self::Builder) -> Result<Self, E>;
    }

    impl<V> AdditionalProperties for BTreeMap<String, V> {
        type Value = V;
        type Builder = Self;

        fn insert(builder: &mut Self, key: String, value: V) {
            Self::insert(builder, key, value);
        }

        fn finish<E: de::Error>(builder: Self) -> Result<Self, E> {
            Ok(builder)
        }
    }

    impl<V, S: BuildHasher + Default> AdditionalProperties for HashMap<String, V, S> {
        type Value = V;
        type Builder = Self;

        fn insert(builder: &mut Self, key: String, value: V) {
            Self::insert(builder, key, value);
        }

        fn finish<E: de::Error>(builder: Self) -> Result<Self, E> {
            Ok(builder)
        }
    }

    #[cfg(feature = "indexmap")]
    impl<V, S: BuildHasher + Default> AdditionalProperties for indexmap::IndexMap<String, V, S> {
        type Value = V;
        type Builder = Self;

        fn insert(builder: &mut Self, key: String, value: V) {
            Self::insert(builder, key, value);
        }

        fn finish<E: de::Error>(builder: Self) -> Result<Self, E> {
            Ok(builder)
        }
    }

    /// A boxed flattened type (one that holds itself) reads as the type does.
    impl<T: AdditionalProperties> AdditionalProperties for Box<T> {
        type Value = T::Value;
        type Builder = T::Builder;

        fn insert(builder: &mut T::Builder, key: String, value: T::Value) {
            T::insert(builder, key, value);
        }

        fn finish<E: de::Error>(builder: T::Builder) -> Result<Self, E> {
            T::finish(builder).map(Box::new)
        }
    }

    /// The [`AdditionalProperties::finish`] of a type collected as a JSON object (see
    /// [`flattened!`](crate::flattened)): the type read from the object.
    ///
    /// # Errors
    ///
    /// The type's error reading the object, as a custom error. `E::custom` keeps only the
    /// message: the error loses its key path (and line and column) into the object.
    #[inline(never)]
    pub fn finish_flattened<T: de::DeserializeOwned, E: de::Error>(
        object: serde_json::Map<String, serde_json::Value>,
    ) -> Result<T, E> {
        T::deserialize(serde_json::Value::Object(object)).map_err(E::custom)
    }

    /// An object key: the index of the struct's field it names, else the key itself.
    pub enum Key<'de> {
        /// The struct's field at this index (in declaration order).
        Field(usize),
        /// A key that names no field.
        Unknown(UnknownKey<'de>),
    }

    /// A key that names no field: borrowed from the input when it can be, else owned.
    pub enum UnknownKey<'de> {
        /// Borrowed from the input.
        Borrowed(&'de str),
        /// Owned.
        Owned(String),
    }

    impl UnknownKey<'_> {
        /// The key's text.
        #[must_use]
        pub fn as_str(&self) -> &str {
            match self {
                UnknownKey::Borrowed(key) => key,
                UnknownKey::Owned(key) => key,
            }
        }

        /// The key as an owned string.
        #[must_use]
        pub fn into_string(self) -> String {
            match self {
                UnknownKey::Borrowed(key) => key.to_string(),
                UnknownKey::Owned(key) => key,
            }
        }
    }

    /// Reads an object key (as an identifier, like serde's derive) through the struct's
    /// `field_index`, which gives the index of the field a key names. The key's text is
    /// matched once, whether the input lends the key or hands over an owned one, and a field's
    /// key is never allocated: an owned one is dropped before the field's value is read (as
    /// serde's derive does), so the two are never held at once.
    ///
    /// Generic over the function, not a `fn` pointer, which is slower on small structs.
    pub struct KeySeed<F>(pub F);

    impl<F: Fn(&str) -> Option<usize>> KeySeed<F> {
        /// `key` as the field it names, else as the unknown key `unknown` makes of it.
        fn key<'de, K: AsRef<str>>(
            &self,
            key: K,
            unknown: impl FnOnce(K) -> UnknownKey<'de>,
        ) -> Key<'de> {
            match (self.0)(key.as_ref()) {
                Some(index) => Key::Field(index),
                None => Key::Unknown(unknown(key)),
            }
        }
    }

    impl<'de, F: Fn(&str) -> Option<usize>> DeserializeSeed<'de> for KeySeed<F> {
        type Value = Key<'de>;

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Key<'de>, D::Error> {
            deserializer.deserialize_identifier(self)
        }
    }

    impl<'de, F: Fn(&str) -> Option<usize>> Visitor<'de> for KeySeed<F> {
        type Value = Key<'de>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("field identifier")
        }

        fn visit_borrowed_str<E: de::Error>(self, key: &'de str) -> Result<Key<'de>, E> {
            Ok(self.key(key, UnknownKey::Borrowed))
        }

        fn visit_str<E: de::Error>(self, key: &str) -> Result<Key<'de>, E> {
            Ok(self.key(key, |key: &str| UnknownKey::Owned(key.to_string())))
        }

        fn visit_string<E: de::Error>(self, key: String) -> Result<Key<'de>, E> {
            Ok(self.key(key, UnknownKey::Owned))
        }

        fn visit_borrowed_bytes<E: de::Error>(self, key: &'de [u8]) -> Result<Key<'de>, E> {
            match std::str::from_utf8(key) {
                Ok(key) => self.visit_borrowed_str(key),
                Err(_) => Err(de::Error::invalid_value(de::Unexpected::Bytes(key), &self)),
            }
        }

        fn visit_bytes<E: de::Error>(self, key: &[u8]) -> Result<Key<'de>, E> {
            match std::str::from_utf8(key) {
                Ok(key) => self.visit_str(key),
                Err(_) => Err(de::Error::invalid_value(de::Unexpected::Bytes(key), &self)),
            }
        }
    }

    /// The value of one field while its struct is read: empty until the field's key is read.
    ///
    /// The derive names each slot's type (`Slot<T>`): left to inference, thousands of slots slow
    /// type checking, and an explicit `Option<T>` would spell `Option<Option<T>>` for an optional
    /// field (clippy's `option_option` lint in the user's crate).
    pub struct Slot<T>(pub Option<T>);

    impl<T> Slot<T> {
        /// An empty slot.
        #[must_use]
        pub const fn empty() -> Self {
            Self(None)
        }

        /// The value read, leaving the slot empty: how a wide struct's visitor takes its values,
        /// so its slots are never moved (see the derive's `field_tokens`).
        pub const fn take(&mut self) -> Option<T> {
            self.0.take()
        }
    }

    /// Reads the value of the known key `key` into its field's `slot`; a key read before is a
    /// `duplicate field` error.
    ///
    /// Every field that is not a constrained newtype (or an `Option` of one) reads through it, and
    /// it reads through [`read_raw`] (one copy per field type and input format, shared with the
    /// newtypes of that raw type), so a struct's `visit_map` is a linear list of calls
    /// that an optimizing build compiles in linear time; LLVM inlines it where the visitor is
    /// small.
    ///
    /// # Errors
    ///
    /// `duplicate field` when `slot` is already filled, and the value's own error.
    pub fn read_field<'de, A: MapAccess<'de>, T: Deserialize<'de>>(
        map: &mut A,
        slot: &mut Slot<T>,
        key: &'static str,
    ) -> Result<(), A::Error> {
        slot.0 = Some(read_raw(map, slot.0.is_some(), key)?);
        Ok(())
    }

    /// [`read_field`], never inlined: how a struct of many fields reads one. It keeps `slot` in
    /// memory, where the loop over the keys would otherwise move every field's slot at each key.
    ///
    /// # Errors
    ///
    /// See [`read_field`].
    #[inline(never)]
    pub fn read_field_apart<'de, A: MapAccess<'de>, T: Deserialize<'de>>(
        map: &mut A,
        slot: &mut Slot<T>,
        key: &'static str,
    ) -> Result<(), A::Error> {
        read_field(map, slot, key)
    }

    /// A constrained newtype (`json_schema_rs::constrained_newtype!` implements it): read as its
    /// `Raw` value, then checked into the newtype by `check`, which no input format is generic
    /// over.
    pub trait Newtype: Sized {
        /// What the newtype reads before it is checked: its inner type, the string a parsed
        /// newtype is parsed from, or `integer::Integer` of an integer newtype's inner type.
        type Raw: for<'de> Deserialize<'de>;

        /// Validates `raw` (unless trusted) and wraps it.
        ///
        /// # Errors
        ///
        /// The schema's errors, or (for a parsed newtype) the parse error.
        fn check(raw: Self::Raw) -> Result<Self, NewtypeError>;
    }

    /// Why a [`Newtype`] rejected its raw value; displays as the error it wraps.
    #[derive(Debug)]
    pub enum NewtypeError {
        /// The schema rejected the value.
        Invalid(crate::TypeValidationError),
        /// A parsed newtype's string did not parse into its inner type.
        Parse(de::value::Error),
    }

    impl fmt::Display for NewtypeError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Invalid(error) => fmt::Display::fmt(error, formatter),
                Self::Parse(error) => fmt::Display::fmt(error, formatter),
            }
        }
    }

    impl crate::diagnostics::HasDiagnostic for NewtypeError {
        fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
            match self {
                Self::Invalid(error) => error.diagnostic(),
                Self::Parse(_) => crate::diagnostics::NEWTYPE_PARSE_FAILED,
            }
        }
    }

    impl From<crate::TypeValidationError> for NewtypeError {
        fn from(error: crate::TypeValidationError) -> Self {
            Self::Invalid(error)
        }
    }

    /// The `Deserialize` of a constrained newtype: its raw value, checked.
    ///
    /// # Errors
    ///
    /// The raw value's error, or the check's as a custom error.
    pub fn deserialize_newtype<'de, D: Deserializer<'de>, N: Newtype>(
        deserializer: D,
    ) -> Result<N, D::Error> {
        let raw: N::Raw = Deserialize::deserialize(deserializer)?;
        match N::check(raw) {
            Ok(newtype) => Ok(newtype),
            Err(error) => Err(newtype_error(error)),
        }
    }

    /// A newtype's check error as the input format's error. Generic over the error type alone,
    /// so it exists once per format, not once per newtype.
    #[cold]
    #[inline(never)]
    fn newtype_error<E: de::Error>(error: NewtypeError) -> E {
        E::custom(error)
    }

    /// Checks `raw` into `slot`. Not generic over the input format.
    fn fill<N: Newtype>(raw: N::Raw, slot: &mut Slot<N>) -> Result<(), NewtypeError> {
        slot.0 = Some(N::check(raw)?);
        Ok(())
    }

    /// Checks `raw` (`None` for a `null`) into the slot of an `Option` of a newtype. Not generic
    /// over the input format.
    fn fill_option<N: Newtype>(
        raw: Option<N::Raw>,
        slot: &mut Slot<Option<N>>,
    ) -> Result<(), NewtypeError> {
        slot.0 = Some(match raw {
            Some(raw) => Some(N::check(raw)?),
            None => None,
        });
        Ok(())
    }

    /// The field type `T`, as a value whose methods choose how a field of that type is read:
    /// `(&Reader::<T>(PhantomData)).read(map, slot, key)` resolves to [`ReadNewtypeField::read`]
    /// when `T` is a [`Newtype`] or an `Option` of one, else to [`ReadField::read`] (method lookup
    /// tries the receiver `&Reader<T>` before autoref'ing it to `&&Reader<T>`). `APART` when the
    /// struct has many fields.
    pub struct Reader<T, const APART: bool = false>(pub PhantomData<T>);

    /// How a field of any type is read: through [`read_field`], or [`read_field_apart`] when
    /// `APART`.
    pub trait ReadField<'de, T> {
        /// See [`read_field`].
        ///
        /// # Errors
        ///
        /// See [`read_field`].
        fn read<A: MapAccess<'de>>(
            &self,
            map: &mut A,
            slot: &mut Slot<T>,
            key: &'static str,
        ) -> Result<(), A::Error>;
    }

    impl<'de, T: Deserialize<'de>, const APART: bool> ReadField<'de, T> for &Reader<T, APART> {
        #[inline]
        fn read<A: MapAccess<'de>>(
            &self,
            map: &mut A,
            slot: &mut Slot<T>,
            key: &'static str,
        ) -> Result<(), A::Error> {
            if APART {
                read_field_apart(map, slot, key)
            } else {
                read_field(map, slot, key)
            }
        }
    }

    /// How a newtype field (or an `Option` of one) is read: its raw value through
    /// [`read_raw`], then checked by [`Newtype::check`].
    pub trait ReadNewtypeField<'de, T> {
        /// Like [`read_field`].
        ///
        /// # Errors
        ///
        /// Like [`read_field`], and the check's error as a custom error.
        fn read<A: MapAccess<'de>>(
            &self,
            map: &mut A,
            slot: &mut Slot<T>,
            key: &'static str,
        ) -> Result<(), A::Error>;
    }

    impl<'de, N: Newtype, const APART: bool> ReadNewtypeField<'de, N> for Reader<N, APART> {
        #[inline]
        fn read<A: MapAccess<'de>>(
            &self,
            map: &mut A,
            slot: &mut Slot<N>,
            key: &'static str,
        ) -> Result<(), A::Error> {
            let raw: N::Raw = read_raw(map, slot.0.is_some(), key)?;
            fill(raw, slot).map_err(newtype_error)
        }
    }

    impl<'de, N: Newtype, const APART: bool> ReadNewtypeField<'de, Option<N>>
        for Reader<Option<N>, APART>
    {
        #[inline]
        fn read<A: MapAccess<'de>>(
            &self,
            map: &mut A,
            slot: &mut Slot<Option<N>>,
            key: &'static str,
        ) -> Result<(), A::Error> {
            let raw: Option<N::Raw> = read_raw(map, slot.0.is_some(), key)?;
            fill_option(raw, slot).map_err(newtype_error)
        }
    }

    /// Reads the value of the known key `key` as `T`; `filled` (its field read before) is a
    /// `duplicate field` error. The only reader of a known key's value: [`read_field`] reads
    /// through it, and a newtype field reads its raw value through it.
    ///
    /// # Errors
    ///
    /// `duplicate field` when `filled`, and the value's own error.
    pub fn read_raw<'de, A: MapAccess<'de>, T: Deserialize<'de>>(
        map: &mut A,
        filled: bool,
        key: &'static str,
    ) -> Result<T, A::Error> {
        if filled {
            return Err(de::Error::duplicate_field(key));
        }
        map.next_value()
    }

    /// Reads the value of a key that is not a field into the map of additional properties, as a
    /// `W` turned into the map's value by `value` (the identity, or the unwrapping of a
    /// `deserialize_with` wrapper); a repeated key keeps its last value.
    ///
    /// # Errors
    ///
    /// The value's error.
    pub fn read_additional<'de, A: MapAccess<'de>, M: AdditionalProperties, W: Deserialize<'de>>(
        map: &mut A,
        additional: &mut M::Builder,
        key: UnknownKey<'de>,
        value: fn(W) -> M::Value,
    ) -> Result<(), A::Error> {
        let read: W = map.next_value()?;
        M::insert(additional, key.into_string(), value(read));
        Ok(())
    }

    /// Skips the value of a key that is neither a field nor kept.
    ///
    /// # Errors
    ///
    /// The input's error.
    #[inline(never)]
    pub fn skip_value<'de, A: MapAccess<'de>>(map: &mut A) -> Result<(), A::Error> {
        map.next_value::<IgnoredAny>()?;
        Ok(())
    }

    /// The `unknown field` error for `key` (serde's message, listing the struct's `keys`).
    #[must_use]
    pub fn unknown_field<E: de::Error>(key: &UnknownKey<'_>, keys: &'static [&'static str]) -> E {
        E::unknown_field(key.as_str(), keys)
    }

    /// The `unknown variant` error for the string `value` (serde's message, listing the enum's
    /// `variants`). Out of line and cold: only a rejected string takes it.
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn unknown_variant<E: de::Error>(value: &str, variants: &'static [&'static str]) -> E {
        E::unknown_variant(value, variants)
    }

    /// What the type of a field with no `default` and no `deserialize_with` makes of its key's
    /// absence: `None` for an `Option`, else a `missing field` error (serde's derive rule).
    ///
    /// # Errors
    ///
    /// `missing field` when `V` is not an `Option`.
    pub fn missing_field<'de, V: Deserialize<'de>, E: de::Error>(
        field: &'static str,
    ) -> Result<V, E> {
        V::deserialize(MissingField(field, PhantomData))
    }

    /// The `missing field` error for `field`. Out of line and cold: a wide struct has one
    /// absent-field path per required field, and the error's formatting inlined into each would
    /// make the visitor several times larger.
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn missing_field_error<E: de::Error>(field: &'static str) -> E {
        E::missing_field(field)
    }

    /// The deserializer of an absent field.
    struct MissingField<E>(&'static str, PhantomData<E>);

    impl<'de, E: de::Error> Deserializer<'de> for MissingField<E> {
        type Error = E;

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, E> {
            Err(missing_field_error(self.0))
        }

        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E> {
            visitor.visit_none()
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }
}

#[cfg(test)]
mod tests {
    use super::__private::{Key, KeySeed, UnknownKey};

    #[test]
    fn unknown_tag_lists_one_or_two_expected_tags_as_serde_does() {
        let expected: Vec<&str> = vec![
            "unknown variant `x` of the tag `t`, there are no variants",
            "unknown variant `x` of the tag `t`, expected `a`",
            "unknown variant `x` of the tag `t`, expected `a` or `b`",
        ];
        let actual: Vec<String> = [&[][..], &["a"][..], &["a", "b"][..]]
            .into_iter()
            .map(|tags| super::__private::unknown_tag("t", "x", tags).to_string())
            .collect();
        assert_eq!(expected, actual);
    }
    use serde::de::DeserializeSeed;
    use serde::de::value::{BorrowedStrDeserializer, Error, StringDeserializer};

    /// The index of the field `"name"` names in a struct whose fields are `id` and `name`.
    fn field_index(key: &str) -> Option<usize> {
        match key {
            "id" => Some(0),
            "name" => Some(1),
            _ => None,
        }
    }

    /// The key `KeySeed` reads from an owned string.
    fn owned_key(text: &str) -> Result<Key<'static>, Error> {
        KeySeed(field_index).deserialize(StringDeserializer::<Error>::new(text.to_string()))
    }

    /// The key `KeySeed` reads from a borrowed string.
    fn borrowed_key(text: &str) -> Result<Key<'_>, Error> {
        KeySeed(field_index).deserialize(BorrowedStrDeserializer::<Error>::new(text))
    }

    #[test]
    fn key_seed_reads_a_known_owned_key_as_its_field_index() {
        let actual: Result<Key<'static>, Error> = owned_key("name");
        assert!(matches!(actual, Ok(Key::Field(1))));
    }

    #[test]
    fn key_seed_keeps_an_unknown_owned_key_owned() {
        let actual: Result<Key<'static>, Error> = owned_key("other");
        assert!(matches!(actual, Ok(Key::Unknown(UnknownKey::Owned(ref key))) if key == "other"));
    }

    #[test]
    fn key_seed_reads_a_known_borrowed_key_as_its_field_index() {
        let actual: Result<Key<'_>, Error> = borrowed_key("id");
        assert!(matches!(actual, Ok(Key::Field(0))));
    }

    #[test]
    fn key_seed_keeps_an_unknown_borrowed_key_borrowed() {
        let actual: Result<Key<'_>, Error> = borrowed_key("other");
        assert!(matches!(
            actual,
            Ok(Key::Unknown(UnknownKey::Borrowed("other")))
        ));
    }
}
