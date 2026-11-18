#![deny(unsafe_code)]

//! # `dreamvm-core-jit` (Layer 8)
//!
//! Full-coverage Cranelift register-pinned JIT compiler over `dreamvm-core-code`'s
//! `BytecodeStream` (`08-cranelift-full-coverage-jit-spec.md`), confining all `unsafe`
//! strictly to `< 250` audited lines in `safe_loader` (`W^X` `memmap2` RX sealing +
//! bounds-checked `extern "C"` entry) while keeping `compiler` and `helpers` 100%
//! `#![forbid(unsafe_code)]`.

pub mod compiler;
pub mod helpers;
pub mod safe_loader;

pub use compiler::{CompiledModule, JitCompileError, JitCompiler, JitEngine, TieredExecStats};
pub use safe_loader::{MAX_ARTIFACT_BYTES, SafeLoaderError, SealedNativeArtifact};
