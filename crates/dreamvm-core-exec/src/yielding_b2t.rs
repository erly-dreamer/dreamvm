//! Cooperative chunked `erlang:binary_to_term/1,2` over large binaries.
//!
//! Inputs up to `128 KiB` decode directly onto `heap.young` in Slice 0 with
//! zero `DetachedEtfSlab` copy. Larger inputs decode across turns into a
//! detached slab, reporting the real public MFA (`erlang:binary_to_term/1,2`).

use std::sync::Arc;

use dreamvm_core_bif::BifCtx;
use dreamvm_core_bif::BifErr;
use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, LiveExports};
use dreamvm_core_heap::cold_resources::{ColdResourceTable, SharedColdResourceTable};
use dreamvm_core_heap::etf_wire::{
    DecodeSlice, DetachedEtfSlab, EtfContext, EtfDecodeCursor, ExportEntries, VmIdentity,
    decode_etf_body_slice_to_detached,
};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_etf::core_wire::{
    CoreEtfErr, PreparedBinaryToTerm, decode_prepared_to_heap, local_hash_seed, used_word,
};

/// Maximum v131 byte length decoded directly onto `heap.young` in Slice 0 (`128 KiB`).
pub(crate) const INLINE_DECODE_BYTES: usize = 131_072;

/// Decode work units per reduction (`64`, `>> 6`).
const DECODE_UNITS_PER_RED_SHIFT: u32 = 6;

/// Reductions charged for `units` of decode work (`units >> 6`).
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

/// A partial decode: where it stands, and what it has built.
#[derive(Default)]
struct ActiveB2tDecode {
    cursor: EtfDecodeCursor,
    slab: DetachedEtfSlab,
}

/// A `binary_to_term` decode in slices for inputs larger than [`INLINE_DECODE_BYTES`].
pub(crate) struct BinaryToTerm {
    prepared: PreparedBinaryToTerm<'static>,
    used: bool,
    safe: bool,
    /// Absent while a slice runs, and for good once one failed or finished.
    decode_state: Option<ActiveB2tDecode>,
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
            decode_state: Some(ActiveB2tDecode::default()),
            nodes,
            local_id,
            cold_table,
            billed_units: 0,
        }
    }

    fn bill(&mut self, total: u64) -> u32 {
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
            Some(local_hash_seed(self.local_id.creation)),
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
        // Only a pause puts the state back, so no failed decode can resume.
        let Some(mut active) = self.decode_state.take() else {
            return Self::fail(&CoreEtfErr::BadArg, 1);
        };
        if self.billed_units == 0 && self.prepared.v131().len() <= INLINE_DECODE_BYTES {
            return self.decode_to_heap(ctx, atoms, exports);
        }
        let body = match self.prepared.validated_body_for_decode(
            atoms,
            Some(local_hash_seed(self.local_id.creation)),
            self.used,
        ) {
            Ok(body) => body,
            Err(err) => return Self::fail(&err, 1),
        };
        let budget = u64::from(reductions_budget.max(1)) << DECODE_UNITS_PER_RED_SHIFT;
        let limit = active.cursor.units().saturating_add(budget);
        let ectx = EtfContext {
            atoms,
            nodes: &self.nodes,
            local_id: &self.local_id,
            cold_table: self.cold_table.as_ref(),
        };
        let entries = self.entries(exports);
        let slice = decode_etf_body_slice_to_detached(
            body,
            &mut active.cursor,
            &mut active.slab,
            ectx,
            self.prepared.opts(),
            entries,
            exports.and_then(|e| e.local_funs),
            limit,
        );
        let reductions = self.bill(active.cursor.units());
        let (root, used_body) = match slice {
            Ok(DecodeSlice::Paused) => {
                self.decode_state = Some(active);
                return CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                };
            }
            Ok(DecodeSlice::Done { root, used }) => (root, used),
            Err(err) => return Self::fail(&err.into(), reductions.max(1)),
        };
        let decoded = self.prepared.finish(root, 1 + used_body);
        let used = if self.used {
            match used_word(decoded.bytes_consumed) {
                Ok(w) => Some(w),
                Err(err) => return Self::fail(&err, reductions.max(1)),
            }
        } else {
            None
        };
        let mut result = active.slab.copy_root_to_heap(&mut ctx.heap);
        if let Some(used) = used {
            result = ctx.heap.alloc_tuple2(result, used);
        }
        CoreYieldStep::Complete { result, reductions }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_etf::core_wire::{
        CoreBinaryToTermOpts, CoreTermToBinaryOpts, prepare_binary_to_term,
        term_to_binary_with_opts,
    };

    const CREATION: u32 = 3;

    /// The pid [`wrapped_pid`] wraps.
    const PID: RawWord = RawWord::local_pid(0, 1, 5);

    /// A list of `len` elements `[wrapper..., 1, 1, ...]`, ended by `tail`.
    fn list_v131(wrapper: &[u8], len: u32, tail: u8) -> Vec<u8> {
        let mut bytes = vec![131, 108];
        bytes.extend((len + u32::from(!wrapper.is_empty())).to_be_bytes());
        bytes.extend(wrapper);
        bytes.extend([97, 1].repeat(len as usize));
        bytes.push(tail);
        bytes
    }

    /// `121, Hash, Pid` of this node.
    fn wrapped_pid(atoms: &AtomTable) -> Vec<u8> {
        let slab = DetachedEtfSlab::new();
        let ctx = EtfContext {
            atoms,
            nodes: &NodeIdentityTable::new(),
            local_id: &VmIdentity::new(atoms, "b2t@localhost", CREATION),
            cold_table: None,
        };
        let opts = CoreTermToBinaryOpts {
            local: true,
            local_hash_seed: local_hash_seed(CREATION),
            ..Default::default()
        };
        term_to_binary_with_opts(&slab.as_turn_read(), PID, ctx, opts)
            .expect("encode")
            .split_off(1)
    }

    /// A decode of `bytes`, prepared on the node with [`CREATION`], on one with `creation`.
    fn decode(bytes: &[u8], atoms: &AtomTable, creation: u32, safe: bool) -> BinaryToTerm {
        let opts = CoreBinaryToTermOpts {
            safe,
            local_hash_seed: Some(local_hash_seed(CREATION)),
            ..Default::default()
        };
        let prepared = prepare_binary_to_term(bytes, atoms, opts).expect("prepare");
        let local_id = VmIdentity::new(atoms, "b2t@localhost", creation);
        let nodes = Arc::new(NodeIdentityTable::new());
        BinaryToTerm::new(prepared, false, safe, nodes, local_id, None)
    }

    fn step(work: &mut BinaryToTerm, atoms: &AtomTable, budget: u32) -> CoreYieldStep {
        step_on(&mut heap(), work, atoms, budget)
    }

    fn heap() -> RegionOwner {
        RegionOwner::with_capacity(1 << 20, 64)
    }

    fn step_on(
        owner: &mut RegionOwner,
        work: &mut BinaryToTerm,
        atoms: &AtomTable,
        budget: u32,
    ) -> CoreYieldStep {
        let (step, overflow) = owner
            .with_bif_ctx(|ctx| {
                let top = ctx.heap.young_top;
                let step = work.slice(ctx, atoms, budget, None);
                if !matches!(step, CoreYieldStep::Complete { .. }) {
                    assert_eq!(ctx.heap.young_top, top, "only a finished decode publishes");
                }
                step
            })
            .expect("ctx");
        assert!(overflow.is_none());
        step
    }

    fn assert_failed_for_good(work: &mut BinaryToTerm, atoms: &AtomTable, budget: u32) {
        for _ in 0..2 {
            let step = step(work, atoms, budget);
            assert!(matches!(
                step,
                CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    ..
                }
            ));
            assert!(work.decode_state.is_none());
        }
    }

    #[test]
    fn a_wrapped_pid_decodes_across_slices() {
        let atoms = AtomTable::with_bootstrap();
        let wrapper = wrapped_pid(&atoms);
        let first = list_v131(&wrapper, 100_000, 106);
        // The wrapper ends the list, many slices in: `[1, 1, ..., Pid]`.
        let mut last = list_v131(&[], 100_000, 106);
        last[2..6].copy_from_slice(&100_001u32.to_be_bytes());
        last.splice(last.len() - 1..last.len() - 1, wrapper);
        for (bytes, pid_at) in [(first, 0), (last, 100_000)] {
            let mut work = decode(&bytes, &atoms, CREATION, false);
            let mut owner = heap();
            let mut pauses = 0;
            let list = loop {
                match step_on(&mut owner, &mut work, &atoms, 500) {
                    CoreYieldStep::BudgetExhausted { .. } => {
                        assert!(work.decode_state.is_some());
                        pauses += 1;
                    }
                    CoreYieldStep::Complete { result, .. } => break result,
                    _ => panic!("the decode must complete, after {pauses} pauses"),
                }
            };
            assert!(pauses > 2);
            assert!(work.decode_state.is_none());
            let elems = owner
                .with_turn_read(list, |read, _| {
                    let mut elems = Vec::new();
                    let mut cell = list;
                    while let Some((head, tail)) = read.as_cons(read.brand(cell)) {
                        elems.push(head.raw());
                        cell = tail.raw();
                    }
                    assert!(cell.is_nil());
                    elems
                })
                .expect("turn read");
            assert_eq!(elems.len(), 100_001);
            for (at, elem) in elems.into_iter().enumerate() {
                let want = if at == pid_at { PID } else { RawWord::small(1) };
                assert_eq!(elem, want, "element {at}");
            }
            // The finished decode cannot run again.
            assert_failed_for_good(&mut work, &atoms, 500);
        }
    }

    #[test]
    fn a_failed_slice_drops_the_partial_decode() {
        let atoms = AtomTable::with_bootstrap();
        let bytes = list_v131(&[], 100_000, 255);
        let mut work = decode(&bytes, &atoms, CREATION, false);
        assert!(matches!(
            step(&mut work, &atoms, 10),
            CoreYieldStep::BudgetExhausted { .. }
        ));
        assert_failed_for_good(&mut work, &atoms, u32::MAX);
    }

    #[test]
    fn another_atom_table_or_incarnation_is_refused() {
        let atoms = AtomTable::with_bootstrap();
        let other = AtomTable::with_bootstrap();
        // Both the decode onto the heap and the one in slices.
        for len in [10, 100_000] {
            let mut work = decode(&list_v131(&[], len, 106), &atoms, CREATION, true);
            assert_failed_for_good(&mut work, &other, 10);

            let wrapped = list_v131(&wrapped_pid(&atoms), len, 106);
            let mut work = decode(&wrapped, &atoms, CREATION + 1, false);
            assert_failed_for_good(&mut work, &atoms, 10);
        }

        // Also between two slices.
        let mut work = decode(&list_v131(&[], 100_000, 106), &atoms, CREATION, true);
        assert!(matches!(
            step(&mut work, &atoms, 10),
            CoreYieldStep::BudgetExhausted { .. }
        ));
        assert_failed_for_good(&mut work, &other, 10);
        assert_failed_for_good(&mut work, &atoms, 10);
    }
}
