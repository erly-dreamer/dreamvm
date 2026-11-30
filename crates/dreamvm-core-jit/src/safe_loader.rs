//! Bounded W^X native artifact loader and entry for host-compiled code.

/// ABI signature tag for BEAM module/function RX artifacts (`JitModuleEntryFn`).
pub(crate) const SAFE_SIG_BEAM_MODULE: u8 = 1;
/// ABI signature tag for pure leaf `CompiledMatchSpec` RX artifacts (`MatchSpecJitFn`).
pub(crate) const SAFE_SIG_MATCH_SPEC: u8 = 2;

mod wx {
    use dreamvm_core_actor::ActorHot;
    use dreamvm_core_code::ModuleCoverage;
    use dreamvm_core_heap::match_spec::MS_JIT_MAX_SLOTS;
    use dreamvm_core_word::RawWord;
    use memmap2::{Mmap, MmapMut};

    use super::{SAFE_SIG_BEAM_MODULE, SAFE_SIG_MATCH_SPEC};
    use crate::helpers::{JitTurnCtx, RawOutcomePair};
    use crate::runtime::{MAX_ARTIFACT_BYTES, SafeLoaderError};
    use crate::safe_aot_entry::JitModuleEntryFn;

    #[cfg(all(target_arch = "x86_64", windows))]
    type MatchSpecJitFn = unsafe extern "sysv64" fn(u64, *const u64, usize, *mut u64) -> u64;
    #[cfg(not(all(target_arch = "x86_64", windows)))]
    type MatchSpecJitFn = unsafe extern "C" fn(u64, *const u64, usize, *mut u64) -> u64;

    /// Immutable, W^X-sealed (`PROT_READ | PROT_EXEC`) native machine-code artifact.
    pub(crate) struct SealedNativeArtifact {
        rx_map: Mmap,
        code_len: usize,
        sig_tag: u8,
        // Native coverage probes embed addresses into this exact allocation.
        _coverage: Option<std::sync::Arc<ModuleCoverage>>,
    }

    impl SealedNativeArtifact {
        /// Copies `code` into a fresh mapping and seals it read+execute.
        ///
        /// `reloc_count`, `trap_count` and `stackmap_count` are the producer's inventory of
        /// `code` (from Cranelift's compiled output); any nonzero count is rejected. The loader
        /// does not inspect `code` for them itself.
        pub(crate) fn seal_wx(
            code: &[u8],
            reloc_count: usize,
            trap_count: usize,
            stackmap_count: usize,
            coverage: Option<std::sync::Arc<ModuleCoverage>>,
        ) -> Result<Self, SafeLoaderError> {
            Self::seal_wx_with_sig(
                code,
                reloc_count,
                trap_count,
                stackmap_count,
                SAFE_SIG_BEAM_MODULE,
                coverage,
            )
        }

        pub(crate) fn seal_match_spec(code: &[u8]) -> Result<Self, SafeLoaderError> {
            Self::seal_wx_with_sig(code, 0, 0, 0, SAFE_SIG_MATCH_SPEC, None)
        }

        fn seal_wx_with_sig(
            code: &[u8],
            reloc_count: usize,
            trap_count: usize,
            stackmap_count: usize,
            sig_tag: u8,
            coverage: Option<std::sync::Arc<ModuleCoverage>>,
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
                sig_tag,
                _coverage: coverage,
            })
        }

        #[inline]
        pub fn code_len(&self) -> usize {
            self.code_len
        }

        #[inline]
        fn check_beam_entry(&self, entry_offset: usize) -> Result<(), SafeLoaderError> {
            if self.sig_tag != SAFE_SIG_BEAM_MODULE {
                return Err(SafeLoaderError::SignatureMismatch {
                    expected: SAFE_SIG_BEAM_MODULE,
                    actual: self.sig_tag,
                });
            }
            if entry_offset >= self.code_len {
                return Err(SafeLoaderError::EntryOutOfBounds {
                    offset: entry_offset,
                    len: self.code_len,
                });
            }
            Ok(())
        }

        #[inline]
        pub fn entry_rx_addr(&self, entry_offset: usize) -> Result<u64, SafeLoaderError> {
            self.check_beam_entry(entry_offset)?;
            Ok((self.rx_map.as_ptr().wrapping_add(entry_offset) as usize) as u64)
        }

        #[allow(unsafe_code)]
        pub(crate) fn enter_jit_module(
            &self,
            actor_hot: &mut ActorHot,
            ctx: &mut JitTurnCtx<'_, '_>,
        ) -> Result<RawOutcomePair, SafeLoaderError> {
            self.check_beam_entry(0)?;
            ctx.refresh_raw_views();
            let actor_ptr: *mut ActorHot = core::ptr::from_mut(actor_hot);
            let ctx_ptr: *mut JitTurnCtx<'_, '_> = core::ptr::from_mut(ctx);
            // SAFETY: The host compiler places the module ABI dispatcher at
            // offset zero. Runtime callers supply the matching actor and turn.
            let out = unsafe {
                let func: JitModuleEntryFn = core::mem::transmute(self.rx_map.as_ptr());
                func(actor_ptr, ctx_ptr)
            };
            Ok(out)
        }

        #[allow(unsafe_code)]
        pub(crate) fn enter_match_spec(
            &self,
            root: RawWord,
            row_words: &[RawWord],
            out_slots: &mut [RawWord; MS_JIT_MAX_SLOTS],
        ) -> Result<u64, SafeLoaderError> {
            if self.sig_tag != SAFE_SIG_MATCH_SPEC {
                return Err(SafeLoaderError::SignatureMismatch {
                    expected: SAFE_SIG_MATCH_SPEC,
                    actual: self.sig_tag,
                });
            }
            // SAFETY: Sealed RX with `SAFE_SIG_MATCH_SPEC` from bounds-checked pure leaf IR.
            let res = unsafe {
                let func: MatchSpecJitFn = core::mem::transmute(self.rx_map.as_ptr());
                func(
                    root.0,
                    row_words.as_ptr().cast::<u64>(),
                    row_words.len(),
                    out_slots.as_mut_ptr().cast::<u64>(),
                )
            };
            Ok(res)
        }
    }
}

pub(crate) use wx::SealedNativeArtifact;
