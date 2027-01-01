//! Every type `from_rust` knows without a definition (std's and each third-party crate's the
//! library maps) gives the compiled impl's schema, in every dialect and with
//! `inline_subschemas`, both as the root and as a generic argument, whose `$defs` name is
//! `generic_name` of the argument's `type_name`. Each is also written in drafts 0 to 2 and read
//! back: it gives the verdicts of the draft 2020-12 schema.

#[path = "from_rust_support/mod.rs"]
mod support;

use json_schema_rs::{
    FormatMode, JsonSchemaSettings, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect,
    ToJsonSchema, validate,
};
use json_schema_rs_macro::ToJsonSchema;
use serde_json::{Value, json};
use support::assert_parity;

compiled_and_text! {
    HOLDER;
    /// A generic type whose `$defs` name holds its argument's name.
    #[derive(ToJsonSchema)]
    pub struct W<X: ?Sized> {
        pub x: Box<X>,
    }

    /// Refers to `W<X>`, which lands in `$defs`.
    #[derive(ToJsonSchema)]
    pub struct H<X: ?Sized> {
        pub w: W<X>,
        pub again: Vec<W<X>>,
    }
}

/// Asserts the compiled schema of `T`, written `written`, alone and as `H<T>`'s argument.
fn check<T: ToJsonSchema + ?Sized>(written: &str) {
    assert_parity::<T>("", "from_rust_parity", Some(written));
    assert_parity::<H<T>>(HOLDER, "from_rust_parity", Some(&format!("H<{written}>")));
    assert_same_verdicts_in_old_drafts::<T>();
}

/// The verdicts on `instances` of the schema of `T` written in `dialect`; `None` when the dialect
/// cannot say it.
fn verdicts<T: ToJsonSchema + ?Sized>(
    dialect: TargetDialect,
    instances: &[Value],
) -> Option<Vec<bool>> {
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
        dialect: Some(dialect),
        ..ReverseCodeGenSettings::default()
    };
    let document: Value = SchemaGenerator::new(settings)
        .into_root_schema_for::<T>()
        .ok()?
        .to_value();
    // `uuid` is no format of drafts 0 to 2.
    let format_mode: FormatMode = if document.to_string().contains(r#""format":"uuid""#) {
        FormatMode::Annotation
    } else {
        FormatMode::Assertion
    };
    let reading: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(format_mode)
        .build();
    let schema: Schema = Schema::new_from_serde_value(&document, &reading)
        .unwrap_or_else(|errors| panic!("{document}: {errors}"));
    Some(
        instances
            .iter()
            .map(|instance: &Value| validate(&schema, instance).is_ok())
            .collect(),
    )
}

/// Asserts that `T` and `H<T>` written in each of drafts 0 to 2, when the draft can say them, give
/// the verdicts they give written in draft 2020-12.
fn assert_same_verdicts_in_old_drafts<T: ToJsonSchema + ?Sized>() {
    let instances: Vec<Value> = json!([
        null, true, 0, 1, -1, 300, 1.5, "", "a", "ab", "1", "127.0.0.1", "::1", "127.0.0.1:80",
        "2010-01-02", "2010-01-02T03:04:05Z", "03:04:05", [], [1], [1, 1], [1, 2, 3], ["a"],
        ["a", "a"], [1, "a"], [null], {}, {"a": 1}, {"a": "a"}, {"1": 1}, {"1": "a"},
        {"true": 1}, {"secs": 1, "nanos": 2}, {"secs_since_epoch": 1, "nanos_since_epoch": 2},
        {"Unix": [1]}, {"Ok": 1}, {"Err": "a"}, {"start": 1, "end": 2},
    ])
    .as_array()
    .expect("array")
    .clone();
    let held: Vec<Value> = instances
        .iter()
        .map(|instance: &Value| json!({"w": {"x": instance}, "again": [{"x": instance}]}))
        .chain([json!({"w": {}, "again": []}), json!({"again": []})])
        .collect();
    let alone: Option<Vec<bool>> = verdicts::<T>(TargetDialect::Draft202012, &instances);
    let as_argument: Option<Vec<bool>> = verdicts::<H<T>>(TargetDialect::Draft202012, &held);
    for dialect in [
        TargetDialect::Draft00,
        TargetDialect::Draft01,
        TargetDialect::Draft02,
    ] {
        if let Some(actual) = verdicts::<T>(dialect, &instances) {
            assert_eq!(alone, Some(actual), "{dialect}");
        }
        if let Some(actual) = verdicts::<H<T>>(dialect, &held) {
            assert_eq!(as_argument, Some(actual), "{dialect}");
        }
    }
}

/// One test per type, each written as both the compiled type and its text.
macro_rules! parity {
    ($($(#[$attribute:meta])* $name:ident: $type:ty;)*) => {
        $(
            $(#[$attribute])*
            #[test]
            fn $name() {
                check::<$type>(stringify!($type));
            }
        )*
    };
}

parity! {
    // Primitives.
    bool_: bool;
    char_: char;
    str_: str;
    f32_: f32;
    f64_: f64;
    i8_: i8;
    i16_: i16;
    i32_: i32;
    i64_: i64;
    i128_: i128;
    isize_: isize;
    u8_: u8;
    u16_: u16;
    u32_: u32;
    u64_: u64;
    u128_: u128;
    usize_: usize;
    unit: ();
    reference: &'static str;
    mutable_reference: &'static mut u8;
    slice: [u8];
    array: [u8; 3];
    empty_array: [String; 0];
    tuple_1: (u8,);
    tuple_2: (u8, String);
    tuple_16: (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8);

    // std types of their own.
    string: String;
    duration: std::time::Duration;
    system_time: std::time::SystemTime;
    path: std::path::Path;
    path_buf: std::path::PathBuf;
    c_string: std::ffi::CString;
    c_str: std::ffi::CStr;
    os_string: std::ffi::OsString;
    os_str: std::ffi::OsStr;
    ip_addr: std::net::IpAddr;
    ipv4_addr: std::net::Ipv4Addr;
    ipv6_addr: std::net::Ipv6Addr;
    socket_addr: std::net::SocketAddr;
    socket_addr_v4: std::net::SocketAddrV4;
    socket_addr_v6: std::net::SocketAddrV6;
    non_zero_i8: std::num::NonZeroI8;
    non_zero_u16: std::num::NonZeroU16;
    non_zero_i32: std::num::NonZeroI32;
    non_zero_u64: std::num::NonZeroU64;
    non_zero_i128: std::num::NonZeroI128;
    non_zero_usize: std::num::NonZeroUsize;
    non_zero_generic: std::num::NonZero<u32>;
    saturating_i8: std::num::Saturating<i8>;
    saturating_u64: std::num::Saturating<u64>;
    saturating_i128: std::num::Saturating<i128>;
    atomic_bool: std::sync::atomic::AtomicBool;
    atomic_i8: std::sync::atomic::AtomicI8;
    atomic_u16: std::sync::atomic::AtomicU16;
    atomic_i32: std::sync::atomic::AtomicI32;
    atomic_u64: std::sync::atomic::AtomicU64;
    atomic_usize: std::sync::atomic::AtomicUsize;
    atomic_isize: std::sync::atomic::AtomicIsize;

    // std generics.
    option: Option<u8>;
    option_option: Option<Option<String>>;
    rc_weak: std::rc::Weak<u8>;
    sync_weak: std::sync::Weak<String>;
    boxed: Box<u8>;
    boxed_str: Box<str>;
    boxed_slice: Box<[u8]>;
    rc: std::rc::Rc<u8>;
    rc_str: std::rc::Rc<str>;
    arc: std::sync::Arc<u8>;
    arc_str: std::sync::Arc<str>;
    cow_str: std::borrow::Cow<'static, str>;
    cow_slice: std::borrow::Cow<'static, [u8]>;
    cell: std::cell::Cell<u8>;
    ref_cell: std::cell::RefCell<String>;
    mutex: std::sync::Mutex<u8>;
    rw_lock: std::sync::RwLock<u8>;
    wrapping: std::num::Wrapping<u8>;
    reverse: std::cmp::Reverse<u8>;
    vec: Vec<u8>;
    vec_deque: std::collections::VecDeque<String>;
    linked_list: std::collections::LinkedList<u8>;
    binary_heap: std::collections::BinaryHeap<u8>;
    hash_set: std::collections::HashSet<String>;
    btree_set: std::collections::BTreeSet<u8>;
    hash_map: std::collections::HashMap<String, u8>;
    hash_map_u8_keys: std::collections::HashMap<u8, String>;
    hash_map_bool_keys: std::collections::HashMap<bool, u8>;
    hash_map_char_keys: std::collections::HashMap<char, u8>;
    hash_map_box_str_keys: std::collections::HashMap<Box<str>, u8>;
    hash_map_arc_str_keys: std::collections::HashMap<std::sync::Arc<str>, u8>;
    hash_map_cow_keys: std::collections::HashMap<std::borrow::Cow<'static, str>, u8>;
    hash_map_with_hasher: std::collections::HashMap<
        String,
        u8,
        std::hash::BuildHasherDefault<std::collections::hash_map::DefaultHasher>,
    >;
    btree_map: std::collections::BTreeMap<String, Vec<u8>>;
    btree_map_i64_keys: std::collections::BTreeMap<i64, u8>;
    result: Result<u8, String>;
    bound: std::ops::Bound<u8>;
    range: std::ops::Range<u8>;
    range_inclusive: std::ops::RangeInclusive<u32>;
    range_from: std::ops::RangeFrom<u8>;
    range_to: std::ops::RangeTo<i64>;
    phantom: std::marker::PhantomData<u8>;
    phantom_unsized: std::marker::PhantomData<str>;
    nested: Vec<Option<Box<std::collections::BTreeMap<String, (u8, [bool; 2])>>>>;

    // Crates the library always depends on.
    nullable: json_schema_rs::Nullable<u8>;
    value: serde_json::Value;
    semver_version: semver::Version;
    semver_version_req: semver::VersionReq;
    semver_comparator: semver::Comparator;

    // Feature-gated crates.
    #[cfg(feature = "uuid")]
    uuid_: uuid::Uuid;
    #[cfg(feature = "chrono")]
    chrono_date_time_utc: chrono::DateTime<chrono::Utc>;
    #[cfg(feature = "chrono")]
    chrono_date_time_fixed: chrono::DateTime<chrono::FixedOffset>;
    #[cfg(feature = "chrono")]
    chrono_naive_date: chrono::NaiveDate;
    #[cfg(feature = "chrono")]
    chrono_naive_date_time: chrono::NaiveDateTime;
    #[cfg(feature = "chrono")]
    chrono_naive_time: chrono::NaiveTime;
    #[cfg(feature = "chrono")]
    chrono_weekday: chrono::Weekday;
    #[cfg(feature = "chrono")]
    chrono_month: chrono::Month;
    #[cfg(feature = "chrono")]
    chrono_time_delta: chrono::TimeDelta;
    #[cfg(feature = "chrono")]
    chrono_duration: chrono::Duration;
    #[cfg(feature = "jiff")]
    jiff_timestamp: jiff::Timestamp;
    #[cfg(feature = "jiff")]
    jiff_zoned_date_time: jiff::ZonedDateTime;
    #[cfg(feature = "jiff")]
    jiff_span: jiff::Span;
    #[cfg(feature = "jiff")]
    jiff_signed_duration: jiff::SignedDuration;
    #[cfg(feature = "jiff")]
    jiff_date: jiff::civil::Date;
    #[cfg(feature = "jiff")]
    jiff_time: jiff::civil::Time;
    #[cfg(feature = "jiff")]
    jiff_date_time: jiff::civil::DateTime;
    #[cfg(feature = "jiff")]
    jiff_iso_week_date: jiff::civil::ISOWeekDate;
    #[cfg(feature = "url")]
    url_: url::Url;
    #[cfg(feature = "smol_str")]
    smol_str_: smol_str::SmolStr;
    #[cfg(feature = "rust_decimal")]
    rust_decimal_: rust_decimal::Decimal;
    #[cfg(feature = "bigdecimal")]
    bigdecimal_: bigdecimal::BigDecimal;
    #[cfg(feature = "bytes")]
    bytes_: bytes::Bytes;
    #[cfg(feature = "bytes")]
    bytes_mut: bytes::BytesMut;
    #[cfg(feature = "arrayvec")]
    array_vec: arrayvec::ArrayVec<u8, 4>;
    #[cfg(feature = "arrayvec")]
    array_string: arrayvec::ArrayString<16>;
    #[cfg(feature = "smallvec")]
    small_vec: smallvec::SmallVec<[String; 2]>;
    #[cfg(feature = "either")]
    either_: either::Either<u8, String>;
    #[cfg(feature = "indexmap")]
    index_map: indexmap::IndexMap<String, u8>;
    #[cfg(feature = "indexmap")]
    index_set: indexmap::IndexSet<u8>;
    #[cfg(feature = "raw_value")]
    raw_value: serde_json::value::RawValue;
    #[cfg(feature = "raw_value")]
    boxed_raw_value: Box<serde_json::value::RawValue>;
}
