#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! **Internal DREAM runtime crate for native execution of BEAM code.**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! The `jit` feature enables the Cranelift just-in-time compiler. Its
//! `JitEngine` caches compiled code for the runtime to execute on a process's
//! turn. The `aot-emit` feature compiles code ahead of time into relocatable
//! object files. Both features are enabled by default.
//!
//! [`AotRuntimeEngine`] can execute a [`StaticNativeArtifact`] linked into
//! the executable at build time. This path can run with only the `aot-runtime`
//! feature and does not require a compiler at runtime.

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
