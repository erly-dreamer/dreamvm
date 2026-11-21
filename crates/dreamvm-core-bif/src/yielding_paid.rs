//! A BIF result computed in the call whose work OTP spreads across the
//! caller's turns: the call parks until the turns it owes are paid, billing
//! as OTP's trapping BIF bills its slices.
//!
//! [`PaidWork`] suits BIFs whose Rust work is a fraction of OTP's for the
//! same input, so computing at once costs the scheduler little, while the
//! process still gives up the turns and bills the reductions OTP's would.

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord};

use crate::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, TrapMfa, yield_core_bif};
use crate::{BifCtx, BifRet, BifVal};

/// The result at `roots[0]` and the work units still owed for it.
pub struct PaidWork {
    units_left: u64,
    units_per_red: u64,
    /// The slice after the first that runs out does the rest at once, as
    /// some OTP traps do (`binary_copy_trap`).
    rest_at_once: bool,
    settle_after_first: bool,
    trap: Option<TrapMfa>,
}

impl PaidWork {
    /// `units` of work still owed at `units_per_red`, parked in `trap` (the
    /// BIF's own export when `None`), for a result the caller keeps at
    /// `roots[0]`.
    #[must_use]
    pub fn owing(units: u64, units_per_red: u64, trap: Option<TrapMfa>) -> Self {
        Self {
            units_left: units,
            units_per_red,
            rest_at_once: false,
            settle_after_first: false,
            trap,
        }
    }
}

impl CoreYieldingBif for PaidWork {
    fn step(
        &mut self,
        _ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let slice = u64::from(reductions_budget) * self.units_per_red;
        if self.units_left <= slice || self.rest_at_once {
            return CoreYieldStep::Complete {
                result: roots[0],
                reductions: u32::try_from(self.units_left / self.units_per_red).unwrap_or(u32::MAX),
            };
        }
        // A slice that leaves work over bills all its reductions, as OTP's
        // traps do (`BUMP_ALL_REDS`).
        self.units_left -= slice;
        self.rest_at_once = self.settle_after_first;
        CoreYieldStep::BudgetExhausted {
            reductions: reductions_budget,
        }
    }

    fn trap_mfa(&self) -> Option<TrapMfa> {
        self.trap
    }
}

/// Returns `result`, charging `units` of work at `units_per_red`: in the
/// call when it fits `inline_reductions`, otherwise across turns, parked in
/// `trap` (the BIF's own export when `None`).
pub fn pay_for<'call>(
    result: RawWord,
    units: u64,
    units_per_red: u64,
    inline_reductions: u64,
    trap: Option<TrapMfa>,
) -> BifRet<'call> {
    pay(result, units, units_per_red, inline_reductions, false, trap)
}

/// [`pay_for`] for work OTP finishes in the slice after its first trap,
/// however much is left, billing what that slice can hold
/// (`binary_copy_trap`).
pub fn pay_for_settling_after_first<'call>(
    result: RawWord,
    units: u64,
    units_per_red: u64,
    inline_reductions: u64,
    trap: Option<TrapMfa>,
) -> BifRet<'call> {
    pay(result, units, units_per_red, inline_reductions, true, trap)
}

fn pay<'call>(
    result: RawWord,
    units: u64,
    units_per_red: u64,
    inline_reductions: u64,
    settle_after_first: bool,
    trap: Option<TrapMfa>,
) -> BifRet<'call> {
    if units <= inline_reductions * units_per_red {
        crate::registry::charge_reductions(
            1 + u32::try_from(units / units_per_red).unwrap_or(u32::MAX),
        );
        return BifRet::ok(BifVal::from_raw_unchecked_call(result));
    }
    let mut roots = ProcWordVec::with_capacity_in(1, OriginAlloc::new());
    roots.push(result);
    let mut work = PaidWork::owing(units, units_per_red, trap);
    work.settle_after_first = settle_after_first;
    yield_core_bif(Box::new(work), roots)
}
