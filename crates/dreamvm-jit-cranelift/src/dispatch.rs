//! Versioned per-MFA dispatch slots -- the Gate-2 A0 foundation.
//!
//! A [`DispatchSlot`] is the persistent, code-generation-aware resolution
//! point for one `(module, function, arity)` cross-module call target: the
//! direct analog of BeamAsm's `Export.dispatch.addresses[active_code_ix]`
//! (see `docs/design/beamasm-architecture-study.md` section 5 and
//! `docs/design/gate2-jit-program.md` A0). A compiled cross-module caller no
//! longer bakes its callee's `FuncId` into machine code; it loads the slot's
//! entry word and calls through it (`call_indirect`), so replacing or
//! retiring the callee rewrites ONE word instead of invalidating every
//! caller.
//!
//! The entry word always holds a callable address with the generated-function
//! ABI (`extern "C" fn(*mut JitFrame, *const ShimCtx) -> i64`):
//!
//! - a compiled native entry (`JITModule::get_finalized_function`), installed
//!   when the callee compiles as `ext_callable`; or
//! - the [interpreter trampoline](self::dispatch_trampoline): a Rust function
//!   that returns `JITFRAME_DEOPT`, routing the caller through its existing
//!   whole-region deopt path so the LIVE interpreter re-runs the region and
//!   resolves the callee through the process module table (BeamAsm's
//!   `not_loaded` arm routes to `error_handler` the same way). DREAM has no
//!   nested-interpreter entry from native code, so "return to the
//!   interpreter" IS the trampoline's contract -- sound because cross-module
//!   caller regions are admitted only when whole-region replay is safe.
//!
//! `generation` records the VM [`dreamvm_interp::CodeLoadEpoch`] value the
//! entry was installed (or reset) under -- the code-generation signal the A0
//! design names. Generated code does NOT read it: staleness at the call site
//! is guarded by the per-site epoch guard (`emit_ext_epoch_guard`), which
//! deopts the whole region when the global epoch has moved, and the hook's
//! `sync_epoch` resets every slot to the trampoline before any post-reload
//! native entry can be installed. The field makes install/replace/retire
//! auditable and is asserted by the dispatch tests.
//!
//! A slot is deliberately generation-neutral at the module level because it
//! resolves external calls to current code. The local JIT cache separately
//! keys exact raw/synthetic generations. Only a body matching the live module
//! table may install into the MFA slot; old-frame compilation remains local.
//! Retirement uses compare-and-clear on the exact installed pointer so old
//! activity cannot erase a newer current entry.
//!
//! # Lifetime invariant
//!
//! A [`DispatchTable`] never removes a slot -- retirement and epoch clears
//! RESET a slot's entry to the trampoline but keep the allocation alive
//! (`Arc<DispatchSlot>` held by the table for the owning hook's lifetime).
//! Generated code loads slot addresses by deterministic ordinal from its
//! immutable code binding. That binding retains each referenced slot while the
//! compiled function is executable; the table also keeps slots stable across
//! reset and republish. The table is per-hook (per scheduler thread), like the
//! `JitCache` it lives in:
//! all reads (generated code) and writes (install/reset) happen on the owning
//! thread; the atomics exist for shared-reference interior mutability and
//! cross-language aliasing hygiene, not for cross-thread publication.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_term::AtomIndex;

use crate::frame::JITFRAME_DEOPT;

/// The generated-function ABI shared by compiled entries and the trampoline.
///
/// The pointer params are `*mut JitFrame` / `*const ShimCtx` at every real
/// entry; they are spelled as opaque pointers here because `ShimCtx` is
/// compiled only under `unsafe-jit` while slots (and the trampoline address
/// they hold) exist in every build. `extern "C"` pointer parameters are
/// ABI-identical regardless of pointee type, and the trampoline never
/// dereferences either argument.
type DispatchEntryFn = extern "C" fn(*mut core::ffi::c_void, *const core::ffi::c_void) -> i64;

/// Count of interpreter-trampoline entries taken through a dispatch slot, in
/// this process. Diagnostic only (tests prove a not-yet-compiled callee
/// routed through the trampoline rather than a silent wrong path); monotonic,
/// `Relaxed`.
static TRAMPOLINE_HITS: AtomicU64 = AtomicU64::new(0);

/// Return how many dispatch-slot calls entered the interpreter trampoline in
/// this process.
pub fn dispatch_trampoline_hits() -> u64 {
    TRAMPOLINE_HITS.load(Ordering::Relaxed)
}

/// The interpreter trampoline: the entry a slot holds while its MFA has no
/// installed native code.
///
/// Returning [`JITFRAME_DEOPT`] makes the native caller's status dispatch
/// take its existing deopt path: the region returns to `execute_jit`, which
/// restores the saved entry arguments and hands the call back to the live
/// interpreter (whole-region replay -- the callee has NOT run, and ext-caller
/// regions are pure up to their deopt points). The interpreter then resolves
/// the callee through the live module table and, via its own hotness path,
/// eventually compiles it -- upgrading the slot for the next native run.
///
/// The frame and ctx are deliberately untouched: no shim call, no register
/// traffic, no cleanup obligations.
extern "C" fn dispatch_trampoline(
    _frame: *mut core::ffi::c_void,
    _ctx: *const core::ffi::c_void,
) -> i64 {
    TRAMPOLINE_HITS.fetch_add(1, Ordering::Relaxed);
    i64::from(JITFRAME_DEOPT)
}

fn trampoline_addr() -> u64 {
    dispatch_trampoline as DispatchEntryFn as usize as u64
}

/// One versioned per-MFA dispatch slot.
///
/// `repr(C)` with `entry` first: generated code loads the entry word at
/// offset `DISPATCH_SLOT_ENTRY_OFFSET` (crate-internal) from the slot address
/// baked at compile time.
#[repr(C)]
#[derive(Debug)]
pub struct DispatchSlot {
    /// Callable address with the generated-function ABI: a compiled native
    /// entry or the interpreter trampoline. Never null.
    entry: AtomicU64,
    /// The `CodeLoadEpoch` value this slot's contents were installed or reset
    /// under (the code-generation signal). Not read by generated code; see
    /// the module docs for the staleness-guard division of labour.
    generation: AtomicU64,
}

/// Byte offset of [`DispatchSlot`]'s entry word, for emitted loads.
pub(crate) const DISPATCH_SLOT_ENTRY_OFFSET: i32 = std::mem::offset_of!(DispatchSlot, entry) as i32;

impl DispatchSlot {
    /// A fresh slot pointing at the interpreter trampoline.
    fn new(generation: u64) -> Self {
        Self {
            entry: AtomicU64::new(trampoline_addr()),
            generation: AtomicU64::new(generation),
        }
    }

    /// Install a compiled native entry for code generation `generation`.
    pub fn install(&self, code_ptr: *const u8, generation: u64) {
        self.generation.store(generation, Ordering::Relaxed);
        self.entry
            .store(code_ptr as usize as u64, Ordering::Release);
    }

    /// Return the slot to the interpreter trampoline under code generation
    /// `generation` (a purge/retire or an epoch move).
    pub fn reset(&self, generation: u64) {
        self.generation.store(generation, Ordering::Relaxed);
        self.entry.store(trampoline_addr(), Ordering::Release);
    }

    /// Return the slot to the interpreter trampoline without touching its
    /// generation (a same-generation retirement, e.g. deopt demotion).
    fn clear_entry(&self) {
        self.entry.store(trampoline_addr(), Ordering::Release);
    }

    /// Return the slot to the trampoline only when it still contains
    /// `code_ptr`. Old and current module generations share this MFA slot, so
    /// retiring an old body must not erase a newer body's installation.
    fn clear_entry_if(&self, code_ptr: *const u8) {
        let _ = self.entry.compare_exchange(
            code_ptr as usize as u64,
            trampoline_addr(),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// The code generation of the current contents.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// True when the slot currently routes to the interpreter trampoline.
    pub fn is_trampoline(&self) -> bool {
        self.entry.load(Ordering::Acquire) == trampoline_addr()
    }

    /// The slot's address, recorded in an immutable code binding.
    pub fn addr(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }
}

/// The per-hook table of current-code dispatch slots, keyed by
/// `(module, function, arity)`.
///
/// Slots are created on first reference (a caller compile or a callee
/// install) and never removed -- see the module-level lifetime invariant.
#[derive(Default)]
pub struct DispatchTable {
    slots: HashMap<(AtomIndex, AtomIndex, u32), Arc<DispatchSlot>>,
}

impl DispatchTable {
    /// Get-or-create the slot for `key`. A new slot starts on the trampoline
    /// under code generation `generation`.
    pub fn slot(
        &mut self,
        key: &(AtomIndex, AtomIndex, u32),
        generation: u64,
    ) -> Arc<DispatchSlot> {
        Arc::clone(
            self.slots
                .entry(key.clone())
                .or_insert_with(|| Arc::new(DispatchSlot::new(generation))),
        )
    }

    /// Install a compiled native entry for `key` under `generation`,
    /// creating the slot if no caller has referenced it yet.
    pub fn install(
        &mut self,
        key: &(AtomIndex, AtomIndex, u32),
        code_ptr: *const u8,
        generation: u64,
    ) {
        self.slot(key, generation).install(code_ptr, generation);
    }

    /// The slot for `key`, if any caller or install has created it.
    pub fn get(&self, key: &(AtomIndex, AtomIndex, u32)) -> Option<&Arc<DispatchSlot>> {
        self.slots.get(key)
    }

    /// Clear `key` only if its slot still points at `code_ptr`.
    pub(crate) fn clear_entry_if(&self, key: &(AtomIndex, AtomIndex, u32), code_ptr: *const u8) {
        if let Some(slot) = self.slots.get(key) {
            slot.clear_entry_if(code_ptr);
        }
    }

    /// Return every slot to the trampoline under code generation
    /// `generation` -- the epoch-move (reload/purge) reset, paired with the
    /// hook's whole-cache clear.
    pub fn reset_all(&self, generation: u64) {
        for slot in self.slots.values() {
            slot.reset(generation);
        }
    }

    /// Return every slot to the trampoline without touching generations --
    /// used by `JitCache::clear`, whose caller advances generations
    /// separately when it knows the new epoch value.
    pub fn clear_all_entries(&self) {
        for slot in self.slots.values() {
            slot.clear_entry();
        }
    }

    /// Number of slots ever referenced (never shrinks).
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// True when no slot has been referenced yet.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_ptr_a() -> u8 {
        1
    }
    fn code_ptr_b() -> u8 {
        2
    }

    #[test]
    fn compare_clear_cannot_retire_a_different_generation() {
        let slot = DispatchSlot::new(7);
        let old = code_ptr_a as *const () as *const u8;
        let current = code_ptr_b as *const () as *const u8;

        slot.install(old, 7);
        slot.install(current, 8);
        slot.clear_entry_if(old);
        assert!(!slot.is_trampoline(), "old retirement erased current code");
        assert_eq!(slot.generation(), 8, "failed clear changed generation");

        slot.clear_entry_if(current);
        assert!(
            slot.is_trampoline(),
            "current retirement did not clear its entry"
        );
        assert_eq!(
            slot.generation(),
            8,
            "same-generation retirement must preserve the audit generation",
        );
    }
}
