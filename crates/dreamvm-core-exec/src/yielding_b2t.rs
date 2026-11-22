//! Cooperative chunked `erlang:binary_to_term/1,2` over large binaries.
//!
//! Inputs up to `128 KiB` decode directly onto `heap.young` in Slice 0 with
//! zero `DetachedEtfSlab` copy. Larger inputs decode across turns into a
//! detached slab, reporting the real public MFA (`erlang:binary_to_term/1,2`).

use std::sync::Arc;

use dreamvm_core_bif::BifCtx;
use dreamvm_core_bif::BifErr;
use dreamvm_core_bif::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, LiveExports};
use dreamvm_core_heap::cold_resources::{ColdResourceTable, SharedColdResourceTable};
use dreamvm_core_heap::etf_wire::{
    DecodeSlice, DetachedEtfSlab, EtfContext, EtfDecodeCursor, ExportEntries, VmIdentity,
    decode_etf_body_slice_to_detached,
};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_etf::core_wire::{
    CoreEtfErr, PreparedBinaryToTerm, decode_prepared_to_heap, used_word,
};

/// Maximum v131 byte length decoded directly onto `heap.young` in Slice 0 (`128 KiB`).
pub(crate) const INLINE_DECODE_BYTES: usize = 131_072;

/// Decode work units per reduction (`128`, `>> 7`).
const DECODE_UNITS_PER_RED_SHIFT: u32 = 7;

/// Reductions charged for `units` of decode work (`units >> 7`).
#[inline]
pub(crate) fn decode_reductions(units: u64) -> u32 {
    u32::try_from(units >> DECODE_UNITS_PER_RED_SHIFT).unwrap_or(u32::MAX)
}

/// The failure an ETF decode error raises.
pub(crate) fn decode_failure(err: &CoreEtfErr) -> BifErr {
    match err {
        CoreEtfErr::SystemLimit => BifErr::SystemLimit,
        _ => BifErr::BadArg,
    }
}

/// A `binary_to_term` decode in slices for inputs larger than [`INLINE_DECODE_BYTES`].
pub(crate) struct BinaryToTerm {
    prepared: PreparedBinaryToTerm<'static>,
    used: bool,
    safe: bool,
    cursor: EtfDecodeCursor,
    slab: DetachedEtfSlab,
    nodes: Arc<NodeIdentityTable>,
    local_id: VmIdentity,
    cold_table: Option<SharedColdResourceTable>,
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
            billed_units: 0,
        }
    }

    fn bill(&mut self) -> u32 {
        let total = self.cursor.units();
        let reductions = (total >> DECODE_UNITS_PER_RED_SHIFT)
            - (self.billed_units >> DECODE_UNITS_PER_RED_SHIFT);
        self.billed_units = total;
        u32::try_from(reductions).unwrap_or(u32::MAX)
    }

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
            Err(err) => Self::fail(&err, 1),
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
}

impl BinaryToTerm {
    fn entries<'a>(&self, exports: Option<LiveExports<'a>>) -> Option<ExportEntries<'a>> {
        exports.map(|e| {
            if self.safe {
                ExportEntries::Active(e.active)
            } else {
                ExportEntries::MakeStub(e.make_stub)
            }
        })
    }

    fn slice(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        reductions_budget: u32,
        exports: Option<LiveExports<'_>>,
    ) -> CoreYieldStep {
        if self.billed_units == 0 && self.prepared.v131.len() <= INLINE_DECODE_BYTES {
            return self.decode_to_heap(ctx, atoms, exports);
        }
        let budget = u64::from(reductions_budget.max(1)) << DECODE_UNITS_PER_RED_SHIFT;
        let limit = self.cursor.units().saturating_add(budget);
        let ectx = EtfContext {
            atoms,
            nodes: &self.nodes,
            local_id: &self.local_id,
            cold_table: self.cold_table.as_ref(),
        };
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
            Ok(DecodeSlice::Paused) => {
                return CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                };
            }
            Ok(DecodeSlice::Done { root, used }) => (root, used),
            Err(err) => return Self::fail(&err.into(), reductions.max(1)),
        };
        let decoded = match self.prepared.finish(root, 1 + used_body) {
            Ok(decoded) => decoded,
            Err(err) => return Self::fail(&err, reductions.max(1)),
        };
        let used = if self.used {
            match used_word(decoded.bytes_consumed) {
                Ok(w) => Some(w),
                Err(err) => return Self::fail(&err, reductions.max(1)),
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
