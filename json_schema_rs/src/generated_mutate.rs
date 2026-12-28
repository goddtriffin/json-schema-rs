//! Run-time support for generated types that change a value before they validate it
//! ([`TypeValidators::changing`](crate::TypeValidators::changing)): their constrained newtypes,
//! which read any JSON value rather than the type they wrap, and `Default` from the schema's
//! `default`, which is read as written. Codegen writes these macros only with such a setting on.

use crate::TypeValidationError;
use crate::validator::read_trusted;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Reads the changed `value` of a newtype as the type it wraps.
///
/// # Errors
///
/// [`TypeValidationError::Json`] when the value satisfies the schema but the type cannot hold it.
#[doc(hidden)]
pub fn read_changed<T: DeserializeOwned>(value: Value) -> Result<T, TypeValidationError> {
    Ok(serde_json::from_value(value)?)
}

/// Deserializes the schema `default` `json` of a generated type without changing it: codegen
/// checked it as written.
///
/// # Panics
///
/// See [`schema_default`](crate::generated_impls::schema_default).
#[doc(hidden)]
#[must_use]
pub fn unchanged_default<T: DeserializeOwned>(json: &str) -> T {
    read_trusted(|| crate::generated_impls::schema_default(json))
}

/// [`constrained_newtypes!`](crate::constrained_newtypes) for a static that changes values
/// ([`TypeValidators::changing`](crate::TypeValidators::changing)): `Deserialize` reads any JSON
/// value, changes it, validates it and reads the wrapped type from the result. `TryFrom` the
/// wrapped type validates alone: such a value has a type the schema takes, so no rule changes it.
///
/// ```
/// use json_schema_rs::{CoerceTypes, EmbeddedDocument, EmbeddedDocumentKind, TypeValidators};
///
/// static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
///     None,
///     &[EmbeddedDocument {
///         uri: "json-schema:///",
///         json: r#"{"type":"integer","minimum":1}"#,
///         kind: EmbeddedDocumentKind::Parsed(None),
///     }],
///     &[&["json-schema:///#"]],
/// )
/// .changing(Some(CoerceTypes::Scalars), None, false);
///
/// #[derive(Debug, serde::Serialize)]
/// #[serde(transparent)]
/// pub struct Page(u8);
///
/// json_schema_rs::changing_newtypes!(VALIDATORS { 0 => integer Page(u8) });
///
/// assert_eq!(serde_json::from_str::<Page>(r#""7""#).map(Page::into_inner).ok(), Some(7));
/// assert!(serde_json::from_str::<Page>(r#""0""#).is_err());
/// ```
#[macro_export]
macro_rules! changing_newtypes {
    ($validators:ident { $($index:expr => $kind:ident $name:ident($inner:ty)),+ $(,)? }) => {
        $($crate::changing_newtypes!(@row $kind, $name, $inner, $validators, $index);)+
    };
    // The aliases: see `constrained_newtypes!`.
    (@row $kind:ident, $name:ident, $inner:ty, $validators:ident, $index:expr) => {
        const _: () = {
            #[allow(deprecated)]
            type __Item = $name;
            #[allow(deprecated)]
            type __Inner = $inner;

            const _: () = {
                use ::core::convert::{AsRef, From, TryFrom};
                use ::core::result::Result::{self, Ok};

                #[allow(deprecated)]
                impl $crate::generated_serde::__private::Newtype for __Item {
                    type Raw = ::serde_json::Value;

                    fn check(
                        raw: Self::Raw,
                    ) -> Result<Self, $crate::generated_serde::__private::NewtypeError> {
                        let value: ::serde_json::Value = $validators.change_newtype($index, raw)?;
                        $crate::changing_newtypes!(@read $kind, value)
                    }
                }

                #[allow(deprecated)]
                impl<'de> ::serde::Deserialize<'de> for __Item {
                    fn deserialize<D: ::serde::Deserializer<'de>>(
                        deserializer: D,
                    ) -> Result<Self, D::Error> {
                        $crate::generated_serde::__private::deserialize_newtype(deserializer)
                    }
                }

                $crate::changing_newtypes!(@from $kind, $validators, $index);
                $crate::constrained_newtype!(@readers, __Item, __Inner);
            };
        };
    };
    (@read integer, $value:ident) => {
        Ok(Self(
            $crate::generated_mutate::read_changed::<$crate::integer::Integer<__Inner>>($value)?.0,
        ))
    };
    (@read parsed, $value:ident) => {
        <__Inner as ::serde::Deserialize>::deserialize(
            ::serde::de::IntoDeserializer::<::serde::de::value::Error>::into_deserializer(
                $crate::generated_mutate::read_changed::<::std::string::String>($value)?,
            ),
        )
        .map(Self)
        .map_err($crate::generated_serde::__private::NewtypeError::Parse)
    };
    (@read $kind:ident, $value:ident) => {
        Ok(Self($crate::generated_mutate::read_changed($value)?))
    };
    (@from string, $validators:ident, $index:expr) => {
        $crate::changing_newtypes!(@try_from $validators, $index);

        #[allow(deprecated)]
        impl TryFrom<&str> for __Item {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::try_from(::std::string::String::from(value))
            }
        }

        #[allow(deprecated)]
        impl ::std::str::FromStr for __Item {
            type Err = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_from(::std::string::String::from(value))
            }
        }

        #[allow(deprecated)]
        impl AsRef<str> for __Item {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
    (@from parsed, $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<__Inner> for __Item {
            type Error = $crate::TypeValidationError;

            /// Validates `value` (as the string it serializes to) against the schema: every error
            /// the schema's validator reports.
            fn try_from(value: __Inner) -> Result<Self, Self::Error> {
                $validators.validate_parsed($index, &value)?;
                Ok(Self(value))
            }
        }

        $crate::constrained_newtype!(@as_ref, __Item, __Inner);
    };
    (@from $kind:ident, $validators:ident, $index:expr) => {
        $crate::changing_newtypes!(@try_from $validators, $index);
        $crate::constrained_newtype!(@as_ref, __Item, __Inner);
    };
    (@try_from $validators:ident, $index:expr) => {
        #[allow(deprecated)]
        impl TryFrom<__Inner> for __Item {
            type Error = $crate::TypeValidationError;

            /// Validates `value` against the schema: every error the schema's validator reports.
            fn try_from(value: __Inner) -> Result<Self, Self::Error> {
                $validators.validate_newtype($index, value).map(Self)
            }
        }
    };
}

/// [`schema_default!`](crate::schema_default) for a type whose validators change values: the
/// default is read as written, as [`CompiledSchema::validate_mut`](crate::CompiledSchema)
/// inserts it.
///
/// ```
/// #[derive(Debug, PartialEq, serde::Deserialize)]
/// pub struct Veg {
///     pub name: String,
/// }
///
/// json_schema_rs::changing_schema_default!(Veg, r#"{"name":"carrot"}"#);
///
/// assert_eq!(Veg::default(), Veg { name: "carrot".to_string() });
/// ```
#[macro_export]
macro_rules! changing_schema_default {
    ($name:ident, $json:literal) => {
        #[allow(deprecated)]
        impl ::core::default::Default for $name {
            /// The schema's `default`.
            fn default() -> Self {
                $crate::generated_mutate::unchanged_default($json)
            }
        }
    };
}
