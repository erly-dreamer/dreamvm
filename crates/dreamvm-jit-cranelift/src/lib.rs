//! `dreamvm-jit-cranelift`: Cranelift-backed Tier 1 (non-specialized) JIT.
//!
//! ## What this crate is
//!
//! Compiles `dreamvm-ir::DreamModule` functions to native code via Cranelift.
//! Tier 1 is non-specialized: every operation remains dynamically typed. No
//! type guards or specialized code paths are emitted.
//!
//! The v0.4 success criterion: JIT compiles a hot function and the compiled
//! code runs faster than the interpreter for the same input.
//!
//! ## Reduction counter (Tier 1 -- field reserved, not threaded)
//!
//! The `JitFrame::fcalls` field is initialized to 4000 and reserved for
//! scheduler preemption. At Tier 1, leaf functions return fast enough that
//! preemption during a single JIT'd call is not a correctness concern.
//! Decrementing `fcalls` in every shim call and checking it would add overhead
//! without a measurable benefit. The field is wired up and decremented at Tier 2
//! (v0.5) when call depth and latency make preemption meaningful.
//!
//! ## Stack-map granularity decision (C1)
//!
//! **Per-basic-block.** Safe points are emitted at basic-block boundaries (every
//! label target). This is simpler to implement and coarser than per-call-site;
//! the trade-off (GC latency up by single-digit microseconds, code size down)
//! is acceptable at Tier 1. Per-call-site stack maps defer to Tier 2 with
//! benchmark evidence.
//!
//! ## JIT design: shim-based dispatch
//!
//! At Tier 1 the JIT cannot inline Term operations because `Term` is a fat
//! heap-allocated enum (contains `Box`, `Vec`, `Arc`). Instead, the JIT
//! emits direct calls to thin Rust shim functions that perform each operation.
//! This eliminates the interpreter's `match instr` dispatch overhead -- the
//! main bottleneck for tight recursive loops -- without requiring Term unboxing
//! in Cranelift IR.
//!
//! Each compiled function has the signature:
//! ```text
//! fn jit_fn(frame: *mut JitFrame, ctx: *const ShimCtx) -> u64
//! ```
//! where `JitFrame` holds pointers to the register file slabs and the
//! reduction counter.
//!
//! ## Safety and `unsafe` (ADR 0009 section 4)
//!
//! The default build (`no unsafe-jit`) enforces `#![forbid(unsafe_code)]`.
//! JIT compilation (Cranelift IR generation and symbol registration) is fully
//! safe. The shim bodies that perform raw-pointer register access live in
//! `shims::shims_impl`, which is only compiled when `unsafe-jit` is enabled.
//! Safe stubs with the same signatures are compiled in the default build for
//! symbol registration; they will never be invoked because `execute_jit` is
//! also gated on `unsafe-jit`.
//!
//! ## Opcodes JIT'd vs deopt-to-interpreter
//!
//! JIT'd (inline or via shim):
//! - `FuncInfo` (skip / function-clause raise)
//! - `Label`, `Line` (no-ops)
//! - `Move` (shim: reg-to-reg copy)
//! - `Allocate`, `Deallocate` (shim: y-stack push/pop)
//! - `Return` (call-stack pop / top-level return)
//! - `GcBif2`, `GcBif1`, `Bif2`, `Bif1` (BIF dispatch via shim, X-reg operands only)
//! - `IsEqExact`, `IsGe`, `IsLt`, `IsInteger`, `IsAtom` (comparison shims or
//!   Tier-2 integer branches, X-reg and literal operands only; Y-reg operands
//!   trigger deopt)
//! - `IsPid`, `IsList`, `IsNil`, `IsNonemptyList`, `IsTuple`, `IsMap`, `IsFloat`,
//!   `IsNumber`, `IsBinary` (single-operand type-test predicate shims + branch;
//!   each mirrors the interpreter's `dispatch::guards::is_*` semantics exactly;
//!   X-reg and literal src only, Y-reg src triggers deopt)
//! - `SelectVal` (linear scan shim, with a Tier-2 small integer branch chain,
//!   X-reg and literal src only)
//! - `Swap` (X-reg pairs only; Y-reg pairs trigger deopt)
//!
//! Deopt-to-interpreter (whole-function fallback when any unsupported opcode or
//! Y-register operand in a comparison/BIF position is encountered during
//! compilation):
//! - Everything else (PutList, PutTuple, Send, receive loop, fun-call, apply,
//!   binary ops, map ops, exception handling, etc.)
//! - Any supported opcode where a Y-register appears as a source for a
//!   comparison, BIF argument, or Swap operand (Y-reg support deferred to
//!   Tier 2).
//!
//! ## Layer
//!
//! Layer 8. Depends on `dreamvm-ir` (layer 6), `dreamvm-term` (layer 4),
//! `dreamvm-bif-erlang` (layer 6), `dreamvm-interp` (layer 7).

// Per ADR 0009 section 4: forbid unsafe_code in the default build.
// The `unsafe-jit` feature enables the unsafe shim implementations in
// `shims::shims_impl`. Allowing it there keeps the unsafe blast-radius minimal.
#![cfg_attr(not(feature = "unsafe-jit"), forbid(unsafe_code))]

mod compiler;
mod frame;
mod shims;

pub use compiler::{
    CompiledFunction, ExtTargetView, ExtView, JitCache, JitCompiler, JitError,
    ext_caller_lowerings, lattice_activations, recursive_scc_lowerings, run_or_interpret,
    static_bif_callext_lowerings,
};
#[cfg(feature = "unsafe-jit")]
pub use compiler::{CraneliftLeafJit, execute_jit, leaf_jit_factory};
