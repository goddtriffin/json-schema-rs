//! Interned strings and string slices: the keys, tags, ids and `validator` and `garde`
//! patterns `derive_support` keeps as
//! `&'static str` (DESIGN.md, *Schema generation*). Each distinct string, and each distinct slice
//! of them, is leaked once and reused by every later run, so memory is bounded by the distinct
//! names ever typed, not by the number of runs.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Everything interned so far.
#[derive(Default)]
struct Interned {
    strs: HashSet<&'static str>,
    slices: HashSet<&'static [&'static str]>,
    groups: HashSet<&'static [&'static [&'static str]]>,
}

static INTERNED: Mutex<Option<Interned>> = Mutex::new(None);

/// The interner, created on first use (a poisoned lock is still a consistent set: every insert
/// is one call).
fn interned() -> MutexGuard<'static, Option<Interned>> {
    INTERNED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `value` as a `&'static str`, leaked the first time it is seen.
pub(super) fn str(value: &str) -> &'static str {
    let mut guard = interned();
    let interned: &mut Interned = guard.get_or_insert_with(Interned::default);
    if let Some(found) = interned.strs.get(value) {
        return found;
    }
    let leaked: &'static str = Box::leak(value.to_owned().into_boxed_str());
    interned.strs.insert(leaked);
    leaked
}

/// `values` (already interned strings) as a `'static` slice, leaked the first time it is seen.
pub(super) fn slice(values: &[&'static str]) -> &'static [&'static str] {
    if values.is_empty() {
        return &[];
    }
    let mut guard = interned();
    let interned: &mut Interned = guard.get_or_insert_with(Interned::default);
    if let Some(found) = interned.slices.get(values) {
        return found;
    }
    let leaked: &'static [&'static str] = Box::leak(values.to_vec().into_boxed_slice());
    interned.slices.insert(leaked);
    leaked
}

/// `groups` (already interned slices) as a `'static` slice, leaked the first time it is seen.
pub(super) fn groups(values: &[&'static [&'static str]]) -> &'static [&'static [&'static str]] {
    if values.is_empty() {
        return &[];
    }
    let mut guard = interned();
    let interned: &mut Interned = guard.get_or_insert_with(Interned::default);
    if let Some(found) = interned.groups.get(values) {
        return found;
    }
    let leaked: &'static [&'static [&'static str]] = Box::leak(values.to_vec().into_boxed_slice());
    interned.groups.insert(leaked);
    leaked
}

#[cfg(test)]
mod tests {
    use super::{groups, slice, str};

    #[test]
    fn a_string_is_leaked_once() {
        let first: &'static str = str("from_rust_intern_test");
        let second: &'static str = str(&String::from("from_rust_intern_test"));
        assert!(std::ptr::eq(first, second));
    }

    #[test]
    fn a_slice_is_leaked_once() {
        let a: &'static str = str("a");
        let first: &'static [&'static str] = slice(&[a, str("b")]);
        let second: &'static [&'static str] = slice(&[str("a"), str("b")]);
        assert!(std::ptr::eq(first, second));
        let group: &'static [&'static [&'static str]] = groups(&[first]);
        assert!(std::ptr::eq(group, groups(&[second])));
        assert_eq!(slice(&[]), &[] as &[&str]);
    }
}
