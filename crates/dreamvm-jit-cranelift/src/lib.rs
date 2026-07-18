//! Cranelift-backed native execution for supported DREAM IR regions.
//!
//! This crate implements the interpreter's optional JIT hook. It compiles hot
//! `dreamvm_ir::DreamModule` regions, while the interpreter remains the
//! canonical semantic path and the fallback for unsupported instructions,
//! guard misses, and recoverable compiler failures.
//!
//! Generated code uses an ABI-headed internal `JitFrame` to borrow the
//! process's registers, call-scoped services, and reduction budget, while a
//! separate immutable code context binds the exact runtime generation. Thin
//! Rust shims reuse the runtime's term and BIF implementations rather than
//! defining a second set of BEAM semantics. The compiler combines a general
//! dynamically typed path with selective fixnum and type-lattice fast paths.
//!
//! Compilation is a whole-region decision. Eligible local call trees may be
//! inlined or use native calls, recursive groups use bounded native bursts, and
//! warmed cross-module callees may be entered through code-epoch-guarded call
//! sites. Unsupported regions are cached as interpreter-only.
//!
//! ## Reductions and deoptimization
//!
//! Native execution shares the interpreter's reduction budget. Acyclic regions
//! and self-tail loops charge the standard cost along the path actually taken;
//! BIF shims also apply their registered and body-reported costs. Recursive
//! groups use a conservative bounded-burst estimate and remain preemptible.
//!
//! A pure region may restore its saved arguments and replay in the interpreter
//! after a guard miss. Process-aware regions instead return an exact resume
//! record so an already-observable effect is never repeated. Speculative native
//! charging is discarded before interpreter replay.
//!
//! ## Safety
//!
//! Without the `unsafe-jit` feature this crate forbids unsafe code and
//! [`run_or_interpret`] remains an interpreter path. The feature enables the
//! raw register shims and transfer of control to generated machine code.
//! Generated code trusts validated IR and runtime-owned frame invariants; it is
//! not a hostile-code sandbox.
//!
//! ## Further reading
//!
//! The maintained ownership, execution, fallback, and verification contracts
//! live in `docs/crates/dreamvm-jit-cranelift.md`. Reduction semantics live in
//! `docs/design/reduction-cost-model.md`.

// Per ADR 0009 section 4: forbid unsafe_code in the default build.
// The `unsafe-jit` feature enables the unsafe shim implementations in
// `shims::shims_impl`. Allowing it there keeps the unsafe blast-radius minimal.
#![cfg_attr(not(feature = "unsafe-jit"), forbid(unsafe_code))]

mod compiler;
mod context;
mod dispatch;
mod frame;
mod shims;

pub use compiler::{
    CompiledFunction, ExtTargetView, ExtView, JitCache, JitCompiler, JitError,
    ext_caller_lowerings, jit_cache_insertions, lattice_activations, recursive_scc_lowerings,
    run_or_interpret, static_bif_callext_lowerings,
};
#[cfg(feature = "unsafe-jit")]
pub use compiler::{CraneliftLeafJit, execute_jit, leaf_jit_factory};
pub use dispatch::{DispatchSlot, DispatchTable, dispatch_trampoline_hits};
