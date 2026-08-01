//! OTP-compatible portable hashes for DREAM terms.
//!
//! This module adapts DREAM's borrowed [`Term`] graph to the canonical
//! representation-neutral algorithms in `erly-term-hash`. It does not clone
//! compound terms into an intermediate graph, and the shared core uses an
//! explicit worklist so accepted term depth does not consume native stack.
//!
//! [`make_hash2`] is the full 32-bit core behind `erlang:phash2/1,2`.
//! [`make_hash`] is the distinct legacy core behind `erlang:phash/2`.
//! Application code normally uses the range-shaped services re-exported by
//! `dreamvm-native`; these full-word functions are primarily VM integration
//! seams.

use std::borrow::Cow;

use erly_term_hash::{BigInteger, BitString, RecordField, RecordValueOrder, TermSource, TermView};
pub use erly_term_hash::{HashError, HashOutcome};
use num_bigint::Sign;

use crate::{FunKind, ReprView, Term};

/// Borrowed adapter for one DREAM term graph.
struct DreamTermSource<'a> {
    root: &'a Term,
}

impl<'a> DreamTermSource<'a> {
    fn new(root: &'a Term) -> Self {
        Self { root }
    }
}

impl<'a> TermSource<'a> for DreamTermSource<'a> {
    type Node = &'a Term;

    fn root(&'a self) -> Self::Node {
        self.root
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        Ok(match node.view() {
            ReprView::Int(value) => TermView::Integer(value),
            ReprView::BigInt(value) => {
                let (sign, magnitude_le) = value.to_bytes_le();
                TermView::BigInteger(BigInteger {
                    negative: sign == Sign::Minus,
                    magnitude_le: Cow::Owned(magnitude_le),
                })
            }
            ReprView::Float(value) => TermView::Float(value),
            ReprView::Atom(atom) => TermView::Atom(atom.atom().as_bytes()),
            ReprView::Ref(reference) => {
                TermView::Reference(reference.ids().first().copied().unwrap_or(0))
            }
            ReprView::Fun(fun) => match fun.kind {
                FunKind::Local => TermView::LocalFun {
                    module: fun.module.atom().as_bytes(),
                    index: fun.index,
                    old_uniq: fun.old_uniq,
                    env_len: fun.env.len(),
                },
                FunKind::External => TermView::ExternalFun {
                    module: fun.module.atom().as_bytes(),
                    function: fun.function.atom().as_bytes(),
                    arity: fun.arity,
                },
            },
            ReprView::Port(port) => TermView::Port(port.id()),
            ReprView::Resource(_) => {
                return Err(HashError::UnsupportedTerm { kind: "resource" });
            }
            ReprView::Pid(pid) => TermView::Pid(pid.id()),
            ReprView::Tuple(elements) => TermView::Tuple {
                arity: elements.len(),
            },
            ReprView::Map(map) => TermView::Map { size: map.len() },
            ReprView::HamtMap(map) => TermView::Map { size: map.len() },
            ReprView::Nil => TermView::Nil,
            ReprView::Cons(head, tail) => TermView::Cons { head, tail },
            ReprView::Binary(bytes) => TermView::Binary(bytes),
            ReprView::BitBinary(bits) => {
                let bit_len =
                    usize::try_from(bits.bit_len()).map_err(|_| HashError::InvalidSource {
                        detail: "DREAM bitstring length does not fit usize",
                    })?;
                let (bytes, _) = bits.to_canonical_bytes();
                TermView::BitString(BitString {
                    bytes: Cow::Owned(bytes),
                    bit_len,
                })
            }
            ReprView::NonValue => {
                return Err(HashError::UnsupportedTerm {
                    kind: "internal non-value sentinel",
                });
            }
            ReprView::MatchContext(_) => {
                return Err(HashError::UnsupportedTerm {
                    kind: "internal binary match context",
                });
            }
            ReprView::NativeRecord(record) => TermView::NativeRecord {
                module: record.module.atom().as_bytes(),
                name: record.name.atom().as_bytes(),
                exported: record.is_exported,
                field_count: record.fields.len(),
                value_order: RecordValueOrder::AtomTableIndex,
            },
        })
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let ReprView::Tuple(elements) = node.view() else {
            return None;
        };
        elements.get(index)
    }

    fn map_pair(&'a self, node: Self::Node, index: usize) -> Option<(Self::Node, Self::Node)> {
        match node.view() {
            ReprView::Map(map) => map.as_slice().get(index).map(|(key, value)| (key, value)),
            _ => None,
        }
    }

    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        _size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        match node.view() {
            ReprView::Map(map) => {
                for (key, value) in map.as_slice().iter().rev() {
                    visit(key, value);
                }
            }
            ReprView::HamtMap(map) => {
                for (key, value) in map.iter() {
                    visit(key, value);
                }
            }
            _ => {
                return Err(HashError::InvalidSource {
                    detail: "map pair iteration requested for a non-map",
                });
            }
        }
        Ok(())
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let ReprView::Fun(fun) = node.view() else {
            return None;
        };
        fun.env.get(index)
    }

    fn record_field(
        &'a self,
        node: Self::Node,
        index: usize,
    ) -> Option<RecordField<'a, Self::Node>> {
        let ReprView::NativeRecord(record) = node.view() else {
            return None;
        };
        record.fields.get(index).map(|(name, value)| RecordField {
            name: name.atom().as_bytes(),
            atom_table_index: Some(name.index()),
            value,
        })
    }
}

/// Compute the full 32-bit OTP `make_hash2` word and visited-node count.
///
/// # Errors
///
/// Returns [`HashError::UnsupportedTerm`] for a term family with no OTP
/// portable hash reachable from ordinary BEAM code -- a `resource`, the
/// internal non-value sentinel, or an internal binary match context. Returns
/// [`HashError::NonPortableNativeRecordOrder`] when a multi-field native
/// record's fields are not in OTP's VM-local atom-table index order, since
/// that order is what makes the hash reproducible across runs. Returns
/// [`HashError::InvalidSource`] if the term graph violates the adapter
/// contract this module implements against `erly-term-hash` (e.g. a
/// `BitBinary` whose bit length does not fit `usize`).
pub fn make_hash2(term: &Term) -> Result<HashOutcome, HashError> {
    let source = DreamTermSource::new(term);
    erly_term_hash::make_hash2(&source)
}

/// Compute the full 32-bit OTP legacy `make_hash` word.
///
/// # Errors
///
/// Returns [`HashError::UnsupportedTerm`] for the same non-portable term
/// families as [`make_hash2`]. Returns [`HashError::LegacyNativeRecord`] for
/// ANY native record, portable order or not: legacy `phash` cannot
/// reconstruct OTP's internal record-definition layout at all. Returns
/// [`HashError::InvalidSource`] on the same adapter-contract violations as
/// [`make_hash2`].
pub fn make_hash(term: &Term) -> Result<u32, HashError> {
    let source = DreamTermSource::new(term);
    erly_term_hash::make_hash(&source)
}

/// Compute `erlang:phash2/1`, the low 27 bits of [`make_hash2`].
///
/// # Errors
///
/// Propagates every [`HashError`] [`make_hash2`] can return.
pub fn phash2(term: &Term) -> Result<u32, HashError> {
    let source = DreamTermSource::new(term);
    erly_term_hash::phash2(&source)
}

/// Compute `erlang:phash2/2` for a range in `1..=2^32`.
///
/// Returns `Ok(None)` for an invalid range.
///
/// # Errors
///
/// Propagates every [`HashError`] [`make_hash2`] can return (an invalid
/// `range` short-circuits to `Ok(None)` before hashing runs, so it is never
/// itself an error case).
pub fn phash2_range(term: &Term, range: u64) -> Result<Option<u32>, HashError> {
    let source = DreamTermSource::new(term);
    erly_term_hash::phash2_range(&source, range)
}

/// Compute the one-based `erlang:phash/2` result for a range in `1..=2^32`.
///
/// Returns `Ok(None)` for an invalid range.
///
/// # Errors
///
/// Propagates every [`HashError`] [`make_hash`] can return (an invalid
/// `range` short-circuits to `Ok(None)` before hashing runs, so it is never
/// itself an error case).
pub fn phash_range(term: &Term, range: u64) -> Result<Option<u64>, HashError> {
    let source = DreamTermSource::new(term);
    erly_term_hash::phash_range(&source, range)
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::Arc;

    use crate::{AtomIndex, ErasedResource, NativeRecord, ResourceRef};

    use super::*;

    fn integer_map(size: i64) -> Term {
        Term::map_from_pairs(
            (0..size)
                .map(|value| (Term::int(value), Term::int(value * 10)))
                .collect(),
        )
    }

    fn atom(name: &str, index: u32) -> AtomIndex {
        AtomIndex::pack(
            erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid test atom"),
            index,
            0,
        )
    }

    fn native_record(fields: Vec<(AtomIndex, Term)>) -> Term {
        Term::native_record(NativeRecord {
            module: atom("hash_adapter", 1),
            name: atom("sample", 2),
            is_exported: true,
            fields,
        })
    }

    struct TestResource;

    impl ErasedResource for TestResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn resource() -> Term {
        Term::resource(ResourceRef::from_erased(
            Arc::new(TestResource),
            "portable-hash-test",
        ))
    }

    #[test]
    fn flat_and_retained_hamt_representations_hash_as_the_same_map() {
        let flat = integer_map(32);
        let retained_hamt = integer_map(33)
            .hamt_map_without(&Term::int(32))
            .expect("33 entries select the HAMT representation");

        assert!(matches!(flat.view(), ReprView::Map(_)));
        assert!(matches!(retained_hamt.view(), ReprView::HamtMap(_)));
        assert_eq!(make_hash2(&flat), make_hash2(&retained_hamt));
        assert_eq!(make_hash(&flat), make_hash(&retained_hamt));
    }

    #[test]
    fn hamt_adapter_visits_each_key_and_value_once() {
        let map = integer_map(512);
        assert!(matches!(map.view(), ReprView::HamtMap(_)));

        let outcome = make_hash2(&map).unwrap();
        assert_eq!(outcome.nodes, 1 + 2 * 512);
    }

    #[test]
    fn nested_borrowed_traversal_keeps_the_canonical_node_count() {
        let mut term = Term::nil();
        for _ in 0..10_000 {
            term = Term::cons(Term::int(1), term);
        }

        let outcome = make_hash2(&term).unwrap();
        // The byte-list optimization still visits one node per cons cell and
        // the final nil. It hashes byte heads in the list loop, as OTP does.
        assert_eq!(outcome.nodes, 10_001);
    }

    #[test]
    fn multifield_native_records_follow_vm_atom_index_value_order() {
        // Both records have the same definition-order names and the same
        // value stream after sorting fields by their VM atom-table indexes:
        // [2, 3, 1]. This is OTP's runtime record-instance order; sorting by
        // atom name would not make these two hashes equal.
        let first = native_record(vec![
            (atom("z", 30), Term::int(1)),
            (atom("a", 10), Term::int(2)),
            (atom("m", 20), Term::int(3)),
        ]);
        let same_vm_order = native_record(vec![
            (atom("z", 10), Term::int(2)),
            (atom("a", 20), Term::int(3)),
            (atom("m", 30), Term::int(1)),
        ]);

        assert_eq!(make_hash2(&first), make_hash2(&same_vm_order));
        assert_eq!(make_hash(&first), Err(HashError::LegacyNativeRecord));
    }

    #[test]
    fn every_non_beam_adapter_shape_is_explicit_directly_and_when_nested() {
        let match_context = Term::match_context(
            Term::binary(vec![1, 2, 3])
                .binary_match_context()
                .expect("binary creates a match context"),
        );
        let unsupported = [
            (resource(), "resource"),
            (Term::NON_VALUE, "internal non-value sentinel"),
            (match_context, "internal binary match context"),
        ];

        for (term, kind) in unsupported {
            assert_eq!(make_hash2(&term), Err(HashError::UnsupportedTerm { kind }));
            assert_eq!(
                make_hash2(&Term::tuple2(Term::int(1), term)),
                Err(HashError::UnsupportedTerm { kind })
            );
        }
    }
}
