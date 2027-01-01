//! Exact arithmetic on JSON numbers: comparison, the integer rule, `multipleOf`, and
//! mathematical equality of JSON values (with a hash consistent with it). There is no epsilon
//! anywhere.
//!
//! The default build (`float.rs`) works on the `u64`, `i64` or `f64` a [`serde_json::Number`]
//! holds; the `arbitrary-precision` build (`exact.rs`) works on the exact decimal each number's
//! text denotes. Both share [`json_equal`], [`json_hash`] and [`JsonEqKey`]. What each build
//! covers and why: DESIGN.md, *Number model* and *Arbitrary precision*.

#[cfg(feature = "arbitrary-precision")]
mod exact;
#[cfg(not(feature = "arbitrary-precision"))]
mod float;

#[cfg(feature = "arbitrary-precision")]
use exact::hash_number;
#[cfg(feature = "arbitrary-precision")]
pub(crate) use exact::{
    as_integer, cmp_num, is_integer, is_multiple_of, is_positive, non_negative_integer,
};
#[cfg(all(feature = "arbitrary-precision", feature = "codegen"))]
pub(crate) use exact::{integer_lower_bound, integer_upper_bound};
#[cfg(not(feature = "arbitrary-precision"))]
use float::hash_number;
#[cfg(not(feature = "arbitrary-precision"))]
pub(crate) use float::{
    as_integer, cmp_num, is_integer, is_multiple_of, is_positive, non_negative_integer,
};
#[cfg(all(not(feature = "arbitrary-precision"), feature = "codegen"))]
pub(crate) use float::{integer_lower_bound, integer_upper_bound};

use crate::validator::{Instance, InstanceObject, InstanceRef, name_slot};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

/// Whether two JSON values are equal as JSON Schema defines it (`const`, `enum`, `uniqueItems`):
/// numbers by mathematical value (`1 == 1.0`), objects regardless of key order, arrays element by
/// element. The two may be of different [`Instance`] representations. An object that repeats a
/// name (which only a custom representation can hold) counts as if it had the name's last value
/// alone, as a JSON reader keeps it. Iterative, so deep values cannot overflow the stack.
#[must_use]
pub fn json_equal<A: Instance, B: Instance>(a: &A, b: &B) -> bool {
    // Scalars (the common `const` / `enum` case) compare directly, without the work stack.
    match (a.view(), b.view()) {
        (InstanceRef::Null, InstanceRef::Null) => return true,
        (InstanceRef::Bool(p), InstanceRef::Bool(q)) => return p == q,
        (InstanceRef::Number(p), InstanceRef::Number(q)) => {
            return cmp_num(&p, &q) == Ordering::Equal;
        }
        (InstanceRef::String(p), InstanceRef::String(q)) => return p == q,
        (InstanceRef::Array(_), InstanceRef::Array(_))
        | (InstanceRef::Object(_), InstanceRef::Object(_)) => {}
        _ => return false,
    }
    let mut stack: Vec<(&A, &B)> = vec![(a, b)];
    while let Some((x, y)) = stack.pop() {
        match (x.view(), y.view()) {
            (InstanceRef::Null, InstanceRef::Null) => {}
            (InstanceRef::Bool(p), InstanceRef::Bool(q)) => {
                if p != q {
                    return false;
                }
            }
            (InstanceRef::Number(p), InstanceRef::Number(q)) => {
                if cmp_num(&p, &q) != Ordering::Equal {
                    return false;
                }
            }
            (InstanceRef::String(p), InstanceRef::String(q)) => {
                if p != q {
                    return false;
                }
            }
            (InstanceRef::Array(p), InstanceRef::Array(q)) => {
                if p.len() != q.len() {
                    return false;
                }
                stack.extend(p.iter().zip(q.iter()));
            }
            (InstanceRef::Object(p), InstanceRef::Object(q)) => {
                if !<A::Object as InstanceObject<A>>::UNIQUE_NAMES
                    || !<B::Object as InstanceObject<B>>::UNIQUE_NAMES
                {
                    if !pair_members(p, q, &mut stack) {
                        return false;
                    }
                    continue;
                }
                if p.len() != q.len() {
                    return false;
                }
                for (key, p_value) in p.iter() {
                    let Some(q_value) = q.get(key) else {
                        return false;
                    };
                    stack.push((p_value, q_value));
                }
            }
            _ => return false,
        }
    }
    true
}

/// The most names of one object looked up in the other before the members of both are sorted
/// instead: a lookup may scan every member, so one per name takes quadratic time.
const LOOKUPS_MAX: usize = 128;

/// Pushes the values two objects hold under each name, at least one of which may repeat names;
/// `false` when their names differ. Only a repeated name's last value counts, so the values are
/// paired as they stand when no name repeats, and through [`last_members`] when one does or that
/// takes more than [`LOOKUPS_MAX`] lookups.
fn pair_members<'a, A: Instance, B: Instance>(
    p: &'a A::Object,
    q: &'a B::Object,
    pairs: &mut Vec<(&'a A, &'a B)>,
) -> bool {
    match p.len().cmp(&q.len()) {
        Ordering::Equal => {
            let start: usize = pairs.len();
            let mut others = q.iter();
            let mut lookups = 0..LOOKUPS_MAX;
            let paired: bool = 'pairing: {
                for (name, x) in p.iter() {
                    // Two objects often list their members in the same order.
                    let y: &B = match others.next() {
                        Some((other, y)) if other == name => y,
                        _ if lookups.next().is_none() => break 'pairing false,
                        _ => match q.get(name) {
                            Some(y) => y,
                            None => return false,
                        },
                    };
                    pairs.push((x, y));
                }
                true
            };
            // Once paired, `q` has every name of `p`. When those are all different they are, being
            // as many, all the names of `q`, so `q` repeats none either.
            if paired && (<A::Object as InstanceObject<A>>::UNIQUE_NAMES || !repeats_a_name::<A>(p))
            {
                return true;
            }
            pairs.truncate(start);
        }
        // The longer object equals the shorter only by repeating names.
        Ordering::Greater => {
            if <A::Object as InstanceObject<A>>::UNIQUE_NAMES || has_other_name::<A, B>(p, q) {
                return false;
            }
        }
        Ordering::Less => {
            if <B::Object as InstanceObject<B>>::UNIQUE_NAMES || has_other_name::<B, A>(q, p) {
                return false;
            }
        }
    }
    let p: Vec<(&str, &A)> = last_members(p);
    let q: Vec<(&str, &B)> = last_members(q);
    if p.len() != q.len() {
        return false;
    }
    p.into_iter().zip(q).all(|((name, x), (other, y))| {
        pairs.push((x, y));
        name == other
    })
}

/// The most names [`repeats_a_name`] finds a repeat among without sorting them.
const UNSORTED_NAMES_MAX: usize = 256;

/// The most names [`repeats_a_name`] compares with one another, which is then cheaper than
/// hashing them.
const COMPARED_NAMES_MAX: usize = 4;

/// Whether two members of `object` share a name.
#[inline]
fn repeats_a_name<I: Instance>(object: &I::Object) -> bool {
    if object.len() > COMPARED_NAMES_MAX {
        return repeats_one_of_many_names::<I>(object);
    }
    object
        .iter()
        .enumerate()
        .skip(1)
        .any(|(at, (name, _))| object.iter().take(at).any(|(earlier, _)| earlier == name))
}

/// [`repeats_a_name`] for more than a few names.
fn repeats_one_of_many_names<I: Instance>(object: &I::Object) -> bool {
    if object.len() > UNSORTED_NAMES_MAX {
        let mut names: Vec<&str> = object.iter().map(|(name, _)| name).collect();
        names.sort_unstable();
        return names.windows(2).any(|pair| pair[0] == pair[1]);
    }
    // One of 1024 bits per name: only a name whose bit is taken is compared with those before it.
    let mut taken: [u64; 16] = [0; 16];
    object.iter().enumerate().any(|(at, (name, _))| {
        let slot: usize = name_slot(name, 64 - 10);
        let (word, bit): (&mut u64, u64) = (&mut taken[slot / 64], 1 << (slot % 64));
        let first: bool = *word & bit == 0;
        *word |= bit;
        !first && object.iter().take(at).any(|(earlier, _)| earlier == name)
    })
}

/// Whether `object` has a name `other` lacks, as far as [`LOOKUPS_MAX`] lookups tell. A name at the
/// same position in both is found without one.
fn has_other_name<A: Instance, B: Instance>(object: &A::Object, other: &B::Object) -> bool {
    let mut others = other.iter();
    object
        .iter()
        .filter(|(name, _)| others.next().is_none_or(|(at, _)| at != *name))
        .take(LOOKUPS_MAX)
        .any(|(name, _)| !other.contains_key(name))
}

/// The members of `object` in the order of their names, of a repeated name only the last.
fn last_members<I: Instance>(object: &I::Object) -> Vec<(&str, &I)> {
    let mut members: Vec<(&str, &I)> = object.iter().collect();
    // Stable, so the members of one name stay in their order.
    members.sort_by_key(|(name, _)| *name);
    members.dedup_by(|later, kept| {
        let repeats: bool = later.0 == kept.0;
        if repeats {
            *kept = *later;
        }
        repeats
    });
    members
}

/// Tags that keep the hashes of different JSON kinds apart.
#[derive(Hash)]
enum HashTag {
    Null,
    Bool,
    Integer,
    #[cfg(not(feature = "arbitrary-precision"))]
    Float,
    #[cfg(feature = "arbitrary-precision")]
    Decimal,
    String,
    Array,
    Object,
    Key,
}

/// One step of [`json_hash`]'s walk: a value to hash, or an object key.
enum HashItem<'a, I> {
    Value(&'a I),
    Key(&'a str),
}

/// Feeds `value` into `state` consistently with [`json_equal`]: equal values hash equally.
///
/// A number that is a whole number within `i128` hashes as that integer (so `1` and `1.0`
/// agree), any other number by its `f64` bits (default build) or its normalised decimal
/// (`arbitrary-precision`); an object's entries are hashed in key order, so insertion order does
/// not matter, and of a repeated key only the last. Iterative.
pub(crate) fn json_hash<I: Instance, H: Hasher>(value: &I, state: &mut H) {
    // The root is hashed without the stack, so a scalar never allocates.
    let mut stack: Vec<HashItem<'_, I>> = Vec::new();
    let mut next: Option<HashItem<'_, I>> = Some(HashItem::Value(value));
    while let Some(item) = next.take().or_else(|| stack.pop()) {
        let value: &I = match item {
            HashItem::Key(key) => {
                HashTag::Key.hash(state);
                key.hash(state);
                continue;
            }
            HashItem::Value(value) => value,
        };
        match value.view() {
            InstanceRef::Null => HashTag::Null.hash(state),
            InstanceRef::Bool(b) => {
                HashTag::Bool.hash(state);
                b.hash(state);
            }
            InstanceRef::Number(n) => hash_number(&n, state),
            InstanceRef::String(s) => {
                HashTag::String.hash(state);
                s.hash(state);
            }
            InstanceRef::Array(items) => {
                HashTag::Array.hash(state);
                items.len().hash(state);
                stack.extend(items.iter().rev().map(HashItem::Value));
            }
            InstanceRef::Object(map) => {
                HashTag::Object.hash(state);
                let entries: Vec<(&str, &I)> = if <I::Object as InstanceObject<I>>::UNIQUE_NAMES {
                    let mut entries: Vec<(&str, &I)> = map.iter().collect();
                    entries.sort_unstable_by_key(|(key, _)| *key);
                    entries
                } else {
                    last_members(map)
                };
                entries.len().hash(state);
                for (key, child) in entries.into_iter().rev() {
                    stack.push(HashItem::Value(child));
                    stack.push(HashItem::Key(key));
                }
            }
        }
    }
}

/// Arrays up to this length are checked pairwise for equal elements; longer ones through a hash
/// set (the pairwise scan does no hashing or allocation, which wins on short arrays; jsonschema-rs
/// switches at the same size).
const UNIQUE_ITEMS_PAIRWISE_MAX: usize = 15;

/// Whether `n` is an integer below zero.
pub(crate) fn is_negative_integer(
    n: &serde_json::Number,
    semantics: crate::IntegerSemantics,
) -> bool {
    is_integer(n, semantics) && cmp_num(n, &serde_json::Number::from(0)).is_lt()
}

/// The first element of `items` equal (by [`json_equal`]) to an earlier one.
pub(crate) fn first_duplicate<I: Instance>(items: &[I]) -> Option<&I> {
    if items.len() <= UNIQUE_ITEMS_PAIRWISE_MAX {
        return items.iter().enumerate().find_map(|(j, later)| {
            items[..j]
                .iter()
                .any(|earlier| json_equal(earlier, later))
                .then_some(later)
        });
    }
    let mut seen: HashSet<JsonEqKey<'_, I>> = HashSet::with_capacity(items.len());
    items.iter().find(|item| !seen.insert(JsonEqKey(item)))
}

/// A JSON value compared with [`json_equal`] and hashed with [`json_hash`], for hash sets keyed
/// by mathematical JSON equality (`uniqueItems`).
#[derive(Debug)]
pub(crate) struct JsonEqKey<'a, I>(pub(crate) &'a I);

impl<I> Clone for JsonEqKey<'_, I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I> Copy for JsonEqKey<'_, I> {}

impl<I: Instance> PartialEq for JsonEqKey<'_, I> {
    fn eq(&self, other: &Self) -> bool {
        json_equal(self.0, other.0)
    }
}

impl<I: Instance> Eq for JsonEqKey<'_, I> {}

impl<I: Instance> Hash for JsonEqKey<'_, I> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        json_hash(self.0, state);
    }
}

/// The least common multiple of `numbers`, each taken as the decimal it was written as (DESIGN.md,
/// *multipleOf*): a number is a multiple of every one of them exactly when it is a multiple of
/// the result. When the result equals one of them, that one is returned as written. `None` for no
/// numbers, a value that is not positive, a result beyond `u128` digits, or one a
/// [`serde_json::Number`] cannot hold exactly.
pub(crate) fn least_common_multiple(numbers: &[&serde_json::Number]) -> Option<serde_json::Number> {
    let decimals: Vec<(u128, i64)> = numbers
        .iter()
        .map(|n| positive_decimal(n))
        .collect::<Option<_>>()?;
    let scale: i64 = decimals.iter().map(|&(_, exponent)| exponent).min()?;
    let mut lcm: u128 = 1;
    for &(mantissa, exponent) in &decimals {
        let shift: u32 = u32::try_from(exponent - scale).ok()?;
        let scaled: u128 = mantissa.checked_mul(10_u128.checked_pow(shift)?)?;
        lcm = (lcm / gcd(lcm, scaled)).checked_mul(scaled)?;
    }
    let digits: String = lcm.to_string();
    let text: String = match usize::try_from(scale.unsigned_abs()) {
        Ok(zeros) if scale >= 0 => format!("{digits}{}", "0".repeat(zeros)),
        Ok(places) => {
            let padded: String = format!("{digits:0>width$}", width = places + 1);
            let (whole, fraction) = padded.split_at(padded.len() - places);
            let fraction: &str = fraction.trim_end_matches('0');
            if fraction.is_empty() {
                whole.to_string()
            } else {
                format!("{whole}.{fraction}")
            }
        }
        Err(_) => return None,
    };
    let result: serde_json::Number = serde_json::from_str(&text).ok()?;
    // Without `arbitrary_precision`, parsing rounds to the nearest `f64` (or a `u64` overflows
    // into one): give no result rather than an inexact one.
    let (mut mantissa, mut exponent): (u128, i64) = (lcm, scale);
    while mantissa.is_multiple_of(10) {
        mantissa /= 10;
        exponent = exponent.checked_add(1)?;
    }
    if positive_decimal(&result) != Some((mantissa, exponent)) {
        return None;
    }
    Some(
        numbers
            .iter()
            .find(|n| cmp_num(n, &result) == Ordering::Equal)
            .map_or(result, |n| (*n).clone()),
    )
}

/// `10^-places`, which a number with at most `places` decimal places is a multiple of (the
/// `maxDecimal` of drafts 0 and 1); `None` when a [`serde_json::Number`] cannot hold it, since no
/// number then has more places either.
pub(crate) fn power_of_tenth(places: u64) -> Option<serde_json::Number> {
    if places == 0 {
        return Some(serde_json::Number::from(1));
    }
    let n: serde_json::Number = format!("1e-{places}").parse().ok()?;
    (decimal_places(&n) == Some(places)).then_some(n)
}

/// The `places` of an `n` that is exactly `10^-places` (`1`, `0.1`, `1e-7`), from the decimal it
/// is written as; `None` for any other number.
pub(crate) fn decimal_places(n: &serde_json::Number) -> Option<u64> {
    match positive_decimal(n)? {
        (1, exponent) => u64::try_from(exponent.checked_neg()?).ok(),
        _ => None,
    }
}

/// `n` as `mantissa · 10^exponent` with a mantissa not divisible by 10, from the decimal it is
/// written as; `None` unless it is positive and the mantissa fits in `u128`.
fn positive_decimal(n: &serde_json::Number) -> Option<(u128, i64)> {
    let text: String = n.to_string();
    let (written, mut exponent): (&str, i64) = match text.split_once(['e', 'E']) {
        Some((written, exponent)) => (written, exponent.parse().ok()?),
        None => (text.as_str(), 0),
    };
    let (whole, fraction): (&str, &str) = written.split_once('.').unwrap_or((written, ""));
    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut mantissa: u128 = format!("{whole}{fraction}").parse().ok()?;
    exponent = exponent.checked_sub(i64::try_from(fraction.len()).ok()?)?;
    if mantissa == 0 {
        return None;
    }
    while mantissa.is_multiple_of(10) {
        mantissa /= 10;
        exponent = exponent.checked_add(1)?;
    }
    Some((mantissa, exponent))
}

/// Greatest common divisor (Euclid).
fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::{
        JsonEqKey, cmp_num, is_integer, is_multiple_of, json_equal, json_hash,
        least_common_multiple,
    };
    use crate::json_schema::IntegerSemantics;
    use serde_json::{Number, Value, json};
    use std::cmp::Ordering;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;

    fn num(text: &str) -> Number {
        serde_json::from_str(text).expect("valid JSON number")
    }

    fn hash_of(value: &Value) -> u64 {
        let mut hasher: DefaultHasher = DefaultHasher::new();
        json_hash(value, &mut hasher);
        hasher.finish()
    }

    #[test]
    fn cmp_num_integers_beyond_f64_precision() {
        let expected: Ordering = Ordering::Less;
        let actual: Ordering = cmp_num(&num("9007199254740992"), &num("9007199254740993"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_u64_above_i64_max_with_negative() {
        let expected: Ordering = Ordering::Greater;
        let actual: Ordering = cmp_num(&num("18446744073709551615"), &num("-1"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_integer_and_equal_float() {
        let expected: Ordering = Ordering::Equal;
        let actual: Ordering = cmp_num(&num("1"), &num("1.0"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_integer_below_float() {
        let expected: Ordering = Ordering::Less;
        let actual: Ordering = cmp_num(&num("-3"), &num("-2.0001"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_float_above_integer() {
        let expected: Ordering = Ordering::Greater;
        let actual: Ordering = cmp_num(&num("300.5"), &num("300"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_integer_that_rounds_onto_float_is_greater() {
        // 2^53 + 1 rounds to the double 2^53, but is greater than it.
        let expected: Ordering = Ordering::Greater;
        let actual: Ordering = cmp_num(&num("9007199254740993"), &num("9007199254740992.0"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_float_beyond_u64_above_u64_max() {
        let expected: Ordering = Ordering::Greater;
        let actual: Ordering = cmp_num(&num("1e20"), &num("18446744073709551615"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_floats() {
        let expected: Ordering = Ordering::Less;
        let actual: Ordering = cmp_num(&num("0.6"), &num("1.1"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn cmp_num_equal_large_floats() {
        let expected: Ordering = Ordering::Equal;
        let actual: Ordering = cmp_num(&num("9.727837981879871e+26"), &num("9.727837981879871e26"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_integer_numeric_accepts_zero_fraction_float() {
        let expected: bool = true;
        let actual: bool = is_integer(&num("1.0"), IntegerSemantics::Numeric);
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_integer_lexical_rejects_zero_fraction_float() {
        let expected: bool = false;
        let actual: bool = is_integer(&num("1.0"), IntegerSemantics::Lexical);
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_integer_lexical_accepts_u64_above_i64_max() {
        let expected: bool = true;
        let actual: bool = is_integer(&num("18446744073709551615"), IntegerSemantics::Lexical);
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_integer_numeric_accepts_bignum() {
        let expected: bool = true;
        let actual: bool = is_integer(
            &num("12345678910111213141516171819202122232425262728293031"),
            IntegerSemantics::Numeric,
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_integer_numeric_rejects_fraction() {
        let expected: bool = false;
        let actual: bool = is_integer(&num("1.5"), IntegerSemantics::Numeric);
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_integer_accepts_negative_i64() {
        let expected: bool = true;
        let actual: bool = is_integer(&num("-7"), IntegerSemantics::Lexical);
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_integers() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("10"), &num("2")),
            is_multiple_of(&num("7"), &num("2")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_negative_integers() {
        let expected: bool = true;
        let actual: bool = is_multiple_of(&num("-9"), &num("3"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_divisor_only_for_zero() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("0"), &num("0")),
            is_multiple_of(&num("1"), &num("0")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_float_divisor_only_for_zero() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("0.0"), &num("0.0")),
            is_multiple_of(&num("1.5"), &num("0.0")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_is_multiple_of_anything() {
        let expected: bool = true;
        let actual: bool = is_multiple_of(&num("0"), &num("1.5"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_float_by_float() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("4.5"), &num("1.5")),
            is_multiple_of(&num("35"), &num("1.5")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_small_decimal_is_exact() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("0.0075"), &num("0.0001")),
            is_multiple_of(&num("0.00751"), &num("0.0001")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_tenth_is_decimal_not_binary() {
        let expected: bool = true;
        let actual: bool = is_multiple_of(&num("0.3"), &num("0.1"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_huge_float_by_irregular_decimal_is_false() {
        let expected: bool = false;
        let actual: bool = is_multiple_of(&num("1e308"), &num("0.123456789"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_huge_float_by_half_is_true() {
        let expected: bool = true;
        let actual: bool = is_multiple_of(&num("1e308"), &num("0.5"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_integer_by_tiny_decimal() {
        let expected: bool = true;
        let actual: bool = is_multiple_of(&num("12391239123"), &num("1e-8"));
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_zero_fraction_float_by_integer() {
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("10.0"), &num("2")),
            is_multiple_of(&num("10.0"), &num("4")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn multiple_of_integer_by_larger_decimal_exponent() {
        // 2.5e2 is 250: 2500 is 10 times it, 2600 is not a whole multiple.
        let expected: (bool, bool) = (true, false);
        let actual: (bool, bool) = (
            is_multiple_of(&num("2500"), &num("2.5e2")),
            is_multiple_of(&num("2600"), &num("2.5e2")),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_equal_integer_and_float() {
        let expected: bool = true;
        let actual: bool = json_equal(&json!(1), &json!(1.0));
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_equal_nested_numbers() {
        let expected: bool = true;
        let actual: bool = json_equal(
            &json!({"a": [0, {"b": -2}]}),
            &json!({"a": [0.0, {"b": -2.0}]}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_equal_distinguishes_kinds() {
        let expected: (bool, bool, bool) = (false, false, false);
        let actual: (bool, bool, bool) = (
            json_equal(&json!(0), &json!(false)),
            json_equal(&json!(1), &json!(true)),
            json_equal(&json!(null), &json!(0)),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_equal_different_lengths() {
        let expected: (bool, bool) = (false, false);
        let actual: (bool, bool) = (
            json_equal(&json!([1]), &json!([1, 1])),
            json_equal(&json!({"a": 1}), &json!({"a": 1, "b": 1})),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_equal_scalars_of_one_kind() {
        let expected: [bool; 8] = [true, true, false, true, false, true, false, false];
        let actual: [bool; 8] = [
            json_equal(&json!(null), &json!(null)),
            json_equal(&json!(true), &json!(true)),
            json_equal(&json!(true), &json!(false)),
            json_equal(&json!(-3), &json!(-3.0)),
            json_equal(&json!(2), &json!(2.5)),
            json_equal(&json!("é"), &json!("é")),
            json_equal(&json!("a"), &json!("b")),
            json_equal(&json!([]), &json!({})),
        ];
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_hash_scalar_and_one_element_array_differ() {
        let expected: bool = false;
        let actual: bool = hash_of(&json!("a")) == hash_of(&json!(["a"]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_equal_different_keys() {
        let expected: bool = false;
        let actual: bool = json_equal(&json!({"a": 1}), &json!({"b": 1}));
        assert_eq!(expected, actual);
    }

    /// `depth` nested single-element arrays around `1`, built without recursion.
    fn deep_array(depth: usize) -> Value {
        let mut deep: Value = json!(1);
        for _ in 0..depth {
            deep = Value::Array(vec![deep]);
        }
        deep
    }

    /// Drops a value without recursion (`Value`'s own `Drop` recurses).
    fn drop_iteratively(value: Value) {
        let mut stack: Vec<Value> = vec![value];
        while let Some(mut v) = stack.pop() {
            match &mut v {
                Value::Array(items) => stack.append(items),
                Value::Object(map) => stack.extend(std::mem::take(map).into_iter().map(|(_, v)| v)),
                _ => {}
            }
        }
    }

    #[test]
    fn json_equal_deep_nesting_does_not_overflow() {
        let a: Value = deep_array(100_000);
        let b: Value = deep_array(100_000);
        let expected: bool = true;
        let actual: bool = json_equal(&a, &b);
        drop_iteratively(a);
        drop_iteratively(b);
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_hash_integer_and_float_agree() {
        let expected: u64 = hash_of(&json!([1, {"a": -2}]));
        let actual: u64 = hash_of(&json!([1.0, {"a": -2.0}]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_hash_large_whole_float_and_u64_agree() {
        let expected: u64 = hash_of(&json!(9_007_199_254_740_992_u64));
        let actual: u64 = hash_of(&json!(9_007_199_254_740_992.0_f64));
        assert_eq!(expected, actual);
    }

    #[test]
    fn json_eq_key_finds_duplicates_by_value() {
        let values: Vec<Value> = vec![json!({"a": 1, "b": 2}), json!({"b": 2.0, "a": 1})];
        let set: std::collections::HashSet<JsonEqKey<'_, Value>> =
            values.iter().map(JsonEqKey).collect();
        let expected: usize = 1;
        let actual: usize = set.len();
        assert_eq!(expected, actual);
    }

    fn lcm_of(values: &[Value]) -> Option<String> {
        let numbers: Vec<&Number> = values.iter().filter_map(Value::as_number).collect();
        least_common_multiple(&numbers).map(|n| n.to_string())
    }

    #[test]
    fn least_common_multiple_of_integers() {
        let expected: Option<String> = Some("12".to_string());
        let actual: Option<String> = lcm_of(&[json!(4), json!(6)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_keeps_a_value_that_divides_by_the_others() {
        let expected: Option<String> = Some("4".to_string());
        let actual: Option<String> = lcm_of(&[json!(2), json!(4), json!(2)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_of_one_value_is_itself() {
        let expected: Option<String> = Some("0.1".to_string());
        let actual: Option<String> = lcm_of(&[json!(0.1)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_of_decimals_is_exact() {
        let expected: Option<String> = Some("1.5".to_string());
        let actual: Option<String> = lcm_of(&[json!(0.5), json!(0.3)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_of_decimal_and_integer() {
        let expected: Option<String> = Some("6".to_string());
        let actual: Option<String> = lcm_of(&[json!(1.5), json!(2)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_of_decimals_with_a_whole_result() {
        let expected: Option<String> = Some("1".to_string());
        let actual: Option<String> = lcm_of(&[json!(0.2), json!(0.5)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_of_large_powers_of_ten() {
        let expected: Option<String> = Some("600".to_string());
        let actual: Option<String> = lcm_of(&[json!(200), json!(300)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_of_none_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = lcm_of(&[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_rejects_a_non_positive_value() {
        let expected: Option<String> = None;
        let actual: Option<String> = lcm_of(&[json!(2), json!(-3)]);
        assert_eq!(expected, actual);
    }

    /// 17 · 1234567890123456789 = 20987654132098765413 overflows `u64`, and an `f64` would round
    /// it.
    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn least_common_multiple_beyond_u64_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = lcm_of(&[json!(17), json!(1_234_567_890_123_456_789_u64)]);
        assert_eq!(expected, actual);
    }

    /// The exact result is 5250000000000000.7, which an `f64` rounds to 5250000000000001.
    #[cfg(not(feature = "arbitrary-precision"))]
    #[test]
    fn least_common_multiple_beyond_f64_precision_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = lcm_of(&[json!(0.300_000_000_000_000_04), json!(0.7)]);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn least_common_multiple_beyond_u64_is_exact() {
        let expected: Option<String> = Some("20987654132098765413".to_string());
        let actual: Option<String> = lcm_of(&[json!(17), json!(1_234_567_890_123_456_789_u64)]);
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn least_common_multiple_beyond_f64_precision_is_exact() {
        let expected: Option<String> = Some("5250000000000000.7".to_string());
        let actual: Option<String> = lcm_of(&[json!(0.300_000_000_000_000_04), json!(0.7)]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn least_common_multiple_beyond_u128_is_none() {
        let expected: Option<String> = None;
        let actual: Option<String> = lcm_of(&[json!(1e-300), json!(1e300)]);
        assert_eq!(expected, actual);
    }
}
