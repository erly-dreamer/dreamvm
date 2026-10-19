//! `erlang:phash2/1,2` and legacy `erlang:phash/2`.
//!
//! The representation-neutral algorithms live in `erly-term-hash`; the
//! borrowed DREAM adapter lives in `dreamvm-term`. This module owns only the
//! BIF range, exception, and reduction-accounting contracts plus the
//! Rust-callable service facade.

use dreamvm_bif_traits::{BifArgs, NativeCall};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingPortableHashAlgorithm, YieldingPortableHashStep, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

const PORTABLE_HASH_WORK_PER_SLICE: u32 = 256;

/// OTP spends `ITERATIONS_PER_RED` (64) loop iterations a reduction in
/// `erl_term_hashing.c`. The resident hasher counts a begin, an end and a leaf
/// as separate events where OTP's loop makes about half as many iterations, so
/// two events are one iteration.
const PORTABLE_HASH_EVENTS_PER_REDUCTION: u32 = 128;

#[derive(Clone, Copy)]
enum PortableHashResult {
    Hash2Default,
    Hash2Range(YieldingRootId),
    LegacyRange(YieldingRootId),
}

impl PortableHashResult {
    const fn algorithm(self) -> YieldingPortableHashAlgorithm {
        match self {
            Self::Hash2Default | Self::Hash2Range(_) => YieldingPortableHashAlgorithm::Hash2,
            Self::LegacyRange(_) => YieldingPortableHashAlgorithm::Legacy,
        }
    }
}

struct PortableHashSeed {
    result: PortableHashSeedResult,
}

#[derive(Clone, Copy)]
enum PortableHashSeedResult {
    Hash2Default,
    Hash2Range,
    LegacyRange,
}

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
            events: 0,
        }))
    }
}

#[derive(Clone, Copy)]
enum PortableHashTerminal {
    Return(u64),
    Badarg,
}

struct PortableHashContinuation {
    source: YieldingRootId,
    result: PortableHashResult,
    range: Option<u64>,
    /// Retains the completed hash after the resident hash session is retired.
    pending_terminal: Option<PortableHashTerminal>,
    /// Hash events spent since the last whole reduction was billed.
    events: u32,
}

impl PortableHashContinuation {
    fn bill(&mut self, work: u32) -> u32 {
        let total = self.events.saturating_add(work);
        self.events = total % PORTABLE_HASH_EVENTS_PER_REDUCTION;
        total / PORTABLE_HASH_EVENTS_PER_REDUCTION
    }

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
                // A slice keeps advancing while it makes progress, so a hash
                // that needs stack capacity every few events is not split into
                // one slice per event; each slice that bills nothing costs the
                // scheduler a reduction.
                let mut spent = 0_u32;
                let mut idle = 0;
                loop {
                    match context.advance_portable_hash(
                        self.source,
                        self.result.algorithm(),
                        PORTABLE_HASH_WORK_PER_SLICE,
                    )? {
                        YieldingPortableHashStep::Pending { work } => {
                            spent = spent.saturating_add(work);
                            idle = if work == 0 { idle + 1 } else { 0 };
                            if spent >= PORTABLE_HASH_WORK_PER_SLICE || idle > 2 {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: self.bill(spent),
                                });
                            }
                        }
                        YieldingPortableHashStep::Badarg => {
                            reductions = 1;
                            self.pending_terminal = Some(PortableHashTerminal::Badarg);
                            break;
                        }
                        YieldingPortableHashStep::Ready { hash, work } => {
                            reductions = self.bill(spent.saturating_add(work));
                            self.pending_terminal =
                                Some(PortableHashTerminal::Return(self.final_value(hash)?));
                            break;
                        }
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

fn start_portable_hash(result: PortableHashSeedResult) -> YieldingBifStart {
    YieldingBifStart::new(PortableHashSeed { result })
}

/// Selected `erlang:phash2/1` through the resident yielding authority.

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
