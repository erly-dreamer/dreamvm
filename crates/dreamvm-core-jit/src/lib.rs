#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-jit` (Layer 8)
//!
//! Full-coverage Cranelift register-pinned JIT and Tier-1 Open-World `.text` AOT compiler over
//! `dreamvm-core-code`'s `BytecodeStream`, confining all `unsafe` strictly to `< 250` audited
//! lines in `safe_loader` (`W^X` `memmap2` RX sealing and static `.text` AOT entry) while keeping
//! `compiler`, `aot`, and `helpers` `#![forbid(unsafe_code)]`.

pub mod aot;
pub mod compiler;
pub mod helpers;
pub mod safe_loader;

pub use aot::{AotCompiledObject, AotModuleMeta, compile_module_aot_object};
pub use compiler::{
    CompiledArtifact, CompiledModule, JIT_UNIT_INSN_LIMIT, JIT_WHOLE_MODULE_LIMIT, JitCompileError,
    JitCompiler, JitEngine, SharedJitEngine, TieredExecStats, admits, admits_function,
    bind_static_aot_module,
};
pub use cranelift_object::object as aot_object_format;
pub use safe_loader::{
    JitModuleEntryFn, MAX_ARTIFACT_BYTES, SafeLoaderError, SealedNativeArtifact,
    StaticNativeArtifact,
};
pub use target_lexicon::Triple as AotTargetTriple;
