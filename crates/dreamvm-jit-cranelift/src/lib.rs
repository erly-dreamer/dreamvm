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
//! ## Reduction counter decision (C1)
//!
//! **Threaded via call ABI.** Each JIT-compiled function receives a `*mut i32`
//! pointer to the reduction counter. The JIT reads and decrements it at each
//! call boundary. This is simpler than register pinning at Tier 1: Cranelift
//! manages its own register allocator and pinning would require bespoke calling
//! convention support. The extra load/store per call is negligible compared to
//! Term-operation overhead. Register pinning defers to Tier 2 or a dedicated
//! perf pass.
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
//! fn jit_fn(frame: *mut JitFrame) -> u64
//! ```
//! where `JitFrame` holds pointers to the register file slabs and the
//! reduction counter.
//!
//! ## Safety and `unsafe`
//!
//! The shim functions called from JIT'd code use `unsafe` but only at the
//! boundary between native code and Rust. All shims are wrapped in safe
//! public entry points. No `unsafe` block appears in this crate's Rust
//! source. The generated native code executes shims through raw function
//! pointers, which Cranelift's `cranelift-jit` encapsulates; `cranelift-jit`
//! contains its own `unsafe` for mmap and code execution. This follows ADR
//! 0009: the unsafe execution surface is the `cranelift-jit` crate itself,
//! not DREAM's wrapper layer.
//!
//! ## Opcodes JIT'd vs deopt-to-interpreter
//!
//! JIT'd (inline or via shim):
//! - `FuncInfo` (skip / function-clause raise)
//! - `Label`, `Line` (no-ops)
//! - `Move` (shim: reg-to-reg copy)
//! - `Allocate`, `Deallocate` (shim: y-stack push/pop)
//! - `Return` (call-stack pop / top-level return)
//! - `Call`, `CallOnly` (call-stack push/pop + IP change via shim)
//! - `GcBif2`, `GcBif1`, `Bif2`, `Bif1` (BIF dispatch via shim)
//! - `IsEqExact`, `IsGe`, `IsLt`, `IsInteger`, `IsAtom` (comparison shims + branch)
//! - `SelectVal` (linear scan shim)
//!
//! Deopt-to-interpreter (whole-function fallback when any unsupported opcode
//! is encountered during compilation):
//! - Everything else (PutList, PutTuple, Send, receive loop, fun-call, apply,
//!   binary ops, map ops, exception handling, etc.)
//!
//! ## Layer
//!
//! Layer 8. Depends on `dreamvm-ir` (layer 6), `dreamvm-term` (layer 4),
//! `dreamvm-bif-erlang` (layer 6), `dreamvm-interp` (layer 7).

//! The `unsafe-jit` feature gates the actual execution of JIT-compiled code.
//! Without it, JIT compilation is tested but execution falls back to the
//! interpreter. Per ADR 0009: unsafe code requires a feature gate + benchmark
//! evidence. The workspace lint `unsafe_code = "warn"` (set in this crate's
//! `[lints.rust]`) allows the gated unsafe blocks.

mod compiler;
mod frame;
mod shims;

pub use compiler::{CompiledFunction, JitCache, JitCompiler, JitError, run_or_interpret};
