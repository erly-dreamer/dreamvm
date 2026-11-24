//! Audited linked-`.text` AOT entry seam (`ADR 0053`, `< 80` LOC, zero Cranelift / `memmap2`).

use dreamvm_core_actor::ActorHot;

use crate::helpers::{JitTurnCtx, RawOutcomePair};
use crate::runtime::SafeLoaderError;

#[cfg(all(target_arch = "x86_64", windows))]
pub type JitModuleEntryFn = for<'turn, 'code> unsafe extern "sysv64" fn(
    *mut ActorHot,
    *mut JitTurnCtx<'turn, 'code>,
) -> RawOutcomePair;
#[cfg(not(all(target_arch = "x86_64", windows)))]
pub type JitModuleEntryFn = for<'turn, 'code> unsafe extern "C" fn(
    *mut ActorHot,
    *mut JitTurnCtx<'turn, 'code>,
) -> RawOutcomePair;

/// Pre-linked `.text` AOT native artifact (`0` `mmap` syscalls, `0` stackmaps, `0` Cranelift).
pub struct StaticNativeArtifact {
    entry_fn: JitModuleEntryFn,
    fast_rx_addrs: Box<[u64]>,
    sandbox_surface: dreamvm_core_code::SandboxSurface,
}

impl StaticNativeArtifact {
    /// # Safety
    /// `entry_fn` and non-zero `fast_rx_addrs` must point to immutable RX `.text` code emitted for
    /// the bound `CodeModule`'s SHA-256 and `FrozenAtomBase` with zero traps/stackmaps.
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
            sandbox_surface: dreamvm_core_code::SandboxSurface::TrustedNode,
        })
    }

    /// Stamps the [`dreamvm_core_code::SandboxSurface`] under which this AOT artifact was compiled.
    #[must_use]
    pub const fn with_sandbox_surface(
        mut self,
        sandbox_surface: dreamvm_core_code::SandboxSurface,
    ) -> Self {
        self.sandbox_surface = sandbox_surface;
        self
    }

    /// Host capability surface under which this AOT artifact was lowered.
    #[inline]
    #[must_use]
    pub const fn sandbox_surface(&self) -> dreamvm_core_code::SandboxSurface {
        self.sandbox_surface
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
        // SAFETY: `from_linked_text` guarantees immutable RX `.text` matching `JitModuleEntryFn`.
        unsafe { (self.entry_fn)(actor_ptr, ctx_ptr) }
    }
}
