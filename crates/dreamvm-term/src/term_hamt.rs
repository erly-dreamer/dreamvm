//! Candidate `Term`-keyed adapter over the in-tree [`crate::otp_hamt`] kernel.
//!
//! This is tournament code, not production storage. Large DREAM maps are still
//! `imbl::HashMap`. The adapter exists so the A/B harness can measure the
//! kernel against `imbl` on the operations a production map owner performs;
//! the measurement and the open decision are in
//! `docs/perf/experiments/large-map-storage-kernel.md`.
//!
//! It keys the shared HAMT kernel by [`Term`] itself: routing uses the
//! kernel's fixed [`MapKeyHash64`] mixer over `Term`'s `=:=`-consistent
//! [`Hash`] impl, strict key identity is `Term`'s `Eq` (`=:=`), and key
//! comparison is `Term`'s `Ord` (the exact BEAM term order).
//!
//! Enumeration therefore follows the trie's routing order, the same class of
//! order C BEAM's hashmaps expose, rather than an ascending-term-order sort.
//! Exact sequence parity with C BEAM is impossible in principle - ERTS routes
//! on `ihash_mix64` over the raw tagged word, so its atom keys route by
//! atom-table index and its order is VM-run-local - and OTP documents map
//! enumeration order as undefined. What would be required is that every
//! enumeration surface agrees with every other and that the order is
//! hash-distributed rather than sorted.
//!
//! The surface deliberately mirrors the `imbl::HashMap` API so that a later
//! cutover would leave the representation-agnostic call sites that match on
//! `ReprView::HamtMap` compiling unchanged.

use core::cmp::Ordering;
use core::convert::Infallible;
use core::fmt;

use crate::otp_hamt::{
    BulkKeySemantics, Entry, InsertPolicy, KeySemantics, MapKeyHash64, OtpHamtMap, ValueIdentity,
};
use crate::term::Term;

/// `Term` key semantics for the shared HAMT kernel.
///
/// Both callbacks are infallible: `=:=` and the exact BEAM term order are
/// total functions on `Term`, and neither allocates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TermKeySemantics;

impl KeySemantics<Term> for TermKeySemantics {
    type Error = Infallible;
    type Workspace = ();

    fn strict_eq(&self, left: &Term, right: &Term, (): &mut ()) -> Result<bool, Infallible> {
        Ok(left == right)
    }

    fn compare(&self, left: &Term, right: &Term, (): &mut ()) -> Result<Ordering, Infallible> {
        Ok(left.cmp(right))
    }
}

impl BulkKeySemantics<Term> for TermKeySemantics {
    /// `Term`'s `Ord` is the exact comparison, so its `Equal` is exactly
    /// `=:=`: the same relation [`KeySemantics::strict_eq`] reports.
    fn strict_total_compare(
        &self,
        left: &Term,
        right: &Term,
        (): &mut (),
    ) -> Result<Ordering, Infallible> {
        Ok(left.cmp(right))
    }
}

/// Always path-copy on replace, matching `imbl`'s behaviour.
///
/// A cheaper identity would need physical storage identity for `Term`, which
/// immediates do not have. Reporting "not identical" is always sound and keeps
/// the A/B honest: both sides pay one path copy per replace.
struct TermValueIdentity;

impl ValueIdentity<Term> for TermValueIdentity {
    fn identical(&self, _stored: &Term, _incoming: &Term) -> bool {
        false
    }
}

fn key_hash(key: &Term) -> MapKeyHash64 {
    MapKeyHash64::hash(key)
}

/// Persistent large-map storage keyed by [`Term`].
#[derive(Clone, Default)]
pub(crate) struct TermHamt {
    inner: OtpHamtMap<Term, Term>,
}

impl TermHamt {
    /// An empty map.
    pub(crate) const fn new() -> Self {
        Self {
            inner: OtpHamtMap::new(),
        }
    }

    /// Number of key/value pairs.
    pub(crate) const fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether the map holds no pairs.
    pub(crate) const fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Borrow the value stored under `key`, if any.
    pub(crate) fn get(&self, key: &Term) -> Option<&Term> {
        self.entry(key).map(Entry::value)
    }

    /// Borrow the stored key and value under `key`, if any.
    ///
    /// The stored key is the one the map retains, which `=:=` the probe but
    /// may be a different physical value.
    pub(crate) fn get_key_value(&self, key: &Term) -> Option<(&Term, &Term)> {
        self.entry(key).map(|entry| (entry.key(), entry.value()))
    }

    /// Whether `key` is present.
    pub(crate) fn contains_key(&self, key: &Term) -> bool {
        self.entry(key).is_some()
    }

    fn entry(&self, key: &Term) -> Option<&Entry<Term, Term>> {
        self.inner
            .get_ref(key_hash(key), key, &TermKeySemantics, &mut ())
            .expect("Term HAMT lookup is infallible")
            .entry
    }

    /// Insert `key => value`, returning the replaced value if there was one.
    pub(crate) fn insert(&mut self, key: Term, value: Term) -> Option<Term> {
        let mutation = self
            .inner
            .insert(
                key_hash(&key),
                key,
                value,
                InsertPolicy::Put,
                &TermKeySemantics,
                &mut (),
                &TermValueIdentity,
            )
            .map_err(|error| error.into_parts().0)
            .expect("Term HAMT insert is infallible outside allocation failure")
            .into_parts();
        self.inner = mutation.map;
        mutation.previous.map(|entry| Entry::value(&entry).clone())
    }

    /// Remove `key`, returning its value if it was present.
    pub(crate) fn remove(&mut self, key: &Term) -> Option<Term> {
        let removal = self
            .inner
            .remove(key_hash(key), key, &TermKeySemantics, &mut ())
            .expect("Term HAMT removal is infallible");
        self.inner = removal.map;
        removal.removed.map(|entry| Entry::value(&entry).clone())
    }

    /// Iterate every pair in the trie's routing order.
    pub(crate) fn iter(&self) -> TermHamtIter<'_> {
        TermHamtIter {
            inner: self.inner.iter(),
        }
    }

    /// Iterate every key in the trie's routing order.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &Term> {
        self.inner.iter().map(Entry::key)
    }

    /// Iterate every value in the trie's routing order.
    pub(crate) fn values(&self) -> impl Iterator<Item = &Term> {
        self.inner.iter().map(Entry::value)
    }
}

/// Borrowing iterator over a [`TermHamt`] in routing order.
pub(crate) struct TermHamtIter<'a> {
    inner: crate::otp_hamt::OtpHamtIter<'a, Term, Term>,
}

impl<'a> Iterator for TermHamtIter<'a> {
    type Item = (&'a Term, &'a Term);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|entry| (entry.key(), entry.value()))
    }
}

impl<'a> IntoIterator for &'a TermHamt {
    type Item = (&'a Term, &'a Term);
    type IntoIter = TermHamtIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Owning iterator over a [`TermHamt`] in routing order.
pub(crate) struct TermHamtIntoIter {
    entries: std::vec::IntoIter<(Term, Term)>,
}

impl Iterator for TermHamtIntoIter {
    type Item = (Term, Term);

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

impl ExactSizeIterator for TermHamtIntoIter {}

impl IntoIterator for TermHamt {
    type Item = (Term, Term);
    type IntoIter = TermHamtIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        let entries: Vec<(Term, Term)> = self
            .inner
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        TermHamtIntoIter {
            entries: entries.into_iter(),
        }
    }
}

impl FromIterator<(Term, Term)> for TermHamt {
    fn from_iter<I: IntoIterator<Item = (Term, Term)>>(iter: I) -> Self {
        let mut map = Self::new();
        for (key, value) in iter {
            map.insert(key, value);
        }
        map
    }
}

impl Extend<(Term, Term)> for TermHamt {
    fn extend<I: IntoIterator<Item = (Term, Term)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert(key, value);
        }
    }
}

impl fmt::Debug for TermHamt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(value: i64) -> Term {
        Term::int(value)
    }

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
    }

    /// The A/B is only meaningful if the candidate is a correct map.
    #[test]
    fn candidate_agrees_with_a_btree_model_over_insert_replace_and_remove() {
        use std::collections::BTreeMap;

        let mut model: BTreeMap<i64, i64> = BTreeMap::new();
        let mut candidate = TermHamt::new();

        for step in 0..2_000_i64 {
            let key = (step * 7) % 512;
            let value = step;
            assert_eq!(
                candidate.insert(int(key), int(value)),
                model.insert(key, value).map(int),
                "replace must report the same previous value"
            );
            assert_eq!(candidate.len(), model.len());

            if step % 5 == 0 {
                let victim = (step * 3) % 512;
                assert_eq!(
                    candidate.remove(&int(victim)),
                    model.remove(&victim).map(int),
                    "removal must report the same value"
                );
                assert_eq!(candidate.len(), model.len());
            }
        }

        for key in 0..512_i64 {
            assert_eq!(
                candidate.get(&int(key)),
                model.get(&key).map(|value| int(*value)).as_ref()
            );
            assert_eq!(candidate.contains_key(&int(key)), model.contains_key(&key));
        }

        let mut enumerated: Vec<(i64, i64)> = candidate
            .iter()
            .map(|(key, value)| {
                (
                    key.as_int().expect("integer key"),
                    value.as_int().expect("integer value"),
                )
            })
            .collect();
        enumerated.sort_unstable();
        let expected: Vec<(i64, i64)> = model.into_iter().collect();
        assert_eq!(enumerated, expected, "the trie must retain every pair once");
    }

    /// Keys that are equal under the BEAM term order but not `=:=` stay
    /// distinct: `1` and `1.0` are different map keys.
    #[test]
    fn arithmetic_equal_keys_of_different_types_stay_distinct() {
        let mut map = TermHamt::new();
        map.insert(int(1), atom("integer"));
        map.insert(Term::float(1.0), atom("float"));

        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&int(1)), Some(&atom("integer")));
        assert_eq!(map.get(&Term::float(1.0)), Some(&atom("float")));
    }

    /// Enumeration is a hash order, not a sorted one: this is the property
    /// `ets_SUITE:make_lm_with_dollar/3` depends on and the sorted production
    /// snapshot cannot provide.
    #[test]
    fn enumeration_is_not_ascending_term_order() {
        let mut map = TermHamt::new();
        for key in 0..256_i64 {
            map.insert(int(key), int(key));
        }

        let keys: Vec<i64> = map
            .keys()
            .map(|key| key.as_int().expect("integer key"))
            .collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();

        assert_eq!(keys.len(), 256);
        assert_ne!(
            keys, sorted,
            "routing order over 256 distinct integer keys must not coincide with the sort"
        );
    }
}
