//! `erlang:phash2/1,2` and legacy `erlang:phash/2`.
//!
//! The representation-neutral algorithms live in `erly-term-hash`; the
//! borrowed DREAM adapter lives in `dreamvm-term`. This module owns only the
//! BIF range, exception, and reduction-accounting contracts plus the
//! Rust-callable service facade.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingPortableHashAlgorithm, YieldingPortableHashStep, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Term, portable_hash};

/// Term nodes visited per extra reduction charged by `phash2`.
///
/// OTP's yielding driver charges by traversal work. DREAM currently performs
/// one bounded-stack activation and charges the completed work after the
/// canonical core returns. The flat BIF descriptor still owns the baseline
/// reduction.
#[cfg(not(feature = "term-heap-kernel-migration"))]
const PHASH2_NODES_PER_REDUCTION: u32 = 32;

#[cfg(feature = "term-heap-kernel-migration")]
const PORTABLE_HASH_WORK_PER_SLICE: u32 = 256;

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg_hash_error(_: portable_hash::HashError) -> Exception {
    Exception::badarg_no_interner()
}

/// `erlang:phash2/1` -- portable hash masked to `0..2^27`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn phash2_range(term: &Term, range: u64) -> Option<u32> {
    portable_hash::phash2_range(term, range)
        .expect("portable phash2 requires an ordinary BEAM term")
}

/// `erlang:phash/2` -- the one-based legacy portable hash.
///
/// `Range` must be in `1..=2^32`; `2^32` may return the bignum `2^32`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum PortableHashResult {
    Hash2Default,
    Hash2Range(YieldingRootId),
    LegacyRange(YieldingRootId),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PortableHashResult {
    const fn algorithm(self) -> YieldingPortableHashAlgorithm {
        match self {
            Self::Hash2Default | Self::Hash2Range(_) => YieldingPortableHashAlgorithm::Hash2,
            Self::LegacyRange(_) => YieldingPortableHashAlgorithm::Legacy,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PortableHashSeed {
    result: PortableHashSeedResult,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum PortableHashSeedResult {
    Hash2Default,
    Hash2Range,
    LegacyRange,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PortableHashSeed {
    fn root_seed_count(&self) -> usize {
        match self.result {
            PortableHashSeedResult::Hash2Default => 1,
            PortableHashSeedResult::Hash2Range | PortableHashSeedResult::LegacyRange => 2,
        }
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (source, result) = match (self.result, roots) {
            (PortableHashSeedResult::Hash2Default, [source]) => {
                (*source, PortableHashResult::Hash2Default)
            }
            (PortableHashSeedResult::Hash2Range, [source, range]) => {
                (*source, PortableHashResult::Hash2Range(*range))
            }
            (PortableHashSeedResult::LegacyRange, [source, range]) => {
                (*source, PortableHashResult::LegacyRange(*range))
            }
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        Ok(Box::new(PortableHashContinuation {
            source,
            result,
            range: None,
            pending_terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum PortableHashTerminal {
    Return(u64),
    Badarg,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PortableHashContinuation {
    source: YieldingRootId,
    result: PortableHashResult,
    range: Option<u64>,
    /// Retains the completed hash after the resident hash session is retired.
    pending_terminal: Option<PortableHashTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PortableHashContinuation {
    fn prepare_range(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<bool, YieldingResumeFailure> {
        let range_root = match self.result {
            PortableHashResult::Hash2Default => return Ok(true),
            PortableHashResult::Hash2Range(root) | PortableHashResult::LegacyRange(root) => root,
        };
        if self.range.is_some() {
            return Ok(true);
        }
        let Some(range) = context.portable_hash_range(range_root)? else {
            return Ok(false);
        };
        self.range = Some(range);
        Ok(true)
    }

    fn final_value(&self, hash: u32) -> Result<u64, YieldingResumeFailure> {
        match self.result {
            PortableHashResult::Hash2Default => Ok(u64::from(hash & ((1u32 << 27) - 1))),
            PortableHashResult::Hash2Range(_) => {
                let range = self.range.ok_or(YieldingResumeFailure::BackendInvariant)?;
                Ok(if range == (1u64 << 32) {
                    u64::from(hash)
                } else {
                    u64::from(hash) % range
                })
            }
            PortableHashResult::LegacyRange(_) => {
                let range = self.range.ok_or(YieldingResumeFailure::BackendInvariant)?;
                Ok(if range == (1u64 << 32) {
                    u64::from(hash) + 1
                } else {
                    1 + u64::from(hash) % range
                })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PortableHashContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0;
        if self.pending_terminal.is_none() {
            if !self.prepare_range(context)? {
                self.pending_terminal = Some(PortableHashTerminal::Badarg);
            } else {
                match context.advance_portable_hash(
                    self.source,
                    self.result.algorithm(),
                    PORTABLE_HASH_WORK_PER_SLICE,
                )? {
                    YieldingPortableHashStep::Pending { reductions } => {
                        return Ok(YieldingBifStep::Yielded { reductions });
                    }
                    YieldingPortableHashStep::Badarg { reductions: work } => {
                        reductions = work;
                        self.pending_terminal = Some(PortableHashTerminal::Badarg);
                    }
                    YieldingPortableHashStep::Ready {
                        hash,
                        reductions: work,
                    } => {
                        reductions = work;
                        self.pending_terminal =
                            Some(PortableHashTerminal::Return(self.final_value(hash)?));
                    }
                }
            }
        }
        let pending = self
            .pending_terminal
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let terminal = match pending {
            PortableHashTerminal::Return(value) => {
                context.return_term(&[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.unsigned_integer(value)?;
                    builder.select_result(value)
                })
            }
            PortableHashTerminal::Badarg => context.raise_badarg(),
        };
        match terminal {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded {
                reductions: reductions.max(1),
            }),
            Err(failure) => Err(failure),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_portable_hash(result: PortableHashSeedResult) -> YieldingBifStart {
    YieldingBifStart::new(PortableHashSeed { result })
}

/// Selected `erlang:phash2/1` through the resident yielding authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash2",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_phash2_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_portable_hash(
        PortableHashSeedResult::Hash2Default,
    ))
}

/// Selected `erlang:phash2/2` through the resident yielding authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash2",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_phash2_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_portable_hash(
        PortableHashSeedResult::Hash2Range,
    ))
}

/// Selected legacy `erlang:phash/2` through the resident yielding authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_phash_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_portable_hash(
        PortableHashSeedResult::LegacyRange,
    ))
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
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
