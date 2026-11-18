//! Bounded W^X native artifact loader and validated entry seam (`ADR 0053`, `< 250` LOC).
//!
//! Strictly enforces:
//! 1. **Fail-Closed Validation:** Rejects empty buffers, oversized artifacts (`> MAX_ARTIFACT_BYTES`),
//!    any unresolved external relocation, any trap site, or any non-empty Cranelift stackmap.
//! 2. **Strict W^X (`memmap2`):** Copies machine code into an anonymous RW `MmapMut`, then seals it
//!    via `.make_exec()` into an immutable RX `Mmap` before any execution can occur. Memory is
//!    NEVER simultaneously writable and executable, and unmaps deterministically on `Drop`.
//! 3. **Bounds-Checked Entry:** `enter_jit_module` verifies `entry_offset < self.code_len` before
//!    invoking the compiled `extern "C"` function returning `RawOutcomePair` in `(rax, rdx)`.

use dreamvm_core_actor::ActorHot;
use memmap2::{Mmap, MmapMut};

use crate::helpers::{JitTurnCtx, RawOutcomePair};

/// Hard ceiling on single-module native code bytes (`16 MiB`, accommodating large OTP generated tables like `unicode_util`).
pub const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum SafeLoaderError {
    EmptyCode,
    CodeTooLarge { len: usize, max: usize },
    UnexpectedRelocations(usize),
    UnexpectedTraps(usize),
    UnexpectedStackMaps(usize),
    EntryOutOfBounds { offset: usize, len: usize },
    MmapFailed(std::io::Error),
}

impl core::fmt::Display for SafeLoaderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::EmptyCode => f.write_str("empty native code buffer"),
            Self::CodeTooLarge { len, max } => {
                write!(f, "native code buffer ({len} B) exceeds max ({max} B)")
            }
            Self::UnexpectedRelocations(n) => {
                write!(
                    f,
                    "native artifact contains {n} forbidden external relocations"
                )
            }
            Self::UnexpectedTraps(n) => {
                write!(
                    f,
                    "native artifact contains {n} forbidden hardware trap sites"
                )
            }
            Self::UnexpectedStackMaps(n) => {
                write!(f, "native artifact contains {n} unexpected stackmaps")
            }
            Self::EntryOutOfBounds { offset, len } => {
                write!(
                    f,
                    "JIT entry offset {offset} out of bounds for {len} B RX region"
                )
            }
            Self::MmapFailed(e) => write!(f, "W^X mmap/mprotect failed: {e}"),
        }
    }
}

impl std::error::Error for SafeLoaderError {}

/// Immutable, W^X-sealed (`PROT_READ | PROT_EXEC`) native machine-code artifact.
pub struct SealedNativeArtifact {
    rx_map: Mmap,
    code_len: usize,
}

type JitModuleEntryFn = for<'turn, 'code> unsafe extern "C" fn(
    *mut ActorHot,
    *mut JitTurnCtx<'turn, 'code>,
) -> RawOutcomePair;

impl SealedNativeArtifact {
    /// Validates `code` under `#![forbid(unsafe_code)]` invariants (zero relocs, zero traps,
    /// zero stackmaps), copies into anonymous RW pages, and transitions to RX (`W^X`).
    #[allow(unsafe_code)]
    pub fn seal_wx(
        code: &[u8],
        reloc_count: usize,
        trap_count: usize,
        stackmap_count: usize,
    ) -> Result<Self, SafeLoaderError> {
        if code.is_empty() {
            return Err(SafeLoaderError::EmptyCode);
        }
        if code.len() > MAX_ARTIFACT_BYTES {
            return Err(SafeLoaderError::CodeTooLarge {
                len: code.len(),
                max: MAX_ARTIFACT_BYTES,
            });
        }
        if reloc_count != 0 {
            return Err(SafeLoaderError::UnexpectedRelocations(reloc_count));
        }
        if trap_count != 0 {
            return Err(SafeLoaderError::UnexpectedTraps(trap_count));
        }
        if stackmap_count != 0 {
            return Err(SafeLoaderError::UnexpectedStackMaps(stackmap_count));
        }

        let mut rw_map = MmapMut::map_anon(code.len()).map_err(SafeLoaderError::MmapFailed)?;
        rw_map[..code.len()].copy_from_slice(code);
        let rx_map = rw_map.make_exec().map_err(SafeLoaderError::MmapFailed)?;
        Ok(Self {
            rx_map,
            code_len: code.len(),
        })
    }

    #[inline]
    pub fn code_len(&self) -> usize {
        self.code_len
    }

    /// Returns the bounds-checked RX virtual address for `entry_offset` (`0` = module entry)
    /// for publication in `CodeModule::module_rx_entry_ptr` and `ExportIC::target_rx_ptr`.
    #[inline]
    pub fn entry_rx_addr(&self, entry_offset: usize) -> Result<u64, SafeLoaderError> {
        if entry_offset >= self.code_len {
            return Err(SafeLoaderError::EntryOutOfBounds {
                offset: entry_offset,
                len: self.code_len,
            });
        }
        Ok((self.rx_map.as_ptr().wrapping_add(entry_offset) as usize) as u64)
    }

    /// Enters the sealed RX function at `entry_offset`, passing `actor_hot` and `ctx`
    /// and receiving the 16-byte `RawOutcomePair` directly in `(rax, rdx)`.
    #[allow(unsafe_code)]
    pub fn enter_jit_module(
        &self,
        entry_offset: usize,
        actor_hot: &mut ActorHot,
        ctx: &mut JitTurnCtx<'_, '_>,
    ) -> Result<RawOutcomePair, SafeLoaderError> {
        if entry_offset >= self.code_len {
            return Err(SafeLoaderError::EntryOutOfBounds {
                offset: entry_offset,
                len: self.code_len,
            });
        }
        ctx.refresh_raw_views();
        let actor_ptr: *mut ActorHot = core::ptr::from_mut(actor_hot);
        let ctx_ptr: *mut JitTurnCtx<'_, '_> = core::ptr::from_mut(ctx);
        // SAFETY:
        // 1. `self.rx_map` was sealed RX (`PROT_READ | PROT_EXEC`) from validated Cranelift
        //    machine code with zero unresolved relocations or trap sites.
        // 2. `entry_offset < self.code_len` is bounds-checked above; `entry_offset == 0` is the
        //    compiled module's `CallConv::SystemV` prologue matching `JitModuleEntryFn`.
        // 3. `actor_ptr` and `ctx_ptr` are valid, aligned, non-aliasing mutable pointers for the
        //    duration of this synchronous call, and `ctx.refresh_raw_views()` established fresh
        //    top-of-stack `SharedRW` heap/stack pointers prior to entry.
        let out = unsafe {
            let entry_ptr = self.rx_map.as_ptr().add(entry_offset);
            let func: JitModuleEntryFn = core::mem::transmute(entry_ptr);
            func(actor_ptr, ctx_ptr)
        };
        Ok(out)
    }
}
