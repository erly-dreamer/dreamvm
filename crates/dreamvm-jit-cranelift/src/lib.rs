//! `dreamvm-jit-cranelift`: Cranelift-backed Tier 1 JIT compiler.
//!
//! ## What this crate is
//!
//! Compiles `dreamvm-ir::DreamModule` functions to native code via
//! Cranelift's IR (`cranelift-codegen`). Tier 1 is non-specialized:
//! every operation remains dynamically typed; no type guards or
//! specialised code paths are emitted. Tier 1 alone should clear the
//! v0.4 success criterion (JIT compiles a hot function; benchmarks show
//! <=2x C BEAM `beam_asm` performance).
//!
//! Tier 2 (type-guarded specialised paths, consuming `dreamvm-types`)
//! defers to v0.5+ pending Tier 1 performance measurements. If Tier 1
//! misses the 2x target, the decision revisits at C1 buildout.
//!
//! Key open questions for C1 (from plan.md):
//! - Register pinning: does Cranelift pin a register for the reduction
//!   counter, or is it threaded via the call ABI?
//! - Stack-map granularity: per-call-site vs per-basic-block for GC pause
//!   budget.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk C1. This crate exists to register
//! the workspace member and layer assignment ahead of the implementation
//! burst.
//!
//! ## Layer
//!
//! Layer 8. Depends on `dreamvm-ir` (layer 6) and `dreamvm-term`
//! (layer 4). Sits at the same layer as `dreamvm-cli` and the
//! distribution layer. The JIT is wired into the scheduler
//! (`dreamvm-sched`, layer 7) via a trait object; the trait lives in
//! `dreamvm-interp` (layer 7) so the JIT crate does not need to
//! depend on `dreamvm-sched`.
//!
//! ## Runtime stance
//!
//! Code-generation and execution. Emits and executes native machine code.
//! Not sans-io but also not I/O-bearing in the network sense. Per ADR
//! 0009 the unsafe code needed for code-generation lives behind the
//! `unsafe-jit` feature gate (default off) with benchmark evidence.

#[doc(hidden)]
pub fn stub_marker() {}
