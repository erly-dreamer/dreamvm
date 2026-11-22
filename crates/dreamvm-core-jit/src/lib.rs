#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-jit` (Layer 8)
//!
//! Full-coverage Cranelift register-pinned JIT compiler over `dreamvm-core-code`'s
//! `BytecodeStream`, confining all `unsafe` strictly to `< 250` audited lines in
//! `safe_loader` (`W^X` `memmap2` RX sealing and bounds-checked `extern "C"` entry)
//! while keeping `compiler` and `helpers` `#![forbid(unsafe_code)]`.

pub mod compiler;
pub mod helpers;
pub mod safe_loader;

pub use compiler::{
    CompiledModule, JIT_UNIT_INSN_LIMIT, JIT_WHOLE_MODULE_LIMIT, JitCompileError, JitCompiler,
    JitEngine, SharedJitEngine, TieredExecStats, admits, admits_function,
};
pub use safe_loader::{MAX_ARTIFACT_BYTES, SafeLoaderError, SealedNativeArtifact};
