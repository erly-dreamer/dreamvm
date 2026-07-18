//! Private immutable binding context for generated JIT code.
//!
//! The concrete layouts deliberately start with the shared native ABI header.
//! Generated code reaches reload-sensitive runtime state through these layouts
//! instead of embedding process-owned allocation addresses in executable code.

// Arc/Weak provides retained publication ownership and cycle auditing. These
// bindings remain scheduler-hook-affine even though whole CompiledFunction
// moves have an explicit unsafe-jit contract.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_native_code::{
    AbiHeader, AbiKind, AbiLayout, AbiRequirement, NATIVE_ABI_VERSION, NativeTarget,
};

use crate::dispatch::DispatchSlot;

/// Runtime services shared by one compiled code binding.
#[repr(C)]
pub(crate) struct JitRuntimeCtx {
    pub(crate) header: AbiHeader,
    /// Address of the owning VM's atomic code-load epoch.
    pub(crate) epoch_addr: usize,
}

/// Immutable context for one generated function's runtime bindings.
#[repr(C)]
pub(crate) struct JitCodeCtx {
    pub(crate) header: AbiHeader,
    pub(crate) runtime: *const JitRuntimeCtx,
    /// Dense array of `DispatchSlot` addresses in first-IR-encounter order.
    pub(crate) slots: *const usize,
    pub(crate) slots_len: usize,
}

pub(crate) const CODE_CTX_RUNTIME_OFFSET: i32 = std::mem::offset_of!(JitCodeCtx, runtime) as i32;
pub(crate) const CODE_CTX_SLOTS_OFFSET: i32 = std::mem::offset_of!(JitCodeCtx, slots) as i32;
pub(crate) const RUNTIME_CTX_EPOCH_OFFSET: i32 =
    std::mem::offset_of!(JitRuntimeCtx, epoch_addr) as i32;

/// Owns every allocation reached through [`JitCodeCtx`].
///
/// The boxes make the raw links stable when this owner moves with a
/// `CompiledFunction`. The `Arc`s are the sole retention pins held by that
/// compiled function; the emission plan's temporary clones drop after compile.
pub(crate) struct CodeBinding {
    code: Box<JitCodeCtx>,
    _runtime: Box<JitRuntimeCtx>,
    _slot_addrs: Box<[usize]>,
    _epoch_owner: Option<Arc<dreamvm_interp::CodeLoadEpoch>>,
    _slot_owners: Box<[Arc<DispatchSlot>]>,
}

/// Retained publication owner for one immutable native target and every
/// allocation reachable through its code context.
pub(crate) struct PublishedNativeTarget {
    pub(crate) target: NativeTarget,
    _binding: Arc<CodeBinding>,
}

impl std::fmt::Debug for PublishedNativeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishedNativeTarget")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl PublishedNativeTarget {
    pub(crate) fn new(target: NativeTarget, binding: Arc<CodeBinding>) -> Self {
        Self {
            target,
            _binding: binding,
        }
    }
}

impl CodeBinding {
    pub(crate) fn inert() -> Self {
        Self::new(None, Vec::new())
    }

    pub(crate) fn new(
        epoch_owner: Option<Arc<dreamvm_interp::CodeLoadEpoch>>,
        slot_owners: Vec<Arc<DispatchSlot>>,
    ) -> Self {
        let runtime = Box::new(JitRuntimeCtx {
            header: AbiHeader::new(
                AbiKind::RUNTIME_CTX,
                NATIVE_ABI_VERSION,
                AbiLayout::of::<JitRuntimeCtx>(),
            ),
            epoch_addr: epoch_owner.as_ref().map_or(0, |epoch| epoch.atomic_addr()),
        });
        let slot_addrs: Box<[usize]> = slot_owners.iter().map(|slot| slot.addr()).collect();
        let code = Box::new(JitCodeCtx {
            header: AbiHeader::new(
                AbiKind::CODE_CTX,
                NATIVE_ABI_VERSION,
                AbiLayout::of::<JitCodeCtx>(),
            ),
            runtime: std::ptr::from_ref(runtime.as_ref()),
            slots: slot_addrs.as_ptr(),
            slots_len: slot_addrs.len(),
        });
        runtime
            .header
            .check(AbiRequirement {
                kind: AbiKind::RUNTIME_CTX,
                minimum_version: NATIVE_ABI_VERSION,
                minimum_layout: AbiLayout::of::<JitRuntimeCtx>(),
            })
            .expect("private JIT runtime context must satisfy its native ABI");
        code.header
            .check(AbiRequirement {
                kind: AbiKind::CODE_CTX,
                minimum_version: NATIVE_ABI_VERSION,
                minimum_layout: AbiLayout::of::<JitCodeCtx>(),
            })
            .expect("private JIT code context must satisfy the native entry ABI");
        Self {
            code,
            _runtime: runtime,
            _slot_addrs: slot_addrs,
            _epoch_owner: epoch_owner,
            _slot_owners: slot_owners.into_boxed_slice(),
        }
    }

    pub(crate) fn code_ctx(&self) -> *const JitCodeCtx {
        std::ptr::from_ref(self.code.as_ref())
    }
}

// The public raw-code execution helper predates binding contexts. Keep its
// signature stable by resolving the owner-live context registered for an entry.
// Ordinary hook execution does not use this map: it carries `{code_ptr,
// code_ctx}` directly from the cache.
//
// A finalized entry address is unique for its entire live lifetime. Within one
// `JITModule`, distinct `FuncId`s (including SCC/fused siblings and identical
// bodies) occupy disjoint executable ranges. Recompilation and cache replacement
// declare fresh `FuncId`s; retirement retains the old owner. Across live
// `JITModule`s, executable mappings cannot overlap in one process address space.
// `CompiledFunction` is not `Clone`, so an entry has one binding owner. Enforce
// that backend/lifetime invariant here rather than letting a collision overwrite
// an owner whose `Drop` would later unregister the survivor.
#[derive(Clone, Copy)]
struct RegisteredBinding {
    code_ctx: usize,
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    native_target: usize,
}

fn binding_registry() -> &'static Mutex<HashMap<usize, RegisteredBinding>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, RegisteredBinding>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn register_binding(
    code_ptr: *const u8,
    binding: &CodeBinding,
    native_target: &Arc<PublishedNativeTarget>,
) {
    let mut registry = binding_registry()
        .lock()
        .expect("JIT binding registry poisoned");
    if registry.contains_key(&(code_ptr as usize)) {
        drop(registry);
        panic!("live finalized JIT entry address registered twice");
    }
    registry.insert(
        code_ptr as usize,
        RegisteredBinding {
            code_ctx: binding.code_ctx() as usize,
            native_target: Arc::as_ptr(native_target) as usize,
        },
    );
}

pub(crate) fn unregister_binding(code_ptr: *const u8) {
    binding_registry()
        .lock()
        .expect("JIT binding registry poisoned")
        .remove(&(code_ptr as usize));
}

#[cfg(feature = "unsafe-jit")]
pub(crate) fn registered_code_ctx(code_ptr: *const u8) -> Option<*const JitCodeCtx> {
    binding_registry()
        .lock()
        .expect("JIT binding registry poisoned")
        .get(&(code_ptr as usize))
        .copied()
        .map(|binding| binding.code_ctx as *const JitCodeCtx)
}

#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
pub(crate) fn registered_native_target(code_ptr: *const u8) -> Option<Arc<PublishedNativeTarget>> {
    let registry = binding_registry()
        .lock()
        .expect("JIT binding registry poisoned");
    let target = registry
        .get(&(code_ptr as usize))
        .copied()
        .map(|binding| binding.native_target as *const PublishedNativeTarget)?;
    // SAFETY: the registry entry exists only while the CompiledFunction's Arc
    // is live. The registry lock serializes this increment with unregister;
    // the returned Arc then owns the added strong count independently.
    unsafe { Arc::increment_strong_count(target) };
    drop(registry);
    // SAFETY: the increment above created one owned strong count before
    // unregister could remove the registry entry.
    Some(unsafe { Arc::from_raw(target) })
}

#[cfg(not(feature = "unsafe-jit"))]
pub(crate) fn registered_native_target(_code_ptr: *const u8) -> Option<Arc<PublishedNativeTarget>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::DispatchTable;
    use crate::frame::JitFrame;

    fn atom(name: &str) -> dreamvm_term::AtomIndex {
        dreamvm_term::AtomIndex::pack(name.parse().expect("atom"), 1, 0)
    }

    #[test]
    fn contexts_are_abi_headed_and_self_describing() {
        let binding = CodeBinding::inert();
        assert_eq!(binding._runtime.header.kind(), AbiKind::RUNTIME_CTX);
        assert_eq!(
            binding._runtime.header.layout(),
            AbiLayout::of::<JitRuntimeCtx>()
        );
        assert_eq!(binding.code.header.kind(), AbiKind::CODE_CTX);
        assert_eq!(binding.code.header.layout(), AbiLayout::of::<JitCodeCtx>());
        assert_eq!(
            binding.code.runtime,
            std::ptr::from_ref(binding._runtime.as_ref())
        );
        assert_eq!(binding.code.slots_len, 0);
        assert_eq!(std::mem::offset_of!(JitRuntimeCtx, header), 0);
        assert_eq!(std::mem::offset_of!(JitCodeCtx, header), 0);
        assert_eq!(std::mem::offset_of!(JitFrame, header), 0);
        let frame_header = JitFrame::abi_header();
        assert_eq!(frame_header.kind(), AbiKind::NATIVE_FRAME);
        assert_eq!(frame_header.layout(), AbiLayout::of::<JitFrame>());
    }

    #[test]
    fn native_frame_keeps_call_services_after_the_abi_header() {
        let header_end = std::mem::size_of::<AbiHeader>();
        assert_eq!(std::mem::offset_of!(JitFrame, bif_table), header_end);
        assert!(std::mem::offset_of!(JitFrame, module) > header_end);
        assert!(std::mem::offset_of!(JitFrame, call_stack) > header_end);
        assert!(std::mem::offset_of!(JitFrame, unwind) > header_end);
        assert!(std::mem::offset_of!(JitFrame, process_ctx) > header_end);
    }

    #[test]
    fn binding_is_the_retention_owner_for_epoch_and_slots() {
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let epoch_weak = Arc::downgrade(&epoch);
        let mut table = DispatchTable::default();
        let key = (atom("m"), atom("f"), 0);
        let slot = table.slot(&key, 0);
        let slot_weak = Arc::downgrade(&slot);

        let binding = CodeBinding::new(Some(epoch), vec![slot]);
        drop(table);

        assert!(epoch_weak.upgrade().is_some());
        assert!(slot_weak.upgrade().is_some());
        assert_eq!(binding.code.slots_len, 1);
        assert_eq!(binding._slot_addrs[0], slot_weak.upgrade().unwrap().addr());

        drop(binding);
        assert!(epoch_weak.upgrade().is_none());
        assert!(slot_weak.upgrade().is_none());
    }

    #[test]
    fn compatibility_registry_rejects_collision_without_losing_first_owner() {
        let first = CodeBinding::inert();
        let second = CodeBinding::inert();
        let fake_entry = test_entry as *const () as *const u8;
        let first = Arc::new(first);
        let second = Arc::new(second);
        let first_target = Arc::new(PublishedNativeTarget::new(
            test_target(first.as_ref()),
            Arc::clone(&first),
        ));
        let second_target = Arc::new(PublishedNativeTarget::new(
            test_target(second.as_ref()),
            Arc::clone(&second),
        ));
        register_binding(fake_entry, &first, &first_target);
        assert_eq!(
            registered_code_ctx_for_test(fake_entry),
            Some(first.code_ctx())
        );

        let collision = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            register_binding(fake_entry, &second, &second_target);
        }));
        assert!(collision.is_err());
        assert_eq!(
            registered_code_ctx_for_test(fake_entry),
            Some(first.code_ctx()),
            "a rejected collision must not overwrite the live owner"
        );

        unregister_binding(fake_entry);
        assert_eq!(registered_code_ctx_for_test(fake_entry), None);
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn registered_target_clone_survives_unregister_and_owner_drop() {
        let binding = Arc::new(CodeBinding::inert());
        let target = Arc::new(PublishedNativeTarget::new(
            test_target(binding.as_ref()),
            Arc::clone(&binding),
        ));
        let target_weak = Arc::downgrade(&target);
        let fake_entry = test_entry_alt as *const () as *const u8;
        register_binding(fake_entry, binding.as_ref(), &target);

        let registered = registered_native_target(fake_entry).expect("registered target");
        unregister_binding(fake_entry);
        drop(target);
        drop(binding);

        assert!(target_weak.upgrade().is_some());
        assert!(!registered.target.code_ctx.is_null());
        drop(registered);
        assert!(target_weak.upgrade().is_none());
    }

    fn registered_code_ctx_for_test(code_ptr: *const u8) -> Option<*const JitCodeCtx> {
        binding_registry()
            .lock()
            .expect("JIT binding registry poisoned")
            .get(&(code_ptr as usize))
            .copied()
            .map(|binding| binding.code_ctx as *const JitCodeCtx)
    }

    extern "C" fn test_entry(
        _frame: *mut dreamvm_native_code::NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        0
    }

    extern "C" fn test_entry_alt(
        _frame: *mut dreamvm_native_code::NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        1
    }

    fn test_target(binding: &CodeBinding) -> NativeTarget {
        NativeTarget {
            entry: test_entry,
            code_ctx: binding.code_ctx().cast(),
        }
    }
}
