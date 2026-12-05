//! Erlang standard and exact term ordering for ETF terms.
//!
//! Use standard order for Erlang numeric comparisons and ordered-set keys.
//! Use exact order for map keys. Both are independent of wire storage; they
//! can compare equal where structural [`Term`] equality distinguishes tags.
//!
//! # Cross-type order
//!
//! Ascending (smallest first), per the Erlang Reference Manual "Term
//! Comparisons" and OTP `erts/emulator/beam/erl_term.h`'s `*_DEF`
//! constants (cross-type order is by *descending* `_DEF` value, applied
//! via `j = b_tag - a_tag` in `erts_cmp_compound`,
//! `erts/emulator/beam/utils.c`):
//!
//! ```text
//! number < atom < reference < fun < port < pid
//!        < tuple < record < map < nil < list < bitstring
//! ```
//!
//! The `record` slot (between `tuple` and `map`) is the OTP-29
//! `RECORD_EXT` native record (`RECORD_DEF = 0x04`, between
//! `TUPLE_DEF = 0x05` and `MAP_DEF = 0x03`).
//!
//! # Within-type rules
//!
//! - **Numbers** compare by value across integer and float types
//!   (`1 < 2.0 < 3`). In *standard* order (the top-level order this
//!   function computes) an integer and a float of equal numeric value
//!   compare [`Equal`](Ordering::Equal): OTP's `erts_float_comp`
//!   returns 0 for them when the comparison is non-exact
//!   (`utils.c` `FLOAT_SMALL`/`SMALL_FLOAT`/`BIG_FLOAT`/`FLOAT_BIG`
//!   branches take the non-`exact` path). Bignums compare by value.
//! - **Atoms** compare by Unicode code-point order of the name
//!   (`erly_symbols::Atom` derives `Ord` over its `Arc<str>`, whose
//!   ordering is UTF-8 byte order == code-point order).
//! - **Tuples** compare by arity first, then element-by-element.
//! - **Lists** compare element-by-element (head then tail); a shorter
//!   proper list that is a prefix is less (its `nil` tail sorts before
//!   the longer list's next cons). Improper lists compare the tail term
//!   once the elements are exhausted.
//! - **Maps** compare by size first, then by keys in term order, then
//!   by the corresponding values. Map *keys* are compared in *exact*
//!   mode (where an integer key and a float key of equal value are
//!   distinct, integer ordered first); *values* inherit the ambient
//!   (standard) mode. See the exact-mode note below.
//! - **Bitstrings** (binaries and bit-shaped binaries) compare
//!   bit-by-bit, then by total bit length.
//!
//! # Exact mode (map keys)
//!
//! When comparing two maps, OTP compares their keys with an internal
//! `exact` flag set (`utils.c`, the flatmap `FLATMAP_*`/`SWITCH_EXACT_OFF_OP`
//! machinery): keys are compared exactly, values with the ambient flag.
//! In exact mode all integers sort before floats and `-0.0` sorts before
//! `0.0`. The flag threads through compound values.
//!
//! # Identities and native records
//!
//! - **Pid** compares serial, id, node, then creation, and **Port**
//!   compares node, creation, then id: the manual `Ord` impls in
//!   `erly_symbols`. OTP's runtime pid/port order additionally folds in
//!   node creation in ways that depend on distribution state; the
//!   structural order here is stable and total but is not claimed
//!   to be byte-identical to a specific running node.
//! - **Reference** compares node, then creation, then significant ID words
//!   from highest to lowest.
//! - **Fun**: external funs (`Export`) compare by module, function,
//!   arity; local funs (`NewFun`) by module, index, `old_uniq`, then
//!   free-variable count and the free variables; an external fun sorts
//!   greater than a local one (`utils.c`:
//!   "External funs compare greater than local ones").
//! - **Native record** compares module, name, `is_exported`
//!   (`false < true`), field arity, then field keys, then field values
//!   (`utils.c` `RECORD` branch).

#[cfg(test)]
use alloc::boxed::Box;
#[cfg(test)]
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
#[cfg(test)]
use std::thread_local;

use smallvec::SmallVec;

use crate::term::{BigInt, Export, Sign, Term};

/// Compare two [`Term`]s in Erlang standard term order.
///
/// This is the order used by `erlang:'<'/2`, `lists:sort/1`, and
/// `ordered_set` tables. It is a total order over every [`Term`]
/// variant: it never panics and returns [`Ordering::Equal`] exactly
/// when the two terms occupy the same position in the standard order
/// (which, for numbers, means equal *value* -- an integer and a float
/// of equal value compare `Equal` even though they are not `=:=`).
///
/// # Examples
///
/// ```
/// use std::cmp::Ordering;
/// use erly_etf::{compare_terms, EtfFloat, Term};
/// use erly_symbols::Atom;
///
/// // number < atom (cross-type order)
/// assert_eq!(
///     compare_terms(&Term::SmallInteger(1), &Term::Atom(Atom::known("a"))),
///     Ordering::Less
/// );
///
/// // integer and float of equal value compare Equal in standard order
/// let one_i = Term::SmallInteger(1);
/// let one_f = Term::Float(EtfFloat::try_from(1.0).unwrap());
/// assert_eq!(compare_terms(&one_i, &one_f), Ordering::Equal);
///
/// // 1 < 2.0 < 3 across integer/float types
/// let two_f = Term::Float(EtfFloat::try_from(2.0).unwrap());
/// assert_eq!(compare_terms(&one_i, &two_f), Ordering::Less);
/// assert_eq!(compare_terms(&two_f, &Term::SmallInteger(3)), Ordering::Less);
/// ```
///
/// # Limitation: flatmap *iteration* order on a live node
///
/// Map keys use exact order here, so atom keys sort by their *name*
/// (Unicode code-point order). A live node's pairwise map comparison
/// agrees: when two flatmaps differ in atom keys, OTP's
/// `compare_flatmap_atom_keys` (`utils.c`) resolves the difference by
/// the smallest unique atom *name*, exactly this comparator's result.
/// What is *not* recoverable from the term alone is a live node's
/// flatmap *iteration* order (`maps:to_list` / `maps:keys` of a small
/// map walk keys by the runtime atom-table index), but iteration
/// order is outside a comparator's contract, so nothing here diverges
/// from a running node on pairwise comparison. This comparator is
/// therefore the stable, reproducible choice.
pub fn compare_terms(a: &Term, b: &Term) -> Ordering {
    cmp(a, b, CompareMode::Standard)
}

/// Compare two [`Term`]s in OTP's exact-mode term order (map-key order).
///
/// Integers sort before floats, regardless of numeric value. Float order
/// distinguishes `-0.0 < 0.0`. Exactness extends through compound subterms,
/// including map values. Map keys use exact order in both comparators.
///
/// # Examples
///
/// ```
/// use std::cmp::Ordering;
/// use erly_etf::{compare_terms, compare_terms_exact, EtfFloat, Term};
///
/// let one_i = Term::SmallInteger(1);
/// let one_f = Term::Float(EtfFloat::try_from(1.0).unwrap());
/// assert_eq!(compare_terms(&one_i, &one_f), Ordering::Equal);
/// assert_eq!(compare_terms_exact(&one_i, &one_f), Ordering::Less);
/// assert_eq!(compare_terms_exact(&one_f, &one_i), Ordering::Greater);
/// ```
pub fn compare_terms_exact(a: &Term, b: &Term) -> Ordering {
    cmp(a, b, CompareMode::Exact)
}

/// Compare two [`Term`]s in OTP's `=:=` identity order: the same total
/// order as [`compare_terms_exact`] except that local funs compare by
/// fun-table identity (module, index, arity, 16-byte `uniq`, captures --
/// `erl_fun.c` `fun_cmp`, OTP `eq`'s `FUN_SUBTAG` branch) instead of the
/// entry's legacy `old_uniq` (OTP `cmp`'s local-fun branch). Its
/// `Ordering::Equal` is exactly [`terms_identical`](crate::terms_identical),
/// which lets map keys sort and match by identity with one comparator.
pub(crate) fn compare_terms_identity(a: &Term, b: &Term) -> Ordering {
    cmp(a, b, CompareMode::Identity)
}

/// Compare two [`Term`]s in the wire-key-identity order used by
/// `MAP_EXT` duplicate-key admission: like [`compare_terms_identity`]
/// everywhere except that hashmap comparison sorts pairs with
/// [`CompareMode::WireHashmapSortKey`], canonicalizing ordinary keys
/// while preserving the wire relative order of fun-collision ties --
/// the only wire distinction OTP's hash layout keeps between distinct
/// closures of one clause. Its `Ordering::Equal` is exactly
/// [`terms_wire_key_identical`](crate::terms_wire_key_identical).
pub(crate) fn compare_terms_wire_key_identity(a: &Term, b: &Term) -> Ordering {
    cmp(a, b, CompareMode::WireKeyIdentity)
}

/// Comparison semantics for the shared term comparator.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompareMode {
    /// Erlang standard term order: numerically equal integers and
    /// floats compare `Equal`.
    Standard,
    /// OTP's exact-number mode (`compare_terms_exact`, map keys in both
    /// ordering comparators): integers before floats, `-0.0` before
    /// `0.0`.
    Exact,
    /// OTP `=:=` identity (`compare_terms_identity`): exact numbers plus
    /// fun-table identity for local funs.
    Identity,
    /// Wire-key identity (`compare_terms_wire_key_identity`): identity
    /// semantics used for `MAP_EXT` duplicate-key admission.
    WireKeyIdentity,
    /// Sort-key comparator for wire hashmap admission: identity minus
    /// fun `uniq` (and legacy fields), so distinct closures of one
    /// clause tie and a stable merge sort preserves their wire relative
    /// order for the key comparison that follows.
    WireHashmapSortKey,
}

impl CompareMode {
    /// Whether numbers compare in OTP's exact mode (integers and floats
    /// of equal value stay distinct).
    fn exact_numbers(self) -> bool {
        !matches!(self, CompareMode::Standard)
    }

    /// Whether local funs compare by fun-table identity (both identity
    /// modes) instead of the entry's legacy `old_uniq` (the ordering
    /// modes).
    fn fun_table_identity(self) -> bool {
        matches!(self, CompareMode::Identity | CompareMode::WireKeyIdentity)
    }

    /// Map keys always sort in exact-number mode; identity additionally
    /// separates funs by identity.
    fn for_map_keys(self) -> CompareMode {
        match self {
            CompareMode::Standard => CompareMode::Exact,
            other => other,
        }
    }

    /// The comparator ordering the key pairs during a wire hashmap's
    /// merge sort: wire-key identity with ordinary keys canonicalized
    /// by a sort key that ignores fun `uniq`, so the only pairs left in
    /// wire order are the closure-collision ties OTP's hash layout
    /// distinguishes.
    fn sort_key_mode(self) -> CompareMode {
        match self {
            CompareMode::WireKeyIdentity => CompareMode::WireHashmapSortKey,
            other => other.for_map_keys(),
        }
    }
}

/// Indices sorted by the keys' order in `mode`, then by source position
/// for equal keys.
pub(crate) fn map_key_indices(pairs: &[(Term, Term)], mode: CompareMode) -> SmallVec<[usize; 8]> {
    let mut indices: SmallVec<[usize; 8]> = (0..pairs.len()).collect();
    indices.sort_unstable_by(|&a, &b| cmp(&pairs[a].0, &pairs[b].0, mode).then_with(|| a.cmp(&b)));
    indices
}

/// Cross-type rank: ascending Erlang standard order. Terms of different
/// rank order by rank; terms of equal rank fall to the within-type
/// rules.
fn type_rank(t: &Term) -> u8 {
    match t {
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) | Term::Float(_) => 0,
        Term::Atom(_) => 1,
        Term::Reference(_) => 2,
        Term::Export(_) | Term::NewFun(_) => 3,
        Term::Port(_) => 4,
        Term::Pid(_) => 5,
        Term::Tuple(_) => 6,
        Term::NativeRecord(_) => 7,
        Term::Map(_) => 8,
        Term::Nil => 9,
        Term::List { .. } => 10,
        Term::Binary(_) | Term::BitBinary(_) => 11,
    }
}

/// Follow empty list segments to the term they denote: a `Term::List`
/// with no elements is its tail, so `[]` spelled as a zero-length
/// segment with a nil tail compares identically to [`Term::Nil`].
pub(crate) fn peel_empty_segments(mut t: &Term) -> &Term {
    while let Term::List { elements, tail } = t {
        if elements.is_empty() {
            t = tail;
        } else {
            break;
        }
    }
    t
}

/// The full comparator. `mode` selects OTP's standard order, exact-number
/// order, or `=:=` identity; see [`CompareMode`].
fn cmp(a: &Term, b: &Term, mode: CompareMode) -> Ordering {
    let mut frames: SmallVec<[CompareFrame<'_>; 1]> =
        smallvec::smallvec![CompareFrame::Terms { a, b, mode }];
    let mut maps = Vec::new();
    let mut result = Ordering::Equal;

    while let Some(frame) = frames.pop() {
        match frame {
            CompareFrame::Terms { a, b, mode } => {
                // A zero-element list segment denotes its tail term (an
                // empty segment with a nil tail encodes as NIL_EXT and
                // denotes `[]`), so peel such segments before ranking;
                // otherwise the two spellings of `[]` compare apart.
                let a = peel_empty_segments(a);
                let b = peel_empty_segments(b);
                let rank = type_rank(a);
                let other_rank = type_rank(b);
                if rank != other_rank {
                    result = rank.cmp(&other_rank);
                    continue;
                }

                match (a, b) {
                    _ if rank == 0 => result = cmp_numbers(a, b, mode.exact_numbers()),
                    (Term::Atom(x), Term::Atom(y)) => result = x.cmp(y),
                    (Term::Reference(x), Term::Reference(y)) => result = x.cmp(y),
                    (Term::Export(x), Term::Export(y)) => result = cmp_export(x, y),
                    (Term::NewFun(x), Term::NewFun(y)) => {
                        if mode == CompareMode::WireHashmapSortKey {
                            // Sort key only: identity without the `uniq`
                            // bytes, so distinct closures of one clause tie
                            // and the stable merge sort keeps their wire
                            // relative order for the positional key
                            // comparison that follows.
                            result = x
                                .module
                                .cmp(&y.module)
                                .then_with(|| x.index.cmp(&y.index))
                                .then_with(|| x.arity.cmp(&y.arity))
                                .then_with(|| x.free_vars.len().cmp(&y.free_vars.len()));
                            if result == Ordering::Equal {
                                frames.push(CompareFrame::Sequence {
                                    a: &x.free_vars,
                                    b: &y.free_vars,
                                    index: 0,
                                    mode,
                                });
                            }
                        } else if mode.fun_table_identity() {
                            // `=:=` identity (OTP `eq`'s FUN_SUBTAG branch:
                            // fun-table entry identity, then the captures;
                            // `erl_fun.c` `fun_cmp` keys entries on module,
                            // index, arity, and the 16-byte `uniq`). The
                            // entry's legacy `old_index`/`old_uniq` and the
                            // creator pid are not identity: decoding into
                            // an existing fun-table entry re-encodes that
                            // entry's stored legacy fields, while a fresh
                            // stub entry keeps the wire's (`external.c`,
                            // NEW_FUN_EXT).
                            result = x
                                .module
                                .cmp(&y.module)
                                .then_with(|| x.index.cmp(&y.index))
                                .then_with(|| x.arity.cmp(&y.arity))
                                .then_with(|| x.uniq.cmp(&y.uniq))
                                .then_with(|| x.free_vars.len().cmp(&y.free_vars.len()));
                            if result == Ordering::Equal {
                                frames.push(CompareFrame::Sequence {
                                    a: &x.free_vars,
                                    b: &y.free_vars,
                                    index: 0,
                                    mode,
                                });
                            }
                        } else {
                            // Ordering per OTP `cmp`'s local-fun branch:
                            // module, index, the entry's legacy `old_uniq`,
                            // then free-variable count and the captures.
                            // The 16-byte `uniq` and `arity` decide
                            // fun-table identity (`erl_fun.c` `fun_cmp`), not
                            // order; `=:=` comparisons use
                            // [`CompareMode::Identity`].
                            result = x
                                .module
                                .cmp(&y.module)
                                .then_with(|| x.index.cmp(&y.index))
                                .then_with(|| x.old_uniq.cmp(&y.old_uniq))
                                .then_with(|| x.free_vars.len().cmp(&y.free_vars.len()));
                            if result == Ordering::Equal {
                                frames.push(CompareFrame::Sequence {
                                    a: &x.free_vars,
                                    b: &y.free_vars,
                                    index: 0,
                                    mode,
                                });
                            }
                        }
                    }
                    (Term::Export(_), Term::NewFun(_)) => result = Ordering::Greater,
                    (Term::NewFun(_), Term::Export(_)) => result = Ordering::Less,
                    (Term::Port(x), Term::Port(y)) => result = x.cmp(y),
                    (Term::Pid(x), Term::Pid(y)) => result = x.cmp(y),
                    (Term::Tuple(x), Term::Tuple(y)) => {
                        result = x.len().cmp(&y.len());
                        if result == Ordering::Equal {
                            frames.push(CompareFrame::Sequence {
                                a: x,
                                b: y,
                                index: 0,
                                mode,
                            });
                        }
                    }
                    (Term::NativeRecord(x), Term::NativeRecord(y)) => {
                        result = x
                            .module
                            .cmp(&y.module)
                            .then_with(|| x.name.cmp(&y.name))
                            .then_with(|| x.is_exported.cmp(&y.is_exported))
                            .then_with(|| x.fields.len().cmp(&y.fields.len()));
                        if result == Ordering::Equal {
                            for (left, right) in x.fields.iter().zip(&y.fields) {
                                result = left.0.cmp(&right.0);
                                if result != Ordering::Equal {
                                    break;
                                }
                            }
                        }
                        if result == Ordering::Equal {
                            frames.push(CompareFrame::RecordValues {
                                a: &x.fields,
                                b: &y.fields,
                                index: 0,
                                mode,
                            });
                        }
                    }
                    (Term::Map(x), Term::Map(y)) => {
                        result = x.len().cmp(&y.len());
                        if result == Ordering::Equal && !x.is_empty() {
                            let map = maps.len();
                            maps.push(MapCompare::new(x, y, mode));
                            frames.push(CompareFrame::Map(map));
                        }
                    }
                    (Term::Nil, Term::Nil) => result = Ordering::Equal,
                    (Term::List { .. }, Term::List { .. }) => {
                        result = Ordering::Equal;
                        frames.push(CompareFrame::List {
                            a: ListCursor::new(a),
                            b: ListCursor::new(b),
                            mode,
                        });
                    }
                    _ if rank == 11 => result = cmp_bitstring(a, b),
                    _ => unreachable!("same-rank terms not covered: {rank}"),
                }
            }
            CompareFrame::Sequence { a, b, index, mode } => {
                if result == Ordering::Equal && index < a.len() {
                    frames.push(CompareFrame::Sequence {
                        a,
                        b,
                        index: index + 1,
                        mode,
                    });
                    frames.push(CompareFrame::Terms {
                        a: &a[index],
                        b: &b[index],
                        mode,
                    });
                }
            }
            CompareFrame::RecordValues { a, b, index, mode } => {
                if result == Ordering::Equal && index < a.len() {
                    frames.push(CompareFrame::RecordValues {
                        a,
                        b,
                        index: index + 1,
                        mode,
                    });
                    frames.push(CompareFrame::Terms {
                        a: &a[index].1,
                        b: &b[index].1,
                        mode,
                    });
                }
            }
            CompareFrame::List { mut a, mut b, mode } => {
                if result != Ordering::Equal {
                    continue;
                }
                a.normalize();
                b.normalize();
                match (a.head(), b.head()) {
                    (Some(a_head), Some(b_head)) => {
                        a.advance();
                        b.advance();
                        frames.push(CompareFrame::List { a, b, mode });
                        frames.push(CompareFrame::Terms {
                            a: a_head,
                            b: b_head,
                            mode,
                        });
                    }
                    (None, None) => frames.push(CompareFrame::Terms {
                        a: a.tail,
                        b: b.tail,
                        mode,
                    }),
                    (None, Some(_)) => result = type_rank(a.tail).cmp(&10),
                    (Some(_), None) => result = 10.cmp(&type_rank(b.tail)),
                }
            }
            CompareFrame::Map(map) => {
                drive_map_comparison(map, &mut maps, &mut frames, &mut result);
            }
        }
    }

    debug_assert!(maps.is_empty());
    result
}

enum CompareFrame<'a> {
    Terms {
        a: &'a Term,
        b: &'a Term,
        mode: CompareMode,
    },
    Sequence {
        a: &'a [Term],
        b: &'a [Term],
        index: usize,
        mode: CompareMode,
    },
    RecordValues {
        a: &'a [(erly_symbols::Atom, Term)],
        b: &'a [(erly_symbols::Atom, Term)],
        index: usize,
        mode: CompareMode,
    },
    List {
        a: ListCursor<'a>,
        b: ListCursor<'a>,
        mode: CompareMode,
    },
    Map(usize),
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

fn float_value(t: &Term) -> Option<f64> {
    match t {
        Term::Float(f) => Some(f.value()),
        _ => None,
    }
}

fn cmp_numbers(a: &Term, b: &Term, exact: bool) -> Ordering {
    match (float_value(a), float_value(b)) {
        (Some(x), Some(y)) if exact => x.total_cmp(&y),
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        (None, None) => {
            let (an, am) = int_sign_mag(a);
            let (bn, bm) = int_sign_mag(b);
            cmp_int_int(an, am.as_slice(), bn, bm.as_slice())
        }
        (None, Some(y)) => {
            if exact {
                // Exact mode: an integer always sorts before a float.
                Ordering::Less
            } else {
                let (an, am) = int_sign_mag(a);
                cmp_int_float(an, am.as_slice(), y)
            }
        }
        (Some(x), None) => {
            if exact {
                Ordering::Greater
            } else {
                let (bn, bm) = int_sign_mag(b);
                cmp_int_float(bn, bm.as_slice(), x).reverse()
            }
        }
    }
}

pub(crate) enum IntegerMagnitude<'a> {
    Inline([u8; 8]),
    /// Borrowed bignum digits, trimmed of high-order zero bytes once at
    /// construction so [`Self::as_slice`] is a direct projection.
    Borrowed(&'a [u8]),
}

impl IntegerMagnitude<'_> {
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline(bytes) => trim(bytes),
            Self::Borrowed(bytes) => bytes,
        }
    }
}

/// Normalize an integer-valued term to `(negative, little-endian
/// magnitude)`. The magnitude has no high-order zero bytes; a zero
/// value is `(false, [])`.
pub(crate) fn int_sign_mag(t: &Term) -> (bool, IntegerMagnitude<'_>) {
    let (negative, magnitude) = match t {
        Term::SmallInteger(v) => {
            let mut bytes = [0_u8; 8];
            bytes[0] = *v;
            (false, IntegerMagnitude::Inline(bytes))
        }
        Term::Integer(v) => (
            *v < 0,
            IntegerMagnitude::Inline((*v as i64).unsigned_abs().to_le_bytes()),
        ),
        Term::BigInt(BigInt { sign, digits }) => (
            matches!(sign, Sign::Negative),
            IntegerMagnitude::Borrowed(trim(digits)),
        ),
        _ => unreachable!("int_sign_mag on non-integer term"),
    };
    if magnitude.as_slice().is_empty() {
        (false, magnitude)
    } else {
        (negative, magnitude)
    }
}

fn cmp_int_int(an: bool, am: &[u8], bn: bool, bm: &[u8]) -> Ordering {
    match (an, bn) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => cmp_mag(am, bm),
        (true, true) => cmp_mag(am, bm).reverse(),
    }
}

/// Compare two little-endian magnitudes by value. Tolerates
/// non-normalized inputs (trims high-order zeros first).
fn cmp_mag(a: &[u8], b: &[u8]) -> Ordering {
    let a = trim(a);
    let b = trim(b);
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn trim(mut m: &[u8]) -> &[u8] {
    while let Some((&0, rest)) = m.split_last() {
        m = rest;
    }
    m
}

/// Compare an integer (sign + little-endian magnitude) to a finite
/// float, exactly (no precision loss for large magnitudes).
fn cmp_int_float(int_neg: bool, int_mag: &[u8], f: f64) -> Ordering {
    if f == 0.0 {
        return if int_mag.is_empty() {
            Ordering::Equal
        } else if int_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if int_mag.is_empty() {
        // Integer is zero, float is non-zero.
        return if f > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    let (fneg, mant, exp) = decompose_f64(f);
    if int_neg != fneg {
        return if int_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    // Same sign: compare magnitudes |int| vs mant * 2^exp exactly by
    // shifting both to a common integer scale.
    //   |int| * 2^s  vs  mant * 2^t,  where s = max(0,-exp), t = max(0,exp).
    let s = if exp < 0 { (-exp) as u32 } else { 0 };
    let t = if exp >= 0 { exp as u32 } else { 0 };
    let mantissa = mant.to_le_bytes();
    let mc = cmp_shifted_mag(int_mag, s, &mantissa, t);
    if int_neg { mc.reverse() } else { mc }
}

/// Decompose a finite, non-zero `f64` into `(negative, mantissa, exp)`
/// such that the value equals `(-1)^negative * mantissa * 2^exp`, with
/// `mantissa` an exact integer.
fn decompose_f64(f: f64) -> (bool, u64, i32) {
    let bits = f.to_bits();
    let neg = (bits >> 63) & 1 == 1;
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    if raw_exp == 0 {
        // Subnormal: value = frac * 2^(-1074).
        (neg, frac, -1074)
    } else {
        // Normal: value = (2^52 + frac) * 2^(raw_exp - 1075).
        (neg, frac | (1 << 52), raw_exp - 1075)
    }
}

/// Compare two little-endian magnitudes after independently multiplying them
/// by powers of two. Shifted bytes are projected directly from the input
/// slices so mixed integer/float comparison does not allocate normalization
/// buffers.
fn cmp_shifted_mag(a: &[u8], a_shift: u32, b: &[u8], b_shift: u32) -> Ordering {
    let a = trim(a);
    let b = trim(b);
    let a_bits = magnitude_bit_len(a) + a_shift as usize;
    let b_bits = magnitude_bit_len(b) + b_shift as usize;
    let bit_len_order = a_bits.cmp(&b_bits);
    if bit_len_order != Ordering::Equal {
        return bit_len_order;
    }

    let byte_len = a_bits.div_ceil(8);
    for index in (0..byte_len).rev() {
        let order = shifted_magnitude_byte(a, a_shift, index)
            .cmp(&shifted_magnitude_byte(b, b_shift, index));
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

fn magnitude_bit_len(mag: &[u8]) -> usize {
    let mag = trim(mag);
    if mag.is_empty() {
        return 0;
    }
    let high = *mag.last().expect("non-empty after trim");
    (mag.len() - 1) * 8 + (8 - high.leading_zeros() as usize)
}

fn shifted_magnitude_byte(mag: &[u8], shift: u32, index: usize) -> u8 {
    let byte_shift = (shift / 8) as usize;
    if index < byte_shift {
        return 0;
    }
    let bit_shift = shift % 8;
    let source = index - byte_shift;
    let low = mag.get(source).copied().unwrap_or(0) << bit_shift;
    let carry = if bit_shift == 0 || source == 0 {
        0
    } else {
        mag.get(source - 1).copied().unwrap_or(0) >> (8 - bit_shift)
    };
    low | carry
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct ListCursor<'a> {
    elements: &'a [Term],
    index: usize,
    pub(crate) tail: &'a Term,
}

impl<'a> ListCursor<'a> {
    pub(crate) fn new(term: &'a Term) -> Self {
        let Term::List { elements, tail } = term else {
            unreachable!("ListCursor requires a list term");
        };
        Self {
            elements,
            index: 0,
            tail,
        }
    }

    /// Advance through list-valued tails after the current compact segment is
    /// exhausted. ETF represents each segment as a vector, but its tail can
    /// itself be another list term.
    pub(crate) fn normalize(&mut self) {
        while self.index == self.elements.len() {
            let Term::List { elements, tail } = self.tail else {
                break;
            };
            self.elements = elements;
            self.index = 0;
            self.tail = tail;
        }
    }

    pub(crate) fn head(&self) -> Option<&'a Term> {
        self.elements.get(self.index)
    }

    pub(crate) fn advance(&mut self) {
        self.index += 1;
    }
}

// ---------------------------------------------------------------------------
// Maps
// ---------------------------------------------------------------------------

const FLATMAP_LIMIT: usize = 32;

#[cfg(test)]
thread_local! {
    static MAP_SORT_COMPARISONS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(test)]
fn note_map_sort_comparison() {
    MAP_SORT_COMPARISONS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn reset_map_sort_comparisons() {
    MAP_SORT_COMPARISONS.with(|count| count.set(0));
}

#[cfg(test)]
fn map_sort_comparisons() -> usize {
    MAP_SORT_COMPARISONS.with(std::cell::Cell::get)
}

struct MapCompare<'a> {
    a: &'a [(Term, Term)],
    b: &'a [(Term, Term)],
    indices: MapIndices,
    phase: MapPhase,
    mode: CompareMode,
}

impl<'a> MapCompare<'a> {
    fn new(a: &'a [(Term, Term)], b: &'a [(Term, Term)], mode: CompareMode) -> Self {
        let len = a.len();
        let mut indices = MapIndices {
            flat: [0; FLATMAP_LIMIT * 4],
            heap: Vec::new(),
        };
        if len <= FLATMAP_LIMIT {
            for index in 0..len {
                indices.flat[index] = index;
                indices.flat[FLATMAP_LIMIT + index] = index;
            }
        } else {
            indices.heap.reserve(len.saturating_mul(4));
            indices.heap.extend(0..len);
            indices.heap.extend(0..len);
            indices.heap.resize(len.saturating_mul(4), 0);
        }
        Self {
            a,
            b,
            indices,
            phase: MapPhase::Merge {
                side: MapSide::A,
                width: 1,
                start: 0,
                left: 0,
                right: 1,
                out: 0,
            },
            // Map keys compare in the mode's key order; values inherit
            // the ambient mode.
            mode,
        }
    }

    /// The comparator ordering this map's key pairs during the merge
    /// sort (see [`CompareMode::sort_key_mode`]).
    fn sort_key_mode(&self) -> CompareMode {
        if self.a.len() <= FLATMAP_LIMIT
            && matches!(
                self.mode,
                CompareMode::WireKeyIdentity | CompareMode::WireHashmapSortKey
            )
        {
            CompareMode::WireKeyIdentity
        } else {
            self.mode.sort_key_mode()
        }
    }

    fn index(&self, side: MapSide, position: usize) -> usize {
        self.buffer_index(side, MapBuffer::Order, position)
    }

    fn buffer_index(&self, side: MapSide, buffer: MapBuffer, position: usize) -> usize {
        let len = self.a.len();
        if self.a.len() <= FLATMAP_LIMIT {
            let offset = match (buffer, side) {
                (MapBuffer::Order, MapSide::A) => 0,
                (MapBuffer::Order, MapSide::B) => FLATMAP_LIMIT,
                (MapBuffer::Scratch, MapSide::A) => FLATMAP_LIMIT * 2,
                (MapBuffer::Scratch, MapSide::B) => FLATMAP_LIMIT * 3,
            };
            self.indices.flat[offset + position]
        } else {
            let offset = match (buffer, side) {
                (MapBuffer::Order, MapSide::A) => 0,
                (MapBuffer::Order, MapSide::B) => len,
                (MapBuffer::Scratch, MapSide::A) => len * 2,
                (MapBuffer::Scratch, MapSide::B) => len * 3,
            };
            self.indices.heap[offset + position]
        }
    }

    fn set_scratch(&mut self, side: MapSide, position: usize, value: usize) {
        let len = self.a.len();
        if len <= FLATMAP_LIMIT {
            let offset = match side {
                MapSide::A => FLATMAP_LIMIT * 2,
                MapSide::B => FLATMAP_LIMIT * 3,
            };
            self.indices.flat[offset + position] = value;
        } else {
            let offset = match side {
                MapSide::A => len * 2,
                MapSide::B => len * 3,
            };
            self.indices.heap[offset + position] = value;
        }
    }

    fn finish_merge_pass(&mut self, side: MapSide) {
        let len = self.a.len();
        for position in 0..len {
            let value = self.buffer_index(side, MapBuffer::Scratch, position);
            if len <= FLATMAP_LIMIT {
                let offset = match side {
                    MapSide::A => 0,
                    MapSide::B => FLATMAP_LIMIT,
                };
                self.indices.flat[offset + position] = value;
            } else {
                let offset = match side {
                    MapSide::A => 0,
                    MapSide::B => len,
                };
                self.indices.heap[offset + position] = value;
            }
        }
    }
}

struct MapIndices {
    flat: [usize; FLATMAP_LIMIT * 4],
    heap: Vec<usize>,
}

#[derive(Clone, Copy)]
enum MapBuffer {
    Order,
    Scratch,
}

#[derive(Clone, Copy)]
enum MapSide {
    A,
    B,
}

#[derive(Clone, Copy)]
enum MapPhase {
    Merge {
        side: MapSide,
        width: usize,
        start: usize,
        left: usize,
        right: usize,
        out: usize,
    },
    MergeCompared {
        side: MapSide,
        width: usize,
        start: usize,
        left: usize,
        right: usize,
        out: usize,
    },
    /// Selection continuation after an `Identity`-mode structural key
    /// tie: the next pop compares the two tied pairs' values and
    /// selects by that so identical pair sets align for the values
    /// phase regardless of insertion order.
    MergeValueCompared {
        side: MapSide,
        width: usize,
        start: usize,
        left: usize,
        right: usize,
        out: usize,
    },
    Keys(usize),
    Values(usize),
}

fn drive_map_comparison<'a>(
    map: usize,
    maps: &mut Vec<MapCompare<'a>>,
    frames: &mut SmallVec<[CompareFrame<'a>; 1]>,
    result: &mut Ordering,
) {
    let phase = maps[map].phase;
    let len = maps[map].a.len();
    match phase {
        MapPhase::Merge {
            side, width, start, ..
        } if start >= len => {
            maps[map].finish_merge_pass(side);
            maps[map].phase = if width.saturating_mul(2) >= len {
                match side {
                    MapSide::A => MapPhase::Merge {
                        side: MapSide::B,
                        width: 1,
                        start: 0,
                        left: 0,
                        right: 1,
                        out: 0,
                    },
                    MapSide::B => MapPhase::Keys(0),
                }
            } else {
                let width = width.saturating_mul(2);
                MapPhase::Merge {
                    side,
                    width,
                    start: 0,
                    left: 0,
                    right: width,
                    out: 0,
                }
            };
            frames.push(CompareFrame::Map(map));
        }
        MapPhase::Merge {
            side,
            width,
            start,
            mut left,
            mut right,
            mut out,
        } => {
            let middle = start.saturating_add(width).min(len);
            let end = start.saturating_add(width.saturating_mul(2)).min(len);
            if left >= middle || right >= end {
                while left < middle {
                    let value = maps[map].buffer_index(side, MapBuffer::Order, left);
                    maps[map].set_scratch(side, out, value);
                    left += 1;
                    out += 1;
                }
                while right < end {
                    let value = maps[map].buffer_index(side, MapBuffer::Order, right);
                    maps[map].set_scratch(side, out, value);
                    right += 1;
                    out += 1;
                }
                let start = start.saturating_add(width.saturating_mul(2));
                maps[map].phase = MapPhase::Merge {
                    side,
                    width,
                    start,
                    left: start,
                    right: start.saturating_add(width),
                    out: start,
                };
                frames.push(CompareFrame::Map(map));
                return;
            }

            let (left_term, right_term) = {
                let state = &maps[map];
                let left = state.buffer_index(side, MapBuffer::Order, left);
                let right = state.buffer_index(side, MapBuffer::Order, right);
                let pairs = match side {
                    MapSide::A => state.a,
                    MapSide::B => state.b,
                };
                (&pairs[left].0, &pairs[right].0)
            };
            maps[map].phase = MapPhase::MergeCompared {
                side,
                width,
                start,
                left,
                right,
                out,
            };
            #[cfg(test)]
            note_map_sort_comparison();
            *result = Ordering::Equal;
            frames.push(CompareFrame::Map(map));
            frames.push(CompareFrame::Terms {
                a: left_term,
                b: right_term,
                mode: maps[map].sort_key_mode(),
            });
        }
        MapPhase::MergeCompared {
            side,
            width,
            start,
            mut left,
            mut right,
            out,
        } => {
            if *result == Ordering::Equal && maps[map].mode == CompareMode::Identity {
                // Structural key tie: break it by the pair's structural
                // value so identical pair sets align for the values
                // phase regardless of insertion order.
                let (a_value, b_value) = {
                    let state = &maps[map];
                    let a_index = state.buffer_index(side, MapBuffer::Order, left);
                    let b_index = state.buffer_index(side, MapBuffer::Order, right);
                    let pairs = match side {
                        MapSide::A => state.a,
                        MapSide::B => state.b,
                    };
                    (&pairs[a_index].1, &pairs[b_index].1)
                };
                maps[map].phase = MapPhase::MergeValueCompared {
                    side,
                    width,
                    start,
                    left,
                    right,
                    out,
                };
                frames.push(CompareFrame::Map(map));
                frames.push(CompareFrame::Terms {
                    a: a_value,
                    b: b_value,
                    mode: CompareMode::Identity,
                });
            } else {
                let selected = if *result == Ordering::Greater {
                    let selected = maps[map].buffer_index(side, MapBuffer::Order, right);
                    right += 1;
                    selected
                } else {
                    let selected = maps[map].buffer_index(side, MapBuffer::Order, left);
                    left += 1;
                    selected
                };
                maps[map].set_scratch(side, out, selected);
                maps[map].phase = MapPhase::Merge {
                    side,
                    width,
                    start,
                    left,
                    right,
                    out: out + 1,
                };
                *result = Ordering::Equal;
                frames.push(CompareFrame::Map(map));
            }
        }
        MapPhase::MergeValueCompared {
            side,
            width,
            start,
            mut left,
            mut right,
            out,
        } => {
            let selected = if *result == Ordering::Greater {
                let selected = maps[map].buffer_index(side, MapBuffer::Order, right);
                right += 1;
                selected
            } else {
                let selected = maps[map].buffer_index(side, MapBuffer::Order, left);
                left += 1;
                selected
            };
            maps[map].set_scratch(side, out, selected);
            maps[map].phase = MapPhase::Merge {
                side,
                width,
                start,
                left,
                right,
                out: out + 1,
            };
            *result = Ordering::Equal;
            frames.push(CompareFrame::Map(map));
        }
        MapPhase::Keys(_) if *result != Ordering::Equal => {
            debug_assert_eq!(map + 1, maps.len());
            maps.pop();
        }
        MapPhase::Keys(index) if index == len => {
            maps[map].phase = MapPhase::Values(0);
            frames.push(CompareFrame::Map(map));
        }
        MapPhase::Keys(index) => {
            let (left, right) = {
                let state = &maps[map];
                let left = state.index(MapSide::A, index);
                let right = state.index(MapSide::B, index);
                (&state.a[left].0, &state.b[right].0)
            };
            maps[map].phase = MapPhase::Keys(index + 1);
            frames.push(CompareFrame::Map(map));
            frames.push(CompareFrame::Terms {
                a: left,
                b: right,
                mode: maps[map].mode.for_map_keys(),
            });
        }
        MapPhase::Values(_) if *result != Ordering::Equal => {
            debug_assert_eq!(map + 1, maps.len());
            maps.pop();
        }
        MapPhase::Values(index) if index == len => {
            debug_assert_eq!(map + 1, maps.len());
            maps.pop();
        }
        MapPhase::Values(index) => {
            let (left, right, mode) = {
                let state = &maps[map];
                let left = state.index(MapSide::A, index);
                let right = state.index(MapSide::B, index);
                (&state.a[left].1, &state.b[right].1, state.mode)
            };
            maps[map].phase = MapPhase::Values(index + 1);
            frames.push(CompareFrame::Map(map));
            frames.push(CompareFrame::Terms {
                a: left,
                b: right,
                mode,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Bitstrings
// ---------------------------------------------------------------------------

/// A bitstring's bytes and its total significant bit length.
pub(crate) fn bitstring_bits(t: &Term) -> (&[u8], usize) {
    match t {
        Term::Binary(b) => (b, b.len() * 8),
        Term::BitBinary(bb) => {
            let bytes = bb.bytes();
            let bits = if bytes.is_empty() {
                0
            } else {
                (bytes.len() - 1) * 8 + bb.bits_in_last_byte() as usize
            };
            (bytes, bits)
        }
        _ => unreachable!("bitstring_bits on non-bitstring term"),
    }
}

pub(crate) fn cmp_bitstring(a: &Term, b: &Term) -> Ordering {
    let (ab, abits) = bitstring_bits(a);
    let (bb, bbits) = bitstring_bits(b);
    let common = abits.min(bbits);
    let full_bytes = common / 8;

    // Fast path: compare the fully-shared whole bytes lexicographically.
    let c = ab[..full_bytes].cmp(&bb[..full_bytes]);
    if c != Ordering::Equal {
        return c;
    }

    // Compare the remaining shared bits in the next byte, MSB-first
    // (BIT_BINARY_EXT carries significant bits in the high positions).
    let rem = common % 8;
    if rem > 0 {
        let abyte = ab.get(full_bytes).copied().unwrap_or(0);
        let bbyte = bb.get(full_bytes).copied().unwrap_or(0);
        for k in 0..rem {
            let mask = 1u8 << (7 - k);
            let abit = abyte & mask;
            let bbit = bbyte & mask;
            if abit != bbit {
                return if abit == 0 {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
    }

    // All shared bits equal: the shorter bitstring is less.
    abits.cmp(&bbits)
}

// ---------------------------------------------------------------------------
// Funs
// ---------------------------------------------------------------------------

fn cmp_export(x: &Export, y: &Export) -> Ordering {
    x.module
        .cmp(&y.module)
        .then_with(|| x.function.cmp(&y.function))
        .then_with(|| x.arity.cmp(&y.arity))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{BitBinary, EtfFloat};
    use erly_symbols::Atom;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    fn float(v: f64) -> Term {
        Term::Float(EtfFloat::try_from(v).unwrap())
    }

    fn lt(a: &Term, b: &Term) {
        assert_eq!(compare_terms(a, b), Ordering::Less, "{a:?} < {b:?}");
        assert_eq!(compare_terms(b, a), Ordering::Greater, "{b:?} > {a:?}");
    }

    fn eq(a: &Term, b: &Term) {
        assert_eq!(compare_terms(a, b), Ordering::Equal, "{a:?} == {b:?}");
        assert_eq!(compare_terms(b, a), Ordering::Equal, "{b:?} == {a:?}");
    }

    #[test]
    fn cross_type_order() {
        // number < atom < tuple < map < nil < list < bitstring
        let number = Term::SmallInteger(1);
        let at = atom("z");
        let tuple = Term::Tuple(vec![Term::SmallInteger(1)]);
        let map = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(1))]);
        let nil = Term::Nil;
        let list = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        let bin = Term::Binary(vec![0]);

        lt(&number, &at);
        lt(&at, &tuple);
        lt(&tuple, &map);
        lt(&map, &nil);
        lt(&nil, &list);
        lt(&list, &bin);
        // number sorts below everything else too.
        lt(&number, &bin);
    }

    #[test]
    fn numbers_by_value_across_types() {
        // 1 < 2.0 < 3
        lt(&Term::SmallInteger(1), &float(2.0));
        lt(&float(2.0), &Term::SmallInteger(3));
        // integer and float of equal value compare Equal in standard order.
        eq(&Term::SmallInteger(1), &float(1.0));
        eq(&Term::Integer(-5), &float(-5.0));
        // negative < positive
        lt(&Term::Integer(-1), &Term::SmallInteger(0));
        // large-magnitude integer vs float, exact.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            // 2^64 in little-endian base-256: 1 followed by eight zero bytes.
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        lt(&float(1.0e19), &big); // 2^64 ~= 1.8e19 > 1e19

        // Preserve exact ordering around the first integer f64 cannot
        // distinguish from 2^64.
        let two_to_64 = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        let two_to_64_plus_one = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        eq(&two_to_64, &float(18_446_744_073_709_551_616.0));
        lt(&float(18_446_744_073_709_551_616.0), &two_to_64_plus_one);

        // The virtual shift also covers the largest negative exponent.
        lt(&Term::SmallInteger(0), &float(f64::from_bits(1)));
    }

    #[test]
    fn shifted_magnitude_projection_matches_materialized_values() {
        fn shifted(mut magnitude: Vec<u8>, bits: u32) -> Vec<u8> {
            let byte_shift = (bits / 8) as usize;
            let bit_shift = bits % 8;
            let mut out = vec![0_u8; byte_shift];
            let mut carry = 0_u16;
            for byte in magnitude.drain(..) {
                let value = ((byte as u16) << bit_shift) | carry;
                out.push(value as u8);
                carry = value >> 8;
            }
            if carry != 0 {
                out.push(carry as u8);
            }
            out
        }

        let cases = [
            (vec![1], 0),
            (vec![0xff], 1),
            (vec![0x81, 0x7f], 7),
            (vec![1], 8),
            (vec![1, 2, 3], 9),
            (vec![1], 1074),
        ];
        for (a, a_shift) in &cases {
            for (b, b_shift) in &cases {
                assert_eq!(
                    cmp_shifted_mag(a, *a_shift, b, *b_shift),
                    cmp_mag(&shifted(a.clone(), *a_shift), &shifted(b.clone(), *b_shift))
                );
            }
        }
    }

    #[test]
    fn atoms_by_name() {
        lt(&atom("abc"), &atom("abd"));
        lt(&atom("a"), &atom("ab"));
        lt(&atom("Z"), &atom("a")); // 'Z' (0x5A) < 'a' (0x61)
    }

    #[test]
    fn tuples_by_arity_then_elements() {
        let t1 = Term::Tuple(vec![Term::SmallInteger(9)]);
        let t2 = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(1)]);
        lt(&t1, &t2); // arity 1 < arity 2 even though 9 > 1
        let t3 = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        lt(&t2, &t3); // same arity, second element 1 < 2
    }

    #[test]
    fn lists_prefix_and_elements() {
        let short = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        let long = Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        };
        lt(&short, &long); // shorter proper prefix is less
        let other = Term::List {
            elements: vec![Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        };
        lt(&short, &other); // first element 1 < 2
        // Improper list: tail term compared once elements exhausted.
        let improper = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::SmallInteger(2)),
        };
        // [1|2] vs [1] (== [1|[]]): after element 1, the integer tail 2
        // (a number) sorts before the nil tail [], so [1|2] < [1].
        lt(&improper, &short);

        // Compact and nested-tail representations of the same cons sequence
        // compare equally without rebuilding either suffix.
        let nested = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::List {
                elements: vec![Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            }),
        };
        eq(&long, &nested);
    }

    #[test]
    fn nil_vs_cons() {
        let cons = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        lt(&Term::Nil, &cons);
    }

    #[test]
    fn empty_list_segments_compare_as_their_tail() {
        // `Term::List` with no elements and a nil tail encodes as NIL_EXT
        // and denotes `[]`, the same term as `Term::Nil`; it must compare
        // as that term, not as a distinct cons cell (rank 10).
        let empty_segment = Term::List {
            elements: vec![],
            tail: Box::new(Term::Nil),
        };
        eq(&Term::Nil, &empty_segment);
        assert_eq!(
            compare_terms_exact(&empty_segment, &Term::Nil),
            Ordering::Equal
        );
        assert_eq!(
            compare_terms_exact(&Term::Nil, &empty_segment),
            Ordering::Equal
        );

        // An empty segment prefix of a cons sequence is that sequence.
        let one = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        let segment_prefix = Term::List {
            elements: vec![],
            tail: Box::new(Term::List {
                elements: vec![Term::SmallInteger(1)],
                tail: Box::new(Term::Nil),
            }),
        };
        eq(&one, &segment_prefix);
    }

    #[test]
    fn maps_by_size_then_keys_then_values() {
        let m1 = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(1))]);
        let m2 = Term::Map(vec![
            (Term::SmallInteger(1), Term::SmallInteger(1)),
            (Term::SmallInteger(2), Term::SmallInteger(1)),
        ]);
        lt(&m1, &m2); // size 1 < size 2

        // Same size, differ by key.
        let ka = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(9))]);
        let kb = Term::Map(vec![(Term::SmallInteger(2), Term::SmallInteger(0))]);
        lt(&ka, &kb); // key 1 < key 2 wins over value 9 > 0

        // Same size and keys, differ by value.
        let va = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(1))]);
        let vb = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(2))]);
        lt(&va, &vb);

        // Insertion-order-independent: equal maps compare Equal.
        let o1 = Term::Map(vec![
            (Term::SmallInteger(1), atom("a")),
            (Term::SmallInteger(2), atom("b")),
        ]);
        let o2 = Term::Map(vec![
            (Term::SmallInteger(2), atom("b")),
            (Term::SmallInteger(1), atom("a")),
        ]);
        eq(&o1, &o2);

        // Maps above OTP's flatmap limit use the shared heap index buffer.
        let wide_pairs: Vec<_> = (0..=FLATMAP_LIMIT)
            .map(|n| (Term::Integer(n as i32), Term::Integer((n * 2) as i32)))
            .collect();
        let mut wide_reversed = wide_pairs.clone();
        wide_reversed.reverse();
        eq(&Term::Map(wide_pairs), &Term::Map(wide_reversed));
    }

    #[test]
    fn wide_map_key_sorting_stays_n_log_n() {
        const LEN: usize = 1_024;

        let ascending: Vec<_> = (0..LEN)
            .map(|key| (Term::Integer(key as i32), atom("value")))
            .collect();
        let descending: Vec<_> = (0..LEN)
            .rev()
            .map(|key| (Term::Integer(key as i32), atom("value")))
            .collect();

        reset_map_sort_comparisons();
        eq(&Term::Map(ascending), &Term::Map(descending));

        let comparisons = map_sort_comparisons();
        let bound = 4 * LEN * LEN.ilog2() as usize;
        assert!(
            comparisons <= bound,
            "map sorting used {comparisons} key comparisons, expected at most {bound}"
        );
    }

    #[test]
    fn map_keys_use_exact_order() {
        // In exact key mode an integer key sorts before a float key of
        // equal value, so #{1 => a} and #{1.0 => a} are distinct maps
        // (different keys), not equal.
        let mi = Term::Map(vec![(Term::SmallInteger(1), atom("a"))]);
        let mf = Term::Map(vec![(float(1.0), atom("a"))]);
        lt(&mi, &mf);
    }

    #[test]
    fn bitstrings_by_bytes_then_bitlen() {
        lt(&Term::Binary(vec![1, 2]), &Term::Binary(vec![1, 3]));
        lt(&Term::Binary(vec![1]), &Term::Binary(vec![1, 0])); // prefix shorter is less
        // Bit-length tiebreak: <<1:8>> vs <<1:8, 1:1>>.
        let full = Term::Binary(vec![0b1000_0000]);
        let longer = Term::BitBinary(BitBinary::new(vec![0b1000_0000, 0b1000_0000], 1).unwrap());
        lt(&full, &longer);
        // Partial trailing bits: <<0b1000_0000:1>> vs <<0b0000_0000:1>>.
        let one = Term::BitBinary(BitBinary::new(vec![0b1000_0000], 1).unwrap());
        let zero = Term::BitBinary(BitBinary::new(vec![0b0000_0000], 1).unwrap());
        lt(&zero, &one);
    }

    #[test]
    fn reflexive_equal() {
        let t = Term::Tuple(vec![atom("ok"), Term::SmallInteger(42), float(1.5)]);
        eq(&t, &t.clone());
    }

    #[test]
    fn deeply_nested_compounds_compare_on_a_small_stack() {
        fn nested_tuple(mut term: Term, depth: usize) -> Term {
            for _ in 0..depth {
                term = Term::Tuple(vec![term]);
            }
            term
        }

        fn nested_list(mut term: Term, depth: usize) -> Term {
            for _ in 0..depth {
                term = Term::List {
                    elements: vec![term],
                    tail: Box::new(Term::Nil),
                };
            }
            term
        }

        fn nested_map(mut term: Term, depth: usize) -> Term {
            for _ in 0..depth {
                term = Term::Map(vec![(Term::SmallInteger(0), term)]);
            }
            term
        }

        let tuple_equal_a = nested_tuple(Term::SmallInteger(1), 20_000);
        let tuple_equal_b = nested_tuple(Term::SmallInteger(1), 20_000);
        let tuple_late_mismatch = nested_tuple(Term::SmallInteger(2), 20_000);
        let tuple_non_exact = nested_tuple(float(1.0), 20_000);

        let list_equal_a = nested_list(Term::SmallInteger(1), 10_000);
        let list_equal_b = nested_list(Term::SmallInteger(1), 10_000);
        let list_late_mismatch = nested_list(Term::SmallInteger(2), 10_000);

        let map_equal_a = nested_map(Term::SmallInteger(1), 5_000);
        let map_equal_b = nested_map(Term::SmallInteger(1), 5_000);
        let map_late_mismatch = nested_map(Term::SmallInteger(2), 5_000);
        let map_non_exact = nested_map(float(1.0), 5_000);

        let exact_integer_key = Term::Map(vec![(
            nested_tuple(Term::SmallInteger(1), 10_000),
            atom("value"),
        )]);
        let exact_float_key = Term::Map(vec![(nested_tuple(float(1.0), 10_000), atom("value"))]);

        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                assert_eq!(
                    compare_terms(&tuple_equal_a, &tuple_equal_b),
                    Ordering::Equal
                );
                assert_eq!(
                    compare_terms(&tuple_equal_a, &tuple_late_mismatch),
                    Ordering::Less
                );
                assert_eq!(
                    compare_terms(&tuple_equal_a, &tuple_non_exact),
                    Ordering::Equal
                );

                assert_eq!(compare_terms(&list_equal_a, &list_equal_b), Ordering::Equal);
                assert_eq!(
                    compare_terms(&list_equal_a, &list_late_mismatch),
                    Ordering::Less
                );

                assert_eq!(compare_terms(&map_equal_a, &map_equal_b), Ordering::Equal);
                assert_eq!(
                    compare_terms(&map_equal_a, &map_late_mismatch),
                    Ordering::Less
                );
                assert_eq!(compare_terms(&map_equal_a, &map_non_exact), Ordering::Equal);
                assert_eq!(
                    compare_terms(&exact_integer_key, &exact_float_key),
                    Ordering::Less
                );
            })
            .expect("spawn small-stack comparator")
            .join()
            .expect("small-stack comparator completes");
    }
}
