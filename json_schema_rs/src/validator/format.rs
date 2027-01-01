//! Checkers for the `format` keyword's string formats.
//!
//! Each checker takes the instance string and answers whether it is a member of the format's
//! syntax. Formats apply only to strings; callers skip every other instance type. Checkers are
//! hand-written, allocation-free scanners wherever the grammar allows (`regex` compiles the
//! pattern; `uri`, `uri-reference`, `iri` and `iri-reference` use `fluent-uri`'s RFC 3986 /
//! RFC 3987 parsers, which borrow the input).

mod idna_table;
mod nfc_table;
mod uts46_table;

use super::ecma_regex;
use crate::json_schema::dialect::Dialect;

use idna_table::{
    BIDI_AN, BIDI_EN, BIDI_L, BIDI_MASK, BIDI_NEUTRAL, BIDI_NSM, BIDI_RTL, GREEK, HEBREW,
    IDNA_VALID, JOIN_DUAL, JOIN_LEFT, JOIN_RIGHT, JOIN_TRANSPARENT, KANA_HAN, MARK, VIRAMA,
};
use nfc_table::{
    COMBINING_CLASS, COMPOSITION, DECOMPOSITION, DECOMPOSITION_POOL, MAX_DECOMPOSITION,
    NFC_QUICK_CHECK_NOT_YES,
};
use uts46_table::{MAPPING_POOL, UTS46_MAPPING, Uts46};

/// A `format` this library checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Format {
    /// RFC 3339 `date-time`.
    DateTime,
    /// RFC 3339 `full-date`.
    Date,
    /// RFC 3339 `full-time`.
    Time,
    /// `time` of drafts 0 to 3: `hh:mm:ss`, without an offset.
    LocalTime,
    /// `color` of draft 3: a CSS 2.1 color.
    Color,
    /// RFC 3339 Appendix A `duration`.
    Duration,
    /// RFC 5321 `Mailbox`.
    Email,
    /// RFC 6531 `Mailbox`.
    IdnEmail,
    /// RFC 1123 host name; `xn--` labels must be IDNA2008 A-labels.
    Hostname,
    /// IDNA2008 (RFC 5890 - 5892) internationalised host name.
    IdnHostname,
    /// RFC 2673 dotted-quad IPv4 address.
    Ipv4,
    /// RFC 4291 IPv6 address.
    Ipv6,
    /// RFC 3986 URI.
    Uri,
    /// RFC 3986 URI reference.
    UriReference,
    /// RFC 3987 IRI.
    Iri,
    /// RFC 3987 IRI reference.
    IriReference,
    /// RFC 6570 URI template.
    UriTemplate,
    /// RFC 6901 JSON Pointer.
    JsonPointer,
    /// Relative JSON Pointer.
    RelativeJsonPointer,
    /// ECMA-262 regular expression.
    Regex,
    /// RFC 4122 UUID.
    Uuid,
}

impl Format {
    /// The format named `name`, or `None` for a format this library does not check.
    pub(crate) fn from_name(name: &str) -> Option<Format> {
        let format: Format = match name {
            "date-time" => Format::DateTime,
            "date" => Format::Date,
            "time" => Format::Time,
            "duration" => Format::Duration,
            "email" => Format::Email,
            "idn-email" => Format::IdnEmail,
            "hostname" => Format::Hostname,
            "idn-hostname" => Format::IdnHostname,
            "ipv4" => Format::Ipv4,
            "ipv6" => Format::Ipv6,
            "uri" => Format::Uri,
            // `uriref` is draft 5's name.
            "uri-reference" | "uriref" => Format::UriReference,
            "iri" => Format::Iri,
            "iri-reference" => Format::IriReference,
            "uri-template" => Format::UriTemplate,
            "json-pointer" => Format::JsonPointer,
            "relative-json-pointer" => Format::RelativeJsonPointer,
            "regex" => Format::Regex,
            "uuid" => Format::Uuid,
            _ => return None,
        };
        Some(format)
    }

    /// The check of the format `name` in `dialect`: `None` when its draft does not define `name`
    /// ([`Dialect::defines_format`]), or does not say what to check.
    pub(crate) fn in_dialect(name: &str, dialect: Dialect) -> Option<Format> {
        if !dialect.defines_format(name) {
            None
        } else if dialect.draft3_forms() {
            Format::from_early_name(name, dialect)
        } else {
            Format::from_name(name)
        }
    }

    /// The format drafts 0 to 3 name `name`: some have a name or a meaning of their own there.
    fn from_early_name(name: &str, dialect: Dialect) -> Option<Format> {
        match name {
            // Drafts 0 to 2 name no CSS version, so any version's color is one.
            "color" if dialect.before_draft3() => None,
            "color" => Some(Format::Color),
            "host-name" => Some(Format::Hostname),
            "ip-address" => Some(Format::Ipv4),
            "time" => Some(Format::LocalTime),
            name => Format::from_name(name),
        }
    }

    /// The format's name as written in a schema.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Format::DateTime => "date-time",
            Format::Date => "date",
            Format::Time | Format::LocalTime => "time",
            Format::Color => "color",
            Format::Duration => "duration",
            Format::Email => "email",
            Format::IdnEmail => "idn-email",
            Format::Hostname => "hostname",
            Format::IdnHostname => "idn-hostname",
            Format::Ipv4 => "ipv4",
            Format::Ipv6 => "ipv6",
            Format::Uri => "uri",
            Format::UriReference => "uri-reference",
            Format::Iri => "iri",
            Format::IriReference => "iri-reference",
            Format::UriTemplate => "uri-template",
            Format::JsonPointer => "json-pointer",
            Format::RelativeJsonPointer => "relative-json-pointer",
            Format::Regex => "regex",
            Format::Uuid => "uuid",
        }
    }

    /// Whether `value` is a member of this format.
    pub(crate) fn is_valid(self, value: &str) -> bool {
        match self {
            Format::DateTime => is_valid_date_time(value.as_bytes()),
            Format::Date => is_valid_date(value.as_bytes()),
            Format::Time => is_valid_time(value.as_bytes()),
            Format::LocalTime => is_valid_local_time(value.as_bytes()),
            Format::Color => is_valid_color(value),
            Format::Duration => is_valid_duration(value.as_bytes()),
            Format::Email => is_valid_email(value, false),
            Format::IdnEmail => is_valid_email(value, true),
            Format::Hostname => is_valid_hostname(value),
            Format::IdnHostname => is_valid_idn_hostname(value),
            Format::Ipv4 => is_valid_ipv4(value.as_bytes()),
            Format::Ipv6 => is_valid_ipv6(value.as_bytes()),
            Format::Uri => fluent_uri::Uri::parse(value).is_ok(),
            Format::UriReference => fluent_uri::UriRef::parse(value).is_ok(),
            Format::Iri => fluent_uri::Iri::parse(value).is_ok(),
            Format::IriReference => fluent_uri::IriRef::parse(value).is_ok(),
            Format::UriTemplate => is_valid_uri_template(value),
            Format::JsonPointer => is_valid_json_pointer(value.as_bytes()),
            Format::RelativeJsonPointer => is_valid_relative_json_pointer(value.as_bytes()),
            Format::Regex => ecma_regex::is_valid(value),
            Format::Uuid => is_valid_uuid(value.as_bytes()),
        }
    }
}

// --- Colors (CSS 2.1) ---------------------------------------------------------------------------

/// The color keywords of CSS 2.1 §4.3.6, then the system colors of §18.2.
const COLOR_KEYWORDS: [&str; 45] = [
    "aqua",
    "black",
    "blue",
    "fuchsia",
    "gray",
    "green",
    "lime",
    "maroon",
    "navy",
    "olive",
    "orange",
    "purple",
    "red",
    "silver",
    "teal",
    "white",
    "yellow",
    "ActiveBorder",
    "ActiveCaption",
    "AppWorkspace",
    "Background",
    "ButtonFace",
    "ButtonHighlight",
    "ButtonShadow",
    "ButtonText",
    "CaptionText",
    "GrayText",
    "Highlight",
    "HighlightText",
    "InactiveBorder",
    "InactiveCaption",
    "InactiveCaptionText",
    "InfoBackground",
    "InfoText",
    "Menu",
    "MenuText",
    "Scrollbar",
    "ThreeDDarkShadow",
    "ThreeDFace",
    "ThreeDHighlight",
    "ThreeDLightShadow",
    "ThreeDShadow",
    "Window",
    "WindowFrame",
    "WindowText",
];

/// A CSS 2.1 `<color>` (§4.3.6): a keyword, `#rgb`, `#rrggbb`, or `rgb()` of three integers or
/// three percentages. Case-insensitive, as CSS is (§4.1.3).
fn is_valid_color(value: &str) -> bool {
    if let Some(digits) = value.strip_prefix('#') {
        return matches!(digits.len(), 3 | 6) && digits.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let channels: Option<&str> = value
        .split_at_checked(4)
        .filter(|(function, _)| function.eq_ignore_ascii_case("rgb("))
        .and_then(|(_, rest)| rest.strip_suffix(')'));
    let Some(channels) = channels else {
        return COLOR_KEYWORDS
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(value));
    };
    let mut count: usize = 0;
    let mut percentages: usize = 0;
    for channel in channels.split(',') {
        let channel: &str =
            channel.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{c}'));
        let percentage: Option<&str> = channel.strip_suffix('%');
        let number: &str = percentage.unwrap_or(channel);
        let number: &str = number.strip_prefix(['+', '-']).unwrap_or(number);
        // Only a percentage may have a fraction (§4.3.1, §4.3.3).
        let digits: &str = match number.split_once('.') {
            Some((whole, fraction))
                if percentage.is_some() && whole.bytes().all(|b| b.is_ascii_digit()) =>
            {
                fraction
            }
            _ => number,
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
        percentages += usize::from(percentage.is_some());
    }
    count == 3 && matches!(percentages, 0 | 3)
}

// --- Dates and times (RFC 3339) -----------------------------------------------------------------

/// The two ASCII digits at `bytes[at..at + 2]` as a number.
fn two_digits(bytes: &[u8], at: usize) -> Option<u32> {
    let tens: u8 = *bytes.get(at)?;
    let ones: u8 = *bytes.get(at + 1)?;
    if tens.is_ascii_digit() && ones.is_ascii_digit() {
        Some(u32::from(tens - b'0') * 10 + u32::from(ones - b'0'))
    } else {
        None
    }
}

/// RFC 3339 `full-date`: `YYYY-MM-DD` naming a day that exists (leap years included).
fn is_valid_date(bytes: &[u8]) -> bool {
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(century), Some(year_of_century), Some(month), Some(day)) = (
        two_digits(bytes, 0),
        two_digits(bytes, 2),
        two_digits(bytes, 5),
        two_digits(bytes, 8),
    ) else {
        return false;
    };
    let year: u32 = century * 100 + year_of_century;
    let leap: bool =
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days_in_month: u32 = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days_in_month).contains(&day)
}

/// RFC 3339 `full-time`: `HH:MM:SS[.frac]` followed by `Z` or `±HH:MM` (both required, `Z`
/// case-insensitive). Second 60 is a leap second, valid only when the time in UTC is 23:59:60.
fn is_valid_time(bytes: &[u8]) -> bool {
    if bytes.get(2) != Some(&b':') || bytes.get(5) != Some(&b':') {
        return false;
    }
    let (Some(hour), Some(minute), Some(second)) = (
        two_digits(bytes, 0),
        two_digits(bytes, 3),
        two_digits(bytes, 6),
    ) else {
        return false;
    };
    let mut at: usize = 8;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let digits_start: usize = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == digits_start {
            return false;
        }
    }
    // Offset in minutes east of UTC.
    let offset: i32 = match bytes.get(at) {
        Some(b'Z' | b'z') if bytes.len() == at + 1 => 0,
        Some(&sign @ (b'+' | b'-')) if bytes.len() == at + 6 && bytes[at + 3] == b':' => {
            let (Some(offset_hour), Some(offset_minute)) =
                (two_digits(bytes, at + 1), two_digits(bytes, at + 4))
            else {
                return false;
            };
            if offset_hour > 23 || offset_minute > 59 {
                return false;
            }
            let magnitude: i32 = i32::try_from(offset_hour * 60 + offset_minute).unwrap_or(0);
            if sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return false,
    };
    if hour > 23 || minute > 59 || second > 60 {
        return false;
    }
    if second == 60 {
        let local: i32 = i32::try_from(hour * 60 + minute).unwrap_or(0);
        return (local - offset).rem_euclid(24 * 60) == 23 * 60 + 59;
    }
    true
}

/// `hh:mm:ss`. Second 60 is valid in every minute: the time names no zone, and a leap second ends
/// any minute in some zone.
fn is_valid_local_time(bytes: &[u8]) -> bool {
    bytes.len() == 8
        && bytes[2] == b':'
        && bytes[5] == b':'
        && matches!(
            (
                two_digits(bytes, 0),
                two_digits(bytes, 3),
                two_digits(bytes, 6)
            ),
            (Some(0..=23), Some(0..=59), Some(0..=60))
        )
}

/// RFC 3339 `date-time`: `full-date` `T` `full-time`, `T` case-insensitive.
fn is_valid_date_time(bytes: &[u8]) -> bool {
    bytes.len() > 11
        && matches!(bytes[10], b'T' | b't')
        && is_valid_date(&bytes[..10])
        && is_valid_time(&bytes[11..])
}

/// RFC 3339 Appendix A `duration`: `P` then a date part (`Y [M [D]]` as a contiguous run, e.g.
/// `P1Y2M`, `P2M3D`), an optional time part `T` (`H [M [S]]` likewise), or a lone week count
/// `PnW`. At least one element is required, and a `T` must be followed by one.
fn is_valid_duration(bytes: &[u8]) -> bool {
    let Some(rest) = bytes.strip_prefix(b"P") else {
        return false;
    };
    let (date, time): (&[u8], Option<&[u8]>) = match rest.iter().position(|&byte| byte == b'T') {
        Some(separator) => (&rest[..separator], Some(&rest[separator + 1..])),
        None => (rest, None),
    };
    if let Some(weeks) = date.strip_suffix(b"W") {
        return time.is_none() && !weeks.is_empty() && weeks.iter().all(u8::is_ascii_digit);
    }
    if !duration_elements_in_order(date, *b"YMD") {
        return false;
    }
    match time {
        None => !date.is_empty(),
        Some(time) => !time.is_empty() && duration_elements_in_order(time, *b"HMS"),
    }
}

/// Whether `bytes` is a sequence of `1*DIGIT unit` elements whose units form a contiguous run of
/// `units` in order (`Y`, `YM`, `YMD`, `M`, `MD` or `D` for the date part). Empty input is a run
/// of no elements.
fn duration_elements_in_order(bytes: &[u8], units: [u8; 3]) -> bool {
    let mut at: usize = 0;
    let mut expected: Option<usize> = None;
    while at < bytes.len() {
        let digits_start: usize = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        if at == digits_start || at == bytes.len() {
            return false;
        }
        let Some(unit) = units.iter().position(|&unit| unit == bytes[at]) else {
            return false;
        };
        if expected.is_some_and(|expected| expected != unit) {
            return false;
        }
        expected = Some(unit + 1);
        at += 1;
    }
    true
}

// --- Email (RFC 5321 / RFC 6531) ----------------------------------------------------------------

/// RFC 5322 `atext`.
fn is_atext(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~".contains(&byte)
}

/// RFC 5321 `Mailbox`: a dot-atom or quoted-string local part, `@`, and a domain that is a host
/// name or an address literal (`[192.0.2.1]`, `[IPv6:2001:db8::1]`). With `international`
/// (RFC 6531), the local part also admits non-ASCII characters and the domain is an
/// `idn-hostname`.
fn is_valid_email(value: &str, international: bool) -> bool {
    let bytes: &[u8] = value.as_bytes();
    let at_sign: usize = if bytes.first() == Some(&b'"') {
        let mut at: usize = 1;
        loop {
            match bytes.get(at) {
                None => return false,
                Some(b'"') => break,
                Some(b'\\') => {
                    let escaped_ok: bool = bytes.get(at + 1).is_some_and(|&byte| {
                        (0x20..=0x7E).contains(&byte) || (international && byte >= 0x80)
                    });
                    if !escaped_ok {
                        return false;
                    }
                    at += 2;
                }
                Some(&byte) => {
                    let qtext: bool = matches!(byte, 0x20..=0x21 | 0x23..=0x5B | 0x5D..=0x7E)
                        || (international && byte >= 0x80);
                    if !qtext {
                        return false;
                    }
                    at += 1;
                }
            }
        }
        at + 1
    } else {
        let Some(at_sign) = bytes.iter().position(|&byte| byte == b'@') else {
            return false;
        };
        let local: &[u8] = &bytes[..at_sign];
        let dot_atom: bool = !local.is_empty()
            && local[0] != b'.'
            && local[local.len() - 1] != b'.'
            && !local.windows(2).any(|pair| pair == b"..")
            && local
                .iter()
                .all(|&byte| byte == b'.' || is_atext(byte) || (international && byte >= 0x80));
        if !dot_atom {
            return false;
        }
        at_sign
    };
    if bytes.get(at_sign) != Some(&b'@') {
        return false;
    }
    let domain: &str = &value[at_sign + 1..];
    if let Some(literal) = domain
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        let literal: &[u8] = literal.as_bytes();
        return match literal.get(..5) {
            Some(tag) if tag.eq_ignore_ascii_case(b"IPv6:") => is_valid_ipv6(&literal[5..]),
            _ => is_valid_ipv4(literal),
        };
    }
    if international {
        is_valid_idn_hostname(domain)
    } else {
        is_valid_hostname(domain)
    }
}

// --- Host names (RFC 1123, IDNA2008, UTS 46) ----------------------------------------------------

/// Longest host name in its ASCII form.
const MAX_HOSTNAME_LEN: usize = 253;
/// Longest label in its ASCII form.
const MAX_LABEL_LEN: usize = 63;
/// The ACE prefix that starts every A-label.
const ACE_PREFIX: &[u8] = b"xn--";
/// Longest Punycode part of an A-label.
const MAX_PUNYCODE_LEN: usize = MAX_LABEL_LEN - ACE_PREFIX.len();
/// Most code points a label holds between the UTS 46 mapping and NFC: every code point of the
/// normalised label costs at least one character of its ASCII form and decomposes canonically
/// to at most [`MAX_DECOMPOSITION`] code points, so a longer canonical decomposition can never
/// fit 63 characters.
const LABEL_BUFFER_LEN: usize = MAX_LABEL_LEN * MAX_DECOMPOSITION;

/// One valid label's ASCII length and its RFC 5893 section 1.4 / section 2 facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Label {
    ascii_len: usize,
    /// It contains a code point of `Bidi_Class` R, AL or AN.
    right_to_left: bool,
    /// It satisfies the six conditions of the Bidi rule.
    satisfies_bidi_rule: bool,
}

/// The labels of a host name seen so far.
#[derive(Debug, Default)]
struct HostName {
    ascii_len: usize,
    labels: usize,
    has_right_to_left_label: bool,
    every_label_satisfies_bidi_rule: bool,
}

impl HostName {
    fn new() -> HostName {
        HostName {
            every_label_satisfies_bidi_rule: true,
            ..HostName::default()
        }
    }

    /// Adds a label; `false` once the name is longer than 253 characters.
    fn push(&mut self, label: Label) -> bool {
        self.ascii_len += label.ascii_len + usize::from(self.labels != 0);
        self.labels += 1;
        self.has_right_to_left_label |= label.right_to_left;
        self.every_label_satisfies_bidi_rule &= label.satisfies_bidi_rule;
        self.ascii_len <= MAX_HOSTNAME_LEN
    }

    /// RFC 5893 section 2: in a Bidi domain name (one with a right-to-left label), every label
    /// satisfies the Bidi rule.
    fn is_valid(&self) -> bool {
        self.labels != 0 && (!self.has_right_to_left_label || self.every_label_satisfies_bidi_rule)
    }
}

/// RFC 1123 host name: dot-separated labels of 1 - 63 letters, digits and hyphens, neither
/// starting nor ending with a hyphen, at most 253 characters in all. A label starting `xn--`
/// (any case) must be an IDNA2008 A-label, and a name with a right-to-left A-label must satisfy
/// the RFC 5893 Bidi rule.
fn is_valid_hostname(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_HOSTNAME_LEN {
        return false;
    }
    let mut host_name: HostName = HostName::new();
    for label in value.split('.') {
        let Some(label) = ascii_label(label.as_bytes(), false) else {
            return false;
        };
        host_name.push(label);
    }
    host_name.is_valid()
}

/// One ASCII host name label (see [`is_valid_hostname`]). With `idn`, a label with hyphens in
/// both the third and fourth positions must be an A-label (RFC 5890 section 2.3.1: other
/// "R-LDH" labels are reserved; UTS 46 `CheckHyphens`).
fn ascii_label(label: &[u8], idn: bool) -> Option<Label> {
    let shape_ok: bool = !label.is_empty()
        && label.len() <= MAX_LABEL_LEN
        && label[0] != b'-'
        && label[label.len() - 1] != b'-'
        && label
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if !shape_ok {
        return None;
    }
    let mut lowercase: [u8; MAX_LABEL_LEN] = [0; MAX_LABEL_LEN];
    let lowercase: &mut [u8] = &mut lowercase[..label.len()];
    lowercase.copy_from_slice(label);
    lowercase.make_ascii_lowercase();
    if let Some(encoded) = lowercase.strip_prefix(ACE_PREFIX) {
        return a_label(encoded);
    }
    if idn && lowercase.get(2..4) == Some(&b"--"[..]) {
        return None;
    }
    // An LDH label is left-to-right: letters are L, digits EN and the hyphen ES, and it ends in
    // a letter or digit, so only the first-character condition can fail.
    Some(Label {
        ascii_len: label.len(),
        right_to_left: false,
        satisfies_bidi_rule: label[0].is_ascii_alphabetic(),
    })
}

/// RFC 5891 section 5.3: the lowercase Punycode after an `xn--` prefix decodes to a U-label
/// with at least one non-ASCII code point (section 5.4 and UTS 46 section 4.1, including NFC)
/// and encodes back to exactly itself.
fn a_label(encoded: &[u8]) -> Option<Label> {
    let mut decoded: [char; MAX_LABEL_LEN] = ['\0'; MAX_LABEL_LEN];
    let len: usize = punycode_decode(encoded, &mut decoded)?;
    let decoded: &[char] = &decoded[..len];
    let valid: bool = decoded.iter().any(|character| !character.is_ascii())
        && is_valid_u_label(decoded)
        && is_nfc(decoded);
    if !valid {
        return None;
    }
    let mut reencoded: [u8; MAX_PUNYCODE_LEN] = [0; MAX_PUNYCODE_LEN];
    let reencoded_len: usize = punycode_encode(decoded, &mut reencoded)?;
    if reencoded[..reencoded_len] != *encoded {
        return None;
    }
    Some(Label {
        ascii_len: ACE_PREFIX.len() + encoded.len(),
        right_to_left: is_right_to_left(decoded),
        satisfies_bidi_rule: satisfies_bidi_rule(decoded),
    })
}

/// Internationalised host name: IDNA2008 with the UTS 46 mapping (the JSON Schema format
/// registry's definition). UTS 46 section 4 processing (Nontransitional, `UseSTD3ASCIIRules`,
/// `CheckHyphens`, `CheckBidi`, `CheckJoiners`, `VerifyDnsLength`): map each code point
/// (section 5; `ignored` ones vanish, and `.` or its mapped forms such as U+3002 separate
/// labels), normalise each label to NFC, then check each: an ASCII label as in
/// [`is_valid_hostname`], any other as a U-label (RFC 5891 section 5.4, RFC 5892) whose A-label
/// fits 63 characters. The ASCII form of the whole name is at most 253 characters, and a Bidi
/// domain name satisfies the RFC 5893 rule in every label.
fn is_valid_idn_hostname(value: &str) -> bool {
    let mut host_name: HostName = HostName::new();
    let mut label: [char; LABEL_BUFFER_LEN] = ['\0'; LABEL_BUFFER_LEN];
    let mut len: usize = 0;
    for character in value.chars() {
        let single: [char; 1];
        let mapped: &[char] = match uts46_mapping(character) {
            Uts46Mapping::Keep(mapped) => {
                single = [mapped];
                &single
            }
            Uts46Mapping::Pool(mapped) => mapped,
        };
        for &mapped in mapped {
            if mapped == '.' {
                let pushed: bool =
                    idn_label(&mut label, len).is_some_and(|finished| host_name.push(finished));
                if !pushed {
                    return false;
                }
                len = 0;
            } else {
                let Some(slot) = label.get_mut(len) else {
                    return false;
                };
                *slot = mapped;
                len += 1;
            }
        }
    }
    idn_label(&mut label, len).is_some_and(|finished| host_name.push(finished))
        && host_name.is_valid()
}

/// One mapped label of an internationalised host name (see [`is_valid_idn_hostname`]),
/// normalised to NFC in place.
fn idn_label(label: &mut [char; LABEL_BUFFER_LEN], len: usize) -> Option<Label> {
    let len: usize = if is_nfc_quick(&label[..len]) {
        len
    } else {
        nfc_in_place(label, len)?
    };
    let label: &[char] = &label[..len];
    if label.iter().all(char::is_ascii) {
        let mut bytes: [u8; MAX_LABEL_LEN] = [0; MAX_LABEL_LEN];
        let bytes: &mut [u8] = bytes.get_mut(..label.len())?;
        for (byte, &character) in bytes.iter_mut().zip(label) {
            *byte = u8::try_from(character).ok()?;
        }
        return ascii_label(bytes, true);
    }
    if !is_valid_u_label(label) {
        return None;
    }
    let mut encoded: [u8; MAX_PUNYCODE_LEN] = [0; MAX_PUNYCODE_LEN];
    let encoded_len: usize = punycode_encode(label, &mut encoded)?;
    Some(Label {
        ascii_len: ACE_PREFIX.len() + encoded_len,
        right_to_left: is_right_to_left(label),
        satisfies_bidi_rule: satisfies_bidi_rule(label),
    })
}

/// A code point after the UTS 46 mapping step.
enum Uts46Mapping {
    /// One code point (itself, or the one it maps to).
    Keep(char),
    /// Zero (`ignored`) or several code points.
    Pool(&'static [char]),
}

/// UTS 46 section 5: what `character` maps to. `disallowed` code points stay unchanged (the
/// IDNA2008 table rejects them), as do `valid` and `deviation` ones (Nontransitional
/// processing keeps U+00DF, U+03C2, U+200C and U+200D).
fn uts46_mapping(character: char) -> Uts46Mapping {
    if character.is_ascii() {
        return Uts46Mapping::Keep(character.to_ascii_lowercase());
    }
    let code_point: u32 = u32::from(character);
    let index: usize = UTS46_MAPPING.partition_point(|&(first, _, _)| first <= code_point);
    let Some(&(first, last, mapping)) = index.checked_sub(1).and_then(|row| UTS46_MAPPING.get(row))
    else {
        return Uts46Mapping::Keep(character);
    };
    if code_point > last {
        return Uts46Mapping::Keep(character);
    }
    let offset: i32 = match mapping {
        Uts46::Offset(offset) => offset,
        Uts46::Alternate(offset) if (code_point - first).is_multiple_of(2) => offset,
        Uts46::Alternate(_) => 0,
        Uts46::Pool(start, len) => {
            let start: usize = usize::from(start);
            return Uts46Mapping::Pool(&MAPPING_POOL[start..start + usize::from(len)]);
        }
    };
    let mapped: Option<char> = code_point
        .checked_add_signed(offset)
        .and_then(char::from_u32);
    Uts46Mapping::Keep(mapped.unwrap_or(character))
}

/// The IDNA2008 table flags of a non-ASCII code point, or `None` when it is `DISALLOWED` or
/// `UNASSIGNED`.
fn idna_flags(character: char) -> Option<u16> {
    let code_point: u32 = u32::from(character);
    let index: usize = IDNA_VALID.partition_point(|&(first, _, _)| first <= code_point);
    let &(_, last, flags) = IDNA_VALID.get(index.checked_sub(1)?)?;
    (code_point <= last).then_some(flags)
}

/// Whether `character` is non-ASCII and has all of `flags`.
fn has_flags(character: char, flags: u16) -> bool {
    !character.is_ascii() && idna_flags(character).is_some_and(|found| found & flags != 0)
}

/// RFC 5891 section 4.2.3 / RFC 5892 U-label: every code point `PVALID` (ASCII letters in either
/// case, digits, hyphen, or a table entry) or `CONTEXTJ` / `CONTEXTO` with its Appendix A rule
/// satisfied; no hyphen first, last, or in both the third and fourth positions; no combining
/// mark first.
fn is_valid_u_label(label: &[char]) -> bool {
    let (Some(&first), Some(&last)) = (label.first(), label.last()) else {
        return false;
    };
    if first == '-' || last == '-' || (label.len() >= 4 && label[2] == '-' && label[3] == '-') {
        return false;
    }
    if has_flags(first, MARK) {
        return false;
    }
    let mut has_katakana_middle_dot: bool = false;
    let mut has_kana_han: bool = false;
    let mut has_arabic_indic_digit: bool = false;
    let mut has_extended_arabic_indic_digit: bool = false;
    for (index, &character) in label.iter().enumerate() {
        if character.is_ascii() {
            if !(character.is_ascii_alphanumeric() || character == '-') {
                return false;
            }
            continue;
        }
        let Some(flags) = idna_flags(character) else {
            return false;
        };
        let previous: Option<char> = index.checked_sub(1).map(|previous| label[previous]);
        let next: Option<char> = label.get(index + 1).copied();
        let previous_is_virama: bool = previous.is_some_and(|previous| has_flags(previous, VIRAMA));
        let context_ok: bool = match character {
            // ZERO WIDTH NON-JOINER
            '\u{200C}' => previous_is_virama || zero_width_non_joiner_joins(label, index),
            // ZERO WIDTH JOINER
            '\u{200D}' => previous_is_virama,
            // MIDDLE DOT
            '\u{00B7}' => previous == Some('l') && next == Some('l'),
            // GREEK LOWER NUMERAL SIGN (KERAIA)
            '\u{0375}' => next.is_some_and(|next| has_flags(next, GREEK)),
            // HEBREW PUNCTUATION GERESH / GERSHAYIM
            '\u{05F3}' | '\u{05F4}' => previous.is_some_and(|previous| has_flags(previous, HEBREW)),
            // KATAKANA MIDDLE DOT
            '\u{30FB}' => {
                has_katakana_middle_dot = true;
                true
            }
            '\u{0660}'..='\u{0669}' => {
                has_arabic_indic_digit = true;
                true
            }
            '\u{06F0}'..='\u{06F9}' => {
                has_extended_arabic_indic_digit = true;
                true
            }
            _ => true,
        };
        if !context_ok {
            return false;
        }
        has_kana_han |= flags & KANA_HAN != 0;
    }
    (!has_katakana_middle_dot || has_kana_han)
        && !(has_arabic_indic_digit && has_extended_arabic_indic_digit)
}

/// RFC 5892 Appendix A.1 regular expression for the ZERO WIDTH NON-JOINER at `index`:
/// `(Joining_Type:{L,D})(Joining_Type:T)* ZWNJ (Joining_Type:T)*(Joining_Type:{R,D})`.
fn zero_width_non_joiner_joins(label: &[char], index: usize) -> bool {
    let before: Option<&char> = label[..index]
        .iter()
        .rev()
        .find(|&&character| !has_flags(character, JOIN_TRANSPARENT));
    let after: Option<&char> = label[index + 1..]
        .iter()
        .find(|&&character| !has_flags(character, JOIN_TRANSPARENT));
    before.is_some_and(|&before| has_flags(before, JOIN_LEFT | JOIN_DUAL))
        && after.is_some_and(|&after| has_flags(after, JOIN_RIGHT | JOIN_DUAL))
}

// --- Bidi rule (RFC 5893) -----------------------------------------------------------------------

/// The `Bidi_Class` group ([`BIDI_MASK`] bits) of a code point of a valid label.
fn bidi_class(character: char) -> u16 {
    if character.is_ascii_alphabetic() {
        BIDI_L
    } else if character.is_ascii_digit() {
        BIDI_EN
    } else if character.is_ascii() {
        BIDI_NEUTRAL
    } else {
        idna_flags(character).map_or(BIDI_NEUTRAL, |flags| flags & BIDI_MASK)
    }
}

/// RFC 5893 section 1.4 RTL label: it contains a code point of `Bidi_Class` R, AL or AN.
fn is_right_to_left(label: &[char]) -> bool {
    label
        .iter()
        .any(|&character| matches!(bidi_class(character), BIDI_RTL | BIDI_AN))
}

/// RFC 5893 section 2, conditions 1 - 6. The first code point is L (a left-to-right label) or
/// R / AL (a right-to-left one). A right-to-left label holds no L, ends (ignoring trailing NSM)
/// in R, AL, EN or AN, and does not mix EN and AN; a left-to-right label holds no R, AL or AN
/// and ends (ignoring trailing NSM) in L or EN. Valid labels hold no other class.
fn satisfies_bidi_rule(label: &[char]) -> bool {
    let Some(&first) = label.first() else {
        return false;
    };
    let right_to_left: bool = match bidi_class(first) {
        BIDI_L => false,
        BIDI_RTL => true,
        _ => return false,
    };
    let mut has_european_number: bool = false;
    let mut has_arabic_number: bool = false;
    let mut last: u16 = BIDI_NSM;
    for &character in label {
        let class: u16 = bidi_class(character);
        let allowed: bool = if right_to_left {
            class != BIDI_L
        } else {
            !matches!(class, BIDI_RTL | BIDI_AN)
        };
        if !allowed {
            return false;
        }
        has_european_number |= class == BIDI_EN;
        has_arabic_number |= class == BIDI_AN;
        if class != BIDI_NSM {
            last = class;
        }
    }
    if right_to_left {
        matches!(last, BIDI_RTL | BIDI_EN | BIDI_AN) && !(has_european_number && has_arabic_number)
    } else {
        matches!(last, BIDI_L | BIDI_EN)
    }
}

// --- Normalization Form C (UAX 15) --------------------------------------------------------------

const HANGUL_S_BASE: u32 = 0xAC00;
const HANGUL_L_BASE: u32 = 0x1100;
const HANGUL_V_BASE: u32 = 0x1161;
const HANGUL_T_BASE: u32 = 0x11A7;
const HANGUL_L_COUNT: u32 = 19;
const HANGUL_V_COUNT: u32 = 21;
const HANGUL_T_COUNT: u32 = 28;
const HANGUL_N_COUNT: u32 = HANGUL_V_COUNT * HANGUL_T_COUNT;
const HANGUL_S_COUNT: u32 = HANGUL_L_COUNT * HANGUL_N_COUNT;

/// The `Canonical_Combining_Class` of `character`.
fn combining_class(character: char) -> u8 {
    if character.is_ascii() {
        return 0;
    }
    let code_point: u32 = u32::from(character);
    let index: usize = COMBINING_CLASS.partition_point(|&(first, _, _)| first <= code_point);
    match index
        .checked_sub(1)
        .and_then(|row| COMBINING_CLASS.get(row))
    {
        Some(&(_, last, class)) if code_point <= last => class,
        _ => 0,
    }
}

/// UAX 15 section 9 quick check: `true` when `label` is certainly NFC (every code point
/// `NFC_Quick_Check=Yes` and the combining classes in canonical order), `false` when it may not
/// be.
fn is_nfc_quick(label: &[char]) -> bool {
    let mut last_class: u8 = 0;
    for &character in label {
        if character.is_ascii() {
            last_class = 0;
            continue;
        }
        let class: u8 = combining_class(character);
        if class != 0 && last_class > class {
            return false;
        }
        let code_point: u32 = u32::from(character);
        let index: usize =
            NFC_QUICK_CHECK_NOT_YES.partition_point(|&(first, _)| first <= code_point);
        let not_yes: bool = index
            .checked_sub(1)
            .and_then(|row| NFC_QUICK_CHECK_NOT_YES.get(row))
            .is_some_and(|&(_, last)| code_point <= last);
        if not_yes {
            return false;
        }
        last_class = class;
    }
    true
}

/// Whether `label` (at most 63 code points) is in Normalization Form C.
fn is_nfc(label: &[char]) -> bool {
    if is_nfc_quick(label) {
        return true;
    }
    let mut buffer: [char; LABEL_BUFFER_LEN] = ['\0'; LABEL_BUFFER_LEN];
    let Some(input) = buffer.get_mut(..label.len()) else {
        return false;
    };
    input.copy_from_slice(label);
    nfc_in_place(&mut buffer, label.len()).is_some_and(|len| buffer[..len] == *label)
}

/// Normalises `label[..len]` to NFC in place (UAX 15 section 3: full canonical decomposition,
/// canonical ordering, canonical composition) and returns its new length, or `None` when the
/// decomposition exceeds the buffer (the label can then never fit 63 characters).
fn nfc_in_place(label: &mut [char; LABEL_BUFFER_LEN], len: usize) -> Option<usize> {
    let mut decomposed: [char; LABEL_BUFFER_LEN] = ['\0'; LABEL_BUFFER_LEN];
    let mut classes: [u8; LABEL_BUFFER_LEN] = [0; LABEL_BUFFER_LEN];
    let mut decomposed_len: usize = 0;
    for &character in &label[..len] {
        let mut scratch: [char; 3] = ['\0'; 3];
        let parts: &[char] = canonical_decomposition(character, &mut scratch);
        for &part in parts {
            *decomposed.get_mut(decomposed_len)? = part;
            classes[decomposed_len] = combining_class(part);
            // Canonical ordering: a mark moves before every preceding mark of a higher class.
            let mut at: usize = decomposed_len;
            while at > 0 && classes[at] != 0 && classes[at - 1] > classes[at] {
                decomposed.swap(at - 1, at);
                classes.swap(at - 1, at);
                at -= 1;
            }
            decomposed_len += 1;
        }
    }
    let mut composed_len: usize = 0;
    let mut starter: Option<usize> = None;
    // The class of the last code point kept since the starter, or `None` right after it.
    let mut last_class: Option<u8> = None;
    for index in 0..decomposed_len {
        let character: char = decomposed[index];
        let class: u8 = classes[index];
        if let Some(starter) = starter
            && last_class.is_none_or(|last_class| last_class < class)
            && let Some(composite) = compose(label[starter], character)
        {
            label[starter] = composite;
            continue;
        }
        if class == 0 {
            starter = Some(composed_len);
            last_class = None;
        } else {
            last_class = Some(class);
        }
        label[composed_len] = character;
        composed_len += 1;
    }
    Some(composed_len)
}

/// The full canonical decomposition of `character`; a code point that is its own decomposition
/// or a Hangul syllable is written to `scratch`.
fn canonical_decomposition(character: char, scratch: &mut [char; 3]) -> &[char] {
    let code_point: u32 = u32::from(character);
    if let Some(syllable) = code_point
        .checked_sub(HANGUL_S_BASE)
        .filter(|&syllable| syllable < HANGUL_S_COUNT)
    {
        let parts: [u32; 3] = [
            HANGUL_L_BASE + syllable / HANGUL_N_COUNT,
            HANGUL_V_BASE + (syllable % HANGUL_N_COUNT) / HANGUL_T_COUNT,
            HANGUL_T_BASE + syllable % HANGUL_T_COUNT,
        ];
        let len: usize = if parts[2] == HANGUL_T_BASE { 2 } else { 3 };
        for (slot, part) in scratch.iter_mut().zip(parts) {
            *slot = char::from_u32(part).unwrap_or(character);
        }
        return &scratch[..len];
    }
    if character.is_ascii() {
        scratch[0] = character;
        return &scratch[..1];
    }
    if let Ok(row) = DECOMPOSITION.binary_search_by_key(&code_point, |&(source, _, _)| source) {
        let (_, start, len) = DECOMPOSITION[row];
        let start: usize = usize::from(start);
        return &DECOMPOSITION_POOL[start..start + usize::from(len)];
    }
    scratch[0] = character;
    &scratch[..1]
}

/// The primary composite of `first` and `second`, if any.
fn compose(first: char, second: char) -> Option<char> {
    let (first, second): (u32, u32) = (u32::from(first), u32::from(second));
    if let (Some(l), Some(v)) = (
        first
            .checked_sub(HANGUL_L_BASE)
            .filter(|&l| l < HANGUL_L_COUNT),
        second
            .checked_sub(HANGUL_V_BASE)
            .filter(|&v| v < HANGUL_V_COUNT),
    ) {
        return char::from_u32(HANGUL_S_BASE + (l * HANGUL_V_COUNT + v) * HANGUL_T_COUNT);
    }
    let lv_syllable: bool = first
        .checked_sub(HANGUL_S_BASE)
        .is_some_and(|syllable| syllable < HANGUL_S_COUNT && syllable % HANGUL_T_COUNT == 0);
    let t: Option<u32> = second
        .checked_sub(HANGUL_T_BASE)
        .filter(|&t| (1..HANGUL_T_COUNT).contains(&t));
    if let (true, Some(t)) = (lv_syllable, t) {
        return char::from_u32(first + t);
    }
    let row: usize = COMPOSITION
        .binary_search_by_key(&(first, second), |&(a, b, _)| (a, b))
        .ok()?;
    char::from_u32(COMPOSITION[row].2)
}

// --- Punycode (RFC 3492) ------------------------------------------------------------------------

const PUNYCODE_BASE: u32 = 36;
const PUNYCODE_T_MIN: u32 = 1;
const PUNYCODE_T_MAX: u32 = 26;
const PUNYCODE_SKEW: u32 = 38;
const PUNYCODE_DAMP: u32 = 700;
const PUNYCODE_INITIAL_BIAS: u32 = 72;
const PUNYCODE_INITIAL_N: u32 = 0x80;

/// RFC 3492 section 6.1 bias adaptation.
fn punycode_adapt(delta: u32, points: u32, first_time: bool) -> u32 {
    let mut delta: u32 = if first_time {
        delta / PUNYCODE_DAMP
    } else {
        delta / 2
    };
    delta += delta / points;
    let mut k: u32 = 0;
    while delta > ((PUNYCODE_BASE - PUNYCODE_T_MIN) * PUNYCODE_T_MAX) / 2 {
        delta /= PUNYCODE_BASE - PUNYCODE_T_MIN;
        k += PUNYCODE_BASE;
    }
    k + (PUNYCODE_BASE - PUNYCODE_T_MIN + 1) * delta / (delta + PUNYCODE_SKEW)
}

/// The threshold `t` for the digit at position `k` (RFC 3492 section 6.2).
fn punycode_threshold(k: u32, bias: u32) -> u32 {
    k.saturating_sub(bias).clamp(PUNYCODE_T_MIN, PUNYCODE_T_MAX)
}

/// RFC 3492 section 5 digit value `digit` (below 36) as a lowercase basic code point.
fn punycode_digit(digit: u32) -> Option<u8> {
    let digit: u8 = u8::try_from(digit).ok()?;
    Some(if digit < 26 {
        b'a' + digit
    } else {
        b'0' + digit - 26
    })
}

/// RFC 3492 section 6.2 decoding into `output`; `None` on malformed input, overflow, a basic
/// code point encoded as a delta, or more code points than `output` holds.
fn punycode_decode(input: &[u8], output: &mut [char]) -> Option<usize> {
    let (basic, extended): (&[u8], &[u8]) = match input.iter().rposition(|&byte| byte == b'-') {
        Some(delimiter) => (&input[..delimiter], &input[delimiter + 1..]),
        None => (&[], input),
    };
    let mut len: usize = 0;
    for &byte in basic {
        if !byte.is_ascii() {
            return None;
        }
        *output.get_mut(len)? = char::from(byte);
        len += 1;
    }
    let mut n: u32 = PUNYCODE_INITIAL_N;
    let mut i: u32 = 0;
    let mut bias: u32 = PUNYCODE_INITIAL_BIAS;
    let mut at: usize = 0;
    while at < extended.len() {
        let old_i: u32 = i;
        let mut weight: u32 = 1;
        let mut k: u32 = PUNYCODE_BASE;
        loop {
            let byte: u8 = *extended.get(at)?;
            at += 1;
            let digit: u32 = match byte {
                b'a'..=b'z' => u32::from(byte - b'a'),
                b'A'..=b'Z' => u32::from(byte - b'A'),
                b'0'..=b'9' => u32::from(byte - b'0') + 26,
                _ => return None,
            };
            i = i.checked_add(digit.checked_mul(weight)?)?;
            let threshold: u32 = punycode_threshold(k, bias);
            if digit < threshold {
                break;
            }
            weight = weight.checked_mul(PUNYCODE_BASE - threshold)?;
            k += PUNYCODE_BASE;
        }
        let points: u32 = u32::try_from(len + 1).ok()?;
        bias = punycode_adapt(i - old_i, points, old_i == 0);
        n = n.checked_add(i / points)?;
        i %= points;
        if n < PUNYCODE_INITIAL_N {
            return None;
        }
        let character: char = char::from_u32(n)?;
        if len == output.len() {
            return None;
        }
        let position: usize = usize::try_from(i).ok()?;
        output.copy_within(position..len, position + 1);
        output[position] = character;
        len += 1;
        i += 1;
    }
    Some(len)
}

/// RFC 3492 section 6.3 encoding of `input` (without the `xn--` prefix) into `output`, in
/// lowercase; `None` on overflow or when it does not fit `output`.
fn punycode_encode(input: &[char], output: &mut [u8]) -> Option<usize> {
    // Every code point costs at least one output character.
    if input.len() > output.len() {
        return None;
    }
    let mut len: usize = 0;
    for &character in input {
        if character.is_ascii() {
            output[len] = u8::try_from(character).ok()?;
            len += 1;
        }
    }
    let basic_count: u32 = u32::try_from(len).ok()?;
    if len > 0 {
        *output.get_mut(len)? = b'-';
        len += 1;
    }
    let total: u32 = u32::try_from(input.len()).ok()?;
    let mut handled: u32 = basic_count;
    let mut n: u32 = PUNYCODE_INITIAL_N;
    let mut delta: u32 = 0;
    let mut bias: u32 = PUNYCODE_INITIAL_BIAS;
    while handled < total {
        let next: u32 = input
            .iter()
            .map(|&character| u32::from(character))
            .filter(|&code_point| code_point >= n)
            .min()?;
        delta = delta.checked_add((next - n).checked_mul(handled + 1)?)?;
        n = next;
        for &character in input {
            let code_point: u32 = u32::from(character);
            if code_point < n {
                delta = delta.checked_add(1)?;
            } else if code_point == n {
                let mut q: u32 = delta;
                let mut k: u32 = PUNYCODE_BASE;
                loop {
                    let threshold: u32 = punycode_threshold(k, bias);
                    if q < threshold {
                        break;
                    }
                    *output.get_mut(len)? =
                        punycode_digit(threshold + (q - threshold) % (PUNYCODE_BASE - threshold))?;
                    len += 1;
                    q = (q - threshold) / (PUNYCODE_BASE - threshold);
                    k += PUNYCODE_BASE;
                }
                *output.get_mut(len)? = punycode_digit(q)?;
                len += 1;
                bias = punycode_adapt(delta, handled + 1, handled == basic_count);
                delta = 0;
                handled += 1;
            }
        }
        delta = delta.checked_add(1)?;
        n += 1;
    }
    Some(len)
}

// --- IP addresses (RFC 2673, RFC 4291) ----------------------------------------------------------

/// Dotted-quad IPv4: four decimal octets 0 - 255 without leading zeros.
fn is_valid_ipv4(bytes: &[u8]) -> bool {
    let mut octets: usize = 0;
    for octet in bytes.split(|&byte| byte == b'.') {
        octets += 1;
        let shape_ok: bool = octets <= 4
            && (1..=3).contains(&octet.len())
            && octet.iter().all(u8::is_ascii_digit)
            && (octet.len() == 1 || octet[0] != b'0');
        if !shape_ok {
            return false;
        }
        let value: u32 = octet
            .iter()
            .fold(0, |value, &digit| value * 10 + u32::from(digit - b'0'));
        if value > 255 {
            return false;
        }
    }
    octets == 4
}

/// RFC 4291 section 2.2 IPv6 text form: eight 1 - 4 digit hex groups, at most one `::` standing
/// for one or more zero groups, and optionally a dotted-quad IPv4 tail in place of the last two
/// groups. Zone identifiers and prefix lengths are not part of an address.
fn is_valid_ipv6(bytes: &[u8]) -> bool {
    let compression: Option<usize> = bytes.windows(2).position(|pair| pair == b"::");
    match compression {
        Some(at) => {
            let head: &[u8] = &bytes[..at];
            let tail: &[u8] = &bytes[at + 2..];
            match (ipv6_group_count(head, false), ipv6_group_count(tail, true)) {
                (Some(head_groups), Some(tail_groups)) => head_groups + tail_groups <= 7,
                _ => false,
            }
        }
        None => ipv6_group_count(bytes, true) == Some(8),
    }
}

/// The number of 16-bit groups in a `:`-separated run of hex groups (an IPv4 tail counts two),
/// or `None` when malformed. An empty run has no groups.
fn ipv6_group_count(bytes: &[u8], ipv4_tail_allowed: bool) -> Option<usize> {
    if bytes.is_empty() {
        return Some(0);
    }
    let mut groups: usize = 0;
    let mut segments = bytes.split(|&byte| byte == b':').peekable();
    while let Some(segment) = segments.next() {
        let is_last: bool = segments.peek().is_none();
        if is_last && ipv4_tail_allowed && segment.contains(&b'.') {
            if !is_valid_ipv4(segment) {
                return None;
            }
            groups += 2;
        } else {
            if !(1..=4).contains(&segment.len()) || !segment.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            groups += 1;
        }
    }
    Some(groups)
}

// --- URI templates (RFC 6570) -------------------------------------------------------------------

/// RFC 3987 `ucschar` or `iprivate`: `ucschar` is `%xA0-D7FF / %xF900-FDCF / %xFDF0-FFEF` and
/// each supplementary plane's `%xN0000-NFFFD`, except plane 14, which starts at `%xE1000` (the
/// tag characters `%xE0000-E0FFF` are excluded); `iprivate` is `%xE000-F8FF / %xF0000-FFFFD /
/// %x100000-10FFFD`.
fn is_ucschar_or_iprivate(character: char) -> bool {
    let code_point: u32 = u32::from(character);
    let plane_offset: u32 = code_point & 0xFFFF;
    match code_point {
        0xA0..=0xD7FF | 0xE000..=0xFDCF | 0xFDF0..=0xFFEF => true,
        0xE_0000..=0xE_0FFF => false,
        0x1_0000..=0x10_FFFF => plane_offset <= 0xFFFD,
        _ => false,
    }
}

/// RFC 6570 level 4 URI template: literals (printable ASCII other than space, `"`, `%`, `<`,
/// `>`, `\`, `^`, the backtick, `{`, `|` and `}`, plus `ucschar` / `iprivate` and
/// percent-encodings; `'` is a literal under Verified Errata 6937 to section 2.1) and `{`
/// expressions `}` of an optional operator and comma-separated variables, each a dotted name of
/// `ALPHA` / `DIGIT` / `_` / percent-encoded characters with an optional `:1-9999` prefix or `*`
/// explode modifier.
fn is_valid_uri_template(value: &str) -> bool {
    let bytes: &[u8] = value.as_bytes();
    let mut at: usize = 0;
    while at < bytes.len() {
        let byte: u8 = bytes[at];
        let next: Option<usize> = match byte {
            b'{' => uri_template_expression_end(bytes, at + 1),
            b'%' => percent_encoded_end(bytes, at),
            0x21
            | 0x23..=0x24
            | 0x26..=0x3B
            | 0x3D
            | 0x3F..=0x5B
            | 0x5D
            | 0x5F
            | 0x61..=0x7A
            | 0x7E => Some(at + 1),
            0x80.. => value[at..]
                .chars()
                .next()
                .filter(|&character| is_ucschar_or_iprivate(character))
                .map(|character| at + character.len_utf8()),
            _ => None,
        };
        let Some(next) = next else {
            return false;
        };
        at = next;
    }
    true
}

/// The index after the percent-encoding `%XX` at `at`.
fn percent_encoded_end(bytes: &[u8], at: usize) -> Option<usize> {
    let hex_ok: bool = bytes
        .get(at + 1..at + 3)
        .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit));
    hex_ok.then_some(at + 3)
}

/// The index after the `varchar` at `at`.
fn uri_template_varchar_end(bytes: &[u8], at: usize) -> Option<usize> {
    match *bytes.get(at)? {
        b'%' => percent_encoded_end(bytes, at),
        byte if byte.is_ascii_alphanumeric() || byte == b'_' => Some(at + 1),
        _ => None,
    }
}

/// The index after the `}` closing the expression whose body starts at `at`.
fn uri_template_expression_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    if bytes
        .get(at)
        .is_some_and(|byte| b"+#./;?&=,!@|".contains(byte))
    {
        at += 1;
    }
    loop {
        at = uri_template_varchar_end(bytes, at)?;
        loop {
            if bytes.get(at) == Some(&b'.') {
                at = uri_template_varchar_end(bytes, at + 1)?;
            } else if let Some(end) = uri_template_varchar_end(bytes, at) {
                at = end;
            } else {
                break;
            }
        }
        match bytes.get(at) {
            Some(b':') => {
                at += 1;
                if !bytes
                    .get(at)
                    .is_some_and(|byte| (b'1'..=b'9').contains(byte))
                {
                    return None;
                }
                at += 1;
                let mut extra_digits: usize = 0;
                while extra_digits < 3 && bytes.get(at).is_some_and(u8::is_ascii_digit) {
                    at += 1;
                    extra_digits += 1;
                }
            }
            Some(b'*') => at += 1,
            _ => {}
        }
        match bytes.get(at)? {
            b',' => at += 1,
            b'}' => return Some(at + 1),
            _ => return None,
        }
    }
}

// --- JSON Pointers (RFC 6901, Relative JSON Pointer) --------------------------------------------

/// RFC 6901 JSON Pointer: empty, or `/`-prefixed reference tokens where `~` is always followed
/// by `0` or `1`.
fn is_valid_json_pointer(bytes: &[u8]) -> bool {
    if bytes.first().is_some_and(|&byte| byte != b'/') {
        return false;
    }
    let mut at: usize = 0;
    while at < bytes.len() {
        if bytes[at] == b'~' {
            if !matches!(bytes.get(at + 1), Some(b'0' | b'1')) {
                return false;
            }
            at += 2;
        } else {
            at += 1;
        }
    }
    true
}

/// Relative JSON Pointer: a non-negative integer without leading zeros, an optional index
/// manipulation (`+` or `-` and a positive integer), then `#` or a JSON Pointer.
fn is_valid_relative_json_pointer(bytes: &[u8]) -> bool {
    let digits: usize = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || (digits > 1 && bytes[0] == b'0') {
        return false;
    }
    let mut rest: &[u8] = &bytes[digits..];
    if let Some(after_sign) = rest.strip_prefix(b"+").or_else(|| rest.strip_prefix(b"-")) {
        let index_digits: usize = after_sign
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if index_digits == 0 || after_sign[0] == b'0' {
            return false;
        }
        rest = &after_sign[index_digits..];
    }
    rest == b"#" || is_valid_json_pointer(rest)
}

// --- UUID (RFC 4122) ----------------------------------------------------------------------------

/// RFC 4122 `8-4-4-4-12` hex digits with hyphens, any version and variant, either case.
fn is_valid_uuid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, &byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::{Format, punycode_encode};
    use crate::json_schema::SpecVersion;
    use crate::json_schema::dialect::Dialect;

    const ALL_FORMATS: [Format; 19] = [
        Format::DateTime,
        Format::Date,
        Format::Time,
        Format::Duration,
        Format::Email,
        Format::IdnEmail,
        Format::Hostname,
        Format::IdnHostname,
        Format::Ipv4,
        Format::Ipv6,
        Format::Uri,
        Format::UriReference,
        Format::Iri,
        Format::IriReference,
        Format::UriTemplate,
        Format::JsonPointer,
        Format::RelativeJsonPointer,
        Format::Regex,
        Format::Uuid,
    ];

    #[test]
    fn from_name_round_trips_every_format_name() {
        let expected: Vec<Option<Format>> = ALL_FORMATS.iter().copied().map(Some).collect();
        let actual: Vec<Option<Format>> = ALL_FORMATS
            .iter()
            .map(|format| Format::from_name(format.name()))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn name_returns_schema_spelling() {
        let expected: Vec<&str> = vec![
            "date-time",
            "date",
            "time",
            "duration",
            "email",
            "idn-email",
            "hostname",
            "idn-hostname",
            "ipv4",
            "ipv6",
            "uri",
            "uri-reference",
            "iri",
            "iri-reference",
            "uri-template",
            "json-pointer",
            "relative-json-pointer",
            "regex",
            "uuid",
        ];
        let actual: Vec<&str> = ALL_FORMATS.iter().map(|format| format.name()).collect();
        assert_eq!(expected, actual);
    }

    /// The formats each draft lists and does not check.
    #[test]
    fn in_dialect_checks_every_format_a_draft_lists_but_those_without_a_grammar() {
        let addresses: [&str; 5] = [
            "country",
            "locality",
            "postal-code",
            "region",
            "street-address",
        ];
        let early: Vec<&str> = ["color", "phone", "style", "utc-millisec"]
            .into_iter()
            .chain(addresses)
            .collect();
        let expected: Vec<(SpecVersion, Vec<&str>)> = vec![
            (SpecVersion::Draft00, early.clone()),
            (SpecVersion::Draft01, early.clone()),
            (SpecVersion::Draft02, early),
            (SpecVersion::Draft03, vec!["phone", "style", "utc-millisec"]),
            (SpecVersion::Draft04, Vec::new()),
            (SpecVersion::Draft05, Vec::new()),
            (SpecVersion::Draft06, Vec::new()),
            (SpecVersion::Draft07, Vec::new()),
            (SpecVersion::Draft201909, Vec::new()),
            (SpecVersion::Draft202012, Vec::new()),
        ];
        let actual: Vec<(SpecVersion, Vec<&str>)> = expected
            .iter()
            .map(|(version, _)| {
                let dialect: Dialect = Dialect::for_spec_version(*version);
                let unchecked: Vec<&str> = dialect
                    .formats()
                    .filter(|name| Format::in_dialect(name, dialect).is_none())
                    .collect();
                (*version, unchecked)
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn in_dialect_reads_the_names_of_draft_3() {
        let dialect: Dialect = Dialect::for_spec_version(SpecVersion::Draft03);
        let expected: [Option<Format>; 7] = [
            Some(Format::Color),
            Some(Format::Hostname),
            Some(Format::Ipv4),
            Some(Format::LocalTime),
            Some(Format::Date),
            None,
            None,
        ];
        let actual: [Option<Format>; 7] = [
            "color",
            "host-name",
            "ip-address",
            "time",
            "date",
            "hostname",
            "ipv4",
        ]
        .map(|name| Format::in_dialect(name, dialect));
        assert_eq!(expected, actual);
    }

    #[test]
    fn local_time_is_hours_minutes_and_seconds_only() {
        let expected: Vec<&str> = vec!["00:00:00", "08:30:06", "08:30:60", "23:59:60"];
        let actual: Vec<&str> = [
            "00:00:00",
            "08:30:06",
            "08:30:60",
            "23:59:60",
            "",
            "8:30:06",
            "08:30",
            "08:30:06Z",
            "08:30:06.5",
            "08-30-06",
            "24:00:00",
            "00:60:00",
            "08:30:61",
            "ab:cd:ef",
        ]
        .into_iter()
        .filter(|value: &&str| Format::LocalTime.is_valid(value))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn color_is_a_css_2_1_color() {
        let valid: Vec<&str> = vec![
            "red",
            "ORANGE",
            "windowtext",
            "#F00",
            "#ff0000",
            "rgb(255,0,0)",
            "RGB( 300 , -1,\t+0 )",
            "rgb(100%, 0.5%, .5%)",
        ];
        let invalid: [&str; 19] = [
            "",
            "puce",
            " red",
            "transparent",
            "#",
            "#FF",
            "#FFFF",
            "#GGG",
            "#\u{e9}f",
            "rgb",
            "rgb()",
            "rgb(1,2)",
            "rgb(1,2,3,4)",
            "rgb(1,2,3%)",
            "rgb(1.5,2,3)",
            "rgb(1.%,2%,3%)",
            "rgb(1,2,3",
            "rgb (1,2,3)",
            "rg\u{e9}(1,2,3)",
        ];
        let expected: Vec<&str> = valid.clone();
        let actual: Vec<&str> = valid
            .into_iter()
            .chain(invalid)
            .filter(|value: &&str| Format::Color.is_valid(value))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn from_name_returns_none_for_unknown_format() {
        let expected: Option<Format> = None;
        let actual: Option<Format> = Format::from_name("color");
        assert_eq!(expected, actual);
    }

    /// The RFC 3492 section 6.3 encoding of `input`, as a string.
    fn punycode(input: &str, capacity: usize) -> Option<String> {
        let characters: Vec<char> = input.chars().collect();
        let mut output: Vec<u8> = vec![0; capacity];
        let len: usize = punycode_encode(&characters, &mut output)?;
        String::from_utf8(output[..len].to_vec()).ok()
    }

    #[test]
    fn punycode_encode_encodes_non_ascii_label() {
        let expected: Option<String> = Some("9n2bp8q".to_owned());
        let actual: Option<String> = punycode("실례", 59);
        assert_eq!(expected, actual);
    }

    #[test]
    fn punycode_encode_writes_basic_code_points_and_delimiter_first() {
        let expected: Option<String> = Some("ll-0ea".to_owned());
        let actual: Option<String> = punycode("l\u{b7}l", 59);
        assert_eq!(expected, actual);
    }

    #[test]
    fn punycode_encode_accepts_output_that_exactly_fits() {
        let expected: Option<String> = Some("ll-0ea".to_owned());
        let actual: Option<String> = punycode("l\u{b7}l", 6);
        assert_eq!(expected, actual);
    }

    #[test]
    fn punycode_encode_rejects_output_one_short() {
        let expected: Option<String> = None;
        let actual: Option<String> = punycode("l\u{b7}l", 5);
        assert_eq!(expected, actual);
    }

    #[test]
    fn punycode_encode_rejects_more_code_points_than_output() {
        let expected: Option<String> = None;
        let actual: Option<String> = punycode("\u{e9}\u{e9}\u{e9}", 2);
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_accepts_fractional_seconds_and_offset() {
        let expected: bool = true;
        let actual: bool = Format::DateTime.is_valid("1937-01-01T12:00:27.87+00:20");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_accepts_lowercase_t_and_z() {
        let expected: bool = true;
        let actual: bool = Format::DateTime.is_valid("1963-06-19t08:30:06.283185z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_accepts_leap_second_at_utc_midnight() {
        let expected: bool = true;
        let actual: bool = Format::DateTime.is_valid("1998-12-31T23:59:60Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_accepts_leap_second_with_negative_offset() {
        let expected: bool = true;
        let actual: bool = Format::DateTime.is_valid("1998-12-31T15:59:60.123-08:00");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_rejects_leap_second_on_wrong_minute() {
        let expected: bool = false;
        let actual: bool = Format::DateTime.is_valid("1998-12-31T23:58:60Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_rejects_nonexistent_day() {
        let expected: bool = false;
        let actual: bool = Format::DateTime.is_valid("1990-02-31T15:59:59.123-08:00");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_rejects_missing_offset() {
        let expected: bool = false;
        let actual: bool = Format::DateTime.is_valid("1963-06-19T08:30:06");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_rejects_offset_followed_by_z() {
        let expected: bool = false;
        let actual: bool = Format::DateTime.is_valid("1963-06-19T08:30:06.28123+01:00Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_time_rejects_space_separator() {
        let expected: bool = false;
        let actual: bool = Format::DateTime.is_valid("1963-06-19 08:30:06Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_accepts_february_29_in_leap_year() {
        let expected: bool = true;
        let actual: bool = Format::Date.is_valid("2020-02-29");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_accepts_february_29_in_400_year() {
        let expected: bool = true;
        let actual: bool = Format::Date.is_valid("2000-02-29");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_rejects_february_29_in_century_year() {
        let expected: bool = false;
        let actual: bool = Format::Date.is_valid("1900-02-29");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_rejects_day_31_in_30_day_month() {
        let expected: bool = false;
        let actual: bool = Format::Date.is_valid("2020-04-31");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_rejects_month_13() {
        let expected: bool = false;
        let actual: bool = Format::Date.is_valid("2020-13-01");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_rejects_unpadded_month() {
        let expected: bool = false;
        let actual: bool = Format::Date.is_valid("1998-1-20");
        assert_eq!(expected, actual);
    }

    #[test]
    fn date_rejects_non_ascii_digit() {
        let expected: bool = false;
        let actual: bool = Format::Date.is_valid("1963-06-1\u{9ea}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_accepts_utc_time() {
        let expected: bool = true;
        let actual: bool = Format::Time.is_valid("08:30:06Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_accepts_leap_second_with_positive_offset() {
        let expected: bool = true;
        let actual: bool = Format::Time.is_valid("01:29:60+01:30");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_rejects_leap_second_not_at_utc_midnight() {
        let expected: bool = false;
        let actual: bool = Format::Time.is_valid("23:59:60+01:00");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_rejects_missing_offset() {
        let expected: bool = false;
        let actual: bool = Format::Time.is_valid("12:00:00");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_rejects_hour_24() {
        let expected: bool = false;
        let actual: bool = Format::Time.is_valid("24:00:00Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_rejects_offset_hour_24() {
        let expected: bool = false;
        let actual: bool = Format::Time.is_valid("01:02:03+24:00");
        assert_eq!(expected, actual);
    }

    #[test]
    fn time_rejects_empty_fraction() {
        let expected: bool = false;
        let actual: bool = Format::Time.is_valid("08:30:06.Z");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_accepts_all_elements() {
        let expected: bool = true;
        let actual: bool = Format::Duration.is_valid("P1Y2M3DT4H5M6S");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_accepts_week_form() {
        let expected: bool = true;
        let actual: bool = Format::Duration.is_valid("P4W");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_accepts_time_only() {
        let expected: bool = true;
        let actual: bool = Format::Duration.is_valid("PT36H");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_accepts_month_and_day() {
        let expected: bool = true;
        let actual: bool = Format::Duration.is_valid("P2M3D");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_week_mixed_with_other_units() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P1Y2W");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_week_with_time() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P1WT1H");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_no_elements() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_time_separator_without_element() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P1YT");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_out_of_order_elements() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P2D1Y");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_year_and_day_without_month() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P1Y1D");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_hour_and_second_without_minute() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("PT1H1S");
        assert_eq!(expected, actual);
    }

    #[test]
    fn duration_rejects_element_without_unit() {
        let expected: bool = false;
        let actual: bool = Format::Duration.is_valid("P1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_accepts_dot_atom() {
        let expected: bool = true;
        let actual: bool = Format::Email.is_valid("joe.bloggs@example.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_accepts_quoted_local_part_with_space_and_at() {
        let expected: bool = true;
        let actual: bool = Format::Email.is_valid("\"joe @bloggs\"@example.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_accepts_ipv4_literal_domain() {
        let expected: bool = true;
        let actual: bool = Format::Email.is_valid("joe.bloggs@[127.0.0.1]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_accepts_ipv6_literal_domain() {
        let expected: bool = true;
        let actual: bool = Format::Email.is_valid("joe.bloggs@[IPv6:::1]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_rejects_missing_at() {
        let expected: bool = false;
        let actual: bool = Format::Email.is_valid("2962");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_rejects_consecutive_dots_in_local_part() {
        let expected: bool = false;
        let actual: bool = Format::Email.is_valid("te..st@example.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_rejects_trailing_dot_in_local_part() {
        let expected: bool = false;
        let actual: bool = Format::Email.is_valid("test.@example.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_rejects_invalid_domain() {
        let expected: bool = false;
        let actual: bool = Format::Email.is_valid("joe.bloggs@invalid=domain.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_rejects_out_of_range_ipv4_literal() {
        let expected: bool = false;
        let actual: bool = Format::Email.is_valid("joe.bloggs@[127.0.0.300]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn email_rejects_non_ascii_local_part() {
        let expected: bool = false;
        let actual: bool = Format::Email.is_valid("실례@example.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_email_accepts_non_ascii_local_part_and_domain() {
        let expected: bool = true;
        let actual: bool = Format::IdnEmail.is_valid("실례@실례.테스트");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_email_rejects_missing_at() {
        let expected: bool = false;
        let actual: bool = Format::IdnEmail.is_valid("2962");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_accepts_multiple_labels() {
        let expected: bool = true;
        let actual: bool = Format::Hostname.is_valid("www.example.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_accepts_63_character_label() {
        let expected: bool = true;
        let actual: bool = Format::Hostname
            .is_valid("abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijk.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_64_character_label() {
        let expected: bool = false;
        let actual: bool = Format::Hostname
            .is_valid("abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijkl.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_trailing_dot() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("example.");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_leading_hyphen() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("-hostname");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_underscore() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("host_name");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_accepts_valid_punycode_label() {
        let expected: bool = true;
        let actual: bool = Format::Hostname.is_valid("xn--9n2bp8q.xn--9t4b11yi5a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_invalid_punycode_label() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("xn--X");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_punycode_decoding_to_double_hyphen_in_third_position() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("XN--aa---o47jg78q");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_punycode_decoding_to_ascii_only() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("xn--abc-");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_punycode_decoding_to_leading_combining_mark() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("xn--hello-zed");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_hangul() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("실례.테스트");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_ideographic_full_stop_separator() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("a\u{3002}b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_trailing_fullwidth_full_stop() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("example\u{ff0e}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_disallowed_code_point() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("실\u{302e}례.테스트");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_uppercase_non_ascii_after_mapping() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{c9}cole");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_leading_combining_mark() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{300}hello");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_middle_dot_between_ls() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("l\u{b7}l");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_middle_dot_without_following_l() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("l\u{b7}a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_greek_keraia_before_greek() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{3b1}\u{375}\u{3b2}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_greek_keraia_before_latin() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{3b1}\u{375}S");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_hebrew_geresh_after_hebrew() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}\u{5f3}\u{5d1}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_hebrew_gershayim_after_latin() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("A\u{5f4}\u{5d1}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_katakana_middle_dot_with_hiragana() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{30fb}\u{3041}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_katakana_middle_dot_without_kana_or_han() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("def\u{30fb}abc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_mixed_arabic_indic_digits() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{628}\u{660}\u{6f0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_zero_width_joiner_after_virama() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{915}\u{94d}\u{200d}\u{937}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_zero_width_joiner_without_virama() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{915}\u{200d}\u{937}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_zero_width_non_joiner_between_joining_letters() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{628}\u{64a}\u{200c}\u{628}\u{64a}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_zero_width_non_joiner_between_latin_letters() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("a\u{200c}b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_label_whose_a_label_exceeds_63_characters() {
        // The A-label is 65 characters long.
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("실례테스트가나다라마바사아자차카타파하실");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_label_whose_a_label_fits_63_characters() {
        // The A-label is 62 characters long.
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("실례테스트가나다라마바사아자차카타파하");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_fullwidth_letters_after_mapping() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname
            .is_valid("\u{ff45}\u{ff58}\u{ff41}\u{ff4d}\u{ff50}\u{ff4c}\u{ff45}.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_capital_sharp_s_mapped_to_deviation_sharp_s() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("stra\u{1e9e}e");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_ignores_zero_width_space() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("exa\u{200b}mple.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_ignores_soft_hyphen() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("exa\u{ad}mple.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_label_of_only_ignored_code_points() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{200b}\u{ad}.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_does_not_count_ignored_code_points_towards_label_length() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid(&format!("a{}b", "\u{200b}".repeat(1000)));
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_code_point_mapped_to_disallowed_ascii() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("a\u{ff3f}b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_no_break_space_mapped_to_space() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("a\u{a0}b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_63_fullwidth_letters_in_a_label() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid(&"\u{ff41}".repeat(63));
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_64_fullwidth_letters_in_a_label() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid(&"\u{ff41}".repeat(64));
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_253_characters_after_mapping() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid(&format!(
            "{0}.{0}.{0}.{1}",
            "\u{ff41}".repeat(63),
            "\u{ff42}".repeat(61)
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_254_characters_after_mapping() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid(&format!(
            "{0}.{0}.{0}.{1}",
            "\u{ff41}".repeat(63),
            "\u{ff42}".repeat(62)
        ));
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_composes_combining_mark_to_nfc() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("cafe\u{301}.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_composes_hangul_leading_and_vowel_jamo() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{1100}\u{1161}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_composes_hangul_syllable_and_trailing_jamo() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{ac00}\u{11a8}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_reorders_combining_marks_before_composing() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("a\u{302}\u{323}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_leading_combining_mark_left_after_composition() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{301}e");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_nfc_a_label() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("xn--caf-dma.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_a_label_decoding_to_non_nfc() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("xn--e-xbb.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_a_label_decoding_to_non_nfc() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("xn--e-xbb.com");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_a_label_that_does_not_re_encode_to_itself() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("xn---9uc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_accepts_uppercase_a_label() {
        let expected: bool = true;
        let actual: bool = Format::Hostname.is_valid("xn--NXASMQ6B");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_reserved_hyphens_in_third_and_fourth_positions() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("ab--cd.example");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_hyphens_in_second_and_third_positions() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("a--b.example");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_accepts_reserved_hyphens_in_third_and_fourth_positions() {
        let expected: bool = true;
        let actual: bool = Format::Hostname.is_valid("ab--cd.example");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_right_to_left_label_starting_with_digit() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("1\u{5d0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_right_to_left_label_ending_with_digit() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_right_to_left_label_with_left_to_right_letter() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}a\u{5d1}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_neutral_inside_right_to_left_label() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}\u{2b9}\u{5d1}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_right_to_left_label_ending_with_neutral() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}\u{2b9}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_right_to_left_label_ending_with_non_spacing_mark() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}\u{5b4}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_right_to_left_label_with_european_digits() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{628}1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_right_to_left_label_mixing_european_and_arabic_digits() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("\u{628}1\u{660}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_left_to_right_label_with_arabic_digit() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("a\u{660}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_left_to_right_label_ending_with_non_spacing_mark() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("\u{5d0}.a\u{300}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_left_to_right_label_ending_with_neutral_in_bidi_domain() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("a\u{2b9}.\u{5d0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_left_to_right_label_ending_with_neutral_outside_bidi_domain() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("a\u{2b9}.b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_rejects_digit_first_label_in_bidi_domain() {
        let expected: bool = false;
        let actual: bool = Format::IdnHostname.is_valid("1a.\u{5d0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn idn_hostname_accepts_digit_first_label_outside_bidi_domain() {
        let expected: bool = true;
        let actual: bool = Format::IdnHostname.is_valid("1a.b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_rejects_digit_first_label_beside_right_to_left_a_label() {
        let expected: bool = false;
        let actual: bool = Format::Hostname.is_valid("1a.xn--4dbc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn hostname_accepts_letter_first_label_beside_right_to_left_a_label() {
        let expected: bool = true;
        let actual: bool = Format::Hostname.is_valid("a.xn--4dbc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_accepts_dotted_quad() {
        let expected: bool = true;
        let actual: bool = Format::Ipv4.is_valid("192.168.0.1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_rejects_leading_zero() {
        let expected: bool = false;
        let actual: bool = Format::Ipv4.is_valid("087.10.0.1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_rejects_octet_above_255() {
        let expected: bool = false;
        let actual: bool = Format::Ipv4.is_valid("256.256.256.256");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_rejects_three_octets() {
        let expected: bool = false;
        let actual: bool = Format::Ipv4.is_valid("127.0.0");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv4_rejects_netmask() {
        let expected: bool = false;
        let actual: bool = Format::Ipv4.is_valid("192.168.1.0/24");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_accepts_eight_groups() {
        let expected: bool = true;
        let actual: bool = Format::Ipv6.is_valid("1:2:3:4:5:6:7:8");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_accepts_compression_alone() {
        let expected: bool = true;
        let actual: bool = Format::Ipv6.is_valid("::");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_accepts_compression_in_middle() {
        let expected: bool = true;
        let actual: bool = Format::Ipv6.is_valid("1:d6::42");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_accepts_ipv4_tail() {
        let expected: bool = true;
        let actual: bool = Format::Ipv6.is_valid("::ffff:192.168.0.1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_rejects_two_compressions() {
        let expected: bool = false;
        let actual: bool = Format::Ipv6.is_valid("1::d6::42");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_rejects_compression_covering_no_group() {
        let expected: bool = false;
        let actual: bool = Format::Ipv6.is_valid("1:2:3:4::5:6:7:8");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_rejects_seven_groups_without_compression() {
        let expected: bool = false;
        let actual: bool = Format::Ipv6.is_valid("1:2:3:4:5:6:7");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_rejects_five_digit_group() {
        let expected: bool = false;
        let actual: bool = Format::Ipv6.is_valid("::abcef");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_rejects_zone_id() {
        let expected: bool = false;
        let actual: bool = Format::Ipv6.is_valid("fe80::a%eth1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn ipv6_rejects_ipv4_tail_before_compression() {
        let expected: bool = false;
        let actual: bool = Format::Ipv6.is_valid("1.2.3.4::1");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_accepts_absolute_uri() {
        let expected: bool = true;
        let actual: bool = Format::Uri.is_valid("http://foo.bar/?baz=qux#quux");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_rejects_relative_reference() {
        let expected: bool = false;
        let actual: bool = Format::Uri.is_valid("/abc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_rejects_non_ascii() {
        let expected: bool = false;
        let actual: bool = Format::Uri.is_valid("https://example.org/foobar\u{ae}.txt");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_reference_accepts_relative_reference() {
        let expected: bool = true;
        let actual: bool = Format::UriReference.is_valid("/abc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_reference_rejects_backslash() {
        let expected: bool = false;
        let actual: bool = Format::UriReference.is_valid("#frag\\ment");
        assert_eq!(expected, actual);
    }

    #[test]
    fn iri_accepts_non_ascii() {
        let expected: bool = true;
        let actual: bool = Format::Iri
            .is_valid("http://\u{192}\u{f8}\u{f8}.\u{df}\u{e5}r/?\u{2202}=\u{3c0}#\u{3c0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn iri_rejects_relative_reference() {
        let expected: bool = false;
        let actual: bool = Format::Iri.is_valid("\u{e2}\u{3c0}\u{3c0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn iri_reference_accepts_relative_non_ascii_reference() {
        let expected: bool = true;
        let actual: bool = Format::IriReference.is_valid("/\u{e2}\u{3c0}\u{3c0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn iri_reference_rejects_backslash() {
        let expected: bool = false;
        let actual: bool = Format::IriReference.is_valid("#\u{192}r\u{e4}g\\m\u{ea}nt");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_accepts_expressions_with_modifiers() {
        let expected: bool = true;
        let actual: bool =
            Format::UriTemplate.is_valid("http://example.com/{+path}/{term:1}/{list*}{?a,b.c}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_accepts_template_without_expressions() {
        let expected: bool = true;
        let actual: bool = Format::UriTemplate.is_valid("http://example.com/dictionary");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_rejects_unclosed_expression() {
        let expected: bool = false;
        let actual: bool =
            Format::UriTemplate.is_valid("http://example.com/dictionary/{term:1}/{term");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_rejects_unopened_expression() {
        let expected: bool = false;
        let actual: bool = Format::UriTemplate.is_valid("http://example.com/term}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_rejects_prefix_of_zero() {
        let expected: bool = false;
        let actual: bool = Format::UriTemplate.is_valid("{term:0}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_rejects_prefix_above_9999() {
        let expected: bool = false;
        let actual: bool = Format::UriTemplate.is_valid("{term:10000}");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_rejects_empty_expression() {
        let expected: bool = false;
        let actual: bool = Format::UriTemplate.is_valid("{}");
        assert_eq!(expected, actual);
    }

    /// RFC 6570 section 2.1 (with Verified Errata 6937): a literal is any ASCII character except
    /// CTL, SP, DQUOTE, `%` (aside from pct-encoded), `<`, `>`, `\`, `^`, the backtick, `{`, `|`
    /// and `}`. Every ASCII character, as a one-character template.
    #[test]
    fn uri_template_ascii_literals_follow_rfc_6570_with_errata_6937() {
        let excluded: &[u8] = b" \"%<>\\^`{|}";
        let expected: Vec<(char, bool)> = (0u8..=0x7F)
            .map(|byte| {
                let is_ctl: bool = byte < 0x20 || byte == 0x7F;
                (char::from(byte), !is_ctl && !excluded.contains(&byte))
            })
            .collect();
        let actual: Vec<(char, bool)> = (0u8..=0x7F)
            .map(|byte| {
                let character: char = char::from(byte);
                (
                    character,
                    Format::UriTemplate.is_valid(&character.to_string()),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_accepts_apostrophe_in_literal() {
        let expected: Vec<bool> = vec![true; 4];
        let actual: Vec<bool> = ["a'b", "'", "'{a}'", "http://example.com/it's/{name}"]
            .iter()
            .map(|template| Format::UriTemplate.is_valid(template))
            .collect();
        assert_eq!(expected, actual);
    }

    /// `'` is a literal character, not a `varchar`, so it stays invalid inside an expression.
    #[test]
    fn uri_template_rejects_apostrophe_in_expression() {
        let expected: Vec<bool> = vec![false; 3];
        let actual: Vec<bool> = ["{a'b}", "{'}", "{+a,'}"]
            .iter()
            .map(|template| Format::UriTemplate.is_valid(template))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn uri_template_percent_encodings_in_literals() {
        let expected: Vec<(&str, bool)> = vec![
            ("%27", true),
            ("a%2Fb", true),
            ("%", false),
            ("%2", false),
            ("%G0", false),
            ("a%b", false),
        ];
        let actual: Vec<(&str, bool)> = expected
            .iter()
            .map(|&(template, _)| (template, Format::UriTemplate.is_valid(template)))
            .collect();
        assert_eq!(expected, actual);
    }

    /// RFC 6570 literals take RFC 3987 `ucschar` and `iprivate`: the edges of each range, and
    /// plane 14's tag characters (`U+E0000` to `U+E0FFF`), which `ucschar` leaves out.
    #[test]
    fn uri_template_non_ascii_literals_follow_ucschar_and_iprivate() {
        let expected: Vec<(char, bool)> = vec![
            ('\u{9F}', false),
            ('\u{A0}', true),
            ('\u{D7FF}', true),
            ('\u{E000}', true),
            ('\u{F8FF}', true),
            ('\u{F900}', true),
            ('\u{FDCF}', true),
            ('\u{FDD0}', false),
            ('\u{FDEF}', false),
            ('\u{FDF0}', true),
            ('\u{FFEF}', true),
            ('\u{FFF0}', false),
            ('\u{FFFD}', false),
            ('\u{10000}', true),
            ('\u{1FFFD}', true),
            ('\u{1FFFE}', false),
            ('\u{20000}', true),
            ('\u{DFFFD}', true),
            ('\u{DFFFE}', false),
            ('\u{E0000}', false),
            ('\u{E0001}', false),
            ('\u{E0FFF}', false),
            ('\u{E1000}', true),
            ('\u{EFFFD}', true),
            ('\u{EFFFE}', false),
            ('\u{F0000}', true),
            ('\u{FFFFD}', true),
            ('\u{FFFFE}', false),
            ('\u{100000}', true),
            ('\u{10FFFD}', true),
            ('\u{10FFFF}', false),
        ];
        let actual: Vec<(char, bool)> = expected
            .iter()
            .map(|&(character, _)| {
                (
                    character,
                    Format::UriTemplate.is_valid(&format!("a{character}b")),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_pointer_accepts_empty_pointer() {
        let expected: bool = true;
        let actual: bool = Format::JsonPointer.is_valid("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_pointer_accepts_escapes() {
        let expected: bool = true;
        let actual: bool = Format::JsonPointer.is_valid("/foo/bar~0/baz~1/%a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_pointer_rejects_unescaped_tilde() {
        let expected: bool = false;
        let actual: bool = Format::JsonPointer.is_valid("/foo/bar~");
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_pointer_rejects_missing_leading_slash() {
        let expected: bool = false;
        let actual: bool = Format::JsonPointer.is_valid("a/a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_pointer_rejects_uri_fragment() {
        let expected: bool = false;
        let actual: bool = Format::JsonPointer.is_valid("#/");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_accepts_upward_then_downward() {
        let expected: bool = true;
        let actual: bool = Format::RelativeJsonPointer.is_valid("2/0/baz/1/zip");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_accepts_member_name_reference() {
        let expected: bool = true;
        let actual: bool = Format::RelativeJsonPointer.is_valid("0#");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_accepts_index_manipulation() {
        let expected: bool = true;
        let actual: bool = Format::RelativeJsonPointer.is_valid("0-1/foo");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_rejects_leading_zero() {
        let expected: bool = false;
        let actual: bool = Format::RelativeJsonPointer.is_valid("01/a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_rejects_sign_without_prefix() {
        let expected: bool = false;
        let actual: bool = Format::RelativeJsonPointer.is_valid("+1/foo/bar");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_rejects_double_hash() {
        let expected: bool = false;
        let actual: bool = Format::RelativeJsonPointer.is_valid("0##");
        assert_eq!(expected, actual);
    }

    #[test]
    fn relative_json_pointer_rejects_empty_string() {
        let expected: bool = false;
        let actual: bool = Format::RelativeJsonPointer.is_valid("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn regex_accepts_ecmascript_pattern() {
        let expected: bool = true;
        let actual: bool = Format::Regex.is_valid("([abc])+\\s+$");
        assert_eq!(expected, actual);
    }

    #[test]
    fn regex_rejects_unclosed_group() {
        let expected: bool = false;
        let actual: bool = Format::Regex.is_valid("^(abc]");
        assert_eq!(expected, actual);
    }

    #[test]
    fn regex_rejects_identity_escape_of_letter() {
        let expected: bool = false;
        let actual: bool = Format::Regex.is_valid("\\a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uuid_accepts_mixed_case() {
        let expected: bool = true;
        let actual: bool = Format::Uuid.is_valid("2eb8aa08-AA98-11ea-B4Aa-73B441D16380");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uuid_rejects_missing_hyphens() {
        let expected: bool = false;
        let actual: bool = Format::Uuid.is_valid("2eb8aa0811ea-b4aa-73b441d16380----");
        assert_eq!(expected, actual);
    }

    #[test]
    fn uuid_rejects_non_hex_digit() {
        let expected: bool = false;
        let actual: bool = Format::Uuid.is_valid("2eb8aa08-aa98-11ea-b4ga-73b441d16380");
        assert_eq!(expected, actual);
    }
}
