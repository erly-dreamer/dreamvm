//! Audited linked-`.text` AOT entry seam (`ADR 0053`, `< 80` LOC, zero Cranelift / `memmap2`).

use dreamvm_core_actor::ActorHot;

use crate::helpers::{JitTurnCtx, RawOutcomePair};
use crate::runtime::SafeLoaderError;

/// System V `extern "C"` module entry signature returning `(kind, payload)` in `(rax, rdx)`.
pub type JitModuleEntryFn = for<'turn, 'code> unsafe extern "C" fn(
    *mut ActorHot,
    *mut JitTurnCtx<'turn, 'code>,
) -> RawOutcomePair;

/// Pre-linked `.text` AOT native artifact (`0` `mmap` syscalls, `0` stackmaps, `0` Cranelift).
pub struct StaticNativeArtifact {
    entry_fn: JitModuleEntryFn,
    fast_rx_addrs: Box<[u64]>,
}

impl StaticNativeArtifact {
    /// Wraps linker-relocated `.text` AOT entry pointers emitted by `compile_module_aot_object`.
    ///
    /// # Safety
    /// 1. `entry_fn` and every non-zero address in `fast_rx_addrs` must point to immutable RX
    ///    `.text` code emitted for the bound `CodeModule`'s exact `.beam` SHA-256 and
    ///    `FrozenAtomBase`, with zero traps and zero stackmaps.
    /// 2. `entry_fn` must obey `JitModuleEntryFn` (`CallConv::SystemV`) and each non-zero
    ///    `fast_rx_addrs[i]` must obey DREAM's `CallConv::Tail` fast-entry signature, remaining
    ///    mapped RX for the lifetime of this `StaticNativeArtifact`.
    #[allow(unsafe_code)]
    pub unsafe fn from_linked_text(
        entry_fn: JitModuleEntryFn,
        fast_rx_addrs: Box<[u64]>,
    ) -> Result<Self, SafeLoaderError> {
        let entry_addr = (entry_fn as usize) as u64;
        if entry_addr == 0 || (entry_addr & 0b11) != 0 {
            return Err(SafeLoaderError::UnalignedStaticEntry(entry_addr));
        }
        for &addr in &fast_rx_addrs {
            if addr != 0 && (addr & 0b11) != 0 {
                return Err(SafeLoaderError::UnalignedStaticEntry(addr));
            }
        }
        Ok(Self {
            entry_fn,
            fast_rx_addrs,
        })
    }

    #[inline]
    pub fn entry_rx_addr(&self) -> u64 {
        (self.entry_fn as usize) as u64
    }

    #[inline]
    pub fn fast_rx_addrs(&self) -> &[u64] {
        &self.fast_rx_addrs
    }

    #[allow(unsafe_code)]
    pub fn enter_static_module(
        &self,
        actor_hot: &mut ActorHot,
        ctx: &mut JitTurnCtx<'_, '_>,
    ) -> RawOutcomePair {
        ctx.refresh_raw_views();
        let actor_ptr: *mut ActorHot = core::ptr::from_mut(actor_hot);
        let ctx_ptr: *mut JitTurnCtx<'_, '_> = core::ptr::from_mut(ctx);
        // SAFETY: `Self::from_linked_text` caller invariants guarantee `self.entry_fn` points to
        // immutable RX `.text` with zero traps/stackmaps matching `JitModuleEntryFn`, and
        // `ctx.refresh_raw_views()` refreshed all `SharedRW` heap/stack pointers prior to entry.
        unsafe { (self.entry_fn)(actor_ptr, ctx_ptr) }
    }
}
