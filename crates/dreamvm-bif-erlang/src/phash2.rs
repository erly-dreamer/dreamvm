//! `erlang:phash2/1,2` and legacy `erlang:phash/2`.
//!
//! The representation-neutral algorithms live in `erly-term-hash`; the
//! borrowed DREAM adapter lives in `dreamvm-term`. This module owns only the
//! BIF range, exception, and reduction-accounting contracts plus the
//! Rust-callable service facade.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingPortableHashAlgorithm, YieldingPortableHashStep, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Term, portable_hash};

#[cfg(feature = "term-heap-kernel-migration")]
const PORTABLE_HASH_WORK_PER_SLICE: u32 = 256;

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
    use super::*;

    #[test]
    fn rust_services_share_the_canonical_adapter() {
        for term in [
            Term::int(42),
            Term::tuple2(Term::atom(erly_symbols::Atom::known("ok")), Term::int(-7)),
            Term::binary(vec![1, 2, 3]),
        ] {
            let outcome = portable_hash::make_hash2(&term).unwrap();
            assert_eq!(phash2(&term), outcome.hash & ((1u32 << 27) - 1));
            assert_eq!(phash2_range(&term, 1u64 << 32), Some(outcome.hash));
        }
    }

    #[test]
    fn rust_service_rejects_invalid_ranges() {
        assert_eq!(phash2_range(&Term::int(1), 0), None);
        assert_eq!(phash2_range(&Term::int(1), (1u64 << 32) + 1), None);
    }
}
