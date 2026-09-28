//! Rustler-compatible value types and call-scoped term helpers.
//!
//! The default backend supports the complete helper surface in this module.
//! With `term-heap-kernel-migration`, resource destructor/down callbacks use
//! immutable semantic documents. [`Term::into_binary`] and dynamic term
//! predicates support that backend, as do the typed tuple codecs defined by
//! [`crate::Encoder`] and [`crate::Decoder`]. The list helpers,
//! [`ListIterator`], map helpers, [`MapIterator`], `atom::is_truthy`, Elixir
//! struct helpers, and the `tuple` module still require a legacy raw term.
//! Calling one of those helpers with a selected callback term panics before a
//! mixed legacy/selected term can be created or inspected.

use std::collections::{HashSet, VecDeque};
use std::ops::{Deref, DerefMut};

use dreamvm_term::{ReprView, Term as RawTerm};

#[cfg(feature = "big_integer")]
pub use crate::BigInt;
pub use crate::{Atom, Binary, Decoder, Encoder, LocalPid, NewBinary, OwnedBinary, Reference};
use crate::{Env, Error, NifResult, Term};

/// Rustler's Erlang-style option, encoding absence as `undefined`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErlOption<T>(Option<T>);

impl<T> ErlOption<T> {
    /// Wrap `Some(value)`.
    #[inline]
    pub fn some(value: T) -> Self {
        Self(Some(value))
    }

    /// Construct the absent value.
    #[inline]
    pub fn none() -> Self {
        Self(None)
    }
}

impl<T> Default for ErlOption<T> {
    #[inline]
    fn default() -> Self {
        Self(None)
    }
}

impl<T> From<Option<T>> for ErlOption<T> {
    #[inline]
    fn from(value: Option<T>) -> Self {
        Self(value)
    }
}

impl<T> From<ErlOption<T>> for Option<T> {
    #[inline]
    fn from(value: ErlOption<T>) -> Self {
        value.0
    }
}

impl<T> AsRef<Option<T>> for ErlOption<T> {
    #[inline]
    fn as_ref(&self) -> &Option<T> {
        &self.0
    }
}

impl<T> AsMut<Option<T>> for ErlOption<T> {
    #[inline]
    fn as_mut(&mut self) -> &mut Option<T> {
        &mut self.0
    }
}

impl<T> Deref for ErlOption<T> {
    type Target = Option<T>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for ErlOption<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T: PartialEq> PartialEq<Option<T>> for ErlOption<T> {
    #[inline]
    fn eq(&self, other: &Option<T>) -> bool {
        &self.0 == other
    }
}

impl<T: PartialEq> PartialEq<ErlOption<T>> for Option<T> {
    #[inline]
    fn eq(&self, other: &ErlOption<T>) -> bool {
        self == &other.0
    }
}

impl<T: PartialOrd> PartialOrd<Option<T>> for ErlOption<T> {
    #[inline]
    fn partial_cmp(&self, other: &Option<T>) -> Option<std::cmp::Ordering> {
        self.0.partial_cmp(other)
    }
}

impl<T: PartialOrd> PartialOrd<ErlOption<T>> for Option<T> {
    #[inline]
    fn partial_cmp(&self, other: &ErlOption<T>) -> Option<std::cmp::Ordering> {
        self.partial_cmp(&other.0)
    }
}

/// A value using Elixir truthiness: only `false` and `nil` decode as false.
pub struct Truthy(pub(crate) bool);

/// An iterator over the cells of a BEAM list.
///
/// Construct it by decoding a term or calling [`Term::into_list_iterator`].
/// Like Rustler 0.37, reaching an improper tail panics at the NIF boundary.
/// Selected calls traverse the immutable call document and root each cell in
/// the same arena; an improper tail retains Rustler's iterator panic.
pub struct ListIterator<'a> {
    term: Term<'a>,
}

impl<'a> ListIterator<'a> {
    #[inline]
    fn new(term: Term<'a>) -> Option<Self> {
        term.is_list().then_some(Self { term })
    }
}

impl<'a> Iterator for ListIterator<'a> {
    type Item = Term<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let env = self.term.get_env();
        if let Some(selected) = self.term.selected() {
            if let Some((head, tail)) = selected.cons_head_tail() {
                let head = Term::from_selected(env, head);
                self.term = Term::from_selected(env, tail);
                return Some(head);
            }
            if selected.kind_name() == "nil" {
                return None;
            }
            panic!("list iterator found improper list");
        }
        match self.term.raw().view() {
            ReprView::Cons(head, tail) => {
                let head = Term::from_raw(env, head.clone());
                self.term = Term::from_raw(env, tail.clone());
                Some(head)
            }
            ReprView::Nil => None,
            _ => panic!("list iterator found improper list"),
        }
    }
}

impl<'a> Decoder<'a> for ListIterator<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Self::new(term).ok_or(Error::BadArg)
    }
}

#[inline]
fn raw_map_pairs(term: Term<'_>) -> Option<Vec<(RawTerm, RawTerm)>> {
    match term.raw().view() {
        ReprView::Map(map) => Some(map.iter().cloned().collect()),
        ReprView::HamtMap(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        _ => None,
    }
}

/// A double-ended iterator over one map's key-value pairs.
///
/// Construct it with [`MapIterator::new`] or decode it directly as a normal
/// NIF argument. Map iteration order is deliberately unspecified by OTP and
/// can differ between stock BEAM and DREAM. Within one iterator, forward and
/// reverse traversal share one stable order and mixed [`Iterator::next`] and
/// [`DoubleEndedIterator::next_back`] calls yield every pair at most once.
///
/// DREAM snapshots the map's pairs when this iterator is constructed, so
/// construction takes O(map size) time and storage. The iterator and the
/// terms it yields remain tied to the normal NIF call and cannot cross threads.
/// This raw-term iterator is unavailable in selected resource callbacks;
/// construction panics before inspecting a selected document.
pub struct MapIterator<'a> {
    map: Term<'a>,
    pairs: VecDeque<(RawTerm, RawTerm)>,
}

impl<'a> MapIterator<'a> {
    /// Construct an iterator for `map`, or return `None` for another term.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected resource-callback document.
    pub fn new(map: Term<'a>) -> Option<MapIterator<'a>> {
        let pairs = raw_map_pairs(map)?;
        Some(Self {
            map,
            pairs: pairs.into(),
        })
    }

    #[inline]
    fn root_pair(&self, pair: (RawTerm, RawTerm)) -> (Term<'a>, Term<'a>) {
        let env = self.map.get_env();
        (Term::from_raw(env, pair.0), Term::from_raw(env, pair.1))
    }
}

impl<'a> Iterator for MapIterator<'a> {
    type Item = (Term<'a>, Term<'a>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.pairs.pop_front().map(|pair| self.root_pair(pair))
    }
}

impl DoubleEndedIterator for MapIterator<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.pairs.pop_back().map(|pair| self.root_pair(pair))
    }
}

impl<'a> Decoder<'a> for MapIterator<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Self::new(term).ok_or(Error::BadArg)
    }
}

#[inline]
fn raw_map_get<'a>(map: &'a RawTerm, key: &RawTerm) -> Option<&'a RawTerm> {
    match map.view() {
        ReprView::Map(map) => map
            .iter()
            .find_map(|(candidate, value)| (candidate == key).then_some(value)),
        ReprView::HamtMap(map) => map.get(key),
        _ => None,
    }
}

#[inline]
fn map_from_exact_pairs<'a>(env: Env<'a>, pairs: Vec<(RawTerm, RawTerm)>) -> NifResult<Term<'a>> {
    // `enif_make_map_from_arrays` rejects duplicate BEAM keys. Detect against
    // exact term equality before DREAM's ordinary map constructor can
    // canonicalize and de-duplicate them.
    let mut seen = HashSet::with_capacity(pairs.len());
    for (key, _) in &pairs {
        if !seen.insert(key) {
            return Err(Error::BadArg);
        }
    }
    Ok(Term::from_raw(env, RawTerm::map_from_pairs(pairs)))
}

impl<'a> Term<'a> {
    /// Decode a binary directly or flatten an iolist into one binary.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is neither a binary nor a
    /// valid iolist (see [`Binary::from_term`] and [`Binary::from_iolist`],
    /// the two paths this dispatches to).
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn decode_as_binary(self) -> NifResult<Binary<'a>> {
        if self.is_binary() {
            Binary::from_term(self)
        } else {
            Binary::from_iolist(self)
        }
    }

    /// Inspect this term as a binary without accepting iodata.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a binary (see
    /// [`Binary::from_term`]); a proper iolist that is not itself a binary
    /// is also rejected, unlike the legacy-only iodata-flattening helper.
    #[inline]
    pub fn into_binary(self) -> NifResult<Binary<'a>> {
        Binary::from_term(self)
    }

    /// Construct the empty list in `env`.
    ///
    #[inline]
    pub fn list_new_empty(env: Env<'a>) -> Term<'a> {
        match env.term_backend {
            crate::CallTermBackend::Legacy => Term::from_raw(env, RawTerm::nil()),
            crate::CallTermBackend::Selected => {
                Term::from_selected(env, std::sync::Arc::new(crate::SelectedCallTerm::Nil))
            }
        }
    }

    /// Iterate over this list's cells.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a proper list
    /// (`ListIterator::new` returns `None` for anything but nil or a cons
    /// cell chain).
    ///
    /// # Panics
    ///
    /// Panics on an improper tail, as Rustler's list iterator does.
    #[inline]
    pub fn into_list_iterator(self) -> NifResult<ListIterator<'a>> {
        ListIterator::new(self).ok_or(Error::BadArg)
    }

    /// Return a proper list's length, or `BadArg` for another shape or an
    /// improper tail.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when the spine reaches anything other than
    /// nil (an improper tail or a non-list term), or when the length would
    /// overflow `usize`.
    ///
    #[inline]
    pub fn list_length(self) -> NifResult<usize> {
        if let Some(selected) = self.selected() {
            let mut cursor = std::sync::Arc::clone(selected);
            let mut length = 0_usize;
            loop {
                if cursor.kind_name() == "nil" {
                    return Ok(length);
                }
                let (_, tail) = cursor.cons_head_tail().ok_or(Error::BadArg)?;
                length = length.checked_add(1).ok_or(Error::BadArg)?;
                cursor = tail;
            }
        }
        let mut cursor = self.raw();
        let mut length = 0_usize;
        loop {
            match cursor.view() {
                ReprView::Nil => return Ok(length),
                ReprView::Cons(_, tail) => {
                    length = length.checked_add(1).ok_or(Error::BadArg)?;
                    cursor = tail;
                }
                _ => return Err(Error::BadArg),
            }
        }
    }

    /// Split one cons cell into its head and tail.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a cons cell (nil or
    /// any non-list term).
    ///
    #[inline]
    pub fn list_get_cell(self) -> NifResult<(Term<'a>, Term<'a>)> {
        if let Some(selected) = self.selected() {
            let (head, tail) = selected.cons_head_tail().ok_or(Error::BadArg)?;
            let env = self.get_env();
            return Ok((
                Term::from_selected(env, head),
                Term::from_selected(env, tail),
            ));
        }
        match self.raw().view() {
            ReprView::Cons(head, tail) => {
                let env = self.get_env();
                Ok((
                    Term::from_raw(env, head.clone()),
                    Term::from_raw(env, tail.clone()),
                ))
            }
            _ => Err(Error::BadArg),
        }
    }

    /// Reverse a proper list.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when the spine reaches anything other than
    /// nil (an improper tail or a non-list term).
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected callback document.
    #[inline]
    pub fn list_reverse(self) -> NifResult<Term<'a>> {
        let mut reversed = RawTerm::nil();
        let mut cursor = self.raw();
        loop {
            match cursor.view() {
                ReprView::Nil => return Ok(Term::from_raw(self.get_env(), reversed)),
                ReprView::Cons(head, tail) => {
                    reversed = RawTerm::cons(head.clone(), reversed);
                    cursor = tail;
                }
                _ => return Err(Error::BadArg),
            }
        }
    }

    /// Prepend one encoded head, permitting either a proper or improper tail.
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback because this constructor requires
    /// legacy raw terms for both values.
    #[inline]
    pub fn list_prepend(self, head: impl Encoder) -> Term<'a> {
        let env = self.get_env();
        let head = head.encode(env);
        Term::from_raw(env, RawTerm::cons(head.raw().clone(), self.raw().clone()))
    }

    /// Construct an empty map in `env`.
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback because this constructor requires
    /// the legacy raw-term backend.
    #[inline]
    pub fn map_new(env: Env<'a>) -> Term<'a> {
        Term::from_raw(env, RawTerm::map_from_pairs(Vec::new()))
    }

    /// Construct a map from parallel key/value arrays.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `keys` and `values` have different
    /// lengths, or when `keys` contains a duplicate under exact term
    /// equality (matching `enif_make_map_from_arrays`, which rejects
    /// duplicate keys rather than silently keeping the last one).
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback before converting encoded values
    /// to legacy raw terms.
    #[inline]
    pub fn map_from_arrays(
        env: Env<'a>,
        keys: &[impl Encoder],
        values: &[impl Encoder],
    ) -> NifResult<Term<'a>> {
        if keys.len() != values.len() {
            return Err(Error::BadArg);
        }
        let keys: Vec<_> = keys
            .iter()
            .map(|key| key.encode(env).raw().clone())
            .collect();
        let values: Vec<_> = values
            .iter()
            .map(|value| value.encode(env).raw().clone())
            .collect();
        map_from_exact_pairs(env, keys.into_iter().zip(values).collect())
    }

    /// Construct a map from already encoded parallel term arrays.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `keys` and `values` have different
    /// lengths, or when `keys` contains a duplicate under exact term
    /// equality.
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback before inspecting the term
    /// arrays as legacy raw terms.
    #[inline]
    pub fn map_from_term_arrays(
        env: Env<'a>,
        keys: &[Term<'a>],
        values: &[Term<'a>],
    ) -> NifResult<Term<'a>> {
        if keys.len() != values.len() {
            return Err(Error::BadArg);
        }
        map_from_exact_pairs(
            env,
            keys.iter()
                .zip(values)
                .map(|(key, value)| (key.raw().clone(), value.raw().clone()))
                .collect(),
        )
    }

    /// Construct a map from encoded pairs.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `pairs` contains a duplicate key under
    /// exact term equality.
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback before converting encoded pairs
    /// to legacy raw terms.
    #[inline]
    pub fn map_from_pairs(
        env: Env<'a>,
        pairs: &[(impl Encoder, impl Encoder)],
    ) -> NifResult<Term<'a>> {
        let pairs = pairs
            .iter()
            .map(|(key, value)| {
                (
                    key.encode(env).raw().clone(),
                    value.encode(env).raw().clone(),
                )
            })
            .collect();
        map_from_exact_pairs(env, pairs)
    }

    /// Return the value for an exact map key.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a map, or when the
    /// encoded `key` is not present under exact term equality.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected callback document as a legacy map.
    #[inline]
    pub fn map_get(self, key: impl Encoder) -> NifResult<Term<'a>> {
        let env = self.get_env();
        let key = key.encode(env);
        raw_map_get(self.raw(), key.raw())
            .cloned()
            .map(|value| Term::from_raw(env, value))
            .ok_or(Error::BadArg)
    }

    /// Return this map's number of entries.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a map.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected callback document as a legacy map.
    #[inline]
    pub fn map_size(self) -> NifResult<usize> {
        match self.raw().view() {
            ReprView::Map(map) => Ok(map.len()),
            ReprView::HamtMap(map) => Ok(map.len()),
            _ => Err(Error::BadArg),
        }
    }

    /// Return a map with `key` inserted or replaced.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a map.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected callback document or encoded value
    /// as a legacy raw term.
    #[inline]
    pub fn map_put(self, key: impl Encoder, value: impl Encoder) -> NifResult<Term<'a>> {
        let env = self.get_env();
        let key = key.encode(env).raw().clone();
        let value = value.encode(env).raw().clone();
        let mut pairs = raw_map_pairs(self).ok_or(Error::BadArg)?;
        pairs.retain(|(candidate, _)| candidate != &key);
        pairs.push((key, value));
        Ok(Term::from_raw(env, RawTerm::map_from_pairs(pairs)))
    }

    /// Return a map without `key`; a missing key leaves the same map value.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a map.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected callback document or encoded key as
    /// a legacy raw term.
    #[inline]
    pub fn map_remove(self, key: impl Encoder) -> NifResult<Term<'a>> {
        let env = self.get_env();
        let key = key.encode(env).raw().clone();
        let mut pairs = raw_map_pairs(self).ok_or(Error::BadArg)?;
        pairs.retain(|(candidate, _)| candidate != &key);
        Ok(Term::from_raw(env, RawTerm::map_from_pairs(pairs)))
    }

    /// Replace an existing map key, returning `BadArg` when it is absent.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when this term is not a map, or when the
    /// encoded `key` is not already present under exact term equality.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected callback document or encoded value
    /// as a legacy raw term.
    #[inline]
    pub fn map_update(self, key: impl Encoder, new_value: impl Encoder) -> NifResult<Term<'a>> {
        let env = self.get_env();
        let key = key.encode(env).raw().clone();
        let value = new_value.encode(env).raw().clone();
        let mut pairs = raw_map_pairs(self).ok_or(Error::BadArg)?;
        let Some((_, current)) = pairs.iter_mut().find(|(candidate, _)| candidate == &key) else {
            return Err(Error::BadArg);
        };
        *current = value;
        Ok(Term::from_raw(env, RawTerm::map_from_pairs(pairs)))
    }
}

/// List-specific compatibility paths.
pub mod list {
    pub use super::ListIterator;
}

/// Atom codec compatibility paths.
pub mod atom {
    pub use crate::Atom;
    use crate::Term;

    crate::atoms! {
        /// Atom returned when a Rustler NIF panics.
        nif_panicked,
        /// Elixir's `nil` atom (distinct from the empty BEAM list).
        nil,
        /// The conventional Erlang `undefined` atom.
        undefined,
        /// The conventional success atom.
        ok,
        /// The conventional error atom.
        error,
        /// The `badarg` error-reason atom.
        badarg,
        /// The `false` atom. The suffix avoids Rust's keyword.
        false_ = "false",
        /// The `true` atom. The suffix avoids Rust's keyword.
        true_ = "true",
        /// Elixir's struct-marker map key.
        __struct__,
        /// Elixir range's first-value map key.
        first,
        /// Elixir range's last-value map key.
        last,
        /// Elixir range's step map key.
        step,
    }

    /// Apply BEAM truthiness: only `false` and `nil` are falsey.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected resource-callback document because
    /// this compatibility helper still requires a legacy raw term.
    #[inline]
    pub fn is_truthy(term: Term<'_>) -> bool {
        !matches!(
            term.raw().view(),
            dreamvm_term::ReprView::Atom(atom)
                if matches!(atom.atom().as_str(), "false" | "nil")
        )
    }
}

/// Elixir struct construction and inspection helpers.
pub mod elixir_struct {
    use crate::{Atom, Env, NifResult, Term};

    /// Return the module atom stored under an Elixir struct's `__struct__` key.
    ///
    /// Non-maps, maps without the marker, and non-atom marker values return
    /// `Error::BadArg`, matching Rustler.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `map` is not a map, has no `__struct__`
    /// key, or that key's value is not an atom.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected resource-callback document because
    /// the map helpers remain legacy-only.
    #[inline]
    pub fn get_ex_struct_name(map: Term<'_>) -> NifResult<Atom> {
        map.map_get(super::atom::__struct__())
            .and_then(Atom::from_term)
    }

    /// Construct an empty Elixir struct map for `struct_module`.
    ///
    /// Rustler treats the module name as Latin-1 here; names outside that
    /// range or beyond the atom limit return `Error::BadArg`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `struct_module` is not valid Latin-1,
    /// or is too long for the atom table (see [`Atom::from_str`]).
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback because map construction remains
    /// legacy-only.
    #[inline]
    pub fn make_ex_struct<'a>(env: Env<'a>, struct_module: &str) -> NifResult<Term<'a>> {
        let module = Atom::from_str(env, struct_module)?;
        Term::map_new(env).map_put(super::atom::__struct__(), module)
    }
}

/// Local-pid codec compatibility path.
pub mod local_pid {
    pub use crate::LocalPid;
}

/// Reference codec compatibility path.
pub mod reference {
    pub use crate::Reference;
}

/// Map construction compatibility paths.
pub mod map {
    pub use super::MapIterator;

    use crate::{Env, Term};

    /// Construct an empty map in `env`.
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback because map construction remains
    /// legacy-only.
    #[inline]
    pub fn map_new(env: Env<'_>) -> Term<'_> {
        Term::map_new(env)
    }
}

/// Tuple inspection and construction helpers.
pub mod tuple {
    use crate::{Env, Error, Term};

    /// Decode a tuple into call-scoped term handles.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `term` is not a tuple.
    ///
    /// # Panics
    ///
    /// Panics before inspecting a selected resource-callback document. Typed
    /// tuple decoding through [`crate::Decoder`] remains supported.
    pub fn get_tuple(term: Term<'_>) -> Result<Vec<Term<'_>>, Error> {
        let values = term.raw().as_tuple().ok_or(Error::BadArg)?;
        let env = term.get_env();
        Ok(values
            .iter()
            .map(|value| Term::from_raw(env, value.clone()))
            .collect())
    }

    /// Construct a tuple from call-scoped terms.
    ///
    /// # Panics
    ///
    /// Panics in a selected resource callback. Encode a Rust tuple through
    /// [`crate::Encoder`] for the supported selected path.
    pub fn make_tuple<'a>(env: Env<'a>, terms: &[Term<'_>]) -> Term<'a> {
        Term::from_raw(
            env,
            dreamvm_term::Term::tuple(terms.iter().map(|term| term.raw().clone()).collect()),
        )
    }
}

/// Path codec compatibility path.
pub mod path {}

/// Signed 128-bit integer codec compatibility path.
pub mod i128 {}

/// Primitive codec compatibility path.
#[doc(hidden)]
pub mod primitive {}

/// String codec compatibility path.
#[doc(hidden)]
pub mod string {}

/// Big-integer codec compatibility path.
#[cfg(feature = "big_integer")]
pub mod big_int {}

/// Truthiness codec compatibility path.
pub mod truthy {
    pub use super::Truthy;
}

/// Erlang-style option compatibility path.
pub mod erlang_option {
    pub use super::ErlOption;
}

/// Binary compatibility paths.
pub mod binary {
    pub use crate::{Binary, NewBinary, OwnedBinary};
}
