//! The types `from_rust` knows without a definition in the file: std's and the third-party types
//! the library maps, each described as its `ToJsonSchema` impl describes it. std's are the
//! compiled impls themselves ([`LeafVTable`]); a third-party type's crate may be left out of the
//! build, so its impl is copied from the same kernels ([`super::super::kernels`]).

use super::generate::Kind;
use crate::reverse_code_gen::derive_support::LeafVTable;
use crate::reverse_code_gen::kernels;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::ffi::{CStr, CString};
use std::hash::{DefaultHasher, RandomState};
use std::marker::PhantomData;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::num::{
    NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8,
    NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU128, NonZeroUsize, Saturating, Wrapping,
};
use std::ops::{Bound, Range, RangeFrom, RangeInclusive, RangeTo};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

/// What a name the table knows is.
pub(super) enum Entry {
    /// A type of its own: its [`std::any::type_name`] and how it is described.
    Type(Cow<'static, str>, Kind),
    /// A generic type, which its arguments complete.
    Generic(Generic),
}

/// A generic type of the table, by how its arguments make it a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Generic {
    /// `Option<T>`, `Nullable<T>` and the `Weak` pointers, by their path.
    Optional(&'static str),
    /// A type serde reads as its argument.
    Wrapper(&'static str),
    /// A pointer that is a map key of its own when it holds `str` (`Box<str>`).
    StrPointer(StrPointer),
    /// A sequence.
    Seq(&'static str),
    /// `SmallVec<[T; N]>`.
    SmallVec,
    /// A set (any hasher for a hashed one).
    Set(&'static str),
    /// A map (any hasher for a hashed one).
    Map(&'static str),
    /// `Result` and `Either`, with their variant names.
    Pair(&'static str, &'static [&'static str]),
    /// `Bound<T>`.
    Bound,
    /// A range, with its fields.
    Range(&'static str, &'static [&'static str]),
    /// `PhantomData<T>`.
    Phantom,
    /// `NonZero<T>` of an integer.
    NonZero,
    /// `Saturating<T>` of an integer.
    Saturating,
    /// `arrayvec::ArrayVec<T, CAP>`.
    ArrayVec,
    /// `arrayvec::ArrayString<CAP>`.
    ArrayString,
    /// `chrono::DateTime<Tz>`.
    DateTime,
}

/// The pointers that are map keys when they hold `str`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StrPointer {
    Box,
    Rc,
    Arc,
    Cow,
}

impl StrPointer {
    /// The pointer's path ([`std::any::type_name`] without the arguments).
    pub(super) fn path(self) -> &'static str {
        match self {
            StrPointer::Box => path_of(std::any::type_name::<Box<u8>>()),
            StrPointer::Rc => path_of(std::any::type_name::<Rc<u8>>()),
            StrPointer::Arc => path_of(std::any::type_name::<Arc<u8>>()),
            StrPointer::Cow => path_of(std::any::type_name::<Cow<'_, str>>()),
        }
    }

    /// The pointer of `str`, a compiled map key.
    pub(super) const fn of_str(self) -> LeafVTable {
        match self {
            StrPointer::Box => LeafVTable::of_key::<Box<str>>(),
            StrPointer::Rc => LeafVTable::of_key::<Rc<str>>(),
            StrPointer::Arc => LeafVTable::of_key::<Arc<str>>(),
            StrPointer::Cow => LeafVTable::of_key::<Cow<'_, str>>(),
        }
    }
}

/// A type name without its generic arguments.
fn path_of(type_name: &'static str) -> &'static str {
    type_name
        .find('<')
        .map_or(type_name, |end: usize| &type_name[..end])
}

/// The integer types, by name.
pub(super) const INTEGERS: [&str; 12] = [
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
];

/// `NonZero<T>` of the integer `name`.
pub(super) fn non_zero(name: &str) -> Option<LeafVTable> {
    Some(match name {
        "i8" => LeafVTable::of::<NonZeroI8>(),
        "i16" => LeafVTable::of::<NonZeroI16>(),
        "i32" => LeafVTable::of::<NonZeroI32>(),
        "i64" => LeafVTable::of::<NonZeroI64>(),
        "i128" => LeafVTable::of::<NonZeroI128>(),
        "isize" => LeafVTable::of::<NonZeroIsize>(),
        "u8" => LeafVTable::of::<NonZeroU8>(),
        "u16" => LeafVTable::of::<NonZeroU16>(),
        "u32" => LeafVTable::of::<NonZeroU32>(),
        "u64" => LeafVTable::of::<NonZeroU64>(),
        "u128" => LeafVTable::of::<NonZeroU128>(),
        "usize" => LeafVTable::of::<NonZeroUsize>(),
        _ => return None,
    })
}

/// `Saturating<T>` of the integer `name`.
pub(super) fn saturating(name: &str) -> Option<LeafVTable> {
    Some(match name {
        "i8" => LeafVTable::of::<Saturating<i8>>(),
        "i16" => LeafVTable::of::<Saturating<i16>>(),
        "i32" => LeafVTable::of::<Saturating<i32>>(),
        "i64" => LeafVTable::of::<Saturating<i64>>(),
        "i128" => LeafVTable::of::<Saturating<i128>>(),
        "isize" => LeafVTable::of::<Saturating<isize>>(),
        "u8" => LeafVTable::of::<Saturating<u8>>(),
        "u16" => LeafVTable::of::<Saturating<u16>>(),
        "u32" => LeafVTable::of::<Saturating<u32>>(),
        "u64" => LeafVTable::of::<Saturating<u64>>(),
        "u128" => LeafVTable::of::<Saturating<u128>>(),
        "usize" => LeafVTable::of::<Saturating<usize>>(),
        _ => return None,
    })
}

/// A compiled type of the library's.
fn leaf(table: LeafVTable) -> Entry {
    Entry::Type(Cow::Borrowed((table.type_name)()), Kind::Leaf(table))
}

/// A third-party type: its [`std::any::type_name`] and how it is described.
fn emulated(type_name: &'static str, kind: Kind) -> Entry {
    Entry::Type(Cow::Borrowed(type_name), kind)
}

/// The primitive type `name` (`u8`, `str`, `bool`, ...).
pub(super) fn primitive(name: &str) -> Option<Entry> {
    match name {
        "bool" => Some(leaf(LeafVTable::of_key::<bool>())),
        "char" => Some(leaf(LeafVTable::of_key::<char>())),
        "str" => Some(leaf(LeafVTable::of::<str>())),
        "f32" => Some(leaf(LeafVTable::of::<f32>())),
        "f64" => Some(leaf(LeafVTable::of::<f64>())),
        "i8" => Some(leaf(LeafVTable::of_key::<i8>())),
        "i16" => Some(leaf(LeafVTable::of_key::<i16>())),
        "i32" => Some(leaf(LeafVTable::of_key::<i32>())),
        "i64" => Some(leaf(LeafVTable::of_key::<i64>())),
        "i128" => Some(leaf(LeafVTable::of_key::<i128>())),
        "isize" => Some(leaf(LeafVTable::of_key::<isize>())),
        "u8" => Some(leaf(LeafVTable::of_key::<u8>())),
        "u16" => Some(leaf(LeafVTable::of_key::<u16>())),
        "u32" => Some(leaf(LeafVTable::of_key::<u32>())),
        "u64" => Some(leaf(LeafVTable::of_key::<u64>())),
        "u128" => Some(leaf(LeafVTable::of_key::<u128>())),
        "usize" => Some(leaf(LeafVTable::of_key::<usize>())),
        _ => None,
    }
}

/// The std type `name`, written as `path` (its module path in `std`, `core` or `alloc`, empty
/// for a bare name), which tells the two `Weak`s apart.
pub(super) fn std_type(path: &[&str], name: &str) -> Option<Entry> {
    if let Some(entry) = std_generic(path, name) {
        return Some(Entry::Generic(entry));
    }
    if let Some(entry) = atomic(name) {
        return Some(entry);
    }
    match name {
        "String" => Some(leaf(LeafVTable::of_key::<String>())),
        "Duration" => Some(leaf(LeafVTable::of::<Duration>())),
        "SystemTime" => Some(leaf(LeafVTable::of::<SystemTime>())),
        "Path" => Some(leaf(LeafVTable::of::<Path>())),
        "PathBuf" => Some(leaf(LeafVTable::of::<PathBuf>())),
        "CString" => Some(leaf(LeafVTable::of::<CString>())),
        "CStr" => Some(leaf(LeafVTable::of::<CStr>())),
        #[cfg(any(unix, windows))]
        "OsString" => Some(leaf(LeafVTable::of::<std::ffi::OsString>())),
        #[cfg(any(unix, windows))]
        "OsStr" => Some(leaf(LeafVTable::of::<std::ffi::OsStr>())),
        "IpAddr" => Some(leaf(LeafVTable::of::<IpAddr>())),
        "Ipv4Addr" => Some(leaf(LeafVTable::of::<Ipv4Addr>())),
        "Ipv6Addr" => Some(leaf(LeafVTable::of::<Ipv6Addr>())),
        "SocketAddr" => Some(leaf(LeafVTable::of::<SocketAddr>())),
        "SocketAddrV4" => Some(leaf(LeafVTable::of::<SocketAddrV4>())),
        "SocketAddrV6" => Some(leaf(LeafVTable::of::<SocketAddrV6>())),
        _ => {
            let integer: &str = name
                .strip_prefix("NonZero")
                .map(str::to_ascii_lowercase)
                .and_then(|integer: String| {
                    INTEGERS
                        .iter()
                        .copied()
                        .find(|known: &&str| *known == integer)
                })?;
            Some(leaf(non_zero(integer)?))
        }
    }
}

/// Whether `name` is a type of the table that the std prelude brings into scope.
pub(super) fn in_prelude(name: &str) -> bool {
    matches!(name, "Box" | "Option" | "Result" | "String" | "Vec")
}

/// The modules that export the type `name` of the table, as full paths, the one to import it by
/// first. Empty for a name the table does not know. A third-party path import
/// (`use chrono::offset::Utc;`) is trusted as written, the file compiles, while a std path must be
/// one of these, since std has other types of the same names; a glob (`use chrono::prelude::*;`)
/// gives `name` only when it is one of these modules ([`glob_gives`]), and a missing name's help
/// names the first.
pub(super) fn homes(name: &str) -> &'static [&'static str] {
    match name {
        "Box" => &["std::boxed"],
        "Option" => &["std::option"],
        "Result" => &["std::result"],
        "String" => &["std::string"],
        "Vec" => &["std::vec"],
        "Rc" => &["std::rc"],
        "Weak" => &["std::rc", "std::sync"],
        "Arc" | "Mutex" | "RwLock" => &["std::sync"],
        "Cow" => &["std::borrow"],
        "Cell" | "RefCell" => &["std::cell"],
        "Reverse" => &["std::cmp"],
        "Wrapping" | "Saturating" | "NonZero" => &["std::num"],
        "HashMap" => &["std::collections", "std::collections::hash_map"],
        "HashSet" => &["std::collections", "std::collections::hash_set"],
        "BTreeMap" => &["std::collections", "std::collections::btree_map"],
        "BTreeSet" => &["std::collections", "std::collections::btree_set"],
        "VecDeque" => &["std::collections", "std::collections::vec_deque"],
        "LinkedList" => &["std::collections", "std::collections::linked_list"],
        "BinaryHeap" => &["std::collections", "std::collections::binary_heap"],
        "Bound" => &["std::ops", "std::collections"],
        "Range" | "RangeInclusive" | "RangeFrom" | "RangeTo" => &["std::ops"],
        "PhantomData" => &["std::marker"],
        "RandomState" | "DefaultHasher" => &["std::hash", "std::collections::hash_map"],
        "Duration" => &["std::time", "chrono"],
        "SystemTime" => &["std::time"],
        "Path" | "PathBuf" => &["std::path"],
        "CString" | "CStr" => &["std::ffi", "std::ffi::c_str"],
        "OsString" | "OsStr" => &["std::ffi", "std::ffi::os_str"],
        "IpAddr" | "Ipv4Addr" | "Ipv6Addr" | "SocketAddr" | "SocketAddrV4" | "SocketAddrV6" => {
            &["std::net"]
        }
        "Nullable" => &["json_schema_rs"],
        "Value" => &["serde_json", "serde_json::value"],
        "RawValue" => &["serde_json::value"],
        "Version" | "VersionReq" | "Comparator" => &["semver"],
        "Uuid" => &["uuid"],
        "DateTime" => &["chrono", "chrono::prelude", "jiff::civil"],
        "NaiveDate" | "NaiveDateTime" | "NaiveTime" => {
            &["chrono", "chrono::prelude", "chrono::naive"]
        }
        "Weekday" | "Month" => &["chrono", "chrono::prelude"],
        "TimeDelta" => &["chrono"],
        "Utc" | "FixedOffset" | "Local" => &["chrono", "chrono::prelude", "chrono::offset"],
        "Timestamp" | "Span" | "SignedDuration" | "ZonedDateTime" => &["jiff"],
        "Date" | "Time" | "ISOWeekDate" => &["jiff::civil"],
        "Url" => &["url"],
        "SmolStr" => &["smol_str"],
        "Decimal" => &["rust_decimal", "rust_decimal::prelude"],
        "BigDecimal" => &["bigdecimal"],
        "Bytes" | "BytesMut" => &["bytes"],
        "ArrayVec" | "ArrayString" => &["arrayvec"],
        "SmallVec" => &["smallvec"],
        "Either" => &["either"],
        "IndexMap" => &["indexmap", "indexmap::map"],
        "IndexSet" => &["indexmap", "indexmap::set"],
        _ if name.starts_with("NonZero") && std_type(&[], name).is_some() => &["std::num"],
        _ if name.starts_with("Atomic") && std_type(&[], name).is_some() => &["std::sync::atomic"],
        _ => &[],
    }
}

/// The path to import the type `name` of the table by.
pub(super) fn import_path(name: &str) -> Option<String> {
    homes(name)
        .first()
        .map(|home: &&str| format!("{home}::{name}"))
}

/// Whether the glob `path::*` (`["std", "collections"]`) gives the type `name` of the table.
/// `core` and `alloc` are read as `std`, whose modules they share.
pub(super) fn glob_gives(path: &[String], name: &str) -> bool {
    let Some((krate, module)) = path.split_first() else {
        return false;
    };
    let module: Vec<&str> = module.iter().map(String::as_str).collect();
    let krate: &str = match krate.as_str() {
        "std" | "core" | "alloc" => match module.as_slice() {
            ["primitive"] => return primitive(name).is_some(),
            ["prelude", ..] => return in_prelude(name),
            // `io::Result`, `fmt::Result` and `thread::Result` are `Result`s.
            ["io" | "fmt" | "thread"] => return name == "Result",
            _ => "std",
        },
        krate => krate,
    };
    let mut full: String = krate.to_owned();
    for segment in module {
        full.push_str("::");
        full.push_str(segment);
    }
    homes(name).contains(&full.as_str())
}

/// The std atomic `name`, on the targets that have it.
fn atomic(name: &str) -> Option<Entry> {
    #[cfg(target_has_atomic = "8")]
    {
        use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU8};
        match name {
            "AtomicBool" => return Some(leaf(LeafVTable::of::<AtomicBool>())),
            "AtomicI8" => return Some(leaf(LeafVTable::of::<AtomicI8>())),
            "AtomicU8" => return Some(leaf(LeafVTable::of::<AtomicU8>())),
            _ => {}
        }
    }
    #[cfg(target_has_atomic = "16")]
    {
        use std::sync::atomic::{AtomicI16, AtomicU16};
        match name {
            "AtomicI16" => return Some(leaf(LeafVTable::of::<AtomicI16>())),
            "AtomicU16" => return Some(leaf(LeafVTable::of::<AtomicU16>())),
            _ => {}
        }
    }
    #[cfg(target_has_atomic = "32")]
    {
        use std::sync::atomic::{AtomicI32, AtomicU32};
        match name {
            "AtomicI32" => return Some(leaf(LeafVTable::of::<AtomicI32>())),
            "AtomicU32" => return Some(leaf(LeafVTable::of::<AtomicU32>())),
            _ => {}
        }
    }
    #[cfg(target_has_atomic = "64")]
    {
        use std::sync::atomic::{AtomicI64, AtomicU64};
        match name {
            "AtomicI64" => return Some(leaf(LeafVTable::of::<AtomicI64>())),
            "AtomicU64" => return Some(leaf(LeafVTable::of::<AtomicU64>())),
            _ => {}
        }
    }
    #[cfg(target_has_atomic = "ptr")]
    {
        use std::sync::atomic::{AtomicIsize, AtomicUsize};
        match name {
            "AtomicIsize" => return Some(leaf(LeafVTable::of::<AtomicIsize>())),
            "AtomicUsize" => return Some(leaf(LeafVTable::of::<AtomicUsize>())),
            _ => {}
        }
    }
    let _ = name;
    None
}

/// The std generic `name` (see [`std_type`]).
fn std_generic(path: &[&str], name: &str) -> Option<Generic> {
    let type_name = |name: &'static str| path_of(name);
    Some(match name {
        "Option" => Generic::Optional(type_name(std::any::type_name::<Option<u8>>())),
        "Weak" if path.contains(&"sync") => {
            Generic::Optional(type_name(std::any::type_name::<std::sync::Weak<u8>>()))
        }
        "Weak" => Generic::Optional(type_name(std::any::type_name::<std::rc::Weak<u8>>())),
        "Box" => Generic::StrPointer(StrPointer::Box),
        "Rc" => Generic::StrPointer(StrPointer::Rc),
        "Arc" => Generic::StrPointer(StrPointer::Arc),
        "Cow" => Generic::StrPointer(StrPointer::Cow),
        "Cell" => Generic::Wrapper(type_name(std::any::type_name::<Cell<u8>>())),
        "RefCell" => Generic::Wrapper(type_name(std::any::type_name::<RefCell<u8>>())),
        "Mutex" => Generic::Wrapper(type_name(std::any::type_name::<Mutex<u8>>())),
        "RwLock" => Generic::Wrapper(type_name(std::any::type_name::<RwLock<u8>>())),
        "Wrapping" => Generic::Wrapper(type_name(std::any::type_name::<Wrapping<u8>>())),
        "Reverse" => Generic::Wrapper(type_name(std::any::type_name::<std::cmp::Reverse<u8>>())),
        "Vec" => Generic::Seq(type_name(std::any::type_name::<Vec<u8>>())),
        "VecDeque" => Generic::Seq(type_name(std::any::type_name::<VecDeque<u8>>())),
        "LinkedList" => Generic::Seq(type_name(std::any::type_name::<LinkedList<u8>>())),
        "BinaryHeap" => Generic::Seq(type_name(std::any::type_name::<BinaryHeap<u8>>())),
        "HashSet" => Generic::Set(type_name(std::any::type_name::<HashSet<u8>>())),
        "BTreeSet" => Generic::Set(type_name(std::any::type_name::<BTreeSet<u8>>())),
        "HashMap" => Generic::Map(type_name(std::any::type_name::<HashMap<u8, u8>>())),
        "BTreeMap" => Generic::Map(type_name(std::any::type_name::<BTreeMap<u8, u8>>())),
        "Result" => Generic::Pair(
            type_name(std::any::type_name::<Result<u8, u8>>()),
            &["Ok", "Err"],
        ),
        "Bound" => Generic::Bound,
        "Range" => Generic::Range(
            type_name(std::any::type_name::<Range<u8>>()),
            &["start", "end"],
        ),
        "RangeInclusive" => Generic::Range(
            type_name(std::any::type_name::<RangeInclusive<u8>>()),
            &["start", "end"],
        ),
        "RangeFrom" => Generic::Range(
            type_name(std::any::type_name::<RangeFrom<u8>>()),
            &["start"],
        ),
        "RangeTo" => Generic::Range(type_name(std::any::type_name::<RangeTo<u8>>()), &["end"]),
        "PhantomData" => Generic::Phantom,
        "NonZero" => Generic::NonZero,
        "Saturating" => Generic::Saturating,
        _ => return None,
    })
}

/// [`std::any::type_name`] of `Bound`, without its argument.
pub(super) fn bound_path() -> &'static str {
    path_of(std::any::type_name::<Bound<u8>>())
}

/// [`std::any::type_name`] of `PhantomData`, without its argument.
pub(super) fn phantom_path() -> &'static str {
    path_of(std::any::type_name::<PhantomData<u8>>())
}

/// [`std::any::type_name`] of `Nullable`, without its argument.
pub(super) fn nullable_path() -> &'static str {
    path_of(std::any::type_name::<crate::Nullable<u8>>())
}

/// The crates the table knows types of, besides std.
pub(super) const CRATES: [&str; 15] = [
    "json_schema_rs",
    "serde_json",
    "semver",
    "uuid",
    "chrono",
    "jiff",
    "url",
    "smol_str",
    "rust_decimal",
    "bigdecimal",
    "bytes",
    "arrayvec",
    "smallvec",
    "either",
    "indexmap",
];

/// The type `name` of the crate `krate` (at any module path inside it: the file compiles, so the path is one the crate exports).
pub(super) fn crate_type(krate: &str, name: &str) -> Option<Entry> {
    match (krate, name) {
        ("json_schema_rs", "Nullable") => Some(Entry::Generic(Generic::Optional(nullable_path()))),
        ("serde_json", "Value") => Some(leaf(LeafVTable::of::<serde_json::Value>())),
        ("serde_json", "RawValue") => Some(emulated(
            "serde_json::raw::RawValue",
            Kind::Kernel(kernels::any_value),
        )),
        ("semver", "Version") => Some(leaf(LeafVTable::of::<semver::Version>())),
        ("semver", "VersionReq") => Some(leaf(LeafVTable::of::<semver::VersionReq>())),
        ("semver", "Comparator") => Some(leaf(LeafVTable::of::<semver::Comparator>())),
        ("uuid", "Uuid") => Some(emulated("uuid::Uuid", Kind::Kernel(kernels::uuid))),
        ("chrono", _) => chrono_type(name),
        ("jiff", _) => jiff_type(name),
        ("url", "Url") => Some(emulated("url::Url", Kind::Direct(kernels::string))),
        ("smol_str", "SmolStr") => {
            Some(emulated("smol_str::SmolStr", Kind::Direct(kernels::string)))
        }
        ("rust_decimal", "Decimal") => Some(emulated(
            "rust_decimal::decimal::Decimal",
            Kind::Kernel(if cfg!(feature = "arbitrary-precision") {
                kernels::arbitrary_precision_decimal
            } else {
                kernels::decimal
            }),
        )),
        ("bigdecimal", "BigDecimal") => Some(emulated(
            "bigdecimal::BigDecimal",
            Kind::Kernel(kernels::decimal),
        )),
        ("bytes", "Bytes") => Some(emulated(
            "bytes::bytes::Bytes",
            Kind::Kernel(kernels::byte_buffer),
        )),
        ("bytes", "BytesMut") => Some(emulated(
            "bytes::bytes_mut::BytesMut",
            Kind::Kernel(kernels::byte_buffer),
        )),
        ("arrayvec", "ArrayVec") => Some(Entry::Generic(Generic::ArrayVec)),
        ("arrayvec", "ArrayString") => Some(Entry::Generic(Generic::ArrayString)),
        ("smallvec", "SmallVec") => Some(Entry::Generic(Generic::SmallVec)),
        ("either", "Either") => Some(Entry::Generic(Generic::Pair(
            "either::Either",
            &["Left", "Right"],
        ))),
        ("indexmap", "IndexMap") => Some(Entry::Generic(Generic::Map("indexmap::map::IndexMap"))),
        ("indexmap", "IndexSet") => Some(Entry::Generic(Generic::Set("indexmap::set::IndexSet"))),
        _ => None,
    }
}

/// A `chrono` type.
fn chrono_type(name: &str) -> Option<Entry> {
    match name {
        "DateTime" => Some(Entry::Generic(Generic::DateTime)),
        "NaiveDate" => Some(emulated(
            "chrono::naive::date::NaiveDate",
            Kind::Kernel(kernels::date),
        )),
        "NaiveDateTime" => Some(emulated(
            "chrono::naive::datetime::NaiveDateTime",
            Kind::Direct(kernels::string),
        )),
        "NaiveTime" => Some(emulated(
            "chrono::naive::time::NaiveTime",
            Kind::Direct(kernels::string),
        )),
        "Weekday" => Some(emulated(
            "chrono::weekday::Weekday",
            Kind::Kernel(kernels::weekday),
        )),
        "Month" => Some(emulated(
            "chrono::month::Month",
            Kind::Kernel(kernels::month),
        )),
        "TimeDelta" | "Duration" => {
            Some(emulated("chrono::time_delta::TimeDelta", Kind::TimeDelta))
        }
        _ => None,
    }
}

/// The `chrono` time zone `name` as `DateTime`'s argument: its [`std::any::type_name`].
fn chrono_time_zone(name: &str) -> Option<&'static str> {
    match name {
        "Utc" => Some("chrono::offset::utc::Utc"),
        "FixedOffset" => Some("chrono::offset::fixed::FixedOffset"),
        "Local" => Some("chrono::offset::local::Local"),
        _ => None,
    }
}

/// [`std::any::type_name`] of a std or third-party type that has no schema but is a common
/// argument of one that does: a hasher (`["std", "hash", "RandomState"]`) or a time zone.
pub(super) fn schemaless(path: &[String]) -> Option<&'static str> {
    let (name, module) = path.split_last()?;
    match module.first()?.as_str() {
        "std" | "core" | "alloc" => {
            let type_name: &'static str = match name.as_str() {
                "RandomState" => std::any::type_name::<RandomState>(),
                "DefaultHasher" => std::any::type_name::<DefaultHasher>(),
                _ => return None,
            };
            (glob_gives(module, name) || path.join("::") == type_name).then_some(type_name)
        }
        "chrono" => chrono_time_zone(name),
        _ => None,
    }
}

/// [`std::any::type_name`] of `chrono::DateTime`, without its argument.
pub(super) const CHRONO_DATE_TIME: &str = "chrono::datetime::DateTime";

/// `arrayvec::ArrayVec` and `ArrayString`, without their arguments.
pub(super) const ARRAY_VEC: &str = "arrayvec::arrayvec::ArrayVec";
/// See [`ARRAY_VEC`].
pub(super) const ARRAY_STRING: &str = "arrayvec::array_string::ArrayString";
/// `smallvec::SmallVec`, without its argument.
pub(super) const SMALL_VEC: &str = "smallvec::SmallVec";

/// A `jiff` type (`civil::Date` is a civil date; `Date` alone is too).
fn jiff_type(name: &str) -> Option<Entry> {
    let type_name: &'static str = match name {
        "Timestamp" => "jiff::timestamp::Timestamp",
        "ZonedDateTime" => "jiff::zoned::ZonedDateTime",
        "Span" => "jiff::span::Span",
        "SignedDuration" => "jiff::signed_duration::SignedDuration",
        "Date" => "jiff::civil::date::Date",
        "Time" => "jiff::civil::time::Time",
        "DateTime" => "jiff::civil::datetime::DateTime",
        "ISOWeekDate" => "jiff::civil::iso_week_date::ISOWeekDate",
        _ => return None,
    };
    Some(emulated(type_name, Kind::Direct(kernels::string)))
}
