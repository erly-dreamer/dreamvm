//! `erlang:phash2/1,2` and legacy `erlang:phash/2`.
//!
//! The representation-neutral algorithms live in `erly-term-hash`; the
//! borrowed DREAM adapter lives in `dreamvm-term`. This module owns only the
//! BIF range, exception, and reduction-accounting contracts plus the
//! Rust-callable service facade.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term, portable_hash};

/// Term nodes visited per extra reduction charged by `phash2`.
///
/// OTP's yielding driver charges by traversal work. DREAM currently performs
/// one bounded-stack activation and charges the completed work after the
/// canonical core returns. The flat BIF descriptor still owns the baseline
/// reduction.
const PHASH2_NODES_PER_REDUCTION: u32 = 32;

fn positive_hash_range(range: &Term) -> Result<u64, Exception> {
    let value = match range.view() {
        ReprView::Int(value) if value >= 1 => value as u64,
        ReprView::BigInt(value) => match u64::try_from(value) {
            Ok(value) if value >= 1 => value,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    if value > (1u64 << 32) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(value)
}

fn badarg_hash_error(_: portable_hash::HashError) -> Exception {
    Exception::badarg_no_interner()
}

/// `erlang:phash2/1` -- portable hash masked to `0..2^27`.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash2",
    arity = 1,
    cost = 1,
    charge_owner = "body"
)]
pub fn bif_phash2_1(term: Term) -> Result<Term, Exception> {
    let outcome = portable_hash::make_hash2(&term).map_err(badarg_hash_error)?;
    dreamvm_error::extra_reductions::charge_extra_reductions(
        outcome.nodes / PHASH2_NODES_PER_REDUCTION,
    );
    Ok(Term::from((outcome.hash & ((1u32 << 27) - 1)) as i64))
}

/// `erlang:phash2/2` -- portable hash reduced into `0..Range`.
///
/// `Range` must be in `1..=2^32`; `2^32` returns the full 32-bit hash.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash2",
    arity = 2,
    cost = 1,
    charge_owner = "body"
)]
pub fn bif_phash2_2(term: Term, range: Term) -> Result<Term, Exception> {
    let range = positive_hash_range(&range)?;
    let outcome = portable_hash::make_hash2(&term).map_err(badarg_hash_error)?;
    dreamvm_error::extra_reductions::charge_extra_reductions(
        outcome.nodes / PHASH2_NODES_PER_REDUCTION,
    );
    let hash = if range == (1u64 << 32) {
        u64::from(outcome.hash)
    } else {
        u64::from(outcome.hash) % range
    };
    Ok(Term::from(hash as i64))
}

/// `erlang:phash2/1` as a Rust-callable service.
///
/// This facade accepts ordinary BEAM terms, including Rustler resources
/// represented by magic references. Passing DREAM's legacy pointer-identity
/// `ResourceRef` extension is a programming error; the BEAM BIF reports that
/// case as `badarg`.
///
/// # Panics
///
/// Panics when `term` is an internal sentinel or the legacy DREAM-only
/// `ResourceRef` representation, neither of which has an OTP portable hash.
pub fn phash2(term: &Term) -> u32 {
    portable_hash::phash2(term).expect("portable phash2 requires an ordinary BEAM term")
}

/// `erlang:phash2/2` as a Rust-callable service.
///
/// Returns `None` when `range` is outside `1..=2^32`.
///
/// # Panics
///
/// Panics for the non-BEAM term families documented by [`phash2`].
pub fn phash2_range(term: &Term, range: u64) -> Option<u32> {
    portable_hash::phash2_range(term, range)
        .expect("portable phash2 requires an ordinary BEAM term")
}

/// `erlang:phash/2` -- the one-based legacy portable hash.
///
/// `Range` must be in `1..=2^32`; `2^32` may return the bignum `2^32`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "phash", arity = 2, cost = 1)]
pub fn bif_phash_2(term: Term, range: Term) -> Result<Term, Exception> {
    let range = positive_hash_range(&range)?;
    let hash = portable_hash::make_hash(&term).map_err(badarg_hash_error)?;
    let result = if range == (1u64 << 32) {
        u64::from(hash) + 1
    } else {
        1 + u64::from(hash) % range
    };
    Ok(Term::from(result as i64))
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::Arc;

    use dreamvm_error::NativeOutcome;
    use dreamvm_term::{ErasedResource, ResourceRef};

    use super::*;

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
            "phash-test-resource",
        ))
    }

    fn call(function: &str, arity: u32, arguments: &[Term]) -> NativeOutcome {
        let entry = crate::BIF_REGISTRY
            .iter()
            .find(|entry| {
                entry.module == "erlang" && entry.function == function && entry.arity == arity
            })
            .expect("hash BIF is registered");
        (entry.func)(arguments)
    }

    #[test]
    fn services_and_bifs_share_the_canonical_adapter() {
        for term in [
            Term::int(42),
            Term::tuple2(Term::atom(erly_symbols::Atom::known("ok")), Term::int(-7)),
            Term::binary(vec![1, 2, 3]),
        ] {
            let outcome = portable_hash::make_hash2(&term).unwrap();
            assert_eq!(phash2(&term), outcome.hash & ((1u32 << 27) - 1));
            assert_eq!(phash2_range(&term, 1u64 << 32), Some(outcome.hash));
            let NativeOutcome::Return(result) = call("phash2", 1, std::slice::from_ref(&term))
            else {
                panic!("phash2/1 did not return");
            };
            assert_eq!(result.as_int(), Some(i64::from(phash2(&term))));
        }
    }

    #[test]
    fn invalid_ranges_are_rejected_before_hashing() {
        let unsupported = resource();
        assert!(matches!(
            call("phash2", 2, &[unsupported, Term::int(0)]),
            NativeOutcome::Except(_)
        ));
        assert_eq!(phash2_range(&Term::int(1), 0), None);
        assert_eq!(phash2_range(&Term::int(1), (1u64 << 32) + 1), None);
    }

    #[test]
    fn legacy_resources_are_rejected_directly_and_when_nested() {
        for term in [
            resource(),
            Term::tuple2(Term::int(1), resource()),
            Term::cons(resource(), Term::nil()),
        ] {
            assert!(matches!(
                call("phash2", 1, std::slice::from_ref(&term)),
                NativeOutcome::Except(_)
            ));
            assert!(matches!(
                call("phash2", 2, &[term.clone(), Term::int(10)]),
                NativeOutcome::Except(_)
            ));
            assert!(matches!(
                call("phash", 2, &[term, Term::int(10)]),
                NativeOutcome::Except(_)
            ));
        }
    }
}
