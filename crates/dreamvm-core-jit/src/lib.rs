#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-jit` (Layer 14)
//!
//! Composable Cranelift register-pinned Tier-1/Tier-2 JIT compiler, offline `.text` AOT object
//! emitter, and W^X / linked-`.text` native artifact loader over `dreamvm-core-code`'s
//! `BytecodeStream`:
//! - Base runtime (`helpers`, `runtime`, `safe_aot_entry`, always built and selected via the
//!   `aot-runtime` marker feature): linked native entry, scheduler turn execution, and artifact
//!   publication without Cranelift, executable mappings for the linked-entry seam, or runtime
//!   compilation.
//! - `jit`: enables `compiler`, `perf_jit` (`perf-<pid>.map` + `jitdump`), and W^X `safe_loader`.
//! - `aot-emit`: enables `compiler` IR lowering + `aot` (`cranelift-object` `.o` emission for
//!   supported `x86` and `arm64` targets with `0` `memmap2` or `cranelift-native` host JIT
//!   required).
//!
//! Compiled modules expose code size and compiler diagnostics. Native invocation stays
//! in the runtime drivers, which supply the actor and module context. The host MFA
//! convenience drivers accept immediate arguments. Scheduled host calls can pass
//! compound terms by materializing them in the receiving actor's heap.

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
#[cfg(feature = "jit")]
mod safe_loader;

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
pub use compiler::{JitCompiler, JitEngine, SharedJitEngine};
#[cfg(feature = "aot-emit")]
pub use cranelift_object::object as aot_object_format;
pub use helpers::BifHelperTable;
#[cfg(feature = "jit")]
pub use match_spec_jit::{MatchSpecJitCompiler, install_match_spec_jit_hook};
#[cfg(feature = "jit")]
pub use perf_jit::{
    JIT_CODE_CLOSE, JIT_CODE_DEBUG_INFO, JIT_CODE_LOAD, JITDUMP_MAGIC, JITDUMP_VERSION,
    ParsedJitdump, ParsedJitdumpRecord, PerfJitProfiler, PerfLineEntry, PerfSymbolRecord,
    parse_jitdump_bytes,
};
pub use runtime::{
    AotRuntimeEngine, CompiledModule, JIT_UNIT_INSN_LIMIT, JIT_WHOLE_MODULE_LIMIT, JitCompileError,
    MAX_ARTIFACT_BYTES, SafeLoaderError, StaticAotArtifactMap, TieredExecStats, admits,
    admits_function, bind_static_aot_module,
};
pub use safe_aot_entry::{JitModuleEntryFn, StaticNativeArtifact};
#[cfg(any(feature = "jit", feature = "aot-emit"))]
pub use target_lexicon::{Architecture as AotArchitecture, Triple as AotTargetTriple};

#[cfg(all(test, feature = "jit"))]
#[path = "tests/bif_settlement.rs"]
mod bif_settlement;
#[cfg(all(test, feature = "jit"))]
#[path = "tests/module_admission.rs"]
mod module_admission;
#[cfg(all(test, feature = "jit"))]
#[path = "tests/safe_loader_wx_and_faults.rs"]
mod safe_loader_wx_and_faults;
