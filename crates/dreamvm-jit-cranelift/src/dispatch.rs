//! Versioned per-MFA dispatch slots.
//!
//! A [`DispatchSlot`] is the persistent, code-generation-aware resolution
//! point for one `(module, function, arity)` cross-module call target: the
//! direct analog of BeamAsm's `Export.dispatch.addresses[active_code_ix]`.
//! A compiled cross-module caller no longer bakes its callee's `FuncId` into
//! machine code; it atomically loads one pointer to the callee's immutable
//! [`NativeTarget`], then calls that target's entry with that target's exact
//! code context. Replacing or retiring the callee publishes one pointer
//! instead of invalidating every caller.
//!
//! The target pointer always names an immutable entry/context pair with the
//! shared native ABI:
//!
//! - a compiled native entry (`JITModule::get_finalized_function`), installed
//!   when the callee compiles as `ext_callable`; or
//! - the [interpreter trampoline](self::dispatch_trampoline): a Rust function
//!   that returns `JITFRAME_DEOPT`, routing the caller through its existing
//!   whole-region deopt path so the live interpreter re-runs the region and
//!   resolves the callee through the process module table (BeamAsm's
//!   `not_loaded` arm routes to `error_handler` the same way). DREAM has no
//!   nested-interpreter entry from native code, so returning to the
//!   interpreter is the trampoline's contract, sound because cross-module
//!   caller regions are admitted only when whole-region replay is safe.
//!
//! `generation` records the VM [`dreamvm_interp::CodeLoadEpoch`] value the
//! target was installed (or reset) under. Generated code does not read it:
//! staleness at the call site is guarded by the per-site epoch guard
//! (`emit_ext_epoch_guard`), which deopts the whole region when the global
//! epoch has moved, and the hook's `sync_epoch` resets every slot to the
//! trampoline before any post-reload native target can be installed. The
//! field makes install/replace/retire auditable and is asserted by the
//! dispatch tests.
//!
//! A slot is deliberately generation-neutral at the module level because it
//! resolves external calls to current code. The local JIT cache separately
//! keys exact raw/synthetic generations. Only a body matching the live module
//! table may install into the MFA slot; old-frame compilation remains local.
//! Retirement uses compare-and-clear on the exact target descriptor so old
//! activity cannot erase a newer current entry.
//!
//! # Lifetime invariant
//!
//! A [`DispatchTable`] never removes a slot: retirement and epoch clears
//! reset a slot's target to the trampoline but keep the allocation alive
//! (an `Arc<DispatchSlot>` held by the table for the owning hook's lifetime).
//! Generated code loads slot addresses by deterministic ordinal from its
//! immutable code binding. That binding retains each referenced slot while the
//! compiled function is executable; the table also keeps slots stable across
//! reset and republish. A slot retains shared ownership of its published
//! target and exact code binding until reset or replacement; cache/table drop
//! clears all publications first to break mutual binding/slot cycles. The
//! table is per-hook (per scheduler thread), like the `JitCache` it lives in:
//! all reads (generated code) and writes (install/reset) happen on the owning
//! thread; the atomics exist for shared-reference interior mutability and
//! cross-language aliasing hygiene, not for cross-thread publication.

// Slots are scheduler-thread-affine; Arc supplies stable shared ownership and
// Weak cycle tests, not permission for concurrent Rust access.
#![allow(clippy::arc_with_non_send_sync)]

#[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use dreamvm_native_code::{CodeCtx, NativeFrame, NativeTarget};
use dreamvm_term::AtomIndex;

use crate::context::{PublishedNativeTarget, registered_native_target};
use crate::frame::JITFRAME_DEOPT;

/// The generated-function ABI shared by compiled entries and the trampoline.
///
/// The opaque pointer types are shared with persistent native artifacts. The
/// JIT validates reusable bindings when it constructs them, initializes the
/// call-scoped frame header at invocation, and casts both private layouts at
/// that seam. The trampoline never dereferences either argument.
type DispatchEntryFn = unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64;

/// Count of interpreter-trampoline entries taken through a dispatch slot, in
/// this process. Diagnostic only (tests prove a not-yet-compiled callee
/// routed through the trampoline rather than a silent wrong path); monotonic,
/// `Relaxed`.
static TRAMPOLINE_HITS: AtomicU64 = AtomicU64::new(0);

#[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
thread_local! {
    /// Scheduler-thread-local proof that generated code entered a dispatch
    /// trampoline. Unlike `TRAMPOLINE_HITS`, this generation cannot be
    /// contaminated by native calls running on another scheduler thread.
    static TRAMPOLINE_GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Return how many dispatch-slot calls entered the interpreter trampoline in
/// this process.
pub fn dispatch_trampoline_hits() -> u64 {
    TRAMPOLINE_HITS.load(Ordering::Relaxed)
}

/// Return this scheduler thread's dispatch-trampoline generation.
///
/// The focused native-boundary observer snapshots this immediately around one
/// native entry. It is deliberately unavailable in normal builds so the
/// production dispatch path retains no thread-local work.
#[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
pub(crate) fn dispatch_trampoline_generation() -> u64 {
    TRAMPOLINE_GENERATION.get()
}

/// The interpreter trampoline: the entry a slot holds while its MFA has no
/// installed native code.
///
/// Returning [`JITFRAME_DEOPT`] makes the native caller's status dispatch
/// take its existing deopt path: the region returns to `execute_jit`, which
/// restores the saved entry arguments and hands the call back to the live
/// interpreter (whole-region replay; the callee has not run, and ext-caller
/// regions are pure up to their deopt points). The interpreter then resolves
/// the callee through the live module table and, via its own hotness path,
/// eventually compiles it, upgrading the slot for the next native run.
///
/// The frame and ctx are deliberately untouched: no shim call, no register
/// traffic, no cleanup obligations.
extern "C" fn dispatch_trampoline(_frame: *mut NativeFrame, _ctx: *const CodeCtx) -> u64 {
    TRAMPOLINE_HITS.fetch_add(1, Ordering::Relaxed);
    #[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
    TRAMPOLINE_GENERATION.set(TRAMPOLINE_GENERATION.get().wrapping_add(1));
    u64::from(JITFRAME_DEOPT)
}

fn trampoline_target() -> Arc<NativeTarget> {
    Arc::new(NativeTarget {
        entry: dispatch_trampoline as DispatchEntryFn,
        code_ctx: std::ptr::null(),
    })
}

/// One versioned per-MFA dispatch slot.
///
/// `repr(C)` with `target` first: generated code atomically loads the target
/// pointer from the slot address baked at compile time, then reads the
/// immutable [`NativeTarget`] pair.
#[repr(C)]
#[derive(Debug)]
pub struct DispatchSlot {
    /// Pointer to an immutable compiled entry/context pair or this slot's
    /// interpreter-trampoline pair. Never null.
    target: AtomicPtr<NativeTarget>,
    /// The `CodeLoadEpoch` value this slot's contents were installed or reset
    /// under (the code-generation signal). Not read by generated code; see
    /// the module docs for the staleness-guard division of labour.
    generation: AtomicU64,
    /// Stable allocation used whenever this slot routes to the trampoline.
    trampoline: Arc<NativeTarget>,
    /// Strong owner for the currently published compiled target.
    retained: RefCell<Option<Arc<PublishedNativeTarget>>>,
}

/// Byte offset of [`DispatchSlot`]'s atomic target pointer, for emitted loads.
pub(crate) const DISPATCH_SLOT_TARGET_OFFSET: i32 =
    std::mem::offset_of!(DispatchSlot, target) as i32;
/// Byte offset of [`NativeTarget::entry`], for emitted loads.
pub(crate) const NATIVE_TARGET_ENTRY_OFFSET: i32 = std::mem::offset_of!(NativeTarget, entry) as i32;
/// Byte offset of [`NativeTarget::code_ctx`], for emitted loads.
pub(crate) const NATIVE_TARGET_CODE_CTX_OFFSET: i32 =
    std::mem::offset_of!(NativeTarget, code_ctx) as i32;

impl DispatchSlot {
    /// A fresh slot pointing at the interpreter trampoline.
    fn new(generation: u64) -> Self {
        let trampoline = trampoline_target();
        let target = Arc::as_ptr(&trampoline).cast_mut();
        Self {
            target: AtomicPtr::new(target),
            generation: AtomicU64::new(generation),
            trampoline,
            retained: RefCell::new(None),
        }
    }

    /// Install the registered immutable target for `code_ptr` at `generation`.
    ///
    /// This preserves the raw finalized-entry API while resolving the complete
    /// entry/context pair through the live binding registry. The slot retains
    /// shared ownership, so safe callers cannot publish a borrowed descriptor
    /// that dangles after this method returns.
    ///
    /// # Panics
    ///
    /// Panics if `code_ptr` has no live entry in the JIT binding registry
    /// (`registered_native_target` returns `None`): built without the
    /// `unsafe-jit` feature, this is every call, since that build always
    /// answers `None`. With `unsafe-jit` enabled, callers must publish
    /// through `registered_native_target`'s owning `CompiledFunction`
    /// before calling `install`, so a live registration is expected by
    /// construction; a miss means the caller raced an unregister or passed
    /// a stale `code_ptr`.
    pub fn install(&self, code_ptr: *const u8, generation: u64) {
        let target = registered_native_target(code_ptr)
            .expect("dispatch publication requires a live registered JIT binding");
        self.install_target(target, generation);
    }

    pub(crate) fn install_target(&self, target: Arc<PublishedNativeTarget>, generation: u64) {
        let target_ptr = std::ptr::from_ref(&target.target).cast_mut();
        let old = self.retained.borrow_mut().replace(target);
        self.generation.store(generation, Ordering::Relaxed);
        self.target.store(target_ptr, Ordering::Release);
        drop(old);
    }

    /// Return the slot to the interpreter trampoline under code generation
    /// `generation` (a purge/retire or an epoch move).
    pub fn reset(&self, generation: u64) {
        self.generation.store(generation, Ordering::Relaxed);
        self.clear_target();
    }

    /// Return the slot to the interpreter trampoline without touching its
    /// generation (a same-generation retirement, e.g. deopt demotion).
    fn clear_target(&self) {
        self.target.store(self.trampoline_ptr(), Ordering::Release);
        self.retained.borrow_mut().take();
    }

    /// Return the slot to the trampoline only when it still contains
    /// `target`. Old and current module generations share this MFA slot, so
    /// retiring an old body must not erase a newer body's installation.
    fn clear_target_ptr_if(&self, target: *const NativeTarget) {
        if self
            .target
            .compare_exchange(
                target.cast_mut(),
                self.trampoline_ptr(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            let mut retained = self.retained.borrow_mut();
            if retained
                .as_ref()
                .is_some_and(|owner| std::ptr::from_ref(&owner.target) == target)
            {
                retained.take();
            }
        }
    }

    /// The code generation of the current contents.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// True when the slot currently routes to the interpreter trampoline.
    pub fn is_trampoline(&self) -> bool {
        self.target.load(Ordering::Acquire) == self.trampoline_ptr()
    }

    /// The slot's address, recorded in an immutable code binding.
    pub fn addr(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    fn trampoline_ptr(&self) -> *mut NativeTarget {
        Arc::as_ptr(&self.trampoline).cast_mut()
    }

    #[cfg(test)]
    fn loaded_target(&self) -> *const NativeTarget {
        self.target.load(Ordering::Acquire)
    }
}

/// The per-hook table of current-code dispatch slots, keyed by
/// `(module, function, arity)`.
///
/// Slots are created on first reference (a caller compile or a callee
/// install) and never removed; see the module-level lifetime invariant.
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

    /// Install a compiled native target for `key` under `generation`,
    /// creating the slot if no caller has referenced it yet.
    pub fn install(
        &mut self,
        key: &(AtomIndex, AtomIndex, u32),
        code_ptr: *const u8,
        generation: u64,
    ) {
        self.slot(key, generation).install(code_ptr, generation);
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn install_target(
        &mut self,
        key: &(AtomIndex, AtomIndex, u32),
        target: Arc<PublishedNativeTarget>,
        generation: u64,
    ) {
        self.slot(key, generation)
            .install_target(target, generation);
    }

    /// The slot for `key`, if any caller or install has created it.
    pub fn get(&self, key: &(AtomIndex, AtomIndex, u32)) -> Option<&Arc<DispatchSlot>> {
        self.slots.get(key)
    }

    pub(crate) fn clear_target_ptr_if(
        &self,
        key: &(AtomIndex, AtomIndex, u32),
        target: *const NativeTarget,
    ) {
        if let Some(slot) = self.slots.get(key) {
            slot.clear_target_ptr_if(target);
        }
    }

    /// Return every slot to the trampoline under code generation
    /// `generation`. This is the epoch-move (reload/purge) reset paired with
    /// the hook's whole-cache clear.
    pub fn reset_all(&self, generation: u64) {
        for slot in self.slots.values() {
            slot.reset(generation);
        }
    }

    /// Return every slot to the trampoline without touching generations.
    ///
    /// `JitCache::clear` uses this operation because its caller advances
    /// generations separately when it knows the new epoch value.
    pub fn clear_all_entries(&self) {
        for slot in self.slots.values() {
            slot.clear_target();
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

impl Drop for DispatchTable {
    fn drop(&mut self) {
        // A published target retains its CodeBinding, and that binding retains
        // every slot referenced by its generated caller. Clear publication
        // owners before dropping the table's slot Arcs so mutually calling
        // module bindings cannot leave an Arc cycle behind.
        self.clear_all_entries();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::CodeBinding;

    extern "C" fn entry_a(_frame: *mut NativeFrame, _ctx: *const CodeCtx) -> u64 {
        1
    }
    extern "C" fn entry_b(_frame: *mut NativeFrame, _ctx: *const CodeCtx) -> u64 {
        2
    }

    fn published(entry: DispatchEntryFn, code_ctx: *const CodeCtx) -> Arc<PublishedNativeTarget> {
        Arc::new(PublishedNativeTarget::new(
            NativeTarget { entry, code_ctx },
            Arc::new(CodeBinding::inert()),
        ))
    }

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(name.parse().expect("atom"), 1, 0)
    }

    #[test]
    fn compare_clear_cannot_retire_a_different_generation() {
        let slot = DispatchSlot::new(7);
        let old = published(entry_a, std::ptr::null());
        let current = published(entry_b, std::ptr::null());

        slot.install_target(Arc::clone(&old), 7);
        slot.install_target(Arc::clone(&current), 8);
        slot.clear_target_ptr_if(std::ptr::from_ref(&old.target));
        assert!(!slot.is_trampoline(), "old retirement erased current code");
        assert_eq!(slot.generation(), 8, "failed clear changed generation");

        slot.clear_target_ptr_if(std::ptr::from_ref(&current.target));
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

    #[test]
    fn publication_is_one_pointer_to_the_complete_native_target() {
        let slot = DispatchSlot::new(3);
        let code_ctx = std::ptr::NonNull::<CodeCtx>::dangling().as_ptr();
        let target = published(entry_a, code_ctx);

        slot.install_target(Arc::clone(&target), 4);

        assert_eq!(slot.loaded_target(), std::ptr::from_ref(&target.target));
        assert_eq!(slot.generation(), 4);
        assert_eq!(NATIVE_TARGET_ENTRY_OFFSET, 0);
        assert_eq!(
            NATIVE_TARGET_CODE_CTX_OFFSET as usize,
            std::mem::size_of::<DispatchEntryFn>()
        );
    }

    #[test]
    fn safe_publication_retains_the_descriptor_until_reset() {
        let slot = DispatchSlot::new(1);
        let target = published(entry_a, std::ptr::null());
        let target_weak = Arc::downgrade(&target);

        slot.install_target(target, 1);
        assert!(target_weak.upgrade().is_some());

        slot.reset(2);
        assert!(target_weak.upgrade().is_none());
        assert!(slot.is_trampoline());
    }

    #[test]
    fn table_drop_breaks_mutual_publication_cycles() {
        let mut table = DispatchTable::default();
        let key_a = (atom("a"), atom("call"), 0);
        let key_b = (atom("b"), atom("call"), 0);
        let slot_a = table.slot(&key_a, 1);
        let slot_b = table.slot(&key_b, 1);
        let slot_a_weak = Arc::downgrade(&slot_a);
        let slot_b_weak = Arc::downgrade(&slot_b);

        let binding_a = Arc::new(CodeBinding::new(None, vec![Arc::clone(&slot_b)]));
        let binding_b = Arc::new(CodeBinding::new(None, vec![Arc::clone(&slot_a)]));
        let binding_a_weak = Arc::downgrade(&binding_a);
        let binding_b_weak = Arc::downgrade(&binding_b);
        let target_a = Arc::new(PublishedNativeTarget::new(
            NativeTarget {
                entry: entry_a,
                code_ctx: binding_a.code_ctx().cast(),
            },
            binding_a,
        ));
        let target_b = Arc::new(PublishedNativeTarget::new(
            NativeTarget {
                entry: entry_b,
                code_ctx: binding_b.code_ctx().cast(),
            },
            binding_b,
        ));
        let target_a_weak = Arc::downgrade(&target_a);
        let target_b_weak = Arc::downgrade(&target_b);

        slot_a.install_target(target_a, 1);
        slot_b.install_target(target_b, 1);
        drop(slot_a);
        drop(slot_b);
        drop(table);

        assert!(target_a_weak.upgrade().is_none());
        assert!(target_b_weak.upgrade().is_none());
        assert!(binding_a_weak.upgrade().is_none());
        assert!(binding_b_weak.upgrade().is_none());
        assert!(slot_a_weak.upgrade().is_none());
        assert!(slot_b_weak.upgrade().is_none());
    }
}
