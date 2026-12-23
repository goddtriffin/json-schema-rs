//! What a [`ValidationError`](super::ValidationError) keeps until its details are read: the steps
//! of evaluation from the failing keyword up to the root and the text its kind quotes, packed into
//! one string, so that making an error costs one allocation.
//!
//! Tags and numbers are written as ASCII characters (six bits each), so the buffer is a `String`
//! and names are read back as `&str` without checking them again.

use super::ValidationErrorKind;
use super::compiled::Kw;
use super::eval::UnitLocations;
use crate::json_pointer::{self, JsonPointer};
use crate::json_schema::{JsonType, TypeSet};
use serde_json::Value;
use std::sync::{Arc, OnceLock};

/// A step's tag is where it leads plus the [`SchemaPath`] taken with it.
const IN_PLACE: u8 = 0;
const MEMBER: u8 = 4;
const REF: u8 = 8;
const CUSTOM: u8 = 12;

/// The part of the schema's path a step goes through.
#[derive(Clone, Copy)]
pub(super) enum SchemaPath<'a> {
    None,
    /// `/keyword`
    Keyword(Kw),
    /// `/keyword/member`, for the member or item the step enters
    Member(Kw),
    /// `/keyword/index`
    Index(Kw, u32),
    /// `/keyword/name`
    Name(Kw, &'a str),
}

impl SchemaPath<'_> {
    const NONE: u8 = 0;
    const KEYWORD: u8 = 1;
    const MEMBER: u8 = 2;
    const NAME: u8 = 3;

    const fn tag(self) -> u8 {
        match self {
            SchemaPath::None => Self::NONE,
            SchemaPath::Keyword(_) => Self::KEYWORD,
            SchemaPath::Member(_) => Self::MEMBER,
            SchemaPath::Index(..) | SchemaPath::Name(..) => Self::NAME,
        }
    }

    /// The bytes [`push`](Self::push) writes.
    pub(super) const fn room(self) -> usize {
        match self {
            SchemaPath::None => 0,
            SchemaPath::Keyword(_) | SchemaPath::Member(_) => 1,
            SchemaPath::Index(_, index) => index_room(index as usize),
            SchemaPath::Name(_, name) => name_room(name),
        }
    }

    fn push(self, out: &mut String) {
        match self {
            SchemaPath::None => {}
            SchemaPath::Keyword(keyword) | SchemaPath::Member(keyword) => {
                push_tag(keyword as u8, out);
            }
            SchemaPath::Index(keyword, index) => {
                push_tag(keyword as u8, out);
                push_index(index as usize, out);
            }
            SchemaPath::Name(keyword, name) => {
                push_tag(keyword as u8, out);
                push_name(name, out);
            }
        }
    }
}

/// The locations of an error, packed. The default is the root of the instance and the schema.
#[derive(Clone, Default)]
pub(super) struct Packed {
    /// The steps, leaf first, then the text the error's kind quotes.
    buffer: String,
    /// Where the steps end.
    steps: usize,
    /// The absolute URI of the nearest reference's target, `#` included.
    base: Option<Arc<str>>,
}

/// The bytes a step takes for `name` and its tag, when the name is under 4 KiB.
pub(super) const fn name_room(name: &str) -> usize {
    2 + name.len() + (name.len() >= 0x40) as usize
}

/// The bytes a step takes for `index` and its tag.
pub(super) const fn index_room(index: usize) -> usize {
    match index.checked_ilog10() {
        None => 3,
        Some(more_digits) => 3 + more_digits as usize,
    }
}

/// The bytes a quoted text of `len` bytes takes in the buffer.
pub(super) const fn text_room(len: usize) -> usize {
    if len > TEXT_LIMIT { 0 } else { len }
}

/// Writes an error's steps, the failing keyword first.
pub(super) struct Packer(String);

impl Packer {
    pub(super) fn with_capacity(bytes: usize) -> Packer {
        Packer(String::with_capacity(bytes))
    }

    /// The failing keyword, when it is a custom one.
    pub(super) fn custom(&mut self, name: &str) {
        push_tag(CUSTOM, &mut self.0);
        push_name(name, &mut self.0);
    }

    /// A step into another schema at the same instance value, or the failing keyword.
    pub(super) fn in_place(&mut self, path: SchemaPath<'_>) {
        push_tag(IN_PLACE + path.tag(), &mut self.0);
        path.push(&mut self.0);
    }

    pub(super) fn member(&mut self, name: &str, path: SchemaPath<'_>) {
        push_tag(MEMBER + path.tag(), &mut self.0);
        push_name(name, &mut self.0);
        path.push(&mut self.0);
    }

    pub(super) fn item(&mut self, index: usize, path: SchemaPath<'_>) {
        push_tag(MEMBER + path.tag(), &mut self.0);
        push_index(index, &mut self.0);
        path.push(&mut self.0);
    }

    pub(super) fn reference(&mut self, keyword: Kw) {
        push_tag(REF, &mut self.0);
        push_tag(keyword as u8, &mut self.0);
    }

    /// Ends the steps. `base` is the absolute URI of the nearest reference's target; `make`
    /// appends the text its kind quotes.
    pub(super) fn finish(
        self,
        base: Option<Arc<str>>,
        make: impl FnOnce(&mut String) -> Details,
    ) -> (Packed, Details) {
        let mut buffer: String = self.0;
        let steps: usize = buffer.len();
        let details: Details = make(&mut buffer);
        let packed: Packed = Packed {
            buffer,
            steps,
            base,
        };
        (packed, details)
    }
}

#[inline]
fn push_tag(tag: u8, out: &mut String) {
    // The mask tells the compiler that this is one byte of UTF-8.
    out.push(char::from(tag & 0x7f));
}

const fn low_byte(n: usize) -> u8 {
    n.to_le_bytes()[0]
}

#[inline]
fn push_number(mut n: usize, out: &mut String) {
    while n >= 0x40 {
        push_tag(0x40 | (low_byte(n) & 0x3f), out);
        n >>= 6;
    }
    push_tag(low_byte(n), out);
}

#[inline]
fn push_name(name: &str, out: &mut String) {
    push_number(name.len(), out);
    out.push_str(name);
}

/// Appends `n` in decimal as a name, so a pointer segment is read back as written.
#[inline]
fn push_index(mut n: usize, out: &mut String) {
    if n < 10 {
        push_tag(1, out);
        return push_tag(b'0' + low_byte(n), out);
    }
    // `usize::MAX` has at most 20 digits.
    let mut digits: [u8; 20] = [0; 20];
    let mut start: usize = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + low_byte(n % 10);
        n /= 10;
        if n == 0 {
            break;
        }
    }
    push_number(digits.len() - start, out);
    out.extend(digits[start..].iter().map(|digit| char::from(*digit)));
}

/// Pointer segments, leaf first: on the stack until there are many.
pub(super) struct Segments<'a> {
    inline: [&'a str; 12],
    len: usize,
    /// Every segment, once `inline` is full.
    heap: Vec<&'a str>,
}

impl<'a> Segments<'a> {
    const fn new() -> Self {
        Segments {
            inline: [""; 12],
            len: 0,
            heap: Vec::new(),
        }
    }

    fn push(&mut self, segment: &'a str) {
        if let Some(slot) = self.inline.get_mut(self.len) {
            *slot = segment;
        } else {
            if self.heap.is_empty() {
                self.heap.extend_from_slice(&self.inline);
            }
            self.heap.push(segment);
        }
        self.len += 1;
    }

    fn pointer(&self) -> JsonPointer {
        JsonPointer::from_segments(self.as_slice().iter().rev().copied())
    }

    pub(super) fn as_slice(&self) -> &[&'a str] {
        if self.heap.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.heap
        }
    }
}

/// Reads what the `push_*` functions wrote.
struct Reader<'a>(&'a str);

impl<'a> Reader<'a> {
    fn tag(&mut self) -> u8 {
        let tag: u8 = self.0.as_bytes()[0];
        self.0 = &self.0[1..];
        tag
    }

    fn number(&mut self) -> usize {
        let mut n: usize = 0;
        let mut shift: u32 = 0;
        loop {
            let byte: u8 = self.tag();
            n |= usize::from(byte & 0x3f) << shift;
            if byte < 0x40 {
                return n;
            }
            shift += 6;
        }
    }

    fn name(&mut self) -> &'a str {
        let len: usize = self.number();
        let (name, rest): (&'a str, &'a str) = self.0.split_at(len);
        self.0 = rest;
        name
    }

    fn keyword(&mut self) -> &'static str {
        Kw::ALL[usize::from(self.tag())].as_str()
    }

    /// Reads a [`SchemaPath`] and pushes its segments, last first.
    fn schema_path(&mut self, tag: u8, member: &'a str, segments: &mut Segments<'a>) {
        if tag == SchemaPath::NONE {
            return;
        }
        let keyword: &'static str = self.keyword();
        match tag {
            SchemaPath::MEMBER => segments.push(member),
            SchemaPath::NAME => segments.push(self.name()),
            _ => {}
        }
        segments.push(keyword);
    }
}

impl<'a> From<&'a JsonPointer> for Segments<'a> {
    fn from(pointer: &'a JsonPointer) -> Segments<'a> {
        let mut segments: Segments<'a> = Segments::new();
        for segment in pointer.segments() {
            segments.push(segment);
        }
        if segments.heap.is_empty() {
            segments.inline[..segments.len].reverse();
        } else {
            segments.heap.reverse();
        }
        segments
    }
}

/// An error's locations as segments, read without building the pointers.
pub(super) struct Paths<'a> {
    pub(super) instance: Segments<'a>,
    pub(super) schema: Segments<'a>,
    /// How many schema segments come after the nearest reference, when one was crossed.
    after_ref: Option<usize>,
}

impl<'a> From<&'a UnitLocations> for Paths<'a> {
    fn from(locations: &'a UnitLocations) -> Paths<'a> {
        Paths {
            instance: Segments::from(&locations.instance_location),
            schema: Segments::from(&locations.keyword_location),
            after_ref: None,
        }
    }
}

impl Packed {
    pub(super) fn paths(&self) -> Paths<'_> {
        let steps: &str = &self.buffer[..self.steps];
        let mut paths: Paths<'_> = Paths {
            instance: Segments::new(),
            schema: Segments::new(),
            after_ref: None,
        };
        let mut reader: Reader<'_> = Reader(steps);
        while !reader.0.is_empty() {
            let tag: u8 = reader.tag();
            match tag & !3 {
                MEMBER => {
                    let member: &str = reader.name();
                    reader.schema_path(tag & 3, member, &mut paths.schema);
                    paths.instance.push(member);
                }
                REF => {
                    paths.after_ref.get_or_insert(paths.schema.len);
                    paths.schema.push(reader.keyword());
                }
                CUSTOM => paths.schema.push(reader.name()),
                _ => reader.schema_path(tag, "", &mut paths.schema),
            }
        }
        paths
    }

    pub(super) fn instance_location(&self) -> JsonPointer {
        self.paths().instance.pointer()
    }

    /// Not `#[cold]`: that keeps the pointers' building out of line and makes this about 1.5x slower.
    #[inline(never)]
    pub(super) fn locations(&self) -> UnitLocations {
        let paths: Paths<'_> = self.paths();
        UnitLocations {
            instance_location: paths.instance.pointer(),
            keyword_location: paths.schema.pointer(),
            absolute_keyword_location: paths.after_ref.zip(self.base.as_deref()).map(
                |(count, base): (usize, &str)| {
                    let path: &[&str] = &paths.schema.as_slice()[..count];
                    let room: usize = path.iter().map(|segment| 1 + segment.len()).sum();
                    let mut uri: String = String::with_capacity(base.len() + room);
                    uri.push_str(base);
                    json_pointer::push_uri_fragment(path.iter().rev().copied(), &mut uri);
                    uri
                },
            ),
        }
    }

    /// The locations and `kind`, built.
    pub(super) fn details(&self, kind: &PackedKind) -> (UnitLocations, ValidationErrorKind) {
        (self.locations(), kind.build(self.text()))
    }

    #[cfg(test)]
    pub(super) const fn steps_len(&self) -> usize {
        self.steps
    }

    /// The text the error's kind quotes.
    pub(super) fn text(&self) -> &str {
        &self.buffer[self.steps..]
    }
}

/// The longest text, in bytes, an error's buffer holds. A longer one goes straight into the kind,
/// so that reading the kind does not leave a second copy of it.
const TEXT_LIMIT: usize = 1024;

/// What is read of an error, kept once built.
#[derive(Clone)]
pub(super) enum Details {
    /// The kind was built with the error; the locations follow.
    Kind(Box<ValidationErrorKind>, OnceLock<Box<UnitLocations>>),
    /// The locations and the kind are built together, in one allocation.
    Packed(
        PackedKind,
        OnceLock<Box<(UnitLocations, ValidationErrorKind)>>,
    ),
}

impl From<ValidationErrorKind> for Details {
    fn from(kind: ValidationErrorKind) -> Details {
        Details::Kind(Box::new(kind), OnceLock::new())
    }
}

impl From<PackedKind> for Details {
    fn from(kind: PackedKind) -> Details {
        Details::Packed(kind, OnceLock::new())
    }
}

impl Details {
    /// `kind` quoting `quoted`, which is appended to the error's buffer `text`.
    pub(super) fn quoting(kind: PackedKind, quoted: &str, text: &mut String) -> Details {
        if quoted.len() > TEXT_LIMIT {
            return Details::from(kind.build(quoted));
        }
        text.push_str(quoted);
        Details::from(kind)
    }
}

/// The kinds that are cheaper to keep as they are here than to build: one text (the quoted one)
/// and values shared with the schema.
#[derive(Clone)]
pub(super) enum PackedKind {
    FalseSchema,
    Type {
        expected: TypeSet,
        got: &'static str,
    },
    MissingRequired,
    AdditionalProperty,
    UnevaluatedProperty,
    Pattern(Arc<str>),
    Format(&'static str),
    Enum(Arc<[String]>),
    Const(Arc<str>),
    DuplicateItems,
}

/// What an error says about whether its value is of the kind a schema describes.
#[derive(Clone, Copy)]
pub(super) enum KindTest {
    /// Nothing.
    None,
    /// The value's type is rejected, or the schema is `false`.
    Type,
    /// A tag, a `const` or a single-value `enum`, rejects the value.
    Tag,
}

impl KindTest {
    const fn of_enum(allowed: &[String]) -> KindTest {
        if allowed.len() == 1 {
            KindTest::Tag
        } else {
            KindTest::None
        }
    }
}

impl From<&ValidationErrorKind> for KindTest {
    fn from(kind: &ValidationErrorKind) -> KindTest {
        match kind {
            ValidationErrorKind::ExpectedObject { .. }
            | ValidationErrorKind::ExpectedString { .. }
            | ValidationErrorKind::ExpectedInteger { .. }
            | ValidationErrorKind::ExpectedNumber { .. }
            | ValidationErrorKind::ExpectedArray { .. }
            | ValidationErrorKind::ExpectedBoolean { .. }
            | ValidationErrorKind::ExpectedNull { .. }
            | ValidationErrorKind::ExpectedType { .. }
            | ValidationErrorKind::FalseSchema => KindTest::Type,
            ValidationErrorKind::NotConst { .. } => KindTest::Tag,
            ValidationErrorKind::NotInEnum { allowed, .. } => KindTest::of_enum(allowed),
            _ => KindTest::None,
        }
    }
}

impl From<&PackedKind> for KindTest {
    fn from(kind: &PackedKind) -> KindTest {
        match kind {
            PackedKind::FalseSchema | PackedKind::Type { .. } => KindTest::Type,
            PackedKind::Const(_) => KindTest::Tag,
            PackedKind::Enum(allowed) => KindTest::of_enum(allowed),
            PackedKind::MissingRequired
            | PackedKind::AdditionalProperty
            | PackedKind::UnevaluatedProperty
            | PackedKind::Pattern(_)
            | PackedKind::Format(_)
            | PackedKind::DuplicateItems => KindTest::None,
        }
    }
}

impl PackedKind {
    pub(super) fn build(&self, text: &str) -> ValidationErrorKind {
        let text = || text.to_string();
        match self {
            PackedKind::FalseSchema => ValidationErrorKind::FalseSchema,
            PackedKind::Type { expected, got } => {
                let (expected, got): (TypeSet, String) = (*expected, (*got).to_string());
                match expected.single() {
                    Some(JsonType::Object) => ValidationErrorKind::ExpectedObject { got },
                    Some(JsonType::String) => ValidationErrorKind::ExpectedString { got },
                    Some(JsonType::Integer) => ValidationErrorKind::ExpectedInteger { got },
                    Some(JsonType::Number) => ValidationErrorKind::ExpectedNumber { got },
                    Some(JsonType::Array) => ValidationErrorKind::ExpectedArray { got },
                    Some(JsonType::Boolean) => ValidationErrorKind::ExpectedBoolean { got },
                    Some(JsonType::Null) => ValidationErrorKind::ExpectedNull { got },
                    None => ValidationErrorKind::ExpectedType { expected, got },
                }
            }
            PackedKind::MissingRequired => {
                ValidationErrorKind::MissingRequired { property: text() }
            }
            PackedKind::AdditionalProperty => {
                ValidationErrorKind::DisallowedAdditionalProperty { property: text() }
            }
            PackedKind::UnevaluatedProperty => {
                ValidationErrorKind::DisallowedUnevaluatedProperty { property: text() }
            }
            PackedKind::Pattern(pattern) => ValidationErrorKind::PatternMismatch {
                pattern: Arc::clone(pattern),
                value: text(),
            },
            PackedKind::Format(format) => ValidationErrorKind::InvalidFormat {
                format: (*format).to_string(),
                value: Value::String(text()),
            },
            PackedKind::Enum(allowed) => ValidationErrorKind::NotInEnum {
                invalid_value: text(),
                allowed: Arc::clone(allowed),
            },
            PackedKind::Const(expected) => ValidationErrorKind::NotConst {
                expected: Arc::clone(expected),
                actual: text(),
            },
            PackedKind::DuplicateItems => ValidationErrorKind::DuplicateArrayItems {
                duplicate_value: text(),
            },
        }
    }
}
