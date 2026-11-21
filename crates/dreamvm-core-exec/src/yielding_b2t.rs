//! `erlang:binary_to_term/1,2` over a large binary, decoded across the
//! caller's turns as OTP's trapping `binary_to_term` does
//! (`binary_to_term_int` in `external.c`).
//!
//! The term is decoded into a detached slab outside the process heap, so a
//! collection while the call is parked has none of it to trace, and it is
//! copied onto the heap when the decode finishes. Work is billed in OTP's
//! units: 128 to a reduction.

use std::sync::Arc;

use dreamvm_core_bif::BifCtx;
use dreamvm_core_bif::BifErr;
use dreamvm_core_bif::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, LiveExports};
use dreamvm_core_heap::cold_resources::{ColdResourceTable, SharedColdResourceTable};
use dreamvm_core_heap::etf_wire::{
    DecodeSlice, DetachedEtfSlab, ETF_DECODE_UNITS_PER_REDUCTION, EtfContext, EtfDecodeCursor,
    ExportEntries, VmIdentity, decode_etf_body_slice_to_detached,
};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_etf::core_wire::{
    CoreEtfErr, PreparedBinaryToTerm, decode_prepared_to_heap, used_word,
};

/// The most work, in units, a call decodes without giving up the turn: 64
/// reductions, so a call no larger overruns its slice by no more than that.
pub(crate) const INLINE_DECODE_UNITS: u64 = 64 * ETF_DECODE_UNITS_PER_REDUCTION;

/// An upper bound on the units decoding `len` v131 bytes costs: every term
/// spans at least a byte and costs at most three units a byte it spans.
pub(crate) fn decode_units_bound(len: usize) -> u64 {
    3 * len as u64 + 2
}

/// The reductions `units` of work cost beyond the call's own.
pub(crate) fn decode_reductions(units: u64) -> u32 {
    u32::try_from(units / ETF_DECODE_UNITS_PER_REDUCTION).unwrap_or(u32::MAX)
}

/// The failure an ETF decode error raises.
pub(crate) fn decode_failure(err: &CoreEtfErr) -> BifErr {
    match err {
        CoreEtfErr::SystemLimit => BifErr::SystemLimit,
        _ => BifErr::BadArg,
    }
}

/// A `binary_to_term` decode in slices.
pub(crate) struct BinaryToTerm {
    prepared: PreparedBinaryToTerm<'static>,
    /// Whether the result is `{Term, BytesUsed}`.
    used: bool,
    /// `safe`: an `EXPORT_EXT` must name an active entry; otherwise the
    /// decode makes a stub for it.
    safe: bool,
    cursor: EtfDecodeCursor,
    slab: DetachedEtfSlab,
    nodes: Arc<NodeIdentityTable>,
    local_id: VmIdentity,
    /// The VM's resource table, which resolves encoded cold handles.
    cold_table: Option<SharedColdResourceTable>,
    /// The units of [`PreparedBinaryToTerm::units`] the slices so far have
    /// paid. The preparation ran when the call started; the slices bill it
    /// in turn, as OTP inflates a compressed binary over its first slices.
    prepare_paid: u64,
    /// The units the slices so far have billed.
    billed_units: u64,
}

impl BinaryToTerm {
    pub(crate) fn new(
        prepared: PreparedBinaryToTerm<'_>,
        used: bool,
        safe: bool,
        nodes: Arc<NodeIdentityTable>,
        local_id: VmIdentity,
        cold_table: Option<SharedColdResourceTable>,
    ) -> Self {
        Self {
            prepared: prepared.into_owned(),
            used,
            safe,
            cursor: EtfDecodeCursor::default(),
            slab: DetachedEtfSlab::new(),
            nodes,
            local_id,
            cold_table,
            prepare_paid: 0,
            billed_units: 0,
        }
    }

    /// The reductions for the units spent since the last slice billed.
    fn bill(&mut self) -> u32 {
        let total = self.prepare_paid + self.cursor.units();
        let per = ETF_DECODE_UNITS_PER_REDUCTION;
        let reductions = total / per - self.billed_units / per;
        self.billed_units = total;
        u32::try_from(reductions).unwrap_or(u32::MAX)
    }

    /// Decodes the whole term straight onto the heap in this slice.
    fn decode_to_heap(
        &self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        exports: Option<LiveExports<'_>>,
    ) -> CoreYieldStep {
        let ectx = EtfContext {
            atoms,
            nodes: &self.nodes,
            local_id: &self.local_id,
            cold_table: self.cold_table.as_ref(),
        };
        match decode_prepared_to_heap(
            &self.prepared,
            &mut ctx.heap,
            ectx,
            self.used,
            self.entries(exports),
            exports.and_then(|e| e.local_funs),
        ) {
            Ok((decoded, units)) => CoreYieldStep::Complete {
                result: decoded.root,
                reductions: decode_reductions(units),
            },
            // Billed as far as the preparation, as OTP bills a failed decode
            // for the work it did.
            Err(err) => Self::fail(&err, decode_reductions(self.prepared.units)),
        }
    }

    fn fail(err: &CoreEtfErr, reductions: u32) -> CoreYieldStep {
        CoreYieldStep::Failed {
            err: decode_failure(err),
            culprit: RawWord::nil(),
            reductions,
        }
    }

    /// No words of the process heap to keep between slices.
    pub(crate) fn roots() -> ProcWordVec {
        ProcWordVec::new_in(OriginAlloc::new())
    }
}

impl CoreYieldingBif for BinaryToTerm {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        _roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        self.slice(ctx, atoms, reductions_budget, None)
    }

    fn step_with_exports(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        _roots: &mut ProcWordVec,
        reductions_budget: u32,
        exports: LiveExports<'_>,
    ) -> CoreYieldStep {
        self.slice(ctx, atoms, reductions_budget, Some(exports))
    }

    fn trap_mfa(&self) -> Option<dreamvm_core_bif::compat_v1_shim::TrapMfa> {
        Some(("erts_internal", "binary_to_term_trap", 1))
    }
}

impl BinaryToTerm {
    /// How this decode resolves `EXPORT_EXT` against `exports`.
    fn entries<'a>(&self, exports: Option<LiveExports<'a>>) -> Option<ExportEntries<'a>> {
        exports.map(|e| {
            if self.safe {
                ExportEntries::Active(e.active)
            } else {
                ExportEntries::MakeStub(e.make_stub)
            }
        })
    }

    /// One slice, resolving exports against the code loaded now.
    fn slice(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        reductions_budget: u32,
        exports: Option<LiveExports<'_>>,
    ) -> CoreYieldStep {
        let mut budget = u64::from(reductions_budget) * ETF_DECODE_UNITS_PER_REDUCTION;
        // A decode the slice's budget certainly covers needs no slab.
        if self.billed_units == 0
            && self.prepared.units + decode_units_bound(self.prepared.v131.len()) <= budget
        {
            return self.decode_to_heap(ctx, atoms, exports);
        }
        let owed = self.prepared.units - self.prepare_paid;
        if owed > 0 {
            let pay = owed.min(budget);
            self.prepare_paid += pay;
            budget -= pay;
            if budget == 0 {
                return CoreYieldStep::BudgetExhausted {
                    reductions: self.bill(),
                };
            }
        }
        let limit = self.cursor.units().saturating_add(budget);
        let ectx = EtfContext {
            atoms,
            nodes: &self.nodes,
            local_id: &self.local_id,
            cold_table: self.cold_table.as_ref(),
        };
        // `prepare_binary_to_term` checked the version byte.
        let body = self.prepared.v131.get(1..).unwrap_or_default();
        let entries = self.entries(exports);
        let slice = decode_etf_body_slice_to_detached(
            body,
            &mut self.cursor,
            &mut self.slab,
            ectx,
            self.prepared.opts,
            entries,
            exports.and_then(|e| e.local_funs),
            limit,
        );
        let reductions = self.bill();
        let (root, used_body) = match slice {
            Ok(DecodeSlice::Paused) => return CoreYieldStep::BudgetExhausted { reductions },
            Ok(DecodeSlice::Done { root, used }) => (root, used),
            Err(err) => return Self::fail(&err.into(), reductions),
        };
        let decoded = match self.prepared.finish(root, 1 + used_body) {
            Ok(decoded) => decoded,
            Err(err) => return Self::fail(&err, reductions),
        };
        let used = if self.used {
            match used_word(decoded.bytes_consumed) {
                Ok(w) => Some(w),
                Err(err) => return Self::fail(&err, reductions),
            }
        } else {
            None
        };
        let mut result = self.slab.copy_root_to_heap(&mut ctx.heap);
        if let Some(used) = used {
            result = ctx.heap.alloc_tuple2(result, used);
        }
        CoreYieldStep::Complete { result, reductions }
    }
}
