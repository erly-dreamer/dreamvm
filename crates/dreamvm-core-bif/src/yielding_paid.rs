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

use crate::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use crate::{BifCtx, BifRet, BifVal};

/// The result at `roots[0]` and the work units still owed for it.
pub struct PaidWork {
    units_left: u64,
    units_per_red: u64,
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
        if self.units_left <= slice {
            return CoreYieldStep::Complete {
                result: roots[0],
                reductions: u32::try_from(self.units_left / self.units_per_red).unwrap_or(u32::MAX),
            };
        }
        // A slice that leaves work over bills all its reductions, as OTP's
        // traps do (`BUMP_ALL_REDS`).
        self.units_left -= slice;
        CoreYieldStep::BudgetExhausted {
            reductions: reductions_budget,
        }
    }
}

/// Returns `result`, charging `units` of work at `units_per_red`: in the
/// call when it fits `inline_reductions`, otherwise across turns.
pub fn pay_for<'call>(
    result: RawWord,
    units: u64,
    units_per_red: u64,
    inline_reductions: u64,
) -> BifRet<'call> {
    if units <= inline_reductions * units_per_red {
        crate::registry::charge_reductions(
            1 + u32::try_from(units / units_per_red).unwrap_or(u32::MAX),
        );
        return BifRet::ok(BifVal::from_raw_unchecked_call(result));
    }
    let mut roots = ProcWordVec::with_capacity_in(1, OriginAlloc::new());
    roots.push(result);
    yield_core_bif(
        Box::new(PaidWork {
            units_left: units,
            units_per_red,
        }),
        roots,
    )
}
