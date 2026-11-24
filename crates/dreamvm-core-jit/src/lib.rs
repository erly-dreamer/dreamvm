#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-jit` (Layer 8)
//!
//! Composable Cranelift register-pinned Tier-1/Tier-2 JIT compiler, offline `.text` AOT object
//! emitter, and W^X / linked-`.text` native artifact loader over `dreamvm-core-code`'s
//! `BytecodeStream`:
//! - `aot-runtime`: `#![forbid(unsafe_code)]` `helpers` + `runtime` + `< 80`-LOC `safe_aot_entry`
//!   (`0` `cranelift-*`, `0` `memmap2`, `0` runtime `PROT_EXEC` syscalls).
//! - `jit`: enables `compiler`, `perf_jit` (`perf-<pid>.map` + `jitdump`), and W^X `safe_loader`.
//! - `aot-emit`: enables `compiler` IR lowering + `aot` (`cranelift-object` cross-target `.o`
//!   emission with `0` `memmap2` or `cranelift-native` host JIT required).

#[cfg(feature = "aot-emit")]
pub mod aot;
#[cfg(any(feature = "jit", feature = "aot-emit"))]
pub mod compiler;
pub mod helpers;
#[cfg(feature = "jit")]
pub mod match_spec_jit;
#[cfg(feature = "jit")]
pub mod perf_jit;
pub mod runtime;
pub mod safe_aot_entry;
pub mod safe_loader;

#[cfg(feature = "aot-emit")]
pub use aot::{
    AotCompileOptions, AotCompiledObject, AotModuleMeta, ClosedWorldAotContext,
    compile_closed_world_aot_modules, compile_closed_world_aot_modules_with_options,
    compile_module_aot_object, compile_module_aot_object_with_options,
    compile_module_aot_object_with_world,
};
#[cfg(any(feature = "jit", feature = "aot-emit"))]
pub use compiler::target_call_conv;
#[cfg(feature = "jit")]
pub use compiler::{JitCompiler, JitEngine, SharedJitEngine, StaticAotArtifactMap};
#[cfg(feature = "aot-emit")]
pub use cranelift_object::object as aot_object_format;
pub use helpers::BifHelperTable;
#[cfg(feature = "jit")]
pub use match_spec_jit::{JitCompiledMatchSpec, MatchSpecJitCompiler, install_match_spec_jit_hook};
#[cfg(feature = "jit")]
pub use perf_jit::{
    JIT_CODE_CLOSE, JIT_CODE_DEBUG_INFO, JIT_CODE_LOAD, JITDUMP_MAGIC, JITDUMP_VERSION,
    ParsedJitdump, ParsedJitdumpRecord, PerfJitProfiler, PerfLineEntry, PerfSymbolRecord,
    parse_jitdump_bytes,
};
pub use runtime::{
    AotRuntimeEngine, CompiledArtifact, CompiledModule, JIT_UNIT_INSN_LIMIT,
    JIT_WHOLE_MODULE_LIMIT, JitCompileError, MAX_ARTIFACT_BYTES, SafeLoaderError, TieredExecStats,
    admits, admits_function, bind_static_aot_module,
};
pub use safe_aot_entry::{JitModuleEntryFn, StaticNativeArtifact};
#[cfg(feature = "jit")]
pub use safe_loader::SealedNativeArtifact;
pub use safe_loader::{SAFE_SIG_BEAM_MODULE, SAFE_SIG_MATCH_SPEC};
#[cfg(any(feature = "jit", feature = "aot-emit"))]
pub use target_lexicon::{Architecture as AotArchitecture, Triple as AotTargetTriple};
